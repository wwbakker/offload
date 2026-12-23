//! One job in the service, from the files that were sent to the results that are kept.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use crate::{
    failure::{Doing, Failure, Result},
    journal::Journal,
    runtime::{Container, Creating, Image, Runtime},
    stopping::{Active, Stopping},
    turn,
    wire::{Entry, Event, Kind, Listed, Outcome, Phase, Spec, Summary},
};

pub struct Job {
    pub summary: Summary,
    pub journal: Journal,
    pub stopping: Stopping,
    stands: Mutex<std::result::Result<Phase, Outcome>>,
}

impl Job {
    pub fn new(summary: Summary, journal: Journal) -> Self {
        Self { summary, journal, stopping: Stopping::default(), stands: Mutex::new(Ok(Phase::Waiting)) }
    }

    fn stands(&self) -> MutexGuard<'_, std::result::Result<Phase, Outcome>> {
        self.stands.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn listed(&self) -> Listed {
        Listed { summary: self.summary.clone(), stands: self.stands().clone() }
    }

    pub fn has_ended(&self) -> bool {
        self.stands().is_err()
    }

    /// Say that it is in another phase now.
    fn enter(&self, phase: Phase, event: &Event) -> Result<()> {
        *self.stands() = Ok(phase);
        self.journal.event(event).doing(|| "the journal could not be written".into())
    }

    /// The last thing that happens to a job.
    pub fn end(&self, outcome: Outcome) {
        {
            let mut stands = self.stands();
            if stands.is_err() {
                return;
            }
            *stands = Err(outcome.clone());
        }
        if let Err(error) = self.journal.event(&Event::Ended(outcome)) {
            eprintln!("{}: its end could not be written: {error}", self.summary.id);
        }
        self.journal.close();
    }

    /// Take a job of an earlier service as it was left.
    pub fn found_ended(&self, outcome: Outcome) {
        *self.stands() = Err(outcome);
        self.journal.close();
    }
}

/// The folders of one job.
pub struct Folders {
    pub all: PathBuf,
}

impl Folders {
    pub fn summary(&self) -> PathBuf {
        self.all.join("job.json")
    }
    pub fn journal(&self) -> PathBuf {
        self.all.join("journal")
    }
    /// What the project has, and what a build may read.
    pub fn source(&self) -> PathBuf {
        self.all.join("source")
    }
    /// What only the job may read.
    pub fn included(&self) -> PathBuf {
        self.all.join("included")
    }

    pub fn of(&self, entry: &Entry) -> PathBuf {
        if entry.included { self.included() } else { self.source() }.join(&entry.path)
    }

    /// The files are for the job only. What it said stays for a while.
    pub fn remove_files(&self) {
        for folder in [self.source(), self.included()] {
            match fs::remove_dir_all(&folder) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    eprintln!("{} is left: {error}", folder.display());
                }
                _ => (),
            }
        }
    }
}

/// What a job's container is called.
pub fn container_name(id: &str) -> String {
    format!("offload-{id}")
}

pub struct Surroundings<'a> {
    /// Where builds wait for each other.
    pub turns: &'a Path,
    /// Told of the image a job uses, as it starts to.
    pub uses: &'a dyn Fn(&str),
}

/// Run a job to its end. That it was stopped, or could not be run, is an end like any other.
pub fn run(job: &Job, spec: &Spec, folders: &Folders, around: &Surroundings) -> Outcome {
    match execute(job, spec, folders, around) {
        Ok(code) => Outcome::Exited { code },
        Err(Failure::Stopped) => Outcome::Stopped,
        Err(failure) => Outcome::Failed { said: failure.to_string() },
    }
}

fn execute(job: &Job, spec: &Spec, folders: &Folders, around: &Surroundings) -> Result<u8> {
    job.stopping.check()?;
    job.enter(Phase::Preparing, &Event::Preparing)?;
    let runtime = Runtime::find()?;
    let image = environment(job, spec, folders, around, &runtime)?;
    job.stopping.check()?;
    (around.uses)(&image.id);
    let container = runtime.create(&Creating {
        image: &image,
        name: &container_name(&job.summary.id),
        arch: spec.arch.as_deref(),
        workdir: &image.workdir.join(&spec.inside),
        env: &spec.env,
        command: &spec.command,
    })?;
    let ended = in_container(job, spec, folders, &container, &image);
    container.remove();
    ended
}

/// Have the environment built, or found as it was built before.
fn environment(
    job: &Job,
    spec: &Spec,
    folders: &Folders,
    around: &Surroundings,
    runtime: &Runtime,
) -> Result<Image> {
    let dockerfile = folders.all.join("Dockerfile");
    fs::write(&dockerfile, &spec.environment).doing(|| "the Dockerfile could not be written".into())?;
    let tell = |bytes: &[u8]| hear(job, Kind::Stderr, bytes);
    let _turn = turn::wait(around.turns, &spec.environment, &job.stopping, |line| {
        tell(format!("offload: {line}\n").as_bytes());
    })?;
    let show = |bytes: &[u8]| {
        if spec.verbose {
            tell(bytes);
        }
    };
    runtime.build(&dockerfile, &folders.source(), spec.arch.as_deref(), &show, &job.stopping)
}

fn hear(job: &Job, kind: Kind, bytes: &[u8]) {
    if let Err(error) = job.journal.append(kind, bytes) {
        eprintln!("{}: output is lost: {error}", job.summary.id);
    }
}

fn in_container(
    job: &Job,
    spec: &Spec,
    folders: &Folders,
    container: &Container,
    image: &Image,
) -> Result<u8> {
    let files: Vec<(&Entry, PathBuf)> = spec.entries.iter().map(|entry| (entry, folders.of(entry))).collect();
    container.put(&files, image)?;
    job.stopping.check()?;
    job.enter(Phase::Running, &Event::Started)?;
    let code = job.stopping.during(Active::Container(container.clone()), || {
        container.start(&|kind, bytes| hear(job, kind, bytes))
    })?;
    job.stopping.check()?;
    for path in &spec.out {
        keep_result(job, container, &image.workdir, path)?;
    }
    Ok(code)
}

fn keep_result(job: &Job, container: &Container, workdir: &Path, path: &Path) -> Result<()> {
    let writing = || format!("{} could not be kept", path.display());
    let into = path.parent().unwrap_or(Path::new("")).to_owned();
    let mut begun = false;
    let there = container.take(&workdir.join(path), &mut |bytes| {
        if !begun {
            begun = true;
            job.journal.event(&Event::Result { into: into.clone() })?;
        }
        job.journal.append(Kind::Chunk, bytes)
    });
    if begun {
        job.journal.append(Kind::Chunk, &[]).doing(writing)?;
    }
    if !there? {
        job.journal.event(&Event::NoResult { path: path.to_owned() }).doing(writing)?;
    }
    Ok(())
}

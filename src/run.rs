//! The caller's side of one job: what it is, and sending what the service does not have.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process,
    sync::{Arc, Mutex, PoisonError},
};

use crate::{
    cli::RunArgs,
    client::{self, Link, Machine, talking},
    config::{Asked, Environment, Setup, is_inside},
    dockerfile,
    failure::{Doing, Failure, Result},
    files::{self, Selection},
    follow::{self, Followed, INTERRUPTED, NOBODY_READS, say},
    machines::{self, Choosing},
    places::Places,
    project::{self, Project},
    store,
    wire::{self, CHUNK, Content, Entry, Gone, Kind, Known, Request, Spec, Submitting},
};

/// How many of the names that were left out are said.
const NAMED: usize = 6;

pub fn run(places: &Places, args: &RunArgs) -> Result<u8> {
    if let Some(outside) = args.out.iter().find(|path| !is_inside(path)) {
        return Err(Failure::OutOutside(outside.clone()));
    }
    let project = project::find(asked(args))?;
    let chosen = files::collect(&project.root, &project.config.files, say)?;
    if let Some(line) = left_out_line(&chosen.left_out) {
        say(&line);
    }
    let root = project.root.clone();
    let spec = describe(args, project, &chosen)?;

    let accepted = stop_on_interrupt(places)?;
    let (machine, choosing) = machines::pick(places, args.on.as_deref(), &spec)?;
    if machine != Machine::Here {
        say(&format!("on {}", machine.name()));
    }
    let mut link = client::reach(places, &machine)?;
    let id = submit(&mut link, spec, &root, choosing)?;
    *accepted.lock().unwrap_or_else(PoisonError::into_inner) = Some((machine.clone(), id.clone()));
    // Only now can a Ctrl-C stop it, so only now may it run.
    wire::send(&mut link.output, &Known).doing(talking)?;
    match follow::follow(&mut link.input, &id, &root)? {
        Followed::Ended(outcome) => Ok(follow::code_of(outcome)),
        Followed::NobodyReads => {
            client::stop(places, &machine, &id)?;
            Ok(NOBODY_READS)
        }
    }
}

/// The job that was taken, and by which machine, once one has.
type Accepted = Arc<Mutex<Option<(Machine, String)>>>;

/// On Ctrl-C, stop the job that is named in the answer. The service then says that it ended. Before there is
/// one, only this program is there to end.
fn stop_on_interrupt(places: &Places) -> Result<Accepted> {
    let accepted = Arc::new(Mutex::new(None::<(Machine, String)>));
    let (places, job) = (places.clone(), accepted.clone());
    ctrlc::set_handler(move || {
        let accepted = job.lock().unwrap_or_else(PoisonError::into_inner);
        // Still locked, so that the job is not said to be known on the way out.
        let Some((machine, id)) = accepted.clone() else { process::exit(INTERRUPTED.into()) };
        drop(accepted);
        if let Err(failure) = client::stop(&places, &machine, &id) {
            say(&format!("the job {id} could not be stopped: {failure}"));
            process::exit(INTERRUPTED.into());
        }
    })
    .map_err(|error| Failure::Runtime { doing: "listening for Ctrl-C", said: error.to_string() })?;
    Ok(accepted)
}

fn asked(args: &RunArgs) -> Asked {
    match (&args.image, &args.dockerfile) {
        (Some(image), _) => Asked::Image(image.clone()),
        // Typed, so from where it was typed.
        (None, Some(path)) => Asked::Dockerfile(std::path::absolute(path).unwrap_or_else(|_| path.clone())),
        (None, None) => Asked::Nothing,
    }
}

fn describe(args: &RunArgs, project: Project, chosen: &Selection) -> Result<Spec> {
    let environment = match &project.config.environment {
        Environment::Dockerfile(path) => {
            let path = project.root.join(path);
            fs::read_to_string(&path).doing(|| format!("{} could not be read", path.display()))?
        }
        Environment::Image { image, setup } => {
            setup.as_ref().map_or(Ok(()), |setup| check_setup(setup, &chosen.source))?;
            dockerfile::generate(image, setup.as_ref())
        }
    };
    let source = chosen.source.iter().map(|path| (path, false));
    let entries = source
        .chain(chosen.included.iter().map(|path| (path, true)))
        .filter_map(|(path, included)| entry(&project.root, path, included).transpose())
        .collect::<Result<_>>()?;
    Ok(Spec {
        project: project.root.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        root: project.root,
        inside: project.inside,
        environment,
        arch: project.config.arch,
        env: args.env.iter().filter_map(|asked| variable(asked)).collect(),
        command: args.command.clone(),
        out: args.out.iter().map(|path| plain(path)).collect(),
        verbose: args.verbose,
        entries,
    })
}

/// The path without `./` in it.
fn plain(path: &Path) -> PathBuf {
    path.components().filter(|part| matches!(part, std::path::Component::Normal(_))).collect()
}

fn variable(asked: &str) -> Option<(String, String)> {
    if let Some((name, value)) = asked.split_once('=') {
        return Some((name.to_owned(), value.to_owned()));
    }
    let value = env::var(asked);
    if value.is_err() {
        say(&format!("--env {asked}: it is not set here"));
    }
    value.ok().map(|value| (asked.to_owned(), value))
}

/// A file as it is now, or nothing when it is gone, or is no file: a socket is nobody's source.
fn entry(root: &Path, path: &Path, included: bool) -> Result<Option<Entry>> {
    let at = root.join(path);
    let read = || -> io::Result<Option<Entry>> {
        let found = at.symlink_metadata()?;
        let content = if found.is_symlink() {
            Content::Link { target: fs::read_link(&at)? }
        } else if found.is_file() {
            Content::File { hash: store::hash_of(&at)? }
        } else {
            return Ok(None);
        };
        let modified = u64::try_from(found.mtime()).unwrap_or(0);
        Ok(Some(Entry { path: path.to_owned(), mode: found.mode() & 0o777, modified, included, content }))
    };
    match read() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        read => read.doing(|| format!("{} could not be read", at.display())),
    }
}

/// Hand the job over, with the files the service asks for. Answers what it is called there.
fn submit(link: &mut Link, spec: Spec, root: &Path, choosing: Choosing) -> Result<String> {
    let mut paths: Vec<PathBuf> = spec.entries.iter().map(|entry| entry.path.clone()).collect();
    wire::send(&mut link.output, &Request::Submit(Box::new(spec))).doing(talking)?;
    let mut answer = wire::receive(&mut link.input).doing(talking)?;
    // It is counted there now, also while its files are being sent.
    drop(choosing);
    loop {
        match answer {
            Submitting::Accepted { id } => return Ok(id),
            Submitting::Refused(problem) => return Err(Failure::Refused(problem)),
            Submitting::Need(places) => {
                let mut gone = BTreeSet::new();
                for place in places {
                    let path = paths
                        .get(place)
                        .ok_or_else(|| Failure::Refused("the service asks too much".into()))?;
                    if !send_file(&mut link.output, &root.join(path))? {
                        gone.insert(place);
                    }
                }
                link.output.flush().doing(talking)?;
                // The service forgets them too, and counts on from there.
                paths = paths
                    .into_iter()
                    .enumerate()
                    .filter(|(at, _)| !gone.contains(at))
                    .map(|(_, path)| path)
                    .collect();
                answer = wire::receive(&mut link.input).doing(talking)?;
            }
        }
    }
}

/// Send what is in a file now, or that it is gone. Answers whether it was there.
fn send_file(output: &mut impl Write, path: &Path) -> Result<bool> {
    let reading = || format!("{} could not be read", path.display());
    let mut file = match fs::File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return wire::send(output, &Gone).map(|()| false).doing(talking);
        }
        opened => opened.doing(reading)?,
    };
    let mut buffer = vec![0; CHUNK];
    loop {
        let read = file.read(&mut buffer).doing(reading)?;
        wire::write_frame(output, Kind::Chunk, &buffer[..read]).doing(talking)?;
        if read == 0 {
            return Ok(true);
        }
    }
}

/// Setup can only read files that are sent, and says so before anything is.
fn check_setup(setup: &Setup, source: &BTreeSet<PathBuf>) -> Result<()> {
    match setup.files.iter().find(|named| !source.iter().any(|file| file.starts_with(named))) {
        Some(missing) => Err(Failure::SetupFileMissing(missing.clone())),
        None => Ok(()),
    }
}

/// The same name in many places (`node_modules`) is said once, after what is there once: that is more likely
/// what somebody misses.
fn left_out_line(left_out: &BTreeSet<PathBuf>) -> Option<String> {
    let mut by_name: BTreeMap<_, Vec<&PathBuf>> = BTreeMap::new();
    for path in left_out {
        by_name.entry(path.file_name()).or_default().push(path);
    }
    let (single, repeated): (Vec<_>, Vec<_>) = by_name.into_values().partition(|paths| paths.len() == 1);
    let mut names: Vec<String> =
        single.into_iter().flatten().map(|path| path.display().to_string()).collect();
    names.sort();
    names.extend(repeated.into_iter().filter_map(|paths| {
        let name = paths.first()?.file_name()?.to_string_lossy();
        Some(format!("{name} ({}x)", paths.len()))
    }));
    let more = match names.len().saturating_sub(NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    names.truncate(NAMED);
    (!names.is_empty()).then(|| format!("not included: {}{more}", names.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> BTreeSet<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn setup_may_name_files_and_folders_that_are_sent() {
        let source = paths(&["a.lock", "sub/x", "subway"]);
        let check = |files: &[&str]| {
            check_setup(
                &Setup { run: String::new(), files: files.iter().map(PathBuf::from).collect() },
                &source,
            )
        };
        assert!(check(&["a.lock", "sub"]).is_ok());
        assert!(
            matches!(check(&["a.lock", "s"]), Err(Failure::SetupFileMissing(path)) if path == Path::new("s"))
        );
    }

    #[test]
    fn a_long_list_of_what_was_left_out_is_cut() {
        assert_eq!(left_out_line(&paths(&[])), None);
        assert_eq!(left_out_line(&paths(&[".env", "dist"])).unwrap(), "not included: .env, dist");
        assert_eq!(
            left_out_line(&paths(&["a/node_modules", "b/node_modules", "node_modules", "z/dist"])).unwrap(),
            "not included: z/dist, node_modules (3x)"
        );
        let many = paths(&["1", "2", "3", "4", "5", "6", "7", "8"]);
        assert_eq!(left_out_line(&many).unwrap(), "not included: 1, 2, 3, 4, 5, 6 and 2 more");
    }
}

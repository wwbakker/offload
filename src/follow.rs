//! Following a job: its output goes where this program's does, and its results into the project.

use std::{
    env, fs,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

use crate::{
    OWN_FAILURE,
    client::{self, Machine, talking},
    config::is_inside,
    failure::{Doing, Failure, Result},
    files::RESULTS_DIR,
    machines,
    places::Places,
    tailnet,
    wire::{self, Event, Frame, Kind, Outcome, Reply, Request, Summary},
};

/// 128 and the number of the signal, as a shell says it.
pub const INTERRUPTED: u8 = 130;
pub const NOBODY_READS: u8 = 141;

pub fn say(line: &str) {
    eprintln!("offload: {line}");
}

/// Follow a job that was started before, from its start.
pub fn logs(places: &Places, on: Option<&str>, id: &str) -> Result<u8> {
    let machine = machines::that_has(places, on, id)?;
    let mut link = client::reach(places, &machine)?;
    wire::send(&mut link.output, &Request::Follow { id: id.to_owned() }).doing(talking)?;
    let summary =
        wire::receive::<Reply<Summary>>(&mut link.input).doing(talking)?.map_err(Failure::Refused)?;
    let root = if is_from_here(&machine, &summary) && summary.root.is_dir() {
        summary.root
    } else {
        // Its project is on another machine.
        env::current_dir().doing(|| "the current folder is not known".into())?
    };
    match follow(&mut link.input, id, &root)? {
        Followed::Ended(outcome) => Ok(code_of(outcome)),
        Followed::NobodyReads => Ok(NOBODY_READS),
    }
}

/// Whether a job was asked for on this machine.
fn is_from_here(machine: &Machine, job: &Summary) -> bool {
    match (machine, &job.from) {
        (Machine::Here, from) => from.is_none(),
        (Machine::There { .. }, Some(from)) => tailnet::read().is_some_and(|net| net.name == from.machine),
        (Machine::There { .. }, None) => false,
    }
}

pub enum Followed {
    Ended(Outcome),
    /// Who read this program's output does not any more.
    NobodyReads,
}

pub fn code_of(outcome: Outcome) -> u8 {
    match outcome {
        Outcome::Exited { code } => code,
        Outcome::Stopped => INTERRUPTED,
        Outcome::Failed { said } => {
            say(&said);
            OWN_FAILURE
        }
        Outcome::Lost => {
            say("the job was lost: the service that ran it ended. Run it again");
            OWN_FAILURE
        }
    }
}

/// Follow a job's journal to its end.
pub fn follow(input: &mut impl Read, id: &str, root: &Path) -> Result<Followed> {
    let mut any_result = false;
    loop {
        let Frame { kind, bytes } = match wire::read_frame(input) {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(_) => {
                return Err(Failure::Refused(format!(
                    "the connection is lost, and the job goes on if its service does: offload logs {id}"
                )));
            }
        };
        let shown = match kind {
            Kind::Stdout => io::stdout().write_all(&bytes).and_then(|()| io::stdout().flush()),
            Kind::Stderr => io::stderr().write_all(&bytes),
            Kind::Chunk => Ok(()),
            Kind::Message => match wire::read_message(&bytes).doing(talking)? {
                Event::Waiting { ahead } => {
                    say(&waiting_line(id, ahead));
                    Ok(())
                }
                Event::Preparing | Event::Started => Ok(()),
                Event::Result { into } => {
                    // Another machine said it, and it says where files are written.
                    if !is_inside(&into) {
                        return Err(Failure::Refused(format!(
                            "a result is for {}, outside the project",
                            into.display()
                        )));
                    }
                    keep(input, &results_of(root, id)?.join(into))?;
                    any_result = true;
                    Ok(())
                }
                Event::NoResult { path } => {
                    say(&format!("--out {}: the job left nothing there", path.display()));
                    Ok(())
                }
                Event::Ended(outcome) => {
                    if any_result {
                        say(&format!("results in {RESULTS_DIR}/{id}/"));
                    }
                    return Ok(Followed::Ended(outcome));
                }
            },
        };
        match shown {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Ok(Followed::NobodyReads),
            shown => shown.doing(|| "the job's output could not be shown".into())?,
        }
    }
}

fn waiting_line(id: &str, ahead: usize) -> String {
    match ahead {
        0 => format!("job {id} waits for a free slot: it is next"),
        1 => format!("job {id} waits for a free slot: 1 job goes before it"),
        more => format!("job {id} waits for a free slot: {more} jobs go before it"),
    }
}

/// A folder of the job's own in the project, which git does not see.
fn results_of(root: &Path, id: &str) -> Result<PathBuf> {
    let results = root.join(RESULTS_DIR);
    let writing = || format!("{} could not be written", results.display());
    fs::create_dir_all(&results).doing(writing)?;
    fs::write(results.join(".gitignore"), "*\n").doing(writing)?;
    Ok(results.join(id))
}

/// Unpack the archive that comes next.
fn keep(input: &mut impl Read, into: &Path) -> Result<()> {
    let keeping = || format!("{} could not be written", into.display());
    let mut archive = tempfile::tempfile().doing(keeping)?;
    loop {
        match wire::read_frame(input).doing(talking)? {
            Some(Frame { kind: Kind::Chunk, bytes }) if bytes.is_empty() => break,
            Some(Frame { kind: Kind::Chunk, bytes }) => archive.write_all(&bytes).doing(keeping)?,
            _ => return Err(io::ErrorKind::UnexpectedEof.into()).doing(talking),
        }
    }
    archive.rewind().doing(keeping)?;
    fs::create_dir_all(into).doing(keeping)?;
    tar::Archive::new(archive).unpack(into).doing(keeping)
}

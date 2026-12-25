//! Reaching the service, which is started when there is none.

use std::{
    env, fs,
    io::{self, BufReader, BufWriter, Read},
    os::unix::{net::UnixStream, process::CommandExt},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::{
    failure::{Doing, Failure, Result},
    follow::say,
    install,
    places::Places,
    service::{build_id, build_of},
    wire::{self, Hello, PROTOCOL, Reply, Request, Welcome},
};

const START_WAIT: Duration = Duration::from_secs(10);
const LOOK_EVERY: Duration = Duration::from_millis(10);

/// A connection to the service, for one request.
pub struct Link {
    pub input: BufReader<UnixStream>,
    pub output: BufWriter<UnixStream>,
}

pub fn talking() -> String {
    "the service could not be talked to".into()
}

fn connect(places: &Places) -> io::Result<(Link, Welcome)> {
    let stream = UnixStream::connect(places.socket())?;
    let mut link = Link { input: BufReader::new(stream.try_clone()?), output: BufWriter::new(stream) };
    wire::send(&mut link.output, &Hello { protocol: PROTOCOL })?;
    let welcome = wire::receive(&mut link.input)?;
    Ok((link, welcome))
}

/// Reach the service of this machine. One of another build of this program is replaced when it has nothing to do.
/// What is installed is the service, whichever build asks.
pub fn reach(places: &Places) -> Result<Link> {
    let own = install::installed(places).map_or_else(build_id, |program| build_of(&program));
    if let Ok((link, welcome)) = connect(places) {
        if welcome.build == own && welcome.protocol == PROTOCOL {
            return Ok(link);
        }
        if welcome.build == own || !(welcome.idle && quit(link)) {
            // It has work: a job that is asked for joins it, when it understands what is said.
            return if welcome.protocol == PROTOCOL {
                connect(places).map(|(link, _)| link).doing(talking)
            } else {
                Err(Failure::OtherService)
            };
        }
    }
    start(places)
}

/// Have the service end, and wait until it has. Answers whether it does: not when it has jobs.
fn quit(mut link: Link) -> bool {
    let agreed = wire::send(&mut link.output, &Request::Quit).is_ok()
        && matches!(wire::receive::<Reply<()>>(&mut link.input), Ok(Ok(())));
    if agreed {
        // Its side of the connection closes as it ends. The next one could not start before that.
        let _ = link.input.read_to_end(&mut Vec::new());
    }
    agreed
}

/// Have no service run, to start another in its place.
pub fn retire(places: &Places) -> Result<()> {
    let Ok((link, welcome)) = connect(places) else { return Ok(()) };
    if welcome.idle && quit(link) {
        Ok(())
    } else {
        Err(Failure::Refused("the service has jobs: wait for them, or stop them, and try again".into()))
    }
}

/// Start the service, apart from this program, and wait until it answers.
fn start(places: &Places) -> Result<Link> {
    let starting = || "the service could not be started".to_owned();
    fs::create_dir_all(&places.state).doing(starting)?;
    let mut service = match install::installed(places).map(|_| install::start()) {
        Some(Ok(())) => None,
        Some(Err(failure)) => {
            say(&format!("the installed service did not start, so this is another: {failure}"));
            Some(spawn(places)?)
        }
        None => Some(spawn(places)?),
    };
    let since = Instant::now();
    loop {
        // Another caller may have started one at the same moment: either will do.
        if let Ok((link, welcome)) = connect(places) {
            return if welcome.protocol == PROTOCOL { Ok(link) } else { Err(Failure::OtherService) };
        }
        let failed = match &mut service {
            Some(service) => service.try_wait().doing(starting)?.is_some_and(|status| !status.success()),
            None => false,
        };
        if failed || since.elapsed() > START_WAIT {
            let said = fs::read_to_string(places.log()).unwrap_or_default();
            return Err(Failure::NoService(said.trim().to_owned()));
        }
        thread::sleep(LOOK_EVERY);
    }
}

fn spawn(places: &Places) -> Result<Child> {
    let starting = || "the service could not be started".to_owned();
    let log = fs::File::create(places.log()).doing(starting)?;
    Command::new(env::current_exe().doing(starting)?)
        .arg("serve")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(log.try_clone().doing(starting)?)
        .stderr(log)
        // Not in this terminal's group, whose Ctrl-C is for the job.
        .process_group(0)
        .spawn()
        .doing(starting)
}

pub fn stop(places: &Places, id: &str) -> Result<()> {
    let mut link = reach(places)?;
    wire::send(&mut link.output, &Request::Stop { id: id.to_owned() }).doing(talking)?;
    wire::receive::<Reply<()>>(&mut link.input).doing(talking)?.map_err(Failure::Refused)
}

//! Reaching the service, which is started when there is none.

use std::{
    env, fs,
    io::{self, BufReader, BufWriter},
    os::unix::{net::UnixStream, process::CommandExt},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::{
    failure::{Doing, Failure, Result},
    places::Places,
    service::build_id,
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
pub fn reach(places: &Places) -> Result<Link> {
    let own = build_id();
    if let Ok((mut link, welcome)) = connect(places) {
        if welcome.build == own {
            return Ok(link);
        }
        let quits = welcome.idle
            && wire::send(&mut link.output, &Request::Quit).is_ok()
            && matches!(wire::receive::<Reply<()>>(&mut link.input), Ok(Ok(())));
        if !quits {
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

/// Start the service, apart from this program, and wait until it answers.
fn start(places: &Places) -> Result<Link> {
    let starting = || "the service could not be started".to_owned();
    fs::create_dir_all(&places.state).doing(starting)?;
    let log = fs::File::create(places.log()).doing(starting)?;
    let mut service = Command::new(env::current_exe().doing(starting)?)
        .arg("serve")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(log.try_clone().doing(starting)?)
        .stderr(log)
        // Not in this terminal's group, whose Ctrl-C is for the job.
        .process_group(0)
        .spawn()
        .doing(starting)?;
    let since = Instant::now();
    loop {
        // Another caller may have started one at the same moment: either will do.
        if let Ok((link, _)) = connect(places) {
            return Ok(link);
        }
        let failed = service.try_wait().doing(starting)?.is_some_and(|status| !status.success());
        if failed || since.elapsed() > START_WAIT {
            let said = fs::read_to_string(places.log()).unwrap_or_default();
            return Err(Failure::NoService(said.trim().to_owned()));
        }
        thread::sleep(LOOK_EVERY);
    }
}

pub fn stop(places: &Places, id: &str) -> Result<()> {
    let mut link = reach(places)?;
    wire::send(&mut link.output, &Request::Stop { id: id.to_owned() }).doing(talking)?;
    wire::receive::<Reply<()>>(&mut link.input).doing(talking)?.map_err(Failure::Refused)
}

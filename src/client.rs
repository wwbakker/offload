//! Reaching the service of a machine. On this one it is started when there is none.

use std::{
    env, fs,
    io::{self, BufReader, BufWriter, Read, Write},
    net::{SocketAddr, TcpStream},
    os::unix::{net::UnixStream, process::CommandExt},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde::de::DeserializeOwned;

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
/// A machine that is on answers sooner, also from far away.
const CONNECT_WAIT: Duration = Duration::from_secs(2);
/// How long it can take to answer a question.
const ANSWER_WAIT: Duration = Duration::from_secs(5);

/// A machine to give work to.
#[derive(Debug, Clone, PartialEq)]
pub enum Machine {
    Here,
    There { name: String, address: SocketAddr },
}

/// A connection to a service, for one request.
pub struct Link {
    pub input: BufReader<Box<dyn Read + Send>>,
    pub output: BufWriter<Box<dyn Write + Send>>,
}

pub fn talking() -> String {
    "the service could not be talked to".into()
}

fn connect(places: &Places, protocol: u32) -> io::Result<(Link, Welcome)> {
    let stream = UnixStream::connect(places.socket())?;
    greet(Box::new(stream.try_clone()?), Box::new(stream), protocol)
}

fn greet(
    input: Box<dyn Read + Send>,
    output: Box<dyn Write + Send>,
    protocol: u32,
) -> io::Result<(Link, Welcome)> {
    let mut link = Link { input: BufReader::new(input), output: BufWriter::new(output) };
    wire::send(&mut link.output, &Hello { protocol })?;
    let welcome = wire::receive(&mut link.input)?;
    Ok((link, welcome))
}

pub fn reach(places: &Places, machine: &Machine) -> Result<Link> {
    match machine {
        Machine::Here => reach_here(places),
        Machine::There { name, address } => reach_there(name, *address),
    }
}

/// Ask one thing, and have the answer.
pub fn ask<A: DeserializeOwned>(places: &Places, machine: &Machine, request: &Request) -> Result<A> {
    let mut link = reach(places, machine)?;
    wire::send(&mut link.output, request).doing(talking)?;
    wire::receive::<Reply<A>>(&mut link.input).doing(talking)?.map_err(Failure::Refused)
}

fn reach_there(name: &str, address: SocketAddr) -> Result<Link> {
    let reaching = || format!("{name} could not be reached");
    let stream = TcpStream::connect_timeout(&address, CONNECT_WAIT).doing(reaching)?;
    wire::keep_alive(&stream).doing(reaching)?;
    stream.set_read_timeout(Some(ANSWER_WAIT)).doing(reaching)?;
    let input = stream.try_clone().doing(reaching)?;
    let output = stream.try_clone().doing(reaching)?;
    let (link, welcome) = greet(Box::new(input), Box::new(output), PROTOCOL).doing(reaching)?;
    if let Some(problem) = welcome.turned_away {
        return Err(Failure::Refused(format!("{name}: {problem}")));
    }
    if welcome.protocol != PROTOCOL {
        return Err(Failure::Refused(format!("{name} has another version of offload")));
    }
    // From here on it can be long before there is something to say. That it is still there is seen to below.
    stream.set_read_timeout(None).doing(reaching)?;
    Ok(link)
}

/// Reach the service of this machine. One of another build of this program is replaced when it has nothing to do.
/// What is installed is the service, whichever build asks.
fn reach_here(places: &Places) -> Result<Link> {
    let own = install::installed(places).map_or_else(build_id, |program| build_of(&program));
    if let Ok((link, welcome)) = connect(places, PROTOCOL) {
        if welcome.build == own && welcome.protocol == PROTOCOL {
            return Ok(link);
        }
        if welcome.build == own || !(welcome.idle && quit(places, welcome.protocol)) {
            // It has work: a job that is asked for joins it, when it understands what is said.
            return if welcome.protocol == PROTOCOL {
                connect(places, PROTOCOL).map(|(link, _)| link).doing(talking)
            } else {
                Err(Failure::OtherService)
            };
        }
    }
    start(places)
}

/// Have the service end, and wait until it has. Answers whether it does: not when it has jobs. It only listens to
/// who has its own protocol, and in each of them this is said the same.
fn quit(places: &Places, protocol: u32) -> bool {
    let Ok((mut link, _)) = connect(places, protocol) else { return true };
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
    let Ok((_, welcome)) = connect(places, PROTOCOL) else { return Ok(()) };
    if welcome.idle && quit(places, welcome.protocol) {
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
        if let Ok((link, welcome)) = connect(places, PROTOCOL) {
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

pub fn stop(places: &Places, machine: &Machine, id: &str) -> Result<()> {
    ask(places, machine, &Request::Stop { id: id.to_owned() })
}

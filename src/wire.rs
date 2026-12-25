//! What a caller and the service say to each other: frames, each a kind, a length and its bytes. A job's
//! journal is a file of the same frames, so following a job is sending that file on.

use std::{
    io::{self, Read, Write},
    net::TcpStream,
    path::PathBuf,
    time::Duration,
};

use rustix::net::sockopt;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Changed when an older program would misread what is said.
pub const PROTOCOL: u32 = 2;
/// Where a machine takes the jobs of others.
pub const PORT: u16 = 7664;
/// What is read before it is believed.
const LONGEST_FRAME: u32 = 256 * 1024 * 1024;
/// How much of a file is in one frame.
pub const CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// JSON.
    Message,
    Stdout,
    Stderr,
    /// Part of a file. An empty one is its end.
    Chunk,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub bytes: Vec<u8>,
}

fn invalid(problem: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, problem)
}

pub fn write_frame(output: &mut impl Write, kind: Kind, bytes: &[u8]) -> io::Result<()> {
    let length = u32::try_from(bytes.len()).ok().filter(|length| *length <= LONGEST_FRAME);
    let length = length.ok_or_else(|| invalid("more than fits in one message"))?;
    let kind = match kind {
        Kind::Message => 0,
        Kind::Stdout => 1,
        Kind::Stderr => 2,
        Kind::Chunk => 3,
    };
    output.write_all(&[kind])?;
    output.write_all(&length.to_le_bytes())?;
    output.write_all(bytes)
}

/// The next frame, or nothing where the other side ended between two.
pub fn read_frame(input: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut kind = [0];
    if input.read(&mut kind)? == 0 {
        return Ok(None);
    }
    let kind = match kind {
        [0] => Kind::Message,
        [1] => Kind::Stdout,
        [2] => Kind::Stderr,
        [3] => Kind::Chunk,
        _ => return Err(invalid("this is not what offload says")),
    };
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length);
    if length > LONGEST_FRAME {
        return Err(invalid("a message is too long"));
    }
    let mut bytes = Vec::new();
    input.take(length.into()).read_to_end(&mut bytes)?;
    if bytes.len() == length as usize {
        Ok(Some(Frame { kind, bytes }))
    } else {
        Err(io::ErrorKind::UnexpectedEof.into())
    }
}

pub fn send(output: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    write_frame(output, Kind::Message, &serde_json::to_vec(message)?)?;
    output.flush()
}

pub fn receive<A: DeserializeOwned>(input: &mut impl Read) -> io::Result<A> {
    match read_frame(input)? {
        Some(Frame { kind: Kind::Message, bytes }) => read_message(&bytes),
        Some(_) => Err(invalid("a message was expected")),
        None => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

pub fn read_message<A: DeserializeOwned>(bytes: &[u8]) -> io::Result<A> {
    serde_json::from_slice(bytes).map_err(invalid)
}

/// Said first, by the caller.
#[derive(Debug, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
}

/// The answer to it. Nothing more is said when the protocols differ.
#[derive(Debug, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol: u32,
    /// Which program the service runs: it can be older than the caller's.
    pub build: String,
    /// Nothing runs or waits.
    pub idle: bool,
    /// Why this caller is not listened to.
    #[serde(default)]
    pub turned_away: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Answered with `Submitting`, until it is accepted, and then with the job's journal.
    Submit(Box<Spec>),
    /// Answered with `Reply<Summary>`, and then the job's journal from its start.
    Follow { id: String },
    /// Answered with `Reply<()>`. A second one does not wait for the job to end by itself.
    Stop { id: String },
    /// Answered with `Reply<Vec<Listed>>`: the jobs this caller may see.
    List,
    /// What the machine can do for a job in this environment. Answered with `Reply<Offer>`.
    Offer { environment: String },
    /// End the service, when it is idle. Answered with `Reply<()>`.
    Quit,
}

/// An answer, or why there is none.
pub type Reply<A> = Result<A, String>;

#[derive(Debug, Serialize, Deserialize)]
pub enum Submitting {
    /// Send the content of these entries, by their place in the list: chunks, or `Gone`.
    Need(Vec<usize>),
    Accepted {
        id: String,
    },
    Refused(String),
}

/// The caller's answer to `Accepted`: it knows what to stop now. Without it, the job is not run.
#[derive(Debug, Serialize, Deserialize)]
pub struct Known;

/// In place of a file's chunks, when it is not there any more.
#[derive(Debug, Serialize, Deserialize)]
pub struct Gone;

/// A job, as it is asked for.
#[derive(Debug, Serialize, Deserialize)]
pub struct Spec {
    /// What a person calls the project.
    pub project: String,
    /// Where it is, on the caller's machine.
    pub root: PathBuf,
    /// Where in the project the command runs.
    pub inside: PathBuf,
    /// The Dockerfile's text.
    pub environment: String,
    pub arch: Option<String>,
    pub env: Vec<(String, String)>,
    pub command: Vec<String>,
    /// The results to keep, relative to the project.
    pub out: Vec<PathBuf>,
    pub verbose: bool,
    pub entries: Vec<Entry>,
}

/// One file of the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub mode: u32,
    /// In seconds since 1970.
    pub modified: u64,
    /// Only for the job itself, and not kept: it can be a secret.
    pub included: bool,
    pub content: Content,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Content {
    File { hash: String },
    Link { target: PathBuf },
}

/// What a journal says beside the job's output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    /// All slots are taken, and so many jobs go before it.
    Waiting {
        ahead: usize,
    },
    Preparing,
    Started,
    /// Followed by the chunks of an archive, to unpack in this folder of the results.
    Result {
        into: PathBuf,
    },
    NoResult {
        path: PathBuf,
    },
    /// The last there is.
    Ended(Outcome),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Exited {
        code: u8,
    },
    Stopped,
    /// It could not be run.
    Failed {
        said: String,
    },
    /// The service ended before the job did.
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Waiting,
    Preparing,
    Running,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Listed {
    pub summary: Summary,
    /// The phase it is in, or how it ended.
    pub stands: Result<Phase, Outcome>,
}

/// What is remembered of a job. Not its variables: they can be secrets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    pub project: String,
    pub root: PathBuf,
    pub command: Vec<String>,
    /// In seconds since 1970.
    pub asked: u64,
    /// The other machine it was asked from, and who asked it there.
    #[serde(default)]
    pub from: Option<Origin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub machine: String,
    pub names: Vec<String>,
}

/// What a machine can do for a job, now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub arch: String,
    pub slots: usize,
    /// Those that run, wait, or are being sent.
    pub jobs: usize,
    /// How many programs want each of its threads.
    pub load: f32,
    /// Other work than jobs keeps it busy.
    #[serde(default)]
    pub is_overloaded: bool,
    /// The job's environment was built there before.
    pub has_environment: bool,
    /// Why it can take no job at all.
    pub problem: Option<String>,
}

impl Offer {
    /// Of a machine that takes no jobs, for this reason.
    pub fn none(problem: impl ToString) -> Self {
        let problem = Some(problem.to_string());
        Self {
            arch: String::new(),
            slots: 0,
            jobs: 0,
            load: 0.0,
            is_overloaded: false,
            has_environment: false,
            problem,
        }
    }
}

/// Notice within a minute or so that the other machine is gone, also when nothing is said.
pub fn keep_alive(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    sockopt::set_socket_keepalive(stream, true)?;
    sockopt::set_tcp_keepidle(stream, Duration::from_secs(20))?;
    sockopt::set_tcp_keepintvl(stream, Duration::from_secs(10))?;
    sockopt::set_tcp_keepcnt(stream, 4)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_come_back_as_they_were_written() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, Kind::Stdout, b"out").unwrap();
        send(&mut bytes, &Event::Ended(Outcome::Exited { code: 3 })).unwrap();
        write_frame(&mut bytes, Kind::Chunk, b"").unwrap();
        let mut input = bytes.as_slice();
        assert_eq!(read_frame(&mut input).unwrap(), Some(Frame { kind: Kind::Stdout, bytes: b"out".into() }));
        assert_eq!(receive::<Event>(&mut input).unwrap(), Event::Ended(Outcome::Exited { code: 3 }));
        assert_eq!(read_frame(&mut input).unwrap(), Some(Frame { kind: Kind::Chunk, bytes: vec![] }));
        assert_eq!(read_frame(&mut input).unwrap(), None);
    }

    #[test]
    fn a_frame_that_is_cut_off_or_no_frame_is_an_error() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, Kind::Stdout, b"output").unwrap();
        assert!(read_frame(&mut &bytes[..8]).is_err());
        assert!(read_frame(&mut b"GET / HTTP/1.1".as_slice()).is_err());
        assert!(read_frame(&mut [0, 255, 255, 255, 255].as_slice()).is_err());
    }
}

//! What runs containers: `podman` or `docker`, through their command line, which is the same for both.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::{Mutex, PoisonError},
    thread,
};

use rustix::{
    io::Errno,
    process::{Pid, Signal, kill_process},
};
use serde::Deserialize;

use crate::{
    dockerfile::DEFAULT_WORKDIR,
    failure::{Doing, Failure, Result},
    stopping::{Active, Stopping},
    wire::{CHUNK, Content, Entry, Kind},
};

/// Names the program to use, instead of the first that answers.
const RUNTIME_VARIABLE: &str = "OFFLOAD_RUNTIME";
/// How long a job that is stopped has to end by itself.
const STOP_SECONDS: &str = "10";
/// On all that is made here, to find it again.
const LABEL: &str = "offload=1";

#[derive(Debug, Clone)]
pub struct Runtime {
    program: String,
}

/// An image that was built, and what it says of itself.
#[derive(Debug)]
pub struct Image {
    pub id: String,
    pub workdir: PathBuf,
    /// Who runs in it, and so owns the project's files there.
    owner: Owner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner {
    uid: u64,
    gid: u64,
}

const ROOT: Owner = Owner { uid: 0, gid: 0 };

/// A container that was made for one job.
#[derive(Debug, Clone)]
pub struct Container {
    runtime: Runtime,
    name: String,
}

pub struct Creating<'a> {
    pub image: &'a Image,
    pub name: &'a str,
    pub arch: Option<&'a str>,
    pub workdir: &'a Path,
    pub env: &'a [(String, String)],
    pub command: &'a [String],
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_owned()
}

fn platform(arch: Option<&str>) -> Option<String> {
    arch.map(|arch| format!("--platform=linux/{arch}"))
}

impl Runtime {
    pub fn find() -> Result<Self> {
        let candidates = env::var(RUNTIME_VARIABLE)
            .map_or_else(|_| vec!["podman".into(), "docker".into()], |one| vec![one]);
        let mut problems = Vec::new();
        for program in candidates {
            // Asks the server too, which may not run or not let this user in.
            match Command::new(&program).args(["version", "--format", "{{.Server.Version}}"]).output() {
                Ok(answer) if answer.status.success() => return Ok(Self { program }),
                Ok(answer) => problems.push(format!("  {program}: {}", said(&answer))),
                Err(error) => problems.push(format!("  {program}: {error}")),
            }
        }
        Err(Failure::NoRuntime(problems.join("\n")))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        // In a group of its own: a Ctrl-C is for the service, which stops its jobs itself.
        command.args(args).stdin(Stdio::null()).process_group(0);
        command
    }

    /// Run it to its end, and answer what it printed.
    fn ask(&self, doing: &'static str, command: &mut Command) -> Result<String> {
        let output = command.output().doing(|| format!("{} could not be started", self.program))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            Err(Failure::Runtime { doing, said: said(&output) })
        }
    }

    /// Build an environment. `show` is given what the build says; a failure says it too.
    pub fn build(
        &self,
        dockerfile: &Path,
        context: &Path,
        arch: Option<&str>,
        show: &(dyn Fn(&[u8]) + Sync),
        stopping: &Stopping,
    ) -> Result<Image> {
        let id_dir = tempfile::tempdir().doing(|| "no temporary folder".into())?;
        let id_file = id_dir.path().join("image");
        let mut command = self.command(&["build", "--label", LABEL]);
        command
            .args(platform(arch))
            .arg("--file")
            .arg(dockerfile)
            .arg("--iidfile")
            .arg(&id_file)
            .arg(context);
        let child = piped(&mut command).doing(|| format!("{} could not be started", self.program))?;
        let said = Mutex::new(Vec::new());
        let hear = |_, bytes: &[u8]| {
            said.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(bytes);
            show(bytes);
        };
        let built = stopping
            .during(Active::Build(Build { runtime: self.clone(), process: child.id() }), || {
                heard(child, &hear)
            })
            .doing(|| "the build could not be followed".into())?;
        stopping.check()?;
        if !built.success() {
            let said = said.into_inner().unwrap_or_else(PoisonError::into_inner);
            return Err(Failure::Build(String::from_utf8_lossy(&said).trim().to_owned()));
        }
        let id = fs::read_to_string(&id_file).doing(|| "the image has no id".into())?.trim().to_owned();
        self.describe(id)
    }

    /// How large an image is, or nothing when there is no such image any more.
    pub fn size_of(&self, image: &str) -> Option<u64> {
        let asked = &mut self.command(&["image", "inspect", "--format", "{{.Size}}", image]);
        self.ask("reading the image", asked).ok()?.parse().ok()
    }

    /// Remove an image. One that a container still uses stays.
    pub fn remove_image(&self, image: &str) -> Result<()> {
        self.ask("removing an image", &mut self.command(&["rmi", image])).map(|_| ())
    }

    /// Remove the container of a job that was lost, if there is one.
    pub fn remove_container(&self, name: &str) {
        Container { runtime: self.clone(), name: name.to_owned() }.remove();
    }

    fn describe(&self, id: String) -> Result<Image> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase", default)]
        #[derive(Default)]
        struct Said {
            working_dir: String,
            user: String,
        }
        let doing = "reading the image";
        let text =
            self.ask(doing, &mut self.command(&["image", "inspect", "--format", "{{json .Config}}", &id]))?;
        let config: Said = serde_json::from_str(&text)
            .map_err(|error| Failure::Runtime { doing, said: error.to_string() })?;
        let workdir = match config.working_dir.as_str() {
            "" | "/" => DEFAULT_WORKDIR,
            dir => dir,
        };
        let owner = if config.user.is_empty() { ROOT } else { self.owner_in(&id)? };
        Ok(Image { workdir: workdir.into(), owner, id })
    }

    /// Only the image knows the number of a user it names.
    fn owner_in(&self, id: &str) -> Result<Owner> {
        let doing = "asking the image for its user";
        let args = ["run", "--rm", "--label", LABEL, "--entrypoint", "/bin/sh", id, "-c", "id -u; id -g"];
        let answer = self.ask(doing, &mut self.command(&args))?;
        match answer.lines().map(str::parse).collect::<std::result::Result<Vec<u64>, _>>().as_deref() {
            Ok([uid, gid]) => Ok(Owner { uid: *uid, gid: *gid }),
            _ => Err(Failure::Runtime { doing, said: format!("it answered {answer:?}") }),
        }
    }

    pub fn create(&self, asked: &Creating) -> Result<Container> {
        let mut command = self.command(&["create", "--init", "--label", LABEL, "--name", asked.name]);
        command.args(platform(asked.arch)).arg("--workdir").arg(asked.workdir);
        for (name, value) in asked.env {
            // By name only, where that can be: what is in a command line can be read by others here.
            if is_of_the_runtime(name) {
                command.arg("--env").arg(format!("{name}={value}"));
            } else {
                command.args(["--env", name]).env(name, value);
            }
        }
        // The job is what was typed, whatever the image would start by itself.
        command.args(["--entrypoint", ""]).arg(&asked.image.id).args(asked.command);
        self.ask("making the container", &mut command)?;
        Ok(Container { runtime: self.clone(), name: asked.name.to_owned() })
    }
}

impl Container {
    /// Put files in, over what the image has there: each entry with the file that has its content.
    pub fn put(&self, files: &[(&Entry, PathBuf)], image: &Image) -> Result<()> {
        let sending = || "the files could not be sent".to_owned();
        let mut child = self
            .runtime
            .command(&["cp", "-", &format!("{}:/", self.name)])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .doing(sending)?;
        let written = child.stdin.take().map_or(Ok(()), |input| pack(files, image, input));
        let output = child.wait_with_output().doing(sending)?;
        // Why it stopped reading says more than that it did.
        if !output.status.success() {
            return Err(Failure::Runtime { doing: "sending the files", said: said(&output) });
        }
        written.doing(sending)
    }

    /// Run the command to its end. `hear` is given its output. Answers its exit code.
    pub fn start(&self, hear: &(dyn Fn(Kind, &[u8]) + Sync)) -> Result<u8> {
        let status = piped(&mut self.runtime.command(&["start", "--attach", &self.name]))
            .and_then(|child| heard(child, hear))
            .doing(|| "the job could not be started".into())?;
        Ok(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(u8::MAX))
    }

    /// Copy a file or folder out, as an archive that `hear` is given in parts. Answers whether it was there:
    /// nothing is given when it was not.
    pub fn take(&self, path: &Path, hear: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<bool> {
        let taking = || format!("{} could not be copied out", path.display());
        let mut child = self
            .runtime
            .command(&["cp", &format!("{}:{}", self.name, path.display()), "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .doing(taking)?;
        let mut given = false;
        let copied = child.stdout.take().map_or(Ok(()), |mut output| {
            in_parts(&mut output, &mut |bytes| {
                given = true;
                hear(bytes)
            })
        });
        let ended = child.wait_with_output().doing(taking)?;
        copied.doing(taking)?;
        match (ended.status.success(), given) {
            (true, _) => Ok(given),
            (false, false) => Ok(false),
            (false, true) => Err(Failure::Runtime { doing: "copying a result out", said: said(&ended) }),
        }
    }

    /// Ask it to end, and wait until it has. One that has not started yet is left as it is.
    pub fn stop(&self) {
        // What goes wrong is that it is not there, or not yet.
        let _ = self.runtime.command(&["stop", "--time", STOP_SECONDS, &self.name]).output();
    }

    pub fn kill(&self) {
        let _ = self.runtime.command(&["kill", &self.name]).output();
    }

    pub fn remove(&self) {
        let removed = self.runtime.ask("removing", &mut self.runtime.command(&["rm", "--force", &self.name]));
        if let Err(failure) = removed {
            eprintln!("offload: the container {} is left: {failure}", self.name);
        }
    }
}

/// A build that is going on.
#[derive(Clone)]
pub struct Build {
    runtime: Runtime,
    process: u32,
}

impl Build {
    /// End the build. Podman that is told to end leaves the step it is at running, and a container behind. When
    /// the step ends instead, the build fails and cleans up. So a build that is at no step is only told to end
    /// `at_once`, or where steps are not processes of this machine: there the runtime sees to them.
    pub fn stop(&self, at_once: bool) {
        let steps = steps_of(self.process);
        for step in steps.iter().flatten() {
            // Another user's, when the Dockerfile has one: Podman may end it then.
            if !signal(*step, Signal::KILL) {
                let _ = self.runtime.command(&["unshare", "kill", "-KILL", &step.to_string()]).output();
            }
        }
        if steps.is_none_or(|steps| steps.is_empty() && at_once) {
            signal(self.process, Signal::TERM);
        }
    }
}

/// Answers whether it could be done, or need not be any more.
fn signal(process: u32, signal: Signal) -> bool {
    let pid = i32::try_from(process).ok().and_then(Pid::from_raw);
    pid.is_none_or(|pid| kill_process(pid, signal) != Err(Errno::PERM))
}

/// The steps that a build runs now: what is under it and is the first process of a container. Nothing where
/// processes cannot be looked at this way, or the build runs its steps elsewhere.
fn steps_of(build: u32) -> Option<Vec<u32>> {
    let mut parents = BTreeMap::new();
    let mut firsts = Vec::new();
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let Some(process) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        // One that has just ended is not under anything.
        let Ok(status) = fs::read_to_string(entry.path().join("status")) else { continue };
        let (parent, is_first) = place_of(&status)?;
        parents.insert(process, parent);
        if is_first {
            firsts.push(process);
        }
    }
    let is_podman =
        fs::read_to_string(format!("/proc/{build}/comm")).is_ok_and(|name| name.trim() == "podman");
    let is_under = |process: &u32| {
        std::iter::successors(Some(*process), |at| parents.get(at).copied()).any(|above| above == build)
    };
    is_podman.then(|| firsts.into_iter().filter(is_under).collect())
}

/// A process's parent, and whether it is the first of a container, from its `status` in `/proc`.
fn place_of(status: &str) -> Option<(u32, bool)> {
    let field = |name: &str| status.lines().find_map(|line| line.strip_prefix(name));
    let numbers: Vec<&str> = field("NSpid:")?.split_whitespace().collect();
    Some((field("PPid:")?.trim().parse().ok()?, numbers.len() > 1 && numbers.last() == Some(&"1")))
}

/// Variables that the runtime itself would act on.
fn is_of_the_runtime(name: &str) -> bool {
    let prefixes = ["XDG_", "CONTAINER", "DOCKER", "PODMAN", "BUILD", "REGISTRY", "STORAGE_", "LD_", "DYLD_"];
    ["PATH", "HOME", "TMPDIR", "USER"].contains(&name)
        || name.to_ascii_uppercase().ends_with("_PROXY")
        || prefixes.iter().any(|prefix| name.starts_with(prefix))
}

fn piped(command: &mut Command) -> io::Result<Child> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
}

/// Give all a program prints to `hear`, as it comes, and wait for its end.
fn heard(mut child: Child, hear: &(dyn Fn(Kind, &[u8]) + Sync)) -> io::Result<ExitStatus> {
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let listen = |kind, output: Option<&mut dyn Read>| {
        output.map_or(Ok(()), |output| {
            in_parts(output, &mut |bytes| {
                hear(kind, bytes);
                Ok(())
            })
        })
    };
    thread::scope(|scope| {
        let errors = scope.spawn(move || {
            let mut stderr = stderr;
            listen(Kind::Stderr, stderr.as_mut().map(|output| output as &mut dyn Read))
        });
        let mut stdout = stdout;
        let output = listen(Kind::Stdout, stdout.as_mut().map(|output| output as &mut dyn Read));
        output.and(errors.join().unwrap_or(Ok(())))
    })?;
    child.wait()
}

fn in_parts(input: &mut dyn Read, give: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut buffer = vec![0; CHUNK];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => give(&buffer[..read])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
            Err(error) => return Err(error),
        }
    }
}

/// Write the files as an archive with the image's own place for the project in every name.
fn pack(files: &[(&Entry, PathBuf)], image: &Image, output: impl Write) -> io::Result<()> {
    let base = image.workdir.strip_prefix("/").unwrap_or(&image.workdir);
    let mut archive = tar::Builder::new(io::BufWriter::with_capacity(1 << 20, output));
    let folders: BTreeSet<&Path> =
        files.iter().flat_map(|(entry, _)| entry.path.ancestors().skip(1)).chain([Path::new("")]).collect();
    for folder in folders {
        let mut header = header_for(tar::EntryType::Directory, 0o755, 0, image.owner);
        // The trailing slash is what makes it a folder to every reader.
        archive.append_data(&mut header, base.join(folder).join(""), io::empty())?;
    }
    for (entry, from) in files {
        let name = base.join(&entry.path);
        match &entry.content {
            Content::Link { target } => {
                let mut header = header_for(tar::EntryType::Symlink, 0o777, entry.modified, image.owner);
                archive.append_link(&mut header, name, target)?;
            }
            Content::File { .. } => {
                let file = fs::File::open(from)?;
                let mode = entry.mode & 0o777;
                let mut header = header_for(tar::EntryType::Regular, mode, entry.modified, image.owner);
                header.set_size(file.metadata()?.len());
                archive.append_data(&mut header, name, file)?;
            }
        }
    }
    archive.into_inner()?.flush()
}

fn header_for(kind: tar::EntryType, mode: u32, modified: u64, owner: Owner) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_mode(mode);
    header.set_mtime(modified);
    header.set_uid(owner.uid);
    header.set_gid(owner.gid);
    header.set_size(0);
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_is_known_by_being_first_in_a_container() {
        let status =
            |numbers: &str| format!("Name:\tsh\nPid:\t70\nPPid:\t60\nNSpid:\t{numbers}\nThreads:\t1\n");
        assert_eq!(place_of(&status("70\t1")), Some((60, true)));
        assert_eq!(place_of(&status("70\t12")), Some((60, false)));
        assert_eq!(place_of(&status("1")), Some((60, false)), "the first of the machine itself");
        assert_eq!(place_of("Name:\tsh\n"), None);
    }
}

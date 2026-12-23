//! What runs containers: `podman` or `docker`, through their command line, which is the same for both.

use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Read, Write},
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use serde::Deserialize;

use crate::{
    dockerfile::DEFAULT_WORKDIR,
    failure::{Doing, Failure, Result},
    interrupt::{Active, Interrupts},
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
    id: String,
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
    pub env: &'a [String],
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
        command.args(args).stdin(Stdio::null());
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

    /// Build an environment. What the build says is shown while it runs when `verbose`, and else only when
    /// it fails.
    pub fn build(
        &self,
        dockerfile: &Path,
        context: &Path,
        arch: Option<&str>,
        verbose: bool,
        interrupts: &Interrupts,
    ) -> Result<Image> {
        let id_dir = tempfile::tempdir().doing(|| "no temporary folder".into())?;
        let id_file = id_dir.path().join("image");
        let output = || if verbose { Stdio::inherit() } else { Stdio::piped() };
        let child = self
            .command(&["build", "--label", LABEL])
            .args(platform(arch))
            .arg("--file")
            .arg(dockerfile)
            .arg("--iidfile")
            .arg(&id_file)
            .arg(context)
            .stdout(if verbose { io::stderr().into() } else { Stdio::piped() })
            .stderr(output())
            .spawn()
            .doing(|| format!("{} could not be started", self.program))?;
        let built = interrupts
            .during(Active::Program(child.id()), || child.wait_with_output())
            .doing(|| "the build could not be followed".into())?;
        interrupts.check()?;
        if !built.status.success() {
            let said = [built.stdout, built.stderr].concat();
            return Err(Failure::Build((!verbose).then(|| String::from_utf8_lossy(&said).trim().to_owned())));
        }
        let id = fs::read_to_string(&id_file).doing(|| "the image has no id".into())?.trim().to_owned();
        self.describe(id)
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
        for variable in asked.env {
            command.args(["--env", variable]);
        }
        // The job is what was typed, whatever the image would start by itself.
        command.args(["--entrypoint", ""]).arg(&asked.image.id).args(asked.command);
        self.ask("making the container", &mut command)?;
        Ok(Container { runtime: self.clone(), name: asked.name.to_owned() })
    }
}

impl Container {
    /// Put the project's files in, over what the image has there.
    pub fn put(&self, root: &Path, files: &BTreeSet<&PathBuf>, image: &Image) -> Result<()> {
        let sending = || "the files could not be sent".to_owned();
        let mut child = self
            .runtime
            .command(&["cp", "-", &format!("{}:/", self.name)])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .doing(sending)?;
        let written = child.stdin.take().map_or(Ok(()), |input| pack(root, files, image, input));
        let output = child.wait_with_output().doing(sending)?;
        // Why it stopped reading says more than that it did.
        if !output.status.success() {
            return Err(Failure::Runtime { doing: "sending the files", said: said(&output) });
        }
        written.doing(sending)
    }

    /// Run the command to its end, its output going where this program's does. Answers its exit code.
    pub fn start(&self) -> Result<u8> {
        let status = self
            .runtime
            .command(&["start", "--attach", &self.name])
            // A Ctrl-C is for this program, which stops the container: this one goes on to say how it ended.
            .process_group(0)
            .status()
            .doing(|| "the job could not be started".into())?;
        Ok(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(u8::MAX))
    }

    /// Copy a file or folder out, into the folder `into`. Answers whether it was there.
    pub fn take(&self, path: &Path, into: &Path) -> Result<bool> {
        let taking = || format!("{} could not be copied out", path.display());
        let mut child = self
            .runtime
            .command(&["cp", &format!("{}:{}", self.name, path.display()), "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .doing(taking)?;
        let archive = tempfile::tempfile().and_then(|mut file| {
            if let Some(mut output) = child.stdout.take() {
                io::copy(&mut output, &mut file)?;
            }
            io::Seek::rewind(&mut file)?;
            Ok(file)
        });
        if !child.wait().doing(taking)?.success() {
            return Ok(false);
        }
        fs::create_dir_all(into).doing(taking)?;
        tar::Archive::new(archive.doing(taking)?).unpack(into).doing(taking)?;
        Ok(true)
    }

    /// Ask it to end, without waiting for that.
    pub fn stop(&self) {
        self.tell(&["stop", "--time", STOP_SECONDS, &self.name]);
    }

    pub fn kill(&self) {
        self.tell(&["kill", &self.name]);
    }

    fn tell(&self, args: &[&str]) {
        let told =
            self.runtime.command(args).process_group(0).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        if let Err(error) = told {
            eprintln!("offload: the job could not be stopped: {error}");
        }
    }

    pub fn remove(&self) {
        let removed = self.runtime.ask("removing", &mut self.runtime.command(&["rm", "--force", &self.name]));
        if let Err(failure) = removed {
            eprintln!("offload: the container {} is left: {failure}", self.name);
        }
    }
}

/// Write the files as an archive with the image's own place for the project in every name.
fn pack(root: &Path, files: &BTreeSet<&PathBuf>, image: &Image, output: impl Write) -> io::Result<()> {
    let base = image.workdir.strip_prefix("/").unwrap_or(&image.workdir);
    let mut archive = tar::Builder::new(io::BufWriter::with_capacity(1 << 20, output));
    let folders: BTreeSet<&Path> =
        files.iter().flat_map(|file| file.ancestors().skip(1)).chain([Path::new("")]).collect();
    for folder in folders {
        let mut header = header_for(tar::EntryType::Directory, 0o755, 0, image.owner);
        // The trailing slash is what makes it a folder to every reader.
        archive.append_data(&mut header, base.join(folder).join(""), io::empty())?;
    }
    for file in files {
        append(&mut archive, &root.join(file), &base.join(file), image.owner)?;
    }
    archive.into_inner()?.flush()
}

/// Read whole before it is written, so that a file that grows meanwhile does not break the archive. One that is
/// gone by now is left out, as if it was gone before.
fn append(archive: &mut tar::Builder<impl Write>, from: &Path, name: &Path, owner: Owner) -> io::Result<()> {
    let absent = |error: io::Error| if error.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(error) };
    let found = match from.symlink_metadata() {
        Ok(found) => found,
        Err(error) => return absent(error),
    };
    let modified = u64::try_from(found.mtime()).unwrap_or(0);
    if found.is_symlink() {
        let mut header = header_for(tar::EntryType::Symlink, 0o777, modified, owner);
        return archive.append_link(&mut header, name, fs::read_link(from)?);
    }
    // A socket or a pipe is nobody's source.
    if !found.is_file() {
        return Ok(());
    }
    let mut content = Vec::new();
    if let Err(error) = fs::File::open(from).and_then(|mut file| file.read_to_end(&mut content)) {
        return absent(error);
    }
    let mut header = header_for(tar::EntryType::Regular, found.mode() & 0o777, modified, owner);
    header.set_size(content.len() as u64);
    archive.append_data(&mut header, name, content.as_slice())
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

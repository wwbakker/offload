//! The program itself, with real containers. Skipped, and said so, where no podman or docker answers.

use std::{
    fs,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::Path,
    process::{Child, Command, Output, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

const IMAGE: &str = "docker.io/library/alpine:3";

fn runtime() -> Option<&'static str> {
    static FOUND: OnceLock<Option<&'static str>> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let found = ["podman", "docker"].into_iter().find(|program| {
            Command::new(program)
                .args(["version", "--format", "{{.Server.Version}}"])
                .output()
                .is_ok_and(|answer| answer.status.success())
        });
        match found {
            Some(runtime) => build_what_is_shared(runtime),
            None => eprintln!("skipped: no podman or docker answers"),
        }
        found
    })
}

/// What the environments here have in common is there before any test. Built for several at the same time it is
/// there more than once, and Podman then builds what comes after it once more: see the limits in the design.
fn build_what_is_shared(runtime: &str) {
    let dir = project(&[("Dockerfile", &format!("FROM {IMAGE}\nWORKDIR /work\n"))]);
    let built =
        Command::new(runtime).args(["build", "--quiet", "."]).current_dir(dir.path()).output().unwrap();
    assert!(built.status.success(), "{built:?}");
}

fn project(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    dir
}

/// A service of the test's own, which is started by the first job and ends with the test.
struct Machine {
    home: TempDir,
}

impl Machine {
    fn new(slots: usize) -> Self {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("config")).unwrap();
        fs::write(home.path().join("config/machine.toml"), format!("slots = {slots}")).unwrap();
        Self { home }
    }

    fn command(&self, dir: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_offload"));
        command.args(args).current_dir(dir).env("OFFLOAD_HOME", self.home.path());
        // Never the real network: a test must not give work to somebody's machines. There is none, or a pretended one.
        command.env("OFFLOAD_TAILSCALE", self.home.path().join("tailscale"));
        command
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Command {
        self.command(dir, &[&["run"], args].concat())
    }

    fn ran(&self, dir: &Path, args: &[&str]) -> Output {
        self.run(dir, args).output().unwrap()
    }

    fn told(&self, args: &[&str]) -> Output {
        self.command(self.home.path(), args).output().unwrap()
    }

    /// The jobs, as id and state.
    fn list(&self) -> Vec<(String, String)> {
        let lines = text(&self.told(&["list"]).stdout);
        let cells = |line: &str| line.split("  ").map(str::trim).map(str::to_owned).collect::<Vec<_>>();
        lines
            .lines()
            .map(cells)
            .filter(|row| row.len() > 2)
            .map(|row| (row[0].clone(), row[1].clone()))
            .collect()
    }

    fn configure(&self, config: &str) {
        fs::write(self.home.path().join("config/machine.toml"), config).unwrap();
    }

    fn kill_service(&self, signal: &str) {
        let Ok(pid) = fs::read_to_string(self.home.path().join("state/service.lock")) else { return };
        let _ = Command::new("kill").args([signal, pid.trim()]).status();
        until("the service is gone", || {
            !Command::new("kill").args(["-0", pid.trim()]).stderr(Stdio::null()).status().unwrap().success()
        });
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.kill_service("-TERM");
    }
}

fn until(what: &str, mut holds: impl FnMut() -> bool) {
    let since = Instant::now();
    while !holds() {
        assert!(since.elapsed() < Duration::from_secs(25), "not after 25 seconds: {what}");
        thread::sleep(Duration::from_millis(30));
    }
}

/// A job that says `up` and goes on until it is stopped, or the file `/tmp/go` is in it.
const LASTS: &str = "trap 'echo ending; exit 0' TERM; echo up; while [ ! -e /tmp/go ]; do sleep 0.1; done; echo went on; exit 4";

fn containers(id: &str) -> String {
    let runtime = runtime().unwrap();
    let name = format!("name=offload-{id}");
    text(&Command::new(runtime).args(["ps", "-aq", "--filter", &name]).output().unwrap().stdout)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

fn image_config(rest: &str) -> String {
    format!("image = \"{IMAGE}\"\n{rest}")
}

#[test]
fn output_and_exit_code_are_the_commands_own() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(8);
    let dir = project(&[("a", "from here")]);
    let done =
        machine.ran(dir.path(), &["--image", IMAGE, "--", "sh", "-c", "cat a; echo wrong >&2; exit 7"]);
    assert_eq!(done.status.code(), Some(7), "{done:?}");
    assert_eq!(text(&done.stdout), "from here");
    assert_eq!(text(&done.stderr), "wrong");
}

#[test]
fn what_a_job_writes_is_not_seen_here_but_for_its_results() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(8);
    let dir = project(&[("offload.toml", &image_config("")), ("a", "before")]);
    let script = "echo after > a; mkdir -p out/deep; echo result > out/deep/r; echo one > sole";
    let done = machine.ran(
        dir.path(),
        &["--out", "out/deep", "--out", "./sole", "--out", "nothing", "--", "sh", "-c", script],
    );
    assert!(done.status.success(), "{done:?}");
    assert!(text(&done.stderr).contains("--out nothing: the job left nothing there"));
    assert_eq!(fs::read_to_string(dir.path().join("a")).unwrap(), "before");
    assert!(!dir.path().join("out").exists());

    let results = dir.path().join(".offload");
    let job = fs::read_dir(&results).unwrap().map(|entry| entry.unwrap().path()).find(|path| path.is_dir());
    let job = job.unwrap();
    assert_eq!(fs::read_to_string(job.join("out/deep/r")).unwrap(), "result\n");
    assert_eq!(fs::read_to_string(job.join("sole")).unwrap(), "one\n");
    assert_eq!(fs::read_to_string(results.join(".gitignore")).unwrap(), "*\n");
}

#[test]
fn setup_runs_again_only_when_its_own_files_change() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(8);
    // Different each time the tests run, so that nothing is left from the last.
    let unique = format!("{:?}", Instant::now());
    let config =
        image_config("[setup]\nrun = \"cat lock /proc/sys/kernel/random/uuid > made\"\nfiles = [\"lock\"]\n");
    let dir = project(&[("offload.toml", &config), ("lock", &unique), ("source", "1")]);
    let made = || {
        let done = machine.ran(dir.path(), &["--", "cat", "made"]);
        assert!(done.status.success(), "{done:?}");
        text(&done.stdout)
    };
    let first = made();
    fs::write(dir.path().join("source"), "2").unwrap();
    // Written again with the same in it: only its time is another.
    fs::write(dir.path().join("lock"), &unique).unwrap();
    assert_eq!(made(), first);
    fs::write(dir.path().join("lock"), format!("{unique} changed")).unwrap();
    assert_ne!(made(), first);
}

#[test]
fn jobs_that_start_together_build_their_environment_once() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(8);
    let setup =
        format!("sleep 1; echo '{:?}' > made; cat /proc/sys/kernel/random/uuid >> made", Instant::now());
    let config = image_config(&format!("[setup]\nrun = \"\"\"{setup}\"\"\"\n"));
    let checkouts = [(); 3].map(|()| project(&[("offload.toml", &config)]));
    let started = checkouts
        .each_ref()
        .map(|dir| machine.run(dir.path(), &["--", "cat", "made"]).stdout(Stdio::piped()).spawn().unwrap());
    let [one, two, three] = started.map(|job| text(&job.wait_with_output().unwrap().stdout));
    assert!(!one.is_empty());
    assert_eq!([&two, &three], [&one, &one]);
}

#[test]
fn a_dockerfile_says_the_place_and_the_user_and_does_not_see_what_is_included() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(8);
    let dockerfile = format!(
        "FROM {IMAGE}\nRUN adduser -D -u 1234 someone\nWORKDIR /home/someone/app\nCOPY . /seen\nUSER someone\n"
    );
    let dir = project(&[
        ("offload.Dockerfile", &dockerfile),
        ("offload.toml", "[files]\ninclude = [\".secret\"]"),
        (".secret", "s"),
        ("sub/a", "x"),
    ]);
    let script = "pwd; id -u; cat ../.secret; echo; ls -A /seen; echo more >> a; touch ../new && cat a";
    let done = machine.ran(&dir.path().join("sub"), &["--", "sh", "-c", script]);
    assert!(done.status.success(), "{done:?}");
    assert_eq!(
        text(&done.stdout),
        "/home/someone/app/sub\n1234\ns\noffload.Dockerfile\noffload.toml\nsub\nxmore",
        "{done:?}"
    );
}

#[test]
fn what_keeps_a_job_from_running_is_told_apart_from_its_own_failure() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(8);
    let dir = project(&[("a", "")]);
    let none = machine.ran(dir.path(), &["--", "true"]);
    assert_eq!(none.status.code(), Some(125));
    assert!(text(&none.stderr).contains("nothing says what to run in"), "{none:?}");

    let dir = project(&[("offload.toml", &image_config("[setup]\nrun = \"echo why it failed; exit 3\""))]);
    let unbuilt = machine.ran(dir.path(), &["--", "true"]);
    assert_eq!(unbuilt.status.code(), Some(125));
    assert!(text(&unbuilt.stderr).contains("why it failed"), "{unbuilt:?}");
}

#[test]
fn a_ctrl_c_lets_the_job_end_by_itself_and_leaves_no_container() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(8);
    let dir = project(&[]);
    let job = machine
        .run(dir.path(), &["--image", IMAGE, "--", "sh", "-c", LASTS])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    until("it runs", || machine.list().iter().any(|(_, state)| state == "running"));
    // Up to the trap.
    thread::sleep(Duration::from_millis(500));
    assert!(Command::new("kill").args(["-INT", &job.id().to_string()]).status().unwrap().success());
    let done = job.wait_with_output().unwrap();
    assert_eq!(done.status.code(), Some(130), "{done:?}");
    assert_eq!(text(&done.stdout), "up\nending");
    let (id, state) = machine.list().remove(0);
    assert_eq!(state, "stopped");
    assert_eq!(containers(&id), "");
}

#[test]
fn a_job_goes_on_without_its_caller_and_can_be_picked_up() {
    let Some(runtime) = runtime() else { return };
    let machine = Machine::new(8);
    let dir = project(&[]);
    let script = format!("echo kept > result; {LASTS}");
    let mut caller = machine
        .run(dir.path(), &["--image", IMAGE, "--out", "result", "--", "sh", "-c", &script])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    until("it runs", || machine.list().iter().any(|(_, state)| state == "running"));
    caller.kill().unwrap();
    caller.wait().unwrap();

    let id = machine.list().remove(0).0;
    let follower = machine.command(dir.path(), &["logs", &id]).stdout(Stdio::piped()).spawn().unwrap();
    until("it can be told to go on", || {
        let told =
            Command::new(runtime).args(["exec", &format!("offload-{id}"), "touch", "/tmp/go"]).output();
        told.unwrap().status.success()
    });
    let done = follower.wait_with_output().unwrap();
    assert_eq!(done.status.code(), Some(4), "{done:?}");
    assert_eq!(text(&done.stdout), "up\nwent on");
    let result = dir.path().join(".offload").join(&id).join("result");
    assert_eq!(fs::read_to_string(result).unwrap(), "kept\n");
    assert_eq!(machine.told(&["logs", &id]).stdout, done.stdout, "also after it ended");
    assert_eq!(machine.told(&["logs", "nosuch"]).status.code(), Some(125));
}

#[test]
fn jobs_wait_for_a_slot_and_one_that_waits_can_be_stopped() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(1);
    let dir = project(&[]);
    let started = |command: &[&str]| {
        let args = [&["--image", IMAGE, "--"], command].concat();
        let before = machine.list().len();
        let job =
            machine.run(dir.path(), &args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        until("it is taken", || machine.list().len() > before);
        job
    };
    let first = started(&["sh", "-c", LASTS]);
    until("the first runs", || machine.list().iter().any(|(_, state)| state == "running"));
    let waits = started(&["echo", "never"]);
    let last = started(&["echo", "last"]);
    let jobs = machine.list();
    let states: Vec<&str> = jobs.iter().map(|(_, state)| state.as_str()).collect();
    assert_eq!(states.iter().filter(|state| **state == "waiting").count(), 2, "{jobs:?}");

    let id_of = |said: &Output| text(&said.stderr).split_whitespace().nth(2).unwrap().to_owned();
    // Both waiting jobs are of this project, so which one is which is said by what their callers print.
    let waiting: Vec<String> =
        jobs.iter().filter(|(_, state)| state == "waiting").map(|(id, _)| id.clone()).collect();
    let journal =
        |id: &str| text(&fs::read(machine.home.path().join("state/jobs").join(id).join("journal")).unwrap());
    let next = waiting.iter().find(|id| journal(id).contains("\"ahead\":0")).unwrap();
    assert!(machine.told(&["stop", next]).status.success());
    let stopped = waits.wait_with_output().unwrap();
    assert_eq!((stopped.status.code(), text(&stopped.stdout)), (Some(130), String::new()));
    assert_eq!(&id_of(&stopped), next);

    let running = &machine.list().into_iter().find(|(_, state)| state == "running").unwrap().0;
    assert!(machine.told(&["stop", running]).status.success());
    assert_eq!(first.wait_with_output().unwrap().status.code(), Some(130));
    let done = last.wait_with_output().unwrap();
    assert_eq!((done.status.code(), text(&done.stdout)), (Some(0), "last".into()));
    assert!(text(&done.stderr).contains("1 job goes before it") && text(&done.stderr).contains("it is next"));
}

#[test]
fn a_service_that_is_killed_leaves_nothing_that_the_next_does_not_clean_up() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(8);
    let dir = project(&[("offload.toml", "[files]\ninclude = [\".secret\"]"), (".secret", "very secret")]);
    let args = ["--image", IMAGE, "--env", "TOKEN=hidden value", "--", "sh", "-c", LASTS];
    let caller = machine.run(dir.path(), &args).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    until("it runs", || machine.list().iter().any(|(_, state)| state == "running"));
    let id = machine.list().remove(0).0;
    machine.kill_service("-KILL");
    let done = caller.wait_with_output().unwrap();
    assert_eq!(done.status.code(), Some(125));
    assert!(text(&done.stderr).contains(&format!("offload logs {id}")), "{done:?}");
    assert_ne!(containers(&id), "");

    assert_eq!(machine.list(), [(id.clone(), "lost".to_owned())]);
    assert_eq!(containers(&id), "");
    for secret in ["very secret", "hidden value"] {
        let found = Command::new("grep").args(["-r", secret]).arg(machine.home.path()).output().unwrap();
        assert_eq!(text(&found.stdout), "", "{secret}");
    }
}

#[test]
fn a_service_that_ends_stops_its_jobs() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(8);
    let dir = project(&[]);
    let args = ["--image", IMAGE, "--", "sh", "-c", LASTS];
    let caller = machine.run(dir.path(), &args).stdout(Stdio::null()).spawn().unwrap();
    until("it runs", || machine.list().iter().any(|(_, state)| state == "running"));
    let id = machine.list().remove(0).0;
    machine.kill_service("-TERM");
    assert_ne!(caller.wait_with_output().unwrap().status.code(), Some(0));
    assert_eq!(containers(&id), "");
}

#[test]
fn a_job_ends_whenever_it_is_told_to() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(4);
    let dir = project(&[]);
    // The environment first, so that the times below are those of the job itself.
    assert!(machine.ran(dir.path(), &["--image", IMAGE, "--", "true"]).status.success());
    let started = || {
        let args = ["--image", IMAGE, "--", "sh", "-c", LASTS];
        machine.run(dir.path(), &args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    };
    let is = |state: &str| machine.list().iter().any(|(_, other)| other == state);
    let ends = |mut job: Child, when: &str| {
        assert!(Command::new("kill").args(["-INT", &job.id().to_string()]).status().unwrap().success());
        until(&format!("it has ended, told so {when}"), || job.try_wait().unwrap().is_some());
        let ended = job.wait().unwrap();
        // Told so before it listens, it is ended as any program is, and has asked for nothing yet.
        assert!(ended.code() == Some(130) || ended.signal() == Some(2), "{when}: {ended:?}");
        until(&format!("its job has too, {when}"), || {
            !["waiting", "preparing", "running"].into_iter().any(is)
        });
    };
    for part in 0..12 {
        let job = started();
        thread::sleep(Duration::from_millis(5 + 25 * part));
        ends(job, &format!("in part {part}"));
    }
    for (id, _) in machine.list() {
        assert_eq!(containers(&id), "");
    }
}

/// `running` is said just before the container starts. A runtime that is slow to start one makes that moment
/// last, and to stop a container that has not started does nothing.
#[test]
fn a_job_that_is_told_to_end_as_it_starts_does_end() {
    let Some(runtime) = runtime() else { return };
    let machine = Machine::new(1);
    let dir = project(&[]);
    let slow = machine.home.path().join("slow");
    fs::write(&slow, format!("#!/bin/sh\n[ \"$1\" = start ] && sleep 1\nexec {runtime} \"$@\"\n")).unwrap();
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).unwrap();
    let mut job = machine
        .run(dir.path(), &["--image", IMAGE, "--", "sh", "-c", LASTS])
        .env("OFFLOAD_RUNTIME", &slow)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    until("it runs", || machine.list().iter().any(|(_, state)| state == "running"));
    let id = machine.list().remove(0).0;
    assert!(machine.told(&["stop", &id]).status.success());
    until("it has ended", || job.try_wait().unwrap().is_some());
    assert_eq!(job.wait().unwrap().code(), Some(130));
    assert_eq!(containers(&id), "");
}

/// Podman that is told to end leaves the step running and its container behind.
#[test]
fn a_build_that_is_stopped_leaves_nothing() {
    if let Some(runtime) = runtime() {
        stop_a_build(runtime, "here");
    }
}

/// As it is on macOS, where the containers are in a virtual machine: `podman` only talks to a service.
#[cfg(target_os = "linux")]
#[test]
fn a_build_elsewhere_that_is_stopped_leaves_nothing() {
    if runtime() != Some("podman") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let socket = format!("unix://{}", dir.path().join("podman.sock").display());
    let mut service = Command::new("podman")
        .args(["system", "service", "--time", "0", &socket])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let far = dir.path().join("far");
    let script = format!(
        "#!/bin/sh\nif [ \"$1 $2\" = 'machine ssh' ]; then shift 2; exec sh -c \"$*\"; fi\n\
         exec podman --remote --url {socket} \"$@\"\n"
    );
    fs::write(&far, script).unwrap();
    fs::set_permissions(&far, fs::Permissions::from_mode(0o755)).unwrap();
    until("the service answers", || {
        Command::new(&far).arg("info").output().is_ok_and(|answer| answer.status.success())
    });
    let done = std::panic::catch_unwind(|| stop_a_build(far.to_str().unwrap(), "far"));
    service.kill().unwrap();
    service.wait().unwrap();
    done.unwrap();
}

fn stop_a_build(runtime: &str, name: &str) {
    let machine = Machine::new(1);
    let own = format!("offload-test-{name}-{}", std::process::id());
    let ask = |args: &[&str]| Command::new(runtime).args(args).output().unwrap();
    // A base of its own, whose name is in that of the build's container.
    let built = ask(&["tag", IMAGE, &own]);
    assert!(built.status.success(), "{built:?}");
    // A step of another user, that does not listen to being asked. Its time is what it is known by.
    let time = format!("7{}.{}", std::process::id(), name.len());
    let dockerfile = format!("FROM localhost/{own}\nUSER 1000\nRUN trap '' TERM INT; sleep {time}; true\n");
    let dir = project(&[("offload.Dockerfile", &dockerfile)]);
    // Seen from a container: a step may run in a virtual machine.
    let step = format!("^sleep {time}$");
    let step_runs = || ask(&["run", "--rm", "--pid=host", IMAGE, "pgrep", "-f", &step]).status.success();
    let mut job = machine.run(dir.path(), &["--", "true"]).env("OFFLOAD_RUNTIME", runtime).spawn().unwrap();
    until("the step runs", step_runs);
    assert!(Command::new("kill").args(["-INT", &job.id().to_string()]).status().unwrap().success());
    until("it has ended", || job.try_wait().unwrap().is_some());
    assert_eq!(job.wait().unwrap().code(), Some(130));
    let still_runs = step_runs();
    let left = ask(&["ps", "-a", "--external", "--filter", &format!("name={own}"), "-q"]);
    ask(&["untag", &own]);
    assert!(!still_runs);
    assert_eq!(text(&left.stdout), "");
}

/// Not run by itself: it adds a service to the system it runs on, under a name of its own, and takes it away.
#[test]
#[ignore = "installs a service for the current user"]
fn an_installed_service_runs_the_jobs_and_is_restarted() {
    if runtime().is_none() {
        return;
    }
    let machine = Machine::new(1);
    let dir = project(&[]);
    let hello = || {
        let done = machine.ran(dir.path(), &["--image", IMAGE, "--", "echo", "hello"]);
        assert_eq!((done.status.code(), text(&done.stdout)), (Some(0), "hello".into()), "{done:?}");
    };
    let pid =
        || fs::read_to_string(machine.home.path().join("state/service.lock")).unwrap().trim().to_owned();
    let parent = || {
        let asked = Command::new("ps").args(["-o", "ppid=", "-p", &pid()]).output().unwrap();
        let parent = text(&asked.stdout).trim().to_owned();
        text(&Command::new("ps").args(["-o", "comm=", "-p", &parent]).output().unwrap().stdout)
    };
    let by_the_system = || ["systemd", "/sbin/launchd", "launchd"].contains(&parent().trim());

    // In place of one that was started by a job.
    hello();
    let first = pid();
    let installed = machine.told(&["serve", "--install"]);
    let done = std::panic::catch_unwind(|| {
        assert!(installed.status.success(), "{installed:?}");
        assert!(pid() != first && by_the_system());
        hello();
        // After a crash the system starts it again; after an end that was asked for, the next job does.
        let second = pid();
        machine.kill_service("-KILL");
        until("it is started again", || pid() != second);
        hello();
        let third = pid();
        machine.kill_service("-TERM");
        hello();
        assert!(pid() != third && by_the_system());
        // Not while there is work.
        let mut job = machine
            .run(dir.path(), &["--image", IMAGE, "--", "sh", "-c", LASTS])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        until("it runs", || machine.list().iter().any(|(_, state)| state == "running"));
        assert_eq!(machine.told(&["serve", "--install"]).status.code(), Some(125));
        let id = machine.list().into_iter().find(|(_, state)| state == "running").unwrap().0;
        assert!(machine.told(&["stop", &id]).status.success());
        job.wait().unwrap();
        // A second time over the first.
        until("its slot is free", || machine.told(&["serve", "--install"]).status.success());
        hello();
    });
    let undone = machine.told(&["serve", "--uninstall"]);
    done.unwrap();
    assert!(undone.status.success(), "{undone:?}");
    assert_eq!(machine.told(&["serve", "--uninstall"]).status.code(), Some(0));
    hello();
    assert!(!machine.home.path().join("state/installed").exists());
}

/// Two machines on this one, `desk` and `mac`, each with an address of its own and a Tailscale that is only a script.
/// That takes addresses that macOS does not have by itself.
#[cfg(target_os = "linux")]
mod between_machines {
    use std::{
        net::TcpStream,
        sync::atomic::{AtomicU8, Ordering},
    };

    use super::*;

    const ME: (u8, &str) = (1, "me@example.com");
    const FRIEND: (u8, &str) = (2, "friend@example.com");

    struct Pair {
        desk: Machine,
        mac: Machine,
    }

    /// `desk` is of `who`, and `mac` is mine.
    fn pair(who: (u8, &str), desk_config: &str, mac_config: &str) -> Pair {
        static PAIRS: AtomicU8 = AtomicU8::new(1);
        let [_, _, high, low] = std::process::id().to_be_bytes();
        let pair = PAIRS.fetch_add(1, Ordering::Relaxed);
        let (desk_address, mac_address) = (
            format!("127.{}.{low}.{pair}", 100 + high % 100),
            format!("127.{}.{low}.{}", 100 + high % 100, pair + 100),
        );
        let pair = Pair { desk: Machine::new(1), mac: Machine::new(1) };
        let node = |name: &str, user: u8, address: &str| {
            format!(
                r#"{{"DNSName": "{name}.x.ts.net.", "OS": "linux", "UserID": {user}, "TailscaleIPs": ["{address}"], "Online": true}}"#
            )
        };
        let desk = node("desk", who.0, &desk_address);
        let mac = node("mac", ME.0, &mac_address);
        for (machine, own, other) in [(&pair.desk, &desk, &mac), (&pair.mac, &mac, &desk)] {
            let home = machine.home.path();
            let status =
                format!(r#"{{"BackendState": "Running", "Self": {own}, "Peer": {{"other": {other}}}}}"#);
            fs::write(home.join("status"), status).unwrap();
            let caller = format!(
                r#"{{"Node": {{"Name": "desk.x.ts.net.", "User": {}}}, "UserProfile": {{"LoginName": "{}"}}}}"#,
                who.0, who.1
            );
            fs::write(home.join("whois"), caller).unwrap();
            fs::write(home.join("tailscale"), format!("#!/bin/sh\nexec cat '{}'/$1\n", home.display()))
                .unwrap();
            fs::set_permissions(home.join("tailscale"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        pair.desk.configure(desk_config);
        pair.mac.configure(mac_config);
        // Its service is there before anybody calls.
        assert!(pair.mac.told(&["list", "--on", "here"]).status.success());
        if mac_config.contains("shared = true") {
            until("mac listens", || TcpStream::connect((mac_address.as_str(), 7664)).is_ok());
        }
        pair
    }

    #[test]
    fn a_job_runs_on_the_other_machine_as_it_would_here() {
        if runtime().is_none() {
            return;
        }
        let Pair { desk, mac } = pair(ME, "slots = 0", "slots = 2\nshared = true");
        let config = format!("image = \"{IMAGE}\"\n[files]\ninclude = [\".secret\"]\n");
        let dir = project(&[("offload.toml", &config), ("source", "from desk"), (".secret", "very secret")]);
        let script = "cat source .secret; echo $NAME; echo made > result; exit 3";
        let args = ["--out", "result", "--env", "NAME=value", "--", "sh", "-c", script];
        let done = desk.ran(dir.path(), &args);
        assert_eq!(done.status.code(), Some(3), "{done:?}");
        assert_eq!(text(&done.stdout), "from deskvery secretvalue");
        assert!(text(&done.stderr).contains("on mac"), "{done:?}");
        let [(id, state)] = mac.list().try_into().unwrap();
        assert_eq!(state, "exit 3");
        let result = dir.path().join(".offload").join(&id).join("result");
        assert_eq!(fs::read_to_string(&result).unwrap(), "made\n");
        // Where it is, is found out, and its results come back to the project from anywhere.
        fs::remove_file(&result).unwrap();
        let again = desk.told(&["logs", &id]);
        assert_eq!((again.status.code(), &again.stdout), (Some(3), &done.stdout));
        assert_eq!(fs::read_to_string(&result).unwrap(), "made\n");
        assert!(text(&desk.told(&["list"]).stdout).starts_with(&format!("{id}  mac  exit 3")));
        let found = Command::new("grep").args(["-r", "very secret"]).arg(mac.home.path()).output().unwrap();
        assert_eq!(text(&found.stdout), "", "it is not kept there");
        // This one says itself that it takes nothing.
        let refused = desk.ran(dir.path(), &["--on", "desk", "--", "true"]);
        assert_eq!(refused.status.code(), Some(125));
        assert!(text(&refused.stderr).contains("takes no jobs"), "{refused:?}");
    }

    #[test]
    fn a_job_goes_where_there_is_room_and_goes_on_without_its_caller() {
        if runtime().is_none() {
            return;
        }
        let Pair { desk, mac } = pair(ME, "slots = 1", "slots = 1\nshared = true");
        let dir = project(&[]);
        let start = || {
            let args = ["--image", IMAGE, "--", "sh", "-c", LASTS];
            desk.run(dir.path(), &args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
        };
        let on = |machine: &str| {
            let jobs = text(&desk.told(&["list", "--on", machine]).stdout);
            jobs.contains("running").then(|| jobs.split_whitespace().next().unwrap().to_owned())
        };
        let mut first = start();
        until("it runs here, as both are free", || on("here").is_some());
        let mut second = start();
        until("it runs on mac", || on("mac").is_some());
        let shown = text(&desk.told(&["machines"]).stdout);
        assert_eq!(shown.matches("0 of 1 slots free").count(), 2, "{shown}");

        second.kill().unwrap();
        second.wait().unwrap();
        let id = on("mac").unwrap();
        assert!(desk.told(&["stop", &id]).status.success());
        assert_eq!(desk.told(&["logs", &id]).status.code(), Some(130));
        assert_eq!(containers(&id), "");
        // As does a Ctrl-C, over there.
        let mut third = start();
        until("it runs on mac", || on("mac").is_some());
        assert!(Command::new("kill").args(["-INT", &third.id().to_string()]).status().unwrap().success());
        assert_eq!(third.wait().unwrap().code(), Some(130));
        until("it was stopped there", || {
            mac.list().iter().filter(|(_, state)| state == "stopped").count() == 2
        });

        // When it is gone, what waits for it is told.
        let mut last = start();
        until("it runs on mac", || on("mac").is_some());
        mac.kill_service("-KILL");
        assert_eq!(last.wait().unwrap().code(), Some(125));
        assert!(text(&desk.told(&["machines"]).stdout).contains("does not answer"));
        assert!(desk.told(&["stop", &on("here").unwrap()]).status.success());
        assert_eq!(first.wait().unwrap().code(), Some(130));
        // For the next service there to clean up.
        assert!(mac.told(&["list", "--on", "here"]).status.success());
    }

    #[test]
    fn jobs_that_start_together_do_not_all_choose_the_same_machine() {
        if runtime().is_none() {
            return;
        }
        let Pair { desk, mac } = pair(ME, "slots = 2", "slots = 2\nshared = true");
        let dir = project(&[]);
        let jobs = [(); 4].map(|()| {
            let args = ["--image", IMAGE, "--", "sleep", "1"];
            desk.run(dir.path(), &args).stderr(Stdio::null()).spawn().unwrap()
        });
        assert!(jobs.into_iter().all(|mut job| job.wait().unwrap().success()));
        assert_eq!(mac.list().len(), 2);
    }

    #[test]
    fn who_is_not_let_in_gets_nothing_and_who_is_sees_only_what_is_theirs() {
        if runtime().is_none() {
            return;
        }
        let Pair { desk, mac } = pair(FRIEND, "slots = 0", "slots = 2\nshared = true");
        let dir = project(&[]);
        let hello = ["--image", IMAGE, "--", "echo", "hello"];
        assert!(mac.ran(dir.path(), &[&["--on", "here"], hello.as_slice()].concat()).status.success());
        let mine = mac.list().remove(0).0;
        let on_mac = [&["--on", "mac"], hello.as_slice()].concat();
        let refused = desk.ran(dir.path(), &on_mac);
        assert_eq!(refused.status.code(), Some(125));
        assert!(text(&refused.stderr).contains("does not let you in"), "{refused:?}");
        assert_eq!(desk.told(&["list", "--on", "mac"]).status.code(), Some(125));

        mac.configure("slots = 2\nshared = true\nallow = [\"friend@example.com\"]");
        // Somebody else's machine is not given anything by itself.
        assert_eq!(desk.ran(dir.path(), &hello).status.code(), Some(125));
        assert!(!text(&desk.told(&["machines"]).stdout).contains("mac"));
        let done = desk.ran(dir.path(), &on_mac);
        assert_eq!((done.status.code(), text(&done.stdout)), (Some(0), "hello".into()), "{done:?}");
        let seen = text(&desk.told(&["list", "--on", "mac"]).stdout);
        assert!(seen.lines().count() == 1 && !seen.contains(&mine), "{seen}");
        for ask in ["logs", "stop"] {
            let answer = desk.told(&[ask, &mine, "--on", "mac"]);
            assert_eq!((answer.status.code(), text(&answer.stdout)), (Some(125), String::new()));
        }
        desk.configure("slots = 0\nuse = [\"mac\"]");
        assert!(desk.ran(dir.path(), &hello).status.success());

        mac.configure("slots = 2\nallow = [\"friend@example.com\"]");
        let refused = desk.ran(dir.path(), &on_mac);
        assert!(text(&refused.stderr).contains("does not take jobs of other machines"), "{refused:?}");
    }
}

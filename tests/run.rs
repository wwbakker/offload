//! The program itself, with real containers. Skipped, and said so, where no podman or docker answers.

use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

const IMAGE: &str = "docker.io/library/alpine:3";

fn runtime() -> Option<&'static str> {
    let found = ["podman", "docker"].into_iter().find(|program| {
        Command::new(program)
            .args(["version", "--format", "{{.Server.Version}}"])
            .output()
            .is_ok_and(|answer| answer.status.success())
    });
    if found.is_none() {
        eprintln!("skipped: no podman or docker answers");
    }
    found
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

fn offload(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_offload"));
    command.arg("run").args(args).current_dir(dir);
    command
}

fn ran(dir: &Path, args: &[&str]) -> Output {
    offload(dir, args).output().unwrap()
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
    let dir = project(&[("a", "from here")]);
    let done = ran(dir.path(), &["--image", IMAGE, "--", "sh", "-c", "cat a; echo wrong >&2; exit 7"]);
    assert_eq!(done.status.code(), Some(7), "{done:?}");
    assert_eq!(text(&done.stdout), "from here");
    assert_eq!(text(&done.stderr), "wrong");
}

#[test]
fn what_a_job_writes_is_not_seen_here_but_for_its_results() {
    if runtime().is_none() {
        return;
    }
    let dir = project(&[("offload.toml", &image_config("")), ("a", "before")]);
    let script = "echo after > a; mkdir -p out/deep; echo result > out/deep/r; echo one > sole";
    let done = ran(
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
    // Different each time the tests run, so that nothing is left from the last.
    let unique = format!("{:?}", Instant::now());
    let config =
        image_config("[setup]\nrun = \"cat lock /proc/sys/kernel/random/uuid > made\"\nfiles = [\"lock\"]\n");
    let dir = project(&[("offload.toml", &config), ("lock", &unique), ("source", "1")]);
    let made = || {
        let done = ran(dir.path(), &["--", "cat", "made"]);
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
    let setup =
        format!("sleep 1; echo '{:?}' > made; cat /proc/sys/kernel/random/uuid >> made", Instant::now());
    let config = image_config(&format!("[setup]\nrun = \"\"\"{setup}\"\"\"\n"));
    let checkouts = [(); 3].map(|()| project(&[("offload.toml", &config)]));
    let started = checkouts
        .each_ref()
        .map(|dir| offload(dir.path(), &["--", "cat", "made"]).stdout(Stdio::piped()).spawn().unwrap());
    let [one, two, three] = started.map(|job| text(&job.wait_with_output().unwrap().stdout));
    assert!(!one.is_empty());
    assert_eq!([&two, &three], [&one, &one]);
}

#[test]
fn a_dockerfile_says_the_place_and_the_user_and_does_not_see_what_is_included() {
    if runtime().is_none() {
        return;
    }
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
    let done = ran(&dir.path().join("sub"), &["--", "sh", "-c", script]);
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
    let dir = project(&[("a", "")]);
    let none = ran(dir.path(), &["--", "true"]);
    assert_eq!(none.status.code(), Some(125));
    assert!(text(&none.stderr).contains("nothing says what to run in"), "{none:?}");

    let dir = project(&[("offload.toml", &image_config("[setup]\nrun = \"echo why it failed; exit 3\""))]);
    let unbuilt = ran(dir.path(), &["--", "true"]);
    assert_eq!(unbuilt.status.code(), Some(125));
    assert!(text(&unbuilt.stderr).contains("why it failed"), "{unbuilt:?}");
}

#[test]
fn a_job_that_is_stopped_leaves_no_container() {
    let Some(runtime) = runtime() else { return };
    let dir = project(&[]);
    let marker = format!("offload-test-{}", std::process::id());
    let script = format!("trap 'echo {marker} ending; exit 0' TERM; echo up; while :; do sleep 0.1; done");
    let mut child = offload(dir.path(), &["--image", IMAGE, "--", "sh", "-c", &script])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut output, &mut line).unwrap();
    assert_eq!(line, "up\n");

    let started = Instant::now();
    assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
    while child.try_wait().unwrap().is_none() {
        assert!(started.elapsed() < Duration::from_secs(20), "it did not stop");
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(child.wait().unwrap().code(), Some(130));
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut output, &mut rest).unwrap();
    assert_eq!(rest.trim(), format!("{marker} ending"));

    let left =
        Command::new(runtime).args(["ps", "-a", "--no-trunc", "--format", "{{.Command}}"]).output().unwrap();
    assert!(!text(&left.stdout).contains(&marker), "{left:?}");
}

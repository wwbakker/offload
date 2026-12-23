//! One job, from its files to its results.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{
    cli::RunArgs,
    config::{Asked, Environment, Setup, is_inside},
    dockerfile,
    failure::{Doing, Failure, Result},
    files::{self, RESULTS_DIR, Selection},
    interrupt::{Active, Interrupts},
    project::{self, Project},
    runtime::{Container, Creating, Image, Runtime},
    turn,
};

/// How many of the names that were left out are said.
const NAMED: usize = 6;
/// 128 and the number of the signal, as a shell says it.
const INTERRUPTED: u8 = 130;

fn say(line: &str) {
    eprintln!("offload: {line}");
}

pub fn run(args: &RunArgs) -> Result<u8> {
    if let Some(outside) = args.out.iter().find(|path| !is_inside(path)) {
        return Err(Failure::OutOutside(outside.clone()));
    }
    let interrupts = Interrupts::listen()?;
    match job(args, &interrupts) {
        Err(Failure::Interrupted) => Ok(INTERRUPTED),
        ended => ended,
    }
}

fn job(args: &RunArgs, interrupts: &Interrupts) -> Result<u8> {
    let project = project::find(asked(args))?;
    let runtime = Runtime::find()?;
    let chosen = files::collect(&project.root, &project.config.files, say)?;
    if let Some(line) = left_out_line(&chosen.left_out) {
        say(&line);
    }
    let image = environment(&runtime, &project, &chosen, args.verbose, interrupts)?;
    interrupts.check()?;

    let id = job_id();
    let container = runtime.create(&Creating {
        image: &image,
        name: &format!("offload-{id}"),
        arch: project.config.arch.as_deref(),
        workdir: &image.workdir.join(&project.inside),
        env: &args.env,
        command: &args.command,
    })?;
    let ended = in_container(&container, &image, &project, &chosen, args, &id, interrupts);
    container.remove();
    ended
}

fn in_container(
    container: &Container,
    image: &Image,
    project: &Project,
    chosen: &Selection,
    args: &RunArgs,
    id: &str,
    interrupts: &Interrupts,
) -> Result<u8> {
    let all: BTreeSet<&PathBuf> = chosen.source.iter().chain(&chosen.included).collect();
    container.put(&project.root, &all, image)?;
    interrupts.check()?;
    let code = interrupts.during(Active::Container(container.clone()), || container.start())?;
    interrupts.check()?;
    if !args.out.is_empty() {
        keep_results(container, &image.workdir, &project.root, &args.out, id)?;
    }
    Ok(code)
}

fn asked(args: &RunArgs) -> Asked {
    match (&args.image, &args.dockerfile) {
        (Some(image), _) => Asked::Image(image.clone()),
        // Typed, so from where it was typed.
        (None, Some(path)) => Asked::Dockerfile(std::path::absolute(path).unwrap_or_else(|_| path.clone())),
        (None, None) => Asked::Nothing,
    }
}

/// Have the environment built, or found as it was built before.
fn environment(
    runtime: &Runtime,
    project: &Project,
    chosen: &Selection,
    verbose: bool,
    interrupts: &Interrupts,
) -> Result<Image> {
    let staged = tempfile::tempdir().doing(|| "no temporary folder".into())?;
    let context = staged.path().join("context");
    fs::create_dir(&context).doing(|| "the build has no folder".into())?;
    let (dockerfile, text) = match &project.config.environment {
        Environment::Dockerfile(path) => {
            stage(&project.root, &context, chosen.source.iter())?;
            let path = project.root.join(path);
            let text = fs::read_to_string(&path).doing(|| format!("{} could not be read", path.display()))?;
            (path, text)
        }
        Environment::Image { image, setup } => {
            let copied =
                setup.as_ref().map_or_else(|| Ok(Vec::new()), |setup| setup_files(setup, &chosen.source))?;
            stage(&project.root, &context, copied.into_iter())?;
            let path = staged.path().join("Dockerfile");
            let text = dockerfile::generate(image, setup.as_ref());
            fs::write(&path, &text).doing(|| "the Dockerfile could not be written".into())?;
            (path, text)
        }
    };
    let _turn = turn::wait(&text, interrupts, say)?;
    runtime.build(&dockerfile, &context, project.config.arch.as_deref(), verbose, interrupts)
}

/// The files setup may read: those it names, and those in the folders it names.
fn setup_files<'a>(setup: &Setup, source: &'a BTreeSet<PathBuf>) -> Result<Vec<&'a PathBuf>> {
    setup.files.iter().try_fold(Vec::new(), |mut all, named| {
        let before = all.len();
        all.extend(source.iter().filter(|file| file.starts_with(named)));
        if all.len() == before { Err(Failure::SetupFileMissing(named.clone())) } else { Ok(all) }
    })
}

/// Copy files for the build to read. All get one time: when a file was last written is no reason to build
/// again, only what is in it.
fn stage<'a>(root: &Path, context: &Path, files: impl Iterator<Item = &'a PathBuf>) -> Result<()> {
    let when = UNIX_EPOCH + Duration::from_secs(946_684_800);
    for file in files {
        let (from, to) = (root.join(file), context.join(file));
        let copying = || format!("{} could not be copied for the build", from.display());
        if let Some(folder) = to.parent() {
            fs::create_dir_all(folder).doing(copying)?;
        }
        let found = from.symlink_metadata().doing(copying)?;
        if found.is_symlink() {
            fs::read_link(&from)
                .and_then(|to_what| std::os::unix::fs::symlink(to_what, &to))
                .doing(copying)?;
        } else if found.is_file() {
            fs::copy(&from, &to).doing(copying)?;
            // A file that may not be written cannot be given a time either; it then has its own.
            let _ = fs::File::options().append(true).open(&to).and_then(|copy| copy.set_modified(when));
        }
    }
    Ok(())
}

/// Copy the results into a folder of the job's own, which git does not see.
fn keep_results(
    container: &Container,
    workdir: &Path,
    root: &Path,
    wanted: &[PathBuf],
    id: &str,
) -> Result<()> {
    let results = root.join(RESULTS_DIR);
    let kept = || format!("{} could not be written", results.display());
    fs::create_dir_all(&results).doing(kept)?;
    fs::write(results.join(".gitignore"), "*\n").doing(kept)?;
    let mut any = false;
    for path in wanted {
        let path: PathBuf =
            path.components().filter(|part| matches!(part, std::path::Component::Normal(_))).collect();
        let into = path.parent().map_or_else(|| results.join(id), |folder| results.join(id).join(folder));
        if container.take(&workdir.join(&path), &into)? {
            any = true;
        } else {
            say(&format!("--out {}: the job left nothing there", path.display()));
        }
    }
    if any {
        say(&format!("results in {RESULTS_DIR}/{id}/"));
    }
    Ok(())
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

/// Short enough to type, and different for two jobs that start together.
fn job_id() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("{:x}-{:x}", now.as_millis() & 0xfff_ffff, process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> BTreeSet<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn setup_reads_the_files_and_folders_it_names_and_no_other() {
        let source = paths(&["a.lock", "a.toml", "sub/x", "subway"]);
        let setup =
            |files: &[&str]| Setup { run: String::new(), files: files.iter().map(PathBuf::from).collect() };
        let found = setup_files(&setup(&["a.lock", "sub"]), &source).unwrap();
        assert_eq!(found, [Path::new("a.lock"), Path::new("sub/x")]);
        assert!(matches!(setup_files(&setup(&["b"]), &source), Err(Failure::SetupFileMissing(_))));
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

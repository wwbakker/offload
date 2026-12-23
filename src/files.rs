//! Which files a job gets. Listing them asks git and the disk; choosing among them is pure.

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    config::Files,
    failure::{Doing, Failure, Result},
};

/// Where results go, in the project. Never sent.
pub const RESULTS_DIR: &str = ".offload";

/// The files of a project as git sees them, relative to it.
#[derive(Debug, Default)]
pub struct Listing {
    pub tracked: Vec<PathBuf>,
    /// Neither tracked nor ignored.
    pub new: Vec<PathBuf>,
    /// Ignored; a folder that is ignored whole is one entry.
    pub ignored: Vec<PathBuf>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// What the job gets, and the build of its environment may read.
    pub source: BTreeSet<PathBuf>,
    /// What only the job gets, as the project asked for it by name: it can be a secret.
    pub included: BTreeSet<PathBuf>,
    /// What a person would miss.
    pub left_out: BTreeSet<PathBuf>,
}

/// Choose from a listing. `included` is what the project's `include` names, as files.
pub fn select(listing: &Listing, included: BTreeSet<PathBuf>, rules: &Files) -> Selection {
    let known_folders: BTreeSet<&Path> =
        listing.tracked.iter().flat_map(|file| file.ancestors().skip(1)).collect();
    let is_excluded = |path: &Path| {
        path.starts_with(RESULTS_DIR) || rules.exclude.iter().any(|exclude| path.starts_with(exclude))
    };
    let (hidden, new): (Vec<_>, Vec<_>) = listing
        .new
        .iter()
        .map(|file| (file, hidden_part(file, &known_folders)))
        .partition(|(_, hidden)| hidden.is_some());

    let source = listing
        .tracked
        .iter()
        .chain(new.into_iter().map(|(file, _)| file))
        .filter(|file| !is_excluded(file) && !included.contains(*file))
        .cloned()
        .collect();
    let left_out = hidden
        .into_iter()
        .filter_map(|(_, hidden)| hidden)
        .chain(listing.ignored.iter().cloned())
        .filter(|path| !is_excluded(path) && !rules.include.iter().any(|include| path.starts_with(include)))
        .collect();
    Selection { source, included: included.into_iter().filter(|file| !is_excluded(file)).collect(), left_out }
}

/// The part of a new file's path that is hidden, up to where it is: a name that starts with a dot. A
/// hidden folder git already tracks something in is not a secret.
fn hidden_part(file: &Path, known_folders: &BTreeSet<&Path>) -> Option<PathBuf> {
    let mut parts: Vec<&Path> = file.ancestors().filter(|part| part.file_name().is_some()).collect();
    parts.reverse();
    parts.into_iter().find(|part| is_hidden(part) && !known_folders.contains(part)).map(Path::to_owned)
}

fn is_hidden(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name.as_bytes().starts_with(b"."))
}

/// List and choose the files of the project at `root`. `warn` is told of an `include` that is not there.
pub fn collect(root: &Path, rules: &Files, warn: impl Fn(&str)) -> Result<Selection> {
    let mut included = BTreeSet::new();
    for path in &rules.include {
        if root.join(path).symlink_metadata().is_err() {
            warn(&format!("include names {}, which is not there", path.display()));
        } else {
            walk(root, path, &|_| true, &mut included, &mut Vec::new())?;
        }
    }
    let listing = if is_in_git(root) { git_listing(root)? } else { plain_listing(root)? };
    let mut selection = select(&listing, included, rules);
    // Tracked, and deleted since.
    selection.source.retain(|file| root.join(file).symlink_metadata().is_ok());
    Ok(selection)
}

fn is_in_git(dir: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .output()
        .is_ok_and(|answer| answer.status.success() && answer.stdout.starts_with(b"true"))
}

fn git_paths(dir: &Path, options: &[&str]) -> Result<Vec<PathBuf>> {
    let answer = Command::new("git")
        .args(["ls-files", "-z"])
        .args(options)
        .current_dir(dir)
        .output()
        .doing(|| "git could not be started".into())?;
    if !answer.status.success() {
        let said = String::from_utf8_lossy(&answer.stderr).trim().to_owned();
        return Err(Failure::Git { dir: dir.to_owned(), said });
    }
    Ok(answer
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        // A folder is said with a slash at its end, which a path does not have.
        .map(|name| Path::new(OsStr::from_bytes(name)).components().collect())
        .collect())
}

/// A repository inside this one (a submodule, a clone) is one entry to git: its files are listed there.
fn git_listing(dir: &Path) -> Result<Listing> {
    let (tracked_inner, tracked) = split_folders(dir, git_paths(dir, &["--cached"])?);
    let (new_inner, new) = split_folders(dir, git_paths(dir, &["--others", "--exclude-standard"])?);
    let ignored = git_paths(dir, &["--others", "--ignored", "--exclude-standard", "--directory"])?;
    let mut listing = Listing { tracked, new, ignored };
    for folder in tracked_inner.into_iter().chain(new_inner) {
        let inner_dir = dir.join(&folder);
        // A submodule that was not fetched is an empty folder of this same repository.
        if !inner_dir.join(".git").exists() {
            continue;
        }
        let inner = git_listing(&inner_dir)?;
        let under = |files: Vec<PathBuf>| files.into_iter().map(|file| folder.join(file)).collect::<Vec<_>>();
        listing.tracked.extend(under(inner.tracked));
        listing.new.extend(under(inner.new));
        listing.ignored.extend(under(inner.ignored));
    }
    Ok(listing)
}

fn split_folders(dir: &Path, paths: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    paths.into_iter().partition(|path| dir.join(path).symlink_metadata().is_ok_and(|found| found.is_dir()))
}

/// Without git every file is new, and nothing is ignored.
fn plain_listing(root: &Path) -> Result<Listing> {
    let mut new = BTreeSet::new();
    let mut hidden = Vec::new();
    walk(root, Path::new(""), &|path| !is_hidden(path), &mut new, &mut hidden)?;
    Ok(Listing { new: new.into_iter().chain(hidden).collect(), ..Listing::default() })
}

/// Every file at or under `path`. What `enters` refuses goes to `refused`. Links are files here.
fn walk(
    root: &Path,
    path: &Path,
    enters: &dyn Fn(&Path) -> bool,
    found: &mut BTreeSet<PathBuf>,
    refused: &mut Vec<PathBuf>,
) -> Result<()> {
    let at = root.join(path);
    let reading = || format!("{} could not be read", at.display());
    if !at.symlink_metadata().doing(reading)?.is_dir() {
        found.insert(path.to_owned());
        return Ok(());
    }
    for entry in fs::read_dir(&at).doing(reading)? {
        let inner = path.join(entry.doing(reading)?.file_name());
        if enters(&inner) {
            walk(root, &inner, enters, found, refused)?;
        } else {
            refused.push(inner);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths<C: FromIterator<PathBuf>>(names: &[&str]) -> C {
        names.iter().map(PathBuf::from).collect()
    }

    fn rules(include: &[&str], exclude: &[&str]) -> Files {
        Files { include: paths(include), exclude: paths(exclude) }
    }

    #[test]
    fn hidden_files_go_when_git_knows_them() {
        let listing = Listing {
            tracked: paths(&[".prettierrc", ".github/ci.yml", "src/a"]),
            new: paths(&["src/b", ".env", ".cache/x/y", ".github/new.yml", ".github/.key", "src/.tmp/z"]),
            ignored: paths(&["node_modules"]),
        };
        let chosen = select(&listing, BTreeSet::new(), &rules(&[], &[]));
        assert_eq!(
            chosen.source,
            paths(&[".github/ci.yml", ".github/new.yml", ".prettierrc", "src/a", "src/b"])
        );
        assert_eq!(chosen.left_out, paths(&[".cache", ".env", ".github/.key", "node_modules", "src/.tmp"]));
    }

    #[test]
    fn what_is_included_is_kept_apart_and_not_called_left_out() {
        let listing = Listing {
            tracked: paths(&["a", "docs/x", "token"]),
            new: vec![],
            ignored: paths(&[".env.test", "dist"]),
        };
        let chosen =
            select(&listing, paths(&[".env.test", "token"]), &rules(&[".env.test", "token"], &["docs"]));
        assert_eq!(chosen.source, paths(&["a"]));
        assert_eq!(chosen.included, paths(&[".env.test", "token"]));
        assert_eq!(chosen.left_out, paths(&["dist"]));
    }

    #[test]
    fn earlier_results_are_never_sent_nor_mentioned() {
        let listing =
            Listing { ignored: paths(&[".offload"]), new: paths(&[".offload/a"]), ..Listing::default() };
        assert_eq!(select(&listing, BTreeSet::new(), &rules(&[], &[])), Selection::default());
    }

    #[test]
    fn a_folder_without_git_gives_all_that_is_not_hidden() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/.b")).unwrap();
        for file in ["a/c", "a/.b/d", ".e"] {
            fs::write(dir.path().join(file), "").unwrap();
        }
        let chosen = collect(dir.path(), &rules(&[], &[]), |_| ()).unwrap();
        assert_eq!(chosen.source, paths(&["a/c"]));
        assert_eq!(chosen.left_out, paths(&[".e", "a/.b"]));
    }

    #[test]
    fn git_says_what_is_tracked_new_deleted_or_ignored_also_in_a_repository_inside() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |at: &Path, args: &[&str]| {
            let done = Command::new("git").args(args).current_dir(at).output().unwrap();
            assert!(done.status.success(), "{done:?}");
        };
        let inner = root.join("inner");
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::create_dir_all(&inner).unwrap();
        for file in ["gone", "kept", "new", "dist/x", "inner/deep"] {
            fs::write(root.join(file), "").unwrap();
        }
        fs::write(root.join(".gitignore"), "dist\n").unwrap();
        git(root, &["init", "-q"]);
        git(&inner, &["init", "-q"]);
        git(root, &["add", "gone", "kept", ".gitignore"]);
        fs::remove_file(root.join("gone")).unwrap();

        let chosen = collect(root, &rules(&[], &[]), |_| ()).unwrap();
        assert_eq!(chosen.source, paths(&[".gitignore", "inner/deep", "kept", "new"]));
        assert_eq!(chosen.left_out, paths(&["dist"]));
    }
}

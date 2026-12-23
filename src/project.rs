//! The project a command is given in: where it starts, and what it says of its jobs.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use crate::{
    config::{self, Asked, CONFIG_FILE, Config, DEFAULT_DOCKERFILE},
    failure::{Doing, Failure, Result},
};

pub struct Project {
    pub root: PathBuf,
    /// Where in the project the command was given.
    pub inside: PathBuf,
    pub config: Config,
}

/// The nearest folder with a config, else the nearest with a repository, else this one.
fn root_of(here: &Path) -> &Path {
    let nearest =
        |names: &[&str]| here.ancestors().find(|dir| names.iter().any(|name| dir.join(name).exists()));
    nearest(&[CONFIG_FILE, DEFAULT_DOCKERFILE]).or_else(|| nearest(&[".git"])).unwrap_or(here)
}

pub fn find(asked: Asked) -> Result<Project> {
    let here = env::current_dir().doing(|| "the current folder could not be read".into())?;
    let root = root_of(&here).to_owned();
    let path = root.join(CONFIG_FILE);
    let file = match fs::read_to_string(&path) {
        Ok(text) => config::parse(&text)
            .map_err(|error| Failure::ConfigUnreadable { path, problem: error.to_string() })?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => config::ConfigFile::default(),
        Err(error) => return Err(Failure::ConfigUnreadable { path, problem: error.to_string() }),
    };
    let config = config::resolve(file, asked, root.join(DEFAULT_DOCKERFILE).exists())?;
    let inside = here.strip_prefix(&root).unwrap_or(Path::new("")).to_owned();
    Ok(Project { root, inside, config })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_goes_before_a_repository_that_is_nearer() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("repo/src");
        fs::create_dir_all(dir.path().join("repo/.git")).unwrap();
        fs::create_dir_all(&deep).unwrap();
        assert_eq!(root_of(&deep), dir.path().join("repo"));
        fs::write(dir.path().join(CONFIG_FILE), "").unwrap();
        assert_eq!(root_of(&deep), dir.path());
    }
}

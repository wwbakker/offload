//! What a project says of its jobs: `offload.toml`, with the command line over it.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

pub const CONFIG_FILE: &str = "offload.toml";
/// Used without being named. The project's own `Dockerfile` is not: it is mostly for shipping it.
pub const DEFAULT_DOCKERFILE: &str = "offload.Dockerfile";

/// The file, as written.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    image: Option<String>,
    dockerfile: Option<PathBuf>,
    arch: Option<String>,
    setup: Option<Setup>,
    #[serde(default)]
    files: Files,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub run: String,
    #[serde(default)]
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Files {
    #[serde(default)]
    pub include: Vec<PathBuf>,
    #[serde(default)]
    pub exclude: Vec<PathBuf>,
}

/// What a job runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Environment {
    /// Relative to the project.
    Dockerfile(PathBuf),
    Image {
        image: String,
        setup: Option<Setup>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub environment: Environment,
    pub arch: Option<String>,
    pub files: Files,
}

/// What the command line says instead of the file.
#[derive(Debug, Clone)]
pub enum Asked {
    Nothing,
    Image(String),
    Dockerfile(PathBuf),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Problem {
    #[error(
        "nothing says what to run in: add an {DEFAULT_DOCKERFILE}, an image in {CONFIG_FILE}, or --image"
    )]
    NoEnvironment,
    #[error("{CONFIG_FILE} names both an image and a dockerfile: choose one")]
    BothEnvironments,
    #[error("[setup] in {CONFIG_FILE} goes with an image: in a Dockerfile, write it as a step")]
    SetupWithoutImage,
    #[error("{}: name a path inside the project", .0.display())]
    Outside(PathBuf),
}

pub fn parse(text: &str) -> Result<ConfigFile, toml::de::Error> {
    toml::from_str(text)
}

/// Whether a path as written stays inside the project.
pub fn is_inside(path: &Path) -> bool {
    use std::path::Component::{CurDir, Normal};
    path.components().all(|part| matches!(part, Normal(_) | CurDir))
}

/// The path without `./` in it, so that it compares with a listed one.
fn plain(path: &Path) -> Result<PathBuf, Problem> {
    if is_inside(path) {
        Ok(path.components().filter(|part| matches!(part, std::path::Component::Normal(_))).collect())
    } else {
        Err(Problem::Outside(path.to_owned()))
    }
}

fn all_plain(paths: &[PathBuf]) -> Result<Vec<PathBuf>, Problem> {
    paths.iter().map(|path| plain(path)).collect()
}

pub fn resolve(file: ConfigFile, asked: Asked, has_default_dockerfile: bool) -> Result<Config, Problem> {
    let setup = file.setup.map(|setup| Ok(Setup { files: all_plain(&setup.files)?, ..setup })).transpose()?;
    let environment = match (asked, file.image, file.dockerfile) {
        (_, Some(_), Some(_)) => return Err(Problem::BothEnvironments),
        (Asked::Dockerfile(path), _, _) => Environment::Dockerfile(path),
        (Asked::Image(image), _, None) => Environment::Image { image, setup },
        // The steps that are the project's are in its Dockerfile, which is not used now.
        (Asked::Image(image), None, Some(_)) => Environment::Image { image, setup: None },
        (Asked::Nothing, _, Some(_)) | (Asked::Nothing, None, None) if setup.is_some() => {
            return Err(Problem::SetupWithoutImage);
        }
        (Asked::Nothing, Some(image), None) => Environment::Image { image, setup },
        (Asked::Nothing, None, Some(path)) => Environment::Dockerfile(path),
        (Asked::Nothing, None, None) if has_default_dockerfile => {
            Environment::Dockerfile(DEFAULT_DOCKERFILE.into())
        }
        (Asked::Nothing, None, None) => return Err(Problem::NoEnvironment),
    };
    Ok(Config {
        environment,
        arch: file.arch,
        files: Files { include: all_plain(&file.files.include)?, exclude: all_plain(&file.files.exclude)? },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved(text: &str, asked: Asked, has_default: bool) -> Result<Environment, Problem> {
        resolve(parse(text).unwrap(), asked, has_default).map(|config| config.environment)
    }

    const NODE: &str = "image = 'node:24'\n[setup]\nrun = 'npm ci'\nfiles = ['./package.json']";

    #[test]
    fn an_image_has_its_setup_with_plain_paths() {
        let setup = Setup { run: "npm ci".into(), files: vec!["package.json".into()] };
        assert_eq!(
            resolved(NODE, Asked::Nothing, true),
            Ok(Environment::Image { image: "node:24".into(), setup: Some(setup) })
        );
    }

    #[test]
    fn a_dockerfile_of_the_default_name_needs_no_config() {
        assert_eq!(
            resolved("", Asked::Nothing, true),
            Ok(Environment::Dockerfile(DEFAULT_DOCKERFILE.into()))
        );
        assert_eq!(resolved("", Asked::Nothing, false), Err(Problem::NoEnvironment));
    }

    #[test]
    fn the_command_line_goes_before_the_file() {
        let asked = || Asked::Image("node:26".into());
        assert!(matches!(
            resolved(NODE, asked(), false),
            Ok(Environment::Image { image, setup: Some(_) }) if image == "node:26"
        ));
        assert_eq!(
            resolved("dockerfile = 'a'", asked(), false),
            Ok(Environment::Image { image: "node:26".into(), setup: None })
        );
        assert_eq!(
            resolved(NODE, Asked::Dockerfile("b".into()), false),
            Ok(Environment::Dockerfile("b".into()))
        );
    }

    #[test]
    fn what_contradicts_itself_is_refused() {
        assert_eq!(
            resolved("image='a'\ndockerfile='b'", Asked::Nothing, false),
            Err(Problem::BothEnvironments)
        );
        assert_eq!(resolved("[setup]\nrun='a'", Asked::Nothing, true), Err(Problem::SetupWithoutImage));
        assert_eq!(
            resolved("image='a'\n[files]\ninclude=['../b']", Asked::Nothing, false),
            Err(Problem::Outside("../b".into()))
        );
        assert!(parse("imagee = 'a'").is_err());
    }
}

//! Why a job could not be run. That the job's own command failed is not one of these.

use std::{io, path::PathBuf};

use thiserror::Error;

pub type Result<A> = std::result::Result<A, Failure>;

#[derive(Debug, Error)]
pub enum Failure {
    #[error("{}: {problem}", path.display())]
    ConfigUnreadable { path: PathBuf, problem: String },

    #[error(transparent)]
    Config(#[from] crate::config::Problem),

    #[error("{what}: {source}")]
    Io { what: String, source: io::Error },

    #[error("git could not list the files of {}: {said}", dir.display())]
    Git { dir: PathBuf, said: String },

    #[error("neither podman nor docker can be used:\n{0}")]
    NoRuntime(String),

    /// With what the build said, unless that was shown already.
    #[error("the environment could not be built{}", .0.as_ref().map(|said| format!(":\n{said}")).unwrap_or_default())]
    Build(Option<String>),

    #[error("{doing}: {said}")]
    Runtime { doing: &'static str, said: String },

    #[error("--out {}: name a path inside the project", .0.display())]
    OutOutside(PathBuf),

    #[error("setup needs {}, which is not among the files that are sent", .0.display())]
    SetupFileMissing(PathBuf),

    #[error("stopped")]
    Interrupted,
}

/// Say what was being done when an operation of the system failed.
pub trait Doing<A> {
    fn doing(self, what: impl FnOnce() -> String) -> Result<A>;
}

impl<A> Doing<A> for io::Result<A> {
    fn doing(self, what: impl FnOnce() -> String) -> Result<A> {
        self.map_err(|source| Failure::Io { what: what(), source })
    }
}

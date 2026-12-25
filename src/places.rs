//! Where the service keeps what it has.

use std::{env, path::PathBuf};

/// One folder for all of it, instead of the usual places: for a second service beside the first.
pub const HOME_VARIABLE: &str = "OFFLOAD_HOME";

#[derive(Debug, Clone)]
pub struct Places {
    /// What a person writes: `machine.toml`.
    pub config: PathBuf,
    /// The jobs, the service's own log and its socket.
    pub state: PathBuf,
    /// What can be thrown away at any time.
    pub cache: PathBuf,
}

impl Places {
    pub fn usual() -> Self {
        if let Some(home) = env::var_os(HOME_VARIABLE).map(PathBuf::from) {
            return Self {
                config: home.join("config"),
                state: home.join("state"),
                cache: home.join("cache"),
            };
        }
        let place = |variable: &str, usual: &str| {
            let named = env::var_os(variable).map(PathBuf::from).filter(|path| path.is_absolute());
            named.unwrap_or_else(|| env::home_dir().unwrap_or_default().join(usual)).join("offload")
        };
        Self {
            config: place("XDG_CONFIG_HOME", ".config"),
            state: place("XDG_STATE_HOME", ".local/state"),
            cache: place("XDG_CACHE_HOME", ".cache"),
        }
    }

    pub fn socket(&self) -> PathBuf {
        self.state.join("service.sock")
    }

    pub fn log(&self) -> PathBuf {
        self.state.join("service.log")
    }

    /// Says which program was installed as the service, when one was.
    pub fn installed(&self) -> PathBuf {
        self.state.join("installed")
    }

    /// Where jobs wait to choose a machine.
    pub fn choosing(&self) -> PathBuf {
        self.state.join("choosing.lock")
    }

    pub fn jobs(&self) -> PathBuf {
        self.state.join("jobs")
    }

    /// Where builds wait for each other.
    pub fn turns(&self) -> PathBuf {
        self.cache.join("turns")
    }

    pub fn machine_config(&self) -> PathBuf {
        self.config.join("machine.toml")
    }
}

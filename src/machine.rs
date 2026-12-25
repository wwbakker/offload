//! What this machine offers, and how busy it is.

use std::{env, fs, process::Command, thread, time::Duration};

use serde::Deserialize;

use crate::places::Places;

/// How long work can still be seen in the load, which is an average over a minute.
const LOAD_LASTS: Duration = Duration::from_secs(3 * 60);

/// `machine.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MachineConfig {
    slots: Option<usize>,
    /// Whether jobs of other machines are taken.
    pub shared: bool,
    /// Who else may give it work, besides its owner: a login name, or a tag.
    pub allow: Vec<String>,
    /// Machines to give work to that are not the user's own.
    #[serde(rename = "use")]
    pub also_use: Vec<String>,
}

impl MachineConfig {
    /// Read again each time, so that it can be changed while jobs run.
    pub fn read(places: &Places) -> Self {
        let path = places.machine_config();
        fs::read_to_string(&path).map_or_else(
            |_| Self::default(),
            |text| {
                toml::from_str(&text).unwrap_or_else(|error| {
                    eprintln!("{} is not used: {error}", path.display());
                    Self::default()
                })
            },
        )
    }

    /// How many jobs run at once. None at all is a choice too.
    pub fn slots(&self) -> usize {
        // Heavy work has several threads itself.
        self.slots.unwrap_or_else(|| threads().div_ceil(4))
    }
}

fn threads() -> usize {
    thread::available_parallelism().map_or(1, usize::from)
}

/// The architecture of the containers here, as an image names it.
pub fn arch() -> &'static str {
    match env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// How many wait for each thread of the processor, over the last minute: more than one is too much.
pub fn load() -> f32 {
    let said = fs::read_to_string("/proc/loadavg").ok().or_else(|| {
        let output = Command::new("sysctl").args(["-n", "vm.loadavg"]).output().ok()?;
        String::from_utf8(output.stdout).ok()
    });
    #[expect(clippy::cast_precision_loss, reason = "no processor has that many")]
    let threads = threads() as f32;
    said.as_deref().and_then(first_number).map_or(0.0, |load| load / threads)
}

/// Whether other work keeps this machine busy. What jobs take is what the slots are for, and the load is still of
/// them for a while after they ended.
pub fn is_overloaded(load: f32, jobs: usize, since_the_last: Option<Duration>) -> bool {
    load > 1.0 && jobs == 0 && since_the_last.is_none_or(|age| age > LOAD_LASTS)
}

fn first_number(text: &str) -> Option<f32> {
    text.split_whitespace().find_map(|word| word.replace(',', ".").parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_load_is_read_as_linux_and_macos_say_it() {
        assert_eq!(first_number("0.52 0.58 0.59 1/389 12345"), Some(0.52));
        assert_eq!(first_number("{ 2,31 2,20 2,10 }"), Some(2.31));
        assert_eq!(first_number(""), None);
    }

    #[test]
    fn the_load_of_jobs_does_not_count_as_other_work() {
        let minutes = |minutes: u64| Some(Duration::from_secs(60 * minutes));
        assert!(is_overloaded(1.5, 0, None) && is_overloaded(1.5, 0, minutes(10)));
        assert!(
            !is_overloaded(1.5, 2, None)
                && !is_overloaded(1.5, 0, minutes(1))
                && !is_overloaded(0.5, 0, None)
        );
    }

    #[test]
    fn a_machine_is_not_shared_unless_it_says_so() {
        let config: MachineConfig = toml::from_str("slots = 0").unwrap();
        assert_eq!((config.slots(), config.shared), (0, false));
        assert!(MachineConfig::default().slots() > 0);
        assert!(toml::from_str::<MachineConfig>("share = true").is_err());
    }
}

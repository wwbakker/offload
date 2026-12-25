//! Having the service run from login on, by what the system has for that: systemd on Linux, launchd on macOS.

use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    client::{self, Machine},
    failure::{Doing, Failure, Result},
    follow::say,
    places::{HOME_VARIABLE, Places},
    runtime::RUNTIME_VARIABLE,
    tailnet::TAILSCALE_VARIABLE,
};

/// What of the environment the service needs as it is here. The system starts it with little of its own, and
/// often without the folder `podman` is in.
const PASSED_ON: [&str; 7] = [
    "PATH",
    HOME_VARIABLE,
    RUNTIME_VARIABLE,
    TAILSCALE_VARIABLE,
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
];

/// What is written for the system.
struct Unit {
    name: String,
    program: PathBuf,
    env: Vec<(String, String)>,
    log: PathBuf,
}

#[derive(Clone, Copy, PartialEq)]
enum System {
    Systemd,
    Launchd,
}

const SYSTEM: System = if cfg!(target_os = "macos") { System::Launchd } else { System::Systemd };

/// The program that is installed, if one is.
pub fn installed(places: &Places) -> Option<PathBuf> {
    fs::read_to_string(places.installed()).ok().map(|path| PathBuf::from(path.trim_end()))
}

/// Install this program as the service, in place of what runs now.
pub fn install(places: &Places) -> Result<()> {
    let unit = Unit {
        name: name(),
        program: env::current_exe().doing(|| "this program could not be found".into())?,
        env: PASSED_ON.iter().filter_map(|name| Some(((*name).to_owned(), env::var(name).ok()?))).collect(),
        log: places.log(),
    };
    client::retire(places)?;
    let writing = || format!("{} could not be written", unit_file(&unit.name).display());
    let file = unit_file(&unit.name);
    fs::create_dir_all(&places.state).doing(writing)?;
    file.parent().map_or(Ok(()), fs::create_dir_all).doing(writing)?;
    let text = match SYSTEM {
        System::Systemd => systemd_unit(&unit),
        System::Launchd => launchd_agent(&unit),
    };
    fs::write(&file, text).doing(writing)?;
    match SYSTEM {
        System::Systemd => {
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", &unit.name])?;
        }
        System::Launchd => {
            // What was there before is still known as it was, and may be nothing.
            let _ = launchctl(&["bootout", &target(&unit.name)]);
            launchctl(&["bootstrap", &domain(), &file.to_string_lossy()])?;
        }
    }
    fs::write(places.installed(), format!("{}\n", unit.program.display())).doing(writing)?;
    client::reach(places, &Machine::Here)?;
    say(&format!("the service runs, and starts again when you log in: {}", file.display()));
    Ok(())
}

/// Undo what `install` did. A job that is run later starts a service by itself again.
pub fn uninstall(places: &Places) -> Result<()> {
    let name = name();
    let file = unit_file(&name);
    if !file.exists() && installed(places).is_none() {
        say("the service is not installed");
        return Ok(());
    }
    client::retire(places)?;
    match SYSTEM {
        System::Systemd if file.exists() => systemctl(&["disable", "--now", &name])?,
        // It is not known when it could not be started.
        System::Launchd => drop(launchctl(&["bootout", &target(&name)])),
        System::Systemd => (),
    }
    for path in [&file, &places.installed()] {
        if path.exists() {
            fs::remove_file(path).doing(|| format!("{} could not be removed", path.display()))?;
        }
    }
    if SYSTEM == System::Systemd {
        systemctl(&["daemon-reload"])?;
    }
    say("the service is not installed any more");
    Ok(())
}

/// Have the system start what is installed.
pub fn start() -> Result<()> {
    match SYSTEM {
        System::Systemd => systemctl(&["start", &name()]),
        System::Launchd => launchctl(&["kickstart", &target(&name())]),
    }
}

/// A second service, with a place of its own, has a name of its own.
fn name() -> String {
    env::var_os(HOME_VARIABLE).map_or_else(
        || "offload".into(),
        |home| {
            let mut hasher = DefaultHasher::new();
            home.hash(&mut hasher);
            format!("offload-{:016x}", hasher.finish())
        },
    )
}

fn unit_file(name: &str) -> PathBuf {
    let home = env::home_dir().unwrap_or_default();
    match SYSTEM {
        System::Systemd => {
            let config = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|path| path.is_absolute());
            config.unwrap_or_else(|| home.join(".config")).join(format!("systemd/user/{name}.service"))
        }
        System::Launchd => home.join(format!("Library/LaunchAgents/{name}.plist")),
    }
}

fn systemctl(args: &[&str]) -> Result<()> {
    tell(Command::new("systemctl").arg("--user").args(args))
}

fn launchctl(args: &[&str]) -> Result<()> {
    tell(Command::new("launchctl").args(args))
}

/// Where launchd has what a person runs while logged in.
fn domain() -> String {
    format!("gui/{}", rustix::process::getuid().as_raw())
}

fn target(name: &str) -> String {
    format!("{}/{name}", domain())
}

fn tell(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command.output().doing(|| format!("{program} could not be started"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(Failure::Runtime {
        doing: "telling the system about the service",
        said: format!("{program}: {said}"),
    })
}

fn systemd_unit(unit: &Unit) -> String {
    let env: String = unit
        .env
        .iter()
        .map(|(name, value)| format!("Environment={}\n", in_systemd(&format!("{name}={value}"))))
        .collect();
    // Only the service itself is told to end: it ends its jobs. One that is told to by a newer program is done.
    format!(
        "[Unit]\n\
         Description=offload: runs jobs in containers\n\
         \n\
         [Service]\n\
         ExecStart={program} serve\n\
         {env}\
         Restart=on-failure\n\
         KillMode=mixed\n\
         TimeoutStopSec=30\n\
         StandardOutput=append:{log}\n\
         StandardError=append:{log}\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        // A dollar means a variable in a command only.
        program = in_systemd(&unit.program.to_string_lossy()).replace('$', "$$"),
        log = unit.log.to_string_lossy().replace('%', "%%"),
    )
}

fn in_systemd(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%"))
}

fn launchd_agent(unit: &Unit) -> String {
    let string = |text: &str| format!("<string>{}</string>", in_xml(text));
    let path = |path: &Path| string(&path.to_string_lossy());
    let env: String = unit
        .env
        .iter()
        .map(|(name, value)| format!("    <key>{}</key>{}\n", in_xml(name), string(value)))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n  \
           <key>Label</key>{name}\n  \
           <key>ProgramArguments</key><array>{program}<string>serve</string></array>\n  \
           <key>EnvironmentVariables</key>\n  <dict>\n{env}  </dict>\n  \
           <key>RunAtLoad</key><true/>\n  \
           <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n  \
           <key>ExitTimeOut</key><integer>30</integer>\n  \
           <key>StandardOutPath</key>{log}\n  \
           <key>StandardErrorPath</key>{log}\n\
         </dict>\n\
         </plist>\n",
        name = string(&unit.name),
        program = path(&unit.program),
        log = path(&unit.log),
    )
}

fn in_xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit() -> Unit {
        Unit {
            name: "offload".into(),
            program: "/my \"own\" $tools/100%/offload".into(),
            env: vec![("PATH".into(), "/a b:/c&d<e>:/$x%y".into())],
            log: "/state 5%/service.log".into(),
        }
    }

    #[test]
    fn systemd_reads_back_what_was_meant() {
        let text = systemd_unit(&unit());
        let has = |line: &str| assert!(text.lines().any(|other| other == line), "{line}\n{text}");
        has(r#"ExecStart="/my \"own\" $$tools/100%%/offload" serve"#);
        has(r#"Environment="PATH=/a b:/c&d<e>:/$x%%y""#);
        has("StandardError=append:/state 5%%/service.log");
    }

    #[test]
    fn launchd_reads_back_what_was_meant() {
        let text = launchd_agent(&unit());
        assert!(text.contains("<string>/my \"own\" $tools/100%/offload</string><string>serve</string>"));
        assert!(text.contains("<key>PATH</key><string>/a b:/c&amp;d&lt;e&gt;:/$x%y</string>"));
    }
}

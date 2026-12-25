//! One build of an environment at a time. Jobs that start together would otherwise each build it, and the
//! later ones could then find the other's half.

use std::{
    fs::{self, File, TryLockError},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use crate::{
    failure::{Doing, Failure, Result},
    stopping::Stopping,
};

const LOOK_EVERY: Duration = Duration::from_millis(50);
const QUIET_FOR: Duration = Duration::from_secs(2);

/// Held until it is dropped, also when this program ends in any other way.
pub struct Turn {
    _lock: File,
}

/// What an environment is called, on every machine.
pub fn name_of(dockerfile: &str) -> String {
    blake3::hash(dockerfile.as_bytes()).to_hex()[..32].to_owned()
}

/// Whether an environment had its turn before, so that most of it is probably there.
pub fn was_built(folder: &Path, name: &str) -> bool {
    // It names a file here, and a caller said it.
    name.bytes().all(|byte| byte.is_ascii_hexdigit()) && folder.join(name).is_file()
}

/// Wait for the turn to build what `dockerfile` says. It is the text that counts, so that two checkouts of
/// one project wait for each other.
pub fn wait(folder: &Path, dockerfile: &str, stopping: &Stopping, say: impl Fn(&str)) -> Result<Turn> {
    let path = folder.join(name_of(dockerfile));
    let locking = || format!("{} could not be locked", path.display());
    let lock = fs::create_dir_all(folder).and_then(|()| File::create(&path)).doing(locking)?;
    let since = Instant::now();
    let mut said = false;
    loop {
        stopping.check()?;
        match lock.try_lock() {
            Ok(()) => return Ok(Turn { _lock: lock }),
            Err(TryLockError::WouldBlock) => thread::sleep(LOOK_EVERY),
            Err(TryLockError::Error(source)) => return Err(Failure::Io { what: locking(), source }),
        }
        if !said && since.elapsed() > QUIET_FOR {
            said = true;
            say("waiting for another job that builds the same environment");
        }
    }
}

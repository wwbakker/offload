//! One build of an environment at a time. Jobs that start together would otherwise each build it, and the
//! later ones could then find the other's half.

use std::{
    fs::{self, File, TryLockError},
    hash::{DefaultHasher, Hash, Hasher},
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

/// Wait for the turn to build what `dockerfile` says. It is the text that counts, so that two checkouts of
/// one project wait for each other.
pub fn wait(folder: &Path, dockerfile: &str, stopping: &Stopping, say: impl Fn(&str)) -> Result<Turn> {
    let mut hasher = DefaultHasher::new();
    dockerfile.hash(&mut hasher);
    let path = folder.join(format!("{:016x}", hasher.finish()));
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

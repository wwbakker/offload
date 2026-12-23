//! Stopping a job. What it does at that moment is stopped, and the job then ends the way it always does, so
//! that nothing is left behind.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use crate::{
    failure::{Failure, Result},
    runtime::{Build, Container},
};

const TELL_AGAIN: Duration = Duration::from_millis(100);
/// How long a build may be between two steps, before it is ended in the middle of what it does.
const BUILD_WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct State {
    asked: u32,
    active: Option<Active>,
}

#[derive(Clone)]
pub enum Active {
    Build(Build),
    Container(Container),
}

#[derive(Clone, Default)]
pub struct Stopping(Arc<Mutex<State>>);

impl Stopping {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ask the job to end. Asked a second time, it is not waited for any more.
    pub fn stop(&self) {
        let (asked, active) = {
            let mut state = self.state();
            state.asked += 1;
            (state.asked, state.active.clone())
        };
        match active {
            Some(Active::Container(container)) if asked > 1 => container.kill(),
            Some(Active::Build(build)) if asked > 1 => build.stop(true),
            Some(active) => self.end(active),
            // Between two things: what comes next is ended as it begins, or not begun.
            None => (),
        }
    }

    /// Until it has ended: one that is only starting is not stopped by being told so.
    fn end(&self, active: Active) {
        let stopping = self.clone();
        thread::spawn(move || {
            let since = Instant::now();
            while stopping.state().active.is_some() {
                match &active {
                    Active::Build(build) => build.stop(since.elapsed() > BUILD_WAIT),
                    Active::Container(container) => container.stop(),
                }
                thread::sleep(TELL_AGAIN);
            }
        });
    }

    /// Fails when the job was asked to end.
    pub fn check(&self) -> Result<()> {
        if self.state().asked == 0 { Ok(()) } else { Err(Failure::Stopped) }
    }

    /// Do something that is stopped by stopping `active`.
    pub fn during<A>(&self, active: Active, work: impl FnOnce() -> A) -> A {
        let asked_before = {
            let mut state = self.state();
            state.active = Some(active.clone());
            state.asked > 0
        };
        if asked_before {
            self.end(active);
        }
        let done = work();
        self.state().active = None;
        done
    }
}

//! Ctrl-C, and being told to stop. What runs at that moment is stopped, and the job then ends the way it
//! always does, so that nothing is left behind.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustix::process::{Pid, Signal, kill_process};

use crate::{
    failure::{Failure, Result},
    runtime::Container,
};

#[derive(Default)]
struct State {
    asked: u32,
    active: Option<Active>,
}

#[derive(Clone)]
pub enum Active {
    Program(u32),
    Container(Container),
}

#[derive(Clone, Default)]
pub struct Interrupts(Arc<Mutex<State>>);

impl Interrupts {
    pub fn listen() -> Result<Self> {
        let interrupts = Self::default();
        let heard = interrupts.clone();
        ctrlc::set_handler(move || heard.interrupt())
            .map_err(|error| Failure::Runtime { doing: "listening for Ctrl-C", said: error.to_string() })?;
        Ok(interrupts)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn interrupt(&self) {
        let (asked, active) = {
            let mut state = self.state();
            state.asked += 1;
            (state.asked, state.active.clone())
        };
        match active {
            Some(Active::Program(id)) => {
                if let Some(pid) = i32::try_from(id).ok().and_then(Pid::from_raw) {
                    // It may have ended by itself just now.
                    let _ = kill_process(pid, Signal::TERM);
                }
            }
            // Asked a second time, it is not waited for any more.
            Some(Active::Container(container)) if asked == 1 => container.stop(),
            Some(Active::Container(container)) => container.kill(),
            None => (),
        }
    }

    /// Fails when there was a Ctrl-C.
    pub fn check(&self) -> Result<()> {
        if self.state().asked == 0 { Ok(()) } else { Err(Failure::Interrupted) }
    }

    /// Do something that a Ctrl-C stops by stopping `active`.
    pub fn during<A>(&self, active: Active, work: impl FnOnce() -> A) -> A {
        self.state().active = Some(active);
        let done = work();
        self.state().active = None;
        done
    }
}

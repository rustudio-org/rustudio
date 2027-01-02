//! How far a Play session is, shared by whoever started it and the threads
//! that run it. A thread may be late, still at work for a session that is
//! over by now: what it may do depends on its own session, not on the one
//! that plays.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

const STARTING: u8 = 0;
const RUNNING: u8 = 1;
const STOPPING: u8 = 2;
const CANCELLED: u8 = 3;

const REFUSED: &str = "the playtest is over";

/// Clones are the same session. It only ever goes forward.
#[derive(Clone, Debug, Default)]
pub struct Session(Arc<AtomicU8>);

impl Session {
    /// The last step before the place's first script: false when the start was
    /// cancelled, and then none may run. Either this comes first, or
    /// [`cancel`](Self::cancel) does: there is nothing between them.
    pub fn begin(&self) -> bool {
        self.0.compare_exchange(STARTING, RUNNING, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }

    /// Stop: no speech and no microphone from here on. The rest goes on for
    /// as long as the scripts do, which may still save (BindToClose).
    pub fn stop(&self) {
        self.0.fetch_max(STOPPING, Ordering::SeqCst);
    }

    /// The start was cancelled: its scripts don't run, and those that do
    /// already send nothing more.
    pub fn cancel(&self) {
        self.0.fetch_max(CANCELLED, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst) == CANCELLED
    }

    /// Whether its scripts may still send something.
    pub fn may_send(&self) -> Result<(), &'static str> {
        if self.is_cancelled() { Err(REFUSED) } else { Ok(()) }
    }

    /// Whether it may still use Roblox's speech services and the microphone.
    pub fn may_speak(&self) -> Result<(), &'static str> {
        if self.0.load(Ordering::SeqCst) >= STOPPING { Err(REFUSED) } else { Ok(()) }
    }

    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_begins_or_is_cancelled_and_never_goes_back() {
        let cancelled = Session::default();
        cancelled.cancel();
        assert!(!cancelled.begin(), "cancelled first");
        cancelled.stop();
        assert!(cancelled.may_send().is_err() && cancelled.may_speak().is_err());

        let started = Session::default();
        assert!(started.begin());
        assert!(started.may_send().is_ok() && started.may_speak().is_ok());
        started.stop();
        assert!(started.may_send().is_ok(), "BindToClose may save");
        assert!(started.may_speak().is_err());
        started.clone().cancel();
        assert!(started.may_send().is_err(), "a clone is the same session");
    }
}

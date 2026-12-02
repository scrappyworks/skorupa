//! Adapter of the idle-lock reducer (REQ-LOCK-005). The timer lives here, in
//! the compositor, so a stopped shell does not turn auto-lock off.

use std::io::{self, ErrorKind};
use std::time::Duration;

use skorupa_compositor_core::idle::{self, Effect, Timeout};
use skorupa_compositor_core::lock::{self, Clocks};

use crate::state::State;

/// The reducer and the lock state it was last told.
pub(crate) struct IdleLock {
    state: idle::State,
    locked: bool,
}

impl State {
    /// Arms the idle lock. The lock reducer must exist: it decides what a lock
    /// request does.
    pub(crate) fn enable_idle_lock(&mut self, timeout: Timeout, now: Clocks) -> io::Result<()> {
        if self.idle_lock.is_some() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        if self.session_lock.is_none() {
            return Err(ErrorKind::NotFound.into());
        }
        self.idle_lock = Some(IdleLock {
            state: idle::State::start(timeout),
            locked: true,
        });
        self.lock_clock(now);
        self.idle_lock_changed();
        Ok(())
    }

    fn idle_step(&mut self, now: Duration, event: idle::Event) -> bool {
        let Some(idle) = &mut self.idle_lock else {
            return false;
        };
        let (state, effects) = idle::step(idle.state, now, event);
        idle.state = state;
        effects.contains(&Effect::RequestLock)
    }

    /// Input that arrives after the deadline finds the session locked first.
    pub(crate) fn idle_activity(&mut self, now: Duration) {
        if self.idle_step(now, idle::Event::Activity) {
            self.lock_event(lock::Event::LockRequested);
        }
    }

    /// Follows the lock reducer: the timer runs while the session is unlocked.
    pub(crate) fn idle_lock_changed(&mut self) {
        let (Some(session), Some(idle)) = (&self.session_lock, &mut self.idle_lock) else {
            return;
        };
        let locked = session.phase() != lock::Phase::Unlocked;
        let now = session.now.monotonic;
        if idle.locked != locked {
            idle.locked = locked;
            self.idle_step(now, idle::Event::LockChanged { locked });
        }
    }

    pub(crate) fn tick_idle(&mut self, now: Duration, sample: &mut impl FnMut() -> Clocks) {
        if self.idle_lock.is_none() {
            return;
        }
        // REQ-LOCK-006: shown surfaces only. The step is idempotent.
        let inhibited = self.idle_inhibited();
        // Either step may find the deadline passed; the first one reports it.
        let inhibit = self.idle_step(now, idle::Event::Inhibited { inhibited });
        if self.idle_step(now, idle::Event::Tick) || inhibit {
            self.lock_event_at(sample(), lock::Event::LockRequested);
        }
    }

    pub(crate) fn idle_deadline(&self) -> Option<Duration> {
        self.idle_lock
            .as_ref()
            .and_then(|idle| idle.state.deadline())
    }
}

//! Adapter of the idle-lock reducer (REQ-LOCK-005). The timer lives here, in
//! the compositor, so a stopped shell does not turn auto-lock off.

use std::io::{self, Error, ErrorKind};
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
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "idle lock already enabled",
            ));
        }
        if self.session_lock.is_none() {
            return Err(Error::new(
                ErrorKind::NotFound,
                "no session lock to request",
            ));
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

    /// Input of the user. Only a running timer is moved.
    pub(crate) fn idle_activity(&mut self, now: Duration) {
        self.idle_step(now, idle::Event::Activity);
    }

    /// Follows the lock reducer: the timer runs while the session is unlocked.
    pub(crate) fn idle_lock_changed(&mut self) {
        let Some(session) = &self.session_lock else {
            return;
        };
        let (locked, now) = (
            session.phase() != lock::Phase::Unlocked,
            session.now.monotonic,
        );
        if let Some(idle) = &mut self.idle_lock
            && idle.locked != locked
        {
            idle.locked = locked;
            self.idle_step(now, idle::Event::LockChanged { locked });
        }
    }

    pub(crate) fn tick_idle(&mut self, now: Duration, sample: &mut impl FnMut() -> Clocks) {
        if self.idle_step(now, idle::Event::Tick) {
            self.lock_event_at(sample(), lock::Event::LockRequested);
        }
    }

    pub(crate) fn idle_deadline(&self) -> Option<Duration> {
        self.idle_lock
            .as_ref()
            .and_then(|idle| idle.state.deadline())
    }
}

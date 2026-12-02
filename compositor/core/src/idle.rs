//! Idle lock: when the session has seen no input for long enough, ask for a lock.
//!
//! REQ-LOCK-005: the timer lives in the compositor, so a hung shell cannot
//! turn auto-lock off. [`step`] takes time as data and its only effect,
//! [`Effect::RequestLock`], goes to the lock reducer. The adapter arms a timer
//! for [`State::deadline`] and steps with [`Event::Tick`]. The timer runs only
//! while the session is unlocked; a new instance starts locked.

use core::fmt;
use core::time::Duration;

/// The shortest idle timeout. It bounds the retries to one request a second.
pub const MIN_TIMEOUT: Duration = Duration::from_secs(1);

/// The longest idle timeout.
pub const MAX_TIMEOUT: Duration = Duration::from_hours(24);

/// An idle timeout from [`MIN_TIMEOUT`] to [`MAX_TIMEOUT`]. Turning the idle
/// lock off is the absence of a timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout(Duration);

/// A duration outside [`MIN_TIMEOUT`] to [`MAX_TIMEOUT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeoutError;

impl fmt::Display for TimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("idle timeout must be between 1 second and 24 hours")
    }
}

impl std::error::Error for TimeoutError {}

impl Timeout {
    /// # Errors
    ///
    /// [`TimeoutError`] outside [`MIN_TIMEOUT`] to [`MAX_TIMEOUT`].
    pub fn new(duration: Duration) -> Result<Self, TimeoutError> {
        (MIN_TIMEOUT..=MAX_TIMEOUT)
            .contains(&duration)
            .then_some(Self(duration))
            .ok_or(TimeoutError)
    }

    #[must_use]
    pub const fn get(self) -> Duration {
        self.0
    }
}

/// What the idle reducer reacts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The timer fired, or the state is wanted up to date.
    Tick,
    /// A key, a button, pointer motion or a touch.
    Activity,
    /// The session is now locked (`Locking`, `Locked`) or not. Edges only.
    LockChanged { locked: bool },
    /// REQ-LOCK-006: whether an idle inhibitor with a visible surface exists.
    /// The adapter decides visibility and reports the aggregate: it sends
    /// `false` when none qualifies, also when visibility cannot be known.
    Inhibited {
        /// True while a visible surface holds an inhibitor.
        inhibited: bool,
    },
}

/// What the adapter must do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Send a lock request to the lock reducer.
    RequestLock,
}

/// The idle timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    timeout: Timeout,
    locked: bool,
    inhibited: bool,
    /// The next idle or retry deadline; `None` while locked, and while inhibited
    /// with no request out. An inhibitor holds the countdown, not the retry of a
    /// request that is out.
    deadline: Option<Duration>,
    /// A request is out and unconfirmed: input no longer moves the deadline.
    requested: bool,
}

impl State {
    #[must_use]
    pub const fn start(timeout: Timeout) -> Self {
        Self {
            timeout,
            locked: true,
            inhibited: false,
            deadline: None,
            requested: false,
        }
    }

    /// When to step with [`Event::Tick`], on the monotonic clock.
    #[must_use]
    pub const fn deadline(&self) -> Option<Duration> {
        self.deadline
    }

    const fn rearm(&mut self, now: Duration) {
        self.deadline = Some(now.saturating_add(self.timeout.get()));
    }

    /// The timer runs while unlocked and uninhibited, and restarts in full
    /// when it starts again. A request that is out keeps its retry whatever
    /// is inhibited: the idle time has passed, and only the lock ends it.
    const fn settle(&mut self, now: Duration) {
        if self.locked {
            self.deadline = None;
            self.requested = false;
        } else if self.inhibited && !self.requested {
            self.deadline = None;
        } else if self.deadline.is_none() {
            self.rearm(now);
        }
    }
}

/// Applies one event at monotonic time `now`. Time that cannot advance past
/// `Duration::MAX` is outside the contract: a clock since boot never gets there.
#[must_use]
pub fn step(mut state: State, now: Duration, event: Event) -> (State, Vec<Effect>) {
    let mut effects = Vec::new();
    // The time before the event counts first: input cannot erase a due lock.
    if state.deadline.is_some_and(|deadline| now >= deadline) {
        effects.push(Effect::RequestLock);
        // A lost request is asked again after a full timeout, whatever the user does.
        state.requested = true;
        state.rearm(now);
    }
    match event {
        Event::LockChanged { locked } => {
            state.locked = locked;
            state.settle(now);
        }
        Event::Inhibited { inhibited } => {
            state.inhibited = inhibited;
            state.settle(now);
        }
        Event::Activity if state.deadline.is_some() && !state.requested => state.rearm(now),
        Event::Activity | Event::Tick => {}
    }
    (state, effects)
}

//! The bridge between logind and the compositor, as a pure reducer.
//!
//! The adapter turns logind signals, inhibitor results and compositor orders
//! into [`Event`]s and carries out the [`Effect`]s. The only message the bridge
//! can send is a [`Report`], and no report ends a lock (REQ-AUTH-011). The
//! delay inhibitor is released only for the current sleep request, and the hold
//! is reported over only once it is held again (REQ-LOCK-018, REQ-LOCK-024,
//! REQ-LOCK-026).

pub mod channel;
pub mod logind;
pub mod notify;

use skorupa_protocol::bridge::{HoldToken, Order, Report};

/// How many times in a row the bridge asks logind for a delay inhibitor.
pub const MAX_ACQUIRE_ATTEMPTS: u8 = 5;

/// A logind signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// `Lock`.
    Lock,
    /// `Unlock`, relayed as a hint the compositor ignores (REQ-LOCK-017).
    Unlock,
    /// `PrepareForSleep` with its argument.
    PrepareForSleep(bool),
}

/// Everything the reducer reacts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The bridge started. `inherited` is whether the service manager handed
    /// back a delay inhibitor; `preparing` is logind's state as read at start.
    Start {
        /// An inhibitor came back from the descriptor store.
        inherited: bool,
        /// `PreparingForSleep` at start.
        preparing: bool,
    },
    /// A logind signal.
    Signal(Signal),
    /// A frame from the compositor.
    Order(Order),
    /// logind granted the delay inhibitor that was asked for and the service
    /// manager stored its descriptor, so that it survives a restart (REQ-LOCK-027).
    InhibitorAcquired,
    /// logind refused it, or the call failed.
    InhibitorFailed,
}

/// What the adapter must do, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Send this report to the compositor.
    Send(Report),
    /// Ask logind for a delay inhibitor; the adapter backs off longer for a
    /// higher `attempt`, which is at most [`MAX_ACQUIRE_ATTEMPTS`].
    AcquireInhibitor {
        /// Which try this is, counted from 1.
        attempt: u8,
    },
    /// Close the delay inhibitor and remove it from the descriptor store.
    ReleaseInhibitor,
    /// Stop, so that the service manager restarts the bridge (REQ-LOCK-027).
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inhibitor {
    Missing,
    Asked,
    Held,
}

/// What the bridge knows, none of it growing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    inhibitor: Inhibitor,
    preparing: bool,
    /// Nonce of the sleep request the compositor has to answer.
    request: Option<u64>,
    last_nonce: u64,
    /// A hold token the compositor sent and the bridge has not reported on.
    hold: Option<HoldToken>,
    /// The token of a release order for the current request that came while
    /// the inhibitor was still being asked for; applied once it is held.
    early_release: Option<HoldToken>,
    attempts: u8,
}

impl State {
    /// A bridge that holds nothing and has heard nothing. Nonces count up from
    /// `nonce_base`, which the caller reads from a clock that only runs
    /// forward, in nanoseconds. A request takes a whole sleep cycle, far longer
    /// than the step of one nonce, so the next start begins above every nonce
    /// the last one sent and none repeats (REQ-LOCK-024).
    #[must_use]
    pub const fn new(nonce_base: u64) -> Self {
        Self {
            inhibitor: Inhibitor::Missing,
            preparing: false,
            request: None,
            last_nonce: nonce_base,
            hold: None,
            early_release: None,
            attempts: 0,
        }
    }

    /// A new nonce for each sleep; with none left the bridge stops.
    fn request_sleep(&mut self, effects: &mut Vec<Effect>) {
        if self.request.is_none() {
            let Some(nonce) = self.last_nonce.checked_add(1) else {
                return effects.push(Effect::Exit);
            };
            self.request = Some(nonce);
            self.last_nonce = nonce;
            effects.push(Effect::Send(Report::PrepareForSleep { nonce }));
        }
    }

    /// REQ-LOCK-027: asks for an inhibitor when none is held and logind is
    /// not preparing; logind refuses one during a sleep it already announced.
    fn ask(&mut self, effects: &mut Vec<Effect>) {
        if self.inhibitor == Inhibitor::Missing && !self.preparing {
            self.inhibitor = Inhibitor::Asked;
            self.attempts = 1;
            effects.push(Effect::AcquireInhibitor { attempt: 1 });
        }
    }

    /// REQ-LOCK-026: only with the inhibitor held again and no sleep in
    /// preparation, and only for a token the compositor sent.
    fn report_hold(&mut self, effects: &mut Vec<Effect>) {
        if !self.preparing
            && self.inhibitor == Inhibitor::Held
            && let Some(token) = self.hold.take()
        {
            effects.push(Effect::Send(Report::SleepOver { token }));
        }
    }
}

/// Handles one event.
#[must_use]
pub fn step(mut state: State, event: Event) -> (State, Vec<Effect>) {
    let mut effects = Vec::new();
    match event {
        Event::Start {
            inherited,
            preparing,
        } => {
            state.preparing = preparing;
            if inherited {
                state.inhibitor = Inhibitor::Held;
                // An offer may have come before this event.
                state.report_hold(&mut effects);
            }
            if preparing {
                // A restarted bridge asks again for the lock.
                state.request_sleep(&mut effects);
            }
            state.ask(&mut effects);
        }
        Event::Signal(Signal::Lock) => effects.push(Effect::Send(Report::LockRequested)),
        Event::Signal(Signal::Unlock) => effects.push(Effect::Send(Report::LogindUnlock)),
        Event::Signal(Signal::PrepareForSleep(true)) => {
            let first = !state.preparing;
            state.preparing = true;
            if first {
                state.request_sleep(&mut effects);
            }
        }
        Event::Signal(Signal::PrepareForSleep(false)) => {
            state.preparing = false;
            state.request = None;
            state.early_release = None;
            state.ask(&mut effects);
            state.report_hold(&mut effects);
        }
        Event::Order(Order::OfferSleepHold(token)) => {
            state.hold = Some(token);
            state.report_hold(&mut effects);
        }
        Event::Order(Order::ReleaseSleepInhibitor { nonce, token }) => {
            // REQ-LOCK-018 and REQ-LOCK-024: the current request, once.
            if state.preparing && state.request == Some(nonce) {
                match state.inhibitor {
                    Inhibitor::Held => {
                        state.inhibitor = Inhibitor::Missing;
                        state.hold = Some(token);
                        effects.push(Effect::ReleaseInhibitor);
                    }
                    // The compositor sends a release once; keep it until the
                    // inhibitor arrives, or the sleep ends.
                    Inhibitor::Asked => state.early_release = Some(token),
                    Inhibitor::Missing => {}
                }
            }
        }
        Event::Order(Order::LockAcknowledged { .. }) => {}
        Event::InhibitorAcquired => {
            if state.inhibitor == Inhibitor::Asked {
                state.inhibitor = Inhibitor::Held;
                if let Some(token) = state.early_release.take().filter(|_| state.preparing) {
                    state.inhibitor = Inhibitor::Missing;
                    state.hold = Some(token);
                    effects.push(Effect::ReleaseInhibitor);
                } else {
                    state.report_hold(&mut effects);
                }
            }
        }
        Event::InhibitorFailed => {
            if state.inhibitor == Inhibitor::Asked {
                if state.preparing {
                    // logind refuses an inhibitor during a sleep; the wake asks again.
                    state.inhibitor = Inhibitor::Missing;
                } else if state.attempts < MAX_ACQUIRE_ATTEMPTS {
                    state.attempts = state.attempts.saturating_add(1);
                    let attempt = state.attempts;
                    effects.push(Effect::AcquireInhibitor { attempt });
                } else {
                    state.inhibitor = Inhibitor::Missing;
                    effects.push(Effect::Exit);
                }
            }
        }
    }
    (state, effects)
}

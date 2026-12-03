//! The bridge between logind and the compositor, as a pure reducer.
//!
//! The adapter turns logind signals, inhibitor results and compositor orders
//! into [`Event`]s and carries out the [`Effect`]s. The only message the bridge
//! can send is a [`Report`], and no report ends a lock (REQ-AUTH-011). The
//! delay inhibitor is released only for the current sleep request
//! (REQ-LOCK-018, REQ-LOCK-024).

use skorupa_protocol::bridge::{Order, Report};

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
    /// A logind signal.
    Signal(Signal),
    /// A frame from the compositor.
    Order(Order),
    /// logind granted the delay inhibitor that was asked for.
    InhibitorAcquired,
}

/// What the adapter must do, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Send this report to the compositor.
    Send(Report),
    /// Ask logind for a delay inhibitor.
    AcquireInhibitor,
    /// Close the delay inhibitor and remove it from the descriptor store.
    ReleaseInhibitor,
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
        }
    }
}

/// Handles one event.
#[must_use]
pub fn step(mut state: State, event: Event) -> (State, Vec<Effect>) {
    let mut effects = Vec::new();
    match event {
        Event::Signal(Signal::Lock) => effects.push(Effect::Send(Report::LockRequested)),
        Event::Signal(Signal::Unlock) => effects.push(Effect::Send(Report::LogindUnlock)),
        Event::Signal(Signal::PrepareForSleep(true)) => {
            // A new nonce for each sleep; a repeated signal asks nothing new.
            if let (false, Some(nonce)) = (state.preparing, state.last_nonce.checked_add(1)) {
                state.request = Some(nonce);
                state.last_nonce = nonce;
                effects.push(Effect::Send(Report::PrepareForSleep { nonce }));
            }
            state.preparing = true;
        }
        Event::Signal(Signal::PrepareForSleep(false)) => {
            state.preparing = false;
            state.request = None;
            if state.inhibitor == Inhibitor::Missing {
                state.inhibitor = Inhibitor::Asked;
                effects.push(Effect::AcquireInhibitor);
            }
        }
        Event::Order(Order::ReleaseSleepInhibitor { nonce, .. }) => {
            // REQ-LOCK-018 and REQ-LOCK-024: the current request, once.
            if state.preparing && state.inhibitor == Inhibitor::Held && state.request == Some(nonce)
            {
                state.inhibitor = Inhibitor::Missing;
                effects.push(Effect::ReleaseInhibitor);
            }
        }
        // The hold token and the acknowledgement are used from the next change on.
        Event::Order(Order::OfferSleepHold(_) | Order::LockAcknowledged { .. }) => {}
        Event::InhibitorAcquired => {
            if state.inhibitor == Inhibitor::Asked {
                state.inhibitor = Inhibitor::Held;
            }
        }
    }
    (state, effects)
}

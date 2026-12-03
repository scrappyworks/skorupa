//! The bridge reducer through its public API.

use skorupa_bridge::{Effect, Event, Signal, State, step};
use skorupa_protocol::CompositorInstance;
use skorupa_protocol::bridge::{HoldToken, Order, Report};

const TOKEN: HoldToken = HoldToken {
    instance: CompositorInstance([7; 16]),
    generation: 1,
};

fn run(mut state: State, events: &[Event]) -> (State, Vec<Effect>) {
    let mut all = Vec::new();
    for event in events {
        let (next, effects) = step(state, *event);
        state = next;
        all.extend(effects);
    }
    (state, all)
}

/// A bridge that holds a delay inhibitor.
fn holding() -> State {
    let events = [
        Event::Signal(Signal::PrepareForSleep(false)),
        Event::InhibitorAcquired,
    ];
    run(State::new(0), &events).0
}

fn asks(nonce: u64) -> [Effect; 1] {
    [Effect::Send(Report::PrepareForSleep { nonce })]
}

fn release(nonce: u64) -> Event {
    Event::Order(Order::ReleaseSleepInhibitor {
        nonce,
        token: TOKEN,
    })
}

#[test]
fn req_auth_011_logind_signals_only_become_hints() {
    let events = [Event::Signal(Signal::Lock), Event::Signal(Signal::Unlock)];
    let effects = [Report::LockRequested, Report::LogindUnlock].map(Effect::Send);
    assert_eq!(run(State::new(0), &events).1, effects);
}

#[test]
fn req_lock_024_only_the_current_request_releases_the_inhibitor() {
    let sleep = Event::Signal(Signal::PrepareForSleep(true));
    let (state, effects) = run(holding(), &[sleep]);
    assert_eq!(effects, asks(1));
    assert_eq!(step(state, release(2)).1, []);
    let (state, effects) = run(state, &[release(1)]);
    assert_eq!(effects, [Effect::ReleaseInhibitor]);
    // Once only: the same acknowledgement again changes nothing.
    assert_eq!(step(state, release(1)).1, []);
    // The next sleep has a new nonce, so an old acknowledgement is stale.
    let wake = [
        Event::Signal(Signal::PrepareForSleep(false)),
        Event::InhibitorAcquired,
    ];
    let (state, _) = run(state, &wake);
    let (state, effects) = run(state, &[sleep]);
    assert_eq!(effects, asks(2));
    assert_eq!(step(state, release(1)).1, []);
}

#[test]
fn req_lock_024_a_restarted_bridge_does_not_repeat_the_nonces_of_the_last_one() {
    let sleep = Event::Signal(Signal::PrepareForSleep(true));
    assert_eq!(step(State::new(0), sleep).1, asks(1));
    assert_eq!(step(State::new(0x5eed), sleep).1, asks(0x5eee));
    // The last nonce cannot be followed by another: nothing is asked.
    assert_eq!(step(State::new(u64::MAX), sleep).1, []);
}

/// A bridge started later, with a base at or above the last nonce of the
/// earlier one, is not released by an acknowledgement meant for the earlier one.
#[test]
fn req_lock_024_a_late_acknowledgement_of_the_previous_bridge_releases_nothing() {
    let sleep = Event::Signal(Signal::PrepareForSleep(true));
    let wake = Event::Signal(Signal::PrepareForSleep(false));
    let held = |base| run(State::new(base), &[wake, Event::InhibitorAcquired]).0;
    let (_, effects) = run(held(10), &[sleep]);
    assert_eq!(effects, asks(11));
    // The restarted bridge starts above 11, so 11 is stale for it.
    let (state, effects) = run(held(1_000), &[sleep]);
    assert_eq!(effects, asks(1_001));
    let (state, effects) = step(state, release(11));
    assert_eq!(effects, []);
    assert_eq!(step(state, release(1_001)).1, [Effect::ReleaseInhibitor]);
}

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
    run(State::default(), &events).0
}

fn release(nonce: u64) -> Event {
    Event::Order(Order::ReleaseSleepInhibitor {
        nonce,
        token: TOKEN,
    })
}

#[test]
fn req_auth_011_logind_signals_only_become_hints() {
    let lock = step(State::default(), Event::Signal(Signal::Lock)).1;
    assert_eq!(lock, [Effect::Send(Report::LockRequested)]);
    let unlock = step(State::default(), Event::Signal(Signal::Unlock)).1;
    assert_eq!(unlock, [Effect::Send(Report::LogindUnlock)]);
}

#[test]
fn req_lock_024_only_the_current_request_releases_the_inhibitor() {
    let sleep = Event::Signal(Signal::PrepareForSleep(true));
    let (state, effects) = run(holding(), &[sleep]);
    assert_eq!(
        effects,
        [Effect::Send(Report::PrepareForSleep { nonce: 1 })]
    );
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
    assert_eq!(
        effects,
        [Effect::Send(Report::PrepareForSleep { nonce: 2 })]
    );
    assert_eq!(step(state, release(1)).1, []);
}

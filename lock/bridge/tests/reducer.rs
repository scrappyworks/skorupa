//! The bridge reducer through its public API.

use skorupa_bridge::{Effect, Event, MAX_ACQUIRE_ATTEMPTS, Signal, State, step};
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

fn start(inherited: bool, preparing: bool) -> Event {
    Event::Start {
        inherited,
        preparing,
    }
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
    // No nonce is left: the bridge stops and is started again.
    assert_eq!(step(State::new(u64::MAX), sleep).1, [Effect::Exit]);
}

#[test]
fn req_lock_026_the_hold_is_reported_after_the_inhibitor_is_back() {
    let over = Effect::Send(Report::SleepOver { token: TOKEN });
    let offer = Event::Order(Order::OfferSleepHold(TOKEN));
    let sleep = Event::Signal(Signal::PrepareForSleep(true));
    let wake = Event::Signal(Signal::PrepareForSleep(false));
    let (state, effects) = run(holding(), &[sleep, release(1), offer, wake]);
    assert_eq!(
        effects.last(),
        Some(&Effect::AcquireInhibitor { attempt: 1 })
    );
    assert!(!effects.contains(&over));
    // Reported once, when the inhibitor arrives.
    let (state, effects) = run(state, &[Event::InhibitorAcquired]);
    assert_eq!(effects, [over]);
    assert_eq!(run(state, &[wake]).1, []);
    // While logind still prepares, nothing is reported whatever is offered.
    assert!(!run(holding(), &[sleep, offer]).1.contains(&over));
}

#[test]
fn req_lock_027_a_restarted_bridge_asks_again_and_takes_a_new_inhibitor() {
    let (state, effects) = run(State::new(0), &[start(true, true)]);
    assert_eq!(
        effects,
        [Effect::Send(Report::PrepareForSleep { nonce: 1 })]
    );
    assert_eq!(step(state, release(1)).1, [Effect::ReleaseInhibitor]);
    let effects = step(State::new(0), start(false, false)).1;
    assert_eq!(effects, [Effect::AcquireInhibitor { attempt: 1 }]);
    // logind refuses an inhibitor during a sleep it announced: do not ask.
    assert_eq!(step(State::new(0), start(false, true)).1.len(), 1);
}

#[test]
fn req_lock_027_inhibitor_retries_are_bounded() {
    let mut state = step(State::new(0), start(false, false)).0;
    for attempt in 2..=MAX_ACQUIRE_ATTEMPTS {
        let (next, effects) = step(state, Event::InhibitorFailed);
        assert_eq!(effects, [Effect::AcquireInhibitor { attempt }]);
        state = next;
    }
    // Out of attempts the bridge stops, and the service manager starts it again.
    assert_eq!(step(state, Event::InhibitorFailed).1, [Effect::Exit]);
}

#[test]
fn req_lock_027_no_inhibitor_retry_during_a_sleep() {
    let sleep = Event::Signal(Signal::PrepareForSleep(true));
    let wake = Event::Signal(Signal::PrepareForSleep(false));
    let events = [start(false, false), sleep, Event::InhibitorFailed, wake];
    let (_, effects) = run(State::new(0), &events);
    // Start asks once and the wake asks again; the failure in between retries nothing.
    let asks = effects
        .iter()
        .filter(|e| matches!(e, Effect::AcquireInhibitor { .. }));
    assert_eq!(asks.count(), 2);
    assert!(!effects.contains(&Effect::AcquireInhibitor { attempt: 2 }));
}

/// A release for the current request that comes while the inhibitor is still
/// being asked for is applied when the inhibitor arrives, and only then.
#[test]
fn req_lock_018_a_release_during_acquisition_is_applied_once_the_inhibitor_arrives() {
    let sleep = Event::Signal(Signal::PrepareForSleep(true));
    let wake = Event::Signal(Signal::PrepareForSleep(false));
    let asking = run(State::new(0), &[wake]).0;
    let (state, effects) = run(asking, &[sleep, release(1)]);
    assert_eq!(effects, asks(1));
    let (_, effects) = run(state, &[Event::InhibitorAcquired]);
    assert_eq!(effects, [Effect::ReleaseInhibitor]);
    // A stale nonce is not kept, and neither is one from an ended sleep.
    let (state, _) = run(asking, &[sleep, release(7)]);
    assert_eq!(run(state, &[Event::InhibitorAcquired]).1, []);
    let (state, _) = run(asking, &[sleep, release(1), wake]);
    assert_eq!(run(state, &[Event::InhibitorAcquired]).1, []);
}

/// An offer that came before a start with an inherited inhibitor is reported.
#[test]
fn req_lock_026_an_offer_before_an_inherited_start_is_reported() {
    let offer = Event::Order(Order::OfferSleepHold(TOKEN));
    let (_, effects) = run(State::new(0), &[offer, start(true, false)]);
    assert_eq!(effects, [Effect::Send(Report::SleepOver { token: TOKEN })]);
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

/// The report echoes the token the bridge holds: the one of the release order
/// when no offer came, and the newest offer when one did.
#[test]
fn req_lock_026_the_report_echoes_the_token_of_the_release_or_the_newest_offer() {
    let other = HoldToken {
        generation: 2,
        ..TOKEN
    };
    let sleep = Event::Signal(Signal::PrepareForSleep(true));
    let wake = Event::Signal(Signal::PrepareForSleep(false));
    let (state, _) = run(holding(), &[sleep, release(1), wake]);
    let (_, effects) = run(state, &[Event::InhibitorAcquired]);
    assert_eq!(effects, [Effect::Send(Report::SleepOver { token: TOKEN })]);
    let offer = Event::Order(Order::OfferSleepHold(other));
    let (state, _) = run(holding(), &[sleep, release(1), offer, wake]);
    let (_, effects) = run(state, &[Event::InhibitorAcquired]);
    assert_eq!(effects, [Effect::Send(Report::SleepOver { token: other })]);
}

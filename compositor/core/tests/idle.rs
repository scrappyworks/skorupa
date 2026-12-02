//! REQ-LOCK-005: the idle reducer, with time as data.

#![expect(
    clippy::unwrap_used,
    reason = "clippy.toml exempts test functions only; the helpers here are test code too"
)]

use core::time::Duration;

use skorupa_compositor_core::idle::{
    Effect, Event, MAX_TIMEOUT, State, Timeout, TimeoutError, step,
};

const TIMEOUT: Duration = Duration::from_secs(300);

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn unlocked() -> State {
    let state = State::start(Timeout::new(TIMEOUT).unwrap());
    step(state, secs(10), Event::LockChanged { locked: false }).0
}

#[test]
fn req_lock_005_timeout_is_validated() {
    assert_eq!(Timeout::new(Duration::from_millis(999)), Err(TimeoutError));
    assert!(Timeout::new(MAX_TIMEOUT).is_ok());
    assert_eq!(Timeout::new(MAX_TIMEOUT + secs(1)), Err(TimeoutError));
}

#[test]
fn req_lock_005_idle_time_requests_a_lock_at_the_deadline() {
    let state = unlocked();
    let (state, effects) = step(state, secs(309), Event::Tick);
    assert_eq!((state.deadline(), effects.len()), (Some(secs(310)), 0));
    let (state, effects) = step(state, secs(310), Event::Tick);
    assert_eq!(effects, [Effect::RequestLock]);
    // Input does not postpone a request that may have been lost.
    let (state, _) = step(state, secs(609), Event::Activity);
    assert_eq!(step(state, secs(609), Event::Tick).1, []);
    assert_eq!(step(state, secs(610), Event::Tick).1, [Effect::RequestLock]);
}

#[test]
fn req_lock_005_activity_postpones_the_lock() {
    let state = unlocked();
    let (state, effects) = step(state, secs(200), Event::Activity);
    assert_eq!(effects, []);
    assert_eq!(step(state, secs(499), Event::Tick).1, []);
    assert_eq!(step(state, secs(500), Event::Tick).1, [Effect::RequestLock]);
}

#[test]
fn req_lock_005_input_after_the_deadline_cannot_erase_the_lock() {
    for event in [Event::Activity, Event::LockChanged { locked: false }] {
        let effects = step(unlocked(), secs(310), event).1;
        assert_eq!(effects, [Effect::RequestLock], "{event:?}");
    }
}

#[test]
fn req_lock_005_relocking_clears_the_timer_until_the_next_unlock() {
    // A new instance starts locked, and a lock stops the timer.
    let start = State::start(Timeout::new(TIMEOUT).unwrap());
    for state in [
        start,
        step(unlocked(), secs(20), Event::LockChanged { locked: true }).0,
    ] {
        let (state, effects) = step(state, secs(30), Event::Activity);
        assert_eq!((state.deadline(), effects.len()), (None, 0));
        assert_eq!(step(state, secs(9_999), Event::Tick).1, []);
    }
    let state = step(unlocked(), secs(20), Event::LockChanged { locked: true }).0;
    let (state, _) = step(state, secs(1_000), Event::LockChanged { locked: false });
    assert_eq!(state.deadline(), Some(secs(1_300)));
}

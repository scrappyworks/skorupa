//! REQ-LOCK-005: the idle reducer, with time as data.

#![expect(
    clippy::unwrap_used,
    reason = "clippy.toml exempts test functions only; the helpers here are test code too"
)]

use core::time::Duration;

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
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
#[test]
fn req_lock_006_a_visible_inhibitor_holds_the_timer_and_its_end_restarts_it() {
    let (state, _) = step(unlocked(), secs(20), Event::Inhibited { inhibited: true });
    assert_eq!(state.deadline(), None);
    assert_eq!(step(state, secs(9_999), Event::Tick).1, vec![]);
    let (state, _) = step(state, secs(1_000), Event::Inhibited { inhibited: false });
    assert_eq!(state.deadline(), Some(secs(1_300)));
}

#[test]
fn req_lock_006_inhibition_does_not_arm_a_locked_session_and_unlock_keeps_it_held() {
    let (state, _) = step(unlocked(), secs(20), Event::Inhibited { inhibited: true });
    let (state, _) = step(state, secs(30), Event::LockChanged { locked: true });
    let (state, _) = step(state, secs(40), Event::LockChanged { locked: false });
    assert_eq!(state.deadline(), None);
    let (state, _) = step(state, secs(50), Event::LockChanged { locked: true });
    let (state, _) = step(state, secs(60), Event::Inhibited { inhibited: false });
    assert_eq!(state.deadline(), None);
}

#[test]
fn req_lock_006_repeated_reports_do_not_postpone_the_lock() {
    let (state, _) = step(unlocked(), secs(20), Event::Inhibited { inhibited: true });
    let (state, _) = step(state, secs(100), Event::Inhibited { inhibited: false });
    let (state, _) = step(state, secs(200), Event::Inhibited { inhibited: false });
    let (state, _) = step(state, secs(250), Event::LockChanged { locked: false });
    assert_eq!(step(state, secs(399), Event::Tick).1, vec![]);
    assert_eq!(
        step(state, secs(400), Event::Tick).1,
        vec![Effect::RequestLock]
    );
}

#[test]
fn req_lock_006_the_countdown_after_an_inhibitor_keeps_subsecond_time() {
    let ms = Duration::from_millis;
    let (state, _) = step(unlocked(), secs(20), Event::Inhibited { inhibited: true });
    let (state, _) = step(
        state,
        secs(100) + ms(750),
        Event::Inhibited { inhibited: false },
    );
    assert_eq!(state.deadline(), Some(secs(400) + ms(750)));
    let (state, effects) = step(state, secs(400) + ms(749), Event::Tick);
    assert_eq!(
        (state.deadline(), effects.len()),
        (Some(secs(400) + ms(750)), 0)
    );
    assert_eq!(
        step(state, secs(400) + ms(750), Event::Tick).1,
        [Effect::RequestLock]
    );
}

#[test]
fn req_lock_006_an_inhibitor_that_starts_at_the_deadline_cannot_erase_the_lock() {
    let (state, effects) = step(unlocked(), secs(310), Event::Inhibited { inhibited: true });
    assert_eq!(
        (effects, state.deadline()),
        ([Effect::RequestLock].into(), Some(secs(610)))
    );
    // The request was not confirmed: it is asked again, inhibited or not.
    assert_eq!(step(state, secs(610), Event::Tick).1, [Effect::RequestLock]);
}

#[test]
fn req_lock_005_time_arithmetic_saturates() {
    let state = State::start(Timeout::new(MAX_TIMEOUT).unwrap());
    let (state, _) = step(state, Duration::MAX, Event::LockChanged { locked: false });
    assert_eq!(state.deadline(), Some(Duration::MAX));
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        Just(Event::Tick),
        Just(Event::Activity),
        any::<bool>().prop_map(|locked| Event::LockChanged { locked }),
        any::<bool>().prop_map(|inhibited| Event::Inhibited { inhibited }),
    ]
}

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: 1024,
        rng_seed: RngSeed::Fixed(0x4944_4c45_4c4f_434b),
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    /// The countdown runs only while unlocked and not inhibited, and a first
    /// request comes only after a full timeout since the last input or since
    /// the countdown last started. A request that is out keeps its retry
    /// whatever is inhibited.
    #[test]
    fn req_lock_006_the_countdown_runs_only_while_unlocked_uninhibited_and_idle(
        steps in vec((event(), 0..400u64), 0..100),
    ) {
        let timeout = TIMEOUT.as_secs();
        let mut state = State::start(Timeout::new(TIMEOUT).unwrap());
        let (mut now, mut locked, mut inhibited, mut pending) = (0, true, false, false);
        let mut deadline: Option<u64> = None;
        for (event, advance) in steps {
            now += advance;
            // Time that passed before the event counts first, so a due lock is
            // requested whatever the event is and is never postponed.
            let due = deadline.is_some_and(|at| now >= at);
            if due {
                (deadline, pending) = (Some(now + timeout), true);
            }
            match event {
                Event::LockChanged { locked: l } => (locked, pending) = (l, pending && !l),
                Event::Inhibited { inhibited: i } => inhibited = i,
                // Input moves the deadline only until a request is out.
                Event::Activity if deadline.is_some() && !pending => deadline = Some(now + timeout),
                Event::Activity | Event::Tick => {}
            }
            // An inhibitor holds the timer unless a request is already out.
            deadline = if locked || (inhibited && !pending) {
                None
            } else {
                deadline.or(Some(now + timeout))
            };
            let (next, effects) = step(state, secs(now), event);
            state = next;
            let expected = if due { vec![Effect::RequestLock] } else { vec![] };
            prop_assert_eq!(effects, expected, "{:?} at {}", event, now);
            prop_assert_eq!(state.deadline(), deadline.map(secs), "{:?} at {}", event, now);
        }
    }
}

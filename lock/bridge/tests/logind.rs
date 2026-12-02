//! The adapter's pure parts, and the shape of what it asks logind for.

use std::time::Duration;

use skorupa_bridge::logind::{INHIBIT_MODE, INHIBIT_WHAT, backoff, prepare_for_sleep};
use skorupa_bridge::{Event, MAX_ACQUIRE_ATTEMPTS, Signal};

#[test]
fn req_lock_027_inhibitor_backoff_is_bounded() {
    let waits: Vec<_> = (1..=MAX_ACQUIRE_ATTEMPTS).map(backoff).collect();
    let ms = [0, 200, 400, 800, 1600].map(Duration::from_millis);
    assert_eq!(waits, ms);
    // An attempt past the bound gets the longest wait, never an overflow.
    assert_eq!(backoff(u8::MAX), Duration::from_millis(1600));
}

#[test]
fn req_lock_012_the_inhibitor_delays_a_sleep_and_never_blocks_it() {
    assert_eq!((INHIBIT_WHAT, INHIBIT_MODE), ("sleep", "delay"));
    let event = prepare_for_sleep(true);
    assert_eq!(event, Event::Signal(Signal::PrepareForSleep(true)));
}

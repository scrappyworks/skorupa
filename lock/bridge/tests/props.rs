//! Properties of the bridge reducer over arbitrary event sequences.

use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use skorupa_bridge::{Effect, Event, MAX_ACQUIRE_ATTEMPTS, Signal, State, step};
use skorupa_protocol::CompositorInstance;
use skorupa_protocol::LockEpoch;
use skorupa_protocol::bridge::{HoldToken, Order, Report};

fn token() -> impl Strategy<Value = HoldToken> {
    (any::<u8>(), 0_u64..4).prop_map(|(instance, generation)| HoldToken {
        instance: CompositorInstance([instance; 16]),
        generation,
    })
}

/// Nonces a release order may carry: around the ones the bridge issues, which
/// start at `base + 1`, so that matching and stale values both occur.
fn event(base: u64) -> impl Strategy<Value = Event> {
    prop_oneof![
        (any::<bool>(), any::<bool>()).prop_map(|(inherited, preparing)| Event::Start {
            inherited,
            preparing
        }),
        Just(Event::Signal(Signal::Lock)),
        Just(Event::Signal(Signal::Unlock)),
        any::<bool>().prop_map(|start| Event::Signal(Signal::PrepareForSleep(start))),
        token().prop_map(|t| Event::Order(Order::OfferSleepHold(t))),
        (0_u64..64, token()).prop_map(move |(nonce, token)| Event::Order(
            Order::ReleaseSleepInhibitor {
                nonce: base.wrapping_add(nonce),
                token
            }
        )),
        any::<u64>().prop_map(|e| Event::Order(Order::LockAcknowledged {
            epoch: LockEpoch(e)
        })),
        Just(Event::InhibitorAcquired),
        Just(Event::InhibitorFailed),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 2048,
        rng_seed: RngSeed::Fixed(0x4252_4944_4745_5052),
        ..ProptestConfig::default()
    })]

    /// REQ-AUTH-011 and REQ-AUTH-012: whatever happens, the bridge sends only
    /// what it can name: its own counter, and tokens the compositor gave it.
    /// Nothing it received from anywhere else, and no secret, can appear.
    /// REQ-LOCK-018, REQ-LOCK-024 and REQ-LOCK-026: it releases the inhibitor
    /// only for the nonce it sent last while logind prepares, and reports the
    /// hold over only when logind does not.
    #[test]
    fn req_auth_011_reports_carry_only_counters_and_tokens_the_compositor_sent(
        (base, events) in prop_oneof![Just(0_u64), Just(u64::MAX / 2), Just(u64::MAX - 40), any::<u64>()]
            .prop_flat_map(|base| (Just(base), proptest::collection::vec(event(base), 0..48))),
    ) {
        let (mut state, mut next_nonce, mut tokens) = (State::new(base), base, Vec::new());
        let mut preparing = false;
        // A model of what the reducer must know: a request is pending from the
        // sleep request to the wake, the inhibitor is held, being asked for, and
        // an acknowledgement for the pending request came while it was asked for.
        let (mut active, mut held, mut asked, mut early) = (false, false, false, false);
        for event in events {
            match event {
                Event::Order(Order::OfferSleepHold(t)) => tokens.push(t),
                Event::Order(Order::ReleaseSleepInhibitor { token, .. }) => tokens.push(token),
                _ => {}
            }
            match event {
                Event::Start { preparing: p, .. } | Event::Signal(Signal::PrepareForSleep(p)) => {
                    preparing = p;
                }
                _ => {}
            }
            let was_asked = asked;
            match event {
                // An inherited inhibitor replaces a pending request for one.
                Event::Start { inherited: true, .. } => (held, asked) = (true, false),
                Event::Signal(Signal::PrepareForSleep(false)) => (active, early) = (false, false),
                Event::InhibitorAcquired if asked => (held, asked) = (true, false),
                Event::InhibitorFailed => asked = false,
                Event::Order(Order::ReleaseSleepInhibitor { nonce, .. })
                    if active && preparing && nonce == next_nonce && asked && !held =>
                {
                    early = true;
                }
                _ => {}
            }
            let (next, effects) = step(state, event);
            state = next;
            prop_assert!(effects.len() <= 2);
            for effect in effects {
                match effect {
                    Effect::Send(Report::PrepareForSleep { nonce }) => {
                        prop_assert_eq!(next_nonce.checked_add(1), Some(nonce));
                        (next_nonce, active) = (nonce, true);
                    }
                    Effect::Send(Report::SleepOver { token }) => {
                        // Only with the inhibitor held and logind awake.
                        prop_assert!(!preparing && held && tokens.contains(&token));
                    }
                    Effect::ReleaseInhibitor => {
                        // On the order, or on the inhibitor that arrives after an order.
                        match event {
                            Event::Order(Order::ReleaseSleepInhibitor { nonce, .. }) => {
                                prop_assert!(preparing && active && held && nonce == next_nonce);
                            }
                            // Deferred: only for an acknowledgement kept for the pending request.
                            Event::InhibitorAcquired => {
                                prop_assert!(preparing && active && early && was_asked);
                            }
                            _ => return Err(TestCaseError::fail("released without an order")),
                        }
                        (held, early) = (false, false);
                    }
                    Effect::AcquireInhibitor { attempt } => {
                        asked = true;
                        prop_assert!((1..=MAX_ACQUIRE_ATTEMPTS).contains(&attempt));
                    }
                    // Out of attempts, or out of nonces.
                    Effect::Exit => prop_assert!(
                        event == Event::InhibitorFailed || next_nonce == u64::MAX
                    ),
                    Effect::Send(Report::LockRequested | Report::LogindUnlock) => {}
                }
            }
        }
    }
}

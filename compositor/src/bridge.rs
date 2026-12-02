//! Maps between bridge frames and lock events. The bridge is a hint source:
//! no report becomes a verdict, so none can end a lock (REQ-AUTH-011).

use skorupa_compositor_core::lock::{Effect, Event, HoldToken, InstanceId};
use skorupa_protocol::CompositorInstance;
use skorupa_protocol::bridge::{self, Order, Report};

/// The lock event a bridge report stands for.
#[must_use]
pub fn lock_event(report: Report) -> Event {
    match report {
        Report::LockRequested => Event::LockRequested,
        Report::PrepareForSleep { nonce } => Event::PrepareForSleep { nonce },
        Report::SleepOver { token } => Event::SleepOver {
            token: HoldToken {
                instance: InstanceId(token.instance.0),
                generation: token.generation,
            },
        },
        Report::LogindUnlock => Event::LogindUnlock,
    }
}

/// The order for the bridge that an effect asks for, if the bridge hears of it.
/// `Effect::Unlock` and every other effect stay inside the compositor.
#[must_use]
pub fn order(effect: Effect) -> Option<Order> {
    let token = |token: HoldToken| bridge::HoldToken {
        instance: CompositorInstance(token.instance.0),
        generation: token.generation,
    };
    match effect {
        Effect::OfferSleepHold(hold) => Some(Order::OfferSleepHold(token(hold))),
        Effect::ReleaseSleepInhibitor { nonce, token: hold } => {
            Some(Order::ReleaseSleepInhibitor {
                nonce,
                token: token(hold),
            })
        }
        Effect::LockAcknowledged { epoch } => Some(Order::LockAcknowledged {
            epoch: skorupa_protocol::LockEpoch(epoch),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use skorupa_compositor_core::lock::{
        Clocks, Config, Content, Input, Phase, SessionId, State, step,
    };

    use super::*;

    /// A locked session with `lock/ui` connected and an unlock attempt open,
    /// so that a verdict would be accepted.
    fn locked() -> State {
        let now = Clocks::exact(Duration::ZERO, Duration::ZERO);
        let config = Config {
            instance: InstanceId([1; 16]),
            session: SessionId([2; 32]),
            jump_threshold: Duration::from_secs(1),
        };
        let (mut state, mut effects) = State::start(config, now);
        let token = state.hold_token().unwrap();
        for event in [
            Event::FrameSubmitted(Content::Protected),
            Event::FramePresented(Content::Protected),
            Event::SleepOver { token },
        ] {
            let (next, more) = step(state, Input { now, event });
            state = next;
            effects.extend(more);
        }
        assert_eq!(state.phase(), Phase::Locked);
        let ui = effects.iter().find_map(|e| match e {
            Effect::StartUi { ui, .. } => Some(*ui),
            _ => None,
        });
        for event in [
            Event::UiConnected { ui: ui.unwrap() },
            Event::AttemptOpened { ui: ui.unwrap() },
        ] {
            state = step(state, Input { now, event }).0;
        }
        state
    }

    /// REQ-AUTH-011: any run of bridge reports, own or foreign tokens included,
    /// leaves the session locked and sends no unlock effect.
    #[test]
    fn req_auth_011_no_bridge_report_unlocks() {
        // The hold is over, so the token of generation 0 is a foreign one.
        let token = bridge::HoldToken {
            instance: CompositorInstance([1; 16]),
            generation: 0,
        };
        let alphabet = [
            Report::LockRequested,
            Report::PrepareForSleep { nonce: 1 },
            Report::PrepareForSleep { nonce: 2 },
            Report::LogindUnlock,
            Report::SleepOver { token },
        ];
        let mut runs = vec![Vec::new()];
        for _ in 0..5 {
            let longer: Vec<_> = runs
                .iter()
                .flat_map(|run: &Vec<Report>| {
                    alphabet
                        .iter()
                        .map(move |r| [run.as_slice(), &[*r]].concat())
                })
                .collect();
            for run in &longer {
                let mut state = locked();
                for (tick, report) in run.iter().enumerate() {
                    // Through the wire, so that decoding is part of the path.
                    let mut frame = [0; bridge::MAX_FRAME_LEN];
                    let n = report.encode(&mut frame).unwrap();
                    let (report, _) = Report::decode(&frame[..n]).unwrap();
                    let secs = Duration::from_secs(u64::try_from(tick).unwrap());
                    let now = Clocks::exact(secs, secs);
                    let event = lock_event(report);
                    assert!(!matches!(event, Event::Verdict { .. }));
                    let (next, effects) = step(state, Input { now, event });
                    assert_ne!(next.phase(), Phase::Unlocked, "{run:?}");
                    assert!(!effects.iter().any(|e| matches!(e, Effect::Unlock { .. })));
                    state = next;
                }
            }
            runs = longer;
        }
    }

    /// REQ-LOCK-017: the two logind reports stay apart on the way in.
    #[test]
    fn req_lock_017_lock_and_unlock_reports_map_to_their_own_events() {
        assert!(matches!(
            lock_event(Report::LockRequested),
            Event::LockRequested
        ));
        assert!(matches!(
            lock_event(Report::LogindUnlock),
            Event::LogindUnlock
        ));
    }

    #[test]
    fn req_auth_011_the_bridge_never_hears_of_an_unlock() {
        assert_eq!(order(Effect::Unlock { epoch: 1 }), None);
        let token = HoldToken {
            instance: InstanceId([1; 16]),
            generation: 3,
        };
        assert!(matches!(
            order(Effect::OfferSleepHold(token)),
            Some(Order::OfferSleepHold(t)) if t.generation == 3 && t.instance.0 == [1; 16]
        ));
        assert!(matches!(
            order(Effect::LockAcknowledged { epoch: 4 }),
            Some(Order::LockAcknowledged { epoch }) if epoch.0 == 4
        ));
    }

    /// REQ-LOCK-026 and REQ-LOCK-024 through the mapping: the release order
    /// names the nonce and the hold token, and only that token's report ends
    /// the hold.
    #[test]
    fn req_lock_026_the_hold_ends_only_on_the_token_of_its_release_order() {
        let now = Clocks::exact(Duration::from_secs(1), Duration::from_secs(1));
        let request = Report::PrepareForSleep { nonce: 7 };
        let (state, effects) = step(
            locked(),
            Input {
                now,
                event: lock_event(request),
            },
        );
        let orders: Vec<_> = effects.iter().copied().filter_map(order).collect();
        let Some(&Order::ReleaseSleepInhibitor { nonce, token }) = orders
            .iter()
            .find(|o| matches!(o, Order::ReleaseSleepInhibitor { .. }))
        else {
            panic!("no release order in {orders:?}");
        };
        assert_eq!((nonce, token.instance.0), (7, [1; 16]));
        assert!(state.sleep_held());
        let over = |generation| Report::SleepOver {
            token: bridge::HoldToken {
                generation,
                ..token
            },
        };
        let later = Input {
            now,
            event: lock_event(over(token.generation + 1)),
        };
        assert!(step(state, later).0.sleep_held());
        // The full token counts: this generation under another instance does nothing.
        let other = bridge::HoldToken {
            instance: CompositorInstance([9; 16]),
            ..token
        };
        let foreign = Input {
            now,
            event: lock_event(Report::SleepOver { token: other }),
        };
        assert!(step(state, foreign).0.sleep_held());
        let ends = Input {
            now,
            event: lock_event(over(token.generation)),
        };
        let (state, _) = step(state, ends);
        assert!(!state.sleep_held());
        // A later sleep opens a new hold; the report of the earlier hold's own
        // token, replayed in it, does not end it.
        let next = Input {
            now,
            event: lock_event(Report::PrepareForSleep { nonce: 8 }),
        };
        let (state, effects) = step(state, next);
        assert!(state.sleep_held());
        let current = effects
            .iter()
            .copied()
            .filter_map(order)
            .find_map(|o| match o {
                Order::ReleaseSleepInhibitor { token, .. } => Some(token),
                _ => None,
            })
            .expect("a release order for the second sleep");
        assert_ne!(current.generation, token.generation);
        let replay = Input {
            now,
            event: lock_event(over(token.generation)),
        };
        assert!(step(state, replay).0.sleep_held());
        let ends = Input {
            now,
            event: lock_event(over(current.generation)),
        };
        assert!(!step(state, ends).0.sleep_held());
    }
}

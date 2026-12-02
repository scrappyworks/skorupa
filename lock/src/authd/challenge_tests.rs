use std::os::unix::net::UnixStream;

use proptest::prelude::*;
use skorupa_protocol::{Attempt, Challenge, CompositorInstance, LockEpoch, SessionId};

use super::Challenges;

fn channel() -> UnixStream {
    UnixStream::pair().unwrap().0
}

fn challenge(instance: u8, session: &[u8], epoch: u64, attempt: u32) -> Challenge {
    Challenge {
        compositor_instance: CompositorInstance([instance; 16]),
        session: SessionId::new(session).unwrap(),
        epoch: LockEpoch(epoch),
        attempt: Attempt(attempt),
    }
}

#[test]
fn req_auth_019_only_later_bindings_are_admitted() {
    let mut challenges = Challenges::default();
    assert!(challenges.claim_check().is_none());
    assert!(challenges.admit(challenge(1, b"c2", 3, 1), channel()));
    for refused in [
        challenge(1, b"c2", 3, 1),
        challenge(1, b"c2", 3, 0),
        challenge(1, b"c2", 2, 9),
        challenge(2, b"c2", 4, 0),
        challenge(1, b"c3", 4, 0),
    ] {
        assert!(!challenges.would_admit(&refused), "{refused:?}");
        assert!(!challenges.admit(refused, channel()), "{refused:?}");
    }
    assert_eq!(
        challenges.claim_check().map(|(held, _)| held),
        Some(challenge(1, b"c2", 3, 1))
    );
    assert!(challenges.admit(challenge(1, b"c2", 3, 2), channel()));
    assert!(challenges.admit(challenge(1, b"c2", 4, 0), channel()));
}

#[test]
fn req_auth_019_one_check_per_admitted_challenge() {
    let mut challenges = Challenges::default();
    assert!(challenges.admit(challenge(1, b"c2", 1, 1), channel()));
    assert!(challenges.claim_check().is_some());
    assert!(challenges.claim_check().is_none());
    // A replay of the checked binding does not reopen it.
    assert!(!challenges.admit(challenge(1, b"c2", 1, 1), channel()));
    assert!(challenges.claim_check().is_none());
}

proptest! {
    /// Any order and repetition of challenges yields at most one check per
    /// binding, each for a binding later than the one checked before it.
    #[test]
    fn req_auth_019_replays_never_allow_a_second_check(
        steps in proptest::collection::vec((0u8..2, 0u64..3, 0u32..3, any::<bool>()), 0..40)
    ) {
        let mut challenges = Challenges::default();
        let mut checked: Vec<(u64, u32)> = Vec::new();
        for (instance, epoch, attempt, claim) in steps {
            challenges.admit(challenge(instance, b"c2", epoch, attempt), channel());
            if claim && let Some((held, _)) = challenges.claim_check() {
                let binding = (held.epoch.0, held.attempt.0);
                prop_assert!(checked.last().is_none_or(|last| *last < binding));
                checked.push(binding);
            }
        }
    }
}

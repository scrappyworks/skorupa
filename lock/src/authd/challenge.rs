use std::os::unix::net::UnixStream;

use skorupa_protocol::Challenge;

/// The binding `authd` may judge on one compositor connection (REQ-AUTH-019,
/// `authdRecvChallenge` and `authdRecvCred` in `spec/lock.qnt`), with the
/// credential channel that challenge names (REQ-AUTH-018). A new connection
/// starts with a fresh value; nothing carries across restarts.
#[derive(Debug, Default)]
pub struct Challenges {
    current: Option<Challenge>,
    /// Taken by the one claim; dropped unread when a later challenge arrives.
    credential: Option<UnixStream>,
}

impl Challenges {
    /// Holds `next` only if it is strictly later than the held challenge:
    /// same compositor instance and session, then a later epoch, or the same
    /// epoch and a later attempt. Its `credential` channel replaces, and so
    /// closes, the previous one. A refused challenge changes nothing and its
    /// channel is closed unread.
    pub fn admit(&mut self, next: Challenge, credential: UnixStream) -> bool {
        let later = self.would_admit(&next);
        if later {
            self.current = Some(next);
            self.credential = Some(credential);
        }
        later
    }

    /// Whether [`Self::admit`] would hold `next`, so a caller can refuse a
    /// stale challenge before it asks for a credential channel.
    #[must_use]
    pub fn would_admit(&self, next: &Challenge) -> bool {
        self.current.is_none_or(|held| {
            held.compositor_instance == next.compositor_instance
                && held.session == next.session
                && (held.epoch, held.attempt) < (next.epoch, next.attempt)
        })
    }

    /// Claims the one `pwcheck` run for the held challenge: the binding its
    /// verdict must carry and the only channel its credential may come from.
    /// `None` without a challenge or after the claim.
    pub fn claim_check(&mut self) -> Option<(Challenge, UnixStream)> {
        Some((self.current?, self.credential.take()?))
    }
}

#[cfg(test)]
#[path = "challenge_tests.rs"]
mod tests;

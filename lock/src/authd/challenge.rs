use skorupa_protocol::Challenge;

/// The binding `authd` may judge on one compositor connection (REQ-AUTH-019,
/// `authdRecvChallenge` and `authdRecvCred` in `spec/lock.qnt`). A new
/// connection starts with a fresh value; nothing carries across restarts.
#[derive(Debug, Default)]
pub struct Challenges {
    current: Option<Challenge>,
    checked: bool,
}

impl Challenges {
    /// Holds `next` only if it is strictly later than the held challenge:
    /// same compositor instance and session, then a later epoch, or the same
    /// epoch and a later attempt. A refused challenge changes nothing.
    pub fn admit(&mut self, next: Challenge) -> bool {
        let later = self.current.is_none_or(|held| {
            held.compositor_instance == next.compositor_instance
                && held.session == next.session
                && (held.epoch, held.attempt) < (next.epoch, next.attempt)
        });
        if later {
            self.current = Some(next);
            self.checked = false;
        }
        later
    }

    /// Claims the one `pwcheck` run for the held challenge and returns the
    /// binding its verdict must carry. `None` without a challenge or after
    /// the claim.
    pub fn claim_check(&mut self) -> Option<Challenge> {
        if self.checked {
            return None;
        }
        let held = self.current?;
        self.checked = true;
        Some(held)
    }
}

#[cfg(test)]
#[path = "challenge_tests.rs"]
mod tests;

use std::cell::Cell;

/// Policy inputs classified by PAM message type, never by message text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Message {
    HiddenPrompt,
    VisiblePrompt,
    Info,
    Error,
    Unsupported,
}

/// The response the adapter should send. Carries no credential bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub enum Response {
    /// Prepare a password reply and report its handoff with
    /// [`Conversation::password_delivered`].
    UsePassword,
    Acknowledge,
    Reject,
}

/// One transaction's conversation policy. The adapter owns the password borrow.
#[derive(Default)]
pub struct Conversation(Cell<Stage>);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Stage {
    #[default]
    BeforeAuthentication,
    AwaitingPassword,
    PasswordRequested,
    PasswordDelivered,
    AuthenticationAborted,
    AfterAuthentication,
    Failed,
}

/// The caller must scope this guard to authentication and complete or drop it
/// before any later PAM operation. Dropping it on error or unwind disables
/// password responses before transaction cleanup.
#[must_use]
pub(super) struct Authentication<'a>(&'a Conversation);

impl Authentication<'_> {
    /// Record a successful native authentication, requiring a delivered reply.
    #[must_use]
    pub(super) fn complete(self) -> bool {
        self.0
            .advance(Stage::PasswordDelivered, Stage::AfterAuthentication)
    }
}

impl Drop for Authentication<'_> {
    fn drop(&mut self) {
        self.0.close_authentication();
    }
}

impl Conversation {
    /// Enter the only phase in which a hidden prompt can request the password.
    #[must_use]
    pub(super) fn begin_authentication(&self) -> Option<Authentication<'_>> {
        self.advance(Stage::BeforeAuthentication, Stage::AwaitingPassword)
            .then(|| Authentication(self))
    }

    /// Classify one message. A rejected message latches a permanent failure.
    pub fn respond(&self, message: Message) -> Response {
        match (self.0.get(), message) {
            (Stage::Failed, _) => Response::Reject,
            (_, Message::Info | Message::Error) => Response::Acknowledge,
            (Stage::AwaitingPassword, Message::HiddenPrompt) => {
                self.0.set(Stage::PasswordRequested);
                Response::UsePassword
            }
            _ => {
                self.callback_failed();
                Response::Reject
            }
        }
    }

    /// Latch any error the adapter detects while building or delivering a
    /// reply, even if a PAM module later reports success.
    pub fn callback_failed(&self) {
        self.0.set(Stage::Failed);
    }

    /// Acknowledge the password reply only when the complete response batch
    /// is ready to hand off to PAM on callback success, not at prompt dispatch.
    /// If this returns false the batch must be rejected. Any later delivery
    /// failure must still be latched using [`Self::callback_failed`].
    #[must_use]
    pub fn password_delivered(&self) -> bool {
        self.advance(Stage::PasswordRequested, Stage::PasswordDelivered)
    }

    /// Checks that authentication completed with a delivered reply and no
    /// callback error so far. Recheck after PAM finalization before accepting:
    /// a later callback can still latch failure.
    #[must_use]
    pub(super) fn permits_acceptance(&self) -> bool {
        self.0.get() == Stage::AfterAuthentication
    }

    pub(super) fn failed(&self) -> bool {
        self.0.get() == Stage::Failed
    }

    fn close_authentication(&self) {
        match self.0.get() {
            Stage::PasswordRequested => self.callback_failed(),
            Stage::AwaitingPassword | Stage::PasswordDelivered => {
                self.0.set(Stage::AuthenticationAborted);
            }
            _ => {}
        }
    }

    fn advance(&self, from: Stage, to: Stage) -> bool {
        if self.0.get() != from {
            self.callback_failed();
            return false;
        }
        self.0.set(to);
        true
    }
}

#[cfg(test)]
#[path = "conversation_tests.rs"]
mod tests;

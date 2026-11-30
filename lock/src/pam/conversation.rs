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
    UsePassword,
    Acknowledge,
    Reject,
}

/// One transaction's conversation policy. The adapter owns the password borrow.
#[derive(Default)]
pub struct Conversation(Stage);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Stage {
    #[default]
    BeforeAuthentication,
    AwaitingPassword,
    PasswordRequested,
    AfterAuthentication,
    Failed,
}

impl Conversation {
    /// Enter the only phase in which a hidden prompt can request the password.
    /// Returns false, and latches failure, if called out of order.
    #[must_use]
    pub fn begin_authentication(&mut self) -> bool {
        self.advance(Stage::BeforeAuthentication, Stage::AwaitingPassword)
    }

    /// Classify one message. A rejected message latches a permanent failure.
    pub fn respond(&mut self, message: Message) -> Response {
        match (self.0, message) {
            (Stage::Failed, _) => Response::Reject,
            (_, Message::Info | Message::Error) => Response::Acknowledge,
            (Stage::AwaitingPassword, Message::HiddenPrompt) => {
                self.0 = Stage::PasswordRequested;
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
    pub fn callback_failed(&mut self) {
        self.0 = Stage::Failed;
    }

    /// Call after successful `pam_authenticate`. A missing password request
    /// prevents the account step. No later message can request the password.
    #[must_use]
    pub fn end_authentication(&mut self) -> bool {
        self.advance(Stage::PasswordRequested, Stage::AfterAuthentication)
    }

    /// Check after transaction finalization. This is necessary, not sufficient,
    /// for acceptance: PAM status and account identity must also be checked.
    #[must_use]
    pub fn permits_acceptance(&self) -> bool {
        self.0 == Stage::AfterAuthentication
    }

    fn advance(&mut self, from: Stage, to: Stage) -> bool {
        if self.0 != from {
            self.callback_failed();
            return false;
        }
        self.0 = to;
        true
    }
}

#[cfg(test)]
#[path = "conversation_tests.rs"]
mod tests;

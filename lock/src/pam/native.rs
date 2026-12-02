//! Linux-PAM backend over the pinned `pam-client2` fork. The fork owns the
//! FFI; this module only maps its safe API onto the transaction policy.
//!
//! Ownership under `pam_conv(3)`: the reply copy made here is handed to the
//! fork, which wipes it after duplicating it into PAM-owned memory and wipes
//! that copy too unless the whole batch succeeds. After a successful callback
//! the calling module owns the reply; wiping it is the module's job.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::os::unix::ffi::OsStringExt;
use std::path::Path;

use pam_client2::{Context, ConversationHandler, ErrorCode, Flag};
use skorupa_protocol::password::Password;
use zeroize::Zeroize;

use super::{Backend, Conversation, Message, OperationError, Response, Transaction};

/// The only directory `pwcheck` reads stacks from. It must not hold `other`,
/// so a stack without an `account` group has nothing to fall back to and
/// `pam_acct_mgmt` fails instead of running another service's policy.
pub const PAM_DIR: &str = "/etc/skorupa/pam.d";
const MAX_SERVICE_LEN: usize = 64;

/// The production backend. Starts one native transaction per check.
#[derive(Debug, Default)]
pub struct LinuxPam;

impl Backend for LinuxPam {
    type Started<'a> = Started<'a>;

    fn start<'a>(
        &'a mut self,
        service: &OsStr,
        user: &OsStr,
        conversation: &'a Conversation,
        password: Password<'a>,
    ) -> Result<Started<'a>, OperationError> {
        let dir = Path::new(PAM_DIR);
        let service = trusted_service(service, |name| stack_present(dir, name))?;
        // Exact for the accepted domain: valid UTF-8 has one byte encoding.
        let user = user
            .to_str()
            .filter(|user| !user.is_empty())
            .ok_or(OperationError::Unavailable)?;
        let handler = Handler {
            policy: conversation,
            password,
        };
        Context::new_in_confdir(service, Some(user), handler, dir)
            .map(|context| Started { context })
            .map_err(|error| map(error.code()))
    }
}

/// One started native transaction. Dropping it without [`Transaction::end`]
/// still ends it once.
pub struct Started<'a> {
    context: Context<Handler<'a>>,
}

impl Transaction for Started<'_> {
    fn authenticate(&mut self) -> Result<(), OperationError> {
        self.context
            .authenticate(Flag::SILENT | Flag::DISALLOW_NULL_AUTHTOK)
            .map_err(|error| map(error.code()))
    }

    fn user(&self) -> Result<Option<OsString>, OperationError> {
        self.context
            .user_bytes()
            .map(|user| user.map(OsString::from_vec))
            .map_err(|_| OperationError::Unavailable)
    }

    fn account(&mut self) -> Result<(), OperationError> {
        self.context
            .acct_mgmt(Flag::SILENT | Flag::DISALLOW_NULL_AUTHTOK)
            .map_err(|error| map(error.code()))
    }

    fn end(self) -> Result<(), OperationError> {
        self.context.end().map_err(|_| OperationError::Unavailable)
    }
}

/// Accepts a service name only if Linux-PAM would read that exact stack from
/// [`PAM_DIR`] with no `other` beside it.
fn trusted_service(service: &OsStr, exists: impl Fn(&str) -> bool) -> Result<&str, OperationError> {
    service
        .to_str()
        .filter(|name| {
            (1..=MAX_SERVICE_LEN).contains(&name.len())
                && *name != "other"
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && exists(name)
        })
        .ok_or(OperationError::Unavailable)
}

/// The named stack exists in `dir` and nothing there could stand in for a
/// management group it lacks.
fn stack_present(dir: &Path, name: &str) -> bool {
    dir.join(name).is_file() && !dir.join("other").exists()
}

/// Policy denials. Everything else, including conversation and system
/// errors, is infrastructure failure and never a reason to unlock.
fn map(code: ErrorCode) -> OperationError {
    match code {
        ErrorCode::AUTH_ERR
        | ErrorCode::PERM_DENIED
        | ErrorCode::USER_UNKNOWN
        | ErrorCode::MAXTRIES
        | ErrorCode::ACCT_EXPIRED
        | ErrorCode::NEW_AUTHTOK_REQD
        | ErrorCode::AUTHTOK_EXPIRED => OperationError::Denied,
        _ => OperationError::Unavailable,
    }
}

struct Handler<'a> {
    policy: &'a Conversation,
    password: Password<'a>,
}

impl Handler<'_> {
    fn refuse(&self, message: Message) -> ErrorCode {
        let _ = self.policy.respond(message);
        self.policy.callback_failed();
        ErrorCode::CONV_ERR
    }

    fn reply(&self) -> Result<CString, ErrorCode> {
        let bytes = self.password.as_bytes();
        // Room for the terminator up front, so `CString::new` never moves
        // the secret into a new allocation.
        let mut reply = Vec::new();
        if reply.try_reserve_exact(bytes.len() + 1).is_err() {
            self.policy.callback_failed();
            return Err(ErrorCode::BUF_ERR);
        }
        reply.extend_from_slice(bytes);
        match CString::new(reply) {
            Ok(reply) if self.policy.password_delivered() => Ok(reply),
            Ok(reply) => {
                reply.into_bytes().zeroize();
                Err(ErrorCode::CONV_ERR)
            }
            Err(error) => {
                error.into_vec().zeroize();
                self.policy.callback_failed();
                Err(ErrorCode::CONV_ERR)
            }
        }
    }
}

impl ConversationHandler for Handler<'_> {
    fn prompt_echo_on(&mut self, _prompt: &CStr) -> Result<CString, ErrorCode> {
        Err(self.refuse(Message::VisiblePrompt))
    }

    fn prompt_echo_off(&mut self, _prompt: &CStr) -> Result<CString, ErrorCode> {
        match self.policy.respond(Message::HiddenPrompt) {
            Response::UsePassword => self.reply(),
            Response::Acknowledge | Response::Reject => {
                self.policy.callback_failed();
                Err(ErrorCode::CONV_ERR)
            }
        }
    }

    fn text_info(&mut self, _message: &CStr) {
        let _ = self.policy.respond(Message::Info);
    }

    fn error_msg(&mut self, _message: &CStr) {
        let _ = self.policy.respond(Message::Error);
    }

    fn radio_prompt(&mut self, _prompt: &CStr) -> Result<bool, ErrorCode> {
        Err(self.refuse(Message::Unsupported))
    }

    fn binary_prompt(&mut self, _type: u8, _data: &[u8]) -> Result<(u8, Vec<u8>), ErrorCode> {
        Err(self.refuse(Message::Unsupported))
    }

    fn conversation_failed(&mut self) {
        self.policy.callback_failed();
    }
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;

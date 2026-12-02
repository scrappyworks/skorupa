use super::*;
use crate::pam::{Message, Response};
use std::cell::{Cell, RefCell};
use std::os::unix::ffi::OsStringExt;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Call {
    Start,
    Authenticate,
    User,
    Account,
    End,
}

const USER: &str = "fixture-user\u{fffd}";

#[derive(Clone, Copy, Default)]
enum Identity {
    #[default]
    Expected,
    Missing,
    Mangled,
    ReadError,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum AuthConversation {
    #[default]
    Deliver,
    NoPrompt,
    NoDelivery,
    Unwind,
}

#[derive(Default)]
struct Script {
    calls: RefCell<Vec<Call>>,
    fault: Option<Call>,
    end_fails: bool,
    auth_user: Identity,
    account_user: Identity,
    bad_callback: Option<Call>,
    auth_conversation: AuthConversation,
    prompt_at_end: bool,
    end_reply: Cell<Option<Response>>,
}

impl Backend for Script {
    type Started<'a> = Scripted<'a>;

    fn start<'a>(
        &'a mut self,
        service: &OsStr,
        user: &OsStr,
        conversation: &'a Conversation,
        password: Password<'a>,
    ) -> Result<Self::Started<'a>, OperationError> {
        assert_eq!(service, OsStr::new("fixture-service"));
        assert_eq!(user, OsStr::new(USER));
        assert!(password.as_bytes() == [0xff]);
        self.record(Call::Start)?;
        Ok(Scripted {
            script: self,
            conversation,
            in_account: false,
            ended: false,
        })
    }
}

impl Script {
    fn record(&self, call: Call) -> Result<(), OperationError> {
        self.calls.borrow_mut().push(call);
        if self.fault == Some(call) || (call == Call::End && self.end_fails) {
            return Err(match call {
                Call::Authenticate | Call::Account => OperationError::Denied,
                _ => OperationError::Unavailable,
            });
        }
        Ok(())
    }
}

struct Scripted<'a> {
    script: &'a Script,
    conversation: &'a Conversation,
    in_account: bool,
    ended: bool,
}

impl Transaction for Scripted<'_> {
    fn authenticate(&mut self) -> Result<(), OperationError> {
        let status = self.script.record(Call::Authenticate);
        assert_ne!(
            self.script.auth_conversation,
            AuthConversation::Unwind,
            "scripted backend panicked"
        );
        if self.script.auth_conversation != AuthConversation::NoPrompt {
            assert_eq!(
                self.conversation.respond(Message::HiddenPrompt),
                Response::UsePassword
            );
            if self.script.auth_conversation == AuthConversation::Deliver {
                assert!(self.conversation.password_delivered());
            }
        }
        if self.script.bad_callback == Some(Call::Authenticate) {
            self.conversation.callback_failed();
        }
        status
    }

    fn user(&self) -> Result<Option<OsString>, OperationError> {
        self.script.record(Call::User)?;
        let scripted = if self.in_account {
            &self.script.account_user
        } else {
            &self.script.auth_user
        };
        Ok(match scripted {
            Identity::Expected => Some(USER.into()),
            Identity::Missing => None,
            Identity::ReadError => return Err(OperationError::Unavailable),
            // This value would match USER after lossy UTF-8 conversion.
            Identity::Mangled => Some(OsString::from_vec(b"fixture-user\xff".to_vec())),
        })
    }

    fn account(&mut self) -> Result<(), OperationError> {
        self.in_account = true;
        self.script.record(Call::Account)?;
        if self.script.bad_callback == Some(Call::Account) {
            self.conversation.callback_failed();
        }
        Ok(())
    }

    fn end(mut self) -> Result<(), OperationError> {
        self.ended = true;
        self.teardown_prompt();
        if self.script.bad_callback == Some(Call::End) {
            self.conversation.callback_failed();
        }
        self.script.record(Call::End)
    }
}

impl Scripted<'_> {
    fn teardown_prompt(&self) {
        if self.script.prompt_at_end {
            self.script
                .end_reply
                .set(Some(self.conversation.respond(Message::HiddenPrompt)));
        }
    }
}

impl Drop for Scripted<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.teardown_prompt();
        }
    }
}

fn run(script: &mut Script) -> Result<(), Rejection> {
    check(
        script,
        OsStr::new("fixture-service"),
        OsStr::new(USER),
        Password::new(&[0xff]).unwrap(),
    )
}

const COMPLETE: [Call; 6] = [
    Call::Start,
    Call::Authenticate,
    Call::User,
    Call::Account,
    Call::User,
    Call::End,
];

#[test]
fn req_auth_005_checks_both_users_then_ends() {
    let mut script = Script::default();
    assert_eq!(run(&mut script), Ok(()));
    assert_eq!(*script.calls.borrow(), COMPLETE);
}

#[test]
fn req_auth_003_pam_errors_fail_closed_and_started_transactions_end_once() {
    for (fault, expected, calls) in [
        (Call::Start, Rejection::Start, &COMPLETE[..1]),
        (
            Call::Authenticate,
            Rejection::Authentication(OperationError::Denied),
            &[Call::Start, Call::Authenticate, Call::End],
        ),
        (
            Call::User,
            Rejection::AuthenticationUserRead(OperationError::Unavailable),
            &[Call::Start, Call::Authenticate, Call::User, Call::End],
        ),
        (
            Call::Account,
            Rejection::Account(OperationError::Denied),
            &[
                Call::Start,
                Call::Authenticate,
                Call::User,
                Call::Account,
                Call::End,
            ],
        ),
        (Call::End, Rejection::End, &COMPLETE[..]),
    ] {
        let mut script = Script {
            fault: Some(fault),
            ..Script::default()
        };
        assert_eq!(run(&mut script), Err(expected));
        assert_eq!(*script.calls.borrow(), calls);
    }
    let mut script = Script {
        fault: Some(Call::Authenticate),
        end_fails: true,
        ..Script::default()
    };
    assert_eq!(run(&mut script), Err(Rejection::End));
    assert_eq!(
        *script.calls.borrow(),
        [Call::Start, Call::Authenticate, Call::End]
    );
}

#[test]
fn req_auth_005_identity_mismatch_or_absence_at_either_stage_denies() {
    for user in [Identity::Missing, Identity::Mangled] {
        let mut auth = Script {
            auth_user: user,
            ..Script::default()
        };
        assert_eq!(run(&mut auth), Err(Rejection::AuthenticationUser));
        assert_eq!(
            *auth.calls.borrow(),
            [Call::Start, Call::Authenticate, Call::User, Call::End]
        );

        let mut account = Script {
            account_user: user,
            ..Script::default()
        };
        assert_eq!(run(&mut account), Err(Rejection::AccountUser));
        assert_eq!(*account.calls.borrow(), COMPLETE);
    }
}

#[test]
fn req_auth_003_identity_read_errors_are_distinct_from_mismatches() {
    let mut auth = Script {
        auth_user: Identity::ReadError,
        ..Script::default()
    };
    assert_eq!(
        run(&mut auth),
        Err(Rejection::AuthenticationUserRead(
            OperationError::Unavailable
        ))
    );
    assert_eq!(
        *auth.calls.borrow(),
        [Call::Start, Call::Authenticate, Call::User, Call::End]
    );

    let mut account = Script {
        account_user: Identity::ReadError,
        ..Script::default()
    };
    assert_eq!(
        run(&mut account),
        Err(Rejection::AccountUserRead(OperationError::Unavailable))
    );
    assert_eq!(*account.calls.borrow(), COMPLETE);
}

#[test]
fn req_auth_003_callback_errors_cannot_be_hidden_by_success() {
    for step in [Call::Authenticate, Call::Account, Call::End] {
        let mut script = Script {
            bad_callback: Some(step),
            ..Script::default()
        };
        assert_eq!(run(&mut script), Err(Rejection::Conversation));
        let calls = script.calls.borrow();
        assert_eq!(calls.last(), Some(&Call::End));
        assert_eq!(calls.contains(&Call::Account), step != Call::Authenticate);
    }
}

#[test]
fn req_auth_003_callback_failure_is_not_a_policy_denial() {
    let mut script = Script {
        fault: Some(Call::Authenticate),
        bad_callback: Some(Call::Authenticate),
        ..Script::default()
    };
    assert_eq!(run(&mut script), Err(Rejection::Conversation));
    assert_eq!(
        *script.calls.borrow(),
        [Call::Start, Call::Authenticate, Call::End]
    );
}

#[test]
fn req_auth_005_nominal_auth_success_without_a_password_skips_account() {
    let mut script = Script {
        auth_conversation: AuthConversation::NoPrompt,
        ..Script::default()
    };
    assert_eq!(run(&mut script), Err(Rejection::Conversation));
    assert_eq!(
        *script.calls.borrow(),
        [Call::Start, Call::Authenticate, Call::User, Call::End]
    );
}

#[test]
fn req_auth_007_failed_auth_does_not_answer_a_cleanup_prompt() {
    let mut script = Script {
        fault: Some(Call::Authenticate),
        auth_conversation: AuthConversation::NoPrompt,
        prompt_at_end: true,
        ..Script::default()
    };
    let result = run(&mut script);
    assert_eq!(script.end_reply.get(), Some(Response::Reject));
    assert_eq!(result, Err(Rejection::Conversation));
    assert_eq!(
        *script.calls.borrow(),
        [Call::Start, Call::Authenticate, Call::End]
    );
}

#[test]
fn req_auth_007_auth_unwind_does_not_answer_a_drop_cleanup_prompt() {
    let mut script = Script {
        auth_conversation: AuthConversation::Unwind,
        prompt_at_end: true,
        ..Script::default()
    };
    let run = catch_unwind(AssertUnwindSafe(|| run(&mut script)));
    assert!(run.is_err());
    assert_eq!(script.end_reply.get(), Some(Response::Reject));
}

#[test]
fn req_auth_005_request_without_delivery_does_not_permit_acceptance() {
    let mut script = Script {
        auth_conversation: AuthConversation::NoDelivery,
        ..Script::default()
    };
    assert_eq!(run(&mut script), Err(Rejection::Conversation));
    assert!(!script.calls.borrow().contains(&Call::Account));
}

#[test]
fn req_auth_003_early_denial_without_a_cleanup_prompt_stays_a_denial() {
    let mut script = Script {
        fault: Some(Call::Authenticate),
        auth_conversation: AuthConversation::NoPrompt,
        ..Script::default()
    };
    assert_eq!(
        run(&mut script),
        Err(Rejection::Authentication(OperationError::Denied))
    );
    assert_eq!(
        *script.calls.borrow(),
        [Call::Start, Call::Authenticate, Call::End]
    );
}

#[test]
fn req_auth_003_denial_with_an_undelivered_reply_is_a_conversation_failure() {
    let mut script = Script {
        fault: Some(Call::Authenticate),
        auth_conversation: AuthConversation::NoDelivery,
        ..Script::default()
    };
    assert_eq!(run(&mut script), Err(Rejection::Conversation));
    assert_eq!(
        *script.calls.borrow(),
        [Call::Start, Call::Authenticate, Call::End]
    );
}

fn worker_request(
    script: &mut Script,
    bytes: &[u8],
    eof: bool,
    deadline: std::time::Instant,
) -> crate::pam::WorkerOutcome {
    use std::io::Write;
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;

    let (mut sender, receiver) = UnixStream::pair().unwrap();
    sender.write_all(bytes).unwrap();
    if eof {
        sender.shutdown(Shutdown::Write).unwrap();
    }
    let run = || {
        crate::pam::check_request(
            receiver,
            deadline,
            script,
            OsStr::new("fixture-service"),
            OsStr::new(USER),
        )
    };
    if eof {
        run()
    } else {
        crate::password::tests::with_open_write_end(sender, run)
    }
}

const REQUEST: &[u8] = b"\x03\0\0\0\x01\x03\xff";

#[test]
fn req_auth_006_worker_calls_pam_only_after_one_complete_request() {
    use crate::pam::WorkerOutcome;
    use std::time::{Duration, Instant};

    for bytes in [
        &REQUEST[..REQUEST.len() - 1],
        b"\x03\0\0\0\x01\x03\0",
        b"\x03\0\0\0\x01\x03\xff\x03\0\0\0\x01\x03\xff",
    ] {
        let mut script = Script::default();
        assert_eq!(
            worker_request(
                &mut script,
                bytes,
                true,
                Instant::now() + Duration::from_secs(2)
            ),
            WorkerOutcome::Unavailable
        );
        assert!(script.calls.borrow().is_empty());
    }
    let mut script = Script::default();
    assert_eq!(
        worker_request(
            &mut script,
            REQUEST,
            false,
            Instant::now() + Duration::from_millis(20),
        ),
        WorkerOutcome::Unavailable
    );
    assert!(script.calls.borrow().is_empty());
    assert_eq!(
        worker_request(
            &mut script,
            REQUEST,
            true,
            Instant::now() + Duration::from_secs(2)
        ),
        WorkerOutcome::Accepted
    );
    assert_eq!(*script.calls.borrow(), COMPLETE);
}

#[test]
fn req_auth_003_worker_only_reports_policy_denial_after_checked_cleanup() {
    use crate::pam::WorkerOutcome;
    use std::time::{Duration, Instant};

    for (script, expected) in [
        (
            Script {
                fault: Some(Call::Authenticate),
                ..Script::default()
            },
            WorkerOutcome::Denied,
        ),
        (
            Script {
                fault: Some(Call::Account),
                ..Script::default()
            },
            WorkerOutcome::Denied,
        ),
        (
            Script {
                fault: Some(Call::Account),
                end_fails: true,
                ..Script::default()
            },
            WorkerOutcome::Unavailable,
        ),
        (
            Script {
                bad_callback: Some(Call::End),
                ..Script::default()
            },
            WorkerOutcome::Unavailable,
        ),
        (
            Script {
                account_user: Identity::Mangled,
                ..Script::default()
            },
            WorkerOutcome::Unavailable,
        ),
    ] {
        let mut script = script;
        assert_eq!(
            worker_request(
                &mut script,
                REQUEST,
                true,
                Instant::now() + Duration::from_secs(2)
            ),
            expected
        );
    }
}

#[test]
fn req_auth_006_worker_replies_with_exactly_its_outcome() {
    use crate::pam::WorkerOutcome;
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    for (mut script, bytes, expected) in [
        (Script::default(), REQUEST, WorkerOutcome::Accepted),
        (
            Script {
                fault: Some(Call::Authenticate),
                ..Script::default()
            },
            REQUEST,
            WorkerOutcome::Denied,
        ),
        (Script::default(), &REQUEST[..3], WorkerOutcome::Unavailable),
    ] {
        let (mut peer, worker) = UnixStream::pair().unwrap();
        peer.write_all(bytes).unwrap();
        peer.shutdown(Shutdown::Write).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let outcome = crate::pam::check_request(
            worker,
            deadline,
            &mut script,
            OsStr::new("fixture-service"),
            OsStr::new(USER),
        );
        assert_eq!(outcome, expected);
        let mut reply = Vec::new();
        peer.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, [expected as u8]);
    }
}

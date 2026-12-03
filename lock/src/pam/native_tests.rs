use std::ffi::OsStr;

use pam_client2::{ConversationHandler, ErrorCode};
use skorupa_protocol::password::Password;

use super::{Handler, map, stack_present, trusted_service};
use crate::pam::{Conversation, OperationError};

const SECRET: &[u8] = b"synthetic \xff secret";

fn handler(policy: &Conversation) -> Handler<'_> {
    Handler {
        policy,
        password: Password::new(SECRET).unwrap(),
    }
}

#[test]
fn req_auth_003_only_policy_codes_are_denials() {
    for code in [
        ErrorCode::AUTH_ERR,
        ErrorCode::PERM_DENIED,
        ErrorCode::USER_UNKNOWN,
        ErrorCode::MAXTRIES,
        ErrorCode::ACCT_EXPIRED,
        ErrorCode::NEW_AUTHTOK_REQD,
        ErrorCode::AUTHTOK_EXPIRED,
    ] {
        assert_eq!(map(code), OperationError::Denied, "{code:?}");
    }
    for code in [
        ErrorCode::CONV_ERR,
        ErrorCode::BUF_ERR,
        ErrorCode::SYSTEM_ERR,
        ErrorCode::SERVICE_ERR,
        ErrorCode::OPEN_ERR,
        ErrorCode::ABORT,
        ErrorCode::AUTHINFO_UNAVAIL,
        ErrorCode::CRED_INSUFFICIENT,
        ErrorCode::INCOMPLETE,
    ] {
        assert_eq!(map(code), OperationError::Unavailable, "{code:?}");
    }
}

#[test]
fn req_auth_003_service_must_name_an_existing_stack() {
    let present = |_: &str| true;
    assert_eq!(
        trusted_service(OsStr::new("skorupa-lock"), present),
        Ok("skorupa-lock")
    );
    let long = "a".repeat(65);
    for name in ["", "other", "../other", "Skorupa", "a/b", "a.b", &long] {
        assert_eq!(
            trusted_service(OsStr::new(name), present),
            Err(OperationError::Unavailable),
            "{name:?}"
        );
    }
    assert_eq!(
        trusted_service(OsStr::new("skorupa-lock"), |_| false),
        Err(OperationError::Unavailable)
    );
}

#[test]
fn req_auth_007_hidden_prompt_gets_unchanged_bytes_once() {
    let policy = Conversation::default();
    let mut handler = handler(&policy);
    let authentication = policy.begin_authentication().unwrap();
    handler.text_info(c"info");
    let reply = handler.prompt_echo_off(c"any text").unwrap();
    assert_eq!(reply.as_bytes(), SECRET);
    handler.error_msg(c"notice");
    assert!(authentication.complete());
    assert!(policy.permits_acceptance());

    assert_eq!(handler.prompt_echo_off(c"again"), Err(ErrorCode::CONV_ERR));
    assert!(policy.failed());
}

#[test]
fn req_auth_005_prompt_outside_authentication_fails_closed() {
    let policy = Conversation::default();
    let mut handler = handler(&policy);
    assert_eq!(handler.prompt_echo_off(c"early"), Err(ErrorCode::CONV_ERR));
    assert!(policy.failed());
    assert!(policy.begin_authentication().is_none());
}

#[test]
fn req_auth_005_other_prompts_latch_failure() {
    let cases: [fn(&mut Handler<'_>) -> bool; 3] = [
        |h| h.prompt_echo_on(c"login").is_err(),
        |h| h.radio_prompt(c"yes?").is_err(),
        |h| h.binary_prompt(1, &[]).is_err(),
    ];
    for refuse in cases {
        let policy = Conversation::default();
        let mut handler = handler(&policy);
        let authentication = policy.begin_authentication().unwrap();
        assert!(refuse(&mut handler));
        assert!(!authentication.complete());
        assert!(policy.failed());
    }
}

#[test]
fn req_auth_005_adapter_failure_after_delivery_latches() {
    let policy = Conversation::default();
    let mut handler = handler(&policy);
    let authentication = policy.begin_authentication().unwrap();
    assert!(handler.prompt_echo_off(c"password").is_ok());
    handler.conversation_failed();
    assert!(!authentication.complete());
    handler.text_info(c"later");
    assert!(policy.failed());
    assert!(!policy.permits_acceptance());
}

#[test]
fn req_auth_005_an_other_stack_in_the_directory_refuses_every_service() {
    let dir = std::env::temp_dir().join(format!("skorupa-pam-dir-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("skorupa-lock"), "").unwrap();
    let present = stack_present(&dir, "skorupa-lock");
    let missing = stack_present(&dir, "skorupa-other-name");
    std::fs::write(dir.join("other"), "").unwrap();
    let shadowed = stack_present(&dir, "skorupa-lock");
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(present);
    assert!(!missing);
    assert!(!shadowed);
}

#[test]
fn req_auth_014_prompt_and_message_text_never_changes_the_outcome() {
    // Text is localized and module-defined: empty, English, Polish, very long.
    let long = std::ffi::CString::new("p".repeat(4096)).unwrap();
    let texts = [c"", c"Password: ", c"Has\xc5\x82o: ", long.as_c_str()];
    let outcomes: Vec<_> = texts
        .iter()
        .map(|text| {
            let policy = Conversation::default();
            let mut handler = handler(&policy);
            let authentication = policy.begin_authentication().unwrap();
            handler.text_info(text);
            handler.error_msg(text);
            // Compare the reply in place and keep only the verdict, so a
            // failed assertion never prints the fixture password.
            let hidden = handler
                .prompt_echo_off(text)
                .map(|reply| zeroize::Zeroizing::new(reply.into_bytes()).as_slice() == SECRET);
            let accepted = authentication.complete() && policy.permits_acceptance();
            // A visible prompt is refused and latches failure whatever it says.
            let other = Conversation::default();
            let _authentication = other.begin_authentication().unwrap();
            let refused = self::handler(&other).prompt_echo_on(text);
            (hidden, accepted, refused, other.failed())
        })
        .collect();
    assert_eq!(
        outcomes[0],
        (Ok(true), true, Err(ErrorCode::CONV_ERR), true)
    );
    assert!(outcomes.iter().all(|outcome| *outcome == outcomes[0]));
}

const WALL_CLOCK: [&str; 8] = [
    "SystemTime",
    "UNIX_EPOCH",
    "chrono::",
    "OffsetDateTime",
    "ClockId::Realtime",
    "CLOCK_REALTIME",
    "gettimeofday",
    "Utc::now",
];

#[test]
fn req_auth_014_no_decision_code_reads_the_wall_clock() {
    let sources = [
        include_str!("native.rs"),
        include_str!("transaction.rs"),
        include_str!("worker.rs"),
        include_str!("conversation.rs"),
        include_str!("../authd.rs"),
        include_str!("../authd/challenge.rs"),
        // The kernel timer clock of credential reads, and the worker entry.
        include_str!("../password/deadline.rs"),
        // The credential read that arms that deadline.
        include_str!("../password.rs"),
        include_str!("../bin/skorupa-pwcheck.rs"),
    ];
    for source in sources {
        for forbidden in WALL_CLOCK {
            assert!(!source.contains(forbidden), "{forbidden}");
        }
    }
}

#[test]
fn req_auth_008_pam_conversation_types_print_no_content() {
    // The handler holds the password and the transaction holds the handler.
    assert!(!implements_debug!(Handler<'static>));
    assert!(!implements_debug!(super::Started<'static>));
    assert!(!implements_debug!(Conversation));
    let policy = Conversation::default();
    let mut handler = handler(&policy);
    let _authentication = policy.begin_authentication().unwrap();
    let reply = handler.prompt_echo_off(c"prompt").unwrap();
    assert!(reply.as_bytes() == SECRET, "reply differs");
    // The only secret-bearing field a caller can format is the password view.
    assert!(matches!(
        format!("{:?}", handler.password).as_str(),
        "Password([REDACTED])"
    ));
}

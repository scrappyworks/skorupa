use super::{Conversation, Message, Response};

#[test]
fn req_auth_014_only_the_message_type_matters() {
    let mut conversation = Conversation::default();
    assert!(!conversation.permits_acceptance());
    assert_eq!(conversation.respond(Message::Info), Response::Acknowledge);
    assert!(conversation.begin_authentication());
    assert_eq!(conversation.respond(Message::Error), Response::Acknowledge);
    assert_eq!(
        conversation.respond(Message::HiddenPrompt),
        Response::UsePassword
    );
    assert!(conversation.end_authentication());
    assert_eq!(conversation.respond(Message::Info), Response::Acknowledge);
    assert!(conversation.permits_acceptance());
}

#[test]
fn req_auth_005_missing_extra_and_unsupported_prompts_fail_closed() {
    let mut missing = Conversation::default();
    assert!(missing.begin_authentication());
    assert!(!missing.end_authentication());
    assert!(!missing.permits_acceptance());

    for prompt in [
        Message::HiddenPrompt,
        Message::VisiblePrompt,
        Message::Unsupported,
    ] {
        let mut conversation = Conversation::default();
        assert!(conversation.begin_authentication());
        assert_eq!(
            conversation.respond(Message::HiddenPrompt),
            Response::UsePassword
        );
        assert_eq!(conversation.respond(prompt), Response::Reject);
        assert!(!conversation.end_authentication());
        assert!(!conversation.permits_acceptance());
        assert!(!conversation.begin_authentication());
    }
}

#[test]
fn req_auth_003_ignored_callback_error_stays_fatal_through_end() {
    for fail_during_auth in [true, false] {
        let mut conversation = Conversation::default();
        assert!(conversation.begin_authentication());
        assert_eq!(
            conversation.respond(Message::HiddenPrompt),
            Response::UsePassword
        );
        if fail_during_auth {
            conversation.callback_failed();
        }
        assert_eq!(conversation.end_authentication(), !fail_during_auth);
        conversation.callback_failed();
        assert!(!conversation.permits_acceptance());
        assert_eq!(
            conversation.respond(Message::HiddenPrompt),
            Response::Reject
        );
    }
}

#[test]
fn req_auth_007_password_is_unavailable_outside_authentication() {
    for auth_ran in [true, false] {
        let mut conversation = Conversation::default();
        if auth_ran {
            assert!(conversation.begin_authentication());
            assert_eq!(
                conversation.respond(Message::HiddenPrompt),
                Response::UsePassword
            );
            assert!(conversation.end_authentication());
        }
        assert_eq!(
            conversation.respond(Message::HiddenPrompt),
            Response::Reject
        );
        assert!(!conversation.permits_acceptance());
        assert!(!conversation.begin_authentication());
    }
}

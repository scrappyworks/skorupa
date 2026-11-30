use super::{Conversation, Message, Response};

#[test]
fn req_auth_014_only_the_message_type_matters() {
    let conversation = Conversation::default();
    assert!(!conversation.permits_acceptance());
    assert_eq!(conversation.respond(Message::Info), Response::Acknowledge);
    let authentication = conversation.begin_authentication().unwrap();
    assert_eq!(conversation.respond(Message::Error), Response::Acknowledge);
    assert_eq!(
        conversation.respond(Message::HiddenPrompt),
        Response::UsePassword
    );
    assert!(conversation.password_delivered());
    assert!(authentication.complete());
    assert_eq!(conversation.respond(Message::Info), Response::Acknowledge);
    assert!(conversation.permits_acceptance());
}

#[test]
fn req_auth_005_missing_extra_and_unsupported_prompts_fail_closed() {
    let missing = Conversation::default();
    let authentication = missing.begin_authentication().unwrap();
    assert!(!authentication.complete());
    assert!(!missing.permits_acceptance());

    for prompt in [
        Message::HiddenPrompt,
        Message::VisiblePrompt,
        Message::Unsupported,
    ] {
        let conversation = Conversation::default();
        let authentication = conversation.begin_authentication().unwrap();
        assert_eq!(
            conversation.respond(Message::HiddenPrompt),
            Response::UsePassword
        );
        assert_eq!(conversation.respond(prompt), Response::Reject);
        assert!(!authentication.complete());
        assert!(!conversation.permits_acceptance());
        assert!(conversation.begin_authentication().is_none());
    }
}

#[test]
fn req_auth_005_prompt_without_delivery_is_not_authentication() {
    let conversation = Conversation::default();
    let authentication = conversation.begin_authentication().unwrap();
    assert_eq!(
        conversation.respond(Message::HiddenPrompt),
        Response::UsePassword
    );
    assert!(!authentication.complete());
    assert!(!conversation.permits_acceptance());
}

#[test]
fn req_auth_007_second_hidden_prompt_after_delivery_fails_closed() {
    let conversation = Conversation::default();
    let authentication = conversation.begin_authentication().unwrap();
    assert_eq!(
        conversation.respond(Message::HiddenPrompt),
        Response::UsePassword
    );
    assert!(conversation.password_delivered());
    assert_eq!(
        conversation.respond(Message::HiddenPrompt),
        Response::Reject
    );
    assert!(!authentication.complete());
    assert!(!conversation.permits_acceptance());
}

#[test]
fn req_auth_003_ignored_callback_error_stays_fatal_through_end() {
    for fail_during_auth in [true, false] {
        let conversation = Conversation::default();
        let authentication = conversation.begin_authentication().unwrap();
        assert_eq!(
            conversation.respond(Message::HiddenPrompt),
            Response::UsePassword
        );
        if fail_during_auth {
            conversation.callback_failed();
        } else {
            assert!(conversation.password_delivered());
        }
        assert_eq!(authentication.complete(), !fail_during_auth);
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
        let conversation = Conversation::default();
        if auth_ran {
            let authentication = conversation.begin_authentication().unwrap();
            assert_eq!(
                conversation.respond(Message::HiddenPrompt),
                Response::UsePassword
            );
            assert!(conversation.password_delivered());
            assert!(authentication.complete());
        }
        assert_eq!(
            conversation.respond(Message::HiddenPrompt),
            Response::Reject
        );
        assert!(!conversation.permits_acceptance());
        assert!(conversation.begin_authentication().is_none());
    }
}

#[test]
fn req_auth_007_duplicate_delivery_confirmation_fails_closed() {
    let conversation = Conversation::default();
    let authentication = conversation.begin_authentication().unwrap();
    assert_eq!(
        conversation.respond(Message::HiddenPrompt),
        Response::UsePassword
    );
    assert!(conversation.password_delivered());
    assert!(!conversation.password_delivered());
    assert!(!authentication.complete());
    assert!(!conversation.permits_acceptance());
}

#[test]
fn req_auth_007_dropping_the_authentication_scope_disables_password_replies() {
    for phase in 0..3 {
        let conversation = Conversation::default();
        {
            let _authentication = conversation.begin_authentication().unwrap();
            if phase > 0 {
                assert_eq!(
                    conversation.respond(Message::HiddenPrompt),
                    Response::UsePassword
                );
            }
            if phase > 1 {
                assert!(conversation.password_delivered());
            }
        }
        // Exiting with a requested but undelivered reply is a callback
        // failure. Exiting before a prompt or after delivery is not.
        let info = if phase == 1 {
            Response::Reject
        } else {
            Response::Acknowledge
        };
        assert_eq!(conversation.respond(Message::Info), info);
        assert_eq!(
            conversation.respond(Message::HiddenPrompt),
            Response::Reject
        );
        assert!(!conversation.permits_acceptance());
        assert!(conversation.begin_authentication().is_none());
    }
}

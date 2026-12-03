use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed};
use skorupa_protocol::password::MAX_PASSWORD_LEN;

use super::{Effect, Event, Key, Prompt};

fn type_str(prompt: &mut Prompt, text: &str) {
    for c in text.chars() {
        prompt.step(Event::Key(Key::Char(c)));
    }
}

fn submitted(prompt: &mut Prompt) -> Option<Vec<u8>> {
    prompt.take_password(|p| p.as_bytes().to_vec())
}

fn all_zero(prompt: &Prompt) -> bool {
    prompt.bytes.iter().all(|b| *b == 0)
}

#[test]
fn req_trust_015_typing_submits_exactly_once() {
    let mut prompt = Prompt::default();
    assert_eq!(prompt.step(Event::Key(Key::Enter)), Effect::None);
    type_str(&mut prompt, "pä");
    assert_eq!(submitted(&mut prompt), None);
    assert_eq!(prompt.step(Event::Key(Key::Enter)), Effect::Submit);
    for e in [
        Event::Key(Key::Enter),
        Event::Key(Key::Char('x')),
        Event::Key(Key::Escape),
    ] {
        assert_eq!(prompt.step(e), Effect::None);
    }
    assert_eq!(submitted(&mut prompt).as_deref(), Some("pä".as_bytes()));
    // The handoff consumes the password and wipes the buffer.
    assert_eq!(submitted(&mut prompt), None);
    assert!(all_zero(&prompt));
    // Typing after the handoff cannot open a second submission.
    assert_eq!(prompt.step(Event::Key(Key::Char('x'))), Effect::None);
    assert_eq!(prompt.step(Event::Key(Key::Enter)), Effect::None);
    assert_eq!(prompt.take_password(|_| panic!("second handoff")), None);
}

#[test]
fn req_trust_015_focus_loss_wipes_a_password_awaiting_handoff() {
    let mut prompt = Prompt::default();
    type_str(&mut prompt, "secret");
    prompt.step(Event::Key(Key::Enter));
    assert_eq!(prompt.step(Event::FocusLost), Effect::None);
    assert!(all_zero(&prompt));
    assert_eq!(submitted(&mut prompt), None);
    // A canceled submission stays terminal.
    assert_eq!(prompt.step(Event::Key(Key::Char('x'))), Effect::None);
    assert_eq!(prompt.step(Event::Key(Key::Enter)), Effect::None);
    assert_eq!(submitted(&mut prompt), None);
}

#[test]
fn req_trust_015_a_panicking_consumer_still_wipes_the_password() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let mut prompt = Prompt::default();
    type_str(&mut prompt, "secret");
    prompt.step(Event::Key(Key::Enter));
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        prompt.take_password(|_| panic!("consumer failed"))
    }));
    assert!(outcome.is_err());
    assert!(all_zero(&prompt));
}

#[test]
fn req_trust_015_escape_and_focus_loss_wipe() {
    for event in [Event::Key(Key::Escape), Event::FocusLost] {
        let mut prompt = Prompt::default();
        type_str(&mut prompt, "secret");
        assert_eq!(prompt.step(event), Effect::Redraw);
        assert!(all_zero(&prompt));
        assert_eq!(prompt.step(event), Effect::None);
    }
}

#[test]
fn req_trust_015_backspace_removes_whole_character_and_wipes() {
    let mut prompt = Prompt::default();
    type_str(&mut prompt, "a€");
    assert_eq!(prompt.step(Event::Key(Key::Backspace)), Effect::Redraw);
    assert_eq!(prompt.dots(), 1);
    assert!(prompt.bytes.iter().skip(1).all(|b| *b == 0));
    assert!(!format!("{:?}", Key::Char('q')).contains('q'));
    assert_eq!(prompt.step(Event::Key(Key::Backspace)), Effect::Redraw);
    assert!(all_zero(&prompt));
}

#[test]
fn req_trust_015_rejects_nul_control_and_overflow() {
    let mut prompt = Prompt::default();
    for c in ['\0', '\n', '\u{7f}'] {
        assert_eq!(prompt.step(Event::Key(Key::Char(c))), Effect::None);
    }
    for _ in 0..MAX_PASSWORD_LEN {
        prompt.step(Event::Key(Key::Char('a')));
    }
    assert_eq!(prompt.step(Event::Key(Key::Char('b'))), Effect::None);
    assert_eq!(prompt.step(Event::Key(Key::Char('é'))), Effect::None);
    assert_eq!(prompt.dots(), MAX_PASSWORD_LEN);
    // The rejected keys left the stored password intact.
    prompt.step(Event::Key(Key::Enter));
    assert_eq!(submitted(&mut prompt), Some(vec![b'a'; MAX_PASSWORD_LEN]));
}

#[test]
fn req_trust_015_a_multibyte_key_that_does_not_fit_leaves_the_password() {
    let mut prompt = Prompt::default();
    type_str(&mut prompt, &"a".repeat(MAX_PASSWORD_LEN - 1));
    assert_eq!(prompt.step(Event::Key(Key::Char('€'))), Effect::None);
    assert_eq!(prompt.dots(), MAX_PASSWORD_LEN - 1);
    prompt.step(Event::Key(Key::Enter));
    assert_eq!(
        submitted(&mut prompt),
        Some(vec![b'a'; MAX_PASSWORD_LEN - 1])
    );
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        any::<char>().prop_map(|c| Event::Key(Key::Char(c))),
        Just(Event::Key(Key::Backspace)),
        Just(Event::Key(Key::Enter)),
        Just(Event::Key(Key::Escape)),
        Just(Event::FocusLost),
    ]
}

proptest! {
    #![proptest_config(Config {
        rng_seed: RngSeed::Fixed(0x534b_4f52_5549_0001),
        ..Config::default()
    })]

    // Agrees with a character model and leaves no bytes past the live length.
    #[test]
    fn req_trust_015_matches_model(events in proptest::collection::vec(event(), 0..700)) {
        let mut prompt = Prompt::default();
        let mut model: Vec<char> = Vec::new();
        let mut done: Option<String> = None;
        let mut prompt_spent = false;
        for e in events {
            let effect = prompt.step(e);
            if done.is_some() {
                prop_assert_eq!(effect, Effect::None);
                if e == Event::FocusLost {
                    done = None;
                    model.clear();
                    prompt_spent = true;
                }
                continue;
            }
            if prompt_spent {
                continue;
            }
            match e {
                Event::Key(Key::Char(c)) => {
                    let used: usize = model.iter().map(|m| m.len_utf8()).sum();
                    if !c.is_control() && used + c.len_utf8() <= MAX_PASSWORD_LEN {
                        model.push(c);
                    }
                }
                Event::Key(Key::Backspace) => { model.pop(); }
                Event::Key(Key::Enter) if !model.is_empty() => {
                    done = Some(model.iter().collect());
                    prop_assert_eq!(effect, Effect::Submit);
                }
                Event::Key(Key::Enter) => {}
                Event::Key(Key::Escape) | Event::FocusLost => model.clear(),
            }
            prop_assert_eq!(prompt.dots(), model.len());
            // Compare live bytes without printing them on failure.
            let text: String = model.iter().collect();
            prop_assert!(prompt.filled() == text.as_bytes());
            prop_assert!(prompt.bytes.iter().skip(prompt.len).all(|b| *b == 0));
        }
        prop_assert_eq!(submitted(&mut prompt), done.map(String::into_bytes));
    }
}

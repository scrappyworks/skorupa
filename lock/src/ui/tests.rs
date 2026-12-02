use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed};
use skorupa_protocol::password::MAX_PASSWORD_LEN;

use super::{Effect, Event, Key, Prompt};

fn type_str(prompt: &mut Prompt, text: &str) {
    for c in text.chars() {
        prompt.step(Event::Key(Key::Char(c)));
    }
}

fn all_zero(prompt: &Prompt) -> bool {
    prompt.bytes.iter().all(|b| *b == 0)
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

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        any::<char>().prop_map(|c| Event::Key(Key::Char(c))),
        Just(Event::Key(Key::Backspace)),
        Just(Event::Key(Key::Escape)),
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
        for e in events {
            prompt.step(e);
            match e {
                Event::Key(Key::Char(c)) => {
                    let used: usize = model.iter().map(|m| m.len_utf8()).sum();
                    if !c.is_control() && used + c.len_utf8() <= MAX_PASSWORD_LEN {
                        model.push(c);
                    }
                }
                Event::Key(Key::Backspace) => { model.pop(); }
                Event::Key(Key::Escape) => model.clear(),
            }
            prop_assert_eq!(prompt.dots(), model.len());
            // Compare live bytes without printing them on failure.
            let text: String = model.iter().collect();
            prop_assert!(prompt.filled() == text.as_bytes());
            prop_assert!(prompt.bytes.iter().skip(prompt.len).all(|b| *b == 0));
        }
    }
}

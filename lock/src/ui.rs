//! Pure editing reducer for the credential prompt of `lock/ui`: key events edit
//! a bounded password buffer. No I/O. Discarded bytes are wiped (REQ-TRUST-015).

use std::fmt;

use skorupa_protocol::password::MAX_PASSWORD_LEN;
use zeroize::Zeroize;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Backspace,
    Escape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Key(Key),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    Redraw,
}

// A typed character is a password byte: never print it.
impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Char(_) => "Char(..)",
            Self::Backspace => "Backspace",
            Self::Escape => "Escape",
        })
    }
}

/// The prompt state. It has no `Debug`, so the content cannot be printed.
pub struct Prompt {
    // Boxed so that moving the prompt never copies the secret.
    bytes: Box<[u8; MAX_PASSWORD_LEN]>,
    len: usize,
}

impl Default for Prompt {
    fn default() -> Self {
        Self {
            bytes: Box::new([0; MAX_PASSWORD_LEN]),
            len: 0,
        }
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

impl Prompt {
    /// Characters entered; one dot each.
    #[must_use]
    pub fn dots(&self) -> usize {
        self.filled()
            .iter()
            .filter(|b| !is_continuation(**b))
            .count()
    }

    pub fn step(&mut self, event: Event) -> Effect {
        match event {
            Event::Key(Key::Char(c)) => self.push(c),
            Event::Key(Key::Backspace) => self.pop(),
            Event::Key(Key::Escape) => self.wipe_from(0),
        }
    }

    fn filled(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or_default()
    }

    fn push(&mut self, c: char) -> Effect {
        // Encode straight into the buffer: no unwiped copy of the character.
        let end = self.len.saturating_add(c.len_utf8());
        match self.bytes.get_mut(self.len..end) {
            Some(room) if !c.is_control() => {
                c.encode_utf8(room);
                self.len = end;
                Effect::Redraw
            }
            _ => Effect::None,
        }
    }

    fn pop(&mut self) -> Effect {
        let mut start = self.len;
        while start > 0 {
            start -= 1;
            if self.bytes.get(start).is_none_or(|b| !is_continuation(*b)) {
                break;
            }
        }
        self.wipe_from(start)
    }

    fn wipe_from(&mut self, start: usize) -> Effect {
        let Some(tail) = self
            .bytes
            .get_mut(start..self.len)
            .filter(|t| !t.is_empty())
        else {
            return Effect::None;
        };
        tail.zeroize();
        self.len = start;
        Effect::Redraw
    }
}

const fn is_continuation(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

#[cfg(test)]
mod tests;

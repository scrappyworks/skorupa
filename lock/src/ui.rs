//! Pure editing reducer for the credential prompt of `lock/ui`: key events edit
//! a bounded password buffer. No I/O. Discarded bytes are wiped (REQ-TRUST-015).

use std::fmt;

pub mod raster;

use skorupa_protocol::password::{MAX_PASSWORD_LEN, Password};
use zeroize::Zeroize;

use crate::password::Wipe;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Backspace,
    Enter,
    Escape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Key(Key),
    /// Keyboard focus left the prompt; a half-typed secret must not linger.
    FocusLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    Redraw,
    /// Send [`Prompt::take_password`] to `authd` as one frame. Leave the exit
    /// to the compositor: it ends the UI after the verdict or the timeout, and
    /// an exit reported first would discard the verdict.
    Submit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Editing,
    Submitted,
    /// The password was handed over and wiped.
    Spent,
}

// A typed character is a password byte: never print it.
impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Char(_) => "Char(..)",
            Self::Backspace => "Backspace",
            Self::Enter => "Enter",
            Self::Escape => "Escape",
        })
    }
}

/// The prompt state. It has no `Debug`, so the content cannot be printed.
pub struct Prompt {
    // Boxed so that moving the prompt never copies the secret.
    bytes: Box<[u8; MAX_PASSWORD_LEN]>,
    len: usize,
    phase: Phase,
}

impl Default for Prompt {
    fn default() -> Self {
        Self {
            bytes: Box::new([0; MAX_PASSWORD_LEN]),
            len: 0,
            phase: Phase::Editing,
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

    /// Whether a submit has been issued. No later event has an effect.
    #[must_use]
    pub fn is_submitted(&self) -> bool {
        self.phase != Phase::Editing
    }

    /// Lends the password once after a submit, then wipes it, also when
    /// `consume` panics. `None` before a submit and after the handoff.
    pub fn take_password<T>(&mut self, consume: impl FnOnce(Password<'_>) -> T) -> Option<T> {
        if self.phase != Phase::Submitted {
            return None;
        }
        self.phase = Phase::Spent;
        let len = std::mem::take(&mut self.len);
        let wipe = Wipe(&mut self.bytes);
        let password = Password::new(wipe.0.get(..len)?).ok()?;
        Some(consume(password))
    }

    pub fn step(&mut self, event: Event) -> Effect {
        if self.phase == Phase::Submitted && event == Event::FocusLost {
            // A password still waiting for its handoff must not outlive the focus.
            self.phase = Phase::Spent;
            self.wipe_from(0);
            return Effect::None;
        }
        if self.is_submitted() {
            return Effect::None;
        }
        match event {
            Event::Key(Key::Enter) if self.len > 0 => {
                self.phase = Phase::Submitted;
                Effect::Submit
            }
            Event::Key(Key::Enter) => Effect::None,
            Event::Key(Key::Char(c)) => self.push(c),
            Event::Key(Key::Backspace) => self.pop(),
            Event::Key(Key::Escape) | Event::FocusLost => self.wipe_from(0),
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

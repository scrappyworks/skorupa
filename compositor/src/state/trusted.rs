//! The trusted-renderer role of `lock/ui` (REQ-LOCK-008, REQ-TRUST-001).
//!
//! Only a connection the compositor itself created and handed out by
//! descriptor holds the role (`Compositor::add_trusted_renderer`). Its one
//! toplevel never enters the layout, so no client request moves or hides it.

use smithay::backend::input::{InputTime, KeyState};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::input::keyboard::{FilterResult, KeyboardSource};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::compositor::get_parent;
use smithay::wayland::shell::xdg::ToplevelSurface;

use std::ffi::OsStr;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::session_lock::SessionLock;

use super::{ClientState, State, admission, geometry};

/// Names the prompt a frame was drawn from: the renderer connection that held
/// the role, the lock epoch and the surface. A frame prepared for one prompt
/// must never stand for another, nor for a fresh lock (REQ-TRUST-017).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PromptId {
    generation: u64,
    epoch: u64,
    surface: u32,
}

impl PromptId {
    pub(crate) const fn new(generation: u64, epoch: u64, surface: u32) -> Self {
        Self {
            generation,
            epoch,
            surface,
        }
    }
}

pub(super) struct TrustedUi {
    pub(super) toplevel: ToplevelSurface,
    pub(super) mapped: bool,
    focused: bool,
}

/// Whether the Wayland backend traces server protocol traffic for this
/// `WAYLAND_DEBUG` value. It does so when the display is made, and its trace
/// prints the arguments of every key event (REQ-AUTH-009).
pub(crate) fn tracing_requested(wayland_debug: Option<&OsStr>) -> bool {
    wayland_debug.is_some_and(|value| value == "1" || value == "server")
}

/// The role generation of the connection that owns `surface`; 0 if none.
fn generation(surface: &WlSurface) -> u64 {
    surface
        .client()
        .and_then(|client| {
            client
                .get_data::<ClientState>()
                .map(|data| data.trusted.load(Ordering::Relaxed))
        })
        .unwrap_or(0)
}

impl State {
    /// Whether the connection that owns `surface` is the renderer connection
    /// the compositor made last and no attempt has ended since (REQ-TRUST-002).
    pub(super) fn holds_role(&self, surface: &WlSurface) -> bool {
        generation(surface) == self.trusted_generation
    }

    /// REQ-TRUST-002: ends the attempt that just lost the input. No existing
    /// connection keeps the role, mapped or not, so a retry never reaches an
    /// old process.
    pub(crate) fn retire_trusted(&mut self) {
        self.trusted_generation = self.trusted_generation.wrapping_add(1).max(1);
        self.drop_trusted_ui();
    }

    /// Releases the focus, held keys and slot of the renderer's toplevel.
    fn drop_trusted_ui(&mut self) {
        let Some(ui) = self.trusted_ui.take() else {
            return;
        };
        if ui.focused
            && let Some(keyboard) = self.seat.get_keyboard()
        {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            keyboard.release_source(self, KeyboardSource::MAIN);
        }
        self.queue_redraw();
    }

    /// Whether `new` would be a second toplevel of the holder's connection.
    pub(super) fn trusted_slot_taken(&self, new: &ToplevelSurface) -> bool {
        // Each renderer connection is made by the compositor for a launcher
        // that retired the previous one, and the destroy callback of a dead
        // connection can run after the next renderer's request. So only a
        // second toplevel of the holder's own connection is refused.
        self.trusted_ui.as_ref().is_some_and(|ui| {
            ui.toplevel.alive()
                && ui.toplevel.wl_surface().client().map(|c| c.id())
                    == new.wl_surface().client().map(|c| c.id())
        })
    }

    /// Takes the role's single toplevel. The caller checks the slot first.
    pub(super) fn admit_trusted(&mut self, toplevel: ToplevelSurface) {
        // A replacement ends the old renderer first: focus and held keys. Its
        // role is already gone, as this connection was made after it.
        self.drop_trusted_ui();
        geometry::reset(toplevel.wl_surface());
        self.trusted_ui = Some(TrustedUi {
            toplevel,
            mapped: false,
            focused: false,
        });
    }

    /// Handles a commit of the role's toplevel. Returns false for other surfaces.
    pub(super) fn commit_trusted(&mut self, surface: &WlSurface) -> bool {
        let size = self.output_size();
        let was_visible = self.trusted_toplevel().is_some();
        let Some(ui) = self
            .trusted_ui
            .as_mut()
            .filter(|ui| ui.toplevel.wl_surface() == surface)
        else {
            return false;
        };
        let mapped =
            with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or(false);
        geometry::apply(&ui.toplevel, ui.mapped, mapped);
        let changed = mapped != std::mem::replace(&mut ui.mapped, mapped);
        // As for ordinary toplevels, an unmap answers with no configure; the
        // bufferless commit that maps it again gets one.
        if !changed && !ui.toplevel.is_initial_configure_sent() {
            ui.toplevel
                .with_pending_state(|state| state.size = Some(size));
            admission::send_configure(&ui.toplevel);
        }
        // An unmapped prompt must give way to the cover as well.
        if was_visible || self.trusted_toplevel().is_some() {
            self.queue_redraw();
        }
        self.sync_trusted_focus();
        true
    }

    /// REQ-TRUST-017: the surface to draw above the cover, only while it holds
    /// the input of an acknowledged lock and its connection still holds the
    /// role (REQ-TRUST-002). The acknowledged frame stays bare.
    pub(crate) fn trusted_toplevel(&self) -> Option<ToplevelSurface> {
        let locked = self
            .session_lock
            .as_ref()
            .is_some_and(SessionLock::lock_ui_has_input);
        self.trusted_ui
            .as_ref()
            .filter(|ui| {
                ui.mapped
                    && locked
                    && !self.session_visible
                    && self.holds_role(ui.toplevel.wl_surface())
            })
            .map(|ui| ui.toplevel.clone())
    }

    /// The identity of the prompt drawn above the cover now, if any.
    pub(crate) fn trusted_prompt_id(&self) -> Option<PromptId> {
        let top = self.trusted_toplevel()?;
        let epoch = self.session_lock.as_ref()?.epoch();
        Some(PromptId::new(
            generation(top.wl_surface()),
            epoch,
            top.wl_surface().id().protocol_id(),
        ))
    }

    /// The renderer's root surface, drawn or not.
    pub(crate) fn trusted_surface(&self) -> Option<WlSurface> {
        self.trusted_ui
            .as_ref()
            .map(|ui| ui.toplevel.wl_surface().clone())
    }

    /// Whether `surface` belongs to the tree that is drawn above the cover now.
    pub(super) fn in_visible_trusted_tree(&self, surface: &WlSurface) -> bool {
        const MAX_DEPTH: usize = 64;
        let Some(top) = self.trusted_toplevel() else {
            return false;
        };
        let mut root = surface.clone();
        for _ in 0..MAX_DEPTH {
            match get_parent(&root) {
                Some(parent) => root = parent,
                None => break,
            }
        }
        &root == top.wl_surface()
    }

    /// REQ-TRUST-018: the keyboard focus follows the trusted surface's visibility.
    /// Only the trusted surface can hold it while the session is not visible.
    pub(crate) fn sync_trusted_focus(&mut self) {
        let want = self.trusted_toplevel().map(|top| top.wl_surface().clone());
        let Some(focused) = self.trusted_ui.as_ref().map(|ui| ui.focused) else {
            return;
        };
        if want.is_some() == focused {
            return;
        }
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, want.clone(), SERIAL_COUNTER.next_serial());
            if want.is_none() {
                // Keys held at the prompt must not reach the next focus.
                keyboard.release_source(self, KeyboardSource::MAIN);
            }
        }
        if let Some(ui) = self.trusted_ui.as_mut() {
            ui.focused = want.is_some();
        }
    }

    /// Records the prompt in a frame that was just submitted.
    pub(crate) fn note_submitted(&mut self, prompt: Option<PromptId>) {
        self.submitted_prompt = prompt;
    }

    /// Records that the submitted frame is on screen.
    pub(crate) fn note_presented(&mut self) {
        self.presented_prompt = self.submitted_prompt;
    }

    /// Forwards a key to the focused trusted surface, with no compositor shortcut.
    /// A key before the current prompt has been presented is dropped: it would
    /// go to a surface nobody sees (REQ-TRUST-018).
    pub(super) fn key_trusted(&mut self, keycode: u32, pressed: bool, time: Duration) {
        if !self.trusted_ui.as_ref().is_some_and(|ui| ui.focused) {
            return;
        }
        let current = self.trusted_prompt_id();
        if current.is_none() || self.presented_prompt != current {
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let time = InputTime::from_micros(u64::try_from(time.as_micros()).unwrap_or(u64::MAX));
        keyboard.input::<(), _>(
            self,
            keycode.into(),
            state,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }

    /// Frees the slot when the role's toplevel is destroyed.
    pub(super) fn destroy_trusted(&mut self, toplevel: &ToplevelSurface) -> bool {
        let held = self
            .trusted_ui
            .as_ref()
            .is_some_and(|ui| &ui.toplevel == toplevel);
        if held {
            // REQ-LOCK-014: without its surface only the cover remains, and
            // the connection loses its role (REQ-TRUST-002), unless a newer
            // connection already holds it.
            if self.holds_role(toplevel.wl_surface()) {
                self.retire_trusted();
            } else {
                self.drop_trusted_ui();
            }
        }
        held
    }
}

#[cfg(test)]
mod tests;

//! The trusted-renderer role of `lock/ui` (REQ-LOCK-008, REQ-TRUST-001).
//!
//! Only a connection the compositor itself created and handed out by
//! descriptor holds the role (`Compositor::add_trusted_renderer`). Its one
//! toplevel never enters the layout, so no client request moves or hides it.

use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::get_parent;
use smithay::wayland::shell::xdg::ToplevelSurface;

use crate::session_lock::SessionLock;

use super::{ClientState, State, admission, geometry};

pub(super) struct TrustedUi {
    pub(super) toplevel: ToplevelSurface,
    pub(super) mapped: bool,
}

/// Whether the connection that owns `surface` was created with the role.
pub(super) fn holds_role(surface: &WlSurface) -> bool {
    surface
        .client()
        .and_then(|client| client.get_data::<ClientState>().map(|data| data.trusted))
        .unwrap_or(false)
}

impl State {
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
        self.trusted_ui = None;
        geometry::reset(toplevel.wl_surface());
        self.trusted_ui = Some(TrustedUi {
            toplevel,
            mapped: false,
        });
    }

    /// Handles a commit of the role's toplevel. Returns false for other surfaces.
    pub(super) fn commit_trusted(&mut self, surface: &WlSurface) -> bool {
        let size = self.output_size();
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
        if self.trusted_toplevel().is_some() {
            self.queue_redraw();
        }
        true
    }

    /// REQ-TRUST-017: the surface to draw above the cover, only while it holds
    /// the input of an acknowledged lock. The acknowledged frame stays bare.
    pub(crate) fn trusted_toplevel(&self) -> Option<ToplevelSurface> {
        let locked = self
            .session_lock
            .as_ref()
            .is_some_and(SessionLock::lock_ui_has_input);
        self.trusted_ui
            .as_ref()
            .filter(|ui| ui.mapped && locked && !self.session_visible)
            .map(|ui| ui.toplevel.clone())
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

    /// Frees the slot when the role's toplevel is destroyed.
    pub(super) fn destroy_trusted(&mut self, toplevel: &ToplevelSurface) -> bool {
        let held = self
            .trusted_ui
            .as_ref()
            .is_some_and(|ui| &ui.toplevel == toplevel);
        if held {
            // REQ-LOCK-014: without its surface only the cover remains.
            self.trusted_ui = None;
            self.queue_redraw();
        }
        held
    }
}

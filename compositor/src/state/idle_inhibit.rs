//! REQ-LOCK-006: `zwp_idle_inhibit_manager_v1`. An inhibitor holds the idle
//! timer only while the window that owns its surface is shown. The global is
//! offered to every client like the other toolkit protocols; a hidden or dead
//! inhibitor, and any beyond the bound, holds nothing, so the lock still comes.
//! A surface counts when the applied scene of a placed toplevel draws it inside
//! the output, at the place the renderer gives it, with the output lit.
//! Occlusion by a dialog or by the surface's own parent is not judged. The bound limits what is tracked, not the objects a client may
//! create, and a destroyed inhibitor beyond it may release a tracked one of
//! the same surface: both end sooner toward the lock.

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::Rectangle;
use smithay::wayland::idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState};

use super::{Backend, State, subsurface_tree};

/// Most inhibitors that are tracked at once. An inhibitor beyond it is ignored.
const MAX_INHIBITORS: usize = 64;

pub(super) struct IdleInhibit {
    _manager: IdleInhibitManagerState,
    surfaces: Vec<WlSurface>,
}

impl IdleInhibit {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _manager: IdleInhibitManagerState::new::<State>(display),
            surfaces: Vec::new(),
        }
    }
}

impl IdleInhibitHandler for State {
    fn inhibit(&mut self, surface: WlSurface) {
        if self.idle_inhibit.surfaces.len() < MAX_INHIBITORS {
            self.idle_inhibit.surfaces.push(surface);
        }
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        let surfaces = &mut self.idle_inhibit.surfaces;
        if let Some(index) = surfaces.iter().position(|held| *held == surface) {
            surfaces.swap_remove(index);
        }
    }
}

impl State {
    /// Whether a shown window holds an inhibitor. Forgets dead surfaces.
    pub(crate) fn idle_inhibited(&mut self) -> bool {
        self.idle_inhibit.surfaces.retain(Resource::is_alive);
        self.session_visible
            && self.output_shown()
            && self
                .idle_inhibit
                .surfaces
                .iter()
                .any(|surface| self.shown(surface))
    }

    /// Whether the output is lit: a paused seat shows nothing.
    fn output_shown(&self) -> bool {
        match &self.backend {
            Backend::Headless(_) => true,
            Backend::Drm(backend) => backend.output_on(),
        }
    }

    /// Whether `surface` is in the applied scene of a mapped, placed toplevel
    /// and inside the output. Unknown is no.
    fn shown(&self, surface: &WlSurface) -> bool {
        let output = Rectangle::from_size(self.output_size());
        let mut seen = false;
        for (id, rect) in &self.placements {
            if let Some(window) = self.windows.iter().find(|w| w.id == *id && w.mapped) {
                let origin = crate::frame::window_origin(window, *rect).to_f64();
                subsurface_tree::visit(
                    window.toplevel.wl_surface(),
                    origin,
                    &mut |s, _, bounds| {
                        seen |= s == surface && bounds.to_i32_round().overlaps(output);
                    },
                );
            }
        }
        seen
    }
}

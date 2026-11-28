//! Keep presentation feedback with the client commit that requested it.

use std::cell::RefCell;

use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{Cacheable, with_states};
use smithay::wayland::presentation::PresentationFeedbackCachedState;

/// None is an internal transaction merge without a new client commit. A
/// client commit can carry an empty list and still supersede earlier feedback.
#[derive(Default)]
struct CommitFeedback(Option<PresentationFeedbackCachedState>);

impl Cacheable for CommitFeedback {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, current: &mut Self, _: &DisplayHandle) {
        if self.0.is_some() {
            *current = self;
        }
    }
}

/// Smithay registers feedback in its pending cache. Keep that same list
/// outside the cache between requests until the client commits the surface.
#[derive(Default)]
struct RequestedFeedback(RefCell<PresentationFeedbackCachedState>);

pub(super) fn swap_requests(surface: &WlSurface) {
    with_states(surface, |states| {
        let requested = states.data_map.get_or_insert(RequestedFeedback::default);
        std::mem::swap(
            states
                .cached_state
                .get::<PresentationFeedbackCachedState>()
                .pending(),
            &mut *requested.0.borrow_mut(),
        );
    });
}

pub(super) fn capture(surface: &WlSurface) {
    with_states(surface, |states| {
        if let Some(requested) = states.data_map.get::<RequestedFeedback>() {
            states.cached_state.get::<CommitFeedback>().pending().0 = Some(requested.0.take());
        }
    });
}

pub(super) fn apply(surface: &WlSurface) {
    with_states(surface, |states| {
        if states.cached_state.has::<CommitFeedback>()
            && let Some(next) = states
                .cached_state
                .get::<CommitFeedback>()
                .current()
                .0
                .take()
        {
            // Smithay discards the unpresented callbacks when their state is dropped.
            *states
                .cached_state
                .get::<PresentationFeedbackCachedState>()
                .current() = next;
        }
    });
}

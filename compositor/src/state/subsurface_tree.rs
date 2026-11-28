//! View of direct children applied by an explicit parent surface transaction.

use std::cell::{Cell, RefCell};
use std::sync::{Arc, Weak};

use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource, Weak as WeakResource};
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::{
    Cacheable, SurfaceData, TraversalAction, get_parent, with_states, with_surface_tree_downward,
};

// Dropping the role immediately unmaps its subtree, even if the wl_surface is
// kept alive and becomes a subsurface again before a pending transaction applies.
#[derive(Default)]
struct Role(RefCell<Option<Arc<WeakResource<WlSurface>>>>);

#[derive(Default)]
struct Dirty(Cell<bool>);

enum Layer {
    Parent,
    Child(Weak<WeakResource<WlSurface>>),
}

#[derive(Default)]
struct Stack(Option<Vec<Layer>>);

impl Cacheable for Stack {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, current: &mut Self, _: &DisplayHandle) {
        if self.0.is_some() {
            *current = self;
        }
    }
}

pub(super) fn created(surface: &WlSurface, parent: &WlSurface) {
    with_states(surface, |states| {
        states
            .data_map
            .get_or_insert(Role::default)
            .0
            .replace(Some(Arc::new(surface.downgrade())));
    });
    changed(parent);
}

pub(super) fn destroyed(surface: &WlSurface) {
    with_states(surface, |states| {
        if let Some(role) = states.data_map.get::<Role>() {
            role.0.take();
        }
    });
    if let Some(parent) = get_parent(surface) {
        changed(&parent);
    }
}

pub(super) fn changed(parent: &WlSurface) {
    with_states(parent, |states| {
        states.data_map.get_or_insert(Dirty::default).0.set(true);
    });
}

pub(super) fn capture(parent: &WlSurface) {
    if !with_states(parent, |states| {
        states
            .data_map
            .get::<Dirty>()
            .is_some_and(|dirty| dirty.0.replace(false))
    }) {
        return;
    }
    // Smithay validates requests and maintains the requested order. Snapshot
    // only this parent's direct children, including its own place in the stack.
    let mut layers = Vec::new();
    with_surface_tree_downward(
        parent,
        (),
        |surface, _, &()| {
            if surface == parent {
                TraversalAction::DoChildren(())
            } else {
                TraversalAction::SkipChildren
            }
        },
        |surface, states, &()| {
            if surface == parent {
                layers.push(Layer::Parent);
            } else if let Some(role) = states.data_map.get::<Role>()
                && let Some(surface) = role.0.borrow().as_ref()
            {
                layers.push(Layer::Child(Arc::downgrade(surface)));
            }
        },
        |_, _, &()| true,
    );
    with_states(parent, |states| {
        states.cached_state.get::<Stack>().pending().0 = Some(layers);
    });
}

/// Visit the mapped, applied scene front to back. The client subsurface limit
/// bounds nesting. A plain toplevel needs no stack allocation.
pub(crate) fn visit(
    surface: &WlSurface,
    origin: Point<f64, Logical>,
    f: &mut impl FnMut(&WlSurface, &SurfaceData, Rectangle<f64, Logical>),
) {
    with_states(surface, |states| {
        let Some(view) = states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .and_then(|state| state.lock().ok()?.view())
        else {
            return;
        };
        // Nested offsets may leave the i32 range and return to the viewport.
        let bounds = Rectangle::new(origin + view.offset.to_f64(), view.dst.to_f64());
        let mut stack = states
            .cached_state
            .has::<Stack>()
            .then(|| states.cached_state.get::<Stack>());
        let layers = stack
            .as_mut()
            .and_then(|stack| stack.current().0.as_deref())
            .unwrap_or(&[Layer::Parent]);
        for layer in layers {
            match layer {
                Layer::Parent => f(surface, states, bounds),
                Layer::Child(role) => {
                    if let Some(surface) = role.upgrade().and_then(|surface| surface.upgrade().ok())
                    {
                        visit(&surface, bounds.loc, f);
                    }
                }
            }
        }
    });
}

pub(super) fn bounds(surface: &WlSurface) -> Rectangle<i32, Logical> {
    let mut result = Rectangle::default();
    visit(surface, (0.0, 0.0).into(), &mut |_, _, bounds| {
        result = result.merge(bounds.to_i32_round());
    });
    result
}

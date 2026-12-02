//! Compositor state and the Wayland protocol handlers.
//!
//! Stage 1 offers `wl_compositor`, `wl_shm`, `xdg_wm_base`, `wl_seat` with a
//! keyboard, `wl_output` and `wp_presentation`, each for every client.

mod admission;
mod dispatch;
mod feedback;
pub(crate) mod geometry;
mod idle_inhibit;
mod subsurface_position;
pub(crate) mod subsurface_tree;
mod trusted;
pub(crate) use trusted::{PromptId, tracing_requested};

use std::cell::Cell;
use std::error::Error;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use skorupa_compositor_core::frame_clock::FramePacer;
use skorupa_compositor_core::layout::{Configure, Effect, Event, MAX_APP_ID_LEN};
use skorupa_compositor_core::lock::Event as LockEvent;
use smithay::backend::input::{InputTime, KeyState};
use smithay::backend::renderer::utils::{
    RendererSurfaceStateUserData, on_commit_buffer_handler, with_renderer_surface_state,
};
use smithay::backend::renderer::{ImportMemWl, buffer_dimensions};
use smithay::desktop::utils::{OutputPresentationFeedback, output_update};
use smithay::input::keyboard::{
    FilterResult, KeyboardSource, ModifiersState, XkbConfig, keysyms, xkb,
};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::{self, WlSurface};
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{Buffer, Logical, SERIAL_COUNTER, Serial, Size};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SUBSURFACE_ROLE,
    SurfaceAttributes, SurfaceData, add_pre_commit_hook, get_role, with_states,
};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::pointer_constraints::PointerConstraintsHandler;
use smithay::wayland::presentation::PresentationState;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState};

use crate::drm::Drm;
use crate::frame::{Placement, Timers};
use crate::headless::Headless;
use crate::layout::{Layout, WindowId, WorkspaceLayout};

/// `CLOCK_MONOTONIC`: the clock that `now` and all presentation times are on.
const PRESENTATION_CLOCK: u32 = 1;
// One slot per held shortcut key (nine workspace digits plus the switcher keys).
const MAX_SHORTCUT_KEYS: usize = 16;
const FOCUS_SETTLE: Duration = Duration::from_millis(750);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Output size in pixels; the scale is 1.
    pub output_size: (i32, i32),
    /// Refresh rate in mHz. A nonpositive value means the rate is unknown.
    pub refresh_mhz: i32,
    /// Largest client buffer that is accepted, in pixels per side. Enough
    /// for an 8K video frame; anything larger is refused before it is read.
    pub max_buffer_size: (i32, i32),
    /// Maximum wait for a session render fence or for a submitted page flip.
    pub flip_timeout: Duration,
    /// Compile the default `evdev`/`pc105`/`us` keymap and ignore `XKB_DEFAULT_*`.
    /// Tests set it so that keycodes mean the same keys on every machine.
    pub pin_keymap: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            output_size: (1280, 720),
            refresh_mhz: 60_000,
            max_buffer_size: (8192, 8192),
            flip_timeout: Duration::from_secs(1),
            pin_keymap: false,
        }
    }
}

impl Config {
    /// `None` for a rate that is not positive.
    #[must_use]
    pub fn refresh_interval(&self) -> Option<Duration> {
        let mhz = u64::try_from(self.refresh_mhz).ok()?;
        // Rounded to the nearest nanosecond, like the interval of a KMS mode.
        let nanos = (1_000_000_000_000 + mhz / 2).checked_div(mhz)?;
        Some(Duration::from_nanos(nanos))
    }
}

/// Create the single Wayland output with its preferred mode active at the origin.
pub(crate) fn configured_output(
    name: String,
    mode: Mode,
    physical_mm: (i32, i32),
    model: &str,
    serial_number: &str,
) -> Output {
    let output = Output::new(
        name,
        PhysicalProperties {
            size: physical_mm.into(),
            subpixel: Subpixel::Unknown,
            make: "Skorupa".into(),
            model: model.into(),
            serial_number: serial_number.into(),
        },
    );
    output.set_preferred(mode);
    output.change_current_state(Some(mode), None, None, Some((0, 0).into()));
    output
}

/// A sync subsurface can retain a committed buffer before the renderer sees
/// it. Remember only its dimensions for the next client commit.
#[derive(Default)]
struct CommittedBufferSize(Cell<Option<Size<i32, Buffer>>>);

/// What a key binding asks for.
enum Shortcut {
    Layout(Event),
    Lock,
}

pub(crate) struct Window {
    pub(crate) id: WindowId,
    pub(crate) toplevel: ToplevelSurface,
    mapped: bool,
    pub(crate) dialog: bool,
}

impl Window {
    fn set_size(&self, size: Option<Size<i32, Logical>>) {
        self.toplevel.with_pending_state(|state| {
            state.size = size;
            // The tiling states describe independent windows.
            for edge in [
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ] {
                if size.is_some() {
                    state.states.set(edge);
                } else {
                    state.states.unset(edge);
                }
            }
        });
    }
}

/// Per-client data that Smithay asks for.
#[derive(Default)]
pub(crate) struct ClientState {
    compositor: CompositorClientState,
    subsurfaces: AtomicUsize,
    /// The role generation of a connection made by
    /// `Compositor::open_trusted_renderer`; 0 for every other connection. The
    /// role holds only while it equals `State::trusted_generation`.
    trusted: AtomicU64,
}

impl ClientData for ClientState {}

pub(crate) enum Backend {
    Headless(Box<Headless>),
    Drm(Box<Drm>),
}

pub struct State {
    pub(crate) config: Config,
    compositor: CompositorState,
    xdg_shell: XdgShellState,
    shm: ShmState,
    seats: SeatState<Self>,
    seat: Seat<Self>,
    // Globals that live as long as the compositor.
    _presentation: PresentationState,
    _output_global: GlobalId,

    pub(crate) output: Output,
    pub(crate) backend: Backend,
    /// Oldest first.
    pub(crate) windows: Vec<Window>,
    next_window_id: u64,
    trusted_ui: Option<trusted::TrustedUi>,
    /// The one role generation that is valid now (REQ-TRUST-002). Opening a
    /// renderer and ending an attempt each move it on.
    trusted_generation: u64,
    /// The prompt in the frame last submitted, and the one in the frame last
    /// presented. Keys reach the prompt only once it is on screen (REQ-TRUST-018).
    submitted_prompt: Option<trusted::PromptId>,
    presented_prompt: Option<trusted::PromptId>,
    layout: WorkspaceLayout,
    /// What the layout last said: shown windows, bottom to top.
    pub(crate) placements: Vec<Placement>,
    focus: Option<WindowId>,
    layout_now: Duration,
    focus_settle_at: Option<Duration>,
    shortcut_keys: [Option<u32>; MAX_SHORTCUT_KEYS],
    session_visible: bool,
    pub(crate) session_lock: Option<crate::session_lock::SessionLock>,
    pub(crate) idle_lock: Option<crate::idle_lock::IdleLock>,
    idle_inhibit: idle_inhibit::IdleInhibit,
    pub(crate) input_devices_added: u32,
    pub(crate) seat_keys: u64,

    pub(crate) pacer: FramePacer,
    pub(crate) timers: Timers,
    /// Feedback of the frame that was submitted and whose flip is awaited.
    pub(crate) pending_feedback: Option<OutputPresentationFeedback>,
}

impl State {
    pub(crate) fn new(dh: &DisplayHandle, config: Config) -> Result<Self, Box<dyn Error>> {
        let mode = Mode {
            size: config.output_size.into(),
            refresh: config.refresh_mhz.max(0),
        };
        let output = configured_output("HEADLESS-1".into(), mode, (0, 0), "headless", "1");
        let backend = Headless::new(&output, mode.size)?;
        Self::with_backend(dh, config, output, Backend::Headless(Box::new(backend)))
    }

    pub(crate) fn with_backend(
        dh: &DisplayHandle,
        config: Config,
        output: Output,
        mut backend: Backend,
    ) -> Result<Self, Box<dyn Error>> {
        let (formats, interval): (Vec<_>, _) = match &mut backend {
            Backend::Headless(backend) => (
                backend.renderer().shm_formats().collect(),
                config.refresh_interval(),
            ),
            Backend::Drm(backend) => (backend.shm_formats()?, Some(backend.refresh_interval)),
        };
        let output_global = output.create_global::<Self>(dh);
        let shm = ShmState::new::<Self>(dh, formats);

        let mut seats = SeatState::new();
        let mut seat = seats.new_wl_seat(dh, "seat0");
        // A pinned keymap names `evdev`/`pc105`/`us` explicitly instead of
        // relying on libxkbcommon's build defaults, and ignores `XKB_DEFAULT_*`.
        // libxkbcommon still searches its default include paths, so a user
        // override of the `us` symbols in `$XDG_CONFIG_HOME/xkb` would apply.
        let (xkb, flags) = if config.pin_keymap {
            let pinned = XkbConfig {
                rules: "evdev",
                model: "pc105",
                layout: "us",
                variant: "",
                options: None,
            };
            (pinned, xkb::CONTEXT_NO_ENVIRONMENT_NAMES)
        } else {
            (XkbConfig::default(), xkb::CONTEXT_NO_FLAGS)
        };
        // Without a keymap (no XKB data on this system) clients still get a
        // seat, only without a keyboard.
        if let Err(err) = seat.add_keyboard_with_context_flags(xkb, 200, 25, flags) {
            operational_warning!("keymap_unavailable", "no keyboard: the default keymap did not compile", %err);
        }

        let mut state = Self {
            config,
            compositor: CompositorState::new::<Self>(dh),
            // Client-requested fullscreen, maximize, minimize and window menus
            // have no adapter yet. Toolkits use this list for their controls.
            xdg_shell: XdgShellState::new_with_capabilities::<Self>(dh, []),
            shm,
            seats,
            seat,
            _presentation: PresentationState::new::<Self>(dh, PRESENTATION_CLOCK),
            _output_global: output_global,
            output,
            backend,
            windows: Vec::new(),
            next_window_id: 0,
            trusted_ui: None,
            trusted_generation: 1,
            submitted_prompt: None,
            presented_prompt: None,
            layout: WorkspaceLayout::new(config.output_size.0, config.output_size.1),
            placements: Vec::new(),
            focus: None,
            layout_now: Duration::ZERO,
            focus_settle_at: None,
            shortcut_keys: [None; MAX_SHORTCUT_KEYS],
            session_visible: true,
            session_lock: None,
            idle_lock: None,
            idle_inhibit: idle_inhibit::IdleInhibit::new(dh),
            input_devices_added: 0,
            seat_keys: 0,
            pacer: FramePacer::new(interval, config.flip_timeout),
            timers: Timers::default(),
            pending_feedback: None,
        };
        // The first frame shows the background before any client commits.
        state.queue_redraw();
        Ok(state)
    }

    pub(crate) fn new_client_state() -> ClientState {
        ClientState::default()
    }

    /// The data of a new renderer connection. It holds the role alone: every
    /// earlier connection loses it (REQ-TRUST-002).
    pub(crate) fn new_trusted_client_state(&mut self) -> ClientState {
        self.trusted_generation = self.trusted_generation.wrapping_add(1).max(1);
        ClientState {
            trusted: AtomicU64::new(self.trusted_generation),
            ..ClientState::default()
        }
    }

    fn output_size(&self) -> Size<i32, Logical> {
        self.config.output_size.into()
    }

    pub(crate) fn seat_key(&mut self) {
        self.seat_keys = self.seat_keys.saturating_add(1);
    }

    pub(crate) fn device_added(&mut self) {
        self.input_devices_added = self.input_devices_added.saturating_add(1);
    }

    pub(crate) fn session_visible(&self) -> bool {
        self.session_visible
    }

    /// REQ-LOCK-003, REQ-LOCK-019: fence client focus and frame delivery before
    /// processing the next input event or rendering the protected cover.
    pub(crate) fn set_session_visible(&mut self, visible: bool, now: Duration) {
        if self.session_visible == visible {
            return;
        }
        self.session_visible = visible;
        self.sync_trusted_focus();
        self.layout_now = self.layout_now.max(now);
        // Visibility masks activation independently of reducer events. Only
        // the layout's focused window can change activation here.
        let focus = self.layout.focus();
        if let Some(id) = focus
            && let Some(index) = self.window_index(id)
        {
            self.configure_window(index, self.layout.configure(id));
        }
        self.configure_unmapped();
        self.set_keyboard_focus(focus);
        if !visible {
            self.fence_frame_feedback(now);
            // The app already got wl_keyboard.leave. Clear held keys before
            // any client regains focus.
            if let Some(keyboard) = self.seat.get_keyboard() {
                keyboard.release_source(self, KeyboardSource::MAIN);
            }
            self.shortcut_keys = [None; MAX_SHORTCUT_KEYS];
            if self.layout.switcher_open() {
                self.layout_event(Event::SwitcherCancel);
            }
        }
        self.queue_redraw();
    }

    /// An xdg-toplevel can only be the parent of another while mapped.
    fn mapped_parent(&self, surface: &ToplevelSurface) -> Option<WindowId> {
        let parent = surface.parent()?;
        self.windows
            .iter()
            .find(|window| window.mapped && *window.toplevel.wl_surface() == parent)
            .map(|window| window.id)
    }

    fn inherit_parent(&self, id: WindowId, surface: &WlSurface) {
        // Smithay has reset the unmapped role by commit time. The layout
        // still knows its former parent. Update the Wayland roles too,
        // including children which have not attached their first buffer.
        let parent = self.layout.parent(id).and_then(|id| {
            self.windows
                .iter()
                .find(|w| w.id == id)
                .map(|w| w.toplevel.wl_surface())
        });
        for window in &self.windows {
            with_states(window.toplevel.wl_surface(), |states| {
                if let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>()
                    && let Ok(mut role) = data.lock()
                    && role.parent.as_ref() == Some(surface)
                {
                    role.parent = parent.cloned();
                }
            });
        }
    }

    fn initial_size(&self, surface: &ToplevelSurface) -> Option<Size<i32, Logical>> {
        self.mapped_parent(surface)
            .is_none()
            .then(|| self.output_size())
    }

    fn window_index(&self, id: WindowId) -> Option<usize> {
        // Roles are appended with monotonically increasing IDs and removed in order.
        self.windows.binary_search_by_key(&id, |w| w.id).ok()
    }

    fn configure_window(&mut self, index: usize, configured: Option<Configure>) {
        let size = configured.map_or_else(
            || self.initial_size(&self.windows[index].toplevel),
            |configured| configured.size.map(|size| (size.w, size.h).into()),
        );
        let window = &mut self.windows[index];
        window.dialog = configured.is_some_and(|configured| configured.size.is_none());
        window.set_size(size);
        window.toplevel.with_pending_state(|state| {
            if configured.is_some_and(|configured| configured.fullscreen) {
                state.states.set(xdg_toplevel::State::Fullscreen);
            } else {
                state.states.unset(xdg_toplevel::State::Fullscreen);
            }
            if self.session_visible && configured.is_some_and(|configured| configured.activated) {
                state.states.set(xdg_toplevel::State::Activated);
            } else {
                state.states.unset(xdg_toplevel::State::Activated);
            }
        });
        admission::send_layout_configure(&window.toplevel);
    }

    fn configure_unmapped(&mut self) {
        // Roles without a buffer are outside the reducer. Their proposed size
        // can still change, for example when their mapped parent disappears.
        for index in 0..self.windows.len() {
            if !self.windows[index].mapped {
                self.configure_window(index, None);
            }
        }
    }

    fn set_keyboard_focus(&mut self, focus: Option<WindowId>) {
        let focus = focus.filter(|_| self.session_visible);
        if focus != self.focus {
            self.focus = focus;
            self.focus_settle_at = focus.map(|_| self.layout_now.saturating_add(FOCUS_SETTLE));
            let surface = focus
                .and_then(|id| self.window_index(id))
                .map(|index| self.windows[index].toplevel.wl_surface().clone());
            if let Some(keyboard) = self.seat.get_keyboard() {
                keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
            }
        }
    }

    // Focus history has no visible effect by itself. Apply a due settle before
    // input or Wayland dispatch can change focus, without waking an idle loop.
    pub(crate) fn advance_layout_clock(&mut self, now: Duration) {
        self.layout_now = self.layout_now.max(now);
        if self.focus_settle_at.is_some_and(|at| at <= self.layout_now) {
            self.commit_focus_usage();
        }
    }

    fn commit_focus_usage(&mut self) {
        if self.focus_settle_at.take().is_some()
            && let Some(focus) = self.focus
        {
            let effects = self.layout.handle(Event::FocusSettled(focus));
            debug_assert_eq!(effects, []);
        }
    }

    /// A key of the seat's keyboard, sent to the focused window. `time` is on
    /// the presentation clock.
    pub(crate) fn key(&mut self, keycode: u32, pressed: bool, time: Duration) {
        // Smithay subtracts the XKB offset when encoding wl_keyboard keys.
        if keycode < 8 {
            return;
        }
        self.wake_drm(time);
        self.idle_activity(time);
        if !self.session_visible {
            self.key_trusted(keycode, pressed, time);
            return;
        }
        self.advance_layout_clock(time);
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let state = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let time = InputTime::from_micros(u64::try_from(time.as_micros()).unwrap_or(u64::MAX));
        let mut action = None;
        keyboard.input(
            self,
            keycode.into(),
            state,
            SERIAL_COUNTER.next_serial(),
            time,
            |state, modifiers, symbols| {
                let symbol = symbols.modified_sym();
                // Shift reverses Alt+grave even when it changes the key's symbol.
                let shortcut_symbol = if pressed
                    && modifiers.alt
                    && modifiers.shift
                    && symbols
                        .raw_syms()
                        .first()
                        .is_some_and(|sym| sym.raw() == keysyms::KEY_grave)
                {
                    keysyms::KEY_grave
                } else {
                    symbol.raw()
                };
                let (filter, event) = state.shortcut(keycode, pressed, modifiers, shortcut_symbol);
                // Modifier prefixes (Alt/Super by themselves) and swallowed
                // shortcuts don't count as interaction with the window.
                if pressed && !symbol.is_modifier_key() && matches!(filter, FilterResult::Forward) {
                    state.commit_focus_usage();
                }
                action = event;
                filter
            },
        );
        // Forward the last modifier's release before confirming so the old
        // client gets the matching release and the new one sees cleared modifiers.
        match action {
            Some(Shortcut::Layout(action)) => {
                if matches!(action, Event::WorkspaceIndex(_)) && self.layout.switcher_open() {
                    self.layout_event(Event::SwitcherCancel);
                }
                self.layout_event(action);
            }
            Some(Shortcut::Lock) => self.lock_event(LockEvent::LockRequested),
            None => {}
        }
    }

    /// REQ-INPUT-004: suppress releases by physical key even after a binding
    /// changes focus, modifier state or mode.
    fn shortcut(
        &mut self,
        keycode: u32,
        pressed: bool,
        modifiers: &ModifiersState,
        symbol: u32,
    ) -> (FilterResult<()>, Option<Shortcut>) {
        let switcher = self.layout.switcher_open();
        let other_modifier = modifiers.ctrl
            || modifiers.logo
            || modifiers.iso_level3_shift
            || modifiers.iso_level5_shift;
        if !pressed {
            let action = (switcher && !modifiers.alt && !modifiers.shift && !other_modifier)
                .then_some(Shortcut::Layout(Event::SwitcherCommit));
            if let Some(held) = self
                .shortcut_keys
                .iter_mut()
                .find(|held| **held == Some(keycode))
            {
                *held = None;
                return (FilterResult::Intercept(()), action);
            }
            return (FilterResult::Forward, action);
        }

        let extra_modifier = modifiers.ctrl
            || modifiers.alt
            || modifiers.shift
            || modifiers.iso_level3_shift
            || modifiers.iso_level5_shift;
        let action = match symbol {
            keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab | keysyms::KEY_grave
                if modifiers.alt && !other_modifier =>
            {
                Some(Shortcut::Layout(Event::SwitcherStep {
                    same_app: symbol == keysyms::KEY_grave,
                    reverse: modifiers.shift,
                }))
            }
            keysyms::KEY_Escape if switcher => Some(Shortcut::Layout(Event::SwitcherCancel)),
            keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space if switcher => {
                Some(Shortcut::Layout(Event::SwitcherCommit))
            }
            // REQ-LOCK-004: Super+L, only where a session lock exists to honor it.
            // Plain L, and L with other modifiers, stay with the client.
            _ if self.session_lock.is_some()
                && modifiers.logo
                && !extra_modifier
                && is_lock_key(keycode, symbol) =>
            {
                Some(Shortcut::Lock)
            }
            keysyms::KEY_1..=keysyms::KEY_9
                if modifiers.logo && !modifiers.ctrl && !modifiers.alt && !modifiers.shift =>
            {
                Some(Shortcut::Layout(Event::WorkspaceIndex(
                    (symbol - keysyms::KEY_1) as usize,
                )))
            }
            _ => None,
        };
        let Some(action) = action else {
            return (FilterResult::Forward, None);
        };
        // A lock fences the input and clears the held keys, so it needs no slot.
        if matches!(action, Shortcut::Lock) {
            return (FilterResult::Intercept(()), Some(action));
        }
        // The default keymap fits in the fixed set. If a custom keymap makes
        // more slots necessary, leave that key untouched rather than suppress
        // a press whose release could then reach a client.
        if let Some(slot) = self.shortcut_keys.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(keycode);
            (FilterResult::Intercept(()), Some(action))
        } else {
            (FilterResult::Forward, None)
        }
    }

    fn layout_event(&mut self, event: Event) {
        let effects = self.layout.handle(event);
        self.configure_unmapped();
        for effect in effects {
            match effect {
                Effect::Configure(id, configure) => {
                    if let Some(index) = self.window_index(id) {
                        self.configure_window(index, Some(configure));
                    }
                }
                Effect::Focus(focus) => self.set_keyboard_focus(focus),
                Effect::Close(id) => {
                    if let Some(index) = self.window_index(id) {
                        self.windows[index].toplevel.send_close();
                    }
                }
                Effect::Workspaces => {}
            }
        }
        self.placements = self.layout.placements();
        if self.session_visible {
            self.queue_redraw();
        }
    }

    fn buffer_size_error(&self, size: Size<i32, Buffer>, scale: i32) -> Option<String> {
        let (max_w, max_h) = self.config.max_buffer_size;
        if size.w > max_w || size.h > max_h {
            Some(format!(
                "buffer of {}x{} is larger than the limit of {max_w}x{max_h}",
                size.w, size.h
            ))
        } else if size.w % scale != 0 || size.h % scale != 0 {
            Some(format!(
                "buffer of {}x{} is not divisible by scale {scale}",
                size.w, size.h
            ))
        } else {
            None
        }
    }

    fn check_attachment(
        &self,
        states: &SurfaceData,
        attributes: &mut SurfaceAttributes,
    ) -> Option<String> {
        let retained = states.data_map.get_or_insert(CommittedBufferSize::default);
        let size = match &attributes.buffer {
            Some(BufferAssignment::NewBuffer(buffer)) => buffer_dimensions(buffer),
            Some(BufferAssignment::Removed) => None,
            None => retained.0.get(),
        };
        if let Some(reason) =
            size.and_then(|size| self.buffer_size_error(size, attributes.buffer_scale))
        {
            attributes.buffer = None;
            return Some(reason);
        }
        retained.0.set(size);
        None
    }

    fn check_buffer_size(&self, surface: &WlSurface) {
        let error = with_states(surface, |states| {
            self.check_attachment(
                states,
                states.cached_state.get::<SurfaceAttributes>().pending(),
            )
        });
        if let Some(reason) = error {
            surface.post_error(wl_surface::Error::InvalidSize, reason);
        }
    }

    /// Smithay reads a change in buffer scale or transform only with a buffer
    /// assignment. Reuse its retained buffer after the transaction applies; an
    /// actual replacement or removal in the same commit always wins.
    fn apply_buffer_mapping(&self, surface: &WlSurface) {
        let error = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let current = attributes.current();
            if current.buffer.is_some() {
                // A synchronized child can enter a parent transaction without
                // a child pre-commit hook. Validate each applied attachment.
                return self.check_attachment(states, current);
            }
            let renderer = states
                .data_map
                .get::<RendererSurfaceStateUserData>()?
                .lock()
                .ok()?;
            if current.buffer_scale == renderer.buffer_scale()
                && smithay::utils::Transform::from(current.buffer_transform)
                    == renderer.buffer_transform()
            {
                return None;
            }
            let buffer = renderer.buffer()?;
            let error = self.buffer_size_error(buffer_dimensions(buffer)?, current.buffer_scale);
            if error.is_none() {
                current.buffer = Some(BufferAssignment::NewBuffer((**buffer).clone()));
            }
            error
        });
        if let Some(reason) = error {
            surface.post_error(wl_surface::Error::InvalidSize, reason);
        }
    }
}

fn bounded_app_id(surface: &WlSurface) -> Option<String> {
    with_states(surface, |states| {
        let role = states
            .data_map
            .get::<XdgToplevelSurfaceData>()?
            .lock()
            .ok()?;
        role.app_id
            .as_ref()
            .filter(|id| id.len() <= MAX_APP_ID_LEN)
            .cloned()
    })
}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // Every client is inserted with a `ClientState`, so the fallback is
        // never taken; it only spares a panic path.
        static DETACHED: std::sync::OnceLock<CompositorClientState> = std::sync::OnceLock::new();
        match client.get_data::<ClientState>() {
            Some(state) => &state.compositor,
            None => DETACHED.get_or_init(CompositorClientState::default),
        }
    }

    fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        // A per-connection bound also bounds every recursive surface-tree walk,
        // including trees assembled from the leaves towards the root.
        const MAX_SUBSURFACES: usize = 64;
        if let Some(client) = surface.client()
            && let Some(data) = client.get_data::<ClientState>()
            && data.subsurfaces.fetch_add(1, Ordering::Relaxed) >= MAX_SUBSURFACES
        {
            admission::resource_limit_reached(surface, c"too many subsurface roles");
            return;
        }
        subsurface_tree::created(surface, parent);
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _, surface| {
            state.check_buffer_size(surface);
            subsurface_position::capture(surface);
            subsurface_tree::capture(surface);
            geometry::capture(surface);
            feedback::capture(surface);
        });
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        // Destroying a subsurface unmaps it immediately, without a parent commit.
        if self.session_visible && get_role(surface) == Some(SUBSURFACE_ROLE) {
            self.queue_redraw();
        }
    }

    fn commit(&mut self, surface: &WlSurface) {
        subsurface_position::apply(surface);
        feedback::apply(surface);
        self.apply_buffer_mapping(surface);
        on_commit_buffer_handler::<Self>(surface);
        if self.commit_trusted(surface) {
            return;
        }
        if self.in_visible_trusted_tree(surface) {
            self.queue_redraw();
        }
        if let Some(index) = self
            .windows
            .iter()
            .position(|window| window.toplevel.wl_surface() == surface)
        {
            let window = &mut self.windows[index];
            let mapped = with_renderer_surface_state(surface, |state| state.buffer().is_some())
                .unwrap_or(false);
            geometry::apply(&window.toplevel, window.mapped, mapped);
            if mapped != window.mapped {
                window.mapped = mapped;
                let id = window.id;
                let event = if mapped {
                    let parent = self.mapped_parent(&self.windows[index].toplevel);
                    let app_id = bounded_app_id(surface);
                    // xdg_toplevel.set_parent can only name a toplevel on its own connection.
                    Event::Map {
                        window: id,
                        app_id,
                        parent,
                        parent_same_client: parent.is_some(),
                        valid_token: false,
                    }
                } else {
                    self.inherit_parent(id, surface);
                    Event::Unmap(id)
                };
                self.layout_event(event);
                return;
            }
            let window = &self.windows[index];
            if !window.toplevel.is_initial_configure_sent() {
                window.set_size(self.initial_size(&window.toplevel));
                admission::send_configure(&window.toplevel);
            }
        }
        if self.session_visible {
            self.queue_redraw();
        }
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

// The first surface commit receives the initial layout. Later mode requests
// require a configure even when the layout keeps the same size and states.
fn reply_to_mode_request(surface: &ToplevelSurface) {
    if surface.is_initial_configure_sent() {
        admission::send_configure(surface);
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn ack_configure(&mut self, surface: WlSurface, _: smithay::wayland::shell::xdg::Configure) {
        if let Some(window) = self
            .windows
            .iter()
            .find(|window| window.toplevel.wl_surface() == &surface)
        {
            admission::send_layout_configure(&window.toplevel);
        }
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        if self.holds_role(surface.wl_surface()) {
            if self.trusted_slot_taken(&surface) {
                admission::resource_limit_reached(
                    surface.wl_surface(),
                    c"the trusted renderer has one toplevel",
                );
            } else {
                self.admit_trusted(surface);
            }
            return;
        }
        let Some(id) = admission::take_window_id(&mut self.next_window_id, self.windows.len())
        else {
            admission::resource_limit_reached(
                surface.wl_surface(),
                c"no toplevel window slots available",
            );
            return;
        };
        geometry::reset(surface.wl_surface());
        self.windows.push(Window {
            id,
            toplevel: surface,
            mapped: false,
            dialog: false,
        });
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        reply_to_mode_request(&surface);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        reply_to_mode_request(&surface);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _: Option<WlOutput>) {
        reply_to_mode_request(&surface);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        reply_to_mode_request(&surface);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self
            .windows
            .iter()
            .find(|w| w.mapped && w.toplevel == surface)
        {
            let effects = self.layout.handle(Event::AppIdChanged {
                window: window.id,
                app_id: bounded_app_id(surface.wl_surface()),
            });
            debug_assert_eq!(effects, []);
        }
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        // set_parent takes effect immediately. A currently unmapped parent
        // means null, even if it maps before the child's first buffer.
        let parent = self.mapped_parent(&surface);
        if surface.parent().is_some() && parent.is_none() {
            with_states(surface.wl_surface(), |states| {
                if let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>()
                    && let Ok(mut role) = data.lock()
                {
                    role.parent = None;
                }
            });
        }
        if let Some(window) = self.windows.iter().find(|w| w.toplevel == surface) {
            if window.mapped {
                self.layout_event(Event::ParentChanged {
                    window: window.id,
                    parent,
                });
            } else {
                // A mode request can trigger a configure before the first
                // buffer. Its pending size and tiling must match this parent.
                window.set_size(self.initial_size(&surface));
            }
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if self.destroy_trusted(&surface) {
            return;
        }
        let Some(index) = self
            .windows
            .iter()
            .position(|window| window.toplevel == surface)
        else {
            return;
        };
        let window = self.windows.remove(index);
        output_update(&self.output, None, surface.wl_surface());
        if window.mapped {
            self.inherit_parent(window.id, window.toplevel.wl_surface());
            self.layout_event(Event::Unmap(window.id));
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        // Popups are not placed or drawn yet. Dismissing one at once is the
        // protocol's way to say so, and the client does not wait for a
        // configure that never comes.
        surface.send_popup_done();
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: Serial) {}

    fn reposition_request(
        &mut self,
        _surface: PopupSurface,
        _positioner: PositionerState,
        _token: u32,
    ) {
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }
}

impl OutputHandler for State {}

// Smithay wants this of every state whose pointer focus is a `wl_surface`;
// there is no pointer yet.
impl PointerConstraintsHandler for State {}

/// REQ-LOCK-004: whether a key is the L of Super+L. The active symbol decides
/// in a layout with Latin letters. In a layout without them, where the symbol
/// can never be `l`, the physical L position decides, so a second layout
/// cannot hide the shortcut.
fn is_lock_key(keycode: u32, symbol: u32) -> bool {
    /// The XKB keycode of the physical L key (evdev 38 plus the XKB offset).
    const XKB_PHYSICAL_L: u32 = 46;
    const LAST_ASCII: u32 = 0x7f;
    matches!(symbol, keysyms::KEY_l | keysyms::KEY_L)
        || (keycode == XKB_PHYSICAL_L && symbol > LAST_ASCII)
}

#[cfg(test)]
mod tests {
    use smithay::reexports::wayland_server::Display;

    use super::*;

    /// REQ-LOCK-004: Super+L locks in a Latin layout by symbol and in a layout
    /// without Latin letters by the physical key, so no layout hides the shortcut.
    #[test]
    fn req_lock_004_the_lock_key_follows_the_symbol_or_the_physical_l_key() {
        const XKB_L: u32 = 46;
        const XKB_A: u32 = 38;
        assert!(is_lock_key(XKB_L, keysyms::KEY_l));
        assert!(
            is_lock_key(XKB_A, keysyms::KEY_L),
            "Dvorak-like: symbol wins"
        );
        // Russian layout: the physical L key gives Cyrillic de (U+0434).
        assert!(is_lock_key(XKB_L, 0x0100_0434));
        // A Latin symbol on the physical L key is another letter: not the shortcut.
        assert!(!is_lock_key(XKB_L, keysyms::KEY_n));
        assert!(!is_lock_key(XKB_A, 0x0100_0444));
    }

    /// The keycodes the key tests press, on the pinned keymap. Also the target
    /// of the child process below.
    #[test]
    fn req_input_007_left_shift_and_left_alt_keycodes() -> Result<(), Box<dyn Error>> {
        let display = Display::<State>::new()?;
        let config = Config {
            pin_keymap: true,
            ..Config::default()
        };
        let mut state = State::new(&display.handle(), config)?;
        let keyboard = state.seat.get_keyboard().ok_or("missing keyboard")?;
        let now = Duration::from_secs(1);
        state.key(50, true, now);
        state.key(64, true, now);
        assert!(keyboard.modifier_state().shift && keyboard.modifier_state().alt);
        Ok(())
    }

    /// REQ-INPUT-007: the pinned keymap holds under a hostile environment.
    /// The child process runs the key test with a layout and options that
    /// would move the keys it presses.
    #[test]
    fn req_input_007_pinned_keymap_ignores_the_xkb_environment() {
        let test = "state::tests::req_input_007_left_shift_and_left_alt_keycodes";
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .env("XKB_DEFAULT_LAYOUT", "us")
            .env("XKB_DEFAULT_VARIANT", "dvorak")
            .env(
                "XKB_DEFAULT_OPTIONS",
                "altwin:swap_lalt_lwin,shift:both_capslock",
            )
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // A child that stalls (for example while reading XKB data) fails the
        // test instead of hanging it.
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the keymap child test did not finish within 60 s");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let output = child.wait_with_output().unwrap();
        // `--exact` with a stale name runs nothing and still exits cleanly.
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("1 passed"));
    }

    #[test]
    fn req_lock_003_clears_held_keys_and_skips_keys_while_fenced() -> Result<(), Box<dyn Error>> {
        const XKB_LEFT_SHIFT: u32 = 50;
        const XKB_LEFT_ALT: u32 = 64;
        let display = Display::<State>::new()?;
        let config = Config {
            pin_keymap: true,
            ..Config::default()
        };
        let mut state = State::new(&display.handle(), config)?;
        let keyboard = state.seat.get_keyboard().ok_or("missing keyboard")?;
        let now = Duration::from_secs(1);
        state.key(XKB_LEFT_SHIFT, true, now);
        assert!(keyboard.modifier_state().shift);

        state.set_session_visible(false, now);
        assert!(keyboard.pressed_keys().is_empty());
        state.key(XKB_LEFT_SHIFT, false, now);
        state.key(XKB_LEFT_ALT, true, now);

        state.set_session_visible(true, now);
        assert!(keyboard.pressed_keys().is_empty());
        assert!(!keyboard.modifier_state().shift);
        assert!(!keyboard.modifier_state().alt);
        Ok(())
    }

    /// Every tracing event of any level, kept as target and message.
    #[derive(Clone, Default)]
    struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::Subscriber for Recorder {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            // Spans can carry the keycode as a field: any span counts.
            let metadata = attributes.metadata();
            let line = format!("span {} {}", metadata.target(), metadata.name());
            self.0.lock().unwrap().push(line);
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let metadata = event.metadata();
            let line = format!("{} {}", metadata.target(), metadata.name());
            self.0.lock().unwrap().push(line);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn req_auth_009_key_events_leave_no_trace_or_buffer() -> Result<(), Box<dyn Error>> {
        // "canary" on the pinned `us` keymap.
        const CANARY: [u32; 6] = [54, 38, 57, 38, 27, 29];
        let display = Display::<State>::new()?;
        let config = Config {
            pin_keymap: true,
            ..Config::default()
        };
        let mut state = State::new(&display.handle(), config)?;
        let keyboard = state.seat.get_keyboard().ok_or("missing keyboard")?;
        let recorder = Recorder::default();
        // The credential prompt is typed into while the session is hidden.
        tracing::subscriber::with_default(recorder.clone(), || {
            let now = Duration::from_secs(1);
            state.set_session_visible(false, now);
            // Release all but the last key; it stays down across the reopening.
            for (index, code) in CANARY.into_iter().enumerate() {
                state.key(code, true, now);
                if index + 1 < CANARY.len() {
                    state.key(code, false, now);
                }
            }
            // A key left down while hidden must not survive the reopening.
            state.set_session_visible(true, now);
            assert!(keyboard.pressed_keys().is_empty());
            assert!(state.shortcut_keys.iter().all(Option::is_none));
            // One press and release per character, as typed.
            for code in CANARY {
                state.key(code, true, now);
                state.key(code, false, now);
            }
        });
        // The `log` fallback of `tracing` is capped at compile time too.
        assert!(log::STATIC_MAX_LEVEL <= log::LevelFilter::Debug);
        let events = recorder.0.lock().unwrap();
        assert!(events.is_empty(), "key input logged: {events:?}");
        assert!(keyboard.pressed_keys().is_empty());
        assert!(state.shortcut_keys.iter().all(Option::is_none));
        Ok(())
    }
}

//! The headless compositor with real Wayland clients.
//!
//! Compositor and clients run in this one thread, joined by socket pairs,
//! and the test moves the bytes and the clock by hand: no socket in the file
//! system, no sleep, no real time. Every time a client sees comes from the
//! simulated clock.

mod client;

use client::{Client, Configure, Key, Presented, Window};
use skorupa_compositor::core::idle::Timeout;
use skorupa_compositor::core::lock::{self, Clocks, Phase};
use skorupa_compositor::protocol::{self, Challenge, LockEpoch, Message, Outcome};
use skorupa_compositor::{Compositor, Config};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;
use wayland_client::protocol::wl_shm::Format;
use wayland_protocols::xdg::shell::client::xdg_toplevel;

/// When the compositor draws its first, empty frame.
const BOOT: Duration = Duration::from_secs(999);
const START: Duration = Duration::from_secs(1000);
const IDLE: Duration = Duration::from_secs(60);
const HZ_60: Duration = Duration::from_nanos(16_666_667);
const HZ_180: Duration = Duration::from_nanos(5_555_556);
const WIDTH: i32 = 64;
const HEIGHT: i32 = 48;

const RED: u32 = 0xffff_0000;
const GREEN: u32 = 0xff00_ff00;
const BLUE: u32 = 0xff00_00ff;
const YELLOW: u32 = 0xffff_ff00;

fn config() -> Config {
    Config {
        output_size: (WIDTH, HEIGHT),
        max_buffer_size: (WIDTH, HEIGHT),
        pin_keymap: true,
        ..Config::default()
    }
}

/// The time of a frame callback as the client sees it.
fn millis(time: Duration) -> u32 {
    u32::try_from(time.as_millis()).unwrap()
}

struct Fixture {
    compositor: Compositor,
    now: Duration,
    launch: Option<u32>,
}

impl Fixture {
    /// A compositor that drew its first, empty frame a second before `START`,
    /// so that the first frame of a client is not held back behind it.
    fn new(config: Config) -> Self {
        let mut compositor = Compositor::new(config).unwrap();
        assert_eq!(compositor.next_deadline(), Some(Duration::ZERO));
        compositor.dispatch(BOOT).unwrap();
        assert_eq!(compositor.next_deadline(), None);
        Self {
            compositor,
            now: START,
            launch: None,
        }
    }

    /// A client that has bound the globals and heard their first events.
    fn connect(&mut self) -> Client {
        let (ours, theirs) = UnixStream::pair().unwrap();
        self.compositor.add_client(ours).unwrap();
        let mut client = Client::new(theirs);
        // The registry, then the globals, then what they create (the keyboard).
        for _ in 0..3 {
            self.sync(&mut client);
        }
        client
    }

    /// The launch a renderer connects for: the pending one, else the last seen.
    fn launch(&mut self) -> u32 {
        if let Some((ui, _)) = self.compositor.pending_lock_ui() {
            self.launch = Some(ui);
        }
        self.launch.expect("a lock UI launch")
    }

    /// A connection made with the trusted-renderer role.
    fn connect_trusted(&mut self) -> Client {
        let ui = self.launch();
        let theirs = self.compositor.open_trusted_renderer(ui).unwrap();
        let mut client = Client::new(theirs);
        for _ in 0..3 {
            self.sync(&mut client);
        }
        client
    }

    /// Moves the clock to `until`, running the compositor at every deadline
    /// on the way and once at the end.
    fn advance_to(&mut self, until: Duration) {
        for _ in 0..10_000 {
            match self.compositor.next_deadline() {
                Some(at) if at <= until => self.now = self.now.max(at),
                _ => {
                    self.now = until;
                    self.compositor.dispatch_at(lock_clocks(until)).unwrap();
                    return;
                }
            }
            self.compositor.dispatch_at(lock_clocks(self.now)).unwrap();
        }
        panic!("the compositor never ran out of deadlines before {until:?}");
    }

    /// Delivers what the client sent, lets the compositor do everything that
    /// is due now, and delivers its answers.
    fn exchange(&mut self, client: &mut Client) {
        client.flush();
        self.advance_to(self.now);
        client.read();
    }

    /// An exchange that is known to be complete.
    fn sync(&mut self, client: &mut Client) {
        let target = client.sync();
        self.exchange(client);
        assert!(client.synced(target), "no answer to wl_display.sync");
    }

    /// A toplevel with a buffer of one opaque color that covers the output.
    fn map(&mut self, client: &mut Client, color: u32) -> Window {
        let window = client.create_window();
        self.sync(client);
        let buffer = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, color);
        client.commit(&window, Some(&buffer));
        self.sync(client);
        window
    }

    /// Selects a workspace through the same seat input as a physical key.
    fn select_workspace(&mut self, digit: u32) {
        let number = 9 + digit;
        for (key, pressed) in [(133, true), (number, true), (133, false), (number, false)] {
            self.compositor.key_at(key, pressed, lock_clocks(self.now));
        }
    }

    /// The color of the top left pixel of the last frame, without alpha.
    fn color(&mut self) -> u32 {
        self.pixel(0, 0)
    }

    fn pixel(&mut self, x: i32, y: i32) -> u32 {
        let pixels = self.compositor.pixels().unwrap();
        assert_eq!(pixels.len(), usize::try_from(WIDTH * HEIGHT * 4).unwrap());
        let index = usize::try_from(y * WIDTH + x).unwrap();
        u32::from_ne_bytes(pixels.as_chunks::<4>().0[index]) | 0xff00_0000
    }
}

#[test]
fn req_grant_004_plain_connection_only_sees_the_baseline_globals() {
    let mut fixture = Fixture::new(config());
    let mut globals = fixture.connect().data.globals;
    globals.sort_unstable();
    assert_eq!(
        globals,
        [
            "wl_compositor",
            "wl_output",
            "wl_seat",
            "wl_shm",
            "wl_subcompositor",
            "wp_presentation",
            "xdg_wm_base",
            "zwp_idle_inhibit_manager_v1",
        ]
    );
}

#[test]
fn req_api_001_client_maps_a_toplevel_that_fills_the_output() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    assert_eq!(client.data.mode, Some((WIDTH, HEIGHT, 60_000)));
    assert_eq!(client.data.preferred_mode, client.data.mode);
    // CLOCK_MONOTONIC: the clock the test's times stand for.
    assert_eq!(client.data.clock_id, Some(1));

    let window = client.create_window();
    fixture.sync(&mut client);
    assert_eq!(client.data.wm_capabilities.as_deref(), Some([].as_slice()));
    assert_eq!(client.data.configures.len(), 1);
    assert_eq!(client.data.configures[0].size, (WIDTH, HEIGHT));
    assert!(!client.data.configures[0].activated());
    assert_eq!(client.data.keys, [Key::Keymap]);
    assert_eq!(client.data.frames, []);

    let buffer = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, RED);
    client.commit(&window, Some(&buffer));
    fixture.sync(&mut client);
    assert_eq!(fixture.color(), RED);
    assert!(client.data.on_output(&window.surface));
    assert_eq!(client.data.frames, [millis(START)]);
    assert_eq!(client.data.configures.len(), 2);
    assert!(client.data.configures[1].activated());
    assert_eq!(client.data.keys, [Key::Keymap, Key::Enter]);
    assert!(client.protocol_error().is_none());
}

#[test]
fn req_api_001_one_client_tracks_its_windows_on_different_workspaces() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let first = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&first.surface);
    let buffer = client.buffer(2, 2, Format::Xrgb8888, GREEN);
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    first.surface.commit();
    fixture.sync(&mut client);
    let second = fixture.map(&mut client, BLUE);
    fixture.advance_to(START + HZ_60);
    client.read();
    assert!(client.data.on_output(&first.surface));
    assert!(client.data.on_output(&child));
    assert!(!client.data.on_output(&second.surface));

    fixture.select_workspace(2);
    fixture.advance_to(START + HZ_60 * 2);
    client.read();
    assert!(!client.data.on_output(&first.surface));
    assert!(!client.data.on_output(&child));
    assert!(client.data.on_output(&second.surface));
}

#[test]
fn req_api_001_scale_change_rejects_nonintegral_retained_buffer_dimensions() {
    use wayland_client::protocol::wl_surface;

    let mut fixture = Fixture::new(config());
    for (width, height) in [(3, 4), (4, 3)] {
        let mut client = fixture.connect();
        let root = client.create_window();
        fixture.sync(&mut client);
        let buffer = client.buffer(width, height, Format::Xrgb8888, RED);
        client.commit(&root, Some(&buffer));
        fixture.sync(&mut client);
        root.surface.set_buffer_scale(2);
        root.surface.commit();
        fixture.exchange(&mut client);
        let error = client.protocol_error().unwrap();
        assert_eq!(error.object_interface, "wl_surface");
        assert_eq!(error.code, wl_surface::Error::InvalidSize as u32);
    }
}

#[test]
fn req_api_001_parent_only_commits_leave_child_buffer_and_scale_pending() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&root.surface);
    let odd = client.buffer(3, 4, Format::Xrgb8888, GREEN);
    child.attach(Some(&odd), 0, 0);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.pixel(2, 0), GREEN);

    child.set_buffer_scale(2);
    root.surface.commit();
    fixture.exchange(&mut client);
    assert!(client.protocol_error().is_none());
    let even = client.buffer(4, 4, Format::Xrgb8888, BLUE);
    child.attach(Some(&even), 0, 0);
    child.damage_buffer(0, 0, 4, 4);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + 2 * HZ_60);
    assert_eq!(fixture.pixel(2, 0), GREEN);
    assert_eq!(fixture.pixel(1, 1), GREEN);

    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + 3 * HZ_60);
    assert_eq!(fixture.pixel(1, 1), BLUE);
    assert_eq!(fixture.pixel(2, 0), RED);
}

#[test]
fn req_api_001_each_synchronized_commit_checks_the_buffer_it_retains() {
    use wayland_client::protocol::wl_surface;

    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&root.surface);
    let odd = client.buffer(3, 4, Format::Xrgb8888, GREEN);
    child.attach(Some(&odd), 0, 0);
    child.commit();

    // This commit retains the child's cached attachment. A later valid
    // commit before the parent applies the transaction cannot repair it.
    child.set_buffer_scale(2);
    child.commit();
    let even = client.buffer(4, 4, Format::Xrgb8888, BLUE);
    child.attach(Some(&even), 0, 0);
    child.commit();
    root.surface.commit();
    fixture.exchange(&mut client);
    let error = client
        .protocol_error()
        .expect("invalid synchronized commit");
    assert_eq!(error.object_interface, "wl_surface");
    assert_eq!(error.code, wl_surface::Error::InvalidSize as u32);
}

#[test]
fn req_api_001_a_scale_change_uses_the_most_recent_synchronized_attachment() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&root.surface);
    let odd = client.buffer(3, 4, Format::Xrgb8888, GREEN);
    child.attach(Some(&odd), 0, 0);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.pixel(2, 0), GREEN);

    let even = client.buffer(4, 4, Format::Xrgb8888, BLUE);
    child.attach(Some(&even), 0, 0);
    child.damage_buffer(0, 0, 4, 4);
    child.commit();
    child.set_buffer_scale(2);
    child.commit();
    fixture.sync(&mut client);
    assert_eq!(fixture.pixel(2, 0), GREEN);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + 2 * HZ_60);
    assert_eq!(fixture.pixel(1, 1), BLUE);
    assert_eq!(fixture.pixel(2, 0), RED);
}

#[test]
fn req_api_001_scale_only_commit_resizes_the_attached_buffer() {
    let mut fixture = Fixture::new(config());
    let background = fixture.color();
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    assert_eq!(fixture.pixel(WIDTH / 2, 0), RED);
    root.surface.set_buffer_scale(2);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.pixel(WIDTH / 2 - 1, 0), RED);
    assert_eq!(fixture.pixel(WIDTH / 2, 0), background);

    // A new attachment accompanying a scale change replaces the old one.
    let replacement = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    root.surface.set_buffer_scale(1);
    client.commit(&root, Some(&replacement));
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    assert_eq!(fixture.pixel(1, 1), BLUE);
    assert_eq!(fixture.pixel(2, 0), background);
}

#[test]
fn req_api_001_child_buffer_mapping_waits_for_the_parent_commit() {
    use wayland_client::protocol::wl_output::Transform;

    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&root.surface);
    let buffer = client.buffer(4, 2, Format::Xrgb8888, BLUE);
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.pixel(3, 0), BLUE);

    // The compositor can keep displaying the contents after wl_buffer.destroy.
    buffer.destroy();
    child.set_buffer_scale(2);
    child.set_buffer_transform(Transform::_90);
    child.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    assert_eq!(fixture.pixel(3, 0), BLUE);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 3);
    assert_eq!(fixture.pixel(0, 1), BLUE);
    assert_eq!(fixture.pixel(1, 0), RED);
    assert_eq!(fixture.pixel(0, 2), RED);

    child.set_buffer_transform(Transform::Normal);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 4);
    assert_eq!(fixture.pixel(1, 0), BLUE);
    assert_eq!(fixture.pixel(0, 1), RED);
}

#[test]
fn req_api_001_destroyed_toplevel_leaves_the_output_while_its_surface_lives() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    assert!(client.data.on_output(&window.surface));
    window.toplevel.destroy();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    client.read();
    assert!(!client.data.on_output(&window.surface));
    assert!(client.protocol_error().is_none());
}

#[test]
fn req_layout_004_unmapped_parent_stays_detached_after_remap() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let parent = fixture.map(&mut client, RED);
    let child = client.create_toplevel(Some(&parent));
    fixture.sync(&mut client);

    parent.surface.attach(None, 0, 0);
    parent.surface.commit();
    fixture.sync(&mut client);
    parent.surface.commit();
    fixture.sync(&mut client);
    let red = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, RED);
    client.commit(&parent, Some(&red));
    fixture.sync(&mut client);
    let blue = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, BLUE);
    client.commit(&child, Some(&blue));
    fixture.sync(&mut client);
    fixture.advance_to(START + 2 * HZ_60);
    assert_eq!(fixture.color(), RED);
    fixture.select_workspace(2);
    fixture.advance_to(START + 3 * HZ_60);
    assert_eq!(fixture.color(), BLUE);
}

#[test]
fn req_api_001_subsurface_leaves_and_reenters_as_it_crosses_output_bounds() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, role) = client.create_subsurface(&root.surface);
    let buffer = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);

    // Only the child moves, and the root remains mapped on the output.
    for (x, expected, frame) in [(WIDTH, false, 1), (WIDTH - 1, true, 2)] {
        role.set_position(x, 0);
        root.surface.commit();
        fixture.sync(&mut client);
        fixture.advance_to(START + HZ_60 * frame);
        client.read();
        assert_eq!(client.data.on_output(&child), expected);
        assert!(client.data.on_output(&root.surface));
    }
}

#[test]
fn req_layout_003_setting_an_unmapped_parent_keeps_the_child_independent() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let parent = client.create_window();
    fixture.sync(&mut client);
    let child = client.create_toplevel(Some(&parent));
    fixture.sync(&mut client);
    let initial = client.data.configures.last().unwrap();
    assert_eq!(initial.size, (WIDTH, HEIGHT));
    for edge in [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ] {
        assert!(initial.states.contains(&edge));
    }

    let red = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, RED);
    client.commit(&parent, Some(&red));
    fixture.sync(&mut client);
    let blue = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, BLUE);
    client.commit(&child, Some(&blue));
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.color(), RED);
    fixture.select_workspace(2);
    fixture.advance_to(START + 2 * HZ_60);
    assert_eq!(fixture.color(), BLUE);
}

#[test]
fn req_layout_018_tiled_window_uses_effective_surface_geometry() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let window = client.create_window();
    fixture.sync(&mut client);
    window
        .xdg_surface
        .set_window_geometry(-4, -3, WIDTH + 4, HEIGHT + 3);
    let buffer = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, RED);
    client.commit(&window, Some(&buffer));
    fixture.sync(&mut client);
    assert_eq!(fixture.color(), RED);
}

#[test]
fn req_api_001_window_geometry_must_intersect_the_surface_tree() {
    use wayland_protocols::xdg::shell::client::xdg_surface;

    for (x, y) in [(WIDTH, 0), (0, HEIGHT + 1)] {
        let mut fixture = Fixture::new(config());
        let mut client = fixture.connect();
        let window = fixture.map(&mut client, RED);
        window.xdg_surface.set_window_geometry(x, y, 1, 1);
        window.surface.commit();
        fixture.exchange(&mut client);
        let error = client.protocol_error().expect("empty effective geometry");
        assert_eq!(error.object_interface, "xdg_surface");
        assert_eq!(error.code, xdg_surface::Error::InvalidSize as u32);
    }
}

#[test]
fn req_api_001_desync_child_position_applies_on_its_parent_commit() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, role) = client.create_subsurface(&root.surface);
    root.surface.commit();
    role.set_desync();
    let buffer = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.color(), BLUE);

    role.set_position(WIDTH, 0);
    root.xdg_surface.set_window_geometry(WIDTH, 0, 2, 2);
    root.surface.commit();
    fixture.exchange(&mut client);
    assert!(client.protocol_error().is_none());
    fixture.advance_to(START + HZ_60 * 2);
    assert_eq!(fixture.color(), BLUE);
}

#[test]
fn req_layout_018_desync_child_commit_keeps_the_parent_position_pending() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, role) = client.create_subsurface(&root.surface);
    root.surface.commit();
    role.set_desync();
    let buffer = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    role.set_position(3, 0);
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!((fixture.color(), fixture.pixel(3, 0)), (BLUE, RED));

    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    assert_eq!((fixture.color(), fixture.pixel(3, 0)), (RED, BLUE));
}

#[test]
fn req_api_001_synced_parent_latches_only_its_own_child_position_request() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (parent, _parent_role) = client.create_subsurface(&root.surface);
    let (leaf, role) = client.create_subsurface(&parent);
    role.set_desync();
    let leaf_buffer = client.buffer(1, 1, Format::Xrgb8888, GREEN);
    leaf.attach(Some(&leaf_buffer), 0, 0);
    leaf.commit();
    let parent_buffer = client.buffer(6, 3, Format::Xrgb8888, BLUE);
    parent.attach(Some(&parent_buffer), 0, 0);
    role.set_position(2, 0);
    parent.commit();
    role.set_position(4, 0);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!((fixture.pixel(2, 0), fixture.pixel(4, 0)), (GREEN, BLUE));

    parent.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    assert_eq!((fixture.pixel(2, 0), fixture.pixel(4, 0)), (BLUE, GREEN));
}

#[test]
fn req_api_001_new_desync_child_waits_for_parent_commit() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, role) = client.create_subsurface(&root.surface);
    role.set_desync();
    let buffer = client.buffer(3, 3, Format::Xrgb8888, BLUE);
    child.attach(Some(&buffer), 0, 0);
    client.request_frame(&child);
    child.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    client.read();
    assert_eq!(client.data.frames, [millis(START)]);
    assert!(!client.data.on_output(&child));
    let before_parent = fixture.color();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    client.read();
    assert!(client.data.on_output(&child));
    assert_eq!(client.data.frames.len(), 2);
    assert_eq!((before_parent, fixture.color()), (RED, BLUE));
}

#[test]
fn req_api_001_stacking_changes_wait_for_parent_commit() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (lower, _lower_role) = client.create_subsurface(&root.surface);
    let (upper, upper_role) = client.create_subsurface(&root.surface);
    upper_role.set_desync();
    let green = client.buffer(3, 3, Format::Xrgb8888, GREEN);
    let blue = client.buffer(3, 3, Format::Xrgb8888, BLUE);
    lower.attach(Some(&green), 0, 0);
    lower.commit();
    upper.attach(Some(&blue), 0, 0);
    upper.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.color(), BLUE);

    upper_role.place_below(&lower);
    upper.damage(0, 0, 3, 3);
    upper.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    let before_parent = fixture.color();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 3);
    let after_parent = fixture.color();
    upper_role.place_above(&lower);
    upper.damage(0, 0, 3, 3);
    upper.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 4);
    let before_raise = fixture.color();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 5);
    assert_eq!(
        (before_parent, after_parent, before_raise, fixture.color()),
        (BLUE, GREEN, GREEN, BLUE)
    );
}

#[test]
fn req_layout_018_dialog_bounds_only_include_applied_subsurfaces() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let parent = fixture.map(&mut client, RED);
    let dialog = client.create_toplevel(Some(&parent));
    fixture.sync(&mut client);
    let blue = client.buffer(8, 6, Format::Xrgb8888, BLUE);
    client.commit(&dialog, Some(&blue));
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    let (child, role) = client.create_subsurface(&dialog.surface);
    role.set_desync();
    let green = client.buffer(12, 6, Format::Xrgb8888, GREEN);
    child.attach(Some(&green), 0, 0);
    child.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    // The 8-pixel dialog stays centered at x=28 until it gains the wider child.
    assert_eq!((fixture.pixel(26, 24), fixture.pixel(34, 24)), (RED, BLUE));
    dialog.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 3);
    assert_eq!(
        (fixture.pixel(26, 24), fixture.pixel(34, 24)),
        (GREEN, GREEN)
    );
}

#[test]
fn req_api_001_synced_parent_applies_the_stacking_captured_at_its_commit() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (parent, _parent_role) = client.create_subsurface(&root.surface);
    let (leaf, role) = client.create_subsurface(&parent);
    let green = client.buffer(3, 3, Format::Xrgb8888, GREEN);
    let blue = client.buffer(3, 3, Format::Xrgb8888, BLUE);
    leaf.attach(Some(&blue), 0, 0);
    leaf.commit();
    parent.attach(Some(&green), 0, 0);
    parent.commit();
    role.place_below(&parent);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.color(), BLUE);

    parent.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    assert_eq!(fixture.color(), GREEN);
}

#[test]
fn req_api_001_composed_subsurface_offsets_preserve_visible_coordinates() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    root.xdg_surface.set_window_geometry(0, 0, WIDTH, HEIGHT);
    let (outer, first) = client.create_subsurface(&root.surface);
    let (middle, second) = client.create_subsurface(&outer);
    let (leaf, third) = client.create_subsurface(&middle);
    let green = client.buffer(2, 2, Format::Xrgb8888, GREEN);
    let blue = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    // The middle surface lies beyond i32::MAX, but the leaf is back at x=40.
    first.set_position(i32::MAX - 32, 0);
    second.set_position(64, 0);
    third.set_position(-(i32::MAX - 8), 0);
    leaf.attach(Some(&blue), 0, 0);
    leaf.commit();
    middle.attach(Some(&green), 0, 0);
    middle.commit();
    outer.attach(Some(&green), 0, 0);
    outer.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!((fixture.pixel(8, 0), fixture.pixel(40, 0)), (RED, BLUE));
}

#[test]
fn req_api_001_recreated_subsurface_waits_for_a_fresh_parent_commit() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, first_role) = client.create_subsurface(&root.surface);
    let blue = client.buffer(3, 3, Format::Xrgb8888, BLUE);
    child.attach(Some(&blue), 0, 0);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.color(), BLUE);

    first_role.destroy();
    let next_role = client.subsurface_role(&child, &root.surface);
    next_role.set_desync();
    child.attach(Some(&blue), 0, 0);
    child.damage(0, 0, 3, 3);
    child.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    assert_eq!(fixture.color(), RED);

    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 3);
    assert_eq!(fixture.color(), BLUE);
}

#[test]
fn req_layout_018_explicit_geometry_is_reclamped_only_on_a_new_request() {
    let mut fixture = Fixture::new(config());
    let background = fixture.color();
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, role) = client.create_subsurface(&root.surface);
    role.set_position(-2, 0);
    let buffer = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    root.xdg_surface
        .set_window_geometry(-2, 0, WIDTH + 2, HEIGHT);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.color(), BLUE);

    child.attach(None, 0, 0);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    assert_eq!(fixture.color(), background);

    // Repeating the same raw rectangle is a fresh geometry request.
    root.xdg_surface
        .set_window_geometry(-2, 0, WIDTH + 2, HEIGHT);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 3);
    assert_eq!(fixture.color(), RED);
}

#[test]
fn req_proto_004_layout_configures_wait_for_the_client_to_acknowledge() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let _window = fixture.map(&mut client, RED);
    fixture.sync(&mut client);
    let before = client.data.configures.len();

    // Seat input changes focus repeatedly before the client can answer.
    for _ in 0..17 {
        fixture.select_workspace(2);
        fixture.select_workspace(1);
    }
    fixture.select_workspace(2);
    fixture.exchange(&mut client);
    assert!(client.protocol_error().is_none());
    assert_eq!(client.data.configures.len(), before + 32);
    assert!(client.data.configures.last().unwrap().activated());

    // The acknowledgements release a slot for the final, unfocused state.
    fixture.sync(&mut client);
    assert_eq!(client.data.configures.len(), before + 33);
    assert!(!client.data.configures.last().unwrap().activated());
}

#[test]
fn req_layout_004_dialog_chooses_its_size_and_is_centered_over_its_parent() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let parent = fixture.map(&mut client, RED);
    let dialog = client.create_toplevel(Some(&parent));
    fixture.sync(&mut client);
    assert_eq!(client.data.configures.last().unwrap().size, (0, 0));

    let buffer = client.buffer(8, 6, Format::Xrgb8888, BLUE);
    client.commit(&dialog, Some(&buffer));
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);

    let pixels = fixture.compositor.pixels().unwrap();
    for (index, bytes) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let width = usize::try_from(WIDTH).unwrap();
        let (x, y) = (index % width, index / width);
        let inside = (28..36).contains(&x) && (21..27).contains(&y);
        let expected = if inside { BLUE } else { RED };
        assert_eq!(u32::from_ne_bytes(*bytes) | 0xff00_0000, expected);
    }
}

#[test]
fn req_api_001_mode_requests_follow_the_initial_configure_handshake() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let window = client.create_role(None);
    window.toplevel.set_maximized();
    window.toplevel.set_fullscreen(None);
    fixture.sync(&mut client);
    assert_eq!(client.data.configures.len(), 0);
    window.surface.commit();
    fixture.sync(&mut client);
    assert_eq!(client.data.configures.len(), 1);
    assert_eq!(client.data.configures[0].size, (WIDTH, HEIGHT));
}

#[test]
fn req_api_001_unsetting_toplevel_modes_always_answers_with_layout_state() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let previous = client.data.configures.len();
    window.toplevel.unset_fullscreen();
    fixture.sync(&mut client);
    assert_eq!(client.data.configures.len(), previous + 1);
    window.toplevel.unset_maximized();
    fixture.sync(&mut client);
    assert_eq!(client.data.configures.len(), previous + 2);
    for configure in &client.data.configures[previous..] {
        assert_eq!(configure.size, (WIDTH, HEIGHT));
        assert!(configure.activated());
        assert!(!configure.states.contains(&xdg_toplevel::State::Fullscreen));
        assert!(!configure.states.contains(&xdg_toplevel::State::Maximized));
    }
}

#[test]
fn req_layout_004_configure_uses_a_parent_changed_before_mapping() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let parent = fixture.map(&mut client, RED);
    let child = client.create_window();
    fixture.sync(&mut client);
    assert_eq!(client.data.configures.last().unwrap().size, (WIDTH, HEIGHT));

    child.toplevel.set_parent(Some(&parent.toplevel));
    child.toplevel.set_maximized();
    fixture.sync(&mut client);
    let dialog = client.data.configures.last().unwrap();
    assert_eq!(dialog.size, (0, 0));
    assert!(!dialog.states.contains(&xdg_toplevel::State::TiledLeft));

    child.toplevel.set_parent(None);
    child.toplevel.set_maximized();
    fixture.sync(&mut client);
    let tile = client.data.configures.last().unwrap();
    assert_eq!(tile.size, (WIDTH, HEIGHT));
    assert!(tile.states.contains(&xdg_toplevel::State::TiledLeft));
}

#[test]
fn req_layout_004_mapped_toplevel_follows_and_leaves_its_new_parent() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let parent = fixture.map(&mut client, RED);
    let child = fixture.map(&mut client, BLUE);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.color(), RED);

    child.toplevel.set_parent(Some(&parent.toplevel));
    fixture.sync(&mut client);
    fixture.advance_to(START + 2 * HZ_60);
    assert_eq!(fixture.color(), BLUE);
    assert_eq!(client.data.configures.last().unwrap().size, (0, 0));

    child.toplevel.set_parent(None);
    fixture.sync(&mut client);
    fixture.advance_to(START + 3 * HZ_60);
    assert_eq!(fixture.color(), RED);
    assert_eq!(client.data.configures.last().unwrap().size, (WIDTH, HEIGHT));
    fixture.select_workspace(2);
    fixture.advance_to(START + 4 * HZ_60);
    assert_eq!(fixture.color(), BLUE);
}

/// A client that commits a new buffer on every frame callback. The headless
/// backend completes a flip at once, so the pacing is the reducer's alone.
fn presents_one_interval_apart(refresh_mhz: i32, interval: Duration) {
    let mut fixture = Fixture::new(Config {
        refresh_mhz,
        ..config()
    });
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let buffers = [
        client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, GREEN),
        client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, BLUE),
    ];

    for frame in 1..20_u32 {
        let expected = START + interval * frame;
        // The callback of the previous frame is already here, although its
        // flip is not: the buffer was latched when the frame was submitted.
        assert_eq!(client.data.frames.len(), usize::try_from(frame).unwrap());
        client.commit(&window, Some(&buffers[usize::try_from(frame % 2).unwrap()]));
        fixture.sync(&mut client);
        assert_eq!(client.data.presented.len(), usize::try_from(frame).unwrap());
        assert_eq!(fixture.compositor.next_deadline(), Some(expected));

        fixture.advance_to(expected);
        client.read();
        assert_eq!(
            client.data.presented.last(),
            Some(&Presented {
                time: expected,
                refresh: interval,
                // Pixman has no vertical retrace counter.
                sequence: 0,
                flags: 0,
            })
        );
        assert_eq!(
            client.data.frames.last(),
            Some(&millis(expected.saturating_sub(interval)))
        );
    }

    assert_eq!(client.data.presented[0].time, START);
    assert_eq!(client.data.discarded, 0);
    // A quiet client leaves nothing to wake up for.
    fixture.advance_to(START + Duration::from_secs(10));
    assert_eq!(fixture.compositor.next_deadline(), None);
    client.read();
    assert_eq!(client.data.presented.len(), 20);
}

#[test]
fn req_perf_015_headless_feedback_uses_the_clock_after_the_draw() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let start = START + Duration::from_secs(1);
    fixture.advance_to(start);
    let finished = start + Duration::from_millis(7);
    let buffer = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, BLUE);
    client.commit(&window, Some(&buffer));
    client.flush();

    let mut clock = [start].into_iter();
    fixture
        .compositor
        .dispatch_timeout(|| clock.next().unwrap_or(finished))
        .unwrap();
    client.read();
    let feedback = client.data.presented.last().unwrap();
    assert_eq!(feedback.time, finished);
    assert_eq!(feedback.sequence, 0);
}

/// REQ-API-001, REQ-PERF-015: `wl_output` uses mHz, presentation uses `u32` nanoseconds.
#[test]
fn req_api_001_refresh_is_representable_in_each_wire_protocol() {
    for (refresh_mhz, mode_mhz, feedback_ns) in [
        (i32::MIN, 0, 0),
        (-1, 0, 0),
        (0, 0, 0),
        (232, 232, 0), // The 4.31 s interval exceeds u32::MAX nanoseconds.
        (233, 233, 4_291_845_494),
    ] {
        let mut fixture = Fixture::new(Config {
            refresh_mhz,
            ..config()
        });
        let mut client = fixture.connect();
        assert_eq!(client.data.mode, Some((WIDTH, HEIGHT, mode_mhz)));

        let _window = fixture.map(&mut client, RED);
        fixture.advance_to(START + Duration::from_secs(5));
        client.read();
        assert_eq!(
            client.data.presented.last().map(|p| p.refresh),
            Some(Duration::from_nanos(feedback_ns)),
            "presentation interval for {refresh_mhz} mHz"
        );
    }
}

#[test]
fn req_perf_015_replacing_a_buffer_discards_its_feedback_without_a_new_request() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let first = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, GREEN);
    let replacement = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, BLUE);
    client.commit(&root, Some(&first));
    root.surface.attach(Some(&replacement), 0, 0);
    root.surface.damage_buffer(0, 0, WIDTH, HEIGHT);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    client.read();
    assert_eq!(fixture.color(), BLUE);
    assert_eq!(client.data.presented.len(), 1);
    assert_eq!(client.data.discarded, 1);
}

#[test]
fn req_perf_015_only_superseded_child_commits_lose_their_feedback() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&root.surface);
    let first = client.buffer(2, 2, Format::Xrgb8888, GREEN);
    let replacement = client.buffer(2, 2, Format::Xrgb8888, BLUE);

    child.attach(Some(&first), 0, 0);
    client.request_presentation(&child);
    child.commit();
    child.attach(Some(&replacement), 0, 0);
    child.damage_buffer(0, 0, 2, 2);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    client.read();
    assert_eq!(fixture.color(), BLUE);
    assert_eq!(client.data.presented.len(), 1);
    assert_eq!(client.data.discarded, 1);

    child.attach(Some(&first), 0, 0);
    child.damage_buffer(0, 0, 2, 2);
    client.request_presentation(&child);
    child.commit();
    root.surface.commit();
    // No new child commit. Merging its state again must keep its feedback.
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    client.read();
    assert_eq!(fixture.color(), GREEN);
    assert_eq!(client.data.presented.len(), 2);
    assert_eq!(client.data.discarded, 1);
}

#[test]
fn req_perf_015_feedback_for_the_next_child_commit_stays_pending() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&root.surface);
    let first = client.buffer(2, 2, Format::Xrgb8888, GREEN);
    let second = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    child.attach(Some(&first), 0, 0);
    let committed = client.request_presentation(&child);
    child.commit();
    let pending = client.request_presentation(&child);
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    client.read();
    assert_eq!(fixture.color(), GREEN);
    assert_eq!(client.data.last_presented, Some(committed));
    assert_eq!(client.data.discarded, 0);

    child.attach(Some(&second), 0, 0);
    child.damage_buffer(0, 0, 2, 2);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + 2 * HZ_60);
    client.read();
    assert_eq!(fixture.color(), BLUE);
    assert_eq!(client.data.last_presented, Some(pending));
    assert_eq!(client.data.discarded, 0);
}

#[test]
fn req_perf_015_feedback_refers_to_the_committed_child_buffer_that_was_drawn() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&root.surface);
    let first = client.buffer(4, 4, Format::Xrgb8888, GREEN);
    let second = client.buffer(4, 4, Format::Xrgb8888, BLUE);
    child.attach(Some(&first), 0, 0);
    let old_feedback = client.request_presentation(&child);
    child.commit();
    child.attach(Some(&second), 0, 0);
    child.damage_buffer(0, 0, 4, 4);
    child.set_buffer_scale(2);
    let new_feedback = client.request_presentation(&child);
    child.commit();
    fixture.sync(&mut client);
    assert_eq!(fixture.color(), RED);
    fixture.advance_to(START + HZ_60);
    root.surface.commit();
    fixture.sync(&mut client);
    assert_eq!(fixture.pixel(1, 1), BLUE);
    assert_eq!(fixture.pixel(2, 0), RED);
    assert_eq!(client.data.discarded, 1);
    assert_eq!(client.data.last_discarded, Some(old_feedback));
    assert_eq!(client.data.presented.len(), 2);
    assert_eq!(client.data.last_presented, Some(new_feedback));
    assert_eq!(client.data.presented[1].time, START + HZ_60);
}

#[test]
fn req_perf_015_feedback_carries_the_time_of_each_flip_at_60_hz() {
    presents_one_interval_apart(60_000, HZ_60);
}

#[test]
fn req_perf_012_headless_frames_are_one_interval_apart_at_180_hz() {
    presents_one_interval_apart(180_000, HZ_180);
}

#[test]
fn req_perf_012_time_spent_dispatching_counts_towards_the_frame_deadline() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let buffer = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, BLUE);
    client.commit(&window, Some(&buffer));
    client.flush();

    let draw_cost = Duration::from_millis(5);
    // The same clock supplies render completion and the subsequent poll calculation.
    let mut times = [START, START + draw_cost, START + draw_cost].into_iter();
    let wait = fixture
        .compositor
        .dispatch_timeout(|| times.next().unwrap())
        .unwrap();
    assert_eq!(wait, HZ_60.checked_sub(draw_cost));

    let mut times = [START + draw_cost, START + HZ_60].into_iter();
    let wait = fixture
        .compositor
        .dispatch_timeout(|| times.next().unwrap())
        .unwrap();
    assert_eq!(wait, Some(Duration::ZERO));
}

#[test]
fn req_proto_004_subsurface_roles_have_a_per_client_budget() {
    use wayland_client::protocol::wl_display;

    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = client.create_window();
    let mut roles: Vec<_> = (0..64)
        .map(|_| client.create_subsurface(&root.surface))
        .collect();
    fixture.sync(&mut client);

    // The wl_surface can disappear first. Destroying the role frees its slot.
    let (surface, role) = roles.pop().unwrap();
    surface.destroy();
    role.destroy();
    let _last = client.create_subsurface(&root.surface);
    fixture.sync(&mut client);
    let mut independent = fixture.connect();
    let window = independent.create_window();
    let _child = independent.create_subsurface(&window.surface);
    fixture.sync(&mut independent);

    let _extra = client.create_subsurface(&root.surface);
    fixture.exchange(&mut client);
    let error = client
        .protocol_error()
        .expect("all subsurface slots are occupied");
    assert_eq!(error.object_interface, "wl_display");
    assert_eq!(error.code, wl_display::Error::NoMemory as u32);
    fixture.sync(&mut independent);
}

#[test]
fn req_api_001_destroyed_subsurface_reveals_the_parent_without_a_commit() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&root.surface);
    let buffer = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.color(), BLUE);
    assert_eq!(fixture.compositor.next_deadline(), None);

    child.destroy();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60 * 2);
    assert_eq!(fixture.color(), RED);
}

#[test]
fn req_api_001_destroying_only_the_subsurface_role_retires_its_tree() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (child, role) = client.create_subsurface(&root.surface);
    let (leaf, _leaf_role) = client.create_subsurface(&child);
    let buffer = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    leaf.attach(Some(&buffer), 0, 0);
    leaf.commit();
    child.attach(Some(&buffer), 0, 0);
    child.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + HZ_60);
    client.read();
    assert_eq!(fixture.color(), BLUE);
    assert!(client.data.on_output(&child));
    assert!(client.data.on_output(&leaf));
    assert_eq!(fixture.compositor.next_deadline(), None);

    role.destroy();
    fixture.sync(&mut client);
    fixture.advance_to(START + 2 * HZ_60);
    client.read();
    assert_eq!(fixture.color(), RED);
    assert!(!client.data.on_output(&child));
    assert!(!client.data.on_output(&leaf));
    assert!(client.data.on_output(&root.surface));
}

#[test]
fn req_perf_014_frame_below_unmapped_subsurface_does_not_keep_output_awake() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let root = fixture.map(&mut client, RED);
    let (parent, _parent_role) = client.create_subsurface(&root.surface);
    let (child, _child_role) = client.create_subsurface(&parent);
    let buffer = client.buffer(2, 2, Format::Xrgb8888, BLUE);
    child.attach(Some(&buffer), 0, 0);
    client.request_frame(&child);
    child.commit();
    parent.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    fixture.advance_to(START + Duration::from_secs(2));
    client.read();
    assert_eq!(client.data.frames, [millis(START)]);
    assert_eq!(fixture.compositor.next_deadline(), None);

    parent.attach(Some(&buffer), 0, 0);
    parent.commit();
    root.surface.commit();
    fixture.sync(&mut client);
    assert_eq!(client.data.frames, [millis(START), millis(fixture.now)]);
}

#[test]
fn req_perf_014_commit_without_damage_waits_for_the_next_refresh_cycle() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    assert_eq!(client.data.frames, [millis(START)]);

    let commit_time = START + Duration::from_millis(1);
    fixture.advance_to(commit_time);
    for _ in 0..3 {
        client.commit(&window, None);
        fixture.sync(&mut client);
    }
    assert_eq!(client.data.frames.len(), 1, "no callback within the cycle");
    assert_eq!(
        fixture.compositor.next_deadline(),
        Some(commit_time + HZ_60)
    );

    fixture.advance_to(commit_time + HZ_60);
    client.read();
    // All three callbacks come together: they belong to one surface.
    let cycle_end = millis(commit_time + HZ_60);
    assert_eq!(
        client.data.frames,
        [millis(START), cycle_end, cycle_end, cycle_end]
    );
    // Nothing new was shown, so nothing more was presented. Each commit
    // replaced the feedback request of the one before; the last one waits
    // for a frame that shows it.
    assert_eq!(client.data.presented.len(), 1);
    assert_eq!(client.data.discarded, 2);
}

#[test]
fn req_perf_014_covered_client_gets_frame_callbacks_about_a_second_apart() {
    let mut fixture = Fixture::new(config());
    let mut below = fixture.connect();
    let window = fixture.map(&mut below, RED);
    let mut above = fixture.connect();
    fixture.map(&mut above, BLUE);
    fixture.select_workspace(2);
    fixture.advance_to(START + HZ_60);
    assert_eq!(fixture.color(), BLUE);

    // Covered, the client commits again whenever it gets a frame callback.
    let buffer = below.buffer(WIDTH, HEIGHT, Format::Xrgb8888, GREEN);
    for round in 1..=3_usize {
        below.commit(&window, Some(&buffer));
        fixture.sync(&mut below);
        fixture.advance_to(fixture.now + Duration::from_millis(999));
        below.read();
        assert_eq!(
            below.data.frames.len(),
            round,
            "a callback within the second"
        );
        fixture.advance_to(fixture.now + Duration::from_millis(1));
        below.read();
        assert_eq!(
            below.data.frames.len(),
            round + 1,
            "no callback after a second"
        );
    }
    assert_eq!(fixture.color(), BLUE, "the covered buffer was drawn");

    let frames = &below.data.frames;
    assert_eq!(frames[2] - frames[1], 1000, "{frames:?}");
    assert_eq!(frames[3] - frames[2], 1000, "{frames:?}");
    // What was never on screen is not reported as presented: a covered
    // commit is discarded when the next one replaces it.
    assert_eq!(below.data.presented.len(), 1);
    assert_eq!(below.data.discarded, 2);
    fixture.advance_to(fixture.now + Duration::from_secs(10));
    assert_eq!(fixture.compositor.next_deadline(), None);
}

#[test]
fn req_input_002_keys_reach_only_the_focused_client() {
    let mut fixture = Fixture::new(config());
    let mut first = fixture.connect();
    fixture.map(&mut first, RED);
    let mut second = fixture.connect();
    let window = second.create_window();
    fixture.sync(&mut second);
    fixture.sync(&mut first);
    assert_eq!(first.data.keys, [Key::Keymap, Key::Enter]);
    assert_eq!(second.data.keys, [Key::Keymap]);

    let buffer = second.buffer(WIDTH, HEIGHT, Format::Xrgb8888, BLUE);
    second.commit(&window, Some(&buffer));
    fixture.sync(&mut second);
    fixture.sync(&mut first);

    assert_eq!(first.data.keys, [Key::Keymap, Key::Enter]);
    assert_eq!(second.data.keys, [Key::Keymap]);
    fixture.select_workspace(2);
    fixture.sync(&mut first);
    fixture.sync(&mut second);
    assert!(first.data.keys.contains(&Key::Leave));
    assert!(second.data.keys.contains(&Key::Enter));
    assert!(!first.data.configures.last().unwrap().activated());
    assert!(second.data.configures.last().unwrap().activated());
    let first_keys = first.data.keys.len();
    let second_keys = second.data.keys.len();

    // XKB keycode 38 is the evdev key 30 that clients see.
    let time = fixture.now + Duration::from_millis(7);
    // XKB values below the evdev offset cannot be sent as wl_keyboard keys.
    fixture.compositor.key(7, true, time);
    fixture.compositor.key(7, false, time);
    fixture.compositor.key(38, true, time);
    fixture.compositor.key(38, false, time);
    fixture.sync(&mut first);
    fixture.sync(&mut second);
    let key = |pressed| Key::Press {
        key: 30,
        pressed,
        time: millis(time),
    };
    assert_eq!(second.data.keys[second_keys..], [key(true), key(false)]);
    assert_eq!(first.data.keys.len(), first_keys);
}

#[test]
fn req_ux_002_alt_tab_commits_workspace_and_focus_without_forwarding_the_tab() {
    const LEFT_ALT: u32 = 64;
    const RIGHT_ALT: u32 = 108;
    const TAB: u32 = 23;
    let mut fixture = Fixture::new(config());
    let mut first = fixture.connect();
    let first_window = fixture.map(&mut first, RED);
    let mut second = fixture.connect();
    let second_window = fixture.map(&mut second, BLUE);
    fixture.select_workspace(2);
    fixture.advance_to(START + HZ_60);
    fixture.sync(&mut first);
    fixture.sync(&mut second);
    first.data.keys.clear();
    first.data.depressed_modifiers_seen = None;
    second.data.keys.clear();
    assert_eq!(fixture.color(), BLUE);

    fixture.compositor.key(LEFT_ALT, true, fixture.now);
    fixture.compositor.key(RIGHT_ALT, true, fixture.now);
    fixture.compositor.key(TAB, true, fixture.now);
    fixture.compositor.key(LEFT_ALT, false, fixture.now);
    fixture.sync(&mut first);
    fixture.sync(&mut second);
    assert_eq!(first.data.keys, []);
    assert!(second.data.configures.last().unwrap().activated());
    assert_eq!(fixture.color(), BLUE);

    // Confirm with Tab still held: it must not appear in the new focus enter
    // or be forwarded as a release to the newly focused window.
    fixture.compositor.key(RIGHT_ALT, false, fixture.now);
    fixture.compositor.key(TAB, false, fixture.now);
    fixture.advance_to(START + 2 * HZ_60);
    fixture.sync(&mut first);
    fixture.sync(&mut second);
    assert_eq!(fixture.color(), RED);
    assert!(first.data.on_output(&first_window.surface));
    assert!(!second.data.on_output(&second_window.surface));
    assert!(first.data.configures.last().unwrap().activated());
    assert!(!second.data.configures.last().unwrap().activated());
    assert_eq!(first.data.keys, [Key::Enter]);
    assert_eq!(first.data.last_enter_keys.as_deref(), Some([].as_slice()));
    assert_eq!(first.data.depressed_modifiers_seen, Some(0));
    let key = |code, pressed| Key::Press {
        key: code - 8,
        pressed,
        time: millis(START + HZ_60),
    };
    assert_eq!(
        second.data.keys,
        [
            key(LEFT_ALT, true),
            key(RIGHT_ALT, true),
            key(LEFT_ALT, false),
            key(RIGHT_ALT, false),
            Key::Leave,
        ],
    );
}

#[test]
fn req_ux_002_shift_reverses_and_escape_cancels_the_pending_switch() {
    const ALT: u32 = 64;
    const SHIFT: u32 = 50;
    const TAB: u32 = 23;
    const ESCAPE: u32 = 9;
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    fixture.map(&mut client, RED);
    fixture.map(&mut client, GREEN);
    fixture.select_workspace(2);
    fixture.map(&mut client, BLUE);
    fixture.select_workspace(3);
    fixture.advance_to(START + HZ_60);
    fixture.sync(&mut client);
    client.data.keys.clear();
    assert_eq!(fixture.color(), BLUE);

    for (key, pressed) in [
        (ALT, true),
        (TAB, true),
        (ESCAPE, true),
        (ESCAPE, false),
        (TAB, false),
        (ALT, false),
    ] {
        fixture.compositor.key(key, pressed, fixture.now);
    }
    fixture.advance_to(START + 2 * HZ_60);
    fixture.sync(&mut client);
    assert_eq!(fixture.color(), BLUE);
    let alt = |pressed| Key::Press {
        key: ALT - 8,
        pressed,
        time: millis(START + HZ_60),
    };
    assert_eq!(client.data.keys, [alt(true), alt(false)]);

    // MRU order is blue, green, red. Backwards wraps to red.
    for (key, pressed) in [
        (ALT, true),
        (SHIFT, true),
        (TAB, true),
        (TAB, false),
        (ALT, false),
    ] {
        fixture.compositor.key(key, pressed, fixture.now);
    }
    fixture.advance_to(START + 3 * HZ_60);
    assert_eq!(fixture.color(), BLUE, "Shift is still held");
    fixture.compositor.key(SHIFT, false, fixture.now);
    fixture.advance_to(START + 4 * HZ_60);
    assert_eq!(fixture.color(), RED);
}

#[test]
fn req_ux_003_alt_grave_switches_only_within_the_app_and_shift_reverses() {
    const ALT: u32 = 64;
    const SHIFT: u32 = 50;
    const GRAVE: u32 = 49;
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    for (workspace, color, app) in [
        (1, RED, "editor"),
        (2, GREEN, "editor"),
        (3, YELLOW, "browser"),
        (4, BLUE, "editor"),
    ] {
        let window = fixture.map(&mut client, color);
        window.toplevel.set_app_id(app.to_owned());
        fixture.sync(&mut client);
        fixture.select_workspace(workspace);
    }
    fixture.advance_to(START + HZ_60);
    fixture.sync(&mut client);
    client.data.keys.clear();
    assert_eq!(fixture.color(), BLUE);

    for (key, pressed) in [(ALT, true), (GRAVE, true), (ALT, false), (GRAVE, false)] {
        fixture.compositor.key(key, pressed, fixture.now);
    }
    fixture.advance_to(START + 2 * HZ_60);
    assert_eq!(fixture.color(), GREEN, "the more recent browser is skipped");

    fixture.select_workspace(4);
    fixture.advance_to(START + 3 * HZ_60);
    assert_eq!(fixture.color(), BLUE);
    for (key, pressed) in [
        (ALT, true),
        (SHIFT, true),
        (GRAVE, true),
        (GRAVE, false),
        (ALT, false),
    ] {
        fixture.compositor.key(key, pressed, fixture.now);
    }
    fixture.advance_to(START + 4 * HZ_60);
    assert_eq!(fixture.color(), BLUE, "Shift is still held");
    fixture.compositor.key(SHIFT, false, fixture.now);
    fixture.advance_to(START + 5 * HZ_60);
    fixture.sync(&mut client);
    assert_eq!(fixture.color(), RED, "reverse wraps to the oldest editor");
    assert!(!client.data.keys.iter().any(|event| matches!(
        event,
        Key::Press { key, .. } if *key == GRAVE - 8
    )));
}

#[test]
fn req_ux_002_mru_commits_ordinary_key_use_or_settled_focus() {
    const A: u32 = 38;
    const ALT: u32 = 64;
    const TAB: u32 = 23;
    for (ordinary_press, dwell_ms, expected) in
        [(false, 749, GREEN), (false, 750, RED), (true, 0, RED)]
    {
        let mut fixture = Fixture::new(config());
        let mut client = fixture.connect();
        fixture.map(&mut client, RED);
        fixture.map(&mut client, GREEN);
        fixture.select_workspace(2);
        fixture.map(&mut client, BLUE);
        fixture.select_workspace(3);

        // The initial order is blue, green, red. Revisit red: only typing
        // to it or dwelling long enough should put it ahead of green.
        fixture.select_workspace(1);
        if ordinary_press {
            fixture.compositor.key(A, true, fixture.now);
            fixture.compositor.key(A, false, fixture.now);
        }
        // No dispatch is needed between focus changes: the compositor is
        // free to remain idle when there is no visible work.
        fixture.now += Duration::from_millis(dwell_ms);
        fixture.select_workspace(3);
        for (key, pressed) in [(ALT, true), (TAB, true), (TAB, false), (ALT, false)] {
            fixture.compositor.key(key, pressed, fixture.now);
        }
        fixture.advance_to(fixture.now + HZ_60);
        assert_eq!(
            fixture.color(),
            expected,
            "ordinary press: {ordinary_press}, dwell: {dwell_ms} ms"
        );
    }
}

#[test]
fn req_ux_002_enter_and_space_confirm_without_waiting_for_alt_release() {
    const ALT: u32 = 64;
    const TAB: u32 = 23;
    for confirm in [36, 65] {
        let mut fixture = Fixture::new(config());
        let mut first = fixture.connect();
        fixture.map(&mut first, RED);
        let mut second = fixture.connect();
        fixture.map(&mut second, BLUE);
        fixture.compositor.key(ALT, true, fixture.now);
        fixture.compositor.key(TAB, true, fixture.now);
        fixture.compositor.key(TAB, false, fixture.now);
        fixture.compositor.key(confirm, true, fixture.now);
        fixture.advance_to(START + HZ_60);
        fixture.sync(&mut first);
        fixture.sync(&mut second);
        assert_eq!(fixture.color(), BLUE);
        assert_eq!(second.data.keys, [Key::Keymap, Key::Enter]);
        let evdev_alt = (ALT - 8).to_ne_bytes();
        assert_eq!(
            second.data.last_enter_keys.as_deref(),
            Some(evdev_alt.as_slice())
        );

        assert_ne!(second.data.depressed_modifiers_seen.take().unwrap(), 0);
        fixture.compositor.key(confirm, false, fixture.now);
        fixture.compositor.key(ALT, false, fixture.now);
        fixture.sync(&mut second);
        assert_eq!(second.data.depressed_modifiers_seen, Some(0));
        assert_eq!(
            second.data.keys[2..],
            [Key::Press {
                key: ALT - 8,
                pressed: false,
                time: millis(START + HZ_60),
            }]
        );
    }
}

#[test]
fn req_api_011_client_that_disconnects_mid_frame_leaves_the_rest_running() {
    let mut fixture = Fixture::new(config());
    let mut stays = fixture.connect();
    let window = fixture.map(&mut stays, RED);
    let mut leaves = fixture.connect();
    let leaving = fixture.map(&mut leaves, BLUE);
    fixture.select_workspace(2);
    fixture.advance_to(START + HZ_60);

    // A frame of the leaving client is submitted and its flip is pending.
    let buffer = leaves.buffer(WIDTH, HEIGHT, Format::Xrgb8888, GREEN);
    leaves.commit(&leaving, Some(&buffer));
    fixture.sync(&mut leaves);
    assert_eq!(fixture.color(), GREEN);
    let flip = START + 2 * HZ_60;
    assert_eq!(fixture.compositor.next_deadline(), Some(flip));
    drop(leaves);

    // The compositor notices before the flip, then completes it for nobody.
    fixture.advance_to(START + HZ_60 + Duration::from_millis(1));
    fixture.select_workspace(1);
    fixture.advance_to(flip);
    assert_eq!(fixture.color(), RED);
    fixture.sync(&mut stays);
    assert!(stays.data.configures.last().unwrap().activated());
    assert!(stays.data.keys.contains(&Key::Enter));

    // The client that stayed is paced and reported as before.
    fixture.advance_to(flip + HZ_60);
    let buffer = stays.buffer(WIDTH, HEIGHT, Format::Xrgb8888, YELLOW);
    stays.commit(&window, Some(&buffer));
    fixture.sync(&mut stays);
    fixture.advance_to(flip + 2 * HZ_60);
    stays.read();
    assert_eq!(fixture.color(), YELLOW);
    assert_eq!(stays.data.presented.last().unwrap().time, flip + 2 * HZ_60);
    assert!(stays.protocol_error().is_none());
}

#[test]
fn req_api_001_attached_buffer_dimensions_are_multiples_of_the_pending_scale() {
    use wayland_client::protocol::wl_surface;

    let mut fixture = Fixture::new(config());
    for (width, height) in [(3, 4), (4, 3), (4, 4)] {
        let mut client = fixture.connect();
        let window = client.create_window();
        fixture.sync(&mut client);
        window.surface.set_buffer_scale(2);
        let buffer = client.buffer(width, height, Format::Xrgb8888, RED);
        client.commit(&window, Some(&buffer));
        fixture.exchange(&mut client);
        if (width, height) == (4, 4) {
            assert!(client.protocol_error().is_none());
            assert_eq!(fixture.color(), RED);
        } else {
            let error = client.protocol_error().unwrap();
            assert_eq!(error.object_interface, "wl_surface");
            assert_eq!(error.code, wl_surface::Error::InvalidSize as u32);
        }
    }
}

#[test]
fn req_api_010_buffer_above_the_limit_is_refused() {
    let mut fixture = Fixture::new(config());
    // Exactly at the limit: accepted.
    let mut modest = fixture.connect();
    let window = fixture.map(&mut modest, RED);
    assert!(modest.protocol_error().is_none());
    assert_eq!(fixture.color(), RED);

    for (width, height) in [(WIDTH + 1, HEIGHT), (WIDTH, HEIGHT + 1)] {
        let mut greedy = fixture.connect();
        let oversized = greedy.create_window();
        fixture.sync(&mut greedy);
        let buffer = greedy.buffer(width, height, Format::Xrgb8888, BLUE);
        greedy.commit(&oversized, Some(&buffer));
        fixture.exchange(&mut greedy);

        let error = greedy.protocol_error().unwrap();
        assert_eq!(error.object_interface, "wl_surface");
        // wl_surface.error.invalid_size
        assert_eq!(error.code, 2);
        fixture.advance_to(fixture.now + HZ_60);
        assert_eq!(fixture.color(), RED, "the refused buffer was drawn");
    }

    // The client within the limit is not disturbed.
    let buffer = modest.buffer(WIDTH, HEIGHT, Format::Xrgb8888, YELLOW);
    modest.commit(&window, Some(&buffer));
    fixture.sync(&mut modest);
    assert_eq!(fixture.color(), YELLOW);
    assert!(modest.data.configures.last().unwrap().activated());
    assert!(modest.protocol_error().is_none());
}

#[test]
fn req_api_010_oversized_replacement_of_a_visible_buffer_never_reaches_the_output() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, GREEN);
    assert_eq!(fixture.color(), GREEN);

    let oversized = client.buffer(WIDTH + 1, HEIGHT, Format::Xrgb8888, BLUE);
    client.commit(&window, Some(&oversized));
    fixture.exchange(&mut client);
    let error = client.protocol_error().unwrap();
    assert_eq!(error.object_interface, "wl_surface");
    assert_eq!(
        error.code,
        wayland_client::protocol::wl_surface::Error::InvalidSize as u32
    );
    assert_ne!(fixture.color(), BLUE);
    fixture.advance_to(fixture.now + HZ_60);
    assert_ne!(fixture.color(), BLUE);
}

#[test]
fn req_layout_006_workspace_selection_changes_the_visible_client_and_focus() {
    let mut fixture = Fixture::new(config());
    let mut first = fixture.connect();
    let mut second = fixture.connect();
    let red = fixture.map(&mut first, RED);
    let blue = fixture.map(&mut second, BLUE);
    fixture.advance_to(START + HZ_60);
    first.read();
    second.read();

    assert_eq!(fixture.color(), RED);
    assert!(first.data.on_output(&red.surface));
    assert!(!second.data.on_output(&blue.surface));
    assert!(first.data.configures.last().unwrap().activated());
    assert!(!second.data.configures.last().unwrap().activated());
    assert_eq!(second.data.keys, [Key::Keymap]);
    assert_eq!(second.data.presented, []);

    // XKB keycodes for Left Super and the number 2. Release Super first to
    // exercise suppression of the matching number key release.
    fixture.select_workspace(2);
    fixture.advance_to(START + 2 * HZ_60);
    first.read();
    second.read();

    assert_eq!(fixture.color(), BLUE);
    assert!(!first.data.on_output(&red.surface));
    assert!(second.data.on_output(&blue.surface));
    assert!(!first.data.configures.last().unwrap().activated());
    assert!(second.data.configures.last().unwrap().activated());
    assert!(first.data.keys.contains(&Key::Leave));
    assert!(second.data.keys.contains(&Key::Enter));
    assert!(second.data.presented.last().unwrap().time > START);
    for client in [&first, &second] {
        assert!(
            !client
                .data
                .keys
                .iter()
                .any(|event| matches!(event, Key::Press { key: 3, .. }))
        );
    }
}

fn lock_clocks(now: Duration) -> Clocks {
    Clocks::exact(now, now)
}

/// Client requests stay queued while a previous submission delays the cover.
#[test]
fn req_lock_011_pending_cover_precedes_ordinary_wayland_dispatch() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    fixture.advance_to(START + Duration::from_millis(1));
    let replacement = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, BLUE);
    client.commit(&window, Some(&replacement));
    fixture.sync(&mut client);

    let (socket, _broker) = UnixStream::pair().unwrap();
    let mut session = [0; protocol::SessionId::MAX_LEN];
    session[0] = b'1';
    let now = lock_clocks(fixture.now);
    fixture
        .compositor
        .enable_session_lock(
            lock::Config {
                instance: lock::InstanceId([1; 16]),
                session: lock::SessionId(session),
                jump_threshold: Duration::from_secs(1),
            },
            now,
            socket,
        )
        .unwrap();
    let request = client.sync();
    client.flush();
    fixture.compositor.dispatch_at(now).unwrap();
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locking));
    client.read();
    assert!(!client.synced(request));

    fixture.advance_to(START + 2 * HZ_60);
    client.read();
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    assert!(client.synced(request));
}

#[test]
fn req_lock_003_restored_keyboard_focus_starts_without_held_keys_or_modifiers() {
    const XKB_LEFT_SHIFT: u32 = 50;
    const XKB_A: u32 = 38;
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let now = lock_clocks(fixture.now);
    fixture.compositor.key_at(XKB_LEFT_SHIFT, true, now);
    let _window = fixture.map(&mut client, RED);
    // An ordinary focus enter announces the held Shift in both Wayland messages.
    let evdev_shift = (XKB_LEFT_SHIFT - 8).to_ne_bytes();
    assert_eq!(
        client.data.last_enter_keys.take().as_deref(),
        Some(evdev_shift.as_slice())
    );
    assert_ne!(client.data.depressed_modifiers_seen.take().unwrap(), 0);
    client.data.keys.clear();

    let (socket, mut peer) = UnixStream::pair().unwrap();
    let mut session = [0; protocol::SessionId::MAX_LEN];
    session[0] = b'1';
    fixture
        .compositor
        .enable_session_lock(
            lock::Config {
                instance: lock::InstanceId([1; 16]),
                session: lock::SessionId(session),
                jump_threshold: Duration::from_secs(1),
            },
            now,
            socket,
        )
        .unwrap();
    fixture.advance_to(fixture.now + 2 * HZ_60);
    let now = lock_clocks(fixture.now);
    fixture.compositor.key_at(XKB_A, true, now);
    fixture.sync(&mut client);
    assert_eq!(client.data.keys, [Key::Leave]);
    assert_eq!(client.data.depressed_modifiers_seen, None);

    let token = fixture.compositor.sleep_hold_token().unwrap();
    assert!(fixture.compositor.end_sleep_hold(now, token));
    let challenge = open_attempt(&mut fixture, &mut peer);
    send_verdict(&mut peer, challenge);
    fixture.sync(&mut client);
    assert_eq!(client.data.keys, [Key::Leave, Key::Enter]);
    assert_eq!(client.data.last_enter_keys.as_deref(), Some([].as_slice()));
    assert_eq!(client.data.depressed_modifiers_seen, Some(0));

    // Releasing the old keys must be silent. A fresh press proves input resumed.
    client.data.keys.clear();
    let now = lock_clocks(fixture.now);
    for (key, pressed) in [
        (XKB_LEFT_SHIFT, false),
        (XKB_A, false),
        (XKB_A, true),
        (XKB_A, false),
    ] {
        fixture.compositor.key_at(key, pressed, now);
    }
    fixture.sync(&mut client);
    let a = |pressed| Key::Press {
        key: XKB_A - 8,
        pressed,
        time: millis(now.monotonic),
    };
    assert_eq!(client.data.keys, [a(true), a(false)]);
    assert_eq!(client.data.depressed_modifiers_seen, Some(0));
}

#[test]
fn req_lock_003_lock_cancels_the_pending_alt_tab_switch() {
    const ALT: u32 = 64;
    const TAB: u32 = 23;
    const ENTER: u32 = 36;
    let mut fixture = Fixture::new(config());
    let mut first = fixture.connect();
    fixture.map(&mut first, RED);
    let mut second = fixture.connect();
    fixture.map(&mut second, BLUE);
    fixture.compositor.key(ALT, true, fixture.now);
    fixture.compositor.key(TAB, true, fixture.now);

    let (socket, mut peer) = UnixStream::pair().unwrap();
    let mut session = [0; protocol::SessionId::MAX_LEN];
    session[0] = b'1';
    fixture
        .compositor
        .enable_session_lock(
            lock::Config {
                instance: lock::InstanceId([1; 16]),
                session: lock::SessionId(session),
                jump_threshold: Duration::from_secs(1),
            },
            lock_clocks(fixture.now),
            socket,
        )
        .unwrap();
    fixture.advance_to(START + 2 * HZ_60);
    let now = lock_clocks(fixture.now);
    let token = fixture.compositor.sleep_hold_token().unwrap();
    assert!(fixture.compositor.end_sleep_hold(now, token));
    let challenge = open_attempt(&mut fixture, &mut peer);
    send_verdict(&mut peer, challenge);
    fixture.sync(&mut first);
    fixture.sync(&mut second);
    first.data.keys.clear();
    second.data.keys.clear();

    // No pending switch survives. Enter is an ordinary client key again.
    for (key, pressed) in [(ALT, false), (TAB, false), (ENTER, true), (ENTER, false)] {
        fixture
            .compositor
            .key_at(key, pressed, lock_clocks(fixture.now));
    }
    fixture.sync(&mut first);
    fixture.sync(&mut second);
    let enter = |pressed| Key::Press {
        key: ENTER - 8,
        pressed,
        time: millis(fixture.now),
    };
    assert_eq!(first.data.keys, [enter(true), enter(false)]);
    assert_eq!(second.data.keys, []);
}

#[test]
fn req_auth_001_only_a_current_private_verdict_restores_the_session() {
    let mut fixture = Fixture::new(config());
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let mut session = [0; protocol::SessionId::MAX_LEN];
    session[..2].copy_from_slice(b"c2");
    fixture
        .compositor
        .enable_session_lock(
            lock::Config {
                instance: lock::InstanceId([7; 16]),
                session: lock::SessionId(session),
                jump_threshold: Duration::from_secs(1),
            },
            lock_clocks(fixture.now),
            socket,
        )
        .unwrap();
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    assert_eq!(fixture.color(), 0xff00_0000);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    assert_eq!(fixture.compositor.pending_lock_ui(), None);

    let now = lock_clocks(fixture.now);
    let token = fixture.compositor.sleep_hold_token().unwrap();
    assert!(fixture.compositor.end_sleep_hold(now, token));
    let challenge = open_attempt(&mut fixture, &mut peer);
    send_verdict(
        &mut peer,
        Challenge {
            epoch: LockEpoch(challenge.epoch.0 + 1),
            ..challenge
        },
    );
    fixture.advance_to(fixture.now + HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    assert_eq!(fixture.color(), 0xff00_0000);
    fixture
        .compositor
        .key_at(38, true, lock_clocks(fixture.now));
    fixture
        .compositor
        .key_at(38, false, lock_clocks(fixture.now));
    fixture.sync(&mut client);
    assert_eq!(client.data.keys, [Key::Keymap]);
    assert!(!client.data.configures.last().unwrap().activated());

    send_verdict(&mut peer, challenge);
    fixture.advance_to(fixture.now + HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Unlocked));
    assert_eq!(fixture.color(), RED);
    fixture.sync(&mut client);
    assert_eq!(client.data.keys, [Key::Keymap, Key::Enter]);
    assert!(client.data.configures.last().unwrap().activated());

    fixture.compositor.request_lock(lock_clocks(fixture.now));
    fixture.advance_to(fixture.now + 2 * HZ_60);
    let current = open_attempt(&mut fixture, &mut peer);
    assert_ne!(challenge.epoch, current.epoch);
    let frames = client.data.frames.len();
    let presentations = client.data.presented.len();
    let buffer = client.buffer(WIDTH, HEIGHT, Format::Xrgb8888, BLUE);
    client.commit(&window, Some(&buffer));
    fixture.sync(&mut client);
    send_verdict(&mut peer, challenge);
    fixture.advance_to(fixture.now + Duration::from_secs(2));
    client.read();
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    assert_eq!(fixture.color(), 0xff00_0000);
    assert!(!client.data.configures.last().unwrap().activated());
    assert_eq!(client.data.frames.len(), frames);
    assert_eq!(client.data.presented.len(), presentations);

    // A late verdict and the current verdict can both be queued before the
    // compositor wakes. Only the latter can restore the session.
    send_verdict(&mut peer, challenge);
    send_verdict(&mut peer, current);
    fixture.advance_to(fixture.now + HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    fixture.advance_to(fixture.now + HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Unlocked));
    assert_eq!(fixture.color(), BLUE);
}

/// An unlocked compositor with an idle lock; the peer keeps the broker open.
fn idle_fixture() -> (Fixture, UnixStream) {
    let mut fixture = Fixture::new(config());
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let lock_config = lock::Config {
        instance: lock::InstanceId([7; 16]),
        session: lock::SessionId([b'i'; protocol::SessionId::MAX_LEN]),
        jump_threshold: Duration::from_secs(1),
    };
    let timeout = Timeout::new(IDLE).unwrap();
    let compositor = &mut fixture.compositor;
    let now = lock_clocks(fixture.now);
    assert!(compositor.enable_idle_lock(timeout, now).is_err());
    compositor
        .enable_session_lock(lock_config, now, socket)
        .unwrap();
    compositor.enable_idle_lock(timeout, now).unwrap();
    fixture.advance_to(fixture.now + HZ_60);
    let token = fixture.compositor.sleep_hold_token().unwrap();
    assert!(
        fixture
            .compositor
            .end_sleep_hold(lock_clocks(fixture.now), token)
    );
    let challenge = open_attempt(&mut fixture, &mut peer);
    send_verdict(&mut peer, challenge);
    // The session unlocks when the compositor reads the verdict, before the
    // next frame, and the idle timer restarts at that moment.
    let verdict_at = fixture.now;
    fixture.advance_to(fixture.now + HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Unlocked));
    // The idle deadline alone wakes the compositor.
    assert_eq!(fixture.compositor.next_deadline(), Some(verdict_at + IDLE));
    (fixture, peer)
}

fn unlocked(fixture: &Fixture) -> bool {
    fixture.compositor.session_phase() == Some(Phase::Unlocked)
}

/// REQ-LOCK-005: no shell takes part; the compositor's own timer locks.
#[test]
fn req_lock_005_idle_time_locks_the_session_without_a_shell() {
    let (mut fixture, _peer) = idle_fixture();
    let unlocked_at = fixture.now;
    fixture.advance_to(unlocked_at + IDLE / 2);
    assert!(unlocked(&fixture));
    let pressed_at = fixture.now;
    fixture.compositor.key_at(38, true, lock_clocks(pressed_at));
    fixture.advance_to(unlocked_at + IDLE + Duration::from_secs(1));
    assert!(unlocked(&fixture));
    fixture.advance_to(pressed_at + IDLE + Duration::from_secs(1));
    assert!(!unlocked(&fixture));
}

/// REQ-LOCK-005: a key after the deadline, before the timer ran, finds a lock.
#[test]
fn req_lock_005_input_after_the_deadline_finds_the_session_locked() {
    let (mut fixture, _peer) = idle_fixture();
    let mut client = fixture.connect();
    let _window = fixture.map(&mut client, RED);
    let late = lock_clocks(fixture.now + IDLE + Duration::from_secs(1));
    fixture.compositor.key_at(38, true, late);
    assert!(!unlocked(&fixture));
    fixture.advance_to(late.monotonic + 2 * HZ_60);
    client.read();
    assert!(
        !client
            .data
            .keys
            .iter()
            .any(|key| matches!(key, Key::Press { .. }))
    );
}

/// REQ-LOCK-006: a window that is shown again inhibits again, with the same handle.
#[test]
fn req_lock_006_an_inhibitor_resumes_when_its_window_is_shown_again() {
    let (mut fixture, _peer) = idle_fixture();
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let _inhibitor = client.inhibit_idle(&window.surface);
    fixture.sync(&mut client);
    fixture.select_workspace(2);
    fixture.advance_to(fixture.now + IDLE / 4);
    fixture.select_workspace(1);
    fixture.advance_to(fixture.now + IDLE * 2);
    assert!(unlocked(&fixture), "the shown window holds the timer again");
    fixture.select_workspace(2);
    fixture.advance_to(fixture.now + IDLE + Duration::from_secs(1));
    assert!(!unlocked(&fixture), "hidden again, the lock comes");
}

/// REQ-LOCK-006, REQ-PROTO-004: one connection cannot pile up inhibitors.
#[test]
fn req_lock_006_a_connection_holds_a_bounded_number_of_inhibitors() {
    let (mut fixture, _peer) = idle_fixture();
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let held: Vec<_> = (0..16)
        .map(|_| client.inhibit_idle(&window.surface))
        .collect();
    fixture.sync(&mut client);
    assert!(
        client.protocol_error().is_none(),
        "the bound itself is allowed"
    );
    let _one_more = client.inhibit_idle(&window.surface);
    fixture.exchange(&mut client);
    let error = client
        .protocol_error()
        .expect("one inhibitor beyond the bound");
    assert_eq!(error.object_interface, "wl_display");
    drop(held);
}

/// REQ-LOCK-004: Super+L is a lock source. Its keys, and every key after it,
/// stay away from the client; plain L does not lock.
#[test]
fn req_lock_004_the_lock_shortcut_locks_and_is_not_forwarded() {
    const SUPER: u32 = 133;
    const L: u32 = 46;
    let (mut fixture, _peer) = idle_fixture();
    let mut client = fixture.connect();
    let _window = fixture.map(&mut client, RED);
    let now = lock_clocks(fixture.now);
    fixture.compositor.key_at(L, true, now);
    fixture.compositor.key_at(L, false, now);
    assert!(unlocked(&fixture), "L alone is not the shortcut");
    for (key, pressed) in [(SUPER, true), (L, true), (L, false), (SUPER, false)] {
        fixture.compositor.key_at(key, pressed, now);
    }
    assert!(!unlocked(&fixture));
    for pressed in [true, false] {
        fixture.compositor.key_at(30, pressed, now);
    }
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    client.read();
    let sent = client.data.keys.iter().filter_map(|key| match key {
        Key::Press { key, pressed, .. } => Some((*key, *pressed)),
        _ => None,
    });
    // Plain L (press, release) and the bare Super press: no Super+L, no later key.
    assert_eq!(
        sent.collect::<Vec<_>>(),
        [(L - 8, true), (L - 8, false), (SUPER - 8, true)]
    );
}

/// REQ-LOCK-004: without a session lock to honor it, Super+L is the client's.
#[test]
fn req_lock_004_the_chord_is_not_claimed_without_a_session_lock() {
    let mut fixture = Fixture::new(config());
    let mut client = fixture.connect();
    let _window = fixture.map(&mut client, RED);
    for (key, pressed) in [(133, true), (46, true), (46, false), (133, false)] {
        fixture
            .compositor
            .key_at(key, pressed, lock_clocks(fixture.now));
    }
    fixture.sync(&mut client);
    let presses = client
        .data
        .keys
        .iter()
        .filter(|key| matches!(key, Key::Press { .. }));
    assert_eq!(presses.count(), 4);
}

/// REQ-LOCK-006: an idle inhibitor holds the timer only while its surface is
/// visible. Hiding the window or destroying the inhibitor lets the timer run.
#[test]
fn req_lock_006_an_inhibitor_counts_only_while_its_surface_is_visible() {
    let (mut fixture, _peer) = idle_fixture();
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let _inhibitor = client.inhibit_idle(&window.surface);
    fixture.sync(&mut client);
    fixture.advance_to(fixture.now + 2 * IDLE);
    assert!(unlocked(&fixture), "a visible inhibitor holds the timer");
    // It never stops an explicit lock.
    let explicit = lock_clocks(fixture.now);
    fixture.compositor.request_lock(explicit);
    assert!(!unlocked(&fixture));
    let (mut fixture, _peer) = idle_fixture();
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let _inhibitor = client.inhibit_idle(&window.surface);
    fixture.sync(&mut client);
    fixture.select_workspace(2);
    let hidden_at = fixture.now;
    fixture.advance_to(hidden_at + IDLE / 2);
    assert!(unlocked(&fixture));
    fixture.advance_to(hidden_at + IDLE + Duration::from_secs(1));
    assert!(
        !unlocked(&fixture),
        "a hidden inhibitor does not delay the lock"
    );

    // A child inside the output holds the timer; outside it, or without a
    // buffer, it does not, however visible its parent is.
    // The window geometry shifts the tree: a child at x = 0 is then off-screen.
    for (position, geometry_x, locks) in [
        ((0, 0), 0, false),
        ((WIDTH + 10, 0), 0, true),
        ((0, 0), 2, true),
    ] {
        let (mut fixture, _peer) = idle_fixture();
        let mut client = fixture.connect();
        let window = fixture.map(&mut client, RED);
        let (child, role) = client.create_subsurface(&window.surface);
        let buffer = client.buffer(2, 2, Format::Xrgb8888, GREEN);
        child.attach(Some(&buffer), 0, 0);
        role.set_position(position.0, position.1);
        child.commit();
        let width = WIDTH - geometry_x;
        window
            .xdg_surface
            .set_window_geometry(geometry_x, 0, width, HEIGHT);
        window.surface.commit();
        let _inhibitor = client.inhibit_idle(&child);
        fixture.sync(&mut client);
        fixture.advance_to(fixture.now + 2 * IDLE);
        assert_eq!(
            !unlocked(&fixture),
            locks,
            "child at {position:?}, {geometry_x}"
        );
    }
    // A child without a buffer under a shown parent does not count.
    let (mut fixture, _peer) = idle_fixture();
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let (child, _role) = client.create_subsurface(&window.surface);
    let _inhibitor = client.inhibit_idle(&child);
    fixture.sync(&mut client);
    fixture.advance_to(fixture.now + IDLE + Duration::from_secs(1));
    assert!(!unlocked(&fixture), "an unmapped child holds nothing");

    let (mut fixture, _peer) = idle_fixture();
    let mut client = fixture.connect();
    let window = fixture.map(&mut client, RED);
    let inhibitor = client.inhibit_idle(&window.surface);
    fixture.sync(&mut client);
    inhibitor.destroy();
    fixture.sync(&mut client);
    fixture.advance_to(fixture.now + IDLE + Duration::from_secs(1));
    assert!(!unlocked(&fixture), "a destroyed inhibitor holds nothing");
}

#[test]
fn req_auth_017_a_restarted_broker_must_answer_a_fresh_challenge() {
    let mut fixture = Fixture::new(config());
    let (socket, mut old_peer) = UnixStream::pair().unwrap();
    let mut session = [0; protocol::SessionId::MAX_LEN];
    session[..2].copy_from_slice(b"c2");
    let now = lock_clocks(fixture.now);
    fixture
        .compositor
        .enable_session_lock(
            lock::Config {
                instance: lock::InstanceId([7; 16]),
                session: lock::SessionId(session),
                jump_threshold: Duration::from_secs(1),
            },
            now,
            socket,
        )
        .unwrap();
    fixture.advance_to(fixture.now + HZ_60);
    let token = fixture.compositor.sleep_hold_token().unwrap();
    assert!(
        fixture
            .compositor
            .end_sleep_hold(lock_clocks(fixture.now), token)
    );
    let old = open_attempt(&mut fixture, &mut old_peer);
    send_verdict(&mut old_peer, old);
    drop(old_peer);
    fixture.advance_to(fixture.now + HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    assert!(fixture.compositor.pending_lock_ui().is_none());

    let (socket, mut peer) = UnixStream::pair().unwrap();
    fixture.compositor.reattach_authd(socket).unwrap();
    let (duplicate, _unused) = UnixStream::pair().unwrap();
    assert_eq!(
        fixture
            .compositor
            .reattach_authd(duplicate)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists,
    );
    let (_, ready) = fixture.compositor.pending_lock_ui().unwrap();
    fixture.advance_to(ready);
    let new = open_attempt(&mut fixture, &mut peer);
    assert_eq!(new.compositor_instance, old.compositor_instance);
    assert_eq!(new.session, old.session);
    assert_eq!(new.epoch, old.epoch);
    assert!(new.attempt > old.attempt);
    send_verdict(&mut peer, old);
    fixture.advance_to(fixture.now + HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    send_verdict(&mut peer, new);
    fixture.advance_to(fixture.now + HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Unlocked));
}

fn open_attempt(fixture: &mut Fixture, peer: &mut UnixStream) -> Challenge {
    // Opening an attempt writes its challenge synchronously. A missing write
    // must fail the assertion instead of hanging the client test.
    peer.set_nonblocking(true).unwrap();
    let (ui, ready) = fixture.compositor.pending_lock_ui().unwrap();
    assert!(ready <= fixture.now);
    fixture
        .compositor
        .open_lock_attempt(lock_clocks(fixture.now), ui);
    let mut frame = [0; protocol::MAX_FRAME_LEN];
    peer.read_exact(&mut frame[..protocol::PREFIX_LEN]).unwrap();
    let len = protocol::frame_len(frame[..protocol::PREFIX_LEN].try_into().unwrap()).unwrap();
    peer.read_exact(&mut frame[protocol::PREFIX_LEN..len])
        .unwrap();
    let (Message::Challenge(challenge), _) = protocol::decode(&frame[..len]).unwrap() else {
        panic!("expected a challenge from the compositor");
    };
    challenge
}

fn send_verdict(peer: &mut UnixStream, challenge: Challenge) {
    let message = Message::Verdict(challenge.verdict(Outcome::Granted));
    let mut frame = [0; protocol::MAX_FRAME_LEN];
    let len = message.encode(&mut frame).unwrap();
    peer.write_all(&frame[..len]).unwrap();
}

#[test]
fn req_layout_008_headless_output_must_fit_the_layout() {
    use skorupa_compositor::core::layout::MAX_OUTPUT_SIDE;

    for output_size in [
        (MAX_OUTPUT_SIDE + 1, 1),
        (1, MAX_OUTPUT_SIDE + 1),
        (0, 1),
        (1, 0),
    ] {
        assert!(
            Compositor::new(Config {
                output_size,
                ..config()
            })
            .is_err()
        );
    }
    assert!(
        Compositor::new(Config {
            output_size: (MAX_OUTPUT_SIDE, 1),
            ..config()
        })
        .is_ok()
    );
}

#[test]
fn req_trust_016_trusted_toplevel_stays_outside_layout_and_focus() {
    let mut fixture = Fixture::new(config());
    let mut app = fixture.connect();
    let _window = fixture.map(&mut app, RED);
    let _broker = lock_and_start_ui(&mut fixture);
    fixture.sync(&mut app);
    let keys = app.data.keys.clone();

    let mut ui = fixture.connect_trusted();
    let prompt = fixture.map(&mut ui, BLUE);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    fixture.sync(&mut app);
    fixture.sync(&mut ui);
    assert_eq!(ui.data.configures[0].size, (WIDTH, HEIGHT));
    assert!(!ui.data.configures.iter().any(Configure::activated));
    // Neither the layout nor the cover shows it before it holds the input.
    assert_eq!(fixture.color(), 0xff00_0000);
    assert_eq!(app.data.keys, keys);
    assert!(ui.protocol_error().is_none());

    // The role has one toplevel; a second one is refused.
    let _second = ui.create_window();
    fixture.exchange(&mut ui);
    assert!(ui.protocol_error().is_some());
    drop(prompt);
}

#[test]
fn req_trust_016_unmapping_the_trusted_toplevel_waits_for_the_remap_commit() {
    let mut fixture = Fixture::new(config());
    let _broker = lock_and_start_ui(&mut fixture);
    let mut ui = fixture.connect_trusted();
    let prompt = fixture.map(&mut ui, BLUE);
    let configures = ui.data.configures.len();
    prompt.surface.attach(None, 0, 0);
    prompt.surface.commit();
    fixture.sync(&mut ui);
    assert_eq!(ui.data.configures.len(), configures);
    prompt.surface.commit();
    fixture.sync(&mut ui);
    assert_eq!(ui.data.configures.len(), configures + 1);
}

#[test]
fn req_trust_016_a_replacement_is_admitted_in_the_batch_that_sees_the_old_eof() {
    let mut fixture = Fixture::new(config());
    let _broker = lock_and_start_ui(&mut fixture);
    let mut old = fixture.connect_trusted();
    let _prompt = fixture.map(&mut old, BLUE);
    let mut next = fixture.connect_trusted();
    drop(old);
    let _replacement = next.create_window();
    // One dispatch reads the old end-of-file and the new request together.
    fixture.sync(&mut next);
    assert!(next.protocol_error().is_none());
}

fn enable_lock(fixture: &mut Fixture) -> UnixStream {
    let (socket, broker) = UnixStream::pair().unwrap();
    let mut session = [0; protocol::SessionId::MAX_LEN];
    session[0] = b'1';
    let config = lock::Config {
        instance: lock::InstanceId([1; 16]),
        session: lock::SessionId(session),
        jump_threshold: Duration::from_secs(1),
    };
    let now = lock_clocks(fixture.now);
    fixture
        .compositor
        .enable_session_lock(config, now, socket)
        .unwrap();
    broker
}

/// Locks the session and ends the sleep hold, so the launch of a prompt is
/// pending. A renderer connects only after that, for that launch.
fn lock_and_start_ui(fixture: &mut Fixture) -> UnixStream {
    let broker = enable_lock(fixture);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    let token = fixture.compositor.sleep_hold_token().unwrap();
    let now = lock_clocks(fixture.now);
    assert!(fixture.compositor.end_sleep_hold(now, token));
    broker
}

#[test]
fn req_trust_017_trusted_surface_is_drawn_above_the_acknowledged_cover() {
    let mut fixture = Fixture::new(config());
    let mut app = fixture.connect();
    let _window = fixture.map(&mut app, RED);
    assert_eq!(fixture.color(), RED);

    let mut broker = enable_lock(&mut fixture);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    // The acknowledged cover is bare until the prompt holds the input.
    assert_eq!(fixture.color(), 0xff00_0000);

    let token = fixture.compositor.sleep_hold_token().unwrap();
    assert!(
        fixture
            .compositor
            .end_sleep_hold(lock_clocks(fixture.now), token)
    );
    let mut ui = fixture.connect_trusted();
    let prompt = ui.create_window();
    fixture.sync(&mut ui);
    let buffer = ui.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, BLUE);
    ui.commit(&prompt, Some(&buffer));
    fixture.sync(&mut ui);
    assert_eq!(fixture.color(), 0xff00_0000);
    assert_eq!(ui.data.frames, []);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    fixture.sync(&mut ui);
    assert_eq!(fixture.color(), BLUE);
    assert_eq!(fixture.pixel(WIDTH - 1, HEIGHT - 1), 0xff00_0000);
    assert_ne!(ui.data.frames, []);
}

#[test]
fn req_trust_017_an_independent_subsurface_commit_redraws_the_visible_prompt() {
    let mut fixture = Fixture::new(config());
    let mut broker = lock_and_start_ui(&mut fixture);
    let mut ui = fixture.connect_trusted();
    let prompt = ui.create_window();
    fixture.sync(&mut ui);
    let buffer = ui.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, BLUE);
    let (child, role) = ui.create_subsurface(&prompt.surface);
    role.set_desync();
    let yellow = ui.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, YELLOW);
    child.attach(Some(&yellow), 0, 0);
    child.damage_buffer(0, 0, i32::MAX, i32::MAX);
    child.commit();
    ui.commit(&prompt, Some(&buffer));
    fixture.sync(&mut ui);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), YELLOW);

    // Only the child commits; nothing else asks for a frame.
    let green = ui.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, GREEN);
    child.attach(Some(&green), 0, 0);
    child.damage_buffer(0, 0, i32::MAX, i32::MAX);
    child.commit();
    fixture.exchange(&mut ui);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), GREEN);
}

#[test]
fn req_trust_017_a_visible_prompt_is_paced_at_the_refresh_rate() {
    let mut fixture = Fixture::new(config());
    let mut broker = lock_and_start_ui(&mut fixture);
    let mut ui = fixture.connect_trusted();
    let prompt = ui.create_window();
    fixture.sync(&mut ui);
    let buffer = ui.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, BLUE);
    ui.commit(&prompt, Some(&buffer));
    fixture.sync(&mut ui);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    ui.data.frames.clear();

    // Each commit asks for a callback; at 60 Hz four fit well inside the
    // one-second fallback.
    for _ in 0..4 {
        let next = ui.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, GREEN);
        ui.commit(&prompt, Some(&next));
        fixture.exchange(&mut ui);
        fixture.advance_to(fixture.now + HZ_60);
        ui.read();
    }
    assert!(ui.data.frames.len() >= 3, "{:?}", ui.data.frames);
}

/// A locked session with the prompt mapped and an application with focus.
fn locked_prompt(fixture: &mut Fixture) -> (Client, Client, UnixStream) {
    let mut app = fixture.connect();
    let _window = fixture.map(&mut app, RED);
    let broker = lock_and_start_ui(fixture);
    let mut ui = fixture.connect_trusted();
    let prompt = ui.create_window();
    fixture.sync(&mut ui);
    let buffer = ui.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, BLUE);
    ui.commit(&prompt, Some(&buffer));
    fixture.sync(&mut ui);
    (app, ui, broker)
}

#[test]
fn req_trust_018_locked_keys_reach_only_the_prompt_that_holds_the_input() {
    const XKB_A: u32 = 38;
    let mut fixture = Fixture::new(config());
    let (mut app, mut ui, mut broker) = locked_prompt(&mut fixture);
    fixture.sync(&mut app);
    assert_eq!(app.data.keys.last(), Some(&Key::Leave));
    // Before the attempt opens nobody has the keyboard.
    let now = lock_clocks(fixture.now);
    fixture.compositor.key_at(XKB_A, true, now);
    fixture.sync(&mut ui);
    assert_eq!(ui.data.keys, [Key::Keymap]);

    let challenge = open_attempt(&mut fixture, &mut broker);
    fixture.sync(&mut ui);
    assert_eq!(ui.data.keys, [Key::Keymap, Key::Enter]);
    // The earlier press has no focus; its release is dropped by the seat.
    fixture.compositor.key_at(XKB_A, false, now);
    fixture.compositor.key_at(XKB_A, true, now);
    fixture.sync(&mut ui);
    fixture.sync(&mut app);
    let a = |pressed| Key::Press {
        key: XKB_A - 8,
        pressed,
        time: millis(now.monotonic),
    };
    assert_eq!(ui.data.keys[2..], [a(true)]);
    assert_eq!(app.data.keys.last(), Some(&Key::Leave));

    // The key is still down when the session unlocks: the application
    // neither sees it in its enter nor receives its release.
    send_verdict(&mut broker, challenge);
    fixture.sync(&mut ui);
    fixture.sync(&mut app);
    assert_eq!(ui.data.keys.last(), Some(&Key::Leave));
    assert_eq!(app.data.keys.last(), Some(&Key::Enter));
    assert_eq!(app.data.last_enter_keys.as_deref(), Some([].as_slice()));
    // Its physical release must not reach the application either.
    fixture
        .compositor
        .key_at(XKB_A, false, lock_clocks(fixture.now));
    fixture.sync(&mut app);
    assert_eq!(app.data.keys.last(), Some(&Key::Enter));
}

#[test]
fn req_trust_018_keys_wait_until_the_prompt_is_presented() {
    const XKB_A: u32 = 38;
    let mut fixture = Fixture::new(config());
    let (_app, mut ui, mut broker) = locked_prompt(&mut fixture);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    // The prompt holds the input but its first frame has not been drawn:
    // a key now would go to a surface nobody sees.
    fixture
        .compositor
        .key_at(XKB_A, true, lock_clocks(fixture.now));
    fixture.sync(&mut ui);
    assert!(!ui.data.keys.iter().any(|k| matches!(k, Key::Press { .. })));

    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), BLUE);
    fixture
        .compositor
        .key_at(XKB_A, false, lock_clocks(fixture.now));
    fixture
        .compositor
        .key_at(XKB_A, true, lock_clocks(fixture.now));
    fixture.sync(&mut ui);
    let presses = ui
        .data
        .keys
        .iter()
        .filter(|k| matches!(k, Key::Press { .. }))
        .count();
    assert_eq!(presses, 1);
}

#[test]
fn req_trust_018_a_retired_attempt_takes_the_keyboard_from_the_prompt() {
    const XKB_A: u32 = 38;
    let mut fixture = Fixture::new(config());
    let (_app, mut ui, mut broker) = locked_prompt(&mut fixture);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.sync(&mut ui);
    assert_eq!(ui.data.keys, [Key::Keymap, Key::Enter]);

    // The attempt times out while the prompt's connection stays open.
    fixture.advance_to(fixture.now + lock::ATTEMPT_TIMEOUT + HZ_60);
    fixture
        .compositor
        .key_at(XKB_A, true, lock_clocks(fixture.now));
    fixture.sync(&mut ui);
    assert_eq!(ui.data.keys, [Key::Keymap, Key::Enter, Key::Leave]);
}

#[test]
fn req_trust_002_a_retired_renderer_never_serves_the_next_attempt() {
    const XKB_A: u32 = 38;
    let mut fixture = Fixture::new(config());
    let (_app, mut old, mut broker) = locked_prompt(&mut fixture);
    let (serial, _) = fixture.compositor.pending_lock_ui().unwrap();
    let _challenge = open_attempt(&mut fixture, &mut broker);
    // The attempt ends while the old process keeps its connection.
    fixture
        .compositor
        .lock_ui_exited(lock_clocks(fixture.now), serial);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    let (_, ready) = fixture.compositor.pending_lock_ui().unwrap();
    fixture.advance_to(ready);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), 0xff00_0000);
    fixture
        .compositor
        .key_at(XKB_A, true, lock_clocks(fixture.now));
    fixture.sync(&mut old);
    assert_eq!(old.data.keys.last(), Some(&Key::Leave));
}

#[test]
fn req_trust_002_a_new_renderer_connection_supersedes_a_mapped_one() {
    const XKB_A: u32 = 38;
    let mut fixture = Fixture::new(config());
    let (_app, mut old, mut broker) = locked_prompt(&mut fixture);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), BLUE);

    // The launcher makes the next renderer's connection before that renderer
    // maps. The old surface must neither stay above the cover nor keep the keys.
    let mut next = fixture.connect_trusted();
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), 0xff00_0000);
    fixture
        .compositor
        .key_at(XKB_A, true, lock_clocks(fixture.now));
    fixture.sync(&mut old);
    fixture.sync(&mut next);
    assert_eq!(old.data.keys.last(), Some(&Key::Leave));
    assert!(!old.data.keys.iter().any(|k| matches!(k, Key::Press { .. })));
}

#[test]
fn req_trust_016_overlapping_renderer_connections_hold_one_toplevel_between_them() {
    let mut fixture = Fixture::new(config());
    let mut broker = lock_and_start_ui(&mut fixture);
    let mut old = fixture.connect_trusted();
    let _old_prompt = fixture.map(&mut old, BLUE);
    // The replacement connects while the old one is still open.
    let mut next = fixture.connect_trusted();
    let _next_prompt = fixture.map(&mut next, GREEN);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), GREEN);

    // The old connection lost the role: a second toplevel of it neither takes
    // the slot nor appears above the cover.
    let _second = fixture.map(&mut old, YELLOW);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), GREEN);
    assert!(next.protocol_error().is_none());
    // The holder still has its one toplevel only.
    let _extra = next.create_window();
    fixture.exchange(&mut next);
    assert!(next.protocol_error().is_some());
}

#[test]
fn req_trust_002_a_renderer_of_a_launch_that_ended_before_the_input_never_serves_the_next() {
    const XKB_A: u32 = 38;
    let mut fixture = Fixture::new(config());
    let mut app = fixture.connect();
    let _window = fixture.map(&mut app, RED);
    let broker = enable_lock(&mut fixture);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    let token = fixture.compositor.sleep_hold_token().unwrap();
    let now = lock_clocks(fixture.now);
    assert!(fixture.compositor.end_sleep_hold(now, token));
    // The renderer of the launch maps while the launch is still starting.
    let mut old = fixture.connect_trusted();
    let _prompt = fixture.map(&mut old, BLUE);

    // The broker goes away: the reducer ends that launch and starts another.
    let (first, _) = fixture.compositor.pending_lock_ui().unwrap();
    drop(broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    let (ours, mut broker) = UnixStream::pair().unwrap();
    fixture.compositor.reattach_authd(ours).unwrap();
    fixture.advance_to(fixture.now + 2 * HZ_60);
    let token = fixture.compositor.sleep_hold_token();
    if let Some(token) = token {
        let now = lock_clocks(fixture.now);
        assert!(fixture.compositor.end_sleep_hold(now, token));
    }
    let (second, ready) = fixture.compositor.pending_lock_ui().unwrap();
    assert_ne!(first, second);
    fixture.advance_to(ready);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);

    // The next launch's renderer has not connected: nothing is drawn above
    // the cover and the old connection gets no key.
    assert_eq!(fixture.color(), 0xff00_0000);
    fixture
        .compositor
        .key_at(XKB_A, true, lock_clocks(fixture.now));
    fixture.sync(&mut old);
    assert!(!old.data.keys.iter().any(|k| matches!(k, Key::Press { .. })));
}

#[test]
fn req_trust_002_a_renderer_is_made_only_for_the_launch_that_runs() {
    let mut fixture = Fixture::new(config());
    // No lock, no launch.
    assert!(fixture.compositor.open_trusted_renderer(1).is_err());
    let broker = lock_and_start_ui(&mut fixture);
    let (first, _) = fixture.compositor.pending_lock_ui().unwrap();
    assert!(
        fixture
            .compositor
            .open_trusted_renderer(first.wrapping_add(1))
            .is_err()
    );

    // The broker goes away and a new launch starts: a launcher that still
    // holds the old serial gets no connection, so it cannot reach the new one.
    drop(broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    let (ours, _peer) = UnixStream::pair().unwrap();
    fixture.compositor.reattach_authd(ours).unwrap();
    fixture.advance_to(fixture.now + 2 * HZ_60);
    if let Some(token) = fixture.compositor.sleep_hold_token() {
        let now = lock_clocks(fixture.now);
        assert!(fixture.compositor.end_sleep_hold(now, token));
    }
    let (second, _) = fixture.compositor.pending_lock_ui().unwrap();
    assert_ne!(first, second);
    assert!(fixture.compositor.open_trusted_renderer(first).is_err());
    assert!(fixture.compositor.open_trusted_renderer(second).is_ok());
}

#[test]
fn req_trust_002_a_renderer_that_never_mapped_is_retired_with_its_attempt() {
    const XKB_A: u32 = 38;
    let mut fixture = Fixture::new(config());
    let _app = {
        let mut app = fixture.connect();
        let _window = fixture.map(&mut app, RED);
        app
    };
    // The renderer connects but has not created its toplevel when the
    // attempt it was made for ends.
    let mut broker = lock_and_start_ui(&mut fixture);
    let mut late = fixture.connect_trusted();
    let (serial, _) = fixture.compositor.pending_lock_ui().unwrap();
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture
        .compositor
        .lock_ui_exited(lock_clocks(fixture.now), serial);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    let (_, ready) = fixture.compositor.pending_lock_ui().unwrap();
    fixture.advance_to(ready);
    let _challenge = open_attempt(&mut fixture, &mut broker);

    // The stale connection maps later: it is an ordinary client now, so
    // nothing of it is drawn above the cover and it gets no key.
    let window = late.create_window();
    fixture.sync(&mut late);
    let buffer = late.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, BLUE);
    late.commit(&window, Some(&buffer));
    fixture.sync(&mut late);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), 0xff00_0000);
    fixture
        .compositor
        .key_at(XKB_A, true, lock_clocks(fixture.now));
    fixture.sync(&mut late);
    assert!(!late.data.keys.contains(&Key::Enter));
}

#[test]
fn req_lock_014_trusted_renderer_crash_falls_back_to_the_cover_and_can_be_replaced() {
    const XKB_A: u32 = 38;
    let mut fixture = Fixture::new(config());
    let (mut app, mut ui, mut broker) = locked_prompt(&mut fixture);
    let (serial, _) = fixture.compositor.pending_lock_ui().unwrap();
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), BLUE);

    // The process dies without a word and its launcher reports the exit.
    // The session stays locked on the cover.
    ui.data.keys.clear();
    drop(ui);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.compositor.session_phase(), Some(Phase::Locked));
    assert_eq!(fixture.color(), 0xff00_0000);
    let exited = fixture.now;
    fixture
        .compositor
        .lock_ui_exited(lock_clocks(exited), serial);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), 0xff00_0000);
    // No key reaches the ordinary client while only the cover remains.
    fixture
        .compositor
        .key_at(XKB_A, true, lock_clocks(fixture.now));
    fixture.sync(&mut app);
    assert!(!app.data.keys.iter().any(|k| matches!(k, Key::Press { .. })));

    // The replacement starts only after the backoff and takes the freed slot.
    let (replacement, ready) = fixture.compositor.pending_lock_ui().unwrap();
    assert_ne!(replacement, serial);
    assert_eq!(ready, exited + lock::UI_BACKOFF_BASE);
    // Asked a moment early, the adapter keeps the attempt pending.
    fixture.compositor.open_lock_attempt(
        lock_clocks(ready.saturating_sub(Duration::from_millis(1))),
        replacement,
    );
    assert_eq!(
        fixture.compositor.pending_lock_ui(),
        Some((replacement, ready))
    );
    fixture.advance_to(ready);
    let mut next = fixture.connect_trusted();
    let prompt = next.create_window();
    fixture.sync(&mut next);
    let buffer = next.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, GREEN);
    next.commit(&prompt, Some(&buffer));
    fixture.sync(&mut next);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), GREEN);
    assert!(next.protocol_error().is_none());
}

#[test]
fn req_lock_014_an_unmapped_prompt_gives_way_to_the_cover() {
    let mut fixture = Fixture::new(config());
    let mut broker = lock_and_start_ui(&mut fixture);
    let mut ui = fixture.connect_trusted();
    let prompt = ui.create_window();
    fixture.sync(&mut ui);
    let buffer = ui.buffer(WIDTH / 2, HEIGHT / 2, Format::Xrgb8888, BLUE);
    ui.commit(&prompt, Some(&buffer));
    fixture.sync(&mut ui);
    let _challenge = open_attempt(&mut fixture, &mut broker);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), BLUE);

    // The renderer withdraws its buffer and stays connected.
    prompt.surface.attach(None, 0, 0);
    prompt.surface.commit();
    fixture.exchange(&mut ui);
    fixture.advance_to(fixture.now + 2 * HZ_60);
    assert_eq!(fixture.color(), 0xff00_0000);
}

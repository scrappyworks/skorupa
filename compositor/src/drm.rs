//! One connector on the logind seat, through Smithay's safe GBM/GLES backend.

use std::error::Error;
use std::time::Duration;

use skorupa_compositor_core::frame_clock::{ModeTimings, refresh_interval};
use skorupa_compositor_core::layout::MAX_OUTPUT_SIDE;
use skorupa_compositor_core::lock::Content;
use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::compositor::{DrmCompositor, FrameFlags, PrimaryPlaneElement};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements};
use smithay::backend::drm::{
    DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmEvent, DrmEventTime, DrmNode, NodeType,
};
use smithay::backend::input::{InputEvent, KeyState, KeyboardKeyEvent};
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::ImportMemWl;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::multigpu::{GpuManager, MultiRenderer, gbm::GbmGlesBackend};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::session::libseat::{LibSeatSession, LibSeatSessionNotifier};
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{all_gpus, primary_gpu};
use smithay::output::{Mode, Output};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::drm::control::{
    Device, Mode as DrmMode, ModeFlags, ModeTypeFlags, connector, crtc,
};
use smithay::reexports::input::Libinput;
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_server::protocol::wl_shm::Format;
use smithay::utils::DeviceFd;

use crate::session_lock::read_lock_clocks;
use crate::state::PromptId;
use crate::{Compositor, Config, frame, state::State};

type Api = GbmGlesBackend<GlesRenderer, DrmDeviceFd>;
type Renderer<'a> = MultiRenderer<'a, 'a, Api, Api>;
type Element<'a> = WaylandSurfaceRenderElement<Renderer<'a>>;
type Allocator = GbmAllocator<DrmDeviceFd>;
type Exporter = GbmFramebufferExporter<DrmDeviceFd>;

pub(crate) struct Drm {
    manager: DrmOutputManager<Allocator, Exporter, Content, DrmDeviceFd>,
    surface: DrmOutput<Allocator, Exporter, Content, DrmDeviceFd>,
    gpu: GpuManager<Api>,
    node: DrmNode,
    pub(crate) refresh_interval: Duration,
    fence_timeout: Duration,
    active: bool,
    power: OutputPower,
    frames: DrmFrames,
}

#[derive(Default)]
struct DrmFrames {
    pending_flip: Option<PendingFlip>,
    prepared: Option<PreparedFrame>,
    retired_fence: Option<SyncPoint>,
}

struct PreparedFrame {
    content: Content,
    // The trusted prompt the frame carries, if any. A cached frame is reused
    // only for the same prompt of the same lock (REQ-TRUST-017).
    prompt: Option<PromptId>,
    rendered: frame::RenderedFrame,
    fence: Option<SyncPoint>,
    deadline: Duration,
}

impl PreparedFrame {
    /// Whether this cached frame may stand for a scene with this prompt, or none.
    fn fits(&self, prompt: Option<PromptId>) -> bool {
        self.prompt == prompt
    }

    fn ready(&self) -> bool {
        self.fence.as_ref().is_none_or(SyncPoint::is_reached)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreparedState {
    Ready,
    Waiting,
    Stalled,
}

impl DrmFrames {
    fn poll_prepared(
        &mut self,
        content: Content,
        now: Duration,
        reset_buffers: impl FnOnce(),
    ) -> Option<PreparedState> {
        let frame = self
            .prepared
            .as_mut()
            .filter(|frame| frame.content == content)?;
        if frame.ready() {
            return Some(PreparedState::Ready);
        }
        if content == Content::Protected || now < frame.deadline {
            return Some(PreparedState::Waiting);
        }
        if self
            .retired_fence
            .as_ref()
            .is_some_and(|fence| !fence.is_reached())
        {
            return Some(PreparedState::Stalled);
        }
        // REQ-PERF-013: render_frame releases its previous slot before acquiring
        // another. Retire the old swapchain first so GPU writes cannot target the
        // replacement buffer. KMS retains its current and submitted buffers.
        reset_buffers();
        self.retired_fence = frame.fence.take();
        self.prepared = None;
        None
    }

    fn submission(&self, content: Content) -> Option<Submission> {
        match self.pending_flip {
            None => Some(Submission::Queue),
            Some(PendingFlip::Expired | PendingFlip::Retired) if content == Content::Session => {
                Some(Submission::Commit)
            }
            Some(_) => None,
        }
    }

    fn expire_flip(&mut self) {
        if matches!(self.pending_flip, Some(PendingFlip::Awaited)) {
            self.pending_flip = Some(PendingFlip::Expired);
        }
    }

    fn queue_redraw(&mut self) {
        if let Some(frame) = &mut self.prepared {
            frame.rendered.redraw_needed = true;
        }
    }

    fn submit(
        &mut self,
        submit: impl FnOnce(Submission, Content) -> Result<(), Box<dyn Error>>,
    ) -> Result<frame::RenderedFrame, frame::RenderFailure> {
        let frame = self
            .prepared
            .take()
            .ok_or_else(|| Box::<dyn Error>::from("no prepared DRM frame"))?;
        if frame.rendered.damaged {
            // A newer commit already requested a separate frame. Keep that
            // request even when submission of this older frame fails.
            let failure = |cause| frame::RenderFailure {
                cause,
                redraw_needed: frame.rendered.redraw_needed,
            };
            let mode = self
                .submission(frame.content)
                .ok_or_else(|| failure("waiting for DRM flip".into()))?;
            submit(mode, frame.content).map_err(failure)?;
            self.pending_flip = Some(match mode {
                Submission::Queue => PendingFlip::Awaited,
                // Smithay replaced its pending frame. Its old kernel event can still arrive.
                Submission::Commit => PendingFlip::Retired,
            });
        }
        Ok(frame.rendered)
    }

    fn complete<E: std::fmt::Display>(
        &mut self,
        submitted: impl FnOnce() -> Result<Option<Content>, E>,
    ) -> DrmFlip {
        match self.pending_flip.take() {
            None => DrmFlip::Ignored,
            Some(PendingFlip::Retired) => DrmFlip::Expired,
            Some(pending) => match submitted() {
                Ok(Some(content)) if matches!(pending, PendingFlip::Awaited) => {
                    DrmFlip::Presented(content)
                }
                Ok(_) if matches!(pending, PendingFlip::Expired) => DrmFlip::Expired,
                Ok(_) => {
                    operational_warning!(
                        "drm_completion_without_frame",
                        "DRM completion did not have a submitted frame"
                    );
                    DrmFlip::Ignored
                }
                Err(err) => {
                    operational_warning!("drm_completion_failed", "DRM completion failed", %err);
                    DrmFlip::Ignored
                }
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq, Copy, Clone)]
enum Submission {
    Queue,
    Commit,
}

enum PendingFlip {
    Awaited,
    /// The notifier and Smithay may both still hold the old flip.
    Expired,
    /// Only the notifier can still hold the old flip, after `clear` or `commit_frame`.
    Retired,
}

#[derive(PartialEq, Eq)]
enum OutputPower {
    On,
    Off,
    WakeRequested,
}

impl OutputPower {
    fn off_on_active_seat(&self, seat_active: bool) -> bool {
        seat_active && *self != Self::On
    }
}

pub(crate) enum DrmFlip {
    Presented(Content),
    Expired,
    Ignored,
}

pub(crate) struct Devices {
    session: LibSeatSessionNotifier,
    drm: DrmDeviceNotifier,
    input: Libinput,
    crtc: crtc::Handle,
    interface: connector::Interface,
}

fn select_mode(modes: &[DrmMode]) -> Option<(DrmMode, Duration)> {
    modes
        .iter()
        .filter_map(|&mode| {
            let (w, h) = mode.size();
            if ![w, h]
                .into_iter()
                .all(|n| (1..=MAX_OUTPUT_SIDE).contains(&i32::from(n)))
            {
                return None;
            }
            // Mode::from for wl_output divides by the scan totals. Validate the
            // raw mode first and keep its interval before the wire rounds to mHz.
            let interval = refresh_interval(ModeTimings {
                clock_khz: mode.clock(),
                htotal: mode.hsync().2,
                vtotal: mode.vsync().2,
                vscan: mode.vscan(),
                interlace: mode.flags().contains(ModeFlags::INTERLACE),
                double_scan: mode.flags().contains(ModeFlags::DBLSCAN),
            })?;
            Some((mode, interval))
        })
        .min_by_key(|(mode, _)| !mode.mode_type().contains(ModeTypeFlags::PREFERRED))
}

struct SelectedOutput {
    connector: connector::Info,
    crtc: crtc::Handle,
    mode: DrmMode,
    interval: Duration,
}

fn select_connector(drm: &DrmDevice) -> Result<SelectedOutput, Box<dyn Error>> {
    let resources = drm.resource_handles()?;
    resources
        .connectors()
        .iter()
        .filter_map(|handle| drm.get_connector(*handle, true).ok())
        .filter(|info| info.state() == connector::State::Connected)
        .find_map(|connector| {
            let (mode, interval) = select_mode(connector.modes())?;
            let crtc = connector
                .encoders()
                .iter()
                .filter_map(|encoder| drm.get_encoder(*encoder).ok())
                .flat_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()))
                .next()?;
            Some(SelectedOutput {
                connector,
                crtc,
                mode,
                interval,
            })
        })
        .ok_or_else(|| "no connected connector with a usable mode and CRTC".into())
}

impl Drm {
    pub(crate) fn open() -> Result<(Self, Devices, Output, Config), Box<dyn Error>> {
        let (mut session, notifier) = LibSeatSession::new()?;
        let seat = session.seat();
        let path = primary_gpu(&seat)?
            .or_else(|| all_gpus(&seat).ok()?.into_iter().next())
            .ok_or("no DRM device on this seat")?;
        let card = DrmNode::from_path(&path)?;
        let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
        let fd = session.open(&path, flags)?;
        let fd = DrmDeviceFd::new(DeviceFd::from(fd));
        let (drm, drm_notifier) = DrmDevice::new(fd.clone(), false)?;
        if !drm.is_atomic() {
            return Err("the DRM device does not support atomic modesetting".into());
        }
        let gbm = GbmDevice::new(fd)?;
        let node = card
            .node_with_type(NodeType::Render)
            .and_then(Result::ok)
            .unwrap_or(card);
        let mut gpu =
            GpuManager::<Api>::new(GbmGlesBackend::default()).map_err(|err| err.to_string())?;
        gpu.as_mut().add_node(node, gbm.clone())?;

        let SelectedOutput {
            connector,
            crtc,
            mode,
            interval,
        } = select_connector(&drm)?;
        let wl_mode = Mode::from(mode);
        let (width, height) = connector.size().unwrap_or_default();
        let output = crate::state::configured_output(
            format!(
                "{}-{}",
                connector.interface().as_str(),
                connector.interface_id()
            ),
            wl_mode,
            (i32::try_from(width)?, i32::try_from(height)?),
            "DRM",
            "",
        );
        let config = Config {
            output_size: (wl_mode.size.w, wl_mode.size.h),
            refresh_mhz: wl_mode.refresh,
            ..Config::default()
        };

        let mut renderer = gpu.single_renderer(&node).map_err(|err| err.to_string())?;
        let formats = renderer
            .as_mut()
            .egl_context()
            .dmabuf_render_formats()
            .iter()
            .copied()
            .collect::<FormatSet>();
        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(node).into());
        let mut manager = DrmOutputManager::new(
            drm,
            allocator,
            exporter,
            Some(gbm),
            [Fourcc::Abgr8888, Fourcc::Argb8888, Fourcc::Xrgb8888],
            formats,
        );
        let surface = manager
            .lock()
            .initialize_output::<_, Element<'_>>(
                crtc,
                mode,
                &[connector.handle()],
                &output,
                None,
                &mut renderer,
                &DrmOutputRenderElements::default(),
            )
            .map_err(|err| err.to_string())?;
        drop(renderer);

        let devices = Devices::new(
            session,
            notifier,
            drm_notifier,
            &seat,
            crtc,
            connector.interface(),
        )?;
        let drm = Self {
            manager,
            surface,
            gpu,
            node,
            active: true,
            refresh_interval: interval,
            fence_timeout: config.flip_timeout,
            frames: DrmFrames::default(),
            power: OutputPower::On,
        };
        Ok((drm, devices, output, config))
    }

    pub(crate) fn shm_formats(&mut self) -> Result<Vec<Format>, String> {
        let renderer = self
            .gpu
            .single_renderer(&self.node)
            .map_err(|err| err.to_string())?;
        Ok(renderer.shm_formats().collect())
    }

    pub(crate) fn prepare(
        &mut self,
        output: &Output,
        scene: frame::Scene<'_>,
        content: Content,
        force_full_redraw: bool,
        prompt: Option<PromptId>,
        now: Duration,
    ) -> Result<PreparedState, Box<dyn Error>> {
        if self
            .frames
            .prepared
            .as_ref()
            .is_some_and(|p| !p.fits(prompt))
        {
            self.frames.prepared = None;
        }
        if let Some(state) = self.frames.poll_prepared(content, now, || {
            operational_warning!("drm_fence_timed_out", "DRM render fence timed out");
            self.surface.reset_buffers();
        }) {
            return Ok(state);
        }
        self.frames.prepared = None;
        let synchronous = self.frames.submission(content) == Some(Submission::Commit);
        // Redraw even an unchanged scene on the first recovery commit.
        if force_full_redraw || matches!(self.frames.pending_flip, Some(PendingFlip::Expired)) {
            self.surface
                .with_compositor(DrmCompositor::reset_buffer_ages);
        }
        let mut renderer = self
            .gpu
            .single_renderer(&self.node)
            .map_err(|err| err.to_string())?;
        let elements = frame::elements(&mut renderer, output, scene);
        let frame = self
            .surface
            .render_frame(
                &mut renderer,
                &elements,
                frame::background(content),
                if synchronous {
                    FrameFlags::empty()
                } else {
                    FrameFlags::DEFAULT
                },
            )
            .map_err(|err| err.to_string())?;
        let fence = match &frame.primary_element {
            PrimaryPlaneElement::Swapchain(element)
                if !frame.is_empty
                    && (content == Content::Protected || synchronous || frame.needs_sync())
                    && !element.sync.is_reached() =>
            {
                Some(element.sync.clone())
            }
            _ => None,
        };
        // A modeset can block on an input fence even when KMS accepts it.
        // Keep one frame while the fence is pending so the cover timer can run.
        let ready = fence.is_none();
        self.frames.prepared = Some(PreparedFrame {
            content,
            prompt,
            rendered: frame::RenderedFrame::new(
                output,
                scene.windows,
                content,
                !frame.is_empty,
                frame.states,
            ),
            fence,
            deadline: now.saturating_add(self.fence_timeout),
        });
        Ok(if ready {
            PreparedState::Ready
        } else {
            PreparedState::Waiting
        })
    }

    pub(crate) fn discard_prepared(&mut self) {
        self.frames.prepared = None;
    }

    pub(crate) fn queue_redraw(&mut self) {
        self.frames.queue_redraw();
    }

    pub(crate) fn submit(&mut self) -> Result<frame::RenderedFrame, frame::RenderFailure> {
        self.frames.submit(|mode, content| {
            match mode {
                Submission::Queue => self.surface.queue_frame(content),
                Submission::Commit => self.surface.commit_frame(),
            }
            .map_err(|err| err.to_string().into())
        })
    }

    pub(crate) fn ready_to_render(&self, content: Content) -> bool {
        self.output_on() && self.frames.submission(content).is_some()
    }

    pub(crate) fn committed_synchronously(&self) -> bool {
        matches!(self.frames.pending_flip, Some(PendingFlip::Retired))
    }

    // The last known power state is a scheduling hint. A new lock still
    // needs its own successful KMS clear before it can acknowledge.
    pub(crate) fn was_off(&self) -> bool {
        self.power.off_on_active_seat(self.active)
    }

    pub(crate) fn output_on(&self) -> bool {
        self.active && self.power == OutputPower::On
    }

    pub(crate) fn can_blank(&self) -> bool {
        // A new cover may need fresh KMS confirmation while the output is
        // already dark. Only the active seat may issue the atomic clear.
        self.active
    }

    pub(crate) fn blank(&mut self) -> Result<(), smithay::backend::drm::DrmError> {
        self.surface.with_compositor(DrmCompositor::clear)?;
        self.discard_prepared();
        // clear retires the frame in Smithay. A queued event can still arrive
        // on this descriptor, so reserve its slot until the notifier drains it.
        if self.frames.pending_flip.is_some() {
            self.frames.pending_flip = Some(PendingFlip::Retired);
        }
        if self.power == OutputPower::On {
            self.power = OutputPower::Off;
        }
        Ok(())
    }

    pub(crate) fn request_wake(&mut self) -> bool {
        if self.power != OutputPower::On {
            self.power = OutputPower::WakeRequested;
        }
        self.wake_if_ready()
    }

    pub(crate) fn wake_if_ready(&mut self) -> bool {
        if self.active
            && self.power == OutputPower::WakeRequested
            && self.frames.pending_flip.is_none()
        {
            self.surface.reset_buffers();
            self.power = OutputPower::On;
            return true;
        }
        false
    }

    pub(crate) fn complete(&mut self) -> DrmFlip {
        self.frames.complete(|| self.surface.frame_submitted())
    }

    pub(crate) fn expire_flip(&mut self) {
        self.frames.expire_flip();
    }

    pub(crate) fn pause(&mut self) {
        self.active = false;
        self.discard_prepared();
        self.expire_flip();
        self.manager.pause();
    }

    pub(crate) fn activate(&mut self) -> Result<(), String> {
        self.manager
            .lock()
            .activate(false)
            .map_err(|err| err.to_string())?;
        self.surface.reset_buffers();
        self.frames.retired_fence = None;
        self.active = true;
        self.power = OutputPower::On;
        Ok(())
    }
}

// libinput reports the post-event count for this key across the seat.
fn seat_key_transition(state: KeyState, count: u32) -> Option<bool> {
    match (state, count) {
        (KeyState::Pressed, 1) => Some(true),
        (KeyState::Released, 0) => Some(false),
        _ => None,
    }
}

impl Devices {
    fn new(
        seat_session: LibSeatSession,
        session: LibSeatSessionNotifier,
        drm: DrmDeviceNotifier,
        seat: &str,
        crtc: crtc::Handle,
        interface: connector::Interface,
    ) -> Result<Self, Box<dyn Error>> {
        let mut input = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(
            seat_session.into(),
        );
        input
            .udev_assign_seat(seat)
            .map_err(|()| "libinput could not assign the seat")?;
        Ok(Self {
            session,
            drm,
            input,
            crtc,
            interface,
        })
    }

    pub(crate) fn register(
        self,
        handle: &LoopHandle<'_, Compositor>,
    ) -> Result<(), Box<dyn Error>> {
        let Self {
            session,
            drm,
            mut input,
            crtc,
            interface,
        } = self;
        handle.insert_source(
            LibinputInputBackend::new(input.clone()),
            move |event, (), compositor| {
                match event {
                    InputEvent::Keyboard { event } => {
                        if let Some(pressed) = seat_key_transition(event.state(), event.count()) {
                            compositor.state.seat_key();
                            compositor.key_at(event.key_code().raw(), pressed, read_lock_clocks());
                        } else {
                            // REQ-LOCK-005: a key the seat folds into another
                            // keyboard's state is still the user's activity.
                            compositor.idle_activity();
                        }
                    }
                    // REQ-LOCK-023: libinput serves a device attached at any
                    // time through this one source, in every lock phase.
                    InputEvent::DeviceAdded { .. } => compositor.state.device_added(),
                    InputEvent::DeviceRemoved { .. } => {}
                    // REQ-LOCK-005: pointer, touch and tablet input is activity.
                    _ => compositor.idle_activity(),
                }
            },
        )?;

        handle.insert_source(session, move |event, (), compositor| {
            let state: &mut State = &mut compositor.state;
            let now = read_lock_clocks();
            state.lock_clock(now);
            match event {
                SessionEvent::PauseSession => {
                    input.suspend();
                    state.pause_drm(now.monotonic);
                }
                SessionEvent::ActivateSession => {
                    if let Err(err) = input.resume() {
                        operational_warning!(
                            "libinput_resume_failed",
                            "libinput resume failed",
                            ?err
                        );
                    }
                    state.activate_drm();
                }
            }
        })?;

        let mut vblank = CrtcSequence::default();
        handle.insert_source(drm, move |event, metadata, compositor| match event {
            DrmEvent::VBlank(event_crtc) if event_crtc == crtc => {
                let time = presentation_sample(interface, metadata.as_ref().map(|m| m.time));
                let sequence = vblank.observe(metadata.as_ref().map(|m| m.sequence));
                let clocks = read_lock_clocks();
                compositor.state.lock_clock(clocks);
                compositor
                    .state
                    .complete_drm(clocks.monotonic, time, sequence);
            }
            DrmEvent::VBlank(_) => {}
            DrmEvent::Error(err) => {
                operational_warning!("drm_event_failed", "DRM event failed", %err);
            }
        })?;
        Ok(())
    }
}

/// Legacy DRM page-flip events carry the low 32 bits of the kernel's vblank
/// count. Track wraps in event order for this CRTC. Wraps before startup or
/// between observations a full counter period apart cannot be recovered.
#[derive(Default)]
struct CrtcSequence {
    last: u32,
    wraps: u32,
}

impl CrtcSequence {
    fn observe(&mut self, sequence: Option<u32>) -> u64 {
        let Some(sequence) = sequence else {
            // The presentation protocol reserves zero for an unknown count.
            return 0;
        };
        if sequence < self.last {
            self.wraps = self.wraps.wrapping_add(1);
        }
        self.last = sequence;
        (u64::from(self.wraps) << u32::BITS) | u64::from(sequence)
    }
}

// A virtual connector can complete as soon as the backend flushes a commit.
// Its event time is not a sample of a physical vblank. Use software pacing.
fn presentation_sample(
    interface: connector::Interface,
    stamp: Option<DrmEventTime>,
) -> Option<Duration> {
    match (interface, stamp) {
        (interface, Some(DrmEventTime::Monotonic(time)))
            if interface != connector::Interface::Virtual =>
        {
            Some(time)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;

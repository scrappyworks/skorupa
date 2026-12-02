use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use smithay::backend::renderer::sync::{Fence, Interrupted};

use super::*;
use crate::test_support::{connect, exchange};

#[derive(Debug)]
struct TestFence(Arc<AtomicBool>);

impl Fence for TestFence {
    fn is_signaled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn wait(&self) -> Result<(), Interrupted> {
        panic!("the event loop must poll a pending fence")
    }

    fn is_exportable(&self) -> bool {
        false
    }

    fn export(&self) -> Option<OwnedFd> {
        None
    }
}

fn prepared(content: Content) -> PreparedFrame {
    PreparedFrame {
        content,
        prompt: None,
        rendered: frame::RenderedFrame {
            damaged: true,
            ..frame::RenderedFrame::default()
        },
        fence: None,
        deadline: Duration::from_secs(1),
    }
}

#[test]
fn req_trust_017_a_cached_prompt_frame_stands_only_for_its_own_prompt() {
    let id = PromptId::new(3, 7, 11);
    let frame = PreparedFrame {
        prompt: Some(id),
        ..prepared(Content::Protected)
    };
    assert!(frame.fits(Some(id)));
    // Not for a bare cover, a replacement renderer, a fresh lock or another surface.
    for other in [
        None,
        Some(PromptId::new(4, 7, 11)),
        Some(PromptId::new(3, 8, 11)),
        Some(PromptId::new(3, 7, 12)),
    ] {
        assert!(!frame.fits(other));
    }
    assert!(prepared(Content::Protected).fits(None));
    assert!(!prepared(Content::Protected).fits(Some(id)));
}

#[test]
fn req_input_005_two_keyboards_share_one_seat_key_transition() {
    use KeyState::{Pressed, Released};

    // The same key goes down on A, down on B, up on A, then up on B.
    let events = [(Pressed, 1), (Pressed, 2), (Released, 1), (Released, 0)];
    let transitions: Vec<_> = events
        .into_iter()
        .filter_map(|(state, count)| seat_key_transition(state, count))
        .collect();
    assert_eq!(transitions, [true, false]);
}

#[test]
fn req_perf_013_lost_flip_allows_session_redraw_while_a_cover_still_needs_its_own_event() {
    let mut frames = DrmFrames {
        pending_flip: Some(PendingFlip::Awaited),
        ..DrmFrames::default()
    };
    assert_eq!(frames.submission(Content::Session), None);
    frames.expire_flip();

    // No event between successive ordinary submissions.
    for _ in 0..3 {
        frames.prepared = Some(prepared(Content::Session));
        frames
            .submit(|mode, content| {
                assert_eq!((mode, content), (Submission::Commit, Content::Session));
                Ok(())
            })
            .unwrap();
        assert_eq!(frames.submission(Content::Protected), None);
    }

    assert!(matches!(
        frames.complete::<&str>(|| panic!("commit_frame already retired the Smithay frame")),
        DrmFlip::Expired
    ));
    frames.prepared = Some(prepared(Content::Protected));
    frames
        .submit(|mode, _| {
            assert_eq!(mode, Submission::Queue);
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        frames.complete(|| Ok::<_, &str>(Some(Content::Protected))),
        DrmFlip::Presented(Content::Protected)
    ));
}

#[test]
fn req_perf_013_failed_synchronous_commit_keeps_the_original_event_pending() {
    let mut frames = DrmFrames {
        pending_flip: Some(PendingFlip::Expired),
        prepared: Some(prepared(Content::Session)),
        ..DrmFrames::default()
    };
    assert!(frames.submit(|_, _| Err("commit failed".into())).is_err());
    assert_eq!(frames.submission(Content::Protected), None);
    let mut reaped = false;
    let completion = frames.complete(|| {
        reaped = true;
        Ok::<_, &str>(Some(Content::Session))
    });
    assert!(reaped);
    assert!(matches!(completion, DrmFlip::Expired));
    assert_eq!(
        frames.submission(Content::Protected),
        Some(Submission::Queue)
    );
}

#[test]
fn req_perf_003_failed_submission_retries_only_a_queued_redraw() {
    for queued in [false, true] {
        let mut frames = DrmFrames {
            prepared: Some(prepared(Content::Session)),
            ..DrmFrames::default()
        };
        if queued {
            frames.queue_redraw();
        }
        let Err(failure) = frames.submit(|_, _| Err("commit failed".into())) else {
            panic!("submission unexpectedly succeeded");
        };
        assert_eq!(failure.redraw_needed, queued);
        assert!(frames.prepared.is_none());
    }
}

#[test]
fn req_perf_003_redraws_during_a_fence_wait_preserve_the_frame_until_submission() {
    let signaled = Arc::new(AtomicBool::new(false));
    let mut frames = DrmFrames {
        prepared: Some(PreparedFrame {
            fence: Some(SyncPoint::from(TestFence(signaled.clone()))),
            ..prepared(Content::Session)
        }),
        ..DrmFrames::default()
    };
    for _ in 0..3 {
        frames.queue_redraw();
        assert!(frames.prepared.as_ref().is_some_and(|frame| !frame.ready()));
    }
    signaled.store(true, Ordering::Relaxed);
    assert!(frames.prepared.as_ref().is_some_and(PreparedFrame::ready));
    let rendered = frames
        .submit(|mode, _| {
            assert_eq!(mode, Submission::Queue);
            Ok(())
        })
        .unwrap();
    assert!(rendered.redraw_needed);
}

#[test]
fn req_perf_013_stalled_session_fence_retires_buffers_at_the_deadline() {
    let deadline = Duration::from_secs(1);
    let mut frames = DrmFrames {
        prepared: Some(PreparedFrame {
            fence: Some(SyncPoint::from(TestFence(Arc::new(AtomicBool::new(false))))),
            ..prepared(Content::Session)
        }),
        ..DrmFrames::default()
    };
    assert_eq!(
        frames.poll_prepared(
            Content::Session,
            deadline.saturating_sub(Duration::from_nanos(1)),
            || { panic!("retired a buffer before the deadline") }
        ),
        Some(PreparedState::Waiting)
    );
    let mut resets = 0;
    assert_eq!(
        frames.poll_prepared(Content::Session, deadline, || resets += 1),
        None
    );
    assert_eq!(resets, 1);
    assert!(frames.prepared.is_none());
}

#[test]
fn req_perf_013_a_second_stall_waits_for_recovery_without_reallocating() {
    let now = Duration::from_secs(2);
    for recover_current in [false, true] {
        let retired = Arc::new(AtomicBool::new(false));
        let current = Arc::new(AtomicBool::new(false));
        let mut frames = DrmFrames {
            prepared: Some(PreparedFrame {
                fence: Some(SyncPoint::from(TestFence(current.clone()))),
                ..prepared(Content::Session)
            }),
            retired_fence: Some(SyncPoint::from(TestFence(retired.clone()))),
            ..DrmFrames::default()
        };
        assert_eq!(
            frames.poll_prepared(Content::Session, now, || panic!("unbounded buffer reset")),
            Some(PreparedState::Stalled)
        );
        if recover_current {
            current.store(true, Ordering::Relaxed);
            assert_eq!(
                frames.poll_prepared(Content::Session, now, || panic!("discarded a ready frame")),
                Some(PreparedState::Ready)
            );
        } else {
            retired.store(true, Ordering::Relaxed);
            assert_eq!(frames.poll_prepared(Content::Session, now, || {}), None);
        }
    }
}

#[test]
fn req_lock_011_prepared_cover_polls_its_fence_without_waiting() {
    let signaled = Arc::new(AtomicBool::new(false));
    let frame = PreparedFrame {
        fence: Some(SyncPoint::from(TestFence(signaled.clone()))),
        ..prepared(Content::Protected)
    };
    let mut frames = DrmFrames {
        prepared: Some(frame),
        ..DrmFrames::default()
    };
    assert_eq!(
        frames.poll_prepared(Content::Protected, Duration::MAX, || panic!(
            "retired lock cover"
        )),
        Some(PreparedState::Waiting)
    );
    signaled.store(true, Ordering::Relaxed);
    assert_eq!(
        frames.poll_prepared(Content::Protected, Duration::MAX, || panic!(
            "retired lock cover"
        )),
        Some(PreparedState::Ready)
    );
}

fn render_session(state: &mut State) -> frame::RenderedFrame {
    let crate::state::Backend::Headless(backend) = &mut state.backend else {
        unreachable!()
    };
    let scene = frame::Scene {
        windows: &state.windows,
        placements: &state.placements,
        trusted: None,
    };
    let elements = frame::elements(backend.renderer(), &state.output, scene);
    let (damaged, states) = backend.render(&elements).unwrap();
    frame::RenderedFrame::new(
        &state.output,
        &state.windows,
        Content::Session,
        damaged,
        states,
    )
}

fn present_session_frame(
    state: &mut State,
    rendered: frame::RenderedFrame,
    stamp: Duration,
    sequence: u64,
) {
    use skorupa_compositor_core::frame_clock::{Event, RenderOutcome};
    // Mirror the queued submission before exercising the KMS completion and
    // the feedback that the client receives over its real Wayland connection.
    let mut pacer = state.pacer.clone();
    for event in [
        Event::QueueRedraw,
        Event::Redraw { now: stamp },
        Event::Rendered {
            now: stamp,
            outcome: RenderOutcome::Submitted,
            animations_remain: false,
        },
    ] {
        pacer = pacer.step(event).0;
    }
    state.pacer = pacer;
    state.pending_feedback = rendered.feedback;
    state.presented_drm(
        stamp + Duration::from_millis(1),
        Some(stamp),
        sequence,
        Content::Session,
    );
}

#[test]
fn req_api_001_output_membership_follows_the_prepared_frame_across_a_fence() {
    use wayland_client::protocol::wl_shm;

    let mut compositor = Compositor::new(Config {
        output_size: (4, 4),
        ..Config::default()
    })
    .unwrap();
    let mut client = connect(&mut compositor);
    let window = client.create_window();
    exchange(&mut compositor, &mut client);
    let buffer = client.buffer(4, 4, wl_shm::Format::Xrgb8888, 0xffff_0000);
    client.commit(&window, Some(&buffer));
    exchange(&mut compositor, &mut client);

    let prepared = render_session(&mut compositor.state);
    window.surface.attach(None, 0, 0);
    window.surface.commit();
    exchange(&mut compositor, &mut client);
    compositor
        .state
        .update_primary_scanout_output(&prepared.states);
    exchange(&mut compositor, &mut client);
    assert!(client.data.on_output(&window.surface));

    let next = render_session(&mut compositor.state);
    compositor.state.update_primary_scanout_output(&next.states);
    exchange(&mut compositor, &mut client);
    assert!(!client.data.on_output(&window.surface));
}

#[test]
fn req_perf_015_reset_preserves_confirmed_feedback_after_a_fence_wait() {
    check_feedback_after_completed_flip(|state| {
        state.reset_frame_clock(Duration::from_millis(1002));
    });
}

#[test]
fn req_perf_015_lock_preserves_feedback_confirmed_before_covering_the_session() {
    check_feedback_after_completed_flip(|state| {
        state.set_session_visible(false, Duration::from_millis(1002));
    });
}

fn check_feedback_after_completed_flip(retire: fn(&mut State)) {
    use std::time::Duration;
    use wayland_client::protocol::wl_shm;

    let mut compositor = Compositor::new(Config {
        output_size: (4, 4),
        ..Config::default()
    })
    .unwrap();
    let mut client = connect(&mut compositor);
    let window = client.create_window();
    exchange(&mut compositor, &mut client);
    let first = client.buffer(4, 4, wl_shm::Format::Xrgb8888, 0xffff_0000);
    let second = client.buffer(4, 4, wl_shm::Format::Xrgb8888, 0xff00_ff00);
    client.commit(&window, Some(&first));
    exchange(&mut compositor, &mut client);

    let signaled = Arc::new(AtomicBool::new(false));
    let mut frames = DrmFrames {
        prepared: Some(PreparedFrame {
            rendered: render_session(&mut compositor.state),
            fence: Some(SyncPoint::from(TestFence(signaled.clone()))),
            ..prepared(Content::Session)
        }),
        ..DrmFrames::default()
    };
    client.commit(&window, Some(&second));
    exchange(&mut compositor, &mut client);
    frames.queue_redraw();
    signaled.store(true, Ordering::Relaxed);
    let first = frames.submit(|_, _| Ok(())).unwrap();
    let first_stamp = Duration::from_millis(999);
    let mut vblank = CrtcSequence::default();
    present_session_frame(
        &mut compositor.state,
        first,
        first_stamp,
        vblank.observe(Some(u32::MAX)),
    );
    exchange(&mut compositor, &mut client);
    assert_eq!(client.data.discarded, 0);
    assert_eq!(client.data.presented.len(), 1);

    let second = render_session(&mut compositor.state);
    // KMS has already shown this frame but the pacer holds its feedback.
    let second_stamp = first_stamp + Duration::from_millis(1);
    present_session_frame(
        &mut compositor.state,
        second,
        second_stamp,
        vblank.observe(Some(0)),
    );
    retire(&mut compositor.state);
    exchange(&mut compositor, &mut client);
    assert_eq!(
        client
            .data
            .presented
            .iter()
            .map(|feedback| (feedback.sequence, feedback.time, feedback.flags))
            .collect::<Vec<_>>(),
        [
            (u64::from(u32::MAX), first_stamp, 0),
            (1 << 32, second_stamp, 0)
        ]
    );
}

#[test]
fn req_perf_012_virtual_connector_uses_software_pacing_even_with_a_kernel_stamp() {
    use connector::Interface::{EmbeddedDisplayPort, Virtual};
    let stamp = Duration::from_secs(1);
    assert_eq!(
        presentation_sample(Virtual, Some(DrmEventTime::Monotonic(stamp))),
        None
    );
    assert_eq!(
        presentation_sample(EmbeddedDisplayPort, Some(DrmEventTime::Monotonic(stamp))),
        Some(stamp)
    );
    assert_eq!(
        presentation_sample(
            EmbeddedDisplayPort,
            Some(DrmEventTime::Realtime(std::time::UNIX_EPOCH))
        ),
        None
    );
    assert_eq!(presentation_sample(EmbeddedDisplayPort, None), None);
}

#[test]
fn req_perf_015_missing_flip_metadata_preserves_the_vblank_counter() {
    let mut vblank = CrtcSequence::default();
    let sequences = [
        Some(u32::MAX - 1),
        None,
        Some(u32::MAX),
        Some(0),
        None,
        Some(0),
        Some(2),
    ];
    let observed = sequences.map(|low| vblank.observe(low));
    assert_eq!(
        observed,
        [
            u64::from(u32::MAX - 1),
            0,
            u64::from(u32::MAX),
            1 << 32,
            0,
            1 << 32,
            (1 << 32) + 2
        ]
    );
}

#[test]
fn req_lock_010_only_the_active_seat_rechecks_a_dark_output_immediately() {
    for power in [OutputPower::Off, OutputPower::WakeRequested] {
        assert!(power.off_on_active_seat(true));
        assert!(!power.off_on_active_seat(false));
    }
    assert!(!OutputPower::On.off_on_active_seat(true));
}

#[test]
fn req_perf_003_mode_selection_keeps_raw_refresh_and_skips_invalid_timings() {
    let raw = drm_ffi::drm_mode_modeinfo {
        clock: 148_352,
        hdisplay: 1920,
        vdisplay: 1080,
        htotal: 2200,
        vtotal: 1125,
        ..drm_ffi::drm_mode_modeinfo::default()
    };
    let preferred = ModeTypeFlags::PREFERRED.bits();
    let invalid = DrmMode::from(drm_ffi::drm_mode_modeinfo {
        htotal: 0,
        type_: preferred,
        ..raw
    });
    let usable = DrmMode::from(raw);
    // REQ-LAYOUT-018: a mode preferred by KMS must fit the layout as well.
    for (w, h) in [(16_385, 1080), (1920, 16_385)] {
        let oversized = DrmMode::from(drm_ffi::drm_mode_modeinfo {
            hdisplay: w,
            vdisplay: h,
            htotal: w + 20,
            vtotal: h + 20,
            type_: preferred,
            ..raw
        });
        assert_eq!(select_mode(&[oversized, usable]).unwrap().0, usable);
    }
    assert!(select_mode(&[invalid]).is_none());
    let (chosen, interval) = select_mode(&[invalid, usable]).unwrap();
    assert_eq!(chosen, usable);
    assert_eq!(Mode::from(chosen).refresh, 59_940);
    assert_eq!(interval, Duration::from_nanos(16_683_294));

    let faster = DrmMode::from(drm_ffi::drm_mode_modeinfo {
        clock: 148_500,
        type_: preferred,
        ..raw
    });
    assert_eq!(select_mode(&[usable, faster]).unwrap().0, faster);
}

#[test]
fn req_api_010_applied_attachment_is_checked_before_the_renderer_consumes_it() {
    use smithay::backend::renderer::utils::with_renderer_surface_state;
    use smithay::wayland::compositor::{
        BufferAssignment, CompositorHandler, SurfaceAttributes, with_states,
    };
    use wayland_client::protocol::{wl_shm, wl_surface};

    let mut compositor = Compositor::new(Config {
        output_size: (2, 2),
        ..Config::default()
    })
    .unwrap();
    let mut client = connect(&mut compositor);
    let window = client.create_window();
    exchange(&mut compositor, &mut client);
    let buffer = client.buffer(2, 2, wl_shm::Format::Xrgb8888, 0xff00_ff00);
    client.commit(&window, Some(&buffer));
    exchange(&mut compositor, &mut client);

    // Exercise the applied-state boundary independently of the pre-commit hook.
    let surface = compositor.state.windows[0].toplevel.wl_surface().clone();
    let resource =
        with_renderer_surface_state(&surface, |state| (**state.buffer().unwrap()).clone()).unwrap();
    compositor.state.config.max_buffer_size = (1, 1);
    with_states(&surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .buffer = Some(BufferAssignment::NewBuffer(resource));
    });
    compositor.state.commit(&surface);
    exchange(&mut compositor, &mut client);
    let error = client
        .protocol_error()
        .expect("applied buffer must be checked");
    assert_eq!(error.object_interface, "wl_surface");
    assert_eq!(error.code, wl_surface::Error::InvalidSize as u32);
}

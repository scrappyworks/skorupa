# Hardware performance: keyboard workspace switch

This is the first measurement protocol for [REQ-PERF-001, REQ-PERF-002
and REQ-PERF-009](requirements.md#perf-speed), not a result or the full
hardware gate. Start with one action: switch between two populated workspaces
using the keyboard. Use a dedicated test rig with no live user session
([REQ-OPS-012](requirements.md#ops-verification-build-and-deployment)). Do not
take over a desktop in use.

## Match the sessions

1. Use the same laptop, panel, fixed refresh, resolution, scale, display brightness,
   power profile, charger and software stack. Disable VRR in both sessions and
   keep the panel warm. Record both actual modes, not just the requested ones.
   Run the first comparison at 2560×1600 at 180 Hz on the ROG Flow Z13 GZ302EA.
   The tested panel advertises native fixed modes at 60 and 180 Hz. If the rig
   has no qualified fixed 120 Hz mode for both compositors, record 120 Hz as
   blocked. VRR at a 120 Hz cadence is not fixed 120 Hz; neither is a headless
   output set to 120 Hz.
2. Compare the candidate commit on its DRM backend with upstream niri
   [`v26.04`](https://github.com/niri-wm/niri/tree/v26.04) (commit
   `8ed0da44d974c32c6877d2f4630c314da0717ecb`), not a newer build whose version
   string starts with `26.04`. On the test session `niri msg --json version`
   reports the running version and `niri msg --json outputs` reports the
   selected mode, scale and VRR state. Check the candidate's active KMS mode
   separately. The candidate currently uses the preferred usable mode and scale 1;
   match niri to those settings for the first run.
3. Run two instances of the same native Wayland test client, one per
   workspace, with static opaque buffers: a dark field in workspace 1, a light
   field in workspace 2. Open them one at a time; in niri, select the empty second
   workspace before opening the second client. Keep the same buffer geometry
   and pixel formats, and verify that both fields cover the physical sample
   point. Remove panels, overlays and extra clients. Keep the cursor out of the
   sample area and match the scanout/composition path; report it if it differs.
   In the dedicated niri config, use `window-rule { open-maximized-to-edges true; }`
   and set layout gaps to zero with focus ring, border and shadow off. Check the
   geometry in both sessions; use `niri validate --config <profile>` to validate
   the dedicated configuration without reloading any session.
4. Use `Super+1` and `Super+2` in both sessions, from the opposite workspace
   each time. Verify both transitions before starting. The [guest session
   fixture](../tests/vm/session.py) shows the action with two visually distinct
   Wayland windows; [the VM check](vm.md) is a functional rehearsal only. It
   does not use a physical panel or measure latency. Start with animations off
   in niri (`animations { off; }`) to match the current instantaneous switch.
   Keep any animated runs in a separate series. The guest probe demonstrates
   the setup but is not a calibrated dark/light client for the optical test.

## Input to visible response (REQ-PERF-001)

- Use a USB HID trigger that sends the actual shortcut and emits a marker when
  it supplies the decisive digit press to the host. Record that marker and a
  photodiode on the same acquisition clock; document the marker's relationship
  to the USB report and the timing uncertainty. A software-injected shortcut,
  receipt by a client, or the end of a render is not the start or end of this
  measurement.
- Mount the diode at a fixed physical pixel patch away from window edges. Hold
  brightness and diode position fixed between sessions. Calibrate settled dark
  and light levels, choose a fixed crossing threshold (for example their
  midpoint), and record the time from the marker to the first qualified
  crossing. Use the same threshold, filtering and crossing rule for both arms.
  Report dark-to-light and light-to-dark separately: panel response can differ.
- Warm up each session, then alternate matched blocks of baseline (A) and
  candidate (B), balancing order (e.g. ABBA, BAAB). Replay the same frozen
  trigger schedule per matched pair, with pauses long enough for settling and
  jitter to sample different phases of the refresh interval. Reserve cold/idle
  runs for a separate experiment.
- Freeze the block count, trial deadline and validity rules before comparison.
  Keep failed switches and no-crossing timeouts as outcomes, not discarded
  outliers. Flag invalid acquisitions (for example a missing trigger marker)
  separately. Report valid, timed-out and invalid counts, p50/p95/p99 per arm,
  and candidate-minus-niri differences with uncertainty, resampling matched
  blocks rather than individual trials. If there are too few samples or
  censoring prevents a tail estimate, report it as inconclusive. Agree on the
  acceptance margins under O-16 before using the comparison as a pass gate.

## Frame deadlines (REQ-PERF-002)

The instantaneous switch has no sequence of animation frames to pace. Its
first changed frame is useful, but a long interval since the last flip of a
static workspace is not a missed deadline. Wait for a matched animated
workload before attempting a frame-deadline comparison.

On the rig, validate an output-level trace against a known paced sequence and
verify the output/CRTC, monotonic clock, fixed mode and lack of trace loss.
Record input and transition bounds, the target vblank and the actual completion
for each expected changed frame, including targets for frames that never arrive.
Count deadlines without their expected changed frame on time, excluding idle
intervals and times when no new frame was scheduled. Define the same expected
transition and counting rule for both arms. If the trace only has completed
flips, report vblank gaps inside the active transition as cadence evidence;
without the expected-frame schedule those gaps are not a missed-deadline count.
`wp_presentation` is per-client-commit feedback, so it can check client pacing
but cannot account for all compositor-only frames or prove photon timing.

Keep a run manifest with both revisions, binaries/configuration, hardware,
mode and trial schedule; retain raw marker, diode and trace data plus per-trial
outcomes and exclusions. Store measurements with the experiment tracker. Report
which refresh rates and scenarios actually ran and why any were blocked.

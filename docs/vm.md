# Skorupa in a NixOS VM

The VM boots the Skorupa compositor on one virtio-gpu KMS output in a logind
session. It uses software GLES, opens two xdg-shell test windows as an unprivileged
user, and switches between their workspaces by sending keys to the virtual
keyboard. The test checks the colors on the guest output and verifies that
the selected window receives the typed key. The VM stores its screenshots
in the check output.

Run one VM check at a time. These commands use the default x86-64 guest.

```sh
nix build .#checks.x86_64-linux.vm-session --print-build-logs
```

```sh
nix build .#checks.x86_64-linux.vm-logind --print-build-logs
```

```sh
nix build .#checks.x86_64-linux.vm-lock-session --print-build-logs
```

For an interactive console, build
`checks.x86_64-linux.vm-session.driverInteractive` and run
`result/bin/nixos-test-driver`. Use `start_all()` at its prompt to boot the
guest or `test_script()` to launch both windows and exercise the switches.
The normal compositor binary still defaults to headless and opens a DRM
seat only with `--drm`.

## Sleep probes

The logind check uses the guest's real systemd and D-Bus. It replaces the
suspend job with a controlled failure so the test can observe the ordering
without depending on a kernel wakeup. The delay inhibitor survives a
SIGKILL of the user bridge and reaches its replacement as a stored file
descriptor. A second inhibitor requested while preparing for sleep returns
`org.freedesktop.login1.OperationInProgress`. The failed job emits
`PrepareForSleep(false)` with `PreparingForSleep` false, and the preflight
rejects a one-second delay. The guest's test polkit rule grants only its test
user permission to take the delay inhibitor.

## PAM reference

```sh
nix build --no-link .#checks.x86_64-linux.vm-pam-oracle --print-build-logs
```

This checks real Linux-PAM against `pam_unix` and an account policy that
always denies. The account check rejects both account expiry and password
expiry even when password authentication succeeds. The harness generates its
fixture password inside the guest and passes it through stdin. It is an
independent reference, not a test of Skorupa's worker or unlock path.

To qualify a disposable adapter probe, import `tests/vm/pam-oracle.nix` with
`{ inherit pkgs; candidate = probePackage; }` using the flake's pinned
package set. The executable receives `SERVICE USER authenticate [acct_mgmt]`
and a guest-generated ASCII fixture password on stdin followed by LF. It
reports 0 for success, 1 for policy denial, and 2 for unavailability. The
guest checks an injected account-module fault must report 2, independently
of `pamtester`, which uses 1 for any failed operation. Status comparison
cannot prove the candidate issued particular calls or returned raw PAM codes.
The guest scans captured stdout/stderr for exact fixture password bytes; it
does not inspect guest logs or dumps. The harness times out the direct
probe process; probes must not leave helpers running between cases. This
interface is only for test probes, not the worker protocol or a memory test.

For a standalone `pwcheck` executable, pass `worker = workerPackage` instead
of `candidate`. The executable receives the fixture service and user as
arguments and the connected end of a private Unix stream as stdin. Only the
binary password frame crosses that stream; the harness keeps the peer open
and half-closes its write side for complete requests. The transport control
sends EOF after the worker reads the frame, without inspecting its bytes.
The VM does not infer when the worker polls for EOF; a deterministic Rust
socket test delivers EOF at the readiness wait and a second checks timeout
rather than an immediate nonblocking error when EOF never arrives.
The executable uses `WorkerOutcome` exit codes, sends the same value as the
only byte on the stream (a peer that left bytes unread may see a reset
instead, only for unavailable), and must return before the
harness's 15-second process limit, including on missing EOF. The transport
fixture uses a secret-free PAM auth marker: a complete request must trigger
it, while a malformed frame, truncated frame, second frame or missing EOF
must not. This checks authentication dispatch, not `pam_start`; the Rust
worker test records every backend operation. The guest also checks a missing
service despite a working `other` stack (the marker must remain absent),
and nominal PAM success without a password prompt. Auth-only controls run on `pamtester` only.
`vm-pam-oracle` itself does not supply a worker; `vm-pwcheck` runs the same
cases against the real `skorupa-pwcheck` and its Linux-PAM backend:

```sh
nix build --no-link .#checks.x86_64-linux.vm-pwcheck --print-build-logs
```

## pwcheck socket

```sh
nix build --no-link .#checks.x86_64-linux.vm-pwcheck-socket --print-build-logs
```

The guest imports `nixosModules.pwcheck` (`lock/nixos/pwcheck.nix`) for the
synthetic user `probe` and its explicit `skorupa-lock` stack in `/etc/skorupa/pam.d`. As
`probe`, a correct password gets reply byte 0, a wrong one 1, a malformed
frame 2, and a correct retry after a denial 0 again; another user cannot
connect. The test reads the unit's `User`, capability sets and
`NoNewPrivileges`; it does not inspect the short-lived worker process.

## Lock to unlock through PAM

```sh
nix build --no-link .#checks.x86_64-linux.vm-authd-session --print-build-logs
```

The DRM compositor locks at start and sends challenges to
the real `skorupa-authd`, which judges against the installed
`skorupa-pwcheck` socket and the module's explicit `skorupa-lock` stack. A
gateway between them sends each challenge to `skorupa-authd` with its credential
channel as a descriptor. Until `lock/ui` exists, a guest helper writes the
frame to a per-attempt connection on `credential-N.sock` and the gateway
passes that connection on. A wrong
password yields a denied verdict and the session stays locked; the correct
password on the next attempt yields a granted verdict and `Unlocked`. After a
relock, the correct password for an expired account is denied. With the
expiry lifted but the `pwcheck` socket stopped, it is still denied; it unlocks
once the socket is back.

## Session lock

The lock guest uses the DRM compositor with a scripted broker attached through
an inherited socket pair. It checks the pixels on the guest output, input
delivery to ordinary Wayland windows, and the effect of denials, stale verdicts,
current grants and a broker disconnect. A fault probe measures the lock budget
in the guest and checks the disabled connector in sysfs. A key requests wake
before the probe releases the old completion. Authentication remains fenced
until a separate completion for the fresh cover. A VT switch also checks that
a verdict opened before seat loss cannot restore the session.

The guest also switches between two ordinary workspaces while withholding an
earlier flip event. It checks each workspace on the KMS output before releasing
the event. After the watchdog expires, ordinary frames can use a synchronous
commit. The original event cannot acknowledge a later lock cover.

A permanently missing completion keeps a successfully disabled output dark
until the DRM session is recreated. After failed blanking attempts, input or
DRM progress can rearm the bounded retry. The deadline relies on a responsive
kernel and renderer.

The broker and simulated logind bridge notification belong to the test fixture.
The trusted lock surface, PAM, the production session launcher and physical
suspend/resume have their own integration work.

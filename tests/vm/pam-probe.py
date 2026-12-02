"""Independent Linux-PAM reference for the REQ-AUTH-005/006 VM fixtures."""

from array import array
from contextlib import ExitStack
from enum import Enum, IntEnum, auto
import fcntl
import os
from pathlib import Path
import secrets
import selectors
import socket
import struct
import subprocess
import sys
import termios
import time

pamtester = sys.argv[1]
shadow = Path(sys.argv[2])
mode, executable = sys.argv[3:] if len(sys.argv) > 3 else (None, None)
if mode not in (None, "--candidate", "--worker"):
    raise SystemExit("unexpected PAM test target")
user = "probe"
unix = "skorupa-oracle-unix"
deny = "skorupa-oracle-deny"
fault = "skorupa-oracle-fault"


class Eof(Enum):
    BEFORE_START = auto()
    AFTER_FRAME = auto()
    NEVER = auto()


class Outcome(IntEnum):
    ACCEPTED = 0
    DENIED = 1
    UNAVAILABLE = 2


def change(tool: str, *args: str, data: str | None = None) -> None:
    subprocess.run(
        [shadow / tool, *args],
        input=data,
        stdin=subprocess.DEVNULL if data is None else None,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        text=True,
        check=True,
        timeout=15,
    )


def expect(
    label: str,
    service: str,
    token: str,
    *,
    account: bool,
    expected: Outcome,
    fixture_password: str | None = None,
) -> None:
    operations = ["authenticate", "acct_mgmt"] if account else ["authenticate"]
    status = subprocess.run(
        [pamtester, service, user, *operations],
        input=token + "\n",
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        text=True,
        check=False,
        timeout=15,
    ).returncode
    # pamtester reports 1 for both policy denial and operational failure.
    # A signal or timeout is not a result from PAM.
    expected_oracle = int(expected != Outcome.ACCEPTED)
    if status != expected_oracle:
        raise AssertionError((label, operations, status, expected_oracle))
    if mode is None or (mode == "--worker" and not account):
        print(f"{label}: {','.join(operations)} -> {status}")
        return

    supplied = token.encode("ascii")
    canaries = (supplied, (fixture_password or token).encode("ascii"))
    if mode == "--worker":
        expect_process(service, [], frame(supplied), label, expected, canaries)
    else:
        expect_process(service, operations, supplied + b"\n", label, expected, canaries)
    print(f"{label}: {','.join(operations)} -> oracle={status}, target={int(expected)}")


def frame(token: bytes) -> bytes:
    return struct.pack("<IBB", len(token) + 2, 1, 3) + token


def finish_frame(peer, source, trial, deadline):
    # Wait until the worker consumes the frame without copying its bytes.
    # The Rust deadline tests cover the order of the actual EOF poll.
    queued = array("i", [0])
    with selectors.DefaultSelector() as selector:
        pidfd = os.pidfd_open(trial.pid)
        try:
            selector.register(pidfd, selectors.EVENT_READ)
            while (remaining := deadline - time.monotonic()) > 0:
                fcntl.ioctl(source, termios.FIONREAD, queued)
                if queued[0] == 0:
                    peer.shutdown(socket.SHUT_WR)
                    return
                if selector.select(min(remaining, 0.005)):
                    raise AssertionError("worker exited before reading the frame")
        finally:
            os.close(pidfd)
    raise AssertionError("worker did not read the frame before the deadline")


def expect_process(service, operations, payload, label, expected, canaries, *,
                   eof=Eof.BEFORE_START):
    # Merge the streams only for the canary check. Never copy them to the VM log.
    # Bound output as well as elapsed time even when the executable misbehaves.
    limit = 4096
    deadline = time.monotonic() + 15
    output = bytearray()
    with ExitStack() as resources:
        stdin = subprocess.PIPE
        if mode == "--worker":
            peer, stdin = socket.socketpair()
            resources.enter_context(peer)
            resources.enter_context(stdin)
            peer.settimeout(1)
            peer.sendall(payload)
            if eof == Eof.BEFORE_START:
                peer.shutdown(socket.SHUT_WR)
        trial = resources.enter_context(subprocess.Popen(
            [executable, service, user, *operations],
            stdin=stdin,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        ))
        try:
            if mode == "--worker":
                if eof == Eof.AFTER_FRAME:
                    finish_frame(peer, stdin, trial, deadline)
                stdin.close()
            else:
                trial.stdin.write(payload)
                trial.stdin.close()
            with selectors.DefaultSelector() as selector:
                selector.register(trial.stdout, selectors.EVENT_READ)
                while True:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not selector.select(remaining):
                        raise AssertionError((label, operations, "target timeout"))
                    chunk = os.read(trial.stdout.fileno(), limit + 1 - len(output))
                    if not chunk:
                        break
                    output.extend(chunk)
                    if len(output) > limit:
                        raise AssertionError((label, operations, "target output limit"))
            status = trial.wait(timeout=max(0, deadline - time.monotonic()))
            if mode == "--worker":
                # REQ-AUTH-006: the peer gets the outcome as the only byte.
                # Linux resets instead if the worker left request bytes unread,
                # which only an unavailable outcome may do.
                reply = b""
                try:
                    while chunk := peer.recv(2 - len(reply)):
                        reply += chunk
                        if len(reply) > 1:
                            break
                except ConnectionResetError:
                    reply = None
                if reply != bytes([status]) and not (
                    reply is None and status == Outcome.UNAVAILABLE
                ):
                    raise AssertionError((label, operations, "reply", reply, status))
        finally:
            if trial.poll() is None:
                trial.kill()
    if any(canary in output for canary in canaries):
        raise AssertionError("target output contained the fixture secret")
    # Only 1 counts as a reported denial, and only 2 as reported unavailability.
    # A signal or an unexpected status never matches an expected outcome.
    if status != expected:
        raise AssertionError((label, operations, status, expected))


# The oracle cases must select the intended PAM services, not `other`.
for service in (unix, deny, fault):
    if not (Path("/etc/pam.d") / service).is_file():
        raise AssertionError(("missing fixture service", service))

password = secrets.token_hex(16)
change("chpasswd", data=f"{user}:{password}\n")
expect("active account", unix, password, account=True, expected=Outcome.ACCEPTED)
expect(
    "wrong password",
    unix,
    password + "0",
    account=True,
    expected=Outcome.DENIED,
    fixture_password=password,
)

if mode == "--worker":
    secret = password.encode("ascii")
    valid = frame(secret)
    transport = "skorupa-oracle-transport"
    invoked = Path("/run/skorupa-pam-auth-transport")
    invoked.unlink(missing_ok=True)
    expect_process(
        transport, [], valid, "late EOF auth marker control", Outcome.ACCEPTED, (secret,),
        eof=Eof.AFTER_FRAME,
    )
    if not invoked.is_file():
        raise AssertionError("the transport fixture's PAM auth marker did not run")
    invoked.unlink()
    for label, request, eof, canaries in (
        ("invalid version", valid[:4] + b"\xff" + valid[5:], Eof.BEFORE_START, (secret,)),
        ("premature EOF", valid[:-1], Eof.BEFORE_START, (secret, secret[:-1])),
        ("second request", valid + valid, Eof.BEFORE_START, (secret,)),
        ("missing EOF", valid, Eof.NEVER, (secret,)),
    ):
        expect_process(transport, [], request, label, Outcome.UNAVAILABLE, canaries, eof=eof)
        if invoked.exists():
            raise AssertionError((label, "rejected request reached PAM authentication"))
        print(f"{label}: worker={Outcome.UNAVAILABLE.value}, PAM auth not invoked")
    absent = "skorupa-oracle-missing"
    if (Path("/etc/pam.d") / absent).exists():
        raise AssertionError("the missing-service test unexpectedly has a service")
    invoked = Path("/run/skorupa-pam-auth-fallback")
    invoked.unlink(missing_ok=True)
    expect("oracle fallback control", absent, password, account=False, expected=Outcome.ACCEPTED)
    if not invoked.is_file():
        raise AssertionError("the oracle did not invoke the PAM fallback stack")
    invoked.unlink()
    expect_process(absent, [], valid, "missing service", Outcome.UNAVAILABLE, (secret,))
    if invoked.exists():
        raise AssertionError("worker invoked the PAM fallback stack")
    print(f"missing service: worker={Outcome.UNAVAILABLE.value}")

    # REQ-AUTH-005: Linux-PAM falls back per group. pamtester runs `other`'s
    # account checks for a stack without one; the worker has no `other`.
    auth_only = "skorupa-oracle-auth-only"
    expect_process(auth_only, [], valid, "stack without account", Outcome.DENIED, (secret,))
    print(f"stack without account: worker={Outcome.DENIED.value}")

    no_prompt = "skorupa-oracle-no-prompt"
    if not (Path("/etc/pam.d") / no_prompt).is_file():
        raise AssertionError("the no-prompt test is missing its named service")
    invoked = Path("/run/skorupa-pam-auth-no-prompt")
    invoked.unlink(missing_ok=True)
    expect("oracle no-prompt control", no_prompt, password, account=False, expected=Outcome.ACCEPTED)
    if not invoked.is_file():
        raise AssertionError("the oracle did not invoke the no-prompt stack")
    invoked.unlink()
    expect_process(no_prompt, [], valid, "no password prompt", Outcome.UNAVAILABLE, (secret,))
    if not invoked.is_file():
        raise AssertionError("worker did not invoke the no-prompt stack")
    invoked.unlink()
    print(f"no password prompt: worker={Outcome.UNAVAILABLE.value}")

# Negative controls: removing acct_mgmt would turn these into false grants.
expect("policy denial", deny, password, account=False, expected=Outcome.ACCEPTED)
expect("policy denial", deny, password, account=True, expected=Outcome.DENIED)

# An account-module infrastructure failure must not be reported as denial.
expect("account fault", fault, password, account=False, expected=Outcome.ACCEPTED)
expect("account fault", fault, password, account=True, expected=Outcome.UNAVAILABLE)

change("chage", "--expiredate", "1", user)
expect("expired account", unix, password, account=False, expected=Outcome.ACCEPTED)
expect("expired account", unix, password, account=True, expected=Outcome.DENIED)

change("chage", "--expiredate", "-1", "--lastday", "0", user)
expect("expired password", unix, password, account=False, expected=Outcome.ACCEPTED)
expect("expired password", unix, password, account=True, expected=Outcome.DENIED)

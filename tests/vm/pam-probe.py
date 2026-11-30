"""Independent Linux-PAM reference for the REQ-AUTH-005 VM fixtures."""

from enum import IntEnum
import os
from pathlib import Path
import secrets
import selectors
import subprocess
import sys
import time

pamtester = sys.argv[1]
shadow = Path(sys.argv[2])
candidate = sys.argv[3] if len(sys.argv) > 3 else None
user = "probe"
unix = "skorupa-oracle-unix"
deny = "skorupa-oracle-deny"
fault = "skorupa-oracle-fault"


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
    if candidate is None:
        print(f"{label}: {','.join(operations)} -> {status}")
        return

    expect_candidate(
        service,
        operations,
        token.encode("ascii"),
        label,
        int(expected),
        fixture_password=(fixture_password or token).encode("ascii"),
    )
    print(f"{label}: {','.join(operations)} -> oracle={status}, candidate={int(expected)}")


def expect_candidate(service, operations, token, label, expected, *, fixture_password):
    # Merge the streams only for the canary check. Never copy them to the VM log.
    # Bound output as well as elapsed time even when the probe misbehaves.
    limit = 4096
    deadline = time.monotonic() + 15
    output = bytearray()
    with subprocess.Popen(
        [candidate, service, user, *operations],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    ) as trial:
        try:
            trial.stdin.write(token + b"\n")
            trial.stdin.close()
            with selectors.DefaultSelector() as selector:
                selector.register(trial.stdout, selectors.EVENT_READ)
                while True:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not selector.select(remaining):
                        raise AssertionError((label, operations, "candidate timeout"))
                    chunk = os.read(trial.stdout.fileno(), limit + 1 - len(output))
                    if not chunk:
                        break
                    output.extend(chunk)
                    if len(output) > limit:
                        raise AssertionError((label, operations, "candidate output limit"))
            status = trial.wait(timeout=max(0, deadline - time.monotonic()))
        finally:
            if trial.poll() is None:
                trial.kill()
    if token in output or fixture_password in output:
        raise AssertionError("candidate output contained the fixture secret")
    # Only 1 counts as a reported denial, and only 2 as reported unavailability.
    # A signal or an unexpected status never matches an expected outcome.
    if status != expected:
        raise AssertionError((label, operations, status, expected))

# Missing services must not fall back to PAM's `other` stack.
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

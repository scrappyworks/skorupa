"""Independent Linux-PAM reference for the REQ-AUTH-005 VM fixtures."""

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


def expect(label: str, service: str, token: str, *, account: bool, allowed: bool) -> None:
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
    # pamtester reports success as 0 and operation failure as 1.
    # A signal or timeout is an error, not evidence of a policy denial.
    expected = int(not allowed)
    if status != expected:
        raise AssertionError((label, operations, status, expected))
    if candidate is None:
        print(f"{label}: {','.join(operations)} -> {status}")
        return

    expect_candidate(service, operations, token.encode("ascii"), label, expected)
    print(f"{label}: {','.join(operations)} -> oracle={status}, candidate={expected}")


def expect_candidate(service, operations, token, label, expected):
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
    if token in output:
        raise AssertionError("candidate output contained the fixture secret")
    # Only an explicit 1 counts as denial. A signal, unavailable adapter or
    # unexpected status is a fixture failure, even for a negative case.
    if status != expected:
        raise AssertionError((label, operations, status, expected))

# Missing services must not fall back to PAM's `other` stack.
for service in (unix, deny):
    if not (Path("/etc/pam.d") / service).is_file():
        raise AssertionError(("missing fixture service", service))

password = secrets.token_hex(16)
change("chpasswd", data=f"{user}:{password}\n")
expect("active account", unix, password, account=True, allowed=True)
expect("wrong password", unix, password + "0", account=True, allowed=False)

# Negative controls: removing acct_mgmt would turn these into false grants.
expect("policy denial", deny, password, account=False, allowed=True)
expect("policy denial", deny, password, account=True, allowed=False)

change("chage", "--expiredate", "1", user)
expect("expired account", unix, password, account=False, allowed=True)
expect("expired account", unix, password, account=True, allowed=False)

change("chage", "--expiredate", "-1", "--lastday", "0", user)
expect("expired password", unix, password, account=False, allowed=True)
expect("expired password", unix, password, account=True, allowed=False)

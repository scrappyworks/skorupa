"""Independent Linux-PAM reference for the REQ-AUTH-005 VM fixtures."""

from pathlib import Path
import secrets
import subprocess
import sys

pamtester = sys.argv[1]
shadow = Path(sys.argv[2])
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
    print(f"{label}: {','.join(operations)} -> {status}")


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

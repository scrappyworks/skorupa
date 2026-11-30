"""Guest-only input fixture. Never emit or pass the synthetic password in argv."""

import os
from pathlib import Path
import secrets
import subprocess
import sys
import tty

root = Path("/run/skorupa-swaylock-reference")
token = root / "fixture/password"


def run(args: list[str], data: bytes | None = None) -> None:
    subprocess.run(args, input=data, check=True, timeout=10, stdout=subprocess.DEVNULL)


def client() -> None:
    # Read actual terminal input without echo. Even an unexpected character
    # produces only a marker, never the user's input on the terminal.
    tty.setraw(sys.stdin.fileno())
    marks = root / "client"
    (marks / "mapped").touch()
    first = False
    resumed = False
    while data := os.read(sys.stdin.fileno(), 1):
        if data == b"a" and not first:
            first = True
            (marks / "baseline").touch()
        elif data == b"z" and first and not resumed:
            resumed = True
            (marks / "restored").touch()
        else:
            (marks / "stray").touch()


match sys.argv[1:]:
    case ["client"]:
        client()
    case ["pam-success"]:
        (root / "client/pam-success").touch()
    case ["prepare"]:
        password = secrets.token_hex(8).encode("ascii")
        run(["chpasswd"], b"alice:" + password + b"\n")
        with os.fdopen(os.open(token, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as file:
            file.write(password)
    case ["wrong"] | ["correct"]:
        password = token.read_bytes()
        if sys.argv[1] == "wrong":
            password += b"0"
        else:
            token.unlink()
        run(["ydotool", "type", "--file=-"], password)
        run(["ydotool", "key", "28:1", "28:0"])
    case _:
        raise SystemExit(2)

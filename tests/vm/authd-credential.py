"""Guest-only credential helper for the authd session VM (REQ-AUTH-007)."""

import os
from pathlib import Path
import secrets
import socket
import struct
import subprocess
import sys

control = Path(sys.argv[1])
# Runtime tmpfs: the disposable password never reaches the guest disk.
store = Path("/run/skorupa-vm-password")

if sys.argv[2] == "set":
    password = secrets.token_hex(16)
    subprocess.run(["chpasswd"], input=f"alice:{password}\n", text=True, check=True)
    store.touch(mode=0o600)
    store.write_text(password)
elif sys.argv[2] == "send":
    # send wrong|correct N: the credential for attempt N, on its own endpoint.
    token = store.read_text().encode()
    if sys.argv[3] == "wrong":
        token += b"0"
    attempt = int(sys.argv[4])
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as channel:
        channel.settimeout(10)
        channel.connect(os.fspath(control / f"credential-{attempt}.sock"))
        channel.sendall(struct.pack("<IBB", len(token) + 2, 1, 3) + token)
        channel.shutdown(socket.SHUT_WR)
else:
    raise SystemExit("unknown command")

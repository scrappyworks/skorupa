"""A stand-in compositor for the bridge VM test: speaks the bridge frames over
a unix socket, logs every report, and releases the delay inhibitor only when
the test says so (REQ-LOCK-018, REQ-LOCK-024, REQ-LOCK-026, REQ-LOCK-027).

Usage: bridge-compositor.py DIR   (DIR holds comp.sock, log, and control files)
"""

import json
import os
import select
import socket
import struct
import sys
import time
from pathlib import Path

DIR = Path(sys.argv[1])
INSTANCE = b"fake-compositor!"  # 16 bytes
assert len(INSTANCE) == 16


def token(generation):
    return INSTANCE + struct.pack("<Q", generation)


def frame(kind, payload):
    return struct.pack("<I", 2 + len(payload)) + bytes([1, kind]) + payload


def log(**entry):
    with (DIR / "log").open("a") as out:
        out.write(json.dumps(entry) + "\n")


def read_report(conn):
    data = b""
    while len(data) < 4:
        chunk = conn.recv(4 - len(data))
        if not chunk:
            return None
        data += chunk
    (length,) = struct.unpack("<I", data)
    body = b""
    while len(body) < length:
        chunk = conn.recv(length - len(body))
        if not chunk:
            return None
        body += chunk
    return body[1], body[2:]


def serve(conn, number):
    last_nonce = None
    first_nonce = None
    conn.sendall(frame(32, token(number)))  # OfferSleepHold
    log(conn=number, order="OfferSleepHold", generation=number)
    done = set()
    while True:
        ready, _, _ = select.select([conn], [], [], 0.2)
        if ready:
            report = read_report(conn)
            if report is None:
                log(conn=number, closed=True)
                return
            kind, payload = report
            if kind == 17:
                last_nonce = struct.unpack("<Q", payload)[0]
                first_nonce = first_nonce or last_nonce
                log(conn=number, report="PrepareForSleep", nonce=last_nonce)
            elif kind == 18:
                log(conn=number, report="SleepOver", generation=struct.unpack("<Q", payload[16:])[0],
                    instance=payload[:16].decode())
            elif kind == 16:
                log(conn=number, report="LockRequested")
            elif kind == 19:
                log(conn=number, report="LogindUnlock")
        if last_nonce is None:
            continue
        # The stale acknowledgement names an older nonce than the request; the
        # valid one names the request. Each goes out once, when the test asks.
        for name, nonce in (("ack-stale", last_nonce - 1), ("ack-valid", last_nonce)):
            if name not in done and (DIR / name).exists():
                done.add(name)
                conn.sendall(frame(33, struct.pack("<Q", nonce) + token(number)))
                log(conn=number, order="ReleaseSleepInhibitor", nonce=nonce, which=name)


def main():
    path = DIR / "comp.sock"
    path.unlink(missing_ok=True)
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(str(path))
    os.chmod(path, 0o666)
    listener.listen(1)
    number = 0
    while True:
        conn, _ = listener.accept()
        number += 1
        try:
            serve(conn, number)
        except OSError as error:
            log(conn=number, error=str(error))
        finally:
            conn.close()
            time.sleep(0.05)


main()

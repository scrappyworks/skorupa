"""Talk to the activated pwcheck socket as its client account (REQ-AUTH-006, REQ-AUTH-021)."""

import os
import secrets
import socket
import struct
import subprocess

PATH = "/run/skorupa-pwcheck.sock"


def frame(token: bytes) -> bytes:
    return struct.pack("<IBB", len(token) + 2, 1, 3) + token


def ask(uid: int, payload: bytes) -> bytes:
    # A child drops to the peer's UID so the socket mode is what decides.
    read, write = os.pipe()
    child = os.fork()
    if child == 0:
        os.close(read)
        os.setgroups([])
        os.setgid(100)
        os.setuid(uid)
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
                peer.settimeout(15)
                peer.connect(PATH)
                peer.sendall(payload)
                peer.shutdown(socket.SHUT_WR)
                reply = b""
                while len(reply) < 2 and (chunk := peer.recv(2 - len(reply))):
                    reply += chunk
            os.write(write, b"r" + reply)
        except PermissionError:
            os.write(write, b"p")
        os._exit(0)
    os.close(write)
    result = os.read(read, 8)
    os.close(read)
    os.waitpid(child, 0)
    return result


password = secrets.token_hex(16).encode()
subprocess.run(["chpasswd"], input=b"probe:" + password + b"\n", check=True)

# The checked account `probe` (1000) is not the client; `broker` (1002) is.
cases = [
    ("correct password", 1002, frame(password), b"r\x00"),
    ("wrong password", 1002, frame(password + b"0"), b"r\x01"),
    ("malformed frame", 1002, b"\x03\0\0\0\x01\x03\0", b"r\x02"),
    ("retry after denial", 1002, frame(password), b"r\x00"),
    ("checked account", 1000, frame(password), b"p"),
    ("other user", 1001, frame(password), b"p"),
]
for label, uid, payload, expected in cases:
    result = ask(uid, payload)
    if result != expected:
        raise AssertionError((label, result, expected))
    print(f"{label}: {result!r}")

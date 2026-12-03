"""Guest-only scan for the disposable password (REQ-AUTH-008, REQ-OPS-016).

Looks for the password stored by `authd-credential.py` in the journal, in the
arguments and environment of every process, and in files that processes and
tests leave behind. Prints only where it found a match, never the password.
Exit status 1 means a match, 2 an incomplete scan (something that should be
read could not be), 0 a complete scan without a match.

The scan sees what is left after the unlock: surviving processes, the journal
and files. A helper that received the password in its arguments and exited
before the scan leaves no trace here.
"""

import os
from pathlib import Path
import subprocess
import sys

STORE = Path("/run/skorupa-vm-password")
ROOTS = ["/run", "/tmp", "/var/tmp", "/var/log", "/var/lib/systemd", "/home", "/root"]
CHUNK = 1 << 20


def contains(stream, needle: bytes) -> bool:
    # Read in bounded chunks and keep a tail, so a file of any size is read
    # whole and a match that spans two chunks is still found.
    tail = b""
    while chunk := stream.read(CHUNK):
        if needle in tail + chunk:
            return True
        tail = chunk[-len(needle) :]
    return False


# Paths that could not be read. Only a file or process that disappeared during
# the scan is skipped silently; any other failure makes the scan incomplete.
unread = []


def hits(needle: bytes):
    # Stream the export with bounded memory; keep a tail so a match that
    # spans two chunks is still found.
    with subprocess.Popen(
        ["journalctl", "--no-pager", "-o", "export", "--all"], stdout=subprocess.PIPE
    ) as journal:
        found = contains(journal.stdout, needle)
        # Drain the rest so journalctl exits normally.
        while journal.stdout.read(CHUNK):
            pass
    if journal.returncode != 0:
        raise SystemExit("journalctl failed")
    if found:
        yield "journal"
    # Dumps are stored compressed, so their bytes prove nothing: any is a hit.
    for dump in Path("/var/lib/systemd/coredump").glob("*"):
        yield f"core dump {dump.name}"
    for pid in filter(str.isdigit, os.listdir("/proc")):
        if int(pid) == os.getpid():
            continue
        for name in ("cmdline", "environ"):
            try:
                data = Path(f"/proc/{pid}/{name}").read_bytes()
            except (FileNotFoundError, ProcessLookupError):
                continue
            except OSError:
                unread.append(f"/proc/{pid}/{name}")
                continue
            if needle in data:
                yield f"/proc/{pid}/{name}"
    for root in ROOTS:
        walk = os.walk(root, followlinks=False, onerror=lambda e: unread.append(e.filename))
        for base, dirs, names in walk:
            # Names count too: an empty file or a directory can carry it.
            for name in dirs + names:
                if needle in os.fsencode(os.path.join(base, name)):
                    yield os.path.join(base, name)
            for name in names:
                path = Path(base, name)
                if path == STORE or path.is_symlink() or not path.is_file():
                    continue
                try:
                    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                except FileNotFoundError:
                    continue
                except OSError:
                    unread.append(os.fspath(path))
                    continue
                with os.fdopen(fd, "rb") as stream:
                    if not os.path.isfile(f"/proc/self/fd/{fd}"):
                        continue
                    try:
                        if contains(stream, needle):
                            yield os.fspath(path)
                    except OSError:
                        unread.append(os.fspath(path))


found = list(hits(STORE.read_bytes()))
needle = STORE.read_text()
for place in found:
    # A path may contain the password itself; never print it.
    print(f"password found in {place.replace(needle, '<redacted>')}")
for place in unread:
    print(f"could not read {place.replace(needle, '<redacted>')}")
sys.exit(1 if found else 2 if unread else 0)

"""Guest-only scan for the disposable password (REQ-AUTH-008, REQ-OPS-016).

Looks for the password stored by `authd-credential.py` in the journal, in the
arguments and environment of every process, and in files that processes and
tests leave behind. Prints only where it found a match, never the password.
Exit status 1 means a match.
"""

import os
from pathlib import Path
import subprocess
import sys

STORE = Path("/run/skorupa-vm-password")
ROOTS = ["/run", "/tmp", "/var/tmp", "/var/log", "/var/lib/systemd", "/home", "/root"]
MAX_FILE = 16 * 1024 * 1024


def hits(needle: bytes):
    journal = subprocess.run(
        ["journalctl", "--no-pager", "-o", "export", "--all"],
        capture_output=True,
        check=True,
    ).stdout
    if needle in journal:
        yield "journal"
    for pid in filter(str.isdigit, os.listdir("/proc")):
        if int(pid) == os.getpid():
            continue
        for name in ("cmdline", "environ"):
            try:
                data = Path(f"/proc/{pid}/{name}").read_bytes()
            except OSError:
                continue
            if needle in data:
                yield f"/proc/{pid}/{name}"
    for root in ROOTS:
        for base, dirs, names in os.walk(root, followlinks=False):
            # Names count too: an empty file or a directory can carry it.
            for name in dirs + names:
                if needle in os.fsencode(os.path.join(base, name)):
                    yield os.path.join(base, name)
            for name in names:
                path = Path(base, name)
                if path == STORE or path.is_symlink() or not path.is_file():
                    continue
                try:
                    if path.stat().st_size <= MAX_FILE and needle in path.read_bytes():
                        yield os.fspath(path)
                except OSError:
                    continue


found = list(hits(STORE.read_bytes()))
needle = STORE.read_text()
for place in found:
    # A path may contain the password itself; never print it.
    print(f"password found in {place.replace(needle, '<redacted>')}")
sys.exit(1 if found else 0)

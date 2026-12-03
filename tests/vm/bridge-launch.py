"""The bridge unit's start: connects to the stand-in compositor, makes the
stream the bridge's stdin, and execs the real bridge in this very process, so
that $LISTEN_PID still names it."""

import os
import socket
import sys
from pathlib import Path

DIR = Path("/run/bridge")
conn = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
conn.connect(str(DIR / "comp.sock"))
os.dup2(conn.fileno(), 0)
os.environ["XDG_SESSION_ID"] = (DIR / "session").read_text().strip()
os.execv(sys.argv[1], [sys.argv[1]])

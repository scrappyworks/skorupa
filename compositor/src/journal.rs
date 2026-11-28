//! REQ-OPS-016: export only designated, static callsite metadata. Fields on
//! an event or its enclosing spans can contain untrusted or sensitive data.

use smithay::reexports::rustix::fs::{Mode, OFlags, open};
use smithay::reexports::rustix::io::write;
use std::io::{self, IsTerminal};
use std::os::unix::net::UnixDatagram;
use tracing::{Event, Level, Metadata, Subscriber, span};

const TARGET_PREFIX: &str = "skorupa.ops.";

pub(super) struct Journal(Option<UnixDatagram>);

impl Journal {
    pub(super) fn new() -> Self {
        let socket = UnixDatagram::unbound().and_then(|socket| {
            socket.set_nonblocking(true)?;
            Ok(socket)
        });
        Self(socket.ok())
    }
}

impl Subscriber for Journal {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event()
            && metadata.level() == &Level::WARN
            && metadata.target().starts_with(TARGET_PREFIX)
    }

    fn event(&self, event: &Event<'_>) {
        let metadata = event.metadata();
        let Some(code) = metadata.target().strip_prefix(TARGET_PREFIX) else {
            return;
        };
        let message = metadata.name();
        let record = format!(
            "PRIORITY=4\nSYSLOG_IDENTIFIER=skorupa-compositor\nSKORUPA_EVENT={code}\nMESSAGE={message}\n"
        );
        if let Some(socket) = &self.0 {
            // Resolve the socket on each send so a restarted journal works too.
            match socket.send_to(record.as_bytes(), "/run/systemd/journal/socket") {
                Ok(_) => return,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return,
                Err(_) => {}
            }
        }
        // A terminal can stall under flow control. Reopen it independently so
        // the nonblocking flag never changes the process's inherited stderr.
        let flags = OFlags::WRONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
        if io::stderr().is_terminal()
            && let Ok(tty) = open("/proc/self/fd/2", flags, Mode::empty())
        {
            let _ = write(tty, format!("skorupa-compositor: {message}\n").as_bytes());
        }
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

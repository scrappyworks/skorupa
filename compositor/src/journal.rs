//! REQ-OPS-016: export only designated, static callsite metadata. Fields on
//! an event or its enclosing spans can contain untrusted or sensitive data.

use std::io::{self, Write};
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
        let _ = writeln!(io::stderr().lock(), "skorupa-compositor: {message}");
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

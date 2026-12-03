use std::ffi::OsStr;

use super::tracing_requested;

// REQ-AUTH-009: server protocol tracing prints every key sent to the prompt.
#[test]
fn req_auth_009_server_protocol_tracing_is_detected_as_the_backend_does() {
    for on in ["1", "server"] {
        assert!(tracing_requested(Some(OsStr::new(on))));
    }
    for off in ["", "0", "client", "SERVER"] {
        assert!(!tracing_requested(Some(OsStr::new(off))));
    }
    assert!(!tracing_requested(None));
}

//! REQ-AUTH-007, REQ-PROTO-003 and REQ-PROTO-008: a password frame is bounded and canonical.

#![no_main]

use libfuzzer_sys::fuzz_target;
use skorupa_protocol::password::{MAX_FRAME_LEN, decode};

fuzz_target!(|data: &[u8]| {
    let Ok(password) = decode(data) else {
        return;
    };
    let mut output = [0; MAX_FRAME_LEN];
    let written = password.encode(&mut output).expect("valid bounded frame");
    assert_eq!(&output[..written], data, "accepted frame is canonical");
});

//! REQ-PROTO-003, REQ-PROTO-008 and REQ-PROTO-015: a bridge frame is bounded and canonical.

#![no_main]

use libfuzzer_sys::fuzz_target;
use skorupa_protocol::bridge::{MAX_FRAME_LEN, Order, Report};

fuzz_target!(|data: &[u8]| {
    let mut output = [0; MAX_FRAME_LEN];
    if let Ok((report, used)) = Report::decode(data) {
        assert_eq!(report.encode(&mut output), Ok(used));
        assert_eq!(
            &output[..used],
            &data[..used],
            "accepted report is canonical"
        );
    }
    if let Ok((order, used)) = Order::decode(data) {
        assert_eq!(order.encode(&mut output), Ok(used));
        assert_eq!(
            &output[..used],
            &data[..used],
            "accepted order is canonical"
        );
    }
});

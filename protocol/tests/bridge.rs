//! Checks the bridge channel through its public API. All bytes are synthetic.

use skorupa_protocol::DecodeError;
use skorupa_protocol::bridge::{Error, MAX_FRAME_LEN, Report};

/// Every byte differs, so a codec that drops or swaps any of them is caught.
const NONCE: u64 = 0x0807_0605_0403_0201;
const REPORTS: [(Report, &[u8]); 3] = [
    (Report::LockRequested, b"\x02\0\0\0\x01\x10"),
    (
        Report::PrepareForSleep { nonce: NONCE },
        b"\x0a\0\0\0\x01\x11\x01\x02\x03\x04\x05\x06\x07\x08",
    ),
    (Report::LogindUnlock, b"\x02\0\0\0\x01\x13"),
];

#[test]
fn req_proto_012_bridge_layout_is_fixed_and_round_trips() {
    for (report, golden) in REPORTS {
        let mut out = [0; MAX_FRAME_LEN];
        assert_eq!(report.encode(&mut out), Ok(golden.len()));
        assert_eq!(&out[..golden.len()], golden);
        assert_eq!(Report::decode(golden), Ok((report, golden.len())));
    }
}

#[test]
fn req_auth_011_no_bridge_frame_decodes_as_a_control_message() {
    for (_, golden) in REPORTS {
        assert_eq!(
            skorupa_protocol::decode(golden),
            Err(DecodeError::UnknownKind { found: golden[5] })
        );
    }
    let verdict = include_bytes!("../../fuzz/seeds/decode/verdict-granted");
    assert_eq!(Report::decode(verdict), Err(Error::UnknownKind(1)));
}

#[test]
fn req_proto_011_part_of_a_bridge_frame_is_not_a_message() {
    for (_, golden) in REPORTS {
        for cut in 0..golden.len() {
            let needed = if cut < 4 { 4 } else { golden.len() };
            assert_eq!(
                Report::decode(&golden[..cut]),
                Err(Error::Truncated(needed))
            );
        }
    }
}

#[test]
fn req_proto_013_bridge_refuses_other_versions_kinds_and_payload_sizes() {
    for version in (0..=u8::MAX).filter(|v| *v != 1) {
        let mut bytes = REPORTS[0].1.to_vec();
        bytes[4] = version;
        assert_eq!(
            Report::decode(&bytes),
            Err(Error::UnsupportedVersion(version))
        );
    }
    for kind in (0..=u8::MAX).filter(|k| ![16, 17, 19].contains(k)) {
        let mut bytes = REPORTS[0].1.to_vec();
        bytes[5] = kind;
        assert_eq!(Report::decode(&bytes), Err(Error::UnknownKind(kind)));
    }
    let mut long = REPORTS[1].1.to_vec();
    long[5] = 16;
    assert_eq!(Report::decode(&long), Err(Error::BadPayload(16)));
    let mut short = REPORTS[0].1.to_vec();
    short[5] = 17;
    assert_eq!(Report::decode(&short), Err(Error::BadPayload(17)));
}

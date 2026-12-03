//! Checks the bridge channel through its public API. All bytes are synthetic.

use skorupa_protocol::DecodeError;
use skorupa_protocol::bridge::{Error, HoldToken, MAX_FRAME_LEN, Order, Report, frame_len};
use skorupa_protocol::{CompositorInstance, LockEpoch};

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
    for kind in (0..=u8::MAX).filter(|k| ![16, 17, 18, 19].contains(k)) {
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

const TOKEN: HoldToken = HoldToken {
    instance: CompositorInstance(*b"ABCDEFGHIJKLMNOP"),
    generation: 0x1817_1615_1413_1211,
};
const TOKEN_BYTES: [u8; 24] = *b"ABCDEFGHIJKLMNOP\x11\x12\x13\x14\x15\x16\x17\x18";

#[test]
fn req_proto_012_sleep_over_and_orders_have_a_fixed_layout() {
    let over = [&b"\x1a\0\0\0\x01\x12"[..], &TOKEN_BYTES].concat();
    assert_eq!(
        Report::decode(&over),
        Ok((Report::SleepOver { token: TOKEN }, 30))
    );
    let mut out = [0; MAX_FRAME_LEN];
    assert_eq!(Report::SleepOver { token: TOKEN }.encode(&mut out), Ok(30));
    assert_eq!(out[..30], over[..]);
    for short in 0..30 {
        let mut small = vec![0xaa; short];
        assert_eq!(
            Report::SleepOver { token: TOKEN }.encode(&mut small),
            Err(Error::BufferTooSmall(30))
        );
        assert!(small.iter().all(|&b| b == 0xaa));
    }
    let orders = [
        (
            Order::OfferSleepHold(TOKEN),
            [&b"\x1a\0\0\0\x01\x20"[..], &TOKEN_BYTES].concat(),
        ),
        (
            Order::ReleaseSleepInhibitor {
                nonce: NONCE,
                token: TOKEN,
            },
            [
                &b"\x22\0\0\0\x01\x21\x01\x02\x03\x04\x05\x06\x07\x08"[..],
                &TOKEN_BYTES,
            ]
            .concat(),
        ),
        (
            Order::LockAcknowledged {
                epoch: LockEpoch(NONCE),
            },
            b"\x0a\0\0\0\x01\x22\x01\x02\x03\x04\x05\x06\x07\x08".to_vec(),
        ),
    ];
    for (order, golden) in orders {
        let mut out = [0; MAX_FRAME_LEN];
        assert_eq!(order.encode(&mut out), Ok(golden.len()));
        assert_eq!(out[..golden.len()], golden[..]);
        assert_eq!(Order::decode(&golden), Ok((order, golden.len())));
        assert_eq!(Report::decode(&golden), Err(Error::UnknownKind(golden[5])));
        assert!(skorupa_protocol::decode(&golden).is_err());
    }
}

#[test]
fn req_proto_009_bridge_length_is_checked_on_the_prefix() {
    assert_eq!(frame_len(60_u32.to_le_bytes()), Ok(MAX_FRAME_LEN));
    for declared in [0, 1, 61, u32::MAX] {
        let error = Err(Error::BadLength(declared));
        assert_eq!(frame_len(declared.to_le_bytes()), error);
    }
}

#[test]
fn req_proto_014_bridge_short_buffer_stays_untouched() {
    let mut out = [0x73; MAX_FRAME_LEN];
    for available in 0..REPORTS[1].1.len() {
        let error = Err(Error::BufferTooSmall(REPORTS[1].1.len()));
        assert_eq!(REPORTS[1].0.encode(&mut out[..available]), error);
        assert_eq!(out, [0x73; MAX_FRAME_LEN]);
    }
}

#[test]
fn req_proto_011_every_bridge_frame_is_refused_when_cut_or_misrouted() {
    let mut out = [0; MAX_FRAME_LEN];
    let reports = [
        Report::SleepOver { token: TOKEN },
        Report::PrepareForSleep { nonce: NONCE },
        Report::LockRequested,
        Report::LogindUnlock,
    ];
    let orders = [
        Order::OfferSleepHold(TOKEN),
        Order::ReleaseSleepInhibitor {
            nonce: NONCE,
            token: TOKEN,
        },
        Order::LockAcknowledged {
            epoch: LockEpoch(NONCE),
        },
    ];
    let mut frames = Vec::new();
    for report in reports {
        let n = report.encode(&mut out).unwrap();
        frames.push((true, out[..n].to_vec()));
    }
    for order in orders {
        let n = order.encode(&mut out).unwrap();
        frames.push((false, out[..n].to_vec()));
    }
    let verdict = include_bytes!("../../fuzz/seeds/decode/verdict-granted");
    for (is_report, frame) in frames {
        let kind = frame[5];
        for cut in 0..frame.len() {
            let needed = Error::Truncated(if cut < 4 { 4 } else { frame.len() });
            let (report, order) = (Report::decode(&frame[..cut]), Order::decode(&frame[..cut]));
            assert_eq!(
                if is_report { report.err() } else { order.err() },
                Some(needed)
            );
        }
        let wrong = if is_report {
            Order::decode(&frame).err()
        } else {
            Report::decode(&frame).err()
        };
        assert_eq!(wrong, Some(Error::UnknownKind(kind)));
        assert_eq!(
            skorupa_protocol::decode(&frame),
            Err(skorupa_protocol::DecodeError::UnknownKind { found: kind })
        );
    }
    // A verdict is neither a report nor an order.
    assert_eq!(Order::decode(verdict), Err(Error::UnknownKind(1)));
}

#[test]
fn req_proto_015_the_zero_payload_reports_are_seeded_and_decode_whole() {
    let seeds = [
        (
            &include_bytes!("../../fuzz/seeds/bridge/lock-requested")[..],
            Report::LockRequested,
        ),
        (
            &include_bytes!("../../fuzz/seeds/bridge/logind-unlock")[..],
            Report::LogindUnlock,
        ),
    ];
    for (seed, report) in seeds {
        assert_eq!(Report::decode(seed), Ok((report, seed.len())));
    }
}

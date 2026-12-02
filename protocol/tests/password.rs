//! Checks the password channel through its public API. All bytes are synthetic.

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use skorupa_protocol::password::{self, Error, MAX_FRAME_LEN, MAX_PASSWORD_LEN, Password};
use skorupa_protocol::{DecodeError, HEADER_LEN};

const GOLDEN: &[u8] = b"\x05\0\0\0\x01\x03p\xffw";

#[test]
fn req_proto_003_password_fuzz_seeds_have_the_expected_outcomes() {
    let valid = include_bytes!("../../fuzz/seeds/password/valid");
    assert_eq!(valid.as_slice(), GOLDEN);
    assert_eq!(password::decode(valid).unwrap().as_bytes(), b"p\xffw");
    let max = include_bytes!("../../fuzz/seeds/password/max-frame");
    assert_eq!(max.len(), MAX_FRAME_LEN);
    assert_eq!(
        password::decode(max).unwrap().as_bytes(),
        &[b'x'; MAX_PASSWORD_LEN]
    );
    let too_long = include_bytes!("../../fuzz/seeds/password/over-limit");
    assert_eq!(password::decode(too_long).unwrap_err(), Error::TooLong);
}

#[test]
fn req_proto_014_maximum_password_leaves_every_short_buffer_untouched() {
    let secret = [b'x'; MAX_PASSWORD_LEN];
    let password = Password::new(&secret).unwrap();
    let mut out = [0x73; MAX_FRAME_LEN];
    for available in 0..MAX_FRAME_LEN {
        assert_eq!(
            password.encode(&mut out[..available]),
            Err(Error::BufferTooSmall {
                needed: MAX_FRAME_LEN
            })
        );
        assert_eq!(out, [0x73; MAX_FRAME_LEN]);
    }
}

#[test]
fn req_proto_012_password_has_its_own_wire_kind() {
    let mut out = [0; MAX_FRAME_LEN];
    let password = Password::new(b"p\xffw").unwrap();
    assert_eq!(password.encode(&mut out), Ok(GOLDEN.len()));
    assert_eq!(&out[..GOLDEN.len()], GOLDEN);
    assert_eq!(password::decode(GOLDEN).unwrap().as_bytes(), b"p\xffw");
    // The control channel cannot decode password frames.
    assert_eq!(
        skorupa_protocol::decode(GOLDEN),
        Err(DecodeError::UnknownKind { found: 3 })
    );
}

/// REQ-AUTH-002: the verdict is a control-channel message only; the password
/// channel, the one other channel `authd` reads, refuses it as another kind.
#[test]
fn req_auth_002_the_password_channel_refuses_a_verdict() {
    let verdict = include_bytes!("../../fuzz/seeds/decode/verdict-granted");
    assert!(matches!(
        skorupa_protocol::decode(verdict),
        Ok((skorupa_protocol::Message::Verdict(_), _))
    ));
    assert_eq!(password::decode(verdict).unwrap_err(), Error::WrongKind);
}

#[test]
fn req_auth_007_limits_and_invalid_bytes_are_refused() {
    let max = [b'x'; MAX_PASSWORD_LEN];
    let password = Password::new(&max).unwrap();
    assert_eq!(password.encode(&mut [0; 512]), Ok(512));
    assert_eq!(Password::new(b"").unwrap_err(), Error::Empty);
    assert_eq!(Password::new(b"a\0b").unwrap_err(), Error::ContainsNul);
    assert_eq!(
        Password::new(&[b'x'; MAX_PASSWORD_LEN + 1]).unwrap_err(),
        Error::TooLong
    );
    assert_eq!(password::frame_len(508_u32.to_le_bytes()), Ok(512));
    assert_eq!(
        password::frame_len(509_u32.to_le_bytes()),
        Err(Error::TooLong)
    );
    assert_eq!(password::frame_len(2_u32.to_le_bytes()), Err(Error::Empty));
}

#[test]
fn req_proto_011_password_is_not_decoded_until_complete() {
    for cut in 0..GOLDEN.len() {
        let needed = if cut < 4 { 4 } else { GOLDEN.len() };
        assert_eq!(
            password::decode(&GOLDEN[..cut]).unwrap_err(),
            Error::Truncated { needed }
        );
    }
}

#[test]
fn req_proto_013_bad_password_headers_and_noncanonical_frames_are_refused() {
    let mut frame = GOLDEN.to_vec();
    frame[4] = b'x';
    assert_eq!(password::decode(&frame).unwrap_err(), Error::WrongVersion);
    frame[4] = 1;
    frame[5] = 1;
    assert_eq!(password::decode(&frame).unwrap_err(), Error::WrongKind);
    frame[5] = 3;
    frame[HEADER_LEN] = 0;
    assert_eq!(password::decode(&frame).unwrap_err(), Error::ContainsNul);
    frame[HEADER_LEN] = b'p';
    frame.push(b'x');
    assert_eq!(password::decode(&frame).unwrap_err(), Error::TrailingBytes);
}

#[test]
fn req_proto_005_password_debug_is_redacted() {
    let password = Password::new(b"fixture-canary").unwrap();
    assert_eq!(format!("{password:?}"), "Password([REDACTED])");
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 2048,
        rng_seed: RngSeed::Fixed(0x534b_4f52_5041_5353),
        ..ProptestConfig::default()
    })]

    #[test]
    fn req_proto_008_password_reencodes_independently_constructed_frames(
        secret in vec(1_u8..=u8::MAX, 1..=MAX_PASSWORD_LEN),
    ) {
        let body_len = u32::try_from(secret.len() + 2).unwrap();
        let mut wire = body_len.to_le_bytes().to_vec();
        wire.extend_from_slice(&[1, 3]);
        wire.extend_from_slice(&secret);
        let mut out = [0; MAX_FRAME_LEN];
        let written = password::decode(&wire).unwrap().encode(&mut out).unwrap();
        prop_assert_eq!(&out[..written], wire.as_slice());
    }

    #[test]
    fn req_proto_007_password_round_trip_and_write_boundary(
        secret in vec(1_u8..=u8::MAX, 1..=MAX_PASSWORD_LEN),
        available in 0..=MAX_FRAME_LEN + 1,
    ) {
        let password = Password::new(&secret).unwrap();
        let mut out = [0x73; MAX_FRAME_LEN + 1];
        let needed = HEADER_LEN + secret.len();
        if available < needed {
            prop_assert_eq!(password.encode(&mut out[..available]), Err(Error::BufferTooSmall { needed }));
            prop_assert!(out.iter().all(|&byte| byte == 0x73));
        } else {
            prop_assert_eq!(password.encode(&mut out[..available]), Ok(needed));
            prop_assert_eq!(password::decode(&out[..needed]).unwrap().as_bytes(), &secret);
            prop_assert!(out[needed..].iter().all(|&byte| byte == 0x73));
        }
    }
}

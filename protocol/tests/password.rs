//! Checks the password channel through its public API. All bytes are synthetic.

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use skorupa_protocol::password::{self, Error, MAX_FRAME_LEN, MAX_PASSWORD_LEN, Password};
use skorupa_protocol::{DecodeError, HEADER_LEN};

const GOLDEN: &[u8] = include_bytes!("../../fuzz/seeds/password/valid");

#[test]
fn req_proto_012_password_has_its_own_wire_kind() {
    assert_eq!(GOLDEN, &[5, 0, 0, 0, 1, 3, b'p', 0xff, b'w']);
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

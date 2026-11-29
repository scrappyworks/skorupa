use super::{Error, MAX_FRAME_LEN, MAX_PASSWORD_LEN, Password, frame_len};
use crate::HEADER_LEN;

#[kani::proof]
fn req_auth_007_password_prefix_bounds_all_declared_lengths() {
    let declared: u32 = kani::any();
    let actual = frame_len(declared.to_le_bytes());
    if (3..=508).contains(&declared) {
        assert_eq!(actual, Ok(usize::try_from(declared).unwrap() + 4));
    } else if declared < 3 {
        assert_eq!(actual, Err(Error::Empty));
    } else {
        assert_eq!(actual, Err(Error::TooLong));
    }
    kani::cover!(actual == Ok(MAX_FRAME_LEN), "maximum frame is accepted");
    kani::cover!(
        actual == Err(Error::TooLong),
        "overlong frames are rejected"
    );
}

#[kani::proof]
fn req_proto_014_password_encoder_respects_the_output_boundary() {
    let payload_len = usize::from(kani::any::<u16>());
    let actual_len = usize::from(kani::any::<u16>());
    let index = usize::from(kani::any::<u16>());
    kani::assume((1..=MAX_PASSWORD_LEN).contains(&payload_len));
    kani::assume(actual_len <= MAX_FRAME_LEN + 1 && index <= MAX_FRAME_LEN);
    // Every selected prefix of this array is a valid password. Vary length,
    // buffer capacity and the byte observed independently.
    let secret = [7; MAX_PASSWORD_LEN];
    let password = Password(&secret[..payload_len]);
    let mut out = [9; MAX_FRAME_LEN + 1];
    let needed = HEADER_LEN + payload_len;
    let result = password.encode(&mut out[..actual_len]);
    if actual_len < needed {
        assert_eq!(result, Err(Error::BufferTooSmall { needed }));
        assert_eq!(out[index], 9);
    } else {
        assert_eq!(result, Ok(needed));
        if index >= needed {
            assert_eq!(out[index], 9);
        } else if index >= HEADER_LEN {
            assert_eq!(out[index], 7);
        }
    }
    kani::cover!(result == Ok(MAX_FRAME_LEN), "maximum password is written");
    kani::cover!(
        actual_len + 1 == needed && result.is_err(),
        "one byte short"
    );
}

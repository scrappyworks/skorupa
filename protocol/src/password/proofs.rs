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

// Select short writes and successful tail preservation in separate harnesses
// so the verifier need not solve the copy path for the rejection property.
fn encoder_boundary<const SHORT: bool>() -> bool {
    let payload_len = usize::from(kani::any::<u16>());
    let actual_len = usize::from(kani::any::<u16>());
    let index = usize::from(kani::any::<u16>());
    kani::assume((1..=MAX_PASSWORD_LEN).contains(&payload_len));
    kani::assume(actual_len <= MAX_FRAME_LEN + 1 && index <= MAX_FRAME_LEN);
    let needed = HEADER_LEN + payload_len;
    if SHORT {
        kani::assume(actual_len < needed);
    } else {
        kani::assume(actual_len >= needed && index >= needed);
    }
    let secret: [u8; MAX_PASSWORD_LEN] = kani::any();
    let password = Password(&secret[..payload_len]);
    let mut out: [u8; MAX_FRAME_LEN + 1] = kani::any();
    let before = out[index];
    let result = password.encode(&mut out[..actual_len]);
    if SHORT {
        assert_eq!(result, Err(Error::BufferTooSmall { needed }));
    } else {
        assert_eq!(result, Ok(needed));
    }
    assert_eq!(out[index], before);
    if SHORT {
        actual_len + 1 == needed
    } else {
        needed == MAX_FRAME_LEN
    }
}

#[kani::proof]
fn req_proto_014_password_short_output_is_untouched() {
    let one_byte_short = encoder_boundary::<true>();
    kani::cover!(one_byte_short, "one byte short");
}

#[kani::proof]
fn req_proto_014_password_success_preserves_the_tail() {
    let maximum_frame = encoder_boundary::<false>();
    kani::cover!(maximum_frame, "maximum password is written");
}

use std::io::{Cursor, Error, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};

use skorupa_protocol::password::{self, MAX_FRAME_LEN, MAX_PASSWORD_LEN, Password};

use super::{PasswordBuffer, PasswordIoError};

const FRAME: &[u8] = b"\x08\0\0\0\x01\x03sample";

#[test]
fn req_auth_007_read_and_write_erase_the_whole_buffer() {
    let mut buffer = PasswordBuffer::default();
    let mut sink = Vec::new();
    let mut outgoing = PasswordBuffer::default();
    let mut input = FRAME;
    buffer
        .read_with(&mut input, |password| {
            assert_eq!(password.as_bytes(), b"sample");
            outgoing.write_to(&mut sink, &password).unwrap();
        })
        .unwrap();
    assert_eq!(sink, FRAME);
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
    assert_eq!(outgoing.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_007_read_prefix_only_when_over_limit() {
    let mut input = Cursor::new(b"\xfd\x01\0\0do-not-read"); // 509-byte body
    let mut buffer = PasswordBuffer::default();
    assert_eq!(
        buffer.read_with(&mut input, |_| panic!("rejected frame reached consumer")),
        Err::<(), _>(PasswordIoError::Wire(password::Error::TooLong))
    );
    assert_eq!(input.position(), 4);
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_007_partial_input_and_output_failures_erase_the_buffer() {
    struct Failing;
    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(Error::other("fixture canary from an I/O error"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = PasswordBuffer::default();
    for cut in 0..FRAME.len() {
        let mut truncated = &FRAME[..cut];
        assert_eq!(
            buffer.read_with(&mut truncated, |_| panic!(
                "truncated frame reached consumer"
            )),
            Err::<(), _>(PasswordIoError::Io(ErrorKind::UnexpectedEof))
        );
        assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
    }

    let password = Password::new(b"sample").unwrap();
    let failure = buffer.write_to(&mut Failing, &password).unwrap_err();
    assert_eq!(failure, PasswordIoError::Io(ErrorKind::Other));
    assert!(!format!("{failure:?}: {failure}").contains("fixture canary"));
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_007_consumer_unwind_erases_the_buffer() {
    let mut buffer = PasswordBuffer::default();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut input = FRAME;
        let _ = buffer.read_with(&mut input, |_| panic!("fixture unwind"));
    }));
    assert!(result.is_err());
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_007_maximum_frame_crosses_a_private_socket() {
    let (mut sender, mut receiver) = UnixStream::pair().unwrap();
    let secret = [0xfe; MAX_PASSWORD_LEN];
    let mut buffer = PasswordBuffer::default();
    buffer
        .write_to(&mut sender, &Password::new(&secret).unwrap())
        .unwrap();
    drop(sender);
    buffer
        .read_with(&mut receiver, |password| {
            assert_eq!(password.as_bytes(), &secret);
        })
        .unwrap();
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

use std::io::{Cursor, Error, ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};

use skorupa_protocol::password::{self, MAX_FRAME_LEN, MAX_PASSWORD_LEN, Password};

use super::{PasswordBuffer, PasswordIoError};

const FRAME: &[u8] = b"\x08\0\0\0\x01\x03sample";

fn dirty_buffer() -> PasswordBuffer {
    PasswordBuffer([0xa5; MAX_FRAME_LEN])
}

// Keep EOF pending, but never let a broken socket wait block the test suite.
pub(crate) fn with_open_write_end<T>(sender: UnixStream, test: impl FnOnce() -> T) -> T {
    use std::{net::Shutdown, sync::mpsc, thread, time::Duration};

    thread::scope(|scope| {
        let (done, completion) = mpsc::channel::<()>();
        let watchdog = scope.spawn(move || {
            let fired = completion.recv_timeout(Duration::from_secs(5))
                == Err(mpsc::RecvTimeoutError::Timeout);
            if fired {
                sender.shutdown(Shutdown::Write).unwrap();
            }
            fired
        });
        let result = test();
        drop(done);
        assert!(!watchdog.join().unwrap(), "EOF watchdog fired");
        result
    })
}

#[test]
fn req_auth_007_read_and_write_erase_the_whole_buffer() {
    let mut buffer = dirty_buffer();
    let mut sink = Vec::new();
    let mut outgoing = dirty_buffer();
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
    let mut buffer = dirty_buffer();
    assert_eq!(
        buffer.read_with(&mut input, |_| panic!("rejected frame reached consumer")),
        Err::<(), _>(PasswordIoError::Wire(password::Error::TooLong))
    );
    assert_eq!(input.position(), 4);
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_007_partial_input_and_output_failures_erase_the_buffer() {
    struct Failing {
        written: usize,
        kind: ErrorKind,
    }
    impl Write for Failing {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.written == 0 {
                let count = bytes.len().min(8);
                self.written = count;
                Ok(count)
            } else {
                let kind = std::mem::replace(&mut self.kind, ErrorKind::Other);
                Err(Error::new(kind, "fixture canary from an I/O error"))
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    for cut in 0..FRAME.len() {
        let mut buffer = dirty_buffer();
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
    for kind in [ErrorKind::Other, ErrorKind::Interrupted] {
        let mut buffer = dirty_buffer();
        let mut sink = Failing { written: 0, kind };
        let failure = buffer.write_to(&mut sink, &password).unwrap_err();
        assert_eq!(sink.written, 8);
        assert_eq!(failure, PasswordIoError::Io(kind));
        assert!(!format!("{failure:?}: {failure}").contains("fixture canary"));
        assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
    }
}

#[test]
fn req_auth_007_interrupted_partial_read_erases_the_buffer() {
    struct Interrupted<'a> {
        bytes: &'a [u8],
        interrupted: bool,
    }
    impl Read for Interrupted<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.bytes.is_empty() && !self.interrupted {
                self.interrupted = true;
                return Err(ErrorKind::Interrupted.into());
            }
            self.bytes.read(out)
        }
    }
    let mut buffer = dirty_buffer();
    let mut input = Interrupted {
        bytes: &FRAME[..8],
        interrupted: false,
    };
    assert_eq!(
        buffer.read_with(&mut input, |_| panic!("interrupted frame reached consumer")),
        Err::<(), _>(PasswordIoError::Io(ErrorKind::Interrupted))
    );
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_007_consumer_unwind_erases_the_buffer() {
    let mut buffer = dirty_buffer();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut input = FRAME;
        let _ = buffer.read_with(&mut input, |_| panic!("fixture unwind"));
    }));
    assert_eq!(
        result.unwrap_err().downcast_ref::<&str>(),
        Some(&"fixture unwind")
    );
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_007_maximum_frame_crosses_a_private_socket() {
    let (mut sender, mut receiver) = UnixStream::pair().unwrap();
    let secret = [0xfe; MAX_PASSWORD_LEN];
    let mut buffer = dirty_buffer();
    buffer
        .write_to(&mut sender, &Password::new(&secret).unwrap())
        .unwrap();
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
    drop(sender);
    buffer
        .read_with(&mut receiver, |password| {
            assert_eq!(password.as_bytes(), &secret);
        })
        .unwrap();
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_007_malformed_frame_is_wiped_without_consuming_a_password() {
    let mut buffer = dirty_buffer();
    let mut source: &[u8] = b"\x08\0\0\0\x01\x03sam\0le";
    assert_eq!(
        buffer.read_with(&mut source, |_| panic!("malformed frame reached consumer")),
        Err::<(), _>(PasswordIoError::Wire(password::Error::ContainsNul))
    );
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_007_frame_reader_leaves_end_of_request_to_the_transport() {
    let mut buffer = dirty_buffer();
    let mut source: &[u8] = b"\x08\0\0\0\x01\x03sampletail";
    buffer
        .read_with(&mut source, |password| {
            assert_eq!(password.as_bytes(), b"sample");
        })
        .unwrap();
    assert_eq!(source, b"tail");
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_006_one_shot_request_refuses_trailing_bytes_before_consume() {
    let mut buffer = dirty_buffer();
    let mut source: &[u8] = b"\x08\0\0\0\x01\x03sampletail";
    assert_eq!(
        buffer.read_request_with(&mut source, |_| panic!("trailing bytes reached consumer")),
        Err(PasswordIoError::Wire(password::Error::TrailingBytes))
    );
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_006_half_closed_socket_yields_one_complete_request() {
    let (mut sender, mut receiver) = UnixStream::pair().unwrap();
    receiver
        .set_read_timeout(Some(std::time::Duration::from_secs(1)))
        .unwrap();
    sender.write_all(FRAME).unwrap();
    sender.shutdown(std::net::Shutdown::Write).unwrap();
    let mut buffer = dirty_buffer();
    buffer
        .read_request_with(&mut receiver, |password| {
            assert_eq!(password.as_bytes(), b"sample");
        })
        .unwrap();
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_006_one_shot_request_propagates_end_of_request_timeout() {
    struct UntilDeadline<'a>(&'a [u8]);
    impl Read for UntilDeadline<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                Err(ErrorKind::TimedOut.into())
            } else {
                self.0.read(out)
            }
        }
    }
    let mut source = UntilDeadline(FRAME);
    let mut buffer = dirty_buffer();
    assert_eq!(
        buffer.read_request_with(&mut source, |_| panic!(
            "unchecked request reached consumer"
        )),
        Err::<(), _>(PasswordIoError::Io(ErrorKind::TimedOut))
    );
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_006_interrupted_eof_probe_is_not_retried() {
    struct InterruptedOnce<'a>(&'a [u8], bool);
    impl Read for InterruptedOnce<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() && !self.1 {
                self.1 = true;
                return Err(ErrorKind::Interrupted.into());
            }
            self.0.read(out)
        }
    }
    let mut source = InterruptedOnce(FRAME, false);
    let mut buffer = dirty_buffer();
    assert_eq!(
        buffer.read_request_with(&mut source, |_| panic!(
            "unchecked request reached consumer"
        )),
        Err::<(), _>(PasswordIoError::Io(ErrorKind::Interrupted))
    );
    assert!(source.1);
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_003_expired_socket_deadline_refuses_a_complete_queued_request() {
    let (mut sender, mut receiver) = UnixStream::pair().unwrap();
    sender.write_all(FRAME).unwrap();
    sender.shutdown(std::net::Shutdown::Write).unwrap();
    let mut buffer = dirty_buffer();
    assert_eq!(
        buffer.read_socket_request_with(&receiver, std::time::Instant::now(), |_| {
            panic!("expired request reached consumer")
        }),
        Err::<(), _>(PasswordIoError::Io(ErrorKind::TimedOut))
    );
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
    // An already expired request did not consume anything from the socket.
    let mut queued = [0; FRAME.len()];
    receiver.read_exact(&mut queued).unwrap();
    assert_eq!(&queued, FRAME);
}

#[test]
fn req_auth_003_deadline_reader_preserves_socket_settings() {
    let (mut sender, receiver) = UnixStream::pair().unwrap();
    sender.write_all(FRAME).unwrap();
    sender.shutdown(std::net::Shutdown::Write).unwrap();
    assert_eq!(receiver.read_timeout().unwrap(), None);
    let mut buffer = dirty_buffer();
    buffer
        .read_socket_request_with(
            &receiver,
            std::time::Instant::now() + std::time::Duration::from_secs(2),
            |password| assert_eq!(password.as_bytes(), b"sample"),
        )
        .unwrap();
    assert_eq!(receiver.read_timeout().unwrap(), None);
    assert_eq!(buffer.0, [0; MAX_FRAME_LEN]);
}

#[test]
fn req_auth_008_password_types_print_no_content() {
    // Invalid and valid UTF-8: a formatter could treat them differently.
    const CANARIES: [&[u8]; 2] = [b"canary-\xff-password", b"canary-has\xc5\x82o"];
    assert!(!implements_debug!(PasswordBuffer));
    // The guard that borrows the raw frame during I/O.
    assert!(!implements_debug!(super::Wipe<'static, 4>));
    let mut frame = Vec::new();
    for canary in CANARIES {
        frame.clear();
        PasswordBuffer::default()
            .write_to(&mut frame, &Password::new(canary).unwrap())
            .unwrap();
        let shown = PasswordBuffer::default()
            .read_with(&mut Cursor::new(&frame), |password| {
                (format!("{password:?}"), format!("{password:#?}"))
            })
            .unwrap();
        // Exact comparison: a leak as a byte list would hide from a substring
        // test. `assert!` keeps the operands out of the failure message.
        assert!(shown.0 == "Password([REDACTED])" && shown.1 == "Password([REDACTED])");
    }
    // A frame with trailing bytes fails with a payload-free error.
    frame.push(0);
    let error = PasswordBuffer::default()
        .read_request_with(&mut Cursor::new(&frame), |_| ())
        .unwrap_err();
    assert!(matches!(error, PasswordIoError::Wire(_)));
    assert!(matches!(
        format!("{error:?}").as_str(),
        "Wire(TrailingBytes)"
    ));
}

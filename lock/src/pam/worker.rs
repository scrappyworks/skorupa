use std::ffi::OsStr;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::Instant;

use crate::password::PasswordBuffer;

use super::{Backend, OperationError, Rejection, check};

/// Exit statuses for one `pwcheck` process. A crash or signal is not a result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum WorkerOutcome {
    Accepted = 0,
    Denied = 1,
    Unavailable = 2,
}

impl From<WorkerOutcome> for ExitCode {
    fn from(outcome: WorkerOutcome) -> Self {
        Self::from(outcome as u8)
    }
}

/// Retires one credential channel after reading at most one request and
/// running the transaction policy. No backend operation runs before EOF.
///
/// The launcher must provide the exclusive socket and trusted service/account
/// configuration. A native backend must fail if the configured service is
/// missing, not fall back to another stack. `read_deadline` covers the frame
/// and EOF, not PAM execution; the caller must supervise the worker process.
#[must_use]
pub fn check_request(
    stream: UnixStream,
    read_deadline: Instant,
    backend: &mut impl Backend,
    service: &OsStr,
    user: &OsStr,
) -> WorkerOutcome {
    let result =
        PasswordBuffer::default().read_socket_request_with(&stream, read_deadline, |password| {
            check(backend, service, user, password)
        });
    drop(stream);
    match result {
        Ok(Ok(())) => WorkerOutcome::Accepted,
        Ok(Err(
            Rejection::Authentication(OperationError::Denied)
            | Rejection::Account(OperationError::Denied),
        )) => WorkerOutcome::Denied,
        _ => WorkerOutcome::Unavailable,
    }
}

use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fd::OwnedFd;
use rustix::net::{RecvFlags, recv};
use rustix::time::{
    ClockId, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, clock_gettime,
    timerfd_create, timerfd_settime,
};

type Wait = fn(&mut [PollFd<'_>]) -> io::Result<()>;

pub(super) struct DeadlineRead<'a, W = Wait> {
    source: &'a UnixStream,
    deadline: Instant,
    timer: OwnedFd,
    wait: W,
}

impl<'a> DeadlineRead<'a> {
    pub(super) fn new(source: &'a UnixStream, deadline: Instant) -> io::Result<Self> {
        // Sample the kernel clock first: preemption between the samples can
        // make the timer earlier, not later. Linux Instant is monotonic too.
        let base = clock_gettime(ClockId::Monotonic);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let offset = Timespec::try_from(remaining).map_err(|_| io::ErrorKind::InvalidInput)?;
        let at = base
            .checked_add(offset)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let timer = timerfd_create(TimerfdClockId::Monotonic, TimerfdFlags::CLOEXEC)?;
        arm(&timer, at)?;
        Ok(Self {
            source,
            deadline,
            timer,
            wait: wait_for_input,
        })
    }
}

fn wait_for_input(events: &mut [PollFd<'_>]) -> io::Result<()> {
    poll(events, None)?;
    Ok(())
}

impl<W: FnMut(&mut [PollFd<'_>]) -> io::Result<()>> Read for DeadlineRead<'_, W> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut events = [
            PollFd::new(&self.timer, PollFlags::IN),
            PollFd::new(self.source, PollFlags::IN),
        ];
        // Only the absolute timer sets the wait limit. An interrupt is an
        // error, not a reason to start another wait.
        (self.wait)(&mut events)?;
        if !events[0].revents().is_empty() || Instant::now() >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // Read without mutating the socket flags; even unexpected loss of
        // readiness cannot turn this into another blocking operation.
        let (_, count) = recv(self.source, out, RecvFlags::DONTWAIT)?;
        if Instant::now() >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(count)
    }
}

fn arm(timer: &OwnedFd, at: Timespec) -> io::Result<()> {
    timerfd_settime(
        timer,
        TimerfdTimerFlags::ABSTIME,
        &Itimerspec {
            it_interval: Timespec::default(),
            it_value: at,
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password::PasswordBuffer;
    use std::cell::Cell;
    use std::io::Write;
    use std::net::Shutdown;
    use std::time::Duration;

    #[test]
    fn req_auth_006_waits_for_eof_after_the_complete_frame() {
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        sender.write_all(b"\x08\0\0\0\x01\x03sample").unwrap();
        let DeadlineRead {
            source,
            deadline,
            timer,
            ..
        } = DeadlineRead::new(&receiver, Instant::now() + Duration::from_secs(30)).unwrap();
        let closed = Cell::new(false);
        let mut reader = DeadlineRead {
            source,
            deadline,
            timer,
            wait: |events: &mut [PollFd<'_>]| {
                if poll(events, Some(&Timespec::default()))? == 0 {
                    // The complete frame has been read, but EOF is not ready.
                    sender.shutdown(Shutdown::Write)?;
                    closed.set(true);
                    wait_for_input(events)?;
                }
                Ok(())
            },
        };
        PasswordBuffer::default()
            .read_request_with(&mut reader, |password| {
                assert!(closed.get());
                assert_eq!(password.as_bytes(), b"sample");
            })
            .unwrap();
    }

    #[test]
    fn req_auth_006_missing_eof_waits_for_the_kernel_deadline() {
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        let frame = b"\x08\0\0\0\x01\x03sample";
        sender.write_all(frame).unwrap();
        let mut reader =
            DeadlineRead::new(&receiver, Instant::now() + Duration::from_secs(30)).unwrap();
        let mut bytes = [0; 12];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, frame);

        let outcome = crate::password::tests::with_open_write_end(sender, || {
            // Arm the short test deadline only once the real reader has
            // consumed the frame. The socket cannot deliver EOF yet.
            let at = clock_gettime(ClockId::Monotonic)
                .checked_add(Timespec {
                    tv_sec: 0,
                    tv_nsec: 100_000_000,
                })
                .unwrap();
            arm(&reader.timer, at).unwrap();
            reader.read(&mut [0])
        });
        assert_eq!(outcome.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn req_auth_003_same_kernel_timer_covers_prefix_body_and_eof() {
        for received in [0, 4, 12] {
            let (mut sender, receiver) = UnixStream::pair().unwrap();
            let frame = b"\x08\0\0\0\x01\x03sample";
            sender.write_all(frame).unwrap();
            sender.shutdown(Shutdown::Write).unwrap();
            let mut reader =
                DeadlineRead::new(&receiver, Instant::now() + Duration::from_secs(30)).unwrap();
            let mut bytes = [0; 12];
            reader.read_exact(&mut bytes[..received]).unwrap();
            // Expire the already armed timer without sleeping. The socket
            // itself is also ready, even when only EOF is left to read.
            arm(
                &reader.timer,
                Timespec {
                    tv_sec: 0,
                    tv_nsec: 1,
                },
            )
            .unwrap();
            assert_eq!(
                reader.read(&mut [0]).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
        }
    }
}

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

pub(super) struct DeadlineRead<'a> {
    source: &'a UnixStream,
    deadline: Instant,
    timer: OwnedFd,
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
        })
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

impl Read for DeadlineRead<'_> {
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
        poll(&mut events, None)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::Shutdown;
    use std::time::Duration;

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

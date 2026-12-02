//! VM stand-in for the `authd` process (REQ-AUTH-018, REQ-AUTH-019).
//!
//! Usage: `skorupa-authd-vm CONTROL` with the compositor's private channel on
//! stdin and stdout. It runs the real `Challenges` and `judge` against the
//! installed `pwcheck` socket. Until `lock/ui` exists, the credential channel
//! for each admitted challenge is one connection to `CONTROL/credential.sock`.

use std::error::Error;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use skorupa_lock::authd::{Challenges, connect_pwcheck, judge};
use skorupa_protocol::{MAX_FRAME_LEN, Message, Outcome, PREFIX_LEN, decode, frame_len};

const PWCHECK: &str = "/run/skorupa-pwcheck.sock";
const ATTEMPT_LIMIT: Duration = Duration::from_secs(10);

fn main() -> Result<(), Box<dyn Error>> {
    let control = PathBuf::from(std::env::args_os().nth(1).ok_or("expected CONTROL")?);
    let credentials = UnixListener::bind(control.join("credential.sock"))?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut challenges = Challenges::default();
    let mut number = 0;
    loop {
        let mut bytes = [0; MAX_FRAME_LEN];
        let mut prefix = [0; PREFIX_LEN];
        input.read_exact(&mut prefix)?;
        let len = frame_len(prefix)?;
        bytes[..PREFIX_LEN].copy_from_slice(&prefix);
        input.read_exact(&mut bytes[PREFIX_LEN..len])?;
        let (Message::Challenge(challenge), _) = decode(&bytes[..len])? else {
            return Err("unexpected message from the compositor".into());
        };
        if !challenges.would_admit(&challenge) {
            continue;
        }
        number += 1;
        fs::write(control.join(format!("challenge-{number}")), [])?;
        let (credential, _) = credentials.accept()?;
        if !challenges.admit(challenge, credential) {
            return Err("an admissible challenge was refused".into());
        }
        let deadline = Instant::now() + ATTEMPT_LIMIT;
        let Some(verdict) = judge(
            &mut challenges,
            || connect_pwcheck(Path::new(PWCHECK), deadline),
            deadline,
        ) else {
            continue;
        };
        let len = Message::Verdict(verdict).encode(&mut bytes)?;
        output.write_all(&bytes[..len])?;
        output.flush()?;
        let label = match verdict.outcome {
            Outcome::Granted => "granted",
            Outcome::Denied => "denied",
        };
        fs::write(control.join(format!("verdict-{number}-{label}")), [])?;
    }
}

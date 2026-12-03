//! The binary against a system bus that accepts a connection and never answers.

use std::io::Read;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// REQ-LOCK-027: a bus that never completes the handshake cannot hold the
/// bridge for ever; it stops, and the service manager restarts it.
#[test]
fn req_lock_027_a_silent_system_bus_stops_the_bridge_at_the_setup_deadline() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("skorupa-bridge-bus-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("bus");
    let bus = UnixListener::bind(&path)?;
    let (compositor, channel) = UnixStream::pair()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_skorupa-bridge"))
        .env_clear()
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            format!("unix:path={}", path.display()),
        )
        .env("XDG_SESSION_ID", "1")
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(channel)))
        .stderr(Stdio::piped())
        .spawn()?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > Duration::from_secs(40) {
            child.kill()?;
            return Err("the bridge did not stop".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .ok_or("no stderr")?
        .read_to_string(&mut stderr)?;
    assert!(!status.success());
    assert!(stderr.contains("start-up took longer"), "{stderr}");
    drop((bus, compositor));
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

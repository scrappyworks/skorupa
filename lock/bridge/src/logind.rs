//! The logind interfaces the bridge uses, and how their signals become events.

use std::time::Duration;

use zbus::proxy;

use crate::{Event, MAX_ACQUIRE_ATTEMPTS, Signal};

/// `org.freedesktop.login1.Manager`.
#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
pub trait Manager {
    /// Takes an inhibitor lock and returns its descriptor.
    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zbus::Result<zbus::OwnedFd>;

    /// Sent before and after a sleep.
    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;

    /// The session with this id, named by the launcher: the bridge runs in the
    /// user manager, outside any session.
    fn get_session(&self, id: &str) -> zbus::Result<zbus::OwnedObjectPath>;

    /// Whether logind is preparing for a sleep now. logind sends no change
    /// signal for it, so the value must never come from a cache.
    #[zbus(property(emits_changed_signal = "false"))]
    fn preparing_for_sleep(&self) -> zbus::Result<bool>;
}

/// `org.freedesktop.login1.Session`, for the session at the path the adapter resolves.
#[proxy(
    interface = "org.freedesktop.login1.Session",
    default_service = "org.freedesktop.login1"
)]
pub trait Session {
    /// A request to lock the session.
    #[zbus(signal)]
    fn lock(&self) -> zbus::Result<()>;

    /// A request to unlock it. The compositor ignores it (REQ-LOCK-017).
    #[zbus(signal)]
    fn unlock(&self) -> zbus::Result<()>;
}

/// What the bridge asks logind to hold back: a sleep only.
pub const INHIBIT_WHAT: &str = "sleep";
/// `Inhibit` mode that delays instead of blocking, so a hung session cannot
/// keep a machine awake (REQ-LOCK-012).
pub const INHIBIT_MODE: &str = "delay";

/// The event for a `PrepareForSleep` signal.
#[must_use]
pub const fn prepare_for_sleep(start: bool) -> Event {
    Event::Signal(Signal::PrepareForSleep(start))
}

/// How long to wait before inhibitor attempt `attempt` (REQ-LOCK-027): none
/// for the first, then 200 ms doubling to at most 1.6 s. Total time is bounded
/// because [`MAX_ACQUIRE_ATTEMPTS`] is.
#[must_use]
pub fn backoff(attempt: u8) -> Duration {
    match attempt.clamp(1, MAX_ACQUIRE_ATTEMPTS) {
        1 => Duration::ZERO,
        n => Duration::from_millis(200).saturating_mul(2_u32.saturating_pow(u32::from(n) - 2)),
    }
}

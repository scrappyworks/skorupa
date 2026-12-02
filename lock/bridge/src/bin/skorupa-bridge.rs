//! `skorupa-bridge`: logind to the compositor, with no unlock authority.
//!
//! The compositor channel is stdin, a connected stream from the launcher.
//! Threads only move events into one bounded queue; the reducer in
//! `skorupa_bridge` decides, and this file carries out its effects
//! (REQ-AUTH-011, REQ-LOCK-018, REQ-LOCK-026, REQ-LOCK-027). On any error the
//! process exits and the service manager restarts it.

use std::collections::VecDeque;
use std::env;
use std::future::poll_fn;
use std::io::{Write, stdin};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread;
use std::time::Duration;

use rustix::time::{ClockId, clock_gettime};
use skorupa_bridge::channel::{FRAME_TIMEOUT, receive_order, send_report};
use skorupa_bridge::logind::{
    INHIBIT_MODE, INHIBIT_WHAT, ManagerProxy, SessionProxy, backoff, prepare_for_sleep,
};
use skorupa_bridge::notify;
use skorupa_bridge::{Effect, Event, Signal, State, step};
use skorupa_protocol::bridge::Report;
use zbus::export::futures_core::Stream;
use zbus::{Connection, OwnedFd, block_on};

/// How long a logind method call off the event loop may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// The same on the event loop, which waits for the reply: shorter than the
/// 2 s inhibitor delay of REQ-OPS-020, so a silent logind stops the bridge
/// (and the service manager restarts it) while the delay still holds.
const LOOP_TIMEOUT: Duration = Duration::from_secs(1);
/// How long start-up (connecting, authenticating, subscribing, the first start
/// event) and one acquisition (connection and `Inhibit`) may take in all. zbus
/// bounds only the reply to a call, not the connection and the authentication.
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);

const QUEUE: usize = 64;

/// What the threads send to the reducer loop.
enum Message {
    Event(Event),
    /// logind granted the inhibitor, or refused it.
    Inhibitor(OwnedFd),
    NoInhibitor,
}

async fn next<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    let mut stream = pin!(stream);
    poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    if let Err(error) = run() {
        stop(&error.to_string());
    }
}

/// Stops the process after `limit` unless the returned flag is set first: the
/// service manager then restarts it, which is the bridge's one recovery
/// (REQ-LOCK-027).
fn watchdog(what: &'static str, limit: Duration) -> Arc<AtomicBool> {
    let done = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&done);
    thread::spawn(move || {
        thread::sleep(limit);
        if !seen.load(Ordering::SeqCst) {
            stop(&format!("{what} took longer than {limit:?}"));
        }
    });
    done
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let started = watchdog("start-up", SETUP_TIMEOUT);
    let channel = UnixStream::from(stdin().as_fd().try_clone_to_owned()?);
    let (tx, rx) = sync_channel(QUEUE);
    let orders = channel.try_clone()?;
    let sender = tx.clone();
    thread::spawn(move || {
        while let Ok(order) = receive_order(&orders, FRAME_TIMEOUT) {
            if sender.send(Message::Event(Event::Order(order))).is_err() {
                break;
            }
        }
        stop("compositor channel ended");
    });
    let connection = block_on(system(LOOP_TIMEOUT))?;
    let manager = block_on(manager(&connection))?;
    let id = std::env::var("XDG_SESSION_ID")?;
    let session_path = block_on(manager.get_session(&id))?;
    // Lock and Unlock are subscribed before the start event can clear the
    // startup hold, so that no lock request falls into the gap.
    let (subscribed, ready) = sync_channel(1);
    let locks = tx.clone();
    thread::spawn(move || {
        stop(&format!(
            "{:?}",
            block_on(watch_session(&locks, &subscribed, session_path.into()))
        ))
    });
    ready.recv()?;
    // A delay inhibitor the service manager kept across a restart counts as
    // held. The manager keeps its copy until the release removes it
    // (REQ-LOCK-027).
    let adopted = notify::handed_back(
        std::process::id(),
        env::var("LISTEN_PID").ok().as_deref(),
        env::var("LISTEN_FDS").ok().as_deref(),
        env::var("LISTEN_FDNAMES").ok().as_deref(),
    );
    let sleeps = tx.clone();
    thread::spawn(move || stop(&format!("{:?}", block_on(watch_sleep(&sleeps, adopted)))));

    // Nonces count up from the boot clock in nanoseconds, which only runs
    // forward, so a restarted bridge never repeats one (REQ-LOCK-024). The
    // descriptor is the delay lock: it is held by being kept open.
    let boot = clock_gettime(ClockId::Boottime);
    let nanos =
        u64::try_from(boot.tv_sec)?.saturating_mul(1_000_000_000) + u64::try_from(boot.tv_nsec)?;
    let store = notify::connect(&env::var_os("NOTIFY_SOCKET").ok_or("no NOTIFY_SOCKET")?)?;
    let (mut state, mut _held) = (State::new(nanos), None);
    // The inherited descriptor stays open in this process (it cannot be closed
    // without `unsafe`), so its release ends the process; the service manager
    // restarts it.
    let inherited_copy = adopted;
    let mut pending = VecDeque::new();
    let mut message = rx.recv()?;
    loop {
        let event = match message {
            Message::Event(event) => {
                // Armed until the sleep watcher's snapshot arrives: an order or a
                // lock signal queued before it does not show the set-up finished.
                if matches!(event, Event::Start { .. }) {
                    started.store(true, Ordering::SeqCst);
                }
                event
            }
            // The acquiring thread has stored it with the service manager already.
            Message::Inhibitor(fd) => {
                _held = Some(fd);
                Event::InhibitorAcquired
            }
            Message::NoInhibitor => Event::InhibitorFailed,
        };
        let (next_state, effects) = step(state, event);
        state = next_state;
        for effect in effects {
            match effect {
                Effect::Send(Report::SleepOver { token }) => {
                    // REQ-LOCK-026: logind's own answer, not the last signal heard.
                    if block_on(manager.preparing_for_sleep())? {
                        pending.push_back(Event::Signal(Signal::PrepareForSleep(true)));
                    } else {
                        send_report(&channel, Report::SleepOver { token }, FRAME_TIMEOUT)?;
                    }
                }
                Effect::Send(report) => send_report(&channel, report, FRAME_TIMEOUT)?,
                Effect::Exit => stop("no delay inhibitor"),
                Effect::ReleaseInhibitor => {
                    _held = None;
                    notify::remove(&store)?;
                    if inherited_copy {
                        // No logging first: nothing may delay the exit that closes the descriptor.
                        std::process::exit(1);
                    }
                }
                Effect::AcquireInhibitor { attempt } => {
                    // Off this thread: a Lock must not wait for the backoff.
                    let tx = tx.clone();
                    let store = store.try_clone()?;
                    thread::spawn(move || block_on(acquire(&tx, &store, attempt)));
                }
            }
        }
        message = match pending.pop_front() {
            Some(event) => Message::Event(event),
            None => rx.recv()?,
        };
    }
}

/// A thread that must run for ever ended: the process stops.
/// The manager proxy, with no property cache: a cached proxy fills its cache
/// with a call that no method timeout bounds, and `PreparingForSleep` must be
/// read fresh anyway.
fn manager(
    connection: &Connection,
) -> impl std::future::Future<Output = zbus::Result<ManagerProxy<'static>>> {
    ManagerProxy::builder(connection)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
}

fn stop(reason: &str) -> ! {
    // Best effort and bounded: a stderr that does not drain must not keep the
    // process alive, so the write runs apart and the exit does not wait for it.
    let line = format!("skorupa-bridge: stopped reason=\"{reason}\"");
    thread::spawn(move || {
        let _ = writeln!(std::io::stderr(), "{line}");
    });
    thread::sleep(Duration::from_millis(50));
    std::process::exit(1)
}

/// A connection to the system bus on which no method call waits for ever.
async fn system(timeout: Duration) -> zbus::Result<Connection> {
    zbus::connection::Builder::system()
        .method_timeout(timeout)
        .build()
        .await
}

/// Takes an inhibitor and stores it with the service manager before it counts
/// as held; the datagram's delivery is bounded by the socket's write timeout.
async fn acquire(tx: &SyncSender<Message>, store: &UnixDatagram, attempt: u8) {
    thread::sleep(backoff(attempt));
    let finished = watchdog("acquiring the inhibitor", SETUP_TIMEOUT);
    let asked = async {
        let connection = system(CALL_TIMEOUT).await?;
        let manager = manager(&connection).await?;
        manager
            .inhibit(
                INHIBIT_WHAT,
                "Skorupa",
                "Lock the session before sleep",
                INHIBIT_MODE,
            )
            .await
    };
    let message = match asked.await {
        Ok(fd) if notify::store(store, fd.as_fd()).is_ok() => Message::Inhibitor(fd),
        _ => Message::NoInhibitor,
    };
    finished.store(true, Ordering::SeqCst);
    let _ = tx.send(message);
}

async fn watch_sleep(tx: &SyncSender<Message>, inherited: bool) -> zbus::Result<()> {
    let connection = system(CALL_TIMEOUT).await?;
    let manager = manager(&connection).await?;
    let mut signals = manager.receive_prepare_for_sleep().await?;
    let preparing = manager.preparing_for_sleep().await?;
    let start = Event::Start {
        inherited,
        preparing,
    };
    if tx.send(Message::Event(start)).is_err() {
        return Ok(());
    }
    while let Some(signal) = next(&mut signals).await {
        let event = prepare_for_sleep(signal.args()?.start);
        if tx.send(Message::Event(event)).is_err() {
            break;
        }
    }
    Ok(())
}

async fn watch_session(
    tx: &SyncSender<Message>,
    subscribed: &SyncSender<()>,
    path: zbus::ObjectPath<'_>,
) -> zbus::Result<()> {
    let connection = system(CALL_TIMEOUT).await?;
    let session = SessionProxy::builder(&connection)
        .path(path)
        .build()
        .await?;
    let (mut locks, mut unlocks) = (
        session.receive_lock().await?,
        session.receive_unlock().await?,
    );
    if subscribed.send(()).is_err() {
        return Ok(());
    }
    loop {
        let signal = poll_fn(|cx| {
            use std::task::Poll;
            if let Poll::Ready(item) = pin!(&mut locks).poll_next(cx) {
                return Poll::Ready(item.map(|_| Signal::Lock));
            }
            pin!(&mut unlocks)
                .poll_next(cx)
                .map(|item| item.map(|_| Signal::Unlock))
        })
        .await;
        let Some(signal) = signal else { return Ok(()) };
        if tx.send(Message::Event(Event::Signal(signal))).is_err() {
            return Ok(());
        }
    }
}

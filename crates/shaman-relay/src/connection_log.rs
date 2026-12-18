//! One anonymous completion summary per join unless attribution is explicitly enabled.
//!
//! Each line is one JSON object, written whole once its joined connection
//! ends, however it ends: either side closing, either side not taking in
//! what is carried to it, or the Relay stopping. The log goes to standard
//! output unless the Relay is configured otherwise, apart from the Relay's
//! diagnostic log on standard error, and the Relay keeps nothing of it in its
//! records.
//!
//! A thread of its own writes the log, so a reader that stops taking it in
//! holds up nothing else. The Relay never carries a connection it could not
//! record, nor drops a line unsaid. Each join is given room for its line
//! before it is asked, and a join the log has no room for — its reader having
//! fallen as far behind as [`crate::RelayConfig::with_connection_log_capacity`]
//! lets it — is refused until it catches up; the room is held only from just
//! before the join is asked. A line the log cannot write at all — its writer
//! failing, or panicking — stops it for good, so nothing more follows a line
//! left part-written: the failure is reported on the diagnostic log, where
//! that line and every one the log owes after it go instead, and the Relay
//! joins no more connections until it is restarted. A stopping Relay waits
//! for the log to write what it owes no longer than
//! [`crate::RelayConfig::with_drain_timeout`] lets it, and as long again for
//! its diagnostic log to take in how many lines it gave up; nothing the log
//! reports holds up the Relay's own threads.
//!

use crate::config::ConnectionLogMode;
use std::{
    collections::BTreeMap,
    io::Write,
    net::IpAddr,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use anyhow::Context;
use serde::Serialize;
use time::{OffsetDateTime, format_description::BorrowedFormatItem, macros::format_description};
use tokio::sync::{mpsc, oneshot};

use crate::{
    Clock,
    store::{Account, Login, Parties},
};

/// How a line's times are written: RFC 3339, in UTC, to the millisecond.
const TIMESTAMP: &[BorrowedFormatItem<'_>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z");

/// What the Relay writes its connection log to, a whole line at a time.
pub(crate) type Writer = Arc<Mutex<dyn Write + Send>>;

/// The connection log a Relay writes to.
#[derive(Clone)]
pub(crate) struct ConnectionLog {
    mode: ConnectionLogMode,
    // Only the closed set of outcomes can add keys. Never store joins here.
    completed: Arc<Mutex<BTreeMap<Outcome, u64>>>,
    joining_bytes: Arc<AtomicU64>,
    serving_bytes: Arc<AtomicU64>,
    /// The lines handed to the log's writer, and the room held for those
    /// owed by joins still carried.
    lines: mpsc::Sender<String>,
    clock: Clock,
    /// Set once a line could not be written, from when the log writes — and
    /// so the Relay joins — nothing more.
    failed: Arc<AtomicBool>,
    /// How many lines the writer has been handed and has yet to write.
    unwritten: Arc<AtomicUsize>,
}

/// The connection log's writer, a thread of its own, until it has written
/// every line it is handed.
pub(crate) struct Writing {
    done: oneshot::Receiver<()>,
    unwritten: Arc<AtomicUsize>,
    /// The diagnostic log the Relay was started under, which the log reports
    /// to.
    dispatch: tracing::Dispatch,
}

/// Room held in the connection log for the line one join is owed, from
/// before the join is asked until it ends.
pub(crate) struct Room(mpsc::OwnedPermit<String>);

impl ConnectionLog {
    /// Starts a log written to `writer` by a thread of its own, owing at most
    /// `capacity` lines at once — those of joins carried, and those of joins
    /// ended that are yet to be written — its times read from `clock`.
    pub(crate) fn start(
        writer: Writer,
        mode: ConnectionLogMode,
        capacity: usize,
        clock: Clock,
    ) -> anyhow::Result<(Self, Writing)> {
        let (lines, handed) = mpsc::channel(capacity.max(1));
        let failed = Arc::new(AtomicBool::new(false));
        let unwritten = Arc::new(AtomicUsize::new(0));
        let (done, finished) = oneshot::channel::<()>();
        // The writer reports to the diagnostic log the Relay was started
        // under.
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        std::thread::Builder::new()
            .name("connection-log".to_owned())
            .spawn({
                let (failed, unwritten) = (failed.clone(), unwritten.clone());
                let dispatch = dispatch.clone();
                move || {
                    tracing::dispatcher::with_default(&dispatch, || {
                        write_lines(&writer, handed, &failed, &unwritten);
                    });
                    drop(writer);
                    drop(done);
                }
            })
            .context("start the connection log's writer")?;
        Ok((
            Self {
                mode,
                completed: Default::default(),
                joining_bytes: Default::default(),
                serving_bytes: Default::default(),
                lines,
                clock,
                failed,
                unwritten: unwritten.clone(),
            },
            Writing {
                done: finished,
                unwritten,
                dispatch,
            },
        ))
    }

    pub(crate) fn status(&self) -> serde_json::Value {
        serde_json::json!({
            "completed": *self.completed.lock().unwrap_or_else(PoisonError::into_inner),
            "joining_bytes": self.joining_bytes.load(Ordering::Relaxed),
            "serving_bytes": self.serving_bytes.load(Ordering::Relaxed),
            "log_capacity": self.lines.max_capacity(),
            "log_available": self.lines.capacity(),
            "log_failed": self.failed.load(Ordering::Acquire),
        })
    }

    /// Room for the line of one more join, where the log has it: it has not
    /// failed, and owes fewer lines than it may.
    pub(crate) fn room(&self) -> Option<Room> {
        if self.failed.load(Ordering::Acquire) {
            return None;
        }
        self.lines.clone().try_reserve_owned().ok().map(Room)
    }

    /// Begins the line owed, in `room`, for a join made between `parties`,
    /// the joining Server's connection coming from `joining` and the serving
    /// one's from `serving`: it is handed to the writer as what this answers
    /// drops.
    pub(crate) fn begin(
        &self,
        room: Room,
        parties: Parties,
        joining: IpAddr,
        serving: IpAddr,
    ) -> Entry {
        Entry {
            log: self.clone(),
            begun: tokio::time::Instant::now(),
            kind: Kind::Byte,
            outcome: Outcome::Interrupted,
            room: Some(room),
            start: self.clock.now(),
            account: parties.account,
            joining: Party::new(parties.joining, joining, self.joining_bytes.clone()),
            serving: Party::new(parties.serving, serving, self.serving_bytes.clone()),
        }
    }
}

impl Writing {
    /// Waits for the writer to write every line it was handed, once the
    /// Relay has let go of the log, for no longer than `timeout`: past it the
    /// lines still unwritten are given up, and the diagnostic log says how
    /// many. That is said on a thread of its own, since the diagnostic log
    /// may be no more read than the connection log — the writer may be held
    /// up on it — and the Relay waits as long again for it to be said, and
    /// no longer.
    pub(crate) async fn finish(self, timeout: Duration) {
        if tokio::time::timeout(timeout, self.done).await.is_ok() {
            return;
        }
        let unwritten = self.unwritten.load(Ordering::Acquire);
        let dispatch = self.dispatch;
        let (said, saying) = oneshot::channel::<()>();
        let reporting = std::thread::Builder::new()
            .name("connection-log-report".to_owned())
            .spawn(move || {
                tracing::dispatcher::with_default(&dispatch, || {
                    tracing::error!(
                        "the connection log's reader took in nothing more for {timeout:?}, so \
                         the Relay stopped with {unwritten} lines of it unwritten"
                    );
                });
                drop(said);
            });
        if reporting.is_ok() {
            let _ = tokio::time::timeout(timeout, saying).await;
        }
    }
}

/// Writes each line `handed` brings to `writer`, whole, until the Relay lets
/// go of the log. A line that cannot be written — `writer` failing, or
/// panicking — stops the log: it and every line after it go to the
/// diagnostic log instead.
fn write_lines(
    writer: &Writer,
    mut handed: mpsc::Receiver<String>,
    failed: &AtomicBool,
    unwritten: &AtomicUsize,
) {
    while let Some(line) = handed.blocking_recv() {
        if !failed.load(Ordering::Acquire) {
            let written = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mut writer = writer.lock().unwrap_or_else(PoisonError::into_inner);
                writer
                    .write_all(line.as_bytes())
                    .and_then(|()| writer.flush())
            }))
            .unwrap_or_else(|_| Err(std::io::Error::other("its writer panicked")));
            match written {
                Ok(()) => {
                    unwritten.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }
                Err(error) => {
                    failed.store(true, Ordering::Release);
                    tracing::error!(
                        "the connection log could not be written, so this Relay joins no more \
                         connections until it is restarted, and the lines the log owes go here \
                         instead ({:?})",
                        error.kind()
                    );
                }
            }
        }
        tracing::error!(
            line = %line.trim_end(),
            "a joined connection the connection log could not record"
        );
        unwritten.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The line one joined connection is owed, handed to the log's writer once
/// as this drops: when the Relay has let go of all the connection carried,
/// however that comes about — the Relay stopping, and so dropping what
/// carries it, among them.
pub(crate) struct Entry {
    log: ConnectionLog,
    begun: tokio::time::Instant,
    pub(crate) kind: Kind,
    pub(crate) outcome: Outcome,
    room: Option<Room>,
    start: SystemTime,
    account: Account,
    pub(crate) joining: Party,
    pub(crate) serving: Party,
}

/// One of the two Servers of a joined connection, as its line names it.
pub(crate) struct Party {
    carrier: Carrier,
    carrier_changes: u64,
    total: Arc<AtomicU64>,
    login: Login,
    address: IpAddr,
    /// The bytes of each frame the Server sent that the Relay passed on to
    /// the other, written out to the other's connection whole.
    sent: AtomicU64,
    /// The bytes of the frame the Server sent that the Relay has queued on
    /// the other's connection and has yet to write out whole.
    queued: AtomicU64,
}

impl Party {
    fn new(login: Login, address: IpAddr, total: Arc<AtomicU64>) -> Self {
        Self {
            carrier: Carrier::Websocket,
            carrier_changes: 0,
            total,
            login,
            address,
            sent: AtomicU64::new(0),
            queued: AtomicU64::new(0),
        }
    }

    /// The frame of `length` bytes the Server sent is queued on the other's
    /// connection.
    pub(crate) fn queue(&self, length: u64) {
        self.queued.store(length, Ordering::Relaxed);
    }

    /// Whatever the Server sent that was queued on the other's connection
    /// has been written out of it whole.
    pub(crate) fn pass_on(&self) {
        self.forwarded(self.queued.swap(0, Ordering::Relaxed));
    }

    pub(crate) fn last_udp(&self) -> bool {
        self.carrier == Carrier::Udp
    }

    pub(crate) fn carrier(&mut self, carrier: Carrier) {
        if self.carrier != carrier {
            self.carrier = carrier;
            self.carrier_changes = self.carrier_changes.saturating_add(1);
        }
    }

    pub(crate) fn forwarded(&self, bytes: u64) {
        self.sent.fetch_add(bytes, Ordering::Relaxed);
        self.total.fetch_add(bytes, Ordering::Relaxed);
    }

    fn line(&self, identified: bool) -> ServerLine<'_> {
        ServerLine {
            identity: identified.then(|| IdentityLine {
                fingerprint: bounded(&self.login.fingerprint),
                hostname: bounded(&self.login.hostname),
                address: self.address,
            }),
            carrier: self.carrier,
            carrier_changes: self.carrier_changes,
            bytes_sent: self.sent.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Carrier {
    Udp,
    Websocket,
    Disconnected,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Byte,
    Packet,
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Closed,
    Cut,
    Interrupted,
    Transport,
    Protocol,
    SendTimeout,
    RecoveryExpired,
}

// Bound even provider-supplied strings and records imported from elsewhere.
fn bounded(value: &str) -> &str {
    &value[..value.floor_char_boundary(512)]
}

impl Drop for Entry {
    fn drop(&mut self) {
        *self
            .log
            .completed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(self.outcome)
            .or_default() += 1;
        let identified = self.log.mode == ConnectionLogMode::Identified;
        let mut line = serde_json::to_string(&Line {
            event: "joined_connection",
            start: timestamp(self.start),
            end: timestamp(self.log.clock.now()),
            duration_ms: self.begun.elapsed().as_millis(),
            kind: self.kind,
            outcome: self.outcome,
            account: identified.then(|| AccountLine {
                id: self.account.id,
                provider: bounded(&self.account.provider),
                subject: bounded(&self.account.subject),
                username: bounded(&self.account.username),
            }),
            joining: self.joining.line(identified),
            serving: self.serving.line(identified),
        })
        .expect("a connection log line always encodes");
        line.push('\n');
        if let Some(Room(room)) = self.room.take() {
            self.log.unwritten.fetch_add(1, Ordering::AcqRel);
            room.send(line);
        }
    }
}

/// One line of the log, its fields in the order they are written.
#[derive(Serialize)]
struct Line<'entry> {
    event: &'static str,
    start: String,
    end: String,
    duration_ms: u128,
    kind: Kind,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<AccountLine<'entry>>,
    joining: ServerLine<'entry>,
    serving: ServerLine<'entry>,
}

#[derive(Serialize)]
struct AccountLine<'entry> {
    id: i64,
    provider: &'entry str,
    subject: &'entry str,
    username: &'entry str,
}

#[derive(Serialize)]
struct ServerLine<'entry> {
    #[serde(flatten)]
    identity: Option<IdentityLine<'entry>>,
    carrier: Carrier,
    carrier_changes: u64,
    bytes_sent: u64,
}

#[derive(Serialize)]
struct IdentityLine<'entry> {
    fingerprint: &'entry str,
    hostname: &'entry str,
    address: IpAddr,
}

fn timestamp(time: SystemTime) -> String {
    OffsetDateTime::from(time)
        .format(TIMESTAMP)
        .unwrap_or_default()
}

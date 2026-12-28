//! Operator-facing Log files: one per process run, under the state dir.
//!
//! The TUI client, the detached server and a Keeper initialize the same pipeline:
//! a `tracing` subscriber writing structured lines to `<state>/log/`, one file
//! per process run, pruned to the newest few so the directory stays bounded.
//! The launcher's `server.log` stdio redirect is deliberately separate: it is
//! the crash net that catches output no in-process subscriber can (panics,
//! pre-init failures). See ADR-0008.
//!
//! `SHAMAN_LOG` decides how verbose the Log is, within one bound it cannot
//! lift: a dependency that logs the payloads it carries at its verbose levels
//! is held to its warnings and errors. rmcp, which serves the Broker, logs
//! every call it receives whole — a Sidekick's Answers among them, secret ones
//! included — before Shaman has read it, so no directive may let those lines
//! through. Neither may the lines in which the WebSocket and HTTP clients a
//! Server reaches its Relays with name the Relay or carry what it said — a
//! login's code among them — nor those in which the TLS beneath them names
//! the Relay it checks a certificate for. Shaman's own traversal diagnostics
//! include the UDP addresses and ports of relays, peers and local sockets.
//! They never include packet contents, keys or login proofs.

use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow};
use tracing_appender::non_blocking::{NonBlockingBuilder, WorkerGuard};
use tracing_subscriber::{
    EnvFilter, Layer,
    filter::{FilterExt, LevelFilter, Targets},
    layer::SubscriberExt,
    util::SubscriberInitExt,
};

use crate::runtime::{RuntimeConfig, protect_current_user_directory, protect_current_user_file};

const LOG_DIR: &str = "log";
const FILTER_ENV_VAR: &str = "SHAMAN_LOG";
/// Filter applied when `SHAMAN_LOG` is unset or invalid.
const DEFAULT_FILTER: &str = "warn,shaman=info";
/// The lines waiting for the Log's writer before more are dropped. The queue is
/// allocated whole as logging starts, 32 bytes a line, so the crate's default of
/// 128,000 costs every process 4 MB; this costs half of one, and rides out the
/// disk standing still for as long as 16,384 lines take to log.
const QUEUED_LINES: usize = 16_384;
/// Per-run Log files kept before the oldest are pruned.
const RETAINED_LOG_FILES: usize = 20;
/// A Keeper's Log files kept, counted apart from the rest. A Keeper lasts the
/// login while Clients and Servers come and go beside it, so among them its Log
/// would be pruned as it ran, and its warnings go nowhere for the rest of the
/// login. Counted apart, the Log of the one running is among the newest of its
/// kind, since only another login starts another.
const RETAINED_KEEPER_LOG_FILES: usize = 3;
/// Dependencies that log the payloads they carry at their verbose levels, and
/// the most verbose level each is let log at whatever `SHAMAN_LOG` asks: rmcp
/// logs each Broker call whole, Answers included, at debug and trace and its
/// notifications at info; tungstenite logs every frame and message a Relay
/// sends whole at trace; reqwest and hyper-util name the address of every
/// host they connect to — a Relay's among them — at debug and trace; and
/// rustls, wherever a dependency builds it with its logging, names the host
/// whose certificate it is to check — a Relay's among them — at debug and
/// trace. Their warnings and errors say what went wrong without any of that.
/// The platform verifier rustls checks outbound HTTPS certificates with
/// (Relays, the ACP Registry and pricing) logs nothing at all: its errors
/// name the host the certificate was checked for, and the names the
/// certificate holds.
const PAYLOAD_BEARING_TARGETS: [(&str, LevelFilter); 7] = [
    ("rmcp", LevelFilter::WARN),
    ("tungstenite", LevelFilter::WARN),
    ("tokio_tungstenite", LevelFilter::WARN),
    ("reqwest", LevelFilter::WARN),
    ("hyper_util", LevelFilter::WARN),
    ("rustls", LevelFilter::WARN),
    ("rustls_platform_verifier", LevelFilter::OFF),
];

/// The process's role, naming its Log file and stamped into its opening line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Client,
    Server,
    Keeper,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Server => "server",
            Self::Keeper => "keeper",
        }
    }
}

/// Keeps the background Log writer alive; dropping it flushes buffered lines.
pub struct LogGuard {
    _worker: WorkerGuard,
}

/// Routes this process's `tracing` output to a new per-run Log file,
/// filtered by the `SHAMAN_LOG` env var (`EnvFilter` directives).
pub fn init(config: &RuntimeConfig, role: Role) -> Result<LogGuard> {
    init_with_filter_directives(config, role, std::env::var(FILTER_ENV_VAR).ok())
}

/// Routes this process's `tracing` output to a new per-run Log file, filtered
/// by `directives` as by `SHAMAN_LOG` — injectable so tests need not touch
/// process env vars.
pub fn init_with_filter_directives(
    config: &RuntimeConfig,
    role: Role,
    directives: Option<String>,
) -> Result<LogGuard> {
    let log_dir = config.state_dir().join(LOG_DIR);
    // A process that may not make the state directory makes only the Log
    // directory within it, so a state directory removed since it was
    // launched is not made again just to log in.
    let made = if config.makes_dirs() {
        fs::create_dir_all(&log_dir)
    } else {
        crate::paths::create_dir_beneath(config.state_dir(), LOG_DIR).map(drop)
    };
    made.with_context(|| format!("create Log directory {log_dir:?}"))?;
    protect_current_user_directory(&log_dir)?;

    let path = log_dir.join(log_file_name(
        role,
        time::OffsetDateTime::now_utc(),
        std::process::id(),
    ));
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&path)
        .with_context(|| format!("open Log file {path:?}"))?;
    protect_current_user_file(&path)?;
    prune_stale_log_files(&log_dir, RETAINED_LOG_FILES);

    // Lossy, so a disk that stands still costs lines of the Log and never holds up what logs them.
    let (writer, worker) = NonBlockingBuilder::default()
        .buffered_lines_limit(QUEUED_LINES)
        .lossy(true)
        .finish(file);
    let (filter, invalid_directives) = filter_from(directives.as_deref());
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .with_ansi(false)
                .with_filter(filter.and(payload_bound())),
        )
        .try_init()
        .map_err(|error| anyhow!("initialize logging: {error}"))?;
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        channel = config.channel(),
        pid = std::process::id(),
        role = role.as_str(),
        "logging initialized"
    );
    if let Some(directives) = invalid_directives {
        tracing::warn!(
            "ignoring invalid {FILTER_ENV_VAR} filter {directives:?}; using {DEFAULT_FILTER:?}"
        );
    }
    Ok(LogGuard { _worker: worker })
}

fn filter_from(directives: Option<&str>) -> (EnvFilter, Option<String>) {
    match directives {
        Some(directives) if !directives.is_empty() => match EnvFilter::try_new(directives) {
            Ok(filter) => (filter, None),
            Err(_) => (EnvFilter::new(DEFAULT_FILTER), Some(directives.to_owned())),
        },
        _ => (EnvFilter::new(DEFAULT_FILTER), None),
    }
}

/// The bound no `SHAMAN_LOG` directive lifts: every target logs as its own
/// directives say, but [`PAYLOAD_BEARING_TARGETS`] never more verbosely than
/// they allow. It stands beside the directives rather than among them, since
/// among them a more specific directive — `rmcp::service=trace` — would win.
fn payload_bound() -> Targets {
    Targets::new()
        .with_default(LevelFilter::TRACE)
        .with_targets(PAYLOAD_BEARING_TARGETS)
}

fn log_file_name(role: Role, at: time::OffsetDateTime, pid: u32) -> String {
    const TIMESTAMP: &[time::format_description::BorrowedFormatItem<'_>] =
        time::macros::format_description!("[year][month][day]T[hour][minute][second]");
    let timestamp = at.format(TIMESTAMP).expect("format Log file timestamp");
    format!("{timestamp}-{}-{pid}.log", role.as_str())
}

/// Whether the process `pid` has begun its Log as `role` in the Channel's `state_dir`: a Server does so just before
/// it enters the Channel's election.
///
/// An update's helper, of the build being replaced, asks this of the Server of the build replacing it, so it holds the
/// election just until that Server is about to enter it (ADR-0100). That makes the Log's name, `[time]-server-[pid].log`
/// in the state directory's `log`, something one release relies on of the next: renaming it costs the next update
/// that hand-off, which falls back on letting the election go once `election_handoff` is half spent. The tests below
/// hold the name.
pub(crate) fn has_begun_log(state_dir: &Path, role: Role, pid: u32) -> bool {
    let suffix = format!("-{}-{pid}.log", role.as_str());
    fs::read_dir(state_dir.join(LOG_DIR))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .any(|entry| entry.file_name().to_string_lossy().ends_with(&suffix))
}

/// Best-effort removal of the oldest Log files beyond `keep`, and of the oldest
/// Keeper's beyond [`RETAINED_KEEPER_LOG_FILES`]; the timestamped names make
/// lexicographic order chronological.
fn prune_stale_log_files(log_dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return;
    };
    let keeper = format!("-{}-", Role::Keeper.as_str());
    let (keepers, others): (Vec<PathBuf>, Vec<PathBuf>) = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "log") && path.is_file())
        .partition(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().contains(&keeper))
        });
    for (mut files, keep) in [(others, keep), (keepers, RETAINED_KEEPER_LOG_FILES)] {
        if files.len() <= keep {
            continue;
        }
        files.sort();
        for path in files.drain(..files.len() - keep) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_has_begun_its_log_is_seen_to_have_by_its_pid_alone() {
        let state = tempfile::tempdir().unwrap();
        assert!(!has_begun_log(state.path(), Role::Server, 41));
        std::fs::create_dir_all(state.path().join(LOG_DIR)).unwrap();
        std::fs::write(
            state
                .path()
                .join(LOG_DIR)
                .join("20260822T095959-server-41.log"),
            b"",
        )
        .unwrap();
        assert!(has_begun_log(state.path(), Role::Server, 41));
        assert!(!has_begun_log(state.path(), Role::Server, 4));
        assert!(!has_begun_log(state.path(), Role::Client, 41));
    }

    #[test]
    fn log_file_names_sort_chronologically_and_carry_role_and_pid() {
        let first = log_file_name(
            Role::Server,
            time::macros::datetime!(2026-08-22 09:59:59 UTC),
            41,
        );
        let second = log_file_name(
            Role::Client,
            time::macros::datetime!(2026-08-22 10:00:00 UTC),
            42,
        );
        assert_eq!(first, "20260822T095959-server-41.log");
        assert_eq!(second, "20260822T100000-client-42.log");
        assert!(first < second);
    }

    /// A Keeper lasts the login, so however many Clients run beside it, its Log
    /// is not pruned out from under it.
    #[test]
    fn a_keepers_log_is_counted_apart_from_those_that_come_and_go() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let log = |time: u32, role: &str| format!("20260822T{time:06}-{role}-1.log");
        std::fs::write(dir.path().join(log(0, "keeper")), "").unwrap();
        for time in 1..=30 {
            std::fs::write(dir.path().join(log(time, "client")), "").unwrap();
        }
        prune_stale_log_files(dir.path(), 2);
        let remaining = |dir: &Path| {
            let mut names = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        assert_eq!(
            remaining(dir.path()),
            [log(0, "keeper"), log(29, "client"), log(30, "client")]
        );

        for time in 31..=35 {
            std::fs::write(dir.path().join(log(time, "keeper")), "").unwrap();
        }
        prune_stale_log_files(dir.path(), 2);
        assert_eq!(
            remaining(dir.path()),
            [
                log(29, "client"),
                log(30, "client"),
                log(33, "keeper"),
                log(34, "keeper"),
                log(35, "keeper"),
            ],
            "Keepers' Logs stay bounded too"
        );
    }

    #[test]
    fn pruning_removes_only_the_oldest_log_files_beyond_the_cap() {
        let dir = tempfile::tempdir().expect("create temp dir");
        for name in [
            "20260822T100000-client-1.log",
            "20260822T100001-client-2.log",
            "20260822T100002-server-3.log",
            "notes.txt",
        ] {
            fs::write(dir.path().join(name), b"x").expect("write file");
        }
        prune_stale_log_files(dir.path(), 2);
        let mut remaining = fs::read_dir(dir.path())
            .expect("list dir")
            .flatten()
            .map(|entry| entry.file_name().into_string().expect("file name"))
            .collect::<Vec<_>>();
        remaining.sort();
        assert_eq!(
            remaining,
            [
                "20260822T100001-client-2.log",
                "20260822T100002-server-3.log",
                "notes.txt",
            ]
        );
    }

    #[test]
    fn invalid_filter_directives_fall_back_to_the_default() {
        let (_, invalid) = filter_from(Some("not a === filter"));
        assert_eq!(invalid.as_deref(), Some("not a === filter"));
        let (_, invalid) = filter_from(Some("shaman=debug"));
        assert_eq!(invalid, None);
        let (_, invalid) = filter_from(None);
        assert_eq!(invalid, None);
    }

    /// However verbose `SHAMAN_LOG` asks the Log to be — at any level, and naming
    /// the dependency outright — a dependency that logs the payloads it carries
    /// is held to its warnings and errors, or to nothing where even its errors
    /// carry them, while Shaman's own lines are written as verbosely as asked.
    #[test]
    fn a_dependency_logging_payloads_is_held_to_warnings_whatever_the_filter_asks() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let config = RuntimeConfig::new(dir.path(), "logtest").expect("build runtime config");
        let guard = init_with_filter_directives(
            &config,
            Role::Server,
            Some(
                "trace,rmcp=trace,rmcp::service=trace,tungstenite=trace,reqwest::connect=trace,\
                 hyper_util=trace,rustls=trace,rustls_platform_verifier=trace"
                    .to_owned(),
            ),
        )
        .expect("initialize logging");
        tracing::trace!(target: "rmcp::service", evt = "tok-trace-payload", "new event");
        tracing::debug!(target: "rmcp::service", request = "tok-debug-payload", "received request");
        tracing::info!(target: "rmcp::service", notification = "tok-info-payload", "received");
        tracing::warn!(target: "rmcp::service", "response error kept");
        tracing::trace!(target: "tungstenite::protocol", "Received message tok-relay-code");
        tracing::trace!(target: "tokio_tungstenite", "frame tok-relay-frame");
        tracing::debug!(target: "reqwest::connect", "starting new connection: tok-relay-host");
        tracing::debug!(target: "hyper_util::client", "connecting to tok-relay-address");
        tracing::debug!(target: "rustls::client::hs", "No cached session for tok-relay-name");
        tracing::error!(
            target: "rustls_platform_verifier::verification::others",
            "failed to verify TLS certificate: not valid for name tok-relay-certificate"
        );
        tracing::trace!(marker = "shaman-trace", "Shaman's own trace line");
        drop(guard);
        let log_dir = config.state_dir().join(LOG_DIR);
        let contents = fs::read_dir(&log_dir)
            .expect("list Log dir")
            .flatten()
            .map(|entry| fs::read_to_string(entry.path()).expect("read Log file"))
            .collect::<String>();
        for payload in [
            "tok-trace-payload",
            "tok-debug-payload",
            "tok-info-payload",
            "tok-relay-code",
            "tok-relay-frame",
            "tok-relay-host",
            "tok-relay-address",
            "tok-relay-name",
            "tok-relay-certificate",
        ] {
            assert!(!contents.contains(payload), "{payload} reached the Log");
        }
        assert!(contents.contains("response error kept"), "{contents}");
        assert!(contents.contains("Shaman's own trace line"), "{contents}");
    }

    #[test]
    fn init_writes_structured_lines_into_a_per_run_state_dir_file() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let config = RuntimeConfig::new(dir.path(), "logtest").expect("build runtime config");
        let guard =
            init_with_filter_directives(&config, Role::Client, None).expect("initialize logging");
        tracing::info!(marker = "init-test", "hello from the logging test");
        drop(guard);
        let log_dir = config.state_dir().join(LOG_DIR);
        let entries = fs::read_dir(&log_dir)
            .expect("list Log dir")
            .flatten()
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 1);
        let contents = fs::read_to_string(entries[0].path()).expect("read Log file");
        assert!(contents.contains("logging initialized"));
        assert!(contents.contains("hello from the logging test"));
        assert!(contents.contains("marker=\"init-test\""));
    }
}

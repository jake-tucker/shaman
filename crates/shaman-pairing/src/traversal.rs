//! Local transport diagnostics. Never included in pairing messages or redacted history.
//! Record endpoints and outcomes, never whole offers, packets, keys or login proofs.
use std::{
    collections::VecDeque,
    fmt,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 2048;
static RECENT: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();

/// Thin clients have no server log. Keep a bounded process-local trace for
/// explicit copy, including attempts before a connection could be established.
pub fn enable_history() {
    RECENT.get_or_init(Default::default);
}

pub fn history() -> String {
    let mut output =
        String::from("Shaman traversal diagnostics (all connections, Unix milliseconds)\n");
    if let Some(recent) = RECENT.get() {
        let lines = recent.lock().unwrap_or_else(|e| e.into_inner());
        for line in lines.iter() {
            output.push_str(line);
            output.push('\n');
        }
    }
    output
}

pub fn record(message: fmt::Arguments<'_>) {
    tracing::info!(target: "shaman::traversal", "{message}");
    if let Some(recent) = RECENT.get() {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let line = format!("{time} {message}");
        #[cfg(target_os = "ios")]
        {
            // Opt in for a single devicectl --console launch over USB.
            use std::io::Write;
            static CAPTURE: OnceLock<Option<std::sync::mpsc::SyncSender<String>>> = OnceLock::new();
            if let Some(writer) =
                CAPTURE.get_or_init(|| capture::start(&std::env::temp_dir()).map(|(tx, _)| tx))
            {
                let _ = writer.try_send(line.clone());
            }
            static STDOUT: OnceLock<bool> = OnceLock::new();
            if *STDOUT.get_or_init(|| std::env::var_os("SHAMAN_TRAVERSAL_STDOUT").is_some()) {
                let _ = writeln!(std::io::stdout().lock(), "[shaman-traversal] {line}");
            }
        }
        let mut lines = recent.lock().unwrap_or_else(|e| e.into_inner());
        if lines.len() == LIMIT {
            lines.pop_front();
        }
        lines.push_back(line);
    }
}

#[macro_export]
macro_rules! traversal_event {
    ($($arg:tt)*) => { $crate::traversal::record(format_args!($($arg)*)) };
}

// Scope the timings to this packet dial. Concurrent joins for the same peer
// share neither an ID nor a clock, even when polled on the same thread.
tokio::task_local! {
    static ACTIVE_DIAL: (String, tokio::time::Instant);
}

/// Retain the dial identity for the initial health exchange on this carrier.
pub fn current_relay_dial() -> Option<String> {
    ACTIVE_DIAL.try_with(|(label, _)| label.clone()).ok()
}

pub(crate) fn join_stage(stage: &str) {
    let _ = ACTIVE_DIAL.try_with(|(label, start)| {
        crate::traversal_event!("{label} {stage} elapsed={:?}", start.elapsed());
    });
}

/// Identify overlapping attempts for the same server, including futures
/// dropped by another winner, the overall deadline or a departing caller.
pub(crate) struct RelayDial {
    label: String,
    start: tokio::time::Instant,
    finished: bool,
}

impl RelayDial {
    pub(crate) fn start(server: shaman_identity::Fingerprint) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        Self {
            label: format!("relay server={} attempt={id}", server.short_hex()),
            start: tokio::time::Instant::now(),
            finished: false,
        }
    }

    pub(crate) fn event(&self, message: &str) {
        crate::traversal_event!(
            "{} {message} elapsed={:?}",
            self.label,
            self.start.elapsed()
        );
    }

    pub(crate) async fn track_packet<F: Future>(&self, dial: F) -> F::Output {
        ACTIVE_DIAL
            .scope((self.label.clone(), self.start), dial)
            .await
    }

    pub(crate) fn finish(&mut self, message: &str) {
        self.finished = true;
        self.event(message);
    }
}

impl Drop for RelayDial {
    fn drop(&mut self) {
        if !self.finished {
            self.event("cancelled");
        }
    }
}

// A developer may arm one launch via devicectl in the app's temporary
// directory. Nothing is recorded to disk on ordinary launches. The marker
// becomes the trace so the collector can check its unique first line.
#[cfg(any(target_os = "ios", test))]
mod capture {
    use std::{
        fs,
        io::Write,
        path::Path,
        sync::mpsc,
        time::{Duration, Instant},
    };

    const WINDOW: Duration = Duration::from_secs(15 * 60);

    pub(super) fn start(
        dir: &Path,
    ) -> Option<(mpsc::SyncSender<String>, std::thread::JoinHandle<()>)> {
        let marker = dir.join("shaman-traversal.once");
        let file = fs::OpenOptions::new().append(true).open(&marker).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > 128 || meta.modified().ok()?.elapsed().ok()? > WINDOW {
            return None;
        }
        fs::rename(marker, dir.join("shaman-traversal.log")).ok()?;
        let (tx, rx) = mpsc::sync_channel::<String>(256);
        let writer = std::thread::Builder::new()
            .name("traversal-log".into())
            .spawn(move || {
                let mut remaining = 1024 * 1024 - meta.len() as usize;
                let mut output = file;
                let until = Instant::now() + WINDOW;
                while let Some(wait) = until.checked_duration_since(Instant::now()) {
                    let Ok(line) = rx.recv_timeout(wait) else {
                        break;
                    };
                    if line.len() >= remaining || writeln!(output, "{line}").is_err() {
                        break;
                    }
                    remaining -= line.len() + 1;
                }
            })
            .ok()?;
        Some((tx, writer))
    }

    #[test]
    fn traversal_capture_is_opt_in_and_consumes_one_launch_marker() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        assert!(start(dir).is_none());
        let marker = dir.join("shaman-traversal.once");
        fs::write(&marker, "capture id\n").unwrap();
        let (sender, writer) = start(dir).unwrap();
        assert!(!marker.exists());
        assert!(start(dir).is_none());
        sender.send("123 probe".into()).unwrap();
        sender.send("x".repeat(1024 * 1024)).unwrap();
        drop(sender);
        writer.join().unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("shaman-traversal.log")).unwrap(),
            "capture id\n123 probe\n"
        );
    }
}

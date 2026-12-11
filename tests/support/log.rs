//! The Log of this process, as a test reads it back: whatever thread wrote to
//! it, since a Server keeps a token, reads a file and waits on a Provider on
//! threads a test's own subscriber never hears.
//!
//! A process has one Log, so this is the one place a test sets it, and every
//! test that reads it shares it. Under `cargo nextest` each has a process to
//! itself; under `cargo test` it holds what the tests beside it log as well.

use std::sync::{
    Arc, Mutex, MutexGuard, Once, PoisonError,
    atomic::{AtomicUsize, Ordering},
};

use tracing_subscriber::{Layer as _, filter::dynamic_filter_fn, layer::SubscriberExt as _};

/// What was logged while anything captured it.
static LOGGED: Mutex<Vec<u8>> = Mutex::new(Vec::new());
/// How many capture it now.
static CAPTURING: AtomicUsize = AtomicUsize::new(0);

fn logged() -> MutexGuard<'static, Vec<u8>> {
    LOGGED.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Writer;

impl std::io::Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        logged().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything logged from when it was made until it is dropped, at every
/// level.
#[derive(Clone)]
pub struct CapturedLog(Arc<Capture>);

struct Capture {
    from: usize,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let mut logged = logged();
        // Nobody reads any of it any more.
        if CAPTURING.fetch_sub(1, Ordering::SeqCst) == 1 {
            *logged = Vec::new();
        }
    }
}

impl CapturedLog {
    pub fn begin() -> Self {
        static SET: Once = Once::new();
        SET.call_once(|| {
            let lines = tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(|| Writer)
                .with_filter(dynamic_filter_fn(|_, _| {
                    CAPTURING.load(Ordering::SeqCst) > 0
                }));
            tracing::subscriber::set_global_default(tracing_subscriber::registry().with(lines))
                .expect("a test sets this process's Log here alone");
        });
        let logged = logged();
        CAPTURING.fetch_add(1, Ordering::SeqCst);
        Self(Arc::new(Capture { from: logged.len() }))
    }

    /// What has been logged so far.
    pub fn so_far(&self) -> String {
        String::from_utf8_lossy(&logged()[self.0.from..]).into_owned()
    }

    /// What has been logged so far, once it has been heard that a thread of
    /// its own is: for a test that asserts something is not there, which a Log
    /// that hears nothing would always pass.
    pub fn heard(&self) -> String {
        let said = format!("heard {}", uuid::Uuid::new_v4());
        std::thread::scope(|scope| scope.spawn(|| tracing::trace!("{said}")).join())
            .expect("a thread logs");
        let logged = self.so_far();
        assert!(
            logged.contains(&said),
            "the Log hears no thread but its own"
        );
        logged
    }
}

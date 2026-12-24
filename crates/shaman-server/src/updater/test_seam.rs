//! What a binary a test patches apart does under the updater's test override, beyond reporting its version (ADR-0099):
//! stand in for the desktop app an apply closes and opens again, or fail as a broken release would, so the real-binary
//! tests see an apply recover. Compiled only where the override is, so no release build carries any of it.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use super::access::{FaultMode, TEST_CONFIG_VARIABLE, TestRole, this_test_binary};

/// How long a stand-in desktop app runs at most, should the test that started it never end it.
const STANDIN_LIFETIME: Duration = Duration::from_secs(120);

/// Whether a stand-in asked to close refuses.
static REFUSES_CLOSE: AtomicBool = AtomicBool::new(false);
/// Whether a stand-in has been asked to close.
static ASKED_TO_CLOSE: AtomicBool = AtomicBool::new(false);

/// Where the stand-in desktop apps a test runs say they were started and closed: `standin-desktop/` beside the
/// override's file.
pub fn standin_markers(config: &Path) -> PathBuf {
    config
        .parent()
        .unwrap_or(Path::new("."))
        .join("standin-desktop")
}

/// What this process does instead of being Shaman, where the override makes it something else: the exit code it ends
/// with, or `None` to go on as Shaman.
pub fn instead() -> Option<ExitCode> {
    let (role, fault) = this_test_binary()?;
    match (role, fault) {
        (TestRole::StandinDesktop, fault) => {
            Some(stand_in_desktop(fault == FaultMode::RefuseClose))
        }
        (TestRole::Shaman, FaultMode::FailSmokeCheck)
            if std::env::args().any(|argument| argument == "--version" || argument == "-V") =>
        {
            Some(ExitCode::FAILURE)
        }
        (TestRole::Shaman, _) => None,
    }
}

/// Fails as the override says this binary fails as a Server, once it holds the election and its storage is open:
/// migrating the Session database past any schema an older build reads and crashing, leaving the migration in the WAL;
/// or never becoming ready.
pub async fn fault_once_elected(data_dir: &Path) {
    let Some((TestRole::Shaman, fault)) = this_test_binary() else {
        return;
    };
    match fault {
        FaultMode::MigrateThenCrash => {
            use diesel::{Connection, RunQueryDsl, sqlite::SqliteConnection};
            let database = data_dir.join("shaman.db");
            if let Some(url) = database.to_str()
                && let Ok(mut connection) = SqliteConnection::establish(url)
            {
                let _ = diesel::sql_query("PRAGMA wal_autocheckpoint = 0").execute(&mut connection);
                let _ = diesel::sql_query(
                    "INSERT INTO __diesel_schema_migrations (version, run_on) \
                     VALUES ('99999999999999', CURRENT_TIMESTAMP)",
                )
                .execute(&mut connection);
                eprintln!("test seam: migrated past every schema, and crashing");
                // Ended with nothing closed, so the migration stays in the WAL a crash leaves.
                std::process::exit(3);
            }
        }
        FaultMode::HangBeforeHealth => {
            eprintln!("test seam: never becoming ready");
            std::future::pending::<()>().await;
        }
        FaultMode::Healthy | FaultMode::FailSmokeCheck | FaultMode::RefuseClose => {}
    }
}

/// Stands in for the desktop app: says it started, as which build, runs until asked to close as an apply asks the desktop app — by
/// `SIGTERM` on Unix, `WM_CLOSE` to its window on Windows — then says it closed and exits; or, where it `refuses`,
/// stays open whatever it is asked. It ends of itself once its test's markers are gone, or after a while.
fn stand_in_desktop(refuses: bool) -> ExitCode {
    REFUSES_CLOSE.store(refuses, Ordering::SeqCst);
    let Some(config) = std::env::var_os(TEST_CONFIG_VARIABLE) else {
        return ExitCode::FAILURE;
    };
    let markers = standin_markers(Path::new(&config));
    let pid = std::process::id();
    let identity = crate::build_identity::for_current_executable().unwrap_or_default();
    if std::fs::create_dir_all(&markers).is_err() {
        return ExitCode::FAILURE;
    }
    let _ = std::fs::write(markers.join(format!("{pid}.started")), identity.as_bytes());
    listen_for_close();
    let deadline = Instant::now() + STANDIN_LIFETIME;
    while Instant::now() < deadline && markers.is_dir() {
        pump_messages();
        if ASKED_TO_CLOSE.load(Ordering::SeqCst) && !refuses {
            let _ = std::fs::write(markers.join(format!("{pid}.closed")), b"closed");
            return ExitCode::SUCCESS;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    ExitCode::SUCCESS
}

#[cfg(unix)]
fn listen_for_close() {
    let asked = std::sync::Arc::new(AtomicBool::new(false));
    if signal_hook::flag::register(signal_hook::consts::SIGTERM, asked.clone()).is_ok() {
        std::thread::spawn(move || {
            loop {
                if asked.load(Ordering::SeqCst) {
                    ASKED_TO_CLOSE.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
    }
}

#[cfg(unix)]
fn pump_messages() {}

#[cfg(windows)]
mod window {
    //! A hidden top-level window, which `WM_CLOSE` reaches as it reaches the desktop app's.

    use std::sync::atomic::Ordering;

    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            RegisterClassW, TranslateMessage, WM_CLOSE, WNDCLASSW, WS_OVERLAPPED,
        },
    };

    use super::{ASKED_TO_CLOSE, REFUSES_CLOSE};

    unsafe extern "system" fn procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_CLOSE {
            if !REFUSES_CLOSE.load(Ordering::SeqCst) {
                ASKED_TO_CLOSE.store(true, Ordering::SeqCst);
            }
            return 0;
        }
        // SAFETY: what this window does not handle goes to the default.
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    pub(super) fn open() {
        let class: Vec<u16> = "ShamanStandinDesktop\0".encode_utf16().collect();
        // SAFETY: the class and window live for the process; nothing here is freed.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let mut definition: WNDCLASSW = std::mem::zeroed();
            definition.lpfnWndProc = Some(procedure);
            definition.hInstance = instance;
            definition.lpszClassName = class.as_ptr();
            RegisterClassW(&definition);
            CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
        }
    }

    pub(super) fn pump() {
        // SAFETY: a message read and dispatched on the thread that made the window.
        unsafe {
            let mut message: MSG = std::mem::zeroed();
            while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

#[cfg(windows)]
fn listen_for_close() {
    window::open();
}

#[cfg(windows)]
fn pump_messages() {
    window::pump();
}

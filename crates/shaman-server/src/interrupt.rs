//! Sending Ctrl-C to a process tree on Windows, from a process that does that
//! and nothing else.
//!
//! Windows sends Ctrl-C to everything sharing a console, and only from within
//! it, so whoever sends it has to join the console of the tree it is meant for.
//! A Server that did so itself would take the event along with the tree, and
//! so would whatever it happened to start at that moment without asking for a
//! console apart. It runs [`COMMAND`] instead, which takes the event, and is
//! gone.

use std::{
    io,
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use windows_sys::Win32::System::Console::{
    AttachConsole, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
};

/// The hidden subcommand that interrupts the tree of the process named.
pub const COMMAND: &str = "__interrupt";

/// How long the event is waited for here, where it is heard as it is in the
/// tree: a console left before it goes round takes the event with it.
const HEARD_WITHIN: Duration = Duration::from_secs(1);

static HEARD: AtomicBool = AtomicBool::new(false);

/// Takes the event here, so that this process outlives the sending of it.
unsafe extern "system" fn hear(event: u32) -> windows_sys::core::BOOL {
    if event != CTRL_C_EVENT {
        return 0;
    }
    HEARD.store(true, Ordering::Release);
    1
}

/// Interrupts everything sharing the console of `process`, as a process of its
/// own run for that, and says why on standard error where it could not.
pub fn run(process: u32) -> ExitCode {
    match interrupt(process, || ()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// Sends Ctrl-C to every process sharing the console of `process`, running
/// `joined` once this one shares it too. It leaves this process with no
/// console, and is for one that does nothing else.
pub(crate) fn interrupt(process: u32, joined: impl FnOnce()) -> io::Result<()> {
    let done = |succeeded: windows_sys::core::BOOL| match succeeded {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    };
    // SAFETY: none of these is given anything but numbers and a handler that
    // lives as long as the process. A process has one console at a time, and
    // may be launched heeding no Ctrl-C at all.
    unsafe {
        FreeConsole();
        done(AttachConsole(process))?;
        done(SetConsoleCtrlHandler(Some(hear), 1))?;
        done(SetConsoleCtrlHandler(None, 0))?;
    }
    joined();
    // SAFETY: as above.
    done(unsafe { GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) })?;
    let until = Instant::now() + HEARD_WITHIN;
    while !HEARD.load(Ordering::Acquire) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
    }
    unsafe { FreeConsole() };
    Ok(())
}

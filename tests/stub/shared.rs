//! What `shaman-test-stub` and the fixtures over it (`tests/support/test_stub.rs`)
//! agree on, in one place both include: where a scenario is named, how a recorded line
//! is escaped, and how a call that is under way is marked. Nothing here goes beyond the
//! standard library, as the stub does not.

use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
};

/// Names the scenario directory of `gh`, where it is not the one `gh` is run from.
pub const GH_SCENARIO: &str = "SHAMAN_TEST_STUB_GH";
/// Names the scenario directory of a hook.
pub const HOOK_SCENARIO: &str = "SHAMAN_TEST_STUB_HOOKS";

/// The variables Shaman sets for a `gh` subprocess (ADR-0109): prompts disabled, and the
/// D-Bus session bus disabled where the session has none of its own.
pub const GH_SET_ENV: &[&str] = &["GH_PROMPT_DISABLED", "DBUS_SESSION_BUS_ADDRESS"];
/// The variables a `gh` subprocess must not carry: one would print its traffic, and the
/// others would answer for a host they were never meant for.
pub const GH_CLEARED_ENV: &[&str] = &["GH_DEBUG", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"];
/// The variables Shaman leaves a `gh` subprocess as it finds them.
pub const GH_PASSED_ENV: &[&str] = &["GH_TOKEN", "GITHUB_TOKEN", "GH_HOST"];

/// Every variable a `gh` call records of its environment.
pub fn gh_recorded_env() -> impl Iterator<Item = &'static str> {
    GH_SET_ENV
        .iter()
        .chain(GH_CLEARED_ENV)
        .chain(GH_PASSED_ENV)
        .copied()
}

/// `text` on one line: each backslash doubled, each line feed written `\n` and each
/// carriage return `\r`, so nothing reading it line by line loses either.
pub fn one_line(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// The text [`one_line`] wrote as `line`.
pub fn from_one_line(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut characters = line.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            text.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => text.push('\n'),
            Some('r') => text.push('\r'),
            Some(escaped) => text.push(escaped),
            None => text.push('\\'),
        }
    }
    text
}

/// A call under way, marked by a file in its scenario's `running` directory named for
/// its process, which it holds an OS file lock on while it runs. However the call ends —
/// killed at a timeout included — the OS lets go of the lock, so a marker nobody holds
/// is one a call left behind, which [`count_running`] counts as nothing and clears.
pub struct Running {
    path: PathBuf,
    _held: File,
}

impl Running {
    /// Marks this process's call as under way in `directory`. The marker is locked
    /// before it is named, so no count ever finds it unheld.
    pub fn start(directory: &Path) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        let process = std::process::id();
        let starting = directory.join(format!(".{process}.starting"));
        let held = File::create(&starting)?;
        held.lock()?;
        let path = directory.join(process.to_string());
        fs::rename(&starting, &path)?;
        Ok(Self { path, _held: held })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// How many calls are under way in `directory`: the markers a live call holds,
/// clearing any left by one that was killed. Each marker is probed with a shared lock,
/// which its live owner's exclusive lock refuses and which another count's probe does
/// not, so two counts never take each other's probe for a live call.
pub fn count_running(directory: &Path) -> usize {
    let Ok(entries) = fs::read_dir(directory) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter(|entry| {
            let marker = entry.path();
            let Ok(probe) = File::open(&marker) else {
                return false;
            };
            match probe.try_lock_shared() {
                Err(TryLockError::WouldBlock) => true,
                Ok(()) => {
                    drop(probe);
                    let _ = fs::remove_file(&marker);
                    false
                }
                Err(TryLockError::Error(_)) => false,
            }
        })
        .count()
}

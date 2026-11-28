//! The executable refuses what it was given before any window opens.
//!
//! Run under `--release` too (`desktop.yml` does), where Rune's `tooling` is off: there even Rune's own flags are refused,
//! which is how a released executable is seen to take none of them and to hold no scenes to picture.

use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// Long enough for a debug executable to start on a busy runner; a refusal comes long before it.
const LIMIT: Duration = Duration::from_secs(60);

fn launched_with(arguments: &[&str]) -> Output {
    let start = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_shaman-desktop"))
        .args(arguments)
        // A Channel of the test's own, so nothing it does reaches a window of the reader's.
        .env("SHAMAN_CHANNEL", "shaman-desktop-arguments-test")
        .output()
        .expect("the executable starts");
    assert!(
        start.elapsed() < LIMIT,
        "{arguments:?} took {:?}",
        start.elapsed()
    );
    output
}

fn assert_refused(arguments: &[&str]) {
    let output = launched_with(arguments);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{arguments:?}: {stderr}");
    assert!(
        stderr.contains("takes no arguments of its own"),
        "{arguments:?}: {stderr}"
    );
    assert!(stderr.contains(arguments[0]), "{arguments:?}: {stderr}");
}

#[test]
fn an_argument_it_does_not_know_is_refused() {
    assert_refused(&["--bogus"]);
    assert_refused(&["a-file.txt"]);
}

#[test]
fn it_neither_serves_nor_keeps_a_server() {
    assert_refused(&["__server"]);
    assert_refused(&["__keep-server"]);
}

#[test]
fn only_a_debug_build_takes_runes_flags() {
    if cfg!(debug_assertions) {
        let output = launched_with(&["--list-scenes"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.stdout.is_empty(), "a debug build lists its scenes");
    } else {
        assert_refused(&["--list-scenes"]);
        let picture = tempfile::tempdir().unwrap().path().join("refused.png");
        assert_refused(&["--snap", picture.to_str().unwrap()]);
        assert!(!picture.exists(), "a release build pictures nothing");
    }
}

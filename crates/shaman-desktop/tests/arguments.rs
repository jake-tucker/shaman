//! The executable refuses what it was given before any window opens.
//!
//! Run with `ci/without-tooling.toml` too (`desktop.yml` does), which turns Rune's `tooling` off as a release has it:
//! there even Rune's own flags are refused, which is how a released executable is seen to take none of them and to hold
//! no scenes to picture. A run that opened a window instead would not end of itself, and is killed and failed at the
//! deadline.

mod support;

use std::process::{Command, Output};

fn launched_with(arguments: &[&str]) -> Output {
    support::run_to_deadline(
        Command::new(env!("CARGO_BIN_EXE_shaman-desktop"))
            .args(arguments)
            // A Channel of the test's own, so nothing it does reaches a window of the reader's.
            .env("SHAMAN_CHANNEL", "shaman-desktop-arguments-test"),
    )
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
        let pictures = tempfile::tempdir().unwrap();
        let picture = pictures.path().join("refused.png");
        assert_refused(&["--snap", picture.to_str().unwrap()]);
        assert!(!picture.exists(), "a release build pictures nothing");
        assert_refused(&["--snap-scenes", pictures.path().to_str().unwrap()]);
    }
}

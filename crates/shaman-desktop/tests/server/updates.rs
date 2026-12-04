//! The app asking this machine's Server to apply an update (ADR-0100), against a real Server and a release of the
//! test's own: on macOS the app spawns the apply helper the Server hands it, in a process of its own, so the helper
//! carries the app's signature for App Management; elsewhere the Server spawns it. The window's own following of an
//! apply — its overlay, its hand-over to the new build and a rollback's Notice — is `src/served.rs`'s.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shaman::protocol::update::UpdateState;
use shaman::server::{self, ServerTimings};
use shaman::updater::ReleaseSource;
use shaman::updater::UpdaterAccess;

use super::release::{RUNNING, Release, TARGET, access};
use super::{Channel, DrivenModel, Inert, PROGRESS_DEADLINE, runtime};

/// What the stand-in apply helper writes beside the handoff it was handed: that the app spawned it.
const SPAWNED: &str = "spawned-by-the-app";

/// The apply helper as this executable stands in for it, given `--handoff <path>`: notes beside the handoff that it
/// was spawned, and with what, and leaves the apply to the test.
pub(super) fn stand_in_helper(arguments: &[String]) -> ExitCode {
    let [flag, handoff] = arguments else {
        eprintln!("the helper takes --handoff <path>, not {arguments:?}");
        return ExitCode::from(2);
    };
    assert_eq!(flag, "--handoff");
    std::fs::write(spawned_marker(Path::new(handoff)), handoff).expect("note the spawn");
    ExitCode::SUCCESS
}

/// Where the stand-in helper notes that it was spawned for `handoff`.
fn spawned_marker(handoff: &Path) -> PathBuf {
    handoff.with_extension(SPAWNED)
}

/// Waits for `holds`, failing as `what` past the deadline.
fn until(what: &str, holds: impl Fn() -> bool) {
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    while !holds() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ── The tests ───────────────────────────────────────────────────────────────

/// The app checks, the Server stages the release, and the app asks for it applied: on macOS it is handed the helper
/// and its handoff and spawns the helper itself, which so carries the app's signature for App Management; elsewhere
/// the Server spawns it. Either way the handoff says which, and the app watches the apply.
pub(super) fn an_apply_the_app_asks_for_is_handed_to_its_helper_as_the_platform_spawns_it() {
    let runtime = runtime();
    let channel = Channel::new("desktop-test-update-apply");
    let release = Release::new();
    let base = release.serve();
    let install = tempfile::tempdir().expect("an install directory");
    let launched = Arc::new(Mutex::new(Vec::new()));
    let source = ReleaseSource::served_at(&base, vec![release.key.trusted_key()]);
    let server = runtime
        .block_on(server::spawn_with_provider_and_timings(
            channel.server_config(),
            Arc::new(Inert),
            timings(access(source, install.path(), launched.clone())),
        ))
        .expect("a Server in this process");
    let home = tempfile::tempdir().expect("a home");
    let mut driven = DrivenModel::on(channel.client_config(), home.path().to_owned());
    driven.until("the Server answers with how its updater stands", |d| {
        d.model.settings_received() && d.model.update().snapshot().is_some()
    });

    assert!(
        driven.model.update_mut().ask_check(),
        "a check may be asked"
    );
    driven.reply(Vec::new());
    driven.until("the release is staged and ready", |d| {
        d.model.update().can_apply()
    });

    assert!(driven.model.update_mut().ask_apply());
    driven.reply(Vec::new());
    driven.until("the Server says the apply is under way", |d| {
        matches!(
            d.model.update().snapshot().map(|snapshot| &snapshot.state),
            Some(UpdateState::Applying { target_version }) if target_version == TARGET
        )
    });
    let apply = driven
        .model
        .update()
        .apply()
        .expect("the app watches the apply");
    assert!(apply.initiated());
    assert_eq!(apply.from_version, RUNNING);

    let handoff = if cfg!(target_os = "macos") {
        let handoff = channel
            .server_config()
            .data_dir()
            .join("updates")
            .join("handoff.json");
        let marker = spawned_marker(&handoff);
        until("the app spawns the helper", || marker.is_file());
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            handoff.display().to_string(),
            "the helper was handed the handoff the Server wrote"
        );
        assert!(
            launched.lock().unwrap().is_empty(),
            "the Server leaves the helper to the app"
        );
        handoff
    } else {
        until("the Server launches the helper", || {
            !launched.lock().unwrap().is_empty()
        });
        launched.lock().unwrap()[0].clone()
    };
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&handoff).expect("the handoff stands"))
            .expect("the handoff is JSON");
    assert_eq!(
        written["caller_spawn"],
        serde_json::Value::Bool(cfg!(target_os = "macos")),
        "the app asks to spawn the helper itself on macOS alone"
    );
    assert!(written["gui_env"].is_object());

    runtime
        .block_on(server.shutdown())
        .expect("the Server stops");
}

/// The Server's timings, its updater handed `updates`.
fn timings(updates: UpdaterAccess) -> ServerTimings {
    let mut timings = ServerTimings::default().without_scheduled_worktree_reclaim();
    timings.updates = updates;
    timings
}

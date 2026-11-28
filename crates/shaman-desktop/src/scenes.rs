//! The window's scenes: named states that `--snap` pictures and the tests draw, one catalogue for both.
//!
//! Compiled into debug and test builds only, so a released executable holds no scenes and no fake state. A scene sets
//! the window's state and nothing else: the form it paints in is `--theme light|dark` on the command line and
//! `Env::new(dark, scale)` in a test. `--list-scenes` names them.

use std::path::PathBuf;

use shaman_managed_client::StartupFailure;
use shaman_protocol::AppearanceMode;

use crate::platform::Platform;
use crate::start::{Cause, StartFailure};
use crate::whole_window::{ServerStanding, StartFailed, Starting, WholeWindow};
use crate::window::{Scene, Window};

/// Every scene, by name. A platform's scene is named by the platform, and draws the window attached to its Server.
pub(crate) const SCENES: &[Scene] = &[
    (Platform::Mac.name(), |w| attached(w, Platform::Mac)),
    (Platform::Windows.name(), |w| attached(w, Platform::Windows)),
    (Platform::Linux.name(), |w| attached(w, Platform::Linux)),
    // Attached, under Settings that pin a form: with `--theme` the other way, a form pinned against the OS's.
    ("pinned-light", |w| pinned(w, AppearanceMode::Light)),
    ("pinned-dark", |w| pinned(w, AppearanceMode::Dark)),
    // The first half second of a start: the band alone.
    ("opening", |w| {
        w.server = ServerStanding::opening();
    }),
    ("starting", |w| {
        w.server = ServerStanding::WholeWindow(WholeWindow::Starting(Starting::shown()));
    }),
    ("start-failed", |w| {
        failed(w, Cause::Startup(StartupFailure::Exited), false);
    }),
    ("start-failed-log", |w| {
        failed(w, Cause::Startup(StartupFailure::Exited), true);
    }),
    ("start-failed-missing", |w| {
        let carried = PathBuf::from("target/debug/shaman");
        failed(w, Cause::Missing { carried }, false);
    }),
    // A development build whose `shaman` was built from other source than the app.
    ("start-failed-wire", |w| {
        failed(w, Cause::Startup(StartupFailure::WireDiffers), false);
    }),
];

/// Attached to its Server, whose Settings say "system", laid out for `platform`.
fn attached(window: &mut Window, platform: Platform) {
    window.platform = platform;
    window.server = ServerStanding::Attached;
    window.mode = Some(AppearanceMode::System);
}

/// Attached, laid out for this build's platform, under Settings that pin the form `mode` names. A scene sets no
/// native frame, which a scene's picture does not hold: the frame is forced as Settings land.
fn pinned(window: &mut Window, mode: AppearanceMode) {
    attached(window, Platform::current());
    window.mode = Some(mode);
}

/// A development build's start that failed for `cause`, its log's tail shown where `log_open`.
fn failed(window: &mut Window, cause: Cause, log_open: bool) {
    window.development = true;
    window.server = ServerStanding::WholeWindow(WholeWindow::StartFailed(StartFailed {
        failure: start_failure(cause),
        log_open,
    }));
}

/// A start that failed for `cause`, with a log of a few lines.
pub(crate) fn start_failure(cause: Cause) -> StartFailure {
    StartFailure {
        cause,
        error: None,
        log: Some(PathBuf::from("~/.local/state/shaman/debug/server.log")),
        log_tail: Some(
            "2026-11-28T09:14:02Z  INFO shaman::server: starting\n\
             2026-11-28T09:14:02Z ERROR shaman::server: open the Session database: disk I/O error"
                .to_owned(),
        ),
    }
}

/// The scene that lays the window out for `platform`.
#[cfg(test)]
pub(crate) fn lay_out_for(platform: Platform) -> fn(&mut Window) {
    scene(platform.name())
}

/// The scene named `name`.
#[cfg(test)]
pub(crate) fn scene(name: &str) -> fn(&mut Window) {
    SCENES
        .iter()
        .find(|(scene, _)| *scene == name)
        .map(|(_, set)| *set)
        .unwrap_or_else(|| panic!("no scene named {name:?}"))
}

//! The window's scenes: named states that `--snap` pictures and the tests draw, one catalogue for both.
//!
//! Compiled into debug and test builds only, so a released executable holds no scenes and no fake state. A scene sets
//! the window's state and nothing else: the form it paints in is `--theme light|dark` on the command line and
//! `Env::new(dark, scale)` in a test. `--list-scenes` names them.

use std::path::PathBuf;

use shaman_managed_client::StartupFailure;

use crate::platform::Platform;
use crate::start::{Cause, StartFailure};
use crate::whole_window::{ServerStanding, StartFailed, Starting, WholeWindow};
use crate::window::{Scene, Window};

/// Every scene, by name. A platform's scene is named by the platform, and draws the window attached to its Server.
pub(crate) const SCENES: &[Scene] = &[
    (Platform::Mac.name(), |w| attached(w, Platform::Mac)),
    (Platform::Windows.name(), |w| attached(w, Platform::Windows)),
    (Platform::Linux.name(), |w| attached(w, Platform::Linux)),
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
        let cause = Cause::Startup(StartupFailure::WireDiffers {
            server_protocol_version: 0,
        });
        failed(w, cause, false);
    }),
];

fn attached(window: &mut Window, platform: Platform) {
    window.platform = platform;
    window.server = ServerStanding::Attached;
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
        details: "detached Shaman server exited before becoming ready (exit code 1). Inspect \
                  \"~/.local/state/shaman/debug/server.log\" and retry."
            .to_owned(),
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

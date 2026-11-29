//! The window's scenes: named states that `--snap` pictures and the tests draw, one catalogue for both.
//!
//! Compiled into debug and test builds only, so a released executable holds no scenes and no fake state. A scene sets
//! the window's state and nothing else: the OS's form and the theme are not a scene's, as the crate's `AGENTS.md`
//! says under "Scenes and pictures". `--list-scenes` names them.

use std::path::PathBuf;

use shaman_managed_client::{AnotherRelease, StartupFailure};
use shaman_protocol::AppearanceMode;

use crate::fixtures;
use crate::lasting::DoesNotLast;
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
    // This machine's Sessions listed, none open.
    ("sessions", |w| {
        attached(w, Platform::current());
        listed(w);
    }),
    // A Session open, a Turn of it streaming in at the foot.
    ("transcript", |w| {
        attached(w, Platform::current());
        let open = listed(w);
        let mut snapshot = fixtures::snapshot(&open, TITLES[0]);
        fixtures::conversation(&mut snapshot, 3);
        fixtures::open(w, snapshot);
    }),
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
    // A run that ended once attached, the Server having started: its client stopped, or the open Session's stream
    // failed past mending.
    ("run-ended", |w| {
        failed(w, Cause::Ended, false);
    }),
    // A run that ended once attached as its open Session's stream sent what this app cannot read.
    ("session-unreadable", |w| {
        failed(w, Cause::SessionUnreadable, false);
    }),
    // A development build whose `shaman` was built from other source than the app.
    ("start-failed-wire", |w| {
        failed(w, Cause::AnotherRelease(AnotherRelease::Updated), false);
    }),
    // After a Manual stop, or a stop that landed while the app was starting or recovering.
    ("stopped", |w| stands(w, WholeWindow::Stopped)),
    // A `shaman` of another release serves the Channel, by the build of the `shaman` the app carries on disk now.
    ("another-release-updated", |w| {
        stands(w, WholeWindow::AnotherRelease(AnotherRelease::Updated));
    }),
    ("another-release-newer", |w| {
        stands(w, WholeWindow::AnotherRelease(AnotherRelease::ServerNewer));
    }),
    ("another-release-older", |w| {
        stands(w, WholeWindow::AnotherRelease(AnotherRelease::ServerOlder));
    }),
    // Opened from a path that does not last, in each platform's words.
    ("does-not-last-mac", |w| {
        w.platform = Platform::Mac;
        stands(w, WholeWindow::DoesNotLast(DoesNotLast::DiskImage));
    }),
    ("does-not-last-windows", |w| {
        w.platform = Platform::Windows;
        let temporary = PathBuf::from(r"C:\Users\someone\AppData\Local\Temp");
        stands(
            w,
            WholeWindow::DoesNotLast(DoesNotLast::Temporary(temporary)),
        );
    }),
    ("does-not-last-linux", |w| {
        w.platform = Platform::Linux;
        let temporary = PathBuf::from("/tmp");
        stands(
            w,
            WholeWindow::DoesNotLast(DoesNotLast::Temporary(temporary)),
        );
    }),
];

/// Standing in the whole-window state `state`.
fn stands(window: &mut Window, state: WholeWindow) {
    window.server = ServerStanding::WholeWindow(state);
}

/// Attached to its Server, whose Settings say "system", laid out for `platform`.
fn attached(window: &mut Window, platform: Platform) {
    window.platform = platform;
    window.server = ServerStanding::Attached;
    fixtures::settled(window, AppearanceMode::System);
}

/// Attached, laid out for this build's platform, under Settings that pin the form `mode` names. A scene sets no
/// native frame, which a scene's picture does not hold: the frame is forced as Settings land.
fn pinned(window: &mut Window, mode: AppearanceMode) {
    attached(window, Platform::current());
    fixtures::settled(window, mode);
}

/// The Titles of the Sessions a scene lists.
pub(crate) const TITLES: [&str; 4] = [
    "Draw the first window",
    "Keep a Transcript's rows in the model",
    "Hand the start's client to the runtime",
    "Measure a frame",
];

/// Lists a Session for each of [`TITLES`], answering the first.
fn listed(window: &mut Window) -> shaman_protocol::Session {
    let sessions = TITLES.map(|_| fixtures::session());
    fixtures::listing(
        window,
        sessions
            .iter()
            .zip(TITLES)
            .map(|(session, title)| fixtures::listed(session, title))
            .collect(),
    );
    sessions[0].clone()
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

/// The scene named `name`.
#[cfg(test)]
pub(crate) fn scene(name: &str) -> fn(&mut Window) {
    SCENES
        .iter()
        .find(|(scene, _)| *scene == name)
        .map(|(_, set)| *set)
        .unwrap_or_else(|| panic!("no scene named {name:?}"))
}

//! The desktop app: a Client of this machine's Server in a window, drawn by Rune (ADR-0083).
//!
//! No Rune type appears outside this crate, and there is no layer over Rune inside it. What the app asks of its OS
//! goes through [`os`]'s interfaces, the platform a window lays out for is [`platform::Platform`], a value, and the
//! states the window is pictured and tested in are [`scenes`], compiled into debug and test builds only. The Server's
//! start, [`start`], belongs to the process, and once attached hands its client to the run, [`run`], which drives the
//! model the window holds and draws from ([`model`]). `AGENTS.md` beside this crate's manifest says how to draw a
//! scene, take its picture and run the crate's checks.

#![cfg_attr(
    all(test, target_os = "macos"),
    allow(
        linker_messages,
        reason = "the test executable links Rune, a Server of Shaman's own (`served`) and the tests' debug information \
                  together, which takes its unwind tables past what macOS's linker encodes compactly, and the linker \
                  says so; the executable unwinds as it should"
    )
)]

use std::process::ExitCode;
use std::sync::Arc;

use anyhow::Context;

mod app_icon;
mod approval;
mod aside;
mod band;
#[cfg(test)]
mod capability_tests;
mod carried;
mod chords;
mod composer;
mod controls;
mod dialogs;
mod diff_sheet;
#[cfg(any(debug_assertions, test))]
mod fixtures;
mod forge_media;
#[cfg(test)]
mod frame_cost;
mod icons;
mod interactive;
mod invite;
mod issues;
mod landing;
mod lasting;
mod launch;
mod layout;
mod machine_choice;
mod markdown_copy;
mod menu_bar;
mod mermaid;
mod metrics;
mod model;
mod network_map;
mod notice_strip;
mod notifications;
mod onboarding;
mod os;
#[cfg(test)]
mod pairing_ended_tests;
mod palette;
mod pickers;
mod pictures;
mod place;
mod platform;
mod popup;
mod pr;
mod questionnaire;
mod reconnect;
#[cfg(test)]
mod remote_subagents_tests;
mod restart;
mod restricted;
#[doc(hidden)]
pub mod run;
#[cfg(debug_assertions)]
mod scene_pictures;
#[cfg(any(debug_assertions, test))]
mod scenes;
#[cfg(test)]
mod served;
mod sessions;
mod settings;
#[doc(hidden)]
pub mod shell_env;
#[doc(hidden)]
pub mod start;
mod subagent;
#[cfg(test)]
mod testing;
mod theme;
mod transcript;
mod unreachable;
mod update;
mod visuals;
mod whole_window;
mod window;
mod wsl;

use lasting::DoesNotLast;
use launch::Launch;
use shaman_managed_client::ManagedClientConfig;
use shaman_managed_client::channel::Channel;
use std::path::PathBuf;
use whole_window::{ServerStanding, WholeWindow};

use start::{ReceivedRequests, ServerStart, StartConfig, StartRequests};

/// Captured live PNG snapshots returned by native WebView2 / `WKWebView`
/// verification harnesses so `tests/windows_visual_webview.rs` and
/// `tests/macos_visual_webview.rs` can decode pixel regions with `png::Decoder`.
#[doc(hidden)]
#[cfg(all(any(target_os = "macos", target_os = "windows"), debug_assertions))]
pub struct LiveCaptureVerification {
    pub initial_png: Vec<u8>,
    pub mutated_png: Vec<u8>,
    pub window2_png: Vec<u8>,
    pub webgl_active: bool,
}

/// Main-thread native macOS `WKWebView` visual isolation & live-theme verification
/// entry point invoked by the `harness = false` integration test
/// `tests/macos_visual_webview.rs`.
#[doc(hidden)]
#[cfg(all(target_os = "macos", debug_assertions))]
pub fn verify_macos_wkwebview_on_main_thread(captured_png: &[u8]) -> Result<(), String> {
    visuals::macos::verify_wkwebview_on_main_thread(captured_png)
}

/// Main-thread native macOS `WKWebView` live PNG capture verification entry point
/// invoked by `tests/macos_visual_webview.rs` (`#1239`).
#[doc(hidden)]
#[cfg(all(target_os = "macos", debug_assertions))]
pub fn verify_macos_wkwebview_live_capture_on_main_thread()
-> Result<LiveCaptureVerification, String> {
    visuals::macos::verify_wkwebview_live_capture_on_main_thread()
}

/// UI-thread native Windows WebView2 visual isolation, focus, clipping, overlay,
/// scaling, and live-theme verification entry point invoked by the `harness = false`
/// integration test `tests/windows_visual_webview.rs`.
#[doc(hidden)]
#[cfg(all(target_os = "windows", debug_assertions))]
pub fn verify_windows_webview2_on_ui_thread(captured_png: &[u8]) -> Result<(), String> {
    visuals::windows::verify_webview2_on_ui_thread(captured_png)
}

/// Main-thread Linux visual host capability, fallback, scrolling/clipping,
/// overlay, theme, and isolation verification entry point invoked by the
/// `harness = false` integration test `tests/linux_visual_webview.rs`.
#[doc(hidden)]
#[cfg(all(target_os = "linux", debug_assertions))]
pub fn verify_linux_visual_host_on_main_thread(captured_png: &[u8]) -> Result<(), String> {
    visuals::linux::verify_linux_visual_host_on_main_thread(captured_png)
}

/// Runs this process as the web view helper where it was started as one, which a test that mounts a page is too.
#[doc(hidden)]
#[cfg(all(target_os = "linux", debug_assertions))]
pub fn run_linux_visual_helper_if_asked() -> Option<ExitCode> {
    visuals::linux::helper::is_asked_for().then(visuals::linux::helper::run)
}

/// Mounts a page through the web view helper in an X11 window and checks what it could and could not do, or answers
/// why this machine shows no live visual. `centre` reads the colour at the middle of a PNG.
#[doc(hidden)]
#[cfg(all(target_os = "linux", debug_assertions))]
pub fn verify_linux_live_page(
    centre: impl Fn(&[u8]) -> [u8; 3],
) -> Result<Result<(), String>, String> {
    visuals::linux::live_check::verify_live_page(centre)
}

/// Restarts a page caught in a script without end and checks it comes back, or answers why this machine shows no live
/// visual.
#[doc(hidden)]
#[cfg(all(target_os = "linux", debug_assertions))]
pub fn verify_linux_stuck_page_restarts() -> Result<Result<(), String>, String> {
    visuals::linux::live_check::verify_stuck_page_restarts()
}

/// UI-thread native Windows WebView2 live PNG capture verification entry point
/// invoked by `tests/windows_visual_webview.rs` (`#1239`).
#[doc(hidden)]
#[cfg(all(target_os = "windows", debug_assertions))]
pub fn verify_windows_webview2_live_capture_on_ui_thread() -> Result<LiveCaptureVerification, String>
{
    visuals::windows::verify_webview2_live_capture_on_ui_thread()
}

/// Runs the app: refuses what it was given, hands the launch to a window already open on its Channel, or opens one
/// and returns once it closes.
pub fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    if visuals::linux::helper::is_asked_for() {
        return visuals::linux::helper::run();
    }
    #[cfg(debug_assertions)]
    if let Some(dir) = scene_pictures::asked_for() {
        return scene_pictures::run(&dir);
    }
    let executable = own_executable();
    let poses = launch::poses(
        rune::is_headless(),
        rune::tooling::Args::parse().scene.as_deref(),
    );
    let launched = launch::launch(
        rune::extra_args(),
        Channel::from_environment().map_err(|error| format!("{error:#}")),
        poses,
        // An executable that cannot be found is no path to judge: its start fails, saying so.
        || {
            let executable = executable.as_deref().ok()?;
            lasting::does_not_last(executable, platform::Platform::current(), &os::OsPaths)
        },
        &mut os::RuneInstance,
    );
    let (channel, serves, why) = match launched {
        Launch::Refuse(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
        Launch::Leave => return ExitCode::SUCCESS,
        Launch::Open { channel, serves } => (channel, serves, None),
        Launch::DoesNotLast { channel, why } => (channel, false, Some(why)),
    };
    if let Err(error) = app_icon::hand(
        platform::Platform::current(),
        executable.as_deref().ok(),
        &mut os::RuneAppIcon,
    ) {
        eprintln!("shaman-desktop could not set its icon: {error}");
    }
    // Hand Rune the process's application id (`ai.shaman.desktop` on release, `ai.shaman.desktop.<channel>`
    // elsewhere) before `run`: on Linux this sets Wayland `app_id`, X11 `WM_CLASS`, and XDG Desktop Portal
    // registration so desktops match `ai.shaman.desktop.desktop` and its icons.
    launch::hand_app_id(&channel, &mut os::RuneAppId);
    let poster = notifications::NotificationPoster::new(
        Box::new(os::RuneNotifications),
        cfg!(target_os = "linux"),
    );
    // Rune's default fast exit ends the process via `_exit` / `TerminateProcess` without returning from `app.run()` or
    // running destructors, so register the process-wide teardown hook here; `_withdraw_on_quit` covers error/early exits.
    notifications::install_fast_exit_poster(poster.clone());
    rune::fast_exit(notifications::withdraw_for_fast_exit);
    let _withdraw_on_quit = poster.withdraw_on_drop();
    if serves {
        let identity = notifications::identity(
            platform::Platform::current(),
            &channel,
            executable.as_deref().ok(),
        );
        if let Err(error) = poster.register(&identity) {
            tracing::warn!(%error, "shaman-desktop could not register notification identity");
        }
    }
    let (services, slots) = os::Services::rune(poster.clone());
    #[cfg(any(debug_assertions, test))]
    let services = if poses {
        services.for_scene()
    } else {
        services
    };
    let (mut window, start) = opening(channel, serves, services, |channel| {
        start_config(channel, executable)
    });
    if let Some(why) = why {
        stand_where_it_does_not_last(&mut window, why);
    }
    let app = window::app(window);
    #[cfg(target_os = "macos")]
    let app = app.standard_menus();
    {
        let handle = app.handle();
        slots.focus.bind(move |activation_token| {
            if let Some(token) = activation_token {
                handle.activate(token);
            } else {
                handle.focus();
            }
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            rune_notify::bring_to_front();
        });
    }
    #[cfg(target_os = "macos")]
    {
        let menu_handle = app.handle();
        slots.menu_bar.bind(move |entries| {
            let items = menu_bar::to_rune_items(entries);
            match menu_handle.set_menu(items) {
                Ok(()) => true,
                Err(rune::MenuError::NotRunning) => false,
                Err(error) => {
                    tracing::warn!(%error, "shaman-desktop could not set macOS menu bar");
                    true
                }
            }
        });
    }
    if serves {
        let click_handle = app.handle();
        os::install_notification_click_handler(move |press| {
            click_handle.update(move |window, _tx| window.notification_pressed(press));
        });
    }
    let app = if serves {
        let ready_poster = poster.clone();
        app.on_ready(move |_| ready_poster.mark_ready())
    } else {
        app
    };
    let _start = match start {
        None => None,
        Some((config, received)) => {
            let handle = app.handle();
            let land: start::Land =
                Arc::new(move |event| handle.update(move |window, tx| window.land(tx, event)));
            match ServerStart::spawn(config, received, land) {
                Ok(start) => Some(start),
                Err(error) => {
                    eprintln!(
                        "shaman-desktop could not start the thread its server starts on: {error}"
                    );
                    return ExitCode::FAILURE;
                }
            }
        }
    };
    app.run();
    let _ = notifications::withdraw_for_quit(&poster);
    ExitCode::SUCCESS
}

/// What the process's start is spawned with: what it starts on, and where it hears the window ask again.
type Start = (anyhow::Result<StartConfig>, ReceivedRequests);

/// The window a launch on `channel` opens, and the start to spawn beside it where the launch `serves`. A launch that
/// only poses a scene gets none, and what to start on, `config`, is never even worked out.
fn opening(
    channel: Channel,
    serves: bool,
    services: os::Services,
    config: impl FnOnce(&Channel) -> anyhow::Result<StartConfig>,
) -> (window::Window, Option<Start>) {
    let (requests, received) = StartRequests::channel();
    let start = serves.then(|| (config(&channel), received));
    let window = window::Window::opening(channel, requests, services, &os::OsPaths);
    (window, start)
}

/// Stands `window` in the state that says the app runs from a path that does not last, for good: it has no start.
fn stand_where_it_does_not_last(window: &mut window::Window, why: DoesNotLast) {
    window.server = ServerStanding::WholeWindow(WholeWindow::DoesNotLast(why));
}

/// What the app starts its Server on: the Channel's directories as the TUI finds them, so the two share one Server,
/// and the `shaman` the app carries, found from its own `executable` as [`own_executable`] found it.
fn start_config(
    channel: &Channel,
    executable: anyhow::Result<PathBuf>,
) -> anyhow::Result<StartConfig> {
    let executable = executable?;
    let carried = carried::carried_shaman(&executable, platform::Platform::current());
    #[cfg_attr(
        not(target_os = "macos"),
        allow(
            unused_mut,
            reason = "only macOS replaces an apply-helper-started Server on relaunch"
        )
    )]
    let mut client = ManagedClientConfig::for_this_user(channel.clone())?;
    #[cfg(target_os = "macos")]
    if let Some(instance_id) = parse_relaunch_replace_server_id(
        std::env::var(shaman_protocol::update::RELAUNCH_REPLACE_SERVER_ENV)
            .ok()
            .as_deref(),
    ) {
        client = client.with_replace_instance_id(instance_id);
    }
    // What an update set aside beside the app and could not remove while it ran (ADR-0100).
    shaman_managed_client::update_leftovers::sweep_beside_current_executable(client.data_dir());
    let config = StartConfig::new(client, carried);
    #[cfg(unix)]
    let config = config.with_shell_env(shell_env::ShellEnvConfig::system());
    Ok(config)
}

#[cfg(any(target_os = "macos", test))]
fn parse_relaunch_replace_server_id(raw: Option<&str>) -> Option<uuid::Uuid> {
    raw.and_then(|value| uuid::Uuid::parse_str(value.trim()).ok())
}

/// Where the app's own executable is, through any link it was launched by.
fn own_executable() -> anyhow::Result<PathBuf> {
    let executable = std::env::current_exe().context("find the app's own executable")?;
    resolved(executable).context("find where the app's own executable is")
}

/// The app's `executable` through any link it was launched by: on macOS and Linux a link to the app's executable (one
/// put on `PATH`, say) is not where the app is, and the `shaman` beside the link is not the one it carries. One that
/// cannot be followed is an error, never the link's own place, since the app starts only the `shaman` it carries.
/// Windows launches the file itself.
fn resolved(executable: PathBuf) -> std::io::Result<PathBuf> {
    #[cfg(unix)]
    let executable = std::fs::canonicalize(executable)?;
    Ok(executable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_that_poses_a_scene_opens_its_window_and_starts_nothing() {
        let channel = Channel::new("debug").unwrap();
        let (window, start) = opening(channel, false, os::Services::recording().0, |_| {
            panic!("a posed scene works out nothing to start")
        });
        assert!(start.is_none());
        // Its asking again reaches nothing, and costs nothing.
        window.start.ask(start::StartRequest::Start);
    }

    #[test]
    fn a_launch_from_a_path_that_does_not_last_stands_so_and_starts_nothing() {
        let channel = Channel::new("issue-886").unwrap();
        let (mut window, start) = opening(channel, false, os::Services::recording().0, |_| {
            panic!("a path that does not last works out nothing to start")
        });
        assert!(start.is_none());
        stand_where_it_does_not_last(&mut window, DoesNotLast::DiskImage);
        assert!(matches!(
            window.server,
            ServerStanding::WholeWindow(WholeWindow::DoesNotLast(DoesNotLast::DiskImage))
        ));
    }

    #[test]
    fn a_launch_that_serves_starts_beside_its_window() {
        let channel = Channel::new("issue-858").unwrap();
        let state = tempfile::tempdir().unwrap();
        let (_window, start) = opening(channel, true, os::Services::recording().0, |channel| {
            let client = ManagedClientConfig::new(state.path(), channel.clone())?;
            Ok(StartConfig::new(client, state.path().join("shaman")))
        });
        let (config, _received) = start.expect("a start");
        assert!(config.is_ok());
    }

    #[cfg(unix)]
    mod links {
        use std::os::unix::fs::symlink;
        use std::path::Path;

        use super::*;
        use crate::platform::Platform;

        /// An executable file at `path`, its directories made.
        fn executable(path: &Path) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
        }

        #[test]
        fn a_link_into_a_bundle_carries_the_bundles_shaman() {
            let root = tempfile::tempdir().unwrap();
            let bundle = root.path().join("Applications").join("Shaman.app");
            let app = bundle.join("Contents").join("MacOS").join("shaman-desktop");
            executable(&app);
            let link = root.path().join("bin").join("shaman-desktop");
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(&app, &link).unwrap();
            let resolved = resolved(link).unwrap();
            assert_eq!(
                carried::carried_shaman(&resolved, Platform::Mac),
                std::fs::canonicalize(&bundle)
                    .unwrap()
                    .join("Contents")
                    .join("Helpers")
                    .join("shaman")
            );
        }

        #[test]
        fn a_link_outside_a_bundle_carries_the_shaman_beside_what_it_links_to() {
            let root = tempfile::tempdir().unwrap();
            let installed = root.path().join("lib").join("shaman");
            executable(&installed.join("shaman-desktop"));
            let link = root.path().join("bin").join("shaman-desktop");
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(installed.join("shaman-desktop"), &link).unwrap();
            let resolved = resolved(link).unwrap();
            assert_eq!(
                carried::carried_shaman(&resolved, Platform::Linux),
                std::fs::canonicalize(&installed).unwrap().join("shaman")
            );
        }

        #[test]
        fn a_link_that_cannot_be_followed_starts_nothing() {
            let root = tempfile::tempdir().unwrap();
            let link = root.path().join("shaman-desktop");
            symlink(root.path().join("gone"), &link).unwrap();
            assert!(resolved(link).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_takes_the_executable_as_launched() {
        let executable = PathBuf::from(r"C:\Users\someone\AppData\Local\Shaman\shaman-desktop.exe");
        assert_eq!(resolved(executable.clone()).unwrap(), executable);
    }

    #[test]
    fn parse_relaunch_replace_server_id_accepts_uuid_and_ignores_invalid() {
        let id = uuid::Uuid::new_v4();
        assert_eq!(
            parse_relaunch_replace_server_id(Some(&format!("  {id}\n"))),
            Some(id)
        );
        assert_eq!(parse_relaunch_replace_server_id(Some("")), None);
        assert_eq!(parse_relaunch_replace_server_id(Some("not-a-uuid")), None);
        assert_eq!(parse_relaunch_replace_server_id(None), None);
    }
}

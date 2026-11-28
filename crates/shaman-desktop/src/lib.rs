//! The desktop app: a Client of this machine's Server in a window, drawn by Rune (ADR-0083).
//!
//! No Rune type appears outside this crate, and there is no layer over Rune inside it. What the app asks of its OS
//! goes through [`os`]'s interfaces, the platform a window lays out for is [`platform::Platform`], a value, and the
//! states the window is pictured and tested in are [`scenes`], compiled into debug and test builds only. The Server's
//! start, [`start`], belongs to the process. `AGENTS.md` beside this crate's manifest says how to draw a scene, take
//! its picture and run the crate's checks.

use std::process::ExitCode;
use std::sync::Arc;

use anyhow::Context;

mod carried;
mod launch;
mod os;
mod platform;
#[cfg(any(debug_assertions, test))]
mod scenes;
#[doc(hidden)]
pub mod start;
mod theme;
mod whole_window;
mod window;

use launch::Launch;
use shaman_managed_client::ManagedClientConfig;
use shaman_managed_client::channel::Channel;
use start::{ServerStart, StartConfig, StartRequests};

/// Runs the app: refuses what it was given, hands the launch to a window already open on its Channel, or opens one
/// and returns once it closes.
pub fn main() -> ExitCode {
    let launched = launch::launch(
        rune::extra_args(),
        Channel::from_environment().map_err(|error| format!("{error:#}")),
        launch::poses(
            rune::is_headless(),
            rune::tooling::Args::parse().scene.as_deref(),
        ),
        &mut os::RuneInstance,
    );
    match launched {
        Launch::Refuse(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
        Launch::Leave => ExitCode::SUCCESS,
        Launch::Open { channel, serves } => {
            let (requests, received) = StartRequests::channel();
            let config = start_config(&channel);
            let window = window::Window::opening(channel, requests, os::Services::rune());
            let app = window::app(window);
            let _start = if !serves {
                None
            } else {
                let handle = app.handle();
                let land: start::Land =
                    Arc::new(move |event| handle.update(move |window, _| window.land(event)));
                match ServerStart::spawn(config, received, land) {
                    Ok(start) => Some(start),
                    Err(error) => {
                        eprintln!(
                            "shaman-desktop could not start the thread its server starts on: {error}"
                        );
                        return ExitCode::FAILURE;
                    }
                }
            };
            app.run();
            ExitCode::SUCCESS
        }
    }
}

/// What the app starts its Server on: the Channel's directories as the TUI finds them, so the two share one Server,
/// and the `shaman` the app carries, found from its own executable.
fn start_config(channel: &Channel) -> anyhow::Result<StartConfig> {
    let executable = own_executable().context("find the app's own executable")?;
    let carried = carried::carried_shaman(&executable, platform::Platform::current());
    let client = ManagedClientConfig::for_this_user(channel.clone())?;
    Ok(StartConfig::new(client, carried))
}

/// The app's own executable, through any link it was launched by: on macOS and Linux a link to the app's executable
/// (one put on `PATH`, say) is not where the app is, and the `shaman` beside the link is not the one it carries.
/// Windows launches the file itself.
fn own_executable() -> std::io::Result<std::path::PathBuf> {
    let executable = std::env::current_exe()?;
    #[cfg(unix)]
    let executable = std::fs::canonicalize(&executable).unwrap_or(executable);
    Ok(executable)
}

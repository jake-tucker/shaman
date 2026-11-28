//! The desktop app: a Client of this machine's Server in a window, drawn by Rune (ADR-0083).
//!
//! No Rune type appears outside this crate, and there is no layer over Rune inside it. What the app asks of its OS
//! goes through [`os`]'s interfaces, the platform a window lays out for is [`platform::Platform`], a value, and the
//! states the window is pictured and tested in are [`scenes`], compiled into debug and test builds only. `AGENTS.md`
//! beside this crate's manifest says how to draw a scene, take its picture and run the crate's checks.

use std::process::ExitCode;

mod launch;
mod os;
mod platform;
#[cfg(any(debug_assertions, test))]
mod scenes;
mod theme;
mod window;

use launch::Launch;
use shaman_managed_client::channel::Channel;

/// Runs the app: refuses what it was given, hands the launch to a window already open on its Channel, or opens one
/// and returns once it closes.
pub fn main() -> ExitCode {
    let launched = launch::launch(
        rune::extra_args(),
        Channel::from_environment().map_err(|error| format!("{error:#}")),
        rune::is_headless(),
        &mut os::RuneInstance,
    );
    match launched {
        Launch::Refuse(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
        Launch::Leave => ExitCode::SUCCESS,
        Launch::Open { channel } => {
            window::app(window::Window::opening(channel)).run();
            ExitCode::SUCCESS
        }
    }
}

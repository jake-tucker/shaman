//! Takes the picture of every scene in one run of the executable, for the smoke (`tests/smoke.rs`).
//!
//! `--snap` takes one picture and ends, so a run of it for each scene sets the GPU up and compiles Rune's shaders every
//! time. Where a software adapter does that, as on a runner without a GPU, it takes longer than anything else. Here
//! every picture is drawn on one GPU device, which keeps what it has compiled. Each scene is still posed in a window and a
//! renderer of its own, as `--snap` poses it, but what is remembered for the whole process carries over, so in a few
//! scenes an icon or a scrolled list stands slightly apart from where `--snap` draws it.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use rune::tooling::HeadlessStepperConfig;
use shaman_managed_client::channel::Channel;

use crate::{notifications, os, scenes, window};

/// Taken before Rune reads its own flags, and followed by the directory the pictures go in.
const ARGUMENT: &str = "--snap-scenes";

/// The directory this process was started to picture every scene into, where it was.
pub(crate) fn asked_for() -> Option<PathBuf> {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    match arguments.as_slice() {
        [argument, dir] if argument == OsStr::new(ARGUMENT) => Some(dir.into()),
        _ => None,
    }
}

/// Pictures every scene, light and dark, into `dir`, naming each on standard output once it is written.
pub(crate) fn run(dir: &Path) -> ExitCode {
    let mut gpu = None;
    for (scene, _) in scenes::SCENES {
        for form in ["light", "dark"] {
            let picture = format!("{scene}-{form}.png");
            if let Err(error) = take(&mut gpu, scene, form == "dark", &dir.join(&picture)) {
                eprintln!("{picture} could not be taken: {error}");
                return ExitCode::FAILURE;
            }
            println!("{picture}");
        }
    }
    ExitCode::SUCCESS
}

/// Pictures `scene` as `--snap` does at `--scale 2`, on `gpu`, or on one it makes and leaves there for the next.
fn take(
    gpu: &mut Option<Arc<rune::Gpu>>,
    scene: &str,
    dark: bool,
    picture: &Path,
) -> Result<(), String> {
    let channel = Channel::from_environment().map_err(|error| format!("{error:#}"))?;
    let poster = notifications::NotificationPoster::new(
        Box::new(os::RuneNotifications),
        cfg!(target_os = "linux"),
    );
    let (services, _slots) = os::Services::rune(poster);
    let (window, _) = crate::opening(channel, false, services.for_scene(), |_| {
        unreachable!("a posed scene starts nothing")
    });
    let app = window::app(window);
    let config = HeadlessStepperConfig::default()
        .scene(scene)
        .dark(dark)
        .scale(2.0)
        // `--snap` lays a window out once unless it is given `--settle`.
        .settle_passes(0)
        .gpu_timestamps(false);
    let mut stepper = match gpu {
        Some(gpu) => app.headless_stepper_with_gpu(gpu.clone(), config)?,
        None => app.headless_stepper(config)?,
    };
    gpu.get_or_insert_with(|| stepper.gpu().clone());
    let (frame, _) = stepper.step_and_read_rgba()?;
    rune::render::write_png(picture, frame.width, frame.height, &frame.bytes)
        .map_err(|error| error.to_string())
}

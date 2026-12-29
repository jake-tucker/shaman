//! The smoke: the debug executable pictures every scene in each form through the platform's own GPU backend (Metal,
//! D3D12 or Vulkan), which no headless test reaches. It must exit 0 and write each picture, none of them blank. No
//! picture is compared with another; they are kept for a person or an agent to look at.
//!
//! One run of the executable takes them all (`src/scene_pictures.rs`): a runner without a GPU spends longer setting up
//! to draw than drawing.
//!
//! Ignored by default, since it needs a GPU adapter (on Linux without one, `mesa-vulkan-drivers`). Run it with
//! `cargo nextest run -p shaman-desktop --run-ignored only -E 'binary(smoke)'`; `SHAMAN_DESKTOP_PICTURES=<dir>` keeps
//! the pictures there, as `desktop.yml` does.

mod support;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

const EXE: &str = env!("CARGO_BIN_EXE_shaman-desktop");

fn scenes() -> Vec<String> {
    let output = support::run_to_deadline(Command::new(EXE).arg("--list-scenes"));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let scenes: Vec<String> = String::from_utf8(output.stdout)
        .expect("scene names are text")
        .lines()
        .map(str::to_owned)
        .collect();
    for scene in [
        "notice-strip-relay",
        "unreachable-different-accounts",
        "unreachable-wrong-identity",
    ] {
        assert!(scenes.iter().any(|s| s == scene));
    }
    assert!(!scenes.is_empty(), "the executable lists its scenes");
    scenes
}

/// Whether a picture holds more than one colour.
fn is_blank(picture: &Path) -> bool {
    let file = std::fs::File::open(picture).expect("the picture was written");
    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
        .read_info()
        .expect("a PNG");
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .expect("a picture that fits in memory")
    ];
    let frame = reader.next_frame(&mut pixels).expect("its pixels");
    let pixels = &pixels[..frame.buffer_size()];
    let width = frame.color_type.samples() * usize::from(frame.bit_depth as u8).div_ceil(8);
    let mut each = pixels.chunks_exact(width);
    let first = each.next().expect("a picture with pixels");
    each.all(|pixel| pixel == first)
}

#[test]
#[ignore = "needs a GPU adapter; desktop.yml runs it"]
fn every_scene_is_pictured_in_each_form() {
    let kept = std::env::var_os("SHAMAN_DESKTOP_PICTURES").map(PathBuf::from);
    let scratch = tempfile::tempdir().unwrap();
    let dir = kept.unwrap_or_else(|| scratch.path().to_owned());
    std::fs::create_dir_all(&dir).unwrap();
    let mut expected = scenes()
        .into_iter()
        .flat_map(|scene| ["light", "dark"].map(|form| format!("{scene}-{form}.png")));
    let mut child = Command::new(EXE)
        .arg("--snap-scenes")
        .arg(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the executable starts");
    let stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let (named, pictures) = mpsc::channel();
    thread::spawn(move || {
        for line in stdout.lines() {
            if named.send(line.expect("a picture's name is text")).is_err() {
                break;
            }
        }
    });
    // The deadline is each picture's, not the run's, so one that hangs is named however many come before it.
    loop {
        match pictures.recv_timeout(support::DEADLINE) {
            Ok(name) => {
                assert_eq!(Some(&name), expected.next().as_ref());
                assert!(!is_blank(&dir.join(&name)), "{name} is blank");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "{:?} was not taken within {:?}, so the executable was killed",
                    expected.next(),
                    support::DEADLINE
                );
            }
        }
    }
    let status = child.wait().expect("the executable can be waited on");
    let next = expected.next();
    assert!(status.success(), "{status} before {next:?} was taken");
    assert_eq!(next, None, "a picture was not taken");
}

/// The software update's every surface is a scene the smoke pictures: the band's pill and its popover, the split
/// sheet, the confirmation, the applying overlay and what follows it, and the settings view's card.
#[test]
fn the_smoke_pictures_every_surface_of_the_software_update() {
    let scenes = scenes();
    for scene in [
        "update-pill",
        "update-pill-downloading",
        "update-popover",
        "update-popover-available",
        "update-popover-manual",
        "update-popover-failed",
        "update-sheet",
        "update-sheet-downloading",
        "update-confirm",
        "update-confirm-remote",
        "update-applying",
        "update-applying-rolling-back",
        "update-updated",
        "update-rollback-notice",
        "settings-update-card",
    ] {
        assert!(
            scenes.iter().any(|listed| listed == scene),
            "{scene} is not among the scenes"
        );
    }
}

/// Every settings parity surface is a scene the smoke pictures: wide/medium/narrow views, diagnostics, Source control,
/// Orchestration, Experimental, Providers diagnostics/loading states, and Integrations.
#[test]
fn the_smoke_pictures_every_settings_parity_scene() {
    let scenes = scenes();
    for scene in [
        "settings",
        "settings-medium",
        "settings-narrow",
        "settings-diagnostics",
        "settings-source-control",
        "settings-orchestration",
        "settings-remote-access",
        "settings-wsl",
        "notice-strip-offer",
        "settings-peer-offer-review",
        "settings-peer-offer-waiting",
        "settings-peer-offer-redeeming",
        "settings-peer-offer-check",
        "settings-peer-offer-withdraw",
        "settings-peer-offer-paused",
        "settings-peer-offer-decline",
        "settings-peer-offer-cancel",
        "settings-peer-offer-error",
        "settings-peer-resume",
        "settings-peer-confirm",
        "settings-access-discard",
        "settings-remote-saving",
        "settings-remote-icons",
        "settings-connection-details",
        "settings-remote-edit",
        "settings-remote-invalid",
        "settings-remote-removal",
        "settings-wsl-removal",
        "settings-end-invite",
        "settings-pending-removal",
        "settings-relays",
        "settings-relay-pinned",
        "settings-relay-expired",
        "settings-relay-login",
        "settings-relay-browser-failed",
        "settings-relay-serving",
        "settings-relay-removal",
        "settings-serving-confirm",
        "settings-serving-starting",
        "settings-serving-partial",
        "settings-serving-running",
        "settings-invite-permissions",
        "settings-invite-handoff",
        "settings-invite-replacement",
        "settings-invite-addresses",
        "settings-invite-address-error",
        "settings-invite-qr",
        "settings-invite-qr-overflow",
        "settings-invite-ways",
        "settings-invite-empty",
        "settings-invite-wsl",
        "settings-invite-unreachable",
        "settings-invite-lapsed",
        "settings-invite-expanded",
        "settings-identity-setup",
        "settings-identity-recovery",
        "subagent-remote-management",
        "settings-experimental",
        "settings-providers",
        "settings-providers-narrow",
        "settings-providers-diagnostics",
        "settings-providers-loading",
        "settings-integrations",
        "settings-integrations-token",
        "settings-integrations-narrow",
    ] {
        assert!(
            scenes.iter().any(|listed| listed == scene),
            "{scene} is not among the scenes"
        );
    }
}

#[test]
fn the_smoke_pictures_the_private_invite_review_and_retry() {
    let scenes = scenes();
    for name in [
        "invite-entry",
        "invite-discovery",
        "interactive-send-ready",
        "interactive-sending",
        "interactive-receive-ready",
        "interactive-receiving",
        "interactive-sender-first",
        "interactive-sender-second",
        "interactive-recipient-first",
        "interactive-recipient-second",
        "interactive-uncertain",
        "interactive-invalid",
        "interactive-submitted",
        "interactive-wrong-code",
        "interactive-sent",
        "interactive-timed-out",
        "interactive-recipient-submitted",
        "interactive-busy",
        "invite-mismatch",
        "invite-login",
        "invite-missing",
        "invite-review",
        "invite-verifying",
        "invite-verified",
        "invite-offer-available",
        "invite-offer-no-way",
        "invite-offer-overflow",
        "invite-offer-changed",
        "invite-offer-existing",
        "invite-offer-waiting",
        "invite-replacement",
        "invite-uncertain",
        "invite-retry-saving",
        "invite-refused",
        "invite-error",
    ] {
        assert!(
            scenes.iter().any(|scene| scene == name),
            "{name} is not among the scenes"
        );
    }
}

/// Every Windows WSL2 surface is a scene the smoke pictures in light and dark on every GPU runner: the Look-into menu
/// ("Set up WSL…" and "WSL distros…"), the Windows Onboarding Step 1 escape hatch, the WSL distro list sheet,
/// in-progress setup, guarded ADR-0096 identity consent, guarded confirmation, and post-setup handoff.
#[test]
fn the_smoke_pictures_every_surface_of_wsl() {
    let scenes = scenes();
    for scene in [
        "wsl-scope-menu-setup",
        "wsl-scope-menu-distros",
        "wsl-onboarding-escape",
        "wsl-sheet-distros",
        "wsl-sheet-setup-progress",
        "wsl-sheet-identity-consent",
        "wsl-sheet-confirm",
        "wsl-sheet-handoff",
    ] {
        assert!(
            scenes.iter().any(|listed| listed == scene),
            "{scene} is not among the scenes"
        );
    }
}

//! The App icon a running app hands Rune, before any window opens.
//!
//! The App icon, Shaman's mark on a fill, and every form of it are in `assets/icon/` in the repo's root, written from
//! two sources by `scripts/app-icon.sh` and committed. What reaches the running app is one of two of those forms:
//!
//! - **Windows:** the `.ico`, which `build.rs` links into the executable as icon resource 1, so the window takes it
//!   from there at each size it shows.
//! - **Linux, and macOS outside a bundle:** the 256 px PNG, held in the executable. On Linux it serves a copy no
//!   desktop entry matches, and on a Mac a `cargo run`, whose Dock icon is otherwise a generic executable's.
//! - **macOS inside a bundle:** nothing, so the system keeps the bundle's own compiled App icon (`Contents/Resources`)
//!   with its dark, tinted and clear forms.
//!
//! One App icon serves every Channel: nothing here reads one.

use std::path::Path;

use crate::carried;
use crate::os::{AppIcon, AppIconHandover};
use crate::platform::Platform;

/// The whole picture at 256 px: the mark on its teal rounded square.
const IMAGE: &[u8] = include_bytes!("../../../assets/icon/app-icon-256.png");

/// The icon resource `build.rs` links the `.ico` in as.
const RESOURCE: u16 = 1;

/// What a running app on `platform` hands Rune, where it runs from a bundle or not, or None for nothing.
pub(crate) fn chosen(platform: Platform, from_bundle: bool) -> Option<AppIcon> {
    match platform {
        Platform::Windows => Some(AppIcon::Resource(RESOURCE)),
        Platform::Linux => Some(AppIcon::Image(IMAGE)),
        Platform::Mac if from_bundle => None,
        Platform::Mac => Some(AppIcon::Image(IMAGE)),
    }
}

/// Hands `handover` what an app on `platform` whose executable is `executable` chooses. Whether it runs from a bundle
/// is the rule the carried `shaman` is found by. An executable whose place is not known is taken as running from a
/// bundle, so a Mac's bundle never loses its own icon to a guess.
pub(crate) fn hand(
    platform: Platform,
    executable: Option<&Path>,
    handover: &mut dyn AppIconHandover,
) -> Result<(), String> {
    let from_bundle =
        executable.is_none_or(|executable| carried::runs_from_bundle(executable, platform));
    match chosen(platform, from_bundle) {
        Some(icon) => handover.hand(icon),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::os::RecordingAppIcon;
    use crate::testing::{built_executable as loose, bundled_executable as bundled};

    /// What the stand-in was handed by an app on `platform` whose executable is `executable`.
    fn handed(platform: Platform, executable: Option<PathBuf>) -> Vec<AppIcon> {
        let mut handover = RecordingAppIcon::default();
        hand(platform, executable.as_deref(), &mut handover).unwrap();
        handover.handed
    }

    #[test]
    fn windows_takes_the_executables_icon_resource() {
        for executable in [Some(loose()), Some(bundled()), None] {
            assert_eq!(
                handed(Platform::Windows, executable),
                [AppIcon::Resource(1)]
            );
        }
    }

    #[test]
    fn linux_always_takes_the_image() {
        for executable in [Some(loose()), Some(bundled()), None] {
            assert_eq!(handed(Platform::Linux, executable), [AppIcon::Image(IMAGE)]);
        }
    }

    #[test]
    fn a_mac_outside_a_bundle_takes_the_image() {
        assert_eq!(
            handed(Platform::Mac, Some(loose())),
            [AppIcon::Image(IMAGE)]
        );
    }

    #[test]
    fn a_mac_inside_a_bundle_takes_nothing_and_keeps_the_bundles_icon() {
        assert_eq!(handed(Platform::Mac, Some(bundled())), []);
    }

    #[test]
    fn a_mac_that_cannot_find_its_executable_takes_nothing() {
        assert_eq!(handed(Platform::Mac, None), []);
    }

    #[test]
    fn the_image_is_a_256_px_png() {
        let decoder = png::Decoder::new(std::io::Cursor::new(IMAGE));
        let reader = decoder.read_info().expect("the image is a PNG");
        let info = reader.info();
        assert_eq!((info.width, info.height), (256, 256));
        assert_eq!(info.color_type, png::ColorType::Rgba);
    }

    /// The `.ico` `build.rs` links on Windows, read by its directory: the spec's 16, 24, 32, 48 and 256 px, and 64 and
    /// 128 px beside them, every size to 128 a bitmap, since Rune loads the resource at 128 px for the taskbar and
    /// asks for bitmaps up to there, and the 256 a PNG. Only a Windows build puts it through the resource compiler, so
    /// every platform reads it here.
    #[test]
    fn the_ico_holds_a_bitmap_at_each_size_rune_loads() {
        let ico = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon/app-icon.ico"),
        )
        .unwrap();
        let u16_at = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]);
        let u32_at =
            |at: usize| u32::from_le_bytes([ico[at], ico[at + 1], ico[at + 2], ico[at + 3]]);
        assert_eq!((u16_at(0), u16_at(2)), (0, 1), "an icon directory");
        let entries: Vec<(u32, bool)> = (0..usize::from(u16_at(4)))
            .map(|entry| {
                let at = 6 + 16 * entry;
                let side = match ico[at] {
                    0 => 256,
                    side => u32::from(side),
                };
                let image = u32_at(at + 12) as usize;
                (side, ico[image..image + 4] == *b"\x89PNG")
            })
            .collect();
        assert_eq!(
            entries,
            [
                (16, false),
                (24, false),
                (32, false),
                (48, false),
                (64, false),
                (128, false),
                (256, true)
            ]
        );
    }
}

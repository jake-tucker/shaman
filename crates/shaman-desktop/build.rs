//! Links the App icon and the app's manifest into the Windows executable, and does nothing for any other target.
//!
//! The `.ico` is `assets/icon/app-icon.ico` in the repo's root, written by `scripts/app-icon.sh` and committed, so a
//! build only copies it. It becomes icon resource 1, which Explorer shows for the file and the window takes by
//! `rune::set_app_icon_resource` (`src/app_icon.rs`). The manifest is `windows/app.manifest`. `winresource` writes a
//! resource script naming both and runs the Windows SDK's resource compiler, `rc.exe`, on it; the compiled resources
//! are linked into the app's executable alone, not its tests'.

use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    // The target's, not the host's: a build script runs on the host.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Windows defaults the main thread to a 1 MiB stack (compared with 8 MiB on macOS and Linux), which unoptimized
    // debug builds of Rune/wgpu can exhaust during GPU pipeline initialization and `--snap` smoke rendering. Match the
    // 8 MiB stack used on macOS and Linux for the desktop executable.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo::rustc-link-arg-bin=shaman-desktop=/STACK:8388608");
    }
    let crate_dir = std::env::var("CARGO_MANIFEST_DIR").expect("Cargo names the crate's directory");
    let crate_dir = Path::new(&crate_dir);
    // Joined a part at a time, so the resource script holds one kind of separator.
    let icon = crate_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("icon")
        .join("app-icon.ico");
    let manifest = crate_dir.join("windows").join("app.manifest");
    for file in [&icon, &manifest] {
        println!("cargo::rerun-if-changed={}", file.display());
    }
    let mut resources = winresource::WindowsResource::new();
    resources
        .set_icon_with_id(&path(&icon), "1")
        .set_manifest_file(&path(&manifest))
        // What Windows shows as the app's name, in Task Manager among other places. The record's version, which
        // `WindowsResource::new` takes from `CARGO_PKG_VERSION`, is the crate's, and so the workspace's, which the
        // crate inherits.
        .set("ProductName", "Shaman")
        .set("FileDescription", "Shaman");
    if let Err(error) = resources.compile_for("shaman-desktop") {
        panic!(
            "the resource compiler could not link the icon and manifest into shaman-desktop: {error}"
        );
    }
}

/// `path` as the resource script names it.
fn path(path: &Path) -> String {
    path.to_str()
        .expect("the checkout's path is Unicode, as the resource script is")
        .to_owned()
}

//! Starting an update's apply helper, `shaman __apply-update --handoff <path>` (ADR-0100), as the Server starts it and
//! as the desktop app on macOS does in its place, so the helper carries the app's signature for App Management.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use shaman_protocol::update::InstallKind;

/// The executable to start after an update, shared by the apply helper and the terminal client.
pub fn installed_shaman(kind: InstallKind, install_path: &Path) -> PathBuf {
    match kind {
        InstallKind::Bare => install_path.to_path_buf(),
        InstallKind::Desktop if cfg!(target_os = "macos") => {
            install_path.join("Contents/Helpers/shaman")
        }
        InstallKind::Desktop => {
            install_path.join(format!("shaman{}", std::env::consts::EXE_SUFFIX))
        }
    }
}

/// Spawns `exe __apply-update --handoff <handoff>`, detached from whoever spawns it so it outlives them: in a process
/// group of its own on Unix, in a new one with no console on Windows, and with none of the spawner's standard streams.
/// The caller reaps the child it answers, or lets it go.
pub fn spawn(exe: &Path, handoff: &Path) -> std::io::Result<Child> {
    let mut command = Command::new(exe);
    command
        .arg("__apply-update")
        .arg("--handoff")
        .arg(handoff)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    command.spawn()
}

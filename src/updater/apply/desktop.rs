//! The desktop app across an update (ADR-0100): found running before anything changes, kept open while the new
//! Server is started and checked so a rollback never closes it, then — once the update is committed — let close
//! itself, asked politely where it does not, and opened again on the new version. It is never killed: one that will
//! not close is left open, and its user told by it to quit and open it again.
//!
//! On a Linux desktop install the app's launcher entry and icons are refreshed from the update too, as `install.sh`
//! writes them, where the user's data directory may be written.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::os::{self, Relaunch};
use crate::{protocol::update::InstallKind, updater::Platform};

/// The desktop app's identity on Linux: its launcher entry and icons are named for it.
const APP_ID: &str = "ai.shaman.desktop";

/// The desktop app of an install, where it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DesktopApp {
    /// The executable that runs as the app.
    pub(crate) exe: PathBuf,
    /// What is opened to start it again: the bundle on macOS, the executable elsewhere.
    pub(crate) launch: PathBuf,
}

impl DesktopApp {
    /// The desktop app of the install of `kind` at `install_path` on `platform`; none for a bare `shaman`.
    pub(crate) fn of(kind: InstallKind, install_path: &Path, platform: Platform) -> Option<Self> {
        crate::updater::install::installed_desktop(kind, install_path, platform)
            .map(|(exe, launch)| Self { exe, launch })
    }

    /// The processes running this app now.
    pub(crate) fn running(&self) -> Vec<u32> {
        let exe = dunce::canonicalize(&self.exe).unwrap_or_else(|_| self.exe.clone());
        os::processes_running(&exe)
    }
}

/// How long the desktop app is given to close of itself once the new Server is ready, and then once asked to; and on
/// macOS, how long asking it to quit as its user would may take.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DesktopWaits {
    pub(crate) self_exit: Duration,
    pub(crate) after_asking: Duration,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) quit_script: Duration,
}

/// What came of closing the desktop app and opening it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reopened {
    /// It closed, and was opened again.
    Again,
    /// It closed, but there is no graphical session to open it again in.
    Headless,
    /// It would not close, so was left open.
    LeftOpen,
    /// It closed, but could not be opened again.
    Failed,
}

/// Waits for the desktop app processes `pids` to close of themselves, as one attached to the replaced Server does once
/// it sees the new one ready; asks each still open to close; and once all have closed, opens `app` again. One that
/// will not close is left open, and the app not opened again beside it.
pub(crate) fn close_and_reopen(
    app: &DesktopApp,
    pids: &[u32],
    waits: DesktopWaits,
    gui_env: &HashMap<String, String>,
    extra_env: &[(String, String)],
) -> Reopened {
    let open = |pids: &[u32]| -> Vec<u32> {
        pids.iter()
            .copied()
            .filter(|pid| os::is_running(*pid))
            .collect()
    };
    let mut still_open = wait_for_exit(pids, waits.self_exit);
    if !still_open.is_empty() {
        tracing::info!("asking the desktop app to close: {still_open:?}");
        // On macOS the app is asked to quit as its user quitting it would; only an app Launch Services does not know
        // as running is sent the signal instead.
        #[cfg(target_os = "macos")]
        let asked = ask_macos_app_to_quit(&app.launch, waits.quit_script);
        #[cfg(not(target_os = "macos"))]
        let asked = false;
        if !asked {
            for pid in &still_open {
                os::ask_to_close(*pid);
            }
        }
        still_open = wait_for_exit(&still_open, waits.after_asking);
    }
    let still_open = open(&still_open);
    if !still_open.is_empty() {
        tracing::warn!(
            "the desktop app would not close ({still_open:?}), so it is left open and not opened again"
        );
        return Reopened::LeftOpen;
    }
    match os::relaunch_desktop(&app.launch, gui_env, extra_env) {
        Ok(Relaunch::Started) => {
            tracing::info!("opened the desktop app again: {}", app.launch.display());
            Reopened::Again
        }
        Ok(Relaunch::Headless) => {
            tracing::info!("no graphical session to open the desktop app again in");
            Reopened::Headless
        }
        Err(error) => {
            tracing::warn!("could not open the desktop app again: {error}");
            Reopened::Failed
        }
    }
}

/// Waits up to `within` for every one of `pids` to exit, answering those still running.
fn wait_for_exit(pids: &[u32], within: Duration) -> Vec<u32> {
    let deadline = Instant::now() + within;
    loop {
        let running: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| os::is_running(*pid))
            .collect();
        if running.is_empty() || Instant::now() >= deadline {
            return running;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Asks the macOS app at `bundle` to quit as its user quitting it would, where Launch Services knows it as running, by
/// the bundle's own path, so no other copy of the app is asked; answers whether it was asked. The script is given
/// `within` to answer.
#[cfg(target_os = "macos")]
fn ask_macos_app_to_quit(bundle: &Path, within: Duration) -> bool {
    use std::io::Read;
    let path = bundle
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let mut command = std::process::Command::new("/usr/bin/osascript");
    for line in [
        format!("set target to POSIX file \"{path}\" as alias"),
        "if application (target as text) is running then".to_owned(),
        "tell application (target as text) to quit".to_owned(),
        "return \"asked\"".to_owned(),
        "end if".to_owned(),
        "return \"not running\"".to_owned(),
    ] {
        command.arg("-e").arg(line);
    }
    let mut child = match command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            tracing::info!("could not ask the desktop app to quit: {error}");
            return false;
        }
    };
    let deadline = Instant::now() + within;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
    let mut said = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut said);
    }
    said.trim() == "asked"
}

/// The value of a Desktop Entry `Exec=` key that runs `exe`: quoted and escaped as the specification asks where it
/// holds a reserved character, and `%` doubled always, exactly as `install.sh` writes it.
pub(crate) fn desktop_exec(exe: &Path) -> String {
    let path = exe.to_string_lossy();
    let reserved = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '\\'
                    | '>'
                    | '<'
                    | '~'
                    | '|'
                    | '&'
                    | ';'
                    | '$'
                    | '*'
                    | '?'
                    | '#'
                    | '('
                    | ')'
                    | '`'
            )
    };
    let quoted = path.chars().any(reserved);
    let mut value = String::new();
    for c in path.chars() {
        match c {
            '%' => value.push_str("%%"),
            '\\' if quoted => value.push_str("\\\\\\\\"),
            '"' if quoted => value.push_str("\\\\\""),
            '`' if quoted => value.push_str("\\\\`"),
            '$' if quoted => value.push_str("\\\\$"),
            c => value.push(c),
        }
    }
    if quoted {
        format!("\"{value}\"")
    } else {
        value
    }
}

/// The icons a Linux desktop install keeps beneath `$XDG_DATA_HOME/icons/hicolor`, as `install.sh` writes them.
const ICONS: [&str; 3] = [
    "scalable/apps/ai.shaman.desktop.svg",
    "48x48/apps/ai.shaman.desktop.png",
    "256x256/apps/ai.shaman.desktop.png",
];

/// Refreshes a Linux desktop install's launcher entry and icons beneath `data_home` from the update unpacked at
/// `payload_root`, its `Exec=` naming the installed `shaman-desktop` in `install_dir`; each file written beside the
/// one it replaces and renamed over it. Strictly best-effort: answers what could not be refreshed, which fails nothing.
pub(crate) fn refresh_linux_launcher(
    payload_root: &Path,
    install_dir: &Path,
    data_home: &Path,
) -> Result<(), String> {
    let share = payload_root.join("share");
    let entry_name = format!("{APP_ID}.desktop");
    let entry = std::fs::read_to_string(share.join("applications").join(&entry_name))
        .map_err(|error| format!("the update carries no launcher entry: {error}"))?;
    let exe = dunce::canonicalize(install_dir)
        .unwrap_or_else(|_| install_dir.to_path_buf())
        .join("shaman-desktop");
    let exec = format!("Exec={}", desktop_exec(&exe));
    let mut rewritten: String = entry
        .lines()
        .map(|line| {
            if line.starts_with("Exec=") {
                exec.as_str()
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    rewritten.push('\n');
    let applications = data_home.join("applications");
    replace_beside(&applications.join(&entry_name), rewritten.as_bytes())
        .map_err(|error| format!("could not refresh the launcher entry: {error}"))?;
    let hicolor = data_home.join("icons/hicolor");
    for icon in ICONS {
        let bytes = std::fs::read(share.join("icons/hicolor").join(icon))
            .map_err(|error| format!("the update carries no icon {icon}: {error}"))?;
        replace_beside(&hicolor.join(icon), &bytes)
            .map_err(|error| format!("could not refresh the icon {icon}: {error}"))?;
    }
    run_quietly("update-desktop-database", &[applications.as_os_str()]);
    if hicolor.join("index.theme").is_file() {
        run_quietly(
            "gtk-update-icon-cache",
            &["-q".as_ref(), "-t".as_ref(), hicolor.as_os_str()],
        );
    }
    Ok(())
}

/// Writes `bytes` beside `path` and renames them over it, making its directory where it is missing.
fn replace_beside(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let directory = path.parent().expect("a launcher file has a directory");
    std::fs::create_dir_all(directory)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = directory.join(format!(".{name}.{}", std::process::id()));
    std::fs::write(&temporary, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o644))?;
    }
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

/// Runs `program` with `args` where it is installed, waiting on it and ignoring how it went.
fn run_quietly(program: &str, args: &[&std::ffi::OsStr]) {
    let _ = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_path_is_written_as_it_is_and_a_reserved_one_quoted_and_escaped() {
        assert_eq!(
            desktop_exec(Path::new("/home/someone/.local/bin/shaman-desktop")),
            "/home/someone/.local/bin/shaman-desktop"
        );
        assert_eq!(
            desktop_exec(Path::new("/opt/100%/shaman-desktop")),
            "/opt/100%%/shaman-desktop"
        );
        assert_eq!(
            desktop_exec(Path::new("/home/some one/$bin/shaman-desktop")),
            "\"/home/some one/\\\\$bin/shaman-desktop\""
        );
        assert_eq!(
            desktop_exec(Path::new("/a\"b/c`d\\e")),
            "\"/a\\\\\"b/c\\\\`d\\\\\\\\e\""
        );
    }

    fn payload(root: &Path) -> PathBuf {
        let payload = root.join("unpacked/shaman-desktop-v0.2.0");
        let share = payload.join("share");
        std::fs::create_dir_all(share.join("applications")).unwrap();
        std::fs::write(
            share.join("applications/ai.shaman.desktop.desktop"),
            "[Desktop Entry]\nName=Shaman\nExec=shaman-desktop\nIcon=ai.shaman.desktop\n",
        )
        .unwrap();
        for icon in ICONS {
            let path = share.join("icons/hicolor").join(icon);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("new {icon}")).unwrap();
        }
        payload
    }

    #[test]
    fn the_launcher_names_the_installed_app_and_the_icons_are_the_updates() {
        let root = tempfile::tempdir().unwrap();
        let payload = payload(root.path());
        let install = root.path().join("bin");
        std::fs::create_dir_all(&install).unwrap();
        let data_home = root.path().join("share");
        refresh_linux_launcher(&payload, &install, &data_home).unwrap();
        let entry =
            std::fs::read_to_string(data_home.join("applications/ai.shaman.desktop.desktop"))
                .unwrap();
        let exe = dunce::canonicalize(&install)
            .unwrap()
            .join("shaman-desktop");
        assert!(
            entry.contains(&format!("Exec={}\n", desktop_exec(&exe))),
            "{entry}"
        );
        assert!(entry.contains("Icon=ai.shaman.desktop\n"));
        for icon in ICONS {
            assert_eq!(
                std::fs::read_to_string(data_home.join("icons/hicolor").join(icon)).unwrap(),
                format!("new {icon}")
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_launcher_directory_that_cannot_be_written_is_no_failure_of_the_update() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let payload = payload(root.path());
        let data_home = root.path().join("share");
        std::fs::create_dir_all(data_home.join("applications")).unwrap();
        std::fs::set_permissions(
            data_home.join("applications"),
            std::fs::Permissions::from_mode(0o555),
        )
        .unwrap();
        let refreshed = refresh_linux_launcher(&payload, root.path(), &data_home);
        std::fs::set_permissions(
            data_home.join("applications"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert!(refreshed.unwrap_err().contains("launcher entry"));
    }

    #[test]
    fn only_a_desktop_install_has_a_desktop_app() {
        assert_eq!(
            DesktopApp::of(InstallKind::Bare, Path::new("/x/shaman"), Platform::Linux),
            None
        );
        let mac = DesktopApp::of(
            InstallKind::Desktop,
            Path::new("/Applications/Shaman.app"),
            Platform::MacOs,
        )
        .unwrap();
        assert_eq!(
            mac.exe,
            Path::new("/Applications/Shaman.app/Contents/MacOS/shaman-desktop")
        );
        assert_eq!(mac.launch, Path::new("/Applications/Shaman.app"));
        let windows =
            DesktopApp::of(InstallKind::Desktop, Path::new("dir"), Platform::Windows).unwrap();
        assert_eq!(windows.exe, Path::new("dir").join("shaman-desktop.exe"));
    }

    #[test]
    fn an_app_that_already_closed_is_opened_again_without_being_asked() {
        let directory = tempfile::tempdir().unwrap();
        let missing = DesktopApp {
            exe: directory.path().join("absent"),
            launch: directory.path().join("absent"),
        };
        let waits = DesktopWaits {
            self_exit: Duration::from_millis(10),
            after_asking: Duration::from_millis(10),
            quit_script: Duration::from_millis(10),
        };
        // Nothing runs to close, and what is opened is absent, so opening fails, or finds no session to open in.
        let reopened = close_and_reopen(&missing, &[], waits, &HashMap::new(), &[]);
        assert_ne!(reopened, Reopened::LeftOpen);
    }
}

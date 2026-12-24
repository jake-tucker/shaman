//! The TUI handing over to the build an update installed, through the real
//! binary in a real pseudo-terminal: the TUI that asked for the update, on
//! Unix, gives the terminal back and becomes the installed `shaman` in the same
//! process and directory; on Windows it leaves, and every other open TUI
//! leaves everywhere, saying to run `shaman` again.

use std::{
    io::Write as _,
    sync::{Arc, Mutex},
    time::Duration,
};

use shaman::{build_identity, managed_client::ManagedClient};
use shaman_tui::UPDATED;
use tokio::time::{Instant, sleep};

use super::{APPLY_DEADLINE, CHANNEL, Faults, InstallKind, Rig, v2};

/// The installed `shaman`, as a reader opened it in a terminal of its own.
struct Terminal {
    _master: Box<dyn portable_pty::MasterPty + Send>,
    input: Arc<Mutex<Box<dyn std::io::Write + Send>>>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    shown: Arc<Mutex<Vec<u8>>>,
}

impl Terminal {
    /// Wide enough that no line the test looks for wraps, which a ConPTY
    /// pseudo-console would split with cursor movement.
    const SIZE: portable_pty::PtySize = portable_pty::PtySize {
        rows: 40,
        cols: 200,
        pixel_width: 0,
        pixel_height: 0,
    };

    fn open(rig: &Rig) -> Self {
        let pair = portable_pty::native_pty_system()
            .openpty(Self::SIZE)
            .expect("open a pseudo-terminal");
        let mut command = portable_pty::CommandBuilder::new(rig.installed_shaman());
        command.cwd(rig.home.as_os_str());
        let state_dir = rig.servers.state_dir();
        command.env("SHAMAN_STATE_DIR", state_dir);
        command.env("SHAMAN_DATA_DIR", state_dir);
        command.env("SHAMAN_CONFIG_DIR", state_dir);
        command.env("SHAMAN_CHANNEL", CHANNEL);
        command.env("SHAMAN_IDENTITY_STORE", "file");
        command.env("SHAMAN_TEST_UPDATE_CONFIG", &rig.config_file);
        command.env("HOME", &rig.home);
        for (key, value) in rig.servers.isolated_environment() {
            command.env(key, value);
        }
        let child = pair
            .slave
            .spawn_command(command)
            .expect("open the installed shaman in a pseudo-terminal");
        drop(pair.slave);
        let mut reader = pair
            .master
            .try_clone_reader()
            .expect("read the pseudo-terminal");
        let input: Arc<Mutex<Box<dyn std::io::Write + Send>>> = Arc::new(Mutex::new(
            pair.master
                .take_writer()
                .expect("write to the pseudo-terminal"),
        ));
        let responder = Arc::clone(&input);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&shown);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(read) = std::io::Read::read(&mut reader, &mut chunk) {
                if read == 0 {
                    break;
                }
                answer_cursor_position_report(&chunk[..read], &responder);
                recorder
                    .lock()
                    .expect("record what the terminal showed")
                    .extend_from_slice(&chunk[..read]);
            }
        });
        Self {
            _master: pair.master,
            input,
            child,
            shown,
        }
    }

    fn shown(&self) -> String {
        String::from_utf8_lossy(&self.shown.lock().expect("read the terminal")).into_owned()
    }

    /// Everything shown since `from` bytes in.
    fn shown_since(&self, from: usize) -> String {
        let shown = self.shown.lock().expect("read the terminal");
        String::from_utf8_lossy(&shown[from.min(shown.len())..]).into_owned()
    }

    fn shown_len(&self) -> usize {
        self.shown.lock().expect("read the terminal").len()
    }

    fn type_text(&mut self, text: &str) {
        let mut input = self.input.lock().expect("the terminal takes input");
        input
            .write_all(text.as_bytes())
            .expect("type into the terminal");
        input.flush().expect("flush what was typed");
    }

    fn exited(&mut self) -> Option<portable_pty::ExitStatus> {
        self.child
            .try_wait()
            .expect("inspect the terminal's process")
    }

    #[cfg(target_os = "linux")]
    fn pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    /// Waits until the terminal has shown `said` since `from` bytes in.
    async fn until_shown(&self, what: &str, from: usize, said: &str) {
        let deadline = Instant::now() + APPLY_DEADLINE;
        while !self.shown_since(from).contains(said) {
            assert!(
                Instant::now() < deadline,
                "never {what}; the terminal showed:\n{:?}",
                self.shown()
            );
            sleep(Duration::from_millis(25)).await;
        }
    }

    async fn until_exited(&mut self, what: &str) -> portable_pty::ExitStatus {
        let deadline = Instant::now() + APPLY_DEADLINE;
        loop {
            if let Some(status) = self.exited() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "never {what}; the terminal showed:\n{:?}",
                self.shown()
            );
            sleep(Duration::from_millis(25)).await;
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A terminal's answer to where its cursor stands, which a TUI asks as it
/// opens.
fn answer_cursor_position_report(shown: &[u8], terminal: &Mutex<Box<dyn std::io::Write + Send>>) {
    const REQUEST: &[u8] = b"\x1b[6n";
    if shown.windows(REQUEST.len()).any(|window| window == REQUEST) {
        let mut terminal = terminal.lock().expect("answer the pseudo-terminal");
        let _ = terminal.write_all(b"\x1b[1;1R");
        let _ = terminal.flush();
    }
}

/// The build identity of the executable a running process `pid` was started
/// from, as the system holds it, which an `exec` replaces.
#[cfg(target_os = "linux")]
fn running_build(pid: u32) -> Option<String> {
    build_identity::for_executable(std::path::Path::new(&format!("/proc/{pid}/exe"))).ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tui_that_asked_becomes_the_new_build_and_every_other_leaves_cleanly() {
    let rig = Rig::new(InstallKind::Bare, Faults::default()).await;
    let old = rig.start_and_stage().await;
    // No reader here has been through Onboarding, which would stand over the
    // Landing the test types into.
    let (client, _) = ManagedClient::for_one_command(rig.config())
        .await
        .expect("reach v1");
    client
        .administration()
        .mark_onboarded()
        .await
        .expect("take Onboarding");

    let mut asking = Terminal::open(&rig);
    let mut peer = Terminal::open(&rig);
    asking
        .until_shown("opened the asking TUI", 0, "Connected")
        .await;
    peer.until_shown("opened the peer TUI", 0, "Connected")
        .await;
    peer.until_shown("told the peer of the update", 0, "ready (/update)")
        .await;

    // Each step waits on what only the keystroke before it could draw: the
    // completion offering `/update` by its title, not the footer's mention.
    let typed = asking.shown_len();
    asking.type_text("/update");
    asking
        .until_shown("offered /update", typed, "Software update")
        .await;
    let typed = asking.shown_len();
    asking.type_text("\r");
    asking
        .until_shown("opened /update", typed, "Update & restart…")
        .await;
    let typed = asking.shown_len();
    asking.type_text("\r");
    asking
        .until_shown("asked to confirm", typed, "Update & restart (Enter)")
        .await;
    let typed = asking.shown_len();
    asking.type_text("\r");
    asking
        .until_shown("watched the apply", typed, "Updating Shaman to v0.2.0")
        .await;

    let v2_build = build_identity::for_executable(v2()).unwrap();
    rig.ready_as(&v2_build, &old).await;

    let left = peer.until_exited("let the peer go").await;
    assert!(left.success(), "the peer leaves cleanly: {left:?}");
    peer.until_shown("told the peer to start again", 0, UPDATED)
        .await;

    #[cfg(unix)]
    {
        // Once the apply is under way, what the terminal shows next is the
        // new build's own Landing, drawn by the same process.
        let applying = asking
            .shown()
            .rfind("Updating Shaman to v0.2.0")
            .unwrap_or(0);
        asking
            .until_shown("drew the new build's Landing", applying, "Connected")
            .await;
        assert!(asking.exited().is_none(), "the asking TUI is still running");
        assert!(
            !asking.shown().contains(UPDATED),
            "the asking TUI never fell back to leaving"
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            asking.pid().and_then(running_build).as_deref(),
            Some(v2_build.as_str()),
            "the asking TUI's process runs the new build"
        );
    }
    #[cfg(windows)]
    {
        let left = asking.until_exited("let the asking TUI go").await;
        assert!(left.success(), "the asking TUI leaves cleanly: {left:?}");
        asking
            .until_shown("told the asking TUI to start again", 0, UPDATED)
            .await;
    }
}

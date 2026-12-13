//! `shaman update` from the outside (ADR-0099), run as its user runs it: the installed v1 with the rig's release
//! server publishing v2. Attached to a running Server it installs through that Server's updater and waits on its
//! `/health`; with none running it installs in its own process and starts none.

use std::{
    process::Output,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use shaman::managed_client::stop_server;

use super::*;

/// `shaman update <arguments>` as the installed `shaman`, on the rig's Channel, with nobody at a terminal.
async fn shaman_update(rig: &Rig, arguments: &[&str]) -> Output {
    update_command(rig, arguments).output().await.unwrap()
}

fn update_command(rig: &Rig, arguments: &[&str]) -> tokio::process::Command {
    let mut command = isolated_command(rig.installed_shaman(), &rig.home);
    command
        .arg("update")
        .args(arguments)
        .env("SHAMAN_TEST_UPDATE_CONFIG", &rig.config_file)
        .env("SHAMAN_STATE_DIR", rig.servers.state_dir())
        .env("SHAMAN_DATA_DIR", rig.servers.state_dir())
        .env("SHAMAN_CHANNEL", CHANNEL)
        .env("XDG_DATA_HOME", rig.home.join(".local/share"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The graphical session a desktop app is opened again in, which Linux needs named.
    if cfg!(target_os = "linux") {
        command.env("DISPLAY", ":e2e");
    }
    command
}

/// What `--json` printed: one object, alone on standard output.
fn reported(output: &Output) -> serde_json::Value {
    let out = String::from_utf8_lossy(&output.stdout);
    assert_eq!(out.lines().count(), 1, "one line of JSON: {output:?}");
    serde_json::from_str(&out).unwrap_or_else(|error| panic!("{error}: {output:?}"))
}

fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn installed_identity(rig: &Rig) -> String {
    build_identity::for_executable(rig.installed_shaman()).unwrap()
}

/// Every file staged beneath the updater's directory but release notes, which a check may read and keep: what a
/// download leaves.
fn downloaded(rig: &Rig) -> Vec<PathBuf> {
    fn walk(directory: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
            } else if entry.file_name() != "release-notes.json" {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(&rig.updates_dir().join("staged"), &mut found);
    found
}

/// Has the Server apply what it staged as the macOS desktop app does, which spawns the helper itself: the Server
/// stands applying, refusing another apply, until it gives the helper up, and nothing else happens meanwhile.
async fn apply_as_the_desktop_app(rig: &Rig) {
    let descriptor = rig.descriptor();
    let response = loopback_client()
        .post(format!("{}/v1/update/apply", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&ApplyUpdateRequest {
            caller_spawn: true,
            gui_env: HashMap::new(),
        })
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{response:?}");
}

/// How many times `shown` asks its terminal where the cursor is.
fn asks_for_cursor(shown: &[u8]) -> usize {
    const ASKS: &[u8] = b"\x1b[6n";
    shown.windows(ASKS.len()).filter(|at| *at == ASKS).count()
}

/// `shaman update` on a pseudo-terminal: a ConPTY pseudo-console on Windows and an `openpty` pair elsewhere.
struct Terminal {
    _master: Box<dyn portable_pty::MasterPty + Send>,
    input: Arc<Mutex<Box<dyn std::io::Write + Send>>>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    screen: Arc<Mutex<Vec<u8>>>,
}

impl Terminal {
    /// Runs `shaman update <arguments>` as [`update_command`] has it, its environment [`isolated_command`]'s.
    fn open(rig: &Rig, arguments: &[&str]) -> Self {
        let command = update_command(rig, arguments);
        let command = command.as_std();
        let mut builder = portable_pty::CommandBuilder::new(command.get_program());
        builder.args(command.get_args());
        builder.env_clear();
        for (key, value) in command.get_envs() {
            if let Some(value) = value {
                builder.env(key, value);
            }
        }
        builder.cwd(rig.home.as_os_str());
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 40,
                cols: 200,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let child = pair.slave.spawn_command(builder).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let input = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
        let answers = input.clone();
        let screen = Arc::new(Mutex::new(Vec::new()));
        let shown = screen.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(read) = std::io::Read::read(&mut reader, &mut chunk) {
                if read == 0 {
                    break;
                }
                let mut shown = shown.lock().unwrap();
                // Asked where its cursor is, as a ConPTY asks before it shows anything, a terminal answers.
                let asked_before = asks_for_cursor(&shown);
                shown.extend_from_slice(&chunk[..read]);
                for _ in asked_before..asks_for_cursor(&shown) {
                    let mut answers = answers.lock().unwrap();
                    let _ = answers.write_all(b"\x1b[1;1R");
                    let _ = answers.flush();
                }
            }
        });
        Self {
            _master: pair.master,
            input,
            child,
            screen,
        }
    }

    fn shown(&self) -> String {
        String::from_utf8_lossy(&self.screen.lock().unwrap()).into_owned()
    }

    async fn until_shown(&self, text: &str) {
        let deadline = Instant::now() + APPLY_DEADLINE;
        while !self.shown().contains(text) {
            assert!(
                Instant::now() < deadline,
                "never shown {text:?}: {:?}",
                self.shown()
            );
            sleep(Duration::from_millis(25)).await;
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        let mut input = self.input.lock().unwrap();
        input.write_all(bytes).unwrap();
        input.flush().unwrap();
    }

    /// Waits for the command to exit, answering its status.
    async fn exited(mut self) -> (u32, String) {
        let screen = self.screen.clone();
        let status = tokio::task::spawn_blocking(move || {
            let status = self.child.wait().unwrap();
            drop(self);
            status
        })
        .await
        .unwrap();
        // What it wrote last reaches the terminal after it has gone.
        sleep(Duration::from_millis(100)).await;
        let shown = String::from_utf8_lossy(&screen.lock().unwrap()).into_owned();
        (status.exit_code(), shown)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn an_override_build_prints_the_build_identity_its_test_override_keys_a_binary_by() {
    let printed = std::process::Command::new(original())
        .args(["__build-identity"])
        .arg(original())
        .output()
        .unwrap();
    assert!(printed.status.success(), "{printed:?}");
    assert_eq!(
        String::from_utf8_lossy(&printed.stdout).trim(),
        build_identity::for_executable(original()).unwrap()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_help_documents_the_exit_statuses_and_a_bad_command_line_exits_2() {
    let servers = DetachedServers::new();
    let help = isolated_command(original(), servers.state_dir())
        .args(["update", "--help"])
        .output()
        .await
        .unwrap();
    assert!(help.status.success(), "{help:?}");
    let help = String::from_utf8_lossy(&help.stdout);
    for flag in ["--check", "-y, --yes", "--json", "--no-notes"] {
        assert!(help.contains(flag), "{flag}: {help}");
    }
    for (status, meaning) in shaman::cli::UPDATE_EXIT_STATUSES {
        // Clap wraps long help; what is held is that each status heads its line with the start of its meaning.
        let start: String = meaning.chars().take(24).collect();
        assert!(
            help.lines().any(|line| line
                .trim_start()
                .starts_with(&format!("{status:<4} {start}"))),
            "{status}: {help}"
        );
    }
    let bad = isolated_command(original(), servers.state_dir())
        .args(["update", "--version", "0.2.0"])
        .output()
        .await
        .unwrap();
    assert_eq!(bad.status.code(), Some(2), "no version is chosen: {bad:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_that_follows_no_release_asks_nothing_of_the_network_and_cannot_update() {
    let servers = DetachedServers::new();
    // A release server that counts what it is asked, which a build following releases on this channel would ask.
    let asked = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let counting = asked.clone();
    let router = Router::new().fallback(move || {
        let counting = counting.clone();
        async move {
            counting.fetch_add(1, Ordering::SeqCst);
            StatusCode::NOT_FOUND
        }
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    // Releases are served, but followed on the release channel alone, which this is not: a dev build.
    let config_file = servers.state_dir().join("update-config.json");
    let key = SigningKey::generate().unwrap().0;
    std::fs::write(
        &config_file,
        serde_json::to_vec(&json!({
            "base_url": base_url,
            "trusted_keys_hex": [key.trusted_key().public_key_hex()],
            "allow_non_release_channel": false,
            "default_version": V1,
        }))
        .unwrap(),
    )
    .unwrap();
    let command = |arguments: &[&str]| {
        let mut command = isolated_command(original(), servers.state_dir());
        command
            .arg("update")
            .args(arguments)
            .env("SHAMAN_TEST_UPDATE_CONFIG", &config_file)
            .env("SHAMAN_STATE_DIR", servers.state_dir())
            .env("SHAMAN_DATA_DIR", servers.state_dir())
            .env("SHAMAN_CHANNEL", CHANNEL);
        command
    };
    let checked = command(&["--check", "--json"]).output().await.unwrap();
    assert_eq!(checked.status.code(), Some(0), "{checked:?}");
    let json = reported(&checked);
    assert_eq!(json["outcome"], "dev_build");
    assert_eq!(json["eligibility"], "dev_build");
    let updated = command(&["--yes"]).output().await.unwrap();
    assert_eq!(updated.status.code(), Some(3), "{updated:?}");
    assert!(
        String::from_utf8_lossy(&updated.stdout).contains("no official release"),
        "{updated:?}"
    );
    assert_eq!(
        asked.load(Ordering::SeqCst),
        0,
        "nothing is asked of the network"
    );
    assert_eq!(servers.servers_running(), 0, "no server is started");
    assert!(
        !servers
            .client_config(CHANNEL)
            .data_dir()
            .join("updates")
            .exists(),
        "a dev build keeps nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_with_no_server_running_says_what_it_found_and_installs_nothing() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            lightweight_v2: true,
            ..Faults::default()
        },
    )
    .await;
    let before = installed_identity(&rig);
    let checked = shaman_update(&rig, &["--check", "--json"]).await;
    assert_eq!(checked.status.code(), Some(0), "{checked:?}");
    let json = reported(&checked);
    assert_eq!(json["action"], "check");
    assert_eq!(json["outcome"], "available");
    assert_eq!(json["current_version"], V1);
    assert_eq!(json["target_version"], V2);
    assert_eq!(json["track"], "stable");
    assert_eq!(json["install_kind"], "bare");
    assert_eq!(json["eligibility"], "eligible");
    assert_eq!(json["staged"], false);
    assert_eq!(json["server_attached"], false);
    assert_eq!(json["notes"][0]["version"], V2);
    assert!(
        json["notes"][0]["body"]
            .as_str()
            .is_some_and(|body| body.contains("an update"))
    );
    assert!(json["manual_guidance"].is_null() && json["error"].is_null());

    let plain = shaman_update(&rig, &["--check", "--no-notes"]).await;
    assert_eq!(plain.status.code(), Some(0), "{plain:?}");
    let out = String::from_utf8_lossy(&plain.stdout);
    assert!(
        out.starts_with(&format!("Shaman v{V2} is available; v{V1} is installed.")),
        "{out}"
    );
    assert!(!out.contains("- an update"), "no notes: {out}");
    assert!(!out.contains('\u{1b}'), "no colour: {out}");

    assert_eq!(installed_identity(&rig), before, "nothing is installed");
    assert_eq!(rig.servers.servers_running(), 0, "no server is started");
    assert!(
        !rig.updates_dir().exists(),
        "a check makes nothing, not even the updater's directory"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_server_stopped_by_hand_an_update_installs_and_the_stop_stands() {
    let rig = Rig::new(InstallKind::Bare, Faults::default()).await;
    let config = rig.config();
    start_server(&config).await.expect("v1 starts");
    stop_server(&config).await.expect("v1 stops");
    let stopped = config.runtime().last_stop().unwrap();

    // Neither a server nor the desktop app runs, so nothing is asked.
    let updated = shaman_update(&rig, &["--json"]).await;
    assert_eq!(
        updated.status.code(),
        Some(0),
        "{updated:?}\n{}",
        rig.update_log()
    );
    let json = reported(&updated);
    assert_eq!(json["action"], "apply");
    assert_eq!(json["outcome"], "updated");
    assert_eq!(json["server_attached"], false);
    assert_eq!(json["staged"], true);
    assert!(
        err(&updated).contains(&format!("Installing Shaman v{V2}")),
        "progress is on standard error: {updated:?}"
    );

    assert_eq!(
        installed_identity(&rig),
        build_identity::for_executable(v2()).unwrap()
    );
    assert_eq!(rig.servers.servers_running(), 0, "no server is started");
    assert_eq!(
        config.runtime().last_stop().unwrap(),
        stopped,
        "the manual stop stands"
    );
    assert!(!rig.updates_dir().join(APPLY_JOURNAL_FILE).exists());
    assert!(
        !rig.updates_dir().join("staged").join(V2).exists(),
        "what was installed is not kept staged"
    );

    // Run again, as the new version, it finds itself up to date.
    let again = shaman_update(&rig, &["--json"]).await;
    assert_eq!(again.status.code(), Some(0), "{again:?}");
    assert_eq!(reported(&again)["outcome"], "up_to_date");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_server_is_updated_through_it_once_confirmed_and_waited_on_to_be_ready() {
    let rig = Rig::new(InstallKind::Bare, Faults::default()).await;
    let old = rig.start_and_stage().await;

    // Nobody to ask, and no --yes: nothing is touched.
    let refused = shaman_update(&rig, &["--json"]).await;
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    let json = reported(&refused);
    assert_eq!(json["outcome"], "declined");
    assert_eq!(json["server_attached"], true);
    assert!(err(&refused).contains("--yes"), "{refused:?}");
    match server_status(&rig.config()).await.unwrap() {
        ServerStatus::Ready(health) => {
            assert_eq!(health.identity.instance_id, old.identity.instance_id);
        }
        status => panic!("the server stands: {status}"),
    }

    let checked = shaman_update(&rig, &["--check", "--json"]).await;
    assert_eq!(checked.status.code(), Some(0), "{checked:?}");
    let json = reported(&checked);
    assert_eq!(json["staged"], true, "the server's staged update: {json}");
    assert_eq!(json["server_attached"], true);

    let updated = shaman_update(&rig, &["--yes", "--json"]).await;
    assert_eq!(
        updated.status.code(),
        Some(0),
        "{updated:?}\n{}",
        rig.update_log()
    );
    let json = reported(&updated);
    assert_eq!(json["outcome"], "updated");
    assert_eq!(json["server_attached"], true);
    // It returned once the new version was ready.
    let v2_identity = build_identity::for_executable(v2()).unwrap();
    match server_status(&rig.config()).await.unwrap() {
        ServerStatus::Ready(health) => assert_eq!(health.identity.build_identity, v2_identity),
        status => panic!("v2 is ready as the command returns: {status}"),
    }
    rig.helper_finished().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rolled_back_update_fails_says_where_the_log_is_and_claims_the_notice() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            v2: Some("hang_before_health"),
            health_timeout_ms: Some(1_000),
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    let updated = shaman_update(&rig, &["--yes", "--json"]).await;
    assert_eq!(
        updated.status.code(),
        Some(1),
        "{updated:?}\n{}",
        rig.update_log()
    );
    let json = reported(&updated);
    assert_eq!(json["outcome"], "rolled_back");
    let said = err(&updated);
    assert!(
        said.contains(&format!("failed and was rolled back to v{V1}")),
        "{said}"
    );
    assert!(said.contains("update.log"), "{said}");
    let restored = rig.ready_as(&old.identity.build_identity, &old).await;
    assert_ne!(restored.identity.instance_id, old.identity.instance_id);
    rig.helper_finished().await;
    assert_eq!(
        rig.update().await.rollback_notice,
        None,
        "the command claimed the notice, so no other client raises it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_already_in_progress_fails_an_update_and_is_reported_by_a_check() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            lightweight_v2: true,
            ..Faults::default()
        },
    )
    .await;
    rig.start_and_stage().await;
    apply_as_the_desktop_app(&rig).await;
    let updated = shaman_update(&rig, &["--yes"]).await;
    assert_eq!(updated.status.code(), Some(1), "{updated:?}");
    assert!(
        err(&updated).contains(&format!("An update to v{V2} is already in progress.")),
        "{updated:?}"
    );
    let checked = shaman_update(&rig, &["--check", "--json"]).await;
    assert_eq!(checked.status.code(), Some(0), "{checked:?}");
    let json = reported(&checked);
    assert_eq!(json["outcome"], "applying", "{json}");
    assert_eq!(json["target_version"], V2, "{json}");
    assert_eq!(json["server_attached"], true, "{json}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_apply_begun_while_it_asked_is_refused_by_the_server_and_fails_fast() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            lightweight_v2: true,
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    let mut terminal = Terminal::open(&rig, &[]);
    terminal.until_shown("[y/N]").await;
    // Another client applies while this one waits on its reader, so the server refuses this one's apply.
    apply_as_the_desktop_app(&rig).await;
    terminal.send(b"y\r");
    let (status, shown) = terminal.exited().await;
    assert_eq!(status, 1, "{shown:?}");
    assert!(
        shown.contains(&format!("An update to v{V2} is already in progress.")),
        "{shown:?}"
    );
    assert_eq!(installed_identity(&rig), old.identity.build_identity);
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_desktop_app_open_and_no_server_an_update_asks_then_opens_the_new_app() {
    let rig = Rig::new(InstallKind::Desktop, Faults::default()).await;
    let mut opened = rig.open_desktop();
    rig.until_desktops("the app started", |rig| {
        rig.desktops_started()
            .iter()
            .any(|(pid, _)| *pid == opened.pid)
    })
    .await;

    let refused = shaman_update(&rig, &["--json"]).await;
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert_eq!(reported(&refused)["outcome"], "declined");
    assert!(err(&refused).contains("the desktop app"), "{refused:?}");
    assert!(!opened.has_exited(), "the app is left open");
    assert_eq!(
        downloaded(&rig),
        Vec::<PathBuf>::new(),
        "nothing is downloaded"
    );

    let updated = shaman_update(&rig, &["--yes", "--json"]).await;
    assert_eq!(
        updated.status.code(),
        Some(0),
        "{updated:?}\n{}",
        rig.update_log()
    );
    assert_eq!(reported(&updated)["install_kind"], "desktop");
    let standin_v2 = build_identity::for_executable(standin_v2()).unwrap();
    rig.until_desktops("the new app opened", |rig| {
        rig.desktop_closed(opened.pid)
            && rig
                .desktops_started()
                .iter()
                .any(|(pid, identity)| *pid != opened.pid && *identity == standin_v2)
    })
    .await;
    assert!(opened.has_exited());
    assert_eq!(rig.servers.servers_running(), 0, "no server is started");
}

#[tokio::test(flavor = "multi_thread")]
async fn on_a_terminal_it_asks_before_downloading_and_a_no_downloads_nothing() {
    // The desktop app open, and no server: nothing staged the release, and only the reader's yes would download it.
    let rig = Rig::new(
        InstallKind::Desktop,
        Faults {
            lightweight_v2: true,
            ..Faults::default()
        },
    )
    .await;
    let opened = rig.open_desktop();
    rig.until_desktops("the app started", |rig| {
        rig.desktops_started()
            .iter()
            .any(|(pid, _)| *pid == opened.pid)
    })
    .await;
    let mut terminal = Terminal::open(&rig, &[]);
    terminal.until_shown("[y/N]").await;
    let asked = terminal.shown();
    assert!(
        asked.contains("The desktop app will close and open again."),
        "{asked:?}"
    );
    // What was found and its notes come first, then what restarts, and the question last.
    let at = |text: &str| {
        asked
            .find(text)
            .unwrap_or_else(|| panic!("{text:?} is not shown: {asked:?}"))
    };
    assert!(
        at(&format!("Shaman v{V2} is available")) < at("- an update"),
        "{asked:?}"
    );
    assert!(at("- an update") < at("Full release notes"), "{asked:?}");
    assert!(
        at("Full release notes") < at("The desktop app will close"),
        "{asked:?}"
    );
    assert!(at("The desktop app will close") < at("[y/N]"), "{asked:?}");
    terminal.send(b"n\r");
    let (status, shown) = terminal.exited().await;
    assert_eq!(status, 3, "{shown:?}");
    assert!(shown.contains("Not updated."), "{shown:?}");
    assert_eq!(
        downloaded(&rig),
        Vec::<PathBuf>::new(),
        "nothing is downloaded"
    );
    assert!(
        !rig.updates_dir().join("state.json").exists(),
        "nothing is recorded"
    );
    assert_eq!(
        installed_identity(&rig),
        build_identity::for_executable(original()).unwrap()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn on_a_terminal_it_tells_what_restarts_and_a_no_leaves_the_server_running() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            lightweight_v2: true,
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    let mut terminal = Terminal::open(&rig, &[]);
    terminal.until_shown("[y/N]").await;
    let asked = terminal.shown();
    assert!(
        asked.contains("restarts the Shaman server on this machine"),
        "{asked:?}"
    );
    assert!(asked.contains("Open TUIs will exit."), "{asked:?}");
    terminal.send(b"n\r");
    let (status, shown) = terminal.exited().await;
    assert_eq!(status, 3, "{shown:?}");
    assert!(shown.contains("Not updated."), "{shown:?}");
    match server_status(&rig.config()).await.unwrap() {
        ServerStatus::Ready(health) => {
            assert_eq!(health.identity.instance_id, old.identity.instance_id);
        }
        status => panic!("the server stands: {status}"),
    }
    assert_eq!(
        installed_identity(&rig),
        old.identity.build_identity,
        "nothing is installed"
    );
}

/// Ctrl+C is the terminal's to turn into SIGINT for the process it runs, which a Unix pseudo-terminal does from the
/// byte it is sent. A ConPTY pseudo-console delivers it as a console control event only to processes attached to it
/// as a console of their own, which is no more than `Interrupt` already listens for, and is not reliably raised from a
/// byte written to it, so this is held on Unix.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_while_it_asks_exits_130_having_done_nothing() {
    let rig = Rig::new(
        InstallKind::Bare,
        Faults {
            lightweight_v2: true,
            ..Faults::default()
        },
    )
    .await;
    let old = rig.start_and_stage().await;
    let mut terminal = Terminal::open(&rig, &[]);
    terminal.until_shown("[y/N]").await;
    terminal.send(b"\x03");
    let (status, shown) = terminal.exited().await;
    assert_eq!(status, 130, "{shown:?}");
    assert_eq!(installed_identity(&rig), old.identity.build_identity);
}

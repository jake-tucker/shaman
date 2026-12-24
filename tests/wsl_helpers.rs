//! Process-level integration tests for #1036:
//! - `shaman __build-info` JSON output without starting a Server
//! - `shaman __wsl-keep` keepalive anchor adoption, `ShutdownReason::Replacement`
//!   and `Restart` survival without racing `server.lock`, crash restart via the
//!   stable path on disk, and dedicated manual-stop exit code
//! - `shaman __wsl-enable-serving` and `shaman __wsl-redeem` stdin-only secret
//!   hygiene (zero secrets in argv or logs), host-only WSL serving (`serving.listener
//!   = false`, `serving.relays = []`), and bidirectional pair-back over virtual
//!   `WslTransport`
//! - Linux WSL2 `NoHardware` identity hint via `shaman server identity status --json --probe`

use std::{path::Path, process::Stdio, sync::Arc};

use fs2::FileExt as _;
use shaman::{
    managed_client::{
        ManagedClient, ManagedClientConfig, WSL_KEEP_MANUAL_STOP_EXIT_CODE, ask_replacement_stop,
        launch_server, stop_server,
    },
    protocol::{
        InviteOfferAnswer, InviteRelays, InviteText, ListenerState, OfferInviteRequest,
        PROTOCOL_FLOOR, PROTOCOL_VERSION, PeerGrantPreset, RedeemInviteRequest, Remote,
        RemoteStatus, RuntimeDescriptor, SettingMutation, Way,
    },
    server::{
        ServerConfig, ServerTimings, WINDOWS_HOST_PORT_END, WINDOWS_HOST_PORT_START,
        WSL_DISTRO_PORT_END, WSL_DISTRO_PORT_START, WslPortScope,
    },
    wsl_helpers::{
        BUILD_INFO_COMMAND, BuildInfo, WSL_ENABLE_SERVING_COMMAND, WSL_KEEP_COMMAND,
        WSL_REDEEM_COMMAND, WslEnableServingInput, WslEnableServingOutput, WslRedeemInput,
    },
};
use shaman_pairing::{VmId, WslTransport, wsl::testing::VirtualWslBus};
use tokio::{
    io::AsyncWriteExt as _,
    process::{Child, Command},
    time::{Duration, Instant, timeout},
};
use uuid::Uuid;

use crate::support::{PROGRESS_DEADLINE, detached_servers::DetachedServers};

const LOOK_INTERVAL_MS: u64 = 20;

fn shaman_bin() -> &'static str {
    env!("CARGO_BIN_EXE_shaman")
}

/// Kills a spawned helper child on drop so a failing assertion never leaks it.
struct GuardedChild(Option<Child>);

impl GuardedChild {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn as_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child still owned")
    }

    async fn wait(mut self) -> std::process::ExitStatus {
        self.0
            .take()
            .expect("child still owned")
            .wait()
            .await
            .expect("wait on child")
    }
}

impl Drop for GuardedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.start_kill();
        }
    }
}

async fn responds(descriptor: &RuntimeDescriptor) -> bool {
    crate::support::loopback_client()
        .get(format!("{}/health", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

async fn wait_for_server_other_than(
    state_dir: &Path,
    channel: &str,
    other: Option<Uuid>,
) -> RuntimeDescriptor {
    let path = state_dir.join(channel).join("runtime.json");
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Ok(contents) = std::fs::read(&path)
                && let Ok(descriptor) = serde_json::from_slice::<RuntimeDescriptor>(&contents)
                && Some(descriptor.instance_id) != other
                && responds(&descriptor).await
            {
                return descriptor;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no server other than {other:?} became ready"))
}

async fn crash_server(descriptor: &RuntimeDescriptor) {
    let pid = sysinfo::Pid::from_u32(descriptor.pid);
    let mut system = sysinfo::System::new().expect("sysinfo supports this platform");
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    assert!(
        system.process(pid).expect("find running server").kill(),
        "kill server process"
    );
    timeout(PROGRESS_DEADLINE, async {
        while responds(descriptor).await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("crashed server stops answering");
}

fn spawn_wsl_keep(
    servers: &DetachedServers,
    home: &Path,
    channel: &str,
    program: &Path,
    extra_args: &[&str],
) -> GuardedChild {
    let mut cmd = crate::support::detached_servers::isolated_command(program, home);
    cmd.env("SHAMAN_STATE_DIR", servers.state_dir())
        .env("SHAMAN_DATA_DIR", servers.state_dir())
        .env("SHAMAN_CONFIG_DIR", servers.state_dir())
        .env("SHAMAN_CHANNEL", channel)
        .env("SHAMAN_IDENTITY_STORE", "file");
    for (key, value) in servers.isolated_environment() {
        cmd.env(key, value);
    }
    cmd.arg(WSL_KEEP_COMMAND)
        .arg("--look-interval-ms")
        .arg(LOOK_INTERVAL_MS.to_string())
        .arg("--max-launch-backoff-ms")
        .arg("100")
        .args(extra_args)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    GuardedChild::new(cmd.spawn().expect("spawn shaman __wsl-keep"))
}

/// Recursively reads every regular file under `root` and asserts none contains
/// `secret`.
fn assert_no_secret_in_tree(root: &Path, secret: &str) {
    if !root.exists() {
        return;
    }
    for entry in std::fs::read_dir(root).expect("read directory") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            assert_no_secret_in_tree(&path, secret);
        } else if let Ok(bytes) = std::fs::read(&path) {
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                !text.contains(secret),
                "secret leaked into file {}: found substring",
                path.display()
            );
        }
    }
}

/// `shaman __build-info` outputs valid JSON with all required fields without
/// starting a Server, and all four hidden internal helpers stay hidden from
/// `--help`.
#[tokio::test]
async fn build_info_outputs_required_fields_without_starting_a_server() {
    let state_dir = tempfile::tempdir().expect("create state dir");
    let data_dir = tempfile::tempdir().expect("create data dir");
    let config_dir = tempfile::tempdir().expect("create config dir");
    let channel = "wsl-build-info-test";

    let output = timeout(
        PROGRESS_DEADLINE,
        Command::new(shaman_bin())
            .arg(BUILD_INFO_COMMAND)
            .env("SHAMAN_STATE_DIR", state_dir.path())
            .env("SHAMAN_DATA_DIR", data_dir.path())
            .env("SHAMAN_CONFIG_DIR", config_dir.path())
            .env("SHAMAN_CHANNEL", channel)
            .output(),
    )
    .await
    .expect("build-info settles")
    .expect("run shaman __build-info");

    assert!(
        output.status.success(),
        "shaman __build-info failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let info: BuildInfo = serde_json::from_slice(&output.stdout).expect("parse BuildInfo JSON");
    assert!(!info.version.is_empty());
    assert_eq!(info.protocol_version, PROTOCOL_VERSION);
    assert_eq!(info.protocol_floor, PROTOCOL_FLOOR);
    assert!(!info.build_identity.is_empty());
    assert_eq!(info.wsl_vsock, cfg!(any(target_os = "linux", windows)));
    assert!(info.canonical_exe.is_absolute(), "{:?}", info.canonical_exe);

    // Must not start a Server or touch the Channel's state directory.
    assert!(
        !state_dir.path().join(channel).exists(),
        "__build-info must not start a Server or create channel state"
    );

    // Verify all four hidden helpers stay hidden from `shaman --help`.
    let help_out = timeout(
        PROGRESS_DEADLINE,
        Command::new(shaman_bin()).arg("--help").output(),
    )
    .await
    .expect("help settles")
    .expect("run shaman --help");
    let help = String::from_utf8_lossy(&help_out.stdout);
    for hidden in [
        BUILD_INFO_COMMAND,
        WSL_KEEP_COMMAND,
        WSL_ENABLE_SERVING_COMMAND,
        WSL_REDEEM_COMMAND,
    ] {
        assert!(
            !help.contains(hidden),
            "hidden helper `{hidden}` leaked into --help:\n{help}"
        );
    }
}

/// Real process test for `shaman __wsl-keep`:
/// 1. Adopts an already-running detached Server seamlessly (same `instance_id`).
/// 2. Survives a simulated `shaman update` (`ShutdownReason::Replacement` under
///    continuous `server.lock` hold, ADR-0100) without racing `server.lock`.
/// 3. Survives a `Restart` handover without racing `server.lock`.
/// 4. Restarts a crashed Server after two consecutive free looks.
/// 5. Exits cleanly with `WSL_KEEP_MANUAL_STOP_EXIT_CODE` when `Manual stop`
///    is recorded in `last_stop`.
#[tokio::test]
async fn wsl_keep_adopts_survives_replacement_restarts_crash_and_exits_on_manual_stop() {
    let servers = DetachedServers::new();
    let home = tempfile::tempdir().expect("create isolated home");
    let channel = "wsl-keep-lifecycle";

    // 1. Start a normal detached Server first, then launch `__wsl-keep` and
    //    verify it adopts the running Server without restarting it.
    let config = servers
        .client_config(channel)
        .with_data_dir(servers.state_dir())
        .with_config_dir(servers.state_dir())
        .with_server_executable(shaman_bin())
        .with_identity_store(shaman::IdentityStoreChoice::File);
    let initial = shaman::managed_client::start_server(&config)
        .await
        .expect("start initial detached Server");
    let s1 = wait_for_server_other_than(servers.state_dir(), channel, None).await;
    assert_eq!(s1.instance_id, initial.identity.instance_id);

    let mut keeper = spawn_wsl_keep(&servers, home.path(), channel, Path::new(shaman_bin()), &[]);
    // Give __wsl-keep several look intervals to ensure it adopts S1 and neither
    // restarts it nor exits.
    tokio::time::sleep(Duration::from_millis(LOOK_INTERVAL_MS * 8)).await;
    assert!(
        keeper.as_mut().try_wait().expect("poll keeper").is_none(),
        "__wsl-keep must remain running after adopting S1"
    );
    let still_s1 = wait_for_server_other_than(servers.state_dir(), channel, None).await;
    assert_eq!(
        still_s1.instance_id, s1.instance_id,
        "__wsl-keep must adopt an already-running Server seamlessly without replacing it"
    );

    // 2. Simulate `shaman update` (`ShutdownReason::Replacement`, ADR-0100):
    //    stop S1 for replacement, acquire and hold `server.lock` across the
    //    handover window, launch S2 with `--election-handoff-ms`, then release
    //    `server.lock` so S2 takes over cleanly.
    let _stopped = ask_replacement_stop(&config, s1.instance_id)
        .await
        .expect("stop S1 for replacement");
    let lock_file =
        shaman::managed_client::channel::open_election_lock(&config.runtime().lock_path())
            .expect("open server.lock");
    timeout(PROGRESS_DEADLINE, async {
        while lock_file.try_lock_exclusive().is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("acquire server.lock for replacement handover");

    // Hold server.lock across multiple look intervals (simulating SQLite
    // snapshot + binary swap); __wsl-keep must stay alive and must not race.
    tokio::time::sleep(Duration::from_millis(LOOK_INTERVAL_MS * 5)).await;
    assert!(
        keeper.as_mut().try_wait().expect("poll keeper").is_none(),
        "__wsl-keep must stay alive during replacement lock hold"
    );

    let handoff_config = config.clone().with_election_handoff(Duration::from_secs(5));
    let _launched_s2 = launch_server(&handoff_config).expect("launch replacement Server S2");
    tokio::time::sleep(Duration::from_millis(50)).await;
    lock_file.unlock().expect("release server.lock for S2");
    drop(lock_file);

    let s2 = wait_for_server_other_than(servers.state_dir(), channel, Some(s1.instance_id)).await;
    tokio::time::sleep(Duration::from_millis(LOOK_INTERVAL_MS * 6)).await;
    let still_s2 = wait_for_server_other_than(servers.state_dir(), channel, None).await;
    assert_eq!(
        still_s2.instance_id, s2.instance_id,
        "__wsl-keep must survive ShutdownReason::Replacement without racing S2"
    );

    // 3. Simulate a quick `Restart` handover (stop with Replacement, launch S3
    //    immediately without holding server.lock).
    let _stopped = ask_replacement_stop(&config, s2.instance_id)
        .await
        .expect("stop S2 for Restart");
    let _launched_s3 = launch_server(&config).expect("launch S3 after Restart");
    let s3 = wait_for_server_other_than(servers.state_dir(), channel, Some(s2.instance_id)).await;
    tokio::time::sleep(Duration::from_millis(LOOK_INTERVAL_MS * 6)).await;
    assert!(
        keeper.as_mut().try_wait().expect("poll keeper").is_none(),
        "__wsl-keep must survive Restart handover"
    );
    let still_s3 = wait_for_server_other_than(servers.state_dir(), channel, None).await;
    assert_eq!(still_s3.instance_id, s3.instance_id);

    // 4. Crash S3 outright (`kill`) and prove `__wsl-keep` restarts a new
    //    detached Server S4 after two consecutive free looks.
    crash_server(&s3).await;
    let s4 = wait_for_server_other_than(servers.state_dir(), channel, Some(s3.instance_id)).await;
    assert_ne!(s4.instance_id, s3.instance_id);
    assert!(
        keeper.as_mut().try_wait().expect("poll keeper").is_none(),
        "__wsl-keep must stay alive after restarting a crashed Server"
    );

    // 5. Record a `Manual stop` via `stop_server` and prove `__wsl-keep` exits
    //    cleanly with `WSL_KEEP_MANUAL_STOP_EXIT_CODE` without restarting.
    stop_server(&config).await.expect("manual stop S4");
    let exit = timeout(PROGRESS_DEADLINE, keeper.wait())
        .await
        .expect("__wsl-keep exits on Manual stop");
    assert_eq!(
        exit.code(),
        Some(i32::from(WSL_KEEP_MANUAL_STOP_EXIT_CODE)),
        "__wsl-keep must exit with dedicated manual-stop exit code ({WSL_KEEP_MANUAL_STOP_EXIT_CODE}), got {exit:?}"
    );
    tokio::time::sleep(Duration::from_millis(LOOK_INTERVAL_MS * 4)).await;
    assert!(
        !responds(&s4).await,
        "no Server may be restarted after Manual stop"
    );
}

/// On Unix/Linux, when `shaman update` unlinks and replaces the binary at the
/// recorded on-disk path while `shaman __wsl-keep` is running on the old inode,
/// crashing the Server must restart via the stable on-disk path rather than
/// `/proc/self/exe (deleted)`.
#[cfg(unix)]
#[tokio::test]
async fn wsl_keep_restarts_crash_via_stable_on_disk_path_after_inode_replacement() {
    use std::os::unix::fs::PermissionsExt as _;

    let servers = DetachedServers::new();
    let home = tempfile::tempdir().expect("create isolated home");
    let bin_dir = home.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("create bin dir");
    let stable_exe = bin_dir.join("shaman");
    let marker_file = home.path().join("restarted-from-new-path.txt");

    // Copy the real binary into `<home>/bin/shaman` so we can unlink and
    // replace it while `__wsl-keep` is running on the old inode.
    std::fs::copy(shaman_bin(), &stable_exe).expect("copy shaman binary");
    std::fs::set_permissions(&stable_exe, std::fs::Permissions::from_mode(0o755))
        .expect("chmod copied shaman");

    let channel = "wsl-keep-stable-path";
    // Invoke by its stable path (`argv[0] == stable_exe`), just like Windows's
    // `wsl.exe -d <distro> --cd / --exec <recorded_shaman_path> __wsl-keep`.
    let keeper = spawn_wsl_keep(&servers, home.path(), channel, &stable_exe, &[]);
    let s1 = wait_for_server_other_than(servers.state_dir(), channel, None).await;

    // Simulate an atomic in-place upgrade replacing `stable_exe`: remove the
    // old inode (so `/proc/self/exe` on Linux becomes `... (deleted)`) and
    // install a new executable at `stable_exe` that records a marker before
    // exec'ing the real `shaman` binary.
    let staged = bin_dir.join(".shaman.new");
    std::fs::write(
        &staged,
        format!(
            "#!/bin/sh\necho launched >> '{}'\nexec '{}' \"$@\"\n",
            marker_file.display(),
            shaman_bin(),
        ),
    )
    .expect("write replacement wrapper");
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
        .expect("chmod replacement wrapper");
    std::fs::rename(&staged, &stable_exe).expect("atomically replace stable_exe");

    // Crash S1; `__wsl-keep` must exec `stable_exe` (the replacement on disk).
    crash_server(&s1).await;
    let s2 = wait_for_server_other_than(servers.state_dir(), channel, Some(s1.instance_id)).await;
    assert_ne!(s2.instance_id, s1.instance_id);
    assert!(
        marker_file.exists(),
        "__wsl-keep must restart a crashed Server via its stable path on disk rather than /proc/self/exe"
    );

    // Cleanly end `__wsl-keep` via Manual stop.
    let config = servers
        .client_config(channel)
        .with_data_dir(servers.state_dir())
        .with_config_dir(servers.state_dir())
        .with_identity_store(shaman::IdentityStoreChoice::File);
    stop_server(&config).await.expect("manual stop S2");
    let exit = timeout(PROGRESS_DEADLINE, keeper.wait())
        .await
        .expect("__wsl-keep exits on Manual stop");
    assert_eq!(exit.code(), Some(i32::from(WSL_KEEP_MANUAL_STOP_EXIT_CODE)));
}

/// Real `shaman __wsl-enable-serving` and `shaman __wsl-redeem` subprocesses
/// against two real Shaman Servers connected over a virtual `WslTransport`:
/// - Strictly stdin-only for payloads (positional argv rejected; zero secrets
///   in argv or log files)
/// - Never enables LAN (`serving.listener == false`, TCP listener `Off`) or
///   Relays (`serving.relays == []`)
/// - Allocates a stable vsock port in `0x5348_0000..=0x5348_FFFF` and reuses
///   it across repeated invocations
/// - Completes real mutual-key TLS 1.3 pairing (Windows -> WSL2) and pair-back
///   (WSL2 -> Windows via `shaman __wsl-redeem`), and refuses non-WSL invites
///   without echoing them
#[tokio::test]
async fn wsl_enable_serving_and_wsl_redeem_are_stdin_only_host_only_and_pair_bidirectionally() {
    let vm_id = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm_id);

    let win_state = tempfile::tempdir().expect("win state");
    let win_data = tempfile::tempdir().expect("win data");
    let win_cfg = tempfile::tempdir().expect("win cfg");
    let wsl_state = tempfile::tempdir().expect("wsl state");
    let wsl_data = tempfile::tempdir().expect("wsl data");
    let wsl_cfg = tempfile::tempdir().expect("wsl cfg");

    let win_channel = "wsl-helpers-win";
    let wsl_channel = "wsl-helpers-distro";

    let timings = |transport: Arc<dyn WslTransport>| {
        ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            serving_handshake_timeout: Duration::from_secs(5),
            ..ServerTimings::default()
        }
        .with_wsl_transport(transport)
    };

    let win_server = shaman::server::spawn_on_this_machine(
        ServerConfig::new(win_state.path(), win_channel)
            .expect("win config")
            .with_data_dir(win_data.path())
            .with_config_dir(win_cfg.path())
            .with_identity_store(shaman::IdentityStoreChoice::File),
        timings(bus.windows_transport()),
    )
    .await
    .expect("spawn Windows Server");

    let wsl_server = shaman::server::spawn_on_this_machine(
        ServerConfig::new(wsl_state.path(), wsl_channel)
            .expect("wsl config")
            .with_data_dir(wsl_data.path())
            .with_config_dir(wsl_cfg.path())
            .with_identity_store(shaman::IdentityStoreChoice::File),
        timings(bus.wsl_transport()),
    )
    .await
    .expect("spawn WSL2 Server");

    let win_client = ManagedClient::connect(
        ManagedClientConfig::new(win_state.path(), win_channel).expect("win client config"),
    )
    .await
    .expect("connect win client");
    let wsl_client = ManagedClient::connect(
        ManagedClientConfig::new(wsl_state.path(), wsl_channel).expect("wsl client config"),
    )
    .await
    .expect("connect wsl client");

    // 1. Both helpers reject positional argv (cannot pass secrets on command line).
    for cmd_name in [WSL_ENABLE_SERVING_COMMAND, WSL_REDEEM_COMMAND] {
        let rejected = timeout(
            PROGRESS_DEADLINE,
            Command::new(shaman_bin())
                .args([cmd_name, "secret-must-never-be-in-argv"])
                .output(),
        )
        .await
        .expect("argv rejection settles")
        .expect("run helper with unexpected argv");
        assert!(
            !rejected.status.success(),
            "{cmd_name} must reject positional argv"
        );
    }

    // 2. Run real `shaman __wsl-enable-serving` piping JSON on stdin.
    let run_enable_serving = |stdin_json: String| {
        let state_path = wsl_state.path().to_path_buf();
        let data_path = wsl_data.path().to_path_buf();
        let cfg_path = wsl_cfg.path().to_path_buf();
        async move {
            let mut child = Command::new(shaman_bin())
                .arg(WSL_ENABLE_SERVING_COMMAND)
                .env("SHAMAN_STATE_DIR", &state_path)
                .env("SHAMAN_DATA_DIR", &data_path)
                .env("SHAMAN_CONFIG_DIR", &cfg_path)
                .env("SHAMAN_CHANNEL", wsl_channel)
                .env("SHAMAN_IDENTITY_STORE", "file")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn shaman __wsl-enable-serving");
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(stdin_json.as_bytes())
                .await
                .expect("write stdin");
            drop(child.stdin.take());
            timeout(PROGRESS_DEADLINE, child.wait_with_output())
                .await
                .expect("__wsl-enable-serving settles")
                .expect("wait __wsl-enable-serving")
        }
    };

    let enable_input = serde_json::to_string(&WslEnableServingInput {
        distro: Some("Ubuntu-24.04".to_owned()),
    })
    .unwrap();
    let enable_out = run_enable_serving(enable_input.clone()).await;
    assert!(
        enable_out.status.success(),
        "__wsl-enable-serving failed: {}",
        String::from_utf8_lossy(&enable_out.stderr)
    );
    let enabled: WslEnableServingOutput =
        serde_json::from_slice(&enable_out.stdout).expect("parse WslEnableServingOutput");
    assert!(
        (WSL_DISTRO_PORT_START..=WSL_DISTRO_PORT_END).contains(&enabled.port),
        "port {:#x} must be in WSL distro range",
        enabled.port
    );
    assert_eq!(enabled.ways, vec![Way::Wsl { port: enabled.port }]);
    assert!(enabled.expires_in_seconds > 0);

    // Verify zero LAN/TCP exposure and zero Relays enabled on the WSL2 Server!
    assert_eq!(
        wsl_server.serving_address(),
        None,
        "__wsl-enable-serving must never bind a TCP/LAN listener"
    );
    let standing = wsl_client
        .serving_standing()
        .await
        .expect("read WSL serving standing");
    assert!(standing.enabled, "serving.enabled must be true");
    assert_eq!(
        standing.listener,
        ListenerState::Off,
        "TCP listener must remain Off"
    );
    assert!(
        wsl_client
            .list_relays()
            .await
            .expect("list WSL relays")
            .relays
            .is_empty(),
        "__wsl-enable-serving must not add or enable Relays"
    );

    // Re-running `__wsl-enable-serving` must reuse the exact same stable port.
    let enable_out_2 = run_enable_serving(enable_input).await;
    assert!(enable_out_2.status.success());
    let enabled_2: WslEnableServingOutput =
        serde_json::from_slice(&enable_out_2.stdout).expect("parse second WslEnableServingOutput");
    assert_eq!(
        enabled_2.port, enabled.port,
        "re-running __wsl-enable-serving must reuse the stable vsock port"
    );

    // 3. Windows Server redeems WSL2's WSL-only Invite over VirtualWslBus.
    let wsl_remote = win_client
        .redeem_invite(RedeemInviteRequest {
            invite: enabled_2.invite.clone(),
            name: Some("Ubuntu-24.04".to_owned()),
            ways: Vec::new(),
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .expect("Windows redeems WSL2 Invite over Way::Wsl");
    assert_eq!(wsl_remote.name, "Ubuntu-24.04");
    assert_eq!(wsl_remote.status, RemoteStatus::Available);
    assert_eq!(
        wsl_remote.grant(),
        Some(PeerGrantPreset::Full.unreviewed_grant()),
        "the distro holds the Windows machine that runs it to nothing of ordinary access, \
         while unattended setup never grants network:read implicitly"
    );
    assert_eq!(
        wsl_remote.ways,
        vec![Way::Wsl {
            port: enabled_2.port
        }]
    );

    // 4. Windows Server enables its host-only WSL listener and issues a
    //    WSL-only Windows Invite for pair-back.
    win_client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .expect("keep Windows TCP listener off");
    win_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("enable Serving on Windows");
    let win_port = win_server
        .enable_wsl_serving(WslPortScope::WindowsHost {
            channel: win_channel,
        })
        .await
        .expect("enable Windows WSL serving");
    assert!((WINDOWS_HOST_PORT_START..=WINDOWS_HOST_PORT_END).contains(&win_port));
    let win_invite = match win_client
        .offer_invite(OfferInviteRequest {
            addresses: false,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .expect("issue Windows WSL-only Invite")
    {
        InviteOfferAnswer::Issued(offered) => offered.issued.invite,
        other => panic!("expected Issued Windows WSL-only Invite, got {other:?}"),
    };

    // 5. Run real `shaman __wsl-redeem` piping the Windows Invite and target
    //    Remote name on stdin.
    let run_redeem = |payload: &WslRedeemInput| {
        let stdin_json = serde_json::to_string(payload).unwrap();
        let state_path = wsl_state.path().to_path_buf();
        let data_path = wsl_data.path().to_path_buf();
        let cfg_path = wsl_cfg.path().to_path_buf();
        async move {
            let mut child = Command::new(shaman_bin())
                .arg(WSL_REDEEM_COMMAND)
                .env("SHAMAN_STATE_DIR", &state_path)
                .env("SHAMAN_DATA_DIR", &data_path)
                .env("SHAMAN_CONFIG_DIR", &cfg_path)
                .env("SHAMAN_CHANNEL", wsl_channel)
                .env("SHAMAN_IDENTITY_STORE", "file")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn shaman __wsl-redeem");
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(stdin_json.as_bytes())
                .await
                .expect("write stdin");
            drop(child.stdin.take());
            timeout(PROGRESS_DEADLINE, child.wait_with_output())
                .await
                .expect("__wsl-redeem settles")
                .expect("wait __wsl-redeem")
        }
    };

    let redeem_out = run_redeem(&WslRedeemInput {
        invite: win_invite.clone(),
        name: Some("windows".to_owned()),
        suffix_on_collision: false,
    })
    .await;
    assert!(
        redeem_out.status.success(),
        "__wsl-redeem failed: {}",
        String::from_utf8_lossy(&redeem_out.stderr)
    );
    let redeemed: Remote =
        serde_json::from_slice(&redeem_out.stdout).expect("parse redeemed Remote JSON");
    assert_eq!(redeemed.name, "windows");
    assert_eq!(redeemed.status, RemoteStatus::Available);
    assert_eq!(
        redeemed.grant(),
        Some(PeerGrantPreset::Operate.unreviewed_grant()),
        "Windows holds the distro to unreviewed Operate (without implicit network:read)"
    );
    assert_eq!(redeemed.ways, vec![Way::Wsl { port: win_port }]);

    // 5b. Idempotent re-run against the SAME Windows Server with `name: None`
    //     or `suffix_on_collision: true` must keep `"windows"` rather than
    //     creating a duplicate `"windows-2"`.
    let win_invite_2 = match win_client
        .offer_invite(OfferInviteRequest {
            addresses: false,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .expect("issue second Windows WSL-only Invite")
    {
        InviteOfferAnswer::Issued(offered) => offered.issued.invite,
        other => panic!("expected Issued second Windows WSL-only Invite, got {other:?}"),
    };
    let rerun_none_out = run_redeem(&WslRedeemInput {
        invite: win_invite_2.clone(),
        name: None,
        suffix_on_collision: false,
    })
    .await;
    assert!(
        rerun_none_out.status.success(),
        "idempotent __wsl-redeem (name: None) failed: {}",
        String::from_utf8_lossy(&rerun_none_out.stderr)
    );
    let rerun_none: Remote =
        serde_json::from_slice(&rerun_none_out.stdout).expect("parse idempotent Remote JSON");
    assert_eq!(rerun_none.name, "windows");
    assert_eq!(rerun_none.status, RemoteStatus::Available);

    let rerun_suffix_out = run_redeem(&WslRedeemInput {
        invite: win_invite_2.clone(),
        name: Some("windows".to_owned()),
        suffix_on_collision: true,
    })
    .await;
    assert!(
        rerun_suffix_out.status.success(),
        "idempotent __wsl-redeem (suffix_on_collision: true) failed: {}",
        String::from_utf8_lossy(&rerun_suffix_out.stderr)
    );
    let rerun_suffix: Remote =
        serde_json::from_slice(&rerun_suffix_out.stdout).expect("parse idempotent Remote JSON");
    assert_eq!(rerun_suffix.name, "windows");
    assert_eq!(
        wsl_client
            .list_remotes()
            .await
            .expect("list WSL remotes")
            .len(),
        1,
        "idempotent re-run against same Windows Server must not create a duplicate windows-2"
    );

    // 5c. Redeeming a DIFFERENT Windows Server when `"windows"` is already
    //     taken must suffix to `"windows-2"`.
    let win2_state = tempfile::tempdir().expect("win2 state");
    let win2_data = tempfile::tempdir().expect("win2 data");
    let win2_cfg = tempfile::tempdir().expect("win2 cfg");
    let win2_channel = "wsl-helpers-win-2";
    let win2_server = shaman::server::spawn_on_this_machine(
        ServerConfig::new(win2_state.path(), win2_channel)
            .expect("win2 config")
            .with_data_dir(win2_data.path())
            .with_config_dir(win2_cfg.path())
            .with_identity_store(shaman::IdentityStoreChoice::File),
        timings(bus.windows_transport()),
    )
    .await
    .expect("spawn second Windows Server");
    let win2_client = ManagedClient::connect(
        ManagedClientConfig::new(win2_state.path(), win2_channel).expect("win2 client config"),
    )
    .await
    .expect("connect win2 client");
    win2_client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .expect("keep win2 TCP listener off");
    win2_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("enable Serving on win2");
    let win2_port = win2_server
        .enable_wsl_serving(WslPortScope::WindowsHost {
            channel: win2_channel,
        })
        .await
        .expect("enable WSL serving on win2");
    let win2_invite = match win2_client
        .offer_invite(OfferInviteRequest {
            addresses: false,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .expect("issue win2 WSL-only Invite")
    {
        InviteOfferAnswer::Issued(offered) => offered.issued.invite,
        other => panic!("expected Issued win2 Invite, got {other:?}"),
    };
    let collide_out = run_redeem(&WslRedeemInput {
        invite: win2_invite.clone(),
        name: None,
        suffix_on_collision: false,
    })
    .await;
    assert!(
        collide_out.status.success(),
        "different-key __wsl-redeem collision suffixing failed: {}",
        String::from_utf8_lossy(&collide_out.stderr)
    );
    let collided: Remote =
        serde_json::from_slice(&collide_out.stdout).expect("parse suffixed Remote JSON");
    assert_eq!(collided.name, "windows-2");
    assert_eq!(collided.ways, vec![Way::Wsl { port: win2_port }]);
    drop(win2_client);
    win2_server
        .shutdown()
        .await
        .expect("shutdown second Windows Server");

    // 6. Verify non-WSL invites are refused cleanly by `__wsl-redeem` without
    //    echoing the invite secret on stderr.
    let bad_secret = "not-a-valid-invite-secret-token-xyz789";
    let bad_out = run_redeem(&WslRedeemInput {
        invite: InviteText(bad_secret.to_owned()),
        name: Some("windows-bad".to_owned()),
        suffix_on_collision: false,
    })
    .await;
    assert!(!bad_out.status.success());
    let bad_stderr = String::from_utf8_lossy(&bad_out.stderr);
    assert!(
        !bad_stderr.contains(bad_secret),
        "stderr must never echo invite secrets: {bad_stderr}"
    );

    // 7. ADR-0008 secret hygiene: verify ZERO invite strings leaked into any
    //    file or log under either Server's state or data directories.
    for secret in [
        enabled.invite.as_ref(),
        enabled_2.invite.as_ref(),
        win_invite.as_ref(),
        win_invite_2.as_ref(),
        win2_invite.as_ref(),
        bad_secret,
    ] {
        assert_no_secret_in_tree(wsl_state.path(), secret);
        assert_no_secret_in_tree(wsl_data.path(), secret);
        assert_no_secret_in_tree(win_state.path(), secret);
        assert_no_secret_in_tree(win_data.path(), secret);
    }

    // Wait briefly to confirm both sides remain healthy, then shut down cleanly.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if wsl_client
            .list_remotes()
            .await
            .expect("list WSL remotes")
            .iter()
            .any(|r| r.name == "windows" && r.status == RemoteStatus::Available)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pair-back Remote stayed connected"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    drop(wsl_client);
    drop(win_client);
    wsl_server.shutdown().await.expect("shutdown WSL Server");
    win_server
        .shutdown()
        .await
        .expect("shutdown Windows Server");
}

/// Regression test for #1036: when `serving.enabled` is already `true` in
/// Settings (with default `serving.listener == true`) while Serving is not
/// actively running (`!is_serving()`, e.g., after an earlier `IdentityKeyProblem`
/// failure or identity reset), `enable_wsl_serving(host_only: true)` must still
/// pin `serving.listener = false` before starting Serving so no LAN TCP port
/// opens. When a user already has active LAN Serving running (`is_serving()`),
/// `host_only: true` preserves their active LAN listener.
#[tokio::test]
async fn wsl_enable_serving_keeps_lan_off_when_not_serving_and_preserves_active_lan() {
    let vm_id = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm_id);
    let state_dir = tempfile::tempdir().expect("state dir");
    let data_dir = tempfile::tempdir().expect("data dir");
    let config_dir = tempfile::tempdir().expect("config dir");
    let channel = "wsl-host-only-guard";

    let server = shaman::server::spawn_on_this_machine(
        ServerConfig::new(state_dir.path(), channel)
            .expect("server config")
            .with_data_dir(data_dir.path())
            .with_config_dir(config_dir.path())
            .with_identity_store(shaman::IdentityStoreChoice::File),
        ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            ..ServerTimings::default()
        }
        .with_wsl_transport(bus.wsl_transport()),
    )
    .await
    .expect("spawn Server");

    let client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir.path(), channel).expect("client config"),
    )
    .await
    .expect("connect client");

    // Configure an ephemeral TCP port, enable Serving, then reset identity so
    // Settings still have `serving.enabled == true` and `serving.listener == true`
    // while Serving is NOT running (`!is_serving()`, `ListenerState::Off`).
    client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .expect("use ephemeral TCP port");
    client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("enable Serving initially");
    client
        .administration()
        .reset_identity()
        .await
        .expect("reset identity to leave Serving unstarted");

    let standing_before = client.serving_standing().await.expect("standing before");
    assert!(standing_before.enabled, "serving.enabled stays true");
    assert_eq!(standing_before.listener, ListenerState::Off);
    assert_eq!(server.serving_address(), None);

    // Calling `enable_wsl_serving(host_only: true)` while `!is_serving()` must
    // pin `serving.listener = false` before starting Serving, so zero LAN TCP
    // listener is opened.
    let enabled = client
        .enable_wsl_serving(shaman::protocol::EnableWslServingRequest {
            distro: Some("Ubuntu-24.04".to_owned()),
            host_only: true,
        })
        .await
        .expect("enable host-only WSL serving after unstarted Serving");
    assert!(
        (WSL_DISTRO_PORT_START..=WSL_DISTRO_PORT_END).contains(&enabled.port),
        "allocated WSL port {:#x} in distro range",
        enabled.port
    );
    assert_eq!(enabled.wsl_way, Some(Way::Wsl { port: enabled.port }));
    assert_eq!(
        server.serving_address(),
        None,
        "host_only WSL enable must not open a LAN TCP listener when Serving was not running"
    );
    assert_eq!(
        client
            .serving_standing()
            .await
            .expect("standing after host-only enable")
            .listener,
        ListenerState::Off
    );

    // Conversely, if the user explicitly turns on LAN Serving while Serving IS
    // running, a subsequent `enable_wsl_serving(host_only: true)` preserves
    // their active LAN listener.
    client
        .mutate_setting(SettingMutation::ServingListener { value: Some(true) })
        .await
        .expect("explicitly enable LAN listener");
    let lan_address = server
        .serving_address()
        .expect("LAN listener is open after explicit enable");
    let reenabled = client
        .enable_wsl_serving(shaman::protocol::EnableWslServingRequest {
            distro: Some("Ubuntu-24.04".to_owned()),
            host_only: true,
        })
        .await
        .expect("re-enable WSL serving while LAN is active");
    assert_eq!(reenabled.port, enabled.port);
    assert_eq!(
        server.serving_address(),
        Some(lan_address),
        "already-active LAN listener must be preserved"
    );

    drop(client);
    server.shutdown().await.expect("shutdown Server");
}

/// On Linux, `shaman server identity status --json --probe` tailors the `NoHardware`
/// remediation hint when running inside WSL2 without mutating
/// `server-identity-policy.json`, while native Linux keeps its firmware hint.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_identity_status_json_tailors_wsl2_no_hardware_hint_without_mutating_policy() {
    if Path::new("/dev/tpmrm0").exists() {
        // Real TPM hardware present on this host; `NoHardware` hint is covered
        // unconditionally by unit tests in `crates/shaman-server/src/serving/hardware.rs`.
        return;
    }

    let state_dir = tempfile::tempdir().expect("state dir");
    let data_dir = tempfile::tempdir().expect("data dir");
    let config_dir = tempfile::tempdir().expect("config dir");
    let channel = "wsl-identity-hint";

    let run_status = |wsl_distro: Option<&str>| {
        let mut cmd = Command::new(shaman_bin());
        cmd.args(["server", "identity", "status", "--json", "--probe"])
            .env("SHAMAN_STATE_DIR", state_dir.path())
            .env("SHAMAN_DATA_DIR", data_dir.path())
            .env("SHAMAN_CONFIG_DIR", config_dir.path())
            .env("SHAMAN_CHANNEL", channel)
            .env_remove("WSL_DISTRO_NAME")
            .env_remove("WSL_INTEROP");
        if let Some(distro) = wsl_distro {
            cmd.env("WSL_DISTRO_NAME", distro);
        }
        async move {
            let output = timeout(PROGRESS_DEADLINE, cmd.output())
                .await
                .expect("identity status settles")
                .expect("run shaman server identity status --json --probe");
            assert!(
                output.status.success(),
                "identity status failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            serde_json::from_slice::<shaman::protocol::IdentityStatus>(&output.stdout)
                .expect("parse IdentityStatus JSON")
        }
    };

    // WSL2 path: remediation explains WSL2 lacks a TPM instead of firmware settings.
    let wsl_status = run_status(Some("Ubuntu-24.04")).await;
    let wsl_probe = wsl_status
        .hardware_probe
        .expect("probe must be populated on status --json");
    assert_eq!(
        wsl_probe.outcome,
        shaman::protocol::HardwareProbeOutcome::Unavailable
    );
    let wsl_remediation = wsl_probe.remediation.expect("remediation present");
    assert!(
        wsl_remediation.contains("WSL2 does not expose a TPM to Linux distros"),
        "{wsl_remediation}"
    );
    assert!(
        !wsl_remediation.contains("firmware settings"),
        "{wsl_remediation}"
    );
    assert!(
        !data_dir
            .path()
            .join(channel)
            .join("server-identity-policy.json")
            .exists(),
        "probing identity status must not create server-identity-policy.json"
    );

    // Native Linux path (skipped only if the test itself is executing under a
    // real WSL kernel whose /proc/version says Microsoft/WSL).
    let proc_version = std::fs::read_to_string("/proc/version").ok();
    if !shaman_pairing::is_wsl_from(None, None, proc_version.as_deref()) {
        let native_status = run_status(None).await;
        let native_remediation = native_status
            .hardware_probe
            .expect("native probe present")
            .remediation
            .expect("native remediation present");
        assert!(
            native_remediation.contains("firmware settings"),
            "{native_remediation}"
        );
        assert!(!native_remediation.contains("WSL2"), "{native_remediation}");
    }
}

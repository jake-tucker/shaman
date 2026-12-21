//! Cross-platform real paired-server integration tests for #1038:
//! - End-to-end one-click WSL2 bootstrap (`Preflight -> InstallingBinary ->
//!   StartingServer -> PairingToWsl -> PairingBack -> Completed`) with a real
//!   second Shaman Server over virtual `WslTransport` (`VirtualWslBus`)
//! - Live `WslSnapshot` SSE streaming (`WSL_STATUS_EVENT`) across concurrent
//!   Clients and per-distro serialized job attachment (`attached: true`)
//! - Stdin-only secret hygiene (zero Invite strings in argv or Debug logs)
//! - Immediate opt-out pair-back (`pair_back: false`), partial-success
//!   pair-back failure + independent `pair-back` retry, and idempotent re-run
//! - Post-setup `ProviderInventory` / `ModelCatalog` & login `PATH` handoff
//! - Explicit `update --yes --json` delegation (`Updated`, `ManualOnly`) and
//!   one-shot background `__build-info` probe after Windows commits a self-update
//! - Non-destructive `DELETE /v1/wsl/distros/{distro}` removal
//! - Cleanly disabled WSL routes under `UnsupportedWslHost` (macOS/Linux
//!   production) and Peer refusal on the Pairing wire

use std::{
    net::{IpAddr, Ipv4Addr},
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
};

use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig, ManagedEvent},
    protocol::{
        EnableWslServingRequest, InviteOfferAnswer, InviteRelays, OfferInviteRequest,
        RedeemInviteRequest, RemoteStatus, SessionTimestamp, SettingMutation, Way,
        update::{
            InstallKind, ManualReason, ReleaseSummary, UpdateEligibility, VerificationSummary,
        },
        wsl::{
            WslBrokenReason, WslDistroState, WslHostState, WslPairBackRequest, WslSetupOutcome,
            WslSetupRequest, WslSnapshot, WslStoppedKind, WslUpdateOutcome, WslUpdateRequest,
        },
    },
    server::{PairingProtocol, RunningServer, ServerConfig, ServerTimings},
    updater::{InstallTarget, ReleaseSource, UpdaterAccess},
    wsl::{
        SpawnedWslAnchor, UnsupportedWslHost, WslAnchor, WslAnchorExit, WslCommand,
        WslCommandOutput, WslDistroInfo, WslDistroRunState, WslHost, WslHostError, WslHostStatus,
        WslSupervisorTimings,
    },
    wsl_helpers::{
        BUILD_INFO_COMMAND, BuildInfo, DEFAULT_WINDOWS_REMOTE_NAME, WSL_ENABLE_SERVING_COMMAND,
        WSL_REDEEM_COMMAND, WslEnableServingInput, WslEnableServingOutput, WslRedeemInput,
    },
};
use shaman_pairing::{VmId, WslTransport, wsl::testing::VirtualWslBus};
use shaman_release_manifest::Version;
use tokio::{
    sync::{Mutex as AsyncMutex, oneshot, watch},
    time::{Duration, Instant, timeout},
};
use uuid::Uuid;

use super::server;
use crate::support::PROGRESS_DEADLINE;

const DISTRO_NAME: &str = "Ubuntu-24.04";
const LINUX_EXE: &str = "/home/alice/.local/bin/shaman";

fn fast_supervisor_timings() -> WslSupervisorTimings {
    WslSupervisorTimings {
        watcher_poll_interval: Duration::from_millis(20),
        wake_timeout: Duration::from_secs(5),
        wake_poll_interval: Duration::from_millis(15),
        probe_timeout: Duration::from_millis(250),
    }
}

fn fast_server_timings(
    transport: Arc<dyn WslTransport>,
    host: Option<Arc<dyn WslHost>>,
) -> ServerTimings {
    let mut timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        serving_handshake_timeout: Duration::from_secs(5),
        pair_back_invite_ttl: Duration::from_secs(5),
        pair_back_retry_interval: Duration::from_millis(25),
        ..ServerTimings::default()
    }
    .with_loopback_direct_ways()
    .with_wsl_transport(transport)
    .with_wsl_supervisor_timings(fast_supervisor_timings());
    if let Some(host) = host {
        timings = timings.with_wsl_host(host);
    }
    timings
}

struct ServerDirs {
    state_dir: tempfile::TempDir,
    data_dir: tempfile::TempDir,
    config_dir: tempfile::TempDir,
    channel: String,
}

impl ServerDirs {
    fn new(channel: &str) -> Self {
        Self {
            state_dir: tempfile::tempdir().expect("create state dir"),
            data_dir: tempfile::tempdir().expect("create data dir"),
            config_dir: tempfile::tempdir().expect("create config dir"),
            channel: channel.to_owned(),
        }
    }

    fn config(&self) -> ServerConfig {
        ServerConfig::new(self.state_dir.path(), &self.channel)
            .expect("configure Server")
            .with_data_dir(self.data_dir.path())
            .with_config_dir(self.config_dir.path())
    }

    fn channel_data_dir(&self) -> PathBuf {
        self.config().data_dir().to_path_buf()
    }

    async fn connect_client(&self) -> ManagedClient {
        ManagedClient::connect(
            ManagedClientConfig::new(self.state_dir.path(), &self.channel)
                .expect("configure Client")
                .with_recovery_backoff(Duration::from_millis(15), Duration::from_millis(30)),
        )
        .await
        .expect("attach Client")
    }
}

/// Real second Shaman Server acting as the simulated WSL2 distro over
/// `VirtualWslBus::wsl_transport()`.
struct RealSimulatedWslDistro {
    dirs: ServerDirs,
    bus: VirtualWslBus,
    running: AsyncMutex<Option<RunningServer>>,
}

impl RealSimulatedWslDistro {
    fn new(channel: &str, bus: VirtualWslBus) -> Arc<Self> {
        Arc::new(Self {
            dirs: ServerDirs::new(channel),
            bus,
            running: AsyncMutex::new(None),
        })
    }

    async fn ensure_running(&self) {
        let mut guard = self.running.lock().await;
        if guard.is_some() {
            return;
        }
        let srv = server::spawn_with_timings(
            self.dirs.config(),
            fast_server_timings(self.bus.wsl_transport(), None),
        )
        .await
        .expect("spawn simulated WSL2 Server");
        *guard = Some(srv);
    }

    async fn shutdown(&self) {
        if let Some(srv) = self.running.lock().await.take() {
            let _ = srv.shutdown().await;
        }
    }
}

struct LiveTestAnchor {
    exited_tx: StdMutex<Option<oneshot::Sender<WslAnchorExit>>>,
}

#[async_trait::async_trait]
impl WslAnchor for LiveTestAnchor {
    async fn kill(&self) {
        if let Some(tx) = self.exited_tx.lock().unwrap().take() {
            let _ = tx.send(WslAnchorExit::TerminatedBySupervisor);
        }
    }
}

/// Scripted `WslHost` backed by a REAL second Shaman Server so the full
/// bootstrap ceremony executes real pinned-key TLS 1.3 enrollment, real
/// `Way::Wsl` bidirectional pair-back, real `ModelCatalog` probing, and real
/// stdin-only helper contracts.
struct PairedBootstrapHost {
    distro_server: Arc<RealSimulatedWslDistro>,
    vm_id: VmId,
    distro_running: AtomicBool,
    wsl_version: StdMutex<String>,
    fail_redeem: AtomicBool,
    update_stdout: StdMutex<String>,
    update_exit_code: StdMutex<i32>,
    login_path: StdMutex<String>,
    recorded_args: StdMutex<Vec<Vec<String>>>,
    recorded_debug: StdMutex<Vec<String>>,
    /// Optional latch/gate pausing inside `Preflight` so a second Client can attach
    /// to the in-flight serialized job deterministically without a Notify race.
    preflight_entered: watch::Sender<bool>,
    preflight_gate: Option<watch::Receiver<bool>>,
    preflight_count: StdMutex<usize>,
}

impl PairedBootstrapHost {
    fn new(distro_server: Arc<RealSimulatedWslDistro>, vm_id: VmId) -> Arc<Self> {
        Arc::new(Self {
            distro_server,
            vm_id,
            distro_running: AtomicBool::new(true),
            wsl_version: StdMutex::new(env!("CARGO_PKG_VERSION").to_owned()),
            fail_redeem: AtomicBool::new(false),
            update_stdout: StdMutex::new(
                r#"{"action":"apply","outcome":"updated","current_version":"0.3.0","target_version":"0.5.5"}"#
                    .to_owned(),
            ),
            update_exit_code: StdMutex::new(0),
            login_path: StdMutex::new("/usr/local/bin:/usr/bin:/bin".to_owned()),
            recorded_args: StdMutex::new(Vec::new()),
            recorded_debug: StdMutex::new(Vec::new()),
            preflight_entered: watch::channel(false).0,
            preflight_gate: None,
            preflight_count: StdMutex::new(0),
        })
    }

    fn with_preflight_gate(
        distro_server: Arc<RealSimulatedWslDistro>,
        vm_id: VmId,
        gate: watch::Receiver<bool>,
    ) -> Arc<Self> {
        Arc::new(Self {
            distro_server,
            vm_id,
            distro_running: AtomicBool::new(true),
            wsl_version: StdMutex::new(env!("CARGO_PKG_VERSION").to_owned()),
            fail_redeem: AtomicBool::new(false),
            update_stdout: StdMutex::new(
                r#"{"action":"apply","outcome":"up_to_date","current_version":"0.5.5"}"#.to_owned(),
            ),
            update_exit_code: StdMutex::new(0),
            login_path: StdMutex::new("/usr/local/bin:/usr/bin:/bin".to_owned()),
            recorded_args: StdMutex::new(Vec::new()),
            recorded_debug: StdMutex::new(Vec::new()),
            preflight_entered: watch::channel(false).0,
            preflight_gate: Some(gate),
            preflight_count: StdMutex::new(0),
        })
    }

    fn assert_no_invite_secrets_leaked(&self) {
        let args = self.recorded_args.lock().unwrap();
        for argv in args.iter() {
            for arg in argv {
                assert!(
                    !arg.contains("shaman-invite:") && !arg.contains("\"invite\""),
                    "secret leaked into process argv: {argv:?}"
                );
            }
        }
        let debugs = self.recorded_debug.lock().unwrap();
        for line in debugs.iter() {
            assert!(
                !line.contains("shaman-invite:"),
                "secret leaked into WslCommand Debug output: {line}"
            );
        }
    }
}

#[async_trait::async_trait]
impl WslHost for PairedBootstrapHost {
    fn is_supported(&self) -> bool {
        true
    }

    async fn host_status(&self) -> WslHostStatus {
        WslHostStatus::Ready {
            wsl_version: Some("2.4.11.0".to_owned()),
        }
    }

    async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError> {
        Ok(vec![WslDistroInfo {
            name: DISTRO_NAME.to_owned(),
            state: if self.distro_running.load(Ordering::Acquire) {
                WslDistroRunState::Running
            } else {
                WslDistroRunState::Stopped
            },
            version: 2,
            is_default: true,
        }])
    }

    async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError> {
        if self.distro_running.load(Ordering::Acquire) {
            Ok(vec![DISTRO_NAME.to_owned()])
        } else {
            Ok(Vec::new())
        }
    }

    async fn query_vm_id(&self, _running_distro: &str) -> Result<VmId, WslHostError> {
        Ok(self.vm_id)
    }

    async fn run_command(&self, command: WslCommand) -> Result<WslCommandOutput, WslHostError> {
        self.recorded_debug
            .lock()
            .unwrap()
            .push(format!("{command:?}"));
        let mut argv = vec![command.program.clone()];
        argv.extend(command.args.clone());
        self.recorded_args.lock().unwrap().push(argv);

        // 1. Preflight / POSIX sh checks
        if command.program == "sh" && command.args.first().map(String::as_str) == Some("-c") {
            let script = command.args.get(1).map(String::as_str).unwrap_or("");
            if script.contains("GNU_LIBC_VERSION") {
                *self.preflight_count.lock().unwrap() += 1;
                self.preflight_entered.send_replace(true);
                if let Some(gate) = &self.preflight_gate {
                    let mut rx = gate.clone();
                    let _ = rx.wait_for(|open| *open).await;
                }
                return Ok(WslCommandOutput {
                    exit_code: Some(0),
                    stdout: b"ARCH=x86_64\nGETCONF=glibc 2.39\nLDD=ldd 2.39\nHOME=/home/alice\nXDG_DATA_HOME=\n".to_vec(),
                    stderr: Vec::new(),
                });
            }
            if script == "printf '%s' \"${HOME:-}\"" {
                return Ok(WslCommandOutput {
                    exit_code: Some(0),
                    stdout: b"/home/alice".to_vec(),
                    stderr: Vec::new(),
                });
            }
            if script == "test -x \"$1\"" {
                let target = command.args.get(3).map(String::as_str).unwrap_or("");
                return Ok(WslCommandOutput {
                    exit_code: Some(if target == LINUX_EXE { 0 } else { 1 }),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                });
            }
        }
        if command.program == "sh" && command.args.first().map(String::as_str) == Some("-lc") {
            let script = command.args.get(1).map(String::as_str).unwrap_or("");
            if script.contains("$PATH") {
                return Ok(WslCommandOutput {
                    exit_code: Some(0),
                    stdout: self.login_path.lock().unwrap().as_bytes().to_vec(),
                    stderr: Vec::new(),
                });
            }
            return Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            });
        }

        // 2. `__build-info`
        if command.args == [BUILD_INFO_COMMAND] {
            let info = BuildInfo {
                version: self.wsl_version.lock().unwrap().clone(),
                protocol_version: shaman::protocol::PROTOCOL_VERSION,
                protocol_floor: shaman::protocol::PROTOCOL_FLOOR,
                build_identity: "test-wsl-build".to_owned(),
                release_track: Some("stable".to_owned()),
                wsl_vsock: true,
                canonical_exe: PathBuf::from(LINUX_EXE),
                update_eligibility: UpdateEligibility::Eligible,
            };
            return Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: serde_json::to_vec(&info).unwrap(),
                stderr: Vec::new(),
            });
        }

        // 3. `server identity status --json --probe` against the REAL simulated WSL2 Server
        if command.args == ["server", "identity", "status", "--json", "--probe"] {
            self.distro_server.ensure_running().await;
            let wsl_client = self.distro_server.dirs.connect_client().await;
            let status = wsl_client
                .administration()
                .identity_status(true)
                .await
                .unwrap();
            return Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: serde_json::to_vec(&status).unwrap(),
                stderr: Vec::new(),
            });
        }

        // 4. Stdin-only `__wsl-enable-serving` against the REAL simulated WSL2 Server
        if command.args == [WSL_ENABLE_SERVING_COMMAND] {
            let input: WslEnableServingInput =
                serde_json::from_slice(command.stdin.as_deref().unwrap_or(b"{}")).unwrap();
            self.distro_server.ensure_running().await;
            let wsl_client = self.distro_server.dirs.connect_client().await;
            let enabled = wsl_client
                .administration()
                .enable_wsl_serving(EnableWslServingRequest {
                    distro: input.distro,
                    host_only: true,
                })
                .await
                .unwrap();
            let answer = wsl_client
                .administration()
                .offer_invite(OfferInviteRequest {
                    addresses: false,
                    hostnames: Vec::new(),
                    manual_addresses: Vec::new(),
                    relays: InviteRelays::None,
                    wsl: Some(true),
                    grant: Default::default(),
                })
                .await
                .unwrap();
            let InviteOfferAnswer::Issued(offered) = answer else {
                return Ok(WslCommandOutput {
                    exit_code: Some(1),
                    stdout: Vec::new(),
                    stderr: format!("could not issue invite: {answer:?}").into_bytes(),
                });
            };
            let output = WslEnableServingOutput {
                port: enabled.port,
                invite: offered.issued.invite,
                ways: offered.issued.ways,
                expires_in_seconds: offered.expires_in_seconds,
            };
            return Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: serde_json::to_vec(&output).unwrap(),
                stderr: Vec::new(),
            });
        }

        // 5. Stdin-only `__wsl-redeem` against the REAL simulated WSL2 Server (over AF_VSOCK!)
        if command.args == [WSL_REDEEM_COMMAND] {
            if self.fail_redeem.load(Ordering::Acquire) {
                return Ok(WslCommandOutput {
                    exit_code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"simulated pair-back redeem failure".to_vec(),
                });
            }
            let input: WslRedeemInput =
                serde_json::from_slice(command.stdin.as_deref().unwrap_or(b"")).unwrap();
            self.distro_server.ensure_running().await;
            let wsl_client = self.distro_server.dirs.connect_client().await;
            let preview = wsl_client
                .administration()
                .preview_invite(input.invite.clone())
                .await
                .unwrap();
            let target_name = input
                .name
                .unwrap_or_else(|| DEFAULT_WINDOWS_REMOTE_NAME.to_owned());
            let remote = wsl_client
                .administration()
                .redeem_invite(RedeemInviteRequest {
                    invite: input.invite,
                    name: Some(target_name),
                    ways: preview.ways,
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                })
                .await
                .unwrap();
            return Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: serde_json::to_vec(&remote).unwrap(),
                stderr: Vec::new(),
            });
        }

        // 6. Delegated `update --yes --json`
        if command.args == ["update", "--yes", "--json"] {
            let stdout = self.update_stdout.lock().unwrap().clone();
            let exit_code = *self.update_exit_code.lock().unwrap();
            if exit_code == 0 && stdout.contains("\"updated\"") {
                *self.wsl_version.lock().unwrap() = env!("CARGO_PKG_VERSION").to_owned();
            }
            return Ok(WslCommandOutput {
                exit_code: Some(exit_code),
                stdout: stdout.into_bytes(),
                stderr: Vec::new(),
            });
        }

        Ok(WslCommandOutput {
            exit_code: Some(1),
            stdout: Vec::new(),
            stderr: format!("unexpected command: {} {:?}", command.program, command.args)
                .into_bytes(),
        })
    }

    async fn spawn_anchor(
        &self,
        _distro: &str,
        _linux_executable: &str,
        _channel: &str,
    ) -> Result<SpawnedWslAnchor, WslHostError> {
        self.distro_server.ensure_running().await;
        let (tx, rx) = oneshot::channel();
        Ok(SpawnedWslAnchor {
            handle: Box::new(LiveTestAnchor {
                exited_tx: StdMutex::new(Some(tx)),
            }),
            exited: rx,
        })
    }
}

async fn wait_for_setup_done(client: &ManagedClient, distro: &str) -> WslSnapshot {
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    loop {
        let snap = client.administration().wsl_status(false).await.unwrap();
        if snap
            .distro(distro)
            .and_then(|d| d.last_setup.as_ref())
            .is_some()
        {
            return snap;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for setup completion; latest snapshot: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn one_click_setup_with_automatic_pair_back_live_sse_streaming_and_secret_hygiene() {
    let vm_id = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm_id);
    let wsl_distro = RealSimulatedWslDistro::new("release", bus.clone());
    let (gate_tx, gate_rx) = watch::channel(false);
    let host = PairedBootstrapHost::with_preflight_gate(wsl_distro.clone(), vm_id, gate_rx);

    let win_dirs = ServerDirs::new("release");
    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(host.clone())),
    )
    .await
    .unwrap();

    let mut client1 = win_dirs.connect_client().await;
    let mut client2 = win_dirs.connect_client().await;

    // Client 1 starts setup omitting distro name -> resolves WSL default (`*`) distro!
    let start1 = client1
        .administration()
        .wsl_start_setup(WslSetupRequest::default())
        .await
        .unwrap();
    assert_eq!(start1.distro, DISTRO_NAME);
    assert!(!start1.attached);

    // Wait until the job is inside Preflight, then Client 2 targets the same distro
    // and attaches to the serialized in-flight job!
    let mut entered_rx = host.preflight_entered.subscribe();
    timeout(PROGRESS_DEADLINE, entered_rx.wait_for(|entered| *entered))
        .await
        .expect("setup job should enter Preflight")
        .unwrap();
    let start2 = client2
        .administration()
        .wsl_start_setup(WslSetupRequest {
            distro: Some(DISTRO_NAME.to_owned()),
            ..WslSetupRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(start2.distro, DISTRO_NAME);
    assert!(
        start2.attached,
        "second Client targeting the same distro must attach to the in-flight job"
    );

    // Release the preflight gate so setup runs to completion.
    let _ = gate_tx.send(true);

    // Both concurrent Clients must observe live `ManagedEvent::WslStatus` updates over SSE!
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    let mut client1_saw_completed = false;
    let mut client2_saw_completed = false;
    while !(client1_saw_completed && client2_saw_completed) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for SSE WslStatus"
        );
        tokio::select! {
            Some(ev) = client1.next() => {
                if let ManagedEvent::WslStatus(snap) = ev
                    && matches!(
                        snap.distro(DISTRO_NAME).and_then(|d| d.last_setup.as_ref()),
                        Some(WslSetupOutcome::Completed { .. })
                    )
                {
                    client1_saw_completed = true;
                }
            }
            Some(ev) = client2.next() => {
                if let ManagedEvent::WslStatus(snap) = ev
                    && matches!(
                        snap.distro(DISTRO_NAME).and_then(|d| d.last_setup.as_ref()),
                        Some(WslSetupOutcome::Completed { .. })
                    )
                {
                    client2_saw_completed = true;
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }

    let final_snap = client1.administration().wsl_status(false).await.unwrap();
    let row = final_snap.distro(DISTRO_NAME).unwrap();
    assert_eq!(row.state, WslDistroState::PairedRunning);
    assert_eq!(row.remote_name.as_deref(), Some(DISTRO_NAME));
    assert!(row.paired_back);
    let Some(WslSetupOutcome::Completed { handoff }) = &row.last_setup else {
        panic!("expected Completed handoff, got {:?}", row.last_setup);
    };
    assert_eq!(handoff.remote_name, DISTRO_NAME);
    assert!(handoff.paired_back);
    assert!(handoff.pair_back_error.is_none());
    assert!(!handoff.on_login_path);
    assert_eq!(
        handoff.wsl_command,
        "wsl -d Ubuntu-24.04 -- ~/.local/bin/shaman"
    );
    assert!(
        handoff.enabled_available_providers.is_some(),
        "post-setup provider probe over real AF_HYPERV pairing must succeed: {handoff:?}"
    );

    // Verify real bidirectional TLS 1.3 Pairings exist on BOTH servers, and Windows did NOT open a TCP LAN listener!
    let win_remotes = client1.administration().list_remotes().await.unwrap();
    assert_eq!(win_remotes.len(), 1);
    assert_eq!(win_remotes[0].name, DISTRO_NAME);
    assert!(
        win_remotes[0]
            .ways
            .iter()
            .all(|w| matches!(w, Way::Wsl { .. }))
    );
    assert!(
        win_server.serving_address().is_none(),
        "Windows pair-back must NOT open a TCP/LAN listener when Serving was off"
    );

    let wsl_client = wsl_distro.dirs.connect_client().await;
    let wsl_remotes = wsl_client.administration().list_remotes().await.unwrap();
    assert_eq!(wsl_remotes.len(), 1);
    assert_eq!(wsl_remotes[0].name, DEFAULT_WINDOWS_REMOTE_NAME);
    let health = wsl_client
        .administration()
        .probe_remote(DEFAULT_WINDOWS_REMOTE_NAME)
        .await
        .unwrap();
    assert_eq!(health.status, RemoteStatus::Available);

    // The other attached client must never see setup offered during a rename.
    client1.rename_remote(DISTRO_NAME, "build").await.unwrap();
    timeout(PROGRESS_DEADLINE, async {
        while let Some(event) = client2.next().await {
            if let ManagedEvent::WslStatus(snapshot) = event {
                let row = snapshot.distro(DISTRO_NAME).unwrap();
                assert_ne!(row.state, WslDistroState::ReadyToSetup);
                if row.remote_name.as_deref() == Some("build") {
                    return;
                }
            }
        }
        panic!("WSL stream ended during rename");
    })
    .await
    .expect("renamed distribution published");

    let admin = client1.administration();
    assert!(
        admin
            .remove_reviewed_remote("build", "stale")
            .await
            .is_err()
    );
    let still_paired = admin.wsl_status(false).await.unwrap();
    let row = still_paired.distro(DISTRO_NAME).unwrap();
    assert_eq!(row.remote_name.as_deref(), Some("build"));
    assert!(row.last_setup.is_some());
    let removal = admin
        .remove_reviewed_remote("build", &win_remotes[0].fingerprint)
        .await
        .unwrap();
    assert!(removal.acknowledged);
    timeout(PROGRESS_DEADLINE, async {
        while let Some(event) = client2.next().await {
            if let ManagedEvent::WslStatus(snapshot) = event {
                let row = snapshot.distro(DISTRO_NAME).unwrap();
                if row.state == WslDistroState::ReadyToSetup
                    && row.linux_executable.is_none()
                    && row.last_setup.is_none()
                {
                    assert!(row.remote_name.is_none());
                    assert!(!row.paired_back);
                    return;
                }
            }
        }
        panic!("WSL stream ended during removal");
    })
    .await
    .expect("removed distribution and cleared setup metadata published");
    assert!(
        win_server
            .wsl_supervisor()
            .records()
            .by_distro(DISTRO_NAME)
            .is_none()
    );
    assert_eq!(wsl_client.list_remotes().await.unwrap().len(), 1);

    // Verify ADR-0008 stdin-only secret hygiene across every recorded command!
    host.assert_no_invite_secrets_leaked();

    win_server.shutdown().await.unwrap();
    wsl_distro.shutdown().await;
}

#[tokio::test]
async fn opt_out_pair_back_independent_retry_and_idempotent_rerun() {
    let vm_id = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm_id);
    let wsl_distro = RealSimulatedWslDistro::new("release", bus.clone());
    let host = PairedBootstrapHost::new(wsl_distro.clone(), vm_id);

    let win_dirs = ServerDirs::new("release");
    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(host.clone())),
    )
    .await
    .unwrap();
    let client = win_dirs.connect_client().await;

    // 1. Setup with pair_back: false -> Windows -> WSL2 stands, WSL2 has 0 Remotes.
    client
        .administration()
        .wsl_start_setup(WslSetupRequest {
            distro: Some(DISTRO_NAME.to_owned()),
            pair_back: false,
            ..WslSetupRequest::default()
        })
        .await
        .unwrap();
    let snap = wait_for_setup_done(&client, DISTRO_NAME).await;
    let Some(WslSetupOutcome::Completed { handoff }) =
        snap.distro(DISTRO_NAME).and_then(|d| d.last_setup.as_ref())
    else {
        panic!("expected Completed handoff");
    };
    assert!(!handoff.paired_back);
    assert!(handoff.pair_back_error.is_none());
    let wsl_client = wsl_distro.dirs.connect_client().await;
    assert!(
        wsl_client
            .administration()
            .list_remotes()
            .await
            .unwrap()
            .is_empty()
    );

    // 2. Idempotent re-run with pair_back: true (but simulate redeem failure first to
    //    test partial-success preservation!).
    let preflights_before = *host.preflight_count.lock().unwrap();
    host.fail_redeem.store(true, Ordering::Release);
    client
        .administration()
        .wsl_start_setup(WslSetupRequest {
            distro: Some(DISTRO_NAME.to_owned()),
            pair_back: true,
            ..WslSetupRequest::default()
        })
        .await
        .unwrap();
    let snap_partial = wait_for_setup_done(&client, DISTRO_NAME).await;
    assert_eq!(
        *host.preflight_count.lock().unwrap(),
        preflights_before,
        "idempotent re-run must skip Preflight/InstallingBinary/PairingToWsl"
    );
    let Some(WslSetupOutcome::Completed { handoff: partial }) = snap_partial
        .distro(DISTRO_NAME)
        .and_then(|d| d.last_setup.as_ref())
    else {
        panic!("expected Completed with partial pair_back_error");
    };
    assert!(!partial.paired_back);
    assert!(partial.pair_back_error.is_some());
    // Windows -> WSL2 must still stand!
    assert_eq!(
        client.administration().list_remotes().await.unwrap().len(),
        1
    );

    // 3. Independent `pair-back` retry succeeds and marks paired_back = true!
    host.fail_redeem.store(false, Ordering::Release);
    let pb = client
        .administration()
        .wsl_pair_back(DISTRO_NAME, WslPairBackRequest::default())
        .await
        .unwrap();
    assert_eq!(pb.windows_remote_name, DEFAULT_WINDOWS_REMOTE_NAME);
    assert!(pb.snapshot.distro(DISTRO_NAME).unwrap().paired_back);
    let wsl_remotes = wsl_client.administration().list_remotes().await.unwrap();
    assert_eq!(wsl_remotes.len(), 1);
    assert_eq!(wsl_remotes[0].name, DEFAULT_WINDOWS_REMOTE_NAME);

    host.assert_no_invite_secrets_leaked();
    win_server.shutdown().await.unwrap();
    wsl_distro.shutdown().await;
}

#[tokio::test]
async fn delegated_update_post_self_update_probe_and_non_destructive_remove() {
    let vm_id = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm_id);
    let wsl_distro = RealSimulatedWslDistro::new("release", bus.clone());
    let host = PairedBootstrapHost::new(wsl_distro.clone(), vm_id);
    // Simulate older Linux Shaman 0.3.0 inside WSL2.
    *host.wsl_version.lock().unwrap() = "0.3.0".to_owned();

    let win_dirs = ServerDirs::new("release");
    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(host.clone())),
    )
    .await
    .unwrap();
    let client = win_dirs.connect_client().await;

    // Pair WSL2 first (with pair_back so we can verify remove preserves reverse pairing!).
    client
        .administration()
        .wsl_start_setup(WslSetupRequest {
            distro: Some(DISTRO_NAME.to_owned()),
            ..WslSetupRequest::default()
        })
        .await
        .unwrap();
    wait_for_setup_done(&client, DISTRO_NAME).await;
    win_server.shutdown().await.unwrap();

    // Seed `<data_dir>/updates/state.json` with a staged release matching Windows's
    // current version so restarting Windows Server simulates committing a self-update!
    let running_ver: Version = env!("CARGO_PKG_VERSION").parse().unwrap();
    let updates_dir = win_dirs.channel_data_dir().join("updates");
    std::fs::create_dir_all(&updates_dir).unwrap();
    let staged_state = serde_json::json!({
        "staged": {
            "version": running_ver.to_string(),
            "release": ReleaseSummary {
                version: running_ver.to_string(),
                tag: format!("v{running_ver}"),
                published_at: None,
                release_url: format!("https://github.com/jake-tucker/shaman/releases/tag/v{running_ver}"),
            },
            "staged_at": SessionTimestamp(1_765_000_000),
            "checks": VerificationSummary {
                manifest_signature: true,
                archive_digest: true,
                code_signature: None,
                smoke_check: true,
            },
            "install_kind": InstallKind::Bare,
            "payload_root": updates_dir.join("staged"),
            "shaman": updates_dir.join("staged").join("shaman"),
        }
    });
    std::fs::write(
        updates_dir.join("state.json"),
        serde_json::to_vec(&staged_state).unwrap(),
    )
    .unwrap();

    // Restart Windows Server with UpdaterAccess configured so `opening_state` detects
    // the committed self-update and fires the one-shot background `__build-info` probe!
    let mut restart_timings = fast_server_timings(bus.windows_transport(), Some(host.clone()));
    restart_timings.updates =
        UpdaterAccess::following(ReleaseSource::served_at("http://127.0.0.1:9", Vec::new()))
            .with_running_version(running_ver)
            .with_install(InstallTarget {
                kind: InstallKind::Bare,
                path: win_dirs.channel_data_dir().join("shaman"),
                eligibility: UpdateEligibility::Eligible,
            });
    let win_server2 = server::spawn_with_timings(win_dirs.config(), restart_timings)
        .await
        .unwrap();
    let client2 = win_dirs.connect_client().await;

    // Wait for the one-shot post-self-update probe to mark Ubuntu-24.04 out-of-date.
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    loop {
        let snap = client2.administration().wsl_status(false).await.unwrap();
        if snap
            .distro(DISTRO_NAME)
            .and_then(|d| d.update.as_ref())
            .is_some_and(|u| u.update_available && u.installed_version.as_deref() == Some("0.3.0"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "one-shot post-self-update __build-info probe should flag update_available; latest: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 1. Explicit delegated `update --yes --json` returning `ManualOnly`.
    *host.update_stdout.lock().unwrap() = r#"{"action":"apply","outcome":"manual_only","manual_guidance":{"reason":"externally_managed","message":"Installed via Nix.","suggested_command":null,"release_url":"https://example.com"}}"#.to_owned();
    *host.update_exit_code.lock().unwrap() = 2;
    let manual = client2
        .administration()
        .wsl_update_distro(DISTRO_NAME, WslUpdateRequest { yes: true })
        .await
        .unwrap();
    match manual.outcome {
        WslUpdateOutcome::ManualOnly { guidance } => {
            assert_eq!(guidance.reason, ManualReason::ExternallyManaged);
        }
        other => panic!("expected ManualOnly, got {other:?}"),
    }

    // 2. Explicit delegated `update --yes --json` returning `Updated` -> clears `update_available`!
    *host.update_stdout.lock().unwrap() = format!(
        r#"{{"action":"apply","outcome":"updated","current_version":"0.3.0","target_version":"{running_ver}"}}"#
    );
    *host.update_exit_code.lock().unwrap() = 0;
    let updated = client2
        .administration()
        .wsl_update_distro(DISTRO_NAME, WslUpdateRequest { yes: true })
        .await
        .unwrap();
    assert!(matches!(updated.outcome, WslUpdateOutcome::Updated { .. }));
    assert!(
        !updated
            .snapshot
            .distro(DISTRO_NAME)
            .unwrap()
            .update
            .as_ref()
            .unwrap()
            .update_available
    );

    // 3. Non-destructive `DELETE /v1/wsl/distros/{distro}` disconnects Windows while
    //    leaving WSL2's reverse Pairing intact!
    let removed_snap = client2
        .administration()
        .wsl_remove_distro(DISTRO_NAME)
        .await
        .unwrap();
    assert_eq!(
        removed_snap.distro(DISTRO_NAME).unwrap().state,
        WslDistroState::ReadyToSetup
    );
    assert!(
        client2
            .administration()
            .list_remotes()
            .await
            .unwrap()
            .is_empty()
    );
    let wsl_client = wsl_distro.dirs.connect_client().await;
    assert_eq!(
        wsl_client
            .administration()
            .list_remotes()
            .await
            .unwrap()
            .len(),
        1,
        "non-destructive removal must preserve WSL2's reverse pairing"
    );

    win_server2.shutdown().await.unwrap();
    wsl_distro.shutdown().await;
}

#[tokio::test]
async fn unsupported_host_disables_wsl_routes_and_peers_are_refused() {
    let bus = VirtualWslBus::new(VmId(Uuid::new_v4()));
    let dirs = ServerDirs::new("release");
    let srv = server::spawn_with_timings(
        dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(Arc::new(UnsupportedWslHost))),
    )
    .await
    .unwrap();
    let client = dirs.connect_client().await;

    let snap = client.administration().wsl_status(true).await.unwrap();
    assert!(!snap.supported);
    assert_eq!(snap.host, WslHostState::Unsupported);
    assert!(snap.distros.is_empty());

    // All mutating routes cleanly fail on non-Windows / UnsupportedWslHost.
    assert!(
        client
            .administration()
            .wsl_start_setup(WslSetupRequest::default())
            .await
            .is_err()
    );
    assert!(
        client
            .administration()
            .wsl_start_distro("Ubuntu")
            .await
            .is_err()
    );
    assert!(
        client
            .administration()
            .wsl_remove_distro("Ubuntu")
            .await
            .is_err()
    );

    // Also verify `/v1/wsl` is strictly loopback-only and NEVER reachable by a Peer!
    let peer_dirs = ServerDirs::new("peer");
    let peer_srv = server::spawn_with_timings(
        peer_dirs.config(),
        fast_server_timings(bus.wsl_transport(), None),
    )
    .await
    .unwrap();
    let peer_client = peer_dirs.connect_client().await;
    client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        })
        .await
        .unwrap();
    client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .unwrap();
    client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .unwrap();
    let addr = srv.serving_address().unwrap();
    let invite = client
        .administration()
        .issue_invite(shaman::protocol::IssueInviteRequest::offering(vec![
            Way::Direct(addr),
        ]))
        .await
        .unwrap();
    peer_client
        .administration()
        .redeem_invite(RedeemInviteRequest {
            invite: invite.invite,
            name: Some("host".to_owned()),
            ways: invite.ways,
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .unwrap();
    // Send a proxied GET `/v1/wsl` from the Peer through `/v1/remotes/host/proxy/v1/wsl`
    // using `support::loopback_client()`.
    let peer_desc = crate::support::read_runtime_descriptor(peer_dirs.config().descriptor_path());
    let resp = crate::support::loopback_client()
        .get(format!(
            "{}/v1/remotes/host/proxy/v1/wsl",
            peer_desc.base_url
        ))
        .bearer_auth(&peer_desc.token)
        .send()
        .await
        .unwrap();
    assert!(
        !resp.status().is_success(),
        "Peers must be refused loopback-only `/v1/wsl` route, got HTTP {}",
        resp.status()
    );

    peer_srv.shutdown().await.unwrap();
    srv.shutdown().await.unwrap();
}

#[tokio::test]
async fn remote_status_behind_and_revoked_and_wake_to_running_stream_live_without_refresh() {
    let vm_id = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm_id);
    let wsl_distro = RealSimulatedWslDistro::new("release", bus.clone());
    let host = PairedBootstrapHost::new(wsl_distro.clone(), vm_id);

    // 1. Pair Windows with Ubuntu-24.04, then restart Windows so Ubuntu-24.04
    //    starts in Dormant (PairedStopped).
    let win_dirs = ServerDirs::new("release");
    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(host.clone())),
    )
    .await
    .unwrap();
    let client = win_dirs.connect_client().await;
    client
        .administration()
        .wsl_start_setup(WslSetupRequest {
            distro: Some(DISTRO_NAME.to_owned()),
            pair_back: false,
            ..WslSetupRequest::default()
        })
        .await
        .unwrap();
    wait_for_setup_done(&client, DISTRO_NAME).await;
    win_server.shutdown().await.unwrap();

    let win_server2 = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(host.clone())),
    )
    .await
    .unwrap();
    let mut client2 = win_dirs.connect_client().await;

    // Initial snapshot before waking reports PairedStopped(Dormant).
    let initial = client2.administration().wsl_status(false).await.unwrap();
    assert_eq!(
        initial.distro(DISTRO_NAME).unwrap().state,
        WslDistroState::PairedStopped {
            reason: WslStoppedKind::Dormant
        }
    );

    // 2. Wake the Dormant distro via `probe_remote_with_wake` (which drives
    //    `WslSupervisor::mark_running`): SSE MUST push `PairedRunning` live!
    let health = client2
        .administration()
        .probe_remote_with_wake(DISTRO_NAME, true)
        .await
        .unwrap();
    assert_eq!(health.status, RemoteStatus::Available);

    let deadline = Instant::now() + PROGRESS_DEADLINE;
    let mut saw_running_sse = false;
    while !saw_running_sse {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for live PairedRunning SSE event after wake"
        );
        if let Ok(Some(ManagedEvent::WslStatus(snap))) =
            timeout(Duration::from_millis(500), client2.next()).await
            && snap
                .distro(DISTRO_NAME)
                .is_some_and(|d| d.state == WslDistroState::PairedRunning)
        {
            saw_running_sse = true;
        }
    }

    // 3. Restart the simulated WSL2 Server speaking an older protocol below
    //    Windows's floor so `Redeemer` records `RemoteStatus::Behind`.
    wsl_distro.shutdown().await;
    let mut older_timings = fast_server_timings(bus.wsl_transport(), None);
    older_timings.pairing_protocol = PairingProtocol {
        version: shaman::protocol::PROTOCOL_FLOOR - 1,
        floor: shaman::protocol::PROTOCOL_FLOOR - 1,
    };
    let older_wsl_srv = server::spawn_with_timings(wsl_distro.dirs.config(), older_timings)
        .await
        .unwrap();

    let behind_health = client2
        .administration()
        .probe_remote(DISTRO_NAME)
        .await
        .unwrap();
    assert_eq!(behind_health.status, RemoteStatus::Behind);

    // WITHOUT calling `wsl_status(true)` (refresh), `WslSnapshot` MUST already
    // reflect `protocol_behind` and `update_available` from `Redeemer`'s RemoteStatus!
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    loop {
        let snap = client2.administration().wsl_status(false).await.unwrap();
        if snap
            .distro(DISTRO_NAME)
            .and_then(|d| d.update.as_ref())
            .is_some_and(|u| u.update_available && u.protocol_behind)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "WslSnapshot must reflect RemoteStatus::Behind without refresh=true; latest: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 4. Restart the WSL2 Server at current protocol and revoke Windows's Peer
    //    so `Redeemer` records `RemoteStatus::Revoked`.
    older_wsl_srv.shutdown().await.unwrap();
    wsl_distro.ensure_running().await;
    let wsl_client = wsl_distro.dirs.connect_client().await;
    for peer in wsl_client.administration().list_peers().await.unwrap() {
        wsl_client
            .administration()
            .remove_peer(&peer.id)
            .await
            .unwrap();
    }

    let revoked_health = client2
        .administration()
        .probe_remote(DISTRO_NAME)
        .await
        .unwrap();
    assert_eq!(revoked_health.status, RemoteStatus::Revoked);

    // WITHOUT calling `wsl_status(true)` (refresh), `WslSnapshot` MUST surface
    // `Broken { reason: Revoked }` immediately!
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    loop {
        let snap = client2.administration().wsl_status(false).await.unwrap();
        if matches!(
            snap.distro(DISTRO_NAME).map(|d| &d.state),
            Some(WslDistroState::Broken {
                reason: WslBrokenReason::Revoked { .. }
            })
        ) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "WslSnapshot must reflect RemoteStatus::Revoked without refresh=true; latest: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    win_server2.shutdown().await.unwrap();
    wsl_distro.shutdown().await;
}

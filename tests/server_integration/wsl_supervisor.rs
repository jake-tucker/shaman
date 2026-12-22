//! Cross-platform real paired-server integration tests for #1037:
//! - Lazy wake on first demand (zero eager WSL2 boot on Windows startup)
//! - Background SSE retry suppression after `wsl --shutdown` and `Manual stop`
//!   with explicit `?wake=true` override (`probe_remote_with_wake`)
//! - Real `shaman __wsl-keep` process survival across `ShutdownReason::Replacement`
//!   and anchor release on `Manual stop`
//! - Zero-wake `VmId` rotation re-binding Windows's `AF_HYPERV` host listener
//!   for pair-back (`WSL2 -> Windows`) without waking a stopped VM
//! - Automatic re-anchoring when a manually stopped WSL2 Server is restarted
//!   inside WSL
//! - Non-destructive Windows Server stop/restart and Remote removal (preserving
//!   WSL2 Server, Sessions/DB, identity key, listener state, and reverse Pairing)
//! - Recreated-distro key-mismatch refusal (`KeyMismatch` / fast-fail
//!   non-revoked `PairingConnectionFailed` with ADR-0104 guidance while keeping
//!   the paired Remote `Unavailable`, never `Revoked` and never auto-trusting)

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use shaman::{
    managed_client::{
        ManagedClient, ManagedClientConfig, ManagedEvent, WSL_KEEP_MANUAL_STOP_EXIT_CODE,
        ask_replacement_stop, stop_server,
    },
    protocol::{
        InviteOfferAnswer, InviteRelays, OfferInviteRequest, Origin, RedeemInviteRequest,
        RemoteStatus, RuntimeDescriptor, SessionErrorCode, SettingMutation, UnreachableReason, Way,
    },
    server::{RunningServer, ServerConfig, ServerTimings, WslPortScope},
    wsl::{
        SpawnedWslAnchor, WslAnchor, WslAnchorExit, WslCommand, WslCommandOutput, WslDistroInfo,
        WslDistroRecord, WslDistroRunState, WslHost, WslHostError, WslHostStatus,
        WslSupervisorTimings, WslWakeState,
    },
    wsl_helpers::WSL_KEEP_COMMAND,
};
use shaman_pairing::{VmId, WslTransport, wsl::testing::VirtualWslBus};
use tokio::{
    process::Command,
    sync::{Mutex as AsyncMutex, oneshot},
    time::{Duration, Instant, timeout},
};
use uuid::Uuid;

use super::server;
use crate::support::{PROGRESS_DEADLINE, detached_servers::DetachedServers};

const DISTRO_NAME: &str = "Ubuntu-24.04";
const LINUX_EXE: &str = "/home/user/.local/bin/shaman";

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

/// Simulated WSL2 distro Server backed by a real in-process `RunningServer`
/// wired to `VirtualWslBus::wsl_transport()`.
struct SimulatedWslDistro {
    dirs: ServerDirs,
    bus: VirtualWslBus,
    running: AsyncMutex<Option<RunningServer>>,
}

impl SimulatedWslDistro {
    fn new(channel: &str, bus: VirtualWslBus) -> Arc<Self> {
        Arc::new(Self {
            dirs: ServerDirs::new(channel),
            bus,
            running: AsyncMutex::new(None),
        })
    }

    /// Starts (or adopts an already-running) real WSL2 Shaman Server configured
    /// for host-only WSL serving (`serving.listener = false`, `AF_VSOCK` open).
    async fn ensure_started(&self) -> u32 {
        let mut guard = self.running.lock().await;
        if let Some(existing) = guard.as_ref()
            && let Some(Way::Wsl { port }) = existing.wsl_way()
        {
            return port;
        }
        let srv = server::spawn_with_timings(
            self.dirs.config(),
            fast_server_timings(self.bus.wsl_transport(), None),
        )
        .await
        .expect("spawn simulated WSL2 Server");
        let client = self.dirs.connect_client().await;
        client
            .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
            .await
            .expect("keep WSL2 TCP listener off");
        client
            .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
            .await
            .expect("enable WSL2 Serving");
        let port = srv
            .enable_wsl_serving(WslPortScope::WslDistro {
                distro: DISTRO_NAME,
                channel: &self.dirs.channel,
            })
            .await
            .expect("enable WSL2 AF_VSOCK listener");
        *guard = Some(srv);
        port
    }

    async fn is_running(&self) -> bool {
        self.running.lock().await.is_some()
    }

    async fn stop_server(&self) {
        let srv = self.running.lock().await.take();
        if let Some(srv) = srv {
            srv.shutdown().await.expect("shut down WSL2 Server");
        }
    }

    async fn connect_client(&self) -> ManagedClient {
        self.dirs.connect_client().await
    }

    async fn issue_wsl_invite(&self) -> shaman::protocol::IssuedInvite {
        let client = self.connect_client().await;
        match client
            .offer_invite(OfferInviteRequest {
                addresses: false,
                hostnames: Vec::new(),
                manual_addresses: Vec::new(),
                relays: InviteRelays::None,
                wsl: Some(true),
                grant: Default::default(),
            })
            .await
            .expect("offer WSL-only Invite")
        {
            InviteOfferAnswer::Issued(offered) => offered.issued,
            other => panic!("expected Issued WSL-only Invite, got {other:?}"),
        }
    }
}

struct PairedAnchor {
    exit_tx: StdMutex<Option<oneshot::Sender<WslAnchorExit>>>,
    killed: AtomicBool,
}

impl PairedAnchor {
    fn send_exit(&self, exit: WslAnchorExit) {
        if let Some(tx) = self.exit_tx.lock().unwrap().take() {
            let _ = tx.send(exit);
        }
    }
}

struct PairedAnchorHandle {
    anchor: Arc<PairedAnchor>,
}

#[async_trait::async_trait]
impl WslAnchor for PairedAnchorHandle {
    async fn kill(&self) {
        // Non-destructive anchor termination: drops only the anchor handle and
        // NEVER stops or sends `Manual stop` to the real WSL2 Server!
        self.anchor.killed.store(true, Ordering::Release);
        self.anchor.send_exit(WslAnchorExit::TerminatedBySupervisor);
    }
}

/// [`WslHost`] driving a real [`SimulatedWslDistro`] over a [`VirtualWslBus`].
#[derive(Clone)]
struct PairedWslHost {
    bus: VirtualWslBus,
    distro: Arc<SimulatedWslDistro>,
    state: Arc<StdMutex<PairedHostState>>,
}

struct PairedHostState {
    distros: Vec<WslDistroInfo>,
    running_distros: Vec<String>,
    anchors: Vec<Arc<PairedAnchor>>,
    spawn_count: usize,
    query_vm_id_count: usize,
    list_running_count: usize,
    release_all_count: usize,
    auto_start_on_spawn: bool,
}

impl PairedWslHost {
    fn new(bus: VirtualWslBus, distro: Arc<SimulatedWslDistro>) -> Self {
        Self {
            bus,
            distro,
            state: Arc::new(StdMutex::new(PairedHostState {
                distros: vec![WslDistroInfo {
                    name: DISTRO_NAME.to_owned(),
                    state: WslDistroRunState::Stopped,
                    version: 2,
                    is_default: true,
                }],
                running_distros: Vec::new(),
                anchors: Vec::new(),
                spawn_count: 0,
                query_vm_id_count: 0,
                list_running_count: 0,
                release_all_count: 0,
                auto_start_on_spawn: true,
            })),
        }
    }

    fn spawn_count(&self) -> usize {
        self.state.lock().unwrap().spawn_count
    }

    fn query_vm_id_count(&self) -> usize {
        self.state.lock().unwrap().query_vm_id_count
    }

    fn list_running_count(&self) -> usize {
        self.state.lock().unwrap().list_running_count
    }

    fn release_all_count(&self) -> usize {
        self.state.lock().unwrap().release_all_count
    }

    fn active_anchor_count(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .anchors
            .iter()
            .filter(|a| !a.killed.load(Ordering::Acquire) && a.exit_tx.lock().unwrap().is_some())
            .count()
    }

    fn set_running_distros(&self, running: Vec<String>) {
        self.state.lock().unwrap().running_distros = running;
    }

    fn set_auto_start_on_spawn(&self, enabled: bool) {
        self.state.lock().unwrap().auto_start_on_spawn = enabled;
    }

    /// Simulates `wsl --shutdown`: stops the real WSL2 Server, rotates the
    /// virtual bus `VmId` (None while stopped, or new `VmId`), clears running
    /// distros, and terminates every anchor abruptly.
    async fn simulate_wsl_shutdown(&self, next_vm_id: Option<VmId>) {
        self.distro.stop_server().await;
        self.bus.rotate_vm_id(next_vm_id);
        let anchors = {
            let mut state = self.state.lock().unwrap();
            state.running_distros.clear();
            for info in &mut state.distros {
                info.state = WslDistroRunState::Stopped;
            }
            std::mem::take(&mut state.anchors)
        };
        for anchor in anchors {
            anchor.send_exit(WslAnchorExit::Abrupt {
                exit_code: Some(1),
                detail: Some("wsl --shutdown".to_owned()),
            });
        }
    }

    /// Simulates `Manual stop` inside WSL2: stops the real WSL2 Server and
    /// exits the anchor with `WslAnchorExit::ManualStop`.
    async fn simulate_manual_stop(&self) {
        self.distro.stop_server().await;
        let anchors = {
            let mut state = self.state.lock().unwrap();
            std::mem::take(&mut state.anchors)
        };
        for anchor in anchors {
            anchor.send_exit(WslAnchorExit::ManualStop);
        }
    }
}

#[async_trait::async_trait]
impl WslHost for PairedWslHost {
    fn is_supported(&self) -> bool {
        true
    }

    async fn host_status(&self) -> WslHostStatus {
        WslHostStatus::Ready {
            wsl_version: Some("2.3.26.0".to_owned()),
        }
    }

    async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError> {
        Ok(self.state.lock().unwrap().distros.clone())
    }

    async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError> {
        let mut state = self.state.lock().unwrap();
        state.list_running_count += 1;
        Ok(state.running_distros.clone())
    }

    async fn query_vm_id(&self, _running_distro: &str) -> Result<VmId, WslHostError> {
        self.state.lock().unwrap().query_vm_id_count += 1;
        self.bus
            .vm_id()
            .ok_or_else(|| WslHostError::CommandFailed("WSL2 VM is stopped".to_owned()))
    }

    async fn run_command(&self, _command: WslCommand) -> Result<WslCommandOutput, WslHostError> {
        Ok(WslCommandOutput {
            exit_code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }

    async fn spawn_anchor(
        &self,
        distro: &str,
        _linux_executable: &str,
        _channel: &str,
    ) -> Result<SpawnedWslAnchor, WslHostError> {
        let auto_start = {
            let mut state = self.state.lock().unwrap();
            state.spawn_count += 1;
            if !state.running_distros.iter().any(|name| name == distro) {
                state.running_distros.push(distro.to_owned());
            }
            for info in &mut state.distros {
                if info.name == distro {
                    info.state = WslDistroRunState::Running;
                }
            }
            state.auto_start_on_spawn
        };
        if auto_start {
            // Boot a VM VmId if the bus was stopped (`None`), matching `wsl.exe` booting the VM.
            if self.bus.vm_id().is_none() {
                self.bus.rotate_vm_id(Some(VmId(Uuid::new_v4())));
            }
            let _ = self.distro.ensure_started().await;
        }
        let (exit_tx, exit_rx) = oneshot::channel();
        let anchor = Arc::new(PairedAnchor {
            exit_tx: StdMutex::new(Some(exit_tx)),
            killed: AtomicBool::new(false),
        });
        self.state.lock().unwrap().anchors.push(anchor.clone());
        Ok(SpawnedWslAnchor {
            handle: Box::new(PairedAnchorHandle { anchor }),
            exited: exit_rx,
        })
    }

    fn release_all_anchors(&self) {
        let anchors = {
            let mut state = self.state.lock().unwrap();
            state.release_all_count += 1;
            std::mem::take(&mut state.anchors)
        };
        for anchor in anchors {
            anchor.killed.store(true, Ordering::Release);
            anchor.send_exit(WslAnchorExit::TerminatedBySupervisor);
        }
    }
}

async fn wait_for_wake_state(win_server: &RunningServer, distro: &str, expected: WslWakeState) {
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    while win_server.wsl_supervisor().wake_state(distro) != Some(expected) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for `{distro}` wake state {expected:?}, got {:?}",
            win_server.wsl_supervisor().wake_state(distro)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Pairs Windows -> WSL2 over real mutual-key TLS 1.3 (`Way::Wsl`), persists
/// the channel-local `WslDistroRecord`, and returns the allocated vsock port.
async fn pair_windows_to_wsl(
    win_server: &RunningServer,
    win_client: &ManagedClient,
    wsl_distro: &SimulatedWslDistro,
) -> u32 {
    let wsl_port = wsl_distro.ensure_started().await;
    let invite = wsl_distro.issue_wsl_invite().await;
    let remote = win_client
        .redeem_invite(RedeemInviteRequest {
            invite: invite.invite,
            name: Some(DISTRO_NAME.to_owned()),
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
        .expect("Windows redeems WSL2 Invite over AF_HYPERV");
    assert_eq!(remote.name, DISTRO_NAME);
    win_server
        .wsl_supervisor()
        .register_distro(
            WslDistroRecord {
                distro: DISTRO_NAME.to_owned(),
                remote_name: DISTRO_NAME.to_owned(),
                vsock_port: wsl_port,
                linux_executable: LINUX_EXE.to_owned(),
            },
            WslWakeState::Dormant,
        )
        .expect("persist WSL distro record");
    wsl_port
}

/// Pairs WSL2 -> Windows (`"windows"`) over host-only `Way::Wsl`.
async fn pair_wsl_back_to_windows(
    win_server: &RunningServer,
    win_client: &ManagedClient,
    wsl_distro: &SimulatedWslDistro,
) -> u32 {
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
            channel: "wsl-sup-win",
        })
        .await
        .expect("enable Windows host-only AF_HYPERV listener");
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
        .expect("offer Windows WSL-only Invite")
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected Issued Windows WSL-only Invite, got {other:?}"),
    };
    let wsl_client = wsl_distro.connect_client().await;
    let windows_remote = wsl_client
        .redeem_invite(RedeemInviteRequest {
            invite: win_invite.invite,
            name: Some("windows".to_owned()),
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
        .expect("WSL2 redeems Windows Invite over AF_VSOCK");
    assert_eq!(windows_remote.name, "windows");
    win_port
}

/// Verifies lazy wake on first demand (zero eager WSL2 boot on Windows Server
/// startup), 5s background SSE retry suppression after `wsl --shutdown` with
/// `WslDistroStopped`, and explicit `?wake=true` override restoring live SSE.
#[tokio::test]
async fn lazy_wake_sse_suppression_after_wsl_shutdown_and_explicit_wake_override() {
    let vm1 = VmId(Uuid::new_v4());
    let vm2 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);
    let wsl_distro = SimulatedWslDistro::new("wsl-sup-lazy-distro", bus.clone());
    let host = PairedWslHost::new(bus.clone(), wsl_distro.clone());
    let win_dirs = ServerDirs::new("wsl-sup-lazy-win");

    // 1. Initial pairing while WSL2 is running, then stop both to test fresh lazy startup.
    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(Arc::new(host.clone()))),
    )
    .await
    .expect("spawn Windows Server");
    let win_client = win_dirs.connect_client().await;
    let _wsl_port = pair_windows_to_wsl(&win_server, &win_client, &wsl_distro).await;
    drop(win_client);
    win_server
        .shutdown()
        .await
        .expect("stop initial Windows Server");
    wsl_distro.stop_server().await;
    host.set_running_distros(Vec::new());
    assert_eq!(host.spawn_count(), 0);

    // 2. Restart Windows Server with persisted `wsl-distros.json`: must NOT eagerly boot WSL2!
    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(Arc::new(host.clone()))),
    )
    .await
    .expect("restart Windows Server");
    assert_eq!(
        win_server.wsl_supervisor().wake_state(DISTRO_NAME),
        Some(WslWakeState::Dormant)
    );
    assert_eq!(
        host.spawn_count(),
        0,
        "Windows Server startup must never eagerly boot WSL2"
    );
    assert!(!wsl_distro.is_running().await);

    // 3. First Client catalog subscription (Everywhere / Remote SSE) wakes WSL2 lazily.
    let win_client = win_dirs.connect_client().await;
    let mut catalog = win_client
        .for_origin(Origin::Remote(DISTRO_NAME.to_owned()))
        .subscribe_catalog();
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match catalog.next().await.expect("catalog stream stays open") {
                ManagedEvent::SessionCatalogReconciled(_) => break,
                _ => continue,
            }
        }
    })
    .await
    .expect("catalog SSE receives initial snapshot after lazy wake");
    assert_eq!(host.spawn_count(), 1);
    assert_eq!(
        win_server.wsl_supervisor().wake_state(DISTRO_NAME),
        Some(WslWakeState::Running)
    );

    // 4. Simulate `wsl --shutdown` -> abrupt exit, VmId cleared, ExternallyStopped.
    host.simulate_wsl_shutdown(Some(vm2)).await;
    wait_for_wake_state(&win_server, DISTRO_NAME, WslWakeState::ExternallyStopped).await;

    // Background SSE retries must report `WslDistroStopped` and NEVER spawn wsl.exe.
    let mut saw_stopped_recovery = 0usize;
    timeout(PROGRESS_DEADLINE, async {
        while saw_stopped_recovery < 2 {
            if let Some(ManagedEvent::Recovering(status)) = catalog.next().await
                && status.unreachable
                    == Some(UnreachableReason::WslDistroStopped {
                        distro: DISTRO_NAME.to_owned(),
                    })
            {
                saw_stopped_recovery += 1;
            }
        }
    })
    .await
    .expect("SSE reports WslDistroStopped across background retries");
    assert_eq!(
        host.spawn_count(),
        1,
        "background SSE retries must not reboot WSL2 after wsl --shutdown"
    );

    // Passive health probe (no `?wake=true`) also suppresses wake and returns WslDistroStopped.
    let passive = win_client
        .probe_remote(DISTRO_NAME)
        .await
        .expect("passive remote probe");
    assert_eq!(passive.status, RemoteStatus::Unavailable);
    assert_eq!(
        passive.unreachable,
        Some(UnreachableReason::WslDistroStopped {
            distro: DISTRO_NAME.to_owned()
        })
    );
    assert_eq!(host.spawn_count(), 1);

    // 5. Explicit "Try again" (`?wake=true`) wakes WSL2 on vm2 and SSE recovers!
    let woken = win_client
        .probe_remote_with_wake(DISTRO_NAME, true)
        .await
        .expect("explicit wake probe");
    assert_eq!(woken.status, RemoteStatus::Available);
    assert_eq!(host.spawn_count(), 2);
    assert_eq!(
        win_server.wsl_supervisor().wake_state(DISTRO_NAME),
        Some(WslWakeState::Running)
    );
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if matches!(catalog.next().await, Some(ManagedEvent::RemoteRecovered)) {
                break;
            }
        }
    })
    .await
    .expect("SSE catalog stream recovers after explicit wake");

    drop(catalog);

    // Manage the stopped distribution from the ordinary paired-machine routes.
    host.simulate_wsl_shutdown(None).await;
    wait_for_wake_state(&win_server, DISTRO_NAME, WslWakeState::ExternallyStopped).await;
    let pin = win_client.list_remotes().await.unwrap()[0]
        .fingerprint
        .clone();
    win_client
        .rename_remote(DISTRO_NAME, "build")
        .await
        .unwrap();
    assert_eq!(
        win_server
            .wsl_supervisor()
            .records()
            .by_distro(DISTRO_NAME)
            .unwrap()
            .remote_name,
        "build"
    );
    let removal = win_client
        .administration()
        .remove_reviewed_remote("build", &pin)
        .await
        .unwrap();
    assert!(!removal.acknowledged);
    assert!(
        win_server
            .wsl_supervisor()
            .records()
            .by_distro(DISTRO_NAME)
            .is_none()
    );
    assert!(win_client.list_remotes().await.unwrap().is_empty());
    assert_eq!(host.spawn_count(), 2, "management must not wake WSL");
    drop(win_client);
    win_server
        .shutdown()
        .await
        .expect("shut down Windows Server");
    wsl_distro.stop_server().await;
}

/// Verifies `Manual stop` releases the anchor and suppresses passive + targeted
/// demands (`WslServerStopped`), and starting the WSL2 Server manually inside
/// WSL causes the zero-wake watcher to automatically re-anchor `__wsl-keep`.
#[tokio::test]
async fn manual_stop_suppresses_demands_and_auto_reanchors_after_manual_wsl_restart() {
    let vm1 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);
    let wsl_distro = SimulatedWslDistro::new("wsl-sup-manual-distro", bus.clone());
    let host = PairedWslHost::new(bus.clone(), wsl_distro.clone());
    let win_dirs = ServerDirs::new("wsl-sup-manual-win");

    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(Arc::new(host.clone()))),
    )
    .await
    .expect("spawn Windows Server");
    let win_client = win_dirs.connect_client().await;
    let _wsl_port = pair_windows_to_wsl(&win_server, &win_client, &wsl_distro).await;

    // Wake to Running.
    assert_eq!(
        win_client
            .probe_remote(DISTRO_NAME)
            .await
            .expect("wake from Dormant")
            .status,
        RemoteStatus::Available
    );
    assert_eq!(host.spawn_count(), 1);

    // Simulate `Manual stop` inside WSL2 (`shaman server stop`).
    host.simulate_manual_stop().await;
    wait_for_wake_state(&win_server, DISTRO_NAME, WslWakeState::ManuallyStopped).await;

    // Passive probe returns WslServerStopped without waking.
    let passive = win_client
        .probe_remote(DISTRO_NAME)
        .await
        .expect("passive probe after Manual stop");
    assert_eq!(passive.status, RemoteStatus::Unavailable);
    assert_eq!(
        passive.unreachable,
        Some(UnreachableReason::WslServerStopped {
            distro: DISTRO_NAME.to_owned()
        })
    );
    // Targeted request (a Landing move -> list_workspaces) is ALSO suppressed
    // on ManuallyStopped.
    let targeted = win_client
        .for_origin(Origin::Remote(DISTRO_NAME.to_owned()))
        .list_workspaces()
        .await;
    assert!(
        targeted.is_err(),
        "targeted request must not override Manual stop"
    );
    assert_eq!(host.spawn_count(), 1);

    // User manually restarts `shaman` inside WSL2 (distro is running and answers over AF_HYPERV).
    let _ = wsl_distro.ensure_started().await;
    host.set_running_distros(vec![DISTRO_NAME.to_owned()]);

    // Zero-wake watcher detects it answering and automatically re-attaches `__wsl-keep`.
    wait_for_wake_state(&win_server, DISTRO_NAME, WslWakeState::Running).await;
    assert_eq!(
        host.spawn_count(),
        2,
        "watcher must re-attach __wsl-keep when manually restarted WSL2 Server answers"
    );

    drop(win_client);
    win_server
        .shutdown()
        .await
        .expect("shut down Windows Server");
    wsl_distro.stop_server().await;
}

/// Verifies zero-wake `VmId` watcher never wakes a stopped VM (`--list --running
/// --quiet` empty) and automatically re-binds Windows's `AF_HYPERV` host
/// listener when WSL2 boots with a new `VmId` so pair-back (`WSL2 -> Windows`)
/// self-heals.
#[tokio::test]
async fn zero_wake_vm_id_watcher_rebinds_windows_host_listener_on_vm_id_rotation() {
    let vm1 = VmId(Uuid::new_v4());
    let vm2 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);
    let wsl_distro = SimulatedWslDistro::new("wsl-sup-vmid-distro", bus.clone());
    let host = PairedWslHost::new(bus.clone(), wsl_distro.clone());
    let win_dirs = ServerDirs::new("wsl-sup-vmid-win");

    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(Arc::new(host.clone()))),
    )
    .await
    .expect("spawn Windows Server");
    let win_client = win_dirs.connect_client().await;
    let _wsl_port = pair_windows_to_wsl(&win_server, &win_client, &wsl_distro).await;
    let _win_port = pair_wsl_back_to_windows(&win_server, &win_client, &wsl_distro).await;

    // Wake to Running and verify pair-back works over vm1.
    assert_eq!(
        win_client.probe_remote(DISTRO_NAME).await.unwrap().status,
        RemoteStatus::Available
    );
    let wsl_client = wsl_distro.connect_client().await;
    assert_eq!(
        wsl_client.probe_remote("windows").await.unwrap().status,
        RemoteStatus::Available
    );
    drop(wsl_client);

    // Simulate `wsl --shutdown` leaving the VM completely stopped (`vm_id == None`, empty running list).
    host.simulate_wsl_shutdown(None).await;
    wait_for_wake_state(&win_server, DISTRO_NAME, WslWakeState::ExternallyStopped).await;

    let vm_id_queries_before = host.query_vm_id_count();
    let spawns_before = host.spawn_count();
    let polls_before = host.list_running_count();
    // Wait several watcher ticks while VM is stopped: must poll `--list --running --quiet`
    // and NEVER call `query_vm_id` or `spawn_anchor`.
    timeout(PROGRESS_DEADLINE, async {
        while host.list_running_count() < polls_before + 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("zero-wake watcher ticks while VM is stopped");
    assert_eq!(
        host.query_vm_id_count(),
        vm_id_queries_before,
        "empty running list must never query wslinfo --vm-id"
    );
    assert_eq!(
        host.spawn_count(),
        spawns_before,
        "empty running list must never wake a stopped VM"
    );

    // User boots WSL2 externally with a rotated VmId `vm2`.
    bus.rotate_vm_id(Some(vm2));
    let _ = wsl_distro.ensure_started().await;
    host.set_running_distros(vec![DISTRO_NAME.to_owned()]);

    // Watcher automatically discovers `vm2`, re-binds Windows's AF_HYPERV host
    // listener, and re-anchors the running WSL2 Server -> pair-back succeeds on `vm2`!
    let wsl_client = wsl_distro.connect_client().await;
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Ok(health) = wsl_client.probe_remote("windows").await
                && health.status == RemoteStatus::Available
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("WSL2 -> Windows pair-back self-heals after VmId rotation");
    wait_for_wake_state(&win_server, DISTRO_NAME, WslWakeState::Running).await;

    drop(wsl_client);
    drop(win_client);
    win_server
        .shutdown()
        .await
        .expect("shut down Windows Server");
    wsl_distro.stop_server().await;
}

/// Verifies non-destructive Windows Server restart (drops only anchor, never
/// sends `Manual stop` into WSL2) AND non-destructive Remote removal (withdraws
/// Peer record, drops anchor, clears `wsl-distros.json`, while preserving the
/// WSL2 Server, its Sessions/DB, identity key, listener state, and reverse
/// `WSL2 -> Windows` Pairing).
#[tokio::test]
async fn non_destructive_windows_restart_and_remote_removal() {
    let vm1 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);
    let wsl_distro = SimulatedWslDistro::new("wsl-sup-nondest-distro", bus.clone());
    let host = PairedWslHost::new(bus.clone(), wsl_distro.clone());
    let win_dirs = ServerDirs::new("wsl-sup-nondest-win");

    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(Arc::new(host.clone()))),
    )
    .await
    .expect("spawn Windows Server");
    let win_client = win_dirs.connect_client().await;
    let _wsl_port = pair_windows_to_wsl(&win_server, &win_client, &wsl_distro).await;
    let _win_port = pair_wsl_back_to_windows(&win_server, &win_client, &wsl_distro).await;

    // Wake to Running.
    assert_eq!(
        win_client.probe_remote(DISTRO_NAME).await.unwrap().status,
        RemoteStatus::Available
    );
    assert_eq!(host.active_anchor_count(), 1);

    // Record WSL2's identity fingerprint and verify reverse pairing before Windows restart.
    let wsl_client = wsl_distro.connect_client().await;
    let wsl_peers_before = wsl_client.list_peers().await.expect("list WSL2 peers");
    assert_eq!(wsl_peers_before.len(), 1);
    let wsl_remotes_before = wsl_client.list_remotes().await.expect("list WSL2 remotes");
    assert_eq!(wsl_remotes_before.len(), 1);
    assert_eq!(wsl_remotes_before[0].name, "windows");

    // Part A: Windows Server shutdown/restart drops ONLY the anchor & Job Object.
    drop(win_client);
    win_server.shutdown().await.expect("stop Windows Server");
    assert_eq!(host.active_anchor_count(), 0);
    assert!(host.release_all_count() >= 1);
    assert!(
        wsl_distro.is_running().await,
        "Windows stop must never stop or send Manual stop into WSL2"
    );
    assert!(
        win_dirs
            .channel_data_dir()
            .join("wsl-distros.json")
            .exists(),
        "Windows restart must preserve wsl-distros.json"
    );

    // Start fresh Windows Server on the same dirs and re-anchor lazily.
    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(Arc::new(host.clone()))),
    )
    .await
    .expect("restart Windows Server");
    assert_eq!(
        win_server.wsl_supervisor().wake_state(DISTRO_NAME),
        Some(WslWakeState::Dormant)
    );
    let win_client = win_dirs.connect_client().await;
    assert_eq!(
        win_client.probe_remote(DISTRO_NAME).await.unwrap().status,
        RemoteStatus::Available
    );
    assert_eq!(host.active_anchor_count(), 1);

    // Part B: Non-destructive Remote removal on Windows (`DELETE /v1/pairing/remotes/{name}`).
    let removal = win_client
        .remove_remote(DISTRO_NAME)
        .await
        .expect("remove WSL Remote on Windows");
    assert!(
        removal.acknowledged,
        "reachable WSL2 Server should acknowledge Peer withdrawal"
    );
    assert!(win_client.list_remotes().await.unwrap().is_empty());
    assert!(
        win_server
            .wsl_supervisor()
            .records()
            .by_distro(DISTRO_NAME)
            .is_none(),
        "Windows channel-local WSL distro record must be deleted on removal"
    );
    assert_eq!(
        host.active_anchor_count(),
        0,
        "Windows anchor must be terminated on Remote removal"
    );

    // Inside WSL2: Server is STILL running, Windows's Peer record was withdrawn,
    // WSL serving state is intact, AND the reverse `WSL2 -> Windows` Pairing still works!
    assert!(wsl_distro.is_running().await);
    assert!(
        wsl_client.list_peers().await.unwrap().is_empty(),
        "WSL2 should have withdrawn Windows's Peer record"
    );
    let wsl_remotes_after = wsl_client.list_remotes().await.unwrap();
    assert_eq!(
        wsl_remotes_after.len(),
        1,
        "reverse WSL2 -> Windows Pairing must be preserved on non-destructive removal"
    );
    assert_eq!(wsl_remotes_after[0].name, "windows");
    assert_eq!(
        wsl_client.probe_remote("windows").await.unwrap().status,
        RemoteStatus::Available,
        "reverse WSL2 -> Windows Pairing must still answer over AF_VSOCK"
    );
    assert!(
        wsl_distro
            .dirs
            .channel_data_dir()
            .join("wsl-serving.json")
            .exists(),
        "WSL2 listener state must be preserved"
    );

    drop(wsl_client);
    drop(win_client);
    win_server
        .shutdown()
        .await
        .expect("shut down Windows Server");
    wsl_distro.stop_server().await;
}

/// Verifies recreated-distro key-mismatch refusal: if a WSL2 distro is
/// recreated under the same name with a fresh identity key, Windows fails
/// fast at the WSL wake boundary with ADR-0104 key-mismatch guidance
/// (`KeyMismatch` / `PairingAuthenticationFailed`) without waiting out
/// `wake_timeout`, without falsely marking the paired Remote `Revoked`, and
/// without silently trusting the rotated key or auto-deleting the Pairing.
#[tokio::test]
async fn recreated_distro_key_mismatch_refuses_without_auto_trust() {
    let vm1 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);
    let distro_v1 = SimulatedWslDistro::new("wsl-sup-recreate-v1", bus.clone());
    let host = PairedWslHost::new(bus.clone(), distro_v1.clone());
    let win_dirs = ServerDirs::new("wsl-sup-recreate-win");

    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(Arc::new(host.clone()))),
    )
    .await
    .expect("spawn Windows Server");
    let win_client = win_dirs.connect_client().await;
    let wsl_port = pair_windows_to_wsl(&win_server, &win_client, &distro_v1).await;

    // Wake once and confirm pairing works against distro_v1's identity key K1.
    assert_eq!(
        win_client.probe_remote(DISTRO_NAME).await.unwrap().status,
        RemoteStatus::Available
    );

    // Simulate distro unregistered + freshly recreated under the SAME name & vsock
    // port with a brand-new Server identity key K2!
    host.simulate_wsl_shutdown(Some(vm1)).await;
    wait_for_wake_state(&win_server, DISTRO_NAME, WslWakeState::ExternallyStopped).await;
    host.set_auto_start_on_spawn(false);

    let distro_v2_dirs = ServerDirs::new("wsl-sup-recreate-v2");
    // Pin the exact same vsock port on distro_v2 so Windows dials distro_v2's TLS listener.
    let v2_data = distro_v2_dirs.channel_data_dir();
    std::fs::create_dir_all(&v2_data).expect("create v2 data dir");
    std::fs::write(
        v2_data.join("wsl-serving.json"),
        serde_json::json!({ "enabled": true, "port": wsl_port }).to_string(),
    )
    .expect("seed v2 wsl-serving.json with same port");
    let distro_v2 = server::spawn_with_timings(
        distro_v2_dirs.config(),
        fast_server_timings(bus.wsl_transport(), None),
    )
    .await
    .expect("spawn recreated distro_v2 Server with fresh identity key");
    let v2_client = distro_v2_dirs.connect_client().await;
    v2_client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .expect("keep v2 TCP listener off");
    v2_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("enable v2 Serving");
    assert_eq!(distro_v2.wsl_way(), Some(Way::Wsl { port: wsl_port }));

    // Explicit wake attempt against recreated distro_v2 must fail fast (well
    // under the 5 s wake_timeout) without auto-trusting K2 and without marking
    // the paired Remote `Revoked`.
    let started = std::time::Instant::now();
    let health = win_client
        .probe_remote_with_wake(DISTRO_NAME, true)
        .await
        .expect("probe against recreated distro");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "key mismatch must fail fast instead of waiting out wake_timeout (took {elapsed:?})"
    );
    assert_eq!(health.status, RemoteStatus::Unavailable);
    assert_eq!(
        win_client.list_remotes().await.unwrap()[0].status,
        RemoteStatus::Unavailable,
        "a wrong pin must keep the paired Remote Unavailable, never Revoked"
    );
    assert!(
        win_server
            .wsl_supervisor()
            .key_mismatch(DISTRO_NAME)
            .is_some_and(|detail| detail.contains("different identity key")),
        "WSL supervisor must record KeyMismatch guidance immediately"
    );

    // Direct WSL wake boundary fails fast with key_mismatch + ADR-0104 guidance
    // (non-revoked `PairingConnectionFailed`), and proxied requests also return
    // `PairingConnectionFailed` with the guidance rather than `PairingAuthenticationFailed`.
    let wake_err = win_server
        .wsl_supervisor()
        .ensure_remote_ready(DISTRO_NAME, shaman::wsl::WakeDemand::ExplicitUser)
        .await
        .expect_err("wake against recreated distro fails with key mismatch");
    assert!(wake_err.key_mismatch);
    assert_eq!(wake_err.code, SessionErrorCode::PairingConnectionFailed);
    assert!(wake_err.message.contains("different identity key"));

    let proxy_err = win_client
        .for_origin(Origin::Remote(DISTRO_NAME.to_owned()))
        .list_workspaces()
        .await
        .expect_err("proxied request against recreated distro must fail without auto-trusting K2");
    let session_err = proxy_err
        .downcast_ref::<shaman::protocol::SessionError>()
        .unwrap_or_else(|| panic!("expected SessionError from proxy_remote, got {proxy_err:#}"));
    assert_eq!(
        session_err.code,
        SessionErrorCode::PairingConnectionFailed,
        "key mismatch on proxy_remote must not surface as PairingAuthenticationFailed/Revoked"
    );
    assert!(
        session_err.message.contains("different identity key")
            && session_err.message.contains("Remove the remote"),
        "proxy_remote must preserve ADR-0104 key-mismatch guidance, got: {}",
        session_err.message
    );

    // Pairing and channel-local distro record remain intact (never auto-deleted).
    assert_eq!(win_client.list_remotes().await.unwrap().len(), 1);
    assert!(
        win_server
            .wsl_supervisor()
            .records()
            .by_distro(DISTRO_NAME)
            .is_some()
    );

    drop(v2_client);
    distro_v2.shutdown().await.expect("shut down distro_v2");
    drop(win_client);
    win_server
        .shutdown()
        .await
        .expect("shut down Windows Server");
}

/// Real-process `WslHost` launching the real `shaman __wsl-keep` binary as the
/// keepalive anchor so we verify real `ShutdownReason::Replacement` survival
/// and real `Manual stop` anchor release through `WslSupervisor`.
struct RealWslKeepHost {
    servers: Arc<DetachedServers>,
    home: PathBuf,
    channel: String,
    vm_id: VmId,
    spawn_count: Arc<AtomicUsize>,
}

struct RealChildAnchor {
    kill_tx: StdMutex<Option<oneshot::Sender<()>>>,
    terminated: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl WslAnchor for RealChildAnchor {
    async fn kill(&self) {
        self.terminated.store(true, Ordering::Release);
        if let Some(tx) = self.kill_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
    }
}

#[async_trait::async_trait]
impl WslHost for RealWslKeepHost {
    fn is_supported(&self) -> bool {
        true
    }

    async fn host_status(&self) -> WslHostStatus {
        WslHostStatus::Ready {
            wsl_version: Some("2.3.26.0".to_owned()),
        }
    }

    async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError> {
        Ok(vec![WslDistroInfo {
            name: DISTRO_NAME.to_owned(),
            state: WslDistroRunState::Running,
            version: 2,
            is_default: true,
        }])
    }

    async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError> {
        Ok(vec![DISTRO_NAME.to_owned()])
    }

    async fn query_vm_id(&self, _running_distro: &str) -> Result<VmId, WslHostError> {
        Ok(self.vm_id)
    }

    async fn run_command(&self, _command: WslCommand) -> Result<WslCommandOutput, WslHostError> {
        Ok(WslCommandOutput {
            exit_code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }

    async fn spawn_anchor(
        &self,
        _distro: &str,
        linux_executable: &str,
        _channel: &str,
    ) -> Result<SpawnedWslAnchor, WslHostError> {
        self.spawn_count.fetch_add(1, Ordering::AcqRel);
        let mut cmd: Command = crate::support::detached_servers::isolated_command(
            Path::new(linux_executable),
            &self.home,
        );
        cmd.env("SHAMAN_STATE_DIR", self.servers.state_dir())
            .env("SHAMAN_DATA_DIR", self.servers.state_dir())
            .env("SHAMAN_CONFIG_DIR", self.servers.state_dir())
            .env("SHAMAN_CHANNEL", &self.channel)
            .env("SHAMAN_IDENTITY_STORE", "file");
        for (key, value) in self.servers.isolated_environment() {
            cmd.env(key, value);
        }
        cmd.arg(WSL_KEEP_COMMAND)
            .arg("--look-interval-ms")
            .arg("20")
            .arg("--max-launch-backoff-ms")
            .arg("100")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| WslHostError::CommandFailed(format!("spawn __wsl-keep: {e}")))?;

        let terminated = Arc::new(AtomicBool::new(false));
        let (kill_tx, mut kill_rx) = oneshot::channel();
        let (exit_tx, exit_rx) = oneshot::channel();
        let terminated_monitor = terminated.clone();
        tokio::spawn(async move {
            let exit = tokio::select! {
                _ = &mut kill_rx => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    WslAnchorExit::TerminatedBySupervisor
                }
                status = child.wait() => {
                    if terminated_monitor.load(Ordering::Acquire) {
                        WslAnchorExit::TerminatedBySupervisor
                    } else {
                        match status {
                            Ok(status)
                                if status.code() == Some(i32::from(WSL_KEEP_MANUAL_STOP_EXIT_CODE)) =>
                            {
                                WslAnchorExit::ManualStop
                            }
                            Ok(status) => WslAnchorExit::Abrupt {
                                exit_code: status.code(),
                                detail: None,
                            },
                            Err(error) => WslAnchorExit::Abrupt {
                                exit_code: None,
                                detail: Some(error.to_string()),
                            },
                        }
                    }
                }
            };
            let _ = exit_tx.send(exit);
        });

        Ok(SpawnedWslAnchor {
            handle: Box::new(RealChildAnchor {
                kill_tx: StdMutex::new(Some(kill_tx)),
                terminated,
            }),
            exited: exit_rx,
        })
    }
}

/// Bridge that checks readiness by probing the real detached Server managed by
/// `shaman __wsl-keep` via its `runtime.json` `/health` endpoint.
struct ManagedDetachedBridge {
    state_dir: PathBuf,
    channel: String,
    vm_id: StdMutex<Option<VmId>>,
}

#[async_trait::async_trait]
impl shaman::wsl::WslServingBridge for ManagedDetachedBridge {
    fn wsl_serving_enabled(&self) -> bool {
        false
    }

    fn current_vm_id(&self) -> Option<VmId> {
        *self.vm_id.lock().unwrap()
    }

    async fn rebind_wsl_vm_id(&self, vm_id: Option<VmId>) -> anyhow::Result<()> {
        *self.vm_id.lock().unwrap() = vm_id;
        Ok(())
    }

    async fn probe_remote_direct(
        &self,
        _remote_name: &str,
    ) -> std::result::Result<shaman_pairing::RemoteProbe, shaman_pairing::PairingFailure> {
        let runtime_path = self.state_dir.join(&self.channel).join("runtime.json");
        let ready = if let Ok(bytes) = std::fs::read(&runtime_path)
            && let Ok(descriptor) = serde_json::from_slice::<RuntimeDescriptor>(&bytes)
        {
            crate::support::loopback_client()
                .get(format!("{}/health", descriptor.base_url))
                .bearer_auth(&descriptor.token)
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
        } else {
            false
        };
        Ok(shaman_pairing::RemoteProbe::answered(
            shaman::protocol::RemoteHealth {
                protocol_version: ready.then_some(shaman::protocol::PROTOCOL_VERSION),
                status: if ready {
                    RemoteStatus::Available
                } else {
                    RemoteStatus::Unavailable
                },
                unreachable: None,
                wrong_pin: false,
                host: None,
            },
        ))
    }
}

/// Verifies through a real `shaman __wsl-keep` subprocess + real `WslSupervisor`
/// that:
/// 1. Lazy wake launches `shaman __wsl-keep` and starts a real detached Server.
/// 2. Simulated `ShutdownReason::Replacement` (`ask_replacement_stop`) keeps the
///    `__wsl-keep` anchor alive (`WslSupervisor` remains `Running`).
/// 3. `Manual stop` (`stop_server`) causes `__wsl-keep` to exit with
///    `WSL_KEEP_MANUAL_STOP_EXIT_CODE` and transitions `WslSupervisor` to
///    `ManuallyStopped`.
#[tokio::test]
async fn real_wsl_keep_survives_replacement_and_releases_anchor_on_manual_stop() {
    let channel = format!("wsl-sup-keep-{}", Uuid::new_v4().simple());
    let home = tempfile::tempdir().expect("create isolated home");
    let data_dir = tempfile::tempdir().expect("create supervisor data dir");
    let servers = Arc::new(DetachedServers::new());
    let vm1 = VmId(Uuid::new_v4());
    let spawn_count = Arc::new(AtomicUsize::new(0));

    let host = Arc::new(RealWslKeepHost {
        servers: servers.clone(),
        home: home.path().to_path_buf(),
        channel: channel.clone(),
        vm_id: vm1,
        spawn_count: spawn_count.clone(),
    });
    let bridge = Arc::new(ManagedDetachedBridge {
        state_dir: servers.state_dir().to_path_buf(),
        channel: channel.clone(),
        vm_id: StdMutex::new(None),
    });

    let supervisor = shaman::wsl::WslSupervisor::new(
        &channel,
        data_dir.path(),
        host,
        bridge,
        WslSupervisorTimings {
            watcher_poll_interval: Duration::from_millis(25),
            wake_timeout: PROGRESS_DEADLINE,
            wake_poll_interval: Duration::from_millis(25),
            probe_timeout: Duration::from_millis(500),
        },
    )
    .expect("create WslSupervisor");
    supervisor
        .register_distro(
            WslDistroRecord {
                distro: DISTRO_NAME.to_owned(),
                remote_name: DISTRO_NAME.to_owned(),
                vsock_port: 0x5348_0042,
                linux_executable: env!("CARGO_BIN_EXE_shaman").to_owned(),
            },
            WslWakeState::Dormant,
        )
        .expect("register distro");

    // 1. Lazy wake launches real `shaman __wsl-keep` which starts a real detached Server.
    supervisor
        .ensure_remote_ready(DISTRO_NAME, shaman::wsl::WakeDemand::Passive)
        .await
        .unwrap_or_else(|e| panic!("lazy wake failed: {:?}: {}", e.code, e.message));
    assert_eq!(
        supervisor.wake_state(DISTRO_NAME),
        Some(WslWakeState::Running)
    );
    assert_eq!(spawn_count.load(Ordering::Acquire), 1);

    let runtime_path = servers.state_dir().join(&channel).join("runtime.json");
    let first: RuntimeDescriptor =
        serde_json::from_slice(&std::fs::read(&runtime_path).expect("read runtime.json"))
            .expect("decode runtime.json");

    // 2. Simulate `shaman update` replacement handover (`ShutdownReason::Replacement`):
    //    `__wsl-keep` must SURVIVE without exiting or transitioning to ManuallyStopped!
    let client_cfg = ManagedClientConfig::new(servers.state_dir(), &channel)
        .expect("configure client")
        .with_server_executable(PathBuf::from(env!("CARGO_BIN_EXE_shaman")));
    ask_replacement_stop(&client_cfg, first.instance_id)
        .await
        .expect("request replacement stop");

    // Wait for `__wsl-keep` to detect the free election lock and launch a replacement Server
    // while keeping the exact same anchor alive (`spawn_count` stays 1, state stays `Running`).
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Ok(bytes) = std::fs::read(&runtime_path)
                && let Ok(desc) = serde_json::from_slice::<RuntimeDescriptor>(&bytes)
                && desc.instance_id != first.instance_id
                && crate::support::loopback_client()
                    .get(format!("{}/health", desc.base_url))
                    .bearer_auth(&desc.token)
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("replacement server becomes ready under surviving __wsl-keep anchor");
    assert_eq!(
        supervisor.wake_state(DISTRO_NAME),
        Some(WslWakeState::Running),
        "__wsl-keep anchor must survive ShutdownReason::Replacement"
    );
    assert_eq!(spawn_count.load(Ordering::Acquire), 1);

    // 3. Real `Manual stop` (`stop_server`) releases the `__wsl-keep` anchor with
    //    `WSL_KEEP_MANUAL_STOP_EXIT_CODE` -> supervisor transitions to `ManuallyStopped`!
    stop_server(&client_cfg)
        .await
        .expect("send Manual stop to WSL2 Server");
    timeout(PROGRESS_DEADLINE, async {
        while supervisor.wake_state(DISTRO_NAME) != Some(WslWakeState::ManuallyStopped) {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("WslSupervisor transitions to ManuallyStopped on real __wsl-keep exit");

    // Passive demand is suppressed with WslServerStopped.
    let err = supervisor
        .ensure_remote_ready(DISTRO_NAME, shaman::wsl::WakeDemand::Passive)
        .await
        .expect_err("Passive demand suppressed after Manual stop");
    assert_eq!(err.code, SessionErrorCode::PairingConnectionFailed);
    assert_eq!(
        err.unreachable,
        Some(UnreachableReason::WslServerStopped {
            distro: DISTRO_NAME.to_owned()
        })
    );

    supervisor.shutdown().await;
}

/// Verifies the zero-wake `VmId` watcher honors global `serving.enabled`:
/// turning Serving off stops watcher polling for Windows's host listener even
/// though `wsl-serving.json` remains `enabled: true`, and turning Serving back
/// on resumes polling immediately.
#[tokio::test]
async fn watcher_stops_polling_when_global_serving_is_off() {
    let vm1 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);
    let wsl_distro = SimulatedWslDistro::new("wsl-sup-serving-off-distro", bus.clone());
    let host = PairedWslHost::new(bus.clone(), wsl_distro.clone());
    let win_dirs = ServerDirs::new("wsl-sup-serving-off-win");

    let win_server = server::spawn_with_timings(
        win_dirs.config(),
        fast_server_timings(bus.windows_transport(), Some(Arc::new(host.clone()))),
    )
    .await
    .expect("spawn Windows Server");
    let win_client = win_dirs.connect_client().await;

    // Enable host-only WSL serving (`wsl-serving.json` enabled + `serving.enabled = true`).
    win_client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .expect("keep Windows TCP listener off");
    win_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("turn global Serving on");
    let _port = win_server
        .enable_wsl_serving(WslPortScope::WindowsHost {
            channel: "wsl-sup-serving-off-win",
        })
        .await
        .expect("enable Windows host-only WSL serving");

    // Watcher polls while global Serving is ON and no anchor is active.
    let polls_initial = host.list_running_count();
    timeout(PROGRESS_DEADLINE, async {
        while host.list_running_count() < polls_initial + 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("watcher polls when global Serving and WSL serving are both on");

    // Turn global Serving OFF while `wsl-serving.json` remains `enabled: true`.
    win_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(false) })
        .await
        .expect("turn global Serving off");
    // Allow any in-flight tick to settle, then assert polling stops.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let polls_when_off = host.list_running_count();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        host.list_running_count(),
        polls_when_off,
        "watcher must stop polling once global serving.enabled is turned off"
    );

    // Turning global Serving back ON wakes the watcher immediately.
    win_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("turn global Serving back on");
    timeout(PROGRESS_DEADLINE, async {
        while host.list_running_count() <= polls_when_off {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("watcher resumes polling once global Serving is turned back on");

    drop(win_client);
    win_server
        .shutdown()
        .await
        .expect("shut down Windows Server");
}

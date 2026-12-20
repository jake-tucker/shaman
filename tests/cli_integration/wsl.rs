//! Cross-platform CLI integration tests for `shaman wsl` (#1039):
//! - Cross-platform `--help` gating (`wsl` hidden on macOS/Linux, shown on Windows)
//!   and non-Windows immediate exit `1` with `shaman wsl is only available on Windows`
//! - `shaman wsl list` (never wakes stopped distros, plain & `--json`)
//! - `shaman wsl setup` defaulting to `*` distro (plus WSL1 / no-distro refusal),
//!   `--no-pair-back` + independent `pair-back`, `--json` stdout vs. stderr separation
//! - Conditional WSL-only `--allow-software-identity`: omitted refusal with shared
//!   `shaman-client-model` risk copy + exact re-run command, conditional apply on
//!   `FallbackEligible`, clean no-op on already-keyed/debug distros, `system`
//!   non-downgrade, and separate Windows-host failure
//! - Dev-channel `--binary` (in-place Linux path) and `--install-release` (signed
//!   mock release server into channel-scoped bin dir)
//! - `shaman wsl status`, `start`, `update` (`--yes` gating + JSON + `ManualGuidance`
//!   + stopped distro without `--yes`), and non-destructive `remove`

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    extract::Path as AxumPath,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, head},
};
use flate2::{Compression, write::GzEncoder};
use ring::digest;
use shaman::{
    cli::{self, SoftwareTier, WslCommand, WslSetupArguments},
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        EnableWslServingRequest, HardwareProbeOutcome, HardwareProbeStatus, IdentityBacking,
        IdentityBlastRadius, IdentityStatus, InviteOfferAnswer, InviteRelays, OfferInviteRequest,
        RedeemInviteRequest, SoftwareFallbackTier, update::UpdateEligibility, wsl::WslHostState,
    },
    server::{self, RunningServer, ServerConfig, ServerTimings},
    updater::{ReleaseSource, UpdaterAccess},
    wsl::{
        SpawnedWslAnchor, WslAnchor, WslAnchorExit, WslCommand as HostWslCommand, WslCommandOutput,
        WslDistroInfo, WslDistroRunState, WslHost, WslHostError, WslHostStatus,
        WslSupervisorTimings,
    },
    wsl_helpers::{
        BUILD_INFO_COMMAND, BuildInfo, DEFAULT_WINDOWS_REMOTE_NAME, WSL_ENABLE_SERVING_COMMAND,
        WSL_REDEEM_COMMAND, WslEnableServingInput, WslEnableServingOutput, WslRedeemInput,
    },
};
use shaman_client_model::identity_copy::{FILE_RISK, WSL_FILE_RISK};
use shaman_pairing::{VmId, WslTransport, wsl::testing::VirtualWslBus};
use shaman_release_manifest::{
    ArchiveKind, Artifact, Artifacts, FileRef, MANIFEST_FILE, Manifest, PRODUCT,
    RELEASE_NOTES_FILE, RelativeFilename, SIGNATURES_FILE, Sha256, SigningKey, TrustedKey, Version,
    sign_manifest, to_document,
};
use tokio::{
    sync::{Mutex as AsyncMutex, oneshot},
    time::{Duration, timeout},
};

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

    fn client_config(&self) -> ManagedClientConfig {
        ManagedClientConfig::new(self.state_dir.path(), &self.channel)
            .expect("configure Client")
            .with_data_dir(self.data_dir.path())
            .with_recovery_backoff(Duration::from_millis(15), Duration::from_millis(30))
    }

    async fn connect_client(&self) -> ManagedClient {
        ManagedClient::connect(self.client_config())
            .await
            .expect("attach Client")
    }
}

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

/// Configurable fake `WslHost` backed by a real second Shaman server over
/// `VirtualWslBus`, supporting every CLI test scenario without touching real
/// `wsl.exe` or the network.
struct CliFakeWslHost {
    distro_server: Arc<RealSimulatedWslDistro>,
    vm_id: VmId,
    distros: StdMutex<Vec<WslDistroInfo>>,
    /// Executable paths considered present & executable in the distro.
    installed_exes: StdMutex<HashMap<String, BuildInfo>>,
    /// Optional custom `IdentityStatus` returned by `server identity status --json --probe`
    /// instead of querying the debug simulated server.
    wsl_identity_override: StdMutex<Option<IdentityStatus>>,
    /// Records every `allow-software <tier>` call made inside WSL2.
    allow_software_calls: StdMutex<Vec<String>>,
    /// Records every `update --yes --json` call made inside WSL2.
    update_calls: AtomicUsize,
    /// Records how many times any distro-waking command (`run_command` / `spawn_anchor`) ran.
    wake_calls: AtomicUsize,
    /// Controlled output for `update --yes --json`.
    update_stdout: StdMutex<String>,
    update_exit_code: StdMutex<i32>,
    login_path: StdMutex<String>,
    /// Files delivered into WSL via stdin atomic delivery script.
    delivered_files: StdMutex<HashMap<String, Vec<u8>>>,
    /// Optional handle to simulate an anchor exit (e.g. `ManuallyStopped` / `ExternallyStopped`).
    anchor_exit_tx: StdMutex<Option<oneshot::Sender<WslAnchorExit>>>,
    /// Whether `shaman server status` inside WSL2 reports a running server.
    wsl_server_status_running: AtomicBool,
    /// When `true`, the first `__wsl-enable-serving` fails with a reactive
    /// `store_refused_fallback` error and downgrades `wsl_identity_override`'s
    /// `strongest_software_tier` to `File`.
    fail_first_enable_serving_store_refused: AtomicBool,
    /// Whether `spawn_anchor` marks the distro running.
    distro_running: AtomicBool,
}

impl CliFakeWslHost {
    fn new(distro_server: Arc<RealSimulatedWslDistro>, vm_id: VmId) -> Arc<Self> {
        let mut installed = HashMap::new();
        installed.insert(
            LINUX_EXE.to_owned(),
            default_build_info(LINUX_EXE, env!("CARGO_PKG_VERSION")),
        );
        Arc::new(Self {
            distro_server,
            vm_id,
            distros: StdMutex::new(vec![WslDistroInfo {
                name: DISTRO_NAME.to_owned(),
                state: WslDistroRunState::Stopped,
                version: 2,
                is_default: true,
            }]),
            installed_exes: StdMutex::new(installed),
            wsl_identity_override: StdMutex::new(None),
            allow_software_calls: StdMutex::new(Vec::new()),
            update_calls: AtomicUsize::new(0),
            wake_calls: AtomicUsize::new(0),
            update_stdout: StdMutex::new(
                r#"{"action":"apply","outcome":"updated","current_version":"0.3.0","target_version":"0.5.5"}"#
                    .to_owned(),
            ),
            update_exit_code: StdMutex::new(0),
            login_path: StdMutex::new("/usr/local/bin:/usr/bin:/bin".to_owned()),
            delivered_files: StdMutex::new(HashMap::new()),
            anchor_exit_tx: StdMutex::new(None),
            wsl_server_status_running: AtomicBool::new(false),
            fail_first_enable_serving_store_refused: AtomicBool::new(false),
            distro_running: AtomicBool::new(false),
        })
    }

    fn set_wsl_fallback_eligible(&self, strongest: SoftwareFallbackTier) {
        *self.wsl_identity_override.lock().unwrap() = Some(IdentityStatus {
            backing: IdentityBacking::None,
            allow_software: None,
            dismissed_software_notice_fingerprint: None,
            blast_radius: IdentityBlastRadius {
                peers: 0,
                remotes: 0,
                relay_logins: 0,
            },
            shaman_identity_store_override: None,
            hardware_probe: Some(HardwareProbeStatus {
                backend: "TPM 2.0".to_owned(),
                outcome: HardwareProbeOutcome::Unavailable,
                cause: Some("no TPM 2.0 is available here".to_owned()),
                remediation: Some("WSL2 does not expose a TPM to Linux distros.".to_owned()),
            }),
            release_build: true,
            record: None,
            upgrade_offer: None,
            software_consent: None,
            strongest_software_tier: Some(strongest),
            pq_probe: None,
        });
    }

    fn trigger_anchor_exit(&self, exit: WslAnchorExit) {
        self.distro_running.store(false, Ordering::Release);
        for d in self.distros.lock().unwrap().iter_mut() {
            if d.name == DISTRO_NAME {
                d.state = WslDistroRunState::Stopped;
            }
        }
        if let Some(tx) = self.anchor_exit_tx.lock().unwrap().take() {
            let _ = tx.send(exit);
        }
    }
}

fn default_build_info(path: &str, version: &str) -> BuildInfo {
    BuildInfo {
        version: version.to_owned(),
        protocol_version: shaman::protocol::PROTOCOL_VERSION,
        protocol_floor: shaman::protocol::PROTOCOL_FLOOR,
        build_identity: "test-wsl-build".to_owned(),
        release_track: Some("stable".to_owned()),
        wsl_vsock: true,
        canonical_exe: PathBuf::from(path),
        update_eligibility: UpdateEligibility::Eligible,
    }
}

#[async_trait::async_trait]
impl WslHost for CliFakeWslHost {
    fn is_supported(&self) -> bool {
        true
    }

    async fn host_status(&self) -> WslHostStatus {
        WslHostStatus::Ready {
            wsl_version: Some("2.4.11.0".to_owned()),
        }
    }

    async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError> {
        Ok(self.distros.lock().unwrap().clone())
    }

    async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError> {
        Ok(self
            .distros
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.state == WslDistroRunState::Running)
            .map(|d| d.name.clone())
            .collect())
    }

    async fn query_vm_id(&self, _running_distro: &str) -> Result<VmId, WslHostError> {
        Ok(self.vm_id)
    }

    async fn run_command(&self, command: HostWslCommand) -> Result<WslCommandOutput, WslHostError> {
        self.wake_calls.fetch_add(1, Ordering::AcqRel);

        if command.program == "sh" && command.args.first().map(String::as_str) == Some("-c") {
            let script = command.args.get(1).map(String::as_str).unwrap_or("");
            if script.contains("GNU_LIBC_VERSION") {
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
                let present = self.installed_exes.lock().unwrap().contains_key(target)
                    || self.delivered_files.lock().unwrap().contains_key(target);
                return Ok(WslCommandOutput {
                    exit_code: Some(if present { 0 } else { 1 }),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                });
            }
            // Atomic stdin binary delivery (`cat > "$tmp" && chmod 755 ... && mv -f`)
            if script.contains("chmod 755") && script.contains("mv -f") {
                let dest = command.args.get(3).cloned().unwrap_or_default();
                let bytes = command.stdin.clone().unwrap_or_default();
                self.delivered_files
                    .lock()
                    .unwrap()
                    .insert(dest.clone(), bytes);
                self.installed_exes
                    .lock()
                    .unwrap()
                    .insert(dest.clone(), default_build_info(&dest, "0.5.5"));
                return Ok(WslCommandOutput {
                    exit_code: Some(0),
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
            if script.contains("command -v shaman") {
                return Ok(WslCommandOutput {
                    exit_code: Some(1),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                });
            }
            return Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            });
        }

        if command.args == ["--version"] {
            return Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: b"shaman 0.5.5\n".to_vec(),
                stderr: Vec::new(),
            });
        }

        if command.args == [BUILD_INFO_COMMAND] {
            let info = self
                .installed_exes
                .lock()
                .unwrap()
                .get(&command.program)
                .cloned()
                .unwrap_or_else(|| default_build_info(&command.program, env!("CARGO_PKG_VERSION")));
            return Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: serde_json::to_vec(&info).unwrap(),
                stderr: Vec::new(),
            });
        }

        if command.args == ["server", "identity", "status", "--json", "--probe"] {
            if let Some(status) = self.wsl_identity_override.lock().unwrap().clone() {
                return Ok(WslCommandOutput {
                    exit_code: Some(0),
                    stdout: serde_json::to_vec(&status).unwrap(),
                    stderr: Vec::new(),
                });
            }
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

        if command.args.len() == 4
            && command.args[0] == "server"
            && command.args[1] == "identity"
            && command.args[2] == "allow-software"
        {
            let tier = command.args[3].clone();
            self.allow_software_calls.lock().unwrap().push(tier.clone());
            if let Some(status) = self.wsl_identity_override.lock().unwrap().as_mut() {
                status.allow_software = Some(match tier.as_str() {
                    "system" => SoftwareFallbackTier::System,
                    _ => SoftwareFallbackTier::File,
                });
            }
            return Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            });
        }

        if command.args == ["server", "status"] {
            let running = self.wsl_server_status_running.load(Ordering::Acquire);
            return Ok(WslCommandOutput {
                exit_code: Some(if running { 0 } else { 1 }),
                stdout: if running {
                    b"Shaman server ready\n".to_vec()
                } else {
                    Vec::new()
                },
                stderr: Vec::new(),
            });
        }

        if command.args == [WSL_ENABLE_SERVING_COMMAND] {
            if self
                .fail_first_enable_serving_store_refused
                .swap(false, Ordering::AcqRel)
            {
                if let Some(status) = self.wsl_identity_override.lock().unwrap().as_mut() {
                    status.strongest_software_tier = Some(SoftwareFallbackTier::File);
                }
                return Ok(WslCommandOutput {
                    exit_code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"could not obtain server identity key: platform credential store did not answer"
                        .to_vec(),
                });
            }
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

        if command.args == [WSL_REDEEM_COMMAND] {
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

        if command.args == ["update", "--yes", "--json"] {
            self.update_calls.fetch_add(1, Ordering::AcqRel);
            let stdout = self.update_stdout.lock().unwrap().clone();
            let exit_code = *self.update_exit_code.lock().unwrap();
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
        distro: &str,
        _linux_executable: &str,
        _channel: &str,
    ) -> Result<SpawnedWslAnchor, WslHostError> {
        self.wake_calls.fetch_add(1, Ordering::AcqRel);
        self.distro_server.ensure_running().await;
        self.distro_running.store(true, Ordering::Release);
        for d in self.distros.lock().unwrap().iter_mut() {
            if d.name == distro {
                d.state = WslDistroRunState::Running;
            }
        }
        let (tx, rx) = oneshot::channel();
        // Keep a separate handle only via the LiveTestAnchor if needed; to allow
        // tests to simulate external/manual exit we wrap in a forwarder channel.
        let (sim_tx, sim_rx) = oneshot::channel();
        *self.anchor_exit_tx.lock().unwrap() = Some(sim_tx);
        let (kill_tx, kill_rx) = oneshot::channel();
        tokio::spawn(async move {
            tokio::select! {
                Ok(reason) = sim_rx => { let _ = tx.send(reason); }
                Ok(reason) = kill_rx => { let _ = tx.send(reason); }
            }
        });
        Ok(SpawnedWslAnchor {
            handle: Box::new(LiveTestAnchor {
                exited_tx: StdMutex::new(Some(kill_tx)),
            }),
            exited: rx,
        })
    }
}

struct CliTestHarness {
    win_dirs: ServerDirs,
    win_server: RunningServer,
    distro_server: Arc<RealSimulatedWslDistro>,
    host: Arc<CliFakeWslHost>,
}

impl CliTestHarness {
    async fn spawn(channel: &str) -> Self {
        Self::spawn_with(channel, |_| {}, |_| {}).await
    }

    async fn spawn_with(
        channel: &str,
        configure_host: impl FnOnce(&CliFakeWslHost),
        configure_timings: impl FnOnce(&mut ServerTimings),
    ) -> Self {
        let vm_id = VmId(uuid::Uuid::from_bytes([0x42; 16]));
        let bus = VirtualWslBus::new(vm_id);
        let distro_server = RealSimulatedWslDistro::new(channel, bus.clone());
        let host = CliFakeWslHost::new(distro_server.clone(), vm_id);
        configure_host(&host);

        let win_dirs = ServerDirs::new(channel);
        let mut timings = fast_server_timings(bus.windows_transport(), Some(host.clone()));
        configure_timings(&mut timings);
        let win_server = server::spawn_with_timings(win_dirs.config(), timings)
            .await
            .expect("spawn Windows Server");

        Self {
            win_dirs,
            win_server,
            distro_server,
            host,
        }
    }

    async fn run(&self, command: WslCommand) -> (u8, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = timeout(
            PROGRESS_DEADLINE,
            cli::wsl_with_io(self.win_dirs.client_config(), command, &mut out, &mut err),
        )
        .await
        .expect("shaman wsl command completes within deadline");
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
        )
    }

    async fn shutdown(self) {
        let _ = self.win_server.shutdown().await;
        self.distro_server.shutdown().await;
    }
}

fn make_tar_gz(root_dir: &str, binary_bytes: &[u8]) -> Vec<u8> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(binary_bytes.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, format!("{root_dir}/shaman"), binary_bytes)
        .expect("append shaman binary to tar");
    let encoder = builder.into_inner().expect("finish tar");
    encoder.finish().expect("finish gzip")
}

struct MockReleaseServer {
    base_url: String,
    trusted_key: TrustedKey,
    _task: tokio::task::JoinHandle<()>,
}

async fn start_mock_release_server(
    tag: &str,
    version: Version,
    triple: &str,
    binary_bytes: &[u8],
) -> MockReleaseServer {
    let (signing_key, _) = SigningKey::generate().unwrap();
    let trusted_key = signing_key.trusted_key();

    let archive_name = format!("shaman-{tag}-{triple}.tar.gz");
    let archive_bytes = make_tar_gz(&format!("shaman-{tag}-{triple}"), binary_bytes);
    let sha = digest::digest(&digest::SHA256, &archive_bytes);
    let mut sha_arr = [0u8; 32];
    sha_arr.copy_from_slice(sha.as_ref());

    let mut bare = BTreeMap::new();
    bare.insert(
        triple.to_owned(),
        Artifact {
            file: FileRef {
                filename: RelativeFilename::new(&archive_name).unwrap(),
                size: archive_bytes.len() as u64,
                sha256: Sha256(sha_arr),
            },
            archive: ArchiveKind::TarGz,
        },
    );
    let manifest = Manifest {
        schema_version: shaman_release_manifest::SCHEMA_VERSION,
        product: PRODUCT.to_owned(),
        track: "stable".to_owned(),
        version,
        tag: tag.to_owned(),
        published_at: "2026-12-07T00:00:00Z".to_owned(),
        minimum_updater_version: Some(Version::new(0, 1, 0)),
        release_url: format!("https://github.com/jake-tucker/shaman/releases/tag/{tag}"),
        release_notes: FileRef {
            filename: RelativeFilename::new(RELEASE_NOTES_FILE).unwrap(),
            sha256: Sha256([0u8; 32]),
            size: 2,
        },
        artifacts: Artifacts {
            bare,
            desktop: BTreeMap::new(),
        },
    };
    let manifest_bytes = to_document(&manifest);
    let sig_bytes = sign_manifest(&manifest_bytes, &[signing_key]).unwrap();

    let mut files: HashMap<(String, String), Vec<u8>> = HashMap::new();
    files.insert((tag.to_owned(), MANIFEST_FILE.to_owned()), manifest_bytes);
    files.insert((tag.to_owned(), SIGNATURES_FILE.to_owned()), sig_bytes);
    files.insert((tag.to_owned(), archive_name), archive_bytes);
    let files = Arc::new(files);
    let latest_tag = tag.to_owned();

    let router = Router::new()
        .route(
            "/releases/latest",
            head({
                let latest_tag = latest_tag.clone();
                move || {
                    let location = format!("/releases/tag/{latest_tag}");
                    async move {
                        (
                            StatusCode::FOUND,
                            [(axum::http::header::LOCATION, location)],
                        )
                    }
                }
            }),
        )
        .route(
            "/releases/download/{tag}/{filename}",
            get({
                let files = files.clone();
                move |AxumPath((t, f)): AxumPath<(String, String)>| {
                    let files = files.clone();
                    async move {
                        match files.get(&(t, f)) {
                            Some(body) => (StatusCode::OK, body.clone()).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock release server");
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    MockReleaseServer {
        base_url: format!("http://{addr}"),
        trusted_key,
        _task: task,
    }
}

// ---------------------------------------------------------------------------
// 1. Cross-platform binary help visibility & non-Windows exit 1 gate
// ---------------------------------------------------------------------------

#[test]
fn wsl_help_visibility_and_non_windows_exit_behavior() {
    let help = Command::new(env!("CARGO_BIN_EXE_shaman"))
        .arg("--help")
        .output()
        .expect("run shaman --help");
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);

    #[cfg(windows)]
    assert!(
        stdout
            .lines()
            .any(|line| line.trim_start().starts_with("wsl ")),
        "expected `wsl` subcommand in Windows --help:\n{stdout}"
    );

    #[cfg(not(windows))]
    {
        assert!(
            !stdout
                .lines()
                .any(|line| line.trim_start().starts_with("wsl ")),
            "expected `wsl` subcommand to be hidden on non-Windows --help:\n{stdout}"
        );
        for args in [
            &["wsl", "list"][..],
            &["wsl", "setup"][..],
            &["wsl", "status"][..],
            &["wsl", "start", "Ubuntu"][..],
            &["wsl", "pair-back", "Ubuntu"][..],
            &["wsl", "update", "Ubuntu"][..],
            &["wsl", "remove", "Ubuntu"][..],
        ] {
            let invoked = Command::new(env!("CARGO_BIN_EXE_shaman"))
                .args(args)
                .output()
                .expect("run shaman wsl on non-Windows");
            assert_eq!(invoked.status.code(), Some(1), "args: {args:?}");
            assert!(
                invoked.stdout.is_empty(),
                "non-Windows stdout must stay empty for {args:?}: {:?}",
                String::from_utf8_lossy(&invoked.stdout)
            );
            assert_eq!(
                String::from_utf8_lossy(&invoked.stderr).trim(),
                cli::WSL_UNSUPPORTED_PLATFORM_MESSAGE
            );
        }
    }

    // All 7 subcommands expose valid clap definitions on every platform.
    for subcommand in [
        "list",
        "setup",
        "status",
        "start",
        "pair-back",
        "update",
        "remove",
    ] {
        let sub_help = Command::new(env!("CARGO_BIN_EXE_shaman"))
            .args(["wsl", subcommand, "--help"])
            .output()
            .expect("run shaman wsl <subcommand> --help");
        assert!(
            sub_help.status.success(),
            "expected `shaman wsl {subcommand} --help` to succeed: {}",
            String::from_utf8_lossy(&sub_help.stderr)
        );
    }
}

// ---------------------------------------------------------------------------
// 2. `list` never wakes stopped distros + JSON/stdout vs stderr hygiene
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsl_list_discovers_without_waking_stopped_distros_and_supports_json() {
    let harness = CliTestHarness::spawn_with(
        "wsl-cli-list",
        |host| {
            *host.distros.lock().unwrap() = vec![
                WslDistroInfo {
                    name: DISTRO_NAME.to_owned(),
                    state: WslDistroRunState::Stopped,
                    version: 2,
                    is_default: true,
                },
                WslDistroInfo {
                    name: "Legacy-WSL1".to_owned(),
                    state: WslDistroRunState::Stopped,
                    version: 1,
                    is_default: false,
                },
            ];
        },
        |_| {},
    )
    .await;

    let (code, stdout, stderr) = harness.run(WslCommand::List { json: false }).await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    assert!(stderr.is_empty(), "expected clean stderr: {stderr}");
    assert!(stdout.contains("Ubuntu-24.04 (default)"), "{stdout}");
    assert!(stdout.contains("Legacy-WSL1"), "{stdout}");
    assert!(stdout.contains("unsupported (WSL1)"), "{stdout}");
    assert_eq!(
        harness.host.wake_calls.load(Ordering::Acquire),
        0,
        "shaman wsl list must never wake stopped distros"
    );

    let (code, stdout, stderr) = harness.run(WslCommand::List { json: true }).await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    assert!(stderr.is_empty(), "expected clean stderr: {stderr}");
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be pure valid JSON");
    assert_eq!(parsed["host"]["state"], "ready");
    assert_eq!(parsed["distros"].as_array().unwrap().len(), 2);
    assert_eq!(
        harness.host.wake_calls.load(Ordering::Acquire),
        0,
        "shaman wsl list --json must never wake stopped distros"
    );

    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// 3. `setup` defaulting to `*` distro + WSL1 refusal + `--json` stream hygiene
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsl_setup_defaults_to_star_distro_prints_chosen_distro_to_stderr_and_separates_json() {
    let harness = CliTestHarness::spawn("wsl-cli-default-setup").await;

    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            json: true,
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    assert!(
        stderr.contains("Using default WSL distribution: Ubuntu-24.04"),
        "expected chosen default distro notice on stderr: {stderr}"
    );
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must contain ONLY valid JSON");
    assert_eq!(parsed["distro"], DISTRO_NAME);
    assert_eq!(parsed["remote_name"], DISTRO_NAME);
    assert_eq!(parsed["paired_back"], true);
    assert!(
        parsed["wsl_command"]
            .as_str()
            .unwrap()
            .contains("Ubuntu-24.04"),
        "expected copyable WSL command: {parsed}"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn wsl_setup_default_fails_cleanly_when_default_distro_is_wsl1_or_none_installed() {
    // Case A: default distro is WSL1
    let harness = CliTestHarness::spawn_with(
        "wsl-cli-default-wsl1",
        |host| {
            *host.distros.lock().unwrap() = vec![WslDistroInfo {
                name: "OldUbuntu".to_owned(),
                state: WslDistroRunState::Stopped,
                version: 1,
                is_default: true,
            }];
        },
        |_| {},
    )
    .await;

    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments::default()))
        .await;
    assert_eq!(code, cli::FAILED);
    assert!(
        stdout.is_empty(),
        "expected empty stdout on failure: {stdout}"
    );
    assert!(
        stderr.contains("wsl --set-version OldUbuntu 2"),
        "expected WSL1 conversion hint on stderr: {stderr}"
    );
    harness.shutdown().await;

    // Case B: no distros installed
    let harness = CliTestHarness::spawn_with(
        "wsl-cli-no-distros",
        |host| {
            host.distros.lock().unwrap().clear();
        },
        |_| {},
    )
    .await;

    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments::default()))
        .await;
    assert_eq!(code, cli::FAILED);
    assert!(stdout.is_empty());
    assert!(
        stderr.contains("wsl --install -d Ubuntu"),
        "expected install hint on stderr: {stderr}"
    );
    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4. `--no-pair-back` + independent `pair-back`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsl_setup_no_pair_back_then_independent_pair_back() {
    let harness = CliTestHarness::spawn("wsl-cli-pair-back").await;

    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            name: Some("ubuntu-work".to_owned()),
            no_pair_back: true,
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    assert!(stdout.contains("remote `ubuntu-work`"), "{stdout}");
    assert!(stdout.contains("Pair-back was skipped"), "{stdout}");
    assert!(stdout.contains("shaman wsl pair-back"), "{stdout}");

    // Verify status shows one-way pairing
    let (code, status_out, status_err) = harness
        .run(WslCommand::Status {
            distro: Some(DISTRO_NAME.to_owned()),
            json: true,
        })
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {status_err}");
    let status_json: serde_json::Value = serde_json::from_str(&status_out).unwrap();
    assert_eq!(status_json["distro"]["paired_back"], false);
    assert_eq!(status_json["distro"]["remote_name"], "ubuntu-work");

    // Independently complete pair-back with a custom Windows remote name
    let (code, pb_out, pb_err) = harness
        .run(WslCommand::PairBack {
            distro: DISTRO_NAME.to_owned(),
            windows_name: Some("win-desktop".to_owned()),
            json: true,
        })
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {pb_err}");
    assert!(pb_err.is_empty(), "expected clean stderr: {pb_err}");
    let pb_json: serde_json::Value = serde_json::from_str(&pb_out).unwrap();
    assert_eq!(pb_json["distro"], DISTRO_NAME);
    assert_eq!(pb_json["windows_remote_name"], "win-desktop");
    assert_eq!(pb_json["paired_back"], true);

    // Status now confirms pair-back is active
    let (code, status_out, _) = harness
        .run(WslCommand::Status {
            distro: Some(DISTRO_NAME.to_owned()),
            json: true,
        })
        .await;
    assert_eq!(code, cli::SUCCESS);
    let status_json: serde_json::Value = serde_json::from_str(&status_out).unwrap();
    assert_eq!(status_json["distro"]["paired_back"], true);

    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// 5. Conditional WSL-only `--allow-software-identity`:
//    - omitted -> fails with shared risk disclosure + exact re-run command
//    - `system` when only `file` available -> refuses without downgrading
//    - `file` -> warns on stderr, applies only to WSL2, succeeds
//    - already keyed / debug -> clean no-op with zero warning
//    - Windows host lacks key -> separate failure with Windows remediation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsl_setup_identity_consent_omitted_system_nondowngrade_and_conditional_file_apply() {
    let harness = CliTestHarness::spawn_with(
        "wsl-cli-identity",
        |host| {
            host.set_wsl_fallback_eligible(SoftwareFallbackTier::File);
        },
        |_| {},
    )
    .await;

    // 1. Omitting `--allow-software-identity` fails cleanly with shared WSL_FILE_RISK
    //    and exact re-run command, without calling allow-software.
    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            name: Some("ubuntu-sec".to_owned()),
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::FAILED);
    assert!(stdout.is_empty(), "expected empty stdout: {stdout}");
    assert!(
        stderr.contains(WSL_FILE_RISK),
        "expected canonical WSL_FILE_RISK disclosure on stderr: {stderr}"
    );
    assert!(
        stderr.contains(
            "shaman wsl setup Ubuntu-24.04 --name ubuntu-sec --allow-software-identity file"
        ),
        "expected exact re-run command on stderr: {stderr}"
    );
    assert!(
        harness.host.allow_software_calls.lock().unwrap().is_empty(),
        "must not mutate WSL identity policy when flag omitted"
    );

    // 2. Passing `--allow-software-identity system` when only `file` is available
    //    must fail cleanly WITHOUT silently downgrading to `file`.
    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            allow_software_identity: Some(SoftwareTier::System),
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::FAILED);
    assert!(stdout.is_empty());
    assert!(
        stderr.contains("downgrade") && stderr.contains("--allow-software-identity file"),
        "expected non-downgrade error and file re-run command on stderr: {stderr}"
    );
    assert!(
        harness.host.allow_software_calls.lock().unwrap().is_empty(),
        "must not call allow-software on system->file non-downgrade"
    );

    // 3. Passing `--allow-software-identity file` prints risk warning to stderr,
    //    applies `allow-software file` to WSL2, and completes setup.
    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            allow_software_identity: Some(SoftwareTier::File),
            json: true,
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    assert!(
        stderr.contains("Warning:") && stderr.contains(WSL_FILE_RISK),
        "expected risk warning on stderr when fallback applied: {stderr}"
    );
    assert_eq!(
        *harness.host.allow_software_calls.lock().unwrap(),
        vec!["file".to_owned()]
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["distro"], DISTRO_NAME);

    harness.shutdown().await;
}

#[tokio::test]
async fn wsl_setup_allow_software_identity_is_clean_noop_on_debug_or_already_keyed_distro() {
    let harness = CliTestHarness::spawn("wsl-cli-identity-noop").await;

    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            allow_software_identity: Some(SoftwareTier::File),
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    assert!(
        harness.host.allow_software_calls.lock().unwrap().is_empty(),
        "already-keyed/debug distro must NOT invoke allow-software"
    );
    assert!(
        !stderr.contains(WSL_FILE_RISK),
        "clean no-op must not print software identity risk warning: {stderr}"
    );
    assert!(stdout.contains("is set up as remote"), "{stdout}");

    harness.shutdown().await;
}

#[tokio::test]
async fn wsl_setup_allow_software_identity_never_applies_to_windows_host_identity() {
    let harness = CliTestHarness::spawn_with(
        "wsl-cli-windows-identity",
        |host| {
            host.set_wsl_fallback_eligible(SoftwareFallbackTier::File);
        },
        |timings| {
            *timings = timings.clone().with_tpm_less_release_identity_for_tests();
        },
    )
    .await;

    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            allow_software_identity: Some(SoftwareTier::File),
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::FAILED);
    assert!(
        stdout.is_empty(),
        "expected empty stdout on failure: {stdout}"
    );
    assert!(
        stderr.contains("shaman server identity allow-software file"),
        "expected Windows standard identity remediation on stderr: {stderr}"
    );
    assert!(
        stderr.contains(FILE_RISK),
        "expected Windows host risk disclosure on stderr: {stderr}"
    );
    assert!(
        stderr.contains("never to this Windows server"),
        "expected note explaining flag applies only to WSL2: {stderr}"
    );

    // Verify Windows's own identity policy was NOT modified!
    let client = harness.win_dirs.connect_client().await;
    let win_identity = client
        .administration()
        .identity_status(false)
        .await
        .unwrap();
    assert_eq!(
        win_identity.allow_software, None,
        "CLI --allow-software-identity must never mutate Windows's own identity policy"
    );

    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// 6. Dev-channel `--binary` and `--install-release`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsl_setup_dev_channel_honors_binary_and_install_release() {
    // Case A: `--binary <linux-path>` on non-release channel runs in place
    let dev_bin = "/home/alice/src/shaman/target/debug/shaman";
    let harness = CliTestHarness::spawn_with(
        "dev",
        |host| {
            host.installed_exes.lock().unwrap().clear();
            host.installed_exes.lock().unwrap().insert(
                dev_bin.to_owned(),
                BuildInfo {
                    version: "0.5.5-dev".to_owned(),
                    protocol_version: shaman::protocol::PROTOCOL_VERSION,
                    protocol_floor: shaman::protocol::PROTOCOL_FLOOR,
                    build_identity: "dev-local".to_owned(),
                    release_track: None,
                    wsl_vsock: true,
                    canonical_exe: PathBuf::from(dev_bin),
                    update_eligibility: UpdateEligibility::DevBuild,
                },
            );
        },
        |_| {},
    )
    .await;

    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            binary: Some(dev_bin.to_owned()),
            json: true,
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["linux_executable"], dev_bin);
    harness.shutdown().await;

    // Case B: `--install-release latest` on non-release channel downloads, verifies,
    //         and stages into channel-scoped bin path (never `~/.local/bin/shaman`)
    let release_server = start_mock_release_server(
        "v0.5.5",
        Version::new(0, 5, 5),
        "x86_64-unknown-linux-gnu",
        b"\x7fELF:shaman-0.5.5",
    )
    .await;
    let base_url = release_server.base_url.clone();
    let trusted_key = release_server.trusted_key;

    let harness = CliTestHarness::spawn_with(
        "dev",
        |host| {
            host.installed_exes.lock().unwrap().clear();
        },
        |timings| {
            timings.updates =
                UpdaterAccess::following(ReleaseSource::served_at(base_url, vec![trusted_key]));
        },
    )
    .await;

    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            install_release: Some("latest".to_owned()),
            json: true,
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        parsed["linux_executable"],
        "/home/alice/.local/share/shaman/dev/bin/shaman"
    );
    assert!(
        !harness
            .host
            .delivered_files
            .lock()
            .unwrap()
            .contains_key(LINUX_EXE),
        "non-release channel must never overwrite ~/.local/bin/shaman"
    );
    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// 7. `start`, `update` (`--yes` gating + JSON + `ManualGuidance`), and `remove`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsl_start_update_yes_gating_manual_guidance_and_non_destructive_remove() {
    let harness = CliTestHarness::spawn("wsl-cli-lifecycle").await;

    // First set up the distro
    let (code, _, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::SUCCESS, "setup stderr: {stderr}");

    // 1. `update` without `--yes` while `PairedRunning` MUST refuse with NOT_UPDATED (3)
    //    and NOT invoke `update --yes --json` inside WSL2.
    let (code, stdout, stderr) = harness
        .run(WslCommand::Update {
            distro: DISTRO_NAME.to_owned(),
            yes: false,
            json: true,
        })
        .await;
    assert_eq!(code, cli::NOT_UPDATED, "stderr: {stderr}");
    assert!(
        stderr.contains("--yes"),
        "expected --yes guidance: {stderr}"
    );
    assert_eq!(
        harness.host.update_calls.load(Ordering::Acquire),
        0,
        "must not delegate update without --yes while running"
    );
    let declined: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(declined["distro"], DISTRO_NAME);
    assert_eq!(declined["outcome"], "declined");

    // 2. `update --yes --json` delegates and prints pure JSON on stdout, progress on stderr.
    let (code, stdout, stderr) = harness
        .run(WslCommand::Update {
            distro: DISTRO_NAME.to_owned(),
            yes: true,
            json: true,
        })
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    assert!(
        stderr.contains("Updating Shaman"),
        "expected progress on stderr: {stderr}"
    );
    assert_eq!(harness.host.update_calls.load(Ordering::Acquire), 1);
    let updated: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(updated["distro"], DISTRO_NAME);
    assert_eq!(updated["outcome"], "updated");
    assert_eq!(updated["from_version"], "0.3.0");
    assert_eq!(updated["to_version"], "0.5.5");

    // 3. `update --yes` when Linux install returns `ManualOnly` surfaces `ManualGuidance`
    //    and exits NOT_UPDATED (3).
    *harness.host.update_stdout.lock().unwrap() = r#"{
        "action": "apply",
        "outcome": "manual_only",
        "manual_guidance": {
            "reason": "externally_managed",
            "message": "Managed by Homebrew; upgrade with `brew upgrade shaman`.",
            "suggested_command": "brew upgrade shaman",
            "release_url": "https://github.com/jake-tucker/shaman/releases/tag/v0.6.0"
        }
    }"#
    .to_owned();
    *harness.host.update_exit_code.lock().unwrap() = 3;

    let (code, stdout, stderr) = harness
        .run(WslCommand::Update {
            distro: DISTRO_NAME.to_owned(),
            yes: true,
            json: false,
        })
        .await;
    assert_eq!(code, cli::NOT_UPDATED);
    assert!(stdout.contains("brew upgrade shaman"), "{stdout}");
    assert!(
        stderr.contains("cannot update"),
        "expected manual-only error on stderr: {stderr}"
    );

    // 4. Simulate `ManuallyStopped` anchor exit -> status reports stopped,
    //    update WITHOUT `--yes` succeeds because server is stopped, and `start` wakes it!
    *harness.host.update_stdout.lock().unwrap() =
        r#"{"action":"apply","outcome":"up_to_date","current_version":"0.5.5"}"#.to_owned();
    *harness.host.update_exit_code.lock().unwrap() = 0;

    harness.host.trigger_anchor_exit(WslAnchorExit::ManualStop);
    // Wait briefly until server registers `ManuallyStopped`
    let client = harness.win_dirs.connect_client().await;
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = client.administration().wsl_status(false).await.unwrap();
            if matches!(
                snap.distro(DISTRO_NAME).map(|d| &d.state),
                Some(shaman::protocol::wsl::WslDistroState::PairedStopped { .. })
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("distro transitions to PairedStopped");

    let (code, status_out, _) = harness
        .run(WslCommand::Status {
            distro: Some(DISTRO_NAME.to_owned()),
            json: false,
        })
        .await;
    assert_eq!(code, cli::SUCCESS);
    assert!(status_out.contains("manually stopped"), "{status_out}");
    assert!(status_out.contains("shaman wsl start"), "{status_out}");

    // Stopped distro update does NOT require `--yes`
    let (code, upd_out, upd_err) = harness
        .run(WslCommand::Update {
            distro: DISTRO_NAME.to_owned(),
            yes: false,
            json: false,
        })
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {upd_err}");
    assert!(upd_out.contains("up to date"), "{upd_out}");

    // `start <distro>` explicitly wakes `ManuallyStopped`
    let (code, start_out, start_err) = harness
        .run(WslCommand::Start {
            distro: DISTRO_NAME.to_owned(),
        })
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {start_err}");
    assert!(
        start_out.contains("Started WSL2 distribution `Ubuntu-24.04`"),
        "{start_out}"
    );

    // 5. `remove <distro>`: non-interactive, non-destructive disconnect
    let (code, rm_out, rm_err) = harness
        .run(WslCommand::Remove {
            distro: DISTRO_NAME.to_owned(),
        })
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {rm_err}");
    assert!(rm_err.is_empty(), "expected clean stderr: {rm_err}");
    assert!(
        rm_out.contains("left intact") && rm_out.contains("sessions"),
        "expected non-destructive confirmation: {rm_out}"
    );

    // Verify Windows disconnected the remote while WSL2 distro binary & state remain intact
    let snap = client.administration().wsl_status(true).await.unwrap();
    assert!(matches!(snap.host, WslHostState::Ready { .. }));
    assert_eq!(
        snap.distro(DISTRO_NAME)
            .and_then(|d| d.remote_name.as_deref()),
        None
    );
    assert!(
        harness
            .host
            .installed_exes
            .lock()
            .unwrap()
            .contains_key(LINUX_EXE),
        "Linux binary must remain intact after remove"
    );

    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// 8. Regression tests for #1039 review findings:
//    - `--yes` gate catches running WSL2 server when cached Windows state is stale
//    - Attached CLI `setup` detaches without cancelling another client's job
//    - Reactive second `WslDistro` consent prompt (`StoreRefusedFallback`) never deadlocks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsl_update_without_yes_refuses_when_wsl_server_runs_under_stale_stopped_state() {
    let harness = CliTestHarness::spawn("wsl-cli-update-stale").await;

    let (code, _, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::SUCCESS, "setup stderr: {stderr}");

    // Transition Windows supervisor to `ManuallyStopped` (`PairedStopped`), then
    // simulate the user starting the WSL2 distro and Shaman server manually inside WSL2.
    harness.host.trigger_anchor_exit(WslAnchorExit::ManualStop);
    let client = harness.win_dirs.connect_client().await;
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = client.administration().wsl_status(false).await.unwrap();
            if matches!(
                snap.distro(DISTRO_NAME).map(|d| &d.state),
                Some(shaman::protocol::wsl::WslDistroState::PairedStopped { .. })
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("distro transitions to ManuallyStopped");

    // Now distro and its Shaman server are running inside WSL2 while Windows's cached
    // state is still `ManuallyStopped`.
    for d in harness.host.distros.lock().unwrap().iter_mut() {
        if d.name == DISTRO_NAME {
            d.state = WslDistroRunState::Running;
        }
    }
    harness
        .host
        .wsl_server_status_running
        .store(true, Ordering::Release);

    // `shaman wsl update` without `--yes` MUST refresh, detect the running WSL2 server,
    // refuse with NOT_UPDATED (3), and NEVER invoke `update --yes --json`.
    let (code, stdout, stderr) = harness
        .run(WslCommand::Update {
            distro: DISTRO_NAME.to_owned(),
            yes: false,
            json: true,
        })
        .await;
    assert_eq!(code, cli::NOT_UPDATED, "stderr: {stderr}");
    assert!(
        stderr.contains("--yes"),
        "expected --yes guidance: {stderr}"
    );
    assert_eq!(
        harness.host.update_calls.load(Ordering::Acquire),
        0,
        "must not restart running WSL2 server without --yes"
    );
    let declined: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(declined["outcome"], "declined");

    // Passing `--yes` proceeds cleanly.
    let (code, stdout, stderr) = harness
        .run(WslCommand::Update {
            distro: DISTRO_NAME.to_owned(),
            yes: true,
            json: true,
        })
        .await;
    assert_eq!(code, cli::SUCCESS, "stderr: {stderr}");
    assert_eq!(harness.host.update_calls.load(Ordering::Acquire), 1);
    let updated: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(updated["outcome"], "updated");

    harness.shutdown().await;
}

#[tokio::test]
async fn wsl_setup_attached_to_another_clients_job_detaches_without_cancelling_it() {
    use shaman::protocol::wsl::{
        WslDistroState, WslIdentityConsentDecision, WslIdentityConsentTarget, WslSetupPhase,
        WslSetupRequest,
    };

    let harness = CliTestHarness::spawn_with(
        "wsl-cli-attached-no-cancel",
        |host| {
            host.set_wsl_fallback_eligible(SoftwareFallbackTier::File);
        },
        |_| {},
    )
    .await;

    // Client 1 (simulating TUI/desktop) starts setup and waits until it pauses in
    // `AwaitingIdentityConsent`.
    let client1 = harness.win_dirs.connect_client().await;
    let started = client1
        .administration()
        .wsl_start_setup(WslSetupRequest {
            distro: Some(DISTRO_NAME.to_owned()),
            ..WslSetupRequest::default()
        })
        .await
        .expect("client1 starts setup");
    assert!(!started.attached);

    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = client1.administration().wsl_status(false).await.unwrap();
            if matches!(
                snap.distro(DISTRO_NAME).map(|d| &d.state),
                Some(WslDistroState::SettingUp {
                    phase: WslSetupPhase::AwaitingIdentityConsent { .. }
                })
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("client1 job reaches AwaitingIdentityConsent");

    // CLI attaches without `--allow-software-identity` -> must fail & detach WITHOUT
    // cancelling client1's active setup job!
    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::FAILED);
    assert!(stdout.is_empty());
    assert!(
        stderr.contains("Attached to setup already in progress"),
        "expected attachment notice: {stderr}"
    );
    assert!(
        stderr.contains("Detached without cancelling"),
        "expected non-cancellation detach notice: {stderr}"
    );

    // Verify client1's job is STILL awaiting identity consent and can be approved!
    let snap = client1.administration().wsl_status(false).await.unwrap();
    assert!(
        matches!(
            snap.distro(DISTRO_NAME).map(|d| &d.state),
            Some(WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent { .. }
            })
        ),
        "attached CLI must NOT cancel another client's setup job; got: {snap:?}"
    );

    client1
        .administration()
        .wsl_submit_identity_consent(
            DISTRO_NAME,
            WslIdentityConsentDecision {
                target: WslIdentityConsentTarget::WslDistro,
                allow_tier: Some(SoftwareFallbackTier::File),
            },
        )
        .await
        .expect("client1 can still approve its own setup job");

    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = client1.administration().wsl_status(false).await.unwrap();
            if matches!(
                snap.distro(DISTRO_NAME).map(|d| &d.state),
                Some(WslDistroState::PairedRunning)
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("client1 setup completes after CLI detached");

    harness.shutdown().await;
}

#[tokio::test]
async fn wsl_setup_handles_reactive_second_consent_prompt_without_deadlocking() {
    let harness = CliTestHarness::spawn_with(
        "wsl-cli-reactive-consent",
        |host| {
            // Initial probe reports `System` is available, then `__wsl-enable-serving`
            // fails reactively with `store_refused_fallback` dropping to `File`.
            host.set_wsl_fallback_eligible(SoftwareFallbackTier::System);
            host.fail_first_enable_serving_store_refused
                .store(true, Ordering::Release);
        },
        |_| {},
    )
    .await;

    // CLI passes `--allow-software-identity system`:
    //   1st prompt (`FallbackEligible`, tier `System`) -> CLI approves `System`.
    //   2nd prompt (`StoreRefusedFallback`, tier `File`) -> CLI must NOT ignore it or
    //   deadlock; it must immediately refuse to downgrade `system` -> `file` and exit 1!
    let (code, stdout, stderr) = harness
        .run(WslCommand::Setup(WslSetupArguments {
            distro: Some(DISTRO_NAME.to_owned()),
            allow_software_identity: Some(SoftwareTier::System),
            ..WslSetupArguments::default()
        }))
        .await;
    assert_eq!(code, cli::FAILED);
    assert!(stdout.is_empty());
    assert!(
        stderr.contains("downgrade") && stderr.contains("--allow-software-identity file"),
        "expected non-downgrade error on reactive StoreRefusedFallback prompt: {stderr}"
    );
    assert_eq!(
        *harness.host.allow_software_calls.lock().unwrap(),
        vec!["system".to_owned()],
        "must only have allowed `system` on the first prompt, never silently `file`"
    );

    harness.shutdown().await;
}

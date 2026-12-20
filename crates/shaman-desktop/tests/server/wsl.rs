//! Server-backed desktop tests for Windows WSL2 discovery, live `WslSnapshot` SSE streaming,
//! and end-to-end setup / ADR-0096 identity consent / cancellation against a real `shaman`
//! Server with an injected fake [`shaman::wsl::WslHost`] (Spec #1034 Sections 5, 8, 9).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use shaman::protocol::wsl::{
    WslDistroState, WslHostState, WslIdentityConsentTarget, WslSetupOutcome,
};
use shaman::protocol::{
    HardwareProbeOutcome, HardwareProbeStatus, IdentityBacking, IdentityBlastRadius,
    IdentityStatus, PROTOCOL_FLOOR, PROTOCOL_VERSION, SoftwareFallbackTier,
};
use shaman::server::{self, ServerTimings};
use shaman::wsl::{
    SpawnedWslAnchor, VmId, WslCommand, WslCommandOutput, WslDistroInfo, WslDistroRunState,
    WslHost, WslHostError, WslHostStatus,
};

use super::{Channel, DrivenModel, Inert, runtime};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Scripted in-memory [`WslHost`] injected into a real Server for desktop server-backed tests.
struct ScriptedWslHost {
    distros: Mutex<Vec<WslDistroInfo>>,
    identity_status: Mutex<IdentityStatus>,
}

impl ScriptedWslHost {
    fn new(distros: Vec<WslDistroInfo>) -> Self {
        Self {
            distros: Mutex::new(distros),
            identity_status: Mutex::new(IdentityStatus {
                backing: IdentityBacking::None,
                allow_software: None,
                dismissed_software_notice_fingerprint: None,
                blast_radius: IdentityBlastRadius::default(),
                shaman_identity_store_override: None,
                hardware_probe: Some(HardwareProbeStatus {
                    backend: "TPM 2.0".to_owned(),
                    outcome: HardwareProbeOutcome::Unavailable,
                    cause: Some("no TPM 2.0 is available here".to_owned()),
                    remediation: Some("WSL2 does not expose a TPM to Linux distros.".to_owned()),
                }),
                release_build: true,
                strongest_software_tier: Some(SoftwareFallbackTier::File),
                record: None,
                upgrade_offer: None,
                software_consent: None,
                pq_probe: None,
            }),
        }
    }

    fn set_distros(&self, distros: Vec<WslDistroInfo>) {
        *self.distros.lock().unwrap() = distros;
    }
}

impl WslHost for ScriptedWslHost {
    fn is_supported(&self) -> bool {
        true
    }

    fn host_status<'life0, 'async_trait>(&'life0 self) -> BoxFuture<'async_trait, WslHostStatus>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async {
            WslHostStatus::Ready {
                wsl_version: Some("2.4.11.0".to_owned()),
            }
        })
    }

    fn list_distros<'life0, 'async_trait>(
        &'life0 self,
    ) -> BoxFuture<'async_trait, Result<Vec<WslDistroInfo>, WslHostError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let list = self.distros.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }

    fn list_running_distros<'life0, 'async_trait>(
        &'life0 self,
    ) -> BoxFuture<'async_trait, Result<Vec<String>, WslHostError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let running = self
            .distros
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.state == WslDistroRunState::Running)
            .map(|d| d.name.clone())
            .collect();
        Box::pin(async move { Ok(running) })
    }

    fn query_vm_id<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _running_distro: &'life1 str,
    ) -> BoxFuture<'async_trait, Result<VmId, WslHostError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(VmId(uuid::Uuid::from_bytes([7; 16]))) })
    }

    fn run_command<'life0, 'async_trait>(
        &'life0 self,
        command: WslCommand,
    ) -> BoxFuture<'async_trait, Result<WslCommandOutput, WslHostError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let identity_status = self.identity_status.lock().unwrap().clone();
        Box::pin(async move {
            if command.program == "sh" && command.args.first().map(String::as_str) == Some("-c") {
                let script = command.args.get(1).map(String::as_str).unwrap_or("");
                if script.contains("GNU_LIBC_VERSION") {
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: b"ARCH=x86_64\nGETCONF=glibc 2.39\nLDD=ldd 2.39\nHOME=/home/dev\nXDG_DATA_HOME=\n".to_vec(),
                        stderr: Vec::new(),
                    });
                }
                if script == "test -x \"$1\"" {
                    let target = command.args.get(3).map(String::as_str).unwrap_or("");
                    let ok = target.ends_with("/shaman");
                    return Ok(WslCommandOutput {
                        exit_code: Some(if ok { 0 } else { 1 }),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
            }
            if command.program == "sh" && command.args.first().map(String::as_str) == Some("-lc") {
                let script = command.args.get(1).map(String::as_str).unwrap_or("");
                let stdout = if script.contains("command -v shaman") {
                    b"/home/dev/.local/bin/shaman\n".to_vec()
                } else {
                    Vec::new()
                };
                return Ok(WslCommandOutput {
                    exit_code: Some(0),
                    stdout,
                    stderr: Vec::new(),
                });
            }
            if command.args.first().map(String::as_str) == Some("__build-info") {
                let info = serde_json::json!({
                    "version": "0.5.5",
                    "protocol_version": PROTOCOL_VERSION,
                    "protocol_floor": PROTOCOL_FLOOR,
                    "build_identity": "desktop-test",
                    "release_track": "stable",
                    "wsl_vsock": true,
                    "canonical_exe": "/home/dev/.local/bin/shaman",
                    "update_eligibility": shaman::protocol::update::UpdateEligibility::Eligible,
                });
                return Ok(WslCommandOutput {
                    exit_code: Some(0),
                    stdout: serde_json::to_vec(&info).unwrap(),
                    stderr: Vec::new(),
                });
            }
            if command.args == ["server", "identity", "status", "--json", "--probe"] {
                return Ok(WslCommandOutput {
                    exit_code: Some(0),
                    stdout: serde_json::to_vec(&identity_status).unwrap(),
                    stderr: Vec::new(),
                });
            }
            Ok(WslCommandOutput {
                exit_code: Some(1),
                stdout: Vec::new(),
                stderr: format!(
                    "unexpected fake WSL command: {} {:?}",
                    command.program, command.args
                )
                .into_bytes(),
            })
        })
    }

    fn spawn_anchor<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        _distro: &'life1 str,
        _linux_executable: &'life2 str,
        _channel: &'life3 str,
    ) -> BoxFuture<'async_trait, Result<SpawnedWslAnchor, WslHostError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Err(WslHostError::CommandFailed("anchor not reached".to_owned())) })
    }
}

fn distro(name: &str, version: u32, is_default: bool) -> WslDistroInfo {
    WslDistroInfo {
        name: name.to_owned(),
        state: WslDistroRunState::Stopped,
        version,
        is_default,
    }
}

/// Real Server + fake `WslHost`: `WslFlow` reads initial discovery without waking stopped distros,
/// and refreshing picks up live host changes.
pub(super) fn wsl_discovery_streams_live_snapshots_and_refresh_updates_distros() {
    let rt = runtime();
    let channel = Channel::new("desktop-test-wsl-discovery");
    let host = Arc::new(ScriptedWslHost::new(vec![
        distro("Ubuntu", 2, true),
        distro("Legacy", 1, false),
    ]));
    let timings = ServerTimings::default()
        .without_scheduled_worktree_reclaim()
        .with_wsl_host(host.clone());
    let server = rt
        .block_on(server::spawn_with_provider_and_timings(
            channel.server_config(),
            Arc::new(Inert),
            timings,
        ))
        .expect("spawn server with fake WslHost");

    let home = tempfile::tempdir().expect("home");
    let mut driven = DrivenModel::on(channel.client_config(), home.path().to_owned());
    driven.until("server attaches", |d| d.model.settings_received());

    driven.model.wsl_mut().server_answered();
    driven.reply(Vec::new());
    driven.until("initial WslSnapshot arrives", |d| {
        d.model.wsl().snapshot().is_some()
    });

    let snap = driven.model.wsl().snapshot().expect("initial snapshot");
    assert!(snap.supported);
    assert!(matches!(snap.host, WslHostState::Ready { .. }));
    assert!(driven.model.wsl().has_wsl2_distros());
    assert_eq!(
        snap.distro("Ubuntu").map(|d| &d.state),
        Some(&WslDistroState::ReadyToSetup)
    );
    assert_eq!(
        snap.distro("Legacy").map(|d| &d.state),
        Some(&WslDistroState::UnsupportedWsl1)
    );

    // Add a second WSL2 distro to the fake host and trigger refresh through WslFlow.
    host.set_distros(vec![
        distro("Ubuntu", 2, true),
        distro("Debian", 2, false),
        distro("Legacy", 1, false),
    ]);
    driven.model.wsl_mut().refresh();
    driven.reply(Vec::new());
    driven.until("refreshed WslSnapshot includes Debian", |d| {
        d.model
            .wsl()
            .snapshot()
            .and_then(|s| s.distro("Debian"))
            .is_some()
    });

    drop(driven);
    rt.block_on(server.shutdown()).expect("server shutdown");
}

/// Real Server + fake `WslHost`: starting one-click setup streams live `WslStatus` SSE updates into
/// `WslFlow`, pauses cleanly on guarded ADR-0096 identity consent, and cancelling leaves the distro
/// untouched with a `Cancelled` outcome.
pub(super) fn wsl_setup_streams_identity_consent_and_handles_cancel_end_to_end() {
    let rt = runtime();
    let channel = Channel::new("desktop-test-wsl-setup-consent");
    let host = Arc::new(ScriptedWslHost::new(vec![distro("Ubuntu", 2, true)]));
    let timings = ServerTimings::default()
        .without_scheduled_worktree_reclaim()
        .with_wsl_host(host);
    let server = rt
        .block_on(server::spawn_with_provider_and_timings(
            channel.server_config(),
            Arc::new(Inert),
            timings,
        ))
        .expect("spawn server with fake WslHost");

    let home = tempfile::tempdir().expect("home");
    let mut driven = DrivenModel::on(channel.client_config(), home.path().to_owned());
    driven.until("server attaches", |d| d.model.settings_received());

    driven.model.wsl_mut().open();
    driven.reply(Vec::new());
    driven.until("Ubuntu discovered as ReadyToSetup", |d| {
        d.model
            .wsl()
            .snapshot()
            .and_then(|s| s.distro("Ubuntu"))
            .is_some_and(|entry| matches!(entry.state, WslDistroState::ReadyToSetup))
    });

    assert!(driven.model.wsl_mut().start_setup("Ubuntu"));
    driven.reply(Vec::new());
    driven.until("live SSE streams ADR-0096 identity consent prompt", |d| {
        d.model.wsl().active_identity_consent().is_some()
    });

    let consent = driven
        .model
        .wsl()
        .active_identity_consent()
        .expect("identity consent prompt");
    assert_eq!(consent.distro, "Ubuntu");
    assert_eq!(consent.target, WslIdentityConsentTarget::WslDistro);
    assert_eq!(consent.tier, SoftwareFallbackTier::File);
    assert!(!consent.focus_allow, "focus defaults to Cancel");

    assert!(driven.model.wsl_mut().consent_cancel());
    driven.reply(Vec::new());
    driven.until(
        "cancelling consent returns distro to ReadyToSetup with Cancelled outcome",
        |d| {
            d.model.wsl().active_identity_consent().is_none()
                && d.model
                    .wsl()
                    .snapshot()
                    .and_then(|s| s.distro("Ubuntu"))
                    .is_some_and(|entry| {
                        matches!(entry.state, WslDistroState::ReadyToSetup)
                            && matches!(entry.last_setup, Some(WslSetupOutcome::Cancelled))
                    })
        },
    );

    drop(driven);
    rt.block_on(server.shutdown()).expect("server shutdown");
}

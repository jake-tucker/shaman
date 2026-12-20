//! Live and offline post-quantum server identity replacement (voluntary
//! upgrade/rotate), guarded recovery, and reset coordination (ADR-0096,
//! ADR-0116, Spec #1130 "Replacement and display", #1116, #1118, #1140).
//!
//! Staged behind internal interfaces until the coordinated cutover (#1146).
//!
//! Core invariants:
//! - Create and verify the replacement identity FIRST (`prepare` -> `verify`);
//!   if preparation or verification fails, leave every existing record,
//!   relationship, session, and key completely untouched.
//! - ONLY live rotation (`upgrade_or_rotate` in [`CoordinationMode::Live`]
//!   while the old identity is still usable) attempts remote withdrawal and
//!   relay login removal in parallel under the OLD identity for at most
//!   [`LIVE_CLEANUP_BUDGET`] (2 seconds). Offline rotation, guarded recovery,
//!   and reset contact nobody.
//! - No identity ever vouches for a successor; peers and relays receive no
//!   replacement pin.
//! - Clear every local trust store (peers, grants, pending offers, invites,
//!   short codes, revocations, remotes, identity-bound WSL distro records,
//!   local relay logins, peer-owned subagent trees, outstanding remote
//!   delegations) BEFORE installing the replacement marker or deleting the old
//!   marker on reset, so no stale grant can ever attach to a new pin.
//! - Preserve ordinary sessions, historical attribution, ADR-0107
//!   `heard_peers` restrictions, settings, relay addresses, configuration pins,
//!   and serving preferences (`serve_through`, `wsl-serving.json`).
//! - Reset abandons the identity and defers creation to first use.
//! - Always surface [`LINGERING_AUTHORITY_WARNING`] so compromised users know
//!   old authority can survive elsewhere indefinitely and must be removed there.

#![cfg_attr(not(test), allow(dead_code))]

use std::{
    fmt,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use anyhow::Result;
use futures_util::future::BoxFuture;
use shaman_identity::{Fingerprint, IdentityKind};

use super::{
    identity_custody::{
        AtomicFileWriter, CustodyFailure, IdentityCustody, IdentityRecordState, InstallMode,
        LoadedIdentity, PrepareRequest, ProbeCancellation, ProbeOutcome, ProbeProgress,
    },
    identity_selection::SelectedTarget,
    legacy_migration::{
        ServerTrustTeardown, clear_peers_file, clear_relay_logins_file, clear_remotes_file,
        clear_revocations_file, clear_wsl_distros_file, read_committed_remotes_from_disk,
        read_logged_in_relays_from_disk, read_peer_ids_from_disk,
        read_remote_fingerprints_from_disk, unretired_legacy_guard_reason,
    },
};
use crate::runtime::replace_private_file;

/// Shared bounded budget for parallel best-effort remote withdrawal and relay
/// login removal under the old identity during live rotation (ADR-0096, ADR-0116).
pub(crate) const LIVE_CLEANUP_BUDGET: Duration = Duration::from_secs(2);

/// Persistent warning surfaced whenever an identity is replaced, recovered, or
/// reset (ADR-0116, Spec #1130, #1116).
pub(crate) const LINGERING_AUTHORITY_WARNING: &str = "Other machines and relays that were offline \
     or missed cleanup can retain old peer, remote, and relay login entries indefinitely. Making \
     a fresh pairing or logging in again under a new fingerprint does not revoke those old \
     records, and anyone able to prove the old identity can still exercise remaining trust there. \
     If you suspect compromise, remove surviving old peer, remote, and relay login entries on \
     those machines and relays.";

/// Whether an identity replacement, recovery, or reset runs live inside a
/// running server or offline over a data directory at rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoordinationMode {
    Live,
    Offline,
}

/// Live serving pause/resume seam (ADR-0096): holds serving still while
/// replacing or resetting the identity without stopping the server, dropping
/// attached local clients, or interrupting ordinary local turns.
pub(crate) trait LiveServingControl: Send + Sync {
    fn pause_serving(&self) -> Result<()>;
    fn resume_serving(&self) -> Result<()>;
    fn leave_serving_unstarted(&self);
}

/// No-op serving control for offline operations or tests without a live listener.
#[derive(Default)]
pub(crate) struct NoopServingControl;

impl LiveServingControl for NoopServingControl {
    fn pause_serving(&self) -> Result<()> {
        Ok(())
    }

    fn resume_serving(&self) -> Result<()> {
        Ok(())
    }

    fn leave_serving_unstarted(&self) {}
}

/// Injectable best-effort live cleanup transport invoked ONLY during live
/// rotation under the OLD identity (never on offline rotation, recovery, or
/// reset, and never passing any new pin or succession proof).
pub(crate) trait LiveCleanupTransport: Send + Sync {
    fn withdraw_from_remote<'a>(
        &'a self,
        remote_name: &'a str,
        remote_fingerprint: &'a str,
        old_identity: &'a LoadedIdentity,
    ) -> BoxFuture<'a, std::result::Result<(), String>>;

    fn forget_relay_login<'a>(
        &'a self,
        relay_address: &'a str,
        old_identity: &'a LoadedIdentity,
    ) -> BoxFuture<'a, std::result::Result<(), String>>;
}

/// Transport that performs no network calls (used for offline operations).
#[derive(Default)]
pub(crate) struct NoopCleanupTransport;

impl LiveCleanupTransport for NoopCleanupTransport {
    fn withdraw_from_remote<'a>(
        &'a self,
        _remote_name: &'a str,
        _remote_fingerprint: &'a str,
        _old_identity: &'a LoadedIdentity,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn forget_relay_login<'a>(
        &'a self,
        _relay_address: &'a str,
        _old_identity: &'a LoadedIdentity,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// Durable trust-clearing steps ordered strictly before installing or deleting
/// the identity marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TrustClearStep {
    ClearLivePending,
    ClearPeers,
    ClearRevocations,
    ClearRemotes,
    ClearWslDistros,
    ClearRelayLogins,
    CommitMarkerChange,
}

impl TrustClearStep {
    /// All durable steps executed before marker replacement/removal.
    pub(crate) const PRE_MARKER_STEPS: [Self; 6] = [
        Self::ClearLivePending,
        Self::ClearPeers,
        Self::ClearRevocations,
        Self::ClearRemotes,
        Self::ClearWslDistros,
        Self::ClearRelayLogins,
    ];
}

/// Injectable step hook for testing interruption at every durable step.
pub(crate) trait ReplacementStepHook: Send + Sync {
    fn before_step(&self, _step: TrustClearStep) -> Result<()> {
        Ok(())
    }

    fn after_step(&self, _step: TrustClearStep) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct NoopReplacementHook;

impl ReplacementStepHook for NoopReplacementHook {}

/// Outcome of the 2-second bounded parallel live cleanup phase.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LiveCleanupSummary {
    /// `true` ONLY when live rotation attempted cleanup under a usable old identity.
    pub(crate) attempted: bool,
    pub(crate) remotes_attempted: usize,
    pub(crate) remotes_acknowledged: usize,
    pub(crate) remotes_unreached: Vec<String>,
    pub(crate) relays_attempted: usize,
    pub(crate) relays_acknowledged: usize,
    pub(crate) relays_unreached: Vec<String>,
    pub(crate) budget_expired: bool,
}

/// Local trust cleared before replacing or abandoning the identity marker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClearedTrustSummary {
    pub(crate) peers_cleared: usize,
    pub(crate) revocations_cleared: usize,
    pub(crate) remotes_cleared: usize,
    pub(crate) wsl_distros_cleared: usize,
    pub(crate) relay_logins_cleared: usize,
    pub(crate) peer_owned_trees_deleted: usize,
    pub(crate) remote_delegations_failed: usize,
}

/// Successful result of [`PqIdentityCoordinator::upgrade_or_rotate`] or
/// [`PqIdentityCoordinator::recover`].
#[derive(Clone)]
pub(crate) struct ReplaceIdentityOutcome {
    pub(crate) old_fingerprint: Option<Fingerprint>,
    pub(crate) new_identity: LoadedIdentity,
    pub(crate) cleared: ClearedTrustSummary,
    pub(crate) live_cleanup: LiveCleanupSummary,
    pub(crate) lingering_authority_warning: &'static str,
}

/// Successful result of [`PqIdentityCoordinator::reset`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResetIdentityOutcome {
    pub(crate) old_fingerprint: Option<Fingerprint>,
    pub(crate) cleared: ClearedTrustSummary,
    pub(crate) lingering_authority_warning: &'static str,
}

/// Structured failure returned by [`PqIdentityCoordinator`] operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CoordinationError {
    /// An interrupted legacy migration journal or unretired legacy key is still
    /// present and must finish retiring before replacing or resetting the identity.
    PendingLegacyMigration { detail: String },
    /// No stronger upgrade is available (or the probe was cancelled / current
    /// identity is absent or unusable); NOTHING changed.
    UpgradeUnavailable { detail: String },
    /// Creating or verifying the candidate replacement failed; NOTHING changed.
    PreparationFailed(CustodyFailure),
    /// Pausing serving failed before any trust was touched.
    PauseFailed { detail: String },
    /// Clearing one of the local trust stores failed BEFORE changing the marker;
    /// any prepared replacement was discarded and the old identity marker stands.
    TrustClearFailed {
        step: TrustClearStep,
        detail: String,
    },
    /// Every local trust store was cleared, but installing the new marker or
    /// deleting the old marker failed so the old identity marker stands.
    MarkerChangeFailedAfterClear {
        cleared: ClearedTrustSummary,
        cause: CustodyFailure,
    },
}

impl fmt::Display for CoordinationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PendingLegacyMigration { detail } | Self::UpgradeUnavailable { detail } => {
                f.write_str(detail)
            }
            Self::PreparationFailed(err) => {
                write!(f, "could not prepare replacement identity: {err}")
            }
            Self::PauseFailed { detail } => {
                write!(f, "could not pause serving for identity change: {detail}")
            }
            Self::TrustClearFailed { step, detail } => {
                write!(f, "failed while clearing local trust ({step:?}): {detail}")
            }
            Self::MarkerChangeFailedAfterClear { cleared, cause } => write!(
                f,
                "every local pairing and relay login ended ({} peers, {} remotes, {} relay \
                 logins), but updating the identity record failed so the previous record stands: \
                 {cause}",
                cleared.peers_cleared, cleared.remotes_cleared, cleared.relay_logins_cleared
            ),
        }
    }
}

impl std::error::Error for CoordinationError {}

/// Coordinates live and offline PQ identity upgrade/rotation, guarded recovery,
/// and reset over [`IdentityCustody`] and local trust stores.
pub(crate) struct PqIdentityCoordinator {
    custody: IdentityCustody,
    serving: Arc<dyn LiveServingControl>,
    teardown: Arc<dyn ServerTrustTeardown>,
    transport: Arc<dyn LiveCleanupTransport>,
    write_file: AtomicFileWriter,
    cleanup_budget: Duration,
    hook: Arc<dyn ReplacementStepHook>,
    changing: tokio::sync::Mutex<()>,
}

impl PqIdentityCoordinator {
    pub(crate) fn new(
        custody: IdentityCustody,
        serving: Arc<dyn LiveServingControl>,
        teardown: Arc<dyn ServerTrustTeardown>,
        transport: Arc<dyn LiveCleanupTransport>,
    ) -> Self {
        Self {
            custody,
            serving,
            teardown,
            transport,
            write_file: Arc::new(replace_private_file),
            cleanup_budget: LIVE_CLEANUP_BUDGET,
            hook: Arc::new(NoopReplacementHook),
            changing: tokio::sync::Mutex::default(),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn with_cleanup_budget(mut self, budget: Duration) -> Self {
        self.cleanup_budget = budget;
        self
    }

    #[allow(dead_code)]
    pub(crate) fn with_writer(mut self, write_file: AtomicFileWriter) -> Self {
        self.write_file = write_file;
        self
    }

    pub(crate) fn with_step_hook(mut self, hook: Arc<dyn ReplacementStepHook>) -> Self {
        self.hook = hook;
        self
    }

    /// Explicitly upgrades or rotates the identity to `request`.
    ///
    /// - Creates and verifies the new identity FIRST (zero blast radius on failure).
    /// - In [`CoordinationMode::Live`] (when the old identity is still usable),
    ///   runs remote withdrawal and relay forget-login in parallel under the OLD
    ///   identity for up to `cleanup_budget` (2 seconds by default).
    /// - In [`CoordinationMode::Offline`], contacts nobody.
    /// - Clears all local trust BEFORE installing the replacement marker.
    /// - Resumes serving under the new identity in [`CoordinationMode::Live`].
    pub(crate) async fn upgrade_or_rotate(
        &self,
        mode: CoordinationMode,
        request: PrepareRequest,
    ) -> std::result::Result<ReplaceIdentityOutcome, CoordinationError> {
        let _changing = self.changing.lock().await;
        self.replace_inner_locked(mode, request, mode == CoordinationMode::Live)
            .await
    }

    /// Probes for capabilities strictly stronger than the current working
    /// identity via [`IdentityCustody::probe_for_upgrade`] and upgrades straight
    /// to the strongest available choice (ADR-0116, #1116).
    ///
    /// Leaves everything completely untouched when no stronger upgrade is
    /// available, the probe is cancelled, or preparation/verification fails.
    pub(crate) async fn upgrade_to_strongest(
        &self,
        mode: CoordinationMode,
        cancel: &ProbeCancellation,
        on_progress: &mut dyn FnMut(ProbeProgress),
    ) -> std::result::Result<ReplaceIdentityOutcome, CoordinationError> {
        let _changing = self.changing.lock().await;
        self.ensure_no_pending_legacy_migration()?;

        let status =
            self.custody
                .status()
                .map_err(|err| CoordinationError::UpgradeUnavailable {
                    detail: format!("could not read current identity status: {err:#}"),
                })?;
        let current_kind = match &status.record {
            IdentityRecordState::Present(summary) => summary.kind,
            IdentityRecordState::Absent => {
                return Err(CoordinationError::UpgradeUnavailable {
                    detail: "no identity exists yet to upgrade".to_owned(),
                });
            }
            IdentityRecordState::Unusable { .. } | IdentityRecordState::Unreadable { .. } => {
                return Err(CoordinationError::UpgradeUnavailable {
                    detail: "current identity is unusable; use explicit recovery or reset instead"
                        .to_owned(),
                });
            }
            IdentityRecordState::Unsupported { message, .. } => {
                return Err(CoordinationError::UpgradeUnavailable {
                    detail: (*message).to_owned(),
                });
            }
        };

        let report = match self
            .custody
            .probe_for_upgrade(current_kind, cancel, on_progress)
        {
            ProbeOutcome::Completed(report) => report,
            ProbeOutcome::Cancelled { explanation, .. } => {
                return Err(CoordinationError::UpgradeUnavailable {
                    detail: explanation.to_owned(),
                });
            }
        };

        let Some(offer) = status.upgrade_offer(&report) else {
            return Err(CoordinationError::UpgradeUnavailable {
                detail: report.folded_summary,
            });
        };

        let target = match offer.best_available {
            IdentityKind::HardwareMlDsa87 => SelectedTarget::HardwareMlDsa87,
            IdentityKind::HardwareMlDsa65 => SelectedTarget::HardwareMlDsa65,
            IdentityKind::HybridMlDsa65EcdsaP256Sha512 => SelectedTarget::Hybrid,
            IdentityKind::SoftwareMlDsa87 => {
                return Err(CoordinationError::UpgradeUnavailable {
                    detail: "no stronger hardware or hybrid upgrade is available".to_owned(),
                });
            }
        };

        self.replace_inner_locked(
            mode,
            PrepareRequest {
                target,
                grants_consent: None,
            },
            mode == CoordinationMode::Live,
        )
        .await
    }

    /// Guarded explicit recovery from permanent loss, refusal, or corrupt state:
    /// prepares and verifies a replacement first (leaving everything intact on
    /// failure), contacts NOBODY, clears local trust before installing the new
    /// marker, and resumes serving if live.
    pub(crate) async fn recover(
        &self,
        mode: CoordinationMode,
        request: PrepareRequest,
    ) -> std::result::Result<ReplaceIdentityOutcome, CoordinationError> {
        let _changing = self.changing.lock().await;
        self.replace_inner_locked(mode, request, false).await
    }

    async fn replace_inner_locked(
        &self,
        mode: CoordinationMode,
        request: PrepareRequest,
        attempt_live_cleanup: bool,
    ) -> std::result::Result<ReplaceIdentityOutcome, CoordinationError> {
        self.ensure_no_pending_legacy_migration()?;

        // Phase 1: Create & verify replacement FIRST. On failure, NOTHING changes!
        let prepared = self
            .custody
            .prepare(request)
            .map_err(CoordinationError::PreparationFailed)?;
        let verified = self
            .custody
            .verify(prepared)
            .map_err(CoordinationError::PreparationFailed)?;

        // Phase 2: Pause serving if live (discard verified candidate on pause failure).
        if mode == CoordinationMode::Live
            && let Err(err) = self.serving.pause_serving()
        {
            self.custody.discard_verified(verified);
            return Err(CoordinationError::PauseFailed {
                detail: format!("{err:#}"),
            });
        }

        // Phase 3: Live-only bounded 2s parallel cleanup under the OLD identity.
        let live_cleanup = if attempt_live_cleanup {
            match self.custody.load() {
                Ok(old_identity) => self.run_live_cleanup(&old_identity).await,
                Err(_) => LiveCleanupSummary::default(),
            }
        } else {
            LiveCleanupSummary::default()
        };

        // Phase 4: Clear ALL local trust BEFORE installing the replacement marker.
        let cleared = match self.clear_all_local_trust() {
            Ok(cleared) => cleared,
            Err(err) => {
                self.custody.discard_verified(verified);
                if mode == CoordinationMode::Live {
                    let _ = self.serving.resume_serving();
                }
                return Err(err);
            }
        };

        // Phase 5: Install the verified replacement marker durably.
        if let Err(err) = self.hook.before_step(TrustClearStep::CommitMarkerChange) {
            self.custody.discard_verified(verified);
            if mode == CoordinationMode::Live {
                let _ = self.serving.resume_serving();
            }
            return Err(CoordinationError::MarkerChangeFailedAfterClear {
                cleared,
                cause: CustodyFailure::Persistence {
                    detail: format!("{err:#}"),
                },
            });
        }

        let installed = match self.custody.install(verified, InstallMode::Replace) {
            Ok(installed) => installed,
            Err(cause) => {
                if mode == CoordinationMode::Live {
                    let _ = self.serving.resume_serving();
                }
                return Err(CoordinationError::MarkerChangeFailedAfterClear { cleared, cause });
            }
        };

        // Phase 6: Resume serving under the new identity if live.
        if mode == CoordinationMode::Live
            && let Err(err) = self.serving.resume_serving()
        {
            tracing::warn!("serving could not start again after identity replacement: {err:#}");
        }

        Ok(ReplaceIdentityOutcome {
            old_fingerprint: installed.replaced_fingerprint,
            new_identity: installed.loaded,
            cleared,
            live_cleanup,
            lingering_authority_warning: LINGERING_AUTHORITY_WARNING,
        })
    }

    /// Explicitly resets the identity: contacts NOBODY (even in Live mode),
    /// clears all local trust BEFORE deleting `server-identity.json`, defers
    /// creation to first use, and leaves serving unstarted.
    pub(crate) async fn reset(
        &self,
        mode: CoordinationMode,
    ) -> std::result::Result<ResetIdentityOutcome, CoordinationError> {
        let _changing = self.changing.lock().await;
        self.ensure_no_pending_legacy_migration()?;

        if mode == CoordinationMode::Live
            && let Err(err) = self.serving.pause_serving()
        {
            return Err(CoordinationError::PauseFailed {
                detail: format!("{err:#}"),
            });
        }

        // Clear ALL local trust BEFORE deleting `server-identity.json`.
        let cleared = match self.clear_all_local_trust() {
            Ok(cleared) => cleared,
            Err(err) => {
                if mode == CoordinationMode::Live {
                    let _ = self.serving.resume_serving();
                }
                return Err(err);
            }
        };

        if let Err(err) = self.hook.before_step(TrustClearStep::CommitMarkerChange) {
            if mode == CoordinationMode::Live {
                self.serving.leave_serving_unstarted();
            }
            return Err(CoordinationError::MarkerChangeFailedAfterClear {
                cleared,
                cause: CustodyFailure::Persistence {
                    detail: format!("{err:#}"),
                },
            });
        }

        let abandoned = self.custody.abandon_for_reset();
        if mode == CoordinationMode::Live {
            self.serving.leave_serving_unstarted();
        }
        let old_fingerprint =
            abandoned.map_err(|cause| CoordinationError::MarkerChangeFailedAfterClear {
                cleared: cleared.clone(),
                cause,
            })?;

        Ok(ResetIdentityOutcome {
            old_fingerprint,
            cleared,
            lingering_authority_warning: LINGERING_AUTHORITY_WARNING,
        })
    }

    fn ensure_no_pending_legacy_migration(&self) -> std::result::Result<(), CoordinationError> {
        match unretired_legacy_guard_reason(self.custody.data_dir()) {
            Ok(Some(reason)) => Err(CoordinationError::PendingLegacyMigration {
                detail: reason.to_owned(),
            }),
            Ok(None) => Ok(()),
            Err(err) => Err(CoordinationError::PendingLegacyMigration {
                detail: format!("could not check legacy migration state: {err:#}"),
            }),
        }
    }

    async fn run_live_cleanup(&self, old_identity: &LoadedIdentity) -> LiveCleanupSummary {
        let data_dir = self.custody.data_dir();
        let remotes = read_committed_remotes_from_disk(data_dir).unwrap_or_default();
        let relays = read_logged_in_relays_from_disk(data_dir).unwrap_or_default();

        if remotes.is_empty() && relays.is_empty() {
            return LiveCleanupSummary {
                attempted: true,
                ..LiveCleanupSummary::default()
            };
        }

        let acked_remotes: Arc<StdMutex<Vec<String>>> = Arc::default();
        let acked_relays: Arc<StdMutex<Vec<String>>> = Arc::default();

        let remote_futs = remotes.iter().map(|(name, fp)| {
            let acked = Arc::clone(&acked_remotes);
            async move {
                if self
                    .transport
                    .withdraw_from_remote(name, fp, old_identity)
                    .await
                    .is_ok()
                {
                    acked.lock().expect("acked remotes lock").push(name.clone());
                }
            }
        });
        let relay_futs = relays.iter().map(|address| {
            let acked = Arc::clone(&acked_relays);
            async move {
                if self
                    .transport
                    .forget_relay_login(address, old_identity)
                    .await
                    .is_ok()
                {
                    acked
                        .lock()
                        .expect("acked relays lock")
                        .push(address.clone());
                }
            }
        });

        let all = async {
            tokio::join!(
                futures_util::future::join_all(remote_futs),
                futures_util::future::join_all(relay_futs),
            );
        };
        let budget_expired = tokio::time::timeout(self.cleanup_budget, all)
            .await
            .is_err();

        let acked_remote_list = acked_remotes.lock().expect("acked remotes lock").clone();
        let acked_relay_list = acked_relays.lock().expect("acked relays lock").clone();

        let remotes_unreached: Vec<String> = remotes
            .iter()
            .map(|(name, _)| name)
            .filter(|name| !acked_remote_list.contains(name))
            .cloned()
            .collect();
        let relays_unreached: Vec<String> = relays
            .iter()
            .filter(|address| !acked_relay_list.contains(address))
            .cloned()
            .collect();

        LiveCleanupSummary {
            attempted: true,
            remotes_attempted: remotes.len(),
            remotes_acknowledged: acked_remote_list.len(),
            remotes_unreached,
            relays_attempted: relays.len(),
            relays_acknowledged: acked_relay_list.len(),
            relays_unreached,
            budget_expired,
        }
    }

    fn clear_all_local_trust(&self) -> std::result::Result<ClearedTrustSummary, CoordinationError> {
        let data_dir = self.custody.data_dir();
        let mut summary = ClearedTrustSummary::default();

        // 1. Cut active peer connections, discard invites, short codes, pending offers, WSL peers.
        self.run_clear_step(TrustClearStep::ClearLivePending, || {
            self.teardown.clear_live_and_pending()
        })?;

        // 2. Durably invalidate `serving-discovery-secret.json` BEFORE clearing `peers.json`
        //    and deleting peer-owned subagent trees (preserving ordinary sessions, historical
        //    attribution, and ADR-0107 heard-peer restrictions).
        self.run_clear_step(TrustClearStep::ClearPeers, || {
            let _ = super::invalidate_serving_discovery_file(data_dir, None, &|p, bytes| {
                (self.write_file)(p, bytes)
            })?;
            let peer_ids = read_peer_ids_from_disk(data_dir)?;
            summary.peers_cleared = clear_peers_file(data_dir, &self.write_file)?;
            summary.peer_owned_trees_deleted = self.teardown.remove_peer_owned_trees(&peer_ids)?;
            Ok(())
        })?;

        // 3. Clear `revoked-peers.json`.
        self.run_clear_step(TrustClearStep::ClearRevocations, || {
            summary.revocations_cleared = clear_revocations_file(data_dir, &self.write_file)?;
            Ok(())
        })?;

        // 4. Clear `remotes.json`, `remote-discovery-secrets.json`, and fail all outstanding
        //    remote delegations.
        self.run_clear_step(TrustClearStep::ClearRemotes, || {
            let remote_fps = read_remote_fingerprints_from_disk(data_dir)?;
            summary.remotes_cleared = clear_remotes_file(data_dir, &self.write_file)?;
            let _ = shaman_pairing::clear_remote_discovery_secrets_file(data_dir, &|p, bytes| {
                (self.write_file)(p, bytes)
            })?;
            summary.remote_delegations_failed =
                self.teardown.fail_remote_delegations(&remote_fps)?;
            Ok(())
        })?;

        // 5. Clear identity-bound WSL distro records (`wsl-distros.json`), preserving `wsl-serving.json`.
        self.run_clear_step(TrustClearStep::ClearWslDistros, || {
            summary.wsl_distros_cleared = clear_wsl_distros_file(data_dir, &self.write_file)?;
            Ok(())
        })?;

        // 6. Clear local relay logins in `relays.json` while preserving addresses, pins, and `serve_through`.
        self.run_clear_step(TrustClearStep::ClearRelayLogins, || {
            summary.relay_logins_cleared = clear_relay_logins_file(data_dir, &self.write_file)?;
            Ok(())
        })?;

        Ok(summary)
    }

    fn run_clear_step(
        &self,
        step: TrustClearStep,
        action: impl FnOnce() -> Result<()>,
    ) -> std::result::Result<(), CoordinationError> {
        self.hook
            .before_step(step)
            .map_err(|err| CoordinationError::TrustClearFailed {
                step,
                detail: format!("{err:#}"),
            })?;
        action().map_err(|err| CoordinationError::TrustClearFailed {
            step,
            detail: format!("{err:#}"),
        })?;
        self.hook
            .after_step(step)
            .map_err(|err| CoordinationError::TrustClearFailed {
                step,
                detail: format!("{err:#}"),
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        fs,
        path::Path,
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    use ring::{
        rand::SystemRandom,
        signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _},
    };
    use serde_json::{Value, json};
    use shaman_identity::{
        CallbackSigner, CanonicalIdentity, CompositeSigner, IdentityKind, IdentitySigner,
        P256PublicKey, SignError, SoftwareMlDsa65Signer, SoftwareMlDsa87Signer,
    };

    use super::*;
    use crate::{
        pairing::{REMOTES_FILE, relay::RELAYS_FILE},
        protocol::{
            AdmitPromptRequest, AgentSelection, ApprovalPosture, Author, ClaudePermissionMode,
            CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelId, PeerCapability,
            PeerGrant, PostureCeiling, PromptDelivery, PromptId, ProviderId, RemoteParent,
            ResolvedWorkspace, SessionId, SettingsSnapshot, SpawnerForgeReach, TurnId, Way,
            Workspace,
        },
        secret_store::ItemId,
        serving::{
            assert_lowercase_domain_terms,
            identity_custody::{
                BackendCreateTarget, BackendCreatedKey, BackendError, IDENTITY_MARKER_FILE,
                IdentityBackend, IdentityCustodyConfig, IdentityRecordState, PermanentLossCause,
                ProbeStepContext,
            },
            identity_marker::StorageReference,
            identity_policy::{PqIdentityPolicy, SoftwareFallbackTier},
            identity_selection::{
                CapabilityProbeResult, CustodyBlockCause, PlatformStorageNames, ProbeTarget,
                SelectedTarget, UnsupportedReason,
            },
            legacy_migration::{
                LEGACY_KEY_FILE, LEGACY_MIGRATION_JOURNAL_FILE, OfflineTrustTeardown,
                SessionStoreTrustTeardown,
            },
            pq_enrolment::PqServingCore,
            wsl::{WslServingState, read_wsl_serving_state, write_wsl_serving_state},
        },
        sessions::{
            BrokeredLocation, Inherited, PeerBeginning, PeerCeilings, PeerSelection, PeerSpawn,
            RemoteSpawned, SessionStore, StoreOutcome,
        },
        storage::{RestoredSessions, StorageRepository, StorageWriter},
        wsl::{WSL_DISTROS_FILE, WslDistroRecord, WslDistroStore},
    };

    struct TestBackend {
        keys: Mutex<HashMap<ItemId, IdentitySigner>>,
        deleted: Mutex<Vec<StorageReference>>,
        probe_results: Mutex<HashMap<ProbeTarget, CapabilityProbeResult>>,
        fail_create: AtomicBool,
        fail_open_permanent: AtomicBool,
    }

    impl Default for TestBackend {
        fn default() -> Self {
            Self {
                keys: Mutex::default(),
                deleted: Mutex::default(),
                probe_results: Mutex::default(),
                fail_create: AtomicBool::new(false),
                fail_open_permanent: AtomicBool::new(false),
            }
        }
    }

    impl TestBackend {
        fn set_probe(&self, target: ProbeTarget, result: CapabilityProbeResult) {
            self.probe_results.lock().unwrap().insert(target, result);
        }
    }

    fn test_signer_for(target: BackendCreateTarget) -> IdentitySigner {
        match target {
            BackendCreateTarget::HardwareMlDsa87 => {
                let (sw, _) = SoftwareMlDsa87Signer::generate().unwrap();
                let id = CanonicalIdentity::hardware_ml_dsa_87(sw.public_key_bytes());
                let sw = Arc::new(sw);
                IdentitySigner::new(CallbackSigner::new(id, move |m| {
                    sw.sign_pure(m).map(|s| s.to_vec())
                }))
            }
            BackendCreateTarget::HardwareMlDsa65 => {
                let (sw, _) = SoftwareMlDsa65Signer::generate().unwrap();
                let id = CanonicalIdentity::hardware_ml_dsa_65(sw.public_key_bytes());
                let sw = Arc::new(sw);
                IdentitySigner::new(CallbackSigner::new(id, move |m| {
                    sw.sign_pure(m).map(|s| s.to_vec())
                }))
            }
            BackendCreateTarget::Hybrid => {
                let (mldsa65, _) = SoftwareMlDsa65Signer::generate().unwrap();
                let rng = SystemRandom::new();
                let pkcs8 =
                    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
                let p256 = Arc::new(
                    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                        .unwrap(),
                );
                let pub_key = P256PublicKey::from_uncompressed(p256.public_key().as_ref()).unwrap();
                IdentitySigner::new(CompositeSigner::new(mldsa65, pub_key, move |m_prime| {
                    let rng = SystemRandom::new();
                    p256.sign(&rng, m_prime)
                        .map(|sig| sig.as_ref().to_vec())
                        .map_err(|_| SignError::permanent("fake p256 failed"))
                }))
            }
            BackendCreateTarget::SoftwareSystem => {
                let (raw, _) = SoftwareMlDsa87Signer::generate().unwrap();
                IdentitySigner::new(raw)
            }
        }
    }

    impl IdentityBackend for TestBackend {
        fn platform_names(&self) -> PlatformStorageNames {
            PlatformStorageNames {
                hardware: "Secure Enclave".to_owned(),
                hybrid: "Secure Enclave and login keychain".to_owned(),
                software_system: "login keychain".to_owned(),
                software_file: "an owner-only file in the data directory".to_owned(),
            }
        }

        fn is_supported_storage_platform(&self, _storage: &StorageReference) -> bool {
            true
        }

        fn probe_capability(
            &self,
            target: ProbeTarget,
            _ctx: &mut ProbeStepContext<'_>,
        ) -> CapabilityProbeResult {
            self.probe_results
                .lock()
                .unwrap()
                .get(&target)
                .cloned()
                .unwrap_or(CapabilityProbeResult::Available {
                    storage_label: "test store".to_owned(),
                })
        }

        fn create(
            &self,
            target: BackendCreateTarget,
            _label: &str,
        ) -> std::result::Result<BackendCreatedKey, BackendError> {
            if self.fail_create.load(Ordering::SeqCst) {
                return Err(BackendError::Blocked {
                    cause: CustodyBlockCause::StoreLocked,
                    detail: "test backend create refused".to_owned(),
                    remediation: "Unlock and retry.".to_owned(),
                });
            }
            let item = ItemId::random();
            let signer = test_signer_for(target);
            let storage = match target {
                BackendCreateTarget::SoftwareSystem => StorageReference::MacosKeychain { item },
                BackendCreateTarget::HardwareMlDsa87 | BackendCreateTarget::HardwareMlDsa65 => {
                    StorageReference::MacosSecureEnclave {
                        item,
                        envelope_checksum: Fingerprint::from_bytes([0xab; 32]).to_hex(),
                    }
                }
                BackendCreateTarget::Hybrid => StorageReference::MacosHybrid {
                    p256_enclave_item: item,
                    p256_envelope_checksum: Fingerprint::from_bytes([0xcd; 32]).to_hex(),
                    ml_dsa_65_keychain_item: ItemId::random(),
                },
            };
            self.keys.lock().unwrap().insert(item, signer.clone());
            Ok(BackendCreatedKey { storage, signer })
        }

        fn open(
            &self,
            _kind: IdentityKind,
            storage: &StorageReference,
        ) -> std::result::Result<IdentitySigner, BackendError> {
            if self.fail_open_permanent.load(Ordering::SeqCst) {
                return Err(BackendError::Permanent {
                    cause: PermanentLossCause::HardwareRefusal,
                    detail: "simulated permanent hardware loss".to_owned(),
                });
            }
            let item = match storage {
                StorageReference::MacosKeychain { item }
                | StorageReference::MacosSecureEnclave { item, .. }
                | StorageReference::MacosHybrid {
                    p256_enclave_item: item,
                    ..
                } => *item,
                _ => {
                    return Err(BackendError::Permanent {
                        cause: PermanentLossCause::KeyErased,
                        detail: "not found".to_owned(),
                    });
                }
            };
            self.keys
                .lock()
                .unwrap()
                .get(&item)
                .cloned()
                .ok_or_else(|| BackendError::Permanent {
                    cause: PermanentLossCause::KeyErased,
                    detail: "missing test key".to_owned(),
                })
        }

        fn delete_external(
            &self,
            storage: &StorageReference,
        ) -> std::result::Result<(), BackendError> {
            self.deleted.lock().unwrap().push(storage.clone());
            if let StorageReference::MacosKeychain { item }
            | StorageReference::MacosSecureEnclave { item, .. }
            | StorageReference::MacosHybrid {
                p256_enclave_item: item,
                ..
            } = storage
            {
                self.keys.lock().unwrap().remove(item);
            }
            Ok(())
        }
    }

    #[derive(Default)]
    struct SpyServingControl {
        pauses: AtomicUsize,
        resumes: AtomicUsize,
        unstarted: AtomicUsize,
    }

    impl LiveServingControl for SpyServingControl {
        fn pause_serving(&self) -> Result<()> {
            self.pauses.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn resume_serving(&self) -> Result<()> {
            self.resumes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn leave_serving_unstarted(&self) {
            self.unstarted.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Clone, Debug)]
    enum TargetBehavior {
        AckAfter(Duration),
        FailAfter(Duration, &'static str),
        HangForever,
    }

    /// Simulates remote servers and relays holding old authority entries so we
    /// can test partial 2s live withdrawal, zero calls on offline/reset, and
    /// lingering authority on unreached machines/relays!
    #[derive(Default)]
    struct SpyCleanupTransport {
        remote_behaviors: Mutex<HashMap<String, TargetBehavior>>,
        relay_behaviors: Mutex<HashMap<String, TargetBehavior>>,
        /// Remotes/relays still retaining the old server's fingerprint.
        remote_authority: Mutex<HashMap<String, Vec<Fingerprint>>>,
        relay_authority: Mutex<HashMap<String, Vec<Fingerprint>>>,
        remote_calls: Mutex<Vec<(String, Fingerprint)>>,
        relay_calls: Mutex<Vec<(String, Fingerprint)>>,
    }

    impl SpyCleanupTransport {
        fn seed_remote(&self, name: &str, old_fp: Fingerprint, behavior: TargetBehavior) {
            self.remote_behaviors
                .lock()
                .unwrap()
                .insert(name.to_owned(), behavior);
            self.remote_authority
                .lock()
                .unwrap()
                .entry(name.to_owned())
                .or_default()
                .push(old_fp);
        }

        fn seed_relay(&self, address: &str, old_fp: Fingerprint, behavior: TargetBehavior) {
            self.relay_behaviors
                .lock()
                .unwrap()
                .insert(address.to_owned(), behavior);
            self.relay_authority
                .lock()
                .unwrap()
                .entry(address.to_owned())
                .or_default()
                .push(old_fp);
        }

        /// Simulates pairing/logging in again under a fresh PQ fingerprint:
        /// adds `new_fp` WITHOUT removing any surviving `old_fp` entry!
        fn add_new_pairing_and_login(&self, remote: &str, relay: &str, new_fp: Fingerprint) {
            self.remote_authority
                .lock()
                .unwrap()
                .entry(remote.to_owned())
                .or_default()
                .push(new_fp);
            self.relay_authority
                .lock()
                .unwrap()
                .entry(relay.to_owned())
                .or_default()
                .push(new_fp);
        }

        fn remote_still_trusts(&self, remote: &str, fp: Fingerprint) -> bool {
            self.remote_authority
                .lock()
                .unwrap()
                .get(remote)
                .is_some_and(|list| list.contains(&fp))
        }

        fn relay_still_trusts(&self, relay: &str, fp: Fingerprint) -> bool {
            self.relay_authority
                .lock()
                .unwrap()
                .get(relay)
                .is_some_and(|list| list.contains(&fp))
        }
    }

    impl LiveCleanupTransport for SpyCleanupTransport {
        fn withdraw_from_remote<'a>(
            &'a self,
            remote_name: &'a str,
            _remote_fingerprint: &'a str,
            old_identity: &'a LoadedIdentity,
        ) -> BoxFuture<'a, std::result::Result<(), String>> {
            let fp = old_identity.fingerprint();
            self.remote_calls
                .lock()
                .unwrap()
                .push((remote_name.to_owned(), fp));
            let behavior = self
                .remote_behaviors
                .lock()
                .unwrap()
                .get(remote_name)
                .cloned()
                .unwrap_or(TargetBehavior::AckAfter(Duration::ZERO));
            let name = remote_name.to_owned();
            Box::pin(async move {
                match behavior {
                    TargetBehavior::AckAfter(delay) => {
                        if !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                        if let Some(list) = self.remote_authority.lock().unwrap().get_mut(&name) {
                            list.retain(|entry| *entry != fp);
                        }
                        Ok(())
                    }
                    TargetBehavior::FailAfter(delay, reason) => {
                        if !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                        Err(reason.to_owned())
                    }
                    TargetBehavior::HangForever => std::future::pending().await,
                }
            })
        }

        fn forget_relay_login<'a>(
            &'a self,
            relay_address: &'a str,
            old_identity: &'a LoadedIdentity,
        ) -> BoxFuture<'a, std::result::Result<(), String>> {
            let fp = old_identity.fingerprint();
            self.relay_calls
                .lock()
                .unwrap()
                .push((relay_address.to_owned(), fp));
            let behavior = self
                .relay_behaviors
                .lock()
                .unwrap()
                .get(relay_address)
                .cloned()
                .unwrap_or(TargetBehavior::AckAfter(Duration::ZERO));
            let address = relay_address.to_owned();
            Box::pin(async move {
                match behavior {
                    TargetBehavior::AckAfter(delay) => {
                        if !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                        if let Some(list) = self.relay_authority.lock().unwrap().get_mut(&address) {
                            list.retain(|entry| *entry != fp);
                        }
                        Ok(())
                    }
                    TargetBehavior::FailAfter(delay, reason) => {
                        if !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                        Err(reason.to_owned())
                    }
                    TargetBehavior::HangForever => std::future::pending().await,
                }
            })
        }
    }

    struct FailAtClearStep(TrustClearStep);

    impl ReplacementStepHook for FailAtClearStep {
        fn before_step(&self, step: TrustClearStep) -> Result<()> {
            if step == self.0 {
                anyhow::bail!("injected durable failure at {step:?}");
            }
            Ok(())
        }
    }

    fn fp_hex(byte: u8) -> String {
        Fingerprint::from_bytes([byte; 32]).to_hex()
    }

    fn write_json(path: &Path, value: &Value) {
        fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn make_custody(dir: &Path, backend: Arc<TestBackend>) -> IdentityCustody {
        IdentityCustody::new(IdentityCustodyConfig::new(
            dir.to_path_buf(),
            "test",
            true,
            backend,
        ))
    }

    fn install_initial_identity(custody: &IdentityCustody) -> LoadedIdentity {
        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                grants_consent: Some(SoftwareFallbackTier::File),
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        custody
            .install(verified, InstallMode::FirstUse)
            .unwrap()
            .loaded
    }

    fn seed_pq_trust(dir: &Path, old_fp: Fingerprint) {
        write_json(
            &dir.join("peers.json"),
            &json!([
                {
                    "id": fp_hex(0x11),
                    "public_key": [1, 2, 3],
                    "name": "peer-one",
                    "capabilities": ["sessions:read", "sessions:operate", "agents:remote"],
                    "posture_ceiling": "unrestricted"
                }
            ]),
        );
        write_json(&dir.join("revoked-peers.json"), &json!([fp_hex(0x22)]));
        write_json(
            &dir.join(REMOTES_FILE),
            &json!([
                { "name": "fast-remote", "fingerprint": fp_hex(0x31), "ways": [], "public_key": [1] },
                { "name": "failing-remote", "fingerprint": fp_hex(0x32), "ways": [], "public_key": [2] },
                { "name": "slow-remote", "fingerprint": fp_hex(0x33), "ways": [], "public_key": [3] }
            ]),
        );
        let wsl_store = WslDistroStore::load(dir).unwrap();
        wsl_store
            .upsert(WslDistroRecord {
                distro: "Ubuntu-24.04".to_owned(),
                remote_name: "Ubuntu-24.04".to_owned(),
                vsock_port: 0x5348_0001,
                linux_executable: "/home/user/.local/bin/shaman".to_owned(),
            })
            .unwrap();
        write_wsl_serving_state(
            dir,
            &WslServingState {
                enabled: true,
                port: Some(0x5349_0010),
            },
        )
        .unwrap();
        write_json(
            &dir.join(RELAYS_FILE),
            &json!([
                {
                    "address": "https://fast-relay.example.com",
                    "logged_in": true,
                    "login_fingerprint": old_fp.to_hex(),
                    "serve_through": true
                },
                {
                    "address": "https://slow-relay.example.com",
                    "logged_in": true,
                    "login_fingerprint": old_fp.to_hex(),
                    "serve_through": false
                }
            ]),
        );
        // Settings & configuration pins (`shaman.json` / `shaman.jsonc` with `serving.relays`).
        write_json(
            &dir.join("shaman.json"),
            &json!({
                "serving": {
                    "enabled": true,
                    "relays": ["https://fast-relay.example.com"]
                }
            }),
        );
        fs::write(
            dir.join("shaman.jsonc"),
            b"// pinned relay config\n{\"serving\":{\"enabled\":true,\"relays\":[\"https://fast-relay.example.com\"]}}\n",
        )
        .unwrap();
    }

    fn assert_settings_and_pins_preserved(dir: &Path) {
        assert_eq!(
            read_json(&dir.join("shaman.json")),
            json!({
                "serving": {
                    "enabled": true,
                    "relays": ["https://fast-relay.example.com"]
                }
            })
        );
        assert!(
            fs::read_to_string(dir.join("shaman.jsonc"))
                .unwrap()
                .contains("https://fast-relay.example.com")
        );
    }

    #[test]
    fn lingering_authority_warning_uses_plain_english_without_capitalised_domain_terms() {
        assert_lowercase_domain_terms(LINGERING_AUTHORITY_WARNING);
        assert!(LINGERING_AUTHORITY_WARNING.contains("compromise"));
        assert!(LINGERING_AUTHORITY_WARNING.contains("remove surviving"));
    }

    #[tokio::test]
    async fn failed_preparation_leaves_old_identity_and_all_trust_completely_intact() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(TestBackend::default());
        let custody = make_custody(dir.path(), backend.clone());
        let old = install_initial_identity(&custody);
        seed_pq_trust(dir.path(), old.fingerprint());

        // Inject backend creation failure.
        backend.fail_create.store(true, Ordering::SeqCst);

        let serving = Arc::new(SpyServingControl::default());
        let transport = Arc::new(SpyCleanupTransport::default());
        let coord = PqIdentityCoordinator::new(
            custody.clone(),
            serving.clone(),
            Arc::new(OfflineTrustTeardown),
            transport.clone(),
        );

        let err = coord
            .upgrade_or_rotate(
                CoordinationMode::Live,
                PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::System),
                    grants_consent: None,
                },
            )
            .await
            .err()
            .expect("preparation failure must abort replacement");
        assert!(matches!(err, CoordinationError::PreparationFailed(_)));

        // Zero blast radius: serving never paused, no network calls, all trust intact, old identity active!
        assert_eq!(serving.pauses.load(Ordering::SeqCst), 0);
        assert!(transport.remote_calls.lock().unwrap().is_empty());
        assert!(transport.relay_calls.lock().unwrap().is_empty());
        assert_eq!(
            read_json(&dir.path().join("peers.json"))
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            read_json(&dir.path().join("revoked-peers.json"))
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            read_json(&dir.path().join(REMOTES_FILE))
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            read_json(&dir.path().join(WSL_DISTROS_FILE))
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            read_json(&dir.path().join(RELAYS_FILE))[0]["logged_in"],
            json!(true)
        );
        assert_eq!(custody.load().unwrap().fingerprint(), old.fingerprint());
    }

    #[tokio::test(start_paused = true)]
    async fn live_rotation_runs_parallel_partial_withdrawal_within_2s_and_surfaces_lingering_authority()
     {
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(TestBackend::default());
        let custody = make_custody(dir.path(), backend.clone());
        let old = install_initial_identity(&custody);
        let old_fp = old.fingerprint();
        seed_pq_trust(dir.path(), old_fp);

        // Dismiss an upgrade notice for the old identity to prove replacement clears it while
        // preserving per-tier software consent.
        custody
            .dismiss_upgrade_notice(&old_fp, IdentityKind::HybridMlDsa65EcdsaP256Sha512)
            .unwrap();

        let transport = Arc::new(SpyCleanupTransport::default());
        transport.seed_remote(
            "fast-remote",
            old_fp,
            TargetBehavior::AckAfter(Duration::from_millis(200)),
        );
        transport.seed_remote(
            "failing-remote",
            old_fp,
            TargetBehavior::FailAfter(Duration::from_millis(100), "unreachable"),
        );
        transport.seed_remote("slow-remote", old_fp, TargetBehavior::HangForever);
        transport.seed_relay(
            "https://fast-relay.example.com",
            old_fp,
            TargetBehavior::AckAfter(Duration::from_millis(250)),
        );
        transport.seed_relay(
            "https://slow-relay.example.com",
            old_fp,
            TargetBehavior::HangForever,
        );

        let serving = Arc::new(SpyServingControl::default());
        let coord = PqIdentityCoordinator::new(
            custody.clone(),
            serving.clone(),
            Arc::new(OfflineTrustTeardown),
            transport.clone(),
        );
        // Uses exact production 2-second budget with virtual tokio time (zero real sleep!).
        let start = tokio::time::Instant::now();
        let outcome = coord
            .upgrade_or_rotate(
                CoordinationMode::Live,
                PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::System),
                    grants_consent: Some(SoftwareFallbackTier::System),
                },
            )
            .await
            .unwrap();
        let elapsed = start.elapsed();

        assert_eq!(elapsed, LIVE_CLEANUP_BUDGET);
        assert_eq!(outcome.old_fingerprint, Some(old_fp));
        assert_ne!(outcome.new_identity.fingerprint(), old_fp);
        assert_eq!(serving.pauses.load(Ordering::SeqCst), 1);
        assert_eq!(serving.resumes.load(Ordering::SeqCst), 1);

        // Partial live withdrawal: fast remote & fast relay acked; failing/slow ones unreached!
        assert!(outcome.live_cleanup.attempted);
        assert!(outcome.live_cleanup.budget_expired);
        assert_eq!(outcome.live_cleanup.remotes_attempted, 3);
        assert_eq!(outcome.live_cleanup.remotes_acknowledged, 1);
        assert_eq!(
            outcome.live_cleanup.remotes_unreached,
            vec!["failing-remote".to_owned(), "slow-remote".to_owned()]
        );
        assert_eq!(outcome.live_cleanup.relays_attempted, 2);
        assert_eq!(outcome.live_cleanup.relays_acknowledged, 1);
        assert_eq!(
            outcome.live_cleanup.relays_unreached,
            vec!["https://slow-relay.example.com".to_owned()]
        );

        // Every withdrawal/forget call authenticated under the OLD fingerprint (no succession proof).
        for (_, used_fp) in transport.remote_calls.lock().unwrap().iter() {
            assert_eq!(*used_fp, old_fp);
        }
        for (_, used_fp) in transport.relay_calls.lock().unwrap().iter() {
            assert_eq!(*used_fp, old_fp);
        }

        // Local trust cleared; relay addresses, serve_through, and wsl-serving.json preserved!
        assert_eq!(read_json(&dir.path().join("peers.json")), json!([]));
        assert_eq!(read_json(&dir.path().join("revoked-peers.json")), json!([]));
        assert_eq!(read_json(&dir.path().join(REMOTES_FILE)), json!([]));
        assert_eq!(read_json(&dir.path().join(WSL_DISTROS_FILE)), json!([]));
        let relays = read_json(&dir.path().join(RELAYS_FILE));
        assert_eq!(
            relays[0]["address"],
            json!("https://fast-relay.example.com")
        );
        assert_eq!(relays[0]["serve_through"], json!(true));
        assert_eq!(relays[0]["logged_in"], json!(false));
        assert!(relays[0].get("login_fingerprint").is_none());
        assert_eq!(
            read_wsl_serving_state(dir.path()).unwrap(),
            WslServingState {
                enabled: true,
                port: Some(0x5349_0010),
            }
        );
        assert_settings_and_pins_preserved(dir.path());

        // Dismissed upgrades cleared; per-tier software consent preserved!
        let policy = PqIdentityPolicy::read(dir.path()).unwrap();
        assert!(policy.dismissed_upgrades.is_empty());
        assert!(policy.software_consent.file);
        assert!(policy.software_consent.system);

        // Lingering remote authority: fast remote/relay dropped old_fp, while slow/failing
        // ones STILL retain old_fp even AFTER pairing/logging in again with the new fingerprint!
        assert!(!transport.remote_still_trusts("fast-remote", old_fp));
        assert!(!transport.relay_still_trusts("https://fast-relay.example.com", old_fp));
        assert!(transport.remote_still_trusts("slow-remote", old_fp));
        assert!(transport.relay_still_trusts("https://slow-relay.example.com", old_fp));

        let new_fp = outcome.new_identity.fingerprint();
        transport.add_new_pairing_and_login(
            "slow-remote",
            "https://slow-relay.example.com",
            new_fp,
        );
        assert!(
            transport.remote_still_trusts("slow-remote", old_fp),
            "re-pairing under a new fingerprint does not revoke lingering old authority"
        );
        assert!(
            transport.relay_still_trusts("https://slow-relay.example.com", old_fp),
            "re-logging in under a new fingerprint does not revoke lingering old login"
        );
        assert_eq!(
            outcome.lingering_authority_warning,
            LINGERING_AUTHORITY_WARNING
        );
    }

    #[tokio::test]
    async fn offline_rotation_recovery_and_live_or_offline_reset_contact_nobody() {
        // 1. Offline rotation contacts nobody and clears trust before installing new marker.
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(TestBackend::default());
        let custody = make_custody(dir.path(), backend.clone());
        let old = install_initial_identity(&custody);
        seed_pq_trust(dir.path(), old.fingerprint());

        let transport = Arc::new(SpyCleanupTransport::default());
        let serving = Arc::new(SpyServingControl::default());
        let coord = PqIdentityCoordinator::new(
            custody.clone(),
            serving.clone(),
            Arc::new(OfflineTrustTeardown),
            transport.clone(),
        );
        let outcome = coord
            .upgrade_or_rotate(
                CoordinationMode::Offline,
                PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::System),
                    grants_consent: None,
                },
            )
            .await
            .unwrap();
        assert!(!outcome.live_cleanup.attempted);
        assert!(transport.remote_calls.lock().unwrap().is_empty());
        assert!(transport.relay_calls.lock().unwrap().is_empty());
        assert_eq!(serving.pauses.load(Ordering::SeqCst), 0);
        assert_eq!(read_json(&dir.path().join("peers.json")), json!([]));
        assert_eq!(
            custody.load().unwrap().fingerprint(),
            outcome.new_identity.fingerprint()
        );

        // 2. Guarded recovery from permanent loss contacts nobody and succeeds with new verified identity.
        let lost_fp = outcome.new_identity.fingerprint();
        seed_pq_trust(dir.path(), lost_fp);
        backend.fail_open_permanent.store(true, Ordering::SeqCst);
        let recovered = coord
            .recover(
                CoordinationMode::Live,
                PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::File),
                    grants_consent: None,
                },
            )
            .await
            .unwrap();
        assert!(!recovered.live_cleanup.attempted);
        assert!(transport.remote_calls.lock().unwrap().is_empty());
        assert!(transport.relay_calls.lock().unwrap().is_empty());
        assert_eq!(recovered.old_fingerprint, Some(lost_fp));
        assert_ne!(recovered.new_identity.fingerprint(), lost_fp);
        assert_eq!(read_json(&dir.path().join("peers.json")), json!([]));

        // 3. Live AND Offline reset contact nobody, clear trust, defer creation to first use!
        for mode in [CoordinationMode::Live, CoordinationMode::Offline] {
            let dir = tempfile::tempdir().unwrap();
            let backend = Arc::new(TestBackend::default());
            let custody = make_custody(dir.path(), backend);
            let old = install_initial_identity(&custody);
            seed_pq_trust(dir.path(), old.fingerprint());

            let transport = Arc::new(SpyCleanupTransport::default());
            let serving = Arc::new(SpyServingControl::default());
            let coord = PqIdentityCoordinator::new(
                custody.clone(),
                serving.clone(),
                Arc::new(OfflineTrustTeardown),
                transport.clone(),
            );
            let reset = coord.reset(mode).await.unwrap();
            assert_eq!(reset.old_fingerprint, Some(old.fingerprint()));
            assert!(transport.remote_calls.lock().unwrap().is_empty());
            assert!(transport.relay_calls.lock().unwrap().is_empty());
            assert_eq!(
                reset.lingering_authority_warning,
                LINGERING_AUTHORITY_WARNING
            );
            assert!(!dir.path().join(IDENTITY_MARKER_FILE).exists());
            assert_eq!(
                custody.status().unwrap().record,
                IdentityRecordState::Absent
            );
            assert_eq!(read_json(&dir.path().join("peers.json")), json!([]));
            assert_eq!(read_json(&dir.path().join(REMOTES_FILE)), json!([]));
            assert_eq!(read_json(&dir.path().join(WSL_DISTROS_FILE)), json!([]));
            assert_eq!(
                read_json(&dir.path().join(RELAYS_FILE))[0]["logged_in"],
                json!(false)
            );
            assert_eq!(
                read_json(&dir.path().join(RELAYS_FILE))[0]["serve_through"],
                json!(true)
            );
            assert!(read_wsl_serving_state(dir.path()).unwrap().enabled);
            assert_settings_and_pins_preserved(dir.path());
            // Software consent preserved across reset!
            assert!(
                PqIdentityPolicy::read(dir.path())
                    .unwrap()
                    .software_consent
                    .file
            );
            if mode == CoordinationMode::Live {
                assert_eq!(serving.unstarted.load(Ordering::SeqCst), 1);
                assert_eq!(serving.resumes.load(Ordering::SeqCst), 0);
            }
        }
    }

    #[tokio::test]
    async fn interrupting_every_durable_clear_step_prevents_stale_grant_from_attaching_to_new_pin()
    {
        for &step in &TrustClearStep::PRE_MARKER_STEPS {
            let dir = tempfile::tempdir().unwrap();
            let backend = Arc::new(TestBackend::default());
            let custody = make_custody(dir.path(), backend.clone());
            let old = install_initial_identity(&custody);
            let old_fp = old.fingerprint();
            seed_pq_trust(dir.path(), old_fp);

            let coord = PqIdentityCoordinator::new(
                custody.clone(),
                Arc::new(NoopServingControl),
                Arc::new(OfflineTrustTeardown),
                Arc::new(NoopCleanupTransport),
            )
            .with_step_hook(Arc::new(FailAtClearStep(step)));

            let err = coord
                .upgrade_or_rotate(
                    CoordinationMode::Offline,
                    PrepareRequest {
                        target: SelectedTarget::Software(SoftwareFallbackTier::System),
                        grants_consent: None,
                    },
                )
                .await
                .err()
                .expect("expected injected failure");
            assert!(
                matches!(err, CoordinationError::TrustClearFailed { step: s, .. } if s == step),
                "unexpected error for {step:?}: {err:?}"
            );

            // CRITICAL INVARIANT: Old marker MUST STILL STAND (new pin was NEVER installed!),
            // and the discarded replacement external key was cleaned up (zero orphans!).
            assert_eq!(
                custody.load().unwrap().fingerprint(),
                old_fp,
                "new pin must never be installed when {step:?} fails"
            );
            assert_eq!(
                backend.deleted.lock().unwrap().len(),
                1,
                "discarded replacement must clean up its external key when {step:?} fails"
            );

            // Reset interrupted at the same step also refuses to delete the old marker!
            let err_reset = coord
                .reset(CoordinationMode::Offline)
                .await
                .expect_err("expected injected reset failure");
            assert!(matches!(
                err_reset,
                CoordinationError::TrustClearFailed { step: s, .. } if s == step
            ));
            assert!(
                dir.path().join(IDENTITY_MARKER_FILE).exists(),
                "old marker must remain when reset fails at {step:?}"
            );
        }

        // Also test failure at CommitMarkerChange (after trust cleared) -> MarkerChangeFailedAfterClear.
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(TestBackend::default());
        let custody = make_custody(dir.path(), backend);
        let old = install_initial_identity(&custody);
        seed_pq_trust(dir.path(), old.fingerprint());

        let coord = PqIdentityCoordinator::new(
            custody.clone(),
            Arc::new(NoopServingControl),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopCleanupTransport),
        )
        .with_step_hook(Arc::new(FailAtClearStep(
            TrustClearStep::CommitMarkerChange,
        )));

        let err = coord
            .upgrade_or_rotate(
                CoordinationMode::Offline,
                PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::System),
                    grants_consent: None,
                },
            )
            .await
            .err()
            .expect("expected marker commit failure");
        assert!(matches!(
            err,
            CoordinationError::MarkerChangeFailedAfterClear { .. }
        ));
        // Local trust IS cleared, and old marker still stands (no new pin with stale grants).
        assert_eq!(read_json(&dir.path().join("peers.json")), json!([]));
        assert_eq!(custody.load().unwrap().fingerprint(), old.fingerprint());
    }

    #[tokio::test]
    async fn pending_legacy_migration_journal_and_unretired_pk8_block_custody_and_coordinator() {
        // 1. Interrupted legacy migration journal blocks install (FirstUse & Replace),
        //    load, abandon_for_reset, and coordinator operations.
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(LEGACY_MIGRATION_JOURNAL_FILE),
            b"{\"version\":1}",
        )
        .unwrap();

        let backend = Arc::new(TestBackend::default());
        let custody = make_custody(dir.path(), backend);

        for mode in [InstallMode::FirstUse, InstallMode::Replace] {
            let prepared = custody
                .prepare(PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::File),
                    grants_consent: None,
                })
                .unwrap();
            let verified = custody.verify(prepared).unwrap();
            assert!(
                custody.install(verified, mode).is_err(),
                "install({mode:?}) must refuse while legacy migration journal is pending"
            );
        }
        assert!(matches!(
            custody.load(),
            Err(CustodyFailure::Persistence { .. })
        ));
        assert!(matches!(
            custody.abandon_for_reset(),
            Err(CustodyFailure::Persistence { .. })
        ));

        let coord = PqIdentityCoordinator::new(
            custody,
            Arc::new(NoopServingControl),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopCleanupTransport),
        );
        assert!(matches!(
            coord.reset(CoordinationMode::Offline).await,
            Err(CoordinationError::PendingLegacyMigration { .. })
        ));

        // 2. Unretired unmarked `server-identity.pk8` ALSO blocks install (FirstUse & Replace),
        //    load, abandon_for_reset, and coordinator operations!
        let dir2 = tempfile::tempdir().unwrap();
        let legacy_key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        fs::write(
            dir2.path().join(LEGACY_KEY_FILE),
            legacy_key.serialize_der(),
        )
        .unwrap();

        let custody2 = make_custody(dir2.path(), Arc::new(TestBackend::default()));
        for mode in [InstallMode::FirstUse, InstallMode::Replace] {
            let prepared = custody2
                .prepare(PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::File),
                    grants_consent: None,
                })
                .unwrap();
            let verified = custody2.verify(prepared).unwrap();
            assert!(
                custody2.install(verified, mode).is_err(),
                "install({mode:?}) must refuse while unretired server-identity.pk8 exists"
            );
        }
        assert!(matches!(
            custody2.load(),
            Err(CustodyFailure::Persistence { .. })
        ));
        assert!(matches!(
            custody2.abandon_for_reset(),
            Err(CustodyFailure::Persistence { .. })
        ));
        let coord2 = PqIdentityCoordinator::new(
            custody2,
            Arc::new(NoopServingControl),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopCleanupTransport),
        );
        assert!(matches!(
            coord2.reset(CoordinationMode::Offline).await,
            Err(CoordinationError::PendingLegacyMigration { .. })
        ));
    }

    #[tokio::test]
    async fn upgrade_to_strongest_selects_strongest_available_and_aborts_cleanly_when_unavailable_or_cancelled()
     {
        // 1. Hardware ML-DSA-87 available alongside Hybrid -> goes straight to HardwareMlDsa87!
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(TestBackend::default());
        let custody = make_custody(dir.path(), backend.clone());
        let old = install_initial_identity(&custody);
        seed_pq_trust(dir.path(), old.fingerprint());

        let coord = PqIdentityCoordinator::new(
            custody.clone(),
            Arc::new(NoopServingControl),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopCleanupTransport),
        );
        let cancel = ProbeCancellation::new();
        let upgraded = coord
            .upgrade_to_strongest(CoordinationMode::Offline, &cancel, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(upgraded.new_identity.kind(), IdentityKind::HardwareMlDsa87);
        assert_eq!(read_json(&dir.path().join("peers.json")), json!([]));
        assert_settings_and_pins_preserved(dir.path());

        // Already at strongest (HardwareMlDsa87) -> UpgradeUnavailable, nothing changed!
        let err = coord
            .upgrade_to_strongest(CoordinationMode::Offline, &cancel, &mut |_| {})
            .await
            .err()
            .expect("already at strongest must return UpgradeUnavailable");
        assert!(matches!(err, CoordinationError::UpgradeUnavailable { .. }));
        assert_eq!(
            custody.load().unwrap().fingerprint(),
            upgraded.new_identity.fingerprint()
        );

        // 2. Hardware 87 & 65 confirmed unsupported, Hybrid available -> upgrades straight to Hybrid!
        let dir2 = tempfile::tempdir().unwrap();
        let backend2 = Arc::new(TestBackend::default());
        backend2.set_probe(
            ProbeTarget::HardwareMlDsa87,
            CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::AlgorithmUnsupported,
                detail: "no 87".to_owned(),
                remedy: None,
            },
        );
        backend2.set_probe(
            ProbeTarget::HardwareMlDsa65,
            CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::AlgorithmUnsupported,
                detail: "no 65".to_owned(),
                remedy: None,
            },
        );
        let custody2 = make_custody(dir2.path(), backend2);
        let old2 = install_initial_identity(&custody2);
        seed_pq_trust(dir2.path(), old2.fingerprint());
        let coord2 = PqIdentityCoordinator::new(
            custody2.clone(),
            Arc::new(NoopServingControl),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopCleanupTransport),
        );

        // Cancelled probe leaves everything untouched!
        let cancelled = ProbeCancellation::new();
        cancelled.cancel();
        let cancel_err = coord2
            .upgrade_to_strongest(CoordinationMode::Offline, &cancelled, &mut |_| {})
            .await
            .err()
            .expect("cancelled probe must abort upgrade");
        assert!(matches!(
            cancel_err,
            CoordinationError::UpgradeUnavailable { .. }
        ));
        assert_eq!(
            read_json(&dir2.path().join("peers.json"))
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // Uncancelled probe upgrades to Hybrid!
        let hybrid_outcome = coord2
            .upgrade_to_strongest(
                CoordinationMode::Offline,
                &ProbeCancellation::new(),
                &mut |_| {},
            )
            .await
            .unwrap();
        assert_eq!(
            hybrid_outcome.new_identity.kind(),
            IdentityKind::HybridMlDsa65EcdsaP256Sha512
        );
        assert_eq!(read_json(&dir2.path().join("peers.json")), json!([]));
    }

    #[tokio::test]
    async fn resuming_interrupted_offline_and_live_replacement_and_reset_completes_cleanly() {
        let all_steps = [
            TrustClearStep::ClearLivePending,
            TrustClearStep::ClearPeers,
            TrustClearStep::ClearRevocations,
            TrustClearStep::ClearRemotes,
            TrustClearStep::ClearWslDistros,
            TrustClearStep::ClearRelayLogins,
            TrustClearStep::CommitMarkerChange,
        ];

        for mode in [CoordinationMode::Offline, CoordinationMode::Live] {
            for &step in &all_steps {
                // --- Part A: Interrupt replacement at `step`, then resume to completion ---
                let dir = tempfile::tempdir().unwrap();
                let backend = Arc::new(TestBackend::default());
                let custody = make_custody(dir.path(), backend);
                let old = install_initial_identity(&custody);
                seed_pq_trust(dir.path(), old.fingerprint());

                let serving = Arc::new(SpyServingControl::default());
                let failing_coord = PqIdentityCoordinator::new(
                    custody.clone(),
                    serving.clone(),
                    Arc::new(OfflineTrustTeardown),
                    Arc::new(NoopCleanupTransport),
                )
                .with_step_hook(Arc::new(FailAtClearStep(step)));

                let _ = failing_coord
                    .upgrade_or_rotate(
                        mode,
                        PrepareRequest {
                            target: SelectedTarget::Software(SoftwareFallbackTier::System),
                            grants_consent: None,
                        },
                    )
                    .await
                    .err()
                    .expect("expected injected failure");
                // Old identity MUST still stand!
                assert_eq!(custody.load().unwrap().fingerprint(), old.fingerprint());
                if mode == CoordinationMode::Live {
                    assert_eq!(serving.pauses.load(Ordering::SeqCst), 1);
                    assert_eq!(serving.resumes.load(Ordering::SeqCst), 1);
                }

                // Resume without fault -> completes cleanly!
                let clean_coord = PqIdentityCoordinator::new(
                    custody.clone(),
                    serving.clone(),
                    Arc::new(OfflineTrustTeardown),
                    Arc::new(NoopCleanupTransport),
                );
                let outcome = clean_coord
                    .upgrade_or_rotate(
                        mode,
                        PrepareRequest {
                            target: SelectedTarget::Software(SoftwareFallbackTier::System),
                            grants_consent: None,
                        },
                    )
                    .await
                    .unwrap();
                assert_ne!(outcome.new_identity.fingerprint(), old.fingerprint());
                assert_eq!(read_json(&dir.path().join("peers.json")), json!([]));
                assert_eq!(read_json(&dir.path().join(REMOTES_FILE)), json!([]));
                assert_eq!(read_json(&dir.path().join(WSL_DISTROS_FILE)), json!([]));
                assert_settings_and_pins_preserved(dir.path());
                if mode == CoordinationMode::Live {
                    assert_eq!(serving.pauses.load(Ordering::SeqCst), 2);
                    assert_eq!(serving.resumes.load(Ordering::SeqCst), 2);
                } else {
                    assert_eq!(serving.pauses.load(Ordering::SeqCst), 0);
                    assert_eq!(serving.resumes.load(Ordering::SeqCst), 0);
                }

                // --- Part B: Interrupt reset at `step`, then resume to completion ---
                let dir_r = tempfile::tempdir().unwrap();
                let backend_r = Arc::new(TestBackend::default());
                let custody_r = make_custody(dir_r.path(), backend_r);
                let old_r = install_initial_identity(&custody_r);
                seed_pq_trust(dir_r.path(), old_r.fingerprint());

                let serving_r = Arc::new(SpyServingControl::default());
                let failing_reset = PqIdentityCoordinator::new(
                    custody_r.clone(),
                    serving_r.clone(),
                    Arc::new(OfflineTrustTeardown),
                    Arc::new(NoopCleanupTransport),
                )
                .with_step_hook(Arc::new(FailAtClearStep(step)));

                let _ = failing_reset
                    .reset(mode)
                    .await
                    .expect_err("expected injected reset failure");
                assert!(dir_r.path().join(IDENTITY_MARKER_FILE).exists());
                if mode == CoordinationMode::Live {
                    assert_eq!(serving_r.pauses.load(Ordering::SeqCst), 1);
                    if step == TrustClearStep::CommitMarkerChange {
                        assert_eq!(serving_r.unstarted.load(Ordering::SeqCst), 1);
                    } else {
                        assert_eq!(serving_r.resumes.load(Ordering::SeqCst), 1);
                    }
                }

                let clean_reset = PqIdentityCoordinator::new(
                    custody_r.clone(),
                    serving_r.clone(),
                    Arc::new(OfflineTrustTeardown),
                    Arc::new(NoopCleanupTransport),
                );
                let reset_outcome = clean_reset.reset(mode).await.unwrap();
                assert_eq!(reset_outcome.old_fingerprint, Some(old_r.fingerprint()));
                assert_eq!(
                    custody_r.status().unwrap().record,
                    IdentityRecordState::Absent
                );
                assert_eq!(read_json(&dir_r.path().join("peers.json")), json!([]));
                assert_settings_and_pins_preserved(dir_r.path());
                if mode == CoordinationMode::Live {
                    assert!(serving_r.unstarted.load(Ordering::SeqCst) >= 1);
                }
            }
        }
    }

    struct DynamicPeerCeilings(Mutex<HashMap<String, PostureCeiling>>);

    impl PeerCeilings for DynamicPeerCeilings {
        fn posture_ceiling(&self, peer: &str) -> Option<PostureCeiling> {
            self.0.lock().unwrap().get(peer).copied()
        }

        fn allows(&self, peer: &str, _capability: PeerCapability) -> bool {
            self.0.lock().unwrap().contains_key(peer)
        }
    }

    #[tokio::test]
    async fn live_replacement_clears_pq_serving_core_and_applies_session_and_adr_0107_effects() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let workspace_dir = tempfile::tempdir().unwrap();

        let backend = Arc::new(TestBackend::default());
        let custody = make_custody(dir.path(), backend);
        let old = install_initial_identity(&custody);
        let old_peer_fp = fp_hex(0x41);
        let remote_fp = fp_hex(0x51);
        seed_pq_trust(dir.path(), old.fingerprint());

        // Set up a live `PqServingCore` with an active Invite AND a connection registered
        // between `connections.register()` and `bind_connection_revocation()` so we verify
        // both invites and in-flight/unregistered-peer connections are revoked!
        let pq_core = PqServingCore::new(
            old.signer.clone(),
            "server-a",
            crate::pairing::PairingProtocol::CURRENT,
        );
        let active_conn = pq_core.register_connection_for_test();
        assert!(active_conn.is_live());
        let _ = pq_core
            .issue_invite(
                vec![Way::Direct("127.0.0.1:7777".parse().unwrap())],
                PeerGrant::new(PeerCapability::ALL, PostureCeiling::Unrestricted),
                Duration::from_secs(600),
            )
            .unwrap_or_else(|err| panic!("issue_invite failed: {}", err.message));

        let repository = StorageRepository::open(state_dir.path()).await.unwrap();
        let (_writer, sink) = StorageWriter::spawn(repository);
        let ceilings = Arc::new(DynamicPeerCeilings(Mutex::new(
            [(old_peer_fp.clone(), PostureCeiling::Unrestricted)]
                .into_iter()
                .collect(),
        )));
        let (_tx, settings_rx) = tokio::sync::watch::channel(SettingsSnapshot::default());
        let store = SessionStore::new(
            RestoredSessions::default(),
            sink,
            Vec::new(),
            Default::default(),
        )
        .with_settings(settings_rx)
        .with_peer_ceilings(ceilings.clone());

        let ws = crate::paths::canonical(workspace_dir.path()).unwrap();
        let selection = AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("sonnet"),
            options: Vec::new(),
        };

        let sidekick = match store
            .create_in(
                CreateSessionRequest {
                    session_id: None,
                    preparation_id: None,
                    agent_selection: Some(selection.clone()),
                    execution_directory: ExecutionDirectory { path: ws.clone() },
                    prompt: InitialPrompt {
                        id: PromptId::new(),
                        text: "heard old peer".to_owned(),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                    },
                    approval_posture: None,
                    linked_issues: Vec::new(),
                    linked_pull_requests: Vec::new(),
                },
                ResolvedWorkspace::directory(ws.clone()),
                Vec::new(),
                None,
                None,
                false,
                Some(PeerBeginning {
                    selection: PeerSelection {
                        peer: &old_peer_fp,
                        names_mode: false,
                    },
                    provider: Some(ProviderId::new("claude")),
                }),
            )
            .unwrap()
        {
            StoreOutcome::Created(s) | StoreOutcome::Existing(s) => s.session.id,
        };

        let target_session = match store
            .create_in(
                CreateSessionRequest {
                    session_id: None,
                    preparation_id: None,
                    agent_selection: Some(selection.clone()),
                    execution_directory: ExecutionDirectory { path: ws.clone() },
                    prompt: InitialPrompt {
                        id: PromptId::new(),
                        text: "local target".to_owned(),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                    },
                    approval_posture: Some(ApprovalPosture::Claude {
                        permission_mode: ClaudePermissionMode::BypassPermissions,
                    }),
                    linked_issues: Vec::new(),
                    linked_pull_requests: Vec::new(),
                },
                ResolvedWorkspace::directory(ws.clone()),
                Vec::new(),
                None,
                None,
                false,
                None,
            )
            .unwrap()
        {
            StoreOutcome::Created(s) | StoreOutcome::Existing(s) => s.session.id,
        };

        // Active peer-owned subagent + outstanding remote delegation.
        let peer_subagent = SessionId::new();
        let remote_parent = SessionId::new();
        store
            .spawn_peer_owned_subagent(
                PeerSpawn {
                    session_id: peer_subagent,
                    remote_parent: RemoteParent {
                        peer_fingerprint: old_peer_fp.clone(),
                        peer_name: "peer-one".to_owned(),
                        parent_session_id: remote_parent,
                        root_session_id: remote_parent,
                        delegator_name: None,
                        subagent_name: None,
                        ancestor_depth: 1,
                        origin_max_depth: 4,
                        origin_max_concurrent: 16,
                        forge: Box::new(SpawnerForgeReach::default()),
                    },
                    selection: selection.clone(),
                    name: "active-peer-worker".to_owned(),
                    description: "working".to_owned(),
                    location: BrokeredLocation {
                        execution_directory: ExecutionDirectory { path: ws.clone() },
                        workspace: Workspace::directory(ws.clone()),
                        checkout: None,
                    },
                    spawner_posture: None,
                },
                crate::ansi::NormalizedText {
                    content: "run".to_owned(),
                    truncated: false,
                },
            )
            .unwrap();

        let remote_subagent = SessionId::new();
        store
            .stand_remote_subagent(
                target_session,
                RemoteSpawned {
                    session_id: remote_subagent,
                    turn_id: TurnId::new(),
                    remote_name: "fast-remote".to_owned(),
                    fingerprint: remote_fp,
                    name: "remote-worker".to_owned(),
                    description: "working".to_owned(),
                    provider: ProviderId::new("claude"),
                    workspace_path: ws,
                    workspace_icon: None,
                    inherited: Inherited {
                        posture: None,
                        forge: SpawnerForgeReach::default(),
                    },
                },
            )
            .unwrap();

        let core_for_teardown = pq_core.clone();
        let settled_actor_owners: Arc<Mutex<Vec<SessionId>>> = Arc::default();
        let settled_ended_remotes: Arc<Mutex<Vec<SessionId>>> = Arc::default();
        let actors_capture = Arc::clone(&settled_actor_owners);
        let remotes_capture = Arc::clone(&settled_ended_remotes);
        let teardown = Arc::new(
            SessionStoreTrustTeardown::new(store.clone(), move || {
                core_for_teardown.clear_all_trust();
                Ok(())
            })
            .with_deleted_session_settler(move |deleted| {
                actors_capture.lock().unwrap().extend(deleted.actor_owners);
                Ok(())
            })
            .with_ended_remote_delegation_settler(move |ended| {
                remotes_capture.lock().unwrap().extend_from_slice(ended);
                Ok(())
            }),
        );
        let coord = PqIdentityCoordinator::new(
            custody,
            Arc::new(NoopServingControl),
            teardown,
            Arc::new(NoopCleanupTransport),
        );

        let outcome = coord
            .upgrade_or_rotate(
                CoordinationMode::Live,
                PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::System),
                    grants_consent: None,
                },
            )
            .await
            .unwrap();
        ceilings.0.lock().unwrap().clear();

        assert!(
            !active_conn.is_live(),
            "clear_all_trust must revoke active connections registered on self.connections"
        );
        assert_eq!(outcome.cleared.peer_owned_trees_deleted, 1);
        assert_eq!(outcome.cleared.remote_delegations_failed, 1);
        assert_eq!(*settled_actor_owners.lock().unwrap(), vec![peer_subagent]);
        assert_eq!(
            *settled_ended_remotes.lock().unwrap(),
            vec![remote_subagent]
        );
        assert!(pq_core.list_peers().is_empty());
        assert!(pq_core.remotes().list().is_empty());
        assert!(store.snapshot(peer_subagent).is_none());
        assert!(store.remote_targets().is_empty());
        assert!(store.snapshot(target_session).is_some());
        assert!(store.snapshot(sidekick).is_some());

        // Sidekick heard old peer -> held to Ask after replacement!
        let sidekick_author = Author::Sidekick {
            session_id: sidekick,
            title: "Sidekick".to_owned(),
        };
        assert!(
            store
                .admit_asked_by(
                    target_session,
                    AdmitPromptRequest {
                        prompt: InitialPrompt {
                            id: PromptId::new(),
                            text: "try bypass".to_owned(),
                            references: Vec::new(),
                            skill_invocations: Vec::new(),
                            attachments: Vec::new(),
                        },
                        delivery: PromptDelivery::Queue,
                    },
                    Vec::new(),
                    Some(sidekick_author),
                    None,
                )
                .is_err()
        );
    }

    #[tokio::test]
    async fn identity_replacement_and_reset_invalidate_serving_secret_and_clear_remote_secrets_before_marker_change()
     {
        use shaman_pairing::{REMOTE_DISCOVERY_SECRETS_FILE, discovery::DiscoverySecret};

        use crate::serving::{SERVING_DISCOVERY_SECRET_FILE, ServingDiscoveryStore};

        // 1. Interrupted replacement at CommitMarkerChange (after trust clear):
        //    both discovery files were durably invalidated/cleared BEFORE marker change,
        //    and restarting under the old identity fails closed!
        let dir = tempfile::tempdir().unwrap();
        let backend = Arc::new(TestBackend::default());
        let custody = make_custody(dir.path(), backend);
        let old = install_initial_identity(&custody);
        seed_pq_trust(dir.path(), old.fingerprint());

        let old_store =
            ServingDiscoveryStore::load_or_init(dir.path(), Some(old.fingerprint()), &[]);
        let old_secret = old_store.publication().secret().unwrap().clone();
        let remote_secret = DiscoverySecret::from_bytes([0xCC; 32]);
        let remote_file = json!({
            "version": 1,
            "local_identity_pin": old.fingerprint().to_hex(),
            "entries": [{
                "remote_name": "desk",
                "server_pin": Fingerprint::from_bytes([0x55; 32]).to_hex(),
                "secret": remote_secret.to_base64url(),
            }]
        });
        fs::write(
            dir.path().join(REMOTE_DISCOVERY_SECRETS_FILE),
            serde_json::to_vec_pretty(&remote_file).unwrap(),
        )
        .unwrap();

        let coord_fail = PqIdentityCoordinator::new(
            custody.clone(),
            Arc::new(NoopServingControl),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopCleanupTransport),
        )
        .with_step_hook(Arc::new(FailAtClearStep(
            TrustClearStep::CommitMarkerChange,
        )));

        let err = coord_fail
            .upgrade_or_rotate(
                CoordinationMode::Offline,
                PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::System),
                    grants_consent: None,
                },
            )
            .await
            .err()
            .expect("expected marker commit failure");
        assert!(matches!(
            err,
            CoordinationError::MarkerChangeFailedAfterClear { .. }
        ));

        // Old serving discovery secret is durably Invalidated and fails closed under old pin!
        let serving_raw =
            fs::read_to_string(dir.path().join(SERVING_DISCOVERY_SECRET_FILE)).unwrap();
        assert!(!serving_raw.contains(&old_secret.to_base64url()));
        assert!(serving_raw.contains("\"invalidated\""));
        let reloaded_old =
            ServingDiscoveryStore::load_or_init(dir.path(), Some(old.fingerprint()), &[]);
        assert!(reloaded_old.publication().is_suppressed());

        // Remote discovery secrets file was cleared before marker change!
        let remote_raw =
            fs::read_to_string(dir.path().join(REMOTE_DISCOVERY_SECRETS_FILE)).unwrap();
        assert!(!remote_raw.contains(&remote_secret.to_base64url()));

        // 2. Completing replacement installs a new identity, which cleanly mints a fresh secret!
        let coord_ok = PqIdentityCoordinator::new(
            custody,
            Arc::new(NoopServingControl),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopCleanupTransport),
        );
        let outcome = coord_ok
            .upgrade_or_rotate(
                CoordinationMode::Offline,
                PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::System),
                    grants_consent: None,
                },
            )
            .await
            .unwrap();
        let new_fp = outcome.new_identity.fingerprint();
        assert_ne!(new_fp, old.fingerprint());
        let reloaded_new = ServingDiscoveryStore::load_or_init(dir.path(), Some(new_fp), &[]);
        let new_secret = reloaded_new
            .publication()
            .secret()
            .expect("new identity starts cleanly with fresh secret")
            .clone();
        assert_ne!(new_secret, old_secret);
    }
}

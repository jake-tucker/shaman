//! A Server's post-quantum identity key, backed by [`IdentityCustody`]
//! (ADR-0115, ADR-0116, ADR-0117, Spec #1130).
//!
//! No legacy P-256 key creation, loading, or signing exists here. Pre-cutover
//! legacy state is retired automatically by [`super::legacy_migration`] before
//! any identity is created or loaded.

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
#[cfg(test)]
use shaman_identity::Fingerprint;
use shaman_identity::{IdentityKind, IdentitySigner};
use tokio::sync::watch;

use super::{
    hardware::{
        HardwareCause, HardwareProbe, HardwareSigning, SoftwareOnlyIdentityBackend,
        platform_hardware, platform_identity_backend,
    },
    identity_custody::{
        CustodyFailure, CustodyProblem, IdentityBackend, IdentityCustody, IdentityCustodyConfig,
        IdentityRecordState, InstallMode, PrepareRequest, ProbeCancellation, ProbeOutcome,
        ProbeReport, RecoveryDisposition, VerifiedIdentity,
    },
    identity_policy::{IdentityPolicy, PqIdentityPolicy, SoftwareFallbackTier},
    identity_selection::{
        CapabilityProbeResult, CustodyBlockCause, IdentityBuildKind, IdentityControls,
        InteractionMode, SelectedTarget, Selection, SelectionDecision, SoftwareStoreControl,
        StrategyControl, UnsupportedReason,
    },
};
#[cfg(test)]
use crate::secret_store::NoSecretStore;
use crate::{
    pairing::IdentityMaterial,
    protocol::IdentityProblemDisposition,
    runtime::IdentityStoreChoice,
    secret_store::{PLATFORM_STORE, SecretNamespace, SecretStore, platform_secret_store},
};

/// How long a call to the platform credential store, or to the hardware, may
/// take before it counts as unavailable, where nothing says otherwise.
pub(crate) const IDENTITY_STORE_TIMEOUT: Duration = Duration::from_secs(5);

/// How a Server keeps its post-quantum identity key: the platform backend,
/// selection controls, channel label, and timeouts.
#[derive(Clone)]
pub(crate) struct IdentityKeeping {
    /// The platform credential store (used by Linux Secret Service and legacy
    /// best-effort deletion during automatic migration).
    pub(crate) store: Arc<dyn SecretStore>,
    /// Post-quantum platform custody backend.
    pub(crate) backend: Arc<dyn IdentityBackend>,
    /// Which store/mode a new key is kept in, and what chose it.
    pub(crate) selection: Selection,
    /// Optional explicit `--identity` strategy override.
    pub(crate) strategy: Option<StrategyControl>,
    /// The Server's channel, which store items are labelled with beside the
    /// Server's data directory.
    pub(crate) channel: String,
}

impl IdentityKeeping {
    /// Keeping as this machine's Server of `channel` keeps its post-quantum
    /// identity: using this platform's [`IdentityBackend`].
    pub(crate) fn for_this_machine(
        channel: &str,
        chosen: Option<IdentityStoreChoice>,
        strategy: Option<StrategyControl>,
        _store_timeout: Duration,
        sign_timeout: Duration,
    ) -> Self {
        let store = platform_secret_store(SecretNamespace::ServerIdentity);
        let signing = HardwareSigning {
            sign_timeout,
            ..HardwareSigning::default()
        };
        let selection = Selection::for_this_build(chosen);
        let backend = if !selection.warns_of_software() && strategy.is_none() {
            Arc::new(SoftwareOnlyIdentityBackend::new(store.clone())) as Arc<dyn IdentityBackend>
        } else {
            platform_identity_backend(signing, store.clone())
        };
        Self {
            store,
            backend,
            selection,
            strategy,
            channel: channel.to_owned(),
        }
    }

    /// Keeping as a debug build or unit test does: software ML-DSA-87 in an
    /// owner-only file, without touching platform hardware or credential stores.
    #[cfg(test)]
    pub(crate) fn in_file() -> Self {
        let store: Arc<dyn SecretStore> = Arc::new(NoSecretStore);
        let backend: Arc<dyn IdentityBackend> =
            Arc::new(SoftwareOnlyIdentityBackend::new(store.clone()));
        Self {
            store,
            backend,
            selection: Selection::DebugBuild,
            strategy: None,
            channel: "test".to_owned(),
        }
    }

    fn controls(&self) -> IdentityControls {
        let build = match self.selection {
            Selection::ReleaseBuild => IdentityBuildKind::Release,
            Selection::DebugBuild => IdentityBuildKind::Debug,
            Selection::CargoRun => IdentityBuildKind::CargoRun,
            Selection::Chosen { shipped: true, .. } => IdentityBuildKind::Release,
            Selection::Chosen { shipped: false, .. } => IdentityBuildKind::Debug,
        };
        let software_store = match self.selection {
            Selection::Chosen {
                store: IdentityStoreChoice::System,
                ..
            } => Some(SoftwareStoreControl::System),
            Selection::Chosen {
                store: IdentityStoreChoice::File,
                ..
            } => Some(SoftwareStoreControl::File),
            _ => None,
        };
        IdentityControls {
            build,
            strategy: self.strategy,
            software_store,
            interaction: InteractionMode::Unattended,
        }
    }
}

/// Handle to a Server's post-quantum identity key.
#[derive(Clone)]
pub(crate) struct IdentityKey(Arc<KeptKey>);

struct KeptKey {
    custody: IdentityCustody,
    keeping: IdentityKeeping,
    data_dir: PathBuf,
    /// Optional fixed in-memory PQ signer (for unit/integration tests that
    /// inject a specific strategy without writing to disk).
    fixed: RwLock<Option<IdentitySigner>>,
    /// Serializes lazy first-use creation so concurrent callers do not race.
    turn: tokio::sync::Mutex<()>,
    refused: watch::Sender<Option<crate::protocol::IdentityKeyProblem>>,
}

/// What [`IdentityKey::inspect`] found on disk without touching hardware.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct IdentityInspection {
    pub(crate) backing: IdentityBacking,
    pub(crate) policy: IdentityPolicy,
    pub(crate) kind: Option<IdentityKind>,
    pub(crate) generation: u64,
    pub(crate) held: bool,
}

/// Where a Server's identity key is kept, if anywhere yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IdentityBacking {
    /// Nowhere: none has been made, or it was let go of.
    None,
    /// In hardware (or hardware-rooted hybrid), as `backend` names it.
    Hardware {
        backend: &'static str,
        fingerprint: String,
    },
    /// In software, of the tier `tier`.
    Software {
        tier: SoftwareFallbackTier,
        fingerprint: String,
    },
}

/// A verified replacement PQ identity prepared and self-checked before local
/// trust teardown or marker replacement.
pub(crate) struct Replacement {
    verified: VerifiedIdentity,
    warning: Option<String>,
}

impl Replacement {
    pub(crate) fn kind(&self) -> IdentityKind {
        self.verified.kind()
    }
    /// Optional warning emitted when an explicit `--identity` override chose a
    /// weaker strategy or software-only storage.
    pub(crate) fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }
}

/// What taking up a replacement, or letting go of the key, left behind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Replaced {
    pub(crate) old_fingerprint: Option<String>,
    pub(crate) generation: u64,
    /// Kind of the newly installed identity, or `None` after reset (`let_go`).
    pub(crate) kind: Option<IdentityKind>,
}

/// Outcome of ensuring a first-use identity with optional explicit controls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EnsuredIdentity {
    pub(crate) created: bool,
    pub(crate) warning: Option<String>,
}

struct SelectedCreation {
    target: SelectedTarget,
    grants_consent: Option<SoftwareFallbackTier>,
    warning: Option<String>,
}

impl IdentityKey {
    /// Post-quantum identity kept in an owner-only file in `data_dir` (for tests).
    #[cfg(test)]
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self::kept_in(data_dir, IdentityKeeping::in_file())
    }

    /// Post-quantum identity in `data_dir`, kept as `keeping` says.
    pub(crate) fn kept_in(data_dir: &Path, keeping: IdentityKeeping) -> Self {
        let custody = IdentityCustody::new(IdentityCustodyConfig::new(
            data_dir.to_owned(),
            keeping.channel.clone(),
            keeping.selection.warns_of_software(),
            keeping.backend.clone(),
        ));
        let refused = watch::Sender::new(None);
        Self(Arc::new(KeptKey {
            custody,
            keeping,
            data_dir: data_dir.to_owned(),
            fixed: RwLock::new(None),
            turn: tokio::sync::Mutex::default(),
            refused,
        }))
    }

    /// A fixed in-memory post-quantum signer handed in for tests (never
    /// persisted to disk or hardware).
    #[cfg(test)]
    pub(crate) fn given(data_dir: &Path, signer: IdentitySigner) -> Result<Self> {
        let key = Self::new(data_dir);
        *key.0.fixed.write().expect("fixed signer lock not poisoned") = Some(signer);
        Ok(key)
    }

    /// Underlying [`IdentityCustody`] manager.
    pub(crate) fn custody(&self) -> &IdentityCustody {
        &self.0.custody
    }

    /// Full 32-byte BLAKE3-256 fingerprint pin of this Server's PQ identity,
    /// creating or loading the identity if needed.
    #[cfg(test)]
    pub(crate) async fn fingerprint_pin(&self) -> Result<Fingerprint> {
        Ok(self.signer().await?.fingerprint())
    }

    /// What signs with this Server's post-quantum identity, loading or lazily
    /// creating it off the async worker pool.
    pub(crate) async fn signer(&self) -> Result<IdentitySigner> {
        Ok(self.material().await?.signer)
    }

    /// The identity's full 64-hex fingerprint if one already exists on disk or
    /// in memory, WITHOUT touching hardware or triggering first-use creation.
    pub(crate) fn fingerprint(&self) -> Result<Option<String>> {
        if let Some(fixed) = self
            .0
            .fixed
            .read()
            .expect("fixed signer lock not poisoned")
            .as_ref()
        {
            return Ok(Some(fixed.fingerprint().to_hex()));
        }
        let status = self.0.custody.status()?;
        Ok(match status.record {
            IdentityRecordState::Present(summary) => Some(summary.fingerprint.to_hex()),
            IdentityRecordState::Unusable { summary, .. } => Some(summary.fingerprint.to_hex()),
            IdentityRecordState::Absent
            | IdentityRecordState::Unreadable { .. }
            | IdentityRecordState::Unsupported { .. } => None,
        })
    }

    pub(crate) async fn material(&self) -> Result<IdentityMaterial> {
        if let Some(fixed) = self
            .0
            .fixed
            .read()
            .expect("fixed signer lock not poisoned")
            .clone()
        {
            return Ok(IdentityMaterial::new(fixed));
        }
        let _turn = self.0.turn.lock().await;
        self.off_workers("get server identity key", |kept| kept.load_or_create())
            .await?
    }

    /// Cleanup must never trigger first use when old custody has disappeared.
    pub(crate) async fn can_authenticate_existing(&self) -> bool {
        let _turn = self.0.turn.lock().await;
        self.off_workers("verify existing identity", |kept| {
            kept.custody.load().is_ok()
        })
        .await
        .unwrap_or(false)
    }

    async fn off_workers<T: Send + 'static>(
        &self,
        what: &'static str,
        work: impl FnOnce(Arc<KeptKey>) -> T + Send + 'static,
    ) -> Result<T> {
        let kept = Arc::clone(&self.0);
        let log = tracing::dispatcher::get_default(Clone::clone);
        tokio::task::spawn_blocking(move || tracing::dispatcher::with_default(&log, || work(kept)))
            .await
            .context(what)
    }

    /// How the identity stands on disk, read without touching hardware or
    /// triggering first-use creation.
    pub(crate) fn inspect(&self) -> Result<IdentityInspection> {
        if let Some(fixed) = self
            .0
            .fixed
            .read()
            .expect("fixed signer lock not poisoned")
            .as_ref()
        {
            let fp = fixed.fingerprint().to_hex();
            let backing = match fixed.kind() {
                IdentityKind::SoftwareMlDsa87 => IdentityBacking::Software {
                    tier: SoftwareFallbackTier::File,
                    fingerprint: fp,
                },
                IdentityKind::HardwareMlDsa87
                | IdentityKind::HardwareMlDsa65
                | IdentityKind::HybridMlDsa65EcdsaP256Sha512 => IdentityBacking::Hardware {
                    backend: platform_hardware(),
                    fingerprint: fp,
                },
            };
            return Ok(IdentityInspection {
                backing,
                policy: IdentityPolicy::read(&self.0.data_dir)?,
                kind: Some(fixed.kind()),
                generation: self.0.custody.generation(),
                held: true,
            });
        }
        let status = self.0.custody.status()?;
        let policy = IdentityPolicy::read(&self.0.data_dir)?;
        let (backing, kind) = match status.record {
            IdentityRecordState::Present(summary) => {
                (summary_to_backing(&summary), Some(summary.kind))
            }
            IdentityRecordState::Unusable { summary, .. } => {
                (summary_to_backing(&summary), Some(summary.kind))
            }
            IdentityRecordState::Absent => (IdentityBacking::None, None),
            IdentityRecordState::Unreadable { detail, .. } => {
                return Err(anyhow!("identity marker is unreadable: {detail}"));
            }
            IdentityRecordState::Unsupported { detail, .. } => {
                return Err(anyhow!("identity marker is unsupported: {detail}"));
            }
        };
        Ok(IdentityInspection {
            backing,
            policy,
            kind,
            generation: status.generation,
            held: status.loaded,
        })
    }

    /// Prepares and verifies a replacement PQ identity without changing the
    /// active identity or local trust.
    #[cfg(test)]
    pub(crate) async fn make_replacement(&self) -> Result<Replacement> {
        self.make_replacement_with(None, None, false).await
    }

    /// Prepares and verifies a replacement PQ identity using optional explicit
    /// `--identity` strategy and software store overrides, without changing the
    /// active identity or local trust.
    pub(crate) async fn make_replacement_with(
        &self,
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
        recovering: bool,
    ) -> Result<Replacement> {
        self.off_workers("make a replacement server identity key", move |kept| {
            kept.make_replacement_with(strategy, software_store, recovering)
        })
        .await?
    }

    /// Ensures this Server has a working identity key, creating one at first
    /// use with optional explicit `--identity` strategy / software store
    /// overrides if none exists yet, and leaving any existing identity intact.
    pub(crate) async fn ensure_with(
        &self,
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
    ) -> Result<EnsuredIdentity> {
        if self
            .0
            .fixed
            .read()
            .expect("fixed signer lock not poisoned")
            .is_some()
        {
            return Ok(EnsuredIdentity {
                created: false,
                warning: None,
            });
        }
        let _turn = self.0.turn.lock().await;
        self.off_workers("ensure server identity key", move |kept| {
            kept.ensure_with(strategy, software_store)
        })
        .await?
    }

    /// Discards an unused prepared replacement, cleaning up any external key.
    pub(crate) async fn discard(&self, replacement: Replacement) {
        let discarded = self
            .off_workers("discard a replacement server identity key", |kept| {
                kept.custody.discard_verified(replacement.verified);
            })
            .await;
        if let Err(left) = discarded {
            tracing::warn!("a replacement server identity key may be left: {left:#}");
        }
    }

    /// Installs a verified replacement atomically in place of the current
    /// identity (caller must have cleared local trust first).
    pub(crate) async fn take_up(&self, replacement: Replacement) -> Result<Replaced> {
        self.off_workers("take up a replacement server identity key", |kept| {
            kept.take_up(replacement)
        })
        .await?
    }

    /// Abandons the current identity for explicit reset, clearing the marker,
    /// deleting local/external key material best-effort, and deferring new
    /// identity creation to first use.
    pub(crate) async fn let_go(&self) -> Result<Replaced> {
        self.off_workers("let go of the server identity key", |kept| kept.let_go())
            .await?
    }

    /// Runs a live post-quantum capability probe off the async worker pool,
    /// evaluating hardware capabilities regardless of `SHAMAN_IDENTITY_STORE`.
    pub(crate) async fn probe_pq_hardware(&self) -> Result<ProbeReport> {
        self.off_workers("probe post-quantum identity capabilities", |kept| {
            kept.probe_pq_hardware()
        })
        .await?
    }

    /// Classifies a completed [`ProbeReport`] into the legacy [`HardwareProbe`]
    /// summary without triggering a second hardware probe.
    pub(crate) fn classify_hardware_probe(report: &ProbeReport) -> (&'static str, HardwareProbe) {
        (platform_hardware(), KeptKey::classify_probe(report))
    }

    /// Whether a hardware probe outcome means software fallback is eligible.
    pub(crate) fn probe_fallback_eligible(probed: &HardwareProbe) -> bool {
        matches!(
            probed,
            HardwareProbe::Unavailable(_)
                | HardwareProbe::FixableBlock(HardwareCause::LinuxTpmPermissionDenied)
        )
    }

    /// Probes the strongest software tier that could keep a new key on this
    /// machine (`System` if the platform credential store answers, otherwise
    /// `File`).
    pub(crate) fn strongest_software_tier_from(report: &ProbeReport) -> SoftwareFallbackTier {
        if report
            .capabilities
            .software_system
            .as_ref()
            .is_some_and(CapabilityProbeResult::is_available)
        {
            SoftwareFallbackTier::System
        } else {
            SoftwareFallbackTier::File
        }
    }

    /// The one store `SHAMAN_IDENTITY_STORE` names a new key be kept in, if any.
    pub(crate) fn chosen_store(&self) -> Option<IdentityStoreChoice> {
        match self.0.keeping.selection {
            Selection::Chosen { store, .. } => Some(store),
            _ => None,
        }
    }

    /// Runtime permanent invalidation notifications.
    pub(crate) fn refusals(&self) -> watch::Receiver<Option<crate::protocol::IdentityKeyProblem>> {
        self.0.refused.subscribe()
    }

    /// Current runtime permanent refusal from either direct load/signing failure
    /// or [`IdentityCustody`]'s runtime invalidation watch.
    pub(crate) fn runtime_refusal(&self) -> Option<crate::protocol::IdentityKeyProblem> {
        self.0.refused.borrow().clone().or_else(|| {
            self.0
                .custody
                .invalidations()
                .borrow()
                .as_ref()
                .map(|inv| problem_to_unavailable(inv.problem.clone(), true).problem())
        })
    }
}

impl KeptKey {
    fn load_or_create(&self) -> Result<IdentityMaterial> {
        match self.custody.load() {
            Ok(loaded) => {
                self.refused.send_replace(None);
                Ok(IdentityMaterial::new(loaded.signer))
            }
            Err(CustodyFailure::Absent) => self.create_first_use(),
            Err(failure) => {
                let is_software_file = super::identity_marker::IdentityMarker::read_file(
                    &self
                        .data_dir
                        .join(super::identity_custody::IDENTITY_MARKER_FILE),
                )
                .ok()
                .flatten()
                .is_some_and(|m| {
                    m.marker.storage.software_tier() == Some(SoftwareFallbackTier::File)
                });
                let err = custody_failure_to_error(failure, !is_software_file);
                if let Some(unavail) = IdentityKeyUnavailable::within(&err)
                    && unavail.disposition() == IdentityProblemDisposition::ConfirmedPermanentLoss
                {
                    self.refused.send_replace(Some(unavail.problem()));
                }
                Err(err)
            }
        }
    }

    fn create_first_use(&self) -> Result<IdentityMaterial> {
        let controls = self.keeping.controls();
        let (material, _ensured) = self.create_first_use_with_controls(controls)?;
        Ok(material)
    }

    fn ensure_with(
        &self,
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
    ) -> Result<EnsuredIdentity> {
        match self.custody.load() {
            Ok(_loaded) => {
                self.refused.send_replace(None);
                Ok(EnsuredIdentity {
                    created: false,
                    warning: None,
                })
            }
            Err(CustodyFailure::Absent) => {
                let mut controls = self.keeping.controls();
                if strategy.is_some() {
                    controls.strategy = strategy;
                }
                if software_store.is_some() {
                    controls.software_store = software_store;
                }
                let (_material, ensured) = self.create_first_use_with_controls(controls)?;
                Ok(ensured)
            }
            Err(failure) => {
                let is_software_file = super::identity_marker::IdentityMarker::read_file(
                    &self
                        .data_dir
                        .join(super::identity_custody::IDENTITY_MARKER_FILE),
                )
                .ok()
                .flatten()
                .is_some_and(|m| {
                    m.marker.storage.software_tier() == Some(SoftwareFallbackTier::File)
                });
                let err = custody_failure_to_error(failure, !is_software_file);
                if let Some(unavail) = IdentityKeyUnavailable::within(&err)
                    && unavail.disposition() == IdentityProblemDisposition::ConfirmedPermanentLoss
                {
                    self.refused.send_replace(Some(unavail.problem()));
                }
                Err(err)
            }
        }
    }

    fn create_first_use_with_controls(
        &self,
        controls: IdentityControls,
    ) -> Result<(IdentityMaterial, EnsuredIdentity)> {
        let selected = self.select_target(controls, false)?;
        let prepared = self
            .custody
            .prepare(PrepareRequest {
                target: selected.target,
                grants_consent: selected.grants_consent,
            })
            .map_err(|f| custody_failure_to_error(f, true))?;
        let verified = self
            .custody
            .verify(prepared)
            .map_err(|f| custody_failure_to_error(f, true))?;
        match self.custody.install(verified, InstallMode::FirstUse) {
            Ok(installed) => {
                self.refused.send_replace(None);
                if let Some(warning) = &selected.warning {
                    tracing::warn!("{warning}");
                }
                self.log_created(selected.target);
                Ok((
                    IdentityMaterial::new(installed.loaded.signer),
                    EnsuredIdentity {
                        created: true,
                        warning: selected.warning,
                    },
                ))
            }
            Err(CustodyFailure::AlreadyExists { .. }) => {
                // Concurrent creation won; load the winner.
                let loaded = self
                    .custody
                    .load()
                    .map_err(|f| custody_failure_to_error(f, true))?;
                self.refused.send_replace(None);
                Ok((
                    IdentityMaterial::new(loaded.signer),
                    EnsuredIdentity {
                        created: false,
                        warning: None,
                    },
                ))
            }
            Err(failure) => Err(custody_failure_to_error(failure, true)),
        }
    }

    fn log_created(&self, target: SelectedTarget) {
        let why = self.keeping.selection.why();
        match target {
            SelectedTarget::Software(SoftwareFallbackTier::File) => {
                if self.keeping.selection.chose_software() {
                    tracing::warn!(
                        "Server identity key is made and kept in an owner-only file in the data \
                         directory, not hardware-backed: {why}"
                    );
                } else {
                    tracing::info!(
                        "Server identity key is made and kept in an owner-only file in the data \
                         directory: {why}"
                    );
                }
            }
            SelectedTarget::Software(SoftwareFallbackTier::System) => {
                tracing::warn!(
                    "Server identity key is made and kept in {PLATFORM_STORE}, not \
                     hardware-backed: {why}"
                );
            }
            SelectedTarget::HardwareMlDsa87
            | SelectedTarget::HardwareMlDsa65
            | SelectedTarget::Hybrid => {
                tracing::info!(
                    "Server identity key is made and kept in the {}, hardware-backed: {why}",
                    platform_hardware(),
                );
            }
        }
    }

    fn select_target(
        &self,
        controls: IdentityControls,
        require_hardware_on_release: bool,
    ) -> Result<SelectedCreation> {
        if controls.is_debug_or_cargo_default() && controls.software_store.is_none() {
            return Ok(SelectedCreation {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                grants_consent: None,
                warning: None,
            });
        }
        let policy = if require_hardware_on_release {
            PqIdentityPolicy::default()
        } else {
            self.effective_pq_policy()?
        };
        let cancel = ProbeCancellation::new();
        let outcome = self.custody.probe(&controls, &cancel, &mut |_| {});
        let report = match outcome {
            ProbeOutcome::Completed(report) => report,
            ProbeOutcome::Cancelled { explanation, .. } => {
                return Err(anyhow::Error::new(IdentityKeyUnavailable {
                    disposition: IdentityProblemDisposition::RemediationOnly,
                    hardware_backend: Some(platform_hardware()),
                    cause: explanation.to_owned(),
                    remediation: Some("Retry when ready.".to_owned()),
                }));
            }
        };
        match report.evaluate(&controls, &policy) {
            SelectionDecision::Ready {
                target,
                grants_consent,
                warning,
                ..
            } => Ok(SelectedCreation {
                target,
                grants_consent,
                warning,
            }),
            SelectionDecision::Refused(refusal) => Err(anyhow::Error::new(IdentityKeyUnavailable {
                disposition: if require_hardware_on_release {
                    IdentityProblemDisposition::RemediationOnly
                } else {
                    IdentityProblemDisposition::FallbackEligible {
                        strongest_software_tier: refusal.tier.into(),
                    }
                },
                hardware_backend: Some(platform_hardware()),
                cause: refusal.cause,
                remediation: Some(refusal.remedy),
            })),
            SelectionDecision::Remediation(rem) => Err(anyhow::Error::new(IdentityKeyUnavailable {
                disposition: block_cause_to_disposition(rem.cause),
                hardware_backend: Some(platform_hardware()),
                cause: rem.detail,
                remediation: Some(rem.remediation),
            })),
            SelectionDecision::Chooser(chooser) => Err(anyhow::Error::new(IdentityKeyUnavailable {
                disposition: IdentityProblemDisposition::RemediationOnly,
                hardware_backend: Some(platform_hardware()),
                cause: chooser
                    .unavailable_summary
                    .unwrap_or_else(|| "choose how to keep this machine's identity".to_owned()),
                remediation: Some(
                    "Choose an identity option in /serve or pass --identity on the command line."
                        .to_owned(),
                ),
            })),
        }
    }

    fn effective_pq_policy(&self) -> Result<PqIdentityPolicy> {
        let mut pq = PqIdentityPolicy::read(&self.data_dir)?;
        if let Ok(legacy) = IdentityPolicy::read(&self.data_dir)
            && let Some(tier) = legacy.allow_software
        {
            pq.software_consent.grant(tier);
        }
        Ok(pq)
    }

    fn make_replacement_with(
        &self,
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
        recovering: bool,
    ) -> Result<Replacement> {
        let mut controls = self.keeping.controls();
        if strategy.is_some() {
            controls.strategy = strategy;
        }
        if software_store.is_some() {
            controls.software_store = software_store;
        }
        // Recovery may use existing warned consent for the selected tier,
        // but ordinary rotation must not downgrade a working identity.
        let require_hardware = !recovering
            && controls.strategy != Some(StrategyControl::Software)
            && self.keeping.selection.warns_of_software();
        let selected = self.select_target(controls, require_hardware)?;
        let prepared = self
            .custody
            .prepare(PrepareRequest {
                target: selected.target,
                grants_consent: selected.grants_consent,
            })
            .map_err(|f| custody_failure_to_error(f, true))?;
        let verified = self
            .custody
            .verify(prepared)
            .map_err(|f| custody_failure_to_error(f, true))?;
        Ok(Replacement {
            verified,
            warning: selected.warning,
        })
    }

    fn take_up(&self, replacement: Replacement) -> Result<Replaced> {
        let installed = self
            .custody
            .install(replacement.verified, InstallMode::Replace)
            .map_err(|f| custody_failure_to_error(f, true))?;
        *self.fixed.write().expect("fixed signer lock not poisoned") = None;
        self.refused.send_replace(None);
        Ok(Replaced {
            old_fingerprint: installed.replaced_fingerprint.map(|fp| fp.to_hex()),
            generation: installed.loaded.generation,
            kind: Some(installed.loaded.signer.kind()),
        })
    }

    fn let_go(&self) -> Result<Replaced> {
        let old = self
            .custody
            .abandon_for_reset()
            .map_err(|f| custody_failure_to_error(f, true))?;
        *self.fixed.write().expect("fixed signer lock not poisoned") = None;
        self.refused.send_replace(None);
        Ok(Replaced {
            old_fingerprint: old.map(|fp| fp.to_hex()),
            generation: self.custody.generation(),
            kind: None,
        })
    }

    fn probe_pq_hardware(&self) -> Result<ProbeReport> {
        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            interaction: InteractionMode::Interactive,
            strategy: None,
            software_store: None,
        };
        let cancel = ProbeCancellation::new();
        match self.custody.probe(&controls, &cancel, &mut |_| {}) {
            ProbeOutcome::Completed(report) | ProbeOutcome::Cancelled { report, .. } => Ok(report),
        }
    }

    fn classify_probe(report: &ProbeReport) -> HardwareProbe {
        let caps = &report.capabilities;
        if caps
            .hardware_87
            .as_ref()
            .is_some_and(CapabilityProbeResult::is_available)
            || caps
                .hardware_65
                .as_ref()
                .is_some_and(CapabilityProbeResult::is_available)
            || caps
                .hybrid
                .as_ref()
                .is_some_and(CapabilityProbeResult::is_available)
        {
            return HardwareProbe::Available;
        }
        // Prefer any blocked hardware capability over unsupported so remediation is shown.
        for result in [&caps.hardware_87, &caps.hardware_65, &caps.hybrid]
            .into_iter()
            .flatten()
        {
            match result {
                CapabilityProbeResult::Blocked { cause, detail, .. } => {
                    return match cause {
                        CustodyBlockCause::PermissionDenied => {
                            HardwareProbe::FixableBlock(HardwareCause::LinuxTpmPermissionDenied)
                        }
                        CustodyBlockCause::StoreLocked => {
                            HardwareProbe::FixableBlock(HardwareCause::MacosKeychainLocked)
                        }
                        CustodyBlockCause::TpmLockout => {
                            HardwareProbe::FixableBlock(HardwareCause::TpmLockout)
                        }
                        CustodyBlockCause::NetworkLogon => {
                            HardwareProbe::FixableBlock(HardwareCause::WindowsNetworkLogon)
                        }
                        _ => HardwareProbe::Transient(detail.clone()),
                    };
                }
                CapabilityProbeResult::TimedOut { detail } => {
                    return HardwareProbe::Transient(detail.clone());
                }
                CapabilityProbeResult::Available { .. }
                | CapabilityProbeResult::ConfirmedUnsupported { .. } => {}
            }
        }
        for result in [&caps.hybrid, &caps.hardware_65, &caps.hardware_87]
            .into_iter()
            .flatten()
        {
            if let CapabilityProbeResult::ConfirmedUnsupported { reason, detail, .. } = result {
                let cause = match reason {
                    UnsupportedReason::NoHardware
                    | UnsupportedReason::AlgorithmUnsupported
                    | UnsupportedReason::DeferredPlatformSupport => {
                        HardwareCause::NoHardware(detail.clone())
                    }
                    UnsupportedReason::NoBackend | UnsupportedReason::NoPlatformStore => {
                        HardwareCause::NoBackend
                    }
                };
                return HardwareProbe::Unavailable(cause);
            }
        }
        HardwareProbe::Unavailable(HardwareCause::NoBackend)
    }
}

fn summary_to_backing(summary: &super::identity_custody::StoredIdentitySummary) -> IdentityBacking {
    let fingerprint = summary.fingerprint.to_hex();
    if summary.strategy == shaman_identity::IdentityStrategy::Software {
        let tier = if summary
            .storage_location
            .to_ascii_lowercase()
            .contains("file")
        {
            SoftwareFallbackTier::File
        } else {
            SoftwareFallbackTier::System
        };
        IdentityBacking::Software { tier, fingerprint }
    } else {
        IdentityBacking::Hardware {
            backend: platform_hardware(),
            fingerprint,
        }
    }
}

fn block_cause_to_disposition(cause: CustodyBlockCause) -> IdentityProblemDisposition {
    match cause {
        CustodyBlockCause::StoreLocked | CustodyBlockCause::HardwareAuthLocked => {
            IdentityProblemDisposition::FixableUnlock
        }
        _ => IdentityProblemDisposition::RemediationOnly,
    }
}

fn custody_failure_to_error(failure: CustodyFailure, has_hardware: bool) -> anyhow::Error {
    match failure {
        CustodyFailure::Absent => anyhow::Error::new(IdentityKeyUnavailable {
            disposition: IdentityProblemDisposition::RemediationOnly,
            hardware_backend: None,
            cause: "no server identity has been created yet".to_owned(),
            remediation: None,
        }),
        CustodyFailure::AlreadyExists { detail } | CustodyFailure::Persistence { detail } => {
            anyhow::Error::new(IdentityKeyUnavailable {
                disposition: IdentityProblemDisposition::RemediationOnly,
                hardware_backend: None,
                cause: detail,
                remediation: None,
            })
        }
        CustodyFailure::Problem(problem) => {
            anyhow::Error::new(problem_to_unavailable(problem, has_hardware))
        }
    }
}

fn problem_to_unavailable(problem: CustodyProblem, has_hardware: bool) -> IdentityKeyUnavailable {
    let disposition = match problem.disposition {
        RecoveryDisposition::ConfirmedPermanentLoss => {
            IdentityProblemDisposition::ConfirmedPermanentLoss
        }
        RecoveryDisposition::FixableUnlock => IdentityProblemDisposition::FixableUnlock,
        RecoveryDisposition::RemediationOnly | RecoveryDisposition::UnsupportedIdentity => {
            IdentityProblemDisposition::RemediationOnly
        }
    };
    IdentityKeyUnavailable {
        disposition,
        hardware_backend: has_hardware.then(platform_hardware),
        cause: problem.cause,
        remediation: (!problem.remediation.is_empty()).then_some(problem.remediation),
    }
}

/// A Server's identity key as its redeeming side proves itself by it.
impl crate::pairing::Identity for IdentityKey {
    fn material(
        &self,
    ) -> futures_util::future::BoxFuture<
        '_,
        std::result::Result<IdentityMaterial, crate::pairing::PairingFailure>,
    > {
        Box::pin(async move {
            IdentityKey::material(self)
                .await
                .map_err(super::identity_failure)
        })
    }

    fn fingerprint(&self) -> Result<Option<String>> {
        IdentityKey::fingerprint(self)
    }
}

/// Structured error explaining why a Server's identity key could not be loaded
/// or created, carrying client-facing disposition and remediation guidance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IdentityKeyUnavailable {
    disposition: IdentityProblemDisposition,
    hardware_backend: Option<&'static str>,
    cause: String,
    remediation: Option<String>,
}

impl IdentityKeyUnavailable {
    pub(crate) fn disposition(&self) -> IdentityProblemDisposition {
        self.disposition
    }

    pub(crate) fn problem(&self) -> crate::protocol::IdentityKeyProblem {
        crate::protocol::IdentityKeyProblem {
            disposition: self.disposition,
            hardware_backend: self.hardware_backend.map(ToOwned::to_owned),
            cause: self.cause.clone(),
            remediation: self.remediation.clone().unwrap_or_default(),
            blast_radius: None,
        }
    }

    pub(crate) fn within(error: &anyhow::Error) -> Option<&Self> {
        error.chain().find_map(|cause| cause.downcast_ref::<Self>())
    }
}

impl fmt::Display for IdentityKeyUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.cause)?;
        if let Some(remediation) = &self.remediation {
            write!(f, " {remediation}")?;
        }
        Ok(())
    }
}

impl std::error::Error for IdentityKeyUnavailable {}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn identity_key_creates_reloads_replaces_and_resets_pq_identity() {
        let dir = tempfile::tempdir().unwrap();
        let identity = IdentityKey::new(dir.path());
        assert_eq!(identity.fingerprint().unwrap(), None);
        assert_eq!(identity.inspect().unwrap().backing, IdentityBacking::None);

        // First use creates a PQ ML-DSA-87 software identity in file.
        let signer1 = identity.signer().await.unwrap();
        assert_eq!(signer1.kind(), IdentityKind::SoftwareMlDsa87);
        let fp1 = signer1.fingerprint();
        assert_eq!(identity.fingerprint().unwrap(), Some(fp1.to_hex()));

        // Reload on a fresh handle recovers the exact same PQ fingerprint.
        let reloaded = IdentityKey::new(dir.path());
        let signer_reloaded = reloaded.signer().await.unwrap();
        assert_eq!(signer_reloaded.fingerprint(), fp1);

        // Replacement produces a fresh PQ identity and installs it atomically.
        let replacement = reloaded.make_replacement().await.unwrap();
        let replaced = reloaded.take_up(replacement).await.unwrap();
        assert_eq!(replaced.old_fingerprint, Some(fp1.to_hex()));
        let fp2 = reloaded.fingerprint_pin().await.unwrap();
        assert_ne!(fp2, fp1);

        // Reset abandons the identity and defers recreation to next use.
        let reset = reloaded.let_go().await.unwrap();
        assert_eq!(reset.old_fingerprint, Some(fp2.to_hex()));
        assert_eq!(reloaded.fingerprint().unwrap(), None);
    }

    #[tokio::test]
    async fn release_identity_store_env_never_bypasses_hardware_or_grants_silent_file_consent() {
        // 1. When hardware is available on a release build, SHAMAN_IDENTITY_STORE=file
        //    alone MUST NOT bypass hardware selection.
        let dir_hw = tempfile::tempdir().unwrap();
        let hw_backend = Arc::new(super::super::hardware::FakePqBackend::new());
        let key_hw = IdentityKey::kept_in(
            dir_hw.path(),
            IdentityKeeping {
                store: Arc::new(NoSecretStore),
                backend: hw_backend,
                selection: Selection::Chosen {
                    store: IdentityStoreChoice::File,
                    shipped: true,
                },
                strategy: None,
                channel: "release".to_owned(),
            },
        );
        let signer = key_hw.signer().await.unwrap();
        assert_eq!(
            signer.kind(),
            IdentityKind::HardwareMlDsa87,
            "SHAMAN_IDENTITY_STORE=file alone must not bypass hardware on release builds"
        );

        // 2. When hardware is unavailable on a release build, SHAMAN_IDENTITY_STORE=file
        //    alone MUST NOT silently grant file consent.
        let dir_sw = tempfile::tempdir().unwrap();
        let sw_store: Arc<dyn SecretStore> = Arc::new(NoSecretStore);
        let sw_backend: Arc<dyn IdentityBackend> =
            Arc::new(SoftwareOnlyIdentityBackend::new(sw_store.clone()));
        let key_refused = IdentityKey::kept_in(
            dir_sw.path(),
            IdentityKeeping {
                store: sw_store.clone(),
                backend: sw_backend.clone(),
                selection: Selection::Chosen {
                    store: IdentityStoreChoice::File,
                    shipped: true,
                },
                strategy: None,
                channel: "release".to_owned(),
            },
        );
        let Err(err) = key_refused.signer().await else {
            panic!("SHAMAN_IDENTITY_STORE=file alone must not silently grant file consent");
        };
        let unavailable = IdentityKeyUnavailable::within(&err).expect("typed refusal");
        assert!(matches!(
            unavailable.disposition(),
            IdentityProblemDisposition::FallbackEligible { .. }
        ));

        // 3. Combining explicit --identity software AND SHAMAN_IDENTITY_STORE=file
        //    grants file consent and creates the software file identity.
        let key_explicit = IdentityKey::kept_in(
            dir_sw.path(),
            IdentityKeeping {
                store: sw_store,
                backend: sw_backend,
                selection: Selection::Chosen {
                    store: IdentityStoreChoice::File,
                    shipped: true,
                },
                strategy: Some(StrategyControl::Software),
                channel: "release".to_owned(),
            },
        );
        let signer_explicit = key_explicit.signer().await.unwrap();
        assert_eq!(signer_explicit.kind(), IdentityKind::SoftwareMlDsa87);
    }
}

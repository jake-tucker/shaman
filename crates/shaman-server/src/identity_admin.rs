//! Administering a Server's identity key (ADR-0096): how it stands, where a
//! new one may be kept, replacing it (`rotate`) and starting again without
//! it (`reset`). Both end every Pairing and Relay Login the Server has, and
//! run inside a running Server — holding Serving still, never stopping the
//! Server, its attached Clients or its Turns — or on a data directory no
//! Server runs over.
//!
//! What a Pairing or a Login was made under is cleared before the marker
//! saying which key the Server has is written anew or deleted, so however
//! far either gets before it stops, no record outlives the key it was made
//! under. A replacement is made, and signs, before anything else changes,
//! so one that cannot be made changes nothing at all.
//!
//! This is server administration: refused to Peers, and offered to no
//! Sidekick.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex, Weak},
    time::Duration,
};

use anyhow::{Context, Result};
use shaman_identity::{Fingerprint, IdentityKind};
use tokio::sync::watch;

use crate::{
    protocol::{
        self, HardwareProbeOutcome, HardwareProbeStatus, IdentityBlastRadius, IdentityCleared,
        IdentityEnsureAnswer, IdentityKeyProblem, IdentityKindId, IdentityNoticeDismissal,
        IdentityResetAnswer, IdentityRotateAnswer, IdentityStanding, IdentityStatus,
        IdentityStrategyChoice, IdentityUpgradeOffer, LocalIdentityRecordState,
        PqCapabilityProbeStatus, ServingSettings, SettingsSnapshot, SoftwareTierConsentStatus,
    },
    relays::RelayController,
    runtime::IdentityStoreChoice,
    serving::{
        HardwareProbe, IdentityBacking, IdentityKey, IdentityKeyUnavailable, IdentityPause,
        IdentityPolicy, ServingController, SoftwareFallbackTier,
        identity_custody::{IDENTITY_MARKER_FILE, ProbeReport},
        identity_marker::{IdentityMarker, MarkerReadError, UNKNOWN_IDENTITY_MESSAGE},
        identity_policy::{PqIdentityPolicy, SoftwareTierConsent},
        identity_selection::{
            CapabilityProbeResult, ProbedCapabilities, SoftwareStoreControl, StrategyControl,
            software_risk_explanation,
        },
    },
};

/// How long the Remotes and Relays a Server is about to give up its
/// identity key before are given, all at once, to hear it forget them.
pub(crate) const FORGET_BUDGET: Duration = Duration::from_secs(2);

/// What a Server's identity is administered alongside, as it runs or as it
/// rests.
pub(crate) struct AdminRun {
    /// The Settings in force, where a Server runs: what Serving is started
    /// under again once a key is replaced. None, over a data directory no
    /// Server runs over, where nothing is asked of a Remote or a Relay.
    pub(crate) settings: Option<watch::Receiver<SettingsSnapshot>>,
    /// Whether this is a release build, as it ships.
    pub(crate) release_build: bool,
    /// How long the Remotes and Relays are given to hear the Server forget
    /// them, as [`FORGET_BUDGET`] is.
    pub(crate) forget_budget: Duration,
}

/// What the hardware answered of whether it could keep a key, asked while
/// the software-backed key whose fingerprint this is was kept.
#[derive(Clone)]
struct HardwareFinding {
    fingerprint: String,
    probe: HardwareProbeStatus,
}

/// What a post-quantum capability probe discovered for the PQ identity whose
/// fingerprint this is (used to offer the single strongest voluntary upgrade).
#[derive(Clone)]
struct PqUpgradeFinding {
    fingerprint: String,
    capabilities: ProbedCapabilities,
}

/// How far replacing the identity, or starting again without it, got before
/// it stopped: every Pairing and Relay Login had ended, as `cleared` counts,
/// but the key could not be put in place, or let go of, so the old one
/// stands.
#[derive(Debug)]
pub(crate) struct KeyStands {
    cleared: IdentityCleared,
    why: anyhow::Error,
}

impl std::fmt::Display for KeyStands {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "every pairing and relay login this server had has ended ({} peers, {} remotes and \
             {} relay logins), but its identity key could not be changed, so the old one \
             stands: {:#}",
            self.cleared.peers_cleared,
            self.cleared.remotes_cleared,
            self.cleared.relay_logins_cleared,
            self.why
        )
    }
}

impl std::error::Error for KeyStands {}

/// A Server's identity, administered. Cloning it shares the one.
#[derive(Clone)]
pub(crate) struct IdentityAdmin(Arc<Inner>);

struct Inner {
    identity: IdentityKey,
    serving: ServingController,
    relays: RelayController,
    data_dir: PathBuf,
    run: AdminRun,
    /// How the identity stands, as the Server's Clients are told.
    standing: watch::Sender<IdentityStanding>,
    review_key: [u8; 32],
    /// What the hardware last answered of whether it could keep a key, for
    /// the software-backed key kept as it was asked.
    hardware_found: StdMutex<Option<HardwareFinding>>,
    /// What a post-quantum capability probe last discovered for a PQ identity,
    /// ranked `HardwareMlDsa87 > HardwareMlDsa65 > HybridMlDsa65EcdsaP256Sha512`.
    pq_upgrade_found: StdMutex<Option<PqUpgradeFinding>>,
    /// Held across working out how the identity stands and telling it, so
    /// what was worked out first is never told last.
    telling: StdMutex<()>,
    /// Why Serving, asked for as the Server started, could not start for
    /// want of the key, until it starts or the identity is started again.
    startup_blocked: StdMutex<Option<IdentityKeyProblem>>,
    /// Held across whatever changes the identity or its policy, so one runs
    /// at a time.
    changing: tokio::sync::Mutex<()>,
}

impl IdentityAdmin {
    /// The identity `identity` of the Server Serving as `serving`, with its
    /// Relays `relays`, administered alongside `run`.
    pub(crate) fn new(
        identity: IdentityKey,
        serving: ServingController,
        relays: RelayController,
        run: AdminRun,
    ) -> Self {
        let data_dir = serving.redeemer().data_dir().to_owned();
        let admin = Self(Arc::new(Inner {
            identity,
            serving,
            relays,
            data_dir,
            run,
            review_key: *blake3::hash(uuid::Uuid::new_v4().as_bytes()).as_bytes(),
            standing: watch::Sender::new(IdentityStanding {
                review: None,
                backing: protocol::IdentityBacking::None,
                allow_software: None,
                release_build: false,
                blast_radius: IdentityBlastRadius::default(),
                startup_serving_blocked: None,
                runtime_permanent_failure: None,
                record: None,
                upgrade_offer: None,
                software_consent: None,
            }),
            hardware_found: StdMutex::default(),
            pq_upgrade_found: StdMutex::default(),
            telling: StdMutex::default(),
            startup_blocked: StdMutex::default(),
            changing: tokio::sync::Mutex::default(),
        }));
        admin.refresh();
        admin
    }

    /// The identity `identity` of the Server Serving as `serving`, as a test
    /// administers it: with Relays of its own over its data directory that
    /// retry nothing within a test, the Remotes and Relays given 100ms to
    /// hear it forget them, Serving started again under `settings` where a
    /// Server runs, and none where they are none.
    #[cfg(test)]
    pub(crate) fn for_tests(
        identity: IdentityKey,
        serving: ServingController,
        settings: Option<watch::Receiver<SettingsSnapshot>>,
        release_build: bool,
    ) -> Self {
        let slow = Duration::from_secs(30);
        let relays = RelayController::new(
            serving.redeemer().data_dir(),
            protocol::WorkspacePaths::default(),
            serving.clone(),
            crate::relays::RelayTimings {
                answer_timeout: slow,
                retry_initial: slow,
                retry_max: slow,
                heartbeat_interval: slow,
                heartbeat_timeout: slow,
            },
            uuid::Uuid::new_v4(),
        )
        .expect("a test's Relays are read from its data directory");
        Self::new(
            identity,
            serving,
            relays,
            AdminRun {
                settings,
                release_build,
                forget_budget: Duration::from_millis(100),
            },
        )
    }

    /// The identity of the Server of `config`'s channel, administered over
    /// its data directory where no Server runs over it: as that Server would
    /// keep its key, asking no Remote or Relay anything and starting no
    /// Serving. Whoever asks for it holds the channel's election lock, so no
    /// Server starts over the directory meanwhile.
    pub(crate) async fn at_rest(config: &crate::RuntimeConfig) -> Result<Self> {
        let data_dir = config.data_dir();
        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("create the data directory {data_dir:?}"))?;
        let timings = crate::server::ServerTimings::default();
        let keeping = crate::serving::IdentityKeeping::for_this_machine(
            config.channel(),
            config.identity_store(),
            config
                .identity_strategy()
                .map(strategy_control_from_protocol),
            timings.identity_store_timeout,
            timings.identity_sign_timeout,
        );
        // Automatically retire any pre-cutover legacy P-256 trust, peer-owned
        // subagent trees, outstanding remote delegations, and legacy consent
        // before opening offline identity or pairing stores (ADR-0117).
        if matches!(
            crate::serving::legacy_migration::inspect_server_legacy_state(data_dir)?,
            crate::serving::legacy_migration::ServerLegacyInspection::Legacy(_)
        ) {
            let deleter = Arc::new(
                crate::serving::PlatformLegacyExternalKeyDeleter::for_this_machine(
                    keeping.store.clone(),
                ),
            );
            if data_dir.join(crate::storage::DATABASE_FILE).exists() {
                let repository = crate::storage::StorageRepository::open(data_dir)
                    .await
                    .context("open Session repository for offline legacy identity retirement")?;
                let persisted_sessions = repository
                    .load_sessions()
                    .await
                    .context("load persisted Sessions for offline legacy identity retirement")?;
                let workspaces = repository
                    .workspaces()
                    .await
                    .context("load Workspaces for offline legacy identity retirement")?;
                crate::serving::legacy_migration::retire_legacy_state_with_repository(
                    data_dir,
                    &repository,
                    persisted_sessions,
                    workspaces,
                    deleter,
                )
                .await?;
            } else {
                crate::serving::legacy_migration::ServerLegacyMigration::new(
                    data_dir.to_path_buf(),
                    Arc::new(crate::serving::legacy_migration::OfflineTrustTeardown),
                    deleter,
                )
                .run()
                .context("retire pre-cutover legacy server identity state")?;
            }
        }
        let identity = IdentityKey::kept_in(data_dir, keeping);
        let serving = ServingController::at_rest(identity.clone(), |identity| {
            crate::pairing::Redeemer::new(
                data_dir,
                timings.pairing_protocol,
                identity,
                crate::pairing::RedeemerTimings::default(),
            )
        })?;
        let relays = RelayController::new(
            data_dir,
            protocol::WorkspacePaths::default(),
            serving.clone(),
            crate::relays::RelayTimings {
                answer_timeout: timings.relay_answer_timeout,
                retry_initial: timings.relay_retry_initial,
                retry_max: timings.relay_retry_max,
                heartbeat_interval: timings.relay_heartbeat_interval,
                heartbeat_timeout: timings.relay_heartbeat_timeout,
            },
            uuid::Uuid::new_v4(),
        )?;
        Ok(Self::new(
            identity,
            serving,
            relays,
            AdminRun {
                settings: None,
                release_build: crate::runtime::this_build_ships(),
                forget_budget: FORGET_BUDGET,
            },
        ))
    }

    /// Follow saved state without asking hardware or opening credential stores.
    pub(crate) fn start(&self) {
        let inner = &self.0;
        let followed = Arc::downgrade(&self.0);
        let mut peers = inner.serving.peer_changes();
        let mut remotes = inner.serving.redeemer().listing_changes();
        let mut relays = inner.relays.subscribe();
        let mut refusals = inner.identity.refusals();
        let mut invalidations = inner.identity.custody().invalidations();
        let mut serving = inner.serving.serving();
        tokio::spawn(async move {
            loop {
                let changed = tokio::select! {
                    changed = peers.changed() => changed.is_ok(),
                    changed = remotes.changed() => changed.is_ok(),
                    changed = relays.changed() => changed.is_ok(),
                    changed = refusals.changed() => changed.is_ok(),
                    changed = invalidations.changed() => changed.is_ok(),
                    changed = serving.changed() => changed.is_ok(),
                };
                let Some(inner) = Weak::upgrade(&followed) else {
                    break;
                };
                if !changed {
                    break;
                }
                if serving.borrow_and_update().serving {
                    *inner.startup_blocked() = None;
                }
                IdentityAdmin(inner).refresh();
            }
        });
    }

    /// How the identity stands, as the Server's Clients are told, moving on
    /// as that changes.
    pub(crate) fn standing(&self) -> watch::Receiver<IdentityStanding> {
        self.0.standing.subscribe()
    }

    /// Notes that Serving, asked for as the Server started, could not start
    /// as `failed` says: where that was for want of hardware, or of a key
    /// lost for good, its Clients are told why until Serving starts or the
    /// identity is started again. A software-kept key that can be put right
    /// — a locked keychain, a key file gone — is left to the Log.
    pub(crate) fn note_startup_failure(&self, failed: &anyhow::Error) {
        let Some(problem) = IdentityKeyUnavailable::within(failed)
            .map(IdentityKeyUnavailable::problem)
            .filter(|problem| {
                problem.hardware_backend.is_some()
                    || problem.disposition
                        == protocol::IdentityProblemDisposition::ConfirmedPermanentLoss
            })
        else {
            return;
        };
        *self.0.startup_blocked() = Some(problem);
        self.refresh();
    }

    /// How the identity stands now: asking the hardware whether it could
    /// keep a key only where `probe` says, and nothing else of any store.
    /// What the hardware answered is told to the Server's Clients at once.
    pub(crate) async fn status(&self, probe: bool) -> Result<IdentityStatus> {
        let inner = &self.0;
        let asked = if probe {
            let asked = self.probe().await;
            self.refresh();
            Some(asked)
        } else {
            None
        };
        // Check for a PQ `server-identity.json` (present, unreadable, or unsupported)
        // before asking legacy `IdentityKey::inspect()`, which expects pre-cutover `kept_in`.
        let inspected = match inner.identity.inspect() {
            Ok(inspected) => Some(inspected),
            Err(error) => {
                let marker_path = inner.data_dir.join(IDENTITY_MARKER_FILE);
                if marker_path.exists() {
                    None
                } else {
                    return Err(error);
                }
            }
        };
        let legacy_backing = inspected
            .as_ref()
            .map_or(IdentityBacking::None, |inspected| inspected.backing.clone());
        let legacy_policy = inspected
            .as_ref()
            .map(|inspected| inspected.policy.clone())
            .unwrap_or_else(|| IdentityPolicy::read(&inner.data_dir).unwrap_or_default());
        let strongest_software_tier = match &asked {
            Some((_, raw_probed, Some(report)))
                if matches!(legacy_backing, IdentityBacking::None)
                    && inspected.is_some()
                    && inner.run.release_build
                    && IdentityKey::probe_fallback_eligible(raw_probed) =>
            {
                Some(IdentityKey::strongest_software_tier_from(report).into())
            }
            _ => None,
        };
        let pq_probe = asked
            .as_ref()
            .and_then(|(_, _, report)| report.as_ref())
            .map(pq_probe_status_from_report);
        // Unasked, what was last found for a software-backed key is told,
        // which the hardware was asked of without changing anything.
        let hardware_probe = asked
            .map(|(status, _, _)| status)
            .or_else(|| match &legacy_backing {
                IdentityBacking::Software { fingerprint, .. } => inner
                    .hardware_found()
                    .as_ref()
                    .filter(|found| found.fingerprint == *fingerprint)
                    .map(|found| found.probe.clone()),
                IdentityBacking::None | IdentityBacking::Hardware { .. } => None,
            });
        let record = self.local_record_state(&legacy_backing);
        let software_consent = self.software_consent_status();
        let upgrade_offer = self.upgrade_offer_for(&record);
        let allow_software = effective_allow_software(&legacy_policy, software_consent);
        Ok(IdentityStatus {
            backing: self.backing(&legacy_backing, &legacy_policy),
            allow_software,
            dismissed_software_notice_fingerprint: legacy_policy
                .dismissed_software_notice_fingerprint,
            blast_radius: self.blast_radius(),
            shaman_identity_store_override: inner
                .identity
                .chosen_store()
                .map(|chosen| chosen.to_string()),
            hardware_probe,
            release_build: inner.run.release_build,
            strongest_software_tier,
            record: Some(record),
            upgrade_offer,
            software_consent,
            pq_probe,
        })
    }

    /// Allow a tier on this machine. Approval for storage alone cannot
    /// restart a blocked listener, even if serving changed during consent.
    pub(crate) async fn allow_software(
        &self,
        tier: protocol::SoftwareFallbackTier,
        resume_serving: bool,
    ) -> Result<IdentityStatus> {
        let tier = SoftwareFallbackTier::try_from(tier)?;
        let changing = self.0.changing.lock().await;
        if self.0.startup_blocked().is_some() && self.serving_settings().is_some_and(|s| s.enabled)
        {
            anyhow::ensure!(
                resume_serving,
                "Allowing software can resume serving immediately. Turn serving off first or confirm that it may resume with --resume-serving."
            );
        }
        IdentityPolicy::change(&self.0.data_dir, |policy| {
            policy.allow_software = Some(tier);
            update_pq_software_consent(policy, |consent| consent.grant(tier));
        })?;
        drop(changing);
        self.refresh();
        if resume_serving {
            self.retry_unstarted_serving().await;
        }
        self.status(false).await
    }

    /// Revokes persisted software-only consent for `tier` on this machine.
    /// Existing working identities stay intact; future software creation in
    /// `tier` requires fresh consent.
    pub(crate) async fn revoke_software(
        &self,
        tier: protocol::SoftwareFallbackTier,
    ) -> Result<IdentityStatus> {
        let tier = SoftwareFallbackTier::try_from(tier)?;
        let changing = self.0.changing.lock().await;
        IdentityPolicy::change(&self.0.data_dir, |policy| {
            update_pq_software_consent(policy, |consent| consent.revoke(tier));
            if policy.allow_software == Some(tier) {
                policy.allow_software = None;
            }
        })?;
        drop(changing);
        self.refresh();
        self.status(false).await
    }

    /// Allows no software to keep a new key: hardware alone, or none. A key
    /// kept in software already stays as it is.
    pub(crate) async fn require_hardware(&self) -> Result<IdentityStatus> {
        let changing = self.0.changing.lock().await;
        IdentityPolicy::change(&self.0.data_dir, |policy| {
            policy.allow_software = None;
            update_pq_software_consent(policy, |consent| {
                consent.revoke(SoftwareFallbackTier::System);
                consent.revoke(SoftwareFallbackTier::File);
            });
        })?;
        drop(changing);
        self.refresh();
        self.status(false).await
    }

    /// Records the result of a post-quantum capability probe for `fingerprint`
    /// so clients learn of the single strongest voluntary upgrade available.
    #[cfg(test)]
    pub(crate) fn record_pq_probe_report(&self, fingerprint: &str, report: &ProbeReport) {
        *self.0.pq_upgrade_found() = Some(PqUpgradeFinding {
            fingerprint: fingerprint.to_owned(),
            capabilities: report.capabilities.clone(),
        });
        self.refresh();
    }

    /// Dismisses, for good, the voluntary upgrade notice (for `(fingerprint, best_available)`
    /// via [`PqIdentityPolicy`]) or the legacy software-backed notice for `fingerprint` alone.
    pub(crate) async fn dismiss_software_notice(
        &self,
        dismissal: IdentityNoticeDismissal,
    ) -> Result<()> {
        if let Some(best_available) = dismissal.best_available {
            let kind = identity_kind_from_protocol(best_available)?;
            let fingerprint = Fingerprint::from_hex(&dismissal.fingerprint)
                .map_err(|err| anyhow::anyhow!("invalid identity fingerprint: {err}"))?;
            let changing = self.0.changing.lock().await;
            PqIdentityPolicy::change_with(
                &self.0.data_dir,
                crate::runtime::replace_private_file,
                |policy| {
                    policy.dismiss_upgrade(&fingerprint, kind);
                },
            )?;
            drop(changing);
            self.refresh();
            return Ok(());
        }
        self.change_policy(|policy| {
            policy.dismissed_software_notice_fingerprint = Some(dismissal.fingerprint);
        })
        .await
    }

    /// Replaces the identity key with a new one, kept as
    /// [`IdentityKey::make_replacement_with`] keeps it, ending every Pairing and
    /// Relay Login: the replacement made and signing first, so failing that
    /// changes nothing; then, where a Server runs, every Remote and Relay
    /// asked under the old key to forget it, all within the budget; then
    /// every record of a Pairing or a Login cleared, and only then the
    /// marker written, naming the new key. The old key is deleted after,
    /// the software this machine allowed forgotten when the replacement is
    /// hardware or hybrid, and Serving, where its Settings ask for it, started
    /// again under the new key.
    #[cfg(test)]
    pub(crate) async fn rotate(&self) -> Result<IdentityRotateAnswer> {
        self.rotate_with_strategy(None, None).await
    }

    /// Replaces the identity key using optional explicit `--identity` strategy
    /// and software store overrides.
    pub(crate) async fn rotate_with_strategy(
        &self,
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
    ) -> Result<IdentityRotateAnswer> {
        self.rotate_reviewed(None, strategy, software_store).await
    }

    pub(crate) async fn rotate_reviewed(
        &self,
        review: Option<[u8; 32]>,
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
    ) -> Result<IdentityRotateAnswer> {
        let inner = &self.0;
        let changing = inner.changing.lock().await;
        self.refresh();
        let before = inner.standing.borrow().clone();
        let usable = matches!(
            before.record,
            Some(LocalIdentityRecordState::Present { .. })
        );
        if review.is_some() {
            anyhow::ensure!(
                before.review == review
                    && (matches!(
                        before.record,
                        Some(LocalIdentityRecordState::Unusable { .. })
                    ) || (usable && before.upgrade_offer.is_some())),
                "Identity or access changed. Review the replacement again."
            );
        }
        let replacement = inner
            .identity
            .make_replacement_with(
                strategy,
                software_store,
                matches!(
                    before.record,
                    Some(LocalIdentityRecordState::Unusable { .. })
                ),
            )
            .await?;
        let warning = replacement.warning().map(str::to_owned);
        let live_rotation = usable
            && inner.run.settings.is_some()
            && inner.identity.can_authenticate_existing().await;
        if review.is_some() && usable && !live_rotation {
            inner.identity.discard(replacement).await;
            self.refresh();
            anyhow::bail!(
                "The old identity could not be verified. Restore access and review again."
            );
        }
        let mut pause = inner.serving.pause_for_identity().await;
        self.refresh();
        if review.is_some()
            && (inner.standing.borrow().review != review
                || before.upgrade_offer.as_ref().is_some_and(|offer| {
                    offer.best_available != identity_kind_to_protocol(replacement.kind())
                }))
        {
            inner.identity.discard(replacement).await;
            self.resume(pause).await;
            anyhow::bail!("Identity, protection or access changed. Review the replacement again.");
        }
        let (remote_withdrawals_attempted, relay_forgets_attempted, _withdrawing) = if live_rotation
        {
            let budget = inner.run.forget_budget.min(FORGET_BUDGET);
            let ((count, guard), logins) = tokio::join!(
                inner
                    .serving
                    .redeemer()
                    .ask_every_remote_to_withdraw(budget),
                inner.relays.ask_every_relay_to_forget(budget),
            );
            (count, logins, Some(guard))
        } else {
            (0, 0, None)
        };
        // The network wait allowed independent relay and remote edits to land.
        if review.is_some() {
            self.refresh();
            if inner.standing.borrow().review != review {
                inner.identity.discard(replacement).await;
                self.resume(pause).await;
                anyhow::bail!(
                    "Access changed during cleanup. Check the other machines and relays before reviewing again."
                );
            }
        }
        let ended = match self.end_everything(&mut pause).await {
            Ok(ended) => ended,
            Err(failed) => {
                inner.identity.discard(replacement).await;
                self.resume(pause).await;
                return Err(failed);
            }
        };
        let replaced = match inner.identity.take_up(replacement).await {
            Ok(replaced) => replaced,
            Err(failed) => {
                self.resume(pause).await;
                return Err(KeyStands {
                    cleared: ended,
                    why: failed,
                }
                .into());
            }
        };
        let installed_in_hardware = matches!(
            replaced.kind,
            Some(
                IdentityKind::HardwareMlDsa87
                    | IdentityKind::HardwareMlDsa65
                    | IdentityKind::HybridMlDsa65EcdsaP256Sha512
            )
        );
        if installed_in_hardware {
            let _ = PqIdentityPolicy::change_with(
                &inner.data_dir,
                crate::runtime::replace_private_file,
                |policy| {
                    policy.software_consent.revoke(SoftwareFallbackTier::System);
                    policy.software_consent.revoke(SoftwareFallbackTier::File);
                },
            );
            let _ = IdentityPolicy::change(&inner.data_dir, |policy| {
                policy.allow_software = None;
            });
        }
        self.forget_what_the_key_said();
        self.resume(pause).await;
        drop(changing);
        self.refresh();
        Ok(IdentityRotateAnswer {
            status: self.status(false).await?,
            old_fingerprint: replaced.old_fingerprint,
            cleared: IdentityCleared {
                remote_withdrawals_attempted: remote_withdrawals_attempted as u64,
                relay_forgets_attempted: relay_forgets_attempted as u64,
                ..ended
            },
            warning,
        })
    }

    /// Once accepted, custody work belongs to the server. Dropping the
    /// HTTP handler's join handle only discards its reply.
    pub(crate) fn begin_ensure(
        &self,
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
        expected_serving: Option<bool>,
    ) -> tokio::task::JoinHandle<Result<IdentityEnsureAnswer>> {
        let admin = self.clone();
        tokio::spawn(async move {
            admin
                .ensure_identity(strategy, software_store, expected_serving)
                .await
        })
    }

    /// Ensures this Server has a working identity key, creating one at first
    /// use with optional explicit `--identity` strategy and software store
    /// overrides if absent, and leaving any existing identity untouched.
    async fn ensure_identity(
        &self,
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
        expected_serving: Option<bool>,
    ) -> Result<IdentityEnsureAnswer> {
        let inner = &self.0;
        let changing = inner.changing.lock().await;
        if let Some(expected) = expected_serving {
            anyhow::ensure!(
                expected == self.serving_settings().is_some_and(|s| s.enabled),
                "Serving preferences changed. Review serving before trying again."
            );
        }
        if !inner.data_dir.join(IDENTITY_MARKER_FILE).try_exists()? {
            anyhow::ensure!(
                self.blast_radius() == IdentityBlastRadius::default(),
                "The identity is missing but pairings or logins remain. Restore the identity before continuing."
            );
        }
        let ensured = inner.identity.ensure_with(strategy, software_store).await?;
        if ensured.created {
            self.forget_what_the_key_said();
            drop(changing);
            self.refresh();
            if expected_serving == Some(true) {
                self.retry_unstarted_serving().await;
            }
        } else {
            drop(changing);
        }
        Ok(IdentityEnsureAnswer {
            status: self.status(false).await?,
            created: ensured.created,
            warning: ensured.warning,
        })
    }

    /// Starts again without the identity key, ending every Pairing and Relay
    /// Login and asking no one anything: every record of a Pairing or a Login
    /// cleared first, and only then the marker deleted, with any key file,
    /// and what kept the key after. No key is made until the next use of one,
    /// so Serving stays stopped until then, whatever its Settings ask.
    pub(crate) async fn reset(&self) -> Result<IdentityResetAnswer> {
        let inner = &self.0;
        let changing = inner.changing.lock().await;
        let mut pause = inner.serving.pause_for_identity().await;
        let ended = match self.end_everything(&mut pause).await {
            Ok(ended) => ended,
            Err(failed) => {
                self.resume(pause).await;
                return Err(failed);
            }
        };
        let let_go = inner.identity.let_go().await;
        pause.leave_unstarted(self.serving_settings());
        let replaced = let_go.map_err(|failed| KeyStands {
            cleared: ended,
            why: failed,
        })?;
        self.forget_what_the_key_said();
        drop(changing);
        self.refresh();
        Ok(IdentityResetAnswer {
            status: self.status(false).await?,
            old_fingerprint: replaced.old_fingerprint,
            cleared: ended,
        })
    }

    /// Ends every Pairing, then every Relay Login, as a Server giving up its
    /// identity key does.
    async fn end_everything(&self, pause: &mut IdentityPause) -> Result<IdentityCleared> {
        let ended = pause.end_every_pairing().await?;
        let relay_logins = self
            .0
            .relays
            .forget_every_login()
            .await
            .context("forget this server's relay logins")?;
        Ok(IdentityCleared {
            peers_cleared: ended.peers as u64,
            remotes_cleared: ended.remotes as u64,
            relay_logins_cleared: relay_logins as u64,
            ..IdentityCleared::default()
        })
    }

    /// Lets Serving held still go on, started again where its Settings ask
    /// for it; where it cannot start, its listener says why.
    async fn resume(&self, pause: IdentityPause) {
        if let Err(failed) = pause.resume(self.serving_settings()).await {
            tracing::warn!(
                "Serving could not start again under this server's identity: {failed:#}"
            );
            self.note_startup_failure(&failed);
        }
    }

    /// Forgets what was found of the key let go of: whether hardware could
    /// keep one in its place, and why Serving could not start for want of it.
    fn forget_what_the_key_said(&self) {
        *self.0.hardware_found() = None;
        *self.0.pq_upgrade_found() = None;
        *self.0.startup_blocked() = None;
    }

    /// Changes this machine's identity policy as `change` says, telling the
    /// Server's Clients.
    async fn change_policy(&self, change: impl FnOnce(&mut IdentityPolicy)) -> Result<()> {
        let changing = self.0.changing.lock().await;
        IdentityPolicy::change(&self.0.data_dir, change)?;
        drop(changing);
        self.refresh();
        Ok(())
    }

    /// Starts Serving that could not start as the Server started, for want
    /// of a key, as the software just allowed may let it. Serving left
    /// unstarted otherwise — as starting the identity again leaves it — waits
    /// for its next use, so allowing software never makes a key of itself.
    async fn retry_unstarted_serving(&self) {
        let inner = &self.0;
        if inner.startup_blocked().is_none() {
            return;
        }
        let Some(settings) = self.serving_settings().filter(|settings| settings.enabled) else {
            return;
        };
        if inner.serving.is_serving() {
            return;
        }
        match inner.serving.adopt(settings).await {
            Ok(()) => *inner.startup_blocked() = None,
            Err(failed) => {
                tracing::warn!("Serving still could not start: {failed:#}");
                self.note_startup_failure(&failed);
            }
        }
        self.refresh();
    }

    /// The Serving Settings in force, where a Server runs.
    fn serving_settings(&self) -> Option<ServingSettings> {
        self.0
            .run
            .settings
            .as_ref()
            .map(|settings| settings.borrow().settings.serving.clone())
    }

    /// Asks the hardware whether it could keep a key now in ONE probe pass,
    /// recording both hardware availability and voluntary PQ upgrade offers.
    async fn probe(&self) -> (HardwareProbeStatus, HardwareProbe, Option<ProbeReport>) {
        let report = self.0.identity.probe_pq_hardware().await.ok();
        let (backend, probed) = match &report {
            Some(report) => IdentityKey::classify_hardware_probe(report),
            None => (
                crate::serving::platform_hardware(),
                HardwareProbe::Transient("identity capability probe failed".to_owned()),
            ),
        };
        let probe = probe_status(backend, &probed);
        if let Ok(inspected) = self.0.identity.inspect() {
            if let IdentityBacking::Software { fingerprint, .. } = &inspected.backing {
                *self.0.hardware_found() = Some(HardwareFinding {
                    fingerprint: fingerprint.clone(),
                    probe: probe.clone(),
                });
            }
            if let Some(report) = &report
                && let Ok(Some(fp)) = self.0.identity.fingerprint()
            {
                *self.0.pq_upgrade_found() = Some(PqUpgradeFinding {
                    fingerprint: fp,
                    capabilities: report.capabilities.clone(),
                });
            }
        }
        (probe, probed, report)
    }

    /// `problem`, as this Server's own Clients are told it, on a route no
    /// Peer may ask: where only a new identity puts it right, with what that
    /// would end, which no Peer is ever told.
    pub(crate) fn for_own_clients(
        &self,
        mut problem: Box<IdentityKeyProblem>,
    ) -> Box<IdentityKeyProblem> {
        if problem.disposition == protocol::IdentityProblemDisposition::ConfirmedPermanentLoss {
            problem.blast_radius = Some(self.blast_radius());
        }
        problem
    }

    /// Where the key is kept, as the Server's Clients are told.
    fn backing(
        &self,
        backing: &IdentityBacking,
        policy: &IdentityPolicy,
    ) -> protocol::IdentityBacking {
        match backing {
            IdentityBacking::None => protocol::IdentityBacking::None,
            IdentityBacking::Hardware {
                backend,
                fingerprint,
            } => protocol::IdentityBacking::Hardware {
                backend: (*backend).to_owned(),
                fingerprint: fingerprint.clone(),
            },
            IdentityBacking::Software { tier, fingerprint } => {
                let hardware_available = self.replaces_in_hardware()
                    && self.0.hardware_found().as_ref().is_some_and(|found| {
                        found.fingerprint == *fingerprint
                            && found.probe.outcome == HardwareProbeOutcome::Available
                    });
                protocol::IdentityBacking::Software {
                    tier: (*tier).into(),
                    fingerprint: fingerprint.clone(),
                    hardware_available,
                    notice_dismissed: policy.dismissed_software_notice_fingerprint.as_deref()
                        == Some(fingerprint),
                }
            }
        }
    }

    /// Whether a replacement for the key could be kept in hardware: not
    /// where `SHAMAN_IDENTITY_STORE` chooses software, which keeps every new
    /// key, a replacement too, there alone.
    fn replaces_in_hardware(&self) -> bool {
        !matches!(
            self.0.identity.chosen_store(),
            Some(IdentityStoreChoice::System | IdentityStoreChoice::File)
        )
    }

    /// What a new identity would end now.
    pub(crate) fn blast_radius(&self) -> IdentityBlastRadius {
        let inner = &self.0;
        IdentityBlastRadius {
            peers: inner.serving.peer_count() as u64,
            remotes: inner.serving.redeemer().committed_remotes().len() as u64,
            relay_logins: inner.relays.login_count() as u64,
        }
    }

    /// Reads the saved local post-quantum identity record state from disk
    /// without probing hardware or prompting for credentials (Spec #1130, #1123).
    fn local_record_state(&self, _backing: &IdentityBacking) -> LocalIdentityRecordState {
        let inner = &self.0;
        let runtime_failure = inner
            .identity
            .refusals()
            .borrow()
            .clone()
            .map(|problem| problem.cause)
            .or_else(|| {
                inner
                    .identity
                    .custody()
                    .invalidations()
                    .borrow()
                    .as_ref()
                    .map(|inv| inv.problem.cause.clone())
            });
        let marker_path = inner.data_dir.join(IDENTITY_MARKER_FILE);
        match IdentityMarker::read_file(&marker_path) {
            Ok(Some(validated)) => {
                let storage = validated.marker.storage.display_location().to_owned();
                let algorithm = pq_algorithm_label(validated.kind).to_owned();
                let fingerprint = validated.fingerprint.to_hex();
                if let Some(detail) = runtime_failure {
                    return LocalIdentityRecordState::Unusable {
                        storage: Some(storage),
                        algorithm: Some(algorithm),
                        fingerprint: Some(fingerprint),
                        detail,
                    };
                }
                let software_warning = if inner.run.release_build {
                    validated.marker.storage.software_tier().map(|tier| {
                        software_risk_explanation(tier, validated.marker.storage.storage_name())
                    })
                } else {
                    None
                };
                LocalIdentityRecordState::Present {
                    kind: identity_kind_to_protocol(validated.kind),
                    storage,
                    algorithm,
                    fingerprint,
                    software_warning,
                }
            }
            Err(MarkerReadError::Unsupported { .. }) => LocalIdentityRecordState::Unsupported {
                fingerprint: None,
                message: UNKNOWN_IDENTITY_MESSAGE.to_owned(),
            },
            Err(MarkerReadError::Corrupt { detail }) => LocalIdentityRecordState::Unusable {
                storage: None,
                algorithm: None,
                fingerprint: None,
                detail,
            },
            Err(MarkerReadError::Io { detail }) => LocalIdentityRecordState::Unreadable { detail },
            Ok(None) => {
                if let Some(detail) = runtime_failure {
                    return LocalIdentityRecordState::Unusable {
                        storage: None,
                        algorithm: None,
                        fingerprint: None,
                        detail,
                    };
                }
                if self.blast_radius() != IdentityBlastRadius::default() {
                    return LocalIdentityRecordState::Unusable {
                        storage: None,
                        algorithm: None,
                        fingerprint: None,
                        detail: "The identity is missing but pairings or relay logins remain. Restore the identity or review replacement.".into(),
                    };
                }
                LocalIdentityRecordState::Absent
            }
        }
    }

    /// Reads machine-local per-tier software consent without probing hardware.
    fn software_consent_status(&self) -> Option<SoftwareTierConsentStatus> {
        let policy = PqIdentityPolicy::read(&self.0.data_dir).ok()?;
        Some(SoftwareTierConsentStatus {
            system: policy.software_consent.system,
            file: policy.software_consent.file,
        })
    }

    /// Computes the single strongest voluntary upgrade offer when a recognised PQ
    /// marker is present and a stronger PQ option (`HardwareMlDsa87 >
    /// HardwareMlDsa65 > HybridMlDsa65EcdsaP256Sha512`) has been confirmed by a
    /// PQ capability probe, respecting persistent per-`(fingerprint, best_available)`
    /// dismissal.
    fn upgrade_offer_for(&self, record: &LocalIdentityRecordState) -> Option<IdentityUpgradeOffer> {
        let LocalIdentityRecordState::Present {
            kind, fingerprint, ..
        } = record
        else {
            return None;
        };
        if *kind == IdentityKindId::Unknown
            || !self.0.run.release_build
            || !self.replaces_in_hardware()
        {
            return None;
        }
        let found = self.0.pq_upgrade_found().clone()?;
        if found.fingerprint != *fingerprint {
            return None;
        }
        let best_kind = found.capabilities.strongest_available()?;
        if best_kind == IdentityKind::SoftwareMlDsa87 {
            return None;
        }
        let best_available = identity_kind_to_protocol(best_kind);
        if best_available.strength_rank() <= kind.strength_rank() {
            return None;
        }
        let (target_label, cli_command) =
            pq_upgrade_target_and_command(best_kind, &found.capabilities);
        let dismissed = Fingerprint::from_hex(fingerprint)
            .ok()
            .and_then(|fp| {
                let policy = PqIdentityPolicy::read(&self.0.data_dir).ok()?;
                Some(policy.is_upgrade_dismissed(&fp, best_kind))
            })
            .unwrap_or(false);
        Some(IdentityUpgradeOffer {
            current_fingerprint: fingerprint.clone(),
            best_available,
            target_label,
            cli_command: cli_command.to_owned(),
            dismissed,
        })
    }

    /// A run-local digest keeps login material and private records off the wire.
    fn review(
        &self,
        record: &LocalIdentityRecordState,
        offer: &Option<IdentityUpgradeOffer>,
    ) -> Result<[u8; 32]> {
        let mut digest = blake3::Hasher::new_keyed(&self.0.review_key);
        digest.update(&serde_json::to_vec(&(
            record,
            offer.as_ref().map(|o| o.best_available),
            self.blast_radius(),
        ))?);
        for file in [
            IDENTITY_MARKER_FILE,
            "peers.json",
            "remotes.json",
            crate::pairing::relay::RELAYS_FILE,
        ] {
            match std::fs::read(self.0.data_dir.join(file)) {
                Ok(bytes) => {
                    digest.update(&[1]);
                    digest.update(blake3::hash(&bytes).as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    digest.update(&[0]);
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(*digest.finalize().as_bytes())
    }

    fn refresh(&self) {
        let inner = &self.0;
        let _telling = inner
            .telling
            .lock()
            .expect("identity standing lock is not poisoned");
        let (backing, allow_software, record) = match inner.identity.inspect() {
            Ok(inspected) => {
                let record = self.local_record_state(&inspected.backing);
                (
                    self.backing(&inspected.backing, &inspected.policy),
                    inspected.policy.allow_software.map(Into::into),
                    record,
                )
            }
            Err(unread) => {
                let marker_path = inner.data_dir.join(IDENTITY_MARKER_FILE);
                if marker_path.exists() {
                    let legacy_policy = IdentityPolicy::read(&inner.data_dir).unwrap_or_default();
                    let record = self.local_record_state(&IdentityBacking::None);
                    (
                        protocol::IdentityBacking::None,
                        legacy_policy.allow_software.map(Into::into),
                        record,
                    )
                } else {
                    tracing::warn!(
                        "could not read how this server's identity key stands: {unread:#}"
                    );
                    (
                        protocol::IdentityBacking::None,
                        None,
                        LocalIdentityRecordState::Unreadable {
                            detail: format!("{unread:#}"),
                        },
                    )
                }
            }
        };
        let upgrade_offer = self.upgrade_offer_for(&record);
        let software_consent = self.software_consent_status();
        let allow_software = allow_software.or_else(|| {
            software_consent.and_then(|consent| {
                if consent.system {
                    Some(protocol::SoftwareFallbackTier::System)
                } else if consent.file {
                    Some(protocol::SoftwareFallbackTier::File)
                } else {
                    None
                }
            })
        });
        let standing = IdentityStanding {
            review: self.review(&record, &upgrade_offer).ok(),
            backing,
            allow_software,
            release_build: inner.run.release_build,
            blast_radius: self.blast_radius(),
            startup_serving_blocked: inner.startup_blocked().clone(),
            runtime_permanent_failure: inner.identity.runtime_refusal(),
            record: Some(record),
            upgrade_offer,
            software_consent,
        };
        inner.standing.send_if_modified(|told| {
            let changed = *told != standing;
            *told = standing;
            changed
        });
    }
}

impl Inner {
    fn hardware_found(&self) -> std::sync::MutexGuard<'_, Option<HardwareFinding>> {
        self.hardware_found
            .lock()
            .expect("hardware finding lock is not poisoned")
    }

    fn pq_upgrade_found(&self) -> std::sync::MutexGuard<'_, Option<PqUpgradeFinding>> {
        self.pq_upgrade_found
            .lock()
            .expect("pq upgrade finding lock is not poisoned")
    }

    fn startup_blocked(&self) -> std::sync::MutexGuard<'_, Option<IdentityKeyProblem>> {
        self.startup_blocked
            .lock()
            .expect("startup block lock is not poisoned")
    }
}

fn update_pq_software_consent(
    policy: &mut IdentityPolicy,
    mutate: impl FnOnce(&mut SoftwareTierConsent),
) {
    let mut consent = policy
        .later
        .get("software_consent")
        .cloned()
        .and_then(|value| serde_json::from_value::<SoftwareTierConsent>(value).ok())
        .unwrap_or_default();
    mutate(&mut consent);
    if let Ok(encoded) = serde_json::to_value(consent) {
        policy.later.insert("software_consent".to_owned(), encoded);
    }
}

pub(crate) fn strategy_control_from_protocol(choice: IdentityStrategyChoice) -> StrategyControl {
    match choice {
        IdentityStrategyChoice::Hardware => StrategyControl::Hardware,
        IdentityStrategyChoice::Hybrid => StrategyControl::Hybrid,
        IdentityStrategyChoice::Software => StrategyControl::Software,
    }
}

pub(crate) fn software_store_from_protocol(
    tier: protocol::SoftwareFallbackTier,
) -> Result<SoftwareStoreControl> {
    match tier {
        protocol::SoftwareFallbackTier::System => Ok(SoftwareStoreControl::System),
        protocol::SoftwareFallbackTier::File => Ok(SoftwareStoreControl::File),
        protocol::SoftwareFallbackTier::Unknown => Err(anyhow::anyhow!(
            "this Shaman knows no such software storage tier"
        )),
    }
}

fn pq_probe_status_from_report(report: &ProbeReport) -> PqCapabilityProbeStatus {
    let caps = &report.capabilities;
    for result in [&caps.hardware_87, &caps.hardware_65, &caps.hybrid] {
        let Some(result) = result else {
            return PqCapabilityProbeStatus::Blocked {
                cause: "Could not establish hardware support.".into(),
                remediation: "Check access to hardware and retry.".into(),
                folded_summary: report.folded_summary.clone(),
            };
        };
        match result {
            CapabilityProbeResult::Blocked {
                detail,
                remediation,
                ..
            } => {
                return PqCapabilityProbeStatus::Blocked {
                    cause: detail.clone(),
                    remediation: remediation.clone(),
                    folded_summary: report.folded_summary.clone(),
                };
            }
            CapabilityProbeResult::TimedOut { detail } => {
                return PqCapabilityProbeStatus::Blocked {
                    cause: detail.clone(),
                    remediation: "Press r to check again.".to_owned(),
                    folded_summary: report.folded_summary.clone(),
                };
            }
            CapabilityProbeResult::Available { .. } => break,
            CapabilityProbeResult::ConfirmedUnsupported { .. } => {}
        }
    }
    if let Some(CapabilityProbeResult::Available { storage_label }) = &caps.hardware_87 {
        return PqCapabilityProbeStatus::HardwareMlDsa87 {
            storage_label: storage_label.clone(),
            folded_summary: report.folded_summary.clone(),
        };
    }
    if let Some(CapabilityProbeResult::Available { storage_label }) = &caps.hardware_65 {
        return PqCapabilityProbeStatus::HardwareMlDsa65 {
            storage_label: storage_label.clone(),
            folded_summary: report.folded_summary.clone(),
        };
    }
    if let Some(CapabilityProbeResult::Available { storage_label }) = &caps.hybrid {
        let (software_tier, software_storage_label) = match &caps.software_system {
            Some(CapabilityProbeResult::Available { storage_label }) => (
                Some(protocol::SoftwareFallbackTier::System),
                Some(storage_label.clone()),
            ),
            Some(CapabilityProbeResult::ConfirmedUnsupported { .. }) => (
                Some(protocol::SoftwareFallbackTier::File),
                Some(caps.platform.software_file.clone()),
            ),
            _ => (None, None),
        };
        return PqCapabilityProbeStatus::HybridChoice {
            hybrid_storage_label: storage_label.clone(),
            hardware_name: caps.platform.hardware.clone(),
            software_tier,
            software_storage_label,
            unavailable_summary: caps.unavailable_explanation(),
            folded_summary: report.folded_summary.clone(),
        };
    }
    match &caps.software_system {
        Some(CapabilityProbeResult::Blocked {
            detail,
            remediation,
            ..
        }) => PqCapabilityProbeStatus::Blocked {
            cause: detail.clone(),
            remediation: remediation.clone(),
            folded_summary: report.folded_summary.clone(),
        },
        Some(CapabilityProbeResult::Available { storage_label }) => {
            PqCapabilityProbeStatus::SoftwareOnly {
                tier: protocol::SoftwareFallbackTier::System,
                storage_label: storage_label.clone(),
                unavailable_summary: caps.unavailable_explanation(),
                folded_summary: report.folded_summary.clone(),
            }
        }
        Some(CapabilityProbeResult::ConfirmedUnsupported { .. }) => {
            PqCapabilityProbeStatus::SoftwareOnly {
                tier: protocol::SoftwareFallbackTier::File,
                storage_label: caps.platform.software_file.clone(),
                unavailable_summary: caps.unavailable_explanation(),
                folded_summary: report.folded_summary.clone(),
            }
        }
        _ => PqCapabilityProbeStatus::Blocked {
            cause: "Could not check this machine's identity storage.".to_owned(),
            remediation: "Press r to check again.".to_owned(),
            folded_summary: report.folded_summary.clone(),
        },
    }
}

fn identity_kind_to_protocol(kind: IdentityKind) -> IdentityKindId {
    match kind {
        IdentityKind::HardwareMlDsa87 => IdentityKindId::HardwareMlDsa87,
        IdentityKind::HardwareMlDsa65 => IdentityKindId::HardwareMlDsa65,
        IdentityKind::HybridMlDsa65EcdsaP256Sha512 => IdentityKindId::HybridMlDsa65EcdsaP256Sha512,
        IdentityKind::SoftwareMlDsa87 => IdentityKindId::SoftwareMlDsa87,
    }
}

fn identity_kind_from_protocol(kind: IdentityKindId) -> Result<IdentityKind> {
    match kind {
        IdentityKindId::HardwareMlDsa87 => Ok(IdentityKind::HardwareMlDsa87),
        IdentityKindId::HardwareMlDsa65 => Ok(IdentityKind::HardwareMlDsa65),
        IdentityKindId::HybridMlDsa65EcdsaP256Sha512 => {
            Ok(IdentityKind::HybridMlDsa65EcdsaP256Sha512)
        }
        IdentityKindId::SoftwareMlDsa87 => Ok(IdentityKind::SoftwareMlDsa87),
        IdentityKindId::Unknown => Err(anyhow::anyhow!(
            "this Shaman knows no such identity upgrade kind"
        )),
    }
}

const fn pq_algorithm_label(kind: IdentityKind) -> &'static str {
    match kind {
        IdentityKind::HardwareMlDsa87 | IdentityKind::SoftwareMlDsa87 => "ML-DSA-87",
        IdentityKind::HardwareMlDsa65 => "ML-DSA-65",
        IdentityKind::HybridMlDsa65EcdsaP256Sha512 => "P-256 with ML-DSA-65",
    }
}

fn pq_upgrade_target_and_command(
    kind: IdentityKind,
    capabilities: &ProbedCapabilities,
) -> (String, &'static str) {
    match kind {
        IdentityKind::HardwareMlDsa87 => {
            let store = match &capabilities.hardware_87 {
                Some(CapabilityProbeResult::Available { storage_label }) => storage_label.as_str(),
                _ => capabilities.platform.hardware.as_str(),
            };
            (
                format!("in {store} (ML-DSA-87)"),
                "shaman server identity rotate --identity hardware --yes",
            )
        }
        IdentityKind::HardwareMlDsa65 => {
            let store = match &capabilities.hardware_65 {
                Some(CapabilityProbeResult::Available { storage_label }) => storage_label.as_str(),
                _ => capabilities.platform.hardware.as_str(),
            };
            (
                format!("in {store} (ML-DSA-65)"),
                "shaman server identity rotate --identity hardware --yes",
            )
        }
        IdentityKind::HybridMlDsa65EcdsaP256Sha512 => {
            let store = match &capabilities.hybrid {
                Some(CapabilityProbeResult::Available { storage_label }) => storage_label.as_str(),
                _ => capabilities.platform.hybrid.as_str(),
            };
            (
                format!("split between {store} (P-256 with ML-DSA-65)"),
                "shaman server identity rotate --identity hybrid --yes",
            )
        }
        IdentityKind::SoftwareMlDsa87 => (
            format!("in {} (ML-DSA-87)", capabilities.platform.software_system),
            "shaman server identity rotate --identity software --yes",
        ),
    }
}

/// What the hardware, named `backend`, answered of whether it could keep a
/// key now, as its user is told.
fn effective_allow_software(
    legacy_policy: &IdentityPolicy,
    consent: Option<SoftwareTierConsentStatus>,
) -> Option<protocol::SoftwareFallbackTier> {
    legacy_policy.allow_software.map(Into::into).or_else(|| {
        consent.and_then(|consent| {
            if consent.system {
                Some(protocol::SoftwareFallbackTier::System)
            } else if consent.file {
                Some(protocol::SoftwareFallbackTier::File)
            } else {
                None
            }
        })
    })
}

fn probe_status(backend: &str, probed: &HardwareProbe) -> HardwareProbeStatus {
    let (outcome, cause, remediation) = match probed {
        HardwareProbe::Available => (HardwareProbeOutcome::Available, None, None),
        HardwareProbe::FixableBlock(cause) => (
            HardwareProbeOutcome::FixableBlock,
            Some(cause.told()),
            Some(cause.remediation().to_owned()),
        ),
        HardwareProbe::Unavailable(cause) => (
            HardwareProbeOutcome::Unavailable,
            Some(cause.told()),
            Some(cause.remediation().to_owned()),
        ),
        HardwareProbe::Transient(detail) => (
            HardwareProbeOutcome::Transient,
            Some(format!("it did not answer ({detail})")),
            Some("Try again shortly.".to_owned()),
        ),
    };
    HardwareProbeStatus {
        backend: backend.to_owned(),
        outcome,
        cause,
        remediation,
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;
    use crate::{
        pairing::{StoredRemote, relay::RELAYS_FILE},
        protocol::{IdentityProblemDisposition, Remote, RemoteStatus},
        secret_store::FakeSecretStore,
        serving::{
            FakePqBackend, HardwareCause, HardwareError, IdentityKeeping, PermanentLossReason,
            Selection, identity_selection::UnsupportedReason,
        },
    };

    /// A Server's data directory, its identity kept in `hardware` first and
    /// in software only as its machine allows, and what administers it.
    struct Fixture {
        directory: tempfile::TempDir,
        hardware: Arc<FakePqBackend>,
        store: Arc<FakeSecretStore>,
        selection: Selection,
        settings: watch::Sender<SettingsSnapshot>,
    }

    impl Fixture {
        fn new() -> Self {
            let store = Arc::new(FakeSecretStore::default());
            Self {
                directory: tempfile::tempdir().unwrap(),
                hardware: Arc::new(FakePqBackend::new().with_store(store.clone())),
                store,
                selection: Selection::ReleaseBuild,
                settings: watch::Sender::new(SettingsSnapshot::default()),
            }
        }

        fn path(&self) -> &Path {
            self.directory.path()
        }

        fn identity(&self) -> IdentityKey {
            IdentityKey::kept_in(
                self.path(),
                IdentityKeeping {
                    store: self.store.clone(),
                    backend: self.hardware.clone(),
                    selection: self.selection,
                    strategy: None,
                    channel: "test".to_owned(),
                },
            )
        }

        /// The Server over the directory as its records stand now, its
        /// administration run as a running Server's is where `running`, and
        /// as a data directory's no Server runs over otherwise.
        fn admin(&self, running: bool, release_build: bool) -> IdentityAdmin {
            self.admin_with_identity(self.identity(), running, release_build)
        }

        fn admin_with_identity(
            &self,
            identity: IdentityKey,
            running: bool,
            release_build: bool,
        ) -> IdentityAdmin {
            let serving = ServingController::for_tests(
                self.path(),
                identity.clone(),
                "http://127.0.0.1:9".to_owned(),
            );
            IdentityAdmin::for_tests(
                identity,
                serving,
                running.then(|| self.settings.subscribe()),
                release_build,
            )
        }

        /// Asks for Serving, its listener on loopback.
        fn serve(&self) {
            self.settings.send_modify(|snapshot| {
                snapshot.settings.serving = ServingSettings {
                    enabled: true,
                    listener: true,
                    port: 0,
                    bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
                    relays: Vec::new(),
                    ..ServingSettings::default()
                };
            });
        }

        /// Makes the first key in the file, as a machine with no hardware
        /// that allows the file does.
        async fn key_in_file(&self) -> shaman_identity::Fingerprint {
            PqIdentityPolicy::change_with(
                self.path(),
                crate::runtime::replace_private_file,
                |policy| {
                    policy.software_consent.grant(SoftwareFallbackTier::File);
                },
            )
            .unwrap();
            self.hardware
                .set_probe(HardwareProbe::Unavailable(HardwareCause::NoBackend));
            self.store.set_available(false);
            let key = self.identity().fingerprint_pin().await.unwrap();
            self.store.set_available(true);
            self.hardware.set_probe(HardwareProbe::Available);
            key
        }

        fn seed_file_path(&self) -> PathBuf {
            let marker = self.read("server-identity.json");
            let file_name = marker["storage"]["file_name"]
                .as_str()
                .expect("software file marker records file_name");
            self.path().join(file_name)
        }

        /// Records two Peers, a tombstone, one Remote at `remote_way`, and
        /// two Relays, one logged in at `logged_in_relay` and Served through,
        /// its Login lapsed, the other never logged in at.
        fn pair(&self, remote_way: std::net::SocketAddr, logged_in_relay: &str) {
            let peer = |id: &str, key: u8| {
                json!({
                    "id": id,
                    "pin": shaman_identity::Fingerprint::from_bytes([key; 32]).to_hex(),
                    "capabilities": ["sessions:read"],
                    "posture_ceiling": "ask",
                })
            };
            self.write("peers.json", &json!([peer("one", 1), peer("two", 2)]));
            self.write("revoked-peers.json", &json!(["gone"]));
            let studio_pin = shaman_identity::Fingerprint::from_bytes([3; 32]);
            let remote = StoredRemote {
                remote: Remote {
                    edit_revision: Default::default(),
                    name: "studio".to_owned(),
                    fingerprint: studio_pin.to_hex(),
                    ways: vec![crate::protocol::Way::Direct(remote_way)],
                    status: RemoteStatus::Available,
                    icon: None,
                    capabilities: None,
                    posture_ceiling: None,
                    identity: None,
                    network_sharing: Default::default(),
                },
                server_pin: studio_pin,
                answered: Vec::new(),
                generation: 0,
                offer: None,
                uncommitted: false,
                direct_ways: Default::default(),
            };
            self.write("remotes.json", &serde_json::to_value(vec![remote]).unwrap());
            self.write(
                RELAYS_FILE,
                &json!([
                    {
                        "address": logged_in_relay,
                        "logged_in": true,
                        "login_needed": true,
                        "serve_through": true,
                        "untold_lapse": Uuid::new_v4(),
                    },
                    {"address": "https://other.example.com", "serve_through": true},
                ]),
            );
        }

        fn write(&self, file: &str, value: &Value) {
            fs::write(self.path().join(file), serde_json::to_vec(value).unwrap()).unwrap();
        }

        fn read(&self, file: &str) -> Value {
            serde_json::from_slice(&fs::read(self.path().join(file)).unwrap()).unwrap()
        }
    }

    /// An address that takes connections and never answers what is asked
    /// over them, as a Remote or a Relay that hangs does, held open for as
    /// long as the listener is.
    fn hanging() -> (std::net::TcpListener, std::net::SocketAddr) {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        (listener, address)
    }

    #[tokio::test]
    async fn reviewed_recovery_respects_release_software_consent_and_survives_a_dropped_reply() {
        let fixture = Fixture::new();
        let identity = IdentityKey::kept_in(
            fixture.path(),
            IdentityKeeping {
                store: fixture.store.clone(),
                backend: Arc::new(crate::serving::SoftwareOnlyIdentityBackend::new(
                    fixture.store.clone(),
                )),
                selection: Selection::ReleaseBuild,
                strategy: None,
                channel: "test".into(),
            },
        );
        let (_listener, way) = hanging();
        let relay = "https://relay.example.com";
        fixture.pair(way, relay);
        fixture.settings.send_modify(|snapshot| {
            snapshot.settings.serving.relays = vec![relay.to_owned()];
            snapshot.settings.serving.port = 8787;
            snapshot.pinned.insert(
                protocol::settings::keys::SERVING_RELAYS.into(),
                fixture.path().join("settings.jsonc"),
            );
        });
        let saved = fixture.settings.borrow().clone();
        let admin = fixture.admin_with_identity(identity, true, true);
        let mut standing = admin.standing();
        let initial = standing.borrow().clone();
        assert!(initial.review.is_some());
        assert!(
            admin
                .rotate_reviewed(initial.review, None, None)
                .await
                .is_err()
        );
        assert_eq!(admin.blast_radius(), initial.blast_radius);
        admin
            .allow_software(protocol::SoftwareFallbackTier::System, false)
            .await
            .unwrap();
        let review = standing.borrow_and_update().review;
        // The server owns accepted work, the waiting HTTP client owns only the reply.
        let gate = admin.0.changing.lock().await;
        let owner = admin.clone();
        let (send, reply) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            let answer = owner.rotate_reviewed(review, None, None).await.unwrap();
            assert!(send.send(answer).is_err());
        });
        drop(reply);
        drop(gate);
        worker.await.unwrap();
        assert!(matches!(
            standing.borrow().record,
            Some(LocalIdentityRecordState::Present {
                kind: IdentityKindId::SoftwareMlDsa87,
                ..
            })
        ));
        assert_eq!(admin.blast_radius(), IdentityBlastRadius::default());
        assert_eq!(fixture.read(RELAYS_FILE)[0]["address"], relay);
        assert_eq!(fixture.read(RELAYS_FILE)[0]["serve_through"], true);
        assert_eq!(
            fixture.settings.borrow().settings.serving,
            saved.settings.serving
        );
        assert_eq!(fixture.settings.borrow().pinned, saved.pinned);
    }

    #[tokio::test]
    async fn missing_identity_with_trust_requires_a_fresh_review_even_at_equal_counts() {
        let fixture = Fixture::new();
        let (_remote, way) = hanging();
        fixture.pair(way, "https://relay.example.com");
        let admin = fixture.admin(true, false);
        admin.refresh();
        let initial = admin.standing().borrow().clone();
        assert!(matches!(
            initial.record,
            Some(LocalIdentityRecordState::Unusable { .. })
        ));
        let review = initial.review.unwrap();
        let mut peers = fixture.read("peers.json");
        peers[0]["id"] = json!("changed");
        fixture.write("peers.json", &peers);
        assert!(
            admin
                .rotate_reviewed(Some(review), None, None)
                .await
                .is_err()
        );
        assert_eq!(initial.blast_radius, admin.blast_radius());
        assert_eq!(fixture.read("peers.json"), peers);
        let fresh = admin.standing().borrow().review.unwrap();
        assert_ne!(fresh, review);
        let recovered = admin
            .rotate_reviewed(Some(fresh), None, None)
            .await
            .unwrap();
        assert_eq!(recovered.cleared.remote_withdrawals_attempted, 0);
        assert_eq!(recovered.cleared.relay_forgets_attempted, 0);
        assert_eq!(
            recovered.status.blast_radius,
            IdentityBlastRadius::default()
        );
    }

    /// Replacing the identity while the Server runs puts a new key, made and
    /// marked in hardware, in place of the one it had in software: every
    /// Pairing and Relay Login it had ends, each Remote and Relay is asked
    /// under the old key to forget it, and however long they take to answer,
    /// no longer than the budget is spent on them. Each Relay entry stays,
    /// with its user's choice to Serve through it, needing a login, its
    /// lapse forgotten; the old key and the software the machine allowed go,
    /// and every use of the key gets the new one from then on.
    #[tokio::test]
    async fn rotating_replaces_the_key_and_ends_every_pairing_and_login() {
        let fixture = Fixture::new();
        let old_key = fixture.key_in_file().await;
        let (_remote, remote_way) = hanging();
        let (_relay, relay_way) = hanging();
        let relay = format!("http://{relay_way}");
        fixture.pair(remote_way, &relay);
        let admin = fixture.admin(true, false);
        assert_eq!(
            admin.status(false).await.unwrap().blast_radius,
            IdentityBlastRadius {
                peers: 2,
                remotes: 1,
                relay_logins: 1,
            }
        );

        let old_seed_path = fixture.seed_file_path();
        let begun = tokio::time::Instant::now();
        let rotated = admin.rotate().await.unwrap();
        assert!(
            begun.elapsed() < Duration::from_secs(5),
            "the Remote and Relay that never answer are given the budget alone"
        );

        assert_eq!(rotated.old_fingerprint, Some(old_key.to_hex()));
        assert_eq!(
            rotated.cleared,
            IdentityCleared {
                peers_cleared: 2,
                remotes_cleared: 1,
                relay_logins_cleared: 1,
                remote_withdrawals_attempted: 1,
                relay_forgets_attempted: 1,
            }
        );
        let protocol::IdentityBacking::Hardware {
            backend,
            fingerprint: new_fingerprint,
        } = &rotated.status.backing
        else {
            panic!(
                "the new key is hardware-backed: {:?}",
                rotated.status.backing
            );
        };
        assert!(!backend.is_empty());
        assert_eq!(rotated.status.blast_radius, IdentityBlastRadius::default());
        assert_eq!(
            rotated.status.allow_software, None,
            "the file is no longer allowed"
        );

        assert_eq!(fixture.read("peers.json"), json!([]));
        assert_eq!(fixture.read("revoked-peers.json"), json!([]));
        assert_eq!(fixture.read("remotes.json"), json!([]));
        assert_eq!(
            fixture.read(RELAYS_FILE),
            json!([
                {"address": relay, "logged_in": false, "login_needed": false, "serve_through": true},
                {"address": "https://other.example.com", "logged_in": false, "login_needed": false, "serve_through": true},
            ]),
            "each entry stays, with its choice to Serve through it, and no Login"
        );
        assert_eq!(fixture.read("server-identity.json")["format"], 1);
        assert!(!old_seed_path.exists(), "the old key file is deleted");
        assert_eq!(fixture.hardware.key_count(), 1);

        let in_use = admin.0.identity.fingerprint_pin().await.unwrap();
        assert_eq!(&in_use.to_hex(), new_fingerprint);
        assert_ne!(in_use, old_key);
        assert_eq!(
            fixture.identity().fingerprint_pin().await.unwrap(),
            in_use,
            "the next start gets the new key"
        );
    }

    /// A replacement that cannot be made changes nothing at all: every
    /// record of a Pairing or a Login, the marker and the key in use stay as
    /// they were, and the refusal says why in kind.
    #[tokio::test]
    async fn a_replacement_that_cannot_be_made_changes_nothing() {
        let fixture = Fixture::new();
        let old_key = fixture.key_in_file().await;
        let (_remote, remote_way) = hanging();
        fixture.pair(remote_way, "https://relay.example.com");
        let records = [
            "peers.json",
            "revoked-peers.json",
            "remotes.json",
            RELAYS_FILE,
        ]
        .map(|file| fixture.read(file));
        let marker = fixture.read("server-identity.json");
        let admin = fixture.admin(true, false);
        fixture
            .hardware
            .set_probe(HardwareProbe::Unavailable(HardwareCause::NoBackend));

        let refused = admin.rotate().await.unwrap_err();
        let unavailable = refused
            .downcast_ref::<IdentityKeyUnavailable>()
            .expect("the refusal says why the key could not be made");
        assert_eq!(
            unavailable.problem().disposition,
            IdentityProblemDisposition::RemediationOnly
        );
        assert_eq!(
            [
                "peers.json",
                "revoked-peers.json",
                "remotes.json",
                RELAYS_FILE
            ]
            .map(|file| fixture.read(file)),
            records
        );
        assert_eq!(fixture.read("server-identity.json"), marker);
        assert_eq!(admin.0.identity.fingerprint_pin().await.unwrap(), old_key);
        assert_eq!(fixture.hardware.key_count(), 0, "nothing is left of it");
        assert_eq!(admin.status(false).await.unwrap().blast_radius.peers, 2);
    }

    /// Records that cannot be cleared leave the key as it was: the
    /// replacement made is deleted, no marker names it, and Serving its
    /// Settings ask for goes on under the old key.
    #[tokio::test]
    async fn records_that_cannot_be_cleared_leave_the_key_as_it_was() {
        let fixture = Fixture::new();
        let old_key = fixture.key_in_file().await;
        let (_remote, remote_way) = hanging();
        fixture.pair(remote_way, "https://relay.example.com");
        fixture.serve();
        let admin = fixture.admin(true, false);
        admin
            .0
            .serving
            .adopt(fixture.settings.borrow().settings.serving.clone())
            .await
            .unwrap();
        let marker = fixture.read("server-identity.json");
        // Nothing can be renamed over a directory holding something.
        fs::remove_file(fixture.path().join("peers.json")).unwrap();
        fs::create_dir(fixture.path().join("peers.json")).unwrap();
        fs::write(fixture.path().join("peers.json").join("held"), b"").unwrap();

        admin.rotate().await.unwrap_err();
        assert_eq!(fixture.read("server-identity.json"), marker);
        assert_eq!(admin.0.identity.fingerprint_pin().await.unwrap(), old_key);
        assert_eq!(
            fixture.hardware.key_count(),
            0,
            "the replacement is deleted"
        );
        assert_eq!(
            fixture.read(RELAYS_FILE)[0]["logged_in"],
            true,
            "nothing past the records that failed is cleared"
        );
        assert!(admin.0.serving.is_serving(), "Serving goes on");
    }

    /// Every record of a Pairing is cleared before the marker naming the new
    /// key is written: a marker that cannot be written leaves no record
    /// behind to outlive the key it was made under.
    #[tokio::test]
    async fn records_are_cleared_before_the_new_marker_is_written() {
        let fixture = Fixture::new();
        fixture.key_in_file().await;
        let (_remote, remote_way) = hanging();
        fixture.pair(remote_way, "https://relay.example.com");
        let admin = fixture.admin(false, false);
        admin.0.identity.fingerprint_pin().await.unwrap();
        // Nothing can be renamed over a directory holding something.
        let marker = fixture.path().join("server-identity.json");
        fs::remove_file(&marker).unwrap();
        fs::create_dir(&marker).unwrap();
        fs::write(marker.join("held"), b"").unwrap();

        admin.rotate().await.unwrap_err();
        assert!(marker.is_dir(), "no marker names the new key");
        assert_eq!(fixture.read("peers.json"), json!([]));
        assert_eq!(fixture.read("remotes.json"), json!([]));
        assert_eq!(fixture.read(RELAYS_FILE)[0]["logged_in"], false);
    }

    /// Replacing the identity of a Server Serving starts Serving again
    /// under the new key, its listener open, without its being asked.
    #[tokio::test]
    async fn rotating_starts_serving_again_under_the_new_key() {
        let fixture = Fixture::new();
        fixture.key_in_file().await;
        fixture.serve();
        let admin = fixture.admin(true, false);
        admin
            .0
            .serving
            .adopt(fixture.settings.borrow().settings.serving.clone())
            .await
            .unwrap();

        let rotated = admin.rotate().await.unwrap();
        assert!(admin.0.serving.is_serving());
        assert!(admin.0.serving.address().is_some(), "the listener is open");
        assert_eq!(
            Some(
                admin
                    .0
                    .serving
                    .identity_key()
                    .fingerprint_pin()
                    .await
                    .unwrap()
                    .to_hex()
            ),
            rotated.status.backing.fingerprint().map(str::to_owned)
        );
    }

    /// Starting again without the identity ends every Pairing and Relay
    /// Login, clearing their records first, then deletes the marker and the
    /// key file and leaves no key until the next use of one makes it:
    /// Serving stays stopped meanwhile, whatever its Settings ask. The
    /// software the machine allows stays allowed, and the notice it
    /// dismissed is forgotten. Each Peer whose Pairing it ended is told as
    /// gone, so the remote brokered Subagents it owns here go with it
    /// (ADR-0095).
    #[tokio::test]
    async fn resetting_ends_every_pairing_and_leaves_no_key_until_the_next_use() {
        let fixture = Fixture::new();
        let old_key = fixture.key_in_file().await;
        let (_remote, remote_way) = hanging();
        fixture.pair(remote_way, "https://relay.example.com");
        fixture.serve();
        let admin = fixture.admin(true, false);
        let old_seed_path = fixture.seed_file_path();
        admin
            .dismiss_software_notice(IdentityNoticeDismissal {
                fingerprint: old_key.to_hex(),
                best_available: None,
            })
            .await
            .unwrap();
        admin
            .0
            .serving
            .adopt(fixture.settings.borrow().settings.serving.clone())
            .await
            .unwrap();
        let mut gone = admin.0.serving.gone_peers();
        let mut paired = admin
            .0
            .serving
            .list_peers()
            .into_iter()
            .map(|peer| peer.fingerprint)
            .collect::<Vec<_>>();
        paired.sort();

        let reset = admin.reset().await.unwrap();
        assert_eq!(reset.old_fingerprint, Some(old_key.to_hex()));
        assert_eq!(
            reset.cleared,
            IdentityCleared {
                peers_cleared: 2,
                remotes_cleared: 1,
                relay_logins_cleared: 1,
                ..IdentityCleared::default()
            }
        );
        assert_eq!(reset.status.backing, protocol::IdentityBacking::None);
        assert_eq!(
            reset.status.allow_software,
            Some(protocol::SoftwareFallbackTier::File)
        );
        assert_eq!(reset.status.dismissed_software_notice_fingerprint, None);
        assert!(!fixture.path().join("server-identity.json").exists());
        assert!(!old_seed_path.exists());
        assert_eq!(fixture.read("peers.json"), json!([]));
        assert_eq!(fixture.read(RELAYS_FILE)[0]["logged_in"], false);
        assert!(!admin.0.serving.is_serving(), "Serving waits for a key");
        let mut told = std::iter::from_fn(|| gone.try_recv().ok()).collect::<Vec<_>>();
        told.sort();
        assert_eq!(told.len(), 2, "{told:?}");
        assert_eq!(told, paired, "each Peer whose Pairing ended is told gone");

        fixture
            .hardware
            .set_probe(HardwareProbe::Unavailable(HardwareCause::NoBackend));
        fixture.store.set_available(false);
        let next = admin.0.identity.fingerprint_pin().await.unwrap();
        assert_ne!(next, old_key, "the next use makes a new key");
    }

    /// Starting again works where the key cannot be opened at all, the
    /// hardware having refused it for good.
    #[tokio::test]
    async fn resetting_lets_go_of_a_key_refused_for_good() {
        let fixture = Fixture::new();
        let key = fixture.identity().fingerprint_pin().await.unwrap();
        fixture.hardware.fail_open(Some(|| {
            HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
        }));
        let admin = fixture.admin(false, false);
        admin.0.identity.fingerprint_pin().await.unwrap_err();

        let reset = admin.reset().await.unwrap();
        assert_eq!(reset.old_fingerprint, Some(key.to_hex()));
        assert_eq!(fixture.hardware.key_count(), 0, "its key is deleted too");
        fixture.hardware.fail_open(None);
        assert_ne!(admin.0.identity.fingerprint_pin().await.unwrap(), key);
    }

    #[tokio::test]
    async fn following_a_saved_software_identity_is_passive_until_explicit_probe() {
        let fixture = Fixture::new();
        fixture.key_in_file().await;
        let probes = fixture.hardware.calls().probes;
        let admin = fixture.admin(true, true);
        admin.start();
        assert!(admin.status(false).await.unwrap().hardware_probe.is_none());
        assert_eq!(fixture.hardware.calls().probes, probes);
        admin.status(true).await.unwrap();
        // What it found is told unasked, without asking again.
        let status = admin.status(false).await.unwrap();
        assert_eq!(
            status.hardware_probe.map(|probe| probe.outcome),
            Some(HardwareProbeOutcome::Available)
        );
        assert_eq!(fixture.hardware.calls().probes, probes + 1);
    }

    /// Asking how the identity stands, with the hardware asked too, tells
    /// the Server's Clients what it answered at once, not at the next
    /// change of anything else.
    #[tokio::test]
    async fn asking_the_hardware_tells_the_servers_clients_at_once() {
        let fixture = Fixture::new();
        fixture.key_in_file().await;
        let admin = fixture.admin(true, true);
        assert!(matches!(
            admin.standing().borrow().backing,
            protocol::IdentityBacking::Software {
                hardware_available: false,
                ..
            }
        ));
        admin.status(true).await.unwrap();
        assert!(matches!(
            admin.standing().borrow().backing,
            protocol::IdentityBacking::Software {
                hardware_available: true,
                ..
            }
        ));
    }

    /// Where `SHAMAN_IDENTITY_STORE` chooses software on a build as it
    /// ships, replacing the key would make another in software, so nothing
    /// offers to move it to hardware: following the identity asks the
    /// hardware nothing, and the key is told as one hardware could not keep
    /// instead, even where the hardware, asked, says it could.
    #[tokio::test]
    async fn a_software_store_shaman_identity_store_chooses_offers_no_move_to_hardware() {
        for store in [IdentityStoreChoice::System, IdentityStoreChoice::File] {
            let mut fixture = Fixture::new();
            fixture.key_in_file().await;
            fixture.selection = Selection::Chosen {
                store,
                shipped: true,
            };
            let probes = fixture.hardware.calls().probes;
            let admin = fixture.admin(true, true);
            admin.start();
            assert_eq!(fixture.hardware.calls().probes, probes);

            let status = admin.status(true).await.unwrap();
            assert_eq!(
                status.hardware_probe.map(|probe| probe.outcome),
                Some(HardwareProbeOutcome::Available),
                "{store}: asked, the hardware still says what it could keep"
            );
            assert!(
                matches!(
                    status.backing,
                    protocol::IdentityBacking::Software {
                        hardware_available: false,
                        ..
                    }
                ),
                "{store}: {:?}",
                status.backing
            );
            assert!(matches!(
                admin.standing().borrow().backing,
                protocol::IdentityBacking::Software {
                    hardware_available: false,
                    ..
                }
            ));
        }
    }

    /// Serving asked for as the Server starts that cannot start for want of
    /// hardware says why to the Server's Clients; allowing the software the
    /// refusal names starts it at once, and the reason goes.
    #[tokio::test]
    async fn allowing_software_starts_serving_its_settings_asked_for_at_once() {
        let fixture = Fixture::new();
        fixture
            .hardware
            .set_probe(HardwareProbe::Unavailable(HardwareCause::NoBackend));
        fixture.store.set_available(false);
        fixture.serve();
        let admin = fixture.admin(true, true);
        admin.start();
        let failed = admin
            .0
            .serving
            .adopt(fixture.settings.borrow().settings.serving.clone())
            .await
            .unwrap_err();
        admin.note_startup_failure(&failed);
        let blocked = admin.standing().borrow().startup_serving_blocked.clone();
        assert!(
            matches!(
                blocked.map(|problem| problem.disposition),
                Some(IdentityProblemDisposition::FallbackEligible { .. })
            ),
            "the Server's Clients are told why"
        );

        let refused = admin
            .allow_software(protocol::SoftwareFallbackTier::File, false)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("resume serving"));
        assert!(!admin.0.serving.is_serving());
        assert!(!fixture.path().join(IDENTITY_MARKER_FILE).exists());
        assert_eq!(admin.status(false).await.unwrap().allow_software, None);
        let status = admin
            .allow_software(protocol::SoftwareFallbackTier::File, true)
            .await
            .unwrap();
        assert_eq!(
            status.allow_software,
            Some(protocol::SoftwareFallbackTier::File)
        );
        assert!(admin.0.serving.is_serving(), "Serving starts at once");
        assert!(fixture.seed_file_path().exists());
        assert_eq!(admin.standing().borrow().startup_serving_blocked, None);

        let status = admin.require_hardware().await.unwrap();
        assert_eq!(status.allow_software, None);
        assert!(
            matches!(status.backing, protocol::IdentityBacking::Software { .. }),
            "the key kept in software already stays"
        );
    }

    /// Serving asked for as the Server starts is told as blocked only for
    /// want of hardware, or of a key lost for good: a software-kept key that
    /// can be put right — its file gone, say — is no such thing, and is
    /// left to the Log; one that is not this Server's key at all is lost
    /// for good, and told.
    #[tokio::test]
    async fn only_want_of_hardware_or_a_key_lost_for_good_is_told_as_blocked_serving() {
        let fixture = Fixture::new();
        fixture.key_in_file().await;
        fs::remove_file(fixture.seed_file_path()).unwrap();
        fixture.serve();
        let admin = fixture.admin(true, true);
        let failed = admin
            .0
            .serving
            .adopt(fixture.settings.borrow().settings.serving.clone())
            .await
            .unwrap_err();
        assert!(IdentityKeyUnavailable::within(&failed).is_some());
        admin.note_startup_failure(&failed);
        assert_eq!(admin.standing().borrow().startup_serving_blocked, None);

        let fixture = Fixture::new();
        fixture.key_in_file().await;
        let another = Fixture::new();
        another.key_in_file().await;
        fs::copy(another.seed_file_path(), fixture.seed_file_path()).unwrap();
        fixture.serve();
        let admin = fixture.admin(true, true);
        let failed = admin
            .0
            .serving
            .adopt(fixture.settings.borrow().settings.serving.clone())
            .await
            .unwrap_err();
        admin.note_startup_failure(&failed);
        let blocked = admin.standing().borrow().startup_serving_blocked.clone();
        assert_eq!(
            blocked.map(|problem| (problem.disposition, problem.hardware_backend)),
            Some((IdentityProblemDisposition::ConfirmedPermanentLoss, None))
        );
    }

    /// Allowing software after the identity was started again makes no key
    /// of itself: Serving its Settings ask for waits for its next use, as
    /// starting again left it.
    #[tokio::test]
    async fn allowing_software_after_a_reset_makes_no_key_of_itself() {
        let fixture = Fixture::new();
        fixture.key_in_file().await;
        fixture.serve();
        let admin = fixture.admin(true, true);
        admin
            .0
            .serving
            .adopt(fixture.settings.borrow().settings.serving.clone())
            .await
            .unwrap();
        admin.reset().await.unwrap();
        fixture
            .hardware
            .set_probe(HardwareProbe::Unavailable(HardwareCause::NoBackend));

        admin
            .allow_software(protocol::SoftwareFallbackTier::File, false)
            .await
            .unwrap();
        assert!(!admin.0.serving.is_serving());
        assert!(
            !fixture.path().join("server-identity.json").exists(),
            "no key is made"
        );
    }

    /// The hardware refusing the key for good while it is in use is told to
    /// the Server's Clients, until the identity is started again.
    #[tokio::test]
    async fn a_key_refused_for_good_in_use_is_told_until_the_identity_starts_again() {
        let fixture = Fixture::new();
        // The key signs its certificate, and refuses from then on.
        fixture.hardware.refuse_signing_after(Some(1));
        let admin = fixture.admin(true, false);
        admin.start();
        let signer = admin.0.identity.signer().await.unwrap();
        signer.sign(b"refused").unwrap_err();
        let mut standing = admin.standing();
        let told = tokio::time::timeout(
            Duration::from_secs(10),
            standing.wait_for(|standing| standing.runtime_permanent_failure.is_some()),
        )
        .await
        .expect("the refusal is told")
        .unwrap()
        .runtime_permanent_failure
        .clone()
        .unwrap();
        assert_eq!(
            told.disposition,
            IdentityProblemDisposition::ConfirmedPermanentLoss
        );

        fixture.hardware.refuse_signing_after(None);
        admin.reset().await.unwrap();
        assert_eq!(admin.standing().borrow().runtime_permanent_failure, None);
    }

    /// A rotation over a data directory no Server runs over asks no Remote
    /// or Relay anything.
    #[tokio::test]
    async fn rotating_at_rest_asks_no_one_anything() {
        let fixture = Fixture::new();
        fixture.key_in_file().await;
        let (_remote, remote_way) = hanging();
        fixture.pair(remote_way, "https://relay.example.com");
        let rotated = fixture.admin(false, false).rotate().await.unwrap();
        assert_eq!(rotated.cleared.remote_withdrawals_attempted, 0);
        assert_eq!(rotated.cleared.relay_forgets_attempted, 0);
        assert_eq!(rotated.cleared.peers_cleared, 2);
    }

    /// Dismissing the notice for a software-backed key is told as that key's
    /// own.
    #[tokio::test]
    async fn a_notice_dismissed_is_told_for_its_key_alone() {
        let fixture = Fixture::new();
        let key = fixture.key_in_file().await;
        let admin = fixture.admin(true, true);
        admin
            .dismiss_software_notice(IdentityNoticeDismissal {
                fingerprint: key.to_hex(),
                best_available: None,
            })
            .await
            .unwrap();
        assert!(matches!(
            admin.standing().borrow().backing,
            protocol::IdentityBacking::Software {
                notice_dismissed: true,
                ..
            }
        ));
        admin
            .dismiss_software_notice(IdentityNoticeDismissal {
                fingerprint: "sha256:another".to_owned(),
                best_available: None,
            })
            .await
            .unwrap();
        assert!(matches!(
            admin.standing().borrow().backing,
            protocol::IdentityBacking::Software {
                notice_dismissed: false,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn strongest_software_tier_is_populated_only_on_fallback_eligible_release_probe() {
        // Case 1: release build, no key yet, hardware unavailable, credential store answers -> System.
        let fixture = Fixture::new();
        fixture
            .hardware
            .set_probe(HardwareProbe::Unavailable(HardwareCause::NoBackend));
        let admin = fixture.admin(true, true);
        // probe == false -> None
        let unprobed = admin.status(false).await.unwrap();
        assert_eq!(unprobed.strongest_software_tier, None);
        // probe == true -> System, without creating or mutating server-identity-policy.json.
        let probed = admin.status(true).await.unwrap();
        assert_eq!(
            probed.strongest_software_tier,
            Some(protocol::SoftwareFallbackTier::System)
        );
        assert!(
            !fixture.path().join("server-identity-policy.json").exists(),
            "probing strongest_software_tier must not write server-identity-policy.json"
        );
        assert!(
            !fixture.path().join("server-identity.json").exists(),
            "probing strongest_software_tier must not create an identity key"
        );

        // Case 2: debug / non-release build -> None even with probe == true.
        let debug_admin = fixture.admin(true, false);
        assert_eq!(
            debug_admin
                .status(true)
                .await
                .unwrap()
                .strongest_software_tier,
            None
        );

        // Case 3: hardware available -> None.
        fixture.hardware.set_probe(HardwareProbe::Available);
        assert_eq!(
            admin.status(true).await.unwrap().strongest_software_tier,
            None
        );

        // Case 4: macOS locked keychain (UnlockFirst, not FallbackEligible) -> None.
        fixture.hardware.set_probe(HardwareProbe::FixableBlock(
            HardwareCause::MacosKeychainLocked,
        ));
        assert_eq!(
            admin.status(true).await.unwrap().strongest_software_tier,
            None
        );

        // Case 5: Linux TPM EACCES (FallbackEligible) with unanswered credential store -> File.
        fixture.hardware.set_probe(HardwareProbe::FixableBlock(
            HardwareCause::LinuxTpmPermissionDenied,
        ));
        fixture.store.set_available(false);
        assert_eq!(
            admin.status(true).await.unwrap().strongest_software_tier,
            Some(protocol::SoftwareFallbackTier::File)
        );

        // Case 6: already has a key (backing != None) -> None.
        fixture.key_in_file().await;
        assert_eq!(
            admin.status(true).await.unwrap().strongest_software_tier,
            None
        );
    }

    #[tokio::test]
    async fn status_reads_pq_marker_without_probing_hardware_and_distinguishes_record_states() {
        use crate::serving::identity_marker::{IdentityMarker, StorageReference};

        let fixture = Fixture::new();
        let admin = fixture.admin(true, true);

        // Absent: zero hardware probes on status(false).
        fixture.hardware.set_probe(HardwareProbe::Transient(
            "status(false) must never probe hardware".to_owned(),
        ));
        let absent = admin.status(false).await.unwrap();
        assert_eq!(absent.record, Some(LocalIdentityRecordState::Absent));
        assert_eq!(absent.hardware_probe, None);

        // Hybrid present: actual storage + algorithm, NO software warning.
        let fp = Fingerprint::from_hex(&"ab".repeat(32)).unwrap();
        let hybrid_marker = IdentityMarker::new(
            IdentityKind::HybridMlDsa65EcdsaP256Sha512,
            fp,
            StorageReference::MacosHybrid {
                p256_enclave_item: crate::secret_store::ItemId::random(),
                p256_envelope_checksum: "00".repeat(32),
                ml_dsa_65_keychain_item: crate::secret_store::ItemId::random(),
            },
        )
        .unwrap();
        fs::write(
            fixture.path().join(IDENTITY_MARKER_FILE),
            hybrid_marker.to_json_bytes().unwrap(),
        )
        .unwrap();
        let hybrid = admin.status(false).await.unwrap();
        assert_eq!(hybrid.hardware_probe, None);
        assert_eq!(
            hybrid.record,
            Some(LocalIdentityRecordState::Present {
                kind: IdentityKindId::HybridMlDsa65EcdsaP256Sha512,
                storage: "Split between the Secure Enclave and login keychain".to_owned(),
                algorithm: "P-256 with ML-DSA-65".to_owned(),
                fingerprint: fp.to_hex(),
                software_warning: None,
            })
        );

        // Software alone on release build: gets persistent software warning.
        let sw_marker = IdentityMarker::new(
            IdentityKind::SoftwareMlDsa87,
            fp,
            StorageReference::SoftwareFile {
                file_name: "server-identity.seed".to_owned(),
            },
        )
        .unwrap();
        fs::write(
            fixture.path().join(IDENTITY_MARKER_FILE),
            sw_marker.to_json_bytes().unwrap(),
        )
        .unwrap();
        let sw = admin.status(false).await.unwrap();
        assert_eq!(sw.hardware_probe, None);
        match sw.record.unwrap() {
            LocalIdentityRecordState::Present {
                storage,
                algorithm,
                software_warning,
                ..
            } => {
                assert_eq!(storage, "In an owner-only file alone");
                assert_eq!(algorithm, "ML-DSA-87");
                let warning = software_warning.expect("software alone warns on release build");
                assert!(warning.contains("backups"));
            }
            other => panic!("expected software Present, got {other:?}"),
        }

        // An uncertain read cannot authorize replacement.
        let path = fixture.path().join(IDENTITY_MARKER_FILE);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(matches!(
            admin.status(false).await.unwrap().record,
            Some(LocalIdentityRecordState::Unreadable { .. })
        ));
        fs::remove_dir(&path).unwrap();

        // Confirmed corruption requires explicit replacement.
        fs::write(path, b"{corrupt json").unwrap();
        let unreadable = admin.status(false).await.unwrap();
        assert!(matches!(
            unreadable.record,
            Some(LocalIdentityRecordState::Unusable { .. })
        ));

        // Unsupported future marker: exact unknown identity message.
        fs::write(
            fixture.path().join(IDENTITY_MARKER_FILE),
            br#"{"format":99,"strategy":"future","algorithm":"future","fingerprint":""}"#,
        )
        .unwrap();
        let unsupported = admin.status(false).await.unwrap();
        assert_eq!(
            unsupported.record,
            Some(LocalIdentityRecordState::Unsupported {
                fingerprint: None,
                message: UNKNOWN_IDENTITY_MESSAGE.to_owned(),
            })
        );
    }

    #[tokio::test]
    async fn per_upgrade_dismissal_persists_across_restarts_and_allows_stronger_upgrades() {
        let fixture = Fixture::new();
        let fp = Fingerprint::from_hex(&"cd".repeat(32)).unwrap();
        let admin = fixture.admin(true, true);

        admin
            .dismiss_software_notice(IdentityNoticeDismissal {
                fingerprint: fp.to_hex(),
                best_available: Some(IdentityKindId::HybridMlDsa65EcdsaP256Sha512),
            })
            .await
            .unwrap();

        // Simulate restart: read policy fresh from disk.
        let policy = PqIdentityPolicy::read(fixture.path()).unwrap();
        assert!(policy.is_upgrade_dismissed(&fp, IdentityKind::HybridMlDsa65EcdsaP256Sha512));
        assert!(
            !policy.is_upgrade_dismissed(&fp, IdentityKind::HardwareMlDsa87),
            "dismissing hybrid must still allow a later stronger hardware ML-DSA-87 offer"
        );
    }

    #[tokio::test]
    async fn refresh_preserves_pq_markers_and_ranks_strongest_pq_upgrade_without_mistagging_legacy()
    {
        use crate::serving::{
            identity_custody::ProbeWaitStage,
            identity_marker::{IdentityMarker, StorageReference},
            identity_selection::{CapabilityProbeResult, PlatformStorageNames, ProbedCapabilities},
        };

        let fixture = Fixture::new();
        let admin = fixture.admin(true, true);

        // 1. Post-cutover file-backed identity is SoftwareMlDsa87 and emits a
        //    voluntary PQ upgrade offer when hardware ML-DSA-87 probes available.
        fixture.key_in_file().await;
        fixture.hardware.set_probe(HardwareProbe::Available);
        let software = admin.status(true).await.unwrap();
        match software.record.as_ref().unwrap() {
            LocalIdentityRecordState::Present {
                kind, algorithm, ..
            } => {
                assert_eq!(*kind, IdentityKindId::SoftwareMlDsa87);
                assert_eq!(algorithm, "ML-DSA-87");
            }
            other => panic!("expected SoftwareMlDsa87 Present, got {other:?}"),
        }
        assert!(
            software.upgrade_offer.is_some(),
            "software ML-DSA-87 key emits a PQ upgrade offer when hardware probes available"
        );

        // 2. Write a PQ SoftwareMlDsa87 marker and verify refresh() pushes Present (not Unreadable)
        //    and ranks Hybrid < HardwareMlDsa65 < HardwareMlDsa87 from actual PQ probe reports.
        let fp = Fingerprint::from_hex(&"ef".repeat(32)).unwrap();
        let sw_marker = IdentityMarker::new(
            IdentityKind::SoftwareMlDsa87,
            fp,
            StorageReference::SoftwareFile {
                file_name: "server-identity.seed".to_owned(),
            },
        )
        .unwrap();
        fs::write(
            fixture.path().join(IDENTITY_MARKER_FILE),
            sw_marker.to_json_bytes().unwrap(),
        )
        .unwrap();

        let make_report = |capabilities: ProbedCapabilities| ProbeReport {
            capabilities,
            elapsed: Duration::from_millis(5),
            wait_stage: ProbeWaitStage::Normal,
            timed_out: false,
            cancelled: false,
            checklist: Vec::new(),
            folded_summary: String::new(),
        };

        // Only Hybrid available -> offers Hybrid.
        let mut caps_hybrid = ProbedCapabilities {
            platform: PlatformStorageNames::default(),
            ..Default::default()
        };
        caps_hybrid.hybrid = Some(CapabilityProbeResult::Available {
            storage_label: "the TPM and Windows credential store".to_owned(),
        });
        admin.record_pq_probe_report(&fp.to_hex(), &make_report(caps_hybrid));
        let standing = admin.standing().borrow().clone();
        assert!(matches!(
            standing.record,
            Some(LocalIdentityRecordState::Present {
                kind: IdentityKindId::SoftwareMlDsa87,
                ..
            })
        ));
        let offer = standing
            .upgrade_offer
            .expect("hybrid offer should be pushed by refresh()");
        assert_eq!(
            offer.best_available,
            IdentityKindId::HybridMlDsa65EcdsaP256Sha512
        );
        assert!(offer.target_label.contains("P-256 with ML-DSA-65"));
        assert!(offer.cli_command.contains("--identity hybrid"));
        assert!(!offer.dismissed);

        // Hardware ML-DSA-65 + Hybrid available -> offers HardwareMlDsa65.
        let mut caps_65 = ProbedCapabilities {
            platform: PlatformStorageNames::default(),
            ..Default::default()
        };
        caps_65.hardware_65 = Some(CapabilityProbeResult::Available {
            storage_label: "the Secure Enclave".to_owned(),
        });
        caps_65.hybrid = Some(CapabilityProbeResult::Available {
            storage_label: "the Secure Enclave and login keychain".to_owned(),
        });
        admin.record_pq_probe_report(&fp.to_hex(), &make_report(caps_65));
        let offer_65 = admin
            .standing()
            .borrow()
            .upgrade_offer
            .clone()
            .expect("ML-DSA-65 offer");
        assert_eq!(offer_65.best_available, IdentityKindId::HardwareMlDsa65);
        assert!(offer_65.target_label.contains("ML-DSA-65"));

        // Hardware ML-DSA-87 + ML-DSA-65 available -> offers HardwareMlDsa87.
        let mut caps_87 = ProbedCapabilities {
            platform: PlatformStorageNames::default(),
            ..Default::default()
        };
        caps_87.hardware_87 = Some(CapabilityProbeResult::Available {
            storage_label: "the Secure Enclave".to_owned(),
        });
        caps_87.hardware_65 = Some(CapabilityProbeResult::Available {
            storage_label: "the Secure Enclave".to_owned(),
        });
        admin.record_pq_probe_report(&fp.to_hex(), &make_report(caps_87));
        let offer_87 = admin
            .standing()
            .borrow()
            .upgrade_offer
            .clone()
            .expect("ML-DSA-87 offer");
        assert_eq!(offer_87.best_available, IdentityKindId::HardwareMlDsa87);
        assert!(offer_87.target_label.contains("ML-DSA-87"));

        // Dismiss ML-DSA-87 -> standing refreshes with dismissed == true.
        admin
            .dismiss_software_notice(IdentityNoticeDismissal {
                fingerprint: fp.to_hex(),
                best_available: Some(IdentityKindId::HardwareMlDsa87),
            })
            .await
            .unwrap();
        assert!(
            admin
                .standing()
                .borrow()
                .upgrade_offer
                .as_ref()
                .unwrap()
                .dismissed
        );

        // Unsupported future PQ marker -> refresh() pushes Unsupported (NOT Unreadable).
        fs::write(
            fixture.path().join(IDENTITY_MARKER_FILE),
            br#"{"format":99,"strategy":"future","algorithm":"future","fingerprint":""}"#,
        )
        .unwrap();
        admin.refresh();
        assert_eq!(
            admin.standing().borrow().record,
            Some(LocalIdentityRecordState::Unsupported {
                fingerprint: None,
                message: UNKNOWN_IDENTITY_MESSAGE.to_owned(),
            })
        );
    }

    #[tokio::test]
    async fn allow_and_revoke_software_stay_consistent_and_refresh_standing() {
        let fixture = Fixture::new();
        let admin = fixture.admin(true, true);

        let allowed = admin
            .allow_software(protocol::SoftwareFallbackTier::System, false)
            .await
            .unwrap();
        assert_eq!(
            allowed.software_consent,
            Some(SoftwareTierConsentStatus {
                system: true,
                file: false,
            })
        );
        assert_eq!(
            admin.standing().borrow().software_consent,
            Some(SoftwareTierConsentStatus {
                system: true,
                file: false,
            })
        );
        assert_eq!(
            allowed.allow_software,
            Some(protocol::SoftwareFallbackTier::System)
        );

        let revoked = admin
            .revoke_software(protocol::SoftwareFallbackTier::System)
            .await
            .unwrap();
        assert_eq!(
            revoked.software_consent,
            Some(SoftwareTierConsentStatus {
                system: false,
                file: false,
            })
        );
        assert_eq!(
            admin.standing().borrow().software_consent,
            Some(SoftwareTierConsentStatus {
                system: false,
                file: false,
            })
        );
        assert_eq!(revoked.allow_software, None);
    }

    #[tokio::test]
    async fn at_rest_legacy_migration_retires_peer_owned_subagents_in_shaman_db() {
        use crate::{
            ansi::NormalizedText,
            protocol::{
                AgentSelection, ExecutionDirectory, ProviderId, RemoteParent, SessionId,
                SessionTimestamp, SpawnerForgeReach, Workspace,
            },
            sessions::{BrokeredLocation, PeerSpawn, SessionStore},
            storage::{RemoteSubagentRow, StorageRepository, StorageWriter},
        };

        let state_dir = tempfile::tempdir().unwrap();
        let data_base_dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let canonical_ws = crate::paths::canonical(ws.path()).unwrap();
        let config = crate::RuntimeConfig::new(state_dir.path(), "offline-migration-db")
            .unwrap()
            .with_data_dir(data_base_dir.path());
        let channel_data_dir = config.data_dir();
        std::fs::create_dir_all(channel_data_dir).unwrap();

        let old_peer_fp = "11".repeat(32);
        let peer_subagent_id = SessionId::new();
        let remote_subagent_id = SessionId::new();

        // Populate shaman.db with both a peer-owned subagent AND an unsettled
        // remote delegation row BEFORE offline migration.
        let repo = StorageRepository::open(channel_data_dir).await.unwrap();
        let (writer, storage) = StorageWriter::spawn(repo.clone());
        let store = SessionStore::new_with_cache_declarations(
            repo.load_sessions().await.unwrap(),
            storage,
            Vec::new(),
            Default::default(),
            None,
        );
        store
            .spawn_peer_owned_subagent(
                PeerSpawn {
                    session_id: peer_subagent_id,
                    remote_parent: RemoteParent {
                        peer_fingerprint: old_peer_fp.clone(),
                        peer_name: "laptop".to_owned(),
                        parent_session_id: SessionId::new(),
                        root_session_id: SessionId::new(),
                        delegator_name: Some("delegator".to_owned()),
                        subagent_name: Some("worker".to_owned()),
                        ancestor_depth: 1,
                        origin_max_depth: 4,
                        origin_max_concurrent: 16,
                        forge: Box::new(SpawnerForgeReach::default()),
                    },
                    selection: AgentSelection {
                        provider: ProviderId::new("claude"),
                        model: crate::protocol::ModelId::new("sonnet"),
                        options: Default::default(),
                    },
                    name: "worker".to_owned(),
                    description: "peer-owned work".to_owned(),
                    location: BrokeredLocation {
                        execution_directory: ExecutionDirectory {
                            path: canonical_ws.clone(),
                        },
                        workspace: Workspace::directory(canonical_ws),
                        checkout: None,
                    },
                    spawner_posture: None,
                },
                NormalizedText {
                    content: "do peer work".to_owned(),
                    truncated: false,
                },
            )
            .unwrap();
        writer.shutdown().await.unwrap();
        repo.record_remote_subagent(RemoteSubagentRow {
            session_id: remote_subagent_id,
            parent_session_id: SessionId::new(),
            remote_name: "studio".to_owned(),
            fingerprint: old_peer_fp.clone(),
            spawn_order: 1,
            cached_meta_json: "{}".to_owned(),
            last_seq: 1,
            pending_delete: false,
            pending_stop: false,
            created_at: SessionTimestamp(1_000),
        })
        .await
        .unwrap();
        assert_eq!(repo.load_sessions().await.unwrap().readable.len(), 1);
        assert_eq!(repo.remote_subagents().await.unwrap().len(), 1);

        // Seed pre-cutover legacy P-256 identity + peers.json in the channel's data_dir.
        let legacy_pk8 = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
            .unwrap()
            .serialize_der();
        std::fs::write(channel_data_dir.join("server-identity.pk8"), legacy_pk8).unwrap();
        std::fs::write(
            channel_data_dir.join("peers.json"),
            serde_json::json!([{"id": old_peer_fp, "public_key": [1, 2, 3]}]).to_string(),
        )
        .unwrap();

        // Offline IdentityAdmin::at_rest must retire files, peer-owned
        // subagents, AND remote delegation records in shaman.db so nothing
        // leaks when the Server starts later.
        let _admin = IdentityAdmin::at_rest(&config).await.unwrap();
        assert!(!channel_data_dir.join("server-identity.pk8").exists());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(channel_data_dir.join("peers.json")).unwrap()
            )
            .unwrap(),
            serde_json::json!([])
        );
        let remaining = repo.load_sessions().await.unwrap();
        assert!(
            remaining.readable.is_empty(),
            "peer-owned subagent must be retired from shaman.db during offline migration, found {} sessions",
            remaining.readable.len()
        );
        assert!(
            repo.remote_subagents().await.unwrap().is_empty(),
            "unsettled remote delegation rows must be forgotten from shaman.db during offline migration"
        );
    }

    #[tokio::test]
    async fn accepted_creation_finishes_after_the_client_disconnects() {
        let fixture = Fixture::new();
        let admin = fixture.admin(true, true);
        let mut standing = admin.standing();
        let changing = admin.0.changing.lock().await;
        let reply = admin.begin_ensure(Some(StrategyControl::Hardware), None, Some(false));
        drop(reply);
        drop(changing);
        let installed = tokio::time::timeout(
            Duration::from_secs(2),
            standing
                .wait_for(|s| matches!(s.record, Some(LocalIdentityRecordState::Present { .. }))),
        )
        .await
        .unwrap()
        .unwrap()
        .record
        .clone();
        assert_eq!(admin.status(false).await.unwrap().record, installed);
        assert!(!admin.0.serving.is_serving());
    }

    #[tokio::test]
    async fn concurrent_software_choice_cannot_change_hardware_winner_or_grant_consent() {
        let fixture = Fixture::new();
        let admin = fixture.admin(true, true);
        let (hardware, software) = tokio::join!(biased;
            admin.ensure_identity(Some(StrategyControl::Hardware), None, Some(false)),
            admin.ensure_identity(Some(StrategyControl::Software), Some(SoftwareStoreControl::File), Some(false))
        );
        let (winner, late) = (hardware.unwrap(), software.unwrap());
        assert!(winner.created);
        assert!(!late.created);
        assert_eq!(winner.status.record, late.status.record);
        assert!(matches!(
            late.status.record,
            Some(LocalIdentityRecordState::Present {
                kind: IdentityKindId::HardwareMlDsa87,
                ..
            })
        ));
        assert!(!late.status.software_consent.is_some_and(|c| c.file));
        assert!(
            fixture.read(IDENTITY_MARKER_FILE)["storage"]
                .get("file_name")
                .is_none()
        );
    }

    #[tokio::test]
    async fn first_use_rechecks_serving_and_only_one_concurrent_choice_installs() {
        let fixture = Fixture::new();
        let admin = fixture.admin(true, true);
        assert!(admin.ensure_identity(None, None, Some(true)).await.is_err());
        assert!(matches!(
            admin.status(false).await.unwrap().record,
            Some(LocalIdentityRecordState::Absent)
        ));
        let create = || admin.ensure_identity(Some(StrategyControl::Hardware), None, Some(false));
        let (left, right) = tokio::join!(create(), create());
        let (left, right) = (left.unwrap(), right.unwrap());
        assert_ne!(left.created, right.created);
        assert_eq!(left.status.record, right.status.record);
    }

    #[tokio::test]
    async fn rotate_and_ensure_with_explicit_strategy_create_exact_target_warn_and_preserve_software_consent()
     {
        let fixture = Fixture::new();
        // Configure FakePqBackend with HardwareMlDsa87, Hybrid, and System all available.
        fixture
            .hardware
            .set_hybrid_probe(Some(CapabilityProbeResult::Available {
                storage_label: "the Secure Enclave and login keychain".to_owned(),
            }));
        let admin = fixture.admin(false, true);

        // 1. First-use ensure with `--identity hybrid` on a hardware-capable machine
        //    actually creates a Hybrid identity and emits a weaker-choice warning.
        let ensured = admin
            .ensure_identity(Some(StrategyControl::Hybrid), None, None)
            .await
            .unwrap();
        assert!(ensured.created);
        assert!(
            ensured
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("--identity hybrid")),
            "expected weaker-choice warning for --identity hybrid, got {:?}",
            ensured.warning
        );
        let hybrid_fp = match ensured.status.record {
            Some(LocalIdentityRecordState::Present {
                kind, fingerprint, ..
            }) => {
                assert_eq!(kind, IdentityKindId::HybridMlDsa65EcdsaP256Sha512);
                fingerprint
            }
            other => panic!("expected Present hybrid identity, got {other:?}"),
        };

        // 2. Subsequent ensure_identity with a different strategy leaves existing identity intact.
        let untouched = admin
            .ensure_identity(
                Some(StrategyControl::Software),
                Some(SoftwareStoreControl::File),
                None,
            )
            .await
            .unwrap();
        assert!(!untouched.created);
        assert_eq!(untouched.warning, None);
        assert_eq!(
            untouched
                .status
                .record
                .as_ref()
                .and_then(LocalIdentityRecordState::fingerprint),
            Some(hybrid_fp.as_str())
        );

        // 3. Rotating with `--identity software` + `SHAMAN_IDENTITY_STORE=file`
        //    actually rotates to SoftwareMlDsa87 in file, emits warning, grants
        //    file consent, and MUST NOT revoke that software consent.
        let rotated_sw = admin
            .rotate_with_strategy(
                Some(StrategyControl::Software),
                Some(SoftwareStoreControl::File),
            )
            .await
            .unwrap();
        assert!(
            rotated_sw
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("--identity software")),
            "expected weaker-choice warning for --identity software, got {:?}",
            rotated_sw.warning
        );
        match &rotated_sw.status.record {
            Some(LocalIdentityRecordState::Present {
                kind,
                storage,
                software_warning,
                ..
            }) => {
                assert_eq!(*kind, IdentityKindId::SoftwareMlDsa87);
                assert!(storage.to_ascii_lowercase().contains("file"), "{storage}");
                assert!(software_warning.is_some());
            }
            other => panic!("expected Present software identity, got {other:?}"),
        }
        assert_eq!(
            rotated_sw.status.software_consent,
            Some(SoftwareTierConsentStatus {
                system: false,
                file: true,
            }),
            "rotating to software must keep software consent intact"
        );

        // 4. Rotating back to `--identity hardware` installs hardware ML-DSA-87
        //    and DOES revoke software consent.
        let rotated_hw = admin
            .rotate_with_strategy(Some(StrategyControl::Hardware), None)
            .await
            .unwrap();
        assert_eq!(rotated_hw.warning, None);
        match &rotated_hw.status.record {
            Some(LocalIdentityRecordState::Present { kind, .. }) => {
                assert_eq!(*kind, IdentityKindId::HardwareMlDsa87);
            }
            other => panic!("expected Present hardware identity, got {other:?}"),
        }
        assert_eq!(
            rotated_hw.status.software_consent,
            Some(SoftwareTierConsentStatus {
                system: false,
                file: false,
            }),
            "rotating to hardware must revoke software consent"
        );
    }

    /// A machine with no hardware to keep a key in is told so, and what can be
    /// done about it there; only a build that never looks for hardware blames
    /// itself. Asking either writes nothing.
    #[tokio::test]
    async fn status_probe_tells_a_machine_without_hardware_from_a_build_without_a_backend() {
        let unsupported = |reason| CapabilityProbeResult::ConfirmedUnsupported {
            reason,
            detail: "nothing answers".to_owned(),
            remedy: None,
        };
        for (reason, cause) in [
            (
                UnsupportedReason::NoHardware,
                HardwareCause::NoHardware("nothing answers".to_owned()),
            ),
            (UnsupportedReason::NoBackend, HardwareCause::NoBackend),
        ] {
            let fixture = Fixture::new();
            fixture
                .hardware
                .set_probe(HardwareProbe::Unavailable(cause.clone()));
            fixture.hardware.set_hybrid_probe(Some(unsupported(reason)));
            let probe = fixture
                .admin(false, true)
                .status(true)
                .await
                .unwrap()
                .hardware_probe
                .unwrap();
            assert_eq!(probe.outcome, HardwareProbeOutcome::Unavailable);
            assert_eq!(probe.cause, Some(cause.told()));
            assert_eq!(probe.remediation.as_deref(), Some(cause.remediation()));
            assert!(!fixture.path().join("server-identity-policy.json").exists());
        }
    }

    #[tokio::test]
    async fn status_probe_reports_exact_pq_capabilities_for_ml_dsa_65_and_hybrid() {
        // Hardware ML-DSA-65 only (ML-DSA-87 unsupported).
        let fixture65 = Fixture::new();
        fixture65
            .hardware
            .set_probe(HardwareProbe::Unavailable(HardwareCause::NoHardware(
                "no ML-DSA-87 in hardware".to_owned(),
            )));
        fixture65
            .hardware
            .set_hardware_65_probe(Some(CapabilityProbeResult::Available {
                storage_label: "the TPM 2.0".to_owned(),
            }));
        let admin65 = fixture65.admin(false, true);
        let status65 = admin65.status(true).await.unwrap();
        assert!(
            matches!(
                status65.pq_probe,
                Some(PqCapabilityProbeStatus::HardwareMlDsa65 { .. })
            ),
            "expected HardwareMlDsa65 pq_probe, got {:?}",
            status65.pq_probe
        );

        // Hybrid strongest (ML-DSA-87 and ML-DSA-65 unsupported) + system software store available.
        let fixture_hybrid = Fixture::new();
        fixture_hybrid
            .hardware
            .set_probe(HardwareProbe::Unavailable(HardwareCause::NoHardware(
                "no ML-DSA-87 in hardware".to_owned(),
            )));
        fixture_hybrid
            .hardware
            .set_hybrid_probe(Some(CapabilityProbeResult::Available {
                storage_label: "the TPM and Windows credential store".to_owned(),
            }));
        let admin_hybrid = fixture_hybrid.admin(false, true);
        let status_hybrid = admin_hybrid.status(true).await.unwrap();
        match status_hybrid.pq_probe {
            Some(PqCapabilityProbeStatus::HybridChoice {
                software_tier,
                software_storage_label,
                ..
            }) => {
                assert_eq!(software_tier, Some(protocol::SoftwareFallbackTier::System));
                assert!(software_storage_label.is_some());
            }
            other => panic!("expected HybridChoice pq_probe, got {other:?}"),
        }
    }
}

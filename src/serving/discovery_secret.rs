//! Serving-side private LAN discovery secret store, durable stop-and-invalidate
//! rotation lifecycle, and fail-closed recovery (ADR-0120, #1173).
//!
//! Each serving identity keeps at most one random 32-byte [`DiscoverySecret`]
//! in `data_dir/serving-discovery-secret.json` (owner-only permissions,
//! completely independent from any redeemed Remote's discovery secrets).
//!
//! Rotation ordering on single removal, bulk removal, accepted withdrawal, or
//! identity replacement:
//! 1. Stop publication in memory immediately (`Suppressed`, incrementing
//!    generation so late publish callbacks from earlier generations are fenced).
//! 2. Durably write `Invalidated` to `serving-discovery-secret.json` BEFORE
//!    re-advertising (and before mutating `peers.json`), wiping the old secret
//!    from disk.
//! 3. Persist the membership change (`peers.json`).
//! 4. Only after both durable invalidation and membership persistence succeed,
//!    generate and durably persist a fresh 32-byte replacement secret bound to
//!    the remaining enrolled peer pins, then notify remaining peers and
//!    advertisers.
//!
//! Any disk write failure, corrupt file, identity mismatch, interrupted
//! identity replacement under the old identity, or missing authorized peer in
//! an `Active` file fails closed (`Suppressed`) without ever preventing peer
//! removal. Restarting from a valid durable `Invalidated` file written during
//! peer removal or withdrawal safely mints a fresh secret bound only to the
//! surviving peers in `peers.json`.

use std::{
    collections::BTreeSet,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use shaman_identity::Fingerprint;
use shaman_pairing::{
    DiscoveryFileWriter, default_discovery_file_writer,
    discovery::{DiscoverySecret, secret_base64url},
};
use shaman_private_files::protect_current_user_file;
use tokio::sync::watch;

/// Private file holding this Serving Server's own LAN discovery secret state.
pub(crate) const SERVING_DISCOVERY_SECRET_FILE: &str = "serving-discovery-secret.json";

const SERVING_DISCOVERY_SCHEMA_VERSION: u32 = 1;

/// Injectable 32-byte secret generator for deterministic and RNG-failure tests.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) type ServingSecretGenerator = Arc<dyn Fn() -> Result<DiscoverySecret> + Send + Sync>;

fn default_secret_generator() -> ServingSecretGenerator {
    Arc::new(|| DiscoverySecret::generate().context("generate serving discovery secret"))
}

/// Why a serving discovery secret was durably invalidated.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InvalidationReason {
    PeerRemoved,
    BulkRemoval,
    PeerWithdrawn,
    IdentityReplacement,
}

/// Why serving LAN discovery publication is currently suppressed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SuppressionReason {
    /// This server has no serving identity yet.
    Uninitialized,
    /// Rotation is actively in progress (publication stopped before disk change).
    Rotating(InvalidationReason),
    /// Previous secret was durably invalidated and not yet cleanly replaced.
    Invalidated(InvalidationReason),
    /// Disk write failed, file was corrupt/unreadable, serving identity
    /// changed unexpectedly, or an authorized peer disappeared on disk.
    UnsafeState,
}

/// Live publication view watched by LAN discovery advertisers (#1174).
#[derive(Clone, Eq, PartialEq)]
pub(crate) enum ServingDiscoveryPublication {
    /// Advertisers MUST withdraw any live announcement and publish nothing.
    Suppressed {
        generation: u64,
        reason: SuppressionReason,
    },
    /// Safe to advertise under `(serving_pin, secret)` when the network
    /// listener is open, `serving.discovery` is enabled, and at least one peer
    /// is enrolled.
    Ready {
        serving_pin: Fingerprint,
        generation: u64,
        secret: DiscoverySecret,
    },
}

impl ServingDiscoveryPublication {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn generation(&self) -> u64 {
        match self {
            Self::Suppressed { generation, .. } | Self::Ready { generation, .. } => *generation,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn is_suppressed(&self) -> bool {
        matches!(self, Self::Suppressed { .. })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn secret(&self) -> Option<&DiscoverySecret> {
        match self {
            Self::Ready { secret, .. } => Some(secret),
            Self::Suppressed { .. } => None,
        }
    }
}

impl fmt::Debug for ServingDiscoveryPublication {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Suppressed { generation, reason } => f
                .debug_struct("ServingDiscoveryPublication::Suppressed")
                .field("generation", generation)
                .field("reason", reason)
                .finish(),
            Self::Ready {
                serving_pin,
                generation,
                ..
            } => f
                .debug_struct("ServingDiscoveryPublication::Ready")
                .field("serving_pin", serving_pin)
                .field("generation", generation)
                .field("secret", &"[redacted]")
                .finish(),
        }
    }
}

/// Token handed from [`ServingDiscoveryStore::begin_membership_removal`] to
/// [`ServingDiscoveryStore::finish_membership_removal`].
pub(crate) struct RemovalRotationGuard {
    generation: u64,
    reason: InvalidationReason,
    invalidation_durable: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersistedServingDiscoveryFile {
    version: u32,
    state: PersistedServingDiscoveryState,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PersistedServingDiscoveryState {
    Active {
        #[serde(with = "shaman_relay_protocol::v2::fingerprint_hex")]
        serving_pin: Fingerprint,
        generation: u64,
        #[serde(with = "secret_base64url")]
        secret: DiscoverySecret,
        /// Sorted lowercase hex fingerprints of every enrolled peer ever
        /// authorized under this secret. If any pin disappears from
        /// `peers.json` without a completed rotation, startup detects it and
        /// fails closed.
        authorized_pins: Vec<String>,
    },
    Invalidated {
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "shaman_relay_protocol::v2::fingerprint_hex_opt"
        )]
        serving_pin: Option<Fingerprint>,
        generation: u64,
        reason: InvalidationReason,
    },
}

/// Durably invalidates `data_dir/serving-discovery-secret.json` for identity
/// replacement using `write_file` (called by `pq_replacement` before clearing
/// `peers.json` and before modifying the identity marker).
///
/// Returns `Ok(true)` if an existing discovery secret file was invalidated,
/// `Ok(false)` if no file existed.
pub(crate) fn invalidate_serving_discovery_file(
    data_dir: &Path,
    serving_pin: Option<Fingerprint>,
    write_file: &dyn Fn(&Path, &[u8]) -> Result<()>,
) -> Result<bool> {
    let path = data_dir.join(SERVING_DISCOVERY_SECRET_FILE);
    let raw = match fs::read(&path) {
        Ok(bytes) => {
            protect_current_user_file(&path)?;
            bytes
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    let (prev_gen, prev_pin) = match serde_json::from_slice::<PersistedServingDiscoveryFile>(&raw) {
        Ok(file) => match file.state {
            PersistedServingDiscoveryState::Active {
                serving_pin,
                generation,
                ..
            } => (generation, Some(serving_pin)),
            PersistedServingDiscoveryState::Invalidated {
                serving_pin,
                generation,
                ..
            } => (generation, serving_pin),
        },
        Err(_) => (0, None),
    };
    let invalidated = PersistedServingDiscoveryFile {
        version: SERVING_DISCOVERY_SCHEMA_VERSION,
        state: PersistedServingDiscoveryState::Invalidated {
            serving_pin: serving_pin.or(prev_pin),
            generation: prev_gen.saturating_add(1),
            reason: InvalidationReason::IdentityReplacement,
        },
    };
    let mut encoded = serde_json::to_vec_pretty(&invalidated)
        .with_context(|| format!("encode {}", path.display()))?;
    encoded.push(b'\n');
    write_file(&path, &encoded).with_context(|| format!("invalidate {}", path.display()))?;
    Ok(true)
}

enum InnerState {
    Uninitialized {
        generation: u64,
    },
    Active {
        serving_pin: Fingerprint,
        generation: u64,
        secret: DiscoverySecret,
        authorized_pins: BTreeSet<Fingerprint>,
    },
    Suppressed {
        serving_pin: Option<Fingerprint>,
        generation: u64,
        reason: SuppressionReason,
    },
}

impl InnerState {
    fn generation(&self) -> u64 {
        match self {
            Self::Uninitialized { generation }
            | Self::Active { generation, .. }
            | Self::Suppressed { generation, .. } => *generation,
        }
    }

    fn publication(&self) -> ServingDiscoveryPublication {
        match self {
            Self::Uninitialized { generation } => ServingDiscoveryPublication::Suppressed {
                generation: *generation,
                reason: SuppressionReason::Uninitialized,
            },
            Self::Active {
                serving_pin,
                generation,
                secret,
                ..
            } => ServingDiscoveryPublication::Ready {
                serving_pin: *serving_pin,
                generation: *generation,
                secret: secret.clone(),
            },
            Self::Suppressed {
                generation, reason, ..
            } => ServingDiscoveryPublication::Suppressed {
                generation: *generation,
                reason: *reason,
            },
        }
    }
}

struct StoreInner {
    path: PathBuf,
    write_file: DiscoveryFileWriter,
    secret_generator: ServingSecretGenerator,
    state: InnerState,
}

/// Thread-safe serving LAN discovery secret store owned by [`super::ServingController`]
/// and staged PQ serving cores.
#[derive(Clone)]
pub(crate) struct ServingDiscoveryStore {
    inner: Arc<StdMutex<StoreInner>>,
    publication: Arc<watch::Sender<ServingDiscoveryPublication>>,
    updates: Arc<watch::Sender<u64>>,
}

impl fmt::Debug for ServingDiscoveryStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let publication = self.publication();
        f.debug_struct("ServingDiscoveryStore")
            .field("publication", &publication)
            .finish()
    }
}

impl ServingDiscoveryStore {
    /// Loads existing serving discovery state from `data_dir`, recovers from a
    /// valid durable `Invalidated` removal/withdrawal marker by minting a fresh
    /// secret for the surviving enrolled peers, or generates one fresh 32-byte
    /// secret for `current_serving_pin` when starting cleanly.
    ///
    /// Never fails server startup: any corrupt file, interrupted identity
    /// replacement under the same identity, identity mismatch, missing
    /// authorized peer in an `Active` file, or write error transitions to
    /// fail-closed `Suppressed` state.
    pub(crate) fn load_or_init(
        data_dir: &Path,
        current_serving_pin: Option<Fingerprint>,
        current_enrolled_pins: &[Fingerprint],
    ) -> Self {
        Self::load_or_init_with_hooks(
            data_dir,
            current_serving_pin,
            current_enrolled_pins,
            default_discovery_file_writer(),
            default_secret_generator(),
        )
    }

    pub(crate) fn load_or_init_with_hooks(
        data_dir: &Path,
        current_serving_pin: Option<Fingerprint>,
        current_enrolled_pins: &[Fingerprint],
        write_file: DiscoveryFileWriter,
        secret_generator: ServingSecretGenerator,
    ) -> Self {
        let path = data_dir.join(SERVING_DISCOVERY_SECRET_FILE);
        let initial_state = load_initial_state(
            &path,
            current_serving_pin,
            current_enrolled_pins,
            &write_file,
            &secret_generator,
        );
        let initial_pub = initial_state.publication();
        Self {
            inner: Arc::new(StdMutex::new(StoreInner {
                path,
                write_file,
                secret_generator,
                state: initial_state,
            })),
            publication: Arc::new(watch::channel(initial_pub).0),
            updates: Arc::new(watch::channel(0).0),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_hooks(
        &self,
        write_file: DiscoveryFileWriter,
        secret_generator: Option<ServingSecretGenerator>,
    ) {
        let mut inner = self
            .inner
            .lock()
            .expect("serving discovery secret lock is not poisoned");
        inner.write_file = write_file;
        if let Some(generator) = secret_generator {
            inner.secret_generator = generator;
        }
    }

    /// Current publication view (either `Ready` or `Suppressed`).
    pub(crate) fn publication(&self) -> ServingDiscoveryPublication {
        self.publication.borrow().clone()
    }

    /// Watches publication transitions (`Ready` <-> `Suppressed`) so
    /// advertisers withdraw immediately on rotation/invalidation.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn subscribe_publication(&self) -> watch::Receiver<ServingDiscoveryPublication> {
        self.publication.subscribe()
    }

    /// Watches discovery secret changes that require sending fresh
    /// authenticated updates to enrolled peers.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn subscribe_updates(&self) -> watch::Receiver<u64> {
        self.updates.subscribe()
    }

    /// Fences late advertisement/publish attempts: returns `true` ONLY if
    /// `has_enrolled_peers` is true AND this store is still `Active` at the
    /// exact `generation`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn can_publish(&self, generation: u64, has_enrolled_peers: bool) -> bool {
        if !has_enrolled_peers {
            return false;
        }
        let inner = self
            .inner
            .lock()
            .expect("serving discovery secret lock is not poisoned");
        matches!(
            inner.state,
            InnerState::Active {
                generation: current,
                ..
            } if current == generation
        )
    }

    /// Returns the current `(generation, DiscoverySecret)` for an enrolled
    /// peer (including paused peers), ensuring `peer_pin` is durably recorded
    /// in `authorized_pins` before disclosing the secret.
    ///
    /// Returns `None` if serving discovery is suppressed/unsafe or if
    /// recording `peer_pin` on disk fails (failing closed).
    pub(crate) fn secret_for_enrolled_peer(
        &self,
        peer_pin: Fingerprint,
        current_serving_pin: Fingerprint,
    ) -> Option<(u64, DiscoverySecret)> {
        let mut inner = self
            .inner
            .lock()
            .expect("serving discovery secret lock is not poisoned");

        // Lazy initialization after deferred identity creation.
        if matches!(inner.state, InnerState::Uninitialized { .. }) {
            let next_gen = inner.state.generation().saturating_add(1);
            let mut authorized_pins = BTreeSet::new();
            authorized_pins.insert(peer_pin);
            inner.state = mint_active(
                &inner.path,
                &inner.write_file,
                &inner.secret_generator,
                current_serving_pin,
                next_gen,
                next_gen,
                authorized_pins,
                SuppressionReason::UnsafeState,
                "initial",
            );
            self.publish_state(&inner.state);
            if let InnerState::Active {
                generation, secret, ..
            } = &inner.state
            {
                self.notify_updates();
                return Some((*generation, secret.clone()));
            }
            return None;
        }

        let (serving_pin, generation, secret, needs_persist) = match &mut inner.state {
            InnerState::Active {
                serving_pin,
                generation,
                secret,
                authorized_pins,
            } => {
                if *serving_pin != current_serving_pin {
                    let next_gen = generation.saturating_add(1);
                    inner.state = InnerState::Suppressed {
                        serving_pin: Some(current_serving_pin),
                        generation: next_gen,
                        reason: SuppressionReason::UnsafeState,
                    };
                    self.publish_state(&inner.state);
                    self.notify_updates();
                    return None;
                }
                let inserted = authorized_pins.insert(peer_pin);
                (*serving_pin, *generation, secret.clone(), inserted)
            }
            InnerState::Suppressed { .. } | InnerState::Uninitialized { .. } => return None,
        };

        if needs_persist
            && let InnerState::Active {
                authorized_pins, ..
            } = &inner.state
            && let Err(err) = persist_active(
                &inner.path,
                &inner.write_file,
                serving_pin,
                generation,
                &secret,
                authorized_pins,
            )
        {
            tracing::warn!(
                "could not record peer authorization in serving discovery store; suppressing discovery: {err:#}"
            );
            let next_gen = generation.saturating_add(1);
            inner.state = InnerState::Suppressed {
                serving_pin: Some(current_serving_pin),
                generation: next_gen,
                reason: SuppressionReason::UnsafeState,
            };
            self.publish_state(&inner.state);
            self.notify_updates();
            return None;
        }

        Some((generation, secret))
    }

    /// Phase 1 of rotation on single removal, bulk removal, or accepted
    /// withdrawal:
    /// 1. Immediately stops publication in memory (`Suppressed`, wiping the
    ///    old secret and advancing generation).
    /// 2. Durably writes `Invalidated` to `serving-discovery-secret.json`.
    ///
    /// Never returns an error so discovery failure can never prevent removal.
    pub(crate) fn begin_membership_removal(
        &self,
        serving_pin: Option<Fingerprint>,
        reason: InvalidationReason,
    ) -> RemovalRotationGuard {
        let mut inner = self
            .inner
            .lock()
            .expect("serving discovery secret lock is not poisoned");
        let next_gen = inner.state.generation().saturating_add(1);
        let pin = serving_pin.or(match &inner.state {
            InnerState::Active { serving_pin, .. } => Some(*serving_pin),
            InnerState::Suppressed { serving_pin, .. } => *serving_pin,
            InnerState::Uninitialized { .. } => None,
        });

        // Stop publication FIRST (wiping old secret from memory before disk I/O).
        inner.state = InnerState::Suppressed {
            serving_pin: pin,
            generation: next_gen,
            reason: SuppressionReason::Rotating(reason),
        };
        self.publish_state(&inner.state);

        // Durably invalidate on disk before membership change or re-advertising.
        let invalidation_durable = match persist_invalidated(
            &inner.path,
            &inner.write_file,
            pin,
            next_gen,
            reason,
        ) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(
                    "could not durably invalidate serving discovery secret during {reason:?}; suppressing discovery: {err:#}"
                );
                inner.state = InnerState::Suppressed {
                    serving_pin: pin,
                    generation: next_gen,
                    reason: SuppressionReason::UnsafeState,
                };
                self.publish_state(&inner.state);
                false
            }
        };

        RemovalRotationGuard {
            generation: next_gen,
            reason,
            invalidation_durable,
        }
    }

    /// Phase 2 of rotation after `peers.json` has been persisted (or failed).
    ///
    /// Only generates and persists a fresh replacement secret for
    /// `remaining_peers` when BOTH durable invalidation and the membership
    /// change succeeded. Otherwise fails closed (`Suppressed`) without failing
    /// the removal.
    pub(crate) fn finish_membership_removal(
        &self,
        guard: RemovalRotationGuard,
        serving_pin: Option<Fingerprint>,
        remaining_peers: &[Fingerprint],
        membership_succeeded: bool,
    ) {
        let mut inner = self
            .inner
            .lock()
            .expect("serving discovery secret lock is not poisoned");

        if !membership_succeeded {
            inner.state = InnerState::Suppressed {
                serving_pin,
                generation: guard.generation,
                reason: if guard.invalidation_durable {
                    SuppressionReason::Invalidated(guard.reason)
                } else {
                    SuppressionReason::UnsafeState
                },
            };
            self.publish_state(&inner.state);
            self.notify_updates();
            return;
        }

        if !guard.invalidation_durable {
            inner.state = InnerState::Suppressed {
                serving_pin,
                generation: guard.generation,
                reason: SuppressionReason::UnsafeState,
            };
            self.publish_state(&inner.state);
            self.notify_updates();
            return;
        }

        let Some(pin) = serving_pin else {
            inner.state = InnerState::Suppressed {
                serving_pin: None,
                generation: guard.generation,
                reason: SuppressionReason::Invalidated(guard.reason),
            };
            self.publish_state(&inner.state);
            self.notify_updates();
            return;
        };

        let next_gen = guard.generation.saturating_add(1);
        let authorized_pins: BTreeSet<Fingerprint> = remaining_peers.iter().copied().collect();
        // On failure, disk still holds `Invalidated` from Phase 1; stay fail-closed
        // at `guard.generation` until recovery or restart.
        inner.state = mint_active(
            &inner.path,
            &inner.write_file,
            &inner.secret_generator,
            pin,
            next_gen,
            guard.generation,
            authorized_pins,
            SuppressionReason::Invalidated(guard.reason),
            "replacement",
        );
        self.publish_state(&inner.state);
        self.notify_updates();
    }

    /// Stops publication and durably invalidates the serving discovery secret
    /// before clearing trust for identity replacement or reset.
    pub(crate) fn invalidate_for_identity_replacement(
        &self,
        old_serving_pin: Option<Fingerprint>,
    ) -> Result<()> {
        let mut inner = self
            .inner
            .lock()
            .expect("serving discovery secret lock is not poisoned");
        let next_gen = inner.state.generation().saturating_add(1);
        let pin = old_serving_pin.or(match &inner.state {
            InnerState::Active { serving_pin, .. } => Some(*serving_pin),
            InnerState::Suppressed { serving_pin, .. } => *serving_pin,
            InnerState::Uninitialized { .. } => None,
        });

        // Stop publication immediately before disk I/O.
        inner.state = InnerState::Suppressed {
            serving_pin: pin,
            generation: next_gen,
            reason: SuppressionReason::Rotating(InvalidationReason::IdentityReplacement),
        };
        self.publish_state(&inner.state);

        if let Err(err) = persist_invalidated(
            &inner.path,
            &inner.write_file,
            pin,
            next_gen,
            InvalidationReason::IdentityReplacement,
        ) {
            inner.state = InnerState::Suppressed {
                serving_pin: pin,
                generation: next_gen,
                reason: SuppressionReason::UnsafeState,
            };
            self.publish_state(&inner.state);
            self.notify_updates();
            return Err(err);
        }

        inner.state = InnerState::Suppressed {
            serving_pin: pin,
            generation: next_gen,
            reason: SuppressionReason::Invalidated(InvalidationReason::IdentityReplacement),
        };
        self.publish_state(&inner.state);
        self.notify_updates();
        Ok(())
    }

    /// Reconciles discovery state after identity replacement or deferred
    /// identity creation.
    ///
    /// - If a genuinely NEW serving identity (`new_pin != old_pin`) starts
    ///   with 0 enrolled peers after `Invalidated(IdentityReplacement)`, mints
    ///   a brand-new 32-byte secret for `new_pin`.
    /// - If resuming under the SAME `old_pin` after an interrupted/failed
    ///   identity replacement (`take_up` failed), stays fail-closed
    ///   (`Suppressed`)!
    pub(crate) fn reconcile_after_identity_change(
        &self,
        current_serving_pin: Option<Fingerprint>,
        current_enrolled_pins: &[Fingerprint],
    ) {
        let mut inner = self
            .inner
            .lock()
            .expect("serving discovery secret lock is not poisoned");
        let Some(new_pin) = current_serving_pin else {
            return;
        };

        let can_initialize_fresh = match &inner.state {
            InnerState::Uninitialized { .. } => true,
            InnerState::Suppressed {
                serving_pin: old_pin,
                reason: SuppressionReason::Invalidated(InvalidationReason::IdentityReplacement),
                ..
            } => current_enrolled_pins.is_empty() && *old_pin != Some(new_pin),
            InnerState::Active { serving_pin, .. } if *serving_pin == new_pin => return,
            InnerState::Active { .. } | InnerState::Suppressed { .. } => false,
        };

        if !can_initialize_fresh {
            if matches!(&inner.state, InnerState::Active { serving_pin, .. } if *serving_pin != new_pin)
            {
                let next_gen = inner.state.generation().saturating_add(1);
                inner.state = InnerState::Suppressed {
                    serving_pin: Some(new_pin),
                    generation: next_gen,
                    reason: SuppressionReason::UnsafeState,
                };
                self.publish_state(&inner.state);
                self.notify_updates();
            }
            return;
        }

        let next_gen = inner.state.generation().saturating_add(1);
        let authorized_pins: BTreeSet<Fingerprint> =
            current_enrolled_pins.iter().copied().collect();
        inner.state = mint_active(
            &inner.path,
            &inner.write_file,
            &inner.secret_generator,
            new_pin,
            next_gen,
            next_gen,
            authorized_pins,
            SuppressionReason::UnsafeState,
            "new-identity",
        );
        self.publish_state(&inner.state);
        self.notify_updates();
    }

    fn publish_state(&self, state: &InnerState) {
        self.publication.send_replace(state.publication());
    }

    fn notify_updates(&self) {
        self.updates
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }
}

fn load_initial_state(
    path: &Path,
    current_serving_pin: Option<Fingerprint>,
    current_enrolled_pins: &[Fingerprint],
    write_file: &DiscoveryFileWriter,
    secret_generator: &ServingSecretGenerator,
) -> InnerState {
    let raw = match fs::read(path) {
        Ok(bytes) => {
            if let Err(err) = protect_current_user_file(path) {
                tracing::warn!(
                    "could not tighten permissions on serving discovery store; failing closed: {err:#}"
                );
                return InnerState::Suppressed {
                    serving_pin: current_serving_pin,
                    generation: 1,
                    reason: SuppressionReason::UnsafeState,
                };
            }
            Some(bytes)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => {
            tracing::warn!("could not read serving discovery store; failing closed: {err}");
            return InnerState::Suppressed {
                serving_pin: current_serving_pin,
                generation: 1,
                reason: SuppressionReason::UnsafeState,
            };
        }
    };

    match raw {
        None => {
            let Some(serving_pin) = current_serving_pin else {
                return InnerState::Uninitialized { generation: 0 };
            };
            let authorized_pins: BTreeSet<Fingerprint> =
                current_enrolled_pins.iter().copied().collect();
            mint_active(
                path,
                write_file,
                secret_generator,
                serving_pin,
                1,
                1,
                authorized_pins,
                SuppressionReason::UnsafeState,
                "initial",
            )
        }
        Some(bytes) => {
            let parsed: PersistedServingDiscoveryFile = match serde_json::from_slice(&bytes) {
                Ok(parsed) => parsed,
                Err(err) => {
                    tracing::warn!("serving discovery store is malformed; failing closed: {err}");
                    return InnerState::Suppressed {
                        serving_pin: current_serving_pin,
                        generation: 1,
                        reason: SuppressionReason::UnsafeState,
                    };
                }
            };
            if parsed.version != SERVING_DISCOVERY_SCHEMA_VERSION {
                tracing::warn!(
                    version = parsed.version,
                    "unsupported serving discovery store version; failing closed"
                );
                return InnerState::Suppressed {
                    serving_pin: current_serving_pin,
                    generation: 1,
                    reason: SuppressionReason::UnsafeState,
                };
            }
            match parsed.state {
                PersistedServingDiscoveryState::Invalidated {
                    serving_pin: old_pin,
                    generation,
                    reason,
                } => {
                    match reason {
                        InvalidationReason::IdentityReplacement => {
                            // Clean start under a genuinely NEW identity after completed
                            // identity replacement with zero enrolled peers. If we restarted
                            // under the SAME old identity (interrupted before marker install),
                            // stay fail-closed!
                            if current_enrolled_pins.is_empty()
                                && let Some(new_pin) = current_serving_pin
                                && old_pin != Some(new_pin)
                            {
                                let next_gen = generation.saturating_add(1);
                                return mint_active(
                                    path,
                                    write_file,
                                    secret_generator,
                                    new_pin,
                                    next_gen,
                                    next_gen,
                                    BTreeSet::new(),
                                    SuppressionReason::UnsafeState,
                                    "post-identity-replacement",
                                );
                            }
                            InnerState::Suppressed {
                                serving_pin: current_serving_pin.or(old_pin),
                                generation,
                                reason: SuppressionReason::Invalidated(reason),
                            }
                        }
                        InvalidationReason::PeerRemoved
                        | InvalidationReason::BulkRemoval
                        | InvalidationReason::PeerWithdrawn => {
                            // Durable `Invalidated` proves the prior secret was already wiped
                            // and publication stopped before the crash. For the matching
                            // serving identity, safely mint a fresh secret authorized ONLY
                            // for the surviving peers in `peers.json`.
                            let Some(current_pin) = current_serving_pin else {
                                return InnerState::Suppressed {
                                    serving_pin: None,
                                    generation,
                                    reason: SuppressionReason::Invalidated(reason),
                                };
                            };
                            if old_pin.is_some() && old_pin != Some(current_pin) {
                                tracing::warn!(
                                    "invalidated serving discovery store pin mismatch; failing closed"
                                );
                                return InnerState::Suppressed {
                                    serving_pin: Some(current_pin),
                                    generation: generation.saturating_add(1),
                                    reason: SuppressionReason::UnsafeState,
                                };
                            }
                            let authorized_pins: BTreeSet<Fingerprint> =
                                current_enrolled_pins.iter().copied().collect();
                            let next_gen = generation.saturating_add(1);
                            mint_active(
                                path,
                                write_file,
                                secret_generator,
                                current_pin,
                                next_gen,
                                next_gen,
                                authorized_pins,
                                SuppressionReason::UnsafeState,
                                "post-invalidation-recovery",
                            )
                        }
                    }
                }
                PersistedServingDiscoveryState::Active {
                    serving_pin: stored_pin,
                    generation,
                    secret,
                    authorized_pins: stored_pins_hex,
                } => {
                    let Some(current_pin) = current_serving_pin else {
                        tracing::warn!(
                            "serving discovery secret found with no local identity; failing closed"
                        );
                        return InnerState::Suppressed {
                            serving_pin: None,
                            generation: generation.saturating_add(1),
                            reason: SuppressionReason::UnsafeState,
                        };
                    };
                    if stored_pin != current_pin {
                        tracing::warn!(
                            "serving discovery secret pin mismatch after identity change; failing closed"
                        );
                        return InnerState::Suppressed {
                            serving_pin: Some(current_pin),
                            generation: generation.saturating_add(1),
                            reason: SuppressionReason::UnsafeState,
                        };
                    }
                    let mut authorized_pins = BTreeSet::new();
                    for hex in stored_pins_hex {
                        let Ok(pin) = Fingerprint::from_hex(&hex) else {
                            tracing::warn!(
                                "invalid authorized peer pin in serving discovery store; failing closed"
                            );
                            return InnerState::Suppressed {
                                serving_pin: Some(current_pin),
                                generation: generation.saturating_add(1),
                                reason: SuppressionReason::UnsafeState,
                            };
                        };
                        authorized_pins.insert(pin);
                    }
                    let current_set: BTreeSet<Fingerprint> =
                        current_enrolled_pins.iter().copied().collect();
                    // If ANY peer previously authorized under this secret is no
                    // longer enrolled in `peers.json`, a removal occurred
                    // without completing secret invalidation: FAIL CLOSED!
                    if authorized_pins.iter().any(|pin| !current_set.contains(pin)) {
                        tracing::warn!(
                            "serving discovery secret authorized a peer that is no longer enrolled; failing closed"
                        );
                        return InnerState::Suppressed {
                            serving_pin: Some(current_pin),
                            generation: generation.saturating_add(1),
                            reason: SuppressionReason::UnsafeState,
                        };
                    }
                    // Track any newly present enrolled peers if needed.
                    let before_len = authorized_pins.len();
                    authorized_pins.extend(current_set);
                    if authorized_pins.len() != before_len
                        && let Err(err) = persist_active(
                            path,
                            write_file,
                            current_pin,
                            generation,
                            &secret,
                            &authorized_pins,
                        )
                    {
                        tracing::warn!(
                            "could not update authorized peers in serving discovery store; failing closed: {err:#}"
                        );
                        return InnerState::Suppressed {
                            serving_pin: Some(current_pin),
                            generation: generation.saturating_add(1),
                            reason: SuppressionReason::UnsafeState,
                        };
                    }
                    InnerState::Active {
                        serving_pin: current_pin,
                        generation,
                        secret,
                        authorized_pins,
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn mint_active(
    path: &Path,
    write_file: &DiscoveryFileWriter,
    secret_generator: &ServingSecretGenerator,
    serving_pin: Fingerprint,
    active_generation: u64,
    failure_generation: u64,
    authorized_pins: BTreeSet<Fingerprint>,
    failure_reason: SuppressionReason,
    context: &str,
) -> InnerState {
    let secret = match secret_generator() {
        Ok(secret) => secret,
        Err(err) => {
            tracing::warn!(
                "could not generate {context} serving discovery secret; suppressing discovery: {err:#}"
            );
            return InnerState::Suppressed {
                serving_pin: Some(serving_pin),
                generation: failure_generation,
                reason: failure_reason,
            };
        }
    };
    if let Err(err) = persist_active(
        path,
        write_file,
        serving_pin,
        active_generation,
        &secret,
        &authorized_pins,
    ) {
        tracing::warn!(
            "could not persist {context} serving discovery secret; suppressing discovery: {err:#}"
        );
        return InnerState::Suppressed {
            serving_pin: Some(serving_pin),
            generation: failure_generation,
            reason: failure_reason,
        };
    }
    InnerState::Active {
        serving_pin,
        generation: active_generation,
        secret,
        authorized_pins,
    }
}

fn persist_active(
    path: &Path,
    write_file: &DiscoveryFileWriter,
    serving_pin: Fingerprint,
    generation: u64,
    secret: &DiscoverySecret,
    authorized_pins: &BTreeSet<Fingerprint>,
) -> Result<()> {
    let file = PersistedServingDiscoveryFile {
        version: SERVING_DISCOVERY_SCHEMA_VERSION,
        state: PersistedServingDiscoveryState::Active {
            serving_pin,
            generation,
            secret: secret.clone(),
            authorized_pins: authorized_pins.iter().map(Fingerprint::to_hex).collect(),
        },
    };
    let mut encoded =
        serde_json::to_vec_pretty(&file).with_context(|| format!("encode {}", path.display()))?;
    encoded.push(b'\n');
    let result = write_file(path, &encoded).with_context(|| format!("write {}", path.display()));
    zeroize::Zeroize::zeroize(&mut encoded);
    result
}

fn persist_invalidated(
    path: &Path,
    write_file: &DiscoveryFileWriter,
    serving_pin: Option<Fingerprint>,
    generation: u64,
    reason: InvalidationReason,
) -> Result<()> {
    let file = PersistedServingDiscoveryFile {
        version: SERVING_DISCOVERY_SCHEMA_VERSION,
        state: PersistedServingDiscoveryState::Invalidated {
            serving_pin,
            generation,
            reason,
        },
    };
    let mut encoded =
        serde_json::to_vec_pretty(&file).with_context(|| format!("encode {}", path.display()))?;
    encoded.push(b'\n');
    write_file(path, &encoded).with_context(|| format!("write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use shaman_private_files::replace_private_file;

    use super::*;

    fn pin(byte: u8) -> Fingerprint {
        Fingerprint::from_bytes([byte; 32])
    }

    fn sequential_generator(seed: u8) -> ServingSecretGenerator {
        let counter = Arc::new(AtomicUsize::new(usize::from(seed)));
        Arc::new(move || {
            let n = counter.fetch_add(1, Ordering::SeqCst) as u8;
            Ok(DiscoverySecret::from_bytes([n; 32]))
        })
    }

    #[test]
    fn generates_persists_privately_and_preserves_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let server_pin = pin(0x10);
        let peer_a = pin(0xA1);

        let store = ServingDiscoveryStore::load_or_init(dir.path(), Some(server_pin), &[peer_a]);
        let pub1 = store.publication();
        let ServingDiscoveryPublication::Ready {
            serving_pin,
            generation,
            secret: s1,
        } = pub1
        else {
            panic!("expected Ready publication");
        };
        assert_eq!(serving_pin, server_pin);
        assert_eq!(generation, 1);
        assert!(store.can_publish(1, true));
        assert!(!store.can_publish(1, false));
        assert!(!format!("{store:?}").contains(&s1.to_base64url()));

        let file_path = dir.path().join(SERVING_DISCOVERY_SECRET_FILE);
        assert!(file_path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&file_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // Restart loads the exact same secret and generation.
        let restarted =
            ServingDiscoveryStore::load_or_init(dir.path(), Some(server_pin), &[peer_a]);
        assert_eq!(
            restarted.publication(),
            ServingDiscoveryPublication::Ready {
                serving_pin: server_pin,
                generation: 1,
                secret: s1,
            }
        );
    }

    #[test]
    fn stops_publication_before_durable_invalidation_and_fences_late_generation() {
        let dir = tempfile::tempdir().unwrap();
        let server_pin = pin(0x20);
        let peer_a = pin(0xA1);
        let peer_b = pin(0xB2);

        let store = ServingDiscoveryStore::load_or_init_with_hooks(
            dir.path(),
            Some(server_pin),
            &[peer_a, peer_b],
            default_discovery_file_writer(),
            sequential_generator(0x50),
        );
        let old_secret = store.publication().secret().unwrap().clone();
        let old_gen = store.publication().generation();
        assert!(store.can_publish(old_gen, true));

        let events: Arc<StdMutex<Vec<String>>> = Arc::default();
        let events_writer = Arc::clone(&events);
        let store_for_hook = store.clone();
        store.set_hooks(
            Arc::new(move |path, bytes| {
                // Verify publication is ALREADY Suppressed before any invalidation write hits disk!
                let pub_now = store_for_hook.publication();
                let raw = std::str::from_utf8(bytes).unwrap();
                if raw.contains("\"invalidated\"") {
                    assert!(
                        pub_now.is_suppressed(),
                        "publication must stop BEFORE durable invalidation hits disk"
                    );
                    events_writer
                        .lock()
                        .unwrap()
                        .push("write_invalidated".to_owned());
                } else if raw.contains("\"active\"") {
                    assert!(
                        pub_now.is_suppressed(),
                        "publication must remain suppressed until new active secret is durable"
                    );
                    events_writer
                        .lock()
                        .unwrap()
                        .push("write_active".to_owned());
                }
                replace_private_file(path, bytes)
            }),
            None,
        );

        let guard =
            store.begin_membership_removal(Some(server_pin), InvalidationReason::PeerRemoved);
        assert!(store.publication().is_suppressed());
        assert!(!store.can_publish(old_gen, true));
        events.lock().unwrap().push("peers_removed".to_owned());
        store.finish_membership_removal(guard, Some(server_pin), &[peer_b], true);

        assert_eq!(
            *events.lock().unwrap(),
            vec!["write_invalidated", "peers_removed", "write_active"]
        );

        let new_pub = store.publication();
        let ServingDiscoveryPublication::Ready {
            generation: new_gen,
            secret: new_secret,
            ..
        } = new_pub
        else {
            panic!("expected Ready after clean rotation");
        };
        assert!(new_gen > old_gen);
        assert_ne!(new_secret, old_secret);
        // Late publish from old generation is fenced!
        assert!(!store.can_publish(old_gen, true));
        assert!(store.can_publish(new_gen, true));
    }

    #[test]
    fn interrupted_invalidation_and_interrupted_rekey_fail_closed_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let server_pin = pin(0x30);
        let peer_a = pin(0xA1);
        let peer_b = pin(0xB2);

        // Case 1: Step A (invalidation write) fails while peers.json removes peer_a.
        let store = ServingDiscoveryStore::load_or_init_with_hooks(
            dir.path(),
            Some(server_pin),
            &[peer_a, peer_b],
            default_discovery_file_writer(),
            sequential_generator(0x60),
        );
        store.set_hooks(
            Arc::new(|_, _| anyhow::bail!("simulated disk full on invalidation")),
            None,
        );
        let guard =
            store.begin_membership_removal(Some(server_pin), InvalidationReason::PeerRemoved);
        store.finish_membership_removal(guard, Some(server_pin), &[peer_b], true);
        assert!(store.publication().is_suppressed());
        assert!(store.secret_for_enrolled_peer(peer_b, server_pin).is_none());

        // On restart with peers.json = [peer_b] while disk still has old Active authorized=[peer_a, peer_b]:
        // MUST detect peer_a disappeared and FAIL CLOSED!
        let restarted =
            ServingDiscoveryStore::load_or_init(dir.path(), Some(server_pin), &[peer_b]);
        assert_eq!(
            restarted.publication(),
            ServingDiscoveryPublication::Suppressed {
                generation: 2,
                reason: SuppressionReason::UnsafeState,
            }
        );

        // Case 2: Step A (invalidation write) succeeds, Step C (rekey write) fails.
        let dir2 = tempfile::tempdir().unwrap();
        let store2 = ServingDiscoveryStore::load_or_init_with_hooks(
            dir2.path(),
            Some(server_pin),
            &[peer_a, peer_b],
            default_discovery_file_writer(),
            sequential_generator(0x70),
        );
        let old_secret2 = store2.publication().secret().unwrap().clone();
        let write_count = Arc::new(AtomicUsize::new(0));
        let wc = Arc::clone(&write_count);
        store2.set_hooks(
            Arc::new(move |path, bytes| {
                if wc.fetch_add(1, Ordering::SeqCst) == 0 {
                    replace_private_file(path, bytes)
                } else {
                    anyhow::bail!("simulated crash before new secret write")
                }
            }),
            None,
        );
        let guard2 =
            store2.begin_membership_removal(Some(server_pin), InvalidationReason::PeerWithdrawn);
        store2.finish_membership_removal(guard2, Some(server_pin), &[peer_b], true);
        // In-process: discovery MUST stay suppressed after the failed rekey write.
        assert!(matches!(
            store2.publication(),
            ServingDiscoveryPublication::Suppressed {
                reason: SuppressionReason::Invalidated(InvalidationReason::PeerWithdrawn),
                ..
            }
        ));

        // On restart: durable `Invalidated` for the matching `server_pin` proves the old
        // secret was already wiped before the crash, so restart cleanly mints a fresh secret
        // (distinct from `old_secret2`) authorized ONLY for surviving `[peer_b]`.
        let restarted2 = ServingDiscoveryStore::load_or_init_with_hooks(
            dir2.path(),
            Some(server_pin),
            &[peer_b],
            default_discovery_file_writer(),
            sequential_generator(0x75),
        );
        let recovered_secret = restarted2
            .publication()
            .secret()
            .expect("restart from durable Invalidated cleanly mints a fresh secret")
            .clone();
        assert_ne!(recovered_secret, old_secret2);
        let persisted_raw =
            fs::read_to_string(dir2.path().join(SERVING_DISCOVERY_SECRET_FILE)).unwrap();
        assert!(persisted_raw.contains(&peer_b.to_hex()));
        assert!(!persisted_raw.contains(&peer_a.to_hex()));
        assert!(!persisted_raw.contains(&old_secret2.to_base64url()));

        // Case 3: Corrupt/truncated file on disk MUST fail closed on restart.
        let dir3 = tempfile::tempdir().unwrap();
        fs::write(
            dir3.path().join(SERVING_DISCOVERY_SECRET_FILE),
            b"{truncated corrupt json",
        )
        .unwrap();
        let corrupt = ServingDiscoveryStore::load_or_init(dir3.path(), Some(server_pin), &[peer_b]);
        assert_eq!(
            corrupt.publication(),
            ServingDiscoveryPublication::Suppressed {
                generation: 1,
                reason: SuppressionReason::UnsafeState,
            }
        );
    }

    #[test]
    fn identity_replacement_invalidates_old_identity_and_starts_fresh_for_new_identity() {
        let dir = tempfile::tempdir().unwrap();
        let old_pin = pin(0x41);
        let new_pin = pin(0x42);
        let peer_a = pin(0xA1);

        let store = ServingDiscoveryStore::load_or_init_with_hooks(
            dir.path(),
            Some(old_pin),
            &[peer_a],
            default_discovery_file_writer(),
            sequential_generator(0x80),
        );
        let old_secret = store.publication().secret().unwrap().clone();

        store
            .invalidate_for_identity_replacement(Some(old_pin))
            .unwrap();
        assert!(store.publication().is_suppressed());

        // Resuming under the SAME old identity (e.g., marker install failed) stays fail-closed!
        store.reconcile_after_identity_change(Some(old_pin), &[]);
        assert!(store.publication().is_suppressed());

        // Restarting under the SAME old identity stays fail-closed!
        let restarted_old = ServingDiscoveryStore::load_or_init(dir.path(), Some(old_pin), &[]);
        assert!(restarted_old.publication().is_suppressed());

        // Resuming / restarting under the NEW identity with 0 peers starts clean with a brand-new secret!
        let restarted_new = ServingDiscoveryStore::load_or_init_with_hooks(
            dir.path(),
            Some(new_pin),
            &[],
            default_discovery_file_writer(),
            sequential_generator(0x90),
        );
        let new_secret = restarted_new.publication().secret().unwrap().clone();
        assert_ne!(new_secret, old_secret);

        // If an un-invalidated Active file from old_pin somehow remained on disk under new_pin,
        // startup MUST fail closed and NEVER reuse old_pin's secret!
        let dir_stale = tempfile::tempdir().unwrap();
        let _ = ServingDiscoveryStore::load_or_init(dir_stale.path(), Some(old_pin), &[]);
        let mismatch = ServingDiscoveryStore::load_or_init(dir_stale.path(), Some(new_pin), &[]);
        assert!(mismatch.publication().is_suppressed());
    }
}

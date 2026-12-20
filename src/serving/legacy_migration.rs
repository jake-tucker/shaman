//! Automatic, crash-resumable retirement of pre-break legacy P-256 server trust
//! and consent (ADR-0117, Spec #1130 "Cutover", #1115, #1118, #1140).
//!
//! Staged behind internal interfaces and kept dormant until the coordinated
//! cutover (#1146) so pre-cutover tests and behavior remain intact.
//!
//! Core invariants:
//! - Only **positively identified** legacy state triggers automatic retirement:
//!   marked legacy P-256 `server-identity.json` (`kept_in`), unmarked legacy
//!   P-256 `server-identity.pk8`, legacy-only consent in
//!   `server-identity-policy.json` without a current PQ marker, or an
//!   in-progress `legacy-identity-migration.json` journal.
//! - Damaged current PQ state and unknown future format/strategy/algorithm/
//!   storage markers are NEVER mistaken for legacy and NEVER modified.
//! - Never signs with or contacts any peer, remote, or relay under a legacy
//!   proof.
//! - Clears all local trust (peers, grants, pending offers, revocations,
//!   remotes, identity-bound WSL distro records, local relay logins, legacy
//!   consent) and applies ordinary removal effects (deleting peer-owned
//!   subagent trees and failing outstanding remote delegations) BEFORE removing
//!   the legacy marker/key files, so a crash at any point can never leave stale
//!   trust attached to a future PQ identity.
//! - Preserves ordinary sessions, historical attribution, ADR-0107
//!   `heard_peers` restrictions, settings, relay addresses, configuration pins,
//!   and serving preferences (`serve_through`, `wsl-serving.json`).
//! - Deletes old key material best-effort and defers creation of the new PQ
//!   identity to first use. No migration UI, notice, or retained device list.

#![cfg_attr(not(test), allow(dead_code))]

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, anyhow};
use rcgen::{KeyPair, PublicKeyData};
use serde::{Deserialize, Serialize};
use shaman_identity::Fingerprint;

use super::{
    hardware::{LinuxTpmParentSrk, base64_bytes},
    identity_custody::{AtomicFileWriter, IDENTITY_MARKER_FILE},
    identity_marker::{IdentityMarker, MarkerReadError, ValidatedMarker},
    identity_policy::PqIdentityPolicy,
    wsl::WSL_SERVING_FILE,
};
use crate::{
    pairing::{REMOTES_FILE, relay::RELAYS_FILE},
    protocol::SessionId,
    runtime::{protect_current_user_file, replace_private_file},
    secret_store::ItemId,
    sessions::{DeleteSessionError, DeletedSession, RemoteEnding, SessionStore},
    wsl::WSL_DISTROS_FILE,
};

/// Computes the pre-cutover un-domain-separated BLAKE3-256 hex fingerprint of
/// a legacy P-256 SPKI DER blob. Used solely for positive recognition of
/// retired `server-identity.pk8` files during automatic migration.
fn legacy_fingerprint(spki: &[u8]) -> String {
    blake3::hash(spki).to_hex().to_string()
}

/// Durable migration journal written while retiring legacy server trust.
pub(crate) const LEGACY_MIGRATION_JOURNAL_FILE: &str = "legacy-identity-migration.json";

/// Pre-break owner-only PKCS#8 P-256 key file name.
pub(crate) const LEGACY_KEY_FILE: &str = "server-identity.pk8";

/// Current schema version of [`ServerMigrationJournal`].
const MIGRATION_JOURNAL_VERSION: u8 = 1;

const PEERS_FILE: &str = "peers.json";
const REVOKED_PEERS_FILE: &str = "revoked-peers.json";

/// Pre-break ADR-0096 / ADR-0050 `server-identity.json` marker variants.
///
/// Strictly rejects unknown fields and requires a `kept_in` tag (never a PQ
/// `format` field) so current or future PQ markers can never parse as legacy.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kept_in", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum LegacyServerMarker {
    SystemStore {
        item: ItemId,
        fingerprint: String,
    },
    File {
        fingerprint: String,
    },
    MacosSecureEnclave {
        item: ItemId,
        fingerprint: String,
    },
    WindowsTpm {
        item: ItemId,
        fingerprint: String,
    },
    LinuxTpm {
        parent_srk: LinuxTpmParentSrk,
        #[serde(with = "base64_bytes")]
        private_blob: Vec<u8>,
        #[serde(with = "base64_bytes")]
        public_blob: Vec<u8>,
        fingerprint: String,
    },
}

impl LegacyServerMarker {
    pub(crate) fn fingerprint(&self) -> &str {
        match self {
            Self::SystemStore { fingerprint, .. }
            | Self::File { fingerprint }
            | Self::MacosSecureEnclave { fingerprint, .. }
            | Self::WindowsTpm { fingerprint, .. }
            | Self::LinuxTpm { fingerprint, .. } => fingerprint,
        }
    }

    pub(crate) fn external_key_ref(&self) -> Option<LegacyExternalKeyRef> {
        match self {
            Self::SystemStore { item, .. } => {
                Some(LegacyExternalKeyRef::SystemStore { item: *item })
            }
            Self::MacosSecureEnclave { item, .. } => {
                Some(LegacyExternalKeyRef::MacosSecureEnclave { item: *item })
            }
            Self::WindowsTpm { item, .. } => Some(LegacyExternalKeyRef::WindowsTpm { item: *item }),
            Self::File { .. } | Self::LinuxTpm { .. } => None,
        }
    }

    fn validate(&self) -> std::result::Result<(), String> {
        // Legacy fingerprints are 64 lowercase hex characters (`blake3::hash(spki).to_hex()`).
        Fingerprint::from_hex(self.fingerprint())
            .map_err(|err| format!("invalid legacy marker fingerprint: {err}"))?;
        if let Self::LinuxTpm {
            private_blob,
            public_blob,
            ..
        } = self
            && (private_blob.is_empty() || public_blob.is_empty())
        {
            return Err("legacy Linux TPM marker has an empty blob".to_owned());
        }
        Ok(())
    }
}

/// External legacy key handle persisted in [`ServerMigrationJournal`] so
/// best-effort deletion can still run after a crash that already deleted
/// `server-identity.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum LegacyExternalKeyRef {
    SystemStore { item: ItemId },
    MacosSecureEnclave { item: ItemId },
    WindowsTpm { item: ItemId },
}

/// Injectable seam for best-effort deletion of legacy external key material.
///
/// Notice this trait intentionally has NO `open` or `sign` method: automatic
/// legacy retirement can never open or sign with a legacy key.
pub(crate) trait LegacyExternalKeyDeleter: Send + Sync {
    fn delete_legacy_key(&self, key_ref: LegacyExternalKeyRef) -> Result<()>;
}

/// No-op external key deleter (used in tests or when no external key exists).
#[derive(Default)]
pub(crate) struct NoopLegacyExternalKeyDeleter;

impl LegacyExternalKeyDeleter for NoopLegacyExternalKeyDeleter {
    fn delete_legacy_key(&self, _key_ref: LegacyExternalKeyRef) -> Result<()> {
        Ok(())
    }
}

/// How positively identified legacy state was recognized on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LegacyServerState {
    /// Pre-break ADR-0096 / ADR-0050 `server-identity.json` (`kept_in`).
    Marked(LegacyServerMarker),
    /// Pre-ADR-0050 unmarked P-256 `server-identity.pk8` without a marker.
    UnmarkedPk8 { fingerprint: String },
    /// Pre-break `allow_software` / `dismissed_software_notice_fingerprint`
    /// in `server-identity-policy.json` without a current PQ marker.
    LegacyConsentOnly,
    /// An interrupted legacy retirement journal (`legacy-identity-migration.json`).
    Interrupted(ServerMigrationJournal),
}

/// Result of inspecting `data_dir` without touching hardware, network, or disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ServerLegacyInspection {
    /// No legacy state and no identity marker yet (fresh or already migrated).
    Clean,
    /// Valid current post-quantum `server-identity.json`.
    CurrentIdentity(ValidatedMarker),
    /// Positively identified legacy state eligible for automatic retirement.
    Legacy(LegacyServerState),
    /// Damaged or unreadable current state (or corrupt migration journal /
    /// unreadable `.pk8` / corrupt policy). Must NEVER be mistaken for legacy;
    /// preserve all files intact for explicit guarded recovery.
    DamagedCurrent { detail: String },
    /// Unknown future marker format, strategy, algorithm, storage kind, or
    /// migration journal version written by a newer Shaman. Preserve all state.
    UnknownFuture { detail: String },
}

/// Ordered durable steps executed during automatic server legacy retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MigrationStep {
    WriteJournal,
    ClearLivePending,
    ClearPeers,
    ClearRevocations,
    ClearRemotes,
    ClearWslDistros,
    ClearRelayLogins,
    ClearLegacyConsent,
    RemoveLegacyIdentityFiles,
    DeleteLegacyExternalKey,
    RemoveJournal,
}

impl MigrationStep {
    /// All steps in exact crash-safe execution order.
    pub(crate) const ALL_IN_ORDER: [Self; 11] = [
        Self::WriteJournal,
        Self::ClearLivePending,
        Self::ClearPeers,
        Self::ClearRevocations,
        Self::ClearRemotes,
        Self::ClearWslDistros,
        Self::ClearRelayLogins,
        Self::ClearLegacyConsent,
        Self::RemoveLegacyIdentityFiles,
        Self::DeleteLegacyExternalKey,
        Self::RemoveJournal,
    ];
}

/// Durable journal persisted at `data_dir/legacy-identity-migration.json` while
/// retiring legacy trust.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServerMigrationJournal {
    pub(crate) version: u8,
    pub(crate) legacy_fingerprint: Option<String>,
    pub(crate) external_key: Option<LegacyExternalKeyRef>,
    pub(crate) had_pk8_file: bool,
    pub(crate) captured_peer_ids: Vec<String>,
    pub(crate) captured_remote_fingerprints: Vec<String>,
    pub(crate) completed_steps: Vec<MigrationStep>,
}

impl ServerMigrationJournal {
    fn is_completed(&self, step: MigrationStep) -> bool {
        self.completed_steps.contains(&step)
    }

    fn mark_completed(&mut self, step: MigrationStep) {
        if !self.completed_steps.contains(&step) {
            self.completed_steps.push(step);
        }
    }

    fn read_file(path: &Path) -> Result<Option<JournalRead>> {
        match fs::read(path) {
            Ok(bytes) => {
                protect_current_user_file(path)?;
                let value: serde_json::Value = match serde_json::from_slice(&bytes) {
                    Ok(value) => value,
                    Err(err) => {
                        return Ok(Some(JournalRead::Damaged(format!(
                            "corrupt legacy migration journal {}: {err}",
                            path.display()
                        ))));
                    }
                };
                let Some(obj) = value.as_object() else {
                    return Ok(Some(JournalRead::Damaged(format!(
                        "legacy migration journal {} must be a JSON object",
                        path.display()
                    ))));
                };
                let Some(version) = obj.get("version").and_then(serde_json::Value::as_u64) else {
                    return Ok(Some(JournalRead::Damaged(format!(
                        "legacy migration journal {} is missing `version`",
                        path.display()
                    ))));
                };
                if version != u64::from(MIGRATION_JOURNAL_VERSION) {
                    return Ok(Some(JournalRead::UnknownFuture(format!(
                        "unsupported legacy migration journal version {version}"
                    ))));
                }
                match serde_json::from_value::<Self>(value) {
                    Ok(journal) => Ok(Some(JournalRead::Valid(journal))),
                    Err(err) => Ok(Some(JournalRead::Damaged(format!(
                        "corrupt legacy migration journal {}: {err}",
                        path.display()
                    )))),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err)
                .with_context(|| format!("read legacy migration journal {}", path.display())),
        }
    }

    fn write_with(&self, path: &Path, write_file: &AtomicFileWriter) -> Result<()> {
        let mut encoded =
            serde_json::to_vec_pretty(self).context("encode legacy migration journal")?;
        encoded.push(b'\n');
        write_file(path, &encoded)
            .with_context(|| format!("write legacy migration journal {}", path.display()))
    }
}

enum JournalRead {
    Valid(ServerMigrationJournal),
    Damaged(String),
    UnknownFuture(String),
}

/// Returns `true` if `data_dir` currently holds an unfinished legacy migration
/// journal (`legacy-identity-migration.json`).
///
/// First-use PQ identity creation and explicit replacement check this guard so
/// stale legacy trust can never attach to a newly created PQ identity.
pub(crate) fn has_pending_server_legacy_migration(data_dir: &Path) -> Result<bool> {
    let path = data_dir.join(LEGACY_MIGRATION_JOURNAL_FILE);
    match fs::metadata(&path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("check {}", path.display())),
    }
}

/// Returns `true` if `data_dir` contains an unretired pre-break unmarked
/// `server-identity.pk8` key file (when `server-identity.json` is absent or
/// still present beside it; PQ software keys use UUID-named `.seed` files).
pub(crate) fn has_unretired_legacy_pk8(data_dir: &Path) -> Result<bool> {
    let path = data_dir.join(LEGACY_KEY_FILE);
    match fs::metadata(&path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("check {}", path.display())),
    }
}

/// Checks whether `data_dir` still holds unretired legacy state (either an
/// interrupted `legacy-identity-migration.json` journal or an unretired
/// `server-identity.pk8` key file) that must be retired before custody
/// creates, loads, replaces, or resets a PQ identity.
pub(crate) fn unretired_legacy_guard_reason(data_dir: &Path) -> Result<Option<&'static str>> {
    if has_pending_server_legacy_migration(data_dir)? {
        return Ok(Some(
            "a legacy identity migration is still in progress; finish retiring legacy trust \
             before changing or using a post-quantum identity",
        ));
    }
    if has_unretired_legacy_pk8(data_dir)? {
        return Ok(Some(
            "an unretired legacy server-identity.pk8 key is present; run legacy retirement \
             before creating, loading, replacing, or resetting a post-quantum identity",
        ));
    }
    Ok(None)
}

/// Inspects `data_dir` strictly from disk without touching hardware, network,
/// or any trust store.
pub(crate) fn inspect_server_legacy_state(data_dir: &Path) -> Result<ServerLegacyInspection> {
    // 1. Check an interrupted migration journal first (even if the legacy
    //    marker was already deleted before the crash).
    let journal_path = data_dir.join(LEGACY_MIGRATION_JOURNAL_FILE);
    match ServerMigrationJournal::read_file(&journal_path)? {
        Some(JournalRead::Valid(journal)) => {
            return Ok(ServerLegacyInspection::Legacy(
                LegacyServerState::Interrupted(journal),
            ));
        }
        Some(JournalRead::Damaged(detail)) => {
            return Ok(ServerLegacyInspection::DamagedCurrent { detail });
        }
        Some(JournalRead::UnknownFuture(detail)) => {
            return Ok(ServerLegacyInspection::UnknownFuture { detail });
        }
        None => {}
    }

    // 2. Check `server-identity.json`.
    let marker_path = data_dir.join(IDENTITY_MARKER_FILE);
    match fs::read(&marker_path) {
        Ok(bytes) => {
            protect_current_user_file(&marker_path)?;
            return Ok(classify_marker_bytes(&bytes));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err)
                .with_context(|| format!("read identity marker {}", marker_path.display()));
        }
    }

    // 3. No `server-identity.json`: check unmarked legacy `server-identity.pk8`.
    let pk8_path = data_dir.join(LEGACY_KEY_FILE);
    match fs::read(&pk8_path) {
        Ok(bytes) => {
            protect_current_user_file(&pk8_path)?;
            return Ok(match parse_legacy_p256_pk8(&bytes) {
                Ok(fingerprint) => {
                    ServerLegacyInspection::Legacy(LegacyServerState::UnmarkedPk8 { fingerprint })
                }
                Err(detail) => ServerLegacyInspection::DamagedCurrent { detail },
            });
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err)
                .with_context(|| format!("read legacy key file {}", pk8_path.display()));
        }
    }

    // 4. Neither marker nor `.pk8` exists: check for legacy-only consent in
    //    `server-identity-policy.json` (while refusing to wipe corrupt policy).
    let policy_path = PqIdentityPolicy::path(data_dir);
    match fs::read(&policy_path) {
        Ok(bytes) => {
            protect_current_user_file(&policy_path)?;
            let value: serde_json::Value = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(err) => {
                    return Ok(ServerLegacyInspection::DamagedCurrent {
                        detail: format!(
                            "corrupt server identity policy {}: {err}",
                            policy_path.display()
                        ),
                    });
                }
            };
            let Some(obj) = value.as_object() else {
                return Ok(ServerLegacyInspection::DamagedCurrent {
                    detail: format!(
                        "server identity policy {} must be a JSON object",
                        policy_path.display()
                    ),
                });
            };
            let has_legacy_keys = obj.contains_key("allow_software")
                || obj.contains_key("dismissed_software_notice_fingerprint");
            let has_pq_keys =
                obj.contains_key("software_consent") || obj.contains_key("dismissed_upgrades");
            if has_legacy_keys && !has_pq_keys {
                return Ok(ServerLegacyInspection::Legacy(
                    LegacyServerState::LegacyConsentOnly,
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err)
                .with_context(|| format!("read server identity policy {}", policy_path.display()));
        }
    }

    Ok(ServerLegacyInspection::Clean)
}

fn classify_marker_bytes(bytes: &[u8]) -> ServerLegacyInspection {
    let value: serde_json::Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(err) => {
            return ServerLegacyInspection::DamagedCurrent {
                detail: format!("invalid JSON in server-identity.json: {err}"),
            };
        }
    };
    let Some(obj) = value.as_object() else {
        return ServerLegacyInspection::DamagedCurrent {
            detail: "server-identity.json must be a JSON object".to_owned(),
        };
    };

    // Any marker carrying `format` (or lacking `kept_in`) belongs to the
    // current/future PQ marker schema and must NEVER be classified as legacy.
    if obj.contains_key("format") || !obj.contains_key("kept_in") {
        return match IdentityMarker::from_json_bytes(bytes) {
            Ok(validated) => ServerLegacyInspection::CurrentIdentity(validated),
            Err(MarkerReadError::Unsupported { detail }) => {
                ServerLegacyInspection::UnknownFuture { detail }
            }
            Err(MarkerReadError::Corrupt { detail } | MarkerReadError::Io { detail }) => {
                ServerLegacyInspection::DamagedCurrent { detail }
            }
        };
    }

    // Strictly validate as a pre-break ADR-0096 / ADR-0050 marker (`kept_in`).
    match serde_json::from_value::<LegacyServerMarker>(value) {
        Ok(legacy) => match legacy.validate() {
            Ok(()) => ServerLegacyInspection::Legacy(LegacyServerState::Marked(legacy)),
            Err(detail) => ServerLegacyInspection::DamagedCurrent { detail },
        },
        Err(err) => ServerLegacyInspection::DamagedCurrent {
            detail: format!("damaged server-identity.json marker: {err}"),
        },
    }
}

/// Positively verifies that `bytes` is a valid PKCS#8 P-256 private key and
/// returns its legacy BLAKE3 SPKI fingerprint.
fn parse_legacy_p256_pk8(bytes: &[u8]) -> std::result::Result<String, String> {
    let key_pair = KeyPair::try_from(bytes)
        .map_err(|err| format!("server-identity.pk8 is not a valid PKCS#8 private key: {err}"))?;
    if key_pair.algorithm() != &rcgen::PKCS_ECDSA_P256_SHA256 {
        return Err(format!(
            "server-identity.pk8 uses unexpected algorithm {:?}, not legacy P-256",
            key_pair.algorithm()
        ));
    }
    Ok(legacy_fingerprint(&key_pair.subject_public_key_info()))
}

/// Live/session-level trust teardown hooks shared between automatic legacy
/// retirement and explicit PQ replacement/reset/recovery.
pub(crate) trait ServerTrustTeardown: Send + Sync {
    /// Stops carrying, cuts live peer connections, discards active invites,
    /// short codes, pending offers, and in-memory WSL peer tracking.
    fn clear_live_and_pending(&self) -> Result<()>;

    /// Deletes every peer-owned subagent tree (and all descendants beneath it)
    /// while preserving ordinary sessions, historical attribution, and
    /// ADR-0107 `heard_peers` restrictions.
    ///
    /// Returns the number of peer-owned subagent trees deleted.
    fn remove_peer_owned_trees(&self, peer_ids: &[String]) -> Result<usize>;

    /// Fails every outstanding remote delegation / remote brokered subagent
    /// link (`RemoteEnding::PairingEnded`).
    ///
    /// Returns the number of remote subagent links ended.
    fn fail_remote_delegations(&self, remote_fingerprints: &[String]) -> Result<usize>;
}

/// No-op live/session teardown (for offline disk-only migration or unit tests
/// that have no live `SessionStore`).
#[derive(Default)]
pub(crate) struct OfflineTrustTeardown;

impl ServerTrustTeardown for OfflineTrustTeardown {
    fn clear_live_and_pending(&self) -> Result<()> {
        Ok(())
    }

    fn remove_peer_owned_trees(&self, _peer_ids: &[String]) -> Result<usize> {
        Ok(0)
    }

    fn fail_remote_delegations(&self, _remote_fingerprints: &[String]) -> Result<usize> {
        Ok(0)
    }
}

type LiveClearHook = Arc<dyn Fn() -> Result<()> + Send + Sync>;
type DeletedSessionSettler = Arc<dyn Fn(DeletedSession) -> Result<()> + Send + Sync>;
type EndedRemoteDelegationsSettler = Arc<dyn Fn(&[SessionId]) -> Result<()> + Send + Sync>;

/// Production-faithful [`ServerTrustTeardown`] backed by a real [`SessionStore`],
/// removing every peer-owned subagent tree (active or idle) and failing every
/// outstanding remote delegation while preserving ordinary sessions, historical
/// attribution, and ADR-0107 `heard_peers` restrictions.
///
/// Callers wire live settlement hooks via [`Self::with_deleted_session_settler`]
/// (to close active `actor_owners`, clear abandoned move destinations, reclaim
/// orphan worktree repositories, and propagate nested remote subagent deletions)
/// and [`Self::with_ended_remote_delegation_settler`] (to stop remote followers
/// and persist SQLite removal of ended remote delegation links).
pub(crate) struct SessionStoreTrustTeardown {
    sessions: SessionStore,
    on_clear_live: LiveClearHook,
    on_peer_tree_deleted: DeletedSessionSettler,
    on_remote_delegations_ended: EndedRemoteDelegationsSettler,
}

impl SessionStoreTrustTeardown {
    pub(crate) fn new(
        sessions: SessionStore,
        on_clear_live: impl Fn() -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            sessions,
            on_clear_live: Arc::new(on_clear_live),
            on_peer_tree_deleted: Arc::new(|_| Ok(())),
            on_remote_delegations_ended: Arc::new(|_| Ok(())),
        }
    }

    /// Registers a settler invoked for every [`DeletedSession`] produced when
    /// deleting a peer-owned subagent tree (closing active `actor_owners`,
    /// settling abandoned destinations, orphan worktrees, and nested remote
    /// subagents).
    pub(crate) fn with_deleted_session_settler(
        mut self,
        settler: impl Fn(DeletedSession) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.on_peer_tree_deleted = Arc::new(settler);
        self
    }

    /// Registers a settler invoked with the ended remote delegation
    /// [`SessionId`]s returned by `SessionStore::end_remote_subagents` (so live
    /// servers stop remote followers and persist SQLite removal).
    pub(crate) fn with_ended_remote_delegation_settler(
        mut self,
        settler: impl Fn(&[SessionId]) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.on_remote_delegations_ended = Arc::new(settler);
        self
    }
}

impl ServerTrustTeardown for SessionStoreTrustTeardown {
    fn clear_live_and_pending(&self) -> Result<()> {
        (self.on_clear_live)()
    }

    fn remove_peer_owned_trees(&self, _peer_ids: &[String]) -> Result<usize> {
        // When all peers are cleared, NO peer may own a subagent tree here.
        // Removing every entry from `sessions.peer_owned()` guarantees active
        // and idle peer-owned trees (and all B-local descendants) are deleted
        // even if `peers.json` was already cleared before a crash resume.
        let doomed = self.sessions.peer_owned();
        let mut deleted_trees = 0usize;
        for (session_id, owner) in doomed {
            match self.sessions.delete_owned_by_peer(session_id, &owner) {
                Ok(deleted) => {
                    (self.on_peer_tree_deleted)(deleted)?;
                    deleted_trees += 1;
                }
                Err(DeleteSessionError::SessionNotFound) => {}
                Err(err) => {
                    return Err(anyhow!(
                        "delete peer-owned subagent tree {session_id}: {err:?}"
                    ));
                }
            }
        }
        Ok(deleted_trees)
    }

    fn fail_remote_delegations(&self, _remote_fingerprints: &[String]) -> Result<usize> {
        // When all remotes are cleared, every tracked remote brokered subagent
        // must settle as failed with `RemoteEnding::PairingEnded`.
        let targets: Vec<_> = self
            .sessions
            .remote_targets()
            .into_iter()
            .map(|target| target.session_id)
            .collect();
        if targets.is_empty() {
            return Ok(0);
        }
        let ended = self
            .sessions
            .end_remote_subagents(&targets, RemoteEnding::PairingEnded);
        if !ended.is_empty() {
            (self.on_remote_delegations_ended)(&ended)?;
        }
        Ok(ended.len())
    }
}

/// Injectable durable-step observer / fault injector for testing crash
/// interruption before or after every durable step.
pub(crate) trait MigrationStepHook: Send + Sync {
    fn before_step(&self, _step: MigrationStep) -> Result<()> {
        Ok(())
    }

    fn after_step(&self, _step: MigrationStep) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct NoopStepHook;

impl MigrationStepHook for NoopStepHook {}

/// Outcome of running [`ServerLegacyMigration::run`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ServerMigrationOutcome {
    /// No legacy state found; nothing changed.
    NoActionNeeded,
    /// Already holding a valid current PQ identity; nothing changed.
    AlreadyCurrent { fingerprint: Fingerprint },
    /// Legacy trust and consent were completely retired; creation of a new PQ
    /// identity is deferred to first use.
    Retired(ServerMigrationReport),
    /// Saved state is damaged/unreadable; preserved untouched for guarded recovery.
    RefusedDamaged { detail: String },
    /// Saved state uses an unknown future format/strategy/algorithm; preserved untouched.
    RefusedUnknownFuture { detail: String },
}

/// Summary of what automatic legacy retirement cleared.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ServerMigrationReport {
    pub(crate) resumed_from_journal: bool,
    pub(crate) legacy_fingerprint: Option<String>,
    pub(crate) peers_cleared: usize,
    pub(crate) revocations_cleared: usize,
    pub(crate) remotes_cleared: usize,
    pub(crate) wsl_distros_cleared: usize,
    pub(crate) relay_logins_cleared: usize,
    pub(crate) peer_owned_trees_deleted: usize,
    pub(crate) remote_delegations_failed: usize,
    pub(crate) legacy_consent_cleared: bool,
    pub(crate) external_key_deletion_attempted: bool,
    pub(crate) external_key_deleted: bool,
}

/// Runs automatic pre-cutover legacy retirement against `data_dir` and the
/// persisted SQLite `repository`, retiring peer-owned subagent trees and
/// unsettled remote brokered subagent delegations alongside the trust files
/// (ADR-0117, Spec #1130).
pub(crate) async fn retire_legacy_state_with_repository(
    data_dir: &Path,
    repository: &crate::storage::StorageRepository,
    persisted_sessions: crate::storage::RestoredSessions,
    workspaces: std::collections::HashMap<
        crate::protocol::WorkspaceId,
        crate::storage::StoredWorkspace,
    >,
    deleter: Arc<dyn LegacyExternalKeyDeleter>,
) -> Result<ServerMigrationOutcome> {
    let remote_rows = repository
        .remote_subagents()
        .await
        .context("load recorded remote brokered subagents for legacy identity retirement")?;
    let (migration_writer, migration_storage) =
        crate::storage::StorageWriter::spawn(repository.clone());
    let migration_sessions = SessionStore::new_with_cache_declarations(
        persisted_sessions,
        migration_storage,
        Vec::new(),
        workspaces,
        None,
    );
    let taken_remote = migration_sessions.take_up_remote_subagents(remote_rows);
    let doomed_remote_ids = Arc::new(std::sync::Mutex::new(
        taken_remote
            .orphans
            .into_iter()
            .map(|row| row.session_id)
            .collect::<Vec<SessionId>>(),
    ));
    let deleted_remote_collector = Arc::clone(&doomed_remote_ids);
    let ended_remote_collector = Arc::clone(&doomed_remote_ids);
    let teardown = Arc::new(
        SessionStoreTrustTeardown::new(migration_sessions, || Ok(()))
            .with_deleted_session_settler(move |deleted| {
                deleted_remote_collector
                    .lock()
                    .expect("ended remote delegations lock not poisoned")
                    .extend(
                        deleted
                            .remote_subagents
                            .into_iter()
                            .map(|row| row.session_id),
                    );
                Ok(())
            })
            .with_ended_remote_delegation_settler(move |ended| {
                ended_remote_collector
                    .lock()
                    .expect("ended remote delegations lock not poisoned")
                    .extend_from_slice(ended);
                Ok(())
            }),
    );
    let outcome = ServerLegacyMigration::new(data_dir.to_path_buf(), teardown, deleter)
        .run()
        .context("retire pre-cutover legacy server identity state")?;
    let _ = migration_writer.shutdown().await;
    if matches!(outcome, ServerMigrationOutcome::Retired(_)) {
        let forgotten: std::collections::HashSet<SessionId> = std::mem::take(
            &mut *doomed_remote_ids
                .lock()
                .expect("ended remote delegations lock not poisoned"),
        )
        .into_iter()
        .collect();
        for ended_id in forgotten {
            let _ = repository.forget_remote_subagent(ended_id).await;
        }
    }
    Ok(outcome)
}

/// Crash-resumable automatic legacy retirement coordinator for a Server's
/// `data_dir`.
pub(crate) struct ServerLegacyMigration {
    data_dir: PathBuf,
    teardown: Arc<dyn ServerTrustTeardown>,
    key_deleter: Arc<dyn LegacyExternalKeyDeleter>,
    write_file: AtomicFileWriter,
    hook: Arc<dyn MigrationStepHook>,
}

impl ServerLegacyMigration {
    pub(crate) fn new(
        data_dir: PathBuf,
        teardown: Arc<dyn ServerTrustTeardown>,
        key_deleter: Arc<dyn LegacyExternalKeyDeleter>,
    ) -> Self {
        Self {
            data_dir,
            teardown,
            key_deleter,
            write_file: Arc::new(replace_private_file),
            hook: Arc::new(NoopStepHook),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn with_writer(mut self, write_file: AtomicFileWriter) -> Self {
        self.write_file = write_file;
        self
    }

    pub(crate) fn with_step_hook(mut self, hook: Arc<dyn MigrationStepHook>) -> Self {
        self.hook = hook;
        self
    }

    /// Inspects `data_dir` and, ONLY if positively identified legacy state (or
    /// an interrupted legacy migration journal) is present, retires it in
    /// crash-resumable order without contacting any peer, remote, or relay.
    pub(crate) fn run(&self) -> Result<ServerMigrationOutcome> {
        let legacy_state = match inspect_server_legacy_state(&self.data_dir)? {
            ServerLegacyInspection::Clean => return Ok(ServerMigrationOutcome::NoActionNeeded),
            ServerLegacyInspection::CurrentIdentity(validated) => {
                return Ok(ServerMigrationOutcome::AlreadyCurrent {
                    fingerprint: validated.fingerprint,
                });
            }
            ServerLegacyInspection::DamagedCurrent { detail } => {
                return Ok(ServerMigrationOutcome::RefusedDamaged { detail });
            }
            ServerLegacyInspection::UnknownFuture { detail } => {
                return Ok(ServerMigrationOutcome::RefusedUnknownFuture { detail });
            }
            ServerLegacyInspection::Legacy(state) => state,
        };

        let journal_path = self.data_dir.join(LEGACY_MIGRATION_JOURNAL_FILE);
        let (mut journal, resumed_from_journal) = match legacy_state {
            LegacyServerState::Interrupted(journal) => (journal, true),
            LegacyServerState::Marked(marker) => {
                let captured_peer_ids = read_peer_ids_from_disk(&self.data_dir)?;
                let captured_remote_fingerprints =
                    read_remote_fingerprints_from_disk(&self.data_dir)?;
                let had_pk8_file = self.data_dir.join(LEGACY_KEY_FILE).exists();
                let journal = ServerMigrationJournal {
                    version: MIGRATION_JOURNAL_VERSION,
                    legacy_fingerprint: Some(marker.fingerprint().to_owned()),
                    external_key: marker.external_key_ref(),
                    had_pk8_file,
                    captured_peer_ids,
                    captured_remote_fingerprints,
                    completed_steps: Vec::new(),
                };
                (journal, false)
            }
            LegacyServerState::UnmarkedPk8 { fingerprint } => {
                let captured_peer_ids = read_peer_ids_from_disk(&self.data_dir)?;
                let captured_remote_fingerprints =
                    read_remote_fingerprints_from_disk(&self.data_dir)?;
                let journal = ServerMigrationJournal {
                    version: MIGRATION_JOURNAL_VERSION,
                    legacy_fingerprint: Some(fingerprint),
                    external_key: None,
                    had_pk8_file: true,
                    captured_peer_ids,
                    captured_remote_fingerprints,
                    completed_steps: Vec::new(),
                };
                (journal, false)
            }
            LegacyServerState::LegacyConsentOnly => {
                let captured_peer_ids = read_peer_ids_from_disk(&self.data_dir)?;
                let captured_remote_fingerprints =
                    read_remote_fingerprints_from_disk(&self.data_dir)?;
                let journal = ServerMigrationJournal {
                    version: MIGRATION_JOURNAL_VERSION,
                    legacy_fingerprint: None,
                    external_key: None,
                    had_pk8_file: false,
                    captured_peer_ids,
                    captured_remote_fingerprints,
                    completed_steps: Vec::new(),
                };
                (journal, false)
            }
        };

        let mut report = ServerMigrationReport {
            resumed_from_journal,
            legacy_fingerprint: journal.legacy_fingerprint.clone(),
            ..ServerMigrationReport::default()
        };

        // Step 1: Persist durable migration journal before touching any trust file.
        if !journal.is_completed(MigrationStep::WriteJournal) {
            self.hook.before_step(MigrationStep::WriteJournal)?;
            journal.mark_completed(MigrationStep::WriteJournal);
            journal.write_with(&journal_path, &self.write_file)?;
            self.hook.after_step(MigrationStep::WriteJournal)?;
        }

        // Step 2: ALWAYS run in-memory live teardown on every run and every
        // journal resume (never gate on `journal.is_completed`), so in-memory
        // peer connections, invites, short codes, and pending offers in a
        // restarted process are cleared unconditionally.
        self.hook.before_step(MigrationStep::ClearLivePending)?;
        self.teardown.clear_live_and_pending()?;
        if !journal.is_completed(MigrationStep::ClearLivePending) {
            journal.mark_completed(MigrationStep::ClearLivePending);
            journal.write_with(&journal_path, &self.write_file)?;
        }
        self.hook.after_step(MigrationStep::ClearLivePending)?;

        // Step 3: Clear `peers.json` (peers, grants, pending held offers) and delete
        // peer-owned subagent trees (preserving ordinary sessions, history, and ADR-0107).
        let captured_peer_ids = journal.captured_peer_ids.clone();
        self.run_step(MigrationStep::ClearPeers, &mut journal, || {
            report.peers_cleared = clear_peers_file(&self.data_dir, &self.write_file)?;
            report.peer_owned_trees_deleted =
                self.teardown.remove_peer_owned_trees(&captured_peer_ids)?;
            Ok(())
        })?;

        // Step 4: Clear `revoked-peers.json`.
        self.run_step(MigrationStep::ClearRevocations, &mut journal, || {
            report.revocations_cleared = clear_revocations_file(&self.data_dir, &self.write_file)?;
            Ok(())
        })?;

        // Step 5: Clear `remotes.json` (remotes, pending made offers) and fail
        // outstanding remote delegations.
        let captured_remote_fingerprints = journal.captured_remote_fingerprints.clone();
        self.run_step(MigrationStep::ClearRemotes, &mut journal, || {
            report.remotes_cleared = clear_remotes_file(&self.data_dir, &self.write_file)?;
            report.remote_delegations_failed = self
                .teardown
                .fail_remote_delegations(&captured_remote_fingerprints)?;
            Ok(())
        })?;

        // Step 6: Clear identity-bound WSL state (`wsl-distros.json`), preserving
        // serving preference (`wsl-serving.json`).
        self.run_step(MigrationStep::ClearWslDistros, &mut journal, || {
            report.wsl_distros_cleared = clear_wsl_distros_file(&self.data_dir, &self.write_file)?;
            Ok(())
        })?;

        // Step 7: Clear local relay logins in `relays.json`, preserving relay
        // addresses, configuration pins, and serving preferences (`serve_through`).
        self.run_step(MigrationStep::ClearRelayLogins, &mut journal, || {
            report.relay_logins_cleared =
                clear_relay_logins_file(&self.data_dir, &self.write_file)?;
            Ok(())
        })?;

        // Step 8: Clear pre-break software fallback consent in `server-identity-policy.json`.
        self.run_step(MigrationStep::ClearLegacyConsent, &mut journal, || {
            report.legacy_consent_cleared =
                clear_legacy_consent_file(&self.data_dir, &self.write_file)?;
            Ok(())
        })?;

        // Step 9: Remove legacy key file (`server-identity.pk8`) and legacy marker
        // (`server-identity.json`) ONLY AFTER every local trust store above is cleared.
        self.run_step(
            MigrationStep::RemoveLegacyIdentityFiles,
            &mut journal,
            || {
                remove_file_if_present(&self.data_dir.join(LEGACY_KEY_FILE))?;
                remove_file_if_present(&self.data_dir.join(IDENTITY_MARKER_FILE))?;
                Ok(())
            },
        )?;

        // Step 10: Best-effort delete legacy external key material (never fails migration).
        let external_key = journal.external_key;
        self.run_step(MigrationStep::DeleteLegacyExternalKey, &mut journal, || {
            if let Some(key_ref) = external_key {
                report.external_key_deletion_attempted = true;
                match self.key_deleter.delete_legacy_key(key_ref) {
                    Ok(()) => report.external_key_deleted = true,
                    Err(err) => {
                        tracing::warn!(
                            "best-effort deletion of legacy server identity key ({key_ref:?}) \
                             failed during migration: {err:#}"
                        );
                    }
                }
            }
            Ok(())
        })?;

        // Step 11: Finalize by removing the migration journal. Creation of a new
        // PQ identity stays deferred to first use.
        self.hook.before_step(MigrationStep::RemoveJournal)?;
        remove_file_if_present(&journal_path)?;
        self.hook.after_step(MigrationStep::RemoveJournal)?;

        Ok(ServerMigrationOutcome::Retired(report))
    }

    fn run_step(
        &self,
        step: MigrationStep,
        journal: &mut ServerMigrationJournal,
        action: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if journal.is_completed(step) {
            return Ok(());
        }
        self.hook.before_step(step)?;
        action()?;
        journal.mark_completed(step);
        journal.write_with(
            &self.data_dir.join(LEGACY_MIGRATION_JOURNAL_FILE),
            &self.write_file,
        )?;
        self.hook.after_step(step)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Shared durable trust-store helpers (reused by `pq_replacement.rs`)
// ---------------------------------------------------------------------------

/// Reads peer IDs from `data_dir/peers.json` (returning empty when absent).
pub(crate) fn read_peer_ids_from_disk(data_dir: &Path) -> Result<Vec<String>> {
    let path = data_dir.join(PEERS_FILE);
    let entries = read_json_array_or_empty(&path)?;
    Ok(entries
        .iter()
        .filter_map(|entry| {
            entry
                .get("id")
                .or_else(|| entry.get("fingerprint"))
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned)
        })
        .collect())
}

/// Reads remote fingerprints from `data_dir/remotes.json` (returning empty when absent).
pub(crate) fn read_remote_fingerprints_from_disk(data_dir: &Path) -> Result<Vec<String>> {
    let path = data_dir.join(REMOTES_FILE);
    let entries = read_json_array_or_empty(&path)?;
    Ok(entries
        .iter()
        .filter_map(|entry| {
            entry
                .get("fingerprint")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned)
        })
        .collect())
}

/// Reads remote names and fingerprints from `data_dir/remotes.json` (excluding uncommitted).
pub(crate) fn read_committed_remotes_from_disk(data_dir: &Path) -> Result<Vec<(String, String)>> {
    let path = data_dir.join(REMOTES_FILE);
    let entries = read_json_array_or_empty(&path)?;
    Ok(entries
        .iter()
        .filter(|entry| {
            !entry
                .get("uncommitted")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        })
        .filter_map(|entry| {
            let name = entry.get("name")?.as_str()?.to_owned();
            let fp = entry
                .get("fingerprint")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Some((name, fp))
        })
        .collect())
}

/// Reads logged-in relay addresses from `data_dir/relays.json`.
pub(crate) fn read_logged_in_relays_from_disk(data_dir: &Path) -> Result<Vec<String>> {
    let path = data_dir.join(RELAYS_FILE);
    let entries = read_json_array_or_empty(&path)?;
    Ok(entries
        .iter()
        .filter(|entry| {
            entry
                .get("logged_in")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        })
        .filter_map(|entry| {
            entry
                .get("address")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned)
        })
        .collect())
}

/// Clears `data_dir/peers.json` (peers, grants, and pending held offers) and
/// returns the count of entries removed.
pub(crate) fn clear_peers_file(data_dir: &Path, write_file: &AtomicFileWriter) -> Result<usize> {
    clear_json_array_file(&data_dir.join(PEERS_FILE), write_file)
}

/// Clears `data_dir/revoked-peers.json` and returns the count of tombstones removed.
pub(crate) fn clear_revocations_file(
    data_dir: &Path,
    write_file: &AtomicFileWriter,
) -> Result<usize> {
    clear_json_array_file(&data_dir.join(REVOKED_PEERS_FILE), write_file)
}

/// Clears `data_dir/remotes.json` (remotes and pending made offers) and returns
/// the count of entries removed.
pub(crate) fn clear_remotes_file(data_dir: &Path, write_file: &AtomicFileWriter) -> Result<usize> {
    clear_json_array_file(&data_dir.join(REMOTES_FILE), write_file)
}

/// Clears identity-bound WSL distro records in `data_dir/wsl-distros.json`
/// while leaving `wsl-serving.json` (the serving preference) completely intact.
pub(crate) fn clear_wsl_distros_file(
    data_dir: &Path,
    write_file: &AtomicFileWriter,
) -> Result<usize> {
    let _ = WSL_SERVING_FILE; // Serving preference is intentionally preserved.
    clear_json_array_file(&data_dir.join(WSL_DISTROS_FILE), write_file)
}

/// Clears local relay logins in `data_dir/relays.json` while preserving every
/// relay entry's address, `serve_through` preference, and any unknown fields.
///
/// Clears both pre-cutover (`logged_in`, `login_needed`, `untold_lapse`,
/// `given_notice`) and post-cutover (`login_fingerprint`) login fields.
pub(crate) fn clear_relay_logins_file(
    data_dir: &Path,
    write_file: &AtomicFileWriter,
) -> Result<usize> {
    let path = data_dir.join(RELAYS_FILE);
    let mut entries = match read_json_array_if_present(&path)? {
        Some(entries) => entries,
        None => return Ok(0),
    };
    let mut logins_cleared = 0usize;
    let mut changed = false;
    for entry in &mut entries {
        let Some(obj) = entry.as_object_mut() else {
            return Err(anyhow!(
                "relay record in {} must be a JSON object",
                path.display()
            ));
        };
        let was_logged_in = obj
            .get("logged_in")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if was_logged_in {
            logins_cleared += 1;
            obj.insert("logged_in".to_owned(), serde_json::Value::Bool(false));
            changed = true;
        }
        if obj
            .get("login_needed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            obj.insert("login_needed".to_owned(), serde_json::Value::Bool(false));
            changed = true;
        }
        for key in ["login_fingerprint", "untold_lapse", "given_notice"] {
            if obj.remove(key).is_some() {
                changed = true;
            }
        }
    }
    if changed {
        let mut encoded = serde_json::to_vec_pretty(&entries)
            .with_context(|| format!("encode {}", path.display()))?;
        encoded.push(b'\n');
        write_file(&path, &encoded).with_context(|| format!("write {}", path.display()))?;
    }
    Ok(logins_cleared)
}

/// Strips pre-break software fallback consent and dismissed notice keys from
/// `data_dir/server-identity-policy.json`, resetting software consent to none
/// while preserving any genuinely unknown future fields.
pub(crate) fn clear_legacy_consent_file(
    data_dir: &Path,
    write_file: &AtomicFileWriter,
) -> Result<bool> {
    let path = PqIdentityPolicy::path(data_dir);
    let raw = match fs::read(&path) {
        Ok(bytes) => {
            protect_current_user_file(&path)?;
            bytes
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(err).with_context(|| format!("read {}", path.display()));
        }
    };
    let value: serde_json::Value =
        serde_json::from_slice(&raw).with_context(|| format!("decode {}", path.display()))?;
    let Some(obj) = value.as_object() else {
        return Err(anyhow!(
            "server identity policy {} must be a JSON object",
            path.display()
        ));
    };
    let had_legacy = obj.contains_key("allow_software")
        || obj.contains_key("dismissed_software_notice_fingerprint");
    let mut cleaned = PqIdentityPolicy::default();
    for (k, v) in obj {
        if !matches!(
            k.as_str(),
            "allow_software"
                | "dismissed_software_notice_fingerprint"
                | "software_consent"
                | "dismissed_upgrades"
        ) {
            cleaned.later.insert(k.clone(), v.clone());
        }
    }
    cleaned.write_with(data_dir, |p, bytes| write_file(p, bytes))?;
    Ok(had_legacy)
}

fn read_json_array_if_present(path: &Path) -> Result<Option<Vec<serde_json::Value>>> {
    match fs::read(path) {
        Ok(bytes) => {
            protect_current_user_file(path)?;
            let parsed: Vec<serde_json::Value> = serde_json::from_slice(&bytes)
                .with_context(|| format!("decode {}", path.display()))?;
            Ok(Some(parsed))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
    }
}

fn read_json_array_or_empty(path: &Path) -> Result<Vec<serde_json::Value>> {
    Ok(read_json_array_if_present(path)?.unwrap_or_default())
}

fn clear_json_array_file(path: &Path, write_file: &AtomicFileWriter) -> Result<usize> {
    let Some(entries) = read_json_array_if_present(path)? else {
        return Ok(0);
    };
    let count = entries.len();
    if count > 0 {
        write_file(path, b"[]\n").with_context(|| format!("clear {}", path.display()))?;
    }
    Ok(count)
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("delete {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use serde_json::{Value, json};
    use shaman_identity::{IdentityKind, IdentitySigner, SoftwareMlDsa87Signer};

    use super::*;
    use crate::{
        ansi::NormalizedText,
        protocol::{
            AdmitPromptRequest, AgentSelection, ApprovalPosture, Author, ClaudePermissionMode,
            CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelId, PeerCapability,
            PostureCeiling, PromptDelivery, PromptId, ProviderId, RemoteParent, ResolvedWorkspace,
            SessionId, SettingsSnapshot, SpawnerForgeReach, TurnId, Workspace,
        },
        serving::{
            hardware::LinuxTpmParentSrk,
            identity_marker::{IdentityMarker, StorageReference},
            wsl::{WslServingState, read_wsl_serving_state, write_wsl_serving_state},
        },
        sessions::{
            BrokeredLocation, BrokeredSpawn, Inherited, PeerBeginning, PeerCeilings, PeerSelection,
            PeerSpawn, RemoteSpawned, SessionStore, StoreOutcome,
        },
        storage::{RestoredSessions, StorageRepository, StorageWriter},
        wsl::{WslDistroRecord, WslDistroStore},
    };

    #[derive(Default)]
    struct SpyKeyDeleter {
        deleted: Mutex<Vec<LegacyExternalKeyRef>>,
        fail: AtomicBool,
    }

    impl LegacyExternalKeyDeleter for SpyKeyDeleter {
        fn delete_legacy_key(&self, key_ref: LegacyExternalKeyRef) -> Result<()> {
            self.deleted.lock().unwrap().push(key_ref);
            if self.fail.load(Ordering::SeqCst) {
                anyhow::bail!("simulated external store unavailable");
            }
            Ok(())
        }
    }

    struct InterruptAtStep {
        target: MigrationStep,
        after: bool,
        fired: AtomicBool,
    }

    impl InterruptAtStep {
        fn before(target: MigrationStep) -> Arc<Self> {
            Arc::new(Self {
                target,
                after: false,
                fired: AtomicBool::new(false),
            })
        }

        fn after(target: MigrationStep) -> Arc<Self> {
            Arc::new(Self {
                target,
                after: true,
                fired: AtomicBool::new(false),
            })
        }
    }

    impl MigrationStepHook for InterruptAtStep {
        fn before_step(&self, step: MigrationStep) -> Result<()> {
            if !self.after && step == self.target && !self.fired.swap(true, Ordering::SeqCst) {
                anyhow::bail!("simulated crash before {step:?}");
            }
            Ok(())
        }

        fn after_step(&self, step: MigrationStep) -> Result<()> {
            if self.after && step == self.target && !self.fired.swap(true, Ordering::SeqCst) {
                anyhow::bail!("simulated crash after {step:?}");
            }
            Ok(())
        }
    }

    fn legacy_fp(byte: u8) -> String {
        Fingerprint::from_bytes([byte; 32]).to_hex()
    }

    fn write_json(path: &Path, value: &Value) {
        let bytes = serde_json::to_vec_pretty(value).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn seed_full_legacy_dir(dir: &Path, marker_json: Option<Value>, write_pk8: bool) {
        if let Some(marker) = marker_json {
            write_json(&dir.join(IDENTITY_MARKER_FILE), &marker);
        }
        if write_pk8 {
            let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
            fs::write(dir.join(LEGACY_KEY_FILE), key.serialize_der()).unwrap();
        }
        // Peers with grants and a pending held pair-back offer.
        write_json(
            &dir.join(PEERS_FILE),
            &json!([
                {
                    "id": legacy_fp(0x11),
                    "public_key": [1, 2, 3],
                    "name": "laptop",
                    "offer": {
                        "id": "00000000-0000-4000-8000-000000000001",
                        "made_at": 1700000000,
                        "standing": "waiting",
                        "notice": "untold"
                    },
                    "arrived_via_wsl": true,
                    "capabilities": ["sessions:read", "sessions:operate", "agents:remote"],
                    "posture_ceiling": "unrestricted"
                }
            ]),
        );
        // Revocation tombstones.
        write_json(&dir.join(REVOKED_PEERS_FILE), &json!([legacy_fp(0x22)]));
        // Remotes with a pending made pair-back offer.
        write_json(
            &dir.join(REMOTES_FILE),
            &json!([
                {
                    "name": "workstation",
                    "fingerprint": legacy_fp(0x33),
                    "ways": [{"direct": "192.168.1.20:7777"}],
                    "public_key": [4, 5, 6],
                    "offer": {
                        "id": "00000000-0000-4000-8000-000000000002",
                        "made_at": 1700000000,
                        "withdrawn": false
                    }
                }
            ]),
        );
        // Identity-bound WSL distro records (`wsl-distros.json`) AND serving preference (`wsl-serving.json`).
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
                port: Some(0x5349_0042),
            },
        )
        .unwrap();
        // Relays: address, serve_through preference, unknown field, AND legacy login state.
        write_json(
            &dir.join(RELAYS_FILE),
            &json!([
                {
                    "address": "https://relay.example.com",
                    "logged_in": true,
                    "login_needed": true,
                    "serve_through": true,
                    "untold_lapse": "00000000-0000-4000-8000-000000000009",
                    "future_relay_pref": "keep-me"
                },
                {
                    "address": "https://relay2.example.com",
                    "logged_in": false,
                    "serve_through": false
                }
            ]),
        );
        // Pre-break legacy software consent + unknown future field.
        write_json(
            &PqIdentityPolicy::path(dir),
            &json!({
                "allow_software": "file",
                "dismissed_software_notice_fingerprint": legacy_fp(0x44),
                "future_policy_key": 99
            }),
        );
        // Settings & configuration pins (`shaman.json` / `shaman.jsonc` with `serving.relays`).
        let settings_json =
            br#"{"serving":{"enabled":true,"relays":["https://relay.example.com"]}}"#;
        let settings_jsonc =
            br#"// user config\n{"serving":{"enabled":true,"relays":["https://relay.example.com"]}}"#;
        fs::write(dir.join("shaman.json"), settings_json).unwrap();
        fs::write(dir.join("shaman.jsonc"), settings_jsonc).unwrap();
    }

    #[test]
    fn positively_identifies_all_marked_legacy_variants_and_unmarked_pk8() {
        let fp = legacy_fp(0xaa);
        let item = ItemId::random();
        let marked_cases = vec![
            json!({ "kept_in": "system_store", "item": item, "fingerprint": fp }),
            json!({ "kept_in": "file", "fingerprint": fp }),
            json!({ "kept_in": "macos_secure_enclave", "item": item, "fingerprint": fp }),
            json!({ "kept_in": "windows_tpm", "item": item, "fingerprint": fp }),
            json!({
                "kept_in": "linux_tpm",
                "parent_srk": LinuxTpmParentSrk::Persistent0x81000001,
                "private_blob": "AQID",
                "public_blob": "BAUG",
                "fingerprint": fp
            }),
        ];
        for marker in marked_cases {
            let dir = tempfile::tempdir().unwrap();
            write_json(&dir.path().join(IDENTITY_MARKER_FILE), &marker);
            assert!(
                matches!(
                    inspect_server_legacy_state(dir.path()).unwrap(),
                    ServerLegacyInspection::Legacy(LegacyServerState::Marked(_))
                ),
                "expected legacy marked for {marker}"
            );
        }

        // Unmarked pre-ADR-0050 P-256 `server-identity.pk8`.
        let dir = tempfile::tempdir().unwrap();
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        fs::write(dir.path().join(LEGACY_KEY_FILE), key.serialize_der()).unwrap();
        assert!(matches!(
            inspect_server_legacy_state(dir.path()).unwrap(),
            ServerLegacyInspection::Legacy(LegacyServerState::UnmarkedPk8 { .. })
        ));
    }

    #[test]
    fn never_mistakes_damaged_current_or_unknown_future_markers_for_legacy() {
        let (raw_signer, _) = SoftwareMlDsa87Signer::generate().unwrap();
        let signer = IdentitySigner::new(raw_signer);
        let current_marker = IdentityMarker::new(
            IdentityKind::SoftwareMlDsa87,
            signer.fingerprint(),
            StorageReference::SoftwareFile {
                file_name: "server-identity-test.seed".to_owned(),
            },
        )
        .unwrap();

        // 1. Valid current PQ marker -> AlreadyCurrent, untouched.
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(IDENTITY_MARKER_FILE),
            current_marker.to_json_bytes().unwrap(),
        )
        .unwrap();
        write_json(&dir.path().join(PEERS_FILE), &json!([{"id": legacy_fp(1)}]));
        let migration = ServerLegacyMigration::new(
            dir.path().to_path_buf(),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopLegacyExternalKeyDeleter),
        );
        assert_eq!(
            migration.run().unwrap(),
            ServerMigrationOutcome::AlreadyCurrent {
                fingerprint: signer.fingerprint()
            }
        );
        assert_eq!(
            read_json(&dir.path().join(PEERS_FILE)),
            json!([{"id": legacy_fp(1)}])
        );

        // 2. Damaged current PQ markers (corrupt JSON, truncated, bad hex, unknown field, corrupt .pk8).
        let damaged_cases: Vec<Vec<u8>> = vec![
            b"{not valid json".to_vec(),
            b"[]".to_vec(),
            serde_json::to_vec(&json!({
                "format": 1,
                "strategy": "software",
                "algorithm": "ml_dsa_87",
                "fingerprint": "not-hex",
                "storage": { "kind": "software_file", "file_name": "a.seed" }
            }))
            .unwrap(),
            serde_json::to_vec(&json!({
                "format": 1,
                "strategy": "software",
                "algorithm": "ml_dsa_87",
                "fingerprint": signer.fingerprint().to_hex(),
                "storage": { "kind": "software_file", "file_name": "a.seed" },
                "unexpected": true
            }))
            .unwrap(),
            // Damaged legacy marker (bad fingerprint / unknown kept_in) is NOT blindly retired either.
            serde_json::to_vec(&json!({
                "kept_in": "file",
                "fingerprint": "corrupt-fp"
            }))
            .unwrap(),
            serde_json::to_vec(&json!({
                "kept_in": "unknown_backend",
                "fingerprint": legacy_fp(9)
            }))
            .unwrap(),
        ];
        for bytes in damaged_cases {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(IDENTITY_MARKER_FILE), &bytes).unwrap();
            write_json(&dir.path().join(PEERS_FILE), &json!([{"id": legacy_fp(2)}]));
            let outcome = ServerLegacyMigration::new(
                dir.path().to_path_buf(),
                Arc::new(OfflineTrustTeardown),
                Arc::new(NoopLegacyExternalKeyDeleter),
            )
            .run()
            .unwrap();
            assert!(
                matches!(outcome, ServerMigrationOutcome::RefusedDamaged { .. }),
                "damaged marker must not be retired: got {outcome:?}"
            );
            assert_eq!(
                read_json(&dir.path().join(PEERS_FILE)),
                json!([{"id": legacy_fp(2)}]),
                "damaged current state must preserve peers untouched"
            );
            assert!(dir.path().join(IDENTITY_MARKER_FILE).exists());
        }

        // 3. Unknown future format / strategy / algorithm / storage kind -> RefusedUnknownFuture.
        let future_cases = vec![
            json!({ "format": 2, "strategy": "hardware", "algorithm": "ml_dsa_87" }),
            json!({
                "format": 1,
                "strategy": "quantum_future",
                "algorithm": "ml_dsa_87",
                "fingerprint": signer.fingerprint().to_hex(),
                "storage": { "kind": "software_file", "file_name": "a.seed" }
            }),
            json!({
                "format": 1,
                "strategy": "hardware",
                "algorithm": "ml_dsa_99",
                "fingerprint": signer.fingerprint().to_hex(),
                "storage": { "kind": "macos_secure_enclave", "item": ItemId::random(), "envelope_checksum": legacy_fp(1) }
            }),
            json!({
                "format": 1,
                "strategy": "hardware",
                "algorithm": "ml_dsa_87",
                "fingerprint": signer.fingerprint().to_hex(),
                "storage": { "kind": "future_tpm_mldsa" }
            }),
        ];
        for future in future_cases {
            let dir = tempfile::tempdir().unwrap();
            write_json(&dir.path().join(IDENTITY_MARKER_FILE), &future);
            write_json(&dir.path().join(PEERS_FILE), &json!([{"id": legacy_fp(3)}]));
            let outcome = ServerLegacyMigration::new(
                dir.path().to_path_buf(),
                Arc::new(OfflineTrustTeardown),
                Arc::new(NoopLegacyExternalKeyDeleter),
            )
            .run()
            .unwrap();
            assert!(
                matches!(outcome, ServerMigrationOutcome::RefusedUnknownFuture { .. }),
                "future marker {future} must be refused as unknown future, got {outcome:?}"
            );
            assert_eq!(
                read_json(&dir.path().join(PEERS_FILE)),
                json!([{"id": legacy_fp(3)}])
            );
        }

        // 4. Corrupt unmarked `server-identity.pk8` -> RefusedDamaged.
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(LEGACY_KEY_FILE), b"corrupt-der-bytes").unwrap();
        write_json(&dir.path().join(PEERS_FILE), &json!([{"id": legacy_fp(4)}]));
        let outcome = ServerLegacyMigration::new(
            dir.path().to_path_buf(),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopLegacyExternalKeyDeleter),
        )
        .run()
        .unwrap();
        assert!(matches!(
            outcome,
            ServerMigrationOutcome::RefusedDamaged { .. }
        ));
        assert!(dir.path().join(LEGACY_KEY_FILE).exists());
        assert_eq!(
            read_json(&dir.path().join(PEERS_FILE)),
            json!([{"id": legacy_fp(4)}])
        );
    }

    #[test]
    fn retires_marked_legacy_trust_preserving_relay_addresses_serving_prefs_and_deferring_creation()
    {
        let dir = tempfile::tempdir().unwrap();
        let item = ItemId::random();
        let fp = legacy_fp(0x55);
        seed_full_legacy_dir(
            dir.path(),
            Some(json!({ "kept_in": "system_store", "item": item, "fingerprint": fp })),
            false,
        );

        // External key deletion fails -> migration still completes best-effort!
        let deleter = Arc::new(SpyKeyDeleter::default());
        deleter.fail.store(true, Ordering::SeqCst);

        let outcome = ServerLegacyMigration::new(
            dir.path().to_path_buf(),
            Arc::new(OfflineTrustTeardown),
            deleter.clone(),
        )
        .run()
        .unwrap();

        let ServerMigrationOutcome::Retired(report) = outcome else {
            panic!("expected Retired, got {outcome:?}");
        };
        assert!(!report.resumed_from_journal);
        assert_eq!(report.legacy_fingerprint.as_deref(), Some(fp.as_str()));
        assert_eq!(report.peers_cleared, 1);
        assert_eq!(report.revocations_cleared, 1);
        assert_eq!(report.remotes_cleared, 1);
        assert_eq!(report.wsl_distros_cleared, 1);
        assert_eq!(report.relay_logins_cleared, 1);
        assert!(report.legacy_consent_cleared);
        assert!(report.external_key_deletion_attempted);
        assert!(!report.external_key_deleted);
        assert_eq!(
            *deleter.deleted.lock().unwrap(),
            vec![LegacyExternalKeyRef::SystemStore { item }]
        );

        // All local trust cleared, legacy marker & journal removed, NO new PQ identity minted!
        assert_eq!(read_json(&dir.path().join(PEERS_FILE)), json!([]));
        assert_eq!(read_json(&dir.path().join(REVOKED_PEERS_FILE)), json!([]));
        assert_eq!(read_json(&dir.path().join(REMOTES_FILE)), json!([]));
        assert_eq!(read_json(&dir.path().join(WSL_DISTROS_FILE)), json!([]));
        assert!(!dir.path().join(IDENTITY_MARKER_FILE).exists());
        assert!(!dir.path().join(LEGACY_MIGRATION_JOURNAL_FILE).exists());

        // Relay addresses & serve_through preferences preserved; logins & lapses cleared!
        let relays = read_json(&dir.path().join(RELAYS_FILE));
        assert_eq!(
            relays,
            json!([
                {
                    "address": "https://relay.example.com",
                    "logged_in": false,
                    "login_needed": false,
                    "serve_through": true,
                    "future_relay_pref": "keep-me"
                },
                {
                    "address": "https://relay2.example.com",
                    "logged_in": false,
                    "serve_through": false
                }
            ])
        );

        // WSL serving preference preserved!
        assert_eq!(
            read_wsl_serving_state(dir.path()).unwrap(),
            WslServingState {
                enabled: true,
                port: Some(0x5349_0042),
            }
        );

        // Settings (`shaman.json` / `shaman.jsonc`) and `serving.relays` config pins preserved!
        assert_eq!(
            read_json(&dir.path().join("shaman.json")),
            json!({"serving": {"enabled": true, "relays": ["https://relay.example.com"]}})
        );
        assert!(
            fs::read_to_string(dir.path().join("shaman.jsonc"))
                .unwrap()
                .contains("https://relay.example.com")
        );

        // Pre-break software consent cleared; unknown future policy field preserved!
        let policy_raw = read_json(&PqIdentityPolicy::path(dir.path()));
        assert!(policy_raw.get("allow_software").is_none());
        assert!(
            policy_raw
                .get("dismissed_software_notice_fingerprint")
                .is_none()
        );
        assert_eq!(policy_raw.get("future_policy_key"), Some(&json!(99)));
        let pq_policy = PqIdentityPolicy::read(dir.path()).unwrap();
        assert!(!pq_policy.software_consent.system);
        assert!(!pq_policy.software_consent.file);
        assert!(pq_policy.dismissed_upgrades.is_empty());

        // Second run is a clean no-op.
        let second = ServerLegacyMigration::new(
            dir.path().to_path_buf(),
            Arc::new(OfflineTrustTeardown),
            deleter,
        )
        .run()
        .unwrap();
        assert_eq!(second, ServerMigrationOutcome::NoActionNeeded);
    }

    #[test]
    fn interrupts_and_resumes_safely_before_and_after_every_durable_step() {
        for &step in &MigrationStep::ALL_IN_ORDER {
            for after in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let item = ItemId::random();
                let fp = legacy_fp(0x77);
                seed_full_legacy_dir(
                    dir.path(),
                    Some(
                        json!({ "kept_in": "macos_secure_enclave", "item": item, "fingerprint": fp }),
                    ),
                    true,
                );
                let deleter = Arc::new(SpyKeyDeleter::default());
                let hook = if after {
                    InterruptAtStep::after(step)
                } else {
                    InterruptAtStep::before(step)
                };

                // Run 1: crashes at the injected durable step.
                let first_err = ServerLegacyMigration::new(
                    dir.path().to_path_buf(),
                    Arc::new(OfflineTrustTeardown),
                    deleter.clone(),
                )
                .with_step_hook(hook)
                .run()
                .expect_err(&format!(
                    "expected crash {} {step:?}",
                    if after { "after" } else { "before" }
                ));
                assert!(first_err.to_string().contains("simulated crash"));

                // Invariant check at interruption point:
                // BEFORE `RemoveLegacyIdentityFiles` completes, the legacy marker MUST still
                // exist, so no new PQ identity can ever attach to uncleared trust!
                let marker_removed_step = step == MigrationStep::RemoveLegacyIdentityFiles && after
                    || matches!(
                        step,
                        MigrationStep::DeleteLegacyExternalKey | MigrationStep::RemoveJournal
                    );
                if !marker_removed_step {
                    assert!(
                        dir.path().join(IDENTITY_MARKER_FILE).exists(),
                        "legacy marker must remain before RemoveLegacyIdentityFiles (interrupted {} {step:?})",
                        if after { "after" } else { "before" }
                    );
                } else {
                    // Once marker is removed, EVERY local trust file is ALREADY cleared!
                    assert_eq!(read_json(&dir.path().join(PEERS_FILE)), json!([]));
                    assert_eq!(read_json(&dir.path().join(REVOKED_PEERS_FILE)), json!([]));
                    assert_eq!(read_json(&dir.path().join(REMOTES_FILE)), json!([]));
                    assert_eq!(read_json(&dir.path().join(WSL_DISTROS_FILE)), json!([]));
                    let relays = read_json(&dir.path().join(RELAYS_FILE));
                    assert_eq!(relays[0]["logged_in"], json!(false));
                }

                // While journal exists (all points between WriteJournal-after and RemoveJournal-after),
                // `has_pending_server_legacy_migration` reports true!
                let journal_present = !matches!(
                    (step, after),
                    (MigrationStep::WriteJournal, false) | (MigrationStep::RemoveJournal, true)
                );
                assert_eq!(
                    has_pending_server_legacy_migration(dir.path()).unwrap(),
                    journal_present,
                    "journal presence mismatch for {} {step:?}",
                    if after { "after" } else { "before" }
                );

                // Run 2: resume without fault -> finishes cleanly!
                let resumed = ServerLegacyMigration::new(
                    dir.path().to_path_buf(),
                    Arc::new(OfflineTrustTeardown),
                    deleter.clone(),
                )
                .run()
                .unwrap();

                if step == MigrationStep::RemoveJournal && after {
                    // Crash happened after the journal was already removed -> clean no-op!
                    assert_eq!(resumed, ServerMigrationOutcome::NoActionNeeded);
                } else {
                    let ServerMigrationOutcome::Retired(report) = resumed else {
                        panic!(
                            "expected resumed Retired for {step:?} (after={after}), got {resumed:?}"
                        );
                    };
                    assert_eq!(report.resumed_from_journal, journal_present);
                }

                // Final state invariant after resume:
                assert_eq!(read_json(&dir.path().join(PEERS_FILE)), json!([]));
                assert_eq!(read_json(&dir.path().join(REVOKED_PEERS_FILE)), json!([]));
                assert_eq!(read_json(&dir.path().join(REMOTES_FILE)), json!([]));
                assert_eq!(read_json(&dir.path().join(WSL_DISTROS_FILE)), json!([]));
                assert!(!dir.path().join(IDENTITY_MARKER_FILE).exists());
                assert!(!dir.path().join(LEGACY_KEY_FILE).exists());
                assert!(!dir.path().join(LEGACY_MIGRATION_JOURNAL_FILE).exists());
                assert_eq!(
                    read_wsl_serving_state(dir.path()).unwrap(),
                    WslServingState {
                        enabled: true,
                        port: Some(0x5349_0042),
                    }
                );
                let relays = read_json(&dir.path().join(RELAYS_FILE));
                assert_eq!(relays[0]["address"], json!("https://relay.example.com"));
                assert_eq!(relays[0]["serve_through"], json!(true));
                assert_eq!(relays[0]["logged_in"], json!(false));
                // External legacy key was deleted best-effort even across a crash after marker removal!
                assert_eq!(
                    *deleter.deleted.lock().unwrap(),
                    vec![LegacyExternalKeyRef::MacosSecureEnclave { item }],
                    "external key must be deleted exactly once for {} {step:?}",
                    if after { "after" } else { "before" }
                );
            }
        }
    }

    #[test]
    fn retires_unmarked_pk8_and_legacy_consent_only() {
        // Unmarked `server-identity.pk8` without `server-identity.json`.
        let dir = tempfile::tempdir().unwrap();
        seed_full_legacy_dir(dir.path(), None, true);
        let outcome = ServerLegacyMigration::new(
            dir.path().to_path_buf(),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopLegacyExternalKeyDeleter),
        )
        .run()
        .unwrap();
        assert!(matches!(outcome, ServerMigrationOutcome::Retired(_)));
        assert!(!dir.path().join(LEGACY_KEY_FILE).exists());
        assert_eq!(read_json(&dir.path().join(PEERS_FILE)), json!([]));
        assert_eq!(read_json(&dir.path().join(REMOTES_FILE)), json!([]));

        // Legacy-only consent in `server-identity-policy.json` without marker or `.pk8`.
        let dir2 = tempfile::tempdir().unwrap();
        write_json(
            &PqIdentityPolicy::path(dir2.path()),
            &json!({ "allow_software": "system" }),
        );
        let outcome2 = ServerLegacyMigration::new(
            dir2.path().to_path_buf(),
            Arc::new(OfflineTrustTeardown),
            Arc::new(NoopLegacyExternalKeyDeleter),
        )
        .run()
        .unwrap();
        assert!(matches!(
            outcome2,
            ServerMigrationOutcome::Retired(ServerMigrationReport {
                legacy_consent_cleared: true,
                ..
            })
        ));
        let policy = PqIdentityPolicy::read(dir2.path()).unwrap();
        assert!(!policy.software_consent.system);
        assert!(!policy.software_consent.file);
    }

    struct DynamicPeerCeilings {
        ceilings: Mutex<std::collections::HashMap<String, PostureCeiling>>,
    }

    impl PeerCeilings for DynamicPeerCeilings {
        fn posture_ceiling(&self, peer: &str) -> Option<PostureCeiling> {
            self.ceilings.lock().unwrap().get(peer).copied()
        }

        fn allows(&self, peer: &str, _capability: PeerCapability) -> bool {
            self.ceilings.lock().unwrap().contains_key(peer)
        }
    }

    #[tokio::test]
    async fn removes_peer_owned_trees_and_fails_remote_delegations_while_preserving_ordinary_sessions_attribution_and_adr_0107()
     {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let workspace_dir = tempfile::tempdir().unwrap();
        let old_peer_fp = legacy_fp(0x11);
        let new_peer_fp = legacy_fp(0x99);
        let remote_fp = legacy_fp(0x33);

        seed_full_legacy_dir(
            dir.path(),
            Some(json!({ "kept_in": "file", "fingerprint": legacy_fp(0x01) })),
            true,
        );

        let repository = StorageRepository::open(state_dir.path()).await.unwrap();
        let (_writer, sink) = StorageWriter::spawn(repository);
        let ceilings = Arc::new(DynamicPeerCeilings {
            ceilings: Mutex::new(
                [(old_peer_fp.clone(), PostureCeiling::Unrestricted)]
                    .into_iter()
                    .collect(),
            ),
        });
        let (_settings_tx, settings_rx) = tokio::sync::watch::channel(SettingsSnapshot::default());
        let store = SessionStore::new(
            RestoredSessions::default(),
            sink,
            Vec::new(),
            Default::default(),
        )
        .with_settings(settings_rx)
        .with_peer_ceilings(ceilings.clone());

        let canonical_ws = crate::paths::canonical(workspace_dir.path()).unwrap();
        let selection = AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("sonnet"),
            options: Vec::new(),
        };

        // 1. Ordinary top-level session with historical PeerSidekick attribution!
        let peer_author = Author::PeerSidekick {
            peer: "laptop".to_owned(),
            fingerprint: old_peer_fp.clone(),
            act: None,
        };
        let ordinary_outcome = store
            .create_in(
                CreateSessionRequest {
                    session_id: None,
                    preparation_id: None,
                    agent_selection: Some(selection.clone()),
                    execution_directory: ExecutionDirectory {
                        path: canonical_ws.clone(),
                    },
                    prompt: InitialPrompt {
                        id: PromptId::new(),
                        text: "hello from old peer".to_owned(),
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
                ResolvedWorkspace::directory(canonical_ws.clone()),
                Vec::new(),
                None,
                Some(peer_author.clone()),
                false,
                Some(PeerBeginning {
                    selection: PeerSelection {
                        peer: &old_peer_fp,
                        names_mode: false,
                    },
                    provider: Some(ProviderId::new("claude")),
                }),
            )
            .unwrap();
        let ordinary = match ordinary_outcome {
            StoreOutcome::Created(snap) | StoreOutcome::Existing(snap) => snap.session.id,
        };

        // 2. Sidekick session that heard the old peer (ADR-0107 restriction).
        let sidekick_outcome = store
            .create_in(
                CreateSessionRequest {
                    session_id: None,
                    preparation_id: None,
                    agent_selection: Some(selection.clone()),
                    execution_directory: ExecutionDirectory {
                        path: canonical_ws.clone(),
                    },
                    prompt: InitialPrompt {
                        id: PromptId::new(),
                        text: "sidekick heard peer".to_owned(),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                    },
                    approval_posture: None,
                    linked_issues: Vec::new(),
                    linked_pull_requests: Vec::new(),
                },
                ResolvedWorkspace::directory(canonical_ws.clone()),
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
            .unwrap();
        let sidekick = match sidekick_outcome {
            StoreOutcome::Created(snap) | StoreOutcome::Existing(snap) => snap.session.id,
        };

        // Also create a second unrestricted local target session for ADR-0107 check.
        let target_outcome = store
            .create_in(
                CreateSessionRequest {
                    session_id: None,
                    preparation_id: None,
                    agent_selection: Some(selection.clone()),
                    execution_directory: ExecutionDirectory {
                        path: canonical_ws.clone(),
                    },
                    prompt: InitialPrompt {
                        id: PromptId::new(),
                        text: "local unrestricted target".to_owned(),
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
                ResolvedWorkspace::directory(canonical_ws.clone()),
                Vec::new(),
                None,
                None,
                false,
                None,
            )
            .unwrap();
        let target_session = match target_outcome {
            StoreOutcome::Created(snap) | StoreOutcome::Existing(snap) => snap.session.id,
        };

        // Before retirement: old peer is Unrestricted, so `sidekick` is NOT blocked.
        let sidekick_author = Author::Sidekick {
            session_id: sidekick,
            title: "Sidekick".to_owned(),
        };
        assert!(
            store
                .refuse_work_past_ceiling(target_session, None, Some(&sidekick_author))
                .is_ok()
        );

        // 3. Peer-owned subagent tree head + B-local child beneath it!
        let peer_subagent_id = SessionId::new();
        let remote_parent_id = SessionId::new();
        let peer_spawn = store
            .spawn_peer_owned_subagent(
                PeerSpawn {
                    session_id: peer_subagent_id,
                    remote_parent: RemoteParent {
                        peer_fingerprint: old_peer_fp.clone(),
                        peer_name: "laptop".to_owned(),
                        parent_session_id: remote_parent_id,
                        root_session_id: remote_parent_id,
                        delegator_name: Some("delegator".to_owned()),
                        subagent_name: Some("worker".to_owned()),
                        ancestor_depth: 1,
                        origin_max_depth: 4,
                        origin_max_concurrent: 16,
                        forge: Box::new(SpawnerForgeReach::default()),
                    },
                    selection: selection.clone(),
                    name: "worker".to_owned(),
                    description: "peer-owned work".to_owned(),
                    location: BrokeredLocation {
                        execution_directory: ExecutionDirectory {
                            path: canonical_ws.clone(),
                        },
                        workspace: Workspace::directory(canonical_ws.clone()),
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
        assert_eq!(peer_spawn.session_id, peer_subagent_id);

        // Spawn a B-local child subagent beneath the peer-owned subagent!
        let peer_child = store
            .spawn_brokered_subagent(
                peer_subagent_id,
                BrokeredSpawn {
                    selection: selection.clone(),
                    name: "child-worker".to_owned(),
                    description: "descendant of peer-owned subagent".to_owned(),
                    delegation: NormalizedText {
                        content: "descendant work".to_owned(),
                        truncated: false,
                    },
                    location: None,
                },
            )
            .unwrap()
            .session_id;
        assert!(store.snapshot(peer_child).is_some());

        // 4. Outstanding remote delegation from `ordinary` to `remote_fp`!
        let remote_subagent_id = SessionId::new();
        store
            .stand_remote_subagent(
                ordinary,
                RemoteSpawned {
                    session_id: remote_subagent_id,
                    turn_id: TurnId::new(),
                    remote_name: "workstation".to_owned(),
                    fingerprint: remote_fp.clone(),
                    name: "remote-worker".to_owned(),
                    description: "remote task".to_owned(),
                    provider: ProviderId::new("claude"),
                    workspace_path: canonical_ws.clone(),
                    workspace_icon: None,
                    inherited: Inherited {
                        posture: None,
                        forge: SpawnerForgeReach::default(),
                    },
                },
            )
            .unwrap();
        assert_eq!(store.remote_targets().len(), 1);
        assert_eq!(store.peer_owned().len(), 1);

        // Run automatic legacy retirement with live `SessionStoreTrustTeardown` and
        // explicit settlement hooks for DeletedSession and ended remote delegations!
        let settled_actor_owners: Arc<Mutex<Vec<SessionId>>> = Arc::default();
        let settled_ended_remotes: Arc<Mutex<Vec<SessionId>>> = Arc::default();
        let actors_capture = Arc::clone(&settled_actor_owners);
        let remotes_capture = Arc::clone(&settled_ended_remotes);
        let teardown = Arc::new(
            SessionStoreTrustTeardown::new(store.clone(), || Ok(()))
                .with_deleted_session_settler(move |deleted| {
                    actors_capture.lock().unwrap().extend(deleted.actor_owners);
                    Ok(())
                })
                .with_ended_remote_delegation_settler(move |ended| {
                    remotes_capture.lock().unwrap().extend_from_slice(ended);
                    Ok(())
                }),
        );
        let outcome = ServerLegacyMigration::new(
            dir.path().to_path_buf(),
            teardown,
            Arc::new(NoopLegacyExternalKeyDeleter),
        )
        .run()
        .unwrap();

        // Simulate clearing in-memory peer ceilings and re-pairing the same machine
        // under a brand-new PQ fingerprint with Unrestricted ceiling.
        {
            let mut map = ceilings.ceilings.lock().unwrap();
            map.clear();
            map.insert(new_peer_fp.clone(), PostureCeiling::Unrestricted);
        }

        let ServerMigrationOutcome::Retired(report) = outcome else {
            panic!("expected Retired, got {outcome:?}");
        };
        assert_eq!(report.peer_owned_trees_deleted, 1);
        assert_eq!(report.remote_delegations_failed, 1);

        // DeletedSession settler received the peer-owned head AND its B-local descendant!
        let settled_actors = settled_actor_owners.lock().unwrap().clone();
        assert!(
            settled_actors.contains(&peer_subagent_id),
            "peer-owned head must be handed to DeletedSession settler"
        );
        assert!(
            settled_actors.contains(&peer_child),
            "B-local descendant must be handed to DeletedSession settler"
        );

        // Ended remote delegation settler received the failed remote subagent ID!
        assert_eq!(
            *settled_ended_remotes.lock().unwrap(),
            vec![remote_subagent_id]
        );

        // Entire peer-owned tree (head AND B-local child!) is GONE!
        assert!(store.peer_owned().is_empty());
        assert!(store.snapshot(peer_subagent_id).is_none());
        assert!(
            store.snapshot(peer_child).is_none(),
            "B-local descendant of peer-owned subagent must be deleted too"
        );

        // Outstanding remote delegation was FAILED (`PairingEnded`) and link cleared!
        assert!(store.remote_targets().is_empty());

        // Ordinary session & Sidekick session are PRESERVED!
        let ordinary_snap = store
            .snapshot(ordinary)
            .expect("ordinary session must be preserved");
        assert_eq!(
            ordinary_snap.prompts[0].author.as_ref(),
            Some(&peer_author),
            "historical attribution must be preserved"
        );
        assert!(store.snapshot(sidekick).is_some());

        // ADR-0107: Removed old peer STILL holds `sidekick` to `Ask`, even after the
        // machine re-pairs under `new_peer_fp` with Unrestricted!
        let refused = store
            .refuse_work_past_ceiling(target_session, None, Some(&sidekick_author))
            .expect_err("removed legacy peer must keep constraining heard sidekick to ask");
        assert_eq!(refused.ceiling, PostureCeiling::Ask);

        // And admitting a prompt from `sidekick` to `target_session` is also refused!
        assert!(
            store
                .admit_asked_by(
                    target_session,
                    AdmitPromptRequest {
                        prompt: InitialPrompt {
                            id: PromptId::new(),
                            text: "try to bypass".to_owned(),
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

    #[test]
    fn resume_from_journal_always_runs_in_memory_live_teardown_unconditionally() {
        use std::sync::atomic::AtomicUsize;

        struct CountingTeardown(AtomicUsize);
        impl ServerTrustTeardown for CountingTeardown {
            fn clear_live_and_pending(&self) -> Result<()> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn remove_peer_owned_trees(&self, _peer_ids: &[String]) -> Result<usize> {
                Ok(0)
            }
            fn fail_remote_delegations(&self, _remote_fingerprints: &[String]) -> Result<usize> {
                Ok(0)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        seed_full_legacy_dir(
            dir.path(),
            Some(json!({ "kept_in": "file", "fingerprint": legacy_fp(0x88) })),
            true,
        );

        let teardown = Arc::new(CountingTeardown(AtomicUsize::new(0)));
        // Crash at ClearPeers — AFTER ClearLivePending was already completed & journaled.
        let _ = ServerLegacyMigration::new(
            dir.path().to_path_buf(),
            teardown.clone(),
            Arc::new(NoopLegacyExternalKeyDeleter),
        )
        .with_step_hook(InterruptAtStep::before(MigrationStep::ClearPeers))
        .run()
        .expect_err("expected crash before ClearPeers");
        assert_eq!(teardown.0.load(Ordering::SeqCst), 1);

        // Resume from journal: ClearLivePending MUST run again unconditionally!
        let resumed = ServerLegacyMigration::new(
            dir.path().to_path_buf(),
            teardown.clone(),
            Arc::new(NoopLegacyExternalKeyDeleter),
        )
        .run()
        .unwrap();
        assert!(matches!(
            resumed,
            ServerMigrationOutcome::Retired(ServerMigrationReport {
                resumed_from_journal: true,
                ..
            })
        ));
        assert_eq!(
            teardown.0.load(Ordering::SeqCst),
            2,
            "in-memory live teardown must run unconditionally on resume"
        );
    }
}

//! Private per-remote LAN discovery secret store shared by Servers and thin
//! Clients via [`crate::Redeemer`] (ADR-0120, #1173).
//!
//! Secrets learned from paired Serving Servers are stored in a dedicated
//! owner-only file (`remote-discovery-secrets.json`) completely separate from
//! `remotes.json` and completely separate from this machine's own serving
//! discovery secret. Each record is scoped to the local identity fingerprint
//! and the paired Remote's `(server_pin, generation)`, and all updates are
//! fenced against identity replacement, removal, withdrawal, re-enrolment,
//! and out-of-order delivery.

use std::{
    collections::HashMap,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use shaman_identity::Fingerprint;
use shaman_private_files::{protect_current_user_file, replace_private_file};

use crate::{
    discovery::{DiscoveryNonce, DiscoverySecret, secret_base64url},
    redeemer::PairingKey,
};

/// Private file holding LAN discovery secrets learned from paired Remotes.
pub const REMOTE_DISCOVERY_SECRETS_FILE: &str = "remote-discovery-secrets.json";

const REMOTE_DISCOVERY_SCHEMA_VERSION: u32 = 1;

/// Injectable atomic private file writer for testing interrupted writes and
/// disk failures without blocking normal removal.
pub type DiscoveryFileWriter = Arc<dyn Fn(&Path, &[u8]) -> Result<()> + Send + Sync>;

/// Default atomic private file writer backed by [`replace_private_file`].
pub fn default_discovery_file_writer() -> DiscoveryFileWriter {
    Arc::new(replace_private_file)
}

/// Outcome of attempting to apply a staged Commit or Update discovery secret
/// to a [`crate::Redeemer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryApplyOutcome {
    /// Secret was stored (in memory and durably on disk) for the pairing.
    Applied,
    /// Secret was cleared (for example, serving discovery is suppressed).
    Cleared,
    /// Rejected because the local identity was replaced or reset since the
    /// exchange began.
    RejectedStaleIdentity,
    /// Rejected because the Remote is currently withdrawing.
    RejectedWithdrawing,
    /// Rejected because the `(server_pin, generation)` pairing no longer stands.
    RejectedStalePairing,
    /// Rejected because the pairing was revoked by the pinned Serving Server.
    RejectedRevoked,
    /// Rejected because an update with an equal or newer sequence already landed.
    RejectedStaleSequence,
    /// Storing the new secret failed; discovery failed closed for this update.
    PersistFailed,
}

/// A paired committed Remote matched by an observed DNS-SD instance label.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatchedRemoteDiscovery {
    pub remote_name: String,
    pub server_pin: Fingerprint,
    pub generation: u64,
    pub nonce: DiscoveryNonce,
    pub ephemeral_srv_target: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersistedRemoteDiscoveryFile {
    version: u32,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "shaman_relay_protocol::v2::fingerprint_hex_opt"
    )]
    local_identity_pin: Option<Fingerprint>,
    entries: Vec<PersistedRemoteDiscoveryEntry>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersistedRemoteDiscoveryEntry {
    remote_name: String,
    #[serde(with = "shaman_relay_protocol::v2::fingerprint_hex")]
    server_pin: Fingerprint,
    #[serde(with = "secret_base64url")]
    secret: DiscoverySecret,
}

/// Clears `data_dir/remote-discovery-secrets.json` using `write_file` (used by
/// identity replacement coordinators so interrupted writes follow the same hook
/// and durability boundary as `remotes.json`). Returns the number of secret
/// entries cleared (0 if absent or empty).
pub fn clear_remote_discovery_secrets_file(
    data_dir: &Path,
    write_file: &dyn Fn(&Path, &[u8]) -> Result<()>,
) -> Result<usize> {
    let path = data_dir.join(REMOTE_DISCOVERY_SECRETS_FILE);
    let raw = match fs::read(&path) {
        Ok(bytes) => {
            protect_current_user_file(&path)?;
            bytes
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    let count = serde_json::from_slice::<PersistedRemoteDiscoveryFile>(&raw)
        .map(|parsed| parsed.entries.len())
        .unwrap_or(1);
    let empty = PersistedRemoteDiscoveryFile {
        version: REMOTE_DISCOVERY_SCHEMA_VERSION,
        local_identity_pin: None,
        entries: Vec::new(),
    };
    let mut encoded = serde_json::to_vec_pretty(&empty)
        .with_context(|| format!("encode empty {}", path.display()))?;
    encoded.push(b'\n');
    write_file(&path, &encoded).with_context(|| format!("clear {}", path.display()))?;
    Ok(count)
}

#[derive(Clone)]
pub(crate) struct StoredRemoteDiscovery {
    pub(crate) remote_name: String,
    pub(crate) server_pin: Fingerprint,
    pub(crate) secret: DiscoverySecret,
}

impl fmt::Debug for StoredRemoteDiscovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredRemoteDiscovery")
            .field("remote_name", &self.remote_name)
            .field("server_pin", &self.server_pin)
            .field("secret", &"[redacted]")
            .finish()
    }
}

/// Private store of redeemed-remote discovery secrets held by [`crate::Redeemer`].
pub(crate) struct RemoteDiscoveryStore {
    path: PathBuf,
    write_file: DiscoveryFileWriter,
    local_identity_pin: Option<Fingerprint>,
    /// Keyed by [`PairingKey`] (`(server_pin, generation)`).
    entries: HashMap<PairingKey, StoredRemoteDiscovery>,
    /// Monotonic last-applied discovery update sequence per [`PairingKey`].
    /// Retained even when a secret is cleared or revoked so delayed older
    /// updates cannot resurrect cleared material.
    last_seq: HashMap<PairingKey, u64>,
}

impl fmt::Debug for RemoteDiscoveryStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteDiscoveryStore")
            .field("path", &self.path)
            .field("entry_count", &self.entries.len())
            .finish()
    }
}

impl RemoteDiscoveryStore {
    /// Loads existing redeemed discovery secrets from `data_dir`, matching only
    /// committed remotes currently present in `remotes.json` AND matching
    /// `local_identity_pin`. Fails closed (loads empty map without crashing)
    /// on corruption, schema mismatch, or identity fingerprint mismatch.
    pub(crate) fn load(
        data_dir: &Path,
        local_identity_pin: Option<Fingerprint>,
        committed_remotes: &[(String, PairingKey)],
    ) -> Self {
        let path = data_dir.join(REMOTE_DISCOVERY_SECRETS_FILE);
        let mut store = Self {
            path,
            write_file: default_discovery_file_writer(),
            local_identity_pin,
            entries: HashMap::new(),
            last_seq: HashMap::new(),
        };
        store.load_from_disk(committed_remotes);
        store
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_file_writer(&mut self, writer: DiscoveryFileWriter) {
        self.write_file = writer;
    }

    fn load_from_disk(&mut self, committed_remotes: &[(String, PairingKey)]) {
        let raw = match fs::read(&self.path) {
            Ok(bytes) => {
                if let Err(err) = protect_current_user_file(&self.path) {
                    tracing::warn!(
                        "could not tighten permissions on remote discovery store; failing closed: {err:#}"
                    );
                    return;
                }
                bytes
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(err) => {
                tracing::warn!("could not read remote discovery store; failing closed: {err}");
                return;
            }
        };

        let parsed: PersistedRemoteDiscoveryFile = match serde_json::from_slice(&raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                tracing::warn!("remote discovery store is malformed; failing closed: {err}");
                return;
            }
        };

        if parsed.version != REMOTE_DISCOVERY_SCHEMA_VERSION {
            tracing::warn!(
                version = parsed.version,
                "unsupported remote discovery store version; failing closed"
            );
            return;
        }

        // Scope strictly to the local identity: if the local identity changed
        // (or is absent while secrets exist on disk), fail closed and drop all.
        if !parsed.entries.is_empty() {
            match (self.local_identity_pin, parsed.local_identity_pin) {
                (Some(current), Some(stored)) if current == stored => {}
                _ => {
                    tracing::warn!(
                        "remote discovery store identity pin does not match current identity; failing closed"
                    );
                    return;
                }
            }
        }

        for entry in parsed.entries {
            if let Some((_, key)) = committed_remotes
                .iter()
                .find(|(name, key)| *name == entry.remote_name && key.0 == entry.server_pin)
            {
                self.entries.insert(
                    *key,
                    StoredRemoteDiscovery {
                        remote_name: entry.remote_name,
                        server_pin: key.0,
                        secret: entry.secret,
                    },
                );
            }
        }
    }

    pub(crate) fn get(&self, key: PairingKey) -> Option<DiscoverySecret> {
        self.entries.get(&key).map(|entry| entry.secret.clone())
    }

    /// Applies an authenticated discovery secret update (or `None` clear) for
    /// `key` at monotonic `update_seq`.
    pub(crate) fn apply(
        &mut self,
        remote_name: &str,
        key: PairingKey,
        local_identity_pin: Option<Fingerprint>,
        update_seq: u64,
        secret: Option<&DiscoverySecret>,
    ) -> DiscoveryApplyOutcome {
        let prev_seq = self.last_seq.get(&key).copied().unwrap_or(0);
        if update_seq == 0 || update_seq <= prev_seq {
            return DiscoveryApplyOutcome::RejectedStaleSequence;
        }

        if let Some(pin) = local_identity_pin {
            self.local_identity_pin = Some(pin);
        }

        match secret {
            Some(new_secret) => {
                // Build candidate state and persist durably BEFORE exposing in memory;
                // if persistence fails, fail closed (evict any stale secret for this
                // pairing so we never keep matching an obsolete secret).
                self.entries.insert(
                    key,
                    StoredRemoteDiscovery {
                        remote_name: remote_name.to_owned(),
                        server_pin: key.0,
                        secret: new_secret.clone(),
                    },
                );
                if let Err(err) = self.persist() {
                    tracing::warn!(
                        "could not persist remote discovery secret; suppressing discovery for remote: {err:#}"
                    );
                    // Fail closed: remove from memory (do not restore stale secret).
                    self.entries.remove(&key);
                    self.last_seq.insert(key, update_seq);
                    return DiscoveryApplyOutcome::PersistFailed;
                }
                self.last_seq.insert(key, update_seq);
                DiscoveryApplyOutcome::Applied
            }
            None => {
                let had_secret = self.entries.remove(&key).is_some();
                self.last_seq.insert(key, update_seq);
                if had_secret && let Err(err) = self.persist() {
                    tracing::warn!(
                        "could not persist cleared remote discovery secret (in-memory cleared): {err:#}"
                    );
                }
                DiscoveryApplyOutcome::Cleared
            }
        }
    }

    /// Immediately clears discovery material for a revoked pairing while
    /// preserving its monotonic `last_seq` fence so older in-flight updates
    /// cannot resurrect local discovery state.
    pub(crate) fn revoke_pairing_best_effort(&mut self, key: PairingKey) {
        let had_secret = self.entries.remove(&key).is_some();
        if had_secret && let Err(err) = self.persist() {
            tracing::warn!(
                "could not persist revoked remote discovery removal (in-memory cleared): {err:#}"
            );
        }
    }

    /// Immediately removes discovery material for `key` when the pairing
    /// record itself is deleted or replaced. Never fails removal: in-memory
    /// state is wiped immediately and disk persistence is best-effort.
    pub(crate) fn remove_pairing_best_effort(&mut self, key: PairingKey) {
        let had_secret = self.entries.remove(&key).is_some();
        self.last_seq.remove(&key);
        if had_secret && let Err(err) = self.persist() {
            tracing::warn!(
                "could not persist remote discovery removal (in-memory cleared): {err:#}"
            );
        }
    }

    /// Removes every entry matching `(server_pin, remote_name)` (used by startup
    /// `take_back`).
    pub(crate) fn remove_by_pin_and_name(&mut self, server_pin: Fingerprint, remote_name: &str) {
        let matching_keys: Vec<PairingKey> = self
            .entries
            .iter()
            .filter(|(key, entry)| key.0 == server_pin && entry.remote_name == remote_name)
            .map(|(k, _)| *k)
            .collect();
        if matching_keys.is_empty() {
            return;
        }
        for key in matching_keys {
            self.entries.remove(&key);
            self.last_seq.remove(&key);
        }
        if let Err(err) = self.persist() {
            tracing::warn!(
                "could not persist remote discovery take_back (in-memory cleared): {err:#}"
            );
        }
    }

    /// Updates `remote_name` on any entry belonging to `old_name`, preserving
    /// its discovery secret across rename.
    pub(crate) fn rename_best_effort(&mut self, old_name: &str, new_name: &str) {
        let mut changed = false;
        for entry in self.entries.values_mut() {
            if entry.remote_name == old_name {
                new_name.clone_into(&mut entry.remote_name);
                changed = true;
            }
        }
        if changed && let Err(err) = self.persist() {
            tracing::warn!(
                "could not persist renamed remote discovery secret (in-memory preserved): {err:#}"
            );
        }
    }

    /// Clears every in-memory discovery secret immediately and attempts to
    /// durably clear `remote-discovery-secrets.json` (used during identity
    /// replacement/reset).
    pub(crate) fn clear_all(&mut self) -> Result<()> {
        self.entries.clear();
        self.last_seq.clear();
        self.local_identity_pin = None;
        let writer = Arc::clone(&self.write_file);
        clear_remote_discovery_secrets_file(
            self.path.parent().unwrap_or_else(|| Path::new(".")),
            &move |p, bytes| writer(p, bytes),
        )?;
        Ok(())
    }

    fn persist(&self) -> Result<()> {
        let mut entries: Vec<PersistedRemoteDiscoveryEntry> = self
            .entries
            .values()
            .map(|entry| PersistedRemoteDiscoveryEntry {
                remote_name: entry.remote_name.clone(),
                server_pin: entry.server_pin,
                secret: entry.secret.clone(),
            })
            .collect();
        entries.sort_by(|a, b| {
            a.remote_name
                .cmp(&b.remote_name)
                .then_with(|| a.server_pin.cmp(&b.server_pin))
        });
        let file = PersistedRemoteDiscoveryFile {
            version: REMOTE_DISCOVERY_SCHEMA_VERSION,
            local_identity_pin: self.local_identity_pin,
            entries,
        };
        let mut encoded = serde_json::to_vec_pretty(&file)
            .with_context(|| format!("encode {}", self.path.display()))?;
        encoded.push(b'\n');
        let result = (self.write_file)(&self.path, &encoded)
            .with_context(|| format!("write {}", self.path.display()));
        zeroize::Zeroize::zeroize(&mut encoded);
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use shaman_protocol::{PeerCapability, PeerGrant, PostureCeiling, Remote, RemoteStatus, Way};

    use super::*;
    use crate::{
        EnrollmentResponse, GivenIdentity, IdentityMaterial, PairingProtocol, PairingUpdate,
        REMOTES_FILE, Redeemer, RedeemerTimings, StoredRemote,
        discovery::{DiscoveryInstance, DiscoveryNonce},
        write_private_json,
    };

    fn ok_or_panic<T>(result: std::result::Result<T, crate::PairingFailure>) -> T {
        result.unwrap_or_else(|err| {
            panic!(
                "unexpected PairingFailure ({:?}): {}",
                err.code, err.message
            )
        })
    }

    fn seed_committed_remote(data_dir: &Path, name: &str, server_pin: Fingerprint) -> StoredRemote {
        let stored = StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: name.to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: crate::StoredDirectWays::default(),
        };
        write_private_json(&data_dir.join(REMOTES_FILE), &vec![stored.clone()]).unwrap();
        stored
    }

    fn make_redeemer(data_dir: &Path, identity: IdentityMaterial) -> Redeemer {
        Redeemer::new(
            data_dir,
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(identity)),
            RedeemerTimings::default(),
        )
        .expect("construct redeemer")
    }

    #[test]
    fn persists_privately_separately_from_remotes_json_and_survives_restart_and_rename() {
        let dir = tempfile::tempdir().unwrap();
        let client_id = IdentityMaterial::fresh();
        let server_pin = Fingerprint::from_bytes([0x42; 32]);
        let stored = seed_committed_remote(dir.path(), "laptop", server_pin);

        let redeemer = make_redeemer(dir.path(), client_id.clone());
        let secret = DiscoverySecret::from_bytes([0xA5; 32]);
        let nonce = DiscoveryNonce::from_bytes([0x19; 16]);
        let instance = DiscoveryInstance::for_announcement(&secret, &server_pin, nonce).encode();

        // Before learning any secret: NO fingerprint fallback!
        assert!(redeemer.discovery_secret_for("laptop").is_none());
        assert!(redeemer.match_discovery_instance(&instance).is_empty());

        // Prepare carries NO secret; applying it keeps discovery absent.
        let epoch = redeemer.identity_epoch();
        let prepare_seq = redeemer.next_discovery_update_seq();
        let prepare = EnrollmentResponse::prepare(
            "laptop".to_owned(),
            PairingProtocol::CURRENT.version,
            PeerGrant::new(vec![PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        );
        assert_eq!(
            redeemer.apply_staged_commit_discovery(&stored, epoch, prepare_seq, &prepare),
            DiscoveryApplyOutcome::Cleared
        );
        assert!(redeemer.match_discovery_instance(&instance).is_empty());

        // Successful Commit applies the secret (even with a paused empty-capability grant).
        let commit_seq = redeemer.next_discovery_update_seq();
        let commit = EnrollmentResponse::commit(
            "laptop".to_owned(),
            PairingProtocol::CURRENT.version,
            PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask).into(),
            Some(secret.clone()),
        );
        assert_eq!(
            redeemer.apply_staged_commit_discovery(&stored, epoch, commit_seq, &commit),
            DiscoveryApplyOutcome::Applied
        );
        assert_eq!(
            redeemer.discovery_secret_for("laptop"),
            Some(secret.clone())
        );

        // Case-insensitive match works.
        let matched = redeemer.match_discovery_instance(&instance.to_ascii_uppercase());
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].remote_name, "laptop");
        assert_eq!(matched[0].server_pin, server_pin);

        // Secret is stored ONLY in remote-discovery-secrets.json, NEVER in remotes.json.
        let remotes_raw = fs::read_to_string(dir.path().join(REMOTES_FILE)).unwrap();
        assert!(!remotes_raw.contains(&secret.to_base64url()));
        let secret_file = dir.path().join(REMOTE_DISCOVERY_SECRETS_FILE);
        assert!(secret_file.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&secret_file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // Rename preserves the secret in memory and on disk across restart.
        ok_or_panic(redeemer.rename_remote("laptop", "work-laptop"));
        assert_eq!(
            redeemer.discovery_secret_for("work-laptop"),
            Some(secret.clone())
        );

        let restarted = make_redeemer(dir.path(), client_id);
        assert_eq!(
            restarted.discovery_secret_for("work-laptop"),
            Some(secret.clone())
        );
        let matched = restarted.match_discovery_instance(&instance);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].remote_name, "work-laptop");
    }

    #[test]
    fn fences_late_writes_across_out_of_order_clear_removal_and_identity_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let client_id = IdentityMaterial::fresh();
        let server_pin = Fingerprint::from_bytes([0x77; 32]);
        let stored = seed_committed_remote(dir.path(), "studio", server_pin);
        let redeemer = make_redeemer(dir.path(), client_id.clone());

        let s1 = DiscoverySecret::from_bytes([0x11; 32]);
        let s2 = DiscoverySecret::from_bytes([0x22; 32]);
        let epoch = redeemer.identity_epoch();
        let seq1 = redeemer.next_discovery_update_seq();
        let seq2 = redeemer.next_discovery_update_seq();
        let seq3 = redeemer.next_discovery_update_seq();

        let upd = |secret| PairingUpdate {
            direct: crate::DirectListenerOffer::Closed,
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask).into(),
            discovery_secret: secret,
            transport_support: crate::TransportSupport::empty(),
            network_sharing: None,
        };

        // Newer update seq2 lands first (s2); delayed seq1 (s1) MUST be rejected.
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq2, &upd(Some(s2.clone()))),
            DiscoveryApplyOutcome::Applied
        );
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq1, &upd(Some(s1.clone()))),
            DiscoveryApplyOutcome::RejectedStaleSequence
        );
        assert_eq!(redeemer.discovery_secret_for("studio"), Some(s2.clone()));

        // Clearing to None at seq3 wipes secret; late seq2 CANNOT resurrect it!
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq3, &upd(None)),
            DiscoveryApplyOutcome::Cleared
        );
        assert!(redeemer.discovery_secret_for("studio").is_none());
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq2, &upd(Some(s2.clone()))),
            DiscoveryApplyOutcome::RejectedStaleSequence
        );
        assert!(redeemer.discovery_secret_for("studio").is_none());

        // Re-apply at seq4, then delete_remote: secret clears and late seq5 is rejected.
        let seq4 = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq4, &upd(Some(s2.clone()))),
            DiscoveryApplyOutcome::Applied
        );
        ok_or_panic(redeemer.delete_remote("studio"));
        assert!(redeemer.discovery_secret_for("studio").is_none());
        let seq5 = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq5, &upd(Some(s1.clone()))),
            DiscoveryApplyOutcome::RejectedStalePairing
        );

        // Seed again and verify forget_every_remote (identity replacement) fences old epoch.
        let stored2 = seed_committed_remote(dir.path(), "studio", server_pin);
        let redeemer2 = make_redeemer(dir.path(), client_id);
        let old_epoch = redeemer2.identity_epoch();
        let s_seq = redeemer2.next_discovery_update_seq();
        assert_eq!(
            redeemer2.apply_staged_update_discovery(&stored2, old_epoch, s_seq, &upd(Some(s1))),
            DiscoveryApplyOutcome::Applied
        );
        ok_or_panic(redeemer2.forget_every_remote());
        assert!(redeemer2.discovery_secret_for("studio").is_none());
        let late_seq = redeemer2.next_discovery_update_seq();
        assert_eq!(
            redeemer2.apply_staged_update_discovery(&stored2, old_epoch, late_seq, &upd(Some(s2))),
            DiscoveryApplyOutcome::RejectedStaleIdentity
        );
    }

    #[test]
    fn corrupt_file_identity_mismatch_and_write_failures_fail_closed_without_blocking_removal() {
        let dir = tempfile::tempdir().unwrap();
        let id_a = IdentityMaterial::fresh();
        let id_b = IdentityMaterial::fresh();
        let server_pin = Fingerprint::from_bytes([0x88; 32]);
        let stored = seed_committed_remote(dir.path(), "mini", server_pin);
        let s1 = DiscoverySecret::from_bytes([0x31; 32]);
        let s2 = DiscoverySecret::from_bytes([0x32; 32]);
        let nonce = DiscoveryNonce::from_bytes([0x40; 16]);
        let beacon_s1 = DiscoveryInstance::for_announcement(&s1, &server_pin, nonce).encode();

        let redeemer = make_redeemer(dir.path(), id_a.clone());
        let epoch = redeemer.identity_epoch();
        let seq1 = redeemer.next_discovery_update_seq();
        let upd = |secret| PairingUpdate {
            direct: crate::DirectListenerOffer::Closed,
            relays: vec![],
            offer: None,
            grant: PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask).into(),
            discovery_secret: secret,
            transport_support: crate::TransportSupport::empty(),
            network_sharing: None,
        };
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq1, &upd(Some(s1.clone()))),
            DiscoveryApplyOutcome::Applied
        );
        assert_eq!(redeemer.match_discovery_instance(&beacon_s1).len(), 1);

        // 1. Restart under a DIFFERENT local identity (e.g. after interrupted replacement)
        // MUST fail closed and load zero secrets!
        let wrong_id_redeemer = make_redeemer(dir.path(), id_b);
        assert!(wrong_id_redeemer.discovery_secret_for("mini").is_none());
        assert!(
            wrong_id_redeemer
                .match_discovery_instance(&beacon_s1)
                .is_empty()
        );

        // 2. Inject write failure on update: returns PersistFailed and fails closed
        // (evicting old s1 in memory rather than continuing with a stale secret).
        let fail_writes = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&fail_writes);
        redeemer.set_discovery_file_writer(Arc::new(move |path, bytes| {
            if flag.load(Ordering::SeqCst) {
                anyhow::bail!("simulated disk full");
            }
            replace_private_file(path, bytes)
        }));
        let seq2 = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq2, &upd(Some(s2.clone()))),
            DiscoveryApplyOutcome::PersistFailed
        );
        assert!(redeemer.discovery_secret_for("mini").is_none());
        assert!(redeemer.match_discovery_instance(&beacon_s1).is_empty());

        // 3. Restore writes, apply s2, then fail writes again and call delete_remote:
        // removal MUST STILL SUCCEED and clear in-memory discovery secret!
        fail_writes.store(false, Ordering::SeqCst);
        let seq3 = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq3, &upd(Some(s2))),
            DiscoveryApplyOutcome::Applied
        );
        fail_writes.store(true, Ordering::SeqCst);
        ok_or_panic(redeemer.delete_remote("mini"));
        assert!(redeemer.discovery_secret_for("mini").is_none());

        // 4. Corrupt remote-discovery-secrets.json on disk: startup succeeds and fails closed.
        let _ = seed_committed_remote(dir.path(), "mini", server_pin);
        fs::write(
            dir.path().join(REMOTE_DISCOVERY_SECRETS_FILE),
            b"{corrupt truncated json",
        )
        .unwrap();
        let corrupt_restart = make_redeemer(dir.path(), id_a);
        assert!(corrupt_restart.discovery_secret_for("mini").is_none());
        assert!(
            corrupt_restart
                .match_discovery_instance(&beacon_s1)
                .is_empty()
        );
        // Removal still works cleanly from corrupt state!
        ok_or_panic(corrupt_restart.delete_remote("mini"));
    }

    #[test]
    fn forget_every_remote_runs_forgotten_hooks_and_suppresses_discovery_when_discovery_clear_fails()
     {
        use std::sync::Mutex as StdMutex;

        use crate::{RedeemerHooks, StoredMadeOffer, StrongClient, ToldOffer};

        #[derive(Default)]
        struct SpyForgottenHooks {
            forgotten_names: StdMutex<Vec<String>>,
        }

        impl RedeemerHooks for SpyForgottenHooks {
            fn offer(
                &self,
                _redeemer: &Redeemer,
                _server_pin: Fingerprint,
                _ways: &[Way],
            ) -> std::result::Result<StoredMadeOffer, crate::PairingFailure> {
                unreachable!()
            }

            fn redeemed(&self, _redeemer: &Redeemer, _remote: &Remote) {}

            fn told(
                &self,
                _redeemer: &Redeemer,
                _remote: &StoredRemote,
                _client: &StrongClient,
                _offer: Option<ToldOffer>,
            ) {
            }

            fn refused(&self, _redeemer: &Redeemer, _pin: Fingerprint) {}

            fn withdrawn(&self, _redeemer: &Redeemer, _pin: Fingerprint) {}

            fn forgotten(&self, _redeemer: &Redeemer, remote: &StoredRemote) {
                self.forgotten_names
                    .lock()
                    .unwrap()
                    .push(remote.remote.name.clone());
            }

            fn changed(&self, _redeemer: &Redeemer) {}
        }

        let dir = tempfile::tempdir().unwrap();
        let client_id = IdentityMaterial::fresh();
        let server_pin = Fingerprint::from_bytes([0x91; 32]);
        let stored = seed_committed_remote(dir.path(), "studio", server_pin);
        let redeemer = make_redeemer(dir.path(), client_id.clone());
        let hooks = Arc::new(SpyForgottenHooks::default());
        redeemer.attach(hooks.clone());

        let s1 = DiscoverySecret::from_bytes([0x41; 32]);
        let nonce = DiscoveryNonce::from_bytes([0x42; 16]);
        let beacon = DiscoveryInstance::for_announcement(&s1, &server_pin, nonce).encode();
        let epoch = redeemer.identity_epoch();
        let seq = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(
                &stored,
                epoch,
                seq,
                &PairingUpdate {
                    direct: crate::DirectListenerOffer::Closed,
                    relays: vec![],
                    offer: None,
                    grant: PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask).into(),
                    discovery_secret: Some(s1),
                    transport_support: crate::TransportSupport::empty(),
                    network_sharing: None,
                },
            ),
            DiscoveryApplyOutcome::Applied
        );
        assert_eq!(redeemer.match_discovery_instance(&beacon).len(), 1);

        // Inject disk failure on discovery cleanup; forget_every_remote MUST NOT abort
        // and MUST still clear in-memory discovery, advance pairing_changes, and fire
        // `forgotten` hooks!
        let mut pairing_changes = redeemer.pairing_changes();
        let _ = *pairing_changes.borrow_and_update();
        redeemer.set_discovery_file_writer(Arc::new(|_, _| {
            anyhow::bail!("simulated disk full clearing remote discovery secrets")
        }));
        let count = ok_or_panic(redeemer.forget_every_remote());
        assert_eq!(count, 1);
        assert!(pairing_changes.has_changed().unwrap());
        assert_eq!(*hooks.forgotten_names.lock().unwrap(), vec!["studio"]);
        assert!(redeemer.discovery_secret_for("studio").is_none());
        assert!(redeemer.match_discovery_instance(&beacon).is_empty());

        // On restart, remotes.json is empty so zero discovery secrets are loaded.
        let restarted = make_redeemer(dir.path(), client_id);
        assert!(restarted.match_discovery_instance(&beacon).is_empty());
    }
}

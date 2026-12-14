//! Automatic, crash-resumable retirement of pre-break legacy P-256 phone trust
//! and remote state for `shaman-thin-client` (ADR-0117, Spec #1130 "Cutover",
//! #1115, #1118, #1140).
//!
//! Staged behind internal interfaces and kept dormant until the coordinated
//! cutover (#1146).
//!
//! Core invariants:
//! - Only **positively identified** legacy phone state triggers automatic
//!   retirement: `thin-client.json` carrying a legacy P-256 `key` record while
//!   `phone-identity.json` is absent, or an interrupted
//!   `legacy-phone-migration.json` journal.
//! - Damaged current `phone-identity.json`, unknown future format/strategy/
//!   algorithm records, and corrupt `thin-client.json` are NEVER mistaken for
//!   legacy and NEVER modified; relationships, drafts, and device name stay
//!   intact for explicit guarded recovery or update guidance.
//! - Never signs with or contacts any remote or relay under a legacy proof.
//! - Keeps the phone's device name, clears `remotes.json`, `relays.json`,
//!   `drafts.json`, and remote-specific fields in `thin-client.json` (`turned`,
//!   `workspaces`, `agents`, `key`), shows no migration notice (`pair_again:
//!   false`), deletes the legacy Keychain key best-effort, and defers creation
//!   of the new PQ phone identity to first use.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use shaman_identity::Fingerprint;

use crate::{
    device::{DeviceRecord, RECORD_FILE, Records},
    pq_identity::{PHONE_IDENTITY_FILE, PhoneCustodyError, PhoneIdentityRecord},
};

/// Durable migration journal written while retiring legacy phone trust.
pub const LEGACY_PHONE_MIGRATION_JOURNAL_FILE: &str = "legacy-phone-migration.json";

const PHONE_MIGRATION_JOURNAL_VERSION: u8 = 1;

/// Injectable seam for best-effort deletion of the legacy P-256 Keychain key
/// during automatic phone migration.
///
/// Intentionally exposes NO open or sign operation: automatic legacy retirement
/// never uses a legacy key to sign or contact any server or relay.
pub trait LegacyPhoneKeyDeleter: Send + Sync {
    fn delete_legacy_key(&self, account: Option<&str>) -> Result<(), String>;
}

/// No-op legacy phone key deleter.
#[cfg(test)]
#[derive(Default)]
pub struct NoopLegacyPhoneKeyDeleter;

#[cfg(test)]
impl LegacyPhoneKeyDeleter for NoopLegacyPhoneKeyDeleter {
    fn delete_legacy_key(&self, _account: Option<&str>) -> Result<(), String> {
        Ok(())
    }
}

/// Ordered durable steps executed during automatic phone legacy retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneMigrationStep {
    WriteJournal,
    ClearRemoteStateAndDrafts,
    ResetDeviceRecord,
    DeleteLegacyKeyBestEffort,
    RemoveJournal,
}

#[cfg(test)]
impl PhoneMigrationStep {
    pub const ALL_IN_ORDER: [Self; 5] = [
        Self::WriteJournal,
        Self::ClearRemoteStateAndDrafts,
        Self::ResetDeviceRecord,
        Self::DeleteLegacyKeyBestEffort,
        Self::RemoveJournal,
    ];
}

/// Durable journal persisted at `directory/legacy-phone-migration.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneMigrationJournal {
    pub version: u8,
    pub device_name: String,
    pub legacy_fingerprint: Option<String>,
    pub legacy_keychain_account: Option<String>,
    pub completed_steps: Vec<PhoneMigrationStep>,
}

impl PhoneMigrationJournal {
    fn is_completed(&self, step: PhoneMigrationStep) -> bool {
        self.completed_steps.contains(&step)
    }

    fn mark_completed(&mut self, step: PhoneMigrationStep) {
        if !self.completed_steps.contains(&step) {
            self.completed_steps.push(step);
        }
    }

    fn read_file(path: &Path) -> Result<Option<PhoneJournalRead>, PhoneCustodyError> {
        match fs::read(path) {
            Ok(bytes) => {
                let value: serde_json::Value = match serde_json::from_slice(&bytes) {
                    Ok(v) => v,
                    Err(err) => {
                        return Ok(Some(PhoneJournalRead::Damaged(format!(
                            "corrupt phone legacy migration journal {}: {err}",
                            path.display()
                        ))));
                    }
                };
                let Some(obj) = value.as_object() else {
                    return Ok(Some(PhoneJournalRead::Damaged(format!(
                        "phone legacy migration journal {} must be a JSON object",
                        path.display()
                    ))));
                };
                let Some(version) = obj.get("version").and_then(serde_json::Value::as_u64) else {
                    return Ok(Some(PhoneJournalRead::Damaged(format!(
                        "phone legacy migration journal {} is missing `version`",
                        path.display()
                    ))));
                };
                if version != u64::from(PHONE_MIGRATION_JOURNAL_VERSION) {
                    return Ok(Some(PhoneJournalRead::UnknownFuture(format!(
                        "unsupported phone legacy migration journal version {version}"
                    ))));
                }
                match serde_json::from_value::<Self>(value) {
                    Ok(journal) => Ok(Some(PhoneJournalRead::Valid(journal))),
                    Err(err) => Ok(Some(PhoneJournalRead::Damaged(format!(
                        "corrupt phone legacy migration journal {}: {err}",
                        path.display()
                    )))),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(PhoneCustodyError::Persistence {
                message: format!("Could not read {}: {err}", path.display()),
            }),
        }
    }

    fn write_file(&self, path: &Path) -> Result<(), PhoneCustodyError> {
        shaman_pairing::write_private_json(path, self).map_err(|err| {
            PhoneCustodyError::Persistence {
                message: format!("Could not write phone migration journal: {err:#}"),
            }
        })
    }
}

enum PhoneJournalRead {
    Valid(PhoneMigrationJournal),
    Damaged(String),
    UnknownFuture(String),
}

/// Positively identified legacy phone state eligible for automatic retirement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneLegacyState {
    LegacyDeviceKey {
        device_name: String,
        legacy_fingerprint: String,
    },
    Interrupted(PhoneMigrationJournal),
}

/// Result of inspecting a phone directory strictly from disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneLegacyInspection {
    /// No legacy state and no PQ phone identity yet.
    Clean,
    /// Valid current PQ `phone-identity.json`.
    CurrentIdentity(PhoneIdentityRecord),
    /// Positively identified legacy state eligible for automatic retirement.
    Legacy(PhoneLegacyState),
    /// Damaged/corrupt current phone state (preserve relationships & drafts!).
    DamagedCurrent { detail: String },
    /// Unknown future format, strategy, algorithm, or migration journal version.
    UnknownFuture { detail: String },
}

/// Returns `true` if `directory` currently holds an unfinished legacy phone
/// migration journal.
pub fn has_pending_phone_legacy_migration(directory: &Path) -> Result<bool, PhoneCustodyError> {
    let path = directory.join(LEGACY_PHONE_MIGRATION_JOURNAL_FILE);
    match fs::metadata(&path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(PhoneCustodyError::Persistence {
            message: format!("Could not check {}: {err}", path.display()),
        }),
    }
}

/// Returns `true` if `phone-identity.json` is absent and `thin-client.json`
/// still carries an unretired legacy P-256 `key` record.
pub(crate) fn has_unretired_phone_legacy_key(directory: &Path) -> Result<bool, PhoneCustodyError> {
    let pq_path = directory.join(PHONE_IDENTITY_FILE);
    match fs::metadata(&pq_path) {
        Ok(_) => return Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(PhoneCustodyError::Persistence {
                message: format!("Could not check {}: {err}", pq_path.display()),
            });
        }
    }
    let device_path = directory.join(RECORD_FILE);
    let bytes = match fs::read(&device_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(PhoneCustodyError::Persistence {
                message: format!("Could not read {}: {err}", device_path.display()),
            });
        }
    };
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    Ok(value
        .as_object()
        .and_then(|obj| obj.get("key"))
        .is_some_and(|key| !key.is_null()))
}

/// Inspects `directory` strictly from disk without touching Keychain, Secure
/// Enclave, or network.
pub fn inspect_phone_legacy_state(
    directory: &Path,
) -> Result<PhoneLegacyInspection, PhoneCustodyError> {
    // 1. Check interrupted legacy migration journal first.
    let journal_path = directory.join(LEGACY_PHONE_MIGRATION_JOURNAL_FILE);
    match PhoneMigrationJournal::read_file(&journal_path)? {
        Some(PhoneJournalRead::Valid(journal)) => {
            return Ok(PhoneLegacyInspection::Legacy(
                PhoneLegacyState::Interrupted(journal),
            ));
        }
        Some(PhoneJournalRead::Damaged(detail)) => {
            return Ok(PhoneLegacyInspection::DamagedCurrent { detail });
        }
        Some(PhoneJournalRead::UnknownFuture(detail)) => {
            return Ok(PhoneLegacyInspection::UnknownFuture { detail });
        }
        None => {}
    }

    // 2. Check current PQ `phone-identity.json`.
    let pq_path = directory.join(PHONE_IDENTITY_FILE);
    match fs::read(&pq_path) {
        Ok(bytes) => {
            return Ok(match PhoneIdentityRecord::from_json_bytes(&bytes) {
                Ok((record, _)) => PhoneLegacyInspection::CurrentIdentity(record),
                Err(PhoneCustodyError::UnsupportedIdentity { message }) => {
                    PhoneLegacyInspection::UnknownFuture { detail: message }
                }
                Err(err) => PhoneLegacyInspection::DamagedCurrent {
                    detail: err.to_string(),
                },
            });
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(PhoneCustodyError::Persistence {
                message: format!("Could not read {}: {err}", pq_path.display()),
            });
        }
    }

    // 3. No `phone-identity.json`: inspect `thin-client.json` for a legacy P-256 `key`.
    let device_path = directory.join(RECORD_FILE);
    let raw_device = match fs::read(&device_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(PhoneLegacyInspection::Clean);
        }
        Err(err) => {
            return Err(PhoneCustodyError::Persistence {
                message: format!("Could not read {}: {err}", device_path.display()),
            });
        }
    };

    let value: serde_json::Value = match serde_json::from_slice(&raw_device) {
        Ok(v) => v,
        Err(err) => {
            return Ok(PhoneLegacyInspection::DamagedCurrent {
                detail: format!("corrupt {}: {err}", device_path.display()),
            });
        }
    };
    let Some(obj) = value.as_object() else {
        return Ok(PhoneLegacyInspection::DamagedCurrent {
            detail: format!("{} must be a JSON object", device_path.display()),
        });
    };

    let record: DeviceRecord = match serde_json::from_value(value.clone()) {
        Ok(rec) => rec,
        Err(err) => {
            return Ok(PhoneLegacyInspection::DamagedCurrent {
                detail: format!("unreadable {}: {err}", device_path.display()),
            });
        }
    };

    if let Some(key_obj) = obj.get("key")
        && !key_obj.is_null()
    {
        // Positively verify the legacy `KeptKey` shape (64-hex fingerprint + non-empty base64 cert).
        let Some(fp) = key_obj
            .get("fingerprint")
            .and_then(serde_json::Value::as_str)
        else {
            return Ok(PhoneLegacyInspection::DamagedCurrent {
                detail: "legacy key record in thin-client.json is missing fingerprint".to_owned(),
            });
        };
        let Some(cert_b64) = key_obj
            .get("certificate")
            .and_then(serde_json::Value::as_str)
        else {
            return Ok(PhoneLegacyInspection::DamagedCurrent {
                detail: "legacy key record in thin-client.json is missing certificate".to_owned(),
            });
        };
        if Fingerprint::from_hex(fp).is_err()
            || STANDARD.decode(cert_b64).is_err()
            || cert_b64.is_empty()
        {
            return Ok(PhoneLegacyInspection::DamagedCurrent {
                detail: "legacy key record in thin-client.json has damaged fields".to_owned(),
            });
        }
        return Ok(PhoneLegacyInspection::Legacy(
            PhoneLegacyState::LegacyDeviceKey {
                device_name: record.name,
                legacy_fingerprint: fp.to_owned(),
            },
        ));
    }

    Ok(PhoneLegacyInspection::Clean)
}

/// Injectable step hook for testing crash interruption at every durable step.
pub trait PhoneMigrationStepHook: Send + Sync {
    fn before_step(&self, _step: PhoneMigrationStep) -> Result<(), PhoneCustodyError> {
        Ok(())
    }

    fn after_step(&self, _step: PhoneMigrationStep) -> Result<(), PhoneCustodyError> {
        Ok(())
    }
}

#[derive(Default)]
struct NoopPhoneMigrationHook;

impl PhoneMigrationStepHook for NoopPhoneMigrationHook {}

/// Outcome of running [`PhoneLegacyMigration::run`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneMigrationOutcome {
    /// No legacy state found; nothing changed.
    NoActionNeeded,
    /// Already holding a valid PQ `phone-identity.json`; nothing changed.
    AlreadyCurrent { fingerprint: String },
    /// Legacy phone state was cleanly retired; device name kept, remote state
    /// and drafts dropped, new PQ identity creation deferred to first use.
    Retired(PhoneMigrationReport),
    /// Damaged current state detected; preserved untouched for explicit recovery.
    RefusedDamaged { detail: String },
    /// Unknown future state detected; preserved untouched.
    RefusedUnknownFuture { detail: String },
}

/// Summary of what phone automatic legacy retirement cleared and preserved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhoneMigrationReport {
    pub resumed_from_journal: bool,
    pub preserved_device_name: String,
    pub legacy_fingerprint: Option<String>,
    pub remote_files_removed: usize,
    pub legacy_key_deletion_attempted: bool,
    pub legacy_key_deleted: bool,
}

/// Crash-resumable automatic legacy retirement coordinator for a phone's
/// `shaman-thin-client` directory (staged behind internal interfaces until
/// cutover #1146).
pub struct PhoneLegacyMigration {
    directory: PathBuf,
    legacy_keychain_account: Option<String>,
    key_deleter: Arc<dyn LegacyPhoneKeyDeleter>,
    hook: Arc<dyn PhoneMigrationStepHook>,
}

impl PhoneLegacyMigration {
    pub fn new(
        directory: PathBuf,
        legacy_keychain_account: Option<String>,
        key_deleter: Arc<dyn LegacyPhoneKeyDeleter>,
    ) -> Self {
        Self {
            directory,
            legacy_keychain_account,
            key_deleter,
            hook: Arc::new(NoopPhoneMigrationHook),
        }
    }

    #[cfg(test)]
    pub fn with_step_hook(mut self, hook: Arc<dyn PhoneMigrationStepHook>) -> Self {
        self.hook = hook;
        self
    }

    /// Inspects `directory` and, ONLY if positively identified legacy phone
    /// state (or an interrupted migration journal) is present, retires it in
    /// crash-resumable order without contacting any server or relay.
    pub fn run(&self) -> Result<PhoneMigrationOutcome, PhoneCustodyError> {
        let legacy_state = match inspect_phone_legacy_state(&self.directory)? {
            PhoneLegacyInspection::Clean => return Ok(PhoneMigrationOutcome::NoActionNeeded),
            PhoneLegacyInspection::CurrentIdentity(record) => {
                return Ok(PhoneMigrationOutcome::AlreadyCurrent {
                    fingerprint: record.fingerprint,
                });
            }
            PhoneLegacyInspection::DamagedCurrent { detail } => {
                return Ok(PhoneMigrationOutcome::RefusedDamaged { detail });
            }
            PhoneLegacyInspection::UnknownFuture { detail } => {
                return Ok(PhoneMigrationOutcome::RefusedUnknownFuture { detail });
            }
            PhoneLegacyInspection::Legacy(state) => state,
        };

        let journal_path = self.directory.join(LEGACY_PHONE_MIGRATION_JOURNAL_FILE);
        let (mut journal, resumed_from_journal) = match legacy_state {
            PhoneLegacyState::Interrupted(journal) => (journal, true),
            PhoneLegacyState::LegacyDeviceKey {
                device_name,
                legacy_fingerprint,
            } => (
                PhoneMigrationJournal {
                    version: PHONE_MIGRATION_JOURNAL_VERSION,
                    device_name,
                    legacy_fingerprint: Some(legacy_fingerprint),
                    legacy_keychain_account: self.legacy_keychain_account.clone(),
                    completed_steps: Vec::new(),
                },
                false,
            ),
        };

        let mut report = PhoneMigrationReport {
            resumed_from_journal,
            preserved_device_name: journal.device_name.clone(),
            legacy_fingerprint: journal.legacy_fingerprint.clone(),
            ..PhoneMigrationReport::default()
        };

        // Step 1: Write durable migration journal capturing preserved device name.
        if !journal.is_completed(PhoneMigrationStep::WriteJournal) {
            self.hook.before_step(PhoneMigrationStep::WriteJournal)?;
            journal.mark_completed(PhoneMigrationStep::WriteJournal);
            journal.write_file(&journal_path)?;
            self.hook.after_step(PhoneMigrationStep::WriteJournal)?;
        }

        // Step 2: Drop remote-specific files and drafts (`remotes.json`, `relays.json`,
        // `drafts.json`, etc.), keeping `thin-client.json`, `phone-identity.json`, and journal.
        self.run_step(
            PhoneMigrationStep::ClearRemoteStateAndDrafts,
            &mut journal,
            || {
                report.remote_files_removed = clear_phone_remote_files(&self.directory)?;
                Ok(())
            },
        )?;

        // Step 3: Reset `thin-client.json` keeping ONLY device name (`pair_again: false` —
        // no migration notice, wizard, or retained device list).
        let device_name = journal.device_name.clone();
        self.run_step(PhoneMigrationStep::ResetDeviceRecord, &mut journal, || {
            let records = Records::open(self.directory.clone()).map_err(|err| {
                PhoneCustodyError::Persistence {
                    message: format!("Could not open phone records directory: {err:#}"),
                }
            })?;
            let clean_record = DeviceRecord::named(device_name);
            records
                .write(&clean_record)
                .map_err(|err| PhoneCustodyError::Persistence {
                    message: format!("Could not update phone device record: {err:#}"),
                })?;
            Ok(())
        })?;

        // Step 4: Best-effort delete legacy Keychain key (never fails migration).
        let legacy_account = journal.legacy_keychain_account.clone();
        self.run_step(
            PhoneMigrationStep::DeleteLegacyKeyBestEffort,
            &mut journal,
            || {
                report.legacy_key_deletion_attempted = true;
                match self
                    .key_deleter
                    .delete_legacy_key(legacy_account.as_deref())
                {
                    Ok(()) => report.legacy_key_deleted = true,
                    Err(err) => {
                        tracing::warn!(
                            "best-effort deletion of legacy phone identity key failed: {err}"
                        );
                    }
                }
                Ok(())
            },
        )?;

        // Step 5: Remove migration journal. Creation of new PQ phone identity
        // remains deferred to first use!
        self.hook.before_step(PhoneMigrationStep::RemoveJournal)?;
        remove_file_if_present(&journal_path)?;
        self.hook.after_step(PhoneMigrationStep::RemoveJournal)?;

        Ok(PhoneMigrationOutcome::Retired(report))
    }

    fn run_step(
        &self,
        step: PhoneMigrationStep,
        journal: &mut PhoneMigrationJournal,
        action: impl FnOnce() -> Result<(), PhoneCustodyError>,
    ) -> Result<(), PhoneCustodyError> {
        if journal.is_completed(step) {
            return Ok(());
        }
        self.hook.before_step(step)?;
        action()?;
        journal.mark_completed(step);
        journal.write_file(&self.directory.join(LEGACY_PHONE_MIGRATION_JOURNAL_FILE))?;
        self.hook.after_step(step)?;
        Ok(())
    }
}

fn clear_phone_remote_files(directory: &Path) -> Result<usize, PhoneCustodyError> {
    let entries = fs::read_dir(directory).map_err(|err| PhoneCustodyError::Persistence {
        message: format!("Could not list {}: {err}", directory.display()),
    })?;
    let mut removed_count = 0usize;
    for entry in entries {
        let entry = entry.map_err(|err| PhoneCustodyError::Persistence {
            message: format!("Could not read directory entry: {err}"),
        })?;
        let name = entry.file_name();
        if name == RECORD_FILE
            || name == PHONE_IDENTITY_FILE
            || name == LEGACY_PHONE_MIGRATION_JOURNAL_FILE
        {
            continue;
        }
        let path = entry.path();
        let removed = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        removed.map_err(|err| PhoneCustodyError::Persistence {
            message: format!("Could not remove {}: {err}", path.display()),
        })?;
        removed_count += 1;
    }
    Ok(removed_count)
}

fn remove_file_if_present(path: &Path) -> Result<(), PhoneCustodyError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(PhoneCustodyError::Persistence {
            message: format!("Could not remove {}: {err}", path.display()),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use serde_json::json;
    use shaman_pairing::{REMOTES_FILE, relay::RELAYS_FILE};

    use super::*;
    use crate::drafts::DRAFTS_FILE;

    #[derive(Default)]
    struct SpyPhoneKeyDeleter {
        calls: Mutex<Vec<Option<String>>>,
        fail: AtomicBool,
    }

    impl LegacyPhoneKeyDeleter for SpyPhoneKeyDeleter {
        fn delete_legacy_key(&self, account: Option<&str>) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(account.map(ToOwned::to_owned));
            if self.fail.load(Ordering::SeqCst) {
                return Err("Keychain locked".to_owned());
            }
            Ok(())
        }
    }

    struct InterruptPhoneStep {
        target: PhoneMigrationStep,
        after: bool,
        fired: AtomicBool,
    }

    impl InterruptPhoneStep {
        fn before(target: PhoneMigrationStep) -> Arc<Self> {
            Arc::new(Self {
                target,
                after: false,
                fired: AtomicBool::new(false),
            })
        }

        fn after(target: PhoneMigrationStep) -> Arc<Self> {
            Arc::new(Self {
                target,
                after: true,
                fired: AtomicBool::new(false),
            })
        }
    }

    impl PhoneMigrationStepHook for InterruptPhoneStep {
        fn before_step(&self, step: PhoneMigrationStep) -> Result<(), PhoneCustodyError> {
            if !self.after && step == self.target && !self.fired.swap(true, Ordering::SeqCst) {
                return Err(PhoneCustodyError::Persistence {
                    message: format!("simulated phone crash before {step:?}"),
                });
            }
            Ok(())
        }

        fn after_step(&self, step: PhoneMigrationStep) -> Result<(), PhoneCustodyError> {
            if self.after && step == self.target && !self.fired.swap(true, Ordering::SeqCst) {
                return Err(PhoneCustodyError::Persistence {
                    message: format!("simulated phone crash after {step:?}"),
                });
            }
            Ok(())
        }
    }

    fn legacy_fp(byte: u8) -> String {
        Fingerprint::from_bytes([byte; 32]).to_hex()
    }

    fn seed_legacy_phone_dir(dir: &Path, device_name: &str) {
        let device = json!({
            "name": device_name,
            "key": {
                "fingerprint": legacy_fp(0x42),
                "certificate": STANDARD.encode(b"fake-legacy-p256-cert-der")
            },
            "pair_again": false,
            "turned": ["desk", "lab"],
            "workspaces": {
                "desk": { "path": "/repo/shaman", "name": "shaman" }
            },
            "agents": {}
        });
        fs::write(
            dir.join(RECORD_FILE),
            serde_json::to_vec_pretty(&device).unwrap(),
        )
        .unwrap();
        fs::write(dir.join(REMOTES_FILE), br#"[{"name":"desk"}]"#).unwrap();
        fs::write(
            dir.join(RELAYS_FILE),
            br#"[{"address":"https://relay.example.com","logged_in":true}]"#,
        )
        .unwrap();
        fs::write(
            dir.join(DRAFTS_FILE),
            br#"{"new-session":"unsent draft on old pairing"}"#,
        )
        .unwrap();
    }

    #[test]
    fn retires_legacy_phone_state_keeping_name_dropping_remotes_and_drafts_and_deferring_creation()
    {
        let dir = tempfile::tempdir().unwrap();
        seed_legacy_phone_dir(dir.path(), "Jake's iPhone");
        let deleter = Arc::new(SpyPhoneKeyDeleter::default());
        deleter.fail.store(true, Ordering::SeqCst);

        let outcome = PhoneLegacyMigration::new(
            dir.path().to_path_buf(),
            Some("legacy-p256-key".to_owned()),
            deleter.clone(),
        )
        .run()
        .unwrap();

        let PhoneMigrationOutcome::Retired(report) = outcome else {
            panic!("expected Retired, got {outcome:?}");
        };
        assert!(!report.resumed_from_journal);
        assert_eq!(report.preserved_device_name, "Jake's iPhone");
        assert_eq!(report.legacy_fingerprint, Some(legacy_fp(0x42)));
        assert_eq!(report.remote_files_removed, 3);
        assert!(report.legacy_key_deletion_attempted);
        assert!(!report.legacy_key_deleted);
        assert_eq!(
            *deleter.calls.lock().unwrap(),
            vec![Some("legacy-p256-key".to_owned())]
        );

        // Remote state and drafts dropped; new PQ identity creation deferred to first use!
        assert!(!dir.path().join(REMOTES_FILE).exists());
        assert!(!dir.path().join(RELAYS_FILE).exists());
        assert!(!dir.path().join(DRAFTS_FILE).exists());
        assert!(!dir.path().join(PHONE_IDENTITY_FILE).exists());
        assert!(
            !dir.path()
                .join(LEGACY_PHONE_MIGRATION_JOURNAL_FILE)
                .exists()
        );

        // Device name preserved; remote-specific fields cleared; NO migration notice!
        let records = Records::open(dir.path().to_path_buf()).unwrap();
        let cleaned = records.read().unwrap();
        assert_eq!(cleaned.name, "Jake's iPhone");
        let raw_device: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(RECORD_FILE)).unwrap()).unwrap();
        assert!(raw_device.get("key").is_none());
        assert!(
            !cleaned.pair_again,
            "automatic cutover shows no migration notice"
        );
        assert!(cleaned.turned.is_empty());
        assert!(cleaned.workspaces.is_empty());
        assert!(cleaned.agents.is_empty());

        // Subsequent run is a no-op.
        let second = PhoneLegacyMigration::new(
            dir.path().to_path_buf(),
            Some("legacy-p256-key".to_owned()),
            deleter,
        )
        .run()
        .unwrap();
        assert_eq!(second, PhoneMigrationOutcome::NoActionNeeded);
    }

    #[test]
    fn never_mistakes_damaged_current_or_unknown_future_phone_state_for_legacy() {
        // 1. Damaged `phone-identity.json` -> RefusedDamaged, remotes & drafts preserved!
        let dir = tempfile::tempdir().unwrap();
        seed_legacy_phone_dir(dir.path(), "Work Phone");
        fs::write(dir.path().join(PHONE_IDENTITY_FILE), b"{corrupt").unwrap();
        let outcome = PhoneLegacyMigration::new(
            dir.path().to_path_buf(),
            None,
            Arc::new(NoopLegacyPhoneKeyDeleter),
        )
        .run()
        .unwrap();
        assert!(matches!(
            outcome,
            PhoneMigrationOutcome::RefusedDamaged { .. }
        ));
        assert!(dir.path().join(REMOTES_FILE).exists());
        assert!(dir.path().join(DRAFTS_FILE).exists());
        assert!(dir.path().join(PHONE_IDENTITY_FILE).exists());

        // 2. Unknown future `phone-identity.json` -> RefusedUnknownFuture, everything preserved!
        let dir2 = tempfile::tempdir().unwrap();
        seed_legacy_phone_dir(dir2.path(), "Future Phone");
        fs::write(
            dir2.path().join(PHONE_IDENTITY_FILE),
            serde_json::to_vec(&json!({
                "format": 2,
                "strategy": "hardware",
                "algorithm": "ml_dsa_87",
                "fingerprint": legacy_fp(1),
                "keychain_account": "pq-1",
                "envelope_checksum": legacy_fp(2)
            }))
            .unwrap(),
        )
        .unwrap();
        let outcome2 = PhoneLegacyMigration::new(
            dir2.path().to_path_buf(),
            None,
            Arc::new(NoopLegacyPhoneKeyDeleter),
        )
        .run()
        .unwrap();
        assert!(matches!(
            outcome2,
            PhoneMigrationOutcome::RefusedUnknownFuture { .. }
        ));
        assert!(dir2.path().join(REMOTES_FILE).exists());
        assert!(dir2.path().join(DRAFTS_FILE).exists());

        // 3. Valid current PQ `phone-identity.json` -> AlreadyCurrent, untouched!
        let dir3 = tempfile::tempdir().unwrap();
        seed_legacy_phone_dir(dir3.path(), "Current Phone");
        fs::write(
            dir3.path().join(PHONE_IDENTITY_FILE),
            serde_json::to_vec(&json!({
                "format": 1,
                "strategy": "hardware",
                "algorithm": "ml_dsa_87",
                "fingerprint": legacy_fp(7),
                "keychain_account": "pq-current",
                "envelope_checksum": legacy_fp(8)
            }))
            .unwrap(),
        )
        .unwrap();
        let outcome3 = PhoneLegacyMigration::new(
            dir3.path().to_path_buf(),
            None,
            Arc::new(NoopLegacyPhoneKeyDeleter),
        )
        .run()
        .unwrap();
        assert_eq!(
            outcome3,
            PhoneMigrationOutcome::AlreadyCurrent {
                fingerprint: legacy_fp(7)
            }
        );
        assert!(dir3.path().join(REMOTES_FILE).exists());
        assert!(dir3.path().join(DRAFTS_FILE).exists());
    }

    #[test]
    fn interrupts_and_resumes_safely_before_and_after_every_durable_phone_step() {
        for &step in &PhoneMigrationStep::ALL_IN_ORDER {
            for after in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                seed_legacy_phone_dir(dir.path(), "Travel iPhone");
                let deleter = Arc::new(SpyPhoneKeyDeleter::default());
                let hook = if after {
                    InterruptPhoneStep::after(step)
                } else {
                    InterruptPhoneStep::before(step)
                };

                let err = PhoneLegacyMigration::new(
                    dir.path().to_path_buf(),
                    Some("legacy-p256-item".to_owned()),
                    deleter.clone(),
                )
                .with_step_hook(hook)
                .run()
                .expect_err(&format!(
                    "expected crash {} {step:?}",
                    if after { "after" } else { "before" }
                ));
                assert!(err.to_string().contains("simulated phone crash"));

                let journal_present = !matches!(
                    (step, after),
                    (PhoneMigrationStep::WriteJournal, false)
                        | (PhoneMigrationStep::RemoveJournal, true)
                );
                assert_eq!(
                    has_pending_phone_legacy_migration(dir.path()).unwrap(),
                    journal_present
                );

                // Resume cleanly.
                let resumed = PhoneLegacyMigration::new(
                    dir.path().to_path_buf(),
                    Some("legacy-p256-item".to_owned()),
                    deleter.clone(),
                )
                .run()
                .unwrap();

                if step == PhoneMigrationStep::RemoveJournal && after {
                    assert_eq!(resumed, PhoneMigrationOutcome::NoActionNeeded);
                } else {
                    let PhoneMigrationOutcome::Retired(report) = resumed else {
                        panic!(
                            "expected Retired on resume for {step:?} (after={after}), got {resumed:?}"
                        );
                    };
                    assert_eq!(report.resumed_from_journal, journal_present);
                    assert_eq!(report.preserved_device_name, "Travel iPhone");
                }

                // Final state invariant: device name preserved, all remotes/relays/drafts/journal gone,
                // no new PQ identity created, legacy Keychain item deleted best-effort once!
                assert!(!dir.path().join(REMOTES_FILE).exists());
                assert!(!dir.path().join(RELAYS_FILE).exists());
                assert!(!dir.path().join(DRAFTS_FILE).exists());
                assert!(!dir.path().join(PHONE_IDENTITY_FILE).exists());
                assert!(
                    !dir.path()
                        .join(LEGACY_PHONE_MIGRATION_JOURNAL_FILE)
                        .exists()
                );
                let cleaned = Records::open(dir.path().to_path_buf())
                    .unwrap()
                    .read()
                    .unwrap();
                assert_eq!(cleaned.name, "Travel iPhone");
                let raw_device: serde_json::Value =
                    serde_json::from_slice(&fs::read(dir.path().join(RECORD_FILE)).unwrap())
                        .unwrap();
                assert!(raw_device.get("key").is_none());
                assert!(!cleaned.pair_again);
                assert_eq!(
                    *deleter.calls.lock().unwrap(),
                    vec![Some("legacy-p256-item".to_owned())]
                );
            }
        }
    }
}

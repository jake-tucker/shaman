//! This device: the name the phone goes by and the key it proves itself by,
//! kept in the thin Client's own file, and what "This device" shows of them.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use shaman_client_model::identity_copy::NO_IDENTITY_CREATED_YET;
use shaman_identity::{FORMAT_V1, Fingerprint};
use shaman_protocol::AgentSelection;

use crate::{
    pq_identity::{
        PHONE_IDENTITY_FILE, PHONE_LINGERING_AUTHORITY_WARNING, PhoneIdentityRecord,
        PhoneKeyAlgorithm, UNKNOWN_PHONE_IDENTITY_MESSAGE,
    },
    visuals::{VisualDisplay, VisualDisplaySetting},
};

/// The thin Client's own file in its directory, beside the records it keeps
/// in the Server's shapes.
pub(crate) const RECORD_FILE: &str = "thin-client.json";

/// The name a phone is first offered as, until it is given one.
const FIRST_NAME: &str = "iPhone";

/// Classification of this phone's persisted local identity record on disk.
///
/// Determined strictly by reading local metadata without probing hardware or
/// touching the Secure Enclave.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LocalPhoneIdentityState {
    Absent,
    Present,
    Unreadable,
    Unusable,
    Unsupported,
}

/// What "This device" shows.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ThisDevice {
    /// The name this phone gives itself pairing with a Server.
    pub name: String,
    /// What a change to the name reaches.
    pub name_note: String,
    /// The fingerprint of this phone's identity key, whole, as a Serving
    /// Server shows this phone among its Peers.
    pub fingerprint: String,
    /// Quiet local identity summary leading with actual storage then algorithm
    /// (for example `"In the Secure Enclave (ML-DSA-87)"`), or `"No identity
    /// created yet"` only when absent, or an explicit unreadable/unusable/
    /// unsupported description. Computed without probing hardware.
    pub identity_status: String,
    /// Classification of the persisted local phone identity record.
    pub identity_state: LocalPhoneIdentityState,
    /// Said where the phone has a new key and so must pair again with every
    /// Server it had, until it is dismissed.
    pub pair_again: Option<String>,
    /// Lingering-authority warning surfaced beside `pair_again` whenever the
    /// phone's identity was replaced or recovered (ADR-0116, Spec #1130).
    pub lingering_authority_warning: Option<String>,
    /// The version of the protocol the core states to every Server.
    pub protocol_version: u32,
    /// How published HTML visuals are displayed on this device, persisted in
    /// the core's directory (never `UserDefaults`).
    pub visual_display: VisualDisplaySetting,
}

impl ThisDevice {
    /// What "This device" shows of `record` in `directory`, on a phone speaking
    /// `protocol`. Reads persisted metadata only; never touches the Secure
    /// Enclave or Keychain.
    pub(crate) fn of(
        record: &DeviceRecord,
        directory: &Path,
        protocol: shaman_pairing::PairingProtocol,
    ) -> Self {
        let (identity_state, identity_status, fingerprint) =
            inspect_phone_identity(directory, record);
        Self {
            name: record.name.clone(),
            name_note: "Servers paired from now on know this phone by this name. Those already \
                        paired keep the name they were given."
                .to_owned(),
            fingerprint,
            identity_status,
            identity_state,
            pair_again: record.pair_again.then(|| {
                "This phone has a new identity key, so no server it was paired with knows it \
                 any more. Pair with each of them again."
                    .to_owned()
            }),
            lingering_authority_warning: record
                .pair_again
                .then(|| PHONE_LINGERING_AUTHORITY_WARNING.to_owned()),
            protocol_version: protocol.version,
            visual_display: VisualDisplaySetting::of(record.visual_display),
        }
    }
}

/// Inspects persisted local phone identity metadata on disk without probing the
/// Secure Enclave or Keychain.
fn inspect_phone_identity(
    directory: &Path,
    _record: &DeviceRecord,
) -> (LocalPhoneIdentityState, String, String) {
    let pq_path = directory.join(PHONE_IDENTITY_FILE);
    match std::fs::read(&pq_path) {
        Ok(bytes) => {
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                return (
                    LocalPhoneIdentityState::Unreadable,
                    "Saved identity record cannot be read.".to_owned(),
                    String::new(),
                );
            };
            if let Some(format) = value.get("format").and_then(serde_json::Value::as_u64)
                && format != u64::from(FORMAT_V1)
            {
                return (
                    LocalPhoneIdentityState::Unsupported,
                    UNKNOWN_PHONE_IDENTITY_MESSAGE.to_owned(),
                    String::new(),
                );
            }
            if let Some(strategy) = value.get("strategy").and_then(serde_json::Value::as_str)
                && strategy != "hardware"
            {
                return (
                    LocalPhoneIdentityState::Unsupported,
                    UNKNOWN_PHONE_IDENTITY_MESSAGE.to_owned(),
                    String::new(),
                );
            }
            if let Some(alg) = value.get("algorithm").and_then(serde_json::Value::as_str)
                && !matches!(alg, "ml_dsa_87" | "ml_dsa_65")
            {
                return (
                    LocalPhoneIdentityState::Unsupported,
                    UNKNOWN_PHONE_IDENTITY_MESSAGE.to_owned(),
                    String::new(),
                );
            }
            let Ok(pq) = serde_json::from_value::<PhoneIdentityRecord>(value) else {
                return (
                    LocalPhoneIdentityState::Unreadable,
                    "Saved identity record cannot be read.".to_owned(),
                    String::new(),
                );
            };
            if pq.keychain_account.trim().is_empty()
                || Fingerprint::from_hex(&pq.fingerprint).is_err()
                || Fingerprint::from_hex(&pq.envelope_checksum).is_err()
            {
                return (
                    LocalPhoneIdentityState::Unusable,
                    "Saved identity record is damaged and cannot be used.".to_owned(),
                    pq.fingerprint,
                );
            }
            let alg = match pq.algorithm {
                PhoneKeyAlgorithm::MlDsa87 => "ML-DSA-87",
                PhoneKeyAlgorithm::MlDsa65 => "ML-DSA-65",
            };
            (
                LocalPhoneIdentityState::Present,
                format!("In the Secure Enclave ({alg})"),
                pq.fingerprint,
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            LocalPhoneIdentityState::Absent,
            NO_IDENTITY_CREATED_YET.to_owned(),
            String::new(),
        ),
        Err(_) => (
            LocalPhoneIdentityState::Unreadable,
            "Saved identity record cannot be read.".to_owned(),
            String::new(),
        ),
    }
}

/// What the thin Client's own file holds.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct DeviceRecord {
    /// The name, as the Serving side would keep it.
    #[serde(default = "first_name")]
    pub name: String,
    /// Whether the phone is yet to be told it must pair again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pair_again: bool,
    /// The Remotes, by name, in the order they were last turned toward by any
    /// window, the latest first: a new window's Outlook stands at the first
    /// still held.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turned: Vec<String>,
    /// The Workspace last turned toward on each Remote by any window, by the
    /// Remote's name: where a Session begun there in a new window begins.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspaces: BTreeMap<String, RememberedWorkspace>,
    /// The Agents Sessions were most recently begun with from the Landing on
    /// each Remote, by the Remote's name, the latest first: the combinations
    /// its model selector stands as tiles.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, Vec<AgentSelection>>,
    /// How published HTML visuals are displayed on this device (default
    /// `interactive`), persisted in `thin-client.json` inside the core's
    /// directory.
    #[serde(default)]
    pub visual_display: VisualDisplay,
}

/// A Workspace of a Remote, as the Outlook remembers it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct RememberedWorkspace {
    /// Its path on the Remote, as the Remote spells it.
    pub path: PathBuf,
    /// Its name, as the Remote names it.
    pub name: String,
}

impl DeviceRecord {
    /// The record of a phone called `name`, and nothing else.
    pub fn named(name: String) -> Self {
        Self {
            name,
            pair_again: false,
            turned: Vec::new(),
            workspaces: BTreeMap::new(),
            agents: BTreeMap::new(),
            visual_display: VisualDisplay::default(),
        }
    }

    /// Turns the Outlook toward the Remote `remote`, first among those
    /// turned toward, and toward its Workspace `workspace` where one is
    /// given, which is remembered for it; given none, the one remembered
    /// stays.
    pub fn turn(&mut self, remote: &str, workspace: Option<RememberedWorkspace>) {
        self.turned.retain(|held| held != remote);
        self.turned.insert(0, remote.to_owned());
        if let Some(workspace) = workspace {
            self.workspaces.insert(remote.to_owned(), workspace);
        }
    }
}

impl DeviceRecord {
    /// Remembers whatever was remembered of the Remote `from` of the Remote
    /// `to`, which is what it is called now.
    pub fn rename(&mut self, from: &str, to: &str) {
        for turned in &mut self.turned {
            if turned == from {
                to.clone_into(turned);
            }
        }
        if let Some(workspace) = self.workspaces.remove(from) {
            self.workspaces.insert(to.to_owned(), workspace);
        }
        if let Some(agents) = self.agents.remove(from) {
            self.agents.insert(to.to_owned(), agents);
        }
    }

    /// Forgets whatever was remembered of the Remote `remote`.
    pub fn forget(&mut self, remote: &str) {
        self.turned.retain(|turned| turned != remote);
        self.workspaces.remove(remote);
        self.agents.remove(remote);
    }

    /// Keeps `agent`, which a Session was just begun with on the Remote
    /// `remote`, first among the ones begun with there, as `offer`, what
    /// that Remote offers, tells one combination from another.
    pub fn began_with(
        &mut self,
        remote: &str,
        agent: AgentSelection,
        offer: &crate::models::Offer,
    ) {
        offer.used(self.agents.entry(remote.to_owned()).or_default(), agent);
    }
}

impl Default for DeviceRecord {
    fn default() -> Self {
        Self::named(first_name())
    }
}

fn first_name() -> String {
    FIRST_NAME.to_owned()
}

/// The directory a thin Client keeps everything in.
#[derive(Clone)]
pub(crate) struct Records {
    directory: PathBuf,
}

impl Records {
    /// The records in `directory`, made where it is absent, with any
    /// replacement a write left as the app was ended midway removed.
    pub fn open(directory: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("make the directory {}", directory.display()))?;
        let records = Self { directory };
        records.remove_stale_replacements();
        Ok(records)
    }

    /// Removes every file a write made to replace a record by rename and
    /// left behind, as the app being ended before the rename leaves one.
    /// Nothing writes while the core opens, so none is under way.
    fn remove_stale_replacements(&self) {
        let Ok(entries) = std::fs::read_dir(&self.directory) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(".replacing-")
                && name.ends_with(".tmp")
                && let Err(error) = std::fs::remove_file(entry.path())
            {
                tracing::warn!("a replacement left behind was not removed: {error}");
            }
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn file(&self) -> PathBuf {
        self.directory.join(RECORD_FILE)
    }

    /// What the file holds, or what a new phone starts with where there is
    /// none.
    pub fn read(&self) -> Result<DeviceRecord> {
        shaman_pairing::read_records(&self.file())
    }

    /// Replaces the file with `record`, whole or not at all.
    pub fn write(&self, record: &DeviceRecord) -> Result<()> {
        shaman_pairing::write_private_json(&self.file(), record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remembered(name: &str) -> RememberedWorkspace {
        RememberedWorkspace {
            path: PathBuf::from(name),
            name: name.to_owned(),
        }
    }

    #[test]
    fn a_replacement_a_write_left_behind_is_removed_as_the_records_open() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join(".replacing-a1b2c3.tmp"),
            b"{\"name\":",
        )
        .unwrap();
        std::fs::write(directory.path().join(RECORD_FILE), b"{}").unwrap();

        Records::open(directory.path().to_owned()).unwrap();
        let mut held = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        held.sort();
        assert_eq!(held, [RECORD_FILE]);
    }

    #[test]
    fn a_workspace_turned_toward_replaces_the_one_remembered_and_none_keeps_it() {
        let mut record = DeviceRecord::default();
        record.turn("desk", Some(remembered("dotfiles")));
        record.turn("lab", None);
        record.turn("desk", Some(remembered("shaman")));
        assert_eq!(record.turned, ["desk", "lab"]);
        assert_eq!(record.workspaces.get("desk"), Some(&remembered("shaman")));

        record.turn("desk", None);
        assert_eq!(
            record.workspaces.get("desk"),
            Some(&remembered("shaman")),
            "turning toward the Remote alone keeps its Workspace"
        );
        assert_eq!(record.workspaces.get("lab"), None);
    }

    fn agent(model: &str) -> AgentSelection {
        AgentSelection {
            provider: shaman_protocol::ProviderId::new("claude"),
            model: shaman_protocol::ModelId::new(model),
            options: Vec::new(),
        }
    }

    #[test]
    fn the_agents_sessions_were_begun_with_are_kept_for_each_remote_the_latest_first() {
        let mut record = DeviceRecord::default();
        let offer = crate::models::Offer::naming(agent("sonnet"));
        record.began_with("desk", agent("fable"), &offer);
        record.began_with("lab", agent("haiku"), &offer);
        record.began_with("desk", agent("opus"), &offer);
        record.began_with("desk", agent("fable"), &offer);
        assert_eq!(record.agents["desk"], [agent("fable"), agent("opus")]);

        // Kept in the file, and read from one written before any was.
        let kept: DeviceRecord =
            serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap();
        assert_eq!(kept.agents, record.agents);
        let before: DeviceRecord = serde_json::from_str("{}").unwrap();
        assert!(before.agents.is_empty());

        record.rename("desk", "study");
        assert_eq!(record.agents["study"], [agent("fable"), agent("opus")]);
        assert!(!record.agents.contains_key("desk"));
        record.forget("study");
        assert!(!record.agents.contains_key("study"));
        assert_eq!(record.agents["lab"], [agent("haiku")]);
    }

    #[test]
    fn what_was_remembered_of_a_remote_goes_with_its_name_and_is_forgotten_with_it() {
        let mut record = DeviceRecord::default();
        record.turn("lab", Some(remembered("notes")));
        record.turn("desk", Some(remembered("shaman")));

        record.rename("desk", "study");
        assert_eq!(record.turned, ["study", "lab"], "in its place");
        assert_eq!(record.workspaces.get("study"), Some(&remembered("shaman")));
        assert_eq!(record.workspaces.get("desk"), None);

        record.forget("study");
        assert_eq!(record.turned, ["lab"]);
        assert_eq!(record.workspaces.get("study"), None);
        assert_eq!(record.workspaces.get("lab"), Some(&remembered("notes")));
    }

    #[test]
    fn this_device_reads_phone_identity_states_from_disk_without_hardware_probes() {
        let dir = tempfile::tempdir().unwrap();
        let protocol = shaman_pairing::PairingProtocol::CURRENT;

        // Absent when neither phone-identity.json nor legacy key exists.
        let mut record = DeviceRecord::default();
        let absent = ThisDevice::of(&record, dir.path(), protocol);
        assert_eq!(absent.identity_state, LocalPhoneIdentityState::Absent);
        assert_eq!(absent.identity_status, NO_IDENTITY_CREATED_YET);
        assert_eq!(absent.fingerprint, "");
        assert_eq!(absent.lingering_authority_warning, None);

        // Present ML-DSA-87 record on disk.
        let fp = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
        let checksum = "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff";
        let pq_record = PhoneIdentityRecord {
            format: FORMAT_V1,
            strategy: "hardware".to_owned(),
            algorithm: PhoneKeyAlgorithm::MlDsa87,
            fingerprint: fp.to_owned(),
            keychain_account: "shaman-phone-pq-1".to_owned(),
            envelope_checksum: checksum.to_owned(),
        };
        std::fs::write(
            dir.path().join(PHONE_IDENTITY_FILE),
            serde_json::to_vec(&pq_record).unwrap(),
        )
        .unwrap();
        let present = ThisDevice::of(&record, dir.path(), protocol);
        assert_eq!(present.identity_state, LocalPhoneIdentityState::Present);
        assert_eq!(present.identity_status, "In the Secure Enclave (ML-DSA-87)");
        assert_eq!(present.fingerprint, fp);

        // Present ML-DSA-65 record on disk + pair_again carries lingering-authority warning.
        record.pair_again = true;
        let pq_65 = PhoneIdentityRecord {
            algorithm: PhoneKeyAlgorithm::MlDsa65,
            ..pq_record
        };
        std::fs::write(
            dir.path().join(PHONE_IDENTITY_FILE),
            serde_json::to_vec(&pq_65).unwrap(),
        )
        .unwrap();
        let present_65 = ThisDevice::of(&record, dir.path(), protocol);
        assert_eq!(present_65.identity_state, LocalPhoneIdentityState::Present);
        assert_eq!(
            present_65.identity_status,
            "In the Secure Enclave (ML-DSA-65)"
        );
        assert_eq!(
            present_65.lingering_authority_warning.as_deref(),
            Some(PHONE_LINGERING_AUTHORITY_WARNING)
        );

        // Corrupt JSON -> Unreadable (never "No identity created yet").
        std::fs::write(dir.path().join(PHONE_IDENTITY_FILE), b"{not-json").unwrap();
        let unreadable = ThisDevice::of(&record, dir.path(), protocol);
        assert_eq!(
            unreadable.identity_state,
            LocalPhoneIdentityState::Unreadable
        );
        assert_ne!(unreadable.identity_status, NO_IDENTITY_CREATED_YET);

        // Invalid checksum/fingerprint -> Unusable.
        std::fs::write(
            dir.path().join(PHONE_IDENTITY_FILE),
            serde_json::json!({
                "format": 1,
                "strategy": "hardware",
                "algorithm": "ml_dsa_87",
                "fingerprint": "short",
                "keychain_account": "acct",
                "envelope_checksum": "bad"
            })
            .to_string(),
        )
        .unwrap();
        let unusable = ThisDevice::of(&record, dir.path(), protocol);
        assert_eq!(unusable.identity_state, LocalPhoneIdentityState::Unusable);
        assert_ne!(unusable.identity_status, NO_IDENTITY_CREATED_YET);

        // Unknown future format -> Unsupported with exact update guidance.
        std::fs::write(
            dir.path().join(PHONE_IDENTITY_FILE),
            serde_json::json!({
                "format": 99,
                "strategy": "hardware",
                "algorithm": "ml_dsa_87"
            })
            .to_string(),
        )
        .unwrap();
        let unsupported = ThisDevice::of(&record, dir.path(), protocol);
        assert_eq!(
            unsupported.identity_state,
            LocalPhoneIdentityState::Unsupported
        );
        assert_eq!(unsupported.identity_status, UNKNOWN_PHONE_IDENTITY_MESSAGE);
    }

    #[test]
    fn visual_display_persists_in_device_record_and_defaults_to_interactive() {
        let dir = tempfile::tempdir().unwrap();
        let records = Records::open(dir.path().to_owned()).unwrap();

        // Missing field in older thin-client.json defaults to Interactive.
        std::fs::write(dir.path().join(RECORD_FILE), b"{\"name\":\"Pocket\"}").unwrap();
        let loaded = records.read().unwrap();
        assert_eq!(loaded.visual_display, VisualDisplay::Interactive);

        // Persisting OnDemand and Static survives round-trip on disk.
        for mode in [
            VisualDisplay::OnDemand,
            VisualDisplay::Static,
            VisualDisplay::Interactive,
        ] {
            let mut updated = loaded.clone();
            updated.visual_display = mode;
            records.write(&updated).unwrap();
            let reloaded = records.read().unwrap();
            assert_eq!(reloaded.visual_display, mode);
            let shown = ThisDevice::of(
                &reloaded,
                dir.path(),
                shaman_pairing::PairingProtocol::CURRENT,
            );
            assert_eq!(shown.visual_display.selected, mode);
        }
    }
}

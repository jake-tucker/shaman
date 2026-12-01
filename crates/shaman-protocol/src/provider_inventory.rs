//! What a Server says of every Provider it hosts, for its loopback management
//! API alone (ADR-0091): each Provider, where it runs from and what it
//! shadows, whether it is on, how it stands, what is installed of it from the
//! ACP Registry, and the definition the user wrote of it by hand.
//!
//! No Peer asks any of it, so none of it crosses a Pairing: a Peer uses the
//! Providers a Server hosts through its Model Catalog, and only the machine's
//! own Clients set them up. So a definition by hand is told whole here, the
//! values of its `env` included, for the user to edit on their own machine;
//! everywhere else a definition is told by its [`AcpLaunch::outline`].

use serde::{Deserialize, Serialize};

use crate::{
    AcpLaunch, AcpLaunchOutline, ProviderCatalogStatus, ProviderId, ProviderKind, ProviderSource,
    RegistryInstall,
};

/// Every Provider a Server hosts, in listing order: the Native Providers as
/// `codex`, `copilot`, `claude`, then every ACP Provider by ID, those found
/// on this machine and never turned on included.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProviderInventory {
    pub providers: Vec<ProviderInventoryEntry>,
}

impl ProviderInventory {
    /// The entry for `provider`, where it is hosted.
    pub fn entry(&self, provider: &ProviderId) -> Option<&ProviderInventoryEntry> {
        self.providers.iter().find(|entry| entry.id == *provider)
    }
}

/// One Provider a Server hosts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProviderInventoryEntry {
    pub id: ProviderId,
    /// The name a reader knows it by: its `provider.<id>.displayName` pin,
    /// else the name its source gives it, else its ID.
    pub display_name: String,
    pub kind: ProviderKind,
    /// Where it runs from: the first of Manual, ACP Registry and Auto-detected
    /// that offers it, or Native.
    pub source: ProviderSource,
    /// Every other source offering it, which [`Self::source`] shadows, in the
    /// order one would take its place.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shadowed: Vec<ProviderSource>,
    /// Whether the user has it on, its source's default where nothing pins
    /// it.
    pub enabled: bool,
    /// How it stands as this Server last found it, with nothing asked of it
    /// to answer this: [`ProviderCatalogStatus::Disabled`] for one turned
    /// off.
    pub availability: ProviderCatalogStatus,
    /// How it is started, for an ACP Provider: its `env` told by its names
    /// alone, whichever source it runs from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<AcpLaunchOutline>,
    /// What is installed of it from the ACP Registry, where anything is,
    /// whether that runs or a definition by hand shadows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<RegistryInstall>,
    /// The user's definition of it by hand, where they wrote one, whether
    /// that runs or not, as `PUT /v1/providers/manual/{id}` takes it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual: Option<ManualAcpProvider>,
}

/// What `PUT /v1/providers/manual/{id}` answers: the Provider as the Server
/// now hosts it, and how many of its Sessions were Working as the definition
/// changed under them. Each finishes its Turn on the Provider as it was
/// launched before, and the next Turn runs on the edited one.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualAcpProviderSaved {
    pub provider: ProviderInventoryEntry,
    #[serde(default)]
    pub draining_sessions: u32,
}

/// An ACP Provider the user defines by hand, as `PUT
/// /v1/providers/manual/{id}` writes it to the Config Document: its
/// `provider.<id>.acp` and its `provider.<id>.displayName`. Whether it is on,
/// and its Approval Posture, are Settings of their own.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualAcpProvider {
    /// The name a reader knows it by, where the user gives one; none takes
    /// the pin out, so it goes by whatever else names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub acp: AcpLaunch,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AcpEnv;

    #[test]
    fn an_entry_reads_back_as_it_was_told_and_tells_a_launch_by_its_env_names() {
        let launch = AcpLaunch {
            command: "my-acp".to_owned(),
            args: vec!["--acp".to_owned()],
            env: AcpEnv::from([("TOKEN", "a-secret-value")]),
        };
        let entry = ProviderInventoryEntry {
            id: ProviderId::new("my-acp"),
            display_name: "My ACP".to_owned(),
            kind: ProviderKind::Acp,
            source: ProviderSource::Manual,
            shadowed: vec![ProviderSource::AutoDetected],
            enabled: true,
            availability: ProviderCatalogStatus::Fresh,
            launch: Some(launch.outline()),
            registry: None,
            manual: Some(ManualAcpProvider {
                display_name: Some("My ACP".to_owned()),
                acp: launch,
            }),
        };
        let told = serde_json::to_value(&entry).unwrap();
        assert_eq!(told["source"], "manual");
        assert_eq!(told["shadowed"], serde_json::json!(["auto_detected"]));
        assert_eq!(told["launch"]["env"], serde_json::json!(["TOKEN"]));
        assert_eq!(
            told["manual"]["acp"]["env"],
            serde_json::json!({ "TOKEN": "a-secret-value" }),
            "the definition by hand is told whole, for its user to edit"
        );
        assert_eq!(
            serde_json::from_value::<ProviderInventoryEntry>(told).unwrap(),
            entry
        );
    }
}

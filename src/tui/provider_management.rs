//! What the TUI asks of its own Server's loopback Provider routes (ADR-0091),
//! and what those answer: the inventory of every Provider the Server hosts,
//! the ACP Registry, and each act a settings surface takes on a Provider —
//! installing, updating and uninstalling one from the ACP Registry, and
//! defining one by hand or removing that definition.
//!
//! Each surface that asks keeps the request it asked under and takes only
//! the answer to it: the settings panel its lifecycle actions, the ACP
//! Registry browser its installs, the manual form its save. The inventory is
//! the Application's to hold, since every surface presenting the Providers
//! reads the one the Server last told.

use crate::{
    managed_client::{ProviderRefusal, ProviderRefusalKind},
    protocol::{
        AcpChannel, ManualAcpProvider, ManualAcpProviderSaved, ProviderId, ProviderInventory,
        RegistryInstall, RegistryUpdate,
    },
};

/// One request of the Provider routes, by which its answer is known.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ProviderRequest(uuid::Uuid);

impl ProviderRequest {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl Default for ProviderRequest {
    fn default() -> Self {
        Self::new()
    }
}

/// What a surface asks done to one Provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderAsk {
    /// Install it from the ACP Registry, through `channel` where the reader
    /// chose one over the default.
    Install { channel: Option<AcpChannel> },
    /// Update it, installed from the ACP Registry, through the channel kept.
    Update,
    /// Uninstall it, installed from the ACP Registry.
    Uninstall,
    /// Define it by hand, or edit the reader's definition of it.
    Define(ManualAcpProvider),
    /// Take the reader's definition of it by hand away.
    Remove,
}

/// What an act on a Provider came to, where the Server carried it out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderManaged {
    Installed(RegistryInstall),
    Updated(RegistryUpdate),
    Uninstalled,
    Defined(Box<ManualAcpProviderSaved>),
    Removed,
}

/// Why the Server did not do what a Provider route was asked: the kind of
/// refusal its status said, and what it said of it, whole.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderFailure {
    pub kind: ProviderRefusalKind,
    pub message: String,
}

impl ProviderFailure {
    /// The failure an answer of the Provider routes came to: a refusal by
    /// the kind its status said, and anything else as Shaman's own failure.
    pub fn of(error: &anyhow::Error) -> Self {
        let kind = error
            .downcast_ref::<ProviderRefusal>()
            .map_or(ProviderRefusalKind::Failed, |refusal| refusal.kind);
        Self {
            kind,
            message: format!("{error:#}"),
        }
    }

    /// Whether the Server refused because what was asked conflicts with what
    /// it is doing, such as a Session on the Provider at work, which may be
    /// asked again once that is settled.
    pub fn is_conflict(&self) -> bool {
        self.kind == ProviderRefusalKind::Conflict
    }
}

/// The inventory of the Providers the Client's own Server hosts, as it last
/// told it, and the read awaited of it. A newer read supersedes any still
/// out, since each asks for the Server as it is now.
#[derive(Clone, Debug, Default)]
pub(super) struct InventoryHold {
    latest: Option<ProviderInventory>,
    awaited: Option<ProviderRequest>,
}

impl InventoryHold {
    /// Asks for the inventory afresh, answering the request it is asked
    /// under.
    pub(super) fn ask(&mut self) -> ProviderRequest {
        let request = ProviderRequest::new();
        self.awaited = Some(request);
        request
    }

    /// Takes the inventory `request` answered with, where it is the read
    /// awaited, answering whether it was.
    pub(super) fn adopt(&mut self, request: ProviderRequest, inventory: ProviderInventory) -> bool {
        if self.awaited != Some(request) {
            return false;
        }
        self.awaited = None;
        self.latest = Some(inventory);
        true
    }

    /// Takes an inventory the Server told beside an act, which is as new as
    /// any read awaited.
    pub(super) fn adopt_told(&mut self, inventory: ProviderInventory) {
        self.latest = Some(inventory);
    }

    /// Takes the failure of the read `request`, where awaited: the inventory
    /// last told stands.
    pub(super) fn fail(&mut self, request: ProviderRequest) -> bool {
        let awaited = self.awaited == Some(request);
        if awaited {
            self.awaited = None;
        }
        awaited
    }

    pub(super) fn latest(&self) -> Option<&ProviderInventory> {
        self.latest.as_ref()
    }
}

/// What a Provider is called among those the Server hosts: the inventory's
/// name, else its Native name or ID.
pub(super) fn provider_name(
    inventory: Option<&ProviderInventory>,
    provider: &ProviderId,
) -> String {
    inventory
        .and_then(|inventory| inventory.entry(provider))
        .map_or_else(
            || shaman_client_model::providers::name_without_catalog(provider).to_owned(),
            |entry| entry.display_name.clone(),
        )
}

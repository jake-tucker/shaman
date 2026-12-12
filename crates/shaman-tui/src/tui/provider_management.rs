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

use shaman_client_model::provider_management::refusal_sentence;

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
    /// Update it, installed from the ACP Registry, through `channel` where the
    /// reader chose one, else through the channel it was installed from.
    Update { channel: Option<AcpChannel> },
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
    /// the kind its status said, and anything else as Shaman's own failure,
    /// what it said told as a sentence.
    pub fn of(error: &anyhow::Error) -> Self {
        let kind = error
            .downcast_ref::<ProviderRefusal>()
            .map_or(ProviderRefusalKind::Failed, |refusal| refusal.kind);
        Self {
            kind,
            message: refusal_sentence(&format!("{error:#}")),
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
/// told it, and the reads of it asked.
///
/// Reads are coalesced: at most one is out at a time, and asking while one is
/// out only owes one more, asked once that answer lands, since each asks for
/// the Server as it is when it answers. That bounds what a burst of pushes
/// costs, each read having the Server look at the machine again. A look that
/// finds nothing new hosts nothing new, so it pushes no Model Catalog that
/// could ask for another read; one that does find something pushes once, and
/// the read it asks finds the machine as the first left it.
#[derive(Clone, Debug, Default)]
pub(super) struct InventoryHold {
    latest: Option<ProviderInventory>,
    in_flight: Option<ProviderRequest>,
    owed: bool,
    /// Why the newest read failed, until one succeeds.
    failure: Option<String>,
}

impl InventoryHold {
    /// Asks for the inventory afresh, answering the request to send, or
    /// nothing where a read is out already, which owes one more instead.
    pub(super) fn ask(&mut self) -> Option<ProviderRequest> {
        if self.in_flight.is_some() {
            self.owed = true;
            return None;
        }
        let request = ProviderRequest::new();
        self.in_flight = Some(request);
        Some(request)
    }

    /// Takes the inventory `request` answered with, where it is the read out,
    /// answering whether it was, and the read owed to send now, where one is.
    pub(super) fn adopt(
        &mut self,
        request: ProviderRequest,
        inventory: ProviderInventory,
    ) -> (bool, Option<ProviderRequest>) {
        if self.in_flight != Some(request) {
            return (false, None);
        }
        self.latest = Some(inventory);
        self.failure = None;
        (true, self.settle())
    }

    /// Takes an inventory the Server told beside an act, which is as new as
    /// any read out.
    pub(super) fn adopt_told(&mut self, inventory: ProviderInventory) {
        self.latest = Some(inventory);
        self.failure = None;
    }

    /// Takes the failure of the read `request`, where it is the read out: the
    /// inventory last told stands, and why it could not be read is kept to
    /// say. Answers whether it was, and the read owed to send now.
    pub(super) fn fail(
        &mut self,
        request: ProviderRequest,
        message: String,
    ) -> (bool, Option<ProviderRequest>) {
        if self.in_flight != Some(request) {
            return (false, None);
        }
        self.failure = Some(message);
        (true, self.settle())
    }

    /// Ends the read out, asking the one owed in its place.
    fn settle(&mut self) -> Option<ProviderRequest> {
        self.in_flight = None;
        if std::mem::take(&mut self.owed) {
            self.ask()
        } else {
            None
        }
    }

    pub(super) fn latest(&self) -> Option<&ProviderInventory> {
        self.latest.as_ref()
    }

    /// Why the newest read failed, where it did.
    pub(super) fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }
}

/// What the Client's own Server told once it read the ACP Registry afresh
/// for an update check: whether it could only offer what it read before,
/// being offline, and every Provider it hosts as that read left them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdatesChecked {
    pub stale: bool,
    pub inventory: ProviderInventory,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_coalesced_to_one_out_and_one_owed() {
        let mut hold = InventoryHold::default();
        let first = hold.ask().expect("the first read goes out");
        assert_eq!(hold.ask(), None, "a second waits");
        assert_eq!(hold.ask(), None, "and a third is the same one owed");
        let (adopted, owed) = hold.adopt(first, ProviderInventory::default());
        assert!(adopted);
        let owed = owed.expect("the read owed goes out once the first lands");
        let (failed, none) = hold.fail(owed, "gone".to_owned());
        assert!(failed);
        assert_eq!(none, None, "nothing more was owed");
        assert_eq!(hold.failure(), Some("gone"));
        assert!(hold.latest().is_some(), "the inventory last told stands");
    }
}

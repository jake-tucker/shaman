//! Fleet-wide network sharing review model for desktop settings (Spec #1276
//! Phase 3, #1274, #1293).
//!
//! Lists local incoming and outgoing directed pairings on this machine, keyed
//! by `(direction, fingerprint)` so:
//! - renaming a peer or remote keeps selection and state coherent,
//! - multiple local aliases targeting the same outgoing server share one
//!   directed pairing entry,
//! - opposite directions (`A -> This machine` vs `This machine -> A`) remain
//!   strictly independent and never duplicate consent, and
//! - genuine removal or identity replacement produces a new identity with no
//!   inherited selection or consent.
//!
//! Owns all eligibility filtering, bulk expansion previews (naming only
//! locally disclosable relationships and locally known authorised readers —
//! never fetching another machine's reader list), immediate withdrawal plans,
//! and user-facing prose.

use std::collections::{BTreeMap, BTreeSet};

use shaman_protocol::{
    Peer, PeerCapability, PeerGrant, Remote, RemoteStatus, StatedGrant, UpdatePeerRequest,
};
use shaman_text::shown_text::short_fingerprint;

use crate::connectivity::{PresentedAccess, ReceivedNetworkReadGrant};
use crate::paired_peers::{
    EffectiveSharingStatus, PeerNetworkReadRight, PresentedNetworkSharing,
    locally_known_network_readers,
};

/// Section heading for the desktop Network sharing fleet review panel.
pub const FLEET_SHARING_HEADING: &str = "Network sharing";

/// Short explanation shown under the Network sharing heading.
pub const FLEET_SHARING_SUBTITLE: &str = "Review network read access and connection sharing for \
     incoming and outgoing pairings on this machine. No change here alters another machine’s \
     choices.";

/// Shown when this machine has neither incoming nor outgoing pairings.
pub const FLEET_SHARING_EMPTY: &str = "No incoming or outgoing pairings on this machine yet.";

/// Group heading for incoming directed pairings (`Peer → This machine`).
pub const INCOMING_GROUP_LABEL: &str = "Incoming pairings";

/// Group heading for outgoing directed pairings (`This machine → Remote`).
pub const OUTGOING_GROUP_LABEL: &str = "Outgoing pairings";

/// Action button label shown in the network map inspector for locally paired
/// machines, jumping straight to Network sharing settings (#1274).
pub const MANAGE_NETWORK_SHARING_LABEL: &str = "Manage network sharing";

/// Individual action label for granting `network:read` to an incoming peer.
pub const GRANT_READ_ACTION_LABEL: &str = "Grant read access";

/// Individual action label for revoking `network:read` from an incoming peer.
pub const REVOKE_READ_ACTION_LABEL: &str = "Revoke read access";

/// Note explaining why outgoing rows do not expose read-access grant controls.
pub const READ_ACCESS_REMOTE_ONLY_NOTE: &str =
    "Read access for outgoing pairings is granted by the remote server.";

/// Toolbar action label to select every pairing in the fleet list.
pub const SELECT_ALL_LABEL: &str = "Select all";

/// Toolbar action label to clear the current multi-selection.
pub const CLEAR_SELECTION_LABEL: &str = "Clear selection";

/// Short badge label shown on a paused directed pairing row.
pub const PAUSED_BADGE_LABEL: &str = "Paused";

/// Plain-English summary of how many pairings are currently selected in the
/// Network sharing fleet toolbar.
pub fn selection_summary(count: usize) -> String {
    match count {
        0 => "No pairings selected".to_owned(),
        1 => "1 pairing selected".to_owned(),
        n => format!("{n} pairings selected"),
    }
}

/// Formats one or more failed pairing updates for the Network sharing batch
/// refusal banner.
pub fn format_batch_refusals<'a>(refusals: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    refusals
        .into_iter()
        .map(|(label, msg)| format!("{label}: {msg}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Direction of a local pairing relative to this machine.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PairingDirection {
    /// Another machine paired into this machine's Server (`Peer → This machine`).
    Incoming,
    /// This machine paired out to another Server (`This machine → Remote`).
    Outgoing,
}

impl PairingDirection {
    /// Plain-English direction label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Incoming => "Incoming",
            Self::Outgoing => "Outgoing",
        }
    }
}

/// Stable identity key for one directed pairing on this machine, keyed by
/// `(direction, fingerprint)` so renames and aliases preserve identity while
/// opposite directions and replaced identities stay strictly separate (#1274,
/// #1293).
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FleetPairingKey {
    pub direction: PairingDirection,
    pub fingerprint: String,
}

impl FleetPairingKey {
    pub fn incoming(fingerprint: impl Into<String>) -> Self {
        Self {
            direction: PairingDirection::Incoming,
            fingerprint: fingerprint.into(),
        }
    }

    pub fn outgoing(fingerprint: impl Into<String>) -> Self {
        Self {
            direction: PairingDirection::Outgoing,
            fingerprint: fingerprint.into(),
        }
    }

    /// Stable ASCII element-key stem for UI controls.
    pub fn dom_id(&self) -> String {
        match self.direction {
            PairingDirection::Incoming => format!("in-{}", self.fingerprint),
            PairingDirection::Outgoing => format!("out-{}", self.fingerprint),
        }
    }
}

/// Network read access standing for a directed pairing row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FleetNetworkRead {
    /// Incoming peer: this machine controls whether it holds `network:read`.
    Incoming(Option<PeerNetworkReadRight>),
    /// Outgoing remote: read-only on this machine; granted by the remote server.
    Outgoing(ReceivedNetworkReadGrant),
}

/// One directed pairing presented in the desktop Network sharing section.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FleetPairingEntry {
    pub key: FleetPairingKey,
    pub direction: PairingDirection,
    /// Human-readable directed relationship (e.g. `"Mac → This machine"` or
    /// `"This machine → Studio"`).
    pub direction_label: String,
    /// Primary display name of the other machine.
    pub display_name: String,
    /// Additional local aliases targeting the same outgoing server identity.
    pub aliases: Vec<String>,
    /// Short fingerprint for disambiguation.
    pub short_fingerprint: String,
    /// Server target identifier used when issuing loopback administration
    /// requests (`peer.id` for incoming, primary `remote.name` for outgoing).
    pub request_target: String,
    /// Whether this pairing's access is currently paused.
    pub paused: bool,
    /// Whether the pairing currently has a live connection / is reachable.
    pub online: bool,
    /// Short connectivity label (`"Online"` or `"Offline"`).
    pub connectivity_label: &'static str,
    /// Network read access standing for this directed pairing.
    pub network_read: FleetNetworkRead,
    /// Whether this incoming peer currently stores `network:read` in its Grant
    /// (checked independently of `paused` so saved read access can always be
    /// revoked without enabling anything on paused peers).
    pub stored_network_read: bool,
    /// Plain-English read-access status line.
    pub network_read_label: &'static str,
    /// Local sharing choice, confirmed effective status, and any pending
    /// offline withdrawal warning or sync note.
    pub sharing: PresentedNetworkSharing,
}

impl FleetPairingEntry {
    /// Whether this entry is eligible to be granted `network:read` on this
    /// machine (incoming only, not paused, grant known, not already allowed).
    pub const fn can_grant_network_read(&self) -> bool {
        matches!(
            self.network_read,
            FleetNetworkRead::Incoming(Some(PeerNetworkReadRight::NotAllowed))
        ) && !self.paused
    }

    /// Whether this entry is eligible to have `network:read` revoked on this
    /// machine (incoming only, grant known, and stored `network:read` is set —
    /// allowed even on paused peers so saved read access can be revoked
    /// individually or in bulk without ever enabling access on paused peers).
    pub const fn can_revoke_network_read(&self) -> bool {
        matches!(self.network_read, FleetNetworkRead::Incoming(Some(_))) && self.stored_network_read
    }

    /// Whether this entry is eligible for bulk connection-sharing enablement
    /// (not paused, local sharing currently off, and other endpoint does not
    /// lack support).
    pub fn can_enable_sharing_bulk(&self) -> bool {
        !self.paused
            && !self.sharing.local_share
            && self.sharing.effective != EffectiveSharingStatus::OtherNeedsUpdate
    }

    /// Whether this entry is eligible for immediate connection-sharing
    /// withdrawal (local sharing currently on).
    pub const fn can_withdraw_sharing(&self) -> bool {
        self.sharing.local_share
    }

    /// Accessible label for the row's multi-select checkbox.
    pub fn select_a11y_label(&self) -> String {
        format!("Select {}", self.direction_label)
    }

    /// Accessible label for the row's individual `Grant read access` button.
    pub fn grant_read_a11y_label(&self) -> String {
        format!("{GRANT_READ_ACTION_LABEL} for {}", self.display_name)
    }

    /// Accessible label for the row's individual `Revoke read access` button.
    pub fn revoke_read_a11y_label(&self) -> String {
        format!("{REVOKE_READ_ACTION_LABEL} for {}", self.display_name)
    }

    /// Formatted alias summary when multiple local aliases target the same
    /// outgoing server identity (e.g. `"Also named: studio-backup"`).
    pub fn aliases_summary(&self) -> Option<String> {
        (!self.aliases.is_empty()).then(|| format!("Also named: {}", self.aliases.join(", ")))
    }
}

/// Directed relationships on this machine that are currently confirmed shared
/// and not paused, and therefore permitted to be reported to authorised
/// `network:read` viewers (#1274, #1293).
///
/// Private, paused, unconfirmed, and unsupported pairings are strictly
/// excluded so private relationships never leak into previews or counts.
pub fn locally_disclosable_relationships(peers: &[Peer], remotes: &[Remote]) -> Vec<String> {
    let mut relationships = Vec::new();
    for peer in peers {
        let paused = peer.grant.grant().is_some_and(|grant| grant.is_paused());
        if peer.network_sharing.is_confirmed_shared(paused) {
            relationships.push(format!("{} → This machine", peer.name));
        }
    }

    let mut seen_outgoing: BTreeSet<String> = BTreeSet::new();
    for remote in remotes {
        let identity = if remote.fingerprint.is_empty() {
            remote.name.clone()
        } else {
            remote.fingerprint.clone()
        };
        if !seen_outgoing.insert(identity) {
            continue;
        }
        let access = PresentedAccess::of(remote);
        if remote.network_sharing.is_confirmed_shared(access.paused) {
            relationships.push(format!("This machine → {}", remote.name));
        }
    }

    relationships.sort();
    relationships.dedup();
    relationships
}

/// Formats [`locally_disclosable_relationships`] for display in individual and
/// bulk `network:read` expansion reviews.
pub fn format_disclosable_relationships_summary(relationships: &[String]) -> String {
    if relationships.is_empty() {
        "Relationships this machine may currently report: none right now. Future shared \
         relationships will appear too."
            .to_owned()
    } else {
        format!(
            "Relationships this machine may currently report: {}. Future shared relationships \
             will appear too.",
            relationships.join(", ")
        )
    }
}

/// Builds the ordered list of local incoming and outgoing directed pairings for
/// the desktop Network sharing section.
///
/// Outgoing remotes that share the same server identity (`fingerprint`) are
/// grouped into one directed pairing row listing the primary name and any
/// additional local aliases. Opposite directions for the same machine stay
/// separate rows.
pub fn fleet_pairing_entries(peers: &[Peer], remotes: &[Remote]) -> Vec<FleetPairingEntry> {
    let mut entries = Vec::with_capacity(peers.len() + remotes.len());

    for peer in peers {
        let grant = peer.grant.grant();
        let paused = grant.as_ref().is_some_and(PeerGrant::is_paused);
        let right = grant.as_ref().map(PeerNetworkReadRight::of);
        let network_read_label = right.map_or("Network read: unknown", PeerNetworkReadRight::label);
        let fingerprint = if peer.fingerprint.is_empty() {
            peer.id.clone()
        } else {
            peer.fingerprint.clone()
        };
        let sharing = PresentedNetworkSharing::of(&peer.network_sharing, &peer.name, paused);
        entries.push(FleetPairingEntry {
            key: FleetPairingKey::incoming(fingerprint.clone()),
            direction: PairingDirection::Incoming,
            direction_label: format!("{} → This machine", peer.name),
            display_name: peer.name.clone(),
            aliases: Vec::new(),
            short_fingerprint: short_fingerprint(&fingerprint).to_owned(),
            request_target: peer.id.clone(),
            paused,
            online: peer.connected,
            connectivity_label: if peer.connected { "Online" } else { "Offline" },
            network_read: FleetNetworkRead::Incoming(right),
            stored_network_read: grant.as_ref().is_some_and(PeerGrant::reads_network),
            network_read_label,
            sharing,
        });
    }

    // Group outgoing remotes by server fingerprint while preserving first-seen order.
    let mut outgoing_order: Vec<String> = Vec::new();
    let mut outgoing_groups: BTreeMap<String, Vec<&Remote>> = BTreeMap::new();
    for remote in remotes {
        let identity = if remote.fingerprint.is_empty() {
            remote.name.clone()
        } else {
            remote.fingerprint.clone()
        };
        if !outgoing_groups.contains_key(&identity) {
            outgoing_order.push(identity.clone());
        }
        outgoing_groups.entry(identity).or_default().push(remote);
    }

    for identity in outgoing_order {
        let Some(group) = outgoing_groups.get(&identity) else {
            continue;
        };
        let primary = group[0];
        let aliases: Vec<String> = group
            .iter()
            .skip(1)
            .map(|remote| remote.name.clone())
            .collect();

        // Pick the most up-to-date sharing state across aliases targeting the
        // same server_pin (server already syncs them; highest local_seq wins).
        let representative = group
            .iter()
            .max_by_key(|remote| {
                (
                    remote.network_sharing.local_seq,
                    remote.network_sharing.remote_seq,
                )
            })
            .copied()
            .unwrap_or(primary);

        let primary_access = PresentedAccess::of(primary);
        let paused = group
            .iter()
            .any(|remote| PresentedAccess::of(remote).paused);
        let online = group
            .iter()
            .any(|remote| matches!(remote.status, RemoteStatus::Available));
        let sharing =
            PresentedNetworkSharing::of(&representative.network_sharing, &primary.name, paused);

        entries.push(FleetPairingEntry {
            key: FleetPairingKey::outgoing(identity.clone()),
            direction: PairingDirection::Outgoing,
            direction_label: format!("This machine → {}", primary.name),
            display_name: primary.name.clone(),
            aliases,
            short_fingerprint: short_fingerprint(&identity).to_owned(),
            request_target: primary.name.clone(),
            paused,
            online,
            connectivity_label: if online { "Online" } else { "Offline" },
            network_read: FleetNetworkRead::Outgoing(primary_access.network_read),
            stored_network_read: false,
            network_read_label: primary_access.network_read_status,
            sharing,
        });
    }

    entries
}

/// Bulk action available over the selected pairings in Network sharing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FleetBulkAction {
    /// Grant `network:read` to eligible selected incoming peers (requires review).
    GrantNetworkRead,
    /// Revoke `network:read` from eligible selected incoming peers (immediate).
    RevokeNetworkRead,
    /// Enable local connection sharing for eligible selected pairings (requires review).
    EnableSharing,
    /// Withdraw local connection sharing for eligible selected pairings (immediate).
    WithdrawSharing,
}

impl FleetBulkAction {
    /// Whether this action expands visibility and therefore requires deliberate
    /// review before applying. Withdrawals always take effect immediately
    /// without extra confirmation (#1274, #1293).
    pub const fn requires_review(self) -> bool {
        match self {
            Self::GrantNetworkRead | Self::EnableSharing => true,
            Self::RevokeNetworkRead | Self::WithdrawSharing => false,
        }
    }

    /// Toolbar button label, including the count of eligible selected pairings
    /// when non-zero.
    pub fn button_label(self, eligible_count: usize) -> String {
        match (self, eligible_count) {
            (Self::GrantNetworkRead, 0) => "Grant read access…".to_owned(),
            (Self::GrantNetworkRead, n) => format!("Grant read access ({n})…"),
            (Self::RevokeNetworkRead, 0) => "Revoke read access".to_owned(),
            (Self::RevokeNetworkRead, n) => format!("Revoke read access ({n})"),
            (Self::EnableSharing, 0) => "Share connection details…".to_owned(),
            (Self::EnableSharing, n) => format!("Share connection details ({n})…"),
            (Self::WithdrawSharing, 0) => "Stop sharing".to_owned(),
            (Self::WithdrawSharing, n) => format!("Stop sharing ({n})"),
        }
    }
}

/// Why a selected pairing was excluded from a bulk action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FleetSkippedReason {
    Paused,
    AlreadyAllowed,
    AlreadyNotAllowed,
    AlreadySharingLocally,
    AlreadyPrivateLocally,
    OutgoingReadOnly,
    GrantUnknown,
    OtherNeedsUpdate,
}

impl FleetSkippedReason {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Paused => "paused",
            Self::AlreadyAllowed => "already allowed",
            Self::AlreadyNotAllowed => "read access already off",
            Self::AlreadySharingLocally => "already sharing locally",
            Self::AlreadyPrivateLocally => "already private locally",
            Self::OutgoingReadOnly => "outgoing — read access is granted by the remote server",
            Self::GrantUnknown => "access unknown",
            Self::OtherNeedsUpdate => "update needed on the other machine",
        }
    }
}

/// One eligible target in a [`FleetBulkPlan`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FleetBulkTarget {
    pub key: FleetPairingKey,
    pub direction_label: String,
    pub display_name: String,
    pub request_target: String,
}

/// One selected pairing skipped by a [`FleetBulkPlan`], with its reason.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FleetBulkSkipped {
    pub key: FleetPairingKey,
    pub direction_label: String,
    pub reason: FleetSkippedReason,
}

/// Filtered bulk action plan selecting ONLY eligible pairings from `selected`
/// and recording why ineligible selected pairings were skipped (#1293).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FleetBulkPlan {
    pub action: FleetBulkAction,
    pub eligible: Vec<FleetBulkTarget>,
    pub skipped: Vec<FleetBulkSkipped>,
}

impl FleetBulkPlan {
    pub fn is_empty(&self) -> bool {
        self.eligible.is_empty()
    }

    pub fn requires_review(&self) -> bool {
        !self.eligible.is_empty() && self.action.requires_review()
    }
}

/// Builds a [`FleetBulkPlan`] for `action` over `selected` entries.
///
/// Guarantees:
/// - Only eligible pairings are included in `eligible`.
/// - Paused peers are excluded from bulk enablement (`GrantNetworkRead` and
///   `EnableSharing`).
/// - Outgoing pairings are excluded from `GrantNetworkRead` and
///   `RevokeNetworkRead`.
/// - Unsupported peers (`OtherNeedsUpdate`) are excluded from bulk sharing
///   enablement.
/// - Withdrawals (`RevokeNetworkRead` and `WithdrawSharing`) select only
///   pairings that currently hold the permission / local sharing choice.
pub fn plan_bulk_action(
    action: FleetBulkAction,
    entries: &[FleetPairingEntry],
    selected: &BTreeSet<FleetPairingKey>,
) -> FleetBulkPlan {
    let mut eligible = Vec::new();
    let mut skipped = Vec::new();

    for entry in entries {
        if !selected.contains(&entry.key) {
            continue;
        }
        let target = || FleetBulkTarget {
            key: entry.key.clone(),
            direction_label: entry.direction_label.clone(),
            display_name: entry.display_name.clone(),
            request_target: entry.request_target.clone(),
        };
        let skip = |reason: FleetSkippedReason| FleetBulkSkipped {
            key: entry.key.clone(),
            direction_label: entry.direction_label.clone(),
            reason,
        };

        match action {
            FleetBulkAction::GrantNetworkRead => {
                if entry.can_grant_network_read() {
                    eligible.push(target());
                } else {
                    let reason = match entry.network_read {
                        FleetNetworkRead::Outgoing(_) => FleetSkippedReason::OutgoingReadOnly,
                        FleetNetworkRead::Incoming(None) => FleetSkippedReason::GrantUnknown,
                        FleetNetworkRead::Incoming(Some(PeerNetworkReadRight::Paused)) => {
                            FleetSkippedReason::Paused
                        }
                        FleetNetworkRead::Incoming(Some(PeerNetworkReadRight::Allowed)) => {
                            FleetSkippedReason::AlreadyAllowed
                        }
                        FleetNetworkRead::Incoming(Some(PeerNetworkReadRight::NotAllowed)) => {
                            FleetSkippedReason::Paused
                        }
                    };
                    skipped.push(skip(reason));
                }
            }
            FleetBulkAction::RevokeNetworkRead => {
                if entry.can_revoke_network_read() {
                    eligible.push(target());
                } else {
                    let reason = match entry.network_read {
                        FleetNetworkRead::Outgoing(_) => FleetSkippedReason::OutgoingReadOnly,
                        FleetNetworkRead::Incoming(None) => FleetSkippedReason::GrantUnknown,
                        FleetNetworkRead::Incoming(Some(PeerNetworkReadRight::Paused)) => {
                            FleetSkippedReason::Paused
                        }
                        FleetNetworkRead::Incoming(Some(
                            PeerNetworkReadRight::NotAllowed | PeerNetworkReadRight::Allowed,
                        )) => FleetSkippedReason::AlreadyNotAllowed,
                    };
                    skipped.push(skip(reason));
                }
            }
            FleetBulkAction::EnableSharing => {
                if entry.can_enable_sharing_bulk() {
                    eligible.push(target());
                } else if entry.paused {
                    skipped.push(skip(FleetSkippedReason::Paused));
                } else if entry.sharing.effective == EffectiveSharingStatus::OtherNeedsUpdate {
                    skipped.push(skip(FleetSkippedReason::OtherNeedsUpdate));
                } else {
                    skipped.push(skip(FleetSkippedReason::AlreadySharingLocally));
                }
            }
            FleetBulkAction::WithdrawSharing => {
                if entry.can_withdraw_sharing() {
                    eligible.push(target());
                } else {
                    skipped.push(skip(FleetSkippedReason::AlreadyPrivateLocally));
                }
            }
        }
    }

    FleetBulkPlan {
        action,
        eligible,
        skipped,
    }
}

/// Deliberate review preview presented before applying a bulk (or individual)
/// visibility expansion in Network sharing (#1274, #1293).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FleetBulkReview {
    pub heading: &'static str,
    /// Exact eligible pairings that will change.
    pub changes_summary: String,
    /// Selected pairings skipped because they are ineligible (e.g. paused).
    pub skipped_summary: Option<String>,
    /// Local preview: currently disclosable relationships (for read access) or
    /// locally known authorised readers (for connection sharing). Never fetches
    /// another machine's reader list.
    pub preview_summary: String,
    /// Plain-English disclosure scope, exclusions, and local-only guarantee.
    pub explanation: String,
    pub confirm_label: &'static str,
    pub apply_label: String,
}

impl FleetBulkReview {
    /// Builds the review preview for an expansion `plan` (`GrantNetworkRead` or
    /// `EnableSharing`), or `None` if the plan is empty or does not require
    /// review (withdrawals apply immediately without review).
    pub fn of(plan: &FleetBulkPlan, peers: &[Peer], remotes: &[Remote]) -> Option<Self> {
        if !plan.requires_review() {
            return None;
        }
        let target_names: Vec<&str> = plan
            .eligible
            .iter()
            .map(|t| t.direction_label.as_str())
            .collect();
        let skipped_summary = (!plan.skipped.is_empty()).then(|| {
            let parts: Vec<String> = plan
                .skipped
                .iter()
                .map(|s| format!("{} ({})", s.direction_label, s.reason.label()))
                .collect();
            format!("Skipped: {}.", parts.join(", "))
        });

        match plan.action {
            FleetBulkAction::GrantNetworkRead => {
                let disclosable = locally_disclosable_relationships(peers, remotes);
                let preview_summary = format_disclosable_relationships_summary(&disclosable);
                Some(Self {
                    heading: "Review network read access",
                    changes_summary: format!(
                        "Will grant network read access on this machine to: {}.",
                        target_names.join(", ")
                    ),
                    skipped_summary,
                    preview_summary,
                    explanation: "Allows these incoming peers to read permitted network \
                        observations from this machine, including machines they have never paired \
                        with, machine names, full identity fingerprints, pairing direction, \
                        connection state, paths, and path changes. Changing read access alone \
                        never changes connection sharing and never alters another machine’s \
                        choices. Credentials, session content and activity, grants, and \
                        administration are never included."
                        .to_owned(),
                    confirm_label: "I understand these peers may read permitted network \
                                    observations from this machine",
                    apply_label: format!("Grant read access ({})", plan.eligible.len()),
                })
            }
            FleetBulkAction::EnableSharing => {
                let readers = locally_known_network_readers(peers);
                let preview_summary = if readers.is_empty() {
                    "Locally known authorised readers on this machine: none right now.".to_owned()
                } else {
                    format!(
                        "Locally known authorised readers on this machine: {}.",
                        readers.join(", ")
                    )
                };
                Some(Self {
                    heading: "Review connection sharing",
                    changes_summary: format!(
                        "Will turn on local connection sharing for: {}.",
                        target_names.join(", ")
                    ),
                    skipped_summary,
                    preview_summary,
                    explanation: "Sharing lets either endpoint disclose each agreed directed \
                        pairing — including machine names, full identity fingerprints, pairing \
                        direction, connection state, and path changes — to its authorised \
                        viewers, including the other endpoint’s viewers and future authorised \
                        viewers on either machine. Inspection can reveal addresses, interfaces, \
                        transports, relays, Tailscale observations, latency, primary paths, \
                        backups, and handoffs. Enabling locally cannot establish another \
                        machine’s agreement, and this machine never fetches another machine’s \
                        reader list. Credentials, session content and activity, grants, and \
                        administration are never included."
                        .to_owned(),
                    confirm_label: "I understand these pairings may be shared with current and \
                                    future authorised viewers",
                    apply_label: format!("Share connection details ({})", plan.eligible.len()),
                })
            }
            FleetBulkAction::RevokeNetworkRead | FleetBulkAction::WithdrawSharing => None,
        }
    }
}

/// Builds an [`UpdatePeerRequest`] that ONLY adds or removes
/// [`PeerCapability::NetworkRead`] without touching any other capability,
/// posture ceiling, or connection sharing state (#1293).
pub fn network_read_only_update_request(grant_read: bool) -> UpdatePeerRequest {
    if grant_read {
        UpdatePeerRequest {
            grant: StatedGrant {
                capabilities: None,
                posture_ceiling: None,
            },
            add_capabilities: vec![PeerCapability::NetworkRead],
            expected_revision: None,
            remove_capabilities: Vec::new(),
        }
    } else {
        UpdatePeerRequest {
            grant: StatedGrant {
                capabilities: None,
                posture_ceiling: None,
            },
            add_capabilities: Vec::new(),
            expected_revision: None,
            remove_capabilities: vec![PeerCapability::NetworkRead],
        }
    }
}

/// Multi-selection state for the Network sharing fleet list, keyed by
/// [`FleetPairingKey`] (`(direction, fingerprint)`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FleetSelection {
    keys: BTreeSet<FleetPairingKey>,
}

impl FleetSelection {
    pub fn toggle(&mut self, key: FleetPairingKey) {
        if !self.keys.remove(&key) {
            self.keys.insert(key);
        }
    }

    pub fn select_all(&mut self, entries: &[FleetPairingEntry]) {
        self.keys = entries.iter().map(|entry| entry.key.clone()).collect();
    }

    pub fn clear(&mut self) {
        self.keys.clear();
    }

    /// Drops keys that are no longer present in `entries` (e.g. after genuine
    /// removal or identity replacement) while keeping keys that survived a
    /// rename or alias change.
    pub fn retain_present(&mut self, entries: &[FleetPairingEntry]) {
        let present: BTreeSet<&FleetPairingKey> = entries.iter().map(|e| &e.key).collect();
        self.keys.retain(|key| present.contains(key));
    }

    pub fn contains(&self, key: &FleetPairingKey) -> bool {
        self.keys.contains(key)
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn keys(&self) -> &BTreeSet<FleetPairingKey> {
        &self.keys
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{NetworkSharingState, PeerGrantPreset, PostureCeiling, StatedGrant};

    use super::*;

    fn peer(id: &str, name: &str, fingerprint: &str, grant: PeerGrant, connected: bool) -> Peer {
        Peer {
            id: id.to_owned(),
            name: name.to_owned(),
            fingerprint: fingerprint.to_owned(),
            connected,
            saved_grant: None,
            grant_revision: 0,
            active_paths: Vec::new(),
            paired_at: None,
            last_seen_at: None,
            behind: false,
            grant: StatedGrant::from(grant),
            identity: None,
            network_sharing: NetworkSharingState::default(),
        }
    }

    fn remote(name: &str, fingerprint: &str, status: RemoteStatus, paused: bool) -> Remote {
        Remote {
            edit_revision: Default::default(),
            name: name.to_owned(),
            ways: Vec::new(),
            fingerprint: fingerprint.to_owned(),
            status,
            icon: None,
            capabilities: Some(if paused {
                Vec::new()
            } else {
                vec![PeerCapability::SessionsRead, PeerCapability::NetworkRead]
            }),
            posture_ceiling: Some(PostureCeiling::Routine),
            identity: None,
            network_sharing: NetworkSharingState::default(),
        }
    }

    fn confirmed_shared() -> NetworkSharingState {
        let mut s = NetworkSharingState::default();
        s.set_local_share(true);
        s.apply_remote_choice(true, 1);
        s.apply_ack(1);
        s
    }

    #[test]
    fn mixed_batch_selects_only_eligible_changes_and_excludes_paused_from_bulk_enablement() {
        let mut online_private = peer(
            "p-online",
            "Mac",
            "fp-mac",
            PeerGrantPreset::Observe.grant(),
            true,
        );
        let mut offline_shared = peer(
            "p-offline",
            "Linux",
            "fp-linux",
            PeerGrantPreset::Operate.grant(),
            false,
        );
        offline_shared.network_sharing = confirmed_shared();

        let mut paused_peer = peer(
            "p-paused",
            "iPhone",
            "fp-iphone",
            PeerGrant::new([], PostureCeiling::Routine),
            false,
        );
        paused_peer.network_sharing = NetworkSharingState::default();

        let mut unsupported_peer = peer(
            "p-old",
            "OldBox",
            "fp-old",
            PeerGrantPreset::Observe.grant(),
            true,
        );
        unsupported_peer
            .network_sharing
            .mark_remote_supported(false);

        let mut outgoing_private = remote("studio", "fp-studio", RemoteStatus::Available, false);
        outgoing_private.network_sharing = NetworkSharingState::default();

        let mut outgoing_paused =
            remote("paused-srv", "fp-paused-srv", RemoteStatus::Available, true);
        outgoing_paused.network_sharing = confirmed_shared();

        // Keep online_private untouched to verify private stays excluded from disclosable preview.
        online_private.network_sharing = NetworkSharingState::default();

        let peers = vec![
            online_private,
            offline_shared,
            paused_peer,
            unsupported_peer,
        ];
        let remotes = vec![outgoing_private, outgoing_paused];
        let entries = fleet_pairing_entries(&peers, &remotes);

        let mut sel = FleetSelection::default();
        sel.select_all(&entries);

        // Bulk GrantNetworkRead: only online_private + unsupported_peer (non-paused incoming without network:read).
        let read_plan = plan_bulk_action(FleetBulkAction::GrantNetworkRead, &entries, sel.keys());
        let read_targets: Vec<&str> = read_plan
            .eligible
            .iter()
            .map(|t| t.display_name.as_str())
            .collect();
        assert_eq!(read_targets, vec!["Mac", "OldBox"]);
        assert!(read_plan.skipped.iter().any(|s| {
            s.key == FleetPairingKey::incoming("fp-iphone")
                && s.reason == FleetSkippedReason::Paused
        }));
        assert!(read_plan.skipped.iter().any(|s| {
            s.key == FleetPairingKey::outgoing("fp-studio")
                && s.reason == FleetSkippedReason::OutgoingReadOnly
        }));

        // Preview of disclosable relationships includes ONLY confirmed-shared non-paused (Linux),
        // excluding private Mac, paused iPhone, unsupported OldBox, private studio, and paused paused-srv.
        let read_review = FleetBulkReview::of(&read_plan, &peers, &remotes).unwrap();
        assert!(read_review.preview_summary.contains("Linux → This machine"));
        assert!(!read_review.preview_summary.contains("Mac"));
        assert!(!read_review.preview_summary.contains("iPhone"));
        assert!(!read_review.preview_summary.contains("studio"));
        assert!(!read_review.preview_summary.contains("paused-srv"));

        // Bulk EnableSharing: excludes paused (iPhone, paused-srv), already sharing (Linux), and unsupported (OldBox).
        let share_plan = plan_bulk_action(FleetBulkAction::EnableSharing, &entries, sel.keys());
        let share_targets: Vec<&str> = share_plan
            .eligible
            .iter()
            .map(|t| t.display_name.as_str())
            .collect();
        assert_eq!(share_targets, vec!["Mac", "studio"]);
        assert!(share_plan.skipped.iter().any(|s| {
            s.key == FleetPairingKey::incoming("fp-iphone")
                && s.reason == FleetSkippedReason::Paused
        }));
        assert!(share_plan.skipped.iter().any(|s| {
            s.key == FleetPairingKey::incoming("fp-old")
                && s.reason == FleetSkippedReason::OtherNeedsUpdate
        }));

        // Bulk EnableSharing review names locally known readers (Linux only; paused iPhone excluded).
        let share_review = FleetBulkReview::of(&share_plan, &peers, &remotes).unwrap();
        assert!(share_review.preview_summary.contains("Linux"));
        assert!(!share_review.preview_summary.contains("iPhone"));

        // Bulk WithdrawSharing: immediate (requires_review == false), selects every local_share == true
        // (Linux + paused-srv), excludes already-private pairings.
        let withdraw_plan =
            plan_bulk_action(FleetBulkAction::WithdrawSharing, &entries, sel.keys());
        assert!(!withdraw_plan.requires_review());
        assert!(FleetBulkReview::of(&withdraw_plan, &peers, &remotes).is_none());
        let withdraw_targets: Vec<&str> = withdraw_plan
            .eligible
            .iter()
            .map(|t| t.display_name.as_str())
            .collect();
        assert_eq!(withdraw_targets, vec!["Linux", "paused-srv"]);
    }

    #[test]
    fn aliases_rename_opposite_directions_and_identity_replacement_stay_exact() {
        let mut incoming_studio = peer(
            "fp-studio",
            "Studio",
            "fp-studio",
            PeerGrantPreset::Operate.grant(),
            true,
        );
        incoming_studio.network_sharing = confirmed_shared();

        // Two outgoing aliases for the same server identity, both private.
        let out_primary = remote("studio", "fp-studio", RemoteStatus::Available, false);
        let out_alias = remote(
            "studio-backup",
            "fp-studio",
            RemoteStatus::Unavailable,
            false,
        );

        let entries = fleet_pairing_entries(&[incoming_studio.clone()], &[out_primary, out_alias]);
        assert_eq!(
            entries.len(),
            2,
            "two outgoing aliases collapse into one row, opposite direction stays separate"
        );

        let inc = &entries[0];
        let out = &entries[1];
        assert_eq!(inc.direction, PairingDirection::Incoming);
        assert_eq!(out.direction, PairingDirection::Outgoing);
        assert_ne!(inc.key, out.key);
        assert_eq!(out.display_name, "studio");
        assert_eq!(out.aliases, vec!["studio-backup".to_owned()]);
        assert!(out.online, "primary alias is online");
        assert!(inc.sharing.local_share);
        assert!(
            !out.sharing.local_share,
            "consent on incoming direction never duplicates to outgoing direction"
        );

        // Select outgoing row, rename it, verify selection survives rename by fingerprint.
        let mut sel = FleetSelection::default();
        sel.toggle(out.key.clone());
        let renamed = remote(
            "studio-renamed",
            "fp-studio",
            RemoteStatus::Available,
            false,
        );
        let after_rename = fleet_pairing_entries(&[incoming_studio.clone()], &[renamed]);
        sel.retain_present(&after_rename);
        assert!(sel.contains(&FleetPairingKey::outgoing("fp-studio")));
        assert!(!sel.contains(&FleetPairingKey::incoming("fp-studio")));

        // Replace server identity (new fingerprint): previous selection is dropped.
        let replaced = remote(
            "studio-renamed",
            "fp-studio-v2",
            RemoteStatus::Available,
            false,
        );
        let after_replace = fleet_pairing_entries(&[incoming_studio], &[replaced]);
        sel.retain_present(&after_replace);
        assert!(
            sel.is_empty(),
            "identity replacement must never inherit prior selection"
        );
    }

    #[test]
    fn pending_offline_enablement_and_withdrawal_status_are_shown_per_pairing() {
        let mut state = NetworkSharingState::default();
        // Enable locally while offline -> pending sync note.
        state.set_local_share(true);
        let presented = PresentedNetworkSharing::of(&state, "Studio", false);
        assert!(presented.pending_withdrawal_warning.is_none());
        assert_eq!(
            presented.pending_sync_note.as_deref(),
            Some("Waiting to send your choice to Studio on the next connection.")
        );

        // Remote confirms -> pending sync note clears.
        state.apply_remote_choice(true, 1);
        state.apply_ack(1);
        let confirmed = PresentedNetworkSharing::of(&state, "Studio", false);
        assert!(confirmed.pending_sync_note.is_none());
        assert!(confirmed.pending_withdrawal_warning.is_none());

        // Withdraw locally while offline -> explicit pending withdrawal warning.
        state.set_local_share(false);
        let withdrawn = PresentedNetworkSharing::of(&state, "Studio", false);
        assert!(withdrawn.pending_sync_note.is_none());
        assert_eq!(
            withdrawn.pending_withdrawal_warning.as_deref(),
            Some("Studio may still share this pairing until it receives your change.")
        );
    }

    #[test]
    fn paused_peer_with_saved_network_read_can_revoke_without_enabling_anything() {
        let mut paused_entry = fleet_pairing_entries(
            &[peer(
                "p-iphone",
                "iPhone",
                "fp-iphone",
                PeerGrant::new([], PostureCeiling::Routine),
                false,
            )],
            &[],
        )
        .remove(0);
        // Simulate saved network:read on a paused peer.
        paused_entry.stored_network_read = true;

        assert!(paused_entry.paused);
        assert!(
            paused_entry.can_revoke_network_read(),
            "saved network:read on a paused peer must be revocable"
        );
        assert!(
            !paused_entry.can_grant_network_read(),
            "paused peer must never be granted network:read"
        );
        assert!(
            !paused_entry.can_enable_sharing_bulk(),
            "paused peer must remain excluded from bulk sharing enablement"
        );

        let mut selected = BTreeSet::new();
        selected.insert(paused_entry.key.clone());

        let revoke_plan = plan_bulk_action(
            FleetBulkAction::RevokeNetworkRead,
            &[paused_entry.clone()],
            &selected,
        );
        assert!(!revoke_plan.requires_review());
        assert_eq!(revoke_plan.eligible.len(), 1);
        assert_eq!(revoke_plan.eligible[0].display_name, "iPhone");

        let grant_plan = plan_bulk_action(
            FleetBulkAction::GrantNetworkRead,
            &[paused_entry.clone()],
            &selected,
        );
        assert!(grant_plan.is_empty());
        assert_eq!(grant_plan.skipped[0].reason, FleetSkippedReason::Paused);

        let share_plan =
            plan_bulk_action(FleetBulkAction::EnableSharing, &[paused_entry], &selected);
        assert!(share_plan.is_empty());
        assert_eq!(share_plan.skipped[0].reason, FleetSkippedReason::Paused);
    }
}

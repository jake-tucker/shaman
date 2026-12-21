//! The Peers paired with this machine's Server, as the Clients that manage
//! them show and change them: what a listing says of each ([`PeerReading`]),
//! the Grant of one being edited ([`PeerEdit`]), and what asks before one or
//! all of them are removed ([`RemovalWords`]).
//!
//! What a [`GrantDraft`] holds is what the reader has said of a Grant and
//! nothing else, over the Grant as the Server last told it. So an edit made
//! meanwhile by another hand shows through wherever the reader has said
//! nothing, and saving asks for what the reader said alone: one request, which
//! the Server makes whole or not at all.

use std::collections::BTreeMap;

use shaman_protocol::{
    HeldOffer, NetworkSharingState, Peer, PeerCapability, PeerGrant, PeerGrantPreset,
    PostureCeiling, PreparedInvite, Remote, RemoteStatus, SessionTimestamp, StatedGrant,
    UpdatePeerRequest,
};
use shaman_text::shown_text::short_fingerprint;

use crate::figures::ago;
use crate::identity_copy::{SavedIdentityDisplay, describe_saved_identity};

#[cfg(test)]
mod tests;

/// Effective right of an incoming Peer to read this machine's network
/// observations, kept separate from ordinary access and from per-pairing
/// connection disclosure (Spec #1276 Phase 3, #1249, #1274, #1290).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PeerNetworkReadRight {
    /// This Peer holds `network:read` and is not paused.
    Allowed,
    /// This Peer is paused (`capabilities: []`), so it cannot read network
    /// observations until resumed.
    Paused,
    /// This Peer does not hold `network:read`.
    NotAllowed,
}

impl PeerNetworkReadRight {
    /// The effective network read right of `grant`.
    pub fn of(grant: &PeerGrant) -> Self {
        if grant.is_paused() {
            Self::Paused
        } else if grant.reads_network() {
            Self::Allowed
        } else {
            Self::NotAllowed
        }
    }

    /// Short status label shown on an incoming Peer row.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allowed => "Network read: allowed",
            Self::Paused => "Network read: paused",
            Self::NotAllowed => "Network read: off",
        }
    }
}

/// Confirmed effective sharing status of a directed pairing, kept separate
/// from this machine's local sharing choice and from `network:read` access
/// (Spec #1276 Phase 3, #1249, #1274, #1291).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectiveSharingStatus {
    /// Both endpoints have confirmed agreement and the pairing is not paused.
    Shared,
    /// Access and sharing are suspended while the pairing is paused; choices
    /// are preserved for resume.
    Paused,
    /// The other endpoint needs to update Shaman to support per-pairing
    /// sharing.
    OtherNeedsUpdate,
    /// Local sharing is turned off on this machine.
    PrivateLocal,
    /// The other endpoint declined sharing.
    PrivateRemote,
    /// Agreement is unconfirmed at one or both ends.
    WaitingForOther,
}

impl EffectiveSharingStatus {
    /// Computes the effective sharing status for `state` and `paused`.
    pub fn of(state: &NetworkSharingState, paused: bool) -> Self {
        if paused {
            Self::Paused
        } else if state.remote_supported == Some(false) {
            Self::OtherNeedsUpdate
        } else if !state.local_share {
            Self::PrivateLocal
        } else if state.remote_share == Some(false) {
            Self::PrivateRemote
        } else if state.is_confirmed_shared(false) {
            Self::Shared
        } else {
            Self::WaitingForOther
        }
    }

    /// Plain-English label naming `other_name` where relevant and never using
    /// "version" or "floor" (ADR-0078, #1274).
    pub fn label(self, other_name: &str) -> String {
        match self {
            Self::Shared => "Shared".to_owned(),
            Self::Paused => "Paused".to_owned(),
            Self::OtherNeedsUpdate => format!("Update {other_name}"),
            Self::PrivateLocal => "Private on this machine".to_owned(),
            Self::PrivateRemote => format!("Private on {other_name}"),
            Self::WaitingForOther => format!("Waiting for {other_name}"),
        }
    }

    /// Semantic status role for colouring this effective status across
    /// desktop and thin clients (`None` = muted/faint text).
    pub const fn status_role(self) -> Option<crate::status::StatusRole> {
        match self {
            Self::Shared => Some(crate::status::StatusRole::Success),
            Self::Paused | Self::OtherNeedsUpdate => Some(crate::status::StatusRole::Warning),
            Self::PrivateLocal | Self::PrivateRemote | Self::WaitingForOther => None,
        }
    }
}

/// Presented per-directed-pairing network sharing state, separating this
/// machine's local choice from the confirmed effective status and any pending
/// offline withdrawal warning (#1274, #1291).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentedNetworkSharing {
    /// This machine's local sharing choice (`true` = on, `false` = off).
    pub local_share: bool,
    /// Short label for this machine's local choice.
    pub local_label: &'static str,
    /// Confirmed effective sharing status.
    pub effective: EffectiveSharingStatus,
    /// Human-readable effective sharing status (e.g. `"Shared"`,
    /// `"Private on this machine"`, `"Private on Studio"`,
    /// `"Waiting for Studio"`, `"Paused"`, `"Update Studio"`).
    pub effective_label: String,
    /// Pre-formatted status line (`"Connection sharing: …"`).
    pub status_line: String,
    /// Warning shown when this machine withdrew sharing locally and is still
    /// waiting for confirmation that the other endpoint received the change.
    pub pending_withdrawal_warning: Option<String>,
    /// Note shown when this machine enabled sharing locally while offline and
    /// is waiting for the next independent connection to send the choice
    /// (never dials just to synchronise; #1274, #1293).
    pub pending_sync_note: Option<String>,
}

impl PresentedNetworkSharing {
    /// Builds the presented sharing summary for `state` against `other_name`.
    pub fn of(state: &NetworkSharingState, other_name: &str, paused: bool) -> Self {
        let local_label = if state.local_share {
            "Local sharing: on"
        } else {
            "Local sharing: off"
        };
        let effective = EffectiveSharingStatus::of(state, paused);
        let effective_label = effective.label(other_name);
        let status_line = format!("Connection sharing: {effective_label}");
        let pending_withdrawal_warning = state.has_pending_withdrawal().then(|| {
            format!("{other_name} may still share this pairing until it receives your change.")
        });
        let pending_sync_note = (state.local_share
            && state.has_pending_local_sync()
            && !matches!(state.remote_supported, Some(false)))
        .then(|| format!("Waiting to send your choice to {other_name} on the next connection."));
        Self {
            local_share: state.local_share,
            local_label,
            effective,
            effective_label,
            status_line,
            pending_withdrawal_warning,
            pending_sync_note,
        }
    }

    /// Button text for toggling local sharing on this directed pairing.
    pub const fn toggle_action_label(&self) -> &'static str {
        if self.local_share {
            STOP_SHARING_CONNECTION_LABEL
        } else {
            SHARE_CONNECTION_DETAILS_LABEL
        }
    }

    /// Accessible button label naming `other_name` for screen readers.
    pub fn toggle_a11y_label(&self, other_name: &str) -> String {
        if self.local_share {
            format!("Stop sharing connection details for {other_name}")
        } else {
            format!("Share connection details for {other_name}")
        }
    }
}

/// Names of locally known peers on this machine that are currently authorised
/// to read network observations (hold `network:read` and are not paused).
/// Never fetches another machine's reader inventory (#1291).
pub fn locally_known_network_readers(peers: &[Peer]) -> Vec<String> {
    let mut readers: Vec<String> = peers
        .iter()
        .filter(|peer| {
            peer.grant.grant().is_some_and(|grant| {
                PeerNetworkReadRight::of(&grant) == PeerNetworkReadRight::Allowed
            })
        })
        .map(|peer| peer.name.clone())
        .collect();
    readers.sort();
    readers.dedup();
    readers
}

/// Deliberate review copy shown before enabling connection sharing for a
/// directed pairing (#1274, #1291). Withdrawing takes effect locally
/// immediately without a review dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkSharingReview {
    pub heading: &'static str,
    pub local_readers_summary: String,
    pub explanation: String,
    pub confirm_label: &'static str,
    pub enable_label: &'static str,
}

impl NetworkSharingReview {
    /// Builds the expansion review for a directed pairing with `other_name`,
    /// naming `local_readers` known on this machine alone and explaining
    /// remote and future viewers.
    pub fn for_expansion(other_name: &str, local_readers: &[String]) -> Self {
        let local_readers_summary = if local_readers.is_empty() {
            "Locally known authorised readers on this machine: none right now.".to_owned()
        } else {
            format!(
                "Locally known authorised readers on this machine: {}.",
                local_readers.join(", ")
            )
        };
        let explanation = format!(
            "Sharing lets either endpoint disclose this directed pairing — including machine \
             names, full identity fingerprints, pairing direction, connection state, and path \
             changes — to its authorised viewers, including {other_name}’s viewers and future \
             authorised viewers on either machine. Inspection can reveal addresses, interfaces, \
             transports, relays, Tailscale observations, latency, primary paths, backups, and \
             handoffs. This machine does not fetch {other_name}’s reader list. Credentials, \
             session content and activity, grants, and administration are never included."
        );
        Self {
            heading: "Review connection sharing",
            local_readers_summary,
            explanation,
            confirm_label: "I understand this pairing may be shared with current and future \
                            authorised viewers",
            enable_label: "Share connection details",
        }
    }
}

/// Action label to enable connection sharing on a directed pairing.
pub const SHARE_CONNECTION_DETAILS_LABEL: &str = "Share connection details";

/// Action label to withdraw connection sharing immediately on a directed pairing.
pub const STOP_SHARING_CONNECTION_LABEL: &str = "Stop sharing";

/// Explanation shown when a Peer is paused and `network:read` cannot be toggled
/// on without first resuming ordinary access (#1290).
pub const PAUSED_NETWORK_READ_NOTE: &str =
    "Paused peers cannot read network observations. Resume access first to grant it.";

/// Shared plain-language disclosure explaining what authorised network
/// observations and connection sharing reveal and exclude (#1274, #1292).
pub const NETWORK_SHARING_DISCLOSURE: &str = "Current and future authorised viewers can learn \
    machine names, full identity fingerprints, pairing direction, connection state, and path \
    changes. Inspection can reveal addresses, interfaces, transports, relays, Tailscale \
    observations, latency, primary paths, backups, and handoffs. Credentials, session content \
    and activity, grants, and administration are never included.";

/// A currently disclosable directed pairing on this machine (confirmed shared
/// at both ends and not paused), shown ONLY on the granting device before
/// granting `network:read` (#1274, #1292). Private relationships are excluded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EligibleRelationship {
    pub label: String,
}

/// Lists every currently disclosable directed relationship on this machine
/// (confirmed shared at both ends and not paused). Never includes private
/// relationships and is shown on the granting device only (#1274, #1292).
pub fn eligible_shared_relationships(
    peers: &[Peer],
    remotes: &[Remote],
) -> Vec<EligibleRelationship> {
    let mut labels = Vec::new();
    for peer in peers {
        let paused = peer.grant.grant().is_some_and(|grant| grant.is_paused());
        if peer.network_sharing.is_confirmed_shared(paused) {
            labels.push(format!("{} \u{2192} this machine", peer.name));
        }
    }
    for remote in remotes {
        if remote.status == RemoteStatus::Revoked {
            continue;
        }
        let paused = remote.grant().is_some_and(|grant| grant.is_paused());
        if remote.network_sharing.is_confirmed_shared(paused) {
            labels.push(format!("this machine \u{2192} {}", remote.name));
        }
    }
    labels.sort();
    labels.dedup();
    labels
        .into_iter()
        .map(|label| EligibleRelationship { label })
        .collect()
}

/// Summarises the currently disclosable directed relationships on this machine
/// for the granting device's local preview, noting that future shared
/// relationships will appear too (#1274, #1292).
pub fn eligible_relationships_summary(peers: &[Peer], remotes: &[Remote]) -> String {
    let relationships = eligible_shared_relationships(peers, remotes);
    if relationships.is_empty() {
        "Relationships this machine may currently report: none right now. Future shared \
         relationships will appear too."
            .to_owned()
    } else {
        let joined = relationships
            .iter()
            .map(|r| r.label.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Relationships this machine may currently report: {joined}. Future shared \
             relationships will appear too."
        )
    }
}

/// Inline disclosure and local preview shown on the granting device when
/// creating an invite or offering to pair back (#1274, #1292).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InviteCreationSharingReview {
    pub heading: &'static str,
    pub disclosure: &'static str,
    pub eligible_relationships_summary: Option<String>,
    pub share_toggle_label: &'static str,
}

impl InviteCreationSharingReview {
    /// Builds the granting-side inline review for an invite or reverse offer
    /// that proposes `grants_network_read`.
    pub fn of(grants_network_read: bool, peers: &[Peer], remotes: &[Remote]) -> Self {
        Self {
            heading: "Network sharing",
            disclosure: NETWORK_SHARING_DISCLOSURE,
            eligible_relationships_summary: grants_network_read
                .then(|| eligible_relationships_summary(peers, remotes)),
            share_toggle_label: SHARE_CONNECTION_DETAILS_LABEL,
        }
    }
}

/// Post-preparation pairing review presented on the redeeming device before
/// commit, showing actual proposed access and both sharing choices (#1274,
/// #1292). Never shows the Serving Server's topology before authorisation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairingPreparationReview {
    pub proposed_read_access: String,
    pub other_sharing_line: String,
    pub local_sharing_label: &'static str,
    pub disclosure: &'static str,
    pub cancellation_note: &'static str,
    pub retained_note: Option<String>,
    pub supports_review: bool,
    pub initial_local_share: bool,
}

impl PairingPreparationReview {
    /// Builds the post-preparation review for `prepared` against `other_name`.
    pub fn of(prepared: &PreparedInvite, other_name: &str) -> Self {
        let proposed_read_access = if !prepared.supports_network_sharing_review {
            format!("Network read: off (update {other_name})")
        } else if let Some(grant) = prepared.grant.grant() {
            PeerNetworkReadRight::of(&grant).label().to_owned()
        } else {
            "Network read: off".to_owned()
        };
        let other_sharing_line = if !prepared.supports_network_sharing_review {
            format!("{other_name}\u{2019}s sharing choice: update {other_name}")
        } else {
            match prepared.serving_share {
                Some(true) => format!("{other_name}\u{2019}s sharing choice: on"),
                Some(false) => format!("{other_name}\u{2019}s sharing choice: off"),
                None => format!("{other_name}\u{2019}s sharing choice: update {other_name}"),
            }
        };
        let retained_note = prepared.retained_identity.then(|| {
            format!(
                "This machine already holds a pairing with {other_name}. Existing network \
                 choices are preserved unless you change them here."
            )
        });
        Self {
            proposed_read_access,
            other_sharing_line,
            local_sharing_label: SHARE_CONNECTION_DETAILS_LABEL,
            disclosure: NETWORK_SHARING_DISCLOSURE,
            cancellation_note: "Cancelling leaves the invite unspent and existing permissions \
                                unchanged.",
            retained_note,
            supports_review: prepared.supports_network_sharing_review,
            initial_local_share: prepared.initial_local_share,
        }
    }
}

/// Review copy shown on the accepting side of a reverse pair-back offer
/// (#1274, #1292).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairBackOfferReview {
    pub proposed_read_access: String,
    pub other_sharing_line: String,
    pub local_sharing_label: &'static str,
    pub disclosure: &'static str,
    pub legacy_note: Option<String>,
    pub supports_review: bool,
    pub initial_local_share: bool,
}

impl PairBackOfferReview {
    pub fn terms(&self) -> String {
        format!(
            "Operate · routine ceiling · {} · {}",
            self.proposed_read_access, self.other_sharing_line
        )
    }

    /// Builds the reverse pair-back review for `offer`.
    pub fn of(offer: &HeldOffer) -> Self {
        if !offer.supports_network_sharing_review {
            return Self {
                proposed_read_access: "Network read: off".to_owned(),
                other_sharing_line: format!(
                    "{}\u{2019}s sharing choice: update {}",
                    offer.peer, offer.peer
                ),
                local_sharing_label: SHARE_CONNECTION_DETAILS_LABEL,
                disclosure: NETWORK_SHARING_DISCLOSURE,
                legacy_note: Some(format!(
                    "Update {} to review network sharing during pairing. This offer starts private.",
                    offer.peer
                )),
                supports_review: false,
                initial_local_share: false,
            };
        }
        let proposed_read_access = match offer.proposed_network_read {
            Some(true) => "Network read: allowed".to_owned(),
            Some(false) | None => "Network read: off".to_owned(),
        };
        let other_sharing_line = match offer.peer_network_sharing {
            Some(true) => format!("{}\u{2019}s sharing choice: on", offer.peer),
            Some(false) | None => format!("{}\u{2019}s sharing choice: off", offer.peer),
        };
        Self {
            proposed_read_access,
            other_sharing_line,
            local_sharing_label: SHARE_CONNECTION_DETAILS_LABEL,
            disclosure: NETWORK_SHARING_DISCLOSURE,
            legacy_note: None,
            supports_review: true,
            initial_local_share: true,
        }
    }
}

/// What the owner reviews before expanding `network:read` to a Peer that does
/// not already hold it (Spec #1276 Phase 3, #1274, #1290).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NetworkReadReview {
    pub heading: &'static str,
    pub explanation: &'static str,
    pub disclosure_note: &'static str,
    pub confirm_label: &'static str,
}

/// The deliberate review copy shown before granting `network:read`.
pub const NETWORK_READ_REVIEW: NetworkReadReview = NetworkReadReview {
    heading: "Review network read access",
    explanation: "Allows this peer to read permitted network observations from this machine, \
                  including machines it has never paired with, machine names, full identity \
                  fingerprints, pairing direction, connection state, paths, and path changes. \
                  Credentials, session content and activity, grants, and administration are never \
                  included.",
    disclosure_note: "Reading is separate from connection sharing. A directed pairing is only \
                      disclosed when both endpoints agree to share it.",
    confirm_label: "I understand this peer may read permitted network observations",
};

/// What a listing says of one Peer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeerReading<'a> {
    pub name: &'a str,
    /// Enough of its fingerprint to tell it by; [`Peer::fingerprint`] is the
    /// whole of it.
    pub fingerprint: &'a str,
    /// Whether [`Self::seen`] says it is connected, for a Client to mark.
    pub connected: bool,
    pub paused: bool,
    /// Current serving path(s) this Peer is connected over (e.g.
    /// `"Direct · QUIC"`, `"Direct · TCP"`, or overlapping paths), shown in
    /// serving details across CLI, TUI, and desktop (ADR-0124, #1190).
    pub active_paths: Vec<String>,
    /// "Connected", or when it last was: "Last seen 2 hours ago".
    pub seen: String,
    /// "Paired 3 days ago"; none where that was not kept as it paired.
    pub paired: Option<String>,
    /// What to do about its being too old to be let in, where it is.
    pub behind: Option<&'static str>,
    /// Its Grant in a few words: "Operate · routine".
    pub access: Option<String>,
    /// Effective right to read network observations, separate from disclosure.
    pub network_read: Option<PeerNetworkReadRight>,
    /// Local and confirmed effective connection sharing state, kept separate
    /// from read access (#1291).
    pub sharing: PresentedNetworkSharing,
    /// Saved authenticated identity details (algorithm and attributed storage
    /// claim) for Peer details views; kept out of ordinary list summaries.
    pub identity: Option<SavedIdentityDisplay>,
}

impl<'a> PeerReading<'a> {
    /// What is said of `peer` as of `now`. Only its coming and going is told
    /// as it happens, so a Client reads this again as time passes.
    pub fn of(peer: &'a Peer, now: SessionTimestamp) -> Self {
        let grant = peer.grant.grant();
        let paused = grant.as_ref().is_some_and(PeerGrant::is_paused);
        Self {
            name: &peer.name,
            fingerprint: short_fingerprint(&peer.fingerprint),
            connected: peer.connected,
            paused,
            active_paths: peer
                .active_paths
                .iter()
                .map(shaman_protocol::PeerActivePath::label)
                .collect(),
            seen: match peer.last_seen_at {
                _ if peer.connected => "Connected".to_owned(),
                Some(at) => format!("Last seen {}", ago(at, now)),
                // One paired before either was kept may well have connected.
                None if peer.paired_at.is_none() => "Last seen not recorded".to_owned(),
                None => "Never connected".to_owned(),
            },
            paired: peer.paired_at.map(|at| format!("Paired {}", ago(at, now))),
            behind: peer.behind.then_some("Too old · update Shaman there"),
            access: grant.as_ref().map(PeerGrant::summary),
            network_read: grant.as_ref().map(PeerNetworkReadRight::of),
            sharing: PresentedNetworkSharing::of(&peer.network_sharing, &peer.name, paused),
            identity: peer.identity.as_ref().map(describe_saved_identity),
        }
    }
}

/// What one thing a reader may choose of a Grant is called, and what choosing
/// it means.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChoiceWords {
    pub label: &'static str,
    pub about: &'static str,
}

/// What an editor of a Grant calls choosing the whole of it.
pub const PRESET: &str = "Preset";

/// What an editor of a Grant heads the Capabilities it allows with.
pub const ALLOWED: &str = "Allowed";

/// What an editor of a Grant calls how far a Peer's work runs on its own.
pub const POSTURE_LIMIT: &str = "Posture limit";

/// What choosing no [`GrantChoice`] means, the Capabilities being the reader's
/// own.
pub const CUSTOM_GRANT_ABOUT: &str = "Custom: what is ticked below, and nothing else";

/// What allowing `capability` is called.
pub const fn capability_words(capability: PeerCapability) -> ChoiceWords {
    let (label, about) = match capability {
        PeerCapability::SessionsRead => ("Read sessions", "Read sessions and follow them"),
        PeerCapability::SessionsOperate => (
            "Operate sessions",
            "Begin, prompt, interrupt and change sessions it can read, and answer what they ask",
        ),
        PeerCapability::FilesystemRead => {
            ("Browse directories", "List the directories of this machine")
        }
        PeerCapability::UsageRead => ("Read usage metrics", "See what agents here have used"),
        PeerCapability::ForgeRead => (
            "Read GitHub",
            "Read issues, pull requests and their checks as this machine is signed in to GitHub",
        ),
        PeerCapability::ForgeWrite => (
            "Change GitHub",
            "File, edit, comment on, review and merge, and push and open pull requests, as this \
             machine is signed in to GitHub",
        ),
        PeerCapability::NetworkRead => (
            "Read network observations",
            "Read this machine's permitted network observations; separate from connection \
             disclosure",
        ),
        PeerCapability::AgentsRemote => (
            "Let its agents act here",
            "Have agents there act on sessions here, and run subagents here",
        ),
        PeerCapability::Unknown => ("Something else", "Something Shaman here does not know"),
    };
    ChoiceWords { label, about }
}

/// What holding a Peer's work to `ceiling` is called.
pub const fn ceiling_words(ceiling: PostureCeiling) -> ChoiceWords {
    let (label, about) = match ceiling {
        PostureCeiling::Ask => ("Ask", "Its work asks before it edits or runs anything"),
        PostureCeiling::Routine => (
            "Routine",
            "Routine work in the workspace runs unasked, and anything beyond it asks",
        ),
        PostureCeiling::Contained => (
            "Contained",
            "Nothing asks, and what its sandbox or allowlist does not let it do is refused",
        ),
        PostureCeiling::Unrestricted => ("Unrestricted", "Nothing asks, and nothing is refused"),
        PostureCeiling::Unknown => ("Unknown limit", "A limit Shaman here does not know"),
    };
    ChoiceWords { label, about }
}

/// What a reader picks a whole Grant by: a Preset, or allowing nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GrantChoice {
    Preset(PeerGrantPreset),
    /// Holds no Capability, and stays paired.
    Paused,
}

impl GrantChoice {
    /// Each of them, as they are offered.
    pub const ALL: [Self; 4] = [
        Self::Preset(PeerGrantPreset::Observe),
        Self::Preset(PeerGrantPreset::Operate),
        Self::Preset(PeerGrantPreset::Full),
        Self::Paused,
    ];

    /// What it is called.
    pub const fn words(self) -> ChoiceWords {
        let (label, about) = match self {
            Self::Preset(preset) => (
                preset.label(),
                match preset {
                    PeerGrantPreset::Observe => "Reads sessions, and changes nothing",
                    PeerGrantPreset::Operate => "Works with sessions here as you do",
                    PeerGrantPreset::Full => "Lets agents there act here too, with no limit",
                },
            ),
            Self::Paused => (
                "Paused",
                "Stays paired, and may do nothing until you allow it",
            ),
        };
        ChoiceWords { label, about }
    }

    const fn capabilities(self) -> &'static [PeerCapability] {
        match self {
            Self::Preset(preset) => preset.capabilities(),
            Self::Paused => &[],
        }
    }
}

/// A Grant as a reader is changing it, whether a Peer's or the one an Invite
/// is to give: what they said of it, over the Grant it changes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrantDraft {
    held: PeerGrant,
    capabilities: BTreeMap<PeerCapability, bool>,
    posture_ceiling: Option<PostureCeiling>,
}

impl GrantDraft {
    /// A draft of `held`, nothing of it changed yet.
    pub fn new(held: PeerGrant) -> Self {
        Self {
            held,
            capabilities: BTreeMap::new(),
            posture_ceiling: None,
        }
    }

    /// The Grant as it would be.
    pub fn grant(&self) -> PeerGrant {
        PeerGrant::new(
            PeerCapability::ALL
                .into_iter()
                .filter(|capability| self.allows(*capability)),
            self.posture_ceiling(),
        )
    }

    /// Whether `capability` would be allowed.
    pub fn allows(&self, capability: PeerCapability) -> bool {
        self.capabilities
            .get(&capability)
            .copied()
            .unwrap_or_else(|| self.held.allows(capability))
    }

    /// How far its work would run on its own.
    pub fn posture_ceiling(&self) -> PostureCeiling {
        self.posture_ceiling.unwrap_or(self.held.posture_ceiling())
    }

    /// The choice whose Capabilities these would be, whatever the ceiling; none
    /// where they are the reader's own.
    pub fn choice(&self) -> Option<GrantChoice> {
        let grant = self.grant();
        GrantChoice::ALL
            .into_iter()
            .find(|choice| choice.capabilities() == grant.capabilities())
    }

    /// Takes `choice` whole: every Capability it gives and none besides, and
    /// the ceiling a Preset gives. Pausing says nothing of the ceiling, so it
    /// is as it was when something is allowed again.
    pub fn choose(&mut self, choice: GrantChoice) {
        let given = choice.capabilities();
        self.capabilities = PeerCapability::ALL
            .into_iter()
            .map(|capability| (capability, given.contains(&capability)))
            .collect();
        self.posture_ceiling = match choice {
            GrantChoice::Preset(preset) => Some(preset.posture_ceiling()),
            GrantChoice::Paused => None,
        };
    }

    /// Whether `capability` may be toggled in this draft. Toggling
    /// `network:read` on a paused draft is disallowed so editing network read
    /// access never resumes a paused Peer (#1290).
    pub fn can_toggle(&self, capability: PeerCapability) -> bool {
        !(capability == PeerCapability::NetworkRead && self.grant().is_paused())
    }

    /// Whether this draft newly grants `network:read` to a Peer that does not
    /// already hold it (either directly or via a Preset such as Operate or
    /// Full).
    pub fn expands_network_read(&self) -> bool {
        !self.held.allows(PeerCapability::NetworkRead) && self.allows(PeerCapability::NetworkRead)
    }

    /// The deliberate review required before saving this draft, where it
    /// expands `network:read`.
    pub fn network_read_review(&self) -> Option<NetworkReadReview> {
        self.expands_network_read().then_some(NETWORK_READ_REVIEW)
    }

    /// Allows `capability`, or allows it no longer. Back as the Peer holds it,
    /// it is something the reader has said nothing of. Toggling `network:read`
    /// while the draft is paused is ignored so editing never resumes a paused
    /// Peer.
    pub fn toggle(&mut self, capability: PeerCapability) {
        if !self.can_toggle(capability) {
            return;
        }
        let allowed = !self.allows(capability);
        if allowed == self.held.allows(capability) {
            self.capabilities.remove(&capability);
        } else {
            self.capabilities.insert(capability, allowed);
        }
    }

    /// Lets its work run on its own up to `ceiling`.
    pub fn set_posture_ceiling(&mut self, ceiling: PostureCeiling) {
        self.posture_ceiling = (ceiling != self.held.posture_ceiling()).then_some(ceiling);
    }

    /// The one request that makes the Grant this, changing nothing the reader
    /// said nothing of; none where it is this already.
    pub fn request(&self) -> Option<UpdatePeerRequest> {
        let said = |allowed: bool| {
            self.capabilities
                .iter()
                .filter(|(_, said)| **said == allowed)
                .map(|(capability, _)| *capability)
                .collect()
        };
        (self.grant() != self.held).then(|| UpdatePeerRequest {
            grant: StatedGrant {
                capabilities: None,
                posture_ceiling: self.posture_ceiling,
            },
            add_capabilities: said(true),
            expected_revision: None,
            remove_capabilities: said(false),
        })
    }

    /// What saving it does at once to what the Peer's Agents have running on
    /// this Server, where it does anything: said before it is saved.
    pub fn warning(&self) -> Option<&'static str> {
        let agents = PeerCapability::AgentsRemote;
        if !self.held.allows(agents) {
            return None;
        }
        if !self.allows(agents) {
            return Some(
                "Saving stops and deletes this peer's delegated work. Top-level sessions stay.",
            );
        }
        (self.posture_ceiling().level() < self.held.posture_ceiling().level()).then_some(
            "Saving holds whatever its agents have running here to this limit, and interrupts \
             what cannot change while it works.",
        )
    }
}

/// What the answer to a request makes of an edit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PeerEditAnswered {
    /// It is saved, and the edit over.
    Saved,
    /// It stands as it was, [`PeerEdit::refusal`] saying why.
    Refused,
    /// The request was not the one that saves this edit.
    NotAwaited,
}

/// The Grant of one enrolled Peer being edited, from its editor opening until
/// it is saved or let go of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeerEdit {
    revision: u64,
    confirming: bool,
    restoring: Option<PeerGrant>,
    needs_review: bool,
    peer_id: String,
    draft: GrantDraft,
    /// Whether the owner has explicitly confirmed the deliberate review for
    /// expanding `network:read` in the current draft.
    network_read_reviewed: bool,
    /// The request that saves it, while it is awaited.
    saving: Option<u64>,
    refusal: Option<String>,
}

impl PeerEdit {
    /// An edit of what `peer` may do here; none where the Server did not say
    /// what that is.
    pub fn of(peer: &Peer) -> Option<Self> {
        let mut draft = GrantDraft::new(peer.grant.grant()?);
        let restoring = draft.held.is_paused() && peer.saved_grant.is_some();
        if restoring && let Some(saved) = &peer.saved_grant {
            draft.capabilities = PeerCapability::ALL
                .into_iter()
                .map(|c| (c, saved.allows(c)))
                .collect();
            draft.set_posture_ceiling(saved.posture_ceiling());
        }
        Some(Self {
            peer_id: peer.id.clone(),
            revision: peer.grant_revision,
            confirming: false,
            restoring: restoring.then(|| draft.grant()),
            needs_review: false,
            draft,
            network_read_reviewed: false,
            saving: None,
            refusal: None,
        })
    }

    pub fn peer_id(&self) -> &str {
        &self.peer_id
    }

    pub const fn draft(&self) -> &GrantDraft {
        &self.draft
    }

    /// Mutates the draft with `change`, unless this edit is currently being
    /// saved, and clears any prior `network:read` expansion confirmation so the
    /// final expansion is always reviewed deliberately. Returns `true` if
    /// `change` ran.
    pub fn change_draft(&mut self, change: impl FnOnce(&mut GrantDraft)) -> bool {
        if self.saving.is_some() {
            return false;
        }
        change(&mut self.draft);
        self.confirming = false;
        self.network_read_reviewed = false;
        true
    }

    /// Whether the current draft expands `network:read` and still awaits
    /// deliberate review confirmation before saving.
    pub fn needs_network_read_review(&self) -> bool {
        self.draft.expands_network_read() && !self.network_read_reviewed
    }

    /// Whether the owner has confirmed the deliberate review for the current
    /// `network:read` expansion.
    pub fn network_read_reviewed(&self) -> bool {
        self.draft.expands_network_read() && self.network_read_reviewed
    }

    /// Sets whether the owner has confirmed the deliberate review for
    /// expanding `network:read`. Ignored while saving or when the draft does
    /// not expand `network:read`.
    pub fn set_network_read_reviewed(&mut self, reviewed: bool) {
        if self.saving.is_none() && self.draft.expands_network_read() {
            self.network_read_reviewed = reviewed;
        }
    }

    /// Confirms the deliberate review for expanding `network:read`.
    pub fn confirm_network_read_review(&mut self) {
        self.set_network_read_reviewed(true);
    }

    /// Whether this edit is ready to save (has changes and any required
    /// `network:read` review has been confirmed).
    pub fn can_save(&self) -> bool {
        if self.draft.held.is_paused() && self.draft.grant().is_paused() {
            return false;
        }
        self.saving.is_none() && self.draft.request().is_some() && !self.needs_network_read_review()
    }

    pub const fn needs_review(&self) -> bool {
        self.needs_review
    }

    pub fn confirming(&self) -> bool {
        self.confirming && !self.is_saving()
    }

    pub fn review(&self) -> String {
        let held = &self.draft.held;
        let proposed = self.draft.grant();
        if proposed.is_paused() {
            return if held.is_paused() {
                "Choose permissions to resume access.".into()
            } else {
                "Pause access keeps the pairing, offers and reverse access. Connections may stay open for address and discovery updates. Deleted work cannot resume.".into()
            };
        }
        let mut changes = Vec::new();
        if held.is_paused() {
            changes.push(if self.restoring.is_some() {
                "Review saved access before resuming".to_owned()
            } else {
                "Resume access".to_owned()
            });
        }
        for c in PeerCapability::ALL {
            if held.allows(c) != proposed.allows(c) {
                changes.push(format!(
                    "{} {}",
                    if proposed.allows(c) { "+" } else { "-" },
                    capability_words(c).label
                ));
            }
        }
        if held.posture_ceiling() != proposed.posture_ceiling() {
            changes.push(format!(
                "{} to {}",
                ceiling_words(held.posture_ceiling()).label,
                ceiling_words(proposed.posture_ceiling()).label
            ));
            if held.posture_ceiling().level() < proposed.posture_ceiling().level() {
                changes.push("Running agents keep their limits".into());
            }
        }
        changes.join(" · ")
    }

    pub const fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// Why it was not saved, where it was refused as it last was asked for.
    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    /// Takes `peers` as the Server now lists them, and answers whether the one
    /// edited is still among them: where it is not, the edit is over.
    #[must_use]
    pub fn follow(&mut self, peers: &[Peer]) -> bool {
        let Some(peer) = peers.iter().find(|peer| peer.id == self.peer_id) else {
            return false;
        };
        if let Some(held) = peer.grant.grant() {
            if self.revision != peer.grant_revision {
                // Rebase explicit edits, never a previous pairing's suggested resume terms.
                if let Some(saved) = self.restoring.take() {
                    let proposed = self.draft.grant();
                    self.draft.capabilities = PeerCapability::ALL
                        .into_iter()
                        .filter(|&c| proposed.allows(c) != saved.allows(c))
                        .map(|c| (c, proposed.allows(c)))
                        .collect();
                    self.draft.posture_ceiling = (proposed.posture_ceiling()
                        != saved.posture_ceiling())
                    .then_some(proposed.posture_ceiling());
                }
                self.revision = peer.grant_revision;
                self.confirming = false;
                self.network_read_reviewed = false;
                self.needs_review = true;
                let current = held
                    .capabilities()
                    .iter()
                    .map(|&c| capability_words(c).label)
                    .collect::<Vec<_>>()
                    .join(", ");
                self.refusal = Some(format!(
                    "Access changed. Review your edits. Now {} ({}) with a {} limit.",
                    held.summary(),
                    if current.is_empty() {
                        "no permissions"
                    } else {
                        &current
                    },
                    ceiling_words(held.posture_ceiling()).label
                ));
            }
            self.draft.held = held;
            if !self.draft.expands_network_read() {
                self.network_read_reviewed = false;
            }
        }
        true
    }

    /// What to ask the Server for, of the Peer [`Self::peer_id`], to save it,
    /// as the Client's own request `request_id`: it is being saved from then
    /// on, until that is [`Self::answered`]. None where it is already, where
    /// nothing is changed, or where a `network:read` expansion has not yet
    /// been deliberately reviewed.
    pub fn save(&mut self, request_id: u64) -> Option<UpdatePeerRequest> {
        if !self.can_save() {
            return None;
        }
        if std::mem::take(&mut self.needs_review) {
            self.refusal = None;
            self.confirming = self.draft.warning().is_some();
            return None;
        }
        if self.draft.warning().is_some() && !self.confirming {
            self.confirming = true;
            return None;
        }
        let mut request = self.draft.request()?;
        request.expected_revision = Some(self.revision);
        self.saving = Some(request_id);
        self.refusal = None;
        Some(request)
    }

    /// Takes what the request `request_id` came to, its refusal as the Server
    /// said it, and answers what that makes of the edit.
    #[must_use]
    pub fn answered(&mut self, request_id: u64, result: Result<(), String>) -> PeerEditAnswered {
        if self.saving != Some(request_id) {
            return PeerEditAnswered::NotAwaited;
        }
        self.saving = None;
        match result {
            Ok(()) => PeerEditAnswered::Saved,
            Err(why) => {
                self.confirming = false;
                if !self.needs_review {
                    self.refusal = Some(why);
                }
                PeerEditAnswered::Refused
            }
        }
    }
}

/// What asks before a Pairing is ended from this side.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemovalWords {
    /// Which Peer, or how many.
    pub question: String,
    /// What it ends at once.
    pub effects: &'static str,
    /// What answers yes.
    pub confirm: &'static str,
}

impl RemovalWords {
    pub fn invite() -> Self {
        Self {
            question: "End invite?".into(),
            effects: "Existing copies will stop working. Paired machines and offers to pair back are unchanged.",
            confirm: "End invite",
        }
    }

    /// What asks before `peer` is removed.
    pub fn of(peer: &Peer) -> Self {
        Self {
            question: format!("Remove “{}”?", peer.name),
            effects: "Its connection is cut. Its delegated agents and their work here are stopped and deleted. \
                      Ordinary sessions remain. A standing invite can be used to pair again.",
            confirm: "Remove",
        }
    }

    /// What asks before every one of `count` Peers is removed; none where
    /// there is none.
    pub fn every(count: usize) -> Option<Self> {
        let question = match count {
            0 => "End all pending access with no peers paired?".to_owned(),
            1 => "Remove the 1 peer of this server?".to_owned(),
            _ => format!("Remove all {count} peers of this server?"),
        };
        Some(Self {
            question,
            effects: "Every peer's connection is cut, whatever their agents have running here is \
                      stopped, and any invite not yet redeemed stops working.",
            confirm: "Remove all",
        })
    }
}

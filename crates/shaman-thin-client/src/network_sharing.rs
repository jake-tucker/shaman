//! Per-directed-pairing network sharing presentation, expansion review, and
//! bulk eligibility for iPhone (Spec #1276 Phase 3, #1274, #1291, #1294).
//!
//! A phone never serves, never offers to pair back, and never administers
//! incoming readers. It controls only its own sharing choice for each paired
//! server, displays granted `network:read` access separately from ordinary
//! access and connection sharing, requires explicit review before expanding
//! sharing, and withdraws immediately offline without dialling or adding
//! viewing demand.

use shaman_client_model::{
    paired_peers::{
        EffectiveSharingStatus, NetworkSharingReview, PeerNetworkReadRight,
        PresentedNetworkSharing, SHARE_CONNECTION_DETAILS_LABEL,
    },
    remote_access::{Barred, RemoteAccess},
};
use shaman_pairing::StoredRemote;
use shaman_protocol::{NetworkSharingState, Remote};

/// Confirmed effective sharing status of a directed pairing, mirroring
/// [`EffectiveSharingStatus`] across UniFFI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum EffectiveSharingKind {
    Shared,
    Paused,
    OtherNeedsUpdate,
    PrivateLocal,
    PrivateRemote,
    WaitingForOther,
}

impl From<EffectiveSharingStatus> for EffectiveSharingKind {
    fn from(status: EffectiveSharingStatus) -> Self {
        match status {
            EffectiveSharingStatus::Shared => Self::Shared,
            EffectiveSharingStatus::Paused => Self::Paused,
            EffectiveSharingStatus::OtherNeedsUpdate => Self::OtherNeedsUpdate,
            EffectiveSharingStatus::PrivateLocal => Self::PrivateLocal,
            EffectiveSharingStatus::PrivateRemote => Self::PrivateRemote,
            EffectiveSharingStatus::WaitingForOther => Self::WaitingForOther,
        }
    }
}

/// Core-owned screen copy for the iPhone Network sharing management view so
/// Swift holds no screen prose of its own (`ios/AGENTS.md`).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkSharingWords {
    /// Shown when this phone holds no paired servers.
    pub empty_message: String,
    /// Footer explaining that this phone does not serve or administer readers,
    /// that expanding sharing requires review, and that stopping sharing takes
    /// effect locally right away.
    pub footer: String,
    /// Shared toggle/action label for enabling connection sharing.
    pub share_toggle_label: String,
}

/// Returns the core-owned screen words for the iPhone Network sharing screen.
#[uniffi::export]
pub fn network_sharing_words() -> NetworkSharingWords {
    NetworkSharingWords {
        empty_message: "No paired servers".to_owned(),
        footer: "This phone does not serve or administer readers. Expanding sharing requires \
                 review; stopping sharing takes effect locally right away."
            .to_owned(),
        share_toggle_label: SHARE_CONNECTION_DETAILS_LABEL.to_owned(),
    }
}

/// Formats the selected server count shown on the Network sharing screen.
#[uniffi::export]
pub fn network_sharing_selected_count(count: u32) -> String {
    format!("{count} selected")
}

/// Per-server network read access, local sharing choice, confirmed effective
/// sharing status, eligibility flags, and pending offline withdrawal warning
/// (#1274, #1294).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkSharingInfo {
    /// Granted `network:read` access from this server, separate from ordinary
    /// access and from connection sharing (e.g. `"Network read: allowed"`,
    /// `"Network read: paused"`, `"Network read: off"`).
    pub network_read_label: String,
    /// Whether this server has granted `network:read` to this phone (and is
    /// not paused).
    pub network_read_allowed: bool,
    /// This phone's local sharing choice for this directed pairing.
    pub local_share: bool,
    /// Core-owned label for this phone's local choice
    /// (`"Local sharing: on"` / `"Local sharing: off"`).
    pub local_label: String,
    /// Confirmed effective sharing status.
    pub effective: EffectiveSharingKind,
    /// Core-owned effective status label naming the server where relevant
    /// and never saying "version" or "floor".
    pub effective_label: String,
    /// Core-owned status line (`"Connection sharing: …"`).
    pub status_line: String,
    /// Warning shown when this phone withdrew sharing locally and is still
    /// waiting for confirmation that the server received the change.
    pub pending_withdrawal_warning: Option<String>,
    /// Whether this pairing may be individually enabled right now (local
    /// sharing is off and the server is not known to need an update).
    pub can_enable: bool,
    /// Whether this pairing may be individually withdrawn right now (local
    /// sharing is on).
    pub can_withdraw: bool,
    /// Whether this pairing is eligible for bulk enablement (not paused, not
    /// known to need an update, and local sharing is currently off).
    pub eligible_for_bulk_enable: bool,
    /// Core-owned button label (`"Share connection details"` or
    /// `"Stop sharing"`).
    pub toggle_label: String,
    /// Accessible button label naming this server.
    pub toggle_a11y_label: String,
}

impl NetworkSharingInfo {
    /// Builds the presented network sharing summary for `remote`.
    pub fn of(remote: &Remote) -> Self {
        let access = RemoteAccess::of(remote);
        let paused = access.barred() == Some(Barred::Paused);
        let network_read_right = match remote.grant() {
            Some(grant) => PeerNetworkReadRight::of(&grant),
            None => PeerNetworkReadRight::NotAllowed,
        };
        Self::from_parts(
            &remote.name,
            &remote.network_sharing,
            paused,
            network_read_right,
        )
    }

    fn from_parts(
        name: &str,
        state: &NetworkSharingState,
        paused: bool,
        network_read_right: PeerNetworkReadRight,
    ) -> Self {
        let presented = PresentedNetworkSharing::of(state, name, paused);
        let effective = EffectiveSharingKind::from(presented.effective);
        let can_enable =
            !presented.local_share && !matches!(effective, EffectiveSharingKind::OtherNeedsUpdate);
        let can_withdraw = presented.local_share;
        let eligible_for_bulk_enable = !paused && can_enable;
        Self {
            network_read_label: network_read_right.label().to_owned(),
            network_read_allowed: network_read_right == PeerNetworkReadRight::Allowed,
            local_share: presented.local_share,
            local_label: presented.local_label.to_owned(),
            effective,
            effective_label: presented.effective_label.clone(),
            status_line: presented.status_line.clone(),
            pending_withdrawal_warning: presented.pending_withdrawal_warning.clone(),
            can_enable,
            can_withdraw,
            eligible_for_bulk_enable,
            toggle_label: presented.toggle_action_label().to_owned(),
            toggle_a11y_label: presented.toggle_a11y_label(name),
        }
    }
}

/// Builds a [`NetworkSharingInfo`] using the core's own projection rules so
/// debug fake scenarios never duplicate core prose or eligibility logic.
#[uniffi::export]
pub fn fake_network_sharing_info(
    name: String,
    paused: bool,
    needs_update: bool,
    network_read_allowed: bool,
    local_share: bool,
    remote_share: bool,
    pending_withdrawal: bool,
) -> NetworkSharingInfo {
    let mut state = NetworkSharingState::default();
    if needs_update {
        state.mark_remote_supported(false);
    } else {
        state.apply_remote_choice(remote_share, 1);
        if local_share {
            state.set_local_share(true);
            state.apply_ack(1);
        } else if pending_withdrawal {
            state.set_local_share(true);
            state.apply_ack(1);
            state.set_local_share(false);
        }
    }
    let read_right = if paused {
        PeerNetworkReadRight::Paused
    } else if network_read_allowed {
        PeerNetworkReadRight::Allowed
    } else {
        PeerNetworkReadRight::NotAllowed
    };
    NetworkSharingInfo::from_parts(&name, &state, paused, read_right)
}

/// Core-owned expansion review shown before enabling connection sharing for
/// one or more paired servers on iPhone (#1274, #1294).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkSharingExpansionReview {
    /// Heading for the expansion review sheet.
    pub heading: String,
    /// Names of eligible servers whose local sharing will be enabled.
    pub eligible_names: Vec<String>,
    /// Remote identifiers (fingerprints) of eligible servers to apply.
    pub eligible_remotes: Vec<String>,
    /// Note explaining any selected servers excluded from bulk enablement
    /// (such as paused servers or servers that need an update), if any.
    pub excluded_note: Option<String>,
    /// Local reader summary (on iPhone, explains that this phone does not
    /// serve and has no local authorised readers).
    pub local_readers_summary: String,
    /// Full explanation of what current and future authorised viewers may
    /// learn, confirming this phone never fetches another machine's reader
    /// list and naming excluded sensitive data.
    pub explanation: String,
    /// Explicit confirmation checkbox/toggle label.
    pub confirm_label: String,
    /// Primary confirm button label.
    pub enable_label: String,
}

/// Builds the expansion review for enabling sharing on the requested `remotes`
/// (matched by fingerprint or name) among `held`.
///
/// For bulk selections (`requested.len() > 1`), paused servers, servers that
/// need an update, and servers already sharing locally are excluded from
/// `eligible_remotes` and described in `excluded_note`. For a single-server
/// review, the server is eligible whenever local sharing is off and it is not
/// known to need an update (individual edits on a paused server save the
/// phone's choice for resume without resuming access).
pub(crate) fn review_expansion(
    held: &[StoredRemote],
    requested: &[String],
) -> NetworkSharingExpansionReview {
    let is_bulk = requested.len() > 1;
    let mut eligible_names = Vec::new();
    let mut eligible_remotes = Vec::new();
    let mut excluded_reasons = Vec::new();

    for key in requested {
        let Some(stored) = held
            .iter()
            .find(|s| s.remote.fingerprint == *key || s.remote.name == *key)
        else {
            continue;
        };
        if eligible_remotes.contains(&stored.remote.fingerprint) {
            continue;
        }
        let info = NetworkSharingInfo::of(&stored.remote);
        if info.local_share {
            if is_bulk {
                excluded_reasons.push(format!("{} (already sharing)", stored.remote.name));
            }
            continue;
        }
        if !info.can_enable {
            excluded_reasons.push(format!("{} (update required)", stored.remote.name));
            continue;
        }
        if is_bulk && !info.eligible_for_bulk_enable {
            excluded_reasons.push(format!("{} (paused)", stored.remote.name));
            continue;
        }
        eligible_names.push(stored.remote.name.clone());
        eligible_remotes.push(stored.remote.fingerprint.clone());
    }

    build_expansion_review(eligible_names, eligible_remotes, excluded_reasons)
}

/// Builds a [`NetworkSharingExpansionReview`] from pre-classified eligible
/// names/remotes and excluded reason strings so debug fake scenarios share
/// the exact core prose.
#[uniffi::export]
pub fn fake_network_sharing_expansion_review(
    eligible_names: Vec<String>,
    eligible_remotes: Vec<String>,
    excluded_reasons: Vec<String>,
) -> NetworkSharingExpansionReview {
    build_expansion_review(eligible_names, eligible_remotes, excluded_reasons)
}

fn build_expansion_review(
    eligible_names: Vec<String>,
    eligible_remotes: Vec<String>,
    excluded_reasons: Vec<String>,
) -> NetworkSharingExpansionReview {
    let excluded_note = (!excluded_reasons.is_empty()).then(|| {
        format!(
            "Skipped: {}. Paused pairings and servers that need an update are not enabled in bulk.",
            excluded_reasons.join(", ")
        )
    });

    let local_readers_summary =
        "This phone does not serve, so it has no local authorised readers.".to_owned();

    if eligible_names.len() == 1 {
        let single = NetworkSharingReview::for_expansion(&eligible_names[0], &[]);
        return NetworkSharingExpansionReview {
            heading: single.heading.to_owned(),
            eligible_names,
            eligible_remotes,
            excluded_note,
            local_readers_summary,
            explanation: single.explanation,
            confirm_label: single.confirm_label.to_owned(),
            enable_label: single.enable_label.to_owned(),
        };
    }

    let explanation = "Sharing lets each selected server disclose its directed pairing with this \
         phone — including machine names, full identity fingerprints, pairing direction, \
         connection state, and path changes — to its current and future authorised viewers. \
         Inspection can reveal addresses, interfaces, transports, relays, Tailscale observations, \
         latency, primary paths, backups, and handoffs. This phone does not fetch another \
         machine’s reader list. Credentials, session content and activity, grants, and \
         administration are never included."
        .to_owned();

    NetworkSharingExpansionReview {
        heading: "Review connection sharing".to_owned(),
        eligible_names,
        eligible_remotes,
        excluded_note,
        local_readers_summary,
        explanation,
        confirm_label:
            "I understand these pairings may be shared with current and future authorised viewers"
                .to_owned(),
        enable_label: SHARE_CONNECTION_DETAILS_LABEL.to_owned(),
    }
}

/// Core-owned explanation shown beside the sharing toggle on the pairing
/// confirmation screen (#1274, #1294).
pub(crate) fn pairing_sharing_note(other_name: &str) -> String {
    format!(
        "Lets {other_name} disclose this directed pairing — including machine names, full \
         identity fingerprints, pairing direction, connection state, and path changes — to its \
         current and future authorised viewers if both sides agree. Inspection can reveal \
         addresses, interfaces, transports, relays, Tailscale observations, latency, primary \
         paths, backups, and handoffs. This phone does not serve and never fetches \
         {other_name}’s reader list. Credentials, session content and activity, grants, and \
         administration are never included. If {other_name} needs an update to support network \
         sharing, this pairing stays private."
    )
}

/// Exported wrapper around [`pairing_sharing_note`] so debug fake invites use
/// the core's exact wording without duplicating prose in Swift.
#[uniffi::export]
pub fn pairing_sharing_note_for(other_name: String) -> String {
    pairing_sharing_note(&other_name)
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{
        NetworkSharingState, PeerCapability, PeerGrant, PostureCeiling, Remote, RemoteStatus,
    };

    use super::*;

    fn remote_with(name: &str, grant: Option<PeerGrant>, sharing: NetworkSharingState) -> Remote {
        let mut remote = Remote {
            edit_revision: Default::default(),
            name: name.to_owned(),
            ways: Vec::new(),
            fingerprint: format!("fp-{name}"),
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: sharing,
        };
        if let Some(grant) = grant {
            remote.hear_grant(Some(grant));
        }
        remote
    }

    #[test]
    fn network_sharing_info_separates_read_access_local_choice_and_effective_status() {
        let mut state = NetworkSharingState::default();
        state.set_local_share(true);
        state.apply_remote_choice(true, 1);
        state.apply_ack(1);

        let grant = PeerGrant::new(
            [PeerCapability::SessionsRead, PeerCapability::NetworkRead],
            PostureCeiling::Routine,
        );
        let info = NetworkSharingInfo::of(&remote_with("Studio", Some(grant), state));
        assert_eq!(info.network_read_label, "Network read: allowed");
        assert!(info.network_read_allowed);
        assert!(info.local_share);
        assert_eq!(info.local_label, "Local sharing: on");
        assert_eq!(info.effective, EffectiveSharingKind::Shared);
        assert_eq!(info.effective_label, "Shared");
        assert_eq!(info.status_line, "Connection sharing: Shared");
        assert_eq!(info.pending_withdrawal_warning, None);
        assert!(!info.can_enable);
        assert!(info.can_withdraw);
        assert!(!info.eligible_for_bulk_enable);
        assert_eq!(info.toggle_label, "Stop sharing");
    }

    #[test]
    fn paused_and_older_servers_are_excluded_from_bulk_enablement_and_never_say_version_or_floor() {
        let paused_grant = PeerGrant::new([], PostureCeiling::Ask);
        let paused_info = NetworkSharingInfo::of(&remote_with(
            "homelab",
            Some(paused_grant),
            NetworkSharingState::default(),
        ));
        assert_eq!(paused_info.network_read_label, "Network read: paused");
        assert!(!paused_info.network_read_allowed);
        assert_eq!(paused_info.effective, EffectiveSharingKind::Paused);
        assert!(paused_info.can_enable);
        assert!(!paused_info.can_withdraw);
        assert!(!paused_info.eligible_for_bulk_enable);

        let mut old_state = NetworkSharingState::default();
        old_state.mark_remote_supported(false);
        let old_info = NetworkSharingInfo::of(&remote_with("legacy", None, old_state));
        assert_eq!(old_info.network_read_label, "Network read: off");
        assert_eq!(old_info.effective, EffectiveSharingKind::OtherNeedsUpdate);
        assert_eq!(old_info.effective_label, "Update legacy");
        assert!(!old_info.effective_label.to_lowercase().contains("version"));
        assert!(!old_info.effective_label.to_lowercase().contains("floor"));
        assert!(!old_info.can_enable);
        assert!(!old_info.can_withdraw);
        assert!(!old_info.eligible_for_bulk_enable);
    }

    #[test]
    fn pending_withdrawal_warning_names_server_when_offline_withdrawal_unacked() {
        let mut state = NetworkSharingState::default();
        state.set_local_share(true);
        state.apply_remote_choice(true, 1);
        state.apply_ack(1);
        state.set_local_share(false);

        let info = NetworkSharingInfo::of(&remote_with("Studio", None, state));
        assert!(!info.local_share);
        assert_eq!(info.effective, EffectiveSharingKind::PrivateLocal);
        assert_eq!(
            info.pending_withdrawal_warning.as_deref(),
            Some("Studio may still share this pairing until it receives your change.")
        );
    }

    #[test]
    fn disclosure_copy_names_what_inspection_reveals_and_excludes() {
        let note = pairing_sharing_note("Studio");
        assert!(note.contains("addresses, interfaces, transports, relays, Tailscale observations"));
        assert!(note.contains("Credentials"));

        let single = fake_network_sharing_expansion_review(
            vec!["Studio".to_owned()],
            vec!["fp-studio".to_owned()],
            Vec::new(),
        );
        assert!(
            single
                .explanation
                .contains("addresses, interfaces, transports, relays, Tailscale observations")
        );

        let bulk = fake_network_sharing_expansion_review(
            vec!["Studio".to_owned(), "Workstation".to_owned()],
            vec!["fp-studio".to_owned(), "fp-workstation".to_owned()],
            Vec::new(),
        );
        assert!(
            bulk.explanation
                .contains("addresses, interfaces, transports, relays, Tailscale observations")
        );
    }
}

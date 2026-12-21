use shaman_protocol::{
    Peer, PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling, SessionTimestamp,
    StatedGrant, UpdatePeerRequest,
};

use super::{GrantChoice, GrantDraft, PeerEdit, PeerEditAnswered, PeerReading, RemovalWords};

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const NOW: SessionTimestamp = SessionTimestamp(1_700_000_000_000);

fn before(millis: u64) -> Option<SessionTimestamp> {
    Some(SessionTimestamp(NOW.0 - millis))
}

fn laptop(grant: PeerGrant) -> Peer {
    let fingerprint = "ab12cd34ef567890".repeat(4);
    Peer {
        id: fingerprint.clone(),
        fingerprint,
        name: "laptop".to_owned(),
        behind: false,
        connected: false,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        paired_at: before(3 * DAY),
        last_seen_at: before(2 * HOUR),
        grant: grant.into(),
        identity: None,
        network_sharing: Default::default(),
    }
}

fn operating() -> Peer {
    laptop(PeerGrantPreset::Operate.grant())
}

fn editing(peer: &Peer) -> PeerEdit {
    PeerEdit::of(peer).expect("the server says what it may do")
}

/// The one request that adds `added`, removes `removed` and sets `ceiling`.
fn asking(
    added: &[PeerCapability],
    removed: &[PeerCapability],
    ceiling: Option<PostureCeiling>,
) -> Option<UpdatePeerRequest> {
    Some(UpdatePeerRequest {
        grant: StatedGrant {
            capabilities: None,
            posture_ceiling: ceiling,
        },
        add_capabilities: added.to_vec(),
        expected_revision: None,
        remove_capabilities: removed.to_vec(),
    })
}

#[test]
fn a_peer_is_read_by_how_it_stands_and_what_it_may_do() {
    let peer = operating();
    let reading = PeerReading::of(&peer, NOW);
    assert_eq!(reading.name, "laptop");
    assert_eq!(reading.fingerprint, "ab12cd34");
    assert!(!reading.connected);
    assert_eq!(reading.seen, "Last seen 2 hours ago");
    assert_eq!(reading.paired.as_deref(), Some("Paired 3 days ago"));
    assert_eq!(reading.access.as_deref(), Some("Operate · routine"));
    assert_eq!(reading.behind, None);

    let peer = Peer {
        connected: true,
        behind: true,
        ..laptop(PeerGrant::new([], PostureCeiling::Ask))
    };
    let reading = PeerReading::of(&peer, NOW);
    assert!(reading.connected);
    assert_eq!(reading.seen, "Connected");
    assert_eq!(reading.access.as_deref(), Some("Paused"));
    assert_eq!(reading.behind, Some("Too old · update Shaman there"));
}

#[test]
fn a_peer_never_heard_from_is_told_from_one_paired_before_that_was_kept() {
    let peer = Peer {
        last_seen_at: None,
        ..operating()
    };
    assert_eq!(PeerReading::of(&peer, NOW).seen, "Never connected");

    let peer = Peer {
        paired_at: None,
        last_seen_at: None,
        ..operating()
    };
    let reading = PeerReading::of(&peer, NOW);
    assert_eq!(reading.seen, "Last seen not recorded");
    assert_eq!(reading.paired, None);
}

#[test]
fn a_draft_starts_as_what_the_peer_holds_and_asks_for_nothing() {
    let draft = GrantDraft::new(PeerGrantPreset::Operate.grant());
    assert_eq!(draft.grant(), PeerGrantPreset::Operate.grant());
    assert_eq!(
        draft.choice(),
        Some(GrantChoice::Preset(PeerGrantPreset::Operate))
    );
    assert_eq!(draft.request(), None);
    assert_eq!(draft.warning(), None);
}

#[test]
fn what_is_toggled_is_asked_for_alone_and_toggled_back_is_not() {
    let mut draft = GrantDraft::new(PeerGrantPreset::Operate.grant());
    draft.toggle(PeerCapability::AgentsRemote);
    draft.toggle(PeerCapability::UsageRead);
    draft.set_posture_ceiling(PostureCeiling::Contained);
    assert_eq!(draft.choice(), None);
    assert_eq!(draft.grant().summary(), "Custom · contained");
    assert_eq!(
        draft.request(),
        asking(
            &[PeerCapability::AgentsRemote],
            &[PeerCapability::UsageRead],
            Some(PostureCeiling::Contained)
        )
    );

    draft.toggle(PeerCapability::AgentsRemote);
    draft.toggle(PeerCapability::UsageRead);
    draft.set_posture_ceiling(PostureCeiling::Routine);
    assert_eq!(draft.request(), None);
}

/// What a Preset chosen asks for makes the Peer hold exactly that, whatever it
/// comes to hold before the Server makes the edit.
#[test]
fn a_preset_chosen_is_asked_for_whole() {
    let mut draft = GrantDraft::new(PeerGrantPreset::Operate.grant());
    draft.choose(GrantChoice::Preset(PeerGrantPreset::Observe));
    assert_eq!(draft.grant(), PeerGrantPreset::Observe.grant());
    assert_eq!(
        draft.request(),
        asking(
            &[PeerCapability::SessionsRead],
            &[
                PeerCapability::SessionsOperate,
                PeerCapability::FilesystemRead,
                PeerCapability::UsageRead,
                PeerCapability::ForgeRead,
                PeerCapability::ForgeWrite,
                PeerCapability::NetworkRead,
                PeerCapability::AgentsRemote
            ],
            Some(PostureCeiling::Ask)
        )
    );

    draft.choose(GrantChoice::Preset(PeerGrantPreset::Operate));
    assert_eq!(draft.request(), None, "it holds that already");
}

#[test]
fn pausing_allows_nothing_and_leaves_the_ceiling_to_be_found_again() {
    let mut draft = GrantDraft::new(PeerGrantPreset::Operate.grant());
    draft.choose(GrantChoice::Paused);
    assert_eq!(draft.choice(), Some(GrantChoice::Paused));
    assert_eq!(draft.grant(), PeerGrant::new([], PostureCeiling::Routine));
    assert_eq!(
        draft.request(),
        asking(
            &[],
            &[
                PeerCapability::SessionsRead,
                PeerCapability::SessionsOperate,
                PeerCapability::FilesystemRead,
                PeerCapability::UsageRead,
                PeerCapability::ForgeRead,
                PeerCapability::ForgeWrite,
                PeerCapability::NetworkRead,
                PeerCapability::AgentsRemote
            ],
            None
        )
    );
}

#[test]
fn an_edit_made_elsewhere_shows_through_what_the_reader_has_not_said() {
    let mut peer = operating();
    let mut edit = editing(&peer);
    assert!(edit.change_draft(|draft| draft.toggle(PeerCapability::UsageRead)));

    peer.grant = PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into();
    assert!(edit.follow(std::slice::from_ref(&peer)));
    assert_eq!(
        edit.draft().grant(),
        PeerGrantPreset::Observe.grant(),
        "both took usage metrics away, and the rest is the other hand's"
    );
    assert_eq!(edit.draft().request(), None);

    peer.grant = PeerGrantPreset::Full.grant().into();
    assert!(edit.follow(std::slice::from_ref(&peer)));
    assert_eq!(
        edit.draft().request(),
        asking(&[], &[PeerCapability::UsageRead], None)
    );
}

#[test]
fn an_edit_is_over_once_its_peer_is_gone() {
    let peer = operating();
    let other = Peer {
        id: "other".to_owned(),
        ..operating()
    };
    let mut edit = editing(&peer);
    assert!(edit.follow(&[other.clone(), peer]));
    assert!(!edit.follow(&[other]));
}

#[test]
fn an_edit_is_saved_once_and_stands_as_it_was_where_it_is_refused() {
    let peer = operating();
    let mut edit = editing(&peer);
    assert_eq!(edit.save(1), None, "nothing changed");
    assert!(!edit.is_saving());

    assert!(edit.change_draft(|draft| draft.choose(GrantChoice::Preset(PeerGrantPreset::Full))));
    assert!(edit.save(1).is_some());
    assert!(edit.is_saving());
    assert_eq!(edit.save(2), None, "it is being saved");
    assert!(
        !edit.change_draft(|draft| draft.toggle(PeerCapability::UsageRead)),
        "and takes no change meanwhile"
    );

    let refused = || Err("The peers could not be stored".to_owned());
    assert_eq!(edit.answered(2, refused()), PeerEditAnswered::NotAwaited);
    assert!(edit.is_saving());
    assert_eq!(edit.refusal(), None);
    assert_eq!(edit.answered(1, refused()), PeerEditAnswered::Refused);
    assert!(!edit.is_saving());
    assert_eq!(edit.refusal(), Some("The peers could not be stored"));
    assert_eq!(edit.draft().grant(), PeerGrantPreset::Full.grant());

    assert!(edit.save(3).is_some());
    assert_eq!(edit.refusal(), None);
    assert_eq!(edit.answered(1, Ok(())), PeerEditAnswered::NotAwaited);
    assert_eq!(edit.answered(3, Ok(())), PeerEditAnswered::Saved);
}

#[test]
fn a_peer_whose_server_says_nothing_of_its_access_is_not_edited() {
    let peer = Peer {
        grant: StatedGrant::default(),
        ..operating()
    };
    assert!(PeerEdit::of(&peer).is_none());
    assert_eq!(PeerReading::of(&peer, NOW).access, None);
}

#[test]
fn saving_warns_of_what_its_agents_lose_here() {
    let full = || GrantDraft::new(PeerGrantPreset::Full.grant());

    let mut draft = full();
    draft.toggle(PeerCapability::AgentsRemote);
    draft.set_posture_ceiling(PostureCeiling::Ask);
    assert_eq!(
        draft.warning(),
        Some("Saving stops and deletes this peer's delegated work. Top-level sessions stay.")
    );

    let mut draft = full();
    draft.set_posture_ceiling(PostureCeiling::Contained);
    assert_eq!(
        draft.warning(),
        Some(
            "Saving holds whatever its agents have running here to this limit, and interrupts \
             what cannot change while it works."
        )
    );

    let mut draft = full();
    draft.toggle(PeerCapability::UsageRead);
    assert_eq!(draft.warning(), None);

    let mut draft = GrantDraft::new(PeerGrantPreset::Operate.grant());
    draft.set_posture_ceiling(PostureCeiling::Ask);
    assert_eq!(draft.warning(), None, "it had no agents here to hold");

    let mut draft = GrantDraft::new(PeerGrant::new(PeerCapability::ALL, PostureCeiling::Ask));
    draft.set_posture_ceiling(PostureCeiling::Unrestricted);
    assert_eq!(draft.warning(), None, "raising it stops nothing");
}

#[test]
fn removing_peers_names_them_and_says_what_it_ends() {
    let one = RemovalWords::of(&operating());
    assert_eq!(one.question, "Remove “laptop”?");
    assert_eq!(
        one.effects,
        "Its connection is cut. Its delegated agents and their work here are stopped and deleted. Ordinary sessions remain. A standing invite can be used to pair again."
    );
    assert_eq!(one.confirm, "Remove");

    assert!(
        RemovalWords::every(0)
            .unwrap()
            .question
            .contains("no peers paired")
    );
    let single = RemovalWords::every(1).unwrap();
    assert_eq!(single.question, "Remove the 1 peer of this server?");
    let all = RemovalWords::every(3).unwrap();
    assert_eq!(all.question, "Remove all 3 peers of this server?");
    assert_eq!(
        all.effects,
        "Every peer's connection is cut, whatever their agents have running here is stopped, and \
         any invite not yet redeemed stops working."
    );
    assert_eq!(all.confirm, "Remove all");
}

#[test]
fn no_words_for_access_name_a_version_or_a_floor() {
    let words = PeerCapability::ALL
        .map(super::capability_words)
        .into_iter()
        .chain(PostureCeiling::ALL.map(super::ceiling_words))
        .chain(GrantChoice::ALL.map(GrantChoice::words));
    let mut labels = std::collections::HashSet::new();
    for words in words {
        assert!(
            labels.insert(words.label),
            "{} says two things",
            words.label
        );
        for said in [words.label, words.about] {
            assert!(said.starts_with(char::is_uppercase), "{said}");
            assert!(!said.ends_with('.'), "{said}");
            let lower = said.to_lowercase();
            assert!(
                !lower.contains("version") && !lower.contains("floor"),
                "{said}"
            );
        }
    }
}

#[test]
fn incoming_peer_reading_shows_effective_network_read_right_separate_from_disclosure() {
    use super::{EffectiveSharingStatus, PeerNetworkReadRight};

    let allowed = operating();
    let reading = PeerReading::of(&allowed, NOW);
    assert_eq!(reading.network_read, Some(PeerNetworkReadRight::Allowed));
    assert_eq!(reading.sharing.local_label, "Local sharing: off");
    assert_eq!(
        reading.sharing.effective,
        EffectiveSharingStatus::PrivateLocal
    );
    assert_eq!(
        reading.sharing.status_line,
        "Connection sharing: Private on this machine"
    );

    let upgraded_full = laptop(PeerGrantPreset::Full.unreviewed_grant());
    let reading = PeerReading::of(&upgraded_full, NOW);
    assert_eq!(reading.access.as_deref(), Some("Full"));
    assert_eq!(reading.network_read, Some(PeerNetworkReadRight::NotAllowed));
    assert_eq!(
        reading.sharing.effective,
        EffectiveSharingStatus::PrivateLocal
    );

    let paused = laptop(PeerGrant::new([], PostureCeiling::Routine));
    let reading = PeerReading::of(&paused, NOW);
    assert_eq!(reading.network_read, Some(PeerNetworkReadRight::Paused));
    assert_eq!(reading.sharing.effective, EffectiveSharingStatus::Paused);
    assert_eq!(reading.sharing.status_line, "Connection sharing: Paused");
}

#[test]
fn presented_network_sharing_covers_all_effective_statuses_and_pending_withdrawal() {
    use super::{
        EffectiveSharingStatus, NetworkSharingReview, PresentedNetworkSharing,
        locally_known_network_readers,
    };
    use shaman_protocol::NetworkSharingState;

    // 1. Default unknown -> private on this machine.
    let mut state = NetworkSharingState::default();
    let shown = PresentedNetworkSharing::of(&state, "Studio", false);
    assert_eq!(shown.local_label, "Local sharing: off");
    assert_eq!(shown.effective, EffectiveSharingStatus::PrivateLocal);
    assert_eq!(shown.effective_label, "Private on this machine");
    assert!(shown.pending_withdrawal_warning.is_none());

    // 2. Local on, remote unknown -> Waiting for Studio.
    state.set_local_share(true);
    let shown = PresentedNetworkSharing::of(&state, "Studio", false);
    assert_eq!(shown.local_label, "Local sharing: on");
    assert_eq!(shown.effective, EffectiveSharingStatus::WaitingForOther);
    assert_eq!(shown.effective_label, "Waiting for Studio");

    // 3. Local on, remote explicitly declined -> Private on Studio.
    state.apply_remote_choice(false, 1);
    let shown = PresentedNetworkSharing::of(&state, "Studio", false);
    assert_eq!(shown.effective, EffectiveSharingStatus::PrivateRemote);
    assert_eq!(shown.effective_label, "Private on Studio");

    // 4. Both agreed and confirmed -> Shared.
    state.apply_remote_choice(true, 2);
    state.apply_ack(1);
    let shown = PresentedNetworkSharing::of(&state, "Studio", false);
    assert_eq!(shown.effective, EffectiveSharingStatus::Shared);
    assert_eq!(shown.effective_label, "Shared");

    // 5. Paused overrides effective status while keeping local choice visible.
    let paused = PresentedNetworkSharing::of(&state, "Studio", true);
    assert!(paused.local_share);
    assert_eq!(paused.effective, EffectiveSharingStatus::Paused);
    assert_eq!(paused.effective_label, "Paused");

    // 6. Offline withdrawal -> immediately private locally with pending warning.
    state.set_local_share(false);
    let withdrawn = PresentedNetworkSharing::of(&state, "Studio", false);
    assert_eq!(withdrawn.local_label, "Local sharing: off");
    assert_eq!(withdrawn.effective, EffectiveSharingStatus::PrivateLocal);
    assert_eq!(
        withdrawn.pending_withdrawal_warning.as_deref(),
        Some("Studio may still share this pairing until it receives your change.")
    );

    // 7. Unsupported peer names side to update without saying "version" or "floor".
    let mut unsupported = NetworkSharingState::default();
    unsupported.mark_remote_supported(false);
    let shown = PresentedNetworkSharing::of(&unsupported, "Studio", false);
    assert_eq!(shown.effective, EffectiveSharingStatus::OtherNeedsUpdate);
    assert_eq!(shown.effective_label, "Update Studio");
    let lower = shown.status_line.to_lowercase();
    assert!(!lower.contains("version") && !lower.contains("floor"));

    // 8. Expansion review names locally known readers (excluding paused/non-readers)
    //    and explains remote and future viewers.
    let mut reader_peer = operating();
    reader_peer.name = "MacBook".to_owned();
    let mut non_reader = laptop(PeerGrantPreset::Observe.grant());
    non_reader.name = "ViewerOff".to_owned();
    let mut paused_peer = laptop(PeerGrant::new([], PostureCeiling::Routine));
    paused_peer.name = "PausedPeer".to_owned();
    let readers = locally_known_network_readers(&[reader_peer, non_reader, paused_peer]);
    assert_eq!(readers, vec!["MacBook".to_owned()]);
    let review = NetworkSharingReview::for_expansion("Studio", &readers);
    assert!(review.local_readers_summary.contains("MacBook"));
    assert!(!review.local_readers_summary.contains("ViewerOff"));
    assert!(!review.local_readers_summary.contains("PausedPeer"));
    assert!(review.explanation.contains("Studio’s viewers"));
    assert!(review.explanation.contains("future authorised viewers"));
    assert!(
        review
            .explanation
            .contains("does not fetch Studio’s reader list")
    );
}

#[test]
fn expanding_network_read_requires_deliberate_review_and_withdrawing_does_not() {
    // An upgraded Full peer without network:read requires review when Full or
    // network:read is applied.
    let upgraded_full = laptop(PeerGrantPreset::Full.unreviewed_grant());
    let mut edit = editing(&upgraded_full);
    assert!(!edit.needs_network_read_review());

    assert!(edit.change_draft(|draft| draft.choose(GrantChoice::Preset(PeerGrantPreset::Full))));
    assert!(edit.draft().expands_network_read());
    assert!(edit.needs_network_read_review());
    assert!(!edit.can_save());
    assert_eq!(edit.save(1), None, "cannot save before deliberate review");

    edit.confirm_network_read_review();
    assert!(!edit.needs_network_read_review());
    assert!(edit.can_save());

    // Changing the draft again resets review confirmation so the final state is reviewed.
    assert!(edit.change_draft(|draft| draft.toggle(PeerCapability::UsageRead)));
    assert!(edit.needs_network_read_review());
    assert_eq!(edit.save(2), None);

    edit.confirm_network_read_review();
    let saved = edit.save(3).expect("reviewed expansion saves");
    assert!(
        saved
            .add_capabilities
            .contains(&PeerCapability::NetworkRead)
    );

    // Withdrawing network:read needs no review confirmation.
    let mut active = editing(&operating());
    assert!(active.change_draft(|draft| draft.toggle(PeerCapability::NetworkRead)));
    assert!(!active.draft().expands_network_read());
    assert!(!active.needs_network_read_review());
    assert!(active.can_save());
    let withdrew = active.save(4).expect("withdrawal saves immediately");
    assert_eq!(
        withdrew.remove_capabilities,
        vec![PeerCapability::NetworkRead]
    );
}

#[test]
fn toggling_network_read_never_resumes_a_paused_peer() {
    let paused = laptop(PeerGrant::new([], PostureCeiling::Routine));
    let mut draft = GrantDraft::new(paused.grant.grant().unwrap());
    assert!(!draft.can_toggle(PeerCapability::NetworkRead));
    draft.toggle(PeerCapability::NetworkRead);
    assert!(draft.grant().is_paused());
    assert!(!draft.allows(PeerCapability::NetworkRead));
    assert_eq!(draft.request(), None);
}

#[test]
fn eligible_relationships_preview_excludes_private_paused_and_revoked_pairings() {
    use super::{InviteCreationSharingReview, eligible_relationships_summary};
    use shaman_protocol::{NetworkSharingState, Remote, RemoteStatus};

    let mut shared_peer = laptop(PeerGrantPreset::Operate.grant());
    shared_peer.name = "macbook".to_owned();
    shared_peer.network_sharing.set_local_share(true);
    shared_peer.network_sharing.apply_remote_choice(true, 1);
    shared_peer.network_sharing.apply_ack(1);

    let mut paused_shared_peer = laptop(PeerGrant::new([], PostureCeiling::Routine));
    paused_shared_peer.name = "paused-box".to_owned();
    paused_shared_peer.network_sharing.set_local_share(true);
    paused_shared_peer
        .network_sharing
        .apply_remote_choice(true, 1);
    paused_shared_peer.network_sharing.apply_ack(1);

    let mut private_peer = laptop(PeerGrantPreset::Operate.grant());
    private_peer.name = "secret-peer".to_owned();

    let mut shared_remote = Remote {
        edit_revision: Default::default(),
        name: "studio".to_owned(),
        fingerprint: "aa".repeat(32),
        ways: Vec::new(),
        status: RemoteStatus::Available,
        icon: None,
        capabilities: Some(PeerGrantPreset::Operate.grant().capabilities().to_vec()),
        posture_ceiling: Some(PostureCeiling::Routine),
        identity: None,
        network_sharing: NetworkSharingState::default(),
    };
    shared_remote.network_sharing.set_local_share(true);
    shared_remote.network_sharing.apply_remote_choice(true, 1);
    shared_remote.network_sharing.apply_ack(1);

    let mut revoked_remote = shared_remote.clone();
    revoked_remote.name = "revoked-box".to_owned();
    revoked_remote.status = RemoteStatus::Revoked;

    let mut private_remote = shared_remote.clone();
    private_remote.name = "vault".to_owned();
    private_remote.network_sharing = NetworkSharingState::default();

    let peers = vec![shared_peer, paused_shared_peer, private_peer];
    let remotes = vec![shared_remote, revoked_remote, private_remote];
    let summary = eligible_relationships_summary(&peers, &remotes);
    assert!(summary.contains("macbook \u{2192} this machine"));
    assert!(summary.contains("this machine \u{2192} studio"));
    assert!(summary.contains("Future shared relationships will appear too."));
    assert!(!summary.contains("paused-box"));
    assert!(!summary.contains("secret-peer"));
    assert!(!summary.contains("revoked-box"));
    assert!(!summary.contains("vault"));

    // Invite creation review includes eligible preview only when network:read is granted.
    let with_read = InviteCreationSharingReview::of(true, &peers, &remotes);
    assert!(with_read.eligible_relationships_summary.is_some());
    assert!(with_read.disclosure.contains("full identity fingerprints"));
    assert!(with_read.disclosure.contains("never included"));
    let without_read = InviteCreationSharingReview::of(false, &peers, &remotes);
    assert!(without_read.eligible_relationships_summary.is_none());
}

#[test]
fn pairing_preparation_and_pair_back_reviews_name_side_to_update_without_version_or_floor() {
    use super::{PairBackOfferReview, PairingPreparationReview};
    use shaman_protocol::{HeldOffer, PreparedInvite};

    let supported = PreparedInvite {
        hostname: "Studio".to_owned(),
        fingerprint: "bb".repeat(32),
        grant: PeerGrantPreset::Operate.grant().into(),
        serving_share: Some(true),
        supports_network_sharing_review: true,
        retained_identity: false,
        existing_local_share: None,
        initial_local_share: true,
    };
    let review = PairingPreparationReview::of(&supported, "Studio");
    assert_eq!(review.proposed_read_access, "Network read: allowed");
    assert_eq!(
        review.other_sharing_line,
        "Studio\u{2019}s sharing choice: on"
    );
    assert!(review.initial_local_share);
    assert!(review.retained_note.is_none());
    assert!(review.cancellation_note.contains("unspent"));

    let older = PreparedInvite {
        hostname: "Studio".to_owned(),
        fingerprint: "bb".repeat(32),
        grant: PeerGrantPreset::Operate.unreviewed_grant().into(),
        serving_share: None,
        supports_network_sharing_review: false,
        retained_identity: false,
        existing_local_share: None,
        initial_local_share: false,
    };
    let older_review = PairingPreparationReview::of(&older, "Studio");
    assert!(older_review.proposed_read_access.contains("update Studio"));
    assert!(older_review.other_sharing_line.contains("update Studio"));
    assert!(!older_review.initial_local_share);
    assert!(
        !older_review
            .proposed_read_access
            .to_lowercase()
            .contains("version")
    );
    assert!(
        !older_review
            .proposed_read_access
            .to_lowercase()
            .contains("floor")
    );
    assert!(
        !older_review
            .other_sharing_line
            .to_lowercase()
            .contains("version")
    );
    assert!(
        !older_review
            .other_sharing_line
            .to_lowercase()
            .contains("floor")
    );

    // Legacy pair-back offer starts private.
    let legacy_offer = HeldOffer {
        id: uuid::Uuid::new_v4(),
        peer: "Mac".to_owned(),
        fingerprint: "cc".repeat(32),
        made_at: SessionTimestamp(0),
        offered_name: "mac".to_owned(),
        notice: false,
        answer: None,
        proposed_network_read: None,
        peer_network_sharing: None,
        supports_network_sharing_review: false,
    };
    let legacy_review = PairBackOfferReview::of(&legacy_offer);
    assert!(!legacy_review.supports_review);
    assert!(!legacy_review.initial_local_share);
    let legacy_note = legacy_review
        .legacy_note
        .as_deref()
        .expect("legacy offer includes update note");
    assert!(legacy_note.contains("Update Mac"), "{legacy_note}");
    assert!(!legacy_note.to_lowercase().contains("version"));
    assert!(!legacy_note.to_lowercase().contains("floor"));
    assert!(legacy_review.other_sharing_line.contains("update Mac"));
    assert!(
        !legacy_review
            .other_sharing_line
            .to_lowercase()
            .contains("version")
    );
    assert!(
        !legacy_review
            .other_sharing_line
            .to_lowercase()
            .contains("floor")
    );

    // Reviewed pair-back offer reflects peer's independent choices.
    let reviewed_offer = HeldOffer {
        proposed_network_read: Some(false),
        peer_network_sharing: Some(true),
        supports_network_sharing_review: true,
        ..legacy_offer
    };
    let reviewed = PairBackOfferReview::of(&reviewed_offer);
    assert!(reviewed.supports_review);
    assert_eq!(reviewed.proposed_read_access, "Network read: off");
    assert_eq!(
        reviewed.other_sharing_line,
        "Mac\u{2019}s sharing choice: on"
    );
    assert!(reviewed.initial_local_share);
}

#[test]
fn machine_access_joins_only_full_pins_and_keeps_each_direction_independent() {
    use shaman_protocol::{Remote, RemoteStatus};
    let mut peer = laptop(PeerGrant::new([], PostureCeiling::Routine));
    peer.connected = true;
    let mut remote = Remote {
        edit_revision: Default::default(),
        name: "studio".into(),
        fingerprint: peer.fingerprint.clone(),
        status: RemoteStatus::Unavailable,
        ways: vec![],
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    remote.hear_grant(Some(PeerGrantPreset::Observe.grant()));
    let mut other = remote.clone();
    other.name = peer.name.clone();
    other.fingerprint.replace_range(63.., "1");
    let remotes = [remote, other];
    let peers = [peer];
    let flow = crate::access::AccessFlow::default();
    let rows = flow.machines(&peers, &remotes);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name(), "studio");
    assert!(rows[0].outbound().contains("Observe"));
    assert!(rows[0].outbound().contains("Unreachable"));
    assert!(rows[0].inbound().contains("Paused"));
    assert!(rows[0].inbound().contains("Connected"));
    assert_eq!(rows[1].inbound(), "Not paired");
    assert!(
        rows[0]
            .removal_effects("Desk")
            .contains("Desk stays paired with studio")
    );
    let mut flow = flow;
    flow.offers.made.push(shaman_protocol::MadeOffer {
        id: uuid::Uuid::nil(),
        remote: "studio".into(),
        made_at: NOW,
        withdrawn: false,
        held_up: None,
        grant: None,
        network_sharing: None,
    });
    assert_eq!(
        flow.machines(&[], &remotes)[0].inbound(),
        "Offer sent · no access"
    );
    assert!(
        flow.outstanding(crate::access::OfferRoute::Terminal)[0]
            .1
            .ends_with("Withdraw in /connect.")
    );
    assert_eq!(flow.machines(&peers, &[])[0].outbound(), "Not paired");
}

#[test]
fn a_pending_offer_grants_nothing_and_can_be_reviewed_in_either_client() {
    let peer = operating();
    let mut flow = crate::access::AccessFlow::default();
    flow.offers.held.push(shaman_protocol::HeldOffer {
        id: uuid::Uuid::nil(),
        peer: peer.name.clone(),
        fingerprint: peer.fingerprint.clone(),
        offered_name: "studio".into(),
        made_at: NOW,
        notice: true,
        answer: None,
        proposed_network_read: None,
        peer_network_sharing: None,
        supports_network_sharing_review: false,
    });
    assert!(flow.machines(&[], &[]).is_empty());
    assert_eq!(
        flow.machines(std::slice::from_ref(&peer), &[])[0].outbound(),
        "Offer pending · no access"
    );
    assert!(
        flow.outstanding(crate::access::OfferRoute::Terminal)[0]
            .1
            .ends_with("Answer in /connect.")
    );
    assert!(
        flow.outstanding(crate::access::OfferRoute::Desktop)[0]
            .1
            .ends_with("Answer in Manage.")
    );
    assert!(flow.offers.held[0].notice);

    use crate::access::{OfferRoute, PendingOffer};
    let mut other = crate::access::OfferNotices::default();
    other.observe(&flow.offers.held);
    flow.offers.held[0].notice = false;
    other.observe(&flow.offers.held);
    assert!(other.take_claims().is_empty());
    flow.offers.held[0].notice = true;
    let mut notices = crate::access::OfferNotices::default();
    notices.observe(&flow.offers.held);
    let id = flow.offers.held[0].id;
    assert_eq!(notices.take_claims(), vec![id]);
    flow.offers.held[0].notice = false;
    flow.offers.held[0].answer = Some(shaman_protocol::OfferAcceptance {
        redeeming: false,
        name: "studio".into(),
        network_sharing: None,
        held_up: Some(shaman_protocol::OfferHeldUp::TermsChanged),
    });
    notices.observe(&flow.offers.held);
    assert!(notices.claimed(id, true, &flow.offers.held).is_none());
    let mut waiting = flow.offers.held[0].clone();
    let accept = crate::access::accept_or_rename_offer;
    assert!(accept(&waiting, "other", true, &[]).is_err());
    waiting.answer.as_mut().unwrap().held_up = None;
    for bad in ["", " ", " other", "other ", "EvErYwHeRe"] {
        assert!(accept(&waiting, bad, false, &[]).is_err());
    }
    assert!(accept(&waiting, "other", true, &["other".into()]).is_err());
    assert_eq!(
        accept(&waiting, "other", true, &[]).unwrap(),
        shaman_protocol::AnswerOfferRequest::Rename {
            expected: "studio".into(),
            name: "other".into()
        }
    );
    waiting.answer.as_mut().unwrap().redeeming = true;
    assert!(accept(&waiting, "other", true, &[]).is_err());
    let peers = [peer];
    let rows = flow.machines(&peers, &[]);
    let pending = rows[0].pending_outbound().unwrap();
    assert!(matches!(pending, PendingOffer::Paused(_)));
    assert_eq!(pending.summary(), "Pairing back paused");
    assert!(
        rows[0]
            .removal_effects("Desk")
            .contains("The offer to pair back ends.")
    );
    for (route, destination) in [
        (OfferRoute::Terminal, "/connect"),
        (OfferRoute::Desktop, "Manage"),
    ] {
        let guidance = pending.guidance(route);
        assert!(guidance.contains("fresh ordinary invite"));
        assert!(guidance.ends_with(&format!("Cancel acceptance in {destination}.")));
        let outstanding = &flow.outstanding(route)[0].1;
        assert!(outstanding.contains("is paused") && outstanding.ends_with(&guidance));
    }
}

#[test]
fn resume_reviews_exact_saved_terms_and_stale_reviews_expire() {
    let mut peer = laptop(PeerGrant::new([], PostureCeiling::Ask));
    assert!(!editing(&peer).can_save());
    let saved = PeerGrant::new([PeerCapability::UsageRead], PostureCeiling::Contained);
    peer.saved_grant = Some(saved.clone());
    let mut edit = editing(&peer);
    assert_eq!(edit.draft().grant(), saved);
    assert!(edit.can_save());
    peer.grant_revision += 1;
    assert!(edit.follow(&[peer]));
    assert!(edit.needs_review());
    assert!(!edit.confirming());

    let mut peer = laptop(PeerGrantPreset::Full.grant());
    let mut edit = editing(&peer);
    edit.change_draft(|d| d.choose(GrantChoice::Paused));
    assert!(edit.save(1).is_none());
    assert!(edit.confirming());
    edit.change_draft(|d| d.choose(GrantChoice::Paused));
    assert!(!edit.confirming());
    peer.grant_revision += 1;
    assert!(edit.follow(&[peer]));
    assert!(edit.needs_review());
    assert!(!edit.confirming());
}

#[test]
fn conflicting_save_rebases_in_either_event_order_and_requires_review() {
    for answer_first in [true, false] {
        let mut peer = laptop(PeerGrantPreset::Full.grant());
        let mut edit = editing(&peer);
        edit.change_draft(|d| d.toggle(PeerCapability::AgentsRemote));
        assert!(edit.save(1).is_none());
        assert_eq!(edit.save(2).unwrap().expected_revision, Some(0));
        peer.grant_revision = 1;
        peer.grant = PeerGrant::new(PeerCapability::ALL, PostureCeiling::Routine).into();
        let refuse = |edit: &mut PeerEdit| {
            assert_eq!(
                edit.answered(2, Err("Access changed".into())),
                PeerEditAnswered::Refused
            );
            assert!(!edit.confirming());
        };
        if answer_first {
            refuse(&mut edit);
        }
        assert!(edit.follow(&[peer]));
        if !answer_first {
            refuse(&mut edit);
        }
        assert!(edit.refusal().unwrap().contains("Access changed"));
        assert_eq!(edit.draft().posture_ceiling(), PostureCeiling::Routine);
        assert!(!edit.draft().allows(PeerCapability::AgentsRemote));
        assert!(edit.save(3).is_none());
        assert!(edit.confirming());
        assert_eq!(edit.save(4).unwrap().expected_revision, Some(1));
    }
}

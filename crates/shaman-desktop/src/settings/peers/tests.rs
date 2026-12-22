use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::events::ManagedEvent;
use shaman_protocol::settings::SettingGroup;
use shaman_protocol::{
    Peer, PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling, StatedGrant,
    UpdatePeerRequest,
};

use super::*;
use crate::fixtures;
use crate::run::own::{OwnAnswer, ProviderFailure};
use crate::testing::{
    NOW, Opened, Opening, a11y_node, a11y_states, asked, element, find, hand_own, land, opened,
    press, rect, running, server, text_of, within,
};

const HOUR: u64 = 3_600_000;

fn laptop() -> Peer {
    Peer {
        connected: true,
        paired_at: Some(shaman_protocol::SessionTimestamp(NOW - 50 * HOUR)),
        last_seen_at: Some(shaman_protocol::SessionTimestamp(NOW)),
        ..fixtures::peer("laptop", "ab12cd34", PeerGrantPreset::Full.grant())
    }
}

fn phone() -> Peer {
    Peer {
        last_seen_at: Some(shaman_protocol::SessionTimestamp(NOW - 3 * HOUR)),
        paired_at: Some(shaman_protocol::SessionTimestamp(NOW - 5 * HOUR)),
        ..fixtures::peer("phone", "77aa01ef", PeerGrantPreset::Operate.grant())
    }
}

fn tell(rt: &mut Runtime<Window>, peers: &[Peer]) {
    land(rt, server(ManagedEvent::Peers(peers.to_vec())));
    settled(rt);
}

fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

/// The window attached, the settings view open on Remote access at its foot, where "Paired machines" stands, over `peers`.
fn on_paired_peers(peers: &[Peer]) -> (Opened, Replies) {
    let mut opened = opened();
    let rt = &mut opened.rt;
    let mut replies = running(rt);
    crate::testing::access_snapshot(rt);
    tell(rt, peers);
    rt.update(|window, _| {
        for peer in peers {
            window.settings.peers.manage(peer.fingerprint.clone());
        }
        window.settings.pose_open();
        window.settings.group = SettingGroup::RemoteAccess;
    });
    settled(rt);
    let scroll_target = peers
        .last()
        .map(|peer| peer_key(&peer.id))
        .unwrap_or_else(|| SECTION_KEY.to_owned());
    rt.update(|_, tx| {
        tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, scroll_target);
    });
    settled(rt);
    let _ = asked(&mut replies);
    (opened, replies)
}

fn requests(replies: &mut Replies) -> Vec<PeersRequest> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Own(OwnRequest::Peers(request)) => Some(request),
            _ => None,
        })
        .collect()
}

/// Presses the segment reading `label` of the choice keyed `key`.
fn pick(rt: &mut Runtime<Window>, key: &str, label: &str) {
    let segment = within(rt, key)
        .into_iter()
        .find(|element| element.text.as_deref() == Some(label))
        .unwrap_or_else(|| panic!("{key} offers no {label}"));
    let [x, y, w, h] = segment.rect;
    rt.pointer_down(x + w / 2.0, y + h / 2.0);
    rt.pointer_up(x + w / 2.0, y + h / 2.0);
    settled(rt);
}

fn esc(rt: &mut Runtime<Window>) {
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settled(rt);
}

/// The key of the element the keys are on.
fn focused(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|element| element.focused)
        .and_then(|element| element.key)
}

/// Holds the element keyed `key` to standing whole within what the sheet shows of the group.
fn in_view(rt: &Runtime<Window>, key: &str) {
    let (list, it) = (rect(rt, crate::settings::SETTINGS_LIST_KEY), rect(rt, key));
    assert!(
        it.y >= list.y && it.bottom() <= list.bottom(),
        "{key} is out of view: {it:?} in {list:?}"
    );
}

fn refusal(message: &str) -> ProviderFailure {
    ProviderFailure {
        kind: None,
        message: message.to_owned(),
    }
}

#[test]
fn each_peer_says_how_it_stands_and_what_it_may_do_as_the_server_tells_it() {
    let old = Peer {
        behind: true,
        ..fixtures::peer("desk", "0f9e", PeerGrant::new([], PostureCeiling::Ask))
    };
    let (Opened { mut rt, .. }, _) = on_paired_peers(&[laptop(), phone(), old.clone()]);
    assert_eq!(text_of(&rt, HEADING_KEY), "Paired machines");
    assert_eq!(text_of(&rt, COUNT_KEY), "3");
    let says =
        |rt: &Runtime<Window>, peer: &Peer, part: &str| text_of(rt, &part_key(&peer.id, part));
    assert_eq!(says(&rt, &laptop(), "name"), "laptop");
    assert_eq!(says(&rt, &laptop(), "seen"), "Connected");
    assert_eq!(says(&rt, &laptop(), "access"), "Full");
    assert_eq!(says(&rt, &laptop(), "paired"), "Paired 2 days ago");
    assert_eq!(says(&rt, &laptop(), "fingerprint-text"), "ab12cd34");
    assert_eq!(says(&rt, &phone(), "seen"), "Last seen 3 hours ago");
    assert_eq!(says(&rt, &phone(), "access"), "Operate · routine");
    assert_eq!(says(&rt, &old, "access"), "Paused");
    assert_eq!(says(&rt, &old, "behind"), "Too old · update Shaman there");
    assert!(find(&rt, &part_key(&phone().id, "behind")).is_none());

    tell(
        &mut rt,
        &[Peer {
            connected: false,
            ..laptop()
        }],
    );
    assert_eq!(text_of(&rt, COUNT_KEY), "1");
    assert_eq!(says(&rt, &laptop(), "seen"), "Last seen just now");
    assert!(find(&rt, &peer_key(&phone().id)).is_none());
}

#[test]
fn with_nobody_paired_there_is_nobody_to_remove_and_it_says_how_to_pair() {
    let (Opened { mut rt, .. }, _) = on_paired_peers(&[]);
    assert!(text_of(&rt, EMPTY_KEY).contains("one-use invite"));
    for (key, label) in [
        ("access-pair.open", "Pair with a machine"),
        ("access-serve.invite.computer", "Invite a computer"),
        ("access-serve.invite.phone", "Invite a phone"),
    ] {
        let action = find(&rt, key).unwrap();
        assert_eq!(action.role, "button");
        assert_eq!(action.label.as_deref(), Some(label));
    }
    let tree = rt.accessibility_json();
    assert!(a11y_states(a11y_node(&tree, REMOVE_ALL_KEY).unwrap()).contains(&"disabled"));
    press(&mut rt, REMOVE_ALL_KEY);
    settled(&mut rt);
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
}

#[test]
fn a_press_on_a_fingerprint_copies_the_whole_of_it() {
    let (
        Opened {
            mut rt, recorded, ..
        },
        _,
    ) = on_paired_peers(&[laptop()]);
    press(&mut rt, &part_key(&laptop().id, "fingerprint"));
    assert_eq!(*recorded.copied.borrow(), [laptop().fingerprint]);
    assert_eq!(text_of(&rt, &part_key(&laptop().id, "copied")), "Copied");
}

/// Nothing is asked of the Server until "Save", which asks for all of it at once.
#[test]
fn an_edit_is_saved_whole_or_let_go_of_whole() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop()]);
    let edit = part_key(&laptop().id, "edit");
    press(&mut rt, &edit);
    settled(&mut rt);
    assert!(find(&rt, WARNING_KEY).is_none());

    press(&mut rt, &capability_key(PeerCapability::UsageRead));
    pick(&mut rt, CEILINGS_KEY, "Contained");
    assert_eq!(
        text_of(&rt, &format!("{PRESETS_KEY}-about")),
        "Custom: what is ticked below, and nothing else"
    );
    assert!(text_of(&rt, WARNING_KEY).contains("to this limit"));
    assert_eq!(requests(&mut replies), []);

    press(&mut rt, CANCEL_KEY);
    settled(&mut rt);
    assert!(find(&rt, SAVE_KEY).is_none());
    assert_eq!(requests(&mut replies), []);

    // Open again, it is over what the Peer holds.
    press(&mut rt, &edit);
    settled(&mut rt);
    press(&mut rt, &capability_key(PeerCapability::AgentsRemote));
    pick(&mut rt, CEILINGS_KEY, "Routine");
    assert_eq!(
        text_of(&rt, WARNING_KEY),
        "Saving stops and deletes this peer's delegated work. Top-level sessions stay."
    );
    press(&mut rt, SAVE_KEY);
    assert!(requests(&mut replies).is_empty());
    assert_eq!(focused(&rt).as_deref(), Some(CANCEL_KEY));
    press(&mut rt, SAVE_KEY);
    let asked_for = requests(&mut replies);
    let [
        PeersRequest::Update {
            request_id,
            peer_id,
            request,
        },
    ] = &asked_for[..]
    else {
        panic!("one request saves it: {asked_for:?}");
    };
    assert_eq!(*peer_id, laptop().id);
    assert_eq!(
        *request,
        UpdatePeerRequest {
            grant: StatedGrant {
                capabilities: None,
                posture_ceiling: Some(PostureCeiling::Routine),
            },
            add_capabilities: Vec::new(),
            expected_revision: Some(0),
            remove_capabilities: vec![PeerCapability::AgentsRemote],
        }
    );

    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Updated {
            request_id: *request_id,
            result: Err(refusal("The peers could not be stored.")),
        }),
    );
    settled(&mut rt);
    assert_eq!(text_of(&rt, REFUSAL_KEY), "The peers could not be stored.");
    in_view(&rt, SAVE_KEY);
    press(&mut rt, SAVE_KEY);
    assert_eq!(focused(&rt).as_deref(), Some(CANCEL_KEY));
    press(&mut rt, SAVE_KEY);
    let again = requests(&mut replies);
    let [PeersRequest::Update { request_id, .. }] = &again[..] else {
        panic!("it is asked again: {again:?}");
    };
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Updated {
            request_id: *request_id,
            result: Ok(()),
        }),
    );
    settled(&mut rt);
    assert!(find(&rt, SAVE_KEY).is_none(), "done, the editor shuts");
}

#[test]
fn saving_waits_until_something_is_changed() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[phone()]);
    rt.update(|window, _| window.settings.preview_scroll_bottom = false);
    settled(&mut rt);
    press(&mut rt, &part_key(&phone().id, "edit"));
    settled(&mut rt);
    in_view(&rt, SAVE_KEY);
    let disabled = |rt: &mut Runtime<Window>| {
        let tree = rt.accessibility_json();
        a11y_states(a11y_node(&tree, SAVE_KEY).unwrap()).contains(&"disabled")
    };
    assert!(disabled(&mut rt));
    pick(&mut rt, PRESETS_KEY, "Observe");
    assert!(!disabled(&mut rt));
    pick(&mut rt, PRESETS_KEY, "Operate");
    assert!(disabled(&mut rt));
    press(&mut rt, SAVE_KEY);
    assert_eq!(requests(&mut replies), []);
}

#[test]
fn esc_lets_go_of_an_edit_before_it_shuts_the_sheet() {
    let (Opened { mut rt, .. }, _) = on_paired_peers(&[laptop()]);
    press(&mut rt, &part_key(&laptop().id, "edit"));
    settled(&mut rt);
    esc(&mut rt);
    assert!(rt.state.settings.peers.edit().is_none());
    assert!(rt.state.settings.is_open());
    esc(&mut rt);
    assert!(!rt.state.settings.is_open());
}

#[test]
fn an_edit_shuts_as_its_peer_goes() {
    let (Opened { mut rt, .. }, _) = on_paired_peers(&[laptop(), phone()]);
    press(&mut rt, &part_key(&laptop().id, "edit"));
    settled(&mut rt);
    tell(&mut rt, &[phone()]);
    assert!(rt.state.settings.peers.edit().is_none());
    assert!(find(&rt, SAVE_KEY).is_none());
    let next = part_key(&phone().fingerprint, "manage");
    assert_eq!(focused(&rt).as_deref(), Some(next.as_str()));
    tell(&mut rt, &[]);
    assert_eq!(focused(&rt).as_deref(), Some(SECTION_KEY));
}

#[test]
fn removing_a_peer_asks_first_with_the_keys_on_cancel() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop(), phone()]);
    let remove = part_key(&laptop().id, "remove");
    press(&mut rt, &remove);
    settled(&mut rt);
    assert_eq!(text_of(&rt, removal::PROMPT_KEY), "Remove “laptop”?");
    let effects = text_of(&rt, removal::EFFECTS_KEY);
    assert!(effects.starts_with("laptop · ab12cd34 loses access to Desk."));
    assert!(effects.contains("connection is cut") && effects.contains("agents"));
    assert_eq!(focused(&rt).as_deref(), Some(removal::CANCEL_KEY));
    assert!(rect(&rt, removal::CANCEL_KEY).x < rect(&rt, removal::CONFIRM_KEY).x);

    // Return presses what the keys are on.
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settled(&mut rt);
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    assert_eq!(requests(&mut replies), []);

    press(&mut rt, &remove);
    settled(&mut rt);
    press(&mut rt, removal::CONFIRM_KEY);
    let asked_for = requests(&mut replies);
    let [
        PeersRequest::Remove {
            paired_at: _,
            request_id,
            peer_id,
        },
    ] = &asked_for[..]
    else {
        panic!("the one peer is removed: {asked_for:?}");
    };
    assert_eq!(*peer_id, laptop().id);
    esc(&mut rt);
    assert!(
        find(&rt, removal::DIALOG_KEY).is_some(),
        "it stands while the server works on it"
    );
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Removed {
            request_id: *request_id,
            result: Err(refusal("The peers could not be stored.")),
        }),
    );
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, removal::ERROR_KEY),
        "The peers could not be stored."
    );
    // Another hand removes it meanwhile: there is nothing left to ask about.
    tell(&mut rt, &[phone()]);
    assert_eq!(focused(&rt), Some(part_key(&phone().fingerprint, "manage")));
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    assert!(rt.state.settings.is_open());
}

#[test]
fn removing_every_peer_says_how_many_and_that_invites_go_too() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop(), phone()]);
    press(&mut rt, REMOVE_ALL_KEY);
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, removal::PROMPT_KEY),
        "Remove all 2 peers of this server?"
    );
    let effects = text_of(&rt, removal::EFFECTS_KEY);
    assert!(
        effects.starts_with("All inbound access to Desk ends. Outbound pairings stay in place.")
    );
    assert!(effects.contains("invite"));
    assert_eq!(text_of(&rt, removal::CONFIRM_KEY), "Remove all");
    assert_eq!(focused(&rt).as_deref(), Some(removal::CANCEL_KEY));
    press(&mut rt, removal::CONFIRM_KEY);
    let asked_for = requests(&mut replies);
    let [PeersRequest::RemoveEvery { request_id, .. }] = &asked_for[..] else {
        panic!("every peer is removed at once: {asked_for:?}");
    };
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Removed {
            request_id: *request_id,
            result: Ok(()),
        }),
    );
    tell(&mut rt, &[]);
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    assert!(find(&rt, EMPTY_KEY).is_some());
}

/// The section stands beneath Remote access's rows alone, and in no other group.
#[test]
fn paired_peers_stand_under_remote_access_rows_alone() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-remote-access");
    let relays = element(&rt, "settings-row-serving.relays").rect;
    assert!(rect(&rt, SECTION_KEY).y >= relays[1] + relays[3]);
    crate::testing::pose(&mut rt, "settings");
    assert!(find(&rt, SECTION_KEY).is_none());
}

#[test]
fn incoming_details_copy_passive_history_without_opening_map() {
    use shaman_protocol::{
        BackupEvidence, BackupPathObservation, ConnectionDirection, ConnectionWorkState,
        ConnectivityTransitionKind, IncomingPeerHistorySnapshot, LiveConnectionRecord,
        LocalConnectivitySnapshot, PathInstance, RedactedHistoryEntry, RemoteConnectivitySnapshot,
        RemoteDiagnosticReason, ServingPathKind,
    };
    let peer = laptop();
    let id = peer.id.clone();
    let (opened, _replies) = on_paired_peers(&[peer]);
    let mut rt = opened.rt;
    let copied = opened.recorded.copied;
    let event = RedactedHistoryEntry {
        transition: ConnectivityTransitionKind::UdpSuppressed,
        reason: RemoteDiagnosticReason::UdpDidNotAnswer,
        connection_id: Some("secret-connection".into()),
        ..Default::default()
    };
    let expected =
        RemoteConnectivitySnapshot::format_redacted_history_copy(std::slice::from_ref(&event));
    let snapshot = LocalConnectivitySnapshot {
        revision: 10,
        incoming_history: vec![IncomingPeerHistorySnapshot {
            peer_id: id.clone(),
            history: vec![event],
        }],
        connections: vec![LiveConnectionRecord {
            connection_id: "secret-connection".into(),
            correlation_id: None,
            direction: ConnectionDirection::Incoming,
            peer_fingerprint: id.clone(),
            remote_alias: None,
            peer_id: Some(id.clone()),
            primary: Some(PathInstance::new("p", ServingPathKind::RelayQuic)),
            backups: vec![BackupPathObservation::ready(
                "b",
                ServingPathKind::DirectTcp,
            )],
            backup_evidence: BackupEvidence::Complete,
            work_state: ConnectionWorkState::Idle,
            subscriptions: vec![],
            missing_evidence: vec![],
        }],
        ..Default::default()
    };
    assert!(!expected.contains("secret-connection"));
    assert!(!expected.contains(&id));
    rt.update(|w, _| {
        assert!(!w.network_map_open());
        w.land_passive_local_snapshot_fallback(snapshot);
    });
    settled(&mut rt);
    press(&mut rt, &part_key(&id, "details"));
    settled(&mut rt);
    let details = text_of(&rt, &part_key(&id, "connections"));
    for label in ["Relay · QUIC", "Backup ready", "UDP didn't answer"] {
        assert!(details.contains(label), "{details}");
    }
    let copy = part_key(&id, "copy-history");
    crate::settings::tests::scroll_list_to(&mut rt, &copy);
    settled(&mut rt);
    press(&mut rt, &copy);
    assert_eq!(copied.borrow().last(), Some(&expected));
}

#[test]
fn peer_details_reveal_full_fingerprint_and_attributed_storage_claim_without_list_warnings() {
    use shaman_protocol::{IdentityAlgorithmTag, IdentityStrategyTag, SavedIdentityDetails};

    let full_fp = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
    let mut hw_peer = laptop();
    hw_peer.fingerprint = full_fp.to_owned();
    hw_peer.identity = Some(SavedIdentityDetails {
        strategy: IdentityStrategyTag::Hardware,
        algorithm: IdentityAlgorithmTag::MlDsa87,
        unknown_attempt: false,
    });

    let mut unknown_peer = phone();
    unknown_peer.identity = Some(SavedIdentityDetails {
        strategy: IdentityStrategyTag::Unknown,
        algorithm: IdentityAlgorithmTag::Unknown,
        unknown_attempt: false,
    });

    let mut preserved_peer = fixtures::peer("studio", "11223344", PeerGrantPreset::Operate.grant());
    preserved_peer.identity = Some(SavedIdentityDetails {
        strategy: IdentityStrategyTag::Hardware,
        algorithm: IdentityAlgorithmTag::MlDsa87,
        unknown_attempt: true,
    });

    let (Opened { mut rt, .. }, _replies) = on_paired_peers(&[
        hw_peer.clone(),
        unknown_peer.clone(),
        preserved_peer.clone(),
    ]);

    // Ordinary list row has abbreviated fingerprint only — no expanded panel, no storage claim or warning.
    assert!(find(&rt, &part_key(&hw_peer.id, "details-panel")).is_none());
    assert!(find(&rt, &part_key(&hw_peer.id, "identity-claim")).is_none());
    assert_eq!(
        text_of(&rt, &part_key(&hw_peer.id, "fingerprint-text")),
        "a1b2c3d4"
    );

    // Expanding Details reveals full 64-hex fingerprint, copy button, algorithm, and attributed claim.
    press(&mut rt, &part_key(&hw_peer.id, "details"));
    settled(&mut rt);
    assert!(find(&rt, &part_key(&hw_peer.id, "details-panel")).is_some());
    assert_eq!(
        text_of(&rt, &part_key(&hw_peer.id, "full-fingerprint")),
        full_fp
    );
    assert!(find(&rt, &part_key(&hw_peer.id, "copy-full")).is_some());
    assert_eq!(
        text_of(&rt, &part_key(&hw_peer.id, "identity-algorithm")),
        "Algorithm: ML-DSA-87"
    );
    assert_eq!(
        text_of(&rt, &part_key(&hw_peer.id, "identity-claim")),
        "This machine reports keeping its key in hardware."
    );

    // Copying full fingerprint marks the peer as copied.
    press(&mut rt, &part_key(&hw_peer.id, "copy-full"));
    settled(&mut rt);
    assert_eq!(text_of(&rt, &part_key(&hw_peer.id, "copy-full")), "Copied");

    // Expanding Details on an unknown saved identity shows the exact update message and omits algorithm.
    press(&mut rt, &part_key(&unknown_peer.id, "details"));
    settled(&mut rt);
    assert!(find(&rt, &part_key(&unknown_peer.id, "identity-algorithm")).is_none());
    assert_eq!(
        text_of(&rt, &part_key(&unknown_peer.id, "identity-claim")),
        "Update Shaman on this machine to recognise this identity."
    );

    // Expanding Details on a peer after an unsupported proof attempt preserves and labels the saved pairing.
    crate::settings::tests::scroll_list_to(&mut rt, &part_key(&preserved_peer.id, "details"));
    settled(&mut rt);
    press(&mut rt, &part_key(&preserved_peer.id, "details"));
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, &part_key(&preserved_peer.id, "identity-claim")),
        "Saved pairing: ML-DSA-87 · This machine reports keeping its key in hardware."
    );
    assert_eq!(
        text_of(
            &rt,
            &part_key(&preserved_peer.id, "identity-unknown-attempt")
        ),
        "Update Shaman on this machine to recognise this identity."
    );
}

#[test]
fn network_read_access_shows_effective_rights_requires_review_and_never_resumes_paused_peers() {
    let upgraded_full = fixtures::peer(
        "studio",
        "aa11bb22",
        PeerGrantPreset::Full.unreviewed_grant(),
    );
    let paused = fixtures::peer(
        "tablet",
        "cc33dd44",
        PeerGrant::new([], PostureCeiling::Ask),
    );
    let reader = phone(); // Operate includes network:read

    let (Opened { mut rt, .. }, mut replies) =
        on_paired_peers(&[reader.clone(), upgraded_full.clone(), paused.clone()]);

    // Each incoming peer shows its effective network read right and separate disclosure state.
    assert_eq!(
        text_of(&rt, &part_key(&reader.id, "network-read")),
        "Network read: allowed"
    );
    assert_eq!(
        text_of(&rt, &part_key(&reader.id, "sharing-local")),
        "Local sharing: off"
    );
    assert_eq!(
        text_of(&rt, &part_key(&reader.id, "sharing-status")),
        "Connection sharing: Private on this machine"
    );
    assert_eq!(text_of(&rt, &part_key(&upgraded_full.id, "access")), "Full");
    assert_eq!(
        text_of(&rt, &part_key(&upgraded_full.id, "network-read")),
        "Network read: off"
    );
    assert_eq!(
        text_of(&rt, &part_key(&paused.id, "network-read")),
        "Network read: paused"
    );

    // Expanding network:read via Full preset on an upgraded Full peer requires deliberate review.
    press(&mut rt, &part_key(&upgraded_full.id, "edit"));
    settled(&mut rt);
    assert!(find(&rt, NETWORK_REVIEW_KEY).is_none());

    pick(&mut rt, PRESETS_KEY, "Full");
    assert!(find(&rt, NETWORK_REVIEW_KEY).is_some());
    let tree = rt.accessibility_json();
    assert!(
        a11y_states(a11y_node(&tree, SAVE_KEY).unwrap()).contains(&"disabled"),
        "Save must stay disabled until network:read expansion is reviewed"
    );
    press(&mut rt, SAVE_KEY);
    settled(&mut rt);
    assert_eq!(requests(&mut replies), []);

    // Confirming the review enables Save and sends the explicit network:read addition.
    press(&mut rt, NETWORK_REVIEW_CONFIRM_KEY);
    settled(&mut rt);
    press(&mut rt, SAVE_KEY);
    let asked_for = requests(&mut replies);
    let [
        PeersRequest::Update {
            request_id,
            peer_id,
            request,
        },
    ] = &asked_for[..]
    else {
        panic!("expected one Update request after review confirmation: {asked_for:?}");
    };
    assert_eq!(*peer_id, upgraded_full.id);
    assert!(
        request
            .add_capabilities
            .contains(&PeerCapability::NetworkRead)
    );
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Updated {
            request_id: *request_id,
            result: Ok(()),
        }),
    );
    settled(&mut rt);

    // Withdrawing network:read requires no confirmation.
    let reader_edit = part_key(&reader.id, "edit");
    rt.update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, reader_edit));
    settled(&mut rt);
    press(&mut rt, &part_key(&reader.id, "edit"));
    settled(&mut rt);
    press(&mut rt, &capability_key(PeerCapability::NetworkRead));
    settled(&mut rt);
    assert!(find(&rt, NETWORK_REVIEW_KEY).is_none());
    press(&mut rt, SAVE_KEY);
    let withdrew = requests(&mut replies);
    let [
        PeersRequest::Update {
            request_id,
            request,
            ..
        },
    ] = &withdrew[..]
    else {
        panic!("expected withdrawal request without review confirmation: {withdrew:?}");
    };
    assert_eq!(
        request.remove_capabilities,
        vec![PeerCapability::NetworkRead]
    );
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Updated {
            request_id: *request_id,
            result: Ok(()),
        }),
    );
    settled(&mut rt);

    // Editing a paused peer disables Read network observations so it can never resume it.
    press(&mut rt, &part_key(&paused.id, "edit"));
    settled(&mut rt);
    let tree = rt.accessibility_json();
    assert!(
        a11y_states(a11y_node(&tree, &capability_key(PeerCapability::NetworkRead)).unwrap())
            .contains(&"disabled"),
        "Read network observations must be disabled for a paused peer"
    );
    press(&mut rt, &capability_key(PeerCapability::NetworkRead));
    settled(&mut rt);
    assert!(find(&rt, NETWORK_REVIEW_KEY).is_none());
    assert_eq!(requests(&mut replies), []);
}

#[test]
fn paired_remotes_show_received_network_read_grant_separate_from_disclosure() {
    use crate::settings::serving::remote_part_key;
    use shaman_protocol::{Remote, RemoteStatus};

    let make_remote = |name: &str, grant: Option<PeerGrant>| Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: "1234567890abcdef".repeat(4),
        ways: Vec::new(),
        status: RemoteStatus::Available,
        icon: None,
        capabilities: grant.as_ref().map(|g| g.capabilities().to_vec()),
        posture_ceiling: grant.as_ref().map(PeerGrant::posture_ceiling),
        identity: None,
        network_sharing: Default::default(),
    };

    let granted = make_remote("studio", Some(PeerGrantPreset::Operate.grant()));
    let not_granted = make_remote("mini", Some(PeerGrantPreset::Full.unreviewed_grant()));
    let paused = make_remote("nas", Some(PeerGrant::new([], PostureCeiling::Ask)));

    let (Opened { mut rt, .. }, _) = on_paired_peers(&[]);
    rt.update(|w, _| {
        w.settings.peers.manage("1234567890abcdef".repeat(4));
    });
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![granted, not_granted, paused])),
    );
    settled(&mut rt);

    assert_eq!(
        text_of(&rt, &remote_part_key("studio", "network-read")),
        "Network read: granted"
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("studio", "sharing-local")),
        "Local sharing: off"
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("studio", "sharing-status")),
        "Connection sharing: Private on this machine"
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("mini", "network-read")),
        "Network read: not granted"
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("nas", "network-read")),
        "Network read: paused"
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("nas", "sharing-status")),
        "Connection sharing: Paused"
    );
}

#[test]
fn directed_pairing_sharing_review_names_local_readers_and_withdraws_immediately() {
    use crate::settings::serving::remote_part_key;
    use shaman_protocol::{NetworkSharingState, Remote, RemoteStatus};

    // Locally known authorised reader ("MacBook") vs non-reader ("Observer")
    // vs paused peer ("Paused").
    let mut reader = fixtures::peer("MacBook", "reader-id", PeerGrantPreset::Operate.grant());
    let observer = fixtures::peer("Observer", "observer-id", PeerGrantPreset::Observe.grant());
    let paused = fixtures::peer(
        "Paused",
        "paused-id",
        PeerGrant::new([], PostureCeiling::Routine),
    );

    // Outgoing remote ("Studio") with confirmed sharing -> then pending offline withdrawal.
    let mut studio = Remote {
        edit_revision: Default::default(),
        name: "Studio".to_owned(),
        fingerprint: "1234567890abcdef".repeat(4),
        ways: Vec::new(),
        status: RemoteStatus::Available,
        icon: None,
        capabilities: Some(PeerGrantPreset::Operate.grant().capabilities().to_vec()),
        posture_ceiling: Some(PostureCeiling::Routine),
        identity: None,
        network_sharing: NetworkSharingState::default(),
    };

    let (Opened { mut rt, .. }, mut replies) =
        on_paired_peers(&[reader.clone(), observer.clone(), paused.clone()]);
    rt.update(|w, _| {
        w.settings.peers.manage("1234567890abcdef".repeat(4));
    });
    land(&mut rt, server(ManagedEvent::Remotes(vec![studio.clone()])));
    settled(&mut rt);

    // 1. Expanding sharing on incoming peer ("Observer") opens review naming
    //    only locally known readers ("MacBook"), explains remote & future
    //    viewers, and disables submit until confirmed.
    press(&mut rt, &part_key(&observer.id, "sharing-toggle"));
    settled(&mut rt);
    assert!(find(&rt, &part_key(&observer.id, "sharing-review")).is_some());
    let readers_text = text_of(&rt, &part_key(&observer.id, "sharing-review-readers"));
    assert!(readers_text.contains("MacBook"), "{readers_text}");
    assert!(!readers_text.contains("Observer"), "{readers_text}");
    assert!(!readers_text.contains("Paused"), "{readers_text}");
    let explanation = text_of(&rt, &part_key(&observer.id, "sharing-review-explanation"));
    assert!(explanation.contains("Observer’s viewers"), "{explanation}");
    assert!(
        explanation.contains("future authorised viewers"),
        "{explanation}"
    );
    assert!(
        explanation.contains("does not fetch Observer’s reader list"),
        "{explanation}"
    );

    // Submit stays disabled until confirmed.
    press(&mut rt, &part_key(&observer.id, "sharing-review-enable"));
    settled(&mut rt);
    assert_eq!(requests(&mut replies), []);

    // Confirm and enable -> sends PeersRequest::SetNetworkSharing { share: true }.
    press(&mut rt, &part_key(&observer.id, "sharing-review-confirm"));
    settled(&mut rt);
    press(&mut rt, &part_key(&observer.id, "sharing-review-enable"));
    settled(&mut rt);
    let sent = requests(&mut replies);
    assert_eq!(sent.len(), 1);
    assert!(matches!(
        &sent[0],
        PeersRequest::SetNetworkSharing {
            peer_id,
            share: true,
            ..
        } if peer_id == &observer.id
    ));

    // 2. Withdrawing on an already-shared incoming peer ("MacBook") sends
    //    share: false immediately without any review panel.
    reader.network_sharing.set_local_share(true);
    reader.network_sharing.apply_remote_choice(true, 1);
    reader.network_sharing.apply_ack(1);
    land(
        &mut rt,
        server(ManagedEvent::Peers(vec![
            reader.clone(),
            observer.clone(),
            paused.clone(),
        ])),
    );
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, &part_key(&reader.id, "sharing-local")),
        "Local sharing: on"
    );
    assert_eq!(
        text_of(&rt, &part_key(&reader.id, "sharing-status")),
        "Connection sharing: Shared"
    );
    press(&mut rt, &part_key(&reader.id, "sharing-toggle"));
    settled(&mut rt);
    assert!(find(&rt, &part_key(&reader.id, "sharing-review")).is_none());
    let sent = requests(&mut replies);
    assert_eq!(sent.len(), 1);
    assert!(matches!(
        &sent[0],
        PeersRequest::SetNetworkSharing {
            peer_id,
            share: false,
            ..
        } if peer_id == &reader.id
    ));

    // 3. Outgoing remote ("Studio"): expansion review names local readers,
    //    and pending offline withdrawal renders the explicit warning.
    let studio_toggle = remote_part_key("Studio", "sharing-toggle");
    rt.update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, studio_toggle));
    settled(&mut rt);
    press(&mut rt, &remote_part_key("Studio", "sharing-toggle"));
    settled(&mut rt);
    assert!(find(&rt, &remote_part_key("Studio", "sharing-review")).is_some());
    assert!(text_of(&rt, &remote_part_key("Studio", "sharing-review-readers")).contains("MacBook"));
    press(
        &mut rt,
        &remote_part_key("Studio", "sharing-review-confirm"),
    );
    settled(&mut rt);
    press(&mut rt, &remote_part_key("Studio", "sharing-review-enable"));
    settled(&mut rt);
    let own_sent: Vec<_> = asked(&mut replies)
        .into_iter()
        .filter_map(|ask| match ask {
            crate::run::Ask::Own(own) => Some(own),
            _ => None,
        })
        .collect();
    assert!(own_sent.iter().any(|req| matches!(
        req,
        crate::run::own::OwnRequest::SetRemoteNetworkSharing {
            remote,
            share: true,
            ..
        } if remote == "Studio"
    )));

    // Pending offline withdrawal on outgoing remote shows warning immediately.
    studio.network_sharing.set_local_share(true);
    studio.network_sharing.apply_remote_choice(true, 1);
    studio.network_sharing.apply_ack(1);
    studio.network_sharing.set_local_share(false);
    land(&mut rt, server(ManagedEvent::Remotes(vec![studio])));
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, &remote_part_key("Studio", "sharing-local")),
        "Local sharing: off"
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("Studio", "sharing-status")),
        "Connection sharing: Private on this machine"
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("Studio", "sharing-warning")),
        "Studio may still share this pairing until it receives your change."
    );
}

#[test]
fn named_sharing_scenes_render_review_warning_unsupported_and_refusal() {
    use crate::testing::{Opening, pose};

    // 1. settings-peer-sharing-review poses the inline expansion review panel.
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "settings-peer-sharing-review");
    let first_id = rt.state.model.peers()[0].id.clone();
    assert!(find(&rt, &part_key(&first_id, "sharing-review")).is_some());
    assert!(
        text_of(&rt, &part_key(&first_id, "sharing-review-explanation"))
            .contains("future authorised viewers")
    );

    // 2. settings-peer-sharing-warning poses pending offline withdrawal warning
    //    and an older unsupported peer ("Update <name>" without "version"/"floor").
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "settings-peer-sharing-warning");
    let peers = rt.state.model.peers().to_vec();
    let first = &peers[0];
    let last = peers.last().unwrap();
    assert_eq!(
        text_of(&rt, &part_key(&first.id, "sharing-warning")),
        format!(
            "{} may still share this pairing until it receives your change.",
            first.name
        )
    );
    let unsupported_status = text_of(&rt, &part_key(&last.id, "sharing-status"));
    assert_eq!(
        unsupported_status,
        format!("Connection sharing: Update {}", last.name)
    );
    assert!(!unsupported_status.to_lowercase().contains("version"));
    assert!(!unsupported_status.to_lowercase().contains("floor"));

    // 3. settings-peer-sharing-refusal poses the refusal banner.
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "settings-peer-sharing-refusal");
    let first_id = rt.state.model.peers()[0].id.clone();
    assert_eq!(
        text_of(&rt, &part_key(&first_id, "sharing-refusal")),
        "Shaman's server isn't answering."
    );

    // 4. settings-peer-network-read-review poses granting network:read with the
    //    local preview of eligible shared relationships (excluding private ones).
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "settings-peer-network-read-review");
    assert!(find(&rt, NETWORK_REVIEW_KEY).is_some());
    let eligible = text_of(&rt, NETWORK_REVIEW_ELIGIBLE_KEY);
    assert!(
        eligible.contains("this machine \u{2192} studio"),
        "shared outgoing relationship must appear in local preview: {eligible}"
    );
    assert!(
        eligible.contains("Future shared relationships will appear too."),
        "local preview must note future shared relationships: {eligible}"
    );
    assert!(
        !eligible.contains("vault"),
        "private relationship must stay excluded from local preview: {eligible}"
    );
}

#[test]
fn disconnect_cancels_a_save_and_disables_mutations_until_the_next_snapshot() {
    use shaman_protocol::{ServerShutdown, ShutdownReason};
    for loss in [
        ManagedEvent::Recovering(shaman_client_model::events::RecoveryStatus {
            attempt: 1,
            retry_in: std::time::Duration::from_millis(1),
            unreachable: None,
        }),
        ManagedEvent::ServerShutdown(ServerShutdown {
            instance_id: uuid::Uuid::nil(),
            reason: ShutdownReason::Replacement,
        }),
    ] {
        let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop()]);
        let edit = part_key(&laptop().id, "edit");
        press(&mut rt, &edit);
        settled(&mut rt);
        press(&mut rt, &capability_key(PeerCapability::UsageRead));
        press(&mut rt, SAVE_KEY);
        assert_eq!(requests(&mut replies).len(), 1);
        land(&mut rt, server(loss));
        settled(&mut rt);
        assert!(!rt.state.model.access_reading().ready);
        assert!(find(&rt, SAVE_KEY).is_none());
        let tree = rt.accessibility_json();
        for key in [&*edit, &part_key(&laptop().id, "remove"), REMOVE_ALL_KEY] {
            assert!(
                a11y_states(a11y_node(&tree, key).unwrap()).contains(&"disabled"),
                "{key}"
            );
        }
        rt.update(|window, tx| {
            window.edit_peer(&laptop().id, tx);
            window.set_peer_network_sharing(&laptop().id, true);
            window.open_removal_of_every_peer(tx);
            window.confirm_peer_removal(tx);
        });
        assert!(requests(&mut replies).is_empty());
    }
}

#[test]
fn narrow_machine_row_manages_each_direction_without_contacting_the_remote() {
    for platform in crate::platform::Platform::ALL {
        let peer = laptop();
        let remote = fixtures::remote(
            "studio",
            &peer.fingerprint,
            shaman_protocol::RemoteStatus::Unavailable,
        );
        let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[]);
        rt.set_viewport((520., 750.), 2.);
        rt.update(|w, _| w.platform = platform);
        land(&mut rt, server(ManagedEvent::Remotes(vec![remote])));
        tell(&mut rt, std::slice::from_ref(&peer));
        let key = |part: &str| part_key(&peer.fingerprint, part);
        rt.update(|_, tx| {
            tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key("manage"))
        });
        settled(&mut rt);
        assert_eq!(text_of(&rt, COUNT_KEY), "1");
        let left = rect(&rt, &key("outbound"));
        let right = rect(&rt, &key("inbound"));
        assert!(left.w > 0. && left.right() <= right.x && right.right() <= 520.);
        assert!(text_of(&rt, &key("outbound")).contains("Unreachable"));
        assert!(text_of(&rt, &key("inbound")).contains("Connected"));
        let button = element(&rt, &key("manage"));
        assert_eq!(button.role, "button");
        assert_eq!(button.label.as_deref(), Some("Manage studio · ab12cd34"));
        let _ = asked(&mut replies);
        press(&mut rt, &key("manage"));
        settled(&mut rt);
        assert_eq!(text_of(&rt, &key("from-here")), "Outbound · Desk → studio");
        assert_eq!(text_of(&rt, &key("to-here")), "Inbound · laptop → Desk");
        assert!(find(&rt, &key("edit")).is_some());
        assert!(
            find(
                &rt,
                &crate::settings::serving::remote_part_key("studio", "check")
            )
            .is_some()
        );
        assert!(asked(&mut replies).is_empty());
        tell(&mut rt, &[]);
        assert_eq!(text_of(&rt, &key("inbound")), "Not paired");
        assert!(find(&rt, &key("edit")).is_none());
        assert!(find(&rt, &key("from-here")).is_some());
        assert_eq!(
            text_of(&rt, "access-serve.invite.phone-help"),
            "Show a QR code for your phone"
        );
        let again = key("pair-again");
        let button = element(&rt, &again);
        assert_eq!(button.role, "button");
        assert_eq!(
            button.label.as_deref(),
            Some("Pair again with studio · ab12cd34")
        );
        rt.use_clipboard(&rune::clipboard::memory());
        rt.update(|_, tx| {
            tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, again.clone())
        });
        settled(&mut rt);
        rt.update(|w, _| {
            w.settings.relay_input = rune::TextEdit::new("https://unfinished.example")
        });
        press(&mut rt, &again);
        settled(&mut rt);
        assert!(find(&rt, "invite-retry").is_none());
        press(&mut rt, "access-discard-confirm");
        settled(&mut rt);
        assert!(find(&rt, "invite-retry").is_some());
        rt.paste(crate::invite::example());
        settled(&mut rt);
        assert!(
            rt.state
                .model
                .retarget_warning()
                .unwrap()
                .contains(&peer.fingerprint)
        );
        esc(&mut rt);
        esc(&mut rt);
        settled(&mut rt);
        assert_eq!(focused(&rt), Some(again));
    }
}

fn open_machine(rt: &mut Runtime<Window>, pin: &str) {
    let manage = part_key(pin, "manage");
    rt.update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, manage.clone()));
    settled(rt);
    press(rt, &manage);
    settled(rt);
}

#[test]
fn narrow_namesakes_keep_separate_buttons_and_paused_grants_in_each_direction() {
    let (Opened { mut rt, .. }, _) = on_paired_peers(&[]);
    rt.set_viewport((520., 750.), 2.);
    let paused = PeerGrant::new([], PostureCeiling::Routine);
    let peer = Peer {
        connected: true,
        ..fixtures::peer("mini", "4b19d201", paused.clone())
    };
    let mut remote = fixtures::remote(
        "mini",
        &"e70a8102".repeat(8),
        shaman_protocol::RemoteStatus::Available,
    );
    remote.hear_grant(Some(paused));
    let remote_pin = remote.fingerprint.clone();
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote])));
    tell(&mut rt, std::slice::from_ref(&peer));
    assert_eq!(text_of(&rt, COUNT_KEY), "2");
    for (pin, short) in [(&peer.fingerprint, "4b19d201"), (&remote_pin, "e70a8102")] {
        assert_eq!(
            text_of(&rt, &part_key(pin, "machine-name")),
            format!("mini · {short}")
        );
        let manage = element(&rt, &part_key(pin, "manage"));
        assert_eq!(manage.role, "button");
        assert_eq!(manage.label, Some(format!("Manage mini · {short}")));
    }
    assert_eq!(
        text_of(&rt, &part_key(&peer.fingerprint, "outbound")),
        "Not paired"
    );
    assert_eq!(
        text_of(&rt, &part_key(&peer.fingerprint, "inbound")),
        "Paused · Connected"
    );
    assert_eq!(
        text_of(&rt, &part_key(&remote_pin, "outbound")),
        "Last known: Paused · Connected"
    );
    assert_eq!(
        text_of(&rt, &part_key(&remote_pin, "inbound")),
        "Not paired"
    );
    open_machine(&mut rt, &peer.fingerprint);
    assert_eq!(
        text_of(&rt, &part_key(&peer.fingerprint, "to-here")),
        "Inbound · mini → Desk"
    );
    assert!(find(&rt, &part_key(&peer.fingerprint, "from-here")).is_none());
    assert!(find(&rt, &part_key(&remote_pin, "from-here")).is_none());
    assert!(find(&rt, &part_key(&peer.id, "edit")).is_some());
}

fn click(rt: &mut Runtime<Window>, key: &str, label: &str) {
    let node = element(rt, key);
    assert_eq!(node.role, "button");
    assert_eq!(node.label.as_deref(), Some(label));
    press_offer(rt, key);
}
fn press_offer(rt: &mut Runtime<Window>, key: &str) {
    rt.update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key.to_owned()));
    settled(rt);
    press(rt, key);
    settled(rt);
}
#[test]
fn review_later_and_confirm_decline_on_each_platform() {
    for platform in crate::platform::Platform::ALL {
        let peer = laptop();
        let (Opened { mut rt, .. }, mut replies) = on_paired_peers(std::slice::from_ref(&peer));
        rt.update(|w, _| w.platform = platform);
        land(
            &mut rt,
            server(ManagedEvent::PairBack(standing_offer(&peer))),
        );
        settled(&mut rt);
        let open = part_key(&peer.fingerprint, "review-offer");
        click(&mut rt, &open, "Review offer");
        let name = element(&rt, "settings-peer-offer-name");
        assert_eq!(name.label.as_deref(), Some("Local name"));
        assert_eq!(name.role, "textbox");
        click(&mut rt, "settings-peer-offer-later", "Later");
        click(&mut rt, &open, "Review offer");
        click(&mut rt, "settings-peer-offer-decline", "Decline");
        assert!(
            !asked(&mut replies)
                .iter()
                .any(|a| matches!(a, Ask::Own(OwnRequest::AnswerOffer(..))))
        );
        assert_eq!(focused(&rt).as_deref(), Some("settings-peer-offer-disarm"));
        let message = text_of(&rt, "settings-peer-offer-effects");
        assert!(message.contains("laptop keeps its access") && message.contains("new invite"));
        esc(&mut rt);
        assert!(find(&rt, "settings-peer-offer-name").is_some());
        click(&mut rt, "settings-peer-offer-decline", "Decline");
        click(&mut rt, "settings-peer-offer-decline", "Confirm decline");
        assert!(asked(&mut replies).iter().any(|a| matches!(
            a,
            Ask::Own(OwnRequest::AnswerOffer(
                _,
                shaman_protocol::AnswerOfferRequest::Decline
            ))
        )));
    }
}
#[test]
fn uncertain_pairing_can_be_checked_without_accepting_again() {
    use shaman_protocol::{AnswerOfferRequest, OfferAcceptance, OfferHeldUp, RedemptionFailure};
    for platform in crate::platform::Platform::ALL {
        let peer = laptop();
        let (Opened { mut rt, .. }, mut replies) = on_paired_peers(std::slice::from_ref(&peer));
        rt.update(|w, _| w.platform = platform);
        let mut offers = standing_offer(&peer);
        offers.held[0].notice = false;
        offers.held[0].answer = Some(OfferAcceptance {
            name: "studio".into(),
            redeeming: false,
            network_sharing: None,
            held_up: Some(OfferHeldUp::RedemptionFailed {
                why: RedemptionFailure::OutcomeUnknown,
            }),
        });
        land(&mut rt, server(ManagedEvent::PairBack(offers)));
        settled(&mut rt);
        click(
            &mut rt,
            &part_key(&peer.fingerprint, "review-offer"),
            "Review offer",
        );
        click(&mut rt, "settings-peer-offer-check", "Check pairing");
        assert!(asked(&mut replies).iter().any(|a| matches!(
            a,
            Ask::Own(OwnRequest::AnswerOffer(_, AnswerOfferRequest::Check))
        )));
        land(&mut rt, server(ManagedEvent::PairBack(Default::default())));
        hand_own(&mut rt, OwnAnswer::OfferAnswered(uuid::Uuid::nil(), None));
        settled(&mut rt);
        assert!(element(&rt, &part_key(&peer.fingerprint, "manage")).focused);
    }
}

fn standing_offer(peer: &Peer) -> shaman_protocol::PairBackOffers {
    use shaman_protocol::{HeldOffer, PairBackOffers, SessionTimestamp};
    let mut offers = PairBackOffers::default();
    offers.held.push(HeldOffer {
        id: uuid::Uuid::nil(),
        peer: peer.name.clone(),
        fingerprint: peer.fingerprint.clone(),
        offered_name: "studio".into(),
        made_at: SessionTimestamp(NOW),
        notice: true,
        answer: None,
        proposed_network_read: None,
        peer_network_sharing: None,
        supports_network_sharing_review: false,
    });
    offers
}
#[test]
fn winning_notice_opens_review_and_acceptance_is_local() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    let peer = laptop();
    tell(&mut rt, std::slice::from_ref(&peer));
    let mut offers = standing_offer(&peer);
    let id = offers.held[0].id;
    land(&mut rt, server(ManagedEvent::PairBack(offers.clone())));
    settled(&mut rt);
    offers.held[0].notice = false;
    land(&mut rt, server(ManagedEvent::PairBack(offers)));
    hand_own(&mut rt, OwnAnswer::OfferClaim(id, true));
    settled(&mut rt);
    let action = element(&rt, "notice-strip-action");
    assert_eq!(action.role, "button");
    assert_eq!(action.label.as_deref(), Some("Review offer"));
    press(&mut rt, "notice-strip-action");
    settled(&mut rt);
    let accept = element(&rt, "settings-peer-offer-accept");
    assert_eq!(accept.role, "button");
    assert_eq!(accept.label.as_deref(), Some("Accept"));
    rt.update(|_, tx| {
        tx.scroll_into_view_in(
            crate::settings::SETTINGS_LIST_KEY,
            "settings-peer-offer-accept",
        )
    });
    settled(&mut rt);
    press(&mut rt, "settings-peer-offer-accept");
    assert!(asked(&mut replies).iter().any(|a| matches!(
        a, Ask::Own(OwnRequest::AnswerOffer(actual, shaman_protocol::AnswerOfferRequest::Accept { name, network_sharing: None }))
        if actual == &id && name == "studio"
    )));
}
#[test]
fn late_claim_does_not_interrupt_after_an_answer() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    let mut offers = standing_offer(&laptop());
    let id = offers.held[0].id;
    rt.update(|w, tx| w.land(tx, server(ManagedEvent::PairBack(offers.clone()))));
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|a| matches!(a, Ask::Own(OwnRequest::ClaimOffer(_))))
    );
    settled(&mut rt);
    assert_eq!(
        asked(&mut replies)
            .iter()
            .filter(|a| matches!(a, Ask::Own(OwnRequest::ClaimOffer(_))))
            .count(),
        1
    );
    offers.held[0].notice = false;
    offers.held[0].answer = Some(shaman_protocol::OfferAcceptance {
        redeeming: false,
        name: "studio".into(),
        held_up: None,
        network_sharing: None,
    });
    land(&mut rt, server(ManagedEvent::PairBack(offers)));
    hand_own(&mut rt, OwnAnswer::OfferClaim(id, true));
    assert!(!matches!(
        rt.state.notices.current().map(|n| &n.id),
        Some(crate::notice_strip::StripNoticeId::Offer(_))
    ));
}
#[test]
fn manage_tracks_a_held_offer_before_and_after_acceptance_without_claiming_it() {
    use shaman_protocol::{OfferAcceptance, PairBackOffers};
    let peer = laptop();
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(std::slice::from_ref(&peer));
    let mut offers = standing_offer(&peer);
    let key = |part: &str| part_key(&peer.fingerprint, part);
    let accepted = OfferAcceptance {
        redeeming: false,
        name: "studio".into(),
        held_up: None,
        network_sharing: None,
    };
    let paused = OfferAcceptance {
        redeeming: false,
        held_up: Some(shaman_protocol::OfferHeldUp::TermsChanged),
        ..accepted.clone()
    };
    for (answer, summary, guidance) in [
        (None, "Offer pending · no access", "Answer in Manage."),
        (
            Some(accepted),
            "Pairing back pending · no access",
            "Check progress in Manage.",
        ),
        (
            Some(paused),
            "Pairing back paused",
            "Permissions or ceiling changed. Use a fresh ordinary invite and review access. Cancel acceptance in Manage.",
        ),
        (None, "Offer pending · no access", "Answer in Manage."),
    ] {
        offers.held[0].notice = answer.is_none();
        offers.held[0].answer = answer;
        land(&mut rt, server(ManagedEvent::PairBack(offers.clone())));
        settled(&mut rt);
        assert_eq!(text_of(&rt, &key("outbound")), summary);
        assert_eq!(text_of(&rt, &key("from-here")), "Outbound · Desk → laptop");
        assert_eq!(
            text_of(&rt, &key("pending-outbound")),
            format!("{summary}. {guidance}")
        );
        assert_eq!(text_of(&rt, &key("inbound")), "Full · Connected");
        assert_eq!(rt.state.model.access_reading().offers, offers);
        // The landing can detach its session on a lifecycle event. Nothing
        // here should answer the offer or claim the terminal's notice.
        let asks = asked(&mut replies);
        assert!(
            asks.iter().all(|ask| matches!(
                ask,
                Ask::Runtime(shaman_client_runtime::RuntimeRequest::Detach)
            )),
            "{asks:?}"
        );
        if offers.held[0].is_paused() {
            let remove = part_key(&peer.id, "remove");
            rt.update(|_, tx| {
                tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, remove.clone());
            });
            settled(&mut rt);
            press(&mut rt, &remove);
            settled(&mut rt);
            assert!(text_of(&rt, removal::EFFECTS_KEY).contains("The offer to pair back ends."));
            press(&mut rt, removal::CANCEL_KEY);
            settled(&mut rt);
        }
    }
    land(
        &mut rt,
        server(ManagedEvent::PairBack(PairBackOffers::default())),
    );
    settled(&mut rt);
    assert!(find(&rt, &key("pending-outbound")).is_none());
    assert_eq!(text_of(&rt, &key("outbound")), "Not paired");
}

#[test]
fn manage_shows_a_made_offer_without_peer_controls() {
    use shaman_protocol::{MadeOffer, PairBackOffers, RemoteStatus, SessionTimestamp};
    for platform in crate::platform::Platform::ALL {
        let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[]);
        rt.update(|w, _| w.platform = platform);
        let pin = "a12bc123".repeat(8);
        let remote = fixtures::remote("studio", &pin, RemoteStatus::Unavailable);
        land(&mut rt, server(ManagedEvent::Remotes(vec![remote])));
        let mut offers = PairBackOffers::default();
        offers.made.push(MadeOffer {
            id: uuid::Uuid::nil(),
            remote: "studio".into(),
            made_at: SessionTimestamp(NOW),
            withdrawn: false,
            held_up: None,
            grant: None,
            network_sharing: None,
        });
        land(&mut rt, server(ManagedEvent::PairBack(offers.clone())));
        settled(&mut rt);
        let _ = asked(&mut replies);
        open_machine(&mut rt, &pin);
        let key = |part: &str| part_key(&pin, part);
        assert_eq!(text_of(&rt, &key("inbound")), "Offer sent · no access");
        assert_eq!(text_of(&rt, &key("to-here")), "Inbound · studio → Desk");
        assert_eq!(
            text_of(&rt, &key("pending-inbound")),
            "Offer sent · no access. Offered just now to let studio reach this machine; it stands until answered"
        );
        assert!(find(&rt, &key("edit")).is_none());
        assert!(find(&rt, &key("remove")).is_none());
        assert!(asked(&mut replies).is_empty());
        click(&mut rt, &key("withdraw"), "Withdraw offer");
        assert_eq!(
            text_of(&rt, &key("withdraw-effects")),
            shaman_client_model::access::withdraw_effects("studio")
        );
        assert!(element(&rt, &key("withdraw-cancel")).focused);
        click(&mut rt, &key("withdraw-cancel"), "Cancel");
        assert!(asked(&mut replies).is_empty());
        click(&mut rt, &key("withdraw"), "Withdraw offer");
        offers.made[0].withdrawn = true;
        land(&mut rt, server(ManagedEvent::PairBack(offers.clone())));
        settled(&mut rt);
        assert!(rt.state.settings.peers.withdrawing.is_none());
        assert!(
            text_of(&rt, &key("pending-inbound"))
                .contains("studio hears when this machine next connects there")
        );
        offers.made[0].withdrawn = false;
        offers.made[0].held_up = Some(shaman_protocol::OfferHeldUp::ServingOff);
        land(&mut rt, server(ManagedEvent::PairBack(offers)));
        settled(&mut rt);
        assert!(text_of(&rt, &key("pending-inbound")).contains("not serving"));
        click(&mut rt, &key("withdraw"), "Withdraw offer");
        click(&mut rt, &key("withdraw-confirm"), "Confirm withdrawal");
        assert!(
            asked(&mut replies)
                .iter()
                .any(|a| matches!(a, Ask::Own(OwnRequest::WithdrawOffer(id)) if id.is_nil()))
        );
    }
}

#[test]
fn another_peer_cannot_replace_an_unsaved_grant() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop(), phone()]);
    press(&mut rt, &part_key(&laptop().id, "edit"));
    settled(&mut rt);
    press(&mut rt, &capability_key(PeerCapability::UsageRead));
    let draft = rt.state.settings.peers.edit().unwrap().draft().grant();
    rt.update(|w, tx| w.edit_peer(&phone().id, tx));
    settled(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some("access-discard-cancel"));
    esc(&mut rt);
    let edit = rt.state.settings.peers.edit().unwrap();
    assert_eq!(edit.peer_id(), laptop().id);
    assert_eq!(edit.draft().grant(), draft);
    rt.update(|w, tx| w.edit_peer(&phone().id, tx));
    settled(&mut rt);
    press(&mut rt, "access-discard-confirm");
    settled(&mut rt);
    assert_eq!(
        rt.state.settings.peers.edit().unwrap().peer_id(),
        phone().id
    );
    assert!(requests(&mut replies).is_empty());
    rt.update(|w, tx| w.close_settings(tx));
    assert!(rt.state.settings.peers.edit().is_none());
}

#[test]
fn escape_returns_from_details_to_the_machine_then_to_the_list() {
    let (Opened { mut rt, .. }, _) = on_paired_peers(&[]);
    tell(&mut rt, &[laptop()]);
    open_machine(&mut rt, &laptop().fingerprint);
    let details = part_key(&laptop().id, "details");
    rt.update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, details.clone()));
    settled(&mut rt);
    press(&mut rt, &details);
    settled(&mut rt);
    assert!(find(&rt, &part_key(&laptop().id, "details-panel")).is_some());
    esc(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some(details.as_str()));
    esc(&mut rt);
    assert!(rt.state.settings.is_open());
    assert_eq!(
        focused(&rt),
        Some(part_key(&laptop().fingerprint, "manage"))
    );
    esc(&mut rt);
    assert!(!rt.state.settings.is_open());
}

#[test]
fn peers_starts_on_inbound_details_and_manage_starts_on_the_machine() {
    use shaman_client_model::commands::SemanticCommandId;
    let (Opened { mut rt, .. }, _replies) = on_paired_peers(&[laptop()]);
    for (command, expected) in [
        (
            SemanticCommandId::PeersOpen,
            part_key(&laptop().id, "details"),
        ),
        (
            SemanticCommandId::RemoteAccessOpen,
            part_key(&laptop().fingerprint, "manage"),
        ),
    ] {
        esc(&mut rt);
        rt.update(|w, _| assert!(w.open_palette()));
        settled(&mut rt);
        for ch in shaman_client_model::commands::descriptor(command)
            .title
            .chars()
        {
            rt.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Mods::default(),
            });
            rt.frame(0.0);
        }
        settled(&mut rt);
        press(&mut rt, &crate::palette::palette_row_key(command));
        settled(&mut rt);
        assert_eq!(focused(&rt), Some(expected.clone()));
        in_view(&rt, &expected);
    }
    esc(&mut rt);
    rt.update(|w, tx| w.execute_slash_command(SemanticCommandId::PeersOpen, None, tx));
    settled(&mut rt);
    assert_eq!(focused(&rt), Some(part_key(&laptop().id, "details")));
}

#[test]
fn switching_remote_workflows_asks_before_discarding_and_cancel_keeps_input() {
    for destination in ["group", "map", "wsl", "pair", "computer", "phone"] {
        let (Opened { mut rt, .. }, _replies) = on_paired_peers(&[laptop()]);
        rt.update(|w, _| {
            w.platform = crate::platform::Platform::Windows;
            w.settings.relay_input = rune::TextEdit::new("https://unfinished.example");
        });
        let switch = |rt: &mut Runtime<Window>| {
            rt.update(|w, tx| match destination {
                "group" => w.show_settings_group(SettingGroup::General, true, tx),
                "map" => w.open_network_map_for_peer(&laptop().id, tx),
                "pair" => w.pair_with_machine(tx),
                "computer" | "phone" => {
                    assert!(w.run_command(
                        if destination == "computer" {
                            SemanticCommandId::InviteComputer
                        } else {
                            SemanticCommandId::ServeInvitePhone
                        },
                        tx
                    ));
                }
                _ => {
                    assert!(w.open_wsl_dialog(tx));
                }
            });
            settled(rt);
            assert_eq!(focused(rt).as_deref(), Some("access-discard-cancel"));
        };
        switch(&mut rt);
        press(&mut rt, "access-discard-cancel");
        settled(&mut rt);
        assert_eq!(rt.state.settings.group, SettingGroup::RemoteAccess);
        assert_eq!(
            rt.state.settings.relay_input.text,
            "https://unfinished.example"
        );
        switch(&mut rt);
        press(&mut rt, "access-discard-confirm");
        settled(&mut rt);
        assert!(rt.state.settings.relay_input.text.is_empty());
        match destination {
            "group" => assert_eq!(rt.state.settings.group, SettingGroup::General),
            "map" => assert!(rt.state.network_map_open()),
            "pair" => assert!(find(&rt, "invite-retry").is_some()),
            "computer" | "phone" => assert_eq!(rt.state.settings.group, SettingGroup::RemoteAccess),
            _ => assert!(rt.state.model.wsl().is_open()),
        }
    }
}

#[test]
fn vanished_outbound_control_returns_to_the_nearest_machine() {
    let (Opened { mut rt, .. }, _replies) = on_paired_peers(&[laptop()]);
    let remote = fixtures::remote(
        "studio",
        &"dd".repeat(32),
        shaman_protocol::RemoteStatus::Unavailable,
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote.clone()])));
    settled(&mut rt);
    open_machine(&mut rt, &remote.fingerprint);
    let key = crate::settings::serving::remote_part_key("studio", "details-toggle");
    rt.update(|_, tx| tx.focus_when_shown(key.clone(), true));
    settled(&mut rt);
    assert_eq!(focused(&rt), Some(key));
    land(&mut rt, server(ManagedEvent::Remotes(vec![])));
    settled(&mut rt);
    assert_eq!(
        focused(&rt),
        Some(part_key(&laptop().fingerprint, "manage"))
    );
}

#[test]
fn resume_and_destructive_confirmation_are_reviewable() {
    let mut rt = opened().rt;
    crate::testing::pose(&mut rt, "settings-peer-resume");
    assert!(text_of(&rt, CHANGES_KEY).contains("Review saved access"));
    let mut rt = opened().rt;
    crate::testing::pose(&mut rt, "settings-peer-confirm");
    assert!(text_of(&rt, WARNING_KEY).contains("deletes"));
    assert!(rt.state.settings.peers.edit().unwrap().confirming());
}

#[test]
fn a_conflict_preserves_the_edit_and_resets_confirmation_to_cancel() {
    let mut peer = laptop();
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(std::slice::from_ref(&peer));
    press(&mut rt, &part_key(&peer.id, "edit"));
    settled(&mut rt);
    press(&mut rt, &capability_key(PeerCapability::AgentsRemote));
    press(&mut rt, SAVE_KEY);
    assert_eq!(focused(&rt).as_deref(), Some(CANCEL_KEY));
    peer.grant_revision += 1;
    peer.grant = PeerGrant::new(PeerCapability::ALL, PostureCeiling::Routine).into();
    tell(&mut rt, &[peer]);
    let edit = rt.state.settings.peers.edit().unwrap();
    assert!(!edit.confirming());
    assert!(!edit.draft().allows(PeerCapability::AgentsRemote));
    assert!(text_of(&rt, REFUSAL_KEY).contains("Routine"));
    press(&mut rt, SAVE_KEY);
    assert_eq!(focused(&rt).as_deref(), Some(CANCEL_KEY));
    assert!(requests(&mut replies).is_empty());
    press(&mut rt, SAVE_KEY);
    assert!(
        matches!(requests(&mut replies).as_slice(), [PeersRequest::Update { request, .. }] if request.expected_revision == Some(1))
    );
}

#[test]
fn paused_without_saved_terms_requires_a_choice() {
    let peer = fixtures::peer(
        "paused",
        "efbc5678",
        PeerGrant::new([], PostureCeiling::Ask),
    );
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(std::slice::from_ref(&peer));
    press(&mut rt, &part_key(&peer.id, "edit"));
    settled(&mut rt);
    assert!(text_of(&rt, CHANGES_KEY).contains("Choose permissions"));
    press(&mut rt, SAVE_KEY);
    assert!(requests(&mut replies).is_empty());
    pick(&mut rt, PRESETS_KEY, "Observe");
    press(&mut rt, SAVE_KEY);
    assert!(
        matches!(requests(&mut replies).as_slice(), [PeersRequest::Update { request, .. }] if request.add_capabilities == [PeerCapability::SessionsRead])
    );
}

#[test]
fn removal_scenes_name_the_reviewed_direction_and_invite() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-remote-removal");
    settled(&mut rt);
    let effects = text_of(&rt, removal::EFFECTS_KEY);
    assert!(
        effects.contains("loses access to studio") && effects.contains("keeps access"),
        "{effects}"
    );
    assert!(!effects.contains("supervising"));
    crate::testing::pose(&mut rt, "settings-wsl-removal");
    settled(&mut rt);
    let effects = text_of(&rt, removal::EFFECTS_KEY);
    for detail in [
        "studio",
        "supervising Ubuntu",
        "without waking",
        "reverse pairing",
    ] {
        assert!(effects.contains(detail), "{effects}");
    }
    crate::testing::pose(&mut rt, "settings-end-invite");
    settled(&mut rt);
    assert_eq!(text_of(&rt, removal::PROMPT_KEY), "End invite?");
    crate::testing::pose(&mut rt, "settings-pending-removal");
    settled(&mut rt);
    assert!(text_of(&rt, removal::PROMPT_KEY).contains("no peers paired"));
    assert!(text_of(&rt, removal::EFFECTS_KEY).contains("standing invite ends"));
}

#[test]
fn remote_removal_starts_on_cancel_and_rejects_a_reused_name() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop()]);
    let remote = fixtures::remote(
        "studio",
        &laptop().fingerprint,
        shaman_protocol::RemoteStatus::Unavailable,
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote.clone()])));
    settled(&mut rt);
    let _ = asked(&mut replies);
    let key = super::super::serving::remote_part_key("studio", "remove");
    rt.update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key.clone()));
    settled(&mut rt);
    press(&mut rt, &key);
    settled(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some(removal::CANCEL_KEY));
    press(&mut rt, removal::CANCEL_KEY);
    settled(&mut rt);
    assert!(requests(&mut replies).is_empty());
    press(&mut rt, &key);
    settled(&mut rt);
    let replacement = fixtures::remote(
        "studio",
        &phone().fingerprint,
        shaman_protocol::RemoteStatus::Unavailable,
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![replacement])));
    settled(&mut rt);
    assert_eq!(
        focused(&rt),
        Some(part_key(&laptop().fingerprint, "manage"))
    );
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    assert!(requests(&mut replies).is_empty());
}

#[test]
fn the_same_removal_recovers_only_the_drafts_written_in_each_client() {
    use shaman::tui::{Application, ApplicationEvent, CommandId, SemanticCommandId as Id};
    use shaman_client_model::draft::DraftKey;
    use shaman_protocol::{Origin, RemoteStatus};

    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop()]);
    let remote = fixtures::remote("studio", &laptop().fingerprint, RemoteStatus::Available);
    let mut terminal = Application::default();
    let mut deliver = |event| {
        terminal
            .handle_event(ApplicationEvent::Managed(event))
            .unwrap();
    };
    deliver(ManagedEvent::Peers(vec![laptop()]));
    deliver(ManagedEvent::Remotes(vec![remote.clone()]));
    deliver(ManagedEvent::IdentityStanding(
        shaman_protocol::IdentityStanding {
            review: Some([1; 32]),
            backing: shaman_protocol::IdentityBacking::None,
            allow_software: None,
            release_build: false,
            blast_radius: Default::default(),
            startup_serving_blocked: None,
            runtime_permanent_failure: None,
            record: None,
            upgrade_offer: None,
            software_consent: None,
        },
    ));
    let command = |id| ApplicationEvent::Command(CommandId::InvokeSemantic(id));
    terminal.handle_event(command(Id::ConnectOpen)).unwrap();
    terminal
        .handle_event(ApplicationEvent::RemotesListed(vec![remote.clone()]))
        .unwrap();
    terminal.handle_event(command(Id::ConnectNext)).unwrap();
    terminal.handle_event(command(Id::LandingMove)).unwrap();
    let origin = Origin::Remote("studio".into());
    assert_eq!(terminal.client_model().landing_origin(), &origin);
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote])));
    rt.update(|w, _| fixtures::landing_moved(w, origin.clone()));
    for label in ["landing", "background", "open"] {
        if label != "landing" {
            let snapshot = fixtures::snapshot(&fixtures::session(), label);
            terminal
                .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
                .unwrap();
            rt.update(|w, _| fixtures::open(w, snapshot));
        }
        terminal
            .handle_event(ApplicationEvent::Command(CommandId::InsertText(format!(
                "terminal {label}"
            ))))
            .unwrap();
        rt.update(|w, _| {
            let key = w.model.draft_in_view();
            w.model
                .drafts_mut()
                .draft_mut(key)
                .replace(0..0, &format!("desktop {label}"))
                .unwrap();
        });
    }
    let _ = asked(&mut replies);
    // Losing the inbound direction leaves both writers on the same remote.
    rt.update(|w, tx| w.open_removal_of_peer(&laptop().id, tx));
    settled(&mut rt);
    press(&mut rt, removal::CONFIRM_KEY);
    let asks = requests(&mut replies);
    let [
        PeersRequest::Remove {
            request_id,
            paired_at,
            ..
        },
    ] = asks.as_slice()
    else {
        panic!("{asks:?}")
    };
    assert_eq!(*paired_at, laptop().paired_at);
    tell(&mut rt, &[]);
    terminal
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Peers(vec![])))
        .unwrap();
    assert_eq!(
        focused(&rt),
        Some(part_key(&laptop().fingerprint, "manage"))
    );
    assert!(rt.state.settings.is_open());
    for (model, writer) in [
        (rt.state.model.as_ref(), "desktop"),
        (terminal.client_model(), "terminal"),
    ] {
        assert_eq!(model.landing_origin(), &origin);
        assert_eq!(
            model.drafts().get(&model.draft_in_view()).unwrap().text(),
            format!("{writer} open")
        );
    }
    let replacement = Peer {
        paired_at: Some(shaman_protocol::SessionTimestamp(NOW)),
        ..laptop()
    };
    tell(&mut rt, std::slice::from_ref(&replacement));
    terminal
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Peers(vec![
            replacement.clone(),
        ])))
        .unwrap();
    rt.update(|w, tx| w.open_removal_of_peer(&replacement.id, tx));
    settled(&mut rt);
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Removed {
            request_id: *request_id,
            result: Ok(()),
        }),
    );
    settled(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some(removal::CANCEL_KEY));
    assert_eq!(rt.state.model.peers(), &[replacement]);
    press(&mut rt, removal::CANCEL_KEY);
    terminal
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Remotes(vec![])))
        .unwrap();
    land(&mut rt, server(ManagedEvent::Remotes(vec![])));
    for (model, writer) in [
        (rt.state.model.as_ref(), "desktop"),
        (terminal.client_model(), "terminal"),
    ] {
        assert_eq!(model.landing_origin(), &Origin::Local);
        assert_eq!(model.peers().len(), 1);
        let mut draft = model.drafts().get(&DraftKey::Landing).unwrap().clone();
        assert_eq!(draft.text(), format!("{writer} open"));
        draft.recall_previous().unwrap();
        assert_eq!(draft.text(), format!("{writer} background"));
        assert!(draft.recovery_label().unwrap().contains("studio"));
        draft.recall_previous().unwrap();
        assert_eq!(draft.text(), format!("{writer} landing"));
    }
    assert!(requests(&mut replies).is_empty());
    rt.update(|w, _| {
        w.model
            .drafts_mut()
            .draft_mut(DraftKey::Landing)
            .recall_previous()
            .unwrap();
        w.model.say("Choose a skill available here");
        assert_eq!(
            w.model.composer_line(),
            Some("Choose a skill available here")
        );
    });
}

#[test]
fn an_offline_removal_reports_unconfirmed_cleanup_after_the_listing_arrives() {
    check_offline_report(false);
    check_offline_report(true);
}

fn check_offline_report(close: bool) {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop()]);
    let remote = fixtures::remote(
        "studio",
        &laptop().fingerprint,
        shaman_protocol::RemoteStatus::Unavailable,
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote.clone()])));
    let key = super::super::serving::remote_part_key("studio", "remove");
    rt.update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key.clone()));
    settled(&mut rt);
    let _ = asked(&mut replies);
    press(&mut rt, &key);
    settled(&mut rt);
    press(&mut rt, removal::CONFIRM_KEY);
    let asks = requests(&mut replies);
    let [PeersRequest::RemoveRemote { request_id, target }] = asks.as_slice() else {
        panic!("{asks:?}")
    };
    assert_eq!(target.fingerprint, remote.fingerprint);
    if close {
        rt.update(|w, tx| w.close_settings(tx));
    }
    land(&mut rt, server(ManagedEvent::Remotes(vec![])));
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::RemoteRemoved {
            request_id: *request_id,
            result: Ok(shaman_protocol::RemoteRemoval {
                name: "studio".into(),
                acknowledged: false,
            }),
        }),
    );
    settled(&mut rt);
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    assert_eq!(rt.state.model.peers(), &[laptop()]);
    let message = if close {
        assert!(!rt.state.settings.is_open());
        rt.state.notices.current().unwrap().text.clone()
    } else {
        assert_eq!(
            focused(&rt),
            Some(part_key(&laptop().fingerprint, "manage"))
        );
        text_of(&rt, "settings-peers-removal-report")
    };
    assert!(
        message.contains("may still allow") && message.contains("delegated work"),
        "{message}"
    );
}

#[test]
fn a_reenrolled_peer_requires_another_review_and_the_last_row_returns_to_the_section() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop()]);
    press(&mut rt, &part_key(&laptop().id, "remove"));
    settled(&mut rt);
    let replacement = Peer {
        paired_at: Some(shaman_protocol::SessionTimestamp(NOW)),
        ..laptop()
    };
    tell(&mut rt, std::slice::from_ref(&replacement));
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    assert_eq!(
        focused(&rt),
        Some(part_key(&replacement.fingerprint, "manage"))
    );
    assert!(requests(&mut replies).is_empty());
    rt.update(|w, tx| w.open_removal_of_peer(&replacement.id, tx));
    settled(&mut rt);
    press(&mut rt, removal::CONFIRM_KEY);
    let asks = requests(&mut replies);
    let [PeersRequest::Remove { request_id, .. }] = asks.as_slice() else {
        panic!("{asks:?}")
    };
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Removed {
            request_id: *request_id,
            result: Ok(()),
        }),
    );
    settled(&mut rt);
    tell(&mut rt, &[]);
    assert!(rt.state.settings.is_open());
    assert_eq!(focused(&rt).as_deref(), Some(SECTION_KEY));
}

#[test]
fn end_invite_cancels_invalidates_a_changed_serial_and_ends_only_the_reviewed_invite() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop()]);
    let stand = |rt: &mut Runtime<Window>, serial| {
        land(
            rt,
            server(ManagedEvent::InviteStanding(
                shaman_protocol::InviteStanding {
                    bound: vec![],
                    serial,
                    state: shaman_protocol::InviteState::Standing,
                    ..Default::default()
                },
            )),
        );
        settled(rt);
        rt.update(|_, tx| {
            tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, removal::END_INVITE_KEY)
        });
        settled(rt);
    };
    stand(&mut rt, 41);
    press(&mut rt, removal::END_INVITE_KEY);
    settled(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some(removal::CANCEL_KEY));
    press(&mut rt, removal::CANCEL_KEY);
    settled(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some(removal::END_INVITE_KEY));
    press(&mut rt, removal::END_INVITE_KEY);
    settled(&mut rt);
    stand(&mut rt, 42);
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    assert!(requests(&mut replies).is_empty());
    press(&mut rt, removal::END_INVITE_KEY);
    settled(&mut rt);
    press(&mut rt, removal::CONFIRM_KEY);
    let asks = requests(&mut replies);
    let [
        PeersRequest::EndInvite {
            request_id,
            serial: 42,
        },
    ] = asks.as_slice()
    else {
        panic!("{asks:?}")
    };
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Removed {
            request_id: *request_id,
            result: Ok(()),
        }),
    );
    settled(&mut rt);
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    assert_eq!(rt.state.model.peers(), &[laptop()]);
}

#[test]
fn bulk_removal_rechecks_equal_counts_before_and_during_confirmation() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop()]);
    press(&mut rt, REMOVE_ALL_KEY);
    settled(&mut rt);
    assert!(find(&rt, removal::DIALOG_KEY).is_some());
    tell(&mut rt, &[phone()]);
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    press(&mut rt, REMOVE_ALL_KEY);
    settled(&mut rt);
    press(&mut rt, removal::CONFIRM_KEY);
    let asked_for = requests(&mut replies);
    let [PeersRequest::RemoveEvery { request_id, review }] = &asked_for[..] else {
        panic!("expected bulk removal")
    };
    assert_eq!(review.peers[0].id, phone().id);
    tell(&mut rt, &[laptop()]);
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::Removed {
            request_id: *request_id,
            result: Err(refusal("Access changed. Review again.")),
        }),
    );
    settled(&mut rt);
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    assert!(requests(&mut replies).is_empty());
}

#[test]
fn bulk_removal_with_no_peers_rechecks_a_replaced_outgoing_offer() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[]);
    let mut offers = shaman_protocol::PairBackOffers::default();
    offers.made.push(shaman_protocol::MadeOffer {
        id: uuid::Uuid::nil(),
        remote: "studio".into(),
        made_at: shaman_protocol::SessionTimestamp(NOW),
        withdrawn: false,
        held_up: None,
        grant: None,
        network_sharing: None,
    });
    for id in [uuid::Uuid::nil(), uuid::Uuid::from_u128(1)] {
        offers.made[0].id = id;
        land(&mut rt, server(ManagedEvent::PairBack(offers.clone())));
        settled(&mut rt);
        assert!(find(&rt, removal::DIALOG_KEY).is_none());
        press(&mut rt, REMOVE_ALL_KEY);
        settled(&mut rt);
        assert!(text_of(&rt, removal::EFFECTS_KEY).contains("Offer to studio"));
    }
    press(&mut rt, removal::CONFIRM_KEY);
    let asked_for = requests(&mut replies);
    let [PeersRequest::RemoveEvery { review, .. }] = &asked_for[..] else {
        panic!("expected bulk removal")
    };
    assert!(review.peers.is_empty());
    assert_eq!(review.offers, offers);
}

#[test]
fn offer_review_validates_names_and_binds_sharing_to_a_local_answer() {
    let peer = laptop();
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(std::slice::from_ref(&peer));
    let remote = fixtures::remote(
        "taken",
        "feedfeed",
        shaman_protocol::RemoteStatus::Unavailable,
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote])));
    rt.update(|w, _| fixtures::landing_moved(w, shaman_protocol::Origin::Remote("taken".into())));
    let mut offers = standing_offer(&peer);
    offers.held[0].supports_network_sharing_review = true;
    let review = shaman_client_model::paired_peers::PairBackOfferReview::of(&offers.held[0]);
    land(&mut rt, server(ManagedEvent::PairBack(offers)));
    settled(&mut rt);
    click(
        &mut rt,
        &part_key(&peer.fingerprint, "review-offer"),
        "Review offer",
    );
    let group = part_key(&peer.fingerprint, "offer");
    assert_eq!(element(&rt, &group).role, "group");
    assert_eq!(
        element(&rt, &group).label.as_deref(),
        Some("Offer from laptop")
    );
    let words = text_of(&rt, &group);
    for part in [
        "This machine → laptop",
        &peer.fingerprint,
        "Operate",
        "routine ceiling",
    ] {
        assert!(words.contains(part), "{words}");
    }
    let toggle = element(&rt, "settings-peer-offer-sharing");
    assert_eq!(toggle.role, "checkbox");
    assert_eq!(toggle.label.as_deref(), Some(review.local_sharing_label));
    press_offer(&mut rt, "settings-peer-offer-sharing");
    for (input, reason) in [
        (" taken", "Remove spaces"),
        ("studio ", "Remove spaces"),
        ("EVERYwhere", "reserved"),
        ("taken", "already exists"),
    ] {
        rt.update(|w, _| {
            w.settings.peers.offer.as_mut().unwrap().name = rune::TextEdit::new(input)
        });
        click(&mut rt, "settings-peer-offer-accept", "Accept");
        let error = element(&rt, "settings-peer-offer-error");
        assert_eq!(error.role, "alert");
        assert!(error.label.unwrap().contains(reason));
        assert!(rt.state.settings.peers.has_input());
    }
    rt.update(|w, tx| {
        w.settings.peers.offer.as_mut().unwrap().name = rune::TextEdit::new("studio");
        tx.focus_when_shown("settings-peer-offer-accept", true);
    });
    settled(&mut rt);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settled(&mut rt);
    assert!(asked(&mut replies).iter().any(|a| matches!(a, Ask::Own(OwnRequest::AnswerOffer(_,shaman_protocol::AnswerOfferRequest::Accept { name, network_sharing: Some(false) })) if name == "studio")));
    assert_eq!(
        rt.state.model.landing_origin(),
        &shaman_protocol::Origin::Remote("taken".into())
    );
    let tree = rt.accessibility_json();
    assert!(
        a11y_states(a11y_node(&tree, "settings-peer-offer-name").unwrap()).contains(&"disabled")
    );
}

#[test]
fn waiting_offer_follows_standing_without_losing_the_draft_or_an_inflight_error() {
    use shaman_protocol::{AnswerOfferRequest, OfferAcceptance, OfferHeldUp};
    let peer = laptop();
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(std::slice::from_ref(&peer));
    let mut offers = standing_offer(&peer);
    let id = offers.held[0].id;
    offers.held[0].notice = false;
    offers.held[0].answer = Some(OfferAcceptance {
        name: "studio".into(),
        network_sharing: None,
        redeeming: false,
        held_up: None,
    });
    let update = |rt: &mut Runtime<Window>, offers: &shaman_protocol::PairBackOffers| {
        land(rt, server(ManagedEvent::PairBack(offers.clone())));
        settled(rt);
    };
    update(&mut rt, &offers);
    let open = part_key(&peer.fingerprint, "review-offer");
    click(&mut rt, &open, "Change name or cancel acceptance");
    assert!(find(&rt, "settings-peer-offer-sharing").is_none());
    rt.update(|w, _| w.settings.peers.offer.as_mut().unwrap().name = rune::TextEdit::new("new"));
    offers.held[0].answer.as_mut().unwrap().held_up = Some(OfferHeldUp::NoWay);
    update(&mut rt, &offers);
    click(&mut rt, "settings-peer-offer-decline", "Cancel acceptance");
    assert_eq!(focused(&rt).as_deref(), Some("settings-peer-offer-disarm"));
    click(&mut rt, "settings-peer-offer-disarm", "Cancel");
    click(&mut rt, "settings-peer-offer-accept", "Save name");
    assert!(asked(&mut replies).iter().any(|a|matches!(a, Ask::Own(OwnRequest::AnswerOffer(_, AnswerOfferRequest::Rename { expected, name })) if expected == "studio" && name == "new")));
    offers.held[0].answer.as_mut().unwrap().redeeming = true;
    update(&mut rt, &offers);
    hand_own(
        &mut rt,
        OwnAnswer::OfferAnswered(id, Some("The name is locked.".into())),
    );
    settled(&mut rt);
    let message = part_key(&peer.fingerprint, "offer-message");
    assert_eq!(text_of(&rt, &message), "The name is locked.");
    click(&mut rt, &open, "Review offer");
    assert_eq!(focused(&rt).as_deref(), Some("settings-peer-offer-later"));
    assert!(find(&rt, "settings-peer-offer-name").is_none());
    let answer = offers.held[0].answer.as_mut().unwrap();
    answer.redeeming = false;
    answer.held_up = Some(OfferHeldUp::TermsChanged);
    update(&mut rt, &offers);
    assert!(text_of(&rt, &message).contains("offer has changed"));
    click(&mut rt, &open, "Review offer");
    assert_eq!(focused(&rt).as_deref(), Some("settings-peer-offer-later"));
    click(&mut rt, "settings-peer-offer-decline", "Cancel acceptance");
    click(
        &mut rt,
        "settings-peer-offer-decline",
        "Confirm cancellation",
    );
    assert!(asked(&mut replies).iter().any(|a|matches!(a, Ask::Own(OwnRequest::AnswerOffer(_, AnswerOfferRequest::Cancel { expected })) if expected == "studio")));
    update(&mut rt, &Default::default());
    hand_own(&mut rt, OwnAnswer::OfferAnswered(id, None));
    settled(&mut rt);
    assert!(element(&rt, &part_key(&peer.fingerprint, "manage")).focused);
}

#[test]
fn dismissing_the_notice_keeps_an_offer_in_machine_choice_and_manage() {
    let Opened { mut rt, .. } = opened();
    let _replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    let peer = laptop();
    tell(&mut rt, std::slice::from_ref(&peer));
    let offers = standing_offer(&peer);
    let id = offers.held[0].id;
    land(&mut rt, server(ManagedEvent::PairBack(offers)));
    settled(&mut rt);
    hand_own(&mut rt, OwnAnswer::OfferClaim(id, true));
    settled(&mut rt);
    press(&mut rt, "notice-strip-close");
    settled(&mut rt);
    press(&mut rt, "sidebar-scope");
    settled(&mut rt);
    let key = format!("machine-offer-{id}");
    let item = element(&rt, &key);
    assert_eq!(item.role, "menuitem");
    assert_eq!(
        item.label.as_deref(),
        Some("Review offer from laptop · ab12cd34")
    );
    press(&mut rt, &key);
    settled(&mut rt);
    assert!(element(&rt, "settings-peer-offer-name").focused);
    let manage = part_key(&peer.fingerprint, "manage");
    rt.update(|_, tx| tx.focus_when_shown(manage.clone(), true));
    settled(&mut rt);
    land(&mut rt, server(ManagedEvent::PairBack(Default::default())));
    settled(&mut rt);
    assert!(element(&rt, &manage).focused);
    assert!(
        text_of(&rt, &part_key(&peer.fingerprint, "offer-message")).contains("no longer stands")
    );
}

#[test]
fn offer_scenes_show_the_expected_controls() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-peer-offer-withdraw");
    let key = |part| part_key(&"a12bc123".repeat(8), part);
    assert_eq!(
        text_of(&rt, &key("withdraw-effects")),
        shaman_client_model::access::withdraw_effects("studio")
    );
    for (part, label) in [
        ("withdraw-cancel", "Cancel"),
        ("withdraw-confirm", "Confirm withdrawal"),
    ] {
        let e = element(&rt, &key(part));
        assert_eq!(e.role, "button");
        assert_eq!(e.label.as_deref(), Some(label));
    }
    for (scene, key) in [
        ("notice-strip-offer", "notice-strip-action"),
        ("settings-peer-offer-review", "settings-peer-offer-sharing"),
        ("settings-peer-offer-waiting", "settings-peer-offer-name"),
        ("settings-peer-offer-redeeming", "settings-peer-offer-later"),
        ("settings-peer-offer-check", "settings-peer-offer-check"),
        ("settings-peer-offer-paused", "settings-peer-offer-later"),
        ("settings-peer-offer-decline", "settings-peer-offer-disarm"),
        ("settings-peer-offer-cancel", "settings-peer-offer-disarm"),
        ("settings-peer-offer-error", "settings-peer-offer-error"),
    ] {
        let mut rt = Opening::new().open().rt;
        crate::testing::pose(&mut rt, scene);
        assert!(find(&rt, key).is_some(), "{scene}");
    }
}

#[test]
fn invite_permissions_edit_only_the_draft() {
    use crate::settings::tests::scroll_list_to;
    for platform in crate::platform::Platform::ALL {
        let mut rt = Opening::new().open().rt;
        let mut replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-permissions");
        rt.update(|w, _| w.platform = platform);
        settled(&mut rt);
        let peers = rt.state.model.peers().to_vec();
        let presets = "invite-presets-control";
        for (key, label) in [(presets, PRESET), ("invite-ceilings", POSTURE_LIMIT)] {
            let group = element(&rt, key);
            assert_eq!(group.role, "radiogroup");
            assert_eq!(group.label.as_deref(), Some(label));
        }
        for cap in PeerCapability::ALL {
            let item = element(&rt, &format!("invite-allow-{}", cap.wire_name()));
            assert_eq!(item.role, "checkbox");
            assert_eq!(item.label.as_deref(), Some(capability_words(cap).label));
        }
        scroll_list_to(&mut rt, presets);
        pick(&mut rt, presets, "Paused");
        assert!(rt.state.model.issuance().grant.grant().is_paused());
        pick(&mut rt, presets, "Observe");
        assert_eq!(
            rt.state.model.issuance().grant.grant(),
            PeerGrantPreset::Observe.grant()
        );
        let usage = format!("invite-allow-{}", PeerCapability::UsageRead.wire_name());
        scroll_list_to(&mut rt, &usage);
        press(&mut rt, &usage);
        assert!(
            rt.state
                .model
                .issuance()
                .grant
                .allows(PeerCapability::UsageRead)
        );
        scroll_list_to(&mut rt, "invite-ceilings");
        pick(&mut rt, "invite-ceilings", "Contained");
        assert_eq!(
            rt.state.model.issuance().grant.posture_ceiling(),
            PostureCeiling::Contained
        );
        assert_eq!(peers, rt.state.model.peers());
        assert!(asked(&mut replies).into_iter().all(|a| !matches!(
            a,
            crate::run::Ask::Own(crate::run::own::OwnRequest::Peers(_))
        )));
    }
}

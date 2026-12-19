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

/// The window attached, the settings view open on Orchestration at its foot, where "Paired peers" stands, over `peers`.
fn on_paired_peers(peers: &[Peer]) -> (Opened, Replies) {
    let mut opened = opened();
    let rt = &mut opened.rt;
    let mut replies = running(rt);
    tell(rt, peers);
    rt.update(|window, _| {
        window.settings.pose_open();
        window.settings.group = SettingGroup::Orchestration;
        window.settings.preview_scroll_bottom = true;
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
    assert_eq!(text_of(&rt, HEADING_KEY), "Paired peers");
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
    assert!(text_of(&rt, EMPTY_KEY).contains("shaman serve invite"));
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
        "Saving stops whatever its agents have running here."
    );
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
}

#[test]
fn removing_a_peer_asks_first_with_the_keys_on_cancel() {
    let (Opened { mut rt, .. }, mut replies) = on_paired_peers(&[laptop(), phone()]);
    let remove = part_key(&laptop().id, "remove");
    press(&mut rt, &remove);
    settled(&mut rt);
    assert_eq!(text_of(&rt, removal::PROMPT_KEY), "Remove “laptop”?");
    let effects = text_of(&rt, removal::EFFECTS_KEY);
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
    assert!(text_of(&rt, removal::EFFECTS_KEY).contains("invite"));
    assert_eq!(text_of(&rt, removal::CONFIRM_KEY), "Remove all");
    assert_eq!(focused(&rt).as_deref(), Some(removal::CANCEL_KEY));
    press(&mut rt, removal::CONFIRM_KEY);
    let asked_for = requests(&mut replies);
    let [PeersRequest::RemoveEvery { request_id }] = &asked_for[..] else {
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

/// The section stands beneath Orchestration's rows alone, and in no other group.
#[test]
fn paired_peers_stand_under_orchestrations_rows_alone() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-orchestration");
    let relays = element(&rt, "settings-row-serving.relays").rect;
    assert!(rect(&rt, SECTION_KEY).y >= relays[1] + relays[3]);
    crate::testing::pose(&mut rt, "settings");
    assert!(find(&rt, SECTION_KEY).is_none());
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
        text_of(&rt, &part_key(&reader.id, "disclosure")),
        "Connection disclosure: off"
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
        name: name.to_owned(),
        fingerprint: "1234567890abcdef".repeat(4),
        ways: Vec::new(),
        status: RemoteStatus::Available,
        icon: None,
        capabilities: grant.as_ref().map(|g| g.capabilities().to_vec()),
        posture_ceiling: grant.as_ref().map(PeerGrant::posture_ceiling),
        identity: None,
    };

    let granted = make_remote("studio", Some(PeerGrantPreset::Operate.grant()));
    let not_granted = make_remote("mini", Some(PeerGrantPreset::Full.unreviewed_grant()));
    let paused = make_remote("nas", Some(PeerGrant::new([], PostureCeiling::Ask)));

    let (Opened { mut rt, .. }, _) = on_paired_peers(&[]);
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
        text_of(&rt, &remote_part_key("studio", "disclosure")),
        "Connection disclosure: off"
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("mini", "network-read")),
        "Network read: not granted"
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("nas", "network-read")),
        "Network read: paused"
    );
}

use rune::Runtime;
use shaman_client_model::events::ManagedEvent;
use shaman_client_model::network_sharing::{FleetPairingKey, MANAGE_NETWORK_SHARING_LABEL};
use shaman_protocol::settings::SettingGroup;
use shaman_protocol::{
    NetworkSharingState, Peer, PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling, Remote,
    RemoteStatus,
};

use super::*;
use crate::fixtures;
use crate::network_map::view::MAP_MANAGE_SHARING_KEY;
use crate::run::own::{OwnAnswer, PeersAnswer, ProviderFailure};
use crate::testing::{
    Opened, Opening, asked, find, hand_own, land, opened, pose, press, running, server, text_of,
};

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

fn confirmed_shared() -> NetworkSharingState {
    let mut state = NetworkSharingState::default();
    state.set_local_share(true);
    state.apply_remote_choice(true, 1);
    state.apply_ack(1);
    state
}

fn make_peer(id: &str, name: &str, fp: &str, grant: PeerGrant, connected: bool) -> Peer {
    Peer {
        connected,
        fingerprint: fp.to_owned(),
        ..fixtures::peer(name, id, grant)
    }
}

fn make_remote(name: &str, fp: &str, status: RemoteStatus, paused: bool) -> Remote {
    Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        ways: Vec::new(),
        fingerprint: fp.to_owned(),
        status,
        icon: None,
        capabilities: Some(if paused {
            Vec::new()
        } else {
            PeerGrantPreset::Operate.grant().capabilities().to_vec()
        }),
        posture_ceiling: Some(PostureCeiling::Routine),
        identity: None,
        network_sharing: NetworkSharingState::default(),
    }
}

fn press_in_list(rt: &mut Runtime<Window>, key: &str) {
    rt.update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key));
    settled(rt);
    press(rt, key);
    settled(rt);
}

fn on_network_sharing(peers: &[Peer], remotes: &[Remote]) -> (Opened, Replies) {
    let mut opened = opened();
    let rt = &mut opened.rt;
    let mut replies = running(rt);
    land(rt, server(ManagedEvent::Peers(peers.to_vec())));
    land(rt, server(ManagedEvent::Remotes(remotes.to_vec())));
    rt.update(|window, _| {
        window.settings.pose_open();
        window.settings.group = SettingGroup::RemoteAccess;
        window.settings.preview_scroll_bottom = true;
    });
    settled(rt);
    let _ = asked(&mut replies);
    (opened, replies)
}

fn own_requests(replies: &mut Replies) -> Vec<OwnRequest> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Own(request) => Some(request),
            _ => None,
        })
        .collect()
}

#[test]
fn fleet_bulk_review_selects_only_eligible_previews_locally_and_excludes_paused() {
    let mac = make_peer(
        "p-mac",
        "Mac",
        "fp-mac",
        PeerGrantPreset::Observe.grant(),
        true,
    );
    let mut linux = make_peer(
        "p-linux",
        "Linux",
        "fp-linux",
        PeerGrantPreset::Operate.grant(),
        false,
    );
    linux.network_sharing = confirmed_shared();

    let iphone_paused = make_peer(
        "p-iphone",
        "iPhone",
        "fp-iphone",
        PeerGrant::new([], PostureCeiling::Routine),
        false,
    );

    let mut old_box = make_peer(
        "p-old",
        "OldBox",
        "fp-old",
        PeerGrantPreset::Observe.grant(),
        true,
    );
    old_box.network_sharing.mark_remote_supported(false);

    let studio = make_remote("studio", "fp-studio", RemoteStatus::Available, false);
    let mut paused_srv = make_remote("paused-srv", "fp-paused-srv", RemoteStatus::Available, true);
    paused_srv.network_sharing = confirmed_shared();

    let mac_id = mac.id.clone();
    let old_box_id = old_box.id.clone();
    let (Opened { mut rt, .. }, mut replies) =
        on_network_sharing(&[mac, linux, iphone_paused, old_box], &[studio, paused_srv]);

    // Select all 6 directed pairings.
    press_in_list(&mut rt, SELECT_ALL_KEY);
    assert_eq!(text_of(&rt, SELECTION_COUNT_KEY), "6 pairings selected");

    // 1. Bulk Grant read access: only Mac & OldBox are eligible; paused iPhone and outgoing remotes are skipped.
    press_in_list(&mut rt, BULK_GRANT_READ_KEY);
    assert!(find(&rt, BULK_REVIEW_KEY).is_some());
    let changes = text_of(&rt, BULK_REVIEW_CHANGES_KEY);
    assert!(changes.contains("Mac → This machine"), "{changes}");
    assert!(changes.contains("OldBox → This machine"), "{changes}");
    assert!(!changes.contains("iPhone"), "{changes}");
    assert!(!changes.contains("studio"), "{changes}");

    let skipped = text_of(&rt, BULK_REVIEW_SKIPPED_KEY);
    assert!(
        skipped.contains("iPhone → This machine (paused)"),
        "{skipped}"
    );
    assert!(skipped.contains("This machine → studio"), "{skipped}");

    // Disclosable relationships preview includes ONLY confirmed-shared non-paused Linux.
    let preview = text_of(&rt, BULK_REVIEW_PREVIEW_KEY);
    assert!(preview.contains("Linux → This machine"), "{preview}");
    assert!(!preview.contains("Mac"), "{preview}");
    assert!(!preview.contains("iPhone"), "{preview}");
    assert!(!preview.contains("paused-srv"), "{preview}");

    // Apply stays disabled until confirmed.
    press_in_list(&mut rt, BULK_REVIEW_APPLY_KEY);
    assert!(own_requests(&mut replies).is_empty());

    // Confirm and apply -> ONLY network:read Update requests, ZERO SetNetworkSharing requests.
    press_in_list(&mut rt, BULK_REVIEW_CONFIRM_KEY);
    press_in_list(&mut rt, BULK_REVIEW_APPLY_KEY);
    let sent = own_requests(&mut replies);
    assert_eq!(sent.len(), 2, "expected 2 read-access updates: {sent:?}");
    for req in &sent {
        match req {
            OwnRequest::Peers(PeersRequest::Update {
                peer_id, request, ..
            }) => {
                assert!(
                    peer_id == &mac_id || peer_id == &old_box_id,
                    "unexpected peer_id: {peer_id}"
                );
                assert_eq!(request.add_capabilities, vec![PeerCapability::NetworkRead]);
                assert!(request.remove_capabilities.is_empty());
            }
            other => panic!("changing read access must never change sharing: {other:?}"),
        }
    }

    // 2. Bulk Share connection details: excludes paused (iPhone, paused-srv), already sharing (Linux),
    //    and unsupported (OldBox); names locally known authorised readers (Linux only).
    press_in_list(&mut rt, BULK_ENABLE_SHARING_KEY);
    assert!(find(&rt, BULK_REVIEW_KEY).is_some());
    let share_changes = text_of(&rt, BULK_REVIEW_CHANGES_KEY);
    assert!(
        share_changes.contains("Mac → This machine"),
        "{share_changes}"
    );
    assert!(
        share_changes.contains("This machine → studio"),
        "{share_changes}"
    );
    assert!(!share_changes.contains("iPhone"), "{share_changes}");
    assert!(!share_changes.contains("paused-srv"), "{share_changes}");
    assert!(!share_changes.contains("OldBox"), "{share_changes}");

    let share_preview = text_of(&rt, BULK_REVIEW_PREVIEW_KEY);
    assert!(share_preview.contains("Linux"), "{share_preview}");
    assert!(!share_preview.contains("iPhone"), "{share_preview}");

    press_in_list(&mut rt, BULK_REVIEW_CONFIRM_KEY);
    press_in_list(&mut rt, BULK_REVIEW_APPLY_KEY);
    let share_sent = own_requests(&mut replies);
    assert_eq!(
        share_sent.len(),
        2,
        "expected 2 sharing enable requests: {share_sent:?}"
    );
    assert!(share_sent.iter().any(|r| matches!(
        r,
        OwnRequest::Peers(PeersRequest::SetNetworkSharing {
            peer_id,
            share: true,
            ..
        }) if peer_id == &mac_id
    )));
    assert!(share_sent.iter().any(|r| matches!(
        r,
        OwnRequest::SetRemoteNetworkSharing {
            remote,
            share: true,
            ..
        } if remote == "studio"
    )));
}

#[test]
fn fleet_bulk_withdraw_applies_immediately_and_shows_pending_offline_status_and_pause_resume() {
    let mut online_shared = make_peer(
        "p-mac",
        "Mac",
        "fp-mac",
        PeerGrantPreset::Operate.grant(),
        true,
    );
    online_shared.network_sharing = confirmed_shared();

    let mut offline_shared = make_peer(
        "p-linux",
        "Linux",
        "fp-linux",
        PeerGrantPreset::Operate.grant(),
        false,
    );
    offline_shared.network_sharing = confirmed_shared();

    let private_peer = make_peer(
        "p-obs",
        "Observer",
        "fp-obs",
        PeerGrantPreset::Observe.grant(),
        true,
    );

    let mut paused_preserved = make_peer(
        "p-iphone",
        "iPhone",
        "fp-iphone",
        PeerGrant::new([], PostureCeiling::Routine),
        false,
    );
    paused_preserved.network_sharing = confirmed_shared();

    let (Opened { mut rt, .. }, mut replies) = on_network_sharing(
        &[
            online_shared.clone(),
            offline_shared.clone(),
            private_peer.clone(),
            paused_preserved.clone(),
        ],
        &[],
    );

    // Paused peer displays Paused while preserving its local_share == true choice.
    let iphone_key = FleetPairingKey::incoming("fp-iphone");
    assert_eq!(
        text_of(&rt, &entry_part_key(&iphone_key, "sharing-local")),
        "Local sharing: on"
    );
    assert_eq!(
        text_of(&rt, &entry_part_key(&iphone_key, "sharing-status")),
        "Connection sharing: Paused"
    );

    // Select all and click Stop sharing -> applies immediately with NO review panel.
    press(&mut rt, SELECT_ALL_KEY);
    settled(&mut rt);
    press(&mut rt, BULK_WITHDRAW_SHARING_KEY);
    settled(&mut rt);
    assert!(
        find(&rt, BULK_REVIEW_KEY).is_none(),
        "bulk withdrawal must apply immediately without confirmation"
    );

    let sent = own_requests(&mut replies);
    assert_eq!(
        sent.len(),
        3,
        "online_shared, offline_shared, and paused_preserved withdrawn; private skipped: {sent:?}"
    );
    for req in &sent {
        assert!(matches!(
            req,
            OwnRequest::Peers(PeersRequest::SetNetworkSharing { share: false, .. })
        ));
    }

    // Server updates offline_shared with pending offline withdrawal, and online_shared with pending offline enable.
    offline_shared.network_sharing.set_local_share(false);
    let mut offline_pending_enable = private_peer.clone();
    offline_pending_enable.connected = false;
    offline_pending_enable.network_sharing.set_local_share(true);

    // Resuming paused_preserved restores Shared without losing previous choices.
    let mut resumed_iphone = paused_preserved.clone();
    resumed_iphone.grant = shaman_protocol::StatedGrant::from(PeerGrantPreset::Operate.grant());

    land(
        &mut rt,
        server(ManagedEvent::Peers(vec![
            online_shared,
            offline_shared,
            offline_pending_enable,
            resumed_iphone,
        ])),
    );
    settled(&mut rt);

    let linux_key = FleetPairingKey::incoming("fp-linux");
    assert_eq!(
        text_of(&rt, &entry_part_key(&linux_key, "pending-warning")),
        "Linux may still share this pairing until it receives your change."
    );
    let obs_key = FleetPairingKey::incoming("fp-obs");
    assert_eq!(
        text_of(&rt, &entry_part_key(&obs_key, "pending-sync")),
        "Waiting to send your choice to Observer on the next connection."
    );
    assert_eq!(
        text_of(&rt, &entry_part_key(&iphone_key, "sharing-status")),
        "Connection sharing: Shared"
    );
}

#[test]
fn fleet_aliases_rename_direction_and_identity_replacement_never_duplicate_consent() {
    let mut inc_studio = make_peer(
        "fp-studio",
        "Studio",
        "fp-studio",
        PeerGrantPreset::Operate.grant(),
        true,
    );
    inc_studio.network_sharing = confirmed_shared();

    let out_primary = make_remote("studio", "fp-studio", RemoteStatus::Available, false);
    let out_alias = make_remote(
        "studio-backup",
        "fp-studio",
        RemoteStatus::Unavailable,
        false,
    );

    let (Opened { mut rt, .. }, _replies) =
        on_network_sharing(&[inc_studio.clone()], &[out_primary, out_alias]);

    let inc_key = FleetPairingKey::incoming("fp-studio");
    let out_key = FleetPairingKey::outgoing("fp-studio");

    // Opposite directions stay independent; outgoing aliases collapse into one row.
    assert_eq!(
        text_of(&rt, &entry_part_key(&inc_key, "sharing-status")),
        "Connection sharing: Shared"
    );
    assert_eq!(
        text_of(&rt, &entry_part_key(&out_key, "sharing-status")),
        "Connection sharing: Private on this machine"
    );
    assert_eq!(
        text_of(&rt, &entry_part_key(&out_key, "aliases")),
        "Also named: studio-backup"
    );

    // Select outgoing pairing, rename it, verify selection survives by fingerprint.
    press(&mut rt, &entry_part_key(&out_key, "select"));
    settled(&mut rt);
    assert_eq!(text_of(&rt, SELECTION_COUNT_KEY), "1 pairing selected");

    let renamed = make_remote(
        "studio-renamed",
        "fp-studio",
        RemoteStatus::Available,
        false,
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![renamed])));
    settled(&mut rt);
    assert_eq!(text_of(&rt, SELECTION_COUNT_KEY), "1 pairing selected");
    assert_eq!(
        text_of(&rt, &entry_part_key(&out_key, "direction")),
        "This machine → studio-renamed"
    );

    // Replace server identity (new fingerprint): prior selection is dropped.
    let replaced = make_remote(
        "studio-renamed",
        "fp-studio-replaced",
        RemoteStatus::Available,
        false,
    );
    land(&mut rt, server(ManagedEvent::Remotes(vec![replaced])));
    settled(&mut rt);
    assert_eq!(text_of(&rt, SELECTION_COUNT_KEY), "No pairings selected");
}

#[test]
fn fleet_batch_partial_failure_surfaces_refusal_per_pairing_and_banner() {
    let mut mac = make_peer(
        "p-mac",
        "Mac",
        "fp-mac",
        PeerGrantPreset::Operate.grant(),
        true,
    );
    mac.network_sharing = confirmed_shared();

    let mut studio = make_remote("studio", "fp-studio", RemoteStatus::Available, false);
    studio.network_sharing = confirmed_shared();

    let (Opened { mut rt, .. }, mut replies) = on_network_sharing(&[mac], &[studio]);
    press(&mut rt, SELECT_ALL_KEY);
    settled(&mut rt);
    press(&mut rt, BULK_WITHDRAW_SHARING_KEY);
    settled(&mut rt);

    let sent = own_requests(&mut replies);
    assert_eq!(sent.len(), 2);
    let mut peer_req_id = None;
    let mut remote_req_id = None;
    for req in sent {
        match req {
            OwnRequest::Peers(PeersRequest::SetNetworkSharing { request_id, .. }) => {
                peer_req_id = Some(request_id);
            }
            OwnRequest::SetRemoteNetworkSharing { request_id, .. } => {
                remote_req_id = Some(request_id);
            }
            other => panic!("unexpected request: {other:?}"),
        }
    }

    // Peer succeeds, remote fails.
    hand_own(
        &mut rt,
        OwnAnswer::Peers(PeersAnswer::NetworkSharingSet {
            request_id: peer_req_id.unwrap(),
            peer_id: "p-mac".to_owned(),
            result: Ok(()),
        }),
    );
    hand_own(
        &mut rt,
        OwnAnswer::RemoteNetworkSharingSet {
            request_id: remote_req_id.unwrap(),
            remote: "studio".to_owned(),
            result: Err(ProviderFailure {
                message: "Shaman's server isn't answering.".to_owned(),
                kind: None,
            }),
        },
    );
    settled(&mut rt);

    let mac_key = FleetPairingKey::incoming("fp-mac");
    let studio_key = FleetPairingKey::outgoing("fp-studio");
    assert!(find(&rt, &entry_part_key(&mac_key, "refusal")).is_none());
    assert_eq!(
        text_of(&rt, &entry_part_key(&studio_key, "refusal")),
        "Shaman's server isn't answering."
    );
    assert!(
        text_of(&rt, BATCH_REFUSALS_KEY).contains("This machine → studio"),
        "{}",
        text_of(&rt, BATCH_REFUSALS_KEY)
    );
}

#[test]
fn network_map_inspector_offers_manage_network_sharing_only_for_locally_paired_machines() {
    // 1. Locally paired machine scene ("network-map"): inspector offers Manage network sharing
    //    and pressing it opens Settings -> Remote access -> Network sharing with zero mutations.
    let mut opened_paired = Opening::new().open();
    let rt = &mut opened_paired.rt;
    let mut replies = running(rt);
    pose(rt, "network-map");
    settled(rt);
    let _ = asked(&mut replies);

    // Select a locally paired machine in the network map inspector.
    let paired_fp = rt
        .state
        .network_map
        .snapshot()
        .machines
        .first()
        .expect("network-map scene has a locally paired machine")
        .fingerprint
        .clone();
    rt.update(|window, _| {
        let snap = window.network_map.snapshot().clone();
        window
            .network_map
            .window_mut(&crate::network_map::MapTarget::InPlace)
            .expect("in-place network map window")
            .select(
                crate::network_map::model::MapSelection::Machine {
                    fingerprint: paired_fp,
                    alias: None,
                },
                &snap,
            );
    });
    settled(rt);

    assert!(
        find(rt, MAP_MANAGE_SHARING_KEY).is_some(),
        "locally paired machine inspector must offer Manage network sharing"
    );
    assert_eq!(
        text_of(rt, MAP_MANAGE_SHARING_KEY),
        MANAGE_NETWORK_SHARING_LABEL
    );

    press(rt, MAP_MANAGE_SHARING_KEY);
    settled(rt);
    assert!(rt.state.settings.is_open());
    assert_eq!(rt.state.settings.group, SettingGroup::RemoteAccess);
    assert!(find(rt, SECTION_KEY).is_some());
    // Opening or inspecting the map and jumping to settings never edits permissions or sharing.
    let sent = own_requests(&mut replies);
    assert!(
        !sent.iter().any(|req| matches!(
            req,
            OwnRequest::Peers(PeersRequest::Update { .. } | PeersRequest::SetNetworkSharing { .. })
                | OwnRequest::SetRemoteNetworkSharing { .. }
        )),
        "jumping from map inspector must never mutate permissions: {sent:?}"
    );

    // 2. Discovered-only machine scene ("network-map-discovered-inspector"): NO Manage network sharing.
    let mut opened_discovered = Opening::new().open();
    pose(
        &mut opened_discovered.rt,
        "network-map-discovered-inspector",
    );
    settled(&mut opened_discovered.rt);
    assert!(
        find(&opened_discovered.rt, MAP_MANAGE_SHARING_KEY).is_none(),
        "discovered-only machine must never offer Manage network sharing"
    );
}

#[test]
fn fleet_sharing_scenes_render_cleanly() {
    for scene_name in [
        "settings-network-sharing",
        "settings-network-sharing-bulk-read",
        "settings-network-sharing-bulk-share",
        "settings-network-sharing-refusal",
    ] {
        let mut opened = Opening::new().open();
        pose(&mut opened.rt, scene_name);
        settled(&mut opened.rt);
        assert!(
            find(&opened.rt, SECTION_KEY).is_some(),
            "scene {scene_name} must render {SECTION_KEY}"
        );
    }
}

#[test]
fn bulk_review_resets_confirmation_when_eligible_pairings_change() {
    let mac = make_peer(
        "p-mac",
        "Mac",
        "fp-mac",
        PeerGrantPreset::Observe.grant(),
        true,
    );
    let iphone_paused = make_peer(
        "p-iphone",
        "iPhone",
        "fp-iphone",
        PeerGrant::new([], PostureCeiling::Routine),
        false,
    );
    let mac_id = mac.id.clone();
    let iphone_id = iphone_paused.id.clone();

    let (Opened { mut rt, .. }, mut replies) =
        on_network_sharing(&[mac.clone(), iphone_paused.clone()], &[]);

    press_in_list(&mut rt, SELECT_ALL_KEY);
    press_in_list(&mut rt, BULK_GRANT_READ_KEY);
    assert!(text_of(&rt, BULK_REVIEW_CHANGES_KEY).contains("Mac → This machine"));
    assert!(!text_of(&rt, BULK_REVIEW_CHANGES_KEY).contains("iPhone"));

    // User ticks confirm for Mac alone.
    press_in_list(&mut rt, BULK_REVIEW_CONFIRM_KEY);

    // Before Apply, iPhone resumes to Observe and becomes newly eligible.
    let mut iphone_resumed = iphone_paused;
    iphone_resumed.grant = shaman_protocol::StatedGrant::from(PeerGrantPreset::Observe.grant());
    land(
        &mut rt,
        server(ManagedEvent::Peers(vec![mac, iphone_resumed])),
    );
    settled(&mut rt);

    // Review updates to include iPhone and resets the confirmation tick so Apply does nothing.
    let updated_changes = text_of(&rt, BULK_REVIEW_CHANGES_KEY);
    assert!(
        updated_changes.contains("Mac → This machine"),
        "{updated_changes}"
    );
    assert!(
        updated_changes.contains("iPhone → This machine"),
        "{updated_changes}"
    );
    press_in_list(&mut rt, BULK_REVIEW_APPLY_KEY);
    assert!(
        own_requests(&mut replies).is_empty(),
        "Apply must stay disabled after eligible pairings change until re-confirmed"
    );

    // Re-confirming now applies to both Mac and iPhone.
    press_in_list(&mut rt, BULK_REVIEW_CONFIRM_KEY);
    press_in_list(&mut rt, BULK_REVIEW_APPLY_KEY);
    let sent = own_requests(&mut replies);
    assert_eq!(
        sent.len(),
        2,
        "expected 2 updates after re-confirm: {sent:?}"
    );
    assert!(sent.iter().any(|r| matches!(
        r,
        OwnRequest::Peers(PeersRequest::Update { peer_id, .. }) if peer_id == &mac_id
    )));
    assert!(sent.iter().any(|r| matches!(
        r,
        OwnRequest::Peers(PeersRequest::Update { peer_id, .. }) if peer_id == &iphone_id
    )));
}

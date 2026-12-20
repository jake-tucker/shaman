//! Per-directed-pairing network sharing on iPhone (Spec #1276 Phase 3, #1274,
//! #1294), exercised through real Serving Servers and the `ThinClient`
//! boundary:
//! - paired servers show granted `network:read` access, local sharing choice,
//!   and confirmed effective status separately;
//! - reviewed pairing defaults sharing on for supported servers, allows
//!   declining sharing, keeps unreviewed flows private, and clamps older
//!   mixed-build servers to private without saying "version" or "floor";
//! - individual and bulk edits with expansion review (never fetching remote
//!   reader lists, excluding paused and older servers from bulk enablement,
//!   never resuming paused peers);
//! - offline withdrawal, pending withdrawal warning surviving background
//!   transitions and restart with zero spontaneous dials and zero viewing
//!   demand, delayed delivery and convergence over a later independent
//!   authenticated connection, and phone veto of Studio's disclosure;
//! - failure cases (gone remote).

use std::time::Duration;

use shaman::{
    protocol::{
        NETWORK_SHARING_SINCE, PROTOCOL_FLOOR, PeerCapability, PeerGrant, PeerGrantPreset,
        PostureCeiling, Way,
    },
    server::PairingProtocol,
};
use shaman_thin_client::{
    ActError, AppSceneState, EffectiveSharingKind, InviteReading, PairingOutcome, RemoteViewingMode,
};

use crate::support::{self, Gate, Phone, ServingServer};

/// An older server release within the pairing floor that predates per-pairing
/// network sharing (`< NETWORK_SHARING_SINCE`).
const PRE_SHARING: PairingProtocol = PairingProtocol {
    version: NETWORK_SHARING_SINCE - 1,
    floor: PROTOCOL_FLOOR,
};

async fn pair_unreviewed(phone: &Phone, server: &ServingServer, name: &str) {
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
    let outcome = phone
        .window
        .confirm_pairing(invite, name.to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        outcome,
        PairingOutcome::Paired {
            name: name.to_owned()
        }
    );
}

async fn pair_reviewed(phone: &Phone, invite: String, name: &str, share_connection_details: bool) {
    let outcome = phone
        .window
        .confirm_pairing_reviewed(
            invite,
            name.to_owned(),
            "Pocket".to_owned(),
            share_connection_details,
        )
        .await;
    assert_eq!(
        outcome,
        PairingOutcome::Paired {
            name: name.to_owned()
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reviewed_pairing_supports_sharing_and_declining_while_unreviewed_stays_private_and_phone_vetoes_studio()
 {
    let studio = ServingServer::start("thin-ns-studio").await;
    let phone = Phone::new();

    // 1. Offline invite preview defaults sharing on for a fresh pairing and
    //    explains disclosure without serving or fetching Studio's reader list.
    let invite = studio
        .invite(vec![Way::Direct(studio.serving_address())])
        .await;
    let InviteReading::Readable { invite: read } = phone.core.read_invite(invite.clone()) else {
        panic!("expected readable invite");
    };
    assert!(read.initial_share_connection_details);
    assert_eq!(read.sharing_toggle_label, "Share connection details");
    assert!(
        read.sharing_note.contains("does not serve")
            && read.sharing_note.contains("never fetches")
            && read
                .sharing_note
                .contains("addresses, interfaces, transports, relays, Tailscale observations"),
        "pairing note should explain inspection disclosures, no serving, and no remote reader fetch: {}",
        read.sharing_note
    );

    // 2. Unreviewed pairing (`confirm_pairing`) stays private even on a
    //    supporting server, and never offers pair-back.
    pair_unreviewed(&phone, &studio, "Studio").await;
    assert!(
        studio.offers().await.is_empty(),
        "iPhone must never offer to pair back"
    );
    let servers = phone
        .servers_until(|s| {
            s.remotes.len() == 1
                && s.remotes[0].network_sharing.effective == EffectiveSharingKind::PrivateLocal
        })
        .await;
    let row = &servers.remotes[0];
    assert!(!row.network_sharing.local_share);
    assert_eq!(row.network_sharing.local_label, "Local sharing: off");
    assert_eq!(
        row.network_sharing.effective_label,
        "Private on this machine"
    );
    // Studio's default Operate invite grants `network:read`, which is shown
    // separately from connection sharing (which stays private on unreviewed pairing).
    assert_eq!(
        row.network_sharing.network_read_label,
        "Network read: allowed"
    );
    assert!(row.network_sharing.network_read_allowed);

    // 3. Studio revokes `network:read` (Observe), then re-grants it and enables
    //    sharing independently. Changing `network:read` never alters sharing,
    //    and the phone's local veto MUST keep effective sharing private at BOTH ends.
    let key = phone.fingerprint();
    studio.grant(&key, PeerGrantPreset::Observe.grant()).await;
    let servers = phone
        .servers_until(|s| !s.remotes[0].network_sharing.network_read_allowed)
        .await;
    assert_eq!(
        servers.remotes[0].network_sharing.network_read_label,
        "Network read: off"
    );
    assert!(!servers.remotes[0].network_sharing.local_share);

    studio
        .grant(
            &key,
            PeerGrant::new(
                [
                    PeerCapability::SessionsRead,
                    PeerCapability::SessionsOperate,
                    PeerCapability::NetworkRead,
                ],
                PostureCeiling::Routine,
            ),
        )
        .await;
    studio.set_peer_network_sharing(&key, true).await;

    let servers = phone
        .servers_until(|s| s.remotes[0].network_sharing.network_read_allowed)
        .await;
    let row = &servers.remotes[0];
    assert_eq!(
        row.network_sharing.network_read_label,
        "Network read: allowed"
    );
    assert!(!row.network_sharing.local_share);
    assert_eq!(
        row.network_sharing.effective,
        EffectiveSharingKind::PrivateLocal,
        "phone veto must keep effective sharing private even when Studio agrees"
    );
    let studio_peer = studio
        .peers()
        .await
        .into_iter()
        .find(|p| p.fingerprint == key)
        .unwrap();
    assert!(
        !studio_peer.network_sharing.is_confirmed_shared(false),
        "Studio must not treat pairing as shared while phone declines"
    );

    // 4. Phone reviews expansion and enables sharing -> both sides converge to Shared.
    let review = phone
        .core
        .review_network_sharing_expansion(vec![row.remote.clone()]);
    assert_eq!(review.eligible_names, vec!["Studio"]);
    assert!(review.local_readers_summary.contains("does not serve"));
    assert!(review.explanation.contains("does not fetch Studio"));
    assert!(review.explanation.contains("Credentials"));

    phone
        .core
        .set_network_sharing(row.remote.clone(), true)
        .await
        .expect("enable sharing");

    let servers = phone
        .servers_until(|s| s.remotes[0].network_sharing.effective == EffectiveSharingKind::Shared)
        .await;
    assert_eq!(servers.remotes[0].network_sharing.effective_label, "Shared");
    assert_eq!(
        servers.remotes[0]
            .network_sharing
            .pending_withdrawal_warning,
        None
    );

    // Confirm Studio also converged to confirmed shared.
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        loop {
            let peer = studio
                .peers()
                .await
                .into_iter()
                .find(|p| p.fingerprint == key)
                .unwrap();
            if peer.network_sharing.is_confirmed_shared(false) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Studio converged to Shared");

    // 5. Re-pairing via reviewed flow where phone declines sharing:
    //    offline preview preserves existing local_share=true, and declining
    //    sets local_share=false and vetoes Studio again.
    let re_invite = studio
        .invite(vec![Way::Direct(studio.serving_address())])
        .await;
    let InviteReading::Readable { invite: re_read } = phone.core.read_invite(re_invite.clone())
    else {
        panic!("expected readable re-invite");
    };
    assert!(
        re_read.initial_share_connection_details,
        "retained re-pairing preview preserves existing local sharing choice"
    );
    pair_reviewed(&phone, re_invite, "Studio", false).await;

    let servers = phone
        .servers_until(|s| {
            !s.remotes[0].network_sharing.local_share
                && s.remotes[0].network_sharing.effective == EffectiveSharingKind::PrivateLocal
        })
        .await;
    assert!(!servers.remotes[0].network_sharing.local_share);

    // 6. Fresh reviewed pairing with sharing accepted on a new phone starts
    //    with local_share=true and reaches PrivateRemote until Studio agrees.
    let phone2 = Phone::new();
    let fresh_invite = studio
        .invite(vec![Way::Direct(studio.serving_address())])
        .await;
    pair_reviewed(&phone2, fresh_invite, "Studio", true).await;
    let servers2 = phone2
        .servers_until(|s| {
            s.remotes[0].network_sharing.local_share
                && s.remotes[0].network_sharing.effective == EffectiveSharingKind::PrivateRemote
        })
        .await;
    assert_eq!(
        servers2.remotes[0].network_sharing.effective_label,
        "Private on Studio"
    );

    phone.shutdown();
    phone2.shutdown();
    studio.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_withdrawal_survives_background_and_restart_without_spontaneous_dial_and_syncs_later()
 {
    let studio = ServingServer::start("thin-ns-offline").await;
    let gate = Gate::open(studio.serving_address()).await;
    let phone = Phone::new();

    // Pair through the gate with reviewed sharing enabled.
    let invite = studio.invite(vec![Way::Direct(gate.address())]).await;
    pair_reviewed(&phone, invite, "Studio", true).await;
    let key = phone.fingerprint();
    studio.set_peer_network_sharing(&key, true).await;

    // Wait for confirmed mutual sharing.
    let servers = phone
        .servers_until(|s| s.remotes[0].network_sharing.effective == EffectiveSharingKind::Shared)
        .await;
    let remote_id = servers.remotes[0].remote.clone();
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        loop {
            let peer = studio
                .peers()
                .await
                .into_iter()
                .find(|p| p.fingerprint == key)
                .unwrap();
            if peer.network_sharing.is_confirmed_shared(false) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Studio confirmed shared before offline transition");

    // Simulate going to background, cutting the network, and withdrawing offline.
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::Background);
    gate.shut_now();

    let dials_before_withdraw = gate.dialled();
    phone
        .core
        .set_network_sharing(remote_id.clone(), false)
        .await
        .expect("offline withdrawal succeeds immediately");

    // Immediately local_share=false, PrivateLocal, and pending withdrawal warning shown.
    let servers = phone
        .servers_until(|s| {
            !s.remotes[0].network_sharing.local_share
                && s.remotes[0]
                    .network_sharing
                    .pending_withdrawal_warning
                    .is_some()
        })
        .await;
    assert_eq!(
        servers.remotes[0].network_sharing.effective,
        EffectiveSharingKind::PrivateLocal
    );
    assert_eq!(
        servers.remotes[0]
            .network_sharing
            .pending_withdrawal_warning
            .as_deref(),
        Some("Studio may still share this pairing until it receives your change.")
    );

    // No spontaneous dial and no viewing demand were triggered by withdrawing offline.
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        gate.dialled(),
        dials_before_withdraw,
        "offline withdrawal must not dial spontaneously"
    );
    assert_eq!(
        phone.core.viewing_mode(&remote_id),
        RemoteViewingMode::Background,
        "offline withdrawal must not add viewing demand"
    );
    assert_eq!(
        servers.remotes[0].connection.validated_backup, None,
        "offline withdrawal must not create standby viewing demand"
    );

    // Simulate iOS background task expiration + process restart.
    phone.core.background_time_expired();
    let phone = phone.relaunched();
    let servers = phone.servers().await;
    assert!(!servers.remotes[0].network_sharing.local_share);
    assert_eq!(
        servers.remotes[0]
            .network_sharing
            .pending_withdrawal_warning
            .as_deref(),
        Some("Studio may still share this pairing until it receives your change."),
        "pending withdrawal warning must survive restart"
    );

    // Reopen the network and let an independent authenticated connection form
    // (explicit foreground wake / normal reconnection, with no session opened).
    gate.open_now();
    phone
        .core
        .report_scene_state("scene-1".to_owned(), AppSceneState::ForegroundActive);
    phone.core.came_to_front();

    // Pending withdrawal clears once Studio acknowledges, Studio stops sharing,
    // and synchronising never adds active viewing demand.
    let servers = phone
        .servers_until(|s| {
            !s.remotes[0].network_sharing.local_share
                && s.remotes[0]
                    .network_sharing
                    .pending_withdrawal_warning
                    .is_none()
        })
        .await;
    assert_eq!(
        servers.remotes[0].network_sharing.effective,
        EffectiveSharingKind::PrivateLocal
    );
    assert_eq!(
        phone.core.viewing_mode(&remote_id),
        RemoteViewingMode::ForegroundIdle,
        "delayed sharing sync must not add active viewing demand"
    );
    assert_eq!(
        servers.remotes[0].connection.validated_backup, None,
        "delayed sharing sync must not maintain a viewing-dependent standby"
    );
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        loop {
            let peer = studio
                .peers()
                .await
                .into_iter()
                .find(|p| p.fingerprint == key)
                .unwrap();
            if !peer.network_sharing.is_confirmed_shared(false)
                && peer.network_sharing.remote_share == Some(false)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Studio received delayed withdrawal and stopped sharing");

    phone.shutdown();
    studio.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_edits_exclude_paused_and_older_servers_and_mixed_build_names_side_to_update() {
    let studio = ServingServer::start("thin-ns-bulk-studio").await;
    let homelab = ServingServer::start("thin-ns-bulk-homelab").await;
    let legacy = ServingServer::start("thin-ns-bulk-legacy")
        .await
        .restarted_speaking(PRE_SHARING)
        .await;
    let phone = Phone::new();

    // Pair Studio and homelab unreviewed (private), and pair legacy with
    // reviewed=true to verify mixed-build clamping to private.
    pair_unreviewed(&phone, &studio, "Studio").await;
    pair_unreviewed(&phone, &homelab, "homelab").await;
    let legacy_invite = legacy
        .invite(vec![Way::Direct(legacy.serving_address())])
        .await;
    pair_reviewed(&phone, legacy_invite, "legacy", true).await;

    // Pause phone on homelab.
    let key = phone.fingerprint();
    homelab
        .grant(&key, PeerGrant::new([], PostureCeiling::Ask))
        .await;

    // Wait for all three rows to reflect their states.
    let servers = phone
        .servers_until(|s| {
            s.remotes.len() == 3
                && s.remotes.iter().any(|r| {
                    r.name == "homelab"
                        && r.network_sharing.effective == EffectiveSharingKind::Paused
                })
                && s.remotes.iter().any(|r| {
                    r.name == "legacy"
                        && r.network_sharing.effective == EffectiveSharingKind::OtherNeedsUpdate
                })
        })
        .await;

    let studio_row = servers.remotes.iter().find(|r| r.name == "Studio").unwrap();
    let homelab_row = servers
        .remotes
        .iter()
        .find(|r| r.name == "homelab")
        .unwrap();
    let legacy_row = servers.remotes.iter().find(|r| r.name == "legacy").unwrap();

    // Mixed-build server stays private and names the side to update without
    // saying "version" or "floor".
    assert!(!legacy_row.network_sharing.local_share);
    assert_eq!(legacy_row.network_sharing.effective_label, "Update legacy");
    let lower = legacy_row.network_sharing.effective_label.to_lowercase();
    assert!(!lower.contains("version") && !lower.contains("floor"));
    assert!(!legacy_row.network_sharing.eligible_for_bulk_enable);

    // Paused server is shown, reports paused network read, and is excluded
    // from bulk enablement.
    assert_eq!(
        homelab_row.network_sharing.network_read_label,
        "Network read: paused"
    );
    assert!(!homelab_row.network_sharing.eligible_for_bulk_enable);
    assert!(studio_row.network_sharing.eligible_for_bulk_enable);

    // Bulk expansion review previews only Studio and explains skipped servers.
    let all_ids = vec![
        studio_row.remote.clone(),
        homelab_row.remote.clone(),
        legacy_row.remote.clone(),
    ];
    let review = phone.core.review_network_sharing_expansion(all_ids.clone());
    assert_eq!(review.eligible_names, vec!["Studio"]);
    assert_eq!(review.eligible_remotes, vec![studio_row.remote.clone()]);
    let excluded = review.excluded_note.expect("excluded note");
    assert!(excluded.contains("homelab (paused)"), "{excluded}");
    assert!(excluded.contains("legacy (update required)"), "{excluded}");

    // Apply bulk enable across all three: only Studio enables; homelab stays
    // paused and private; legacy stays private.
    phone
        .core
        .set_network_sharing_bulk(all_ids.clone(), true)
        .await
        .expect("bulk enable");

    let servers = phone
        .servers_until(|s| {
            s.remotes
                .iter()
                .find(|r| r.name == "Studio")
                .is_some_and(|r| r.network_sharing.local_share)
        })
        .await;
    let homelab_after = servers
        .remotes
        .iter()
        .find(|r| r.name == "homelab")
        .unwrap();
    let legacy_after = servers.remotes.iter().find(|r| r.name == "legacy").unwrap();
    assert!(!homelab_after.network_sharing.local_share);
    assert_eq!(
        homelab_after.network_sharing.effective,
        EffectiveSharingKind::Paused
    );
    assert!(!legacy_after.network_sharing.local_share);
    // Verify homelab peer is still paused on the server (network edits never resume access).
    let homelab_peer = homelab
        .peers()
        .await
        .into_iter()
        .find(|p| p.fingerprint == key)
        .unwrap();
    assert!(homelab_peer.grant.grant().unwrap().is_paused());

    // Bulk withdrawal takes effect immediately without confirmation.
    phone
        .core
        .set_network_sharing_bulk(all_ids, false)
        .await
        .expect("bulk withdraw");
    let servers = phone
        .servers_until(|s| {
            s.remotes
                .iter()
                .find(|r| r.name == "Studio")
                .is_some_and(|r| !r.network_sharing.local_share)
        })
        .await;
    assert!(
        !servers
            .remotes
            .iter()
            .find(|r| r.name == "Studio")
            .unwrap()
            .network_sharing
            .local_share
    );

    // Failure case: setting sharing on a gone remote returns ActError::Gone.
    let err = phone
        .core
        .set_network_sharing("nonexistent-fingerprint".to_owned(), true)
        .await
        .expect_err("gone remote must fail");
    assert!(matches!(err, ActError::Gone { .. }), "got {err:?}");

    // Resuming homelab later preserves its private choice.
    homelab.grant(&key, PeerGrantPreset::Operate.grant()).await;
    let servers = phone
        .servers_until(|s| {
            s.remotes
                .iter()
                .find(|r| r.name == "homelab")
                .is_some_and(|r| r.network_sharing.effective == EffectiveSharingKind::PrivateLocal)
        })
        .await;
    assert!(
        !servers
            .remotes
            .iter()
            .find(|r| r.name == "homelab")
            .unwrap()
            .network_sharing
            .local_share
    );

    phone.shutdown();
    studio.shutdown().await;
    homelab.shutdown().await;
    legacy.shutdown().await;
}

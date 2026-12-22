//! The commands a managed Client sends its Server, held to the Serving side's
//! own route check: the shared commands are what a Peer may ask, and
//! administration is everything a Peer may not.

use std::sync::{Arc, Mutex};

use axum::{Router, extract::Request, routing::any};
use tokio::sync::watch;

use crate::{
    managed_client::Administration,
    protocol::{
        AnswerOfferRequest, InviteRelays, InviteText, IssueInviteRequest, LandingChoice,
        LandingMachine, OfferInviteRequest, PROTOCOL_VERSION, RecentWorkspaceRequest,
        RedeemInviteRequest, RuntimeDescriptor, ServerIdentity, SettingMutation, UpdatePeerRequest,
    },
};

/// The shared commands are those a Peer may ask: each one's route is
/// classed as the API by the Serving side's own route check, so none of
/// them is refused when it runs over a Pairing.
#[tokio::test]
async fn every_shared_command_asks_what_a_peer_may_ask() {
    shaman_client::testing::walk_every_command(|name, asked| {
        assert!(!asked.is_empty(), "{name} asks nothing");
        for (method, uri) in asked {
            assert!(
                super::a_peer_may_ask(&method, &uri),
                "{name} asks {method} {uri}, which a Peer may not"
            );
        }
    })
    .await;
}

/// Everything a Peer may not ask is administration: each administration
/// command's route is one the Serving side's route check refuses a Peer,
/// so none of it belongs among the shared commands.
#[tokio::test]
async fn no_administration_command_asks_what_a_peer_may_ask() {
    let asked = Arc::new(Mutex::new(Vec::<(http::Method, http::Uri)>::new()));
    let recorded = asked.clone();
    let app = Router::new().fallback(any(move |request: Request| {
        recorded
            .lock()
            .expect("the record lock")
            .push((request.method().clone(), request.uri().clone()));
        async { http::StatusCode::NO_CONTENT }
    }));
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind the local Server fixture");
    let address = listener.local_addr().expect("read the fixture address");
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve the local Server fixture");
    });
    let (_descriptor, descriptor) = watch::channel(RuntimeDescriptor::new(
        format!("http://{address}"),
        "administration-fixture-token".to_owned(),
        ServerIdentity {
            instance_id: uuid::Uuid::new_v4(),
            pid: std::process::id(),
            protocol_version: PROTOCOL_VERSION,
            build_identity: "administration-fixture".to_owned(),
        },
    ));
    let administration = Administration::new(crate::runtime::loopback_http_client(), descriptor);
    let id = uuid::Uuid::new_v4();
    let relay = "https://relay.example";
    let invite = || InviteText("invite".to_owned());
    let judge = |name: &str| {
        let asked = std::mem::take(&mut *asked.lock().expect("the record lock"));
        assert!(!asked.is_empty(), "{name} asks nothing");
        for (method, uri) in asked {
            assert!(
                !super::a_peer_may_ask(&method, &uri),
                "{name} asks {method} {uri}, which a Peer may: it is a shared command"
            );
        }
    };

    macro_rules! walk {
        ($($name:literal => $asked:expr),* $(,)?) => {
            $(
                let _ = $asked;
                judge($name);
            )*
        };
    }
    walk![
        "mutate_setting" => administration.mutate_setting(
            SettingMutation::ComposerCollapsePastes { value: None },
        ).await,
        "mark_onboarded" => administration.mark_onboarded().await,
        "remember_landing_choice" => administration.remember_landing_choice(
            &LandingChoice::Machine(LandingMachine::ThisMachine),
        ).await,
        "recent_workspace" => administration.recent_workspace(RecentWorkspaceRequest {
            fallback: std::path::PathBuf::from("home"),
        }).await,
        "issue_invite" => {
            administration.issue_invite(IssueInviteRequest::offering(Vec::new())).await
        },
        "prepare_serving" => administration.prepare_serving().await,
        "serving_standing" => administration.serving_standing().await,
        "offer_invite" => administration.offer_invite(OfferInviteRequest {
            addresses: true,
            relays: InviteRelays::Every,
            wsl: None,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            grant: Default::default(),
        }).await,
        "preview_invite" => administration.preview_invite(invite()).await,
        "redeem_invite" => administration.redeem_invite(RedeemInviteRequest {
            invite: invite(),
            name: None,
            ways: Vec::new(),
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        }).await,
        "list_peers" => administration.list_peers().await,
        "list_remotes" => administration.list_remotes().await,
        "probe_remote" => administration.probe_remote("lab/east").await,
        "update_peer" => {
            administration.update_peer("peer", &UpdatePeerRequest::default()).await
        },
        "remove_peer" => administration.remove_peer("peer").await,
        "remove_remote" => administration.remove_remote("lab/east").await,
        "set_remote_icon" => administration.set_remote_icon("lab/east", "star").await,
        "list_offers" => administration.list_offers().await,
        "answer_offer" => administration.answer_offer(id, AnswerOfferRequest::Decline).await,
        "withdraw_offer" => administration.withdraw_offer(id).await,
        "claim_offer_notice" => administration.claim_offer_notice(id, id).await,
        "list_relays" => administration.list_relays().await,
        "claim_relay_login_needed_notice" => {
            administration.claim_relay_login_needed_notice(relay, id, id).await
        },
        "add_relay" => administration.add_relay(relay.to_owned()).await,
        "list_relay_machines" => administration.list_relay_machines(relay).await,
        "log_in_at_relay" => administration.log_in_at_relay(relay, false).await,
        "follow_relay_login" => administration.follow_relay_login(relay).await,
        "set_relay_serve_through" => administration.set_relay_serve_through(relay, true).await,
        "remove_relay" => administration.remove_relay(relay).await,
    ];
    server.abort();
}

//! A Pairing reaches a Serving Server's own work and never its Remotes
//! (ADR-0105): with `laptop` paired to `workstation` and `workstation` to
//! `attic`, nothing the laptop asks the workstation is carried on to the attic.

use http_body_util::Full;
use hyper::{Request, StatusCode};
use shaman::protocol::PROTOCOL_VERSION;

use super::{
    TestServer,
    pair_back::hostile,
    pairing::{REMOTE, RemoteApi},
};

/// What the workstation calls the attic.
const ATTIC: &str = "attic";

#[tokio::test]
async fn a_peer_reaches_none_of_a_serving_servers_own_remotes_however_it_spells_the_route() {
    let attic = TestServer::start("hop-attic").await;
    let workstation = TestServer::start("hop-workstation").await;
    let laptop = TestServer::start("hop-laptop").await;
    laptop.make_identity_key().await;
    for server in [&attic, &workstation] {
        server.serve().await;
    }
    let invite = attic.invite(vec![attic.way()]).await;
    workstation
        .redeem_as(invite, ATTIC)
        .await
        .expect("pair the workstation with the attic");
    let invite = workstation.invite(vec![workstation.way()]).await;
    laptop
        .redeem_as(invite, REMOTE)
        .await
        .expect("pair the laptop with the workstation");

    // The workstation's own Client reaches the attic, and the laptop's the
    // workstation, so nothing below is refused for want of a way there.
    let own = workstation.server.as_ref().unwrap().descriptor().clone();
    let reached = crate::support::loopback_client()
        .get(format!("{}/v1/remotes/{ATTIC}/v1/sessions", own.base_url))
        .bearer_auth(&own.token)
        .send()
        .await
        .unwrap();
    assert_eq!(reached.status(), StatusCode::OK);
    let api = RemoteApi::of(&laptop);
    let reached = api.get("/v1/sessions").send().await.unwrap();
    assert_eq!(reached.status(), StatusCode::OK);

    // Through the laptop's own Server, as its Client would ask.
    for path in [
        format!("/v1/remotes/{ATTIC}/v1/sessions"),
        format!("/v1/remotes/{ATTIC}/health"),
        format!("/v1/remotes%2f{ATTIC}%2fv1%2fsessions"),
    ] {
        let refused = api.get(&path).send().await.unwrap();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{path}");
    }
    let refused = api
        .post(&format!("/v1/remotes/{ATTIC}/v1/sessions"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);

    // And over a Pairing's connection of its own, on which nothing reads or
    // rewrites what is asked before the workstation does.
    let mut peer = hostile(&laptop, &workstation).await;
    for path in [
        "/v1/remotes".to_owned(),
        format!("/v1/remotes/{ATTIC}/v1/sessions"),
        format!("/v1/remotes/{ATTIC}/v1/session-events"),
        format!("/V1/Remotes/{ATTIC}/v1/sessions"),
        format!("/v1/%72emotes/{ATTIC}/v1/sessions"),
        format!("/v1%2fremotes%2f{ATTIC}%2fv1%2fsessions"),
        format!("/v1%252Fremotes/{ATTIC}/v1/sessions"),
        format!("/v1/sessions/../remotes/{ATTIC}/v1/sessions"),
        format!("/v1/sessions/%2e%2e/remotes/{ATTIC}/v1/sessions"),
        format!("/v1/sessions/%2E%2E%2Fremotes/{ATTIC}/v1/sessions"),
        format!("/v1/./remotes/{ATTIC}/v1/sessions"),
        format!("/v1//remotes/{ATTIC}/v1/sessions"),
        format!("/v1/remotes/{ATTIC}/../{ATTIC}/v1/sessions"),
    ] {
        let (status, body) = peer
            .ask(
                Request::builder()
                    .uri(format!("/v1/pairing/proxy{path}"))
                    .header("x-shaman-protocol-version", PROTOCOL_VERSION)
                    .body(Full::new(axum::body::Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert!(body.is_empty(), "{path} is told nothing: {body:?}");
    }

    for server in [laptop, workstation, attic] {
        server.shutdown().await;
    }
}

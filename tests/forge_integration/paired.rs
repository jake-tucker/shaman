//! What of a Serving Server's Forge Hosts a paired Peer reaches: how they
//! stand, redacted, and the images they serve, with the Serving Server's own
//! credentials — and none of their administration.

use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde_json::json;
use shaman::{protocol::ForgeStatus, server::ServerTimings};

use super::fixture::access_to;
use crate::support::{
    fake_github::{FakeGithub, FakeResponse, Flavor, PNG},
    paired_servers::{HostedServer, REMOTE},
};

const SERVING_TOKEN: &str = "ghp_serving_secret";

fn timings() -> ServerTimings {
    ServerTimings {
        sse_keepalive_interval: Duration::from_millis(50),
        remote_reach_timeout: Duration::from_secs(5),
        ..ServerTimings::default()
    }
}

#[tokio::test]
async fn a_peer_reads_status_and_media_with_the_serving_servers_credentials_and_administers_nothing()
 {
    let api = FakeGithub::start(Flavor::DotCom).await;
    let web = FakeGithub::start(Flavor::DotCom).await;
    api.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "serving-octocat" })),
    );
    web.on_path(
        Method::GET,
        "/user-attachments/assets/shared",
        FakeResponse::png(),
    );
    let access =
        access_to(&api, &[("GH_TOKEN", SERVING_TOKEN)]).with_origin("github.com", web.origin());
    let mut serving =
        HostedServer::start("forge-paired-serving", timings().with_forge(access)).await;
    serving.serve().await;
    // The Peer has no credential of its own, nor any way to reach GitHub.
    let peer = HostedServer::start(
        "forge-paired-peer",
        timings().with_forge(access_to(
            &FakeGithub::unserved(Flavor::DotCom, "http://127.0.0.1:9"),
            &[],
        )),
    )
    .await;
    peer.pair_with(&serving, REMOTE).await;

    let status = peer
        .ask_remote(REMOTE, Method::GET, "/v1/forge/status", None)
        .await;
    assert_eq!(status.status(), StatusCode::OK);
    let body = status.text().await.unwrap();
    assert!(!body.contains(SERVING_TOKEN), "{body}");
    assert!(
        !body.contains("environment") && !body.contains("auth_source"),
        "{body}"
    );
    let status: ForgeStatus = serde_json::from_str(&body).unwrap();
    assert!(status.hosts[0].authenticated);
    assert_eq!(
        status.hosts[0].viewer_login.as_deref(),
        Some("serving-octocat")
    );

    let media = peer
        .ask_remote(
            REMOTE,
            Method::GET,
            "/v1/forge/media?url=https%3A%2F%2Fgithub.com%2Fuser-attachments%2Fassets%2Fshared",
            None,
        )
        .await;
    assert_eq!(media.status(), StatusCode::OK);
    assert_eq!(media.headers()["x-content-type-options"], "nosniff");
    assert_eq!(media.bytes().await.unwrap().as_ref(), PNG);
    assert_eq!(
        web.authorizations(),
        [Some(format!("Bearer {SERVING_TOKEN}"))]
    );

    // The Peer's own Server knows no credential: the Serving Server's never
    // crossed the Pairing.
    let own: ForgeStatus = peer
        .ask(Method::GET, "/v1/forge/status", None)
        .await
        .json()
        .await
        .unwrap();
    assert!(!own.hosts[0].authenticated);

    let asked_of_github = api.requests().len();
    for (method, path, body) in [
        (Method::GET, "/v1/forge/hosts", None),
        (
            Method::PUT,
            "/v1/forge/hosts/github.com/token",
            Some(json!({ "token": "ghp_planted_by_a_peer" })),
        ),
        (
            Method::POST,
            "/v1/forge/hosts/github.com/token/check",
            Some(json!({ "token": "ghp_planted_by_a_peer" })),
        ),
        (Method::DELETE, "/v1/forge/hosts/github.com/token", None),
        (
            Method::PUT,
            "/v1/forge/hosts/github.com",
            Some(json!({ "enabled": false })),
        ),
        (Method::DELETE, "/v1/forge/hosts/github.com", None),
        (Method::POST, "/v1/forge/hosts/github.com/recheck", None),
        (Method::GET, "/v1/%66orge/hosts", None),
    ] {
        let refused = peer
            .ask_remote(REMOTE, method.clone(), path, body.as_ref())
            .await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{method} {path}");
        let said = refused.text().await.unwrap();
        assert!(!said.contains(SERVING_TOKEN), "{method} {path}: {said}");
    }
    assert_eq!(
        api.requests().len(),
        asked_of_github,
        "a refused route reached GitHub"
    );
    // The Serving Server's own Client still administers it.
    let listed = serving.ask(Method::GET, "/v1/forge/hosts", None).await;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed = listed.text().await.unwrap();
    assert!(
        listed.contains("\"auth_source\":\"environment\""),
        "{listed}"
    );
    assert!(!listed.contains("ghp_planted_by_a_peer"));

    peer.shutdown().await;
    serving.shutdown().await;
}

//! What a Peer may do on a Serving Server is what its Grant there allows, and
//! nothing else (ADR-0106): each route takes the Capability it is known by,
//! an Invite and an edit say which a Peer holds, an edit holds at once on
//! what is already open, and neither side's Pairing is touched by any of it.

use std::{collections::BTreeSet, time::Duration};

use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, StatusCode};
use serde_json::{Value, json};
use shaman::protocol::{
    AUTHOR_HEADER, Author, FOR_AGENT_HEADER, IssueInviteRequest, Origin, Peer, PeerCapability,
    PeerGrant, PeerGrantPreset, PeerRefusal, PostureCeiling, RemoteStatus, SessionError,
    SessionErrorCode, SessionId, StatedGrant, UpdatePeerRequest,
};
use shaman_pairing::PairingProtocol;
use tokio::time::timeout;

use shaman::managed_client::ManagedEvent;

use super::super::confirm_replacement;
use super::{
    NEWER_SPEAKING, TestServer, error_code,
    pair_back::{hostile, serving_directly},
    pairing::{REMOTE, RemoteApi, next_catalog_event},
    relay_timings,
};
use crate::support::{
    PROGRESS_DEADLINE,
    serving_connection::{proxied, stated},
};

const READ: &str = "sessions:read";
const OPERATE: &str = "sessions:operate";
const FILES: &str = "filesystem:read";
const USAGE: &str = "usage:read";
const NETWORK: &str = "network:read";
const AGENTS: &str = "agents:remote";
const FORGE: &str = "forge:read";
const FORGE_WRITE: &str = "forge:write";

/// Every route a Peer may ask past the one any may, and the Capability it
/// takes, as the decisions that gave them say (ADR-0106, ADR-0114): one
/// taking two under the first, which a Peer holding neither is refused for.
const ROUTES: [(&str, &[&str]); 8] = [
    (
        READ,
        &[
            "GET /v1/session-events",
            "GET /v1/models",
            "POST /v1/skills",
            "GET /v1/workspaces",
            "GET /v1/attachments/{attachment_id}",
            "HEAD /v1/attachments/{attachment_id}",
            "GET /v1/sessions",
            "GET /v1/sessions/{session_id}",
            "GET /v1/sessions/{session_id}/with-summary",
            "GET /v1/sessions/{session_id}/outline",
            "GET /v1/sessions/{session_id}/watches",
            "GET /v1/sessions/{session_id}/reading",
            "GET /v1/sessions/{session_id}/events",
            "GET /v1/sessions/{session_id}/subagent-tree",
            "GET /v1/sessions/{session_id}/title/proposal",
            "GET /v1/sessions/{session_id}/context",
            "GET /v1/sessions/{session_id}/activities/{activity_id}/diffs",
            "GET /v1/sessions/{session_id}/visuals/{visual_id}",
            "GET /v1/sessions/{session_id}/visuals/{visual_id}/still",
            "GET /v1/sessions/{session_id}/visuals/{visual_id}/document",
            "GET /v1/sessions/{session_id}/visuals/{visual_id}/assets/{content_hash}",
            "GET /v1/sessions/{session_id}/visuals/{visual_id}/export",
            "POST /v1/issues/linked-sessions",
            "POST /v1/pull-requests/linked-sessions",
            "POST /v1/git/working-tree-status",
            "GET /v1/git/stacked-actions/{action_id}/events",
            "POST /v1/git/branch-pr-status",
            "POST /v1/git/resolve-pr",
        ],
    ),
    (
        FORGE,
        &[
            "GET /v1/forge/status",
            "GET /v1/forge/media",
            "POST /v1/composer/references",
            "GET /v1/issues/scopes",
            "POST /v1/issues/list",
            "POST /v1/issues/resolve-url",
            "POST /v1/issues/detail",
            "POST /v1/issues/statuses",
            "POST /v1/issues/comments/list",
            "POST /v1/issues/candidates",
            "POST /v1/issues/templates",
            "GET /v1/issues/saved-views",
            "POST /v1/pull-requests/read",
            "POST /v1/pull-requests/list",
            "POST /v1/pull-requests/ci-logs",
            "POST /v1/workflows/read",
            "POST /v1/pull-requests/statuses",
        ],
    ),
    (
        FORGE_WRITE,
        &[
            "POST /v1/issues/create",
            "POST /v1/issues/update",
            "POST /v1/issues/state",
            "POST /v1/issues/comments",
            "POST /v1/issues/reactions",
            "POST /v1/issues/saved-views",
            "PUT /v1/issues/saved-views/{view_id}",
            "DELETE /v1/issues/saved-views/{view_id}",
        ],
    ),
    (
        FILES,
        &[
            "GET /v1/workspaces/directory",
            "POST /v1/workspaces/resolve",
        ],
    ),
    (
        USAGE,
        &["POST /v1/usage-metrics", "POST /v1/usage-metrics/insights"],
    ),
    (
        NETWORK,
        &[
            "GET /v1/network/topology",
            "GET /v1/network/topology/events",
            "POST /v1/network/topology/connection-details",
        ],
    ),
    (
        OPERATE,
        &[
            "POST /v1/sessions",
            "DELETE /v1/sessions/{session_id}",
            "POST /v1/sessions/{session_id}/agent-selection",
            "POST /v1/sessions/{session_id}/approval-posture",
            "POST /v1/sessions/{session_id}/settlement",
            "POST /v1/sessions/{session_id}/icon",
            "POST /v1/sessions/{session_id}/title",
            "POST /v1/sessions/{session_id}/move",
            "POST /v1/sessions/{session_id}/prompts",
            "POST /v1/sessions/{session_id}/compact",
            "POST /v1/sessions/{session_id}/interrupt",
            "POST /v1/sessions/{session_id}/viewed",
            "POST /v1/sessions/{session_id}/title/proposal",
            "POST /v1/sessions/{session_id}/prompts/{prompt_id}/promote",
            "POST /v1/sessions/{session_id}/prompts/{prompt_id}/cancel",
            "POST /v1/sessions/{session_id}/questionnaires/{id}",
            "POST /v1/sessions/{session_id}/approvals/{id}/decision",
            "POST /v1/attachments",
            "POST /v1/workspaces/icon",
            "POST /v1/workspaces/description",
            "POST /v1/workspaces/sidekick",
            "POST /v1/checkouts/prepare",
            "POST /v1/checkouts/removal-preview",
            "POST /v1/checkouts/remove",
            "PUT /v1/landing-agent-selection",
            "POST /v1/models/refresh",
            "POST /v1/models/warm",
            "POST /v1/skills/refresh",
            "POST /v1/sessions/{session_id}/issues",
            "DELETE /v1/sessions/{session_id}/issues",
            "POST /v1/sessions/{session_id}/pull-requests",
            "DELETE /v1/sessions/{session_id}/pull-requests",
            "PUT /v1/sessions/{session_id}/pull-requests/watch",
            "PUT /v1/sessions/{session_id}/watches",
            "DELETE /v1/sessions/{session_id}/pull-requests/watch",
            "DELETE /v1/sessions/{session_id}/watches",
            "POST /v1/git/checkout-pr",
            "POST /v1/git/generate-commit-message",
            "POST /v1/git/generate-pr-draft",
            "POST /v1/git/stacked-actions",
            "POST /v1/git/stacked-actions/{action_id}/cancel",
        ],
    ),
    (
        AGENTS,
        &[
            "POST /v1/workspaces/clone",
            "POST /v1/brokered-subagents",
            "GET /v1/sessions/{session_id}/brokered-reading",
            "POST /v1/sessions/{session_id}/delegations",
            "PUT /v1/sessions/{session_id}/remote-parent-posture",
            "GET /v1/sessions/{session_id}/brokered-events",
        ],
    ),
];

/// A request of `route`, each segment naming a value given one, as a Peer
/// asks it over its Pairing.
fn asking(route: &str) -> Request<Full<axum::body::Bytes>> {
    let (method, path) = route.split_once(' ').expect("a route names its method");
    let path = path
        .split('/')
        .map(|segment| match segment {
            segment if segment.starts_with('{') => "019a2b3c-4d5e-7f60-8192-a3b4c5d6e7f8",
            segment => segment,
        })
        .collect::<Vec<_>>()
        .join("/");
    proxied(Method::from_bytes(method.as_bytes()).unwrap(), &path)
}

/// `route`, asked in the name of a Sidekick on the Peer.
fn asking_as_a_sidekick(route: &str) -> Request<Full<axum::body::Bytes>> {
    let mut request = asking(route);
    request.headers_mut().insert(
        AUTHOR_HEADER,
        shaman_pairing::author_header(&Author::Sidekick {
            session_id: SessionId::new(),
            title: "Keep the suite green".to_owned(),
        }),
    );
    request
}

/// `route`, asked as the Peer's Server asks for one of its own Agents, as a
/// Sidekick reads, lists and links there (ADR-0112).
fn asking_for_an_agent(route: &str) -> Request<Full<axum::body::Bytes>> {
    let mut request = asking(route);
    request.headers_mut().insert(
        FOR_AGENT_HEADER,
        hyper::header::HeaderValue::from_static("1"),
    );
    request
}

/// That `answer` refuses a Peer for want of the Capability `required`.
fn refused_for(route: &str, (status, body): (StatusCode, axum::body::Bytes), required: &str) {
    assert_eq!(status, StatusCode::FORBIDDEN, "{route}");
    if route.starts_with("HEAD ") {
        assert!(body.is_empty(), "a HEAD is answered with no body");
        return;
    }
    let refusal: Value = serde_json::from_slice(&body)
        .unwrap_or_else(|error| panic!("{route} is refused in words: {error}: {body:?}"));
    assert_eq!(refusal["code"], "peer_capability_required", "{route}");
    assert_eq!(refusal["required_capability"], required, "{route}");
    let said = refusal["message"].as_str().expect("it says why");
    assert!(said.contains("not allowed on that server") || said.contains("not allowed to act"));
}

/// Whether `answer` refuses a Peer for want of any Capability.
fn refused_for_any((status, body): &(StatusCode, axum::body::Bytes)) -> bool {
    *status == StatusCode::FORBIDDEN
        && serde_json::from_slice::<Value>(body)
            .is_ok_and(|refusal| refusal["code"] == "peer_capability_required")
}

/// A workstation Serving directly and a laptop paired with it, holding what
/// its Invite granted.
struct Granted {
    workstation: TestServer,
    laptop: TestServer,
}

impl Granted {
    async fn holding(channel: &str, grant: &PeerGrant) -> Self {
        let servers = Self::unpaired(channel).await;
        servers.pair(grant).await;
        servers
    }

    async fn unpaired(channel: &str) -> Self {
        let workstation = TestServer::start(&format!("{channel}-workstation")).await;
        workstation.serve().await;
        let laptop = TestServer::start(&format!("{channel}-laptop")).await;
        laptop.make_identity_key().await;
        Self {
            workstation,
            laptop,
        }
    }

    /// Pairs the laptop by an Invite granting `grant`.
    async fn pair(&self, grant: &PeerGrant) {
        let invite = self
            .workstation
            .client
            .issue_invite(
                IssueInviteRequest::offering(vec![self.workstation.way()]).granting(grant.clone()),
            )
            .await
            .expect("issue an Invite")
            .invite;
        self.laptop.redeem_as(invite, REMOTE).await.expect("pair");
    }

    /// The laptop, as the workstation lists its Peers.
    async fn peer(&self) -> Peer {
        let mut peers = self.workstation.client.list_peers().await.unwrap();
        assert_eq!(peers.len(), 1, "{peers:?}");
        peers.remove(0)
    }

    async fn update(&self, update: UpdatePeerRequest) -> anyhow::Result<Peer> {
        let peer = self.peer().await;
        self.workstation.client.update_peer(&peer.id, &update).await
    }

    async fn hold(&self, capabilities: &[PeerCapability]) {
        self.update(UpdatePeerRequest::holding(capabilities.iter().copied()))
            .await
            .expect("edit the Peer's Grant");
    }

    /// What the laptop was last told it may do, as it lists the workstation.
    async fn held_by_the_laptop(&self) -> Option<PeerGrant> {
        let mut remotes = self.laptop.client.list_remotes().await.unwrap();
        assert_eq!(remotes.len(), 1);
        remotes.remove(0).grant()
    }

    async fn until_the_laptop_holds(&self, grant: &PeerGrant) {
        timeout(PROGRESS_DEADLINE, async {
            while self.held_by_the_laptop().await.as_ref() != Some(grant) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the laptop never heard it holds {grant:?}"));
    }

    async fn shutdown(self) {
        self.laptop.shutdown().await;
        self.workstation.shutdown().await;
    }
}

fn operate() -> PeerGrant {
    PeerGrantPreset::Operate.grant()
}

fn full() -> PeerGrant {
    PeerGrantPreset::Full.grant()
}

fn paused() -> PeerGrant {
    PeerGrant::new([], PostureCeiling::Routine)
}

#[tokio::test]
async fn a_paused_peer_is_refused_every_route_naming_what_it_takes_and_its_pairing_stands() {
    let named: BTreeSet<&str> = ROUTES
        .iter()
        .flat_map(|(_, routes)| routes.iter().copied())
        .chain(["GET /health"])
        .collect();
    let wire = shaman_pairing_wire_routes();
    assert_eq!(
        named.iter().copied().collect::<Vec<_>>(),
        wire.iter().map(String::as_str).collect::<Vec<_>>(),
        "every route on the Pairing wire is swept"
    );
    assert_eq!(named.len(), 108);

    let servers = Granted::holding("grants-paused", &paused()).await;
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;
    for (capability, routes) in ROUTES {
        for route in routes {
            let answer = peer.ask(asking(route)).await.unwrap();
            refused_for(route, answer, capability);
        }
    }

    // What its Pairing is kept by answers it as ever.
    assert_eq!(peer.health().await.unwrap(), StatusCode::OK);
    let (status, _) = peer.ask(asking("GET /health")).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    let (status, told) = peer.ask_first_line(offered_relays()).await;
    assert_eq!(status, StatusCode::OK);
    let told: Value = serde_json::from_slice(&told).unwrap();
    assert_eq!(told["capabilities"], json!([]));
    assert_eq!(told["posture_ceiling"], "routine");
    // Administration is refused it as it is every Peer, with nothing said.
    let (status, body) = peer.ask(asking("GET /v1/pairing/peers")).await.unwrap();
    assert_eq!((status, body.len()), (StatusCode::FORBIDDEN, 0));

    let health = servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    assert_eq!(
        health.status,
        RemoteStatus::Available,
        "paused is no way a Remote stands"
    );
    servers.shutdown().await;
}

/// The routes of the Session API on the Pairing wire, as its schema holds them.
fn shaman_pairing_wire_routes() -> BTreeSet<String> {
    let schema = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/shaman-pairing-wire/pairing-wire.json");
    let wire: Value =
        serde_json::from_str(&std::fs::read_to_string(schema).expect("read the schema")).unwrap();
    wire["api"].as_object().unwrap().keys().cloned().collect()
}

fn offered_relays() -> Request<Full<axum::body::Bytes>> {
    stated(Method::GET, "/v1/pairing/updates")
}

#[tokio::test]
async fn each_capability_allows_what_takes_it_and_nothing_that_takes_another() {
    let servers = Granted::holding("grants-each", &paused()).await;
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;
    for capability in PeerCapability::ALL {
        servers.hold(&[capability]).await;
        for (takes, routes) in ROUTES {
            // One of each is enough: the sweep above asks every route.
            let route = routes[0];
            // Answered as an event stream, it goes on until it is let go.
            let request = if route.ends_with("/session-events") {
                asking(routes[1])
            } else {
                asking(route)
            };
            let answer = peer.ask(request).await.unwrap();
            if takes == capability.wire_name() {
                assert!(!refused_for_any(&answer), "{capability:?} allows {route}");
            } else {
                refused_for(route, answer, takes);
            }
        }
    }
    servers.shutdown().await;
}

#[tokio::test]
async fn a_peers_sidekick_acts_only_where_the_peer_may_operate_and_its_agents_may_act() {
    use PeerCapability::{AgentsRemote, SessionsOperate, SessionsRead};

    const SHARED: [&str; 6] = [
        "POST /v1/sessions/{session_id}/prompts",
        "POST /v1/sessions/{session_id}/interrupt",
        "POST /v1/sessions/{session_id}/settlement",
        "POST /v1/sessions/{session_id}/move",
        "POST /v1/sessions/{session_id}/questionnaires/{id}",
        "POST /v1/workspaces/description",
    ];
    let servers = Granted::holding("grants-sidekick", &paused()).await;
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;

    servers.hold(&[SessionsRead, SessionsOperate]).await;
    for route in SHARED {
        let as_user = peer.ask(asking(route)).await.unwrap();
        assert!(!refused_for_any(&as_user), "its user may {route}");
        let as_sidekick = peer.ask(asking_as_a_sidekick(route)).await.unwrap();
        refused_for(route, as_sidekick, AGENTS);
    }

    servers.hold(&[SessionsRead, AgentsRemote]).await;
    for route in SHARED {
        let as_sidekick = peer.ask(asking_as_a_sidekick(route)).await.unwrap();
        refused_for(route, as_sidekick, OPERATE);
    }

    servers.hold(&[SessionsOperate, AgentsRemote]).await;
    for route in SHARED {
        let as_sidekick = peer.ask(asking_as_a_sidekick(route)).await.unwrap();
        assert!(!refused_for_any(&as_sidekick), "its Sidekick may {route}");
    }
    servers.shutdown().await;
}

/// `route` asked with `body`, as a Peer asks it over its Pairing.
fn asking_with(route: &str, body: &Value) -> Request<Full<axum::body::Bytes>> {
    let mut request = asking(route);
    request.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        "application/json".parse().unwrap(),
    );
    *request.body_mut() = Full::new(serde_json::to_vec(body).unwrap().into());
    request
}

/// An Observe Peer reads Sessions and nothing of GitHub, which takes
/// Capabilities of its own (ADR-0114); Operate gives both of them.
#[tokio::test]
async fn an_observing_peer_reads_sessions_and_is_refused_github() {
    let servers = Granted::holding("grants-observe-forge", &PeerGrantPreset::Observe.grant()).await;
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;
    for (takes, routes) in ROUTES {
        if takes != FORGE && takes != FORGE_WRITE {
            continue;
        }
        for route in routes {
            refused_for(route, peer.ask(asking(route)).await.unwrap(), takes);
        }
    }
    let read = peer.ask(asking("GET /v1/sessions")).await.unwrap();
    assert!(!refused_for_any(&read), "it reads sessions");

    servers
        .update(UpdatePeerRequest {
            grant: PeerGrantPreset::Operate.grant().into(),
            ..UpdatePeerRequest::default()
        })
        .await
        .expect("edit the Peer's Grant");
    for (takes, routes) in ROUTES {
        if takes != FORGE && takes != FORGE_WRITE {
            continue;
        }
        let answer = peer.ask(asking(routes[0])).await.unwrap();
        assert!(!refused_for_any(&answer), "Operate allows {}", routes[0]);
    }
    servers.shutdown().await;
}

/// What acts on a Session, or reads a Worktree, through what GitHub holds
/// takes the Session's Capability and GitHub's both; taking a link or a Watch
/// back reads nothing of GitHub, and takes operating alone.
#[tokio::test]
async fn a_route_acting_on_a_session_through_github_takes_both_capabilities() {
    use PeerCapability::{ForgeRead, SessionsOperate, SessionsRead};

    const OPERATING: [&str; 5] = [
        "POST /v1/sessions/{session_id}/issues",
        "POST /v1/sessions/{session_id}/pull-requests",
        "PUT /v1/sessions/{session_id}/pull-requests/watch",
        "PUT /v1/sessions/{session_id}/watches",
        "POST /v1/git/checkout-pr",
    ];
    const READING: [&str; 2] = ["POST /v1/git/branch-pr-status", "POST /v1/git/resolve-pr"];
    const TAKING_BACK: [&str; 4] = [
        "DELETE /v1/sessions/{session_id}/issues",
        "DELETE /v1/sessions/{session_id}/pull-requests",
        "DELETE /v1/sessions/{session_id}/pull-requests/watch",
        "DELETE /v1/sessions/{session_id}/watches",
    ];
    let servers = Granted::holding("grants-forge-both", &paused()).await;
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;

    servers.hold(&[SessionsRead, SessionsOperate]).await;
    for route in OPERATING.iter().chain(&READING) {
        refused_for(route, peer.ask(asking(route)).await.unwrap(), FORGE);
    }
    for route in TAKING_BACK {
        let answer = peer.ask(asking(route)).await.unwrap();
        assert!(!refused_for_any(&answer), "operating takes back {route}");
    }

    servers.hold(&[ForgeRead]).await;
    for route in OPERATING {
        refused_for(route, peer.ask(asking(route)).await.unwrap(), OPERATE);
    }
    for route in READING {
        refused_for(route, peer.ask(asking(route)).await.unwrap(), READ);
    }

    servers
        .hold(&[SessionsRead, SessionsOperate, ForgeRead])
        .await;
    for route in OPERATING.iter().chain(&READING) {
        let answer = peer.ask(asking(route)).await.unwrap();
        assert!(!refused_for_any(&answer), "both allow {route}");
    }
    servers.shutdown().await;
}

/// A stacked git action takes changing GitHub only for what of it reaches
/// GitHub: a push and a pull request opened, never a commit alone; and an
/// issue filed for a Session takes operating it beside (ADR-0114).
#[tokio::test]
async fn what_reaches_github_of_an_act_takes_changing_github() {
    use PeerCapability::{ForgeRead, ForgeWrite, SessionsOperate, SessionsRead};

    let servers = Granted::holding("grants-forge-acts", &paused()).await;
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;
    let directory = tempfile::tempdir().unwrap();
    let acting = |action: &str| json!({ "directory": directory.path(), "action": action });
    let stacked = "POST /v1/git/stacked-actions";

    servers
        .hold(&[SessionsRead, SessionsOperate, ForgeRead])
        .await;
    for action in [
        "push",
        "create_pr",
        "commit_push",
        "commit_push_pr",
        "a_later_one",
    ] {
        let answer = peer
            .ask(asking_with(stacked, &acting(action)))
            .await
            .unwrap();
        refused_for(stacked, answer, FORGE_WRITE);
    }
    let committing = peer
        .ask(asking_with(stacked, &acting("commit")))
        .await
        .unwrap();
    assert!(!refused_for_any(&committing), "a commit reaches no GitHub");

    let filing = "POST /v1/issues/create";
    let issue = |session_id: Option<SessionId>| {
        json!({
            "scope": { "tracker": "github", "host": "github.com", "site": "", "scope": "o/r" },
            "title": "Steady the widget",
            "body": "",
            "labels": [],
            "assignees": [],
            "session_id": session_id,
        })
    };
    servers.hold(&[SessionsRead, ForgeRead, ForgeWrite]).await;
    let for_a_session = peer
        .ask(asking_with(filing, &issue(Some(SessionId::new()))))
        .await
        .unwrap();
    refused_for(filing, for_a_session, OPERATE);
    let alone = peer.ask(asking_with(filing, &issue(None))).await.unwrap();
    assert!(
        !refused_for_any(&alone),
        "an issue filed alone takes no session"
    );

    servers
        .hold(&[SessionsRead, SessionsOperate, ForgeRead, ForgeWrite])
        .await;
    for action in ["push", "commit_push_pr"] {
        let answer = peer
            .ask(asking_with(stacked, &acting(action)))
            .await
            .unwrap();
        assert!(!refused_for_any(&answer), "{action}");
    }
    servers.shutdown().await;
}

/// What a Sidekick on the Peer changes here through the Peer's own Server,
/// linking or watching a pull request or an issue, takes its Agents' being let
/// act beside operating; what it reads takes reading alone, as its user's
/// reading does (ADR-0112).
#[tokio::test]
async fn a_peers_agent_changes_links_only_where_its_agents_may_act_and_reads_as_its_user_does() {
    use PeerCapability::{AgentsRemote, ForgeRead, SessionsOperate, SessionsRead};

    const LINKS: [&str; 8] = [
        "POST /v1/sessions/{session_id}/pull-requests",
        "DELETE /v1/sessions/{session_id}/pull-requests",
        "PUT /v1/sessions/{session_id}/pull-requests/watch",
        "PUT /v1/sessions/{session_id}/watches",
        "DELETE /v1/sessions/{session_id}/pull-requests/watch",
        "DELETE /v1/sessions/{session_id}/watches",
        "POST /v1/sessions/{session_id}/issues",
        "DELETE /v1/sessions/{session_id}/issues",
    ];
    const READS: [&str; 5] = [
        "POST /v1/pull-requests/read",
        "POST /v1/pull-requests/list",
        "POST /v1/pull-requests/ci-logs",
        "POST /v1/workflows/read",
        "POST /v1/issues/list",
    ];
    let servers = Granted::holding("grants-agent-links", &paused()).await;
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;

    servers
        .hold(&[SessionsRead, SessionsOperate, ForgeRead])
        .await;
    for route in LINKS {
        let as_user = peer.ask(asking(route)).await.unwrap();
        assert!(!refused_for_any(&as_user), "its user may {route}");
        let for_an_agent = peer.ask(asking_for_an_agent(route)).await.unwrap();
        refused_for(route, for_an_agent, AGENTS);
    }
    for route in READS {
        let for_an_agent = peer.ask(asking_for_an_agent(route)).await.unwrap();
        assert!(
            !refused_for_any(&for_an_agent),
            "its Agents may read {route}"
        );
    }

    servers.hold(&[SessionsRead, ForgeRead, AgentsRemote]).await;
    for route in LINKS {
        let for_an_agent = peer.ask(asking_for_an_agent(route)).await.unwrap();
        refused_for(route, for_an_agent, OPERATE);
    }

    servers
        .hold(&[SessionsOperate, ForgeRead, AgentsRemote])
        .await;
    for route in LINKS {
        let for_an_agent = peer.ask(asking_for_an_agent(route)).await.unwrap();
        assert!(!refused_for_any(&for_an_agent), "its Agents may {route}");
    }
    servers.shutdown().await;
}

/// What changes GitHub, asked for one of the Peer's Agents, takes its Agents'
/// being let act beside changing GitHub, as changing a Session does; what
/// reads GitHub so takes reading it alone (ADR-0112, ADR-0114).
#[tokio::test]
async fn a_peers_agent_changes_github_only_where_its_agents_may_act() {
    use PeerCapability::{AgentsRemote, ForgeRead, ForgeWrite, SessionsRead};

    let servers = Granted::holding("grants-agent-forge-writes", &paused()).await;
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;
    servers.hold(&[SessionsRead, ForgeRead, ForgeWrite]).await;
    for (takes, routes) in ROUTES {
        if takes != FORGE_WRITE {
            continue;
        }
        for route in routes {
            let as_user = peer.ask(asking(route)).await.unwrap();
            assert!(!refused_for_any(&as_user), "its user may {route}");
            let for_an_agent = peer.ask(asking_for_an_agent(route)).await.unwrap();
            refused_for(route, for_an_agent, AGENTS);
        }
    }
    let reading = "POST /v1/issues/list";
    let read = peer.ask(asking_for_an_agent(reading)).await.unwrap();
    assert!(
        !refused_for_any(&read),
        "its Agents read GitHub as its user does"
    );

    servers
        .hold(&[SessionsRead, ForgeRead, ForgeWrite, AgentsRemote])
        .await;
    for (takes, routes) in ROUTES {
        if takes != FORGE_WRITE {
            continue;
        }
        for route in routes {
            let for_an_agent = peer.ask(asking_for_an_agent(route)).await.unwrap();
            assert!(!refused_for_any(&for_an_agent), "its Agents may {route}");
        }
    }
    servers.shutdown().await;
}

#[tokio::test]
async fn an_invite_grants_what_it_says_and_operating_where_it_says_nothing() {
    let servers = Granted::unpaired("grants-invite").await;
    let invite = servers
        .workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![
            servers.workstation.way(),
        ]))
        .await
        .expect("issue an Invite saying nothing of what it grants");
    servers
        .laptop
        .redeem_as(invite.invite, REMOTE)
        .await
        .expect("pair");
    assert_eq!(
        servers.peer().await.grant.grant(),
        Some(PeerGrantPreset::Operate.unreviewed_grant())
    );
    assert_eq!(
        servers.held_by_the_laptop().await,
        Some(PeerGrantPreset::Operate.unreviewed_grant()),
        "the laptop is told as it enrolls, without implicit network:read"
    );

    // Enrolled again by another Invite, it holds what that one grants, wider
    // and then narrower.
    for grant in [full(), PeerGrantPreset::Observe.grant()] {
        let invite = servers
            .workstation
            .client
            .issue_invite(
                IssueInviteRequest::offering(vec![servers.workstation.way()])
                    .granting(grant.clone()),
            )
            .await
            .expect("issue an Invite")
            .invite;
        confirm_replacement(
            &servers.laptop.client,
            shaman::protocol::RedeemInviteRequest::unreviewed(
                invite,
                Some(format!("{REMOTE}-{}", grant.summary().len())),
                vec![],
                false,
            ),
        )
        .await
        .expect("pair again");
        let expected = PeerGrant::new(
            grant
                .capabilities()
                .iter()
                .copied()
                .filter(|cap| *cap != PeerCapability::NetworkRead),
            grant.posture_ceiling(),
        );
        assert_eq!(servers.peer().await.grant.grant(), Some(expected));
    }

    // What this build knows nothing of is granted to no one.
    for request in [
        json!({ "ways": [servers.workstation.way()], "capabilities": ["terminal:open"] }),
        json!({ "ways": [servers.workstation.way()], "posture_ceiling": "supervised" }),
    ] {
        let descriptor = servers
            .workstation
            .server
            .as_ref()
            .unwrap()
            .descriptor()
            .clone();
        let refused = crate::support::loopback_client()
            .post(format!("{}/v1/pairing/invites", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{request}");
        let refused: SessionError = refused.json().await.unwrap();
        assert_eq!(refused.code, SessionErrorCode::InvalidCommand);
    }
    servers.shutdown().await;
}

#[tokio::test]
async fn a_grant_is_edited_whole_or_not_at_all_told_the_peer_and_kept_by_both() {
    let mut servers = Granted::holding("grants-edit", &operate()).await;
    // Held in view by a Client of the laptop's reading it, the workstation
    // tells the laptop of each edit as it is made.
    let mut catalog = servers
        .laptop
        .client
        .for_origin(Origin::Remote(REMOTE.to_owned()))
        .subscribe_catalog();
    next_catalog_event(&mut catalog).await;

    let lowered = servers
        .update(UpdatePeerRequest {
            grant: StatedGrant {
                capabilities: None,
                posture_ceiling: Some(PostureCeiling::Ask),
            },
            ..UpdatePeerRequest::default()
        })
        .await
        .expect("lower the ceiling alone");
    let expected = PeerGrant::new(
        PeerGrantPreset::Operate
            .unreviewed_grant()
            .capabilities()
            .iter()
            .copied(),
        PostureCeiling::Ask,
    );
    assert_eq!(lowered.grant.grant(), Some(expected.clone()));
    servers.until_the_laptop_holds(&expected).await;

    let nothing = servers.update(UpdatePeerRequest::default()).await;
    assert_eq!(
        error_code(&nothing.expect_err("an edit says what to change")),
        SessionErrorCode::InvalidCommand
    );
    let unknown = servers
        .update(UpdatePeerRequest {
            grant: StatedGrant {
                capabilities: Some(vec![PeerCapability::SessionsRead, PeerCapability::Unknown]),
                posture_ceiling: Some(PostureCeiling::Unrestricted),
            },
            ..UpdatePeerRequest::default()
        })
        .await;
    assert_eq!(
        error_code(&unknown.expect_err("no Capability goes by that name")),
        SessionErrorCode::InvalidCommand
    );
    assert_eq!(
        servers.peer().await.grant.grant(),
        Some(expected.clone()),
        "nothing of a refused edit is made"
    );
    let missing = servers
        .workstation
        .client
        .update_peer("0000", &UpdatePeerRequest::holding(Vec::new()))
        .await;
    assert_eq!(
        error_code(&missing.expect_err("no such Peer")),
        SessionErrorCode::PeerNotFound
    );

    // Each side keeps it: the workstation what it granted, and the laptop what
    // it was last told, read before anything is asked of the workstation.
    drop(catalog);
    servers.workstation.restart().await;
    assert_eq!(servers.peer().await.grant.grant(), Some(expected.clone()));
    servers.laptop.restart().await;
    assert_eq!(servers.held_by_the_laptop().await, Some(expected.clone()));
    let revision = servers.peer().await.grant_revision;
    let pause = UpdatePeerRequest {
        expected_revision: Some(revision),
        ..UpdatePeerRequest::holding([])
    };
    let paused = servers.update(pause.clone()).await.unwrap();
    assert_eq!(paused.saved_grant, Some(expected.clone()));
    assert!(paused.grant.grant().unwrap().is_paused());
    servers.workstation.restart().await;
    let restored = servers.peer().await;
    assert_eq!(restored.saved_grant, Some(expected.clone()));
    assert_eq!(restored.grant_revision, paused.grant_revision);
    let resumed = servers
        .update(UpdatePeerRequest {
            expected_revision: Some(restored.grant_revision),
            grant: expected.clone().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(resumed.saved_grant, None);
    assert!(servers.update(pause).await.is_err());
    assert_eq!(servers.peer().await.grant.grant(), Some(expected));
    servers.shutdown().await;
}

/// What is added to a Grant or removed from it changes what the Peer holds as
/// the Server makes the edit, so another hand's, made in between or at once,
/// stands.
#[tokio::test]
async fn an_edit_in_part_changes_what_is_held_by_then_and_undoes_no_other() {
    use PeerCapability::{AgentsRemote, SessionsRead, UsageRead};

    let adding = |capability| UpdatePeerRequest {
        add_capabilities: vec![capability],
        ..UpdatePeerRequest::default()
    };
    let removing = |capability| UpdatePeerRequest {
        remove_capabilities: vec![capability],
        ..UpdatePeerRequest::default()
    };
    let servers = Granted::holding(
        "grants-in-part",
        &PeerGrant::new([SessionsRead, AgentsRemote], PostureCeiling::Routine),
    )
    .await;

    // One hand reads the Peer, another takes its Agents away, and the first
    // adds what it came to add.
    let read = servers.peer().await.grant.grant().unwrap();
    assert!(read.allows(AgentsRemote));
    servers.update(removing(AgentsRemote)).await.unwrap();
    let edited = servers.update(adding(UsageRead)).await.unwrap();
    assert_eq!(
        edited.grant.grant(),
        Some(PeerGrant::new(
            [SessionsRead, UsageRead],
            PostureCeiling::Routine
        )),
        "its Agents are not given back"
    );

    // As many at once are each made.
    servers.hold(&[SessionsRead]).await;
    let others = PeerCapability::ALL
        .into_iter()
        .filter(|capability| *capability != SessionsRead)
        .collect::<Vec<_>>();
    let edits = others
        .iter()
        .map(|capability| adding(*capability))
        .chain([removing(SessionsRead)])
        .map(|edit| servers.update(edit));
    for edited in futures_util::future::join_all(edits).await {
        edited.expect("each is made");
    }
    let held = PeerGrant::new(others, PostureCeiling::Routine);
    assert_eq!(servers.peer().await.grant.grant(), Some(held.clone()));

    for contradicting in [
        UpdatePeerRequest {
            add_capabilities: vec![SessionsRead],
            ..UpdatePeerRequest::holding([UsageRead])
        },
        UpdatePeerRequest {
            remove_capabilities: vec![UsageRead],
            ..UpdatePeerRequest::holding([UsageRead])
        },
        UpdatePeerRequest {
            remove_capabilities: vec![SessionsRead],
            ..adding(SessionsRead)
        },
        adding(PeerCapability::Unknown),
        removing(PeerCapability::Unknown),
    ] {
        let refused = servers.update(contradicting.clone()).await;
        assert_eq!(
            error_code(&refused.expect_err("it is refused")),
            SessionErrorCode::InvalidCommand,
            "{contradicting:?}"
        );
    }
    assert_eq!(servers.peer().await.grant.grant(), Some(held));
    servers.shutdown().await;
}

/// Peers enrolled before there were Grants held all there was, and hold it
/// still, by name: what there was then, and no Capability added since
/// (ADR-0114).
#[tokio::test]
async fn a_peer_enrolled_before_grants_holds_everything_written_out() {
    let mut servers = Granted::holding("grants-upgrade", &operate()).await;
    servers
        .workstation
        .restart_having_stored("peers.json", |stored| {
            for peer in stored.as_array_mut().unwrap() {
                let peer = peer.as_object_mut().unwrap();
                peer.remove("capabilities").expect("it was stored");
                peer.remove("posture_ceiling").expect("it was stored");
            }
        })
        .await;

    let before_grants = PeerGrant::new(
        [
            PeerCapability::SessionsRead,
            PeerCapability::SessionsOperate,
            PeerCapability::FilesystemRead,
            PeerCapability::UsageRead,
            PeerCapability::AgentsRemote,
        ],
        PostureCeiling::Unrestricted,
    );
    assert_eq!(servers.peer().await.grant.grant(), Some(before_grants));
    let stored: Value = serde_json::from_slice(
        &std::fs::read(servers.workstation.config.data_dir().join("peers.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        stored[0]["capabilities"],
        json!([READ, OPERATE, FILES, USAGE, AGENTS]),
        "so a Capability added later is not among them"
    );
    assert_eq!(stored[0]["posture_ceiling"], "unrestricted");
    servers.shutdown().await;
}

#[tokio::test]
async fn a_server_paired_back_may_operate_whatever_the_first_pairing_granted() {
    let (workstation, laptop) = serving_directly("grants-pair-back").await;
    let servers = Granted {
        workstation,
        laptop,
    };
    let invite = servers
        .workstation
        .client
        .issue_invite(
            IssueInviteRequest::offering(vec![servers.workstation.way()]).granting(full()),
        )
        .await
        .unwrap()
        .invite;
    servers
        .laptop
        .redeem_offering(invite)
        .await
        .expect("pair, offering to pair back");
    servers.workstation.accept_offer().await;
    servers
        .laptop
        .wait_for_remote(RemoteStatus::Available)
        .await;

    let enrolled = timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(peer) = servers.laptop.client.list_peers().await.unwrap().pop() {
                return peer;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the workstation pairs back");
    assert_eq!(
        enrolled.grant.grant(),
        Some(PeerGrantPreset::Operate.unreviewed_grant())
    );
    assert_eq!(
        servers.peer().await.grant.grant(),
        Some(PeerGrantPreset::Full.unreviewed_grant())
    );
    let mut forward = hostile(&servers.laptop, &servers.workstation).await;
    let mut reverse = hostile(&servers.workstation, &servers.laptop).await;
    let autonomous = "POST /v1/brokered-subagents";
    assert!(!refused_for_any(
        &forward.ask(asking(autonomous)).await.unwrap()
    ));
    refused_for(
        autonomous,
        reverse.ask(asking(autonomous)).await.unwrap(),
        AGENTS,
    );
    let operate = "POST /v1/sessions/{session_id}/interrupt";
    assert!(!refused_for_any(
        &reverse.ask(asking(operate)).await.unwrap()
    ));
    servers.shutdown().await;
}

/// What an open stream brings next: whether it ended, past whatever it said
/// before.
async fn ends(mut body: hyper::body::Incoming) {
    timeout(PROGRESS_DEADLINE, async {
        while let Some(frame) = body.frame().await {
            frame.expect("the stream ends as one that has no more to say");
        }
    })
    .await
    .expect("the stream ends as what it takes is taken away");
}

#[tokio::test]
async fn losing_a_capability_ends_the_streams_that_take_it_and_nothing_else() {
    let servers = Granted::holding("grants-teardown", &full()).await;
    let api = RemoteApi::of(&servers.laptop);
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;
    let catalog = peer.open(asking("GET /v1/session-events")).await;
    let mut telling = peer.open(offered_relays()).await;
    let mut told = async || -> Value {
        let mut line = Vec::new();
        while !line.ends_with(b"\n") {
            let frame = timeout(PROGRESS_DEADLINE, telling.frame())
                .await
                .expect("told in time")
                .expect("the telling goes on")
                .expect("over the connection as it stands");
            line.extend_from_slice(&frame.into_data().unwrap());
        }
        serde_json::from_slice(&line).unwrap()
    };
    assert_eq!(
        told().await["capabilities"].as_array().unwrap().len(),
        PeerGrantPreset::Full
            .unreviewed_grant()
            .capabilities()
            .len()
    );

    // One that takes something else goes on past an edit, which is told.
    servers
        .hold(&[PeerCapability::SessionsRead, PeerCapability::UsageRead])
        .await;
    assert_eq!(told().await["capabilities"], json!([READ, USAGE]));

    servers.hold(&[PeerCapability::UsageRead]).await;
    ends(catalog).await;
    assert_eq!(
        told().await["capabilities"],
        json!([USAGE]),
        "over the very connection the stream ended on"
    );
    let refused = api.get("/v1/sessions").send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);

    // Given back within a moment of being taken, it is told all the same: the
    // laptop may have been refused between the two.
    servers.hold(&[]).await;
    servers.hold(&[PeerCapability::UsageRead]).await;
    let mut after = told().await;
    if after["capabilities"] == json!([]) {
        after = told().await;
    }
    assert_eq!(after["capabilities"], json!([USAGE]));
    servers.shutdown().await;
}

/// A Client of the laptop's reading the workstation through the laptop's own
/// Server: refused its Sessions it hears so once, the workstation never
/// reading as out of reach, and reads on as soon as they are allowed, told of
/// no recovery.
#[tokio::test]
async fn a_client_refused_a_remotes_sessions_waits_in_silence_and_reads_on_once_allowed() {
    let servers = Granted::holding("grants-parked", &full()).await;
    let mut catalog = servers
        .laptop
        .client
        .for_origin(Origin::Remote(REMOTE.to_owned()))
        .subscribe_catalog();
    assert!(matches!(
        next_catalog_event(&mut catalog).await,
        Some(ManagedEvent::SessionCatalogReconciled(_))
    ));

    for round in ["once", "and again"] {
        let before = servers.peer().await.grant.grant().unwrap();
        servers.hold(&[]).await;
        let forbidden = loop {
            match next_catalog_event(&mut catalog).await {
                // The stream ending is a drop until the workstation says why.
                Some(ManagedEvent::Recovering(_)) => {}
                event => break event,
            }
        };
        let Some(ManagedEvent::RemoteForbidden(PeerRefusal {
            code,
            message,
            required,
            ..
        })) = forbidden
        else {
            panic!("the Client is told it may not, {round}: {forbidden:?}");
        };
        assert_eq!(code, SessionErrorCode::PeerCapabilityRequired);
        assert_eq!(required, Some(PeerCapability::SessionsRead));
        assert_eq!(message, PeerCapability::SessionsRead.refusal());

        let paused = servers.peer().await;
        assert!(paused.connected);
        assert_eq!(paused.saved_grant.as_ref(), Some(&before));
        assert!(paused.grant.grant().unwrap().is_paused());
        assert!(
            timeout(Duration::from_millis(250), catalog.next())
                .await
                .is_err(),
            "nothing more is said of it, {round}"
        );
        let remote = servers
            .laptop
            .client
            .list_remotes()
            .await
            .unwrap()
            .remove(0);
        assert_eq!(remote.status, RemoteStatus::Available);
        assert!(!remote.allows(PeerCapability::SessionsRead));

        servers.hold(before.capabilities()).await;
        assert!(servers.peer().await.saved_grant.is_none());
        let resumed = next_catalog_event(&mut catalog).await;
        assert!(
            matches!(resumed, Some(ManagedEvent::SessionCatalogReconciled(_))),
            "it reads on, {round}: {resumed:?}"
        );
    }
    drop(catalog);
    servers.shutdown().await;
}

/// A Serving Server of a release before Grants says nothing of them, and one
/// newer than this build may grant what it does not know: either is worked
/// with, and neither says which release it is (ADR-0078).
#[tokio::test]
async fn a_newer_side_still_speaking_is_told_its_grant_and_refused_by_it() {
    let workstation = TestServer::with_timings(
        "grants-newer-workstation",
        shaman::server::ServerTimings {
            pairing_protocol: NEWER_SPEAKING,
            ..relay_timings()
        },
    )
    .await;
    workstation.serve().await;
    let laptop = TestServer::start("grants-newer-laptop").await;
    assert_eq!(laptop.timings.pairing_protocol, PairingProtocol::CURRENT);
    let servers = Granted {
        workstation,
        laptop,
    };
    servers.pair(&PeerGrantPreset::Observe.grant()).await;

    assert_eq!(
        servers.held_by_the_laptop().await,
        Some(PeerGrantPreset::Observe.grant())
    );
    let refused = RemoteApi::of(&servers.laptop)
        .post("/v1/usage-metrics")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    let refused: SessionError = refused.json().await.expect("decode the refusal");
    assert_eq!(refused.required_capability, Some(PeerCapability::UsageRead));
    for word in ["version", "floor"] {
        assert!(!refused.message.contains(word), "{}", refused.message);
    }
    servers.shutdown().await;
}

/// Git read in a directory a Peer names is what lies there, which takes
/// browsing this machine's directories; read in a Session's own place it is
/// that Session's, which reading Sessions allows (ADR-0114).
#[tokio::test]
async fn a_peer_reads_git_where_a_session_works_and_browses_to_read_it_anywhere_else() {
    use PeerCapability::{FilesystemRead, ForgeRead, SessionsOperate, SessionsRead};

    const NAMING: [&str; 3] = [
        "POST /v1/git/working-tree-status",
        "POST /v1/git/branch-pr-status",
        "POST /v1/git/resolve-pr",
    ];
    let servers = Granted::holding("grants-named-directory", &full()).await;
    let worked_in = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    super::pairing::RemoteApi::of(&servers.laptop)
        .begin_session(worked_in.path())
        .await;
    let mut peer = hostile(&servers.laptop, &servers.workstation).await;
    let naming = |directory: &std::path::Path| json!({ "directory": directory, "reference": "#1", "refresh": false });

    servers
        .hold(&[SessionsRead, SessionsOperate, ForgeRead])
        .await;
    for route in NAMING {
        let answer = peer
            .ask(asking_with(route, &naming(elsewhere.path())))
            .await
            .unwrap();
        refused_for(route, answer, FILES);
        let answer = peer
            .ask(asking_with(route, &naming(worked_in.path())))
            .await
            .unwrap();
        assert!(!refused_for_any(&answer), "a session's own place: {route}");
    }

    servers
        .hold(&[SessionsRead, ForgeRead, FilesystemRead])
        .await;
    for route in NAMING {
        let answer = peer
            .ask(asking_with(route, &naming(elsewhere.path())))
            .await
            .unwrap();
        assert!(!refused_for_any(&answer), "browsing allows {route}");
    }
    servers.shutdown().await;
}

#[tokio::test]
async fn directed_pairing_sharing_requires_mutual_agreement_and_survives_pause_and_stale_acks() {
    use shaman_pairing::{
        NetworkSharingSyncRequest, NetworkSharingSyncResponse, PAIRING_NETWORK_SHARING_PATH,
    };

    let servers = Granted::holding("grants-sharing-mutual", &full()).await;
    let peers = servers.workstation.client.list_peers().await.unwrap();
    let peer_id = peers[0].id.clone();

    // 1. Starts private at both ends even with Full grant.
    assert!(!peers[0].network_sharing.local_share);
    assert!(!peers[0].network_sharing.is_confirmed_shared(false));
    let remotes = servers.laptop.client.list_remotes().await.unwrap();
    assert!(!remotes[0].network_sharing.local_share);
    assert!(!remotes[0].network_sharing.is_confirmed_shared(false));

    // 2. Peer cannot invoke loopback administration sharing routes.
    let mut hostile_peer = hostile(&servers.laptop, &servers.workstation).await;
    let (status, body) = hostile_peer
        .ask(asking_with(
            &format!("PUT /v1/pairing/peers/{peer_id}/network-sharing"),
            &json!({ "share": true }),
        ))
        .await
        .unwrap();
    assert_eq!((status, body.len()), (StatusCode::FORBIDDEN, 0));
    let (status, body) = hostile_peer
        .ask(asking_with(
            &format!("PUT /v1/pairing/remotes/{REMOTE}/network-sharing"),
            &json!({ "share": true }),
        ))
        .await
        .unwrap();
    assert_eq!((status, body.len()), (StatusCode::FORBIDDEN, 0));

    // 3. Workstation enables sharing -> laptop still vetoes until it also agrees.
    let peer = servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, true)
        .await
        .unwrap();
    assert!(peer.network_sharing.local_share);
    assert!(!peer.network_sharing.is_confirmed_shared(false));

    // Trigger an independent connection from laptop -> workstation so pairing
    // updates flow without viewing.
    servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let remotes = servers.laptop.client.list_remotes().await.unwrap();
        if remotes[0].network_sharing.remote_share == Some(true) {
            assert!(!remotes[0].network_sharing.local_share);
            assert!(!remotes[0].network_sharing.is_confirmed_shared(false));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "laptop did not observe workstation sharing choice: {:?}",
            remotes[0].network_sharing
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // 4. Laptop enables sharing -> confirmed mutual agreement at both ends.
    let remote = servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, true)
        .await
        .unwrap();
    assert!(remote.network_sharing.local_share);
    servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let remotes = servers.laptop.client.list_remotes().await.unwrap();
        let peers = servers.workstation.client.list_peers().await.unwrap();
        if remotes[0].network_sharing.is_confirmed_shared(false)
            && peers[0].network_sharing.is_confirmed_shared(false)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "mutual sharing did not converge: laptop={:?}, workstation={:?}",
            remotes[0].network_sharing,
            peers[0].network_sharing
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // 5. Pausing suspends effective sharing while preserving choices; editing
    //    sharing never resumes access; resuming restores confirmed sharing.
    servers.hold(&[]).await;
    let peers = servers.workstation.client.list_peers().await.unwrap();
    assert!(peers[0].grant.grant().unwrap().is_paused());
    assert!(peers[0].network_sharing.local_share);
    assert!(!peers[0].network_sharing.is_confirmed_shared(true));
    // Toggling sharing off & back on while paused keeps the peer paused.
    let peer = servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, false)
        .await
        .unwrap();
    assert!(peer.grant.grant().unwrap().is_paused());
    let peer = servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, true)
        .await
        .unwrap();
    assert!(peer.grant.grant().unwrap().is_paused());
    // Resume -> confirmed agreement restored once synced.
    servers.hold(PeerGrantPreset::Full.capabilities()).await;
    servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let peers = servers.workstation.client.list_peers().await.unwrap();
        if peers[0].network_sharing.is_confirmed_shared(false) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "resumed peer did not restore confirmed sharing: {:?}",
            peers[0].network_sharing
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // 6. Stale peer_seq cannot resurrect withdrawn consent on workstation.
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, false)
        .await
        .unwrap();
    servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let peers = servers.workstation.client.list_peers().await.unwrap();
        if peers[0].network_sharing.remote_share == Some(false) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let stale_body = serde_json::to_vec(&NetworkSharingSyncRequest {
        peer_share: true,
        peer_seq: 1,
        ack_serving_seq: 0,
    })
    .unwrap();
    let mut stale_req = stated(Method::POST, PAIRING_NETWORK_SHARING_PATH);
    stale_req.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    *stale_req.body_mut() = Full::new(axum::body::Bytes::from(stale_body));
    let (status, resp_bytes) = hostile_peer.ask(stale_req).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    let resp: NetworkSharingSyncResponse = serde_json::from_slice(&resp_bytes).unwrap();
    assert!(resp.ack_peer_seq >= 2);
    let peers = servers.workstation.client.list_peers().await.unwrap();
    assert_eq!(peers[0].network_sharing.remote_share, Some(false));
    assert!(!peers[0].network_sharing.is_confirmed_shared(false));

    servers.shutdown().await;
}

#[tokio::test]
async fn offline_withdrawal_persists_without_dialling_and_syncs_on_next_connection() {
    use shaman_protocol::{RedeemInviteRequest, Way};

    let mut servers = Granted::holding("grants-sharing-offline", &full()).await;
    let peer_id = servers.workstation.client.list_peers().await.unwrap()[0]
        .id
        .clone();

    // Establish confirmed mutual sharing.
    servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, true)
        .await
        .unwrap();
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, true)
        .await
        .unwrap();
    servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let remotes = servers.laptop.client.list_remotes().await.unwrap();
        let peers = servers.workstation.client.list_peers().await.unwrap();
        if remotes[0].network_sharing.is_confirmed_shared(false)
            && peers[0].network_sharing.is_confirmed_shared(false)
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // Withdraw locally on laptop while idle (no active session/viewer): takes
    // effect locally immediately and persists pending withdrawal without dialling.
    let withdrawn = servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, false)
        .await
        .unwrap();
    assert!(!withdrawn.network_sharing.local_share);
    assert!(!withdrawn.network_sharing.is_confirmed_shared(false));
    assert!(withdrawn.network_sharing.has_pending_withdrawal());

    // Confirm no spontaneous dial informed workstation while idle, and verify
    // the local withdrawal and pending warning survive a REAL server restart!
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let peers_before = servers.workstation.client.list_peers().await.unwrap();
    assert_eq!(
        peers_before[0].network_sharing.remote_share,
        Some(true),
        "laptop must not dial just to synchronise an offline withdrawal"
    );

    servers.laptop.restart().await;
    let after_restart = servers.laptop.client.list_remotes().await.unwrap();
    assert!(
        !after_restart[0].network_sharing.local_share,
        "local withdrawal must persist across server restart"
    );
    assert!(
        after_restart[0].network_sharing.has_pending_withdrawal(),
        "pending withdrawal warning must persist across server restart"
    );
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let peers_after_restart = servers.workstation.client.list_peers().await.unwrap();
    assert_eq!(
        peers_after_restart[0].network_sharing.remote_share,
        Some(true),
        "restarting laptop must not dial workstation just to synchronise sharing"
    );

    // Next independent connection carries the withdrawal and clears the warning.
    servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let remotes = servers.laptop.client.list_remotes().await.unwrap();
        let peers = servers.workstation.client.list_peers().await.unwrap();
        if !remotes[0].network_sharing.has_pending_withdrawal()
            && peers[0].network_sharing.remote_share == Some(false)
            && !peers[0].network_sharing.is_confirmed_shared(false)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "withdrawal did not sync on independent connection: laptop={:?}, workstation={:?}",
            remotes[0].network_sharing,
            peers[0].network_sharing
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // Confirming a replacement under a new name preserves both sharing choices.
    let fingerprint = servers.laptop.client.list_remotes().await.unwrap()[0]
        .fingerprint
        .clone();
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, true)
        .await
        .unwrap();
    let invite = servers
        .workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            servers.workstation.serving_address(),
        )]))
        .await
        .unwrap();
    let renamed = "workstation-renamed";
    confirm_replacement(
        &servers.laptop.client,
        RedeemInviteRequest::unreviewed(invite.invite, Some(renamed.into()), vec![], false),
    )
    .await
    .unwrap();
    let remotes = servers.laptop.client.list_remotes().await.unwrap();
    assert_eq!(remotes.len(), 1);
    assert_eq!(remotes[0].name, renamed);
    assert_eq!(remotes[0].fingerprint, fingerprint);
    assert!(remotes[0].network_sharing.local_share);
    servers
        .laptop
        .client
        .set_remote_network_sharing(renamed, false)
        .await
        .unwrap();
    let remotes = servers.laptop.client.list_remotes().await.unwrap();
    assert!(!remotes[0].network_sharing.local_share);
    // Retained peer on workstation preserved its local_share == true across re-enroll.
    let peers = servers.workstation.client.list_peers().await.unwrap();
    assert!(
        peers[0].network_sharing.local_share,
        "retained peer must preserve sharing choice on re-enrollment"
    );
    // Removing the peer and re-enrolling starts fresh (private).
    servers
        .workstation
        .client
        .remove_peer(&peer_id)
        .await
        .unwrap();
    let fresh_invite = servers
        .workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            servers.workstation.serving_address(),
        )]))
        .await
        .unwrap();
    confirm_replacement(
        &servers.laptop.client,
        RedeemInviteRequest::unreviewed(
            fresh_invite.invite,
            Some("workstation-fresh".into()),
            vec![],
            false,
        ),
    )
    .await
    .unwrap();
    let fresh_peers = servers.workstation.client.list_peers().await.unwrap();
    assert_eq!(
        fresh_peers[0].network_sharing,
        shaman_protocol::NetworkSharingState::default(),
        "removed peer re-enrolling fresh must start private"
    );

    servers.shutdown().await;
}

#[tokio::test]
async fn one_sided_repairing_in_either_direction_resets_remote_agreement_and_preserves_veto() {
    use shaman_protocol::{RedeemInviteRequest, Way};

    async fn wait_for_shared(servers: &Granted) {
        servers.laptop.client.probe_remote(REMOTE).await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let remotes = servers.laptop.client.list_remotes().await.unwrap();
            let peers = servers.workstation.client.list_peers().await.unwrap();
            if remotes[0].network_sharing.is_confirmed_shared(false)
                && peers[0].network_sharing.is_confirmed_shared(false)
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "did not converge to shared: laptop={:?}, workstation={:?}",
                remotes[0].network_sharing,
                peers[0].network_sharing
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    // --- Mirror Case A: laptop removes workstation while workstation is offline,
    //     workstation keeps the peer record (with high remote_seq), then laptop
    //     re-pairs fresh. Both sides must agree on Private and later seq 1/2
    //     choices from laptop must NOT be ignored as stale! ---
    let mut servers = Granted::holding("grants-sharing-repair-a", &full()).await;
    let peer_id = servers.workstation.client.list_peers().await.unwrap()[0]
        .id
        .clone();

    // Advance laptop's seq to 3 (on -> off -> on) so workstation holds remote_seq = 3.
    servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, true)
        .await
        .unwrap();
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, true)
        .await
        .unwrap();
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, false)
        .await
        .unwrap();
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, true)
        .await
        .unwrap();
    wait_for_shared(&servers).await;
    assert_eq!(
        servers.workstation.client.list_peers().await.unwrap()[0]
            .network_sharing
            .remote_seq,
        3
    );

    // Stop workstation so laptop's removal cannot notify workstation (one-sided removal).
    servers.workstation.stop_running().await;
    let removal = servers.laptop.client.remove_remote(REMOTE).await.unwrap();
    assert!(!removal.acknowledged);
    servers.workstation.start_again().await;
    assert_eq!(
        servers.workstation.client.list_peers().await.unwrap().len(),
        1
    );

    // Laptop re-pairs fresh with workstation.
    let invite = servers
        .workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            servers.workstation.serving_address(),
        )]))
        .await
        .unwrap();
    servers
        .laptop
        .client
        .redeem_invite(RedeemInviteRequest {
            invite: invite.invite,
            name: Some(REMOTE.to_owned()),
            ways: Vec::new(),
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .unwrap();

    // Workstation preserved its local_share=true, but reset remote_share/remote_seq.
    // On next connection, laptop's fresh default (false, seq 0) vetoes cleanly!
    servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let peers = servers.workstation.client.list_peers().await.unwrap();
        let remotes = servers.laptop.client.list_remotes().await.unwrap();
        if peers[0].network_sharing.remote_share == Some(false)
            && !peers[0].network_sharing.is_confirmed_shared(false)
            && !remotes[0].network_sharing.is_confirmed_shared(false)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "mirror case A did not converge to private: laptop={:?}, workstation={:?}",
            remotes[0].network_sharing,
            peers[0].network_sharing
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // Laptop enabling (seq 1) then withdrawing (seq 2) must BOTH be accepted
    // by workstation (not ignored as stale behind old seq 3!).
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, true)
        .await
        .unwrap();
    wait_for_shared(&servers).await;
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, false)
        .await
        .unwrap();
    assert!(
        servers.laptop.client.list_remotes().await.unwrap()[0]
            .network_sharing
            .has_pending_withdrawal()
    );
    servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let peers = servers.workstation.client.list_peers().await.unwrap();
        let remotes = servers.laptop.client.list_remotes().await.unwrap();
        if peers[0].network_sharing.remote_share == Some(false)
            && !peers[0].network_sharing.is_confirmed_shared(false)
            && !remotes[0].network_sharing.has_pending_withdrawal()
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "laptop withdrawal after one-sided re-pair failed: laptop={:?}, workstation={:?}",
            remotes[0].network_sharing,
            peers[0].network_sharing
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    servers.shutdown().await;

    // --- Mirror Case B: workstation removes laptop while laptop keeps the
    //     remote (with high remote_seq), then laptop re-pairs with workstation.
    //     Both sides must agree on Private! ---
    let servers = Granted::holding("grants-sharing-repair-b", &full()).await;
    let peer_id = servers.workstation.client.list_peers().await.unwrap()[0]
        .id
        .clone();
    servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, true)
        .await
        .unwrap();
    servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, false)
        .await
        .unwrap();
    servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, true)
        .await
        .unwrap();
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, true)
        .await
        .unwrap();
    wait_for_shared(&servers).await;
    assert_eq!(
        servers.laptop.client.list_remotes().await.unwrap()[0]
            .network_sharing
            .remote_seq,
        3
    );

    // Workstation removes laptop; laptop keeps its remote record.
    servers
        .workstation
        .client
        .remove_peer(&peer_id)
        .await
        .unwrap();
    let invite = servers
        .workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            servers.workstation.serving_address(),
        )]))
        .await
        .unwrap();
    confirm_replacement(
        &servers.laptop.client,
        RedeemInviteRequest {
            invite: invite.invite,
            name: Some("workstation-repaired".to_owned()),
            ways: Vec::new(),
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        },
    )
    .await
    .unwrap();

    // Laptop preserved local_share=true, but reset remote_share/remote_seq on
    // all aliases for workstation. On next connection, workstation's fresh
    // default (false, seq 0) vetoes cleanly!
    servers
        .laptop
        .client
        .probe_remote("workstation-repaired")
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let remotes = servers.laptop.client.list_remotes().await.unwrap();
        let peers = servers.workstation.client.list_peers().await.unwrap();
        if remotes.iter().all(|r| {
            r.network_sharing.remote_share == Some(false)
                && !r.network_sharing.is_confirmed_shared(false)
        }) && !peers[0].network_sharing.is_confirmed_shared(false)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "mirror case B did not converge to private: laptop={remotes:?}, workstation={peers:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    servers.shutdown().await;
}

#[tokio::test]
async fn identity_replacement_unsupported_peer_and_server_boundary_stale_acks() {
    use shaman_client_model::paired_peers::{EffectiveSharingStatus, PresentedNetworkSharing};
    use shaman_pairing::{
        NetworkSharingSyncRequest, PAIRING_NETWORK_SHARING_PATH, PAIRING_PROTOCOL_HEADER,
    };
    use shaman_protocol::{NETWORK_SHARING_SINCE, RedeemInviteRequest, Way};

    let servers = Granted::holding("grants-sharing-edge", &full()).await;
    let peer_id = servers.workstation.client.list_peers().await.unwrap()[0]
        .id
        .clone();

    // 1. Server-boundary stale & out-of-range acks must never clear a pending
    //    withdrawal on the serving side.
    servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, true)
        .await
        .unwrap();
    servers
        .laptop
        .client
        .set_remote_network_sharing(REMOTE, true)
        .await
        .unwrap();
    servers.laptop.client.probe_remote(REMOTE).await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if servers.workstation.client.list_peers().await.unwrap()[0]
            .network_sharing
            .is_confirmed_shared(false)
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // Workstation withdraws locally (local_seq = 2, acked_local_seq = 1).
    let withdrawn = servers
        .workstation
        .client
        .set_peer_network_sharing(&peer_id, false)
        .await
        .unwrap();
    assert!(withdrawn.network_sharing.has_pending_withdrawal());

    let mut hostile_peer = hostile(&servers.laptop, &servers.workstation).await;
    for bad_ack in [1u64, 99u64] {
        let body = serde_json::to_vec(&NetworkSharingSyncRequest {
            peer_share: true,
            peer_seq: 1,
            ack_serving_seq: bad_ack,
        })
        .unwrap();
        let mut req = stated(Method::POST, PAIRING_NETWORK_SHARING_PATH);
        req.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        );
        *req.body_mut() = Full::new(axum::body::Bytes::from(body));
        let (status, _) = hostile_peer.ask(req).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        let peer_now = &servers.workstation.client.list_peers().await.unwrap()[0];
        assert!(
            peer_now.network_sharing.has_pending_withdrawal(),
            "ack_serving_seq={bad_ack} must NOT clear pending withdrawal"
        );
    }

    // Exact ack_serving_seq = 2 clears pending withdrawal.
    let body = serde_json::to_vec(&NetworkSharingSyncRequest {
        peer_share: true,
        peer_seq: 1,
        ack_serving_seq: 2,
    })
    .unwrap();
    let mut req = stated(Method::POST, PAIRING_NETWORK_SHARING_PATH);
    req.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    *req.body_mut() = Full::new(axum::body::Bytes::from(body));
    let (status, _) = hostile_peer.ask(req).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    let peer_now = &servers.workstation.client.list_peers().await.unwrap()[0];
    assert!(!peer_now.network_sharing.has_pending_withdrawal());

    // 2. Older-build / unsupported peer speaking < NETWORK_SHARING_SINCE:
    //    workstation marks remote_supported = Some(false) and presents
    //    "Update <peer>" without saying "version" or "floor".
    let mut old_req = stated(Method::GET, "/health");
    old_req.headers_mut().insert(
        PAIRING_PROTOCOL_HEADER,
        axum::http::HeaderValue::from_str(&(NETWORK_SHARING_SINCE - 1).to_string()).unwrap(),
    );
    let (status, _) = hostile_peer.ask(old_req).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    let old_peer = &servers.workstation.client.list_peers().await.unwrap()[0];
    assert_eq!(old_peer.network_sharing.remote_supported, Some(false));
    let presented = PresentedNetworkSharing::of(&old_peer.network_sharing, &old_peer.name, false);
    assert_eq!(
        presented.effective,
        EffectiveSharingStatus::OtherNeedsUpdate
    );
    assert_eq!(
        presented.effective_label,
        format!("Update {}", old_peer.name)
    );
    assert!(!presented.status_line.to_lowercase().contains("version"));
    assert!(!presented.status_line.to_lowercase().contains("floor"));

    // 3. Identity replacement: rotating workstation's identity clears enrolled
    //    peers; re-enrolling against the new identity starts completely private.
    servers
        .workstation
        .client
        .administration()
        .rotate_identity()
        .await
        .unwrap();
    assert!(
        servers
            .workstation
            .client
            .list_peers()
            .await
            .unwrap()
            .is_empty(),
        "identity replacement must clear prior enrolled peers"
    );
    let new_invite = servers
        .workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            servers.workstation.serving_address(),
        )]))
        .await
        .unwrap();
    servers
        .laptop
        .client
        .redeem_invite(RedeemInviteRequest {
            invite: new_invite.invite,
            name: Some("workstation-new-id".to_owned()),
            ways: Vec::new(),
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .unwrap();
    let new_peers = servers.workstation.client.list_peers().await.unwrap();
    assert_eq!(
        new_peers[0].network_sharing,
        shaman_protocol::NetworkSharingState::default(),
        "pairing with a replacement identity must start completely private"
    );
    let new_remote = servers
        .laptop
        .client
        .list_remotes()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "workstation-new-id")
        .unwrap();
    assert!(
        !new_remote.network_sharing.local_share
            && new_remote.network_sharing.local_seq == 0
            && new_remote.network_sharing.acked_local_seq == 0
            && !new_remote.network_sharing.is_confirmed_shared(false),
        "laptop must not inherit old identity's sharing state on replacement identity: {:?}",
        new_remote.network_sharing
    );

    servers.shutdown().await;
}

async fn start_serving_server(channel: &str) -> TestServer {
    let server = TestServer::start(channel).await;
    server.serve().await;
    server
}

/// Phase 3 (#1292): Ordinary fresh supported pairing starts with Operate
/// (`network:read`) and sharing on; offline preview works; authenticated
/// `prepare_invite` returns actual proposed access and both sharing choices
/// before commit; cancelling leaves the invite unspent and existing
/// permissions intact; committing with reviewed choices confirms mutual
/// agreement immediately.
#[tokio::test]
async fn pairing_review_prepare_cancel_and_commit_with_mutual_sharing() {
    use shaman::protocol::{RedeemInviteRequest, Way};

    let workstation = start_serving_server("review-fresh-studio").await;
    let laptop = TestServer::start("review-fresh-mac").await;

    // 1. Studio creates a reviewed invite starting with Operate + sharing on.
    let issued = workstation
        .client
        .issue_invite(
            IssueInviteRequest::offering(vec![Way::Direct(workstation.serving_address())])
                .with_reviewed_sharing(true, false, false),
        )
        .await
        .expect("issue reviewed invite");

    // 2. Mac previews offline without spending the invite.
    let preview = laptop
        .client
        .preview_invite(issued.invite.clone())
        .await
        .expect("offline invite preview succeeds");
    assert!(!preview.ways.is_empty());

    // 3. Mac runs authenticated Prepare: sees actual proposed access and both
    //    sharing choices before commit.
    let prepared = laptop
        .client
        .prepare_invite(shaman::protocol::PrepareInviteRequest {
            invite: issued.invite.clone(),
            ways: Vec::new(),
        })
        .await
        .expect("authenticated prepare succeeds");
    assert!(prepared.supports_network_sharing_review);
    assert!(!prepared.retained_identity);
    assert_eq!(prepared.serving_share, Some(true));
    assert!(prepared.initial_local_share);
    assert!(
        prepared
            .grant
            .grant()
            .expect("proposed grant present")
            .reads_network(),
        "ordinary fresh reviewed pairing proposes network:read"
    );

    let admin = laptop.client.administration();
    let request = shaman::protocol::PrepareInviteRequest {
        invite: issued.invite.clone(),
        ways: preview.ways.clone(),
    };
    let first = admin.verify_invite(request.clone()).await.unwrap();
    let second = laptop
        .client
        .administration()
        .verify_invite(request)
        .await
        .unwrap();
    assert_eq!(first.terms, prepared);
    assert_ne!(first.reference, second.reference);
    assert!(admin.release_invite(first.reference).await.unwrap());
    assert!(!admin.release_invite(first.reference).await.unwrap());
    assert!(admin.release_invite(second.reference).await.unwrap());

    // 4. Cancelling after Prepare leaves the invite unspent and zero peers/remotes.
    assert!(workstation.client.list_peers().await.unwrap().is_empty());
    assert!(laptop.client.list_remotes().await.unwrap().is_empty());

    // The same invite can still be prepared and committed after cancellation.
    let prepared_again = laptop
        .client
        .prepare_invite(shaman::protocol::PrepareInviteRequest {
            invite: issued.invite.clone(),
            ways: Vec::new(),
        })
        .await
        .expect("cancelled prepare leaves invite unspent");
    assert_eq!(prepared_again.serving_share, Some(true));

    // 5. Commit with reviewed sharing ON -> both sides immediately confirm Shared.
    let fresh = admin
        .verify_invite(shaman::protocol::PrepareInviteRequest {
            invite: issued.invite.clone(),
            ways: vec![],
        })
        .await
        .unwrap();
    let confirmation = RedeemInviteRequest {
        invite: issued.invite,
        name: Some("studio".to_owned()),
        ways: vec![],
        pair_back: false,
        network_sharing: Some(true),
        network_sharing_reviewed: true,
        acked_serving_share: prepared_again.serving_share,
        pair_back_grant: None,
        pair_back_network_sharing: None,
        pair_back_reviewed: false,
    };
    let mut abandoned = confirmation.clone();
    abandoned.ways = preview.ways;
    assert!(
        admin
            .accept_review(first.reference, abandoned)
            .await
            .is_err()
    );
    let missing = admin
        .confirmation_status(first.reference)
        .await
        .unwrap_err()
        .downcast::<SessionError>()
        .unwrap();
    assert_eq!(missing.code, SessionErrorCode::InvalidCommand);
    assert!(workstation.client.list_peers().await.unwrap().is_empty());
    let descriptor = laptop.server.as_ref().unwrap().descriptor();
    // Discard the local reply without decoding even the acceptance bit.
    drop(
        crate::support::loopback_client()
            .post(format!(
                "{}/v1/pairing/invites/confirm",
                descriptor.base_url
            ))
            .bearer_auth(&descriptor.token)
            .json(&shaman::protocol::ConfirmInviteReview {
                reference: fresh.reference,
                request: confirmation.clone(),
            })
            .send()
            .await
            .unwrap(),
    );
    // Recover from the private ID alone, through another HTTP request.
    let shaman::protocol::InviteCompletion::Saved(remote) =
        admin.confirmation_status(fresh.reference).await.unwrap()
    else {
        panic!("expected durable pairing")
    };
    assert!(
        admin
            .accept_review(fresh.reference, confirmation)
            .await
            .is_err()
    );
    assert!(admin.confirmation_status(fresh.reference).await.is_ok());
    assert!(!admin.release_invite(fresh.reference).await.unwrap());
    assert!(remote.grant().unwrap().reads_network());
    assert!(remote.network_sharing.is_confirmed_shared(false));

    let peers = workstation.client.list_peers().await.unwrap();
    assert_eq!(peers.len(), 1);
    assert!(peers[0].grant.grant().unwrap().reads_network());
    assert!(peers[0].network_sharing.is_confirmed_shared(false));

    laptop.shutdown().await;
    workstation.shutdown().await;
}

/// Phase 3 (#1292): Retained identity preserves existing network choices
/// (including keeping a previously paused peer from gaining `network:read` or
/// sharing from fresh invite defaults) while ordinary grant replacement still
/// applies.
#[tokio::test]
async fn pairing_review_retained_identity_and_paused_peer_gain_no_default_access() {
    use shaman::protocol::{RedeemInviteRequest, Way};

    let workstation = start_serving_server("review-retained-studio").await;
    let laptop = TestServer::start("review-retained-mac").await;

    // 1. Pair initially via unreviewed invite (private, no network:read).
    let first_invite = workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            workstation.serving_address(),
        )]))
        .await
        .unwrap();
    laptop
        .client
        .redeem_invite(RedeemInviteRequest::unreviewed(
            first_invite.invite,
            Some("studio".to_owned()),
            Vec::new(),
            false,
        ))
        .await
        .unwrap();
    let peer_id = workstation.client.list_peers().await.unwrap()[0].id.clone();

    // Pause the peer on Studio.
    workstation
        .client
        .update_peer(&peer_id, &shaman::protocol::UpdatePeerRequest::holding([]))
        .await
        .unwrap();

    // 2. Studio issues a fresh ordinary reviewed invite (Operate + sharing on
    //    defaults, NOT explicitly overridden).
    let second_invite = workstation
        .client
        .issue_invite(
            IssueInviteRequest::offering(vec![Way::Direct(workstation.serving_address())])
                .with_reviewed_sharing(true, false, false),
        )
        .await
        .unwrap();

    // 3. Mac prepares: sees retained_identity = true, initial_local_share = false,
    //    serving_share = Some(false), and proposed grant has ordinary Operate
    //    WITHOUT network:read!
    let prepared = laptop
        .client
        .prepare_invite(shaman::protocol::PrepareInviteRequest {
            invite: second_invite.invite.clone(),
            ways: Vec::new(),
        })
        .await
        .unwrap();
    assert!(prepared.retained_identity);
    assert_eq!(prepared.existing_local_share, Some(false));
    assert!(!prepared.initial_local_share);
    assert_eq!(prepared.serving_share, Some(false));
    let proposed = prepared.grant.grant().unwrap();
    assert!(
        proposed.allows(shaman::protocol::PeerCapability::SessionsOperate),
        "ordinary grant replacement still restores Operate"
    );
    assert!(
        !proposed.reads_network(),
        "previously paused peer must gain no network:read from fresh invite defaults"
    );

    // 4. Commit without changing sharing -> ordinary Operate restored, no network:read, private.
    let remote = confirm_replacement(
        &laptop.client,
        RedeemInviteRequest {
            invite: second_invite.invite,
            name: Some("studio-2".to_owned()),
            ways: Vec::new(),
            pair_back: false,
            network_sharing: Some(prepared.initial_local_share),
            network_sharing_reviewed: true,
            acked_serving_share: prepared.serving_share,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        },
    )
    .await
    .unwrap();
    assert!(remote.allows(shaman::protocol::PeerCapability::SessionsOperate));
    assert!(!remote.allows(shaman::protocol::PeerCapability::NetworkRead));
    assert!(!remote.network_sharing.local_share);
    assert!(!remote.network_sharing.is_confirmed_shared(false));

    let peer = workstation
        .client
        .list_peers()
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert!(!peer.grant.grant().unwrap().reads_network());
    assert!(!peer.network_sharing.local_share);
    assert!(!peer.network_sharing.is_confirmed_shared(false));

    laptop.shutdown().await;
    workstation.shutdown().await;
}

/// Phase 3 (#1292): Mixed releases and unreviewed creation stay private
/// through subsequent upgrades in BOTH upgrade orders (server-first and
/// client-first), leaving no defaults waiting to activate.
#[tokio::test]
async fn pairing_review_mixed_releases_stay_private_across_both_upgrade_orders() {
    use shaman::protocol::{RedeemInviteRequest, Way};
    use shaman_pairing::PairingProtocol;

    let legacy_protocol = PairingProtocol {
        version: shaman::protocol::PAIRING_SHARING_REVIEW_SINCE - 1,
        floor: shaman::protocol::PROTOCOL_FLOOR,
    };

    // Order A: New server (v162) + Old client (v161), then upgrade client to v162.
    {
        let studio = start_serving_server("review-mixed-a-studio").await;
        let mut mac = TestServer::start("review-mixed-a-mac").await;
        mac.timings.pairing_protocol = legacy_protocol;
        mac.restart().await;

        let issued = studio
            .client
            .issue_invite(
                IssueInviteRequest::offering(vec![Way::Direct(studio.serving_address())])
                    .with_reviewed_sharing(true, false, false),
            )
            .await
            .unwrap();
        mac.client
            .redeem_invite(RedeemInviteRequest::unreviewed(
                issued.invite,
                Some("studio".to_owned()),
                Vec::new(),
                false,
            ))
            .await
            .unwrap();

        let peer = studio.client.list_peers().await.unwrap().pop().unwrap();
        assert!(!peer.grant.grant().unwrap().reads_network());
        assert!(!peer.network_sharing.local_share);

        // Upgrade Mac to current protocol and restart; pairing stays private.
        mac.timings.pairing_protocol = PairingProtocol::CURRENT;
        mac.restart().await;
        let remote = mac.client.list_remotes().await.unwrap().pop().unwrap();
        assert!(!remote.allows(shaman::protocol::PeerCapability::NetworkRead));
        assert!(!remote.network_sharing.local_share);
        let peer_after = studio.client.list_peers().await.unwrap().pop().unwrap();
        assert!(!peer_after.grant.grant().unwrap().reads_network());
        assert!(!peer_after.network_sharing.local_share);

        mac.shutdown().await;
        studio.shutdown().await;
    }

    // Order B: Old server (v161) + New client (v162), then upgrade server to v162.
    {
        let mut studio = start_serving_server("review-mixed-b-studio").await;
        studio.timings.pairing_protocol = legacy_protocol;
        studio.restart().await;
        let mac = TestServer::start("review-mixed-b-mac").await;

        let issued = studio
            .client
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                studio.serving_address(),
            )]))
            .await
            .unwrap();
        let prepared = mac
            .client
            .prepare_invite(shaman::protocol::PrepareInviteRequest {
                invite: issued.invite.clone(),
                ways: Vec::new(),
            })
            .await
            .unwrap();
        assert!(!prepared.supports_network_sharing_review);
        assert_eq!(prepared.serving_share, None);
        assert!(!prepared.initial_local_share);

        // Even if a caller passes network_sharing: Some(true), fresh pairing against
        // an older server MUST clamp to private and leave nothing waiting to activate.
        let remote = mac
            .client
            .redeem_invite(RedeemInviteRequest {
                invite: issued.invite,
                name: Some("studio".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: Some(true),
                network_sharing_reviewed: true,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .unwrap();
        assert!(!remote.allows(shaman::protocol::PeerCapability::NetworkRead));
        assert!(!remote.network_sharing.local_share);

        // Upgrade Studio to current protocol and restart; pairing stays private.
        studio.timings.pairing_protocol = PairingProtocol::CURRENT;
        studio.restart().await;
        let peer_after = studio.client.list_peers().await.unwrap().pop().unwrap();
        assert!(!peer_after.grant.grant().unwrap().reads_network());
        assert!(!peer_after.network_sharing.local_share);
        let remote_after = mac.client.list_remotes().await.unwrap().pop().unwrap();
        assert!(!remote_after.network_sharing.local_share);

        mac.shutdown().await;
        studio.shutdown().await;
    }
}

async fn start_serving_server_with_pair_back(channel: &str) -> TestServer {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("allocate free loopback port");
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let server = TestServer::with_timings(channel, super::pair_back::timings()).await;
    for mutation in [
        shaman::protocol::SettingMutation::ServingPort { value: Some(port) },
        shaman::protocol::SettingMutation::ServingBindAddress {
            value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        },
        shaman::protocol::SettingMutation::ServingEnabled { value: Some(true) },
    ] {
        server
            .client
            .mutate_setting(mutation)
            .await
            .expect("turn Serving on at fixed port");
    }
    server
}

/// Phase 3 (#1292): Reverse pair-back choices are reviewed independently,
/// survive restart of both servers before acceptance, and legacy/unreviewed
/// pair-back offers start private.
#[tokio::test]
async fn pairing_review_reverse_pair_back_independent_across_restart_and_legacy_private() {
    use shaman::protocol::{AnswerOfferRequest, PeerGrantPreset, RedeemInviteRequest, Way};

    // 1. Reviewed reverse pair-back with independent grant (Operate, no
    //    network:read) and sharing (off) while forward pairing is Operate + Shared.
    let mut studio = start_serving_server_with_pair_back("review-pb-studio").await;
    let mut mac = start_serving_server_with_pair_back("review-pb-mac").await;

    let issued = studio
        .client
        .issue_invite(
            IssueInviteRequest::offering(vec![Way::Direct(studio.serving_address())])
                .with_reviewed_sharing(true, false, false),
        )
        .await
        .unwrap();
    let prepared = mac
        .client
        .prepare_invite(shaman::protocol::PrepareInviteRequest {
            invite: issued.invite.clone(),
            ways: Vec::new(),
        })
        .await
        .unwrap();
    let reviewed = RedeemInviteRequest {
        invite: issued.invite,
        name: Some("studio".to_owned()),
        ways: Vec::new(),
        pair_back: true,
        network_sharing: Some(true),
        network_sharing_reviewed: true,
        acked_serving_share: prepared.serving_share,
        pair_back_grant: Some(PeerGrantPreset::Operate.unreviewed_grant().into()),
        pair_back_network_sharing: Some(false),
        pair_back_reviewed: true,
    };
    let incomplete = shaman::protocol::StatedGrant {
        capabilities: Some(vec![shaman::protocol::PeerCapability::SessionsRead]),
        posture_ceiling: None,
    };
    for grant in [None, Some(incomplete)] {
        let result = mac
            .client
            .redeem_invite(RedeemInviteRequest {
                pair_back_grant: grant,
                ..reviewed.clone()
            })
            .await;
        assert!(result.is_err());
        assert!(studio.client.list_peers().await.unwrap().is_empty());
    }
    let forward_remote = mac.client.redeem_invite(reviewed).await.unwrap();
    assert!(forward_remote.network_sharing.is_confirmed_shared(false));

    // Restart BOTH servers before Studio reviews and accepts the reverse offer!
    studio.restart().await;
    mac.restart().await;

    let offers = studio.client.list_offers().await.unwrap();
    assert_eq!(offers.held.len(), 1);
    let held = &offers.held[0];
    assert!(held.supports_network_sharing_review);
    assert_eq!(held.proposed_network_read, Some(false));
    assert_eq!(held.peer_network_sharing, Some(false));

    // Studio independently chooses sharing ON for the reverse direction and accepts.
    studio
        .client
        .answer_offer(
            held.id,
            AnswerOfferRequest::Accept {
                name: "mac".to_owned(),
                network_sharing: Some(true),
            },
        )
        .await
        .unwrap();

    // Probe from Mac so Mac hears the accepted offer and sends the bound invite.
    let _ = mac.client.probe_remote("studio").await;
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(10);
    let reverse_remote = loop {
        if let Some(r) = studio
            .client
            .list_remotes()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.name == "mac")
        {
            break r;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "reverse pair-back pairing did not form in time"
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
    };

    // Reverse pairing has Operate (no network:read!), Mac vetoed sharing (false),
    // Studio chose true -> effectively private, independent of forward Shared!
    assert!(!reverse_remote.allows(shaman::protocol::PeerCapability::NetworkRead));
    assert!(reverse_remote.allows(shaman::protocol::PeerCapability::SessionsOperate));
    assert!(reverse_remote.network_sharing.local_share);
    assert!(!reverse_remote.network_sharing.is_confirmed_shared(false));

    let mac_reverse_peer = mac.client.list_peers().await.unwrap().pop().unwrap();
    assert!(!mac_reverse_peer.grant.grant().unwrap().reads_network());
    assert!(!mac_reverse_peer.network_sharing.local_share);
    assert!(!mac_reverse_peer.network_sharing.is_confirmed_shared(false));

    // Forward pairing remains Shared and unaffected.
    let studio_forward_peer = studio.client.list_peers().await.unwrap().pop().unwrap();
    assert!(
        studio_forward_peer
            .network_sharing
            .is_confirmed_shared(false)
    );

    mac.shutdown().await;
    studio.shutdown().await;

    // 2. Legacy / unreviewed pair-back offer starts private even when accepted.
    let studio2 = start_serving_server_with_pair_back("review-pb-legacy-studio").await;
    let mac2 = start_serving_server_with_pair_back("review-pb-legacy-mac").await;
    let invite2 = studio2
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            studio2.serving_address(),
        )]))
        .await
        .unwrap();
    mac2.client
        .redeem_invite(RedeemInviteRequest::unreviewed(
            invite2.invite,
            Some("studio2".to_owned()),
            Vec::new(),
            true,
        ))
        .await
        .unwrap();
    let held2 = &studio2.client.list_offers().await.unwrap().held[0];
    assert!(!held2.supports_network_sharing_review);
    assert_eq!(held2.proposed_network_read, None);
    assert_eq!(held2.peer_network_sharing, None);

    studio2
        .client
        .answer_offer(
            held2.id,
            AnswerOfferRequest::Accept {
                name: "mac2".to_owned(),
                network_sharing: Some(true),
            },
        )
        .await
        .unwrap();
    let _ = mac2.client.probe_remote("studio2").await;
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(10);
    let legacy_reverse = loop {
        if let Some(r) = studio2
            .client
            .list_remotes()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.name == "mac2")
        {
            break r;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "legacy reverse pair-back pairing did not form in time"
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
    };
    assert!(!legacy_reverse.allows(shaman::protocol::PeerCapability::NetworkRead));
    assert!(!legacy_reverse.network_sharing.local_share);
    assert!(!legacy_reverse.network_sharing.is_confirmed_shared(false));
    let mac2_peer = mac2.client.list_peers().await.unwrap().pop().unwrap();
    assert!(!mac2_peer.grant.grant().unwrap().reads_network());
    assert!(!mac2_peer.network_sharing.local_share);

    mac2.shutdown().await;
    studio2.shutdown().await;
}

/// Phase 3 (#1292, Spec c2/c3/c4):
/// 1. Unreviewed redemption from a v162 client redeeming a reviewed v162 invite
///    MUST stay private (no `network:read`, no sharing).
/// 2. Legacy (< 162) server holding a pair-back offer from a v162 client, then
///    upgrading to v162 and accepting, MUST stay private (no legacy upgrade leak).
/// 3. One-sided retained identity (client-only retained AND server-only retained)
///    keeps missing choices private rather than applying fresh defaults.
#[tokio::test]
async fn pairing_review_unreviewed_v162_legacy_offer_upgrade_and_one_sided_retained_stay_private() {
    use shaman::protocol::{
        AnswerOfferRequest, PeerGrantPreset, PrepareInviteRequest, RedeemInviteRequest, Way,
    };
    use shaman_pairing::PairingProtocol;

    // 1. Unreviewed v162 redemption of a reviewed v162 invite stays private.
    {
        let studio = start_serving_server("review-c2-studio").await;
        let mac = TestServer::start("review-c2-mac").await;
        let issued = studio
            .client
            .issue_invite(
                IssueInviteRequest::offering(vec![Way::Direct(studio.serving_address())])
                    .with_reviewed_sharing(true, false, false),
            )
            .await
            .unwrap();
        let remote = mac
            .client
            .redeem_invite(RedeemInviteRequest::unreviewed(
                issued.invite,
                Some("studio".to_owned()),
                Vec::new(),
                false,
            ))
            .await
            .unwrap();
        assert!(!remote.allows(shaman::protocol::PeerCapability::NetworkRead));
        assert!(!remote.network_sharing.local_share);
        let peer = studio.client.list_peers().await.unwrap().pop().unwrap();
        assert!(!peer.grant.grant().unwrap().reads_network());
        assert!(!peer.network_sharing.local_share);
        mac.shutdown().await;
        studio.shutdown().await;
    }

    // 2. Real legacy (< 162) server receives pair-back offer from v162 client,
    //    then upgrades to v162, restarts, and accepts -> stays private!
    {
        let legacy_protocol = PairingProtocol {
            version: shaman::protocol::PAIRING_SHARING_REVIEW_SINCE - 1,
            floor: shaman::protocol::PROTOCOL_FLOOR,
        };
        let mut studio = start_serving_server_with_pair_back("review-c3-studio").await;
        studio.timings.pairing_protocol = legacy_protocol;
        studio.restart().await;
        let mac = start_serving_server_with_pair_back("review-c3-mac").await;

        let invite = studio
            .client
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                studio.serving_address(),
            )]))
            .await
            .unwrap();
        mac.client
            .redeem_invite(RedeemInviteRequest {
                invite: invite.invite,
                name: Some("studio".to_owned()),
                ways: Vec::new(),
                pair_back: true,
                network_sharing: Some(true),
                network_sharing_reviewed: true,
                acked_serving_share: None,
                pair_back_grant: Some(PeerGrantPreset::Operate.grant().into()),
                pair_back_network_sharing: Some(true),
                pair_back_reviewed: true,
            })
            .await
            .unwrap();

        let made = mac.client.list_offers().await.unwrap().made.pop().unwrap();
        assert_eq!(
            made.grant,
            Some(shaman::protocol::pair_back_terms(false).into())
        );
        // Upgrade legacy Studio to v162 and restart before accepting.
        studio.timings.pairing_protocol = PairingProtocol::CURRENT;
        studio.restart().await;
        let held = &studio.client.list_offers().await.unwrap().held[0];
        assert!(!held.supports_network_sharing_review);
        studio
            .client
            .answer_offer(
                held.id,
                AnswerOfferRequest::Accept {
                    name: "mac".to_owned(),
                    network_sharing: Some(true),
                },
            )
            .await
            .unwrap();
        let _ = mac.client.probe_remote("studio").await;
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(10);
        let reverse_remote = loop {
            if let Some(r) = studio
                .client
                .list_remotes()
                .await
                .unwrap()
                .into_iter()
                .find(|r| r.name == "mac")
            {
                break r;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "upgraded legacy reverse pair-back did not form in time"
            );
            tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
        };
        assert!(!reverse_remote.allows(shaman::protocol::PeerCapability::NetworkRead));
        assert!(!reverse_remote.network_sharing.local_share);
        let mac_peer = mac.client.list_peers().await.unwrap().pop().unwrap();
        assert!(!mac_peer.grant.grant().unwrap().reads_network());
        assert!(!mac_peer.network_sharing.local_share);

        mac.shutdown().await;
        studio.shutdown().await;
    }

    // 3a. One-sided retained identity (CLIENT-ONLY retains pairing; server
    //     removed peer): missing server choices stay private on fresh invite.
    {
        let studio = start_serving_server("review-c4a-studio").await;
        let mac = TestServer::start("review-c4a-mac").await;

        let first = studio
            .client
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                studio.serving_address(),
            )]))
            .await
            .unwrap();
        mac.client
            .redeem_invite(RedeemInviteRequest::unreviewed(
                first.invite,
                Some("studio".to_owned()),
                Vec::new(),
                false,
            ))
            .await
            .unwrap();
        // Server removes peer while client still retains the remote!
        let peer_id = studio.client.list_peers().await.unwrap()[0].id.clone();
        studio.client.remove_peer(&peer_id).await.unwrap();

        let second = studio
            .client
            .issue_invite(
                IssueInviteRequest::offering(vec![Way::Direct(studio.serving_address())])
                    .with_reviewed_sharing(true, false, false),
            )
            .await
            .unwrap();
        let prepared = mac
            .client
            .prepare_invite(PrepareInviteRequest {
                invite: second.invite.clone(),
                ways: Vec::new(),
            })
            .await
            .unwrap();
        assert!(prepared.retained_identity);
        assert_eq!(prepared.serving_share, Some(false));
        assert!(!prepared.initial_local_share);
        assert!(!prepared.grant.grant().unwrap().reads_network());

        let remote = confirm_replacement(
            &mac.client,
            RedeemInviteRequest {
                invite: second.invite,
                name: Some("studio-2".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: Some(prepared.initial_local_share),
                network_sharing_reviewed: true,
                acked_serving_share: prepared.serving_share,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            },
        )
        .await
        .unwrap();
        assert!(!remote.allows(shaman::protocol::PeerCapability::NetworkRead));
        assert!(!remote.network_sharing.local_share);
        let peer = studio.client.list_peers().await.unwrap().pop().unwrap();
        assert!(!peer.grant.grant().unwrap().reads_network());
        assert!(!peer.network_sharing.local_share);

        mac.shutdown().await;
        studio.shutdown().await;
    }

    // 3b. One-sided retained identity (SERVER-ONLY retains pairing; client
    //     removed remote while server was stopped): client's initial_local_share
    //     does NOT default to on!
    {
        let mut studio = start_serving_server_with_pair_back("review-c4b-studio").await;
        let mac = TestServer::start("review-c4b-mac").await;

        let first = studio
            .client
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                studio.serving_address(),
            )]))
            .await
            .unwrap();
        mac.client
            .redeem_invite(RedeemInviteRequest::unreviewed(
                first.invite,
                Some("studio".to_owned()),
                Vec::new(),
                false,
            ))
            .await
            .unwrap();
        // Stop Studio, remove Remote on Mac (so Studio retains Peer while Mac forgets it),
        // then restart Studio.
        studio.stop_running().await;
        let _ = mac.client.remove_remote("studio").await;
        studio.start_again().await;
        assert_eq!(studio.client.list_peers().await.unwrap().len(), 1);
        assert!(mac.client.list_remotes().await.unwrap().is_empty());

        let second = studio
            .client
            .issue_invite(
                IssueInviteRequest::offering(vec![Way::Direct(studio.serving_address())])
                    .with_reviewed_sharing(true, false, false),
            )
            .await
            .unwrap();
        let prepared = mac
            .client
            .prepare_invite(PrepareInviteRequest {
                invite: second.invite.clone(),
                ways: Vec::new(),
            })
            .await
            .unwrap();
        assert!(
            prepared.retained_identity,
            "server-only retained identity must be reported to client"
        );
        assert!(
            !prepared.initial_local_share,
            "missing client choice on server-only retained identity must not default to on"
        );
        assert_eq!(prepared.serving_share, Some(false));
        assert!(!prepared.grant.grant().unwrap().reads_network());

        mac.shutdown().await;
        studio.shutdown().await;
    }
}

#[tokio::test]
async fn paused_terms_belong_only_to_one_enrolment_and_revision_alone_is_not_an_edit() {
    let servers = Granted::holding("grant-replacement", &paused()).await;
    let legacy = servers.peer().await;
    assert!(legacy.saved_grant.is_none());
    let empty = UpdatePeerRequest {
        expected_revision: Some(legacy.grant_revision),
        ..Default::default()
    };
    assert_eq!(
        error_code(&servers.update(empty).await.unwrap_err()),
        SessionErrorCode::InvalidCommand
    );
    assert!(servers.peer().await.grant.grant().unwrap().is_paused());
    for remove in [false, true] {
        servers.hold(&[PeerCapability::UsageRead]).await;
        servers.hold(&[]).await;
        let prior = servers.peer().await;
        assert!(prior.saved_grant.is_some());
        if remove {
            servers
                .workstation
                .client
                .remove_peer(&prior.id)
                .await
                .unwrap();
            assert!(
                servers
                    .workstation
                    .client
                    .list_peers()
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        let invite = servers
            .workstation
            .client
            .issue_invite(
                IssueInviteRequest::offering(vec![servers.workstation.way()]).granting(paused()),
            )
            .await
            .unwrap()
            .invite;
        confirm_replacement(
            &servers.laptop.client,
            shaman::protocol::RedeemInviteRequest::unreviewed(
                invite,
                Some(if remove { "fresh" } else { "replacement" }.into()),
                vec![],
                false,
            ),
        )
        .await
        .unwrap();
        let current = servers.peer().await;
        assert!(current.saved_grant.is_none());
        assert_ne!(current.grant_revision, prior.grant_revision);
    }
    servers.shutdown().await;
}

#[tokio::test]
async fn pairing_review_retry_saving_after_confirmation_is_local_and_survives_restart() {
    restart_after_confirmation(true).await;
}

#[tokio::test]
async fn pairing_restart_without_retry_discards_unsaved_confirmation() {
    restart_after_confirmation(false).await;
}

async fn restart_after_confirmation(save: bool) {
    use shaman::protocol::{InviteCompletion, PrepareInviteRequest, RedeemInviteRequest, Way};
    let studio = start_serving_server("save-studio").await;
    let mut desk = TestServer::start("save-desk").await;
    let issued = studio
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            studio.serving_address(),
        )]))
        .await
        .unwrap();
    let admin = desk.client.administration();
    let review = admin
        .verify_invite(PrepareInviteRequest {
            invite: issued.invite.clone(),
            ways: vec![],
        })
        .await
        .unwrap();
    let id = review.reference;
    let redeemer = desk
        .server
        .as_ref()
        .unwrap()
        .serving_transport_seam()
        .redeemer();
    redeemer.fail_confirmed_writes(true);
    admin
        .accept_review(
            id,
            RedeemInviteRequest::unreviewed(issued.invite, Some("studio".into()), vec![], false),
        )
        .await
        .unwrap();
    assert!(matches!(
        admin.confirmation_status(id).await.unwrap(),
        InviteCompletion::RetrySaving(_)
    ));
    assert_eq!(studio.client.list_peers().await.unwrap().len(), 1);
    studio.shutdown().await;
    if save {
        redeemer.fail_confirmed_writes(false);
        assert!(matches!(
            admin.retry_save_confirmation(id).await.unwrap(),
            InviteCompletion::Saved(_)
        ));
    }
    drop(redeemer);
    desk.restart().await;
    let missing = desk
        .client
        .administration()
        .confirmation_status(id)
        .await
        .unwrap_err()
        .downcast::<SessionError>()
        .unwrap();
    assert_eq!(missing.code, SessionErrorCode::InvalidCommand);
    assert_eq!(
        desk.client.list_remotes().await.unwrap().len(),
        usize::from(save)
    );
    desk.shutdown().await;
}

#[tokio::test]
async fn pairing_concurrent_reviews_only_one_commits_and_unsaved_replacement_cannot_restore_a_renamed_remote()
 {
    use shaman::protocol::{InviteCompletion, PrepareInviteRequest, RedeemInviteRequest};
    let studio = start_serving_server("race-studio").await;
    let desk = TestServer::start("race-desk").await;
    let issuer = studio.server.as_ref().unwrap().serving_transport_seam();
    let local = desk
        .server
        .as_ref()
        .unwrap()
        .serving_transport_seam()
        .redeemer();
    let admin = desk.client.administration();
    for prior in 0..2 {
        let issued = studio
            .client
            .issue_invite(IssueInviteRequest::offering(vec![studio.way()]))
            .await
            .unwrap();
        let request = PrepareInviteRequest {
            invite: issued.invite.clone(),
            ways: vec![],
        };
        let first = admin.verify_invite(request.clone()).await.unwrap();
        let second = admin.verify_invite(request).await.unwrap();
        assert_eq!(first.previous.len(), prior);
        let commit =
            RedeemInviteRequest::unreviewed(issued.invite, Some("studio".into()), vec![], false);
        if prior == 1 {
            assert!(admin.redeem_invite(commit.clone()).await.is_err());
            local.fail_confirmed_writes(true);
        }
        let gate = issuer.hold_commit_reply();
        admin
            .accept_review(first.reference, commit.clone())
            .await
            .unwrap();
        timeout(PROGRESS_DEADLINE, async {
            while issuer.enrollment_commits() == prior {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(admin.list_remotes().await.unwrap().len(), prior);
        admin.accept_review(second.reference, commit).await.unwrap();
        assert!(admin.confirmation_status(second.reference).await.is_err());
        gate.send(()).unwrap();
        let answer = admin.confirmation_status(first.reference).await.unwrap();
        assert_eq!(issuer.enrollment_commits(), prior + 1);
        assert_eq!(admin.list_remotes().await.unwrap().len(), 1);
        if prior == 1 {
            assert!(matches!(answer, InviteCompletion::RetrySaving(_)));
            local.fail_confirmed_writes(false);
            admin.rename_remote("studio", "changed").await.unwrap();
            assert!(
                admin
                    .retry_save_confirmation(first.reference)
                    .await
                    .is_err()
            );
            assert!(admin.confirmation_status(first.reference).await.is_err());
            assert_eq!(admin.list_remotes().await.unwrap()[0].name, "changed");
        }
    }
    desk.shutdown().await;
    studio.shutdown().await;
}

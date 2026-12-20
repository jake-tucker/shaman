//! Real multi-server integration tests for authorised remote network topology
//! discovery, mutual consent enforcement, live `network:read`, hidden-pairing
//! zero-leakage sequence equality, immediate withdrawal/pause/removal purge,
//! passive no-dial coverage, and administration boundaries (`#1295`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use shaman::protocol::{
    DisclosedConnectivity, DisclosedDirection, NETWORK_TOPOLOGY_CHANGED_EVENT,
    NETWORK_TOPOLOGY_EVENTS_PATH, NETWORK_TOPOLOGY_PATH, NETWORK_TOPOLOGY_SNAPSHOT_EVENT,
    NetworkTopologyEvent, NetworkTopologySnapshot, PeerCapability, ReporterCoverageState,
    UpdatePeerRequest,
};
use tokio::time::{Duration, Instant, timeout};

use super::*;

struct ManagedServer {
    _state_dir: tempfile::TempDir,
    _config_dir: tempfile::TempDir,
    server: server::RunningServer,
    client: ManagedClient,
    serving_address: Option<SocketAddr>,
}

impl ManagedServer {
    async fn spawn(name: &str, serving: bool) -> Self {
        let state_dir = tempfile::tempdir().expect("state tempdir");
        let config_dir = tempfile::tempdir().expect("config tempdir");
        let config = ServerConfig::new(state_dir.path(), name)
            .expect("configure server")
            .with_config_dir(config_dir.path());
        let timings = ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            checkout_observation_interval: Duration::from_millis(15),
            ..ServerTimings::default()
        }
        .without_scheduled_worktree_reclaim();
        let server = server::spawn_with_timings(config, timings)
            .await
            .expect("spawn server");
        let mut client = ManagedClient::connect(
            ManagedClientConfig::new(state_dir.path(), name)
                .expect("configure client")
                .with_recovery_backoff(Duration::from_millis(5), Duration::from_millis(10)),
        )
        .await
        .expect("connect managed client");
        receive_initial_state(&mut client).await;
        let serving_address = if serving {
            client
                .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
                .await
                .expect("set serving port");
            client
                .mutate_setting(SettingMutation::ServingBindAddress {
                    value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                })
                .await
                .expect("set loopback bind address");
            client
                .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
                .await
                .expect("enable serving");
            Some(server.serving_address().expect("serving listener is ready"))
        } else {
            None
        };
        Self {
            _state_dir: state_dir,
            _config_dir: config_dir,
            server,
            client,
            serving_address,
        }
    }

    async fn pair_to(&self, target: &ManagedServer, alias: &str) -> (String, String) {
        let addr = target
            .serving_address
            .expect("target server must have serving enabled");
        let before_ids: std::collections::HashSet<String> = target
            .client
            .administration()
            .list_peers()
            .await
            .expect("list peers before")
            .into_iter()
            .map(|p| p.id)
            .collect();
        let invite = target
            .client
            .administration()
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(addr)]))
            .await
            .expect("issue invite");
        let remote = self
            .client
            .administration()
            .redeem_invite(RedeemInviteRequest {
                invite: invite.invite,
                name: Some(alias.to_owned()),
                ways: Vec::new(),
                pair_back: false,
            })
            .await
            .expect("redeem invite");
        let peers = target
            .client
            .administration()
            .list_peers()
            .await
            .expect("list peers after");
        let peer_id = peers
            .into_iter()
            .find(|p| !before_ids.contains(&p.id))
            .expect("newly enrolled peer exists")
            .id;
        (remote.fingerprint, peer_id)
    }

    async fn establish_confirmed_sharing(
        &self,
        alias: &str,
        target: &ManagedServer,
        peer_id: &str,
    ) {
        target
            .client
            .administration()
            .set_peer_network_sharing(peer_id, true)
            .await
            .expect("enable peer sharing");
        self.client
            .administration()
            .set_remote_network_sharing(alias, true)
            .await
            .expect("enable remote sharing");
        // Trigger an independent connection so pairing updates converge.
        self.client
            .administration()
            .probe_remote(alias)
            .await
            .expect("probe remote to sync sharing");
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        loop {
            let remotes = self
                .client
                .administration()
                .list_remotes()
                .await
                .expect("list remotes");
            let peers = target
                .client
                .administration()
                .list_peers()
                .await
                .expect("list peers");
            let remote_ok = remotes
                .iter()
                .find(|r| r.name == alias)
                .is_some_and(|r| r.network_sharing.is_confirmed_shared(false));
            let peer_ok = peers
                .iter()
                .find(|p| p.id == peer_id)
                .is_some_and(|p| p.network_sharing.is_confirmed_shared(false));
            if remote_ok && peer_ok {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "mutual sharing did not converge for {alias}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

#[tokio::test]
async fn mac_discovers_studio_to_nas_over_existing_connection_and_never_sees_nas_to_mini() {
    let mac = ManagedServer::spawn("mac-viewer", false).await;
    let studio = ManagedServer::spawn("studio-reporter", true).await;
    let nas = ManagedServer::spawn("nas-discovered", true).await;
    let mini = ManagedServer::spawn("mini-two-hops", true).await;

    // Pair Mac -> Studio, Studio -> NAS, NAS -> Mini.
    let (studio_fp, mac_peer_id_on_studio) = mac.pair_to(&studio, "Studio").await;
    let (nas_fp, studio_peer_id_on_nas) = studio.pair_to(&nas, "NAS").await;
    let (mini_fp, nas_peer_id_on_mini) = nas.pair_to(&mini, "Mini").await;

    // Grant Mac `network:read` on Studio.
    studio
        .client
        .administration()
        .update_peer(
            &mac_peer_id_on_studio,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::NetworkRead,
            ]),
        )
        .await
        .expect("grant network:read to Mac");

    // Establish confirmed mutual sharing for Studio -> NAS and NAS -> Mini.
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_peer_id_on_nas)
        .await;
    nas.establish_confirmed_sharing("Mini", &mini, &nas_peer_id_on_mini)
        .await;

    // Open an existing standing Mac -> Studio connection (probe establishes carrier).
    mac.client
        .administration()
        .probe_remote("Studio")
        .await
        .expect("establish standing Mac -> Studio connection");

    // Mac reads its loopback remote topology snapshot (strictly over existing connection).
    let snap = mac
        .client
        .administration()
        .local_remote_topology_snapshot()
        .await
        .expect("read Mac remote topology snapshot");

    assert_eq!(snap.coverage.len(), 1);
    assert_eq!(snap.coverage[0].reporter_fingerprint, studio_fp);
    assert_eq!(snap.coverage[0].reporter_name, "Studio");
    assert_eq!(snap.coverage[0].state, ReporterCoverageState::Reporting);

    assert_eq!(snap.reports.len(), 1);
    let report = &snap.reports[0];
    assert_eq!(report.reporter_fingerprint, studio_fp);
    assert_eq!(report.reporter_name, "Studio");

    // Studio -> NAS is disclosed (even when idle!), and NAS -> Mini is NEVER exposed.
    assert!(
        report.relationships.iter().any(|r| {
            r.direction == DisclosedDirection::Outgoing
                && r.peer_fingerprint == nas_fp
                && r.peer_name == "NAS"
                && matches!(
                    r.connectivity,
                    DisclosedConnectivity::Connected | DisclosedConnectivity::Idle
                )
        }),
        "Mac must discover Studio -> NAS; got {:?}",
        report.relationships
    );
    assert!(
        !report
            .relationships
            .iter()
            .any(|r| r.peer_fingerprint == mini_fp),
        "Mac must NEVER see NAS -> Mini through Studio; got {:?}",
        report.relationships
    );

    // Mac has NO pairing to NAS (no administration or session access).
    let mac_remotes = mac
        .client
        .administration()
        .list_remotes()
        .await
        .expect("list Mac remotes");
    assert!(
        !mac_remotes.iter().any(|r| r.fingerprint == nas_fp),
        "discovering NAS must never pair Mac to NAS"
    );

    // Loopback remote topology routes MUST be refused to Peers (ADR-0106).
    let http = support::loopback_client();
    let peer_refused = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/pairing/network/remote-topology",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("peer request to loopback-only remote-topology");
    assert!(
        peer_refused.status() == reqwest::StatusCode::FORBIDDEN
            || peer_refused.status() == reqwest::StatusCode::NOT_FOUND,
        "peer must never access loopback remote-topology; got {}",
        peer_refused.status()
    );
}

#[tokio::test]
async fn enforces_live_network_read_mutual_agreement_pause_and_withdrawal() {
    let mac = ManagedServer::spawn("mac-auth", false).await;
    let studio = ManagedServer::spawn("studio-auth", true).await;
    let nas = ManagedServer::spawn("nas-auth", true).await;

    let (studio_fp, mac_peer_id) = mac.pair_to(&studio, "Studio").await;
    let (nas_fp, studio_peer_id_on_nas) = studio.pair_to(&nas, "NAS").await;

    // 1. Without `network:read`, Studio refuses Mac (`AccessRestricted`).
    studio
        .client
        .administration()
        .update_peer(
            &mac_peer_id,
            &UpdatePeerRequest::holding([PeerCapability::SessionsRead]),
        )
        .await
        .expect("set sessions:read only");
    mac.client
        .administration()
        .probe_remote("Studio")
        .await
        .expect("establish standing connection");

    let restricted = mac
        .client
        .administration()
        .local_remote_topology_snapshot()
        .await
        .expect("read restricted snapshot");
    assert_eq!(restricted.coverage.len(), 1);
    assert_eq!(
        restricted.coverage[0].state,
        ReporterCoverageState::AccessRestricted
    );
    assert!(restricted.reports.is_empty());

    // 2. Grant `network:read`, but keep Studio -> NAS one-sided (only Studio enables).
    studio
        .client
        .administration()
        .update_peer(
            &mac_peer_id,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::NetworkRead,
            ]),
        )
        .await
        .expect("grant network:read");
    studio
        .client
        .administration()
        .set_remote_network_sharing("NAS", true)
        .await
        .expect("one-sided share on Studio");
    // Open a standing Mac -> Studio connection (session-events stream) and
    // wait until Mac has heard the updated grant.
    let http = support::loopback_client();
    let _standing = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open standing Mac -> Studio stream");
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    loop {
        let remotes = mac
            .client
            .administration()
            .list_remotes()
            .await
            .expect("list Mac remotes");
        if remotes
            .iter()
            .find(|r| r.name == "Studio")
            .and_then(|r| r.grant())
            .is_some_and(|g| g.allows(PeerCapability::NetworkRead))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Mac did not hear network:read grant"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let one_sided = mac
        .client
        .administration()
        .local_remote_topology_snapshot()
        .await
        .expect("read one-sided snapshot");
    assert_eq!(
        one_sided.coverage[0].state,
        ReporterCoverageState::Reporting
    );
    assert!(
        one_sided.reports[0].relationships.is_empty(),
        "one-sided sharing must disclose zero relationships; got {:?}",
        one_sided.reports[0].relationships
    );

    // 3. Confirm mutual sharing on NAS -> Studio -> NAS appears!
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_peer_id_on_nas)
        .await;
    let mut events = mac
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe to Mac loopback remote topology events");

    let discovered_snap = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap.reports.iter().any(|r| {
                r.relationships
                    .iter()
                    .any(|rel| rel.peer_fingerprint == nas_fp)
            }) {
                return snap;
            }
        }
    })
    .await
    .expect("Mac sees Studio -> NAS over live loopback SSE");
    assert_eq!(discovered_snap.reports[0].reporter_fingerprint, studio_fp);

    // 4. Pause Mac on Studio -> Studio immediately terminates disclosure and Mac purges Studio's report.
    studio
        .client
        .administration()
        .update_peer(&mac_peer_id, &UpdatePeerRequest::holding([]))
        .await
        .expect("pause Mac on Studio");

    let purged_snap = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap.reports.is_empty() {
                return snap;
            }
        }
    })
    .await
    .expect("Mac immediately purges Studio report on pause");
    assert!(purged_snap.reports.is_empty());

    // 5. Resume Mac with network:read, then withdraw Studio's sharing of NAS -> Studio -> NAS disappears!
    studio
        .client
        .administration()
        .update_peer(
            &mac_peer_id,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::NetworkRead,
            ]),
        )
        .await
        .expect("resume Mac with network:read");
    let _standing_after_resume = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("re-establish standing connection after resume");

    let restored = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap.reports.iter().any(|r| {
                r.relationships
                    .iter()
                    .any(|rel| rel.peer_fingerprint == nas_fp)
            }) {
                return snap;
            }
        }
    })
    .await
    .expect("Mac restores Studio -> NAS on resume");
    assert_eq!(restored.reports[0].relationships.len(), 1);

    // Withdraw Studio's local sharing for NAS.
    studio
        .client
        .administration()
        .set_remote_network_sharing("NAS", false)
        .await
        .expect("withdraw sharing on Studio");

    let withdrawn = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap.reports.iter().all(|r| {
                !r.relationships
                    .iter()
                    .any(|rel| rel.peer_fingerprint == nas_fp)
            }) {
                return snap;
            }
        }
    })
    .await
    .expect("Mac immediately purges Studio -> NAS on sharing withdrawal");
    assert!(withdrawn.reports.iter().all(|r| r.relationships.is_empty()));
}

type VisibleTopologyEvent = (String, u64, Vec<(DisclosedDirection, String)>);

/// Runs the exact same sequence of visible sharing transitions on Studio with
/// or without an extra private/hidden pairing (`Studio -> Secret`) and returns
/// the complete visible SSE sequence `(event_name, seq, relationships)`.
async fn record_visible_topology_sequence(with_hidden_pairing: bool) -> Vec<VisibleTopologyEvent> {
    let suffix = if with_hidden_pairing {
        "with"
    } else {
        "without"
    };
    let mac = ManagedServer::spawn(&format!("mac-seq-{suffix}"), false).await;
    let studio = ManagedServer::spawn(&format!("studio-seq-{suffix}"), true).await;
    let nas = ManagedServer::spawn(&format!("nas-seq-{suffix}"), true).await;
    let secret = if with_hidden_pairing {
        Some(ManagedServer::spawn(&format!("secret-seq-{suffix}"), true).await)
    } else {
        None
    };

    let (_studio_fp, mac_peer_id) = mac.pair_to(&studio, "Studio").await;
    let (_nas_fp, studio_peer_id_on_nas) = studio.pair_to(&nas, "NAS").await;

    studio
        .client
        .administration()
        .update_peer(
            &mac_peer_id,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::NetworkRead,
            ]),
        )
        .await
        .expect("grant network:read");
    mac.client
        .administration()
        .probe_remote("Studio")
        .await
        .expect("establish standing connection");

    // Open direct SSE stream to Studio's `/v1/network/topology/events` via Mac's proxy.
    let http = support::loopback_client();
    let resp = http
        .get(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_EVENTS_PATH}",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open Studio topology events SSE");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let mut sse = resp.bytes_stream().eventsource();

    let mut recorded = Vec::new();
    let next_visible = |item: shaman_client::sse::Event| -> Option<VisibleTopologyEvent> {
        if item.event != NETWORK_TOPOLOGY_SNAPSHOT_EVENT
            && item.event != NETWORK_TOPOLOGY_CHANGED_EVENT
        {
            return None;
        }
        let ev: NetworkTopologyEvent =
            serde_json::from_str(&item.data).expect("valid NetworkTopologyEvent");
        let rels = ev
            .snapshot
            .relationships
            .into_iter()
            .map(|r| (r.direction, r.peer_name))
            .collect();
        Some((item.event, ev.seq, rels))
    };

    // 1. Initial snapshot (empty).
    let first = timeout(PROGRESS_DEADLINE, sse.next())
        .await
        .expect("initial event")
        .expect("stream open")
        .expect("valid SSE");
    recorded.push(next_visible(first).expect("initial topology event"));

    // 2. If testing with hidden pairing: pair Studio -> Secret (private), probe it,
    //    enable one-sided sharing on Studio only, then remove it!
    //    NONE of these may emit any event or advance `seq`.
    if let Some(secret_server) = &secret {
        let _ = studio.pair_to(secret_server, "Secret").await;
        studio
            .client
            .administration()
            .probe_remote("Secret")
            .await
            .expect("connect to hidden Secret");
        studio
            .client
            .administration()
            .set_remote_network_sharing("Secret", true)
            .await
            .expect("one-sided share on Secret");
        studio
            .client
            .administration()
            .remove_remote("Secret")
            .await
            .expect("remove hidden Secret");
    }

    // 3. Establish confirmed mutual sharing for Studio -> NAS -> must be seq 2!
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_peer_id_on_nas)
        .await;
    let second = timeout(PROGRESS_DEADLINE, sse.next())
        .await
        .expect("second event after NAS shared")
        .expect("stream open")
        .expect("valid SSE");
    recorded.push(next_visible(second).expect("second topology event"));

    // 4. Withdraw sharing for Studio -> NAS -> must be seq 3!
    studio
        .client
        .administration()
        .set_remote_network_sharing("NAS", false)
        .await
        .expect("withdraw NAS sharing");
    let third = timeout(PROGRESS_DEADLINE, sse.next())
        .await
        .expect("third event after NAS withdrawn")
        .expect("stream open")
        .expect("valid SSE");
    recorded.push(next_visible(third).expect("third topology event"));

    recorded
}

#[tokio::test]
async fn visible_topology_sequence_is_identical_with_and_without_hidden_pairing() {
    let without_hidden = record_visible_topology_sequence(false).await;
    let with_hidden = record_visible_topology_sequence(true).await;

    assert_eq!(
        with_hidden, without_hidden,
        "hidden pairing must not alter visible event names, sequence numbers, or payloads"
    );
    assert_eq!(
        without_hidden,
        vec![
            (NETWORK_TOPOLOGY_SNAPSHOT_EVENT.to_owned(), 1, vec![]),
            (
                NETWORK_TOPOLOGY_CHANGED_EVENT.to_owned(),
                2,
                vec![(DisclosedDirection::Outgoing, "NAS".to_owned())],
            ),
            (NETWORK_TOPOLOGY_CHANGED_EVENT.to_owned(), 3, vec![]),
        ]
    );
}

#[tokio::test]
async fn passive_coverage_never_dials_when_no_existing_connection_and_checks_snapshot_route() {
    let mac = ManagedServer::spawn("mac-nodial", false).await;
    let studio = ManagedServer::spawn("studio-nodial", true).await;

    // Pair with an invite that already grants `network:read`, so Mac knows it
    // is authorised without needing any post-enrollment connection.
    let addr = studio.serving_address.expect("studio serving address");
    let invite = studio
        .client
        .administration()
        .issue_invite(
            IssueInviteRequest::offering(vec![Way::Direct(addr)]).granting(
                shaman::protocol::PeerGrant::new(
                    [PeerCapability::SessionsRead, PeerCapability::NetworkRead],
                    shaman::protocol::PostureCeiling::Routine,
                ),
            ),
        )
        .await
        .expect("issue invite granting network:read");
    let remote = mac
        .client
        .administration()
        .redeem_invite(RedeemInviteRequest {
            invite: invite.invite,
            name: Some("Studio".to_owned()),
            ways: Vec::new(),
            pair_back: false,
        })
        .await
        .expect("redeem invite");
    let studio_fp = remote.fingerprint;

    // Before any connection is opened, Mac has no standing carrier.
    let snap = mac
        .client
        .administration()
        .local_remote_topology_snapshot()
        .await
        .expect("read passive snapshot without existing connection");
    assert_eq!(snap.coverage.len(), 1);
    assert_eq!(snap.coverage[0].reporter_fingerprint, studio_fp);
    assert_eq!(
        snap.coverage[0].state,
        ReporterCoverageState::NoExistingConnection
    );
    assert!(snap.reports.is_empty());

    // Direct GET /v1/network/topology works for an authorised peer once connected.
    let http = support::loopback_client();
    let direct = http
        .get(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_PATH}",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("fetch Studio topology snapshot");
    assert_eq!(direct.status(), reqwest::StatusCode::OK);
    let body: NetworkTopologySnapshot = direct.json().await.expect("decode snapshot");
    assert_eq!(body.reporter_fingerprint, studio_fp);
    assert!(body.relationships.is_empty());
}

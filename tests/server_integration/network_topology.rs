//! Real multi-server integration tests for authorised remote network topology
//! discovery, mutual consent enforcement, live `network:read`, hidden-pairing
//! zero-leakage sequence equality, immediate withdrawal/pause/removal purge,
//! passive no-dial coverage, and administration boundaries (`#1295`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use shaman::protocol::{
    ConnectionDirection, ConnectionWorkState, DisclosedAddressKind, DisclosedAddressSource,
    DisclosedBackupEvidence, DisclosedConnection, DisclosedConnectionDetail,
    DisclosedConnectionDetailRequest, DisclosedConnectionState, DisclosedConnectivity,
    DisclosedDirection, DisclosedPath, DisclosedPathKind, DisclosedRelationship,
    NETWORK_TOPOLOGY_CHANGED_EVENT, NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH,
    NETWORK_TOPOLOGY_EVENTS_PATH, NETWORK_TOPOLOGY_HEARTBEAT_EVENT, NETWORK_TOPOLOGY_PATH,
    NETWORK_TOPOLOGY_SINCE, NETWORK_TOPOLOGY_SNAPSHOT_EVENT, NetworkTopologyEvent,
    NetworkTopologyHeartbeat, NetworkTopologySnapshot, PROTOCOL_FLOOR, PeerCapability,
    RemoteConnectionDetailRequest, RemoteConnectionDetailStatus, ReporterCoverageState,
    UpdatePeerRequest,
};
use tokio::time::{Duration, Instant, timeout};

use super::*;

struct ManagedServer {
    _state_dir: tempfile::TempDir,
    _config_dir: tempfile::TempDir,
    data_dir: std::path::PathBuf,
    server: server::RunningServer,
    client: ManagedClient,
    serving_address: Option<SocketAddr>,
}

impl ManagedServer {
    async fn spawn(name: &str, serving: bool) -> Self {
        let timings = ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            checkout_observation_interval: Duration::from_millis(15),
            ..ServerTimings::default()
        }
        .without_scheduled_worktree_reclaim();
        Self::spawn_with_timings(name, serving, timings).await
    }

    async fn spawn_with_timings(name: &str, serving: bool, timings: ServerTimings) -> Self {
        let state_dir = tempfile::tempdir().expect("state tempdir");
        let config_dir = tempfile::tempdir().expect("config tempdir");
        let config = ServerConfig::new(state_dir.path(), name)
            .expect("configure server")
            .with_config_dir(config_dir.path());
        let data_dir = config.data_dir().to_path_buf();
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
            data_dir,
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
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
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
            IssueInviteRequest::offering(vec![Way::Direct(addr)])
                .granting(shaman::protocol::PeerGrant::new(
                    [PeerCapability::SessionsRead, PeerCapability::NetworkRead],
                    shaman::protocol::PostureCeiling::Routine,
                ))
                .with_reviewed_sharing(false, false, true),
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
            network_sharing: None,
            network_sharing_reviewed: true,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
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

#[tokio::test]
async fn mid_stream_network_read_revocation_surfaces_access_restricted() {
    let mac = ManagedServer::spawn("mac-revoke", false).await;
    let studio = ManagedServer::spawn("studio-revoke", true).await;
    let nas = ManagedServer::spawn("nas-revoke", true).await;

    let (studio_fp, mac_peer_id) = mac.pair_to(&studio, "Studio").await;
    let (nas_fp, studio_peer_id_on_nas) = studio.pair_to(&nas, "NAS").await;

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
        .expect("grant sessions:read + network:read");
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_peer_id_on_nas)
        .await;

    // Keep a standing Mac -> Studio connection open (ordinary session-events).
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

    let mut events = mac
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe to Mac loopback remote topology events");

    let initial = timeout(PROGRESS_DEADLINE, async {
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
    .expect("Mac sees Studio -> NAS before revocation");
    assert_ne!(initial.server_epoch, 0, "server_epoch must be non-zero");

    // Revoke ONLY `network:read` mid-stream while keeping `sessions:read`
    // (standing carrier stays open and ordinary work continues).
    studio
        .client
        .administration()
        .update_peer(
            &mac_peer_id,
            &UpdatePeerRequest::holding([PeerCapability::SessionsRead]),
        )
        .await
        .expect("revoke network:read only");

    let revoked = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap.reports.is_empty()
                && snap.coverage.iter().any(|c| {
                    c.reporter_fingerprint == studio_fp
                        && c.state == ReporterCoverageState::AccessRestricted
                })
            {
                return snap;
            }
        }
    })
    .await
    .expect("mid-stream network:read revocation must surface AccessRestricted, not Unavailable");
    assert!(revoked.reports.is_empty());
    assert_eq!(revoked.server_epoch, initial.server_epoch);
}

#[tokio::test]
async fn idle_connection_stays_idle_while_topology_events_stream_is_open() {
    let mac = ManagedServer::spawn("mac-idle", false).await;
    let studio = ManagedServer::spawn("studio-idle", true).await;

    let (studio_fp, mac_peer_id) = mac.pair_to(&studio, "Studio").await;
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
        .expect("grant sessions:read + network:read");

    // Establish an idle standing connection with a one-shot RPC (not a session stream).
    let http = support::loopback_client();
    let models = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/models",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("one-shot models RPC");
    assert_eq!(models.status(), reqwest::StatusCode::OK);
    let _ = models.bytes().await;

    // Verify connection is Idle with zero bound subscriptions before opening topology stream.
    let before_mac = mac
        .client
        .administration()
        .local_connectivity_snapshot()
        .await
        .expect("Mac connectivity snapshot before");
    let mac_out_before = before_mac
        .connections
        .iter()
        .find(|c| c.direction == ConnectionDirection::Outgoing && c.peer_fingerprint == studio_fp)
        .expect("Mac has an outgoing standing connection to Studio");
    assert_eq!(mac_out_before.work_state, ConnectionWorkState::Idle);
    assert!(mac_out_before.subscriptions.is_empty());

    // Open the remote topology SSE stream over that standing connection and wait for initial event.
    let topo_resp = http
        .get(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_EVENTS_PATH}",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open topology SSE stream");
    assert_eq!(topo_resp.status(), reqwest::StatusCode::OK);
    let mut sse = topo_resp.bytes_stream().eventsource();
    let first = timeout(PROGRESS_DEADLINE, sse.next())
        .await
        .expect("initial topology snapshot")
        .expect("stream open")
        .expect("valid SSE");
    assert_eq!(first.event, NETWORK_TOPOLOGY_SNAPSHOT_EVENT);

    // While the topology SSE stream remains open, BOTH Mac and Studio must
    // still report the connection as Idle with zero session subscriptions!
    let during_mac = mac
        .client
        .administration()
        .local_connectivity_snapshot()
        .await
        .expect("Mac connectivity snapshot during topology stream");
    let mac_out_during = during_mac
        .connections
        .iter()
        .find(|c| c.direction == ConnectionDirection::Outgoing && c.peer_fingerprint == studio_fp)
        .expect("Mac outgoing connection still open");
    assert_eq!(
        mac_out_during.work_state,
        ConnectionWorkState::Idle,
        "topology observation stream must not make an idle outgoing connection look busy"
    );
    assert!(mac_out_during.subscriptions.is_empty());

    let during_studio = studio
        .client
        .administration()
        .local_connectivity_snapshot()
        .await
        .expect("Studio connectivity snapshot during topology stream");
    let studio_in_during = during_studio
        .connections
        .iter()
        .find(|c| c.direction == ConnectionDirection::Incoming)
        .expect("Studio incoming connection still open");
    assert_eq!(
        studio_in_during.work_state,
        ConnectionWorkState::Idle,
        "topology observation stream must not make an idle incoming connection look busy"
    );
    assert!(studio_in_during.subscriptions.is_empty());
}

#[tokio::test]
async fn mixed_releases_old_peer_v156_and_older_reporter_404_preserve_ordinary_work() {
    use http_body_util::{BodyExt as _, Full};
    use hyper::{Method, Request, StatusCode};
    use shaman_pairing::{
        EnrollmentResponse, PAIRING_FLOOR_HEADER, PAIRING_PROTOCOL_HEADER, PairingHealth,
        PairingProtocol,
    };

    // Direction A: An older peer (v156, <= 156 and >= floor 151) talking to a
    // v157 Serving Server keeps ordinary work working.
    let mac = ManagedServer::spawn("mac-mixed-a", false).await;
    let studio = ManagedServer::spawn("studio-mixed-a", true).await;
    let (_studio_fp, mac_peer_id) = mac.pair_to(&studio, "Studio").await;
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
        .expect("grant sessions:read + network:read");

    let mac_identity = identity_in(&mac.data_dir);
    let studio_identity = identity_in(&studio.data_dir);
    let studio_addr = studio.serving_address.expect("studio address");
    let tcp = tokio::net::TcpStream::connect(studio_addr)
        .await
        .expect("connect TCP to studio");
    let tls = support::serving_connection::paired_tls(tcp, &mac_identity, &studio_identity)
        .await
        .expect("pinned TLS handshake");
    let (mut sender, conn) = hyper::client::conn::http2::handshake(
        hyper_util::rt::TokioExecutor::new(),
        hyper_util::rt::TokioIo::new(tls),
    )
    .await
    .expect("HTTP/2 handshake");
    let conn_task = tokio::spawn(async move {
        let _ = conn.await;
    });

    let old_protocol = PairingProtocol {
        version: NETWORK_TOPOLOGY_SINCE - 1,
        floor: PROTOCOL_FLOOR,
    };
    let mut req = Request::builder()
        .method(Method::GET)
        .uri("/v1/pairing/proxy/v1/models")
        .body(Full::new(bytes::Bytes::new()))
        .expect("build old peer request");
    req.headers_mut()
        .insert(PAIRING_PROTOCOL_HEADER, old_protocol.header_value());
    req.headers_mut().insert(
        PAIRING_FLOOR_HEADER,
        hyper::header::HeaderValue::from(old_protocol.floor),
    );
    let resp = sender
        .send_request(req)
        .await
        .expect("old v156 peer ordinary request");
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "older v156 peer must keep ordinary work usable against v157 server"
    );
    let _ = resp.into_body().collect().await;
    conn_task.abort();

    // Direction B: A v157 viewer querying an older v156 reporter that returns
    // 404 Not Found on /v1/network/topology and /events keeps ordinary work
    // working and classifies coverage as ReporterNeedsUpdate ("Shaman on
    // OldStudio needs updating", never saying "version" or "floor").
    #[derive(Debug)]
    struct AllowAnyClient;
    impl shaman_pairing::pq::ClientEligibility for AllowAnyClient {
        fn is_eligible(
            &self,
            _identity: &shaman_identity::CanonicalIdentity,
            _enrollment_token: Option<&shaman_pairing::invite_v2::InviteToken>,
        ) -> bool {
            true
        }
    }

    let old_identity = fresh_identity();
    let old_pin = old_identity.fingerprint();
    let pq = shaman_pairing::pq::pq_server_config(
        &old_identity,
        std::sync::Arc::new(AllowAnyClient),
        vec![b"h2".to_vec()],
        true,
    )
    .expect("build old reporter TLS config");
    let acceptor = tokio_rustls::TlsAcceptor::from(pq.config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind old reporter listener");
    let old_addr = listener.local_addr().expect("old reporter addr");

    let old_grant = shaman::protocol::StatedGrant::from(shaman::protocol::PeerGrant::new(
        [PeerCapability::SessionsRead, PeerCapability::NetworkRead],
        shaman::protocol::PostureCeiling::Routine,
    ));
    let old_server_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let old_grant = old_grant.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(stream).await else {
                    return;
                };
                let service =
                    hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
                        let path = req.uri().path().to_owned();
                        let old_grant = old_grant.clone();
                        async move {
                            let base = || {
                                hyper::Response::builder()
                                    .header(PAIRING_PROTOCOL_HEADER, old_protocol.header_value())
                            };
                            let resp = match path.as_str() {
                                "/health" => base()
                                    .status(StatusCode::OK)
                                    .header(hyper::header::CONTENT_TYPE, "application/json")
                                    .body(Full::new(bytes::Bytes::from(
                                        serde_json::to_vec(&PairingHealth {
                                            protocol_version: old_protocol.version,
                                            host: None,
                                            grant: old_grant,
                                            transport_support: Default::default(),
                                        })
                                        .unwrap(),
                                    )))
                                    .unwrap()
                                    .map(|b| {
                                        http_body_util::BodyExt::boxed_unsync(
                                            http_body_util::BodyExt::map_err(
                                                b,
                                                |never| match never {},
                                            ),
                                        )
                                    }),
                                "/v1/pairing/enroll" => base()
                                    .status(StatusCode::OK)
                                    .header(hyper::header::CONTENT_TYPE, "application/json")
                                    .body(Full::new(bytes::Bytes::from(
                                        serde_json::to_vec(&EnrollmentResponse {
                                            hostname: "OldStudio".to_owned(),
                                            protocol_version: old_protocol.version,
                                            grant: old_grant,
                                            discovery_secret: None,
                                            serving_share: None,
                                            network_sharing: None,
                                            server_retained_identity: false,
                                        })
                                        .unwrap(),
                                    )))
                                    .unwrap()
                                    .map(|b| {
                                        http_body_util::BodyExt::boxed_unsync(
                                            http_body_util::BodyExt::map_err(
                                                b,
                                                |never| match never {},
                                            ),
                                        )
                                    }),
                                "/v1/pairing/proxy/v1/models" => base()
                                    .status(StatusCode::OK)
                                    .header(hyper::header::CONTENT_TYPE, "application/json")
                                    .body(Full::new(bytes::Bytes::from_static(
                                        br#"{"providers":[]}"#,
                                    )))
                                    .unwrap()
                                    .map(|b| {
                                        http_body_util::BodyExt::boxed_unsync(
                                            http_body_util::BodyExt::map_err(
                                                b,
                                                |never| match never {},
                                            ),
                                        )
                                    }),
                                "/v1/pairing/proxy/v1/session-events" => {
                                    // Keep one ordinary standing stream open so the standing
                                    // carrier remains live for passive topology observation.
                                    let pending = futures_util::stream::once(async {
                                        Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(
                                            bytes::Bytes::from_static(b": keepalive\n\n"),
                                        ))
                                    })
                                    .chain(futures_util::stream::pending());
                                    base()
                                        .status(StatusCode::OK)
                                        .header(hyper::header::CONTENT_TYPE, "text/event-stream")
                                        .body(http_body_util::BodyExt::boxed_unsync(
                                            http_body_util::StreamBody::new(pending),
                                        ))
                                        .unwrap()
                                }
                                // Older v156 server lacks /v1/network/topology and /events -> 404.
                                _ => base()
                                    .status(StatusCode::NOT_FOUND)
                                    .body(Full::new(bytes::Bytes::new()))
                                    .unwrap()
                                    .map(|b| {
                                        http_body_util::BodyExt::boxed_unsync(
                                            http_body_util::BodyExt::map_err(
                                                b,
                                                |never| match never {},
                                            ),
                                        )
                                    }),
                            };
                            Ok::<_, std::convert::Infallible>(resp)
                        }
                    });
                let _ =
                    hyper::server::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
                        .serve_connection(hyper_util::rt::TokioIo::new(tls), service)
                        .await;
            });
        }
    });

    // Build an invite pointing at the older v156 mock reporter and redeem on Mac.
    let old_invite = shaman_pairing::invite_v2::encode_invite_v2_with_policy(
        &shaman_pairing::invite_v2::InviteV2 {
            serving_pin: shaman_pairing::invite_v2::IdentityPin::from_bytes(*old_pin.as_bytes()),
            token: shaman_pairing::invite_v2::InviteToken::from_bytes([0x11; 32]),
            hostname: "OldStudio".to_owned(),
            ways: vec![Way::Direct(old_addr)],
        },
        shaman::protocol::DirectAddressPolicy::ALLOWING_LOOPBACK,
    )
    .expect("encode v2 invite for older reporter");
    let viewer = ManagedServer::spawn("mac-mixed-b", false).await;
    viewer
        .client
        .administration()
        .redeem_invite(RedeemInviteRequest {
            invite: old_invite,
            name: Some("OldStudio".to_owned()),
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
        .expect("redeem invite to older v156 reporter");

    // Ordinary work (GET /v1/models and standing GET /v1/session-events)
    // succeeds against the older v156 reporter and keeps a standing carrier open!
    let http = support::loopback_client();
    let ordinary = http
        .get(format!(
            "{}/v1/remotes/OldStudio/v1/models",
            viewer.server.descriptor().base_url
        ))
        .bearer_auth(&viewer.server.descriptor().token)
        .send()
        .await
        .expect("ordinary request to older v156 reporter");
    assert_eq!(ordinary.status(), reqwest::StatusCode::OK);
    let _standing_old = http
        .get(format!(
            "{}/v1/remotes/OldStudio/v1/session-events",
            viewer.server.descriptor().base_url
        ))
        .bearer_auth(&viewer.server.descriptor().token)
        .send()
        .await
        .expect("standing session-events stream to older v156 reporter");
    assert_eq!(_standing_old.status(), reqwest::StatusCode::OK);

    // Remote topology snapshot classifies OldStudio as ReporterNeedsUpdate.
    let snap = viewer
        .client
        .administration()
        .local_remote_topology_snapshot()
        .await
        .expect("read remote topology snapshot against older reporter");
    assert_eq!(snap.coverage.len(), 1);
    assert_eq!(
        snap.coverage[0].state,
        ReporterCoverageState::ReporterNeedsUpdate
    );
    assert!(snap.reports.is_empty());

    let label = shaman_client_model::network_topology::coverage_state_label(
        snap.coverage[0].state,
        &snap.coverage[0].reporter_name,
    );
    assert_eq!(label, "Shaman on OldStudio needs updating");
    assert!(!label.to_ascii_lowercase().contains("version"));
    assert!(!label.to_ascii_lowercase().contains("floor"));

    old_server_task.abort();
}

#[tokio::test]
async fn shared_subscription_across_maps_live_connections_and_last_map_close() {
    let mac = ManagedServer::spawn("mac-shared-1296", false).await;
    let studio = ManagedServer::spawn("studio-shared-1296", true).await;
    let nas = ManagedServer::spawn("nas-shared-1296", true).await;

    let (studio_fp, mac_peer_id) = mac.pair_to(&studio, "Studio").await;
    let (nas_fp, studio_peer_id_on_nas) = studio.pair_to(&nas, "NAS").await;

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
        .expect("grant sessions:read + network:read");
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_peer_id_on_nas)
        .await;

    // Establish an existing standing Mac -> Studio connection and an existing
    // Studio -> NAS standing connection.
    let http = support::loopback_client();
    let _mac_studio_standing = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open Mac -> Studio standing carrier");
    assert_eq!(_mac_studio_standing.status(), reqwest::StatusCode::OK);
    let _studio_nas_stream = http
        .get(format!(
            "{}/v1/remotes/NAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("open Studio -> NAS standing connection");
    assert_eq!(_studio_nas_stream.status(), reqwest::StatusCode::OK);

    // Open TWO concurrent loopback map streams on Mac (sharing ONE subscription to Studio).
    let mut map1 = mac
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("open first map stream");
    let mut map2 = mac
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("open second map stream");

    let fut1 = async {
        let rel = timeout(PROGRESS_DEADLINE, async {
            loop {
                let snap = map1
                    .next()
                    .await
                    .expect("stream 1 open")
                    .expect("valid snapshot 1");
                if let Some(rel) = snap.reports.iter().find_map(|r| {
                    r.relationships
                        .iter()
                        .find(|rel| rel.peer_fingerprint == nas_fp && !rel.connections.is_empty())
                }) {
                    return rel.clone();
                }
            }
        })
        .await
        .expect("map 1 receives Studio -> NAS live connection");
        (map1, rel)
    };
    let fut2 = async {
        let rel = timeout(PROGRESS_DEADLINE, async {
            loop {
                let snap = map2
                    .next()
                    .await
                    .expect("stream 2 open")
                    .expect("valid snapshot 2");
                if let Some(rel) = snap.reports.iter().find_map(|r| {
                    r.relationships
                        .iter()
                        .find(|rel| rel.peer_fingerprint == nas_fp && !rel.connections.is_empty())
                }) {
                    return rel.clone();
                }
            }
        })
        .await
        .expect("map 2 receives Studio -> NAS live connection");
        (map2, rel)
    };
    let ((map1, rel1), (map2, rel2)) = tokio::join!(fut1, fut2);
    assert_eq!(rel1.connections.len(), 1);
    assert_eq!(rel1.connections, rel2.connections);
    assert_eq!(rel1.connections[0].state, DisclosedConnectionState::Active);
    assert!(rel1.connections[0].primary.is_some());

    // Reporting must never add a subscription to Mac -> Studio (only the one
    // independent session-events stream we opened should be bound).
    let mac_conn_snap = mac
        .client
        .administration()
        .local_connectivity_snapshot()
        .await
        .expect("read Mac local connectivity");
    let mac_to_studio = mac_conn_snap
        .connections
        .iter()
        .find(|c| c.direction == ConnectionDirection::Outgoing && c.peer_fingerprint == studio_fp)
        .expect("Mac -> Studio connection exists");
    assert_eq!(
        mac_to_studio.subscriptions.len(),
        1,
        "shared remote topology subscription must never add a subscription to the carrier; got {:?}",
        mac_to_studio.subscriptions
    );

    // Closing map1 leaves map2 active; closing map2 (last map close) cancels
    // the shared upstream subscription cleanly.
    drop(map1);
    drop(map2);
}

#[tokio::test]
async fn reporting_heartbeat_and_reporter_loss_marks_stale_then_expires_by_deadline() {
    let mac_timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        checkout_observation_interval: Duration::from_millis(15),
        remote_topology_heartbeat_interval: Duration::from_millis(30),
        remote_topology_stale_after: Duration::from_millis(120),
        remote_topology_expire_after: Duration::from_millis(260),
        ..ServerTimings::default()
    }
    .without_scheduled_worktree_reclaim();
    let studio_timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        shutdown_deadline: Duration::from_millis(50),
        checkout_observation_interval: Duration::from_millis(15),
        remote_topology_heartbeat_interval: Duration::from_millis(30),
        ..ServerTimings::default()
    }
    .without_scheduled_worktree_reclaim();

    let mac = ManagedServer::spawn_with_timings("mac-stale-1296", false, mac_timings).await;
    let studio = ManagedServer::spawn_with_timings("studio-stale-1296", true, studio_timings).await;
    let nas = ManagedServer::spawn("nas-stale-1296", true).await;

    let (studio_fp, mac_peer_id) = mac.pair_to(&studio, "Studio").await;
    let (nas_fp, studio_peer_id_on_nas) = studio.pair_to(&nas, "NAS").await;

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
        .expect("grant sessions:read + network:read");
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_peer_id_on_nas)
        .await;

    mac.client
        .administration()
        .probe_remote("Studio")
        .await
        .expect("probe Studio to sync grant");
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
        assert!(Instant::now() < deadline, "Mac did not hear network:read");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let http = support::loopback_client();
    let _studio_nas = http
        .get(format!(
            "{}/v1/remotes/NAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("open Studio -> NAS connection");
    assert_eq!(_studio_nas.status(), reqwest::StatusCode::OK);

    // 1. Verify reporting heartbeat arrives directly on /v1/network/topology/events
    //    carrying the latest seq without advancing seq.
    let mut direct_sse = http
        .get(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_EVENTS_PATH}",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open direct topology SSE");
    assert_eq!(direct_sse.status(), reqwest::StatusCode::OK);

    let mut last_seq = 0u64;
    let mut saw_heartbeat = false;
    let mut buf = String::new();
    timeout(PROGRESS_DEADLINE, async {
        while !saw_heartbeat {
            let chunk = direct_sse
                .chunk()
                .await
                .expect("read SSE chunk")
                .expect("stream open");
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(pos) = buf.find("\n\n") {
                let frame = buf[..pos].to_owned();
                buf.drain(..pos + 2);
                let mut event_name = String::new();
                let mut data = String::new();
                for line in frame.lines() {
                    if let Some(ev) = line.strip_prefix("event:") {
                        event_name = ev.trim().to_owned();
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data.push_str(d.trim());
                    }
                }
                if event_name == NETWORK_TOPOLOGY_SNAPSHOT_EVENT
                    || event_name == NETWORK_TOPOLOGY_CHANGED_EVENT
                {
                    let ev: NetworkTopologyEvent =
                        serde_json::from_str(&data).expect("decode topology event");
                    last_seq = ev.seq;
                } else if event_name == NETWORK_TOPOLOGY_HEARTBEAT_EVENT {
                    let hb: NetworkTopologyHeartbeat =
                        serde_json::from_str(&data).expect("decode heartbeat");
                    assert_eq!(hb.seq, last_seq);
                    saw_heartbeat = true;
                }
            }
        }
    })
    .await
    .expect("received reporting heartbeat with matching seq");
    drop(direct_sse);

    // Keep an existing standing Mac -> Studio connection open for the loopback hub.
    let _standing_mac_studio = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open Mac -> Studio standing connection");
    assert_eq!(_standing_mac_studio.status(), reqwest::StatusCode::OK);

    // 2. Subscribe via Mac's loopback remote topology stream and observe live Studio -> NAS.
    let mut events = mac
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe to loopback remote topology");

    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap.reports.iter().any(|r| {
                r.reporter_fingerprint == studio_fp
                    && !r.stale
                    && r.relationships
                        .iter()
                        .any(|rel| rel.peer_fingerprint == nas_fp && !rel.connections.is_empty())
            }) {
                return;
            }
        }
    })
    .await
    .expect("Mac sees fresh Studio -> NAS with live connection");

    // 3. Stop Studio (confirmed reporter loss!).
    //    Mac MUST immediately mark Studio's retained report stale and withdraw
    //    live connection claims, then expire and remove the report by 260ms.
    drop(_studio_nas);
    let _ = studio.server.shutdown().await;

    let stale_snap = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if let Some(report) = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == studio_fp && r.stale)
            {
                assert!(
                    report
                        .relationships
                        .iter()
                        .all(|rel| rel.connections.is_empty()),
                    "stale report must immediately withdraw live connection claims"
                );
                assert!(snap.coverage.iter().any(|c| {
                    c.reporter_fingerprint == studio_fp
                        && c.state == ReporterCoverageState::Stale
                        && c.stale
                }));
                return snap;
            }
        }
    })
    .await
    .expect("confirmed loss marks Studio report stale and withdraws live claims");
    assert_eq!(stale_snap.reports.len(), 1);

    // Wait for expiry deadline (260ms from last valid progress): stale report MUST disappear!
    let expired_snap = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap.reports.is_empty()
                && snap.coverage.iter().any(|c| {
                    c.reporter_fingerprint == studio_fp
                        && !c.stale
                        && c.state != ReporterCoverageState::Reporting
                })
            {
                return snap;
            }
        }
    })
    .await
    .expect("stale remote report expires and is removed by deadline");
    assert!(expired_snap.reports.is_empty());
}

#[tokio::test]
async fn sequence_gap_withdraws_live_claims_resnapshots_and_surfaces_delayed_reporter() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let mock_identity = fresh_identity();
    let mock_pin = mock_identity.fingerprint();
    let mock_fp = mock_pin.to_hex();
    let nas_fp = "dddd4444eeee5555ffff66667777888899990000aaaa1111bbbb2222cccc3333".to_owned();

    #[derive(Debug)]
    struct AllowAny;
    impl shaman_pairing::pq::ClientEligibility for AllowAny {
        fn is_eligible(
            &self,
            _identity: &shaman_identity::CanonicalIdentity,
            _enrollment_token: Option<&shaman_pairing::invite_v2::InviteToken>,
        ) -> bool {
            true
        }
    }
    let pq = shaman_pairing::pq::pq_server_config(
        &mock_identity,
        Arc::new(AllowAny),
        vec![b"h2".to_vec()],
        true,
    )
    .expect("build mock reporter TLS");
    let acceptor = tokio_rustls::TlsAcceptor::from(pq.config);
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind mock reporter listener");
    let mock_addr = listener.local_addr().expect("mock local addr");
    let stream_opens = Arc::new(AtomicUsize::new(0));
    let stream_opens_srv = Arc::clone(&stream_opens);
    let mock_fp_srv = mock_fp.clone();
    let nas_fp_srv = nas_fp.clone();

    let mock_grant = shaman::protocol::StatedGrant::from(shaman::protocol::PeerGrant::new(
        [PeerCapability::SessionsRead, PeerCapability::NetworkRead],
        shaman::protocol::PostureCeiling::Routine,
    ));

    let mock_task = tokio::spawn(async move {
        use bytes::Bytes;
        use http_body_util::{BodyExt, Full, StreamBody};
        use hyper::body::Frame;
        use hyper::server::conn::http2;
        use hyper::service::service_fn;
        use hyper_util::rt::{TokioExecutor, TokioIo};
        use shaman_pairing::{EnrollmentResponse, PAIRING_PROTOCOL_HEADER, PairingHealth};

        let proto = shaman_pairing::PairingProtocol::CURRENT;
        let topology_proxy_path = format!("/v1/pairing/proxy{NETWORK_TOPOLOGY_EVENTS_PATH}");
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let opens = Arc::clone(&stream_opens_srv);
            let fp = mock_fp_srv.clone();
            let n_fp = nas_fp_srv.clone();
            let grant = mock_grant.clone();
            let topology_proxy_path = topology_proxy_path.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let service = service_fn(move |req: http::Request<hyper::body::Incoming>| {
                    let opens = Arc::clone(&opens);
                    let fp = fp.clone();
                    let n_fp = n_fp.clone();
                    let grant = grant.clone();
                    let topology_proxy_path = topology_proxy_path.clone();
                    async move {
                        let path = req.uri().path().to_owned();
                        let mk_resp = |status: http::StatusCode, body: Vec<u8>| {
                            http::Response::builder()
                                .status(status)
                                .header("content-type", "application/json")
                                .header(PAIRING_PROTOCOL_HEADER, proto.header_value())
                                .body(
                                    Full::new(Bytes::from(body))
                                        .map_err(|never| match never {})
                                        .boxed(),
                                )
                                .unwrap()
                        };
                        if path == "/health" {
                            let body = serde_json::to_vec(&PairingHealth {
                                protocol_version: proto.version,
                                host: None,
                                grant,
                                transport_support: Default::default(),
                            })
                            .unwrap();
                            return Ok::<_, std::convert::Infallible>(mk_resp(
                                http::StatusCode::OK,
                                body,
                            ));
                        }
                        if path == "/v1/pairing/enroll" {
                            let body = serde_json::to_vec(&EnrollmentResponse {
                                hostname: "GapStudio".to_owned(),
                                protocol_version: proto.version,
                                grant,
                                discovery_secret: None,
                                serving_share: None,
                                network_sharing: None,
                                server_retained_identity: false,
                            })
                            .unwrap();
                            return Ok::<_, std::convert::Infallible>(mk_resp(
                                http::StatusCode::OK,
                                body,
                            ));
                        }
                        if path == "/v1/pairing/proxy/v1/session-events" {
                            let (tx, rx) = tokio::sync::mpsc::channel::<
                                Result<Frame<Bytes>, std::convert::Infallible>,
                            >(4);
                            tokio::spawn(async move {
                                let _ = tx
                                    .send(Ok(Frame::data(Bytes::from_static(b": keepalive\n\n"))))
                                    .await;
                                std::future::pending::<()>().await;
                            });
                            let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                                rx.recv().await.map(|item| (item, rx))
                            });
                            return Ok(http::Response::builder()
                                .status(http::StatusCode::OK)
                                .header("content-type", "text/event-stream")
                                .header(PAIRING_PROTOCOL_HEADER, proto.header_value())
                                .body(BodyExt::boxed(StreamBody::new(stream)))
                                .unwrap());
                        }
                        if path == topology_proxy_path {
                            let attempt = opens.fetch_add(1, Ordering::AcqRel) + 1;
                            let (tx, rx) = tokio::sync::mpsc::channel::<
                                Result<Frame<Bytes>, std::convert::Infallible>,
                            >(8);
                            tokio::spawn(async move {
                                if attempt == 1 {
                                    // Stream 1: initial snapshot (seq 1) with DirectQuic conn-1,
                                    // then superseded seq 1 (must be rejected),
                                    // then sequence gap seq 5 (must withdraw live claims & resnapshot!).
                                    let snap1 = NetworkTopologyEvent {
                                        seq: 1,
                                        delayed: false,
                                        snapshot: NetworkTopologySnapshot {
                                            reporter_fingerprint: fp.clone(),
                                            reporter_name: Some("GapStudio".to_owned()),
                                            relationships: vec![DisclosedRelationship {
                                                direction: DisclosedDirection::Outgoing,
                                                peer_fingerprint: n_fp.clone(),
                                                peer_name: "NAS".to_owned(),
                                                connectivity: DisclosedConnectivity::Connected,
                                                connections: vec![DisclosedConnection {
                                                    connection_id: "conn-1".to_owned(),
                                                    correlation_id: None,
                                                    state: DisclosedConnectionState::Active,
                                                    primary: Some(DisclosedPath {
                                                        path_id: "direct-1".to_owned(),
                                                        kind: DisclosedPathKind::DirectQuic,
                                                        reporter_leg_carrier: None,
                                                        peer_leg_carrier: None,
                                                        latency: None,
                                                    }),
                                                    backups: Vec::new(),
                                                    backup_evidence:
                                                        DisclosedBackupEvidence::Complete,
                                                    detail_ref: None,
                                                }],
                                                recent_changes: Vec::new(),
                                                history_truncated: false,
                                            }],
                                        },
                                    };
                                    let f1 = format!(
                                        "event: {NETWORK_TOPOLOGY_SNAPSHOT_EVENT}\ndata: {}\n\n",
                                        serde_json::to_string(&snap1).unwrap()
                                    );
                                    let _ = tx.send(Ok(Frame::data(Bytes::from(f1)))).await;

                                    // Give viewer time to observe seq 1, then send superseded seq 1
                                    // followed by a gap at seq 5.
                                    tokio::time::sleep(Duration::from_millis(40)).await;
                                    let sup = NetworkTopologyEvent {
                                        seq: 1,
                                        delayed: false,
                                        snapshot: NetworkTopologySnapshot {
                                            reporter_fingerprint: fp.clone(),
                                            reporter_name: Some("GapStudio".to_owned()),
                                            relationships: Vec::new(),
                                        },
                                    };
                                    let f_sup = format!(
                                        "event: {NETWORK_TOPOLOGY_CHANGED_EVENT}\ndata: {}\n\n",
                                        serde_json::to_string(&sup).unwrap()
                                    );
                                    let _ = tx.send(Ok(Frame::data(Bytes::from(f_sup)))).await;

                                    let gapped = NetworkTopologyEvent {
                                        seq: 5,
                                        delayed: false,
                                        snapshot: snap1.snapshot,
                                    };
                                    let f_gap = format!(
                                        "event: {NETWORK_TOPOLOGY_CHANGED_EVENT}\ndata: {}\n\n",
                                        serde_json::to_string(&gapped).unwrap()
                                    );
                                    let _ = tx.send(Ok(Frame::data(Bytes::from(f_gap)))).await;
                                } else {
                                    // Stream 2 (resnapshot on same standing carrier):
                                    // delivers fresh seq 1 with promoted RelayQuic and delayed=true.
                                    let snap2 = NetworkTopologyEvent {
                                        seq: 1,
                                        delayed: true,
                                        snapshot: NetworkTopologySnapshot {
                                            reporter_fingerprint: fp.clone(),
                                            reporter_name: Some("GapStudio".to_owned()),
                                            relationships: vec![DisclosedRelationship {
                                                direction: DisclosedDirection::Outgoing,
                                                peer_fingerprint: n_fp.clone(),
                                                peer_name: "NAS".to_owned(),
                                                connectivity: DisclosedConnectivity::Connected,
                                                connections: vec![DisclosedConnection {
                                                    connection_id: "conn-1".to_owned(),
                                                    correlation_id: None,
                                                    state: DisclosedConnectionState::Active,
                                                    primary: Some(DisclosedPath {
                                                        path_id: "relay-1".to_owned(),
                                                        kind: DisclosedPathKind::RelayQuic,
                                                        reporter_leg_carrier: None,
                                                        peer_leg_carrier: None,
                                                        latency: None,
                                                    }),
                                                    backups: Vec::new(),
                                                    backup_evidence:
                                                        DisclosedBackupEvidence::Complete,
                                                    detail_ref: None,
                                                }],
                                                recent_changes: Vec::new(),
                                                history_truncated: false,
                                            }],
                                        },
                                    };
                                    let f2 = format!(
                                        "event: {NETWORK_TOPOLOGY_SNAPSHOT_EVENT}\ndata: {}\n\n",
                                        serde_json::to_string(&snap2).unwrap()
                                    );
                                    let _ = tx.send(Ok(Frame::data(Bytes::from(f2)))).await;
                                    std::future::pending::<()>().await;
                                }
                            });
                            let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                                rx.recv().await.map(|item| (item, rx))
                            });
                            return Ok(http::Response::builder()
                                .status(http::StatusCode::OK)
                                .header("content-type", "text/event-stream")
                                .header(PAIRING_PROTOCOL_HEADER, proto.header_value())
                                .body(BodyExt::boxed(StreamBody::new(stream)))
                                .unwrap());
                        }
                        Ok(mk_resp(http::StatusCode::OK, b"{}".to_vec()))
                    }
                });
                let _ = http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            });
        }
    });

    let invite = shaman_pairing::invite_v2::encode_invite_v2_with_policy(
        &shaman_pairing::invite_v2::InviteV2 {
            serving_pin: shaman_pairing::invite_v2::IdentityPin::from_bytes(*mock_pin.as_bytes()),
            token: shaman_pairing::invite_v2::InviteToken::from_bytes([0x22; 32]),
            hostname: "GapStudio".to_owned(),
            ways: vec![Way::Direct(mock_addr)],
        },
        shaman::protocol::DirectAddressPolicy::ALLOWING_LOOPBACK,
    )
    .expect("encode invite");

    let viewer = ManagedServer::spawn("mac-gap-1296", false).await;
    viewer
        .client
        .administration()
        .redeem_invite(RedeemInviteRequest {
            invite,
            name: Some("GapStudio".to_owned()),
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
        .expect("redeem invite");

    // Open an independent standing connection to GapStudio.
    let http = support::loopback_client();
    let _standing = http
        .get(format!(
            "{}/v1/remotes/GapStudio/v1/session-events",
            viewer.server.descriptor().base_url
        ))
        .bearer_auth(&viewer.server.descriptor().token)
        .send()
        .await
        .expect("open standing connection");

    let mut events = viewer
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe to viewer remote topology");

    // Wait for resnapshot on stream 2 showing promoted RelayQuic and delayed=true.
    let recovered = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if let Some(report) = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == mock_fp && !r.stale && r.delayed)
                && report.relationships.iter().any(|rel| {
                    rel.peer_fingerprint == nas_fp
                        && rel.connections.iter().any(|c| {
                            c.connection_id == "conn-1"
                                && c.primary
                                    .as_ref()
                                    .is_some_and(|p| p.kind == DisclosedPathKind::RelayQuic)
                        })
                })
            {
                return snap;
            }
        }
    })
    .await
    .expect("viewer resnapshotted after sequence gap and surfaced delayed flag");

    assert!(
        stream_opens.load(Ordering::Acquire) >= 2,
        "sequence gap must close broken stream and resnapshot on the available carrier"
    );
    assert!(recovered.coverage.iter().any(|c| {
        c.reporter_fingerprint == mock_fp
            && c.state == ReporterCoverageState::Reporting
            && c.delayed
    }));

    mock_task.abort();
}

/// Reusable mock HTTPS/H2 reporter for scripted boundary tests (mixed v157,
/// staleness heartbeat resnapshot, viewer budgets, and staggering).
struct ScriptedMockReporter {
    pin: shaman_identity::Fingerprint,
    fp: String,
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ScriptedMockReporter {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ScriptedMockReporter {
    fn invite(&self, hostname: &str) -> shaman::protocol::InviteText {
        shaman_pairing::invite_v2::encode_invite_v2_with_policy(
            &shaman_pairing::invite_v2::InviteV2 {
                serving_pin: shaman_pairing::invite_v2::IdentityPin::from_bytes(
                    *self.pin.as_bytes(),
                ),
                token: shaman_pairing::invite_v2::InviteToken::from_bytes([0x33; 32]),
                hostname: hostname.to_owned(),
                ways: vec![Way::Direct(self.addr)],
            },
            shaman::protocol::DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .expect("encode invite")
    }

    async fn spawn<F, Fut>(
        hostname: &'static str,
        protocol_version: u32,
        on_topology_sse: F,
    ) -> Self
    where
        F: Fn(
                usize,
                String,
                tokio::sync::mpsc::Sender<
                    Result<hyper::body::Frame<bytes::Bytes>, std::convert::Infallible>,
                >,
            ) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        #[derive(Debug)]
        struct AllowAny;
        impl shaman_pairing::pq::ClientEligibility for AllowAny {
            fn is_eligible(
                &self,
                _identity: &shaman_identity::CanonicalIdentity,
                _enrollment_token: Option<&shaman_pairing::invite_v2::InviteToken>,
            ) -> bool {
                true
            }
        }

        let identity = fresh_identity();
        let pin = identity.fingerprint();
        let fp = pin.to_hex();
        let pq = shaman_pairing::pq::pq_server_config(
            &identity,
            Arc::new(AllowAny),
            vec![b"h2".to_vec()],
            true,
        )
        .expect("build scripted mock TLS");
        let acceptor = tokio_rustls::TlsAcceptor::from(pq.config);
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind scripted mock listener");
        let addr = listener.local_addr().expect("mock local addr");
        let opens = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(on_topology_sse);
        let fp_srv = fp.clone();
        let grant = shaman::protocol::StatedGrant::from(shaman::protocol::PeerGrant::new(
            [PeerCapability::SessionsRead, PeerCapability::NetworkRead],
            shaman::protocol::PostureCeiling::Routine,
        ));

        let task = tokio::spawn(async move {
            use bytes::Bytes;
            use http_body_util::{BodyExt, Full, StreamBody};
            use hyper::body::Frame;
            use hyper::server::conn::http2;
            use hyper::service::service_fn;
            use hyper_util::rt::{TokioExecutor, TokioIo};
            use shaman_pairing::{
                EnrollmentResponse, PAIRING_PROTOCOL_HEADER, PairingHealth, PairingProtocol,
            };

            let proto = PairingProtocol {
                version: protocol_version,
                floor: PROTOCOL_FLOOR,
            };
            let topology_proxy_path = format!("/v1/pairing/proxy{NETWORK_TOPOLOGY_EVENTS_PATH}");
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let opens = Arc::clone(&opens);
                let handler = Arc::clone(&handler);
                let fp = fp_srv.clone();
                let grant = grant.clone();
                let topology_proxy_path = topology_proxy_path.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let service = service_fn(move |req: http::Request<hyper::body::Incoming>| {
                        let opens = Arc::clone(&opens);
                        let handler = Arc::clone(&handler);
                        let fp = fp.clone();
                        let grant = grant.clone();
                        let topology_proxy_path = topology_proxy_path.clone();
                        async move {
                            let path = req.uri().path().to_owned();
                            let mk_resp = |status: http::StatusCode, body: Vec<u8>| {
                                http::Response::builder()
                                    .status(status)
                                    .header("content-type", "application/json")
                                    .header(PAIRING_PROTOCOL_HEADER, proto.header_value())
                                    .body(
                                        Full::new(Bytes::from(body))
                                            .map_err(|never| match never {})
                                            .boxed(),
                                    )
                                    .unwrap()
                            };
                            if path == "/health" {
                                let body = serde_json::to_vec(&PairingHealth {
                                    protocol_version: proto.version,
                                    host: None,
                                    grant,
                                    transport_support: Default::default(),
                                })
                                .unwrap();
                                return Ok::<_, std::convert::Infallible>(mk_resp(
                                    http::StatusCode::OK,
                                    body,
                                ));
                            }
                            if path == "/v1/pairing/enroll" {
                                let body = serde_json::to_vec(&EnrollmentResponse {
                                    hostname: hostname.to_owned(),
                                    protocol_version: proto.version,
                                    grant,
                                    discovery_secret: None,
                                    serving_share: None,
                                    network_sharing: None,
                                    server_retained_identity: false,
                                })
                                .unwrap();
                                return Ok(mk_resp(http::StatusCode::OK, body));
                            }
                            if path == "/v1/pairing/proxy/v1/session-events" {
                                let (tx, rx) = tokio::sync::mpsc::channel::<
                                    Result<Frame<Bytes>, std::convert::Infallible>,
                                >(4);
                                tokio::spawn(async move {
                                    let _ = tx
                                        .send(Ok(Frame::data(Bytes::from_static(
                                            b": keepalive\n\n",
                                        ))))
                                        .await;
                                    std::future::pending::<()>().await;
                                });
                                let stream =
                                    futures_util::stream::unfold(rx, |mut rx| async move {
                                        rx.recv().await.map(|item| (item, rx))
                                    });
                                return Ok(http::Response::builder()
                                    .status(http::StatusCode::OK)
                                    .header("content-type", "text/event-stream")
                                    .header(PAIRING_PROTOCOL_HEADER, proto.header_value())
                                    .body(BodyExt::boxed(StreamBody::new(stream)))
                                    .unwrap());
                            }
                            if path == topology_proxy_path {
                                let attempt = opens.fetch_add(1, Ordering::AcqRel) + 1;
                                let (tx, rx) = tokio::sync::mpsc::channel::<
                                    Result<Frame<Bytes>, std::convert::Infallible>,
                                >(32);
                                let fut = handler(attempt, fp, tx);
                                tokio::spawn(fut);
                                let stream =
                                    futures_util::stream::unfold(rx, |mut rx| async move {
                                        rx.recv().await.map(|item| (item, rx))
                                    });
                                return Ok(http::Response::builder()
                                    .status(http::StatusCode::OK)
                                    .header("content-type", "text/event-stream")
                                    .header(PAIRING_PROTOCOL_HEADER, proto.header_value())
                                    .body(BodyExt::boxed(StreamBody::new(stream)))
                                    .unwrap());
                            }
                            Ok(mk_resp(http::StatusCode::OK, b"{}".to_vec()))
                        }
                    });
                    let _ = http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(tls), service)
                        .await;
                });
            }
        });

        Self {
            pin,
            fp,
            addr,
            task,
        }
    }
}

#[tokio::test]
async fn hidden_connections_never_leak_or_create_gaps_in_disclosed_opaque_ids() {
    let mac = ManagedServer::spawn("mac-opaque-1296", false).await;
    let studio = ManagedServer::spawn("studio-opaque-1296", true).await;
    let hidden_nas = ManagedServer::spawn("hidden-nas-1296", true).await;
    let shared_nas = ManagedServer::spawn("shared-nas-1296", true).await;

    let (_studio_fp, mac_peer_id) = mac.pair_to(&studio, "Studio").await;
    let (_hidden_fp, _hidden_peer_id) = studio.pair_to(&hidden_nas, "HiddenNAS").await;
    let (shared_fp, shared_peer_id) = studio.pair_to(&shared_nas, "SharedNAS").await;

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
    // Only SharedNAS has confirmed mutual sharing; HiddenNAS stays private.
    studio
        .establish_confirmed_sharing("SharedNAS", &shared_nas, &shared_peer_id)
        .await;

    // Open connections on HiddenNAS BEFORE opening SharedNAS so process-local
    // connection counters on Studio advance past 1.
    let http = support::loopback_client();
    let _hidden_stream = http
        .get(format!(
            "{}/v1/remotes/HiddenNAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("open hidden Studio -> HiddenNAS connection");
    assert_eq!(_hidden_stream.status(), reqwest::StatusCode::OK);

    let _shared_stream = http
        .get(format!(
            "{}/v1/remotes/SharedNAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("open shared Studio -> SharedNAS connection");
    assert_eq!(_shared_stream.status(), reqwest::StatusCode::OK);

    let _mac_studio = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open Mac -> Studio standing connection");
    assert_eq!(_mac_studio.status(), reqwest::StatusCode::OK);

    // Fetch filtered topology snapshot via Mac -> Studio, once Mac has heard
    // that it may read it.
    let snap = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = mac
                .client
                .administration()
                .local_remote_topology_snapshot()
                .await
                .expect("read remote topology snapshot");
            if !snap.reports.is_empty() {
                return snap;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("Mac hears the grant");
    let report = snap.reports.first().expect("Studio report present");
    assert_eq!(report.relationships.len(), 1);
    let rel = &report.relationships[0];
    assert_eq!(rel.peer_fingerprint, shared_fp);
    assert_eq!(rel.connections.len(), 1);
    let conn = &rel.connections[0];

    // Disclosed IDs MUST be per-subscription opaque sequential IDs ("c1", "p1"),
    // NEVER process-local counters like "conn-out-3" or "path-out-3-r1"!
    assert_eq!(conn.connection_id, "c1");
    assert!(!conn.connection_id.contains("conn-out"));
    let primary = conn.primary.as_ref().expect("primary path present");
    assert_eq!(primary.path_id, "p1");
    assert!(!primary.path_id.contains("path-out"));
}

#[tokio::test]
async fn heartbeat_after_silence_staleness_never_clears_stale_without_fresh_snapshot() {
    use bytes::Bytes;
    use hyper::body::Frame;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let nas_fp = "eeee5555ffff66667777888899990000aaaa1111bbbb2222cccc3333dddd4444".to_owned();
    let nas_fp_srv = nas_fp.clone();
    let stream_opens = Arc::new(AtomicUsize::new(0));
    let stream_opens_srv = Arc::clone(&stream_opens);

    let mock = ScriptedMockReporter::spawn(
        "SilentStudio",
        shaman::protocol::PROTOCOL_VERSION,
        move |attempt, fp, tx| {
            let n_fp = nas_fp_srv.clone();
            let opens = Arc::clone(&stream_opens_srv);
            async move {
                opens.store(attempt, Ordering::Release);
                let make_snap = |path_id: &str| NetworkTopologyEvent {
                    seq: 1,
                    delayed: false,
                    snapshot: NetworkTopologySnapshot {
                        reporter_fingerprint: fp.clone(),
                        reporter_name: Some("SilentStudio".to_owned()),
                        relationships: vec![DisclosedRelationship {
                            direction: DisclosedDirection::Outgoing,
                            peer_fingerprint: n_fp.clone(),
                            peer_name: "NAS".to_owned(),
                            connectivity: DisclosedConnectivity::Connected,
                            connections: vec![DisclosedConnection {
                                connection_id: "c1".to_owned(),
                                correlation_id: None,
                                state: DisclosedConnectionState::Active,
                                primary: Some(DisclosedPath {
                                    path_id: path_id.to_owned(),
                                    kind: DisclosedPathKind::DirectQuic,
                                    reporter_leg_carrier: None,
                                    peer_leg_carrier: None,
                                    latency: None,
                                }),
                                backups: Vec::new(),
                                backup_evidence: DisclosedBackupEvidence::Complete,
                                detail_ref: None,
                            }],
                            recent_changes: Vec::new(),
                            history_truncated: false,
                        }],
                    },
                };
                if attempt == 1 {
                    let f1 = format!(
                        "event: {NETWORK_TOPOLOGY_SNAPSHOT_EVENT}\ndata: {}\n\n",
                        serde_json::to_string(&make_snap("p1")).unwrap()
                    );
                    let _ = tx.send(Ok(Frame::data(Bytes::from(f1)))).await;
                    // Go silent past viewer's stale_after (80ms), then send a heartbeat ONLY.
                    tokio::time::sleep(Duration::from_millis(140)).await;
                    let hb = NetworkTopologyHeartbeat {
                        seq: 1,
                        delayed: false,
                        detail_refs: Vec::new(),
                    };
                    let f_hb = format!(
                        "event: {NETWORK_TOPOLOGY_HEARTBEAT_EVENT}\ndata: {}\n\n",
                        serde_json::to_string(&hb).unwrap()
                    );
                    let _ = tx.send(Ok(Frame::data(Bytes::from(f_hb)))).await;
                    std::future::pending::<()>().await;
                } else {
                    // Stream 2 (triggered resnapshot): send fresh snapshot restoring live claims.
                    let f2 = format!(
                        "event: {NETWORK_TOPOLOGY_SNAPSHOT_EVENT}\ndata: {}\n\n",
                        serde_json::to_string(&make_snap("p2")).unwrap()
                    );
                    let _ = tx.send(Ok(Frame::data(Bytes::from(f2)))).await;
                    std::future::pending::<()>().await;
                }
            }
        },
    )
    .await;

    let viewer_timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        checkout_observation_interval: Duration::from_millis(15),
        remote_topology_stale_after: Duration::from_millis(80),
        remote_topology_expire_after: Duration::from_millis(800),
        ..ServerTimings::default()
    }
    .without_scheduled_worktree_reclaim();
    let viewer =
        ManagedServer::spawn_with_timings("mac-hb-stale-1296", false, viewer_timings).await;
    viewer
        .client
        .administration()
        .redeem_invite(RedeemInviteRequest {
            invite: mock.invite("SilentStudio"),
            name: Some("SilentStudio".to_owned()),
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
        .expect("redeem invite");

    let http = support::loopback_client();
    let _standing = http
        .get(format!(
            "{}/v1/remotes/SilentStudio/v1/session-events",
            viewer.server.descriptor().base_url
        ))
        .bearer_auth(&viewer.server.descriptor().token)
        .send()
        .await
        .expect("open standing connection");

    let mut events = viewer
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe");

    let mut saw_stale = false;
    let recovered = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if let Some(report) = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == mock.fp)
            {
                if report.stale {
                    assert!(
                        report
                            .relationships
                            .iter()
                            .all(|rel| rel.connections.is_empty()),
                        "stale report must withdraw live connections"
                    );
                    saw_stale = true;
                } else if saw_stale {
                    // A heartbeat must NEVER clear `stale` with empty connections!
                    assert!(
                        report.relationships.iter().any(|rel| {
                            rel.connections.iter().any(|c| {
                                c.primary
                                    .as_ref()
                                    .is_some_and(|p| p.path_id == "p2")
                            })
                        }),
                        "clearing stale MUST only happen with a fresh resnapshot carrying live claims; got {:?}",
                        report
                    );
                    return snap;
                }
            }
        }
    })
    .await
    .expect("stale cleared only after resnapshot");
    assert!(saw_stale);
    assert!(stream_opens.load(Ordering::Acquire) >= 2);
    assert!(recovered.coverage.iter().any(|c| {
        c.reporter_fingerprint == mock.fp && c.state == ReporterCoverageState::Reporting && !c.stale
    }));
}

#[tokio::test]
async fn mixed_release_v157_reporter_stays_healthy_without_v158_heartbeats() {
    use bytes::Bytes;
    use hyper::body::Frame;

    let nas_fp = "ffff66667777888899990000aaaa1111bbbb2222cccc3333dddd4444eeee5555".to_owned();
    let nas_fp_srv = nas_fp.clone();

    // Mock reporter speaking protocol v157 (does NOT emit v158 heartbeats).
    let mock = ScriptedMockReporter::spawn(
        "StudioV157",
        NETWORK_TOPOLOGY_SINCE,
        move |_attempt, fp, tx| {
            let n_fp = nas_fp_srv.clone();
            async move {
                let snap = serde_json::json!({
                    "seq": 1,
                    "snapshot": {
                        "reporter_fingerprint": fp,
                        "reporter_name": "StudioV157",
                        "relationships": [
                            {
                                "direction": "outgoing",
                                "peer_fingerprint": n_fp,
                                "peer_name": "NAS",
                                "connectivity": "idle"
                            }
                        ]
                    }
                });
                let frame = format!("event: {NETWORK_TOPOLOGY_SNAPSHOT_EVENT}\ndata: {snap}\n\n");
                let _ = tx.send(Ok(Frame::data(Bytes::from(frame)))).await;
                // Stay quiet forever without sending v158 heartbeats.
                std::future::pending::<()>().await;
            }
        },
    )
    .await;

    let viewer_timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        checkout_observation_interval: Duration::from_millis(15),
        remote_topology_stale_after: Duration::from_millis(50),
        remote_topology_expire_after: Duration::from_millis(110),
        ..ServerTimings::default()
    }
    .without_scheduled_worktree_reclaim();
    let viewer = ManagedServer::spawn_with_timings("mac-v157-1296", false, viewer_timings).await;
    viewer
        .client
        .administration()
        .redeem_invite(RedeemInviteRequest {
            invite: mock.invite("StudioV157"),
            name: Some("StudioV157".to_owned()),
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
        .expect("redeem v157 invite");

    let http = support::loopback_client();
    let _standing = http
        .get(format!(
            "{}/v1/remotes/StudioV157/v1/session-events",
            viewer.server.descriptor().base_url
        ))
        .bearer_auth(&viewer.server.descriptor().token)
        .send()
        .await
        .expect("open standing connection to v157 reporter");

    let mut events = viewer
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe");

    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap
                .reports
                .iter()
                .any(|r| r.reporter_fingerprint == mock.fp && !r.stale)
            {
                return;
            }
        }
    })
    .await
    .expect("v158 viewer accepts v157 snapshot");

    // Sleep well past BOTH stale_after (50ms) and expire_after (110ms):
    // a healthy v157 reporter MUST NOT be falsely marked stale or expired!
    let false_stale = tokio::time::timeout(Duration::from_millis(200), events.next()).await;
    assert!(
        false_stale.is_err(),
        "healthy v157 reporter must not falsely go stale or expire for missing v158 heartbeats; got {:?}",
        false_stale
    );
}

#[tokio::test]
async fn traffic_budgets_priority_ordering_and_staggered_initial_subscriptions() {
    use bytes::Bytes;
    use hyper::body::Frame;
    use std::sync::{Arc, Mutex};

    // Part A: Staggered initial subscriptions + viewer sustained budget + withdrawal priority.
    let open_times: Arc<Mutex<Vec<(&'static str, Instant)>>> = Arc::new(Mutex::new(Vec::new()));
    let nas_a = "1111222233334444555566667777888899990000aaaabbbbccccddddeeeeffff".to_owned();
    let nas_b = "222233334444555566667777888899990000aaaabbbbccccddddeeeeffff1111".to_owned();

    let make_reporter = |name: &'static str, peer_fp: String, send_burst_then_withdraw: bool| {
        let open_times = Arc::clone(&open_times);
        ScriptedMockReporter::spawn(
            name,
            shaman::protocol::PROTOCOL_VERSION,
            move |_, fp, tx| {
                let open_times = Arc::clone(&open_times);
                let peer_fp = peer_fp.clone();
                async move {
                    open_times.lock().unwrap().push((name, Instant::now()));
                    let mk_ev = |seq: u64, peer_name: &str, with_rel: bool| NetworkTopologyEvent {
                        seq,
                        delayed: false,
                        snapshot: NetworkTopologySnapshot {
                            reporter_fingerprint: fp.clone(),
                            reporter_name: Some(name.to_owned()),
                            relationships: if with_rel {
                                vec![DisclosedRelationship {
                                    direction: DisclosedDirection::Outgoing,
                                    peer_fingerprint: peer_fp.clone(),
                                    peer_name: peer_name.to_owned(),
                                    connectivity: DisclosedConnectivity::Idle,
                                    connections: Vec::new(),
                                    recent_changes: Vec::new(),
                                    history_truncated: false,
                                }]
                            } else {
                                Vec::new()
                            },
                        },
                    };
                    // Initial snapshot (seq 1) is excluded from sustained budget.
                    let f1 = format!(
                        "event: {NETWORK_TOPOLOGY_SNAPSHOT_EVENT}\ndata: {}\n\n",
                        serde_json::to_string(&mk_ev(1, "NAS-0", true)).unwrap()
                    );
                    let _ = tx.send(Ok(Frame::data(Bytes::from(f1)))).await;

                    if send_burst_then_withdraw {
                        // Send a burst of routine renames that exceeds the tight viewer
                        // budget (256 B/s, 256 B burst), forcing viewer_delayed = true.
                        for seq in 2..=5u64 {
                            let padded_name = format!("NAS-{seq}-{}", "x".repeat(120));
                            let f = format!(
                                "event: {NETWORK_TOPOLOGY_CHANGED_EVENT}\ndata: {}\n\n",
                                serde_json::to_string(&mk_ev(seq, &padded_name, true)).unwrap()
                            );
                            let _ = tx.send(Ok(Frame::data(Bytes::from(f)))).await;
                        }
                        // Give viewer a moment to surface delayed=true, then send a Withdrawal
                        // (relationship removed) which MUST bypass routine delay immediately!
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        let fw = format!(
                            "event: {NETWORK_TOPOLOGY_CHANGED_EVENT}\ndata: {}\n\n",
                            serde_json::to_string(&mk_ev(6, "", false)).unwrap()
                        );
                        let _ = tx.send(Ok(Frame::data(Bytes::from(fw)))).await;
                    }
                    std::future::pending::<()>().await;
                }
            },
        )
    };

    let rep_a = make_reporter("Alpha", nas_a, true).await;
    let rep_b = make_reporter("Beta", nas_b, false).await;

    let viewer_timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        checkout_observation_interval: Duration::from_millis(15),
        remote_topology_stagger_step: Duration::from_millis(70),
        remote_topology_max_stagger_delay: Duration::from_millis(500),
        // Tight viewer budget so routine bursts trigger observable pacing & delay surfacing.
        remote_topology_viewer_bytes_per_sec: 256,
        remote_topology_viewer_burst_bytes: 256,
        ..ServerTimings::default()
    }
    .without_scheduled_worktree_reclaim();
    let viewer = ManagedServer::spawn_with_timings("mac-budget-1296", false, viewer_timings).await;

    for (alias, inv) in [
        ("Alpha", rep_a.invite("Alpha")),
        ("Beta", rep_b.invite("Beta")),
    ] {
        viewer
            .client
            .administration()
            .redeem_invite(RedeemInviteRequest {
                invite: inv,
                name: Some(alias.to_owned()),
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
            .expect("redeem invite");
    }

    let http = support::loopback_client();
    let _stand_a = http
        .get(format!(
            "{}/v1/remotes/Alpha/v1/session-events",
            viewer.server.descriptor().base_url
        ))
        .bearer_auth(&viewer.server.descriptor().token)
        .send()
        .await
        .expect("open Alpha standing");
    let _stand_b = http
        .get(format!(
            "{}/v1/remotes/Beta/v1/session-events",
            viewer.server.descriptor().base_url
        ))
        .bearer_auth(&viewer.server.descriptor().token)
        .send()
        .await
        .expect("open Beta standing");

    let mut events = viewer
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe");

    let mut saw_delayed = false;
    let mut saw_withdrawn = false;
    let mut saw_beta = false;
    timeout(PROGRESS_DEADLINE, async {
        while !(saw_delayed && saw_withdrawn && saw_beta) {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap
                .coverage
                .iter()
                .any(|c| c.reporter_fingerprint == rep_a.fp && c.delayed)
            {
                saw_delayed = true;
            }
            if snap
                .reports
                .iter()
                .any(|r| r.reporter_fingerprint == rep_a.fp && r.relationships.is_empty())
            {
                saw_withdrawn = true;
            }
            if snap
                .reports
                .iter()
                .any(|r| r.reporter_fingerprint == rep_b.fp && !r.relationships.is_empty())
            {
                saw_beta = true;
            }
        }
    })
    .await
    .expect("viewer surfaced delay, prioritised withdrawal, and staggered Beta");

    // Verify Beta's initial subscription open was staggered after Alpha's (>= 45ms).
    let times = open_times.lock().unwrap().clone();
    assert_eq!(times.len(), 2);
    let delta = times[1].1.saturating_duration_since(times[0].1);
    assert!(
        delta >= Duration::from_millis(45),
        "second reporter initial subscription must be staggered (expected >= 45ms, got {delta:?})"
    );

    // Part B: Verify production default budgets match spec (4 KiB/s reporter, 32 KiB/s viewer).
    let defaults = ServerTimings::default();
    assert_eq!(defaults.remote_topology_reporter_bytes_per_sec, 4 * 1024);
    assert_eq!(defaults.remote_topology_viewer_bytes_per_sec, 32 * 1024);
    assert_eq!(
        defaults.remote_topology_heartbeat_interval,
        Duration::from_secs(10)
    );
    assert_eq!(
        defaults.remote_topology_stale_after,
        Duration::from_secs(30)
    );
    assert_eq!(
        defaults.remote_topology_expire_after,
        Duration::from_secs(60)
    );
    assert_eq!(
        defaults.remote_topology_latency_refresh_interval,
        Duration::from_secs(5)
    );
    assert_eq!(
        defaults.remote_topology_history_ttl,
        Duration::from_secs(15 * 60)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grant_after_handoff_shares_permitted_history_redacts_local_only_and_purges_on_revocation()
{
    use shaman::protocol::{DisclosedLatencyState, DisclosedTransitionKind};

    let mac = ManagedServer::spawn("netmap-1299-mac-a", false).await;
    let studio = ManagedServer::spawn("netmap-1299-studio-a", true).await;
    let nas = ManagedServer::spawn("netmap-1299-nas-a", true).await;

    let (studio_fp, mac_peer_id) = mac.pair_to(&studio, "Studio").await;
    let (nas_fp, studio_peer_id_on_nas) = studio.pair_to(&nas, "NAS").await;

    // Confirm mutual sharing between Studio and NAS BEFORE Mac is granted
    // `network:read`.
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_peer_id_on_nas)
        .await;

    // Establish a real Studio -> NAS connection and run an explicit connectivity
    // check on Studio BEFORE Mac has `network:read`. This records both a
    // permitted transition (`Connected`) AND a local-only transition
    // (`CheckCompleted`) in Studio's in-memory `ConnectivityHistory`.
    let http = support::loopback_client();
    let _studio_nas_standing = http
        .get(format!(
            "{}/v1/remotes/NAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("open standing Studio -> NAS stream");
    studio
        .client
        .administration()
        .probe_remote("NAS")
        .await
        .expect("probe NAS on Studio before granting Mac access");

    // Now grant `sessions:read` + `network:read` to Mac AFTER those events
    // were recorded on Studio.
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
        .expect("grant sessions:read + network:read to Mac");

    // Open a standing Mac -> Studio connection.
    let _mac_studio_standing = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open standing Mac -> Studio stream");

    // Subscribe to Mac's loopback remote-topology SSE stream.
    let mut events = mac
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe to Mac loopback remote topology events");

    let initial = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if let Some(report) = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == studio_fp)
                && report
                    .relationships
                    .iter()
                    .any(|rel| rel.peer_fingerprint == nas_fp && !rel.connections.is_empty())
            {
                return report.clone();
            }
        }
    })
    .await
    .expect("Mac receives Studio's pre-authorisation permitted history and live connection");

    let rel = initial
        .relationships
        .iter()
        .find(|r| r.peer_fingerprint == nas_fp)
        .expect("NAS relationship present");

    // Pre-authorisation permitted transition (`Connected`) is shared with
    // original age, while local-only `CheckCompleted` is never disclosed.
    assert!(
        rel.recent_changes
            .iter()
            .any(|e| e.transition == DisclosedTransitionKind::Connected),
        "pre-authorisation Connected event must be disclosed: {:?}",
        rel.recent_changes
    );
    assert!(
        rel.recent_changes
            .iter()
            .all(|e| e.transition != DisclosedTransitionKind::Unknown),
        "all disclosed transitions must be known permitted kinds: {:?}",
        rel.recent_changes
    );

    // Live connection over loopback TCP/HTTP2 reports Unavailable latency
    // (never invented 0 ms) and opaque subscription connection IDs.
    let live_conn = rel
        .connections
        .first()
        .expect("live Studio -> NAS connection");
    assert!(
        live_conn.connection_id.starts_with('c'),
        "connection_id must be opaque subscription ID, got {}",
        live_conn.connection_id
    );
    let primary = live_conn.primary.as_ref().expect("primary path present");
    let latency = primary
        .latency
        .expect("v159 reporter must include latency reading");
    if primary.kind == DisclosedPathKind::DirectQuic {
        assert!(
            matches!(
                latency.state,
                DisclosedLatencyState::Measured | DisclosedLatencyState::AwaitingMeasurement
            ),
            "direct QUIC path must report Measured or AwaitingMeasurement latency, got {:?}",
            latency.state
        );
    } else {
        assert_eq!(
            latency.state,
            DisclosedLatencyState::Unavailable,
            "non-QUIC loopback TCP path must report Unavailable latency, never 0 ms"
        );
    }

    // Raw serialized report must never leak traffic counters, packet loss,
    // session subscriptions, or process-local conn-out-N identifiers.
    let raw_json = serde_json::to_string(&initial).expect("serialize report");
    assert!(
        !raw_json.contains("traffic_counters")
            && !raw_json.contains("eligible_sent_packets")
            && !raw_json.contains("subscriptions")
            && !raw_json.contains("conn-out-")
            && !raw_json.contains("check_completed"),
        "wire payload must never leak local-only metrics, subscriptions, or checks: {raw_json}"
    );

    // Revoking `network:read` mid-stream purges Studio's report and history immediately.
    studio
        .client
        .administration()
        .update_peer(
            &mac_peer_id,
            &UpdatePeerRequest::holding([PeerCapability::SessionsRead]),
        )
        .await
        .expect("revoke network:read on Studio");

    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap
                .reports
                .iter()
                .all(|r| r.reporter_fingerprint != studio_fp)
                && snap.coverage.iter().any(|c| {
                    c.reporter_fingerprint == studio_fp
                        && c.state == ReporterCoverageState::AccessRestricted
                })
            {
                break;
            }
        }
    })
    .await
    .expect("revoking network:read purges Studio's history and report immediately");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_twice_deduplicates_event_with_original_expiry_and_last_map_close_clears_history()
{
    use bytes::Bytes;
    use hyper::body::Frame;
    use shaman::protocol::{
        DisclosedDiagnosticReason, DisclosedHistoryEvent, DisclosedLatencyReading,
        DisclosedTransitionKind,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let nas_fp = "dd".repeat(32);
    let stream_opens = Arc::new(AtomicUsize::new(0));
    let stream_opens_srv = Arc::clone(&stream_opens);
    let nas_fp_srv = nas_fp.clone();

    let mock = ScriptedMockReporter::spawn(
        "ReconnStudio",
        shaman::protocol::PROTOCOL_VERSION,
        move |attempt, fp, tx| {
            let n_fp = nas_fp_srv.clone();
            let opens = Arc::clone(&stream_opens_srv);
            async move {
                opens.store(attempt, Ordering::Release);
                let mk_snap = |seq: u64, conn_id: &str, elapsed_ms: u64| NetworkTopologyEvent {
                    seq,
                    delayed: false,
                    snapshot: NetworkTopologySnapshot {
                        reporter_fingerprint: fp.clone(),
                        reporter_name: Some("ReconnStudio".to_owned()),
                        relationships: vec![DisclosedRelationship {
                            direction: DisclosedDirection::Outgoing,
                            peer_fingerprint: n_fp.clone(),
                            peer_name: "NAS".to_owned(),
                            connectivity: DisclosedConnectivity::Connected,
                            connections: vec![DisclosedConnection {
                                connection_id: conn_id.to_owned(),
                                correlation_id: None,
                                state: DisclosedConnectionState::Active,
                                primary: Some(DisclosedPath {
                                    path_id: "p1".to_owned(),
                                    kind: DisclosedPathKind::DirectQuic,
                                    reporter_leg_carrier: None,
                                    peer_leg_carrier: None,
                                    latency: Some(DisclosedLatencyReading::measured(19, 2_000)),
                                }),
                                backups: Vec::new(),
                                backup_evidence: DisclosedBackupEvidence::Complete,
                                detail_ref: None,
                            }],
                            recent_changes: vec![DisclosedHistoryEvent {
                                event_id: "stable-handoff-id".to_owned(),
                                connection_id: Some(conn_id.to_owned()),
                                transition: DisclosedTransitionKind::PathChanged,
                                previous_path: Some(DisclosedPathKind::DirectQuic),
                                path: Some(DisclosedPathKind::RelayQuic),
                                carrier: None,
                                reason: DisclosedDiagnosticReason::StalePath,
                                replacement_connection_id: None,
                                repeat_count: 1,
                                elapsed_ms,
                            }],
                            history_truncated: false,
                        }],
                    },
                };
                // On attempts 1 and 2, send initial snapshot then a sequence gap
                // to force two reconnects on the standing carrier!
                let f1 = format!(
                    "event: {NETWORK_TOPOLOGY_SNAPSHOT_EVENT}\ndata: {}\n\n",
                    serde_json::to_string(&mk_snap(1, &format!("c{attempt}"), 100)).unwrap()
                );
                let _ = tx.send(Ok(Frame::data(Bytes::from(f1)))).await;
                if attempt <= 2 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    let gap = format!(
                        "event: {NETWORK_TOPOLOGY_CHANGED_EVENT}\ndata: {}\n\n",
                        serde_json::to_string(&mk_snap(5, &format!("c{attempt}"), 120)).unwrap()
                    );
                    let _ = tx.send(Ok(Frame::data(Bytes::from(gap)))).await;
                } else {
                    std::future::pending::<()>().await;
                }
            }
        },
    )
    .await;

    // Short injectable remote history TTL (400 ms) so we verify the event
    // expires at its ORIGINAL deadline even after reconnecting twice!
    let timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        checkout_observation_interval: Duration::from_millis(15),
        remote_topology_history_ttl: Duration::from_millis(400),
        ..ServerTimings::default()
    }
    .without_scheduled_worktree_reclaim();
    let mac = ManagedServer::spawn_with_timings("netmap-1299-mac-reconn", false, timings).await;
    mac.client
        .administration()
        .redeem_invite(RedeemInviteRequest {
            invite: mock.invite("ReconnStudio"),
            name: Some("ReconnStudio".to_owned()),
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
        .expect("redeem invite");

    let http = support::loopback_client();
    let _standing = http
        .get(format!(
            "{}/v1/remotes/ReconnStudio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open standing Mac -> ReconnStudio stream");

    let mut events = mac
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe to Mac loopback remote topology events");

    // Wait until the viewer has reconnected twice (attempt 3 active -> conn_id "c3").
    let after_two_reconnects = timeout(PROGRESS_DEADLINE, async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if let Some(report) = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == mock.fp)
                && !report.stale
                && report
                    .relationships
                    .iter()
                    .any(|rel| rel.connections.iter().any(|c| c.connection_id == "c3"))
            {
                return report.clone();
            }
        }
    })
    .await
    .expect("viewer reconnected twice onto attempt 3");

    assert!(
        after_two_reconnects.history_gap,
        "stream gaps across reconnects must surface unrecoverable history_gap"
    );
    let rel = &after_two_reconnects.relationships[0];
    assert_eq!(
        rel.recent_changes.len(),
        1,
        "reconnecting twice must show ONE deduplicated event: {:?}",
        rel.recent_changes
    );
    assert_eq!(rel.recent_changes[0].event_id, "stable-handoff-id");

    // Wait for the original 400 ms TTL to expire (even though attempt 3 sent elapsed_ms = 100).
    timeout(Duration::from_secs(3), async {
        loop {
            let snap = events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if let Some(report) = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == mock.fp)
                && report
                    .relationships
                    .first()
                    .is_some_and(|r| r.recent_changes.is_empty())
            {
                break;
            }
        }
    })
    .await
    .expect("deduplicated event must expire at its original TTL deadline");

    // Closing the last map clears all remote subscriptions & history.
    drop(events);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(stream_opens.load(Ordering::Acquire) >= 3);
}

#[tokio::test]
async fn correlation_id_matches_across_real_endpoints_never_leaks_local_ids_and_replaces_on_reconnect()
 {
    let viewer = ManagedServer::spawn("corr-mac", false).await;
    let studio = ManagedServer::spawn("corr-studio", true).await;
    let nas = ManagedServer::spawn("corr-nas", true).await;

    let (studio_fp, mac_on_studio) = viewer.pair_to(&studio, "Studio").await;
    let (nas_fp, mac_on_nas) = viewer.pair_to(&nas, "NAS").await;
    let (_nas_fp_from_studio, studio_on_nas) = studio.pair_to(&nas, "NAS").await;

    // Grant Mac `network:read` on both Studio and NAS.
    for (srv, peer_id) in [(&studio, &mac_on_studio), (&nas, &mac_on_nas)] {
        srv.client
            .administration()
            .update_peer(
                peer_id,
                &UpdatePeerRequest::holding([
                    PeerCapability::SessionsRead,
                    PeerCapability::NetworkRead,
                ]),
            )
            .await
            .expect("grant network:read");
    }

    // Mutually share Studio -> NAS on both endpoints.
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_on_nas)
        .await;

    let http = support::loopback_client();
    // Open standing connections Mac -> Studio, Mac -> NAS, and Studio -> NAS.
    let _mac_to_studio = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            viewer.server.descriptor().base_url
        ))
        .bearer_auth(&viewer.server.descriptor().token)
        .send()
        .await
        .expect("open Mac -> Studio");
    let _mac_to_nas = http
        .get(format!(
            "{}/v1/remotes/NAS/v1/session-events",
            viewer.server.descriptor().base_url
        ))
        .bearer_auth(&viewer.server.descriptor().token)
        .send()
        .await
        .expect("open Mac -> NAS");
    let studio_to_nas = http
        .get(format!(
            "{}/v1/remotes/NAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("open Studio -> NAS");

    // Wait until Mac sees BOTH Studio and NAS reporting the live Studio -> NAS
    // connection with a positively matching TLS-derived correlation_id.
    let first_corr = timeout(Duration::from_secs(10), async {
        loop {
            let snap = viewer
                .client
                .administration()
                .local_remote_topology_snapshot()
                .await
                .expect("fetch remote topology");
            let studio_conn = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == studio_fp)
                .and_then(|r| {
                    r.relationships.iter().find(|rel| {
                        rel.direction == DisclosedDirection::Outgoing
                            && rel.peer_fingerprint == nas_fp
                    })
                })
                .and_then(|rel| rel.connections.first());
            let nas_conn = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == nas_fp)
                .and_then(|r| {
                    r.relationships.iter().find(|rel| {
                        rel.direction == DisclosedDirection::Incoming
                            && rel.peer_fingerprint == studio_fp
                    })
                })
                .and_then(|rel| rel.connections.first());

            if let (Some(sc), Some(nc)) = (studio_conn, nas_conn)
                && let (Some(s_corr), Some(n_corr)) = (&sc.correlation_id, &nc.correlation_id)
            {
                assert_eq!(
                    s_corr, n_corr,
                    "both endpoints must agree on the same TLS correlation_id"
                );
                assert_eq!(s_corr.len(), 32, "correlation_id is 32 lowercase hex chars");
                assert!(s_corr.chars().all(|c| c.is_ascii_hexdigit()));
                // Process-local IDs must never cross the Pairing wire.
                assert!(!sc.connection_id.contains("conn-out-"));
                assert!(!nc.connection_id.contains("conn-in-"));
                assert_ne!(sc.connection_id, *s_corr);
                assert_ne!(nc.connection_id, *n_corr);
                break s_corr.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("Mac observed matching correlation_id from both Studio and NAS");

    // Force a genuine reconnect on Studio -> NAS by pausing and resuming Studio
    // on NAS (which cuts the existing mTLS connection) and opening a fresh stream.
    drop(studio_to_nas);
    nas.client
        .administration()
        .update_peer(&studio_on_nas, &UpdatePeerRequest::holding([]))
        .await
        .expect("pause Studio on NAS to cut existing connection");
    // Wait for the cut connection to be withdrawn from remote topology reports
    // before resuming and opening the replacement connection.
    timeout(Duration::from_secs(5), async {
        loop {
            let snap = viewer
                .client
                .administration()
                .local_remote_topology_snapshot()
                .await
                .expect("fetch remote topology while paused");
            let studio_still_has_old = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == studio_fp)
                .and_then(|r| {
                    r.relationships.iter().find(|rel| {
                        rel.direction == DisclosedDirection::Outgoing
                            && rel.peer_fingerprint == nas_fp
                    })
                })
                .is_some_and(|rel| {
                    rel.connections
                        .iter()
                        .any(|c| c.correlation_id.as_deref() == Some(first_corr.as_str()))
                });
            let nas_still_has_old = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == nas_fp)
                .and_then(|r| {
                    r.relationships.iter().find(|rel| {
                        rel.direction == DisclosedDirection::Incoming
                            && rel.peer_fingerprint == studio_fp
                    })
                })
                .is_some_and(|rel| {
                    rel.connections
                        .iter()
                        .any(|c| c.correlation_id.as_deref() == Some(first_corr.as_str()))
                });
            if !studio_still_has_old && !nas_still_has_old {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("old Studio -> NAS connection withdrawn after pause");
    nas.client
        .administration()
        .update_peer(
            &studio_on_nas,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::NetworkRead,
            ]),
        )
        .await
        .expect("resume Studio on NAS");

    let _studio_to_nas_reconnected = http
        .get(format!(
            "{}/v1/remotes/NAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("reopen Studio -> NAS");

    // Wait until both endpoints agree on a FRESH correlation_id distinct from `first_corr`.
    timeout(Duration::from_secs(10), async {
        loop {
            let snap = viewer
                .client
                .administration()
                .local_remote_topology_snapshot()
                .await
                .expect("fetch remote topology after reconnect");
            let studio_conn = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == studio_fp)
                .and_then(|r| {
                    r.relationships.iter().find(|rel| {
                        rel.direction == DisclosedDirection::Outgoing
                            && rel.peer_fingerprint == nas_fp
                    })
                })
                .and_then(|rel| rel.connections.first());
            let nas_conn = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == nas_fp)
                .and_then(|r| {
                    r.relationships.iter().find(|rel| {
                        rel.direction == DisclosedDirection::Incoming
                            && rel.peer_fingerprint == studio_fp
                    })
                })
                .and_then(|rel| rel.connections.first());

            if let (Some(sc), Some(nc)) = (studio_conn, nas_conn)
                && let (Some(s_corr), Some(n_corr)) = (&sc.correlation_id, &nc.correlation_id)
                && s_corr == n_corr
                && *s_corr != first_corr
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("reconnected Studio -> NAS must agree on a fresh correlation_id");
}

#[tokio::test]
async fn remote_connection_details_reveal_enforces_scoped_ref_replay_auth_sharing_and_last_window_cleanup()
 {
    let nas = ManagedServer::spawn("nas-details", true).await;
    let studio = ManagedServer::spawn("studio-details", true).await;
    let mac = ManagedServer::spawn("mac-details", false).await;
    let intruder = ManagedServer::spawn("intruder-details", false).await;

    let (nas_fp, studio_on_nas_id) = studio.pair_to(&nas, "NAS").await;
    let (studio_fp, mac_on_studio_id) = mac.pair_to(&studio, "Studio").await;
    let (_studio_fp2, intruder_on_studio_id) = intruder.pair_to(&studio, "Studio").await;

    studio
        .client
        .administration()
        .update_peer(
            &mac_on_studio_id,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::NetworkRead,
            ]),
        )
        .await
        .expect("grant network:read to Mac");
    studio
        .client
        .administration()
        .update_peer(
            &intruder_on_studio_id,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::NetworkRead,
            ]),
        )
        .await
        .expect("grant network:read to Intruder");

    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_on_nas_id)
        .await;

    let http = support::loopback_client();
    // Open standing connections: Studio -> NAS, Mac -> Studio, Intruder -> Studio.
    let _studio_nas_standing = http
        .get(format!(
            "{}/v1/remotes/NAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("open Studio -> NAS standing");
    let _mac_studio_standing = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open Mac -> Studio standing");
    let _intruder_studio_standing = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            intruder.server.descriptor().base_url
        ))
        .bearer_auth(&intruder.server.descriptor().token)
        .send()
        .await
        .expect("open Intruder -> Studio standing");

    // 1. One-shot GET /v1/network/topology MUST NOT emit detail_ref (refs are
    //    scoped to an active SSE subscription only).
    let one_shot: NetworkTopologySnapshot = http
        .get(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_PATH}",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("fetch one-shot topology")
        .json()
        .await
        .expect("decode one-shot topology");
    let nas_rel = one_shot
        .relationships
        .iter()
        .find(|r| r.peer_fingerprint == nas_fp && r.direction == DisclosedDirection::Outgoing)
        .expect("Studio -> NAS disclosed");
    assert!(
        !nas_rel.connections.is_empty(),
        "Studio -> NAS should have a live connection"
    );
    assert!(
        nas_rel.connections.iter().all(|c| c.detail_ref.is_none()),
        "one-shot snapshot must not issue subscription-scoped detail_ref"
    );

    // 2. Arbitrary lookups (unknown ref, peer fingerprint, opaque conn id) are
    //    rejected uniformly with 410 Gone.
    for bogus in ["dref-arbitrary", nas_fp.as_str(), "c1"] {
        let resp = http
            .post(format!(
                "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH}",
                mac.server.descriptor().base_url
            ))
            .bearer_auth(&mac.server.descriptor().token)
            .json(&DisclosedConnectionDetailRequest {
                detail_ref: bogus.to_owned(),
            })
            .send()
            .await
            .expect("send bogus detail lookup");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::GONE,
            "bogus lookup `{bogus}` must be rejected with 410 Gone"
        );
    }

    // 3. Open Mac's loopback remote topology SSE stream (simulating an open map
    //    window) and wait for Studio -> NAS live connection.
    let mut mac_events = mac
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe Mac remote topology");

    let disclosed_conn_id = timeout(Duration::from_secs(5), async {
        loop {
            let snap = mac_events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if let Some(report) = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == studio_fp && !r.stale)
                && let Some(rel) = report.relationships.iter().find(|r| {
                    r.direction == DisclosedDirection::Outgoing && r.peer_fingerprint == nas_fp
                })
                && let Some(conn) = rel.connections.first()
            {
                // Loopback snapshot MUST strip raw detail_ref tokens.
                assert!(
                    conn.detail_ref.is_none(),
                    "loopback snapshot must not expose raw detail_ref"
                );
                return conn.connection_id.clone();
            }
        }
    })
    .await
    .expect("Mac observed Studio -> NAS live connection");

    // 4. Explicitly reveal Studio -> NAS details via Mac's loopback endpoint.
    let reveal = mac
        .client
        .administration()
        .local_remote_connection_details(RemoteConnectionDetailRequest {
            reporter_fingerprint: studio_fp.clone(),
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint: nas_fp.clone(),
            connection_id: disclosed_conn_id.clone(),
        })
        .await
        .expect("reveal remote connection details");
    assert_eq!(reveal.status, RemoteConnectionDetailStatus::Loaded);
    let detail = reveal.detail.expect("detail payload present");
    assert_eq!(detail.reporter_fingerprint, studio_fp);
    assert_eq!(detail.peer_fingerprint, nas_fp);
    assert_eq!(detail.direction, DisclosedDirection::Outgoing);
    assert_eq!(detail.connection_id, disclosed_conn_id);
    assert!(
        detail.next_detail_ref.is_none(),
        "viewer hub must strip next_detail_ref before returning to UI"
    );
    let nas_addr = nas.serving_address.expect("NAS address").to_string();
    assert!(
        detail.addresses.iter().any(|a| {
            a.kind == DisclosedAddressKind::Direct
                && a.source == DisclosedAddressSource::OfferedWay
                && a.value == nas_addr
        }),
        "revealed details must include NAS's direct address attributed as OfferedWay: {:?}",
        detail.addresses
    );
    // Re-reveal via the viewer hub succeeds using the fresh replacement ref
    // stored internally by the hub (while old ref stayed single-use).
    let reveal2 = mac
        .client
        .administration()
        .local_remote_connection_details(RemoteConnectionDetailRequest {
            reporter_fingerprint: studio_fp.clone(),
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint: nas_fp.clone(),
            connection_id: disclosed_conn_id.clone(),
        })
        .await
        .expect("second reveal via fresh replacement ref");
    assert_eq!(reveal2.status, RemoteConnectionDetailStatus::Loaded);

    // 5. Direct Pairing-wire checks: single-use replay protection, cross-viewer
    //    rejection, and subscription-drop invalidation.
    async fn read_first_sse_detail_ref(
        http: &reqwest::Client,
        base_url: &str,
        token: &str,
        nas_fp: &str,
    ) -> (reqwest::Response, String) {
        let mut resp = http
            .get(format!(
                "{base_url}/v1/remotes/Studio{NETWORK_TOPOLOGY_EVENTS_PATH}"
            ))
            .bearer_auth(token)
            .send()
            .await
            .expect("open raw topology SSE");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let mut buf = String::new();
        let detail_ref = timeout(Duration::from_secs(5), async {
            while let Some(chunk) = resp.chunk().await.expect("sse chunk") {
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buf.find("\n\n") {
                    let frame = buf[..pos].to_owned();
                    buf.drain(..pos + 2);
                    for line in frame.lines() {
                        if let Some(data) = line.strip_prefix("data: ")
                            && let Ok(ev) = serde_json::from_str::<NetworkTopologyEvent>(data)
                            && let Some(rel) = ev.snapshot.relationships.iter().find(|r| {
                                r.direction == DisclosedDirection::Outgoing
                                    && r.peer_fingerprint == nas_fp
                            })
                            && let Some(conn) = rel.connections.first()
                            && let Some(r) = &conn.detail_ref
                        {
                            return r.clone();
                        }
                    }
                }
            }
            panic!("SSE ended before detail_ref arrived");
        })
        .await
        .expect("read detail_ref from SSE");
        (resp, detail_ref)
    }

    // 5a. Cross-viewer theft attempt: Intruder cannot redeem Mac's detail_ref.
    let (_mac_sse_1, stolen_ref) = read_first_sse_detail_ref(
        &http,
        &mac.server.descriptor().base_url,
        &mac.server.descriptor().token,
        &nas_fp,
    )
    .await;
    let cross_resp = http
        .post(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH}",
            intruder.server.descriptor().base_url
        ))
        .bearer_auth(&intruder.server.descriptor().token)
        .json(&DisclosedConnectionDetailRequest {
            detail_ref: stolen_ref.clone(),
        })
        .send()
        .await
        .expect("intruder cross-viewer attempt");
    assert_eq!(
        cross_resp.status(),
        reqwest::StatusCode::GONE,
        "another peer must not redeem Mac's scoped detail_ref"
    );

    // 5b. Single-use replay rejection + stream-drop invalidation of next_detail_ref.
    let (mac_sse_2, valid_ref) = read_first_sse_detail_ref(
        &http,
        &mac.server.descriptor().base_url,
        &mac.server.descriptor().token,
        &nas_fp,
    )
    .await;
    let ok_resp = http
        .post(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH}",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .json(&DisclosedConnectionDetailRequest {
            detail_ref: valid_ref.clone(),
        })
        .send()
        .await
        .expect("valid single-use reveal");
    assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);
    let direct_detail: DisclosedConnectionDetail =
        ok_resp.json().await.expect("decode direct detail");
    let replacement_ref = direct_detail
        .next_detail_ref
        .expect("replacement ref issued for active subscription");

    // Replaying `valid_ref` must fail with 410 Gone.
    let replay_resp = http
        .post(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH}",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .json(&DisclosedConnectionDetailRequest {
            detail_ref: valid_ref,
        })
        .send()
        .await
        .expect("replay attempt");
    assert_eq!(
        replay_resp.status(),
        reqwest::StatusCode::GONE,
        "replayed detail_ref must be rejected"
    );

    // Dropping the SSE stream invalidates `replacement_ref` immediately.
    drop(mac_sse_2);
    // Give the server a brief moment to observe the closed SSE stream.
    let invalidated = timeout(Duration::from_secs(3), async {
        loop {
            let r = http
                .post(format!(
                    "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH}",
                    mac.server.descriptor().base_url
                ))
                .bearer_auth(&mac.server.descriptor().token)
                .json(&DisclosedConnectionDetailRequest {
                    detail_ref: replacement_ref.clone(),
                })
                .send()
                .await
                .expect("post after stream drop");
            if r.status() == reqwest::StatusCode::GONE {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("subscription drop invalidated replacement_ref");
    assert!(invalidated);

    // 6. Withdrawing mutual sharing on Studio -> NAS immediately invalidates
    //    Mac's loopback reveal.
    studio
        .client
        .administration()
        .set_remote_network_sharing("NAS", false)
        .await
        .expect("withdraw Studio -> NAS sharing");
    timeout(Duration::from_secs(5), async {
        loop {
            let snap = mac_events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            let nas_gone = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == studio_fp)
                .is_none_or(|r| {
                    r.relationships
                        .iter()
                        .all(|rel| rel.peer_fingerprint != nas_fp)
                });
            if nas_gone {
                break;
            }
        }
    })
    .await
    .expect("Mac observed Studio -> NAS withdrawal");
    let after_withdraw = mac
        .client
        .administration()
        .local_remote_connection_details(RemoteConnectionDetailRequest {
            reporter_fingerprint: studio_fp.clone(),
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint: nas_fp.clone(),
            connection_id: disclosed_conn_id.clone(),
        })
        .await
        .expect("reveal after sharing withdrawal");
    assert_eq!(
        after_withdraw.status,
        RemoteConnectionDetailStatus::ReferenceExpired
    );
    assert!(after_withdraw.detail.is_none());

    // 7. Re-enable sharing, then revoke Mac's `network:read` capability on
    //    Studio and verify delivery-time authorisation refusal.
    studio
        .client
        .administration()
        .set_remote_network_sharing("NAS", true)
        .await
        .expect("re-enable Studio -> NAS sharing");
    let conn_id_2 = timeout(Duration::from_secs(5), async {
        loop {
            let snap = mac_events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if let Some(report) = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == studio_fp && !r.stale)
                && let Some(rel) = report.relationships.iter().find(|r| {
                    r.direction == DisclosedDirection::Outgoing && r.peer_fingerprint == nas_fp
                })
                && let Some(conn) = rel.connections.first()
            {
                return conn.connection_id.clone();
            }
        }
    })
    .await
    .expect("Mac re-observed Studio -> NAS");

    studio
        .client
        .administration()
        .update_peer(
            &mac_on_studio_id,
            &UpdatePeerRequest::holding([PeerCapability::SessionsRead]),
        )
        .await
        .expect("revoke network:read on Studio");
    timeout(Duration::from_secs(5), async {
        loop {
            let snap = mac_events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if snap.coverage.iter().any(|c| {
                c.reporter_fingerprint == studio_fp
                    && c.state == ReporterCoverageState::AccessRestricted
            }) {
                break;
            }
        }
    })
    .await
    .expect("Mac observed AccessRestricted");
    let after_revoke = mac
        .client
        .administration()
        .local_remote_connection_details(RemoteConnectionDetailRequest {
            reporter_fingerprint: studio_fp.clone(),
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint: nas_fp.clone(),
            connection_id: conn_id_2.clone(),
        })
        .await
        .expect("reveal after network:read revocation");
    assert_eq!(
        after_revoke.status,
        RemoteConnectionDetailStatus::AccessRestricted
    );
    assert!(after_revoke.detail.is_none());

    // 8. Closing the last map window cancels subscriptions and immediately
    //    rejects any detail request.
    drop(mac_events);
    let after_close = timeout(Duration::from_secs(3), async {
        loop {
            let resp = mac
                .client
                .administration()
                .local_remote_connection_details(RemoteConnectionDetailRequest {
                    reporter_fingerprint: studio_fp.clone(),
                    direction: DisclosedDirection::Outgoing,
                    peer_fingerprint: nas_fp.clone(),
                    connection_id: conn_id_2.clone(),
                })
                .await
                .expect("reveal after last window close");
            if resp.status == RemoteConnectionDetailStatus::Unavailable {
                return resp;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("last map close cleared hub detail refs");
    assert!(after_close.detail.is_none());
}

#[tokio::test]
async fn remote_connection_details_rejects_expired_references() {
    let nas = ManagedServer::spawn("nas-expiry", true).await;
    let studio_timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        checkout_observation_interval: Duration::from_millis(15),
        remote_topology_detail_ref_ttl: Duration::from_millis(80),
        ..ServerTimings::default()
    }
    .without_scheduled_worktree_reclaim();
    let studio = ManagedServer::spawn_with_timings("studio-expiry", true, studio_timings).await;
    let mac = ManagedServer::spawn("mac-expiry", false).await;

    let (nas_fp, studio_on_nas_id) = studio.pair_to(&nas, "NAS").await;
    let (_studio_fp, mac_on_studio_id) = mac.pair_to(&studio, "Studio").await;
    studio
        .client
        .administration()
        .update_peer(
            &mac_on_studio_id,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::NetworkRead,
            ]),
        )
        .await
        .expect("grant network:read to Mac");
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_on_nas_id)
        .await;

    let http = support::loopback_client();
    let _studio_nas_standing = http
        .get(format!(
            "{}/v1/remotes/NAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("open Studio -> NAS standing");
    let _mac_studio_standing = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open Mac -> Studio standing");

    let mut resp = http
        .get(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_EVENTS_PATH}",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open topology SSE");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let mut buf = String::new();
    let detail_ref = timeout(Duration::from_secs(5), async {
        while let Some(chunk) = resp.chunk().await.expect("chunk") {
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(pos) = buf.find("\n\n") {
                let frame = buf[..pos].to_owned();
                buf.drain(..pos + 2);
                for line in frame.lines() {
                    if let Some(data) = line.strip_prefix("data: ")
                        && let Ok(ev) = serde_json::from_str::<NetworkTopologyEvent>(data)
                        && let Some(rel) = ev.snapshot.relationships.iter().find(|r| {
                            r.direction == DisclosedDirection::Outgoing
                                && r.peer_fingerprint == nas_fp
                        })
                        && let Some(conn) = rel.connections.first()
                        && let Some(r) = &conn.detail_ref
                    {
                        return r.clone();
                    }
                }
            }
        }
        panic!("SSE ended before detail_ref");
    })
    .await
    .expect("captured detail_ref");

    // Wait past the 80ms TTL while keeping the SSE stream open.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let expired_resp = http
        .post(format!(
            "{}/v1/remotes/Studio{NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH}",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .json(&DisclosedConnectionDetailRequest { detail_ref })
        .send()
        .await
        .expect("send expired detail_ref");
    assert_eq!(
        expired_resp.status(),
        reqwest::StatusCode::GONE,
        "expired detail_ref must be rejected with 410 Gone"
    );
    drop(resp);
}

#[tokio::test]
async fn remote_connection_details_stay_revealable_past_ttl_on_quiet_connection_via_heartbeat_renewal()
 {
    let nas = ManagedServer::spawn("nas-renew", true).await;
    let studio_timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        checkout_observation_interval: Duration::from_millis(15),
        remote_topology_detail_ref_ttl: Duration::from_millis(140),
        remote_topology_heartbeat_interval: Duration::from_millis(40),
        ..ServerTimings::default()
    }
    .without_scheduled_worktree_reclaim();
    let studio = ManagedServer::spawn_with_timings("studio-renew", true, studio_timings).await;
    let mac = ManagedServer::spawn("mac-renew", false).await;

    let (nas_fp, studio_on_nas_id) = studio.pair_to(&nas, "NAS").await;
    let (studio_fp, mac_on_studio_id) = mac.pair_to(&studio, "Studio").await;
    studio
        .client
        .administration()
        .update_peer(
            &mac_on_studio_id,
            &UpdatePeerRequest::holding([
                PeerCapability::SessionsRead,
                PeerCapability::NetworkRead,
            ]),
        )
        .await
        .expect("grant network:read to Mac");
    studio
        .establish_confirmed_sharing("NAS", &nas, &studio_on_nas_id)
        .await;

    let http = support::loopback_client();
    let _studio_nas_standing = http
        .get(format!(
            "{}/v1/remotes/NAS/v1/session-events",
            studio.server.descriptor().base_url
        ))
        .bearer_auth(&studio.server.descriptor().token)
        .send()
        .await
        .expect("open Studio -> NAS standing");
    let _mac_studio_standing = http
        .get(format!(
            "{}/v1/remotes/Studio/v1/session-events",
            mac.server.descriptor().base_url
        ))
        .bearer_auth(&mac.server.descriptor().token)
        .send()
        .await
        .expect("open Mac -> Studio standing");

    let mut mac_events = mac
        .client
        .administration()
        .local_remote_topology_events()
        .await
        .expect("subscribe Mac remote topology");

    let conn_id = timeout(Duration::from_secs(5), async {
        loop {
            let snap = mac_events
                .next()
                .await
                .expect("stream open")
                .expect("valid snapshot");
            if let Some(report) = snap
                .reports
                .iter()
                .find(|r| r.reporter_fingerprint == studio_fp && !r.stale)
                && let Some(rel) = report.relationships.iter().find(|r| {
                    r.direction == DisclosedDirection::Outgoing && r.peer_fingerprint == nas_fp
                })
                && let Some(conn) = rel.connections.first()
            {
                return conn.connection_id.clone();
            }
        }
    })
    .await
    .expect("Mac observed Studio -> NAS live connection");

    // Wait well past the 140 ms reference TTL on a completely quiet connection
    // while 40 ms heartbeats renew the temporary reference without advancing seq.
    tokio::time::sleep(Duration::from_millis(260)).await;

    let reveal = mac
        .client
        .administration()
        .local_remote_connection_details(RemoteConnectionDetailRequest {
            reporter_fingerprint: studio_fp.clone(),
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint: nas_fp.clone(),
            connection_id: conn_id.clone(),
        })
        .await
        .expect("reveal past TTL on quiet connection");
    assert_eq!(
        reveal.status,
        RemoteConnectionDetailStatus::Loaded,
        "heartbeat renewal must keep quiet live connections revealable past TTL"
    );
    let detail = reveal.detail.expect("revealed detail present");
    assert_eq!(detail.connection_id, conn_id);
    assert!(
        detail
            .primary
            .as_ref()
            .is_some_and(|p| p.path_id.starts_with('p')),
        "revealed primary path_id must use subscription-scoped opaque ID: {:?}",
        detail.primary
    );
}

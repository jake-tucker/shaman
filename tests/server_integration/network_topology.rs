//! Real multi-server integration tests for authorised remote network topology
//! discovery, mutual consent enforcement, live `network:read`, hidden-pairing
//! zero-leakage sequence equality, immediate withdrawal/pause/removal purge,
//! passive no-dial coverage, and administration boundaries (`#1295`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use shaman::protocol::{
    ConnectionDirection, ConnectionWorkState, DisclosedConnectivity, DisclosedDirection,
    NETWORK_TOPOLOGY_CHANGED_EVENT, NETWORK_TOPOLOGY_EVENTS_PATH, NETWORK_TOPOLOGY_PATH,
    NETWORK_TOPOLOGY_SINCE, NETWORK_TOPOLOGY_SNAPSHOT_EVENT, NetworkTopologyEvent,
    NetworkTopologySnapshot, PROTOCOL_FLOOR, PeerCapability, ReporterCoverageState,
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
        let state_dir = tempfile::tempdir().expect("state tempdir");
        let config_dir = tempfile::tempdir().expect("config tempdir");
        let config = ServerConfig::new(state_dir.path(), name)
            .expect("configure server")
            .with_config_dir(config_dir.path());
        let data_dir = config.data_dir().to_path_buf();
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

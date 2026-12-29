//! Integration tests for staged Phase 1 `PairingUpdate` consumer, `remotes.json`
//! provenance & legacy migration, suspension, seven-axis fencing, orderly
//! shutdown persistence, and coalesced active direct retry over Relay -> Direct
//! upgrades (Spec #1168, ADR-0119, ADR-0120, #507).

use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::{Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use shaman_identity::{CanonicalIdentity, Fingerprint, IdentityKind};
use shaman_pairing::{
    Carried, DirectAddressPolicy, DirectDialLimits, DirectEndpointKey, DirectHostname,
    DirectHostnameEndpoint, DirectHostnameOffer, DirectIpEndpoint, DirectIpOffer,
    DirectListenerOffer, DirectPorts, DiscoveryApplyOutcome, Followed, GivenIdentity, HostResolver,
    HostnameProvenance, IdentityMaterial, IpEndpointKey, IpProvenance, Keepalive, MULTIPLEXED,
    PAIRING_PROTOCOL_HEADER, PAIRING_UPDATES_PATH, PairingHealth, PairingProtocol, PairingUpdate,
    PairingUpdateApplyOutcome, REMOTES_FILE, Redeemer, RedeemerTimings, RelayJoin, RelayWays,
    StagedDirectWay, StagedWay, StoredDirectWays, StoredListenerState, StoredRemote,
    TransportSupport, Wanted,
    discovery::DiscoverySecret,
    encode_pairing_update_line,
    invite_v2::InviteToken,
    pq::{ClientEligibility, pq_server_config},
    read_records, write_private_json,
};
use shaman_protocol::{PeerCapability, PeerGrant, PostureCeiling, Remote, RemoteStatus, Way};
use tokio::{
    io::duplex,
    net::TcpListener,
    sync::{Notify, mpsc},
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;

fn unwrap_ok<T>(result: Result<T, shaman_pairing::PairingFailure>) -> T {
    result.unwrap_or_else(|e| panic!("unexpected PairingFailure: {}", e.message))
}

fn fresh_identity() -> IdentityMaterial {
    IdentityMaterial::new(shaman_identity::testing::fresh_signer(
        IdentityKind::SoftwareMlDsa87,
    ))
}

fn fast_timings(policy: DirectAddressPolicy) -> RedeemerTimings {
    RedeemerTimings {
        invite_review_ttl: RedeemerTimings::default().invite_review_ttl,
        handshake_timeout: Duration::from_secs(2),
        direct_head_start: Duration::from_millis(20),
        direct_retry_interval: Duration::from_secs(60),
        keepalive: Keepalive {
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
        },
        withdrawal_timeout: Duration::from_millis(200),
        told_relays_store_interval: Duration::from_secs(60),
        direct_address_policy: policy,
    }
}

fn grant(caps: &[PeerCapability], ceiling: PostureCeiling) -> PeerGrant {
    PeerGrant::new(caps.iter().copied(), ceiling)
}

fn ip_offer(addr: &str, policy: DirectAddressPolicy) -> DirectIpOffer {
    DirectIpOffer::from_socket_addr(addr.parse().unwrap(), policy).unwrap()
}

fn host_offer(host: &str, port: u16) -> DirectHostnameOffer {
    DirectHostnameOffer::new(
        DirectHostname::parse_exact(host).unwrap(),
        DirectPorts::from_tcp(port).unwrap(),
    )
}

fn seed_remote(redeemer: &Redeemer, remote: StoredRemote) -> StoredRemote {
    redeemer
        .change_remotes(|remotes| {
            remotes.push(remote.clone());
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{}", e.message));
    remote
}

#[derive(Debug)]
struct AdmitAll;

impl ClientEligibility for AdmitAll {
    fn is_eligible(&self, _identity: &CanonicalIdentity, _token: Option<&InviteToken>) -> bool {
        true
    }
}

/// Synthetic in-process Relay delivering duplex byte streams directly into the
/// test Serving server's PQ mTLS + HTTP/2 acceptor.
struct DuplexRelay {
    address: String,
    incoming: mpsc::UnboundedSender<tokio::io::DuplexStream>,
}

impl RelayWays for DuplexRelay {
    fn served_through(&self, relay: &str) -> Option<String> {
        (relay == self.address).then(|| self.address.clone())
    }

    fn chosen(&self, relay: &str) -> bool {
        relay == self.address
    }

    fn join(&self, relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
        let tx = self.incoming.clone();
        let expected = self.address.clone();
        Box::pin(async move {
            if relay != expected {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "unknown relay",
                ));
            }
            let (client_side, server_side) = duplex(64 * 1024);
            tx.send(server_side)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "relay closed"))?;
            Ok(Box::new(client_side) as Box<dyn shaman_pairing::ByteStream>)
        })
    }
}

#[tokio::test]
async fn legacy_unmarked_migration_provenance_suspension_success_order_and_shutdown_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_pin = fresh_identity().fingerprint();
    let policy = DirectAddressPolicy::STANDARD;

    // Seed a legacy unmarked remotes.json on disk (no `direct_ways` field at all).
    let legacy_ip_a: SocketAddr = "198.51.100.10:7443".parse().unwrap();
    let legacy_ip_b: SocketAddr = "198.51.100.11:7443".parse().unwrap();
    let legacy_json = serde_json::json!([{
        "name": "laptop",
        "fingerprint": server_pin.to_hex(),
        "ways": [
            {"direct": legacy_ip_a.to_string()},
            {"direct": legacy_ip_b.to_string()},
            {"wsl": {"port": 9001}},
            {"relay": "https://relay-a.example.com"}
        ],
        "status": "available",
        "server_pin": server_pin.to_hex(),
        "answered": [
            {"direct": legacy_ip_b.to_string()},
            {"relay": "https://relay-a.example.com"}
        ]
    }]);
    write_private_json(&dir.path().join(REMOTES_FILE), &legacy_json).unwrap();

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id.clone())),
        fast_timings(policy),
    )
    .unwrap();
    let mut stored = unwrap_ok(redeemer.stored_remote("laptop"));
    assert!(!stored.direct_ways.tracked);
    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // 1. OpenUnavailable must NOT withdraw legacy unmarked automatic IPs, while
    // updating configured hostnames independently.
    let cfg_host = host_offer("Laptop.Example", 7443);
    let upd_unavail = PairingUpdate {
        direct: DirectListenerOffer::OpenUnavailable {
            hostnames: Some(vec![cfg_host.clone()]),
        },
        relays: vec!["https://relay-a.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    let outcome = redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &upd_unavail,
        PairingProtocol::CURRENT.version,
    );
    assert!(matches!(
        outcome,
        PairingUpdateApplyOutcome::Applied {
            ways_changed: true,
            direct_changed: true,
            ..
        }
    ));
    assert!(stored.direct_ways.tracked);
    assert_eq!(
        stored.direct_ways.listener_state,
        StoredListenerState::OpenUnavailable
    );
    assert_eq!(
        stored.direct_ways.automatic_ips,
        vec![
            ip_offer("198.51.100.10:7443", policy),
            ip_offer("198.51.100.11:7443", policy),
        ]
    );
    assert_eq!(
        stored.direct_ways.configured_hostnames,
        vec![cfg_host.clone()]
    );
    assert_eq!(
        stored.answered.first(),
        Some(&Way::Direct(legacy_ip_b)),
        "surviving legacy direct success order preserved"
    );

    // 2. Authoritative Open replaces automatic IPs: legacy_ip_b survives (keeps
    // success priority), legacy_ip_a is withdrawn, legacy_ip_c is appended
    // deterministically, and WSL + relays reconcile cleanly.
    let ip_c: SocketAddr = "198.51.100.20:7443".parse().unwrap();
    let upd_open = PairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![
                ip_offer("198.51.100.20:7443", policy),
                ip_offer("198.51.100.11:7443", policy),
            ],
            hostnames: vec![cfg_host.clone()],
        },
        relays: vec![
            "https://relay-b.example.com".to_owned(),
            "https://relay-a.example.com".to_owned(),
        ],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: serde_json::from_str(r#"["future_direct_h3","future_traversal"]"#)
            .unwrap(),
        network_sharing: None,
    };
    assert!(matches!(
        redeemer.apply_staged_pairing_update(
            &mut stored,
            &mut fence,
            &upd_open,
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::Applied {
            ways_changed: true,
            direct_changed: true,
            relays_changed: true,
            ..
        }
    ));
    // Surviving IP B stays ahead of newly appended IP C; surviving relay A stays ahead of new relay B; WSL preserved.
    assert_eq!(
        stored.direct_ways.automatic_ips,
        vec![
            ip_offer("198.51.100.11:7443", policy),
            ip_offer("198.51.100.20:7443", policy),
        ]
    );
    assert_eq!(
        stored.remote.ways,
        vec![
            Way::Direct(legacy_ip_b),
            Way::Direct(ip_c),
            Way::Hostname {
                host: "Laptop.Example".to_owned(),
                port: 7443,
            },
            Way::Wsl { port: 9001 },
            Way::Relay("https://relay-a.example.com".to_owned()),
            Way::Relay("https://relay-b.example.com".to_owned()),
        ]
    );
    assert_eq!(
        redeemer.transport_support_for("laptop"),
        TransportSupport::empty(),
        "unknown future transport features are skipped without affecting grants or ways"
    );

    // 3. Authoritative empty Open withdraws all automatic IPs and prunes withdrawn
    // direct successes from answered + answered_direct.
    let upd_empty = PairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![],
            hostnames: vec![],
        },
        relays: vec!["https://relay-a.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    assert!(matches!(
        redeemer.apply_staged_pairing_update(
            &mut stored,
            &mut fence,
            &upd_empty,
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::Applied { .. }
    ));
    assert!(stored.direct_ways.automatic_ips.is_empty());
    assert!(stored.direct_ways.configured_hostnames.is_empty());
    assert!(stored.direct_ways.answered_direct.is_empty());
    assert_eq!(
        stored.remote.ways,
        vec![
            Way::Wsl { port: 9001 },
            Way::Relay("https://relay-a.example.com".to_owned()),
        ]
    );

    // 4. Orderly shutdown flushes pending writes (despite 60s store_interval!)
    // and survives restart.
    redeemer.shutdown().await;

    let reloaded = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id)),
        fast_timings(policy),
    )
    .unwrap();
    let after_restart = unwrap_ok(reloaded.stored_remote("laptop"));
    assert!(after_restart.direct_ways.tracked);
    assert_eq!(
        after_restart.direct_ways.listener_state,
        StoredListenerState::Open
    );
    assert!(after_restart.direct_ways.automatic_ips.is_empty());
    assert_eq!(
        after_restart.remote.ways,
        vec![
            Way::Wsl { port: 9001 },
            Way::Relay("https://relay-a.example.com".to_owned()),
        ]
    );
    reloaded.shutdown().await;
}

#[tokio::test]
async fn provenance_overlap_and_suspended_manual_ways_survive_closed_reopen_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_pin = fresh_identity().fingerprint();
    let policy = DirectAddressPolicy::STANDARD;

    let overlap_ip: SocketAddr = "198.51.100.10:7443".parse().unwrap();
    let manual_only_ip: SocketAddr = "203.0.113.50:8443".parse().unwrap();
    let overlap_host = DirectHostname::parse_exact("Edge.Example").unwrap();
    let manual_only_host = DirectHostname::parse_exact("Vpn.Example").unwrap();

    let staged_ways = vec![
        StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
            ip: overlap_ip.ip(),
            ports: DirectPorts::from_tcp(7443).unwrap(),
            provenance: IpProvenance::Automatic,
        })),
        StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
            ip: overlap_ip.ip(),
            ports: DirectPorts::from_tcp(7443).unwrap(),
            provenance: IpProvenance::Manual,
        })),
        StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
            ip: manual_only_ip.ip(),
            ports: DirectPorts::from_tcp(8443).unwrap(),
            provenance: IpProvenance::Manual,
        })),
        StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
            host: overlap_host.clone(),
            ports: DirectPorts::from_tcp(7443).unwrap(),
            provenance: HostnameProvenance::Persistent,
            follows_listener: true,
        })),
        StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
            host: overlap_host.clone(),
            ports: DirectPorts::from_tcp(7443).unwrap(),
            provenance: HostnameProvenance::InviteOnly,
            follows_listener: false,
        })),
        StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
            host: manual_only_host.clone(),
            ports: DirectPorts::from_tcp(9443).unwrap(),
            provenance: HostnameProvenance::InviteOnly,
            follows_listener: false,
        })),
        StagedWay::Wsl { port: 7777 },
        StagedWay::Relay("https://relay.example.com".to_owned()),
    ];

    let mut direct_ways = StoredDirectWays::from_staged_ways(&staged_ways, policy);
    let manual_ip_key = ip_offer("203.0.113.50:8443", policy).direct_key();
    let manual_host_key = host_offer("Vpn.Example", 9443).direct_key();
    direct_ways.note_direct_success(manual_host_key.clone());
    direct_ways.note_direct_success(manual_ip_key.clone());

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id.clone())),
        fast_timings(policy),
    )
    .unwrap();
    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![
                    Way::Direct(overlap_ip),
                    Way::Direct(manual_only_ip),
                    Way::Wsl { port: 7777 },
                    Way::Relay("https://relay.example.com".to_owned()),
                ],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: vec![Way::Direct(manual_only_ip)],
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways,
        },
    );

    // Deduplicated dial plan dials overlapping IP and overlapping hostname ONCE each,
    // with recent successes first!
    let dial_plan = stored.staged_dialling_order(policy);
    let direct_keys: Vec<DirectEndpointKey> = dial_plan
        .iter()
        .filter_map(|w| match w {
            StagedWay::Direct(d) => Some(d.key()),
            _ => None,
        })
        .collect();
    assert_eq!(
        direct_keys.len(),
        4,
        "overlapping IP and hostname deduplicated"
    );
    assert_eq!(direct_keys[0], manual_ip_key);
    assert_eq!(direct_keys[1], manual_host_key);

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // 1. Authoritative empty Open withdraws automatic IP and configured hostname,
    // but manual provenance survives on overlap!
    let upd_empty = PairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![],
            hostnames: vec![],
        },
        relays: vec!["https://relay.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &upd_empty,
        PairingProtocol::CURRENT.version,
    );
    assert!(stored.direct_ways.automatic_ips.is_empty());
    assert!(stored.direct_ways.configured_hostnames.is_empty());
    assert_eq!(stored.direct_ways.manual_ips.len(), 2);
    assert_eq!(stored.direct_ways.invite_only_hostnames.len(), 2);
    assert!(stored.remote.ways.contains(&Way::Direct(overlap_ip)));
    assert!(stored.remote.ways.contains(&Way::Direct(manual_only_ip)));

    // 2. Closed listener suspends EVEN manual direct ways while preserving them
    // on disk and keeping WSL + Relay active!
    let upd_closed = PairingUpdate {
        direct: DirectListenerOffer::Closed,
        relays: vec!["https://relay.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &upd_closed,
        PairingProtocol::CURRENT.version,
    );
    assert!(redeemer.is_direct_suspended("studio"));
    assert!(stored.direct_ways_suspended());
    assert_eq!(
        stored.direct_ways.manual_ips.len(),
        2,
        "manual IPs remembered"
    );
    assert_eq!(
        stored.direct_ways.invite_only_hostnames.len(),
        2,
        "invite-only hostnames remembered"
    );
    assert!(
        stored
            .dialling_order(policy)
            .iter()
            .all(|w| !matches!(w, Way::Direct(_))),
        "all direct ways suspended while Closed"
    );
    assert!(
        stored
            .staged_dialling_order(policy)
            .iter()
            .all(|w| !matches!(w, StagedWay::Direct(_))),
        "all staged direct ways (including manual hostnames) suspended while Closed"
    );
    assert!(
        stored
            .dialling_order(policy)
            .contains(&Way::Wsl { port: 7777 }),
        "WSL remains active when network listener is Closed"
    );

    // Persist Closed suspension across orderly shutdown + restart.
    redeemer.shutdown().await;
    let reloaded = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id)),
        fast_timings(policy),
    )
    .unwrap();
    let mut after_restart = unwrap_ok(reloaded.stored_remote("studio"));
    assert!(after_restart.direct_ways_suspended());
    assert_eq!(after_restart.direct_ways.manual_ips.len(), 2);
    assert_eq!(after_restart.direct_ways.invite_only_hostnames.len(), 2);

    // 3. Authenticated reopening update unsuspends manual ways with surviving
    // success order intact!
    let client2 = unwrap_ok(reloaded.staged_pairing_client(&after_restart).await);
    let mut fence2 = reloaded
        .begin_update_stream(&after_restart, &client2)
        .unwrap();
    let upd_reopen = PairingUpdate {
        direct: DirectListenerOffer::OpenUnavailable { hostnames: None },
        relays: vec!["https://relay.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    reloaded.apply_staged_pairing_update(
        &mut after_restart,
        &mut fence2,
        &upd_reopen,
        PairingProtocol::CURRENT.version,
    );
    assert!(!after_restart.direct_ways_suspended());
    assert_eq!(
        after_restart.dialling_order(policy).first(),
        Some(&Way::Direct(manual_only_ip)),
        "manual IP success order survives Close -> Restart -> Reopen"
    );
    let reopened_plan = after_restart.staged_dialling_order(policy);
    assert!(matches!(
        &reopened_plan[0],
        StagedWay::Direct(d) if d.key() == manual_ip_key
    ));
    assert!(matches!(
        &reopened_plan[1],
        StagedWay::Direct(d) if d.key() == manual_host_key
    ));
    reloaded.shutdown().await;
}

#[tokio::test]
async fn seven_axis_fencing_blocks_resurrection_across_rename_removal_grant_stream_network_and_identity()
 {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_pin = fresh_identity().fingerprint();
    let policy = DirectAddressPolicy::STANDARD;

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id)),
        fast_timings(policy),
    )
    .unwrap();
    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "old-name".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut fence1 = redeemer.begin_update_stream(&stored, &client).unwrap();

    let make_update =
        |ip: &str, caps: &[PeerCapability], secret: Option<DiscoverySecret>| PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(ip, policy)],
                hostnames: vec![],
            },
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: grant(caps, PostureCeiling::Ask).into(),
            discovery_secret: secret,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };

    // 1. Rename keeps the exact same pairing live under `new-name` without
    // resurrecting `old-name`!
    unwrap_ok(redeemer.rename_remote("old-name", "new-name"));
    let s1 = DiscoverySecret::from_bytes([0xA1; 32]);
    let outcome = redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence1,
        &make_update(
            "198.51.100.1:7443",
            &[PeerCapability::SessionsRead],
            Some(s1.clone()),
        ),
        PairingProtocol::CURRENT.version,
    );
    assert!(matches!(
        outcome,
        PairingUpdateApplyOutcome::Applied {
            discovery: DiscoveryApplyOutcome::Applied,
            ..
        }
    ));
    assert_eq!(stored.remote.name, "new-name");
    assert!(
        redeemer.stored_remote("old-name").is_err(),
        "old name must never resurrect"
    );
    assert_eq!(redeemer.discovery_secret_for("new-name"), Some(s1));

    // 2. Grant generation fence: a snapshot carrying an older grant generation
    // cannot overwrite a newer grant.
    let mut stale_grant_fence = fence1.clone();
    stale_grant_fence.grant_generation = 0;
    assert_eq!(
        redeemer.apply_staged_pairing_update(
            &mut stored.clone(),
            &mut stale_grant_fence,
            &make_update("198.51.100.99:7443", &[], None),
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::RejectedStaleGrant
    );
    assert_eq!(
        unwrap_ok(redeemer.stored_remote("new-name")).remote.grant(),
        Some(grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask))
    );

    // 3. Stream generation fence: opening stream #2 fences stream #1 immediately!
    let mut fence2 = redeemer.begin_update_stream(&stored, &client).unwrap();
    assert!(fence2.stream_generation > fence1.stream_generation);
    assert_eq!(
        redeemer.apply_staged_pairing_update(
            &mut stored.clone(),
            &mut fence1,
            &make_update("198.51.100.88:7443", &[], None),
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::RejectedStaleStream
    );

    // 4. Network generation fence: advancing network_generation fences updates
    // captured under the previous network generation!
    redeemer.note_network_change();
    assert_eq!(
        redeemer.apply_staged_pairing_update(
            &mut stored.clone(),
            &mut fence2,
            &make_update("198.51.100.77:7443", &[], None),
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::RejectedStaleNetwork
    );

    // 5. Re-pair under same name + same pin with new pairing generation fences
    // the old generation and old client!
    let mut fence3 = redeemer.begin_update_stream(&stored, &client).unwrap();
    unwrap_ok(redeemer.delete_remote("new-name"));
    assert_eq!(
        redeemer.apply_staged_pairing_update(
            &mut stored.clone(),
            &mut fence3,
            &make_update("198.51.100.66:7443", &[], None),
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::RejectedStalePairing
    );
    assert!(
        redeemer.stored_remote("new-name").is_err(),
        "removed remote must never resurrect"
    );

    // Re-pair under the same name and same pin, generation 2: old fence3 still rejected!
    let repaired = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "new-name".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 2,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );
    assert_eq!(
        redeemer.apply_staged_pairing_update(
            &mut stored.clone(),
            &mut fence3,
            &make_update("198.51.100.55:7443", &[], None),
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::RejectedStalePairing
    );

    // 6. Identity replacement fence (`forget_every_remote`) increments
    // identity_epoch and blocks every update captured before replacement!
    let client_repaired = unwrap_ok(redeemer.staged_pairing_client(&repaired).await);
    let mut fence_before_reset = redeemer
        .begin_update_stream(&repaired, &client_repaired)
        .unwrap();
    unwrap_ok(redeemer.forget_every_remote());
    assert_eq!(
        redeemer.apply_staged_pairing_update(
            &mut repaired.clone(),
            &mut fence_before_reset,
            &make_update("198.51.100.44:7443", &[], None),
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::RejectedStaleIdentity
    );
    assert!(redeemer.list_remotes().is_empty());
    redeemer.shutdown().await;
}

#[tokio::test]
async fn changed_address_learned_through_relay_triggers_one_coalesced_direct_retry_and_preserves_inflight_work()
 {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let relay_addr = "https://relay.example.com".to_owned();

    // Direct TCP listener representing the Serving Server's newly acquired address.
    let direct_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let live_direct_addr = direct_listener.local_addr().unwrap();

    // Bind & immediately drop a second port to obtain a deterministic unreachable
    // "old" direct address.
    let dead_direct_addr = {
        let dead = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        dead.local_addr().unwrap()
    };

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);

    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let (updates_tx, updates_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let updates_rx = Arc::new(tokio::sync::Mutex::new(Some(updates_rx)));

    let relay_requests = Arc::new(AtomicUsize::new(0));
    let direct_requests = Arc::new(AtomicUsize::new(0));
    let slow_started = Arc::new(Notify::new());
    let release_slow = Arc::new(Notify::new());

    // Helper serving HTTP/2 over a TLS stream tagged with `via_direct`.
    let serve_conn = {
        let updates_rx = Arc::clone(&updates_rx);
        let relay_requests = Arc::clone(&relay_requests);
        let direct_requests = Arc::clone(&direct_requests);
        let slow_started = Arc::clone(&slow_started);
        let release_slow = Arc::clone(&release_slow);
        move |tls: tokio_rustls::server::TlsStream<Box<dyn shaman_pairing::ByteStream>>,
              via_direct: bool| {
            let updates_rx = Arc::clone(&updates_rx);
            let relay_requests = Arc::clone(&relay_requests);
            let direct_requests = Arc::clone(&direct_requests);
            let slow_started = Arc::clone(&slow_started);
            let release_slow = Arc::clone(&release_slow);
            tokio::spawn(async move {
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |req: Request<Incoming>| {
                            let updates_rx = Arc::clone(&updates_rx);
                            let relay_requests = Arc::clone(&relay_requests);
                            let direct_requests = Arc::clone(&direct_requests);
                            let slow_started = Arc::clone(&slow_started);
                            let release_slow = Arc::clone(&release_slow);
                            async move {
                                let path = req.uri().path().to_owned();
                                let version = PairingProtocol::CURRENT.version.to_string();
                                if path == "/health" {
                                    let body = serde_json::to_vec(&PairingHealth {
                                        protocol_version: PairingProtocol::CURRENT.version,
                                        host: None,
                                        grant: grant(
                                            &[PeerCapability::SessionsRead],
                                            PostureCeiling::Ask,
                                        )
                                        .into(),
                                        transport_support: TransportSupport::empty(),
                                    })
                                    .unwrap();
                                    return Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(http_body_util::Either::Left(Full::new(
                                                Bytes::from(body),
                                            )))
                                            .unwrap(),
                                    );
                                }
                                if path == PAIRING_UPDATES_PATH {
                                    let rx = updates_rx.lock().await.take().expect("one stream");
                                    let stream =
                                        futures_util::stream::unfold(rx, |mut rx| async move {
                                            let upd = rx.recv().await?;
                                            let line =
                                                encode_pairing_update_line(&upd).unwrap().bytes;
                                            Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                                        });
                                    return Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .header(header::CONTENT_TYPE, "application/x-ndjson")
                                            .body(http_body_util::Either::Right(StreamBody::new(
                                                stream,
                                            )))
                                            .unwrap(),
                                    );
                                }
                                if path.ends_with("/slow") {
                                    assert!(
                                        !via_direct,
                                        "in-flight slow request must stay on Relay"
                                    );
                                    relay_requests.fetch_add(1, Ordering::AcqRel);
                                    slow_started.notify_one();
                                    release_slow.notified().await;
                                    return Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(http_body_util::Either::Left(Full::new(
                                                Bytes::from_static(b"slow-finished-on-relay"),
                                            )))
                                            .unwrap(),
                                    );
                                }
                                if via_direct {
                                    direct_requests.fetch_add(1, Ordering::AcqRel);
                                } else {
                                    relay_requests.fetch_add(1, Ordering::AcqRel);
                                }
                                let tag = if via_direct {
                                    "via-direct"
                                } else {
                                    "via-relay"
                                };
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(PAIRING_PROTOCOL_HEADER, &version)
                                        .body(http_body_util::Either::Left(Full::new(
                                            Bytes::from_static(tag.as_bytes()),
                                        )))
                                        .unwrap(),
                                )
                            }
                        }),
                    )
                    .await;
            });
        }
    };

    // Accept direct TCP connections.
    let direct_task: JoinHandle<()> = {
        let acceptor = acceptor.clone();
        let serve_conn = serve_conn.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = direct_listener.accept().await {
                let acceptor = acceptor.clone();
                let serve_conn = serve_conn.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_conn(tls, true);
                    }
                });
            }
        })
    };

    // Accept synthetic Relay connections.
    let relay_task: JoinHandle<()> = {
        let acceptor = acceptor.clone();
        let serve_conn = serve_conn.clone();
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let serve_conn = serve_conn.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_conn(tls, false);
                    }
                });
            }
        })
    };

    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));

    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![
                    Way::Direct(dead_direct_addr),
                    Way::Relay(relay_addr.clone()),
                ],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    // Hold client and begin in-flight slow request over Relay (dead direct fails).
    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let redeemer_for_slow = redeemer.clone();
    let slow_task = tokio::spawn(async move {
        let req = Request::get("/slow").body(Full::new(Bytes::new())).unwrap();
        let Carried::Answered(resp) = redeemer_for_slow
            .ask_remote("laptop", req, None, 1024)
            .await
            .unwrap_or_else(|e| panic!("slow request failed: {}", e.message))
        else {
            panic!("unexpected TooLarge");
        };
        resp.into_body().collect().await.unwrap().to_bytes()
    });

    // Wait until the slow request is actively in-flight on the Relay connection.
    tokio::time::timeout(Duration::from_secs(2), slow_started.notified())
        .await
        .expect("slow request started on Relay");

    // Start the staged `GET /v1/pairing/updates` consumer over the active Relay.
    // Push initial snapshot with old unreachable IP, then changed snapshot with
    // the new live direct address!
    updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(&dead_direct_addr.to_string(), policy)],
                hostnames: vec![],
            },
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();

    let mut told_changes = redeemer.told_changes();
    // Claim the single updates-stream slot for this test's explicit follower task
    // so live `keep_up` does not open a second concurrent stream on the single-use rx.
    assert!(client.begin_following());
    let follow_redeemer = redeemer.clone();
    let follow_client = Arc::clone(&client);
    let follow_task = tokio::spawn(async move {
        follow_redeemer
            .follow_staged_pairing_updates(&mut stored, follow_client)
            .await
    });

    // Wait for initial update to apply.
    tokio::time::timeout(Duration::from_secs(2), told_changes.changed())
        .await
        .expect("initial update applied")
        .unwrap();

    // Now send the changed address update over the Relay!
    updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(&live_direct_addr.to_string(), policy)],
                hostnames: vec![],
            },
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();

    // Wait for the changed-offer update to apply AND the single coalesced active
    // direct retry to establish a standing direct connection!
    tokio::time::timeout(Duration::from_secs(2), told_changes.changed())
        .await
        .expect("changed address update applied")
        .unwrap();

    let direct_way = Way::Direct(live_direct_addr);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !client.has_standing_direct(std::slice::from_ref(&direct_way)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("coalesced active direct retry established standing direct path");

    assert_eq!(
        client.direct_retries_started.load(Ordering::Acquire),
        1,
        "exactly one bounded active direct retry started"
    );

    // Send a NEW request while the slow request is STILL in flight on the Relay:
    // the new request MUST immediately use the better direct path!
    let fast_req = Request::get("/fast").body(Full::new(Bytes::new())).unwrap();
    let Carried::Answered(fast_resp) = redeemer
        .ask_remote("laptop", fast_req, None, 1024)
        .await
        .unwrap_or_else(|e| panic!("fast request failed: {}", e.message))
    else {
        panic!("unexpected TooLarge");
    };
    let fast_body = fast_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(fast_body.as_ref(), b"via-direct");
    assert_eq!(direct_requests.load(Ordering::Acquire), 1);

    // Now release the in-flight slow request: it finishes cleanly on its existing
    // Relay connection!
    release_slow.notify_one();
    let slow_body = tokio::time::timeout(Duration::from_secs(2), slow_task)
        .await
        .expect("slow task finishes")
        .unwrap();
    assert_eq!(slow_body.as_ref(), b"slow-finished-on-relay");

    // Now withdraw ALL ways (Closed + empty relays): trust is preserved and
    // probing reports Unavailable (never Revoked) until a fresh eligible way appears!
    updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec![],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), told_changes.changed())
        .await
        .expect("all-ways-withdrawn update applied")
        .unwrap();

    let after_loss = unwrap_ok(redeemer.stored_remote("laptop"));
    assert!(after_loss.remote.ways.is_empty());
    assert!(after_loss.direct_ways_suspended());
    assert_eq!(after_loss.server_pin, server_pin, "trust preserved");

    let probe = redeemer
        .probe_remote("laptop")
        .await
        .unwrap_or_else(|e| panic!("probe failed: {}", e.message));
    assert_eq!(probe.status, RemoteStatus::Unavailable);
    assert_ne!(probe.status, RemoteStatus::Revoked);

    // Withdrawing the Relay immediately cuts the disabled Relay path so the
    // old updates stream running on it terminates cleanly rather than lingering.
    let _ = tokio::time::timeout(Duration::from_secs(2), follow_task)
        .await
        .expect("follow task exited after Relay was withdrawn");

    // When a fresh eligible way appears again via an authenticated update, the
    // preserved pairing becomes reachable again!
    let mut reopen_remote = unwrap_ok(redeemer.stored_remote("laptop"));
    let mut reopen_fence = redeemer
        .begin_update_stream(&reopen_remote, &client)
        .unwrap();
    let _ = redeemer.apply_staged_pairing_update(
        &mut reopen_remote,
        &mut reopen_fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(&live_direct_addr.to_string(), policy)],
                hostnames: vec![],
            },
            relays: vec![],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );
    tokio::time::timeout(Duration::from_secs(2), told_changes.changed())
        .await
        .expect("reopened way update applied")
        .unwrap();

    let recovered = redeemer
        .probe_remote("laptop")
        .await
        .unwrap_or_else(|e| panic!("recovered probe failed: {}", e.message));
    assert_eq!(recovered.status, RemoteStatus::Available);

    // Idle remote check: dropping the standing relay + direct connections leaves
    // no standing relay, so a changed direct offer does NOT trigger an idle probe!
    client.over(&direct_way).give_up_standing();
    client
        .over(&Way::Relay(relay_addr.clone()))
        .give_up_standing();
    let retries_before = client.direct_retries_started.load(Ordering::Acquire);
    let mut idle_remote = unwrap_ok(redeemer.stored_remote("laptop"));
    let mut idle_fence = redeemer.begin_update_stream(&idle_remote, &client).unwrap();
    let idle_outcome = redeemer.apply_staged_pairing_update(
        &mut idle_remote,
        &mut idle_fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(&dead_direct_addr.to_string(), policy)],
                hostnames: vec![],
            },
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );
    assert!(matches!(
        idle_outcome,
        PairingUpdateApplyOutcome::Applied {
            direct_retry_triggered: false,
            ..
        }
    ));
    assert_eq!(
        client.direct_retries_started.load(Ordering::Acquire),
        retries_before,
        "idle remote without active Relay must not be probed"
    );

    drop(updates_tx);
    drop(client);
    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;

    // Verify remotes.json persisted cleanly on disk.
    let on_disk: Vec<StoredRemote> = read_records(&dir.path().join(REMOTES_FILE)).unwrap();
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0].server_pin, server_pin);
}

#[tokio::test]
async fn rapid_changed_offers_coalesce_into_one_active_direct_retry_and_follow_up_reaches_latest_address()
 {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let relay_addr = "https://relay.example.com".to_owned();

    // Listener 1 accepts TCP and holds the socket open without completing TLS,
    // so retry #1 stays in flight long enough for rapid updates to coalesce!
    let stall_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let stall_addr = stall_listener.local_addr().unwrap();
    let stall_accepted = Arc::new(Notify::new());
    let stall_task = {
        let stall_accepted = Arc::clone(&stall_accepted);
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = stall_listener.accept().await {
                stall_accepted.notify_one();
                held.push(socket);
            }
        })
    };

    // Listener 2 is a live Serving TCP listener answering PQ mTLS + `/health`.
    let live_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let live_addr = live_listener.local_addr().unwrap();

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();

    let serve_health =
        move |tls: tokio_rustls::server::TlsStream<Box<dyn shaman_pairing::ByteStream>>| {
            tokio::spawn(async move {
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |_req: Request<Incoming>| async move {
                            let version = PairingProtocol::CURRENT.version.to_string();
                            let body = serde_json::to_vec(&PairingHealth {
                                protocol_version: PairingProtocol::CURRENT.version,
                                host: None,
                                grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask)
                                    .into(),
                                transport_support: TransportSupport::empty(),
                            })
                            .unwrap();
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header(PAIRING_PROTOCOL_HEADER, &version)
                                    .body(Full::new(Bytes::from(body)))
                                    .unwrap(),
                            )
                        }),
                    )
                    .await;
            });
        };

    let live_task = {
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = live_listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_health(tls);
                    }
                });
            }
        })
    };
    let relay_task = {
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_health(tls);
                    }
                });
            }
        })
    };

    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let mut timings = fast_timings(policy);
    // Short handshake timeout so the stalled first attempt times out quickly
    // and runs the single coalesced follow-up pass.
    timings.handshake_timeout = Duration::from_millis(180);

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        timings,
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));

    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    // Establish an active standing Relay connection first via `/health` probe.
    // Claim `begin_following()` so background `keep_up` does not bump the
    // stream generation fence while this test drives `apply_staged_pairing_update` directly.
    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    assert!(client.begin_following());
    let probe = unwrap_ok(redeemer.probe_remote("laptop").await);
    assert_eq!(probe.status, RemoteStatus::Available);
    assert!(client.has_standing_relay(&[Way::Relay(relay_addr.clone())]));

    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // Update 1 offers `stall_addr` -> starts the ONE active direct retry.
    let make_upd = |addr: SocketAddr| PairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![ip_offer(&addr.to_string(), policy)],
            hostnames: vec![],
        },
        relays: vec![relay_addr.clone()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    assert!(matches!(
        redeemer.apply_staged_pairing_update(
            &mut stored,
            &mut fence,
            &make_upd(stall_addr),
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::Applied {
            direct_retry_triggered: true,
            ..
        }
    ));
    tokio::time::timeout(Duration::from_secs(2), stall_accepted.notified())
        .await
        .expect("stalled retry is in flight");

    // Rapid Updates 2 & 3 while retry #1 is in flight MUST coalesce into the
    // single active retry without spawning additional concurrent retry loops!
    let bogus_addr: SocketAddr = "127.0.0.1:9".parse().unwrap();
    for addr in [bogus_addr, live_addr] {
        assert!(matches!(
            redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &make_upd(addr),
                PairingProtocol::CURRENT.version,
            ),
            PairingUpdateApplyOutcome::Applied {
                direct_retry_triggered: false,
                ..
            }
        ));
    }
    assert_eq!(client.direct_retries_started.load(Ordering::Acquire), 1);
    assert_eq!(client.direct_retries_coalesced.load(Ordering::Acquire), 2);

    // After the stalled attempt hits its bounded timeout, the single coalesced
    // follow-up pass dials the latest address (`live_addr`) and succeeds!
    let live_way = Way::Direct(live_addr);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !client.has_standing_direct(std::slice::from_ref(&live_way)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("coalesced follow-up established standing direct connection to live_addr");
    assert_eq!(
        client.direct_retries_started.load(Ordering::Acquire),
        1,
        "coalesced follow-up reused the single active retry loop"
    );

    drop(client);
    stall_task.abort();
    live_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// Synthetic `HostResolver` mapping one hostname to a fixed list of addresses.
struct FixedResolver {
    expected_host: String,
    answers: Vec<SocketAddr>,
    lookups: Arc<AtomicUsize>,
}

impl HostResolver for FixedResolver {
    fn lookup(
        &self,
        ascii_host: &str,
        port: u16,
    ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        self.lookups.fetch_add(1, Ordering::AcqRel);
        let matches = ascii_host == self.expected_host;
        let answers: Vec<SocketAddr> = self
            .answers
            .iter()
            .map(|addr| SocketAddr::new(addr.ip(), port))
            .collect();
        Box::pin(async move { if matches { Ok(answers) } else { Ok(Vec::new()) } })
    }
}

#[tokio::test]
async fn hostname_only_changed_offer_via_relay_triggers_direct_retry_and_upgrades_new_requests() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let relay_addr = "https://relay.example.com".to_owned();

    let direct_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let direct_addr = direct_listener.local_addr().unwrap();

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let direct_requests = Arc::new(AtomicUsize::new(0));

    let serve_conn = {
        let direct_requests = Arc::clone(&direct_requests);
        move |tls: tokio_rustls::server::TlsStream<Box<dyn shaman_pairing::ByteStream>>,
              via_direct: bool| {
            let direct_requests = Arc::clone(&direct_requests);
            tokio::spawn(async move {
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |req: Request<Incoming>| {
                            let direct_requests = Arc::clone(&direct_requests);
                            async move {
                                let version = PairingProtocol::CURRENT.version.to_string();
                                if req.uri().path() == "/health" {
                                    let body = serde_json::to_vec(&PairingHealth {
                                        protocol_version: PairingProtocol::CURRENT.version,
                                        host: None,
                                        grant: grant(
                                            &[PeerCapability::SessionsRead],
                                            PostureCeiling::Ask,
                                        )
                                        .into(),
                                        transport_support: TransportSupport::empty(),
                                    })
                                    .unwrap();
                                    return Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(Full::new(Bytes::from(body)))
                                            .unwrap(),
                                    );
                                }
                                if via_direct {
                                    direct_requests.fetch_add(1, Ordering::AcqRel);
                                }
                                let body = if via_direct {
                                    Bytes::from_static(b"via-hostname-direct")
                                } else {
                                    Bytes::from_static(b"via-relay")
                                };
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(PAIRING_PROTOCOL_HEADER, &version)
                                        .body(Full::new(body))
                                        .unwrap(),
                                )
                            }
                        }),
                    )
                    .await;
            });
        }
    };

    let direct_task = {
        let acceptor = acceptor.clone();
        let serve_conn = serve_conn.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = direct_listener.accept().await {
                let acceptor = acceptor.clone();
                let serve_conn = serve_conn.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_conn(tls, true);
                    }
                });
            }
        })
    };
    let relay_task = {
        let acceptor = acceptor.clone();
        let serve_conn = serve_conn.clone();
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let serve_conn = serve_conn.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_conn(tls, false);
                    }
                });
            }
        })
    };

    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let dns_lookups = Arc::new(AtomicUsize::new(0));
    let resolver = Arc::new(FixedResolver {
        expected_host: "laptop.example".to_owned(),
        answers: vec![direct_addr],
        lookups: Arc::clone(&dns_lookups),
    });
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap()
    .with_host_resolver(resolver);
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));

    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    // Establish active Relay standing connection first.
    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let probe = unwrap_ok(redeemer.probe_remote("laptop").await);
    assert_eq!(probe.status, RemoteStatus::Available);
    assert!(client.has_standing_relay(&[Way::Relay(relay_addr.clone())]));

    // Apply a HOSTNAME-ONLY changed offer (zero literal IPs!).
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();
    let cfg_host = host_offer("Laptop.Example", direct_addr.port());
    let outcome = redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![],
                hostnames: vec![cfg_host.clone()],
            },
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );
    assert!(matches!(
        outcome,
        PairingUpdateApplyOutcome::Applied {
            direct_retry_triggered: true,
            ..
        }
    ));

    // Wait for hostname direct retry to resolve, verify /health, and stand.
    tokio::time::timeout(Duration::from_secs(2), async {
        while client.standing_hostname_direct().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("hostname-only changed offer established standing direct connection");
    assert!(dns_lookups.load(Ordering::Acquire) >= 1);

    // Next request uses the hostname-resolved direct connection immediately!
    let Carried::Answered(resp) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/ping").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"via-hostname-direct"
    );
    assert_eq!(direct_requests.load(Ordering::Acquire), 1);

    // Winning hostname key is recorded in `answered_direct`, and NO resolved IP
    // is ever persisted into `remotes.json`!
    redeemer.shutdown().await;
    let on_disk: Vec<StoredRemote> = read_records(&dir.path().join(REMOTES_FILE)).unwrap();
    assert!(on_disk[0].direct_ways.automatic_ips.is_empty());
    assert!(
        on_disk[0]
            .remote
            .ways
            .iter()
            .all(|w| !matches!(w, Way::Direct(_))),
        "resolved DNS IP must never be persisted to remotes.json"
    );
    assert_eq!(
        on_disk[0].direct_ways.answered_direct.first(),
        Some(&cfg_host.direct_key()),
        "winning hostname recorded in surviving success history"
    );

    drop(client);
    direct_task.abort();
    relay_task.abort();
}

#[tokio::test]
async fn total_retry_budget_bounds_multiple_stalled_addresses_and_slow_health_body() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let relay_addr = "https://relay.example.com".to_owned();

    // 8 stalled TCP listeners accepting connections and never speaking TLS.
    let mut stall_addrs = Vec::new();
    let mut stall_tasks = Vec::new();
    for _ in 0..8 {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        stall_addrs.push(listener.local_addr().unwrap());
        stall_tasks.push(tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        }));
    }

    // Slow-health-body TCP listener: completes PQ mTLS + HTTP/2 and sends
    // `200 OK` headers immediately, then stalls the response body forever!
    let slow_body_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let slow_body_addr = slow_body_listener.local_addr().unwrap();

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();

    let slow_body_task = {
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = slow_body_listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |_req: Request<Incoming>| async move {
                                let version = PairingProtocol::CURRENT.version.to_string();
                                // Never yields a body chunk or EOF!
                                let pending_stream = futures_util::stream::pending::<
                                    Result<Frame<Bytes>, Infallible>,
                                >();
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(PAIRING_PROTOCOL_HEADER, &version)
                                        .body(StreamBody::new(pending_stream))
                                        .unwrap(),
                                )
                            }),
                        )
                        .await;
                });
            }
        })
    };
    let relay_task = {
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |_req: Request<Incoming>| async move {
                                let version = PairingProtocol::CURRENT.version.to_string();
                                let body = serde_json::to_vec(&PairingHealth {
                                    protocol_version: PairingProtocol::CURRENT.version,
                                    host: None,
                                    grant: grant(
                                        &[PeerCapability::SessionsRead],
                                        PostureCeiling::Ask,
                                    )
                                    .into(),
                                    transport_support: TransportSupport::empty(),
                                })
                                .unwrap();
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(PAIRING_PROTOCOL_HEADER, &version)
                                        .body(Full::new(Bytes::from(body)))
                                        .unwrap(),
                                )
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let mut timings = fast_timings(policy);
    timings.handshake_timeout = Duration::from_millis(220);
    let limits = DirectDialLimits {
        lookup_timeout: Duration::from_millis(200),
        max_addresses_per_name: 16,
        max_concurrent_direct_attempts: 4,
        address_attempt_stagger: Duration::from_millis(15),
        direct_attempt_timeout: Duration::from_secs(5),
        ..DirectDialLimits::default()
    };

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id.clone())),
        timings,
    )
    .unwrap()
    .with_direct_dial_limits(limits);
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx.clone(),
    }));

    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    assert_eq!(
        unwrap_ok(redeemer.probe_remote("laptop").await).status,
        RemoteStatus::Available
    );
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // Case A: 8 stalled addresses must finish within ONE shared handshake_timeout
    // (~220ms), NOT 8 * direct_attempt_timeout!
    let start_a = tokio::time::Instant::now();
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: stall_addrs
                    .iter()
                    .map(|addr| ip_offer(&addr.to_string(), policy))
                    .collect(),
                hostnames: vec![],
            },
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );
    tokio::time::timeout(Duration::from_millis(900), async {
        while client.changed_offer_retry.lock().unwrap().trying {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("8 stalled addresses terminated within shared total retry budget");
    assert!(
        start_a.elapsed() < Duration::from_secs(1),
        "elapsed {:?} must be bounded by single handshake_timeout",
        start_a.elapsed()
    );

    // Case B: Slow `/health` response body must ALSO terminate within the same
    // shared total budget and NOT install the stalled connection as standing!
    let start_b = tokio::time::Instant::now();
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(&slow_body_addr.to_string(), policy)],
                hostnames: vec![],
            },
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );
    tokio::time::timeout(Duration::from_millis(900), async {
        while client.changed_offer_retry.lock().unwrap().trying {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("slow /health body read terminated within shared total retry budget");
    assert!(
        start_b.elapsed() < Duration::from_secs(1),
        "slow health body elapsed {:?}",
        start_b.elapsed()
    );
    assert!(
        !client.has_standing_direct(&[Way::Direct(slow_body_addr)]),
        "stalled /health connection must never be installed as standing"
    );

    drop(client);
    for t in stall_tasks {
        t.abort();
    }
    slow_body_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

#[tokio::test]
async fn newer_offer_immediately_supersedes_inflight_retry_and_closed_cancels_suspended_manual_ways()
 {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let relay_addr = "https://relay.example.com".to_owned();

    // Stalled listener (long timeout: 5 seconds!).
    let stall_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let stall_addr = stall_listener.local_addr().unwrap();
    let stall_accepted = Arc::new(Notify::new());
    let stall_task = {
        let stall_accepted = Arc::clone(&stall_accepted);
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = stall_listener.accept().await {
                stall_accepted.notify_one();
                held.push(socket);
            }
        })
    };

    // Live listener answering PQ mTLS + /health.
    let live_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let live_addr = live_listener.local_addr().unwrap();

    // Manual IP listener counting ANY TCP connection attempt!
    let manual_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let manual_addr = manual_listener.local_addr().unwrap();
    let manual_hits = Arc::new(AtomicUsize::new(0));
    let manual_task = {
        let manual_hits = Arc::clone(&manual_hits);
        tokio::spawn(async move {
            while let Ok((_socket, _)) = manual_listener.accept().await {
                manual_hits.fetch_add(1, Ordering::AcqRel);
            }
        })
    };

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();

    let serve_health =
        move |tls: tokio_rustls::server::TlsStream<Box<dyn shaman_pairing::ByteStream>>| {
            tokio::spawn(async move {
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |_req: Request<Incoming>| async move {
                            let version = PairingProtocol::CURRENT.version.to_string();
                            let body = serde_json::to_vec(&PairingHealth {
                                protocol_version: PairingProtocol::CURRENT.version,
                                host: None,
                                grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask)
                                    .into(),
                                transport_support: TransportSupport::empty(),
                            })
                            .unwrap();
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header(PAIRING_PROTOCOL_HEADER, &version)
                                    .body(Full::new(Bytes::from(body)))
                                    .unwrap(),
                            )
                        }),
                    )
                    .await;
            });
        };

    let live_task = {
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = live_listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_health(tls);
                    }
                });
            }
        })
    };
    let relay_task = {
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_health(tls);
                    }
                });
            }
        })
    };

    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let mut timings = fast_timings(policy);
    // Long 5-second timeout: if supersession waited for Pass 1 to time out,
    // our 1-second assertion below would fail!
    timings.handshake_timeout = Duration::from_secs(5);
    let limits = DirectDialLimits {
        direct_attempt_timeout: Duration::from_secs(5),
        address_attempt_stagger: Duration::from_millis(500),
        ..DirectDialLimits::default()
    };

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id.clone())),
        timings,
    )
    .unwrap()
    .with_direct_dial_limits(limits);
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx.clone(),
    }));

    // Part 1: Remote starts on Relay only, starts a retry on `stall_addr` (5s
    // timeout), then IMMEDIATELY supersedes with `live_addr` -> MUST cancel
    // Pass 1 immediately and connect well under 1 second!
    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    assert!(client.begin_following());
    assert_eq!(
        unwrap_ok(redeemer.probe_remote("laptop").await).status,
        RemoteStatus::Available
    );
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    let make_open = |addrs: Vec<SocketAddr>| PairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: addrs
                .into_iter()
                .map(|a| ip_offer(&a.to_string(), policy))
                .collect(),
            hostnames: vec![],
        },
        relays: vec![relay_addr.clone()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &make_open(vec![stall_addr]),
        PairingProtocol::CURRENT.version,
    );
    tokio::time::timeout(Duration::from_secs(2), stall_accepted.notified())
        .await
        .expect("stalled retry started");

    let supersede_start = tokio::time::Instant::now();
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &make_open(vec![live_addr]),
        PairingProtocol::CURRENT.version,
    );
    let live_way = Way::Direct(live_addr);
    tokio::time::timeout(Duration::from_secs(1), async {
        while !client.has_standing_direct(std::slice::from_ref(&live_way)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("newer offer immediately superseded stalled pass without waiting 5s");
    assert!(
        supersede_start.elapsed() < Duration::from_secs(1),
        "supersession took {:?}",
        supersede_start.elapsed()
    );

    // Part 2: Seed a second remote with a manual IP (`manual_addr`) AND
    // `stall_addr` recorded as the most recent direct success (so `stall_addr`
    // is attempted first at t=0ms while `manual_addr` sits behind the 500ms
    // stagger). Start the stalled retry, queue a pending offer targeting
    // `manual_addr`, and immediately deliver `Closed`: MUST cancel the
    // in-flight retry AND clear `pending_offer` so the suspended manual IP is
    // NEVER dialled!
    let mut closed_direct_ways = StoredDirectWays::from_staged_ways(
        &[
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: manual_addr.ip(),
                ports: DirectPorts::from_tcp(manual_addr.port()).unwrap(),
                provenance: IpProvenance::Manual,
            })),
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: stall_addr.ip(),
                ports: DirectPorts::from_tcp(stall_addr.port()).unwrap(),
                provenance: IpProvenance::Automatic,
            })),
        ],
        policy,
    );
    closed_direct_ways.note_direct_success(DirectEndpointKey::Ip(IpEndpointKey::new(
        stall_addr.ip(),
        DirectPorts::from_tcp(stall_addr.port()).unwrap(),
    )));
    closed_direct_ways.listener_state = StoredListenerState::Closed;

    let dir2 = tempfile::tempdir().unwrap();
    let redeemer2 = Redeemer::new(
        dir2.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        timings,
    )
    .unwrap()
    .with_direct_dial_limits(limits);
    redeemer2.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));

    let mut closed_stored = seed_remote(
        &redeemer2,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "desktop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: closed_direct_ways,
        },
    );
    let closed_client = unwrap_ok(redeemer2.staged_pairing_client(&closed_stored).await);
    assert!(closed_client.begin_following());
    assert_eq!(
        unwrap_ok(redeemer2.probe_remote("desktop").await).status,
        RemoteStatus::Available
    );
    let mut closed_fence = redeemer2
        .begin_update_stream(&closed_stored, &closed_client)
        .unwrap();
    manual_hits.store(0, Ordering::Release);

    redeemer2.apply_staged_pairing_update(
        &mut closed_stored,
        &mut closed_fence,
        &make_open(vec![stall_addr]),
        PairingProtocol::CURRENT.version,
    );
    tokio::time::timeout(Duration::from_secs(2), stall_accepted.notified())
        .await
        .expect("second stalled retry started");
    assert_eq!(
        manual_hits.load(Ordering::Acquire),
        0,
        "manual IP should still be waiting behind stagger while stall_addr is in flight"
    );

    // Queue a pending offer targeting `manual_addr`, then immediately close!
    redeemer2.apply_staged_pairing_update(
        &mut closed_stored,
        &mut closed_fence,
        &make_open(vec![manual_addr]),
        PairingProtocol::CURRENT.version,
    );
    redeemer2.apply_staged_pairing_update(
        &mut closed_stored,
        &mut closed_fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );

    tokio::time::timeout(Duration::from_millis(500), async {
        while closed_client.changed_offer_retry.lock().unwrap().trying {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Closed immediately cancelled in-flight direct retry");
    assert!(
        closed_client
            .changed_offer_retry
            .lock()
            .unwrap()
            .pending_offer
            .is_none()
    );
    assert_eq!(
        closed_stored.direct_ways.listener_state,
        StoredListenerState::Closed
    );
    assert_eq!(closed_stored.direct_ways.manual_ips.len(), 1);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        manual_hits.load(Ordering::Acquire),
        0,
        "suspended manual way must NOT be dialled after Closed"
    );

    drop(closed_client);
    drop(client);
    stall_task.abort();
    live_task.abort();
    manual_task.abort();
    relay_task.abort();
    redeemer2.shutdown().await;
    redeemer.shutdown().await;
}

#[tokio::test]
async fn note_network_change_causes_follow_staged_pairing_updates_to_return_lost_for_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let relay_addr = "https://relay.example.com".to_owned();

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let (updates_tx, updates_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let updates_rx = Arc::new(tokio::sync::Mutex::new(Some(updates_rx)));

    let relay_task = {
        let acceptor = acceptor.clone();
        let updates_rx = Arc::clone(&updates_rx);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let updates_rx = Arc::clone(&updates_rx);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let updates_rx = Arc::clone(&updates_rx);
                                async move {
                                    let version = PairingProtocol::CURRENT.version.to_string();
                                    if req.uri().path() == "/health" {
                                        let body = serde_json::to_vec(&serde_json::json!({
                                            "status": "ok",
                                            "protocol_version": PairingProtocol::CURRENT.version,
                                            "protocol_floor": PairingProtocol::CURRENT.floor,
                                            "capabilities": ["sessions_read"],
                                            "posture_ceiling": "ask",
                                        }))
                                        .unwrap();
                                        let stream = futures_util::stream::once(async move {
                                            Ok::<_, Infallible>(Frame::data(Bytes::from(body)))
                                        });
                                        return Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(PAIRING_PROTOCOL_HEADER, &version)
                                                .header(header::CONTENT_TYPE, "application/json")
                                                .body(StreamBody::new(Box::pin(stream)
                                                    as std::pin::Pin<
                                                        Box<
                                                            dyn futures_util::Stream<
                                                                    Item = Result<
                                                                        Frame<Bytes>,
                                                                        Infallible,
                                                                    >,
                                                                > + Send,
                                                        >,
                                                    >))
                                                .unwrap(),
                                        );
                                    }
                                    let rx = updates_rx.lock().await.take().expect("one stream");
                                    let stream =
                                        futures_util::stream::unfold(rx, |mut rx| async move {
                                            let upd = rx.recv().await?;
                                            let line =
                                                encode_pairing_update_line(&upd).unwrap().bytes;
                                            Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                                        });
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .header(header::CONTENT_TYPE, "application/x-ndjson")
                                            .body(StreamBody::new(Box::pin(stream)
                                                as std::pin::Pin<
                                                    Box<
                                                        dyn futures_util::Stream<
                                                                Item = Result<
                                                                    Frame<Bytes>,
                                                                    Infallible,
                                                                >,
                                                            > + Send,
                                                    >,
                                                >))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let policy = DirectAddressPolicy::STANDARD;
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));

    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut told_changes = redeemer.told_changes();

    let upd = |relays: Vec<String>| PairingUpdate {
        direct: DirectListenerOffer::Closed,
        relays,
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };

    updates_tx.send(upd(vec![relay_addr.clone()])).unwrap();

    let follow_redeemer = redeemer.clone();
    let follow_client = Arc::clone(&client);
    let follow_task = tokio::spawn(async move {
        follow_redeemer
            .follow_staged_pairing_updates(&mut stored, follow_client)
            .await
    });

    tokio::time::timeout(Duration::from_secs(2), told_changes.changed())
        .await
        .expect("initial update landed")
        .unwrap();

    // Advance network generation, then send another snapshot on the old stream:
    // `follow_staged_pairing_updates` MUST return `Followed::Lost` (NOT `LetGo`)
    // so the caller reconnects under the new network generation!
    redeemer.note_network_change();
    updates_tx
        .send(upd(vec![
            relay_addr,
            "https://relay-2.example.com".to_owned(),
        ]))
        .unwrap();

    let followed = tokio::time::timeout(Duration::from_secs(2), follow_task)
        .await
        .expect("stream exited promptly on network change")
        .unwrap();
    assert_eq!(
        followed,
        Followed::Lost,
        "stale network generation must yield Followed::Lost so keep_up reconnects"
    );

    drop(updates_tx);
    drop(client);
    relay_task.abort();
    redeemer.shutdown().await;
}

#[tokio::test]
async fn concurrent_scheduled_store_told_and_sync_flush_never_lose_final_update() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_pin = fresh_identity().fingerprint();
    let policy = DirectAddressPolicy::STANDARD;

    // 1 ms store interval so background `store_told` races tightly with
    // explicit `flush_pending_writes_sync()` and `shutdown()`.
    let mut timings = fast_timings(policy);
    timings.told_relays_store_interval = Duration::from_millis(1);

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id.clone())),
        timings,
    )
    .unwrap();
    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // Apply 20 rapid updates while interleaving `flush_pending_writes_sync()`.
    for octet in 1..=20u8 {
        let ip = format!("198.51.100.{octet}:7443");
        redeemer.apply_staged_pairing_update(
            &mut stored,
            &mut fence,
            &PairingUpdate {
                direct: DirectListenerOffer::Open {
                    addresses: vec![ip_offer(&ip, policy)],
                    hostnames: vec![],
                },
                relays: vec!["https://relay.example.com".to_owned()],
                offer: None,
                grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
                discovery_secret: None,
                transport_support: TransportSupport::empty(),
                network_sharing: None,
            },
            PairingProtocol::CURRENT.version,
        );
        if octet % 3 == 0 {
            redeemer.flush_pending_writes_sync();
        }
    }
    redeemer.shutdown_sync();

    // Reload from disk: final IP (198.51.100.20:7443) MUST be durably stored!
    let reloaded = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id)),
        fast_timings(policy),
    )
    .unwrap();
    let on_disk = unwrap_ok(reloaded.stored_remote("laptop"));
    assert_eq!(
        on_disk.direct_ways.automatic_ips,
        vec![ip_offer("198.51.100.20:7443", policy)],
        "final update must never be lost between scheduled store_told and sync flush/shutdown"
    );
    drop(client);
    reloaded.shutdown().await;
}

/// Minimal static [`HostResolver`] for hostname retry integration tests.
struct StaticHostResolver {
    expected_host: String,
    answers: Vec<SocketAddr>,
}

impl HostResolver for StaticHostResolver {
    fn lookup(
        &self,
        hostname: &str,
        port: u16,
    ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        let matched = hostname == self.expected_host;
        let answers: Vec<SocketAddr> = self
            .answers
            .iter()
            .map(|a| SocketAddr::new(a.ip(), port))
            .collect();
        Box::pin(async move { if matched { Ok(answers) } else { Ok(Vec::new()) } })
    }
}

/// Regression test: if a standing hostname direct connection returns `503`
/// (triggering `WayAttempt::TryNext`), `PairingHttpClient::carrier()` must
/// check `asked.failed` and fall back to the Relay instead of returning the
/// same standing hostname connection in an infinite loop.
#[tokio::test]
async fn standing_hostname_503_falls_back_to_relay_without_looping() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let relay_addr = "https://relay-503.example.com".to_owned();

    let direct_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let direct_addr = direct_listener.local_addr().unwrap();

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();

    let direct_return_503 = Arc::new(AtomicBool::new(false));
    let direct_hits = Arc::new(AtomicUsize::new(0));
    let relay_hits = Arc::new(AtomicUsize::new(0));

    let serve_conn = {
        let direct_return_503 = Arc::clone(&direct_return_503);
        let direct_hits = Arc::clone(&direct_hits);
        let relay_hits = Arc::clone(&relay_hits);
        move |tls: tokio_rustls::server::TlsStream<Box<dyn shaman_pairing::ByteStream>>,
              is_direct: bool| {
            let direct_return_503 = Arc::clone(&direct_return_503);
            let direct_hits = Arc::clone(&direct_hits);
            let relay_hits = Arc::clone(&relay_hits);
            tokio::spawn(async move {
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |_req: Request<Incoming>| {
                            let direct_return_503 = Arc::clone(&direct_return_503);
                            let direct_hits = Arc::clone(&direct_hits);
                            let relay_hits = Arc::clone(&relay_hits);
                            async move {
                                let version = PairingProtocol::CURRENT.version.to_string();
                                if is_direct {
                                    direct_hits.fetch_add(1, Ordering::AcqRel);
                                    if direct_return_503.load(Ordering::Acquire) {
                                        return Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::SERVICE_UNAVAILABLE)
                                                .header(PAIRING_PROTOCOL_HEADER, &version)
                                                .body(Full::new(Bytes::new()))
                                                .unwrap(),
                                        );
                                    }
                                } else {
                                    relay_hits.fetch_add(1, Ordering::AcqRel);
                                }
                                let body = serde_json::to_vec(&PairingHealth {
                                    protocol_version: PairingProtocol::CURRENT.version,
                                    host: None,
                                    grant: grant(
                                        &[PeerCapability::SessionsRead],
                                        PostureCeiling::Ask,
                                    )
                                    .into(),
                                    transport_support: TransportSupport::empty(),
                                })
                                .unwrap();
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(PAIRING_PROTOCOL_HEADER, &version)
                                        .body(Full::new(Bytes::from(body)))
                                        .unwrap(),
                                )
                            }
                        }),
                    )
                    .await;
            });
        }
    };

    let direct_task = {
        let acceptor = acceptor.clone();
        let serve_conn = serve_conn.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = direct_listener.accept().await {
                let acceptor = acceptor.clone();
                let serve_conn = serve_conn.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_conn(tls, true);
                    }
                });
            }
        })
    };
    let relay_task = {
        let acceptor = acceptor.clone();
        let serve_conn = serve_conn.clone();
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let serve_conn = serve_conn.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_conn(tls, false);
                    }
                });
            }
        })
    };

    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap()
    .with_host_resolver(Arc::new(StaticHostResolver {
        expected_host: "host503.example".to_owned(),
        answers: vec![direct_addr],
    }));
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));

    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    assert_eq!(
        unwrap_ok(redeemer.probe_remote("laptop").await).status,
        RemoteStatus::Available
    );
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // Upgrade to standing hostname direct connection.
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![],
                hostnames: vec![host_offer("host503.example", direct_addr.port())],
            },
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while client.standing_hostname_direct().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("hostname direct connection established");

    // Now have the direct listener return 503 on /health while Relay stays 200 OK.
    let direct_before = direct_hits.load(Ordering::Acquire);
    let relay_before = relay_hits.load(Ordering::Acquire);
    direct_return_503.store(true, Ordering::Release);

    let probed = tokio::time::timeout(Duration::from_secs(2), redeemer.probe_remote("laptop"))
        .await
        .expect("503 on standing hostname must NOT loop forever");
    assert_eq!(unwrap_ok(probed).status, RemoteStatus::Available);
    assert_eq!(
        direct_hits.load(Ordering::Acquire) - direct_before,
        1,
        "standing hostname should be tried once and skipped after 503"
    );
    assert_eq!(
        relay_hits.load(Ordering::Acquire) - relay_before,
        1,
        "probe must fall back to the standing Relay connection"
    );

    drop(client);
    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// Regression test: if a hostname retry pass is mid-dial when a newer update
/// withdraws all direct ways (`direct.is_empty()`), `retry_direct_on_changed_offer`
/// must bump generation and cancel the running pass BEFORE returning early so
/// the withdrawn hostname can never finish and install itself as standing.
#[tokio::test]
async fn withdrawn_empty_offer_cancels_inflight_hostname_retry_and_never_installs_standing() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let relay_addr = "https://relay-withdraw.example.com".to_owned();

    let direct_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let direct_addr = direct_listener.local_addr().unwrap();

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();

    let direct_dial_started = Arc::new(Notify::new());
    let allow_direct_accept = Arc::new(Notify::new());
    let direct_health_hits = Arc::new(AtomicUsize::new(0));
    let relay_health_hits = Arc::new(AtomicUsize::new(0));

    let serve_health = |tls: tokio_rustls::server::TlsStream<
        Box<dyn shaman_pairing::ByteStream>,
    >,
                        counter: Arc<AtomicUsize>| {
        tokio::spawn(async move {
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(
                    TokioIo::new(tls),
                    service_fn(move |_req: Request<Incoming>| {
                        let counter = Arc::clone(&counter);
                        async move {
                            counter.fetch_add(1, Ordering::AcqRel);
                            let version = PairingProtocol::CURRENT.version.to_string();
                            let body = serde_json::to_vec(&PairingHealth {
                                protocol_version: PairingProtocol::CURRENT.version,
                                host: None,
                                grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask)
                                    .into(),
                                transport_support: TransportSupport::empty(),
                            })
                            .unwrap();
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header(PAIRING_PROTOCOL_HEADER, &version)
                                    .body(Full::new(Bytes::from(body)))
                                    .unwrap(),
                            )
                        }
                    }),
                )
                .await;
        });
    };

    let direct_task = {
        let acceptor = acceptor.clone();
        let direct_dial_started = Arc::clone(&direct_dial_started);
        let allow_direct_accept = Arc::clone(&allow_direct_accept);
        let direct_health_hits = Arc::clone(&direct_health_hits);
        tokio::spawn(async move {
            while let Ok((stream, _)) = direct_listener.accept().await {
                direct_dial_started.notify_one();
                let acceptor = acceptor.clone();
                let allow_direct_accept = Arc::clone(&allow_direct_accept);
                let direct_health_hits = Arc::clone(&direct_health_hits);
                tokio::spawn(async move {
                    allow_direct_accept.notified().await;
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_health(tls, direct_health_hits);
                    }
                });
            }
        })
    };
    let relay_task = {
        let acceptor = acceptor.clone();
        let relay_health_hits = Arc::clone(&relay_health_hits);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let relay_health_hits = Arc::clone(&relay_health_hits);
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_health(tls, relay_health_hits);
                    }
                });
            }
        })
    };

    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap()
    .with_host_resolver(Arc::new(StaticHostResolver {
        expected_host: "withdrawn.example".to_owned(),
        answers: vec![direct_addr],
    }));
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));

    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    assert!(client.begin_following());
    assert_eq!(
        unwrap_ok(redeemer.probe_remote("laptop").await).status,
        RemoteStatus::Available
    );
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // Offer hostname `withdrawn.example`; wait until its TCP dial is mid-flight.
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![],
                hostnames: vec![host_offer("withdrawn.example", direct_addr.port())],
            },
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );
    tokio::time::timeout(Duration::from_secs(2), direct_dial_started.notified())
        .await
        .expect("hostname direct dial started");
    assert!(client.changed_offer_retry.lock().unwrap().trying);

    // Withdraw all direct ways while the hostname dial is still in flight.
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![],
                hostnames: vec![],
            },
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );

    // Release the TLS accept gate: even if the server tries to complete the
    // handshake, the cancelled pass MUST NOT install `standing_direct_hostname`.
    allow_direct_accept.notify_waiters();

    tokio::time::timeout(Duration::from_millis(500), async {
        while client.changed_offer_retry.lock().unwrap().trying {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("empty direct offer cancelled in-flight hostname retry");
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(
        client.standing_hostname_direct().is_none(),
        "withdrawn hostname must NEVER be installed as standing"
    );
    assert!(
        unwrap_ok(redeemer.stored_remote("laptop"))
            .direct_ways
            .answered_direct
            .is_empty(),
        "withdrawn hostname must NEVER record direct success"
    );

    // Subsequent probe must ride the Relay, never direct.
    let relay_before = relay_health_hits.load(Ordering::Acquire);
    let direct_before = direct_health_hits.load(Ordering::Acquire);
    assert_eq!(
        unwrap_ok(redeemer.probe_remote("laptop").await).status,
        RemoteStatus::Available
    );
    assert_eq!(relay_health_hits.load(Ordering::Acquire) - relay_before, 1);
    assert_eq!(
        direct_health_hits.load(Ordering::Acquire) - direct_before,
        0
    );

    drop(client);
    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// Regression test: `Redeemer::check_connections` must check and evict a dead
/// standing hostname direct connection (for example after a phone wakes on
/// another network) so subsequent requests do not stall on it.
#[tokio::test]
async fn check_connections_evicts_dead_standing_hostname_connection() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let relay_addr = "https://relay-check.example.com".to_owned();

    let direct_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let direct_addr = direct_listener.local_addr().unwrap();

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();

    let direct_stalled = Arc::new(AtomicBool::new(false));
    let direct_dials = Arc::new(AtomicUsize::new(0));
    let relay_hits = Arc::new(AtomicUsize::new(0));

    let serve_conn = {
        let direct_stalled = Arc::clone(&direct_stalled);
        let relay_hits = Arc::clone(&relay_hits);
        move |tls: tokio_rustls::server::TlsStream<Box<dyn shaman_pairing::ByteStream>>,
              is_direct: bool| {
            let direct_stalled = Arc::clone(&direct_stalled);
            let relay_hits = Arc::clone(&relay_hits);
            tokio::spawn(async move {
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |_req: Request<Incoming>| {
                            let direct_stalled = Arc::clone(&direct_stalled);
                            let relay_hits = Arc::clone(&relay_hits);
                            async move {
                                if is_direct && direct_stalled.load(Ordering::Acquire) {
                                    // Simulate a black-holed connection after waking
                                    // on another network: never answer.
                                    std::future::pending::<()>().await;
                                }
                                if !is_direct {
                                    relay_hits.fetch_add(1, Ordering::AcqRel);
                                }
                                let version = PairingProtocol::CURRENT.version.to_string();
                                let body = serde_json::to_vec(&PairingHealth {
                                    protocol_version: PairingProtocol::CURRENT.version,
                                    host: None,
                                    grant: grant(
                                        &[PeerCapability::SessionsRead],
                                        PostureCeiling::Ask,
                                    )
                                    .into(),
                                    transport_support: TransportSupport::empty(),
                                })
                                .unwrap();
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(PAIRING_PROTOCOL_HEADER, &version)
                                        .body(Full::new(Bytes::from(body)))
                                        .unwrap(),
                                )
                            }
                        }),
                    )
                    .await;
            });
        }
    };

    let direct_task = {
        let acceptor = acceptor.clone();
        let serve_conn = serve_conn.clone();
        let direct_dials = Arc::clone(&direct_dials);
        tokio::spawn(async move {
            while let Ok((stream, _)) = direct_listener.accept().await {
                direct_dials.fetch_add(1, Ordering::AcqRel);
                let acceptor = acceptor.clone();
                let serve_conn = serve_conn.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_conn(tls, true);
                    }
                });
            }
        })
    };
    let relay_task = {
        let acceptor = acceptor.clone();
        let serve_conn = serve_conn.clone();
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let serve_conn = serve_conn.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    {
                        serve_conn(tls, false);
                    }
                });
            }
        })
    };

    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap()
    .with_host_resolver(Arc::new(StaticHostResolver {
        expected_host: "sleep.example".to_owned(),
        answers: vec![direct_addr],
    }));
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));

    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    assert_eq!(
        unwrap_ok(redeemer.probe_remote("laptop").await).status,
        RemoteStatus::Available
    );
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // Upgrade to standing hostname direct connection.
    redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![],
                hostnames: vec![host_offer("sleep.example", direct_addr.port())],
            },
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );
    // What is asked over the Relay meanwhile looks for a direct way too, and leaves it to the dial
    // under way: a second connection could take the first one's place as it is checked.
    assert_eq!(
        unwrap_ok(redeemer.probe_remote("laptop").await).status,
        RemoteStatus::Available
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while client.standing_hostname_direct().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("hostname direct connection established");

    assert!(!client.direct_retry.lock().unwrap().trying);
    assert_eq!(direct_dials.load(Ordering::Acquire), 1);

    // Black-hole the standing hostname connection while Relay remains healthy.
    direct_stalled.store(true, Ordering::Release);

    let checked = redeemer
        .check_connections("laptop", Duration::from_millis(120))
        .await;
    assert_eq!(
        checked.given_up, 1,
        "dead standing hostname connection must be given up by check_connections"
    );
    assert_eq!(
        checked.answered, 1,
        "healthy Relay connection must still be counted as answered"
    );
    assert!(
        client.standing_hostname_direct().is_none(),
        "dead standing hostname connection must be evicted"
    );

    // Subsequent probe must go straight over the healthy Relay without hanging.
    let relay_before = relay_hits.load(Ordering::Acquire);
    let probed = tokio::time::timeout(Duration::from_secs(1), redeemer.probe_remote("laptop"))
        .await
        .expect("probe succeeds immediately over Relay after dead hostname eviction");
    assert_eq!(unwrap_ok(probed).status, RemoteStatus::Available);
    assert_eq!(relay_hits.load(Ordering::Acquire) - relay_before, 1);

    drop(client);
    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

//! Integration tests for staged Phase 1 `PairingUpdate` consumer, `remotes.json`
//! provenance & legacy migration, suspension, seven-axis fencing, orderly
//! shutdown persistence, and coalesced active direct retry over Relay -> Direct
//! upgrades (Spec #1168, ADR-0119, ADR-0120, #507).

use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use http::{Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use shaman_identity::{CanonicalIdentity, Fingerprint, IdentityKind};
use shaman_pairing::{
    Carried, DirectAddressPolicy, DirectEndpointKey, DirectHostname, DirectHostnameEndpoint,
    DirectHostnameOffer, DirectIpEndpoint, DirectIpOffer, DirectListenerOffer, DirectPorts,
    DiscoveryApplyOutcome, GivenIdentity, HostnameProvenance, IdentityMaterial, IpProvenance,
    Keepalive, MULTIPLEXED, PAIRING_PROTOCOL_HEADER, PAIRING_UPDATES_PATH, PairingHealth,
    PairingProtocol, PairingUpdateApplyOutcome, REMOTES_FILE, Redeemer, RedeemerTimings, RelayJoin,
    RelayWays, StagedDirectWay, StagedPairingUpdate, StagedWay, StoredDirectWays,
    StoredListenerState, StoredRemote, TransportSupport, Wanted,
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
    let upd_unavail = StagedPairingUpdate {
        direct: DirectListenerOffer::OpenUnavailable {
            hostnames: Some(vec![cfg_host.clone()]),
        },
        relays: vec!["https://relay-a.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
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
    let upd_open = StagedPairingUpdate {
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
    let upd_empty = StagedPairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![],
            hostnames: vec![],
        },
        relays: vec!["https://relay-a.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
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
    let upd_empty = StagedPairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![],
            hostnames: vec![],
        },
        relays: vec!["https://relay.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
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
    let upd_closed = StagedPairingUpdate {
        direct: DirectListenerOffer::Closed,
        relays: vec!["https://relay.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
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
    let upd_reopen = StagedPairingUpdate {
        direct: DirectListenerOffer::OpenUnavailable { hostnames: None },
        relays: vec!["https://relay.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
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
                name: "old-name".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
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
        |ip: &str, caps: &[PeerCapability], secret: Option<DiscoverySecret>| StagedPairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(ip, policy)],
                hostnames: vec![],
            },
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: grant(caps, PostureCeiling::Ask).into(),
            discovery_secret: secret,
            transport_support: TransportSupport::empty(),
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
                name: "new-name".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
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
    let (updates_tx, updates_rx) = mpsc::unbounded_channel::<StagedPairingUpdate>();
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
        .send(StagedPairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(&dead_direct_addr.to_string(), policy)],
                hostnames: vec![],
            },
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
        })
        .unwrap();

    let mut told_changes = redeemer.told_changes();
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
        .send(StagedPairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(&live_direct_addr.to_string(), policy)],
                hostnames: vec![],
            },
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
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
        .send(StagedPairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec![],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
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

    // When a fresh eligible way appears again via an authenticated update, the
    // preserved pairing becomes reachable again!
    updates_tx
        .send(StagedPairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(&live_direct_addr.to_string(), policy)],
                hostnames: vec![],
            },
            relays: vec![],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
        })
        .unwrap();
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
        &StagedPairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![ip_offer(&dead_direct_addr.to_string(), policy)],
                hostnames: vec![],
            },
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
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
    let _ = tokio::time::timeout(Duration::from_secs(2), follow_task).await;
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
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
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
    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let probe = unwrap_ok(redeemer.probe_remote("laptop").await);
    assert_eq!(probe.status, RemoteStatus::Available);
    assert!(client.has_standing_relay(&[Way::Relay(relay_addr.clone())]));

    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // Update 1 offers `stall_addr` -> starts the ONE active direct retry.
    let make_upd = |addr: SocketAddr| StagedPairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![ip_offer(&addr.to_string(), policy)],
            hostnames: vec![],
        },
        relays: vec![relay_addr.clone()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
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

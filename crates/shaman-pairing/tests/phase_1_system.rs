//! End-to-end Phase 1 system verification & seeded boundary integration tests
//! (Spec #1168, Decision #1164, Issue #1178).
//!
//! Runs deterministically on macOS, Linux, and Windows with real TCP sockets,
//! real PQ mTLS 1.3 (`X25519MLKEM768` + ML-DSA-87), real HTTP/2, injectable
//! millisecond timings/deadlines, and synthetic RFC 5737 / `.example` fixtures:
//! - Link-local-only authoritative empty withdrawal and VPN preservation / off-link rejection
//! - Hostname churn across sequential dials and transient non-persistence
//! - Relay healing with coalesced active direct retry preserving in-flight relay requests
//! - Listener suspension (`Closed`) and bounded fresh-match LAN reopening
//! - Overlapping subnets across distinct interfaces, per-interface privacy, and stale callback fencing
//! - Offline discovery secret rotation (stale secret rejected, no fingerprint fallback, authenticated catch-up)
//! - WSL transport preference preserved alongside dynamic direct ways
//! - Seeded deadline boundaries (just before, at, and after deadlines) retaining failing seeds

use std::{
    convert::Infallible,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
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
    ByteStream, Carried, DirectAddressPolicy, DirectDialLimits, DirectHostname,
    DirectHostnameOffer, DirectIpOffer, DirectListenerOffer, DirectPorts, DiscoveryInterface,
    Followed, GivenIdentity, HostResolver, IdentityMaterial, IpPrefix, Keepalive,
    LanCandidateRejection, LanDiscoveryCache, LanProbeMode, LanRecoveryDispatch,
    LanSuspendedProbeOutcome, MULTIPLEXED, ObservedLanService, PAIRING_PROTOCOL_HEADER,
    PAIRING_UPDATES_PATH, PairingHealth, PairingProtocol, PairingUpdate, PairingUpdateApplyOutcome,
    REMOTES_FILE, Redeemer, RedeemerTimings, RelayJoin, RelayWays, StoredDirectWays,
    StoredListenerState, StoredRemote, TransportSupport, Wanted, WslDial, WslListener,
    WslTransport,
    discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
    encode_pairing_update_line,
    invite_v2::InviteToken,
    pq::{ClientEligibility, pq_server_config, pq_tls_accept_with_context},
    read_records,
};
use shaman_protocol::{PeerCapability, PeerGrant, PostureCeiling, Remote, RemoteStatus, Way};
use tokio::{
    io::duplex,
    net::{TcpListener, TcpStream},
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
        direct_head_start: Duration::from_millis(25),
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

async fn install_secret_via_update(
    redeemer: &Redeemer,
    stored: &mut StoredRemote,
    secret: DiscoverySecret,
    direct: DirectListenerOffer,
    relays: Vec<String>,
) {
    let client = unwrap_ok(redeemer.staged_pairing_client(stored).await);
    let _ = client.begin_following();
    let mut fence = redeemer.begin_update_stream(stored, &client).unwrap();
    let update = PairingUpdate {
        direct,
        relays,
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: Some(secret),
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    let outcome = redeemer.apply_staged_pairing_update(
        stored,
        &mut fence,
        &update,
        PairingProtocol::CURRENT.version,
    );
    assert!(
        matches!(outcome, PairingUpdateApplyOutcome::Applied { .. }),
        "expected secret update to apply, got {outcome:?}"
    );
}

async fn ask_tag(redeemer: &Redeemer, remote_name: &str, path: &str) -> Bytes {
    let req = Request::builder()
        .uri(path)
        .body(Full::new(Bytes::new()))
        .unwrap();
    let Carried::Answered(resp) =
        unwrap_ok(redeemer.ask_remote(remote_name, req, None, 1024).await)
    else {
        panic!("unexpected TooLarge");
    };
    resp.into_body().collect().await.unwrap().to_bytes()
}

fn real_loopback_interface() -> DiscoveryInterface {
    let loopback = if_addrs::get_if_addrs()
        .expect("scan OS interfaces")
        .into_iter()
        .find(|iface| iface.is_loopback() && iface.index.is_some_and(|idx| idx != 0))
        .expect("OS loopback interface must exist");
    DiscoveryInterface {
        index: loopback.index.expect("nonzero loopback index"),
        name: loopback.name,
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(127, 0, 0, 0), 8).unwrap()],
    }
}

#[derive(Debug)]
struct AdmitOne(Fingerprint);

impl ClientEligibility for AdmitOne {
    fn is_eligible(&self, identity: &CanonicalIdentity, _token: Option<&InviteToken>) -> bool {
        identity.fingerprint() == self.0
    }
}

/// Binds two distinct loopback listeners (`127.0.0.1:P` and `[::1]:P`) on the
/// exact same TCP port `P` so DNS churn tests can rotate resolved IP addresses
/// while keeping hostname and port completely unchanged across dials.
async fn bind_dual_stack_same_port() -> (TcpListener, TcpListener, u16) {
    for _ in 0..16 {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = v4.local_addr().unwrap().port();
        if let Ok(v6) = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            return (v4, v6, port);
        }
    }
    panic!("failed to bind matching ephemeral port on 127.0.0.1 and [::1]");
}

/// Real pinned PQ mTLS 1.3 + HTTP/2 server answering `/health` and `/v1/tag`.
struct PqDirectServer {
    addr: SocketAddr,
    health_hits: Arc<AtomicUsize>,
    tag_hits: Arc<AtomicUsize>,
    shutdown: tokio::sync::watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl PqDirectServer {
    async fn start(
        server_id: &IdentityMaterial,
        allowed_client: Fingerprint,
        tag: &'static str,
    ) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        Self::start_with_listener(listener, server_id, allowed_client, tag)
    }

    fn start_with_listener(
        listener: TcpListener,
        server_id: &IdentityMaterial,
        allowed_client: Fingerprint,
        tag: &'static str,
    ) -> Self {
        let addr = listener.local_addr().unwrap();
        let tls = pq_server_config(
            &server_id.signer,
            Arc::new(AdmitOne(allowed_client)),
            vec![MULTIPLEXED.to_vec()],
            true,
        )
        .unwrap();
        let acceptor = TlsAcceptor::from(tls.config);
        let health_hits = Arc::new(AtomicUsize::new(0));
        let tag_hits = Arc::new(AtomicUsize::new(0));
        let h_hits = Arc::clone(&health_hits);
        let t_hits = Arc::clone(&tag_hits);
        let (shutdown, mut shutdown_rx) = tokio::sync::watch::channel(false);

        let task = tokio::spawn(async move {
            let mut conns = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        conns.abort_all();
                        break;
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let acceptor = acceptor.clone();
                        let h_hits = Arc::clone(&h_hits);
                        let t_hits = Arc::clone(&t_hits);
                        conns.spawn(async move {
                            let Ok(tls_stream) = pq_tls_accept_with_context(
                                &acceptor,
                                stream,
                                shaman_identity::SignContext::default(),
                            )
                            .await
                            else {
                                return;
                            };
                            let io = TokioIo::new(tls_stream);
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let h_hits = Arc::clone(&h_hits);
                                let t_hits = Arc::clone(&t_hits);
                                async move {
                                    let path = req.uri().path();
                                    if path == "/health" {
                                        h_hits.fetch_add(1, Ordering::SeqCst);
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
                                                .header(
                                                    PAIRING_PROTOCOL_HEADER,
                                                    PairingProtocol::CURRENT.header_value(),
                                                )
                                                .header(header::CONTENT_TYPE, "application/json")
                                                .body(Full::new(Bytes::from(body)))
                                                .unwrap(),
                                        )
                                    } else if path.ends_with("/tag") {
                                        t_hits.fetch_add(1, Ordering::SeqCst);
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(
                                                    PAIRING_PROTOCOL_HEADER,
                                                    PairingProtocol::CURRENT.header_value(),
                                                )
                                                .body(Full::new(Bytes::from_static(tag.as_bytes())))
                                                .unwrap(),
                                        )
                                    } else {
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::NOT_FOUND)
                                                .header(
                                                    PAIRING_PROTOCOL_HEADER,
                                                    PairingProtocol::CURRENT.header_value(),
                                                )
                                                .body(Full::new(Bytes::new()))
                                                .unwrap(),
                                        )
                                    }
                                }
                            });
                            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                                .serve_connection(io, svc)
                                .await;
                        });
                    }
                }
            }
        });

        Self {
            addr,
            health_hits,
            tag_hits,
            shutdown,
            task,
        }
    }

    fn stop(self) {
        let _ = self.shutdown.send(true);
        self.task.abort();
    }
}

/// Programmable OS DNS resolver for hostname churn and deadline boundary tests.
struct ScriptedDns {
    entries: StdMutex<Vec<(Vec<IpAddr>, Duration)>>,
    calls: AtomicUsize,
}

impl ScriptedDns {
    fn new(steps: Vec<(Vec<IpAddr>, Duration)>) -> Self {
        Self {
            entries: StdMutex::new(steps),
            calls: AtomicUsize::new(0),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl HostResolver for ScriptedDns {
    fn lookup(
        &self,
        _hostname: &str,
        port: u16,
    ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        let guard = self.entries.lock().unwrap();
        let (ips, delay) = if guard.is_empty() {
            (Vec::new(), Duration::ZERO)
        } else {
            let pick = idx.min(guard.len() - 1);
            guard[pick].clone()
        };
        drop(guard);
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Ok(ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect())
        })
    }
}

/// Real TCP loopback relay stand-in connecting peer joins over OS TCP sockets
/// to a real PQ mTLS + HTTP/2 server listener.
struct TcpLoopbackRelay {
    address: String,
    tcp_addr: SocketAddr,
}

impl RelayWays for TcpLoopbackRelay {
    fn served_through(&self, relay: &str) -> Option<String> {
        (relay == self.address).then(|| self.address.clone())
    }

    fn chosen(&self, relay: &str) -> bool {
        relay == self.address
    }

    fn join(&self, relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
        let expected = self.address.clone();
        let tcp_addr = self.tcp_addr;
        Box::pin(async move {
            if relay != expected {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "unknown relay",
                ));
            }
            let stream = TcpStream::connect(tcp_addr).await?;
            Ok(Box::new(stream) as Box<dyn ByteStream>)
        })
    }
}

/// Synthetic WSL transport routing `Way::Wsl { port }` over a duplex channel to
/// a real PQ mTLS HTTP/2 server so WSL preference is verified on every desktop
/// OS (macOS, Linux, Windows).
struct LoopbackWslTransport {
    port: u32,
    incoming: mpsc::UnboundedSender<tokio::io::DuplexStream>,
    dials: Arc<AtomicUsize>,
}

impl WslTransport for LoopbackWslTransport {
    fn can_dial(&self) -> bool {
        true
    }

    fn bind(
        &self,
        _vm_id: Option<shaman_pairing::VmId>,
        _port: u32,
    ) -> std::io::Result<Box<dyn WslListener>> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "bind unused in test",
        ))
    }

    fn dial(&self, _vm_id: Option<shaman_pairing::VmId>, port: u32, _wanted: Wanted) -> WslDial {
        let expected = self.port;
        let tx = self.incoming.clone();
        let dials = Arc::clone(&self.dials);
        Box::pin(async move {
            if port != expected {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "wrong wsl port",
                ));
            }
            dials.fetch_add(1, Ordering::SeqCst);
            let (client_side, server_side) = duplex(64 * 1024);
            tx.send(server_side)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "wsl closed"))?;
            Ok(Box::new(client_side) as Box<dyn ByteStream>)
        })
    }
}

/// Tiny deterministic xorshift64* PRNG for seeded deadline/delivery scenarios.
struct SeededRng(u64);

impl SeededRng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range_u64(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
        if lo >= hi_inclusive {
            return lo;
        }
        lo + (self.next_u64() % (hi_inclusive - lo + 1))
    }
}

#[tokio::test]
async fn link_local_only_and_vpn_policy_filtering_across_invites_updates_and_lan_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_id = fresh_identity();
    let policy = DirectAddressPolicy::STANDARD;

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id)),
        fast_timings(policy),
    )
    .unwrap();

    // Seed remote with VPN (100.64.x.x), LAN (192.0.2.x), ULA, and a manual endpoint.
    let vpn_ip = ip_offer("100.64.20.1:7777", policy);
    let lan_ip = ip_offer("192.0.2.10:7777", policy);
    let ula_ip = ip_offer("[fd7a:115c:a1e0::1]:7777", policy);
    let manual_ip = ip_offer("198.51.100.44:8443", policy);
    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "vpn-host".to_owned(),
                fingerprint: server_id.fingerprint().to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: server_id.fingerprint(),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays {
                tracked: true,
                listener_state: StoredListenerState::Open,
                automatic_ips: vec![lan_ip, vpn_ip, ula_ip],
                configured_hostnames: vec![host_offer("vpn-host.example", 7777)],
                manual_ips: vec![manual_ip],
                invite_only_hostnames: Vec::new(),
                ..StoredDirectWays::default()
            },
        },
    );

    // Verify link-local IPv4 and IPv6 are dropped by STANDARD policy while VPN/ULA/LAN survive.
    assert!(
        policy
            .normalize_socket_addr("169.254.10.20:7777".parse().unwrap())
            .is_err()
    );
    assert!(
        policy
            .normalize_socket_addr("[fe80::1]:7777".parse().unwrap())
            .is_err()
    );
    assert!(
        policy
            .normalize_socket_addr("100.64.20.1:7777".parse().unwrap())
            .is_ok()
    );
    assert!(
        policy
            .normalize_socket_addr("[fd7a:115c:a1e0::1]:7777".parse().unwrap())
            .is_ok()
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();

    // 1. Authoritative empty Open update (simulating a link-local-only host)
    //    withdraws automatic IPs while preserving manual IP, configured hostname, and relay.
    let secret = DiscoverySecret::generate().unwrap();
    let link_local_only_update = PairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: Vec::new(),
            hostnames: vec![host_offer("vpn-host.example", 7777)],
        },
        relays: vec!["https://relay.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: Some(secret.clone()),
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    let outcome = redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &link_local_only_update,
        PairingProtocol::CURRENT.version,
    );
    assert!(matches!(outcome, PairingUpdateApplyOutcome::Applied { .. }));
    assert!(
        stored.direct_ways.automatic_ips.is_empty(),
        "link-local-only authoritative empty update must withdraw automatic IPs"
    );
    assert_eq!(stored.direct_ways.manual_ips, vec![manual_ip]);
    assert_eq!(
        stored.direct_ways.configured_hostnames,
        vec![host_offer("vpn-host.example", 7777)]
    );

    // 2. VPN interface IP advertised on an ordinary LAN interface (192.0.2.0/24)
    //    must be rejected as off-link.
    let lan_iface = DiscoveryInterface {
        index: 7,
        name: "en0".to_owned(),
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()],
    };
    let instance = DiscoveryInstance::for_announcement(
        &secret,
        &server_id.fingerprint(),
        DiscoveryNonce::from_bytes([0x31; 16]),
    )
    .encode();
    let browse_gen = redeemer.lan_discovery_cache().browse_generation();

    let off_link_vpn = ObservedLanService {
        instance_name: instance,
        tcp_port: 7777,
        udp_port: None,
        addresses: vec![
            IpAddr::V4(Ipv4Addr::new(100, 64, 20, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 1, 9)),
        ],
        interface: lan_iface,
        ttl: Duration::from_secs(60),
        browse_generation: browse_gen,
    };
    let vpn_ingest = redeemer.ingest_lan_discovery(&off_link_vpn);
    assert_eq!(
        vpn_ingest.rejected,
        Some(LanCandidateRejection::NoEligibleOnLinkAddresses),
        "VPN and link-local addresses must never be admitted as on-link LAN candidates"
    );

    // 3. Re-announcing VPN + LAN in an authoritative Open PairingUpdate preserves both.
    let vpn_restored = PairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![vpn_ip, lan_ip, ula_ip],
            hostnames: vec![host_offer("vpn-host.example", 7777)],
        },
        relays: vec!["https://relay.example.com".to_owned()],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    let restored_outcome = redeemer.apply_staged_pairing_update(
        &mut stored,
        &mut fence,
        &vpn_restored,
        PairingProtocol::CURRENT.version,
    );
    assert!(matches!(
        restored_outcome,
        PairingUpdateApplyOutcome::Applied { .. }
    ));
    assert_eq!(stored.direct_ways.automatic_ips.len(), 3);

    redeemer.shutdown().await;
}

#[tokio::test]
async fn hostname_churn_follows_changing_dns_across_dials_and_stays_transient() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_id = fresh_identity();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;

    // Bind two distinct servers on 127.0.0.1:P and [::1]:P (exact same port P)
    // so hostname AND port stay completely unchanged with zero PairingUpdate
    // while OS DNS rotates the resolved IP from 127.0.0.1 -> ::1 between dials.
    let (listener_v4, listener_v6, shared_port) = bind_dual_stack_same_port().await;
    let srv_v4 = PqDirectServer::start_with_listener(
        listener_v4,
        &server_id,
        local_id.fingerprint(),
        "srv-v4",
    );
    let srv_v6 = PqDirectServer::start_with_listener(
        listener_v6,
        &server_id,
        local_id.fingerprint(),
        "srv-v6",
    );

    let dns = Arc::new(ScriptedDns::new(vec![
        (
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            Duration::from_millis(2),
        ),
        (
            vec![IpAddr::V6(Ipv6Addr::LOCALHOST)],
            Duration::from_millis(2),
        ),
    ]));

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id)),
        fast_timings(policy),
    )
    .unwrap()
    .with_host_resolver(Arc::clone(&dns) as Arc<dyn HostResolver>)
    .with_direct_dial_limits(DirectDialLimits {
        lookup_timeout: Duration::from_millis(200),
        max_addresses_per_name: 16,
        max_concurrent_direct_attempts: 4,
        address_attempt_stagger: Duration::from_millis(10),
        direct_attempt_timeout: Duration::from_secs(2),
        ..DirectDialLimits::default()
    });

    let stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "churn-host".to_owned(),
                fingerprint: server_id.fingerprint().to_hex(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: server_id.fingerprint(),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays {
                tracked: true,
                listener_state: StoredListenerState::Open,
                automatic_ips: Vec::new(),
                configured_hostnames: vec![host_offer("moving.example", shared_port)],
                manual_ips: Vec::new(),
                invite_only_hostnames: Vec::new(),
                ..StoredDirectWays::default()
            },
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let _ = client.begin_following();
    let body_a = ask_tag(&redeemer, "churn-host", "/v1/tag").await;
    assert_eq!(&body_a[..], b"srv-v4");
    assert_eq!(dns.call_count(), 1);

    // Stop the IPv4 server and evict the dead connection; keep hostname and
    // port completely unchanged (NO PairingUpdate) so dial 2 MUST re-resolve
    // OS DNS and follow the rotated IPv6 target.
    srv_v4.stop();
    redeemer
        .check_connections("churn-host", Duration::from_secs(1))
        .await;

    let body_b = ask_tag(&redeemer, "churn-host", "/v1/tag").await;
    assert_eq!(&body_b[..], b"srv-v6");
    assert!(
        dns.call_count() >= 2,
        "hostname must resolve anew per dial across IP-address churn"
    );

    redeemer.shutdown().await;
    let persisted: Vec<StoredRemote> = read_records(&dir.path().join(REMOTES_FILE)).unwrap();
    assert!(
        persisted[0].direct_ways.automatic_ips.is_empty(),
        "DNS lookup results must remain strictly transient and never persist as IPs"
    );

    srv_v6.stop();
}

#[tokio::test]
async fn relay_healing_coalesced_direct_retry_preserves_inflight_relay_work() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_id = fresh_identity();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let relay_addr = "https://relay.example.com".to_owned();

    let direct_srv =
        PqDirectServer::start(&server_id, local_id.fingerprint(), "direct-healed").await;

    let relay_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let relay_tcp_addr = relay_listener.local_addr().unwrap();
    let (updates_tx, updates_rx) = mpsc::unbounded_channel::<Bytes>();
    let updates_rx = Arc::new(tokio::sync::Mutex::new(Some(updates_rx)));
    let slow_started = Arc::new(Notify::new());
    let release_slow = Arc::new(Notify::new());
    let slow_started_srv = Arc::clone(&slow_started);
    let release_slow_srv = Arc::clone(&release_slow);

    let tls = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitOne(local_id.fingerprint())),
        vec![MULTIPLEXED.to_vec()],
        true,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(tls.config);
    let relay_task = tokio::spawn(async move {
        while let Ok((stream, _)) = relay_listener.accept().await {
            let acceptor = acceptor.clone();
            let updates_rx = Arc::clone(&updates_rx);
            let slow_started_srv = Arc::clone(&slow_started_srv);
            let release_slow_srv = Arc::clone(&release_slow_srv);
            tokio::spawn(async move {
                let Ok(tls_stream) = pq_tls_accept_with_context(
                    &acceptor,
                    stream,
                    shaman_identity::SignContext::default(),
                )
                .await
                else {
                    return;
                };
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let updates_rx = Arc::clone(&updates_rx);
                    let slow_started_srv = Arc::clone(&slow_started_srv);
                    let release_slow_srv = Arc::clone(&release_slow_srv);
                    async move {
                        let path = req.uri().path();
                        if path == "/health" {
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
                                    .header(
                                        PAIRING_PROTOCOL_HEADER,
                                        PairingProtocol::CURRENT.header_value(),
                                    )
                                    .header(header::CONTENT_TYPE, "application/json")
                                    .body(
                                        Full::new(Bytes::from(body))
                                            .map_err(|never| match never {})
                                            .boxed(),
                                    )
                                    .unwrap(),
                            )
                        } else if path.ends_with("/slow") {
                            slow_started_srv.notify_one();
                            release_slow_srv.notified().await;
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header(
                                        PAIRING_PROTOCOL_HEADER,
                                        PairingProtocol::CURRENT.header_value(),
                                    )
                                    .body(
                                        Full::new(Bytes::from_static(b"relay-inflight-ok"))
                                            .map_err(|never| match never {})
                                            .boxed(),
                                    )
                                    .unwrap(),
                            )
                        } else if path == PAIRING_UPDATES_PATH {
                            let rx = updates_rx.lock().await.take();
                            let stream = futures_util::stream::unfold(rx, |mut opt| async move {
                                let rx = opt.as_mut()?;
                                let chunk = rx.recv().await?;
                                Some((Ok::<Frame<Bytes>, Infallible>(Frame::data(chunk)), opt))
                            });
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header(
                                        PAIRING_PROTOCOL_HEADER,
                                        PairingProtocol::CURRENT.header_value(),
                                    )
                                    .header(header::CONTENT_TYPE, "application/x-ndjson")
                                    .body(StreamBody::new(stream).boxed())
                                    .unwrap(),
                            )
                        } else {
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::NOT_FOUND)
                                    .header(
                                        PAIRING_PROTOCOL_HEADER,
                                        PairingProtocol::CURRENT.header_value(),
                                    )
                                    .body(
                                        Full::new(Bytes::new())
                                            .map_err(|never| match never {})
                                            .boxed(),
                                    )
                                    .unwrap(),
                            )
                        }
                    }
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    let redeemer = Arc::new(
        Redeemer::new(
            dir.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(local_id)),
            fast_timings(policy),
        )
        .unwrap(),
    );
    redeemer.reach_relays_through(Arc::new(TcpLoopbackRelay {
        address: relay_addr.clone(),
        tcp_addr: relay_tcp_addr,
    }));

    let mut stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "relay-healed".to_owned(),
                fingerprint: server_id.fingerprint().to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: server_id.fingerprint(),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays {
                tracked: true,
                listener_state: StoredListenerState::Open,
                automatic_ips: Vec::new(),
                configured_hostnames: Vec::new(),
                manual_ips: Vec::new(),
                invite_only_hostnames: Vec::new(),
                ..StoredDirectWays::default()
            },
        },
    );

    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let _ = client.begin_following();

    // 1. Start a long-running in-flight request over the relay.
    let redeemer_slow = Arc::clone(&redeemer);
    let inflight =
        tokio::spawn(async move { ask_tag(&redeemer_slow, "relay-healed", "/v1/slow").await });
    slow_started.notified().await;

    // 2. Push changed direct address over `/v1/pairing/updates` while the relay
    //    request is still in flight.
    let update = PairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![DirectIpOffer::from_socket_addr(direct_srv.addr, policy).unwrap()],
            hostnames: Vec::new(),
        },
        relays: vec![relay_addr],
        offer: None,
        grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
        discovery_secret: None,
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    let line = encode_pairing_update_line(&update).unwrap();
    updates_tx.send(line.bytes).unwrap();
    drop(updates_tx);

    let followed = redeemer
        .follow_staged_pairing_updates(&mut stored, Arc::clone(&client))
        .await;
    assert!(matches!(followed, Followed::Lost));

    let direct_way = Way::Direct(direct_srv.addr);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !client.has_standing_direct(std::slice::from_ref(&direct_way))
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        client.has_standing_direct(std::slice::from_ref(&direct_way)),
        "coalesced direct retry must install standing direct connection"
    );

    // 3. Follow-up request takes the healed direct path while the original
    //    in-flight relay request still completes intact.
    let follow_body = ask_tag(&redeemer, "relay-healed", "/v1/tag").await;
    assert_eq!(&follow_body[..], b"direct-healed");
    assert_eq!(direct_srv.tag_hits.load(Ordering::SeqCst), 1);

    release_slow.notify_one();
    let slow_body = inflight.await.unwrap();
    assert_eq!(
        &slow_body[..],
        b"relay-inflight-ok",
        "in-flight relay request must finish intact across direct upgrade"
    );

    redeemer.shutdown().await;
    direct_srv.stop();
    relay_task.abort();
}

#[tokio::test]
async fn listener_suspension_and_fresh_lan_match_reopening_with_real_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_id = fresh_identity();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let loopback_iface = real_loopback_interface();

    let manual_hits = Arc::new(AtomicUsize::new(0));
    let manual_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let manual_addr = manual_listener.local_addr().unwrap();
    let manual_hits_bg = Arc::clone(&manual_hits);
    let manual_task = tokio::spawn(async move {
        while manual_listener.accept().await.is_ok() {
            manual_hits_bg.fetch_add(1, Ordering::SeqCst);
        }
    });

    let fresh_srv = PqDirectServer::start(&server_id, local_id.fingerprint(), "reopened-lan").await;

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
                name: "suspended-lan".to_owned(),
                fingerprint: server_id.fingerprint().to_hex(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: server_id.fingerprint(),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays {
                tracked: true,
                listener_state: StoredListenerState::Closed,
                automatic_ips: Vec::new(),
                configured_hostnames: Vec::new(),
                manual_ips: vec![DirectIpOffer::from_socket_addr(manual_addr, policy).unwrap()],
                invite_only_hostnames: Vec::new(),
                ..StoredDirectWays::default()
            },
        },
    );

    let secret = DiscoverySecret::generate().unwrap();
    install_secret_via_update(
        &redeemer,
        &mut stored,
        secret.clone(),
        DirectListenerOffer::Closed,
        Vec::new(),
    )
    .await;

    let instance = DiscoveryInstance::for_announcement(
        &secret,
        &server_id.fingerprint(),
        DiscoveryNonce::from_bytes([0x55; 16]),
    )
    .encode();
    let browse_gen = redeemer.lan_discovery_cache().browse_generation();
    let ingest = redeemer.ingest_lan_discovery(&ObservedLanService {
        instance_name: instance,
        tcp_port: fresh_srv.addr.port(),
        udp_port: None,
        addresses: vec![fresh_srv.addr.ip()],
        interface: loopback_iface,
        ttl: Duration::from_secs(60),
        browse_generation: browse_gen,
    });
    assert_eq!(ingest.admitted, 1);

    let dispatch = redeemer.recover_remote_on_lan_match("suspended-lan").await;
    assert!(
        matches!(
            dispatch,
            LanRecoveryDispatch::Probed {
                mode: LanProbeMode::Suspended,
                outcome: LanSuspendedProbeOutcome::Proved { .. },
            }
        ),
        "expected bounded suspended LAN probe to prove fresh server, got {dispatch:?}"
    );
    assert_eq!(
        manual_hits.load(Ordering::SeqCst),
        0,
        "suspended manual way MUST NOT be dialled before authenticated Open update"
    );
    assert_eq!(fresh_srv.health_hits.load(Ordering::SeqCst), 1);

    let after_probe = unwrap_ok(redeemer.stored_remote("suspended-lan"));
    assert_eq!(
        after_probe.direct_ways.listener_state,
        StoredListenerState::Closed
    );
    assert!(after_probe.direct_ways.automatic_ips.is_empty());

    // Authenticated Open update reopens direct ways; follow-up request works.
    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut fence = redeemer.begin_update_stream(&stored, &client).unwrap();
    let reopen = PairingUpdate {
        direct: DirectListenerOffer::Open {
            addresses: vec![DirectIpOffer::from_socket_addr(fresh_srv.addr, policy).unwrap()],
            hostnames: Vec::new(),
        },
        relays: Vec::new(),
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
            &reopen,
            PairingProtocol::CURRENT.version,
        ),
        PairingUpdateApplyOutcome::Applied { .. }
    ));
    assert_eq!(stored.direct_ways.listener_state, StoredListenerState::Open);

    let body = ask_tag(&redeemer, "suspended-lan", "/v1/tag").await;
    assert_eq!(&body[..], b"reopened-lan");

    redeemer.shutdown().await;
    manual_task.abort();
    fresh_srv.stop();
}

#[tokio::test]
async fn overlapping_subnets_per_interface_privacy_and_stale_callback_fencing() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_id = fresh_identity();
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
                name: "dual-nic".to_owned(),
                fingerprint: server_id.fingerprint().to_hex(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: server_id.fingerprint(),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let secret = DiscoverySecret::generate().unwrap();
    install_secret_via_update(
        &redeemer,
        &mut stored,
        secret.clone(),
        DirectListenerOffer::Open {
            addresses: Vec::new(),
            hostnames: Vec::new(),
        },
        Vec::new(),
    )
    .await;

    let nic_a = DiscoveryInterface {
        index: 11,
        name: "en0".to_owned(),
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(192, 168, 1, 0), 24).unwrap()],
    };
    let nic_b = DiscoveryInterface {
        index: 12,
        name: "en1".to_owned(),
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(192, 168, 1, 0), 24).unwrap()],
    };
    let inst_a = DiscoveryInstance::for_announcement(
        &secret,
        &server_id.fingerprint(),
        DiscoveryNonce::from_bytes([0xA1; 16]),
    )
    .encode();
    let inst_b = DiscoveryInstance::for_announcement(
        &secret,
        &server_id.fingerprint(),
        DiscoveryNonce::from_bytes([0xB2; 16]),
    )
    .encode();

    assert_eq!(inst_a.len(), 53);
    assert_eq!(inst_b.len(), 53);
    assert_ne!(inst_a, inst_b);
    let pin_hex = server_id.fingerprint().to_hex();
    assert!(!inst_a.to_ascii_lowercase().contains(&pin_hex[..8]));
    assert!(!inst_a.to_ascii_lowercase().contains("dual-nic"));

    let gen0 = redeemer.lan_discovery_cache().browse_generation();
    let shared_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
    assert_eq!(
        redeemer
            .ingest_lan_discovery(&ObservedLanService {
                instance_name: inst_a.clone(),
                tcp_port: 7777,
                udp_port: None,
                addresses: vec![shared_ip],
                interface: nic_a.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            })
            .admitted,
        1
    );
    assert_eq!(
        redeemer
            .ingest_lan_discovery(&ObservedLanService {
                instance_name: inst_b,
                tcp_port: 7777,
                udp_port: None,
                addresses: vec![shared_ip],
                interface: nic_b,
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            })
            .admitted,
        1
    );
    let cands = redeemer.fresh_lan_candidates_for(&stored);
    assert_eq!(
        cands.len(),
        2,
        "identical IPs on overlapping subnets across distinct interfaces must stay isolated"
    );

    assert_eq!(redeemer.on_interface_removed(11), 1);
    let remaining = redeemer.fresh_lan_candidates_for(&stored);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].interface_index, 12);

    let (_net_gen, wake_browse_gen) = redeemer.note_system_wake();
    assert!(wake_browse_gen > gen0);
    assert!(redeemer.fresh_lan_candidates_for(&stored).is_empty());
    let stale = redeemer.ingest_lan_discovery(&ObservedLanService {
        instance_name: inst_a.clone(),
        tcp_port: 7777,
        udp_port: None,
        addresses: vec![shared_ip],
        interface: nic_a.clone(),
        ttl: Duration::from_secs(60),
        browse_generation: gen0,
    });
    assert_eq!(
        stale.rejected,
        Some(LanCandidateRejection::StaleBrowseGeneration)
    );

    let (denied_gen, _) = redeemer.set_lan_discovery_policy_enabled(false);
    let denied = redeemer.ingest_lan_discovery(&ObservedLanService {
        instance_name: inst_a,
        tcp_port: 7777,
        udp_port: None,
        addresses: vec![shared_ip],
        interface: nic_a,
        ttl: Duration::from_secs(60),
        browse_generation: denied_gen,
    });
    assert_eq!(denied.rejected, Some(LanCandidateRejection::PolicyDisabled));

    redeemer.shutdown().await;
}

#[tokio::test]
async fn offline_secret_rotation_rejects_stale_secret_and_recovers_via_authenticated_update() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_id = fresh_identity();
    let policy = DirectAddressPolicy::STANDARD;
    let lan_iface = DiscoveryInterface {
        index: 5,
        name: "eth0".to_owned(),
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()],
    };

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
                name: "rotated-srv".to_owned(),
                fingerprint: server_id.fingerprint().to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: server_id.fingerprint(),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let secret_v1 = DiscoverySecret::generate().unwrap();
    let secret_v2 = DiscoverySecret::generate().unwrap();
    install_secret_via_update(
        &redeemer,
        &mut stored,
        secret_v1.clone(),
        DirectListenerOffer::Open {
            addresses: Vec::new(),
            hostnames: Vec::new(),
        },
        vec!["https://relay.example.com".to_owned()],
    )
    .await;

    let inst_v2 = DiscoveryInstance::for_announcement(
        &secret_v2,
        &server_id.fingerprint(),
        DiscoveryNonce::from_bytes([0x77; 16]),
    )
    .encode();
    assert!(redeemer.match_discovery_instance(&inst_v2).is_empty());

    let browse_gen = redeemer.lan_discovery_cache().browse_generation();
    let unmatched = redeemer.ingest_lan_discovery(&ObservedLanService {
        instance_name: inst_v2.clone(),
        tcp_port: 7777,
        udp_port: None,
        addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 55))],
        interface: lan_iface.clone(),
        ttl: Duration::from_secs(60),
        browse_generation: browse_gen,
    });
    assert_eq!(
        unmatched.rejected,
        Some(LanCandidateRejection::UnmatchedInstance)
    );

    // Peer catches up over an authenticated working way receiving secret_v2.
    install_secret_via_update(
        &redeemer,
        &mut stored,
        secret_v2,
        DirectListenerOffer::Open {
            addresses: Vec::new(),
            hostnames: Vec::new(),
        },
        vec!["https://relay.example.com".to_owned()],
    )
    .await;

    let inst_v1 = DiscoveryInstance::for_announcement(
        &secret_v1,
        &server_id.fingerprint(),
        DiscoveryNonce::from_bytes([0x66; 16]),
    )
    .encode();
    assert!(redeemer.match_discovery_instance(&inst_v1).is_empty());
    assert_eq!(redeemer.match_discovery_instance(&inst_v2).len(), 1);

    let admitted = redeemer.ingest_lan_discovery(&ObservedLanService {
        instance_name: inst_v2,
        tcp_port: 7777,
        udp_port: None,
        addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 55))],
        interface: lan_iface,
        ttl: Duration::from_secs(60),
        browse_generation: redeemer.lan_discovery_cache().browse_generation(),
    });
    assert_eq!(admitted.admitted, 1);

    redeemer.shutdown().await;
}

#[tokio::test]
async fn wsl_preference_preserved_alongside_dynamic_direct_ways_and_hostnames() {
    let dir = tempfile::tempdir().unwrap();
    let local_id = fresh_identity();
    let server_id = fresh_identity();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;

    let direct_srv = PqDirectServer::start(&server_id, local_id.fingerprint(), "direct-tcp").await;

    let (wsl_tx, mut wsl_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let wsl_dials = Arc::new(AtomicUsize::new(0));
    let tls = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitOne(local_id.fingerprint())),
        vec![MULTIPLEXED.to_vec()],
        true,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(tls.config);
    let wsl_task = tokio::spawn(async move {
        while let Some(stream) = wsl_rx.recv().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls_stream) = pq_tls_accept_with_context(
                    &acceptor,
                    stream,
                    shaman_identity::SignContext::default(),
                )
                .await
                else {
                    return;
                };
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: Request<Incoming>| async move {
                    let path = req.uri().path();
                    if path == "/health" {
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
                                .header(
                                    PAIRING_PROTOCOL_HEADER,
                                    PairingProtocol::CURRENT.header_value(),
                                )
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(body)))
                                .unwrap(),
                        )
                    } else if path.ends_with("/tag") {
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(
                                    PAIRING_PROTOCOL_HEADER,
                                    PairingProtocol::CURRENT.header_value(),
                                )
                                .body(Full::new(Bytes::from_static(b"wsl-preferred")))
                                .unwrap(),
                        )
                    } else {
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::NOT_FOUND)
                                .header(
                                    PAIRING_PROTOCOL_HEADER,
                                    PairingProtocol::CURRENT.header_value(),
                                )
                                .body(Full::new(Bytes::new()))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(local_id)),
        fast_timings(policy),
    )
    .unwrap()
    .with_wsl_transport(Arc::new(LoopbackWslTransport {
        port: 4096,
        incoming: wsl_tx,
        dials: Arc::clone(&wsl_dials),
    }));

    seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "wsl-box".to_owned(),
                fingerprint: server_id.fingerprint().to_hex(),
                ways: vec![Way::Wsl { port: 4096 }, Way::Direct(direct_srv.addr)],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: server_id.fingerprint(),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays {
                tracked: true,
                listener_state: StoredListenerState::Open,
                automatic_ips: vec![
                    DirectIpOffer::from_socket_addr(direct_srv.addr, policy).unwrap(),
                ],
                configured_hostnames: Vec::new(),
                manual_ips: Vec::new(),
                invite_only_hostnames: Vec::new(),
                ..StoredDirectWays::default()
            },
        },
    );

    let body = ask_tag(&redeemer, "wsl-box", "/v1/tag").await;
    assert_eq!(
        &body[..],
        b"wsl-preferred",
        "WSL transport must stay preferred ahead of direct TCP ways"
    );
    assert_eq!(wsl_dials.load(Ordering::SeqCst), 1);

    redeemer.shutdown().await;
    direct_srv.stop();
    wsl_task.abort();
}

#[tokio::test]
async fn seeded_deadline_boundaries_before_at_and_after_deadlines_with_real_sockets() {
    let server_id = fresh_identity();
    let local_id = fresh_identity();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let lan_iface = DiscoveryInterface {
        index: 9,
        name: "en0".to_owned(),
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()],
    };

    // 1. Seeded LAN candidate TTL boundary check (just before, at, and after deadline).
    let base = tokio::time::Instant::now();
    for seed in 1_u64..=32 {
        let mut rng = SeededRng::new(seed);
        let ttl_ms = rng.range_u64(50, 500);
        let ttl = Duration::from_millis(ttl_ms);

        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(LanDiscoveryCache::with_ttl_bounds(
            Duration::from_millis(10),
            Duration::from_secs(60),
        ));
        let redeemer = Redeemer::new(
            dir.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(local_id.clone())),
            fast_timings(DirectAddressPolicy::STANDARD),
        )
        .unwrap()
        .with_lan_discovery_cache(Arc::clone(&cache));

        let mut stored = seed_remote(
            &redeemer,
            StoredRemote {
                remote: Remote {
                    edit_revision: Default::default(),
                    name: "ttl-host".to_owned(),
                    fingerprint: server_id.fingerprint().to_hex(),
                    ways: Vec::new(),
                    status: RemoteStatus::Available,
                    icon: None,
                    capabilities: None,
                    posture_ceiling: None,
                    identity: None,
                    network_sharing: Default::default(),
                },
                server_pin: server_id.fingerprint(),
                answered: Vec::new(),
                generation: 0,
                offer: None,
                uncommitted: false,
                direct_ways: StoredDirectWays::default(),
            },
        );
        let secret = DiscoverySecret::generate().unwrap();
        install_secret_via_update(
            &redeemer,
            &mut stored,
            secret.clone(),
            DirectListenerOffer::Open {
                addresses: Vec::new(),
                hostnames: Vec::new(),
            },
            Vec::new(),
        )
        .await;
        let inst = DiscoveryInstance::for_announcement(
            &secret,
            &server_id.fingerprint(),
            DiscoveryNonce::from_bytes([seed as u8; 16]),
        )
        .encode();
        let observed = ObservedLanService {
            instance_name: inst,
            tcp_port: 7777,
            udp_port: None,
            addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 20))],
            interface: lan_iface.clone(),
            ttl,
            browse_generation: cache.browse_generation(),
        };
        assert_eq!(
            redeemer.ingest_lan_discovery_at(&observed, base).admitted,
            1,
            "seed {seed}: admit failed"
        );
        assert_eq!(
            redeemer
                .fresh_lan_candidates_for_at(&stored, base + ttl - Duration::from_millis(1))
                .len(),
            1,
            "seed {seed}: expected candidate fresh 1 ms before TTL deadline"
        );
        assert!(
            redeemer
                .fresh_lan_candidates_for_at(&stored, base + ttl)
                .is_empty(),
            "seed {seed}: expected candidate expired at exact TTL deadline"
        );
        assert!(
            redeemer
                .fresh_lan_candidates_for_at(&stored, base + ttl + Duration::from_millis(1))
                .is_empty(),
            "seed {seed}: expected candidate expired 1 ms after TTL deadline"
        );
        redeemer.shutdown().await;
    }

    // 2. Seeded real-socket DNS deadline boundary (before vs after deadline).
    let srv = PqDirectServer::start(&server_id, local_id.fingerprint(), "dns-boundary-ok").await;
    for seed in 1_u64..=8 {
        let mut rng = SeededRng::new(seed * 17);
        let dns_timeout_ms = rng.range_u64(45, 75);

        // Case A: DNS resolves well before deadline -> succeeds.
        let dir_ok = tempfile::tempdir().unwrap();
        let fast_dns = Arc::new(ScriptedDns::new(vec![(
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            Duration::from_millis(5),
        )]));
        let redeemer_ok = Redeemer::new(
            dir_ok.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(local_id.clone())),
            fast_timings(policy),
        )
        .unwrap()
        .with_host_resolver(fast_dns)
        .with_direct_dial_limits(DirectDialLimits {
            lookup_timeout: Duration::from_millis(dns_timeout_ms),
            max_addresses_per_name: 16,
            max_concurrent_direct_attempts: 4,
            address_attempt_stagger: Duration::from_millis(5),
            direct_attempt_timeout: Duration::from_secs(2),
            ..DirectDialLimits::default()
        });
        seed_remote(
            &redeemer_ok,
            StoredRemote {
                remote: Remote {
                    edit_revision: Default::default(),
                    name: "dns-ok".to_owned(),
                    fingerprint: server_id.fingerprint().to_hex(),
                    ways: Vec::new(),
                    status: RemoteStatus::Available,
                    icon: None,
                    capabilities: None,
                    posture_ceiling: None,
                    identity: None,
                    network_sharing: Default::default(),
                },
                server_pin: server_id.fingerprint(),
                answered: Vec::new(),
                generation: 0,
                offer: None,
                uncommitted: false,
                direct_ways: StoredDirectWays {
                    tracked: true,
                    listener_state: StoredListenerState::Open,
                    automatic_ips: Vec::new(),
                    configured_hostnames: vec![host_offer("fast.example", srv.addr.port())],
                    manual_ips: Vec::new(),
                    invite_only_hostnames: Vec::new(),
                    ..StoredDirectWays::default()
                },
            },
        );
        let body = ask_tag(&redeemer_ok, "dns-ok", "/v1/tag").await;
        assert_eq!(
            &body[..],
            b"dns-boundary-ok",
            "seed {seed}: unexpected body"
        );
        redeemer_ok.shutdown().await;

        // Case B: DNS stalls past deadline -> fails boundedly without hanging.
        let dir_slow = tempfile::tempdir().unwrap();
        let slow_dns = Arc::new(ScriptedDns::new(vec![(
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            Duration::from_millis(dns_timeout_ms + 80),
        )]));
        let mut slow_timings = fast_timings(policy);
        slow_timings.handshake_timeout = Duration::from_millis(dns_timeout_ms + 40);
        let redeemer_slow = Redeemer::new(
            dir_slow.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(local_id.clone())),
            slow_timings,
        )
        .unwrap()
        .with_host_resolver(slow_dns)
        .with_direct_dial_limits(DirectDialLimits {
            lookup_timeout: Duration::from_millis(dns_timeout_ms),
            max_addresses_per_name: 16,
            max_concurrent_direct_attempts: 4,
            address_attempt_stagger: Duration::from_millis(5),
            direct_attempt_timeout: Duration::from_millis(dns_timeout_ms + 40),
            ..DirectDialLimits::default()
        });
        seed_remote(
            &redeemer_slow,
            StoredRemote {
                remote: Remote {
                    edit_revision: Default::default(),
                    name: "dns-slow".to_owned(),
                    fingerprint: server_id.fingerprint().to_hex(),
                    ways: Vec::new(),
                    status: RemoteStatus::Available,
                    icon: None,
                    capabilities: None,
                    posture_ceiling: None,
                    identity: None,
                    network_sharing: Default::default(),
                },
                server_pin: server_id.fingerprint(),
                answered: Vec::new(),
                generation: 0,
                offer: None,
                uncommitted: false,
                direct_ways: StoredDirectWays {
                    tracked: true,
                    listener_state: StoredListenerState::Open,
                    automatic_ips: Vec::new(),
                    configured_hostnames: vec![host_offer("slow.example", srv.addr.port())],
                    manual_ips: Vec::new(),
                    invite_only_hostnames: Vec::new(),
                    ..StoredDirectWays::default()
                },
            },
        );
        let req_slow = Request::builder()
            .uri("/v1/tag")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let outcome = redeemer_slow
            .ask_remote("dns-slow", req_slow, None, 1024)
            .await;
        assert!(
            outcome.is_err(),
            "seed {seed}: DNS stalling past deadline must fail boundedly"
        );
        redeemer_slow.shutdown().await;
    }

    srv.stop();
}

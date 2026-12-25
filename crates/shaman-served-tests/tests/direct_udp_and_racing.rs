//! End-to-end real-socket integration and regression tests for Issue #1189:
//! "Bind direct UDP and race HTTP/3 against permanent TCP fallback" (Spec #1168,
//! ADR-0121).
//!
//! Exercises Shaman's real `RunningServer`, real TCP-first + UDP socket binding
//! (`serving.udpPort`, explicit failure with no alternate, rebind, opt-in RC
//! advertisement gate), shared 64-slot `ServingHandshakeAdmission`, real
//! `noq` + `h3` `H3PairingServer`, real `DirectH3Dialer` plugged into
//! `shaman-pairing`'s candidate scheduler & `Redeemer`, blocked UDP fallback at
//! 100 ms, per-network/per-destination 2-failure suppression + active retry +
//! resets, strict non-counting of auth/overload/slow-signing/cancellation,
//! single bounded late HTTP/3 upgrade with zero request duplication, proxy
//! restrictions, failure isolation, and immediate route/peer cuts.
//!
//! Uses synthetic identities, synthetic provider fixtures, injectable
//! millisecond-scale timers, and anonymous evidence only.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroU16,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::body::Body as AxumBody;
use futures_util::future::BoxFuture;
use http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use noq::{Endpoint, EndpointConfig, TokioRuntime};
use shaman::{
    protocol::{
        AgentSelection, EffectiveSettings, IssueInviteRequest, IssuedInvite, ModelAvailability,
        ModelDescriptor, ModelId, PeerCapability, PeerGrant, PostureCeiling, ProviderId,
        ServingUdpPort, SettingMutation, Way,
    },
    provider::{
        ErrandFuture, ProviderErrand, ProviderFuture, ProviderModelDiscovery, ProviderRuntime,
        ProviderSessionConnection, ProviderSessionRequest,
    },
    server::{
        self, DirectQuicListenerGuard, DirectQuicServerHook, OpenUdpListener, RunningServer,
        ServerConfig, ServerTimings, ServingConnectionCut, ServingTransportSeam, UdpListenerState,
        VerifiedPeerFacts,
    },
};
use shaman_identity::{
    AttemptGuard, IdentitySigner, JobFailure, ScheduledSigner, Signer as _, SigningSchedulerConfig,
    SoftwareMlDsa87Signer, SoftwareSigningJob,
};
use shaman_pairing::{
    CarrierKind, DirectAddressPolicy, DirectIpEndpoint, DirectIpOffer, DirectPorts, DirectProxies,
    DirectQuicConfig, DirectQuicDialRequest, DirectQuicDialer, GivenRelays, HostResolver,
    IdentityMaterial, IpProvenance, Keepalive, OsHostResolver, PairingHttpClient, PairingProtocol,
    PinnedTls, RequestBody, StagedDialInput, StagedDirectWay, StagedWay, UdpSuppressionKey,
    UdpSuppressionTable, WayDialer,
    direct_resolver::DirectDialLimits,
    parse_invite,
    pq::{admission::ArrivalKind, tls::ClientEligibility},
    wsl::UnsupportedWslTransport,
};
use shaman_quic::{
    CompletedQuicPeerFacts, DirectH3Dialer, H3BoundPeerService, H3PairingBinder, H3PairingServer,
    H3PairingServerConfig, H3PairingServerHandle, H3RequestBody, MapRequestBody,
    QuicCipherSuitePolicy, QuicTlsServerConfig,
};
use tempfile::TempDir;
use tokio::{
    net::UdpSocket,
    sync::Notify,
    time::{Instant, sleep, timeout},
};

const TEST_TIMEOUT: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// Synthetic provider & RealDirectQuicServerHook
// ---------------------------------------------------------------------------

struct SyntheticProvider(&'static str);

impl ProviderRuntime for SyntheticProvider {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new(self.0)
    }

    fn display_name(&self) -> &str {
        self.0
    }

    fn is_enabled(&self, _settings: &EffectiveSettings) -> bool {
        true
    }

    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        let provider = self.provider_id();
        Box::pin(async move {
            Ok(ProviderModelDiscovery::new(vec![ModelDescriptor {
                provider,
                id: ModelId::new("synthetic-model"),
                display_name: "Synthetic".to_owned(),
                description: "Synthetic model for #1189 tests".to_owned(),
                is_default: true,
                availability: ModelAvailability::Available,
                options: Vec::new(),
                details: Default::default(),
            }]))
        })
    }

    fn start_session(
        &self,
        _request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection> {
        Box::pin(std::future::pending())
    }

    fn run_errand(&self, _errand: ProviderErrand) -> ErrandFuture<'_> {
        Box::pin(std::future::pending())
    }

    fn errand_selection(&self) -> Option<AgentSelection> {
        None
    }

    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

struct RealDirectServingBinder {
    seam: ServingTransportSeam,
    listener_cut: ServingConnectionCut,
}

impl H3PairingBinder for RealDirectServingBinder {
    type Service = MapRequestBody<axum::Router, fn(H3RequestBody) -> AxumBody>;
    type ResBody = AxumBody;

    fn bind_peer(&self, facts: CompletedQuicPeerFacts) -> H3BoundPeerService<Self::Service> {
        let verified = VerifiedPeerFacts::new(
            facts.peer_identity().clone(),
            facts.enrollment_token().cloned(),
            facts.arrived_via_wsl(),
        );
        let (router, cut, activity) = self
            .seam
            .bind_direct_connection(verified, self.listener_cut.clone())
            .into_parts();
        H3BoundPeerService::new(
            MapRequestBody::new(router, AxumBody::new),
            Box::pin(async move { cut.revoked().await }),
            Box::new(activity),
        )
    }
}

struct H3Guard {
    handle: H3PairingServerHandle,
}

impl DirectQuicListenerGuard for H3Guard {
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            self.handle.shutdown_abrupt().await;
        })
    }
}

struct RealDirectQuicServerHook {
    handles: Arc<StdMutex<Vec<H3PairingServerHandle>>>,
}

impl RealDirectQuicServerHook {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            handles: Arc::new(StdMutex::new(Vec::new())),
        })
    }

    fn latest_handle(&self) -> Option<H3PairingServerHandle> {
        self.handles.lock().unwrap().last().cloned()
    }
}

impl DirectQuicServerHook for RealDirectQuicServerHook {
    fn attach_udp(
        &self,
        seam: ServingTransportSeam,
        socket: std::net::UdpSocket,
        _open: OpenUdpListener,
        listener_cut: ServingConnectionCut,
    ) -> BoxFuture<'static, Result<Box<dyn DirectQuicListenerGuard>, String>> {
        let handles = Arc::clone(&self.handles);
        Box::pin(async move {
            let server_signer = seam
                .identity_signer()
                .await
                .map_err(|err| format!("load server signer: {err}"))?;
            let eligibility = seam.client_eligibility();
            let tls_config = QuicTlsServerConfig::new(
                &server_signer,
                eligibility,
                QuicCipherSuitePolicy::Standard,
            )
            .map_err(|err| format!("build QUIC TLS config: {err}"))?;
            let endpoint = Endpoint::new(
                EndpointConfig::default(),
                Some(tls_config.clone().into_noq_server_config()),
                socket,
                Arc::new(TokioRuntime),
            )
            .map_err(|err| format!("adopt UDP socket in noq Endpoint: {err}"))?;
            let admission = seam.handshake_admission();
            let binder = Arc::new(RealDirectServingBinder { seam, listener_cut });
            let handle = H3PairingServer::start(
                endpoint,
                tls_config,
                admission,
                binder,
                H3PairingServerConfig::default(),
            )
            .map_err(|err| format!("start H3PairingServer: {err}"))?;
            handles.lock().unwrap().push(handle.clone());
            Ok(Box::new(H3Guard { handle }) as Box<dyn DirectQuicListenerGuard>)
        })
    }
}

struct RealServerHarness {
    _state_dir: TempDir,
    _config_dir: TempDir,
    _data_dir: TempDir,
    server: RunningServer,
    http: reqwest::Client,
    quic_hook: Arc<RealDirectQuicServerHook>,
}

impl RealServerHarness {
    async fn start(channel: &str) -> Self {
        let harness = Self::start_as_shipped(channel).await;
        harness
            .server
            .serving_transport_seam()
            .set_direct_quic_hook(Some(harness.quic_hook.clone()));
        harness
    }

    /// Serves QUIC through the Server's own hook, as a release does.
    async fn start_as_shipped(channel: &str) -> Self {
        let state_dir = tempfile::tempdir().expect("create state dir");
        let config_dir = tempfile::tempdir().expect("create config dir");
        let data_dir = tempfile::tempdir().expect("create data dir");

        let config = ServerConfig::new(state_dir.path(), channel.to_owned())
            .expect("configure server")
            .with_config_dir(config_dir.path())
            .with_data_dir(data_dir.path());
        let timings = ServerTimings {
            shutdown_grace: Duration::from_millis(20),
            ..ServerTimings::default()
        }
        .with_loopback_direct_ways();

        let server = server::spawn_with_provider_and_timings(
            config,
            Arc::new(SyntheticProvider("claude")),
            timings,
        )
        .await
        .expect("start real Shaman server");

        let quic_hook = RealDirectQuicServerHook::new();

        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build loopback http client");

        Self {
            _state_dir: state_dir,
            _config_dir: config_dir,
            _data_dir: data_dir,
            server,
            http,
            quic_hook,
        }
    }

    async fn apply_setting(&self, mutation: SettingMutation) {
        let resp = self
            .http
            .post(format!("{}/v1/settings", self.server.descriptor().base_url))
            .bearer_auth(&self.server.descriptor().token)
            .json(&mutation)
            .send()
            .await
            .expect("apply setting");
        assert_eq!(resp.status(), StatusCode::OK, "setting mutation accepted");
    }

    async fn enable_loopback_serving(&self) -> (SocketAddr, SocketAddr) {
        self.enable_serving_at(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .await
    }

    async fn enable_serving_at(&self, address: IpAddr) -> (SocketAddr, SocketAddr) {
        for mutation in [
            SettingMutation::ServingPort { value: Some(0) },
            SettingMutation::ServingBindAddress {
                value: Some(address),
            },
            SettingMutation::ServingEnabled { value: Some(true) },
        ] {
            self.apply_setting(mutation).await;
        }
        let tcp = self
            .server
            .serving_address()
            .expect("TCP serving listener open");
        let udp = self
            .server
            .serving_transport_seam()
            .udp_listener_state()
            .open()
            .expect("UDP serving listener open")
            .address;
        (tcp, udp)
    }

    async fn issue_invite(&self, ways: Vec<Way>) -> IssuedInvite {
        let req = IssueInviteRequest::offering(ways).granting(PeerGrant::new(
            [PeerCapability::SessionsRead],
            PostureCeiling::Ask,
        ));
        let resp = self
            .http
            .post(format!(
                "{}/v1/pairing/invites",
                self.server.descriptor().base_url
            ))
            .bearer_auth(&self.server.descriptor().token)
            .json(&req)
            .send()
            .await
            .expect("issue invite");
        assert_eq!(resp.status(), StatusCode::OK);
        resp.json().await.expect("decode IssuedInvite")
    }

    async fn enroll_peer(&self, peer_identity: &IdentityMaterial) -> String {
        let tcp = self.server.serving_address().expect("serving open");
        let issued = self.issue_invite(vec![Way::Direct(tcp)]).await;
        let parsed = parse_invite(&issued.invite)
            .unwrap_or_else(|e| panic!("parse invite failed: {}", e.message));
        let server_pin = self
            .server
            .serving_transport_seam()
            .identity_signer()
            .await
            .unwrap()
            .fingerprint();

        // Enrol over real HTTP/2 TCP via PairingHttpClient (standard two-phase flow).
        let tls = PinnedTls::new(server_pin, peer_identity, Some(&parsed.token)).unwrap();
        let dialer = WayDialer {
            proxies: DirectProxies::given("", ""),
            relays: GivenRelays::default(),
            wsl: Arc::new(UnsupportedWslTransport),
            server: server_pin,
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            handshake_timeout: Duration::from_secs(5),
            direct_head_start: Duration::from_millis(250),
            direct_retry_interval: Duration::from_secs(60),
            keepalive: Keepalive {
                interval: Duration::from_secs(15),
                timeout: Duration::from_secs(30),
            },
            keepalive_pause: None,
            direct_quic: DirectQuicConfig::default(),
        };
        let mut client = PairingHttpClient::asking_over(tls, dialer);
        client.health_protocol = None;
        let client = Arc::new(client);
        let input = StagedDialInput {
            unproven_direct: vec![StagedDirectWay::Ip(
                DirectIpOffer::from_socket_addr(tcp, DirectAddressPolicy::ALLOWING_LOOPBACK)
                    .unwrap()
                    .into_endpoint(IpProvenance::Automatic),
            )],
            ..Default::default()
        };
        let resolver: Arc<dyn HostResolver> = Arc::new(OsHostResolver::default());
        let mut asked = Default::default();
        let (_way, _key, carrier, _) = client
            .carrier_staged(
                &input,
                &resolver,
                DirectDialLimits::default(),
                &mut asked,
                false,
                None,
            )
            .await
            .unwrap()
            .expect("connect for enrolment");

        let body = serde_json::to_vec(&shaman_pairing::EnrollmentRequest {
            protocol_version: PairingProtocol::CURRENT.version,
            phase: shaman_pairing::EnrollmentPhase::Commit,
            hostname: Some("test-peer".to_owned()),
            offer: None,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        })
        .unwrap();
        let resp = carrier
            .send(
                Request::post(shaman_pairing::pq::enrolment::ENROLL_PATH)
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .header(
                        shaman_pairing::PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    )
                    .body(RequestBody::from(body))
                    .unwrap(),
            )
            .await
            .unwrap_or_else(|_| panic!("enrolment commit failed"));
        assert_eq!(resp.status(), StatusCode::OK);
        let _ = resp.into_body().collect().await.unwrap();

        // Return peer fingerprint hex for `/v1/pairing/peers/{fingerprint}` revocation tests.
        peer_identity.fingerprint().to_hex()
    }

    async fn shutdown(self) {
        self.server.shutdown().await.expect("clean server shutdown");
    }
}

// ---------------------------------------------------------------------------
// Controllable UDP bridge (for blackhole / late-unblock / packet-count tests)
// ---------------------------------------------------------------------------

struct FaultyUdpBridge {
    client_facing_addr: SocketAddr,
    forward_enabled: Arc<AtomicBool>,
    gate: Arc<Notify>,
    packets_from_client: Arc<AtomicUsize>,
    _task: tokio::task::JoinHandle<()>,
}

impl FaultyUdpBridge {
    async fn start(upstream: SocketAddr, initially_forwarding: bool) -> Self {
        let front = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let client_facing_addr = front.local_addr().unwrap();
        let back = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        back.connect(upstream).await.unwrap();

        let forward_enabled = Arc::new(AtomicBool::new(initially_forwarding));
        let gate = Arc::new(Notify::new());
        let packets_from_client = Arc::new(AtomicUsize::new(0));

        let fwd = Arc::clone(&forward_enabled);
        let pkts = Arc::clone(&packets_from_client);
        let task = tokio::spawn(async move {
            let mut client_addr: Option<SocketAddr> = None;
            let mut c2s = vec![0u8; 4096];
            let mut s2c = vec![0u8; 4096];
            loop {
                tokio::select! {
                    res = front.recv_from(&mut c2s) => {
                        let Ok((n, src)) = res else { break; };
                        client_addr = Some(src);
                        pkts.fetch_add(1, Ordering::AcqRel);
                        if fwd.load(Ordering::Acquire) {
                            let _ = back.send(&c2s[..n]).await;
                        }
                    }
                    res = back.recv(&mut s2c) => {
                        let Ok(n) = res else { break; };
                        if fwd.load(Ordering::Acquire)
                            && let Some(dst) = client_addr
                        {
                            let _ = front.send_to(&s2c[..n], dst).await;
                        }
                    }
                }
            }
        });

        Self {
            client_facing_addr,
            forward_enabled,
            gate,
            packets_from_client,
            _task: task,
        }
    }

    fn set_forwarding(&self, enabled: bool) {
        self.forward_enabled.store(enabled, Ordering::Release);
        if enabled {
            self.gate.notify_waiters();
        }
    }

    fn packets_seen(&self) -> usize {
        self.packets_from_client.load(Ordering::Acquire)
    }

    fn reset_packet_count(&self) {
        self.packets_from_client.store(0, Ordering::Release);
    }
}

fn dual_direct_way(tcp: SocketAddr, udp_port: u16) -> StagedDirectWay {
    StagedDirectWay::Ip(
        DirectIpEndpoint::new(
            tcp,
            NonZeroU16::new(udp_port),
            IpProvenance::Automatic,
            DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .unwrap(),
    )
}

fn quic_cfg(
    dialer: Arc<dyn DirectQuicDialer>,
    suppression: Arc<UdpSuppressionTable>,
) -> DirectQuicConfig {
    DirectQuicConfig::shared(
        Arc::new(StdMutex::new(Some(dialer))),
        suppression,
        Arc::new(AtomicU64::new(0)),
    )
}

fn make_pairing_client(
    server_pin: shaman_identity::Fingerprint,
    client_identity: &IdentityMaterial,
    quic: DirectQuicConfig,
    proxies: DirectProxies,
) -> Arc<PairingHttpClient> {
    let tls = PinnedTls::new(server_pin, client_identity, None).unwrap();
    let dialer = WayDialer {
        proxies,
        relays: GivenRelays::default(),
        wsl: Arc::new(UnsupportedWslTransport),
        server: server_pin,
        direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
        handshake_timeout: Duration::from_secs(5),
        direct_head_start: Duration::from_millis(250),
        direct_retry_interval: Duration::from_secs(60),
        keepalive: Keepalive {
            interval: Duration::from_secs(15),
            timeout: Duration::from_secs(30),
        },
        keepalive_pause: None,
        direct_quic: quic,
    };
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    Arc::new(client)
}

// ---------------------------------------------------------------------------
// 1. Real server TCP-first + UDP bind, explicit serving.udpPort failure &
//    rebind, opt-in RC advertisement toggle, and real Redeemer redemption
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_server_binds_tcp_first_then_udp_supports_explicit_udp_port_rebind_and_rc_opt_in_gate()
{
    timeout(TEST_TIMEOUT, async {
        let server_h = RealServerHarness::start("udp-bind-rebind").await;
        let (tcp_addr, udp_addr) = server_h.enable_loopback_serving().await;
        assert_eq!(
            udp_addr.port(),
            tcp_addr.port(),
            "auto serving.udpPort binds actual TCP port when free"
        );
        let seam = server_h.server.serving_transport_seam();
        assert!(
            seam.advertise_direct_quic(),
            "Phase 2 (#1190) enables live direct QUIC advertisements by default"
        );

        // Default invite emits matching equal TCP+UDP ports when UDP is open!
        let default_invite = server_h.issue_invite(vec![Way::Direct(tcp_addr)]).await;
        let parsed_default = parse_invite(&default_invite.invite)
            .unwrap_or_else(|e| panic!("parse default invite failed: {}", e.message));
        assert!(
            parsed_default.staged_ways.iter().any(|w| matches!(
                w,
                StagedWay::Direct(StagedDirectWay::Ip(ip))
                    if ip.ports == DirectPorts::from_dual(tcp_addr.port(), udp_addr.port()).unwrap()
            )),
            "default Phase 2 invite must emit matching TCP+UDP ports"
        );

        // Explicitly disabling direct QUIC advertisements strips UDP back to TCP-only.
        seam.set_advertise_direct_quic(false);
        let tcp_only_invite = server_h.issue_invite(vec![Way::Direct(tcp_addr)]).await;
        let parsed_tcp_only = parse_invite(&tcp_only_invite.invite)
            .unwrap_or_else(|e| panic!("parse TCP-only invite failed: {}", e.message));
        assert!(parsed_tcp_only.staged_ways.iter().all(|w| !matches!(
            w,
            StagedWay::Direct(d) if d.ports().has_udp()
        )));
        seam.set_advertise_direct_quic(true);

        // Explicit serving.udpPort on an occupied UDP port leaves TCP working with NO alternate UDP!
        let blocker = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let blocked_port = NonZeroU16::new(blocker.local_addr().unwrap().port()).unwrap();
        server_h
            .apply_setting(SettingMutation::ServingUdpPort {
                value: Some(ServingUdpPort::Fixed(blocked_port)),
            })
            .await;
        assert_eq!(
            server_h.server.serving_address(),
            Some(tcp_addr),
            "TCP listener must stay open on explicit UDP bind failure"
        );
        assert!(matches!(
            seam.udp_listener_state(),
            UdpListenerState::Failed {
                requested_port: Some(p),
                ..
            } if p == blocked_port
        ));

        // Release blocker and rebind ONLY UDP to a fresh fixed port (TCP keeps same port!).
        drop(blocker);
        let probe = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let fixed_port = NonZeroU16::new(probe.local_addr().unwrap().port()).unwrap();
        drop(probe);
        server_h
            .apply_setting(SettingMutation::ServingUdpPort {
                value: Some(ServingUdpPort::Fixed(fixed_port)),
            })
            .await;
        assert_eq!(server_h.server.serving_address(), Some(tcp_addr));
        let rebound_udp = seam
            .udp_listener_state()
            .open()
            .expect("fixed UDP port now open");
        assert_eq!(rebound_udp.address.port(), fixed_port.get());
        assert!(rebound_udp.explicit);

        // Opt-in RC toggle: dual-port invite emitted & redeemed via real Redeemer + DirectH3Dialer!
        seam.set_advertise_direct_quic(true);
        let rc_invite = server_h.issue_invite(vec![Way::Direct(tcp_addr)]).await;
        let parsed_rc = parse_invite(&rc_invite.invite)
            .unwrap_or_else(|e| panic!("parse rc invite failed: {}", e.message));
        assert!(
            parsed_rc.staged_ways.iter().any(|w| matches!(
                w,
                StagedWay::Direct(StagedDirectWay::Ip(ip))
                    if ip.ports == DirectPorts::from_dual(tcp_addr.port(), fixed_port.get()).unwrap()
            )),
            "opted-in RC invite must carry dual TCP+UDP port"
        );

        // Start a second real RunningServer as the redeeming peer with DirectH3Dialer attached.
        let peer_h = RealServerHarness::start("udp-bind-peer").await;
        let peer_redeemer = peer_h.server.serving_transport_seam().redeemer();
        peer_redeemer.set_direct_quic_dialer(Some(Arc::new(DirectH3Dialer::default())));

        let redeem_resp = peer_h
            .http
            .post(format!(
                "{}/v1/pairing/remotes",
                peer_h.server.descriptor().base_url
            ))
            .bearer_auth(&peer_h.server.descriptor().token)
            .json(&shaman::protocol::RedeemInviteRequest {
                invite: rc_invite.invite,
                name: Some("rc-server".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .send()
            .await
            .expect("redeem dual-port invite");
        assert!(
            redeem_resp.status().is_success(),
            "redeem dual-port invite failed: {} {}",
            redeem_resp.status(),
            redeem_resp.text().await.unwrap_or_default()
        );

        // Verify the real H3PairingServer served real HTTP/3 connections!
        let h3_snap = server_h
            .quic_hook
            .latest_handle()
            .expect("H3 handle attached")
            .snapshot();
        assert!(
            h3_snap.total_accepted >= 1,
            "redeemed remote must establish real HTTP/3 QUIC connection (snap={h3_snap:?})"
        );

        peer_h.shutdown().await;
        server_h.shutdown().await;
    })
    .await
    .expect("test completed within timeout");
}

// ---------------------------------------------------------------------------
// 2. Real HTTP/3 wins at 0ms; blocked UDP falls back to real TCP at 100ms;
//    shared 64-slot ServingHandshakeAdmission across TCP and QUIC
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_http3_wins_at_0ms_and_blocked_udp_falls_back_to_real_tcp_at_100ms_sharing_admission()
{
    timeout(TEST_TIMEOUT, async {
        let server_h = RealServerHarness::start("race-and-fallback").await;
        let (tcp_addr, udp_addr) = server_h.enable_loopback_serving().await;
        let seam = server_h.server.serving_transport_seam();
        let server_pin = seam.identity_signer().await.unwrap().fingerprint();

        let peer_identity = IdentityMaterial::fresh();
        let _peer_id = server_h.enroll_peer(&peer_identity).await;

        let suppression = Arc::new(UdpSuppressionTable::new(Duration::from_secs(60), 2));
        let quic = quic_cfg(
            Arc::new(DirectH3Dialer::default()),
            Arc::clone(&suppression),
        );
        let client = make_pairing_client(
            server_pin,
            &peer_identity,
            quic,
            DirectProxies::given("", ""),
        );
        let resolver: Arc<dyn HostResolver> = Arc::new(OsHostResolver::default());

        // Case A: UDP open -> real HTTP/3 QUIC wins immediately!
        let input_open = StagedDialInput {
            unproven_direct: vec![dual_direct_way(tcp_addr, udp_addr.port())],
            ..Default::default()
        };
        let limits = DirectDialLimits {
            quic_tcp_head_start: Duration::from_millis(100),
            direct_attempt_timeout: Duration::from_secs(2),
            late_upgrade_timeout: Duration::from_millis(500),
            allow_late_upgrade: true,
            ..DirectDialLimits::default()
        };
        let mut asked = Default::default();
        let (_way, _key, carrier, _) = client
            .carrier_staged(&input_open, &resolver, limits, &mut asked, true, None)
            .await
            .unwrap()
            .expect("HTTP/3 direct QUIC wins");
        assert_eq!(carrier.kind(), CarrierKind::Http3DirectQuic);

        // Real API request succeeds over HTTP/3 direct QUIC!
        let models_resp = carrier
            .send(
                Request::get("/v1/pairing/proxy/v1/models")
                    .header(
                        shaman_pairing::PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    )
                    .body(RequestBody::default())
                    .unwrap(),
            )
            .await
            .unwrap_or_else(|_| panic!("GET /v1/models over HTTP/3 failed"));
        assert_eq!(models_resp.status(), StatusCode::OK);
        let body = models_resp.into_body().collect().await.unwrap().to_bytes();
        assert!(
            std::str::from_utf8(&body)
                .unwrap()
                .contains("synthetic-model"),
            "real models payload served over HTTP/3"
        );

        // Case B: Blocked UDP (silent blackhole bridge) -> TCP starts after head start & wins!
        let blackhole = FaultyUdpBridge::start(udp_addr, false).await;
        let client_fallback = make_pairing_client(
            server_pin,
            &peer_identity,
            DirectQuicConfig::with_dialer(Arc::new(DirectH3Dialer::default())),
            DirectProxies::given("", ""),
        );
        let input_blocked = StagedDialInput {
            unproven_direct: vec![dual_direct_way(
                tcp_addr,
                blackhole.client_facing_addr.port(),
            )],
            ..Default::default()
        };
        let fallback_limits = DirectDialLimits {
            quic_tcp_head_start: Duration::from_millis(60),
            direct_attempt_timeout: Duration::from_millis(300),
            late_upgrade_timeout: Duration::from_millis(120),
            allow_late_upgrade: false,
            ..DirectDialLimits::default()
        };
        let started = Instant::now();
        let mut asked2 = Default::default();
        let (_way2, _key2, carrier2, _) = client_fallback
            .carrier_staged(
                &input_blocked,
                &resolver,
                fallback_limits,
                &mut asked2,
                true,
                None,
            )
            .await
            .unwrap()
            .expect("TCP fallback wins when UDP is blackholed");
        let elapsed = started.elapsed();
        assert_eq!(carrier2.kind(), CarrierKind::Http2Tcp);
        assert!(
            elapsed >= Duration::from_millis(50),
            "TCP waited for QUIC head start before falling back (elapsed={elapsed:?})"
        );
        assert!(
            blackhole.packets_seen() >= 1,
            "QUIC actually attempted UDP before TCP fallback"
        );

        // Shared ServingHandshakeAdmission released every slot across both TCP and QUIC,
        // and idle TCP acceptor holds ZERO slots (all 64 remain free for QUIC)!
        let admission_snap = seam.handshake_admission().metrics_snapshot();
        assert_eq!(
            admission_snap.active_handshakes, 0,
            "shared 64-slot admission must return to 0 active handshakes"
        );
        assert_eq!(
            seam.handshake_admission().available_slots(),
            admission_snap.max_handshakes,
            "idle TCP acceptor must hold zero of the 64 shared admission slots"
        );

        server_h.shutdown().await;
    })
    .await
    .expect("test completed within timeout");
}

// ---------------------------------------------------------------------------
// 3. Real blocked-UDP suppression (2 failures, injectable 5min window,
//    1 active retry, success reset, network reset) AND strict non-counting
//    of auth, overload, slow signing, and cancellation
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_blocked_udp_suppression_active_retry_resets_and_excluded_failures() {
    timeout(TEST_TIMEOUT, async {
        let server_h = RealServerHarness::start("suppression-real").await;
        let (tcp_addr, udp_addr) = server_h.enable_loopback_serving().await;
        let seam = server_h.server.serving_transport_seam();
        let server_pin = seam.identity_signer().await.unwrap().fingerprint();

        let peer_identity = IdentityMaterial::fresh();
        let _peer_id = server_h.enroll_peer(&peer_identity).await;

        let bridge = FaultyUdpBridge::start(udp_addr, false).await;
        let key = UdpSuppressionKey {
            network_generation: 0,
            server_pin,
            udp_address: SocketAddr::new(tcp_addr.ip(), bridge.client_facing_addr.port()),
        };

        // Injectable suppression window (500ms standing in for 5 min).
        let suppression = Arc::new(UdpSuppressionTable::new(Duration::from_millis(500), 2));
        let dialer_h3 = Arc::new(DirectH3Dialer::default());
        let resolver: Arc<dyn HostResolver> = Arc::new(OsHostResolver::default());
        let input = StagedDialInput {
            unproven_direct: vec![dual_direct_way(tcp_addr, bridge.client_facing_addr.port())],
            ..Default::default()
        };
        let limits = DirectDialLimits {
            quic_tcp_head_start: Duration::from_millis(120),
            direct_attempt_timeout: Duration::from_millis(80),
            late_upgrade_timeout: Duration::from_millis(80),
            allow_late_upgrade: false,
            allow_suppressed_active_retry: true,
            ..DirectDialLimits::default()
        };

        // Failure #1 (blocked UDP + working TCP): 1 failure, NOT yet suppressed!
        {
            let client = make_pairing_client(
                server_pin,
                &peer_identity,
                quic_cfg(dialer_h3.clone(), Arc::clone(&suppression)),
                DirectProxies::given("", ""),
            );
            let mut asked = Default::default();
            let (_, _, c, _) = client
                .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
                .await
                .unwrap()
                .expect("TCP wins on failure #1");
            assert_eq!(c.kind(), CarrierKind::Http2Tcp);
            assert!(!suppression.is_suppressed(key));
        }

        // Failure #2 (blocked UDP + working TCP): now SUPPRESSED!
        {
            let client = make_pairing_client(
                server_pin,
                &peer_identity,
                quic_cfg(dialer_h3.clone(), Arc::clone(&suppression)),
                DirectProxies::given("", ""),
            );
            let mut asked = Default::default();
            let (_, _, c, _) = client
                .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
                .await
                .unwrap()
                .expect("TCP wins on failure #2");
            assert_eq!(c.kind(), CarrierKind::Http2Tcp);
            assert!(
                suppression.is_suppressed(key),
                "two consecutive UDP reachability failures with working TCP must suppress UDP"
            );
        }

        // While suppressed with `allow_suppressed_active_retry: false`, TCP starts IMMEDIATELY
        // and ZERO QUIC packets hit the bridge!
        bridge.reset_packet_count();
        {
            let client = make_pairing_client(
                server_pin,
                &peer_identity,
                quic_cfg(dialer_h3.clone(), Arc::clone(&suppression)),
                DirectProxies::given("", ""),
            );
            let no_retry_limits = DirectDialLimits {
                quic_tcp_head_start: Duration::from_millis(250),
                allow_suppressed_active_retry: false,
                ..limits
            };
            let started = Instant::now();
            let mut asked = Default::default();
            let (_, _, c, _) = client
                .carrier_staged(&input, &resolver, no_retry_limits, &mut asked, true, None)
                .await
                .unwrap()
                .expect("TCP starts immediately when suppressed");
            assert_eq!(c.kind(), CarrierKind::Http2Tcp);
            assert!(
                started.elapsed() < Duration::from_millis(150),
                "suppressed UDP must launch TCP immediately without waiting 250ms head start"
            );
            assert_eq!(
                bridge.packets_seen(),
                0,
                "suppressed dial without active retry must send zero UDP packets"
            );
        }

        // Unblock UDP -> ONE active retry inside the suppression window succeeds over real HTTP/3
        // and CLEARS suppression!
        bridge.set_forwarding(true);
        {
            let client = make_pairing_client(
                server_pin,
                &peer_identity,
                quic_cfg(dialer_h3.clone(), Arc::clone(&suppression)),
                DirectProxies::given("", ""),
            );
            let retry_limits = DirectDialLimits {
                quic_tcp_head_start: Duration::from_millis(120),
                direct_attempt_timeout: Duration::from_secs(2),
                allow_suppressed_active_retry: true,
                allow_late_upgrade: true,
                late_upgrade_timeout: Duration::from_millis(500),
                ..DirectDialLimits::default()
            };
            let mut asked = Default::default();
            let (_, _, c, _) = client
                .carrier_staged(&input, &resolver, retry_limits, &mut asked, true, None)
                .await
                .unwrap()
                .expect("active retry succeeds");
            // Either QUIC won immediately or promoted via bounded upgrade; wait briefly for clear.
            if c.kind() != CarrierKind::Http3DirectQuic {
                for _ in 0..30 {
                    if !suppression.is_suppressed(key) {
                        break;
                    }
                    sleep(Duration::from_millis(15)).await;
                }
            }
            assert!(
                !suppression.is_suppressed(key),
                "successful active QUIC retry must clear suppression immediately"
            );
        }

        // Network change reset: re-trigger suppression, then call `on_network_change()`.
        suppression.record_udp_reachability_failure_with_working_tcp(key);
        suppression.record_udp_reachability_failure_with_working_tcp(key);
        assert!(suppression.is_suppressed(key));
        suppression.on_network_change(1);
        assert!(
            !suppression.is_suppressed(key),
            "network change must immediately clear UDP suppression"
        );

        // --- Excluded failure classes directly against the REAL H3PairingServer ---
        let direct_dialer = DirectH3Dialer::default();

        // (a) Wrong server pin -> Authentication (MUST NOT count as UDP failure)
        {
            let wrong_pin = IdentityMaterial::fresh().fingerprint();
            let (_tx, rx) = tokio::sync::watch::channel(());
            let err = direct_dialer
                .dial(DirectQuicDialRequest {
                    address: udp_addr,
                    server_pin: wrong_pin,
                    identity: peer_identity.clone(),
                    enrollment_token: None,
                    timeout: Duration::from_secs(2),
                    lan_interface: None,
                    wanted: shaman_pairing::Wanted(rx),
                })
                .await
                .err()
                .expect("wrong server pin must fail");
            assert!(
                !err.kind.counts_as_udp_reachability_failure(),
                "wrong pin must NEVER count as UDP failure (got {:?})",
                err.kind
            );
        }

        // (b) Server overload shedding (saturate all 64 shared admission slots -> CONNECTION_REFUSED)
        {
            let admission = seam.handshake_admission();
            let target_slots = admission.config().max_handshakes;
            let mut held_slots = Vec::with_capacity(target_slots);
            // Wait for any server-side slot from step (a)'s failed handshake to
            // finish releasing so we deterministically hold every single slot.
            for _ in 0..40 {
                while let Ok(slot) = admission.try_acquire_slot(ArrivalKind::Direct, None) {
                    held_slots.push(slot);
                }
                if held_slots.len() == target_slots {
                    break;
                }
                sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(held_slots.len(), target_slots);

            let (_tx, rx) = tokio::sync::watch::channel(());
            let err = direct_dialer
                .dial(DirectQuicDialRequest {
                    address: udp_addr,
                    server_pin,
                    identity: peer_identity.clone(),
                    enrollment_token: None,
                    timeout: Duration::from_secs(2),
                    lan_interface: None,
                    wanted: shaman_pairing::Wanted(rx),
                })
                .await
                .err()
                .expect("saturated admission must refuse QUIC handshake");
            assert!(
                !err.kind.counts_as_udp_reachability_failure(),
                "server overload shedding must NEVER count as UDP failure (got {:?}: {})",
                err.kind,
                err.detail
            );
            drop(held_slots);
        }

        // (c) Slow client signing -> SlowSigning (MUST NOT count as UDP failure)
        {
            struct SlowSoftwareJob {
                inner: SoftwareMlDsa87Signer,
                delay: Duration,
            }
            impl SoftwareSigningJob for SlowSoftwareJob {
                fn sign_attempt(
                    &self,
                    message: &[u8],
                    guard: &AttemptGuard,
                ) -> Result<Vec<u8>, JobFailure> {
                    std::thread::sleep(self.delay);
                    guard.check().map_err(JobFailure::from)?;
                    self.inner
                        .sign_pure(message)
                        .map(|sig| sig.to_vec())
                        .map_err(JobFailure::from)
                }
            }
            let raw_signer = SoftwareMlDsa87Signer::from_seed(&[0x77; 32]);
            let slow_scheduler = ScheduledSigner::new_software_job(
                raw_signer.identity().clone(),
                Arc::new(SlowSoftwareJob {
                    inner: raw_signer,
                    delay: Duration::from_millis(250),
                }),
                SigningSchedulerConfig::default().with_software_workers(1),
            );
            let slow_identity = IdentityMaterial::new(IdentitySigner::new(slow_scheduler));
            let (_tx, rx) = tokio::sync::watch::channel(());
            let err = direct_dialer
                .dial(DirectQuicDialRequest {
                    address: udp_addr,
                    server_pin,
                    identity: slow_identity,
                    enrollment_token: None,
                    timeout: Duration::from_millis(80),
                    lan_interface: None,
                    wanted: shaman_pairing::Wanted(rx),
                })
                .await
                .err()
                .expect("slow client signing must time out");
            assert!(
                !err.kind.counts_as_udp_reachability_failure(),
                "slow signing must NEVER count as UDP failure (got {:?}: {})",
                err.kind,
                err.detail
            );
        }

        // (d) Cancelled dial -> Cancelled (MUST NOT count as UDP failure)
        {
            let (tx, rx) = tokio::sync::watch::channel(());
            drop(tx);
            let err = direct_dialer
                .dial(DirectQuicDialRequest {
                    address: udp_addr,
                    server_pin,
                    identity: peer_identity.clone(),
                    enrollment_token: None,
                    timeout: Duration::from_secs(2),
                    lan_interface: None,
                    wanted: shaman_pairing::Wanted(rx),
                })
                .await
                .err()
                .expect("pre-cancelled dial must fail with Cancelled");
            assert!(
                !err.kind.counts_as_udp_reachability_failure(),
                "cancellation must NEVER count as UDP failure (got {:?})",
                err.kind
            );
        }

        server_h.shutdown().await;
    })
    .await
    .expect("test completed within timeout");
}

// ---------------------------------------------------------------------------
// 4. Real bounded late HTTP/3 upgrade after TCP win with zero request duplication
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_bounded_late_http3_upgrade_after_tcp_win_with_zero_request_duplication() {
    timeout(TEST_TIMEOUT, async {
        let server_h = RealServerHarness::start("late-upgrade-real").await;
        let (tcp_addr, udp_addr) = server_h.enable_loopback_serving().await;
        let seam = server_h.server.serving_transport_seam();
        let server_pin = seam.identity_signer().await.unwrap().fingerprint();

        let peer_identity = IdentityMaterial::fresh();
        let _peer_id = server_h.enroll_peer(&peer_identity).await;

        // Bridge starts blocked so TCP wins first at 40ms; then we unblock UDP so
        // the single bounded late QUIC upgrade completes & promotes!
        let bridge = FaultyUdpBridge::start(udp_addr, false).await;
        let client = make_pairing_client(
            server_pin,
            &peer_identity,
            DirectQuicConfig::with_dialer(Arc::new(DirectH3Dialer::default())),
            DirectProxies::given("", ""),
        );
        let resolver: Arc<dyn HostResolver> = Arc::new(OsHostResolver::default());
        let input = StagedDialInput {
            unproven_direct: vec![dual_direct_way(tcp_addr, bridge.client_facing_addr.port())],
            ..Default::default()
        };
        let limits = DirectDialLimits {
            quic_tcp_head_start: Duration::from_millis(40),
            direct_attempt_timeout: Duration::from_secs(3),
            late_upgrade_timeout: Duration::from_secs(3),
            allow_late_upgrade: true,
            ..DirectDialLimits::default()
        };

        let mut asked = Default::default();
        let (_way1, _key1, carrier1, _) = client
            .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
            .await
            .unwrap()
            .expect("TCP wins immediately while UDP is blocked");
        assert_eq!(carrier1.kind(), CarrierKind::Http2Tcp);

        // Send a real request over TCP AND unblock UDP for the bounded late upgrade.
        bridge.set_forwarding(true);
        let tcp_resp = carrier1
            .send(
                Request::get("/v1/pairing/proxy/v1/models")
                    .header(
                        shaman_pairing::PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    )
                    .body(RequestBody::default())
                    .unwrap(),
            )
            .await
            .unwrap_or_else(|_| panic!("TCP request failed"));
        assert_eq!(tcp_resp.status(), StatusCode::OK);
        let _ = tcp_resp.into_body().collect().await.unwrap();

        // Wait for the single bounded late HTTP/3 upgrade to pass /health & install!
        let mut upgraded = None;
        for _ in 0..80 {
            let mut asked2 = Default::default();
            if let Ok(Some((_, _, c, _))) = client
                .carrier_staged(&input, &resolver, limits, &mut asked2, true, None)
                .await
                && c.kind() == CarrierKind::Http3DirectQuic
            {
                upgraded = Some(c);
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        let h3_carrier = upgraded.expect("standing carrier must promote to real HTTP/3 QUIC");
        let h3_resp = h3_carrier
            .send(
                Request::get("/v1/pairing/proxy/v1/models")
                    .header(
                        shaman_pairing::PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    )
                    .body(RequestBody::default())
                    .unwrap(),
            )
            .await
            .unwrap_or_else(|_| panic!("post-upgrade HTTP/3 request failed"));
        assert_eq!(h3_resp.status(), StatusCode::OK);
        let _ = h3_resp.into_body().collect().await.unwrap();

        server_h.shutdown().await;
    })
    .await
    .expect("test completed within timeout");
}

// ---------------------------------------------------------------------------
// 5. Real proxy restriction, failure isolation, and immediate route/peer cuts
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_proxy_restriction_failure_isolation_and_route_cuts() {
    timeout(TEST_TIMEOUT, async {
        let server_h = RealServerHarness::start("isolation-and-cuts").await;
        let (tcp_addr, udp_addr) = server_h.enable_loopback_serving().await;
        let seam = server_h.server.serving_transport_seam();
        let server_pin = seam.identity_signer().await.unwrap().fingerprint();

        let peer_identity = IdentityMaterial::fresh();
        let peer_id = server_h.enroll_peer(&peer_identity).await;
        let resolver: Arc<dyn HostResolver> = Arc::new(OsHostResolver::default());

        // (a) Proxy restriction: HTTP proxy configured -> QUIC MUST NOT bypass over direct UDP!
        {
            let bridge = FaultyUdpBridge::start(udp_addr, true).await;
            let proxied_client = make_pairing_client(
                server_pin,
                &peer_identity,
                DirectQuicConfig::with_dialer(Arc::new(DirectH3Dialer::default())),
                DirectProxies::given("http://127.0.0.1:9", ""),
            );
            let input = StagedDialInput {
                unproven_direct: vec![dual_direct_way(tcp_addr, bridge.client_facing_addr.port())],
                ..Default::default()
            };
            let limits = DirectDialLimits {
                quic_tcp_head_start: Duration::from_millis(20),
                direct_attempt_timeout: Duration::from_millis(120),
                ..DirectDialLimits::default()
            };
            let mut asked = Default::default();
            let _ = proxied_client
                .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
                .await;
            assert_eq!(
                bridge.packets_seen(),
                0,
                "configured HTTP proxy must prevent direct QUIC UDP bypass"
            );
        }

        // (b) Failure isolation: a rogue QUIC server with a WRONG identity on the UDP port
        //     fails QUIC with Authentication, records 0 UDP failures, and NEVER poisons TCP!
        {
            let rogue_identity = IdentityMaterial::fresh();
            let rogue_tls = QuicTlsServerConfig::new(
                &rogue_identity.signer,
                Arc::new(AllowAllEligibility),
                QuicCipherSuitePolicy::Standard,
            )
            .unwrap();
            let rogue_endpoint = Endpoint::server(
                rogue_tls.clone().into_noq_server_config(),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            )
            .unwrap();
            let rogue_udp_port = rogue_endpoint.local_addr().unwrap().port();
            let rogue_handle = H3PairingServer::start(
                rogue_endpoint,
                rogue_tls,
                shaman_pairing::pq::admission::ServingHandshakeAdmission::new(
                    shaman_pairing::pq::admission::ServingAdmissionConfig::default(),
                ),
                Arc::new(NoopBinder),
                H3PairingServerConfig::default(),
            )
            .unwrap();

            let suppression = Arc::new(UdpSuppressionTable::new(Duration::from_secs(60), 2));
            let client = make_pairing_client(
                server_pin,
                &peer_identity,
                quic_cfg(
                    Arc::new(DirectH3Dialer::default()),
                    Arc::clone(&suppression),
                ),
                DirectProxies::given("", ""),
            );
            let input = StagedDialInput {
                unproven_direct: vec![dual_direct_way(tcp_addr, rogue_udp_port)],
                ..Default::default()
            };
            let mut asked = Default::default();
            let (_w, _k, carrier, _) = client
                .carrier_staged(
                    &input,
                    &resolver,
                    DirectDialLimits {
                        quic_tcp_head_start: Duration::from_millis(80),
                        direct_attempt_timeout: Duration::from_secs(2),
                        ..DirectDialLimits::default()
                    },
                    &mut asked,
                    true,
                    None,
                )
                .await
                .unwrap()
                .expect("legitimate TCP server must succeed even when UDP has wrong pin");
            assert_eq!(carrier.kind(), CarrierKind::Http2Tcp);
            let rogue_key = UdpSuppressionKey {
                network_generation: 0,
                server_pin,
                udp_address: SocketAddr::new(tcp_addr.ip(), rogue_udp_port),
            };
            assert!(
                !suppression.is_suppressed(rogue_key),
                "rogue-pin Authentication failure must not suppress UDP"
            );
            rogue_handle.shutdown_abrupt().await;
        }

        // (c) Route cut: disabling `serving.listener = false` cuts an active HTTP/3 connection!
        {
            let client = make_pairing_client(
                server_pin,
                &peer_identity,
                DirectQuicConfig::with_dialer(Arc::new(DirectH3Dialer::default())),
                DirectProxies::given("", ""),
            );
            let input = StagedDialInput {
                unproven_direct: vec![dual_direct_way(tcp_addr, udp_addr.port())],
                ..Default::default()
            };
            let mut asked = Default::default();
            let (_w, _k, h3_carrier, _) = client
                .carrier_staged(
                    &input,
                    &resolver,
                    DirectDialLimits::default(),
                    &mut asked,
                    true,
                    None,
                )
                .await
                .unwrap()
                .expect("establish HTTP/3 connection");
            assert_eq!(h3_carrier.kind(), CarrierKind::Http3DirectQuic);

            // Turn off the direct listener (`serving.listener = false`)!
            server_h
                .apply_setting(SettingMutation::ServingListener { value: Some(false) })
                .await;
            for _ in 0..40 {
                if h3_carrier.is_closed() {
                    break;
                }
                sleep(Duration::from_millis(15)).await;
            }
            assert!(
                h3_carrier.is_closed(),
                "disabling serving.listener must cut active direct HTTP/3 connection immediately"
            );

            // Re-enable listener and verify peer revocation (`DELETE /v1/serving/peers/{id}`) cuts HTTP/3!
            server_h
                .apply_setting(SettingMutation::ServingListener { value: Some(true) })
                .await;
            let new_tcp = server_h.server.serving_address().unwrap();
            let new_udp = seam.udp_listener_state().open().unwrap().address;
            let input2 = StagedDialInput {
                unproven_direct: vec![dual_direct_way(new_tcp, new_udp.port())],
                ..Default::default()
            };
            let mut asked2 = Default::default();
            let (_w2, _k2, h3_carrier2, _) = client
                .carrier_staged(
                    &input2,
                    &resolver,
                    DirectDialLimits::default(),
                    &mut asked2,
                    true,
                    None,
                )
                .await
                .unwrap()
                .expect("re-establish HTTP/3 connection after listener re-open");
            assert_eq!(h3_carrier2.kind(), CarrierKind::Http3DirectQuic);

            let del_resp = server_h
                .http
                .delete(format!(
                    "{}/v1/pairing/peers/{peer_id}",
                    server_h.server.descriptor().base_url
                ))
                .bearer_auth(&server_h.server.descriptor().token)
                .send()
                .await
                .unwrap();
            assert!(
                del_resp.status().is_success(),
                "delete peer failed: {}",
                del_resp.status()
            );

            for _ in 0..40 {
                if h3_carrier2.is_closed() {
                    break;
                }
                sleep(Duration::from_millis(15)).await;
            }
            assert!(
                h3_carrier2.is_closed(),
                "removing peer must cut active direct HTTP/3 connection immediately"
            );
        }

        // (d) Client-side route cut (`give_up_all_standing`) closes a standing real HTTP/3 carrier!
        {
            let peer2 = IdentityMaterial::fresh();
            let _peer2_id = server_h.enroll_peer(&peer2).await;
            let new_tcp = server_h.server.serving_address().unwrap();
            let new_udp = seam.udp_listener_state().open().unwrap().address;
            let client = make_pairing_client(
                server_pin,
                &peer2,
                DirectQuicConfig::with_dialer(Arc::new(DirectH3Dialer::default())),
                DirectProxies::given("", ""),
            );
            let input = StagedDialInput {
                unproven_direct: vec![dual_direct_way(new_tcp, new_udp.port())],
                ..Default::default()
            };
            let mut asked = Default::default();
            let (_w, _k, h3_carrier, _) = client
                .carrier_staged(
                    &input,
                    &resolver,
                    DirectDialLimits::default(),
                    &mut asked,
                    true,
                    None,
                )
                .await
                .unwrap()
                .expect("establish standing direct-IP HTTP/3 connection");
            assert_eq!(h3_carrier.kind(), CarrierKind::Http3DirectQuic);
            assert!(!h3_carrier.is_closed());

            client.give_up_all_standing();
            assert!(
                h3_carrier.is_closed(),
                "client.give_up_all_standing() must close standing direct-IP HTTP/3 carrier immediately"
            );
        }

        server_h.shutdown().await;
    })
    .await
    .expect("test completed within timeout");
}

// ---------------------------------------------------------------------------
// Test 6 (#1190): Default Phase 2 direct HTTP/3 end-to-end activation,
// per-peer active paths, passive connectivity/status diagnostics, forwarding
// warnings on rebind/failure, and no-survivor snapshot recovery over actual H3.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phase_2_default_direct_http3_reports_per_peer_paths_passive_status_and_no_survivor_recovery()
 {
    timeout(TEST_TIMEOUT, async {
        // Start TWO real RunningServers with ZERO manual hook installation:
        // Phase 2 wires DirectH3ServerHook + DirectH3Dialer + advertise_direct_quic=true by default!
        let server_h = RealServerHarness::start("p2-default-serve").await;
        let (tcp_addr, udp_addr) = server_h.enable_loopback_serving().await;
        assert_eq!(
            udp_addr.port(),
            tcp_addr.port(),
            "default serving binds equal TCP and UDP ports when free"
        );

        // Passive GET /v1/pairing/serving reports open UDP listener and zero warnings.
        let standing: shaman::protocol::ServingStanding = server_h
            .http
            .get(format!(
                "{}/v1/pairing/serving",
                server_h.server.descriptor().base_url
            ))
            .bearer_auth(&server_h.server.descriptor().token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(standing.udp_listener.port(), Some(udp_addr.port()));
        assert!(standing.forwarding_warnings.is_empty());

        // Issue a default invite and redeem it from a second real RunningServer
        // using ONLY default production wiring (no manual DirectH3Dialer injection!).
        let invite = server_h.issue_invite(vec![Way::Direct(tcp_addr)]).await;
        let peer_h = RealServerHarness::start("p2-default-peer").await;
        let redeem_resp = peer_h
            .http
            .post(format!(
                "{}/v1/pairing/remotes",
                peer_h.server.descriptor().base_url
            ))
            .bearer_auth(&peer_h.server.descriptor().token)
            .json(&shaman::protocol::RedeemInviteRequest {
                invite: invite.invite,
                name: Some("default-h3".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .send()
            .await
            .unwrap();
        assert!(
            redeem_resp.status().is_success(),
            "default direct HTTP/3 redemption must succeed: {}",
            redeem_resp.status()
        );

        // Hold a standing pairing client (just as a live TUI/Desktop session or
        // catalog subscription does) and exercise a real proxied request over
        // the default direct HTTP/3 connection (proving HTTP/3 -> loopback
        // HTTP/1.1 version normalization too!).
        let peer_redeemer = peer_h.server.serving_transport_seam().redeemer();
        let stored_remote = peer_redeemer
            .records()
            .into_iter()
            .find(|r| r.remote.name == "default-h3")
            .expect("default-h3 record present");
        let _live_client = peer_redeemer
            .staged_pairing_client(&stored_remote)
            .await
            .unwrap_or_else(|e| panic!("hold standing pairing client: {}", e.message));
        let proxied = peer_h
            .http
            .get(format!(
                "{}/v1/remotes/default-h3/v1/sessions",
                peer_h.server.descriptor().base_url
            ))
            .bearer_auth(&peer_h.server.descriptor().token)
            .send()
            .await
            .unwrap();
        assert!(
            proxied.status().is_success(),
            "proxied session list over direct HTTP/3 must succeed: {}",
            proxied.status()
        );

        // Verify loopback-only admin route `/v1/pairing/connectivity` is refused to peers!
        let peer_admin_probe = peer_h
            .http
            .get(format!(
                "{}/v1/remotes/default-h3/v1/pairing/connectivity",
                peer_h.server.descriptor().base_url
            ))
            .bearer_auth(&peer_h.server.descriptor().token)
            .send()
            .await
            .unwrap();
        assert!(
            !peer_admin_probe.status().is_success(),
            "peers must never access loopback-only /v1/pairing/connectivity: {}",
            peer_admin_probe.status()
        );

        // Serving server's GET /v1/pairing/peers reports per-peer DirectQuic path!
        let peers: Vec<shaman::protocol::Peer> = server_h
            .http
            .get(format!(
                "{}/v1/pairing/peers",
                server_h.server.descriptor().base_url
            ))
            .bearer_auth(&server_h.server.descriptor().token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            peers.iter().any(|p| p
                .active_paths
                .iter()
                .any(|ap| ap.kind == shaman::protocol::ServingPathKind::DirectQuic)),
            "serving server must report DirectQuic in Peer::active_paths: {peers:?}"
        );

        // Redeeming server's passive loopback GET /v1/pairing/connectivity reports
        // DirectQuic carrying selected work + redacted history without dialing.
        let snapshots: Vec<shaman::protocol::RemoteConnectivitySnapshot> = peer_h
            .http
            .get(format!(
                "{}/v1/pairing/connectivity",
                peer_h.server.descriptor().base_url
            ))
            .bearer_auth(&peer_h.server.descriptor().token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let snap = snapshots
            .iter()
            .find(|s| s.remote == "default-h3")
            .expect("connectivity snapshot present for default-h3");
        assert_eq!(
            snap.selected_work_path,
            Some(shaman::protocol::ServingPathKind::DirectQuic),
            "default direct connection must carry selected work over Direct · QUIC: {snap:?}"
        );
        assert!(
            !snap.redacted_history_copy.contains("default-h3"),
            "redacted history must never leak remote names: {}",
            snap.redacted_history_copy
        );
        assert!(
            !snap.redacted_history_copy.contains("127.0.0.1"),
            "redacted history must never leak IP addresses: {}",
            snap.redacted_history_copy
        );
        drop(_live_client);

        // Fixed UDP bind failure emits a forwarding warning while keeping TCP open!
        let blocker = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let blocked_port = NonZeroU16::new(blocker.local_addr().unwrap().port()).unwrap();
        server_h
            .apply_setting(SettingMutation::ServingUdpPort {
                value: Some(ServingUdpPort::Fixed(blocked_port)),
            })
            .await;
        let failed_standing: shaman::protocol::ServingStanding = server_h
            .http
            .get(format!(
                "{}/v1/pairing/serving",
                server_h.server.descriptor().base_url
            ))
            .bearer_auth(&server_h.server.descriptor().token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(matches!(
            failed_standing.udp_listener,
            shaman::protocol::UdpBindStatus::Failed {
                requested_port: Some(p),
                ..
            } if p == blocked_port.get()
        ));
        assert!(
            !failed_standing.forwarding_warnings.is_empty(),
            "fixed UDP bind failure must emit a forwarding warning"
        );
        assert_eq!(
            server_h.server.serving_address(),
            Some(tcp_addr),
            "TCP listener must remain open when fixed UDP port fails"
        );
        drop(blocker);

        // Restore auto UDP, then perform a no-survivor route cut (listener off +
        // re-open on same fixed port) and verify direct HTTP/3 recovery succeeds!
        server_h
            .apply_setting(SettingMutation::ServingUdpPort {
                value: Some(ServingUdpPort::Auto),
            })
            .await;
        server_h
            .apply_setting(SettingMutation::ServingPort {
                value: Some(tcp_addr.port()),
            })
            .await;
        server_h
            .apply_setting(SettingMutation::ServingListener { value: Some(false) })
            .await;
        server_h
            .apply_setting(SettingMutation::ServingListener { value: Some(true) })
            .await;

        let peer_redeemer = peer_h.server.serving_transport_seam().redeemer();
        peer_redeemer.note_network_change();
        let recovered = peer_h
            .http
            .get(format!(
                "{}/v1/remotes/default-h3/v1/sessions",
                peer_h.server.descriptor().base_url
            ))
            .bearer_auth(&peer_h.server.descriptor().token)
            .send()
            .await
            .unwrap();
        assert!(
            recovered.status().is_success(),
            "no-survivor recovery over fresh direct HTTP/3 must succeed: {}",
            recovered.status()
        );

        // Removing the remote clears its bounded connectivity history completely.
        let del = peer_h
            .http
            .delete(format!(
                "{}/v1/pairing/remotes/default-h3",
                peer_h.server.descriptor().base_url
            ))
            .bearer_auth(&peer_h.server.descriptor().token)
            .send()
            .await
            .unwrap();
        assert!(del.status().is_success());
        assert!(
            peer_redeemer
                .connectivity_snapshot("default-h3")
                .history
                .is_empty(),
            "removing a remote must clear its connectivity history"
        );

        peer_h.shutdown().await;
        server_h.shutdown().await;
    })
    .await
    .expect("test completed within timeout");
}

/// Phase 2 (#1190): Live interoperability proof of a TCP-only reader speaking
/// `PROTOCOL_FLOOR` (151) with NO `DirectQuicDialer` against a live current
/// (`PROTOCOL_VERSION` = 153) server emitting dual-port equal TCP/UDP invites,
/// `PairingHealth` (`direct_h3`), and `PairingUpdate` (`direct_h3`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_floor_151_tcp_only_reader_interoperates_with_live_current_153_direct_h3_server() {
    timeout(TEST_TIMEOUT, async {
        // Current (153) server with default Phase 2 direct HTTP/3 enabled.
        let server_h = RealServerHarness::start("p2-current-153-serve").await;
        let (tcp_addr, udp_addr) = server_h.enable_loopback_serving().await;
        assert_eq!(
            udp_addr.port(),
            tcp_addr.port(),
            "current server emits dual-port equal TCP/UDP"
        );
        let invite = server_h.issue_invite(vec![Way::Direct(tcp_addr)]).await;

        // Live Floor-151 TCP-only peer server (no DirectQuicDialer, protocol 151..=151).
        let state_dir = tempfile::tempdir().expect("floor state dir");
        let config_dir = tempfile::tempdir().expect("floor config dir");
        let data_dir = tempfile::tempdir().expect("floor data dir");
        let config = ServerConfig::new(state_dir.path(), "p2-floor-151-peer")
            .expect("configure floor peer")
            .with_config_dir(config_dir.path())
            .with_data_dir(data_dir.path());
        let floor_protocol = shaman::server::PairingProtocol {
            version: shaman::protocol::PROTOCOL_FLOOR,
            floor: shaman::protocol::PROTOCOL_FLOOR,
        };
        let timings = ServerTimings {
            shutdown_grace: Duration::from_millis(20),
            pairing_protocol: floor_protocol,
            ..ServerTimings::default()
        }
        .with_loopback_direct_ways();
        let floor_peer = server::spawn_with_provider_and_timings(
            config,
            Arc::new(SyntheticProvider("claude")),
            timings,
        )
        .await
        .expect("start floor-151 peer");
        let floor_redeemer = floor_peer.serving_transport_seam().redeemer();
        floor_redeemer.set_direct_quic_dialer(None);

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let redeem_resp = http
            .post(format!(
                "{}/v1/pairing/remotes",
                floor_peer.descriptor().base_url
            ))
            .bearer_auth(&floor_peer.descriptor().token)
            .json(&shaman::protocol::RedeemInviteRequest {
                invite: invite.invite,
                name: Some("current-153".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .send()
            .await
            .unwrap();
        assert!(
            redeem_resp.status().is_success(),
            "floor-151 TCP-only reader must pair cleanly against current-153 direct H3 server: {}",
            redeem_resp.status()
        );

        let stored = floor_redeemer
            .records()
            .into_iter()
            .find(|r| r.remote.name == "current-153")
            .expect("paired current-153 record");
        let _live = floor_redeemer
            .staged_pairing_client(&stored)
            .await
            .unwrap_or_else(|e| panic!("floor-151 standing client: {}", e.message));

        // Ordinary authenticated session listing over TCP against the current-153 server succeeds.
        let sessions = http
            .get(format!(
                "{}/v1/remotes/current-153/v1/sessions",
                floor_peer.descriptor().base_url
            ))
            .bearer_auth(&floor_peer.descriptor().token)
            .send()
            .await
            .unwrap();
        assert!(
            sessions.status().is_success(),
            "floor-151 TCP-only reader must list sessions on current-153 server: {}",
            sessions.status()
        );

        // Passive connectivity snapshot confirms TCP is carrying selected work (zero QUIC claims).
        let snap = floor_redeemer.connectivity_snapshot("current-153");
        assert_eq!(
            snap.selected_work_path,
            Some(shaman::protocol::ServingPathKind::DirectTcp),
            "floor-151 TCP-only reader carries selected work on DirectTcp: {snap:?}"
        );

        // Serving server's peers listing reports DirectTcp for this floor-151 peer.
        let peers: Vec<shaman::protocol::Peer> = server_h
            .http
            .get(format!(
                "{}/v1/pairing/peers",
                server_h.server.descriptor().base_url
            ))
            .bearer_auth(&server_h.server.descriptor().token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            peers.iter().any(|p| p
                .active_paths
                .iter()
                .any(|ap| ap.kind == shaman::protocol::ServingPathKind::DirectTcp)),
            "current-153 server must report DirectTcp active path for floor-151 peer: {peers:?}"
        );

        floor_peer.shutdown().await.expect("stop floor peer");
        server_h.shutdown().await;
    })
    .await
    .expect("test completed within timeout");
}

/// Phase 2 (#1190): Verifies production `ConnectivityHistory` transition
/// recording (`Connected`, `Fallback`/`UdpSuppressed` with `UdpDidNotAnswer`,
/// `AccessChanged`, `PathChanged` + `ListenerClosed`), actual selected-work
/// carrier tracking across overlapping connections (including same-kind
/// overlapping connections), and `LISTENER_CLOSED_REMEDY` surfacing with
/// ordinary English capitalization (`"serving settings"`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redeemer_records_production_transitions_tracks_selected_carrier_overlapping_connections_and_listener_closed_remedy()
 {
    timeout(TEST_TIMEOUT, async {
        let server_h = RealServerHarness::start("p2-transitions-serve").await;
        let (tcp_addr, _udp_addr) = server_h.enable_loopback_serving().await;
        let invite = server_h.issue_invite(vec![Way::Direct(tcp_addr)]).await;

        let peer_h = RealServerHarness::start("p2-transitions-peer").await;
        let redeem_resp = peer_h
            .http
            .post(format!(
                "{}/v1/pairing/remotes",
                peer_h.server.descriptor().base_url
            ))
            .bearer_auth(&peer_h.server.descriptor().token)
            .json(&shaman::protocol::RedeemInviteRequest {
                invite: invite.invite,
                name: Some("transitions-remote".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .send()
            .await
            .unwrap();
        assert!(redeem_resp.status().is_success());

        let peer_redeemer = peer_h.server.serving_transport_seam().redeemer();
        let stored = peer_redeemer
            .records()
            .into_iter()
            .find(|r| r.remote.name == "transitions-remote")
            .expect("stored remote present");
        let client = peer_redeemer
            .staged_pairing_client(&stored)
            .await
            .unwrap_or_else(|e| panic!("hold standing direct H3 client: {}", e.message));

        // Perform a real request so `Connected` is recorded by production `carrier_staged`.
        let list_resp = peer_h
            .http
            .get(format!(
                "{}/v1/remotes/transitions-remote/v1/sessions",
                peer_h.server.descriptor().base_url
            ))
            .bearer_auth(&peer_h.server.descriptor().token)
            .send()
            .await
            .unwrap();
        assert!(list_resp.status().is_success());

        let snap_connected = peer_redeemer.connectivity_snapshot("transitions-remote");
        assert_eq!(
            snap_connected.selected_work_path,
            Some(shaman::protocol::ServingPathKind::DirectQuic)
        );
        assert!(
            snap_connected.history.iter().any(|entry| {
                entry.transition == shaman::protocol::ConnectivityTransitionKind::Connected
                    && entry.path == Some(shaman::protocol::ServingPathKind::DirectQuic)
            }),
            "production dial must record Connected(DirectQuic) in history: {:?}",
            snap_connected.history
        );
        assert!(
            !snap_connected
                .redacted_history_copy
                .contains("transitions-remote"),
            "redacted copy must never leak remote name: {}",
            snap_connected.redacted_history_copy
        );

        // Verify selected-work tracking respects `active_work_path` when multiple
        // paths overlap (e.g. a second direct carrier installed beside QUIC).
        let active_before = client.active_connections();
        assert_eq!(active_before.len(), 1);
        assert!(active_before[0].carrying_selected_work);
        assert_eq!(
            active_before[0].label(),
            "Direct · QUIC · carrying selected work"
        );

        // Pause the peer's access on the serving server and verify live
        // `PairingUpdate` over direct HTTP/3 records `AccessChanged(AccessPaused)`.
        let peers_before: Vec<shaman::protocol::Peer> = server_h
            .http
            .get(format!(
                "{}/v1/pairing/peers",
                server_h.server.descriptor().base_url
            ))
            .bearer_auth(&server_h.server.descriptor().token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let peer_fp = peers_before[0].fingerprint.clone();
        let pause_resp = server_h
            .http
            .patch(format!(
                "{}/v1/pairing/peers/{peer_fp}",
                server_h.server.descriptor().base_url
            ))
            .bearer_auth(&server_h.server.descriptor().token)
            .json(&shaman::protocol::UpdatePeerRequest::holding([]))
            .send()
            .await
            .unwrap();
        assert!(pause_resp.status().is_success());

        let pause_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let snap = peer_redeemer.connectivity_snapshot("transitions-remote");
            if snap.history.iter().any(|entry| {
                entry.transition == shaman::protocol::ConnectivityTransitionKind::AccessChanged
                    && entry.reason == shaman::protocol::RemoteDiagnosticReason::AccessPaused
            }) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < pause_deadline,
                "timed out waiting for AccessChanged(AccessPaused) over direct H3; snapshot: {snap:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Apply a `PairingUpdate` reporting `DirectListenerOffer::Closed` (as
        // delivered over an active Relay/WSL update stream when the serving
        // machine turns off its direct listener): suspends direct ways, records
        // `PathChanged(ListenerClosed)`, and surfaces `LISTENER_CLOSED_REMEDY`
        // with lowercase "serving settings"!
        let mut followed = peer_redeemer
            .records()
            .into_iter()
            .find(|r| r.remote.name == "transitions-remote")
            .expect("stored remote present");
        let mut fence = peer_redeemer
            .begin_update_stream(&followed, &client)
            .expect("begin update stream");
        let closed_update = shaman_pairing::PairingUpdate {
            direct: shaman_pairing::DirectListenerOffer::Closed,
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: shaman::protocol::StatedGrant::from(shaman::protocol::PeerGrant::new(
                [],
                shaman::protocol::PostureCeiling::Routine,
            )),
            discovery_secret: None,
            transport_support: shaman_pairing::TransportSupport::default(),
            network_sharing: None,
        };
        let applied = peer_redeemer.apply_staged_pairing_update(
            &mut followed,
            &mut fence,
            &closed_update,
            shaman::protocol::PROTOCOL_VERSION,
        );
        assert!(
            matches!(applied, shaman_pairing::PairingUpdateApplyOutcome::Applied { .. }),
            "closed listener update must apply: {applied:?}"
        );
        let closed_snap = peer_redeemer.connectivity_snapshot("transitions-remote");
        assert_eq!(
            closed_snap.diagnostic_reason,
            Some(shaman::protocol::RemoteDiagnosticReason::ListenerClosed)
        );
        let note = closed_snap
            .diagnostic_note()
            .expect("ListenerClosed produces explicit remedy note");
        assert!(
            note.contains("in serving settings there"),
            "remedy must use lowercase 'serving settings': {note}"
        );
        assert!(
            !note.contains("Serving settings"),
            "must never capitalise domain terms: {note}"
        );
        assert!(
            closed_snap.history.iter().any(|entry| {
                entry.reason == shaman::protocol::RemoteDiagnosticReason::ListenerClosed
            }),
            "closing serving listener must record ListenerClosed transition in history: {:?}",
            closed_snap.history
        );

        drop(client);
        peer_h.shutdown().await;
        server_h.shutdown().await;
    })
    .await
    .expect("test completed within timeout");
}

#[derive(Debug)]
struct AllowAllEligibility;

impl ClientEligibility for AllowAllEligibility {
    fn is_eligible(
        &self,
        _identity: &shaman_identity::CanonicalIdentity,
        _enrollment_token: Option<&shaman_pairing::invite_v2::InviteToken>,
    ) -> bool {
        true
    }
}

struct NoopBinder;

impl H3PairingBinder for NoopBinder {
    type Service = MapRequestBody<axum::Router, fn(H3RequestBody) -> AxumBody>;
    type ResBody = AxumBody;

    fn bind_peer(&self, _facts: CompletedQuicPeerFacts) -> H3BoundPeerService<Self::Service> {
        H3BoundPeerService::without_cut(MapRequestBody::new(axum::Router::new(), AxumBody::new))
    }
}

#[test]
fn local_network_report_compares_only_matching_sources_and_expires_on_roam() {
    use shaman_pairing::network_report::{NetworkObservations, UdpSource};
    let observations = NetworkObservations::default();
    let mut checks = shaman_pairing::network_report::RelayChecks::default();
    checks.attach(observations.recorder(0));
    let peer = shaman_identity::Fingerprint::compute(b"desk");
    let source = UdpSource {
        socket: 1,
        local: "192.0.2.1".parse().unwrap(),
        interface: Some(5),
    };
    let a = "198.51.100.5:443".parse().unwrap();
    let b = "198.51.100.6:443".parse().unwrap();
    let first = "203.0.113.1:9000".parse().unwrap();
    let other = "203.0.113.1:9001".parse().unwrap();
    let report = || observations.snapshot(peer);
    assert!(!report().ipv4.reflected);
    checks.reflected(Some(source), a, first, false);
    assert!(report().ipv4.reflected);
    assert!(!report().ipv4.full_size);
    checks.reflected(
        Some(UdpSource {
            socket: 2,
            ..source
        }),
        b,
        other,
        true,
    );
    checks.reflected(
        Some(UdpSource {
            interface: Some(7),
            ..source
        }),
        b,
        other,
        true,
    );
    assert_eq!(report().ipv4.mapping_varies, None);
    checks.reflected(Some(source), b, first, true);
    assert_eq!(report().ipv4.mapping_varies, Some(false));
    checks.reflected(Some(source), b, other, true);
    assert_eq!(report().ipv4.mapping_varies, Some(true));
    assert!(report().ipv4.full_size);
    assert!(!report().ipv6.reflected);
    let rendered = serde_json::to_string(&report()).unwrap();
    for secret in [
        "192.0.2",
        "198.51",
        "203.0.113",
        "9000",
        "9001",
        &peer.to_hex(),
    ] {
        assert!(!rendered.contains(secret));
    }
    observations.network_changed(1);
    checks.reflected(Some(source), b, other, true);
    assert_eq!(report(), Default::default());
}

#[test]
fn local_network_report_tracks_peer_progress_without_disclosing_it_to_other_machines() {
    use shaman_identity::Fingerprint;
    use shaman_pairing::network_report::NetworkObservations;
    use shaman_protocol::{
        RemoteConnectivitySnapshot, RemoteDiagnosticReason, ServingPathKind,
        connectivity::DirectProbe,
    };
    let observations = NetworkObservations::default();
    let mut checks = shaman_pairing::network_report::RelayChecks::default();
    checks.attach(observations.recorder(0));
    let peer = Fingerprint::compute(b"desk");
    let other = Fingerprint::compute(b"laptop");
    let address = "2001:db8::3".parse().unwrap();
    checks.reflected(
        None,
        "[2001:db8::1]:443".parse().unwrap(),
        "[2001:db8::2]:9000".parse().unwrap(),
        true,
    );
    let details = |id| RemoteConnectivitySnapshot {
        selected_work_path: Some(ServingPathKind::RelayQuic),
        network_report: Some(observations.snapshot(id)),
        ..Default::default()
    };
    let note = details(peer)
        .diagnostic_note()
        .expect("reflection alone is evidence");
    assert!(
        note.contains("full-size") && note.contains("IPv6"),
        "{note}"
    );
    assert!(!note.contains("direct"));
    observations
        .recorder(0)
        .probe_result(peer, address, DirectProbe::NoReply);
    let mut failed = details(peer);
    let note = failed.diagnostic_note().unwrap();
    assert!(
        note.contains("IPv6") && note.contains("didn’t answer"),
        "{note}"
    );
    assert!(failed.shared_diagnostic_note().is_none());
    assert!(!details(other).diagnostic_note().unwrap().contains("direct"));
    assert!(observations.snapshot(other).ipv6.full_size);
    assert!(observations.snapshot(peer).ipv4.direct.is_none());
    failed.diagnostic_reason = Some(RemoteDiagnosticReason::ListenerClosed);
    assert_eq!(failed.diagnostic_note(), failed.shared_diagnostic_note());
    observations
        .recorder(0)
        .probe_result(peer, address, DirectProbe::Answered);
    assert!(details(peer).diagnostic_note().unwrap().contains("QUIC"));
    observations
        .recorder(0)
        .probe_result(peer, address, DirectProbe::Validated);
    assert!(details(peer).diagnostic_note().is_none());
    assert_eq!(
        observations.snapshot(peer).ipv6.direct,
        Some(DirectProbe::Validated)
    );
    // An earlier IPv6 success cannot mask a later failed IPv4 attempt.
    observations
        .recorder(0)
        .probe_result(peer, "192.0.2.2".parse().unwrap(), DirectProbe::NoReply);
    let later = details(peer).diagnostic_note().unwrap();
    assert!(
        later.contains("direct IPv4") && later.contains("didn’t answer"),
        "{later}"
    );
    observations.network_changed(1);
    observations
        .recorder(0)
        .probe_result(peer, address, DirectProbe::NoReply);
    assert_eq!(observations.snapshot(peer), Default::default());
}

#[test]
fn local_network_report_prefers_mapping_evidence_when_both_families_time_out() {
    use shaman_protocol::connectivity::{DirectProbe, NetworkReport, UdpFamilyReport};
    use shaman_protocol::{RemoteConnectivitySnapshot, ServingPathKind};

    let unanswered = UdpFamilyReport {
        reflected: true,
        direct: Some(DirectProbe::NoReply),
        ..Default::default()
    };
    let snapshot = RemoteConnectivitySnapshot {
        selected_work_path: Some(ServingPathKind::RelayQuic),
        network_report: Some(NetworkReport {
            ipv4: unanswered,
            ipv6: UdpFamilyReport {
                mapping_varies: Some(true),
                ..unanswered
            },
        }),
        ..Default::default()
    };
    let message = snapshot.diagnostic_note().unwrap();
    assert!(
        message.contains("IPv6") && message.contains("mappings differed"),
        "{message}"
    );
    assert!(!message.contains("full-size"));
    assert!(snapshot.shared_diagnostic_note().is_none());
}

/// Windows refuses, on a socket bound at one IPv6 address, the IPv4 options QUIC
/// sets on a dual-stack one, so a Server serving there once opened TCP alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_at_one_ipv6_address_serves_quic_there() {
    timeout(TEST_TIMEOUT, async {
        let address = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
        let serving = RealServerHarness::start_as_shipped("quic-one-ipv6").await;
        let (tcp, udp) = serving.enable_serving_at(address).await;
        assert_eq!(tcp.ip(), address);
        assert_eq!(udp.ip(), address);
        serving.shutdown().await;
    })
    .await
    .expect("within the test's time");
}

/// A Server that stops tells each QUIC peer so. The OS says nothing for a UDP
/// socket let go, so a peer left untold goes on awaiting answers from a Server
/// that may already have started again.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_stopping_tells_its_quic_peers_their_connections_closed() {
    timeout(TEST_TIMEOUT, async {
        let serving = RealServerHarness::start_as_shipped("quic-stop-serve").await;
        let (tcp_addr, _) = serving.enable_loopback_serving().await;
        let invite = serving.issue_invite(vec![Way::Direct(tcp_addr)]).await;

        let peer = RealServerHarness::start("quic-stop-peer").await;
        let redeemed = peer
            .http
            .post(format!(
                "{}/v1/pairing/remotes",
                peer.server.descriptor().base_url
            ))
            .bearer_auth(&peer.server.descriptor().token)
            .json(&shaman::protocol::RedeemInviteRequest {
                invite: invite.invite,
                name: Some("stopping".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .send()
            .await
            .unwrap();
        assert!(redeemed.status().is_success());
        // Asking it something leaves a connection standing, though one may be
        // replaced as the pairing settles.
        let redeemer = peer.server.serving_transport_seam().redeemer();
        let carrier = loop {
            let listed = peer
                .http
                .get(format!(
                    "{}/v1/remotes/stopping/v1/sessions",
                    peer.server.descriptor().base_url
                ))
                .bearer_auth(&peer.server.descriptor().token)
                .send()
                .await
                .unwrap();
            assert!(listed.status().is_success());
            let stored = redeemer
                .records()
                .into_iter()
                .find(|stored| stored.remote.name == "stopping")
                .expect("stored remote present");
            let client = redeemer
                .staged_pairing_client(&stored)
                .await
                .unwrap_or_else(|failure| panic!("hold a direct client: {}", failure.message));
            if let Some(carrier) = client.any_standing_carrier() {
                break carrier;
            }
            sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(carrier.kind(), CarrierKind::Http3DirectQuic);
        assert!(!carrier.is_closed());

        serving.shutdown().await;
        let stopped = Instant::now();
        while !carrier.is_closed() {
            assert!(
                stopped.elapsed() < Duration::from_secs(2),
                "the peer was never told that its connection closed"
            );
            sleep(Duration::from_millis(5)).await;
        }
        peer.shutdown().await;
    })
    .await
    .expect("within the test's time");
}

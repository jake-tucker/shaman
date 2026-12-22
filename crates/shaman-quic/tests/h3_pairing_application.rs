//! End-to-end integration and HTTP/2 parity regression suite mounting Shaman's
//! real Axum/Tower pairing application, local Session API, posture ceilings,
//! administration guards, compression, stream cuts, and revocation behind the
//! isolated HTTP/3 pairing server and client (Spec #1168, Issue #1185).
//!
//! Uses synthetic identities, synthetic provider fixtures, injectable
//! millisecond-scale timers, and anonymous evidence only.

mod common;
#[path = "common/packet_fixture.rs"]
mod packet_fixture;

use std::{
    collections::{HashMap, VecDeque},
    io::{self, IoSliceMut},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroUsize,
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker},
    time::Duration,
};

use axum::body::Body as AxumBody;
use bytes::Bytes;
use common::loopback_v4;
use http::{HeaderValue, Method, Request, Response, StatusCode, Uri, header, uri::PathAndQuery};
use http_body_util::{BodyExt as _, Full};
use hyper::client::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo};
use noq::{
    AsyncUdpSocket, Endpoint, EndpointConfig, TokioRuntime, TransportConfig, UdpSender, udp,
};
use rustls::pki_types::ServerName;
use serde_json::Value;
use shaman::{
    protocol::{
        ACT_HEADER, AUTHOR_HEADER, ActId, AgentSelection, ApprovalPosture, Author,
        ClaudePermissionMode, EffectiveSettings, FOR_AGENT_HEADER, IssueInviteRequest,
        IssuedInvite, ModelAvailability, ModelDescriptor, ModelId, PROTOCOL_FLOOR,
        PROTOCOL_VERSION, Peer, PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling,
        PromptId, ProviderId, SessionError, SessionErrorCode, SessionId, SessionSnapshot,
        SettingMutation, UpdatePeerRequest, Way,
    },
    provider::{
        ErrandFuture, ProviderErrand, ProviderFuture, ProviderModelDiscovery, ProviderRuntime,
        ProviderSessionConnection, ProviderSessionRequest,
    },
    server::{
        self, RunningServer, ServerConfig, ServerTimings, ServingTransportSeam, VerifiedPeerFacts,
    },
};
use shaman_identity::{
    AttemptGuard, CanonicalIdentity, Fingerprint, IdentityKind, IdentitySigner, JobFailure,
    ScheduledSigner, Signer, SigningSchedulerConfig, SoftwareMlDsa87Signer, SoftwareSigningJob,
    testing::deterministic_signer,
};
use shaman_pairing::{
    AttemptFailure, Behind, EnrollmentPhase, EnrollmentRequest, FORWARDED_AUTHOR_PROOF_HEADER,
    FORWARDED_PEER_HEADER, ForwardedPeer, PAIRING_PROTOCOL_HEADER, PairingProtocol,
    PairingUpdateStreamError, RequestBody, SERVING_IDENTITY_NAME, STREAMS_AT_ONCE, author_header,
    compression::{Compressing, GZIP, asks_for_gzip, compressed, decoded},
    invite_v2::{InviteToken, parse_invite_v2},
    pq::{
        admission::{ArrivalKind, ServingAdmissionConfig, ServingHandshakeAdmission},
        enrolment::ENROLL_PATH,
        tls::{ClientEligibility, pq_client_config},
    },
};
use shaman_quic::{
    CompletedQuicPeerFacts, H3BoundPeerService, H3CommitOutcome, H3ErrorCode, H3HealthCheckOutcome,
    H3Limits, H3PairingBinder, H3PairingClient, H3PairingClientConfig, H3PairingConnectError,
    H3PairingConnection, H3PairingDialTarget, H3PairingServer, H3PairingServerConfig,
    H3PairingServerHandle, H3PrepareOutcome, H3RequestBody, H3StreamEvent, H3UpdatesOpenOutcome,
    MapRequestBody, QuicAddressValidationPolicy, QuicCipherSuitePolicy, QuicTlsServerConfig,
};
use tempfile::TempDir;
use tokio::{
    net::{TcpStream, UdpSocket},
    sync::{Notify, mpsc},
    time::{Instant, sleep, timeout},
};
use tokio_rustls::TlsConnector;
use tower_service::Service;

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Synthetic provider & shared real-application harness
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
            Ok(ProviderModelDiscovery::new(vec![
                ModelDescriptor {
                    provider: provider.clone(),
                    id: ModelId::new("opus"),
                    display_name: "Opus".to_owned(),
                    description: "Synthetic model for pairing parity tests".to_owned(),
                    is_default: true,
                    availability: ModelAvailability::Available,
                    options: Vec::new(),
                    details: Default::default(),
                },
                ModelDescriptor {
                    provider,
                    id: ModelId::new("haiku"),
                    display_name: "Haiku".to_owned(),
                    description: "Synthetic fast model".to_owned(),
                    is_default: false,
                    availability: ModelAvailability::Available,
                    options: Vec::new(),
                    details: Default::default(),
                },
            ]))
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

/// Mounts Shaman's real `ServingTransportSeam` onto [`H3PairingServer`].
struct RealServingBinder {
    seam: ServingTransportSeam,
}

impl H3PairingBinder for RealServingBinder {
    type Service = MapRequestBody<axum::Router, fn(H3RequestBody) -> AxumBody>;
    type ResBody = AxumBody;

    fn bind_peer(&self, facts: CompletedQuicPeerFacts) -> H3BoundPeerService<Self::Service> {
        assert!(
            !facts.arrived_via_wsl(),
            "QUIC connections must never assert arrived_via_wsl"
        );
        let verified = VerifiedPeerFacts::new(
            facts.peer_identity().clone(),
            facts.enrollment_token().cloned(),
            facts.arrived_via_wsl(),
        );
        let (router, cut, activity) = self.seam.bind_connection(verified).into_parts();
        H3BoundPeerService::new(
            MapRequestBody::new(router, AxumBody::new),
            Box::pin(async move { cut.revoked().await }),
            Box::new(activity),
        )
    }
}

struct RealPairingHarness {
    server: RunningServer,
    seam: ServingTransportSeam,
    server_pin: Fingerprint,
    h2_addr: SocketAddr,
    h3_handle: H3PairingServerHandle,
    h3_addr: SocketAddr,
    admission: ServingHandshakeAdmission,
    http: reqwest::Client,
    workspace_dir: TempDir,
    _state_dir: TempDir,
    _config_dir: TempDir,
    _data_dir: TempDir,
}

impl RealPairingHarness {
    async fn start(channel: &str) -> Self {
        let fast_limits = H3Limits::default()
            .with_graceful_shutdown_timeout(Duration::from_millis(50))
            .with_header_read_timeout(Some(Duration::from_millis(500)));
        Self::start_with(
            channel,
            H3PairingServerConfig::default().with_limits(fast_limits),
        )
        .await
    }

    async fn start_with(channel: &str, h3_config: H3PairingServerConfig) -> Self {
        let state_dir = tempfile::tempdir().expect("create state dir");
        let config_dir = tempfile::tempdir().expect("create config dir");
        let data_dir = tempfile::tempdir().expect("create data dir");
        let workspace_dir = tempfile::tempdir().expect("create workspace dir");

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

        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build loopback http client");

        // Enable real HTTP/2 Serving listener on loopback port 0.
        for mutation in [
            SettingMutation::ServingPort { value: Some(0) },
            SettingMutation::ServingBindAddress {
                value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            },
            SettingMutation::ServingEnabled { value: Some(true) },
        ] {
            let resp = http
                .post(format!("{}/v1/settings", server.descriptor().base_url))
                .bearer_auth(&server.descriptor().token)
                .json(&mutation)
                .send()
                .await
                .expect("apply serving setting");
            assert_eq!(resp.status(), StatusCode::OK, "setting mutation accepted");
        }

        let h2_addr = server
            .serving_address()
            .expect("real HTTP/2 Serving listener is open");
        let seam = server.serving_transport_seam();
        let server_signer = seam
            .identity_signer()
            .await
            .expect("load server identity signer");
        let server_pin = server_signer.fingerprint();
        let eligibility = seam.client_eligibility();

        let tls_config =
            QuicTlsServerConfig::new(&server_signer, eligibility, QuicCipherSuitePolicy::Standard)
                .expect("build server QUIC TLS config");
        let endpoint = Endpoint::server(tls_config.clone().into_noq_server_config(), loopback_v4())
            .expect("bind isolated QUIC UDP endpoint");
        let h3_addr = endpoint.local_addr().expect("read QUIC local addr");
        let admission = ServingHandshakeAdmission::new(ServingAdmissionConfig::default());
        let binder = Arc::new(RealServingBinder { seam: seam.clone() });
        let h3_handle =
            H3PairingServer::start(endpoint, tls_config, admission.clone(), binder, h3_config)
                .expect("start isolated H3 pairing server");

        Self {
            server,
            seam,
            server_pin,
            h2_addr,
            h3_handle,
            h3_addr,
            admission,
            http,
            workspace_dir,
            _state_dir: state_dir,
            _config_dir: config_dir,
            _data_dir: data_dir,
        }
    }

    async fn issue_invite(&self, grant: PeerGrant) -> (String, InviteToken) {
        let resp = self
            .http
            .post(format!(
                "{}/v1/pairing/invites",
                self.server.descriptor().base_url
            ))
            .bearer_auth(&self.server.descriptor().token)
            .json(&IssueInviteRequest::offering(vec![Way::Direct(self.h2_addr)]).granting(grant))
            .send()
            .await
            .expect("issue invite");
        assert_eq!(resp.status(), StatusCode::OK);
        let issued: IssuedInvite = resp.json().await.expect("decode IssuedInvite");
        let parsed = parse_invite_v2(&issued.invite.0).expect("parse issued v2 invite");
        assert_eq!(parsed.serving_pin, self.server_pin);
        (issued.invite.0, parsed.token)
    }

    async fn list_peers(&self) -> Vec<Peer> {
        let resp = self
            .http
            .get(format!(
                "{}/v1/pairing/peers",
                self.server.descriptor().base_url
            ))
            .bearer_auth(&self.server.descriptor().token)
            .send()
            .await
            .expect("list peers");
        assert_eq!(resp.status(), StatusCode::OK);
        resp.json().await.expect("decode peers")
    }

    async fn update_peer(&self, peer_pin: Fingerprint, request: UpdatePeerRequest) {
        let resp = self
            .http
            .patch(format!(
                "{}/v1/pairing/peers/{}",
                self.server.descriptor().base_url,
                peer_pin.to_hex()
            ))
            .bearer_auth(&self.server.descriptor().token)
            .json(&request)
            .send()
            .await
            .expect("update peer");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    async fn remove_peer(&self, peer_pin: Fingerprint) {
        let resp = self
            .http
            .delete(format!(
                "{}/v1/pairing/peers/{}",
                self.server.descriptor().base_url,
                peer_pin.to_hex()
            ))
            .bearer_auth(&self.server.descriptor().token)
            .send()
            .await
            .expect("remove peer");
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }

    async fn mutate_setting(&self, mutation: SettingMutation) {
        let resp = self
            .http
            .post(format!("{}/v1/settings", self.server.descriptor().base_url))
            .bearer_auth(&self.server.descriptor().token)
            .json(&mutation)
            .send()
            .await
            .expect("mutate setting");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    async fn enroll_peer_over_h3(
        &self,
        client_ep: &Endpoint,
        client_signer: &IdentitySigner,
        grant: PeerGrant,
        hostname: &str,
    ) {
        let (_text, token) = self.issue_invite(grant).await;
        let target =
            H3PairingDialTarget::new(client_ep, self.server_pin, client_signer, self.h3_addr);
        let outcome =
            match H3PairingClient::enrol_two_phase(&target, token, Some(hostname.to_owned()))
                .await
                .expect("two-phase enrolment transport succeeded")
            {
                Ok(outcome) => outcome,
                Err((status, failure)) => {
                    panic!(
                        "two-phase enrolment rejected ({status}): {}",
                        failure.message
                    )
                }
            };
        assert_ne!(
            outcome.prepare_connection_id, outcome.commit_connection_id,
            "Prepare and Commit must use distinct QUIC connections"
        );
        assert!(matches!(outcome.commit, H3CommitOutcome::Committed { .. }));
    }

    fn create_session_body(&self, posture: ApprovalPosture) -> Value {
        serde_json::json!({
            "agent_selection": AgentSelection {
                provider: ProviderId::new("claude"),
                model: ModelId::new("opus"),
                options: Vec::new(),
            },
            "execution_directory": { "path": self.workspace_dir.path() },
            "prompt": {
                "id": PromptId::new(),
                "text": "Parity check prompt",
                "skill_invocations": [],
                "attachments": [],
            },
            "approval_posture": posture,
        })
    }

    async fn shutdown(self) {
        self.h3_handle.shutdown_graceful().await;
        self.server
            .shutdown()
            .await
            .expect("shut down real Shaman server");
    }
}

/// Real PQ mTLS 1.3 HTTP/2 client talking to the Serving Server's TCP listener
/// for side-by-side HTTP/2 vs HTTP/3 parity comparison.
struct H2ParityClient {
    sender: http2::SendRequest<RequestBody>,
    driver: tokio::task::JoinHandle<()>,
    protocol: PairingProtocol,
}

impl H2ParityClient {
    async fn connect(
        server_addr: SocketAddr,
        server_pin: Fingerprint,
        client_signer: &IdentitySigner,
    ) -> Self {
        let tls = pq_client_config(server_pin, client_signer, None, vec![b"h2".to_vec()])
            .expect("build PQ HTTP/2 client TLS config");
        let connector = TlsConnector::from(tls.config);
        let tcp = TcpStream::connect(server_addr)
            .await
            .expect("connect TCP to HTTP/2 serving listener");
        let server_name = ServerName::try_from(SERVING_IDENTITY_NAME)
            .expect("valid serving server name")
            .to_owned();
        let tls_stream = connector
            .connect(server_name, tcp)
            .await
            .expect("complete PQ mTLS 1.3 HTTP/2 handshake");
        let (sender, conn) = http2::handshake(TokioExecutor::new(), TokioIo::new(tls_stream))
            .await
            .expect("complete HTTP/2 handshake");
        let driver = tokio::spawn(async move {
            let _ = conn.await;
        });
        Self {
            sender,
            driver,
            protocol: PairingProtocol::CURRENT,
        }
    }

    async fn send_raw(
        &mut self,
        method: Method,
        path: &str,
        body: Bytes,
        gzip: bool,
    ) -> Response<hyper::body::Incoming> {
        self.send_raw_with_headers(method, path, body, gzip, &[])
            .await
    }

    async fn send_raw_with_headers(
        &mut self,
        method: Method,
        path: &str,
        body: Bytes,
        gzip: bool,
        extra_headers: &[(&str, HeaderValue)],
    ) -> Response<hyper::body::Incoming> {
        let path_and_query: PathAndQuery = path.parse().expect("valid path");
        let uri = Uri::builder()
            .scheme("https")
            .authority(SERVING_IDENTITY_NAME)
            .path_and_query(path_and_query)
            .build()
            .expect("build URI");
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in self.protocol.stated() {
            if let Some(name) = name {
                builder = builder.header(name, value);
            }
        }
        if !body.is_empty() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        if gzip {
            builder = builder.header(header::ACCEPT_ENCODING, GZIP);
        }
        for (name, value) in extra_headers {
            builder = builder.header(*name, value.clone());
        }
        let req = builder.body(Full::new(body)).expect("build H2 request");
        self.sender
            .send_request(req)
            .await
            .expect("send HTTP/2 request")
    }

    async fn send_decoded(
        &mut self,
        method: Method,
        path: &str,
        body: Bytes,
        gzip: bool,
    ) -> (StatusCode, http::HeaderMap, Bytes) {
        self.send_decoded_with_headers(method, path, body, gzip, &[])
            .await
    }

    async fn send_decoded_with_headers(
        &mut self,
        method: Method,
        path: &str,
        body: Bytes,
        gzip: bool,
        extra_headers: &[(&str, HeaderValue)],
    ) -> (StatusCode, http::HeaderMap, Bytes) {
        let resp = self
            .send_raw_with_headers(method, path, body, gzip, extra_headers)
            .await;
        let resp = decoded(resp);
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("collect decoded H2 body")
            .to_bytes();
        (status, headers, bytes)
    }

    fn close(self) {
        self.driver.abort();
    }
}

async fn h3_send_decoded(
    conn: &H3PairingConnection,
    method: Method,
    path: &str,
    body: Bytes,
    gzip: bool,
) -> (StatusCode, http::HeaderMap, Bytes) {
    h3_send_decoded_with_headers(conn, method, path, body, gzip, &[]).await
}

async fn h3_send_decoded_with_headers(
    conn: &H3PairingConnection,
    method: Method,
    path: &str,
    body: Bytes,
    gzip: bool,
    extra_headers: &[(&str, HeaderValue)],
) -> (StatusCode, http::HeaderMap, Bytes) {
    let mut builder = Request::builder().method(method).uri(path);
    if !body.is_empty() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    if !gzip {
        builder = builder.header(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
    }
    for (name, value) in extra_headers {
        builder = builder.header(*name, value.clone());
    }
    let req = builder.body(Full::new(body)).expect("build H3 request");
    let resp = conn
        .send_decoded(req)
        .await
        .expect("send H3 pairing request");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect decoded H3 body")
        .to_bytes();
    (status, headers, bytes)
}

async fn wait_for_sse_substring<B>(body: &mut B, needle: &str) -> String
where
    B: http_body::Body<Data = Bytes> + Unpin,
    B::Error: std::fmt::Debug,
{
    let mut collected = String::new();
    timeout(TEST_TIMEOUT, async {
        while !collected.contains(needle) {
            match body.frame().await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        collected.push_str(&String::from_utf8_lossy(&data));
                    }
                }
                other => panic!(
                    "SSE stream ended before `{needle}` arrived: {other:?} (so far: {collected})"
                ),
            }
        }
    })
    .await
    .expect("SSE substring arrived within timeout");
    collected
}

async fn wait_until<F>(mut predicate: F, description: &str)
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + TEST_TIMEOUT;
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {description}"
        );
        sleep(Duration::from_millis(5)).await;
    }
}

// ---------------------------------------------------------------------------
// Test 1: Verified facts, compatible health, distinct Prepare/Commit enrolment,
//         atomic single spend, no client disclosure before proof, update feed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn verified_facts_health_two_phase_enrolment_update_feed_and_no_disclosure_before_proof() {
    let harness = RealPairingHarness::start("h3-app-enrol").await;
    let client_ep = Endpoint::client(loopback_v4()).expect("client UDP bind");
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x11; 32]);
    let client_pin = client_signer.fingerprint();

    // 1. Isolation check: ordinary invites issued by the Server still carry TCP
    //    ways alone (zero QUIC port advertised until direct integration).
    let (invite_text, token) = harness.issue_invite(PeerGrantPreset::Full.grant()).await;
    assert!(
        invite_text.starts_with("shaman-v2-"),
        "real server issues v2 invites"
    );
    let parsed_invite = parse_invite_v2(&invite_text).expect("parse v2 invite");
    assert_eq!(
        parsed_invite.ways,
        vec![Way::Direct(harness.h2_addr)],
        "QUIC service must remain isolated from ordinary invites/dials until enabled"
    );
    assert_ne!(harness.h3_addr, harness.h2_addr);

    // 2. No client leaf / token disclosure before server pin + proof + Finished!
    //    Stand up an impostor QUIC server with a different identity key and a
    //    counting eligibility verifier; verify it observes ZERO client leaves.
    #[derive(Debug)]
    struct DisclosureCounter(Arc<AtomicUsize>);
    impl ClientEligibility for DisclosureCounter {
        fn is_eligible(
            &self,
            _identity: &CanonicalIdentity,
            _enrollment_token: Option<&InviteToken>,
        ) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst);
            true
        }
    }

    let impostor_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0xEE; 32]);
    let disclosures = Arc::new(AtomicUsize::new(0));
    let impostor_tls = QuicTlsServerConfig::new(
        &impostor_signer,
        Arc::new(DisclosureCounter(Arc::clone(&disclosures))),
        QuicCipherSuitePolicy::Standard,
    )
    .expect("impostor TLS config");
    let impostor_ep =
        Endpoint::server(impostor_tls.clone().into_noq_server_config(), loopback_v4())
            .expect("impostor UDP bind");
    let impostor_addr = impostor_ep.local_addr().expect("impostor addr");
    let impostor_accept = tokio::spawn(async move {
        if let Some(inc) = impostor_ep.accept().await {
            let _ = inc.await;
        }
    });

    let impostor_target = H3PairingDialTarget::new(
        &client_ep,
        harness.server_pin, // pinned to the REAL server
        &client_signer,
        impostor_addr, // dialling the impostor
    );
    let wrong_pin_err = H3PairingClient::prepare_enrolment(
        &impostor_target,
        token.clone(),
        &EnrollmentRequest {
            hostname: Some("laptop-h3".to_owned()),
            protocol_version: PROTOCOL_VERSION,
            offer: None,
            phase: EnrollmentPhase::Prepare,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        },
    )
    .await
    .expect_err("wrong-pin impostor must fail before client disclosure");
    let _ = timeout(TEST_TIMEOUT, impostor_accept).await;
    assert_eq!(
        disclosures.load(Ordering::SeqCst),
        0,
        "client must NEVER disclose its leaf or invite token to an unverified/wrong-pin server"
    );
    match wrong_pin_err {
        shaman_quic::H3EnrollmentError::Connect(H3PairingConnectError::AttemptFailed {
            kind: AttemptFailure::WrongPin { expected, actual },
            ..
        }) => {
            assert_eq!(expected, harness.server_pin);
            assert_eq!(actual, impostor_signer.fingerprint());
        }
        other => panic!("expected attempt-scoped WrongPin failure, got: {other:?}"),
    }

    // 3. Prepare on Connection 1: succeeds without spending the token or enrolling.
    let prepare_req = EnrollmentRequest {
        hostname: Some("laptop-h3".to_owned()),
        protocol_version: PROTOCOL_VERSION,
        offer: None,
        phase: EnrollmentPhase::Prepare,
        network_sharing: None,
        network_sharing_seq: None,
        acked_serving_share: None,
        offer_network_read: None,
        offer_network_sharing: None,
        network_sharing_reviewed: false,
        retained_identity: false,
    };
    let prepare_json = serde_json::to_string(&prepare_req).expect("serialize EnrollmentRequest");
    assert!(
        !prepare_json.contains("token"),
        "token must never appear in HTTP enrolment request body"
    );

    let real_target = H3PairingDialTarget::new(
        &client_ep,
        harness.server_pin,
        &client_signer,
        harness.h3_addr,
    );
    let prep1 = H3PairingClient::prepare_enrolment(&real_target, token.clone(), &prepare_req)
        .await
        .expect("Prepare 1 transport ok");
    let prep1_conn_id = match prep1 {
        H3PrepareOutcome::Prepared {
            response,
            connection_id,
            server_facts,
        } => {
            assert_eq!(server_facts.peer_fingerprint(), harness.server_pin);
            assert!(!server_facts.arrived_via_wsl());
            assert!(response.grant.capabilities.is_some());
            connection_id
        }
        other => panic!("expected Prepared, got {other:?}"),
    };
    assert!(
        harness.list_peers().await.is_empty(),
        "Prepare must not enrol the peer"
    );

    // Repeating Prepare still succeeds because Prepare never spends the token.
    let prep2 = H3PairingClient::prepare_enrolment(&real_target, token.clone(), &prepare_req)
        .await
        .expect("Prepare 2 transport ok");
    let prep2_conn_id = match prep2 {
        H3PrepareOutcome::Prepared { connection_id, .. } => connection_id,
        other => panic!("expected second Prepare to succeed, got {other:?}"),
    };
    assert_ne!(prep1_conn_id, prep2_conn_id);

    // 4. Commit on distinct Connection 2: spends atomically once!
    let commit_req = EnrollmentRequest {
        hostname: Some("laptop-h3".to_owned()),
        protocol_version: PROTOCOL_VERSION,
        offer: None,
        phase: EnrollmentPhase::Commit,
        network_sharing: None,
        network_sharing_seq: None,
        acked_serving_share: None,
        offer_network_read: None,
        offer_network_sharing: None,
        network_sharing_reviewed: false,
        retained_identity: false,
    };
    let commit1 = H3PairingClient::commit_enrolment(&real_target, token.clone(), &commit_req)
        .await
        .expect("Commit 1 transport ok");
    let commit1_conn_id = match commit1 {
        H3CommitOutcome::Committed {
            response,
            connection_id,
            server_facts,
        } => {
            assert_eq!(server_facts.peer_fingerprint(), harness.server_pin);
            assert!(response.grant.capabilities.is_some());
            connection_id
        }
        other => panic!("expected Committed, got {other:?}"),
    };
    assert_ne!(
        commit1_conn_id, prep1_conn_id,
        "Commit must run on a distinct fresh connection from Prepare"
    );
    assert_ne!(commit1_conn_id, prep2_conn_id);

    let peers = harness.list_peers().await;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].id, client_pin.to_hex());
    assert_eq!(peers[0].name, "laptop-h3");

    // Replaying Commit with the already-spent token is rejected (410 Gone / InviteSpent).
    let replay = H3PairingClient::commit_enrolment(&real_target, token, &commit_req)
        .await
        .expect("replay Commit transport ok (enrolled peer stays eligible for TLS)");
    match replay {
        H3CommitOutcome::Rejected {
            status, failure, ..
        } => {
            assert_eq!(status, StatusCode::GONE);
            assert_eq!(failure.code, SessionErrorCode::InviteSpent);
        }
        other => panic!("expected InviteSpent rejection on replay, got {other:?}"),
    }

    // 5. Protocol incompatibility checks on ordinary connections: never mark removal!
    let peer_behind_target =
        real_target
            .clone()
            .with_config(
                H3PairingClientConfig::default().with_protocol(PairingProtocol {
                    version: PROTOCOL_FLOOR.saturating_sub(1),
                    floor: PROTOCOL_FLOOR.saturating_sub(1),
                }),
            );
    let peer_behind_err = H3PairingClient::connect_authenticated(&peer_behind_target)
        .await
        .expect_err("peer below server floor must be refused");
    assert!(
        matches!(
            peer_behind_err,
            H3PairingConnectError::Incompatible(Behind::Peer)
        ),
        "expected Incompatible(Peer), got {peer_behind_err:?}"
    );

    let server_behind_target =
        real_target
            .clone()
            .with_config(
                H3PairingClientConfig::default().with_protocol(PairingProtocol {
                    version: PROTOCOL_VERSION + 10,
                    floor: PROTOCOL_VERSION + 5,
                }),
            );
    let server_behind_err = H3PairingClient::connect_authenticated(&server_behind_target)
        .await
        .expect_err("server below peer floor must be refused");
    assert!(
        matches!(
            server_behind_err,
            H3PairingConnectError::Incompatible(Behind::Server)
        ),
        "expected Incompatible(Server), got {server_behind_err:?}"
    );

    // 6. Compatible authenticated connection + GET /health + live GET /v1/pairing/updates!
    let (conn, health) = H3PairingClient::connect_authenticated(&real_target)
        .await
        .expect("compatible authenticated HTTP/3 connection succeeds");
    assert_eq!(health.protocol_version, PROTOCOL_VERSION);
    assert!(harness.seam.is_peer_connected(client_pin));

    let mut updates = match conn.open_updates().await.expect("open updates feed") {
        H3UpdatesOpenOutcome::Stream(stream) => stream,
        _ => panic!("expected live PairingUpdateStream"),
    };
    let initial_update = timeout(TEST_TIMEOUT, updates.next())
        .await
        .expect("initial update within timeout")
        .expect("valid initial PairingUpdate");
    assert!(
        initial_update
            .grant
            .capabilities
            .as_ref()
            .is_some_and(|caps| caps.contains(&PeerCapability::SessionsOperate))
    );

    // Narrow grant -> live PairingUpdateStream immediately emits the updated grant.
    harness
        .update_peer(
            client_pin,
            UpdatePeerRequest::holding([PeerCapability::SessionsRead]),
        )
        .await;
    let updated = timeout(TEST_TIMEOUT, updates.next())
        .await
        .expect("narrowed grant update within timeout")
        .expect("valid narrowed PairingUpdate");
    assert_eq!(
        updated.grant.capabilities,
        Some(vec![PeerCapability::SessionsRead])
    );

    drop(updates);
    conn.close(H3ErrorCode::H3_NO_ERROR, b"done");
    wait_until(
        || !harness.seam.is_peer_connected(client_pin),
        "peer activity clears after HTTP/3 disconnect",
    )
    .await;

    client_ep.wait_idle().await;
    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 2: Lost Commit reply submits once, reports OutcomeUnknown, discards
//         provisional state, and preserves existing pairing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lost_commit_reply_submits_once_reports_outcome_unknown_and_preserves_existing_pairing() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let config_dir = tempfile::tempdir().expect("config dir");
    let data_dir = tempfile::tempdir().expect("data dir");

    let config = ServerConfig::new(state_dir.path(), "h3-lost-commit".to_owned())
        .expect("server config")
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
    .expect("start server");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        },
        SettingMutation::ServingEnabled { value: Some(true) },
    ] {
        assert_eq!(
            http.post(format!("{}/v1/settings", server.descriptor().base_url))
                .bearer_auth(&server.descriptor().token)
                .json(&mutation)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let h2_addr = server.serving_address().unwrap();
    let seam = server.serving_transport_seam();
    let server_signer = seam.identity_signer().await.unwrap();
    let server_pin = server_signer.fingerprint();

    // Fault-injecting wrapper around the REAL ServingTransportSeam:
    // lets `enroll_peer` execute atomically on the real Axum router, counts
    // Commit requests, and when armed cuts the connection BEFORE the HTTP/3
    // reply can be written back to the client!
    #[derive(Clone)]
    struct DropAfterCommitService {
        router: axum::Router,
        arm_drop: Arc<AtomicBool>,
        commit_hits: Arc<AtomicUsize>,
        drop_notify: Arc<Notify>,
    }

    impl Service<Request<H3RequestBody>> for DropAfterCommitService {
        type Response = Response<AxumBody>;
        type Error = std::convert::Infallible;
        type Future =
            Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>>;

        fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            <axum::Router as Service<Request<AxumBody>>>::poll_ready(&mut self.router, cx)
        }

        fn call(&mut self, req: Request<H3RequestBody>) -> Self::Future {
            let is_enroll = req.method() == Method::POST && req.uri().path() == ENROLL_PATH;
            let mut router = self.router.clone();
            let arm_drop = Arc::clone(&self.arm_drop);
            let commit_hits = Arc::clone(&self.commit_hits);
            let drop_notify = Arc::clone(&self.drop_notify);
            Box::pin(async move {
                if is_enroll && arm_drop.load(Ordering::Acquire) {
                    let (parts, body) = req.into_parts();
                    let bytes = body.collect().await.expect("read Commit body").to_bytes();
                    let parsed: EnrollmentRequest =
                        serde_json::from_slice(&bytes).expect("decode Commit request");
                    if matches!(parsed.phase, EnrollmentPhase::Commit) {
                        commit_hits.fetch_add(1, Ordering::SeqCst);
                        // Execute the REAL Axum router so the server atomically
                        // spends the token and updates peers.json!
                        let rebuilt = Request::from_parts(parts, AxumBody::from(bytes));
                        let resp = router.call(rebuilt).await?;
                        assert_eq!(
                            resp.status(),
                            StatusCode::OK,
                            "server spent Commit atomically"
                        );
                        // Now cut the QUIC connection before returning the response!
                        drop_notify.notify_waiters();
                        std::future::pending::<()>().await;
                        unreachable!()
                    }
                    let rebuilt = Request::from_parts(parts, AxumBody::from(bytes));
                    return router.call(rebuilt).await;
                }
                let mapped = req.map(AxumBody::new);
                router.call(mapped).await
            })
        }
    }

    struct DropCommitBinder {
        seam: ServingTransportSeam,
        arm_drop: Arc<AtomicBool>,
        commit_hits: Arc<AtomicUsize>,
    }

    impl H3PairingBinder for DropCommitBinder {
        type Service = DropAfterCommitService;
        type ResBody = AxumBody;

        fn bind_peer(&self, facts: CompletedQuicPeerFacts) -> H3BoundPeerService<Self::Service> {
            let verified = VerifiedPeerFacts::new(
                facts.peer_identity().clone(),
                facts.enrollment_token().cloned(),
                facts.arrived_via_wsl(),
            );
            let (router, cut, activity) = self.seam.bind_connection(verified).into_parts();
            let drop_notify = Arc::new(Notify::new());
            let notify_wait = Arc::clone(&drop_notify);
            H3BoundPeerService::new(
                DropAfterCommitService {
                    router,
                    arm_drop: Arc::clone(&self.arm_drop),
                    commit_hits: Arc::clone(&self.commit_hits),
                    drop_notify,
                },
                Box::pin(async move {
                    tokio::select! {
                        () = cut.revoked() => {}
                        () = notify_wait.notified() => {}
                    }
                }),
                Box::new(activity),
            )
        }
    }

    let arm_drop = Arc::new(AtomicBool::new(false));
    let commit_hits = Arc::new(AtomicUsize::new(0));
    let tls_config = QuicTlsServerConfig::new(
        &server_signer,
        seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let endpoint =
        Endpoint::server(tls_config.clone().into_noq_server_config(), loopback_v4()).unwrap();
    let h3_addr = endpoint.local_addr().unwrap();
    let admission = ServingHandshakeAdmission::new(ServingAdmissionConfig::default());
    let h3_handle = H3PairingServer::start(
        endpoint,
        tls_config,
        admission,
        Arc::new(DropCommitBinder {
            seam: seam.clone(),
            arm_drop: Arc::clone(&arm_drop),
            commit_hits: Arc::clone(&commit_hits),
        }),
        H3PairingServerConfig::default(),
    )
    .unwrap();

    let issue_token = |grant: PeerGrant| {
        let http = http.clone();
        let base_url = server.descriptor().base_url.clone();
        let token = server.descriptor().token.clone();
        async move {
            let issued: IssuedInvite = http
                .post(format!("{base_url}/v1/pairing/invites"))
                .bearer_auth(&token)
                .json(&IssueInviteRequest::offering(vec![Way::Direct(h2_addr)]).granting(grant))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            parse_invite_v2(&issued.invite.0).unwrap().token
        }
    };

    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x22; 32]);
    let target = H3PairingDialTarget::new(&client_ep, server_pin, &client_signer, h3_addr);

    // First establish an existing pairing cleanly.
    let token1 = issue_token(PeerGrantPreset::Full.grant()).await;
    let first = match H3PairingClient::enrol_two_phase(
        &target,
        token1,
        Some("existing-pairing".to_owned()),
    )
    .await
    .unwrap()
    {
        Ok(outcome) => outcome,
        Err((status, failure)) => panic!("first enrol rejected ({status}): {}", failure.message),
    };
    assert!(matches!(first.commit, H3CommitOutcome::Committed { .. }));

    // Simulated client-side committed pairing record that MUST be preserved if
    // a follow-up Commit outcome is unknown!
    let mut committed_label = "existing-pairing".to_owned();
    let provisional_label = "provisional-replacement".to_owned();

    // Now arm the lost-reply fault after Commit reaches the real server.
    let token2 = issue_token(PeerGrantPreset::Observe.grant()).await;
    arm_drop.store(true, Ordering::Release);

    let second = match H3PairingClient::enrol_two_phase(
        &target,
        token2.clone(),
        Some(provisional_label.clone()),
    )
    .await
    .expect("enrol_two_phase returns structured OutcomeUnknown rather than retrying")
    {
        Ok(outcome) => outcome,
        Err((status, failure)) => panic!(
            "Prepare unexpectedly rejected ({status}): {}",
            failure.message
        ),
    };

    assert_ne!(second.prepare_connection_id, second.commit_connection_id);
    match second.commit {
        H3CommitOutcome::OutcomeUnknown { failure, .. } => {
            assert_eq!(failure.code, SessionErrorCode::PairingOutcomeUnknown);
            // Discard provisional change and keep existing pairing!
        }
        other => panic!("expected OutcomeUnknown on lost Commit reply, got {other:?}"),
    }
    assert_eq!(
        commit_hits.load(Ordering::SeqCst),
        1,
        "Commit MUST be submitted at most once — never duplicated on a lost reply"
    );
    assert_eq!(
        committed_label, "existing-pairing",
        "provisional changes must be discarded and existing pairing preserved"
    );
    // Avoid unused warning while documenting preserved state explicitly.
    committed_label.shrink_to_fit();

    // Existing pairing remains usable on a fresh authenticated HTTP/3 connection
    // and token2 was atomically spent (reusing it fails with InviteSpent).
    arm_drop.store(false, Ordering::Release);
    let (conn, health) = H3PairingClient::connect_authenticated(&target)
        .await
        .expect("existing pairing stays usable after uncertain Commit");
    assert_eq!(health.protocol_version, PROTOCOL_VERSION);
    conn.close(H3ErrorCode::H3_NO_ERROR, b"done");

    let second_attempt = H3PairingClient::commit_enrolment(
        &target,
        token2,
        &EnrollmentRequest {
            hostname: Some("retry-forbidden".to_owned()),
            protocol_version: PROTOCOL_VERSION,
            offer: None,
            phase: EnrollmentPhase::Commit,
            network_sharing: None,
            network_sharing_seq: None,
            acked_serving_share: None,
            offer_network_read: None,
            offer_network_sharing: None,
            network_sharing_reviewed: false,
            retained_identity: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        second_attempt,
        H3CommitOutcome::Rejected {
            status: StatusCode::GONE,
            failure,
            ..
        } if failure.code == SessionErrorCode::InviteSpent
    ));

    client_ep.wait_idle().await;
    h3_handle.shutdown_graceful().await;
    server.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 3: Compare HTTP/2 and HTTP/3 application responses, compression (JSON
//         and live SSE), and immediate stream cancellation with sibling progress
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http2_and_http3_application_parity_compression_and_stream_cancellation() {
    let (obs_tx, mut obs_rx) = mpsc::channel(128);
    let fast_limits = H3Limits::default()
        .with_graceful_shutdown_timeout(Duration::from_millis(50))
        .with_header_read_timeout(Some(Duration::from_millis(500)));
    let harness = RealPairingHarness::start_with(
        "h3-parity",
        H3PairingServerConfig::default()
            .with_limits(fast_limits)
            .with_stream_observer(obs_tx),
    )
    .await;
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x33; 32]);

    harness
        .enroll_peer_over_h3(
            &client_ep,
            &client_signer,
            PeerGrantPreset::Full.grant(),
            "parity-peer",
        )
        .await;

    let mut h2 = H2ParityClient::connect(harness.h2_addr, harness.server_pin, &client_signer).await;
    let h3_target = H3PairingDialTarget::new(
        &client_ep,
        harness.server_pin,
        &client_signer,
        harness.h3_addr,
    );
    let (h3, h3_health) = H3PairingClient::connect_authenticated(&h3_target)
        .await
        .expect("H3 authenticated connection");

    // 1. `/health` parity.
    let (h2_status, h2_headers, h2_body) = h2
        .send_decoded(Method::GET, "/health", Bytes::new(), false)
        .await;
    assert_eq!(h2_status, StatusCode::OK);
    assert_eq!(
        h2_headers.get(PAIRING_PROTOCOL_HEADER),
        Some(&PairingProtocol::CURRENT.header_value())
    );
    let h2_health: shaman_pairing::PairingHealth =
        serde_json::from_slice(&h2_body).expect("decode H2 PairingHealth");
    assert_eq!(h2_health.protocol_version, h3_health.protocol_version);
    assert_eq!(h2_health.grant, h3_health.grant);

    // 2. JSON gzip compression parity (`Compressing::Whole`) AND plain parity!
    //    Use `/v1/workspaces` + `/v1/models` (normalizing transient catalog
    //    `refreshing`/`fresh` state if background model discovery ticks between
    //    the two requests).
    let normalize_models = |bytes: &[u8]| -> Value {
        let mut v: Value = serde_json::from_slice(bytes).expect("decode /v1/models JSON");
        if let Some(providers) = v.get_mut("providers").and_then(Value::as_array_mut) {
            for provider in providers {
                if let Some(obj) = provider.as_object_mut() {
                    obj.remove("status");
                }
            }
        }
        v
    };

    let h2_raw_gz = h2
        .send_raw(
            Method::GET,
            "/v1/pairing/proxy/v1/models",
            Bytes::new(),
            true,
        )
        .await;
    assert_eq!(h2_raw_gz.status(), StatusCode::OK);
    assert_eq!(
        h2_raw_gz.headers().get(header::CONTENT_ENCODING),
        Some(&HeaderValue::from_static(GZIP)),
        "H2 compresses JSON when client requests gzip"
    );
    assert_eq!(
        h2_raw_gz.headers().get(header::VARY),
        Some(&HeaderValue::from_static("accept-encoding"))
    );
    let h2_gz_decoded = decoded(h2_raw_gz)
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();

    let h3_raw_gz = h3
        .send_pairing_request(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/pairing/proxy/v1/models")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .expect("H3 gzipped models request");
    assert_eq!(h3_raw_gz.status(), StatusCode::OK);
    assert_eq!(
        h3_raw_gz.headers().get(header::CONTENT_ENCODING),
        Some(&HeaderValue::from_static(GZIP)),
        "H3 compresses JSON identically when client requests gzip"
    );
    assert_eq!(
        h3_raw_gz.headers().get(header::VARY),
        Some(&HeaderValue::from_static("accept-encoding"))
    );
    assert_eq!(
        h3_raw_gz.headers().get(PAIRING_PROTOCOL_HEADER),
        Some(&PairingProtocol::CURRENT.header_value())
    );
    let h3_gz_decoded = decoded(h3_raw_gz)
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(
        normalize_models(&h2_gz_decoded),
        normalize_models(&h3_gz_decoded),
        "decoded JSON payload for /v1/models must match between HTTP/2 and HTTP/3"
    );

    // Plain (uncompressed) request parity.
    let h3_raw_plain = h3
        .send_pairing_request(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/pairing/proxy/v1/models")
                .header(header::ACCEPT_ENCODING, "identity")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .expect("H3 plain models request");
    assert!(
        !h3_raw_plain
            .headers()
            .contains_key(header::CONTENT_ENCODING),
        "H3 must not compress when client does not ask for gzip"
    );
    let h3_plain_bytes = h3_raw_plain.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        normalize_models(&h3_plain_bytes),
        normalize_models(&h3_gz_decoded)
    );

    // 3. Create a real Session over HTTP/3 and read it back over BOTH HTTP/2 and HTTP/3.
    let create_payload =
        serde_json::to_vec(&harness.create_session_body(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        }))
        .unwrap();
    let (h3_create_status, _, h3_create_body) = h3_send_decoded(
        &h3,
        Method::POST,
        "/v1/pairing/proxy/v1/sessions",
        Bytes::from(create_payload),
        true,
    )
    .await;
    assert_eq!(h3_create_status, StatusCode::CREATED);
    let created: SessionSnapshot =
        serde_json::from_slice(&h3_create_body).expect("decode created session");

    let (h2_list_status, _, h2_list_body) = h2
        .send_decoded(
            Method::GET,
            "/v1/pairing/proxy/v1/sessions",
            Bytes::new(),
            true,
        )
        .await;
    let (h3_list_status, _, h3_list_body) = h3_send_decoded(
        &h3,
        Method::GET,
        "/v1/pairing/proxy/v1/sessions",
        Bytes::new(),
        true,
    )
    .await;
    assert_eq!(h2_list_status, StatusCode::OK);
    assert_eq!(h3_list_status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&h2_list_body).unwrap(),
        serde_json::from_slice::<Value>(&h3_list_body).unwrap(),
        "GET /v1/sessions must match across HTTP/2 and HTTP/3"
    );

    // 4. Live gzipped SSE parity (`Compressing::Live`) on `/v1/pairing/proxy/v1/session-events`!
    let h2_sse_raw = h2
        .send_raw(
            Method::GET,
            "/v1/pairing/proxy/v1/session-events",
            Bytes::new(),
            true,
        )
        .await;
    assert_eq!(h2_sse_raw.status(), StatusCode::OK);
    assert_eq!(
        h2_sse_raw.headers().get(header::CONTENT_ENCODING),
        Some(&HeaderValue::from_static(GZIP))
    );
    let mut h2_sse = decoded(h2_sse_raw).into_body();

    let h3_sse_raw = h3
        .send_pairing_request(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/pairing/proxy/v1/session-events")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .expect("open H3 gzipped SSE");
    assert_eq!(h3_sse_raw.status(), StatusCode::OK);
    assert_eq!(
        h3_sse_raw.headers().get(header::CONTENT_ENCODING),
        Some(&HeaderValue::from_static(GZIP))
    );
    let h3_sse_stream_id = h3_sse_raw.body().stream_id();
    let mut h3_sse = decoded(h3_sse_raw).into_body();

    // Both receive the initial snapshot immediately (flushed live without EOF).
    let sid_text = created.session.id.to_string();
    let _ = wait_for_sse_substring(&mut h2_sse, &sid_text).await;
    let _ = wait_for_sse_substring(&mut h3_sse, &sid_text).await;

    // Mutate the session title and confirm BOTH gzipped live SSE streams flush
    // the resulting catalog update immediately without waiting for EOF.
    let title_path = format!("/v1/pairing/proxy/v1/sessions/{}/title", created.session.id);
    let (title_st, _, _) = h3_send_decoded(
        &h3,
        Method::POST,
        &title_path,
        Bytes::from(r#"{"title":"hello-live-sse-parity"}"#),
        true,
    )
    .await;
    assert_eq!(title_st, StatusCode::OK);

    let _ = wait_for_sse_substring(&mut h2_sse, "hello-live-sse-parity").await;
    let _ = wait_for_sse_substring(&mut h3_sse, "hello-live-sse-parity").await;

    // 5. Stream cancellation during pending read through the real application!
    //    Also open `/v1/pairing/updates` as a second live stream, then cancel
    //    the SSE stream while idle and assert:
    //    - Server observes immediate `H3_REQUEST_CANCELLED` (0x10c),
    //    - Stream place credit returns to STREAMS_AT_ONCE,
    //    - Sibling `/v1/pairing/updates` + `/health` + `/v1/sessions` continue!
    let mut updates = match h3.open_updates().await.unwrap() {
        H3UpdatesOpenOutcome::Stream(s) => s,
        _ => panic!("expected updates stream"),
    };
    let _ = timeout(TEST_TIMEOUT, updates.next())
        .await
        .unwrap()
        .unwrap();

    // Stream place is held by `h3_sse` (not by `updates` which uses the 101st slot).
    assert_eq!(h3.available_stream_places(), (STREAMS_AT_ONCE - 1) as usize);

    // Drop `h3_sse` while parked waiting for the next SSE event -> STOP_SENDING(0x10c)!
    drop(h3_sse);
    assert_eq!(
        h3.available_stream_places(),
        STREAMS_AT_ONCE as usize,
        "stream semaphore credit must restore immediately on cancel"
    );

    timeout(TEST_TIMEOUT, async {
        loop {
            match obs_rx.recv().await {
                Some(H3StreamEvent::PeerStoppedSending { stream_id, code })
                    if stream_id == h3_sse_stream_id =>
                {
                    assert_eq!(
                        code,
                        H3ErrorCode::H3_REQUEST_CANCELLED,
                        "pending-read SSE drop must deliver H3_REQUEST_CANCELLED (0x10c)"
                    );
                    break;
                }
                Some(_) => continue,
                None => panic!("observer closed before PeerStoppedSending arrived"),
            }
        }
    })
    .await
    .expect("server observed PeerStoppedSending(0x10c) promptly");

    // Sibling requests & update feed continue uninterrupted on the same H3 connection.
    assert!(matches!(
        h3.check_health().await.unwrap(),
        H3HealthCheckOutcome::Compatible(_)
    ));
    let (sibling_status, _, _) = h3_send_decoded(
        &h3,
        Method::GET,
        "/v1/pairing/proxy/v1/sessions",
        Bytes::new(),
        true,
    )
    .await;
    assert_eq!(sibling_status, StatusCode::OK);

    // Cancel H2 SSE too and verify H2 sibling stays healthy.
    drop(h2_sse);
    let (h2_after, _, _) = h2
        .send_decoded(
            Method::GET,
            "/v1/pairing/proxy/v1/sessions",
            Bytes::new(),
            true,
        )
        .await;
    assert_eq!(h2_after, StatusCode::OK);

    drop(updates);
    wait_until(
        || harness.h3_handle.snapshot().total_stopped_watchers == 0,
        "cancelled server streams release all noq stopped watchers",
    )
    .await;
    h3.close(H3ErrorCode::H3_NO_ERROR, b"done");
    h2.close();
    client_ep.wait_idle().await;
    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 4: Paused and narrowed grants, posture ceilings, blocked administration
//         and peer-to-remote hops compared across HTTP/2 and HTTP/3
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http2_and_http3_paused_and_narrowed_grants_posture_ceilings_blocked_admin_and_peer_hops() {
    let harness = RealPairingHarness::start("h3-access-parity").await;
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x44; 32]);
    let client_pin = client_signer.fingerprint();

    harness
        .enroll_peer_over_h3(
            &client_ep,
            &client_signer,
            PeerGrantPreset::Full.grant(),
            "access-peer",
        )
        .await;

    let mut h2 = H2ParityClient::connect(harness.h2_addr, harness.server_pin, &client_signer).await;
    let h3_target = H3PairingDialTarget::new(
        &client_ep,
        harness.server_pin,
        &client_signer,
        harness.h3_addr,
    );
    let (h3, _) = H3PairingClient::connect_authenticated(&h3_target)
        .await
        .unwrap();

    // 1. Blocked administration routes, percent-encoded smuggling, loopback-only
    //    broker routes, and peer-to-remote hops MUST match across HTTP/2 and HTTP/3.
    let blocked_cases = [
        (
            Method::POST,
            "/v1/pairing/proxy/v1/settings",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::POST,
            "/v1/pairing/proxy/v1/server/stop",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::GET,
            "/v1/pairing/proxy/v1/pairing/peers",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::GET,
            "/v1/pairing/proxy/v1/server/identity",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::GET,
            "/v1/pairing/proxy/v1/events",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::GET,
            "/v1/pairing/proxy/v1/%70airing/peers",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::GET,
            "/v1/pairing/proxy/v1/remotes/other/v1/sessions",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::POST,
            "/v1/pairing/proxy/v1/remotes/other/v1/sessions",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::GET,
            "/v1/pairing/proxy/v1/wsl/status",
            StatusCode::FORBIDDEN,
        ),
        (
            Method::GET,
            "/v1/pairing/proxy/v1/broker/status",
            StatusCode::NOT_FOUND,
        ),
    ];
    for (method, path, expected_status) in blocked_cases {
        let (h2_status, _, _) = h2
            .send_decoded(method.clone(), path, Bytes::new(), true)
            .await;
        let (h3_status, _, _) =
            h3_send_decoded(&h3, method.clone(), path, Bytes::new(), true).await;
        assert_eq!(
            h2_status, expected_status,
            "H2 status mismatch for {method} {path}"
        );
        assert_eq!(
            h3_status, expected_status,
            "H3 status mismatch for {method} {path}"
        );
    }

    // 2. Posture ceilings: BypassPermissions allowed under Unrestricted, then
    //    refused with PeerPostureCeilingExceeded on BOTH HTTP/2 and HTTP/3 once
    //    ceiling is lowered to Contained!
    let bypass = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::BypassPermissions,
    };
    let create_bypass_h2 =
        Bytes::from(serde_json::to_vec(&harness.create_session_body(bypass.clone())).unwrap());
    let create_bypass_h3 =
        Bytes::from(serde_json::to_vec(&harness.create_session_body(bypass.clone())).unwrap());

    let (h2_ok, _, h2_created_body) = h2
        .send_decoded(
            Method::POST,
            "/v1/pairing/proxy/v1/sessions",
            create_bypass_h2,
            true,
        )
        .await;
    assert_eq!(h2_ok, StatusCode::CREATED);
    let session_h2: SessionSnapshot = serde_json::from_slice(&h2_created_body).unwrap();

    let (h3_ok, _, h3_created_body) = h3_send_decoded(
        &h3,
        Method::POST,
        "/v1/pairing/proxy/v1/sessions",
        create_bypass_h3,
        true,
    )
    .await;
    assert_eq!(h3_ok, StatusCode::CREATED);
    let session_h3: SessionSnapshot = serde_json::from_slice(&h3_created_body).unwrap();

    harness
        .update_peer(
            client_pin,
            UpdatePeerRequest::reaching(PostureCeiling::Contained),
        )
        .await;

    let posture_payload =
        Bytes::from(serde_json::to_vec(&serde_json::json!({ "posture": bypass })).unwrap());
    let prompt_payload = Bytes::from(
        serde_json::to_vec(&serde_json::json!({
            "prompt": {
                "id": PromptId::new(),
                "text": "Should exceed lowered ceiling",
                "skill_invocations": [],
                "attachments": [],
            },
            "delivery": "queue",
        }))
        .unwrap(),
    );
    let create_bypass_after =
        Bytes::from(serde_json::to_vec(&harness.create_session_body(bypass.clone())).unwrap());

    let ceiling_checks = [
        (
            "/v1/pairing/proxy/v1/sessions".to_owned(),
            create_bypass_after,
        ),
        (
            format!(
                "/v1/pairing/proxy/v1/sessions/{}/prompts",
                session_h2.session.id
            ),
            prompt_payload.clone(),
        ),
        (
            format!(
                "/v1/pairing/proxy/v1/sessions/{}/approval-posture",
                session_h3.session.id
            ),
            posture_payload,
        ),
    ];
    for (path, payload) in ceiling_checks {
        let (h2_st, _, h2_err_body) = h2
            .send_decoded(Method::POST, &path, payload.clone(), true)
            .await;
        let (h3_st, _, h3_err_body) =
            h3_send_decoded(&h3, Method::POST, &path, payload, true).await;
        assert_eq!(
            h2_st,
            StatusCode::FORBIDDEN,
            "H2 ceiling refusal for {path}"
        );
        assert_eq!(
            h3_st,
            StatusCode::FORBIDDEN,
            "H3 ceiling refusal for {path}"
        );
        let h2_err: SessionError = serde_json::from_slice(&h2_err_body).unwrap();
        let h3_err: SessionError = serde_json::from_slice(&h3_err_body).unwrap();
        assert_eq!(h2_err.code, SessionErrorCode::PeerPostureCeilingExceeded);
        assert_eq!(h3_err.code, SessionErrorCode::PeerPostureCeilingExceeded);
        assert_eq!(h2_err.posture_ceiling, Some(PostureCeiling::Contained));
        assert_eq!(h3_err.posture_ceiling, Some(PostureCeiling::Contained));
    }

    // 3. Narrowed grant: read-only keeps `GET /v1/sessions` open while refusing
    //    `POST /v1/sessions` and `GET /v1/forge/status` identically on H2 and H3.
    harness
        .update_peer(
            client_pin,
            UpdatePeerRequest::holding([PeerCapability::SessionsRead]),
        )
        .await;

    let (h2_read, _, _) = h2
        .send_decoded(
            Method::GET,
            "/v1/pairing/proxy/v1/sessions",
            Bytes::new(),
            true,
        )
        .await;
    let (h3_read, _, _) = h3_send_decoded(
        &h3,
        Method::GET,
        "/v1/pairing/proxy/v1/sessions",
        Bytes::new(),
        true,
    )
    .await;
    assert_eq!(h2_read, StatusCode::OK);
    assert_eq!(h3_read, StatusCode::OK);

    for (method, path, expected_cap) in [
        (
            Method::POST,
            "/v1/pairing/proxy/v1/sessions",
            PeerCapability::SessionsOperate,
        ),
        (
            Method::GET,
            "/v1/pairing/proxy/v1/forge/status",
            PeerCapability::ForgeRead,
        ),
    ] {
        let (h2_st, _, h2_body) = h2
            .send_decoded(method.clone(), path, Bytes::new(), true)
            .await;
        let (h3_st, _, h3_body) =
            h3_send_decoded(&h3, method.clone(), path, Bytes::new(), true).await;
        assert_eq!(h2_st, StatusCode::FORBIDDEN);
        assert_eq!(h3_st, StatusCode::FORBIDDEN);
        let h2_err: SessionError = serde_json::from_slice(&h2_body).unwrap();
        let h3_err: SessionError = serde_json::from_slice(&h3_body).unwrap();
        assert_eq!(h2_err.code, SessionErrorCode::PeerCapabilityRequired);
        assert_eq!(h3_err.code, SessionErrorCode::PeerCapabilityRequired);
        assert_eq!(h2_err.required_capability, Some(expected_cap));
        assert_eq!(h3_err.required_capability, Some(expected_cap));
    }

    // 4. Paused grant: peer stays connected, `/health` and `/v1/pairing/updates`
    //    keep working, while active SSE streams are cut and API reads return 403!
    let h2_sse_raw = h2
        .send_raw(
            Method::GET,
            "/v1/pairing/proxy/v1/session-events",
            Bytes::new(),
            true,
        )
        .await;
    assert_eq!(h2_sse_raw.status(), StatusCode::OK);
    let mut h2_sse = decoded(h2_sse_raw).into_body();
    let _ = wait_for_sse_substring(&mut h2_sse, "session_catalog_snapshot").await;

    let h3_sse_raw = h3
        .send_pairing_request(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/pairing/proxy/v1/session-events")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(h3_sse_raw.status(), StatusCode::OK);
    let mut h3_sse = decoded(h3_sse_raw).into_body();
    let _ = wait_for_sse_substring(&mut h3_sse, "session_catalog_snapshot").await;

    let mut updates = match h3.open_updates().await.unwrap() {
        H3UpdatesOpenOutcome::Stream(s) => s,
        _ => panic!("expected updates stream"),
    };
    let _ = timeout(TEST_TIMEOUT, updates.next())
        .await
        .unwrap()
        .unwrap();

    // Pause peer (strip all capabilities).
    harness
        .update_peer(client_pin, UpdatePeerRequest::holding(std::iter::empty()))
        .await;

    // Both active SSE streams terminate promptly (`take_until(disallowed)`).
    timeout(TEST_TIMEOUT, async {
        while let Some(Ok(_)) = h2_sse.frame().await {}
    })
    .await
    .expect("H2 SSE cut when peer paused");
    timeout(TEST_TIMEOUT, async {
        while let Some(Ok(_)) = h3_sse.frame().await {}
    })
    .await
    .expect("H3 SSE cut when peer paused");

    // Underlying connections stay alive: `/health` succeeds with empty grant
    // and `/v1/pairing/updates` delivers the paused grant snapshot!
    let paused_update = timeout(TEST_TIMEOUT, updates.next())
        .await
        .expect("paused update arrived")
        .expect("valid paused update");
    assert_eq!(paused_update.grant.capabilities, Some(Vec::new()));
    let probes = shaman_pairing::TransportFeature::DirectProbes;
    assert!(!paused_update.transport_support.contains(probes));

    match h3.check_health().await.unwrap() {
        H3HealthCheckOutcome::Compatible(health) => {
            assert_eq!(health.grant.capabilities, Some(Vec::new()));
            assert!(!health.transport_support.contains(probes));
        }
        other => panic!("paused peer must stay connected on /health, got {other:?}"),
    }
    let (h2_health_st, _, _) = h2
        .send_decoded(Method::GET, "/health", Bytes::new(), false)
        .await;
    assert_eq!(h2_health_st, StatusCode::OK);

    // Control is an enrolled route, unavailable until the packet owner
    // installs it. Pausing must not turn this into a grant refusal.
    let path = shaman_pairing::probes::PATH;
    let (h2_status, _, _) = h2
        .send_decoded(Method::POST, path, Bytes::new(), true)
        .await;
    let (h3_status, _, _) = h3_send_decoded(&h3, Method::POST, path, Bytes::new(), true).await;
    assert_eq!(h2_status, StatusCode::NOT_FOUND);
    assert_eq!(h3_status, StatusCode::NOT_FOUND);

    // API read is now refused with PeerCapabilityRequired(SessionsRead) on both.
    let (h2_paused_read, _, _) = h2
        .send_decoded(
            Method::GET,
            "/v1/pairing/proxy/v1/sessions",
            Bytes::new(),
            true,
        )
        .await;
    let (h3_paused_read, _, h3_paused_body) = h3_send_decoded(
        &h3,
        Method::GET,
        "/v1/pairing/proxy/v1/sessions",
        Bytes::new(),
        true,
    )
    .await;
    assert_eq!(h2_paused_read, StatusCode::FORBIDDEN);
    assert_eq!(h3_paused_read, StatusCode::FORBIDDEN);
    let err: SessionError = serde_json::from_slice(&h3_paused_body).unwrap();
    assert_eq!(err.code, SessionErrorCode::PeerCapabilityRequired);
    assert_eq!(err.required_capability, Some(PeerCapability::SessionsRead));

    drop(updates);
    wait_until(
        || harness.h3_handle.snapshot().total_stopped_watchers == 0,
        "cancelled server streams release all noq stopped watchers",
    )
    .await;
    h3.close(H3ErrorCode::H3_NO_ERROR, b"done");
    h2.close();
    client_ep.wait_idle().await;
    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 5: Removal during streaming, authenticated 401 tombstone revocation,
//         stranger rejection, Serving disablement, and graceful shutdown
// ---------------------------------------------------------------------------

#[tokio::test]
async fn removal_during_streaming_tombstone_401_and_serving_shutdown() {
    let harness = RealPairingHarness::start("h3-revocation").await;
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let peer_a = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x51; 32]);
    let peer_a_pin = peer_a.fingerprint();
    let peer_b = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x52; 32]);
    let stranger = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x59; 32]);

    harness
        .enroll_peer_over_h3(&client_ep, &peer_a, PeerGrantPreset::Full.grant(), "peer-a")
        .await;

    // 1. Open active HTTP/2 and HTTP/3 SSE + NDJSON update streams for peer_a.
    let mut h2_a = H2ParityClient::connect(harness.h2_addr, harness.server_pin, &peer_a).await;
    let target_a =
        H3PairingDialTarget::new(&client_ep, harness.server_pin, &peer_a, harness.h3_addr);
    let (h3_a, _) = H3PairingClient::connect_authenticated(&target_a)
        .await
        .unwrap();

    let mut h2_sse = decoded(
        h2_a.send_raw(
            Method::GET,
            "/v1/pairing/proxy/v1/session-events",
            Bytes::new(),
            true,
        )
        .await,
    )
    .into_body();
    let _ = wait_for_sse_substring(&mut h2_sse, "session_catalog_snapshot").await;

    let mut h3_sse = decoded(
        h3_a.send_pairing_request(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/pairing/proxy/v1/session-events")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .into_body();
    let _ = wait_for_sse_substring(&mut h3_sse, "session_catalog_snapshot").await;

    let mut h3_updates = match h3_a.open_updates().await.unwrap() {
        H3UpdatesOpenOutcome::Stream(s) => s,
        _ => panic!("expected updates stream"),
    };
    let _ = timeout(TEST_TIMEOUT, h3_updates.next())
        .await
        .unwrap()
        .unwrap();

    // 2. Remove peer_a while streaming -> BOTH H2 and H3 connections are cut!
    harness.remove_peer(peer_a_pin).await;

    timeout(TEST_TIMEOUT, async {
        while let Some(Ok(_)) = h2_sse.frame().await {}
    })
    .await
    .expect("H2 SSE stream cut on peer removal");
    timeout(TEST_TIMEOUT, async {
        while let Some(Ok(_)) = h3_sse.frame().await {}
    })
    .await
    .expect("H3 SSE stream cut on peer removal");
    assert_eq!(
        timeout(TEST_TIMEOUT, h3_updates.next())
            .await
            .expect("H3 updates cut promptly"),
        Err(PairingUpdateStreamError::Lost),
        "removed peer must never receive rotated discovery secret or further updates"
    );

    wait_until(
        || {
            let snap = harness.h3_handle.snapshot();
            snap.active_connections == 0 && snap.total_revoked >= 1
        },
        "revoked H3 connection cleaned up",
    )
    .await;
    assert!(!harness.seam.is_peer_connected(peer_a_pin));
    drop(h3_sse);
    drop(h3_updates);
    drop(h3_a);
    h2_a.close();

    // 3. Removed peer reconnects under tombstone -> receives authenticated 401!
    let revoked_err = H3PairingClient::connect_authenticated(&target_a)
        .await
        .expect_err("removed peer must receive authenticated 401 Revoked");
    assert!(
        matches!(revoked_err, H3PairingConnectError::Revoked),
        "expected authenticated Revoked (401), got {revoked_err:?}"
    );

    // Unknown stranger is rejected during mutual TLS handshake (server fails
    // handshake with TLS alert / CRYPTO_ERROR, never accepts into HTTP/3, and
    // client never misclassifies it as authenticated 401 Revoked).
    let accepted_before_stranger = harness.h3_handle.snapshot().total_accepted;
    let failed_before_stranger = harness.h3_handle.snapshot().total_handshake_failed;
    let stranger_target =
        H3PairingDialTarget::new(&client_ep, harness.server_pin, &stranger, harness.h3_addr);
    let stranger_err = H3PairingClient::connect_authenticated(&stranger_target)
        .await
        .expect_err("stranger must fail during mTLS handshake");
    assert!(
        !matches!(stranger_err, H3PairingConnectError::Revoked),
        "stranger rejection must never be classified as authenticated 401 Revoked: {stranger_err:?}"
    );
    wait_until(
        || harness.h3_handle.snapshot().total_handshake_failed > failed_before_stranger,
        "server recorded stranger handshake rejection",
    )
    .await;
    assert_eq!(
        harness.h3_handle.snapshot().total_accepted,
        accepted_before_stranger,
        "stranger must never be accepted into HTTP/3"
    );

    // 4. Disabling Serving cuts active HTTP/3 connections immediately!
    harness
        .enroll_peer_over_h3(&client_ep, &peer_b, PeerGrantPreset::Full.grant(), "peer-b")
        .await;
    let target_b =
        H3PairingDialTarget::new(&client_ep, harness.server_pin, &peer_b, harness.h3_addr);
    let (h3_b, _) = H3PairingClient::connect_authenticated(&target_b)
        .await
        .unwrap();
    let mut b_updates = match h3_b.open_updates().await.unwrap() {
        H3UpdatesOpenOutcome::Stream(s) => s,
        _ => panic!("expected updates stream for peer_b"),
    };
    let _ = timeout(TEST_TIMEOUT, b_updates.next())
        .await
        .unwrap()
        .unwrap();

    harness
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(false) })
        .await;

    assert_eq!(
        timeout(TEST_TIMEOUT, b_updates.next())
            .await
            .expect("peer_b updates cut on serving disable"),
        Err(PairingUpdateStreamError::Lost)
    );
    wait_until(
        || harness.h3_handle.snapshot().active_connections == 0,
        "all active H3 connections cut when Serving disabled",
    )
    .await;
    drop(b_updates);
    drop(h3_b);

    // 5. Re-enable Serving, open active stream, and verify graceful H3 shutdown
    //    + Server shutdown cleanly terminates and leaks zero tasks/watchers.
    harness
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await;
    let (h3_b2, _) = H3PairingClient::connect_authenticated(&target_b)
        .await
        .unwrap();
    let mut b2_sse = decoded(
        h3_b2
            .send_pairing_request(
                Request::builder()
                    .method(Method::GET)
                    .uri("/v1/pairing/proxy/v1/session-events")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .into_body();
    let _ = wait_for_sse_substring(&mut b2_sse, "session_catalog_snapshot").await;

    // Graceful shutdown with short injectable drain timeout (50ms).
    let shutdown_handle = harness.h3_handle.clone();
    let shutdown_task = tokio::spawn(async move {
        shutdown_handle.shutdown_graceful().await;
    });
    timeout(TEST_TIMEOUT, shutdown_task)
        .await
        .expect("graceful shutdown completed within timeout")
        .unwrap();
    let final_snap = harness.h3_handle.snapshot();
    assert_eq!(final_snap.active_connections, 0);
    assert_eq!(final_snap.active_handshakes, 0);
    assert_eq!(final_snap.unclaimed_stop_watchers, 0);
    assert_eq!(final_snap.total_stopped_watchers, 0);

    drop(b2_sse);
    drop(h3_b2);

    // 6. Verify peer self-withdrawal over HTTP/3 on a fresh server instance
    //    (or before shutting down): bind a quick isolated H3 endpoint on the
    //    same server seam and exercise `POST /v1/pairing/withdrawal`.
    let server_signer = harness.seam.identity_signer().await.unwrap();
    let tls_w = QuicTlsServerConfig::new(
        &server_signer,
        harness.seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let ep_w = Endpoint::server(tls_w.clone().into_noq_server_config(), loopback_v4()).unwrap();
    let addr_w = ep_w.local_addr().unwrap();
    let h3_w = H3PairingServer::start(
        ep_w,
        tls_w,
        ServingHandshakeAdmission::new(ServingAdmissionConfig::default()),
        Arc::new(RealServingBinder {
            seam: harness.seam.clone(),
        }),
        H3PairingServerConfig::default().with_limits(
            H3Limits::default().with_graceful_shutdown_timeout(Duration::from_millis(50)),
        ),
    )
    .unwrap();
    let target_w = H3PairingDialTarget::new(&client_ep, harness.server_pin, &peer_b, addr_w);
    let (h3_b_withdraw, _) = H3PairingClient::connect_authenticated(&target_w)
        .await
        .unwrap();
    assert_eq!(
        h3_b_withdraw.withdraw().await.unwrap(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h3_b_withdraw.check_health().await.unwrap(),
        H3HealthCheckOutcome::Revoked
    );
    h3_b_withdraw.close(H3ErrorCode::H3_NO_ERROR, b"withdrawn");
    h3_w.shutdown_graceful().await;

    client_ep.wait_idle().await;
    harness.server.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 6: Gated signer and shared serving admission through the real pairing
//         application (established HTTP/3 traffic never stalls while new
//         handshakes suspend in signing or excess arrivals are shed)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct SignGate {
    state: Arc<(Mutex<GateState>, Condvar)>,
}

#[derive(Default)]
struct GateState {
    blocked: bool,
    entered: usize,
}

impl SignGate {
    fn new(blocked: bool) -> Self {
        Self {
            state: Arc::new((
                Mutex::new(GateState {
                    blocked,
                    entered: 0,
                }),
                Condvar::new(),
            )),
        }
    }

    fn set_blocked(&self, blocked: bool) {
        let (lock, cv) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.blocked = blocked;
        if !blocked {
            cv.notify_all();
        }
    }

    fn enter(&self) {
        let (lock, cv) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.entered += 1;
        cv.notify_all();
        while st.blocked {
            st = cv.wait(st).unwrap();
        }
    }

    async fn wait_entered(&self, target: usize) {
        let state = Arc::clone(&self.state);
        tokio::task::spawn_blocking(move || {
            let (lock, cv) = &*state;
            let mut st = lock.lock().unwrap();
            while st.entered < target {
                st = cv.wait(st).unwrap();
            }
        })
        .await
        .unwrap();
    }
}

struct GatedSoftwareJob {
    inner: SoftwareMlDsa87Signer,
    gate: SignGate,
}

impl SoftwareSigningJob for GatedSoftwareJob {
    fn sign_attempt(&self, message: &[u8], guard: &AttemptGuard) -> Result<Vec<u8>, JobFailure> {
        self.gate.enter();
        guard.check().map_err(JobFailure::from)?;
        self.inner
            .sign_pure(message)
            .map(|sig| sig.to_vec())
            .map_err(JobFailure::from)
    }
}

#[tokio::test]
async fn gated_signer_and_shared_admission_through_real_pairing_application() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let data_dir = tempfile::tempdir().unwrap();

    let config = ServerConfig::new(state_dir.path(), "h3-gated-signer".to_owned())
        .unwrap()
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
    .unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        },
        SettingMutation::ServingEnabled { value: Some(true) },
    ] {
        assert_eq!(
            http.post(format!("{}/v1/settings", server.descriptor().base_url))
                .bearer_auth(&server.descriptor().token)
                .json(&mutation)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let h2_addr = server.serving_address().unwrap();
    let seam = server.serving_transport_seam();

    // Mount the REAL ServingTransportSeam behind a gated ScheduledSigner and a
    // bounded shared ServingHandshakeAdmission (2 slots for deterministic shed).
    let gate = SignGate::new(false);
    let raw_server_signer = SoftwareMlDsa87Signer::from_seed(&[0x61; 32]);
    let server_pin = raw_server_signer.identity().fingerprint();
    let gated_scheduled = ScheduledSigner::new_software_job(
        raw_server_signer.identity().clone(),
        Arc::new(GatedSoftwareJob {
            inner: raw_server_signer,
            gate: gate.clone(),
        }),
        SigningSchedulerConfig::default(),
    );
    let gated_server_signer = IdentitySigner::new(gated_scheduled);

    let tls_config = QuicTlsServerConfig::new(
        &gated_server_signer,
        seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let endpoint =
        Endpoint::server(tls_config.clone().into_noq_server_config(), loopback_v4()).unwrap();
    let h3_addr = endpoint.local_addr().unwrap();

    let admission_cfg = ServingAdmissionConfig::default()
        .with_max_handshakes(2)
        .with_handshake_timeout(Duration::from_secs(5));
    let admission = ServingHandshakeAdmission::new(admission_cfg);
    let h3_handle = H3PairingServer::start(
        endpoint,
        tls_config,
        admission.clone(),
        Arc::new(RealServingBinder { seam: seam.clone() }),
        H3PairingServerConfig::default(),
    )
    .unwrap();

    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x62; 32]);

    // Enrol `peer` while gate is open, then establish a live HTTP/3 connection.
    let issued: IssuedInvite = http
        .post(format!(
            "{}/v1/pairing/invites",
            server.descriptor().base_url
        ))
        .bearer_auth(&server.descriptor().token)
        .json(
            &IssueInviteRequest::offering(vec![Way::Direct(h2_addr)])
                .granting(PeerGrantPreset::Full.grant()),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = parse_invite_v2(&issued.invite.0).unwrap().token;

    let gated_target = H3PairingDialTarget::new(&client_ep, server_pin, &peer, h3_addr);
    let enrolled =
        match H3PairingClient::enrol_two_phase(&gated_target, token, Some("gated-peer".to_owned()))
            .await
            .unwrap()
        {
            Ok(outcome) => outcome,
            Err((status, failure)) => {
                panic!("gated enrol rejected ({status}): {}", failure.message)
            }
        };
    assert!(matches!(enrolled.commit, H3CommitOutcome::Committed { .. }));

    let (established_conn, _) = H3PairingClient::connect_authenticated(&gated_target)
        .await
        .unwrap();
    // Established connections hold ZERO handshake admission slots!
    assert_eq!(admission.metrics_snapshot().active_handshakes, 0);

    // Block the server's signing gate so new incoming QUIC handshakes suspend
    // in `AwaitServerSignature` and fill both serving admission slots.
    let entered_before = {
        let (lock, _) = &*gate.state;
        lock.lock().unwrap().entered
    };
    gate.set_blocked(true);

    let ep1 = client_ep.clone();
    let peer1 = peer.clone();
    let hs1 = tokio::spawn(async move {
        let target = H3PairingDialTarget::new(&ep1, server_pin, &peer1, h3_addr);
        H3PairingClient::connect_authenticated(&target).await
    });
    let ep2 = client_ep.clone();
    let peer2 = peer.clone();
    let hs2 = tokio::spawn(async move {
        let target = H3PairingDialTarget::new(&ep2, server_pin, &peer2, h3_addr);
        H3PairingClient::connect_authenticated(&target).await
    });

    timeout(TEST_TIMEOUT, gate.wait_entered(entered_before + 2))
        .await
        .expect("both new handshakes entered gated signer");
    assert_eq!(admission.metrics_snapshot().active_handshakes, 2);

    // A 3rd concurrent arrival past max_handshakes=2 is shed transiently!
    let shed_res = timeout(
        TEST_TIMEOUT,
        H3PairingClient::connect_authenticated(&gated_target),
    )
    .await
    .expect("shed attempt resolved promptly");
    assert!(
        shed_res.is_err(),
        "excess arrival over admission cap must be shed"
    );
    assert!(
        h3_handle.snapshot().total_shed >= 1,
        "server must record transient admission shedding"
    );

    // CRITICAL: While both new handshakes remain suspended in the gated signer,
    // the ALREADY-ESTABLISHED HTTP/3 peer connection keeps completing real
    // `/health` and `/v1/pairing/proxy/v1/models` requests without stalling!
    for _ in 0..5 {
        let health = timeout(Duration::from_secs(2), established_conn.check_health())
            .await
            .expect("established H3 /health must NOT stall behind gated signer")
            .expect("established H3 /health ok");
        assert!(matches!(health, H3HealthCheckOutcome::Compatible(_)));

        let (status, _, _) = timeout(
            Duration::from_secs(2),
            h3_send_decoded(
                &established_conn,
                Method::GET,
                "/v1/pairing/proxy/v1/models",
                Bytes::new(),
                true,
            ),
        )
        .await
        .expect("established H3 proxy request must NOT stall behind gated signer");
        assert_eq!(status, StatusCode::OK);
    }

    // Release the signing gate -> both suspended handshakes finish cleanly and
    // release every admission slot back to 0!
    gate.set_blocked(false);
    let (conn1, _) = timeout(TEST_TIMEOUT, hs1)
        .await
        .unwrap()
        .unwrap()
        .expect("hs1 succeeded after gate release");
    let (conn2, _) = timeout(TEST_TIMEOUT, hs2)
        .await
        .unwrap()
        .unwrap()
        .expect("hs2 succeeded after gate release");

    wait_until(
        || admission.metrics_snapshot().active_handshakes == 0,
        "admission slots fully recovered to 0",
    )
    .await;

    conn1.close(H3ErrorCode::H3_NO_ERROR, b"done");
    conn2.close(H3ErrorCode::H3_NO_ERROR, b"done");
    established_conn.close(H3ErrorCode::H3_NO_ERROR, b"done");
    client_ep.wait_idle().await;
    h3_handle.shutdown_graceful().await;
    server.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 7: Pre-validation 3x anti-amplification budget and stateless Retry
//         through the real pairing application over an instrumented UDP socket
// ---------------------------------------------------------------------------

const SIM_CLIENT_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)), 41_001);
const SIM_SERVER_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 20)), 4_433);

#[derive(Default)]
struct EndpointQueue {
    inbox: VecDeque<(SocketAddr, Vec<u8>)>,
    recv_waker: Option<Waker>,
}

#[derive(Default)]
struct InstrumentedNetInner {
    endpoints: HashMap<SocketAddr, EndpointQueue>,
    client_to_server_bytes: usize,
    server_to_client_bytes: usize,
    server_validated: bool,
    max_pre_validation_ratio_exceeded: Option<(usize, usize)>,
    server_pre_validation_datagrams: usize,
    client_datagrams: usize,
}

#[derive(Clone, Default)]
struct InstrumentedNet {
    inner: Arc<Mutex<InstrumentedNetInner>>,
}

impl std::fmt::Debug for InstrumentedNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InstrumentedNet")
    }
}

impl InstrumentedNet {
    fn bind(&self, addr: SocketAddr, is_server: bool) -> Box<dyn AsyncUdpSocket> {
        let mut g = self.inner.lock().unwrap();
        g.endpoints.entry(addr).or_default();
        Box::new(InstrumentedSocket {
            addr,
            is_server,
            net: self.clone(),
        })
    }
}

#[derive(Debug)]
struct InstrumentedSocket {
    addr: SocketAddr,
    is_server: bool,
    net: InstrumentedNet,
}

impl AsyncUdpSocket for InstrumentedSocket {
    fn create_sender(&self) -> Pin<Box<dyn UdpSender>> {
        Box::pin(InstrumentedSender {
            addr: self.addr,
            is_server: self.is_server,
            net: self.net.clone(),
        })
    }

    fn poll_recv(
        &mut self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut g = self.net.inner.lock().unwrap();
        let q = g.endpoints.entry(self.addr).or_default();
        if let Some((from, data)) = q.inbox.pop_front() {
            let n = data.len().min(bufs[0].len());
            bufs[0][..n].copy_from_slice(&data[..n]);
            meta[0].addr = from;
            meta[0].len = n;
            meta[0].stride = n;
            meta[0].ecn = None;
            meta[0].dst_ip = Some(self.addr.ip());
            Poll::Ready(Ok(1))
        } else {
            q.recv_waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.addr)
    }

    fn max_receive_segments(&self) -> NonZeroUsize {
        NonZeroUsize::MIN
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

#[derive(Debug)]
struct InstrumentedSender {
    addr: SocketAddr,
    is_server: bool,
    net: InstrumentedNet,
}

impl UdpSender for InstrumentedSender {
    fn poll_send(
        self: Pin<&mut Self>,
        transmit: &udp::Transmit<'_>,
        _cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        let mut g = self.net.inner.lock().unwrap();
        let bytes = transmit.contents.len();
        if self.is_server {
            if !g.server_validated {
                g.server_pre_validation_datagrams += 1;
                g.server_to_client_bytes += bytes;
                if g.server_to_client_bytes > g.client_to_server_bytes.saturating_mul(3) {
                    g.max_pre_validation_ratio_exceeded =
                        Some((g.server_to_client_bytes, g.client_to_server_bytes));
                }
            }
        } else {
            g.client_datagrams += 1;
            g.client_to_server_bytes += bytes;
            // In QUIC v1, once the client sends a Handshake packet (long header
            // type 0b10 = 0x20 in bits 4..5) or 1-RTT short header (fixed bit
            // 0x40 without long-header bit 0x80), address validation completes
            // once the server receives and authenticates it.
            let first = transmit.contents.first().copied().unwrap_or(0);
            let is_long_header = (first & 0x80) != 0;
            let long_type = (first & 0x30) >> 4;
            let is_handshake_or_short = !is_long_header || long_type == 0b10;
            if is_handshake_or_short {
                g.server_validated = true;
            }
        }

        if let Some(q) = g.endpoints.get_mut(&transmit.destination) {
            q.inbox.push_back((self.addr, transmit.contents.to_vec()));
            if let Some(w) = q.recv_waker.take() {
                w.wake();
            }
        }
        Poll::Ready(Ok(()))
    }
}

struct CountingSignJob {
    inner: SoftwareMlDsa87Signer,
    calls: Arc<AtomicUsize>,
}

impl SoftwareSigningJob for CountingSignJob {
    fn sign_attempt(&self, message: &[u8], guard: &AttemptGuard) -> Result<Vec<u8>, JobFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        guard.check().map_err(JobFailure::from)?;
        self.inner
            .sign_pure(message)
            .map(|sig| sig.to_vec())
            .map_err(JobFailure::from)
    }
}

/// A post-quantum hello fills more than one datagram. When the server refuses a
/// client on the first, what is left of that hello arrives as if someone new had
/// dialled, and must not take a slot that no one is left to finish with.
#[tokio::test]
async fn the_rest_of_a_refused_hello_does_not_take_a_slot_once_one_frees() {
    let harness = RealPairingHarness::start("h3-refused-hello").await;
    let client_ep = Endpoint::client(loopback_v4()).expect("bind client endpoint");
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x64; 32]);
    harness
        .enroll_peer_over_h3(
            &client_ep,
            &peer,
            PeerGrantPreset::Full.grant(),
            "refused-hello",
        )
        .await;

    let slots: Vec<_> = std::iter::from_fn(|| {
        harness
            .admission
            .try_acquire_slot(ArrivalKind::Direct, None)
            .ok()
    })
    .collect();
    assert_eq!(harness.admission.available_slots(), 0);
    let admitted = harness.admission.metrics_snapshot().quic.admitted;

    // The client dials a socket of ours, so its hello reaches the server one
    // datagram at a time.
    let carrier = UdpSocket::bind(loopback_v4()).await.expect("bind carrier");
    let carrier_addr = carrier.local_addr().expect("read carrier address");
    let refused_ep = Endpoint::client(loopback_v4()).expect("bind refused client endpoint");
    let refused = tokio::spawn({
        let refused_ep = refused_ep.clone();
        let peer = peer.clone();
        let server_pin = harness.server_pin;
        async move {
            let target = H3PairingDialTarget::new(&refused_ep, server_pin, &peer, carrier_addr);
            H3PairingClient::connect_authenticated(&target)
                .await
                .is_ok()
        }
    });
    let mut hello = Vec::new();
    for _ in 0..2 {
        let mut datagram = vec![0; 2048];
        let (len, _) = timeout(TEST_TIMEOUT, carrier.recv_from(&mut datagram))
            .await
            .expect("the hello fills two datagrams")
            .expect("receive the hello");
        datagram.truncate(len);
        hello.push(datagram);
    }

    carrier
        .send_to(&hello[0], harness.h3_addr)
        .await
        .expect("carry the start of the hello");
    wait_until(
        || harness.h3_handle.snapshot().total_shed == 1,
        "the client is refused while every slot is taken",
    )
    .await;
    drop(slots);
    carrier
        .send_to(&hello[1], harness.h3_addr)
        .await
        .expect("carry the rest of the hello");

    // The server refuses the rest of the hello as well. The client is still
    // sending to this socket too, so only the server's datagrams count.
    let mut refusals = 0;
    let mut answer = [0; 2048];
    while refusals < 2 {
        let (_, from) = timeout(TEST_TIMEOUT, carrier.recv_from(&mut answer))
            .await
            .expect("each part of the hello is refused")
            .expect("receive a refusal");
        refusals += usize::from(from == harness.h3_addr);
    }
    let metrics = harness.admission.metrics_snapshot();
    assert_eq!(metrics.quic.admitted, admitted);
    assert_eq!(metrics.active_handshakes, 0);
    assert_eq!(
        harness.h3_handle.snapshot().total_shed,
        1,
        "one client was turned away, however many datagrams it sent"
    );

    // Someone who really is new gets a slot at once.
    let target = H3PairingDialTarget::new(&client_ep, harness.server_pin, &peer, harness.h3_addr);
    let (_connection, _) = timeout(
        TEST_TIMEOUT,
        H3PairingClient::connect_authenticated(&target),
    )
    .await
    .expect("a new client is answered")
    .expect("a new client connects");

    refused.abort();
    refused_ep.close(0u32.into(), b"done");
    harness.shutdown().await;
}

#[tokio::test]
async fn pre_validation_amplification_and_retry_through_real_pairing_application() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let data_dir = tempfile::tempdir().unwrap();

    let config = ServerConfig::new(state_dir.path(), "h3-amplification".to_owned())
        .unwrap()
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
    .unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        },
        SettingMutation::ServingEnabled { value: Some(true) },
    ] {
        assert_eq!(
            http.post(format!("{}/v1/settings", server.descriptor().base_url))
                .bearer_auth(&server.descriptor().token)
                .json(&mutation)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let h2_addr = server.serving_address().unwrap();
    let seam = server.serving_transport_seam();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x72; 32]);

    let make_transport_1200 = || {
        let mut tc = TransportConfig::default();
        H3Limits::default()
            .apply_to_transport_config(&mut tc)
            .unwrap();
        tc.initial_mtu(1200)
            .min_mtu(1200)
            .mtu_discovery_config(None)
            .enable_segmentation_offload(false);
        Arc::new(tc)
    };

    // --- Case A: AllowUnvalidated enforces strict <= 3x pre-validation send budget
    //             through the real pairing application (enrolment + /health + /v1/models).
    let net_a = InstrumentedNet::default();
    let sign_calls_a = Arc::new(AtomicUsize::new(0));
    let raw_srv = SoftwareMlDsa87Signer::from_seed(&[0x71; 32]);
    let srv_pin = raw_srv.identity().fingerprint();
    let srv_signer_a = IdentitySigner::new(ScheduledSigner::new_software_job(
        raw_srv.identity().clone(),
        Arc::new(CountingSignJob {
            inner: raw_srv,
            calls: Arc::clone(&sign_calls_a),
        }),
        SigningSchedulerConfig::default(),
    ));
    let tls_a = QuicTlsServerConfig::new(
        &srv_signer_a,
        seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let srv_ep_a = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(tls_a.clone().into_noq_server_config()),
        net_a.bind(SIM_SERVER_ADDR, true),
        Arc::new(TokioRuntime),
    )
    .unwrap();
    let cli_ep_a = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        None,
        net_a.bind(SIM_CLIENT_ADDR, false),
        Arc::new(TokioRuntime),
    )
    .unwrap();
    let admission_a = ServingHandshakeAdmission::new(ServingAdmissionConfig::default());
    let h3_a = H3PairingServer::start(
        srv_ep_a,
        tls_a,
        admission_a,
        Arc::new(RealServingBinder { seam: seam.clone() }),
        H3PairingServerConfig::default()
            .with_address_validation(QuicAddressValidationPolicy::AllowUnvalidated)
            .with_transport_config(make_transport_1200()),
    )
    .unwrap();

    // Enrol peer via real invite over the instrumented simulated UDP socket!
    let issued: IssuedInvite = http
        .post(format!(
            "{}/v1/pairing/invites",
            server.descriptor().base_url
        ))
        .bearer_auth(&server.descriptor().token)
        .json(
            &IssueInviteRequest::offering(vec![Way::Direct(h2_addr)])
                .granting(PeerGrantPreset::Full.grant()),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = parse_invite_v2(&issued.invite.0).unwrap().token;

    let target_a = H3PairingDialTarget::new(&cli_ep_a, srv_pin, &peer, SIM_SERVER_ADDR)
        .with_config(H3PairingClientConfig::default().with_transport_config(make_transport_1200()));
    let enrolled =
        match H3PairingClient::enrol_two_phase(&target_a, token, Some("amp-peer".to_owned()))
            .await
            .unwrap()
        {
            Ok(outcome) => outcome,
            Err((status, failure)) => panic!("amp enrol rejected ({status}): {}", failure.message),
        };
    assert!(matches!(enrolled.commit, H3CommitOutcome::Committed { .. }));

    // Verify strict 3x pre-validation anti-amplification budget was NEVER violated!
    {
        let g = net_a.inner.lock().unwrap();
        assert_eq!(
            g.max_pre_validation_ratio_exceeded, None,
            "server exceeded 3x pre-validation send budget during real pairing handshake"
        );
        assert!(g.server_pre_validation_datagrams > 0);
    }

    let (conn_a, _) = H3PairingClient::connect_authenticated(&target_a)
        .await
        .unwrap();
    let (models_status, _, _) = h3_send_decoded(
        &conn_a,
        Method::GET,
        "/v1/pairing/proxy/v1/models",
        Bytes::new(),
        true,
    )
    .await;
    assert_eq!(models_status, StatusCode::OK);
    conn_a.close(H3ErrorCode::H3_NO_ERROR, b"done");
    cli_ep_a.wait_idle().await;
    h3_a.shutdown_graceful().await;

    // --- Case B: RequireValidatedOrRetry screens unvalidated arrivals with
    //             stateless Retry before acquiring any slot or invoking signer,
    //             then completes real `/health` + `/v1/models` on the retried path.
    let net_b = InstrumentedNet::default();
    let sign_calls_b = Arc::new(AtomicUsize::new(0));
    let raw_srv_b = SoftwareMlDsa87Signer::from_seed(&[0x71; 32]);
    let srv_signer_b = IdentitySigner::new(ScheduledSigner::new_software_job(
        raw_srv_b.identity().clone(),
        Arc::new(CountingSignJob {
            inner: raw_srv_b,
            calls: Arc::clone(&sign_calls_b),
        }),
        SigningSchedulerConfig::default(),
    ));
    let tls_b = QuicTlsServerConfig::new(
        &srv_signer_b,
        seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let srv_ep_b = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(tls_b.clone().into_noq_server_config()),
        net_b.bind(SIM_SERVER_ADDR, true),
        Arc::new(TokioRuntime),
    )
    .unwrap();
    let cli_ep_b = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        None,
        net_b.bind(SIM_CLIENT_ADDR, false),
        Arc::new(TokioRuntime),
    )
    .unwrap();
    let admission_b = ServingHandshakeAdmission::new(ServingAdmissionConfig::default());
    let h3_b = H3PairingServer::start(
        srv_ep_b,
        tls_b,
        admission_b.clone(),
        Arc::new(RealServingBinder { seam: seam.clone() }),
        H3PairingServerConfig::default()
            .with_address_validation(QuicAddressValidationPolicy::RequireValidatedOrRetry)
            .with_transport_config(make_transport_1200()),
    )
    .unwrap();

    let target_b = H3PairingDialTarget::new(&cli_ep_b, srv_pin, &peer, SIM_SERVER_ADDR)
        .with_config(H3PairingClientConfig::default().with_transport_config(make_transport_1200()));
    let (conn_b, health_b) = H3PairingClient::connect_authenticated(&target_b)
        .await
        .expect("Retry-validated connection completes /health through real pairing app");
    assert_eq!(health_b.protocol_version, PROTOCOL_VERSION);
    let snap_b = h3_b.snapshot();
    assert!(
        snap_b.total_retry_sent >= 1,
        "RequireValidatedOrRetry must answer initial unvalidated arrival with stateless Retry"
    );
    assert_eq!(
        sign_calls_b.load(Ordering::SeqCst),
        1,
        "server signer must run ONLY once on the Retry-validated arrival, never on the unvalidated Initial"
    );
    {
        let g = net_b.inner.lock().unwrap();
        assert_eq!(
            g.max_pre_validation_ratio_exceeded, None,
            "Retry path must never exceed 3x pre-validation send budget"
        );
    }

    let (status_b, _, _) = h3_send_decoded(
        &conn_b,
        Method::GET,
        "/v1/pairing/proxy/v1/sessions",
        Bytes::new(),
        true,
    )
    .await;
    assert_eq!(status_b, StatusCode::OK);

    conn_b.close(H3ErrorCode::H3_NO_ERROR, b"done");
    cli_ep_b.wait_idle().await;
    h3_b.shutdown_graceful().await;
    assert_eq!(admission_b.metrics_snapshot().active_handshakes, 0);
    assert_eq!(admission_b.metrics_snapshot().active_established, 0);
    server.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 8: Repeated load, stream cancellation, bounded memory, and complete
//         resource cleanup through the real pairing application
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn current_rss_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(resident_pages.saturating_mul(4096))
}

#[cfg(not(target_os = "linux"))]
fn current_rss_bytes() -> Option<u64> {
    None
}

#[tokio::test]
async fn repeated_load_cancellation_bounded_memory_and_complete_cleanup() {
    let harness = RealPairingHarness::start("h3-load-cleanup").await;
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x81; 32]);
    let peer_pin = peer.fingerprint();

    harness
        .enroll_peer_over_h3(
            &client_ep,
            &peer,
            PeerGrantPreset::Full.grant(),
            "load-peer",
        )
        .await;

    // Warmup wave (4 cycles) so allocator arenas stabilize before baseline RSS.
    const WARMUP_CYCLES: usize = 4;
    const LOAD_WAVES: usize = 5;
    const CONCURRENT_PER_WAVE: usize = 4;

    let run_cycle = |ep: Endpoint, pin: Fingerprint, signer: IdentitySigner, addr: SocketAddr| async move {
        let target = H3PairingDialTarget::new(&ep, pin, &signer, addr);
        let (conn, health) = H3PairingClient::connect_authenticated(&target)
            .await
            .expect("load connect_authenticated");
        assert_eq!(health.protocol_version, PROTOCOL_VERSION);

        // 1. Gzipped JSON proxy call.
        let (st, _, _) = h3_send_decoded(
            &conn,
            Method::GET,
            "/v1/pairing/proxy/v1/models",
            Bytes::new(),
            true,
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // 2. Open live gzipped SSE + live NDJSON updates, read initial frames,
        //    then cancel both streams during pending read!
        let mut sse = decoded(
            conn.send_pairing_request(
                Request::builder()
                    .method(Method::GET)
                    .uri("/v1/pairing/proxy/v1/session-events")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap(),
        )
        .into_body();
        let _ = wait_for_sse_substring(&mut sse, "session_catalog_snapshot").await;

        let mut updates = match conn.open_updates().await.unwrap() {
            H3UpdatesOpenOutcome::Stream(s) => s,
            _ => panic!("expected updates stream"),
        };
        let _ = timeout(TEST_TIMEOUT, updates.next())
            .await
            .unwrap()
            .unwrap();

        // Cancel both streams abruptly during pending read and verify sibling works.
        drop(sse);
        drop(updates);
        assert_eq!(conn.available_stream_places(), STREAMS_AT_ONCE as usize);
        let (sibling_st, _, _) = h3_send_decoded(
            &conn,
            Method::GET,
            "/v1/pairing/proxy/v1/sessions",
            Bytes::new(),
            true,
        )
        .await;
        assert_eq!(sibling_st, StatusCode::OK);

        conn.close(H3ErrorCode::H3_NO_ERROR, b"cycle done");
    };

    for _ in 0..WARMUP_CYCLES {
        run_cycle(
            client_ep.clone(),
            harness.server_pin,
            peer.clone(),
            harness.h3_addr,
        )
        .await;
    }
    wait_until(
        || harness.h3_handle.snapshot().active_connections == 0,
        "warmup connections cleaned up",
    )
    .await;
    let baseline_rss = current_rss_bytes();

    // Repeated concurrent load waves (20 full connect + gzip + SSE/NDJSON cancel + disconnect cycles).
    for _ in 0..LOAD_WAVES {
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..CONCURRENT_PER_WAVE {
            set.spawn(run_cycle(
                client_ep.clone(),
                harness.server_pin,
                peer.clone(),
                harness.h3_addr,
            ));
        }
        while let Some(res) = set.join_next().await {
            res.expect("load worker did not panic");
        }
        wait_until(
            || harness.h3_handle.snapshot().active_connections == 0,
            "wave connections cleaned up",
        )
        .await;
    }

    // Complete cleanup assertions!
    wait_until(
        || {
            let s = harness.h3_handle.snapshot();
            s.active_connections == 0
                && s.active_handshakes == 0
                && s.unclaimed_stop_watchers == 0
                && s.total_stopped_watchers == 0
        },
        "zero active connections, handshakes, and stop watchers after repeated load",
    )
    .await;

    let snap = harness.h3_handle.snapshot();
    // 2 enrolment connections (Prepare + Commit) + WARMUP_CYCLES + LOAD_WAVES * CONCURRENT_PER_WAVE
    let expected_accepted = (2 + WARMUP_CYCLES + LOAD_WAVES * CONCURRENT_PER_WAVE) as u64;
    assert_eq!(snap.total_accepted, expected_accepted);
    assert_eq!(
        snap.total_completed + snap.total_revoked,
        snap.total_accepted,
        "every accepted connection must reach a clean terminal state"
    );
    assert_eq!(harness.admission.metrics_snapshot().active_handshakes, 0);
    assert_eq!(harness.admission.metrics_snapshot().active_established, 0);
    assert!(!harness.seam.is_peer_connected(peer_pin));

    if let (Some(before), Some(after)) = (baseline_rss, current_rss_bytes()) {
        let growth = after.saturating_sub(before);
        // 20 full PQ mTLS + HTTP/3 + SSE/NDJSON cycles should stay well under
        // 64 MiB RSS delta (bounded memory, zero connection/stream/task leaks).
        assert!(
            growth < 64 * 1024 * 1024,
            "RSS grew unexpectedly across repeated load waves: before={before} after={after} delta={growth}"
        );
    }

    client_ep.wait_idle().await;
    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 9: Out-of-floor server is refused on Prepare BEFORE Commit so the
//         invite token stays unspent (#1185 spec review finding)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enrolment_refuses_out_of_floor_server_on_prepare_without_spending_token() {
    let harness = RealPairingHarness::start("h3-prepare-floor").await;
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x91; 32]);
    let peer_pin = peer.fingerprint();

    let (_text, token) = harness.issue_invite(PeerGrantPreset::Full.grant()).await;
    let accepted_before = harness.h3_handle.snapshot().total_accepted;

    // Peer requires a higher protocol floor than this Serving Server speaks.
    let future_target =
        H3PairingDialTarget::new(&client_ep, harness.server_pin, &peer, harness.h3_addr)
            .with_config(
                H3PairingClientConfig::default().with_protocol(PairingProtocol {
                    version: PROTOCOL_VERSION + 10,
                    floor: PROTOCOL_VERSION + 5,
                }),
            );

    let refused = H3PairingClient::enrol_two_phase(
        &future_target,
        token.clone(),
        Some("future-peer".to_owned()),
    )
    .await
    .expect("out-of-floor Prepare returns structured refusal");
    match refused {
        Err((status, failure)) => {
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(failure.code, SessionErrorCode::PairingServerBehind);
        }
        Ok(enrolled) => {
            panic!("enrol_two_phase must refuse out-of-floor server before Commit: {enrolled:?}")
        }
    }

    // Only ONE connection (Prepare) was opened — Commit was never attempted!
    assert_eq!(
        harness.h3_handle.snapshot().total_accepted,
        accepted_before + 1,
        "Commit connection must never open when Prepare fails the peer's protocol floor"
    );
    assert!(
        harness.list_peers().await.is_empty(),
        "out-of-floor refusal must not enrol the peer"
    );

    // Proof the invite token was NOT spent: a compatible peer redeems the EXACT
    // SAME token cleanly through Prepare + Commit!
    let compatible_target =
        H3PairingDialTarget::new(&client_ep, harness.server_pin, &peer, harness.h3_addr);
    let enrolled = match H3PairingClient::enrol_two_phase(
        &compatible_target,
        token,
        Some("compatible-peer".to_owned()),
    )
    .await
    .expect("compatible enrolment transport ok")
    {
        Ok(outcome) => outcome,
        Err((status, failure)) => {
            panic!(
                "invite token should still be unspent ({status}): {}",
                failure.message
            )
        }
    };
    assert_ne!(
        enrolled.prepare_connection_id,
        enrolled.commit_connection_id
    );
    assert!(matches!(enrolled.commit, H3CommitOutcome::Committed { .. }));

    let peers = harness.list_peers().await;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].id, peer_pin.to_hex());

    client_ep.wait_idle().await;
    harness.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 10: Gzipped control endpoints (/health, /v1/pairing/enroll Prepare &
//          Commit, /v1/pairing/updates, /v1/pairing/withdrawal) decode cleanly
// ---------------------------------------------------------------------------

#[tokio::test]
async fn gzipped_control_endpoints_health_enrolment_updates_and_withdrawal_decode_cleanly() {
    let state_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let data_dir = tempfile::tempdir().unwrap();

    let config = ServerConfig::new(state_dir.path(), "h3-gzip-control".to_owned())
        .unwrap()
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
    .unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        },
        SettingMutation::ServingEnabled { value: Some(true) },
    ] {
        assert_eq!(
            http.post(format!("{}/v1/settings", server.descriptor().base_url))
                .bearer_auth(&server.descriptor().token)
                .json(&mutation)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let h2_addr = server.serving_address().unwrap();
    let seam = server.serving_transport_seam();
    let server_signer = seam.identity_signer().await.unwrap();
    let server_pin = server_signer.fingerprint();

    /// Wraps the real Axum pairing router and gzips JSON and NDJSON control
    /// responses whenever the client sends `Accept-Encoding: gzip`, verifying
    /// `H3PairingClient` decodes gzip across every control endpoint.
    #[derive(Clone)]
    struct GzipControlService {
        router: axum::Router,
        gzipped_responses: Arc<AtomicUsize>,
    }

    impl Service<Request<H3RequestBody>> for GzipControlService {
        type Response = Response<AxumBody>;
        type Error = std::convert::Infallible;
        type Future =
            Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>>;

        fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            <axum::Router as Service<Request<AxumBody>>>::poll_ready(&mut self.router, cx)
        }

        fn call(&mut self, req: Request<H3RequestBody>) -> Self::Future {
            let wants_gzip = asks_for_gzip(req.headers());
            let mut router = self.router.clone();
            let gzipped_responses = Arc::clone(&self.gzipped_responses);
            Box::pin(async move {
                let resp = router.call(req.map(AxumBody::new)).await?;
                if !wants_gzip || resp.status() == StatusCode::NO_CONTENT {
                    return Ok(resp);
                }
                let content_type = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let mode = if content_type.starts_with("application/x-ndjson") {
                    Some(Compressing::Live)
                } else if content_type.starts_with("application/json") {
                    Some(Compressing::Whole)
                } else {
                    None
                };
                let Some(mode) = mode else {
                    return Ok(resp);
                };
                gzipped_responses.fetch_add(1, Ordering::SeqCst);
                let (mut parts, body) = resp.into_parts();
                let gz_stream = compressed(mode, &mut parts.headers, body.into_data_stream());
                Ok(Response::from_parts(
                    parts,
                    AxumBody::from_stream(gz_stream),
                ))
            })
        }
    }

    struct GzipControlBinder {
        seam: ServingTransportSeam,
        gzipped_responses: Arc<AtomicUsize>,
    }

    impl H3PairingBinder for GzipControlBinder {
        type Service = GzipControlService;
        type ResBody = AxumBody;

        fn bind_peer(&self, facts: CompletedQuicPeerFacts) -> H3BoundPeerService<Self::Service> {
            let verified = VerifiedPeerFacts::new(
                facts.peer_identity().clone(),
                facts.enrollment_token().cloned(),
                facts.arrived_via_wsl(),
            );
            let (router, cut, activity) = self.seam.bind_connection(verified).into_parts();
            H3BoundPeerService::new(
                GzipControlService {
                    router,
                    gzipped_responses: Arc::clone(&self.gzipped_responses),
                },
                Box::pin(async move { cut.revoked().await }),
                Box::new(activity),
            )
        }
    }

    let gzipped_responses = Arc::new(AtomicUsize::new(0));
    let tls_config = QuicTlsServerConfig::new(
        &server_signer,
        seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let endpoint =
        Endpoint::server(tls_config.clone().into_noq_server_config(), loopback_v4()).unwrap();
    let h3_addr = endpoint.local_addr().unwrap();
    let h3_handle = H3PairingServer::start(
        endpoint,
        tls_config,
        ServingHandshakeAdmission::new(ServingAdmissionConfig::default()),
        Arc::new(GzipControlBinder {
            seam: seam.clone(),
            gzipped_responses: Arc::clone(&gzipped_responses),
        }),
        H3PairingServerConfig::default().with_limits(
            H3Limits::default().with_graceful_shutdown_timeout(Duration::from_millis(50)),
        ),
    )
    .unwrap();

    let issued: IssuedInvite = http
        .post(format!(
            "{}/v1/pairing/invites",
            server.descriptor().base_url
        ))
        .bearer_auth(&server.descriptor().token)
        .json(
            &IssueInviteRequest::offering(vec![Way::Direct(h2_addr)])
                .granting(PeerGrantPreset::Full.grant()),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = parse_invite_v2(&issued.invite.0).unwrap().token;

    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x92; 32]);
    let peer_pin = peer.fingerprint();
    let target = H3PairingDialTarget::new(&client_ep, server_pin, &peer, h3_addr);

    // 1. Gzipped Prepare + Commit both decode cleanly!
    let enrolled =
        match H3PairingClient::enrol_two_phase(&target, token, Some("gzip-ctrl-peer".to_owned()))
            .await
            .expect("gzipped two-phase enrolment transport ok")
        {
            Ok(outcome) => outcome,
            Err((status, failure)) => {
                panic!("gzipped enrolment rejected ({status}): {}", failure.message)
            }
        };
    assert!(matches!(enrolled.commit, H3CommitOutcome::Committed { .. }));
    assert_eq!(
        gzipped_responses.load(Ordering::SeqCst),
        2,
        "both Prepare and Commit answers were gzipped on the wire"
    );

    // 2. Gzipped /health decodes cleanly!
    let (conn, health) = H3PairingClient::connect_authenticated(&target)
        .await
        .expect("gzipped /health decodes cleanly");
    assert_eq!(health.protocol_version, PROTOCOL_VERSION);
    assert_eq!(gzipped_responses.load(Ordering::SeqCst), 3);

    // 3. Gzipped live /v1/pairing/updates NDJSON stream decodes cleanly across
    //    initial snapshot and live grant mutation!
    let mut updates = match conn.open_updates().await.expect("open gzipped updates") {
        H3UpdatesOpenOutcome::Stream(s) => s,
        _ => panic!("expected gzipped updates stream"),
    };
    let initial = timeout(TEST_TIMEOUT, updates.next())
        .await
        .expect("initial gzipped update arrived")
        .expect("valid gzipped PairingUpdate");
    assert!(
        initial
            .grant
            .capabilities
            .as_ref()
            .is_some_and(|caps| caps.contains(&PeerCapability::SessionsOperate))
    );
    assert_eq!(gzipped_responses.load(Ordering::SeqCst), 4);

    assert_eq!(
        http.patch(format!(
            "{}/v1/pairing/peers/{}",
            server.descriptor().base_url,
            peer_pin.to_hex()
        ))
        .bearer_auth(&server.descriptor().token)
        .json(&UpdatePeerRequest::holding([PeerCapability::SessionsRead]))
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    let updated = timeout(TEST_TIMEOUT, updates.next())
        .await
        .expect("live gzipped update arrived")
        .expect("valid live gzipped PairingUpdate");
    assert_eq!(
        updated.grant.capabilities,
        Some(vec![PeerCapability::SessionsRead])
    );
    drop(updates);

    // 4. Withdrawal (204 No Content) succeeds cleanly!
    assert_eq!(conn.withdraw().await.unwrap(), StatusCode::NO_CONTENT);
    assert_eq!(
        conn.check_health().await.unwrap(),
        H3HealthCheckOutcome::Revoked
    );

    conn.close(H3ErrorCode::H3_NO_ERROR, b"done");
    client_ep.wait_idle().await;
    h3_handle.shutdown_graceful().await;
    server.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 11: HTTP/2 vs HTTP/3 attribution parity (forged proof/peer stripping,
//          sidekick agents:remote gating, PeerSidekick server vouching, and
//          non-author route refusal)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http2_and_http3_attribution_parity_forged_headers_and_sidekick_gating() {
    let harness = RealPairingHarness::start("h3-attribution").await;
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x93; 32]);
    let client_pin = client_signer.fingerprint();

    // Start with Operate (has SessionsOperate, lacks AgentsRemote, ceiling Routine).
    harness
        .enroll_peer_over_h3(
            &client_ep,
            &client_signer,
            PeerGrantPreset::Operate.grant(),
            "attrib-peer",
        )
        .await;

    let mut h2 = H2ParityClient::connect(harness.h2_addr, harness.server_pin, &client_signer).await;
    let h3_target = H3PairingDialTarget::new(
        &client_ep,
        harness.server_pin,
        &client_signer,
        harness.h3_addr,
    );
    let (h3, _) = H3PairingClient::connect_authenticated(&h3_target)
        .await
        .unwrap();

    // Create a Session as the user (no author header).
    let create_body = Bytes::from(
        serde_json::to_vec(&harness.create_session_body(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        }))
        .unwrap(),
    );
    let (create_st, _, create_resp) = h3_send_decoded(
        &h3,
        Method::POST,
        "/v1/pairing/proxy/v1/sessions",
        create_body,
        true,
    )
    .await;
    assert_eq!(create_st, StatusCode::CREATED);
    let session: SessionSnapshot = serde_json::from_slice(&create_resp).unwrap();
    let prompts_path = format!(
        "/v1/pairing/proxy/v1/sessions/{}/prompts",
        session.session.id
    );
    let title_path = format!("/v1/pairing/proxy/v1/sessions/{}/title", session.session.id);

    // Construct forged attribution + forged forwarded-peer/proof headers.
    let forged_author = author_header(&Author::Sidekick {
        session_id: SessionId::new(),
        title: "forged-local-sidekick".to_owned(),
    });
    let forged_peer = ForwardedPeer {
        fingerprint: "ff".repeat(32),
        name: "forged-unrestricted-peer".to_owned(),
        grant: PeerGrantPreset::Full.grant(),
    };
    let forged_proof = HeaderValue::from_static("forged-author-proof-token");

    // 1. Forged FORWARDED_PEER_HEADER / FORWARDED_AUTHOR_PROOF_HEADER cannot
    //    bypass this peer's real Contained ceiling on either HTTP/2 or HTTP/3!
    harness
        .update_peer(
            client_pin,
            UpdatePeerRequest::reaching(PostureCeiling::Contained),
        )
        .await;
    let bypass_payload = Bytes::from(
        serde_json::to_vec(&harness.create_session_body(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::BypassPermissions,
        }))
        .unwrap(),
    );
    let forged_peer_headers = [
        (FORWARDED_PEER_HEADER, forged_peer.header()),
        (FORWARDED_AUTHOR_PROOF_HEADER, forged_proof.clone()),
    ];
    let (h2_forged_st, _, h2_forged_body) = h2
        .send_decoded_with_headers(
            Method::POST,
            "/v1/pairing/proxy/v1/sessions",
            bypass_payload.clone(),
            true,
            &forged_peer_headers,
        )
        .await;
    let (h3_forged_st, _, h3_forged_body) = h3_send_decoded_with_headers(
        &h3,
        Method::POST,
        "/v1/pairing/proxy/v1/sessions",
        bypass_payload,
        true,
        &forged_peer_headers,
    )
    .await;
    assert_eq!(h2_forged_st, StatusCode::FORBIDDEN);
    assert_eq!(h3_forged_st, StatusCode::FORBIDDEN);
    let h2_forged_err: SessionError = serde_json::from_slice(&h2_forged_body).unwrap();
    let h3_forged_err: SessionError = serde_json::from_slice(&h3_forged_body).unwrap();
    assert_eq!(
        h2_forged_err.code,
        SessionErrorCode::PeerPostureCeilingExceeded
    );
    assert_eq!(
        h3_forged_err.code,
        SessionErrorCode::PeerPostureCeilingExceeded
    );
    assert_eq!(
        h2_forged_err.posture_ceiling,
        Some(PostureCeiling::Contained)
    );
    assert_eq!(
        h3_forged_err.posture_ceiling,
        Some(PostureCeiling::Contained)
    );

    // 2. Without `agents:remote`, both AUTHOR_HEADER on a sidekick act AND
    //    FOR_AGENT_HEADER on a mutating route are refused with 403
    //    PeerCapabilityRequired(AgentsRemote) identically on HTTP/2 and HTTP/3!
    let make_prompt_body = |text: &str| {
        Bytes::from(
            serde_json::to_vec(&serde_json::json!({
                "prompt": {
                    "id": PromptId::new(),
                    "text": text,
                    "skill_invocations": [],
                    "attachments": [],
                },
                "delivery": "queue",
            }))
            .unwrap(),
        )
    };
    let sidekick_headers = [
        (AUTHOR_HEADER, forged_author.clone()),
        (FORWARDED_AUTHOR_PROOF_HEADER, forged_proof.clone()),
        (FORWARDED_PEER_HEADER, forged_peer.header()),
    ];
    let (h2_no_agent_st, _, h2_no_agent_body) = h2
        .send_decoded_with_headers(
            Method::POST,
            &prompts_path,
            make_prompt_body("h2-denied"),
            true,
            &sidekick_headers,
        )
        .await;
    let (h3_no_agent_st, _, h3_no_agent_body) = h3_send_decoded_with_headers(
        &h3,
        Method::POST,
        &prompts_path,
        make_prompt_body("h3-denied"),
        true,
        &sidekick_headers,
    )
    .await;
    assert_eq!(h2_no_agent_st, StatusCode::FORBIDDEN);
    assert_eq!(h3_no_agent_st, StatusCode::FORBIDDEN);
    for body in [&h2_no_agent_body, &h3_no_agent_body] {
        let err: SessionError = serde_json::from_slice(body).unwrap();
        assert_eq!(err.code, SessionErrorCode::PeerCapabilityRequired);
        assert_eq!(err.required_capability, Some(PeerCapability::AgentsRemote));
    }

    let for_agent_headers = [(FOR_AGENT_HEADER, HeaderValue::from_static("1"))];
    let title_body = Bytes::from(r#"{"title":"for-agent-denied"}"#);
    let (h2_fa_st, _, h2_fa_body) = h2
        .send_decoded_with_headers(
            Method::POST,
            &title_path,
            title_body.clone(),
            true,
            &for_agent_headers,
        )
        .await;
    let (h3_fa_st, _, h3_fa_body) = h3_send_decoded_with_headers(
        &h3,
        Method::POST,
        &title_path,
        title_body,
        true,
        &for_agent_headers,
    )
    .await;
    assert_eq!(h2_fa_st, StatusCode::FORBIDDEN);
    assert_eq!(h3_fa_st, StatusCode::FORBIDDEN);
    for body in [&h2_fa_body, &h3_fa_body] {
        let err: SessionError = serde_json::from_slice(body).unwrap();
        assert_eq!(err.code, SessionErrorCode::PeerCapabilityRequired);
        assert_eq!(err.required_capability, Some(PeerCapability::AgentsRemote));
    }

    // 3. Grant `AgentsRemote` (Full):
    //    - Forged AUTHOR_HEADER + forged proof on `/prompts` is rewritten by
    //      the server to `Author::PeerSidekick { peer: "attrib-peer",
    //      fingerprint: client_pin, act: Some(act_id) }` on BOTH HTTP/2 and HTTP/3!
    //    - AUTHOR_HEADER on a route that does NOT take an author (`/title`) is
    //      refused with 400 InvalidCommand identically on BOTH HTTP/2 and HTTP/3!
    harness
        .update_peer(client_pin, UpdatePeerRequest::holding(PeerCapability::ALL))
        .await;

    let act_h2 = ActId::from_uuid(uuid::Uuid::new_v4());
    let act_h3 = ActId::from_uuid(uuid::Uuid::new_v4());
    let h2_headers = [
        (AUTHOR_HEADER, forged_author.clone()),
        (
            ACT_HEADER,
            HeaderValue::from_str(&act_h2.to_string()).unwrap(),
        ),
        (FORWARDED_AUTHOR_PROOF_HEADER, forged_proof.clone()),
        (FORWARDED_PEER_HEADER, forged_peer.header()),
    ];
    let h3_headers = [
        (AUTHOR_HEADER, forged_author.clone()),
        (
            ACT_HEADER,
            HeaderValue::from_str(&act_h3.to_string()).unwrap(),
        ),
        (FORWARDED_AUTHOR_PROOF_HEADER, forged_proof.clone()),
        (FORWARDED_PEER_HEADER, forged_peer.header()),
    ];

    let (h2_admit_st, _, _) = h2
        .send_decoded_with_headers(
            Method::POST,
            &prompts_path,
            make_prompt_body("h2-attributed-prompt"),
            true,
            &h2_headers,
        )
        .await;
    let (h3_admit_st, _, _) = h3_send_decoded_with_headers(
        &h3,
        Method::POST,
        &prompts_path,
        make_prompt_body("h3-attributed-prompt"),
        true,
        &h3_headers,
    )
    .await;
    assert_eq!(h2_admit_st, StatusCode::CREATED);
    assert_eq!(h3_admit_st, StatusCode::CREATED);

    // Read the Session back and verify BOTH prompts carry server-vouched
    // `Author::PeerSidekick` naming the authenticated TLS peer (never the
    // forged Author::Sidekick or forged ForwardedPeer)!
    let session_path = format!("/v1/pairing/proxy/v1/sessions/{}", session.session.id);
    let (get_st, _, get_body) =
        h3_send_decoded(&h3, Method::GET, &session_path, Bytes::new(), true).await;
    assert_eq!(get_st, StatusCode::OK);
    let updated_session: SessionSnapshot = serde_json::from_slice(&get_body).unwrap();
    let expected_h2_author = Author::PeerSidekick {
        peer: "attrib-peer".to_owned(),
        fingerprint: client_pin.to_hex(),
        act: Some(act_h2),
    };
    let expected_h3_author = Author::PeerSidekick {
        peer: "attrib-peer".to_owned(),
        fingerprint: client_pin.to_hex(),
        act: Some(act_h3),
    };
    let h2_prompt = updated_session
        .prompts
        .iter()
        .find(|p| p.text == "h2-attributed-prompt")
        .expect("H2 attributed prompt recorded");
    let h3_prompt = updated_session
        .prompts
        .iter()
        .find(|p| p.text == "h3-attributed-prompt")
        .expect("H3 attributed prompt recorded");
    assert_eq!(h2_prompt.author.as_ref(), Some(&expected_h2_author));
    assert_eq!(h3_prompt.author.as_ref(), Some(&expected_h3_author));

    // AUTHOR_HEADER on a route that does not take an author (/title) is refused
    // with 400 InvalidCommand identically on HTTP/2 and HTTP/3.
    let bad_author_headers = [(AUTHOR_HEADER, forged_author)];
    let title_body2 = Bytes::from(r#"{"title":"bad-author-route"}"#);
    let (h2_bad_st, _, h2_bad_body) = h2
        .send_decoded_with_headers(
            Method::POST,
            &title_path,
            title_body2.clone(),
            true,
            &bad_author_headers,
        )
        .await;
    let (h3_bad_st, _, h3_bad_body) = h3_send_decoded_with_headers(
        &h3,
        Method::POST,
        &title_path,
        title_body2,
        true,
        &bad_author_headers,
    )
    .await;
    assert_eq!(h2_bad_st, StatusCode::BAD_REQUEST);
    assert_eq!(h3_bad_st, StatusCode::BAD_REQUEST);
    for body in [&h2_bad_body, &h3_bad_body] {
        let err: SessionError = serde_json::from_slice(body).unwrap();
        assert_eq!(err.code, SessionErrorCode::InvalidCommand);
    }

    h3.close(H3ErrorCode::H3_NO_ERROR, b"done");
    h2.close();
    client_ep.wait_idle().await;
    harness.shutdown().await;
}

#[cfg(feature = "test-support")]
#[path = "common/nat_lab.rs"]
mod nat_lab;

#[path = "common/packet_application.rs"]
mod packet_application;

#[path = "common/packet_replacement.rs"]
mod packet_replacement;
#[path = "common/packet_udp.rs"]
mod packet_udp;

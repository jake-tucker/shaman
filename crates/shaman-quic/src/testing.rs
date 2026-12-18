//! Narrow verification and test harness helpers enabled only under the
//! `test-support` feature (never compiled into shipping binaries).
//!
//! Keeps `shaman-quic`'s production public API free of raw `noq` / `noq-proto`
//! crate re-exports while letting workspace verification harnesses establish
//! real loopback multipath pairs and drive real `noq-proto` pre-validation
//! 3× anti-amplification budgets deterministically.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroUsize,
    sync::Arc,
    task::{Context, Waker},
    time::{Duration, Instant},
};

use bytes::BytesMut;
use noq::{Connection, Endpoint, ServerConfig};
use noq_proto::{
    ClientConfig as ProtoClientConfig, Connection as ProtoConnection, DatagramEvent,
    Endpoint as ProtoEndpoint, EndpointConfig as ProtoEndpointConfig, FourTuple, PathId,
    PreValidationBudget, ServerConfig as ProtoServerConfig, TransportConfig,
};
use shaman_identity::{CanonicalIdentity, Fingerprint, IdentitySigner};
use shaman_pairing::{SERVING_IDENTITY_NAME, invite_v2::InviteToken, pq::ClientEligibility};

use crate::{
    H3Limits, MultipathConfig, QuicCipherSuitePolicy, QuicOpeningFlightPadding, QuicPinnedClient,
    QuicTlsServerConfig,
};

/// Binds an isolated UDP client [`noq::Endpoint`] on `bind_addr` for
/// verification harnesses targeting [`crate::H3PairingClient`].
pub fn bind_udp_client_endpoint(bind_addr: SocketAddr) -> std::io::Result<Endpoint> {
    Endpoint::client(bind_addr)
}

/// Extracts a 32-byte RFC 5705 TLS exporter marker from an established QUIC
/// connection to prove whether two observations share the exact same QUIC
/// connection or opened a fresh one.
pub fn tls_exporter_marker(conn: &Connection) -> Result<[u8; 32], String> {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, b"EXPORTER-shaman-phase2-verify", b"")
        .map_err(|_| "TLS exporter unavailable on QUIC connection".to_owned())?;
    Ok(out)
}

#[derive(Debug)]
struct AdmitOne(Fingerprint);

impl ClientEligibility for AdmitOne {
    fn is_eligible(&self, identity: &CanonicalIdentity, _token: Option<&InviteToken>) -> bool {
        identity.fingerprint() == self.0
    }
}

/// Bound client and server loopback UDP endpoints configured for Shaman's
/// post-quantum mutual TLS 1.3 multipath transport.
pub struct MultipathTestEndpoints {
    client_endpoint: Endpoint,
    server_endpoint: Endpoint,
}

/// Established multipath QUIC connection pair with verified matching TLS
/// exporter and endpoint lifetime guards.
pub struct EstablishedMultipathPair {
    pub _client_endpoint: Endpoint,
    pub _server_endpoint: Endpoint,
    pub client_conn: Connection,
    pub server_conn: Connection,
    pub exporter: [u8; 32],
}

impl MultipathTestEndpoints {
    /// Binds client and server UDP endpoints on `127.0.0.1:0` configured with
    /// `mp_cfg`, `h3_limits`, and Shaman's 256-bit PQ mutual TLS 1.3 policy.
    pub fn bind(
        server_signer: &IdentitySigner,
        client_signer: &IdentitySigner,
        mp_cfg: &MultipathConfig,
        h3_limits: H3Limits,
    ) -> Result<Self, String> {
        let policy = QuicCipherSuitePolicy::Standard;
        let pinned =
            QuicPinnedClient::new(server_signer.fingerprint(), client_signer, None, policy)
                .map_err(|e| format!("QuicPinnedClient: {e}"))?;
        let attempt = pinned
            .for_attempt()
            .map_err(|e| format!("QuicPinnedClient::for_attempt: {e}"))?;
        let mut client_transport = mp_cfg.build_client_transport();
        h3_limits
            .apply_to_transport_config(&mut client_transport)
            .map_err(|e| format!("client H3Limits: {e}"))?;
        client_transport
            .initial_mtu(1200)
            .min_mtu(1200)
            .mtu_discovery_config(None)
            .enable_segmentation_offload(false);
        let (client_cfg, _) =
            attempt.into_noq_client_config_with_transport(Some(Arc::new(client_transport)));

        let server_tls = QuicTlsServerConfig::new(
            server_signer,
            Arc::new(AdmitOne(client_signer.fingerprint())),
            policy,
        )
        .map_err(|e| format!("QuicTlsServerConfig: {e}"))?;
        let mut server_transport = mp_cfg.build_server_transport();
        h3_limits
            .apply_to_transport_config(&mut server_transport)
            .map_err(|e| format!("server H3Limits: {e}"))?;
        server_transport
            .initial_mtu(1200)
            .min_mtu(1200)
            .mtu_discovery_config(None)
            .enable_segmentation_offload(false);
        let server_cfg: ServerConfig =
            server_tls.into_noq_server_config_with_transport(Some(Arc::new(server_transport)));

        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let client_endpoint =
            Endpoint::client(loopback).map_err(|e| format!("bind client endpoint: {e}"))?;
        client_endpoint.set_default_client_config(client_cfg);
        let server_endpoint = Endpoint::server(server_cfg, loopback)
            .map_err(|e| format!("bind server endpoint: {e}"))?;
        Ok(Self {
            client_endpoint,
            server_endpoint,
        })
    }

    pub fn client_addr(&self) -> Result<SocketAddr, String> {
        self.client_endpoint
            .local_addr()
            .map_err(|e| format!("client local_addr: {e}"))
    }

    pub fn server_addr(&self) -> Result<SocketAddr, String> {
        self.server_endpoint
            .local_addr()
            .map_err(|e| format!("server local_addr: {e}"))
    }

    /// Completes the PQ mTLS 1.3 multipath handshake through `initial_route_addr`
    /// and waits for initial replacement-path CID capacity.
    pub async fn establish(
        self,
        initial_route_addr: SocketAddr,
        op_timeout: Duration,
    ) -> Result<EstablishedMultipathPair, String> {
        let dial = self
            .client_endpoint
            .connect(initial_route_addr, SERVING_IDENTITY_NAME)
            .map_err(|e| format!("client connect: {e}"))?;
        let accept = async {
            let incoming = self
                .server_endpoint
                .accept()
                .await
                .ok_or_else(|| "server endpoint closed".to_owned())?;
            incoming
                .accept()
                .map_err(|e| format!("incoming accept: {e}"))?
                .await
                .map_err(|e| format!("server handshake: {e}"))
        };
        let (client_res, server_res) = tokio::time::timeout(op_timeout, async {
            tokio::join!(
                async { dial.await.map_err(|e| format!("client handshake: {e}")) },
                accept
            )
        })
        .await
        .map_err(|_| "multipath handshake timeout".to_owned())?;
        let client_conn = client_res?;
        let server_conn = server_res?;
        client_conn
            .handshake_confirmed()
            .await
            .map_err(|e| format!("handshake_confirmed: {e}"))?;
        if !client_conn.is_multipath_enabled() || !server_conn.is_multipath_enabled() {
            return Err("multipath was not negotiated".to_owned());
        }
        let exporter = tls_exporter_marker(&client_conn)?;
        if exporter != tls_exporter_marker(&server_conn)? {
            return Err("TLS exporter mismatch across endpoints".to_owned());
        }
        let ready_deadline = Instant::now() + Duration::from_secs(2);
        while !client_conn
            .multipath_capacity()
            .is_some_and(|c| c.usable_replacement_paths == c.remaining_path_ids)
        {
            if Instant::now() >= ready_deadline {
                return Err("initial multipath CID capacity did not arrive in time".to_owned());
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        Ok(EstablishedMultipathPair {
            _client_endpoint: self.client_endpoint,
            _server_endpoint: self.server_endpoint,
            client_conn,
            server_conn,
            exporter,
        })
    }
}

/// Summary returned by [`PreValidationSimFixture::run_seed`].
#[derive(Clone, Copy, Debug)]
pub struct PreValidationAudit {
    pub opening_datagrams: usize,
    pub delivered_datagrams: usize,
    pub eligible_recvd_bytes: u64,
    pub pre_validation_sent_bytes: u64,
    pub max_allowed_bytes: u64,
    pub failed_send_released_bytes: u64,
}

/// Reusable in-memory `noq-proto` fixture for deterministic seeded verification
/// of Shaman's 3× pre-validation send budget under loss, reordering,
/// asymmetric one-way drop, and failed-send reservation release.
pub struct PreValidationSimFixture {
    client_pinned: QuicPinnedClient,
    server_cfg: Arc<ProtoServerConfig>,
    transport: Arc<TransportConfig>,
    cached_opening_flight: Vec<Vec<u8>>,
}

impl PreValidationSimFixture {
    /// Builds a reusable real PQ `noq-proto` fixture and captures a genuine
    /// 3-datagram 1,200-byte PQ `ClientHello` opening flight.
    pub fn new(
        client_signer: &IdentitySigner,
        server_signer: &IdentitySigner,
    ) -> Result<Self, String> {
        let mut transport = TransportConfig::default();
        transport
            .initial_mtu(1200)
            .min_mtu(1200)
            .mtu_discovery_config(None)
            .enable_segmentation_offload(false)
            .initial_rtt(Duration::from_millis(20));
        let transport = Arc::new(transport);

        let client_pinned = QuicPinnedClient::new(
            server_signer.fingerprint(),
            client_signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .map_err(|e| format!("QuicPinnedClient: {e}"))?
        .with_opening_flight_padding(QuicOpeningFlightPadding::TargetThreeDatagrams);

        let server_tls = QuicTlsServerConfig::new(
            server_signer,
            Arc::new(AdmitOne(client_signer.fingerprint())),
            QuicCipherSuitePolicy::Standard,
        )
        .map_err(|e| format!("QuicTlsServerConfig: {e}"))?;
        let mut server_cfg = ProtoServerConfig::with_crypto(Arc::new(server_tls));
        server_cfg.transport_config(Arc::clone(&transport));

        let cached_opening_flight = Self::generate_opening_flight(&client_pinned, &transport)?;
        if cached_opening_flight.len() != 3 || cached_opening_flight.iter().any(|d| d.len() != 1200)
        {
            return Err(format!(
                "expected 3x1200 opening datagrams, got {:?}",
                cached_opening_flight
                    .iter()
                    .map(Vec::len)
                    .collect::<Vec<_>>()
            ));
        }

        Ok(Self {
            client_pinned,
            server_cfg: Arc::new(server_cfg),
            transport,
            cached_opening_flight,
        })
    }

    fn generate_opening_flight(
        client_pinned: &QuicPinnedClient,
        transport: &Arc<TransportConfig>,
    ) -> Result<Vec<Vec<u8>>, String> {
        let attempt = client_pinned
            .for_attempt()
            .map_err(|e| format!("for_attempt: {e}"))?;
        let mut client_cfg = ProtoClientConfig::new(attempt.config);
        client_cfg.transport_config(Arc::clone(transport));
        let mut client_ep =
            ProtoEndpoint::new(Arc::new(ProtoEndpointConfig::default()), None, false);
        let now = Instant::now();
        let server_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 20)), 4433);
        let (_, mut client_conn) = client_ep
            .connect(now, client_cfg, server_addr, SERVING_IDENTITY_NAME)
            .map_err(|e| format!("proto client connect: {e}"))?;

        let mut flight = Vec::new();
        let mut buf = Vec::with_capacity(2048);
        while let Some(t) = client_conn.poll_transmit(now, NonZeroUsize::MIN, &mut buf) {
            flight.push(buf[..t.size].to_vec());
            buf.clear();
        }
        Ok(flight)
    }

    /// Drives a real `noq_proto::Endpoint` + `noq_proto::Connection` with
    /// `deliver_count` (1..=3) real 1,200-byte PQ ClientHello datagrams under
    /// optional reordering, asymmetric one-way drop (no client ACKs), and
    /// failed-send reservation release (`on_transmit_failed`).
    ///
    /// Asserts strict 3× pre-validation enforcement (`total_sent <= 3 * total_recvd`,
    /// `<= 7,200` for 2 arrivals, `<= 10,800` for 3 arrivals) directly from
    /// `noq_proto::Connection::pre_validation_budget(PathId::ZERO)`.
    pub fn run_seed(
        &self,
        deliver_count: usize,
        reorder: bool,
        regenerate_client_hello: bool,
        test_failed_send_release: bool,
    ) -> Result<PreValidationAudit, String> {
        let count = deliver_count.clamp(1, 3);
        let flight = if regenerate_client_hello {
            Self::generate_opening_flight(&self.client_pinned, &self.transport)?
        } else {
            self.cached_opening_flight.clone()
        };

        let mut ordered: Vec<Vec<u8>> = flight.into_iter().take(count).collect();
        if reorder && ordered.len() >= 2 {
            // Deliver Initial #1 before Initial #0 (Wait/reorder) only if PN 0 arrives to establish state;
            // swap tail datagrams (1 <-> 2) when 3 arrive so server handles out-of-order CRYPTO frames.
            if ordered.len() == 3 {
                ordered.swap(1, 2);
            }
        }

        let now = Instant::now();
        let client_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)), 40_001);
        let mut server_ep = ProtoEndpoint::new(
            Arc::new(ProtoEndpointConfig::default()),
            Some(Arc::clone(&self.server_cfg)),
            false,
        );
        let mut response_buf = Vec::new();
        let mut server_conn: Option<ProtoConnection> = None;

        for datagram in &ordered {
            let mut bytes = BytesMut::from(datagram.as_slice());
            let event = server_ep.handle(
                now,
                FourTuple::from_remote(client_addr),
                None,
                bytes.split(),
                &mut response_buf,
            );
            match event {
                Some(DatagramEvent::NewConnection(incoming)) => {
                    let (_, conn) = server_ep
                        .accept(incoming, now, &mut response_buf, None)
                        .map_err(|e| format!("proto server accept: {}", e.cause))?;
                    server_conn = Some(conn);
                }
                Some(DatagramEvent::ConnectionEvent(_, ev)) => {
                    if let Some(conn) = server_conn.as_mut() {
                        conn.handle_event(ev);
                    }
                }
                Some(DatagramEvent::Response(_)) | None => {}
            }
        }

        let mut conn = server_conn.ok_or_else(|| "no server connection created".to_owned())?;

        // Drive asynchronous server PQ signing to completion if the full ClientHello arrived,
        // polling every pre-validation transmit emitted under asymmetric loss (zero client ACKs).
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut tx_buf = Vec::with_capacity(2048);
        let mut wire_sent = 0u64;
        let mut failed_released = 0u64;
        let mut first_transmit = None;

        let poll_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let crypto_progressed = conn.poll_crypto(now, &mut cx);
            let mut drained_any = false;
            while let Some(t) = conn.poll_transmit(now, NonZeroUsize::MIN, &mut tx_buf) {
                drained_any = true;
                wire_sent += t.size as u64;
                let budget: PreValidationBudget = conn
                    .pre_validation_budget(PathId::ZERO)
                    .ok_or_else(|| "missing PathId::ZERO pre-validation budget".to_owned())?;
                if !budget.validated && budget.committed_sent > budget.eligible_recvd * 3 {
                    return Err(format!(
                        "3x pre-validation amplification exceeded: sent={} > 3 * recvd={}",
                        budget.committed_sent, budget.eligible_recvd
                    ));
                }
                if first_transmit.is_none() {
                    first_transmit = Some(t);
                }
                tx_buf.clear();
            }
            if !crypto_progressed && !drained_any && (count < 3 || wire_sent > 0) {
                break;
            }
            if Instant::now() >= poll_deadline {
                return Err("proto server pre-validation drive timed out".to_owned());
            }
            std::thread::yield_now();
        }

        let budget_before_release = conn
            .pre_validation_budget(PathId::ZERO)
            .ok_or_else(|| "missing budget after transmits".to_owned())?;
        let max_allowed = budget_before_release.eligible_recvd * 3;
        if budget_before_release.committed_sent > max_allowed {
            return Err(format!(
                "pre-validation committed_sent {} > max_allowed {}",
                budget_before_release.committed_sent, max_allowed
            ));
        }
        if count == 2 && budget_before_release.committed_sent > 7_200 {
            return Err(format!(
                "2-arrival cap exceeded (7,248-byte regression): sent={}",
                budget_before_release.committed_sent
            ));
        }
        if count == 3 && budget_before_release.committed_sent > 10_800 {
            return Err(format!(
                "3-arrival cap exceeded: sent={}",
                budget_before_release.committed_sent
            ));
        }

        if test_failed_send_release && let Some(t) = first_transmit {
            let before = budget_before_release.committed_sent;
            conn.on_transmit_failed(now, &t);
            let after = conn
                .pre_validation_budget(PathId::ZERO)
                .ok_or_else(|| "missing budget after release".to_owned())?
                .committed_sent;
            failed_released = before.saturating_sub(after);
            if failed_released == 0 {
                return Err("on_transmit_failed did not release pre-validation budget".to_owned());
            }
            // Idempotency: a second release of the same transmit must NOT double-release.
            conn.on_transmit_failed(now, &t);
            let after_second = conn
                .pre_validation_budget(PathId::ZERO)
                .ok_or_else(|| "missing budget after second release".to_owned())?
                .committed_sent;
            if after_second != after {
                return Err("on_transmit_failed was not idempotent".to_owned());
            }
        }

        Ok(PreValidationAudit {
            opening_datagrams: 3,
            delivered_datagrams: count,
            eligible_recvd_bytes: budget_before_release.eligible_recvd,
            pre_validation_sent_bytes: wire_sent,
            max_allowed_bytes: max_allowed,
            failed_send_released_bytes: failed_released,
        })
    }
}

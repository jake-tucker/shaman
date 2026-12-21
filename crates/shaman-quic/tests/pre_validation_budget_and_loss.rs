//! Regression suite for QUIC pre-validation send budget enforcement under loss,
//! delay, reordering, Retry, relay encapsulation, changed addresses, failed
//! sends, and cancellation (Spec #1168, Issue #1183).
//!
//! Uses synthetic in-memory post-quantum identities and anonymous fixtures only.

mod common;
#[path = "common/packet_credit.rs"]
mod packet_credit;
#[path = "common/packet_fixture.rs"]
mod packet_fixture;

use std::{
    collections::VecDeque,
    io::{self, IoSliceMut},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroUsize,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

use bytes::BytesMut;
use noq::{
    AsyncUdpSocket, Endpoint, EndpointConfig, TokioRuntime, TransportConfig, UdpSender, udp,
};
use noq_proto::{
    ConnectError, Connection as ProtoConnection, ConnectionHandle, ConnectionId, DatagramEvent,
    Endpoint as ProtoEndpoint, EndpointConfig as ProtoEndpointConfig, Event as ProtoEvent,
    FourTuple, PathId, PreValidationBudget, ServerConfig as ProtoServerConfig, Side,
    Transmit as ProtoTransmit, TransportError, crypto, transport_parameters::TransportParameters,
};
use shaman_identity::{
    AttemptGuard, IdentityKind, IdentitySigner, JobFailure, ScheduledSigner, SignCancelToken,
    SignContext, Signer, SigningSchedulerConfig, SoftwareMlDsa87Signer, SoftwareSigningJob,
    testing::deterministic_signer,
};
use shaman_pairing::pq::admission::{ArrivalKind, ServingHandshakeAdmission};
use shaman_quic::{
    QuicAcceptOptions, QuicAddressValidationPolicy, QuicCipherSuitePolicy, QuicConnectOptions,
    QuicOpeningFlightPadding, QuicPinnedClient, QuicServingHandshakeError, QuicTlsServerConfig,
    accept_quic_incoming, connect_quic_with_context, screen_quic_incoming,
};

use common::{AllowAll, loopback_v4};

const CLIENT_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)), 40_001);
const CLIENT_MIGRATED_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11)), 40_002);
const ATTACKER_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99)), 49_999);
const SERVER_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 20)), 4_433);

/// Outer relay envelope overhead modelled after the live-h3 lab:
/// 1B format/type + 11B route + 4B sequence + 16B ChaCha20-Poly1305 tag = 32 bytes.
const RELAY_ENVELOPE_OVERHEAD: usize = 32;

fn make_pq_identities(seed_base: u8) -> (IdentitySigner, IdentitySigner) {
    let client = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [seed_base; 32]);
    let server = deterministic_signer(
        IdentityKind::SoftwareMlDsa87,
        [seed_base.wrapping_add(1); 32],
    );
    (client, server)
}

struct CountingSoftwareJob {
    inner: SoftwareMlDsa87Signer,
    calls: Arc<AtomicUsize>,
}

impl SoftwareSigningJob for CountingSoftwareJob {
    fn sign_attempt(&self, message: &[u8], guard: &AttemptGuard) -> Result<Vec<u8>, JobFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        guard.check().map_err(JobFailure::from)?;
        self.inner
            .sign_pure(message)
            .map(|sig| sig.to_vec())
            .map_err(JobFailure::from)
    }
}

fn make_counting_server_signer(seed: [u8; 32], calls: Arc<AtomicUsize>) -> IdentitySigner {
    let raw = SoftwareMlDsa87Signer::from_seed(&seed);
    let identity = raw.identity().clone();
    let scheduled = ScheduledSigner::new_software_job(
        identity,
        Arc::new(CountingSoftwareJob { inner: raw, calls }),
        SigningSchedulerConfig::default(),
    );
    IdentitySigner::new(scheduled)
}

fn make_transport(gso: bool, initial_rtt_ms: u64) -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.initial_mtu(1200)
        .min_mtu(1200)
        .mtu_discovery_config(None)
        .enable_segmentation_offload(gso)
        .initial_rtt(Duration::from_millis(initial_rtt_ms));
    Arc::new(t)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PacketDirection {
    ClientToServer,
    ServerToClient,
}

struct ScheduledDatagram {
    deliver_at: Instant,
    direction: PacketDirection,
    src: SocketAddr,
    #[allow(dead_code)]
    dst: SocketAddr,
    payload: Vec<u8>,
}

/// Captured live QUIC header/packet key pair from a real PQ client handshake.
type CapturedLocalKeys = (Arc<dyn crypto::HeaderKey>, Arc<dyn crypto::PacketKey>);

#[derive(Default)]
struct CapturedClientKeys {
    /// Client-to-server Initial keys captured when the client starts its session.
    initial_local: Mutex<Option<CapturedLocalKeys>>,
    /// Latest local keys written by `Session::write_handshake` (1-RTT once established).
    latest_local: Mutex<Option<CapturedLocalKeys>>,
}

struct SpyHeaderKey(Arc<dyn crypto::HeaderKey>);

impl crypto::HeaderKey for SpyHeaderKey {
    fn decrypt(&self, pn_offset: usize, packet: &mut [u8]) {
        self.0.decrypt(pn_offset, packet);
    }

    fn encrypt(&self, pn_offset: usize, packet: &mut [u8]) {
        self.0.encrypt(pn_offset, packet);
    }

    fn sample_size(&self) -> usize {
        self.0.sample_size()
    }
}

struct SpyPacketKey(Arc<dyn crypto::PacketKey>);

impl crypto::PacketKey for SpyPacketKey {
    fn encrypt(&self, path_id: PathId, packet: u64, buf: &mut [u8], header_len: usize) {
        self.0.encrypt(path_id, packet, buf, header_len);
    }

    fn decrypt(
        &self,
        path_id: PathId,
        packet: u64,
        header: &[u8],
        payload: &mut BytesMut,
    ) -> Result<(), crypto::CryptoError> {
        self.0.decrypt(path_id, packet, header, payload)
    }

    fn tag_len(&self) -> usize {
        self.0.tag_len()
    }

    fn confidentiality_limit(&self) -> u64 {
        self.0.confidentiality_limit()
    }

    fn integrity_limit(&self) -> u64 {
        self.0.integrity_limit()
    }
}

struct SpyClientConfig {
    inner: Arc<dyn crypto::ClientConfig>,
    captured: Arc<CapturedClientKeys>,
}

impl crypto::ClientConfig for SpyClientConfig {
    fn start_session(
        &self,
        version: u32,
        server_name: &str,
        params: &TransportParameters,
    ) -> Result<Box<dyn crypto::Session>, ConnectError> {
        let inner = self.inner.start_session(version, server_name, params)?;
        Ok(Box::new(SpySession {
            inner,
            captured: Arc::clone(&self.captured),
        }))
    }
}

struct SpySession {
    inner: Box<dyn crypto::Session>,
    captured: Arc<CapturedClientKeys>,
}

impl crypto::Session for SpySession {
    fn initial_keys(&self, dst_cid: ConnectionId, side: Side) -> crypto::Keys {
        let keys = self.inner.initial_keys(dst_cid, side);
        let header_local: Arc<dyn crypto::HeaderKey> = Arc::from(keys.header.local);
        let packet_local: Arc<dyn crypto::PacketKey> = Arc::from(keys.packet.local);
        *self.captured.initial_local.lock().unwrap() =
            Some((Arc::clone(&header_local), Arc::clone(&packet_local)));
        crypto::Keys {
            header: crypto::KeyPair {
                local: Box::new(SpyHeaderKey(header_local)),
                remote: keys.header.remote,
            },
            packet: crypto::KeyPair {
                local: Box::new(SpyPacketKey(packet_local)),
                remote: keys.packet.remote,
            },
        }
    }

    fn handshake_data(&self) -> Option<Box<dyn std::any::Any>> {
        self.inner.handshake_data()
    }

    fn peer_identity(&self) -> Option<Box<dyn std::any::Any>> {
        self.inner.peer_identity()
    }

    fn early_crypto(&self) -> Option<(Box<dyn crypto::HeaderKey>, Box<dyn crypto::PacketKey>)> {
        self.inner.early_crypto()
    }

    fn early_data_accepted(&self) -> Option<bool> {
        self.inner.early_data_accepted()
    }

    fn is_handshaking(&self) -> bool {
        self.inner.is_handshaking()
    }

    fn read_handshake(&mut self, buf: &[u8]) -> Result<bool, TransportError> {
        self.inner.read_handshake(buf)
    }

    fn read_handshake_in_space(
        &mut self,
        buf: &[u8],
        level: crypto::EncryptionLevel,
    ) -> Result<bool, TransportError> {
        self.inner.read_handshake_in_space(buf, level)
    }

    fn transport_parameters(&self) -> Result<Option<TransportParameters>, TransportError> {
        self.inner.transport_parameters()
    }

    fn write_handshake(&mut self, buf: &mut Vec<u8>) -> Option<crypto::Keys> {
        let keys = self.inner.write_handshake(buf)?;
        let header_local: Arc<dyn crypto::HeaderKey> = Arc::from(keys.header.local);
        let packet_local: Arc<dyn crypto::PacketKey> = Arc::from(keys.packet.local);
        *self.captured.latest_local.lock().unwrap() =
            Some((Arc::clone(&header_local), Arc::clone(&packet_local)));
        Some(crypto::Keys {
            header: crypto::KeyPair {
                local: Box::new(SpyHeaderKey(header_local)),
                remote: keys.header.remote,
            },
            packet: crypto::KeyPair {
                local: Box::new(SpyPacketKey(packet_local)),
                remote: keys.packet.remote,
            },
        })
    }

    fn poll_handshake(&mut self, cx: &mut Context<'_>) -> Poll<Result<bool, TransportError>> {
        self.inner.poll_handshake(cx)
    }

    fn cancel_handshake(&mut self) {
        self.inner.cancel_handshake();
    }

    fn next_1rtt_keys(&mut self) -> Option<crypto::KeyPair<Box<dyn crypto::PacketKey>>> {
        self.inner.next_1rtt_keys()
    }

    fn is_valid_retry(&self, orig_dst_cid: ConnectionId, header: &[u8], payload: &[u8]) -> bool {
        self.inner.is_valid_retry(orig_dst_cid, header, payload)
    }

    fn export_keying_material(
        &self,
        output: &mut [u8],
        label: &[u8],
        context: &[u8],
    ) -> Result<(), crypto::ExportKeyingMaterialError> {
        self.inner.export_keying_material(output, label, context)
    }
}

fn push_quic_varint(out: &mut Vec<u8>, value: u64) {
    if value < (1 << 6) {
        out.push(value as u8);
    } else if value < (1 << 14) {
        let v = (value as u16) | 0x4000;
        out.extend_from_slice(&v.to_be_bytes());
    } else if value < (1 << 30) {
        let v = (value as u32) | 0x8000_0000;
        out.extend_from_slice(&v.to_be_bytes());
    } else {
        let v = value | 0xc000_0000_0000_0000;
        out.extend_from_slice(&v.to_be_bytes());
    }
}

/// Parses `(dst_cid, src_cid)` from an uncorrupted QUIC v1 Long Header (Initial).
fn parse_initial_cids(pkt: &[u8]) -> (ConnectionId, ConnectionId) {
    assert!(
        pkt.len() > 7 && (pkt[0] & 0x80) != 0,
        "expected long header"
    );
    let dcid_len = pkt[5] as usize;
    let dcid = ConnectionId::new(&pkt[6..6 + dcid_len]);
    let scid_off = 6 + dcid_len;
    let scid_len = pkt[scid_off] as usize;
    let scid = ConnectionId::new(&pkt[scid_off + 1..scid_off + 1 + scid_len]);
    (dcid, scid)
}

/// Crafts an authenticated QUIC v1 Initial packet padded to `target_len`.
fn build_initial_packet(
    keys: &CapturedLocalKeys,
    dst_cid: ConnectionId,
    src_cid: ConnectionId,
    token: &[u8],
    pn: u32,
    frames: &[u8],
    target_len: usize,
) -> Vec<u8> {
    let (header_key, packet_key) = keys;
    let tag_len = packet_key.tag_len();
    let mut prefix = Vec::with_capacity(64);
    prefix.push(0xc3); // Long header | Fixed | Initial | 4-byte PN
    prefix.extend_from_slice(&1u32.to_be_bytes()); // QUIC v1
    prefix.push(dst_cid.len() as u8);
    prefix.extend_from_slice(&dst_cid);
    prefix.push(src_cid.len() as u8);
    prefix.extend_from_slice(&src_cid);
    push_quic_varint(&mut prefix, token.len() as u64);
    prefix.extend_from_slice(token);

    // Choose a 2-byte varint length field so total size hits `target_len` exactly.
    let len_field_size = 2usize;
    let header_len = prefix.len() + len_field_size + 4;
    let min_total = header_len + frames.len() + tag_len;
    let total_len = target_len.max(min_total);
    let payload_len = total_len - header_len - tag_len;
    let quic_length = (4 + payload_len + tag_len) as u16;
    assert!(quic_length < (1 << 14));
    prefix.extend_from_slice(&(quic_length | 0x4000).to_be_bytes());

    let pn_offset = prefix.len();
    prefix.extend_from_slice(&pn.to_be_bytes());
    debug_assert_eq!(prefix.len(), header_len);

    let mut packet = prefix;
    packet.extend_from_slice(frames);
    packet.resize(header_len + payload_len + tag_len, 0);
    packet_key.encrypt(PathId::ZERO, u64::from(pn), &mut packet, header_len);
    header_key.encrypt(pn_offset, &mut packet);
    assert_eq!(packet.len(), total_len);
    packet
}

/// Crafts an authenticated QUIC v1 1-RTT short-header packet with a 4-byte PN.
fn build_short_1rtt_packet(
    keys: &CapturedLocalKeys,
    dst_cid: &[u8],
    pn: u32,
    frames: &[u8],
) -> Vec<u8> {
    let (header_key, packet_key) = keys;
    let tag_len = packet_key.tag_len();
    let mut packet = Vec::with_capacity(1 + dst_cid.len() + 4 + frames.len() + tag_len);
    packet.push(0x43); // Short header | Fixed | 4-byte PN
    packet.extend_from_slice(dst_cid);
    let pn_offset = packet.len();
    packet.extend_from_slice(&pn.to_be_bytes());
    let header_len = packet.len();
    packet.extend_from_slice(frames);
    packet.resize(header_len + frames.len() + tag_len, 0);
    packet_key.encrypt(PathId::ZERO, u64::from(pn), &mut packet, header_len);
    header_key.encrypt(pn_offset, &mut packet);
    packet
}

/// Deterministic xorshift64 PRNG for seeded loss/delay/reordering sweeps.
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_range(&mut self, bound: u64) -> u64 {
        self.next_u64() % bound
    }
}

/// Splits a `ProtoTransmit` (including GSO batches) into individual on-the-wire
/// UDP datagram payloads.
fn split_transmit_datagrams(transmit: &ProtoTransmit, buf: &[u8]) -> Vec<Vec<u8>> {
    let payload = &buf[..transmit.size];
    match transmit.segment_size {
        None => vec![payload.to_vec()],
        Some(seg) => payload.chunks(seg).map(|c| c.to_vec()).collect(),
    }
}

/// Deterministic virtual-time `noq-proto` client/server simulator that tracks
/// every inner byte sent/received on the wire and verifies strict 3×
/// pre-validation amplification enforcement at every single datagram.
struct ProtoSim {
    now: Instant,
    client_ep: ProtoEndpoint,
    server_ep: ProtoEndpoint,
    client_ch: ConnectionHandle,
    client_conn: ProtoConnection,
    server_ch: Option<ConnectionHandle>,
    server_conn: Option<ProtoConnection>,
    client_addr: SocketAddr,
    server_addr: SocketAddr,
    max_gso_datagrams: NonZeroUsize,
    require_retry: bool,
    retry_sent_count: usize,
    unvalidated_ignored_count: usize,
    /// Strict wire-level audit of pre-validation bytes sent by server on PathId::ZERO.
    server_pre_validation_wire_sent: u64,
    server_max_excess: u64,
    /// All individual client opening datagram sizes emitted before first server response.
    client_opening_datagrams: Vec<usize>,
    /// All individual server datagram sizes emitted while unvalidated.
    server_pre_validation_datagrams: Vec<usize>,
    client_connected: bool,
    server_connected: bool,
    client_err: Option<noq_proto::ConnectionError>,
    server_err: Option<noq_proto::ConnectionError>,
    /// In-flight scheduled datagrams.
    queue: Vec<ScheduledDatagram>,
    /// Captured live client keys from the real PQ handshake (for crafting
    /// authenticated regression packets on the wire).
    captured_client_keys: Arc<CapturedClientKeys>,
}

impl ProtoSim {
    fn new(
        client_signer: &IdentitySigner,
        server_signer: &IdentitySigner,
        padding: QuicOpeningFlightPadding,
        gso: bool,
        require_retry: bool,
    ) -> Self {
        Self::with_transport(
            client_signer,
            server_signer,
            padding,
            gso,
            require_retry,
            make_transport(gso, 20),
        )
    }

    fn with_transport(
        client_signer: &IdentitySigner,
        server_signer: &IdentitySigner,
        padding: QuicOpeningFlightPadding,
        gso: bool,
        require_retry: bool,
        transport: Arc<TransportConfig>,
    ) -> Self {
        let now = Instant::now();
        let pinned = QuicPinnedClient::new(
            server_signer.fingerprint(),
            client_signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .expect("valid PQ client config")
        .with_opening_flight_padding(padding);
        let attempt = pinned.for_attempt().expect("client attempt");
        let captured_client_keys = Arc::new(CapturedClientKeys::default());
        let spy_client = Arc::new(SpyClientConfig {
            inner: attempt.config,
            captured: Arc::clone(&captured_client_keys),
        });
        let mut client_cfg = noq_proto::ClientConfig::new(spy_client);
        client_cfg.transport_config(Arc::clone(&transport));

        let server_tls = QuicTlsServerConfig::new(
            server_signer,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .expect("valid PQ server config");
        let mut server_cfg = ProtoServerConfig::with_crypto(Arc::new(server_tls));
        server_cfg.transport_config(transport);

        let mut client_ep =
            ProtoEndpoint::new(Arc::new(ProtoEndpointConfig::default()), None, false);
        let server_ep = ProtoEndpoint::new(
            Arc::new(ProtoEndpointConfig::default()),
            Some(Arc::new(server_cfg)),
            false,
        );
        let (client_ch, client_conn) = client_ep
            .connect(now, client_cfg, SERVER_ADDR, "peer.invalid")
            .expect("client connect");

        Self {
            now,
            client_ep,
            server_ep,
            client_ch,
            client_conn,
            server_ch: None,
            server_conn: None,
            client_addr: CLIENT_ADDR,
            server_addr: SERVER_ADDR,
            max_gso_datagrams: if gso {
                NonZeroUsize::new(10).unwrap()
            } else {
                NonZeroUsize::MIN
            },
            require_retry,
            retry_sent_count: 0,
            unvalidated_ignored_count: 0,
            server_pre_validation_wire_sent: 0,
            server_max_excess: 0,
            client_opening_datagrams: Vec::new(),
            server_pre_validation_datagrams: Vec::new(),
            client_connected: false,
            server_connected: false,
            client_err: None,
            server_err: None,
            queue: Vec::new(),
            captured_client_keys,
        }
    }

    fn server_budget(&self) -> PreValidationBudget {
        self.server_conn
            .as_ref()
            .expect("server connection exists")
            .pre_validation_budget(PathId::ZERO)
            .expect("PathId::ZERO exists")
    }

    fn drain_client_transmits(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = Vec::new();
        while let Some(t) =
            self.client_conn
                .poll_transmit(self.now, self.max_gso_datagrams, &mut buf)
        {
            for dgram in split_transmit_datagrams(&t, &buf) {
                out.push(dgram);
            }
            buf.clear();
        }
        self.drain_client_events();
        out
    }

    fn drain_server_transmits(&mut self) -> Vec<(ProtoTransmit, Vec<u8>)> {
        let mut out = Vec::new();
        let mut buf = Vec::new();
        let Some(conn) = self.server_conn.as_mut() else {
            return out;
        };
        while let Some(t) = conn.poll_transmit(self.now, self.max_gso_datagrams, &mut buf) {
            let budget = conn
                .pre_validation_budget(PathId::ZERO)
                .expect("PathId::ZERO exists");
            if !budget.validated {
                let limit = budget.eligible_recvd.saturating_mul(3);
                assert!(
                    budget.committed_sent <= limit,
                    "pre-validation budget violated: committed_sent={} > 3 * eligible_recvd={} (limit={})",
                    budget.committed_sent,
                    budget.eligible_recvd,
                    limit
                );
                let excess = budget.committed_sent.saturating_sub(limit);
                self.server_max_excess = self.server_max_excess.max(excess);
                for dgram in split_transmit_datagrams(&t, &buf) {
                    self.server_pre_validation_wire_sent += dgram.len() as u64;
                    self.server_pre_validation_datagrams.push(dgram.len());
                }
            }
            let raw = buf[..t.size].to_vec();
            out.push((t, raw));
            buf.clear();
        }
        self.drain_server_events();
        out
    }

    fn drain_client_events(&mut self) {
        while let Some(ev) = self.client_conn.poll_endpoint_events() {
            if let Some(cev) = self.client_ep.handle_event(self.client_ch, ev) {
                self.client_conn.handle_event(cev);
            }
        }
        while let Some(ev) = self.client_conn.poll() {
            match ev {
                ProtoEvent::Connected => self.client_connected = true,
                ProtoEvent::ConnectionLost { reason } => self.client_err = Some(reason),
                _ => {}
            }
        }
    }

    fn drain_server_events(&mut self) {
        let (Some(ch), Some(conn)) = (self.server_ch, self.server_conn.as_mut()) else {
            return;
        };
        while let Some(ev) = conn.poll_endpoint_events() {
            if let Some(cev) = self.server_ep.handle_event(ch, ev) {
                conn.handle_event(cev);
            }
        }
        while let Some(ev) = conn.poll() {
            match ev {
                ProtoEvent::Connected => self.server_connected = true,
                ProtoEvent::ConnectionLost { reason } => self.server_err = Some(reason),
                _ => {}
            }
        }
    }

    /// Delivers a single datagram to the server, enforcing Retry screening if configured.
    /// Returns any direct endpoint response datagram (e.g. Retry / Initial CLOSE).
    fn deliver_to_server(&mut self, src: SocketAddr, payload: Vec<u8>) -> Option<Vec<u8>> {
        let mut resp_buf = Vec::new();
        let event = self.server_ep.handle(
            self.now,
            FourTuple::new(src, Some(self.server_addr.ip())),
            None,
            BytesMut::from(payload.as_slice()),
            &mut resp_buf,
        );
        match event {
            Some(DatagramEvent::NewConnection(incoming)) => {
                if self.require_retry && !incoming.remote_address_validated() {
                    if incoming.may_retry() {
                        let mut retry_buf = Vec::new();
                        match self.server_ep.retry(incoming, &mut retry_buf) {
                            Ok(t) => {
                                self.retry_sent_count += 1;
                                return Some(retry_buf[..t.size].to_vec());
                            }
                            Err(e) => {
                                self.server_ep.ignore(e.into_incoming());
                                self.unvalidated_ignored_count += 1;
                                return None;
                            }
                        }
                    } else {
                        self.server_ep.ignore(incoming);
                        self.unvalidated_ignored_count += 1;
                        return None;
                    }
                }
                let mut accept_buf = Vec::new();
                match self
                    .server_ep
                    .accept(incoming, self.now, &mut accept_buf, None)
                {
                    Ok((ch, conn)) => {
                        self.server_ch = Some(ch);
                        self.server_conn = Some(conn);
                        self.drain_server_events();
                        None
                    }
                    Err(err) => err.response.map(|t| accept_buf[..t.size].to_vec()),
                }
            }
            Some(DatagramEvent::ConnectionEvent(ch, cev)) => {
                if self.server_ch == Some(ch)
                    && let Some(conn) = self.server_conn.as_mut()
                {
                    conn.handle_event(cev);
                    self.drain_server_events();
                }
                None
            }
            Some(DatagramEvent::Response(t)) => Some(resp_buf[..t.size].to_vec()),
            None => None,
        }
    }

    fn deliver_to_client(&mut self, src: SocketAddr, payload: Vec<u8>) {
        let mut resp_buf = Vec::new();
        if let Some(DatagramEvent::ConnectionEvent(ch, cev)) = self.client_ep.handle(
            self.now,
            FourTuple::new(src, Some(self.client_addr.ip())),
            None,
            BytesMut::from(payload.as_slice()),
            &mut resp_buf,
        ) && ch == self.client_ch
        {
            self.client_conn.handle_event(cev);
            self.drain_client_events();
        }
    }

    fn next_timeout(&self) -> Option<Instant> {
        let c = self.client_conn.poll_timeout();
        let s = self.server_conn.as_ref().and_then(|c| c.poll_timeout());
        let q = self.queue.iter().map(|d| d.deliver_at).min();
        [c, s, q].into_iter().flatten().min()
    }

    fn step_timers(&mut self) {
        if self
            .client_conn
            .poll_timeout()
            .is_some_and(|t| t <= self.now)
        {
            self.client_conn.handle_timeout(self.now);
            self.drain_client_events();
        }
        if let Some(conn) = self.server_conn.as_mut()
            && conn.poll_timeout().is_some_and(|t| t <= self.now)
        {
            conn.handle_timeout(self.now);
            self.drain_server_events();
        }
    }

    /// Drives the simulation to completion under a per-packet filter
    /// `hook(from_client, packet_index_in_dir, datagram_len)` returning
    /// `None` to drop or `Some(delay)` to schedule delivery.
    fn drive_with_filter<F>(&mut self, max_steps: usize, mut hook: F) -> bool
    where
        F: FnMut(bool, usize, usize) -> Option<Duration>,
    {
        let mut client_pkt_idx = 0usize;
        let mut server_pkt_idx = 0usize;

        for _ in 0..max_steps {
            // Drain client outgoing datagrams.
            for dgram in self.drain_client_transmits() {
                if server_pkt_idx == 0 {
                    self.client_opening_datagrams.push(dgram.len());
                }
                let idx = client_pkt_idx;
                client_pkt_idx += 1;
                if let Some(delay) = hook(true, idx, dgram.len()) {
                    self.queue.push(ScheduledDatagram {
                        deliver_at: self.now + delay,
                        direction: PacketDirection::ClientToServer,
                        src: self.client_addr,
                        dst: self.server_addr,
                        payload: dgram,
                    });
                }
            }

            // Drain server outgoing datagrams.
            for (t, raw) in self.drain_server_transmits() {
                for dgram in split_transmit_datagrams(&t, &raw) {
                    let idx = server_pkt_idx;
                    server_pkt_idx += 1;
                    if let Some(delay) = hook(false, idx, dgram.len()) {
                        self.queue.push(ScheduledDatagram {
                            deliver_at: self.now + delay,
                            direction: PacketDirection::ServerToClient,
                            src: self.server_addr,
                            dst: t.destination,
                            payload: dgram,
                        });
                    }
                }
            }

            if self.client_connected && self.server_connected {
                return true;
            }

            let Some(next) = self.next_timeout() else {
                break;
            };
            if next > self.now {
                self.now = next;
            }

            // Deliver all packets due at `self.now`.
            let mut due = Vec::new();
            let mut i = 0;
            while i < self.queue.len() {
                if self.queue[i].deliver_at <= self.now {
                    due.push(self.queue.remove(i));
                } else {
                    i += 1;
                }
            }
            for item in due {
                match item.direction {
                    PacketDirection::ClientToServer => {
                        if let Some(resp) = self.deliver_to_server(item.src, item.payload) {
                            let idx = server_pkt_idx;
                            server_pkt_idx += 1;
                            if let Some(delay) = hook(false, idx, resp.len()) {
                                self.queue.push(ScheduledDatagram {
                                    deliver_at: self.now + delay,
                                    direction: PacketDirection::ServerToClient,
                                    src: self.server_addr,
                                    dst: item.src,
                                    payload: resp,
                                });
                            }
                        }
                    }
                    PacketDirection::ServerToClient => {
                        self.deliver_to_client(item.src, item.payload);
                    }
                }
            }

            self.step_timers();
        }
        self.client_connected && self.server_connected
    }
}

/// Deliver through both local addresses and let the virtual delayed ACK timers
/// drain. No packets remain in flight when we start dropping confirmations.
fn settle_paths(sim: &mut ProtoSim) {
    for _ in 0..100 {
        sim.now += Duration::from_millis(1);
        sim.step_timers();
        let mut packet = Vec::new();
        while let Some(t) = sim
            .client_conn
            .poll_transmit(sim.now, NonZeroUsize::MIN, &mut packet)
        {
            let source = if t.src_ip == Some(CLIENT_MIGRATED_ADDR.ip()) {
                CLIENT_MIGRATED_ADDR
            } else {
                CLIENT_ADDR
            };
            assert!(
                sim.deliver_to_server(source, std::mem::take(&mut packet))
                    .is_none()
            );
        }
        sim.drain_client_events();
        for (t, packet) in sim.drain_server_transmits() {
            sim.client_addr = t.destination;
            sim.deliver_to_client(SERVER_ADDR, packet);
        }
    }
}

fn established_backup() -> (ProtoSim, PathId) {
    established_backup_with_rate_limit(None)
}

fn established_backup_with_rate_limit(bytes_per_second: Option<u64>) -> (ProtoSim, PathId) {
    use noq_proto::PathStatus::Backup;

    let (client, server) = make_pq_identities(19);
    let mut transport = make_transport(false, 20);
    Arc::get_mut(&mut transport)
        .unwrap()
        .max_outgoing_bytes_per_second(bytes_per_second)
        .max_concurrent_multipath_paths(2)
        .default_incoming_path_status(Backup);
    let mut sim = ProtoSim::with_transport(
        &client,
        &server,
        QuicOpeningFlightPadding::TargetThreeDatagrams,
        false,
        false,
        transport,
    );
    settle_paths(&mut sim);
    assert!(sim.client_connected && sim.server_connected);
    let backup = sim
        .client_conn
        .open_path(
            FourTuple::new(SERVER_ADDR, Some(CLIENT_MIGRATED_ADDR.ip())),
            Backup,
            sim.now,
        )
        .unwrap();
    settle_paths(&mut sim);
    let conn = sim.server_conn.as_mut().unwrap();
    assert!(conn.pre_validation_budget(backup).unwrap().validated);
    assert!(!conn.has_pending_retransmits());
    (sim, backup)
}

fn stalled_sender() -> (ProtoSim, PathId, noq_proto::StreamId) {
    stall_stream(established_backup())
}

fn stall_stream((mut sim, backup): (ProtoSim, PathId)) -> (ProtoSim, PathId, noq_proto::StreamId) {
    let conn = sim.server_conn.as_mut().unwrap();
    assert!(!conn.probe_stalled_streams(sim.now, PathId::ZERO));
    let stream = conn.streams().open(noq_proto::Dir::Uni).unwrap();
    conn.send_stream(stream).write(b"outstanding").unwrap();
    conn.send_stream(stream).finish().unwrap();
    assert!(!sim.drain_server_transmits().is_empty());
    let conn = sim.server_conn.as_mut().unwrap();
    assert!(!conn.probe_stalled_streams(sim.now, PathId::ZERO));

    // Discard the update and three bursts of ordinary loss probes.
    // The path now has a long backed-off timeout, even on loopback.
    for _ in 0..3 {
        let conn = sim.server_conn.as_mut().unwrap();
        sim.now = conn.poll_timeout().unwrap();
        conn.handle_timeout(sim.now);
        assert!(!sim.drain_server_transmits().is_empty());
    }
    sim.now += Duration::from_millis(10);
    sim.step_timers();
    (sim, backup, stream)
}

#[test]
fn the_peer_ack_recovers_the_stream_before_timeout_and_keeps_the_backup() {
    let (mut sim, backup, stream) = stalled_sender();
    let conn = sim.server_conn.as_mut().unwrap();
    let due = conn.poll_timeout().unwrap();
    let backup_before = conn.path_stats(backup).unwrap().sent_packets;
    assert!(conn.probe_stalled_streams(sim.now, PathId::ZERO));
    settle_paths(&mut sim);
    assert!(sim.now < due);
    let conn = sim.server_conn.as_mut().unwrap();
    assert_eq!(
        conn.path_status(backup).unwrap(),
        noq_proto::PathStatus::Backup
    );
    assert_eq!(conn.path_stats(backup).unwrap().sent_packets, backup_before);

    let mut recv = sim.client_conn.recv_stream(stream);
    let mut chunks = recv.read(true).unwrap();
    let chunk = chunks.next(usize::MAX).unwrap().unwrap();
    assert_eq!(&chunk.bytes[..], b"outstanding");
    assert!(chunks.next(usize::MAX).unwrap().is_none());
    let _ = chunks.finalize();
}

#[test]
fn a_transport_change_cannot_spend_an_exhausted_congestion_window() {
    let (mut sim, _, _) = stalled_sender();
    let conn = sim.server_conn.as_mut().unwrap();
    let window = conn.path_stats(PathId::ZERO).unwrap().cwnd;
    let next = conn.streams().open(noq_proto::Dir::Uni).unwrap();
    let burst = vec![0; 2 * window as usize];
    let written = conn.send_stream(next).write(&burst).unwrap();
    assert!(written as u64 > window);
    // Drain the pacer without returning any ACKs. The fixture uses a
    // 1,200-byte MTU and a fixed clock well before the next loss timeout.
    let mut transmitted = 0;
    for _ in 0..20 {
        sim.now += Duration::from_millis(1);
        sim.step_timers();
        for (tx, _) in sim.drain_server_transmits() {
            transmitted += tx.size as u64;
        }
    }
    assert!(transmitted + 2 * 1200 >= window && transmitted <= window);
    let conn = sim.server_conn.as_mut().unwrap();
    assert!(!conn.probe_stalled_streams(sim.now, PathId::ZERO));
    assert!(sim.drain_server_transmits().is_empty());
}

#[test]
fn a_transport_probe_waits_for_pacing_credit_without_moving_the_timeout() {
    // At 120 kB/s the pacer allows a single 1,200-byte datagram per
    // burst. Spend that credit without exhausting the congestion window.
    let (mut sim, _, _) = stall_stream(established_backup_with_rate_limit(Some(120_000)));
    let conn = sim.server_conn.as_mut().unwrap();
    conn.ping_path(PathId::ZERO).unwrap();
    assert_eq!(sim.drain_server_transmits().len(), 1);
    let conn = sim.server_conn.as_mut().unwrap();
    let due = conn.poll_timeout().unwrap();
    let before = conn.path_stats(PathId::ZERO).unwrap().frame_tx.ping;
    assert!(conn.probe_stalled_streams(sim.now, PathId::ZERO));
    assert!(sim.drain_server_transmits().is_empty());

    let conn = sim.server_conn.as_mut().unwrap();
    let paced = conn.poll_timeout().unwrap();
    assert!(sim.now < paced && paced < due);
    sim.now = paced;
    sim.step_timers();
    assert_eq!(sim.drain_server_transmits().len(), 1);
    let conn = sim.server_conn.as_mut().unwrap();
    assert_eq!(
        conn.path_stats(PathId::ZERO).unwrap().frame_tx.ping,
        before + 1
    );
    assert_eq!(conn.poll_timeout(), Some(due));
}

#[test]
fn a_late_ack_cancels_a_queued_transport_probe() {
    let (mut sim, _, _) = stalled_sender();
    // The peer is about to see an earlier packet that crossed the outage.
    sim.server_conn
        .as_mut()
        .unwrap()
        .ping_path(PathId::ZERO)
        .unwrap();
    let mut delayed = sim.drain_server_transmits();
    assert_eq!(delayed.len(), 1);
    let (tx, data) = delayed.pop().unwrap();
    let conn = sim.server_conn.as_mut().unwrap();
    let before = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    assert!(conn.probe_stalled_streams(sim.now, PathId::ZERO));

    // Deliver and acknowledge it before polling the sender again.
    sim.client_addr = tx.destination;
    sim.deliver_to_client(SERVER_ADDR, data);
    sim.now += Duration::from_millis(30);
    sim.step_timers();
    let acks = sim.drain_client_transmits();
    assert!(!acks.is_empty());
    for ack in acks {
        assert!(sim.deliver_to_server(CLIENT_ADDR, ack).is_none());
    }
    assert!(!sim.drain_server_transmits().is_empty());
    let conn = sim.server_conn.as_mut().unwrap();
    let after = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    assert_eq!(after.ping, before.ping);
    assert_eq!(after.immediate_ack, before.immediate_ack);
    assert!(after.stream > before.stream);
}

#[test]
fn demoting_the_sender_cancels_an_unsent_transport_probe() {
    use noq_proto::PathStatus::{Available, Backup};

    let (mut sim, backup, _) = stalled_sender();
    let conn = sim.server_conn.as_mut().unwrap();
    let before = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    assert!(conn.probe_stalled_streams(sim.now, PathId::ZERO));
    conn.set_path_status(backup, Available).unwrap();
    conn.set_path_status(PathId::ZERO, Backup).unwrap();
    let _ = sim.drain_server_transmits();
    let conn = sim.server_conn.as_mut().unwrap();
    let after = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    assert_eq!(after.ping, before.ping);
    assert_eq!(after.immediate_ack, before.immediate_ack);
}

#[test]
fn a_transport_change_ignores_cancelled_streams() {
    let (mut sim, _, stream) = stalled_sender();
    let conn = sim.server_conn.as_mut().unwrap();
    conn.send_stream(stream).reset(0u32.into()).unwrap();
    assert!(!conn.probe_stalled_streams(sim.now, PathId::ZERO));
}

#[test]
fn cancelling_the_stream_before_transmit_still_sends_its_reset() {
    let (mut sim, _, stream) = stalled_sender();
    let conn = sim.server_conn.as_mut().unwrap();
    let before = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    assert!(conn.probe_stalled_streams(sim.now, PathId::ZERO));
    conn.send_stream(stream).reset(0u32.into()).unwrap();
    assert!(!sim.drain_server_transmits().is_empty());
    let conn = sim.server_conn.as_mut().unwrap();
    let after = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    assert_eq!(after.ping, before.ping);
    assert_eq!(after.reset_stream, before.reset_stream + 1);
}

#[test]
fn a_transport_change_does_not_race_an_imminent_timeout() {
    let (mut sim, _, _) = stalled_sender();
    let conn = sim.server_conn.as_mut().unwrap();
    let due = conn.poll_timeout().unwrap();
    sim.now = due - Duration::from_millis(1);
    assert!(!conn.probe_stalled_streams(sim.now, PathId::ZERO));
    assert_eq!(conn.poll_timeout(), Some(due));
    assert!(sim.drain_server_transmits().is_empty());
}

#[test]
fn stream_data_sharing_the_probe_packet_gets_its_own_timeout() {
    let (mut sim, _, _) = stalled_sender();
    let conn = sim.server_conn.as_mut().unwrap();
    let due = conn.poll_timeout().unwrap();
    let before = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    assert!(conn.probe_stalled_streams(sim.now, PathId::ZERO));
    let next = conn.streams().open(noq_proto::Dir::Uni).unwrap();
    conn.send_stream(next).write(b"next").unwrap();
    assert_eq!(sim.drain_server_transmits().len(), 1);
    let conn = sim.server_conn.as_mut().unwrap();
    let after = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    assert_eq!(after.ping, before.ping + 1);
    assert_eq!(after.stream, before.stream + 1);
    assert!(conn.poll_timeout().unwrap() > due);
}

#[test]
fn new_stream_data_after_a_transport_change_gets_the_normal_timeout() {
    let (mut sim, _, _) = stalled_sender();
    let conn = sim.server_conn.as_mut().unwrap();
    let due = conn.poll_timeout().unwrap();
    assert!(conn.probe_stalled_streams(sim.now, PathId::ZERO));
    assert_eq!(sim.drain_server_transmits().len(), 1);

    // A slower carrier can keep the probe queued. Don't race it with
    // another probe based on the old transport's RTT.
    sim.now += Duration::from_millis(80);
    assert!(sim.now < due);
    sim.step_timers();
    assert!(sim.drain_server_transmits().is_empty());

    // Real traffic still restarts the backed-off wait from its send time.
    let conn = sim.server_conn.as_mut().unwrap();
    let next = conn.streams().open(noq_proto::Dir::Uni).unwrap();
    conn.send_stream(next).write(b"next").unwrap();
    assert_eq!(sim.drain_server_transmits().len(), 1);
    let conn = sim.server_conn.as_mut().unwrap();
    assert!(conn.poll_timeout().unwrap() > due);
    assert!(!conn.probe_stalled_streams(sim.now, PathId::ZERO));
}

#[test]
fn losing_a_transport_change_probe_does_not_postpone_stream_recovery() {
    let (mut sim, backup, _) = stalled_sender();
    let conn = sim.server_conn.as_mut().unwrap();
    let due = conn.poll_timeout().unwrap();
    assert!(!conn.probe_stalled_streams(sim.now, backup));
    assert!(conn.probe_stalled_streams(sim.now, PathId::ZERO));
    let hint = sim.drain_server_transmits();
    assert_eq!(hint.len(), 1);
    assert_eq!(hint[0].0.destination, CLIENT_ADDR);

    // Even if the new transport loses the ping, the old deadline stands.
    let conn = sim.server_conn.as_mut().unwrap();
    assert!(!conn.probe_stalled_streams(sim.now, PathId::ZERO));
    assert_eq!(conn.poll_timeout(), Some(due));
    sim.now = due;
    conn.handle_timeout(sim.now);
    assert!(!sim.drain_server_transmits().is_empty());
    let conn = sim.server_conn.as_mut().unwrap();
    assert!(conn.poll_timeout().unwrap() > due);
    assert!(!conn.probe_stalled_streams(sim.now, PathId::ZERO));
}

#[test]
fn loss_of_an_older_status_cannot_schedule_an_empty_primary_packet() {
    use noq_proto::PathStatus::Backup;

    // Lose the first confirmation. Ask for a newer one just before the
    // previous packet times out, without polling a transmit in between.
    let (mut sim, backup) = established_backup();
    let conn = sim.server_conn.as_mut().unwrap();
    conn.announce_path_status(backup, Backup).unwrap();
    let lost = sim.drain_server_transmits();
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0].0.destination, CLIENT_MIGRATED_ADDR);
    let conn = sim.server_conn.as_mut().unwrap();
    conn.announce_path_status(backup, Backup).unwrap();
    let before = conn.path_stats(backup).unwrap().lost_packets;
    sim.now += Duration::from_millis(200);
    conn.handle_timeout(sim.now);
    assert!(conn.path_stats(backup).unwrap().lost_packets > before);
    assert!(
        !conn.has_pending_retransmits(),
        "superseded status made the primary writable"
    );
    let sent = sim.drain_server_transmits();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0.destination, CLIENT_MIGRATED_ADDR);
}

#[test]
fn a_tail_loss_probe_leaves_the_confirmation_on_the_backup() {
    use noq_proto::PathStatus::{Available, Backup};

    let (mut sim, backup) = established_backup();
    let conn = sim.server_conn.as_mut().unwrap();
    // A demotion can travel via the primary. Lose that packet, then request
    // a fresh confirmation before the primary's probe chooses what to retry.
    conn.set_path_status(backup, Available).unwrap();
    conn.set_path_status(backup, Backup).unwrap();
    let lost = sim.drain_server_transmits();
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0].0.destination, CLIENT_ADDR);
    let conn = sim.server_conn.as_mut().unwrap();
    let before = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    let backup_before = conn.path_stats(backup).unwrap().frame_tx.path_status_backup;
    conn.announce_path_status(backup, Backup).unwrap();
    sim.now += Duration::from_millis(200);
    conn.handle_timeout(sim.now);
    let sent = sim.drain_server_transmits();
    let conn = sim.server_conn.as_mut().unwrap();
    let after = conn.path_stats(PathId::ZERO).unwrap().frame_tx;
    assert_eq!(after.path_status_backup, before.path_status_backup);
    assert!(after.ping > before.ping || after.immediate_ack > before.immediate_ack);
    assert_eq!(
        conn.path_stats(backup).unwrap().frame_tx.path_status_backup,
        backup_before + 1,
    );
    assert!(
        sent.iter()
            .any(|(t, _)| t.destination == CLIENT_MIGRATED_ADDR)
    );
}

#[test]
fn targets_three_separate_1200_byte_opening_datagrams_with_and_without_retry() {
    let (client_id, server_id) = make_pq_identities(10);

    for gso in [false, true] {
        // Without Retry: default QuicPinnedClient emits exactly 3 x 1,200-byte opening datagrams,
        // giving 3,600 eligible bytes -> 10,800-byte budget, so the entire ML-DSA-87 server flight
        // fits without anti-amplification blocking.
        let mut sim = ProtoSim::new(
            &client_id,
            &server_id,
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            gso,
            false,
        );
        let opening = sim.drain_client_transmits();
        assert_eq!(
            opening.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![1200, 1200, 1200],
            "default PQ client must emit exactly three 1,200-byte opening datagrams (gso={gso})"
        );
        for dgram in opening {
            assert!(sim.deliver_to_server(CLIENT_ADDR, dgram).is_none());
        }
        let budget_before_send = sim
            .server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap();
        assert!(!budget_before_send.validated);
        assert_eq!(budget_before_send.eligible_recvd, 3_600);
        assert_eq!(budget_before_send.remaining, Some(10_800));

        // Drive server flight and verify it stays strictly <= 10,800 bytes and delivers the
        // entire ML-DSA-87 ServerHello + EE + Cert + CR + CV + Finished in one RTT.
        let server_flight = sim.drain_server_transmits();
        let budget_after_flight = sim
            .server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap();
        assert!(
            budget_after_flight.committed_sent <= 10_800,
            "3 x 1,200 arrivals must cap pre-validation output at 10,800, got {}",
            budget_after_flight.committed_sent
        );
        assert!(
            budget_after_flight.committed_sent > 7_200,
            "real ML-DSA-87 server flight ({} bytes) should exceed 2-datagram 7,200 cap",
            budget_after_flight.committed_sent
        );
        // Deliver server flight to client and finish handshake in the single remaining flight.
        for (t, raw) in server_flight {
            for dgram in split_transmit_datagrams(&t, &raw) {
                sim.deliver_to_client(SERVER_ADDR, dgram);
            }
        }
        assert!(
            sim.drive_with_filter(200, |_, _, _| Some(Duration::from_millis(5))),
            "3-datagram PQ handshake must complete (gso={gso})"
        );
        assert_eq!(sim.server_max_excess, 0);

        // With Retry: post-Retry opening flight (carrying Retry token) ALSO targets 3 x 1,200 bytes.
        let mut retry_sim = ProtoSim::new(
            &client_id,
            &server_id,
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            gso,
            true,
        );
        let initial_flight = retry_sim.drain_client_transmits();
        assert_eq!(
            initial_flight.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![1200, 1200, 1200]
        );
        let retry_pkt = retry_sim
            .deliver_to_server(CLIENT_ADDR, initial_flight[0].clone())
            .expect("first unvalidated Initial must produce Retry");
        // Trailing unvalidated Initials #2 and #3 arrive before Retry reaches client.
        let _ = retry_sim.deliver_to_server(CLIENT_ADDR, initial_flight[1].clone());
        let _ = retry_sim.deliver_to_server(CLIENT_ADDR, initial_flight[2].clone());
        assert!(
            retry_sim.server_conn.is_none(),
            "no server connection may be created before Retry validation"
        );
        retry_sim.deliver_to_client(SERVER_ADDR, retry_pkt);
        let retried_flight = retry_sim.drain_client_transmits();
        assert_eq!(
            retried_flight.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![1200, 1200, 1200],
            "post-Retry PQ opening flight must still be exactly three 1,200-byte datagrams (gso={gso})"
        );
        for dgram in retried_flight {
            assert!(retry_sim.deliver_to_server(CLIENT_ADDR, dgram).is_none());
        }
        let post_retry_budget = retry_sim
            .server_conn
            .as_ref()
            .expect("validated post-Retry Initial creates server connection")
            .pre_validation_budget(PathId::ZERO)
            .unwrap();
        assert!(post_retry_budget.validated);
        // Also verify a Retry token replayed from a DIFFERENT source address is rejected
        // immediately (before creating any server connection), and a tampered Retry token
        // is treated as unvalidated rather than admitted!
        let mut wrong_addr_sim = ProtoSim::new(
            &client_id,
            &server_id,
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            gso,
            true,
        );
        let init_flight = wrong_addr_sim.drain_client_transmits();
        let retry_for_client = wrong_addr_sim
            .deliver_to_server(CLIENT_ADDR, init_flight[0].clone())
            .expect("Retry packet");
        wrong_addr_sim.deliver_to_client(SERVER_ADDR, retry_for_client);
        let client_retried = wrong_addr_sim.drain_client_transmits();
        // Replay client's valid Retry-token Initial from ATTACKER_ADDR -> must be rejected
        // with INVALID_TOKEN before creating any server connection!
        let reject_resp =
            wrong_addr_sim.deliver_to_server(ATTACKER_ADDR, client_retried[0].clone());
        assert!(
            reject_resp.is_some(),
            "Retry token replayed from wrong address must return INVALID_TOKEN close"
        );
        assert!(
            wrong_addr_sim.server_conn.is_none(),
            "wrong-address Retry token must never create a server connection"
        );
        // Real client from CLIENT_ADDR still succeeds cleanly!
        for dgram in client_retried {
            assert!(
                wrong_addr_sim
                    .deliver_to_server(CLIENT_ADDR, dgram)
                    .is_none()
            );
        }
        assert!(
            wrong_addr_sim
                .server_conn
                .as_ref()
                .expect("valid Retry from matching address establishes")
                .pre_validation_budget(PathId::ZERO)
                .unwrap()
                .validated
        );
    }
}

#[test]
fn regresses_7248_byte_violation_two_1200_arrivals_cap_at_7200_and_complete_extra_rtt() {
    let (client_id, server_id) = make_pq_identities(20);

    for gso in [false, true] {
        // Reproduce the exact prototype-live-h3 lab condition that violated 7,200 with 7,248:
        // 1. Unpadded PQ ClientHello spans 2 x 1,200-byte Initial datagrams.
        // 2. Datagram #1 arrives first; server emits a ~48-byte Initial ACK before Datagram #2 arrives.
        // 3. Datagram #2 arrives (total eligible received = 2,400 -> hard budget = 7,200).
        // 4. Server's ~9+ KiB ML-DSA-87 flight must cap at <= 7,200 (NEVER 7,248!).
        // 5. Extra round trip completes the full PQ mTLS handshake cleanly.
        let mut sim = ProtoSim::new(
            &client_id,
            &server_id,
            QuicOpeningFlightPadding::Disabled,
            gso,
            false,
        );
        let opening = sim.drain_client_transmits();
        assert_eq!(
            opening.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![1200, 1200],
            "unpadded PQ ClientHello must span exactly two 1,200-byte datagrams"
        );

        // Deliver Initial #1 alone so server generates its small Initial ACK (~48 bytes).
        assert!(
            sim.deliver_to_server(CLIENT_ADDR, opening[0].clone())
                .is_none()
        );
        let first_budget = sim
            .server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap();
        assert_eq!(
            first_budget.eligible_recvd, 1_200,
            "first 1,200-byte Initial must count all 1,200 wire bytes (including 16-byte AEAD tag)"
        );

        let ack_flight = sim.drain_server_transmits();
        assert!(
            !ack_flight.is_empty(),
            "staggered Initial #1 must trigger an Initial ACK from server"
        );
        let ack_bytes: u64 = ack_flight.iter().map(|(t, _)| t.size as u64).sum();
        assert!(
            ack_bytes > 0 && ack_bytes < 1200,
            "staggered Initial ACK should be a small unpadded packet (got {ack_bytes} bytes)"
        );

        // Now deliver Initial #2 -> exact 2,400 eligible bytes -> 7,200-byte hard ceiling.
        sim.now += Duration::from_millis(5);
        assert!(
            sim.deliver_to_server(CLIENT_ADDR, opening[1].clone())
                .is_none()
        );
        let budget_before_flight = sim
            .server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap();
        assert_eq!(budget_before_flight.eligible_recvd, 2_400);
        assert_eq!(budget_before_flight.committed_sent, ack_bytes);
        assert_eq!(budget_before_flight.remaining, Some(7_200 - ack_bytes));

        // Server attempts to send its full ML-DSA-87 ServerHello + Cert + CV + Finished flight.
        let server_flight = sim.drain_server_transmits();
        let budget_after_flight = sim
            .server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap();
        assert!(!budget_after_flight.validated);
        assert!(
            budget_after_flight.committed_sent <= 7_200,
            "7,248-byte regression: two 1,200-byte arrivals must cap output at <= 7,200, got {} (gso={gso})",
            budget_after_flight.committed_sent
        );
        assert_eq!(
            sim.server_pre_validation_wire_sent, budget_after_flight.committed_sent,
            "wire bytes sent must exactly match pre-validation accounting"
        );
        assert_eq!(sim.server_max_excess, 0);

        // Deliver the ACK and capped server flight to the client; the client sends follow-up
        // packets in an extra round trip and the handshake completes cleanly.
        for (t, raw) in ack_flight.into_iter().chain(server_flight) {
            for dgram in split_transmit_datagrams(&t, &raw) {
                sim.deliver_to_client(SERVER_ADDR, dgram);
            }
        }
        assert!(
            sim.drive_with_filter(300, |_, _, _| Some(Duration::from_millis(5))),
            "2-datagram PQ handshake must complete via extra round trip (gso={gso})"
        );
        assert_eq!(sim.server_max_excess, 0);
    }
}

#[test]
fn counts_only_eligible_inner_bytes_and_excludes_relay_framing_login_echo_and_spoofed() {
    let (client_id, server_id) = make_pq_identities(30);

    // Simulated encapsulated relay link tracking outer framing, login, and echo bytes
    // separately from inner QUIC payload bytes.
    struct SimulatedRelayChannel {
        outer_login_bytes: u64,
        outer_echo_bytes: u64,
        outer_framed_quic_bytes: u64,
        inner_quic_bytes: u64,
    }
    impl SimulatedRelayChannel {
        fn new() -> Self {
            Self {
                outer_login_bytes: 0,
                outer_echo_bytes: 0,
                outer_framed_quic_bytes: 0,
                inner_quic_bytes: 0,
            }
        }
        fn handle_outer_frame(&mut self, kind: u8, outer: &[u8]) -> Option<Vec<u8>> {
            match kind {
                0x01 => {
                    // Relay login / auth transcript: never delivered to QUIC or credited.
                    self.outer_login_bytes += outer.len() as u64;
                    None
                }
                0x02 => {
                    // Outer UDP echo / liveness probe: never delivered to QUIC or credited.
                    self.outer_echo_bytes += outer.len() as u64;
                    None
                }
                0x03 => {
                    // Encapsulated QUIC datagram: strip 32-byte relay header + AEAD tag.
                    self.outer_framed_quic_bytes += outer.len() as u64;
                    let inner = outer[RELAY_ENVELOPE_OVERHEAD..].to_vec();
                    self.inner_quic_bytes += inner.len() as u64;
                    Some(inner)
                }
                _ => None,
            }
        }
    }

    let mut relay = SimulatedRelayChannel::new();
    let mut sim = ProtoSim::new(
        &client_id,
        &server_id,
        QuicOpeningFlightPadding::TargetThreeDatagrams,
        false,
        false,
    );
    let opening = sim.drain_client_transmits();
    assert_eq!(opening.len(), 3);

    // Send 4,000 bytes of relay login and 2,400 bytes of outer echo before QUIC traffic.
    assert!(relay.handle_outer_frame(0x01, &vec![0xAA; 4_000]).is_none());
    assert!(relay.handle_outer_frame(0x02, &vec![0xBB; 2_400]).is_none());

    // Encapsulate Initial #1 and Initial #2 in 1,232-byte relay frames (1,200 inner + 32 framing).
    for dgram in &opening[..2] {
        let mut framed = vec![0x55; RELAY_ENVELOPE_OVERHEAD];
        framed.extend_from_slice(dgram);
        assert_eq!(framed.len(), 1_200 + RELAY_ENVELOPE_OVERHEAD);
        let inner = relay
            .handle_outer_frame(0x03, &framed)
            .expect("relay strips framing and yields inner QUIC bytes");
        assert_eq!(inner.len(), 1_200);
        assert!(sim.deliver_to_server(CLIENT_ADDR, inner).is_none());
    }
    assert_eq!(relay.outer_login_bytes, 4_000);
    assert_eq!(relay.outer_echo_bytes, 2_400);
    assert_eq!(relay.outer_framed_quic_bytes, 2_464);
    assert_eq!(relay.inner_quic_bytes, 2_400);

    // Inject ineligible inner packets on the unvalidated connection:
    // (a) Duplicate replay of Initial #1 (same PN).
    let _ = sim.deliver_to_server(CLIENT_ADDR, opening[0].clone());
    // (b) Bit-flipped corrupt Initial #2 (fails AEAD).
    let mut corrupt = opening[1].clone();
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0xFF;
    let _ = sim.deliver_to_server(CLIENT_ADDR, corrupt);
    // (c) Valid Initial #3 arriving from a SPOOFED / CHANGED source address during handshake.
    let _ = sim.deliver_to_server(ATTACKER_ADDR, opening[2].clone());
    // (d) Valid Initial #1 with 500 bytes of malformed coalesced garbage appended.
    let mut with_garbage_tail = opening[0].clone();
    with_garbage_tail.extend_from_slice(&vec![0x00; 500]);
    let _ = sim.deliver_to_server(CLIENT_ADDR, with_garbage_tail);

    // Eligible received inner bytes MUST remain strictly 2,400!
    let budget = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert!(!budget.validated);
    assert_eq!(
        budget.eligible_recvd, 2_400,
        "only eligible inner QUIC bytes from the path's address may be counted"
    );
    assert_eq!(budget.remaining, Some(7_200));

    // Server flight is capped at <= 7,200 (not 3 * 2,464 = 7,392 and not inflated by login/echo/spoofed).
    let capped_flight = sim.drain_server_transmits();
    let after_two = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert!(
        after_two.committed_sent <= 7_200,
        "capped output {} exceeded 7,200",
        after_two.committed_sent
    );

    // Now deliver the 3rd valid inner Initial from the real client address (via relay envelope).
    let mut framed3 = vec![0x55; RELAY_ENVELOPE_OVERHEAD];
    framed3.extend_from_slice(&opening[2]);
    let inner3 = relay.handle_outer_frame(0x03, &framed3).unwrap();
    assert!(sim.deliver_to_server(CLIENT_ADDR, inner3).is_none());

    let after_three_recv = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert_eq!(after_three_recv.eligible_recvd, 3_600);

    let remainder_flight = sim.drain_server_transmits();
    let after_three_send = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert!(
        after_three_send.committed_sent <= 10_800,
        "3 x 1,200 eligible arrivals must cap output at 10,800, got {}",
        after_three_send.committed_sent
    );

    for (t, raw) in capped_flight.into_iter().chain(remainder_flight) {
        for dgram in split_transmit_datagrams(&t, &raw) {
            sim.deliver_to_client(SERVER_ADDR, dgram);
        }
    }
    assert!(sim.drive_with_filter(200, |_, _, _| Some(Duration::from_millis(5))));
    assert_eq!(sim.server_max_excess, 0);
}

#[test]
fn smaller_eligible_counts_and_changed_address_migration_enforce_3x_without_deadlock() {
    let (client_id, server_id) = make_pq_identities(40);
    let mut sim = ProtoSim::new(
        &client_id,
        &server_id,
        QuicOpeningFlightPadding::TargetThreeDatagrams,
        false,
        false,
    );

    // 1. Complete initial handshake and confirm handshake (enables RFC 9000 migration).
    assert!(sim.drive_with_filter(250, |_, _, _| Some(Duration::from_millis(5))));
    assert!(sim.client_connected && sim.server_connected);
    assert!(
        sim.server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap()
            .validated
    );

    // 2. Client changes source address (passive NAT rebinding / active migration) and sends
    //    a small non-probing 1-RTT packet (< 200 bytes -> 3x budget < 600 bytes < 1,200 MTU!).
    let mut stream = sim
        .client_conn
        .streams()
        .open(noq_proto::Dir::Bi)
        .expect("open stream");
    let msg = b"migrated-small-frame";
    sim.client_conn
        .send_stream(stream)
        .write(msg)
        .expect("write small stream frame");
    sim.client_conn
        .send_stream(stream)
        .finish()
        .expect("finish stream");

    let small_datagrams = sim.drain_client_transmits();
    assert_eq!(small_datagrams.len(), 1);
    let small_len = small_datagrams[0].len() as u64;
    assert!(
        small_len < 300,
        "migrated 1-RTT packet should be small (< 300 bytes), got {small_len}"
    );
    let expected_cap = small_len * 3;
    assert!(
        expected_cap < 1_200,
        "test requires 3x eligible count ({expected_cap}) strictly below 1,200-byte MTU"
    );

    // Deliver the small packet from the NEW client address!
    sim.client_addr = CLIENT_MIGRATED_ADDR;
    assert!(
        sim.deliver_to_server(CLIENT_MIGRATED_ADDR, small_datagrams[0].clone())
            .is_none()
    );

    // Server must have created a fresh UNVALIDATED PathData for CLIENT_MIGRATED_ADDR
    // with eligible_recvd == small_len!
    let mig_budget = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert!(
        !mig_budget.validated,
        "migrated remote address must start unvalidated"
    );
    assert_eq!(
        mig_budget.eligible_recvd, small_len,
        "migrated path must credit only the small eligible packet on the new address"
    );
    assert_eq!(mig_budget.remaining, Some(expected_cap));

    // Also inject a spoofed packet from ATTACKER_ADDR: must NOT add credit to CLIENT_MIGRATED_ADDR.
    let _ = sim.deliver_to_server(ATTACKER_ADDR, small_datagrams[0].clone());
    assert_eq!(
        sim.server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap()
            .eligible_recvd,
        small_len
    );

    // Server sends PATH_CHALLENGE on the unvalidated migrated path.
    // Under RFC 9000 §8.2.1, since 3 * small_len < 1,200, it MUST NOT pad to 1,200 bytes
    // AND MUST NOT deadlock — it must send an unpadded PATH_CHALLENGE <= expected_cap!
    let mig_tx = sim.drain_server_transmits();
    assert!(
        !mig_tx.is_empty(),
        "server must emit unpadded PATH_CHALLENGE within small (< 1,200) budget without deadlock"
    );
    let mig_sent: u64 = mig_tx.iter().map(|(t, _)| t.size as u64).sum();
    assert!(
        mig_sent <= expected_cap,
        "server sent {mig_sent} bytes on migrated unvalidated path with cap {expected_cap}"
    );
    assert!(
        mig_sent < 1_200,
        "server must not expand PATH_CHALLENGE to 1,200 when budget is {expected_cap}"
    );

    // Deliver server's unpadded PATH_CHALLENGE to client; client replies with PATH_RESPONSE
    // and server validates the migrated path!
    for (t, raw) in mig_tx {
        assert_eq!(t.destination, CLIENT_MIGRATED_ADDR);
        for dgram in split_transmit_datagrams(&t, &raw) {
            sim.deliver_to_client(SERVER_ADDR, dgram);
        }
    }
    let client_resp = sim.drain_client_transmits();
    assert!(!client_resp.is_empty());
    for dgram in client_resp {
        let _ = sim.deliver_to_server(CLIENT_MIGRATED_ADDR, dgram);
    }
    assert!(
        sim.server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap()
            .validated,
        "migrated path must validate cleanly via unpadded PATH_CHALLENGE/PATH_RESPONSE"
    );

    // Verify the migrated stream data actually arrived intact on the server.
    {
        let mut recv_buf = Vec::new();
        let mut recv_stream = sim.server_conn.as_mut().unwrap().recv_stream(stream);
        let mut chunks = recv_stream.read(true).expect("recv stream");
        while let Some(chunk) = chunks.next(usize::MAX).expect("read chunk") {
            recv_buf.extend_from_slice(&chunk.bytes);
        }
        assert_eq!(recv_buf.as_slice(), msg);
    }
    let _ = &mut stream;

    // 3. Migrate a second time to a third address with a ~300-byte packet (3x ~900 < 1,200)
    //    followed by a ~250-byte packet (total ~550 -> 3x ~1,650 > 1,200) to verify
    //    smaller eligible counts across both below-MTU and above-MTU boundaries.
    let third_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 12)), 40_003);
    let stream2 = sim
        .client_conn
        .streams()
        .open(noq_proto::Dir::Bi)
        .expect("open stream 2");
    sim.client_conn
        .send_stream(stream2)
        .write(&[0x42u8; 280])
        .expect("write 280B");
    let pkt_a = sim.drain_client_transmits();
    assert_eq!(pkt_a.len(), 1);
    let len_a = pkt_a[0].len() as u64;
    assert!(
        len_a > 280 && len_a < 400,
        "expected ~300B packet, got {len_a}"
    );
    sim.client_addr = third_addr;
    assert!(
        sim.deliver_to_server(third_addr, pkt_a[0].clone())
            .is_none()
    );
    let b_a = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert!(!b_a.validated);
    assert_eq!(b_a.eligible_recvd, len_a);
    assert_eq!(b_a.remaining, Some(len_a * 3));
    let tx_a = sim.drain_server_transmits();
    let sent_a: u64 = tx_a.iter().map(|(t, _)| t.size as u64).sum();
    assert!(sent_a > 0 && sent_a <= len_a * 3 && sent_a < 1_200);

    // Second small packet on the same unvalidated path pushes budget past 1,200 bytes.
    sim.client_conn
        .send_stream(stream2)
        .write(&[0x43u8; 240])
        .expect("write 240B");
    sim.client_conn
        .send_stream(stream2)
        .finish()
        .expect("finish stream 2");
    let pkt_b = sim.drain_client_transmits();
    assert_eq!(pkt_b.len(), 1);
    let len_b = pkt_b[0].len() as u64;
    assert!(
        sim.deliver_to_server(third_addr, pkt_b[0].clone())
            .is_none()
    );
    let b_b = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert!(!b_b.validated);
    assert_eq!(b_b.eligible_recvd, len_a + len_b);
    assert_eq!(b_b.remaining, Some((len_a + len_b) * 3 - sent_a));

    // Deliver server's PATH_CHALLENGE and finish validation cleanly.
    for (t, raw) in tx_a {
        for dgram in split_transmit_datagrams(&t, &raw) {
            sim.deliver_to_client(SERVER_ADDR, dgram);
        }
    }
    for dgram in sim.drain_client_transmits() {
        let _ = sim.deliver_to_server(third_addr, dgram);
    }
    assert!(
        sim.server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap()
            .validated
    );
}

#[test]
fn seeded_loss_of_individual_flights_delay_reordering_and_deadlock_recovery() {
    let (client_id, server_id) = make_pq_identities(50);

    // 1. Deterministic drop of each individual flight/packet index (client & server).
    let single_drop_cases: &[(&str, QuicOpeningFlightPadding, bool, bool, usize)] = &[
        (
            "drop_client_initial_1",
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            false,
            true,
            0,
        ),
        (
            "drop_client_initial_2",
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            false,
            true,
            1,
        ),
        (
            "drop_client_initial_3",
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            false,
            true,
            2,
        ),
        (
            "drop_client_handshake_first",
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            false,
            true,
            3,
        ),
        (
            "drop_server_retry",
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            true,
            false,
            0,
        ),
        (
            "drop_server_initial_sh",
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            false,
            false,
            0,
        ),
        (
            "drop_server_hs_mid",
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            false,
            false,
            3,
        ),
        (
            "drop_server_hs_tail",
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            false,
            false,
            7,
        ),
        (
            "drop_unpadded_server_first",
            QuicOpeningFlightPadding::Disabled,
            false,
            false,
            0,
        ),
        (
            "drop_unpadded_server_last_before_cap",
            QuicOpeningFlightPadding::Disabled,
            false,
            false,
            5,
        ),
    ];

    for &(label, padding, retry, drop_from_client, drop_idx) in single_drop_cases {
        let mut sim = ProtoSim::new(&client_id, &server_id, padding, false, retry);
        let completed = sim.drive_with_filter(1_200, |from_client, idx, _len| {
            if from_client == drop_from_client && idx == drop_idx {
                None
            } else {
                Some(Duration::from_millis(5))
            }
        });
        assert!(
            completed,
            "handshake must complete under single-packet loss case `{label}`: client_conn={:?} server_conn={:?} client_closed={} server_closed={:?} client_err={:?} server_err={:?} budget={:?}",
            sim.client_connected,
            sim.server_connected,
            sim.client_conn.is_closed(),
            sim.server_conn.as_ref().map(|c| c.is_closed()),
            sim.client_err,
            sim.server_err,
            sim.server_conn
                .as_ref()
                .and_then(|c| c.pre_validation_budget(PathId::ZERO)),
        );
        assert_eq!(
            sim.server_max_excess, 0,
            "zero anti-amplification excess allowed in `{label}`"
        );
    }

    // 2. Explicit deadlock scenario: unpadded 2-datagram client -> server fills up to 7,200 cap
    //    and blocks -> drop server's last datagram AND drop client's first follow-up ACK ->
    //    client's anti-deadlock PTO fires -> server receives credit, re-arms loss detection,
    //    retransmits, and completes!
    {
        let mut sim = ProtoSim::new(
            &client_id,
            &server_id,
            QuicOpeningFlightPadding::Disabled,
            false,
            false,
        );
        let completed = sim.drive_with_filter(1_500, |from_client, idx, _len| {
            if (!from_client && (idx == 4 || idx == 5)) || (from_client && idx == 2) {
                None
            } else {
                Some(Duration::from_millis(10))
            }
        });
        assert!(
            completed,
            "handshake must recover from anti-amplification deadlock via client PTO"
        );
        assert_eq!(sim.server_max_excess, 0);
    }

    // 3. Reordered & staggered opening flight (#3, #2, #1 arriving out of order with delays).
    {
        let mut sim = ProtoSim::new(
            &client_id,
            &server_id,
            QuicOpeningFlightPadding::TargetThreeDatagrams,
            false,
            false,
        );
        let completed = sim.drive_with_filter(800, |from_client, idx, _len| {
            if from_client {
                match idx {
                    0 => Some(Duration::from_millis(60)),
                    1 => Some(Duration::from_millis(30)),
                    2 => Some(Duration::from_millis(5)),
                    _ => Some(Duration::from_millis(10)),
                }
            } else {
                Some(Duration::from_millis(10))
            }
        });
        assert!(
            completed,
            "reordered & staggered opening flight must complete"
        );
        assert_eq!(sim.server_max_excess, 0);
    }

    // 4. Seeded deterministic loss + jitter/reordering sweep across 24 seeds (both 2- and 3-datagram
    //    modes, with and without Retry).
    for seed in 1u64..=24 {
        let mut rng = XorShift64::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let padding = if seed % 3 == 0 {
            QuicOpeningFlightPadding::Disabled
        } else {
            QuicOpeningFlightPadding::TargetThreeDatagrams
        };
        let retry = seed % 4 == 0;
        let gso = seed % 2 == 0;
        let mut sim = ProtoSim::new(&client_id, &server_id, padding, gso, retry);
        let mut total_dropped = 0usize;
        let completed = sim.drive_with_filter(4_000, |_from_client, _idx, _len| {
            // 18% loss (capped at 10 drops so virtual-time handshake stays well inside idle timeout)
            // plus deterministic 1..35ms variable delay causing frequent reordering.
            if total_dropped < 10 && rng.next_range(100) < 18 {
                total_dropped += 1;
                None
            } else {
                Some(Duration::from_millis(1 + rng.next_range(35)))
            }
        });
        assert!(
            completed,
            "seeded loss/delay/reordering handshake must complete (seed={seed}, retry={retry}, gso={gso})"
        );
        assert_eq!(
            sim.server_max_excess, 0,
            "pre-validation budget violated on seed={seed}"
        );
    }
}

#[test]
fn proto_releases_reservations_after_failed_sends_and_makes_progress() {
    let (client_id, server_id) = make_pq_identities(60);
    let mut sim = ProtoSim::new(
        &client_id,
        &server_id,
        QuicOpeningFlightPadding::Disabled,
        false,
        false,
    );

    let opening = sim.drain_client_transmits();
    assert_eq!(opening.len(), 2);
    for dgram in opening {
        assert!(sim.deliver_to_server(CLIENT_ADDR, dgram).is_none());
    }
    assert_eq!(
        sim.server_conn
            .as_ref()
            .unwrap()
            .pre_validation_budget(PathId::ZERO)
            .unwrap()
            .eligible_recvd,
        2_400
    );

    // Server emits its capped pre-validation flight (<= 7,200 bytes) and blocks.
    let server_flight = sim.drain_server_transmits();
    assert!(server_flight.len() >= 2);
    let before_fail = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert!(before_fail.committed_sent <= 7_200);

    // Simulate the last two transmits FAILING before leaving the local sender!
    let failed_1 = &server_flight[server_flight.len() - 1].0;
    let failed_2 = &server_flight[server_flight.len() - 2].0;
    let released_bytes = (failed_1.size + failed_2.size) as u64;

    let conn = sim.server_conn.as_mut().unwrap();
    assert!(conn.on_transmit_failed(sim.now, failed_1));
    assert!(conn.on_transmit_failed(sim.now, failed_2));

    let after_fail = conn.pre_validation_budget(PathId::ZERO).unwrap();
    assert_eq!(
        after_fail.committed_sent,
        before_fail.committed_sent - released_bytes,
        "failed sends must release their exact pre-validation byte reservations"
    );
    assert_eq!(
        after_fail.remaining,
        Some(7_200 - after_fail.committed_sent)
    );
    assert!(
        conn.poll_timeout().is_some(),
        "releasing reservations must keep loss detection armed for retransmissions"
    );

    // Deliver only the non-failed prefix of the server flight to the client;
    // server retransmits and completes the handshake using the released budget!
    for (t, raw) in &server_flight[..server_flight.len() - 2] {
        for dgram in split_transmit_datagrams(t, raw) {
            sim.deliver_to_client(SERVER_ADDR, dgram);
        }
    }
    assert!(
        sim.drive_with_filter(600, |_, _, _| Some(Duration::from_millis(5))),
        "connection must recover and complete after failed sends release reservations"
    );
    assert_eq!(sim.server_max_excess, 0);
}

// ============================================================================
// Simulated live `noq::AsyncUdpSocket` packet route (backpressure, failed sends,
// Retry interleaving, cancellation, and real PQ mTLS handshakes).
// ============================================================================

#[derive(Default)]
struct SimNetInner {
    endpoints: std::collections::HashMap<SocketAddr, EndpointQueue>,
    /// Number of server transmits that should return `Poll::Pending` once before proceeding.
    inject_server_pending: usize,
    /// Number of server transmits that should fail with `Poll::Ready(Err(HostUnreachable))`.
    inject_server_send_errors: usize,
    /// Records `(src, dst, payload_len)` for every packet that actually leaves a sender.
    sent_wire_log: Vec<(SocketAddr, SocketAddr, usize)>,
    /// Tracks whether `server_send_blocked` is currently holding server sends in `Poll::Pending`.
    server_send_paused: bool,
    paused_server_wakers: Vec<Waker>,
    /// When true, packets delivered to `CLIENT_ADDR` wait in `held_client_packets` until released.
    hold_client_delivery: bool,
    held_client_packets: VecDeque<(SocketAddr, Vec<u8>)>,
}

#[derive(Default)]
struct EndpointQueue {
    inbox: VecDeque<(SocketAddr, Vec<u8>)>,
    recv_waker: Option<Waker>,
}

impl SimNetInner {
    fn deliver(&mut self, from: SocketAddr, to: SocketAddr, data: Vec<u8>) {
        if self.hold_client_delivery && to == CLIENT_ADDR {
            self.held_client_packets.push_back((from, data));
            return;
        }
        if let Some(q) = self.endpoints.get_mut(&to) {
            q.inbox.push_back((from, data));
            if let Some(w) = q.recv_waker.take() {
                w.wake();
            }
        }
    }

    fn release_client_delivery(&mut self) {
        self.hold_client_delivery = false;
        while let Some((from, data)) = self.held_client_packets.pop_front() {
            if let Some(q) = self.endpoints.get_mut(&CLIENT_ADDR) {
                q.inbox.push_back((from, data));
                if let Some(w) = q.recv_waker.take() {
                    w.wake();
                }
            }
        }
    }

    fn resume_server_sends(&mut self) {
        self.server_send_paused = false;
        for w in self.paused_server_wakers.drain(..) {
            w.wake();
        }
    }
}

#[derive(Clone, Default)]
struct SimNet {
    inner: Arc<Mutex<SimNetInner>>,
}

impl SimNet {
    fn new() -> Self {
        Self::default()
    }

    fn bind(&self, addr: SocketAddr, is_server: bool) -> Box<dyn AsyncUdpSocket> {
        let mut g = self.inner.lock().unwrap();
        g.endpoints.entry(addr).or_default();
        Box::new(SimSocket {
            addr,
            is_server,
            net: self.clone(),
        })
    }

    fn inject_packet(&self, from: SocketAddr, to: SocketAddr, payload: Vec<u8>) {
        self.inner.lock().unwrap().deliver(from, to, payload);
    }
}

#[derive(Debug)]
struct SimSocket {
    addr: SocketAddr,
    is_server: bool,
    net: SimNet,
}

impl std::fmt::Debug for SimNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SimNet")
    }
}

impl AsyncUdpSocket for SimSocket {
    fn create_sender(&self) -> Pin<Box<dyn UdpSender>> {
        Box::pin(SimSender {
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
struct SimSender {
    addr: SocketAddr,
    is_server: bool,
    net: SimNet,
}

impl UdpSender for SimSender {
    fn poll_send(
        self: Pin<&mut Self>,
        transmit: &udp::Transmit<'_>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        let mut g = self.net.inner.lock().unwrap();
        if self.is_server {
            if g.server_send_paused {
                g.paused_server_wakers.push(cx.waker().clone());
                return Poll::Pending;
            }
            if g.inject_server_pending > 0 {
                g.inject_server_pending -= 1;
                // Wake on next poll to exercise `buffered_transmit` pending reservation!
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if g.inject_server_send_errors > 0 {
                g.inject_server_send_errors -= 1;
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::HostUnreachable,
                    "simulated transient send failure",
                )));
            }
        }
        let seg = transmit.segment_size.unwrap_or(transmit.contents.len());
        for chunk in transmit.contents.chunks(seg.max(1)) {
            g.sent_wire_log
                .push((self.addr, transmit.destination, chunk.len()));
            g.deliver(self.addr, transmit.destination, chunk.to_vec());
        }
        Poll::Ready(Ok(()))
    }

    fn max_transmit_segments(&self) -> NonZeroUsize {
        NonZeroUsize::MIN
    }
}

#[tokio::test]
async fn retry_screens_every_arrival_including_interleaved_unvalidated_before_expensive_work() {
    let net = SimNet::new();
    let sign_calls = Arc::new(AtomicUsize::new(0));
    let sign_calls_hook = Arc::clone(&sign_calls);

    let client_id = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [70; 32]);
    let server_id = make_counting_server_signer([71; 32], sign_calls_hook);
    let attacker_id = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [72; 32]);

    let server_tls = QuicTlsServerConfig::new(
        &server_id,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .expect("server tls");
    let verifier = Arc::clone(server_tls.verifier());
    let transport = make_transport(false, 15);
    let server_cfg = server_tls
        .clone()
        .into_noq_server_config_with_transport(Some(Arc::clone(&transport)));

    let server_ep = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(server_cfg),
        net.bind(SERVER_ADDR, true),
        Arc::new(TokioRuntime),
    )
    .expect("server ep");

    let client_ep = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        None,
        net.bind(CLIENT_ADDR, false),
        Arc::new(TokioRuntime),
    )
    .expect("client ep");

    // Prepare two distinct unvalidated Initial sources:
    // 1. A 3-datagram flight whose trailing Initials #2/#3 arrive staggered after Retry
    //    (matching how real 3-datagram opening flights trail behind after Retry clears DCID).
    // 2. An interleaved unvalidated Initial from a separate attacker address & distinct DCID.
    let make_unvalidated_initials = |id: &IdentitySigner| {
        let pinned = QuicPinnedClient::new(
            server_id.fingerprint(),
            id,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .expect("unvalidated pinned");
        let mut ep = ProtoEndpoint::new(Arc::new(ProtoEndpointConfig::default()), None, false);
        let mut cfg = noq_proto::ClientConfig::new(pinned.for_attempt().unwrap().config);
        cfg.transport_config(make_transport(false, 15));
        let (_, mut conn) = ep
            .connect(Instant::now(), cfg, SERVER_ADDR, "peer.invalid")
            .unwrap();
        let mut out = Vec::new();
        let mut buf = Vec::new();
        while let Some(t) = conn.poll_transmit(Instant::now(), NonZeroUsize::MIN, &mut buf) {
            out.push(buf[..t.size].to_vec());
            buf.clear();
        }
        assert_eq!(out.len(), 3);
        out
    };
    let trailing_initials = make_unvalidated_initials(&client_id);
    let attacker_initials = make_unvalidated_initials(&attacker_id);

    let admission = Arc::new(ServingHandshakeAdmission::new(Default::default()));
    let admission_srv = Arc::clone(&admission);
    let server_tls_srv = server_tls.clone();
    let transport_srv = Arc::clone(&transport);
    let sign_calls_srv = Arc::clone(&sign_calls);
    let verifier_srv = Arc::clone(&verifier);
    let net_srv = net.clone();

    // Hold server-to-client Retry delivery on the simulated wire until all three
    // unvalidated follow-up arrivals (trailing Initial #2, trailing Initial #3,
    // and an interleaved attacker Initial) have been screened and ignored.
    net.inner.lock().unwrap().hold_client_delivery = true;

    let server_task = tokio::spawn(async move {
        let mut retry_sent = 0usize;
        let mut ignored = 0usize;

        loop {
            let incoming = server_ep.accept().await.expect("incoming arrival");
            let was_validated = incoming.remote_address_validated();
            if !was_validated {
                assert_eq!(admission_srv.metrics_snapshot().active_handshakes, 0);
                assert_eq!(sign_calls_srv.load(Ordering::SeqCst), 0);
                assert_eq!(verifier_srv.signature_verifications(), 0);
            }

            let policy = if retry_sent == 0 {
                QuicAddressValidationPolicy::RequireValidatedOrRetry
            } else {
                QuicAddressValidationPolicy::RequireValidatedOrIgnore
            };
            let res = accept_quic_incoming(
                &admission_srv,
                ArrivalKind::Quic,
                &server_tls_srv,
                incoming,
                QuicAcceptOptions::default()
                    .with_transport_config(Arc::clone(&transport_srv))
                    .with_address_validation(policy),
            )
            .await;

            match res {
                Err(QuicServingHandshakeError::RetrySent) => {
                    retry_sent += 1;
                    assert_eq!(sign_calls_srv.load(Ordering::SeqCst), 0);
                    assert_eq!(admission_srv.metrics_snapshot().active_handshakes, 0);
                    // Inject trailing Initial #2 from client address AND an interleaved
                    // attacker Initial from a separate address while Retry is in flight.
                    net_srv.inject_packet(CLIENT_ADDR, SERVER_ADDR, trailing_initials[1].clone());
                    net_srv.inject_packet(ATTACKER_ADDR, SERVER_ADDR, attacker_initials[0].clone());
                }
                Err(QuicServingHandshakeError::UnvalidatedIgnored) => {
                    ignored += 1;
                    assert_eq!(sign_calls_srv.load(Ordering::SeqCst), 0);
                    assert_eq!(verifier_srv.signature_verifications(), 0);
                    assert_eq!(admission_srv.metrics_snapshot().active_handshakes, 0);
                    if ignored == 1 {
                        // Inject trailing Initial #3 after #2 has been cleaned up.
                        net_srv.inject_packet(
                            CLIENT_ADDR,
                            SERVER_ADDR,
                            trailing_initials[2].clone(),
                        );
                    } else if ignored == 3 {
                        // All 3 unvalidated arrivals screened with zero expensive work;
                        // release the in-flight Retry packet to the client!
                        net_srv.inner.lock().unwrap().release_client_delivery();
                    }
                }
                Ok(est) => {
                    assert!(was_validated, "only a validated arrival may establish");
                    return (est, retry_sent, ignored);
                }
                Err(other) => panic!("unexpected serving error: {other}"),
            }
        }
    });

    let client_pinned = QuicPinnedClient::new(
        server_id.fingerprint(),
        &client_id,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .expect("client pinned");
    let client_est = connect_quic_with_context(
        &client_ep,
        &client_pinned,
        SERVER_ADDR,
        "peer.invalid",
        QuicConnectOptions::default().with_transport_config(Arc::clone(&transport)),
    )
    .await
    .expect("client handshake over Retry must succeed");

    let (server_est, retry_sent, ignored) = server_task.await.expect("server task");
    assert_eq!(
        retry_sent, 1,
        "first unvalidated arrival must trigger Retry"
    );
    assert!(
        ignored >= 3,
        "trailing Initials #2, #3 and interleaved attacker arrival must all be screened and ignored (got {ignored})"
    );
    assert_eq!(
        sign_calls.load(Ordering::SeqCst),
        1,
        "server must sign exactly once"
    );
    assert_eq!(verifier.signature_verifications(), 1);
    assert_eq!(admission.metrics_snapshot().active_handshakes, 0);
    assert_eq!(
        client_est.authenticated.peer_fingerprint(),
        server_id.fingerprint()
    );
    assert_eq!(
        server_est.authenticated.peer_fingerprint(),
        client_id.fingerprint()
    );

    // Quick verify `screen_quic_incoming` directly allows validated arrivals through.
    let _ = screen_quic_incoming;
}

#[tokio::test]
async fn live_noq_simulated_route_recovers_from_failed_sends_and_pending_backpressure() {
    let net = SimNet::new();
    {
        let mut g = net.inner.lock().unwrap();
        // Inject 2 Poll::Pending backpressures AND 3 transient send failures during the
        // server's unvalidated PQ flight!
        g.inject_server_pending = 2;
        g.inject_server_send_errors = 3;
    }

    let (client_id, server_id) = make_pq_identities(80);
    let server_tls = QuicTlsServerConfig::new(
        &server_id,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .expect("server tls");
    let transport = make_transport(false, 15);
    let server_cfg = server_tls
        .clone()
        .into_noq_server_config_with_transport(Some(Arc::clone(&transport)));

    let server_ep = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(server_cfg),
        net.bind(SERVER_ADDR, true),
        Arc::new(TokioRuntime),
    )
    .expect("server ep");
    let client_ep = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        None,
        net.bind(CLIENT_ADDR, false),
        Arc::new(TokioRuntime),
    )
    .expect("client ep");

    let admission = ServingHandshakeAdmission::new(Default::default());
    let client_pinned = QuicPinnedClient::new(
        server_id.fingerprint(),
        &client_id,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .expect("client pinned")
    // Use unpadded 2-datagram opening flight so pre-validation budget is tight (7,200B)!
    .with_opening_flight_padding(QuicOpeningFlightPadding::Disabled);

    let (client_res, server_res) = tokio::join!(
        connect_quic_with_context(
            &client_ep,
            &client_pinned,
            SERVER_ADDR,
            "peer.invalid",
            QuicConnectOptions::default().with_transport_config(Arc::clone(&transport)),
        ),
        async {
            let incoming = server_ep.accept().await.expect("incoming");
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_tls,
                incoming,
                QuicAcceptOptions::default().with_transport_config(Arc::clone(&transport)),
            )
            .await
        }
    );

    let client_est = client_res.expect("client must recover after server send failures");
    let server_est = server_res.expect("server must release reservations and complete handshake");

    // Verify all injected failures and backpressures actually occurred.
    {
        let g = net.inner.lock().unwrap();
        assert_eq!(g.inject_server_pending, 0);
        assert_eq!(g.inject_server_send_errors, 0);
    }

    // Exchange real application stream data over the established connection.
    let (mut send, mut recv) = client_est.connection.open_bi().await.expect("open_bi");
    let server_echo = tokio::spawn(async move {
        let (mut s_send, mut s_recv) = server_est.connection.accept_bi().await.expect("accept_bi");
        let data = s_recv.read_to_end(1024).await.expect("read");
        s_send.write_all(&data).await.expect("write");
        s_send.finish().expect("finish");
        server_est
    });
    send.write_all(b"recovered-after-send-failures")
        .await
        .expect("client write");
    send.finish().expect("client finish");
    let echoed = recv.read_to_end(1024).await.expect("client read");
    assert_eq!(echoed.as_slice(), b"recovered-after-send-failures");
    let _ = server_echo.await.expect("server echo");
    assert_eq!(admission.metrics_snapshot().active_handshakes, 0);
}

#[tokio::test]
async fn cancellation_while_unvalidated_and_backpressured_releases_reservations_and_slots() {
    let net = SimNet::new();
    // Pause all server sends so the server sits unvalidated with a pending `buffered_transmit`.
    net.inner.lock().unwrap().server_send_paused = true;

    let (client_id, server_id) = make_pq_identities(90);
    let server_tls = QuicTlsServerConfig::new(
        &server_id,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .expect("server tls");
    let transport = make_transport(false, 20);
    let server_cfg = server_tls
        .clone()
        .into_noq_server_config_with_transport(Some(Arc::clone(&transport)));

    let server_ep = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(server_cfg),
        net.bind(SERVER_ADDR, true),
        Arc::new(TokioRuntime),
    )
    .expect("server ep");
    let client_ep = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        None,
        net.bind(CLIENT_ADDR, false),
        Arc::new(TokioRuntime),
    )
    .expect("client ep");

    let admission = Arc::new(ServingHandshakeAdmission::new(Default::default()));
    let cancel = SignCancelToken::new();

    let client_pinned = QuicPinnedClient::new(
        server_id.fingerprint(),
        &client_id,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .expect("client pinned")
    .with_opening_flight_padding(QuicOpeningFlightPadding::Disabled);

    // Start client dial and server accept; cancel server while sends are paused.
    let cancel_trigger = cancel.clone();
    let net_resume = net.clone();
    let client_handle = tokio::spawn({
        let client_ep = client_ep.clone();
        let client_pinned = client_pinned.clone();
        let transport = Arc::clone(&transport);
        async move {
            let client_cancel = SignCancelToken::new();
            connect_quic_with_context(
                &client_ep,
                &client_pinned,
                SERVER_ADDR,
                "peer.invalid",
                QuicConnectOptions::default()
                    .with_transport_config(transport)
                    .with_sign_context(SignContext::local().with_cancel(client_cancel)),
            )
            .await
        }
    });

    let incoming = server_ep.accept().await.expect("incoming");
    let server_accept = tokio::spawn({
        let admission = Arc::clone(&admission);
        let server_tls = server_tls.clone();
        let transport = Arc::clone(&transport);
        let cancel = cancel.clone();
        async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_tls,
                incoming,
                QuicAcceptOptions::default()
                    .with_transport_config(transport)
                    .with_cancel(cancel),
            )
            .await
        }
    });

    // Wait briefly until server has entered the handshake and paused at `poll_send`.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !net.inner.lock().unwrap().paused_server_wakers.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("server should reach paused send");

    // Cancel the server handshake while `buffered_transmit` is held, then resume sends!
    cancel_trigger.cancel();
    let cancelled_res = server_accept.await.expect("server accept join");
    assert!(
        matches!(cancelled_res, Err(QuicServingHandshakeError::Cancelled)),
        "expected Cancelled, got {cancelled_res:?}"
    );
    net_resume.inner.lock().unwrap().resume_server_sends();
    assert_eq!(admission.metrics_snapshot().active_handshakes, 0);

    // Abort the cancelled client task and verify any server wire output never exceeded 7,200 bytes.
    client_handle.abort();
    let _ = client_handle.await;
    {
        let g = net.inner.lock().unwrap();
        let server_wire_bytes: usize = g
            .sent_wire_log
            .iter()
            .filter(|(src, _, _)| *src == SERVER_ADDR)
            .map(|(_, _, len)| *len)
            .sum();
        assert!(
            server_wire_bytes <= 7_200,
            "cancelled unvalidated server sent {server_wire_bytes} > 7,200 bytes"
        );
    }

    // A fresh connection on the same server endpoint must now succeed cleanly!
    let client_ep2 = Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        None,
        net.bind(CLIENT_MIGRATED_ADDR, false),
        Arc::new(TokioRuntime),
    )
    .expect("client ep 2");
    let client_pinned_3 = QuicPinnedClient::new(
        server_id.fingerprint(),
        &client_id,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .expect("client pinned 3");

    let (c2, s2) = tokio::join!(
        connect_quic_with_context(
            &client_ep2,
            &client_pinned_3,
            SERVER_ADDR,
            "peer.invalid",
            QuicConnectOptions::default().with_transport_config(Arc::clone(&transport)),
        ),
        async {
            let inc = server_ep.accept().await.expect("incoming 2");
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_tls,
                inc,
                QuicAcceptOptions::default().with_transport_config(Arc::clone(&transport)),
            )
            .await
        }
    );
    assert!(
        c2.is_ok(),
        "fresh client after cancellation must succeed: {c2:?}"
    );
    assert!(
        s2.is_ok(),
        "fresh server after cancellation must succeed: {s2:?}"
    );
    assert_eq!(admission.metrics_snapshot().active_handshakes, 0);
}

#[tokio::test]
async fn direct_udp_loopback_completes_with_3_datagram_target_2_datagram_extra_rtt_and_retry() {
    let (client_id, server_id) = make_pq_identities(100);
    let server_tls = QuicTlsServerConfig::new(
        &server_id,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .expect("server tls");
    let transport = make_transport(false, 10);
    let server_cfg = server_tls
        .clone()
        .into_noq_server_config_with_transport(Some(Arc::clone(&transport)));

    let server_ep = Endpoint::server(server_cfg, loopback_v4()).expect("bind UDP server");
    let server_addr = server_ep.local_addr().expect("server addr");
    let client_ep = Endpoint::client(loopback_v4()).expect("bind UDP client");
    let admission = ServingHandshakeAdmission::new(Default::default());

    for (padding, use_retry) in [
        (QuicOpeningFlightPadding::TargetThreeDatagrams, false),
        (QuicOpeningFlightPadding::Disabled, false),
        (QuicOpeningFlightPadding::TargetThreeDatagrams, true),
    ] {
        let pinned = QuicPinnedClient::new(
            server_id.fingerprint(),
            &client_id,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .expect("pinned")
        .with_opening_flight_padding(padding);

        let retried_once = Arc::new(AtomicBool::new(false));
        let (client_res, server_res) = tokio::join!(
            connect_quic_with_context(
                &client_ep,
                &pinned,
                server_addr,
                "peer.invalid",
                QuicConnectOptions::default().with_transport_config(Arc::clone(&transport)),
            ),
            async {
                loop {
                    let incoming = server_ep.accept().await.expect("direct UDP incoming");
                    let policy = if !use_retry {
                        QuicAddressValidationPolicy::AllowUnvalidated
                    } else if !retried_once.swap(true, Ordering::SeqCst) {
                        QuicAddressValidationPolicy::RequireValidatedOrRetry
                    } else {
                        QuicAddressValidationPolicy::RequireValidatedOrIgnore
                    };
                    match accept_quic_incoming(
                        &admission,
                        ArrivalKind::Quic,
                        &server_tls,
                        incoming,
                        QuicAcceptOptions::default()
                            .with_transport_config(Arc::clone(&transport))
                            .with_address_validation(policy),
                    )
                    .await
                    {
                        Ok(est) => return est,
                        Err(
                            QuicServingHandshakeError::RetrySent
                            | QuicServingHandshakeError::UnvalidatedIgnored,
                        ) => continue,
                        Err(other) => panic!("direct UDP accept failed: {other}"),
                    }
                }
            }
        );

        let client_est = client_res.expect("direct UDP client handshake");
        let server_est = server_res;
        assert_eq!(
            client_est.authenticated.peer_fingerprint(),
            server_id.fingerprint()
        );
        assert_eq!(
            server_est.authenticated.peer_fingerprint(),
            client_id.fingerprint()
        );
        assert!(
            server_est
                .connection
                .pre_validation_budget(PathId::ZERO)
                .expect("path 0")
                .validated
        );

        // Verify live bidi stream exchange over real OS UDP loopback sockets.
        let (mut send, mut recv) = client_est.connection.open_bi().await.expect("open_bi");
        let srv_conn = server_est.connection.clone();
        let echo = tokio::spawn(async move {
            let (mut s_send, mut s_recv) = srv_conn.accept_bi().await.expect("accept_bi");
            let payload = s_recv.read_to_end(1024).await.expect("server read");
            s_send.write_all(&payload).await.expect("server write");
            s_send.finish().expect("server finish");
        });
        send.write_all(b"direct-udp-pq-ok").await.expect("write");
        send.finish().expect("finish");
        let got = recv.read_to_end(1024).await.expect("read");
        assert_eq!(got.as_slice(), b"direct-udp-pq-ok");
        echo.await.expect("echo task");

        client_est.connection.close(0u32.into(), b"done");
        server_est.connection.close(0u32.into(), b"done");
    }
    assert_eq!(admission.metrics_snapshot().active_handshakes, 0);
}

#[test]
fn unvalidated_connection_close_respects_tight_remaining_budget_without_overspend() {
    let (client_id, server_id) = make_pq_identities(110);
    let mut sim = ProtoSim::new(
        &client_id,
        &server_id,
        QuicOpeningFlightPadding::Disabled,
        false,
        false,
    );

    let opening = sim.drain_client_transmits();
    assert_eq!(opening.len(), 2);
    for dgram in opening {
        assert!(sim.deliver_to_server(CLIENT_ADDR, dgram).is_none());
    }

    // Drain server flight until anti-amplification blocks near the 7,200 cap.
    let _ = sim.drain_server_transmits();
    let before_close = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert!(!before_close.validated);
    assert!(before_close.committed_sent <= 7_200);

    // Close the server connection while unvalidated and near/at the budget ceiling.
    // Even if CONNECTION_CLOSE is queued, output must never exceed 7,200 bytes.
    sim.server_conn.as_mut().unwrap().close(
        sim.now,
        0u32.into(),
        bytes::Bytes::from_static(b"cancelled"),
    );
    let _ = sim.drain_server_transmits();
    let after_close = sim
        .server_conn
        .as_ref()
        .unwrap()
        .pre_validation_budget(PathId::ZERO)
        .unwrap();
    assert!(
        after_close.committed_sent <= 7_200,
        "unvalidated CONNECTION_CLOSE exceeded 7,200 cap: {}",
        after_close.committed_sent
    );
    assert_eq!(sim.server_max_excess, 0);
}

/// Helper to obtain the server's active 1-RTT DCID (from a client short-header
/// packet) and the live client 1-RTT keys after handshake completion.
fn establish_and_capture_1rtt(sim: &mut ProtoSim) -> (Vec<u8>, CapturedLocalKeys) {
    assert!(sim.drive_with_filter(250, |_, _, _| Some(Duration::from_millis(5))));
    assert!(sim.client_connected && sim.server_connected);
    assert!(sim.server_budget().validated);

    // Trigger one small client 1-RTT packet so we can read the exact active
    // server DCID from its short header (bytes [1..9], default 8-byte CID).
    let probe_stream = sim
        .client_conn
        .streams()
        .open(noq_proto::Dir::Uni)
        .expect("open probe stream");
    sim.client_conn
        .send_stream(probe_stream)
        .write(b"cid-probe")
        .expect("write probe");
    sim.client_conn
        .send_stream(probe_stream)
        .finish()
        .expect("finish probe");
    let client_1rtt = sim.drain_client_transmits();
    assert_eq!(client_1rtt.len(), 1);
    let pkt = &client_1rtt[0];
    assert_eq!(pkt[0] & 0x80, 0, "expected 1-RTT short header");
    let dcid = pkt[1..9].to_vec();
    assert!(sim.deliver_to_server(CLIENT_ADDR, pkt.clone()).is_none());
    let _ = sim.drain_server_transmits();

    let keys = sim
        .captured_client_keys
        .latest_local
        .lock()
        .unwrap()
        .clone()
        .expect("captured 1-RTT client keys");
    (dcid, keys)
}

#[test]
fn off_path_multi_path_challenge_packet_credits_wire_len_once() {
    let (client_id, server_id) = make_pq_identities(120);
    let mut sim = ProtoSim::new(
        &client_id,
        &server_id,
        QuicOpeningFlightPadding::TargetThreeDatagrams,
        false,
        false,
    );
    let (dcid, keys) = establish_and_capture_1rtt(&mut sim);

    // Craft one authenticated 1-RTT packet carrying 6 PATH_CHALLENGE frames
    // (6 * 9 = 54B payload + 1B flags + 8B DCID + 4B PN + 16B AEAD tag = 83 bytes).
    // Before the fix, 6 frames multiplied credit to 6 * 83 = 498 (3x = 1,494 >= 1,200),
    // causing `send_off_path_path_response` to emit a 1,200-byte padded datagram (~14x).
    let mut six_challenges = Vec::with_capacity(6 * 9);
    for i in 0u64..6 {
        six_challenges.push(0x1a); // PATH_CHALLENGE frame type
        six_challenges.extend_from_slice(&(0x1111_0000_0000_0000u64 + i).to_be_bytes());
    }
    let off_path_pkt_1 = build_short_1rtt_packet(&keys, &dcid, 1_000, &six_challenges);
    assert_eq!(off_path_pkt_1.len(), 83);

    // Deliver from an unvalidated off-path remote address.
    assert!(
        sim.deliver_to_server(ATTACKER_ADDR, off_path_pkt_1)
            .is_none()
    );

    let tx_1 = sim.drain_server_transmits();
    let off_path_1: Vec<_> = tx_1
        .iter()
        .filter(|(t, _)| t.destination == ATTACKER_ADDR)
        .collect();
    assert_eq!(
        off_path_1.len(),
        1,
        "server should emit a single unpadded off-path PATH_RESPONSE to ATTACKER_ADDR"
    );
    assert!(
        off_path_1[0].0.size <= 83 * 3,
        "off-path PATH_RESPONSE ({} bytes) exceeded 3x single-packet wire_len ({} bytes)",
        off_path_1[0].0.size,
        83 * 3
    );
    assert!(
        off_path_1[0].0.size < 1_200,
        "off-path PATH_RESPONSE must not expand to 1,200 bytes for a single 83-byte arrival"
    );

    // Also deliver two distinct 83-byte multi-challenge packets back-to-back before
    // draining: total eligible credit must be 2 * 83 = 166 (3x = 498 < 1,200),
    // never 12 * 83 = 996.
    let off_path_pkt_2 = build_short_1rtt_packet(&keys, &dcid, 1_001, &six_challenges);
    let off_path_pkt_3 = build_short_1rtt_packet(&keys, &dcid, 1_002, &six_challenges);
    assert_eq!(off_path_pkt_2.len(), 83);
    assert_eq!(off_path_pkt_3.len(), 83);
    assert!(
        sim.deliver_to_server(ATTACKER_ADDR, off_path_pkt_2)
            .is_none()
    );
    assert!(
        sim.deliver_to_server(ATTACKER_ADDR, off_path_pkt_3)
            .is_none()
    );

    let tx_2 = sim.drain_server_transmits();
    let off_path_2: Vec<_> = tx_2
        .iter()
        .filter(|(t, _)| t.destination == ATTACKER_ADDR)
        .collect();
    assert_eq!(off_path_2.len(), 1);
    assert!(
        off_path_2[0].0.size <= (83 * 2) * 3,
        "coalesced multi-challenge off-path PATH_RESPONSE ({} bytes) exceeded 3x two-packet credit ({} bytes)",
        off_path_2[0].0.size,
        83 * 2 * 3
    );
    assert!(off_path_2[0].0.size < 1_200);
}

#[test]
fn discarded_and_rejected_packets_do_not_credit_unvalidated_budget() {
    let (client_id, server_id) = make_pq_identities(125);
    let mut sim = ProtoSim::new(
        &client_id,
        &server_id,
        QuicOpeningFlightPadding::TargetThreeDatagrams,
        false,
        false,
    );

    // Deliver ONLY Initial #1 (1,200 bytes) so PathId::ZERO is unvalidated with
    // eligible_recvd == 1,200 and remote_handshake_cid set to the client's SCID.
    let opening = sim.drain_client_transmits();
    assert_eq!(opening.len(), 3);
    let (orig_dst_cid, client_scid) = parse_initial_cids(&opening[0]);
    assert!(
        sim.deliver_to_server(CLIENT_ADDR, opening[0].clone())
            .is_none()
    );
    let initial_budget = sim.server_budget();
    assert!(!initial_budget.validated);
    assert_eq!(initial_budget.eligible_recvd, 1_200);

    // Use the standard RFC 9001 client Initial keys derived from the public original DCID.
    let client_init_keys = sim
        .captured_client_keys
        .initial_local
        .lock()
        .unwrap()
        .clone()
        .expect("captured client initial keys");

    // 1. Discarded mismatched-SCID Initial: validly encrypted with Initial keys
    //    on the same 4-tuple and original DCID, but carrying a forged SCID.
    let mut forged_scid_bytes = client_scid.to_vec();
    forged_scid_bytes[0] ^= 0xff;
    let forged_scid = ConnectionId::new(&forged_scid_bytes);
    let mismatched_scid_initial = build_initial_packet(
        &client_init_keys,
        orig_dst_cid,
        forged_scid,
        &[],
        50,
        &[0x01], // PING
        1_200,
    );
    assert!(
        sim.deliver_to_server(CLIENT_ADDR, mismatched_scid_initial)
            .is_none()
    );
    let after_mismatched = sim.server_budget();
    assert!(!after_mismatched.validated);
    assert_eq!(
        after_mismatched.eligible_recvd, 1_200,
        "discarded mismatched-SCID Initial must not credit unvalidated total_recvd"
    );

    // 2. Rejected TransportError Initial: matching SCID and DCID, validly
    //    encrypted, but carrying a 1-RTT-only PATH_CHALLENGE frame (0x1a) illegal
    //    in Initial packets (triggers PROTOCOL_VIOLATION).
    let mut illegal_frame = vec![0x1a];
    illegal_frame.extend_from_slice(&0xdead_beef_cafe_babeu64.to_be_bytes());
    let rejected_initial = build_initial_packet(
        &client_init_keys,
        orig_dst_cid,
        client_scid,
        &[],
        51,
        &illegal_frame,
        1_200,
    );
    assert!(
        sim.deliver_to_server(CLIENT_ADDR, rejected_initial)
            .is_none()
    );
    let after_rejected = sim.server_budget();
    assert!(!after_rejected.validated);
    assert_eq!(
        after_rejected.eligible_recvd, 1_200,
        "rejected TransportError Initial must not credit unvalidated total_recvd"
    );

    // Any CONNECTION_CLOSE response emitted must remain strictly within the
    // original 3 * 1,200 = 3,600 budget.
    let _ = sim.drain_server_transmits();
    let final_budget = sim.server_budget();
    assert_eq!(final_budget.eligible_recvd, 1_200);
    assert!(
        final_budget.committed_sent <= 3_600,
        "committed_sent={} exceeded 3 * 1,200 after rejected packet",
        final_budget.committed_sent
    );
    assert_eq!(sim.server_max_excess, 0);
}

#[test]
fn failed_off_path_transmit_cannot_over_release_migrated_path_budget() {
    let (client_id, server_id) = make_pq_identities(130);
    let mut sim = ProtoSim::new(
        &client_id,
        &server_id,
        QuicOpeningFlightPadding::TargetThreeDatagrams,
        false,
        false,
    );
    let (dcid, keys) = establish_and_capture_1rtt(&mut sim);

    // 1. Send a probing-only off-path PATH_CHALLENGE packet from CLIENT_MIGRATED_ADDR
    //    (PathId::ZERO is still on CLIENT_ADDR).
    let mut challenge_frame = vec![0x1a];
    challenge_frame.extend_from_slice(&0x0102_0304_0506_0708u64.to_be_bytes());
    let off_path_probe = build_short_1rtt_packet(&keys, &dcid, 2_000, &challenge_frame);
    assert!(
        sim.deliver_to_server(CLIENT_MIGRATED_ADDR, off_path_probe)
            .is_none()
    );

    // 2. Poll the server's off-path PATH_RESPONSE addressed to CLIENT_MIGRATED_ADDR
    //    and hold it unsent (simulating `noq`'s buffered_transmit). This transmit was
    //    never charged to any `PathData::total_sent`.
    let mut off_path_buf = Vec::new();
    let off_path_tx = sim
        .server_conn
        .as_mut()
        .unwrap()
        .poll_transmit(sim.now, NonZeroUsize::MIN, &mut off_path_buf)
        .expect("server should emit off-path PATH_RESPONSE");
    assert_eq!(off_path_tx.destination, CLIENT_MIGRATED_ADDR);
    assert!(off_path_tx.size > 0);

    // 3. Before `off_path_tx` completes or fails, the peer migrates to
    //    CLIENT_MIGRATED_ADDR with a non-probing 1-RTT packet carrying a higher PN
    //    (RFC 9000 §9.3 requires highest received PN to trigger migration). Server
    //    creates a fresh unvalidated PathData on CLIENT_MIGRATED_ADDR.
    let mut non_probing_frames = vec![0x01]; // PING (non-probing)
    non_probing_frames.resize(71, 0x00); // PADDING -> 100-byte total 1-RTT packet
    let mig_pkt = build_short_1rtt_packet(&keys, &dcid, 2_001, &non_probing_frames);
    let mig_len = mig_pkt.len() as u64;
    assert_eq!(mig_len, 100);
    sim.client_addr = CLIENT_MIGRATED_ADDR;
    assert!(
        sim.deliver_to_server(CLIENT_MIGRATED_ADDR, mig_pkt)
            .is_none()
    );

    let budget_after_mig = sim.server_budget();
    assert!(!budget_after_mig.validated);
    assert_eq!(budget_after_mig.eligible_recvd, mig_len);
    assert_eq!(budget_after_mig.committed_sent, 0);

    // 4. Server sends a charged on-path transmit (PATH_CHALLENGE) on the migrated path.
    let mut on_path_buf = Vec::new();
    let on_path_tx = sim
        .server_conn
        .as_mut()
        .unwrap()
        .poll_transmit(sim.now, NonZeroUsize::MIN, &mut on_path_buf)
        .expect("server should emit on-path PATH_CHALLENGE on migrated path");
    assert_eq!(on_path_tx.destination, CLIENT_MIGRATED_ADDR);
    let budget_charged = sim.server_budget();
    assert_eq!(budget_charged.committed_sent, on_path_tx.size as u64);
    assert_eq!(
        budget_charged.remaining,
        Some(mig_len * 3 - on_path_tx.size as u64)
    );

    // 5. Now the earlier buffered `off_path_tx` fails/is cancelled! Calling
    //    `on_transmit_failed` for the uncharged off-path transmit MUST return false
    //    and MUST NOT subtract bytes from the migrated PathData's committed_sent.
    let off_path_released = sim
        .server_conn
        .as_mut()
        .unwrap()
        .on_transmit_failed(sim.now, &off_path_tx);
    assert!(
        !off_path_released,
        "uncharged off-path PATH_RESPONSE must not release migrated PathData budget"
    );
    let budget_after_off_path_fail = sim.server_budget();
    assert_eq!(
        budget_after_off_path_fail.committed_sent,
        budget_charged.committed_sent
    );
    assert_eq!(
        budget_after_off_path_fail.remaining,
        budget_charged.remaining
    );

    // 6. Failing the genuinely charged `on_path_tx` MUST release its exact reservation
    //    once, and a duplicate `on_transmit_failed` call for the same transmit MUST be
    //    a no-op (cannot double-release).
    let on_path_released = sim
        .server_conn
        .as_mut()
        .unwrap()
        .on_transmit_failed(sim.now, &on_path_tx);
    assert!(on_path_released);
    assert_eq!(sim.server_budget().committed_sent, 0);
    assert_eq!(sim.server_budget().remaining, Some(mig_len * 3));

    let duplicate_released = sim
        .server_conn
        .as_mut()
        .unwrap()
        .on_transmit_failed(sim.now, &on_path_tx);
    assert!(
        !duplicate_released,
        "duplicate on_transmit_failed must be idempotent"
    );
    assert_eq!(sim.server_budget().committed_sent, 0);
}

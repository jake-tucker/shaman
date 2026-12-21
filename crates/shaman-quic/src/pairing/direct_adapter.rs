//! Concrete `noq` + `h3` implementations of `shaman_pairing`'s
//! [`CustomCarrier`] and [`DirectQuicDialer`] seams (Spec #1168, ADR-0121,
//! #1189, #1190).

use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::{Request, Response};
use http_body::Frame;
use noq::{ConnectionError, Endpoint, EndpointConfig, TokioRuntime};
use noq_proto::TransportErrorCode;
use shaman_identity::{SignCancelToken, SignContext, SystemSigningClock};
use shaman_pairing::{
    AttemptFailure, BoxAnswerBody, BoxError, CarrierKind, CustomCarrier, CustomUnanswered,
    DirectQuicDialRequest, DirectQuicDialSuccess, DirectQuicDialer, QuicDialError, RequestBody,
    SERVING_IDENTITY_NAME, bind_udp_socket_on_interface, pq::AuthenticatedServerConnection,
};

use crate::packet::PacketRoutes;
use crate::{
    admission::{QuicClientConnectError, QuicConnectOptions, connect_quic_with_context_detailed},
    facts::QuicConnectionAuthError,
    http3::{H3Client, H3ClientError, H3ErrorCode},
    pairing::{
        H3PairingAnswerBody, H3PairingClientConfig, H3PairingConnection, resolve_transport_config,
    },
    signing::QuicSignFailureKind,
    tls::QuicPinnedClient,
};

/// Wraps [`H3PairingAnswerBody`] as `shaman_pairing`'s type-erased
/// [`BoxAnswerBody`].
struct H3BoxedBody(H3PairingAnswerBody);

impl http_body::Body for H3BoxedBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.0)
            .poll_frame(cx)
            .map_err(|err| Box::new(err) as BoxError)
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_end_stream()
    }
}

type ObservationHookSlot = Arc<std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;

/// Multiplexed direct HTTP/3 carrier adapting [`H3PairingConnection`] to
/// `shaman_pairing`'s transport-agnostic [`CustomCarrier`] seam.
pub struct DirectH3Carrier {
    conn: H3PairingConnection,
    correlation_id: Option<String>,
    relay_dial: Option<String>,
    closed: AtomicBool,
    /// Keeps an ephemeral per-dial LAN-confined `noq::Endpoint` alive for as
    /// long as this connection runs.
    _owned_endpoint: Option<Endpoint>,
    _viewing: tokio::task::JoinSet<()>,
    traversal: std::sync::OnceLock<()>,
    // Session changes affect standby only. Never interrupt a punch or
    // restart reflection just because the reader navigated.
    traversal_demand: tokio::sync::watch::Sender<Option<shaman_pairing::PacketDemand>>,
    demand: tokio::sync::watch::Sender<Option<shaman_pairing::PacketDemand>>,
    /// Actual last response timestamp for direct QUIC carriers without a
    /// multipath coordinator (updated only on handshake completion or HTTP/3
    /// response receipt, never on probe send).
    last_response_at: Arc<StdMutex<Option<std::time::Instant>>>,
    /// Strictly passive callback notified when `observed_paths` changes or
    /// closes so in-memory connection history records transitions even while
    /// the network map is closed (`#1281`).
    observation_hook: ObservationHookSlot,
}

impl DirectH3Carrier {
    /// Wraps an already established [`H3PairingConnection`].
    pub fn new(conn: H3PairingConnection) -> Arc<Self> {
        Self::with_owned_endpoint(conn, None, None)
    }

    #[cfg(feature = "test-support")]
    pub fn with_test_packet(
        conn: H3PairingConnection,
        path: crate::packet::PacketPath,
    ) -> Arc<Self> {
        Self::with_owned_endpoint(conn, None, Some(path))
    }

    fn with_owned_endpoint(
        conn: H3PairingConnection,
        endpoint: Option<Endpoint>,
        packet: Option<crate::packet::PacketPath>,
    ) -> Arc<Self> {
        let (demand, rx) = tokio::sync::watch::channel(None);
        let (traversal_demand, network_demand) = tokio::sync::watch::channel(None);
        let observation_hook: ObservationHookSlot = Arc::new(std::sync::Mutex::new(None));
        let mut viewing = tokio::task::JoinSet::new();
        if let Some(paths) = conn.paths() {
            let passive_demand = rx.clone();
            let passive_hook = Arc::clone(&observation_hook);
            let mut observed_paths = paths.handle.observed_paths();
            viewing.spawn(crate::packet::follow_network(
                paths.handle.clone(),
                network_demand,
            ));
            viewing.spawn(crate::packet::follow_viewing(paths.clone(), rx, packet));
            // Strictly passive observer task: forwards atomic primary/backup
            // observation changes to the loopback connectivity change counter
            // and passive history hook without waking `follow_viewing`'s
            // standby/upgrade loop (`#1279`, `#1281`).
            viewing.spawn(async move {
                let _ = observed_paths.borrow_and_update();
                while observed_paths.changed().await.is_ok() {
                    let _ = observed_paths.borrow_and_update();
                    if let Some(hook) = passive_hook
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                    {
                        hook();
                    }
                    if let Some(demand) = passive_demand.borrow().as_ref() {
                        demand.changes.send_modify(|n| *n = n.wrapping_add(1));
                    }
                }
                if let Some(hook) = passive_hook
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    hook();
                }
            });
        }
        let correlation_id = {
            let mut out = [0u8; 16];
            conn.quic_connection()
                .export_keying_material(
                    &mut out,
                    shaman_protocol::CONNECTION_CORRELATION_EXPORTER_LABEL,
                    b"",
                )
                .ok()
                .map(|()| shaman_protocol::format_correlation_id(&out))
        };
        Arc::new(Self {
            conn,
            correlation_id,
            relay_dial: shaman_pairing::traversal::current_relay_dial(),
            closed: AtomicBool::new(false),
            _owned_endpoint: endpoint,
            _viewing: viewing,
            traversal_demand,
            traversal: Default::default(),
            demand,
            last_response_at: Arc::new(StdMutex::new(Some(std::time::Instant::now()))),
            observation_hook,
        })
    }

    /// Opt in after the first demand report. The packet owner prepares
    /// fresh reflections and a bounded inbox for each requested network.
    pub fn start_traversal<F, T>(
        &self,
        timings: crate::packet::shared::probes::ProbeTimings,
        prepare: F,
    ) -> bool
    where
        F: FnMut(u64) -> T + Send + 'static,
        T: Future<
                Output = Option<(
                    crate::packet::shared::probes::Probes,
                    tokio::sync::mpsc::Receiver<crate::packet::shared::Received>,
                )>,
            > + Send
            + 'static,
    {
        if self.demand.borrow().is_none() || !timings.valid() || self.traversal.set(()).is_err() {
            return false;
        }
        tokio::spawn(crate::packet::traversal::follow(
            self.conn.clone(),
            self.traversal_demand.subscribe(),
            timings,
            prepare,
        ));
        true
    }

    /// Underlying [`H3PairingConnection`] for inspection in tests.
    pub fn connection(&self) -> &H3PairingConnection {
        &self.conn
    }
}

impl Drop for DirectH3Carrier {
    fn drop(&mut self) {
        if let Some(label) = &self.relay_dial {
            shaman_pairing::traversal_event!(
                "{label} carrier dropped demand={} given_up={} closed={}",
                self.demand.borrow().is_some(),
                self.closed.load(Ordering::Acquire),
                self.conn.quic_connection().close_reason().is_some()
            );
        }
    }
}

impl CustomCarrier for DirectH3Carrier {
    fn send(
        &self,
        request: Request<RequestBody>,
    ) -> BoxFuture<'static, Result<Response<BoxAnswerBody>, CustomUnanswered>> {
        if self.is_closed() {
            return Box::pin(async {
                Err(CustomUnanswered {
                    delivered: false,
                    stale: true,
                })
            });
        }
        let conn = self.conn.clone();
        let last_response_at = Arc::clone(&self.last_response_at);
        let health = self
            .relay_dial
            .as_ref()
            .filter(|_| request.uri().path() == "/health" && self.demand.borrow().is_none())
            .cloned();
        Box::pin(async move {
            let start = tokio::time::Instant::now();
            if let Some(label) = &health {
                shaman_pairing::traversal_event!("{label} health request started");
            }
            match conn.send_pairing_request(request).await {
                Ok(mut resp) => {
                    *last_response_at.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(std::time::Instant::now());
                    if let Some(label) = &health {
                        shaman_pairing::traversal_event!(
                            "{label} health headers status={} elapsed={:?}",
                            resp.status(),
                            start.elapsed()
                        );
                    }
                    // Normalize HTTP/3.0 to HTTP/1.1 at the transport-agnostic
                    // carrier seam so loopback HTTP/1.1 proxies (hyper's H1
                    // server encoder) never panic on `Version::HTTP_3`.
                    *resp.version_mut() = http::Version::HTTP_11;
                    Ok(resp.map(|body| Box::pin(H3BoxedBody(body)) as BoxAnswerBody))
                }
                Err(unanswered) => {
                    if let Some(label) = &health {
                        shaman_pairing::traversal_event!(
                            "{label} health unanswered delivered={} elapsed={:?} error={:?}",
                            unanswered.delivered,
                            start.elapsed(),
                            unanswered.error
                        );
                    }
                    let stale = !unanswered.delivered
                        && (matches!(unanswered.error, H3ClientError::DriverClosed)
                            || conn.quic_connection().close_reason().is_some());
                    Err(CustomUnanswered {
                        delivered: unanswered.delivered,
                        stale,
                    })
                }
            }
        })
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.conn.quic_connection().close_reason().is_some()
    }

    fn give_up(&self) {
        self.closed.store(true, Ordering::Release);
        self.conn.close(H3ErrorCode::H3_NO_ERROR, b"carrier closed");
    }

    fn correlation_id(&self) -> Option<String> {
        self.correlation_id.clone()
    }

    fn set_observation_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self
            .observation_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    fn set_packet_demand(&self, demand: shaman_pairing::PacketDemand) {
        let Some(paths) = self.conn.paths() else {
            return;
        };
        self.demand.send_if_modified(|current| {
            if let Some(old) = current
                && old.network == demand.network
                && old.relay == demand.relay
                && old.foreground == demand.foreground
                && old.upgrades == demand.upgrades
            {
                if old.standby == demand.standby {
                    return false;
                }
                *current = Some(demand);
                return true;
            }
            let changed = current
                .as_ref()
                .is_some_and(|old| old.network != demand.network);
            paths.handle.update_network(demand.foreground, changed.then_some(demand.network));
            if changed {
                self.conn.quic_connection().reset_all_path_measurements();
            }
            if changed || current.as_ref().is_none_or(|old| old.foreground) != demand.foreground {
                paths.refresh_ports(demand.foreground, changed);
            }
            shaman_pairing::traversal_event!("client demand server={} network={} foreground={} upgrades={} standby={:?} relay={} changed_network={changed}",
                demand.server.short_hex(),demand.network,demand.foreground,demand.upgrades,demand.standby,demand.relay.is_some());
            self.traversal_demand.send_replace(Some(demand.clone()));
            *current = Some(demand);
            true
        });
        if paths.automatic_probes()
            && let Some(client) = self.conn.enrolled_client
        {
            let paths = paths.clone();
            let server = self.conn.server_facts().peer_fingerprint();
            self.start_traversal(Default::default(), move |_| {
                let paths = paths.clone();
                async move { paths.prepare_probes(client, server).await }
            });
        }
    }

    fn local_relay_udp(&self) -> Option<bool> {
        self.conn.paths()?.local_udp()
    }

    fn primary_path_instance_id(&self) -> Option<u64> {
        self.conn.paths()?.handle.observed.borrow().primary_route_id
    }

    fn observed_paths(&self) -> Option<shaman_pairing::CustomCarrierPaths> {
        let Some(paths) = self.conn.paths() else {
            // Single-path direct QUIC without a multipath coordinator cannot
            // hold a multipath standby, so empty backups is complete negative evidence.
            return Some(shaman_pairing::CustomCarrierPaths {
                observation_seq: 1,
                primary_route_id: None,
                primary_kind: CarrierKind::Http3DirectQuic,
                primary_local_relay_udp: None,
                validated_backups: Vec::new(),
                backup_evidence_complete: true,
            });
        };
        let snap = paths.handle.observed_paths.borrow().clone();
        let (primary_route_id, primary_kind, primary_local_relay_udp) = match snap.primary {
            Some((route_id, owner)) if owner.is_relay() => (
                Some(route_id.0),
                CarrierKind::Http3Relay,
                paths.local_udp_for(owner).or_else(|| paths.local_udp()),
            ),
            Some((route_id, _)) => (Some(route_id.0), CarrierKind::Http3DirectQuic, None),
            None => (None, self.kind(), None),
        };
        let mut validated_backups = Vec::with_capacity(snap.validated_backups.len());
        for (route_id, owner) in snap.validated_backups {
            if owner.is_relay() {
                if !paths.has_live_leg(owner) {
                    continue;
                }
                validated_backups.push(shaman_pairing::ObservedBackupPath {
                    route_id: route_id.0,
                    kind: CarrierKind::Http3Relay,
                    local_relay_udp: paths.local_udp_for(owner),
                });
            } else {
                validated_backups.push(shaman_pairing::ObservedBackupPath {
                    route_id: route_id.0,
                    kind: CarrierKind::Http3DirectQuic,
                    local_relay_udp: None,
                });
            }
        }
        Some(shaman_pairing::CustomCarrierPaths {
            observation_seq: snap.seq,
            primary_route_id,
            primary_kind,
            primary_local_relay_udp,
            validated_backups,
            backup_evidence_complete: true,
        })
    }

    fn primary_last_response_at(&self) -> Option<std::time::Instant> {
        if let Some(paths) = self.conn.paths() {
            return paths.handle.observed.borrow().primary_last_progress_at;
        }
        *self
            .last_response_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn backup_observations(&self) -> Vec<shaman_pairing::CustomBackupObservation> {
        self.conn
            .paths()
            .map(|p| p.backup_observations(self.conn.quic_connection()))
            .unwrap_or_default()
    }

    fn primary_performance(&self) -> Option<shaman_pairing::CustomPathPerformance> {
        let path_id = if let Some(paths) = self.conn.paths() {
            paths.handle.observed.borrow().primary_path_id?
        } else {
            noq::PathId::ZERO
        };
        let stats = self.conn.quic_connection().path_stats(path_id)?;
        Some(shaman_pairing::CustomPathPerformance {
            smoothed_rtt: stats.smoothed_rtt.zip(stats.rtt_sample_at),
            loss_window: Some((
                stats.eligible_sent_packets_30s,
                stats.eligible_lost_packets_30s,
            )),
            traffic_counters: Some(shaman_protocol::TransportByteCounters {
                bytes_sent: stats.udp_tx.bytes,
                bytes_received: stats.udp_rx.bytes,
                sampled_at_ms: 0,
            }),
        })
    }

    fn primary_remote_addr(&self) -> Option<std::net::SocketAddr> {
        if self.is_closed() {
            return None;
        }
        let path_id = if let Some(paths) = self.conn.paths() {
            paths.handle.observed.borrow().primary_path_id?
        } else {
            noq::PathId::ZERO
        };
        let remote = self.conn.quic_connection().path_remote_address(path_id)?;
        let is_relay = self.conn.paths().is_some_and(|paths| {
            paths
                .handle
                .observed_paths
                .borrow()
                .primary
                .is_some_and(|(_, owner)| owner.is_relay())
        });
        crate::filter_observed_socket_ip(remote.ip(), is_relay)?;
        Some(remote)
    }

    fn primary_local_ip(&self) -> Option<std::net::IpAddr> {
        if self.is_closed() {
            return None;
        }
        let path_id = if let Some(paths) = self.conn.paths() {
            paths.handle.observed.borrow().primary_path_id?
        } else {
            noq::PathId::ZERO
        };
        let is_relay = self.conn.paths().is_some_and(|paths| {
            paths
                .handle
                .observed_paths
                .borrow()
                .primary
                .is_some_and(|(_, owner)| owner.is_relay())
        });
        // Prefer per-path local IP from stock `noq::Path::local_ip()`; when
        // unavailable on a client connection, fall back ONLY to an owned
        // endpoint bound to a specific non-unspecified local IP (never
        // fabricating a local IP for wildcard-bound sockets).
        let local_ip = self
            .conn
            .quic_connection()
            .path(path_id)
            .and_then(|p| p.local_ip().ok().flatten())
            .or_else(|| {
                self._owned_endpoint
                    .as_ref()
                    .and_then(|ep| ep.local_addr().ok())
                    .map(|addr| addr.ip())
            })?;
        crate::filter_observed_socket_ip(local_ip, is_relay)
    }

    fn reset_measurements(&self) {
        self.conn.quic_connection().reset_all_path_measurements();
    }

    fn reset_primary_measurements(&self) {
        let path_id = if let Some(paths) = self.conn.paths() {
            match paths.handle.observed.borrow().primary_path_id {
                Some(pid) => pid,
                None => return,
            }
        } else {
            noq::PathId::ZERO
        };
        self.conn.quic_connection().reset_path_measurements(path_id);
    }

    fn has_validated_backup(&self) -> bool {
        self.conn.paths().is_some_and(|p| p.has_validated_backup())
    }

    fn backup_answered_since(&self, start: std::time::Instant) -> bool {
        self.conn
            .paths()
            .is_some_and(|p| p.backup_answered_since(start))
    }

    fn retire_direct(&self) -> Option<String> {
        let paths = self.conn.paths()?;
        let demand = self.demand.borrow().clone()?;
        let relay = demand.relay?;
        if !demand.ways.packet_login(&relay)
            || !(paths.has_validated_backup() || paths.handle.observed.borrow().relay_primary)
        {
            return None;
        }
        paths.handle.disable_direct().then_some(relay)
    }

    fn kind(&self) -> CarrierKind {
        if self
            .conn
            .paths()
            .is_some_and(|p| p.handle.observed.borrow().relay_primary)
        {
            CarrierKind::Http3Relay
        } else {
            CarrierKind::Http3DirectQuic
        }
    }
}

/// Real `noq` + `h3` [`DirectQuicDialer`] plugging into `shaman-pairing`'s
/// direct candidate scheduler, `Redeemer`, and `shaman-thin-client`.
///
/// Enforces:
/// - Fresh PQ mTLS 1.3 client authentication pinned to the full 32-byte server
///   identity fingerprint (`QuicPinnedClient`).
/// - Shared non-blocking signing scheduler via `IdentityMaterial::signer` and
///   carried enclosing deadline + cooperative cancellation (`request.wanted`).
/// - Strict OS interface confinement on LAN discovery candidates (failing
///   closed with `QuicDialFailureKind::Policy` if confinement cannot be
///   enforced).
/// - Strict failure classification so authentication, overload shedding
///   (`CONNECTION_REFUSED`), slow signing, policy restrictions, and
///   cancellation NEVER count as UDP reachability failures.
pub struct DirectH3Dialer {
    config: H3PairingClientConfig,
    custom_endpoint: Option<Endpoint>,
    v4_endpoint: StdMutex<Option<(Endpoint, PacketRoutes)>>,
    v6_endpoint: StdMutex<Option<(Endpoint, PacketRoutes)>>,
}

impl Default for DirectH3Dialer {
    fn default() -> Self {
        Self::new(H3PairingClientConfig::default().with_request_gzip(false))
    }
}

impl DirectH3Dialer {
    /// Creates a real direct HTTP/3 dialer using `config`.
    ///
    /// Sets `request_gzip = false` so this carrier matches HTTP/2
    /// `Carrier::send`, where higher-level pairing callers decide whether to
    /// request and decode gzip.
    pub fn new(config: H3PairingClientConfig) -> Self {
        Self {
            config: config.with_request_gzip(false),
            custom_endpoint: None,
            v4_endpoint: StdMutex::new(None),
            v6_endpoint: StdMutex::new(None),
        }
    }

    /// Creates a dialer pinned to an explicit caller-supplied `noq::Endpoint`
    /// (for deterministic simulated-socket / blackhole / loss tests).
    pub fn with_endpoint(endpoint: Endpoint, config: H3PairingClientConfig) -> Self {
        Self {
            config: config.with_request_gzip(false),
            custom_endpoint: Some(endpoint),
            v4_endpoint: StdMutex::new(None),
            v6_endpoint: StdMutex::new(None),
        }
    }

    fn endpoint_for(
        &self,
        target: SocketAddr,
        lan_interface: Option<(u32, String)>,
        config: &mut H3PairingClientConfig,
    ) -> Result<(Endpoint, Option<Endpoint>), QuicDialError> {
        if let Some((iface_index, iface_name)) = lan_interface {
            let std_socket = bind_udp_socket_on_interface(
                target.is_ipv4(),
                iface_index,
                &iface_name,
            )
            .map_err(|err| {
                QuicDialError::policy(format!(
                    "LAN UDP interface confinement failed on {iface_name} (#{iface_index}): {err}"
                ))
            })?;
            let endpoint = if self.custom_endpoint.is_none() || config.packet_routes.is_some() {
                PacketRoutes::bind(std_socket, None, Default::default()).map(
                    |(endpoint, confined)| {
                        config.packet_routes = Some(confined);
                        endpoint
                    },
                )
            } else {
                Endpoint::new(
                    EndpointConfig::default(),
                    None,
                    std_socket,
                    Arc::new(TokioRuntime),
                )
            }
            .map_err(|err| {
                QuicDialError::policy(format!(
                    "failed to initialize interface-confined QUIC endpoint: {err}"
                ))
            })?;
            return Ok((endpoint.clone(), Some(endpoint)));
        }

        if let Some(custom) = &self.custom_endpoint {
            return Ok((custom.clone(), None));
        }

        let slot = if target.is_ipv4() {
            &self.v4_endpoint
        } else {
            &self.v6_endpoint
        };
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((existing, routes)) = guard.as_ref() {
            config.packet_routes = Some(routes.clone());
            return Ok((existing.clone(), None));
        }
        let bind_addr = if target.is_ipv4() {
            SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)
        } else {
            SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0)
        };
        let (endpoint, routes) = std::net::UdpSocket::bind(bind_addr)
            .and_then(PacketRoutes::direct_client)
            .map_err(|err| {
                QuicDialError::udp_reachability(format!(
                    "failed to bind local QUIC client UDP socket {bind_addr}: {err}"
                ))
            })?;
        *guard = Some((endpoint.clone(), routes.clone()));
        config.packet_routes = Some(routes);
        Ok((endpoint, None))
    }
}

impl DirectQuicDialer for DirectH3Dialer {
    fn dial_packet(
        &self,
        request: shaman_pairing::direct_quic::PacketQuicDialRequest,
    ) -> BoxFuture<'static, Option<DirectQuicDialSuccess>> {
        let mut config = self.config.clone();
        let custom = self.custom_endpoint.clone();
        Box::pin(async move {
            let Some(leg) = request.join.await else {
                shaman_pairing::traversal_event!("relay packet join unavailable");
                return None;
            };
            let (endpoint, routes) = match custom {
                Some(endpoint) => (endpoint, config.packet_routes.clone()?),
                None => PacketRoutes::websocket(None)
                    .inspect_err(|e| shaman_pairing::traversal_event!("relay endpoint failed: {e}"))
                    .ok()?,
            };
            let path = routes
                .install(leg)
                .inspect_err(|e| shaman_pairing::traversal_event!("relay path install failed: {e}"))
                .ok()?;
            config.packet_routes = Some(routes);
            let request = DirectQuicDialRequest {
                address: path.route().tuple.remote(),
                lan_interface: None,
                server_pin: request.server_pin,
                identity: request.identity,
                enrollment_token: request.enrollment_token,
                timeout: request.timeout,
                wanted: request.wanted,
            };
            Self::with_endpoint(endpoint, config)
                .connect(request, Some(path))
                .await
                .inspect_err(|e| shaman_pairing::traversal_event!("relay handshake failed: {e}"))
                .ok()
        })
    }
    fn dial(
        &self,
        request: DirectQuicDialRequest,
    ) -> BoxFuture<'static, Result<DirectQuicDialSuccess, QuicDialError>> {
        self.connect(request, None)
    }
}
impl DirectH3Dialer {
    fn connect(
        &self,
        request: DirectQuicDialRequest,
        packet: Option<crate::packet::PacketPath>,
    ) -> BoxFuture<'static, Result<DirectQuicDialSuccess, QuicDialError>> {
        let mut config = self.config.clone();
        let endpoint_result =
            self.endpoint_for(request.address, request.lan_interface.clone(), &mut config);
        Box::pin(async move {
            let (endpoint, owned_endpoint) = endpoint_result?;

            let mut wanted = request.wanted.0;
            if wanted.has_changed().is_err() {
                return Err(QuicDialError::cancelled(
                    "direct QUIC dial cancelled before start",
                ));
            }

            let transport_config = resolve_transport_config(
                &config.limits,
                config.packet_routes.as_ref(),
                config.transport_config.clone(),
            )
            .map_err(|err| QuicDialError::policy(err.to_string()))?;

            let pinned = QuicPinnedClient::new(
                request.server_pin,
                &request.identity.signer,
                request.enrollment_token.as_ref(),
                config.cipher_policy,
            )
            .map_err(|err| QuicDialError::policy(err.to_string()))?;

            let clock = config
                .clock
                .clone()
                .unwrap_or_else(|| Arc::new(SystemSigningClock));
            let cancel_token = SignCancelToken::new();
            let cancel_watcher = {
                let token = cancel_token.clone();
                tokio::spawn(async move {
                    while wanted.changed().await.is_ok() {}
                    token.cancel();
                })
            };

            let deadline = clock.now() + request.timeout;
            let sign_context = SignContext::local()
                .with_enclosing_deadline(deadline)
                .with_cancel(cancel_token.clone());
            let opts = QuicConnectOptions::default()
                .with_sign_context(sign_context)
                .with_transport_config(transport_config)
                .with_clock(clock);

            let (connect_res, failure_latch) = connect_quic_with_context_detailed(
                &endpoint,
                &pinned,
                request.address,
                SERVING_IDENTITY_NAME,
                opts,
            )
            .await;

            cancel_watcher.abort();

            let established = match connect_res {
                Ok(established) => established,
                Err(err) => {
                    return Err(classify_quic_connect_error(
                        err,
                        failure_latch.get(),
                        failure_latch.sign_started(),
                        cancel_token.is_cancelled(),
                    ));
                }
            };

            let server = AuthenticatedServerConnection::from_verified_identity(
                established.authenticated.peer_identity().clone(),
                &request.server_pin,
            )
            .map_err(|err| {
                QuicDialError::authentication(AttemptFailure::FailedProof, err.to_string())
            })?;

            let (h3, driver) = H3Client::connect_with_observer(
                established.connection.clone(),
                config.limits,
                config.stream_observer.clone(),
            )
            .await
            .map_err(|err| QuicDialError::policy(format!("HTTP/3 setup failed: {err}")))?;

            let paths = config
                .packet_routes
                .as_ref()
                .filter(|r| {
                    established.connection.is_multipath_enabled()
                        || r.owner(request.address) != Some(crate::RouteOwner::Direct)
                })
                .map(|r| r.client(&established.connection, request.address))
                .transpose()
                .map_err(|err| QuicDialError::policy(err.to_string()))?;
            let driver_task = tokio::spawn(async move {
                let _ = driver.run().await;
            });

            let h3_conn = H3PairingConnection::from_established(
                request
                    .enrollment_token
                    .is_none()
                    .then(|| request.identity.fingerprint()),
                paths,
                h3,
                established.authenticated,
                established.connection,
                driver_task.abort_handle(),
                &config,
            );

            Ok(DirectQuicDialSuccess {
                carrier: DirectH3Carrier::with_owned_endpoint(h3_conn, owned_endpoint, packet),
                server,
            })
        })
    }
}

fn classify_quic_connect_error(
    err: QuicClientConnectError,
    sign_failure: QuicSignFailureKind,
    sign_started: bool,
    externally_cancelled: bool,
) -> QuicDialError {
    if externally_cancelled || sign_failure == QuicSignFailureKind::Cancelled {
        return QuicDialError::cancelled("direct QUIC dial cancelled");
    }
    match err {
        QuicClientConnectError::Cancelled => QuicDialError::cancelled("direct QUIC dial cancelled"),
        QuicClientConnectError::TimedOut => {
            if sign_failure == QuicSignFailureKind::TimedOut || sign_started {
                QuicDialError::slow_signing("client signing exceeded QUIC handshake deadline")
            } else {
                QuicDialError::udp_reachability("UDP didn't answer before handshake timeout")
            }
        }
        QuicClientConnectError::PeerAuth {
            failure,
            connection,
        } => QuicDialError::authentication(AttemptFailure::from(*failure), connection.to_string()),
        QuicClientConnectError::AuthInvariant(auth) => {
            let detail = auth.to_string();
            let kind = match auth {
                QuicConnectionAuthError::WrongServerPin { expected, actual } => {
                    AttemptFailure::WrongPin { expected, actual }
                }
                _ => AttemptFailure::FailedProof,
            };
            QuicDialError::authentication(kind, detail)
        }
        QuicClientConnectError::Config(err) => QuicDialError::policy(err.to_string()),
        QuicClientConnectError::Connect(err) => QuicDialError::udp_reachability(err.to_string()),
        QuicClientConnectError::Connection(conn_err) => {
            if sign_failure == QuicSignFailureKind::TimedOut
                || sign_failure == QuicSignFailureKind::Other
            {
                return QuicDialError::slow_signing(conn_err.to_string());
            }
            match &conn_err {
                ConnectionError::TimedOut | ConnectionError::Reset => {
                    if sign_started {
                        QuicDialError::slow_signing(conn_err.to_string())
                    } else {
                        QuicDialError::udp_reachability(conn_err.to_string())
                    }
                }
                ConnectionError::LocallyClosed => {
                    QuicDialError::cancelled("QUIC connection closed locally")
                }
                ConnectionError::ConnectionClosed(close) => {
                    let code = close.error_code;
                    let raw = u64::from(code);
                    if code == TransportErrorCode::CONNECTION_REFUSED {
                        QuicDialError::overload(format!(
                            "serving server refused QUIC handshake: {conn_err}"
                        ))
                    } else if raw == 0x0150 {
                        // TLS AlertDescription::InternalError (80) is emitted when
                        // server-side async signing fails or expires.
                        QuicDialError::slow_signing(format!(
                            "peer TLS internal error during handshake: {conn_err}"
                        ))
                    } else if (0x0100..=0x01ff).contains(&raw) {
                        QuicDialError::authentication(
                            AttemptFailure::FailedProof,
                            conn_err.to_string(),
                        )
                    } else {
                        // Peer answered over UDP with a transport-level close;
                        // never count as UDP reachability failure.
                        QuicDialError::overload(conn_err.to_string())
                    }
                }
                ConnectionError::ApplicationClosed(_) => {
                    // Peer answered over UDP and closed at application level.
                    QuicDialError::overload(conn_err.to_string())
                }
                ConnectionError::VersionMismatch
                | ConnectionError::CidsExhausted
                | ConnectionError::TransportError(_) => QuicDialError::policy(conn_err.to_string()),
            }
        }
    }
}

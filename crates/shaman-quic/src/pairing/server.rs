//! Staged HTTP/3 pairing server mounting any `tower_service::Service` (including
//! Shaman's shared Axum pairing `Router`) over verified per-connection mutual
//! TLS 1.3 peer facts, shared [`ServingHandshakeAdmission`], pre-validation
//! address screening, and live connection revocation (#1185).

use std::{
    any::Any,
    collections::HashMap,
    future::Future,
    net::SocketAddr,
    pin::{Pin, pin},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use http::{Request, Response};
use shaman_identity::SignCancelToken;
use shaman_pairing::pq::admission::{ArrivalKind, ServingHandshakeAdmission};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinSet,
};
use tower_service::Service;

use crate::{
    admission::{
        QuicAcceptOptions, QuicAddressValidationPolicy, QuicIncomingScreen,
        QuicServingHandshakeError, RefusedArrivals, accept_quic_with_slot, screen_quic_incoming,
    },
    facts::CompletedQuicPeerFacts,
    http3::{
        H3ConfigError, H3ErrorCode, H3Limits, H3RequestBody, H3ServerConnection, H3ServerHandle,
        H3StreamEvent,
    },
    pairing::resolve_transport_config,
    tls::QuicTlsServerConfig,
};

/// Default maximum concurrent established HTTP/3 pairing connections per server.
pub const DEFAULT_MAX_ACTIVE_CONNECTIONS: usize = 256;

/// Thin `tower_service::Service` adapter mapping [`H3RequestBody`] into an
/// application's request body type (for example `axum::body::Body::new`) without
/// coupling `shaman-quic` to any web framework crate.
#[derive(Clone)]
pub struct MapRequestBody<S, F> {
    inner: S,
    map_body: F,
}

impl<S, F> MapRequestBody<S, F> {
    /// Wraps `inner` so every incoming [`H3RequestBody`] is converted with `map_body`.
    pub fn new(inner: S, map_body: F) -> Self {
        Self { inner, map_body }
    }
}

impl<S, F, ReqBody> Service<Request<H3RequestBody>> for MapRequestBody<S, F>
where
    S: Service<Request<ReqBody>>,
    F: Fn(H3RequestBody) -> ReqBody,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<H3RequestBody>) -> Self::Future {
        let req = req.map(&self.map_body);
        self.inner.call(req)
    }
}

/// Application service, revocation cut signal, and RAII guard bound for one
/// verified peer QUIC connection.
pub struct H3BoundPeerService<S> {
    /// Tower/Axum service layered with this connection's verified peer facts.
    pub service: S,
    /// Resolves immediately when this connection must be cut (peer removed,
    /// Serving disabled, or Server shutdown).
    pub cut: Pin<Box<dyn Future<Output = ()> + Send>>,
    /// Opaque RAII guard dropped only after every in-flight stream on this
    /// connection has exited (e.g. peer activity counter).
    pub guard: Box<dyn Any + Send>,
}

impl<S> H3BoundPeerService<S> {
    /// Creates a bound peer service with an explicit revocation signal and guard.
    pub fn new(
        service: S,
        cut: Pin<Box<dyn Future<Output = ()> + Send>>,
        guard: Box<dyn Any + Send>,
    ) -> Self {
        Self {
            service,
            cut,
            guard,
        }
    }

    /// Creates a bound peer service that never cuts independently of server shutdown.
    pub fn without_cut(service: S) -> Self {
        Self {
            service,
            cut: Box::pin(std::future::pending()),
            guard: Box::new(()),
        }
    }
}

/// Per-connection binder mapping verified [`CompletedQuicPeerFacts`] to the
/// shared pairing application service and revocation lifecycle.
pub trait H3PairingBinder: Send + Sync + 'static {
    type Service: Service<Request<H3RequestBody>, Response = Response<Self::ResBody>>
        + Clone
        + Send
        + 'static;
    type ResBody: http_body::Body<Data = Bytes> + Send + 'static;

    /// Binds one freshly authenticated peer connection's immutable facts to the
    /// pairing application service.
    fn bind_peer(&self, facts: CompletedQuicPeerFacts) -> H3BoundPeerService<Self::Service>;

    /// Like [`Self::bind_peer`], also providing the actual live remote
    /// `SocketAddr` and local `IpAddr` observed on the accepted QUIC
    /// connection (`#1288`, `#1289`).
    fn bind_peer_with_addrs(
        &self,
        facts: CompletedQuicPeerFacts,
        _remote_addr: std::net::SocketAddr,
        _local_ip: Option<std::net::IpAddr>,
    ) -> H3BoundPeerService<Self::Service> {
        self.bind_peer(facts)
    }

    /// Bind the same service with path-specific policy cuts available.
    fn bind_multipath_peer(
        &self,
        facts: CompletedQuicPeerFacts,
        _owner: crate::RouteOwner,
        _paths: crate::ServerMultipathHandle,
    ) -> H3BoundPeerService<Self::Service> {
        self.bind_peer(facts)
    }

    /// Like [`Self::bind_multipath_peer`], also providing the initial live
    /// remote `SocketAddr` and local `IpAddr` observed on the accepted QUIC
    /// connection (`#1288`, `#1289`).
    fn bind_multipath_peer_with_addrs(
        &self,
        facts: CompletedQuicPeerFacts,
        owner: crate::RouteOwner,
        paths: crate::ServerMultipathHandle,
        _remote_addr: std::net::SocketAddr,
        _local_ip: Option<std::net::IpAddr>,
    ) -> H3BoundPeerService<Self::Service> {
        self.bind_multipath_peer(facts, owner, paths)
    }
}

/// Configuration for an isolated [`H3PairingServer`].
#[derive(Clone)]
pub struct H3PairingServerConfig {
    /// Admission arrival classification (`ArrivalKind::Quic` for direct UDP,
    /// `ArrivalKind::Relay` for relayed QUIC).
    pub arrival_kind: ArrivalKind,
    /// Pre-admission address validation screening policy (RFC 9000 §8.1).
    pub address_validation: QuicAddressValidationPolicy,
    /// Bounded HTTP/3 and QUIC flow-control / stream limits.
    pub limits: H3Limits,
    /// Maximum concurrent established HTTP/3 connections served simultaneously.
    pub max_active_connections: usize,
    /// Shared UDP and packet endpoint. Owns the fixed MTU and path budget.
    pub packet_routes: Option<crate::packet::PacketRoutes>,
    /// Optional explicit transport for a direct-only endpoint.
    pub transport_config: Option<Arc<noq::TransportConfig>>,
    /// Optional bounded stream lifecycle observer forwarded to every connection.
    pub stream_observer: Option<mpsc::Sender<H3StreamEvent>>,
}

impl Default for H3PairingServerConfig {
    fn default() -> Self {
        Self {
            arrival_kind: ArrivalKind::Quic,
            address_validation: QuicAddressValidationPolicy::AllowUnvalidated,
            limits: H3Limits::default(),
            max_active_connections: DEFAULT_MAX_ACTIVE_CONNECTIONS,
            packet_routes: None,
            transport_config: None,
            stream_observer: None,
        }
    }
}

impl H3PairingServerConfig {
    pub fn with_arrival_kind(mut self, kind: ArrivalKind) -> Self {
        self.arrival_kind = kind;
        self
    }

    pub fn with_address_validation(mut self, policy: QuicAddressValidationPolicy) -> Self {
        self.address_validation = policy;
        self
    }

    pub fn with_limits(mut self, limits: H3Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_max_active_connections(mut self, max: usize) -> Self {
        self.max_active_connections = max;
        self
    }

    pub fn with_packet_routes(mut self, routes: crate::packet::PacketRoutes) -> Self {
        self.packet_routes = Some(routes);
        self
    }

    pub fn with_transport_config(mut self, transport: Arc<noq::TransportConfig>) -> Self {
        self.transport_config = Some(transport);
        self
    }

    pub fn with_stream_observer(mut self, observer: mpsc::Sender<H3StreamEvent>) -> Self {
        self.stream_observer = Some(observer);
        self
    }
}

/// Point-in-time observability snapshot of an [`H3PairingServer`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct H3PairingServerSnapshot {
    pub active_handshakes: usize,
    pub active_connections: usize,
    pub total_accepted: u64,
    pub total_retry_sent: u64,
    pub total_unvalidated_ignored: u64,
    pub total_shed: u64,
    pub total_handshake_failed: u64,
    pub total_revoked: u64,
    pub total_completed: u64,
    pub unclaimed_stop_watchers: usize,
    pub total_stopped_watchers: usize,
}

#[derive(Default)]
struct ServerCounters {
    active_handshakes: AtomicUsize,
    active_connections: AtomicUsize,
    total_accepted: AtomicU64,
    total_retry_sent: AtomicU64,
    total_unvalidated_ignored: AtomicU64,
    total_shed: AtomicU64,
    total_handshake_failed: AtomicU64,
    total_revoked: AtomicU64,
    total_completed: AtomicU64,
    next_conn_id: AtomicUsize,
}

type ActiveHandleMap = Arc<StdMutex<HashMap<usize, H3ServerHandle>>>;

enum ServerCommand {
    ShutdownGraceful(oneshot::Sender<()>),
    ShutdownAbrupt(oneshot::Sender<()>),
}

struct ServerSupervisorContext<B> {
    endpoint: noq::Endpoint,
    tls_config: QuicTlsServerConfig,
    admission: ServingHandshakeAdmission,
    binder: Arc<B>,
    config: H3PairingServerConfig,
    transport_config: Arc<noq::TransportConfig>,
    counters: Arc<ServerCounters>,
    active_handles: ActiveHandleMap,
    conn_permits: Arc<Semaphore>,
    server_cancel: SignCancelToken,
}

/// Control handle for a running isolated [`H3PairingServer`].
#[derive(Clone)]
pub struct H3PairingServerHandle {
    endpoint: noq::Endpoint,
    counters: Arc<ServerCounters>,
    active_handles: ActiveHandleMap,
    command_tx: mpsc::Sender<ServerCommand>,
}

impl H3PairingServerHandle {
    /// Returns the local UDP socket address bound by this HTTP/3 pairing server.
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Returns a reference to the underlying QUIC [`noq::Endpoint`].
    pub fn endpoint(&self) -> &noq::Endpoint {
        &self.endpoint
    }

    /// Returns a live snapshot of active handshakes, connections, counters, and
    /// stream stop watchers for observability and leak verification.
    pub fn snapshot(&self) -> H3PairingServerSnapshot {
        let (unclaimed_stop_watchers, total_stopped_watchers) = {
            let handles = self
                .active_handles
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            handles.values().fold((0usize, 0usize), |(u, s), handle| {
                (
                    u + handle.unclaimed_stop_watchers(),
                    s + handle.quic_connection().stopped_watcher_count(),
                )
            })
        };
        H3PairingServerSnapshot {
            active_handshakes: self.counters.active_handshakes.load(Ordering::Acquire),
            active_connections: self.counters.active_connections.load(Ordering::Acquire),
            total_accepted: self.counters.total_accepted.load(Ordering::Acquire),
            total_retry_sent: self.counters.total_retry_sent.load(Ordering::Acquire),
            total_unvalidated_ignored: self
                .counters
                .total_unvalidated_ignored
                .load(Ordering::Acquire),
            total_shed: self.counters.total_shed.load(Ordering::Acquire),
            total_handshake_failed: self.counters.total_handshake_failed.load(Ordering::Acquire),
            total_revoked: self.counters.total_revoked.load(Ordering::Acquire),
            total_completed: self.counters.total_completed.load(Ordering::Acquire),
            unclaimed_stop_watchers,
            total_stopped_watchers,
        }
    }

    /// Stops accepting new arrivals, cancels in-flight handshakes, sends HTTP/3
    /// `GOAWAY` to active connections, drains within `limits.graceful_shutdown_timeout`,
    /// closes any stragglers, and waits for all server tasks to exit cleanly.
    pub async fn shutdown_graceful(&self) {
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .command_tx
            .send(ServerCommand::ShutdownGraceful(ack_tx))
            .await
            .is_ok()
        {
            let _ = ack_rx.await;
        }
    }

    /// Stops accepting new arrivals, cancels in-flight handshakes, immediately
    /// closes all active QUIC connections, and waits for all server tasks to exit and, within
    /// `limits.close_heard_timeout`, for each peer to hear its connection closed. Call it while
    /// the endpoint's UDP socket is still attached, since nothing else tells a peer.
    pub async fn shutdown_abrupt(&self) {
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .command_tx
            .send(ServerCommand::ShutdownAbrupt(ack_tx))
            .await
            .is_ok()
        {
            let _ = ack_rx.await;
        }
    }
}

/// Entrypoint for running an HTTP/3 pairing server over `noq` + `h3`.
pub struct H3PairingServer;

/// Wraps [`noq::TokioRuntime`] so an [`H3PairingServer`] started from an owned
/// UDP socket tracks every `EndpointDriver` and `ConnectionDriver` task it
/// spawns and can abort + join them on abrupt shutdown, releasing the bound OS
/// UDP socket deterministically before immediate fixed-port rebinds.
#[derive(Debug)]
struct TrackedNoqRuntime {
    inner: noq::TokioRuntime,
    tasks: StdMutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl TrackedNoqRuntime {
    fn new() -> Self {
        Self {
            inner: noq::TokioRuntime,
            tasks: StdMutex::new(Vec::new()),
        }
    }

    async fn abort_and_join_all(&self) {
        let handles: Vec<tokio::task::JoinHandle<()>> = {
            let mut guard = self
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for handle in &handles {
            handle.abort();
        }
        for handle in handles {
            let _ = handle.await;
        }
    }
}

impl noq::Runtime for TrackedNoqRuntime {
    fn new_timer(&self, i: std::time::Instant) -> std::pin::Pin<Box<dyn noq::AsyncTimer>> {
        self.inner.new_timer(i)
    }

    fn spawn(&self, future: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>) {
        let handle = tokio::spawn(future);
        let mut guard = self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|h| !h.is_finished());
        guard.push(handle);
    }

    fn wrap_udp_socket(
        &self,
        t: std::net::UdpSocket,
    ) -> std::io::Result<Box<dyn noq::AsyncUdpSocket>> {
        self.inner.wrap_udp_socket(t)
    }

    fn now(&self) -> std::time::Instant {
        self.inner.now()
    }
}

impl H3PairingServer {
    /// Adopts an already bound OS UDP `socket` into a `noq::Endpoint` and
    /// starts serving incoming QUIC pairing connections over it.
    pub fn start_with_udp_socket<B>(
        socket: std::net::UdpSocket,
        tls_config: QuicTlsServerConfig,
        admission: ServingHandshakeAdmission,
        binder: Arc<B>,
        config: H3PairingServerConfig,
    ) -> Result<H3PairingServerHandle, String>
    where
        B: H3PairingBinder,
        <B::Service as Service<Request<H3RequestBody>>>::Future: Send + 'static,
        <B::Service as Service<Request<H3RequestBody>>>::Error: Send + 'static,
        <B::ResBody as http_body::Body>::Error: Send + 'static,
    {
        let tracked_runtime = Arc::new(TrackedNoqRuntime::new());
        let endpoint = noq::Endpoint::new(
            noq::EndpointConfig::default(),
            Some(tls_config.clone().into_noq_server_config()),
            socket,
            tracked_runtime.clone(),
        )
        .map_err(|err| format!("adopt UDP socket in noq Endpoint: {err}"))?;
        Self::start_inner(
            endpoint,
            tls_config,
            admission,
            binder,
            config,
            Some(tracked_runtime),
        )
        .map_err(|err| format!("start H3PairingServer: {err}"))
    }

    /// Starts serving incoming QUIC pairing connections on `endpoint`, sharing
    /// `admission`'s 64 serving slots and mounting `binder`'s pairing application
    /// over verified per-connection mutual TLS 1.3 facts.
    pub fn start<B>(
        endpoint: noq::Endpoint,
        tls_config: QuicTlsServerConfig,
        admission: ServingHandshakeAdmission,
        binder: Arc<B>,
        config: H3PairingServerConfig,
    ) -> Result<H3PairingServerHandle, H3ConfigError>
    where
        B: H3PairingBinder,
        <B::Service as Service<Request<H3RequestBody>>>::Future: Send + 'static,
        <B::Service as Service<Request<H3RequestBody>>>::Error: Send + 'static,
        <B::ResBody as http_body::Body>::Error: Send + 'static,
    {
        Self::start_inner(endpoint, tls_config, admission, binder, config, None)
    }

    fn start_inner<B>(
        endpoint: noq::Endpoint,
        tls_config: QuicTlsServerConfig,
        admission: ServingHandshakeAdmission,
        binder: Arc<B>,
        config: H3PairingServerConfig,
        tracked_runtime: Option<Arc<TrackedNoqRuntime>>,
    ) -> Result<H3PairingServerHandle, H3ConfigError>
    where
        B: H3PairingBinder,
        <B::Service as Service<Request<H3RequestBody>>>::Future: Send + 'static,
        <B::Service as Service<Request<H3RequestBody>>>::Error: Send + 'static,
        <B::ResBody as http_body::Body>::Error: Send + 'static,
    {
        if config.max_active_connections == 0 {
            return Err(H3ConfigError::ZeroBound {
                field: "max_active_connections",
            });
        }
        let transport_config = resolve_transport_config(
            &config.limits,
            config.packet_routes.as_ref(),
            config.transport_config.clone(),
        )?;
        let counters = Arc::new(ServerCounters::default());
        let active_handles: ActiveHandleMap = Arc::new(StdMutex::new(HashMap::new()));
        let (command_tx, command_rx) = mpsc::channel(4);
        let handle = H3PairingServerHandle {
            endpoint: endpoint.clone(),
            counters: Arc::clone(&counters),
            active_handles: Arc::clone(&active_handles),
            command_tx,
        };
        let ctx = Arc::new(ServerSupervisorContext {
            endpoint,
            tls_config,
            admission,
            binder,
            conn_permits: Arc::new(Semaphore::new(config.max_active_connections)),
            config,
            transport_config,
            counters,
            active_handles,
            server_cancel: SignCancelToken::new(),
        });

        tokio::spawn(run_server_supervisor(ctx, command_rx, tracked_runtime));

        Ok(handle)
    }
}

async fn run_server_supervisor<B>(
    ctx: Arc<ServerSupervisorContext<B>>,
    mut command_rx: mpsc::Receiver<ServerCommand>,
    tracked_runtime: Option<Arc<TrackedNoqRuntime>>,
) where
    B: H3PairingBinder,
    <B::Service as Service<Request<H3RequestBody>>>::Future: Send + 'static,
    <B::Service as Service<Request<H3RequestBody>>>::Error: Send + 'static,
    <B::ResBody as http_body::Body>::Error: Send + 'static,
{
    let mut tasks = JoinSet::new();
    let mut refused = RefusedArrivals::default();

    let shutdown_cmd = loop {
        tokio::select! {
            biased;
            cmd = command_rx.recv() => {
                break cmd;
            }
            Some(_joined) = tasks.join_next(), if !tasks.is_empty() => {}
            incoming = ctx.endpoint.accept() => {
                let Some(incoming) = incoming else {
                    break None;
                };
                // Screen address validation synchronously BEFORE acquiring any
                // handshake slot, constructing TLS state, or spawning a task.
                let incoming = match screen_quic_incoming(incoming, ctx.config.address_validation) {
                    QuicIncomingScreen::Admit(incoming) => *incoming,
                    QuicIncomingScreen::RetrySent => {
                        ctx.counters.total_retry_sent.fetch_add(1, Ordering::AcqRel);
                        continue;
                    }
                    QuicIncomingScreen::UnvalidatedIgnored => {
                        ctx.counters
                            .total_unvalidated_ignored
                            .fetch_add(1, Ordering::AcqRel);
                        continue;
                    }
                };
                // Acquire shared serving admission slot synchronously so excess
                // arrivals are shed without spawning tasks.
                let owner = match &ctx.config.packet_routes {
                    Some(routes) => routes.owner(incoming.remote_address()),
                    None => Some(crate::RouteOwner::Direct),
                };
                let arrival = match owner {
                    None => {
                        incoming.ignore();
                        continue;
                    }
                    Some(crate::RouteOwner::Relay { .. }) => ArrivalKind::Relay,
                    Some(_) => ctx.config.arrival_kind,
                };
                let Some(incoming) = refused.screen(incoming) else {
                    continue;
                };
                let slot = match ctx.admission.try_acquire_slot(arrival, None) {
                    Ok(slot) => slot,
                    Err(_shed) => {
                        refused.refuse(incoming);
                        ctx.counters.total_shed.fetch_add(1, Ordering::AcqRel);
                        continue;
                    }
                };
                let task_ctx = Arc::clone(&ctx);
                tasks.spawn(async move {
                    serve_admitted_incoming(task_ctx, slot, incoming).await;
                });
            }
        }
    };

    // Leaving the accept loop stops admission. Keep the config until the endpoint
    // closes because noq still uses its buffer limits for late packets belonging
    // to pending handshakes while existing connections drain.
    ctx.server_cancel.cancel();

    let (graceful, ack) = match shutdown_cmd {
        Some(ServerCommand::ShutdownGraceful(ack)) => (true, Some(ack)),
        Some(ServerCommand::ShutdownAbrupt(ack)) => (false, Some(ack)),
        None => (false, None),
    };

    let live_handles: Vec<H3ServerHandle> = {
        ctx.active_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    };

    if graceful {
        for handle in &live_handles {
            let _ = handle.shutdown().await;
        }
        let drain_timeout = ctx.config.limits.graceful_shutdown_timeout;
        let _ = tokio::time::timeout(drain_timeout, async {
            while tasks.join_next().await.is_some() {}
        })
        .await;
    }

    // Close any remaining active connections and endpoint so every remaining task exits.
    let remaining_handles: Vec<H3ServerHandle> = {
        ctx.active_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    };
    for handle in remaining_handles {
        handle.close(H3ErrorCode::H3_NO_ERROR, b"server shutdown");
    }
    ctx.endpoint.close(
        noq::VarInt::from_u64(H3ErrorCode::H3_NO_ERROR.value()).unwrap_or(noq::VarInt::MAX),
        b"server shutdown",
    );
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    // Closing only queues the CONNECTION_CLOSE frames. Whoever stops the server lets its UDP
    // socket go next, and unlike TCP the OS tells a peer nothing then: one that never heard the
    // close would await its answers until its own idle timeout.
    let _ = tokio::time::timeout(
        ctx.config.limits.close_heard_timeout,
        ctx.endpoint.wait_all_draining(),
    )
    .await;
    if let Some(tracked) = tracked_runtime {
        // Abort and join `noq`'s `EndpointDriver` and `ConnectionDriver` tasks
        // so RFC 9000 draining does not keep the bound OS UDP socket open
        // across an immediate fixed-port rebind or listener toggle.
        tracked.abort_and_join_all().await;
    }
    drop(ctx);

    if let Some(ack) = ack {
        let _ = ack.send(());
    }
}

async fn serve_admitted_incoming<B>(
    ctx: Arc<ServerSupervisorContext<B>>,
    slot: shaman_pairing::pq::admission::HandshakeSlot,
    incoming: noq::Incoming,
) where
    B: H3PairingBinder,
    <B::Service as Service<Request<H3RequestBody>>>::Future: Send + 'static,
    <B::Service as Service<Request<H3RequestBody>>>::Error: Send + 'static,
    <B::ResBody as http_body::Body>::Error: Send + 'static,
{
    let remote = incoming.remote_address();
    let hs_guard = AtomicCounterGuard::new(&ctx.counters.active_handshakes);
    let opts = QuicAcceptOptions::default()
        .with_transport_config(Arc::clone(&ctx.transport_config))
        .with_cancel(ctx.server_cancel.clone());
    let established =
        accept_quic_with_slot(&ctx.admission, slot, &ctx.tls_config, incoming, opts).await;
    drop(hs_guard);

    let established = match established {
        Ok(established) => established,
        Err(QuicServingHandshakeError::RetrySent) => {
            ctx.counters.total_retry_sent.fetch_add(1, Ordering::AcqRel);
            return;
        }
        Err(QuicServingHandshakeError::UnvalidatedIgnored) => {
            ctx.counters
                .total_unvalidated_ignored
                .fetch_add(1, Ordering::AcqRel);
            return;
        }
        Err(QuicServingHandshakeError::Shed(_)) => {
            ctx.counters.total_shed.fetch_add(1, Ordering::AcqRel);
            return;
        }
        Err(_) => {
            ctx.counters
                .total_handshake_failed
                .fetch_add(1, Ordering::AcqRel);
            return;
        }
    };

    let Ok(_conn_permit) = Arc::clone(&ctx.conn_permits).try_acquire_owned() else {
        established.connection.close(
            noq::VarInt::from_u64(H3ErrorCode::H3_EXCESSIVE_LOAD.value())
                .unwrap_or(noq::VarInt::MAX),
            b"max active connections reached",
        );
        ctx.counters.total_shed.fetch_add(1, Ordering::AcqRel);
        return;
    };

    let paths = if let Some(routes) = &ctx.config.packet_routes
        && (established.connection.is_multipath_enabled()
            || routes.owner(remote) != Some(crate::RouteOwner::Direct))
    {
        let Some(handle) = routes.server(&established.connection, remote) else {
            established
                .connection
                .close(noq::VarInt::from_u32(0), b"route unavailable");
            return;
        };
        Some(handle)
    } else {
        None
    };
    let _conn_guard = AtomicCounterGuard::new(&ctx.counters.active_connections);
    ctx.counters.total_accepted.fetch_add(1, Ordering::AcqRel);

    let local_ip = established
        .connection
        .path(noq::PathId::ZERO)
        .and_then(|p| p.local_ip().ok().flatten())
        .and_then(|ip| crate::filter_observed_socket_ip(ip, false));
    let bound = match paths {
        Some((owner, handle)) => ctx.binder.bind_multipath_peer_with_addrs(
            established.authenticated,
            owner,
            handle,
            remote,
            local_ip.and_then(|ip| crate::filter_observed_socket_ip(ip, owner.is_relay())),
        ),
        None => ctx
            .binder
            .bind_peer_with_addrs(established.authenticated, remote, local_ip),
    };
    let (h3_server, h3_handle) = match H3ServerConnection::accept_with_observer(
        established.connection.clone(),
        ctx.config.limits,
        ctx.config.stream_observer.clone(),
    )
    .await
    {
        Ok(pair) => pair,
        Err(_) => {
            established.connection.close(
                noq::VarInt::from_u64(H3ErrorCode::H3_INTERNAL_ERROR.value())
                    .unwrap_or(noq::VarInt::MAX),
                b"h3 accept failed",
            );
            return;
        }
    };

    let conn_id = ctx.counters.next_conn_id.fetch_add(1, Ordering::AcqRel);
    {
        let mut handles = ctx
            .active_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        handles.insert(conn_id, h3_handle.clone());
    }
    let _handle_guard = ActiveHandleGuard {
        map: Arc::clone(&ctx.active_handles),
        conn_id,
    };

    let mut serve_fut = pin!(h3_server.serve(bound.service));
    let mut cut = bound.cut;
    let revoked = tokio::select! {
        biased;
        () = cut.as_mut() => true,
        _res = serve_fut.as_mut() => false,
    };

    if revoked {
        ctx.counters.total_revoked.fetch_add(1, Ordering::AcqRel);
        h3_handle.close(H3ErrorCode::H3_NO_ERROR, b"connection revoked");
        // Await `serve_fut` so `H3ServerConnection::serve` aborts and joins
        // every stream handler task before releasing peer-activity and
        // admission guards.
        let _ = serve_fut.await;
    } else {
        ctx.counters.total_completed.fetch_add(1, Ordering::AcqRel);
    }

    drop(bound.guard);
    drop(established._established);
}

struct AtomicCounterGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> AtomicCounterGuard<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter }
    }
}

impl Drop for AtomicCounterGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ActiveHandleGuard {
    map: ActiveHandleMap,
    conn_id: usize,
}

impl Drop for ActiveHandleGuard {
    fn drop(&mut self) {
        let mut handles = self
            .map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        handles.remove(&self.conn_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_server_config_has_bounded_limits() {
        let cfg = H3PairingServerConfig::default();
        assert_eq!(cfg.limits.validate(), Ok(()));
        assert_eq!(cfg.max_active_connections, DEFAULT_MAX_ACTIVE_CONNECTIONS);
        assert_eq!(cfg.arrival_kind, ArrivalKind::Quic);
        assert_eq!(
            cfg.address_validation,
            QuicAddressValidationPolicy::AllowUnvalidated
        );
    }
}

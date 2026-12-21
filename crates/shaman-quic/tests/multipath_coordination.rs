//! End-to-end QUIC multipath coordination, replacement-path reservation, scheduler
//! synchronization, policy-cut, and sequenced HTTP/3 stream continuity tests
//! (#1186, Spec #1168 shipping condition 4, ADRs 0121–0122).
//!
//! Uses real `noq` QUIC v1 connections under Shaman's post-quantum mutual TLS 1.3
//! policy, real `http3` (`H3Client` / `H3ServerConnection`) sequenced streams, and
//! a synthetic multi-route UDP loopback router with independent directional gates.

mod common;

use std::{
    net::SocketAddr,
    num::NonZeroU32,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body::{Body, Frame};
use http_body_util::Empty;
use noq::{Connection, Endpoint, PathError, PathId, PathStatus, ServerConfig};
use shaman_identity::{IdentityKind, IdentitySigner, testing::deterministic_signer};
use shaman_pairing::SERVING_IDENTITY_NAME;
use shaman_quic::{
    ClientMultipathCoordinator, ClientMultipathHandle, FreshRecoveryReason, H3BodyError, H3Client,
    H3ClientDriver, H3Limits, H3ServerConnection, H3StreamId, MultipathConfig, MultipathError,
    MultipathEvent, MultipathTimings, NetworkResume, PathRole, PolicyCut, QuicCipherSuitePolicy,
    QuicPinnedClient, QuicTlsServerConfig, RetireReason, RouteDescriptor, RouteOwner, RoutePolicy,
    ServerMultipathCoordinator, ServerMultipathHandle, ServerRouteRegistry,
};
use tokio::{
    net::UdpSocket,
    sync::{Notify, mpsc},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tower_service::Service;

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

fn pid(n: u32) -> PathId {
    PathId::from(n)
}

fn fast_timings() -> MultipathTimings {
    MultipathTimings::default()
        .with_suspect_silence_timeout(Duration::from_millis(120))
        .with_probe_interval(Duration::from_millis(35))
        .with_poll_tick(Duration::from_millis(15))
        .with_validation_timeout(Duration::from_millis(600))
        .with_revalidation_timeout(Duration::from_millis(450))
        .with_initial_rtt(Duration::from_millis(15))
}

fn fast_config(max_paths: u32) -> MultipathConfig {
    MultipathConfig::default()
        .with_max_concurrent_paths(NonZeroU32::new(max_paths).expect("non-zero max_paths"))
        .with_timings(fast_timings())
}

fn fast_config_no_spare(max_paths: u32) -> MultipathConfig {
    fast_config(max_paths).with_reserved_spare_paths(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    Open,
    Drop,
    Hold,
    // Delay the first protected responses, including HANDSHAKE_DONE.
    HoldShortHeader,
    /// Allow `remaining` packets through, then switch automatically to `Hold`.
    AllowCountThenHold {
        remaining: usize,
    },
}

#[derive(Debug)]
struct SlotControl {
    c2s: Gate,
    s2c: Gate,
    held_c2s: Vec<Vec<u8>>,
    held_s2c: Vec<Vec<u8>>,
    c2s_forwarded: usize,
    s2c_forwarded: usize,
}

impl Default for SlotControl {
    fn default() -> Self {
        Self {
            c2s: Gate::Open,
            s2c: Gate::Open,
            held_c2s: Vec::new(),
            held_s2c: Vec::new(),
            c2s_forwarded: 0,
            s2c_forwarded: 0,
        }
    }
}

/// Synthetic multi-route UDP loopback switch giving one client endpoint and one server
/// endpoint `N` distinct UDP 4-tuples with independent directional Open/Drop/Hold gates.
struct SyntheticRouter {
    addrs: Vec<SocketAddr>,
    sockets: Vec<Arc<UdpSocket>>,
    controls: Arc<Vec<Mutex<SlotControl>>>,
    client_addr: SocketAddr,
    server_addr: SocketAddr,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for SyntheticRouter {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl SyntheticRouter {
    async fn start(slots: usize, client_addr: SocketAddr, server_addr: SocketAddr) -> Self {
        let mut addrs = Vec::with_capacity(slots);
        let mut sockets = Vec::with_capacity(slots);
        let mut controls_vec = Vec::with_capacity(slots);

        for _ in 0..slots {
            let sock = Arc::new(UdpSocket::bind(common::loopback_v4()).await.unwrap());
            addrs.push(sock.local_addr().unwrap());
            sockets.push(sock);
            controls_vec.push(Mutex::new(SlotControl::default()));
        }
        let controls = Arc::new(controls_vec);
        let mut tasks = Vec::with_capacity(slots);

        for idx in 0..slots {
            let sock = Arc::clone(&sockets[idx]);
            let controls = Arc::clone(&controls);
            tasks.push(tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                loop {
                    let Ok((n, src)) = sock.recv_from(&mut buf).await else {
                        break;
                    };
                    let (dst, is_c2s) = if src == client_addr {
                        (server_addr, true)
                    } else if src == server_addr {
                        (client_addr, false)
                    } else {
                        continue;
                    };

                    let forward = {
                        let mut guard = controls[idx]
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let ctrl = &mut *guard;
                        let (gate, held, counter) = if is_c2s {
                            (&mut ctrl.c2s, &mut ctrl.held_c2s, &mut ctrl.c2s_forwarded)
                        } else {
                            (&mut ctrl.s2c, &mut ctrl.held_s2c, &mut ctrl.s2c_forwarded)
                        };

                        match *gate {
                            Gate::HoldShortHeader if buf[0] & 0x80 == 0 => {
                                if held.len() < 128 {
                                    held.push(buf[..n].to_vec());
                                }
                                false
                            }
                            Gate::Open | Gate::HoldShortHeader => {
                                *counter += 1;
                                true
                            }
                            Gate::Drop => false,
                            Gate::Hold => {
                                if held.len() < 128 {
                                    held.push(buf[..n].to_vec());
                                }
                                false
                            }
                            Gate::AllowCountThenHold { ref mut remaining } => {
                                if *remaining > 0 {
                                    *remaining -= 1;
                                    *counter += 1;
                                    if *remaining == 0 {
                                        *gate = Gate::Hold;
                                    }
                                    true
                                } else {
                                    *gate = Gate::Hold;
                                    false
                                }
                            }
                        }
                    };

                    if forward {
                        let _ = sock.send_to(&buf[..n], dst).await;
                    }
                }
            }));
        }

        Self {
            addrs,
            sockets,
            controls,
            client_addr,
            server_addr,
            tasks,
        }
    }

    fn addr(&self, slot: usize) -> SocketAddr {
        self.addrs[slot]
    }

    fn set_gates(&self, slot: usize, c2s: Gate, s2c: Gate) {
        let mut ctrl = self.controls[slot]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ctrl.c2s = c2s;
        ctrl.s2c = s2c;
    }

    fn cut_both(&self, slot: usize) {
        self.set_gates(slot, Gate::Drop, Gate::Drop);
    }

    fn restore_both(&self, slot: usize) {
        self.set_gates(slot, Gate::Open, Gate::Open);
    }

    fn holds_reply(&self, slot: usize) -> bool {
        !self.controls[slot].lock().unwrap().held_s2c.is_empty()
    }

    /// Opens both directions on `slot` and flushes any held datagrams.
    async fn release_held(&self, slot: usize) {
        let (c2s_pkts, s2c_pkts) = {
            let mut ctrl = self.controls[slot]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ctrl.c2s = Gate::Open;
            ctrl.s2c = Gate::Open;
            (
                std::mem::take(&mut ctrl.held_c2s),
                std::mem::take(&mut ctrl.held_s2c),
            )
        };
        let sock = &self.sockets[slot];
        for pkt in c2s_pkts {
            let _ = sock.send_to(&pkt, self.server_addr).await;
        }
        for pkt in s2c_pkts {
            let _ = sock.send_to(&pkt, self.client_addr).await;
        }
    }

    fn forwarded_counts(&self, slot: usize) -> (usize, usize) {
        let ctrl = self.controls[slot]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (ctrl.c2s_forwarded, ctrl.s2c_forwarded)
    }
}

/// Streaming HTTP/3 body emitting monotonically increasing revision lines (`"1\n"`, `"2\n"`, ...).
struct SequencedRevisionBody {
    rx: mpsc::Receiver<Bytes>,
}

impl Body for SequencedRevisionBody {
    type Data = Bytes;
    type Error = H3BodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[derive(Clone)]
struct SequencedSessionService {
    subscriptions: Arc<AtomicUsize>,
    revision: Arc<AtomicUsize>,
    emit_enabled: Arc<AtomicBool>,
    producer_exited: Arc<AtomicBool>,
    producer_exit_notify: Arc<Notify>,
    emit_interval: Duration,
}

impl SequencedSessionService {
    fn new(emit_interval: Duration) -> Self {
        Self {
            subscriptions: Arc::new(AtomicUsize::new(0)),
            revision: Arc::new(AtomicUsize::new(0)),
            emit_enabled: Arc::new(AtomicBool::new(true)),
            producer_exited: Arc::new(AtomicBool::new(false)),
            producer_exit_notify: Arc::new(Notify::new()),
            emit_interval,
        }
    }

    fn current_revision(&self) -> usize {
        self.revision.load(Ordering::SeqCst)
    }

    fn set_emit_enabled(&self, enabled: bool) {
        self.emit_enabled.store(enabled, Ordering::SeqCst);
    }

    async fn wait_producer_exit(&self, limit: Duration) -> bool {
        if self.producer_exited.load(Ordering::SeqCst) {
            return true;
        }
        timeout(limit, self.producer_exit_notify.notified())
            .await
            .is_ok()
    }
}

impl Service<Request<shaman_quic::H3RequestBody>> for SequencedSessionService {
    type Response = Response<SequencedRevisionBody>;
    type Error = H3BodyError;
    type Future = Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>,
    >;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _req: Request<shaman_quic::H3RequestBody>) -> Self::Future {
        self.subscriptions.fetch_add(1, Ordering::SeqCst);
        let rev = Arc::clone(&self.revision);
        let emit_enabled = Arc::clone(&self.emit_enabled);
        let exited = Arc::clone(&self.producer_exited);
        let exit_notify = Arc::clone(&self.producer_exit_notify);
        let interval = self.emit_interval;

        Box::pin(async move {
            let (tx, rx) = mpsc::channel(16);
            tokio::spawn(async move {
                loop {
                    if emit_enabled.load(Ordering::SeqCst) {
                        let next = rev.fetch_add(1, Ordering::SeqCst) + 1;
                        if tx.send(Bytes::from(format!("{next}\n"))).await.is_err() {
                            break;
                        }
                    } else if tx.is_closed() {
                        break;
                    }
                    sleep(interval).await;
                }
                exited.store(true, Ordering::SeqCst);
                exit_notify.notify_waiters();
            });
            Ok(Response::builder()
                .status(StatusCode::OK)
                .body(SequencedRevisionBody { rx })
                .unwrap())
        })
    }
}

fn tls_exporter_marker(conn: &Connection) -> [u8; 32] {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, b"EXPORTER-shaman-multipath-test", b"")
        .expect("TLS exporter must succeed on established QUIC connection");
    out
}

struct LiveH3MultipathRig {
    _client_endpoint: Endpoint,
    _server_endpoint: Endpoint,
    router: SyntheticRouter,
    client_conn: Connection,
    server_conn: Connection,
    exporter: [u8; 32],
    client_coord: ClientMultipathHandle,
    server_coord: ServerMultipathHandle,
    initial_route_id: shaman_quic::RouteId,
    _client_coord_task: JoinHandle<()>,
    _server_coord_task: JoinHandle<()>,
    _h3_client_driver: JoinHandle<()>,
    _h3_server_driver: JoinHandle<()>,
    _h3_client: H3Client,
    service: SequencedSessionService,
    stream_id: H3StreamId,
    response_body: shaman_quic::H3ResponseBody,
    buf: Vec<u8>,
    last_seq: usize,
}

impl Drop for LiveH3MultipathRig {
    fn drop(&mut self) {
        self._client_coord_task.abort();
        self._server_coord_task.abort();
        self._h3_client_driver.abort();
        self._h3_server_driver.abort();
    }
}

impl LiveH3MultipathRig {
    async fn start(
        slots: usize,
        config: MultipathConfig,
        initial_owner: RouteOwner,
        slot_owners: &[(usize, RouteOwner)],
    ) -> Self {
        Self::start_with_configs(slots, config.clone(), config, initial_owner, slot_owners).await
    }

    async fn start_with_configs(
        slots: usize,
        client_config: MultipathConfig,
        server_config: MultipathConfig,
        initial_owner: RouteOwner,
        slot_owners: &[(usize, RouteOwner)],
    ) -> Self {
        let h3_limits = H3Limits::default();
        let (client_endpoint, server_endpoint) = test_endpoints(&client_config, &server_config);
        let router = SyntheticRouter::start(
            slots,
            client_endpoint.local_addr().unwrap(),
            server_endpoint.local_addr().unwrap(),
        )
        .await;

        let server_registry = ServerRouteRegistry::new(Some(RouteOwner::Direct));
        server_registry.register_remote(router.addr(0), initial_owner);
        for &(slot, owner) in slot_owners {
            server_registry.register_remote(router.addr(slot), owner);
        }

        let dial = client_endpoint
            .connect(router.addr(0), SERVING_IDENTITY_NAME)
            .unwrap();
        let accept = async {
            let incoming = server_endpoint.accept().await.unwrap();
            incoming.accept().unwrap().await.unwrap()
        };
        let (client_conn, server_conn) = tokio::join!(async { dial.await.unwrap() }, accept);
        client_conn.handshake_confirmed().await.unwrap();
        assert!(client_conn.is_multipath_enabled());
        assert!(server_conn.is_multipath_enabled());

        let exporter = tls_exporter_marker(&client_conn);
        assert_eq!(exporter, tls_exporter_marker(&server_conn));

        let (server_coord, server_driver) = ServerMultipathCoordinator::attach(
            server_conn.clone(),
            initial_owner,
            server_registry,
            RoutePolicy::default(),
            server_config,
        )
        .unwrap();
        let server_coord_task = tokio::spawn(server_driver.run());

        let (client_coord, client_driver, initial_route_id) = ClientMultipathCoordinator::attach(
            client_conn.clone(),
            RouteDescriptor::new(
                initial_owner,
                noq::FourTuple::new(
                    router.addr(0),
                    Some(client_endpoint.local_addr().unwrap().ip()),
                ),
            ),
            RoutePolicy::default(),
            client_config,
        )
        .unwrap();
        let client_coord_task = tokio::spawn(client_driver.run());

        // Wait briefly for initial PATH_NEW_CONNECTION_ID frames for reserved paths to arrive.
        wait_until(Duration::from_secs(2), || {
            client_conn
                .multipath_capacity()
                .is_some_and(|c| c.usable_replacement_paths == c.remaining_path_ids)
        })
        .await;

        let service = SequencedSessionService::new(Duration::from_millis(10));
        let ((h3_client, h3_driver), (h3_server, _h3_server_handle)) = tokio::join!(
            async {
                H3Client::connect(client_conn.clone(), h3_limits)
                    .await
                    .unwrap()
            },
            async {
                H3ServerConnection::accept(server_conn.clone(), h3_limits)
                    .await
                    .unwrap()
            }
        );
        let h3_server_driver = {
            let svc = service.clone();
            tokio::spawn(async move {
                let _ = h3_server.serve(svc).await;
            })
        };
        let h3_client_driver = tokio::spawn(async move {
            let _ = H3ClientDriver::run(h3_driver).await;
        });

        let req = Request::builder()
            .uri("https://test.invalid/session")
            .body(Empty::<Bytes>::new())
            .unwrap();
        let resp = h3_client.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let response_body = resp.into_body();
        let stream_id = response_body.stream_id();

        let mut rig = Self {
            _client_endpoint: client_endpoint,
            _server_endpoint: server_endpoint,
            router,
            client_conn,
            server_conn,
            exporter,
            client_coord,
            server_coord,
            initial_route_id,
            _client_coord_task: client_coord_task,
            _server_coord_task: server_coord_task,
            _h3_client_driver: h3_client_driver,
            _h3_server_driver: h3_server_driver,
            _h3_client: h3_client,
            service,
            stream_id,
            response_body,
            buf: Vec::new(),
            last_seq: 0,
        };
        rig.read_next_revisions(3, Duration::from_secs(2)).await;
        rig
    }

    /// Reads strictly monotonic revision lines through at least `current_revision + count`
    /// (ensuring revisions generated AFTER a path switch are received) and verifies identical
    /// TLS exporter and HTTP/3 stream ID throughout.
    async fn read_next_revisions(&mut self, count: usize, limit: Duration) {
        let target = self.service.current_revision().max(self.last_seq) + count;
        let deadline = Instant::now() + limit;
        while self.last_seq < target {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "sequenced HTTP/3 stream stalled at seq={} (wanted {target})",
                self.last_seq
            );
            let frame = timeout(
                remaining,
                http_body_util::BodyExt::frame(&mut self.response_body),
            )
            .await
            .expect("timed out waiting for next HTTP/3 frame")
            .expect("HTTP/3 stream ended unexpectedly")
            .expect("HTTP/3 stream returned error");
            if let Ok(data) = frame.into_data() {
                self.buf.extend_from_slice(&data);
                while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                    let line = std::str::from_utf8(&self.buf[..pos]).unwrap();
                    let next: usize = line.parse().unwrap();
                    self.buf.drain(..=pos);
                    assert_eq!(
                        next,
                        self.last_seq + 1,
                        "sequenced HTTP/3 read violated strict ordering"
                    );
                    self.last_seq = next;
                }
            }
        }
        assert_eq!(self.response_body.stream_id(), self.stream_id);
        assert_eq!(self.service.subscriptions.load(Ordering::SeqCst), 1);
        assert_eq!(tls_exporter_marker(&self.client_conn), self.exporter);
        assert_eq!(tls_exporter_marker(&self.server_conn), self.exporter);
    }

    fn server_stream_frames(&self, id: PathId) -> u64 {
        self.server_conn
            .path_stats(id)
            .map_or(0, |stats| stats.frame_tx.stream)
    }

    fn client_stream_frames(&self, id: PathId) -> u64 {
        self.client_conn
            .path_stats(id)
            .map_or(0, |stats| stats.frame_tx.stream)
    }
}

async fn wait_until(limit: Duration, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !pred() {
        assert!(
            Instant::now() < deadline,
            "condition did not become true within {limit:?}"
        );
        sleep(Duration::from_millis(10)).await;
    }
}

async fn leave_ack_outstanding(connection: &Connection) {
    connection.path(PathId::ZERO).unwrap().ping().unwrap();
    wait_until(Duration::from_millis(100), || {
        connection
            .path_progress(PathId::ZERO)
            .unwrap()
            .has_unacked_ack_eliciting()
    })
    .await;
    sleep(fast_timings().poll_tick * 2).await;
}

async fn wait_async_until<F, Fut>(limit: Duration, mut pred: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + limit;
    while !pred().await {
        assert!(
            Instant::now() < deadline,
            "async condition did not become true within {limit:?}"
        );
        sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_backup_carries_its_own_validation_confirmation() {
    let relay = RouteOwner::Relay {
        association_id: 135,
        generation: 1,
    };
    let rig = LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;

    // The primary is still eligible to send. It must not take the
    // confirmation from the new path, even when polled first.
    let (_, backup) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    let sent = |path| {
        rig.server_conn
            .path_stats(path)
            .unwrap()
            .frame_tx
            .path_status_backup
    };
    assert!(
        sent(backup) > 0,
        "backup confirmation went via another path"
    );
    assert_eq!(sent(PathId::ZERO), 0);
    assert_eq!(rig.server_stream_frames(backup), 0);
    assert_eq!(rig.client_stream_frames(backup), 0);
    assert_eq!(
        rig.client_coord.snapshot().await.unwrap().active_primary,
        Some(PathId::ZERO)
    );
}

// Keep the pending updates in one turn so noq cannot flush an intermediate status.
#[tokio::test]
async fn queued_status_cannot_take_a_new_confirmation_from_its_path() {
    let relay = RouteOwner::Relay {
        association_id: 136,
        generation: 1,
    };
    let rig = LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;
    let (_, backup) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    let sent = |path| {
        rig.server_conn
            .path_stats(path)
            .unwrap()
            .frame_tx
            .path_status_backup
    };
    let primary_before = sent(PathId::ZERO);
    let backup_before = sent(backup);
    let path = rig.server_conn.path(backup).unwrap();
    path.set_status(PathStatus::Available).unwrap();
    path.set_status(PathStatus::Backup).unwrap();
    path.announce_status(PathStatus::Backup).unwrap();

    wait_until(Duration::from_millis(200), || sent(backup) > backup_before).await;
    assert_eq!(
        sent(PathId::ZERO),
        primary_before,
        "confirmation escaped via the shared status queue"
    );
    assert_eq!(rig.server_stream_frames(backup), 0);
}

#[tokio::test]
async fn lost_backup_confirmation_can_retry_on_the_live_primary() {
    let relay = RouteOwner::Relay {
        association_id: 137,
        generation: 1,
    };
    let rig = LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;
    let (_, backup) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    let sent = || {
        rig.server_conn
            .path_stats(backup)
            .unwrap()
            .frame_tx
            .path_status_backup
    };
    let received = || {
        rig.client_conn
            .path_stats(PathId::ZERO)
            .unwrap()
            .frame_rx
            .path_status_backup
    };
    let sent_before = sent();
    let received_before = received();
    rig.router.set_gates(1, Gate::Open, Gate::Drop);
    rig.server_conn
        .path(backup)
        .unwrap()
        .announce_status(PathStatus::Backup)
        .unwrap();
    wait_until(Duration::from_millis(200), || sent() > sent_before).await;
    wait_until(Duration::from_millis(500), || received() > received_before).await;
    assert_eq!(rig.server_stream_frames(backup), 0);
    assert_eq!(
        rig.client_coord.snapshot().await.unwrap().active_primary,
        Some(PathId::ZERO)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_loss_switches_only_after_a_fresh_relay_reply_without_replacing_paths() {
    let relay = RouteOwner::Relay {
        association_id: 81,
        generation: 1,
    };
    let timings = fast_timings()
        .with_probe_interval(Duration::from_millis(200))
        .with_suspect_silence_timeout(Duration::from_millis(400));
    let mut rig = LiveH3MultipathRig::start(
        2,
        fast_config(4).with_timings(timings),
        RouteOwner::PunchedDirect,
        &[(1, relay)],
    )
    .await;
    let (_, standby) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    let before = rig.client_conn.path_ids();
    rig.router.cut_both(0);
    rig.router.set_gates(1, Gate::Open, Gate::Hold);
    let sent = rig.router.forwarded_counts(1).0;
    rig.client_coord.update_network(false, Some(1));
    assert_eq!(
        rig.client_coord.resume_network(1, None).await.unwrap(),
        NetworkResume::Superseded
    );
    rig.client_coord.update_network(true, None);
    let start = Instant::now();
    assert_eq!(
        rig.client_coord
            .resume_network(1, Some(vec!["192.0.2.40".parse().unwrap()]))
            .await
            .unwrap(),
        NetworkResume::Applied
    );
    wait_until(Duration::from_millis(300), || {
        rig.router.forwarded_counts(1).0 > sent
    })
    .await;
    assert_eq!(
        rig.client_coord.snapshot().await.unwrap().active_primary,
        Some(PathId::ZERO)
    );
    rig.router.release_held(1).await;
    wait_async_until(Duration::from_secs(2), || async {
        rig.client_coord.snapshot().await.unwrap().active_primary == Some(standby)
            && rig.server_coord.snapshot().await.unwrap().active_primary == Some(standby)
    })
    .await;
    let switched = start.elapsed();
    rig.read_next_revisions(1, Duration::from_secs(2)).await;
    eprintln!(
        "source-loss switch_us={} output_us={}",
        switched.as_micros(),
        start.elapsed().as_micros()
    );
    assert_eq!(rig.client_conn.path_ids(), before);
    assert!(
        switched < timings.suspect_silence_timeout,
        "waited for silence despite a lost source"
    );
}

#[tokio::test]
async fn a_punched_upgrade_rechecks_the_demoted_relay_before_the_next_idle_batch() {
    let relay = RouteOwner::Relay {
        association_id: 81,
        generation: 1,
    };
    let direct = RouteOwner::PunchedDirect;
    let config = fast_config(4).with_timings(
        fast_timings()
            .with_probe_interval(Duration::from_millis(750))
            .with_suspect_silence_timeout(Duration::from_millis(450)),
    );
    let rig = LiveH3MultipathRig::start(2, config, relay, &[(1, direct)]).await;
    let (route, punched) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(direct, rig.router.addr(1)))
        .await
        .unwrap();
    let observed = rig.client_coord.observed_paths();
    let sent = || {
        rig.client_conn
            .path_stats(PathId::ZERO)
            .unwrap()
            .frame_tx
            .path_challenge
    };
    let before = sent();
    // Hold the direct announcement until the old relay answers its
    // challenge. Its last Available status predates this promotion.
    rig.router.set_gates(1, Gate::Hold, Gate::Open);
    rig.router.set_gates(0, Gate::Open, Gate::Hold);
    rig.client_coord.promote_route(route).await.unwrap();
    wait_until(Duration::from_millis(200), || {
        sent() > before && rig.router.holds_reply(0)
    })
    .await;
    assert!(observed.borrow().validated_backups.is_empty());
    rig.router.release_held(0).await;
    wait_until(Duration::from_millis(300), || {
        observed.borrow().validated_backups == [(rig.initial_route_id, relay)]
    })
    .await;
    rig.router.release_held(1).await;
    wait_async_until(Duration::from_millis(300), || async {
        rig.server_coord.snapshot().await.unwrap().active_primary == Some(punched)
    })
    .await;
    assert_eq!(rig.client_coord.snapshot().await.unwrap().promotions, 1);
    let after = sent();
    sleep(fast_timings().probe_interval * 3).await;
    assert_eq!(sent(), after, "no extra checks before the next idle batch");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn network_change_preserves_the_surviving_source_and_cannot_revive_a_revoked_relay() {
    let relay = RouteOwner::Relay {
        association_id: 82,
        generation: 1,
    };
    let mut rig =
        LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::PunchedDirect, &[(1, relay)])
            .await;
    let (relay_route, standby) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    let observed = rig.client_coord.observed_paths();
    wait_until(Duration::from_secs(1), || {
        !observed.borrow().validated_backups.is_empty()
    })
    .await;
    rig.router.set_gates(1, Gate::Open, Gate::Hold);
    let previous = rig
        .client_conn
        .path_progress(PathId::ZERO)
        .unwrap()
        .on_path_responses;
    let before = rig.client_conn.path_ids();
    rig.client_coord.update_network(true, Some(1));
    assert_eq!(
        rig.client_coord
            .resume_network(1, Some(vec![rig.router.client_addr.ip()]))
            .await
            .unwrap(),
        NetworkResume::Applied
    );
    wait_until(Duration::from_secs(1), || {
        rig.client_conn
            .path_progress(PathId::ZERO)
            .unwrap()
            .on_path_responses
            > previous
            && !observed
                .borrow()
                .validated_backups
                .iter()
                .any(|(_, owner)| *owner == relay)
            && rig.router.holds_reply(1)
    })
    .await;
    assert!(
        rig.client_coord.promote_route(relay_route).await.is_err(),
        "an explicit choice also needs a post-roam answer"
    );
    // Neither path works during this gap. Revoke the relay while an old
    // challenge is in flight, then deliver the delayed reply after resume.
    rig.router.cut_both(0);
    rig.client_coord.update_network(false, Some(2));
    assert_eq!(
        rig.client_coord.resume_network(2, None).await.unwrap(),
        NetworkResume::Superseded
    );
    rig.client_coord
        .apply_policy_cut(PolicyCut::DisableRelay)
        .await
        .unwrap();
    rig.router.restore_both(0);
    rig.client_coord.update_network(true, None);
    rig.router.release_held(1).await;
    assert_eq!(
        rig.client_coord.resume_network(2, None).await.unwrap(),
        NetworkResume::Applied
    );
    rig.read_next_revisions(4, Duration::from_secs(1)).await;
    let after = rig.client_coord.snapshot().await.unwrap();
    assert_eq!(after.active_primary, Some(PathId::ZERO));
    assert_eq!(after.promotions, 0);
    for id in rig.client_conn.path_ids() {
        assert!(before.contains(&id));
        assert!(after.routes.iter().any(|r| r.path_id == id));
    }
    assert!(observed.borrow().validated_backups.is_empty());
    assert!(
        after
            .routes
            .iter()
            .all(|r| r.path_id != standby || !r.permitted)
    );
    // Terminal revocation fences even an already queued resume.
    rig.client_coord.update_network(false, Some(3));
    rig.client_coord
        .apply_policy_cut(PolicyCut::PeerRemoved)
        .await
        .unwrap();
    rig.client_coord.update_network(true, None);
    assert!(matches!(
        rig.client_coord.resume_network(3, None).await,
        Err(MultipathError::ConnectionFenced(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lan_only_handoff_forgets_old_proof_before_another_direct_route_returns() {
    direct_handoff(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn losing_wifi_uses_surviving_ethernet_without_an_offline_event() {
    direct_handoff(false).await;
}

async fn direct_handoff(gap: bool) {
    let mut rig = LiveH3MultipathRig::start(
        2,
        fast_config(4),
        RouteOwner::Direct,
        &[(1, RouteOwner::Direct)],
    )
    .await;
    let (_, ethernet) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(
            RouteOwner::Direct,
            rig.router.addr(1),
        ))
        .await
        .unwrap();
    let before = rig.client_conn.path_ids();
    let observed = rig.client_coord.observed_paths();
    wait_until(Duration::from_secs(1), || {
        !observed.borrow().validated_backups.is_empty()
    })
    .await;
    rig.router.cut_both(0);
    if gap {
        rig.client_coord.update_network(false, Some(1));
        wait_until(Duration::from_secs(1), || {
            observed.borrow().validated_backups.is_empty()
        })
        .await;
        // Coalesce Wi-Fi removal and a VPN route change while offline.
        rig.client_coord.update_network(false, Some(2));
        rig.client_coord.update_network(true, None);
        assert_eq!(
            rig.client_coord.resume_network(1, None).await.unwrap(),
            NetworkResume::Superseded
        );
    } else {
        rig.client_coord.update_network(true, Some(2));
    }
    let addresses = Some(vec!["192.168.1.40".parse().unwrap()]);
    assert_eq!(
        rig.client_coord.resume_network(2, addresses).await.unwrap(),
        NetworkResume::Applied
    );
    wait_async_until(Duration::from_secs(1), || async {
        rig.client_coord.snapshot().await.unwrap().active_primary == Some(ethernet)
            && rig.server_coord.snapshot().await.unwrap().active_primary == Some(ethernet)
    })
    .await;
    rig.read_next_revisions(2, Duration::from_secs(1)).await;
    assert_eq!(rig.client_conn.path_ids(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_roam_validation_cannot_open_a_replacement_during_a_gap() {
    let relay = RouteOwner::Relay {
        association_id: 85,
        generation: 1,
    };
    let rig = LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;
    rig.router.set_gates(1, Gate::Open, Gate::Hold);
    let (route, _) = rig
        .client_coord
        .open_replacement(
            RouteDescriptor::from_remote(relay, rig.router.addr(1)),
            true,
        )
        .await
        .unwrap();
    wait_until(Duration::from_secs(1), || rig.router.holds_reply(1)).await;
    rig.client_coord.update_network(false, Some(1));
    rig.router.release_held(1).await;
    assert!(
        rig.client_coord
            .wait_validated_both_ends(route)
            .await
            .is_err()
    );
    let snapshot = rig.client_coord.snapshot().await.unwrap();
    assert_eq!(snapshot.active_primary, Some(PathId::ZERO));
    assert_eq!(snapshot.promotions, 0);
    assert!(
        rig.client_coord
            .observed_paths()
            .borrow()
            .validated_backups
            .is_empty()
    );
}

#[tokio::test]
async fn a_new_route_waits_for_resume_and_cannot_outlive_its_network() {
    let relay = RouteOwner::Relay {
        association_id: 87,
        generation: 1,
    };
    let rig = LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;
    let original = rig.client_conn.path_ids();
    let route = RouteDescriptor::from_remote(relay, rig.router.addr(1));
    for generation in [1, 2] {
        rig.client_coord.update_network(true, Some(generation));
        let pending = rig.client_coord.open_replacement(route, true);
        tokio::pin!(pending);
        assert!(
            timeout(Duration::from_millis(30), &mut pending)
                .await
                .is_err()
        );
        assert_eq!(rig.client_conn.path_ids(), original);
        if generation == 1 {
            rig.client_coord.update_network(true, Some(2));
            assert!(
                timeout(Duration::from_millis(200), pending)
                    .await
                    .unwrap()
                    .is_err()
            );
            continue;
        }
        rig.client_coord.resume_network(2, None).await.unwrap();
        let (new_route, new_path) = timeout(Duration::from_millis(250), pending)
            .await
            .unwrap()
            .unwrap();
        rig.client_coord
            .wait_validated_both_ends(new_route)
            .await
            .unwrap();
        assert_eq!(
            rig.client_coord.snapshot().await.unwrap().active_primary,
            Some(new_path)
        );
    }
}

#[tokio::test]
async fn a_relay_demotion_cannot_send_the_server_back_to_an_unreachable_direct_path() {
    let relay = RouteOwner::Relay {
        association_id: 90,
        generation: 1,
    };
    let direct = RouteOwner::PunchedDirect;
    let rig = LiveH3MultipathRig::start(
        3,
        fast_config(5)
            .with_timings(fast_timings().with_suspect_silence_timeout(Duration::from_millis(500))),
        RouteOwner::Direct,
        &[(1, relay), (2, direct)],
    )
    .await;
    let (route, standby) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    rig.router.cut_both(0);
    rig.client_coord.promote_route(route).await.unwrap();
    wait_async_until(Duration::from_millis(300), || async {
        rig.server_coord.snapshot().await.unwrap().active_primary == Some(standby)
    })
    .await;
    let (upgrade, punched) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(direct, rig.router.addr(2)))
        .await
        .unwrap();
    // Backup(relay) arrives before Available(punch). The original
    // direct path could never deliver its own demotion.
    rig.router.set_gates(2, Gate::Hold, Gate::Open);
    rig.client_coord.promote_route(upgrade).await.unwrap();
    wait_async_until(Duration::from_millis(250), || async {
        let s = rig.server_coord.snapshot().await.unwrap();
        s.routes
            .iter()
            .any(|r| r.path_id == standby && r.remote_status == Some(PathStatus::Backup))
    })
    .await;
    let s = rig.server_coord.snapshot().await.unwrap();
    assert_eq!(s.active_primary, Some(standby));
    rig.router.release_held(2).await;
    wait_async_until(Duration::from_millis(300), || async {
        rig.server_coord.snapshot().await.unwrap().active_primary == Some(punched)
    })
    .await;
    assert_eq!(rig.server_coord.snapshot().await.unwrap().promotions, 2);
}

#[tokio::test]
async fn fresh_path_proof_does_not_renew_the_old_primary_choice() {
    let relay = RouteOwner::Relay {
        association_id: 91,
        generation: 1,
    };
    let rig = LiveH3MultipathRig::start(2, fast_config(4), relay, &[(1, RouteOwner::Direct)]).await;
    let (_, direct) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(
            RouteOwner::Direct,
            rig.router.addr(1),
        ))
        .await
        .unwrap();

    // Drive the client announcements independently. The relay's demotion
    // never arrives, though its socket still answers a fresh challenge.
    rig.client_coord.shutdown().await;
    let announce = |id, status| {
        rig.client_conn
            .path(id)
            .unwrap()
            .announce_status(status)
            .unwrap()
    };
    let bound = Duration::from_millis(300);
    announce(direct, PathStatus::Available);
    wait_async_until(bound, || async {
        rig.server_coord.snapshot().await.unwrap().active_primary == Some(direct)
    })
    .await;
    rig.server_conn.path(PathId::ZERO).unwrap().probe().unwrap();
    let observed = rig.server_coord.observed_paths();
    wait_until(bound, || {
        observed
            .borrow()
            .validated_backups
            .iter()
            .any(|(_, owner)| *owner == relay)
    })
    .await;

    // Backup(direct) can precede the next choice. A PATH_RESPONSE
    // establishes reachability but does not express a scheduling decision.
    announce(direct, PathStatus::Backup);
    wait_async_until(bound, || async {
        rig.server_coord
            .snapshot()
            .await
            .unwrap()
            .routes
            .iter()
            .any(|r| r.path_id == direct && r.remote_status == Some(PathStatus::Backup))
    })
    .await;
    assert_eq!(
        rig.server_coord.snapshot().await.unwrap().active_primary,
        Some(direct)
    );
    announce(PathId::ZERO, PathStatus::Available);
    wait_async_until(bound, || async {
        rig.server_coord.snapshot().await.unwrap().active_primary == Some(PathId::ZERO)
    })
    .await;
}

#[tokio::test]
async fn peer_removal_fences_a_route_waiting_for_network_resume() {
    let error = interrupted_open(PolicyCut::PeerRemoved).await;
    assert!(
        matches!(&error, MultipathError::ConnectionFenced(need) if !need.retry_fresh_connection_permitted),
        "expected terminal peer-removal outcome, got {error:?}"
    );
}

#[tokio::test]
async fn a_route_cut_precedes_a_superseding_network_report() {
    let error = interrupted_open(PolicyCut::RevokeRelayAssociation { association_id: 89 }).await;
    assert!(
        matches!(error, MultipathError::PolicyDenied(_)),
        "{error:?}"
    );
    let error = interrupted_open(PolicyCut::SupersedeRelayGeneration {
        association_id: 89,
        min_generation: 2,
    })
    .await;
    assert!(
        matches!(error, MultipathError::StaleRelayGeneration { .. }),
        "{error:?}"
    );
}

async fn interrupted_open(policy: PolicyCut) -> MultipathError {
    let relay = RouteOwner::Relay {
        association_id: 89,
        generation: 1,
    };
    let rig = LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;
    rig.client_coord.update_network(true, Some(1));
    let pending = rig
        .client_coord
        .open_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)));
    tokio::pin!(pending);
    assert!(
        timeout(Duration::from_millis(30), &mut pending)
            .await
            .is_err()
    );
    // Queue the cut first. Immediately pause and supersede the network
    // before the driver gets to publish its terminal status.
    let (cut, result) = tokio::join!(
        biased;
        rig.client_coord.apply_policy_cut(policy),
        async {
            rig.client_coord.update_network(false, Some(2));
            timeout(Duration::from_millis(250), pending).await.unwrap()
        },
    );
    cut.unwrap();
    result.unwrap_err()
}

#[tokio::test]
async fn suspect_relay_gets_a_fresh_challenge_after_direct_failover() {
    let relay = RouteOwner::Relay {
        association_id: 88,
        generation: 1,
    };
    let config =
        fast_config(4).with_timings(fast_timings().with_probe_interval(Duration::from_millis(750)));
    let rig = LiveH3MultipathRig::start_with_configs(
        2,
        config,
        fast_config(4)
            .with_timings(fast_timings().with_suspect_silence_timeout(Duration::from_millis(600))),
        relay,
        &[(1, RouteOwner::Direct)],
    )
    .await;
    let (_, standby) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(
            RouteOwner::Direct,
            rig.router.addr(1),
        ))
        .await
        .unwrap();
    rig.router.set_gates(0, Gate::Open, Gate::Hold);
    let challenges = || {
        rig.client_conn
            .path_stats(PathId::ZERO)
            .unwrap()
            .frame_tx
            .path_challenge
    };
    rig.client_coord
        .mark_path_doubtful(PathId::ZERO)
        .await
        .unwrap();
    wait_until(Duration::from_millis(100), || rig.router.holds_reply(0)).await;
    // End the old primary check without an answer. A retransmission
    // cannot stand in for a challenge issued after demotion.
    rig.client_conn
        .path(PathId::ZERO)
        .unwrap()
        .cancel_probe()
        .unwrap();
    let before = challenges();
    // The demoted relay can answer before the server learns which
    // direct path took over. Its previous status is now stale.
    rig.router.set_gates(1, Gate::Hold, Gate::Open);
    wait_async_until(Duration::from_millis(400), || async {
        rig.client_coord.snapshot().await.unwrap().active_primary == Some(standby)
    })
    .await;
    let observed = rig.client_coord.observed_paths();
    assert!(observed.borrow().validated_backups.is_empty());
    wait_until(Duration::from_millis(70), || challenges() > before).await;
    rig.router.release_held(0).await;
    wait_until(Duration::from_millis(250), || {
        observed.borrow().validated_backups == [(rig.initial_route_id, relay)]
    })
    .await;
    rig.router.release_held(1).await;
    wait_async_until(Duration::from_millis(300), || async {
        rig.server_coord.snapshot().await.unwrap().active_primary == Some(standby)
    })
    .await;
    assert_eq!(rig.client_coord.snapshot().await.unwrap().promotions, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_peer_status_does_not_prove_a_standby_after_roaming() {
    let relay = RouteOwner::Relay {
        association_id: 86,
        generation: 1,
    };
    let rig = LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;
    let (_, standby) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    // Hold the new challenge. A status frame can travel on the other path.
    rig.router.set_gates(1, Gate::Hold, Gate::Open);
    rig.client_coord.update_network(true, Some(1));
    assert_eq!(
        rig.client_coord.resume_network(1, None).await.unwrap(),
        NetworkResume::Applied
    );
    rig.server_conn
        .path(standby)
        .unwrap()
        .announce_status(PathStatus::Available)
        .unwrap();
    rig.server_conn
        .path(PathId::ZERO)
        .unwrap()
        .announce_status(PathStatus::Backup)
        .unwrap();
    wait_async_until(Duration::from_secs(1), || async {
        let snapshot = rig.client_coord.snapshot().await.unwrap();
        snapshot.routes.iter().all(|r| {
            r.remote_status
                == Some(if r.path_id == standby {
                    PathStatus::Available
                } else {
                    PathStatus::Backup
                })
        })
    })
    .await;
    assert_eq!(
        rig.client_coord.snapshot().await.unwrap().active_primary,
        Some(PathId::ZERO)
    );
    rig.router.release_held(1).await;
    wait_async_until(Duration::from_secs(1), || async {
        rig.client_coord.snapshot().await.unwrap().active_primary == Some(standby)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_during_a_gap_requires_fresh_proof_before_promoting_the_survivor() {
    let relay = RouteOwner::Relay {
        association_id: 84,
        generation: 1,
    };
    let mut rig =
        LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::PunchedDirect, &[(1, relay)])
            .await;
    let (_, standby) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    rig.router.cut_both(0);
    rig.router.set_gates(1, Gate::Open, Gate::Hold);
    rig.client_coord.update_network(false, Some(1));
    let outcome = rig
        .client_coord
        .apply_policy_cut(PolicyCut::DisableDirect)
        .await
        .unwrap();
    assert_eq!(outcome.active_primary, None);
    assert!(outcome.fresh_recovery.is_none());
    rig.client_coord.update_network(true, None);
    assert_eq!(
        rig.client_coord.resume_network(1, None).await.unwrap(),
        NetworkResume::Applied
    );
    assert_eq!(
        rig.client_coord.snapshot().await.unwrap().active_primary,
        None
    );
    rig.router.release_held(1).await;
    wait_async_until(Duration::from_secs(1), || async {
        rig.client_coord.snapshot().await.unwrap().active_primary == Some(standby)
    })
    .await;
    rig.read_next_revisions(1, Duration::from_secs(1)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changing_network_cancels_a_switch_back_before_a_delayed_proof_arrives() {
    let relay = RouteOwner::Relay {
        association_id: 83,
        generation: 1,
    };
    let rig = LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;
    let (route, standby) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    rig.client_coord.promote_route(route).await.unwrap();
    rig.router.set_gates(0, Gate::Open, Gate::Hold);
    let handle = rig.client_coord.clone();
    let original = rig.initial_route_id;
    let pending = tokio::spawn(async move { handle.revalidate_and_switch_back(original).await });
    wait_until(Duration::from_secs(1), || {
        rig.router.holds_reply(0)
            && rig
                .client_conn
                .path_progress(PathId::ZERO)
                .unwrap()
                .is_probing
    })
    .await;
    rig.client_coord.update_network(false, Some(1));
    assert!(
        matches!(pending.await.unwrap(), Err(MultipathError::ValidationFailed { reason, .. }) if reason.contains("network changed"))
    );
    assert!(
        !rig.client_conn
            .path_progress(PathId::ZERO)
            .unwrap()
            .is_probing
    );
    rig.router.release_held(0).await;
    rig.client_coord.update_network(true, None);
    assert_eq!(
        rig.client_coord.resume_network(1, None).await.unwrap(),
        NetworkResume::Applied
    );
    wait_until(Duration::from_secs(1), || {
        !rig.client_coord
            .observed_paths()
            .borrow()
            .validated_backups
            .is_empty()
    })
    .await;
    assert_eq!(
        rig.client_coord.snapshot().await.unwrap().active_primary,
        Some(standby)
    );
}

/// Acceptance checks 1 & 3:
/// - Compare three occupied slots (primary + standby + validation in progress) against
///   a fourth reserved spare path ID + matching peer connection ID.
/// - With 3 slots, losing all three fails with `MaxPathIdReached` and produces an
///   explicit `FreshRecoveryNeed` (and stops the old producer).
/// - With 4 slots (default), the 4th spare opens, validates at both ends, coordinates
///   both schedulers, retires dead routes, replenishes credit, and retains the exact
///   same QUIC connection and sequenced HTTP/3 stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_occupied_slots_vs_fourth_spare_and_sequenced_http3_continuity() {
    timeout(TEST_TIMEOUT, async {
        // --- Part A: 3-slot pressure (zero spare beyond primary, standby, validation) ---
        let relay_gen1 = RouteOwner::Relay {
            association_id: 10,
            generation: 1,
        };
        let relay_gen2 = RouteOwner::Relay {
            association_id: 10,
            generation: 2,
        };
        let pressure = LiveH3MultipathRig::start(
            4,
            fast_config_no_spare(3),
            RouteOwner::Direct,
            &[
                (1, relay_gen1),
                (2, RouteOwner::PunchedDirect),
                (3, relay_gen2),
            ],
        )
        .await;

        // Slot 1: primary (PathId 0).
        // Slot 2: validated standby (PathId 1).
        let (_standby_route, standby_path) = pressure
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(
                relay_gen1,
                pressure.router.addr(1),
            ))
            .await
            .expect("standby path must validate at both ends");
        assert_eq!(standby_path, pid(1));

        // Slot 3: validation in progress (PathId 2) on a blackholed route.
        pressure.router.cut_both(2);
        let (_val_route, val_path) = pressure
            .client_coord
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::PunchedDirect,
                pressure.router.addr(2),
            ))
            .await
            .expect("3rd slot must allocate pid(2)");
        assert_eq!(val_path, pid(2));

        let cap_3 = pressure.client_conn.multipath_capacity().unwrap();
        assert_eq!(cap_3.open_paths, 3);
        assert_eq!(cap_3.remaining_path_ids, 0);
        assert_eq!(cap_3.usable_replacement_paths, 0);
        assert!(!cap_3.next_path_has_remote_cid);

        // Lose all 3 routes together.
        pressure.router.cut_both(0);
        pressure.router.cut_both(1);
        pressure
            .client_coord
            .mark_path_doubtful(PathId::ZERO)
            .await
            .unwrap();
        pressure
            .client_coord
            .mark_path_doubtful(pid(1))
            .await
            .unwrap();

        // Attempting to open a 4th replacement hits MaxPathIdReached and fences the
        // connection with an explicit FreshRecoveryNeed.
        let open_err = pressure
            .client_coord
            .open_replacement(
                RouteDescriptor::from_remote(relay_gen2, pressure.router.addr(3)),
                true,
            )
            .await
            .expect_err("3-slot connection must fail 4th open when all 3 slots are occupied");
        match open_err {
            MultipathError::ConnectionFenced(need) => {
                assert_eq!(need.connection_stable_id, pressure.client_conn.stable_id());
                assert!(need.retry_fresh_connection_permitted);
                assert_eq!(
                    need.reason,
                    FreshRecoveryReason::AllRoutesLostNoCredit {
                        last_open_error: Some(PathError::MaxPathIdReached),
                    }
                );
            }
            other => panic!("expected ConnectionFenced(AllRoutesLostNoCredit), got {other:?}"),
        }
        assert!(
            pressure
                .client_coord
                .snapshot()
                .await
                .unwrap()
                .fresh_recovery
                .is_some()
        );
        drop(pressure);

        // --- Part B: 4-slot default (reserves usable 4th path ID + peer CID) ---
        let mut spare = LiveH3MultipathRig::start(
            5,
            fast_config(4),
            RouteOwner::Direct,
            &[
                (1, relay_gen1),
                (2, RouteOwner::PunchedDirect),
                (3, relay_gen2),
                (4, RouteOwner::Direct),
            ],
        )
        .await;

        let (_standby_route, standby_path) = spare
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(
                relay_gen1,
                spare.router.addr(1),
            ))
            .await
            .expect("standby must validate at both ends");
        assert_eq!(standby_path, pid(1));

        spare.router.cut_both(2);
        let (val_route, val_path) = spare
            .client_coord
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::PunchedDirect,
                spare.router.addr(2),
            ))
            .await
            .expect("3rd slot must allocate pid(2)");
        assert_eq!(val_path, pid(2));

        // Verify a 4th usable path ID AND matching peer CID are reserved!
        let cap_4 = spare.client_conn.multipath_capacity().unwrap();
        assert_eq!(cap_4.open_paths, 3);
        assert_eq!(cap_4.remaining_path_ids, 1);
        assert_eq!(cap_4.usable_replacement_paths, 1);
        assert!(cap_4.next_path_has_remote_cid);
        assert_eq!(cap_4.next_open_path_id, pid(3));

        // Lose all 3 occupied routes together.
        spare.router.cut_both(0);
        spare.router.cut_both(1);
        spare
            .client_coord
            .mark_path_doubtful(PathId::ZERO)
            .await
            .unwrap();
        spare.client_coord.mark_path_doubtful(pid(1)).await.unwrap();

        // Open the 4th spare replacement route (`relay_gen2` on slot 3) with promotion.
        let (spare_route, spare_path) = spare
            .client_coord
            .open_replacement(
                RouteDescriptor::from_remote(relay_gen2, spare.router.addr(3)),
                true,
            )
            .await
            .expect("4th spare path must open using reserved path ID and peer CID");
        assert_eq!(spare_path, pid(3));
        assert_eq!(
            spare
                .client_coord
                .wait_validated_both_ends(spare_route)
                .await
                .expect("4th spare must validate at both ends"),
            pid(3)
        );

        let before_stream_frames = spare.server_stream_frames(pid(3));
        spare.read_next_revisions(5, Duration::from_secs(3)).await;
        assert!(
            spare.server_stream_frames(pid(3)) > before_stream_frames,
            "server must carry sequenced HTTP/3 STREAM frames on promoted 4th spare path"
        );
        assert_eq!(
            spare.client_coord.snapshot().await.unwrap().active_primary,
            Some(pid(3))
        );
        assert_eq!(
            spare.server_coord.snapshot().await.unwrap().active_primary,
            Some(pid(3))
        );

        // Retire dead routes (including unreached validation Path 2) and verify credit
        // replenishes BOTH path IDs and peer CIDs while Path 3 carries traffic!
        let _ = spare.client_coord.cancel_validation(val_route).await;
        let _ = spare
            .client_coord
            .retire_dead_route(spare.initial_route_id, RetireReason::DeadRoute)
            .await;
        let _ = spare.client_coord.reclaim_dead_routes().await;

        wait_until(Duration::from_secs(3), || {
            spare.client_conn.multipath_capacity().is_some_and(|c| {
                c.effective_max_path_id > pid(3)
                    && c.usable_replacement_paths >= 1
                    && c.next_path_has_remote_cid
            })
        })
        .await;

        spare.read_next_revisions(3, Duration::from_secs(2)).await;
    })
    .await
    .expect("test timed out");
}

/// Acceptance checks 1 & 2:
/// - Never abandon a validated permitted survivor to free path IDs.
/// - Retiring a dead/unreached validation path replenishes path IDs and peer CIDs.
/// - Repeated route retirements across 6+ rotations exceed initial `max_path_id` without
///   reusing retired path IDs while keeping sequenced HTTP/3 reads intact.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retire_dead_routes_replenishes_credit_and_never_abandons_validated_survivor() {
    timeout(TEST_TIMEOUT, async {
        // Part A: 3-slot connection refuses to sacrifice healthy validated standby Path 1,
        // and recovers credit once dead/unreached validation Path 2 is cancelled/retired.
        let mut rig = LiveH3MultipathRig::start(
            5,
            fast_config_no_spare(3),
            RouteOwner::Direct,
            &[
                (1, RouteOwner::PunchedDirect),
                (2, RouteOwner::Direct),
                (3, RouteOwner::Direct),
                (4, RouteOwner::Direct),
            ],
        )
        .await;

        let (standby_route, standby_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(
                RouteOwner::PunchedDirect,
                rig.router.addr(1),
            ))
            .await
            .unwrap();
        assert_eq!(standby_path, pid(1));

        // Refuse explicit attempt to retire healthy validated survivor!
        let refuse = rig
            .client_coord
            .retire_dead_route(standby_route, RetireReason::DeadRoute)
            .await
            .expect_err("must refuse to abandon validated permitted survivor");
        assert_eq!(
            refuse,
            MultipathError::RefusedToAbandonSurvivor { path_id: pid(1) }
        );

        // Occupy 3rd slot with an unreached validation path (packets never reach server).
        rig.router.cut_both(2);
        let (dead_val_route, dead_val_path) = rig
            .client_coord
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::Direct,
                rig.router.addr(2),
            ))
            .await
            .unwrap();
        assert_eq!(dead_val_path, pid(2));

        // Attempt 4th open while Path 0 & Path 1 are healthy survivors: must fail with
        // NoReplacementCredit WITHOUT sacrificing Path 0 or Path 1!
        let credit_err = rig
            .client_coord
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::Direct,
                rig.router.addr(3),
            ))
            .await
            .expect_err("4th open must fail when all 3 slots are occupied");
        assert!(matches!(
            credit_err,
            MultipathError::NoReplacementCredit {
                error: PathError::MaxPathIdReached,
                ..
            }
        ));

        let snap = rig.client_coord.snapshot().await.unwrap();
        assert!(
            snap.routes
                .iter()
                .any(|r| r.path_id == PathId::ZERO && r.is_validated_permitted_survivor())
        );
        assert!(
            snap.routes
                .iter()
                .any(|r| r.path_id == pid(1) && r.is_validated_permitted_survivor())
        );

        // Cancel & retire dead unreached Path 2 -> server receives PATH_ABANDON for an
        // unopened path ID, echoes PATH_ABANDON, advances MAX_PATH_ID, and issues new CIDs!
        rig.client_coord
            .cancel_validation(dead_val_route)
            .await
            .unwrap();
        wait_until(Duration::from_secs(3), || {
            rig.client_conn.multipath_capacity().is_some_and(|c| {
                c.effective_max_path_id >= pid(3)
                    && c.usable_replacement_paths >= 1
                    && c.next_path_has_remote_cid
            })
        })
        .await;

        // Now opening slot 3 succeeds with pid(3) (retired pid(2) is never reused)!
        let (_route3, path3) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(
                RouteOwner::Direct,
                rig.router.addr(3),
            ))
            .await
            .unwrap();
        assert_eq!(path3, pid(3));
        rig.read_next_revisions(3, Duration::from_secs(2)).await;
        drop(rig);

        // Part B: 6 consecutive retire-and-replenish rotations on a 4-slot connection
        // (PathIds 1..=6, strictly monotonic, exceeding initial_max_path_id = 3).
        let mut rot = LiveH3MultipathRig::start(
            7,
            fast_config(4),
            RouteOwner::Direct,
            &(1..7).map(|i| (i, RouteOwner::Direct)).collect::<Vec<_>>(),
        )
        .await;

        let mut current_route = rot.initial_route_id;
        let mut current_path = PathId::ZERO;
        let mut seen_ids = vec![PathId::ZERO];

        for slot in 1..=6usize {
            let (next_route, next_path) = rot
                .client_coord
                .open_replacement(
                    RouteDescriptor::from_remote(RouteOwner::Direct, rot.router.addr(slot)),
                    true,
                )
                .await
                .unwrap_or_else(|e| panic!("rotation slot {slot} failed to open: {e}"));
            assert_eq!(
                rot.client_coord
                    .wait_validated_both_ends(next_route)
                    .await
                    .unwrap(),
                next_path
            );
            assert!(
                next_path > current_path && !seen_ids.contains(&next_path),
                "path IDs must strictly increase and never reuse retired IDs"
            );
            seen_ids.push(next_path);

            // Kill previous route and retire it to replenish credit while new route works.
            rot.router.cut_both(slot - 1);
            // Wait briefly or mark doubtful so previous route is no longer healthy survivor.
            rot.client_coord
                .mark_path_doubtful(current_path)
                .await
                .unwrap();
            wait_async_until(Duration::from_secs(2), || {
                let coord = rot.client_coord.clone();
                async move {
                    coord.snapshot().await.unwrap().routes.iter().any(|r| {
                        r.path_id == current_path && !r.is_validated_permitted_survivor()
                            || r.role == PathRole::Suspect
                    })
                }
            })
            .await;
            rot.client_coord
                .retire_dead_route(current_route, RetireReason::DeadRoute)
                .await
                .unwrap();

            let expected_min_max = pid(next_path.as_u32() + 1);
            wait_until(Duration::from_secs(3), || {
                rot.client_conn.multipath_capacity().is_some_and(|c| {
                    c.effective_max_path_id >= expected_min_max
                        && c.usable_replacement_paths >= 1
                        && c.next_path_has_remote_cid
                })
            })
            .await;

            let frames_before = rot.server_stream_frames(next_path);
            rot.read_next_revisions(2, Duration::from_secs(2)).await;
            assert!(rot.server_stream_frames(next_path) > frames_before);

            current_route = next_route;
            current_path = next_path;
        }
        assert_eq!(seen_ids.len(), 7);
        assert!(seen_ids.last().unwrap().as_u32() >= 6);
    })
    .await
    .expect("test timed out");
}

/// Acceptance checks 2 & 3:
/// - Server refuses to open paths (client-only opening).
/// - Quiet agent (zero application output) on a healthy path causes zero false failover.
/// - Silent downlink-only failure, silent uplink-only failure, and full silent blackout
///   each coordinate BOTH schedulers onto the validated standby and retain the exact
///   same connection and sequenced HTTP/3 stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silent_one_way_and_two_way_failure_coordinates_both_schedulers_independently_of_agent_output()
 {
    timeout(TEST_TIMEOUT, async {
        let relay = RouteOwner::Relay {
            association_id: 21,
            generation: 1,
        };
        let mut rig =
            LiveH3MultipathRig::start(3, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;

        // Server MUST never open paths.
        assert_eq!(
            rig.server_coord.open_path(RouteDescriptor::from_remote(
                RouteOwner::Direct,
                rig.router.addr(2),
            )),
            Err(MultipathError::ServerCannotOpenPath)
        );
        assert_eq!(
            rig.server_conn
                .open_path(rig.router.addr(2), PathStatus::Backup)
                .await
                .unwrap_err(),
            PathError::ServerSideNotAllowed
        );

        let (_standby_route, standby_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
            .await
            .unwrap();
        assert_eq!(standby_path, pid(1));

        // Standby must stay in Backup on both sides and carry ZERO stream frames while
        // primary Path 0 is healthy.
        assert_eq!(rig.server_stream_frames(pid(1)), 0);
        assert_eq!(rig.client_stream_frames(pid(1)), 0);

        // --- Quiet agent (zero HTTP/3 output) on healthy Path 0 must NOT trigger failover ---
        rig.service.set_emit_enabled(false);
        sleep(Duration::from_millis(320)).await; // > 2.5x suspect_silence_timeout (120 ms)
        assert_eq!(
            rig.client_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );
        assert_eq!(
            rig.server_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );
        rig.service.set_emit_enabled(true);
        rig.read_next_revisions(2, Duration::from_secs(2)).await;

        // --- Scenario 1: Silent DOWNLINK-only failure (server -> client dropped on Path 0) ---
        rig.router.set_gates(0, Gate::Open, Gate::Drop);
        wait_async_until(Duration::from_secs(3), || {
            let cc = rig.client_coord.clone();
            let sc = rig.server_coord.clone();
            async move {
                cc.snapshot().await.unwrap().active_primary == Some(pid(1))
                    && sc.snapshot().await.unwrap().active_primary == Some(pid(1))
            }
        })
        .await;
        let frames_before = rig.server_stream_frames(pid(1));
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
        assert!(rig.server_stream_frames(pid(1)) > frames_before);

        // Restore Path 0 and switch back cleanly.
        rig.router.restore_both(0);
        assert_eq!(
            rig.client_coord
                .revalidate_and_switch_back(rig.initial_route_id)
                .await
                .unwrap(),
            PathId::ZERO
        );
        wait_async_until(Duration::from_secs(2), || {
            let sc = rig.server_coord.clone();
            async move { sc.snapshot().await.unwrap().active_primary == Some(PathId::ZERO) }
        })
        .await;
        rig.read_next_revisions(3, Duration::from_secs(2)).await;

        // --- Scenario 2: Silent UPLINK-only failure (client -> server dropped on Path 0) ---
        rig.router.set_gates(0, Gate::Drop, Gate::Open);
        wait_async_until(Duration::from_secs(3), || {
            let cc = rig.client_coord.clone();
            let sc = rig.server_coord.clone();
            async move {
                cc.snapshot().await.unwrap().active_primary == Some(pid(1))
                    && sc.snapshot().await.unwrap().active_primary == Some(pid(1))
            }
        })
        .await;
        let frames_before = rig.server_stream_frames(pid(1));
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
        assert!(rig.server_stream_frames(pid(1)) > frames_before);

        // Restore Path 0 and switch back cleanly.
        rig.router.restore_both(0);
        assert_eq!(
            rig.client_coord
                .revalidate_and_switch_back(rig.initial_route_id)
                .await
                .unwrap(),
            PathId::ZERO
        );
        wait_async_until(Duration::from_secs(2), || {
            let sc = rig.server_coord.clone();
            async move { sc.snapshot().await.unwrap().active_primary == Some(PathId::ZERO) }
        })
        .await;
        rig.read_next_revisions(3, Duration::from_secs(2)).await;

        // --- Scenario 3: Full two-way silent blackout on Path 0 ---
        rig.router.cut_both(0);
        wait_async_until(Duration::from_secs(3), || {
            let cc = rig.client_coord.clone();
            let sc = rig.server_coord.clone();
            async move {
                cc.snapshot().await.unwrap().active_primary == Some(pid(1))
                    && sc.snapshot().await.unwrap().active_primary == Some(pid(1))
            }
        })
        .await;
        let frames_before = rig.server_stream_frames(pid(1));
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
        assert!(rig.server_stream_frames(pid(1)) > frames_before);
    })
    .await
    .expect("test timed out");
}

/// Acceptance checks 2 & 3:
/// - Switching back requires fresh on-path bidirectional revalidation (`PATH_CHALLENGE` /
///   `PATH_RESPONSE`) and refuses to switch back while still broken (even one-way).
/// - Opening a brand new 4-tuple validates at both ends, promotes both schedulers,
///   and moves sequenced HTTP/3 reads cleanly onto the new tuple.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switch_back_requires_on_path_revalidation_and_new_tuple_handoff() {
    timeout(TEST_TIMEOUT, async {
        let relay = RouteOwner::Relay {
            association_id: 30,
            generation: 1,
        };
        let mut rig = LiveH3MultipathRig::start(
            3,
            fast_config(4),
            RouteOwner::Direct,
            &[(1, relay), (2, RouteOwner::PunchedDirect)],
        )
        .await;

        let (standby_route, _) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
            .await
            .unwrap();
        rig.client_coord.promote_route(standby_route).await.unwrap();
        wait_async_until(Duration::from_secs(2), || {
            let sc = rig.server_coord.clone();
            async move { sc.snapshot().await.unwrap().active_primary == Some(pid(1)) }
        })
        .await;

        // Break Path 0 in DOWNLINK ONLY: switching back MUST fail because on-path
        // PATH_RESPONSE cannot return on Path 0!
        rig.router.set_gates(0, Gate::Open, Gate::Drop);
        let err = rig
            .client_coord
            .revalidate_and_switch_back(rig.initial_route_id)
            .await
            .expect_err("must refuse switch-back when downlink is still broken");
        assert!(matches!(err, MultipathError::ValidationFailed { .. }));
        assert_eq!(
            rig.client_coord.snapshot().await.unwrap().active_primary,
            Some(pid(1))
        );
        rig.read_next_revisions(3, Duration::from_secs(2)).await;

        // Restore Path 0 in both directions -> switch-back succeeds on both schedulers!
        rig.router.restore_both(0);
        assert_eq!(
            rig.client_coord
                .revalidate_and_switch_back(rig.initial_route_id)
                .await
                .unwrap(),
            PathId::ZERO
        );
        wait_async_until(Duration::from_secs(2), || {
            let sc = rig.server_coord.clone();
            async move { sc.snapshot().await.unwrap().active_primary == Some(PathId::ZERO) }
        })
        .await;
        let frames_before = rig.server_stream_frames(PathId::ZERO);
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
        assert!(rig.server_stream_frames(PathId::ZERO) > frames_before);

        // Now move to a completely new synthetic 4-tuple (slot 2, PunchedDirect).
        let (new_tuple_route, new_tuple_path) = rig
            .client_coord
            .open_replacement(
                RouteDescriptor::from_remote(RouteOwner::PunchedDirect, rig.router.addr(2)),
                true,
            )
            .await
            .unwrap();
        assert_eq!(new_tuple_path, pid(2));
        assert_eq!(
            rig.client_coord
                .wait_validated_both_ends(new_tuple_route)
                .await
                .unwrap(),
            pid(2)
        );
        wait_async_until(Duration::from_secs(2), || {
            let sc = rig.server_coord.clone();
            async move { sc.snapshot().await.unwrap().active_primary == Some(pid(2)) }
        })
        .await;

        let frames_before = rig.server_stream_frames(pid(2));
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
        assert!(rig.server_stream_frames(pid(2)) > frames_before);
        let (c2s, s2c) = rig.router.forwarded_counts(2);
        assert!(
            c2s > 0 && s2c > 0,
            "new tuple must carry bidirectional traffic"
        );
    })
    .await
    .expect("test timed out");
}

/// Acceptance check 2:
/// - A candidate validated only on the client (server has not received client's
///   PATH_RESPONSE) MUST NOT be promoted over a working primary.
/// - A cancelled or timed-out candidate whose delayed validation packets arrive later
///   MUST ignore the late validation, never promote it, and replenish credit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_ends_validation_gate_and_late_validation_rejection() {
    timeout(TEST_TIMEOUT, async {
        let mut rig = LiveH3MultipathRig::start(
            4,
            fast_config(4),
            RouteOwner::Direct,
            &[
                (1, RouteOwner::PunchedDirect),
                (2, RouteOwner::Direct),
                (3, RouteOwner::Direct),
            ],
        )
        .await;

        // --- Part A: Half-validated path (client validates, server never receives PATH_RESPONSE) ---
        // Allow exactly 1 client->server packet (PATH_CHALLENGE) through, then hold all
        // subsequent client->server packets (blocking client's PATH_RESPONSE to server).
        rig.router
            .set_gates(1, Gate::AllowCountThenHold { remaining: 1 }, Gate::Open);
        let (half_route, half_path) = rig
            .client_coord
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::PunchedDirect,
                rig.router.addr(1),
            ))
            .await
            .unwrap();
        assert_eq!(half_path, pid(1));

        // Client receives server's PATH_RESPONSE -> local_validated becomes true,
        // while remote_validated stays false!
        wait_async_until(Duration::from_secs(2), || {
            let cc = rig.client_coord.clone();
            async move {
                cc.snapshot()
                    .await
                    .unwrap()
                    .routes
                    .iter()
                    .any(|r| r.path_id == pid(1) && r.local_validated)
            }
        })
        .await;
        let snap = rig.client_coord.snapshot().await.unwrap();
        let entry = snap.routes.iter().find(|r| r.path_id == pid(1)).unwrap();
        assert!(entry.local_validated);
        assert!(!entry.remote_validated);

        // Promoting a path that is only locally validated MUST be rejected!
        let promote_err = rig
            .client_coord
            .promote_route(half_route)
            .await
            .expect_err("must refuse promotion before both endpoints validate");
        assert!(matches!(
            promote_err,
            MultipathError::ValidationFailed { .. }
        ));
        assert_eq!(
            rig.client_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );

        // --- Part B: Cancel validation, THEN release delayed packets (late validation!) ---
        let mut events = rig.client_coord.subscribe_events();
        rig.client_coord
            .cancel_validation(half_route)
            .await
            .unwrap();
        rig.router.release_held(1).await;

        // Path 0 must remain primary; cancelled Path 1 must NOT be promoted even after
        // releasing the delayed packets, and credit must replenish.
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
        assert_eq!(
            rig.client_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );
        assert_eq!(
            rig.server_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );

        // --- Part C: Hold BOTH directions until validation_timeout expires, then release ---
        rig.router.set_gates(2, Gate::Hold, Gate::Hold);
        let (expiring_route, expiring_path) = rig
            .client_coord
            .open_replacement(
                RouteDescriptor::from_remote(RouteOwner::Direct, rig.router.addr(2)),
                true,
            )
            .await
            .unwrap();
        assert_eq!(expiring_path, pid(2));

        let wait_err = rig
            .client_coord
            .wait_validated_both_ends(expiring_route)
            .await
            .expect_err("held validation must time out");
        assert!(matches!(wait_err, MultipathError::ValidationFailed { .. }));

        // Release held packets AFTER expiry: late arrival must never promote Path 2!
        rig.router.release_held(2).await;
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
        assert_eq!(
            rig.client_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );
        assert_eq!(
            rig.server_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );

        // Drain any events to verify Path 2 was never promoted.
        while let Ok(evt) = events.try_recv() {
            if let MultipathEvent::PathPromoted { to, .. } = evt {
                assert_ne!(to, pid(1), "cancelled path 1 must never be promoted");
                assert_ne!(to, pid(2), "expired path 2 must never be promoted");
            }
        }
    })
    .await
    .expect("test timed out");
}

/// Acceptance checks 2 & 3:
/// - Preserve route ownership and distinct relay generations (superseding older generations
///   and rejecting stale generations on both client and server).
/// - Policy cuts (`DisableDirect`, `DisableRelay`, `RevokeRelayAssociation`) revoke
///   disabled paths immediately while keeping independently permitted validated survivors
///   carrying the same QUIC connection and sequenced HTTP/3 stream.
/// - Revoking the last surviving route, `PeerRemoved`, and `ServingShutdown` end the
///   connection immediately and emit explicit `FreshRecoveryNeed` outcomes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn route_ownership_distinct_relay_generations_and_policy_cuts() {
    timeout(TEST_TIMEOUT, async {
        let relay_g1 = RouteOwner::Relay {
            association_id: 77,
            generation: 1,
        };
        let relay_g2 = RouteOwner::Relay {
            association_id: 77,
            generation: 2,
        };
        let mut rig = LiveH3MultipathRig::start(
            4,
            fast_config(4),
            RouteOwner::Direct,
            &[(1, relay_g1), (2, relay_g2), (3, relay_g1)],
        )
        .await;

        // Open validated Relay generation 1 standby.
        let (_g1_route, g1_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay_g1, rig.router.addr(1)))
            .await
            .unwrap();
        assert_eq!(g1_path, pid(1));

        // Open validated Relay generation 2 standby -> supersedes generation 1!
        let (_g2_route, g2_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay_g2, rig.router.addr(2)))
            .await
            .unwrap();
        assert_eq!(g2_path, pid(2));

        // Stale generation 1 MUST now be rejected immediately by the client coordinator!
        let stale_err = rig
            .client_coord
            .open_standby(RouteDescriptor::from_remote(relay_g1, rig.router.addr(3)))
            .await
            .expect_err("stale relay generation 1 must be rejected");
        assert_eq!(
            stale_err,
            MultipathError::StaleRelayGeneration {
                association_id: 77,
                offered: 1,
                minimum: 2,
            }
        );

        // Policy cut 1: DisableDirect while permitted Relay gen 2 survives -> Direct Path 0
        // is immediately revoked and closed, BOTH schedulers move to Relay gen 2, and
        // sequenced HTTP/3 reads retain the exact same connection & stream!
        let server_outcome = rig
            .server_coord
            .apply_policy_cut(PolicyCut::DisableDirect)
            .await
            .unwrap();
        assert!(server_outcome.revoked_paths.contains(&PathId::ZERO));
        assert!(server_outcome.fresh_recovery.is_none());

        let client_outcome = rig
            .client_coord
            .apply_policy_cut(PolicyCut::DisableDirect)
            .await
            .unwrap();
        let client_snap = rig.client_coord.snapshot().await.unwrap();
        assert!(
            client_outcome.revoked_paths.contains(&PathId::ZERO)
                || client_snap.routes.iter().any(|r| {
                    r.path_id == PathId::ZERO
                        && matches!(r.role, PathRole::Retiring | PathRole::Retired)
                }),
            "Path 0 must be revoked locally or already retiring from server's PATH_ABANDON"
        );
        assert_eq!(client_outcome.active_primary, Some(pid(2)));
        assert!(client_outcome.fresh_recovery.is_none());

        let frames_before = rig.server_stream_frames(pid(2));
        rig.read_next_revisions(5, Duration::from_secs(2)).await;
        assert!(rig.server_stream_frames(pid(2)) > frames_before);

        // Opening a Direct path while Direct is disabled MUST be denied!
        let denied = rig
            .client_coord
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::Direct,
                rig.router.addr(0),
            ))
            .await
            .expect_err("disabled Direct class must be denied");
        assert_eq!(denied, MultipathError::PolicyDenied(RouteOwner::Direct));

        // Policy cut 2: Revoke the ONLY surviving relay association -> zero permitted
        // survivors remain -> connection fenced with explicit FreshRecoveryNeed!
        let final_cut = rig
            .client_coord
            .apply_policy_cut(PolicyCut::RevokeRelayAssociation { association_id: 77 })
            .await
            .unwrap();
        let need = final_cut
            .fresh_recovery
            .expect("revoking last surviving route must require fresh recovery");
        assert_eq!(need.reason, FreshRecoveryReason::AllRoutesPolicyRevoked);
        assert!(need.retry_fresh_connection_permitted);
        assert!(
            rig.service.wait_producer_exit(Duration::from_secs(2)).await,
            "old server producer must exit promptly once connection is fenced"
        );
        drop(rig);

        // --- Independent Direct survival under DisableRelay + terminal PeerRemoved ---
        let relay = RouteOwner::Relay {
            association_id: 88,
            generation: 1,
        };
        let mut rig2 =
            LiveH3MultipathRig::start(3, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;
        let (relay_route, relay_path) = rig2
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig2.router.addr(1)))
            .await
            .unwrap();
        rig2.client_coord.promote_route(relay_route).await.unwrap();
        wait_async_until(Duration::from_secs(2), || {
            let sc = rig2.server_coord.clone();
            async move { sc.snapshot().await.unwrap().active_primary == Some(relay_path) }
        })
        .await;
        rig2.read_next_revisions(3, Duration::from_secs(2)).await;

        // DisableRelay revokes Relay Path 1 immediately while Direct Path 0 survives!
        let cut = rig2
            .client_coord
            .apply_policy_cut(PolicyCut::DisableRelay)
            .await
            .unwrap();
        assert!(cut.revoked_paths.contains(&relay_path));
        assert_eq!(cut.active_primary, Some(PathId::ZERO));
        assert!(cut.fresh_recovery.is_none());
        let _ = rig2
            .server_coord
            .apply_policy_cut(PolicyCut::DisableRelay)
            .await
            .unwrap();

        let frames_before = rig2.server_stream_frames(PathId::ZERO);
        rig2.read_next_revisions(4, Duration::from_secs(2)).await;
        assert!(rig2.server_stream_frames(PathId::ZERO) > frames_before);

        // PeerRemoved immediately terminates the connection even with healthy Direct Path 0!
        let removed = rig2
            .server_coord
            .apply_policy_cut(PolicyCut::PeerRemoved)
            .await
            .unwrap();
        let need = removed
            .fresh_recovery
            .expect("PeerRemoved must terminate connection");
        assert_eq!(need.reason, FreshRecoveryReason::PeerRemoved);
        assert!(!need.retry_fresh_connection_permitted);
        assert!(
            rig2.service
                .wait_producer_exit(Duration::from_secs(2))
                .await
        );
        drop(rig2);

        // --- ServingShutdown terminates immediately even with healthy survivors ---
        let rig3 =
            LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)]).await;
        let _ = rig3
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig3.router.addr(1)))
            .await
            .unwrap();
        let shutdown = rig3
            .server_coord
            .apply_policy_cut(PolicyCut::ServingShutdown)
            .await
            .unwrap();
        let need = shutdown
            .fresh_recovery
            .expect("ServingShutdown must terminate connection");
        assert_eq!(need.reason, FreshRecoveryReason::ServingShutdown);
        assert!(!need.retry_fresh_connection_permitted);
        assert!(
            rig3.service
                .wait_producer_exit(Duration::from_secs(2))
                .await
        );
    })
    .await
    .expect("test timed out");
}

/// Cut the actual UDP route carrying a live stream. With no standby the
/// replacement has to validate after the loss, before it can carry work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn network_handoff_continues_one_stream_with_and_without_a_validated_backup() {
    for ready in [true, false] {
        timeout(TEST_TIMEOUT, async {
            let relay = RouteOwner::Relay {
                association_id: 178,
                generation: 1,
            };
            let mut rig =
                LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay)])
                    .await;
            let target = || RouteDescriptor::from_remote(relay, rig.router.addr(1));
            let standby = if ready {
                Some(
                    rig.client_coord
                        .open_and_validate_standby(target())
                        .await
                        .unwrap(),
                )
            } else {
                None
            };
            let connection = rig.client_conn.stable_id();
            rig.read_next_revisions(2, Duration::from_secs(2)).await;
            assert_eq!(
                rig.client_coord
                    .observed_paths()
                    .borrow()
                    .validated_backups
                    .len(),
                usize::from(ready)
            );
            rig.router.cut_both(0);
            rig.client_coord
                .mark_path_doubtful(PathId::ZERO)
                .await
                .unwrap();
            let path = if let Some((_, path)) = standby {
                path
            } else {
                let (route, path) = rig
                    .client_coord
                    .open_replacement(
                        RouteDescriptor::from_remote(relay, rig.router.addr(1)),
                        true,
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    rig.client_coord
                        .wait_validated_both_ends(route)
                        .await
                        .unwrap(),
                    path
                );
                path
            };
            wait_async_until(Duration::from_secs(2), || {
                let coord = rig.client_coord.clone();
                async move { coord.snapshot().await.unwrap().active_primary == Some(path) }
            })
            .await;
            let before = rig.server_stream_frames(path);
            rig.read_next_revisions(3, Duration::from_secs(2)).await;
            assert!(rig.server_stream_frames(path) > before);
            assert_eq!(rig.client_conn.stable_id(), connection);
            assert!(
                rig.client_coord
                    .snapshot()
                    .await
                    .unwrap()
                    .fresh_recovery
                    .is_none()
            );
        })
        .await
        .expect("network handoff stalled");
    }
}

/// Acceptance checks 2 & 3:
/// - Loss of all routes with no replacement credit automatically emits
///   `MultipathEvent::FreshRecoveryRequired(AllRoutesLostNoCredit)` on silence detection
///   and fences the connection so a caller knows fresh recovery is required.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loss_of_all_routes_with_no_replacement_credit_emits_fresh_recovery() {
    timeout(TEST_TIMEOUT, async {
        // 2-slot connection: Path 0 (Direct) + Path 1 (Relay) -> 0 replacement credit left.
        let relay = RouteOwner::Relay {
            association_id: 99,
            generation: 1,
        };
        let rig = LiveH3MultipathRig::start(
            2,
            fast_config_no_spare(2),
            RouteOwner::Direct,
            &[(1, relay)],
        )
        .await;

        let (_standby_route, standby_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
            .await
            .unwrap();
        assert_eq!(standby_path, pid(1));

        let cap = rig.client_conn.multipath_capacity().unwrap();
        assert_eq!(cap.remaining_path_ids, 0);
        assert_eq!(cap.usable_replacement_paths, 0);

        let mut events = rig.client_coord.subscribe_events();

        // Cut BOTH routes silently without calling open_replacement: silence detection
        // fails over from Path 0 -> Path 1, detects Path 1 is also silent with 0 spare
        // credit, and explicitly emits FreshRecoveryRequired!
        rig.router.cut_both(0);
        rig.router.cut_both(1);

        let need = loop {
            match timeout(Duration::from_secs(3), events.recv())
                .await
                .expect("timed out waiting for FreshRecoveryRequired event")
            {
                Ok(MultipathEvent::FreshRecoveryRequired(need)) => break need,
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    break rig
                        .client_coord
                        .snapshot()
                        .await
                        .unwrap()
                        .fresh_recovery
                        .expect("fresh_recovery must be recorded");
                }
            }
        };

        assert_eq!(need.connection_stable_id, rig.client_conn.stable_id());
        assert!(need.retry_fresh_connection_permitted);
        assert_eq!(
            need.reason,
            FreshRecoveryReason::AllRoutesLostNoCredit {
                last_open_error: Some(PathError::MaxPathIdReached),
            }
        );
    })
    .await
    .expect("test timed out");
}

/// Acceptance check 2:
/// - Even when the server has revoked a route class or advanced a relay generation
///   before the client learns of it, the server rejects the newly opened path on
///   validation (`PATH_ABANDON`), never schedules data on it, and retains the HTTP/3
///   stream on the permitted Direct survivor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_enforces_policy_and_rejects_stale_relay_generation_opened_by_client() {
    timeout(TEST_TIMEOUT, async {
        let relay_g1 = RouteOwner::Relay {
            association_id: 55,
            generation: 1,
        };
        let mut rig = LiveH3MultipathRig::start(
            3,
            fast_config(4),
            RouteOwner::Direct,
            &[(1, relay_g1), (2, RouteOwner::PunchedDirect)],
        )
        .await;

        // Server supersedes generation 1 -> minimum generation 2 (client still allows gen 1).
        let server_cut = rig
            .server_coord
            .apply_policy_cut(PolicyCut::SupersedeRelayGeneration {
                association_id: 55,
                min_generation: 2,
            })
            .await
            .unwrap();
        assert!(server_cut.fresh_recovery.is_none());

        // Client attempts to open stale relay generation 1 on slot 1.
        let (stale_route, stale_path) = rig
            .client_coord
            .open_standby(RouteDescriptor::from_remote(relay_g1, rig.router.addr(1)))
            .await
            .unwrap();
        assert_eq!(stale_path, pid(1));

        // Server rejects it with PATH_ABANDON so client validation fails cleanly.
        let err = rig
            .client_coord
            .wait_validated_both_ends(stale_route)
            .await
            .expect_err("server must reject stale relay generation opened by client");
        assert!(matches!(err, MultipathError::ValidationFailed { .. }));

        // Server never sent STREAM frames on the rejected path, and Direct Path 0 keeps
        // carrying the exact same HTTP/3 stream.
        assert_eq!(rig.server_stream_frames(pid(1)), 0);
        assert_eq!(
            rig.server_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );
        rig.read_next_revisions(4, Duration::from_secs(2)).await;

        // Credit replenished after server rejected & abandoned Path 1!
        wait_until(Duration::from_secs(3), || {
            rig.client_conn.multipath_capacity().is_some_and(|c| {
                c.effective_max_path_id >= pid(4)
                    && c.usable_replacement_paths >= 1
                    && c.next_path_has_remote_cid
            })
        })
        .await;
    })
    .await
    .expect("test timed out");
}

/// Acceptance check 1:
/// - Explicitly distinguishes raw path-ID headroom (`remaining_path_ids`) from usable
///   replacement capacity (`usable_replacement_paths`, `next_path_has_remote_cid`) when
///   peer `PATH_NEW_CONNECTION_ID` frames have not arrived yet.
#[test]
fn peer_cid_exhaustion_is_distinguished_from_path_id_capacity() {
    use bytes::BytesMut;
    use noq_proto::{
        Endpoint as ProtoEndpoint, EndpointConfig as ProtoEndpointConfig, FourTuple,
        PathError as ProtoPathError, PathId as ProtoPathId, PathStatus as ProtoPathStatus,
    };

    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x61; 32]);
    let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x62; 32]);
    let policy = QuicCipherSuitePolicy::Standard;
    let mp = fast_config(4);

    let mut server_transport = mp.build_server_transport();
    server_transport
        .initial_mtu(1200)
        .min_mtu(1200)
        .mtu_discovery_config(None)
        .enable_segmentation_offload(false);
    let server_cfg = QuicTlsServerConfig::new(&server_signer, Arc::new(common::AllowAll), policy)
        .unwrap()
        .into_noq_server_config_with_transport(Some(Arc::new(server_transport)));

    let mut client_transport = mp.build_client_transport();
    client_transport
        .initial_mtu(1200)
        .min_mtu(1200)
        .mtu_discovery_config(None)
        .enable_segmentation_offload(false);
    let pinned =
        QuicPinnedClient::new(server_signer.fingerprint(), &client_signer, None, policy).unwrap();
    let (client_cfg, _verifier) = pinned
        .for_attempt()
        .unwrap()
        .into_noq_client_config_with_transport(Some(Arc::new(client_transport)));

    let mut client_ep = ProtoEndpoint::new(Arc::new(ProtoEndpointConfig::default()), None, true);
    let mut server_ep = ProtoEndpoint::new(
        Arc::new(ProtoEndpointConfig::default()),
        Some(Arc::new(server_cfg)),
        true,
    );

    let client_addr: SocketAddr = "127.0.0.1:41001".parse().unwrap();
    let server_addr: SocketAddr = "127.0.0.1:41002".parse().unwrap();
    let alt_server_addr: SocketAddr = "127.0.0.1:41003".parse().unwrap();
    let mut now = Instant::now();

    let (client_ch, mut client_conn) = client_ep
        .connect(now, client_cfg, server_addr, SERVING_IDENTITY_NAME)
        .unwrap();
    let mut server_ch = None;
    let mut server_conn: Option<noq_proto::Connection> = None;

    // Drive handshake until client sees multipath negotiated, holding the server's
    // post-handshake 1-RTT packet carrying PATH_NEW_CONNECTION_ID frames!
    let mut held_server_1rtt: Vec<Vec<u8>> = Vec::new();
    let mut buf = Vec::new();
    let mut resp_buf = Vec::new();
    for _ in 0..80 {
        while let Some(tx) = client_conn.poll_transmit(now, std::num::NonZeroUsize::MIN, &mut buf) {
            let datagram = buf.split_off(0);
            if let Some(ev) = server_ep.handle(
                now,
                FourTuple::from_remote(client_addr),
                tx.ecn,
                BytesMut::from(datagram.as_slice()),
                &mut resp_buf,
            ) {
                match ev {
                    noq_proto::DatagramEvent::NewConnection(incoming) => {
                        let (ch, conn) = server_ep
                            .accept(incoming, now, &mut resp_buf, None)
                            .unwrap();
                        server_ch = Some(ch);
                        server_conn = Some(conn);
                    }
                    noq_proto::DatagramEvent::ConnectionEvent(_, ce) => {
                        server_conn.as_mut().unwrap().handle_event(ce);
                    }
                    noq_proto::DatagramEvent::Response(_) => {}
                }
            }
        }
        while let Some(ev) = client_conn.poll_endpoint_events() {
            if let Some(ce) = client_ep.handle_event(client_ch, ev) {
                client_conn.handle_event(ce);
            }
        }
        if let (Some(sch), Some(sconn)) = (server_ch, server_conn.as_mut()) {
            while let Some(ev) = sconn.poll_endpoint_events() {
                if let Some(ce) = server_ep.handle_event(sch, ev) {
                    sconn.handle_event(ce);
                }
            }
            while let Some(tx) = sconn.poll_transmit(now, std::num::NonZeroUsize::MIN, &mut buf) {
                let datagram = buf.split_off(0);
                // Once client already has multipath negotiated, hold server's 1-RTT
                // PATH_NEW_CONNECTION_ID packets to inspect the no-CID state!
                if client_conn.is_multipath_negotiated() {
                    held_server_1rtt.push(datagram);
                } else if let Some(noq_proto::DatagramEvent::ConnectionEvent(_, ce)) = client_ep
                    .handle(
                        now,
                        FourTuple::from_remote(server_addr),
                        tx.ecn,
                        BytesMut::from(datagram.as_slice()),
                        &mut resp_buf,
                    )
                {
                    client_conn.handle_event(ce);
                }
            }
            while let Some(ev) = sconn.poll_endpoint_events() {
                if let Some(ce) = server_ep.handle_event(sch, ev) {
                    sconn.handle_event(ce);
                }
            }
        }
        if client_conn.is_multipath_negotiated() && !held_server_1rtt.is_empty() {
            break;
        }
        now += Duration::from_millis(2);
    }

    assert!(client_conn.is_multipath_negotiated());
    let cap_before_cids = client_conn.multipath_capacity().unwrap();
    assert_eq!(cap_before_cids.remaining_path_ids, 3);
    assert_eq!(
        cap_before_cids.usable_replacement_paths, 0,
        "must report 0 usable replacement paths before peer CIDs arrive"
    );
    assert!(!cap_before_cids.next_path_has_remote_cid);
    assert_eq!(
        client_conn.open_path(
            FourTuple::from_remote(alt_server_addr),
            ProtoPathStatus::Backup,
            now
        ),
        Err(ProtoPathError::RemoteCidsExhausted)
    );

    // Deliver the held PATH_NEW_CONNECTION_ID datagrams -> usable_replacement_paths jumps
    // from 0 to 3 and open_path now succeeds!
    for datagram in held_server_1rtt {
        if let Some(noq_proto::DatagramEvent::ConnectionEvent(_, ce)) = client_ep.handle(
            now,
            FourTuple::from_remote(server_addr),
            None,
            BytesMut::from(datagram.as_slice()),
            &mut resp_buf,
        ) {
            client_conn.handle_event(ce);
        }
    }
    let cap_after_cids = client_conn.multipath_capacity().unwrap();
    assert_eq!(cap_after_cids.remaining_path_ids, 3);
    assert_eq!(cap_after_cids.usable_replacement_paths, 3);
    assert!(cap_after_cids.next_path_has_remote_cid);
    assert_eq!(
        client_conn
            .open_path(
                FourTuple::from_remote(alt_server_addr),
                ProtoPathStatus::Backup,
                now
            )
            .unwrap(),
        ProtoPathId::from(1u32)
    );
}

/// Regression: `MultipathConfig::reserved_spare_paths` is enforced by `open_standby` so
/// non-emergency standby openings never consume the reserved 4th spare slot while healthy
/// survivors exist, whereas `open_replacement` can consume it for recovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_standby_enforces_reserved_spare_while_open_replacement_can_use_it() {
    timeout(TEST_TIMEOUT, async {
        let relay_g1 = RouteOwner::Relay {
            association_id: 110,
            generation: 1,
        };
        let relay_g2 = RouteOwner::Relay {
            association_id: 110,
            generation: 2,
        };
        let mut rig = LiveH3MultipathRig::start(
            5,
            fast_config(4), // default reserved_spare_paths = 1
            RouteOwner::Direct,
            &[
                (1, relay_g1),
                (2, RouteOwner::PunchedDirect),
                (3, relay_g2),
                (4, RouteOwner::Direct),
            ],
        )
        .await;

        // Slot 1: primary (Path 0). Slot 2: validated standby (Path 1). Slot 3: validation (Path 2).
        let (_s_route, s_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay_g1, rig.router.addr(1)))
            .await
            .unwrap();
        assert_eq!(s_path, pid(1));

        rig.router.cut_both(2);
        let (_v_route, v_path) = rig
            .client_coord
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::PunchedDirect,
                rig.router.addr(2),
            ))
            .await
            .unwrap();
        assert_eq!(v_path, pid(2));

        // 1 usable replacement spare remains; `open_standby` MUST refuse to consume it!
        let err = rig
            .client_coord
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::Direct,
                rig.router.addr(4),
            ))
            .await
            .expect_err("open_standby must protect the reserved spare slot");
        match err {
            MultipathError::ReservedSpareProtected {
                reserved_spare_paths,
                capacity,
            } => {
                assert_eq!(reserved_spare_paths, 1);
                assert_eq!(capacity.usable_replacement_paths, 1);
                assert!(capacity.next_path_has_remote_cid);
            }
            other => panic!("expected ReservedSpareProtected, got {other:?}"),
        }

        // Meanwhile `open_replacement` CAN consume that 4th reserved spare for recovery!
        rig.router.cut_both(0);
        rig.router.cut_both(1);
        let (rep_route, rep_path) = rig
            .client_coord
            .open_replacement(
                RouteDescriptor::from_remote(relay_g2, rig.router.addr(3)),
                true,
            )
            .await
            .expect("open_replacement must be allowed to use reserved spare");
        assert_eq!(rep_path, pid(3));
        assert_eq!(
            rig.client_coord
                .wait_validated_both_ends(rep_route)
                .await
                .unwrap(),
            pid(3)
        );
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
    })
    .await
    .expect("test timed out");
}

/// Regression: When primary goes silently dead organically (WITHOUT manual `mark_path_doubtful`),
/// the coordinator immediately probes surviving standbys via on-path `PATH_CHALLENGE`, skips a
/// dead higher-preference standby, and promotes the probe-confirmed live standby on both ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn organic_primary_silence_probes_standbys_and_skips_dead_standby() {
    timeout(TEST_TIMEOUT, async {
        let relay = RouteOwner::Relay {
            association_id: 120,
            generation: 1,
        };
        let mut rig = LiveH3MultipathRig::start(
            4,
            fast_config(4),
            RouteOwner::Direct,
            &[(1, RouteOwner::PunchedDirect), (2, relay)],
        )
        .await;

        // Standby A: higher preference (PunchedDirect, Path 1).
        let (_a_route, a_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(
                RouteOwner::PunchedDirect,
                rig.router.addr(1),
            ))
            .await
            .unwrap();
        assert_eq!(a_path, pid(1));

        // Standby B: lower preference (Relay, Path 2).
        let (_b_route, b_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(2)))
            .await
            .unwrap();
        assert_eq!(b_path, pid(2));

        let b_responses_before = rig
            .client_conn
            .path_progress(pid(2))
            .unwrap()
            .on_path_responses;

        // Silently blackhole Primary (Path 0) AND higher-preference Standby A (Path 1)
        // WITHOUT calling `mark_path_doubtful`!
        rig.router.cut_both(0);
        rig.router.cut_both(1);

        // Organic primary doubt must probe Standby B (advancing its on-path PATH_RESPONSE
        // count) and promote probe-confirmed Standby B (Path 2) over dead Standby A (Path 1)!
        wait_async_until(Duration::from_secs(3), || {
            let cc = rig.client_coord.clone();
            let sc = rig.server_coord.clone();
            async move {
                cc.snapshot().await.unwrap().active_primary == Some(pid(2))
                    && sc.snapshot().await.unwrap().active_primary == Some(pid(2))
            }
        })
        .await;

        let b_responses_after = rig
            .client_conn
            .path_progress(pid(2))
            .unwrap()
            .on_path_responses;
        assert!(
            b_responses_after > b_responses_before,
            "organic primary doubt must trigger on-path PATH_CHALLENGE/PATH_RESPONSE probe on surviving standby"
        );
        let frames_before = rig.server_stream_frames(pid(2));
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
        assert!(rig.server_stream_frames(pid(2)) > frames_before);
    })
    .await
    .expect("test timed out");
}

/// Regression: Even during emergency replacement (all prior paths dead), the client MUST
/// NOT promote a replacement path before `remote_validated == true` (server validation +
/// policy check), and failing the last replacement with no spare credit emits
/// `FreshRecoveryReason::AllRoutesLostValidationFailed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emergency_replacement_never_promotes_before_server_validation_and_policy_check() {
    timeout(TEST_TIMEOUT, async {
        // Use a 2-slot connection with 0 spare: Path 0 (primary) + Path 1 (only replacement).
        let relay = RouteOwner::Relay {
            association_id: 130,
            generation: 1,
        };
        let rig = LiveH3MultipathRig::start(
            2,
            fast_config_no_spare(2),
            RouteOwner::Direct,
            &[(1, relay)],
        )
        .await;

        // Kill Path 0 silently and mark it doubtful so primary is unhealthy.
        rig.router.cut_both(0);
        rig.client_coord
            .mark_path_doubtful(PathId::ZERO)
            .await
            .unwrap();

        // Allow client's initial PATH_CHALLENGE on slot 1 through so client receives
        // server's PATH_RESPONSE (`local_validated = true`), then HOLD all further
        // client->server packets so the server NEVER validates Path 1!
        rig.router
            .set_gates(1, Gate::AllowCountThenHold { remaining: 1 }, Gate::Open);

        let (rep_route, rep_path) = rig
            .client_coord
            .open_replacement(
                RouteDescriptor::from_remote(relay, rig.router.addr(1)),
                true,
            )
            .await
            .unwrap();
        assert_eq!(rep_path, pid(1));

        // Wait for client's local_validated == true.
        wait_async_until(Duration::from_secs(2), || {
            let cc = rig.client_coord.clone();
            async move {
                cc.snapshot()
                    .await
                    .unwrap()
                    .routes
                    .iter()
                    .any(|r| r.path_id == pid(1) && r.local_validated)
            }
        })
        .await;

        // Client MUST NOT have promoted Path 1 before server validation!
        let snap = rig.client_coord.snapshot().await.unwrap();
        let entry = snap.routes.iter().find(|r| r.path_id == pid(1)).unwrap();
        assert!(entry.local_validated);
        assert!(!entry.remote_validated);
        assert_ne!(
            snap.active_primary,
            Some(pid(1)),
            "emergency replacement must not promote before remote_validated"
        );
        assert_eq!(
            rig.client_stream_frames(pid(1)),
            0,
            "zero client STREAM frames may be scheduled on unvalidated replacement"
        );

        // Once validation times out with no healthy survivor and 0 spare credit, the
        // coordinator fences with `FreshRecoveryReason::AllRoutesLostValidationFailed`!
        let err = rig
            .client_coord
            .wait_validated_both_ends(rep_route)
            .await
            .expect_err("unvalidated emergency replacement must fail");
        assert!(matches!(
            err,
            MultipathError::ValidationFailed { .. } | MultipathError::ConnectionFenced(_)
        ));

        wait_async_until(Duration::from_secs(2), || {
            let cc = rig.client_coord.clone();
            async move {
                cc.snapshot()
                    .await
                    .unwrap()
                    .fresh_recovery
                    .as_ref()
                    .is_some_and(|need| {
                        need.reason == FreshRecoveryReason::AllRoutesLostValidationFailed
                    })
            }
        })
        .await;
    })
    .await
    .expect("test timed out");
}

/// Regression: Relay generation supersession on an **active primary** promotes the new
/// generation on BOTH client and server BEFORE retiring the superseded older generation,
/// and a failed `open_replacement` under no credit preserves the working older generation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_generation_supersession_on_active_primary_and_no_credit_preservation() {
    timeout(TEST_TIMEOUT, async {
        let relay_g1 = RouteOwner::Relay {
            association_id: 140,
            generation: 1,
        };
        let relay_g2 = RouteOwner::Relay {
            association_id: 140,
            generation: 2,
        };

        // --- Part A: No credit must preserve working active Relay gen 1 (never false-fence) ---
        let mut no_credit = LiveH3MultipathRig::start(
            3,
            fast_config_no_spare(2).with_timings(
                fast_timings()
                    .with_probe_interval(Duration::from_millis(250))
                    .with_suspect_silence_timeout(Duration::from_millis(600)),
            ),
            relay_g1, // Active primary IS Relay gen 1!
            &[(1, RouteOwner::Direct), (2, relay_g2)],
        )
        .await;
        // Occupy slot 2 with an unreached validation path so 0 slots remain.
        no_credit.router.cut_both(1);
        let _ = no_credit
            .client_coord
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::Direct,
                no_credit.router.addr(1),
            ))
            .await
            .unwrap();

        // A single outstanding ACK across a tick is normal even on
        // a working primary. It cannot turn credit pressure into total loss.
        no_credit.router.set_gates(0, Gate::Open, Gate::Hold);
        leave_ack_outstanding(&no_credit.client_conn).await;
        let err = no_credit
            .client_coord
            .open_replacement(
                RouteDescriptor::from_remote(relay_g2, no_credit.router.addr(2)),
                true,
            )
            .await
            .expect_err("open_replacement must fail with NoReplacementCredit");
        assert!(
            matches!(
                err,
                MultipathError::NoReplacementCredit {
                    error: PathError::MaxPathIdReached,
                    ..
                }
            ),
            "{err:?}"
        );
        no_credit.router.release_held(0).await;
        // Active Relay gen 1 MUST still be primary, permitted, unfenced, and carrying HTTP/3!
        let snap = no_credit.client_coord.snapshot().await.unwrap();
        assert!(snap.fresh_recovery.is_none());
        assert_eq!(snap.active_primary, Some(PathId::ZERO));
        assert!(
            snap.routes
                .iter()
                .any(|r| r.path_id == PathId::ZERO && r.permitted && !r.superseded)
        );
        no_credit
            .read_next_revisions(4, Duration::from_secs(2))
            .await;
        drop(no_credit);

        // --- Part B: With credit, opening Relay gen 2 promotes gen 2 on BOTH ends BEFORE
        // retiring active primary Relay gen 1, leaving zero unpromoted-backup deadlock! ---
        let mut rig = LiveH3MultipathRig::start(
            3,
            fast_config(4),
            relay_g1, // Active primary IS Relay gen 1!
            &[(1, relay_g2), (2, relay_g1)],
        )
        .await;

        let (g2_route, g2_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay_g2, rig.router.addr(1)))
            .await
            .unwrap();
        assert_eq!(g2_path, pid(1));

        // Both client AND server must have promoted Relay gen 2 (Path 1) AND retired gen 1 (Path 0)!
        wait_async_until(Duration::from_secs(2), || {
            let cc = rig.client_coord.clone();
            let sc = rig.server_coord.clone();
            async move {
                let cs = cc.snapshot().await.unwrap();
                let ss = sc.snapshot().await.unwrap();
                cs.active_primary == Some(pid(1))
                    && ss.active_primary == Some(pid(1))
                    && cs.routes.iter().any(|r| {
                        r.path_id == PathId::ZERO
                            && matches!(r.role, PathRole::Retiring | PathRole::Retired)
                    })
                    && ss.routes.iter().any(|r| {
                        r.path_id == PathId::ZERO
                            && matches!(r.role, PathRole::Retiring | PathRole::Retired)
                    })
            }
        })
        .await;

        let _ = g2_route;
        let frames_before = rig.server_stream_frames(pid(1));
        rig.read_next_revisions(5, Duration::from_secs(2)).await;
        assert!(rig.server_stream_frames(pid(1)) > frames_before);

        // Stale gen 1 is now rejected!
        assert_eq!(
            rig.client_coord
                .open_standby(RouteDescriptor::from_remote(relay_g1, rig.router.addr(2)))
                .await
                .unwrap_err(),
            MultipathError::StaleRelayGeneration {
                association_id: 140,
                offered: 1,
                minimum: 2,
            }
        );
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_relay_status_cannot_undo_a_fresh_direct_switch_back() {
    let relay = RouteOwner::Relay {
        association_id: 149,
        generation: 1,
    };
    let timings = fast_timings()
        .with_suspect_silence_timeout(Duration::from_millis(500))
        .with_probe_interval(Duration::from_millis(200));
    let mut rig = LiveH3MultipathRig::start(
        2,
        fast_config(4).with_timings(timings),
        RouteOwner::Direct,
        &[(1, relay)],
    )
    .await;
    let (route, standby) = rig
        .client_coord
        .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
        .await
        .unwrap();
    rig.client_coord.promote_route(route).await.unwrap();
    wait_async_until(Duration::from_secs(1), || async {
        rig.client_coord
            .snapshot()
            .await
            .unwrap()
            .routes
            .iter()
            .any(|r| r.path_id == standby && r.remote_status == Some(PathStatus::Available))
    })
    .await;

    // Let the on-path challenge reach the server, but hold the resulting
    // switch announcement. The server still sees the relay as primary.
    rig.router.set_gates(1, Gate::Hold, Gate::Open);
    rig.router
        .set_gates(0, Gate::AllowCountThenHold { remaining: 1 }, Gate::Open);
    rig.client_coord
        .revalidate_and_switch_back(rig.initial_route_id)
        .await
        .unwrap();
    assert_eq!(
        rig.server_coord.snapshot().await.unwrap().active_primary,
        Some(standby)
    );
    let backups = || rig.client_conn.stats().frame_rx.path_status_backup;
    let before = backups();
    rig.server_conn
        .path(PathId::ZERO)
        .unwrap()
        .announce_status(PathStatus::Backup)
        .unwrap();
    wait_until(Duration::from_millis(250), || backups() > before).await;
    rig.router.release_held(0).await;
    rig.router.release_held(1).await;
    rig.read_next_revisions(3, Duration::from_secs(1)).await;
    let client = rig.client_coord.snapshot().await.unwrap();
    assert_eq!(client.promotions, 2);
    assert_eq!(client.active_primary, Some(PathId::ZERO));
    assert_eq!(
        rig.server_coord.snapshot().await.unwrap().active_primary,
        Some(PathId::ZERO)
    );
}

/// Regression:
/// - Client `on_remote_status` handles `Available(new)` arriving BEFORE `Backup(old)` on
///   active primary, coordinating onto `new` as soon as `Backup(old)` arrives.
/// - Server `handle_policy_cut` promotes a sole remaining permitted survivor even if it was
///   previously marked `Suspect`, rather than leaving `active_primary` unset.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reordered_remote_status_and_server_sole_suspect_survivor_policy_cut() {
    timeout(TEST_TIMEOUT, async {
        let relay = RouteOwner::Relay {
            association_id: 150,
            generation: 1,
        };
        // Give the server a shorter silence timeout than the client so Part B deterministically
        // lets the server mark Path 1 `Suspect` before the client's silence timer fires.
        let client_cfg = fast_config(4)
            .with_timings(fast_timings().with_suspect_silence_timeout(Duration::from_millis(500)));
        let server_cfg = fast_config(4)
            .with_timings(fast_timings().with_suspect_silence_timeout(Duration::from_millis(90)));
        let mut rig = LiveH3MultipathRig::start_with_configs(
            3,
            client_cfg,
            server_cfg,
            RouteOwner::Direct,
            &[(1, relay)],
        )
        .await;

        let (_standby_route, standby_path) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
            .await
            .unwrap();
        assert_eq!(standby_path, pid(1));

        // Part A: Server announces `Available(1)` FIRST while Path 0 is still healthy
        // (client stays on Path 0 because Path 0 is not demoted/unhealthy yet), THEN server
        // announces `Backup(0)` -> client MUST immediately coordinate onto Path 1!
        rig.server_conn
            .path(pid(1))
            .unwrap()
            .announce_status(PathStatus::Available)
            .unwrap();
        wait_async_until(Duration::from_secs(2), || {
            let cc = rig.client_coord.clone();
            async move {
                cc.snapshot()
                    .await
                    .unwrap()
                    .routes
                    .iter()
                    .any(|r| r.path_id == pid(1) && r.remote_status == Some(PathStatus::Available))
            }
        })
        .await;
        assert_eq!(
            rig.client_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO),
            "client must stay on healthy Path 0 until server demotes Path 0"
        );

        rig.server_conn
            .path(PathId::ZERO)
            .unwrap()
            .announce_status(PathStatus::Backup)
            .unwrap();
        wait_async_until(Duration::from_secs(2), || {
            let cc = rig.client_coord.clone();
            async move { cc.snapshot().await.unwrap().active_primary == Some(pid(1)) }
        })
        .await;
        rig.read_next_revisions(4, Duration::from_secs(2)).await;

        // Part B: Cut Path 1 temporarily so server marks Path 1 Suspect & fails back to Path 0,
        // then restore Path 1 and cut Direct (`PolicyCut::DisableDirect`) on server while Path 1
        // is the sole remaining permitted (Suspect) survivor: server MUST promote Path 1!
        rig.router.cut_both(1);
        wait_async_until(Duration::from_secs(3), || {
            let sc = rig.server_coord.clone();
            async move {
                let s = sc.snapshot().await.unwrap();
                s.active_primary == Some(PathId::ZERO)
                    && s.routes
                        .iter()
                        .any(|r| r.path_id == pid(1) && r.role == PathRole::Suspect)
            }
        })
        .await;
        rig.router.restore_both(1);

        let cut = rig
            .server_coord
            .apply_policy_cut(PolicyCut::DisableDirect)
            .await
            .unwrap();
        assert!(cut.fresh_recovery.is_none());
        assert_eq!(
            cut.active_primary,
            Some(pid(1)),
            "server must promote sole remaining permitted survivor even when marked Suspect"
        );
        let _ = rig
            .client_coord
            .apply_policy_cut(PolicyCut::DisableDirect)
            .await
            .unwrap();
        rig.read_next_revisions(4, Duration::from_secs(2)).await;
    })
    .await
    .expect("test timed out");
}

/// Regression:
/// - Revalidation timeout cancels the in-flight `PATH_CHALLENGE` probe (`is_probing == false`)
///   so `PathTimer::PathChallengeLost` and `unconfirmed_challenges` never leak.
/// - Non-ack-eliciting `ACK`-only packets on a quiet healthy path NEVER trigger false
///   suspect silence or failover even when `probe_interval >= suspect_silence_timeout`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revalidation_timeout_cancels_path_probe_and_ack_only_packets_never_trigger_false_silence()
{
    timeout(TEST_TIMEOUT, async {
        // Configure `probe_interval (450 ms) > suspect_silence_timeout (90 ms)` to catch
        // any false trigger from ACK-only packets sent in response to server STREAM frames!
        let timings = MultipathTimings::default()
            .with_suspect_silence_timeout(Duration::from_millis(90))
            .with_probe_interval(Duration::from_millis(450))
            .with_poll_tick(Duration::from_millis(15))
            .with_validation_timeout(Duration::from_millis(500))
            .with_revalidation_timeout(Duration::from_millis(200))
            .with_initial_rtt(Duration::from_millis(15));
        let cfg = MultipathConfig::default().with_timings(timings);

        let relay = RouteOwner::Relay {
            association_id: 160,
            generation: 1,
        };
        let mut rig = LiveH3MultipathRig::start(2, cfg, RouteOwner::Direct, &[(1, relay)]).await;

        let (standby_route, _) = rig
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay, rig.router.addr(1)))
            .await
            .unwrap();

        // Part A: Client sends zero application data while server streams HTTP/3 revisions
        // continuously for > 3x suspect_silence_timeout (300 ms). Client emits many ACK-only
        // packets (`udp_tx_datagrams` increases), yet ZERO false failover occurs!
        let tx_before = rig
            .client_conn
            .path_progress(PathId::ZERO)
            .unwrap()
            .udp_tx_datagrams;
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            rig.read_next_revisions(2, Duration::from_secs(1)).await;
        }
        let prog = rig.client_conn.path_progress(PathId::ZERO).unwrap();
        assert!(
            prog.udp_tx_datagrams > tx_before,
            "client must have transmitted ACK-only packets while receiving stream"
        );
        assert_eq!(
            rig.client_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO),
            "ACK-only packets must never trigger false silence failover"
        );
        assert_eq!(
            rig.server_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );

        // Part B: Switch to Path 1, cut Path 0, let `revalidate_and_switch_back` time out,
        // and verify the `PATH_CHALLENGE` probe is cancelled (`is_probing == false`)!
        rig.client_coord.promote_route(standby_route).await.unwrap();
        wait_async_until(Duration::from_secs(2), || {
            let sc = rig.server_coord.clone();
            async move { sc.snapshot().await.unwrap().active_primary == Some(pid(1)) }
        })
        .await;

        rig.router.cut_both(0);
        let err = rig
            .client_coord
            .revalidate_and_switch_back(rig.initial_route_id)
            .await
            .expect_err("revalidation on dead path must time out");
        assert!(matches!(err, MultipathError::ValidationFailed { .. }));

        let after_timeout = rig.client_conn.path_progress(PathId::ZERO).unwrap();
        assert!(
            !after_timeout.is_probing,
            "revalidation timeout must cancel PATH_CHALLENGE probe and PathChallengeLost timer"
        );
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_cut_during_promotion_fences_late_validation_on_both_schedulers() {
    let relay = RouteOwner::Relay {
        association_id: 155,
        generation: 1,
    };
    cut_during_promotion(RouteOwner::Direct, relay, PolicyCut::DisableRelay).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listener_cut_during_punch_keeps_relay_and_rejects_late_validation() {
    let relay = RouteOwner::Relay {
        association_id: 156,
        generation: 1,
    };
    cut_during_promotion(relay, RouteOwner::PunchedDirect, PolicyCut::DisableDirect).await;
}

async fn cut_during_promotion(initial: RouteOwner, candidate: RouteOwner, policy: PolicyCut) {
    timeout(TEST_TIMEOUT, async {
        let mut rig =
            LiveH3MultipathRig::start(2, fast_config_no_spare(2), initial, &[(1, candidate)]).await;
        rig.router
            .set_gates(1, Gate::AllowCountThenHold { remaining: 1 }, Gate::Open);
        let (route, path) = rig
            .client_coord
            .open_replacement(
                RouteDescriptor::from_remote(candidate, rig.router.addr(1)),
                true,
            )
            .await
            .unwrap();
        wait_async_until(Duration::from_secs(2), || async {
            rig.client_coord
                .snapshot()
                .await
                .unwrap()
                .routes
                .iter()
                .any(|r| r.path_id == path && r.local_validated && !r.remote_validated)
        })
        .await;
        let cut = rig.client_coord.apply_policy_cut(policy).await.unwrap();
        assert!(cut.revoked_paths.contains(&path));
        rig.server_coord.apply_policy_cut(policy).await.unwrap();
        rig.router.release_held(1).await;
        assert!(
            rig.client_coord
                .wait_validated_both_ends(route)
                .await
                .is_err()
        );
        rig.read_next_revisions(3, Duration::from_secs(2)).await;
        assert_eq!(
            rig.client_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );
        assert_eq!(
            rig.server_coord.snapshot().await.unwrap().active_primary,
            Some(PathId::ZERO)
        );
        assert_eq!(rig.client_stream_frames(path), 0);
        assert_eq!(rig.server_stream_frames(path), 0);
    })
    .await
    .unwrap();
}

#[cfg(feature = "test-support")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn punch_protects_the_last_replacement_credit_on_a_working_relay() {
    timeout(TEST_TIMEOUT, async {
        let relay = RouteOwner::Relay {
            association_id: 157,
            generation: 1,
        };
        let mut rig =
            LiveH3MultipathRig::start(2, fast_config(2), relay, &[(1, RouteOwner::PunchedDirect)])
                .await;
        let err = rig
            .client_coord
            .test_punch(rig.router.addr(1))
            .await
            .unwrap_err();
        match err {
            MultipathError::ReservedSpareProtected {
                reserved_spare_paths,
                capacity,
            } => {
                assert_eq!(reserved_spare_paths, 1);
                assert_eq!(capacity.usable_replacement_paths, 1);
            }
            other => panic!("expected reserved spare protection, got {other:?}"),
        }
        rig.read_next_revisions(3, Duration::from_secs(2)).await;
        for snapshot in [
            rig.client_coord.snapshot().await.unwrap(),
            rig.server_coord.snapshot().await.unwrap(),
        ] {
            assert_eq!(snapshot.active_primary, Some(PathId::ZERO));
            assert_eq!(snapshot.routes.len(), 1);
            assert_eq!(snapshot.routes[0].owner, relay);
            assert!(snapshot.fresh_recovery.is_none());
        }
    })
    .await
    .unwrap();
}

fn test_endpoints(
    client_config: &MultipathConfig,
    server_config: &MultipathConfig,
) -> (Endpoint, Endpoint) {
    let client_signer: IdentitySigner =
        deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x41; 32]);
    let server_signer: IdentitySigner =
        deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x42; 32]);
    let policy = QuicCipherSuitePolicy::Standard;
    let h3_limits = H3Limits::default();

    let pinned =
        QuicPinnedClient::new(server_signer.fingerprint(), &client_signer, None, policy).unwrap();
    let attempt = pinned.for_attempt().unwrap();
    let mut client_transport = client_config.build_client_transport();
    h3_limits
        .apply_to_transport_config(&mut client_transport)
        .unwrap();
    client_transport
        .initial_mtu(1200)
        .min_mtu(1200)
        .mtu_discovery_config(None)
        .enable_segmentation_offload(false);
    let (client_cfg, _verifier) =
        attempt.into_noq_client_config_with_transport(Some(Arc::new(client_transport)));

    let server_tls = QuicTlsServerConfig::new(&server_signer, Arc::new(common::AllowAll), policy)
        .expect("server TLS config");
    let mut server_transport = server_config.build_server_transport();
    h3_limits
        .apply_to_transport_config(&mut server_transport)
        .unwrap();
    server_transport
        .initial_mtu(1200)
        .min_mtu(1200)
        .mtu_discovery_config(None)
        .enable_segmentation_offload(false);
    let server_cfg: ServerConfig =
        server_tls.into_noq_server_config_with_transport(Some(Arc::new(server_transport)));

    let client_endpoint = Endpoint::client(common::loopback_v4()).unwrap();
    client_endpoint.set_default_client_config(client_cfg);
    let server_endpoint = Endpoint::server(server_cfg, common::loopback_v4()).unwrap();

    (client_endpoint, server_endpoint)
}

#[tokio::test]
async fn slow_relay_confirmation_preserves_the_first_health_request() {
    timeout(TEST_TIMEOUT, async {
        let config = fast_config(4);
        let (client, server) = test_endpoints(&config, &config);
        let router = SyntheticRouter::start(
            1,
            client.local_addr().unwrap(),
            server.local_addr().unwrap(),
        )
        .await;
        router.set_gates(0, Gate::Open, Gate::HoldShortHeader);
        let dial = client
            .connect(router.addr(0), SERVING_IDENTITY_NAME)
            .unwrap();
        let (conn, peer) = tokio::join!(async { dial.await.unwrap() }, async {
            server
                .accept()
                .await
                .unwrap()
                .accept()
                .unwrap()
                .await
                .unwrap()
        });
        let relay = RouteOwner::Relay {
            association_id: 1,
            generation: 1,
        };
        let (_handle, driver, _) = ClientMultipathCoordinator::attach(
            conn.clone(),
            RouteDescriptor::from_remote(relay, router.addr(0)),
            RoutePolicy::default(),
            config,
        )
        .unwrap();
        let task = tokio::spawn(driver.run());
        let (h3, driver) = H3Client::connect(conn.clone(), H3Limits::default())
            .await
            .unwrap();
        let h3_task = tokio::spawn(driver.run());
        let (h3_server, _server_handle) = H3ServerConnection::accept(peer, H3Limits::default())
            .await
            .unwrap();
        let server_task =
            tokio::spawn(h3_server.serve(SequencedSessionService::new(Duration::from_millis(10))));
        let delayed = async {
            sleep(Duration::from_millis(240)).await;
            assert!(
                conn.close_reason().is_none(),
                "first health request lost before handshake confirmation: {:?}",
                conn.close_reason()
            );
            router.release_held(0).await;
        };
        let req = Request::get("https://localhost/health")
            .body(Empty::<Bytes>::new())
            .unwrap();
        let (_, result) = tokio::join!(delayed, h3.send_request(req));
        assert_eq!(result.unwrap().status(), StatusCode::OK);
        task.abort();
        h3_task.abort();
        server_task.abort();
    })
    .await
    .unwrap();
}

/// Real multipath QUIC handoff test for `#1279`:
/// - Two concurrent connections A and B start Direct QUIC; A opens and validates
///   a Relay QUIC standby backup while B has no backup.
/// - Live sequenced stream markers flow on A before promotion.
/// - Promoting A's relay backup updates `observed_paths()` atomically (moving
///   the relay route from `validated_backups` to `primary` in one revision) and
///   withholds A's demoted old direct primary from `validated_backups` until
///   fresh validation succeeds, while B stays Direct QUIC untouched.
/// - Subsequent sequenced stream markers continue uninterrupted on A's exact
///   same HTTP/3 stream after promotion.
#[tokio::test]
async fn observed_paths_promotes_relay_backup_atomically_across_stream_markers_while_b_stays_direct_and_withholds_old_primary()
 {
    timeout(TEST_TIMEOUT, async {
        let relay_a = RouteOwner::Relay {
            association_id: 91,
            generation: 1,
        };
        let mut rig_a =
            LiveH3MultipathRig::start(2, fast_config(4), RouteOwner::Direct, &[(1, relay_a)]).await;
        let mut rig_b =
            LiveH3MultipathRig::start(1, fast_config(4), RouteOwner::Direct, &[]).await;

        let mut client_obs_a = rig_a.client_coord.observed_paths();
        let mut server_obs_a = rig_a.server_coord.observed_paths();
        let client_obs_b = rig_b.client_coord.observed_paths();

        // 1. Open and validate Relay QUIC standby on A; B has no backups.
        let (standby_route_a, _standby_path_a) = rig_a
            .client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(
                relay_a,
                rig_a.router.addr(1),
            ))
            .await
            .expect("A's relay standby must validate at both ends");

        wait_async_until(Duration::from_secs(2), || {
            let c = client_obs_a.clone();
            let s = server_obs_a.clone();
            async move {
                let cv = c.borrow().clone();
                let sv = s.borrow().clone();
                cv.primary == Some((rig_a.initial_route_id, RouteOwner::Direct))
                    && cv.validated_backups == vec![(standby_route_a, relay_a)]
                    && sv.primary.is_some_and(|(_, o)| o == RouteOwner::Direct)
                    && sv.validated_backups.iter().any(|(_, o)| *o == relay_a)
            }
        })
        .await;
        let seq_before = client_obs_a.borrow_and_update().seq;
        let server_seq_before = server_obs_a.borrow_and_update().seq;

        // B stays Direct with zero backups.
        {
            let bv = client_obs_b.borrow();
            assert_eq!(bv.primary, Some((rig_b.initial_route_id, RouteOwner::Direct)));
            assert!(bv.validated_backups.is_empty());
        }

        // 2. Receive live stream markers on both A and B BEFORE handoff.
        // Leave ACKs outstanding across a liveness tick. The server can
        // already doubt the old primary when it learns about the handoff.
        rig_a.router.set_gates(0, Gate::Hold, Gate::Open);
        leave_ack_outstanding(&rig_a.server_conn).await;
        rig_a.read_next_revisions(2, Duration::from_secs(2)).await;
        rig_b.read_next_revisions(2, Duration::from_secs(2)).await;

        // 3. Promote A's validated relay backup atomically.
        rig_a
            .client_coord
            .promote_route(standby_route_a)
            .await
            .expect("promote A's validated relay backup");

        // Wait for both client and server observed_paths to reflect the atomic promotion.
        wait_async_until(Duration::from_secs(2), || {
            let c = client_obs_a.clone();
            let s = server_obs_a.clone();
            async move {
                let cv = c.borrow().clone();
                let sv = s.borrow().clone();
                cv.seq > seq_before
                    && cv.primary == Some((standby_route_a, relay_a))
                    && sv.seq > server_seq_before
                    && sv.primary.is_some_and(|(_, o)| o == relay_a)
            }
        })
        .await;

        // Atomic check: promoted relay is primary AND removed from backups, AND demoted old
        // direct primary is NOT immediately shown as a ready backup without fresh validation!
        {
            let cv = client_obs_a.borrow().clone();
            assert_eq!(cv.primary, Some((standby_route_a, relay_a)));
            assert!(
                cv.validated_backups.is_empty(),
                "promoted relay must leave backups atomically and demoted direct primary must require fresh validation; got {:?}",
                cv.validated_backups
            );
            let sv = server_obs_a.borrow().clone();
            assert!(sv.primary.is_some_and(|(_, o)| o == relay_a));
            assert!(
                sv.validated_backups.is_empty(),
                "server demoted primary must also require fresh validation; got {:?}",
                sv.validated_backups
            );
        }

        // B remains Direct QUIC untouched.
        {
            let bv = client_obs_b.borrow().clone();
            assert_eq!(bv.primary, Some((rig_b.initial_route_id, RouteOwner::Direct)));
            assert!(bv.validated_backups.is_empty());
        }

        rig_a.router.release_held(0).await;
        // 4. Subsequent sequenced stream markers continue on A's EXACT same HTTP/3 stream
        //    over the promoted relay path, and B continues on Direct QUIC.
        rig_a.read_next_revisions(3, Duration::from_secs(2)).await;
        rig_b.read_next_revisions(2, Duration::from_secs(2)).await;

        // 5. Fresh post-demotion on-path validation on A's old direct primary (while relay
        //    REMAINS primary) restores the old direct path into `validated_backups` on BOTH
        //    client and server.
        rig_a
            .client_conn
            .path(PathId::ZERO)
            .expect("client Path 0 exists")
            .probe()
            .expect("client sends fresh on-path PATH_CHALLENGE on demoted Path 0");
        rig_a
            .server_conn
            .path(PathId::ZERO)
            .expect("server Path 0 exists")
            .probe()
            .expect("server sends fresh on-path PATH_CHALLENGE on demoted Path 0");
        wait_async_until(Duration::from_secs(2), || {
            let c = client_obs_a.clone();
            let s = server_obs_a.clone();
            async move {
                let cv = c.borrow().clone();
                let sv = s.borrow().clone();
                cv.primary == Some((standby_route_a, relay_a))
                    && cv.validated_backups == vec![(rig_a.initial_route_id, RouteOwner::Direct)]
                    && sv.primary.is_some_and(|(_, o)| o == relay_a)
                    && sv
                        .validated_backups
                        .iter()
                        .any(|(_, o)| *o == RouteOwner::Direct)
            }
        })
        .await;

        // 6. Explicit fresh on-path revalidation and switch-back to A's direct primary also
        //    moves direct back to primary cleanly.
        assert_eq!(
            rig_a
                .client_coord
                .revalidate_and_switch_back(rig_a.initial_route_id)
                .await
                .expect("fresh revalidation of demoted direct primary succeeds"),
            PathId::ZERO
        );
        wait_async_until(Duration::from_secs(2), || {
            let c = client_obs_a.clone();
            async move { c.borrow().primary == Some((rig_a.initial_route_id, RouteOwner::Direct)) }
        })
        .await;
    })
    .await
    .unwrap();
}

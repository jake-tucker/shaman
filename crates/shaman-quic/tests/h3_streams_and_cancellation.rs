//! Isolated runtime and regression suite for Shaman's maintained `h3-quinn` -> `noq`
//! HTTP/3 adapter and streaming `http_body::Body` bridge (Spec #1168 shipping condition 3, #1184).
//!
//! Covers:
//! - Direct negative-control regression of the prototype lab's code-zero failure (stock
//!   `h3-quinn 0.0.12` `Option<RecvStream>` moved into a future vs Shaman's borrowed
//!   cancel-safe `h3_noq::RecvStream`).
//! - Streaming SSE, NDJSON, and full-duplex partial uploads without buffering whole bodies.
//! - Request and response trailers (`http_body::Frame::trailers`).
//! - Bounded headers (`max_field_section_size`), concurrent streams, QUIC flow-control windows,
//!   backpressure, and bounded server header-resolution queues / timeouts.
//! - Immediate peer-visible `H3_REQUEST_CANCELLED` (`0x10c`) on pending-read stop and
//!   unfinished send reset, immediate producer exit, restored stream & byte credit, and
//!   uninterrupted sibling stream progress.
//! - Peer resets with distinct H3 error codes, independent control-driver progress, graceful
//!   `GOAWAY` shutdown (both server- and client-initiated), and abrupt connection close.

mod common;

use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll, ready},
    time::Duration,
};

use bytes::Bytes;
use common::{AllowAll, loopback_v4};
use h3::{
    error::Code,
    quic::{RecvStream as _, StreamErrorIncoming, StreamId},
};
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, header};
use http_body::Frame;
use http_body_util::{BodyExt as _, Empty, Full};
use shaman_identity::{IdentityKind, testing::deterministic_signer};
use shaman_pairing::SERVING_IDENTITY_NAME;
use shaman_quic::{
    H3BodyError, H3Client, H3ClientDriver, H3ClientError, H3Limits, H3RequestBody, H3ResponseBody,
    H3ServerConnection, H3ServerHandle, H3StreamEvent, QuicCipherSuitePolicy, QuicPinnedClient,
    QuicTlsServerConfig, h3_noq,
};
use tokio::{
    sync::{Notify, mpsc},
    time::timeout,
};
use tower_service::Service;

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

async fn establish_quic_pair(
    client_limits: H3Limits,
    server_limits: H3Limits,
    seed: u8,
) -> (
    noq::Endpoint,
    noq::Connection,
    noq::Endpoint,
    noq::Connection,
) {
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [seed; 32]);
    let server_signer =
        deterministic_signer(IdentityKind::SoftwareMlDsa87, [seed.wrapping_add(100); 32]);
    let policy = QuicCipherSuitePolicy::Standard;

    let mut server_transport = noq::TransportConfig::default();
    server_limits
        .apply_to_transport_config(&mut server_transport)
        .expect("valid server H3 limits");
    let mut server_cfg = QuicTlsServerConfig::new(&server_signer, Arc::new(AllowAll), policy)
        .expect("server TLS config")
        .into_noq_server_config();
    server_cfg.transport_config(Arc::new(server_transport));

    let server_ep = noq::Endpoint::server(server_cfg, loopback_v4()).expect("server UDP bind");
    let server_addr = server_ep.local_addr().expect("server local addr");

    let mut client_transport = noq::TransportConfig::default();
    client_limits
        .apply_to_transport_config(&mut client_transport)
        .expect("valid client H3 limits");
    let client_factory =
        QuicPinnedClient::new(server_signer.fingerprint(), &client_signer, None, policy)
            .expect("client factory");
    let (mut client_cfg, _verifier) = client_factory
        .for_attempt()
        .expect("client attempt")
        .into_noq_client_config();
    client_cfg.transport_config(Arc::new(client_transport));

    let client_ep = noq::Endpoint::client(loopback_v4()).expect("client UDP bind");

    let accept_fut = async {
        let incoming = server_ep.accept().await.expect("incoming QUIC connection");
        incoming.await.expect("server QUIC handshake")
    };
    let connect_fut = async {
        client_ep
            .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
            .expect("client connect_with")
            .await
            .expect("client QUIC handshake")
    };

    let (server_conn, client_conn) = timeout(TEST_TIMEOUT, async {
        tokio::join!(accept_fut, connect_fut)
    })
    .await
    .expect("QUIC pair established within timeout");

    (client_ep, client_conn, server_ep, server_conn)
}

/// Boxed body type for heterogeneous test handlers behind `tower_service::Service`.
type TestBody = Pin<Box<dyn http_body::Body<Data = Bytes, Error = TestBodyError> + Send + 'static>>;

#[derive(Debug)]
struct TestBodyError(&'static str);

impl std::fmt::Display for TestBodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for TestBodyError {}

fn full_body(bytes: impl Into<Bytes>) -> TestBody {
    Box::pin(Full::new(bytes.into()).map_err(|never: Infallible| match never {}))
}

fn empty_body() -> TestBody {
    Box::pin(Empty::<Bytes>::new().map_err(|never: Infallible| match never {}))
}

struct ChannelBody {
    rx: mpsc::Receiver<Result<Frame<Bytes>, TestBodyError>>,
    _drop_guard: Option<DropSignal>,
}

impl ChannelBody {
    fn boxed(
        rx: mpsc::Receiver<Result<Frame<Bytes>, TestBodyError>>,
        drop_guard: Option<DropSignal>,
    ) -> TestBody {
        Box::pin(Self {
            rx,
            _drop_guard: drop_guard,
        })
    }
}

impl http_body::Body for ChannelBody {
    type Data = Bytes;
    type Error = TestBodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        self.rx.poll_recv(cx)
    }
}

struct DropSignal {
    dropped: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl DropSignal {
    fn pair() -> (Self, Arc<AtomicBool>, Arc<Notify>) {
        let dropped = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(Notify::new());
        (
            Self {
                dropped: Arc::clone(&dropped),
                notify: Arc::clone(&notify),
            },
            dropped,
            notify,
        )
    }
}

impl Drop for DropSignal {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
}

async fn wait_for_flag(flag: &AtomicBool, notify: &Notify) {
    timeout(TEST_TIMEOUT, async {
        loop {
            let notified = notify.notified();
            if flag.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    })
    .await
    .expect("signal flag became true within timeout");
}

#[derive(Clone)]
struct FnService<F>(F);

impl<F, Fut> Service<Request<H3RequestBody>> for FnService<F>
where
    F: Fn(Request<H3RequestBody>) -> Fut + Clone + Send + 'static,
    Fut: Future<Output = Result<Response<TestBody>, TestBodyError>> + Send + 'static,
{
    type Response = Response<TestBody>;
    type Error = TestBodyError;
    type Future = Fut;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<H3RequestBody>) -> Self::Future {
        (self.0)(req)
    }
}

fn h3_request<B>(method: Method, path: &str, body: B) -> Request<B> {
    Request::builder()
        .method(method)
        .uri(format!("https://{SERVING_IDENTITY_NAME}{path}"))
        .body(body)
        .expect("valid HTTP/3 request")
}

async fn collect_response_parts(
    mut body: H3ResponseBody,
) -> Result<(Vec<u8>, Option<HeaderMap>), H3BodyError> {
    let mut data = Vec::new();
    let mut trailers = None;
    while let Some(frame) = body.frame().await {
        let frame = frame?;
        match frame.into_data() {
            Ok(chunk) => data.extend_from_slice(&chunk),
            Err(frame) => {
                if let Ok(t) = frame.into_trailers() {
                    trailers = Some(t);
                }
            }
        }
    }
    Ok((data, trailers))
}

async fn start_h3_pair<F, Fut>(
    client_limits: H3Limits,
    server_limits: H3Limits,
    seed: u8,
    client_observer: Option<mpsc::Sender<H3StreamEvent>>,
    server_observer: Option<mpsc::Sender<H3StreamEvent>>,
    handler: F,
) -> (
    noq::Endpoint,
    noq::Endpoint,
    H3Client,
    tokio::task::JoinHandle<h3::error::ConnectionError>,
    H3ServerHandle,
    tokio::task::JoinHandle<Result<(), shaman_quic::H3ServerError>>,
)
where
    F: Fn(Request<H3RequestBody>) -> Fut + Clone + Send + 'static,
    Fut: Future<Output = Result<Response<TestBody>, TestBodyError>> + Send + 'static,
{
    let (client_ep, client_quic, server_ep, server_quic) =
        establish_quic_pair(client_limits, server_limits, seed).await;

    let ((client, client_driver), (server_conn, server_handle)) = timeout(TEST_TIMEOUT, async {
        let (c, s) = tokio::join!(
            H3Client::connect_with_observer(client_quic, client_limits, client_observer),
            H3ServerConnection::accept_with_observer(server_quic, server_limits, server_observer),
        );
        (c.expect("H3 client connect"), s.expect("H3 server accept"))
    })
    .await
    .expect("H3 handshake completed");

    let client_driver_task = tokio::spawn(H3ClientDriver::run(client_driver));
    let server_task = tokio::spawn(server_conn.serve(FnService(handler)));

    (
        client_ep,
        server_ep,
        client,
        client_driver_task,
        server_handle,
        server_task,
    )
}

/// Negative-control reproduction of upstream `h3-quinn 0.0.12`'s `RecvStream` implementation:
/// moves `noq::RecvStream` out of `Option<noq::RecvStream>` into an owned future on `poll_data`,
/// so calling `stop_sending(code)` during a pending read can only record `pending_stop`, and
/// dropping the stream drops the inner `noq::RecvStream` with implicit `stop(0)` (code zero).
type StockReadFuture =
    Pin<Box<dyn Future<Output = (noq::RecvStream, Result<Option<Bytes>, noq::ReadError>)> + Send>>;

struct StockH3QuinnRecvStream {
    stream: Option<noq::RecvStream>,
    read_fut: Option<StockReadFuture>,
    id: StreamId,
    pending_stop: Option<noq::VarInt>,
}

impl StockH3QuinnRecvStream {
    fn new(stream: noq::RecvStream) -> Self {
        let id = u64::from(stream.id()).try_into().expect("stream id");
        Self {
            stream: Some(stream),
            read_fut: None,
            id,
            pending_stop: None,
        }
    }
}

impl h3::quic::RecvStream for StockH3QuinnRecvStream {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Option<Self::Buf>, StreamErrorIncoming>> {
        if let Some(mut stream) = self.stream.take() {
            self.read_fut = Some(Box::pin(async move {
                let chunk = stream.read_chunk(usize::MAX).await;
                (stream, chunk)
            }));
        }
        let fut = self.read_fut.as_mut().expect("read_fut present");
        let (mut stream, chunk) = ready!(fut.as_mut().poll(cx));
        self.read_fut = None;
        if let Some(code) = self.pending_stop.take() {
            let _ = stream.stop(code);
        }
        self.stream = Some(stream);
        Poll::Ready(chunk.map_err(|err| StreamErrorIncoming::Unknown(Box::new(err))))
    }

    fn stop_sending(&mut self, error_code: u64) {
        let code = noq::VarInt::from_u64(error_code).expect("valid VarInt");
        if let Some(stream) = self.stream.as_mut() {
            let _ = stream.stop(code);
        } else {
            // Exact upstream h3-quinn 0.0.12 bug: handle is trapped inside `read_fut`!
            self.pending_stop = Some(code);
        }
    }

    fn recv_id(&self) -> StreamId {
        self.id
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_zero_failure_regression_stock_h3_quinn_vs_shaman_h3_noq() {
    let limits = H3Limits::default();
    let (_client_ep, client_conn, _server_ep, server_conn) =
        establish_quic_pair(limits, limits, 1).await;

    // --- 1. Negative control: stock h3-quinn pattern returns code ZERO (0) on pending read ---
    let (mut c_send_stock, c_recv_stock) = client_conn.open_bi().await.expect("open stock stream");
    c_send_stock.write_all(b"hi").await.expect("trigger accept");
    let (s_send_stock, mut s_recv_stock) =
        server_conn.accept_bi().await.expect("accept stock stream");
    let _ = s_recv_stock.read_chunk(16).await.expect("read trigger");

    let mut stock_recv = StockH3QuinnRecvStream::new(c_recv_stock);
    // Start a pending read (server sends nothing on s_send_stock).
    let pending = std::future::poll_fn(|cx| match stock_recv.poll_data(cx) {
        Poll::Pending => Poll::Ready(true),
        Poll::Ready(other) => panic!("expected Pending on silent stream, got {other:?}"),
    })
    .await;
    assert!(pending);
    // Request H3_REQUEST_CANCELLED (0x10c) while the read is pending, then drop.
    stock_recv.stop_sending(Code::H3_REQUEST_CANCELLED.value());
    // Because the handle is trapped inside the future, peer still sees nothing before drop!
    assert!(
        timeout(Duration::from_millis(25), s_send_stock.stopped())
            .await
            .is_err(),
        "stock h3-quinn fails to transmit STOP_SENDING while read is pending"
    );
    drop(stock_recv);

    let stock_peer_code = timeout(TEST_TIMEOUT, s_send_stock.stopped())
        .await
        .expect("peer observed drop stop")
        .expect("stopped ok");
    assert_eq!(
        stock_peer_code,
        Some(noq::VarInt::from_u32(0)),
        "negative control must reproduce the lab's code-zero failure"
    );

    // --- 2. Shaman h3_noq::RecvStream transmits H3_REQUEST_CANCELLED (0x10c) IMMEDIATELY ---
    let (mut c_send_fixed, c_recv_fixed) = client_conn.open_bi().await.expect("open fixed stream");
    c_send_fixed.write_all(b"hi").await.expect("trigger accept");
    let (s_send_fixed, mut s_recv_fixed) =
        server_conn.accept_bi().await.expect("accept fixed stream");
    let _ = s_recv_fixed.read_chunk(16).await.expect("read trigger");

    let mut fixed_recv = h3_noq::RecvStream::new_bidi(c_recv_fixed);
    let pending = std::future::poll_fn(|cx| match fixed_recv.poll_data(cx) {
        Poll::Pending => Poll::Ready(true),
        Poll::Ready(other) => panic!("expected Pending on silent stream, got {other:?}"),
    })
    .await;
    assert!(pending);

    // Call stop_sending(H3_REQUEST_CANCELLED) WITHOUT even dropping `fixed_recv` yet!
    fixed_recv.stop_sending(Code::H3_REQUEST_CANCELLED.value());
    let fixed_peer_code = timeout(TEST_TIMEOUT, s_send_fixed.stopped())
        .await
        .expect("peer immediately observed STOP_SENDING during pending read")
        .expect("stopped ok");
    assert_eq!(
        fixed_peer_code,
        Some(noq::VarInt::from_u64(Code::H3_REQUEST_CANCELLED.value()).unwrap()),
        "h3_noq::RecvStream must emit immediate H3_REQUEST_CANCELLED (0x10c)"
    );
    drop(fixed_recv);

    // --- 3. Dropping unfinished bidi h3_noq::RecvStream without explicit stop also sends 0x10c ---
    let (mut c_send_drop, c_recv_drop) = client_conn.open_bi().await.expect("open drop stream");
    c_send_drop.write_all(b"hi").await.expect("trigger accept");
    let (s_send_drop, mut s_recv_drop) = server_conn.accept_bi().await.expect("accept drop stream");
    let _ = s_recv_drop.read_chunk(16).await.expect("read trigger");

    let mut drop_recv = h3_noq::RecvStream::new_bidi(c_recv_drop);
    let _ = std::future::poll_fn(|cx| match drop_recv.poll_data(cx) {
        Poll::Pending => Poll::Ready(()),
        Poll::Ready(other) => panic!("expected Pending, got {other:?}"),
    })
    .await;
    drop(drop_recv);

    let drop_peer_code = timeout(TEST_TIMEOUT, s_send_drop.stopped())
        .await
        .expect("peer observed drop stop")
        .expect("stopped ok");
    assert_eq!(
        drop_peer_code,
        Some(noq::VarInt::from_u64(Code::H3_REQUEST_CANCELLED.value()).unwrap()),
        "dropping unfinished bidi h3_noq::RecvStream must emit H3_REQUEST_CANCELLED (0x10c), never code 0"
    );

    client_conn.close(noq::VarInt::from_u32(0), b"done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_sse_ndjson_and_partial_uploads_without_whole_body_buffering() {
    let limits = H3Limits::default();
    let sse_gate = Arc::new(Notify::new());
    let ndjson_gate = Arc::new(Notify::new());

    let sse_gate_srv = Arc::clone(&sse_gate);
    let ndjson_gate_srv = Arc::clone(&ndjson_gate);

    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(limits, limits, 2, None, None, move |req| {
            let sse_gate = Arc::clone(&sse_gate_srv);
            let ndjson_gate = Arc::clone(&ndjson_gate_srv);
            async move {
                match req.uri().path() {
                    "/sse" => {
                        let (tx, rx) = mpsc::channel(2);
                        tokio::spawn(async move {
                            for idx in 1..=3u32 {
                                let event = format!("data: event-{idx}\n\n");
                                if tx.send(Ok(Frame::data(Bytes::from(event)))).await.is_err() {
                                    return;
                                }
                                // Wait for client acknowledgement before producing next event:
                                // proves zero whole-body buffering.
                                sse_gate.notified().await;
                            }
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/ndjson" => {
                        let (tx, rx) = mpsc::channel(2);
                        tokio::spawn(async move {
                            for rev in 1..=3u32 {
                                let line = format!("{{\"rev\":{rev}}}\n");
                                if tx.send(Ok(Frame::data(Bytes::from(line)))).await.is_err() {
                                    return;
                                }
                                ndjson_gate.notified().await;
                            }
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/x-ndjson")
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/duplex-echo" => {
                        // Independent bidirectional streaming: immediately return 200 OK headers
                        // and echo each uploaded chunk back BEFORE the client finishes uploading!
                        let mut req_body = req.into_body();
                        let (tx, rx) = mpsc::channel(4);
                        tokio::spawn(async move {
                            while let Some(frame) = req_body.frame().await {
                                match frame {
                                    Ok(frame) => {
                                        if let Ok(data) = frame.into_data() {
                                            let mut echoed = Vec::with_capacity(data.len() + 5);
                                            echoed.extend_from_slice(b"echo:");
                                            echoed.extend_from_slice(&data);
                                            if tx
                                                .send(Ok(Frame::data(Bytes::from(echoed))))
                                                .await
                                                .is_err()
                                            {
                                                return;
                                            }
                                        }
                                    }
                                    Err(_) => return,
                                }
                            }
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    _ => Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(empty_body())
                        .unwrap()),
                }
            }
        })
        .await;

    // 1. SSE: each event arrives BEFORE the server even generates the next one.
    let sse_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/sse", Empty::<Bytes>::new())),
    )
    .await
    .expect("sse response headers")
    .expect("sse ok");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_body = sse_resp.into_body();
    for idx in 1..=3u32 {
        let frame = timeout(TEST_TIMEOUT, sse_body.frame())
            .await
            .expect("sse chunk arrived")
            .expect("some frame")
            .expect("ok frame");
        let chunk = frame.into_data().expect("data frame");
        assert_eq!(chunk, Bytes::from(format!("data: event-{idx}\n\n")));
        sse_gate.notify_one();
    }
    assert!(
        timeout(TEST_TIMEOUT, sse_body.frame())
            .await
            .unwrap()
            .is_none()
    );

    // 2. NDJSON: each line arrives BEFORE the server produces the next revision.
    let ndjson_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/ndjson", Empty::<Bytes>::new())),
    )
    .await
    .expect("ndjson response headers")
    .expect("ndjson ok");
    assert_eq!(ndjson_resp.status(), StatusCode::OK);
    let mut ndjson_body = ndjson_resp.into_body();
    for rev in 1..=3u32 {
        let frame = timeout(TEST_TIMEOUT, ndjson_body.frame())
            .await
            .expect("ndjson chunk arrived")
            .expect("some frame")
            .expect("ok frame");
        let chunk = frame.into_data().expect("data frame");
        assert_eq!(chunk, Bytes::from(format!("{{\"rev\":{rev}}}\n")));
        ndjson_gate.notify_one();
    }
    assert!(
        timeout(TEST_TIMEOUT, ndjson_body.frame())
            .await
            .unwrap()
            .is_none()
    );

    // 3. Partial full-duplex upload: upload part-1, read server's echo of part-1 BEFORE sending part-2!
    let (upload_tx, upload_rx) = mpsc::channel::<Result<Frame<Bytes>, TestBodyError>>(2);
    let upload_body = ChannelBody::boxed(upload_rx, None);
    let duplex_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::POST, "/duplex-echo", upload_body)),
    )
    .await
    .expect("duplex response headers arrived before upload finished")
    .expect("duplex ok");
    assert_eq!(duplex_resp.status(), StatusCode::OK);
    let mut duplex_body = duplex_resp.into_body();

    upload_tx
        .send(Ok(Frame::data(Bytes::from_static(b"part-1"))))
        .await
        .unwrap();
    let echo1 = timeout(TEST_TIMEOUT, duplex_body.frame())
        .await
        .expect("part-1 echoed while upload still open")
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(echo1, Bytes::from_static(b"echo:part-1"));

    upload_tx
        .send(Ok(Frame::data(Bytes::from_static(b"part-2"))))
        .await
        .unwrap();
    let echo2 = timeout(TEST_TIMEOUT, duplex_body.frame())
        .await
        .expect("part-2 echoed")
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(echo2, Bytes::from_static(b"echo:part-2"));

    // Finish upload -> server sees EOF and finishes response cleanly.
    drop(upload_tx);
    assert!(
        timeout(TEST_TIMEOUT, duplex_body.frame())
            .await
            .unwrap()
            .is_none()
    );

    server_handle.shutdown().await.unwrap();
    drop(client);
    let _ = timeout(TEST_TIMEOUT, server_task).await.unwrap();
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_and_response_trailers_stream_cleanly() {
    let limits = H3Limits::default();
    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(limits, limits, 3, None, None, move |req| async move {
            let mut req_body = req.into_body();
            let mut collected = Vec::new();
            let mut req_trailers = None;
            while let Some(frame) = req_body.frame().await {
                let frame = frame.expect("request frame ok");
                match frame.into_data() {
                    Ok(chunk) => collected.extend_from_slice(&chunk),
                    Err(frame) => {
                        if let Ok(t) = frame.into_trailers() {
                            req_trailers = Some(t);
                        }
                    }
                }
            }
            let req_trailers = req_trailers.expect("server received request trailers");
            let checksum = req_trailers
                .get("x-client-checksum")
                .expect("client checksum trailer")
                .to_str()
                .unwrap()
                .to_string();
            let seq = req_trailers
                .get("x-client-seq")
                .expect("client seq trailer")
                .to_str()
                .unwrap()
                .to_string();

            let (tx, rx) = mpsc::channel(4);
            tokio::spawn(async move {
                let _ = tx.send(Ok(Frame::data(Bytes::from(collected)))).await;
                let _ = tx
                    .send(Ok(Frame::data(Bytes::from(format!("|{checksum}:{seq}")))))
                    .await;
                let mut resp_trailers = HeaderMap::new();
                resp_trailers.insert("x-server-digest", HeaderValue::from_static("verified"));
                resp_trailers.insert("x-server-status", HeaderValue::from_static("ok"));
                let _ = tx.send(Ok(Frame::trailers(resp_trailers))).await;
            });

            Ok(Response::builder()
                .status(StatusCode::OK)
                .body(ChannelBody::boxed(rx, None))
                .unwrap())
        })
        .await;

    let (tx, rx) = mpsc::channel(4);
    tx.send(Ok(Frame::data(Bytes::from_static(b"hello-"))))
        .await
        .unwrap();
    tx.send(Ok(Frame::data(Bytes::from_static(b"trailers"))))
        .await
        .unwrap();
    let mut client_trailers = HeaderMap::new();
    client_trailers.insert("x-client-checksum", HeaderValue::from_static("blake3-demo"));
    client_trailers.insert("x-client-seq", HeaderValue::from_static("42"));
    tx.send(Ok(Frame::trailers(client_trailers))).await.unwrap();
    drop(tx);

    let resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::POST,
            "/trailers",
            ChannelBody::boxed(rx, None),
        )),
    )
    .await
    .expect("response headers")
    .expect("response ok");
    assert_eq!(resp.status(), StatusCode::OK);

    let (body_bytes, resp_trailers) =
        timeout(TEST_TIMEOUT, collect_response_parts(resp.into_body()))
            .await
            .expect("body collected")
            .expect("body ok");
    assert_eq!(body_bytes, b"hello-trailers|blake3-demo:42");
    let resp_trailers = resp_trailers.expect("client received response trailers");
    assert_eq!(resp_trailers.get("x-server-digest").unwrap(), "verified");
    assert_eq!(resp_trailers.get("x-server-status").unwrap(), "ok");

    server_handle.shutdown().await.unwrap();
    drop(client);
    let _ = timeout(TEST_TIMEOUT, server_task).await.unwrap();
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounds_enforce_max_headers_streams_flow_control_and_backpressure() {
    let limits = H3Limits::default()
        .with_max_field_section_size(512)
        .with_max_concurrent_bidi_streams(2)
        .with_stream_receive_window(16 * 1024)
        .with_connection_receive_window(32 * 1024)
        .with_send_window(32 * 1024)
        .with_max_frame_chunk_bytes(4 * 1024)
        .with_max_pending_request_resolutions(2)
        .with_header_read_timeout(Some(Duration::from_millis(60)));

    let hold_gate = Arc::new(Notify::new());
    let hold_gate_srv = Arc::clone(&hold_gate);
    let produced_bytes = Arc::new(AtomicUsize::new(0));
    let produced_bytes_srv = Arc::clone(&produced_bytes);

    let (server_obs_tx, mut server_obs_rx) = mpsc::channel(32);

    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(limits, limits, 4, None, Some(server_obs_tx), move |req| {
            let hold_gate = Arc::clone(&hold_gate_srv);
            let produced_bytes = Arc::clone(&produced_bytes_srv);
            async move {
                match req.uri().path() {
                    "/health" => Ok(Response::builder()
                        .status(StatusCode::OK)
                        .body(full_body("ok"))
                        .unwrap()),
                    "/big-response-header" => Ok(Response::builder()
                        .status(StatusCode::OK)
                        .header("x-oversized", "A".repeat(1024))
                        .body(full_body("too-big"))
                        .unwrap()),
                    "/hold" => {
                        let (tx, rx) = mpsc::channel(1);
                        tokio::spawn(async move {
                            hold_gate.notified().await;
                            let _ = tx
                                .send(Ok(Frame::data(Bytes::from_static(b"released"))))
                                .await;
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/bulk" => {
                        let (tx, rx) = mpsc::channel(1);
                        tokio::spawn(async move {
                            // 256 KiB total in 4 KiB chunks (16x the 16 KiB stream window).
                            for chunk_idx in 0..64u8 {
                                let payload = Bytes::from(vec![chunk_idx; 4 * 1024]);
                                if tx.send(Ok(Frame::data(payload))).await.is_err() {
                                    return;
                                }
                                produced_bytes.fetch_add(4 * 1024, Ordering::SeqCst);
                            }
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    _ => Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(empty_body())
                        .unwrap()),
                }
            }
        })
        .await;

    // Warm up SETTINGS exchange with a health request.
    let health = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/health", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap();
    let (health_bytes, _) = collect_response_parts(health.into_body()).await.unwrap();
    assert_eq!(health_bytes, b"ok");

    // 1. Oversized request header (> 512 bytes) is rejected without breaking the connection.
    let big_req = Request::builder()
        .method(Method::GET)
        .uri(format!("https://{SERVING_IDENTITY_NAME}/health"))
        .header("x-huge", "B".repeat(1024))
        .body(Empty::<Bytes>::new())
        .unwrap();
    match timeout(TEST_TIMEOUT, client.send_request(big_req))
        .await
        .unwrap()
    {
        Err(H3ClientError::Stream(h3::error::StreamError::HeaderTooBig { .. })) => {}
        Ok(resp) => assert_eq!(resp.status(), StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE),
        Err(other) => panic!("unexpected error for oversized request header: {other}"),
    }

    // 2. Oversized response header (> 512 bytes) is rejected cleanly; connection stays usable.
    let big_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::GET,
            "/big-response-header",
            Empty::<Bytes>::new(),
        )),
    )
    .await
    .unwrap();
    assert!(
        big_resp.is_err(),
        "oversized response header must be rejected"
    );

    // 3. Stream concurrency bound (max_concurrent_bidi_streams = 2):
    //    2 live streams saturate credit; 3rd blocks until one finishes.
    let hold1 = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/hold", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap();
    let hold2 = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/hold", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap();

    let blocked_third = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .send_request(h3_request(Method::GET, "/health", Empty::<Bytes>::new()))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        !blocked_third.is_finished(),
        "3rd concurrent request must be bounded by max_concurrent_bidi_streams = 2"
    );

    hold_gate.notify_waiters();
    let (b1, _) = collect_response_parts(hold1.into_body()).await.unwrap();
    let (b2, _) = collect_response_parts(hold2.into_body()).await.unwrap();
    assert_eq!(b1, b"released");
    assert_eq!(b2, b"released");

    let third_resp = timeout(TEST_TIMEOUT, blocked_third)
        .await
        .expect("3rd request unblocked after stream credit returned")
        .unwrap()
        .unwrap();
    let (b3, _) = collect_response_parts(third_resp.into_body())
        .await
        .unwrap();
    assert_eq!(b3, b"ok");

    // 4. Flow-control backpressure: 256 KiB response against 16 KiB stream window stalls producer
    //    while unread, then streams all 256 KiB cleanly once read.
    let bulk_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/bulk", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    let produced_while_paused = produced_bytes.load(Ordering::SeqCst);
    assert!(
        produced_while_paused < 256 * 1024,
        "backpressure must stall producer well below 256 KiB (produced {produced_while_paused})"
    );

    let (bulk_data, _) = timeout(TEST_TIMEOUT, collect_response_parts(bulk_resp.into_body()))
        .await
        .expect("bulk stream finished once drained")
        .unwrap();
    assert_eq!(bulk_data.len(), 256 * 1024);
    for chunk_idx in 0..64usize {
        let slice = &bulk_data[chunk_idx * 4096..(chunk_idx + 1) * 4096];
        assert!(slice.iter().all(|&b| b == chunk_idx as u8));
    }

    // 5. Server header_read_timeout bounds stalled raw bidi stream without stalling health requests.
    let (_raw_send, mut raw_recv) = client
        .quic_connection()
        .open_bi()
        .await
        .expect("raw bidi stream");
    let health_during_stall = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/health", Empty::<Bytes>::new())),
    )
    .await
    .expect("health succeeds while raw stream stalls")
    .unwrap();
    let (hb, _) = collect_response_parts(health_during_stall.into_body())
        .await
        .unwrap();
    assert_eq!(hb, b"ok");

    // The stalled raw stream must be reset with H3_REQUEST_CANCELLED (not empty FIN), and the
    // server observer must record the header timeout without closing the connection.
    let raw_reset = timeout(TEST_TIMEOUT, raw_recv.read_chunk(16))
        .await
        .expect("stalled raw stream timed out");
    assert_eq!(
        raw_reset,
        Err(noq::ReadError::Reset(
            noq::VarInt::from_u64(Code::H3_REQUEST_CANCELLED.value()).unwrap()
        ))
    );
    let saw_header_timeout = timeout(TEST_TIMEOUT, async {
        while let Some(ev) = server_obs_rx.recv().await {
            if matches!(ev, H3StreamEvent::HeaderResolutionFailed { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .expect("header timeout event arrived");
    assert!(saw_header_timeout);

    server_handle.shutdown().await.unwrap();
    drop(client);
    let _ = timeout(TEST_TIMEOUT, server_task).await.unwrap();
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn immediate_cancellation_during_pending_read_restores_credit_exits_producers_and_preserves_siblings()
 {
    let limits = H3Limits::default()
        .with_max_concurrent_bidi_streams(3)
        .with_stream_receive_window(16 * 1024)
        .with_connection_receive_window(32 * 1024)
        .with_send_window(32 * 1024)
        .with_max_frame_chunk_bytes(4 * 1024);

    let (silent_guard, silent_exited, silent_notify) = DropSignal::pair();
    let (flood_guard, flood_exited, flood_notify) = DropSignal::pair();
    let silent_guard = Arc::new(std::sync::Mutex::new(Some(silent_guard)));
    let flood_guard = Arc::new(std::sync::Mutex::new(Some(flood_guard)));

    let (sibling_tx, sibling_rx) = mpsc::channel::<Result<Frame<Bytes>, TestBodyError>>(16);
    let sibling_rx = Arc::new(std::sync::Mutex::new(Some(sibling_rx)));

    let (server_obs_tx, mut server_obs_rx) = mpsc::channel(64);

    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(limits, limits, 5, None, Some(server_obs_tx), move |req| {
            let silent_guard = Arc::clone(&silent_guard);
            let flood_guard = Arc::clone(&flood_guard);
            let sibling_rx = Arc::clone(&sibling_rx);
            async move {
                match req.uri().path() {
                    "/sibling-ndjson" => {
                        let rx = sibling_rx.lock().unwrap().take().expect("sibling rx once");
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/x-ndjson")
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/silent-sse" => {
                        let guard = silent_guard.lock().unwrap().take().expect("silent guard");
                        let (_never_tx, rx) = mpsc::channel(1);
                        // Keep `_never_tx` alive inside a task until `rx` is dropped by cancellation.
                        tokio::spawn(async move {
                            let _guard = guard;
                            _never_tx.closed().await;
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/flood" => {
                        let guard = flood_guard.lock().unwrap().take().expect("flood guard");
                        let (tx, rx) = mpsc::channel(1);
                        tokio::spawn(async move {
                            let _guard = guard;
                            let chunk = Bytes::from(vec![0x5Au8; 4 * 1024]);
                            loop {
                                if tx.send(Ok(Frame::data(chunk.clone()))).await.is_err() {
                                    return;
                                }
                            }
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/download-128k" => {
                        let (tx, rx) = mpsc::channel(2);
                        tokio::spawn(async move {
                            for i in 0..32u8 {
                                if tx
                                    .send(Ok(Frame::data(Bytes::from(vec![i; 4 * 1024]))))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/health" => Ok(Response::builder()
                        .status(StatusCode::OK)
                        .body(full_body("ok"))
                        .unwrap()),
                    _ => Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(empty_body())
                        .unwrap()),
                }
            }
        })
        .await;

    // 1. Open sibling NDJSON stream (slot 1 of 3) and read revision 1.
    let sibling_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::GET,
            "/sibling-ndjson",
            Empty::<Bytes>::new(),
        )),
    )
    .await
    .unwrap()
    .unwrap();
    let mut sibling_body = sibling_resp.into_body();
    sibling_tx
        .send(Ok(Frame::data(Bytes::from_static(b"{\"rev\":1}\n"))))
        .await
        .unwrap();
    let rev1 = timeout(TEST_TIMEOUT, sibling_body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(rev1, Bytes::from_static(b"{\"rev\":1}\n"));

    // 2. Open silent SSE stream A (slot 2 of 3) and park in a pending read.
    let silent_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::GET,
            "/silent-sse",
            Empty::<Bytes>::new(),
        )),
    )
    .await
    .unwrap()
    .unwrap();
    let mut silent_body = silent_resp.into_body();
    let silent_id = silent_body.stream_id();
    assert!(
        timeout(Duration::from_millis(20), silent_body.frame())
            .await
            .is_err(),
        "silent SSE stream must be parked in a pending read"
    );

    // 3. Open backpressured flood stream B (slot 3 of 3) and do NOT read from it,
    //    filling its 16 KiB stream receive window and saturating all 3 bidi stream slots.
    let flood_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/flood", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap();
    let flood_body = flood_resp.into_body();
    let flood_id = flood_body.stream_id();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 4. Confirm 4th concurrent request is blocked by the 3-stream credit limit.
    let blocked_health = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .send_request(h3_request(Method::GET, "/health", Empty::<Bytes>::new()))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert!(
        !blocked_health.is_finished(),
        "4th stream must be blocked while all 3 bidi slots are occupied"
    );

    // 5. Cancel silent stream A explicitly during its pending read AND drop backpressured stream B!
    silent_body.cancel();
    drop(silent_body);
    drop(flood_body);

    // 6. Assert BOTH producers exit immediately.
    wait_for_flag(&silent_exited, &silent_notify).await;
    wait_for_flag(&flood_exited, &flood_notify).await;

    // 7. Assert server observed peer-visible H3_REQUEST_CANCELLED (0x10c) for BOTH streams.
    let mut saw_silent_cancel = false;
    let mut saw_flood_cancel = false;
    timeout(TEST_TIMEOUT, async {
        while !(saw_silent_cancel && saw_flood_cancel) {
            let ev = server_obs_rx.recv().await.expect("observer still open");
            if let H3StreamEvent::PeerStoppedSending { stream_id, code } = ev {
                if stream_id == silent_id {
                    assert_eq!(code, Code::H3_REQUEST_CANCELLED);
                    saw_silent_cancel = true;
                } else if stream_id == flood_id {
                    assert_eq!(code, Code::H3_REQUEST_CANCELLED);
                    saw_flood_cancel = true;
                }
            }
        }
    })
    .await
    .expect("server observed H3_REQUEST_CANCELLED on both cancelled streams");

    // 8. Assert restored stream credit: blocked 4th request unblocks and succeeds immediately.
    let unblocked_resp = timeout(TEST_TIMEOUT, blocked_health)
        .await
        .expect("blocked health request unblocked")
        .unwrap()
        .unwrap();
    let (hb, _) = collect_response_parts(unblocked_resp.into_body())
        .await
        .unwrap();
    assert_eq!(hb, b"ok");

    // 9. Assert restored byte credit: a 128 KiB download (4x the 32 KiB connection receive window)
    //    streams to completion with zero stalling.
    let dl_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::GET,
            "/download-128k",
            Empty::<Bytes>::new(),
        )),
    )
    .await
    .unwrap()
    .unwrap();
    let (dl_bytes, _) = timeout(TEST_TIMEOUT, collect_response_parts(dl_resp.into_body()))
        .await
        .expect("128 KiB download completed with restored byte credit")
        .unwrap();
    assert_eq!(dl_bytes.len(), 128 * 1024);

    // 10. Assert sibling NDJSON stream kept progressing cleanly across cancellations.
    for rev in 2..=4u32 {
        let line = format!("{{\"rev\":{rev}}}\n");
        sibling_tx
            .send(Ok(Frame::data(Bytes::from(line.clone()))))
            .await
            .unwrap();
        let got = timeout(TEST_TIMEOUT, sibling_body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap();
        assert_eq!(got, Bytes::from(line));
    }
    drop(sibling_tx);
    assert!(
        timeout(TEST_TIMEOUT, sibling_body.frame())
            .await
            .unwrap()
            .is_none()
    );

    server_handle.shutdown().await.unwrap();
    drop(client);
    let _ = timeout(TEST_TIMEOUT, server_task).await.unwrap();
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unfinished_send_reset_on_client_upload_cancel_and_server_abort() {
    let limits = H3Limits::default();
    let (client_obs_tx, mut client_obs_rx) = mpsc::channel(32);

    let (server_chunk1_tx, server_chunk1_rx) = tokio::sync::oneshot::channel::<Bytes>();
    let (server_upload_err_tx, server_upload_err_rx) =
        tokio::sync::oneshot::channel::<H3BodyError>();
    let server_chunk1_tx = Arc::new(std::sync::Mutex::new(Some(server_chunk1_tx)));
    let server_upload_err_tx = Arc::new(std::sync::Mutex::new(Some(server_upload_err_tx)));
    let midstream_abort_gate = Arc::new(Notify::new());
    let midstream_abort_gate_srv = Arc::clone(&midstream_abort_gate);
    let (preheader_handler_guard, preheader_handler_exited, preheader_handler_notify) =
        DropSignal::pair();
    let preheader_handler_guard = Arc::new(std::sync::Mutex::new(Some(preheader_handler_guard)));
    let preheader_entered = Arc::new(Notify::new());
    let preheader_entered_srv = Arc::clone(&preheader_entered);

    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(limits, limits, 6, Some(client_obs_tx), None, move |req| {
            let server_chunk1_tx = Arc::clone(&server_chunk1_tx);
            let server_upload_err_tx = Arc::clone(&server_upload_err_tx);
            let midstream_abort_gate = Arc::clone(&midstream_abort_gate_srv);
            let preheader_handler_guard = Arc::clone(&preheader_handler_guard);
            let preheader_entered = Arc::clone(&preheader_entered_srv);
            async move {
                match req.uri().path() {
                    "/upload-expect-reset" => {
                        // Spawn the request-body reader independently (as a streaming /
                        // full-duplex handler does) so we directly observe the client's
                        // RESET_STREAM(H3_REQUEST_CANCELLED) on the unfinished upload even
                        // while response headers are open.
                        let mut body = req.into_body();
                        let chunk1_tx = server_chunk1_tx.lock().unwrap().take();
                        let err_tx = server_upload_err_tx.lock().unwrap().take();
                        tokio::spawn(async move {
                            let first = body
                                .frame()
                                .await
                                .expect("first frame")
                                .expect("first frame ok")
                                .into_data()
                                .expect("data");
                            if let Some(tx) = chunk1_tx {
                                let _ = tx.send(first);
                            }
                            let second = body.frame().await;
                            match second {
                                Some(Err(err)) => {
                                    if let Some(tx) = err_tx {
                                        let _ = tx.send(err);
                                    }
                                }
                                other => panic!(
                                    "expected H3_REQUEST_CANCELLED on aborted upload, got {other:?}"
                                ),
                            }
                        });
                        let (_never_tx, rx) = mpsc::channel(1);
                        tokio::spawn(async move {
                            _never_tx.closed().await;
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/reject-early" => {
                        let mut body = req.into_body();
                        let _first = body.frame().await;
                        // Drop request body before EOF -> immediately emits STOP_SENDING(0x10c)!
                        drop(body);
                        Ok(Response::builder()
                            .status(StatusCode::PAYLOAD_TOO_LARGE)
                            .body(full_body("too-large"))
                            .unwrap())
                    }
                    "/server-midstream-abort" => {
                        let (tx, rx) = mpsc::channel(2);
                        tokio::spawn(async move {
                            let _ = tx
                                .send(Ok(Frame::data(Bytes::from_static(b"partial-resp"))))
                                .await;
                            midstream_abort_gate.notified().await;
                            let _ = tx.send(Err(TestBodyError("producer failed"))).await;
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/preheader-cancel" => {
                        let _guard = preheader_handler_guard
                            .lock()
                            .unwrap()
                            .take()
                            .expect("preheader guard");
                        preheader_entered.notify_one();
                        std::future::pending::<()>().await;
                        unreachable!()
                    }
                    "/health" => Ok(Response::builder()
                        .status(StatusCode::OK)
                        .body(full_body("ok"))
                        .unwrap()),
                    _ => Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(empty_body())
                        .unwrap()),
                }
            }
        })
        .await;

    // 1. Client cancels an unfinished streaming upload while holding H3ResponseBody:
    //    server MUST observe RESET_STREAM(H3_REQUEST_CANCELLED), NOT clean FIN, and upload
    //    producer MUST exit immediately.
    let (upload_guard, upload_exited, upload_notify) = DropSignal::pair();
    let (up_tx, up_rx) = mpsc::channel::<Result<Frame<Bytes>, TestBodyError>>(2);
    up_tx
        .send(Ok(Frame::data(Bytes::from_static(b"chunk-1"))))
        .await
        .unwrap();
    let mut upload_resp_body = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::POST,
            "/upload-expect-reset",
            ChannelBody::boxed(up_rx, Some(upload_guard)),
        )),
    )
    .await
    .expect("upload response headers arrived")
    .expect("upload response ok")
    .into_body();

    let got_chunk1 = timeout(TEST_TIMEOUT, server_chunk1_rx)
        .await
        .expect("server read chunk-1")
        .unwrap();
    assert_eq!(got_chunk1, Bytes::from_static(b"chunk-1"));

    // Cancel while upload is unfinished (`up_tx` still open) and response read is pending.
    assert!(
        timeout(Duration::from_millis(20), upload_resp_body.frame())
            .await
            .is_err()
    );
    upload_resp_body.cancel();
    drop(upload_resp_body);

    let server_err = timeout(TEST_TIMEOUT, server_upload_err_rx)
        .await
        .expect("server observed upload reset")
        .unwrap();
    assert_eq!(
        server_err.remote_error_code(),
        Some(Code::H3_REQUEST_CANCELLED),
        "unfinished upload cancel must send RESET_STREAM(H3_REQUEST_CANCELLED), not FIN"
    );
    wait_for_flag(&upload_exited, &upload_notify).await;
    drop(up_tx);

    // 2. Server drops unfinished request body early (413): client receives 413 cleanly AND
    //    its upload producer wakes and exits immediately with peer-visible H3_REQUEST_CANCELLED.
    let (early_guard, early_exited, early_notify) = DropSignal::pair();
    let (early_tx, early_rx) = mpsc::channel::<Result<Frame<Bytes>, TestBodyError>>(2);
    early_tx
        .send(Ok(Frame::data(Bytes::from_static(b"first-slice"))))
        .await
        .unwrap();
    let early_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::POST,
            "/reject-early",
            ChannelBody::boxed(early_rx, Some(early_guard)),
        )),
    )
    .await
    .expect("413 response arrived")
    .expect("413 response ok");
    assert_eq!(early_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let (early_bytes, _) = collect_response_parts(early_resp.into_body())
        .await
        .unwrap();
    assert_eq!(early_bytes, b"too-large");

    wait_for_flag(&early_exited, &early_notify).await;
    let saw_client_peer_stop = timeout(TEST_TIMEOUT, async {
        while let Some(ev) = client_obs_rx.recv().await {
            if matches!(
                ev,
                H3StreamEvent::PeerStoppedSending {
                    code,
                    ..
                } if code == Code::H3_REQUEST_CANCELLED
            ) {
                return true;
            }
        }
        false
    })
    .await
    .expect("client observed server STOP_SENDING(H3_REQUEST_CANCELLED)");
    assert!(saw_client_peer_stop);
    drop(early_tx);

    // 3. Server response body fails mid-stream -> unfinished send resets with H3_REQUEST_CANCELLED
    //    so client gets an explicit error rather than a silent truncated EOF.
    let abort_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::GET,
            "/server-midstream-abort",
            Empty::<Bytes>::new(),
        )),
    )
    .await
    .unwrap()
    .unwrap();
    let mut abort_body = abort_resp.into_body();
    let partial = timeout(TEST_TIMEOUT, abort_body.frame())
        .await
        .unwrap()
        .expect("partial frame present")
        .expect("partial frame ok")
        .into_data()
        .expect("partial data");
    assert_eq!(partial, Bytes::from_static(b"partial-resp"));
    midstream_abort_gate.notify_one();

    let abort_err = timeout(TEST_TIMEOUT, abort_body.frame())
        .await
        .unwrap()
        .expect("reset error frame present")
        .expect_err("mid-stream server abort must surface error, not clean EOF");
    assert_eq!(
        abort_err.remote_error_code(),
        Some(Code::H3_REQUEST_CANCELLED),
        "mid-stream server abort must reset with H3_REQUEST_CANCELLED"
    );

    // 4. Aborting a client request BEFORE response headers arrive immediately cancels BOTH the
    //    server handler (via STOP_SENDING(0x10c)) and the client's unfinished upload producer.
    let (pre_up_guard, pre_up_exited, pre_up_notify) = DropSignal::pair();
    let (_pre_up_tx, pre_up_rx) = mpsc::channel::<Result<Frame<Bytes>, TestBodyError>>(2);
    let pre_fut = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .send_request(h3_request(
                    Method::POST,
                    "/preheader-cancel",
                    ChannelBody::boxed(pre_up_rx, Some(pre_up_guard)),
                ))
                .await
        }
    });
    timeout(TEST_TIMEOUT, preheader_entered.notified())
        .await
        .expect("server entered pre-header handler");
    pre_fut.abort();
    let _ = pre_fut.await;
    wait_for_flag(&preheader_handler_exited, &preheader_handler_notify).await;
    wait_for_flag(&pre_up_exited, &pre_up_notify).await;

    // Connection remains completely healthy for subsequent requests.
    let ok_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/health", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap();
    let (ok_bytes, _) = collect_response_parts(ok_resp.into_body()).await.unwrap();
    assert_eq!(ok_bytes, b"ok");

    server_handle.shutdown().await.unwrap();
    drop(client);
    let _ = timeout(TEST_TIMEOUT, server_task).await.unwrap();
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peer_resets_with_distinct_codes_and_independent_control_driver() {
    let limits = H3Limits::default();
    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(limits, limits, 7, None, None, move |req| async move {
            match req.uri().path() {
                "/service-error" => Err(TestBodyError("internal handler failure")),
                "/health" => Ok(Response::builder()
                    .status(StatusCode::OK)
                    .body(full_body("ok"))
                    .unwrap()),
                _ => Ok(Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(empty_body())
                    .unwrap()),
            }
        })
        .await;

    // Handler returning Err resets the stream with H3_INTERNAL_ERROR (0x102).
    let err = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::GET,
            "/service-error",
            Empty::<Bytes>::new(),
        )),
    )
    .await
    .unwrap()
    .expect_err("service error must reset stream");
    assert_eq!(err.remote_error_code(), Some(Code::H3_INTERNAL_ERROR));

    // Sibling / subsequent request still succeeds.
    let ok_resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/health", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap();
    let (ok_bytes, _) = collect_response_parts(ok_resp.into_body()).await.unwrap();
    assert_eq!(ok_bytes, b"ok");

    // Client-initiated graceful GOAWAY shutdown drives cleanly through independent control drivers.
    timeout(TEST_TIMEOUT, client.shutdown())
        .await
        .expect("client GOAWAY sent")
        .expect("client shutdown ok");
    drop(client);

    timeout(TEST_TIMEOUT, server_task)
        .await
        .expect("server exited on client GOAWAY")
        .unwrap()
        .expect("server clean shutdown");
    let _ = timeout(TEST_TIMEOUT, client_driver)
        .await
        .expect("client driver exited cleanly");
    drop(server_handle);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graceful_server_goaway_shutdown_drains_inflight_and_rejects_new_streams() {
    let limits = H3Limits::default().with_graceful_shutdown_timeout(Duration::from_secs(2));
    let slow_started = Arc::new(Notify::new());
    let slow_release = Arc::new(Notify::new());

    let slow_started_srv = Arc::clone(&slow_started);
    let slow_release_srv = Arc::clone(&slow_release);

    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(limits, limits, 8, None, None, move |req| {
            let slow_started = Arc::clone(&slow_started_srv);
            let slow_release = Arc::clone(&slow_release_srv);
            async move {
                match req.uri().path() {
                    "/slow" => {
                        slow_started.notify_one();
                        slow_release.notified().await;
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(full_body("drained-cleanly"))
                            .unwrap())
                    }
                    "/after-goaway" => Ok(Response::builder()
                        .status(StatusCode::OK)
                        .body(full_body("should-not-run"))
                        .unwrap()),
                    _ => Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(empty_body())
                        .unwrap()),
                }
            }
        })
        .await;

    // Start an in-flight slow request and wait until server is inside the handler.
    let slow_task = tokio::spawn({
        let client = client.clone();
        async move {
            let resp = client
                .send_request(h3_request(Method::GET, "/slow", Empty::<Bytes>::new()))
                .await
                .expect("in-flight slow request succeeds across GOAWAY");
            collect_response_parts(resp.into_body())
                .await
                .expect("slow body drained")
                .0
        }
    });
    timeout(TEST_TIMEOUT, slow_started.notified())
        .await
        .expect("slow handler entered");

    // Initiate server graceful GOAWAY while `/slow` is still in flight.
    timeout(TEST_TIMEOUT, server_handle.shutdown())
        .await
        .expect("server GOAWAY sent")
        .expect("server shutdown ok");

    // Wait briefly for client control driver to process server's GOAWAY frame.
    tokio::time::sleep(Duration::from_millis(30)).await;

    // A new request after GOAWAY must be refused (either RemoteClosing locally or H3_REQUEST_REJECTED).
    let post_goaway = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(
            Method::GET,
            "/after-goaway",
            Empty::<Bytes>::new(),
        )),
    )
    .await
    .expect("post-GOAWAY request resolved promptly");
    assert!(
        post_goaway.is_err(),
        "new request after server GOAWAY must be rejected"
    );

    // Release the in-flight slow request -> it MUST finish cleanly, then server exits with 0 in-flight.
    slow_release.notify_one();
    let slow_bytes = timeout(TEST_TIMEOUT, slow_task)
        .await
        .expect("in-flight request finished")
        .unwrap();
    assert_eq!(slow_bytes, b"drained-cleanly");

    timeout(TEST_TIMEOUT, server_task)
        .await
        .expect("server finished draining and exited")
        .unwrap()
        .expect("server shutdown returned Ok");
    assert_eq!(server_handle.in_flight_requests(), 0);
    drop(client);
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abrupt_connection_close_terminates_active_streams_and_producers_promptly() {
    let limits = H3Limits::default();
    let (prod_guard, prod_exited, prod_notify) = DropSignal::pair();
    let prod_guard = Arc::new(std::sync::Mutex::new(Some(prod_guard)));

    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(limits, limits, 9, None, None, move |_req| {
            let prod_guard = Arc::clone(&prod_guard);
            async move {
                let guard = prod_guard.lock().unwrap().take().expect("prod guard");
                let (tx, rx) = mpsc::channel(1);
                tokio::spawn(async move {
                    let _guard = guard;
                    let _ = tx
                        .send(Ok(Frame::data(Bytes::from_static(b"data: tick\n\n"))))
                        .await;
                    tx.closed().await;
                });
                Ok(Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(ChannelBody::boxed(rx, None))
                    .unwrap())
            }
        })
        .await;

    let resp = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/sse", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap();
    let mut body = resp.into_body();
    let first = timeout(TEST_TIMEOUT, body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(first, Bytes::from_static(b"data: tick\n\n"));

    // Abruptly close the QUIC connection (simulating revocation / serving shutdown).
    server_handle.close(Code::H3_NO_ERROR, b"revoked");

    // Client stream reader must wake with an error (not hang), and server producer must exit.
    let next = timeout(TEST_TIMEOUT, body.frame())
        .await
        .expect("client stream woke after abrupt close");
    assert!(
        matches!(next, Some(Err(_))),
        "abrupt close must surface an error on unfinished stream, got {next:?}"
    );
    wait_for_flag(&prod_exited, &prod_notify).await;

    let _ = timeout(TEST_TIMEOUT, server_task).await.unwrap();
    drop(body);
    drop(client);
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_control_driver_advances_while_all_streams_stalled_and_stop_registry_cleans_up()
{
    let limits = H3Limits::default()
        .with_max_concurrent_bidi_streams(2)
        .with_stream_receive_window(16 * 1024)
        .with_connection_receive_window(32 * 1024)
        .with_send_window(32 * 1024)
        .with_max_frame_chunk_bytes(4 * 1024)
        .with_graceful_shutdown_timeout(Duration::from_secs(2));

    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(limits, limits, 10, None, None, move |req| async move {
            match req.uri().path() {
                "/silent" => {
                    let (_never_tx, rx) = mpsc::channel(1);
                    tokio::spawn(async move {
                        _never_tx.closed().await;
                    });
                    Ok(Response::builder()
                        .status(StatusCode::OK)
                        .body(ChannelBody::boxed(rx, None))
                        .unwrap())
                }
                "/flood" => {
                    let (tx, rx) = mpsc::channel(1);
                    tokio::spawn(async move {
                        let chunk = Bytes::from(vec![0xA5u8; 4 * 1024]);
                        loop {
                            if tx.send(Ok(Frame::data(chunk.clone()))).await.is_err() {
                                return;
                            }
                        }
                    });
                    Ok(Response::builder()
                        .status(StatusCode::OK)
                        .body(ChannelBody::boxed(rx, None))
                        .unwrap())
                }
                _ => Ok(Response::builder()
                    .status(StatusCode::OK)
                    .body(full_body("ok"))
                    .unwrap()),
            }
        })
        .await;

    // Occupy 100% of bidirectional stream slots: 1 silent pending read + 1 backpressured flood.
    let mut silent_body = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/silent", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap()
    .into_body();
    assert!(
        timeout(Duration::from_millis(20), silent_body.frame())
            .await
            .is_err()
    );

    let flood_body = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/flood", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap()
    .into_body();
    tokio::time::sleep(Duration::from_millis(40)).await;

    // While ALL bidirectional streams are parked/backpressured, the server initiates GOAWAY on
    // the control stream. The client's independent H3ClientDriver MUST process GOAWAY promptly
    // so new requests fail immediately without waiting on the stalled streams.
    timeout(TEST_TIMEOUT, server_handle.shutdown())
        .await
        .expect("server sent GOAWAY while all streams stalled")
        .unwrap();

    // Poll until the client control driver registers GOAWAY and refuses a new request immediately.
    timeout(TEST_TIMEOUT, async {
        loop {
            match timeout(
                Duration::from_millis(50),
                client.send_request(h3_request(Method::GET, "/after", Empty::<Bytes>::new())),
            )
            .await
            {
                Ok(Err(_)) => return,
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .expect("independent client control driver processed GOAWAY while streams were stalled");

    // Cancel both stalled streams -> server drains cleanly to 0 in-flight and zero leaked watchers.
    silent_body.cancel();
    drop(silent_body);
    drop(flood_body);

    timeout(TEST_TIMEOUT, server_task)
        .await
        .expect("server drained after stalled streams cancelled")
        .unwrap()
        .expect("server clean shutdown");
    assert_eq!(server_handle.in_flight_requests(), 0);
    assert_eq!(server_handle.unclaimed_stop_watchers(), 0);
    assert_eq!(client.unclaimed_stop_watchers(), 0);

    drop(client);
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graceful_goaway_drain_exits_promptly_without_lost_wakeup() {
    // Use a long graceful_shutdown_timeout (30s) paired with a tight 500ms assertion bound across
    // repeated shutdowns where the final in-flight request completes right around `shutdown()`,
    // catching any lost-wakeup race between task completion and drain polling.
    let limits = H3Limits::default().with_graceful_shutdown_timeout(Duration::from_secs(30));

    for round in 0..15u8 {
        let release = Arc::new(Notify::new());
        let entered = Arc::new(Notify::new());
        let release_srv = Arc::clone(&release);
        let entered_srv = Arc::clone(&entered);

        let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
            start_h3_pair(
                limits,
                limits,
                40u8.wrapping_add(round),
                None,
                None,
                move |_req| {
                    let release = Arc::clone(&release_srv);
                    let entered = Arc::clone(&entered_srv);
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(full_body("drained"))
                            .unwrap())
                    }
                },
            )
            .await;

        let req_task = tokio::spawn({
            let client = client.clone();
            async move {
                let resp = client
                    .send_request(h3_request(Method::GET, "/race", Empty::<Bytes>::new()))
                    .await
                    .expect("in-flight request completes across GOAWAY");
                let (bytes, _) = collect_response_parts(resp.into_body())
                    .await
                    .expect("body ok");
                assert_eq!(bytes, b"drained");
            }
        });

        timeout(TEST_TIMEOUT, entered.notified())
            .await
            .expect("handler entered");

        // Race releasing the last request with initiating graceful GOAWAY shutdown.
        let shutdown_fut = server_handle.shutdown();
        if round % 2 == 0 {
            release.notify_one();
            timeout(TEST_TIMEOUT, shutdown_fut)
                .await
                .expect("shutdown sent")
                .expect("shutdown ok");
        } else {
            let (shutdown_res, ()) = tokio::join!(shutdown_fut, async {
                tokio::task::yield_now().await;
                release.notify_one();
            });
            shutdown_res.expect("shutdown ok");
        }

        timeout(Duration::from_millis(500), req_task)
            .await
            .expect("in-flight request finished promptly")
            .unwrap();

        // Any lost wakeup here would hang for the full 30s graceful_shutdown_timeout.
        timeout(Duration::from_millis(500), server_task)
            .await
            .expect("server exited immediately upon final task completion (no lost wakeup)")
            .unwrap()
            .expect("server clean shutdown");
        assert_eq!(server_handle.in_flight_requests(), 0);

        drop(client);
        let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_write_send_stream_drop_under_flow_control_resets_without_h3_frame_error() {
    // 1. Direct `h3_noq` mid-frame drop check: queue a 12 KiB HTTP/3 HEADERS frame into a 2 KiB
    //    QUIC stream receive window (with the peer not draining the stream) so `SendStream::poll_ready`
    //    writes a partial prefix and stalls with `writing.is_some()`. Dropping the in-flight
    //    `send_request` future MUST emit `RESET_STREAM(H3_REQUEST_CANCELLED)`, never a truncated
    //    `FIN`.
    let tiny_window = H3Limits::default()
        .with_max_field_section_size(16 * 1024)
        .with_stream_receive_window(2048)
        .with_connection_receive_window(8192)
        .with_send_window(8192);
    let (_c_ep, c_quic, _s_ep, s_quic) = establish_quic_pair(tiny_window, tiny_window, 70).await;
    let c_h3 = h3_noq::Connection::new(c_quic.clone());
    let (mut c_driver, mut c_send_req) = h3::client::builder()
        .max_field_section_size(16 * 1024)
        .send_grease(false)
        .build::<_, _, Bytes>(c_h3)
        .await
        .expect("h3 client build");
    let driver_task = tokio::spawn(async move {
        let _ = std::future::poll_fn(|cx| c_driver.poll_close(cx)).await;
    });

    let huge_head = Request::builder()
        .method(Method::GET)
        .uri(format!("https://{SERVING_IDENTITY_NAME}/mid-write"))
        .header("x-pad", "M".repeat(12 * 1024))
        .body(())
        .unwrap();
    // Poll `send_request` until it stalls mid-HEADERS write (2 KiB window < 12 KiB HEADERS frame),
    // then drop the future so `h3_noq::SendStream::drop` runs with `wrote_any_bytes && writing.is_some()`.
    assert!(
        timeout(
            Duration::from_millis(30),
            c_send_req.send_request(huge_head)
        )
        .await
        .is_err(),
        "12 KiB HEADERS write must stall mid-frame under 2 KiB stream window"
    );

    // Server accepts the raw QUIC bidi stream and reads all delivered bytes; it MUST end with
    // `ReadError::Reset(H3_REQUEST_CANCELLED)`, NEVER `Ok(None)` (truncated FIN).
    let (mut s_send, mut s_recv) = timeout(TEST_TIMEOUT, s_quic.accept_bi())
        .await
        .expect("server accepted aborted stream")
        .expect("accept_bi ok");
    let mut partial_bytes = 0usize;
    let mut saw_reset = false;
    timeout(TEST_TIMEOUT, async {
        loop {
            match s_recv.read_chunk(usize::MAX).await {
                Ok(Some(chunk)) => partial_bytes += chunk.len(),
                Ok(None) => panic!("truncated mid-write drop must NOT send clean FIN"),
                Err(noq::ReadError::Reset(code)) => {
                    assert_eq!(code.into_inner(), Code::H3_REQUEST_CANCELLED.value());
                    saw_reset = true;
                    break;
                }
                Err(other) => panic!("unexpected peer read error: {other}"),
            }
        }
    })
    .await
    .expect("peer observed RESET_STREAM(H3_REQUEST_CANCELLED) on mid-write drop");
    assert!(saw_reset);
    assert!(
        partial_bytes < 12 * 1024,
        "reset must occur mid-frame before all 12 KiB were delivered (got {partial_bytes} bytes)"
    );
    let _ = s_send.reset(noq::VarInt::from_u32(0));
    drop(c_send_req);
    c_quic.close(noq::VarInt::from_u32(0), b"done");
    let _ = timeout(TEST_TIMEOUT, driver_task).await;

    // 2. End-to-end HTTP/3 check: cancel `H3Client::send_request` mid-HEADERS write under a 2 KiB
    //    stream window while the server's single resolution slot is held. The aborted request must
    //    reset with `H3_REQUEST_CANCELLED` rather than sending a truncated HEADERS + FIN (which
    //    would kill the connection with `H3_FRAME_ERROR`), so an open sibling stream and subsequent
    //    health check both remain healthy.
    let h3_limits = H3Limits::default()
        .with_max_field_section_size(16 * 1024)
        .with_stream_receive_window(2048)
        .with_connection_receive_window(8192)
        .with_send_window(8192)
        .with_max_pending_request_resolutions(1)
        .with_header_read_timeout(Some(Duration::from_millis(120)));

    let (sibling_tx, sibling_rx) = mpsc::channel::<Result<Frame<Bytes>, TestBodyError>>(8);
    let sibling_rx = Arc::new(std::sync::Mutex::new(Some(sibling_rx)));

    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(h3_limits, h3_limits, 71, None, None, move |req| {
            let sibling_rx = Arc::clone(&sibling_rx);
            async move {
                match req.uri().path() {
                    "/sibling" => {
                        let rx = sibling_rx.lock().unwrap().take().expect("sibling rx once");
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    "/health" => Ok(Response::builder()
                        .status(StatusCode::OK)
                        .body(full_body("healthy"))
                        .unwrap()),
                    _ => Ok(Response::builder()
                        .status(StatusCode::OK)
                        .body(empty_body())
                        .unwrap()),
                }
            }
        })
        .await;

    // Open a live sibling stream and confirm it flows.
    let mut sibling_body = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/sibling", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap()
    .into_body();
    sibling_tx
        .send(Ok(Frame::data(Bytes::from_static(b"tick-1"))))
        .await
        .unwrap();
    let tick1 = timeout(TEST_TIMEOUT, sibling_body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(tick1, Bytes::from_static(b"tick-1"));

    // Hold the server's sole header-resolution slot with a raw bidi stream carrying a single
    // incomplete frame-type byte so QUIC delivers it immediately and `resolve_request()` holds
    // the permit for 120ms; the next HTTP/3 request's 10 KiB HEADERS frame then stalls mid-write
    // in the 2 KiB QUIC stream window.
    let (mut hold_send, _hold_recv) = client
        .quic_connection()
        .open_bi()
        .await
        .expect("hold bidi stream");
    hold_send
        .write_all(&[0x01])
        .await
        .expect("write partial frame byte");
    tokio::time::sleep(Duration::from_millis(20)).await;

    let large_header_req = Request::builder()
        .method(Method::GET)
        .uri(format!("https://{SERVING_IDENTITY_NAME}/aborted-headers"))
        .header("x-pad", "P".repeat(10 * 1024))
        .body(Empty::<Bytes>::new())
        .unwrap();
    let aborted_send = tokio::spawn({
        let client = client.clone();
        async move { client.send_request(large_header_req).await }
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(
        !aborted_send.is_finished(),
        "large HEADERS send must be stalled mid-write under 2 KiB window"
    );
    aborted_send.abort();
    let _ = aborted_send.await;

    // Verify the HTTP/3 connection was NOT killed with H3_FRAME_ERROR: sibling continues and
    // `/health` succeeds once the held raw stream's 80ms header timeout clears.
    sibling_tx
        .send(Ok(Frame::data(Bytes::from_static(b"tick-2"))))
        .await
        .unwrap();
    let tick2 = timeout(TEST_TIMEOUT, sibling_body.frame())
        .await
        .expect("sibling survived mid-write header cancellation")
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(tick2, Bytes::from_static(b"tick-2"));
    drop(sibling_tx);
    assert!(
        timeout(TEST_TIMEOUT, sibling_body.frame())
            .await
            .unwrap()
            .is_none()
    );

    let health = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/health", Empty::<Bytes>::new())),
    )
    .await
    .expect("connection healthy after mid-write cancellation")
    .expect("health 200 OK");
    let (hb, _) = collect_response_parts(health.into_body()).await.unwrap();
    assert_eq!(hb, b"healthy");

    server_handle.shutdown().await.unwrap();
    drop(client);
    let _ = timeout(TEST_TIMEOUT, server_task).await.unwrap();
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn locally_reset_streams_do_not_leak_noq_stopped_watchers() {
    let limits = H3Limits::default()
        .with_header_read_timeout(Some(Duration::from_millis(40)))
        .with_graceful_shutdown_timeout(Duration::from_secs(2));

    let (server_obs_tx, mut server_obs_rx) = mpsc::channel(128);

    let (_client_ep, _server_ep, client, client_driver, server_handle, server_task) =
        start_h3_pair(
            limits,
            limits,
            80,
            None,
            Some(server_obs_tx),
            move |req| async move {
                match req.uri().path() {
                    "/err" => Err(TestBodyError("forced handler error")),
                    "/sink-upload" => {
                        let mut body = req.into_body();
                        tokio::spawn(async move { while let Some(Ok(_)) = body.frame().await {} });
                        let (_never_tx, rx) = mpsc::channel(1);
                        tokio::spawn(async move {
                            _never_tx.closed().await;
                        });
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .body(ChannelBody::boxed(rx, None))
                            .unwrap())
                    }
                    _ => Ok(Response::builder()
                        .status(StatusCode::OK)
                        .body(full_body("ok"))
                        .unwrap()),
                }
            },
        )
        .await;

    // 1. 15 server-side handler errors -> server locally calls `reset(H3_INTERNAL_ERROR)`.
    for _ in 0..15 {
        let err = timeout(
            TEST_TIMEOUT,
            client.send_request(h3_request(Method::GET, "/err", Empty::<Bytes>::new())),
        )
        .await
        .unwrap()
        .expect_err("handler error resets stream");
        assert_eq!(err.remote_error_code(), Some(Code::H3_INTERNAL_ERROR));
    }

    // 2. 8 stalled raw bidi streams -> server hits `header_read_timeout` and locally resets.
    let mut raw_streams = Vec::new();
    for _ in 0..8 {
        raw_streams.push(client.quic_connection().open_bi().await.expect("raw bidi"));
    }
    // Trigger one normal request so QUIC notifies the server of all raw stream IDs immediately.
    let ok = timeout(
        TEST_TIMEOUT,
        client.send_request(h3_request(Method::GET, "/health", Empty::<Bytes>::new())),
    )
    .await
    .unwrap()
    .unwrap();
    let _ = collect_response_parts(ok.into_body()).await.unwrap();

    let mut header_timeouts = 0usize;
    timeout(TEST_TIMEOUT, async {
        while header_timeouts < 8 {
            if let Some(H3StreamEvent::HeaderResolutionFailed { .. }) = server_obs_rx.recv().await {
                header_timeouts += 1;
            }
        }
    })
    .await
    .expect("all 8 raw streams timed out");
    drop(raw_streams);

    // 3. 10 client-cancelled unfinished uploads -> client locally resets send half.
    for _ in 0..10 {
        let (tx, rx) = mpsc::channel::<Result<Frame<Bytes>, TestBodyError>>(2);
        tx.send(Ok(Frame::data(Bytes::from_static(b"partial"))))
            .await
            .unwrap();
        let mut resp_body = timeout(
            TEST_TIMEOUT,
            client.send_request(h3_request(
                Method::POST,
                "/sink-upload",
                ChannelBody::boxed(rx, None),
            )),
        )
        .await
        .unwrap()
        .unwrap()
        .into_body();
        resp_body.cancel();
        drop(resp_body);
        drop(tx);
    }

    // Wait briefly for in-flight server tasks and FIN ACKs to settle, then assert ZERO leaked
    // entries in both `noq`'s internal `State::stopped` map and `StreamStopRegistry`.
    timeout(TEST_TIMEOUT, async {
        loop {
            let client_stopped = client.quic_connection().stopped_watcher_count();
            let server_stopped = server_handle.quic_connection().stopped_watcher_count();
            if client_stopped == 0
                && server_stopped == 0
                && server_handle.in_flight_requests() == 0
                && client.unclaimed_stop_watchers() == 0
                && server_handle.unclaimed_stop_watchers() == 0
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both endpoints must drop all State::stopped watchers to 0 after local resets");

    // 4. Also directly verify calling `noq::SendStream::stopped()` AFTER local `reset()` resolves
    //    immediately with `Ok(None)` and does not insert an orphan entry into `State::stopped`.
    let (mut direct_send, _direct_recv) = client.quic_connection().open_bi().await.unwrap();
    let watched_before_reset = direct_send.stopped();
    assert_eq!(client.quic_connection().stopped_watcher_count(), 1);
    direct_send
        .reset(noq::VarInt::from_u64(Code::H3_REQUEST_CANCELLED.value()).unwrap())
        .unwrap();
    assert_eq!(
        timeout(TEST_TIMEOUT, watched_before_reset)
            .await
            .expect("stopped() woke immediately on local reset")
            .unwrap(),
        None
    );
    assert_eq!(client.quic_connection().stopped_watcher_count(), 0);

    let watched_after_reset = direct_send.stopped();
    assert_eq!(client.quic_connection().stopped_watcher_count(), 0);
    assert_eq!(
        timeout(TEST_TIMEOUT, watched_after_reset)
            .await
            .expect("stopped() after local reset resolves immediately")
            .unwrap(),
        None
    );
    assert_eq!(client.quic_connection().stopped_watcher_count(), 0);

    server_handle.shutdown().await.unwrap();
    drop(client);
    let _ = timeout(TEST_TIMEOUT, server_task).await.unwrap();
    let _ = timeout(TEST_TIMEOUT, client_driver).await.unwrap();
}

//! HTTP/3 server bridge for `tower_service::Service` (including `axum::Router`) over `noq` + `h3_noq`.

use std::{
    fmt,
    future::poll_fn,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use bytes::Bytes;
use h3::{
    error::Code,
    quic::{SendStream as _, StreamId},
};
use http::{Request, Response};
use tokio::{
    sync::{Notify, Semaphore, mpsc, oneshot},
    task::JoinSet,
};
use tower_service::Service;

use crate::{
    h3_noq::{self, StreamStopRegistry},
    http3::{
        H3StreamEvent,
        body::{H3RequestBody, strip_connection_specific_headers},
        limits::{H3ConfigError, H3Limits},
    },
};

/// Errors produced when accepting or running an [`H3ServerConnection`].
#[derive(Debug)]
pub enum H3ServerError {
    /// Invalid [`H3Limits`] configuration.
    Config(H3ConfigError),
    /// HTTP/3 connection-level error.
    Connection(h3::error::ConnectionError),
}

impl fmt::Display for H3ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(err) => write!(f, "invalid HTTP/3 server config: {err}"),
            Self::Connection(err) => write!(f, "HTTP/3 server connection error: {err}"),
        }
    }
}

impl std::error::Error for H3ServerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Config(err) => Some(err),
            Self::Connection(err) => Some(err),
        }
    }
}

impl From<H3ConfigError> for H3ServerError {
    fn from(err: H3ConfigError) -> Self {
        Self::Config(err)
    }
}

impl From<h3::error::ConnectionError> for H3ServerError {
    fn from(err: h3::error::ConnectionError) -> Self {
        Self::Connection(err)
    }
}

/// Control handle for an active [`H3ServerConnection`].
#[derive(Clone)]
pub struct H3ServerHandle {
    quic: noq::Connection,
    shutdown_tx: mpsc::Sender<oneshot::Sender<Result<(), h3::error::ConnectionError>>>,
    in_flight: Arc<AtomicUsize>,
    stop_registry: Arc<StreamStopRegistry>,
}

impl H3ServerHandle {
    /// Sends an HTTP/3 `GOAWAY` frame and initiates graceful draining of in-flight requests.
    ///
    /// New streams opened beyond the `GOAWAY` stream ID are rejected with `H3_REQUEST_REJECTED`.
    /// Returns as soon as `GOAWAY` has been queued on the control stream.
    pub async fn shutdown(&self) -> Result<(), H3ServerError> {
        let (ack_tx, ack_rx) = oneshot::channel();
        if self.shutdown_tx.send(ack_tx).await.is_err() {
            return Ok(());
        }
        match ack_rx.await {
            Ok(Ok(())) | Err(_) => Ok(()),
            Ok(Err(err)) => Err(H3ServerError::Connection(err)),
        }
    }

    /// Immediately closes the underlying QUIC connection with an HTTP/3 error code.
    pub fn close(&self, code: Code, reason: &[u8]) {
        self.quic.close(
            noq::VarInt::from_u64(code.value()).unwrap_or(noq::VarInt::MAX),
            reason,
        );
    }

    /// Returns the current number of active in-flight HTTP/3 request tasks on this connection.
    pub fn in_flight_requests(&self) -> usize {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Returns the number of currently unclaimed bidirectional peer-stop watchers.
    pub fn unclaimed_stop_watchers(&self) -> usize {
        self.stop_registry.len()
    }
}

/// Server-side HTTP/3 connection driver bridging to any [`tower_service::Service`].
///
/// Keeps `h3`'s control stream continuously polled independently of request resolution,
/// handler execution, and backpressured response streaming.
pub struct H3ServerConnection {
    conn: h3::server::Connection<h3_noq::Connection, Bytes>,
    stop_registry: Arc<StreamStopRegistry>,
    limits: H3Limits,
    shutdown_rx: mpsc::Receiver<oneshot::Sender<Result<(), h3::error::ConnectionError>>>,
    in_flight: Arc<AtomicUsize>,
    in_flight_notify: Arc<Notify>,
    observer: Option<mpsc::Sender<H3StreamEvent>>,
}

impl H3ServerConnection {
    /// Accepts an HTTP/3 server connection over an established [`noq::Connection`].
    pub async fn accept(
        conn: noq::Connection,
        limits: H3Limits,
    ) -> Result<(Self, H3ServerHandle), H3ServerError> {
        Self::accept_with_observer(conn, limits, None).await
    }

    /// Accepts an HTTP/3 server connection with an optional bounded stream-event observer.
    pub async fn accept_with_observer(
        conn: noq::Connection,
        limits: H3Limits,
        observer: Option<mpsc::Sender<H3StreamEvent>>,
    ) -> Result<(Self, H3ServerHandle), H3ServerError> {
        limits.validate()?;
        let stop_registry = Arc::new(StreamStopRegistry::new());
        let h3_conn =
            h3_noq::Connection::with_stop_registry(conn.clone(), Arc::clone(&stop_registry));
        let mut builder = h3::server::builder();
        builder
            .max_field_section_size(limits.max_field_section_size)
            .max_buffered_extension_streams(limits.max_buffered_extension_streams)
            .send_grease(limits.send_grease);
        let server_conn = builder.build(h3_conn).await?;
        let (shutdown_tx, shutdown_rx) = mpsc::channel(1);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let in_flight_notify = Arc::new(Notify::new());
        let handle = H3ServerHandle {
            quic: conn,
            shutdown_tx,
            in_flight: Arc::clone(&in_flight),
            stop_registry: Arc::clone(&stop_registry),
        };
        Ok((
            Self {
                conn: server_conn,
                stop_registry,
                limits,
                shutdown_rx,
                in_flight,
                in_flight_notify,
                observer,
            },
            handle,
        ))
    }

    /// Serves all incoming HTTP/3 requests on this connection through `service` until the
    /// connection closes or finishes graceful shutdown.
    ///
    /// Each accepted stream is dispatched onto its own task so the control driver (`accept()`)
    /// never blocks on header resolution, handler execution, or response backpressure.
    pub async fn serve<S, ResBody>(mut self, service: S) -> Result<(), H3ServerError>
    where
        S: Service<Request<H3RequestBody>, Response = Response<ResBody>> + Clone + Send + 'static,
        S::Future: Send + 'static,
        S::Error: Send + 'static,
        ResBody: http_body::Body<Data = Bytes> + Send + 'static,
        ResBody::Error: Send + 'static,
    {
        let resolution_permits =
            Arc::new(Semaphore::new(self.limits.max_pending_request_resolutions));
        let mut tasks = JoinSet::new();
        let draining_flag = Arc::new(AtomicBool::new(false));
        let mut draining = false;
        let drain_deadline = pin!(tokio::time::sleep(self.limits.graceful_shutdown_timeout));
        let mut drain_deadline = drain_deadline;

        let result: Result<(), H3ServerError> = loop {
            // Reap finished per-stream tasks without blocking the control/accept loop.
            while tasks.try_join_next().is_some() {}

            if draining && self.in_flight.load(Ordering::Acquire) == 0 {
                break Ok(());
            }

            let drained_notified = self.in_flight_notify.notified();
            tokio::select! {
                biased;
                () = drained_notified, if draining => {
                    if self.in_flight.load(Ordering::Acquire) == 0 {
                        break Ok(());
                    }
                }
                () = &mut drain_deadline, if draining => {
                    break Ok(());
                }
                maybe_ack = self.shutdown_rx.recv(), if !draining => {
                    if let Some(ack) = maybe_ack {
                        draining = true;
                        draining_flag.store(true, Ordering::Release);
                        drain_deadline
                            .as_mut()
                            .reset(tokio::time::Instant::now() + self.limits.graceful_shutdown_timeout);
                        let res = self.conn.shutdown(0).await;
                        let _ = ack.send(res);
                        if self.in_flight.load(Ordering::Acquire) == 0 {
                            break Ok(());
                        }
                    }
                }
                accept_res = self.conn.accept() => {
                    match accept_res {
                        Ok(Some(resolver)) => {
                            let service = service.clone();
                            let stop_registry = Arc::clone(&self.stop_registry);
                            let permits = Arc::clone(&resolution_permits);
                            let limits = self.limits;
                            let observer = self.observer.clone();
                            let draining_flag = Arc::clone(&draining_flag);
                            let in_flight_guard = InFlightGuard::new(
                                Arc::clone(&self.in_flight),
                                Arc::clone(&self.in_flight_notify),
                            );
                            tasks.spawn(async move {
                                let _guard = in_flight_guard;
                                handle_server_stream(
                                    resolver,
                                    service,
                                    stop_registry,
                                    permits,
                                    limits,
                                    observer,
                                    draining_flag,
                                )
                                .await;
                            });
                        }
                        Ok(None) => {
                            // Peer sent GOAWAY and all tracked requests have completed.
                            break Ok(());
                        }
                        Err(err) => {
                            if err.is_h3_no_error() {
                                break Ok(());
                            }
                            break Err(H3ServerError::Connection(err));
                        }
                    }
                }
            }
        };

        // Abort any remaining stream tasks (each resets its unfinished send stream and stops
        // its unfinished receive stream with `H3_REQUEST_CANCELLED` on drop) and wait for exit.
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        result
    }
}

struct InFlightGuard {
    in_flight: Arc<AtomicUsize>,
    notify: Arc<Notify>,
}

impl InFlightGuard {
    fn new(in_flight: Arc<AtomicUsize>, notify: Arc<Notify>) -> Self {
        in_flight.fetch_add(1, Ordering::AcqRel);
        Self { in_flight, notify }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.notify.notify_waiters();
        }
    }
}

struct ServerSendGuard {
    stream: h3::server::RequestStream<h3_noq::SendStream<Bytes>, Bytes>,
    stream_id: StreamId,
    finished_or_reset: bool,
    observer: Option<mpsc::Sender<H3StreamEvent>>,
}

impl ServerSendGuard {
    fn new(
        stream: h3::server::RequestStream<h3_noq::SendStream<Bytes>, Bytes>,
        stream_id: StreamId,
        observer: Option<mpsc::Sender<H3StreamEvent>>,
    ) -> Self {
        Self {
            stream,
            stream_id,
            finished_or_reset: false,
            observer,
        }
    }

    async fn send_response(
        &mut self,
        response: Response<()>,
    ) -> Result<(), h3::error::StreamError> {
        self.stream.send_response(response).await
    }

    async fn send_data(&mut self, chunk: Bytes) -> Result<(), h3::error::StreamError> {
        self.stream.send_data(chunk).await
    }

    async fn send_trailers(
        &mut self,
        trailers: http::HeaderMap,
    ) -> Result<(), h3::error::StreamError> {
        self.stream.send_trailers(trailers).await
    }

    async fn finish(&mut self) -> Result<(), h3::error::StreamError> {
        let res = self.stream.finish().await;
        if res.is_ok() {
            self.finished_or_reset = true;
        }
        res
    }

    fn reset(&mut self, code: Code) {
        if !self.finished_or_reset {
            self.finished_or_reset = true;
            self.stream.stop_stream(code);
            if let Some(obs) = &self.observer {
                let _ = obs.try_send(H3StreamEvent::LocalResetSend {
                    stream_id: self.stream_id,
                    code,
                });
            }
        }
    }
}

impl Drop for ServerSendGuard {
    fn drop(&mut self) {
        if !self.finished_or_reset {
            self.reset(Code::H3_REQUEST_CANCELLED);
        }
    }
}

async fn handle_server_stream<S, ResBody>(
    mut resolver: h3::server::RequestResolver<h3_noq::Connection, Bytes>,
    mut service: S,
    stop_registry: Arc<StreamStopRegistry>,
    resolution_permits: Arc<Semaphore>,
    limits: H3Limits,
    observer: Option<mpsc::Sender<H3StreamEvent>>,
    draining: Arc<AtomicBool>,
) where
    S: Service<Request<H3RequestBody>, Response = Response<ResBody>>,
    ResBody: http_body::Body<Data = Bytes>,
{
    let resolved = {
        let _permit = match limits.header_read_timeout {
            Some(timeout) => {
                match tokio::time::timeout(timeout, resolution_permits.acquire_owned()).await {
                    Ok(Ok(permit)) => Some(permit),
                    _ => {
                        resolver
                            .frame_stream
                            .reset(Code::H3_REQUEST_CANCELLED.value());
                        if let Some(obs) = &observer {
                            let _ = obs.try_send(H3StreamEvent::HeaderResolutionFailed {
                                stream_id: None,
                                reason: "timed out waiting for request header resolution slot"
                                    .into(),
                            });
                        }
                        return;
                    }
                }
            }
            None => resolution_permits.acquire_owned().await.ok(),
        };

        match limits.header_read_timeout {
            Some(timeout) => {
                match tokio::time::timeout(timeout, resolver.resolve_request()).await {
                    Ok(res) => res,
                    Err(_) => {
                        if let Some(obs) = &observer {
                            let _ = obs.try_send(H3StreamEvent::HeaderResolutionFailed {
                                stream_id: None,
                                reason: "timed out reading HTTP/3 request headers".into(),
                            });
                        }
                        return;
                    }
                }
            }
            None => resolver.resolve_request().await,
        }
    };

    let (req_head, req_stream) = match resolved {
        Ok(pair) => pair,
        Err(err) => {
            if let Some(obs) = &observer {
                let _ = obs.try_send(H3StreamEvent::HeaderResolutionFailed {
                    stream_id: None,
                    reason: err.to_string(),
                });
            }
            return;
        }
    };

    let stream_id = req_stream.send_id();
    let send_stopped = stop_registry.take(stream_id);
    let (send_half, recv_half) = req_stream.split();
    let mut send_guard = ServerSendGuard::new(send_half, stream_id, observer.clone());

    let mut stopped_fut = pin!(async move {
        match send_stopped {
            Some(stopped) => stopped.await,
            None => std::future::pending().await,
        }
    });

    let emit_peer_stop = |code: Code| {
        if let Some(obs) = &observer {
            let _ = obs.try_send(H3StreamEvent::PeerStoppedSending { stream_id, code });
        }
    };

    let (req_parts, ()) = req_head.into_parts();
    let request = Request::from_parts(req_parts, H3RequestBody::new(recv_half));

    let ready_res = tokio::select! {
        biased;
        stopped = &mut stopped_fut => {
            let code = match stopped {
                Ok(Some(var_int)) => {
                    let code = Code::from(var_int.into_inner());
                    emit_peer_stop(code);
                    code
                }
                _ => Code::H3_REQUEST_CANCELLED,
            };
            send_guard.reset(code);
            return;
        }
        res = poll_fn(|cx| service.poll_ready(cx)) => res,
    };

    if ready_res.is_err() {
        send_guard.reset(Code::H3_INTERNAL_ERROR);
        return;
    }

    let response_res = tokio::select! {
        biased;
        stopped = &mut stopped_fut => {
            let code = match stopped {
                Ok(Some(var_int)) => {
                    let code = Code::from(var_int.into_inner());
                    emit_peer_stop(code);
                    code
                }
                _ => Code::H3_REQUEST_CANCELLED,
            };
            send_guard.reset(code);
            return;
        }
        res = service.call(request) => res,
    };

    let response = match response_res {
        Ok(resp) => resp,
        Err(_) => {
            send_guard.reset(Code::H3_INTERNAL_ERROR);
            return;
        }
    };

    let (mut resp_parts, resp_body) = response.into_parts();
    strip_connection_specific_headers(&mut resp_parts.headers);
    let resp_head = Response::from_parts(resp_parts, ());

    let send_head_res = tokio::select! {
        biased;
        stopped = &mut stopped_fut => {
            let code = match stopped {
                Ok(Some(var_int)) => {
                    let code = Code::from(var_int.into_inner());
                    emit_peer_stop(code);
                    code
                }
                _ => Code::H3_REQUEST_CANCELLED,
            };
            send_guard.reset(code);
            return;
        }
        res = send_guard.send_response(resp_head) => res,
    };

    if let Err(err) = send_head_res {
        let code = match err {
            h3::error::StreamError::RemoteTerminate { code, .. } => {
                emit_peer_stop(code);
                code
            }
            _ => Code::H3_REQUEST_CANCELLED,
        };
        send_guard.reset(code);
        return;
    }

    let mut resp_body = pin!(resp_body);
    let mut trailers_sent = false;
    loop {
        let next_frame = tokio::select! {
            biased;
            stopped = &mut stopped_fut => {
                let code = match stopped {
                    Ok(Some(var_int)) => {
                        let code = Code::from(var_int.into_inner());
                        emit_peer_stop(code);
                        code
                    }
                    _ => Code::H3_REQUEST_CANCELLED,
                };
                send_guard.reset(code);
                return;
            }
            frame = poll_fn(|cx| resp_body.as_mut().poll_frame(cx)) => frame,
        };

        match next_frame {
            Some(Ok(frame)) => match frame.into_data() {
                Ok(mut data) => {
                    while !data.is_empty() {
                        let piece = data.split_to(data.len().min(limits.max_frame_chunk_bytes));
                        let send_res = tokio::select! {
                            biased;
                            stopped = &mut stopped_fut => {
                                let code = match stopped {
                                    Ok(Some(var_int)) => {
                                        let code = Code::from(var_int.into_inner());
                                        emit_peer_stop(code);
                                        code
                                    }
                                    _ => Code::H3_REQUEST_CANCELLED,
                                };
                                send_guard.reset(code);
                                return;
                            }
                            res = send_guard.send_data(piece) => res,
                        };
                        if let Err(err) = send_res {
                            let code = match err {
                                h3::error::StreamError::RemoteTerminate { code, .. } => {
                                    emit_peer_stop(code);
                                    code
                                }
                                _ => Code::H3_REQUEST_CANCELLED,
                            };
                            send_guard.reset(code);
                            return;
                        }
                    }
                }
                Err(frame) => {
                    if let Ok(trailers) = frame.into_trailers() {
                        if trailers_sent {
                            send_guard.reset(Code::H3_INTERNAL_ERROR);
                            return;
                        }
                        trailers_sent = true;
                        let trailer_res = tokio::select! {
                            biased;
                            stopped = &mut stopped_fut => {
                                let code = match stopped {
                                    Ok(Some(var_int)) => {
                                        let code = Code::from(var_int.into_inner());
                                        emit_peer_stop(code);
                                        code
                                    }
                                    _ => Code::H3_REQUEST_CANCELLED,
                                };
                                send_guard.reset(code);
                                return;
                            }
                            res = send_guard.send_trailers(trailers) => res,
                        };
                        if let Err(err) = trailer_res {
                            let code = match err {
                                h3::error::StreamError::RemoteTerminate { code, .. } => {
                                    emit_peer_stop(code);
                                    code
                                }
                                _ => Code::H3_REQUEST_CANCELLED,
                            };
                            send_guard.reset(code);
                            return;
                        }
                    }
                }
            },
            Some(Err(_body_err)) => {
                send_guard.reset(Code::H3_REQUEST_CANCELLED);
                return;
            }
            None => {
                let finish_res = tokio::select! {
                    biased;
                    stopped = &mut stopped_fut => {
                        let code = match stopped {
                            Ok(Some(var_int)) => {
                                let code = Code::from(var_int.into_inner());
                                emit_peer_stop(code);
                                code
                            }
                            _ => Code::H3_REQUEST_CANCELLED,
                        };
                        send_guard.reset(code);
                        return;
                    }
                    res = send_guard.finish() => res,
                };
                match finish_res {
                    Ok(()) => {
                        if let Some(obs) = &observer {
                            let _ = obs.try_send(H3StreamEvent::Completed { stream_id });
                        }
                        // During graceful GOAWAY drain, wait for QUIC to confirm the peer
                        // acknowledged the finished response before dropping the H3 connection
                        // (which emits CONNECTION_CLOSE(H3_NO_ERROR)).
                        if draining.load(Ordering::Acquire) {
                            let _ = (&mut stopped_fut).await;
                        }
                    }
                    Err(err) => {
                        let code = match err {
                            h3::error::StreamError::RemoteTerminate { code, .. } => {
                                emit_peer_stop(code);
                                code
                            }
                            _ => Code::H3_REQUEST_CANCELLED,
                        };
                        send_guard.reset(code);
                    }
                }
                return;
            }
        }
    }
}

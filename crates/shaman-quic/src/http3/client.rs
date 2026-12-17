//! HTTP/3 client bridge behind standard `http::Request` / `http::Response` / `http_body::Body`.

use std::{fmt, future::poll_fn, pin::pin, sync::Arc};

use bytes::Bytes;
use h3::{error::Code, quic::StreamId};
use http::{Request, Response};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    h3_noq::{self, StreamStopRegistry},
    http3::{
        H3StreamEvent,
        body::{H3ResponseBody, UploadCancelSignal, strip_connection_specific_headers},
        limits::{H3ConfigError, H3Limits},
    },
};

/// Errors produced when establishing or issuing requests over [`H3Client`].
#[derive(Debug)]
pub enum H3ClientError {
    /// Invalid [`H3Limits`] configuration.
    Config(H3ConfigError),
    /// HTTP/3 connection-level error (handshake, control stream, or closed connection).
    Connection(h3::error::ConnectionError),
    /// HTTP/3 stream-level error while opening the request or awaiting response headers.
    Stream(h3::error::StreamError),
    /// The HTTP/3 control driver exited before a requested operation completed.
    DriverClosed,
}

impl H3ClientError {
    /// Returns the peer-sent error code if the peer reset or stopped the request stream.
    pub fn remote_error_code(&self) -> Option<Code> {
        match self {
            Self::Stream(h3::error::StreamError::RemoteTerminate { code, .. }) => Some(*code),
            _ => None,
        }
    }
}

impl fmt::Display for H3ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(err) => write!(f, "invalid HTTP/3 client config: {err}"),
            Self::Connection(err) => write!(f, "HTTP/3 client connection error: {err}"),
            Self::Stream(err) => write!(f, "HTTP/3 client stream error: {err}"),
            Self::DriverClosed => write!(f, "HTTP/3 client control driver is closed"),
        }
    }
}

impl std::error::Error for H3ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Config(err) => Some(err),
            Self::Connection(err) => Some(err),
            Self::Stream(err) => Some(err),
            Self::DriverClosed => None,
        }
    }
}

impl From<H3ConfigError> for H3ClientError {
    fn from(err: H3ConfigError) -> Self {
        Self::Config(err)
    }
}

impl From<h3::error::ConnectionError> for H3ClientError {
    fn from(err: h3::error::ConnectionError) -> Self {
        Self::Connection(err)
    }
}

impl From<h3::error::StreamError> for H3ClientError {
    fn from(err: h3::error::StreamError) -> Self {
        Self::Stream(err)
    }
}

/// Independent client-side HTTP/3 control driver.
///
/// Must be driven continuously on its own task (via [`H3ClientDriver::run`]) so peer
/// `SETTINGS`, `GOAWAY`, and control-stream errors are processed independently of any
/// stalled or idle request streams.
pub struct H3ClientDriver {
    conn: h3::client::Connection<h3_noq::Connection, Bytes>,
    shutdown_rx: mpsc::Receiver<oneshot::Sender<Result<(), h3::error::ConnectionError>>>,
}

impl H3ClientDriver {
    /// Drives the HTTP/3 control connection until the QUIC connection closes.
    pub async fn run(mut self) -> h3::error::ConnectionError {
        let mut shutdown_sent = false;
        loop {
            tokio::select! {
                closed = poll_fn(|cx| self.conn.poll_close(cx)) => {
                    return closed;
                }
                maybe_ack = self.shutdown_rx.recv(), if !shutdown_sent => {
                    match maybe_ack {
                        Some(ack) => {
                            shutdown_sent = true;
                            let res = self.conn.shutdown(0).await;
                            let _ = ack.send(res);
                        }
                        None => {
                            // All `H3Client` handles dropped; keep polling until close completes.
                            shutdown_sent = true;
                        }
                    }
                }
            }
        }
    }
}

/// Cloneable HTTP/3 client handle backed by `noq` + `h3_noq`.
#[derive(Clone)]
pub struct H3Client {
    send_request: h3::client::SendRequest<h3_noq::OpenStreams, Bytes>,
    stop_registry: Arc<StreamStopRegistry>,
    quic: noq::Connection,
    limits: H3Limits,
    shutdown_tx: mpsc::Sender<oneshot::Sender<Result<(), h3::error::ConnectionError>>>,
    observer: Option<mpsc::Sender<H3StreamEvent>>,
}

impl H3Client {
    /// Establishes an HTTP/3 client over an established [`noq::Connection`], returning the
    /// cloneable request handle and its independent control driver.
    pub async fn connect(
        conn: noq::Connection,
        limits: H3Limits,
    ) -> Result<(Self, H3ClientDriver), H3ClientError> {
        Self::connect_with_observer(conn, limits, None).await
    }

    /// Establishes an HTTP/3 client with an optional bounded stream-event observer.
    pub async fn connect_with_observer(
        conn: noq::Connection,
        limits: H3Limits,
        observer: Option<mpsc::Sender<H3StreamEvent>>,
    ) -> Result<(Self, H3ClientDriver), H3ClientError> {
        limits.validate()?;
        let stop_registry = Arc::new(StreamStopRegistry::new());
        let h3_conn =
            h3_noq::Connection::with_stop_registry(conn.clone(), Arc::clone(&stop_registry));
        let mut builder = h3::client::builder();
        builder
            .max_field_section_size(limits.max_field_section_size)
            .max_buffered_extension_streams(limits.max_buffered_extension_streams)
            .send_grease(limits.send_grease);
        let (driver_conn, send_request) = builder.build(h3_conn).await?;
        let (shutdown_tx, shutdown_rx) = mpsc::channel(1);
        Ok((
            Self {
                send_request,
                stop_registry,
                quic: conn,
                limits,
                shutdown_tx,
                observer,
            },
            H3ClientDriver {
                conn: driver_conn,
                shutdown_rx,
            },
        ))
    }

    /// Returns the configured [`H3Limits`].
    pub fn limits(&self) -> H3Limits {
        self.limits
    }

    /// Returns a reference to the underlying [`noq::Connection`].
    pub fn quic_connection(&self) -> &noq::Connection {
        &self.quic
    }

    /// Returns the number of currently unclaimed bidirectional peer-stop watchers.
    pub fn unclaimed_stop_watchers(&self) -> usize {
        self.stop_registry.len()
    }

    /// Sends an HTTP/3 `GOAWAY` frame via the independent control driver to initiate
    /// graceful connection shutdown.
    pub async fn shutdown(&self) -> Result<(), H3ClientError> {
        let (ack_tx, ack_rx) = oneshot::channel();
        self.shutdown_tx
            .send(ack_tx)
            .await
            .map_err(|_| H3ClientError::DriverClosed)?;
        ack_rx
            .await
            .map_err(|_| H3ClientError::DriverClosed)?
            .map_err(H3ClientError::Connection)
    }

    /// Immediately closes the underlying QUIC connection with an HTTP/3 error code.
    pub fn close(&self, code: Code, reason: &[u8]) {
        self.quic.close(
            noq::VarInt::from_u64(code.value()).unwrap_or(noq::VarInt::MAX),
            reason,
        );
    }

    /// Sends an HTTP/3 request carrying any streaming [`http_body::Body`] and resolves to the
    /// response headers plus a streaming [`H3ResponseBody`] without buffering either body.
    ///
    /// Request upload and response receive run on independent split stream halves, enabling
    /// full-duplex streaming (receiving response headers/body while the upload is still in
    /// progress). Dropping this future before response headers arrive immediately cancels both
    /// directions with `H3_REQUEST_CANCELLED` (`0x10c`).
    pub async fn send_request<B>(
        &self,
        request: Request<B>,
    ) -> Result<Response<H3ResponseBody>, H3ClientError>
    where
        B: http_body::Body<Data = Bytes> + Send + 'static,
        B::Error: Send + 'static,
    {
        let (mut parts, body) = request.into_parts();
        strip_connection_specific_headers(&mut parts.headers);
        let head = Request::from_parts(parts, ());

        let mut sender = self.send_request.clone();
        let req_stream = sender.send_request(head).await?;
        let stream_id = req_stream.id();
        let send_stopped = self.stop_registry.take(stream_id);
        let (send_half, mut recv_half) = req_stream.split();

        let upload_cancel = if body.is_end_stream() {
            // Fast path: bodiless request (e.g. GET) needs no background upload task.
            let mut send_guard = ClientSendGuard::new(send_half, stream_id, self.observer.clone());
            match send_guard.finish().await {
                Ok(()) => {}
                Err(h3::error::StreamError::RemoteTerminate { code, .. }) => {
                    // Per RFC 9114 §4.1, a server may stop reading a request stream once it no
                    // longer needs the remainder (e.g. a bodiless GET handler dropping the
                    // request body before a trailing GREASE/FIN frame arrives). Reset the send
                    // half with the peer's code and continue reading the response on `recv_half`.
                    if let Some(obs) = &self.observer {
                        let _ = obs.try_send(H3StreamEvent::PeerStoppedSending { stream_id, code });
                    }
                    send_guard.reset(code);
                }
                Err(err) => return Err(H3ClientError::Stream(err)),
            }
            None
        } else {
            let (cancel_signal, cancel_rx) = UploadCancelSignal::new();
            let max_chunk = self.limits.max_frame_chunk_bytes;
            let observer = self.observer.clone();
            tokio::spawn(async move {
                drive_client_upload(
                    send_half,
                    stream_id,
                    body,
                    send_stopped,
                    cancel_rx,
                    max_chunk,
                    observer,
                )
                .await;
            });
            Some(cancel_signal)
        };

        // Ensure that dropping the `send_request` future while awaiting response headers
        // cancels any in-flight upload with `H3_REQUEST_CANCELLED` (while `h3_noq::RecvStream`'s
        // `Drop` simultaneously emits `STOP_SENDING(H3_REQUEST_CANCELLED)`).
        struct PendingResponseCancelGuard {
            cancel: Option<UploadCancelSignal>,
        }
        impl Drop for PendingResponseCancelGuard {
            fn drop(&mut self) {
                if let Some(cancel) = self.cancel.take() {
                    cancel.cancel(Code::H3_REQUEST_CANCELLED);
                }
            }
        }
        let mut pending_guard = PendingResponseCancelGuard {
            cancel: upload_cancel,
        };

        let response_head = match recv_half.recv_response().await {
            Ok(resp) => resp,
            Err(err) => {
                // `pending_guard` drops and resets any unfinished upload with H3_REQUEST_CANCELLED.
                return Err(H3ClientError::Stream(err));
            }
        };

        let upload_cancel = pending_guard.cancel.take();
        let (resp_parts, ()) = response_head.into_parts();
        Ok(Response::from_parts(
            resp_parts,
            H3ResponseBody::new(recv_half, upload_cancel),
        ))
    }
}

struct ClientSendGuard {
    stream: h3::client::RequestStream<h3_noq::SendStream<Bytes>, Bytes>,
    stream_id: StreamId,
    finished_or_reset: bool,
    observer: Option<mpsc::Sender<H3StreamEvent>>,
}

impl ClientSendGuard {
    fn new(
        stream: h3::client::RequestStream<h3_noq::SendStream<Bytes>, Bytes>,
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

impl Drop for ClientSendGuard {
    fn drop(&mut self) {
        if !self.finished_or_reset {
            self.reset(Code::H3_REQUEST_CANCELLED);
        }
    }
}

async fn drive_client_upload<B>(
    send_half: h3::client::RequestStream<h3_noq::SendStream<Bytes>, Bytes>,
    stream_id: StreamId,
    body: B,
    send_stopped: Option<noq::Stopped>,
    mut cancel_rx: watch::Receiver<Option<Code>>,
    max_chunk_bytes: usize,
    observer: Option<mpsc::Sender<H3StreamEvent>>,
) where
    B: http_body::Body<Data = Bytes>,
{
    let mut send_guard = ClientSendGuard::new(send_half, stream_id, observer.clone());
    let mut body = pin!(body);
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

    let mut trailers_sent = false;
    loop {
        if let Some(code) = *cancel_rx.borrow() {
            send_guard.reset(code);
            return;
        }

        let next_frame = tokio::select! {
            biased;
            changed = cancel_rx.changed() => {
                let code = match changed {
                    Ok(()) => (*cancel_rx.borrow()).unwrap_or(Code::H3_REQUEST_CANCELLED),
                    Err(_) => Code::H3_REQUEST_CANCELLED,
                };
                send_guard.reset(code);
                return;
            }
            stopped = &mut stopped_fut => {
                if let Ok(Some(var_int)) = stopped {
                    let code = Code::from(var_int.into_inner());
                    emit_peer_stop(code);
                    send_guard.reset(code);
                } else {
                    send_guard.reset(Code::H3_REQUEST_CANCELLED);
                }
                return;
            }
            frame = poll_fn(|cx| body.as_mut().poll_frame(cx)) => frame,
        };

        match next_frame {
            Some(Ok(frame)) => match frame.into_data() {
                Ok(mut data) => {
                    while !data.is_empty() {
                        let piece = data.split_to(data.len().min(max_chunk_bytes));
                        let send_res = tokio::select! {
                            biased;
                            changed = cancel_rx.changed() => {
                                let code = match changed {
                                    Ok(()) => (*cancel_rx.borrow()).unwrap_or(Code::H3_REQUEST_CANCELLED),
                                    Err(_) => Code::H3_REQUEST_CANCELLED,
                                };
                                send_guard.reset(code);
                                return;
                            }
                            stopped = &mut stopped_fut => {
                                if let Ok(Some(var_int)) = stopped {
                                    let code = Code::from(var_int.into_inner());
                                    emit_peer_stop(code);
                                    send_guard.reset(code);
                                } else {
                                    send_guard.reset(Code::H3_REQUEST_CANCELLED);
                                }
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
                            send_guard.reset(Code::H3_REQUEST_CANCELLED);
                            return;
                        }
                        trailers_sent = true;
                        let trailer_res = tokio::select! {
                            biased;
                            changed = cancel_rx.changed() => {
                                let code = match changed {
                                    Ok(()) => (*cancel_rx.borrow()).unwrap_or(Code::H3_REQUEST_CANCELLED),
                                    Err(_) => Code::H3_REQUEST_CANCELLED,
                                };
                                send_guard.reset(code);
                                return;
                            }
                            stopped = &mut stopped_fut => {
                                if let Ok(Some(var_int)) = stopped {
                                    let code = Code::from(var_int.into_inner());
                                    emit_peer_stop(code);
                                    send_guard.reset(code);
                                } else {
                                    send_guard.reset(Code::H3_REQUEST_CANCELLED);
                                }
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
                    changed = cancel_rx.changed() => {
                        let code = match changed {
                            Ok(()) => (*cancel_rx.borrow()).unwrap_or(Code::H3_REQUEST_CANCELLED),
                            Err(_) => Code::H3_REQUEST_CANCELLED,
                        };
                        send_guard.reset(code);
                        return;
                    }
                    stopped = &mut stopped_fut => {
                        if let Ok(Some(var_int)) = stopped {
                            let code = Code::from(var_int.into_inner());
                            emit_peer_stop(code);
                            send_guard.reset(code);
                        } else {
                            send_guard.reset(Code::H3_REQUEST_CANCELLED);
                        }
                        return;
                    }
                    res = send_guard.finish() => res,
                };
                if let Err(err) = finish_res {
                    let code = match err {
                        h3::error::StreamError::RemoteTerminate { code, .. } => {
                            emit_peer_stop(code);
                            code
                        }
                        _ => Code::H3_REQUEST_CANCELLED,
                    };
                    send_guard.reset(code);
                }
                return;
            }
        }
    }
}

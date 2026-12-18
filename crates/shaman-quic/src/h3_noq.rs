//! Maintained `h3` QUIC transport adapter for `noq`.
//!
//! Adapted from upstream `h3-quinn` `0.0.12`
//! (`https://github.com/hyperium/h3`, commit `911f34cd5240f2b581d2fce6c5a5fc27ce23af2b`,
//! MIT License, Copyright (c) 2019-2026 Hyperium contributors) for `noq` `1.7.0`.
//!
//! Key Shaman adaptations (Spec #1168, #1184; documented in `docs/quic-dependency-patches.md`):
//! - Uses `noq` `1.7.0` directly without `futures-io` or `tokio-util`.
//! - Keeps `noq::RecvStream` directly accessible across pending reads by polling
//!   `noq::RecvStream::read_chunk(usize::MAX)` via a single-poll mutable borrow instead
//!   of moving ownership into a `ReusableBoxFuture`. Calling `stop_sending(code)` during
//!   a pending read emits `STOP_SENDING(code)` immediately rather than deferring and
//!   dropping with QUIC error code zero.
//! - Bidirectional receive streams dropped before EOF without an explicit `stop_sending`
//!   emit `STOP_SENDING(H3_REQUEST_CANCELLED)` (`0x10c`) instead of `noq`'s default code zero.
//! - Tracks `noq::SendStream::stopped()` per bidirectional stream in a bounded,
//!   drop-cleaned [`StreamStopRegistry`] so idle SSE/NDJSON producers and upload pumps
//!   wake immediately when the peer sends `STOP_SENDING`.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{self, Poll, ready},
};

use bytes::{Buf, Bytes};
use futures_util::{Stream, StreamExt, stream};
use h3::{
    error::Code,
    quic::{self, ConnectionErrorIncoming, StreamErrorIncoming, StreamId, WriteBuf},
};
use noq::{AcceptBi, AcceptUni, OpenBi, OpenUni, ReadError, VarInt, WriteError};

/// Boxed `Send + Sync` stream matching upstream `h3-quinn`'s thread-safety bounds.
type BoxStreamSync<'a, T> = Pin<Box<dyn Stream<Item = T> + Sync + Send + 'a>>;

/// Per-connection registry of `noq::Stopped` watchers for active bidirectional streams.
///
/// Entries are inserted when a bidirectional stream is accepted or opened and removed
/// either when claimed by the HTTP/3 bridge via [`StreamStopRegistry::take`] or
/// automatically when the corresponding [`SendStream`] is dropped. This guarantees zero
/// leaked entries even if `h3` rejects or drops a stream before the application resolves it.
#[derive(Debug, Default)]
pub struct StreamStopRegistry {
    watchers: Mutex<HashMap<StreamId, noq::Stopped>>,
}

impl StreamStopRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, id: StreamId, stopped: noq::Stopped) {
        let mut guard = self
            .watchers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(id, stopped);
    }

    /// Claims the peer-stop watcher for bidirectional stream `id`, if not already claimed.
    pub fn take(&self, id: StreamId) -> Option<noq::Stopped> {
        let mut guard = self
            .watchers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&id)
    }

    fn remove(&self, id: StreamId) {
        let mut guard = self
            .watchers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&id);
    }

    /// Returns the number of currently unclaimed watchers (primarily for diagnostics and tests).
    pub fn len(&self) -> usize {
        let guard = self
            .watchers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.len()
    }

    /// Returns `true` when no unclaimed watchers remain.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// An HTTP/3 QUIC connection backed by [`noq::Connection`].
pub struct Connection {
    conn: noq::Connection,
    stop_registry: Arc<StreamStopRegistry>,
    incoming_bi: BoxStreamSync<'static, <AcceptBi<'static> as Future>::Output>,
    opening_bi: Option<BoxStreamSync<'static, <OpenBi<'static> as Future>::Output>>,
    incoming_uni: BoxStreamSync<'static, <AcceptUni<'static> as Future>::Output>,
    opening_uni: Option<BoxStreamSync<'static, <OpenUni<'static> as Future>::Output>>,
}

impl Connection {
    /// Wraps an established [`noq::Connection`] for use with `h3`.
    pub fn new(conn: noq::Connection) -> Self {
        Self::with_stop_registry(conn, Arc::new(StreamStopRegistry::new()))
    }

    /// Wraps an established [`noq::Connection`] using an externally shared [`StreamStopRegistry`].
    pub fn with_stop_registry(
        conn: noq::Connection,
        stop_registry: Arc<StreamStopRegistry>,
    ) -> Self {
        Self {
            conn: conn.clone(),
            stop_registry,
            incoming_bi: Box::pin(stream::unfold(conn.clone(), |conn| async {
                Some((conn.accept_bi().await, conn))
            })),
            opening_bi: None,
            incoming_uni: Box::pin(stream::unfold(conn.clone(), |conn| async {
                Some((conn.accept_uni().await, conn))
            })),
            opening_uni: None,
        }
    }

    /// Returns a reference to the underlying [`noq::Connection`].
    pub fn inner(&self) -> &noq::Connection {
        &self.conn
    }

    /// Returns the shared bidirectional peer-stop registry for this connection.
    pub fn stop_registry(&self) -> &Arc<StreamStopRegistry> {
        &self.stop_registry
    }

    /// Claims the peer-stop watcher for bidirectional stream `id`.
    pub fn take_send_stopped(&self, id: StreamId) -> Option<noq::Stopped> {
        self.stop_registry.take(id)
    }
}

impl<B> quic::Connection<B> for Connection
where
    B: Buf,
{
    type RecvStream = RecvStream;
    type OpenStreams = OpenStreams;

    fn poll_accept_bidi(
        &mut self,
        cx: &mut task::Context<'_>,
    ) -> Poll<Result<Self::BidiStream, ConnectionErrorIncoming>> {
        let (send, recv) = ready!(self.incoming_bi.poll_next_unpin(cx))
            .expect("incoming_bi unfold stream never returns None")
            .map_err(convert_connection_error)?;
        Poll::Ready(Ok(BidiStream::new(send, recv, &self.stop_registry)))
    }

    fn poll_accept_recv(
        &mut self,
        cx: &mut task::Context<'_>,
    ) -> Poll<Result<Self::RecvStream, ConnectionErrorIncoming>> {
        let recv = ready!(self.incoming_uni.poll_next_unpin(cx))
            .expect("incoming_uni unfold stream never returns None")
            .map_err(convert_connection_error)?;
        Poll::Ready(Ok(RecvStream::new_uni(recv)))
    }

    fn opener(&self) -> Self::OpenStreams {
        OpenStreams {
            conn: self.conn.clone(),
            stop_registry: Arc::clone(&self.stop_registry),
            opening_bi: None,
            opening_uni: None,
        }
    }
}

impl<B> quic::OpenStreams<B> for Connection
where
    B: Buf,
{
    type SendStream = SendStream<B>;
    type BidiStream = BidiStream<B>;

    fn poll_open_bidi(
        &mut self,
        cx: &mut task::Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        let bi = self.opening_bi.get_or_insert_with(|| {
            Box::pin(stream::unfold(self.conn.clone(), |conn| async {
                Some((conn.open_bi().await, conn))
            }))
        });
        let (send, recv) = ready!(bi.poll_next_unpin(cx))
            .expect("opening_bi unfold stream never returns None")
            .map_err(|e| StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: convert_connection_error(e),
            })?;
        Poll::Ready(Ok(BidiStream::new(send, recv, &self.stop_registry)))
    }

    fn poll_open_send(
        &mut self,
        cx: &mut task::Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        let uni = self.opening_uni.get_or_insert_with(|| {
            Box::pin(stream::unfold(self.conn.clone(), |conn| async {
                Some((conn.open_uni().await, conn))
            }))
        });
        let send = ready!(uni.poll_next_unpin(cx))
            .expect("opening_uni unfold stream never returns None")
            .map_err(|e| StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: convert_connection_error(e),
            })?;
        Poll::Ready(Ok(SendStream::new_uni(send)))
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        self.conn.close(
            VarInt::from_u64(code.value()).unwrap_or(VarInt::MAX),
            reason,
        );
    }
}

/// Stream opener backed by a [`noq::Connection`].
pub struct OpenStreams {
    conn: noq::Connection,
    stop_registry: Arc<StreamStopRegistry>,
    opening_bi: Option<BoxStreamSync<'static, <OpenBi<'static> as Future>::Output>>,
    opening_uni: Option<BoxStreamSync<'static, <OpenUni<'static> as Future>::Output>>,
}

impl OpenStreams {
    /// Returns a reference to the underlying [`noq::Connection`].
    pub fn inner(&self) -> &noq::Connection {
        &self.conn
    }

    /// Returns the shared bidirectional peer-stop registry for this connection.
    pub fn stop_registry(&self) -> &Arc<StreamStopRegistry> {
        &self.stop_registry
    }
}

impl<B> quic::OpenStreams<B> for OpenStreams
where
    B: Buf,
{
    type SendStream = SendStream<B>;
    type BidiStream = BidiStream<B>;

    fn poll_open_bidi(
        &mut self,
        cx: &mut task::Context<'_>,
    ) -> Poll<Result<Self::BidiStream, StreamErrorIncoming>> {
        let bi = self.opening_bi.get_or_insert_with(|| {
            Box::pin(stream::unfold(self.conn.clone(), |conn| async {
                Some((conn.open_bi().await, conn))
            }))
        });
        let (send, recv) = ready!(bi.poll_next_unpin(cx))
            .expect("opening_bi unfold stream never returns None")
            .map_err(|e| StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: convert_connection_error(e),
            })?;
        Poll::Ready(Ok(BidiStream::new(send, recv, &self.stop_registry)))
    }

    fn poll_open_send(
        &mut self,
        cx: &mut task::Context<'_>,
    ) -> Poll<Result<Self::SendStream, StreamErrorIncoming>> {
        let uni = self.opening_uni.get_or_insert_with(|| {
            Box::pin(stream::unfold(self.conn.clone(), |conn| async {
                Some((conn.open_uni().await, conn))
            }))
        });
        let send = ready!(uni.poll_next_unpin(cx))
            .expect("opening_uni unfold stream never returns None")
            .map_err(|e| StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: convert_connection_error(e),
            })?;
        Poll::Ready(Ok(SendStream::new_uni(send)))
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        self.conn.close(
            VarInt::from_u64(code.value()).unwrap_or(VarInt::MAX),
            reason,
        );
    }
}

impl Clone for OpenStreams {
    fn clone(&self) -> Self {
        Self {
            conn: self.conn.clone(),
            stop_registry: Arc::clone(&self.stop_registry),
            opening_bi: None,
            opening_uni: None,
        }
    }
}

/// Bidirectional QUIC stream backed by `noq`, splittable into independent send and receive halves.
pub struct BidiStream<B>
where
    B: Buf,
{
    send: SendStream<B>,
    recv: RecvStream,
}

impl<B> BidiStream<B>
where
    B: Buf,
{
    fn new(
        send: noq::SendStream,
        recv: noq::RecvStream,
        stop_registry: &Arc<StreamStopRegistry>,
    ) -> Self {
        Self {
            send: SendStream::new_bidi(send, Arc::clone(stop_registry)),
            recv: RecvStream::new_bidi(recv),
        }
    }
}

impl<B> quic::BidiStream<B> for BidiStream<B>
where
    B: Buf,
{
    type SendStream = SendStream<B>;
    type RecvStream = RecvStream;

    fn split(self) -> (Self::SendStream, Self::RecvStream) {
        (self.send, self.recv)
    }
}

impl<B: Buf> quic::RecvStream for BidiStream<B> {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        cx: &mut task::Context<'_>,
    ) -> Poll<Result<Option<Self::Buf>, StreamErrorIncoming>> {
        self.recv.poll_data(cx)
    }

    fn stop_sending(&mut self, error_code: u64) {
        self.recv.stop_sending(error_code);
    }

    fn recv_id(&self) -> StreamId {
        self.recv.recv_id()
    }
}

impl<B> quic::SendStream<B> for BidiStream<B>
where
    B: Buf,
{
    fn poll_ready(&mut self, cx: &mut task::Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.send.poll_ready(cx)
    }

    fn poll_finish(&mut self, cx: &mut task::Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.send.poll_finish(cx)
    }

    fn reset(&mut self, reset_code: u64) {
        self.send.reset(reset_code);
    }

    fn send_data<D: Into<WriteBuf<B>>>(&mut self, data: D) -> Result<(), StreamErrorIncoming> {
        self.send.send_data(data)
    }

    fn send_id(&self) -> StreamId {
        self.send.send_id()
    }
}

impl<B> quic::SendStreamUnframed<B> for BidiStream<B>
where
    B: Buf,
{
    fn poll_send<D: Buf>(
        &mut self,
        cx: &mut task::Context<'_>,
        buf: &mut D,
    ) -> Poll<Result<usize, StreamErrorIncoming>> {
        self.send.poll_send(cx, buf)
    }
}

impl<B> quic::Is0rtt for BidiStream<B>
where
    B: Buf,
{
    fn is_0rtt(&self) -> bool {
        self.recv.is_0rtt()
    }
}

/// Receive half backed directly by [`noq::RecvStream`].
///
/// Unlike upstream `h3-quinn`, this keeps the [`noq::RecvStream`] handle directly
/// owned across pending reads so [`quic::RecvStream::stop_sending`] transmits
/// `STOP_SENDING` immediately rather than deferring until the next chunk or falling
/// back to QUIC error code zero on drop.
pub struct RecvStream {
    stream: noq::RecvStream,
    id: StreamId,
    is_0rtt: bool,
    finished_or_stopped: bool,
    stop_unfinished_on_drop: Option<VarInt>,
}

impl RecvStream {
    /// Creates a receive stream for an HTTP/3 bidirectional request/response stream.
    ///
    /// Dropping before EOF without an explicit `stop_sending` emits
    /// `STOP_SENDING(H3_REQUEST_CANCELLED)` (`0x10c`) rather than code zero.
    pub fn new_bidi(stream: noq::RecvStream) -> Self {
        Self::new_inner(
            stream,
            Some(
                VarInt::from_u64(Code::H3_REQUEST_CANCELLED.value())
                    .expect("H3_REQUEST_CANCELLED fits in QUIC VarInt"),
            ),
        )
    }

    /// Creates a receive stream for a unidirectional HTTP/3 stream (control / QPACK / GREASE).
    pub fn new_uni(stream: noq::RecvStream) -> Self {
        Self::new_inner(stream, None)
    }

    fn new_inner(stream: noq::RecvStream, stop_unfinished_on_drop: Option<VarInt>) -> Self {
        let id = u64::from(stream.id())
            .try_into()
            .expect("noq StreamId fits in h3 StreamId");
        let is_0rtt = stream.is_0rtt();
        Self {
            stream,
            id,
            is_0rtt,
            finished_or_stopped: false,
            stop_unfinished_on_drop,
        }
    }

    /// Returns a reference to the underlying [`noq::RecvStream`].
    pub fn inner(&self) -> &noq::RecvStream {
        &self.stream
    }
}

impl Drop for RecvStream {
    fn drop(&mut self) {
        if !self.finished_or_stopped
            && let Some(code) = self.stop_unfinished_on_drop
        {
            self.finished_or_stopped = true;
            let _ = self.stream.stop(code);
        }
    }
}

impl quic::RecvStream for RecvStream {
    type Buf = Bytes;

    fn poll_data(
        &mut self,
        cx: &mut task::Context<'_>,
    ) -> Poll<Result<Option<Self::Buf>, StreamErrorIncoming>> {
        if self.finished_or_stopped {
            return Poll::Ready(Ok(None));
        }
        // `noq::RecvStream::read_chunk` is cancel-safe and stateless across polls:
        // polling it under a single-poll mutable borrow registers `cx.waker()` on
        // `Poll::Pending` while keeping `self.stream` immediately accessible for
        // `stop_sending`.
        let mut read = std::pin::pin!(self.stream.read_chunk(usize::MAX));
        match read.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(Some(bytes))) => Poll::Ready(Ok(Some(bytes))),
            Poll::Ready(Ok(None)) => {
                self.finished_or_stopped = true;
                Poll::Ready(Ok(None))
            }
            Poll::Ready(Err(err)) => {
                self.finished_or_stopped = true;
                Poll::Ready(Err(convert_read_error_to_stream_error(err)))
            }
        }
    }

    fn stop_sending(&mut self, error_code: u64) {
        if self.finished_or_stopped {
            return;
        }
        self.finished_or_stopped = true;
        let code = VarInt::from_u64(error_code).unwrap_or(VarInt::MAX);
        let _ = self.stream.stop(code);
    }

    fn recv_id(&self) -> StreamId {
        self.id
    }
}

impl quic::Is0rtt for RecvStream {
    fn is_0rtt(&self) -> bool {
        self.is_0rtt
    }
}

/// Send half backed by [`noq::SendStream`].
pub struct SendStream<B: Buf> {
    stream: noq::SendStream,
    writing: Option<WriteBuf<B>>,
    id: StreamId,
    is_bidi: bool,
    wrote_any_bytes: bool,
    finished_or_reset: bool,
    stop_registry: Option<Arc<StreamStopRegistry>>,
}

impl<B> SendStream<B>
where
    B: Buf,
{
    fn new_bidi(stream: noq::SendStream, stop_registry: Arc<StreamStopRegistry>) -> Self {
        let id: StreamId = u64::from(stream.id())
            .try_into()
            .expect("noq StreamId fits in h3 StreamId");
        stop_registry.insert(id, stream.stopped());
        Self {
            stream,
            writing: None,
            id,
            is_bidi: true,
            wrote_any_bytes: false,
            finished_or_reset: false,
            stop_registry: Some(stop_registry),
        }
    }

    fn new_uni(stream: noq::SendStream) -> Self {
        let id: StreamId = u64::from(stream.id())
            .try_into()
            .expect("noq StreamId fits in h3 StreamId");
        Self {
            stream,
            writing: None,
            id,
            is_bidi: false,
            wrote_any_bytes: false,
            finished_or_reset: false,
            stop_registry: None,
        }
    }
}

impl<B: Buf> Drop for SendStream<B> {
    fn drop(&mut self) {
        // Sending FIN on an HTTP/3 bidirectional stream that has either written zero frames
        // (`H3_FRAME_UNEXPECTED` / `H3_REQUEST_INCOMPLETE`) or still has an unfinished frame
        // buffered in `self.writing` (truncated frame -> connection-fatal `H3_FRAME_ERROR`,
        // RFC 9114 §7.1) is a protocol violation. Reset with `H3_REQUEST_CANCELLED` instead of
        // letting `noq::SendStream::drop` emit an implicit FIN.
        if self.is_bidi
            && !self.finished_or_reset
            && (!self.wrote_any_bytes || self.writing.is_some())
        {
            self.writing = None;
            self.finished_or_reset = true;
            let code = VarInt::from_u64(Code::H3_REQUEST_CANCELLED.value())
                .expect("H3_REQUEST_CANCELLED fits in QUIC VarInt");
            let _ = self.stream.reset(code);
        }
        if let Some(registry) = &self.stop_registry {
            registry.remove(self.id);
        }
    }
}

impl<B> quic::SendStream<B> for SendStream<B>
where
    B: Buf,
{
    fn poll_ready(&mut self, cx: &mut task::Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        if let Some(ref mut data) = self.writing {
            while data.has_remaining() {
                let stream = Pin::new(&mut self.stream);
                let written = match ready!(stream.poll_write(cx, data.chunk())) {
                    Ok(written) => written,
                    Err(err) => {
                        self.writing = None;
                        return Poll::Ready(Err(convert_write_error_to_stream_error(err)));
                    }
                };
                if written > 0 {
                    self.wrote_any_bytes = true;
                }
                data.advance(written);
            }
        }
        self.writing = None;
        Poll::Ready(Ok(()))
    }

    fn poll_finish(&mut self, cx: &mut task::Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        ready!(self.poll_ready(cx))?;
        self.finished_or_reset = true;
        Poll::Ready(
            self.stream
                .finish()
                .map_err(|e| StreamErrorIncoming::Unknown(Box::new(e))),
        )
    }

    fn reset(&mut self, reset_code: u64) {
        self.writing = None;
        self.finished_or_reset = true;
        let _ = self
            .stream
            .reset(VarInt::from_u64(reset_code).unwrap_or(VarInt::MAX));
    }

    fn send_data<D: Into<WriteBuf<B>>>(&mut self, data: D) -> Result<(), StreamErrorIncoming> {
        if self.writing.is_some() {
            return Err(StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ConnectionErrorIncoming::InternalError(
                    "send_data called while send stream is not ready".to_string(),
                ),
            });
        }
        self.writing = Some(data.into());
        Ok(())
    }

    fn send_id(&self) -> StreamId {
        self.id
    }
}

impl<B> quic::SendStreamUnframed<B> for SendStream<B>
where
    B: Buf,
{
    fn poll_send<D: Buf>(
        &mut self,
        cx: &mut task::Context<'_>,
        buf: &mut D,
    ) -> Poll<Result<usize, StreamErrorIncoming>> {
        if self.writing.is_some() {
            return Poll::Ready(Err(StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: ConnectionErrorIncoming::InternalError(
                    "poll_send called while send stream is not ready".to_string(),
                ),
            }));
        }

        let stream = Pin::new(&mut self.stream);
        match ready!(stream.poll_write(cx, buf.chunk())) {
            Ok(written) => {
                if written > 0 {
                    self.wrote_any_bytes = true;
                }
                buf.advance(written);
                Poll::Ready(Ok(written))
            }
            Err(err) => Poll::Ready(Err(convert_write_error_to_stream_error(err))),
        }
    }
}

pub(crate) fn convert_connection_error(e: noq::ConnectionError) -> ConnectionErrorIncoming {
    match e {
        noq::ConnectionError::ApplicationClosed(application_close) => {
            ConnectionErrorIncoming::ApplicationClose {
                error_code: application_close.error_code.into_inner(),
            }
        }
        noq::ConnectionError::ConnectionClosed(connection_close) => {
            ConnectionErrorIncoming::ConnectionClosed {
                error_code: connection_close.error_code.into(),
            }
        }
        noq::ConnectionError::TimedOut => ConnectionErrorIncoming::Timeout,
        error @ (noq::ConnectionError::VersionMismatch
        | noq::ConnectionError::Reset
        | noq::ConnectionError::LocallyClosed
        | noq::ConnectionError::CidsExhausted
        | noq::ConnectionError::TransportError(_)) => {
            ConnectionErrorIncoming::Undefined(Arc::new(error))
        }
    }
}

pub(crate) fn convert_read_error_to_stream_error(error: ReadError) -> StreamErrorIncoming {
    match error {
        ReadError::Reset(var_int) => StreamErrorIncoming::StreamTerminated {
            error_code: var_int.into_inner(),
        },
        ReadError::ConnectionLost(connection_error) => {
            StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: convert_connection_error(connection_error),
            }
        }
        error @ (ReadError::ClosedStream | ReadError::ZeroRttRejected) => {
            StreamErrorIncoming::Unknown(Box::new(error))
        }
    }
}

pub(crate) fn convert_write_error_to_stream_error(error: WriteError) -> StreamErrorIncoming {
    match error {
        WriteError::Stopped(var_int) => StreamErrorIncoming::StreamTerminated {
            error_code: var_int.into_inner(),
        },
        WriteError::ConnectionLost(connection_error) => {
            StreamErrorIncoming::ConnectionErrorIncoming {
                connection_error: convert_connection_error(connection_error),
            }
        }
        error @ (WriteError::ClosedStream | WriteError::ZeroRttRejected) => {
            StreamErrorIncoming::Unknown(Box::new(error))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::convert_connection_error;
    use h3::quic::ConnectionErrorIncoming;
    use noq::{ConnectionClose, ConnectionError, TransportErrorCode};

    #[test]
    fn connection_closed_maps_to_structured_variant() {
        let error = ConnectionError::ConnectionClosed(ConnectionClose {
            error_code: TransportErrorCode::NO_ERROR,
            frame_type: noq_proto::MaybeFrame::None,
            reason: Default::default(),
        });

        assert!(matches!(
            convert_connection_error(error),
            ConnectionErrorIncoming::ConnectionClosed { error_code: 0 }
        ));
    }

    #[test]
    fn types_satisfy_send_bounds() {
        fn assert_send<T: Send>() {}
        assert_send::<super::Connection>();
        assert_send::<super::OpenStreams>();
        assert_send::<super::BidiStream<bytes::Bytes>>();
        assert_send::<super::RecvStream>();
        assert_send::<super::SendStream<bytes::Bytes>>();
    }
}

//! Streaming `http_body::Body` adapters and cancellation handles over `h3` + `h3_noq`.

use std::{
    fmt,
    pin::Pin,
    task::{Context, Poll, ready},
};

use bytes::{Buf, Bytes};
use h3::{error::Code, quic::StreamId};
use http::{HeaderMap, header};
use http_body::Frame;
use tokio::sync::watch;

use crate::h3_noq;

/// Error yielded while reading an HTTP/3 request or response [`http_body::Body`].
#[derive(Debug)]
pub enum H3BodyError {
    /// The remote peer terminated the stream with an explicit HTTP/3 or QUIC error code
    /// (for example `Code::H3_REQUEST_CANCELLED` / `0x10c`).
    RemoteTerminate(Code),
    /// Local HTTP/3 stream protocol error.
    StreamProtocol { code: Code, reason: String },
    /// Received trailers exceeded the configured `max_field_section_size`.
    HeaderTooBig { actual_size: u64, max_size: u64 },
    /// Underlying HTTP/3 or QUIC connection or stream error.
    Stream(h3::error::StreamError),
}

impl H3BodyError {
    /// Returns the peer-sent error code if the peer terminated the stream.
    pub fn remote_error_code(&self) -> Option<Code> {
        match self {
            Self::RemoteTerminate(code) => Some(*code),
            _ => None,
        }
    }

    /// Returns `true` if the peer terminated the stream with `H3_REQUEST_CANCELLED` (`0x10c`).
    pub fn is_request_cancelled(&self) -> bool {
        self.remote_error_code() == Some(Code::H3_REQUEST_CANCELLED)
    }
}

impl fmt::Display for H3BodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RemoteTerminate(code) => write!(f, "HTTP/3 stream terminated by peer: {code}"),
            Self::StreamProtocol { code, reason } => {
                write!(f, "HTTP/3 stream protocol error ({code}): {reason}")
            }
            Self::HeaderTooBig {
                actual_size,
                max_size,
            } => write!(
                f,
                "HTTP/3 field section size {actual_size} exceeds limit {max_size}"
            ),
            Self::Stream(err) => write!(f, "HTTP/3 stream error: {err}"),
        }
    }
}

impl std::error::Error for H3BodyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Stream(err) => Some(err),
            Self::RemoteTerminate(_) | Self::StreamProtocol { .. } | Self::HeaderTooBig { .. } => {
                None
            }
        }
    }
}

impl From<h3::error::StreamError> for H3BodyError {
    fn from(err: h3::error::StreamError) -> Self {
        match err {
            h3::error::StreamError::RemoteTerminate { code, .. } => Self::RemoteTerminate(code),
            h3::error::StreamError::StreamError { code, reason, .. } => {
                Self::StreamProtocol { code, reason }
            }
            h3::error::StreamError::HeaderTooBig {
                actual_size,
                max_size,
                ..
            } => Self::HeaderTooBig {
                actual_size,
                max_size,
            },
            other => Self::Stream(other),
        }
    }
}

/// Signal sent to cancel an in-flight streaming upload task on the client side.
#[derive(Clone, Debug)]
pub(crate) struct UploadCancelSignal {
    tx: watch::Sender<Option<Code>>,
}

impl UploadCancelSignal {
    pub(crate) fn new() -> (Self, watch::Receiver<Option<Code>>) {
        let (tx, rx) = watch::channel(None);
        (Self { tx }, rx)
    }

    pub(crate) fn cancel(&self, code: Code) {
        self.tx.send_if_modified(|current| {
            if current.is_some() {
                false
            } else {
                *current = Some(code);
                true
            }
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecvPhase {
    Data,
    Trailers,
    Done,
}

/// Streaming HTTP/3 response body implementing [`http_body::Body`].
///
/// Streams `DATA` chunks and trailing `HEADERS` without buffering whole bodies.
/// Keeps the underlying `noq::RecvStream` accessible during pending reads so calling
/// [`H3ResponseBody::cancel`], calling [`H3ResponseBody::stop_sending`], or dropping the
/// body before end-of-stream immediately sends `STOP_SENDING(H3_REQUEST_CANCELLED)`
/// (`0x10c`) and resets any still-unfinished request upload with `H3_REQUEST_CANCELLED`.
pub struct H3ResponseBody {
    recv: h3::client::RequestStream<h3_noq::RecvStream, Bytes>,
    phase: RecvPhase,
    upload_cancel: Option<UploadCancelSignal>,
}

impl H3ResponseBody {
    pub(crate) fn new(
        recv: h3::client::RequestStream<h3_noq::RecvStream, Bytes>,
        upload_cancel: Option<UploadCancelSignal>,
    ) -> Self {
        Self {
            recv,
            phase: RecvPhase::Data,
            upload_cancel,
        }
    }

    /// Returns the QUIC stream identifier carrying this HTTP/3 response.
    pub fn stream_id(&self) -> StreamId {
        self.recv.id()
    }

    /// Immediately stops receiving with `code` and cancels any unfinished request upload
    /// with the same code.
    pub fn stop_sending(&mut self, code: Code) {
        if self.phase != RecvPhase::Done {
            self.phase = RecvPhase::Done;
            self.recv.stop_sending(code);
        }
        if let Some(cancel) = self.upload_cancel.take() {
            cancel.cancel(code);
        }
    }

    /// Immediately cancels this HTTP/3 request/response with `H3_REQUEST_CANCELLED` (`0x10c`).
    pub fn cancel(&mut self) {
        self.stop_sending(Code::H3_REQUEST_CANCELLED);
    }
}

impl fmt::Debug for H3ResponseBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H3ResponseBody")
            .field("stream_id", &self.recv.id())
            .field("phase", &self.phase)
            .finish()
    }
}

impl Drop for H3ResponseBody {
    fn drop(&mut self) {
        if self.phase != RecvPhase::Done {
            self.stop_sending(Code::H3_REQUEST_CANCELLED);
        }
    }
}

impl http_body::Body for H3ResponseBody {
    type Data = Bytes;
    type Error = H3BodyError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        loop {
            match this.phase {
                RecvPhase::Data => match ready!(this.recv.poll_recv_data(cx)) {
                    Ok(Some(mut buf)) => {
                        let remaining = buf.remaining();
                        if remaining == 0 {
                            continue;
                        }
                        let bytes = buf.copy_to_bytes(remaining);
                        return Poll::Ready(Some(Ok(Frame::data(bytes))));
                    }
                    Ok(None) => {
                        this.phase = RecvPhase::Trailers;
                    }
                    Err(err) => {
                        this.phase = RecvPhase::Done;
                        if let Some(cancel) = this.upload_cancel.take() {
                            cancel.cancel(Code::H3_REQUEST_CANCELLED);
                        }
                        return Poll::Ready(Some(Err(err.into())));
                    }
                },
                RecvPhase::Trailers => match ready!(this.recv.poll_recv_trailers(cx)) {
                    Ok(Some(trailers)) => {
                        this.phase = RecvPhase::Done;
                        return Poll::Ready(Some(Ok(Frame::trailers(trailers))));
                    }
                    Ok(None) => {
                        this.phase = RecvPhase::Done;
                        return Poll::Ready(None);
                    }
                    Err(err) => {
                        this.phase = RecvPhase::Done;
                        if let Some(cancel) = this.upload_cancel.take() {
                            cancel.cancel(Code::H3_REQUEST_CANCELLED);
                        }
                        return Poll::Ready(Some(Err(err.into())));
                    }
                },
                RecvPhase::Done => return Poll::Ready(None),
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.phase == RecvPhase::Done
    }
}

/// Streaming HTTP/3 request body passed to server handlers, implementing [`http_body::Body`].
///
/// Streams request `DATA` chunks and trailing `HEADERS` without buffering whole bodies.
/// Dropping before end-of-stream immediately sends `STOP_SENDING(H3_REQUEST_CANCELLED)` (`0x10c`)
/// so the uploading client stops transmitting and releases flow-control credit.
pub struct H3RequestBody {
    recv: h3::server::RequestStream<h3_noq::RecvStream, Bytes>,
    phase: RecvPhase,
}

impl H3RequestBody {
    pub(crate) fn new(recv: h3::server::RequestStream<h3_noq::RecvStream, Bytes>) -> Self {
        Self {
            recv,
            phase: RecvPhase::Data,
        }
    }

    /// Returns the QUIC stream identifier carrying this HTTP/3 request.
    pub fn stream_id(&self) -> StreamId {
        self.recv.id()
    }

    /// Immediately instructs the client to stop sending on this stream with `code`.
    pub fn stop_sending(&mut self, code: Code) {
        if self.phase != RecvPhase::Done {
            self.phase = RecvPhase::Done;
            self.recv.stop_sending(code);
        }
    }

    /// Immediately stops reading this request body with `H3_REQUEST_CANCELLED` (`0x10c`).
    pub fn cancel(&mut self) {
        self.stop_sending(Code::H3_REQUEST_CANCELLED);
    }
}

impl fmt::Debug for H3RequestBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("H3RequestBody")
            .field("stream_id", &self.recv.id())
            .field("phase", &self.phase)
            .finish()
    }
}

impl Drop for H3RequestBody {
    fn drop(&mut self) {
        if self.phase != RecvPhase::Done {
            self.stop_sending(Code::H3_REQUEST_CANCELLED);
        }
    }
}

impl http_body::Body for H3RequestBody {
    type Data = Bytes;
    type Error = H3BodyError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        loop {
            match this.phase {
                RecvPhase::Data => match ready!(this.recv.poll_recv_data(cx)) {
                    Ok(Some(mut buf)) => {
                        let remaining = buf.remaining();
                        if remaining == 0 {
                            continue;
                        }
                        let bytes = buf.copy_to_bytes(remaining);
                        return Poll::Ready(Some(Ok(Frame::data(bytes))));
                    }
                    Ok(None) => {
                        this.phase = RecvPhase::Trailers;
                    }
                    Err(err) => {
                        this.phase = RecvPhase::Done;
                        return Poll::Ready(Some(Err(err.into())));
                    }
                },
                RecvPhase::Trailers => match ready!(this.recv.poll_recv_trailers(cx)) {
                    Ok(Some(trailers)) => {
                        this.phase = RecvPhase::Done;
                        return Poll::Ready(Some(Ok(Frame::trailers(trailers))));
                    }
                    Ok(None) => {
                        this.phase = RecvPhase::Done;
                        return Poll::Ready(None);
                    }
                    Err(err) => {
                        this.phase = RecvPhase::Done;
                        return Poll::Ready(Some(Err(err.into())));
                    }
                },
                RecvPhase::Done => return Poll::Ready(None),
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.phase == RecvPhase::Done
    }
}

/// Removes HTTP/1.1 connection-specific headers forbidden on HTTP/3 (RFC 9114 §4.2).
pub(crate) fn strip_connection_specific_headers(headers: &mut HeaderMap) {
    for name in [
        header::CONNECTION,
        header::HeaderName::from_static("keep-alive"),
        header::HeaderName::from_static("proxy-connection"),
        header::TRANSFER_ENCODING,
        header::UPGRADE,
    ] {
        headers.remove(name);
    }
    if let Some(te) = headers.get(header::TE)
        && !te
            .to_str()
            .is_ok_and(|value| value.eq_ignore_ascii_case("trailers"))
    {
        headers.remove(header::TE);
    }
}

//! Bounded HTTP/3 client and server bridges over [`crate::h3_noq`] behind standard
//! `http::Request`, `http::Response`, `http_body::Body`, and `tower_service::Service`
//! interfaces (Spec #1168 shipping condition 3, #1184).

mod body;
mod client;
mod limits;
mod pump;
mod server;

use h3::{error::Code, quic::StreamId};

pub use body::{H3BodyError, H3RequestBody, H3ResponseBody};
pub use client::{H3Client, H3ClientDriver, H3ClientError, H3SendError};
pub use limits::{
    DEFAULT_CLOSE_HEARD_TIMEOUT, DEFAULT_GRACEFUL_SHUTDOWN_TIMEOUT, DEFAULT_HEADER_READ_TIMEOUT,
    DEFAULT_MAX_CONCURRENT_UNI_STREAMS, DEFAULT_MAX_FIELD_SECTION_SIZE,
    DEFAULT_MAX_FRAME_CHUNK_BYTES, H3ConfigError, H3Limits,
};
pub use server::{H3ServerConnection, H3ServerError, H3ServerHandle};

/// Re-exported HTTP/3 error code type (`H3_REQUEST_CANCELLED = 0x10c`, `H3_NO_ERROR = 0x100`, etc.).
pub type H3ErrorCode = Code;

/// Re-exported HTTP/3 / QUIC stream identifier.
pub type H3StreamId = StreamId;

/// Observable stream lifecycle event emitted to optional bounded observers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum H3StreamEvent {
    /// The peer sent `STOP_SENDING(code)` for our sending half on `stream_id`.
    PeerStoppedSending { stream_id: StreamId, code: Code },
    /// This endpoint reset its unfinished sending half on `stream_id` with `code`.
    LocalResetSend { stream_id: StreamId, code: Code },
    /// The stream finished cleanly (`FIN` sent).
    Completed { stream_id: StreamId },
    /// Incoming request header resolution failed or timed out.
    HeaderResolutionFailed {
        stream_id: Option<StreamId>,
        reason: String,
    },
}

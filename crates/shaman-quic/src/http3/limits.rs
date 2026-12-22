//! Bounded configuration and QUIC transport limits for Shaman's HTTP/3 bridge.

use std::{fmt, time::Duration};

use noq::VarInt;
use shaman_pairing::{CONNECTION_WINDOW, STREAM_WINDOW, STREAMS_IN_ALL};

/// Default maximum HTTP/3 header or trailer field section size (16 KiB, matching Shaman's HTTP/2).
pub const DEFAULT_MAX_FIELD_SECTION_SIZE: u64 = 16 * 1024;

/// Default maximum concurrent unidirectional streams accepted from the peer
/// (control + QPACK encoder + QPACK decoder + GREASE + small headroom).
pub const DEFAULT_MAX_CONCURRENT_UNI_STREAMS: u32 = 8;

/// Default maximum bytes written in a single HTTP/3 `DATA` frame chunk so large buffers
/// cannot bypass per-stream flow-control backpressure or starve sibling streams.
pub const DEFAULT_MAX_FRAME_CHUNK_BYTES: usize = 64 * 1024;

/// Default deadline for reading incoming request headers on a newly accepted stream.
pub const DEFAULT_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Default deadline for draining in-flight streams after initiating graceful `GOAWAY` shutdown.
pub const DEFAULT_GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Default bound on waiting for peers to hear that their connections were closed. A peer that
/// answers takes one round trip; one that has gone, such as a sleeping phone, takes all of it.
pub const DEFAULT_CLOSE_HEARD_TIMEOUT: Duration = Duration::from_millis(250);

/// Validation failure returned by [`H3Limits::validate`] or [`H3Limits::apply_to_transport_config`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum H3ConfigError {
    /// A required bound was zero.
    ZeroBound { field: &'static str },
    /// `max_concurrent_uni_streams` is below the minimum required by RFC 9114 §6.2
    /// (3 without GREASE, 4 with GREASE).
    InsufficientUniStreams { configured: u32, minimum: u32 },
    /// `connection_receive_window` must be at least `stream_receive_window`.
    ConnectionWindowSmallerThanStreamWindow {
        connection_receive_window: u32,
        stream_receive_window: u32,
    },
    /// `max_field_section_size` exceeds the QUIC 62-bit `VarInt` maximum.
    FieldSectionSizeOutOfRange { configured: u64, maximum: u64 },
}

impl fmt::Display for H3ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroBound { field } => write!(f, "HTTP/3 limit `{field}` must be non-zero"),
            Self::InsufficientUniStreams {
                configured,
                minimum,
            } => write!(
                f,
                "HTTP/3 `max_concurrent_uni_streams` ({configured}) must be at least {minimum}"
            ),
            Self::ConnectionWindowSmallerThanStreamWindow {
                connection_receive_window,
                stream_receive_window,
            } => write!(
                f,
                "HTTP/3 `connection_receive_window` ({connection_receive_window}) must be at least `stream_receive_window` ({stream_receive_window})"
            ),
            Self::FieldSectionSizeOutOfRange {
                configured,
                maximum,
            } => write!(
                f,
                "HTTP/3 `max_field_section_size` ({configured}) exceeds QUIC VarInt maximum ({maximum})"
            ),
        }
    }
}

impl std::error::Error for H3ConfigError {}

/// Explicit bounds for headers, streams, flow control, queues, and injectable timeouts on
/// an HTTP/3 connection (Spec #1168 shipping condition 3, #1184).
///
/// Defaults match Shaman's existing HTTP/2 pairing transport windows (`STREAMS_IN_ALL = 101`,
/// `STREAM_WINDOW = 256 KiB`, `CONNECTION_WINDOW = 101 * 256 KiB`, 16 KiB header section cap)
/// and explicitly disable unbounded `h3` extension stream buffering (`max_buffered_extension_streams = 0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct H3Limits {
    /// Maximum HTTP/3 header or trailer field section size in bytes (RFC 9114 §4.2.2).
    pub max_field_section_size: u64,
    /// Maximum concurrent bidirectional request streams allowed by QUIC transport parameters.
    pub max_concurrent_bidi_streams: u32,
    /// Maximum concurrent unidirectional streams allowed by QUIC transport parameters.
    pub max_concurrent_uni_streams: u32,
    /// Per-stream QUIC receive flow-control window in bytes.
    pub stream_receive_window: u32,
    /// Connection-wide QUIC receive flow-control window in bytes.
    pub connection_receive_window: u32,
    /// Connection-wide QUIC send flow-control window in bytes.
    pub send_window: u64,
    /// Maximum incoming extension streams buffered in `h3` (0 disables buffering).
    pub max_buffered_extension_streams: usize,
    /// Maximum concurrent server-side request-header resolutions in flight before
    /// per-stream tasks wait on a bounded permit (while keeping the control loop polling).
    pub max_pending_request_resolutions: usize,
    /// Maximum payload bytes emitted per HTTP/3 `DATA` frame write.
    pub max_frame_chunk_bytes: usize,
    /// Whether to emit RFC 9114 GREASE settings, frames, and unidirectional stream.
    pub send_grease: bool,
    /// Optional injectable deadline for resolving request headers on a server stream.
    pub header_read_timeout: Option<Duration>,
    /// Injectable deadline for draining in-flight requests after graceful `GOAWAY` shutdown.
    pub graceful_shutdown_timeout: Duration,
    /// Injectable bound on waiting, as a server stops, for its peers to hear that their
    /// connections were closed.
    pub close_heard_timeout: Duration,
}

impl Default for H3Limits {
    fn default() -> Self {
        Self {
            max_field_section_size: DEFAULT_MAX_FIELD_SECTION_SIZE,
            max_concurrent_bidi_streams: STREAMS_IN_ALL,
            max_concurrent_uni_streams: DEFAULT_MAX_CONCURRENT_UNI_STREAMS,
            stream_receive_window: STREAM_WINDOW,
            connection_receive_window: CONNECTION_WINDOW,
            send_window: u64::from(CONNECTION_WINDOW),
            max_buffered_extension_streams: 0,
            max_pending_request_resolutions: STREAMS_IN_ALL as usize,
            max_frame_chunk_bytes: DEFAULT_MAX_FRAME_CHUNK_BYTES,
            send_grease: true,
            header_read_timeout: Some(DEFAULT_HEADER_READ_TIMEOUT),
            graceful_shutdown_timeout: DEFAULT_GRACEFUL_SHUTDOWN_TIMEOUT,
            close_heard_timeout: DEFAULT_CLOSE_HEARD_TIMEOUT,
        }
    }
}

impl H3Limits {
    /// Sets the maximum header/trailer field section size in bytes.
    pub const fn with_max_field_section_size(mut self, bytes: u64) -> Self {
        self.max_field_section_size = bytes;
        self
    }

    /// Sets the maximum concurrent bidirectional request streams.
    pub const fn with_max_concurrent_bidi_streams(mut self, count: u32) -> Self {
        self.max_concurrent_bidi_streams = count;
        self
    }

    /// Sets the maximum concurrent unidirectional streams.
    pub const fn with_max_concurrent_uni_streams(mut self, count: u32) -> Self {
        self.max_concurrent_uni_streams = count;
        self
    }

    /// Sets the per-stream QUIC receive window in bytes.
    pub const fn with_stream_receive_window(mut self, bytes: u32) -> Self {
        self.stream_receive_window = bytes;
        self
    }

    /// Sets the connection-wide QUIC receive window in bytes.
    pub const fn with_connection_receive_window(mut self, bytes: u32) -> Self {
        self.connection_receive_window = bytes;
        self
    }

    /// Sets the connection-wide QUIC send window in bytes.
    pub const fn with_send_window(mut self, bytes: u64) -> Self {
        self.send_window = bytes;
        self
    }

    /// Sets the maximum buffered extension streams in `h3`.
    pub const fn with_max_buffered_extension_streams(mut self, count: usize) -> Self {
        self.max_buffered_extension_streams = count;
        self
    }

    /// Sets the bounded concurrency limit for server-side request header resolution.
    pub const fn with_max_pending_request_resolutions(mut self, count: usize) -> Self {
        self.max_pending_request_resolutions = count;
        self
    }

    /// Sets the maximum chunk size passed per `send_data` frame write.
    pub const fn with_max_frame_chunk_bytes(mut self, bytes: usize) -> Self {
        self.max_frame_chunk_bytes = bytes;
        self
    }

    /// Enables or disables HTTP/3 GREASE settings/frames/streams.
    pub const fn with_send_grease(mut self, enabled: bool) -> Self {
        self.send_grease = enabled;
        self
    }

    /// Sets the injectable server-side header read deadline.
    pub const fn with_header_read_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.header_read_timeout = timeout;
        self
    }

    /// Sets the injectable graceful shutdown drain deadline.
    pub const fn with_graceful_shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.graceful_shutdown_timeout = timeout;
        self
    }

    /// Sets the injectable bound on waiting for peers to hear a close.
    pub const fn with_close_heard_timeout(mut self, timeout: Duration) -> Self {
        self.close_heard_timeout = timeout;
        self
    }

    /// Validates all configured bounds fallibly without panicking.
    pub fn validate(&self) -> Result<(), H3ConfigError> {
        if self.max_field_section_size == 0 {
            return Err(H3ConfigError::ZeroBound {
                field: "max_field_section_size",
            });
        }
        if self.max_field_section_size > VarInt::MAX.into_inner() {
            return Err(H3ConfigError::FieldSectionSizeOutOfRange {
                configured: self.max_field_section_size,
                maximum: VarInt::MAX.into_inner(),
            });
        }
        if self.max_concurrent_bidi_streams == 0 {
            return Err(H3ConfigError::ZeroBound {
                field: "max_concurrent_bidi_streams",
            });
        }
        let min_uni = if self.send_grease { 4 } else { 3 };
        if self.max_concurrent_uni_streams < min_uni {
            return Err(H3ConfigError::InsufficientUniStreams {
                configured: self.max_concurrent_uni_streams,
                minimum: min_uni,
            });
        }
        if self.stream_receive_window == 0 {
            return Err(H3ConfigError::ZeroBound {
                field: "stream_receive_window",
            });
        }
        if self.connection_receive_window < self.stream_receive_window {
            return Err(H3ConfigError::ConnectionWindowSmallerThanStreamWindow {
                connection_receive_window: self.connection_receive_window,
                stream_receive_window: self.stream_receive_window,
            });
        }
        if self.send_window == 0 {
            return Err(H3ConfigError::ZeroBound {
                field: "send_window",
            });
        }
        if self.max_pending_request_resolutions == 0 {
            return Err(H3ConfigError::ZeroBound {
                field: "max_pending_request_resolutions",
            });
        }
        if self.max_frame_chunk_bytes == 0 {
            return Err(H3ConfigError::ZeroBound {
                field: "max_frame_chunk_bytes",
            });
        }
        Ok(())
    }

    /// Applies stream concurrency and flow-control bounds to a `noq::TransportConfig`.
    pub fn apply_to_transport_config(
        &self,
        config: &mut noq::TransportConfig,
    ) -> Result<(), H3ConfigError> {
        self.validate()?;
        config.max_concurrent_bidi_streams(VarInt::from_u32(self.max_concurrent_bidi_streams));
        config.max_concurrent_uni_streams(VarInt::from_u32(self.max_concurrent_uni_streams));
        config.stream_receive_window(VarInt::from_u32(self.stream_receive_window));
        config.receive_window(VarInt::from_u32(self.connection_receive_window));
        config.send_window(self.send_window);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_limits_are_valid_and_bounded() {
        let limits = H3Limits::default();
        assert_eq!(limits.validate(), Ok(()));
        assert_eq!(limits.max_field_section_size, 16 * 1024);
        assert_eq!(limits.max_concurrent_bidi_streams, STREAMS_IN_ALL);
        assert_eq!(limits.stream_receive_window, STREAM_WINDOW);
        assert_eq!(limits.connection_receive_window, CONNECTION_WINDOW);
        assert_eq!(limits.max_buffered_extension_streams, 0);
    }

    #[test]
    fn rejects_invalid_bounds_fallibly() {
        assert_eq!(
            H3Limits::default()
                .with_max_field_section_size(0)
                .validate(),
            Err(H3ConfigError::ZeroBound {
                field: "max_field_section_size"
            })
        );
        assert_eq!(
            H3Limits::default()
                .with_max_concurrent_uni_streams(3)
                .with_send_grease(true)
                .validate(),
            Err(H3ConfigError::InsufficientUniStreams {
                configured: 3,
                minimum: 4,
            })
        );
        assert_eq!(
            H3Limits::default()
                .with_max_concurrent_uni_streams(3)
                .with_send_grease(false)
                .validate(),
            Ok(())
        );
        assert_eq!(
            H3Limits::default()
                .with_stream_receive_window(64 * 1024)
                .with_connection_receive_window(32 * 1024)
                .validate(),
            Err(H3ConfigError::ConnectionWindowSmallerThanStreamWindow {
                connection_receive_window: 32 * 1024,
                stream_receive_window: 64 * 1024,
            })
        );
    }
}

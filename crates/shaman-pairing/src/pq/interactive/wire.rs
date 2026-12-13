//! Exact four-frame wire codec and strict bounded stream I/O for
//! `shaman-interactive/1` (ADR-0118, #1126, #1143).
//!
//! Frame layout (strict order, self-delimiting, no extra wrapper):
//! 1. `D -> L`: `0x01 || C` (`65` bytes)
//! 2. `L -> D`: `0x02 || Y` (`11` bytes)
//! 3. `D -> L`: `0x03 || X || salt` (`43` bytes)
//! 4. `D -> L`: `0x04 || F(invite)` (`1 + 4 + invite.len()` bytes; `invite.len()`
//!    is checked against `1..=32_768` BEFORE any allocation).

use std::{
    fmt, io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use super::codec::{
    COMMITMENT_LEN, SALT_LEN, SHARE_LEN, WipedArray, WipedBytes, WipedString, append_field,
};
use crate::invite_v2::{MAX_INVITE_ENCODED_BYTES, parse_invite_v2};

/// Frame 1 tag (`D -> L`): `0x01 || C`.
pub const FRAME_COMMITMENT: u8 = 0x01;
/// Frame 2 tag (`L -> D`): `0x02 || Y`.
pub const FRAME_RESPONSE: u8 = 0x02;
/// Frame 3 tag (`D -> L`): `0x03 || X || salt`.
pub const FRAME_OPENING: u8 = 0x03;
/// Frame 4 tag (`D -> L`): `0x04 || F(invite)`.
pub const FRAME_INVITE: u8 = 0x04;

/// Exact byte length of Frame 1 (`0x01 || C`).
pub const FRAME_COMMITMENT_LEN: usize = 1 + COMMITMENT_LEN;
/// Exact byte length of Frame 2 (`0x02 || Y`).
pub const FRAME_RESPONSE_LEN: usize = 1 + SHARE_LEN;
/// Exact byte length of Frame 3 (`0x03 || X || salt`).
pub const FRAME_OPENING_LEN: usize = 1 + SHARE_LEN + SALT_LEN;
/// Maximum byte length of the `invite` payload inside Frame 4 (`32,768` bytes).
pub const MAX_INVITE_FRAME_PAYLOAD: usize = MAX_INVITE_ENCODED_BYTES;

/// Wire-level framing failure on the interactive channel.
///
/// Never embeds secret shares, salts, codes, or invite bytes.
#[derive(Debug)]
pub enum WireError {
    /// Received a frame tag other than the single tag valid in the current state.
    UnexpectedFrame { expected: u8, actual: u8 },
    /// Received an oversized or zero-length Frame 4 invite length prefix
    /// (rejected before allocating the payload buffer).
    InvalidInviteLength { actual: u32, max: usize },
    /// Fixed-length frame slice did not match the exact expected size.
    WrongLength { expected: usize, actual: usize },
    /// Frame 4 payload was not valid UTF-8 or not a canonical `shaman-v2-` string.
    MalformedInvitePayload,
    /// Underlying stream closed prematurely or reported an I/O error.
    Io(io::Error),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedFrame { expected, actual } => {
                write!(
                    f,
                    "unexpected interactive frame tag 0x{actual:02x} (expected 0x{expected:02x})"
                )
            }
            Self::InvalidInviteLength { actual, max } => {
                write!(
                    f,
                    "invalid interactive invite frame length {actual} (must be 1..={max})"
                )
            }
            Self::WrongLength { expected, actual } => {
                write!(
                    f,
                    "invalid interactive frame length {actual} (expected {expected})"
                )
            }
            Self::MalformedInvitePayload => {
                f.write_str("interactive invite frame did not carry a canonical v2 invite")
            }
            Self::Io(err) => write!(f, "interactive stream I/O failed: {err}"),
        }
    }
}

impl std::error::Error for WireError {}

impl From<io::Error> for WireError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Encodes Frame 1 (`D -> L`): `0x01 || C`.
pub fn encode_commitment_frame(commitment: &[u8; COMMITMENT_LEN]) -> [u8; FRAME_COMMITMENT_LEN] {
    let mut frame = [0_u8; FRAME_COMMITMENT_LEN];
    frame[0] = FRAME_COMMITMENT;
    frame[1..].copy_from_slice(commitment);
    frame
}

/// Decodes a complete Frame 1 buffer (`0x01 || C`), rejecting wrong tags or lengths.
pub fn decode_commitment_frame(bytes: &[u8]) -> Result<[u8; COMMITMENT_LEN], WireError> {
    let Some(&tag) = bytes.first() else {
        return Err(WireError::WrongLength {
            expected: FRAME_COMMITMENT_LEN,
            actual: 0,
        });
    };
    if tag != FRAME_COMMITMENT {
        return Err(WireError::UnexpectedFrame {
            expected: FRAME_COMMITMENT,
            actual: tag,
        });
    }
    if bytes.len() != FRAME_COMMITMENT_LEN {
        return Err(WireError::WrongLength {
            expected: FRAME_COMMITMENT_LEN,
            actual: bytes.len(),
        });
    }
    let mut out = [0_u8; COMMITMENT_LEN];
    out.copy_from_slice(&bytes[1..]);
    Ok(out)
}

/// Encodes Frame 2 (`L -> D`): `0x02 || Y`.
pub fn encode_response_frame(y: &[u8; SHARE_LEN]) -> WipedArray<FRAME_RESPONSE_LEN> {
    let mut frame = [0_u8; FRAME_RESPONSE_LEN];
    frame[0] = FRAME_RESPONSE;
    frame[1..].copy_from_slice(y);
    WipedArray::new(frame)
}

/// Decodes a complete Frame 2 buffer (`0x02 || Y`), rejecting wrong tags or lengths.
pub fn decode_response_frame(bytes: &[u8]) -> Result<WipedArray<SHARE_LEN>, WireError> {
    let Some(&tag) = bytes.first() else {
        return Err(WireError::WrongLength {
            expected: FRAME_RESPONSE_LEN,
            actual: 0,
        });
    };
    if tag != FRAME_RESPONSE {
        return Err(WireError::UnexpectedFrame {
            expected: FRAME_RESPONSE,
            actual: tag,
        });
    }
    if bytes.len() != FRAME_RESPONSE_LEN {
        return Err(WireError::WrongLength {
            expected: FRAME_RESPONSE_LEN,
            actual: bytes.len(),
        });
    }
    let mut out = [0_u8; SHARE_LEN];
    out.copy_from_slice(&bytes[1..]);
    Ok(WipedArray::new(out))
}

/// Encodes Frame 3 (`D -> L`): `0x03 || X || salt`.
pub fn encode_opening_frame(
    x: &[u8; SHARE_LEN],
    salt: &[u8; SALT_LEN],
) -> WipedArray<FRAME_OPENING_LEN> {
    let mut frame = [0_u8; FRAME_OPENING_LEN];
    frame[0] = FRAME_OPENING;
    frame[1..1 + SHARE_LEN].copy_from_slice(x);
    frame[1 + SHARE_LEN..].copy_from_slice(salt);
    WipedArray::new(frame)
}

/// Decodes a complete Frame 3 buffer (`0x03 || X || salt`), rejecting wrong tags or lengths.
pub fn decode_opening_frame(
    bytes: &[u8],
) -> Result<(WipedArray<SHARE_LEN>, WipedArray<SALT_LEN>), WireError> {
    let Some(&tag) = bytes.first() else {
        return Err(WireError::WrongLength {
            expected: FRAME_OPENING_LEN,
            actual: 0,
        });
    };
    if tag != FRAME_OPENING {
        return Err(WireError::UnexpectedFrame {
            expected: FRAME_OPENING,
            actual: tag,
        });
    }
    if bytes.len() != FRAME_OPENING_LEN {
        return Err(WireError::WrongLength {
            expected: FRAME_OPENING_LEN,
            actual: bytes.len(),
        });
    }
    let mut x = [0_u8; SHARE_LEN];
    let mut salt = [0_u8; SALT_LEN];
    x.copy_from_slice(&bytes[1..1 + SHARE_LEN]);
    salt.copy_from_slice(&bytes[1 + SHARE_LEN..]);
    Ok((WipedArray::new(x), WipedArray::new(salt)))
}

/// Encodes Frame 4 (`D -> L`): `0x04 || F(invite)`.
///
/// Enforces the 32,768-byte cap and strict canonical `shaman-v2-` encoding
/// before building the wire buffer.
pub fn encode_invite_frame(invite: &str) -> Result<WipedBytes, WireError> {
    let raw = invite.as_bytes();
    if raw.is_empty() || raw.len() > MAX_INVITE_FRAME_PAYLOAD {
        return Err(WireError::InvalidInviteLength {
            actual: u32::try_from(raw.len()).unwrap_or(u32::MAX),
            max: MAX_INVITE_FRAME_PAYLOAD,
        });
    }
    parse_invite_v2(invite).map_err(|_| WireError::MalformedInvitePayload)?;
    let mut buf = Vec::with_capacity(1 + 4 + raw.len());
    buf.push(FRAME_INVITE);
    append_field(&mut buf, raw);
    Ok(WipedBytes::new(buf))
}

/// Decodes a complete Frame 4 buffer (`0x04 || F(invite)`), checking the tag
/// and length cap (`1..=32_768`) before copying or allocating the string and
/// rejecting trailing bytes.
pub fn decode_invite_frame(bytes: &[u8]) -> Result<WipedString, WireError> {
    let Some(&tag) = bytes.first() else {
        return Err(WireError::WrongLength {
            expected: 5,
            actual: 0,
        });
    };
    if tag != FRAME_INVITE {
        return Err(WireError::UnexpectedFrame {
            expected: FRAME_INVITE,
            actual: tag,
        });
    }
    if bytes.len() < 5 {
        return Err(WireError::WrongLength {
            expected: 5,
            actual: bytes.len(),
        });
    }
    let declared = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let declared_usize = validate_invite_length(declared)?;
    let expected_total = 5 + declared_usize;
    if bytes.len() != expected_total {
        return Err(WireError::WrongLength {
            expected: expected_total,
            actual: bytes.len(),
        });
    }
    let text = std::str::from_utf8(&bytes[5..]).map_err(|_| WireError::MalformedInvitePayload)?;
    Ok(WipedString::new(text.to_owned()))
}

fn validate_invite_length(declared: u32) -> Result<usize, WireError> {
    let len = usize::try_from(declared).map_err(|_| WireError::InvalidInviteLength {
        actual: declared,
        max: MAX_INVITE_FRAME_PAYLOAD,
    })?;
    if len == 0 || len > MAX_INVITE_FRAME_PAYLOAD {
        return Err(WireError::InvalidInviteLength {
            actual: declared,
            max: MAX_INVITE_FRAME_PAYLOAD,
        });
    }
    Ok(len)
}

/// Writes Frame 1 (`0x01 || C`) and flushes.
pub async fn write_commitment_frame<S: AsyncWrite + Unpin>(
    stream: &mut S,
    commitment: &[u8; COMMITMENT_LEN],
) -> Result<(), WireError> {
    let frame = encode_commitment_frame(commitment);
    stream.write_all(&frame).await?;
    stream.flush().await?;
    Ok(())
}

/// Reads Frame 1 (`0x01 || C`), checking the tag byte first.
pub async fn read_commitment_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<[u8; COMMITMENT_LEN], WireError> {
    let tag = read_expected_tag(stream, FRAME_COMMITMENT).await?;
    debug_assert_eq!(tag, FRAME_COMMITMENT);
    let mut commitment = [0_u8; COMMITMENT_LEN];
    stream.read_exact(&mut commitment).await?;
    Ok(commitment)
}

/// Writes Frame 2 (`0x02 || Y`) and flushes.
pub async fn write_response_frame<S: AsyncWrite + Unpin>(
    stream: &mut S,
    y: &[u8; SHARE_LEN],
) -> Result<(), WireError> {
    let frame = encode_response_frame(y);
    stream.write_all(frame.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

/// Reads Frame 2 (`0x02 || Y`), checking the tag byte first.
pub async fn read_response_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<WipedArray<SHARE_LEN>, WireError> {
    let tag = read_expected_tag(stream, FRAME_RESPONSE).await?;
    debug_assert_eq!(tag, FRAME_RESPONSE);
    let mut y = WipedArray::new([0_u8; SHARE_LEN]);
    stream.read_exact(y.as_mut_bytes()).await?;
    Ok(y)
}

/// Writes Frame 3 (`0x03 || X || salt`) and flushes.
pub async fn write_opening_frame<S: AsyncWrite + Unpin>(
    stream: &mut S,
    x: &[u8; SHARE_LEN],
    salt: &[u8; SALT_LEN],
) -> Result<(), WireError> {
    let frame = encode_opening_frame(x, salt);
    stream.write_all(frame.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

/// Reads Frame 3 (`0x03 || X || salt`), checking the tag byte first.
pub async fn read_opening_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<(WipedArray<SHARE_LEN>, WipedArray<SALT_LEN>), WireError> {
    let tag = read_expected_tag(stream, FRAME_OPENING).await?;
    debug_assert_eq!(tag, FRAME_OPENING);
    let mut x = WipedArray::new([0_u8; SHARE_LEN]);
    let mut salt = WipedArray::new([0_u8; SALT_LEN]);
    stream.read_exact(x.as_mut_bytes()).await?;
    stream.read_exact(salt.as_mut_bytes()).await?;
    Ok((x, salt))
}

/// Outcome of writing Frame 4 (`0x04 || F(invite)`), distinguishing clean
/// failure before any byte left from partial/uncertain delivery after at least
/// one byte was written.
#[derive(Debug)]
pub enum WriteInviteOutcome {
    /// All bytes of Frame 4 were written and flushed cleanly.
    Complete,
    /// Writing failed before any byte of Frame 4 entered the transport.
    FailedBeforeAnyByte(io::Error),
    /// At least one byte of Frame 4 was written to the transport before an I/O
    /// error occurred (delivery to the peer is uncertain).
    FailedAfterBytesSent(io::Error),
}

/// Writes Frame 4 (`0x04 || F(invite)`) while setting `any_byte_sent` the
/// moment the first byte is accepted by the underlying transport.
///
/// Using `any_byte_sent` allows serialized cancellation/disable/invalidation
/// racing with release to determine accurately whether zero bytes left or
/// delivery is uncertain.
pub async fn write_invite_frame_tracked<S: AsyncWrite + Unpin>(
    stream: &mut S,
    frame: &WipedBytes,
    any_byte_sent: &Arc<AtomicBool>,
) -> WriteInviteOutcome {
    let bytes = frame.as_slice();
    let mut written = 0usize;
    while written < bytes.len() {
        match stream.write(&bytes[written..]).await {
            Ok(0) => {
                let err = io::Error::new(
                    io::ErrorKind::WriteZero,
                    "interactive invite frame write returned zero bytes",
                );
                return if any_byte_sent.load(Ordering::Acquire) {
                    WriteInviteOutcome::FailedAfterBytesSent(err)
                } else {
                    WriteInviteOutcome::FailedBeforeAnyByte(err)
                };
            }
            Ok(n) => {
                any_byte_sent.store(true, Ordering::Release);
                written += n;
            }
            Err(err) => {
                return if any_byte_sent.load(Ordering::Acquire) {
                    WriteInviteOutcome::FailedAfterBytesSent(err)
                } else {
                    WriteInviteOutcome::FailedBeforeAnyByte(err)
                };
            }
        }
    }
    match stream.flush().await {
        Ok(()) => WriteInviteOutcome::Complete,
        Err(err) => WriteInviteOutcome::FailedAfterBytesSent(err),
    }
}

/// Reads Frame 4 (`0x04 || F(invite)`), enforcing the 32,768-byte cap BEFORE
/// allocating the payload buffer.
///
/// Does not validate the invite's serving pin or relay membership; callers
/// must perform full post-check validation via [`parse_invite_v2`].
pub async fn read_invite_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<WipedString, WireError> {
    let tag = read_expected_tag(stream, FRAME_INVITE).await?;
    debug_assert_eq!(tag, FRAME_INVITE);
    let mut len_buf = [0_u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let declared = u32::from_be_bytes(len_buf);
    let len = validate_invite_length(declared)?;
    let mut payload = vec![0_u8; len];
    if let Err(err) = stream.read_exact(&mut payload).await {
        super::codec::wipe_bytes(&mut payload);
        return Err(WireError::Io(err));
    }
    match String::from_utf8(payload) {
        Ok(text) => Ok(WipedString::new(text)),
        Err(err) => {
            let mut raw = err.into_bytes();
            super::codec::wipe_bytes(&mut raw);
            Err(WireError::MalformedInvitePayload)
        }
    }
}

/// Reads Frame 4 given its already-read first byte `tag` (used when an async
/// select reads the first byte under the human verification deadline and then
/// reads the remainder of the frame under the network deadline).
pub(crate) async fn read_invite_frame_after_tag<S: AsyncRead + Unpin>(
    stream: &mut S,
    tag: u8,
) -> Result<WipedString, WireError> {
    if tag != FRAME_INVITE {
        return Err(WireError::UnexpectedFrame {
            expected: FRAME_INVITE,
            actual: tag,
        });
    }
    let mut len_buf = [0_u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let declared = u32::from_be_bytes(len_buf);
    let len = validate_invite_length(declared)?;
    let mut payload = vec![0_u8; len];
    if let Err(err) = stream.read_exact(&mut payload).await {
        super::codec::wipe_bytes(&mut payload);
        return Err(WireError::Io(err));
    }
    match String::from_utf8(payload) {
        Ok(text) => Ok(WipedString::new(text)),
        Err(err) => {
            let mut raw = err.into_bytes();
            super::codec::wipe_bytes(&mut raw);
            Err(WireError::MalformedInvitePayload)
        }
    }
}

async fn read_expected_tag<S: AsyncRead + Unpin>(
    stream: &mut S,
    expected: u8,
) -> Result<u8, WireError> {
    let mut tag = [0_u8; 1];
    stream.read_exact(&mut tag).await?;
    if tag[0] != expected {
        return Err(WireError::UnexpectedFrame {
            expected,
            actual: tag[0],
        });
    }
    Ok(tag[0])
}

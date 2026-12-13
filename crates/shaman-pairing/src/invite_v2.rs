//! Version 2 Invite codec, typed 32-byte identity pin and OS-generated token
//! (ADR-0115, ADR-0118).
//!
//! One `shaman-v2-` string serves paste, terminal QR scanning, iPhone scanning,
//! pair-back and interactive delivery: lowercase `shaman-v2-` followed by
//! uppercase, unpadded RFC 4648 Base32 of the compact binary payload, bounded
//! at [`MAX_INVITE_ENCODED_BYTES`] (32 KiB) before issuance, allocation or
//! decoding everywhere.
//!
//! Compact binary payload layout (big-endian integers):
//! - 32 bytes: raw serving [`IdentityPin`]
//! - 32 bytes: raw OS-generated [`InviteToken`]
//! - 1 byte: UTF-8 hostname byte length (`1..=255`)
//! - `N` bytes: UTF-8 hostname (untrusted display hint)
//! - ordered unique way records to the end of the payload, each encoded as:
//!   - 1 byte: way type (`1` = IPv4 + u16 port, `2` = IPv6 + u16 port,
//!     `3` = HTTPS relay after `https://`, `4` = loopback HTTP relay after
//!     `http://`, `5` = nonzero u32 WSL vsock port)
//!   - 1 or 3 bytes: minimal byte length (`0..=254` directly, or `0xFF` then
//!     big-endian `u16` for `>= 255`)
//!   - `L` bytes: value
//!
//! Staged behind internal interfaces until the coordinated cutover (#1146).

use std::{
    collections::HashSet,
    fmt,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    ops::Deref,
    sync::atomic::{Ordering, compiler_fence},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use shaman_protocol::{InvitePreview, InviteText, RelayAddressError, Way};
use shaman_text::shown_text::{short_fingerprint, shown};
use subtle::ConstantTimeEq;

use crate::MAX_PEER_NAME_CHARS;

/// How every version 2 Invite string opens: lowercase, followed immediately by
/// uppercase unpadded RFC 4648 Base32 of the compact payload.
pub const INVITE_V2_PREFIX: &str = "shaman-v2-";

/// How every Invite string opens before its version tag.
const INVITE_PREFIX: &str = "shaman-";

/// The maximum complete encoded Invite string length in bytes, prefix included,
/// enforced before issuance, allocation or decoding everywhere.
pub const MAX_INVITE_ENCODED_BYTES: usize = 32 * 1024;

/// The maximum Base32 character count that fits after [`INVITE_V2_PREFIX`]
/// within [`MAX_INVITE_ENCODED_BYTES`].
const MAX_INVITE_BASE32_CHARS: usize = MAX_INVITE_ENCODED_BYTES - INVITE_V2_PREFIX.len();

/// The maximum compact binary payload length in bytes whose unpadded Base32
/// encoding plus [`INVITE_V2_PREFIX`] fits within [`MAX_INVITE_ENCODED_BYTES`].
///
/// 20,473 binary bytes encode to 32,757 Base32 characters (32,767 bytes with
/// prefix); 20,474 binary bytes encode to 32,759 Base32 characters (32,769
/// bytes with prefix), exceeding 32 KiB.
pub const MAX_INVITE_BINARY_BYTES: usize = (MAX_INVITE_BASE32_CHARS * 5) / 8;

const _: () = {
    assert!(INVITE_V2_PREFIX.len() == 10);
    assert!(MAX_INVITE_ENCODED_BYTES == 32_768);
    assert!(MAX_INVITE_BINARY_BYTES == 20_473);
    assert!(
        INVITE_V2_PREFIX.len() + base32_encoded_len(MAX_INVITE_BINARY_BYTES)
            <= MAX_INVITE_ENCODED_BYTES
    );
    assert!(
        INVITE_V2_PREFIX.len() + base32_encoded_len(MAX_INVITE_BINARY_BYTES + 1)
            > MAX_INVITE_ENCODED_BYTES
    );
};

/// Maximum UTF-8 byte length of a hostname carried in a v2 Invite (one `u8`).
pub const MAX_HOSTNAME_BYTES: usize = u8::MAX as usize;

/// Way record type byte for an IPv4 direct address (`[u8; 4]` + big-endian `u16` port).
pub const WAY_TYPE_IPV4: u8 = 1;
/// Way record type byte for an IPv6 direct address (`[u8; 16]` + big-endian `u16` port).
pub const WAY_TYPE_IPV6: u8 = 2;
/// Way record type byte for an HTTPS Relay address after `https://`.
pub const WAY_TYPE_HTTPS_RELAY: u8 = 3;
/// Way record type byte for a loopback-only HTTP Relay address after `http://`.
pub const WAY_TYPE_LOOPBACK_HTTP_RELAY: u8 = 4;
/// Way record type byte for a nonzero big-endian `u32` WSL vsock port.
pub const WAY_TYPE_WSL: u8 = 5;

/// Length marker byte introducing a big-endian `u16` extended length (`>= 255`).
pub const EXTENDED_LENGTH_MARKER: u8 = 0xFF;

/// Prefix of the enrolment client leaf's Common Name carrying an Invite token.
pub const ENROLLMENT_CN_PREFIX: &str = "shaman-invite-";

/// Exact character length of 32 raw bytes in unpadded base64url.
pub const ENROLLMENT_TOKEN_BASE64URL_LEN: usize = 43;

/// Message shown when an older `shaman-v1-` Invite is read.
pub const OLD_INVITE_MESSAGE: &str = "Update Shaman on the other machine and create a new invite.";

/// Message shown on a Server when a newer Invite format is read.
pub const NEWER_INVITE_VERSION_MESSAGE: &str =
    "That invite is from a newer Shaman; update Shaman here";

/// Message shown on a Server when a v2 Invite carries only unknown way types.
pub const NEWER_INVITE_WAYS_MESSAGE: &str =
    "That invite offers only ways a newer Shaman knows; update Shaman here";

/// Typed 32-byte serving identity fingerprint pinned by a v2 Invite.
///
/// Binary references use the raw 32 bytes; text references use 64 lowercase hex
/// digits. Kept as a minimal `[u8; 32]` newtype so it unifies cleanly with the
/// shared canonical identity fingerprint type (#1131).
#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct IdentityPin([u8; Self::LEN]);

impl IdentityPin {
    /// Length of a full identity pin in bytes.
    pub const LEN: usize = 32;

    /// Wraps 32 raw pin bytes.
    pub const fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// The raw 32 pin bytes.
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// Consumes the pin and returns its 32 raw bytes.
    pub const fn into_bytes(self) -> [u8; Self::LEN] {
        self.0
    }

    /// Encodes the pin as 64 lowercase hexadecimal characters.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(Self::LEN * 2);
        for byte in self.0 {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
        out
    }

    /// Parses a strictly 64-character lowercase hexadecimal pin string.
    pub fn from_hex(hex: &str) -> Result<Self, InvalidPinHex> {
        let raw = hex.as_bytes();
        if raw.len() != Self::LEN * 2 {
            return Err(InvalidPinHex);
        }
        let mut bytes = [0_u8; Self::LEN];
        let (pairs, _) = raw.as_chunks::<2>();
        for (slot, &[hi, lo]) in bytes.iter_mut().zip(pairs) {
            let high = lower_hex_nibble(hi).ok_or(InvalidPinHex)?;
            let low = lower_hex_nibble(lo).ok_or(InvalidPinHex)?;
            *slot = (high << 4) | low;
        }
        Ok(Self(bytes))
    }

    /// The short 8-character lowercase hex prefix used for display recognition.
    pub fn short_hex(&self) -> String {
        short_fingerprint(&self.to_hex()).to_owned()
    }
}

impl From<[u8; Self::LEN]> for IdentityPin {
    fn from(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }
}

impl TryFrom<&[u8]> for IdentityPin {
    type Error = std::array::TryFromSliceError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        <[u8; Self::LEN]>::try_from(bytes).map(Self)
    }
}

impl AsRef<[u8]> for IdentityPin {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for IdentityPin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_hex())
    }
}

impl fmt::Debug for IdentityPin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "IdentityPin({})", self.to_hex())
    }
}

/// Error returned when parsing a non-canonical hexadecimal [`IdentityPin`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidPinHex;

impl fmt::Display for InvalidPinHex {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("identity pin must be 64 lowercase hexadecimal characters")
    }
}

impl std::error::Error for InvalidPinHex {}

fn lower_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// Typed 32-byte single-use Invite token generated directly from the OS
/// cryptographic random source.
///
/// Redacts itself in `Debug`, does not implement `Display`, compares in
/// constant time, and wipes its bytes when dropped.
#[derive(Clone)]
pub struct InviteToken([u8; Self::LEN]);

impl InviteToken {
    /// Length of a raw Invite token in bytes.
    pub const LEN: usize = 32;

    /// Generates 32 uniformly random bytes directly from the OS cryptographic
    /// random source.
    pub fn generate() -> Result<Self, TokenGenerationError> {
        Self::generate_with(|bytes| {
            crate::crypto_provider()
                .secure_random
                .fill(bytes)
                .map_err(|_| TokenGenerationError)
        })
    }

    /// Generates a token using a caller-supplied random source, allowing
    /// deterministic and failure-path tests without touching production paths.
    pub fn generate_with<E>(
        fill: impl FnOnce(&mut [u8; Self::LEN]) -> Result<(), E>,
    ) -> Result<Self, E> {
        let mut bytes = [0_u8; Self::LEN];
        if let Err(err) = fill(&mut bytes) {
            wipe_bytes(&mut bytes);
            return Err(err);
        }
        Ok(Self(bytes))
    }

    /// Wraps 32 raw token bytes.
    pub const fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// The raw 32 token bytes.
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// Decodes a canonical 43-character unpadded base64url token, rejecting
    /// padding, wrong lengths, invalid characters and non-canonical trailing
    /// bits.
    pub fn from_base64url(encoded: &str) -> Result<Self, TokenEncodingError> {
        if encoded.len() != ENROLLMENT_TOKEN_BASE64URL_LEN {
            return Err(TokenEncodingError);
        }
        // `decode_slice` requires conservative decoded capacity (>= 33 bytes
        // for 43 base64url characters); decode directly on the stack and wipe
        // the temporary buffer on both success and failure.
        let mut buf = [0_u8; Self::LEN + 3];
        let written = match URL_SAFE_NO_PAD.decode_slice(encoded.as_bytes(), &mut buf) {
            Ok(written) if written == Self::LEN => written,
            _ => {
                wipe_bytes(&mut buf);
                return Err(TokenEncodingError);
            }
        };
        let mut bytes = [0_u8; Self::LEN];
        bytes.copy_from_slice(&buf[..written]);
        wipe_bytes(&mut buf);
        Ok(Self(bytes))
    }

    /// Formats the enrolment client leaf's Common Name carrying this token:
    /// `shaman-invite-` followed by the 43-character unpadded base64url
    /// encoding of the raw token.
    pub fn enrollment_common_name(&self) -> EnrollmentCommonName {
        let mut cn =
            String::with_capacity(ENROLLMENT_CN_PREFIX.len() + ENROLLMENT_TOKEN_BASE64URL_LEN);
        cn.push_str(ENROLLMENT_CN_PREFIX);
        URL_SAFE_NO_PAD.encode_string(self.0, &mut cn);
        EnrollmentCommonName(cn)
    }

    /// Parses a raw token from an enrolment client leaf's Common Name,
    /// requiring the exact `shaman-invite-` prefix and canonical 43-character
    /// unpadded base64url payload with no surrounding whitespace.
    pub fn from_enrollment_common_name(cn: &str) -> Result<Self, TokenEncodingError> {
        let encoded = cn
            .strip_prefix(ENROLLMENT_CN_PREFIX)
            .ok_or(TokenEncodingError)?;
        Self::from_base64url(encoded)
    }
}

impl PartialEq for InviteToken {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl Eq for InviteToken {}

impl fmt::Debug for InviteToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("InviteToken(..)")
    }
}

impl Drop for InviteToken {
    fn drop(&mut self) {
        wipe_bytes(&mut self.0);
    }
}

/// The enrolment client leaf Common Name carrying an [`InviteToken`].
///
/// Redacts itself in `Debug`, does not implement `Display`, compares in
/// constant time, and wipes its buffer when dropped.
#[derive(Clone)]
pub struct EnrollmentCommonName(String);

impl EnrollmentCommonName {
    /// The Common Name string (`shaman-invite-<43 base64url chars>`).
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Deref for EnrollmentCommonName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl PartialEq for EnrollmentCommonName {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.as_bytes().ct_eq(other.0.as_bytes()))
    }
}

impl Eq for EnrollmentCommonName {}

impl PartialEq<&str> for EnrollmentCommonName {
    fn eq(&self, other: &&str) -> bool {
        bool::from(self.0.as_bytes().ct_eq(other.as_bytes()))
    }
}

impl PartialEq<str> for EnrollmentCommonName {
    fn eq(&self, other: &str) -> bool {
        bool::from(self.0.as_bytes().ct_eq(other.as_bytes()))
    }
}

impl PartialEq<String> for EnrollmentCommonName {
    fn eq(&self, other: &String) -> bool {
        bool::from(self.0.as_bytes().ct_eq(other.as_bytes()))
    }
}

impl fmt::Debug for EnrollmentCommonName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("EnrollmentCommonName(..)")
    }
}

impl Drop for EnrollmentCommonName {
    fn drop(&mut self) {
        // SAFETY: clearing the Vec to length 0 after wiping its initialized
        // bytes leaves the String empty and valid UTF-8.
        unsafe {
            let buf = self.0.as_mut_vec();
            wipe_bytes(buf);
            buf.clear();
        }
    }
}

fn wipe_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid, aligned, exclusively borrowed mutable reference.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Guard for temporary byte buffers carrying secret token material; wipes its
/// contents before release on every exit path.
struct WipedBytes(Vec<u8>);

impl Drop for WipedBytes {
    fn drop(&mut self) {
        wipe_bytes(&mut self.0);
        self.0.clear();
    }
}

/// Error returned when the OS cryptographic random source cannot produce a
/// 32-byte Invite token.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TokenGenerationError;

impl fmt::Display for TokenGenerationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("failed to generate invite token from OS random source")
    }
}

impl std::error::Error for TokenGenerationError {}

/// Error returned when decoding a base64url or Common Name representation of an
/// [`InviteToken`] fails.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TokenEncodingError;

impl fmt::Display for TokenEncodingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invite token encoding is malformed")
    }
}

impl std::error::Error for TokenEncodingError {}

/// A decoded or to-be-encoded version 2 Invite.
///
/// The `token` is redacted in `Debug`; `hostname` and `ways` are untrusted
/// hints until the serving identity is proven against `serving_pin`.
#[derive(Clone, Eq, PartialEq)]
pub struct InviteV2 {
    pub serving_pin: IdentityPin,
    pub token: InviteToken,
    pub hostname: String,
    pub ways: Vec<Way>,
}

impl InviteV2 {
    /// Builds the non-secret preview shown to a reader before trusting or
    /// dialling this Invite, sanitising the untrusted hostname and falling back
    /// to the pin's short prefix if nothing visible remains.
    pub fn preview(&self, reaches_here: bool) -> InvitePreview {
        InvitePreview {
            hostname: shown_invite_hostname(&self.hostname, &self.serving_pin),
            fingerprint: self.serving_pin.to_hex(),
            ways: self.ways.clone(),
            reaches_here,
        }
    }
}

impl fmt::Debug for InviteV2 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InviteV2")
            .field("serving_pin", &self.serving_pin)
            .field("token", &self.token)
            .field("hostname", &self.hostname)
            .field("ways", &self.ways)
            .finish()
    }
}

/// Sanitises an untrusted Invite hostname for preview, falling back to
/// `machine <short-pin>` when nothing visible remains.
pub fn shown_invite_hostname(hostname: &str, serving_pin: &IdentityPin) -> String {
    let visible = shown(hostname, MAX_PEER_NAME_CHARS);
    if visible.is_empty() {
        format!("machine {}", serving_pin.short_hex())
    } else {
        visible
    }
}

/// High-level category of a failed Invite decode or preview, preserved across
/// Server and thin Client surfaces so old, newer and malformed Invites are
/// never conflated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InviteErrorKind {
    /// A legacy `shaman-v1-` Invite: update Shaman on the other machine and
    /// create a new invite.
    OlderVersion,
    /// A future format (`shaman-v3-`, …) or a v2 Invite offering only unknown
    /// way types: update Shaman on this machine.
    NewerVersion,
    /// An oversize, syntactically invalid, truncated, non-canonical or
    /// semantically invalid Invite.
    Malformed,
}

/// Failure decoding or previewing a version 2 Invite.
///
/// Never embeds raw token bytes or the complete Invite text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InviteDecodeError {
    kind: InviteErrorKind,
    message: String,
}

impl InviteDecodeError {
    fn new(kind: InviteErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// The preserved error category (older, newer or malformed).
    pub const fn kind(&self) -> InviteErrorKind {
        self.kind
    }

    /// Human-readable message suitable for Server surfaces.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for InviteDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for InviteDecodeError {}

/// Failure validating or encoding a version 2 Invite.
///
/// Never embeds raw token bytes or the complete Invite text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InviteEncodeError {
    /// The hostname is empty, has outer whitespace, exceeds 255 UTF-8 bytes or
    /// contains control characters.
    InvalidHostname,
    /// No ways were offered.
    EmptyWays,
    /// One of the offered ways cannot be encoded canonically (unknown kind,
    /// zero port, non-canonical or non-loopback HTTP relay).
    InvalidWay(String),
    /// Two offered ways encode to the same destination.
    DuplicateWay,
    /// The complete encoded Invite would exceed [`MAX_INVITE_ENCODED_BYTES`].
    TooLarge {
        encoded_bytes: usize,
        max_bytes: usize,
    },
}

impl fmt::Display for InviteEncodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHostname => formatter.write_str("Invite hostname is malformed"),
            Self::EmptyWays => formatter.write_str("Invite must offer at least one way"),
            Self::InvalidWay(reason) => formatter.write_str(reason),
            Self::DuplicateWay => formatter.write_str("Invite ways must be unique"),
            Self::TooLarge {
                encoded_bytes,
                max_bytes,
            } => write!(
                formatter,
                "Invite is too large ({encoded_bytes} bytes; maximum is {max_bytes} bytes)"
            ),
        }
    }
}

impl std::error::Error for InviteEncodeError {}

/// Encodes `invite` into its canonical `shaman-v2-` Base32 string.
///
/// Validates the hostname, all offered ways, uniqueness and the 32 KiB total
/// size ceiling before allocating the output payload. Never drops or truncates
/// ways to fit.
pub fn encode_invite_v2(invite: &InviteV2) -> Result<InviteText, InviteEncodeError> {
    let binary = WipedBytes(encode_invite_v2_binary(invite)?);
    let base32_len = base32_encoded_len(binary.0.len());
    let mut text = String::with_capacity(INVITE_V2_PREFIX.len() + base32_len);
    text.push_str(INVITE_V2_PREFIX);
    encode_base32_into(&binary.0, &mut text);
    debug_assert!(text.len() <= MAX_INVITE_ENCODED_BYTES);
    Ok(InviteText(text))
}

/// Shortest possible valid encoded way record in bytes (`type` + `len` + at
/// least one value byte; IPv4 is 8, IPv6 is 20, WSL is 6, and every canonical
/// relay address has at least one byte after its scheme).
const MIN_WAY_RECORD_BYTES: usize = 3;

const fn total_encoded_bytes(binary_len: usize) -> usize {
    INVITE_V2_PREFIX
        .len()
        .saturating_add(base32_encoded_len(binary_len))
}

/// Encodes `invite` into its compact binary v2 payload.
///
/// Enforces the exact same validation and [`MAX_INVITE_ENCODED_BYTES`] ceiling
/// as [`encode_invite_v2`].
pub fn encode_invite_v2_binary(invite: &InviteV2) -> Result<Vec<u8>, InviteEncodeError> {
    if !valid_hostname(&invite.hostname) {
        return Err(InviteEncodeError::InvalidHostname);
    }
    if invite.ways.is_empty() {
        return Err(InviteEncodeError::EmptyWays);
    }

    let base_len = IdentityPin::LEN + InviteToken::LEN + 1 + invite.hostname.len();
    let max_possible_ways = (MAX_INVITE_BINARY_BYTES - base_len) / MIN_WAY_RECORD_BYTES;
    if invite.ways.len() > max_possible_ways {
        let min_binary_len =
            base_len.saturating_add(invite.ways.len().saturating_mul(MIN_WAY_RECORD_BYTES));
        return Err(InviteEncodeError::TooLarge {
            encoded_bytes: total_encoded_bytes(min_binary_len),
            max_bytes: MAX_INVITE_ENCODED_BYTES,
        });
    }

    let mut seen = HashSet::with_capacity(invite.ways.len());
    let mut encoded_ways = Vec::with_capacity(invite.ways.len());
    let mut total_binary_len = base_len;

    for way in &invite.ways {
        let (canonical, record) = prepare_way(way)?;
        if !seen.insert(canonical) {
            return Err(InviteEncodeError::DuplicateWay);
        }
        total_binary_len = total_binary_len.saturating_add(record.wire_len());
        encoded_ways.push(record);
    }

    if total_binary_len > MAX_INVITE_BINARY_BYTES {
        return Err(InviteEncodeError::TooLarge {
            encoded_bytes: total_encoded_bytes(total_binary_len),
            max_bytes: MAX_INVITE_ENCODED_BYTES,
        });
    }

    let mut payload = Vec::with_capacity(total_binary_len);
    payload.extend_from_slice(invite.serving_pin.as_bytes());
    payload.extend_from_slice(invite.token.as_bytes());
    payload.push(
        u8::try_from(invite.hostname.len()).expect("validated hostname fits in one length byte"),
    );
    payload.extend_from_slice(invite.hostname.as_bytes());
    for record in encoded_ways {
        record.write_into(&mut payload);
    }
    debug_assert_eq!(payload.len(), total_binary_len);
    Ok(payload)
}

/// Parses a version 2 Invite on a strict delivery path (pair-back, interactive
/// pairing, programmatic callers).
///
/// Rejects inputs exceeding [`MAX_INVITE_ENCODED_BYTES`] before decoding or
/// allocating, and rejects surrounding whitespace.
pub fn parse_invite_v2(invite: &str) -> Result<InviteV2, InviteDecodeError> {
    if invite.len() > MAX_INVITE_ENCODED_BYTES {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite exceeds the 32 KiB size limit",
        ));
    }
    if invite != invite.trim() {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite must not contain surrounding whitespace",
        ));
    }
    parse_trimmed_invite_v2(invite)
}

/// Parses a version 2 Invite supplied by user input (paste, scan, preview).
///
/// Rejects inputs exceeding [`MAX_INVITE_ENCODED_BYTES`] before trimming,
/// decoding or allocating, then strips surrounding whitespace before parsing.
pub fn parse_user_invite_v2(invite: &str) -> Result<InviteV2, InviteDecodeError> {
    if invite.len() > MAX_INVITE_ENCODED_BYTES {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite exceeds the 32 KiB size limit",
        ));
    }
    parse_trimmed_invite_v2(invite.trim())
}

/// Decodes and previews a user-supplied version 2 Invite without dialling any
/// way, preserving [`InviteErrorKind::OlderVersion`],
/// [`InviteErrorKind::NewerVersion`] and [`InviteErrorKind::Malformed`].
pub fn preview_invite_v2(
    invite: &str,
    reaches_here: bool,
) -> Result<InvitePreview, InviteDecodeError> {
    parse_user_invite_v2(invite).map(|parsed| parsed.preview(reaches_here))
}

fn parse_trimmed_invite_v2(invite: &str) -> Result<InviteV2, InviteDecodeError> {
    let Some(rest) = invite.strip_prefix(INVITE_PREFIX) else {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite must start with `shaman-`; was all of it copied?",
        ));
    };
    let Some((version, encoded)) = rest.split_once('-') else {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite is malformed",
        ));
    };

    match classify_version(version) {
        VersionClass::V2 => {}
        VersionClass::OlderV1 => {
            return Err(InviteDecodeError::new(
                InviteErrorKind::OlderVersion,
                OLD_INVITE_MESSAGE,
            ));
        }
        VersionClass::Newer => {
            return Err(InviteDecodeError::new(
                InviteErrorKind::NewerVersion,
                NEWER_INVITE_VERSION_MESSAGE,
            ));
        }
        VersionClass::Malformed => {
            return Err(InviteDecodeError::new(
                InviteErrorKind::Malformed,
                "Invite is malformed",
            ));
        }
    }

    if encoded.is_empty() {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite payload is malformed",
        ));
    }
    let binary = WipedBytes(decode_base32(encoded).map_err(|_| {
        InviteDecodeError::new(InviteErrorKind::Malformed, "Invite payload is malformed")
    })?);
    decode_invite_v2_binary(&binary.0)
}

/// Decodes a compact binary version 2 Invite payload.
///
/// Enforces [`MAX_INVITE_BINARY_BYTES`], minimal way record lengths, canonical
/// relay addresses, nonzero ports, unique known ways, hostname validation and
/// skipping of well-framed unknown way types.
pub fn decode_invite_v2_binary(bytes: &[u8]) -> Result<InviteV2, InviteDecodeError> {
    if bytes.len() > MAX_INVITE_BINARY_BYTES {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite exceeds the 32 KiB size limit",
        ));
    }
    const HEADER_LEN: usize = IdentityPin::LEN + InviteToken::LEN + 1;
    if bytes.len() < HEADER_LEN {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite payload is malformed",
        ));
    }

    let serving_pin = IdentityPin::from_bytes(
        bytes[..IdentityPin::LEN]
            .try_into()
            .expect("header length checked"),
    );
    let token = InviteToken::from_bytes(
        bytes[IdentityPin::LEN..IdentityPin::LEN + InviteToken::LEN]
            .try_into()
            .expect("header length checked"),
    );
    let hostname_len = usize::from(bytes[IdentityPin::LEN + InviteToken::LEN]);
    let ways_start = HEADER_LEN + hostname_len;
    if ways_start > bytes.len() {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite payload is malformed",
        ));
    }

    let hostname = std::str::from_utf8(&bytes[HEADER_LEN..ways_start]).map_err(|_| {
        InviteDecodeError::new(InviteErrorKind::Malformed, "Invite hostname is malformed")
    })?;
    if !valid_hostname(hostname) {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite hostname is malformed",
        ));
    }

    let mut cursor = ways_start;
    let mut ways = Vec::new();
    let mut seen = HashSet::new();
    let mut total_records = 0_usize;

    while cursor < bytes.len() {
        let way_type = bytes[cursor];
        cursor += 1;

        if cursor >= bytes.len() {
            return Err(InviteDecodeError::new(
                InviteErrorKind::Malformed,
                "Invite payload is malformed",
            ));
        }
        let len_tag = bytes[cursor];
        cursor += 1;

        let value_len = if len_tag < EXTENDED_LENGTH_MARKER {
            usize::from(len_tag)
        } else {
            if cursor + 2 > bytes.len() {
                return Err(InviteDecodeError::new(
                    InviteErrorKind::Malformed,
                    "Invite payload is malformed",
                ));
            }
            let extended = u16::from_be_bytes([bytes[cursor], bytes[cursor + 1]]);
            cursor += 2;
            if extended < u16::from(EXTENDED_LENGTH_MARKER) {
                return Err(InviteDecodeError::new(
                    InviteErrorKind::Malformed,
                    "Invite payload is malformed",
                ));
            }
            usize::from(extended)
        };

        if cursor + value_len > bytes.len() {
            return Err(InviteDecodeError::new(
                InviteErrorKind::Malformed,
                "Invite payload is malformed",
            ));
        }
        let value = &bytes[cursor..cursor + value_len];
        cursor += value_len;
        total_records += 1;

        if let Some(way) = decode_way(way_type, value)? {
            if !seen.insert(way.clone()) {
                return Err(InviteDecodeError::new(
                    InviteErrorKind::Malformed,
                    "Invite addresses are malformed",
                ));
            }
            ways.push(way);
        }
    }

    if total_records == 0 {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite addresses are malformed",
        ));
    }
    if ways.is_empty() {
        return Err(InviteDecodeError::new(
            InviteErrorKind::NewerVersion,
            NEWER_INVITE_WAYS_MESSAGE,
        ));
    }

    Ok(InviteV2 {
        serving_pin,
        token,
        hostname: hostname.to_owned(),
        ways,
    })
}

enum VersionClass {
    V2,
    OlderV1,
    Newer,
    Malformed,
}

fn classify_version(version: &str) -> VersionClass {
    if version == "v2" {
        return VersionClass::V2;
    }
    if version == "v1" {
        return VersionClass::OlderV1;
    }
    let Some(digits) = version.strip_prefix('v') else {
        return VersionClass::Malformed;
    };
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return VersionClass::Malformed;
    }
    VersionClass::Newer
}

fn valid_hostname(hostname: &str) -> bool {
    !hostname.trim().is_empty()
        && hostname == hostname.trim()
        && hostname.len() <= MAX_HOSTNAME_BYTES
        && !hostname.chars().any(char::is_control)
}

enum PreparedWay<'a> {
    Ipv4([u8; 6]),
    Ipv6([u8; 18]),
    HttpsRelay(&'a [u8]),
    LoopbackHttpRelay(&'a [u8]),
    Wsl([u8; 4]),
}

impl PreparedWay<'_> {
    fn way_type(&self) -> u8 {
        match self {
            Self::Ipv4(_) => WAY_TYPE_IPV4,
            Self::Ipv6(_) => WAY_TYPE_IPV6,
            Self::HttpsRelay(_) => WAY_TYPE_HTTPS_RELAY,
            Self::LoopbackHttpRelay(_) => WAY_TYPE_LOOPBACK_HTTP_RELAY,
            Self::Wsl(_) => WAY_TYPE_WSL,
        }
    }

    fn value(&self) -> &[u8] {
        match self {
            Self::Ipv4(bytes) => bytes,
            Self::Ipv6(bytes) => bytes,
            Self::HttpsRelay(bytes) | Self::LoopbackHttpRelay(bytes) => bytes,
            Self::Wsl(bytes) => bytes,
        }
    }

    fn wire_len(&self) -> usize {
        let len = self.value().len();
        let len_field = if len < usize::from(EXTENDED_LENGTH_MARKER) {
            1
        } else {
            3
        };
        1_usize.saturating_add(len_field).saturating_add(len)
    }

    fn write_into(&self, out: &mut Vec<u8>) {
        let value = self.value();
        out.push(self.way_type());
        if value.len() < usize::from(EXTENDED_LENGTH_MARKER) {
            out.push(u8::try_from(value.len()).expect("short length fits in u8"));
        } else {
            out.push(EXTENDED_LENGTH_MARKER);
            let extended =
                u16::try_from(value.len()).expect("validated way value fits in u16 length");
            out.extend_from_slice(&extended.to_be_bytes());
        }
        out.extend_from_slice(value);
    }
}

#[derive(Eq, Hash, PartialEq)]
enum CanonicalWay<'a> {
    Ipv4(SocketAddrV4),
    Ipv6(Ipv6Addr, u16),
    Relay(&'a str),
    Wsl(u32),
}

fn prepare_way(way: &Way) -> Result<(CanonicalWay<'_>, PreparedWay<'_>), InviteEncodeError> {
    match way {
        Way::Direct(SocketAddr::V4(v4)) => {
            if v4.port() == 0 {
                return Err(InviteEncodeError::InvalidWay(
                    "Invite direct address port must be nonzero".to_owned(),
                ));
            }
            let mut value = [0_u8; 6];
            value[..4].copy_from_slice(&v4.ip().octets());
            value[4..].copy_from_slice(&v4.port().to_be_bytes());
            Ok((CanonicalWay::Ipv4(*v4), PreparedWay::Ipv4(value)))
        }
        Way::Direct(SocketAddr::V6(v6)) => {
            if v6.port() == 0 {
                return Err(InviteEncodeError::InvalidWay(
                    "Invite direct address port must be nonzero".to_owned(),
                ));
            }
            let mut value = [0_u8; 18];
            value[..16].copy_from_slice(&v6.ip().octets());
            value[16..].copy_from_slice(&v6.port().to_be_bytes());
            Ok((
                CanonicalWay::Ipv6(*v6.ip(), v6.port()),
                PreparedWay::Ipv6(value),
            ))
        }
        Way::Relay(relay) => {
            let record = prepare_relay_way(relay)?;
            Ok((CanonicalWay::Relay(relay.as_str()), record))
        }
        Way::Wsl { port } => {
            if *port == 0 {
                return Err(InviteEncodeError::InvalidWay(
                    "Invite WSL port must be nonzero".to_owned(),
                ));
            }
            Ok((
                CanonicalWay::Wsl(*port),
                PreparedWay::Wsl(port.to_be_bytes()),
            ))
        }
        Way::Unknown => Err(InviteEncodeError::InvalidWay(
            "A way of a kind this build does not know cannot be encoded".to_owned(),
        )),
    }
}

fn prepare_relay_way(relay: &str) -> Result<PreparedWay<'_>, InviteEncodeError> {
    match shaman_relay_protocol::parse_address(relay) {
        Ok(canonical) if canonical == relay => {}
        Ok(_) => {
            return Err(InviteEncodeError::InvalidWay(
                "Invite relay address must be in canonical form".to_owned(),
            ));
        }
        Err(RelayAddressError::NotHttps) => {
            return Err(InviteEncodeError::InvalidWay(format!(
                "That invite cannot be used: {}",
                RelayAddressError::NotHttps
            )));
        }
        Err(RelayAddressError::Malformed) => {
            return Err(InviteEncodeError::InvalidWay(
                "Invite addresses are malformed".to_owned(),
            ));
        }
    }

    let (is_https, rest) = if let Some(rest) = relay.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = relay.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(InviteEncodeError::InvalidWay(
            "Invite addresses are malformed".to_owned(),
        ));
    };

    if authority_has_port_zero(rest) {
        return Err(InviteEncodeError::InvalidWay(
            "Invite relay port must be nonzero".to_owned(),
        ));
    }

    if is_https {
        Ok(PreparedWay::HttpsRelay(rest.as_bytes()))
    } else {
        Ok(PreparedWay::LoopbackHttpRelay(rest.as_bytes()))
    }
}

fn decode_way(way_type: u8, value: &[u8]) -> Result<Option<Way>, InviteDecodeError> {
    match way_type {
        WAY_TYPE_IPV4 => {
            let Ok(raw) = <[u8; 6]>::try_from(value) else {
                return Err(InviteDecodeError::new(
                    InviteErrorKind::Malformed,
                    "Invite addresses are malformed",
                ));
            };
            let ip = Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]);
            let port = u16::from_be_bytes([raw[4], raw[5]]);
            if port == 0 {
                return Err(InviteDecodeError::new(
                    InviteErrorKind::Malformed,
                    "Invite addresses are malformed",
                ));
            }
            Ok(Some(Way::Direct(SocketAddr::V4(SocketAddrV4::new(
                ip, port,
            )))))
        }
        WAY_TYPE_IPV6 => {
            let Ok(raw) = <[u8; 18]>::try_from(value) else {
                return Err(InviteDecodeError::new(
                    InviteErrorKind::Malformed,
                    "Invite addresses are malformed",
                ));
            };
            let octets: [u8; 16] = raw[..16].try_into().expect("16 IPv6 octets");
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([raw[16], raw[17]]);
            if port == 0 {
                return Err(InviteDecodeError::new(
                    InviteErrorKind::Malformed,
                    "Invite addresses are malformed",
                ));
            }
            Ok(Some(Way::Direct(SocketAddr::V6(SocketAddrV6::new(
                ip, port, 0, 0,
            )))))
        }
        WAY_TYPE_HTTPS_RELAY => decode_relay_way("https://", value).map(Some),
        WAY_TYPE_LOOPBACK_HTTP_RELAY => decode_relay_way("http://", value).map(Some),
        WAY_TYPE_WSL => {
            let Ok(raw) = <[u8; 4]>::try_from(value) else {
                return Err(InviteDecodeError::new(
                    InviteErrorKind::Malformed,
                    "Invite addresses are malformed",
                ));
            };
            let port = u32::from_be_bytes(raw);
            if port == 0 {
                return Err(InviteDecodeError::new(
                    InviteErrorKind::Malformed,
                    "Invite addresses are malformed",
                ));
            }
            Ok(Some(Way::Wsl { port }))
        }
        // Well-framed unknown way types are skipped; if no known ways remain,
        // the caller requests a local update.
        _ => Ok(None),
    }
}

fn decode_relay_way(scheme: &str, value: &[u8]) -> Result<Way, InviteDecodeError> {
    let rest = std::str::from_utf8(value).map_err(|_| {
        InviteDecodeError::new(InviteErrorKind::Malformed, "Invite addresses are malformed")
    })?;
    if rest.is_empty() {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite addresses are malformed",
        ));
    }
    let mut full = String::with_capacity(scheme.len() + rest.len());
    full.push_str(scheme);
    full.push_str(rest);

    match shaman_relay_protocol::parse_address(&full) {
        Ok(canonical) if canonical == full && !authority_has_port_zero(rest) => {
            Ok(Way::Relay(full))
        }
        Err(RelayAddressError::NotHttps) => Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            format!(
                "That invite cannot be used: {}",
                RelayAddressError::NotHttps
            ),
        )),
        Ok(_) | Err(RelayAddressError::Malformed) => Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite addresses are malformed",
        )),
    }
}

/// After `parse_address(full) == Ok(canonical) && canonical == full`, the
/// authority contains no credentials, query or fragment and IPv6 hosts end in
/// `]`, so a trailing `:0` on the authority uniquely identifies port 0.
fn authority_has_port_zero(after_scheme: &str) -> bool {
    let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
    authority.ends_with(":0")
}

/// Exact character count of `byte_len` bytes in unpadded RFC 4648 Base32,
/// saturating at `usize::MAX` on overflow.
pub const fn base32_encoded_len(byte_len: usize) -> usize {
    const REM_CHARS: [usize; 5] = [0, 2, 4, 5, 7];
    (byte_len / 5)
        .saturating_mul(8)
        .saturating_add(REM_CHARS[byte_len % 5])
}

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn encode_base32_into(input: &[u8], out: &mut String) {
    let (chunks, rem) = input.as_chunks::<5>();
    for &[b0, b1, b2, b3, b4] in chunks {
        out.push(BASE32_ALPHABET[(b0 >> 3) as usize] as char);
        out.push(BASE32_ALPHABET[(((b0 & 0x07) << 2) | (b1 >> 6)) as usize] as char);
        out.push(BASE32_ALPHABET[((b1 >> 1) & 0x1F) as usize] as char);
        out.push(BASE32_ALPHABET[(((b1 & 0x01) << 4) | (b2 >> 4)) as usize] as char);
        out.push(BASE32_ALPHABET[(((b2 & 0x0F) << 1) | (b3 >> 7)) as usize] as char);
        out.push(BASE32_ALPHABET[((b3 >> 2) & 0x1F) as usize] as char);
        out.push(BASE32_ALPHABET[(((b3 & 0x03) << 3) | (b4 >> 5)) as usize] as char);
        out.push(BASE32_ALPHABET[(b4 & 0x1F) as usize] as char);
    }
    match rem {
        [] => {}
        [b0] => {
            out.push(BASE32_ALPHABET[(b0 >> 3) as usize] as char);
            out.push(BASE32_ALPHABET[((b0 & 0x07) << 2) as usize] as char);
        }
        [b0, b1] => {
            out.push(BASE32_ALPHABET[(b0 >> 3) as usize] as char);
            out.push(BASE32_ALPHABET[(((b0 & 0x07) << 2) | (b1 >> 6)) as usize] as char);
            out.push(BASE32_ALPHABET[((b1 >> 1) & 0x1F) as usize] as char);
            out.push(BASE32_ALPHABET[((b1 & 0x01) << 4) as usize] as char);
        }
        [b0, b1, b2] => {
            out.push(BASE32_ALPHABET[(b0 >> 3) as usize] as char);
            out.push(BASE32_ALPHABET[(((b0 & 0x07) << 2) | (b1 >> 6)) as usize] as char);
            out.push(BASE32_ALPHABET[((b1 >> 1) & 0x1F) as usize] as char);
            out.push(BASE32_ALPHABET[(((b1 & 0x01) << 4) | (b2 >> 4)) as usize] as char);
            out.push(BASE32_ALPHABET[((b2 & 0x0F) << 1) as usize] as char);
        }
        [b0, b1, b2, b3] => {
            out.push(BASE32_ALPHABET[(b0 >> 3) as usize] as char);
            out.push(BASE32_ALPHABET[(((b0 & 0x07) << 2) | (b1 >> 6)) as usize] as char);
            out.push(BASE32_ALPHABET[((b1 >> 1) & 0x1F) as usize] as char);
            out.push(BASE32_ALPHABET[(((b1 & 0x01) << 4) | (b2 >> 4)) as usize] as char);
            out.push(BASE32_ALPHABET[(((b2 & 0x0F) << 1) | (b3 >> 7)) as usize] as char);
            out.push(BASE32_ALPHABET[((b3 >> 2) & 0x1F) as usize] as char);
            out.push(BASE32_ALPHABET[((b3 & 0x03) << 3) as usize] as char);
        }
        _ => unreachable!("chunks_exact(5) remainder has at most 4 bytes"),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Base32Error {
    InvalidLength,
    InvalidCharacter,
    NonCanonicalTrailingBits,
}

fn decode_base32_symbol(byte: u8) -> Result<u8, Base32Error> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'2'..=b'7' => Ok(byte - b'2' + 26),
        _ => Err(Base32Error::InvalidCharacter),
    }
}

/// Strictly decodes uppercase unpadded RFC 4648 Base32, rejecting invalid
/// lengths, lowercase or padding characters, and non-zero trailing bits.
fn decode_base32(input: &str) -> Result<Vec<u8>, Base32Error> {
    let raw = input.as_bytes();
    let rem_bytes = match raw.len() % 8 {
        0 => 0,
        2 => 1,
        4 => 2,
        5 => 3,
        7 => 4,
        _ => return Err(Base32Error::InvalidLength),
    };
    let mut out = WipedBytes(Vec::with_capacity((raw.len() / 8) * 5 + rem_bytes));
    let (chunks, rem) = raw.as_chunks::<8>();

    for &[r0, r1, r2, r3, r4, r5, r6, r7] in chunks {
        let c0 = decode_base32_symbol(r0)?;
        let c1 = decode_base32_symbol(r1)?;
        let c2 = decode_base32_symbol(r2)?;
        let c3 = decode_base32_symbol(r3)?;
        let c4 = decode_base32_symbol(r4)?;
        let c5 = decode_base32_symbol(r5)?;
        let c6 = decode_base32_symbol(r6)?;
        let c7 = decode_base32_symbol(r7)?;

        out.0.push((c0 << 3) | (c1 >> 2));
        out.0.push((c1 << 6) | (c2 << 1) | (c3 >> 4));
        out.0.push((c3 << 4) | (c4 >> 1));
        out.0.push((c4 << 7) | (c5 << 2) | (c6 >> 3));
        out.0.push((c6 << 5) | c7);
    }

    match rem {
        [] => {}
        [r0, r1] => {
            let c0 = decode_base32_symbol(*r0)?;
            let c1 = decode_base32_symbol(*r1)?;
            if c1 & 0b00011 != 0 {
                return Err(Base32Error::NonCanonicalTrailingBits);
            }
            out.0.push((c0 << 3) | (c1 >> 2));
        }
        [r0, r1, r2, r3] => {
            let c0 = decode_base32_symbol(*r0)?;
            let c1 = decode_base32_symbol(*r1)?;
            let c2 = decode_base32_symbol(*r2)?;
            let c3 = decode_base32_symbol(*r3)?;
            if c3 & 0b01111 != 0 {
                return Err(Base32Error::NonCanonicalTrailingBits);
            }
            out.0.push((c0 << 3) | (c1 >> 2));
            out.0.push((c1 << 6) | (c2 << 1) | (c3 >> 4));
        }
        [r0, r1, r2, r3, r4] => {
            let c0 = decode_base32_symbol(*r0)?;
            let c1 = decode_base32_symbol(*r1)?;
            let c2 = decode_base32_symbol(*r2)?;
            let c3 = decode_base32_symbol(*r3)?;
            let c4 = decode_base32_symbol(*r4)?;
            if c4 & 0b00001 != 0 {
                return Err(Base32Error::NonCanonicalTrailingBits);
            }
            out.0.push((c0 << 3) | (c1 >> 2));
            out.0.push((c1 << 6) | (c2 << 1) | (c3 >> 4));
            out.0.push((c3 << 4) | (c4 >> 1));
        }
        [r0, r1, r2, r3, r4, r5, r6] => {
            let c0 = decode_base32_symbol(*r0)?;
            let c1 = decode_base32_symbol(*r1)?;
            let c2 = decode_base32_symbol(*r2)?;
            let c3 = decode_base32_symbol(*r3)?;
            let c4 = decode_base32_symbol(*r4)?;
            let c5 = decode_base32_symbol(*r5)?;
            let c6 = decode_base32_symbol(*r6)?;
            if c6 & 0b00111 != 0 {
                return Err(Base32Error::NonCanonicalTrailingBits);
            }
            out.0.push((c0 << 3) | (c1 >> 2));
            out.0.push((c1 << 6) | (c2 << 1) | (c3 >> 4));
            out.0.push((c3 << 4) | (c4 >> 1));
            out.0.push((c4 << 7) | (c5 << 2) | (c6 >> 3));
        }
        _ => unreachable!("remainder length already checked"),
    }

    Ok(std::mem::take(&mut out.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_b32(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(base32_encoded_len(bytes.len()));
        encode_base32_into(bytes, &mut out);
        out
    }

    #[test]
    fn base32_matches_rfc_4648_section_10_vectors_without_padding() {
        for (plain, expected) in [
            (&b""[..], ""),
            (b"f", "MY"),
            (b"fo", "MZXQ"),
            (b"foo", "MZXW6"),
            (b"foob", "MZXW6YQ"),
            (b"fooba", "MZXW6YTB"),
            (b"foobar", "MZXW6YTBOI"),
        ] {
            let encoded = encode_b32(plain);
            assert_eq!(encoded, expected, "encode {plain:?}");
            assert_eq!(encoded.len(), base32_encoded_len(plain.len()));
            assert_eq!(
                decode_base32(&encoded),
                Ok(plain.to_vec()),
                "decode {expected}"
            );
        }
    }

    #[test]
    fn base32_rejects_every_noncanonical_trailing_bit_pattern() {
        // Test every remainder length (1, 2, 3, 4 bytes -> 2, 4, 5, 7 chars)
        // and flip every unused trailing bit mask.
        let samples: [(&[u8], u8); 4] = [
            (&[0xAB], 0b00011),
            (&[0xAB, 0xCD], 0b01111),
            (&[0xAB, 0xCD, 0xEF], 0b00001),
            (&[0xAB, 0xCD, 0xEF, 0x12], 0b00111),
        ];
        for (bytes, trailing_mask) in samples {
            let canonical = encode_b32(bytes);
            assert_eq!(decode_base32(&canonical), Ok(bytes.to_vec()));
            let last_sym = decode_base32_symbol(*canonical.as_bytes().last().unwrap()).unwrap();
            assert_eq!(last_sym & trailing_mask, 0);

            for bad_bits in 1..=trailing_mask {
                let mut mutated = canonical.clone().into_bytes();
                let last = mutated.last_mut().unwrap();
                *last = BASE32_ALPHABET[(last_sym | bad_bits) as usize];
                let mutated = String::from_utf8(mutated).unwrap();
                assert_eq!(
                    decode_base32(&mutated),
                    Err(Base32Error::NonCanonicalTrailingBits),
                    "trailing bits {bad_bits:#b} on {canonical} -> {mutated}"
                );
            }
        }
    }

    #[test]
    fn base32_rejects_invalid_lengths_padding_lowercase_and_bad_alphabet() {
        for bad_len in [
            "A",
            "AAA",
            "AAAAAA",
            "AAAAAAAAA",
            "AAAAAAAAAAA",
            "AAAAAAAAAAAAAA",
        ] {
            assert_eq!(
                decode_base32(bad_len),
                Err(Base32Error::InvalidLength),
                "{bad_len:?}"
            );
        }
        for bad_char in [
            "my", "MY======", "MZXW6===", "M0", "M1", "M8", "M9", "M-", "M_", "M ", "MZXW 6Y",
            "MZXW6 YT",
        ] {
            assert_eq!(
                decode_base32(bad_char),
                Err(Base32Error::InvalidCharacter),
                "{bad_char:?}"
            );
        }
    }
}

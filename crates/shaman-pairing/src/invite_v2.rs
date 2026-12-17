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
//!   - 1 byte: way type:
//!     - `1` = automatic IPv4 + big-endian `u16` TCP port
//!     - `2` = automatic IPv6 + big-endian `u16` TCP port
//!     - `3` = HTTPS relay after `https://`
//!     - `4` = loopback HTTP relay after `http://`
//!     - `5` = nonzero big-endian `u32` WSL vsock port
//!     - `6` = configured (persistent) hostname UTF-8 + TCP port
//!     - `7` = manual IPv4 + TCP port
//!     - `8` = manual IPv6 + TCP port
//!     - `9` = invite-only hostname UTF-8 + TCP port
//!     - `10`–`15` = dual-port TCP + UDP counterparts of `1`, `2`, `6`, `7`, `8`,
//!       `9` in that order (appending big-endian `u16` UDP port even when equal)
//!   - 1 or 3 bytes: minimal byte length (`0..=254` directly, or `0xFF` then
//!     big-endian `u16` for `>= 255`)
//!   - `L` bytes: value
//!
//! Live Phase 1 readers understand record types `1..=15` (TCP-only and
//! dual-port, using TCP in Phase 1) and enforce the 64-IP / 16-hostname /
//! 16-relay / 1-WSL / 32 KiB bounds; live Phase 1 writers emit only TCP-only
//! forms (`1..=9`, never dual-port `10..=15`) (#1172, #1177).

use std::{
    collections::HashSet,
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4},
    num::NonZeroU16,
    ops::Deref,
    sync::atomic::{Ordering, compiler_fence},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use shaman_identity::{Fingerprint, FingerprintError};
use shaman_protocol::{InvitePreview, InviteText, RelayAddressError, Way};
use shaman_text::shown_text::shown;
use subtle::ConstantTimeEq;

use crate::{
    DirectAddressPolicy, DirectHostname, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts,
    HostnameProvenance, IpProvenance, MAX_DIRECT_ADDRESSES, MAX_DIRECT_HOSTNAMES,
    MAX_PEER_NAME_CHARS, MAX_RELAYS, MAX_WSL_WAYS, StagedDirectWay, StagedInvitePreview, StagedWay,
    deduplicate_for_dialling,
};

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

/// Way record type byte for an automatic IPv4 direct address (`[u8; 4]` + big-endian `u16` TCP port).
pub const WAY_TYPE_IPV4: u8 = 1;
/// Way record type byte for an automatic IPv6 direct address (`[u8; 16]` + big-endian `u16` TCP port).
pub const WAY_TYPE_IPV6: u8 = 2;
/// Way record type byte for an HTTPS Relay address after `https://`.
pub const WAY_TYPE_HTTPS_RELAY: u8 = 3;
/// Way record type byte for a loopback-only HTTP Relay address after `http://`.
pub const WAY_TYPE_LOOPBACK_HTTP_RELAY: u8 = 4;
/// Way record type byte for a nonzero big-endian `u32` WSL vsock port.
pub const WAY_TYPE_WSL: u8 = 5;
/// Way record type byte for a configured (persistent) hostname (UTF-8 + big-endian `u16` TCP port).
pub const WAY_TYPE_CONFIGURED_HOSTNAME: u8 = 6;
/// Way record type byte for a manual IPv4 direct address (`[u8; 4]` + big-endian `u16` TCP port).
pub const WAY_TYPE_MANUAL_IPV4: u8 = 7;
/// Way record type byte for a manual IPv6 direct address (`[u8; 16]` + big-endian `u16` TCP port).
pub const WAY_TYPE_MANUAL_IPV6: u8 = 8;
/// Way record type byte for an invite-only (manual) hostname (UTF-8 + big-endian `u16` TCP port).
pub const WAY_TYPE_INVITE_ONLY_HOSTNAME: u8 = 9;
/// Way record type byte for a dual-port automatic IPv4 (`[u8; 4]` + big-endian `u16` TCP + `u16` UDP).
pub const WAY_TYPE_DUAL_IPV4: u8 = 10;
/// Way record type byte for a dual-port automatic IPv6 (`[u8; 16]` + big-endian `u16` TCP + `u16` UDP).
pub const WAY_TYPE_DUAL_IPV6: u8 = 11;
/// Way record type byte for a dual-port configured hostname (UTF-8 + big-endian `u16` TCP + `u16` UDP).
pub const WAY_TYPE_DUAL_CONFIGURED_HOSTNAME: u8 = 12;
/// Way record type byte for a dual-port manual IPv4 (`[u8; 4]` + big-endian `u16` TCP + `u16` UDP).
pub const WAY_TYPE_DUAL_MANUAL_IPV4: u8 = 13;
/// Way record type byte for a dual-port manual IPv6 (`[u8; 16]` + big-endian `u16` TCP + `u16` UDP).
pub const WAY_TYPE_DUAL_MANUAL_IPV6: u8 = 14;
/// Way record type byte for a dual-port invite-only hostname (UTF-8 + big-endian `u16` TCP + `u16` UDP).
pub const WAY_TYPE_DUAL_INVITE_ONLY_HOSTNAME: u8 = 15;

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

/// Typed 32-byte serving identity fingerprint pinned by a v2 Invite, unified
/// directly with [`shaman_identity::Fingerprint`] (#1131, ADR-0115).
///
/// Binary references use the raw 32 bytes; text references use 64 lowercase hex
/// digits, and equality is constant-time.
pub type IdentityPin = Fingerprint;

/// Error returned when parsing a non-canonical hexadecimal [`IdentityPin`].
pub type InvalidPinHex = FingerprintError;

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
    /// dialling this Invite, sanitising the untrusted hostname (falling back
    /// to the pin's short prefix if nothing visible remains) and skipping
    /// ineligible direct ways under [`DirectAddressPolicy::STANDARD`].
    pub fn preview(&self, reaches_here: bool) -> InvitePreview {
        self.preview_with_policy(reaches_here, DirectAddressPolicy::STANDARD)
    }

    /// Like [`Self::preview`], applying `policy` when filtering and normalizing
    /// direct ways.
    pub fn preview_with_policy(
        &self,
        reaches_here: bool,
        policy: DirectAddressPolicy,
    ) -> InvitePreview {
        InvitePreview {
            hostname: shown_invite_hostname(&self.hostname, &self.serving_pin),
            fingerprint: self.serving_pin.to_hex(),
            ways: policy.sanitize_ways(&self.ways),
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

/// Which way category exceeded its per-invite bound (Spec #1168, ADR-0119).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WayLimitKind {
    DirectAddresses,
    Hostnames,
    Relays,
    Wsl,
}

/// Structured overflow details when an Invite exceeds the 64-IP, 16-hostname,
/// 16-relay, or 1-WSL bound (never silently truncated).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WayLimitOverflow {
    pub kind: WayLimitKind,
    pub count: usize,
    pub limit: usize,
}

impl WayLimitOverflow {
    /// Reader-facing message when decoding an incoming Invite that exceeds a
    /// per-category way limit (never suggests issuer CLI flags to a reader).
    pub fn reader_message(&self) -> String {
        match self.kind {
            WayLimitKind::DirectAddresses => format!(
                "Invite offers too many direct addresses ({}; maximum is {})",
                self.count, self.limit
            ),
            WayLimitKind::Hostnames => format!(
                "Invite offers too many hostnames ({}; maximum is {})",
                self.count, self.limit
            ),
            WayLimitKind::Relays => format!(
                "Invite offers too many relays ({}; maximum is {})",
                self.count, self.limit
            ),
            WayLimitKind::Wsl => format!(
                "Invite offers too many WSL ways ({}; maximum is {})",
                self.count, self.limit
            ),
        }
    }
}

impl fmt::Display for WayLimitOverflow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            WayLimitKind::DirectAddresses => write!(
                formatter,
                "invite has {} direct addresses, exceeding the {}-address limit; omit automatic \
                 addresses with --no-addresses or reduce manual endpoints",
                self.count, self.limit
            ),
            WayLimitKind::Hostnames => write!(
                formatter,
                "invite has {} hostnames, exceeding the {}-hostname limit; remove extra hostnames \
                 before issuing",
                self.count, self.limit
            ),
            WayLimitKind::Relays => write!(
                formatter,
                "invite has {} relays, exceeding the {}-relay limit; remove extra relays before \
                 issuing",
                self.count, self.limit
            ),
            WayLimitKind::Wsl => write!(
                formatter,
                "invite has {} WSL ways, exceeding the {}-way limit; offer at most one WSL way",
                self.count, self.limit
            ),
        }
    }
}

/// Failure decoding or previewing a version 2 Invite.
///
/// Never embeds raw token bytes or the complete Invite text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InviteDecodeError {
    kind: InviteErrorKind,
    message: String,
    way_limit_exceeded: Option<WayLimitOverflow>,
}

impl InviteDecodeError {
    fn new(kind: InviteErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            way_limit_exceeded: None,
        }
    }

    fn way_limit(overflow: WayLimitOverflow) -> Self {
        Self {
            kind: InviteErrorKind::Malformed,
            message: overflow.reader_message(),
            way_limit_exceeded: Some(overflow),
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

    /// Structured per-category overflow details when decoding failed because
    /// the Invite exceeded the 64-IP, 16-hostname, 16-relay, or 1-WSL bound.
    pub const fn way_limit_exceeded(&self) -> Option<WayLimitOverflow> {
        self.way_limit_exceeded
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
    /// Two offered ways encode to the same destination within the same origin.
    DuplicateWay,
    /// Offered ways exceeded a per-category limit (64 IPs, 16 hostnames,
    /// 16 relays, or 1 WSL way). Never truncated.
    TooManyWays(WayLimitOverflow),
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
            Self::TooManyWays(overflow) => overflow.fmt(formatter),
            Self::TooLarge {
                encoded_bytes,
                max_bytes,
            } => write!(
                formatter,
                "Invite is too large ({encoded_bytes} bytes; maximum is {max_bytes} bytes); \
                 remove extra relays, hostnames, or addresses and try again"
            ),
        }
    }
}

impl std::error::Error for InviteEncodeError {}

/// Encodes `invite` into its canonical `shaman-v2-` Base32 string under
/// [`DirectAddressPolicy::STANDARD`].
///
/// Validates the hostname, all offered ways (normalizing mapped IPv4 and
/// excluding link-local, loopback, unspecified, multicast, broadcast, scoped,
/// and port-zero direct addresses), uniqueness and the 32 KiB total size
/// ceiling before allocating the output payload. Never drops or truncates ways
/// to fit.
pub fn encode_invite_v2(invite: &InviteV2) -> Result<InviteText, InviteEncodeError> {
    encode_invite_v2_with_policy(invite, DirectAddressPolicy::STANDARD)
}

/// Like [`encode_invite_v2`], enforcing direct-address eligibility with
/// `policy`.
pub fn encode_invite_v2_with_policy(
    invite: &InviteV2,
    policy: DirectAddressPolicy,
) -> Result<InviteText, InviteEncodeError> {
    let binary = WipedBytes(encode_invite_v2_binary_with_policy(invite, policy)?);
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

/// Encodes `invite` into its compact binary v2 payload under
/// [`DirectAddressPolicy::STANDARD`].
///
/// Enforces the exact same validation and [`MAX_INVITE_ENCODED_BYTES`] ceiling
/// as [`encode_invite_v2`].
pub fn encode_invite_v2_binary(invite: &InviteV2) -> Result<Vec<u8>, InviteEncodeError> {
    encode_invite_v2_binary_with_policy(invite, DirectAddressPolicy::STANDARD)
}

/// Like [`encode_invite_v2_binary`], enforcing direct-address eligibility with
/// `policy`.
pub fn encode_invite_v2_binary_with_policy(
    invite: &InviteV2,
    policy: DirectAddressPolicy,
) -> Result<Vec<u8>, InviteEncodeError> {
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
    let mut ip_count = 0usize;
    let mut hostname_count = 0usize;
    let mut relay_count = 0usize;
    let mut wsl_count = 0usize;

    for way in &invite.ways {
        let (canonical, record) = prepare_way(way, policy)?;
        if !seen.insert(canonical) {
            return Err(InviteEncodeError::DuplicateWay);
        }
        match way {
            Way::Direct(_) => ip_count += 1,
            Way::Hostname { .. } => hostname_count += 1,
            Way::Relay(_) => relay_count += 1,
            Way::Wsl { .. } => wsl_count += 1,
            Way::Unknown => {}
        }
        total_binary_len = total_binary_len.saturating_add(record.wire_len());
        encoded_ways.push(record);
    }

    if ip_count > MAX_DIRECT_ADDRESSES {
        return Err(InviteEncodeError::TooManyWays(WayLimitOverflow {
            kind: WayLimitKind::DirectAddresses,
            count: ip_count,
            limit: MAX_DIRECT_ADDRESSES,
        }));
    }
    if hostname_count > MAX_DIRECT_HOSTNAMES {
        return Err(InviteEncodeError::TooManyWays(WayLimitOverflow {
            kind: WayLimitKind::Hostnames,
            count: hostname_count,
            limit: MAX_DIRECT_HOSTNAMES,
        }));
    }
    if relay_count > MAX_RELAYS {
        return Err(InviteEncodeError::TooManyWays(WayLimitOverflow {
            kind: WayLimitKind::Relays,
            count: relay_count,
            limit: MAX_RELAYS,
        }));
    }
    if wsl_count > MAX_WSL_WAYS {
        return Err(InviteEncodeError::TooManyWays(WayLimitOverflow {
            kind: WayLimitKind::Wsl,
            count: wsl_count,
            limit: MAX_WSL_WAYS,
        }));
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

fn decode_trimmed_v2_envelope(invite: &str) -> Result<WipedBytes, InviteDecodeError> {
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
    let binary = decode_base32(encoded).map_err(|_| {
        InviteDecodeError::new(InviteErrorKind::Malformed, "Invite payload is malformed")
    })?;
    Ok(WipedBytes(binary))
}

fn parse_trimmed_invite_v2(invite: &str) -> Result<InviteV2, InviteDecodeError> {
    let binary = decode_trimmed_v2_envelope(invite)?;
    decode_invite_v2_binary(&binary.0)
}

fn decode_v2_header(
    bytes: &[u8],
) -> Result<(IdentityPin, InviteToken, String, usize), InviteDecodeError> {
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

    Ok((serving_pin, token, hostname.to_owned(), ways_start))
}

fn read_framed_record<'a>(
    bytes: &'a [u8],
    cursor: &mut usize,
) -> Result<(u8, &'a [u8]), InviteDecodeError> {
    let way_type = bytes[*cursor];
    *cursor += 1;

    if *cursor >= bytes.len() {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite payload is malformed",
        ));
    }
    let len_tag = bytes[*cursor];
    *cursor += 1;

    let value_len = if len_tag < EXTENDED_LENGTH_MARKER {
        usize::from(len_tag)
    } else {
        if *cursor + 2 > bytes.len() {
            return Err(InviteDecodeError::new(
                InviteErrorKind::Malformed,
                "Invite payload is malformed",
            ));
        }
        let extended = u16::from_be_bytes([bytes[*cursor], bytes[*cursor + 1]]);
        *cursor += 2;
        if extended < u16::from(EXTENDED_LENGTH_MARKER) {
            return Err(InviteDecodeError::new(
                InviteErrorKind::Malformed,
                "Invite payload is malformed",
            ));
        }
        usize::from(extended)
    };

    if *cursor + value_len > bytes.len() {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite payload is malformed",
        ));
    }
    let value = &bytes[*cursor..*cursor + value_len];
    *cursor += value_len;
    Ok((way_type, value))
}

/// Decodes a compact binary version 2 Invite payload, understanding all Phase 1
/// record types (`1..=15`, TCP and dual-port, using TCP in Phase 1).
///
/// Enforces [`MAX_INVITE_BINARY_BYTES`], minimal way record lengths, canonical
/// relay addresses, nonzero ports, per-origin uniqueness (preserving cross-
/// origin overlaps and deduplicating endpoints on projection), per-category
/// bounds (64 IPs, 16 hostnames, 16 Relays, 1 WSL), hostname validation and
/// skipping of well-framed unknown way types.
pub fn decode_invite_v2_binary(bytes: &[u8]) -> Result<InviteV2, InviteDecodeError> {
    let staged = decode_staged_invite_v2_binary(bytes)?;
    Ok(InviteV2 {
        serving_pin: staged.serving_pin,
        token: staged.token,
        hostname: staged.hostname,
        ways: project_staged_ways(&staged.ways),
    })
}

/// Projects full-provenance [`StagedWay`] entries to deduplicated [`Way`]
/// values for display/client surfaces, preserving first-seen order and using
/// the TCP port for dual-port endpoints.
pub fn project_staged_ways(staged_ways: &[StagedWay]) -> Vec<Way> {
    let mut ways = Vec::with_capacity(staged_ways.len());
    let mut seen_ips = HashSet::new();
    let mut seen_hostnames = HashSet::new();
    let mut seen_relays = HashSet::new();
    let mut seen_wsl = HashSet::new();
    for way in staged_ways {
        match way {
            StagedWay::Direct(StagedDirectWay::Ip(ip)) => {
                let addr = ip.tcp_socket_addr();
                if seen_ips.insert(addr) {
                    ways.push(Way::Direct(addr));
                }
            }
            StagedWay::Direct(StagedDirectWay::Hostname(host)) => {
                let key = (host.host.canonical_ascii().to_owned(), host.ports.tcp.get());
                if seen_hostnames.insert(key) {
                    ways.push(Way::Hostname {
                        host: host.host.display().to_owned(),
                        port: host.ports.tcp.get(),
                    });
                }
            }
            StagedWay::Relay(relay) => {
                if seen_relays.insert(relay.clone()) {
                    ways.push(Way::Relay(relay.clone()));
                }
            }
            StagedWay::Wsl { port } => {
                if seen_wsl.insert(*port) {
                    ways.push(Way::Wsl { port: *port });
                }
            }
        }
    }
    ways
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
    InviteOnlyHostname(Vec<u8>),
    HttpsRelay(&'a [u8]),
    LoopbackHttpRelay(&'a [u8]),
    Wsl([u8; 4]),
}

impl PreparedWay<'_> {
    fn way_type(&self) -> u8 {
        match self {
            Self::Ipv4(_) => WAY_TYPE_IPV4,
            Self::Ipv6(_) => WAY_TYPE_IPV6,
            Self::InviteOnlyHostname(_) => WAY_TYPE_INVITE_ONLY_HOSTNAME,
            Self::HttpsRelay(_) => WAY_TYPE_HTTPS_RELAY,
            Self::LoopbackHttpRelay(_) => WAY_TYPE_LOOPBACK_HTTP_RELAY,
            Self::Wsl(_) => WAY_TYPE_WSL,
        }
    }

    fn value(&self) -> &[u8] {
        match self {
            Self::Ipv4(bytes) => bytes,
            Self::Ipv6(bytes) => bytes,
            Self::InviteOnlyHostname(bytes) => bytes,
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
    Hostname(String, u16),
    Relay(&'a str),
    Wsl(u32),
}

fn prepare_way(
    way: &Way,
    policy: DirectAddressPolicy,
) -> Result<(CanonicalWay<'_>, PreparedWay<'_>), InviteEncodeError> {
    match way {
        Way::Direct(address) => {
            let normalized = policy
                .normalize_socket_addr(*address)
                .map_err(|reason| InviteEncodeError::InvalidWay(reason.to_string()))?;
            match normalized {
                SocketAddr::V4(v4) => {
                    let mut value = [0_u8; 6];
                    value[..4].copy_from_slice(&v4.ip().octets());
                    value[4..].copy_from_slice(&v4.port().to_be_bytes());
                    Ok((CanonicalWay::Ipv4(v4), PreparedWay::Ipv4(value)))
                }
                SocketAddr::V6(v6) => {
                    let mut value = [0_u8; 18];
                    value[..16].copy_from_slice(&v6.ip().octets());
                    value[16..].copy_from_slice(&v6.port().to_be_bytes());
                    Ok((
                        CanonicalWay::Ipv6(*v6.ip(), v6.port()),
                        PreparedWay::Ipv6(value),
                    ))
                }
            }
        }
        Way::Hostname { host, port } => {
            let parsed = DirectHostname::parse_exact(host)
                .map_err(|err| InviteEncodeError::InvalidWay(err.to_string()))?;
            let tcp = NonZeroU16::new(*port).ok_or_else(|| {
                InviteEncodeError::InvalidWay("Invite hostname port must be nonzero".to_owned())
            })?;
            let mut value = Vec::with_capacity(parsed.display().len() + 2);
            value.extend_from_slice(parsed.display().as_bytes());
            value.extend_from_slice(&tcp.get().to_be_bytes());
            Ok((
                CanonicalWay::Hostname(parsed.canonical_ascii().to_owned(), tcp.get()),
                PreparedWay::InviteOnlyHostname(value),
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

fn decode_relay_url(scheme: &str, value: &[u8]) -> Result<String, InviteDecodeError> {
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
        Ok(canonical) if canonical == full && !authority_has_port_zero(rest) => Ok(full),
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

// ---------------------------------------------------------------------------
// Staged Phase 1 v2 Invite codec (types 1..=15, #1172, Spec #1168, ADRs 0119 & 0121)
//
// Staged behind internal interfaces until the coordinated Phase 1 cutover
// (#1177). Live writers remain on pre-cutover types 1..=5 until cutover, and
// Phase 1 live writers never emit dual-port offers (types 10..=15).
// ---------------------------------------------------------------------------

/// A decoded or to-be-encoded staged Phase 1 version 2 Invite carrying
/// automatic/manual direct IP and hostname ways, optional dual-port records
/// (`10..=15`), Relays (`3`/`4`), and WSL (`5`).
///
/// The `token` is redacted in `Debug`; `hostname` and `ways` are untrusted
/// hints until the serving identity is proven against `serving_pin`.
#[derive(Clone, Eq, PartialEq)]
pub struct StagedInviteV2 {
    pub serving_pin: IdentityPin,
    pub token: InviteToken,
    pub hostname: String,
    pub ways: Vec<StagedWay>,
}

impl StagedInviteV2 {
    /// Normalizes mapped IPv4 direct ways and drops direct IP entries that are
    /// ineligible under `policy`, preserving origin provenance, cross-origin
    /// overlaps, hostnames, Relays, and WSL ways.
    pub fn sanitized_ways(&self, policy: DirectAddressPolicy) -> Vec<StagedWay> {
        let mut kept = Vec::with_capacity(self.ways.len());
        for way in &self.ways {
            match way {
                StagedWay::Direct(StagedDirectWay::Ip(ip_ep)) => {
                    if let Ok(normalized) = policy.normalize_socket_addr(ip_ep.tcp_socket_addr()) {
                        kept.push(StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                            ip: normalized.ip(),
                            ports: ip_ep.ports,
                            provenance: ip_ep.provenance,
                        })));
                    }
                }
                StagedWay::Direct(StagedDirectWay::Hostname(_))
                | StagedWay::Relay(_)
                | StagedWay::Wsl { .. } => kept.push(way.clone()),
            }
        }
        kept
    }

    /// Produces the deduplicated dial plan for this Invite under `policy`: WSL
    /// first, then eligible direct ways deduplicated by canonical key (so
    /// overlapping automatic/persistent and manual/invite-only endpoints are
    /// dialled once), then unique Relays.
    pub fn dial_plan(&self, policy: DirectAddressPolicy) -> Vec<StagedWay> {
        deduplicate_for_dialling(&self.sanitized_ways(policy))
    }

    /// Builds the non-secret preview shown to a reader before trusting or
    /// dialling this Invite under [`DirectAddressPolicy::STANDARD`], keeping
    /// `hostname` strictly display-only and preserving hostname spelling and
    /// provenance.
    pub fn preview(&self) -> StagedInvitePreview {
        self.preview_with_policy(DirectAddressPolicy::STANDARD)
    }

    /// Like [`Self::preview`], applying `policy` when filtering direct IP ways.
    pub fn preview_with_policy(&self, policy: DirectAddressPolicy) -> StagedInvitePreview {
        let sanitized = self.sanitized_ways(policy);
        StagedInvitePreview::from_ways(&self.hostname, self.serving_pin, &sanitized)
    }

    /// Checks the per-category way limits (64 IPs, 16 hostnames, 16 Relays,
    /// 1 WSL way) without truncating.
    pub fn validate_way_limits(ways: &[StagedWay]) -> Result<(), WayLimitOverflow> {
        let mut ip_count = 0usize;
        let mut hostname_count = 0usize;
        let mut relay_count = 0usize;
        let mut wsl_count = 0usize;
        for way in ways {
            match way {
                StagedWay::Direct(StagedDirectWay::Ip(_)) => ip_count += 1,
                StagedWay::Direct(StagedDirectWay::Hostname(_)) => hostname_count += 1,
                StagedWay::Relay(_) => relay_count += 1,
                StagedWay::Wsl { .. } => wsl_count += 1,
            }
        }
        if ip_count > MAX_DIRECT_ADDRESSES {
            return Err(WayLimitOverflow {
                kind: WayLimitKind::DirectAddresses,
                count: ip_count,
                limit: MAX_DIRECT_ADDRESSES,
            });
        }
        if hostname_count > MAX_DIRECT_HOSTNAMES {
            return Err(WayLimitOverflow {
                kind: WayLimitKind::Hostnames,
                count: hostname_count,
                limit: MAX_DIRECT_HOSTNAMES,
            });
        }
        if relay_count > MAX_RELAYS {
            return Err(WayLimitOverflow {
                kind: WayLimitKind::Relays,
                count: relay_count,
                limit: MAX_RELAYS,
            });
        }
        if wsl_count > MAX_WSL_WAYS {
            return Err(WayLimitOverflow {
                kind: WayLimitKind::Wsl,
                count: wsl_count,
                limit: MAX_WSL_WAYS,
            });
        }
        Ok(())
    }
}

impl fmt::Debug for StagedInviteV2 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StagedInviteV2")
            .field("serving_pin", &self.serving_pin)
            .field("token", &self.token)
            .field("hostname", &self.hostname)
            .field("ways", &self.ways)
            .finish()
    }
}

/// Encodes `invite` into its canonical `shaman-v2-` Base32 string under
/// [`DirectAddressPolicy::STANDARD`] using staged Phase 1 record types
/// (`1..=15`).
///
/// Validates the display hostname, every offered way, per-origin uniqueness
/// (preserving cross-origin overlaps), per-category limits (64 IPs, 16
/// hostnames, 16 Relays, 1 WSL), and the 32 KiB total encoded ceiling before
/// allocating the output payload. Never drops or truncates ways to fit.
pub fn encode_staged_invite_v2(invite: &StagedInviteV2) -> Result<InviteText, InviteEncodeError> {
    encode_staged_invite_v2_with_policy(invite, DirectAddressPolicy::STANDARD)
}

/// Live Phase 1 writer helper: encodes `invite` using ONLY TCP-only record
/// types (`1..=9`), explicitly rejecting any dual-port (`udp: Some(_)`) entry
/// so Phase 1 live writers never emit dual-port records (`10..=15`).
pub fn encode_live_invite_v2_with_policy(
    invite: &StagedInviteV2,
    policy: DirectAddressPolicy,
) -> Result<InviteText, InviteEncodeError> {
    for way in &invite.ways {
        if let StagedWay::Direct(direct) = way
            && direct.ports().has_udp()
        {
            return Err(InviteEncodeError::InvalidWay(
                "Phase 1 live invites emit TCP-only direct ways (never dual-port)".to_owned(),
            ));
        }
    }
    encode_staged_invite_v2_with_policy(invite, policy)
}

/// Like [`encode_staged_invite_v2`], enforcing direct-address eligibility with
/// `policy`.
pub fn encode_staged_invite_v2_with_policy(
    invite: &StagedInviteV2,
    policy: DirectAddressPolicy,
) -> Result<InviteText, InviteEncodeError> {
    let binary = WipedBytes(encode_staged_invite_v2_binary_with_policy(invite, policy)?);
    let base32_len = base32_encoded_len(binary.0.len());
    let mut text = String::with_capacity(INVITE_V2_PREFIX.len() + base32_len);
    text.push_str(INVITE_V2_PREFIX);
    encode_base32_into(&binary.0, &mut text);
    debug_assert!(text.len() <= MAX_INVITE_ENCODED_BYTES);
    Ok(InviteText(text))
}

/// Encodes `invite` into its compact binary v2 payload under
/// [`DirectAddressPolicy::STANDARD`] using staged Phase 1 record types
/// (`1..=15`).
pub fn encode_staged_invite_v2_binary(
    invite: &StagedInviteV2,
) -> Result<Vec<u8>, InviteEncodeError> {
    encode_staged_invite_v2_binary_with_policy(invite, DirectAddressPolicy::STANDARD)
}

/// Like [`encode_staged_invite_v2_binary`], enforcing direct-address
/// eligibility with `policy`.
pub fn encode_staged_invite_v2_binary_with_policy(
    invite: &StagedInviteV2,
    policy: DirectAddressPolicy,
) -> Result<Vec<u8>, InviteEncodeError> {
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
        let record = prepare_staged_way(way, policy)?;
        if !seen.insert(staged_canonical_key(way)) {
            return Err(InviteEncodeError::DuplicateWay);
        }
        total_binary_len = total_binary_len.saturating_add(record.wire_len());
        encoded_ways.push(record);
    }

    StagedInviteV2::validate_way_limits(&invite.ways).map_err(InviteEncodeError::TooManyWays)?;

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

/// Parses a staged Phase 1 version 2 Invite on a strict delivery path
/// (pair-back, interactive pairing, programmatic callers).
///
/// Rejects inputs exceeding [`MAX_INVITE_ENCODED_BYTES`] before decoding or
/// allocating, rejects surrounding whitespace, understands record types
/// `1..=15`, skips well-framed unknown types, asks to update here for
/// unknown-only invites, rejects per-origin duplicates while keeping
/// cross-origin overlaps, and enforces the 64-IP / 16-hostname / 16-relay /
/// 1-WSL bounds without truncating.
pub fn parse_staged_invite_v2(invite: &str) -> Result<StagedInviteV2, InviteDecodeError> {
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
    let binary = decode_trimmed_v2_envelope(invite)?;
    decode_staged_invite_v2_binary(&binary.0)
}

/// Parses a staged Phase 1 version 2 Invite supplied by user input (paste,
/// scan, preview).
///
/// Rejects inputs exceeding [`MAX_INVITE_ENCODED_BYTES`] before trimming,
/// decoding or allocating, then strips surrounding whitespace before parsing.
pub fn parse_staged_user_invite_v2(invite: &str) -> Result<StagedInviteV2, InviteDecodeError> {
    if invite.len() > MAX_INVITE_ENCODED_BYTES {
        return Err(InviteDecodeError::new(
            InviteErrorKind::Malformed,
            "Invite exceeds the 32 KiB size limit",
        ));
    }
    let binary = decode_trimmed_v2_envelope(invite.trim())?;
    decode_staged_invite_v2_binary(&binary.0)
}

/// Decodes and previews a user-supplied staged Phase 1 version 2 Invite
/// without dialling any way under [`DirectAddressPolicy::STANDARD`].
pub fn preview_staged_invite_v2(invite: &str) -> Result<StagedInvitePreview, InviteDecodeError> {
    preview_staged_invite_v2_with_policy(invite, DirectAddressPolicy::STANDARD)
}

/// Like [`preview_staged_invite_v2`], applying `policy` when filtering direct
/// IP ways.
pub fn preview_staged_invite_v2_with_policy(
    invite: &str,
    policy: DirectAddressPolicy,
) -> Result<StagedInvitePreview, InviteDecodeError> {
    parse_staged_user_invite_v2(invite).map(|parsed| parsed.preview_with_policy(policy))
}

/// Decodes a compact binary staged Phase 1 version 2 Invite payload (types
/// `1..=15`).
pub fn decode_staged_invite_v2_binary(bytes: &[u8]) -> Result<StagedInviteV2, InviteDecodeError> {
    let (serving_pin, token, hostname, ways_start) = decode_v2_header(bytes)?;

    let mut cursor = ways_start;
    let mut ways = Vec::new();
    let mut seen = HashSet::new();
    let mut total_records = 0_usize;

    while cursor < bytes.len() {
        let (way_type, value) = read_framed_record(bytes, &mut cursor)?;
        total_records += 1;

        if let Some(way) = decode_staged_way(way_type, value)? {
            let key = staged_canonical_key(&way);
            if !seen.insert(key) {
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

    StagedInviteV2::validate_way_limits(&ways).map_err(InviteDecodeError::way_limit)?;

    Ok(StagedInviteV2 {
        serving_pin,
        token,
        hostname,
        ways,
    })
}

/// Per-origin canonical deduplication key for staged v2 invite records, shared
/// by both encoding and decoding so the two sides can never drift.
///
/// Keying direct ways by `(origin, canonical destination, effective DirectPorts)`
/// matches `StagedOffer::build` (#506) and Spec #1168 ("Compare canonical
/// case-insensitive ASCII plus effective ports"): identical endpoints within one
/// origin (including mapped IPv4, case-insensitive, and IDNA equivalents) are
/// rejected as duplicates, distinct effective ports remain distinct, and
/// automatic/persistent vs manual/invite-only overlaps are preserved
/// independently across origins.
#[derive(Eq, Hash, PartialEq)]
enum StagedCanonicalWay {
    Ip(IpProvenance, IpAddr, DirectPorts),
    Hostname(HostnameProvenance, String, DirectPorts),
    Relay(String),
    Wsl(u32),
}

fn staged_canonical_key(way: &StagedWay) -> StagedCanonicalWay {
    match way {
        StagedWay::Direct(StagedDirectWay::Ip(ip)) => {
            StagedCanonicalWay::Ip(ip.provenance, ip.ip.to_canonical(), ip.ports)
        }
        StagedWay::Direct(StagedDirectWay::Hostname(host)) => StagedCanonicalWay::Hostname(
            host.provenance,
            host.host.canonical_ascii().to_owned(),
            host.ports,
        ),
        StagedWay::Relay(relay) => StagedCanonicalWay::Relay(relay.clone()),
        StagedWay::Wsl { port } => StagedCanonicalWay::Wsl(*port),
    }
}

struct PreparedStagedWay {
    way_type: u8,
    value: Vec<u8>,
}

impl PreparedStagedWay {
    fn wire_len(&self) -> usize {
        let len = self.value.len();
        let len_field = if len < usize::from(EXTENDED_LENGTH_MARKER) {
            1
        } else {
            3
        };
        1_usize.saturating_add(len_field).saturating_add(len)
    }

    fn write_into(&self, out: &mut Vec<u8>) {
        out.push(self.way_type);
        if self.value.len() < usize::from(EXTENDED_LENGTH_MARKER) {
            out.push(u8::try_from(self.value.len()).expect("short length fits in u8"));
        } else {
            out.push(EXTENDED_LENGTH_MARKER);
            let extended =
                u16::try_from(self.value.len()).expect("validated way value fits in u16 length");
            out.extend_from_slice(&extended.to_be_bytes());
        }
        out.extend_from_slice(&self.value);
    }
}

fn prepare_staged_way(
    way: &StagedWay,
    policy: DirectAddressPolicy,
) -> Result<PreparedStagedWay, InviteEncodeError> {
    match way {
        StagedWay::Direct(StagedDirectWay::Ip(ip_ep)) => {
            let normalized = policy
                .normalize_socket_addr(ip_ep.tcp_socket_addr())
                .map_err(|reason| InviteEncodeError::InvalidWay(reason.to_string()))?;
            let canonical_ip = normalized.ip();
            let tcp = ip_ep.ports.tcp;
            let udp = ip_ep.ports.udp;
            let way_type = match (canonical_ip.is_ipv4(), ip_ep.provenance, udp.is_some()) {
                (true, IpProvenance::Automatic, false) => WAY_TYPE_IPV4,
                (true, IpProvenance::Automatic, true) => WAY_TYPE_DUAL_IPV4,
                (true, IpProvenance::Manual, false) => WAY_TYPE_MANUAL_IPV4,
                (true, IpProvenance::Manual, true) => WAY_TYPE_DUAL_MANUAL_IPV4,
                (false, IpProvenance::Automatic, false) => WAY_TYPE_IPV6,
                (false, IpProvenance::Automatic, true) => WAY_TYPE_DUAL_IPV6,
                (false, IpProvenance::Manual, false) => WAY_TYPE_MANUAL_IPV6,
                (false, IpProvenance::Manual, true) => WAY_TYPE_DUAL_MANUAL_IPV6,
            };
            let addr_len = if canonical_ip.is_ipv4() { 4 } else { 16 };
            let mut value = Vec::with_capacity(addr_len + if udp.is_some() { 4 } else { 2 });
            match canonical_ip {
                IpAddr::V4(v4) => value.extend_from_slice(&v4.octets()),
                IpAddr::V6(v6) => value.extend_from_slice(&v6.octets()),
            }
            value.extend_from_slice(&tcp.get().to_be_bytes());
            if let Some(udp) = udp {
                value.extend_from_slice(&udp.get().to_be_bytes());
            }
            Ok(PreparedStagedWay { way_type, value })
        }
        StagedWay::Direct(StagedDirectWay::Hostname(host_ep)) => {
            let host_bytes = host_ep.host.display().as_bytes();
            let tcp = host_ep.ports.tcp;
            let udp = host_ep.ports.udp;
            let way_type = match (host_ep.provenance, udp.is_some()) {
                (HostnameProvenance::Persistent, false) => WAY_TYPE_CONFIGURED_HOSTNAME,
                (HostnameProvenance::Persistent, true) => WAY_TYPE_DUAL_CONFIGURED_HOSTNAME,
                (HostnameProvenance::InviteOnly, false) => WAY_TYPE_INVITE_ONLY_HOSTNAME,
                (HostnameProvenance::InviteOnly, true) => WAY_TYPE_DUAL_INVITE_ONLY_HOSTNAME,
            };
            let mut value =
                Vec::with_capacity(host_bytes.len() + if udp.is_some() { 4 } else { 2 });
            value.extend_from_slice(host_bytes);
            value.extend_from_slice(&tcp.get().to_be_bytes());
            if let Some(udp) = udp {
                value.extend_from_slice(&udp.get().to_be_bytes());
            }
            if u16::try_from(value.len()).is_err() {
                return Err(InviteEncodeError::InvalidWay(
                    "Invite hostname way exceeds maximum record length".to_owned(),
                ));
            }
            Ok(PreparedStagedWay { way_type, value })
        }
        StagedWay::Relay(relay) => {
            let record = prepare_relay_way(relay)?;
            Ok(PreparedStagedWay {
                way_type: record.way_type(),
                value: record.value().to_vec(),
            })
        }
        StagedWay::Wsl { port } => {
            if *port == 0 {
                return Err(InviteEncodeError::InvalidWay(
                    "Invite WSL port must be nonzero".to_owned(),
                ));
            }
            Ok(PreparedStagedWay {
                way_type: WAY_TYPE_WSL,
                value: port.to_be_bytes().to_vec(),
            })
        }
    }
}

fn malformed_addresses() -> InviteDecodeError {
    InviteDecodeError::new(InviteErrorKind::Malformed, "Invite addresses are malformed")
}

fn decode_nonzero_port(hi: u8, lo: u8) -> Result<NonZeroU16, InviteDecodeError> {
    NonZeroU16::new(u16::from_be_bytes([hi, lo])).ok_or_else(malformed_addresses)
}

fn decode_staged_ipv4(
    value: &[u8],
    provenance: IpProvenance,
    dual: bool,
) -> Result<StagedWay, InviteDecodeError> {
    let (ip, ports) = if dual {
        let Ok(raw) = <[u8; 8]>::try_from(value) else {
            return Err(malformed_addresses());
        };
        let ip = IpAddr::V4(Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]));
        let tcp = decode_nonzero_port(raw[4], raw[5])?;
        let udp = decode_nonzero_port(raw[6], raw[7])?;
        (ip, DirectPorts::dual(tcp, udp))
    } else {
        let Ok(raw) = <[u8; 6]>::try_from(value) else {
            return Err(malformed_addresses());
        };
        let ip = IpAddr::V4(Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]));
        let tcp = decode_nonzero_port(raw[4], raw[5])?;
        (ip, DirectPorts::tcp_only(tcp))
    };
    Ok(StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
        ip,
        ports,
        provenance,
    })))
}

fn decode_staged_ipv6(
    value: &[u8],
    provenance: IpProvenance,
    dual: bool,
) -> Result<StagedWay, InviteDecodeError> {
    let (raw_ip, ports) = if dual {
        let Ok(raw) = <[u8; 20]>::try_from(value) else {
            return Err(malformed_addresses());
        };
        let octets: [u8; 16] = raw[..16].try_into().expect("16 IPv6 octets");
        let tcp = decode_nonzero_port(raw[16], raw[17])?;
        let udp = decode_nonzero_port(raw[18], raw[19])?;
        (Ipv6Addr::from(octets), DirectPorts::dual(tcp, udp))
    } else {
        let Ok(raw) = <[u8; 18]>::try_from(value) else {
            return Err(malformed_addresses());
        };
        let octets: [u8; 16] = raw[..16].try_into().expect("16 IPv6 octets");
        let tcp = decode_nonzero_port(raw[16], raw[17])?;
        (Ipv6Addr::from(octets), DirectPorts::tcp_only(tcp))
    };
    let ip = match raw_ip.to_ipv4_mapped() {
        Some(v4) => IpAddr::V4(v4),
        None => IpAddr::V6(raw_ip),
    };
    Ok(StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
        ip,
        ports,
        provenance,
    })))
}

fn decode_staged_hostname(
    value: &[u8],
    provenance: HostnameProvenance,
    dual: bool,
) -> Result<StagedWay, InviteDecodeError> {
    let port_bytes = if dual { 4 } else { 2 };
    if value.len() <= port_bytes {
        return Err(malformed_addresses());
    }
    let host_len = value.len() - port_bytes;
    let host_str = std::str::from_utf8(&value[..host_len]).map_err(|_| malformed_addresses())?;
    let host = DirectHostname::parse_exact(host_str).map_err(|_| malformed_addresses())?;
    let tcp = decode_nonzero_port(value[host_len], value[host_len + 1])?;
    let ports = if dual {
        let udp = decode_nonzero_port(value[host_len + 2], value[host_len + 3])?;
        DirectPorts::dual(tcp, udp)
    } else {
        DirectPorts::tcp_only(tcp)
    };
    Ok(StagedWay::Direct(StagedDirectWay::Hostname(
        DirectHostnameEndpoint {
            host,
            ports,
            provenance,
            follows_listener: false,
        },
    )))
}

fn decode_staged_way(way_type: u8, value: &[u8]) -> Result<Option<StagedWay>, InviteDecodeError> {
    match way_type {
        WAY_TYPE_IPV4 => decode_staged_ipv4(value, IpProvenance::Automatic, false).map(Some),
        WAY_TYPE_IPV6 => decode_staged_ipv6(value, IpProvenance::Automatic, false).map(Some),
        WAY_TYPE_HTTPS_RELAY => {
            decode_relay_url("https://", value).map(|url| Some(StagedWay::Relay(url)))
        }
        WAY_TYPE_LOOPBACK_HTTP_RELAY => {
            decode_relay_url("http://", value).map(|url| Some(StagedWay::Relay(url)))
        }
        WAY_TYPE_WSL => {
            let Ok(raw) = <[u8; 4]>::try_from(value) else {
                return Err(malformed_addresses());
            };
            let port = u32::from_be_bytes(raw);
            if port == 0 {
                return Err(malformed_addresses());
            }
            Ok(Some(StagedWay::Wsl { port }))
        }
        WAY_TYPE_CONFIGURED_HOSTNAME => {
            decode_staged_hostname(value, HostnameProvenance::Persistent, false).map(Some)
        }
        WAY_TYPE_MANUAL_IPV4 => decode_staged_ipv4(value, IpProvenance::Manual, false).map(Some),
        WAY_TYPE_MANUAL_IPV6 => decode_staged_ipv6(value, IpProvenance::Manual, false).map(Some),
        WAY_TYPE_INVITE_ONLY_HOSTNAME => {
            decode_staged_hostname(value, HostnameProvenance::InviteOnly, false).map(Some)
        }
        WAY_TYPE_DUAL_IPV4 => decode_staged_ipv4(value, IpProvenance::Automatic, true).map(Some),
        WAY_TYPE_DUAL_IPV6 => decode_staged_ipv6(value, IpProvenance::Automatic, true).map(Some),
        WAY_TYPE_DUAL_CONFIGURED_HOSTNAME => {
            decode_staged_hostname(value, HostnameProvenance::Persistent, true).map(Some)
        }
        WAY_TYPE_DUAL_MANUAL_IPV4 => {
            decode_staged_ipv4(value, IpProvenance::Manual, true).map(Some)
        }
        WAY_TYPE_DUAL_MANUAL_IPV6 => {
            decode_staged_ipv6(value, IpProvenance::Manual, true).map(Some)
        }
        WAY_TYPE_DUAL_INVITE_ONLY_HOSTNAME => {
            decode_staged_hostname(value, HostnameProvenance::InviteOnly, true).map(Some)
        }
        // Well-framed unknown way types are skipped; if no known ways remain,
        // the caller asks to update Shaman here.
        _ => Ok(None),
    }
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

//! Private LAN discovery secret, keyed BLAKE3 announcement tags, 53-byte
//! unpadded Base32 instance codec, and staged Phase 1 enrolment/update
//! payloads (ADR-0120, #1173).
//!
//! Each Serving Server generates one random 32-byte [`DiscoverySecret`] per
//! serving identity and shares it ONLY in successful authenticated
//! `EnrollmentPhase::Commit` responses and authenticated pairing updates for
//! all enrolled Peers (including paused ones). It is never included in
//! `Prepare`, Invites, health probes, Relay signalling, UI payloads, or logs.
//!
//! Matching an announcement (`_shaman._tcp.local.`) computes a 16-byte keyed
//! BLAKE3 tag over [`DISCOVERY_TAG_DOMAIN`], the full 32-byte serving
//! [`Fingerprint`] pin, and a fresh 16-byte [`DiscoveryNonce`], encoded as
//! `<b32(nonce)>-<b32(tag)>` (53 ASCII bytes of unpadded RFC 4648 Base32).
//! Matching is case-insensitive and never falls back to the serving
//! fingerprint alone.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use shaman_identity::Fingerprint;
use shaman_protocol::StatedGrant;
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use crate::ToldOffer;

/// DNS-SD service type advertised and browsed on the local network (ADR-0120).
pub const DISCOVERY_SERVICE_TYPE: &str = "_shaman._tcp.local.";

/// Exact UTF-8 domain-separation prefix fed into keyed BLAKE3 before `0x00`,
/// the full 32-byte serving identity pin, and the 16-byte announcement nonce.
pub const DISCOVERY_TAG_DOMAIN: &[u8] = b"Shaman LAN discovery tag v1";

/// Byte length of a private LAN discovery secret (256 bits).
pub const DISCOVERY_SECRET_LEN: usize = 32;

/// Exact ASCII length of a 32-byte discovery secret in unpadded base64url.
pub const DISCOVERY_SECRET_BASE64URL_LEN: usize = 43;

/// Byte length of a per-announcement random nonce (128 bits).
pub const DISCOVERY_NONCE_LEN: usize = 16;

/// Byte length of the truncated keyed BLAKE3 announcement tag (128 bits).
pub const DISCOVERY_TAG_LEN: usize = 16;

/// Exact unpadded RFC 4648 Base32 length of a 16-byte nonce or tag.
pub const DISCOVERY_LABEL_BASE32_LEN: usize = 26;

/// Exact byte length of a formatted `<b32(nonce)>-<b32(tag)>` DNS-SD instance
/// label (`26 + 1 + 26 = 53`, comfortably under RFC 6763's 63-octet limit).
pub const DISCOVERY_INSTANCE_LEN: usize = DISCOVERY_LABEL_BASE32_LEN * 2 + 1;

const BASE32_LOWER_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

const _: () = {
    assert!(DISCOVERY_SECRET_LEN == 32);
    assert!(DISCOVERY_SECRET_BASE64URL_LEN == 43);
    assert!(DISCOVERY_NONCE_LEN == 16);
    assert!(DISCOVERY_TAG_LEN == 16);
    assert!(DISCOVERY_LABEL_BASE32_LEN == 26);
    assert!(DISCOVERY_INSTANCE_LEN == 53);
    assert!(DISCOVERY_INSTANCE_LEN <= 63);
};

/// Failure generating, parsing, or validating a [`DiscoverySecret`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoverySecretError {
    /// OS cryptographic random source failed.
    RandomSourceFailed,
    /// Raw byte length was not 32 bytes.
    InvalidLength { expected: usize, actual: usize },
    /// Base64url encoding was wrong length, padded, malformed, or had
    /// non-canonical trailing bits.
    InvalidEncoding,
}

impl fmt::Display for DiscoverySecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RandomSourceFailed => f.write_str("could not generate random discovery material"),
            Self::InvalidLength { expected, actual } => {
                write!(
                    f,
                    "invalid discovery secret length: expected {expected} bytes, got {actual}"
                )
            }
            Self::InvalidEncoding => f.write_str("invalid discovery secret encoding"),
        }
    }
}

impl std::error::Error for DiscoverySecretError {}

/// Failure parsing a 53-byte DNS-SD LAN discovery instance name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryInstanceError {
    InvalidLength { expected: usize, actual: usize },
    MissingSeparator,
    InvalidBase32Character,
    NonCanonicalTrailingBits,
}

impl fmt::Display for DiscoveryInstanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength { expected, actual } => {
                write!(
                    f,
                    "invalid discovery instance length: expected {expected} bytes, got {actual}"
                )
            }
            Self::MissingSeparator => {
                f.write_str("invalid discovery instance format: expected hyphen separator")
            }
            Self::InvalidBase32Character => {
                f.write_str("invalid discovery instance: non-Base32 character")
            }
            Self::NonCanonicalTrailingBits => {
                f.write_str("invalid discovery instance: non-canonical Base32 trailing bits")
            }
        }
    }
}

impl std::error::Error for DiscoveryInstanceError {}

/// Private 32-byte random LAN discovery secret shared with enrolled Peers
/// (ADR-0120).
///
/// Redacts itself in [`fmt::Debug`], intentionally does NOT implement
/// [`fmt::Display`], compares in constant time, and zeroizes its bytes on drop.
#[derive(Clone)]
pub struct DiscoverySecret([u8; Self::LEN]);

impl DiscoverySecret {
    /// Length of a raw discovery secret in bytes.
    pub const LEN: usize = DISCOVERY_SECRET_LEN;

    /// Generates 32 uniformly random bytes from the OS cryptographic RNG.
    pub fn generate() -> Result<Self, DiscoverySecretError> {
        Self::generate_with(|bytes| {
            crate::crypto_provider()
                .secure_random
                .fill(bytes)
                .map_err(|_| DiscoverySecretError::RandomSourceFailed)
        })
    }

    /// Generates a secret using a caller-supplied random source for
    /// deterministic or failure-injection tests.
    pub fn generate_with<E>(
        fill: impl FnOnce(&mut [u8; Self::LEN]) -> Result<(), E>,
    ) -> Result<Self, E> {
        let mut bytes = [0u8; Self::LEN];
        if let Err(err) = fill(&mut bytes) {
            bytes.zeroize();
            return Err(err);
        }
        Ok(Self(bytes))
    }

    /// Wraps 32 raw secret bytes.
    pub const fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// Parses 32 raw secret bytes from a slice.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, DiscoverySecretError> {
        let array: [u8; Self::LEN] =
            bytes
                .try_into()
                .map_err(|_| DiscoverySecretError::InvalidLength {
                    expected: Self::LEN,
                    actual: bytes.len(),
                })?;
        Ok(Self(array))
    }

    /// The raw 32 bytes of this discovery secret.
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// Encodes the secret as a canonical 43-character unpadded base64url string.
    ///
    /// Intended strictly for private on-disk storage and authenticated
    /// pairing Commit/Update payloads; never log or surface in UI/health/invites.
    pub fn to_base64url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    /// Strictly decodes a canonical 43-character unpadded base64url secret,
    /// rejecting padding, wrong lengths, invalid characters, and non-canonical
    /// trailing bits while zeroizing temporary buffers.
    pub fn from_base64url(encoded: &str) -> Result<Self, DiscoverySecretError> {
        if encoded.len() != DISCOVERY_SECRET_BASE64URL_LEN {
            return Err(DiscoverySecretError::InvalidEncoding);
        }
        let mut buf = [0u8; Self::LEN + 3];
        let written = match URL_SAFE_NO_PAD.decode_slice(encoded.as_bytes(), &mut buf) {
            Ok(written) if written == Self::LEN => written,
            _ => {
                buf.zeroize();
                return Err(DiscoverySecretError::InvalidEncoding);
            }
        };
        let mut secret = [0u8; Self::LEN];
        secret.copy_from_slice(&buf[..written]);
        buf.zeroize();

        // Reject non-canonical trailing bits by verifying exact round-trip.
        let mut canonical = [0u8; DISCOVERY_SECRET_BASE64URL_LEN];
        let canonical_len = URL_SAFE_NO_PAD
            .encode_slice(secret, &mut canonical)
            .expect("32 bytes encode to exactly 43 base64url bytes");
        let is_canonical =
            canonical_len == encoded.len() && bool::from(canonical.ct_eq(encoded.as_bytes()));
        canonical.zeroize();
        if !is_canonical {
            secret.zeroize();
            return Err(DiscoverySecretError::InvalidEncoding);
        }
        Ok(Self(secret))
    }
}

impl Drop for DiscoverySecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl ConstantTimeEq for DiscoverySecret {
    fn ct_eq(&self, other: &Self) -> subtle::Choice {
        self.0.ct_eq(&other.0)
    }
}

impl PartialEq for DiscoverySecret {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.ct_eq(other))
    }
}

impl Eq for DiscoverySecret {}

impl fmt::Debug for DiscoverySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DiscoverySecret([redacted])")
    }
}

/// Serde adapter encoding a [`DiscoverySecret`] as strict 43-char unpadded
/// base64url for private storage and staged authenticated pairing payloads.
pub mod secret_base64url {
    use serde::{Deserializer, Serializer, de};

    use super::DiscoverySecret;

    pub fn serialize<S: Serializer>(
        secret: &DiscoverySecret,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut encoded = secret.to_base64url();
        let result = serializer.serialize_str(&encoded);
        zeroize::Zeroize::zeroize(&mut encoded);
        result
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DiscoverySecret, D::Error> {
        let mut encoded = <String as serde::Deserialize>::deserialize(deserializer)?;
        let parsed = DiscoverySecret::from_base64url(&encoded)
            .map_err(|_| de::Error::custom("invalid discovery secret encoding"));
        zeroize::Zeroize::zeroize(&mut encoded);
        parsed
    }
}

/// Serde adapter encoding an `Option<DiscoverySecret>` as strict unpadded
/// base64url when present.
pub mod opt_secret_base64url {
    use serde::{Deserializer, Serializer, de};

    use super::DiscoverySecret;

    pub fn serialize<S: Serializer>(
        secret: &Option<DiscoverySecret>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match secret {
            Some(secret) => {
                let mut encoded = secret.to_base64url();
                let result = serializer.serialize_some(&encoded);
                zeroize::Zeroize::zeroize(&mut encoded);
                result
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<DiscoverySecret>, D::Error> {
        let encoded = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
        match encoded {
            Some(mut encoded) => {
                let parsed = DiscoverySecret::from_base64url(&encoded)
                    .map(Some)
                    .map_err(|_| de::Error::custom("invalid discovery secret encoding"));
                zeroize::Zeroize::zeroize(&mut encoded);
                parsed
            }
            None => Ok(None),
        }
    }
}

/// Fresh 16-byte random nonce carried in each DNS-SD LAN announcement
/// (ADR-0120).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct DiscoveryNonce([u8; Self::LEN]);

impl DiscoveryNonce {
    /// Length of a discovery nonce in bytes.
    pub const LEN: usize = DISCOVERY_NONCE_LEN;

    /// Generates 16 uniformly random bytes from the OS cryptographic RNG.
    pub fn generate() -> Result<Self, DiscoverySecretError> {
        Self::generate_with(|bytes| {
            crate::crypto_provider()
                .secure_random
                .fill(bytes)
                .map_err(|_| DiscoverySecretError::RandomSourceFailed)
        })
    }

    /// Generates a nonce using a caller-supplied random source for tests.
    pub fn generate_with<E>(
        fill: impl FnOnce(&mut [u8; Self::LEN]) -> Result<(), E>,
    ) -> Result<Self, E> {
        let mut bytes = [0u8; Self::LEN];
        fill(&mut bytes)?;
        Ok(Self(bytes))
    }

    /// Wraps 16 raw nonce bytes.
    pub const fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// The raw 16 bytes of this nonce.
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// Encodes the 16-byte nonce as 26 lowercase unpadded RFC 4648 Base32 chars.
    pub fn to_base32(&self) -> String {
        encode_base32_16(&self.0)
    }

    /// Decodes a 26-character unpadded RFC 4648 Base32 label case-insensitively.
    pub fn from_base32_case_insensitive(label: &str) -> Result<Self, DiscoveryInstanceError> {
        decode_base32_16_case_insensitive(label).map(Self)
    }

    /// Ephemeral SRV target hostname (`<b32(nonce)>.local.`) rotated together
    /// with the instance label so passive observers cannot correlate target
    /// hostnames across rotations (ADR-0120, RFC 8882 §3.1).
    pub fn ephemeral_srv_target(&self) -> String {
        format!("{}.local.", self.to_base32())
    }
}

/// 16-byte keyed BLAKE3 authentication tag binding a discovery announcement
/// to a [`DiscoverySecret`], the full 32-byte serving [`Fingerprint`] pin,
/// and a 16-byte [`DiscoveryNonce`].
#[derive(Clone, Copy)]
pub struct DiscoveryTag([u8; Self::LEN]);

impl DiscoveryTag {
    /// Length of a discovery tag in bytes.
    pub const LEN: usize = DISCOVERY_TAG_LEN;

    /// Computes the discovery-specific keyed BLAKE3 tag:
    /// `BLAKE3_keyed(secret, DISCOVERY_TAG_DOMAIN || 0x00 || serving_pin || nonce)[..16]`.
    pub fn compute(
        secret: &DiscoverySecret,
        serving_pin: &Fingerprint,
        nonce: &DiscoveryNonce,
    ) -> Self {
        let mut hasher = blake3::Hasher::new_keyed(secret.as_bytes());
        hasher.update(DISCOVERY_TAG_DOMAIN);
        hasher.update(&[0x00]);
        hasher.update(serving_pin.as_bytes());
        hasher.update(nonce.as_bytes());
        let digest = hasher.finalize();
        let mut tag = [0u8; Self::LEN];
        tag.copy_from_slice(&digest.as_bytes()[..Self::LEN]);
        Self(tag)
    }

    /// Wraps 16 raw tag bytes.
    pub const fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// The raw 16 bytes of this tag.
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// Encodes the 16-byte tag as 26 lowercase unpadded RFC 4648 Base32 chars.
    pub fn to_base32(&self) -> String {
        encode_base32_16(&self.0)
    }

    /// Decodes a 26-character unpadded RFC 4648 Base32 label case-insensitively.
    pub fn from_base32_case_insensitive(label: &str) -> Result<Self, DiscoveryInstanceError> {
        decode_base32_16_case_insensitive(label).map(Self)
    }
}

impl ConstantTimeEq for DiscoveryTag {
    fn ct_eq(&self, other: &Self) -> subtle::Choice {
        self.0.ct_eq(&other.0)
    }
}

impl PartialEq for DiscoveryTag {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.ct_eq(other))
    }
}

impl Eq for DiscoveryTag {}

impl fmt::Debug for DiscoveryTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DiscoveryTag({})", self.to_base32())
    }
}

/// Parsed or generated 53-byte DNS-SD instance label `<b32(nonce)>-<b32(tag)>`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiscoveryInstance {
    nonce: DiscoveryNonce,
    tag: DiscoveryTag,
}

impl DiscoveryInstance {
    /// Constructs a deterministic announcement instance from `secret`, full
    /// `serving_pin`, and `nonce`.
    pub fn for_announcement(
        secret: &DiscoverySecret,
        serving_pin: &Fingerprint,
        nonce: DiscoveryNonce,
    ) -> Self {
        let tag = DiscoveryTag::compute(secret, serving_pin, &nonce);
        Self { nonce, tag }
    }

    /// Generates a fresh random-nonce announcement instance for `secret` and
    /// `serving_pin`.
    pub fn generate(
        secret: &DiscoverySecret,
        serving_pin: &Fingerprint,
    ) -> Result<Self, DiscoverySecretError> {
        let nonce = DiscoveryNonce::generate()?;
        Ok(Self::for_announcement(secret, serving_pin, nonce))
    }

    /// The 16-byte announcement nonce.
    pub const fn nonce(&self) -> DiscoveryNonce {
        self.nonce
    }

    /// The 16-byte keyed BLAKE3 tag.
    pub const fn tag(&self) -> DiscoveryTag {
        self.tag
    }

    /// Formats the 53-byte unpadded Base32 instance label `<b32(nonce)>-<b32(tag)>`.
    pub fn encode(&self) -> String {
        let mut out = String::with_capacity(DISCOVERY_INSTANCE_LEN);
        out.push_str(&self.nonce.to_base32());
        out.push('-');
        out.push_str(&self.tag.to_base32());
        debug_assert_eq!(out.len(), DISCOVERY_INSTANCE_LEN);
        out
    }

    /// Ephemeral SRV target hostname matching this instance's nonce.
    pub fn ephemeral_srv_target(&self) -> String {
        self.nonce.ephemeral_srv_target()
    }

    /// Parses a 53-byte DNS-SD instance label `<b32(nonce)>-<b32(tag)>`
    /// case-insensitively while strictly rejecting wrong lengths, padding,
    /// non-Base32 characters, and non-canonical trailing bits.
    pub fn parse(instance_name: &str) -> Result<Self, DiscoveryInstanceError> {
        let raw = instance_name.as_bytes();
        if raw.len() != DISCOVERY_INSTANCE_LEN {
            return Err(DiscoveryInstanceError::InvalidLength {
                expected: DISCOVERY_INSTANCE_LEN,
                actual: raw.len(),
            });
        }
        if raw[DISCOVERY_LABEL_BASE32_LEN] != b'-' {
            return Err(DiscoveryInstanceError::MissingSeparator);
        }
        let nonce_label = &instance_name[..DISCOVERY_LABEL_BASE32_LEN];
        let tag_label = &instance_name[DISCOVERY_LABEL_BASE32_LEN + 1..];
        let nonce = DiscoveryNonce::from_base32_case_insensitive(nonce_label)?;
        let tag = DiscoveryTag::from_base32_case_insensitive(tag_label)?;
        Ok(Self { nonce, tag })
    }

    /// Verifies in constant time whether this instance matches `serving_pin`
    /// under `secret`.
    pub fn matches(&self, serving_pin: &Fingerprint, secret: &DiscoverySecret) -> bool {
        let expected = DiscoveryTag::compute(secret, serving_pin, &self.nonce);
        bool::from(self.tag.ct_eq(&expected))
    }

    /// Verifies whether this instance matches `serving_pin` when an optional
    /// discovery secret is present. Never falls back to fingerprint-only
    /// matching when `secret` is `None`.
    pub fn matches_option(
        &self,
        serving_pin: &Fingerprint,
        secret: Option<&DiscoverySecret>,
    ) -> bool {
        secret.is_some_and(|secret| self.matches(serving_pin, secret))
    }
}

/// Staged Phase 1 enrolment response carrying an optional [`DiscoverySecret`]
/// exclusively on successful [`crate::EnrollmentPhase::Commit`] (ADR-0120).
///
/// Kept staged behind internal interfaces until the coordinated cutover
/// (#1177); the live floor-147 [`crate::EnrollmentResponse`] wire type remains
/// unchanged.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct StagedEnrollmentResponse {
    pub hostname: String,
    pub protocol_version: u32,
    #[serde(flatten)]
    pub grant: StatedGrant,
    /// Present ONLY on successful `Commit` when serving discovery state is
    /// active; always `None` (omitted from JSON) on `Prepare` and when serving
    /// discovery is suppressed.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "opt_secret_base64url"
    )]
    pub discovery_secret: Option<DiscoverySecret>,
}

impl StagedEnrollmentResponse {
    /// Builds a staged `Prepare` response, which NEVER carries a discovery secret.
    pub fn prepare(hostname: String, protocol_version: u32, grant: StatedGrant) -> Self {
        Self {
            hostname,
            protocol_version,
            grant,
            discovery_secret: None,
        }
    }

    /// Builds a staged `Commit` response carrying `discovery_secret` when active.
    pub fn commit(
        hostname: String,
        protocol_version: u32,
        grant: StatedGrant,
        discovery_secret: Option<DiscoverySecret>,
    ) -> Self {
        Self {
            hostname,
            protocol_version,
            grant,
            discovery_secret,
        }
    }
}

impl fmt::Debug for StagedEnrollmentResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StagedEnrollmentResponse")
            .field("hostname", &self.hostname)
            .field("protocol_version", &self.protocol_version)
            .field("grant", &self.grant)
            .field(
                "discovery_secret",
                &self.discovery_secret.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

/// Staged Phase 1 authenticated pairing update snapshot carrying the serving
/// LAN [`DiscoverySecret`] for all enrolled Peers, including paused ones
/// (ADR-0120).
///
/// Kept staged behind internal interfaces until the coordinated cutover
/// (#1177); the live floor-147 [`crate::OfferedRelays`] wire type remains
/// unchanged.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct StagedPairingUpdate {
    pub relays: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<ToldOffer>,
    #[serde(flatten)]
    pub grant: StatedGrant,
    /// Current serving discovery secret for this enrolled Peer (including when
    /// paused), or `None` when serving discovery is suppressed / unavailable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "opt_secret_base64url"
    )]
    pub discovery_secret: Option<DiscoverySecret>,
}

impl fmt::Debug for StagedPairingUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StagedPairingUpdate")
            .field("relays", &self.relays)
            .field("offer", &self.offer)
            .field("grant", &self.grant)
            .field(
                "discovery_secret",
                &self.discovery_secret.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

/// Encodes exactly 16 bytes into 26 lowercase unpadded RFC 4648 Base32 chars.
fn encode_base32_16(bytes: &[u8; 16]) -> String {
    let mut out = String::with_capacity(DISCOVERY_LABEL_BASE32_LEN);
    let (chunks, _) = bytes[..15].as_chunks::<5>();
    for &[b0, b1, b2, b3, b4] in chunks {
        out.push(BASE32_LOWER_ALPHABET[(b0 >> 3) as usize] as char);
        out.push(BASE32_LOWER_ALPHABET[(((b0 & 0x07) << 2) | (b1 >> 6)) as usize] as char);
        out.push(BASE32_LOWER_ALPHABET[((b1 >> 1) & 0x1F) as usize] as char);
        out.push(BASE32_LOWER_ALPHABET[(((b1 & 0x01) << 4) | (b2 >> 4)) as usize] as char);
        out.push(BASE32_LOWER_ALPHABET[(((b2 & 0x0F) << 1) | (b3 >> 7)) as usize] as char);
        out.push(BASE32_LOWER_ALPHABET[((b3 >> 2) & 0x1F) as usize] as char);
        out.push(BASE32_LOWER_ALPHABET[(((b3 & 0x03) << 3) | (b4 >> 5)) as usize] as char);
        out.push(BASE32_LOWER_ALPHABET[(b4 & 0x1F) as usize] as char);
    }
    let last = bytes[15];
    out.push(BASE32_LOWER_ALPHABET[(last >> 3) as usize] as char);
    out.push(BASE32_LOWER_ALPHABET[((last & 0x07) << 2) as usize] as char);
    debug_assert_eq!(out.len(), DISCOVERY_LABEL_BASE32_LEN);
    out
}

fn decode_base32_symbol_case_insensitive(byte: u8) -> Result<u8, DiscoveryInstanceError> {
    match byte {
        b'a'..=b'z' => Ok(byte - b'a'),
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'2'..=b'7' => Ok(byte - b'2' + 26),
        _ => Err(DiscoveryInstanceError::InvalidBase32Character),
    }
}

/// Strictly decodes 26 unpadded RFC 4648 Base32 chars (case-insensitive) into
/// exactly 16 bytes, rejecting non-zero trailing bits (`c25 & 0b00011 != 0`).
fn decode_base32_16_case_insensitive(label: &str) -> Result<[u8; 16], DiscoveryInstanceError> {
    let raw = label.as_bytes();
    if raw.len() != DISCOVERY_LABEL_BASE32_LEN {
        return Err(DiscoveryInstanceError::InvalidLength {
            expected: DISCOVERY_LABEL_BASE32_LEN,
            actual: raw.len(),
        });
    }
    let mut out = [0u8; 16];
    let (chunks, _) = raw[..24].as_chunks::<8>();
    for (block_idx, chunk) in chunks.iter().enumerate() {
        let c0 = decode_base32_symbol_case_insensitive(chunk[0])?;
        let c1 = decode_base32_symbol_case_insensitive(chunk[1])?;
        let c2 = decode_base32_symbol_case_insensitive(chunk[2])?;
        let c3 = decode_base32_symbol_case_insensitive(chunk[3])?;
        let c4 = decode_base32_symbol_case_insensitive(chunk[4])?;
        let c5 = decode_base32_symbol_case_insensitive(chunk[5])?;
        let c6 = decode_base32_symbol_case_insensitive(chunk[6])?;
        let c7 = decode_base32_symbol_case_insensitive(chunk[7])?;

        let base = block_idx * 5;
        out[base] = (c0 << 3) | (c1 >> 2);
        out[base + 1] = (c1 << 6) | (c2 << 1) | (c3 >> 4);
        out[base + 2] = (c3 << 4) | (c4 >> 1);
        out[base + 3] = (c4 << 7) | (c5 << 2) | (c6 >> 3);
        out[base + 4] = (c6 << 5) | c7;
    }
    let c24 = decode_base32_symbol_case_insensitive(raw[24])?;
    let c25 = decode_base32_symbol_case_insensitive(raw[25])?;
    if c25 & 0b00011 != 0 {
        return Err(DiscoveryInstanceError::NonCanonicalTrailingBits);
    }
    out[15] = (c24 << 3) | (c25 >> 2);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{PeerCapability, PeerGrant, PostureCeiling, Way};

    use super::*;
    use crate::{
        PairingHealth,
        invite_v2::{InviteToken, InviteV2, encode_invite_v2},
    };

    fn hex_16(bytes: &[u8; 16]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn discovery_secret_generates_32_random_bytes_and_redacts_debug() {
        let first = DiscoverySecret::generate().expect("generate first secret");
        let second = DiscoverySecret::generate().expect("generate second secret");
        assert_eq!(first.as_bytes().len(), 32);
        assert_eq!(second.as_bytes().len(), 32);
        assert_ne!(first, second);

        let encoded = first.to_base64url();
        assert_eq!(encoded.len(), DISCOVERY_SECRET_BASE64URL_LEN);
        assert_eq!(DiscoverySecret::from_base64url(&encoded), Ok(first.clone()));

        let debug = format!("{first:?}");
        assert_eq!(debug, "DiscoverySecret([redacted])");
        assert!(!debug.contains(&encoded));
        let hex: String = first
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(!debug.contains(&hex));
    }

    #[test]
    fn discovery_secret_base64url_rejects_padding_wrong_length_and_noncanonical_bits() {
        let secret = DiscoverySecret::from_bytes([0xAB; 32]);
        let valid = secret.to_base64url();
        assert_eq!(DiscoverySecret::from_base64url(&valid), Ok(secret));

        // Wrong lengths and padding.
        assert_eq!(
            DiscoverySecret::from_base64url(&format!("{valid}=")),
            Err(DiscoverySecretError::InvalidEncoding)
        );
        assert_eq!(
            DiscoverySecret::from_base64url(&valid[..42]),
            Err(DiscoverySecretError::InvalidEncoding)
        );
        assert_eq!(
            DiscoverySecret::from_base64url(""),
            Err(DiscoverySecretError::InvalidEncoding)
        );

        // Non-canonical trailing bits: 32 bytes = 256 bits, 43 base64url chars = 258 bits,
        // so the last char's low 2 bits must be 0. Flipping the last char from 'w' (48) to 'x' (49)
        // must be rejected.
        let zero = DiscoverySecret::from_bytes([0u8; 32]);
        let zero_b64 = zero.to_base64url();
        assert!(zero_b64.ends_with('A'));
        let mut non_canonical = zero_b64.into_bytes();
        *non_canonical.last_mut().unwrap() = b'B';
        let non_canonical = String::from_utf8(non_canonical).unwrap();
        assert_eq!(
            DiscoverySecret::from_base64url(&non_canonical),
            Err(DiscoverySecretError::InvalidEncoding)
        );
    }

    #[test]
    fn discovery_tag_matches_independent_keyed_blake3_and_pinned_vectors() {
        // Independent specification formula:
        // tag = BLAKE3_keyed(secret, b"Shaman LAN discovery tag v1\0" || serving_pin || nonce)[..16]
        let secret_bytes: [u8; 32] =
            core::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(1));
        let pin_bytes: [u8; 32] = core::array::from_fn(|i| 0xA0u8.wrapping_add(i as u8));
        let nonce_bytes: [u8; 16] = core::array::from_fn(|i| 0x10u8.wrapping_add(i as u8));

        let secret = DiscoverySecret::from_bytes(secret_bytes);
        let serving_pin = Fingerprint::from_bytes(pin_bytes);
        let nonce = DiscoveryNonce::from_bytes(nonce_bytes);

        let mut independent_input = Vec::new();
        independent_input.extend_from_slice(b"Shaman LAN discovery tag v1");
        independent_input.push(0x00);
        independent_input.extend_from_slice(&pin_bytes);
        independent_input.extend_from_slice(&nonce_bytes);
        let expected_hash = blake3::keyed_hash(&secret_bytes, &independent_input);
        let expected_tag: [u8; 16] = expected_hash.as_bytes()[..16].try_into().unwrap();

        let tag = DiscoveryTag::compute(&secret, &serving_pin, &nonce);
        assert_eq!(tag.as_bytes(), &expected_tag);

        let instance = DiscoveryInstance::for_announcement(&secret, &serving_pin, nonce);
        let encoded = instance.encode();
        assert_eq!(encoded.len(), 53);
        assert_eq!(encoded.as_bytes()[26], b'-');
        assert_eq!(
            instance.ephemeral_srv_target(),
            format!("{}.local.", nonce.to_base32())
        );

        // Vector 1 exact known-answer values (independently cross-checked with
        // keyed BLAKE3 and RFC 4648 unpadded Base32):
        assert_eq!(
            hex_16(tag.as_bytes()),
            "c6202979110148e0d553a7ac6e74affd",
            "pinned vector 1 tag hex"
        );
        assert_eq!(
            encoded, "caireeyuculbogazdinryhi6d4-yyqcs6irafeobvktu6wg45fp7u",
            "pinned vector 1 53-byte instance"
        );
        assert_eq!(
            instance.ephemeral_srv_target(),
            "caireeyuculbogazdinryhi6d4.local.",
            "pinned vector 1 ephemeral SRV target"
        );

        // Vector 2: boundary bytes (0x00 secret, 0xFF pin, alternating nonce)
        // proving full pin, domain separation, and zero/0xFF Base32 bit edges.
        let secret2 = DiscoverySecret::from_bytes([0x00; 32]);
        let pin2 = Fingerprint::from_bytes([0xFF; 32]);
        let nonce2 = DiscoveryNonce::from_bytes([
            0x00, 0xFF, 0x01, 0xFE, 0x02, 0xFD, 0x03, 0xFC, 0x04, 0xFB, 0x05, 0xFA, 0x06, 0xF9,
            0x07, 0xF8,
        ]);
        let mut input2 = Vec::new();
        input2.extend_from_slice(DISCOVERY_TAG_DOMAIN);
        input2.push(0x00);
        input2.extend_from_slice(&[0xFF; 32]);
        input2.extend_from_slice(nonce2.as_bytes());
        let expected2: [u8; 16] = blake3::keyed_hash(&[0x00; 32], &input2).as_bytes()[..16]
            .try_into()
            .unwrap();
        let instance2 = DiscoveryInstance::for_announcement(&secret2, &pin2, nonce2);
        assert_eq!(instance2.tag().as_bytes(), &expected2);
        assert_eq!(instance2.encode().len(), 53);
        assert_eq!(DiscoveryInstance::parse(&instance2.encode()), Ok(instance2));
        assert!(instance2.matches(&pin2, &secret2));
        // Domain separation check: changing domain string must yield a different tag.
        let mut wrong_domain_input = Vec::new();
        wrong_domain_input.extend_from_slice(b"Shaman identity fingerprint v1");
        wrong_domain_input.push(0x00);
        wrong_domain_input.extend_from_slice(pin2.as_bytes());
        wrong_domain_input.extend_from_slice(nonce2.as_bytes());
        let wrong_domain_tag: [u8; 16] = blake3::keyed_hash(&[0x00; 32], &wrong_domain_input)
            .as_bytes()[..16]
            .try_into()
            .unwrap();
        assert_ne!(instance2.tag().as_bytes(), &wrong_domain_tag);
    }

    #[test]
    fn discovery_instance_matches_case_insensitively_and_rejects_stale_wrong_pin_and_none() {
        let secret_v1 = DiscoverySecret::from_bytes([0x11; 32]);
        let secret_v2 = DiscoverySecret::from_bytes([0x22; 32]);
        let serving_pin = Fingerprint::from_bytes([0x33; 32]);
        let mut flipped_pin_bytes = [0x33; 32];
        flipped_pin_bytes[31] ^= 0x01;
        let other_pin = Fingerprint::from_bytes(flipped_pin_bytes);
        let nonce = DiscoveryNonce::from_bytes([0x44; 16]);

        let instance = DiscoveryInstance::for_announcement(&secret_v1, &serving_pin, nonce);
        let lower = instance.encode();
        let upper = lower.to_ascii_uppercase();
        let mixed: String = lower
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if i % 2 == 0 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect();

        for variant in [&lower, &upper, &mixed] {
            let parsed = DiscoveryInstance::parse(variant).expect("parse case variant");
            assert_eq!(parsed, instance);
            assert!(parsed.matches(&serving_pin, &secret_v1));
            assert!(parsed.matches_option(&serving_pin, Some(&secret_v1)));
            // Stale / rotated secret rejected.
            assert!(!parsed.matches(&serving_pin, &secret_v2));
            // Single-bit flip in full 32-byte serving pin rejected.
            assert!(!parsed.matches(&other_pin, &secret_v1));
            // No fingerprint fallback when secret is absent or substituted with pin bytes.
            assert!(!parsed.matches_option(&serving_pin, None));
            assert!(!parsed.matches(
                &serving_pin,
                &DiscoverySecret::from_bytes(*serving_pin.as_bytes())
            ));
        }
    }

    #[test]
    fn discovery_instance_parser_rejects_malformed_lengths_padding_bad_chars_and_trailing_bits() {
        let secret = DiscoverySecret::from_bytes([0x55; 32]);
        let pin = Fingerprint::from_bytes([0x66; 32]);
        let nonce = DiscoveryNonce::from_bytes([0x77; 16]);
        let valid = DiscoveryInstance::for_announcement(&secret, &pin, nonce).encode();
        assert_eq!(valid.len(), 53);

        // Wrong lengths
        assert!(matches!(
            DiscoveryInstance::parse(&valid[..52]),
            Err(DiscoveryInstanceError::InvalidLength {
                expected: 53,
                actual: 52
            })
        ));
        assert!(matches!(
            DiscoveryInstance::parse(&format!("{valid}a")),
            Err(DiscoveryInstanceError::InvalidLength {
                expected: 53,
                actual: 54
            })
        ));

        // Missing/misplaced separator
        let no_hyphen = valid.replace('-', "a");
        assert_eq!(
            DiscoveryInstance::parse(&no_hyphen),
            Err(DiscoveryInstanceError::MissingSeparator)
        );

        // Padding or invalid Base32 symbols
        for bad_char in ['=', '0', '1', '8', '9', '_', ' '] {
            let mut mutated = valid.clone().into_bytes();
            mutated[0] = bad_char as u8;
            let mutated = String::from_utf8(mutated).unwrap();
            assert_eq!(
                DiscoveryInstance::parse(&mutated),
                Err(DiscoveryInstanceError::InvalidBase32Character),
                "bad char {bad_char:?}"
            );
        }

        // Non-canonical trailing bits in either nonce (index 25) or tag (index 52):
        // 16 bytes -> 26 Base32 chars leaves 2 trailing bits on the 26th char.
        for pos in [25usize, 52usize] {
            let mut mutated = valid.clone().into_bytes();
            let orig_sym = decode_base32_symbol_case_insensitive(mutated[pos]).unwrap();
            assert_eq!(orig_sym & 0b00011, 0);
            for bad_bits in 1..=3u8 {
                mutated[pos] = BASE32_LOWER_ALPHABET[(orig_sym | bad_bits) as usize];
                let s = String::from_utf8(mutated.clone()).unwrap();
                assert_eq!(
                    DiscoveryInstance::parse(&s),
                    Err(DiscoveryInstanceError::NonCanonicalTrailingBits),
                    "pos {pos} bad_bits {bad_bits:#b}"
                );
            }
        }
    }

    #[test]
    fn staged_payloads_include_secret_only_on_commit_and_updates_and_redact_debug() {
        let secret = DiscoverySecret::from_bytes([0x99; 32]);
        let secret_b64 = secret.to_base64url();
        let paused_grant = PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask);

        // Prepare ALWAYS omits discovery_secret.
        let prepare = StagedEnrollmentResponse::prepare(
            "laptop".to_owned(),
            147,
            paused_grant.clone().into(),
        );
        assert!(prepare.discovery_secret.is_none());
        let prepare_json = serde_json::to_string(&prepare).unwrap();
        assert!(!prepare_json.contains("discovery_secret"));
        assert!(!prepare_json.contains(&secret_b64));

        // Commit includes discovery_secret (even for paused grant) and round-trips.
        let commit = StagedEnrollmentResponse::commit(
            "laptop".to_owned(),
            147,
            paused_grant.clone().into(),
            Some(secret.clone()),
        );
        let commit_json = serde_json::to_string(&commit).unwrap();
        assert!(commit_json.contains("discovery_secret"));
        let decoded_commit: StagedEnrollmentResponse = serde_json::from_str(&commit_json).unwrap();
        assert_eq!(decoded_commit, commit);
        assert!(!format!("{commit:?}").contains(&secret_b64));

        // Authenticated update includes discovery_secret for paused peers too and redacts Debug.
        let update = StagedPairingUpdate {
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: paused_grant.clone().into(),
            discovery_secret: Some(secret.clone()),
        };
        let update_json = serde_json::to_string(&update).unwrap();
        let decoded_update: StagedPairingUpdate = serde_json::from_str(&update_json).unwrap();
        assert_eq!(decoded_update, update);
        assert!(!format!("{update:?}").contains(&secret_b64));

        // Health and v2 Invites NEVER carry discovery_secret.
        let health = PairingHealth {
            protocol_version: 147,
            host: None,
            grant: paused_grant.into(),
        };
        let health_json = serde_json::to_string(&health).unwrap();
        assert!(!health_json.contains("discovery_secret"));
        assert!(!health_json.contains(&secret_b64));

        let invite = InviteV2 {
            serving_pin: Fingerprint::from_bytes([0xAA; 32]),
            token: InviteToken::from_bytes([0xBB; 32]),
            hostname: "laptop".to_owned(),
            ways: vec![Way::Relay("https://relay.example.com".to_owned())],
        };
        let encoded_invite = encode_invite_v2(&invite).unwrap();
        assert!(!encoded_invite.contains(&secret_b64));
    }
}

//! Transcript construction, SHA-512 commitments, directional 40-bit
//! verification codes, and wiped secret wrappers for experimental interactive
//! pairing (`shaman-interactive/1`, ADR-0118, #1126, #1143).

use std::{
    fmt,
    sync::atomic::{Ordering, compiler_fence},
};

use ring::digest;
use shaman_identity::Fingerprint;
use subtle::ConstantTimeEq;

use crate::canonical_relay;

/// Dedicated ALPN and suite identifier for experimental interactive pairing.
pub const INTERACTIVE_ALPN: &[u8] = b"shaman-interactive/1";

/// Exact ASCII suite identifier bound into the transcript `M`.
pub const SUITE_ID: &str = "shaman-interactive/1";

/// Exact ASCII commitment domain label bound into `C`.
pub const COMMIT_DOMAIN: &str = "shaman-interactive/1/commit/D";

/// Exact ASCII role label for the invite-issuing Serving Server (`D`).
pub const ROLE_DESKTOP_SERVER: &str = "desktop-server";

/// Exact ASCII role label for the invite-receiving Client Server (`L`).
pub const ROLE_LAPTOP_CLIENT: &str = "laptop-client";

/// Exact ASCII directional label for the first 40-bit code (`D` -> `L`).
pub const DIR_D_TO_L: &str = "D-to-L/40";

/// Exact ASCII directional label for the second 40-bit code (`L` -> `D`).
pub const DIR_L_TO_D: &str = "L-to-D/40";

/// Exact RFC 9266 §4.1 TLS exporter label (`tls-exporter` channel binding).
pub const EXPORTER_LABEL: &[u8] = b"EXPORTER-Channel-Binding";

/// Length of the RFC 9266 channel binding `B` in bytes.
pub const EXPORTER_LEN: usize = 32;

/// Length of the SHA-512 commitment `C` in bytes.
pub const COMMITMENT_LEN: usize = 64;

/// Length of each party's random share (`X` and `Y`) in bytes (80 bits total:
/// 40 bits `D -> L` + 40 bits `L -> D`).
pub const SHARE_LEN: usize = 10;

/// Length of `D`'s commitment `salt` in bytes.
pub const SALT_LEN: usize = 32;

/// Exact 32-symbol verification alphabet (all digits and uppercase ASCII
/// letters excluding `0`, `O`, `1`, and `I`).
pub const VERIFICATION_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

/// Number of canonical characters in one directional verification code (40 bits).
pub const VERIFICATION_CODE_CHARS: usize = 8;

/// Volatile byte-wiping helper matching [`crate::invite_v2`].
pub(crate) fn wipe_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid, aligned, exclusively borrowed mutable reference.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Fixed-size secret byte array wiped on drop and redacted in `Debug`.
#[derive(Clone)]
pub struct WipedArray<const N: usize>([u8; N]);

impl<const N: usize> WipedArray<N> {
    pub const fn new(bytes: [u8; N]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; N] {
        &self.0
    }

    pub fn as_mut_bytes(&mut self) -> &mut [u8; N] {
        &mut self.0
    }
}

impl<const N: usize> PartialEq for WipedArray<N> {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl<const N: usize> Eq for WipedArray<N> {}

impl<const N: usize> fmt::Debug for WipedArray<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WipedArray<{N}>(..)")
    }
}

impl<const N: usize> Drop for WipedArray<N> {
    fn drop(&mut self) {
        wipe_bytes(&mut self.0);
    }
}

/// Variable-length secret byte buffer wiped on drop and redacted in `Debug`.
#[derive(Clone)]
pub struct WipedBytes(Vec<u8>);

impl WipedBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for WipedBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WipedBytes({} bytes, redacted)", self.0.len())
    }
}

impl Drop for WipedBytes {
    fn drop(&mut self) {
        wipe_bytes(&mut self.0);
        self.0.clear();
    }
}

/// Secret UTF-8 string wiped on drop and redacted in `Debug`.
///
/// Intentionally does not implement `Display` so secret codes and Invite
/// strings cannot be accidentally logged via `%value`.
#[derive(Clone)]
pub struct WipedString(String);

impl WipedString {
    pub fn new(text: String) -> Self {
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl PartialEq for WipedString {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.as_bytes().ct_eq(other.0.as_bytes()))
    }
}

impl Eq for WipedString {}

impl fmt::Debug for WipedString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WipedString(..)")
    }
}

impl Drop for WipedString {
    fn drop(&mut self) {
        // SAFETY: wiping initialized bytes and clearing leaves an empty valid UTF-8 String.
        unsafe {
            let buf = self.0.as_mut_vec();
            wipe_bytes(buf);
            buf.clear();
        }
    }
}

/// 32-byte RFC 9266 TLS `EXPORTER-Channel-Binding` value (`B`).
///
/// Wiped on drop, compared in constant time, and redacted in `Debug`.
#[derive(Clone, Eq, PartialEq)]
pub struct ChannelBinding(WipedArray<EXPORTER_LEN>);

impl ChannelBinding {
    pub const fn from_bytes(bytes: [u8; EXPORTER_LEN]) -> Self {
        Self(WipedArray::new(bytes))
    }

    pub const fn as_bytes(&self) -> &[u8; EXPORTER_LEN] {
        self.0.as_bytes()
    }
}

impl fmt::Debug for ChannelBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ChannelBinding(..)")
    }
}

/// A validated exact canonical Relay address (`R`), preserving scheme, host,
/// any non-default port, and path.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CanonicalRelayAddress(String);

impl CanonicalRelayAddress {
    /// Validates that `address` is already in exact canonical Relay form
    /// (https:// or loopback http://, no credentials/query/fragment, normalized
    /// host/port/path).
    pub fn parse(address: impl Into<String>) -> Result<Self, InvalidRelayAddress> {
        let address = address.into();
        if canonical_relay(&address) {
            Ok(Self(address))
        } else {
            Err(InvalidRelayAddress)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CanonicalRelayAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Error returned when a Relay address is not in exact canonical form.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidRelayAddress;

impl fmt::Display for InvalidRelayAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("relay address is not in canonical form")
    }
}

impl std::error::Error for InvalidRelayAddress {}

/// Appends one length-prefixed field (`u32` big-endian length followed by raw
/// bytes) as defined by `F(...)` in Spec #1130 and #1126.
pub fn append_field(buf: &mut Vec<u8>, field: &[u8]) {
    let len = u32::try_from(field.len()).expect("interactive transcript field fits in u32");
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(field);
}

/// Inputs bound into the interactive verification transcript `M`.
#[derive(Clone)]
pub struct TranscriptInputs<'a> {
    pub binding: &'a ChannelBinding,
    pub desktop_pin: &'a Fingerprint,
    pub laptop_pin: &'a Fingerprint,
    pub relay: &'a CanonicalRelayAddress,
}

impl fmt::Debug for TranscriptInputs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscriptInputs")
            .field("binding", &self.binding)
            .field("desktop_pin", &self.desktop_pin)
            .field("laptop_pin", &self.laptop_pin)
            .field("relay", &self.relay)
            .finish()
    }
}

/// Builds the exact interactive verification transcript `M`:
///
/// ```text
/// M = F("shaman-interactive/1", B,
///       "desktop-server", D_pin, "laptop-client", L_pin,
///       R, "D-to-L/40", "L-to-D/40")
/// ```
pub fn build_transcript_m(inputs: &TranscriptInputs<'_>) -> WipedBytes {
    let relay_bytes = inputs.relay.as_str().as_bytes();
    let total_len = 9 * 4
        + SUITE_ID.len()
        + EXPORTER_LEN
        + ROLE_DESKTOP_SERVER.len()
        + Fingerprint::LEN
        + ROLE_LAPTOP_CLIENT.len()
        + Fingerprint::LEN
        + relay_bytes.len()
        + DIR_D_TO_L.len()
        + DIR_L_TO_D.len();
    let mut buf = Vec::with_capacity(total_len);
    append_field(&mut buf, SUITE_ID.as_bytes());
    append_field(&mut buf, inputs.binding.as_bytes());
    append_field(&mut buf, ROLE_DESKTOP_SERVER.as_bytes());
    append_field(&mut buf, inputs.desktop_pin.as_bytes());
    append_field(&mut buf, ROLE_LAPTOP_CLIENT.as_bytes());
    append_field(&mut buf, inputs.laptop_pin.as_bytes());
    append_field(&mut buf, relay_bytes);
    append_field(&mut buf, DIR_D_TO_L.as_bytes());
    append_field(&mut buf, DIR_L_TO_D.as_bytes());
    debug_assert_eq!(buf.len(), total_len);
    WipedBytes::new(buf)
}

/// Builds the exact SHA-512 commitment preimage:
///
/// ```text
/// F("shaman-interactive/1/commit/D", M, X, salt)
/// ```
pub fn build_commitment_preimage(
    m: &[u8],
    x: &[u8; SHARE_LEN],
    salt: &[u8; SALT_LEN],
) -> WipedBytes {
    let total_len = 4 * 4 + COMMIT_DOMAIN.len() + m.len() + SHARE_LEN + SALT_LEN;
    let mut buf = Vec::with_capacity(total_len);
    append_field(&mut buf, COMMIT_DOMAIN.as_bytes());
    append_field(&mut buf, m);
    append_field(&mut buf, x);
    append_field(&mut buf, salt);
    debug_assert_eq!(buf.len(), total_len);
    WipedBytes::new(buf)
}

/// Computes `D`'s 64-byte commitment:
///
/// ```text
/// C = SHA-512(F("shaman-interactive/1/commit/D", M, X, salt))
/// ```
pub fn compute_commitment(
    m: &[u8],
    x: &[u8; SHARE_LEN],
    salt: &[u8; SALT_LEN],
) -> [u8; COMMITMENT_LEN] {
    let preimage = build_commitment_preimage(m, x, salt);
    let digest = digest::digest(&digest::SHA512, preimage.as_slice());
    digest
        .as_ref()
        .try_into()
        .expect("SHA-512 digest is always 64 bytes")
}

/// Verifies `expected` against `compute_commitment(m, x, salt)` in constant time.
pub fn verify_commitment(
    expected: &[u8; COMMITMENT_LEN],
    m: &[u8],
    x: &[u8; SHARE_LEN],
    salt: &[u8; SALT_LEN],
) -> bool {
    let actual = compute_commitment(m, x, salt);
    bool::from(expected.ct_eq(&actual))
}

/// One 40-bit directional verification code: 8 symbols from
/// [`VERIFICATION_ALPHABET`], displayed grouped as `XXXX-XXXX`.
///
/// Compares in constant time, wipes its bytes on drop, redacts itself in
/// `Debug`, and intentionally does not implement `Display`.
#[derive(Clone)]
pub struct VerificationCode(WipedArray<VERIFICATION_CODE_CHARS>);

impl VerificationCode {
    /// Encodes 5 bytes (40 bits) into eight 5-bit groups, MSB first, using
    /// [`VERIFICATION_ALPHABET`].
    pub fn from_five_bytes(bytes: &[u8; 5]) -> Self {
        let bits = (u64::from(bytes[0]) << 32)
            | (u64::from(bytes[1]) << 24)
            | (u64::from(bytes[2]) << 16)
            | (u64::from(bytes[3]) << 8)
            | u64::from(bytes[4]);
        let mut out = [0_u8; VERIFICATION_CODE_CHARS];
        for (group, slot) in out.iter_mut().enumerate() {
            let shift = 35 - group * 5;
            let idx = ((bits >> shift) & 0x1f) as usize;
            *slot = VERIFICATION_ALPHABET[idx];
        }
        Self(WipedArray::new(out))
    }

    /// Parses user-typed verification code input locally, tolerating ASCII
    /// case, whitespace, and `-` separators while rejecting wrong lengths,
    /// look-alike symbols (`0`, `O`, `1`, `I`), and any non-alphabet character
    /// without echoing user input.
    pub fn parse(typed: &str) -> Result<Self, VerificationCodeError> {
        let mut out = [0_u8; VERIFICATION_CODE_CHARS];
        let mut count = 0usize;
        let mut bad_kind: Option<VerificationCodeError> = None;

        for ch in typed.chars() {
            if ch.is_whitespace() || ch == '-' {
                continue;
            }
            let upper = ch.to_ascii_uppercase();
            let valid_byte = u8::try_from(upper)
                .ok()
                .filter(|byte| VERIFICATION_ALPHABET.contains(byte));
            if let Some(byte) = valid_byte {
                if count < VERIFICATION_CODE_CHARS {
                    out[count] = byte;
                }
            } else if bad_kind.is_none() {
                bad_kind = Some(if matches!(upper, '0' | 'O' | '1' | 'I') {
                    VerificationCodeError::LookAlike
                } else {
                    VerificationCodeError::NotInAlphabet
                });
            }
            count += 1;
        }

        if let Some(err) = bad_kind {
            wipe_bytes(&mut out);
            return Err(err);
        }
        if count != VERIFICATION_CODE_CHARS {
            wipe_bytes(&mut out);
            return Err(VerificationCodeError::WrongLength);
        }
        Ok(Self(WipedArray::new(out)))
    }

    /// Constant-time equality over the complete 8-character canonical code.
    pub fn ct_eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    /// Formats the code as `XXXX-XXXX` for display on the owning trusted screen.
    pub fn grouped(&self) -> WipedString {
        let bytes = self.0.as_bytes();
        let mut s = String::with_capacity(VERIFICATION_CODE_CHARS + 1);
        for &b in &bytes[..4] {
            s.push(char::from(b));
        }
        s.push('-');
        for &b in &bytes[4..] {
            s.push(char::from(b));
        }
        WipedString::new(s)
    }

    /// The canonical 8 uppercase ASCII symbol bytes.
    pub const fn canonical_bytes(&self) -> &[u8; VERIFICATION_CODE_CHARS] {
        self.0.as_bytes()
    }
}

impl PartialEq for VerificationCode {
    fn eq(&self, other: &Self) -> bool {
        self.ct_eq(other)
    }
}

impl Eq for VerificationCode {}

impl fmt::Debug for VerificationCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VerificationCode(..)")
    }
}

/// Why user-typed verification input is malformed locally (never spends an
/// attempt and never echoes the user's input).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VerificationCodeError {
    WrongLength,
    LookAlike,
    NotInAlphabet,
}

impl fmt::Display for VerificationCodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongLength => "A verification code is eight characters, such as K7QF-2MXP",
            Self::LookAlike => "Verification codes never use 0, O, 1 or I",
            Self::NotInAlphabet => "That character does not appear in verification codes",
        })
    }
}

impl std::error::Error for VerificationCodeError {}

/// Both directional verification codes derived from `X XOR Y`:
/// - `d_to_l`: bytes `0..5` (shown on `D`, entered and checked on `L`)
/// - `l_to_d`: bytes `5..10` (shown on `L` only after `L` checks `d_to_l`,
///   entered and checked on `D` before releasing any Invite byte)
#[derive(Clone, Eq, PartialEq)]
pub struct DirectionalCodes {
    pub d_to_l: VerificationCode,
    pub l_to_d: VerificationCode,
}

impl fmt::Debug for DirectionalCodes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectionalCodes")
            .field("d_to_l", &self.d_to_l)
            .field("l_to_d", &self.l_to_d)
            .finish()
    }
}

/// Computes `X XOR Y` bytewise and derives the two independent 40-bit
/// directional verification codes (`bytes 0..5` for `D -> L`, `bytes 5..10`
/// for `L -> D`).
pub fn derive_directional_codes(x: &[u8; SHARE_LEN], y: &[u8; SHARE_LEN]) -> DirectionalCodes {
    let mut xored = WipedArray::new([0_u8; SHARE_LEN]);
    for i in 0..SHARE_LEN {
        xored.as_mut_bytes()[i] = x[i] ^ y[i];
    }
    let first: &[u8; 5] = xored.as_bytes()[..5]
        .try_into()
        .expect("first half is 5 bytes");
    let second: &[u8; 5] = xored.as_bytes()[5..]
        .try_into()
        .expect("second half is 5 bytes");
    DirectionalCodes {
        d_to_l: VerificationCode::from_five_bytes(first),
        l_to_d: VerificationCode::from_five_bytes(second),
    }
}

//! NIST P-256 uncompressed public key validation and strict DER ECDSA signature
//! structural validation.
//!
//! Kept dependency-free beyond `ring` so `shaman-identity` stays minimal on every
//! platform (including iOS) while rejecting off-curve, compressed, or unreduced
//! P-256 points at decode time and rejecting every non-strict DER ECDSA encoding.

use std::fmt;

/// Length of an uncompressed SEC1 P-256 public key point (`0x04 || X || Y`).
pub const P256_UNCOMPRESSED_POINT_LEN: usize = 65;

/// Length of a canonical DER `SubjectPublicKeyInfo` for an uncompressed P-256 public key.
pub const P256_SPKI_LEN: usize = 91;

/// Maximum length of a strict DER `ECDSA-Sig-Value` for P-256:
/// `SEQUENCE(2) + INTEGER r (2 + 33) + INTEGER s (2 + 33) = 72`.
pub const P256_ECDSA_MAX_DER_LEN: usize = 72;

/// Minimum length of a strict DER `ECDSA-Sig-Value` for P-256:
/// `SEQUENCE(2) + INTEGER r (2 + 1) + INTEGER s (2 + 1) = 8`.
pub const P256_ECDSA_MIN_DER_LEN: usize = 8;

/// Fixed 26-byte canonical DER prefix of a P-256 `SubjectPublicKeyInfo`
/// (`id-ecPublicKey` 1.2.840.10045.2.1 + `secp256r1` 1.2.840.10045.3.1.7 + BIT STRING header).
const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, // SEQUENCE (89 bytes)
    0x30, 0x13, // AlgorithmIdentifier SEQUENCE (19 bytes)
    0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, // OID id-ecPublicKey
    0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, // OID prime256v1 (P-256)
    0x03, 0x42, 0x00, // BIT STRING (66 bytes, 0 unused bits)
];

/// P-256 prime modulus `p = 2^256 - 2^224 + 2^192 + 2^96 - 1` (little-endian 64-bit limbs).
const P256_P: [u64; 4] = [
    0xffff_ffff_ffff_ffff,
    0x0000_0000_ffff_ffff,
    0x0000_0000_0000_0000,
    0xffff_ffff_0000_0001,
];

/// P-256 curve constant `b` in `y^2 = x^3 - 3x + b (mod p)` (little-endian 64-bit limbs).
const P256_B: [u64; 4] = [
    0x3bce_3c3e_27d2_604b,
    0x651d_06b0_cc53_b0f6,
    0xb3eb_bd55_7698_86bc,
    0x5ac6_35d8_aa3a_93e7,
];

/// P-256 curve group order `n` (little-endian 64-bit limbs).
const P256_N: [u64; 4] = [
    0xf3b9_cac2_fc63_2551,
    0xbce6_faad_a717_9e84,
    0xffff_ffff_ffff_ffff,
    0xffff_ffff_0000_0000,
];

/// P-256 curve constant `3` (little-endian 64-bit limbs).
const THREE: [u64; 4] = [3, 0, 0, 0];

/// Why a candidate P-256 public key was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum P256PointError {
    /// The input did not have the expected byte length.
    InvalidLength,
    /// The SPKI DER wrapper did not match canonical P-256 `SubjectPublicKeyInfo`.
    NonCanonicalSpki,
    /// The SEC1 point encoding was not uncompressed (`0x04 || X || Y`).
    NotUncompressed,
    /// At least one coordinate was not in the canonical range `[0, p)`.
    CoordinateOutOfRange,
    /// The point `(X, Y)` does not satisfy `y^2 = x^3 - 3x + b (mod p)`.
    NotOnCurve,
}

impl fmt::Display for P256PointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength => f.write_str("P-256 public key has invalid length"),
            Self::NonCanonicalSpki => {
                f.write_str("P-256 SubjectPublicKeyInfo is not canonical DER")
            }
            Self::NotUncompressed => {
                f.write_str("P-256 public key is not an uncompressed SEC1 point")
            }
            Self::CoordinateOutOfRange => f.write_str("P-256 point coordinate is out of range"),
            Self::NotOnCurve => f.write_str("P-256 point is not on the secp256r1 curve"),
        }
    }
}

impl std::error::Error for P256PointError {}

/// A validated uncompressed NIST P-256 public key point (`0x04 || X || Y`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct P256PublicKey([u8; P256_UNCOMPRESSED_POINT_LEN]);

impl P256PublicKey {
    /// Validates a 65-byte uncompressed SEC1 P-256 point (`0x04 || X || Y`).
    pub fn from_uncompressed(bytes: &[u8]) -> Result<Self, P256PointError> {
        let point: [u8; P256_UNCOMPRESSED_POINT_LEN] = bytes
            .try_into()
            .map_err(|_| P256PointError::InvalidLength)?;
        if point[0] != 0x04 {
            return Err(P256PointError::NotUncompressed);
        }

        let x = be_bytes_to_limbs(&point[1..33]);
        let y = be_bytes_to_limbs(&point[33..65]);
        if !lt(&x, &P256_P) || !lt(&y, &P256_P) {
            return Err(P256PointError::CoordinateOutOfRange);
        }

        // Check y^2 == x^3 - 3x + b (mod p).
        let y2 = mul_mod(&y, &y, &P256_P);
        let x2 = mul_mod(&x, &x, &P256_P);
        let x3 = mul_mod(&x2, &x, &P256_P);
        let three_x = mul_mod(&THREE, &x, &P256_P);
        let rhs = add_mod(&sub_mod(&x3, &three_x, &P256_P), &P256_B, &P256_P);
        if y2 != rhs {
            return Err(P256PointError::NotOnCurve);
        }

        Ok(Self(point))
    }

    /// Validates a canonical DER P-256 `SubjectPublicKeyInfo` and extracts its uncompressed point.
    pub fn from_spki_der(spki: &[u8]) -> Result<Self, P256PointError> {
        if spki.len() != P256_SPKI_LEN {
            return Err(P256PointError::NonCanonicalSpki);
        }
        if spki[..P256_SPKI_PREFIX.len()] != P256_SPKI_PREFIX {
            return Err(P256PointError::NonCanonicalSpki);
        }
        Self::from_uncompressed(&spki[P256_SPKI_PREFIX.len()..])
    }

    /// The validated 65-byte uncompressed SEC1 point (`0x04 || X || Y`).
    pub const fn as_uncompressed(&self) -> &[u8; P256_UNCOMPRESSED_POINT_LEN] {
        &self.0
    }

    /// Encodes the point as a canonical 91-byte DER P-256 `SubjectPublicKeyInfo`.
    pub fn to_spki_der(&self) -> [u8; P256_SPKI_LEN] {
        let mut out = [0u8; P256_SPKI_LEN];
        out[..P256_SPKI_PREFIX.len()].copy_from_slice(&P256_SPKI_PREFIX);
        out[P256_SPKI_PREFIX.len()..].copy_from_slice(&self.0);
        out
    }
}

/// Validates that `sig` is a strict DER `ECDSA-Sig-Value` for NIST P-256:
/// - short-form definite lengths only (max content 70 bytes < 128),
/// - zero trailing bytes,
/// - exactly two minimally encoded positive `INTEGER`s `r` and `s` with `1 <= r < n` and `1 <= s < n`.
pub(crate) fn validate_strict_der_ecdsa_p256_signature(sig: &[u8]) -> bool {
    if sig.len() < P256_ECDSA_MIN_DER_LEN || sig.len() > P256_ECDSA_MAX_DER_LEN {
        return false;
    }
    if sig[0] != 0x30 {
        return false;
    }
    let seq_len = sig[1];
    // Max valid SEQUENCE content is 70 bytes, so canonical DER MUST use short-form length.
    if seq_len >= 0x80 || usize::from(seq_len) + 2 != sig.len() {
        return false;
    }
    let rest = &sig[2..];
    let Some(rest) = parse_strict_p256_scalar_integer(rest) else {
        return false;
    };
    let Some(rest) = parse_strict_p256_scalar_integer(rest) else {
        return false;
    };
    rest.is_empty()
}

fn parse_strict_p256_scalar_integer(input: &[u8]) -> Option<&[u8]> {
    if input.len() < 3 || input[0] != 0x02 {
        return None;
    }
    let len = input[1];
    if len == 0 || len > 33 {
        return None;
    }
    let len = usize::from(len);
    if input.len() < 2 + len {
        return None;
    }
    let val = &input[2..2 + len];
    // Must be positive (MSB of first content octet must be 0).
    if (val[0] & 0x80) != 0 {
        return None;
    }
    // Minimal DER encoding: a leading 0x00 is permitted if and only if the next byte has MSB set.
    let mag = if val[0] == 0x00 {
        if val.len() == 1 || (val[1] & 0x80) == 0 {
            return None;
        }
        &val[1..]
    } else {
        val
    };
    if mag.is_empty() || mag.len() > 32 {
        return None;
    }
    let mut padded = [0u8; 32];
    padded[32 - mag.len()..].copy_from_slice(mag);
    let scalar = be_bytes_to_limbs(&padded);
    if scalar == [0, 0, 0, 0] || !lt(&scalar, &P256_N) {
        return None;
    }
    Some(&input[2 + len..])
}

fn be_bytes_to_limbs(bytes: &[u8]) -> [u64; 4] {
    debug_assert_eq!(bytes.len(), 32);
    [
        u64::from_be_bytes(bytes[24..32].try_into().expect("8 bytes")),
        u64::from_be_bytes(bytes[16..24].try_into().expect("8 bytes")),
        u64::from_be_bytes(bytes[8..16].try_into().expect("8 bytes")),
        u64::from_be_bytes(bytes[0..8].try_into().expect("8 bytes")),
    ]
}

#[cfg(any(test, feature = "test-support"))]
fn limbs_to_be_bytes(limbs: &[u64; 4]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&limbs[3].to_be_bytes());
    out[8..16].copy_from_slice(&limbs[2].to_be_bytes());
    out[16..24].copy_from_slice(&limbs[1].to_be_bytes());
    out[24..32].copy_from_slice(&limbs[0].to_be_bytes());
    out
}

fn lt(a: &[u64; 4], b: &[u64; 4]) -> bool {
    for i in (0..4).rev() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

fn add_raw(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
    let mut out = [0u64; 4];
    let mut carry = 0u128;
    for i in 0..4 {
        let sum = u128::from(a[i]) + u128::from(b[i]) + carry;
        out[i] = sum as u64;
        carry = sum >> 64;
    }
    (out, carry != 0)
}

fn sub_raw(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
    let mut out = [0u64; 4];
    let mut borrow = 0u64;
    for i in 0..4 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        out[i] = d2;
        borrow = u64::from(b1 || b2);
    }
    (out, borrow != 0)
}

fn add_mod(a: &[u64; 4], b: &[u64; 4], modulus: &[u64; 4]) -> [u64; 4] {
    let (sum, carry) = add_raw(a, b);
    if carry || !lt(&sum, modulus) {
        sub_raw(&sum, modulus).0
    } else {
        sum
    }
}

fn sub_mod(a: &[u64; 4], b: &[u64; 4], modulus: &[u64; 4]) -> [u64; 4] {
    let (diff, borrow) = sub_raw(a, b);
    if borrow {
        add_raw(&diff, modulus).0
    } else {
        diff
    }
}

fn mul_mod(a: &[u64; 4], b: &[u64; 4], modulus: &[u64; 4]) -> [u64; 4] {
    let mut acc = [0u64; 4];
    for limb_idx in (0..4).rev() {
        let limb = b[limb_idx];
        for bit_idx in (0..64).rev() {
            acc = add_mod(&acc, &acc, modulus);
            if ((limb >> bit_idx) & 1) != 0 {
                acc = add_mod(&acc, a, modulus);
            }
        }
    }
    acc
}

/// Test-only helper: computes the uncompressed P-256 public key `d * G` for a
/// deterministic non-zero scalar `d` (`1 <= d < n`), used to construct
/// deterministic `ring::signature::EcdsaKeyPair` test fixtures without adding
/// elliptic-curve crates to normal dependencies.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn derive_deterministic_p256_keypair(seed: [u8; 32]) -> ([u8; 32], P256PublicKey) {
    // Map seed into [1, n - 1] deterministically.
    let mut candidate = blake3::derive_key("Shaman test P-256 scalar v1", &seed);
    let scalar_limbs = loop {
        let limbs = be_bytes_to_limbs(&candidate);
        if limbs != [0, 0, 0, 0] && lt(&limbs, &P256_N) {
            break limbs;
        }
        candidate = *blake3::hash(&candidate).as_bytes();
    };
    let public_key = scalar_mul_base(&scalar_limbs);
    (limbs_to_be_bytes(&scalar_limbs), public_key)
}

#[cfg(any(test, feature = "test-support"))]
const P256_GX: [u64; 4] = [
    0xf4a1_3945_d898_c296,
    0x7703_7d81_2deb_33a0,
    0xf8bc_e6e5_63a4_40f2,
    0x6b17_d1f2_e12c_4247,
];

#[cfg(any(test, feature = "test-support"))]
const P256_GY: [u64; 4] = [
    0xcbb6_4068_37bf_51f5,
    0x2bce_3357_6b31_5ece,
    0x8ee7_eb4a_7c0f_9e16,
    0x4fe3_42e2_fe1a_7f9b,
];

#[cfg(any(test, feature = "test-support"))]
fn pow_mod(base: &[u64; 4], exp: &[u64; 4], modulus: &[u64; 4]) -> [u64; 4] {
    let mut acc = [1, 0, 0, 0];
    for limb_idx in (0..4).rev() {
        let limb = exp[limb_idx];
        for bit_idx in (0..64).rev() {
            acc = mul_mod(&acc, &acc, modulus);
            if ((limb >> bit_idx) & 1) != 0 {
                acc = mul_mod(&acc, base, modulus);
            }
        }
    }
    acc
}

#[cfg(any(test, feature = "test-support"))]
fn inv_mod_p(a: &[u64; 4]) -> [u64; 4] {
    // Fermat's little theorem: a^(p - 2) mod p.
    const P_MINUS_2: [u64; 4] = [
        0xffff_ffff_ffff_fffd,
        0x0000_0000_ffff_ffff,
        0x0000_0000_0000_0000,
        0xffff_ffff_0000_0001,
    ];
    pow_mod(a, &P_MINUS_2, &P256_P)
}

#[cfg(any(test, feature = "test-support"))]
const ONE: [u64; 4] = [1, 0, 0, 0];

#[cfg(any(test, feature = "test-support"))]
const ZERO: [u64; 4] = [0, 0, 0, 0];

#[cfg(any(test, feature = "test-support"))]
fn jacobian_double(p: ([u64; 4], [u64; 4], [u64; 4])) -> ([u64; 4], [u64; 4], [u64; 4]) {
    let (x, y, z) = p;
    if z == ZERO || y == ZERO {
        return (ZERO, ZERO, ZERO);
    }
    let z2 = mul_mod(&z, &z, &P256_P);
    let m = mul_mod(
        &THREE,
        &mul_mod(
            &sub_mod(&x, &z2, &P256_P),
            &add_mod(&x, &z2, &P256_P),
            &P256_P,
        ),
        &P256_P,
    );
    let y2 = mul_mod(&y, &y, &P256_P);
    let xy2 = mul_mod(&x, &y2, &P256_P);
    let s = add_mod(
        &add_mod(&xy2, &xy2, &P256_P),
        &add_mod(&xy2, &xy2, &P256_P),
        &P256_P,
    );
    let x3 = sub_mod(
        &mul_mod(&m, &m, &P256_P),
        &add_mod(&s, &s, &P256_P),
        &P256_P,
    );
    let y4 = mul_mod(&y2, &y2, &P256_P);
    let y4_2 = add_mod(&y4, &y4, &P256_P);
    let y4_4 = add_mod(&y4_2, &y4_2, &P256_P);
    let y4_8 = add_mod(&y4_4, &y4_4, &P256_P);
    let y3 = sub_mod(
        &mul_mod(&m, &sub_mod(&s, &x3, &P256_P), &P256_P),
        &y4_8,
        &P256_P,
    );
    let yz = mul_mod(&y, &z, &P256_P);
    let z3 = add_mod(&yz, &yz, &P256_P);
    (x3, y3, z3)
}

#[cfg(any(test, feature = "test-support"))]
fn jacobian_add_affine(
    p: ([u64; 4], [u64; 4], [u64; 4]),
    q: ([u64; 4], [u64; 4]),
) -> ([u64; 4], [u64; 4], [u64; 4]) {
    let (x1, y1, z1) = p;
    if z1 == ZERO {
        return (q.0, q.1, ONE);
    }
    let z1_2 = mul_mod(&z1, &z1, &P256_P);
    let z1_3 = mul_mod(&z1_2, &z1, &P256_P);
    let u2 = mul_mod(&q.0, &z1_2, &P256_P);
    let s2 = mul_mod(&q.1, &z1_3, &P256_P);
    let h = sub_mod(&u2, &x1, &P256_P);
    let r = sub_mod(&s2, &y1, &P256_P);
    if h == ZERO {
        return if r == ZERO {
            jacobian_double(p)
        } else {
            (ZERO, ZERO, ZERO)
        };
    }
    let h2 = mul_mod(&h, &h, &P256_P);
    let h3 = mul_mod(&h2, &h, &P256_P);
    let u1h2 = mul_mod(&x1, &h2, &P256_P);
    let x3 = sub_mod(
        &sub_mod(&mul_mod(&r, &r, &P256_P), &h3, &P256_P),
        &add_mod(&u1h2, &u1h2, &P256_P),
        &P256_P,
    );
    let y3 = sub_mod(
        &mul_mod(&r, &sub_mod(&u1h2, &x3, &P256_P), &P256_P),
        &mul_mod(&y1, &h3, &P256_P),
        &P256_P,
    );
    let z3 = mul_mod(&z1, &h, &P256_P);
    (x3, y3, z3)
}

#[cfg(any(test, feature = "test-support"))]
fn scalar_mul_base(scalar: &[u64; 4]) -> P256PublicKey {
    let mut acc = (ZERO, ZERO, ZERO);
    for limb_idx in (0..4).rev() {
        let limb = scalar[limb_idx];
        for bit_idx in (0..64).rev() {
            acc = jacobian_double(acc);
            if ((limb >> bit_idx) & 1) != 0 {
                acc = jacobian_add_affine(acc, (P256_GX, P256_GY));
            }
        }
    }
    assert_ne!(
        acc.2, ZERO,
        "non-zero scalar in [1, n - 1] never yields infinity"
    );
    let z_inv = inv_mod_p(&acc.2);
    let z_inv2 = mul_mod(&z_inv, &z_inv, &P256_P);
    let z_inv3 = mul_mod(&z_inv2, &z_inv, &P256_P);
    let x = mul_mod(&acc.0, &z_inv2, &P256_P);
    let y = mul_mod(&acc.1, &z_inv3, &P256_P);
    let mut point = [0u8; P256_UNCOMPRESSED_POINT_LEN];
    point[0] = 0x04;
    point[1..33].copy_from_slice(&limbs_to_be_bytes(&x));
    point[33..65].copy_from_slice(&limbs_to_be_bytes(&y));
    P256PublicKey::from_uncompressed(&point).expect("derived point is on P-256")
}

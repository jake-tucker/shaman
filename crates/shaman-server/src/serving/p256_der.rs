//! The DER a P-256 key and its signatures take, from the raw coordinates
//! and scalars a TPM answers with (ADR-0097): Windows CNG gives a public
//! key as `X || Y` and a signature as `r || s`, and so does a TPM 2.0 over
//! `/dev/tpmrm0`, while a Pairing pins a DER SubjectPublicKeyInfo and TLS,
//! X.509 and a Relay read an ASN.1 DER `ECDSA-Sig-Value`.

use anyhow::{Result, bail};

/// The RFC 5480 SubjectPublicKeyInfo of every uncompressed P-256 key, up to
/// its point's coordinates: `id-ecPublicKey` on `secp256r1`, and the tag of
/// an uncompressed point.
const P256_SPKI_HEADER: [u8; 27] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04,
];

/// The DER SubjectPublicKeyInfo of the P-256 public key whose point is
/// (`x`, `y`).
pub(crate) fn p256_spki_from_xy(x: &[u8; 32], y: &[u8; 32]) -> [u8; 91] {
    let mut spki = [0; 91];
    spki[..27].copy_from_slice(&P256_SPKI_HEADER);
    spki[27..59].copy_from_slice(x);
    spki[59..].copy_from_slice(y);
    spki
}

/// The ASN.1 DER `ECDSA-Sig-Value` of the P-256 signature (`r`, `s`), each
/// a big-endian scalar: a `SEQUENCE` of two minimal `INTEGER`s. A scalar of
/// zero is no signature, and is refused.
pub(crate) fn ecdsa_der_from_rs(r: &[u8; 32], s: &[u8; 32]) -> Result<Vec<u8>> {
    if r.iter().all(|byte| *byte == 0) || s.iter().all(|byte| *byte == 0) {
        bail!("the signature has a scalar of zero");
    }
    let (r, s) = (der_integer(r), der_integer(s));
    let mut der = Vec::with_capacity(2 + r.len() + s.len());
    der.push(0x30);
    der.push(u8::try_from(r.len() + s.len()).expect("two P-256 scalars fit a short length"));
    der.extend_from_slice(&r);
    der.extend_from_slice(&s);
    Ok(der)
}

/// The minimal DER `INTEGER` of the unsigned big-endian `scalar`, which is
/// not zero: its leading zero bytes dropped, and one put back where its
/// high bit would otherwise read as a sign.
fn der_integer(scalar: &[u8; 32]) -> Vec<u8> {
    let first = scalar
        .iter()
        .position(|byte| *byte != 0)
        .expect("the scalar is not zero");
    let digits = &scalar[first..];
    let padded = digits[0] & 0x80 != 0;
    let length = digits.len() + usize::from(padded);
    let mut integer = Vec::with_capacity(2 + length);
    integer.push(0x02);
    integer.push(u8::try_from(length).expect("a P-256 scalar fits a short length"));
    if padded {
        integer.push(0x00);
    }
    integer.extend_from_slice(digits);
    integer
}

#[cfg(test)]
mod tests {
    use rcgen::{KeyPair, PublicKeyData};
    use ring::{
        rand::SystemRandom,
        signature::{
            ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _,
            UnparsedPublicKey,
        },
    };

    use super::*;

    /// The SubjectPublicKeyInfo made from a key's coordinates is the one
    /// rcgen gives for that key, byte for byte.
    #[test]
    fn the_spki_of_a_point_is_the_one_rcgen_gives_its_key() {
        for _ in 0..8 {
            let key = KeyPair::generate().unwrap();
            let expected = key.subject_public_key_info();
            assert_eq!(expected.len(), 91);
            let point = &expected[27..];
            let (x, y) = (
                point[..32].try_into().unwrap(),
                point[32..].try_into().unwrap(),
            );
            assert_eq!(p256_spki_from_xy(x, y).as_slice(), expected.as_slice());
        }
    }

    /// The DER of a scalar with its high bit set is padded with a zero
    /// byte, so it does not read as negative; one with leading zero bytes
    /// loses them; and the signature is 70 to 72 bytes long.
    #[test]
    fn scalars_are_padded_where_high_and_stripped_where_led_by_zeros() {
        let mut high = [0x11; 32];
        high[0] = 0x80;
        let low = [0x7f; 32];
        let mut led = [0x22; 32];
        led[..3].copy_from_slice(&[0, 0, 0]);
        let mut led_high = [0x33; 32];
        led_high[..2].copy_from_slice(&[0x00, 0xff]);

        let both_high = ecdsa_der_from_rs(&high, &high).unwrap();
        assert_eq!(both_high.len(), 72);
        assert_eq!(&both_high[..5], &[0x30, 70, 0x02, 33, 0x00]);
        assert_eq!(&both_high[5..37], &high);

        let both_low = ecdsa_der_from_rs(&low, &low).unwrap();
        assert_eq!(both_low.len(), 70);
        assert_eq!(&both_low[..4], &[0x30, 68, 0x02, 32]);

        let stripped = ecdsa_der_from_rs(&led, &low).unwrap();
        assert_eq!(&stripped[..4], &[0x30, 65, 0x02, 29]);
        assert_eq!(&stripped[4..33], &led[3..]);

        // A leading zero byte goes, and the high bit then showing puts one
        // back.
        let repadded = ecdsa_der_from_rs(&led_high, &low).unwrap();
        assert_eq!(&repadded[..5], &[0x30, 68, 0x02, 32, 0x00]);
        assert_eq!(&repadded[5..36], &led_high[1..]);
    }

    /// A scalar of zero is no signature, and is refused, whichever one it
    /// is.
    #[test]
    fn a_scalar_of_zero_is_refused() {
        let one = {
            let mut one = [0; 32];
            one[31] = 1;
            one
        };
        assert!(ecdsa_der_from_rs(&[0; 32], &one).is_err());
        assert!(ecdsa_der_from_rs(&one, &[0; 32]).is_err());
        assert_eq!(
            ecdsa_der_from_rs(&one, &one).unwrap(),
            [0x30, 6, 0x02, 1, 1, 0x02, 1, 1]
        );
    }

    /// A raw `r || s` signature from ring, made DER, verifies under ring's
    /// own reading of DER signatures against the key's SubjectPublicKeyInfo
    /// point, as made from its coordinates.
    #[test]
    fn raw_signatures_made_der_verify_under_ring() {
        let random = SystemRandom::new();
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &random)
                .unwrap();
        let point = key.public_key().as_ref();
        let spki = p256_spki_from_xy(
            point[1..33].try_into().unwrap(),
            point[33..].try_into().unwrap(),
        );
        assert_eq!(&spki[26..], point);

        for message in 0..64_u8 {
            let message = [message; 40];
            let raw = key.sign(&random, &message).unwrap();
            let raw = raw.as_ref();
            let der =
                ecdsa_der_from_rs(raw[..32].try_into().unwrap(), raw[32..].try_into().unwrap())
                    .unwrap();
            assert!((8..=72).contains(&der.len()));
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &spki[26..])
                .verify(&message, &der)
                .unwrap();
        }
    }
}

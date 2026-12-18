//! Staged `unstable-2` Relay protocol with canonical post-quantum identities,
//! exact transcript proofs, and full 32-byte BLAKE3-256 fingerprint routing
//! (ADR-0115, ADR-0117, Spec #1130).
//!
//! Kept behind `shaman_relay_protocol::v2` until the coordinated cutover
//! (#1146), while the crate root continues to serve pre-cutover `unstable-1`
//! paths unchanged.
//!
//! # Wire and Proof Rules
//!
//! - Exact negotiated version `unstable-2` only (`SPOKEN = &[Version::Unstable(2)]`).
//! - `Hello` carries the full canonical tagged identity
//!   (`0x01 || strategy || canonical DER SubjectPublicKeyInfo`) under the JSON
//!   field `"key"` so an `unstable-1` Server and an `unstable-2` Relay (or vice
//!   versa) still parse each other's `Hello` and emit an explicit
//!   [`Refusal::VersionNotSupported`] naming the side behind.
//! - The opening [`SERVER_FINGERPRINT_HEADER`] carries the 64 lowercase hex
//!   digits of the full BLAKE3-256 identity pin (`"Shaman identity fingerprint v1"`).
//!   It routes only and must match the recomputed fingerprint of the validated
//!   `Hello` identity before any challenge is issued.
//! - Exact signed transcript:
//!   `b"shaman-relay identity proof\0"` followed by
//!   `F("unstable-2", canonical_relay_address_utf8, nonce, canonical_identity)`
//!   where `F` concatenates each field preceded by its big-endian `u32` byte
//!   length. Version, canonical relay address, and 32-byte nonce length are
//!   validated before signing and before verifying.
//! - Listings ([`ListedLogin`]) and joins (`ServerMessage::Join`) carry full
//!   32-byte pins (64 lowercase hex digits on the JSON wire) rather than raw
//!   public keys, keeping all 64 default logins comfortably within the 64 KiB
//!   message limit even when every login is ML-DSA-87. Listings supply no
//!   trusted details (no strategy or algorithm claim).

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
pub use shaman_identity::{
    CanonicalIdentity, DecodeError, Fingerprint, IdentityAlgorithm, IdentityKind, IdentitySigner,
    IdentityStrategy, MAX_CANONICAL_IDENTITY_LEN, ML_DSA_87_SIGNATURE_LEN, PendingSignature,
    SignCancelToken, SignContext, SignError, SignMeasurement, SignMetricsSnapshot, SignOrigin,
    SignOutcome, VerifyError, current_sign_context, with_sign_context,
};

use crate::recognized_versions;
pub use crate::{
    Account, Bytes, Cap, ENDPOINT_PATH, MAX_LISTED_HOSTNAME_CHARS, MAX_MESSAGE_LEN, NONCE_LEN,
    Refusal, RelayAddressError, SERVER_FINGERPRINT_HEADER, Side, Version, agree, canonical_address,
    on_loopback, parse_address,
};

/// The exact Relay protocol version staged by this module.
pub const VERSION: Version = Version::Unstable(2);

/// The versions spoken by `unstable-2` endpoints: exact match only, with no
/// fallback to `unstable-1`.
pub const SPOKEN: &[Version] = &[VERSION];

/// Exact domain-separation prefix for `unstable-2` Relay identity proofs:
/// literal ASCII `"shaman-relay identity proof"` followed by a single NUL byte.
pub const PROOF_CONTEXT: &[u8] = b"shaman-relay identity proof\0";

/// Maximum decoded byte length of a canonical identity in `Hello` (ML-DSA-87).
pub const MAX_IDENTITY_LEN: usize = MAX_CANONICAL_IDENTITY_LEN;

/// Maximum decoded byte length of a signature in `Proof` (ML-DSA-87).
pub const MAX_SIGNATURE_LEN: usize = ML_DSA_87_SIGNATURE_LEN;

/// Why an `unstable-2` Relay proof transcript could not be constructed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptError {
    /// The negotiated protocol version is not exact `unstable-2`.
    UnsupportedVersion(Version),
    /// The Relay address is not in exact canonical form.
    NonCanonicalRelayAddress,
    /// The challenge nonce was not exactly 32 bytes.
    InvalidNonceLength { expected: usize, actual: usize },
}

impl fmt::Display for TranscriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported relay protocol version `{version}`")
            }
            Self::NonCanonicalRelayAddress => f.write_str("relay address is not in canonical form"),
            Self::InvalidNonceLength { expected, actual } => write!(
                f,
                "invalid challenge nonce length: expected {expected} bytes, got {actual}"
            ),
        }
    }
}

impl std::error::Error for TranscriptError {}

/// Why signing an `unstable-2` Relay proof failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SignProofError {
    /// Pre-signing validation of version, canonical address, or nonce length failed.
    InvalidTranscript(TranscriptError),
    /// The local identity signer failed to sign the transcript.
    Sign(SignError),
}

impl fmt::Display for SignProofError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTranscript(err) => err.fmt(f),
            Self::Sign(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for SignProofError {}

/// Why verifying an `unstable-2` Relay proof failed.
///
/// Separates unsupported identities (unknown format, strategy, algorithm, or
/// combination — including legacy standalone P-256/P-384/Ed25519), structurally
/// damaged identities, invalid transcript inputs, and failed cryptographic proofs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProofError {
    /// The identity uses an unsupported format, strategy, algorithm, or combination.
    UnsupportedIdentity(DecodeError),
    /// The identity bytes are structurally damaged, truncated, oversized, or non-canonical.
    DamagedIdentity(DecodeError),
    /// Transcript inputs (version, canonical address, or nonce length) were invalid.
    InvalidTranscript(TranscriptError),
    /// Signature length, encoding, or cryptographic verification failed.
    WrongProof(VerifyError),
}

impl fmt::Display for ProofError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedIdentity(err) => write!(f, "unsupported identity: {err}"),
            Self::DamagedIdentity(err) => write!(f, "damaged identity: {err}"),
            Self::InvalidTranscript(err) => write!(f, "invalid proof transcript: {err}"),
            Self::WrongProof(err) => write!(f, "invalid identity proof: {err}"),
        }
    }
}

impl std::error::Error for ProofError {}

/// Decodes and validates canonical identity bytes (`0x01 || strategy || DER SPKI`),
/// enforcing decoded byte bounds and rejecting standalone P-256, P-384, Ed25519,
/// trailing bytes, and non-canonical encodings.
pub fn decode_identity(bytes: &[u8]) -> Result<CanonicalIdentity, DecodeError> {
    if bytes.len() > MAX_IDENTITY_LEN {
        return Err(DecodeError::Damaged(
            shaman_identity::DamageReason::TrailingBytes,
        ));
    }
    CanonicalIdentity::from_bytes(bytes)
}

/// Whether `bytes` is a valid canonical post-quantum identity accepted on `unstable-2`.
pub fn supports_identity(bytes: &[u8]) -> bool {
    decode_identity(bytes).is_ok()
}

/// The full 32-byte BLAKE3-256 fingerprint of `identity`.
pub fn fingerprint(identity: &CanonicalIdentity) -> Fingerprint {
    identity.fingerprint()
}

/// The 64 lowercase hexadecimal characters of `identity`'s full 32-byte fingerprint.
pub fn fingerprint_hex(identity: &CanonicalIdentity) -> String {
    identity.fingerprint().to_hex()
}

/// Checks that `signature` falls within the decoded byte bounds required by
/// `identity`'s single implied signature scheme.
pub fn check_signature_bounds(
    identity: &CanonicalIdentity,
    signature: &[u8],
) -> Result<(), VerifyError> {
    let (expected_min, expected_max) = identity.algorithm().signature_len_bounds();
    if signature.len() < expected_min || signature.len() > expected_max {
        return Err(VerifyError::InvalidSignatureLength {
            expected_min,
            expected_max,
            actual: signature.len(),
        });
    }
    Ok(())
}

/// Builds the exact `unstable-2` signed transcript:
/// `b"shaman-relay identity proof\0"` followed by
/// `F("unstable-2", canonical_relay_address_utf8, nonce, canonical_identity)`
/// where `F` prefixes each field with its big-endian `u32` byte length.
///
/// Validates exact `unstable-2` version, canonical relay address, and exact
/// 32-byte nonce length before returning.
pub fn proof_message(
    version: Version,
    relay: &str,
    nonce: &[u8],
    identity: &CanonicalIdentity,
) -> Result<Vec<u8>, TranscriptError> {
    if version != VERSION {
        return Err(TranscriptError::UnsupportedVersion(version));
    }
    transcript(version, relay, nonce, identity)
}

// Both protocols pin their own exact version before framing the fields.
pub(super) fn transcript(
    version: Version,
    relay: &str,
    nonce: &[u8],
    identity: &CanonicalIdentity,
) -> Result<Vec<u8>, TranscriptError> {
    if canonical_address(relay).as_deref() != Some(relay) {
        return Err(TranscriptError::NonCanonicalRelayAddress);
    }
    if nonce.len() != NONCE_LEN {
        return Err(TranscriptError::InvalidNonceLength {
            expected: NONCE_LEN,
            actual: nonce.len(),
        });
    }
    let version_str = version.to_string();
    let identity_bytes = identity.as_bytes();
    let mut message = Vec::with_capacity(
        PROOF_CONTEXT.len()
            + 4 * 4
            + version_str.len()
            + relay.len()
            + nonce.len()
            + identity_bytes.len(),
    );
    message.extend_from_slice(PROOF_CONTEXT);
    for part in [
        version_str.as_bytes(),
        relay.as_bytes(),
        nonce,
        identity_bytes,
    ] {
        let length = u32::try_from(part.len()).expect("relay proof fields fit in u32");
        message.extend_from_slice(&length.to_be_bytes());
        message.extend_from_slice(part);
    }
    Ok(message)
}

/// Validates version, canonical relay address, and 32-byte nonce length before
/// signing the exact `unstable-2` transcript with `signer`, inheriting any
/// thread-local [`SignContext`] or defaulting to [`SignOrigin::Local`].
pub fn sign_proof(
    signer: &IdentitySigner,
    version: Version,
    relay: &str,
    nonce: &[u8],
) -> Result<Vec<u8>, SignProofError> {
    let context = current_sign_context().unwrap_or_else(SignContext::local);
    sign_proof_with_context(signer, version, relay, nonce, &context)
}

/// Validates version, canonical relay address, and 32-byte nonce length before
/// signing the exact `unstable-2` transcript synchronously under `context`.
pub fn sign_proof_with_context(
    signer: &IdentitySigner,
    version: Version,
    relay: &str,
    nonce: &[u8],
    context: &SignContext,
) -> Result<Vec<u8>, SignProofError> {
    let message = proof_message(version, relay, nonce, signer.identity())
        .map_err(SignProofError::InvalidTranscript)?;
    signer
        .sign_with_context(&message, context)
        .map_err(SignProofError::Sign)
}

/// Validates version, canonical relay address, and 32-byte nonce length before
/// submitting the exact `unstable-2` transcript to `signer` under `context`,
/// returning a runtime-independent [`PendingSignature`] future.
pub fn submit_proof_with_context(
    signer: &IdentitySigner,
    version: Version,
    relay: &str,
    nonce: &[u8],
    context: &SignContext,
) -> Result<PendingSignature, SignProofError> {
    let message = proof_message(version, relay, nonce, signer.identity())
        .map_err(SignProofError::InvalidTranscript)?;
    signer
        .submit_with_context(message, context)
        .map_err(SignProofError::Sign)
}

/// Verifies `signature` against a validated `Hello` [`CanonicalIdentity`] over
/// the exact `unstable-2` transcript using the single scheme implied by
/// `identity`.
pub fn verify_proof_for_identity(
    version: Version,
    relay: &str,
    identity: &CanonicalIdentity,
    nonce: &[u8],
    signature: &[u8],
) -> Result<(), ProofError> {
    let message =
        proof_message(version, relay, nonce, identity).map_err(ProofError::InvalidTranscript)?;
    check_signature_bounds(identity, signature).map_err(ProofError::WrongProof)?;
    identity
        .verify(&message, signature)
        .map_err(ProofError::WrongProof)
}

/// Decodes `identity_bytes` and verifies `signature` over the exact `unstable-2`
/// transcript, returning the validated [`CanonicalIdentity`].
pub fn verify_proof(
    version: Version,
    relay: &str,
    identity_bytes: &[u8],
    nonce: &[u8],
    signature: &[u8],
) -> Result<CanonicalIdentity, ProofError> {
    let identity = decode_identity(identity_bytes).map_err(|err| {
        if err.is_unsupported() {
            ProofError::UnsupportedIdentity(err)
        } else {
            ProofError::DamagedIdentity(err)
        }
    })?;
    verify_proof_for_identity(version, relay, &identity, nonce, signature)?;
    Ok(identity)
}

/// Serde encoding for a full 32-byte [`Fingerprint`] as 64 lowercase hex digits.
pub mod fingerprint_hex {
    use super::*;

    pub fn serialize<S: Serializer>(
        fingerprint: &Fingerprint,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&fingerprint.to_hex())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Fingerprint, D::Error> {
        let text = String::deserialize(deserializer)?;
        Fingerprint::from_hex(&text).map_err(D::Error::custom)
    }
}

/// Serde encoding for an optional full 32-byte [`Fingerprint`] as 64 lowercase hex digits.
pub mod fingerprint_hex_opt {
    use super::*;

    pub fn serialize<S: Serializer>(
        fingerprint: &Option<Fingerprint>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match fingerprint {
            Some(fp) => serializer.serialize_some(&fp.to_hex()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Fingerprint>, D::Error> {
        let text = Option::<String>::deserialize(deserializer)?;
        text.map(|hex| Fingerprint::from_hex(&hex).map_err(D::Error::custom))
            .transpose()
    }
}

/// What a Server says to a Relay on `unstable-2`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// The first message: offered protocol versions and the canonical tagged
    /// identity (`0x01 || strategy || DER SPKI`). Serialized under `"key"` so
    /// `unstable-1` and `unstable-2` endpoints both parse `Hello` and emit an
    /// explicit [`Refusal::VersionNotSupported`] naming the side behind.
    Hello {
        #[serde(deserialize_with = "recognized_versions")]
        versions: Vec<Version>,
        #[serde(rename = "key")]
        identity: Bytes,
    },
    /// The answer to [`RelayMessage::Challenge`]: a signature over
    /// [`proof_message`] made with the single scheme implied by the `Hello`
    /// identity.
    Proof { signature: Bytes },
    /// Begins a login for this Server's proven identity, labelling the Login
    /// with `hostname`.
    BeginLogin { hostname: String },
    /// Asks the Relay to forget this Server's Login.
    Forget,
    /// Waits on this connection to be reached.
    Wait,
    /// Asks to be joined to the Serving Server identified by its full 32-byte
    /// identity fingerprint (64 lowercase hex digits on the wire).
    Join {
        #[serde(with = "fingerprint_hex")]
        server: Fingerprint,
    },
    /// Takes up the join named `join` that the Relay sent on the waiting
    /// connection.
    Accept { join: Bytes },
    /// Asks which other Logins stand under the Account this Server's Login
    /// stands under.
    ListLogins,
    /// A message of a later version this build does not know.
    #[serde(other)]
    Unrecognized,
}

/// What a Relay says to a Server on `unstable-2`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayMessage {
    /// The negotiated version (`unstable-2`), fresh 32-byte connection nonce,
    /// and the Relay's canonical address.
    Challenge {
        version: Version,
        nonce: Bytes,
        relay: String,
    },
    /// The Server proved its canonical identity. `login` is the Account its
    /// Login stands under, where one stands.
    Proven {
        #[serde(default)]
        login: Option<Account>,
    },
    /// A device login has begun.
    LoginStarted {
        verification_uri: String,
        user_code: String,
        expires_in_seconds: u64,
    },
    /// The device login completed and the Server's Login stands under `account`.
    LoginDone { account: Account },
    /// The Relay forgot the Server's Login.
    Forgotten,
    /// The Server now waits on this connection to be reached.
    Waiting,
    /// Another Server under the same Account asks to be joined to this waiting
    /// Server; take it up on a fresh proven connection with [`ServerMessage::Accept`].
    Reach { join: Bytes },
    /// The join is made; binary frames carry end-to-end encrypted traffic.
    Joined,
    /// The other Logins standing under the Account, identified by full 32-byte
    /// pins. Supplies no trusted details (no strategy, algorithm, or trust).
    Logins {
        #[serde(deserialize_with = "recognized_logins")]
        logins: Vec<ListedLogin>,
        #[serde(default)]
        cut_short: bool,
    },
    /// What the Server asked was refused.
    Refused { refusal: Refusal, message: String },
    /// A message of a later version this build does not know.
    #[serde(other)]
    Unrecognized,
}

/// A Login a Relay lists on `unstable-2`.
///
/// Supplies no trusted details: only the full 32-byte identity pin as an
/// untrusted routing hint, the untrusted hostname label reported at login, and
/// whether a waiting connection is currently open.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ListedLogin {
    /// Full 32-byte BLAKE3-256 fingerprint pin (64 lowercase hex digits).
    #[serde(with = "fingerprint_hex")]
    pub fingerprint: Fingerprint,
    /// Untrusted hostname label reported at login, capped at
    /// [`MAX_LISTED_HOSTNAME_CHARS`] characters.
    #[serde(default)]
    pub hostname: String,
    /// Whether the Server currently waits at the Relay to be reached.
    #[serde(default)]
    pub waiting: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ListedEntry {
    Login(ListedLogin),
    Unreadable(serde::de::IgnoredAny),
}

pub(super) fn recognized_logins<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ListedLogin>, D::Error> {
    Ok(Vec::<ListedEntry>::deserialize(deserializer)?
        .into_iter()
        .filter_map(|entry| match entry {
            ListedEntry::Login(login) => Some(login),
            ListedEntry::Unreadable(_) => None,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use rcgen::{KeyPair, PublicKeyData};
    use shaman_identity::{
        COMPOSITE_SIGNATURE_MAX_LEN, COMPOSITE_SIGNATURE_MIN_LEN, IdentityKind,
        ML_DSA_65_SIGNATURE_LEN, ML_DSA_87_SIGNATURE_LEN,
        testing::{all_deterministic_signers, all_fresh_signers, reused_ml_dsa_87_pair},
    };

    use super::*;

    const RELAY: &str = "https://relay.example.com";
    const NONCE: [u8; NONCE_LEN] = [0x42; NONCE_LEN];

    #[test]
    fn exact_transcript_layout_matches_spec() {
        let signer = all_deterministic_signers([0x11; 32])[0].clone();
        let identity = signer.identity();
        let msg = proof_message(VERSION, RELAY, &NONCE, identity).expect("valid transcript");

        let mut expected = Vec::new();
        expected.extend_from_slice(b"shaman-relay identity proof\0");
        expected.extend_from_slice(&(10u32).to_be_bytes());
        expected.extend_from_slice(b"unstable-2");
        expected.extend_from_slice(&u32::try_from(RELAY.len()).unwrap().to_be_bytes());
        expected.extend_from_slice(RELAY.as_bytes());
        expected.extend_from_slice(&u32::try_from(NONCE_LEN).unwrap().to_be_bytes());
        expected.extend_from_slice(&NONCE);
        expected.extend_from_slice(
            &u32::try_from(identity.as_bytes().len())
                .unwrap()
                .to_be_bytes(),
        );
        expected.extend_from_slice(identity.as_bytes());

        assert_eq!(msg, expected);
    }

    #[test]
    fn all_four_strategies_sign_and_verify() {
        for signer in all_fresh_signers() {
            let sig = sign_proof(&signer, VERSION, RELAY, &NONCE).expect("sign proof");
            let verified = verify_proof(VERSION, RELAY, signer.identity().as_bytes(), &NONCE, &sig)
                .expect("verify proof");
            assert_eq!(verified, *signer.identity());
            assert_eq!(fingerprint(&verified), signer.fingerprint());
        }
    }

    #[test]
    fn changing_only_strategy_tag_on_same_ml_dsa_87_key_invalidates_proof() {
        let (hw87, sw87) = reused_ml_dsa_87_pair([0x33; 32]);
        assert_eq!(hw87.identity().spki_der(), sw87.identity().spki_der());
        assert_ne!(hw87.identity().as_bytes(), sw87.identity().as_bytes());
        assert_ne!(hw87.fingerprint(), sw87.fingerprint());

        let hw_sig = sign_proof(&hw87, VERSION, RELAY, &NONCE).expect("sign hw87");
        assert!(matches!(
            verify_proof(VERSION, RELAY, sw87.identity().as_bytes(), &NONCE, &hw_sig),
            Err(ProofError::WrongProof(
                VerifyError::SignatureVerificationFailed
            ))
        ));

        let sw_sig = sign_proof(&sw87, VERSION, RELAY, &NONCE).expect("sign sw87");
        assert!(matches!(
            verify_proof(VERSION, RELAY, hw87.identity().as_bytes(), &NONCE, &sw_sig),
            Err(ProofError::WrongProof(
                VerifyError::SignatureVerificationFailed
            ))
        ));
    }

    #[test]
    fn mutating_any_signed_field_invalidates_proof() {
        for signer in all_deterministic_signers([0x55; 32]) {
            let sig = sign_proof(&signer, VERSION, RELAY, &NONCE).expect("sign");

            // Different relay address
            assert!(matches!(
                verify_proof(
                    VERSION,
                    "https://other.example.com",
                    signer.identity().as_bytes(),
                    &NONCE,
                    &sig
                ),
                Err(ProofError::WrongProof(
                    VerifyError::SignatureVerificationFailed
                ))
            ));

            // Different nonce
            let mut other_nonce = NONCE;
            other_nonce[0] ^= 0xff;
            assert!(matches!(
                verify_proof(
                    VERSION,
                    RELAY,
                    signer.identity().as_bytes(),
                    &other_nonce,
                    &sig
                ),
                Err(ProofError::WrongProof(
                    VerifyError::SignatureVerificationFailed
                ))
            ));

            // Different version rejected before verification
            assert_eq!(
                verify_proof(
                    Version::Unstable(1),
                    RELAY,
                    signer.identity().as_bytes(),
                    &NONCE,
                    &sig
                ),
                Err(ProofError::InvalidTranscript(
                    TranscriptError::UnsupportedVersion(Version::Unstable(1))
                ))
            );

            // Different identity
            let other = all_deterministic_signers([0x66; 32])
                .into_iter()
                .find(|s| s.identity().kind() == signer.identity().kind())
                .unwrap();
            assert!(matches!(
                verify_proof(VERSION, RELAY, other.identity().as_bytes(), &NONCE, &sig),
                Err(ProofError::WrongProof(
                    VerifyError::SignatureVerificationFailed
                ))
            ));

            // Signature made over a transcript with mutated version ("unstable-1" instead of "unstable-2")
            let mut mutated_version_transcript = Vec::new();
            mutated_version_transcript.extend_from_slice(PROOF_CONTEXT);
            for part in [
                b"unstable-1".as_slice(),
                RELAY.as_bytes(),
                &NONCE,
                signer.identity().as_bytes(),
            ] {
                mutated_version_transcript
                    .extend_from_slice(&u32::try_from(part.len()).unwrap().to_be_bytes());
                mutated_version_transcript.extend_from_slice(part);
            }
            let mutated_version_sig = signer
                .sign(&mutated_version_transcript)
                .expect("sign mutated-version transcript");
            assert!(matches!(
                verify_proof(
                    VERSION,
                    RELAY,
                    signer.identity().as_bytes(),
                    &NONCE,
                    &mutated_version_sig
                ),
                Err(ProofError::WrongProof(
                    VerifyError::SignatureVerificationFailed
                ))
            ));
        }
    }

    #[test]
    fn corrupting_either_half_of_hybrid_relay_proof_invalidates_verification() {
        let hybrid = all_deterministic_signers([0x9a; 32])
            .into_iter()
            .find(|s| s.identity().kind() == IdentityKind::HybridMlDsa65EcdsaP256Sha512)
            .unwrap();
        let valid_sig = sign_proof(&hybrid, VERSION, RELAY, &NONCE).expect("sign hybrid");

        // 1. Corrupt the ML-DSA-65 half while keeping the P-256 ECDSA half intact.
        let mut bad_mldsa = valid_sig.clone();
        bad_mldsa[0] ^= 0x01;
        assert!(matches!(
            verify_proof(
                VERSION,
                RELAY,
                hybrid.identity().as_bytes(),
                &NONCE,
                &bad_mldsa
            ),
            Err(ProofError::WrongProof(
                VerifyError::SignatureVerificationFailed
            ))
        ));

        // 2. Corrupt the P-256 ECDSA half while keeping the ML-DSA-65 half intact
        //    (flip a bit in the final byte of the DER s-integer so DER stays structurally valid).
        let mut bad_p256 = valid_sig.clone();
        let last = bad_p256.len() - 1;
        assert!(last >= ML_DSA_65_SIGNATURE_LEN + 8);
        bad_p256[last] ^= 0x01;
        assert!(matches!(
            verify_proof(
                VERSION,
                RELAY,
                hybrid.identity().as_bytes(),
                &NONCE,
                &bad_p256
            ),
            Err(ProofError::WrongProof(
                VerifyError::SignatureVerificationFailed | VerifyError::MalformedSignature
            ))
        ));
    }

    #[test]
    fn pre_signing_checks_reject_bad_version_address_and_nonce_length() {
        let signer = all_deterministic_signers([0x77; 32])[0].clone();

        assert_eq!(
            sign_proof(&signer, Version::Unstable(1), RELAY, &NONCE),
            Err(SignProofError::InvalidTranscript(
                TranscriptError::UnsupportedVersion(Version::Unstable(1))
            ))
        );
        assert_eq!(
            sign_proof(&signer, Version::Stable(1), RELAY, &NONCE),
            Err(SignProofError::InvalidTranscript(
                TranscriptError::UnsupportedVersion(Version::Stable(1))
            ))
        );
        for non_canonical in [
            "https://RELAY.example.com",
            "https://relay.example.com/",
            "https://relay.example.com:443",
            "http://relay.example.com",
            "wss://relay.example.com",
            "not a url",
        ] {
            assert_eq!(
                sign_proof(&signer, VERSION, non_canonical, &NONCE),
                Err(SignProofError::InvalidTranscript(
                    TranscriptError::NonCanonicalRelayAddress
                )),
                "{non_canonical}"
            );
        }
        // Loopback HTTP in canonical form is allowed.
        assert!(sign_proof(&signer, VERSION, "http://127.0.0.1:8080", &NONCE).is_ok());

        for bad_len in [0usize, 1, 16, 31, 33, 64] {
            let bad_nonce = vec![0u8; bad_len];
            assert_eq!(
                sign_proof(&signer, VERSION, RELAY, &bad_nonce),
                Err(SignProofError::InvalidTranscript(
                    TranscriptError::InvalidNonceLength {
                        expected: NONCE_LEN,
                        actual: bad_len,
                    }
                ))
            );
        }
    }

    #[test]
    fn legacy_algorithms_p256_p384_ed25519_are_rejected() {
        for alg in [
            &rcgen::PKCS_ECDSA_P256_SHA256,
            &rcgen::PKCS_ECDSA_P384_SHA384,
            &rcgen::PKCS_ED25519,
        ] {
            let spki = KeyPair::generate_for(alg)
                .unwrap()
                .subject_public_key_info();
            // Raw SPKI (unstable-1 format)
            assert!(!supports_identity(&spki));
            assert!(matches!(
                verify_proof(VERSION, RELAY, &spki, &NONCE, b"sig"),
                Err(ProofError::UnsupportedIdentity(_))
            ));
            // Even wrapped in 0x01 || strategy || SPKI
            for strategy in [0x01u8, 0x02, 0x03] {
                let mut wrapped = vec![0x01, strategy];
                wrapped.extend_from_slice(&spki);
                assert!(!supports_identity(&wrapped));
                assert!(matches!(
                    verify_proof(VERSION, RELAY, &wrapped, &NONCE, b"sig"),
                    Err(ProofError::UnsupportedIdentity(_))
                ));
            }
        }
    }

    #[test]
    fn stripped_or_oversized_signatures_are_rejected_per_scheme_bounds() {
        let signers = all_deterministic_signers([0x88; 32]);
        for signer in &signers {
            let id = signer.identity();
            let (min, max) = match id.kind() {
                IdentityKind::HardwareMlDsa87 | IdentityKind::SoftwareMlDsa87 => {
                    (ML_DSA_87_SIGNATURE_LEN, ML_DSA_87_SIGNATURE_LEN)
                }
                IdentityKind::HardwareMlDsa65 => (ML_DSA_65_SIGNATURE_LEN, ML_DSA_65_SIGNATURE_LEN),
                IdentityKind::HybridMlDsa65EcdsaP256Sha512 => {
                    (COMPOSITE_SIGNATURE_MIN_LEN, COMPOSITE_SIGNATURE_MAX_LEN)
                }
            };
            let short = vec![0u8; min - 1];
            let long = vec![0u8; max + 1];
            assert!(matches!(
                verify_proof_for_identity(VERSION, RELAY, id, &NONCE, &short),
                Err(ProofError::WrongProof(
                    VerifyError::InvalidSignatureLength { .. }
                ))
            ));
            assert!(matches!(
                verify_proof_for_identity(VERSION, RELAY, id, &NONCE, &long),
                Err(ProofError::WrongProof(
                    VerifyError::InvalidSignatureLength { .. }
                ))
            ));
        }
        // Stripped ECDSA half on composite (just ML-DSA-65 signature bytes)
        let hybrid = &signers[2];
        assert_eq!(
            hybrid.identity().kind(),
            IdentityKind::HybridMlDsa65EcdsaP256Sha512
        );
        let full_sig = sign_proof(hybrid, VERSION, RELAY, &NONCE).unwrap();
        let mldsa_only = &full_sig[..ML_DSA_65_SIGNATURE_LEN];
        assert!(matches!(
            verify_proof_for_identity(VERSION, RELAY, hybrid.identity(), &NONCE, mldsa_only),
            Err(ProofError::WrongProof(
                VerifyError::InvalidSignatureLength { .. }
            ))
        ));
    }

    #[test]
    fn version_agreement_is_exact_unstable_2_only() {
        assert_eq!(agree(&[Version::Unstable(2)], SPOKEN), Ok(VERSION));
        assert_eq!(agree(&[Version::Unstable(1)], SPOKEN), Err(Side::Server));
        assert_eq!(agree(&[], SPOKEN), Err(Side::Server));
        assert_eq!(agree(&[Version::Unstable(3)], SPOKEN), Err(Side::Relay));
        assert_eq!(agree(&[Version::Stable(1)], SPOKEN), Err(Side::Relay));
    }

    #[test]
    fn hello_wire_format_interoperates_with_unstable_1_for_version_mismatch() {
        // An unstable-1 Server Hello JSON payload (carrying `"key"`) still
        // parses as ServerMessage::Hello so an unstable-2 Relay replies with
        // VersionNotSupported { behind: Side::Server }.
        let v1_hello = r#"{"type":"hello","versions":["unstable-1"],"key":"MFk"}"#;
        let parsed: ServerMessage = serde_json::from_str(v1_hello).unwrap();
        assert_eq!(
            parsed,
            ServerMessage::Hello {
                versions: vec![Version::Unstable(1)],
                identity: Bytes(vec![0x30, 0x59]),
            }
        );

        // And an unstable-2 Server Hello serializes its canonical identity
        // under `"key"`, so an old Relay can parse it and report
        // VersionNotSupported { behind: Side::Relay }.
        let v2_hello = serde_json::to_value(ServerMessage::Hello {
            versions: SPOKEN.to_vec(),
            identity: Bytes(vec![0x01, 0x03]),
        })
        .unwrap();
        assert_eq!(
            v2_hello,
            serde_json::json!({
                "type": "hello",
                "versions": ["unstable-2"],
                "key": "AQM",
            })
        );
    }

    #[test]
    fn join_and_listed_logins_carry_full_64_hex_pins_and_64_logins_fit_in_64_kib() {
        let signers = all_deterministic_signers([0xaa; 32]);
        let fp = signers[0].fingerprint();

        let join = ServerMessage::Join { server: fp };
        let wire = serde_json::to_string(&join).unwrap();
        assert_eq!(wire, format!(r#"{{"type":"join","server":"{fp}"}}"#));
        assert_eq!(serde_json::from_str::<ServerMessage>(&wire).unwrap(), join);

        // Reject short or uppercase fingerprints in Join.
        assert!(
            serde_json::from_str::<ServerMessage>(r#"{"type":"join","server":"abcd"}"#).is_err()
        );
        assert!(
            serde_json::from_str::<ServerMessage>(&format!(
                r#"{{"type":"join","server":"{}"}}"#,
                fp.to_hex().to_uppercase()
            ))
            .is_err()
        );

        // 64 ML-DSA-87 logins with worst-case 64-character 4-byte Unicode hostnames fit easily.
        let logins: Vec<ListedLogin> = (0u8..64)
            .map(|i| ListedLogin {
                fingerprint: Fingerprint::from_bytes([i; 32]),
                hostname: "🦀".repeat(MAX_LISTED_HOSTNAME_CHARS),
                waiting: true,
            })
            .collect();
        let msg = RelayMessage::Logins {
            logins: logins.clone(),
            cut_short: false,
        };
        let encoded = serde_json::to_vec(&msg).unwrap();
        assert!(
            encoded.len() <= MAX_MESSAGE_LEN,
            "64 logins encoded to {} bytes > {MAX_MESSAGE_LEN}",
            encoded.len()
        );
        assert_eq!(
            serde_json::from_slice::<RelayMessage>(&encoded).unwrap(),
            msg
        );

        // Unreadable entries in Logins are dropped without dropping valid entries.
        let mixed = format!(
            r#"{{"type":"logins","logins":[
                {{"fingerprint":"{fp}","hostname":"box","waiting":true,"strategy":"hardware"}},
                {{"fingerprint":"short","hostname":"bad"}},
                {{"fingerprint":"{}","hostname":"upper"}},
                {{"key":"AAEC","hostname":"legacy"}}
            ]}}"#,
            fp.to_hex().to_uppercase()
        );
        let parsed: RelayMessage = serde_json::from_str(&mixed).unwrap();
        assert_eq!(
            parsed,
            RelayMessage::Logins {
                logins: vec![ListedLogin {
                    fingerprint: fp,
                    hostname: "box".to_owned(),
                    waiting: true,
                }],
                cut_short: false,
            }
        );
    }
}

//! `manifest.json.sig`, the detached signatures over a release's manifest, and the signing of it.
//!
//! Every signature is Ed25519 over [`MANIFEST_DOMAIN`] followed by the manifest's exact bytes, so a signature over a
//! manifest can never be replayed as one over another kind of document the same key signs (the prefix
//! `b"shaman-track-pointer-v1\n"` is kept for a future nightly track's pointer). More than one key signs a manifest
//! while a rotation brings a new key in.

use std::fmt;

use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde::{Deserialize, Serialize};

use crate::{KeyId, SCHEMA_VERSION, TrustedKey};

/// What every signature over a manifest signs before the manifest's bytes.
pub const MANIFEST_DOMAIN: &[u8] = b"shaman-release-manifest-v1\n";

/// `manifest.json.sig`, version 1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureEnvelope {
    pub schema_version: u32,
    pub signatures: Vec<SignatureEntry>,
}

/// One key's signature over a manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureEntry {
    /// The signing key's `key_id`.
    pub key_id: String,
    /// The 64-byte RFC 8032 signature, in standard base64.
    pub ed25519: String,
}

/// What every signature over `manifest` signs: [`MANIFEST_DOMAIN`] and then `manifest`'s exact bytes.
pub fn signed_message(manifest: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(MANIFEST_DOMAIN.len() + manifest.len());
    message.extend_from_slice(MANIFEST_DOMAIN);
    message.extend_from_slice(manifest);
    message
}

/// An Ed25519 key a release is signed with, read from its PKCS#8 v2 document.
pub struct SigningKey {
    pair: Ed25519KeyPair,
    trusted: TrustedKey,
}

/// Why a signing key or a set of them was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SigningKeyError {
    NotBase64,
    NotEd25519Pkcs8(String),
    DuplicateKey(KeyId),
    NoKeys,
    GenerationFailed,
}

impl fmt::Display for SigningKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotBase64 => f.write_str("the key is not standard base64"),
            Self::NotEd25519Pkcs8(reason) => {
                write!(f, "the key is not an Ed25519 PKCS#8 v2 document: {reason}")
            }
            Self::DuplicateKey(key_id) => {
                write!(
                    f,
                    "key {key_id} is configured twice; a rotation's next key must be a new key"
                )
            }
            Self::NoKeys => f.write_str("no signing key is configured"),
            Self::GenerationFailed => f.write_str("no key could be generated"),
        }
    }
}

impl std::error::Error for SigningKeyError {}

impl SigningKey {
    /// A fresh key, with the PKCS#8 v2 document that holds it, in standard base64.
    pub fn generate() -> Result<(Self, String), SigningKeyError> {
        let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| SigningKeyError::GenerationFailed)?;
        let key = Self::from_pkcs8(document.as_ref())?;
        Ok((key, STANDARD.encode(document.as_ref())))
    }

    /// The key a PKCS#8 v2 document in standard base64 holds, as the release Environment's secrets hold it.
    /// Whitespace around it, as a pasted or piped key carries, is ignored.
    pub fn from_pkcs8_base64(text: &str) -> Result<Self, SigningKeyError> {
        let document = STANDARD
            .decode(text.trim())
            .map_err(|_| SigningKeyError::NotBase64)?;
        Self::from_pkcs8(&document)
    }

    /// The key a PKCS#8 v2 document holds.
    pub fn from_pkcs8(document: &[u8]) -> Result<Self, SigningKeyError> {
        let pair = Ed25519KeyPair::from_pkcs8(document)
            .map_err(|error| SigningKeyError::NotEd25519Pkcs8(error.to_string()))?;
        let public_key: [u8; 32] = pair.public_key().as_ref().try_into().map_err(|_| {
            SigningKeyError::NotEd25519Pkcs8("its public key is not 32 bytes".to_owned())
        })?;
        Ok(Self {
            pair,
            trusted: TrustedKey::from_public_key(public_key),
        })
    }

    pub fn key_id(&self) -> KeyId {
        self.trusted.key_id()
    }

    /// The public half, as a build that trusts this key holds it.
    pub fn trusted_key(&self) -> TrustedKey {
        self.trusted
    }

    /// This key's signature over `manifest`.
    pub fn sign(&self, manifest: &[u8]) -> SignatureEntry {
        let signature = self.pair.sign(&signed_message(manifest));
        SignatureEntry {
            key_id: self.key_id().to_string(),
            ed25519: STANDARD.encode(signature.as_ref()),
        }
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never the private half.
        f.debug_struct("SigningKey")
            .field("key_id", &self.key_id())
            .finish_non_exhaustive()
    }
}

/// `manifest.json.sig` for `manifest`, signed by every one of `keys`, as the bytes to write: refused where no key is
/// given or one key is given twice, as when a rotation's next key is the primary again.
pub fn sign_manifest(manifest: &[u8], keys: &[SigningKey]) -> Result<Vec<u8>, SigningKeyError> {
    if keys.is_empty() {
        return Err(SigningKeyError::NoKeys);
    }
    for (index, key) in keys.iter().enumerate() {
        if keys[..index]
            .iter()
            .any(|earlier| earlier.key_id() == key.key_id())
        {
            return Err(SigningKeyError::DuplicateKey(key.key_id()));
        }
    }
    let envelope = SignatureEnvelope {
        schema_version: SCHEMA_VERSION,
        signatures: keys.iter().map(|key| key.sign(manifest)).collect(),
    };
    Ok(crate::to_document(&envelope))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_key_reads_back_from_its_base64_document() {
        let (key, document) = SigningKey::generate().unwrap();
        let read = SigningKey::from_pkcs8_base64(&format!("  {document}\n")).unwrap();
        assert_eq!(read.key_id(), key.key_id());
        assert_eq!(read.trusted_key(), key.trusted_key());
        assert_eq!(key.key_id(), KeyId::of(key.trusted_key().public_key()));
    }

    #[test]
    fn refuses_what_is_not_an_ed25519_pkcs8_document() {
        assert_eq!(
            SigningKey::from_pkcs8_base64("not base64!").unwrap_err(),
            SigningKeyError::NotBase64
        );
        assert!(matches!(
            SigningKey::from_pkcs8_base64(&STANDARD.encode([0u8; 48])).unwrap_err(),
            SigningKeyError::NotEd25519Pkcs8(_)
        ));
    }

    #[test]
    fn signs_the_domain_and_then_the_manifests_exact_bytes() {
        let (key, _) = SigningKey::generate().unwrap();
        let entry = key.sign(b"{}");
        let signature = STANDARD.decode(&entry.ed25519).unwrap();
        assert_eq!(signature.len(), 64);
        let public = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ED25519,
            key.trusted_key().public_key().to_vec(),
        );
        assert!(
            public
                .verify(b"shaman-release-manifest-v1\n{}", &signature)
                .is_ok()
        );
        assert!(public.verify(b"{}", &signature).is_err());
    }

    #[test]
    fn refuses_to_sign_with_one_key_twice_or_none() {
        let (key, document) = SigningKey::generate().unwrap();
        let again = SigningKey::from_pkcs8_base64(&document).unwrap();
        assert_eq!(
            sign_manifest(b"{}", &[key, again]).unwrap_err(),
            SigningKeyError::DuplicateKey(KeyId::of(
                SigningKey::from_pkcs8_base64(&document)
                    .unwrap()
                    .trusted_key()
                    .public_key()
            ))
        );
        assert_eq!(
            sign_manifest(b"{}", &[]).unwrap_err(),
            SigningKeyError::NoKeys
        );
    }

    #[test]
    fn an_envelope_carries_one_signature_per_key_in_order() {
        let (first, _) = SigningKey::generate().unwrap();
        let (second, _) = SigningKey::generate().unwrap();
        let ids = [first.key_id().to_string(), second.key_id().to_string()];
        let bytes = sign_manifest(b"{}", &[first, second]).unwrap();
        let envelope: SignatureEnvelope = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(envelope.schema_version, 1);
        let signed: Vec<_> = envelope
            .signatures
            .iter()
            .map(|entry| entry.key_id.clone())
            .collect();
        assert_eq!(signed, ids);
    }
}

//! How a release's manifest is verified, failing closed at each step in this order:
//!
//! 1. Each body is held to its cap, [`MAX_MANIFEST_BYTES`] and [`MAX_SIGNATURES_BYTES`], before anything decodes it.
//! 2. `manifest.json.sig` is read, and at least one of its signatures, by a trusted key, must verify over
//!    [`MANIFEST_DOMAIN`](crate::MANIFEST_DOMAIN) and the manifest's raw bytes, before the manifest is parsed at all.
//! 3. The manifest's `schema_version` is read alone first: one above [`SCHEMA_VERSION`] is
//!    [`VerifyError::UnsupportedManifestSchema`], which an updater shows as needing a manual upgrade, whatever else
//!    the newer schema changed.
//! 4. The version 1 manifest is parsed and held to itself ([`Manifest::validate`]) and to the release a Client
//!    asked for ([`Expectation`]): its track and tag, and a version newer than the running one.
//! 5. A `minimum_updater_version` above the running version is [`VerifyError::UpdaterTooOld`].
//!
//! [`Verified`] stands between steps 2 and 3: the only way to parse a manifest here is through one, so nothing reads
//! a manifest no trusted key signed.

use std::fmt;

use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;

use crate::{
    InvalidDocument, KeyId, Manifest, ReleaseTrack, SCHEMA_VERSION, SignatureEnvelope, TrustedKey,
    Version, signature::signed_message,
};

/// The most bytes of `manifest.json` read: 256 KiB.
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// The most bytes of `manifest.json.sig` read: 16 KiB.
pub const MAX_SIGNATURES_BYTES: usize = 16 * 1024;

/// Why a release's manifest was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyError {
    ManifestTooLarge {
        size: usize,
    },
    SignaturesTooLarge {
        size: usize,
    },
    MalformedSignatures(String),
    UnsupportedSignatureSchema(u32),
    NoSignatures,
    /// No signature verified by any trusted key: every signature was by a key this build does not trust (unknown,
    /// or retired by a rotation), or failed to verify, as one over other bytes or another domain does.
    NoTrustedSignature,
    /// The signed manifest is of a schema newer than this build reads; the updater is too old to apply it.
    UnsupportedManifestSchema {
        schema_version: u64,
    },
    MalformedManifest(String),
    InvalidManifest(InvalidDocument),
    WrongTrack {
        expected: ReleaseTrack,
        found: String,
    },
    WrongTag {
        expected: String,
        found: String,
    },
    /// The release is not newer than the running build: an updater only ever moves forward.
    NotNewer {
        version: Version,
        running: Version,
    },
    /// The release needs a newer updater than the running build to apply it automatically.
    UpdaterTooOld {
        minimum: Version,
        running: Version,
    },
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ManifestTooLarge { size } => {
                write!(
                    f,
                    "manifest.json is {size} bytes, over the {MAX_MANIFEST_BYTES} read"
                )
            }
            Self::SignaturesTooLarge { size } => {
                write!(
                    f,
                    "manifest.json.sig is {size} bytes, over the {MAX_SIGNATURES_BYTES} read"
                )
            }
            Self::MalformedSignatures(reason) => {
                write!(f, "manifest.json.sig is malformed: {reason}")
            }
            Self::UnsupportedSignatureSchema(version) => {
                write!(
                    f,
                    "manifest.json.sig is schema_version {version}, not {SCHEMA_VERSION}"
                )
            }
            Self::NoSignatures => f.write_str("manifest.json.sig carries no signature"),
            Self::NoTrustedSignature => {
                f.write_str("manifest.json carries no valid signature by a trusted key")
            }
            Self::UnsupportedManifestSchema { schema_version } => write!(
                f,
                "manifest.json is schema_version {schema_version}, newer than this updater reads"
            ),
            Self::MalformedManifest(reason) => write!(f, "manifest.json is malformed: {reason}"),
            Self::InvalidManifest(reason) => write!(f, "manifest.json {reason}"),
            Self::WrongTrack { expected, found } => {
                write!(f, "manifest.json is for track {found:?}, not {expected}")
            }
            Self::WrongTag { expected, found } => {
                write!(f, "manifest.json is for {found}, not {expected}")
            }
            Self::NotNewer { version, running } => {
                write!(
                    f,
                    "manifest.json is for {version}, which is not newer than {running}"
                )
            }
            Self::UpdaterTooOld { minimum, running } => write!(
                f,
                "the release needs updater {minimum} or newer to apply automatically, and this is {running}"
            ),
        }
    }
}

impl std::error::Error for VerifyError {}

/// A manifest at least one trusted key signed, not yet parsed.
#[derive(Debug)]
pub struct Verified<'a> {
    manifest: &'a [u8],
    signed_by: Vec<KeyId>,
}

/// Holds `manifest` and `signatures` to their caps and verifies at least one signature, by one of `trusted`, over
/// `manifest`'s raw bytes, without parsing `manifest` at all.
pub fn verify_signatures<'a>(
    manifest: &'a [u8],
    signatures: &[u8],
    trusted: &[TrustedKey],
) -> Result<Verified<'a>, VerifyError> {
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err(VerifyError::ManifestTooLarge {
            size: manifest.len(),
        });
    }
    if signatures.len() > MAX_SIGNATURES_BYTES {
        return Err(VerifyError::SignaturesTooLarge {
            size: signatures.len(),
        });
    }
    let envelope = read_envelope(signatures)?;
    let message = signed_message(manifest);
    let mut signed_by = Vec::new();
    for entry in &envelope.signatures {
        // Read as the envelope was, so every key_id is well formed.
        let key_id = KeyId::parse(&entry.key_id).expect("an envelope's key_ids were read");
        let Some(key) = trusted.iter().find(|key| key.key_id() == key_id) else {
            continue;
        };
        let Ok(signature) = STANDARD.decode(&entry.ed25519) else {
            continue;
        };
        if UnparsedPublicKey::new(&ED25519, key.public_key())
            .verify(&message, &signature)
            .is_ok()
        {
            signed_by.push(key_id);
        }
    }
    if signed_by.is_empty() {
        return Err(VerifyError::NoTrustedSignature);
    }
    Ok(Verified {
        manifest,
        signed_by,
    })
}

/// Reads `manifest.json.sig`: version 1, at least one signature, each naming a well-formed `key_id` no other names.
fn read_envelope(signatures: &[u8]) -> Result<SignatureEnvelope, VerifyError> {
    #[derive(Deserialize)]
    struct Peek {
        schema_version: u32,
    }
    let peek: Peek = serde_json::from_slice(signatures)
        .map_err(|error| VerifyError::MalformedSignatures(error.to_string()))?;
    if peek.schema_version != SCHEMA_VERSION {
        return Err(VerifyError::UnsupportedSignatureSchema(peek.schema_version));
    }
    let envelope: SignatureEnvelope = serde_json::from_slice(signatures)
        .map_err(|error| VerifyError::MalformedSignatures(error.to_string()))?;
    if envelope.signatures.is_empty() {
        return Err(VerifyError::NoSignatures);
    }
    let mut seen = Vec::with_capacity(envelope.signatures.len());
    for entry in &envelope.signatures {
        let key_id = KeyId::parse(&entry.key_id).ok_or_else(|| {
            VerifyError::MalformedSignatures(format!(
                "{:?} is not a key_id of 16 lowercase hex characters",
                entry.key_id
            ))
        })?;
        if seen.contains(&key_id) {
            return Err(VerifyError::MalformedSignatures(format!(
                "key {key_id} signs it twice"
            )));
        }
        seen.push(key_id);
    }
    Ok(envelope)
}

impl Verified<'_> {
    /// The trusted keys whose signatures verified, in the envelope's order.
    pub fn signed_by(&self) -> &[KeyId] {
        &self.signed_by
    }

    /// The signed manifest's raw bytes.
    pub fn bytes(&self) -> &[u8] {
        self.manifest
    }

    /// Parses the signed manifest and holds it to itself, whatever release was asked for: refusing a newer
    /// `schema_version` as [`VerifyError::UnsupportedManifestSchema`] before reading anything else of it.
    pub fn parse(&self) -> Result<Manifest, VerifyError> {
        #[derive(Deserialize)]
        struct Peek {
            schema_version: u64,
        }
        let peek: Peek = serde_json::from_slice(self.manifest)
            .map_err(|error| VerifyError::MalformedManifest(error.to_string()))?;
        if peek.schema_version > u64::from(SCHEMA_VERSION) {
            return Err(VerifyError::UnsupportedManifestSchema {
                schema_version: peek.schema_version,
            });
        }
        let manifest: Manifest = serde_json::from_slice(self.manifest)
            .map_err(|error| VerifyError::MalformedManifest(error.to_string()))?;
        manifest.validate().map_err(VerifyError::InvalidManifest)?;
        Ok(manifest)
    }
}

/// The release a Client asked for, and the build asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expectation<'a> {
    pub track: ReleaseTrack,
    /// The tag the Client resolved as the track's latest release.
    pub tag: &'a str,
    /// The running build's version.
    pub running_version: Version,
}

/// Holds a parsed manifest to the release a Client asked for: its track and tag, a version newer than the running
/// one, and a `minimum_updater_version` the running build meets.
pub fn check(manifest: &Manifest, expected: &Expectation<'_>) -> Result<(), VerifyError> {
    if manifest.track != expected.track.as_str() {
        return Err(VerifyError::WrongTrack {
            expected: expected.track,
            found: manifest.track.clone(),
        });
    }
    if manifest.tag != expected.tag {
        return Err(VerifyError::WrongTag {
            expected: expected.tag.to_owned(),
            found: manifest.tag.clone(),
        });
    }
    if manifest.version <= expected.running_version {
        return Err(VerifyError::NotNewer {
            version: manifest.version,
            running: expected.running_version,
        });
    }
    if let Some(minimum) = manifest.minimum_updater_version
        && expected.running_version < minimum
    {
        return Err(VerifyError::UpdaterTooOld {
            minimum,
            running: expected.running_version,
        });
    }
    Ok(())
}

/// The whole pipeline: verifies `manifest`'s signatures by `trusted` keys before parsing it, then parses it and
/// holds it to itself and to the release `expected` names.
pub fn verify_manifest(
    manifest: &[u8],
    signatures: &[u8],
    trusted: &[TrustedKey],
    expected: &Expectation<'_>,
) -> Result<Manifest, VerifyError> {
    let manifest = verify_signatures(manifest, signatures, trusted)?.parse()?;
    check(&manifest, expected)?;
    Ok(manifest)
}

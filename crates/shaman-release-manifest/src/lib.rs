//! A release's signed manifest (ADR-0098).
//!
//! Every stable release carries, beside its archives, three documents this crate defines:
//!
//! - `manifest.json` ([`Manifest`]): the release's version and tag, and every archive an updater may install, by
//!   relative filename, SHA-256 and byte size. The desktop app is named only by the archive an updater installs,
//!   never the macOS `.dmg`.
//! - `release-notes.json` ([`ReleaseNotes`]): the notes of the last 20 stable releases, newest first, which the
//!   manifest pins by digest and size so a Client fetches them only when it shows them.
//! - `manifest.json.sig` ([`SignatureEnvelope`]): one or more Ed25519 signatures over
//!   [`MANIFEST_DOMAIN`] and the manifest's exact bytes, each naming its key by a `key_id` derived from the key.
//!
//! An installed Shaman verifies an update with [`verify_manifest`] against [`EMBEDDED_PUBLIC_KEYS`], checking a
//! signature before it parses the manifest at all (see [`verify`] for the order). The release workflow runs the
//! binary beside this library, `cargo run -p shaman-release-manifest -- <subcommand>`, to assemble, sign and check
//! the same documents, so both sides run one parser, one verifier and one key table. The binary's tooling lives in
//! `src/tool/`, behind the `tool` feature, so this library shells out to nothing. `docs/release-signing.md` says how
//! the keys are kept and rotated.

mod hex;
mod keys;
mod manifest;
mod signature;
mod targets;
pub mod verify;
mod version;

pub use keys::{EMBEDDED_PUBLIC_KEYS, KEY_ID_LEN, KeyId, TrustedKey};
pub use manifest::{
    ArchiveKind, Artifact, Artifacts, DigestMismatch, FileRef, InvalidDocument, InvalidFilename,
    MAX_RELEASE_NOTES, Manifest, PRODUCT, REPOSITORY, RelativeFilename, ReleaseNoteEntry,
    ReleaseNotes, ReleaseTrack, SCHEMA_VERSION, Sha256, download_base, release_url,
};
pub use signature::{
    MANIFEST_DOMAIN, SignatureEntry, SignatureEnvelope, SigningKey, SigningKeyError, sign_manifest,
    signed_message,
};
pub use targets::{TARGETS, Target};
pub use verify::{
    MAX_MANIFEST_BYTES, MAX_SIGNATURES_BYTES, RequestedRelease, Verified, VerifyError,
    ensure_installable_over, ensure_requested_release, verify_manifest, verify_signatures,
};
pub use version::{InvalidVersion, Version};

/// The manifest's filename on a release.
pub const MANIFEST_FILE: &str = "manifest.json";

/// The manifest's signatures' filename on a release.
pub const SIGNATURES_FILE: &str = "manifest.json.sig";

/// The release notes' filename on a release.
pub const RELEASE_NOTES_FILE: &str = "release-notes.json";

/// `value` as the bytes of a document a release carries: pretty JSON ending in a newline. A manifest is signed as
/// exactly these bytes.
pub fn to_document(value: &impl serde::Serialize) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).expect("a release document serializes");
    bytes.push(b'\n');
    bytes
}

//! Pinned reproducible floor-release manifest (`pairing-floor.json`) for
//! cross-release Pairing compatibility and cutover refusal/healing checks
//! (ADR-0078, Spec #1168, Issue #1169).
//!
//! `current_floor` pins the real source revision, Rust toolchain, `Cargo.lock`
//! SHA-256 digest, and locked build command for the oldest Pairing protocol
//! version this build still speaks with (`PROTOCOL_FLOOR`).
//!
//! ## Cutover workflow (such as Layer 1 in #1177)
//!
//! Because `AGENTS.md` raises `PROTOCOL_FLOOR` in the same pull request as the
//! wire break — before the pull request has a final merged commit SHA on
//! `main` — a cutover pull request runs:
//!
//! ```text
//! cargo run -p shaman-pairing-wire -- rebind-floor \
//!     --protocol-floor <NEW_FLOOR> --protocol-version <NEW_VERSION> \
//!     --package-version <NEW_PKG_VERSION> --pending-cutover \
//!     --toolchain <TOOLCHAIN> --cargo-lock-sha256 <LOCK_SHA256>
//! ```
//!
//! That shifts the outgoing `current_floor` (a concrete 40-hex commit SHA) into
//! `preceding_floor` and sets `current_floor.revision = "HEAD"` for the
//! duration of the cutover PR so CI exercises bidirectional refusal and
//! trust-preserving healing against the real preceding binary while validating
//! the PR's new floor. Immediately once the cutover lands on `main`, a pin
//! commit replaces `"HEAD"` with the exact merged 40-hex commit SHA via
//! `rebind-floor --pin-revision <SHA>`. `"HEAD"` is only permitted when
//! `preceding_floor` is present and is never permitted for `preceding_floor`.

use std::{fmt, fs, path::Path};

use serde::{Deserialize, Serialize};

/// Where the pinned floor-release manifest is committed, beside `pairing-wire.json`.
pub const FLOOR_MANIFEST_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/pairing-floor.json");

/// Current schema version of `pairing-floor.json`.
pub const FLOOR_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Sentinel revision allowed ONLY for `current_floor` during an in-flight
/// cutover pull request before its final merged commit SHA exists on `main`.
pub const PENDING_CUTOVER_REVISION: &str = "HEAD";

/// Reproducible build metadata for one pinned Pairing floor release.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PinnedFloorBuild {
    pub protocol_floor: u32,
    pub protocol_version: u32,
    pub package_version: String,
    pub revision: String,
    pub toolchain: String,
    pub cargo_lock_sha256: String,
    pub build_command: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

/// The committed floor manifest pinning the current compatible floor build and,
/// after a floor raise, the preceding floor build retained for bidirectional
/// refusal and trust-preserving healing checks.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PairingFloorManifest {
    pub schema_version: u32,
    pub current_floor: PinnedFloorBuild,
    pub preceding_floor: Option<PinnedFloorBuild>,
}

/// Why a floor manifest or rebinding request is invalid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FloorManifestError {
    pub message: String,
}

impl FloorManifestError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for FloorManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for FloorManifestError {}

/// Parses a `pairing-floor.json` document.
pub fn parse_floor_manifest(json: &str) -> Result<PairingFloorManifest, FloorManifestError> {
    serde_json::from_str(json)
        .map_err(|error| FloorManifestError::new(format!("invalid floor manifest JSON: {error}")))
}

/// Reads and parses a `pairing-floor.json` file from disk.
pub fn load_floor_manifest(path: &Path) -> Result<PairingFloorManifest, FloorManifestError> {
    let raw = fs::read_to_string(path).map_err(|error| {
        FloorManifestError::new(format!(
            "could not read floor manifest {}: {error}",
            path.display()
        ))
    })?;
    parse_floor_manifest(&raw)
}

/// Formats `manifest` deterministically with a trailing newline.
pub fn written_floor_manifest(manifest: &PairingFloorManifest) -> String {
    let mut out = serde_json::to_string_pretty(manifest)
        .expect("a PairingFloorManifest always serializes as JSON");
    out.push('\n');
    out
}

/// Validates a single pinned floor build entry, requiring a 40-character commit SHA.
pub fn validate_pinned_build(
    slot: &str,
    build: &PinnedFloorBuild,
) -> Result<(), FloorManifestError> {
    validate_pinned_build_in_slot(slot, build, false)
}

/// Validates a single pinned floor build entry.
///
/// `allow_pending_cutover` may only be `true` for `current_floor` when a
/// concrete `preceding_floor` is retained during an in-flight cutover PR.
pub fn validate_pinned_build_in_slot(
    slot: &str,
    build: &PinnedFloorBuild,
    allow_pending_cutover: bool,
) -> Result<(), FloorManifestError> {
    if build.protocol_floor == 0 {
        return Err(FloorManifestError::new(format!(
            "{slot}.protocol_floor must be nonzero"
        )));
    }
    if build.protocol_version < build.protocol_floor {
        return Err(FloorManifestError::new(format!(
            "{slot}.protocol_version ({}) cannot be below protocol_floor ({})",
            build.protocol_version, build.protocol_floor
        )));
    }
    if build.package_version.trim().is_empty() {
        return Err(FloorManifestError::new(format!(
            "{slot}.package_version must not be empty"
        )));
    }
    let pending_ok = allow_pending_cutover && build.revision == PENDING_CUTOVER_REVISION;
    if !pending_ok && !is_lowercase_hex(&build.revision, 40) {
        return Err(FloorManifestError::new(format!(
            "{slot}.revision must be a full 40-character lowercase hex git commit SHA{}, got {:?}",
            if allow_pending_cutover {
                " (or \"HEAD\" during an in-flight cutover PR)"
            } else {
                ""
            },
            build.revision
        )));
    }
    if build.toolchain.trim().is_empty()
        || !build
            .toolchain
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
    {
        return Err(FloorManifestError::new(format!(
            "{slot}.toolchain must be a pinned rustup toolchain channel, got {:?}",
            build.toolchain
        )));
    }
    if !is_lowercase_hex(&build.cargo_lock_sha256, 64) {
        return Err(FloorManifestError::new(format!(
            "{slot}.cargo_lock_sha256 must be a 64-character lowercase hex SHA-256 digest, got {:?}",
            build.cargo_lock_sha256
        )));
    }
    if build.build_command.first().map(String::as_str) != Some("cargo") {
        return Err(FloorManifestError::new(format!(
            "{slot}.build_command must start with `cargo`"
        )));
    }
    if !build.build_command.iter().any(|arg| arg == "--locked") {
        return Err(FloorManifestError::new(format!(
            "{slot}.build_command must include `--locked` for reproducible dependencies"
        )));
    }
    let has_bin_shaman = build
        .build_command
        .windows(2)
        .any(|pair| pair[0] == "--bin" && pair[1] == "shaman");
    if !has_bin_shaman {
        return Err(FloorManifestError::new(format!(
            "{slot}.build_command must explicitly build `--bin shaman`"
        )));
    }
    Ok(())
}

/// Validates `manifest` against the current build's `PROTOCOL_FLOOR` and
/// `PROTOCOL_VERSION`.
pub fn validate_floor_manifest(
    manifest: &PairingFloorManifest,
    current_protocol_floor: u32,
    current_protocol_version: u32,
) -> Result<(), FloorManifestError> {
    if manifest.schema_version != FLOOR_MANIFEST_SCHEMA_VERSION {
        return Err(FloorManifestError::new(format!(
            "unsupported floor manifest schema_version {} (expected {FLOOR_MANIFEST_SCHEMA_VERSION})",
            manifest.schema_version
        )));
    }
    let allow_pending = manifest.preceding_floor.is_some();
    validate_pinned_build_in_slot("current_floor", &manifest.current_floor, allow_pending)?;
    if manifest.current_floor.protocol_floor != current_protocol_floor {
        return Err(FloorManifestError::new(format!(
            "current_floor.protocol_floor ({}) does not match PROTOCOL_FLOOR ({current_protocol_floor}); \
             rebind pairing-floor.json with `cargo run -p shaman-pairing-wire -- rebind-floor ...`",
            manifest.current_floor.protocol_floor
        )));
    }
    if manifest.current_floor.protocol_version > current_protocol_version {
        return Err(FloorManifestError::new(format!(
            "current_floor.protocol_version ({}) cannot exceed current PROTOCOL_VERSION ({current_protocol_version})",
            manifest.current_floor.protocol_version
        )));
    }
    if let Some(preceding) = &manifest.preceding_floor {
        validate_pinned_build("preceding_floor", preceding)?;
        if preceding.protocol_version >= current_protocol_floor {
            return Err(FloorManifestError::new(format!(
                "preceding_floor.protocol_version ({}) must be strictly below current PROTOCOL_FLOOR \
                 ({current_protocol_floor}) so bidirectional refusal is exercised",
                preceding.protocol_version
            )));
        }
        if preceding.revision == manifest.current_floor.revision {
            return Err(FloorManifestError::new(
                "preceding_floor.revision must differ from current_floor.revision",
            ));
        }
    }
    Ok(())
}

/// Rebinds `manifest` to a higher floor at a deliberate cutover, preserving the
/// outgoing `current_floor` as `preceding_floor` for bidirectional refusal and
/// trust-preserving healing checks.
///
/// The outgoing `current_floor` must already have a concrete 40-hex commit SHA.
/// `new_floor.revision` may be either a concrete 40-hex commit SHA or
/// [`PENDING_CUTOVER_REVISION`] (`"HEAD"`) while the cutover PR is in flight.
pub fn rebind_floor(
    manifest: &PairingFloorManifest,
    new_floor: PinnedFloorBuild,
) -> Result<PairingFloorManifest, FloorManifestError> {
    validate_pinned_build("current_floor", &manifest.current_floor)?;
    validate_pinned_build_in_slot("new_floor", &new_floor, true)?;
    if new_floor.protocol_floor <= manifest.current_floor.protocol_floor {
        return Err(FloorManifestError::new(format!(
            "new_floor.protocol_floor ({}) must be strictly greater than existing current_floor.protocol_floor ({})",
            new_floor.protocol_floor, manifest.current_floor.protocol_floor
        )));
    }
    if manifest.current_floor.protocol_version >= new_floor.protocol_floor {
        return Err(FloorManifestError::new(format!(
            "outgoing current_floor.protocol_version ({}) must be strictly below new_floor.protocol_floor ({}) \
             so the retained preceding build triggers refusal",
            manifest.current_floor.protocol_version, new_floor.protocol_floor
        )));
    }
    if new_floor.revision == manifest.current_floor.revision {
        return Err(FloorManifestError::new(
            "new_floor.revision must differ from outgoing current_floor.revision",
        ));
    }
    let rebound = PairingFloorManifest {
        schema_version: FLOOR_MANIFEST_SCHEMA_VERSION,
        preceding_floor: Some(manifest.current_floor.clone()),
        current_floor: new_floor,
    };
    validate_floor_manifest(
        &rebound,
        rebound.current_floor.protocol_floor,
        rebound.current_floor.protocol_version,
    )?;
    Ok(rebound)
}

/// Replaces a pending-cutover `"HEAD"` revision in `manifest.current_floor`
/// with the exact merged 40-hex commit SHA (and updated `Cargo.lock` SHA-256
/// if supplied).
pub fn pin_cutover_revision(
    manifest: &PairingFloorManifest,
    revision: String,
    cargo_lock_sha256: Option<String>,
) -> Result<PairingFloorManifest, FloorManifestError> {
    if manifest.current_floor.revision != PENDING_CUTOVER_REVISION {
        return Err(FloorManifestError::new(format!(
            "current_floor.revision is already pinned to {:?}, not {PENDING_CUTOVER_REVISION:?}",
            manifest.current_floor.revision
        )));
    }
    let mut updated = manifest.clone();
    updated.current_floor.revision = revision;
    if let Some(lock_sha) = cargo_lock_sha256 {
        updated.current_floor.cargo_lock_sha256 = lock_sha;
    }
    validate_pinned_build("current_floor", &updated.current_floor)?;
    validate_floor_manifest(
        &updated,
        updated.current_floor.protocol_floor,
        updated.current_floor.protocol_version,
    )?;
    Ok(updated)
}

fn is_lowercase_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

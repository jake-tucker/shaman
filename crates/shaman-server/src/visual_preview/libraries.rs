//! Verified catalog of pinned client-side visual libraries bundled with the
//! Shaman server (`#1234`, `#1235`, `#1211`).
//!
//! Libraries are vendored under `assets/visual-libs/` alongside a checked-in
//! `manifest.json` recording exact versions, upstream tarball sources,
//! SHA-256 hashes, required companion assets, attribution, and licence notices.
//! `build.rs` embeds every file under `assets/visual-libs/` into the binary
//! automatically so follow-up libraries (Motion, D3, Lucide, Three.js, KaTeX)
//! can be added through the manifest without changing this module.
//!
//! Security & immutability invariants:
//! - Every bundled asset and licence file is verified against its manifest
//!   byte length and SHA-256 digest before use.
//! - Documents resolve ONLY the library resources they explicitly request (plus
//!   declared companion assets such as stylesheet fonts and the library's
//!   licence notice for export).
//! - Unknown or unverified library references are rejected before any browser
//!   launches, with zero network or filesystem fallback.
//! - Published visuals bind exact asset content hashes at publication time, so
//!   upgrading a bundled library affects new visuals only.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    sync::{Arc, OnceLock},
};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use super::store::{CapturedAssetKind, CapturedVisualAsset};
use crate::{preview_browser::fetch::sha256_bytes, protocol::VISUAL_ASSET_CONTENT_TYPES};

/// Relative URL prefix under which bundled visual libraries are addressed in
/// authored HTML, served in isolated preview, and bound on publication.
pub const BUNDLED_LIB_PREFIX: &str = "libs/";

/// Optional scheme shorthand (`shaman-lib://<library>` or
/// `shaman-lib://<library>/<asset>`) rewritten to canonical `libs/...` keys
/// during preview preparation.
pub const SHAMAN_LIB_SCHEME: &str = "shaman-lib";

/// Content type used when persisting a bundled library's licence notice beside
/// a published visual so offline export retains the exact pinned notice even
/// after future library upgrades.
pub const BUNDLED_LICENSE_MIME_TYPE: &str = "text/plain; charset=utf-8";

const SUPPORTED_SCHEMA_VERSION: u32 = 1;
const MANIFEST_FILENAME: &str = "manifest.json";

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/visual_libs_embedded.rs"));
}

/// Checked-in manifest structure parsed from `assets/visual-libs/manifest.json`.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct BundledLibraryManifest {
    pub schema_version: u32,
    pub libraries: Vec<BundledLibrarySpec>,
}

/// Pinned specification for one bundled visual library.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct BundledLibrarySpec {
    pub id: String,
    pub name: String,
    pub version: String,
    pub homepage: String,
    pub upstream: BundledLibraryUpstream,
    pub license: BundledLibraryLicense,
    pub entrypoint: String,
    pub assets: Vec<BundledAssetSpec>,
}

/// Pinned upstream release source for deliberate maintenance updates.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct BundledLibraryUpstream {
    pub package: String,
    pub tarball_url: String,
    pub tarball_bytes: u64,
    pub tarball_sha256: String,
}

/// Pinned attribution and checked-in licence notice for one library.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct BundledLibraryLicense {
    pub spdx: String,
    pub attribution: String,
    pub tarball_path: String,
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Semantic kind of one bundled library asset, enforced against the HTML/CSS
/// context that requests it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BundledAssetKind {
    Script,
    Module,
    Style,
    Font,
    Asset,
}

/// One pinned file inside a bundled library.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct BundledAssetSpec {
    pub key: String,
    pub file: String,
    pub tarball_path: String,
    pub mime_type: String,
    pub kind: BundledAssetKind,
    pub bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub required_assets: Vec<String>,
}

/// Expected usage context where a bundled library reference appears in HTML/CSS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BundledAssetUsage {
    /// Classic `<script src="...">` (non-module script; requires a `script` asset)
    Script,
    /// ES module (`<script type="module">`, `<script type="importmap">`, or
    /// `<link rel="modulepreload" href="...">`; requires a `module` asset)
    Module,
    /// `<link rel="stylesheet" href="...">` or CSS `@import`
    Style,
    /// CSS `url(...)` inside `@font-face`
    Font,
    /// General non-script asset reference (e.g., CSS `url(...)` outside `@font-face`)
    Asset,
}

impl BundledAssetUsage {
    pub const fn accepts(self, kind: BundledAssetKind) -> bool {
        match self {
            Self::Script => matches!(kind, BundledAssetKind::Script),
            Self::Module => matches!(kind, BundledAssetKind::Module),
            Self::Style => matches!(kind, BundledAssetKind::Style),
            Self::Font => matches!(kind, BundledAssetKind::Font),
            Self::Asset => matches!(kind, BundledAssetKind::Asset | BundledAssetKind::Font),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Script => "classic script",
            Self::Module => "ES module",
            Self::Style => "stylesheet",
            Self::Font => "font",
            Self::Asset => "asset",
        }
    }
}

/// Failure when loading or validating a bundled library catalog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogError(pub String);

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CatalogError {}

/// Failure when resolving a document's bundled library reference against a
/// [`BundledLibraryCatalog`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryResolveError {
    /// Reference names an unknown library, unknown asset, traversal, or wrong
    /// asset kind.
    Unknown { reference: String, detail: String },
    /// Referenced bundled asset failed integrity verification (byte length or
    /// SHA-256 mismatch).
    Unverified { reference: String, detail: String },
}

/// Result of resolving one bundled library reference in an HTML/CSS document.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedBundledLibrary {
    /// Canonical relative key (`libs/<id>/...`) written into the prepared HTML.
    pub canonical_key: String,
    /// Requested runtime asset, any transitive `required_assets`, and the
    /// library's licence notice to bind on publication.
    pub assets: Vec<CapturedVisualAsset>,
}

#[derive(Clone, Debug)]
struct StoredLibraryAsset {
    library_id: String,
    key: String,
    mime_type: String,
    kind: BundledAssetKind,
    expected_bytes: u64,
    expected_sha256: String,
    required_assets: Vec<String>,
    bytes: Bytes,
}

#[derive(Clone, Debug)]
struct StoredLibrary {
    spec: BundledLibrarySpec,
    license_key: String,
    license_bytes: Bytes,
}

/// Immutable, integrity-verified catalog of bundled visual libraries.
///
/// Cheap to clone (`Arc`-backed) and injectable on `VisualPreviewService` /
/// `ServerTimings` so tests can simulate library upgrades cleanly across server
/// restarts. If embedded manifest verification ever fails, the catalog enters
/// a fail-closed state instead of panicking server startup: plain HTML previews
/// continue working while any bundled library request fails with
/// [`LibraryResolveError::Unverified`].
#[derive(Clone, Debug)]
pub struct BundledLibraryCatalog {
    state: Arc<CatalogState>,
}

#[derive(Debug)]
enum CatalogState {
    Ready(CatalogReady),
    Failed(String),
}

#[derive(Debug)]
struct CatalogReady {
    manifest: BundledLibraryManifest,
    libraries: BTreeMap<String, StoredLibrary>,
    assets_by_key: HashMap<String, StoredLibraryAsset>,
}

impl BundledLibraryCatalog {
    /// Returns the verified library catalog compiled into this Shaman server.
    ///
    /// Fails closed (returning a catalog whose `resolve` always yields
    /// [`LibraryResolveError::Unverified`]) rather than panicking the server if
    /// embedded verification ever fails.
    pub fn bundled() -> &'static Self {
        static BUNDLED: OnceLock<BundledLibraryCatalog> = OnceLock::new();
        BUNDLED.get_or_init(|| {
            match Self::from_embedded_slice(embedded::EMBEDDED_VISUAL_LIB_FILES) {
                Ok(catalog) => catalog,
                Err(error) => {
                    tracing::error!(
                        "bundled visual library catalog failed verification; refusing bundled \
                         library previews: {error}"
                    );
                    Self::failed(error.0)
                }
            }
        })
    }

    /// Builds a fail-closed catalog representing a verification failure at load
    /// time (every bundled library lookup returns [`LibraryResolveError::Unverified`]).
    pub fn failed(reason: impl Into<String>) -> Self {
        Self {
            state: Arc::new(CatalogState::Failed(reason.into())),
        }
    }

    /// Returns `Ok(())` when this catalog passed verification, or its
    /// [`CatalogError`] when in the fail-closed state.
    pub fn verify_ready(&self) -> Result<(), CatalogError> {
        match self.state.as_ref() {
            CatalogState::Ready(_) => Ok(()),
            CatalogState::Failed(reason) => Err(CatalogError(reason.clone())),
        }
    }

    /// Parses and strictly verifies a catalog from `(relative_path, bytes)`
    /// slices (including `manifest.json`), borrowing every file from the binary
    /// rather than copying it onto the heap.
    pub fn from_embedded_slice(files: &[(&str, &'static [u8])]) -> Result<Self, CatalogError> {
        let mut map: HashMap<&str, &[u8]> = HashMap::with_capacity(files.len());
        for &(rel, data) in files {
            map.insert(rel, data);
        }
        let manifest_bytes = map.get(MANIFEST_FILENAME).copied().ok_or_else(|| {
            CatalogError(format!(
                "bundled visual library manifest `{MANIFEST_FILENAME}` is missing"
            ))
        })?;
        let manifest_str = std::str::from_utf8(manifest_bytes)
            .map_err(|err| CatalogError(format!("manifest is not valid UTF-8: {err}")))?;
        let borrowed: HashMap<String, Bytes> = files
            .iter()
            .filter(|&&(rel, _)| rel != MANIFEST_FILENAME)
            .map(|&(rel, data)| (rel.to_owned(), Bytes::from_static(data)))
            .collect();
        Self::from_manifest_json(manifest_str, borrowed)
    }

    /// Parses and strictly verifies a catalog from a JSON manifest string and
    /// an in-memory file map (`file` -> bytes).
    pub fn from_manifest_json(
        manifest_json: &str,
        files: HashMap<String, Bytes>,
    ) -> Result<Self, CatalogError> {
        let manifest: BundledLibraryManifest = serde_json::from_str(manifest_json)
            .map_err(|err| CatalogError(format!("invalid bundled library manifest JSON: {err}")))?;
        Self::from_manifest_and_files(manifest, files)
    }

    /// Validates a parsed [`BundledLibraryManifest`] and verifies every
    /// declared asset and licence file against its pinned byte length and
    /// SHA-256 digest.
    pub fn from_manifest_and_files(
        manifest: BundledLibraryManifest,
        files: HashMap<String, Bytes>,
    ) -> Result<Self, CatalogError> {
        if manifest.schema_version != SUPPORTED_SCHEMA_VERSION {
            return Err(CatalogError(format!(
                "unsupported bundled library manifest schema_version {} (expected {SUPPORTED_SCHEMA_VERSION})",
                manifest.schema_version
            )));
        }
        if manifest.libraries.is_empty() {
            return Err(CatalogError(
                "bundled library manifest must declare at least one library".to_owned(),
            ));
        }

        let mut libraries = BTreeMap::new();
        let mut assets_by_key = HashMap::new();

        for lib in &manifest.libraries {
            if !is_safe_library_id(&lib.id) {
                return Err(CatalogError(format!("invalid library id `{}`", lib.id)));
            }
            if libraries.contains_key(&lib.id) {
                return Err(CatalogError(format!("duplicate library id `{}`", lib.id)));
            }
            if lib.name.trim().is_empty() {
                return Err(CatalogError(format!(
                    "library `{}` has empty display name",
                    lib.id
                )));
            }
            if !is_safe_version(&lib.version) {
                return Err(CatalogError(format!(
                    "library `{}` has invalid version `{}`",
                    lib.id, lib.version
                )));
            }
            if !is_https_url(&lib.homepage) {
                return Err(CatalogError(format!(
                    "library `{}` homepage `{}` must be an HTTPS URL",
                    lib.id, lib.homepage
                )));
            }
            if lib.upstream.package.trim().is_empty()
                || !is_https_url(&lib.upstream.tarball_url)
                || lib.upstream.tarball_bytes == 0
                || !is_valid_sha256_hex(&lib.upstream.tarball_sha256)
            {
                return Err(CatalogError(format!(
                    "library `{}` has invalid upstream tarball pin",
                    lib.id
                )));
            }
            if lib.license.spdx.trim().is_empty() || lib.license.attribution.trim().is_empty() {
                return Err(CatalogError(format!(
                    "library `{}` must declare non-empty licence SPDX and attribution",
                    lib.id
                )));
            }
            let lib_file_prefix = format!("{}/", lib.id);
            let lib_key_prefix = format!("{BUNDLED_LIB_PREFIX}{}/", lib.id);
            if !is_safe_rel_path(&lib.license.file)
                || !lib.license.file.starts_with(&lib_file_prefix)
                || !is_safe_rel_path(&lib.license.tarball_path)
                || !is_valid_sha256_hex(&lib.license.sha256)
                || lib.license.bytes == 0
            {
                return Err(CatalogError(format!(
                    "library `{}` has invalid licence file metadata",
                    lib.id
                )));
            }
            let license_bytes = files.get(&lib.license.file).cloned().ok_or_else(|| {
                CatalogError(format!(
                    "library `{}` is missing checked-in licence file `{}`",
                    lib.id, lib.license.file
                ))
            })?;
            verify_bytes(
                &lib.license.file,
                &license_bytes,
                lib.license.bytes,
                &lib.license.sha256,
            )?;

            if lib.assets.is_empty() {
                return Err(CatalogError(format!(
                    "library `{}` must declare at least one asset",
                    lib.id
                )));
            }

            let mut lib_keys = HashSet::new();
            for asset in &lib.assets {
                if !is_safe_rel_path(&asset.key) || !asset.key.starts_with(&lib_key_prefix) {
                    return Err(CatalogError(format!(
                        "asset key `{}` must lie under `{lib_key_prefix}`",
                        asset.key
                    )));
                }
                if assets_by_key.contains_key(&asset.key) {
                    return Err(CatalogError(format!(
                        "duplicate bundled asset key `{}`",
                        asset.key
                    )));
                }
                if !is_safe_rel_path(&asset.file)
                    || !asset.file.starts_with(&lib_file_prefix)
                    || !is_safe_rel_path(&asset.tarball_path)
                {
                    return Err(CatalogError(format!(
                        "asset `{}` has invalid file or tarball path",
                        asset.key
                    )));
                }
                if !is_valid_sha256_hex(&asset.sha256) || asset.bytes == 0 {
                    return Err(CatalogError(format!(
                        "asset `{}` has invalid byte length or SHA-256 pin",
                        asset.key
                    )));
                }
                if !VISUAL_ASSET_CONTENT_TYPES.contains(&asset.mime_type.as_str()) {
                    return Err(CatalogError(format!(
                        "asset `{}` has unsupported MIME type `{}`",
                        asset.key, asset.mime_type
                    )));
                }
                let asset_bytes = files.get(&asset.file).cloned().ok_or_else(|| {
                    CatalogError(format!(
                        "library `{}` is missing checked-in asset file `{}`",
                        lib.id, asset.file
                    ))
                })?;
                verify_bytes(&asset.key, &asset_bytes, asset.bytes, &asset.sha256)?;

                lib_keys.insert(asset.key.clone());
                assets_by_key.insert(
                    asset.key.clone(),
                    StoredLibraryAsset {
                        library_id: lib.id.clone(),
                        key: asset.key.clone(),
                        mime_type: asset.mime_type.clone(),
                        kind: asset.kind,
                        expected_bytes: asset.bytes,
                        expected_sha256: asset.sha256.clone(),
                        required_assets: asset.required_assets.clone(),
                        bytes: asset_bytes,
                    },
                );
            }

            if !lib_keys.contains(&lib.entrypoint) {
                return Err(CatalogError(format!(
                    "library `{}` entrypoint `{}` does not match any declared asset",
                    lib.id, lib.entrypoint
                )));
            }
            for asset in &lib.assets {
                for req in &asset.required_assets {
                    if !lib_keys.contains(req) {
                        return Err(CatalogError(format!(
                            "asset `{}` declares unknown companion asset `{req}`",
                            asset.key
                        )));
                    }
                }
            }

            let license_key = format!("{BUNDLED_LIB_PREFIX}{}", lib.license.file);
            if assets_by_key.contains_key(&license_key) {
                return Err(CatalogError(format!(
                    "licence key `{license_key}` collides with a runtime asset key"
                )));
            }

            libraries.insert(
                lib.id.clone(),
                StoredLibrary {
                    spec: lib.clone(),
                    license_key,
                    license_bytes,
                },
            );
        }

        Ok(Self {
            state: Arc::new(CatalogState::Ready(CatalogReady {
                manifest,
                libraries,
                assets_by_key,
            })),
        })
    }

    /// Returns a copy of this catalog where one asset's backing bytes are
    /// replaced without updating its manifest SHA-256 pin, so tests can verify
    /// that unverified dependencies are rejected at resolution time without
    /// network fallback.
    pub fn with_tampered_asset_for_tests(
        &self,
        asset_key: &str,
        tampered_bytes: Vec<u8>,
    ) -> Option<Self> {
        let CatalogState::Ready(ready) = self.state.as_ref() else {
            return None;
        };
        let mut assets_by_key = ready.assets_by_key.clone();
        let entry = assets_by_key.get_mut(asset_key)?;
        entry.bytes = Bytes::from(tampered_bytes);
        Some(Self {
            state: Arc::new(CatalogState::Ready(CatalogReady {
                manifest: ready.manifest.clone(),
                libraries: ready.libraries.clone(),
                assets_by_key,
            })),
        })
    }

    /// Builds a valid single-library catalog in memory (useful for simulating
    /// library upgrades across restarts in integration tests).
    pub fn single_script_library(
        id: &str,
        name: &str,
        version: &str,
        filename: &str,
        js_bytes: Vec<u8>,
        license_bytes: Vec<u8>,
    ) -> Result<Self, CatalogError> {
        let js_sha = sha256_hex(&js_bytes);
        let lic_sha = sha256_hex(&license_bytes);
        let key = format!("{BUNDLED_LIB_PREFIX}{id}/{filename}");
        let file = format!("{id}/{filename}");
        let lic_file = format!("{id}/LICENSE.md");
        let manifest = BundledLibraryManifest {
            schema_version: SUPPORTED_SCHEMA_VERSION,
            libraries: vec![BundledLibrarySpec {
                id: id.to_owned(),
                name: name.to_owned(),
                version: version.to_owned(),
                homepage: format!("https://example.invalid/{id}"),
                upstream: BundledLibraryUpstream {
                    package: id.to_owned(),
                    tarball_url: format!("https://registry.npmjs.org/{id}/-/{id}-{version}.tgz"),
                    tarball_bytes: (js_bytes.len() + license_bytes.len()) as u64,
                    tarball_sha256: js_sha.clone(),
                },
                license: BundledLibraryLicense {
                    spdx: "MIT".to_owned(),
                    attribution: format!("{name} contributors"),
                    tarball_path: "package/LICENSE.md".to_owned(),
                    file: lic_file.clone(),
                    bytes: license_bytes.len() as u64,
                    sha256: lic_sha,
                },
                entrypoint: key.clone(),
                assets: vec![BundledAssetSpec {
                    key,
                    file: file.clone(),
                    tarball_path: format!("package/dist/{filename}"),
                    mime_type: "application/javascript".to_owned(),
                    kind: BundledAssetKind::Script,
                    bytes: js_bytes.len() as u64,
                    sha256: js_sha,
                    required_assets: Vec::new(),
                }],
            }],
        };
        let mut files = HashMap::new();
        files.insert(file, Bytes::from(js_bytes));
        files.insert(lic_file, Bytes::from(license_bytes));
        Self::from_manifest_and_files(manifest, files)
    }

    /// Returns the checked-in manifest metadata when the catalog verified cleanly.
    pub fn manifest(&self) -> Option<&BundledLibraryManifest> {
        match self.state.as_ref() {
            CatalogState::Ready(ready) => Some(&ready.manifest),
            CatalogState::Failed(_) => None,
        }
    }

    /// Looks up a library's manifest specification by canonical `id`.
    pub fn library(&self, id: &str) -> Option<&BundledLibrarySpec> {
        match self.state.as_ref() {
            CatalogState::Ready(ready) => ready.libraries.get(id).map(|entry| &entry.spec),
            CatalogState::Failed(_) => None,
        }
    }

    /// Lists available canonical entrypoint references for actionable error
    /// messages.
    pub fn available_entrypoints(&self) -> Vec<&str> {
        match self.state.as_ref() {
            CatalogState::Ready(ready) => ready
                .libraries
                .values()
                .map(|lib| lib.spec.entrypoint.as_str())
                .collect(),
            CatalogState::Failed(_) => Vec::new(),
        }
    }

    /// Returns `true` when `reference` uses the explicit `shaman-lib:` scheme.
    pub fn has_shaman_lib_scheme(reference: &str) -> bool {
        let trimmed = reference.trim();
        trimmed
            .split_once(':')
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(SHAMAN_LIB_SCHEME))
    }

    /// Returns `true` when `reference` targets Shaman's bundled library
    /// namespace (`libs/...`, `./libs/...`, `/libs/...`, or `shaman-lib:...`).
    pub fn looks_like_bundled_reference(reference: &str) -> bool {
        if Self::has_shaman_lib_scheme(reference) {
            return true;
        }
        let stripped = strip_leading_relative_prefix(reference.trim());
        stripped.starts_with(BUNDLED_LIB_PREFIX) || stripped == "libs"
    }

    /// Returns `true` when `reference` names an asset or library declared in
    /// this catalog. Used for CSS `url(...)` outside `@font-face` so authored
    /// local images under a project's own `libs/` folder (e.g.
    /// `background: url(libs/bg.png)`) embed consistently with `<img src>` while
    /// known bundled library assets still resolve through the catalog.
    pub fn matches_known_bundled_asset(&self, reference: &str) -> bool {
        let CatalogState::Ready(ready) = self.state.as_ref() else {
            return false;
        };
        let Ok(canonical) = self.normalize_reference_to_key(ready, reference.trim()) else {
            return false;
        };
        ready.assets_by_key.contains_key(&canonical)
    }

    /// Normalizes a bundled library directory prefix (ending with `/`) such as
    /// `"./libs/three/addons/"` or `"shaman-lib://three/addons/"` to its
    /// canonical relative prefix (`"libs/three/addons/"`), verifying that the
    /// catalog passed integrity checks and declares at least one asset beneath
    /// that prefix without eagerly binding any assets.
    pub fn resolve_prefix(&self, reference: &str) -> Result<String, LibraryResolveError> {
        let trimmed = reference.trim();
        let ready = match self.state.as_ref() {
            CatalogState::Ready(ready) => ready,
            CatalogState::Failed(reason) => {
                return Err(LibraryResolveError::Unverified {
                    reference: trimmed.to_owned(),
                    detail: format!("bundled visual library catalog failed verification: {reason}"),
                });
            }
        };
        if !trimmed.ends_with('/') {
            return Err(LibraryResolveError::Unknown {
                reference: trimmed.to_owned(),
                detail: format!(
                    "bundled library prefix `{trimmed}` must end with `/`; available bundled \
                     libraries: {}",
                    self.format_available()
                ),
            });
        }
        let without_trailing = trimmed.trim_end_matches('/');
        let rel_after_libs = self.extract_rel_after_libs(trimmed, without_trailing, "prefix")?;

        let lib_id = rel_after_libs.split('/').next().unwrap_or_default();
        if !ready.libraries.contains_key(lib_id) {
            return Err(LibraryResolveError::Unknown {
                reference: trimmed.to_owned(),
                detail: format!(
                    "unknown bundled library `{lib_id}`; available bundled libraries: {}",
                    self.format_available()
                ),
            });
        }

        let canonical_prefix = format!("{BUNDLED_LIB_PREFIX}{rel_after_libs}/");
        if !ready
            .assets_by_key
            .keys()
            .any(|key| key.starts_with(&canonical_prefix))
        {
            return Err(LibraryResolveError::Unknown {
                reference: trimmed.to_owned(),
                detail: format!(
                    "bundled library prefix `{trimmed}` matches no declared assets; available \
                     bundled libraries: {}",
                    self.format_available()
                ),
            });
        }
        Ok(canonical_prefix)
    }

    /// Resolves a bundled library reference (`libs/<id>/<asset>`, `libs/<id>`,
    /// `shaman-lib://<id>`, or `shaman-lib://<id>/<asset>`) for `usage`,
    /// re-verifying SHA-256 integrity on every returned asset and returning
    /// only the requested asset, its declared companion `required_assets`, and
    /// its library's licence notice.
    pub fn resolve(
        &self,
        reference: &str,
        usage: BundledAssetUsage,
    ) -> Result<ResolvedBundledLibrary, LibraryResolveError> {
        let trimmed = reference.trim();
        let ready = match self.state.as_ref() {
            CatalogState::Ready(ready) => ready,
            CatalogState::Failed(reason) => {
                return Err(LibraryResolveError::Unverified {
                    reference: trimmed.to_owned(),
                    detail: format!("bundled visual library catalog failed verification: {reason}"),
                });
            }
        };
        let canonical_key = self.normalize_reference_to_key(ready, trimmed)?;

        let primary = ready.assets_by_key.get(&canonical_key).ok_or_else(|| {
            LibraryResolveError::Unknown {
                reference: trimmed.to_owned(),
                detail: format!(
                    "unknown bundled library asset `{trimmed}`; available bundled libraries: {}",
                    self.format_available()
                ),
            }
        })?;

        if !usage.accepts(primary.kind) {
            let detail = match (usage, primary.kind) {
                (BundledAssetUsage::Script, BundledAssetKind::Module) => format!(
                    "bundled asset `{canonical_key}` is an ES module and cannot be loaded as a \
                     classic script; load it via `<script type=\"module\">` or `<script \
                     type=\"importmap\">`"
                ),
                (BundledAssetUsage::Module, BundledAssetKind::Script) => format!(
                    "bundled asset `{canonical_key}` is a classic script and cannot be imported \
                     as an ES module; load it via `<script src=\"{canonical_key}\"></script>`"
                ),
                _ => format!(
                    "bundled asset `{canonical_key}` cannot be loaded as a {}",
                    usage.label()
                ),
            };
            return Err(LibraryResolveError::Unknown {
                reference: trimmed.to_owned(),
                detail,
            });
        }

        // Collect primary asset + any transitive `required_assets` (cycle-safe).
        let mut ordered_keys = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![canonical_key.clone()];
        while let Some(key) = stack.pop() {
            if !seen.insert(key.clone()) {
                continue;
            }
            ordered_keys.push(key.clone());
            if let Some(entry) = ready.assets_by_key.get(&key) {
                for companion in entry.required_assets.iter().rev() {
                    if !seen.contains(companion) {
                        stack.push(companion.clone());
                    }
                }
            }
        }

        let mut captured = Vec::with_capacity(ordered_keys.len() + 1);
        for key in ordered_keys {
            let entry =
                ready
                    .assets_by_key
                    .get(&key)
                    .ok_or_else(|| LibraryResolveError::Unverified {
                        reference: trimmed.to_owned(),
                        detail: format!("companion bundled asset `{key}` is missing from catalog"),
                    })?;
            verify_bytes(
                &entry.key,
                &entry.bytes,
                entry.expected_bytes,
                &entry.expected_sha256,
            )
            .map_err(|err| LibraryResolveError::Unverified {
                reference: trimmed.to_owned(),
                detail: err.0,
            })?;
            captured.push(CapturedVisualAsset {
                key: entry.key.clone(),
                content_hash: entry.expected_sha256.clone(),
                mime_type: entry.mime_type.clone(),
                bytes: entry.bytes.clone(),
                kind: CapturedAssetKind::BundledLibraryRuntime,
            });
        }

        // Bind the library's pinned licence notice so publication and offline
        // export preserve the exact attribution & licence of this version.
        let lib = ready.libraries.get(&primary.library_id).ok_or_else(|| {
            LibraryResolveError::Unverified {
                reference: trimmed.to_owned(),
                detail: format!("library `{}` metadata missing", primary.library_id),
            }
        })?;
        verify_bytes(
            &lib.license_key,
            &lib.license_bytes,
            lib.spec.license.bytes,
            &lib.spec.license.sha256,
        )
        .map_err(|err| LibraryResolveError::Unverified {
            reference: trimmed.to_owned(),
            detail: err.0,
        })?;
        captured.push(CapturedVisualAsset {
            key: lib.license_key.clone(),
            content_hash: lib.spec.license.sha256.clone(),
            mime_type: BUNDLED_LICENSE_MIME_TYPE.to_owned(),
            bytes: lib.license_bytes.clone(),
            kind: CapturedAssetKind::BundledLibraryLicense,
        });

        Ok(ResolvedBundledLibrary {
            canonical_key,
            assets: captured,
        })
    }

    fn extract_rel_after_libs<'a>(
        &self,
        original: &str,
        candidate: &'a str,
        noun: &str,
    ) -> Result<&'a str, LibraryResolveError> {
        if candidate.contains(['?', '#']) {
            return Err(LibraryResolveError::Unknown {
                reference: original.to_owned(),
                detail: format!(
                    "bundled library {noun} `{original}` must not include query strings or \
                     fragments; available bundled libraries: {}",
                    self.format_available()
                ),
            });
        }

        let rel_after_libs = if let Some((scheme, rest)) = candidate.split_once(':')
            && scheme.eq_ignore_ascii_case(SHAMAN_LIB_SCHEME)
        {
            let rest = rest.strip_prefix("//").unwrap_or(rest);
            rest.trim_start_matches('/')
        } else {
            let stripped = strip_leading_relative_prefix(candidate);
            stripped.strip_prefix(BUNDLED_LIB_PREFIX).ok_or_else(|| {
                LibraryResolveError::Unknown {
                    reference: original.to_owned(),
                    detail: format!(
                        "unknown bundled library {noun} `{original}`; available bundled libraries: {}",
                        self.format_available()
                    ),
                }
            })?
        };

        if rel_after_libs.is_empty() || !is_safe_rel_path(rel_after_libs) {
            return Err(LibraryResolveError::Unknown {
                reference: original.to_owned(),
                detail: format!(
                    "invalid bundled library {noun} `{original}`; available bundled libraries: {}",
                    self.format_available()
                ),
            });
        }

        Ok(rel_after_libs)
    }

    fn normalize_reference_to_key(
        &self,
        ready: &CatalogReady,
        trimmed: &str,
    ) -> Result<String, LibraryResolveError> {
        let rel_after_libs = self.extract_rel_after_libs(trimmed, trimmed, "reference")?;

        // Shorthand `libs/<id>` or `shaman-lib://<id>` resolves to the library's
        // canonical entrypoint.
        if !rel_after_libs.contains('/') {
            let lib = ready.libraries.get(rel_after_libs).ok_or_else(|| {
                LibraryResolveError::Unknown {
                    reference: trimmed.to_owned(),
                    detail: format!(
                        "unknown bundled library `{rel_after_libs}`; available bundled libraries: {}",
                        self.format_available()
                    ),
                }
            })?;
            return Ok(lib.spec.entrypoint.clone());
        }

        Ok(format!("{BUNDLED_LIB_PREFIX}{rel_after_libs}"))
    }

    fn format_available(&self) -> String {
        let entrypoints = self.available_entrypoints();
        if entrypoints.is_empty() {
            "(none)".to_owned()
        } else {
            entrypoints.join(", ")
        }
    }
}

fn strip_leading_relative_prefix(mut path: &str) -> &str {
    loop {
        if let Some(rest) = path.strip_prefix("./") {
            path = rest;
        } else if let Some(rest) = path.strip_prefix('/') {
            path = rest;
        } else {
            return path;
        }
    }
}

/// Computes the lowercase 64-character hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    sha256_bytes(bytes)
}

fn verify_bytes(
    label: &str,
    bytes: &[u8],
    expected_len: u64,
    expected_sha256: &str,
) -> Result<(), CatalogError> {
    if bytes.len() as u64 != expected_len {
        return Err(CatalogError(format!(
            "bundled asset `{label}` failed integrity check: expected {expected_len} bytes, found {}",
            bytes.len()
        )));
    }
    let actual_sha = sha256_hex(bytes);
    if actual_sha != expected_sha256 {
        return Err(CatalogError(format!(
            "bundled asset `{label}` failed SHA-256 verification: expected {expected_sha256}, found {actual_sha}"
        )));
    }
    Ok(())
}

fn is_safe_library_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
}

fn is_safe_version(version: &str) -> bool {
    let bytes = version.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}

fn is_https_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .is_some_and(|parsed| parsed.scheme() == "https" && parsed.host_str().is_some())
}

fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_safe_rel_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with(['/', '\\']) || path.contains(['\\', ':', '\0']) {
        return false;
    }
    path.split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_catalog_verifies_pinned_chartjs_manifest_sha256_and_license() {
        let catalog = BundledLibraryCatalog::bundled();
        let chart = catalog
            .library("chart.js")
            .expect("Chart.js must be bundled with the server");
        assert_eq!(chart.name, "Chart.js");
        assert!(!chart.version.is_empty());
        assert_eq!(chart.license.spdx, "MIT");
        assert!(chart.license.attribution.contains("Chart.js"));
        assert!(chart.upstream.tarball_url.starts_with("https://"));
        assert_eq!(chart.entrypoint, "libs/chart.js/chart.umd.min.js");

        // All equivalent reference spellings resolve to the same canonical key
        // and include both the verified runtime script and its pinned licence.
        for spelling in [
            "libs/chart.js/chart.umd.min.js",
            "./libs/chart.js/chart.umd.min.js",
            "/libs/chart.js/chart.umd.min.js",
            "libs/chart.js",
            "shaman-lib://chart.js",
            "shaman-lib://chart.js/chart.umd.min.js",
        ] {
            let resolved = catalog
                .resolve(spelling, BundledAssetUsage::Script)
                .unwrap_or_else(|err| panic!("expected `{spelling}` to resolve: {err:?}"));
            assert_eq!(resolved.canonical_key, "libs/chart.js/chart.umd.min.js");
            assert_eq!(resolved.assets.len(), 2);
            assert_eq!(resolved.assets[0].key, "libs/chart.js/chart.umd.min.js");
            assert_eq!(resolved.assets[0].mime_type, "application/javascript");
            assert_eq!(
                resolved.assets[0].kind,
                CapturedAssetKind::BundledLibraryRuntime
            );
            assert!(resolved.assets[0].bytes.len() > 100_000);
            assert_eq!(
                resolved.assets[0].content_hash,
                sha256_hex(&resolved.assets[0].bytes)
            );
            assert_eq!(resolved.assets[1].key, "libs/chart.js/LICENSE.md");
            assert_eq!(resolved.assets[1].mime_type, BUNDLED_LICENSE_MIME_TYPE);
            assert_eq!(
                resolved.assets[1].kind,
                CapturedAssetKind::BundledLibraryLicense
            );
            assert!(
                std::str::from_utf8(&resolved.assets[1].bytes)
                    .expect("UTF-8 licence")
                    .contains("MIT License")
            );
        }
    }

    /// The libraries come to megabytes, so the server's catalog reads them where
    /// the binary holds them, and a preview shares them in turn.
    #[test]
    fn bundled_assets_are_borrowed_from_the_binary() {
        let resolved = BundledLibraryCatalog::bundled()
            .resolve("libs/chart.js", BundledAssetUsage::Script)
            .expect("resolve Chart.js");
        for asset in &resolved.assets {
            let file = asset.key.strip_prefix(BUNDLED_LIB_PREFIX).unwrap();
            let (_, embedded) = embedded::EMBEDDED_VISUAL_LIB_FILES
                .iter()
                .find(|(rel, _)| *rel == file)
                .expect("the asset is embedded");
            assert_eq!(asset.bytes.as_ptr(), embedded.as_ptr(), "{file}");
        }
    }

    #[test]
    fn rejects_unknown_traversal_wrong_usage_and_unverified_assets() {
        let catalog = BundledLibraryCatalog::bundled();

        for bad in [
            "libs/unknown/foo.js",
            "shaman-lib://unbundled",
            "libs/chart.js/missing.js",
            "libs/chart.js/../secret.js",
            "libs/chart.js/chart.umd.min.js?v=1",
            "libs/chart.js/LICENSE.md",
            "libs/",
        ] {
            let err = catalog
                .resolve(bad, BundledAssetUsage::Script)
                .expect_err(&format!("expected `{bad}` to be rejected"));
            assert!(
                matches!(err, LibraryResolveError::Unknown { .. }),
                "expected Unknown for `{bad}`, got {err:?}"
            );
        }

        // Script asset cannot be loaded as a stylesheet.
        let wrong_usage = catalog
            .resolve("libs/chart.js/chart.umd.min.js", BundledAssetUsage::Style)
            .expect_err("script asset must not resolve as stylesheet");
        assert!(matches!(wrong_usage, LibraryResolveError::Unknown { .. }));

        // Tampered bytes fail SHA-256 verification without fallback.
        let tampered = catalog
            .with_tampered_asset_for_tests(
                "libs/chart.js/chart.umd.min.js",
                b"console.log('tampered');".to_vec(),
            )
            .expect("tamper chart.js");
        let unverified = tampered
            .resolve("libs/chart.js/chart.umd.min.js", BundledAssetUsage::Script)
            .expect_err("tampered asset must fail integrity verification");
        assert!(
            matches!(unverified, LibraryResolveError::Unverified { .. }),
            "expected Unverified, got {unverified:?}"
        );
    }

    #[test]
    fn resolves_companion_required_assets_for_multi_asset_libraries() {
        // Exercises the stylesheet + companion font pattern needed by KaTeX in #1235.
        let css = b"@font-face { src: url(fonts/demo.woff2); }".to_vec();
        let font = b"wOF2-fake-font-bytes".to_vec();
        let lic = b"MIT License".to_vec();
        let manifest = BundledLibraryManifest {
            schema_version: 1,
            libraries: vec![BundledLibrarySpec {
                id: "katex".to_owned(),
                name: "KaTeX".to_owned(),
                version: "0.16.0".to_owned(),
                homepage: "https://katex.org".to_owned(),
                upstream: BundledLibraryUpstream {
                    package: "katex".to_owned(),
                    tarball_url: "https://registry.npmjs.org/katex/-/katex-0.16.0.tgz".to_owned(),
                    tarball_bytes: 100,
                    tarball_sha256: sha256_hex(&css),
                },
                license: BundledLibraryLicense {
                    spdx: "MIT".to_owned(),
                    attribution: "KaTeX contributors".to_owned(),
                    tarball_path: "package/LICENSE".to_owned(),
                    file: "katex/LICENSE".to_owned(),
                    bytes: lic.len() as u64,
                    sha256: sha256_hex(&lic),
                },
                entrypoint: "libs/katex/katex.min.css".to_owned(),
                assets: vec![
                    BundledAssetSpec {
                        key: "libs/katex/katex.min.css".to_owned(),
                        file: "katex/katex.min.css".to_owned(),
                        tarball_path: "package/dist/katex.min.css".to_owned(),
                        mime_type: "text/css".to_owned(),
                        kind: BundledAssetKind::Style,
                        bytes: css.len() as u64,
                        sha256: sha256_hex(&css),
                        required_assets: vec!["libs/katex/fonts/demo.woff2".to_owned()],
                    },
                    BundledAssetSpec {
                        key: "libs/katex/fonts/demo.woff2".to_owned(),
                        file: "katex/fonts/demo.woff2".to_owned(),
                        tarball_path: "package/dist/fonts/demo.woff2".to_owned(),
                        mime_type: "font/woff2".to_owned(),
                        kind: BundledAssetKind::Font,
                        bytes: font.len() as u64,
                        sha256: sha256_hex(&font),
                        required_assets: vec![],
                    },
                ],
            }],
        };
        let mut files = HashMap::new();
        files.insert("katex/katex.min.css".to_owned(), Bytes::from(css));
        files.insert("katex/fonts/demo.woff2".to_owned(), Bytes::from(font));
        files.insert("katex/LICENSE".to_owned(), Bytes::from(lic));

        let catalog = BundledLibraryCatalog::from_manifest_and_files(manifest, files)
            .expect("multi-asset catalog verifies");
        let resolved = catalog
            .resolve("libs/katex/katex.min.css", BundledAssetUsage::Style)
            .expect("stylesheet resolves with companion font");
        let keys: Vec<&str> = resolved.assets.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "libs/katex/katex.min.css",
                "libs/katex/fonts/demo.woff2",
                "libs/katex/LICENSE",
            ]
        );
    }

    #[test]
    fn failed_catalog_fails_closed_without_panicking_and_rejects_unsupported_mime_types() {
        // Real embedded catalog must always verify cleanly.
        BundledLibraryCatalog::bundled()
            .verify_ready()
            .expect("compiled-in catalog must verify cleanly");

        // A failed catalog does not panic and refuses every bundled lookup as Unverified.
        let failed = BundledLibraryCatalog::failed("simulated CRLF corruption");
        assert!(failed.verify_ready().is_err());
        assert!(failed.manifest().is_none());
        assert!(failed.library("chart.js").is_none());
        assert!(failed.available_entrypoints().is_empty());
        let err = failed
            .resolve("libs/chart.js/chart.umd.min.js", BundledAssetUsage::Script)
            .expect_err("failed catalog must refuse bundled library lookups");
        assert!(
            matches!(err, LibraryResolveError::Unverified { .. }),
            "expected Unverified, got {err:?}"
        );

        // Manifest declaring a MIME type outside VISUAL_ASSET_CONTENT_TYPES is rejected.
        let payload = b"not-allowed".to_vec();
        let lic = b"MIT".to_vec();
        let manifest = BundledLibraryManifest {
            schema_version: 1,
            libraries: vec![BundledLibrarySpec {
                id: "bad-mime".to_owned(),
                name: "BadMime".to_owned(),
                version: "1.0.0".to_owned(),
                homepage: "https://example.invalid/bad-mime".to_owned(),
                upstream: BundledLibraryUpstream {
                    package: "bad-mime".to_owned(),
                    tarball_url: "https://registry.npmjs.org/bad-mime/-/bad-mime-1.0.0.tgz"
                        .to_owned(),
                    tarball_bytes: 100,
                    tarball_sha256: sha256_hex(&payload),
                },
                license: BundledLibraryLicense {
                    spdx: "MIT".to_owned(),
                    attribution: "Test".to_owned(),
                    tarball_path: "package/LICENSE".to_owned(),
                    file: "bad-mime/LICENSE".to_owned(),
                    bytes: lic.len() as u64,
                    sha256: sha256_hex(&lic),
                },
                entrypoint: "libs/bad-mime/app.exe".to_owned(),
                assets: vec![BundledAssetSpec {
                    key: "libs/bad-mime/app.exe".to_owned(),
                    file: "bad-mime/app.exe".to_owned(),
                    tarball_path: "package/app.exe".to_owned(),
                    mime_type: "application/x-msdownload".to_owned(),
                    kind: BundledAssetKind::Asset,
                    bytes: payload.len() as u64,
                    sha256: sha256_hex(&payload),
                    required_assets: vec![],
                }],
            }],
        };
        let mut files = HashMap::new();
        files.insert("bad-mime/app.exe".to_owned(), Bytes::from(payload));
        files.insert("bad-mime/LICENSE".to_owned(), Bytes::from(lic));
        let err = BundledLibraryCatalog::from_manifest_and_files(manifest, files)
            .expect_err("unsupported MIME type must be rejected");
        assert!(
            err.to_string().contains("unsupported MIME type"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bundled_catalog_includes_verified_motion_d3_lucide_three_and_katex() {
        let catalog = BundledLibraryCatalog::bundled();
        catalog
            .verify_ready()
            .expect("all six bundled visual libraries must verify cleanly");

        for (id, expected_name, expected_spdx, expected_entry, expected_usage) in [
            (
                "chart.js",
                "Chart.js",
                "MIT",
                "libs/chart.js/chart.umd.min.js",
                BundledAssetUsage::Script,
            ),
            (
                "motion",
                "Motion",
                "MIT",
                "libs/motion/motion.js",
                BundledAssetUsage::Script,
            ),
            (
                "d3",
                "D3",
                "ISC",
                "libs/d3/d3.min.js",
                BundledAssetUsage::Script,
            ),
            (
                "lucide",
                "Lucide",
                "ISC",
                "libs/lucide/lucide.min.js",
                BundledAssetUsage::Script,
            ),
            (
                "three",
                "Three.js",
                "MIT",
                "libs/three/three.module.js",
                BundledAssetUsage::Module,
            ),
            (
                "katex",
                "KaTeX",
                "MIT",
                "libs/katex/katex.min.js",
                BundledAssetUsage::Script,
            ),
        ] {
            let spec = catalog
                .library(id)
                .unwrap_or_else(|| panic!("expected bundled library `{id}`"));
            assert_eq!(spec.name, expected_name);
            assert_eq!(spec.license.spdx, expected_spdx);
            assert!(!spec.license.attribution.trim().is_empty());
            assert_eq!(spec.entrypoint, expected_entry);

            let resolved = catalog
                .resolve(&format!("shaman-lib://{id}"), expected_usage)
                .unwrap_or_else(|err| panic!("expected `shaman-lib://{id}` to resolve: {err:?}"));
            assert_eq!(resolved.canonical_key, expected_entry);
            assert!(
                resolved
                    .assets
                    .iter()
                    .any(|asset| asset.kind == CapturedAssetKind::BundledLibraryLicense),
                "library `{id}` must bind its pinned licence notice"
            );
        }

        // Classic script vs ES module usage mismatches are rejected with actionable guidance.
        let esm_as_script = catalog
            .resolve("shaman-lib://three", BundledAssetUsage::Script)
            .expect_err("ES module Three.js must not resolve as a classic script");
        assert!(
            matches!(
                &esm_as_script,
                LibraryResolveError::Unknown { detail, .. }
                    if detail.contains("ES module") && detail.contains("type=\"module\"")
            ),
            "unexpected error for ESM as classic script: {esm_as_script:?}"
        );
        let umd_as_module = catalog
            .resolve("shaman-lib://d3", BundledAssetUsage::Module)
            .expect_err("classic UMD D3 must not resolve as an ES module");
        assert!(
            matches!(
                &umd_as_module,
                LibraryResolveError::Unknown { detail, .. }
                    if detail.contains("classic script") && detail.contains("<script src=")
            ),
            "unexpected error for UMD as ES module: {umd_as_module:?}"
        );

        // Three.js entrypoint pulls its required core module (and NOT OrbitControls).
        let three = catalog
            .resolve("shaman-lib://three", BundledAssetUsage::Module)
            .expect("Three.js resolves");
        let three_keys: Vec<&str> = three.assets.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(
            three_keys,
            vec![
                "libs/three/three.module.js",
                "libs/three/three.core.js",
                "libs/three/LICENSE",
            ]
        );

        // Three.js OrbitControls transitively pulls three.module.js and three.core.js.
        let orbit = catalog
            .resolve(
                "libs/three/addons/controls/OrbitControls.js",
                BundledAssetUsage::Module,
            )
            .expect("OrbitControls resolves");
        let orbit_keys: Vec<&str> = orbit.assets.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(
            orbit_keys,
            vec![
                "libs/three/addons/controls/OrbitControls.js",
                "libs/three/three.module.js",
                "libs/three/three.core.js",
                "libs/three/LICENSE",
            ]
        );

        // KaTeX stylesheet pulls all 20 bundled WOFF2 fonts plus licence.
        let katex_css = catalog
            .resolve("shaman-lib://katex/katex.min.css", BundledAssetUsage::Style)
            .expect("KaTeX stylesheet resolves");
        assert_eq!(katex_css.canonical_key, "libs/katex/katex.min.css");
        let woff2_count = katex_css
            .assets
            .iter()
            .filter(|a| a.mime_type == "font/woff2" && a.key.ends_with(".woff2"))
            .count();
        assert_eq!(
            woff2_count, 20,
            "KaTeX stylesheet must bind all 20 WOFF2 fonts"
        );
        assert!(
            katex_css
                .assets
                .iter()
                .any(|a| a.key == "libs/katex/LICENSE" && a.mime_type == BUNDLED_LICENSE_MIME_TYPE)
        );

        // KaTeX auto-render ESM pulls katex.mjs companion module.
        let auto_render_mjs = catalog
            .resolve(
                "libs/katex/contrib/auto-render.mjs",
                BundledAssetUsage::Module,
            )
            .expect("KaTeX auto-render ESM resolves");
        let ar_keys: Vec<&str> = auto_render_mjs
            .assets
            .iter()
            .map(|a| a.key.as_str())
            .collect();
        assert_eq!(
            ar_keys,
            vec![
                "libs/katex/contrib/auto-render.mjs",
                "libs/katex/katex.mjs",
                "libs/katex/LICENSE",
            ]
        );

        // Prefix resolution validates known prefixes without binding assets and rejects bad ones.
        for good in [
            "./libs/three/addons/",
            "libs/three/addons/",
            "/libs/three/addons/",
            "shaman-lib://three/addons/",
        ] {
            assert_eq!(
                catalog
                    .resolve_prefix(good)
                    .unwrap_or_else(|e| panic!("expected `{good}` to resolve: {e:?}")),
                "libs/three/addons/"
            );
        }
        for bad in [
            "libs/three/addons",
            "libs/three/nonexistent/",
            "libs/unknown/",
            "libs/three/../secret/",
            "shaman-lib://three/addons/?v=1",
        ] {
            assert!(
                matches!(
                    catalog.resolve_prefix(bad),
                    Err(LibraryResolveError::Unknown { .. })
                ),
                "expected Unknown for `{bad}`"
            );
        }
        assert!(matches!(
            BundledLibraryCatalog::failed("corrupt").resolve_prefix("libs/three/addons/"),
            Err(LibraryResolveError::Unverified { .. })
        ));
    }
}

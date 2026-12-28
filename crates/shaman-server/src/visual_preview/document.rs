//! File-backed HTML document loading, caller scope bounding, local image
//! capture, and reference policy enforcement for `preview_visual` (`#1221`).
//!
//! Security boundaries enforced before any browser process runs:
//! 1. Accepts exactly one of inline HTML (up to 512 KiB) or an absolute HTML
//!    file path on the owning Server (up to 2 MiB, `.html`/`.htm`).
//! 2. Bounds every filesystem read — including canonicalized symlinks, parent
//!    traversals, and referenced local images — strictly to the caller's
//!    permitted scope ([`PreviewFileScope`]). When scope cannot be established,
//!    file paths and local image references are refused and inline assets are
//!    required.
//! 3. Captures permitted local PNG, JPEG, GIF, and WebP images (verified by
//!    magic bytes and header dimensions, up to 10 MiB each, 25 MiB complete
//!    document excluding bundled libraries) into content-addressed
//!    [`CapturedVisualAsset`] blobs and rewrites every captured reference to
//!    `assets/<content_hash>.<ext>` so zero original filesystem paths survive
//!    into the previewed or published document.
//! 4. Rejects arbitrary local references (scripts, stylesheets, frames, media,
//!    fonts, non-image files) and unapproved external scripts or styles
//!    (`<script src>`, `<link href>`, CSS `@import`).

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use bytes::Bytes;

use super::{
    CapturedAssetKind, CapturedVisualAsset, PreviewError,
    libraries::{BundledAssetUsage, BundledLibraryCatalog, LibraryResolveError},
    validation::{
        self, advance_past_html_comment, advance_past_tag_end, find_closing_tag, find_subslice,
        is_css_ident_char,
    },
};
use crate::{
    attachments::describe_picture,
    paths::{self, is_drive_relative, is_spelt_on_a_host, names_a_device},
    protocol::{MAX_PUBLISHED_VISUAL_BYTES, Session},
};

/// Maximum HTML file size in bytes (2 MiB, per spec #1211 / #1221).
pub const MAX_HTML_FILE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum individual embedded local image size in bytes (10 MiB, per spec
/// #1211 / #1221).
pub const MAX_EMBEDDED_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Maximum number of local image references processed in a single document so a
/// pathological file cannot amplify blocking preparation work unboundedly.
pub const MAX_LOCAL_IMAGE_REFERENCES: usize = 256;

/// Relative path prefix under which captured image assets are rewritten in the
/// document and served from memory by the preview browser.
pub const CAPTURED_ASSET_PREFIX: &str = "assets/";

/// Input document supplied to `preview_visual`: either an inline HTML string
/// or an absolute HTML file path on the owning Server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewInput {
    InlineHtml(String),
    HtmlFile(PathBuf),
}

/// Canonical filesystem boundary to which every file read for a
/// `preview_visual` call is confined (including resolved symlinks and embedded
/// local images).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewFileScope {
    /// Canonical root directory containing every permitted file (the Session's
    /// Worktree root when inside a Git checkout, or its Execution Directory
    /// outside source control).
    permitted_root: PathBuf,
    /// Canonical Execution Directory of the calling Session, used as the base
    /// directory when inline HTML references a relative local image. Always
    /// equal to or nested within `permitted_root`.
    execution_directory: PathBuf,
}

impl PreviewFileScope {
    /// Establishes the permitted file scope for `session` on the owning Server.
    ///
    /// Fails closed when the Session's Execution Directory is missing,
    /// unreadable, not a directory, replaced with a symlink, or a filesystem
    /// root, so callers fall back to inline HTML and inline assets.
    pub fn from_session(session: &Session) -> Result<Self, String> {
        let canonical_exec =
            validate_scope_directory(&session.execution_directory.path, "execution directory")?;
        let permitted_root = match session.checkout.as_ref() {
            Some(checkout) => match validate_scope_directory(&checkout.root, "worktree root") {
                Ok(canonical_checkout) if canonical_exec.starts_with(&canonical_checkout) => {
                    canonical_checkout
                }
                _ => canonical_exec.clone(),
            },
            None => canonical_exec.clone(),
        };
        Ok(Self {
            permitted_root,
            execution_directory: canonical_exec,
        })
    }

    /// Builds a scope rooted at a single directory (useful for tests and
    /// standalone callers outside a Git checkout).
    pub fn from_directory(directory: &Path) -> Result<Self, String> {
        let canonical = validate_scope_directory(directory, "execution directory")?;
        Ok(Self {
            permitted_root: canonical.clone(),
            execution_directory: canonical,
        })
    }

    /// Builds a scope where the Session works in `execution_directory` beneath
    /// a Worktree rooted at `permitted_root`.
    pub fn with_worktree(
        permitted_root: &Path,
        execution_directory: &Path,
    ) -> Result<Self, String> {
        let canonical_root = validate_scope_directory(permitted_root, "worktree root")?;
        let canonical_exec = validate_scope_directory(execution_directory, "execution directory")?;
        if !canonical_exec.starts_with(&canonical_root) {
            return Err(format!(
                "execution directory `{}` is not beneath worktree root `{}`",
                canonical_exec.display(),
                canonical_root.display()
            ));
        }
        Ok(Self {
            permitted_root: canonical_root,
            execution_directory: canonical_exec,
        })
    }

    pub fn permitted_root(&self) -> &Path {
        &self.permitted_root
    }

    pub fn execution_directory(&self) -> &Path {
        &self.execution_directory
    }
}

/// Self-contained HTML document and captured binary image assets ready for
/// isolated rendering and optional publication — independent of any original
/// files on disk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedPreviewDocument {
    pub html: String,
    pub assets: Vec<CapturedVisualAsset>,
}

/// Validates input parameters, loads file-backed HTML within `scope` when
/// requested, rejects viewport-height loops, arbitrary local references, and
/// unapproved external scripts/styles, resolves any requested bundled library
/// assets against the server's verified [`BundledLibraryCatalog`], and captures
/// every permitted local PNG/JPEG/GIF/WebP image into
/// [`PreparedPreviewDocument`].
pub fn prepare_preview_document(
    input: &PreviewInput,
    viewport_width: u32,
    scope: Result<&PreviewFileScope, &str>,
) -> Result<PreparedPreviewDocument, PreviewError> {
    prepare_preview_document_with_catalog(
        input,
        viewport_width,
        scope,
        BundledLibraryCatalog::bundled(),
    )
}

/// Like [`prepare_preview_document`], resolving bundled library references
/// against an explicit [`BundledLibraryCatalog`] (injectable for testing
/// library upgrades and unverified dependency rejection).
pub fn prepare_preview_document_with_catalog(
    input: &PreviewInput,
    viewport_width: u32,
    scope: Result<&PreviewFileScope, &str>,
    libraries: &BundledLibraryCatalog,
) -> Result<PreparedPreviewDocument, PreviewError> {
    let (raw_html, base_dir) = match input {
        PreviewInput::InlineHtml(html) => {
            validation::validate_inline_request(html, viewport_width)?;
            let base = scope.ok().map(|s| s.execution_directory().to_path_buf());
            (html.clone(), base)
        }
        PreviewInput::HtmlFile(path) => {
            validation::validate_viewport_width(viewport_width)?;
            let raw_str = path.to_str().ok_or_else(|| {
                PreviewError::InvalidInput(
                    "file_path must be a valid UTF-8 absolute path on the owning server."
                        .to_owned(),
                )
            })?;
            validate_requested_file_path(raw_str, path)?;

            let scope = scope.map_err(|reason| PreviewError::ScopeUnavailable {
                detail: reason.to_owned(),
            })?;

            let canonical_file = resolve_scoped_file(scope, path, raw_str)?;
            if !has_html_extension(path) || !has_html_extension(&canonical_file) {
                return Err(PreviewError::DisallowedReference {
                    reference: raw_str.to_owned(),
                    detail: "file_path must point to an .html or .htm file".to_owned(),
                });
            }

            let bytes = read_regular_file_bounded(
                &canonical_file,
                raw_str,
                MAX_HTML_FILE_BYTES,
                |actual| PreviewError::HtmlFileTooLarge {
                    bytes: actual,
                    limit: MAX_HTML_FILE_BYTES,
                },
            )?;

            let html = String::from_utf8(bytes).map_err(|_| {
                PreviewError::InvalidInput(format!(
                    "HTML file `{raw_str}` must be valid UTF-8 text."
                ))
            })?;
            if html.trim().is_empty() {
                return Err(PreviewError::InvalidInput(format!(
                    "HTML file `{raw_str}` is empty."
                )));
            }
            validation::reject_viewport_height_units(&html)?;
            let base = canonical_file.parent().map(Path::to_path_buf);
            (html, base)
        }
    };

    let mut capturer = AssetCapturer::new(scope, base_dir.as_deref(), raw_html.len(), libraries);
    let rewritten_html = rewrite_html_document(&raw_html, &mut capturer)?;

    let total_bytes = rewritten_html
        .len()
        .saturating_add(capturer.captured_bytes_total);
    if total_bytes > MAX_PUBLISHED_VISUAL_BYTES {
        return Err(PreviewError::DocumentTooLarge {
            bytes: total_bytes,
            limit: MAX_PUBLISHED_VISUAL_BYTES,
        });
    }

    Ok(PreparedPreviewDocument {
        html: rewritten_html,
        assets: capturer.assets,
    })
}

fn validate_scope_directory(path: &Path, label: &str) -> Result<PathBuf, String> {
    let Some(raw) = path.to_str() else {
        return Err(format!("{label} path is not valid UTF-8"));
    };
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(format!("{label} path is empty"));
    }
    if names_a_device(path) || is_drive_relative(path) {
        return Err(format!("{label} `{raw}` is not a regular local directory"));
    }
    if !path.is_absolute() {
        return Err(format!("{label} `{raw}` is not an absolute path"));
    }
    let symlink_meta = std::fs::symlink_metadata(path)
        .map_err(|error| format!("{label} `{}` cannot be inspected: {error}", path.display()))?;
    if symlink_meta.file_type().is_symlink() {
        return Err(format!(
            "{label} `{}` is a symbolic link and cannot establish a trusted scope",
            path.display()
        ));
    }
    if !symlink_meta.is_dir() {
        return Err(format!("{label} `{}` is not a directory", path.display()));
    }
    let canonical = paths::canonical(path)
        .map_err(|error| format!("{label} `{}` cannot be resolved: {error}", path.display()))?;
    if !canonical.is_dir() {
        return Err(format!(
            "{label} `{}` is not a directory",
            canonical.display()
        ));
    }
    if canonical.parent().is_none() {
        return Err(format!(
            "{label} `{}` is a filesystem root and cannot bound file reads",
            canonical.display()
        ));
    }
    Ok(canonical)
}

fn validate_requested_file_path(raw: &str, path: &Path) -> Result<(), PreviewError> {
    if raw.trim().is_empty() {
        return Err(PreviewError::InvalidInput(
            "file_path must be a non-empty absolute path to an HTML file on the owning server."
                .to_owned(),
        ));
    }
    if raw.contains('\0') {
        return Err(PreviewError::InvalidInput(
            "file_path must not contain NUL bytes.".to_owned(),
        ));
    }
    if is_spelt_on_a_host(raw) || names_a_device(path) {
        return Err(PreviewError::PathOutsideScope {
            reference: raw.to_owned(),
            detail: "network, UNC, verbatim, and device paths are not permitted".to_owned(),
        });
    }
    if raw.starts_with('~') || is_drive_relative(path) || !path.is_absolute() {
        return Err(PreviewError::InvalidInput(format!(
            "file_path must be an absolute path on the owning server; got `{raw}`."
        )));
    }
    Ok(())
}

fn has_html_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
}

/// Resolves `candidate` to its canonical path and verifies it lies strictly
/// inside `scope.permitted_root`.
///
/// When canonicalization fails (for example, missing file or broken symlink),
/// checks the deepest existing ancestor AND any trailing `..` climbs before
/// reporting missing/inaccessible so paths outside the permitted scope never
/// act as an existence or permission oracle.
fn resolve_scoped_file(
    scope: &PreviewFileScope,
    candidate: &Path,
    reference: &str,
) -> Result<PathBuf, PreviewError> {
    if let Some(raw) = candidate.to_str()
        && (raw.contains('\0') || is_spelt_on_a_host(raw))
    {
        return Err(PreviewError::PathOutsideScope {
            reference: reference.to_owned(),
            detail: "network, UNC, verbatim, and device paths are not permitted".to_owned(),
        });
    }
    if names_a_device(candidate) || is_drive_relative(candidate) {
        return Err(PreviewError::PathOutsideScope {
            reference: reference.to_owned(),
            detail: "device and drive-relative paths are not permitted".to_owned(),
        });
    }

    match paths::canonical(candidate) {
        Ok(canonical) => {
            if !canonical.starts_with(&scope.permitted_root) {
                return Err(PreviewError::PathOutsideScope {
                    reference: reference.to_owned(),
                    detail: "resolved path lies outside this session's permitted scope".to_owned(),
                });
            }
            Ok(canonical)
        }
        Err(error) => {
            // Check whether a broken symlink itself points outside scope.
            if let Ok(meta) = std::fs::symlink_metadata(candidate)
                && meta.file_type().is_symlink()
                && let Ok(target) = std::fs::read_link(candidate)
            {
                let resolved_target = if target.is_absolute() {
                    target
                } else {
                    candidate
                        .parent()
                        .unwrap_or_else(|| Path::new(""))
                        .join(target)
                };
                if !missing_path_stays_within_scope(&resolved_target, &scope.permitted_root) {
                    return Err(PreviewError::PathOutsideScope {
                        reference: reference.to_owned(),
                        detail: "symbolic link resolves outside this session's permitted scope"
                            .to_owned(),
                    });
                }
            }

            if !missing_path_stays_within_scope(candidate, &scope.permitted_root) {
                return Err(PreviewError::PathOutsideScope {
                    reference: reference.to_owned(),
                    detail: "path lies outside this session's permitted scope".to_owned(),
                });
            }

            Err(classify_io_error(reference, &error))
        }
    }
}

/// Returns `true` only if `candidate` (which failed direct canonicalization)
/// has an existing canonical ancestor inside `permitted_root` and its
/// remaining lexical suffix never climbs outside `permitted_root`.
fn missing_path_stays_within_scope(candidate: &Path, permitted_root: &Path) -> bool {
    let mut current = candidate;
    let mut suffix_components: Vec<Component<'_>> = Vec::new();
    loop {
        if let Ok(canon_ancestor) = paths::canonical(current) {
            if !canon_ancestor.starts_with(permitted_root) {
                return false;
            }
            // Replay the non-existent suffix components from `canon_ancestor`
            // so `missing_dir/../../outside` cannot escape `permitted_root`.
            let mut simulated = canon_ancestor;
            for component in suffix_components.into_iter().rev() {
                match component {
                    Component::CurDir => {}
                    Component::ParentDir => {
                        if !simulated.pop() || !simulated.starts_with(permitted_root) {
                            return false;
                        }
                    }
                    Component::Normal(part) => simulated.push(part),
                    Component::Prefix(_) | Component::RootDir => return false,
                }
            }
            return simulated.starts_with(permitted_root);
        }

        let Some(parent) = current.parent() else {
            return false;
        };
        if parent == current {
            return false;
        }
        if let Ok(rel) = current.strip_prefix(parent) {
            for comp in rel.components().rev() {
                suffix_components.push(comp);
            }
        }
        current = parent;
    }
}

fn classify_io_error(reference: &str, error: &io::Error) -> PreviewError {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return PreviewError::PathOutsideScope {
            reference: reference.to_owned(),
            detail: "path became a symbolic link while opening".to_owned(),
        };
    }
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::InvalidFilename => {
            PreviewError::MissingFile {
                reference: reference.to_owned(),
                detail: "file does not exist".to_owned(),
            }
        }
        io::ErrorKind::PermissionDenied => PreviewError::InaccessibleFile {
            reference: reference.to_owned(),
            detail: "permission denied".to_owned(),
        },
        _ => PreviewError::InaccessibleFile {
            reference: reference.to_owned(),
            detail: error.to_string(),
        },
    }
}

/// Opens a canonicalized path without following a final-component symlink or
/// blocking on a FIFO, verifies on the opened file handle that it is a regular
/// non-symlink file, and reads at most `limit` bytes.
///
/// OS-level TOCTOU protections enforced here:
/// - **Unix**: opens with `O_NONBLOCK | O_NOFOLLOW` so a symbolic link swapped
///   into place after canonicalization fails at `open(2)` with `ELOOP`, and a
///   FIFO fails the subsequent `fstat` `is_file()` check without blocking.
/// - **Windows**: opens with `FILE_FLAG_OPEN_REPARSE_POINT` so a symbolic link
///   swapped at the final component is opened as a reparse point rather than
///   followed, and is then refused by the handle's `file_type().is_symlink()`
///   and `is_file()` checks (while a swapped directory/junction fails `open`
///   without `FILE_FLAG_BACKUP_SEMANTICS`).
fn read_regular_file_bounded(
    canonical_path: &Path,
    reference: &str,
    limit: usize,
    too_large: impl Fn(usize) -> PreviewError,
) -> Result<Vec<u8>, PreviewError> {
    let file = open_nonblocking_nofollow(canonical_path)
        .map_err(|error| classify_io_error(reference, &error))?;
    let metadata = file
        .metadata()
        .map_err(|error| classify_io_error(reference, &error))?;
    if metadata.file_type().is_symlink() {
        return Err(PreviewError::PathOutsideScope {
            reference: reference.to_owned(),
            detail: "path became a symbolic link while opening".to_owned(),
        });
    }
    if !metadata.is_file() {
        return Err(PreviewError::InaccessibleFile {
            reference: reference.to_owned(),
            detail: "path is not a regular file".to_owned(),
        });
    }
    if metadata.len() > limit as u64 {
        let actual = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
        return Err(too_large(actual));
    }

    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0).min(limit));
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| classify_io_error(reference, &error))?;
    if bytes.len() > limit {
        return Err(too_large(bytes.len()));
    }
    Ok(bytes)
}

#[cfg(unix)]
fn open_nonblocking_nofollow(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(windows)]
fn open_nonblocking_nofollow(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
fn open_nonblocking_nofollow(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Stateful capturer deduplicating local image blobs by canonical path (before
/// reading/hashing) and by content hash, resolving requested bundled library
/// assets from the verified catalog without charging them against the 25 MiB
/// authored document allowance, and enforcing the 10 MiB per-image, 25 MiB
/// complete-authored-document, and [`MAX_LOCAL_IMAGE_REFERENCES`] budgets.
struct AssetCapturer<'a> {
    scope: Result<&'a PreviewFileScope, &'a str>,
    base_dir: Option<&'a Path>,
    libraries: &'a BundledLibraryCatalog,
    html_bytes: usize,
    captured_bytes_total: usize,
    references_processed: usize,
    by_canonical_path: HashMap<PathBuf, String>,
    by_hash: HashMap<String, String>,
    bundled_keys: HashSet<String>,
    import_map_exact: HashMap<String, String>,
    import_map_prefixes: Vec<(String, String)>,
    assets: Vec<CapturedVisualAsset>,
    #[cfg(test)]
    files_read: usize,
}

impl<'a> AssetCapturer<'a> {
    fn new(
        scope: Result<&'a PreviewFileScope, &'a str>,
        base_dir: Option<&'a Path>,
        html_bytes: usize,
        libraries: &'a BundledLibraryCatalog,
    ) -> Self {
        Self {
            scope,
            base_dir,
            libraries,
            html_bytes,
            captured_bytes_total: 0,
            references_processed: 0,
            by_canonical_path: HashMap::new(),
            by_hash: HashMap::new(),
            bundled_keys: HashSet::new(),
            import_map_exact: HashMap::new(),
            import_map_prefixes: Vec::new(),
            assets: Vec::new(),
            #[cfg(test)]
            files_read: 0,
        }
    }

    /// Resolves a bundled library reference against the verified catalog,
    /// binds only the requested asset (plus declared companion assets and the
    /// library's licence notice), and returns its canonical relative key
    /// (`libs/<library>/<asset>`). Bundled library bytes stay outside the
    /// 25 MiB authored document allowance.
    fn capture_bundled_library(
        &mut self,
        reference: &str,
        usage: BundledAssetUsage,
    ) -> Result<String, PreviewError> {
        let resolved = self
            .libraries
            .resolve(reference, usage)
            .map_err(|err| match err {
                LibraryResolveError::Unknown { reference, detail } => {
                    PreviewError::UnknownBundledLibrary { reference, detail }
                }
                LibraryResolveError::Unverified { reference, detail } => {
                    PreviewError::UnverifiedDependency { reference, detail }
                }
            })?;
        for asset in resolved.assets {
            if self.bundled_keys.insert(asset.key.clone()) {
                self.assets.push(asset);
            }
        }
        Ok(resolved.canonical_key)
    }

    /// Validates and normalizes a bundled library prefix (ending with `/`)
    /// declared in `<script type="importmap">` without eagerly binding any
    /// assets until a module actually imports a concrete key under that prefix.
    fn capture_bundled_prefix(&self, reference: &str) -> Result<String, PreviewError> {
        self.libraries
            .resolve_prefix(reference)
            .map_err(|err| match err {
                LibraryResolveError::Unknown { reference, detail } => {
                    PreviewError::UnknownBundledLibrary { reference, detail }
                }
                LibraryResolveError::Unverified { reference, detail } => {
                    PreviewError::UnverifiedDependency { reference, detail }
                }
            })
    }

    /// Resolves an ES module import specifier inside `<script type="module">`,
    /// honouring previously declared `<script type="importmap">` exact and
    /// longest-prefix mappings, rewriting direct bundled library references to
    /// valid relative `./libs/...` module URLs, and rejecting unapproved
    /// external, local, or unmapped bare specifiers pre-launch.
    fn resolve_module_specifier(
        &mut self,
        raw_specifier: &str,
    ) -> Result<Option<String>, PreviewError> {
        let trimmed = raw_specifier.trim();
        if trimmed.is_empty() {
            return Err(reject_script_reference(raw_specifier));
        }

        if self.import_map_exact.contains_key(trimmed) {
            return Ok(None);
        }

        if let Some((prefix, canonical_prefix)) = self
            .import_map_prefixes
            .iter()
            .filter(|(prefix, _)| trimmed.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .cloned()
        {
            let suffix = &trimmed[prefix.len()..];
            let candidate = format!("{canonical_prefix}{suffix}");
            self.capture_bundled_library(&candidate, BundledAssetUsage::Module)?;
            return Ok(None);
        }

        if BundledLibraryCatalog::looks_like_bundled_reference(trimmed) {
            let canonical = self.capture_bundled_library(trimmed, BundledAssetUsage::Module)?;
            let relative = format!("./{canonical}");
            return Ok((relative != raw_specifier).then_some(relative));
        }

        Err(reject_script_reference(trimmed))
    }

    /// Captures a local image reference (PNG, JPEG, GIF, or WebP) within the
    /// caller's permitted scope and returns its rewritten synthetic asset key
    /// (`assets/<content_hash>.<ext>`).
    fn capture_local_image(
        &mut self,
        reference: &str,
        url_kind: LocalUrlKind,
    ) -> Result<String, PreviewError> {
        self.references_processed = self.references_processed.saturating_add(1);
        if self.references_processed > MAX_LOCAL_IMAGE_REFERENCES {
            return Err(PreviewError::InvalidInput(format!(
                "HTML document contains more than {MAX_LOCAL_IMAGE_REFERENCES} local image \
                 references; reduce embedded image references or inline small icons as SVG."
            )));
        }

        let scope = self
            .scope
            .map_err(|reason| PreviewError::ScopeUnavailable {
                detail: format!("cannot read local image `{reference}` because {reason}"),
            })?;

        let candidates = resolve_local_reference_candidates(reference, url_kind, self.base_dir)?;
        let canonical = pick_scoped_image_candidate(scope, &candidates, reference)?;

        // Avoid re-reading or re-hashing the same canonical file on repeated references.
        if let Some(existing_key) = self.by_canonical_path.get(&canonical) {
            return Ok(existing_key.clone());
        }

        #[cfg(test)]
        {
            self.files_read += 1;
        }
        let bytes =
            read_regular_file_bounded(&canonical, reference, MAX_EMBEDDED_IMAGE_BYTES, |actual| {
                PreviewError::ImageTooLarge {
                    reference: reference.to_owned(),
                    bytes: actual,
                    limit: MAX_EMBEDDED_IMAGE_BYTES,
                }
            })?;

        let Some(descriptor) = describe_picture(&bytes) else {
            return Err(PreviewError::UnsupportedLocalAsset {
                reference: reference.to_owned(),
                detail: "file is not a valid PNG, JPEG, GIF, or WebP image".to_owned(),
            });
        };

        let content_hash = descriptor.id.as_str().to_owned();
        if let Some(existing_key) = self.by_hash.get(&content_hash) {
            let key = existing_key.clone();
            self.by_canonical_path.insert(canonical, key.clone());
            return Ok(key);
        }

        let projected_total = self
            .html_bytes
            .saturating_add(self.captured_bytes_total)
            .saturating_add(bytes.len());
        if projected_total > MAX_PUBLISHED_VISUAL_BYTES {
            return Err(PreviewError::DocumentTooLarge {
                bytes: projected_total,
                limit: MAX_PUBLISHED_VISUAL_BYTES,
            });
        }

        let ext = extension_for_image_mime(&descriptor.mime_type).ok_or_else(|| {
            PreviewError::UnsupportedLocalAsset {
                reference: reference.to_owned(),
                detail: format!("unsupported image MIME type `{}`", descriptor.mime_type),
            }
        })?;
        let key = format!("{CAPTURED_ASSET_PREFIX}{content_hash}.{ext}");
        self.captured_bytes_total = self.captured_bytes_total.saturating_add(bytes.len());
        self.by_hash.insert(content_hash.clone(), key.clone());
        self.by_canonical_path.insert(canonical, key.clone());
        self.assets.push(CapturedVisualAsset {
            key: key.clone(),
            content_hash,
            mime_type: descriptor.mime_type,
            bytes: Bytes::from(bytes),
            kind: CapturedAssetKind::EmbeddedImage,
        });
        Ok(key)
    }
}

fn extension_for_image_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UrlKind {
    EmptyOrFragment,
    Inline,
    External,
    Local(LocalUrlKind),
    OtherScheme,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LocalUrlKind {
    Path,
    FileUrl,
}

fn classify_url(raw: &str) -> UrlKind {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return UrlKind::EmptyOrFragment;
    }
    if trimmed.starts_with("//") {
        return UrlKind::External;
    }
    if let Some(scheme) = url_scheme(trimmed) {
        if scheme.eq_ignore_ascii_case("data") || scheme.eq_ignore_ascii_case("blob") {
            return UrlKind::Inline;
        }
        if scheme.eq_ignore_ascii_case("file") {
            return UrlKind::Local(LocalUrlKind::FileUrl);
        }
        if scheme.eq_ignore_ascii_case("http")
            || scheme.eq_ignore_ascii_case("https")
            || scheme.eq_ignore_ascii_case("ws")
            || scheme.eq_ignore_ascii_case("wss")
            || scheme.eq_ignore_ascii_case("ftp")
        {
            return UrlKind::External;
        }
        return UrlKind::OtherScheme;
    }
    UrlKind::Local(LocalUrlKind::Path)
}

fn url_scheme(text: &str) -> Option<&str> {
    let (scheme, _) = text.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    // A single ASCII letter followed by `:` is a Windows drive letter, not a URI scheme.
    (first.is_ascii_alphabetic()
        && scheme.len() > 1
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then_some(scheme)
}

fn resolve_local_reference_candidates(
    reference: &str,
    kind: LocalUrlKind,
    base_dir: Option<&Path>,
) -> Result<Vec<PathBuf>, PreviewError> {
    let trimmed = reference.trim();
    match kind {
        LocalUrlKind::FileUrl => {
            let rest = &trimmed[5..]; // strip "file:" (case-insensitive verified by classify_url)
            let Some(path_str) = parse_file_url_path(rest) else {
                return Err(PreviewError::PathOutsideScope {
                    reference: reference.to_owned(),
                    detail: "file URL names a remote host or malformed local path".to_owned(),
                });
            };
            if is_spelt_on_a_host(&path_str) || path_str.contains('\0') {
                return Err(PreviewError::PathOutsideScope {
                    reference: reference.to_owned(),
                    detail: "network, UNC, verbatim, and device paths are not permitted".to_owned(),
                });
            }
            let path = PathBuf::from(&path_str);
            if names_a_device(&path) || is_drive_relative(&path) {
                return Err(PreviewError::PathOutsideScope {
                    reference: reference.to_owned(),
                    detail: "device and drive-relative paths are not permitted".to_owned(),
                });
            }
            Ok(vec![path])
        }
        LocalUrlKind::Path => {
            let without_query = trimmed.split(['?', '#']).next().unwrap_or_default();
            if without_query.is_empty() {
                return Err(PreviewError::InvalidInput(format!(
                    "empty local asset reference `{reference}`"
                )));
            }
            if without_query.starts_with(r"\\") || is_spelt_on_a_host(without_query) {
                return Err(PreviewError::PathOutsideScope {
                    reference: reference.to_owned(),
                    detail: "network, UNC, verbatim, and device paths are not permitted".to_owned(),
                });
            }
            let mut spellings = vec![without_query.to_owned()];
            if without_query.contains('%')
                && let Some(decoded) = decode_percent_utf8_no_nul(without_query)
                && decoded != without_query
                && !decoded.starts_with(r"\\")
                && !is_spelt_on_a_host(&decoded)
            {
                spellings.push(decoded);
            }
            let mut out = Vec::with_capacity(spellings.len());
            for spelling in spellings {
                let path = Path::new(&spelling);
                if names_a_device(path) || is_drive_relative(path) {
                    return Err(PreviewError::PathOutsideScope {
                        reference: reference.to_owned(),
                        detail: "device and drive-relative paths are not permitted".to_owned(),
                    });
                }
                let joined = if path.is_absolute() {
                    path.to_path_buf()
                } else if let Some(base) = base_dir {
                    base.join(path)
                } else {
                    return Err(PreviewError::ScopeUnavailable {
                        detail: format!(
                            "cannot resolve relative asset `{reference}` without a base directory"
                        ),
                    });
                };
                if !out.contains(&joined) {
                    out.push(joined);
                }
            }
            Ok(out)
        }
    }
}

fn pick_scoped_image_candidate(
    scope: &PreviewFileScope,
    candidates: &[PathBuf],
    reference: &str,
) -> Result<PathBuf, PreviewError> {
    let mut first_error: Option<PreviewError> = None;
    for candidate in candidates {
        match resolve_scoped_file(scope, candidate, reference) {
            Ok(canonical) => return Ok(canonical),
            Err(error @ PreviewError::PathOutsideScope { .. }) => return Err(error),
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    Err(first_error.unwrap_or_else(|| PreviewError::MissingFile {
        reference: reference.to_owned(),
        detail: "file does not exist".to_owned(),
    }))
}

fn parse_file_url_path(rest: &str) -> Option<String> {
    let path = match rest.strip_prefix("//") {
        Some(authority_and_path) => {
            let slash = authority_and_path.find('/')?;
            let host = &authority_and_path[..slash];
            if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
                return None;
            }
            &authority_and_path[slash..]
        }
        None if rest.starts_with('/') => rest,
        None => return None,
    };
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let decoded = decode_percent_utf8_no_nul(path)?;
    Some(normalize_file_url_drive_path(decoded))
}

#[cfg(windows)]
fn normalize_file_url_drive_path(path: String) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        path[1..].to_owned()
    } else {
        path
    }
}

#[cfg(not(windows))]
fn normalize_file_url_drive_path(path: String) -> String {
    path
}

fn decode_percent_utf8_no_nul(text: &str) -> Option<String> {
    String::from_utf8(paths::percent_decoded(text))
        .ok()
        .filter(|s| !s.contains('\0'))
}

// ============================================================================
// HTML & CSS resource scanning and rewriting
// ============================================================================

pub(super) struct ParsedAttr<'a> {
    pub(super) name: &'a str,
    pub(super) raw_value: &'a str,
    /// Byte span of the entire attribute value (including quotes when quoted)
    /// relative to the `attrs` slice.
    pub(super) full_value_span: std::ops::Range<usize>,
    pub(super) quote: Option<u8>,
}

fn rewrite_html_document(
    html: &str,
    capturer: &mut AssetCapturer<'_>,
) -> Result<String, PreviewError> {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    let mut picture_depth = 0usize;

    while i < bytes.len() {
        let Some(rel_lt) = memchr_byte(&bytes[i..], b'<') else {
            out.push_str(&html[i..]);
            break;
        };
        let lt = i + rel_lt;
        out.push_str(&html[i..lt]);

        // HTML comment <!-- ... --> (including abrupt HTML5 closings
        // `<!-->`, `<!--->`, and `--!>`).
        if bytes[lt..].starts_with(b"<!--") {
            let end = advance_past_html_comment(bytes, lt);
            out.push_str(&html[lt..end]);
            i = end;
            continue;
        }

        let tag_start = lt + 1;
        if tag_start >= bytes.len() {
            out.push('<');
            break;
        }

        // Closing tag </...>
        if bytes[tag_start] == b'/' {
            let name_start = tag_start + 1;
            let mut name_end = name_start;
            while name_end < bytes.len()
                && (bytes[name_end].is_ascii_alphanumeric()
                    || matches!(bytes[name_end], b'-' | b':'))
            {
                name_end += 1;
            }
            if html[name_start..name_end].eq_ignore_ascii_case("picture") {
                picture_depth = picture_depth.saturating_sub(1);
            }
            let tag_close = advance_past_tag_end(bytes, name_end);
            out.push_str(&html[lt..tag_close]);
            i = tag_close;
            continue;
        }

        // Doctype / declaration / processing instruction <! ... > or <? ... >
        if matches!(bytes[tag_start], b'!' | b'?') {
            let tag_close = advance_past_tag_end(bytes, tag_start);
            out.push_str(&html[lt..tag_close]);
            i = tag_close;
            continue;
        }

        // Not a valid tag name start — treat `<` as literal text.
        if !bytes[tag_start].is_ascii_alphabetic() {
            out.push('<');
            i = tag_start;
            continue;
        }

        let mut name_end = tag_start;
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric() || matches!(bytes[name_end], b'-' | b':'))
        {
            name_end += 1;
        }
        let tag_name = &html[tag_start..name_end];
        let tag_close = advance_past_tag_end(bytes, name_end);
        let has_gt = tag_close > name_end && bytes[tag_close - 1] == b'>';
        let attrs_end = if has_gt { tag_close - 1 } else { tag_close };
        let tag_attrs = &html[name_end..attrs_end];
        let self_closing = tag_attrs.trim_end().ends_with('/');

        let rewritten_attrs =
            rewrite_tag_attributes(tag_name, tag_attrs, picture_depth > 0, capturer)?;
        out.push_str(&html[lt..name_end]);
        out.push_str(&rewritten_attrs);
        if has_gt {
            out.push('>');
        }

        if tag_name.eq_ignore_ascii_case("picture") && !self_closing {
            picture_depth += 1;
            i = tag_close;
            continue;
        }

        if tag_name.eq_ignore_ascii_case("style") && !self_closing {
            let body_start = tag_close;
            let body_end = find_closing_tag(html, body_start, "style").unwrap_or(html.len());
            let rewritten_css = rewrite_css(&html[body_start..body_end], capturer)?;
            out.push_str(&rewritten_css);
            if body_end < html.len() {
                let close_end = advance_past_tag_end(bytes, body_end + 2);
                out.push_str(&html[body_end..close_end]);
                i = close_end;
            } else {
                i = html.len();
            }
            continue;
        }

        if tag_name.eq_ignore_ascii_case("script") && !self_closing {
            let body_start = tag_close;
            let body_end = find_closing_tag(html, body_start, "script").unwrap_or(html.len());
            let body = &html[body_start..body_end];
            match classify_inline_script_kind(tag_attrs) {
                InlineScriptKind::ImportMap => {
                    let rewritten_map = rewrite_import_map(body, capturer)?;
                    out.push_str(&rewritten_map);
                }
                InlineScriptKind::Module => {
                    let rewritten_module = rewrite_es_module(body, capturer)?;
                    out.push_str(&rewritten_module);
                }
                InlineScriptKind::Classic => {
                    out.push_str(body);
                }
            }
            if body_end < html.len() {
                let close_end = advance_past_tag_end(bytes, body_end + 2);
                out.push_str(&html[body_end..close_end]);
                i = close_end;
            } else {
                i = html.len();
            }
            continue;
        }

        if (tag_name.eq_ignore_ascii_case("textarea") || tag_name.eq_ignore_ascii_case("title"))
            && !self_closing
        {
            let body_start = tag_close;
            let body_end = find_closing_tag(html, body_start, tag_name).unwrap_or(html.len());
            let end = if body_end < html.len() {
                advance_past_tag_end(bytes, body_end + 2)
            } else {
                html.len()
            };
            out.push_str(&html[body_start..end]);
            i = end;
            continue;
        }

        i = tag_close;
    }

    Ok(out)
}

pub(super) fn parse_tag_attributes(attrs: &str) -> Vec<ParsedAttr<'_>> {
    let bytes = attrs.as_bytes();
    let mut parsed = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let iter_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || matches!(bytes[i], b'/' | b'>'))
        {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            if i == iter_start {
                i += 1;
            }
            continue;
        }
        i += 1; // '='
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let full_start = i;
        let (raw_value, quote, full_end) = if matches!(bytes[i], b'"' | b'\'') {
            let quote = bytes[i];
            let val_start = i + 1;
            let mut end = val_start;
            while end < bytes.len() && bytes[end] != quote {
                end += 1;
            }
            let next = if end < bytes.len() { end + 1 } else { end };
            (&attrs[val_start..end], Some(quote), next)
        } else {
            let val_start = i;
            let mut end = val_start;
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b'>' {
                end += 1;
            }
            (&attrs[val_start..end], None, end)
        };
        i = full_end;

        parsed.push(ParsedAttr {
            name,
            raw_value,
            full_value_span: full_start..full_end,
            quote,
        });
    }

    parsed
}

fn rewrite_tag_attributes(
    tag_name: &str,
    attrs: &str,
    inside_picture: bool,
    capturer: &mut AssetCapturer<'_>,
) -> Result<String, PreviewError> {
    let parsed = parse_tag_attributes(attrs);
    if parsed.is_empty() {
        return Ok(attrs.to_owned());
    }

    let lower_tag = tag_name.to_ascii_lowercase();
    let link_rel = if lower_tag == "link" {
        parsed
            .iter()
            .find(|attr| attr.name.eq_ignore_ascii_case("rel"))
            .map(|attr| decode_html_entities(attr.raw_value).to_ascii_lowercase())
    } else {
        None
    };
    let script_type = if lower_tag == "script" {
        parsed
            .iter()
            .find(|attr| attr.name.eq_ignore_ascii_case("type"))
            .map(|attr| {
                decode_html_entities(attr.raw_value)
                    .trim()
                    .to_ascii_lowercase()
            })
    } else {
        None
    };

    let mut replacements: Vec<(std::ops::Range<usize>, String)> = Vec::new();

    for attr in &parsed {
        let lower_attr = attr.name.to_ascii_lowercase();
        let decoded = decode_html_entities(attr.raw_value);
        let trimmed = decoded.trim();

        // Inline `style="..."` attribute on any element.
        if lower_attr == "style" {
            let rewritten = rewrite_css(&decoded, capturer)?;
            if rewritten != decoded {
                replacements.push((
                    attr.full_value_span.clone(),
                    format_quoted_attr(&rewritten, attr.quote),
                ));
            }
            continue;
        }

        match (lower_tag.as_str(), lower_attr.as_str()) {
            ("script", "src" | "href" | "xlink:href") if !trimmed.is_empty() => {
                if BundledLibraryCatalog::looks_like_bundled_reference(trimmed) {
                    let usage = if script_type.as_deref() == Some("module") {
                        BundledAssetUsage::Module
                    } else {
                        BundledAssetUsage::Script
                    };
                    let canonical = capturer.capture_bundled_library(trimmed, usage)?;
                    if canonical != trimmed {
                        replacements.push((
                            attr.full_value_span.clone(),
                            format_quoted_attr(&canonical, attr.quote),
                        ));
                    }
                } else {
                    return Err(reject_script_reference(trimmed));
                }
            }
            ("link", "href") if !trimmed.is_empty() => {
                if BundledLibraryCatalog::looks_like_bundled_reference(trimmed) {
                    let rel_tokens: Vec<&str> = link_rel
                        .as_deref()
                        .unwrap_or_default()
                        .split_whitespace()
                        .collect();
                    let usage = if rel_tokens.contains(&"stylesheet") {
                        BundledAssetUsage::Style
                    } else if rel_tokens.contains(&"modulepreload") {
                        BundledAssetUsage::Module
                    } else {
                        return Err(PreviewError::DisallowedReference {
                            reference: trimmed.to_owned(),
                            detail: "bundled library `<link>` references must use \
                                     `rel=\"stylesheet\"` or `rel=\"modulepreload\"`"
                                .to_owned(),
                        });
                    };
                    let canonical = capturer.capture_bundled_library(trimmed, usage)?;
                    if canonical != trimmed {
                        replacements.push((
                            attr.full_value_span.clone(),
                            format_quoted_attr(&canonical, attr.quote),
                        ));
                    }
                } else {
                    check_link_reference(trimmed, link_rel.as_deref())?;
                }
            }
            ("base", "href") if !trimmed.is_empty() => {
                return Err(PreviewError::DisallowedReference {
                    reference: trimmed.to_owned(),
                    detail: "`<base href>` is not allowed in visual previews".to_owned(),
                });
            }
            ("iframe" | "embed", "src") if !trimmed.is_empty() => {
                return Err(PreviewError::DisallowedReference {
                    reference: trimmed.to_owned(),
                    detail: format!(
                        "`<{lower_tag} src>` references are not allowed in visual previews"
                    ),
                });
            }
            ("object", "data") if !trimmed.is_empty() => {
                return Err(PreviewError::DisallowedReference {
                    reference: trimmed.to_owned(),
                    detail: "`<object data>` references are not allowed in visual previews"
                        .to_owned(),
                });
            }
            ("audio" | "video" | "track", "src") if !trimmed.is_empty() => {
                if matches!(classify_url(trimmed), UrlKind::Local(_)) {
                    return Err(PreviewError::DisallowedReference {
                        reference: trimmed.to_owned(),
                        detail: format!(
                            "arbitrary local `<{lower_tag} src>` references are not allowed; only \
                             PNG, JPEG, GIF, and WebP local images may be embedded"
                        ),
                    });
                }
            }
            ("source", "src") if !trimmed.is_empty() => {
                if inside_picture {
                    if let Some(rewritten) = maybe_capture_image_url(trimmed, capturer)? {
                        replacements.push((
                            attr.full_value_span.clone(),
                            format_quoted_attr(&rewritten, attr.quote),
                        ));
                    }
                } else if matches!(classify_url(trimmed), UrlKind::Local(_)) {
                    return Err(PreviewError::DisallowedReference {
                        reference: trimmed.to_owned(),
                        detail: "arbitrary local `<source src>` references outside `<picture>` \
                                 are not allowed; only PNG, JPEG, GIF, and WebP local images may \
                                 be embedded"
                            .to_owned(),
                    });
                }
            }
            ("source", "srcset") if !trimmed.is_empty() => {
                if inside_picture {
                    let rewritten = rewrite_srcset(trimmed, capturer)?;
                    if rewritten != trimmed {
                        replacements.push((
                            attr.full_value_span.clone(),
                            format_quoted_attr(&rewritten, attr.quote),
                        ));
                    }
                } else {
                    reject_local_srcset(trimmed)?;
                }
            }
            ("img", "src") | ("video", "poster") | ("image" | "feimage", "href" | "xlink:href")
                if !trimmed.is_empty() =>
            {
                if let Some(rewritten) = maybe_capture_image_url(trimmed, capturer)? {
                    replacements.push((
                        attr.full_value_span.clone(),
                        format_quoted_attr(&rewritten, attr.quote),
                    ));
                }
            }
            ("img", "srcset") if !trimmed.is_empty() => {
                let rewritten = rewrite_srcset(trimmed, capturer)?;
                if rewritten != trimmed {
                    replacements.push((
                        attr.full_value_span.clone(),
                        format_quoted_attr(&rewritten, attr.quote),
                    ));
                }
            }
            _ => {}
        }
    }

    if replacements.is_empty() {
        return Ok(attrs.to_owned());
    }

    let mut out = String::with_capacity(attrs.len());
    let mut cursor = 0usize;
    for (span, replacement) in replacements {
        out.push_str(&attrs[cursor..span.start]);
        out.push_str(&replacement);
        cursor = span.end;
    }
    out.push_str(&attrs[cursor..]);
    Ok(out)
}

fn reject_script_reference(reference: &str) -> PreviewError {
    match classify_url(reference) {
        UrlKind::External => PreviewError::DisallowedReference {
            reference: reference.to_owned(),
            detail: "unapproved external script references are not allowed; inline your script \
                     inside `<script>...</script>` or use a bundled server library such as \
                     `libs/chart.js/chart.umd.min.js`"
                .to_owned(),
        },
        _ => PreviewError::DisallowedReference {
            reference: reference.to_owned(),
            detail: "arbitrary local or external script references are not allowed; inline your \
                     script inside `<script>...</script>` or use a bundled server library such as \
                     `libs/chart.js/chart.umd.min.js`"
                .to_owned(),
        },
    }
}

fn check_link_reference(reference: &str, rel: Option<&str>) -> Result<(), PreviewError> {
    let rel_tokens: Vec<&str> = rel.unwrap_or_default().split_whitespace().collect();
    let is_stylesheet = rel_tokens.contains(&"stylesheet");

    match classify_url(reference) {
        UrlKind::EmptyOrFragment => Ok(()),
        UrlKind::Inline if !is_stylesheet => Ok(()),
        UrlKind::External if is_stylesheet => Err(PreviewError::DisallowedReference {
            reference: reference.to_owned(),
            detail: "unapproved external stylesheet references are not allowed; inline your CSS \
                     inside `<style>...</style>` or use a bundled library stylesheet such as \
                     `libs/katex/katex.min.css`"
                .to_owned(),
        }),
        UrlKind::External => Err(PreviewError::DisallowedReference {
            reference: reference.to_owned(),
            detail: "unapproved external `<link>` resource references are not allowed".to_owned(),
        }),
        _ if is_stylesheet => Err(PreviewError::DisallowedReference {
            reference: reference.to_owned(),
            detail: "local stylesheet `<link>` references are not allowed; inline your CSS inside \
                     `<style>...</style>` or use a bundled library stylesheet such as \
                     `libs/katex/katex.min.css`"
                .to_owned(),
        }),
        _ => Err(PreviewError::DisallowedReference {
            reference: reference.to_owned(),
            detail: "arbitrary local `<link>` resource references are not allowed".to_owned(),
        }),
    }
}

fn maybe_capture_image_url(
    url: &str,
    capturer: &mut AssetCapturer<'_>,
) -> Result<Option<String>, PreviewError> {
    match classify_url(url) {
        UrlKind::Local(kind) => Ok(Some(capturer.capture_local_image(url, kind)?)),
        UrlKind::EmptyOrFragment | UrlKind::Inline | UrlKind::External | UrlKind::OtherScheme => {
            Ok(None)
        }
    }
}

/// Splits an HTML `srcset` attribute into `(url, optional_descriptor)` items
/// without breaking on commas inside `data:` URLs.
pub(super) fn split_srcset_candidates(srcset: &str) -> Vec<(&str, &str)> {
    let bytes = srcset.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        // Skip leading whitespace and stray commas.
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let url_start = i;
        let is_data_url = bytes
            .get(url_start..url_start + 5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"data:"));

        let mut url_end = url_start;
        if is_data_url {
            // In a `data:` URL, commas are part of the URL itself until whitespace.
            while url_end < bytes.len() && !bytes[url_end].is_ascii_whitespace() {
                url_end += 1;
            }
        } else {
            while url_end < bytes.len() && !bytes[url_end].is_ascii_whitespace() {
                if bytes[url_end] == b',' {
                    break;
                }
                url_end += 1;
            }
        }
        let url_slice = &srcset[url_start..url_end];
        let ended_with_comma = is_data_url && url_slice.ends_with(',');
        let url = url_slice.trim_end_matches(',');
        i = url_end;

        // If a comma terminated the URL directly, there is no descriptor.
        if ended_with_comma {
            if !url.is_empty() {
                out.push((url, ""));
            }
            continue;
        }
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
            if !url.is_empty() {
                out.push((url, ""));
            }
            continue;
        }

        // Skip whitespace before an optional descriptor (`1x`, `2x`, `400w`).
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let desc_start = i;
        while i < bytes.len() && bytes[i] != b',' {
            i += 1;
        }
        let desc = srcset[desc_start..i].trim();
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
        }
        if !url.is_empty() {
            out.push((url, desc));
        }
    }

    out
}

fn rewrite_srcset(srcset: &str, capturer: &mut AssetCapturer<'_>) -> Result<String, PreviewError> {
    let candidates = split_srcset_candidates(srcset);
    if candidates.is_empty() {
        return Ok(srcset.to_owned());
    }
    let mut changed = false;
    let mut rebuilt = Vec::with_capacity(candidates.len());
    for (url, desc) in candidates {
        let final_url = match maybe_capture_image_url(url, capturer)? {
            Some(rewritten) => {
                changed = true;
                rewritten
            }
            None => url.to_owned(),
        };
        if desc.is_empty() {
            rebuilt.push(final_url);
        } else {
            rebuilt.push(format!("{final_url} {desc}"));
        }
    }
    if changed {
        Ok(rebuilt.join(", "))
    } else {
        Ok(srcset.to_owned())
    }
}

fn reject_local_srcset(srcset: &str) -> Result<(), PreviewError> {
    for (url, _) in split_srcset_candidates(srcset) {
        if matches!(classify_url(url), UrlKind::Local(_)) {
            return Err(PreviewError::DisallowedReference {
                reference: url.to_owned(),
                detail: "arbitrary local `<source srcset>` references outside `<picture>` are not \
                         allowed; only PNG, JPEG, GIF, and WebP local images may be embedded"
                    .to_owned(),
            });
        }
    }
    Ok(())
}

/// Scans a CSS block (`<style>` body or inline `style="..."`) for `@import`,
/// `@font-face`, and `url(...)`, rejecting unapproved stylesheet imports and
/// local font/non-image references while capturing and rewriting permitted
/// local images to unquoted `url(assets/<hash>.<ext>)`.
fn rewrite_css(css: &str, capturer: &mut AssetCapturer<'_>) -> Result<String, PreviewError> {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0usize;
    let mut pending_font_face = false;
    let mut font_face_brace_depth: Option<usize> = None;
    let mut brace_depth = 0usize;

    while i < bytes.len() {
        // CSS comments /* ... */
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let end =
                find_subslice(&bytes[i + 2..], b"*/").map_or(bytes.len(), |pos| i + 2 + pos + 2);
            out.push_str(&css[i..end]);
            i = end;
            continue;
        }

        // Quoted strings "..." and '...'
        if matches!(bytes[i], b'"' | b'\'') {
            let (end, _) = advance_past_css_string(css, i);
            out.push_str(&css[i..end]);
            i = end;
            continue;
        }

        // Track brace depth for `@font-face { ... }`.
        if bytes[i] == b'{' {
            brace_depth += 1;
            if pending_font_face {
                pending_font_face = false;
                font_face_brace_depth = Some(brace_depth);
            }
            out.push('{');
            i += 1;
            continue;
        }
        if bytes[i] == b'}' {
            if font_face_brace_depth == Some(brace_depth) {
                font_face_brace_depth = None;
            }
            brace_depth = brace_depth.saturating_sub(1);
            out.push('}');
            i += 1;
            continue;
        }
        if bytes[i] == b';' {
            pending_font_face = false;
            out.push(';');
            i += 1;
            continue;
        }

        // At-rules: `@import` and `@font-face`
        if bytes[i] == b'@' && (i == 0 || !is_css_ident_char(bytes[i - 1])) {
            let rule_start = i + 1;
            let mut rule_end = rule_start;
            while rule_end < bytes.len() && is_css_ident_char(bytes[rule_end]) {
                rule_end += 1;
            }
            let rule_name = &css[rule_start..rule_end];
            if rule_name.eq_ignore_ascii_case("import") {
                if let Some((target, target_start, target_end)) =
                    extract_css_import_target_span(css, rule_end)
                    && BundledLibraryCatalog::looks_like_bundled_reference(&target)
                {
                    let canonical =
                        capturer.capture_bundled_library(&target, BundledAssetUsage::Style)?;
                    out.push_str(&css[i..target_start]);
                    out.push_str("url(");
                    out.push_str(&canonical);
                    out.push(')');
                    i = target_end;
                    continue;
                }
                let target = extract_css_import_target_span(css, rule_end).map(|(t, _, _)| t);
                let reference = target.unwrap_or_else(|| "@import".to_owned());
                return Err(match classify_url(&reference) {
                    UrlKind::External => PreviewError::DisallowedReference {
                        reference,
                        detail: "unapproved external CSS `@import` stylesheets are not allowed; \
                                 inline your CSS inside `<style>...</style>` instead"
                            .to_owned(),
                    },
                    _ => PreviewError::DisallowedReference {
                        reference,
                        detail: "CSS `@import` stylesheet references are not allowed; inline your \
                                 CSS inside `<style>...</style>` instead"
                            .to_owned(),
                    },
                });
            }
            if rule_name.eq_ignore_ascii_case("font-face") {
                pending_font_face = true;
            }
            out.push_str(&css[i..rule_end]);
            i = rule_end;
            continue;
        }

        // `url(...)`
        if i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
            && (i == 0 || !is_css_ident_char(bytes[i - 1]))
        {
            let (raw_url, end_after_paren) = parse_css_url(css, i);
            let trimmed = raw_url.trim();
            let in_font_face = font_face_brace_depth.is_some();

            // Route explicit `shaman-lib:` references, `@font-face` bundled
            // library lookups, and known bundled library assets through the
            // bundled catalog. Plain relative `url(libs/bg.png)` outside
            // `@font-face` falls through to normal local-image capture so
            // authored images under a project's own `libs/` directory work
            // consistently with `<img src="libs/bg.png">`.
            let use_bundled = BundledLibraryCatalog::has_shaman_lib_scheme(trimmed)
                || (in_font_face && BundledLibraryCatalog::looks_like_bundled_reference(trimmed))
                || (!in_font_face && capturer.libraries.matches_known_bundled_asset(trimmed));
            if use_bundled {
                let usage = if in_font_face {
                    BundledAssetUsage::Font
                } else {
                    BundledAssetUsage::Asset
                };
                let canonical = capturer.capture_bundled_library(trimmed, usage)?;
                out.push_str("url(");
                out.push_str(&canonical);
                out.push(')');
                i = end_after_paren;
                continue;
            }

            match classify_url(trimmed) {
                UrlKind::Local(kind) => {
                    if in_font_face {
                        return Err(PreviewError::DisallowedReference {
                            reference: trimmed.to_owned(),
                            detail: "local `@font-face` font references are not allowed; inline \
                                     fonts as `data:` URLs or use system fonts"
                                .to_owned(),
                        });
                    }
                    let rewritten_key = capturer.capture_local_image(trimmed, kind)?;
                    out.push_str("url(");
                    out.push_str(&rewritten_key);
                    out.push(')');
                }
                UrlKind::External if in_font_face => {
                    return Err(PreviewError::DisallowedReference {
                        reference: trimmed.to_owned(),
                        detail:
                            "unapproved external `@font-face` font references are not allowed; \
                                 inline fonts as `data:` URLs or use system fonts"
                                .to_owned(),
                    });
                }
                _ => {
                    out.push_str(&css[i..end_after_paren]);
                }
            }
            i = end_after_paren;
            continue;
        }

        // Copy one full UTF-8 character.
        let ch = css[i..].chars().next().expect("valid UTF-8 slice");
        out.push(ch);
        i += ch.len_utf8();
    }

    Ok(out)
}

pub(super) fn extract_css_import_target_span(
    css: &str,
    mut i: usize,
) -> Option<(String, usize, usize)> {
    let bytes = css.as_bytes();
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i = find_subslice(&bytes[i + 2..], b"*/").map_or(bytes.len(), |pos| i + 2 + pos + 2);
            continue;
        }
        break;
    }
    if i >= bytes.len() {
        return None;
    }
    if matches!(bytes[i], b'"' | b'\'') {
        let (end, closed) = advance_past_css_string(css, i);
        let inner = if closed {
            &css[i + 1..end - 1]
        } else {
            &css[i + 1..end]
        };
        return Some((unescape_css_string(inner), i, end));
    }
    if i + 4 <= bytes.len() && bytes[i..i + 4].eq_ignore_ascii_case(b"url(") {
        let (url, end) = parse_css_url(css, i);
        return Some((url, i, end));
    }
    None
}

pub(super) fn parse_css_url(css: &str, url_start: usize) -> (String, usize) {
    let bytes = css.as_bytes();
    let mut i = url_start + 4; // after "url("
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return (String::new(), bytes.len());
    }
    if matches!(bytes[i], b'"' | b'\'') {
        let (str_end, closed) = advance_past_css_string(css, i);
        let inner = if closed {
            &css[i + 1..str_end - 1]
        } else {
            &css[i + 1..str_end]
        };
        let mut close = str_end;
        while close < bytes.len() && bytes[close] != b')' {
            close += 1;
        }
        let after = if close < bytes.len() {
            close + 1
        } else {
            close
        };
        (unescape_css_string(inner), after)
    } else {
        let start = i;
        while i < bytes.len() && bytes[i] != b')' {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let escaped_len = css[i + 1..].chars().next().map_or(0, char::len_utf8);
                i += 1 + escaped_len;
            } else {
                let ch_len = css[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
        }
        let raw = css[start..i].trim();
        let after = if i < bytes.len() { i + 1 } else { i };
        (unescape_css_string(raw), after)
    }
}

pub(super) fn advance_past_css_string(css: &str, start: usize) -> (usize, bool) {
    let bytes = css.as_bytes();
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let escaped_len = css[i + 1..].chars().next().map_or(0, char::len_utf8);
            i += 1 + escaped_len;
            continue;
        }
        if bytes[i] == quote {
            return (i + 1, true);
        }
        let ch_len = css[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    (bytes.len(), false)
}

fn unescape_css_string(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(&next) = chars.peek() {
                if next.is_ascii_hexdigit() {
                    let mut hex = String::new();
                    for _ in 0..6 {
                        if let Some(&h) = chars.peek()
                            && h.is_ascii_hexdigit()
                        {
                            hex.push(h);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    if let Some(&ws) = chars.peek()
                        && ws.is_ascii_whitespace()
                    {
                        chars.next();
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16)
                        && let Some(decoded) = char::from_u32(code)
                    {
                        out.push(decoded);
                    }
                } else {
                    out.push(next);
                    chars.next();
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn format_quoted_attr(value: &str, original_quote: Option<u8>) -> String {
    match original_quote {
        Some(b'\'') if !value.contains('\'') => format!("'{value}'"),
        Some(b'"') if !value.contains('"') => format!("\"{value}\""),
        _ => {
            let escaped = value.replace('"', "&quot;");
            format!("\"{escaped}\"")
        }
    }
}

/// Decodes common named and numeric HTML character references so obfuscated
/// URLs like `&#104;ttps://...` or `..&#x2f;secret` cannot bypass validation.
pub(super) fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';').filter(|&pos| pos > 0 && pos <= 10) {
            let entity = &after_amp[..semi];
            if let Some(decoded) = decode_single_entity(entity) {
                out.push(decoded);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        let code = u32::from_str_radix(hex, 16).ok()?;
        return char::from_u32(code);
    }
    if let Some(dec) = entity.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        return char::from_u32(code);
    }
    match entity {
        "amp" | "AMP" => Some('&'),
        "lt" | "LT" => Some('<'),
        "gt" | "GT" => Some('>'),
        "quot" | "QUOT" => Some('"'),
        "apos" => Some('\''),
        "colon" => Some(':'),
        "sol" => Some('/'),
        "bsol" => Some('\\'),
        "period" => Some('.'),
        _ => None,
    }
}

fn memchr_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().position(|&b| b == needle)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum InlineScriptKind {
    Classic,
    Module,
    ImportMap,
}

pub(super) fn classify_inline_script_kind(attrs: &str) -> InlineScriptKind {
    let parsed = parse_tag_attributes(attrs);
    let has_src = parsed.iter().any(|attr| {
        (attr.name.eq_ignore_ascii_case("src")
            || attr.name.eq_ignore_ascii_case("href")
            || attr.name.eq_ignore_ascii_case("xlink:href"))
            && !attr.raw_value.trim().is_empty()
    });
    if has_src {
        return InlineScriptKind::Classic;
    }
    let script_type = parsed
        .iter()
        .find(|attr| attr.name.eq_ignore_ascii_case("type"))
        .map(|attr| {
            decode_html_entities(attr.raw_value)
                .trim()
                .to_ascii_lowercase()
        });
    match script_type.as_deref() {
        Some("module") => InlineScriptKind::Module,
        Some("importmap") => InlineScriptKind::ImportMap,
        _ => InlineScriptKind::Classic,
    }
}

fn rewrite_import_map(
    body: &str,
    capturer: &mut AssetCapturer<'_>,
) -> Result<String, PreviewError> {
    let mut parsed: serde_json::Value = serde_json::from_str(body).map_err(|err| {
        PreviewError::InvalidInput(format!("invalid `<script type=\"importmap\">` JSON: {err}"))
    })?;
    let Some(root) = parsed.as_object_mut() else {
        return Err(PreviewError::InvalidInput(
            "`<script type=\"importmap\">` must contain a JSON object.".to_owned(),
        ));
    };

    if let Some(imports_val) = root.get_mut("imports") {
        let Some(imports_map) = imports_val.as_object_mut() else {
            return Err(PreviewError::InvalidInput(
                "`<script type=\"importmap\">` `imports` field must be a JSON object.".to_owned(),
            ));
        };
        rewrite_import_map_entries(imports_map, true, capturer)?;
    }

    if let Some(scopes_val) = root.get_mut("scopes") {
        let Some(scopes_map) = scopes_val.as_object_mut() else {
            return Err(PreviewError::InvalidInput(
                "`<script type=\"importmap\">` `scopes` field must be a JSON object.".to_owned(),
            ));
        };
        for (scope_key, scope_entries_val) in scopes_map.iter_mut() {
            let Some(scope_entries) = scope_entries_val.as_object_mut() else {
                return Err(PreviewError::InvalidInput(format!(
                    "`<script type=\"importmap\">` scope `{scope_key}` must map to a JSON object."
                )));
            };
            rewrite_import_map_entries(scope_entries, false, capturer)?;
        }
    }

    let serialized = serde_json::to_string(&parsed).map_err(|err| {
        PreviewError::InvalidInput(format!(
            "could not serialize `<script type=\"importmap\">`: {err}"
        ))
    })?;
    Ok(serialized.replace("</", "<\\/"))
}

fn rewrite_import_map_entries(
    entries: &mut serde_json::Map<String, serde_json::Value>,
    record_top_level: bool,
    capturer: &mut AssetCapturer<'_>,
) -> Result<(), PreviewError> {
    for (specifier, target_val) in entries.iter_mut() {
        let Some(target) = target_val.as_str() else {
            return Err(PreviewError::InvalidInput(format!(
                "`<script type=\"importmap\">` entry `{specifier}` must map to a string URL."
            )));
        };
        let trimmed = target.trim();
        if !BundledLibraryCatalog::looks_like_bundled_reference(trimmed) {
            return Err(reject_script_reference(trimmed));
        }

        if specifier.ends_with('/') && trimmed.ends_with('/') {
            let canonical_prefix = capturer.capture_bundled_prefix(trimmed)?;
            *target_val = serde_json::Value::String(format!("./{canonical_prefix}"));
            if record_top_level {
                capturer
                    .import_map_prefixes
                    .push((specifier.clone(), canonical_prefix));
            }
        } else {
            let canonical = capturer.capture_bundled_library(trimmed, BundledAssetUsage::Module)?;
            *target_val = serde_json::Value::String(format!("./{canonical}"));
            if record_top_level {
                capturer
                    .import_map_exact
                    .insert(specifier.clone(), canonical);
            }
        }
    }
    Ok(())
}

/// Scans an inline `<script type="module">` body for static `import`, static
/// `export ... from`, and static-literal dynamic `import(...)` specifiers while
/// skipping JS comments, string literals, template literals, and regex literals.
fn rewrite_es_module(js: &str, capturer: &mut AssetCapturer<'_>) -> Result<String, PreviewError> {
    rewrite_es_module_specifiers(js, |spec| capturer.resolve_module_specifier(spec))
}

/// Scans an ES module body for static `import`, static `export ... from`, and
/// static-literal dynamic `import(...)` specifiers while skipping JS comments,
/// string literals, template literals, and regex literals, rewriting any
/// specifier for which `resolve` returns `Ok(Some(replacement))`.
pub(super) fn rewrite_es_module_specifiers<E>(
    js: &str,
    mut resolve: impl FnMut(&str) -> Result<Option<String>, E>,
) -> Result<String, E> {
    let bytes = js.as_bytes();
    let mut replacements: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut i = 0usize;
    let mut prev_sig: Option<u8> = None;
    let mut prev_ident_allows_regex = true;

    while i < bytes.len() {
        let b = bytes[i];

        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // Line comment `// ...`
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i = skip_js_line_comment(bytes, i);
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_js_block_comment(bytes, i);
            continue;
        }

        // String literal `'...'` or `"..."`
        if matches!(b, b'\'' | b'"') {
            i = skip_js_string(js, i).0;
            prev_sig = Some(b);
            prev_ident_allows_regex = false;
            continue;
        }

        // Template literal `` `...` ``
        if b == b'`' {
            i = skip_js_template_literal(js, i);
            prev_sig = Some(b'`');
            prev_ident_allows_regex = false;
            continue;
        }

        // Regex literal `/.../` when preceded by an expression-starting token.
        if b == b'/'
            && (prev_ident_allows_regex
                || matches!(
                    prev_sig,
                    None | Some(
                        b'(' | b'['
                            | b'{'
                            | b','
                            | b';'
                            | b':'
                            | b'='
                            | b'!'
                            | b'&'
                            | b'|'
                            | b'?'
                            | b'+'
                            | b'-'
                            | b'*'
                            | b'%'
                            | b'^'
                            | b'~'
                            | b'<'
                            | b'>'
                    )
                ))
        {
            i = skip_js_regex_literal(js, i);
            prev_sig = Some(b'/');
            prev_ident_allows_regex = false;
            continue;
        }

        // Identifier / keyword
        if is_js_ident_start(b) {
            let ident_start = i;
            i += 1;
            while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &js[ident_start..i];
            let preceded_by_dot = prev_sig == Some(b'.');

            if !preceded_by_dot && ident == "import" {
                let after_ws = skip_js_ws_and_comments(bytes, i);
                if after_ws < bytes.len() {
                    if bytes[after_ws] == b'.' {
                        // `import.meta`
                    } else if bytes[after_ws] == b'(' {
                        // Dynamic `import('...')`
                        let arg_start = skip_js_ws_and_comments(bytes, after_ws + 1);
                        if arg_start < bytes.len() && matches!(bytes[arg_start], b'\'' | b'"') {
                            let (str_end, quote, raw_spec) = parse_js_string(js, arg_start);
                            let after_str = skip_js_ws_and_comments(bytes, str_end);
                            if after_str < bytes.len() && matches!(bytes[after_str], b')' | b',') {
                                if let Some(rewritten) = resolve(&raw_spec)? {
                                    replacements.push((
                                        arg_start..str_end,
                                        format_js_string(&rewritten, quote),
                                    ));
                                }
                                i = str_end;
                                prev_sig = Some(quote);
                                prev_ident_allows_regex = false;
                                continue;
                            }
                        }
                    } else if matches!(bytes[after_ws], b'\'' | b'"') {
                        // Side-effect `import '...'`
                        let (str_end, quote, raw_spec) = parse_js_string(js, after_ws);
                        if let Some(rewritten) = resolve(&raw_spec)? {
                            replacements
                                .push((after_ws..str_end, format_js_string(&rewritten, quote)));
                        }
                        i = str_end;
                        prev_sig = Some(quote);
                        prev_ident_allows_regex = false;
                        continue;
                    } else if let Some((spec_start, spec_end, quote, raw_spec)) =
                        scan_import_from_specifier(js, after_ws)
                    {
                        if let Some(rewritten) = resolve(&raw_spec)? {
                            replacements
                                .push((spec_start..spec_end, format_js_string(&rewritten, quote)));
                        }
                        i = spec_end;
                        prev_sig = Some(quote);
                        prev_ident_allows_regex = false;
                        continue;
                    }
                }
            } else if !preceded_by_dot && ident == "export" {
                let after_ws = skip_js_ws_and_comments(bytes, i);
                if let Some((spec_start, spec_end, quote, raw_spec)) =
                    scan_export_from_specifier(js, after_ws)
                {
                    if let Some(rewritten) = resolve(&raw_spec)? {
                        replacements
                            .push((spec_start..spec_end, format_js_string(&rewritten, quote)));
                    }
                    i = spec_end;
                    prev_sig = Some(quote);
                    prev_ident_allows_regex = false;
                    continue;
                }
            }

            prev_sig = Some(b'a');
            prev_ident_allows_regex = matches!(
                ident,
                "return"
                    | "case"
                    | "throw"
                    | "in"
                    | "of"
                    | "typeof"
                    | "void"
                    | "delete"
                    | "await"
                    | "yield"
                    | "else"
                    | "do"
                    | "new"
            );
            continue;
        }

        // Non-ASCII UTF-8 character or punctuation byte.
        let ch = js[i..].chars().next().expect("valid UTF-8 slice");
        if ch.is_ascii() {
            prev_sig = Some(b);
            prev_ident_allows_regex = false;
        }
        i += ch.len_utf8();
    }

    if replacements.is_empty() {
        return Ok(js.to_owned());
    }

    let mut out = String::with_capacity(js.len());
    let mut cursor = 0usize;
    for (span, replacement) in replacements {
        out.push_str(&js[cursor..span.start]);
        out.push_str(&replacement);
        cursor = span.end;
    }
    out.push_str(&js[cursor..]);
    Ok(out)
}

fn scan_import_from_specifier(js: &str, mut i: usize) -> Option<(usize, usize, u8, String)> {
    let bytes = js.as_bytes();
    let mut brace_depth = 0usize;

    while i < bytes.len() {
        i = skip_js_ws_and_comments(bytes, i);
        if i >= bytes.len() {
            return None;
        }
        match bytes[i] {
            b';' => return None,
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            b'*' | b',' => {
                i += 1;
            }
            b'\'' | b'"' => {
                // String-keyed named import inside `{ "foo" as bar }`.
                if brace_depth > 0 {
                    i = skip_js_string(js, i).0;
                } else {
                    return None;
                }
            }
            b if is_js_ident_start(b) => {
                let start = i;
                i += 1;
                while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                    i += 1;
                }
                if brace_depth == 0 && &js[start..i] == "from" {
                    let spec_pos = skip_js_ws_and_comments(bytes, i);
                    if spec_pos < bytes.len() && matches!(bytes[spec_pos], b'\'' | b'"') {
                        let (end, quote, value) = parse_js_string(js, spec_pos);
                        return Some((spec_pos, end, quote, value));
                    }
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

fn scan_export_from_specifier(js: &str, mut i: usize) -> Option<(usize, usize, u8, String)> {
    let bytes = js.as_bytes();
    if i >= bytes.len() {
        return None;
    }

    if bytes[i] == b'*' {
        i = skip_js_ws_and_comments(bytes, i + 1);
        // Optional `as <identifier>`
        if i < bytes.len() && is_js_ident_start(bytes[i]) {
            let kw_start = i;
            let mut kw_end = i + 1;
            while kw_end < bytes.len() && is_js_ident_continue(bytes[kw_end]) {
                kw_end += 1;
            }
            if &js[kw_start..kw_end] == "as" {
                i = skip_js_ws_and_comments(bytes, kw_end);
                if i < bytes.len() && matches!(bytes[i], b'\'' | b'"') {
                    i = skip_js_string(js, i).0;
                } else if i < bytes.len() && is_js_ident_start(bytes[i]) {
                    i += 1;
                    while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                        i += 1;
                    }
                } else {
                    return None;
                }
                i = skip_js_ws_and_comments(bytes, i);
            }
        }
    } else if bytes[i] == b'{' {
        let mut depth = 1usize;
        i += 1;
        while i < bytes.len() && depth > 0 {
            i = skip_js_ws_and_comments(bytes, i);
            if i >= bytes.len() {
                return None;
            }
            match bytes[i] {
                b'{' => {
                    depth += 1;
                    i += 1;
                }
                b'}' => {
                    depth -= 1;
                    i += 1;
                }
                b'\'' | b'"' => {
                    i = skip_js_string(js, i).0;
                }
                _ => {
                    let ch = js[i..].chars().next().expect("valid UTF-8");
                    i += ch.len_utf8();
                }
            }
        }
        i = skip_js_ws_and_comments(bytes, i);
    } else {
        return None;
    }

    if i < bytes.len() && is_js_ident_start(bytes[i]) {
        let start = i;
        i += 1;
        while i < bytes.len() && is_js_ident_continue(bytes[i]) {
            i += 1;
        }
        if &js[start..i] == "from" {
            let spec_pos = skip_js_ws_and_comments(bytes, i);
            if spec_pos < bytes.len() && matches!(bytes[spec_pos], b'\'' | b'"') {
                let (end, quote, value) = parse_js_string(js, spec_pos);
                return Some((spec_pos, end, quote, value));
            }
        }
    }
    None
}

fn is_js_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || matches!(b, b'_' | b'$')
}

fn is_js_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$')
}

fn skip_js_line_comment(bytes: &[u8], mut i: usize) -> usize {
    i += 2;
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_js_block_comment(bytes: &[u8], i: usize) -> usize {
    find_subslice(&bytes[i + 2..], b"*/").map_or(bytes.len(), |pos| i + 2 + pos + 2)
}

fn skip_js_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i = skip_js_line_comment(bytes, i);
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i = skip_js_block_comment(bytes, i);
            continue;
        }
        return i;
    }
}

fn skip_js_string(js: &str, start: usize) -> (usize, bool) {
    let bytes = js.as_bytes();
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let escaped_len = js[i + 1..].chars().next().map_or(0, char::len_utf8);
            i += 1 + escaped_len;
            continue;
        }
        if bytes[i] == quote {
            return (i + 1, true);
        }
        let ch_len = js[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    (bytes.len(), false)
}

fn parse_js_string(js: &str, start: usize) -> (usize, u8, String) {
    let bytes = js.as_bytes();
    let quote = bytes[start];
    let (end, closed) = skip_js_string(js, start);
    let inner = if closed {
        &js[start + 1..end - 1]
    } else {
        &js[start + 1..end]
    };
    (end, quote, unescape_js_string(inner))
}

fn unescape_js_string(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn format_js_string(value: &str, quote: u8) -> String {
    let quote_char = if quote == b'"' { '"' } else { '\'' };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote_char);
    for ch in value.chars() {
        if ch == '\\' || ch == quote_char {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push(quote_char);
    out
}

/// Iteratively scans past a JS template literal (including arbitrarily nested
/// `` `${ `...` }` `` expressions) using an explicit heap stack so deeply
/// nested inputs can never overflow the call stack.
fn skip_js_template_literal(js: &str, start: usize) -> usize {
    let bytes = js.as_bytes();
    let mut i = start + 1;
    // Each entry tracks one open template literal's `${ ... }` brace depth:
    // `0` means scanning template text; `>= 1` means inside `${ ... }`.
    let mut template_stack: Vec<usize> = vec![0];

    while let Some(&depth) = template_stack.last() {
        if i >= bytes.len() {
            return bytes.len();
        }
        if depth == 0 {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let escaped_len = js[i + 1..].chars().next().map_or(0, char::len_utf8);
                i += 1 + escaped_len;
                continue;
            }
            if bytes[i] == b'`' {
                template_stack.pop();
                i += 1;
                continue;
            }
            if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
                if let Some(top) = template_stack.last_mut() {
                    *top = 1;
                }
                i += 2;
                continue;
            }
        } else {
            match bytes[i] {
                b'\'' | b'"' => {
                    i = skip_js_string(js, i).0;
                    continue;
                }
                b'`' => {
                    template_stack.push(0);
                    i += 1;
                    continue;
                }
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    i = skip_js_line_comment(bytes, i);
                    continue;
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    i = skip_js_block_comment(bytes, i);
                    continue;
                }
                b'{' => {
                    if let Some(top) = template_stack.last_mut() {
                        *top += 1;
                    }
                    i += 1;
                    continue;
                }
                b'}' => {
                    if let Some(top) = template_stack.last_mut() {
                        *top -= 1;
                    }
                    i += 1;
                    continue;
                }
                _ => {}
            }
        }
        let ch_len = js[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    i
}

fn skip_js_regex_literal(js: &str, start: usize) -> usize {
    let bytes = js.as_bytes();
    let mut i = start + 1;
    let mut in_char_class = false;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let escaped_len = js[i + 1..].chars().next().map_or(0, char::len_utf8);
            i += 1 + escaped_len;
            continue;
        }
        if matches!(bytes[i], b'\n' | b'\r') {
            return i;
        }
        if bytes[i] == b'[' {
            in_char_class = true;
            i += 1;
            continue;
        }
        if bytes[i] == b']' {
            in_char_class = false;
            i += 1;
            continue;
        }
        if !in_char_class && bytes[i] == b'/' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            return i;
        }
        let ch_len = js[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    bytes.len()
}

/// Extracts a compact, cross-platform display basename from a raw `file_path`
/// argument so recorded tool details never expose full host directory paths.
pub(crate) fn compact_file_basename(raw_path: &str) -> Option<String> {
    let trimmed = raw_path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    if name.is_empty() || name.ends_with(':') {
        return None;
    }
    let (compact, _) = super::truncate_chars(name, 80);
    Some(compact)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png(color: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        let img = image::RgbaImage::from_pixel(4, 3, image::Rgba(color));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("encode PNG");
        out
    }

    fn sample_jpeg() -> Vec<u8> {
        let mut out = Vec::new();
        let img = image::RgbImage::from_pixel(6, 4, image::Rgb([0xcc, 0x44, 0x22]));
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut out),
                image::ImageFormat::Jpeg,
            )
            .expect("encode JPEG");
        out
    }

    fn sample_gif() -> Vec<u8> {
        b"GIF89a\x02\x00\x02\x00\x00\x00\x00".to_vec()
    }

    fn sample_webp() -> Vec<u8> {
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        webp.extend_from_slice(&[3, 0, 0, 3, 0, 0]);
        webp
    }

    fn platform_root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\")
        } else {
            PathBuf::from("/")
        }
    }

    #[test]
    fn captures_png_jpeg_gif_webp_from_html_file_rewrites_urls_and_deduplicates() {
        let workspace = tempfile::tempdir().expect("workspace dir");
        let sub = workspace.path().join("charts");
        let shared = workspace.path().join("shared");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&shared).unwrap();

        let png_bytes = sample_png([0x10, 0x80, 0xf0, 0xff]);
        let jpg_bytes = sample_jpeg();
        let gif_bytes = sample_gif();
        let webp_bytes = sample_webp();

        std::fs::write(sub.join("hero shot.png"), &png_bytes).unwrap();
        std::fs::write(shared.join("photo.jpg"), &jpg_bytes).unwrap();
        std::fs::write(sub.join("anim.gif"), &gif_bytes).unwrap();
        std::fs::write(sub.join("bg.webp"), &webp_bytes).unwrap();

        let html_file = sub.join("report.html");
        let html = r#"<!doctype html>
<html>
<head>
  <style>
    .hero { background-image: url("./bg.webp"); }
    .svg-mask { clip-path: url(#clip1); }
  </style>
</head>
<body>
  <img src="hero%20shot.png" alt="Hero">
  <img src="./hero shot.png" alt="Duplicate">
  <picture>
    <source srcset="anim.gif 1x, ../shared/photo.jpg 2x">
    <img src="../shared/photo.jpg">
  </picture>
  <svg><image href="anim.gif" /></svg>
  <div style="background: url('bg.webp')"></div>
  <img src="data:image/png;base64,iVBORw0KGgo=">
</body>
</html>"#;
        std::fs::write(&html_file, html).unwrap();

        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");
        let prepared =
            prepare_preview_document(&PreviewInput::HtmlFile(html_file.clone()), 760, Ok(&scope))
                .expect("file-backed preview prepares cleanly");

        // All 4 distinct image formats captured once each (duplicate PNG/JPG/GIF/WebP deduplicated).
        assert_eq!(prepared.assets.len(), 4);
        let mimes: Vec<&str> = prepared
            .assets
            .iter()
            .map(|a| a.mime_type.as_str())
            .collect();
        assert!(mimes.contains(&"image/png"));
        assert!(mimes.contains(&"image/jpeg"));
        assert!(mimes.contains(&"image/gif"));
        assert!(mimes.contains(&"image/webp"));

        // Zero original filenames or relative paths remain in the rewritten HTML.
        for leaked in [
            "hero%20shot.png",
            "hero shot.png",
            "photo.jpg",
            "anim.gif",
            "bg.webp",
            "../shared",
        ] {
            assert!(
                !prepared.html.contains(leaked),
                "rewritten HTML must not keep original local reference `{leaked}`: {}",
                prepared.html
            );
        }
        // Internal SVG fragment and inline data URL are preserved untouched.
        assert!(prepared.html.contains("url(#clip1)"));
        assert!(prepared.html.contains("data:image/png;base64,iVBORw0KGgo="));
        // Rewritten CSS inline style uses unquoted safe asset URL so outer quotes stay valid.
        assert!(prepared.html.contains("style=\"background: url(assets/"));
        for asset in &prepared.assets {
            assert!(
                prepared.html.contains(&asset.key),
                "expected rewritten HTML to reference captured asset `{}`",
                asset.key
            );
        }
    }

    #[test]
    fn enforces_2mib_html_10mib_image_and_25mib_document_limits() {
        let workspace = tempfile::tempdir().expect("workspace dir");
        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");

        // 1. HTML file > 2 MiB is rejected; exact 2 MiB passes.
        let exact_html = workspace.path().join("exact.html");
        let mut content = "<p>".to_owned();
        content.push_str(&"a".repeat(MAX_HTML_FILE_BYTES - 7));
        content.push_str("</p>");
        assert_eq!(content.len(), MAX_HTML_FILE_BYTES);
        std::fs::write(&exact_html, &content).unwrap();
        prepare_preview_document(&PreviewInput::HtmlFile(exact_html), 760, Ok(&scope))
            .expect("2 MiB HTML file is allowed");

        let oversized_html = workspace.path().join("huge.html");
        content.push('x');
        std::fs::write(&oversized_html, &content).unwrap();
        let err =
            prepare_preview_document(&PreviewInput::HtmlFile(oversized_html), 760, Ok(&scope))
                .expect_err("over 2 MiB HTML file is rejected");
        assert!(
            matches!(
                err,
                PreviewError::HtmlFileTooLarge { bytes, limit }
                    if bytes == MAX_HTML_FILE_BYTES + 1 && limit == MAX_HTML_FILE_BYTES
            ),
            "{err:?}"
        );

        // 2. Individual image > 10 MiB is rejected.
        let mut huge_gif = sample_gif();
        huge_gif.resize(MAX_EMBEDDED_IMAGE_BYTES + 1, 0);
        std::fs::write(workspace.path().join("huge.gif"), &huge_gif).unwrap();
        let img_html = workspace.path().join("with-huge-img.html");
        std::fs::write(&img_html, "<img src=\"huge.gif\">").unwrap();
        let err = prepare_preview_document(&PreviewInput::HtmlFile(img_html), 760, Ok(&scope))
            .expect_err("over 10 MiB embedded image is rejected");
        assert!(
            matches!(
                err,
                PreviewError::ImageTooLarge { bytes, limit, .. }
                    if bytes == MAX_EMBEDDED_IMAGE_BYTES + 1 && limit == MAX_EMBEDDED_IMAGE_BYTES
            ),
            "{err:?}"
        );

        // 3. Three distinct 9 MiB images (27 MiB total) exceed the 25 MiB document budget.
        for idx in 1..=3u8 {
            let mut img = sample_gif();
            img.resize(9 * 1024 * 1024, idx);
            std::fs::write(workspace.path().join(format!("big-{idx}.gif")), &img).unwrap();
        }
        let doc_html = workspace.path().join("over-25mib.html");
        std::fs::write(
            &doc_html,
            "<img src=\"big-1.gif\"><img src=\"big-2.gif\"><img src=\"big-3.gif\">",
        )
        .unwrap();
        let err = prepare_preview_document(&PreviewInput::HtmlFile(doc_html), 760, Ok(&scope))
            .expect_err("over 25 MiB complete document is rejected");
        assert!(
            matches!(
                err,
                PreviewError::DocumentTooLarge { limit, .. } if limit == MAX_PUBLISHED_VISUAL_BYTES
            ),
            "{err:?}"
        );
    }

    #[test]
    fn rejects_arbitrary_local_references_and_unapproved_external_scripts_and_styles() {
        let workspace = tempfile::tempdir().expect("workspace dir");
        std::fs::write(workspace.path().join("notes.txt"), "secret text").unwrap();
        std::fs::write(workspace.path().join("fake.png"), "<svg></svg>").unwrap();
        std::fs::write(workspace.path().join("app.js"), "console.log(1)").unwrap();
        std::fs::write(workspace.path().join("app.css"), "body{}").unwrap();
        std::fs::write(workspace.path().join("font.woff2"), b"wOF2").unwrap();
        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");

        for (label, html) in [
            (
                "external script",
                r#"<script src="https://cdn.example.com/lib.js"></script>"#,
            ),
            (
                "protocol-relative script",
                r#"<script src="//cdn.example.com/lib.js"></script>"#,
            ),
            (
                "entity-obfuscated external script",
                r#"<script src="&#104;ttps://cdn.example.com/lib.js"></script>"#,
            ),
            ("local script", r#"<script src="./app.js"></script>"#),
            (
                "svg external script href",
                r#"<svg><script href="https://cdn.example.com/lib.js"></script></svg>"#,
            ),
            (
                "svg local script xlink:href",
                r#"<svg><script xlink:href="./app.js"></script></svg>"#,
            ),
            (
                "abrupt comment <!--> before script",
                r#"<!--><script src="https://cdn.example.com/lib.js"></script><!-- -->"#,
            ),
            (
                "abrupt comment <!---> before script",
                r#"<!---><script src="https://cdn.example.com/lib.js"></script><!-- -->"#,
            ),
            (
                "bang comment --!> before script",
                r#"<!-- comment --!><script src="https://cdn.example.com/lib.js"></script><!-- -->"#,
            ),
            (
                "external stylesheet",
                r#"<link rel="stylesheet" href="https://cdn.example.com/a.css">"#,
            ),
            (
                "local stylesheet",
                r#"<link rel="stylesheet" href="./app.css">"#,
            ),
            (
                "external css import",
                r#"<style>@import "https://cdn.example.com/a.css";</style>"#,
            ),
            (
                "local css import",
                r#"<style>@import url('./app.css');</style>"#,
            ),
            (
                "local font-face",
                r#"<style>@font-face { font-family: X; src: url('./font.woff2'); }</style>"#,
            ),
            ("local iframe", r#"<iframe src="./other.html"></iframe>"#),
            ("local object", r#"<object data="./notes.txt"></object>"#),
            ("local embed", r#"<embed src="./notes.txt">"#),
            ("local video src", r#"<video src="./clip.mp4"></video>"#),
            (
                "local source outside picture",
                r#"<video><source src="./clip.mp4"></video>"#,
            ),
            ("base tag", r#"<base href="https://evil.example.com/">"#),
            ("non-image txt via img", r#"<img src="./notes.txt">"#),
            ("svg disguised as png", r#"<img src="./fake.png">"#),
            (
                "non-image via css url",
                r#"<style>.a { background: url('./notes.txt'); }</style>"#,
            ),
        ] {
            let file = workspace.path().join("bad.html");
            std::fs::write(&file, html).unwrap();
            let err = prepare_preview_document(&PreviewInput::HtmlFile(file), 760, Ok(&scope))
                .expect_err(&format!("expected rejection for {label}: {html}"));
            assert!(
                matches!(
                    err,
                    PreviewError::DisallowedReference { .. }
                        | PreviewError::UnsupportedLocalAsset { .. }
                ),
                "{label}: unexpected error {err:?}"
            );
        }
    }

    #[test]
    fn bounds_every_read_to_scope_and_requires_inline_assets_when_scope_unavailable() {
        let workspace = tempfile::tempdir().expect("workspace dir");
        let outside = tempfile::tempdir().expect("outside dir");
        let outside_html = outside.path().join("secret.html");
        let outside_png = outside.path().join("secret.png");
        std::fs::write(&outside_html, "<p>secret</p>").unwrap();
        std::fs::write(&outside_png, sample_png([0xff, 0, 0, 0xff])).unwrap();

        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");

        // 1. Direct HTML file outside scope is rejected.
        let err = prepare_preview_document(
            &PreviewInput::HtmlFile(outside_html.clone()),
            760,
            Ok(&scope),
        )
        .expect_err("HTML outside scope must fail");
        assert!(
            matches!(err, PreviewError::PathOutsideScope { .. }),
            "{err:?}"
        );

        // 2. Nonexistent path outside scope is still PathOutsideScope (no existence oracle).
        let err = prepare_preview_document(
            &PreviewInput::HtmlFile(outside.path().join("does-not-exist.html")),
            760,
            Ok(&scope),
        )
        .expect_err("missing path outside scope must still be PathOutsideScope");
        assert!(
            matches!(err, PreviewError::PathOutsideScope { .. }),
            "{err:?}"
        );

        // 3. Relative traversal `../` escaping scope in HTML `<img>` is rejected.
        let escape_html = workspace.path().join("escape.html");
        let rel_escape = format!(
            "<img src=\"../{}/secret.png\">",
            outside.path().file_name().unwrap().to_string_lossy()
        );
        std::fs::write(&escape_html, &rel_escape).unwrap();
        let err = prepare_preview_document(&PreviewInput::HtmlFile(escape_html), 760, Ok(&scope))
            .expect_err("parent traversal escaping scope must fail");
        assert!(
            matches!(err, PreviewError::PathOutsideScope { .. }),
            "{err:?}"
        );

        // 4. Relative path as `file_path` is rejected.
        let err = prepare_preview_document(
            &PreviewInput::HtmlFile(PathBuf::from("relative/report.html")),
            760,
            Ok(&scope),
        )
        .expect_err("relative file_path must fail");
        assert!(matches!(err, PreviewError::InvalidInput(_)), "{err:?}");

        // 5. Missing file inside scope reports MissingFile.
        let err = prepare_preview_document(
            &PreviewInput::HtmlFile(workspace.path().join("missing.html")),
            760,
            Ok(&scope),
        )
        .expect_err("missing HTML inside scope must fail");
        assert!(matches!(err, PreviewError::MissingFile { .. }), "{err:?}");

        // 6. When scope cannot be established:
        //    - file_path fails with ScopeUnavailable
        //    - inline HTML referencing a local image fails with ScopeUnavailable
        //    - inline HTML with inline data URL succeeds!
        let inside_html = workspace.path().join("ok.html");
        std::fs::write(&inside_html, "<p>ok</p>").unwrap();
        assert!(matches!(
            prepare_preview_document(
                &PreviewInput::HtmlFile(inside_html),
                760,
                Err("execution directory was deleted"),
            ),
            Err(PreviewError::ScopeUnavailable { .. })
        ));
        assert!(matches!(
            prepare_preview_document(
                &PreviewInput::InlineHtml("<img src=\"./shot.png\">".to_owned()),
                760,
                Err("execution directory was deleted"),
            ),
            Err(PreviewError::ScopeUnavailable { .. })
        ));
        let inline_ok = prepare_preview_document(
            &PreviewInput::InlineHtml(
                "<img src=\"data:image/png;base64,iVBORw0KGgo=\"><p>ok</p>".to_owned(),
            ),
            760,
            Err("execution directory was deleted"),
        )
        .expect("inline HTML with inline assets works even when scope cannot be established");
        assert!(inline_ok.assets.is_empty());

        // 7. Filesystem root cannot be used as a permitted scope.
        let root_err = PreviewFileScope::from_directory(&platform_root())
            .expect_err("filesystem root cannot establish scope");
        assert!(root_err.contains("execution directory"), "{root_err}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_unc_device_and_drive_relative_paths_are_rejected() {
        let workspace = tempfile::tempdir().expect("workspace dir");
        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");

        for blocked in [
            r"\\server\share\report.html",
            r"//server/share/report.html",
            r"\\?\C:\report.html",
            r"\\.\pipe\report.html",
            r"C:\work\NUL.html",
            r"C:\work\report.html:hidden",
        ] {
            let err = prepare_preview_document(
                &PreviewInput::HtmlFile(PathBuf::from(blocked)),
                760,
                Ok(&scope),
            )
            .expect_err(&format!("expected Windows path rejection for {blocked}"));
            assert!(
                matches!(err, PreviewError::PathOutsideScope { .. }),
                "{blocked}: {err:?}"
            );
        }

        let err = prepare_preview_document(
            &PreviewInput::HtmlFile(PathBuf::from(r"C:relative\report.html")),
            760,
            Ok(&scope),
        )
        .expect_err("drive-relative path must fail");
        assert!(matches!(err, PreviewError::InvalidInput(_)), "{err:?}");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_inside_scope_are_allowed_and_symlinks_escaping_scope_are_blocked() {
        let workspace = tempfile::tempdir().expect("workspace dir");
        let outside = tempfile::tempdir().expect("outside dir");

        let real_inside_png = workspace.path().join("real.png");
        std::fs::write(&real_inside_png, sample_png([0, 0xff, 0, 0xff])).unwrap();
        let link_inside_png = workspace.path().join("alias.png");
        std::os::unix::fs::symlink(&real_inside_png, &link_inside_png).unwrap();

        let outside_png = outside.path().join("secret.png");
        std::fs::write(&outside_png, sample_png([0xff, 0, 0, 0xff])).unwrap();
        let link_escape_png = workspace.path().join("escape.png");
        std::os::unix::fs::symlink(&outside_png, &link_escape_png).unwrap();

        let outside_html = outside.path().join("secret.html");
        std::fs::write(&outside_html, "<p>secret</p>").unwrap();
        let link_escape_html = workspace.path().join("escape.html");
        std::os::unix::fs::symlink(&outside_html, &link_escape_html).unwrap();

        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");

        // Symlink inside scope works.
        let ok_html = workspace.path().join("ok.html");
        std::fs::write(&ok_html, "<img src=\"alias.png\">").unwrap();
        let prepared = prepare_preview_document(&PreviewInput::HtmlFile(ok_html), 760, Ok(&scope))
            .expect("in-scope symlink image is allowed");
        assert_eq!(prepared.assets.len(), 1);

        // Symlinked HTML file escaping scope is blocked.
        let err =
            prepare_preview_document(&PreviewInput::HtmlFile(link_escape_html), 760, Ok(&scope))
                .expect_err("escaped HTML symlink must be blocked");
        assert!(
            matches!(err, PreviewError::PathOutsideScope { .. }),
            "{err:?}"
        );

        // Symlinked image escaping scope is blocked.
        let bad_img_html = workspace.path().join("bad-img.html");
        std::fs::write(&bad_img_html, "<img src=\"escape.png\">").unwrap();
        let err = prepare_preview_document(&PreviewInput::HtmlFile(bad_img_html), 760, Ok(&scope))
            .expect_err("escaped image symlink must be blocked");
        assert!(
            matches!(err, PreviewError::PathOutsideScope { .. }),
            "{err:?}"
        );

        // Direct TOCTOU check: `read_regular_file_bounded` uses `O_NOFOLLOW`, so even a
        // symlink swapped into place at the final path component is refused.
        let err = read_regular_file_bounded(&link_escape_png, "escape.png", 1024, |bytes| {
            PreviewError::HtmlFileTooLarge { bytes, limit: 1024 }
        })
        .expect_err("O_NOFOLLOW must refuse symbolic links directly");
        assert!(
            matches!(err, PreviewError::PathOutsideScope { .. }),
            "{err:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_directory_junctions_are_bounded_to_permitted_scope() {
        let workspace = tempfile::tempdir().expect("workspace dir");
        let outside = tempfile::tempdir().expect("outside dir");
        let real_sub = workspace.path().join("real_images");
        std::fs::create_dir_all(&real_sub).unwrap();
        std::fs::write(
            real_sub.join("inside.png"),
            sample_png([0, 0xcc, 0x44, 0xff]),
        )
        .unwrap();
        std::fs::write(
            outside.path().join("secret.png"),
            sample_png([0xff, 0, 0, 0xff]),
        )
        .unwrap();
        std::fs::write(outside.path().join("secret.html"), "<p>secret</p>").unwrap();

        let in_scope_junction = workspace.path().join("alias_images");
        let escape_junction = workspace.path().join("escape_dir");
        for (link, target) in [
            (&in_scope_junction, &real_sub),
            (&escape_junction, &outside.path().to_path_buf()),
        ] {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .status()
                .expect("invoke mklink /J");
            assert!(status.success(), "mklink /J failed for {}", link.display());
        }

        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");

        let ok_html = workspace.path().join("ok.html");
        std::fs::write(&ok_html, "<img src=\"alias_images/inside.png\">").unwrap();
        let prepared = prepare_preview_document(&PreviewInput::HtmlFile(ok_html), 760, Ok(&scope))
            .expect("in-scope junction image is permitted");
        assert_eq!(prepared.assets.len(), 1);

        let err = prepare_preview_document(
            &PreviewInput::HtmlFile(escape_junction.join("secret.html")),
            760,
            Ok(&scope),
        )
        .expect_err("HTML through escaping junction must be blocked");
        assert!(
            matches!(err, PreviewError::PathOutsideScope { .. }),
            "{err:?}"
        );

        let bad_img_html = workspace.path().join("escape-img.html");
        std::fs::write(&bad_img_html, "<img src=\"escape_dir/secret.png\">").unwrap();
        let err = prepare_preview_document(&PreviewInput::HtmlFile(bad_img_html), 760, Ok(&scope))
            .expect_err("image through escaping junction must be blocked");
        assert!(
            matches!(err, PreviewError::PathOutsideScope { .. }),
            "{err:?}"
        );

        // Direct TOCTOU check: opening a junction reparse point directly fails.
        assert!(
            read_regular_file_bounded(&escape_junction, "escape_dir", 1024, |bytes| {
                PreviewError::HtmlFileTooLarge { bytes, limit: 1024 }
            })
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_unreadable_files_report_inaccessible_error() {
        use std::os::unix::fs::PermissionsExt;
        let workspace = tempfile::tempdir().expect("workspace dir");
        let locked = workspace.path().join("locked.html");
        std::fs::write(&locked, "<p>locked</p>").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Skip when running as root (which bypasses mode 0o000).
        if std::fs::File::open(&locked).is_ok() {
            return;
        }
        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");
        let err = prepare_preview_document(&PreviewInput::HtmlFile(locked), 760, Ok(&scope))
            .expect_err("unreadable HTML file must fail");
        assert!(
            matches!(err, PreviewError::InaccessibleFile { .. }),
            "{err:?}"
        );
    }

    #[test]
    fn handles_worktree_subdir_scope_file_urls_data_srcset_directories_and_non_ascii_names() {
        let worktree = tempfile::tempdir().expect("worktree dir");
        let subdir = worktree.path().join("apps").join("web");
        let assets_dir = worktree.path().join("shared");
        std::fs::create_dir_all(&subdir).unwrap();
        std::fs::create_dir_all(&assets_dir).unwrap();

        let png = sample_png([0x33, 0x77, 0xee, 0xff]);
        let unicode_img = assets_dir.join("チャート.png");
        let short_unicode_img = subdir.join("日本.png");
        std::fs::write(&unicode_img, &png).unwrap();
        std::fs::write(&short_unicode_img, sample_png([0xee, 0x33, 0x77, 0xff])).unwrap();

        let file_url = if cfg!(windows) {
            format!(
                "file:///{}",
                paths::canonical(&unicode_img)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            )
        } else {
            format!(
                "file://{}",
                paths::canonical(&unicode_img).unwrap().to_string_lossy()
            )
        };

        let html_file = subdir.join("日本語.html");
        // Includes `<img srcset="日本.png 2x">` (multi-byte UTF-8 across bytes 0..5)
        // and CSS escaped multi-byte UTF-8 characters to verify char-boundary safety.
        let html = format!(
            r#"<!doctype html>
            <style>.note::after {{ content: "foo\日"; }}</style>
            <img srcset="日本.png 2x">
            <img srcset="data:image/png;base64,iVBORw0KGgo=, ../../shared/チャート.png 2x">
            <img src="{file_url}">"#
        );
        std::fs::write(&html_file, &html).unwrap();

        let scope =
            PreviewFileScope::with_worktree(worktree.path(), &subdir).expect("worktree scope");
        let prepared =
            prepare_preview_document(&PreviewInput::HtmlFile(html_file), 760, Ok(&scope)).expect(
                "worktree subdirectory + file URL + multi-byte UTF-8 srcset prepares cleanly",
            );
        assert_eq!(
            prepared.assets.len(),
            2,
            "two distinct images captured (deduplicated across relative + file:// URL)"
        );
        assert!(prepared.html.contains("data:image/png;base64,iVBORw0KGgo="));
        assert!(!prepared.html.contains("file://"));
        assert!(!prepared.html.contains("チャート.png"));
        assert!(!prepared.html.contains("日本.png"));

        // Passing a directory named `folder.html` fails as InaccessibleFile.
        let dir_html = subdir.join("folder.html");
        std::fs::create_dir_all(&dir_html).unwrap();
        let err = prepare_preview_document(&PreviewInput::HtmlFile(dir_html), 760, Ok(&scope))
            .expect_err("directory as file_path must fail");
        assert!(
            matches!(err, PreviewError::InaccessibleFile { .. }),
            "{err:?}"
        );

        // Remote host in file:// URL is rejected.
        let bad_file_url_html = subdir.join("remote-file-url.html");
        std::fs::write(
            &bad_file_url_html,
            r#"<img src="file://evil-host/share/a.png">"#,
        )
        .unwrap();
        let err =
            prepare_preview_document(&PreviewInput::HtmlFile(bad_file_url_html), 760, Ok(&scope))
                .expect_err("remote file:// host must fail");
        assert!(
            matches!(err, PreviewError::PathOutsideScope { .. }),
            "{err:?}"
        );
    }

    #[test]
    fn caches_captured_images_by_canonical_path_and_bounds_reference_count() {
        let workspace = tempfile::tempdir().expect("workspace dir");
        std::fs::write(
            workspace.path().join("hero.png"),
            sample_png([0x11, 0x22, 0x33, 0xff]),
        )
        .unwrap();
        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");

        // 50 references to the exact same file read & hash it strictly once.
        let repeated_html = "<img src=\"./hero.png\">".repeat(50);
        let mut capturer = AssetCapturer::new(
            Ok(&scope),
            Some(scope.execution_directory()),
            repeated_html.len(),
            BundledLibraryCatalog::bundled(),
        );
        let rewritten =
            rewrite_html_document(&repeated_html, &mut capturer).expect("repeated refs succeed");
        assert_eq!(
            capturer.files_read, 1,
            "canonical-path cache must read and hash each file at most once"
        );
        assert_eq!(capturer.assets.len(), 1);
        assert!(!rewritten.contains("hero.png"));
        assert_eq!(rewritten.matches(&capturer.assets[0].key).count(), 50);

        // Exceeding MAX_LOCAL_IMAGE_REFERENCES fails fast.
        let too_many_html = "<img src=\"./hero.png\">".repeat(MAX_LOCAL_IMAGE_REFERENCES + 1);
        let err =
            prepare_preview_document(&PreviewInput::InlineHtml(too_many_html), 760, Ok(&scope))
                .expect_err("too many local image references must be rejected");
        assert!(matches!(err, PreviewError::InvalidInput(_)), "{err:?}");
    }

    #[test]
    fn resolves_only_requested_bundled_chartjs_without_scope_and_rejects_unknown_or_unverified() {
        // 1. Document without any bundled library request attaches zero bundled assets.
        let plain = prepare_preview_document(
            &PreviewInput::InlineHtml("<p>no libraries</p>".to_owned()),
            760,
            Err("no scope"),
        )
        .expect("plain HTML succeeds without scope");
        assert!(plain.assets.is_empty());

        // 2. Inline HTML requesting Chart.js via shorthand or canonical path works
        //    even without filesystem scope, rewrites to canonical `libs/chart.js/chart.umd.min.js`,
        //    and deduplicates repeated `<script>` tags.
        let html = r#"<!doctype html>
            <script src="shaman-lib://chart.js"></script>
            <script src="./libs/chart.js/chart.umd.min.js"></script>
            <canvas id="c"></canvas>"#;
        let prepared = prepare_preview_document(
            &PreviewInput::InlineHtml(html.to_owned()),
            760,
            Err("no scope"),
        )
        .expect("bundled Chart.js resolves offline without filesystem scope");
        assert_eq!(
            prepared
                .html
                .matches(r#"src="libs/chart.js/chart.umd.min.js""#)
                .count(),
            2
        );
        assert!(!prepared.html.contains("shaman-lib://"));
        assert_eq!(prepared.assets.len(), 2);
        assert_eq!(prepared.assets[0].key, "libs/chart.js/chart.umd.min.js");
        assert_eq!(
            prepared.assets[0].kind,
            CapturedAssetKind::BundledLibraryRuntime
        );
        assert!(!prepared.assets[0].counts_toward_authored_limit());
        assert!(prepared.assets[0].served_in_preview());
        assert_eq!(prepared.assets[1].key, "libs/chart.js/LICENSE.md");
        assert_eq!(
            prepared.assets[1].kind,
            CapturedAssetKind::BundledLibraryLicense
        );
        assert!(!prepared.assets[1].counts_toward_authored_limit());
        assert!(!prepared.assets[1].served_in_preview());

        // 3. Unknown bundled library or path traversal is rejected without fallback.
        for bad in [
            r#"<script src="libs/unknown/foo.js"></script>"#,
            r#"<script src="shaman-lib://jquery"></script>"#,
            r#"<script src="libs/chart.js/nonexistent.js"></script>"#,
            r#"<script src="libs/chart.js/../secret.js"></script>"#,
            r#"<link rel="stylesheet" href="libs/chart.js/chart.umd.min.js">"#,
            r#"<style>@import "libs/unknown/style.css";</style>"#,
        ] {
            let err = prepare_preview_document(
                &PreviewInput::InlineHtml(bad.to_owned()),
                760,
                Err("no scope"),
            )
            .expect_err(&format!("expected rejection for `{bad}`"));
            assert!(
                matches!(err, PreviewError::UnknownBundledLibrary { .. }),
                "expected UnknownBundledLibrary for `{bad}`, got {err:?}"
            );
        }

        // 4. External CDN script is still rejected without network fallback.
        let cdn_err = prepare_preview_document(
            &PreviewInput::InlineHtml(
                r#"<script src="https://cdn.jsdelivr.net/npm/chart.js"></script>"#.to_owned(),
            ),
            760,
            Err("no scope"),
        )
        .expect_err("external CDN script must be rejected");
        assert!(
            matches!(cdn_err, PreviewError::DisallowedReference { .. }),
            "{cdn_err:?}"
        );

        // 5. Tampered/unverified bundled asset fails integrity verification without fallback.
        let tampered = BundledLibraryCatalog::bundled()
            .with_tampered_asset_for_tests(
                "libs/chart.js/chart.umd.min.js",
                b"window.Chart = 'corrupted';".to_vec(),
            )
            .expect("tamper chart.js");
        let unverified = prepare_preview_document_with_catalog(
            &PreviewInput::InlineHtml(
                r#"<script src="libs/chart.js/chart.umd.min.js"></script>"#.to_owned(),
            ),
            760,
            Err("no scope"),
            &tampered,
        )
        .expect_err("tampered library asset must be rejected");
        assert!(
            matches!(unverified, PreviewError::UnverifiedDependency { .. }),
            "{unverified:?}"
        );
    }

    #[test]
    fn bundled_libraries_stay_outside_the_25_mib_authored_document_allowance() {
        // Construct a valid bundled library larger than MAX_PUBLISHED_VISUAL_BYTES (25 MiB + 1 KiB)
        // to prove bundled library bytes are never charged against the authored 25 MiB limit.
        let huge_lib_bytes = vec![b' '; MAX_PUBLISHED_VISUAL_BYTES + 1024];
        let catalog = BundledLibraryCatalog::single_script_library(
            "huge-lib",
            "HugeLib",
            "1.0.0",
            "huge.min.js",
            huge_lib_bytes,
            b"MIT License".to_vec(),
        )
        .expect("build huge synthetic catalog");

        let prepared = prepare_preview_document_with_catalog(
            &PreviewInput::InlineHtml(
                r#"<!doctype html><script src="libs/huge-lib/huge.min.js"></script><p>ok</p>"#
                    .to_owned(),
            ),
            760,
            Err("no scope"),
            &catalog,
        )
        .expect("bundled library larger than 25 MiB must stay outside authored document budget");
        assert_eq!(prepared.assets.len(), 2);
        assert!(prepared.assets[0].bytes.len() > MAX_PUBLISHED_VISUAL_BYTES);
    }

    #[test]
    fn css_background_url_in_local_libs_directory_embeds_consistently_with_img_and_failed_catalog_fails_closed()
     {
        let workspace = tempfile::tempdir().expect("workspace dir");
        let local_libs = workspace.path().join("libs");
        std::fs::create_dir_all(&local_libs).unwrap();
        let bg_png = sample_png([0x10, 0x80, 0xf0, 0xff]);
        std::fs::write(local_libs.join("bg.png"), &bg_png).unwrap();
        let scope = PreviewFileScope::from_directory(workspace.path()).expect("valid scope");

        let html = r#"<!doctype html>
            <style>.hero { background: url(libs/bg.png); }</style>
            <img src="libs/bg.png" alt="bg">"#;
        let prepared =
            prepare_preview_document(&PreviewInput::InlineHtml(html.to_owned()), 760, Ok(&scope))
                .expect(
                    "authored local image in libs/ must embed consistently in CSS url() and <img>",
                );
        assert_eq!(prepared.assets.len(), 1);
        assert_eq!(prepared.assets[0].kind, CapturedAssetKind::EmbeddedImage);
        let rewritten_key = &prepared.assets[0].key;
        assert!(prepared.html.contains(&format!("url({rewritten_key})")));
        assert!(prepared.html.contains(&format!("src=\"{rewritten_key}\"")));

        // Explicit `shaman-lib:` in CSS url() still resolves via bundled catalog and rejects unknowns.
        let unknown_scheme = prepare_preview_document(
            &PreviewInput::InlineHtml(
                r#"<style>.x { background: url(shaman-lib://unknown/bg.png); }</style>"#.to_owned(),
            ),
            760,
            Ok(&scope),
        )
        .expect_err("unknown shaman-lib: in CSS url() must fail");
        assert!(
            matches!(unknown_scheme, PreviewError::UnknownBundledLibrary { .. }),
            "{unknown_scheme:?}"
        );

        // A failed bundled catalog still lets plain HTML preview cleanly while failing bundled
        // library requests closed with UnverifiedDependency (no panic, no network fallback).
        let failed_catalog = BundledLibraryCatalog::failed("corrupted manifest");
        prepare_preview_document_with_catalog(
            &PreviewInput::InlineHtml("<p>plain html still works</p>".to_owned()),
            760,
            Err("no scope"),
            &failed_catalog,
        )
        .expect("plain HTML must still preview when bundled catalog failed verification");

        let failed_err = prepare_preview_document_with_catalog(
            &PreviewInput::InlineHtml(
                r#"<script src="libs/chart.js/chart.umd.min.js"></script>"#.to_owned(),
            ),
            760,
            Err("no scope"),
            &failed_catalog,
        )
        .expect_err("bundled library request against failed catalog must fail closed");
        assert!(
            matches!(failed_err, PreviewError::UnverifiedDependency { .. }),
            "{failed_err:?}"
        );
    }

    #[test]
    fn compact_file_basename_strips_directories_cross_platform() {
        assert_eq!(
            compact_file_basename(r"C:\Users\alice\work\report.html").as_deref(),
            Some("report.html")
        );
        assert_eq!(
            compact_file_basename("/home/alice/work/chart.htm").as_deref(),
            Some("chart.htm")
        );
        assert_eq!(compact_file_basename("   "), None);
    }

    #[test]
    fn resolves_es_module_imports_and_import_maps_selectively_and_rejects_unapproved_specifiers() {
        // 1. Direct `<script type="module">` imports rewrite shorthand/bare-bundled paths to
        //    valid relative `./libs/...` URLs and bind ONLY requested assets + companion chunks.
        let direct_three = r#"<!doctype html>
            <script type="module">
              // Comments with import x from 'https://cdn.example.com/fake.js' must be ignored.
              const note = "import y from 'https://cdn.example.com/also-ignored.js'";
              const metaUrl = import.meta.url;
              import * as THREE from 'shaman-lib://three';
              import katex from 'libs/katex/katex.mjs';
              export const ok = Boolean(THREE && katex && note && metaUrl);
              export { ok as exportedOk };
            </script>"#;
        let prepared = prepare_preview_document(
            &PreviewInput::InlineHtml(direct_three.to_owned()),
            760,
            Err("no scope"),
        )
        .expect("direct ES module imports must resolve offline");
        assert!(
            prepared
                .html
                .contains("import * as THREE from './libs/three/three.module.js';"),
            "shaman-lib://three must rewrite to relative ./libs/three/three.module.js: {}",
            prepared.html
        );
        assert!(
            prepared
                .html
                .contains("import katex from './libs/katex/katex.mjs';"),
            "libs/katex/katex.mjs must rewrite to relative ./libs/katex/katex.mjs: {}",
            prepared.html
        );
        let keys: Vec<&str> = prepared.assets.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "libs/three/three.module.js",
                "libs/three/three.core.js",
                "libs/three/LICENSE",
                "libs/katex/katex.mjs",
                "libs/katex/LICENSE",
            ],
            "only explicitly imported modules and their required companion chunks/licences must bind"
        );

        // 2. `<script type="importmap">` exact + prefix mappings load ONLY addons actually imported.
        let importmap_no_addon = r#"<!doctype html>
            <script type="importmap">
            {
              "imports": {
                "three": "shaman-lib://three",
                "three/addons/": "./libs/three/addons/"
              }
            }
            </script>
            <script type="module">
              import * as THREE from 'three';
              console.log(THREE.REVISION);
            </script>"#;
        let prepared_no_addon = prepare_preview_document(
            &PreviewInput::InlineHtml(importmap_no_addon.to_owned()),
            760,
            Err("no scope"),
        )
        .expect("importmap with unused prefix must resolve cleanly");
        assert!(
            prepared_no_addon
                .html
                .contains(r#""three":"./libs/three/three.module.js""#)
                || prepared_no_addon
                    .html
                    .contains(r#""three": "./libs/three/three.module.js""#),
            "importmap target must normalize to ./libs/three/three.module.js: {}",
            prepared_no_addon.html
        );
        let no_addon_keys: Vec<&str> = prepared_no_addon
            .assets
            .iter()
            .map(|a| a.key.as_str())
            .collect();
        assert!(
            !no_addon_keys.contains(&"libs/three/addons/controls/OrbitControls.js"),
            "unused importmap prefix must NOT eagerly bind addons: {no_addon_keys:?}"
        );

        let importmap_with_addon = r#"<!doctype html>
            <script type="importmap">
            {
              "imports": {
                "three": "shaman-lib://three",
                "three/addons/": "shaman-lib://three/addons/"
              }
            }
            </script>
            <script type="module">
              import * as THREE from 'three';
              import {
                OrbitControls
              } from 'three/addons/controls/OrbitControls.js';
              const dyn = () => import('shaman-lib://katex/contrib/auto-render.mjs');
              console.log(THREE.REVISION, typeof OrbitControls, typeof dyn);
            </script>"#;
        let prepared_with_addon = prepare_preview_document(
            &PreviewInput::InlineHtml(importmap_with_addon.to_owned()),
            760,
            Err("no scope"),
        )
        .expect("importmap with imported addon and dynamic import must resolve");
        assert!(
            prepared_with_addon
                .html
                .contains("from 'three/addons/controls/OrbitControls.js'"),
            "bare specifier resolved through importmap stays intact for browser resolution"
        );
        assert!(
            prepared_with_addon
                .html
                .contains("import('./libs/katex/contrib/auto-render.mjs')"),
            "dynamic import shorthand must rewrite to relative ./libs/...: {}",
            prepared_with_addon.html
        );
        let addon_keys: Vec<&str> = prepared_with_addon
            .assets
            .iter()
            .map(|a| a.key.as_str())
            .collect();
        for expected in [
            "libs/three/three.module.js",
            "libs/three/three.core.js",
            "libs/three/addons/controls/OrbitControls.js",
            "libs/three/LICENSE",
            "libs/katex/contrib/auto-render.mjs",
            "libs/katex/katex.mjs",
            "libs/katex/LICENSE",
        ] {
            assert!(
                addon_keys.contains(&expected),
                "expected `{expected}` in bound assets, got {addon_keys:?}"
            );
        }

        // 3. Unapproved external, local, or unmapped module specifiers and importmap targets
        //    are rejected pre-launch with zero network fallback.
        for bad in [
            r#"<script type="module">import * as T from 'https://cdn.jsdelivr.net/npm/three';</script>"#,
            r#"<script type="module">import x from './local-helper.js';</script>"#,
            r#"<script type="module">import _ from 'lodash';</script>"#,
            r#"<script type="module">export * from 'https://evil.example/a.js';</script>"#,
            r#"<script type="module">const m = await import('https://evil.example/dyn.js');</script>"#,
            r#"<script type="importmap">{"imports":{"three":"https://cdn.example.com/three.js"}}</script>"#,
            r#"<script type="importmap">{"imports":{"local":"./helper.js"}}</script>"#,
            r#"<script type="importmap">{"scopes":{"/":{"x":"https://evil.example/x.js"}}}</script>"#,
        ] {
            let err = prepare_preview_document(
                &PreviewInput::InlineHtml(bad.to_owned()),
                760,
                Err("no scope"),
            )
            .expect_err(&format!("expected rejection for `{bad}`"));
            assert!(
                matches!(err, PreviewError::DisallowedReference { .. }),
                "expected DisallowedReference for `{bad}`, got {err:?}"
            );
        }

        // Unknown bundled module / prefix in importmap or module script yields UnknownBundledLibrary.
        for bad in [
            r#"<script type="module">import x from 'shaman-lib://not-bundled';</script>"#,
            r#"<script type="importmap">{"imports":{"three/addons/":"./libs/three/nonexistent/"}}</script>"#,
            r#"<script type="importmap">{"imports":{"three/addons/":"./libs/three/addons/"}}</script><script type="module">import x from 'three/addons/controls/Missing.js';</script>"#,
        ] {
            let err = prepare_preview_document(
                &PreviewInput::InlineHtml(bad.to_owned()),
                760,
                Err("no scope"),
            )
            .expect_err(&format!("expected unknown library rejection for `{bad}`"));
            assert!(
                matches!(err, PreviewError::UnknownBundledLibrary { .. }),
                "expected UnknownBundledLibrary for `{bad}`, got {err:?}"
            );
        }

        // Malformed importmap JSON yields InvalidInput.
        let bad_json = prepare_preview_document(
            &PreviewInput::InlineHtml(
                r#"<script type="importmap">{ not valid json }</script>"#.to_owned(),
            ),
            760,
            Err("no scope"),
        )
        .expect_err("malformed importmap JSON must fail");
        assert!(
            matches!(bad_json, PreviewError::InvalidInput(_)),
            "{bad_json:?}"
        );

        // Classic `<script src>` vs ES module mismatches are rejected pre-launch.
        for bad in [
            r#"<script src="shaman-lib://three"></script>"#,
            r#"<script type="module">import * as d3 from 'shaman-lib://d3';</script>"#,
            r#"<script type="importmap">{"imports":{"d3":"shaman-lib://d3"}}</script>"#,
            r#"<link rel="modulepreload" href="shaman-lib://d3">"#,
        ] {
            let err = prepare_preview_document(
                &PreviewInput::InlineHtml(bad.to_owned()),
                760,
                Err("no scope"),
            )
            .expect_err(&format!("expected script/module kind mismatch for `{bad}`"));
            assert!(
                matches!(err, PreviewError::UnknownBundledLibrary { .. }),
                "expected UnknownBundledLibrary for `{bad}`, got {err:?}"
            );
        }

        // `<script type="module" src="shaman-lib://three">` and `<link rel="modulepreload">`
        // accept ES module assets cleanly.
        let module_src = prepare_preview_document(
            &PreviewInput::InlineHtml(
                r#"<!doctype html>
                <link rel="modulepreload" href="shaman-lib://three">
                <script type="module" src="shaman-lib://three"></script>"#
                    .to_owned(),
            ),
            760,
            Err("no scope"),
        )
        .expect("module script src and modulepreload must accept Three.js module");
        assert!(
            module_src
                .html
                .contains(r#"src="libs/three/three.module.js""#)
        );
        assert!(
            module_src
                .html
                .contains(r#"href="libs/three/three.module.js""#)
        );
    }

    #[test]
    fn deeply_nested_template_literals_in_module_script_do_not_overflow_stack() {
        // 64 KiB of repeated "`${" would overflow a 2 MiB worker stack if scanned recursively.
        let nested_templates = "`${".repeat(22_000);
        let html = format!(
            "<!doctype html><script type=\"module\">const x = {nested_templates};</script>"
        );
        assert!(html.len() > 64 * 1024);
        let prepared =
            prepare_preview_document(&PreviewInput::InlineHtml(html), 760, Err("no scope")).expect(
                "64 KiB of nested template literals must scan iteratively without crashing",
            );
        assert!(prepared.assets.is_empty());

        // Balanced nested template containing a fake import string still skips safely and
        // resolves real imports immediately following it.
        let balanced = r#"<!doctype html>
            <script type="module">
              const s = `outer ${`inner ${"import bad from 'https://evil.example/x.js'"}`} end`;
              import * as THREE from 'shaman-lib://three';
              console.log(s, THREE.REVISION);
            </script>"#;
        let prepared_balanced = prepare_preview_document(
            &PreviewInput::InlineHtml(balanced.to_owned()),
            760,
            Err("no scope"),
        )
        .expect("balanced nested template literal must skip cleanly");
        assert!(
            prepared_balanced
                .html
                .contains("import * as THREE from './libs/three/three.module.js';")
        );
    }
}

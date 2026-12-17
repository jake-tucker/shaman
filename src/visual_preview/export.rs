//! Standalone offline HTML packaging for published visuals (`#1238`, `#1211`).
//!
//! Turns an immutable published visual (its exact authored HTML document plus
//! all bound embedded images, pinned library scripts/modules/styles/fonts, and
//! pinned library licence notices from durable storage) into a single portable,
//! offline UTF-8 `.html` file:
//! - Preserves the original authored state, responsive design, and browser
//!   light/dark preference (`prefers-color-scheme`) with sensible margins.
//! - Omits Shaman branding, transcript controls, surrounding conversation,
//!   warning banners, credentials, session IDs, and local machine paths.
//! - Wraps the untrusted authored page inside a trusted HTML wrapper with a
//!   restrictive Content Security Policy and a sandboxed iframe carrying
//!   `sandbox="allow-scripts"` as its only sandbox permission.
//! - Never rereads the original source filesystem.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
};

use base64::Engine as _;

use super::{
    BUNDLED_LIB_PREFIX, BUNDLED_LICENSE_MIME_TYPE, CAPTURED_ASSET_PREFIX,
    document::{
        InlineScriptKind, advance_past_css_string, classify_inline_script_kind,
        decode_html_entities, extract_css_import_target_span, format_quoted_attr, parse_css_url,
        parse_tag_attributes, rewrite_es_module_specifiers, split_srcset_candidates,
    },
    validation::{
        advance_past_html_comment, advance_past_tag_end, find_closing_tag, find_subslice,
        is_css_ident_char,
    },
};
use crate::{
    protocol::{
        MAX_EXPORTED_VISUAL_HTML_BYTES, SessionId, VisualId, VisualMeasurements,
        suggested_visual_export_filename,
    },
    storage::{StorageError, StorageRepository},
};

/// Restrictive Content-Security-Policy applied to both the trusted standalone
/// outer wrapper and the sandboxed inner `srcdoc` document.
///
/// Allows local inline scripts/styles, inlined `data:` library modules/scripts,
/// and `data:`/`blob:` images, fonts, and media while denying all network
/// fetches, external frames, workers, plugins, `<base>`, and form submission.
/// External browser isolation is best-effort; sandbox enforcement comes from
/// `<iframe sandbox="allow-scripts">`.
pub const STANDALONE_EXPORT_CSP: &str = "default-src 'none'; \
    script-src 'unsafe-inline' data:; \
    style-src 'unsafe-inline'; \
    img-src data: blob:; \
    font-src data: blob:; \
    media-src data: blob:; \
    connect-src 'none'; \
    frame-src 'none'; \
    child-src 'none'; \
    worker-src 'none'; \
    object-src 'none'; \
    base-uri 'none'; \
    form-action 'none'";

/// Internal bare module specifier prefix used inside `<script type="importmap">`
/// so bound ES modules (and their transitive relative imports such as
/// `./three.core.js` or `../katex.mjs`) resolve cleanly to `data:` module URLs
/// inside an opaque-origin `about:srcdoc` iframe without duplicating module
/// bytes.
const EXPORT_MODULE_PREFIX: &str = "__export_mod__/";

/// One immutable asset bound to a published visual in durable storage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StandaloneExportAsset {
    pub key: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Complete immutable inputs needed to package one standalone HTML file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StandaloneExportInput<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub document_html: &'a str,
    pub assets: &'a [StandaloneExportAsset],
    pub measurements: VisualMeasurements,
}

/// Failure when packaging a published visual into standalone offline HTML.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StandaloneExportError {
    InvalidUtf8(String),
    TooLarge { bytes: usize, limit: usize },
}

impl fmt::Display for StandaloneExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8(detail) => {
                write!(
                    f,
                    "published visual cannot be exported as UTF-8 HTML: {detail}"
                )
            }
            Self::TooLarge { bytes, limit } => write!(
                f,
                "standalone HTML export is {bytes} bytes, exceeding the {} MiB export limit",
                limit / (1024 * 1024)
            ),
        }
    }
}

/// Packaged standalone HTML ready to serve over HTTP or write into
/// Shaman-managed export storage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BuiltStandaloneExport {
    pub visual_id: VisualId,
    pub title: String,
    pub suggested_filename: String,
    pub html: String,
}

/// Failure when reading a published visual from storage and packaging it into
/// standalone HTML.
#[derive(Debug)]
pub(crate) enum StandaloneExportBuildError {
    Storage(StorageError),
    Export(StandaloneExportError),
}

impl fmt::Display for StandaloneExportBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(err) => write!(f, "could not read published visual from storage: {err}"),
            Self::Export(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for StandaloneExportBuildError {}

/// Loads one immutable published visual and all of its bound captured assets
/// from durable storage for `(session_id, visual_id)` and packages them into a
/// single self-contained offline HTML document.
pub(crate) async fn build_standalone_export_from_storage(
    storage: &StorageRepository,
    session_id: SessionId,
    visual_id: VisualId,
) -> Result<Option<BuiltStandaloneExport>, StandaloneExportBuildError> {
    let Some(bundle) = storage
        .published_visual_bundle(session_id, visual_id)
        .await
        .map_err(StandaloneExportBuildError::Storage)?
    else {
        return Ok(None);
    };

    tokio::task::spawn_blocking(move || {
        let document_html = String::from_utf8(bundle.document_html).map_err(|err| {
            StandaloneExportBuildError::Export(StandaloneExportError::InvalidUtf8(err.to_string()))
        })?;
        let assets: Vec<StandaloneExportAsset> = bundle
            .assets
            .into_iter()
            .map(|asset| StandaloneExportAsset {
                key: asset.key,
                mime_type: asset.mime_type,
                bytes: asset.bytes,
            })
            .collect();
        let html = build_standalone_html(&StandaloneExportInput {
            title: &bundle.title,
            description: &bundle.description,
            document_html: &document_html,
            assets: &assets,
            measurements: bundle.measurements,
        })
        .map_err(StandaloneExportBuildError::Export)?;
        let suggested_filename = suggested_visual_export_filename(&bundle.title);
        Ok(Some(BuiltStandaloneExport {
            visual_id: bundle.visual_id,
            title: bundle.title,
            suggested_filename,
            html,
        }))
    })
    .await
    .map_err(|err| {
        StandaloneExportBuildError::Export(StandaloneExportError::InvalidUtf8(format!(
            "export packaging task failed: {err}"
        )))
    })?
}

/// Packages one published visual and all of its bound assets into a single
/// self-contained, offline UTF-8 HTML file wrapped in a trusted shell with a
/// restrictive CSP and `<iframe sandbox="allow-scripts" srcdoc="...">`.
pub fn build_standalone_html(
    input: &StandaloneExportInput<'_>,
) -> Result<String, StandaloneExportError> {
    let mut assets_by_key: HashMap<&str, &StandaloneExportAsset> =
        HashMap::with_capacity(input.assets.len());
    let mut licenses: Vec<(&str, &str)> = Vec::new();

    for asset in input.assets {
        assets_by_key.insert(asset.key.as_str(), asset);
        if is_license_asset(asset)
            && let Ok(text) = std::str::from_utf8(&asset.bytes)
        {
            licenses.push((asset.key.as_str(), text));
        }
    }
    licenses.sort_by_key(|(key, _)| *key);

    let mut packager = InnerDocumentPackager::new(&assets_by_key);
    let rewritten_body = packager.rewrite_html(input.document_html);
    let import_map_json = packager.build_import_map_json();
    let inner_html = assemble_inner_document(&rewritten_body, import_map_json.as_deref());
    let standalone = assemble_outer_wrapper(input.title, &licenses, &inner_html);

    if standalone.len() > MAX_EXPORTED_VISUAL_HTML_BYTES {
        return Err(StandaloneExportError::TooLarge {
            bytes: standalone.len(),
            limit: MAX_EXPORTED_VISUAL_HTML_BYTES,
        });
    }
    Ok(standalone)
}

fn is_license_asset(asset: &StandaloneExportAsset) -> bool {
    if !asset.key.starts_with(BUNDLED_LIB_PREFIX) {
        return false;
    }
    if asset
        .mime_type
        .eq_ignore_ascii_case(BUNDLED_LICENSE_MIME_TYPE)
    {
        return true;
    }
    asset
        .key
        .rsplit('/')
        .next()
        .is_some_and(|name| name.to_ascii_uppercase().starts_with("LICENSE"))
}

struct InnerDocumentPackager<'a> {
    assets: &'a HashMap<&'a str, &'a StandaloneExportAsset>,
    /// Data URLs cached for raw binary/classic assets (`key` -> `data:...`).
    raw_data_urls: HashMap<String, String>,
    /// Data URLs cached for rewritten ES modules (`key` -> `data:text/javascript;base64,...`).
    module_data_urls: HashMap<String, String>,
    /// Merged top-level `imports` entries for the emitted `<script type="importmap">`.
    import_map_entries: BTreeMap<String, String>,
    /// Set of module keys already queued/processed to prevent cycles.
    processed_modules: HashSet<String>,
}

impl<'a> InnerDocumentPackager<'a> {
    fn new(assets: &'a HashMap<&'a str, &'a StandaloneExportAsset>) -> Self {
        Self {
            assets,
            raw_data_urls: HashMap::new(),
            module_data_urls: HashMap::new(),
            import_map_entries: BTreeMap::new(),
            processed_modules: HashSet::new(),
        }
    }

    fn data_url_for_raw(&mut self, key: &str) -> Option<String> {
        if let Some(existing) = self.raw_data_urls.get(key) {
            return Some(existing.clone());
        }
        let asset = self.assets.get(key)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&asset.bytes);
        let url = format!("data:{};base64,{encoded}", asset.mime_type);
        self.raw_data_urls.insert(key.to_owned(), url.clone());
        Some(url)
    }

    /// Rewrites relative `./` and `../` imports inside a bound ES module to
    /// canonical `__shaman_mod__/libs/...` bare specifiers, registers the
    /// module and its transitive dependencies in `import_map_entries`, and
    /// returns its `data:text/javascript;base64,...` URL.
    fn ensure_es_module(&mut self, key: &str) -> Option<String> {
        if let Some(existing) = self.module_data_urls.get(key) {
            return Some(existing.clone());
        }
        let asset = self.assets.get(key)?;
        let Ok(source) = std::str::from_utf8(&asset.bytes) else {
            return self.data_url_for_raw(key);
        };
        if !self.processed_modules.insert(key.to_owned()) {
            return self.module_data_urls.get(key).cloned();
        }

        let base_dir = parent_dir_key(key);
        let mut referenced_keys: Vec<String> = Vec::new();
        let rewritten = rewrite_es_module_specifiers::<std::convert::Infallible>(source, |spec| {
            let trimmed = spec.trim();
            if trimmed.starts_with("./") || trimmed.starts_with("../") {
                if let Some(target_key) = resolve_relative_key(base_dir, trimmed)
                    && self.assets.contains_key(target_key.as_str())
                {
                    referenced_keys.push(target_key.clone());
                    return Ok(Some(format!("{EXPORT_MODULE_PREFIX}{target_key}")));
                }
            } else if let Some(target_key) = normalize_bound_key(trimmed)
                && self.assets.contains_key(target_key.as_str())
            {
                referenced_keys.push(target_key.clone());
                return Ok(Some(format!("{EXPORT_MODULE_PREFIX}{target_key}")));
            }
            Ok(None)
        })
        .expect("infallible specifier rewrite");

        for dep_key in referenced_keys {
            let _ = self.ensure_es_module(&dep_key);
        }

        let encoded = base64::engine::general_purpose::STANDARD.encode(rewritten.as_bytes());
        let data_url = format!("data:text/javascript;base64,{encoded}");
        self.module_data_urls
            .insert(key.to_owned(), data_url.clone());
        self.import_map_entries
            .insert(format!("{EXPORT_MODULE_PREFIX}{key}"), data_url.clone());
        Some(data_url)
    }

    fn build_import_map_json(&self) -> Option<String> {
        if self.import_map_entries.is_empty() {
            return None;
        }
        let mut imports = serde_json::Map::with_capacity(self.import_map_entries.len());
        for (specifier, url) in &self.import_map_entries {
            imports.insert(specifier.clone(), serde_json::Value::String(url.clone()));
        }
        let mut root = serde_json::Map::new();
        root.insert("imports".to_owned(), serde_json::Value::Object(imports));
        serde_json::to_string(&serde_json::Value::Object(root))
            .ok()
            .map(|json| json.replace("</", "<\\/"))
    }

    fn rewrite_html(&mut self, html: &str) -> String {
        let bytes = html.as_bytes();
        let mut out = String::with_capacity(html.len());
        let mut i = 0usize;

        while i < bytes.len() {
            let Some(rel_lt) = bytes[i..].iter().position(|&b| b == b'<') else {
                out.push_str(&html[i..]);
                break;
            };
            let lt = i + rel_lt;
            out.push_str(&html[i..lt]);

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

            if bytes[tag_start] == b'/' || matches!(bytes[tag_start], b'!' | b'?') {
                let tag_close = advance_past_tag_end(bytes, tag_start);
                out.push_str(&html[lt..tag_close]);
                i = tag_close;
                continue;
            }

            if !bytes[tag_start].is_ascii_alphabetic() {
                out.push('<');
                i = tag_start;
                continue;
            }

            let mut name_end = tag_start;
            while name_end < bytes.len()
                && (bytes[name_end].is_ascii_alphanumeric()
                    || matches!(bytes[name_end], b'-' | b':'))
            {
                name_end += 1;
            }
            let tag_name = &html[tag_start..name_end];
            let tag_close = advance_past_tag_end(bytes, name_end);
            let has_gt = tag_close > name_end && bytes[tag_close - 1] == b'>';
            let attrs_end = if has_gt { tag_close - 1 } else { tag_close };
            let tag_attrs = &html[name_end..attrs_end];
            let self_closing = tag_attrs.trim_end().ends_with('/');

            // Inline bundled `<link rel="stylesheet" href="libs/...">` into `<style>`.
            if tag_name.eq_ignore_ascii_case("link")
                && let Some(replacement) = self.maybe_inline_link_tag(tag_attrs)
            {
                out.push_str(&replacement);
                i = tag_close;
                continue;
            }

            // Merge author `<script type="importmap">` into the top-level
            // generated import map so every module specifier resolves to `data:`.
            if tag_name.eq_ignore_ascii_case("script")
                && !self_closing
                && classify_inline_script_kind(tag_attrs) == InlineScriptKind::ImportMap
            {
                let body_start = tag_close;
                let body_end = find_closing_tag(html, body_start, "script").unwrap_or(html.len());
                self.absorb_import_map(&html[body_start..body_end]);
                i = if body_end < html.len() {
                    advance_past_tag_end(bytes, body_end + 2)
                } else {
                    html.len()
                };
                continue;
            }

            let rewritten_attrs = self.rewrite_tag_attributes(tag_name, tag_attrs);
            out.push_str(&html[lt..name_end]);
            out.push_str(&rewritten_attrs);
            if has_gt {
                out.push('>');
            }

            if tag_name.eq_ignore_ascii_case("style") && !self_closing {
                let body_start = tag_close;
                let body_end = find_closing_tag(html, body_start, "style").unwrap_or(html.len());
                let rewritten_css = self.rewrite_css(&html[body_start..body_end], None);
                out.push_str(&escape_style_text(&rewritten_css));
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
                    InlineScriptKind::Module => {
                        let rewritten_module = self.rewrite_inline_module(body);
                        out.push_str(&rewritten_module);
                    }
                    InlineScriptKind::Classic | InlineScriptKind::ImportMap => {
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

        out
    }

    fn maybe_inline_link_tag(&mut self, attrs: &str) -> Option<String> {
        let parsed = parse_tag_attributes(attrs);
        let rel = parsed
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("rel"))
            .map(|a| decode_html_entities(a.raw_value).to_ascii_lowercase())?;
        let rel_tokens: Vec<&str> = rel.split_whitespace().collect();
        let href = parsed
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("href"))
            .map(|a| decode_html_entities(a.raw_value))?;
        let key = normalize_bound_key(href.trim())?;

        if rel_tokens.contains(&"stylesheet") {
            let asset = self.assets.get(key.as_str())?;
            let css = std::str::from_utf8(&asset.bytes).ok()?;
            let inlined = self.rewrite_css(css, Some(parent_dir_key(&key)));
            return Some(format!("<style>{}</style>", escape_style_text(&inlined)));
        }

        if rel_tokens.contains(&"modulepreload") && self.assets.contains_key(key.as_str()) {
            let _ = self.ensure_es_module(&key);
            // Already embedded via the merged import map; drop redundant preload.
            return Some(String::new());
        }

        None
    }

    fn absorb_import_map(&mut self, body: &str) {
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(body) else {
            return;
        };
        let Some(root) = parsed.as_object() else {
            return;
        };
        if let Some(imports) = root.get("imports").and_then(serde_json::Value::as_object) {
            self.absorb_import_entries(imports);
        }
        if let Some(scopes) = root.get("scopes").and_then(serde_json::Value::as_object) {
            for scope_entries in scopes.values().filter_map(serde_json::Value::as_object) {
                self.absorb_import_entries(scope_entries);
            }
        }
    }

    fn absorb_import_entries(&mut self, entries: &serde_json::Map<String, serde_json::Value>) {
        for (specifier, target_val) in entries {
            let Some(raw_target) = target_val.as_str() else {
                continue;
            };
            let trimmed = raw_target.trim();
            let Some(norm) = normalize_bound_key(trimmed) else {
                continue;
            };
            if specifier.ends_with('/') && norm.ends_with('/') {
                let matching_keys: Vec<String> = self
                    .assets
                    .keys()
                    .filter(|key| key.starts_with(norm.as_str()) && !is_license_key(key))
                    .map(|key| (*key).to_owned())
                    .collect();
                for asset_key in matching_keys {
                    let suffix = &asset_key[norm.len()..];
                    if let Some(data_url) = self.ensure_es_module(&asset_key) {
                        self.import_map_entries
                            .insert(format!("{specifier}{suffix}"), data_url);
                    }
                }
            } else if let Some(data_url) = self.ensure_es_module(&norm) {
                self.import_map_entries.insert(specifier.clone(), data_url);
            }
        }
    }

    fn rewrite_inline_module(&mut self, js: &str) -> String {
        rewrite_es_module_specifiers::<std::convert::Infallible>(js, |spec| {
            let trimmed = spec.trim();
            if let Some(key) = normalize_bound_key(trimmed)
                && self.assets.contains_key(key.as_str())
                && self.ensure_es_module(&key).is_some()
            {
                return Ok(Some(format!("{EXPORT_MODULE_PREFIX}{key}")));
            }
            Ok(None)
        })
        .expect("infallible inline module rewrite")
    }

    fn rewrite_tag_attributes(&mut self, tag_name: &str, attrs: &str) -> String {
        let parsed = parse_tag_attributes(attrs);
        if parsed.is_empty() {
            return attrs.to_owned();
        }
        let lower_tag = tag_name.to_ascii_lowercase();
        let script_is_module = lower_tag == "script"
            && parsed.iter().any(|attr| {
                attr.name.eq_ignore_ascii_case("type")
                    && decode_html_entities(attr.raw_value)
                        .trim()
                        .eq_ignore_ascii_case("module")
            });

        let mut replacements: Vec<(std::ops::Range<usize>, String)> = Vec::new();

        for attr in &parsed {
            let lower_attr = attr.name.to_ascii_lowercase();
            let decoded = decode_html_entities(attr.raw_value);
            let trimmed = decoded.trim();

            if lower_attr == "style" {
                let rewritten = self.rewrite_css(&decoded, None);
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
                    if let Some(key) = normalize_bound_key(trimmed) {
                        let data_url = if script_is_module {
                            self.ensure_es_module(&key)
                        } else {
                            self.data_url_for_raw(&key)
                        };
                        if let Some(url) = data_url {
                            replacements.push((
                                attr.full_value_span.clone(),
                                format_quoted_attr(&url, attr.quote),
                            ));
                        }
                    }
                }
                ("img" | "source", "src")
                | ("video", "poster")
                | ("image" | "feimage", "href" | "xlink:href")
                    if !trimmed.is_empty() =>
                {
                    if let Some(key) = normalize_bound_key(trimmed)
                        && let Some(url) = self.data_url_for_raw(&key)
                    {
                        replacements.push((
                            attr.full_value_span.clone(),
                            format_quoted_attr(&url, attr.quote),
                        ));
                    }
                }
                ("img" | "source", "srcset") if !trimmed.is_empty() => {
                    let candidates = split_srcset_candidates(trimmed);
                    if !candidates.is_empty() {
                        let mut changed = false;
                        let mut rebuilt = Vec::with_capacity(candidates.len());
                        for (url, desc) in candidates {
                            let final_url = normalize_bound_key(url)
                                .and_then(|key| self.data_url_for_raw(&key))
                                .inspect(|_| changed = true)
                                .unwrap_or_else(|| url.to_owned());
                            if desc.is_empty() {
                                rebuilt.push(final_url);
                            } else {
                                rebuilt.push(format!("{final_url} {desc}"));
                            }
                        }
                        if changed {
                            replacements.push((
                                attr.full_value_span.clone(),
                                format_quoted_attr(&rebuilt.join(", "), attr.quote),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }

        if replacements.is_empty() {
            return attrs.to_owned();
        }
        let mut out = String::with_capacity(attrs.len());
        let mut cursor = 0usize;
        for (span, replacement) in replacements {
            out.push_str(&attrs[cursor..span.start]);
            out.push_str(&replacement);
            cursor = span.end;
        }
        out.push_str(&attrs[cursor..]);
        out
    }

    /// Rewrites CSS `url(...)` and `@import` rules against bound assets,
    /// inlining bundled stylesheets and font/image `data:` URLs. Inside
    /// `@font-face` blocks, strips unbound fallback font URLs (such as `.woff`
    /// or `.ttf` in `katex.min.css`) whenever a bound font (such as `.woff2`)
    /// is present in the same `src:` declaration so offline browsers log zero
    /// missing-resource errors.
    fn rewrite_css(&mut self, css: &str, base_dir: Option<&str>) -> String {
        let bytes = css.as_bytes();
        let mut out = String::with_capacity(css.len());
        let mut i = 0usize;
        let mut pending_font_face = false;
        let mut font_face_depth: Option<usize> = None;
        let mut brace_depth = 0usize;

        while i < bytes.len() {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                let end = find_subslice(&bytes[i + 2..], b"*/")
                    .map_or(bytes.len(), |pos| i + 2 + pos + 2);
                out.push_str(&css[i..end]);
                i = end;
                continue;
            }
            if matches!(bytes[i], b'"' | b'\'') {
                let (end, _) = advance_past_css_string(css, i);
                out.push_str(&css[i..end]);
                i = end;
                continue;
            }
            if bytes[i] == b'{' {
                brace_depth += 1;
                if pending_font_face {
                    pending_font_face = false;
                    font_face_depth = Some(brace_depth);
                }
                out.push('{');
                i += 1;
                continue;
            }
            if bytes[i] == b'}' {
                if font_face_depth == Some(brace_depth) {
                    font_face_depth = None;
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

            // Inside `@font-face { ... }`, rewrite `src:...` as a whole list so
            // unbound fallback font URLs (e.g. `.woff`/`.ttf`) can be dropped
            // cleanly when a bound `.woff2` font is present.
            if font_face_depth.is_some()
                && bytes[i..].len() >= 4
                && bytes[i..i + 3].eq_ignore_ascii_case(b"src")
                && (i == 0 || !is_css_ident_char(bytes[i - 1]))
            {
                let mut colon = i + 3;
                while colon < bytes.len() && bytes[colon].is_ascii_whitespace() {
                    colon += 1;
                }
                if colon < bytes.len() && bytes[colon] == b':' {
                    let val_start = colon + 1;
                    let val_end = find_css_declaration_end(css, val_start);
                    let rewritten = self.rewrite_font_face_src(&css[val_start..val_end], base_dir);
                    out.push_str(&css[i..val_start]);
                    out.push_str(&rewritten);
                    i = val_end;
                    continue;
                }
            }

            if bytes[i] == b'@' && (i == 0 || !is_css_ident_char(bytes[i - 1])) {
                let rule_start = i + 1;
                let mut rule_end = rule_start;
                while rule_end < bytes.len() && is_css_ident_char(bytes[rule_end]) {
                    rule_end += 1;
                }
                let rule_name = &css[rule_start..rule_end];
                if rule_name.eq_ignore_ascii_case("import")
                    && let Some((target, _, target_end)) =
                        extract_css_import_target_span(css, rule_end)
                    && let Some(key) = resolve_css_asset_key(target.trim(), base_dir)
                    && let Some(asset) = self.assets.get(key.as_str())
                    && let Ok(imported_css) = std::str::from_utf8(&asset.bytes)
                {
                    let stmt_end = find_css_statement_end(css, target_end);
                    let inlined = self.rewrite_css(imported_css, Some(parent_dir_key(&key)));
                    out.push_str(&inlined);
                    i = stmt_end;
                    continue;
                }
                if rule_name.eq_ignore_ascii_case("font-face") {
                    pending_font_face = true;
                }
                out.push_str(&css[i..rule_end]);
                i = rule_end;
                continue;
            }

            if i + 4 <= bytes.len()
                && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
                && (i == 0 || !is_css_ident_char(bytes[i - 1]))
            {
                let (raw_url, end_after_paren) = parse_css_url(css, i);
                if let Some(key) = resolve_css_asset_key(raw_url.trim(), base_dir)
                    && let Some(data_url) = self.data_url_for_raw(&key)
                {
                    out.push_str("url(\"");
                    out.push_str(&data_url);
                    out.push_str("\")");
                    i = end_after_paren;
                    continue;
                }
                out.push_str(&css[i..end_after_paren]);
                i = end_after_paren;
                continue;
            }

            let ch = css[i..].chars().next().expect("valid UTF-8 slice");
            out.push(ch);
            i += ch.len_utf8();
        }

        out
    }

    fn rewrite_font_face_src(&mut self, value: &str, base_dir: Option<&str>) -> String {
        let items = split_css_top_level_commas(value);
        let mut bound_items: Vec<String> = Vec::new();
        let mut fallback_items: Vec<String> = Vec::new();

        for item in items {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(url_pos) = find_ascii_case_insensitive(trimmed, "url(") {
                let (raw_url, after_paren) = parse_css_url(trimmed, url_pos);
                let url_trimmed = raw_url.trim();
                if let Some(key) = resolve_css_asset_key(url_trimmed, base_dir)
                    && let Some(data_url) = self.data_url_for_raw(&key)
                {
                    let mut rewritten = String::new();
                    rewritten.push_str(&trimmed[..url_pos]);
                    rewritten.push_str("url(\"");
                    rewritten.push_str(&data_url);
                    rewritten.push_str("\")");
                    rewritten.push_str(&trimmed[after_paren..]);
                    bound_items.push(rewritten);
                } else if url_trimmed.to_ascii_lowercase().starts_with("data:")
                    || url_trimmed.to_ascii_lowercase().starts_with("blob:")
                {
                    bound_items.push(trimmed.to_owned());
                } else {
                    fallback_items.push(trimmed.to_owned());
                }
            } else {
                // `local(...)` or other non-URL font source.
                bound_items.push(trimmed.to_owned());
            }
        }

        if !bound_items.is_empty() {
            bound_items.join(",")
        } else {
            fallback_items.join(",")
        }
    }
}

fn assemble_inner_document(rewritten_html: &str, import_map_json: Option<&str>) -> String {
    let has_charset = contains_meta_charset(rewritten_html);
    let has_viewport = contains_meta_viewport(rewritten_html);

    let mut head_injection = String::new();
    if !has_charset {
        head_injection.push_str("<meta charset=\"utf-8\">\n");
    }
    if !has_viewport {
        head_injection
            .push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    }
    head_injection.push_str(&format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{STANDALONE_EXPORT_CSP}\">\n"
    ));
    head_injection.push_str(STANDALONE_INNER_THEME_STYLE);
    head_injection.push_str(STANDALONE_INNER_RUNTIME_SCRIPT);
    if let Some(map_json) = import_map_json {
        head_injection.push_str("<script type=\"importmap\">");
        head_injection.push_str(map_json);
        head_injection.push_str("</script>\n");
    }

    if let Some(after_head_open) = find_opening_tag_end(rewritten_html, "head") {
        let mut out = String::with_capacity(rewritten_html.len() + head_injection.len());
        out.push_str(&rewritten_html[..after_head_open]);
        out.push('\n');
        out.push_str(&head_injection);
        out.push_str(&rewritten_html[after_head_open..]);
        return out;
    }

    if let Some(after_html_open) = find_opening_tag_end(rewritten_html, "html") {
        let mut out = String::with_capacity(rewritten_html.len() + head_injection.len() + 20);
        out.push_str(&rewritten_html[..after_html_open]);
        out.push_str("\n<head>\n");
        out.push_str(&head_injection);
        out.push_str("</head>");
        out.push_str(&rewritten_html[after_html_open..]);
        return out;
    }

    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n{head_injection}</head>\n<body>\n{rewritten_html}\n</body>\n</html>\n"
    )
}

fn assemble_outer_wrapper(title: &str, licenses: &[(&str, &str)], inner_html: &str) -> String {
    let trimmed_title = title.trim();
    let display_title = if trimmed_title.is_empty() {
        "Interactive visual"
    } else {
        trimmed_title
    };
    let escaped_title = escape_html_text(display_title);
    let escaped_title_attr = escape_html_attr(display_title);
    let escaped_srcdoc = escape_html_attr(inner_html);

    let mut license_comments = String::new();
    for &(key, notice) in licenses {
        let safe_key = sanitize_html_comment(key);
        let safe_notice = sanitize_html_comment(notice.trim());
        license_comments.push_str("<!-- Third-party library license notice: ");
        license_comments.push_str(&safe_key);
        license_comments.push('\n');
        license_comments.push_str(&safe_notice);
        license_comments.push_str("\n-->\n");
    }

    format!(
        "<!DOCTYPE html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta http-equiv=\"Content-Security-Policy\" content=\"{STANDALONE_EXPORT_CSP}\">\n\
<title>{escaped_title}</title>\n\
{license_comments}\
{STANDALONE_WRAPPER_STYLE}\
</head>\n\
<body>\n\
<main class=\"visual-stage\">\n\
<iframe class=\"visual-frame\" title=\"{escaped_title_attr}\" sandbox=\"allow-scripts\" referrerpolicy=\"no-referrer\" srcdoc=\"{escaped_srcdoc}\"></iframe>\n\
</main>\n\
</body>\n\
</html>\n"
    )
}

const STANDALONE_WRAPPER_STYLE: &str = r#"<style>
:root {
  color-scheme: light dark;
  --stage-bg: #f6f7f9;
  --frame-bg: #ffffff;
  --frame-border: rgba(15, 23, 42, 0.10);
  --stage-pad: clamp(8px, 2vw, 24px);
}
@media (prefers-color-scheme: dark) {
  :root {
    --stage-bg: #0f1115;
    --frame-bg: #15181e;
    --frame-border: rgba(248, 250, 252, 0.10);
  }
}
*, *::before, *::after { box-sizing: border-box; }
html, body {
  margin: 0;
  padding: 0;
  width: 100%;
  height: 100%;
  background: var(--stage-bg);
}
.visual-stage {
  width: 100%;
  height: 100%;
  padding: var(--stage-pad);
  display: flex;
  justify-content: center;
  align-items: stretch;
}
.visual-frame {
  width: 100%;
  height: 100%;
  max-width: 1600px;
  border: 1px solid var(--frame-border);
  border-radius: 10px;
  background: var(--frame-bg);
  display: block;
}
@media (max-width: 640px) {
  :root { --stage-pad: 0px; }
  .visual-frame { border: 0; border-radius: 0; }
}
</style>
"#;

const STANDALONE_INNER_THEME_STYLE: &str = r#"<style>
:root {
  --shaman-bg: #ffffff;
  --shaman-surface: #f8fafc;
  --shaman-surface-2: #f1f5f9;
  --shaman-fg: #0f172a;
  --shaman-fg-muted: #475569;
  --shaman-text: #0f172a;
  --shaman-text-muted: #475569;
  --shaman-border: rgba(15, 23, 42, 0.14);
  --shaman-accent: #2563eb;
  --shaman-success: #16a34a;
  --shaman-warning: #d97706;
  --shaman-danger: #dc2626;
  --shaman-chart-1: #2563eb;
  --shaman-chart-2: #16a34a;
  --shaman-chart-3: #d97706;
  --shaman-chart-4: #9333ea;
  --shaman-chart-5: #0891b2;
  --shaman-chart-6: #e11d48;
  --shaman-font-sans: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  --shaman-font-mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  --shaman-radius-sm: 4px;
  --shaman-radius-md: 8px;
  --shaman-radius-lg: 12px;
  --shaman-space-1: 4px;
  --shaman-space-2: 8px;
  --shaman-space-3: 12px;
  --shaman-space-4: 16px;
  --shaman-space-5: 24px;
  --shaman-space-6: 32px;
}
@media (prefers-color-scheme: dark) {
  :root {
    --shaman-bg: #15181e;
    --shaman-surface: #1c2028;
    --shaman-surface-2: #252b36;
    --shaman-fg: #f1f5f9;
    --shaman-fg-muted: #94a3b8;
    --shaman-text: #f1f5f9;
    --shaman-text-muted: #94a3b8;
    --shaman-border: rgba(248, 250, 252, 0.14);
    --shaman-accent: #60a5fa;
    --shaman-success: #4ade80;
    --shaman-warning: #fbbf24;
    --shaman-danger: #f87171;
    --shaman-chart-1: #60a5fa;
    --shaman-chart-2: #4ade80;
    --shaman-chart-3: #fbbf24;
    --shaman-chart-4: #c084fc;
    --shaman-chart-5: #22d3ee;
    --shaman-chart-6: #fb7185;
  }
}
</style>
"#;

const STANDALONE_INNER_RUNTIME_SCRIPT: &str = r#"<script>
(() => {
  const mq = typeof globalThis.matchMedia === 'function'
    ? globalThis.matchMedia('(prefers-color-scheme: dark)')
    : null;
  const getAppearance = () => (mq && mq.matches ? 'dark' : 'light');
  const api = Object.freeze({
    isPreview: false,
    get appearance() { return getAppearance(); },
    ready() {},
  });
  try {
    Object.defineProperty(globalThis, 'shaman', {
      value: api,
      writable: false,
      enumerable: true,
      configurable: false,
    });
  } catch (_) {
    globalThis.shaman = api;
  }
})();
</script>
"#;

fn is_license_key(key: &str) -> bool {
    key.rsplit('/')
        .next()
        .is_some_and(|name| name.to_ascii_uppercase().starts_with("LICENSE"))
}

fn normalize_bound_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim().split(['?', '#']).next().unwrap_or_default();
    let stripped = trimmed
        .strip_prefix("./")
        .or_else(|| trimmed.strip_prefix('/'))
        .unwrap_or(trimmed);
    if stripped.starts_with(CAPTURED_ASSET_PREFIX) || stripped.starts_with(BUNDLED_LIB_PREFIX) {
        Some(stripped.to_owned())
    } else {
        None
    }
}

fn parent_dir_key(key: &str) -> &str {
    key.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn resolve_relative_key(base_dir: &str, relative: &str) -> Option<String> {
    let clean = relative.trim().split(['?', '#']).next().unwrap_or_default();
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').collect()
    };
    for seg in clean.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn resolve_css_asset_key(raw: &str, base_dir: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.to_ascii_lowercase().starts_with("data:")
        || trimmed.to_ascii_lowercase().starts_with("blob:")
        || trimmed.to_ascii_lowercase().starts_with("http:")
        || trimmed.to_ascii_lowercase().starts_with("https:")
    {
        return None;
    }
    if let Some(key) = normalize_bound_key(trimmed) {
        return Some(key);
    }
    if let Some(dir) = base_dir {
        return resolve_relative_key(dir, trimmed);
    }
    None
}

fn find_css_declaration_end(css: &str, mut i: usize) -> usize {
    let bytes = css.as_bytes();
    while i < bytes.len() {
        if matches!(bytes[i], b'"' | b'\'') {
            i = advance_past_css_string(css, i).0;
            continue;
        }
        if matches!(bytes[i], b';' | b'}') {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn find_css_statement_end(css: &str, mut i: usize) -> usize {
    let bytes = css.as_bytes();
    while i < bytes.len() {
        if matches!(bytes[i], b'"' | b'\'') {
            i = advance_past_css_string(css, i).0;
            continue;
        }
        if bytes[i] == b';' {
            return i + 1;
        }
        if bytes[i] == b'}' {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

fn split_css_top_level_commas(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                i = advance_past_css_string(value, i).0;
                continue;
            }
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b',' if paren_depth == 0 => {
                parts.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&value[start..]);
    parts
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

fn escape_style_text(css: &str) -> String {
    // Prevent a literal `</style` inside a CSS string or comment from closing
    // the enclosing `<style>` element prematurely.
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 7 <= bytes.len() && bytes[i..i + 7].eq_ignore_ascii_case(b"</style") {
            out.push_str("<\\/style");
            i += 7;
        } else {
            let ch = css[i..].chars().next().expect("valid UTF-8");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn contains_meta_charset(html: &str) -> bool {
    find_ascii_case_insensitive(html, "charset=").is_some()
}

fn contains_meta_viewport(html: &str) -> bool {
    find_ascii_case_insensitive(html, "name=\"viewport\"").is_some()
        || find_ascii_case_insensitive(html, "name='viewport'").is_some()
}

/// Finds the byte offset immediately after the first opening `<tag ...>` tag,
/// skipping HTML comments and raw-text elements (`<script>`, `<style>`,
/// `<textarea>`, `<title>`, `<xmp>`).
fn find_opening_tag_end(html: &str, target_tag: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let rel = bytes[i..].iter().position(|&b| b == b'<')?;
        let lt = i + rel;
        if bytes[lt..].starts_with(b"<!--") {
            i = advance_past_html_comment(bytes, lt);
            continue;
        }
        let start = lt + 1;
        if start >= bytes.len() {
            return None;
        }
        if !bytes[start].is_ascii_alphabetic() {
            i = advance_past_tag_end(bytes, start);
            continue;
        }
        let mut name_end = start;
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric() || matches!(bytes[name_end], b'-' | b':'))
        {
            name_end += 1;
        }
        let tag_name = &html[start..name_end];
        let tag_close = advance_past_tag_end(bytes, name_end);
        if tag_name.eq_ignore_ascii_case(target_tag) {
            return Some(tag_close);
        }
        if tag_name.eq_ignore_ascii_case("script")
            || tag_name.eq_ignore_ascii_case("style")
            || tag_name.eq_ignore_ascii_case("textarea")
            || tag_name.eq_ignore_ascii_case("title")
            || tag_name.eq_ignore_ascii_case("xmp")
        {
            i = match find_closing_tag(html, tag_close, tag_name) {
                Some(close_start) => advance_past_tag_end(bytes, close_start + 2),
                None => bytes.len(),
            };
            continue;
        }
        i = tag_close;
    }
    None
}

fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_html_attr(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn sanitize_html_comment(input: &str) -> String {
    let mut sanitized = input.to_owned();
    while sanitized.contains("--") {
        sanitized = sanitized.replace("--", "- ");
    }
    sanitized
        .trim_start_matches(['>', '-'])
        .trim_end_matches('-')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::visual_preview::{
        BundledLibraryCatalog, PreviewInput, prepare_preview_document_with_catalog,
    };

    fn sample_measurements() -> VisualMeasurements {
        VisualMeasurements {
            viewport_width: 760,
            content_width: 760,
            content_height: 420,
            captured_height: 420,
            truncated: false,
            horizontal_overflow: false,
        }
    }

    #[test]
    fn standalone_wrapper_enforces_sandbox_csp_theme_and_excludes_branding_and_leaks() {
        let html = r#"<!DOCTYPE html>
<html>
<head><style>.card { color: var(--shaman-text); }</style></head>
<body><div class="card">Hello standalone</div><script>window.shaman.ready();</script></body>
</html>"#;
        let exported = build_standalone_html(&StandaloneExportInput {
            title: "Revenue <Q4> & \"Summary\"",
            description: "Revenue summary chart.",
            document_html: html,
            assets: &[],
            measurements: sample_measurements(),
        })
        .expect("build standalone HTML");

        assert!(exported.starts_with("<!DOCTYPE html>"));
        assert!(exported.contains("<title>Revenue &lt;Q4&gt; &amp; \"Summary\"</title>"));
        assert!(exported.contains("sandbox=\"allow-scripts\""));
        assert!(!exported.contains("allow-same-origin"));
        assert!(!exported.contains("allow-popups"));
        assert!(!exported.contains("allow-top-navigation"));
        assert!(!exported.contains("allow-forms"));
        assert!(exported.contains("connect-src 'none'"));
        assert!(exported.contains("frame-src 'none'"));
        assert!(exported.contains("prefers-color-scheme: dark"));
        assert!(exported.contains("isPreview: false"));
        assert!(exported.contains("Hello standalone"));
        // No Shaman branding or warning banner in the outer wrapper chrome.
        let (before_srcdoc, after_srcdoc) = exported.split_once("srcdoc=\"").expect("srcdoc attr");
        assert!(!before_srcdoc.to_ascii_lowercase().contains("shaman"));
        assert!(!before_srcdoc.contains("warning"));
        // Outer wrapper adapts `--frame-bg` for dark mode so authored documents
        // that declare `color-scheme: light dark` keep light text on a dark
        // surface, while documents without `color-scheme` stay light on white.
        assert!(
            before_srcdoc.contains("--frame-bg: #15181e;"),
            "outer wrapper dark media rule must define dark --frame-bg"
        );
        // Inner authored document receives `--shaman-*` CSS custom properties
        // without injecting `color-scheme: light dark` or `:where(body)` overrides.
        assert!(after_srcdoc.contains("--shaman-bg:"));
        assert!(after_srcdoc.contains("--shaman-fg:"));
        assert!(after_srcdoc.contains("--shaman-text:"));
        assert!(
            !after_srcdoc.contains("color-scheme: light dark"),
            "inner exported document must not inject color-scheme overrides"
        );
        assert!(
            !after_srcdoc.contains(":where(body)"),
            "inner exported document must not override authored body layout or colors"
        );
    }

    #[test]
    fn html_license_comment_sanitization_neutralizes_nested_dashes_and_bang_closers() {
        let notice = "> License header ---> still inside ----> and --!> and <!--> trailing---";
        let exported = build_standalone_html(&StandaloneExportInput {
            title: "License comment safety",
            description: "Verifies licence comment escaping.",
            document_html: "<!DOCTYPE html><html><head></head><body><p>ok</p></body></html>",
            assets: &[StandaloneExportAsset {
                key: "libs/example/LICENSE".to_owned(),
                mime_type: BUNDLED_LICENSE_MIME_TYPE.to_owned(),
                bytes: notice.as_bytes().to_vec(),
            }],
            measurements: sample_measurements(),
        })
        .expect("build standalone HTML");

        let (before_srcdoc, _) = exported.split_once("srcdoc=\"").expect("srcdoc attr");
        assert_eq!(
            before_srcdoc.matches("<!--").count(),
            1,
            "licence notice must produce exactly one HTML comment open: {before_srcdoc}"
        );
        assert_eq!(
            before_srcdoc.matches("-->").count(),
            1,
            "licence notice containing `--->` must not prematurely close the HTML comment: {before_srcdoc}"
        );
        assert!(
            !before_srcdoc.contains("--!>"),
            "licence notice must not emit `--!>` comment closer: {before_srcdoc}"
        );
        assert!(
            before_srcdoc.contains("still inside") && before_srcdoc.contains("trailing"),
            "licence text after `--->` must remain preserved inside the comment"
        );
    }

    #[test]
    fn head_injection_ignores_head_and_html_tokens_inside_script_and_style_blocks() {
        let snippet = r#"<script>const s = "<head>"; const h = "<html>";</script><style>/* <head> */ body { color: #111; }</style><div id="ok">hi</div>"#;
        let exported = build_standalone_html(&StandaloneExportInput {
            title: "Body snippet",
            description: "Snippet mentioning <head> and <html> inside script/style.",
            document_html: snippet,
            assets: &[],
            measurements: sample_measurements(),
        })
        .expect("build standalone HTML");

        let (_, after_srcdoc) = exported.split_once("srcdoc=\"").expect("srcdoc attr");
        let escaped_script =
            escape_html_attr(r#"<script>const s = "<head>"; const h = "<html>";</script>"#);
        let escaped_style =
            escape_html_attr(r#"<style>/* <head> */ body { color: #111; }</style>"#);
        assert!(
            after_srcdoc.contains(&escaped_script),
            "script containing `<head>` literal must remain completely intact"
        );
        assert!(
            after_srcdoc.contains(&escaped_style),
            "style containing `<head>` comment must remain completely intact"
        );
        assert!(
            after_srcdoc.contains(&escape_html_attr("<head>\n<meta charset=\"utf-8\">")),
            "body-only snippet must be wrapped in a synthesized <head> rather than injecting inside <script>"
        );
    }

    #[test]
    fn standalone_export_inlines_embedded_images_bundled_scripts_katex_fonts_esm_and_licenses() {
        let catalog = BundledLibraryCatalog::bundled();
        let doc = r#"<!DOCTYPE html>
<html>
<head>
  <link rel="stylesheet" href="shaman-lib://katex/katex.min.css">
  <script src="shaman-lib://chart.js"></script>
  <script type="importmap">
    {
      "imports": {
        "three": "shaman-lib://three",
        "three/addons/": "shaman-lib://three/addons/"
      }
    }
  </script>
</head>
<body>
  <img src="assets/deadbeef.png" alt="plot">
  <script type="module">
    import * as THREE from 'three';
    import { OrbitControls } from 'three/addons/controls/OrbitControls.js';
    import renderMath from 'shaman-lib://katex/contrib/auto-render.mjs';
    console.log(typeof THREE.Scene, typeof OrbitControls, typeof renderMath);
  </script>
</body>
</html>"#;
        // Prepare with bundled catalog (without local img lookup by swapping img after prep).
        let prep_doc = doc.replace(r#"<img src="assets/deadbeef.png" alt="plot">"#, "");
        let prepared = prepare_preview_document_with_catalog(
            &PreviewInput::InlineHtml(prep_doc),
            760,
            Err("no scope"),
            catalog,
        )
        .expect("prepare document with bundled libraries");

        let mut export_assets: Vec<StandaloneExportAsset> = prepared
            .assets
            .iter()
            .map(|a| StandaloneExportAsset {
                key: a.key.clone(),
                mime_type: a.mime_type.clone(),
                bytes: a.bytes.to_vec(),
            })
            .collect();
        export_assets.push(StandaloneExportAsset {
            key: "assets/deadbeef.png".to_owned(),
            mime_type: "image/png".to_owned(),
            bytes: vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
        });
        let doc_with_img = prepared.html.replace(
            "<body>",
            "<body><img src=\"assets/deadbeef.png\" alt=\"plot\">",
        );

        let exported = build_standalone_html(&StandaloneExportInput {
            title: "All dependencies",
            description: "Visual using Chart.js, Three.js, OrbitControls, KaTeX, and an image.",
            document_html: &doc_with_img,
            assets: &export_assets,
            measurements: sample_measurements(),
        })
        .expect("export standalone HTML");

        // Licence notices preserved as HTML comments in wrapper.
        assert!(exported.contains("Third-party library license notice: libs/chart.js/LICENSE.md"));
        assert!(exported.contains("Third-party library license notice: libs/three/LICENSE"));
        assert!(exported.contains("Third-party library license notice: libs/katex/LICENSE"));

        // Embedded image, Chart.js, KaTeX WOFF2 fonts, and ES modules inlined as data URLs.
        assert!(exported.contains("data:image/png;base64,"));
        assert!(exported.contains("data:application/javascript;base64,"));
        assert!(exported.contains("data:font/woff2;base64,"));
        assert!(exported.contains("data:text/javascript;base64,"));
        assert!(exported.contains("three/addons/controls/OrbitControls.js"));
        assert!(exported.contains("__export_mod__/libs/three/three.core.js"));
        assert!(exported.contains("__export_mod__/libs/katex/katex.mjs"));

        // Unbundled KaTeX .woff / .ttf fallback URLs stripped so offline open logs zero missing fonts.
        assert!(!exported.contains("KaTeX_Main-Regular.woff)"));
        assert!(!exported.contains("KaTeX_Main-Regular.ttf)"));
        // No unresolved relative `assets/` or `libs/` URLs left in <img src> or <script src>.
        assert!(!exported.contains("src=&quot;assets/"));
        assert!(!exported.contains("src=&quot;libs/"));
        assert!(!exported.contains("href=&quot;libs/"));
    }
}

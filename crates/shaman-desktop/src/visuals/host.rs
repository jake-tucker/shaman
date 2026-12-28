//! Pure platform-agnostic isolation policy and in-memory resource resolver for
//! interactive desktop visuals (`#1228`, `#1211`).
//!
//! Platform backends — macOS `WKWebView` (`#1228`), Windows WebView2 (`#1229`),
//! and supported Linux hosts (`#1230`) — implement [`crate::os::VisualHost`]
//! and [`crate::os::HostedVisual`] while sharing [`VisualResourceResolver`],
//! [`VISUAL_CSP_HEADER`], and [`allow_navigation`] so isolation rules are
//! uniform and unit-tested on every platform.

use std::collections::HashMap;
use std::sync::Arc;

use shaman_client_model::visuals::{VisualCapturedAsset, VisualDocumentBundle};

/// Internal custom URL scheme used strictly between a desktop web view and
/// Shaman's in-memory [`VisualResourceResolver`]. Distinct from the Markdown
/// `shaman-visual://` reference scheme.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) const VISUAL_DOCUMENT_SCHEME: &str = "shaman-visual-doc";

/// Synthetic non-routable RFC 2606 host serving the isolated document and its
/// captured assets.
#[cfg(test)]
pub(crate) const VISUAL_DOCUMENT_HOST: &str = "visual.invalid";

/// Base origin for one isolated interactive visual.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) const VISUAL_DOCUMENT_ORIGIN: &str = "shaman-visual-doc://visual.invalid/";

/// Exact main-frame entry URL loaded into the isolated web view.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) const VISUAL_DOCUMENT_URL: &str = "shaman-visual-doc://visual.invalid/index.html";

/// Synthetic non-routable RFC 2606 HTTPS origin used by Chromium-based desktop
/// hosts (Windows WebView2 `#1229`), matching `preview_visual`'s Chromium CDP
/// origin so ES modules (`<script type="module">`, Three.js, Motion) and
/// webfonts (KaTeX) load over CORS from the `sandbox allow-scripts` opaque
/// document origin while `WebResourceRequested` + DNS/proxy blackholing keep
/// every request strictly in-memory.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const VISUAL_HTTPS_DOCUMENT_ORIGIN: &str = "https://visual.shaman.invalid/";

/// Exact main-frame entry URL loaded into Chromium-based desktop web views.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const VISUAL_HTTPS_DOCUMENT_URL: &str = "https://visual.shaman.invalid/index.html";

/// Strict Content-Security-Policy matching `preview_visual`'s sandboxed
/// execution policy while allowing captured local/bundled assets strictly from
/// `shaman-visual-doc://visual.invalid/`.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) const VISUAL_CSP_HEADER: &str = "sandbox allow-scripts; \
default-src 'none'; \
script-src 'unsafe-inline' shaman-visual-doc://visual.invalid/; \
style-src 'unsafe-inline' shaman-visual-doc://visual.invalid/; \
img-src shaman-visual-doc://visual.invalid/ data: blob:; \
font-src shaman-visual-doc://visual.invalid/ data: blob:; \
media-src data: blob:; \
connect-src 'none'; \
frame-src 'none'; \
child-src 'none'; \
worker-src 'none'; \
object-src 'none'; \
base-uri 'none'; \
form-action 'none'";

/// Strict Content-Security-Policy for Chromium-based desktop web views serving
/// captured assets strictly from `https://visual.shaman.invalid/`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const VISUAL_HTTPS_CSP_HEADER: &str = "sandbox allow-scripts; \
default-src 'none'; \
script-src 'unsafe-inline' https://visual.shaman.invalid/; \
style-src 'unsafe-inline' https://visual.shaman.invalid/; \
img-src https://visual.shaman.invalid/ data: blob:; \
font-src https://visual.shaman.invalid/ data: blob:; \
media-src data: blob:; \
connect-src 'none'; \
frame-src 'none'; \
child-src 'none'; \
worker-src 'none'; \
object-src 'none'; \
base-uri 'none'; \
form-action 'none'";

/// Allowlist-only WebKit content rule list blocking every network, file, and
/// third-party URL except Shaman's synthetic visual origin and inline
/// `data:`/`blob:` subresources (which remain constrained by
/// [`VISUAL_CSP_HEADER`]).
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) const VISUAL_CONTENT_RULE_LIST_JSON: &str = r#"[
  {
    "trigger": { "url-filter": ".*" },
    "action": { "type": "block" }
  },
  {
    "trigger": { "url-filter": "^shaman-visual-doc://visual\\.invalid/" },
    "action": { "type": "ignore-previous-rules" }
  },
  {
    "trigger": { "url-filter": "^data:" },
    "action": { "type": "ignore-previous-rules" }
  },
  {
    "trigger": { "url-filter": "^blob:" },
    "action": { "type": "ignore-previous-rules" }
  }
]"#;

/// Outcome of resolving one URL requested by an embedded web view against a
/// visual's immutable captured bundle.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) enum VisualResourceResponse {
    /// Serve the exact in-memory bytes with strict security headers.
    Serve {
        mime_type: String,
        bytes: Arc<[u8]>,
        headers: Vec<(String, String)>,
    },
    /// Deny the request without touching the network or filesystem.
    Blocked(&'static str),
}

/// Pure in-memory resolver serving ONLY a published visual's captured HTML
/// document and bound assets under its configured synthetic origin.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) struct VisualResourceResolver {
    origin: &'static str,
    csp_header: &'static str,
    html: Arc<[u8]>,
    assets: HashMap<String, VisualCapturedAsset>,
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
impl VisualResourceResolver {
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "linux", test)),
        allow(dead_code)
    )]
    pub(crate) fn new(bundle: &VisualDocumentBundle) -> Self {
        Self::with_origin(bundle, VISUAL_DOCUMENT_ORIGIN, VISUAL_CSP_HEADER)
    }

    pub(crate) fn with_origin(
        bundle: &VisualDocumentBundle,
        origin: &'static str,
        csp_header: &'static str,
    ) -> Self {
        let mut assets = HashMap::with_capacity(bundle.assets.len());
        for asset in bundle.assets.iter() {
            if let Some(clean_key) = normalize_asset_path(&asset.key) {
                assets.insert(clean_key, asset.clone());
            }
        }
        Self {
            origin,
            csp_header,
            html: Arc::clone(&bundle.html),
            assets,
        }
    }

    /// Resolves `raw_url` strictly against the captured document and bound
    /// assets. Any other scheme, host, traversal, or uncaptured path is
    /// denied.
    pub(crate) fn resolve(&self, raw_url: &str) -> VisualResourceResponse {
        let Some(path) = parse_visual_origin_path(raw_url, self.origin) else {
            return VisualResourceResponse::Blocked("blocked request outside visual origin");
        };
        if path.is_empty() || path == "index.html" {
            return VisualResourceResponse::Serve {
                mime_type: "text/html; charset=utf-8".to_owned(),
                bytes: Arc::clone(&self.html),
                headers: vec![
                    (
                        "Content-Type".to_owned(),
                        "text/html; charset=utf-8".to_owned(),
                    ),
                    (
                        "Content-Security-Policy".to_owned(),
                        self.csp_header.to_owned(),
                    ),
                    ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
                    ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
                    ("Cache-Control".to_owned(), "no-store".to_owned()),
                ],
            };
        }
        let Some(clean_key) = normalize_asset_path(path) else {
            return VisualResourceResponse::Blocked("blocked unsafe visual asset path");
        };
        let Some(asset) = self.assets.get(&clean_key) else {
            return VisualResourceResponse::Blocked("blocked uncaptured visual resource");
        };
        let mime = if asset.mime_type.is_empty() {
            "application/octet-stream".to_owned()
        } else {
            asset.mime_type.clone()
        };
        VisualResourceResponse::Serve {
            mime_type: mime.clone(),
            bytes: Arc::clone(&asset.bytes),
            headers: vec![
                ("Content-Type".to_owned(), mime),
                ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
                ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
                ("Cache-Control".to_owned(), "no-store".to_owned()),
                // Required so Chromium/WebView2 allows CORS-mode captured assets (ES modules,
                // KaTeX webfonts) from the opaque `sandbox allow-scripts` document origin,
                // matching `preview_visual`'s CDP FulfillRequest headers.
                ("Access-Control-Allow-Origin".to_owned(), "*".to_owned()),
            ],
        }
    }
}

/// Whether a web view navigation action to `raw_url` is permitted for
/// [`VISUAL_DOCUMENT_URL`].
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) fn allow_navigation(raw_url: &str, is_main_frame: bool) -> bool {
    allow_navigation_for_url(raw_url, VISUAL_DOCUMENT_URL, is_main_frame)
}

/// Whether a web view navigation action to `raw_url` is permitted for
/// `expected_document_url`.
///
/// Only main-frame loads of `expected_document_url` (including same-document
/// `#fragment` jumps on that exact document) are allowed. Every external URL,
/// filesystem URL, custom scheme, subframe navigation, or navigation away from
/// the visual document is denied.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) fn allow_navigation_for_url(
    raw_url: &str,
    expected_document_url: &str,
    is_main_frame: bool,
) -> bool {
    if !is_main_frame {
        return false;
    }
    let without_fragment = raw_url.split('#').next().unwrap_or("");
    without_fragment.eq_ignore_ascii_case(expected_document_url)
}

/// Whether a web view navigation response from `raw_url` is permitted.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", test)),
    allow(dead_code)
)]
pub(crate) fn allow_navigation_response(raw_url: &str, is_for_main_frame: bool) -> bool {
    allow_navigation(raw_url, is_for_main_frame)
}

/// Extracts the path portion of a URL strictly matching `<origin><path>`,
/// stripping any `#fragment` or `?query` only after verifying exact scheme and
/// host.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
fn parse_visual_origin_path<'a>(raw_url: &'a str, origin: &str) -> Option<&'a str> {
    let trimmed = raw_url.trim();
    let prefix_len = origin.len();
    let prefix = trimmed.get(..prefix_len)?;
    if !prefix.eq_ignore_ascii_case(origin) {
        return None;
    }
    let rest = &trimmed[prefix_len..];
    let without_fragment = rest.split('#').next().unwrap_or("");
    let path = without_fragment.split('?').next().unwrap_or("");
    Some(path)
}

/// Normalizes a relative asset key (for example `assets/abc.png` or
/// `/assets/abc.png`) and rejects traversal (`..`), backslashes, NUL bytes, or
/// empty segments.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux", test)),
    allow(dead_code)
)]
fn normalize_asset_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.bytes().any(|b| b == 0 || b < 0x20) {
        return None;
    }
    let mut segments = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        segments.push(part);
    }
    Some(segments.join("/"))
}

/// Maximum PNG snapshot payload accepted from a native web view (32 MiB),
/// matching Rune's `ClipboardImage::from_png` limit so `Copy image` never
/// silently drops an oversized snapshot while announcing success.
pub(crate) const MAX_CAPTURE_PNG_BYTES: usize = 32 * 1024 * 1024;

/// Validates that `bytes` begins with a complete PNG signature and `IHDR` header
/// describing non-zero image dimensions `(width, height)` within
/// [`MAX_CAPTURE_PNG_BYTES`].
pub(crate) fn validate_png_bytes(bytes: &[u8]) -> Result<(u32, u32), String> {
    const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() > MAX_CAPTURE_PNG_BYTES {
        return Err("Captured visual PNG exceeded maximum supported size.".to_owned());
    }
    if bytes.len() < 24 || &bytes[..8] != PNG_SIGNATURE {
        return Err("Snapshot did not contain valid PNG image data.".to_owned());
    }
    if &bytes[12..16] != b"IHDR" {
        return Err("Snapshot PNG header was malformed.".to_owned());
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return Err("Snapshot PNG had zero dimensions.".to_owned());
    }
    Ok((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bundle() -> VisualDocumentBundle {
        VisualDocumentBundle {
            html: Arc::from(b"<!doctype html><h1>Chart</h1><img src=\"assets/abc.png\">".to_vec()),
            assets: Arc::from(vec![VisualCapturedAsset {
                key: "assets/abc.png".to_owned(),
                content_hash: "abc".to_owned(),
                mime_type: "image/png".to_owned(),
                bytes: Arc::from(b"\x89PNG\r\n\x1a\n".to_vec()),
            }]),
        }
    }

    #[test]
    fn resource_resolver_serves_only_captured_document_and_assets_with_strict_csp() {
        assert_eq!(
            VISUAL_DOCUMENT_ORIGIN,
            format!("{VISUAL_DOCUMENT_SCHEME}://{VISUAL_DOCUMENT_HOST}/")
        );
        let resolver = VisualResourceResolver::new(&sample_bundle());

        match resolver.resolve(VISUAL_DOCUMENT_URL) {
            VisualResourceResponse::Serve {
                mime_type,
                bytes,
                headers,
            } => {
                assert_eq!(mime_type, "text/html; charset=utf-8");
                assert!(bytes.starts_with(b"<!doctype html>"));
                let csp = headers
                    .iter()
                    .find(|(k, _)| k == "Content-Security-Policy")
                    .map(|(_, v)| v.as_str())
                    .expect("CSP header");
                assert!(csp.contains("sandbox allow-scripts"));
                assert!(csp.contains("default-src 'none'"));
                assert!(csp.contains("connect-src 'none'"));
                assert!(csp.contains("frame-src 'none'"));
                assert!(csp.contains("form-action 'none'"));
            }
            other => panic!("expected Serve for index.html, got {other:?}"),
        }

        match resolver.resolve("shaman-visual-doc://visual.invalid/assets/abc.png") {
            VisualResourceResponse::Serve {
                mime_type,
                bytes,
                headers,
            } => {
                assert_eq!(mime_type, "image/png");
                assert_eq!(&*bytes, b"\x89PNG\r\n\x1a\n");
                assert!(
                    headers
                        .iter()
                        .any(|(k, v)| k == "Access-Control-Allow-Origin" && v == "*"),
                    "captured assets must allow opaque-origin CORS loads"
                );
            }
            other => panic!("expected Serve for captured asset, got {other:?}"),
        }

        for blocked in [
            "https://example.com/script.js",
            "http://127.0.0.1:8080/v1/sessions",
            "file:///etc/passwd",
            "shaman-visual-doc://evil.invalid/index.html",
            "shaman-visual-doc://visual.invalid/assets/missing.png",
            "shaman-visual-doc://visual.invalid/assets/../secret.txt",
            "shaman-visual-doc://visual.invalid/assets\\abc.png",
            "shaman-visual://vis_0123456789abcdef0123456789abcdef",
        ] {
            assert!(
                matches!(
                    resolver.resolve(blocked),
                    VisualResourceResponse::Blocked(_)
                ),
                "expected {blocked} to be blocked"
            );
        }
    }

    #[test]
    fn navigation_policy_allows_only_main_frame_visual_document() {
        assert!(allow_navigation(VISUAL_DOCUMENT_URL, true));
        assert!(allow_navigation(
            "shaman-visual-doc://visual.invalid/index.html#details",
            true
        ));
        assert!(!allow_navigation(VISUAL_DOCUMENT_URL, false));
        for denied in [
            "https://example.com/",
            "http://127.0.0.1:41234/v1/health",
            "file:///Users/test/secret.html",
            "mailto:test@example.com",
            "javascript:alert(1)",
            "about:blank",
            "shaman-visual-doc://visual.invalid/assets/abc.png",
            "shaman-visual-doc://other.invalid/index.html",
        ] {
            assert!(
                !allow_navigation(denied, true),
                "expected navigation to {denied} to be denied"
            );
            assert!(
                !allow_navigation_response(denied, true),
                "expected response from {denied} to be denied"
            );
        }
    }

    #[test]
    fn webkit_content_rule_list_is_valid_json_allowlist() {
        let rules: serde_json::Value =
            serde_json::from_str(VISUAL_CONTENT_RULE_LIST_JSON).expect("valid JSON");
        let list = rules.as_array().expect("rule array");
        assert!(list.len() >= 4);
        assert_eq!(list[0]["trigger"]["url-filter"], ".*");
        assert_eq!(list[0]["action"]["type"], "block");
        assert_eq!(
            list[1]["trigger"]["url-filter"],
            "^shaman-visual-doc://visual\\.invalid/"
        );
        assert_eq!(list[1]["action"]["type"], "ignore-previous-rules");
    }

    #[test]
    fn https_visual_origin_resolver_enforces_same_strict_csp_and_isolation() {
        let resolver = VisualResourceResolver::with_origin(
            &sample_bundle(),
            VISUAL_HTTPS_DOCUMENT_ORIGIN,
            VISUAL_HTTPS_CSP_HEADER,
        );
        match resolver.resolve(VISUAL_HTTPS_DOCUMENT_URL) {
            VisualResourceResponse::Serve { headers, .. } => {
                let csp = headers
                    .iter()
                    .find(|(k, _)| k == "Content-Security-Policy")
                    .map(|(_, v)| v.as_str())
                    .expect("CSP header");
                assert!(csp.contains("sandbox allow-scripts"));
                assert!(csp.contains("script-src 'unsafe-inline' https://visual.shaman.invalid/"));
                assert!(csp.contains("connect-src 'none'"));
            }
            other => panic!("expected Serve for https index.html, got {other:?}"),
        }
        assert!(matches!(
            resolver.resolve("https://visual.shaman.invalid/assets/abc.png"),
            VisualResourceResponse::Serve { .. }
        ));
        for blocked in [
            "https://example.com/index.html",
            "https://visual.shaman.invalid/assets/missing.png",
            "http://visual.shaman.invalid/index.html",
            "shaman-visual-doc://visual.invalid/index.html",
        ] {
            assert!(
                matches!(
                    resolver.resolve(blocked),
                    VisualResourceResponse::Blocked(_)
                ),
                "expected {blocked} to be blocked"
            );
        }
        assert!(allow_navigation_for_url(
            VISUAL_HTTPS_DOCUMENT_URL,
            VISUAL_HTTPS_DOCUMENT_URL,
            true
        ));
        assert!(allow_navigation_for_url(
            "https://visual.shaman.invalid/index.html#section",
            VISUAL_HTTPS_DOCUMENT_URL,
            true
        ));
        assert!(!allow_navigation_for_url(
            "https://example.com/",
            VISUAL_HTTPS_DOCUMENT_URL,
            true
        ));
        assert!(!allow_navigation_for_url(
            VISUAL_HTTPS_DOCUMENT_URL,
            VISUAL_HTTPS_DOCUMENT_URL,
            false
        ));
    }

    #[test]
    fn validate_png_bytes_accepts_valid_png_and_rejects_empty_or_corrupt_data() {
        let mut valid = Vec::new();
        valid.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        valid.extend_from_slice(&13u32.to_be_bytes());
        valid.extend_from_slice(b"IHDR");
        valid.extend_from_slice(&320u32.to_be_bytes());
        valid.extend_from_slice(&180u32.to_be_bytes());
        assert_eq!(validate_png_bytes(&valid), Ok((320, 180)));

        assert!(validate_png_bytes(&[]).is_err());
        assert!(validate_png_bytes(b"not a png").is_err());

        let mut zero_w = valid.clone();
        zero_w[16..20].copy_from_slice(&0u32.to_be_bytes());
        assert!(validate_png_bytes(&zero_w).is_err());

        let mut oversized = valid;
        oversized.resize(MAX_CAPTURE_PNG_BYTES + 1, 0);
        assert!(validate_png_bytes(&oversized).is_err());
    }
}

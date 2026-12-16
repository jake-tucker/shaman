//! Reusable desktop interactive visual hosting interface and strict virtual
//! origin isolation policy (`#1228`, `#1211`).
//!
//! Platform backends — macOS `WKWebView` (`#1228`), Windows WebView2 (`#1229`),
//! supported Linux hosts (`#1230`), the fail-closed unavailable fallback, and
//! the headless recording stand-in — implement [`VisualHost`] and
//! [`HostedVisual`]. Every backend consumes [`VisualResourceResolver`],
//! [`VISUAL_CSP_HEADER`], and [`allow_navigation`] so isolation rules are
//! uniform and unit-tested on every platform.

#[cfg(any(debug_assertions, test))]
use std::cell::RefCell;
use std::collections::HashMap;
#[cfg(any(debug_assertions, test))]
use std::rc::Rc;
use std::sync::Arc;

use rune::NativeView;
#[cfg(any(debug_assertions, test))]
use rune::NativeViewId;
use shaman_client_model::visuals::{VisualCapturedAsset, VisualDocumentBundle};

use super::VisualKey;
use super::theme_css::VisualThemeCss;

/// Internal custom URL scheme used strictly between a desktop web view and
/// Shaman's in-memory [`VisualResourceResolver`]. Distinct from the Markdown
/// `shaman-visual://` reference scheme.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) const VISUAL_DOCUMENT_SCHEME: &str = "shaman-visual-doc";

/// Synthetic non-routable RFC 2606 host serving the isolated document and its
/// captured assets.
#[cfg(test)]
pub(crate) const VISUAL_DOCUMENT_HOST: &str = "visual.invalid";

/// Base origin for one isolated interactive visual.
pub(crate) const VISUAL_DOCUMENT_ORIGIN: &str = "shaman-visual-doc://visual.invalid/";

/// Exact main-frame entry URL loaded into the isolated web view.
pub(crate) const VISUAL_DOCUMENT_URL: &str = "shaman-visual-doc://visual.invalid/index.html";

/// Strict Content-Security-Policy matching `preview_visual`'s sandboxed
/// execution policy while allowing captured local/bundled assets strictly from
/// `shaman-visual-doc://visual.invalid/`.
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

/// Allowlist-only WebKit content rule list blocking every network, file, and
/// third-party URL except Shaman's synthetic visual origin and inline
/// `data:`/`blob:` subresources (which remain constrained by
/// [`VISUAL_CSP_HEADER`]).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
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

/// Whether interactive visual hosting can enforce isolation on this host right
/// now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum VisualHostAvailability {
    /// Native isolated web views can be created and hosted inside Rune
    /// [`NativeView`] slots.
    Available,
    /// Interactive hosting is unavailable or cannot enforce isolation; callers
    /// fail closed to the stored still preview.
    Unavailable(String),
}

/// Lifecycle event reported by a mounted [`HostedVisual`] back to the window.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) enum VisualInstanceEvent {
    /// Initial navigation finished and the live visual is ready to present.
    Ready,
    /// Isolation enforcement or web content execution failed; fail closed to
    /// the stored still preview.
    Failed(String),
}

/// Immutable payload and initial configuration handed to [`VisualHost::mount`].
#[derive(Clone, Debug)]
#[cfg_attr(
    not(any(target_os = "macos", debug_assertions, test)),
    allow(dead_code)
)]
pub(crate) struct VisualMountRequest {
    pub(crate) key: VisualKey,
    pub(crate) title: String,
    pub(crate) bundle: VisualDocumentBundle,
    pub(crate) theme: VisualThemeCss,
    pub(crate) initial_size: [f32; 2],
}

/// One live native web view hosted inside a Rune [`NativeView`] slot.
///
/// Dropping a `HostedVisual` tears down the native web view, removes it from
/// its Rune container subview, and releases its ephemeral data store.
pub(crate) trait HostedVisual {
    /// Drains pending lifecycle events emitted since the previous frame.
    fn poll_events(&mut self) -> Vec<VisualInstanceEvent>;

    /// Pushes updated CSS custom properties into the running document without
    /// reloading or losing interaction state.
    fn apply_theme(&mut self, theme: &VisualThemeCss);

    /// Reloads the captured published document from its initial authored state.
    fn restart(&mut self, theme: &VisualThemeCss);
}

/// OS service mounting isolated interactive visuals into Rune [`NativeView`]
/// slots (`Services::visual_host`).
pub(crate) trait VisualHost {
    /// Whether this host can enforce isolation and mount interactive visuals.
    fn availability(&self) -> VisualHostAvailability;

    /// Mounts an isolated web view serving only `request.bundle` into `slot`,
    /// invoking `wake` whenever lifecycle events arrive so Rune polls again.
    ///
    /// Must fail closed (`Err`) whenever isolation cannot be enforced.
    fn mount(
        &mut self,
        slot: &NativeView,
        request: VisualMountRequest,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn HostedVisual>, String>;
}

/// Fail-closed visual host used on platforms where isolated native web view
/// embedding is not yet implemented (`#1229` Windows, `#1230` Linux).
#[cfg(not(target_os = "macos"))]
pub(crate) struct UnavailableVisualHost {
    reason: String,
}

#[cfg(not(target_os = "macos"))]
impl UnavailableVisualHost {
    pub(crate) fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl VisualHost for UnavailableVisualHost {
    fn availability(&self) -> VisualHostAvailability {
        VisualHostAvailability::Unavailable(self.reason.clone())
    }

    fn mount(
        &mut self,
        _slot: &NativeView,
        _request: VisualMountRequest,
        _wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn HostedVisual>, String> {
        Err(self.reason.clone())
    }
}

/// Outcome of resolving one URL requested by an embedded web view against a
/// visual's immutable captured bundle.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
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
/// document and bound assets under [`VISUAL_DOCUMENT_ORIGIN`].
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) struct VisualResourceResolver {
    html: Arc<[u8]>,
    assets: HashMap<String, VisualCapturedAsset>,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl VisualResourceResolver {
    pub(crate) fn new(bundle: &VisualDocumentBundle) -> Self {
        let mut assets = HashMap::with_capacity(bundle.assets.len());
        for asset in bundle.assets.iter() {
            if let Some(clean_key) = normalize_asset_path(&asset.key) {
                assets.insert(clean_key, asset.clone());
            }
        }
        Self {
            html: Arc::clone(&bundle.html),
            assets,
        }
    }

    /// Resolves `raw_url` strictly against the captured document and bound
    /// assets. Any other scheme, host, traversal, or uncaptured path is
    /// denied.
    pub(crate) fn resolve(&self, raw_url: &str) -> VisualResourceResponse {
        let Some(path) = parse_visual_origin_path(raw_url) else {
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
                        VISUAL_CSP_HEADER.to_owned(),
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
            ],
        }
    }
}

/// Whether a web view navigation action to `raw_url` is permitted.
///
/// Only main-frame loads of [`VISUAL_DOCUMENT_URL`] (including same-document
/// `#fragment` jumps on that exact document) are allowed. Every external URL,
/// filesystem URL, custom scheme, subframe navigation, or navigation away from
/// the visual document is denied.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn allow_navigation(raw_url: &str, is_main_frame: bool) -> bool {
    if !is_main_frame {
        return false;
    }
    let without_fragment = raw_url.split('#').next().unwrap_or("");
    without_fragment.eq_ignore_ascii_case(VISUAL_DOCUMENT_URL)
}

/// Whether a web view navigation response from `raw_url` is permitted.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn allow_navigation_response(raw_url: &str, is_for_main_frame: bool) -> bool {
    allow_navigation(raw_url, is_for_main_frame)
}

/// Extracts the path portion of a URL strictly matching
/// `shaman-visual-doc://visual.invalid/<path>`, stripping any `#fragment` or
/// `?query` only after verifying exact scheme and host.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn parse_visual_origin_path(raw_url: &str) -> Option<&str> {
    let trimmed = raw_url.trim();
    let prefix_len = VISUAL_DOCUMENT_ORIGIN.len();
    let prefix = trimmed.get(..prefix_len)?;
    if !prefix.eq_ignore_ascii_case(VISUAL_DOCUMENT_ORIGIN) {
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
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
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

// ---------------------------------------------------------------------------
// Recording stand-in for headless desktop tests and debug scenes
// ---------------------------------------------------------------------------

/// Recorded state of one mounted visual instance inside [`RecordingVisualHost`].
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
#[derive(Clone, Debug)]
pub(crate) struct RecordedMountedVisual {
    pub(crate) id: usize,
    pub(crate) key: VisualKey,
    pub(crate) title: String,
    pub(crate) view_id: NativeViewId,
    pub(crate) bundle: VisualDocumentBundle,
    pub(crate) initial_size: [f32; 2],
    pub(crate) themes: Vec<VisualThemeCss>,
    pub(crate) restarts: Vec<VisualThemeCss>,
    pub(crate) dropped: bool,
}

#[cfg(any(debug_assertions, test))]
struct RecordingHostInner {
    availability: VisualHostAvailability,
    fail_mounts: Option<String>,
    auto_ready: bool,
    mounts: Vec<RecordedMountedVisual>,
    queues: Vec<Vec<VisualInstanceEvent>>,
    wakers: Vec<Arc<dyn Fn() + Send + Sync>>,
}

#[cfg(any(debug_assertions, test))]
impl Default for RecordingHostInner {
    fn default() -> Self {
        Self {
            availability: VisualHostAvailability::Available,
            fail_mounts: None,
            auto_ready: false,
            mounts: Vec::new(),
            queues: Vec::new(),
            wakers: Vec::new(),
        }
    }
}

/// Test handle for inspecting and driving [`RecordingVisualHost`] in headless
/// desktop tests.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
#[derive(Clone, Default)]
pub(crate) struct RecordedVisualHost {
    inner: Rc<RefCell<RecordingHostInner>>,
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "scenes take the window's own services")
)]
impl RecordedVisualHost {
    /// Poses the host's availability (e.g. `Unavailable(...)` to verify still
    /// fallback on unsupported/unsafe hosts).
    pub(crate) fn set_availability(&self, availability: VisualHostAvailability) {
        self.inner.borrow_mut().availability = availability;
    }

    /// Causes subsequent [`VisualHost::mount`] calls to fail closed with
    /// `reason` (simulating isolation setup failure at mount time).
    pub(crate) fn set_fail_mounts(&self, reason: Option<String>) {
        self.inner.borrow_mut().fail_mounts = reason;
    }

    /// When `true`, newly mounted visuals immediately queue
    /// [`VisualInstanceEvent::Ready`].
    pub(crate) fn set_auto_ready(&self, auto_ready: bool) {
        self.inner.borrow_mut().auto_ready = auto_ready;
    }

    /// Returns a snapshot of every visual mount recorded so far, in order.
    pub(crate) fn mounts(&self) -> Vec<RecordedMountedVisual> {
        self.inner.borrow().mounts.clone()
    }

    /// Pushes `event` into the `mount_id`th mounted visual's event queue and
    /// invokes its Rune waker.
    pub(crate) fn emit(&self, mount_id: usize, event: VisualInstanceEvent) {
        let wake = {
            let mut inner = self.inner.borrow_mut();
            if let Some(queue) = inner.queues.get_mut(mount_id) {
                queue.push(event);
            }
            inner.wakers.get(mount_id).cloned()
        };
        if let Some(wake) = wake {
            wake();
        }
    }
}

#[cfg(any(debug_assertions, test))]
#[derive(Default)]
pub(crate) struct RecordingVisualHost {
    recorded: RecordedVisualHost,
}

#[cfg(any(debug_assertions, test))]
impl RecordingVisualHost {
    pub(crate) fn new() -> (Self, RecordedVisualHost) {
        let recorded = RecordedVisualHost::default();
        (
            Self {
                recorded: recorded.clone(),
            },
            recorded,
        )
    }
}

#[cfg(any(debug_assertions, test))]
struct RecordingHostedVisual {
    id: usize,
    inner: Rc<RefCell<RecordingHostInner>>,
}

#[cfg(any(debug_assertions, test))]
impl HostedVisual for RecordingHostedVisual {
    fn poll_events(&mut self) -> Vec<VisualInstanceEvent> {
        let mut inner = self.inner.borrow_mut();
        inner
            .queues
            .get_mut(self.id)
            .map(std::mem::take)
            .unwrap_or_default()
    }

    fn apply_theme(&mut self, theme: &VisualThemeCss) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mount) = inner.mounts.get_mut(self.id) {
            mount.themes.push(theme.clone());
        }
    }

    fn restart(&mut self, theme: &VisualThemeCss) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mount) = inner.mounts.get_mut(self.id) {
            mount.restarts.push(theme.clone());
        }
        if inner.auto_ready
            && let Some(queue) = inner.queues.get_mut(self.id)
        {
            queue.push(VisualInstanceEvent::Ready);
        }
    }
}

#[cfg(any(debug_assertions, test))]
impl Drop for RecordingHostedVisual {
    fn drop(&mut self) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mount) = inner.mounts.get_mut(self.id) {
            mount.dropped = true;
        }
    }
}

#[cfg(any(debug_assertions, test))]
impl VisualHost for RecordingVisualHost {
    fn availability(&self) -> VisualHostAvailability {
        self.recorded.inner.borrow().availability.clone()
    }

    fn mount(
        &mut self,
        slot: &NativeView,
        request: VisualMountRequest,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Box<dyn HostedVisual>, String> {
        let mut inner = self.recorded.inner.borrow_mut();
        if let VisualHostAvailability::Unavailable(reason) = &inner.availability {
            return Err(reason.clone());
        }
        if let Some(reason) = &inner.fail_mounts {
            return Err(reason.clone());
        }
        let id = inner.mounts.len();
        inner.mounts.push(RecordedMountedVisual {
            id,
            key: request.key,
            title: request.title,
            view_id: slot.id(),
            bundle: request.bundle,
            initial_size: request.initial_size,
            themes: vec![request.theme],
            restarts: Vec::new(),
            dropped: false,
        });
        let initial_events = if inner.auto_ready {
            vec![VisualInstanceEvent::Ready]
        } else {
            Vec::new()
        };
        inner.queues.push(initial_events);
        inner.wakers.push(wake);
        Ok(Box::new(RecordingHostedVisual {
            id,
            inner: Rc::clone(&self.recorded.inner),
        }))
    }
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
                mime_type, bytes, ..
            } => {
                assert_eq!(mime_type, "image/png");
                assert_eq!(&*bytes, b"\x89PNG\r\n\x1a\n");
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
}

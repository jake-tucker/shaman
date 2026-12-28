//! Sandboxed Chrome Headless Shell execution over Chrome DevTools Protocol
//! (CDP) for isolated inline HTML previews.
//!
//! Security & isolation layers enforced on every preview run:
//! 1. Chromium's OS sandbox stays enabled (never passes any flag from
//!    [`FORBIDDEN_SANDBOX_FLAGS`]).
//! 2. Fresh temporary `--user-data-dir` and scrubbed child environment so no
//!    Shaman credentials, Broker tokens, or user profiles enter the browser.
//! 3. Contained in a [`ProcessTree`] (`Descendants::EndWithRoot`) so every
//!    Chromium helper/renderer process terminates on completion, timeout, or
//!    cancellation.
//! 4. Network-denying launch flags (`--host-resolver-rules=MAP * ~NOTFOUND`,
//!    invalid proxy + `--proxy-bypass-list=<-loopback>`, and
//!    `--force-webrtc-ip-handling-policy=disable_non_proxied_udp` to deny
//!    WebRTC non-proxied UDP ICE even to IP literals) plus an incognito
//!    browser context.
//! 5. CDP `Fetch.enable` fails every request except the single initial
//!    synthetic document (`https://preview.shaman.invalid/index.html`) and
//!    non-document `data:`/`blob:` subresources.
//! 6. Restrictive HTTP `Content-Security-Policy` with `sandbox allow-scripts`
//!    (opaque origin: blocks cookies, storage, popups, forms, and navigation)
//!    and `default-src 'none'; connect-src 'none'; frame-src 'none'`.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use base64::Engine as _;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt as _, BufReader},
    process::Command,
};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::{
    CapturedAssetKind, CapturedVisualAsset, MAX_CAPTURE_HEIGHT_PX, MAX_CONSOLE_ENTRIES,
    MAX_EXCEPTION_ENTRIES, MAX_RESOURCE_ISSUES, MAX_RESOURCE_URL_CHARS, PreviewError,
    PreviewRenderOutput, PreviewRequest, PreviewViewportRenderOutput, PreviewViewportSpec,
    VisualPreviewRunner, document_references_shaman_ready, is_valid_png, truncate_chars,
};
use crate::{
    preview_browser::{
        FORBIDDEN_SANDBOX_FLAGS, HostSpec, InstalledState, LaunchFailure, PreviewBrowserManager,
        classify_launch_failure,
    },
    process_tree::{Descendants, ProcessTree},
    protocol::{
        PreviewAppearance, PreviewConsoleEntry, PreviewReadiness, PreviewReadinessKind,
        PreviewResourceIssue, PreviewScriptException,
    },
};

/// Synthetic origin base used to serve the isolated HTML document and its
/// memory-captured image assets via CDP `Fetch.fulfillRequest`. Never resolves
/// on any network (`.invalid` TLD).
const PREVIEW_ORIGIN_BASE: &str = "https://preview.shaman.invalid/";

/// Synthetic URL of the single isolated HTML document.
const PREVIEW_ORIGIN_URL: &str = "https://preview.shaman.invalid/index.html";

/// Strict Content-Security-Policy header applied to the previewed document.
///
/// `sandbox allow-scripts` gives the page an opaque (`null`) origin that
/// denies storage, cookies, popups, forms, and top-level navigation while
/// still allowing local JS, DOM, SVG, Canvas, and CSS animations. Captured
/// local images are served strictly from memory under
/// `https://preview.shaman.invalid/assets/`, and only explicitly requested
/// verified bundled libraries are served from memory under
/// `https://preview.shaman.invalid/libs/`.
pub const PREVIEW_CSP_HEADER: &str = "sandbox allow-scripts; \
    default-src 'none'; \
    script-src 'unsafe-inline' https://preview.shaman.invalid/libs/; \
    style-src 'unsafe-inline' https://preview.shaman.invalid/libs/; \
    img-src https://preview.shaman.invalid/assets/ https://preview.shaman.invalid/libs/ data: blob:; \
    font-src https://preview.shaman.invalid/libs/ data: blob:; \
    media-src data: blob:; \
    connect-src 'none'; \
    frame-src 'none'; \
    child-src 'none'; \
    worker-src 'none'; \
    object-src 'none'; \
    base-uri 'none'; \
    form-action 'none'";

/// Initial viewport height for measuring true content height before resizing
/// to the dynamic probe height.
const INITIAL_MEASURE_HEIGHT_PX: u32 = 600;

/// Second viewport height used to detect JS-driven viewport-height sizing
/// feedback loops (`+300 px`).
const PROBE_MEASURE_HEIGHT_PX: u32 = 900;

/// Minimum growth in measured content height (out of the +300 px viewport bump)
/// that indicates a dynamic viewport-height feedback loop.
const DYNAMIC_VH_GROWTH_THRESHOLD_PX: u32 = 240;

/// Isolated V8 world name used for CSP violation collection and DOM measurement
/// so untrusted page scripts cannot tamper with Shaman's probe.
const ISOLATED_WORLD_NAME: &str = "shaman_preview_probe";

/// Private CDP `Runtime.addBinding` name captured and deleted by the bootstrap
/// IIFE before any page script executes.
const PREVIEW_SIGNAL_BINDING: &str = "__shaman_preview_signal";

/// Per-viewport headroom reserved for target creation, dynamic viewport-height
/// probing, and PNG screenshot capture when budgeting readiness waits across
/// multiple viewports inside a single preview execution timeout.
const CAPTURE_HEADROOM_PER_VIEWPORT: Duration = Duration::from_millis(750);

/// Maximum stderr bytes retained for launch failure diagnostics.
const MAX_STDERR_BYTES: usize = 16 * 1024;

/// Builds the command-line arguments for launching sandboxed Chrome Headless
/// Shell to render an isolated visual preview. Never includes any flag from
/// [`FORBIDDEN_SANDBOX_FLAGS`].
pub fn isolated_preview_args(user_data_dir: &Path, viewport_width: u32) -> Vec<OsString> {
    let mut user_data_arg = OsString::from("--user-data-dir=");
    user_data_arg.push(user_data_dir.as_os_str());
    let args = vec![
        user_data_arg,
        OsString::from("--remote-debugging-port=0"),
        OsString::from("--disable-gpu"),
        OsString::from("--no-first-run"),
        OsString::from("--no-default-browser-check"),
        OsString::from("--disable-background-networking"),
        OsString::from("--disable-breakpad"),
        OsString::from("--disable-component-update"),
        OsString::from("--disable-extensions"),
        OsString::from("--disable-sync"),
        OsString::from("--disable-default-apps"),
        OsString::from("--disable-dev-shm-usage"),
        OsString::from(
            "--disable-features=Translate,MediaRouter,OptimizationHints,BackForwardCache",
        ),
        OsString::from("--mute-audio"),
        OsString::from("--hide-scrollbars"),
        OsString::from("--host-resolver-rules=MAP * ~NOTFOUND"),
        OsString::from("--proxy-server=http://127.0.0.1:0"),
        OsString::from("--proxy-bypass-list=<-loopback>"),
        OsString::from("--force-webrtc-ip-handling-policy=disable_non_proxied_udp"),
        OsString::from(format!(
            "--window-size={viewport_width},{INITIAL_MEASURE_HEIGHT_PX}"
        )),
        OsString::from("about:blank"),
    ];
    debug_assert!(
        args.iter().all(|arg| {
            let text = arg.to_string_lossy();
            !FORBIDDEN_SANDBOX_FLAGS
                .iter()
                .any(|forbidden| text == *forbidden || text.starts_with(&format!("{forbidden}=")))
        }),
        "isolated preview args must never disable Chromium sandboxing"
    );
    args
}

/// Production [`VisualPreviewRunner`] backed by Shaman's managed Chrome
/// Headless Shell installation.
#[derive(Clone)]
pub struct RealVisualPreviewRunner {
    browser: PreviewBrowserManager,
    host: HostSpec,
}

impl RealVisualPreviewRunner {
    pub fn new(browser: PreviewBrowserManager) -> Self {
        Self {
            browser,
            host: HostSpec::current(),
        }
    }

    pub fn with_host(mut self, host: HostSpec) -> Self {
        self.host = host;
        self
    }
}

#[async_trait]
impl VisualPreviewRunner for RealVisualPreviewRunner {
    async fn render(
        &self,
        request: &PreviewRequest,
        timeout: Duration,
    ) -> Result<PreviewRenderOutput, PreviewError> {
        let browser = self.browser.clone();
        let installed = tokio::task::spawn_blocking(move || browser.installed())
            .await
            .map_err(|error| {
                PreviewError::ExecutionFailed(format!(
                    "failed to inspect managed preview browser installation: {error}"
                ))
            })?;

        let executable_path = match installed {
            Ok(InstalledState::Ready(ready)) => ready.executable_path,
            Ok(InstalledState::NotInstalled) => {
                return Err(PreviewError::BrowserUnavailable {
                    reason: "the managed preview browser is not installed on this server"
                        .to_owned(),
                    remedy: "Install it with `shaman server preview-browser install` (or check \
                             `shaman server preview-browser diagnose`)."
                        .to_owned(),
                });
            }
            Ok(InstalledState::Corrupt { reason, .. }) => {
                return Err(PreviewError::BrowserUnavailable {
                    reason: format!(
                        "the managed preview browser installation is corrupt ({reason})"
                    ),
                    remedy: "Repair it with `shaman server preview-browser install --force`."
                        .to_owned(),
                });
            }
            Err(unsupported) => {
                return Err(PreviewError::BrowserUnavailable {
                    reason: unsupported.to_string(),
                    remedy: "Interactive HTML previews require a supported host architecture."
                        .to_owned(),
                });
            }
        };

        tokio::time::timeout(
            timeout,
            run_cdp_preview(&executable_path, &self.host, request, timeout),
        )
        .await
        .map_err(|_| PreviewError::TimedOut(timeout))?
    }
}

async fn run_cdp_preview(
    executable: &Path,
    host: &HostSpec,
    request: &PreviewRequest,
    timeout: Duration,
) -> Result<PreviewRenderOutput, PreviewError> {
    let started_at = Instant::now();
    let overall_deadline = started_at + timeout;

    let profile_dir = tempfile::tempdir().map_err(|error| {
        PreviewError::ExecutionFailed(format!(
            "could not create isolated browser profile directory: {error}"
        ))
    })?;

    let args = isolated_preview_args(profile_dir.path(), request.primary_viewport_width());
    let mut command = Command::new(executable);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    apply_scrubbed_env(&mut command, profile_dir.path());

    let (tree, pipes) = ProcessTree::spawn(&mut command, Descendants::EndWithRoot)
        .await
        .map_err(|error| {
            map_launch_failure(LaunchFailure::Failed {
                exit_code: None,
                stderr: format!("could not launch `{}`: {error}", executable.display()),
            })
        })?;

    let stderr = pipes.stderr.ok_or_else(|| {
        PreviewError::ExecutionFailed("preview browser stderr pipe was unavailable".to_owned())
    })?;
    let mut stderr_lines = BufReader::new(stderr).lines();
    let stderr_log = Arc::new(Mutex::new(String::new()));

    let ws_url = loop {
        match stderr_lines.next_line().await {
            Ok(Some(line)) => {
                append_bounded_stderr(&stderr_log, &line);
                if let Some(url) = parse_devtools_ws_url(&line) {
                    break url;
                }
            }
            Ok(None) => {
                let status = tree.wait().await.ok();
                let captured = stderr_log.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let failure =
                    classify_launch_failure(host, status.and_then(|s| s.code()), &captured, "");
                return Err(map_launch_failure(failure));
            }
            Err(error) => {
                return Err(PreviewError::ExecutionFailed(format!(
                    "error reading preview browser startup output: {error}"
                )));
            }
        }
    };

    // Keep draining stderr in the background so the pipe buffer can never stall Chromium.
    let stderr_drain_log = Arc::clone(&stderr_log);
    let drain_task = tokio::spawn(async move {
        while let Ok(Some(line)) = stderr_lines.next_line().await {
            append_bounded_stderr(&stderr_drain_log, &line);
        }
    });

    let outcome = drive_cdp_session(&ws_url, request, overall_deadline, timeout).await;

    let _ = tree.terminate();
    drain_task.abort();
    drop(tree);
    drop(profile_dir);

    outcome
}

fn apply_scrubbed_env(command: &mut Command, profile_dir: &Path) {
    command.env_clear();

    let tmp_dir = profile_dir.join("tmp");
    let _ = std::fs::create_dir_all(&tmp_dir);

    #[cfg(windows)]
    {
        const ALLOWED: [&str; 12] = [
            "SYSTEMROOT",
            "WINDIR",
            "SYSTEMDRIVE",
            "OS",
            "COMSPEC",
            "PATHEXT",
            "PROCESSOR_ARCHITECTURE",
            "NUMBER_OF_PROCESSORS",
            "PROGRAMFILES",
            "PROGRAMFILES(X86)",
            "COMMONPROGRAMFILES",
            "COMMONPROGRAMFILES(X86)",
        ];
        for key in ALLOWED {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let local_app_data = profile_dir.join("localappdata");
        let app_data = profile_dir.join("appdata");
        let _ = std::fs::create_dir_all(&local_app_data);
        let _ = std::fs::create_dir_all(&app_data);
        command.env("TEMP", &tmp_dir);
        command.env("TMP", &tmp_dir);
        command.env("USERPROFILE", profile_dir);
        command.env("LOCALAPPDATA", &local_app_data);
        command.env("APPDATA", &app_data);
    }

    #[cfg(not(windows))]
    {
        const ALLOWED: [&str; 6] = [
            "PATH",
            "LANG",
            "LC_ALL",
            "TZ",
            "LD_LIBRARY_PATH",
            "DYLD_LIBRARY_PATH",
        ];
        for key in ALLOWED {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command.env("HOME", profile_dir);
        command.env("TMPDIR", &tmp_dir);
        command.env("XDG_CONFIG_HOME", profile_dir);
        command.env("XDG_CACHE_HOME", profile_dir);
        command.env("XDG_DATA_HOME", profile_dir);
    }
}

fn append_bounded_stderr(log: &Arc<Mutex<String>>, line: &str) {
    let mut guard = log.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() < MAX_STDERR_BYTES {
        if !guard.is_empty() {
            guard.push('\n');
        }
        let remaining = MAX_STDERR_BYTES.saturating_sub(guard.len());
        let slice = if line.len() <= remaining {
            line
        } else {
            &line[..line.floor_char_boundary(remaining)]
        };
        guard.push_str(slice);
    }
}

pub(crate) fn parse_devtools_ws_url(line: &str) -> Option<String> {
    let marker = "DevTools listening on ";
    let idx = line.find(marker)?;
    let url = line[idx + marker.len()..].trim();
    if url.starts_with("ws://127.0.0.1:") || url.starts_with("ws://[::1]:") {
        Some(url.to_owned())
    } else {
        None
    }
}

fn map_launch_failure(failure: LaunchFailure) -> PreviewError {
    match failure {
        LaunchFailure::Permissions { reason, noexec } => PreviewError::BrowserUnavailable {
            reason: format!("preview browser could not execute due to permissions ({reason})"),
            remedy: if noexec {
                "Move Shaman's data directory off the `noexec` filesystem or run \
                 `shaman server preview-browser diagnose`."
                    .to_owned()
            } else {
                "Check executable permissions and run `shaman server preview-browser diagnose`."
                    .to_owned()
            },
        },
        LaunchFailure::MissingSystemDependencies { missing, .. } => {
            PreviewError::BrowserUnavailable {
                reason: format!(
                    "preview browser is missing system libraries: {}",
                    missing.join(", ")
                ),
                remedy: "Install the missing OS libraries and run \
                         `shaman server preview-browser diagnose`."
                    .to_owned(),
            }
        }
        LaunchFailure::SandboxUnavailable { reason, .. } => PreviewError::BrowserUnavailable {
            reason: format!("Chromium's sandbox could not initialize ({reason})"),
            remedy: "Shaman keeps Chromium sandboxed and will not disable sandboxing; run \
                     `shaman server preview-browser diagnose` for host remedies."
                .to_owned(),
        },
        LaunchFailure::TimedOut(timeout) => PreviewError::TimedOut(timeout),
        LaunchFailure::Failed { exit_code, stderr } => {
            let code = exit_code.map_or_else(String::new, |c| format!(" (exit {c})"));
            PreviewError::ExecutionFailed(format!(
                "preview browser exited unexpectedly{code}: {stderr}"
            ))
        }
    }
}

type WsStream = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

fn parse_loopback_ws_addr(ws_url: &str) -> Result<std::net::SocketAddr, PreviewError> {
    let rest = ws_url.strip_prefix("ws://").ok_or_else(|| {
        PreviewError::ExecutionFailed(format!(
            "preview browser DevTools endpoint was not a plain ws:// URL: {ws_url}"
        ))
    })?;
    let authority = rest.split('/').next().unwrap_or("");
    let addr: std::net::SocketAddr = authority.parse().map_err(|error| {
        PreviewError::ExecutionFailed(format!(
            "preview browser DevTools endpoint had invalid address `{authority}`: {error}"
        ))
    })?;
    if !addr.ip().is_loopback() {
        return Err(PreviewError::ExecutionFailed(format!(
            "refusing non-loopback preview browser DevTools endpoint `{authority}`"
        )));
    }
    Ok(addr)
}

#[derive(Clone, Debug)]
struct PreviewMemoryAsset {
    kind: CapturedAssetKind,
    mime_type: String,
    body_b64: String,
}

impl PreviewMemoryAsset {
    fn allows_resource_type(&self, resource_type: &str) -> bool {
        match self.kind {
            CapturedAssetKind::EmbeddedImage => {
                matches!(resource_type, "Image" | "Media" | "Other")
            }
            CapturedAssetKind::BundledLibraryRuntime => {
                let mime = self
                    .mime_type
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                match mime.as_str() {
                    "application/javascript" | "text/javascript" => {
                        matches!(resource_type, "Script" | "Other")
                    }
                    "text/css" => matches!(resource_type, "Stylesheet" | "Other"),
                    m if m.starts_with("font/") => matches!(resource_type, "Font" | "Other"),
                    m if m.starts_with("image/") => {
                        matches!(resource_type, "Image" | "Media" | "Other")
                    }
                    _ => resource_type == "Other",
                }
            }
            CapturedAssetKind::BundledLibraryLicense => false,
        }
    }
}

struct CdpClient {
    ws: WsStream,
    next_id: u64,
    page_session_id: Option<String>,
    html_base64: String,
    captured_assets: HashMap<String, PreviewMemoryAsset>,
    initial_document_served: bool,
    load_fired: bool,
    ready_signaled: bool,
    chart_animation_suppressed: bool,
    continuous_raf_detected: bool,
    stopped_frames: HashSet<String>,
    console: Vec<PreviewConsoleEntry>,
    console_truncated: bool,
    exceptions: Vec<PreviewScriptException>,
    exceptions_truncated: bool,
    blocked_resources: Vec<PreviewResourceIssue>,
    blocked_resources_truncated: bool,
    missing_resources: Vec<PreviewResourceIssue>,
    missing_resources_truncated: bool,
    seen_blocked: HashSet<(String, String)>,
    seen_missing: HashSet<String>,
    request_urls: HashMap<String, (String, String)>,
}

impl CdpClient {
    async fn connect(
        ws_url: &str,
        html: &str,
        assets: &[CapturedVisualAsset],
    ) -> Result<Self, PreviewError> {
        let addr = parse_loopback_ws_addr(ws_url)?;
        let tcp = tokio::net::TcpStream::connect(addr)
            .await
            .map_err(|error| {
                PreviewError::ExecutionFailed(format!(
                    "failed to connect to preview browser DevTools TCP endpoint: {error}"
                ))
            })?;
        let (ws, _) = tokio_tungstenite::client_async(ws_url, tcp)
            .await
            .map_err(|error| {
                PreviewError::ExecutionFailed(format!(
                    "failed to connect to preview browser DevTools endpoint: {error}"
                ))
            })?;
        let captured_assets = build_captured_asset_map(assets);
        Ok(Self {
            ws,
            next_id: 1,
            page_session_id: None,
            html_base64: base64::engine::general_purpose::STANDARD.encode(html.as_bytes()),
            captured_assets,
            initial_document_served: false,
            load_fired: false,
            ready_signaled: false,
            chart_animation_suppressed: false,
            continuous_raf_detected: false,
            stopped_frames: HashSet::new(),
            console: Vec::new(),
            console_truncated: false,
            exceptions: Vec::new(),
            exceptions_truncated: false,
            blocked_resources: Vec::new(),
            blocked_resources_truncated: false,
            missing_resources: Vec::new(),
            missing_resources_truncated: false,
            seen_blocked: HashSet::new(),
            seen_missing: HashSet::new(),
            request_urls: HashMap::new(),
        })
    }

    fn reset_for_viewport(&mut self) {
        self.page_session_id = None;
        self.initial_document_served = false;
        self.load_fired = false;
        self.ready_signaled = false;
        self.chart_animation_suppressed = false;
        self.continuous_raf_detected = false;
        self.stopped_frames.clear();
        self.console.clear();
        self.console_truncated = false;
        self.exceptions.clear();
        self.exceptions_truncated = false;
        self.blocked_resources.clear();
        self.blocked_resources_truncated = false;
        self.missing_resources.clear();
        self.missing_resources_truncated = false;
        self.seen_blocked.clear();
        self.seen_missing.clear();
        self.request_urls.clear();
    }

    async fn send_raw(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<u64, PreviewError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            payload["sessionId"] = json!(sid);
        }
        self.ws
            .send(WsMessage::Text(payload.to_string().into()))
            .await
            .map_err(|error| {
                PreviewError::ExecutionFailed(format!("CDP send `{method}` failed: {error}"))
            })?;
        Ok(id)
    }

    async fn send_command(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, PreviewError> {
        let cmd_id = self.send_raw(session_id, method, params).await?;
        loop {
            let msg = self.read_next_json().await?;
            if msg.get("id").and_then(Value::as_u64) == Some(cmd_id) {
                if let Some(error) = msg.get("error") {
                    let text = error["message"]
                        .as_str()
                        .unwrap_or("unknown CDP error")
                        .to_owned();
                    return Err(PreviewError::ExecutionFailed(format!(
                        "CDP `{method}` failed: {text}"
                    )));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            if msg.get("method").is_some() {
                self.handle_event(&msg).await?;
            }
        }
    }

    /// Waits for `Page.loadEventFired` or `Page.frameStoppedLoading` up to
    /// `deadline`. Returns `Ok(true)` if the deadline elapsed before load
    /// completed (incomplete load), or `Ok(false)` when load completed cleanly.
    async fn wait_for_load_until(
        &mut self,
        frame_id: &str,
        deadline: Instant,
    ) -> Result<bool, PreviewError> {
        while !self.load_fired && !self.stopped_frames.contains(frame_id) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(true);
            };
            match tokio::time::timeout(remaining, self.read_next_json()).await {
                Ok(Ok(msg)) => {
                    if msg.get("method").is_some() {
                        self.handle_event(&msg).await?;
                    }
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => return Ok(true),
            }
        }
        Ok(false)
    }

    /// Pumps CDP events until `self.ready_signaled` becomes `true` or
    /// `deadline` elapses. Returns `Ok(true)` if signalled before the deadline.
    async fn wait_for_ready_until(&mut self, deadline: Instant) -> Result<bool, PreviewError> {
        while !self.ready_signaled {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(false);
            };
            match tokio::time::timeout(remaining, self.read_next_json()).await {
                Ok(Ok(msg)) => {
                    if msg.get("method").is_some() {
                        self.handle_event(&msg).await?;
                    }
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Pumps CDP events until `deadline` elapses (or `self.ready_signaled`
    /// flips to `true`), used to give continuously animated pages a bounded
    /// settle window without dropping any intercepted requests or exceptions.
    async fn pump_events_until(&mut self, deadline: Instant) -> Result<(), PreviewError> {
        while !self.ready_signaled {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(());
            };
            match tokio::time::timeout(remaining, self.read_next_json()).await {
                Ok(Ok(msg)) => {
                    if msg.get("method").is_some() {
                        self.handle_event(&msg).await?;
                    }
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => return Ok(()),
            }
        }
        Ok(())
    }

    async fn read_next_json(&mut self) -> Result<Value, PreviewError> {
        loop {
            let next = self.ws.next().await.ok_or_else(|| {
                PreviewError::ExecutionFailed(
                    "preview browser closed the DevTools connection unexpectedly".to_owned(),
                )
            })?;
            match next {
                Ok(WsMessage::Text(text)) => {
                    return serde_json::from_str(&text).map_err(|error| {
                        PreviewError::ExecutionFailed(format!(
                            "invalid JSON from preview browser: {error}"
                        ))
                    });
                }
                Ok(WsMessage::Ping(payload)) => {
                    let _ = self.ws.send(WsMessage::Pong(payload)).await;
                }
                Ok(WsMessage::Close(_)) => {
                    return Err(PreviewError::ExecutionFailed(
                        "preview browser closed the DevTools connection".to_owned(),
                    ));
                }
                Ok(_) => {}
                Err(error) => {
                    return Err(PreviewError::ExecutionFailed(format!(
                        "DevTools WebSocket error: {error}"
                    )));
                }
            }
        }
    }

    async fn handle_event(&mut self, msg: &Value) -> Result<(), PreviewError> {
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            return Ok(());
        };
        let params = msg.get("params").unwrap_or(&Value::Null);
        let event_session = msg.get("sessionId").and_then(Value::as_str);

        // Ignore stray events from previously disposed viewport targets.
        if let (Some(active), Some(incoming)) = (self.page_session_id.as_deref(), event_session)
            && active != incoming
        {
            return Ok(());
        }

        match method {
            "Fetch.requestPaused" => {
                let request_id = params["requestId"].as_str().unwrap_or_default().to_owned();
                let url = params["request"]["url"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let resource_type = params["resourceType"]
                    .as_str()
                    .unwrap_or("other")
                    .to_owned();
                let sid = event_session
                    .map(str::to_owned)
                    .or_else(|| self.page_session_id.clone());

                if !self.initial_document_served
                    && resource_type == "Document"
                    && url == PREVIEW_ORIGIN_URL
                {
                    self.initial_document_served = true;
                    let _ = self
                        .send_raw(
                            sid.as_deref(),
                            "Fetch.fulfillRequest",
                            json!({
                                "requestId": request_id,
                                "responseCode": 200,
                                "responseHeaders": [
                                    { "name": "Content-Type", "value": "text/html; charset=utf-8" },
                                    { "name": "Content-Security-Policy", "value": PREVIEW_CSP_HEADER },
                                    { "name": "Referrer-Policy", "value": "no-referrer" },
                                    { "name": "Cache-Control", "value": "no-store" },
                                ],
                                "body": self.html_base64,
                            }),
                        )
                        .await?;
                } else if let Some(asset) = self.captured_assets.get(&url).cloned()
                    && asset.allows_resource_type(&resource_type)
                {
                    let _ = self
                        .send_raw(
                            sid.as_deref(),
                            "Fetch.fulfillRequest",
                            json!({
                                "requestId": request_id,
                                "responseCode": 200,
                                "responseHeaders": [
                                    { "name": "Content-Type", "value": asset.mime_type },
                                    { "name": "X-Content-Type-Options", "value": "nosniff" },
                                    { "name": "Cache-Control", "value": "no-store" },
                                    { "name": "Access-Control-Allow-Origin", "value": "*" },
                                ],
                                "body": asset.body_b64,
                            }),
                        )
                        .await?;
                } else if resource_type != "Document"
                    && (url.starts_with("data:") || url.starts_with("blob:"))
                {
                    let _ = self
                        .send_raw(
                            sid.as_deref(),
                            "Fetch.continueRequest",
                            json!({ "requestId": request_id }),
                        )
                        .await?;
                } else {
                    let (reason, error_reason) = if resource_type == "Document" {
                        ("navigation outside preview isolation is blocked", "Aborted")
                    } else {
                        (
                            "external or host resource blocked by preview isolation",
                            "BlockedByClient",
                        )
                    };
                    self.record_blocked(&url, &resource_type.to_ascii_lowercase(), reason);
                    let _ = self
                        .send_raw(
                            sid.as_deref(),
                            "Fetch.failRequest",
                            json!({
                                "requestId": request_id,
                                "errorReason": error_reason,
                            }),
                        )
                        .await?;
                }
            }
            "Page.loadEventFired" => {
                self.load_fired = true;
            }
            "Page.frameStoppedLoading" => {
                if self.initial_document_served
                    && let Some(frame_id) = params["frameId"].as_str()
                {
                    self.stopped_frames.insert(frame_id.to_owned());
                }
            }
            "Page.frameRequestedNavigation" => {
                let url = params["url"].as_str().unwrap_or_default();
                if self.initial_document_served && !url.is_empty() && url != PREVIEW_ORIGIN_URL {
                    self.record_blocked(
                        url,
                        "document",
                        "navigation outside preview isolation is blocked",
                    );
                }
            }
            "Network.requestWillBeSent" => {
                if let (Some(req_id), Some(url)) = (
                    params["requestId"].as_str(),
                    params["request"]["url"].as_str(),
                ) {
                    let kind = params["type"]
                        .as_str()
                        .unwrap_or("other")
                        .to_ascii_lowercase();
                    self.request_urls
                        .insert(req_id.to_owned(), (url.to_owned(), kind));
                }
            }
            "Network.loadingFailed" => {
                let req_id = params["requestId"].as_str().unwrap_or_default();
                let (url, resource_type) = self
                    .request_urls
                    .get(req_id)
                    .cloned()
                    .unwrap_or_else(|| ("(unknown)".to_owned(), "other".to_owned()));
                if url == PREVIEW_ORIGIN_URL || url == "about:blank" {
                    return Ok(());
                }
                let blocked_reason = params["blockedReason"].as_str();
                let error_text = params["errorText"]
                    .as_str()
                    .unwrap_or("failed to load resource");
                let is_blocked = blocked_reason.is_some()
                    || error_text.contains("ERR_BLOCKED_BY_CLIENT")
                    || error_text.contains("ERR_BLOCKED_BY_CSP")
                    || error_text.contains("ERR_ACCESS_DENIED")
                    || error_text.contains("ERR_NAME_NOT_RESOLVED");
                if is_blocked {
                    let reason = match blocked_reason {
                        Some("csp") => "blocked by preview Content-Security-Policy",
                        Some(other) => other,
                        None => "blocked by preview isolation",
                    };
                    self.record_blocked(&url, &resource_type, reason);
                } else {
                    self.record_missing(&url, &resource_type, error_text);
                }
            }
            "Runtime.consoleAPICalled" => {
                let level = params["type"].as_str().unwrap_or("log").to_owned();
                let text = format_console_args(params["args"].as_array());
                if !text.is_empty() {
                    if self.console.len() >= MAX_CONSOLE_ENTRIES {
                        self.console_truncated = true;
                    } else {
                        self.console.push(PreviewConsoleEntry { level, text });
                    }
                }
            }
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                let message = details["exception"]["description"]
                    .as_str()
                    .or_else(|| details["exception"]["value"].as_str())
                    .or_else(|| details["text"].as_str())
                    .unwrap_or("Uncaught script exception")
                    .to_owned();
                let line = details["lineNumber"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n + 1).ok());
                let column = details["columnNumber"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n + 1).ok());
                if self.exceptions.len() >= MAX_EXCEPTION_ENTRIES {
                    self.exceptions_truncated = true;
                } else {
                    self.exceptions.push(PreviewScriptException {
                        message,
                        line,
                        column,
                    });
                }
            }
            "Runtime.bindingCalled" => {
                if params["name"].as_str() == Some(PREVIEW_SIGNAL_BINDING) {
                    match params["payload"].as_str() {
                        Some("ready") => self.ready_signaled = true,
                        Some("chart_suppressed") => self.chart_animation_suppressed = true,
                        Some("continuous_raf") => self.continuous_raf_detected = true,
                        _ => {}
                    }
                }
            }
            "Log.entryAdded" => {
                let entry = &params["entry"];
                let source = entry["source"].as_str().unwrap_or_default();
                let text = entry["text"].as_str().unwrap_or_default();
                let url = entry["url"].as_str().unwrap_or_default();
                if (source == "security" || source == "violation")
                    && !text.is_empty()
                    && text.contains("Content Security Policy")
                {
                    let target = if url.is_empty() || url == PREVIEW_ORIGIN_URL {
                        extract_quoted_url_or_default(text)
                    } else {
                        url.to_owned()
                    };
                    self.record_blocked(&target, "security", "blocked by preview isolation");
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn record_blocked(&mut self, url: &str, resource_type: &str, reason: &str) {
        let key = (url.to_owned(), resource_type.to_owned());
        if !self.seen_blocked.insert(key) {
            return;
        }
        if self.blocked_resources.len() >= MAX_RESOURCE_ISSUES {
            self.blocked_resources_truncated = true;
            return;
        }
        let (url, _) = truncate_chars(url, MAX_RESOURCE_URL_CHARS);
        self.blocked_resources.push(PreviewResourceIssue {
            url,
            resource_type: resource_type.to_owned(),
            reason: reason.to_owned(),
        });
    }

    fn record_missing(&mut self, url: &str, resource_type: &str, reason: &str) {
        if self
            .seen_blocked
            .iter()
            .any(|(blocked_url, _)| blocked_url == url)
        {
            return;
        }
        if !self.seen_missing.insert(url.to_owned()) {
            return;
        }
        if self.missing_resources.len() >= MAX_RESOURCE_ISSUES {
            self.missing_resources_truncated = true;
            return;
        }
        let (url, _) = truncate_chars(url, MAX_RESOURCE_URL_CHARS);
        self.missing_resources.push(PreviewResourceIssue {
            url,
            resource_type: resource_type.to_owned(),
            reason: reason.to_owned(),
        });
    }
}

/// Computes the readiness wait budget for the next viewport so multi-viewport
/// calls (up to 6 viewports) leave enough capture headroom for every remaining
/// viewport inside the overall preview execution deadline.
pub(crate) fn viewport_readiness_budget(
    remaining_overall: Duration,
    remaining_viewports: usize,
    configured_readiness_timeout: Duration,
) -> Duration {
    let remaining_count = u32::try_from(remaining_viewports.max(1)).unwrap_or(u32::MAX);
    let reserved_headroom = CAPTURE_HEADROOM_PER_VIEWPORT.saturating_mul(remaining_count);
    let available_for_readiness = remaining_overall.saturating_sub(reserved_headroom);
    let fair_share = available_for_readiness / remaining_count;
    fair_share.min(configured_readiness_timeout)
}

async fn drive_cdp_session(
    ws_url: &str,
    request: &PreviewRequest,
    overall_deadline: Instant,
    execution_timeout: Duration,
) -> Result<PreviewRenderOutput, PreviewError> {
    let mut cdp = CdpClient::connect(ws_url, &request.html, &request.assets).await?;
    let uses_explicit_ready = document_references_shaman_ready(&request.html);
    let total_viewports = request.viewports.len();
    let mut viewports = Vec::with_capacity(total_viewports);

    for (idx, spec) in request.viewports.iter().enumerate() {
        let Some(remaining_overall) = overall_deadline.checked_duration_since(Instant::now())
        else {
            return Err(PreviewError::TimedOut(execution_timeout));
        };
        let remaining_viewports = total_viewports.saturating_sub(idx);
        let readiness_budget = viewport_readiness_budget(
            remaining_overall,
            remaining_viewports,
            request.readiness_timeout,
        );
        let animation_settle_budget = request.auto_animation_settle.min(readiness_budget);
        let rendered = render_single_viewport(
            &mut cdp,
            spec,
            uses_explicit_ready,
            readiness_budget,
            animation_settle_budget,
            overall_deadline,
        )
        .await?;
        viewports.push(rendered);
    }

    Ok(PreviewRenderOutput { viewports })
}

async fn render_single_viewport(
    cdp: &mut CdpClient,
    spec: &PreviewViewportSpec,
    uses_explicit_ready: bool,
    readiness_timeout: Duration,
    auto_animation_settle: Duration,
    overall_deadline: Instant,
) -> Result<PreviewViewportRenderOutput, PreviewError> {
    cdp.reset_for_viewport();

    let context_id = cdp
        .send_command(
            None,
            "Target.createBrowserContext",
            json!({ "disposeOnDetach": true }),
        )
        .await?["browserContextId"]
        .as_str()
        .ok_or_else(|| {
            PreviewError::ExecutionFailed("CDP did not return browserContextId".to_owned())
        })?
        .to_owned();

    let target_id = cdp
        .send_command(
            None,
            "Target.createTarget",
            json!({
                "url": "about:blank",
                "browserContextId": context_id,
                "width": spec.width,
                "height": INITIAL_MEASURE_HEIGHT_PX,
            }),
        )
        .await?["targetId"]
        .as_str()
        .ok_or_else(|| PreviewError::ExecutionFailed("CDP did not return targetId".to_owned()))?
        .to_owned();

    let session_id = cdp
        .send_command(
            None,
            "Target.attachToTarget",
            json!({
                "targetId": target_id,
                "flatten": true,
            }),
        )
        .await?["sessionId"]
        .as_str()
        .ok_or_else(|| PreviewError::ExecutionFailed("CDP did not return sessionId".to_owned()))?
        .to_owned();
    cdp.page_session_id = Some(session_id.clone());

    cdp.send_command(Some(&session_id), "Page.enable", json!({}))
        .await?;
    cdp.send_command(Some(&session_id), "Runtime.enable", json!({}))
        .await?;
    cdp.send_command(Some(&session_id), "Network.enable", json!({}))
        .await?;
    cdp.send_command(Some(&session_id), "Log.enable", json!({}))
        .await?;
    cdp.send_command(
        Some(&session_id),
        "Fetch.enable",
        json!({
            "patterns": [{ "urlPattern": "*", "requestStage": "Request" }],
        }),
    )
    .await?;

    // Emulate the requested light/dark colour scheme explicitly so previews are
    // deterministic regardless of the host OS appearance.
    set_appearance(cdp, &session_id, spec.appearance).await?;

    // Expose the private one-way readiness/instrumentation binding before any
    // document script executes; the bootstrap IIFE captures and deletes it.
    cdp.send_command(
        Some(&session_id),
        "Runtime.addBinding",
        json!({ "name": PREVIEW_SIGNAL_BINDING }),
    )
    .await?;

    // Main-world bootstrap: frozen `window.shaman` (`isPreview`, `appearance`,
    // `ready()`), continuous rAF detection, and Chart.js animation suppression.
    cdp.send_command(
        Some(&session_id),
        "Page.addScriptToEvaluateOnNewDocument",
        json!({
            "source": preview_page_bootstrap_js(spec.appearance),
        }),
    )
    .await?;

    // Isolated-world probe bootstrap: CSP violation capture and DOM mutation
    // quiescence tracking, unreachable by untrusted page scripts.
    cdp.send_command(
        Some(&session_id),
        "Page.addScriptToEvaluateOnNewDocument",
        json!({
            "source": ISOLATED_PROBE_BOOTSTRAP_JS,
            "worldName": ISOLATED_WORLD_NAME,
        }),
    )
    .await?;

    set_viewport(cdp, &session_id, spec.width, INITIAL_MEASURE_HEIGHT_PX).await?;

    let viewport_started = Instant::now();
    let readiness_deadline = (viewport_started + readiness_timeout).min(overall_deadline);

    let nav = cdp
        .send_command(
            Some(&session_id),
            "Page.navigate",
            json!({ "url": PREVIEW_ORIGIN_URL }),
        )
        .await?;
    let frame_id = nav["frameId"]
        .as_str()
        .ok_or_else(|| {
            PreviewError::ExecutionFailed("CDP Page.navigate returned no frameId".to_owned())
        })?
        .to_owned();

    let load_timed_out = cdp
        .wait_for_load_until(&frame_id, readiness_deadline)
        .await?;

    let isolated_context_id = cdp
        .send_command(
            Some(&session_id),
            "Page.createIsolatedWorld",
            json!({
                "frameId": frame_id,
                "worldName": ISOLATED_WORLD_NAME,
            }),
        )
        .await?["executionContextId"]
        .as_i64()
        .ok_or_else(|| {
            PreviewError::ExecutionFailed(
                "CDP Page.createIsolatedWorld returned no executionContextId".to_owned(),
            )
        })?;

    // Wait for fonts, currently-present images, and two paint frames within the
    // remaining readiness budget.
    let media_budget_ms = readiness_deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .min(1_000) as u64;
    let _ = cdp
        .send_command(
            Some(&session_id),
            "Runtime.evaluate",
            json!({
                "contextId": isolated_context_id,
                "expression": settle_media_js(media_budget_ms),
                "awaitPromise": true,
                "returnByValue": true,
            }),
        )
        .await?;

    let (readiness_kind, readiness_timed_out) = if cdp.ready_signaled {
        let _ = eval_one_frame(cdp, &session_id, isolated_context_id).await?;
        (PreviewReadinessKind::ExplicitReady, false)
    } else if uses_explicit_ready {
        let signaled = cdp.wait_for_ready_until(readiness_deadline).await?;
        if signaled {
            let _ = eval_one_frame(cdp, &session_id, isolated_context_id).await?;
            (PreviewReadinessKind::ExplicitReady, false)
        } else {
            (PreviewReadinessKind::Deadline, true)
        }
    } else {
        let remaining_ms = readiness_deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        let anim_settle_ms = (auto_animation_settle.as_millis() as u64).min(remaining_ms);
        let settled = cdp
            .send_command(
                Some(&session_id),
                "Runtime.evaluate",
                json!({
                    "contextId": isolated_context_id,
                    "expression": auto_settle_js(remaining_ms, anim_settle_ms),
                    "awaitPromise": true,
                    "returnByValue": true,
                }),
            )
            .await?;
        let js_kind = settled["result"]["value"]["kind"]
            .as_str()
            .unwrap_or("automatic");
        let js_timed_out = settled["result"]["value"]["timedOut"]
            .as_bool()
            .unwrap_or(false);

        if cdp.ready_signaled {
            let _ = eval_one_frame(cdp, &session_id, isolated_context_id).await?;
            (PreviewReadinessKind::ExplicitReady, false)
        } else if load_timed_out {
            (PreviewReadinessKind::Deadline, true)
        } else if cdp.continuous_raf_detected || js_kind == "continuous_animation" {
            // Ensure continuous animations advance through at least the bounded
            // animation settle window so we capture a useful mid-motion frame.
            let target_end = (viewport_started + auto_animation_settle).min(readiness_deadline);
            if Instant::now() < target_end {
                cdp.pump_events_until(target_end).await?;
            }
            let _ = eval_one_frame(cdp, &session_id, isolated_context_id).await?;
            if cdp.ready_signaled {
                (PreviewReadinessKind::ExplicitReady, false)
            } else {
                (PreviewReadinessKind::ContinuousAnimation, false)
            }
        } else if js_kind == "deadline" || js_timed_out {
            (PreviewReadinessKind::Deadline, true)
        } else {
            (PreviewReadinessKind::Automatic, false)
        }
    };

    let elapsed_ms = u32::try_from(viewport_started.elapsed().as_millis()).unwrap_or(u32::MAX);
    let readiness = PreviewReadiness {
        kind: readiness_kind,
        elapsed_ms,
        timed_out: readiness_timed_out,
        chart_animation_suppressed: cdp.chart_animation_suppressed,
    };

    let first_metrics = measure_in_isolated_world(cdp, &session_id, isolated_context_id).await?;

    // Harvest CSP violations and broken/incomplete image elements observed after load.
    for violation in &first_metrics.csp_violations {
        let url = if violation.url.is_empty() {
            format!("({})", violation.directive)
        } else {
            violation.url.clone()
        };
        cdp.record_blocked(
            &url,
            &violation.directive,
            "blocked by preview Content-Security-Policy",
        );
    }
    for src in &first_metrics.incomplete_images {
        if is_external_or_file_url(src) {
            cdp.record_blocked(
                src,
                "image",
                "external or local image blocked by preview isolation",
            );
        } else {
            cdp.record_missing(src, "image", "image did not finish loading before capture");
        }
    }
    for src in &first_metrics.broken_images {
        if is_external_or_file_url(src) {
            cdp.record_blocked(
                src,
                "image",
                "external or local image blocked by preview isolation",
            );
        } else {
            cdp.record_missing(src, "image", "image failed to load or decode");
        }
    }

    // Dynamic viewport-height sizing feedback loop probe: grow viewport height
    // by +300 px and check whether measured content height grows with it.
    set_viewport(cdp, &session_id, spec.width, PROBE_MEASURE_HEIGHT_PX).await?;
    let _ = eval_one_frame(cdp, &session_id, isolated_context_id).await?;
    let second_metrics = measure_in_isolated_world(cdp, &session_id, isolated_context_id).await?;

    if second_metrics
        .content_height
        .saturating_sub(first_metrics.content_height)
        >= DYNAMIC_VH_GROWTH_THRESHOLD_PX
    {
        let _ = cdp
            .send_command(
                None,
                "Target.disposeBrowserContext",
                json!({ "browserContextId": context_id }),
            )
            .await;
        return Err(PreviewError::ViewportHeightFeedbackLoop {
            detail: format!(
                "document height grew from {} px to {} px when viewport height changed from \
                 {INITIAL_MEASURE_HEIGHT_PX} px to {PROBE_MEASURE_HEIGHT_PX} px",
                first_metrics.content_height, second_metrics.content_height
            ),
        });
    }

    let content_width = first_metrics.content_width;
    let content_height = first_metrics.content_height;
    let captured_height = content_height.clamp(1, MAX_CAPTURE_HEIGHT_PX);

    set_viewport(cdp, &session_id, spec.width, captured_height).await?;
    let _ = eval_one_frame(cdp, &session_id, isolated_context_id).await?;

    let shot = cdp
        .send_command(
            Some(&session_id),
            "Page.captureScreenshot",
            json!({
                "format": "png",
                "fromSurface": true,
                "clip": {
                    "x": 0,
                    "y": 0,
                    "width": spec.width,
                    "height": captured_height,
                    "scale": 1,
                },
            }),
        )
        .await?;

    let png_b64 = shot["data"].as_str().ok_or_else(|| {
        PreviewError::InvalidScreenshot("CDP captureScreenshot returned no image data".to_owned())
    })?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(png_b64)
        .map_err(|error| {
            PreviewError::InvalidScreenshot(format!("invalid base64 screenshot payload: {error}"))
        })?;
    if !is_valid_png(&png) {
        return Err(PreviewError::InvalidScreenshot(
            "decoded screenshot did not have a PNG header".to_owned(),
        ));
    }

    let _ = cdp
        .send_command(
            None,
            "Target.disposeBrowserContext",
            json!({ "browserContextId": context_id }),
        )
        .await;

    Ok(PreviewViewportRenderOutput {
        label: spec.label.clone(),
        viewport_width: spec.width,
        appearance: spec.appearance,
        png,
        content_width,
        content_height,
        captured_height,
        readiness,
        console: std::mem::take(&mut cdp.console),
        console_truncated: cdp.console_truncated,
        exceptions: std::mem::take(&mut cdp.exceptions),
        exceptions_truncated: cdp.exceptions_truncated,
        blocked_resources: std::mem::take(&mut cdp.blocked_resources),
        blocked_resources_truncated: cdp.blocked_resources_truncated,
        missing_resources: std::mem::take(&mut cdp.missing_resources),
        missing_resources_truncated: cdp.missing_resources_truncated,
    })
}

fn is_external_or_file_url(src: &str) -> bool {
    src.starts_with("http://")
        || src.starts_with("https://")
        || src.starts_with("file://")
        || src.starts_with("//")
}

async fn eval_one_frame(
    cdp: &mut CdpClient,
    session_id: &str,
    isolated_context_id: i64,
) -> Result<Value, PreviewError> {
    cdp.send_command(
        Some(session_id),
        "Runtime.evaluate",
        json!({
            "contextId": isolated_context_id,
            "expression": ONE_FRAME_JS,
            "awaitPromise": true,
            "returnByValue": true,
        }),
    )
    .await
}

async fn set_appearance(
    cdp: &mut CdpClient,
    session_id: &str,
    appearance: PreviewAppearance,
) -> Result<(), PreviewError> {
    cdp.send_command(
        Some(session_id),
        "Emulation.setEmulatedMedia",
        json!({
            "features": [
                {
                    "name": "prefers-color-scheme",
                    "value": appearance.as_str(),
                }
            ]
        }),
    )
    .await?;
    Ok(())
}

async fn set_viewport(
    cdp: &mut CdpClient,
    session_id: &str,
    width: u32,
    height: u32,
) -> Result<(), PreviewError> {
    cdp.send_command(
        Some(session_id),
        "Emulation.setDeviceMetricsOverride",
        json!({
            "width": width,
            "height": height,
            "deviceScaleFactor": 1,
            "mobile": false,
        }),
    )
    .await?;
    Ok(())
}

struct MeasuredPage {
    content_width: u32,
    content_height: u32,
    broken_images: Vec<String>,
    incomplete_images: Vec<String>,
    csp_violations: Vec<CspViolation>,
}

struct CspViolation {
    url: String,
    directive: String,
}

async fn measure_in_isolated_world(
    cdp: &mut CdpClient,
    session_id: &str,
    context_id: i64,
) -> Result<MeasuredPage, PreviewError> {
    let evaluated = cdp
        .send_command(
            Some(session_id),
            "Runtime.evaluate",
            json!({
                "contextId": context_id,
                "expression": MEASURE_CONTENT_JS,
                "returnByValue": true,
            }),
        )
        .await?;
    let val = &evaluated["result"]["value"];
    let content_width = val["contentWidth"].as_u64().unwrap_or(0) as u32;
    let content_height = val["contentHeight"].as_u64().unwrap_or(0) as u32;
    let broken_images = val["brokenImages"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let incomplete_images = val["incompleteImages"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let csp_violations = val["cspViolations"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|v| CspViolation {
                    url: v["url"].as_str().unwrap_or_default().to_owned(),
                    directive: v["directive"].as_str().unwrap_or("csp").to_owned(),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(MeasuredPage {
        content_width,
        content_height,
        broken_images,
        incomplete_images,
        csp_violations,
    })
}

fn build_captured_asset_map(assets: &[CapturedVisualAsset]) -> HashMap<String, PreviewMemoryAsset> {
    assets
        .iter()
        .filter(|asset| asset.served_in_preview())
        .map(|asset| {
            let url = format!("{PREVIEW_ORIGIN_BASE}{}", asset.key.trim_start_matches('/'));
            let body_b64 = base64::engine::general_purpose::STANDARD.encode(&asset.bytes);
            (
                url,
                PreviewMemoryAsset {
                    kind: asset.kind,
                    mime_type: asset.mime_type.clone(),
                    body_b64,
                },
            )
        })
        .collect()
}

fn format_console_args(args: Option<&Vec<Value>>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    args.iter()
        .filter_map(|arg| {
            if let Some(s) = arg.get("value").and_then(Value::as_str) {
                Some(s.to_owned())
            } else if let Some(val) = arg.get("value")
                && !val.is_null()
            {
                Some(val.to_string())
            } else if let Some(desc) = arg.get("description").and_then(Value::as_str) {
                Some(desc.to_owned())
            } else if arg.get("type").and_then(Value::as_str) == Some("undefined") {
                Some("undefined".to_owned())
            } else if arg.get("subtype").and_then(Value::as_str) == Some("null") {
                Some("null".to_owned())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_quoted_url_or_default(text: &str) -> String {
    if let Some(start) = text.find('\'')
        && let Some(end) = text[start + 1..].find('\'')
    {
        let inner = &text[start + 1..start + 1 + end];
        if !inner.is_empty() {
            return inner.to_owned();
        }
    }
    "(csp-blocked)".to_owned()
}

/// Main-world document bootstrap script installed before any page script runs.
///
/// Provides:
/// - Frozen `window.shaman = { isPreview: true, appearance, ready() }`
/// - Continuous `requestAnimationFrame` loop detection
/// - Automatic Chart.js entrance animation suppression (`Chart.defaults` and
///   `new Chart(...)` proxy)
pub(crate) fn preview_page_bootstrap_js(appearance: PreviewAppearance) -> String {
    let appearance_str = appearance.as_str();
    format!(
        r#"(() => {{
  const _signal = typeof globalThis.{PREVIEW_SIGNAL_BINDING} === 'function'
    ? globalThis.{PREVIEW_SIGNAL_BINDING}
    : null;
  try {{ delete globalThis.{PREVIEW_SIGNAL_BINDING}; }} catch (_) {{}}
  const emit = (kind) => {{
    if (_signal) {{
      try {{ _signal(kind); }} catch (_) {{}}
    }}
  }};

  let readyCalled = false;
  const ready = () => {{
    if (readyCalled) return;
    readyCalled = true;
    emit('ready');
  }};
  const shamanApi = Object.freeze({{
    isPreview: true,
    appearance: '{appearance_str}',
    ready,
  }});
  try {{
    Object.defineProperty(globalThis, 'shaman', {{
      value: shamanApi,
      writable: false,
      enumerable: true,
      configurable: false,
    }});
  }} catch (_) {{
    globalThis.shaman = shamanApi;
  }}

  const origRaf = typeof globalThis.requestAnimationFrame === 'function'
    ? globalThis.requestAnimationFrame.bind(globalThis)
    : null;
  if (origRaf) {{
    let rafFrames = 0;
    let lastTs = NaN;
    let rafNotified = false;
    globalThis.requestAnimationFrame = function(callback) {{
      if (!rafNotified && rafFrames >= 3) {{
        rafNotified = true;
        emit('continuous_raf');
      }}
      return origRaf(function(ts) {{
        if (ts !== lastTs) {{
          lastTs = ts;
          rafFrames += 1;
        }}
        return callback(ts);
      }});
    }};
  }}

  let chartSuppressedNotified = false;
  const notifyChartSuppressed = () => {{
    if (!chartSuppressedNotified) {{
      chartSuppressedNotified = true;
      emit('chart_suppressed');
    }}
  }};
  const patchChartDefaults = (Ctor) => {{
    try {{
      if (Ctor && Ctor.defaults && typeof Ctor.defaults === 'object') {{
        Ctor.defaults.animation = false;
        if (Ctor.defaults.transitions && Ctor.defaults.transitions.active) {{
          Ctor.defaults.transitions.active.animation = {{ duration: 0 }};
        }}
        if (Ctor.defaults.global && typeof Ctor.defaults.global === 'object') {{
          Ctor.defaults.global.animation = {{ duration: 0 }};
        }}
        notifyChartSuppressed();
      }}
    }} catch (_) {{}}
  }};
  const disableConfigAnimation = (config) => {{
    if (!config || typeof config !== 'object') return config;
    const nextOptions = config.options && typeof config.options === 'object'
      ? Object.assign({{}}, config.options)
      : {{}};
    const anim = nextOptions.animation;
    if (anim && typeof anim === 'object' &&
        (typeof anim.onComplete === 'function' || typeof anim.onProgress === 'function')) {{
      nextOptions.animation = Object.assign({{}}, anim, {{ duration: 0, delay: 0 }});
    }} else {{
      nextOptions.animation = false;
    }}
    if (nextOptions.animations && typeof nextOptions.animations === 'object') {{
      nextOptions.animations = false;
    }}
    notifyChartSuppressed();
    return Object.assign({{}}, config, {{ options: nextOptions }});
  }};
  const isChartJsCtor = (Ctor) => {{
    if (typeof Ctor !== 'function') return false;
    const defaults = Ctor.defaults;
    if (!defaults || typeof defaults !== 'object') return false;
    return (
      typeof Ctor.register === 'function' ||
      (Ctor.controllers && typeof Ctor.controllers === 'object') ||
      (Ctor.registry && typeof Ctor.registry === 'object') ||
      (defaults.global && typeof defaults.global === 'object')
    );
  }};
  const wrapChartCtor = (Ctor) => {{
    if (!isChartJsCtor(Ctor)) return Ctor;
    if (Ctor.__shamanPreviewPatched) return Ctor;
    patchChartDefaults(Ctor);
    const PatchedChart = new Proxy(Ctor, {{
      construct(target, argArray, newTarget) {{
        patchChartDefaults(target);
        const args = Array.isArray(argArray) ? argArray.slice() : [];
        if (args.length >= 2 && args[1] && typeof args[1] === 'object' && !Array.isArray(args[1])) {{
          args[1] = disableConfigAnimation(args[1]);
        }}
        return Reflect.construct(target, args, newTarget === PatchedChart ? target : newTarget);
      }},
    }});
    try {{
      Object.defineProperty(PatchedChart, '__shamanPreviewPatched', {{
        value: true,
        enumerable: false,
      }});
    }} catch (_) {{}}
    return PatchedChart;
  }};
  let wrappedChart = undefined;
  try {{
    Object.defineProperty(globalThis, 'Chart', {{
      configurable: true,
      enumerable: true,
      get() {{ return wrappedChart; }},
      set(value) {{ wrappedChart = wrapChartCtor(value); }},
    }});
  }} catch (_) {{}}
}})();"#
    )
}

const ISOLATED_PROBE_BOOTSTRAP_JS: &str = r#"(() => {
  const violations = [];
  document.addEventListener('securitypolicyviolation', (event) => {
    if (violations.length < 64) {
      violations.push({
        url: String(event.blockedURI || ''),
        directive: String(event.effectiveDirective || event.violatedDirective || 'csp'),
      });
    }
  }, true);
  globalThis.__shamanCspViolations = violations;
  globalThis.__shamanMutationCount = 0;
  try {
    const observer = new MutationObserver(() => {
      globalThis.__shamanMutationCount = (globalThis.__shamanMutationCount || 0) + 1;
    });
    observer.observe(document, {
      childList: true,
      subtree: true,
      attributes: true,
    });
  } catch (_) {}
})();"#;

fn settle_media_js(budget_ms: u64) -> String {
    let budget_ms = budget_ms.max(50);
    format!(
        r#"(async () => {{
  const deadline = performance.now() + {budget_ms};
  const remaining = () => Math.max(0, deadline - performance.now());
  if (document.fonts && document.fonts.ready) {{
    await Promise.race([
      document.fonts.ready.catch(() => {{}}),
      new Promise((resolve) => setTimeout(resolve, Math.min(1000, remaining()))),
    ]);
  }}
  const pendingImages = Array.from(document.images || []).filter((img) => !img.complete);
  if (pendingImages.length > 0 && remaining() > 0) {{
    await Promise.race([
      Promise.all(pendingImages.map((img) => new Promise((resolve) => {{
        if (img.complete) return resolve();
        img.addEventListener('load', resolve, {{ once: true }});
        img.addEventListener('error', resolve, {{ once: true }});
      }}))),
      new Promise((resolve) => setTimeout(resolve, remaining())),
    ]);
  }}
  await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  return true;
}})()"#
    )
}

fn auto_settle_js(budget_ms: u64, anim_settle_ms: u64) -> String {
    let budget_ms = budget_ms.max(50);
    let anim_settle_ms = anim_settle_ms.min(budget_ms);
    format!(
        r#"(async () => {{
  const start = performance.now();
  const hardDeadline = start + {budget_ms};
  const animSettleMs = {anim_settle_ms};
  const nextFrames = () => new Promise((resolve) =>
    requestAnimationFrame(() => requestAnimationFrame(resolve))
  );
  const layoutSig = () => {{
    const body = document.body;
    const docEl = document.documentElement;
    return [
      docEl ? docEl.scrollWidth : 0,
      docEl ? docEl.scrollHeight : 0,
      body ? body.scrollWidth : 0,
      body ? body.scrollHeight : 0,
    ].join('x');
  }};

  // Classify CSS / Web Animations: finish finite entrance animations so
  // fade-ins and slide-ins capture at full visibility, while noting infinite
  // animations so they settle in a bounded window instead of hanging.
  let hasInfiniteAnim = false;
  try {{
    if (typeof document.getAnimations === 'function') {{
      for (const anim of document.getAnimations()) {{
        if (anim.playState !== 'running') continue;
        const timing = anim.effect && typeof anim.effect.getComputedTiming === 'function'
          ? anim.effect.getComputedTiming()
          : null;
        const iterations = timing ? timing.iterations : 1;
        const endTime = timing ? timing.endTime : 0;
        if (iterations === Infinity || !Number.isFinite(endTime)) {{
          hasInfiniteAnim = true;
        }} else if (endTime > 0 && endTime <= 10000) {{
          try {{ anim.finish(); }} catch (_) {{}}
        }}
      }}
    }}
  }} catch (_) {{}}

  const sigBefore = layoutSig();
  const mutBefore = globalThis.__shamanMutationCount || 0;
  await nextFrames();
  const sigAfter = layoutSig();
  const mutAfter = globalThis.__shamanMutationCount || 0;

  if (hasInfiniteAnim) {{
    const waitMs = Math.max(0, Math.min(animSettleMs, hardDeadline - performance.now()));
    if (waitMs > 0) {{
      await new Promise((resolve) => setTimeout(resolve, waitMs));
    }}
    await nextFrames();
    return {{ kind: 'continuous_animation', timedOut: false }};
  }}

  if (sigBefore === sigAfter && mutBefore === mutAfter) {{
    return {{ kind: 'automatic', timedOut: false }};
  }}

  // Layout or DOM was still changing right after load: wait for quiescence
  // within a bounded window so short async renders settle cleanly while
  // continuous timers/animations do not hang.
  const quietWindowDeadline = Math.min(hardDeadline, start + Math.max(animSettleMs, 1000));
  let prevSig = sigAfter;
  let prevMut = mutAfter;
  let stableChecks = 0;
  while (performance.now() < quietWindowDeadline) {{
    const step = Math.min(60, Math.max(10, quietWindowDeadline - performance.now()));
    await new Promise((resolve) => setTimeout(resolve, step));
    await nextFrames();
    const curSig = layoutSig();
    const curMut = globalThis.__shamanMutationCount || 0;
    if (curSig === prevSig && curMut === prevMut) {{
      stableChecks += 1;
      if (stableChecks >= 2) {{
        return {{ kind: 'automatic', timedOut: false }};
      }}
    }} else {{
      stableChecks = 0;
      prevSig = curSig;
      prevMut = curMut;
    }}
  }}

  return {{ kind: 'continuous_animation', timedOut: false }};
}})()"#
    )
}

const ONE_FRAME_JS: &str = r#"new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))"#;

const MEASURE_CONTENT_JS: &str = r#"(() => {
  const docEl = document.documentElement;
  const body = document.body;
  let maxRight = 0;
  let maxBottom = 0;

  if (body) {
    const bodyStyle = getComputedStyle(body);
    const marginLeft = parseFloat(bodyStyle.marginLeft) || 0;
    const marginRight = parseFloat(bodyStyle.marginRight) || 0;
    const marginTop = parseFloat(bodyStyle.marginTop) || 0;
    const marginBottom = parseFloat(bodyStyle.marginBottom) || 0;
    const bodyRect = body.getBoundingClientRect();
    maxRight = Math.max(maxRight, bodyRect.right + marginRight, body.scrollWidth + marginLeft);
    maxBottom = Math.max(maxBottom, bodyRect.bottom + marginBottom);

    let visited = 0;
    const MAX_NODES = 5000;
    const walk = (node, clipRight, clipBottom) => {
      if (visited >= MAX_NODES) return;
      for (let child = node.firstElementChild; child; child = child.nextElementSibling) {
        if (++visited > MAX_NODES) return;
        const style = getComputedStyle(child);
        if (style.display === 'none') continue;
        const rect = child.getBoundingClientRect();
        const r = clipRight === null ? rect.right : Math.min(rect.right, clipRight);
        const b = clipBottom === null ? rect.bottom : Math.min(rect.bottom, clipBottom);
        if (rect.width > 0 || rect.height > 0) {
          if (r > maxRight) maxRight = r;
          if (b > maxBottom) maxBottom = b;
        }
        const clipsX = style.overflowX === 'hidden' || style.overflowX === 'scroll' || style.overflowX === 'auto' || style.overflowX === 'clip';
        const clipsY = style.overflowY === 'hidden' || style.overflowY === 'scroll' || style.overflowY === 'auto' || style.overflowY === 'clip';
        const nextClipRight = clipsX ? r : clipRight;
        const nextClipBottom = clipsY ? b : clipBottom;
        walk(child, nextClipRight, nextClipBottom);
      }
    };
    walk(body, null, null);
    if (bodyStyle.overflowY !== 'hidden' && bodyStyle.overflowY !== 'clip') {
      maxBottom = Math.max(maxBottom, body.scrollHeight + marginTop + marginBottom);
    }
  }

  if (docEl) {
    maxRight = Math.max(maxRight, docEl.scrollWidth);
  }

  const brokenImages = [];
  const incompleteImages = [];
  for (const img of Array.from(document.images || [])) {
    const src = String(img.getAttribute('src') || img.src || '(empty src)');
    if (!img.complete) {
      incompleteImages.push(src);
    } else if (img.naturalWidth === 0) {
      brokenImages.push(src);
    }
  }

  return {
    contentWidth: Math.max(0, Math.ceil(maxRight)),
    contentHeight: Math.max(0, Math.ceil(maxBottom)),
    brokenImages: brokenImages.slice(0, 32),
    incompleteImages: incompleteImages.slice(0, 32),
    cspViolations: Array.isArray(globalThis.__shamanCspViolations)
      ? globalThis.__shamanCspViolations.slice(0, 64)
      : [],
  };
})()"#;

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;

    #[test]
    fn isolated_preview_args_never_disable_chromium_sandbox_and_block_network() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = isolated_preview_args(dir.path(), 760);
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();

        for forbidden in FORBIDDEN_SANDBOX_FLAGS {
            assert!(
                !joined
                    .iter()
                    .any(|arg| arg == forbidden || arg.starts_with(&format!("{forbidden}="))),
                "forbidden sandbox flag `{forbidden}` appeared in {joined:?}"
            );
        }
        assert!(
            joined
                .iter()
                .any(|a| a == "--host-resolver-rules=MAP * ~NOTFOUND")
        );
        assert!(
            joined
                .iter()
                .any(|a| a == "--proxy-bypass-list=<-loopback>")
        );
        assert!(
            joined
                .iter()
                .any(|a| a == "--force-webrtc-ip-handling-policy=disable_non_proxied_udp")
        );
        assert!(joined.iter().any(|a| a == "--window-size=760,600"));
    }

    #[test]
    fn parses_only_loopback_devtools_websocket_urls() {
        assert_eq!(
            parse_devtools_ws_url(
                "DevTools listening on ws://127.0.0.1:9222/devtools/browser/abc-123"
            ),
            Some("ws://127.0.0.1:9222/devtools/browser/abc-123".to_owned())
        );
        assert_eq!(
            parse_devtools_ws_url("DevTools listening on ws://0.0.0.0:9222/devtools/browser/x"),
            None
        );
        assert_eq!(
            parse_devtools_ws_url("DevTools listening on ws://example.com:9222/devtools/browser/x"),
            None
        );
    }

    #[test]
    fn preview_csp_enforces_opaque_sandbox_and_denies_network_and_frames() {
        assert!(PREVIEW_CSP_HEADER.contains("sandbox allow-scripts"));
        assert!(!PREVIEW_CSP_HEADER.contains("allow-same-origin"));
        assert!(PREVIEW_CSP_HEADER.contains("default-src 'none'"));
        assert!(
            PREVIEW_CSP_HEADER
                .contains("script-src 'unsafe-inline' https://preview.shaman.invalid/libs/")
        );
        assert!(
            PREVIEW_CSP_HEADER
                .contains("style-src 'unsafe-inline' https://preview.shaman.invalid/libs/")
        );
        assert!(PREVIEW_CSP_HEADER.contains(
            "img-src https://preview.shaman.invalid/assets/ https://preview.shaman.invalid/libs/ data: blob:"
        ));
        assert!(
            PREVIEW_CSP_HEADER
                .contains("font-src https://preview.shaman.invalid/libs/ data: blob:")
        );
        assert!(PREVIEW_CSP_HEADER.contains("connect-src 'none'"));
        assert!(PREVIEW_CSP_HEADER.contains("frame-src 'none'"));
    }

    #[test]
    fn captured_asset_map_keys_synthetic_origin_urls_from_memory() {
        let map = build_captured_asset_map(&[
            CapturedVisualAsset {
                key: "assets/deadbeef.png".to_owned(),
                content_hash: "deadbeef".to_owned(),
                mime_type: "image/png".to_owned(),
                bytes: Bytes::from_static(&b"png-bytes"[..]),
                kind: CapturedAssetKind::EmbeddedImage,
            },
            CapturedVisualAsset {
                key: "libs/chart.js/chart.umd.min.js".to_owned(),
                content_hash: "cafebabe".to_owned(),
                mime_type: "application/javascript".to_owned(),
                bytes: Bytes::from_static(&b"window.Chart = {};"[..]),
                kind: CapturedAssetKind::BundledLibraryRuntime,
            },
            CapturedVisualAsset {
                key: "libs/chart.js/LICENSE.md".to_owned(),
                content_hash: "01234567".to_owned(),
                mime_type: "text/plain; charset=utf-8".to_owned(),
                bytes: Bytes::from_static(&b"MIT"[..]),
                kind: CapturedAssetKind::BundledLibraryLicense,
            },
        ]);
        let img = map
            .get("https://preview.shaman.invalid/assets/deadbeef.png")
            .expect("synthetic origin image URL registered");
        assert_eq!(img.mime_type, "image/png");
        assert!(img.allows_resource_type("Image"));
        assert!(!img.allows_resource_type("Script"));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&img.body_b64)
                .unwrap(),
            b"png-bytes"
        );

        let js = map
            .get("https://preview.shaman.invalid/libs/chart.js/chart.umd.min.js")
            .expect("synthetic origin bundled script URL registered");
        assert_eq!(js.mime_type, "application/javascript");
        assert!(js.allows_resource_type("Script"));
        assert!(!js.allows_resource_type("Image"));

        assert!(
            !map.contains_key("https://preview.shaman.invalid/libs/chart.js/LICENSE.md"),
            "licence notices are persisted for publication/export and not exposed to preview pages"
        );
    }

    #[test]
    fn bootstrap_script_exposes_shaman_preview_api_and_chart_suppression() {
        let dark_js = preview_page_bootstrap_js(PreviewAppearance::Dark);
        assert!(dark_js.contains("isPreview: true"));
        assert!(dark_js.contains("appearance: 'dark'"));
        assert!(dark_js.contains("delete globalThis.__shaman_preview_signal"));
        assert!(dark_js.contains("const isChartJsCtor ="));
        assert!(dark_js.contains("if (!isChartJsCtor(Ctor)) return Ctor;"));
        assert!(dark_js.contains("!Array.isArray(args[1])"));
        assert!(dark_js.contains("Ctor.defaults.animation = false"));
        assert!(dark_js.contains("nextOptions.animation = false"));
        assert!(dark_js.contains("Object.defineProperty(globalThis, 'Chart'"));

        let light_js = preview_page_bootstrap_js(PreviewAppearance::Light);
        assert!(light_js.contains("appearance: 'light'"));
    }

    #[test]
    fn viewport_readiness_budget_reserves_capture_headroom_across_six_viewports() {
        let configured = Duration::from_secs(3);

        // Single viewport keeps full configured 3s readiness timeout.
        assert_eq!(
            viewport_readiness_budget(Duration::from_secs(19), 1, configured),
            Duration::from_secs(3)
        );

        // Six stuck viewports with 19s remaining divide remaining time minus
        // 6 * 750ms capture headroom evenly (~2.41s each), staying safely inside 20s.
        let six_share = viewport_readiness_budget(Duration::from_secs(19), 6, configured);
        assert!(
            six_share > Duration::from_secs(2) && six_share < configured,
            "expected fair share between 2s and 3s, got {six_share:?}"
        );
        assert!(
            six_share * 6 + CAPTURE_HEADROOM_PER_VIEWPORT * 6 <= Duration::from_secs(19),
            "total budgeted readiness + capture headroom must fit inside remaining timeout"
        );

        // Very tight remaining time gracefully clamps to zero without underflow.
        assert_eq!(
            viewport_readiness_budget(Duration::from_millis(200), 6, configured),
            Duration::ZERO
        );
    }
}

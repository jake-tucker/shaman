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
    time::Duration,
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
    CapturedVisualAsset, MAX_CAPTURE_HEIGHT_PX, MAX_CONSOLE_ENTRIES, MAX_EXCEPTION_ENTRIES,
    MAX_RESOURCE_ISSUES, MAX_RESOURCE_URL_CHARS, PreviewError, PreviewRenderOutput, PreviewRequest,
    VisualPreviewRunner, is_valid_png, truncate_chars,
};
use crate::{
    preview_browser::{
        FORBIDDEN_SANDBOX_FLAGS, HostSpec, InstalledState, LaunchFailure, PreviewBrowserManager,
        classify_launch_failure,
    },
    process_tree::{Descendants, ProcessTree},
    protocol::{PreviewConsoleEntry, PreviewResourceIssue, PreviewScriptException},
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
/// `https://preview.shaman.invalid/assets/`.
pub const PREVIEW_CSP_HEADER: &str = "sandbox allow-scripts; \
    default-src 'none'; \
    script-src 'unsafe-inline'; \
    style-src 'unsafe-inline'; \
    img-src https://preview.shaman.invalid/assets/ data: blob:; \
    font-src data: blob:; \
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
            run_cdp_preview(&executable_path, &self.host, request),
        )
        .await
        .map_err(|_| PreviewError::TimedOut(timeout))?
    }
}

async fn run_cdp_preview(
    executable: &Path,
    host: &HostSpec,
    request: &PreviewRequest,
) -> Result<PreviewRenderOutput, PreviewError> {
    let profile_dir = tempfile::tempdir().map_err(|error| {
        PreviewError::ExecutionFailed(format!(
            "could not create isolated browser profile directory: {error}"
        ))
    })?;

    let args = isolated_preview_args(profile_dir.path(), request.viewport_width);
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

    let outcome = drive_cdp_session(&ws_url, request).await;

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

struct CdpClient {
    ws: WsStream,
    next_id: u64,
    page_session_id: Option<String>,
    html_base64: String,
    captured_assets: HashMap<String, (String, String)>,
    initial_document_served: bool,
    load_fired: bool,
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

    async fn wait_for_load(&mut self, frame_id: &str) -> Result<(), PreviewError> {
        while !self.load_fired && !self.stopped_frames.contains(frame_id) {
            let msg = self.read_next_json().await?;
            if msg.get("method").is_some() {
                self.handle_event(&msg).await?;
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
                } else if matches!(resource_type.as_str(), "Image" | "Media" | "Other")
                    && let Some((mime_type, body_b64)) = self.captured_assets.get(&url).cloned()
                {
                    let _ = self
                        .send_raw(
                            sid.as_deref(),
                            "Fetch.fulfillRequest",
                            json!({
                                "requestId": request_id,
                                "responseCode": 200,
                                "responseHeaders": [
                                    { "name": "Content-Type", "value": mime_type },
                                    { "name": "X-Content-Type-Options", "value": "nosniff" },
                                    { "name": "Cache-Control", "value": "no-store" },
                                    { "name": "Access-Control-Allow-Origin", "value": "*" },
                                ],
                                "body": body_b64,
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

async fn drive_cdp_session(
    ws_url: &str,
    request: &PreviewRequest,
) -> Result<PreviewRenderOutput, PreviewError> {
    let mut cdp = CdpClient::connect(ws_url, &request.html, &request.assets).await?;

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
                "width": request.viewport_width,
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

    // Collect CSP violations in an isolated V8 world so untrusted page scripts
    // cannot tamper with or suppress violation reporting.
    cdp.send_command(
        Some(&session_id),
        "Page.addScriptToEvaluateOnNewDocument",
        json!({
            "source": CSP_PROBE_BOOTSTRAP_JS,
            "worldName": ISOLATED_WORLD_NAME,
        }),
    )
    .await?;

    set_viewport(
        &mut cdp,
        &session_id,
        request.viewport_width,
        INITIAL_MEASURE_HEIGHT_PX,
    )
    .await?;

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

    cdp.wait_for_load(&frame_id).await?;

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

    // Let fonts and two paint frames settle before measuring.
    let _ = cdp
        .send_command(
            Some(&session_id),
            "Runtime.evaluate",
            json!({
                "contextId": isolated_context_id,
                "expression": SETTLE_FRAMES_JS,
                "awaitPromise": true,
                "returnByValue": true,
            }),
        )
        .await?;

    let first_metrics =
        measure_in_isolated_world(&mut cdp, &session_id, isolated_context_id).await?;

    // Harvest CSP violations and broken image elements observed after load.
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
    for src in &first_metrics.broken_images {
        if src.starts_with("http://")
            || src.starts_with("https://")
            || src.starts_with("file://")
            || src.starts_with("//")
        {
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
    set_viewport(
        &mut cdp,
        &session_id,
        request.viewport_width,
        PROBE_MEASURE_HEIGHT_PX,
    )
    .await?;
    let _ = cdp
        .send_command(
            Some(&session_id),
            "Runtime.evaluate",
            json!({
                "contextId": isolated_context_id,
                "expression": ONE_FRAME_JS,
                "awaitPromise": true,
                "returnByValue": true,
            }),
        )
        .await?;
    let second_metrics =
        measure_in_isolated_world(&mut cdp, &session_id, isolated_context_id).await?;

    if second_metrics
        .content_height
        .saturating_sub(first_metrics.content_height)
        >= DYNAMIC_VH_GROWTH_THRESHOLD_PX
    {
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

    set_viewport(
        &mut cdp,
        &session_id,
        request.viewport_width,
        captured_height,
    )
    .await?;
    let _ = cdp
        .send_command(
            Some(&session_id),
            "Runtime.evaluate",
            json!({
                "contextId": isolated_context_id,
                "expression": ONE_FRAME_JS,
                "awaitPromise": true,
                "returnByValue": true,
            }),
        )
        .await?;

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
                    "width": request.viewport_width,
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

    Ok(PreviewRenderOutput {
        png,
        viewport_width: request.viewport_width,
        content_width,
        content_height,
        captured_height,
        console: cdp.console,
        console_truncated: cdp.console_truncated,
        exceptions: cdp.exceptions,
        exceptions_truncated: cdp.exceptions_truncated,
        blocked_resources: cdp.blocked_resources,
        blocked_resources_truncated: cdp.blocked_resources_truncated,
        missing_resources: cdp.missing_resources,
        missing_resources_truncated: cdp.missing_resources_truncated,
    })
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
        csp_violations,
    })
}

fn build_captured_asset_map(assets: &[CapturedVisualAsset]) -> HashMap<String, (String, String)> {
    assets
        .iter()
        .map(|asset| {
            let url = format!("{PREVIEW_ORIGIN_BASE}{}", asset.key.trim_start_matches('/'));
            let body = base64::engine::general_purpose::STANDARD.encode(&asset.bytes);
            (url, (asset.mime_type.clone(), body))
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

const CSP_PROBE_BOOTSTRAP_JS: &str = r#"(() => {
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
})();"#;

const SETTLE_FRAMES_JS: &str = r#"(async () => {
  if (document.fonts && document.fonts.ready) {
    await Promise.race([
      document.fonts.ready.catch(() => {}),
      new Promise((resolve) => setTimeout(resolve, 1000)),
    ]);
  }
  await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  return true;
})()"#;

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
  for (const img of Array.from(document.images || [])) {
    if (!img.complete || img.naturalWidth === 0) {
      brokenImages.push(String(img.getAttribute('src') || img.src || '(empty src)'));
    }
  }

  return {
    contentWidth: Math.max(0, Math.ceil(maxRight)),
    contentHeight: Math.max(0, Math.ceil(maxBottom)),
    brokenImages: brokenImages.slice(0, 32),
    cspViolations: Array.isArray(globalThis.__shamanCspViolations)
      ? globalThis.__shamanCspViolations.slice(0, 64)
      : [],
  };
})()"#;

#[cfg(test)]
mod tests {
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
                .contains("img-src https://preview.shaman.invalid/assets/ data: blob:")
        );
        assert!(PREVIEW_CSP_HEADER.contains("connect-src 'none'"));
        assert!(PREVIEW_CSP_HEADER.contains("frame-src 'none'"));
    }

    #[test]
    fn captured_asset_map_keys_synthetic_origin_urls_from_memory() {
        let map = build_captured_asset_map(&[CapturedVisualAsset {
            key: "assets/deadbeef.png".to_owned(),
            content_hash: "deadbeef".to_owned(),
            mime_type: "image/png".to_owned(),
            bytes: Arc::from(&b"png-bytes"[..]),
        }]);
        let (mime, body) = map
            .get("https://preview.shaman.invalid/assets/deadbeef.png")
            .expect("synthetic origin URL registered");
        assert_eq!(mime, "image/png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(body)
                .unwrap(),
            b"png-bytes"
        );
    }
}

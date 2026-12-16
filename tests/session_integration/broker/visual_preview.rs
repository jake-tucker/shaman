//! Broker `preview_visual` integration tests at the real Server + Broker +
//! ControlledProvider boundary (#1219).
//!
//! Uses real session credentials, real MCP streamable-HTTP calls, controlled
//! providers, an injectable [`VisualPreviewRunner`], and an injectable
//! [`ServerClock`] so every path runs deterministically without fetching a
//! browser or waiting out production delays.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{Value, json};
use shaman::{
    protocol::{
        Activity, ActivityStatus, ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy,
        CodexSandboxMode, IssueInviteRequest, IssuedInvite, PREVIEW_VISUAL_TOOL, PeerGrantPreset,
        PreviewConsoleEntry, PreviewId, PreviewResourceIssue, PreviewScriptException,
        RedeemInviteRequest, Way,
    },
    provider::{
        ProviderActivityId, ProviderEvent, ProviderSubagentId, ProviderSubagentStatus,
        ProviderToolCallStatus, ToolCallInput, ToolCallPictures,
    },
    server::{ServerClock, ServerConfig, ServerTimings, SharedVisualPreviewRunner},
    visual_preview::{
        DEFAULT_VIEWPORT_WIDTH_PX, MAX_CAPTURE_HEIGHT_PX, MAX_INLINE_HTML_BYTES, PNG_SIGNATURE,
        PreviewError, PreviewRenderOutput, PreviewRequest, VisualPreviewConfig,
        VisualPreviewRunner,
    },
};
use shaman_client_model::transcript::{FoldStep, MemberSummary, Opening};
use tokio::sync::{Barrier, Notify};

use super::{
    attribution::{NATIVE_THREAD, ROOT_THREAD, native_client, spawn_native},
    sidekick::start_sidekick,
    *,
};

fn identity_for(selection: AgentSelection) -> AgentIdentity {
    AgentIdentity {
        agent: AgentId::new(format!("{}-agent", selection.provider)),
        selection,
    }
}

fn minimal_png() -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([0x1e, 0x90, 0xff, 0xff]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode minimal PNG");
    out
}

/// Deterministic injectable preview runner for Broker integration tests.
struct ScriptedPreviewRunner {
    template: PreviewRenderOutput,
    calls: Arc<AtomicUsize>,
}

impl ScriptedPreviewRunner {
    fn clean() -> (Arc<Self>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let runner = Arc::new(Self {
            template: PreviewRenderOutput {
                png: minimal_png(),
                viewport_width: DEFAULT_VIEWPORT_WIDTH_PX,
                content_width: DEFAULT_VIEWPORT_WIDTH_PX,
                content_height: 480,
                captured_height: 480,
                console: vec![],
                console_truncated: false,
                exceptions: vec![],
                exceptions_truncated: false,
                blocked_resources: vec![],
                blocked_resources_truncated: false,
                missing_resources: vec![],
                missing_resources_truncated: false,
            },
            calls: Arc::clone(&calls),
        });
        (runner, calls)
    }

    fn rich_diagnostics() -> Arc<Self> {
        Arc::new(Self {
            template: PreviewRenderOutput {
                png: minimal_png(),
                viewport_width: DEFAULT_VIEWPORT_WIDTH_PX,
                content_width: 980,
                content_height: 5_100,
                captured_height: MAX_CAPTURE_HEIGHT_PX,
                console: vec![PreviewConsoleEntry {
                    level: "warn".to_owned(),
                    text: "series clipped".to_owned(),
                }],
                console_truncated: false,
                exceptions: vec![PreviewScriptException {
                    message: "ReferenceError: chartData is not defined".to_owned(),
                    line: Some(14),
                    column: Some(7),
                }],
                exceptions_truncated: false,
                blocked_resources: vec![PreviewResourceIssue {
                    url: "https://cdn.example.com/lib.js".to_owned(),
                    resource_type: "script".to_owned(),
                    reason: "external or host resource blocked by preview isolation".to_owned(),
                }],
                blocked_resources_truncated: false,
                missing_resources: vec![PreviewResourceIssue {
                    url: "data:image/png;base64,corrupt".to_owned(),
                    resource_type: "image".to_owned(),
                    reason: "image failed to load or decode".to_owned(),
                }],
                missing_resources_truncated: false,
            },
            calls: Arc::new(AtomicUsize::new(0)),
        })
    }
}

#[async_trait]
impl VisualPreviewRunner for ScriptedPreviewRunner {
    async fn render(
        &self,
        request: &PreviewRequest,
        _timeout: Duration,
    ) -> Result<PreviewRenderOutput, PreviewError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut out = self.template.clone();
        out.viewport_width = request.viewport_width;
        Ok(out)
    }
}

fn timings_with_runner(
    runner: Arc<dyn VisualPreviewRunner>,
    clock: ServerClock,
    config: VisualPreviewConfig,
) -> ServerTimings {
    let mut timings = ServerTimings::default().with_clock(clock);
    timings.visual_preview_runner = Some(SharedVisualPreviewRunner(runner));
    timings.visual_preview = config;
    timings
}

fn assert_png_image_block(result: &Value) -> Vec<u8> {
    assert_ne!(
        result["isError"],
        json!(true),
        "expected successful preview_visual result: {result}"
    );
    let content = result["content"]
        .as_array()
        .expect("MCP CallToolResult has content array");
    let image_block = content
        .iter()
        .find(|block| block["type"] == json!("image"))
        .unwrap_or_else(|| panic!("expected an MCP image content block in {result}"));
    assert_eq!(image_block["mimeType"], json!("image/png"));
    let data = image_block["data"]
        .as_str()
        .expect("image content block carries base64 PNG data");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .expect("valid base64 PNG");
    assert!(
        bytes.starts_with(&PNG_SIGNATURE),
        "decoded image block must be a real PNG"
    );
    bytes
}

fn preview_id_of(result: &Value) -> PreviewId {
    let raw = result["structuredContent"]["preview_id"]
        .as_str()
        .expect("preview_visual returns preview_id");
    PreviewId::parse(raw).expect("valid PreviewId")
}

#[tokio::test]
async fn ordinary_agent_previews_inline_html_receives_png_and_bounded_diagnostics_scoped_to_session()
 {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let runner = ScriptedPreviewRunner::rich_diagnostics();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-ordinary",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (session_a, handoff_a, _prov_a) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let (session_b, _handoff_b, _prov_b) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;

    let mut client = McpClient::handed(&handoff_a);
    client.initialize().await;

    // Default viewport width is desktop transcript width (760 px).
    let result = client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<!doctype html><div>Benchmark chart</div>" }),
        )
        .await;
    assert_png_image_block(&result);
    let preview_id = preview_id_of(&result);
    let diag = &result["structuredContent"];
    assert_eq!(diag["viewport_width"], json!(DEFAULT_VIEWPORT_WIDTH_PX));
    assert_eq!(diag["content_width"], json!(980));
    assert_eq!(diag["content_height"], json!(5_100));
    assert_eq!(diag["captured_height"], json!(MAX_CAPTURE_HEIGHT_PX));
    assert_eq!(diag["truncated"], json!(true));
    assert_eq!(diag["horizontal_overflow"], json!(true));
    assert_eq!(diag["console"][0]["level"], json!("warn"));
    assert_eq!(diag["console"][0]["text"], json!("series clipped"));
    assert_eq!(
        diag["exceptions"][0]["message"],
        json!("ReferenceError: chartData is not defined")
    );
    assert_eq!(
        diag["blocked_resources"][0]["url"],
        json!("https://cdn.example.com/lib.js")
    );
    assert_eq!(
        diag["missing_resources"][0]["url"],
        json!("data:image/png;base64,corrupt")
    );
    assert!(
        diag["warnings"].as_array().is_some_and(|w| !w.is_empty()),
        "warnings flag overflow, truncation, exceptions, and resource issues: {diag}"
    );

    // Session scoping: session A owns preview_id, session B cannot access or consume it.
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(session_a, &preview_id)
            .is_some()
    );
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(session_b, &preview_id)
            .is_none()
    );
    assert!(
        hosted
            .server
            .visual_previews()
            .take_preview(session_b, &preview_id)
            .is_none()
    );

    // Custom viewport width within 240..=1600 is honoured.
    let narrow = client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<p>Narrow card</p>", "viewport_width": 420 }),
        )
        .await;
    assert_png_image_block(&narrow);
    assert_eq!(narrow["structuredContent"]["viewport_width"], json!(420));

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn sidekick_brokered_subagent_and_readonly_or_planning_sessions_can_preview_visuals() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let (runner, _) = ScriptedPreviewRunner::clean();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-roles",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    // 1. Sidekick session.
    let (sidekick_id, mut sidekick_client, _sidekick_provider) =
        start_sidekick(&descriptor, &mut hosted.claude).await;
    assert!(
        sidekick_client
            .listed_tools()
            .await
            .contains(&PREVIEW_VISUAL_TOOL.to_owned())
    );
    let sidekick_preview = sidekick_client
        .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<h1>Sidekick</h1>" }))
        .await;
    assert_png_image_block(&sidekick_preview);
    let sidekick_preview_id = preview_id_of(&sidekick_preview);
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(sidekick_id, &sidekick_preview_id)
            .is_some()
    );

    // 2. Local brokered subagent spawned by Sidekick.
    let subagent_id = sidekick_client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let start = timeout(PROGRESS_DEADLINE, hosted.codex.next_start())
        .await
        .expect("subagent starts");
    let subagent_handoff = start.broker().expect("broker handoff for subagent").clone();
    let _subagent_provider = start.succeed(identity_for(default_selection(&codex_models())));
    let mut subagent_client = McpClient::handed(&subagent_handoff);
    subagent_client.initialize().await;
    let subagent_preview = subagent_client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<h1>Subagent chart</h1>" }),
        )
        .await;
    assert_png_image_block(&subagent_preview);
    let subagent_preview_id = preview_id_of(&subagent_preview);
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(subagent_id, &subagent_preview_id)
            .is_some()
    );
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(sidekick_id, &subagent_preview_id)
            .is_none(),
        "parent cannot consume its brokered subagent's preview ID"
    );

    // 3. Restricted / non-editing (Claude DontAsk) session.
    let mut restricted_req = session_request(
        &workspace,
        default_selection(&claude_models()),
        "Plan with a visual",
    );
    restricted_req.approval_posture = Some(ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::DontAsk,
    });
    let restricted_session = create_session(&descriptor, &restricted_req)
        .await
        .session
        .id;
    let restricted_start = timeout(PROGRESS_DEADLINE, hosted.claude.next_start())
        .await
        .expect("restricted session starts");
    let restricted_handoff = restricted_start.broker().expect("broker").clone();
    let _restricted_provider =
        restricted_start.succeed(identity_for(default_selection(&claude_models())));
    let mut restricted_client = McpClient::handed(&restricted_handoff);
    restricted_client.initialize().await;
    let restricted_preview = restricted_client
        .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<div>Plan</div>" }))
        .await;
    assert_png_image_block(&restricted_preview);
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(restricted_session, &preview_id_of(&restricted_preview))
            .is_some()
    );

    // 4. Read-only mode (Codex ReadOnly) session.
    let mut ro_req = session_request(
        &workspace,
        default_selection(&codex_models()),
        "Explain read-only with a visual",
    );
    ro_req.approval_posture = Some(ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    });
    let readonly_session = create_session(&descriptor, &ro_req).await.session.id;
    let ro_start = timeout(PROGRESS_DEADLINE, hosted.codex.next_start())
        .await
        .expect("readonly session starts");
    let ro_handoff = ro_start.broker().expect("broker").clone();
    let _ro_provider = ro_start.succeed(identity_for(default_selection(&codex_models())));
    let mut ro_client = McpClient::handed(&ro_handoff);
    ro_client.initialize().await;
    let ro_preview = ro_client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<div>Read-only</div>" }),
        )
        .await;
    assert_png_image_block(&ro_preview);
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(readonly_session, &preview_id_of(&ro_preview))
            .is_some()
    );

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn remote_brokered_subagent_runs_preview_visual_on_owning_serving_server_without_clients() {
    let remote_state = tempfile::tempdir().expect("remote state dir");
    let local_state = tempfile::tempdir().expect("local state dir");
    let remote_workspace = tempfile::tempdir().expect("remote workspace");

    let (remote_clock, _remote_hand) = ServerClock::manual();
    let (remote_runner, remote_calls) = ScriptedPreviewRunner::clean();
    let (remote_claude_rt, mut remote_claude) =
        ControlledProvider::with_provider(ProviderId::new("claude"), claude_models());
    let remote_config = ServerConfig::new(remote_state.path(), "broker-preview-remote-serving")
        .expect("remote config")
        .with_home_dir(crate::support::own_home(remote_state.path()));
    let remote_server = crate::support::enabled_server::spawn_with_source_control(
        remote_config,
        vec![remote_claude_rt],
        timings_with_runner(remote_runner, remote_clock, VisualPreviewConfig::default()),
        Arc::new(shaman::source_control::GitSourceControl::default()),
    )
    .await
    .expect("spawn remote server");
    let remote_desc = remote_server.descriptor().clone();

    // Enable serving on loopback on the remote server and issue an invite.
    mutate_setting(
        &remote_desc,
        SettingMutation::ServingBindAddress {
            value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        },
    )
    .await;
    mutate_setting(
        &remote_desc,
        SettingMutation::ServingPort { value: Some(0) },
    )
    .await;
    mutate_setting(
        &remote_desc,
        SettingMutation::ServingListener { value: Some(true) },
    )
    .await;
    mutate_setting(
        &remote_desc,
        SettingMutation::ServingEnabled { value: Some(true) },
    )
    .await;
    let serving_addr = timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(addr) = remote_server.serving_address() {
                break addr;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("remote serving listener binds");

    let invite: IssuedInvite = crate::support::loopback_client()
        .post(format!("{}/v1/pairing/invites", remote_desc.base_url))
        .bearer_auth(&remote_desc.token)
        .json(
            &IssueInviteRequest::offering(vec![Way::Direct(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                serving_addr.port(),
            ))])
            .granting(PeerGrantPreset::Full.grant()),
        )
        .send()
        .await
        .expect("issue invite")
        .json()
        .await
        .expect("decode invite");

    let (local_clock, _local_hand) = ServerClock::manual();
    let (local_runner, local_calls) = ScriptedPreviewRunner::clean();
    let mut local = host_providers_with_timings(
        local_state.path(),
        "broker-preview-local-caller",
        None,
        timings_with_runner(local_runner, local_clock, VisualPreviewConfig::default()),
    )
    .await;
    let local_desc = local.server.descriptor().clone();

    let redeem = crate::support::loopback_client()
        .post(format!("{}/v1/pairing/remotes", local_desc.base_url))
        .bearer_auth(&local_desc.token)
        .json(&RedeemInviteRequest {
            name: Some("workstation".to_owned()),
            invite: invite.invite,
            ways: Vec::new(),
            pair_back: false,
        })
        .send()
        .await
        .expect("redeem invite");
    assert_eq!(redeem.status(), StatusCode::OK);

    let local_ws = local.workspace.path().to_owned();
    let (_caller_id, caller_handoff, _caller_prov) = start_session(
        &local_desc,
        &mut local.claude,
        &local_ws,
        default_selection(&claude_models()),
    )
    .await;
    let mut caller_client = McpClient::handed(&caller_handoff);
    caller_client.initialize().await;

    let mut spawn_args = researcher("claude", "haiku", json!({}));
    spawn_args["origin"] = json!("workstation");
    spawn_args["directory"] = json!(remote_workspace.path());
    let remote_subagent_id = caller_client.spawn_subagent(spawn_args).await;

    let remote_start = timeout(PROGRESS_DEADLINE, remote_claude.next_start())
        .await
        .expect("remote subagent starts on serving server");
    let remote_handoff = remote_start
        .broker()
        .expect("remote subagent gets Broker handoff on serving server")
        .clone();
    let _remote_provider = remote_start.succeed(identity_for(AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("haiku"),
        options: Vec::new(),
    }));
    let mut remote_client = McpClient::handed(&remote_handoff);
    remote_client.initialize().await;

    let listed = remote_client.listed_tools().await;
    assert!(
        listed.contains(&PREVIEW_VISUAL_TOOL.to_owned()),
        "{listed:?}"
    );

    let preview = remote_client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<div>Rendered on remote server</div>" }),
        )
        .await;
    assert_png_image_block(&preview);
    let preview_id = preview_id_of(&preview);

    assert_eq!(
        remote_calls.load(Ordering::SeqCst),
        1,
        "preview ran on the owning Serving Server"
    );
    assert_eq!(
        local_calls.load(Ordering::SeqCst),
        0,
        "local server never ran the remote subagent's preview"
    );
    assert!(
        remote_server
            .visual_previews()
            .get_preview(remote_subagent_id, &preview_id)
            .is_some()
    );

    local.server.shutdown().await.expect("shut down local");
    remote_server.shutdown().await.expect("shut down remote");
}

#[tokio::test]
async fn native_subagent_attribution_is_honoured_and_uncertain_attribution_is_rejected() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let (runner, _) = ScriptedPreviewRunner::clean();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-attribution",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (parent_id, handoff, parent_provider) = start_session(
        &descriptor,
        &mut hosted.codex,
        &workspace,
        default_selection(&codex_models()),
    )
    .await;
    let native_id = spawn_native(&descriptor, parent_id, &parent_provider, NATIVE_THREAD).await;

    // 1. Native subagent call with its own threadId is attributed strictly to native_id.
    let mut native = native_client(&handoff, NATIVE_THREAD).await;
    let native_result = native
        .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Native</p>" }))
        .await;
    assert_png_image_block(&native_result);
    let native_preview_id = preview_id_of(&native_result);
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(native_id, &native_preview_id)
            .is_some()
    );
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(parent_id, &native_preview_id)
            .is_none(),
        "native subagent preview must not belong to parent"
    );

    // 2. Confirmed root thread call (threadId == sessionId) is attributed to parent_id.
    let mut root = McpClient::handed(&handoff).with_call_meta(json!({
        "threadId": ROOT_THREAD,
        "sessionId": ROOT_THREAD,
    }));
    root.initialize().await;
    let parent_result = root
        .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Parent</p>" }))
        .await;
    assert_png_image_block(&parent_result);
    let parent_preview_id = preview_id_of(&parent_result);
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(parent_id, &parent_preview_id)
            .is_some()
    );
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(native_id, &parent_preview_id)
            .is_none()
    );

    // 3. Uncertain attribution while a native subagent is active must be rejected!
    for (label, meta) in [
        (
            "unknown threadId differing from sessionId",
            json!({ "threadId": "019a0e25-unknown", "sessionId": ROOT_THREAD }),
        ),
        (
            "unknown threadId without sessionId",
            json!({ "threadId": "019a0e25-never-spawned" }),
        ),
        ("non-string threadId", json!({ "threadId": 42 })),
        (
            "missing threadId while native subagent is active",
            json!({ "progressToken": 9 }),
        ),
    ] {
        let mut uncertain = McpClient::handed(&handoff).with_call_meta(meta.clone());
        uncertain.initialize().await;
        let refusal = uncertain
            .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Ambiguous</p>" }))
            .await;
        assert!(
            refusal.contains("could not confirm which session made this call"),
            "{label}: expected uncertain-attribution refusal, got: {refusal}"
        );
    }

    // Preview counts stayed strictly at 1 each (none of the uncertain calls leaked).
    assert_eq!(
        hosted.server.visual_previews().count_for_session(parent_id),
        1
    );
    assert_eq!(
        hosted.server.visual_previews().count_for_session(native_id),
        1
    );

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn limits_viewport_height_loops_concurrency_timeout_and_unavailable_browser_diagnostics() {
    // Part A: limits, viewport-height loop rejection, and unavailable real browser.
    let state_dir = tempfile::tempdir().expect("state dir");
    let mut hosted = host_providers(state_dir.path(), "broker-preview-unavailable", None).await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();
    let (_session_id, handoff, _prov) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    // Oversized HTML (> 512 KiB).
    let oversized = "x".repeat(MAX_INLINE_HTML_BYTES + 1);
    let err = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": oversized }))
        .await;
    assert!(err.contains("512 KiB"), "{err}");

    // Empty HTML.
    let err = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "   " }))
        .await;
    assert!(err.contains("non-empty"), "{err}");

    // Viewport width outside 240..=1600.
    for width in [239, 1601] {
        let err = client
            .refusal(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<p>ok</p>", "viewport_width": width }),
            )
            .await;
        assert!(
            err.contains("240") && err.contains("1600"),
            "{width}: {err}"
        );
    }

    // Viewport-height sizing feedback loops.
    for html in [
        "<style>body { min-height: 100vh; }</style><p>loop</p>",
        "<style>.chart { height: calc(100dvh - 20px); }</style>",
        "<div style=\"height: 100svh\">loop</div>",
    ] {
        let err = client
            .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": html }))
            .await;
        assert!(
            err.contains("viewport-height") && err.contains("feedback loop"),
            "{html}: {err}"
        );
    }

    // Real runner with no installed browser explains failure, remedy, and suggests Mermaid/Markdown.
    let unavailable = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Hello</p>" }))
        .await;
    assert!(
        unavailable.contains("not installed")
            && unavailable.contains("shaman server preview-browser install")
            && unavailable.contains("Mermaid")
            && unavailable.contains("Markdown"),
        "{unavailable}"
    );
    hosted.server.shutdown().await.expect("shut down server");

    // Part B: Concurrency cap of 2 per server (3rd call waits until one of the 2 finishes).
    struct GateRunner {
        entered: Arc<AtomicUsize>,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        both_in: Arc<Barrier>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl VisualPreviewRunner for GateRunner {
        async fn render(
            &self,
            request: &PreviewRequest,
            _timeout: Duration,
        ) -> Result<PreviewRenderOutput, PreviewError> {
            let order = self.entered.fetch_add(1, Ordering::SeqCst);
            let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            if order < 2 {
                self.both_in.wait().await;
                self.release.notified().await;
            }
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(PreviewRenderOutput {
                png: minimal_png(),
                viewport_width: request.viewport_width,
                content_width: request.viewport_width,
                content_height: 200,
                captured_height: 200,
                console: vec![],
                console_truncated: false,
                exceptions: vec![],
                exceptions_truncated: false,
                blocked_resources: vec![],
                blocked_resources_truncated: false,
                missing_resources: vec![],
                missing_resources_truncated: false,
            })
        }
    }

    let state_dir_b = tempfile::tempdir().expect("state dir B");
    let entered = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let both_in = Arc::new(Barrier::new(3));
    let release = Arc::new(Notify::new());
    let gate_runner = Arc::new(GateRunner {
        entered: Arc::clone(&entered),
        active: Arc::clone(&active),
        peak: Arc::clone(&peak),
        both_in: Arc::clone(&both_in),
        release: Arc::clone(&release),
    });
    let (clock, _hand) = ServerClock::manual();
    let mut hosted_b = host_providers_with_timings(
        state_dir_b.path(),
        "broker-preview-concurrency",
        None,
        timings_with_runner(
            gate_runner,
            clock,
            VisualPreviewConfig {
                timeout: Duration::from_secs(5),
                max_concurrent: 2,
                ttl: Duration::from_secs(60),
                sweep_interval: Duration::from_secs(60),
            },
        ),
    )
    .await;
    let desc_b = hosted_b.server.descriptor().clone();
    let ws_b = hosted_b.workspace.path().to_owned();
    let (_sid_b, handoff_b, _prov_b) = start_session(
        &desc_b,
        &mut hosted_b.claude,
        &ws_b,
        default_selection(&claude_models()),
    )
    .await;

    let mut c1 = McpClient::handed(&handoff_b);
    let mut c2 = McpClient::handed(&handoff_b);
    let mut c3 = McpClient::handed(&handoff_b);
    c1.initialize().await;
    c2.initialize().await;
    c3.initialize().await;

    let t1 = tokio::spawn(async move {
        c1.call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>1</p>" }))
            .await
    });
    let t2 = tokio::spawn(async move {
        c2.call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>2</p>" }))
            .await
    });

    both_in.wait().await;
    assert_eq!(active.load(Ordering::SeqCst), 2);
    assert_eq!(entered.load(Ordering::SeqCst), 2);

    // 3rd call must wait behind the semaphore and cannot exceed concurrency 2.
    let t3 = tokio::spawn(async move {
        c3.call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>3</p>" }))
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        entered.load(Ordering::SeqCst),
        2,
        "3rd preview must remain queued while 2 previews are running"
    );
    assert_eq!(peak.load(Ordering::SeqCst), 2);

    release.notify_waiters();
    let (r1, r2, r3) = tokio::join!(t1, t2, t3);
    assert_png_image_block(&r1.expect("t1"));
    assert_png_image_block(&r2.expect("t2"));
    assert_png_image_block(&r3.expect("t3"));
    assert_eq!(entered.load(Ordering::SeqCst), 3);
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    hosted_b.server.shutdown().await.expect("shut down server");

    // Part C: Execution timeout fails cleanly and suggests Mermaid/Markdown.
    struct HangingRunner;

    #[async_trait]
    impl VisualPreviewRunner for HangingRunner {
        async fn render(
            &self,
            _request: &PreviewRequest,
            _timeout: Duration,
        ) -> Result<PreviewRenderOutput, PreviewError> {
            std::future::pending::<()>().await;
            unreachable!()
        }
    }

    let state_dir_c = tempfile::tempdir().expect("state dir C");
    let (clock_c, _hand_c) = ServerClock::manual();
    let mut hosted_c = host_providers_with_timings(
        state_dir_c.path(),
        "broker-preview-timeout",
        None,
        timings_with_runner(
            Arc::new(HangingRunner),
            clock_c,
            VisualPreviewConfig {
                timeout: Duration::from_millis(80),
                max_concurrent: 2,
                ttl: Duration::from_secs(60),
                sweep_interval: Duration::from_secs(60),
            },
        ),
    )
    .await;
    let desc_c = hosted_c.server.descriptor().clone();
    let ws_c = hosted_c.workspace.path().to_owned();
    let (_sid_c, handoff_c, _prov_c) = start_session(
        &desc_c,
        &mut hosted_c.claude,
        &ws_c,
        default_selection(&claude_models()),
    )
    .await;
    let mut c_timeout = McpClient::handed(&handoff_c);
    c_timeout.initialize().await;
    let timed_out = c_timeout
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>slow</p>" }))
        .await;
    assert!(
        timed_out.contains("timed out")
            && timed_out.contains("Mermaid")
            && timed_out.contains("Markdown"),
        "{timed_out}"
    );
    hosted_c.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn unpublished_previews_discard_on_turn_settlement_session_deletion_and_clock_expiry() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, hand) = ServerClock::manual();
    let (runner, _) = ScriptedPreviewRunner::clean();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-lifecycle",
        None,
        timings_with_runner(
            runner,
            clock,
            VisualPreviewConfig {
                timeout: Duration::from_secs(5),
                max_concurrent: 2,
                ttl: Duration::from_secs(120),
                sweep_interval: Duration::from_secs(30),
            },
        ),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    // 1. Discard on TurnCompleted.
    let (sid_a, handoff_a, prov_a) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let mut client_a = McpClient::handed(&handoff_a);
    client_a.initialize().await;
    let p_a = preview_id_of(
        &client_a
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>A</p>" }))
            .await,
    );
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(sid_a, &p_a)
            .is_some()
    );
    prov_a
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_until(&descriptor, sid_a, "turn A settles", |snap| {
        snap.turns[0].status == TurnStatus::Completed
    })
    .await;
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(sid_a, &p_a)
            .is_none(),
        "unpublished preview must be discarded on TurnCompleted"
    );

    // 2. Discard on TurnFailed and native subagent settlement.
    let (sid_b, handoff_b, prov_b) = start_session(
        &descriptor,
        &mut hosted.codex,
        &workspace,
        default_selection(&codex_models()),
    )
    .await;
    let native_id = spawn_native(&descriptor, sid_b, &prov_b, NATIVE_THREAD).await;
    let mut native = native_client(&handoff_b, NATIVE_THREAD).await;
    let p_native = preview_id_of(
        &native
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Native</p>" }))
            .await,
    );
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(native_id, &p_native)
            .is_some()
    );
    prov_b
        .emit_and_wait_until_observed(ProviderEvent::SubagentCompleted {
            subagent_id: ProviderSubagentId::new(NATIVE_THREAD),
            status: ProviderSubagentStatus::Completed,
        })
        .await;
    read_until(&descriptor, native_id, "native subagent settles", |snap| {
        snap.turns[0].status == TurnStatus::Completed
    })
    .await;
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(native_id, &p_native)
            .is_none(),
        "native subagent unpublished preview must be discarded when its turn settles"
    );

    // 3. Expire abandoned unpublished preview when manual clock advances past TTL.
    let mut root_b = McpClient::handed(&handoff_b).with_call_meta(json!({
        "threadId": ROOT_THREAD,
        "sessionId": ROOT_THREAD,
    }));
    root_b.initialize().await;
    let p_abandoned = preview_id_of(
        &root_b
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Abandoned</p>" }))
            .await,
    );
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(sid_b, &p_abandoned)
            .is_some()
    );
    hand.advance(Duration::from_secs(121));
    timeout(PROGRESS_DEADLINE, async {
        while hosted
            .server
            .visual_previews()
            .get_preview(sid_b, &p_abandoned)
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("abandoned preview expires past TTL");

    prov_b
        .emit_and_wait_until_observed(ProviderEvent::TurnFailed {
            message: "boom".to_owned(),
        })
        .await;
    read_until(&descriptor, sid_b, "turn B fails", |snap| {
        snap.turns[0].status == TurnStatus::Failed
    })
    .await;

    // 4. Discard on session deletion (even if a preview was created while idle).
    let (sid_c, handoff_c, prov_c) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    prov_c
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_until(&descriptor, sid_c, "turn C settles", |snap| {
        snap.turns[0].status == TurnStatus::Completed
    })
    .await;
    let mut client_c = McpClient::handed(&handoff_c);
    client_c.initialize().await;
    let p_c = preview_id_of(
        &client_c
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Delete me</p>" }))
            .await,
    );
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(sid_c, &p_c)
            .is_some()
    );
    let deleted = crate::support::loopback_client()
        .delete(format!("{}/v1/sessions/{sid_c}", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("delete session");
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(sid_c, &p_c)
            .is_none(),
        "unpublished preview must be discarded when its session is deleted"
    );

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn preview_activity_is_compact_with_expandable_diagnostics_and_keeps_payloads_out_of_tool_details()
 {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let runner = ScriptedPreviewRunner::rich_diagnostics();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-activity",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (session_id, handoff, provider) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    let raw_html = "<!doctype html><div>SECRET_RAW_HTML_PAYLOAD_NEVER_IN_TRANSCRIPT</div>";
    let args = json!({ "html": raw_html, "viewport_width": 760 });
    let result = client.call_tool(PREVIEW_VISUAL_TOOL, args.clone()).await;
    let png_bytes = assert_png_image_block(&result);
    let diag_text = result["content"][0]["text"]
        .as_str()
        .expect("diagnostics text")
        .to_owned();

    // Simulate what the Provider harness projects when the Broker tool executes:
    // ToolCallInput::of strips raw HTML, and orchestration strips returned preview PNGs.
    let call_id = ProviderActivityId::new("call-preview-1");
    let mut returned_pictures = ToolCallPictures::new();
    returned_pictures.push_image(&base64::engine::general_purpose::STANDARD.encode(&png_bytes));

    provider
        .emit_and_wait_until_observed(ProviderEvent::ToolCallStarted {
            activity_id: call_id.clone(),
            name: PREVIEW_VISUAL_TOOL.to_owned(),
            server: Some("shaman".to_owned()),
            input: Some(ToolCallInput::of(
                Some("shaman"),
                PREVIEW_VISUAL_TOOL,
                &args,
            )),
            read: None,
        })
        .await;
    provider
        .emit_and_wait_until_observed(ProviderEvent::ToolCallOutputDelta {
            activity_id: call_id.clone(),
            content: diag_text,
        })
        .await;
    provider
        .emit_and_wait_until_observed(ProviderEvent::ToolCallCompleted {
            activity_id: call_id,
            status: ProviderToolCallStatus::Completed,
            omitted_parts: 1,
            pictures: returned_pictures,
        })
        .await;

    let snapshot = read_until(
        &descriptor,
        session_id,
        "preview tool call settles",
        |snap| {
            snap.activities.iter().any(|activity| {
                matches!(
                    activity,
                    Activity::ToolCall {
                        status: ActivityStatus::Completed,
                        ..
                    } if activity.is_visual_preview()
                )
            })
        },
    )
    .await;

    let preview_activity = snapshot
        .activities
        .iter()
        .find(|a| a.is_visual_preview())
        .expect("preview activity recorded");

    let Activity::ToolCall {
        input,
        output,
        omitted_parts,
        pictures,
        ..
    } = preview_activity
    else {
        unreachable!()
    };

    assert!(
        !input.contains("SECRET_RAW_HTML_PAYLOAD_NEVER_IN_TRANSCRIPT"),
        "raw HTML must never be stored in ToolCall input: {input}"
    );
    assert!(
        !output.contains("SECRET_RAW_HTML_PAYLOAD_NEVER_IN_TRANSCRIPT"),
        "raw HTML must never be stored in ToolCall output: {output}"
    );
    assert!(
        pictures.is_empty(),
        "unpublished preview PNG must not be persisted in ToolCall pictures: {pictures:?}"
    );
    assert_eq!(
        *omitted_parts, 0,
        "withheld preview PNG must not show an omitted-parts warning"
    );

    // Compact row summary in shaman-client-model.
    let summary = MemberSummary::of(preview_activity, &workspace).line();
    assert!(
        summary.starts_with("Preview visual · 760×4000 px"),
        "expected compact preview summary, got: {summary}"
    );
    assert!(summary.contains("truncated from 5100 px"), "{summary}");
    assert!(
        summary.contains("horizontal overflow (980 px)"),
        "{summary}"
    );
    assert!(summary.contains("1 exception"), "{summary}");
    assert!(summary.contains("1 blocked"), "{summary}");

    // Expandable diagnostics in shaman-client-model.
    let Opening::Output(opened) = Opening::of(preview_activity, FoldStep::Expanded) else {
        panic!("expected Opening::Output for expanded preview_visual");
    };
    assert!(
        opened.output.contains("Viewport: 760 px wide"),
        "{}",
        opened.output
    );
    assert!(
        opened
            .output
            .contains("ReferenceError: chartData is not defined (line 14:7)"),
        "{}",
        opened.output
    );
    assert!(
        opened.output.contains("https://cdn.example.com/lib.js"),
        "{}",
        opened.output
    );
    assert!(
        opened.output.contains("[warn] series clipped"),
        "{}",
        opened.output
    );

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn late_preview_completing_after_turn_settlement_is_discarded_not_stored() {
    struct PausingRunner {
        entered: Arc<Barrier>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl VisualPreviewRunner for PausingRunner {
        async fn render(
            &self,
            request: &PreviewRequest,
            _timeout: Duration,
        ) -> Result<PreviewRenderOutput, PreviewError> {
            self.entered.wait().await;
            self.release.notified().await;
            Ok(PreviewRenderOutput {
                png: minimal_png(),
                viewport_width: request.viewport_width,
                content_width: request.viewport_width,
                content_height: 240,
                captured_height: 240,
                console: vec![],
                console_truncated: false,
                exceptions: vec![],
                exceptions_truncated: false,
                blocked_resources: vec![],
                blocked_resources_truncated: false,
                missing_resources: vec![],
                missing_resources_truncated: false,
            })
        }
    }

    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Notify::new());
    let runner = Arc::new(PausingRunner {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-late-settlement",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (session_id, handoff, provider) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    let call_task = tokio::spawn(async move {
        client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Late</p>" }))
            .await
    });

    // Wait until the preview render is actively in flight, then settle the turn.
    entered.wait().await;
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_until(
        &descriptor,
        session_id,
        "turn settles while render in flight",
        |snap| snap.turns[0].status == TurnStatus::Completed,
    )
    .await;

    // Now let the in-flight render finish; it must NOT linger in the store.
    release.notify_one();
    let result = call_task.await.expect("preview task joins");
    let preview_id = preview_id_of(&result);
    assert!(
        hosted
            .server
            .visual_previews()
            .get_preview(session_id, &preview_id)
            .is_none(),
        "preview completing after turn settlement must be discarded, not stored"
    );
    assert_eq!(
        hosted
            .server
            .visual_previews()
            .count_for_session(session_id),
        0
    );

    hosted.server.shutdown().await.expect("shut down server");
}

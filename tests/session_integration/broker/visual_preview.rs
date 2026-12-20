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
        CodexSandboxMode, IssueInviteRequest, IssuedInvite, PREVIEW_VISUAL_TOOL,
        PUBLISH_VISUAL_TOOL, PeerGrantPreset, PreviewAppearance, PreviewConsoleEntry, PreviewId,
        PreviewReadiness, PreviewReadinessKind, PreviewResourceIssue, PreviewScriptException,
        PublishVisualResult, PublishedVisualSummary, RedeemInviteRequest, Way,
        session_visual_asset_path, session_visual_document_path, session_visual_path,
        session_visual_still_path,
    },
    provider::{
        ProviderActivityId, ProviderEvent, ProviderSubagentId, ProviderSubagentStatus,
        ProviderToolCallStatus, ToolCallInput, ToolCallPictures,
    },
    server::{ServerClock, ServerConfig, ServerTimings, SharedVisualPreviewRunner},
    visual_preview::{
        DEFAULT_VIEWPORT_WIDTH_PX, MAX_CAPTURE_HEIGHT_PX, MAX_EMBEDDED_IMAGE_BYTES,
        MAX_HTML_FILE_BYTES, MAX_INLINE_HTML_BYTES, MAX_PREVIEW_VIEWPORTS, PNG_SIGNATURE,
        PreviewError, PreviewRenderOutput, PreviewRequest, PreviewViewportRenderOutput,
        VisualPreviewConfig, VisualPreviewRunner,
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
    template: PreviewViewportRenderOutput,
    calls: Arc<AtomicUsize>,
}

impl ScriptedPreviewRunner {
    fn clean() -> (Arc<Self>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let runner = Arc::new(Self {
            template: PreviewViewportRenderOutput {
                label: "desktop".to_owned(),
                viewport_width: DEFAULT_VIEWPORT_WIDTH_PX,
                appearance: PreviewAppearance::Light,
                png: minimal_png(),
                content_width: DEFAULT_VIEWPORT_WIDTH_PX,
                content_height: 480,
                captured_height: 480,
                readiness: PreviewReadiness::default(),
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
            template: PreviewViewportRenderOutput {
                label: "desktop".to_owned(),
                viewport_width: DEFAULT_VIEWPORT_WIDTH_PX,
                appearance: PreviewAppearance::Light,
                png: minimal_png(),
                content_width: 980,
                content_height: 5_100,
                captured_height: MAX_CAPTURE_HEIGHT_PX,
                readiness: PreviewReadiness::default(),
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
        let viewports = request
            .viewports
            .iter()
            .map(|spec| {
                let mut out = self.template.clone();
                out.label = spec.label.clone();
                out.viewport_width = spec.width;
                out.appearance = spec.appearance;
                out
            })
            .collect();
        Ok(PreviewRenderOutput { viewports })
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
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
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

    // Real runner with no installed browser in Manual mode explains failure,
    // points to explicit setup without downloading, and suggests Mermaid/Markdown.
    mutate_setting(
        &descriptor,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(shaman::protocol::PreviewBrowserMode::Manual),
        },
    )
    .await;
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
            let viewports = request
                .viewports
                .iter()
                .map(|spec| PreviewViewportRenderOutput {
                    label: spec.label.clone(),
                    viewport_width: spec.width,
                    appearance: spec.appearance,
                    png: minimal_png(),
                    content_width: spec.width,
                    content_height: 200,
                    captured_height: 200,
                    readiness: PreviewReadiness::default(),
                    console: vec![],
                    console_truncated: false,
                    exceptions: vec![],
                    exceptions_truncated: false,
                    blocked_resources: vec![],
                    blocked_resources_truncated: false,
                    missing_resources: vec![],
                    missing_resources_truncated: false,
                })
                .collect();
            Ok(PreviewRenderOutput { viewports })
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
                ..VisualPreviewConfig::default()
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
                ..VisualPreviewConfig::default()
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
                ..VisualPreviewConfig::default()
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
            let viewports = request
                .viewports
                .iter()
                .map(|spec| PreviewViewportRenderOutput {
                    label: spec.label.clone(),
                    viewport_width: spec.width,
                    appearance: spec.appearance,
                    png: minimal_png(),
                    content_width: spec.width,
                    content_height: 240,
                    captured_height: 240,
                    readiness: PreviewReadiness::default(),
                    console: vec![],
                    console_truncated: false,
                    exceptions: vec![],
                    exceptions_truncated: false,
                    blocked_resources: vec![],
                    blocked_resources_truncated: false,
                    missing_resources: vec![],
                    missing_resources_truncated: false,
                })
                .collect();
            Ok(PreviewRenderOutput { viewports })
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

// ============================================================================
// #1220: Preview browser installation policy, low-data/metered network policy,
// shared concurrent downloads, live progress on preview rows, MCP keepalives,
// and failure recovery.
// ============================================================================

/// Switchable [`NetworkPolicyProbe`] for reproducing live low-data, metered,
/// and unrestricted network transitions without touching host networking.
#[derive(Clone)]
struct ControlledNetworkPolicyProbe {
    policy: Arc<std::sync::Mutex<shaman::preview_browser::NetworkPolicy>>,
}

impl ControlledNetworkPolicyProbe {
    fn new(initial: shaman::preview_browser::NetworkPolicy) -> Self {
        Self {
            policy: Arc::new(std::sync::Mutex::new(initial)),
        }
    }

    fn set(&self, next: shaman::preview_browser::NetworkPolicy) {
        *self.policy.lock().expect("policy lock") = next;
    }
}

#[async_trait]
impl shaman::preview_browser::NetworkPolicyProbe for ControlledNetworkPolicyProbe {
    async fn check(&self) -> shaman::preview_browser::NetworkPolicy {
        self.policy.lock().expect("policy lock").clone()
    }
}

fn build_controlled_browser_zip() -> (shaman::preview_browser::BrowserPlatform, String, Vec<u8>) {
    use std::io::Write as _;
    let host = shaman::preview_browser::HostSpec::current();
    let platform = host
        .resolve_platform()
        .expect("tests run on a supported platform");
    let exe_rel = platform.default_executable_relative_path().to_owned();
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .unix_permissions(0o755);
        writer.start_file(&exe_rel, options).unwrap();
        writer
            .write_all(b"controlled-chrome-headless-shell-binary-for-1220")
            .unwrap();
        writer
            .start_file("chrome-headless-shell/icudtl.dat", options)
            .unwrap();
        writer.write_all(&vec![b'A'; 4096]).unwrap();
        writer.finish().unwrap();
    }
    (platform, exe_rel, cursor.into_inner())
}

fn controlled_browser_manager(
    data_dir: &std::path::Path,
    platform: shaman::preview_browser::BrowserPlatform,
    exe_rel: String,
    url: String,
    archive_bytes: &[u8],
) -> shaman::preview_browser::PreviewBrowserManager {
    let manifest =
        shaman::preview_browser::BrowserManifest::single(shaman::preview_browser::PinnedArchive {
            version: "999.0.0.1220".to_owned(),
            platform,
            url,
            length: archive_bytes.len() as u64,
            sha256: shaman::preview_browser::sha256_bytes(archive_bytes),
            executable_relative_path: exe_rel,
        });
    shaman::preview_browser::PreviewBrowserManager::new(data_dir)
        .with_manifest(manifest)
        .with_http(shaman::preview_browser::PreviewBrowserHttp::for_loopback_fixtures())
}

fn gated_two_chunk_stream(
    part1: Vec<u8>,
    part2: Vec<u8>,
    first_sent: Arc<Notify>,
    release: Arc<Notify>,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static {
    futures_util::stream::unfold(
        (Some(part1), Some(part2), first_sent, release),
        |(first, second, first_sent, release)| async move {
            if let Some(chunk) = first {
                first_sent.notify_waiters();
                return Some((
                    Ok(axum::body::Bytes::from(chunk)),
                    (None, second, first_sent, release),
                ));
            }
            if let Some(chunk) = second {
                release.notified().await;
                return Some((
                    Ok(axum::body::Bytes::from(chunk)),
                    (None, None, first_sent, release),
                ));
            }
            None
        },
    )
}

async fn serve_archive_router(app: axum::Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback archive server");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

fn timings_with_browser_policy(
    runner: Arc<dyn VisualPreviewRunner>,
    browser: shaman::preview_browser::PreviewBrowserManager,
    network_policy: Arc<dyn shaman::preview_browser::NetworkPolicyProbe>,
    clock: ServerClock,
) -> ServerTimings {
    let mut timings = timings_with_runner(runner, clock, VisualPreviewConfig::default());
    timings.preview_browser = Some(shaman::server::SharedPreviewBrowserManager(browser));
    timings.preview_network_policy = Some(shaman::server::SharedNetworkPolicyProbe(network_policy));
    timings.visual_preview_progress_interval = Duration::from_millis(20);
    timings
}

#[tokio::test]
async fn preview_browser_policy_live_transitions_manual_disabled_and_mermaid_preservation() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let browser_dir = tempfile::tempdir().expect("browser dir");
    let (platform, exe_rel, archive_bytes) = build_controlled_browser_zip();
    let requests = Arc::new(AtomicUsize::new(0));
    let archive_for_server = archive_bytes.clone();
    let app = axum::Router::new().route(
        "/browser.zip",
        axum::routing::get({
            let requests = Arc::clone(&requests);
            move || {
                let requests = Arc::clone(&requests);
                let bytes = archive_for_server.clone();
                async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    axum::body::Body::from(bytes)
                }
            }
        }),
    );
    let (addr, server_task) = serve_archive_router(app).await;

    let manager = controlled_browser_manager(
        browser_dir.path(),
        platform,
        exe_rel,
        format!("http://{addr}/browser.zip"),
        &archive_bytes,
    );
    let probe = Arc::new(ControlledNetworkPolicyProbe::new(
        shaman::preview_browser::NetworkPolicy::Unrestricted,
    ));
    let (runner, _) = ScriptedPreviewRunner::clean();
    let (clock, _hand) = ServerClock::manual();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-policy-live",
        None,
        timings_with_browser_policy(runner, manager.clone(), probe, clock),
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
    let (_sidekick_id, mut sidekick, _sidekick_prov) =
        start_sidekick(&descriptor, &mut hosted.claude).await;

    // Emit an agent message containing a Mermaid diagram so we can verify
    // Mermaid content stays intact across every previewBrowser policy mode.
    provider
        .emit_and_wait_until_observed(ProviderEvent::AgentMessageStarted)
        .await;
    provider
        .emit_and_wait_until_observed(ProviderEvent::AgentMessageDelta {
            content: "```mermaid\ngraph TD\n  A-->B\n```".to_owned(),
        })
        .await;

    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    // Default mode is Automatic -> preview_visual and publish_visual are offered at discovery.
    let initial_tools = client.listed_tools().await;
    assert!(
        initial_tools.contains(&PREVIEW_VISUAL_TOOL.to_owned())
            && initial_tools.contains(&PUBLISH_VISUAL_TOOL.to_owned()),
        "default Automatic mode offers preview_visual and publish_visual: {initial_tools:?}"
    );

    // 1. Live switch to Manual when browser is not installed:
    //    preview_visual and publish_visual stay discoverable, make 0 download
    //    attempts, and point directly to explicit CLI setup + Mermaid/Markdown fallback.
    mutate_setting(
        &descriptor,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(shaman::protocol::PreviewBrowserMode::Manual),
        },
    )
    .await;
    let manual_tools = client.listed_tools().await;
    assert!(
        manual_tools.contains(&PREVIEW_VISUAL_TOOL.to_owned())
            && manual_tools.contains(&PUBLISH_VISUAL_TOOL.to_owned()),
        "Manual mode still offers preview_visual and publish_visual: {manual_tools:?}"
    );
    let manual_refusal = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>manual</p>" }))
        .await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "Manual mode must never trigger automatic download"
    );
    assert!(
        manual_refusal.contains("shaman server preview-browser install")
            && manual_refusal.contains("Mermaid"),
        "Manual refusal should point to explicit setup and Mermaid fallback: {manual_refusal}"
    );

    // 2. Live switch to Disabled:
    //    withholds HTML authoring (`preview_visual` and `publish_visual`) at
    //    discovery AND invocation for both ordinary agents and Sidekicks, while
    //    leaving Mermaid intact.
    mutate_setting(
        &descriptor,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(shaman::protocol::PreviewBrowserMode::Disabled),
        },
    )
    .await;
    let disabled_agent_tools = client.listed_tools().await;
    assert!(
        !disabled_agent_tools.contains(&PREVIEW_VISUAL_TOOL.to_owned())
            && !disabled_agent_tools.contains(&PUBLISH_VISUAL_TOOL.to_owned()),
        "Disabled mode withholds preview_visual and publish_visual from ordinary agent discovery: {disabled_agent_tools:?}"
    );
    let disabled_sidekick_tools = sidekick.listed_tools().await;
    assert!(
        !disabled_sidekick_tools.contains(&PREVIEW_VISUAL_TOOL.to_owned())
            && !disabled_sidekick_tools.contains(&PUBLISH_VISUAL_TOOL.to_owned()),
        "Disabled mode withholds preview_visual and publish_visual from Sidekick discovery: {disabled_sidekick_tools:?}"
    );
    let disabled_refusal = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>disabled</p>" }))
        .await;
    assert!(
        disabled_refusal.contains("visuals.previewBrowser")
            && disabled_refusal.contains("disabled")
            && disabled_refusal.contains("Mermaid"),
        "Disabled invocation refusal should explain setting and fallback: {disabled_refusal}"
    );
    let disabled_publish_refusal = client
        .refusal(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": "pv_00000000000000000000000000000001",
                "title": "Latency chart",
                "description": "Bar chart comparing build latency before and after caching."
            }),
        )
        .await;
    assert!(
        disabled_publish_refusal.contains("visuals.previewBrowser")
            && disabled_publish_refusal.contains("disabled")
            && disabled_publish_refusal.contains("Mermaid"),
        "Disabled publish_visual refusal should explain setting and fallback: {disabled_publish_refusal}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    // Existing Mermaid message remains readable in Disabled mode.
    let snap = read_until(
        &descriptor,
        session_id,
        "Mermaid message stays readable while HTML authoring is disabled",
        |s| s.messages.iter().any(|m| m.content.contains("```mermaid")),
    )
    .await;
    assert!(
        snap.messages
            .iter()
            .any(|m| m.content.contains("graph TD\n  A-->B"))
    );

    // 3. Explicit setup (`PreviewBrowserManager::install`, same path as CLI):
    //    Disabled STILL refuses even with a verified browser on disk;
    //    switching live to Manual immediately succeeds with 0 new downloads!
    manager
        .install(
            shaman::preview_browser::InstallOptions { force: false },
            |_| {},
        )
        .await
        .expect("explicit browser installation succeeds");
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    let still_disabled = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>still off</p>" }))
        .await;
    assert!(still_disabled.contains("disabled"), "{still_disabled}");

    mutate_setting(
        &descriptor,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(shaman::protocol::PreviewBrowserMode::Manual),
        },
    )
    .await;
    assert!(
        client
            .listed_tools()
            .await
            .contains(&PREVIEW_VISUAL_TOOL.to_owned())
    );
    let ok = client
        .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>manual ok</p>" }))
        .await;
    assert_png_image_block(&ok);
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "Manual mode reuses explicitly installed browser without downloading again"
    );

    // 4. Publish that verified preview, then switch live back to Disabled:
    //    new authoring (`preview_visual` and `publish_visual`) is withheld again,
    //    while reading the already-published visual stays fully usable.
    let published = client
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": preview_id_of(&ok).as_str(),
                "title": "Manual check visual",
                "description": "Simple card confirming an explicitly installed preview browser works."
            }),
        )
        .await;
    let published_id = published["structuredContent"]["visual_id"]
        .as_str()
        .expect("publish_visual returns visual_id")
        .to_owned();

    mutate_setting(
        &descriptor,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(shaman::protocol::PreviewBrowserMode::Disabled),
        },
    )
    .await;
    assert!(
        !client
            .listed_tools()
            .await
            .contains(&PUBLISH_VISUAL_TOOL.to_owned()),
        "Disabled mode withholds publish_visual again after publishing"
    );
    let http = crate::support::loopback_client();
    let summary_resp = http
        .get(format!(
            "{}/v1/sessions/{session_id}/visuals/{published_id}",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch published visual summary while Disabled");
    assert_eq!(summary_resp.status(), StatusCode::OK);
    let summary: PublishedVisualSummary = summary_resp.json().await.expect("decode visual summary");
    assert_eq!(summary.title, "Manual check visual");

    let still_resp = http
        .get(format!(
            "{}/v1/sessions/{session_id}/visuals/{published_id}/still",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch published still while Disabled");
    assert_eq!(still_resp.status(), StatusCode::OK);
    let still_bytes = still_resp.bytes().await.expect("read still bytes");
    assert!(still_bytes.starts_with(&PNG_SIGNATURE));

    let doc_resp = http
        .get(format!(
            "{}/v1/sessions/{session_id}/visuals/{published_id}/document",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch published document while Disabled");
    assert_eq!(doc_resp.status(), StatusCode::OK);
    let doc_text = doc_resp.text().await.expect("read document text");
    assert!(doc_text.contains("<p>manual ok</p>"), "{doc_text}");

    hosted.server.shutdown().await.expect("shut down server");
    server_task.abort();
}

#[tokio::test]
async fn automatic_mode_respects_low_data_and_metered_connections_and_reuses_installed_browser_offline()
 {
    let state_dir = tempfile::tempdir().expect("state dir");
    let browser_dir = tempfile::tempdir().expect("browser dir");
    let (platform, exe_rel, archive_bytes) = build_controlled_browser_zip();
    let requests = Arc::new(AtomicUsize::new(0));
    let archive_for_server = archive_bytes.clone();
    let app = axum::Router::new().route(
        "/browser.zip",
        axum::routing::get({
            let requests = Arc::clone(&requests);
            move || {
                let requests = Arc::clone(&requests);
                let bytes = archive_for_server.clone();
                async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    axum::body::Body::from(bytes)
                }
            }
        }),
    );
    let (addr, server_task) = serve_archive_router(app).await;

    let manager = controlled_browser_manager(
        browser_dir.path(),
        platform,
        exe_rel,
        format!("http://{addr}/browser.zip"),
        &archive_bytes,
    );
    let probe = Arc::new(ControlledNetworkPolicyProbe::new(
        shaman::preview_browser::NetworkPolicy::Constrained {
            kind: shaman::preview_browser::NetworkConstraintKind::LowData,
            reason: "Low Data Mode is enabled".to_owned(),
        },
    ));
    let (runner, _) = ScriptedPreviewRunner::clean();
    let (clock, _hand) = ServerClock::manual();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-low-data",
        None,
        timings_with_browser_policy(
            runner,
            manager,
            Arc::clone(&probe) as Arc<dyn shaman::preview_browser::NetworkPolicyProbe>,
            clock,
        ),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (_session_id, handoff, _provider) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    // 1. Low-data connection defers automatic download (0 HTTP requests).
    let low_data_err = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>low data</p>" }))
        .await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert!(
        low_data_err.contains("low-data")
            && low_data_err.contains("shaman server preview-browser install")
            && low_data_err.contains("Mermaid"),
        "{low_data_err}"
    );

    // 2. Metered connection also defers automatic download (0 HTTP requests).
    probe.set(shaman::preview_browser::NetworkPolicy::Constrained {
        kind: shaman::preview_browser::NetworkConstraintKind::Metered,
        reason: "Windows reports a metered connection".to_owned(),
    });
    let metered_err = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>metered</p>" }))
        .await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert!(
        metered_err.contains("metered")
            && metered_err.contains("shaman server preview-browser install"),
        "{metered_err}"
    );

    // 3. Unrestricted connection downloads automatically once and succeeds.
    probe.set(shaman::preview_browser::NetworkPolicy::Unrestricted);
    let ok = client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<p>unrestricted</p>" }),
        )
        .await;
    assert_png_image_block(&ok);
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    // 4. Once installed, even returning to low-data AND taking the download
    //    host offline reuses the verified installation immediately.
    probe.set(shaman::preview_browser::NetworkPolicy::Constrained {
        kind: shaman::preview_browser::NetworkConstraintKind::LowData,
        reason: "Low Data Mode is enabled again".to_owned(),
    });
    server_task.abort();

    let offline_ok = client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<p>offline reuse</p>" }),
        )
        .await;
    assert_png_image_block(&offline_ok);
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn concurrent_sessions_share_one_verified_install_with_live_row_progress_and_mcp_keepalives()
{
    let state_dir = tempfile::tempdir().expect("state dir");
    let browser_dir = tempfile::tempdir().expect("browser dir");
    let (platform, exe_rel, archive_bytes) = build_controlled_browser_zip();
    let len = archive_bytes.len();
    let split = len / 2;
    let part1 = archive_bytes[..split].to_vec();
    let part2 = archive_bytes[split..].to_vec();

    let requests = Arc::new(AtomicUsize::new(0));
    let first_sent = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let app = axum::Router::new().route(
        "/browser.zip",
        axum::routing::get({
            let requests = Arc::clone(&requests);
            let first_sent = Arc::clone(&first_sent);
            let release = Arc::clone(&release);
            move || {
                let requests = Arc::clone(&requests);
                let first_sent = Arc::clone(&first_sent);
                let release = Arc::clone(&release);
                let part1 = part1.clone();
                let part2 = part2.clone();
                async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    let stream = gated_two_chunk_stream(part1, part2, first_sent, release);
                    (
                        axum::http::StatusCode::OK,
                        [(axum::http::header::CONTENT_LENGTH, len.to_string())],
                        axum::body::Body::from_stream(stream),
                    )
                }
            }
        }),
    );
    let (addr, server_task) = serve_archive_router(app).await;

    let manager = controlled_browser_manager(
        browser_dir.path(),
        platform,
        exe_rel,
        format!("http://{addr}/browser.zip"),
        &archive_bytes,
    );
    let probe = Arc::new(ControlledNetworkPolicyProbe::new(
        shaman::preview_browser::NetworkPolicy::Unrestricted,
    ));
    let (runner, _) = ScriptedPreviewRunner::clean();
    let (clock, _hand) = ServerClock::manual();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-concurrent-progress",
        None,
        timings_with_browser_policy(runner, manager, probe, clock),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (session_a, handoff_a, prov_a) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let (session_b, handoff_b, prov_b) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;

    // Emit active preview_visual ToolCall rows in BOTH sessions, as a real
    // provider does when invoking the Broker tool.
    let tool_a = ProviderActivityId::new("preview-a");
    let tool_b = ProviderActivityId::new("preview-b");
    prov_a
        .emit_and_wait_until_observed(ProviderEvent::ToolCallStarted {
            activity_id: tool_a.clone(),
            name: PREVIEW_VISUAL_TOOL.to_owned(),
            server: Some("shaman".to_owned()),
            input: Some(ToolCallInput::of(
                Some("shaman"),
                PREVIEW_VISUAL_TOOL,
                &json!({ "html": "<p>session A</p>" }),
            )),
            read: None,
        })
        .await;
    prov_b
        .emit_and_wait_until_observed(ProviderEvent::ToolCallStarted {
            activity_id: tool_b.clone(),
            name: PREVIEW_VISUAL_TOOL.to_owned(),
            server: Some("shaman".to_owned()),
            input: Some(ToolCallInput::of(
                Some("shaman"),
                PREVIEW_VISUAL_TOOL,
                &json!({ "html": "<p>session B</p>" }),
            )),
            read: None,
        })
        .await;

    let mut client_a = McpClient::handed(&handoff_a);
    let mut client_b = McpClient::handed(&handoff_b);
    client_a.initialize().await;
    client_b.initialize().await;

    let (seen_a_tx, mut seen_a_rx) = tokio::sync::mpsc::unbounded_channel();
    let (seen_b_tx, mut seen_b_rx) = tokio::sync::mpsc::unbounded_channel();

    let call_a = tokio::spawn(async move {
        client_a
            .observe_tool(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<p>session A</p>" }),
                Some("preview-tok-a"),
                Some(&seen_a_tx),
            )
            .await
    });

    // Wait for first chunk to be sent, then start concurrent Session B so it
    // joins the in-flight download.
    first_sent.notified().await;

    let call_b = tokio::spawn(async move {
        client_b
            .observe_tool(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<p>session B</p>" }),
                Some("preview-tok-b"),
                Some(&seen_b_tx),
            )
            .await
    });

    // Both Session A and Session B preview rows must show live download progress!
    for (label, sid) in [("session A", session_a), ("session B", session_b)] {
        let snap = read_until(
            &descriptor,
            sid,
            &format!("{label} preview row displays actual download progress"),
            |s| {
                s.activities.iter().any(|a| {
                    a.is_visual_preview()
                        && matches!(
                            a,
                            Activity::ToolCall {
                                progress: Some(text),
                                ..
                            } if text.contains("downloading preview browser")
                        )
                })
            },
        )
        .await;
        let row = snap
            .activities
            .iter()
            .find(|a| a.is_visual_preview())
            .expect("preview activity present");
        let summary = MemberSummary::of(row, &workspace).line();
        assert!(
            summary.starts_with("Preview visual · downloading preview browser"),
            "{label} summary should show live download progress: {summary}"
        );
    }

    // Wait for at least three MCP progress notifications on BOTH streams while
    // paused (preparing + download progress + keepalive heartbeat without polling).
    for (label, rx) in [("A", &mut seen_a_rx), ("B", &mut seen_b_rx)] {
        for index in 0..3 {
            let note = timeout(PROGRESS_DEADLINE, rx.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("timed out waiting for MCP progress #{index} on {label}")
                })
                .expect("progress channel open");
            assert!(
                note["message"].as_str().is_some_and(|m| {
                    m.contains("preparing preview browser")
                        || m.contains("downloading preview browser")
                }),
                "unexpected progress message on {label}: {note}"
            );
        }
    }

    // Release chunk 2 and verify BOTH concurrent callers complete using ONE download!
    release.notify_waiters();
    let obs_a = call_a.await.expect("call A joins");
    let obs_b = call_b.await.expect("call B joins");

    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "concurrent sessions must share exactly one verified browser download"
    );
    assert_png_image_block(&obs_a.result);
    assert_png_image_block(&obs_b.result);

    for (label, obs) in [("A", &obs_a), ("B", &obs_b)] {
        let messages: Vec<&str> = obs
            .progress
            .iter()
            .filter_map(|p| p["message"].as_str())
            .collect();
        assert!(
            messages
                .iter()
                .any(|m| m.contains("preparing preview browser")),
            "{label} MCP progress must include Preparing: {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("downloading preview browser")),
            "{label} MCP progress must include Downloading: {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("verifying preview browser")),
            "{label} MCP progress must include Verifying: {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("extracting preview browser")),
            "{label} MCP progress must include Extracting: {messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("preview browser ready")),
            "{label} MCP progress must include terminal Ready milestone: {messages:?}"
        );
        // Progress numbers must be strictly monotonically increasing for MCP.
        let nums: Vec<f64> = obs
            .progress
            .iter()
            .filter_map(|p| p["progress"].as_f64())
            .collect();
        assert!(
            nums.windows(2).all(|w| w[1] > w[0]),
            "{label} MCP progress values must strictly increase: {nums:?}"
        );
    }

    // Completing Session A's ToolCall clears progress and shows normal diagnostics.
    let diag_json = serde_json::to_string(&obs_a.result["structuredContent"]).unwrap();
    prov_a
        .emit_and_wait_until_observed(ProviderEvent::ToolCallOutputDelta {
            activity_id: tool_a.clone(),
            content: diag_json,
        })
        .await;
    prov_a
        .emit_and_wait_until_observed(ProviderEvent::ToolCallCompleted {
            activity_id: tool_a,
            status: ProviderToolCallStatus::Completed,
            omitted_parts: 0,
            pictures: ToolCallPictures::new(),
        })
        .await;

    let settled = read_until(
        &descriptor,
        session_a,
        "settled preview row clears ephemeral progress and renders dimensions",
        |s| {
            s.activities.iter().any(|a| {
                matches!(
                    a,
                    Activity::ToolCall {
                        status: ActivityStatus::Completed,
                        progress: None,
                        ..
                    } if a.is_visual_preview()
                )
            })
        },
    )
    .await;
    let settled_row = settled
        .activities
        .iter()
        .find(|a| a.is_visual_preview())
        .expect("settled preview row");
    assert_eq!(
        MemberSummary::of(settled_row, &workspace).line(),
        "Preview visual · 760×480 px"
    );

    hosted.server.shutdown().await.expect("shut down server");
    server_task.abort();
}

#[tokio::test]
async fn failed_downloads_offline_http_error_checksum_mismatch_and_live_cancellation_recover_cleanly()
 {
    let (platform, exe_rel, archive_bytes) = build_controlled_browser_zip();

    // Part 1: Offline host (unreachable closed loopback port) gives actionable
    // offline error without hanging.
    {
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let state_dir = tempfile::tempdir().expect("state dir offline");
        let browser_dir = tempfile::tempdir().expect("browser dir offline");
        let manager = controlled_browser_manager(
            browser_dir.path(),
            platform,
            exe_rel.clone(),
            format!("http://{closed_addr}/browser.zip"),
            &archive_bytes,
        );
        let probe = Arc::new(ControlledNetworkPolicyProbe::new(
            shaman::preview_browser::NetworkPolicy::Unrestricted,
        ));
        let (runner, _) = ScriptedPreviewRunner::clean();
        let (clock, _hand) = ServerClock::manual();
        let mut hosted = host_providers_with_timings(
            state_dir.path(),
            "broker-preview-offline",
            None,
            timings_with_browser_policy(runner, manager, probe, clock),
        )
        .await;
        let descriptor = hosted.server.descriptor().clone();
        let workspace = hosted.workspace.path().to_owned();
        let (_sid, handoff, _prov) = start_session(
            &descriptor,
            &mut hosted.claude,
            &workspace,
            default_selection(&claude_models()),
        )
        .await;
        let mut client = McpClient::handed(&handoff);
        client.initialize().await;

        let err = client
            .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>offline</p>" }))
            .await;
        assert!(
            err.contains("offline")
                && err.contains("shaman server preview-browser install")
                && err.contains("Mermaid"),
            "offline error should be actionable: {err}"
        );
        hosted.server.shutdown().await.expect("shut down server");
    }

    // Part 2: HTTP 500 -> corrupted checksum -> healthy recovery on retry.
    {
        let attempt = Arc::new(AtomicUsize::new(0));
        let good = archive_bytes.clone();
        let mut corrupt = archive_bytes.clone();
        corrupt[0] ^= 0xFF;

        let app = axum::Router::new().route(
            "/browser.zip",
            axum::routing::get({
                let attempt = Arc::clone(&attempt);
                move || {
                    let n = attempt.fetch_add(1, Ordering::SeqCst);
                    let good = good.clone();
                    let corrupt = corrupt.clone();
                    async move {
                        match n {
                            0 => (
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                axum::body::Body::from("upstream down"),
                            ),
                            1 => (axum::http::StatusCode::OK, axum::body::Body::from(corrupt)),
                            _ => (axum::http::StatusCode::OK, axum::body::Body::from(good)),
                        }
                    }
                }
            }),
        );
        let (addr, server_task) = serve_archive_router(app).await;

        let state_dir = tempfile::tempdir().expect("state dir recovery");
        let browser_dir = tempfile::tempdir().expect("browser dir recovery");
        let manager = controlled_browser_manager(
            browser_dir.path(),
            platform,
            exe_rel.clone(),
            format!("http://{addr}/browser.zip"),
            &archive_bytes,
        );
        let probe = Arc::new(ControlledNetworkPolicyProbe::new(
            shaman::preview_browser::NetworkPolicy::Unrestricted,
        ));
        let (runner, _) = ScriptedPreviewRunner::clean();
        let (clock, _hand) = ServerClock::manual();
        let mut hosted = host_providers_with_timings(
            state_dir.path(),
            "broker-preview-recovery",
            None,
            timings_with_browser_policy(runner, manager, probe, clock),
        )
        .await;
        let descriptor = hosted.server.descriptor().clone();
        let workspace = hosted.workspace.path().to_owned();
        let (_sid, handoff, _prov) = start_session(
            &descriptor,
            &mut hosted.claude,
            &workspace,
            default_selection(&claude_models()),
        )
        .await;
        let mut client = McpClient::handed(&handoff);
        client.initialize().await;

        let http_err = client
            .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>try 1</p>" }))
            .await;
        assert!(http_err.contains("HTTP 500"), "{http_err}");

        let checksum_err = client
            .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>try 2</p>" }))
            .await;
        assert!(
            checksum_err.contains("integrity") || checksum_err.contains("SHA-256"),
            "{checksum_err}"
        );

        let recovered = client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>try 3</p>" }))
            .await;
        assert_png_image_block(&recovered);

        hosted.server.shutdown().await.expect("shut down server");
        server_task.abort();
    }

    // Part 3: Live switch from Automatic to Manual mid-download aborts cleanly,
    // and switching back to Automatic recovers cleanly on the next call.
    {
        let len = archive_bytes.len();
        let split = len / 2;
        let part1 = archive_bytes[..split].to_vec();
        let part2 = archive_bytes[split..].to_vec();
        let first_sent = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let attempt = Arc::new(AtomicUsize::new(0));
        let full = archive_bytes.clone();

        let app = axum::Router::new().route(
            "/browser.zip",
            axum::routing::get({
                let attempt = Arc::clone(&attempt);
                let first_sent = Arc::clone(&first_sent);
                let release = Arc::clone(&release);
                move || {
                    let n = attempt.fetch_add(1, Ordering::SeqCst);
                    let first_sent = Arc::clone(&first_sent);
                    let release = Arc::clone(&release);
                    let part1 = part1.clone();
                    let part2 = part2.clone();
                    let full = full.clone();
                    async move {
                        if n == 0 {
                            let stream = gated_two_chunk_stream(part1, part2, first_sent, release);
                            (
                                axum::http::StatusCode::OK,
                                [(axum::http::header::CONTENT_LENGTH, len.to_string())],
                                axum::body::Body::from_stream(stream),
                            )
                        } else {
                            (
                                axum::http::StatusCode::OK,
                                [(axum::http::header::CONTENT_LENGTH, len.to_string())],
                                axum::body::Body::from(full),
                            )
                        }
                    }
                }
            }),
        );
        let (addr, server_task) = serve_archive_router(app).await;

        let state_dir = tempfile::tempdir().expect("state dir live cancel");
        let browser_dir = tempfile::tempdir().expect("browser dir live cancel");
        let manager = controlled_browser_manager(
            browser_dir.path(),
            platform,
            exe_rel,
            format!("http://{addr}/browser.zip"),
            &archive_bytes,
        );
        let probe = Arc::new(ControlledNetworkPolicyProbe::new(
            shaman::preview_browser::NetworkPolicy::Unrestricted,
        ));
        let (runner, _) = ScriptedPreviewRunner::clean();
        let (clock, _hand) = ServerClock::manual();
        let mut hosted = host_providers_with_timings(
            state_dir.path(),
            "broker-preview-live-cancel",
            None,
            timings_with_browser_policy(runner, manager, probe, clock),
        )
        .await;
        let descriptor = hosted.server.descriptor().clone();
        let workspace = hosted.workspace.path().to_owned();
        let (_sid, handoff, _prov) = start_session(
            &descriptor,
            &mut hosted.claude,
            &workspace,
            default_selection(&claude_models()),
        )
        .await;
        let mut client_1 = McpClient::handed(&handoff);
        client_1.initialize().await;

        let task = tokio::spawn(async move {
            client_1
                .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>cancel me</p>" }))
                .await
        });

        first_sent.notified().await;
        mutate_setting(
            &descriptor,
            SettingMutation::VisualsPreviewBrowser {
                value: Some(shaman::protocol::PreviewBrowserMode::Manual),
            },
        )
        .await;

        let cancelled_err = timeout(PROGRESS_DEADLINE, task)
            .await
            .expect("switching to Manual stops in-flight automatic download promptly")
            .expect("task joins");
        assert!(
            cancelled_err.contains("manual")
                && cancelled_err.contains("shaman server preview-browser install"),
            "{cancelled_err}"
        );

        // Switch back to Automatic -> next preview call recovers cleanly.
        mutate_setting(
            &descriptor,
            SettingMutation::VisualsPreviewBrowser {
                value: Some(shaman::protocol::PreviewBrowserMode::Automatic),
            },
        )
        .await;
        let mut client_2 = McpClient::handed(&handoff);
        client_2.initialize().await;
        let recovered = client_2
            .call_tool(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<p>after cancel</p>" }),
            )
            .await;
        assert_png_image_block(&recovered);

        hosted.server.shutdown().await.expect("shut down server");
        server_task.abort();
    }
}

#[tokio::test]
async fn install_timeout_emits_preparing_keepalives_before_headers_refuses_actionably_and_recovers()
{
    let state_dir = tempfile::tempdir().expect("state dir");
    let browser_dir = tempfile::tempdir().expect("browser dir");
    let (platform, exe_rel, archive_bytes) = build_controlled_browser_zip();
    let attempt = Arc::new(AtomicUsize::new(0));
    let full = archive_bytes.clone();

    // First request stalls BEFORE sending HTTP response headers; second returns
    // the valid pinned archive immediately.
    let app = axum::Router::new().route(
        "/browser.zip",
        axum::routing::get({
            let attempt = Arc::clone(&attempt);
            move || {
                let n = attempt.fetch_add(1, Ordering::SeqCst);
                let full = full.clone();
                async move {
                    if n == 0 {
                        std::future::pending::<()>().await;
                    }
                    (
                        axum::http::StatusCode::OK,
                        [(axum::http::header::CONTENT_LENGTH, full.len().to_string())],
                        axum::body::Body::from(full),
                    )
                }
            }
        }),
    );
    let (addr, server_task) = serve_archive_router(app).await;

    let manager = controlled_browser_manager(
        browser_dir.path(),
        platform,
        exe_rel,
        format!("http://{addr}/browser.zip"),
        &archive_bytes,
    );
    let probe = Arc::new(ControlledNetworkPolicyProbe::new(
        shaman::preview_browser::NetworkPolicy::Unrestricted,
    ));
    let (runner, _) = ScriptedPreviewRunner::clean();
    let (clock, _hand) = ServerClock::manual();
    let mut timings = timings_with_browser_policy(runner, manager, probe, clock);
    timings.visual_preview.install_timeout = Duration::from_millis(500);
    timings.visual_preview_progress_interval = Duration::from_millis(50);

    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-install-timeout",
        None,
        timings,
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();
    let (_sid, handoff, _prov) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;

    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    // 1. First call stalls before HTTP response headers, emits immediate
    //    `preparing preview browser` progress + keepalive heartbeats, and times
    //    out cleanly at millisecond scale.
    let (seen_tx, _seen_rx) = tokio::sync::mpsc::unbounded_channel();
    let observed = client
        .observe_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<p>stalled headers</p>" }),
            Some("tok-timeout"),
            Some(&seen_tx),
        )
        .await;
    assert_eq!(
        observed.result["isError"],
        json!(true),
        "{}",
        observed.result
    );
    let refusal = observed.result["content"][0]["text"]
        .as_str()
        .expect("refusal text");
    assert!(
        refusal.contains("timed out")
            && refusal.contains("shaman server preview-browser install")
            && refusal.contains("Mermaid")
            && refusal.contains("Markdown"),
        "install timeout refusal must be actionable: {refusal}"
    );
    let preparing_notes: Vec<&str> = observed
        .progress
        .iter()
        .filter_map(|p| p["message"].as_str())
        .filter(|m| m.contains("preparing preview browser"))
        .collect();
    assert!(
        preparing_notes.len() >= 2,
        "expected initial preparing notification plus keepalive heartbeat before headers arrived: {:?}",
        observed.progress
    );

    // 2. Subsequent call recovers cleanly once the download host answers.
    let recovered = client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<p>recovered after timeout</p>" }),
        )
        .await;
    assert_png_image_block(&recovered);

    hosted.server.shutdown().await.expect("shut down server");
    server_task.abort();
}

#[tokio::test]
async fn live_policy_change_during_network_probe_aborts_install_without_downloading() {
    struct GatedNetworkProbe {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl shaman::preview_browser::NetworkPolicyProbe for GatedNetworkProbe {
        async fn check(&self) -> shaman::preview_browser::NetworkPolicy {
            self.entered.notify_waiters();
            self.release.notified().await;
            shaman::preview_browser::NetworkPolicy::Unrestricted
        }
    }

    let (platform, exe_rel, archive_bytes) = build_controlled_browser_zip();
    let requests = Arc::new(AtomicUsize::new(0));
    let full = archive_bytes.clone();
    let app = axum::Router::new().route(
        "/browser.zip",
        axum::routing::get({
            let requests = Arc::clone(&requests);
            move || {
                let requests = Arc::clone(&requests);
                let full = full.clone();
                async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    axum::body::Body::from(full)
                }
            }
        }),
    );
    let (addr, server_task) = serve_archive_router(app).await;

    let state_dir = tempfile::tempdir().expect("state dir");
    let browser_dir = tempfile::tempdir().expect("browser dir");
    let manager = controlled_browser_manager(
        browser_dir.path(),
        platform,
        exe_rel,
        format!("http://{addr}/browser.zip"),
        &archive_bytes,
    );
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let probe: Arc<dyn shaman::preview_browser::NetworkPolicyProbe> = Arc::new(GatedNetworkProbe {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let (runner, _) = ScriptedPreviewRunner::clean();
    let (clock, _hand) = ServerClock::manual();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-probe-race",
        None,
        timings_with_browser_policy(runner, manager, probe, clock),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();
    let (_sid, handoff, _prov) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;

    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    // Switch live to Manual while the async network probe is paused; once the
    // probe completes, prepare() must honour Manual and make 0 HTTP requests.
    let call = tokio::spawn(async move {
        client
            .refusal(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>probe race</p>" }))
            .await
    });
    entered.notified().await;
    mutate_setting(
        &descriptor,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(shaman::protocol::PreviewBrowserMode::Manual),
        },
    )
    .await;
    release.notify_waiters();

    let refusal = timeout(PROGRESS_DEADLINE, call)
        .await
        .expect("call finishes promptly")
        .expect("task joins");
    assert!(
        refusal.contains("manual") && refusal.contains("shaman server preview-browser install"),
        "expected Manual refusal after live policy switch during probe: {refusal}"
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "switching to Manual during network probe must prevent download"
    );

    hosted.server.shutdown().await.expect("shut down server");
    server_task.abort();
}

/// Preview runner that records every [`PreviewRequest`] (including rewritten
/// HTML and captured local image assets) for Broker integration assertions.
struct CapturingPreviewRunner {
    requests: Arc<std::sync::Mutex<Vec<PreviewRequest>>>,
}

impl CapturingPreviewRunner {
    fn new() -> (Arc<Self>, Arc<std::sync::Mutex<Vec<PreviewRequest>>>) {
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Arc::new(Self {
                requests: Arc::clone(&requests),
            }),
            requests,
        )
    }
}

#[async_trait]
impl VisualPreviewRunner for CapturingPreviewRunner {
    async fn render(
        &self,
        request: &PreviewRequest,
        _timeout: Duration,
    ) -> Result<PreviewRenderOutput, PreviewError> {
        self.requests
            .lock()
            .expect("requests lock")
            .push(request.clone());
        let viewports = request
            .viewports
            .iter()
            .map(|spec| PreviewViewportRenderOutput {
                label: spec.label.clone(),
                viewport_width: spec.width,
                appearance: spec.appearance,
                png: minimal_png(),
                content_width: spec.width,
                content_height: 480,
                captured_height: 480,
                readiness: PreviewReadiness::default(),
                console: vec![],
                console_truncated: false,
                exceptions: vec![],
                exceptions_truncated: false,
                blocked_resources: vec![],
                blocked_resources_truncated: false,
                missing_resources: vec![],
                missing_resources_truncated: false,
            })
            .collect();
        Ok(PreviewRenderOutput { viewports })
    }
}

fn fixture_jpeg() -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbImage::from_pixel(6, 4, image::Rgb([0xd0, 0x55, 0x20]));
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut out),
            image::ImageFormat::Jpeg,
        )
        .expect("encode fixture JPEG");
    out
}

fn fixture_gif() -> Vec<u8> {
    b"GIF89a\x02\x00\x02\x00\x00\x00\x00".to_vec()
}

fn fixture_webp() -> Vec<u8> {
    let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
    webp.extend_from_slice(&[3, 0, 0, 3, 0, 0]);
    webp
}

#[tokio::test]
async fn file_backed_html_preview_captures_local_images_survives_edits_and_deletion_and_publishes_assets()
 {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let (runner, recorded_requests) = CapturingPreviewRunner::new();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-file-assets",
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

    // Mutual exclusivity: neither `html` nor `file_path`, and both together, are refused.
    let neither = client.refusal(PREVIEW_VISUAL_TOOL, json!({})).await;
    assert!(
        neither.contains("exactly one")
            && neither.contains("html")
            && neither.contains("file_path"),
        "{neither}"
    );
    let both = client
        .refusal(
            PREVIEW_VISUAL_TOOL,
            json!({
                "html": "<p>inline</p>",
                "file_path": workspace.join("chart.html"),
            }),
        )
        .await;
    assert!(both.contains("not both"), "{both}");

    // Relative file_path is refused.
    let relative = client
        .refusal(
            PREVIEW_VISUAL_TOOL,
            json!({ "file_path": "charts/dashboard.html" }),
        )
        .await;
    assert!(relative.contains("absolute path"), "{relative}");

    // Write a multi-format HTML document with PNG, JPEG, GIF, and WebP images.
    let charts_dir = workspace.join("charts");
    let shared_dir = workspace.join("shared");
    std::fs::create_dir_all(&charts_dir).unwrap();
    std::fs::create_dir_all(&shared_dir).unwrap();

    let png_bytes = minimal_png();
    let jpg_bytes = fixture_jpeg();
    let gif_bytes = fixture_gif();
    let webp_bytes = fixture_webp();

    let png_path = charts_dir.join("before shot.png");
    let jpg_path = shared_dir.join("after.jpg");
    let gif_path = charts_dir.join("pulse.gif");
    let webp_path = charts_dir.join("backdrop.webp");
    std::fs::write(&png_path, &png_bytes).unwrap();
    std::fs::write(&jpg_path, &jpg_bytes).unwrap();
    std::fs::write(&gif_path, &gif_bytes).unwrap();
    std::fs::write(&webp_path, &webp_bytes).unwrap();

    let html_path = charts_dir.join("dashboard.html");
    std::fs::write(
        &html_path,
        r#"<!doctype html>
<html>
<head>
  <style>
    .hero { background-image: url("./backdrop.webp"); }
  </style>
</head>
<body>
  <div class="hero">
    <img src="before%20shot.png" alt="Before">
    <picture>
      <source srcset="pulse.gif 1x, ../shared/after.jpg 2x">
      <img src="../shared/after.jpg" alt="After">
    </picture>
    <svg width="20" height="20"><image href="pulse.gif" /></svg>
  </div>
</body>
</html>"#,
    )
    .unwrap();

    let preview = client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "file_path": html_path, "viewport_width": 840 }),
        )
        .await;
    assert_png_image_block(&preview);
    let preview_id = preview_id_of(&preview);
    assert_eq!(preview["structuredContent"]["viewport_width"], json!(840));

    // Verify runner received the 4 captured assets and zero original filenames/paths in HTML.
    {
        let requests = recorded_requests.lock().expect("requests lock");
        assert_eq!(requests.len(), 1);
        let req = &requests[0];
        assert_eq!(req.assets.len(), 4);
        for leaked in [
            "before%20shot.png",
            "before shot.png",
            "after.jpg",
            "pulse.gif",
            "backdrop.webp",
            "../shared",
        ] {
            assert!(
                !req.html.contains(leaked),
                "preview HTML must be independent of original path `{leaked}`: {}",
                req.html
            );
        }
    }

    // Mutate and delete the original HTML file and EVERY image file BEFORE publishing!
    std::fs::write(
        &html_path,
        "<html><body>MUTATED_AFTER_PREVIEW</body></html>",
    )
    .unwrap();
    std::fs::write(&png_path, b"corrupted").unwrap();
    std::fs::remove_file(&html_path).unwrap();
    std::fs::remove_file(&png_path).unwrap();
    std::fs::remove_file(&jpg_path).unwrap();
    std::fs::remove_file(&gif_path).unwrap();
    std::fs::remove_file(&webp_path).unwrap();

    let pub_raw = client
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": preview_id.as_str(),
                "title": "Screenshot comparison",
                "description": "Before and after dashboard screenshots captured from local PNG, JPEG, GIF, and WebP files.",
            }),
        )
        .await;
    assert_ne!(pub_raw["isError"], json!(true), "{pub_raw}");
    let published: PublishVisualResult =
        serde_json::from_value(pub_raw["structuredContent"].clone())
            .expect("decode PublishVisualResult");
    assert_eq!(published.assets.len(), 4);
    assert_eq!(
        recorded_requests.lock().unwrap().len(),
        1,
        "publish_visual must never re-render or reread source files"
    );

    // Real authorized HTTP reader fetches summary, document, still, and every captured asset.
    let http = crate::support::loopback_client();
    let summary: PublishedVisualSummary = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_path(session_a, &published.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch summary")
        .json()
        .await
        .expect("parse summary");
    assert_eq!(summary.assets.len(), 4);

    let doc_text = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_document_path(session_a, &published.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch document")
        .text()
        .await
        .expect("read document");
    assert!(!doc_text.contains("MUTATED_AFTER_PREVIEW"));
    assert!(!doc_text.contains("before%20shot.png"));
    assert!(!doc_text.contains("after.jpg"));

    let mut fetched_by_mime = std::collections::HashMap::new();
    for binding in &summary.assets {
        assert!(doc_text.contains(&binding.key), "{binding:?}");
        let resp = http
            .get(format!(
                "{}{}",
                descriptor.base_url,
                session_visual_asset_path(session_a, &published.visual_id, &binding.content_hash)
            ))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("fetch captured asset");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(reqwest::header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap(),
            binding.mime_type
        );
        let bytes = resp.bytes().await.expect("asset bytes").to_vec();
        fetched_by_mime.insert(binding.mime_type.clone(), bytes);

        // Foreign session B is denied access to session A's captured image asset.
        let denied = http
            .get(format!(
                "{}{}",
                descriptor.base_url,
                session_visual_asset_path(session_b, &published.visual_id, &binding.content_hash)
            ))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("foreign asset request");
        assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    }

    assert_eq!(fetched_by_mime.get("image/png"), Some(&png_bytes));
    assert_eq!(fetched_by_mime.get("image/jpeg"), Some(&jpg_bytes));
    assert_eq!(fetched_by_mime.get("image/gif"), Some(&gif_bytes));
    assert_eq!(fetched_by_mime.get("image/webp"), Some(&webp_bytes));

    let still_resp = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_still_path(session_a, &published.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch still");
    assert_eq!(still_resp.status(), StatusCode::OK);
    assert!(
        still_resp
            .bytes()
            .await
            .unwrap()
            .starts_with(&PNG_SIGNATURE)
    );

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn file_backed_preview_enforces_scope_restrictions_limits_and_unestablished_scope() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let outside = tempfile::tempdir().expect("outside dir");
    let (clock, _hand) = ServerClock::manual();
    let (runner, recorded_requests) = CapturingPreviewRunner::new();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-file-security",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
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

    let outside_html = outside.path().join("secret.html");
    let outside_png = outside.path().join("secret.png");
    std::fs::write(&outside_html, "<p>outside secret</p>").unwrap();
    std::fs::write(&outside_png, minimal_png()).unwrap();

    // 1. Out-of-scope HTML file is refused.
    let err = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "file_path": outside_html }))
        .await;
    assert!(err.contains("permitted scope"), "{err}");

    // 2. Non-HTML file inside scope is refused.
    let secret_env = workspace.join(".env");
    std::fs::write(&secret_env, "API_KEY=secret").unwrap();
    let err = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "file_path": secret_env }))
        .await;
    assert!(err.contains(".html"), "{err}");

    // 3. Missing HTML file inside scope explains missing input.
    let err = client
        .refusal(
            PREVIEW_VISUAL_TOOL,
            json!({ "file_path": workspace.join("missing.html") }),
        )
        .await;
    assert!(err.contains("Missing file"), "{err}");

    // 4. Directory passed as HTML file explains inaccessible input.
    let dir_as_html = workspace.join("folder.html");
    std::fs::create_dir_all(&dir_as_html).unwrap();
    let err = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "file_path": dir_as_html }))
        .await;
    assert!(err.contains("Inaccessible file"), "{err}");

    // 5. Missing referenced image inside scope explains missing input.
    let missing_img_html = workspace.join("missing-img.html");
    std::fs::write(&missing_img_html, r#"<img src="./nope.png">"#).unwrap();
    let err = client
        .refusal(
            PREVIEW_VISUAL_TOOL,
            json!({ "file_path": missing_img_html }),
        )
        .await;
    assert!(
        err.contains("Missing file") && err.contains("./nope.png"),
        "{err}"
    );

    // 6. Arbitrary local references & unapproved external scripts/styles are rejected.
    std::fs::write(workspace.join("notes.txt"), "plain text").unwrap();
    std::fs::write(workspace.join("disguised.png"), "<svg></svg>").unwrap();
    std::fs::write(workspace.join("local.js"), "console.log(1)").unwrap();
    std::fs::write(workspace.join("local.css"), "body{}").unwrap();
    for (label, body) in [
        (
            "external script",
            r#"<script src="https://cdn.example.com/lib.js"></script>"#,
        ),
        ("local script", r#"<script src="./local.js"></script>"#),
        (
            "external stylesheet",
            r#"<link rel="stylesheet" href="https://cdn.example.com/s.css">"#,
        ),
        (
            "local stylesheet",
            r#"<link rel="stylesheet" href="./local.css">"#,
        ),
        (
            "external @import",
            r#"<style>@import "https://cdn.example.com/s.css";</style>"#,
        ),
        (
            "local @import",
            r#"<style>@import url("./local.css");</style>"#,
        ),
        ("local text img", r#"<img src="./notes.txt">"#),
        ("svg disguised as png", r#"<img src="./disguised.png">"#),
        (
            "local iframe",
            r#"<iframe src="./missing-img.html"></iframe>"#,
        ),
    ] {
        let html_file = workspace.join("rejected.html");
        std::fs::write(&html_file, body).unwrap();
        let err = client
            .refusal(PREVIEW_VISUAL_TOOL, json!({ "file_path": html_file }))
            .await;
        assert!(
            err.contains("Blocked reference") || err.contains("Rejected local asset"),
            "{label}: unexpected refusal: {err}"
        );
    }

    // 7. Oversized HTML file (> 2 MiB) and oversized embedded image (> 10 MiB) are explained.
    let huge_html = workspace.join("huge.html");
    std::fs::write(&huge_html, "a".repeat(MAX_HTML_FILE_BYTES + 1)).unwrap();
    let err = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "file_path": huge_html }))
        .await;
    assert!(err.contains("2 MiB"), "{err}");

    let mut huge_img = fixture_gif();
    huge_img.resize(MAX_EMBEDDED_IMAGE_BYTES + 1, 0);
    std::fs::write(workspace.join("huge.gif"), &huge_img).unwrap();
    let with_huge_img = workspace.join("with-huge-img.html");
    std::fs::write(&with_huge_img, r#"<img src="./huge.gif">"#).unwrap();
    let err = client
        .refusal(PREVIEW_VISUAL_TOOL, json!({ "file_path": with_huge_img }))
        .await;
    assert!(err.contains("10 MiB"), "{err}");

    // None of the rejected calls ever touched the preview runner.
    assert_eq!(recorded_requests.lock().unwrap().len(), 0);

    // 8. When caller scope cannot be established (execution directory removed),
    //    file_path and local image references are refused requiring inline assets,
    //    while inline HTML with inline data URLs still succeeds!
    let doomed_dir = tempfile::tempdir().expect("doomed dir");
    let doomed_path = doomed_dir.path().to_owned();
    let (_doomed_session, doomed_handoff, _doomed_prov) = start_session(
        &descriptor,
        &mut hosted.claude,
        &doomed_path,
        default_selection(&claude_models()),
    )
    .await;
    let mut doomed_client = McpClient::handed(&doomed_handoff);
    doomed_client.initialize().await;

    // Remove the session's execution directory so scope can no longer be established.
    drop(doomed_dir);

    let err = doomed_client
        .refusal(
            PREVIEW_VISUAL_TOOL,
            json!({ "file_path": doomed_path.join("report.html") }),
        )
        .await;
    assert!(
        err.contains("permitted file scope") && err.contains("inline"),
        "{err}"
    );

    let err = doomed_client
        .refusal(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": r#"<img src="./shot.png"><p>needs inline</p>"# }),
        )
        .await;
    assert!(
        err.contains("permitted file scope") && err.contains("inline"),
        "{err}"
    );

    let inline_ok = doomed_client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": r#"<img src="data:image/png;base64,iVBORw0KGgo="><p>inline ok</p>"# }),
        )
        .await;
    assert_png_image_block(&inline_ok);
    assert_eq!(recorded_requests.lock().unwrap().len(), 1);

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn remote_file_backed_preview_reads_only_on_owning_server_and_never_opens_viewer_paths() {
    let remote_state = tempfile::tempdir().expect("remote state dir");
    let local_state = tempfile::tempdir().expect("local state dir");
    let remote_workspace = tempfile::tempdir().expect("remote workspace");

    let (remote_clock, _remote_hand) = ServerClock::manual();
    let (remote_runner, remote_requests) = CapturingPreviewRunner::new();
    let (remote_claude_rt, mut remote_claude) =
        ControlledProvider::with_provider(ProviderId::new("claude"), claude_models());
    let remote_config = ServerConfig::new(remote_state.path(), "broker-preview-remote-file-owner")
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
    let (local_runner, local_requests) = CapturingPreviewRunner::new();
    let mut local = host_providers_with_timings(
        local_state.path(),
        "broker-preview-local-viewer",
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
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .send()
        .await
        .expect("redeem invite");
    assert_eq!(redeem.status(), StatusCode::OK);

    // Create a viewer-only HTML file + image on the local/viewer machine.
    let local_ws = local.workspace.path().to_owned();
    let viewer_only_html = local_ws.join("viewer-only.html");
    std::fs::write(
        &viewer_only_html,
        r#"<img src="./viewer.png"><p>viewer</p>"#,
    )
    .unwrap();
    std::fs::write(local_ws.join("viewer.png"), minimal_png()).unwrap();

    // Create the owning remote server's HTML file + image in remote_workspace.
    let remote_png = minimal_png();
    let remote_png_path = remote_workspace.path().join("remote-shot.png");
    let remote_html_path = remote_workspace.path().join("remote-report.html");
    std::fs::write(&remote_png_path, &remote_png).unwrap();
    std::fs::write(
        &remote_html_path,
        r#"<!doctype html><main><img src="./remote-shot.png" alt="Remote shot"></main>"#,
    )
    .unwrap();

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

    // 1. Remote subagent previews its file on the owning Serving Server.
    let preview = remote_client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "file_path": remote_html_path }),
        )
        .await;
    assert_png_image_block(&preview);
    let preview_id = preview_id_of(&preview);

    // 2. Attempting to preview a path from the viewer's machine is strictly refused
    //    on the owning Serving Server and NEVER touches the viewer's machine.
    let viewer_path_refusal = remote_client
        .refusal(
            PREVIEW_VISUAL_TOOL,
            json!({ "file_path": viewer_only_html }),
        )
        .await;
    assert!(
        viewer_path_refusal.contains("permitted scope"),
        "{viewer_path_refusal}"
    );
    assert_eq!(local_requests.lock().unwrap().len(), 0);
    assert_eq!(remote_requests.lock().unwrap().len(), 1);
    assert_eq!(remote_requests.lock().unwrap()[0].assets.len(), 1);
    assert!(
        !remote_requests.lock().unwrap()[0]
            .html
            .contains("remote-shot.png"),
        "rewritten HTML must not contain the owning machine's original path"
    );

    // 3. Delete remote source files, then publish and verify the Serving Server serves
    //    the captured document and image bytes independently of the deleted files.
    std::fs::remove_file(&remote_html_path).unwrap();
    std::fs::remove_file(&remote_png_path).unwrap();

    let pub_raw = remote_client
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": preview_id.as_str(),
                "title": "Remote screenshot report",
                "description": "Report authored on the remote workstation with a captured local PNG screenshot.",
            }),
        )
        .await;
    assert_ne!(pub_raw["isError"], json!(true), "{pub_raw}");
    let published: PublishVisualResult =
        serde_json::from_value(pub_raw["structuredContent"].clone())
            .expect("decode remote PublishVisualResult");
    assert_eq!(published.assets.len(), 1);

    let http = crate::support::loopback_client();
    let doc = http
        .get(format!(
            "{}{}",
            remote_desc.base_url,
            session_visual_document_path(remote_subagent_id, &published.visual_id)
        ))
        .bearer_auth(&remote_desc.token)
        .send()
        .await
        .expect("fetch remote visual document")
        .text()
        .await
        .expect("read remote document");
    assert!(doc.contains(&published.assets[0].key));
    assert!(!doc.contains("remote-shot.png"));

    let asset_bytes = http
        .get(format!(
            "{}{}",
            remote_desc.base_url,
            session_visual_asset_path(
                remote_subagent_id,
                &published.visual_id,
                &published.assets[0].content_hash
            )
        ))
        .bearer_auth(&remote_desc.token)
        .send()
        .await
        .expect("fetch remote captured image")
        .bytes()
        .await
        .expect("read remote captured image");
    assert_eq!(asset_bytes.as_ref(), remote_png.as_slice());

    local.server.shutdown().await.expect("shut down local");
    remote_server.shutdown().await.expect("shut down remote");
}

fn colored_png(rgba: [u8; 4], side: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(side, side, image::Rgba(rgba));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode colored PNG");
    out
}

fn noisy_png(side: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut img = image::RgbaImage::new(side, side);
    let mut state = 0x1234_5678_u32;
    for p in img.pixels_mut() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        p.0 = [
            (state >> 24) as u8,
            (state >> 16) as u8,
            (state >> 8) as u8,
            0xff,
        ];
    }
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode noisy PNG");
    out
}

#[tokio::test]
async fn multi_viewport_preview_returns_one_id_labelled_screenshots_per_viewport_diagnostics_and_publishes()
 {
    struct ResponsiveStubRunner {
        seen_requests: Arc<std::sync::Mutex<Vec<PreviewRequest>>>,
    }

    #[async_trait]
    impl VisualPreviewRunner for ResponsiveStubRunner {
        async fn render(
            &self,
            request: &PreviewRequest,
            _timeout: Duration,
        ) -> Result<PreviewRenderOutput, PreviewError> {
            self.seen_requests
                .lock()
                .expect("seen requests")
                .push(request.clone());
            let viewports = request
                .viewports
                .iter()
                .map(|spec| {
                    let color = match spec.appearance {
                        PreviewAppearance::Light => [0xf0, 0xf4, 0xf8, 0xff],
                        PreviewAppearance::Dark => [0x0f, 0x17, 0x2a, 0xff],
                    };
                    let (content_width, content_height, captured_height, readiness, missing) =
                        match spec.width {
                            w if w <= 400 => (
                                540,
                                4_600,
                                MAX_CAPTURE_HEIGHT_PX,
                                PreviewReadiness {
                                    kind: PreviewReadinessKind::Deadline,
                                    elapsed_ms: 3_000,
                                    timed_out: true,
                                    chart_animation_suppressed: false,
                                },
                                vec![PreviewResourceIssue {
                                    url: "data:image/png;base64,incomplete".to_owned(),
                                    resource_type: "image".to_owned(),
                                    reason: "image did not finish loading before capture"
                                        .to_owned(),
                                }],
                            ),
                            w if w >= 1_200 => (
                                w,
                                520,
                                520,
                                PreviewReadiness {
                                    kind: PreviewReadinessKind::ContinuousAnimation,
                                    elapsed_ms: 360,
                                    timed_out: false,
                                    chart_animation_suppressed: false,
                                },
                                vec![],
                            ),
                            w => (
                                w,
                                440,
                                440,
                                PreviewReadiness {
                                    kind: PreviewReadinessKind::ExplicitReady,
                                    elapsed_ms: 95,
                                    timed_out: false,
                                    chart_animation_suppressed: true,
                                },
                                vec![],
                            ),
                        };
                    PreviewViewportRenderOutput {
                        label: spec.label.clone(),
                        viewport_width: spec.width,
                        appearance: spec.appearance,
                        png: colored_png(color, 12),
                        content_width,
                        content_height,
                        captured_height,
                        readiness,
                        console: vec![PreviewConsoleEntry {
                            level: "log".to_owned(),
                            text: format!("rendered {} ({})", spec.label, spec.appearance),
                        }],
                        console_truncated: false,
                        exceptions: vec![],
                        exceptions_truncated: false,
                        blocked_resources: vec![],
                        blocked_resources_truncated: false,
                        missing_resources: missing,
                        missing_resources_truncated: false,
                    }
                })
                .collect();
            Ok(PreviewRenderOutput { viewports })
        }
    }

    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let seen_requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let runner = Arc::new(ResponsiveStubRunner {
        seen_requests: Arc::clone(&seen_requests),
    });
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-preview-multi-viewport",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (session_id, handoff, _prov) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;

    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    // 1. Default single desktop viewport remains 760 px light.
    let default_res = client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<!doctype html><div>Default desktop</div>" }),
        )
        .await;
    assert_png_image_block(&default_res);
    assert_eq!(
        default_res["structuredContent"]["viewport_width"],
        json!(DEFAULT_VIEWPORT_WIDTH_PX)
    );
    assert_eq!(
        default_res["structuredContent"]["appearance"],
        json!("light")
    );
    assert_eq!(
        default_res["structuredContent"]["viewports"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );

    // 2. Multi-viewport call across desktop light, narrow phone dark, and wide 1600px light
    //    returns ONE preview_id with labelled PNG screenshots and per-viewport diagnostics.
    let multi = client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({
                "html": "<!doctype html><main>Responsive animated dashboard</main>",
                "viewports": [
                    { "label": "desktop-light", "width": 760, "appearance": "light" },
                    { "label": "phone-dark", "width": 320, "appearance": "dark" },
                    { "width": 1600, "appearance": "light" },
                ],
            }),
        )
        .await;
    assert_ne!(multi["isError"], json!(true), "{multi}");
    let preview_id = preview_id_of(&multi);
    let diag = &multi["structuredContent"];
    assert_eq!(diag["viewport_width"], json!(760));
    assert_eq!(diag["appearance"], json!("light"));
    assert_eq!(diag["horizontal_overflow"], json!(true));
    assert_eq!(diag["truncated"], json!(true));
    assert_ne!(diag["payload_limited"], json!(true));
    assert_eq!(diag["screenshots_included"], json!(3));

    let viewports = diag["viewports"]
        .as_array()
        .expect("structuredContent.viewports is an array");
    assert_eq!(viewports.len(), 3);

    // Viewport 0: desktop-light (clean, explicit_ready, Chart.js suppressed)
    assert_eq!(viewports[0]["label"], json!("desktop-light"));
    assert_eq!(viewports[0]["viewport_width"], json!(760));
    assert_eq!(viewports[0]["appearance"], json!("light"));
    assert_eq!(viewports[0]["horizontal_overflow"], json!(false));
    assert_eq!(viewports[0]["truncated"], json!(false));
    assert_eq!(viewports[0]["readiness"]["kind"], json!("explicit_ready"));
    assert_eq!(
        viewports[0]["readiness"]["chart_animation_suppressed"],
        json!(true)
    );
    assert_eq!(viewports[0]["screenshot_included"], json!(true));

    // Viewport 1: phone-dark (narrow overflow, 4000px cap truncation, deadline timeout, incomplete load)
    assert_eq!(viewports[1]["label"], json!("phone-dark"));
    assert_eq!(viewports[1]["viewport_width"], json!(320));
    assert_eq!(viewports[1]["appearance"], json!("dark"));
    assert_eq!(viewports[1]["content_width"], json!(540));
    assert_eq!(viewports[1]["content_height"], json!(4_600));
    assert_eq!(
        viewports[1]["captured_height"],
        json!(MAX_CAPTURE_HEIGHT_PX)
    );
    assert_eq!(viewports[1]["horizontal_overflow"], json!(true));
    assert_eq!(viewports[1]["truncated"], json!(true));
    assert_eq!(viewports[1]["readiness"]["kind"], json!("deadline"));
    assert_eq!(viewports[1]["readiness"]["timed_out"], json!(true));
    assert_eq!(
        viewports[1]["missing_resources"][0]["reason"],
        json!("image did not finish loading before capture")
    );

    // Viewport 2: auto-labelled 1600px-light (continuous animation settled cleanly)
    assert_eq!(viewports[2]["label"], json!("1600px-light"));
    assert_eq!(viewports[2]["viewport_width"], json!(1_600));
    assert_eq!(viewports[2]["appearance"], json!("light"));
    assert_eq!(
        viewports[2]["readiness"]["kind"],
        json!("continuous_animation")
    );
    assert_ne!(viewports[2]["readiness"]["timed_out"], json!(true));

    // MCP content blocks carry structured JSON first, then paired label + PNG per viewport.
    let content = multi["content"].as_array().expect("content array");
    assert_eq!(content.len(), 1 + 3 * 2, "{content:?}");
    assert!(
        content[1]["text"]
            .as_str()
            .is_some_and(|t| t.contains("Screenshot 1/3")
                && t.contains("desktop-light")
                && t.contains("light"))
    );
    assert_eq!(content[2]["type"], json!("image"));
    assert!(
        content[3]["text"]
            .as_str()
            .is_some_and(|t| t.contains("Screenshot 2/3")
                && t.contains("phone-dark")
                && t.contains("dark")
                && t.contains("horizontal overflow"))
    );
    assert_eq!(content[4]["type"], json!("image"));
    assert!(
        content[5]["text"]
            .as_str()
            .is_some_and(|t| t.contains("Screenshot 3/3")
                && t.contains("1600px-light")
                && t.contains("1600×520"))
    );
    assert_eq!(content[6]["type"], json!("image"));

    let light_png = base64::engine::general_purpose::STANDARD
        .decode(content[2]["data"].as_str().unwrap())
        .unwrap();
    let dark_png = base64::engine::general_purpose::STANDARD
        .decode(content[4]["data"].as_str().unwrap())
        .unwrap();
    assert!(light_png.starts_with(&PNG_SIGNATURE));
    assert!(dark_png.starts_with(&PNG_SIGNATURE));
    assert_ne!(light_png, dark_png, "light and dark screenshots differ");

    // 3. The single preview_id publishes cleanly using the primary (first) viewport still.
    let published_raw = client
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": preview_id.as_str(),
                "title": "Responsive dashboard",
                "description": "Interactive dashboard verified across desktop, phone, and wide viewports.",
            }),
        )
        .await;
    assert_ne!(published_raw["isError"], json!(true), "{published_raw}");
    let published: PublishVisualResult =
        serde_json::from_value(published_raw["structuredContent"].clone())
            .expect("decode PublishVisualResult");
    assert_eq!(published.measurements.viewport_width, 760);
    assert_eq!(published.measurements.captured_height, 440);
    assert!(!published.measurements.horizontal_overflow);

    let http = crate::support::loopback_client();
    let still_bytes = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_still_path(session_id, &published.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch published still")
        .bytes()
        .await
        .expect("read still bytes");
    assert_eq!(still_bytes.as_ref(), light_png.as_slice());

    // 4. Invalid viewport configurations are refused explicitly before launching a browser.
    let calls_before_invalid = seen_requests.lock().unwrap().len();
    for bad_args in [
        json!({ "html": "<p>x</p>", "viewport_width": 760, "viewports": [{ "width": 390 }] }),
        json!({ "html": "<p>x</p>", "viewports": [] }),
        json!({ "html": "<p>x</p>", "appearance": "sepia" }),
        json!({ "html": "<p>x</p>", "viewports": [{ "width": 239 }] }),
        json!({ "html": "<p>x</p>", "viewports": [{ "width": 1601 }] }),
        json!({ "html": "<p>x</p>", "viewports": [{ "width": 390, "appearance": "neon" }] }),
        json!({ "html": "<p>x</p>", "viewports": [{ "width": 390, "extra": true }] }),
        json!({
            "html": "<p>x</p>",
            "viewports": [
                { "label": "Phone", "width": 390 },
                { "label": "phone", "width": 390, "appearance": "dark" },
            ],
        }),
        json!({
            "html": "<p>x</p>",
            "viewports": (0..=MAX_PREVIEW_VIEWPORTS).map(|_| json!({ "width": 760 })).collect::<Vec<_>>(),
        }),
    ] {
        let refusal = client.refusal(PREVIEW_VISUAL_TOOL, bad_args.clone()).await;
        assert!(!refusal.is_empty(), "expected refusal for {bad_args}");
    }
    assert_eq!(
        seen_requests.lock().unwrap().len(),
        calls_before_invalid,
        "invalid viewport inputs must never reach the browser runner"
    );

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn multi_viewport_preview_enforces_provider_payload_limits_explicitly_through_broker() {
    let png = noisy_png(32);
    let b64_len = png.len().div_ceil(3) * 4;
    assert!(
        b64_len >= 3_000,
        "noisy PNG should be non-trivial ({b64_len} b64 bytes)"
    );

    struct SizedPngRunner {
        png: Vec<u8>,
    }

    #[async_trait]
    impl VisualPreviewRunner for SizedPngRunner {
        async fn render(
            &self,
            request: &PreviewRequest,
            _timeout: Duration,
        ) -> Result<PreviewRenderOutput, PreviewError> {
            let viewports = request
                .viewports
                .iter()
                .map(|spec| PreviewViewportRenderOutput {
                    label: spec.label.clone(),
                    viewport_width: spec.width,
                    appearance: spec.appearance,
                    png: self.png.clone(),
                    content_width: spec.width,
                    content_height: 360,
                    captured_height: 360,
                    readiness: PreviewReadiness::default(),
                    console: vec![],
                    console_truncated: false,
                    exceptions: vec![],
                    exceptions_truncated: false,
                    blocked_resources: vec![],
                    blocked_resources_truncated: false,
                    missing_resources: vec![],
                    missing_resources_truncated: false,
                })
                .collect();
            Ok(PreviewRenderOutput { viewports })
        }
    }

    // Part A: payload limit allows 1 screenshot + diagnostics, omitting the remaining 2 explicitly.
    let state_dir_a = tempfile::tempdir().expect("state dir A");
    let (clock_a, _hand_a) = ServerClock::manual();
    let mut hosted_a = host_providers_with_timings(
        state_dir_a.path(),
        "broker-preview-payload-partial",
        None,
        timings_with_runner(
            Arc::new(SizedPngRunner { png: png.clone() }),
            clock_a,
            VisualPreviewConfig {
                max_tool_image_bytes: b64_len + 1_024,
                max_tool_payload_bytes: b64_len + 3_000,
                ..VisualPreviewConfig::default()
            },
        ),
    )
    .await;
    let desc_a = hosted_a.server.descriptor().clone();
    let ws_a = hosted_a.workspace.path().to_owned();
    let (_sid_a, handoff_a, _prov_a) = start_session(
        &desc_a,
        &mut hosted_a.claude,
        &ws_a,
        default_selection(&claude_models()),
    )
    .await;
    let mut client_a = McpClient::handed(&handoff_a);
    client_a.initialize().await;

    let partial = client_a
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({
                "html": "<!doctype html><div>Dense chart</div>",
                "viewports": [
                    { "label": "desktop", "width": 760, "appearance": "light" },
                    { "label": "phone-light", "width": 390, "appearance": "light" },
                    { "label": "phone-dark", "width": 390, "appearance": "dark" },
                ],
            }),
        )
        .await;
    assert_ne!(partial["isError"], json!(true), "{partial}");
    let diag = &partial["structuredContent"];
    assert_eq!(diag["payload_limited"], json!(true));
    assert_eq!(diag["screenshots_included"], json!(1));
    assert_eq!(diag["screenshots_omitted"], json!(2));
    assert_eq!(diag["viewports"][0]["screenshot_included"], json!(true));
    assert_eq!(diag["viewports"][1]["screenshot_included"], json!(false));
    assert_eq!(diag["viewports"][2]["screenshot_included"], json!(false));
    assert!(
        diag["warnings"]
            .as_array()
            .is_some_and(|w| w.iter().any(|m| {
                m.as_str().is_some_and(|s| {
                    s.contains("phone-light")
                        && s.contains("phone-dark")
                        && s.contains("provider payload limit")
                })
            })),
        "expected explicit payload-limit warning: {diag}"
    );
    let content = partial["content"].as_array().expect("content blocks");
    let image_count = content
        .iter()
        .filter(|b| b["type"] == json!("image"))
        .count();
    assert_eq!(image_count, 1, "only 1 image block fits within payload cap");
    let omitted_labels: Vec<&str> = content
        .iter()
        .filter_map(|b| b["text"].as_str())
        .filter(|t| t.contains("screenshot omitted"))
        .collect();
    assert_eq!(
        omitted_labels.len(),
        2,
        "each omitted viewport must be explicitly labelled: {content:?}"
    );
    hosted_a.server.shutdown().await.expect("shut down A");

    // Part B: when even a single screenshot exceeds the per-image limit, refuse explicitly.
    let state_dir_b = tempfile::tempdir().expect("state dir B");
    let (clock_b, _hand_b) = ServerClock::manual();
    let mut hosted_b = host_providers_with_timings(
        state_dir_b.path(),
        "broker-preview-payload-refusal",
        None,
        timings_with_runner(
            Arc::new(SizedPngRunner { png }),
            clock_b,
            VisualPreviewConfig {
                max_tool_image_bytes: b64_len - 1,
                max_tool_payload_bytes: b64_len * 4,
                ..VisualPreviewConfig::default()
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
    let mut client_b = McpClient::handed(&handoff_b);
    client_b.initialize().await;

    let refusal = client_b
        .refusal(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<!doctype html><div>Too large</div>" }),
        )
        .await;
    assert!(
        refusal.contains("provider payload limit"),
        "expected actionable payload limit refusal, got: {refusal}"
    );
    hosted_b.server.shutdown().await.expect("shut down B");
}

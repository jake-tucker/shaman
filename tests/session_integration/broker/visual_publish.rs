//! Broker `publish_visual` and authorized on-demand visual reader integration
//! tests at the real Server + Broker + ControlledProvider + real HTTP Session
//! reader boundary (#1223).

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use diesel::prelude::*;
use serde_json::{Value, json};
use shaman::{
    protocol::{
        Activity, ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode,
        EXPORT_VISUAL_TOOL, ExportVisualResult, MoveDestination, MoveSessionRequest,
        PREVIEW_VISUAL_TOOL, PUBLISH_VISUAL_TOOL, PreviewId, PreviewReadiness, PublishVisualResult,
        PublishedVisualSummary, SessionErrorCode, session_visual_asset_path,
        session_visual_document_path, session_visual_export_path, session_visual_path,
        session_visual_still_path,
    },
    provider::{
        ProviderActivityId, ProviderEvent, ProviderSubagentId, ProviderSubagentStatus,
        ProviderToolCallStatus, ToolCallInput, ToolCallPictures,
    },
    server::{ServerClock, ServerConfig, ServerTimings, SharedVisualPreviewRunner},
    visual_preview::{
        BUNDLED_LICENSE_MIME_TYPE, BundledLibraryCatalog, CapturedAssetKind, CapturedVisualAsset,
        DEFAULT_VIEWPORT_WIDTH_PX, PNG_SIGNATURE, PreviewError, PreviewRenderOutput,
        PreviewRequest, PreviewViewportRenderOutput, VisualPreviewConfig, VisualPreviewRunner,
        sha256_hex,
    },
};
use shaman_client_model::transcript::{FoldStep, MemberSummary, Opening};

use super::{
    attribution::{NATIVE_THREAD, ROOT_THREAD, native_client, spawn_native},
    sidekick::start_sidekick,
    *,
};
use crate::support;

fn identity_for(selection: AgentSelection) -> AgentIdentity {
    AgentIdentity {
        agent: AgentId::new(format!("{}-agent", selection.provider)),
        selection,
    }
}

fn solid_png(rgb: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(12, 8, image::Rgba(rgb));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode test PNG");
    out
}

/// Deterministic preview runner returning distinct PNGs per call so revisions
/// can be verified byte-for-byte.
struct DistinctPreviewRunner {
    calls: Arc<AtomicUsize>,
}

impl DistinctPreviewRunner {
    fn new() -> (Arc<Self>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Arc::new(Self {
                calls: Arc::clone(&calls),
            }),
            calls,
        )
    }
}

#[async_trait]
impl VisualPreviewRunner for DistinctPreviewRunner {
    async fn render(
        &self,
        request: &PreviewRequest,
        _timeout: Duration,
    ) -> Result<PreviewRenderOutput, PreviewError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        let shade = ((idx * 37) % 200) as u8;
        let png = solid_png([0x20 + shade, 0x60, 0xd0, 0xff]);
        let viewports = request
            .viewports
            .iter()
            .map(|spec| PreviewViewportRenderOutput {
                label: spec.label.clone(),
                viewport_width: spec.width,
                appearance: spec.appearance,
                png: png.clone(),
                content_width: spec.width,
                content_height: 360 + (idx as u32) * 20,
                captured_height: 360 + (idx as u32) * 20,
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

fn preview_id_of(result: &Value) -> PreviewId {
    assert_ne!(
        result["isError"],
        json!(true),
        "expected successful preview_visual result: {result}"
    );
    let raw = result["structuredContent"]["preview_id"]
        .as_str()
        .expect("preview_visual returns preview_id");
    PreviewId::parse(raw).expect("valid PreviewId")
}

fn parse_publish_result(result: &Value) -> PublishVisualResult {
    assert_ne!(
        result["isError"],
        json!(true),
        "expected successful publish_visual result: {result}"
    );
    serde_json::from_value(result["structuredContent"].clone())
        .expect("publish_visual structuredContent deserializes as PublishVisualResult")
}

fn refusal_text(result: &Value) -> &str {
    assert_eq!(
        result["isError"],
        json!(true),
        "expected refusal error result: {result}"
    );
    result["content"][0]["text"]
        .as_str()
        .expect("refusal carries text message")
}

#[tokio::test]
async fn publish_visual_validates_metadata_commits_immutable_revisions_and_enforces_reader_auth() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let (runner, runner_calls) = DistinctPreviewRunner::new();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-publish-core",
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
    let (session_b, handoff_b, _prov_b) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;

    let mut client_a = McpClient::handed(&handoff_a);
    client_a.initialize().await;
    let mut client_b = McpClient::handed(&handoff_b);
    client_b.initialize().await;

    // Preview v1 in session A.
    let html_v1 = "<!doctype html><main><h1>Build v1</h1><p>p95 = 120ms</p></main>";
    let pv1 = preview_id_of(
        &client_a
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": html_v1 }))
            .await,
    );
    assert_eq!(runner_calls.load(Ordering::SeqCst), 1);

    // Invalid metadata is refused WITHOUT consuming the valid preview_id.
    let blank_title = client_a
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv1.as_str(),
                "title": "   ",
                "description": "Meaningful bar chart comparing build latency across commits.",
            }),
        )
        .await;
    assert!(refusal_text(&blank_title).contains("title"));

    let weak_desc = client_a
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv1.as_str(),
                "title": "Build latency",
                "description": "chart",
            }),
        )
        .await;
    assert!(refusal_text(&weak_desc).contains("meaningful `description`"));

    let dup_desc = client_a
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv1.as_str(),
                "title": "Build latency comparison",
                "description": "Build latency comparison",
            }),
        )
        .await;
    assert!(refusal_text(&dup_desc).contains("repeating `title`"));

    // Foreign session B cannot publish session A's preview_id.
    let foreign = client_b
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv1.as_str(),
                "title": "Stolen chart",
                "description": "Attempted cross-session publication of another session preview.",
            }),
        )
        .await;
    assert!(refusal_text(&foreign).contains("not found for this session"));

    // Session A publishes v1 successfully (preview was NOT lost to failed attempts above).
    let pub_v1 = parse_publish_result(
        &client_a
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv1.as_str(),
                    "title": "Build latency [v1]",
                    "description": "Bar chart comparing cold and warm build latency for release v1.",
                }),
            )
            .await,
    );
    assert!(pub_v1.visual_id.as_str().starts_with("vis_"));
    assert_eq!(
        pub_v1.markdown_reference,
        format!(
            "[Build latency \\[v1\\]](shaman-visual://{})",
            pub_v1.visual_id
        )
    );
    assert_eq!(
        pub_v1.measurements.viewport_width,
        DEFAULT_VIEWPORT_WIDTH_PX
    );
    assert_eq!(pub_v1.document_bytes, html_v1.len() as u64);
    assert!(pub_v1.still_bytes > 8);
    assert_eq!(
        runner_calls.load(Ordering::SeqCst),
        1,
        "publish_visual must persist the checked preview without re-running the preview runner"
    );

    // Re-publishing the already-consumed preview_id is refused.
    let replay_consume = client_a
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv1.as_str(),
                "title": "Duplicate",
                "description": "Trying to publish the same consumed preview identifier again.",
            }),
        )
        .await;
    assert!(refusal_text(&replay_consume).contains("not found for this session"));

    // Revision v2 gets a brand-new visual_id while v1 stays completely intact.
    let html_v2 = "<!doctype html><main><h1>Build v2</h1><p>p95 = 84ms</p></main>";
    let pv2 = preview_id_of(
        &client_a
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": html_v2 }))
            .await,
    );
    let pub_v2 = parse_publish_result(
        &client_a
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv2.as_str(),
                    "title": "Build latency v2",
                    "description": "Updated bar chart showing p95 latency dropping from 120ms to 84ms.",
                }),
            )
            .await,
    );
    assert_ne!(
        pub_v1.visual_id, pub_v2.visual_id,
        "revisions must receive a fresh visual identity"
    );
    assert_eq!(
        runner_calls.load(Ordering::SeqCst),
        2,
        "publishing revision v2 must not re-invoke the preview runner"
    );

    // Real authorized HTTP reader fetches summary, still PNG, and exact document for both v1 and v2.
    let http = support::loopback_client();
    let summary_resp = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_path(session_a, &pub_v1.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch visual summary");
    assert_eq!(summary_resp.status(), reqwest::StatusCode::OK);
    let summary: PublishedVisualSummary = summary_resp.json().await.expect("parse summary");
    assert_eq!(summary.visual_id, pub_v1.visual_id);
    assert_eq!(summary.title, "Build latency [v1]");
    assert_eq!(summary.still_mime_type, "image/png");
    assert_eq!(summary.still_width, 12);
    assert_eq!(summary.still_height, 8);

    let still_v1 = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_still_path(session_a, &pub_v1.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch v1 still");
    assert_eq!(still_v1.status(), reqwest::StatusCode::OK);
    assert_eq!(
        still_v1
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .unwrap(),
        "image/png"
    );
    let still_v1_bytes = still_v1.bytes().await.expect("v1 still bytes");
    assert!(still_v1_bytes.starts_with(&PNG_SIGNATURE));

    let doc_v1 = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_document_path(session_a, &pub_v1.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch v1 document");
    assert_eq!(doc_v1.status(), reqwest::StatusCode::OK);
    assert_eq!(
        doc_v1
            .headers()
            .get("content-security-policy")
            .expect("document route sets sandbox CSP"),
        "sandbox; default-src 'none'"
    );
    assert_eq!(
        doc_v1
            .headers()
            .get("x-content-type-options")
            .expect("document route sets nosniff"),
        "nosniff"
    );
    assert_eq!(doc_v1.text().await.expect("v1 doc text"), html_v1);

    let doc_v2 = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_document_path(session_a, &pub_v2.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch v2 document");
    assert_eq!(doc_v2.status(), reqwest::StatusCode::OK);
    assert_eq!(doc_v2.text().await.expect("v2 doc text"), html_v2);

    // Unauthenticated reader is rejected with 401.
    let unauth = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_still_path(session_a, &pub_v1.visual_id)
        ))
        .send()
        .await
        .expect("unauth request");
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Reading session A's visual through session B's route is strictly refused (404 VisualNotFound).
    for path in [
        session_visual_path(session_b, &pub_v1.visual_id),
        session_visual_still_path(session_b, &pub_v1.visual_id),
        session_visual_document_path(session_b, &pub_v1.visual_id),
    ] {
        let wrong_session = http
            .get(format!("{}{}", descriptor.base_url, path))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("wrong session request");
        assert_eq!(wrong_session.status(), reqwest::StatusCode::NOT_FOUND);
        let err: shaman::protocol::SessionError = wrong_session.json().await.expect("parse error");
        assert_eq!(err.code, SessionErrorCode::VisualNotFound);
    }

    // Real SessionCommands reader exercises `fetch_visual_still` directly,
    // including happy path and error mapping for foreign/missing sessions.
    let client_config =
        shaman_managed_client::ManagedClientConfig::new(state_dir.path(), "broker-publish-core")
            .expect("managed client config");
    let attached = shaman_managed_client::ManagedClient::attach_if_running(client_config)
        .await
        .expect("attach to running server");
    let shaman_managed_client::Attachment::Attached(client, _) = attached else {
        panic!("expected live server to attach");
    };
    let commands = client.session_commands();

    let (still_mime, fetched_still) = commands
        .fetch_visual_still(session_a, &pub_v1.visual_id)
        .await
        .expect("SessionCommands::fetch_visual_still succeeds for owning session");
    assert_eq!(still_mime, "image/png");
    assert_eq!(fetched_still.as_slice(), still_v1_bytes.as_ref());

    let foreign_err = commands
        .fetch_visual_still(session_b, &pub_v1.visual_id)
        .await
        .expect_err("SessionCommands::fetch_visual_still refuses foreign session");
    assert_eq!(
        foreign_err
            .downcast_ref::<shaman::protocol::SessionError>()
            .map(|err| err.code),
        Some(SessionErrorCode::VisualNotFound)
    );

    let missing_session_err = commands
        .fetch_visual_still(SessionId::new(), &pub_v1.visual_id)
        .await
        .expect_err("SessionCommands::fetch_visual_still refuses unknown session");
    assert_eq!(
        missing_session_err
            .downcast_ref::<shaman::protocol::SessionError>()
            .map(|err| err.code),
        Some(SessionErrorCode::SessionNotFound)
    );

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn expired_and_turn_settled_preview_ids_are_refused_by_publish_visual() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, hand) = ServerClock::manual();
    let (runner, _) = DistinctPreviewRunner::new();
    let config = VisualPreviewConfig {
        ttl: Duration::from_secs(60),
        sweep_interval: Duration::ZERO,
        ..VisualPreviewConfig::default()
    };
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-publish-expiry",
        None,
        timings_with_runner(runner, clock, config),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (_session_id, handoff, provider) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    // 1. Expired preview ID is refused.
    let pv_expired = preview_id_of(
        &client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Old draft</p>" }))
            .await,
    );
    hand.advance(Duration::from_secs(61));
    let expired_refusal = client
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv_expired.as_str(),
                "title": "Expired draft",
                "description": "Attempt to publish a preview after its lifetime elapsed.",
            }),
        )
        .await;
    assert!(refusal_text(&expired_refusal).contains("not found for this session"));

    // 2. Preview discarded at Turn settlement is refused on a subsequent attempt.
    let pv_settled = preview_id_of(
        &client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Unpublished</p>" }))
            .await,
    );
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let settled_refusal = client
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv_settled.as_str(),
                "title": "Too late",
                "description": "Attempt to publish an unpublished preview after turn settlement.",
            }),
        )
        .await;
    assert!(refusal_text(&settled_refusal).contains("not found for this session"));

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn sidekick_subagent_readonly_and_planning_sessions_can_publish_with_strict_isolation() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let (runner, _) = DistinctPreviewRunner::new();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-publish-roles",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    // 1. Sidekick can publish.
    let (sidekick_id, mut sidekick_client, _sidekick_prov) =
        start_sidekick(&descriptor, &mut hosted.claude).await;
    assert!(
        sidekick_client
            .listed_tools()
            .await
            .contains(&PUBLISH_VISUAL_TOOL.to_owned())
    );
    let sk_pv = preview_id_of(
        &sidekick_client
            .call_tool(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<p>Sidekick view</p>" }),
            )
            .await,
    );
    let sk_pub = parse_publish_result(
        &sidekick_client
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": sk_pv.as_str(),
                    "title": "Sidekick summary",
                    "description": "Summary dashboard published from the Sidekick workspace.",
                }),
            )
            .await,
    );
    assert!(sk_pub.visual_id.as_str().starts_with("vis_"));

    // 2. Claude restricted/planning-style (`DontAsk`) session can publish.
    let mut plan_req = session_request(
        &workspace,
        default_selection(&claude_models()),
        "Plan with a published visual",
    );
    plan_req.approval_posture = Some(ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::DontAsk,
    });
    let plan_id = create_session(&descriptor, &plan_req).await.session.id;
    let plan_start = timeout(PROGRESS_DEADLINE, hosted.claude.next_start())
        .await
        .expect("plan session starts");
    let plan_handoff = plan_start.broker().expect("broker").clone();
    let mut plan_prov = plan_start.succeed(identity_for(default_selection(&claude_models())));
    timeout(PROGRESS_DEADLINE, plan_prov.next_turn())
        .await
        .expect("plan turn starts")
        .succeed();
    let mut plan_client = McpClient::handed(&plan_handoff);
    plan_client.initialize().await;
    let plan_pv = preview_id_of(
        &plan_client
            .call_tool(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<p>Plan diagram</p>" }),
            )
            .await,
    );
    let plan_pub = parse_publish_result(
        &plan_client
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": plan_pv.as_str(),
                    "title": "Migration plan",
                    "description": "Phased rollout timeline generated inside a planning session.",
                }),
            )
            .await,
    );
    assert!(plan_pub.visual_id.as_str().starts_with("vis_"));

    // 3. Codex read-only session + native subagent strict bidirectional isolation.
    let mut ro_req = session_request(
        &workspace,
        default_selection(&codex_models()),
        "Read-only analysis with visuals",
    );
    ro_req.approval_posture = Some(ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    });
    let parent_id = create_session(&descriptor, &ro_req).await.session.id;
    let parent_start = timeout(PROGRESS_DEADLINE, hosted.codex.next_start())
        .await
        .expect("read-only parent starts");
    let parent_handoff = parent_start.broker().expect("broker").clone();
    let mut parent_prov = parent_start.succeed(identity_for(default_selection(&codex_models())));
    timeout(PROGRESS_DEADLINE, parent_prov.next_turn())
        .await
        .expect("read-only parent turn starts")
        .succeed();
    let native_id = spawn_native(&descriptor, parent_id, &parent_prov, NATIVE_THREAD).await;

    let mut root_client = McpClient::handed(&parent_handoff).with_call_meta(json!({
        "threadId": ROOT_THREAD,
        "sessionId": ROOT_THREAD,
    }));
    root_client.initialize().await;
    let mut sub_client = native_client(&parent_handoff, NATIVE_THREAD).await;

    let parent_pv = preview_id_of(
        &root_client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Parent RO</p>" }))
            .await,
    );
    let sub_pv = preview_id_of(
        &sub_client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Subagent RO</p>" }))
            .await,
    );

    // Neither parent nor native subagent may publish the other's preview_id.
    let parent_steals_sub = root_client
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": sub_pv.as_str(),
                "title": "Stolen subagent preview",
                "description": "Parent attempting to publish its native subagent preview.",
            }),
        )
        .await;
    assert!(refusal_text(&parent_steals_sub).contains("not found for this session"));

    let sub_steals_parent = sub_client
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": parent_pv.as_str(),
                "title": "Stolen parent preview",
                "description": "Native subagent attempting to publish its parent session preview.",
            }),
        )
        .await;
    assert!(refusal_text(&sub_steals_parent).contains("not found for this session"));

    // Uncertain attribution (unknown thread) is strictly refused.
    let mut unknown_thread = McpClient::handed(&parent_handoff).with_call_meta(json!({
        "threadId": "unknown-thread-999",
        "sessionId": ROOT_THREAD,
    }));
    unknown_thread.initialize().await;
    let uncertain = unknown_thread
        .call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": parent_pv.as_str(),
                "title": "Uncertain caller",
                "description": "Unknown thread attempting to publish under parent connection.",
            }),
        )
        .await;
    assert!(refusal_text(&uncertain).contains("could not confirm which session made this call"));

    // Each publishes its own preview cleanly inside read-only posture!
    let parent_pub = parse_publish_result(
        &root_client
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": parent_pv.as_str(),
                    "title": "Parent read-only visual",
                    "description": "Architecture breakdown published from a read-only Codex session.",
                }),
            )
            .await,
    );
    let sub_pub = parse_publish_result(
        &sub_client
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": sub_pv.as_str(),
                    "title": "Subagent read-only visual",
                    "description": "Module metrics chart published from a read-only native subagent.",
                }),
            )
            .await,
    );

    // Reader can fetch each published visual ONLY under its own owning session.
    let http = support::loopback_client();
    for (owner, foreign, visual_id) in [
        (sidekick_id, plan_id, &sk_pub.visual_id),
        (plan_id, sidekick_id, &plan_pub.visual_id),
        (parent_id, native_id, &parent_pub.visual_id),
        (native_id, parent_id, &sub_pub.visual_id),
    ] {
        let ok = http
            .get(format!(
                "{}{}",
                descriptor.base_url,
                session_visual_still_path(owner, visual_id)
            ))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("owner still fetch");
        assert_eq!(ok.status(), reqwest::StatusCode::OK);

        let denied = http
            .get(format!(
                "{}{}",
                descriptor.base_url,
                session_visual_still_path(foreign, visual_id)
            ))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("foreign still fetch");
        assert_eq!(denied.status(), reqwest::StatusCode::NOT_FOUND);
    }

    parent_prov
        .emit_and_wait_until_observed(ProviderEvent::SubagentCompleted {
            subagent_id: ProviderSubagentId::new(NATIVE_THREAD),
            status: ProviderSubagentStatus::Completed,
        })
        .await;
    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn published_visual_survives_interruption_failure_move_restart_and_deletes_with_session() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let move_dest = tempfile::tempdir().expect("move destination dir");
    let (clock, _hand) = ServerClock::manual();
    let (runner, _) = DistinctPreviewRunner::new();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-publish-lifecycle",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    // Session A: publish -> interrupt turn -> verify still survives -> move -> verify still survives.
    let (session_a, handoff_a, prov_a) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    // Session B: publish -> fail turn -> verify still survives and is unaffected when Session A is deleted.
    let (session_b, handoff_b, prov_b) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;

    let mut client_a = McpClient::handed(&handoff_a);
    client_a.initialize().await;
    let mut client_b = McpClient::handed(&handoff_b);
    client_b.initialize().await;

    let html_a = "<!doctype html><div>SECRET_HTML_A_PERSISTED_OUTSIDE_TRANSCRIPT</div>";
    let pv_a = preview_id_of(
        &client_a
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": html_a }))
            .await,
    );
    let pub_a_args = json!({
        "preview_id": pv_a.as_str(),
        "title": "Durable chart A",
        "description": "Throughput chart verifying survival across cancel, move, and restart.",
    });
    let pub_a_raw = client_a
        .call_tool(PUBLISH_VISUAL_TOOL, pub_a_args.clone())
        .await;
    let pub_a = parse_publish_result(&pub_a_raw);
    let pub_a_text = pub_a_raw["content"][0]["text"]
        .as_str()
        .expect("publish result text")
        .to_owned();

    // Record the publication Tool Call in Session A's transcript as a real Provider does.
    let call_id = ProviderActivityId::new("call-publish-a");
    prov_a
        .emit_and_wait_until_observed(ProviderEvent::ToolCallStarted {
            activity_id: call_id.clone(),
            name: PUBLISH_VISUAL_TOOL.to_owned(),
            server: Some("shaman".to_owned()),
            input: Some(ToolCallInput::of(
                Some("shaman"),
                PUBLISH_VISUAL_TOOL,
                &pub_a_args,
            )),
            read: None,
        })
        .await;
    prov_a
        .emit_and_wait_until_observed(ProviderEvent::ToolCallOutputDelta {
            activity_id: call_id.clone(),
            content: pub_a_text,
        })
        .await;
    prov_a
        .emit_and_wait_until_observed(ProviderEvent::ToolCallCompleted {
            activity_id: call_id,
            status: ProviderToolCallStatus::Completed,
            omitted_parts: 0,
            pictures: ToolCallPictures::new(),
        })
        .await;

    // Interrupt / cancel Turn on Session A.
    prov_a
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;

    // Session B publishes and then its Turn fails.
    let html_b = "<!doctype html><div>DURABLE_HTML_B</div>";
    let pv_b = preview_id_of(
        &client_b
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": html_b }))
            .await,
    );
    let pub_b = parse_publish_result(
        &client_b
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_b.as_str(),
                    "title": "Durable chart B",
                    "description": "Error breakdown chart verifying survival after turn failure.",
                }),
            )
            .await,
    );
    prov_b
        .emit_and_wait_until_observed(ProviderEvent::TurnFailed {
            message: "synthetic provider error".to_owned(),
        })
        .await;

    // Wait for both sessions to settle and verify Transcript keeps raw HTML and bytes out.
    let snap_a = read_until(&descriptor, session_a, "session A interrupted", |s| {
        s.turns
            .iter()
            .any(|t| t.status == shaman::protocol::TurnStatus::Interrupted)
    })
    .await;
    let snap_json = serde_json::to_string(&snap_a).expect("serialize snapshot");
    assert!(
        !snap_json.contains("SECRET_HTML_A_PERSISTED_OUTSIDE_TRANSCRIPT"),
        "raw HTML must never appear in SessionSnapshot or Transcript events"
    );
    let pub_activity = snap_a
        .activities
        .iter()
        .find(|a| a.is_visual_publication())
        .expect("publication activity present");
    assert_eq!(
        MemberSummary::of(pub_activity, &workspace).line(),
        "Publish visual · Durable chart A"
    );
    let Opening::Output(expanded) = Opening::of(pub_activity, FoldStep::Expanded) else {
        panic!("expected expanded publish_visual details");
    };
    assert!(expanded.output.contains("Title: Durable chart A"));
    assert!(expanded.output.contains(pub_a.visual_id.as_str()));

    let _snap_b = read_until(&descriptor, session_b, "session B failed", |s| {
        s.turns
            .iter()
            .any(|t| t.status == shaman::protocol::TurnStatus::Failed)
    })
    .await;

    // Move Session A to another directory.
    let http = support::loopback_client();
    let move_resp = http
        .post(format!(
            "{}/v1/sessions/{session_a}/move",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .json(&MoveSessionRequest {
            destination: MoveDestination::Directory {
                path: move_dest.path().to_owned(),
            },
        })
        .send()
        .await
        .expect("move session A");
    assert!(
        move_resp.status().is_success(),
        "move failed: {}",
        move_resp.status()
    );

    // Both visuals are readable after cancellation, failure, and Move.
    let before_restart_still_a = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_still_path(session_a, &pub_a.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch A still before restart")
        .bytes()
        .await
        .expect("A still bytes");
    assert!(before_restart_still_a.starts_with(&PNG_SIGNATURE));

    let before_restart_doc_b = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_document_path(session_b, &pub_b.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch B doc before restart")
        .text()
        .await
        .expect("B doc text");
    assert_eq!(before_restart_doc_b, html_b);

    // Shut down the Server completely and start a fresh Server on the exact same state dir (restart!).
    hosted.server.shutdown().await.expect("shut down server");

    let (clock2, _hand2) = ServerClock::manual();
    let (runner2, _) = DistinctPreviewRunner::new();
    let restarted = host_providers_with_timings(
        state_dir.path(),
        "broker-publish-lifecycle",
        None,
        timings_with_runner(runner2, clock2, VisualPreviewConfig::default()),
    )
    .await;
    let desc2 = restarted.server.descriptor().clone();

    // After restart, Session A's replayed snapshot has the publication activity AND both still + document reopen identically!
    let replayed_a: shaman::protocol::SessionSnapshot = http
        .get(format!("{}/v1/sessions/{session_a}", desc2.base_url))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("read replayed session A")
        .json()
        .await
        .expect("parse replayed snapshot A");
    let replayed_pub = replayed_a
        .activities
        .iter()
        .find_map(Activity::published_visual)
        .expect("replayed session retains publication activity metadata");
    assert_eq!(replayed_pub.visual_id, pub_a.visual_id);

    let after_restart_still_a = http
        .get(format!(
            "{}{}",
            desc2.base_url,
            session_visual_still_path(session_a, &pub_a.visual_id)
        ))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("fetch A still after restart")
        .bytes()
        .await
        .expect("A still bytes after restart");
    assert_eq!(after_restart_still_a, before_restart_still_a);

    let after_restart_doc_a = http
        .get(format!(
            "{}{}",
            desc2.base_url,
            session_visual_document_path(session_a, &pub_a.visual_id)
        ))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("fetch A doc after restart")
        .text()
        .await
        .expect("A doc text after restart");
    assert_eq!(after_restart_doc_a, html_a);

    // Delete Session A -> Session A's visual is deleted immediately, while Session B's visual remains intact!
    let del = http
        .delete(format!("{}/v1/sessions/{session_a}", desc2.base_url))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("delete session A");
    assert!(del.status().is_success());

    let gone = http
        .get(format!(
            "{}{}",
            desc2.base_url,
            session_visual_still_path(session_a, &pub_a.visual_id)
        ))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("fetch deleted session A visual");
    assert_eq!(gone.status(), reqwest::StatusCode::NOT_FOUND);

    let still_alive_b = http
        .get(format!(
            "{}{}",
            desc2.base_url,
            session_visual_document_path(session_b, &pub_b.visual_id)
        ))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("fetch surviving session B visual");
    assert_eq!(still_alive_b.status(), reqwest::StatusCode::OK);
    assert_eq!(still_alive_b.text().await.expect("B doc text"), html_b);

    restarted
        .server
        .shutdown()
        .await
        .expect("shut down restarted server");
}

/// Preview runner recording the exact assets and HTML passed into each preview
/// call so integration tests verify only requested bundled libraries are loaded.
struct RecordingPreviewRunner {
    calls: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<PreviewRequest>>>,
}

impl RecordingPreviewRunner {
    fn new() -> (Arc<Self>, Arc<AtomicUsize>, Arc<Mutex<Vec<PreviewRequest>>>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        (
            Arc::new(Self {
                calls: Arc::clone(&calls),
                requests: Arc::clone(&requests),
            }),
            calls,
            requests,
        )
    }
}

#[async_trait]
impl VisualPreviewRunner for RecordingPreviewRunner {
    async fn render(
        &self,
        request: &PreviewRequest,
        _timeout: Duration,
    ) -> Result<PreviewRenderOutput, PreviewError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(request.clone());
        let png = solid_png([0x14, 0x90, 0xc8 + ((idx * 13) % 40) as u8, 0xff]);
        let has_chart = request
            .assets
            .iter()
            .any(|asset| asset.key == "libs/chart.js/chart.umd.min.js");
        let viewports = request
            .viewports
            .iter()
            .map(|spec| PreviewViewportRenderOutput {
                label: spec.label.clone(),
                viewport_width: spec.width,
                appearance: spec.appearance,
                png: png.clone(),
                content_width: spec.width,
                content_height: 360,
                captured_height: 360,
                readiness: PreviewReadiness {
                    chart_animation_suppressed: has_chart,
                    ..PreviewReadiness::default()
                },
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

fn visual_asset_blob_hashes(state_dir: &std::path::Path, channel: &str) -> Vec<String> {
    #[derive(QueryableByName)]
    struct HashRow {
        #[diesel(sql_type = diesel::sql_types::Text)]
        content_hash: String,
    }
    let db_path = ServerConfig::new(state_dir, channel)
        .expect("server config")
        .data_dir()
        .join("shaman.db");
    let mut conn =
        SqliteConnection::establish(db_path.to_str().expect("UTF-8 db path")).expect("open db");
    diesel::sql_query("SELECT content_hash FROM visual_asset_blobs ORDER BY content_hash")
        .load::<HashRow>(&mut conn)
        .expect("query visual_asset_blobs")
        .into_iter()
        .map(|row| row.content_hash)
        .collect()
}

#[tokio::test]
async fn bundled_chartjs_preview_publish_upgrade_move_dedup_and_final_deletion_lifecycle() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let move_dest = tempfile::tempdir().expect("move destination");
    let channel = "broker-chartjs-lifecycle";

    // Server v1 ships Shaman's real pinned Chart.js bundle.
    let v1_catalog = BundledLibraryCatalog::bundled().clone();
    let v1_resolved = v1_catalog
        .resolve(
            "libs/chart.js/chart.umd.min.js",
            shaman::visual_preview::BundledAssetUsage::Script,
        )
        .expect("bundled Chart.js resolves");
    let v1_js_bytes = v1_resolved.assets[0].bytes.to_vec();
    let v1_js_hash = v1_resolved.assets[0].content_hash.clone();
    let v1_lic_bytes = v1_resolved.assets[1].bytes.to_vec();
    let v1_lic_hash = v1_resolved.assets[1].content_hash.clone();

    let (clock1, _hand1) = ServerClock::manual();
    let (runner1, runner1_calls, runner1_requests) = RecordingPreviewRunner::new();
    let mut timings1 = timings_with_runner(runner1, clock1, VisualPreviewConfig::default());
    timings1.visual_libraries = Some(v1_catalog);
    let mut hosted1 = host_providers_with_timings(state_dir.path(), channel, None, timings1).await;
    let desc1 = hosted1.server.descriptor().clone();
    let workspace = hosted1.workspace.path().to_owned();

    let (session_a, handoff_a, _prov_a) = start_session(
        &desc1,
        &mut hosted1.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let (session_b, handoff_b, _prov_b) = start_session(
        &desc1,
        &mut hosted1.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;

    let mut client_a = McpClient::handed(&handoff_a);
    client_a.initialize().await;
    let mut client_b = McpClient::handed(&handoff_b);
    client_b.initialize().await;

    // 1. Plain HTML without library references loads ZERO bundled libraries.
    let _plain_pv = preview_id_of(
        &client_a
            .call_tool(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<!doctype html><p>Plain text card</p>" }),
            )
            .await,
    );
    {
        let reqs = runner1_requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(
            reqs[0].assets.is_empty(),
            "unrequested bundled libraries must not be attached to previews"
        );
    }

    // 2. Unknown bundled library and external CDN are rejected before calling the runner.
    let unknown_refusal = client_a
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<!doctype html><script src=\"shaman-lib://not-bundled\"></script>" }),
        )
        .await;
    assert!(refusal_text(&unknown_refusal).contains("No network fallback"));
    let cdn_refusal = client_a
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "html": "<!doctype html><script src=\"https://cdn.jsdelivr.net/npm/chart.js\"></script>" }),
        )
        .await;
    assert!(refusal_text(&cdn_refusal).contains("external script references are not allowed"));
    assert_eq!(
        runner1_calls.load(Ordering::SeqCst),
        1,
        "rejected library requests must never launch the preview runner"
    );

    // 3. Session A previews and publishes an offline Chart.js chart using `shaman-lib://chart.js`.
    let chart_html_a = r#"<!doctype html>
<html>
<body>
  <canvas id="bench" width="480" height="240"></canvas>
  <script src="shaman-lib://chart.js"></script>
  <script>new Chart(document.getElementById('bench'), { type: 'bar', data: { labels: ['A'], datasets: [{ data: [42] }] } });</script>
</body>
</html>"#;
    let pv_a = preview_id_of(
        &client_a
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": chart_html_a }))
            .await,
    );
    {
        let reqs = runner1_requests.lock().unwrap();
        let last = reqs.last().expect("chart preview recorded");
        assert!(
            last.html
                .contains(r#"src="libs/chart.js/chart.umd.min.js""#),
            "shorthand scheme must be rewritten to canonical bundled asset key"
        );
        assert_eq!(last.assets.len(), 2);
        assert_eq!(last.assets[0].key, "libs/chart.js/chart.umd.min.js");
        assert_eq!(last.assets[0].content_hash, v1_js_hash);
        assert_eq!(
            last.assets[0].kind,
            CapturedAssetKind::BundledLibraryRuntime
        );
        assert_eq!(last.assets[1].key, "libs/chart.js/LICENSE.md");
        assert_eq!(last.assets[1].content_hash, v1_lic_hash);
        assert_eq!(
            last.assets[1].kind,
            CapturedAssetKind::BundledLibraryLicense
        );
    }

    let pub_a = parse_publish_result(
        &client_a
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_a.as_str(),
                    "title": "Latency Chart A",
                    "description": "Bar chart comparing latency metrics using pinned Chart.js v1.",
                }),
            )
            .await,
    );
    assert_eq!(pub_a.assets.len(), 2);
    assert!(
        pub_a
            .assets
            .iter()
            .any(|a| a.key == "libs/chart.js/chart.umd.min.js" && a.content_hash == v1_js_hash)
    );
    assert!(
        pub_a
            .assets
            .iter()
            .any(|a| a.key == "libs/chart.js/LICENSE.md" && a.content_hash == v1_lic_hash)
    );

    // 4. Session B ALSO publishes a Chart.js chart on Server v1, sharing the exact same content hash.
    let chart_html_b = r#"<!doctype html><script src="libs/chart.js/chart.umd.min.js"></script><canvas id="b"></canvas>"#;
    let pv_b = preview_id_of(
        &client_b
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": chart_html_b }))
            .await,
    );
    let pub_b = parse_publish_result(
        &client_b
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_b.as_str(),
                    "title": "Throughput Chart B",
                    "description": "Second session chart sharing the exact pinned Chart.js asset hash.",
                }),
            )
            .await,
    );
    assert!(
        pub_b
            .assets
            .iter()
            .any(|a| a.key == "libs/chart.js/chart.umd.min.js" && a.content_hash == v1_js_hash)
    );

    // Verify SQLite deduplicates shared Chart.js & licence blobs across Session A and Session B.
    let mut expected_v1_blobs = vec![v1_js_hash.clone(), v1_lic_hash.clone()];
    expected_v1_blobs.sort();
    assert_eq!(
        visual_asset_blob_hashes(state_dir.path(), channel),
        expected_v1_blobs,
        "two sessions publishing with the same Chart.js version must share one blob row per hash"
    );

    // 5. Move Session A to a different directory.
    let http = support::loopback_client();
    let move_resp = http
        .post(format!("{}/v1/sessions/{session_a}/move", desc1.base_url))
        .bearer_auth(&desc1.token)
        .json(&MoveSessionRequest {
            destination: MoveDestination::Directory {
                path: move_dest.path().to_owned(),
            },
        })
        .send()
        .await
        .expect("move session A");
    assert!(move_resp.status().is_success());

    // 6. Upgrade! Shut down Server v1 and start Server v2 with a NEW Chart.js v2 bundle.
    hosted1
        .server
        .shutdown()
        .await
        .expect("shut down server v1");

    let v2_js_bytes =
        b"/* Chart.js v4.99.0 upgraded */\nglobalThis.Chart = { version: '4.99.0' };\n".to_vec();
    let v2_lic_bytes = b"MIT License (Chart.js 4.99.0 upgraded)\n".to_vec();
    let v2_js_hash = sha256_hex(&v2_js_bytes);
    let v2_lic_hash = sha256_hex(&v2_lic_bytes);
    assert_ne!(v1_js_hash, v2_js_hash);
    let v2_catalog = BundledLibraryCatalog::single_script_library(
        "chart.js",
        "Chart.js",
        "4.99.0",
        "chart.umd.min.js",
        v2_js_bytes.clone(),
        v2_lic_bytes.clone(),
    )
    .expect("build upgraded v2 Chart.js catalog");

    let (clock2, _hand2) = ServerClock::manual();
    let (runner2, _, _) = RecordingPreviewRunner::new();
    let mut timings2 = timings_with_runner(runner2, clock2, VisualPreviewConfig::default());
    timings2.visual_libraries = Some(v2_catalog);
    let mut hosted2 = host_providers_with_timings(state_dir.path(), channel, None, timings2).await;
    let desc2 = hosted2.server.descriptor().clone();

    // 7. Reopen Session A's visual after Move + Upgrade: exact v1 bindings and bytes survive!
    let client_config = shaman_managed_client::ManagedClientConfig::new(state_dir.path(), channel)
        .expect("managed client config");
    let shaman_managed_client::Attachment::Attached(attached_client, _) =
        shaman_managed_client::ManagedClient::attach_if_running(client_config)
            .await
            .expect("attach to upgraded server")
    else {
        panic!("expected upgraded server to attach");
    };
    let commands = attached_client.session_commands();

    let summary_a = commands
        .fetch_visual_summary(session_a, &pub_a.visual_id)
        .await
        .expect("fetch moved session A visual summary after upgrade");
    let a_js_binding = summary_a
        .assets
        .iter()
        .find(|a| a.key == "libs/chart.js/chart.umd.min.js")
        .expect("Chart.js binding preserved");
    assert_eq!(a_js_binding.content_hash, v1_js_hash);

    let (fetched_js_mime, fetched_js_bytes) = commands
        .fetch_visual_asset(session_a, &pub_a.visual_id, &v1_js_hash)
        .await
        .expect("fetch exact v1 Chart.js asset bytes for session A");
    assert_eq!(fetched_js_mime, "application/javascript");
    assert_eq!(fetched_js_bytes, v1_js_bytes);

    let (fetched_lic_mime, fetched_lic_bytes) = commands
        .fetch_visual_asset(session_a, &pub_a.visual_id, &v1_lic_hash)
        .await
        .expect("fetch exact v1 licence notice for session A");
    assert_eq!(fetched_lic_mime, BUNDLED_LICENSE_MIME_TYPE);
    assert_eq!(fetched_lic_bytes, v1_lic_bytes);

    let (_doc_mime, fetched_doc_a) = commands
        .fetch_visual_document(session_a, &pub_a.visual_id)
        .await
        .expect("fetch published document A after upgrade");
    let fetched_doc_a_str = String::from_utf8(fetched_doc_a).expect("UTF-8 HTML");
    assert!(
        fetched_doc_a_str.contains(r#"src="libs/chart.js/chart.umd.min.js""#),
        "reopened document references exact bound asset key"
    );

    // Offline replay of Session A's visual from its persisted document + bound assets
    // reconstructs the exact v1 Chart.js bytes with zero dependency on Server v2's catalog.
    let replayed_assets: Vec<CapturedVisualAsset> = vec![CapturedVisualAsset {
        key: a_js_binding.key.clone(),
        content_hash: a_js_binding.content_hash.clone(),
        mime_type: fetched_js_mime,
        bytes: bytes::Bytes::from(fetched_js_bytes),
        kind: CapturedAssetKind::BundledLibraryRuntime,
    }];
    assert_eq!(replayed_assets[0].bytes.as_ref(), v1_js_bytes.as_slice());

    // 8. A new session on upgraded Server v2 gets Chart.js v2, leaving older visuals untouched!
    let (session_c, handoff_c, _prov_c) = start_session(
        &desc2,
        &mut hosted2.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let mut client_c = McpClient::handed(&handoff_c);
    client_c.initialize().await;
    let pv_c = preview_id_of(
        &client_c
            .call_tool(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<!doctype html><script src=\"shaman-lib://chart.js\"></script><canvas></canvas>" }),
            )
            .await,
    );
    let pub_c = parse_publish_result(
        &client_c
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_c.as_str(),
                    "title": "Upgraded Chart C",
                    "description": "New chart published after upgrading Chart.js to version 4.99.0.",
                }),
            )
            .await,
    );
    assert!(
        pub_c
            .assets
            .iter()
            .any(|a| a.key == "libs/chart.js/chart.umd.min.js" && a.content_hash == v2_js_hash),
        "new visual after upgrade must bind upgraded v2 Chart.js"
    );
    let (_, fetched_c_js) = commands
        .fetch_visual_asset(session_c, &pub_c.visual_id, &v2_js_hash)
        .await
        .expect("fetch v2 Chart.js for session C");
    assert_eq!(fetched_c_js, v2_js_bytes);

    // Authorised-only asset serving:
    // - Unauthenticated fetch -> 401
    // - Session A asking for v2's hash (unbound to vis_a) -> 404
    // - Session C asking for Session A's visual / v1 hash -> 404
    let unauth = http
        .get(format!(
            "{}{}",
            desc2.base_url,
            session_visual_asset_path(session_a, &pub_a.visual_id, &v1_js_hash)
        ))
        .send()
        .await
        .expect("unauth asset fetch");
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    for denied_path in [
        session_visual_asset_path(session_a, &pub_a.visual_id, &v2_js_hash),
        session_visual_asset_path(session_c, &pub_a.visual_id, &v1_js_hash),
        session_visual_asset_path(session_c, &pub_c.visual_id, &v1_js_hash),
    ] {
        let resp = http
            .get(format!("{}{}", desc2.base_url, denied_path))
            .bearer_auth(&desc2.token)
            .send()
            .await
            .expect("denied asset fetch");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::NOT_FOUND,
            "expected 404 for unauthorised asset path `{denied_path}`"
        );
    }

    // 9. Delete Session A (1 of 2 sessions referencing v1): Session B STILL works and v1 blob remains!
    let del_a = http
        .delete(format!("{}/v1/sessions/{session_a}", desc2.base_url))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("delete session A");
    assert!(del_a.status().is_success());

    let (_, still_b_js) = commands
        .fetch_visual_asset(session_b, &pub_b.visual_id, &v1_js_hash)
        .await
        .expect("session B must still read shared v1 Chart.js after deleting session A");
    assert_eq!(still_b_js, v1_js_bytes);

    let hashes_after_del_a = visual_asset_blob_hashes(state_dir.path(), channel);
    assert!(
        hashes_after_del_a.contains(&v1_js_hash) && hashes_after_del_a.contains(&v1_lic_hash),
        "v1 blobs must remain while session B still references them"
    );

    // 10. Delete Session B (final session referencing v1): v1 blobs are released while v2 stays!
    let del_b = http
        .delete(format!("{}/v1/sessions/{session_b}", desc2.base_url))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("delete session B");
    assert!(del_b.status().is_success());

    let hashes_after_del_b = visual_asset_blob_hashes(state_dir.path(), channel);
    assert!(
        !hashes_after_del_b.contains(&v1_js_hash) && !hashes_after_del_b.contains(&v1_lic_hash),
        "unused v1 asset blobs must be released once the final referencing session is deleted; remaining: {hashes_after_del_b:?}"
    );
    let mut expected_v2_blobs = vec![v2_js_hash.clone(), v2_lic_hash.clone()];
    expected_v2_blobs.sort();
    assert_eq!(
        hashes_after_del_b, expected_v2_blobs,
        "surviving session C's v2 blobs must remain intact"
    );

    let (_, still_c_js) = commands
        .fetch_visual_asset(session_c, &pub_c.visual_id, &v2_js_hash)
        .await
        .expect("session C still reads its v2 Chart.js asset");
    assert_eq!(still_c_js, v2_js_bytes);

    hosted2
        .server
        .shutdown()
        .await
        .expect("shut down server v2");
}

#[tokio::test]
async fn unverified_bundled_dependency_is_rejected_without_launching_runner_or_network() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let tampered = BundledLibraryCatalog::bundled()
        .with_tampered_asset_for_tests(
            "libs/chart.js/chart.umd.min.js",
            b"/* tampered bytes */".to_vec(),
        )
        .expect("tamper chart.js");

    let (clock, _hand) = ServerClock::manual();
    let (runner, runner_calls, _) = RecordingPreviewRunner::new();
    let mut timings = timings_with_runner(runner, clock, VisualPreviewConfig::default());
    timings.visual_libraries = Some(tampered);

    let mut hosted =
        host_providers_with_timings(state_dir.path(), "broker-chartjs-tampered", None, timings)
            .await;
    let desc = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (_session_id, handoff, _prov) = start_session(
        &desc,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    let refusal = client
        .call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({
                "html": "<!doctype html><script src=\"libs/chart.js/chart.umd.min.js\"></script><canvas></canvas>"
            }),
        )
        .await;
    let text = refusal_text(&refusal);
    assert!(
        text.contains("Rejected unverified dependency") && text.contains("No network fallback"),
        "expected unverified dependency refusal without network fallback, got: {text}"
    );
    assert_eq!(
        runner_calls.load(Ordering::SeqCst),
        0,
        "preview runner must not launch when bundled library verification fails"
    );

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn bundled_motion_d3_lucide_three_and_katex_load_selectively_and_preserve_exact_bindings_across_upgrade()
 {
    let state_dir = tempfile::tempdir().expect("state dir");
    let channel = "broker-all-five-visual-libs";

    // Server v1 ships the full real compiled-in catalog (Chart.js + Motion, D3, Lucide, Three.js, KaTeX).
    let (clock1, _hand1) = ServerClock::manual();
    let (runner1, _runner1_calls, runner1_requests) = RecordingPreviewRunner::new();
    let timings1 = timings_with_runner(runner1, clock1, VisualPreviewConfig::default());
    let mut hosted1 = host_providers_with_timings(state_dir.path(), channel, None, timings1).await;
    let desc1 = hosted1.server.descriptor().clone();
    let workspace = hosted1.workspace.path().to_owned();

    let (session_id, handoff, _prov) = start_session(
        &desc1,
        &mut hosted1.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;

    let catalog = BundledLibraryCatalog::bundled();

    // 1. Motion
    let motion_html = r#"<!doctype html>
        <div id="pill">Animate me</div>
        <script src="shaman-lib://motion"></script>
        <script>Motion.animate('#pill', { opacity: [0, 1] }, { duration: 0.4 });</script>"#;
    let pv_motion = preview_id_of(
        &client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": motion_html }))
            .await,
    );
    let pub_motion = parse_publish_result(
        &client
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_motion.as_str(),
                    "title": "Motion Animation",
                    "description": "Animated pill demonstrating bundled Motion for JavaScript offline.",
                }),
            )
            .await,
    );
    let motion_keys: Vec<&str> = pub_motion.assets.iter().map(|a| a.key.as_str()).collect();
    assert_eq!(
        motion_keys,
        vec!["libs/motion/motion.js", "libs/motion/LICENSE.md"]
    );

    // 2. D3
    let d3_html = r#"<!doctype html>
        <svg id="chart" width="320" height="120"></svg>
        <script src="shaman-lib://d3"></script>
        <script>d3.select('#chart').append('rect').attr('width', 80).attr('height', 40);</script>"#;
    let pv_d3 = preview_id_of(
        &client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": d3_html }))
            .await,
    );
    let pub_d3 = parse_publish_result(
        &client
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_d3.as_str(),
                    "title": "D3 Bar Visual",
                    "description": "Custom SVG bar chart authored with bundled D3 offline.",
                }),
            )
            .await,
    );
    let d3_keys: Vec<&str> = pub_d3.assets.iter().map(|a| a.key.as_str()).collect();
    assert_eq!(d3_keys, vec!["libs/d3/d3.min.js", "libs/d3/LICENSE"]);

    // 3. Lucide
    let lucide_html = r#"<!doctype html>
        <i data-lucide="activity"></i>
        <script src="shaman-lib://lucide"></script>
        <script>lucide.createIcons();</script>"#;
    let pv_lucide = preview_id_of(
        &client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": lucide_html }))
            .await,
    );
    let pub_lucide = parse_publish_result(
        &client
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_lucide.as_str(),
                    "title": "Lucide Icon Set",
                    "description": "Status strip rendered using bundled Lucide icons offline.",
                }),
            )
            .await,
    );
    let lucide_keys: Vec<&str> = pub_lucide.assets.iter().map(|a| a.key.as_str()).collect();
    assert_eq!(
        lucide_keys,
        vec!["libs/lucide/lucide.min.js", "libs/lucide/LICENSE"]
    );

    // 4. Three.js (ES module + importmap + OrbitControls addon)
    let three_html = r#"<!doctype html>
        <canvas id="scene" width="320" height="200"></canvas>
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
          import { OrbitControls } from 'three/addons/controls/OrbitControls.js';
          console.log(THREE.REVISION, typeof OrbitControls);
        </script>"#;
    let pv_three = preview_id_of(
        &client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": three_html }))
            .await,
    );
    let pub_three = parse_publish_result(
        &client
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_three.as_str(),
                    "title": "Three.js Scene",
                    "description": "Interactive 3D scene using bundled Three.js ES modules and OrbitControls.",
                }),
            )
            .await,
    );
    let three_keys: Vec<&str> = pub_three.assets.iter().map(|a| a.key.as_str()).collect();
    assert_eq!(
        three_keys,
        vec![
            "libs/three/three.module.js",
            "libs/three/three.core.js",
            "libs/three/LICENSE",
            "libs/three/addons/controls/OrbitControls.js",
        ],
        "Three.js visual must bind only its requested ES modules, core dependency, and licence"
    );

    // 5. KaTeX (stylesheet + 20 WOFF2 fonts + script, WITHOUT unrequested katex.mjs / auto-render)
    let katex_html = r#"<!doctype html>
        <link rel="stylesheet" href="shaman-lib://katex/katex.min.css">
        <div id="eq"></div>
        <script src="shaman-lib://katex"></script>
        <script>katex.render('e^{i\\pi} + 1 = 0', document.getElementById('eq'));</script>"#;
    let pv_katex = preview_id_of(
        &client
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": katex_html }))
            .await,
    );
    let pub_katex = parse_publish_result(
        &client
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_katex.as_str(),
                    "title": "KaTeX Formula",
                    "description": "Mathematical identity typeset offline with bundled KaTeX styles and WOFF2 fonts.",
                }),
            )
            .await,
    );
    assert_eq!(
        pub_katex.assets.len(),
        23,
        "KaTeX stylesheet + 20 WOFF2 fonts + katex.min.js + LICENSE = 23 bound assets: {:?}",
        pub_katex
            .assets
            .iter()
            .map(|a| a.key.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        pub_katex
            .assets
            .iter()
            .filter(|a| a.mime_type == "font/woff2")
            .count(),
        20
    );
    assert!(
        !pub_katex
            .assets
            .iter()
            .any(|a| a.key == "libs/katex/katex.mjs" || a.key.contains("auto-render")),
        "unrequested KaTeX ESM / auto-render modules must not be bound"
    );

    // Confirm none of the 5 previews ever leaked Chart.js or another visual's libraries.
    {
        let reqs = runner1_requests.lock().unwrap();
        assert_eq!(reqs.len(), 5);
        for req in reqs.iter() {
            assert!(
                !req.assets
                    .iter()
                    .any(|a| a.key.starts_with("libs/chart.js/")),
                "unrequested Chart.js must never be attached"
            );
        }
    }

    // 6. Upgrade server to a brand-new catalog and verify EVERY published visual's
    //    exact original bytes (scripts, ES modules, CSS, WOFF2 fonts, licences) survive!
    hosted1
        .server
        .shutdown()
        .await
        .expect("shut down server v1");

    let upgraded_catalog = BundledLibraryCatalog::single_script_library(
        "chart.js",
        "Chart.js",
        "9.9.9",
        "chart.umd.min.js",
        b"globalThis.Chart = { version: '9.9.9' };".to_vec(),
        b"MIT License (9.9.9)".to_vec(),
    )
    .expect("build unrelated upgraded catalog");
    let (clock2, _hand2) = ServerClock::manual();
    let (runner2, _, _) = RecordingPreviewRunner::new();
    let mut timings2 = timings_with_runner(runner2, clock2, VisualPreviewConfig::default());
    timings2.visual_libraries = Some(upgraded_catalog);
    let hosted2 = host_providers_with_timings(state_dir.path(), channel, None, timings2).await;

    let client_config = shaman_managed_client::ManagedClientConfig::new(state_dir.path(), channel)
        .expect("managed client config");
    let shaman_managed_client::Attachment::Attached(attached_client, _) =
        shaman_managed_client::ManagedClient::attach_if_running(client_config)
            .await
            .expect("attach to upgraded server v2")
    else {
        panic!("expected upgraded server v2 to attach");
    };
    let commands = attached_client.session_commands();

    let expected_katex_main_font = catalog
        .resolve(
            "libs/katex/katex.min.css",
            shaman::visual_preview::BundledAssetUsage::Style,
        )
        .expect("bundled katex css")
        .assets
        .into_iter()
        .find(|a| a.key == "libs/katex/fonts/KaTeX_Main-Regular.woff2")
        .expect("KaTeX_Main-Regular.woff2");
    let expected_three_core = catalog
        .resolve(
            "libs/three/three.module.js",
            shaman::visual_preview::BundledAssetUsage::Module,
        )
        .expect("bundled three")
        .assets
        .into_iter()
        .find(|a| a.key == "libs/three/three.core.js")
        .expect("three.core.js");

    for published in [&pub_motion, &pub_d3, &pub_lucide, &pub_three, &pub_katex] {
        let summary = commands
            .fetch_visual_summary(session_id, &published.visual_id)
            .await
            .expect("fetch visual summary after upgrade");
        assert_eq!(summary.assets.len(), published.assets.len());
        let (_doc_mime, doc_bytes) = commands
            .fetch_visual_document(session_id, &published.visual_id)
            .await
            .expect("fetch visual document after upgrade");
        assert!(!doc_bytes.is_empty());

        for binding in &summary.assets {
            let (mime, bytes) = commands
                .fetch_visual_asset(session_id, &published.visual_id, &binding.content_hash)
                .await
                .unwrap_or_else(|e| panic!("failed to fetch bound asset `{}`: {e}", binding.key));
            assert_eq!(mime, binding.mime_type);
            assert_eq!(sha256_hex(&bytes), binding.content_hash);
            if binding.key == "libs/katex/fonts/KaTeX_Main-Regular.woff2" {
                assert_eq!(bytes, expected_katex_main_font.bytes.as_ref());
            }
            if binding.key == "libs/three/three.core.js" {
                assert_eq!(bytes, expected_three_core.bytes.as_ref());
            }
        }
    }

    hosted2
        .server
        .shutdown()
        .await
        .expect("shut down server v2");
}

fn parse_export_result(result: &Value) -> ExportVisualResult {
    assert_ne!(
        result["isError"],
        json!(true),
        "expected successful export_visual result: {result}"
    );
    serde_json::from_value(result["structuredContent"].clone())
        .expect("export_visual structuredContent deserializes as ExportVisualResult")
}

#[tokio::test]
async fn export_visual_prepares_standalone_html_preserves_dependencies_and_survives_source_and_session_deletion()
 {
    let state_dir = tempfile::tempdir().expect("state dir");
    let channel = "broker-export-lifecycle";
    let (clock, _hand) = ServerClock::manual();
    let (runner, _) = DistinctPreviewRunner::new();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        channel,
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    // Author a file-backed HTML visual referencing a local PNG image, Chart.js,
    // Three.js + OrbitControls (ESM + importmap), and KaTeX (CSS + WOFF2 fonts).
    let img_path = workspace.join("chart-logo.png");
    let png_bytes = solid_png([0x10, 0x70, 0xd0, 0xff]);
    std::fs::write(&img_path, &png_bytes).expect("write local image");
    let html_path = workspace.join("dashboard.html");
    let original_html = r#"<!DOCTYPE html>
<html>
<head>
  <link rel="stylesheet" href="shaman-lib://katex/katex.min.css">
  <script src="shaman-lib://chart.js"></script>
  <script type="importmap">
    {"imports":{"three":"shaman-lib://three","three/addons/":"shaman-lib://three/addons/"}}
  </script>
</head>
<body>
  <img src="chart-logo.png" alt="Logo">
  <div id="marker">ORIGINAL-AUTHORED-STATE</div>
  <script type="module">
    import * as THREE from 'three';
    import { OrbitControls } from 'three/addons/controls/OrbitControls.js';
    window.shaman.ready();
    console.log(THREE.REVISION, typeof OrbitControls);
  </script>
</body>
</html>"#;
    std::fs::write(&html_path, original_html).expect("write HTML file");

    let req = session_request(
        &workspace,
        default_selection(&claude_models()),
        "Publish and export visual",
    );
    let session_id = create_session(&descriptor, &req).await.session.id;
    let start = timeout(PROGRESS_DEADLINE, hosted.claude.next_start())
        .await
        .expect("session starts");
    let handoff = start.broker().expect("broker").clone();
    let mut prov = start.succeed(identity_for(default_selection(&claude_models())));
    timeout(PROGRESS_DEADLINE, prov.next_turn())
        .await
        .expect("turn starts")
        .succeed();

    let mut mcp = McpClient::handed(&handoff);
    mcp.initialize().await;
    assert!(
        mcp.listed_tools()
            .await
            .contains(&EXPORT_VISUAL_TOOL.to_owned()),
        "export_visual must be offered to ordinary agents"
    );

    let pv = preview_id_of(
        &mcp.call_tool(
            PREVIEW_VISUAL_TOOL,
            json!({ "file_path": html_path.to_string_lossy() }),
        )
        .await,
    );
    let published = parse_publish_result(
        &mcp.call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv.as_str(),
                "title": "Latency / Report [v1]",
                "description": "Interactive dashboard comparing latency with KaTeX formulas and 3D mesh.",
            }),
        )
        .await,
    );

    // 1. Broker rejects arbitrary destination paths (no arbitrary Broker writes).
    let forbidden_target = workspace.join("should-not-be-written.html");
    for extra_key in ["path", "destination", "output_path", "file_path"] {
        let refused = mcp
            .call_tool(
                EXPORT_VISUAL_TOOL,
                json!({
                    "visual_id": published.visual_id.as_str(),
                    extra_key: forbidden_target.to_string_lossy(),
                }),
            )
            .await;
        assert_eq!(
            refused["isError"],
            json!(true),
            "export_visual must refuse arbitrary destination key `{extra_key}`"
        );
    }
    assert!(
        !forbidden_target.exists(),
        "Broker must never write to an agent-chosen destination"
    );

    // 2. export_visual prepares standalone HTML in Shaman-managed storage and returns
    //    prepared_path + reader-accessible download_path.
    let exported = parse_export_result(
        &mcp.call_tool(
            EXPORT_VISUAL_TOOL,
            json!({ "visual_id": published.visual_id.as_str() }),
        )
        .await,
    );
    assert_eq!(exported.visual_id, published.visual_id);
    assert_eq!(exported.suggested_filename, "latency-report-v1.html");
    assert_eq!(
        exported.download_path,
        session_visual_export_path(session_id, &published.visual_id)
    );
    let prepared_path = std::path::PathBuf::from(&exported.prepared_path);
    assert!(prepared_path.is_file(), "prepared HTML exists on disk");
    assert!(
        !prepared_path.starts_with(&workspace),
        "prepared HTML lives in Shaman-managed storage, not user workspace"
    );
    let prepared_html = std::fs::read_to_string(&prepared_path).expect("read prepared HTML");
    assert_eq!(prepared_html.len() as u64, exported.byte_length);

    // 3. Authenticated reader fetches exact same standalone HTML over download_path.
    let http = support::loopback_client();
    let export_url = format!("{}{}", descriptor.base_url, exported.download_path);
    let resp = http
        .get(&export_url)
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch export route");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some("attachment; filename=\"latency-report-v1.html\"")
    );
    let downloaded_html = resp.text().await.expect("export UTF-8 body");
    assert_eq!(downloaded_html, prepared_html);

    // 4. Verify standalone HTML invariants: sandbox="allow-scripts" only, restrictive CSP,
    //    dependencies + licences + standalone runtime inlined, zero credentials/paths/session IDs.
    assert!(downloaded_html.contains("sandbox=\"allow-scripts\""));
    assert!(!downloaded_html.contains("allow-same-origin"));
    assert!(downloaded_html.contains("default-src 'none'"));
    assert!(downloaded_html.contains("connect-src 'none'"));
    assert!(downloaded_html.contains("ORIGINAL-AUTHORED-STATE"));
    assert!(downloaded_html.contains("data:image/png;base64,"));
    assert!(downloaded_html.contains("data:font/woff2;base64,"));
    assert!(downloaded_html.contains("data:application/javascript;base64,"));
    assert!(downloaded_html.contains("data:text/javascript;base64,"));
    assert!(
        downloaded_html.contains("Third-party library license notice: libs/chart.js/LICENSE.md")
    );
    assert!(downloaded_html.contains("Third-party library license notice: libs/three/LICENSE"));
    assert!(downloaded_html.contains("Third-party library license notice: libs/katex/LICENSE"));
    assert!(downloaded_html.contains("isPreview: false"));
    assert!(downloaded_html.contains("prefers-color-scheme: dark"));
    assert!(
        !downloaded_html.contains(&descriptor.token),
        "exported HTML must never contain server credentials"
    );
    assert!(
        !downloaded_html.contains(&session_id.to_string()),
        "exported HTML must never contain session IDs"
    );
    assert!(
        !downloaded_html.contains(&workspace.to_string_lossy().to_string()),
        "exported HTML must never contain local machine paths"
    );

    // 5. Modify and delete original source HTML and PNG files -> re-export is byte-identical.
    std::fs::write(&html_path, "<p>MUTATED</p>").expect("mutate HTML");
    std::fs::remove_file(&html_path).expect("delete source HTML");
    std::fs::remove_file(&img_path).expect("delete source PNG");
    let resp_after_delete = http
        .get(&export_url)
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("re-fetch export after source deletion");
    assert_eq!(resp_after_delete.status(), reqwest::StatusCode::OK);
    let html_after_delete = resp_after_delete.text().await.expect("body");
    assert_eq!(html_after_delete, downloaded_html);

    // 6. Restart Server with upgraded Chart.js catalog -> previously published visual
    //    exports with the EXACT original pinned Chart.js bytes & licence.
    hosted.server.shutdown().await.expect("shut down server v1");

    let upgraded_catalog = BundledLibraryCatalog::single_script_library(
        "chart.js",
        "Chart.js",
        "9.9.9",
        "chart.umd.min.js",
        b"globalThis.Chart = { version: '9.9.9-UPGRADED' };".to_vec(),
        b"MIT License (9.9.9-UPGRADED)".to_vec(),
    )
    .expect("upgraded catalog");
    let (clock2, _hand2) = ServerClock::manual();
    let (runner2, _) = DistinctPreviewRunner::new();
    let mut timings2 = timings_with_runner(runner2, clock2, VisualPreviewConfig::default());
    timings2.visual_libraries = Some(upgraded_catalog);
    let hosted2 = host_providers_with_timings(state_dir.path(), channel, None, timings2).await;
    let desc2 = hosted2.server.descriptor().clone();
    let resp_upgraded = http
        .get(format!("{}{}", desc2.base_url, exported.download_path))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("fetch export after library upgrade");
    assert_eq!(resp_upgraded.status(), reqwest::StatusCode::OK);
    let html_upgraded = resp_upgraded.text().await.expect("upgraded body");
    assert_eq!(html_upgraded, downloaded_html);
    assert!(!html_upgraded.contains("9.9.9-UPGRADED"));

    // 7. Save recipient copy, then delete the original Session:
    //    - managed prepared_path is removed;
    //    - HTTP download returns 404 SessionNotFound;
    //    - recipient copy remains completely intact and independent of the deleted Session.
    let recipient_dir = tempfile::tempdir().expect("recipient dir");
    let recipient_file = recipient_dir.path().join(&exported.suggested_filename);
    std::fs::write(&recipient_file, &html_upgraded).expect("save recipient copy");

    let del = http
        .delete(format!("{}/v1/sessions/{session_id}", desc2.base_url))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("delete session");
    assert!(del.status().is_success(), "delete session succeeds");
    assert!(
        !prepared_path.exists(),
        "deleting session removes prepared export in Shaman-managed storage"
    );
    let after_del = http
        .get(format!("{}{}", desc2.base_url, exported.download_path))
        .bearer_auth(&desc2.token)
        .send()
        .await
        .expect("fetch export after session deletion");
    assert_eq!(after_del.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(
        std::fs::read_to_string(&recipient_file).expect("read recipient copy"),
        downloaded_html
    );

    hosted2
        .server
        .shutdown()
        .await
        .expect("shut down server v2");
}

#[tokio::test]
async fn export_visual_enforces_ownership_auth_read_only_disabled_authoring_and_attribution() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let (clock, _hand) = ServerClock::manual();
    let (runner, _) = DistinctPreviewRunner::new();
    let mut hosted = host_providers_with_timings(
        state_dir.path(),
        "broker-export-auth",
        None,
        timings_with_runner(runner, clock, VisualPreviewConfig::default()),
    )
    .await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    // Session A: read-only Codex session with a native subagent.
    let mut ro_req = session_request(
        &workspace,
        default_selection(&codex_models()),
        "Read-only visual export",
    );
    ro_req.approval_posture = Some(ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    });
    let session_a = create_session(&descriptor, &ro_req).await.session.id;
    let start_a = timeout(PROGRESS_DEADLINE, hosted.codex.next_start())
        .await
        .expect("session A starts");
    let handoff_a = start_a.broker().expect("broker").clone();
    let mut prov_a = start_a.succeed(identity_for(default_selection(&codex_models())));
    timeout(PROGRESS_DEADLINE, prov_a.next_turn())
        .await
        .expect("turn A starts")
        .succeed();
    let _native_id = spawn_native(&descriptor, session_a, &prov_a, NATIVE_THREAD).await;

    let mut client_a = McpClient::handed(&handoff_a).with_call_meta(json!({
        "threadId": ROOT_THREAD,
        "sessionId": ROOT_THREAD,
    }));
    client_a.initialize().await;
    let pv_a = preview_id_of(
        &client_a
            .call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": "<p>Session A</p>" }))
            .await,
    );
    let pub_a = parse_publish_result(
        &client_a
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_a.as_str(),
                    "title": "Read-only report",
                    "description": "Read-only session report verified for standalone HTML export.",
                }),
            )
            .await,
    );

    // Read-only session can export its own published visual.
    let exp_a = parse_export_result(
        &client_a
            .call_tool(
                EXPORT_VISUAL_TOOL,
                json!({ "visual_id": pub_a.visual_id.as_str() }),
            )
            .await,
    );
    assert_eq!(exp_a.visual_id, pub_a.visual_id);

    // Uncertain attribution (no threadId/sessionId while a native subagent is active) is refused.
    let mut ambiguous_client = McpClient::handed(&handoff_a);
    ambiguous_client.initialize().await;
    let ambiguous_res = ambiguous_client
        .call_tool(
            EXPORT_VISUAL_TOOL,
            json!({ "visual_id": pub_a.visual_id.as_str() }),
        )
        .await;
    assert_eq!(
        ambiguous_res["isError"],
        json!(true),
        "uncertain attribution must refuse export_visual: {ambiguous_res}"
    );

    // Native subagent cannot export its parent Session's visual.
    let mut sub_client = native_client(&handoff_a, NATIVE_THREAD).await;
    let sub_refused = sub_client
        .call_tool(
            EXPORT_VISUAL_TOOL,
            json!({ "visual_id": pub_a.visual_id.as_str() }),
        )
        .await;
    assert_eq!(
        sub_refused["isError"],
        json!(true),
        "native subagent cannot export parent visual"
    );

    // Session B (Claude planning-style DontAsk): cannot export Session A's visual over Broker or HTTP.
    let mut plan_req = session_request(
        &workspace,
        default_selection(&claude_models()),
        "Planning session",
    );
    plan_req.approval_posture = Some(ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::DontAsk,
    });
    let session_b = create_session(&descriptor, &plan_req).await.session.id;
    let start_b = timeout(PROGRESS_DEADLINE, hosted.claude.next_start())
        .await
        .expect("session B starts");
    let handoff_b = start_b.broker().expect("broker").clone();
    let mut prov_b = start_b.succeed(identity_for(default_selection(&claude_models())));
    timeout(PROGRESS_DEADLINE, prov_b.next_turn())
        .await
        .expect("turn B starts")
        .succeed();
    let mut client_b = McpClient::handed(&handoff_b);
    client_b.initialize().await;

    let cross_broker = client_b
        .call_tool(
            EXPORT_VISUAL_TOOL,
            json!({ "visual_id": pub_a.visual_id.as_str() }),
        )
        .await;
    assert_eq!(cross_broker["isError"], json!(true));

    let http = support::loopback_client();
    // Unauthenticated HTTP export -> 401 Unauthorized.
    let unauth = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_export_path(session_a, &pub_a.visual_id)
        ))
        .send()
        .await
        .expect("unauthenticated request");
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Cross-session HTTP export -> 404 VisualNotFound.
    let cross_http = http
        .get(format!(
            "{}{}",
            descriptor.base_url,
            session_visual_export_path(session_b, &pub_a.visual_id)
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("cross-session request");
    assert_eq!(cross_http.status(), reqwest::StatusCode::NOT_FOUND);

    // Sidekick session can list export_visual.
    let (_sk_id, mut sk_client, _sk_prov) = start_sidekick(&descriptor, &mut hosted.claude).await;
    assert!(
        sk_client
            .listed_tools()
            .await
            .contains(&EXPORT_VISUAL_TOOL.to_owned())
    );

    // Disabling HTML visual authoring (`visuals.previewBrowser = disabled`) withholds
    // `preview_visual` and `publish_visual` while keeping `export_visual` available for
    // prior publications!
    mutate_setting(
        &descriptor,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(shaman::protocol::PreviewBrowserMode::Disabled),
        },
    )
    .await;
    let listed_when_disabled = client_a.listed_tools().await;
    assert!(!listed_when_disabled.contains(&PREVIEW_VISUAL_TOOL.to_owned()));
    assert!(!listed_when_disabled.contains(&PUBLISH_VISUAL_TOOL.to_owned()));
    assert!(
        listed_when_disabled.contains(&EXPORT_VISUAL_TOOL.to_owned()),
        "export_visual stays offered when authoring is disabled so prior publications remain exportable"
    );
    let exp_disabled = parse_export_result(
        &client_a
            .call_tool(
                EXPORT_VISUAL_TOOL,
                json!({ "visual_id": pub_a.visual_id.as_str() }),
            )
            .await,
    );
    assert_eq!(exp_disabled.visual_id, pub_a.visual_id);

    hosted.server.shutdown().await.expect("shut down server");
}

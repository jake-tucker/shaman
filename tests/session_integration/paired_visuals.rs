//! End-to-end paired Server tests for reopening published visuals across
//! Pairings (`#1225`, `#1211`).
//!
//! Runs two real in-process Shaman Servers paired over mutual-key TLS through
//! [`ObservedTcpProxy`], with real Broker `preview_visual` + `publish_visual`
//! tool calls, real SQLite persistence, and real `SessionCommands` over the
//! Pairing proxy.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use serde_json::{Value, json};
use shaman::{
    protocol::{
        AgentId, AgentIdentity, AgentSelection, CreateSessionRequest, ExecutionDirectory,
        InitialPrompt, MAX_PICTURE_BYTES, MAX_PUBLISHED_VISUAL_BYTES, Outlook, PREVIEW_VISUAL_TOOL,
        PROTOCOL_FLOOR, PROTOCOL_VERSION, PUBLISH_VISUAL_TOOL, PeerCapability, PeerGrant,
        PostureCeiling, PreviewId, PreviewReadiness, PromptId, ProviderId, PublishVisualResult,
        SessionError, SessionErrorCode, SessionId, UpdatePeerRequest,
    },
    provider::{
        ProviderActivityId, ProviderEvent, ProviderToolCallStatus, ToolCallInput, ToolCallPictures,
    },
    server::{PairingProtocol, ServerTimings, SharedVisualPreviewRunner},
    visual_preview::{
        PreviewError, PreviewRenderOutput, PreviewRequest, PreviewViewportRenderOutput,
        VisualPreviewConfig, VisualPreviewRunner,
    },
};

use super::server_support::{
    PROGRESS_DEADLINE,
    broker::McpClient,
    paired_servers::{HostedServer, REMOTE, claude_models},
    provider::ControlledProviderSession,
};

fn solid_png(rgb: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(16, 12, image::Rgba(rgb));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode fixture PNG");
    out
}

/// Deterministic preview runner returning controlled PNG bytes (optionally
/// padded past `MAX_PICTURE_BYTES` to exercise visual-sized transfers over a
/// real Pairing).
struct ControlledVisualRunner {
    png_bytes: Vec<u8>,
}

impl ControlledVisualRunner {
    fn small(rgb: [u8; 4]) -> Arc<Self> {
        Arc::new(Self {
            png_bytes: solid_png(rgb),
        })
    }

    fn sized(rgb: [u8; 4], total_bytes: usize) -> Arc<Self> {
        let mut png_bytes = solid_png(rgb);
        assert!(total_bytes >= png_bytes.len());
        png_bytes.resize(total_bytes, 0x5a);
        Arc::new(Self { png_bytes })
    }
}

#[async_trait]
impl VisualPreviewRunner for ControlledVisualRunner {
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
                png: self.png_bytes.clone(),
                content_width: spec.width,
                content_height: 420,
                captured_height: 420,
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

fn paired_timings(runner: Option<Arc<dyn VisualPreviewRunner>>) -> ServerTimings {
    let mut timings = ServerTimings::default()
        .with_serving_handshake_timeout(Duration::from_millis(250))
        .with_pairing_keepalive(Duration::from_millis(200), Duration::from_secs(1))
        .without_scheduled_worktree_reclaim();
    timings.visual_preview = VisualPreviewConfig::default();
    if let Some(runner) = runner {
        timings.visual_preview_runner = Some(SharedVisualPreviewRunner(runner));
    }
    timings
}

fn default_selection() -> AgentSelection {
    let models = claude_models();
    AgentSelection {
        provider: ProviderId::new("claude"),
        model: models[0].id.clone(),
        options: Default::default(),
    }
}

async fn begin_session_on(
    server: &mut HostedServer,
    workspace: &std::path::Path,
) -> (
    SessionId,
    shaman::provider::BrokerHandoff,
    ControlledProviderSession,
) {
    let client = server.client().await;
    let selection = default_selection();
    let created = client
        .create_session(CreateSessionRequest {
            execution_directory: ExecutionDirectory {
                path: workspace.to_path_buf(),
            },
            agent_selection: Some(selection.clone()),
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Render a chart".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
            preparation_id: None,
            session_id: None,
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
        })
        .await
        .expect("create Session on Studio");
    let start = tokio::time::timeout(PROGRESS_DEADLINE, server.provider.next_start())
        .await
        .expect("Provider start arrives");
    let handoff = start
        .broker()
        .cloned()
        .expect("Broker handoff issued for Session");
    let mut provider_session = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection,
    });
    tokio::time::timeout(PROGRESS_DEADLINE, provider_session.next_turn())
        .await
        .expect("first Turn reaches Provider")
        .succeed();
    (created.session.id, handoff, provider_session)
}

fn preview_id_of(result: &Value) -> PreviewId {
    assert_ne!(
        result["isError"],
        json!(true),
        "preview_visual failed: {result}"
    );
    let raw = result["structuredContent"]["preview_id"]
        .as_str()
        .expect("preview_id");
    PreviewId::parse(raw).expect("valid PreviewId")
}

fn publish_result_of(result: &Value) -> PublishVisualResult {
    assert_ne!(
        result["isError"],
        json!(true),
        "publish_visual failed: {result}"
    );
    serde_json::from_value(result["structuredContent"].clone()).expect("decode PublishVisualResult")
}

async fn complete_turn_with_published_visual(
    provider_session: &ControlledProviderSession,
    published: &PublishVisualResult,
    answer_text: &str,
) {
    let call_id = ProviderActivityId::new(format!("call-{}", published.visual_id));
    let args = json!({ "title": published.title });
    provider_session
        .emit_and_wait_until_observed(ProviderEvent::ToolCallStarted {
            activity_id: call_id.clone(),
            server: Some("shaman".to_owned()),
            name: PUBLISH_VISUAL_TOOL.to_owned(),
            input: Some(ToolCallInput::of(
                Some("shaman"),
                PUBLISH_VISUAL_TOOL,
                &args,
            )),
            read: None,
        })
        .await;
    provider_session
        .emit_and_wait_until_observed(ProviderEvent::ToolCallOutputDelta {
            activity_id: call_id.clone(),
            content: serde_json::to_string(published).expect("encode publish result"),
        })
        .await;
    provider_session
        .emit_and_wait_until_observed(ProviderEvent::ToolCallCompleted {
            activity_id: call_id,
            status: ProviderToolCallStatus::Completed,
            omitted_parts: 0,
            pictures: ToolCallPictures::new(),
        })
        .await;
    provider_session
        .emit_and_wait_until_observed(ProviderEvent::AgentMessageStarted)
        .await;
    provider_session
        .emit_and_wait_until_observed(ProviderEvent::AgentMessageDelta {
            content: answer_text.to_owned(),
        })
        .await;
    provider_session
        .emit_and_wait_until_observed(ProviderEvent::AgentMessageCompleted)
        .await;
    provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
}

fn plain_reader_words(words: &str) -> bool {
    let lowered = words.to_lowercase();
    !lowered.contains("version") && !lowered.contains("floor")
}

#[tokio::test]
async fn paired_reader_reopens_visual_without_creator_filesystem_and_denies_cross_session_reads() {
    let still_bytes = solid_png([0x18, 0x72, 0xd4, 0xff]);
    let mut studio = HostedServer::start(
        "paired-visuals-studio",
        paired_timings(Some(ControlledVisualRunner::small([
            0x18, 0x72, 0xd4, 0xff,
        ]))),
    )
    .await;
    studio.serve().await;

    let laptop = HostedServer::start("paired-visuals-laptop", paired_timings(None)).await;
    // Read-only Grant: SessionsRead ONLY (no SessionsOperate, no FilesystemRead).
    let read_only = PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Routine);
    let invite = studio.invite_granting(read_only).await;
    laptop.redeem(invite, REMOTE).await;

    // Author a file-backed HTML visual with a local PNG image on Studio.
    let workspace = studio.workspace().to_owned();
    let logo_bytes = solid_png([0xe0, 0x40, 0x20, 0xff]);
    let logo_path = workspace.join("logo.png");
    let html_path = workspace.join("dashboard.html");
    std::fs::write(&logo_path, &logo_bytes).expect("write local PNG");
    let raw_html =
        r#"<!doctype html><main><h1>Throughput</h1><img src="./logo.png" alt="Logo"></main>"#;
    std::fs::write(&html_path, raw_html).expect("write local HTML");

    let (session_a, handoff_a, turn_a) = begin_session_on(&mut studio, &workspace).await;
    let mut mcp_a = McpClient::handed(&handoff_a);
    mcp_a.initialize().await;

    let pv_a = preview_id_of(
        &mcp_a
            .call_tool(
                PREVIEW_VISUAL_TOOL,
                json!({ "file_path": html_path.to_string_lossy() }),
            )
            .await,
    );
    let pub_a = publish_result_of(
        &mcp_a
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_a.as_str(),
                    "title": "Throughput dashboard",
                    "description": "Line chart showing sustained requests per second across releases.",
                }),
            )
            .await,
    );
    assert_eq!(
        pub_a.assets.len(),
        1,
        "local logo.png captured as bound asset"
    );
    let logo_hash = pub_a.assets[0].content_hash.clone();

    complete_turn_with_published_visual(
        &turn_a,
        &pub_a,
        &format!(
            "Here is the breakdown:\n\n{}\n\nPeak throughput doubled.",
            pub_a.markdown_reference
        ),
    )
    .await;

    // Session B publishes a different inline visual (without logo.png).
    let (session_b, handoff_b, turn_b) = begin_session_on(&mut studio, &workspace).await;
    let mut mcp_b = McpClient::handed(&handoff_b);
    mcp_b.initialize().await;
    let pv_b = preview_id_of(
        &mcp_b
            .call_tool(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<!doctype html><main><p>Session B only</p></main>" }),
            )
            .await,
    );
    let pub_b = publish_result_of(
        &mcp_b
            .call_tool(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_b.as_str(),
                    "title": "Memory profile",
                    "description": "Allocation histogram recorded during the memory benchmark.",
                }),
            )
            .await,
    );
    complete_turn_with_published_visual(&turn_b, &pub_b, "See memory profile.").await;

    // Remove the creator's original HTML and PNG files and restart Studio so
    // nothing relies on in-memory caches or the creator's filesystem.
    std::fs::remove_file(&html_path).expect("remove source HTML");
    std::fs::remove_file(&logo_path).expect("remove source PNG");
    let studio = studio.restart().await;

    let laptop_client = laptop.client().await;
    let remote = laptop_client.session_commands_for(Outlook::Remote(REMOTE.to_owned()));

    // Verify transcript snapshot carries NO raw HTML, NO raw PNG bytes, and NO
    // creator filesystem path.
    let snapshot_a = remote
        .read_session(session_a)
        .await
        .expect("read remote Session A over read-only Pairing");
    let snapshot_json = serde_json::to_string(&snapshot_a).expect("serialize snapshot");
    assert!(!snapshot_json.contains("<h1>Throughput</h1>"));
    assert!(!snapshot_json.contains(&html_path.to_string_lossy().to_string()));
    assert!(!snapshot_json.contains(&logo_path.to_string_lossy().to_string()));

    // Authorised reader reopens summary, still, document, and bound asset over Pairing.
    let summary = remote
        .fetch_visual_summary(session_a, &pub_a.visual_id)
        .await
        .expect("fetch remote visual summary");
    assert_eq!(summary.visual_id, pub_a.visual_id);
    assert_eq!(summary.title, "Throughput dashboard");
    assert_eq!(summary.assets.len(), 1);
    assert_eq!(summary.assets[0].content_hash, logo_hash);

    let (still_mime, fetched_still) = remote
        .fetch_visual_still(session_a, &pub_a.visual_id)
        .await
        .expect("fetch remote visual still");
    assert_eq!(still_mime, "image/png");
    assert_eq!(fetched_still, still_bytes);

    let (doc_mime, fetched_doc) = remote
        .fetch_visual_document(session_a, &pub_a.visual_id)
        .await
        .expect("fetch remote visual document");
    assert_eq!(doc_mime, "text/html; charset=utf-8");
    let doc_text = String::from_utf8(fetched_doc).expect("UTF-8 HTML");
    assert!(doc_text.contains("<h1>Throughput</h1>"));
    assert!(
        doc_text.contains(&format!("assets/{logo_hash}")),
        "document references captured asset by hash rather than local path: {doc_text}"
    );
    assert!(!doc_text.contains("./logo.png"));

    let (asset_mime, fetched_asset) = remote
        .fetch_visual_asset(session_a, &pub_a.visual_id, &logo_hash)
        .await
        .expect("fetch remote visual bound asset");
    assert_eq!(asset_mime, "image/png");
    assert_eq!(fetched_asset, logo_bytes);

    // Cross-session denial: Session B cannot read Session A's visual OR asset
    // by visual ID or content hash alone.
    for denied in [
        remote
            .fetch_visual_summary(session_b, &pub_a.visual_id)
            .await
            .map(drop),
        remote
            .fetch_visual_still(session_b, &pub_a.visual_id)
            .await
            .map(drop),
        remote
            .fetch_visual_document(session_b, &pub_a.visual_id)
            .await
            .map(drop),
        remote
            .fetch_visual_asset(session_b, &pub_a.visual_id, &logo_hash)
            .await
            .map(drop),
        remote
            .fetch_visual_asset(session_b, &pub_b.visual_id, &logo_hash)
            .await
            .map(drop),
    ] {
        let err = denied.expect_err("cross-session visual read must be denied");
        assert_eq!(
            err.downcast_ref::<SessionError>().map(|e| e.code),
            Some(SessionErrorCode::VisualNotFound),
            "{err:#}"
        );
    }

    // Missing visual ID -> VisualNotFound; deleted Session -> SessionNotFound.
    let unknown_id = shaman::protocol::VisualId::fresh();
    let missing_visual = remote
        .fetch_visual_still(session_a, &unknown_id)
        .await
        .expect_err("unknown visual fails");
    assert_eq!(
        missing_visual
            .downcast_ref::<SessionError>()
            .map(|e| e.code),
        Some(SessionErrorCode::VisualNotFound)
    );

    studio
        .client()
        .await
        .delete_session(session_a)
        .await
        .expect("delete Session A on Studio");
    let missing_session = remote
        .fetch_visual_still(session_a, &pub_a.visual_id)
        .await
        .expect_err("deleted session fails");
    assert_eq!(
        missing_session
            .downcast_ref::<SessionError>()
            .map(|e| e.code),
        Some(SessionErrorCode::SessionNotFound)
    );

    laptop.shutdown().await;
    studio.shutdown().await;
}

#[tokio::test]
async fn paired_visual_reads_enforce_capability_and_recover_after_disconnect_and_retry() {
    let still_bytes = solid_png([0x28, 0xa0, 0x55, 0xff]);
    let mut studio = HostedServer::start(
        "paired-visuals-cap-studio",
        paired_timings(Some(ControlledVisualRunner::small([
            0x28, 0xa0, 0x55, 0xff,
        ]))),
    )
    .await;
    studio.serve().await;
    let laptop = HostedServer::start("paired-visuals-cap-laptop", paired_timings(None)).await;
    laptop.pair_with(&studio, REMOTE).await;

    let workspace = studio.workspace().to_owned();
    let (session_id, handoff, turn) = begin_session_on(&mut studio, &workspace).await;
    let mut mcp = McpClient::handed(&handoff);
    mcp.initialize().await;
    let html = "<!doctype html><main><h2>Latency</h2><p>42ms</p></main>";
    let pv = preview_id_of(
        &mcp.call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": html }))
            .await,
    );
    let published = publish_result_of(
        &mcp.call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv.as_str(),
                "title": "Latency trend",
                "description": "Median and p95 latency trend over the past seven builds.",
            }),
        )
        .await,
    );
    complete_turn_with_published_visual(&turn, &published, &published.markdown_reference).await;

    let laptop_client = laptop.client().await;
    let remote = laptop_client.session_commands_for(Outlook::Remote(REMOTE.to_owned()));

    // Pause Peer access (withholding SessionsRead) -> all visual routes refused
    // with explicit PeerCapabilityDenied(SessionsRead).
    let peer_id = studio.peers().await[0].id.clone();
    studio
        .client()
        .await
        .update_peer(&peer_id, &UpdatePeerRequest::holding([]))
        .await
        .expect("pause peer grant");

    for refused in [
        remote
            .fetch_visual_summary(session_id, &published.visual_id)
            .await
            .map(drop),
        remote
            .fetch_visual_still(session_id, &published.visual_id)
            .await
            .map(drop),
        remote
            .fetch_visual_document(session_id, &published.visual_id)
            .await
            .map(drop),
        remote
            .fetch_visual_asset(session_id, &published.visual_id, "deadbeef")
            .await
            .map(drop),
    ] {
        let err = refused.expect_err("paused peer must be refused visual read");
        let refusal = err.downcast_ref::<SessionError>().expect("SessionError");
        assert_eq!(refusal.code, SessionErrorCode::PeerCapabilityRequired);
        assert_eq!(
            refusal.required_capability,
            Some(PeerCapability::SessionsRead)
        );
        assert!(plain_reader_words(&refusal.message), "{}", refusal.message);
    }

    // Restore SessionsRead only -> succeeds.
    studio
        .client()
        .await
        .update_peer(
            &peer_id,
            &UpdatePeerRequest::holding([PeerCapability::SessionsRead]),
        )
        .await
        .expect("restore SessionsRead");
    let (_, fetched_still) = remote
        .fetch_visual_still(session_id, &published.visual_id)
        .await
        .expect("fetch succeeds once SessionsRead is granted");
    assert_eq!(fetched_still, still_bytes);

    // Disconnect the Serving route -> read fails as unreachable; restore -> retry succeeds.
    studio.route_mut().set_online(false).await;
    let disconnected = remote
        .fetch_visual_document(session_id, &published.visual_id)
        .await
        .expect_err("fetch fails while Serving route is offline");
    assert!(
        disconnected
            .downcast_ref::<SessionError>()
            .is_some_and(|e| matches!(
                e.code,
                SessionErrorCode::PairingConnectionFailed | SessionErrorCode::PairingOutcomeUnknown
            ))
            || disconnected
                .downcast_ref::<shaman::managed_client::NotReached>()
                .is_some(),
        "expected unreachable failure while offline: {disconnected:#}"
    );

    studio.route_mut().set_online(true).await;
    let (_, fetched_doc) = remote
        .fetch_visual_document(session_id, &published.visual_id)
        .await
        .expect("retry succeeds once Serving route is back online");
    assert_eq!(fetched_doc, html.as_bytes());

    laptop.shutdown().await;
    studio.shutdown().await;
}

#[tokio::test]
async fn paired_visual_transfers_succeed_beyond_picture_limit_and_refuse_above_visual_limit() {
    // 10.5 MiB still PNG: strictly larger than MAX_PICTURE_BYTES (10 MiB), well
    // below MAX_PUBLISHED_VISUAL_BYTES (25 MiB). Allow this test Server's
    // preview tool payload cap to admit the synthetic 10.5 MiB PNG so the
    // Pairing transport visual-size bound is exercised directly.
    let beyond_picture = MAX_PICTURE_BYTES + 512 * 1024;
    let mut studio_timings = paired_timings(Some(ControlledVisualRunner::sized(
        [0x40, 0x50, 0xc0, 0xff],
        beyond_picture,
    )));
    studio_timings.visual_preview.max_tool_image_bytes = 20 * 1024 * 1024;
    studio_timings.visual_preview.max_tool_payload_bytes = 24 * 1024 * 1024;
    let mut studio = HostedServer::start("paired-visuals-bounds-studio", studio_timings).await;
    studio.serve().await;
    let laptop = HostedServer::start("paired-visuals-bounds-laptop", paired_timings(None)).await;
    laptop.pair_with(&studio, REMOTE).await;

    let workspace = studio.workspace().to_owned();
    let (session_id, handoff, turn) = begin_session_on(&mut studio, &workspace).await;
    let mut mcp = McpClient::handed(&handoff);
    mcp.initialize().await;

    let html = "<!doctype html><main><p>Large still chart</p></main>";
    let pv = preview_id_of(
        &mcp.call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": html }))
            .await,
    );
    let published = publish_result_of(
        &mcp.call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv.as_str(),
                "title": "High-resolution heatmap",
                "description": "Dense 1600x4000 heatmap whose still preview exceeds the picture limit.",
            }),
        )
        .await,
    );
    complete_turn_with_published_visual(&turn, &published, &published.markdown_reference).await;

    let laptop_client = laptop.client().await;
    let remote = laptop_client.session_commands_for(Outlook::Remote(REMOTE.to_owned()));

    let (still_mime, fetched_still) = remote
        .fetch_visual_still(session_id, &published.visual_id)
        .await
        .expect("paired visual still beyond 10 MiB picture limit succeeds");
    assert_eq!(still_mime, "image/png");
    assert_eq!(fetched_still.len(), beyond_picture);

    // Now test BOTH a legitimate 11 MiB HTML document (beyond MAX_PICTURE_BYTES
    // = 10 MiB, within MAX_PUBLISHED_VISUAL_BYTES = 25 MiB) AND an oversized
    // (> 25 MiB) document stored in SQLite on Studio: the 11 MiB document
    // succeeds across the Pairing, while the > 25 MiB document is refused with
    // VisualTooLarge (HTTP 413).
    let large_doc_id = shaman::protocol::VisualId::fresh();
    let oversized_id = shaman::protocol::VisualId::fresh();
    let db_path = studio.config().data_dir().join("shaman.db");
    let mut large_doc = b"<!doctype html><main><!--".to_vec();
    large_doc.resize(MAX_PICTURE_BYTES + 1024 * 1024, b'a');
    large_doc.extend_from_slice(b"--><p>Large HTML</p></main>");
    let oversized_doc = vec![b'x'; MAX_PUBLISHED_VISUAL_BYTES + 1];
    {
        use diesel::Connection as _;
        use diesel::RunQueryDsl as _;
        let mut conn =
            diesel::SqliteConnection::establish(db_path.to_str().expect("UTF-8 db path"))
                .expect("open studio sqlite");
        for (id, title, doc) in [
            (large_doc_id.as_str(), "Large HTML", &large_doc),
            (oversized_id.as_str(), "Oversized", &oversized_doc),
        ] {
            diesel::sql_query(
                "INSERT INTO session_visuals (
                    id, session_id, title, description,
                    viewport_width, content_width, content_height, captured_height,
                    truncated, horizontal_overflow,
                    still_mime_type, still_width, still_height, still_bytes,
                    document_html, created_at
                ) VALUES (?1, ?2, ?3, 'Large visual fixture for bounded read test.',
                    800, 800, 400, 400, 0, 0, 'image/png', 16, 12, X'89504E47', ?4, 1)",
            )
            .bind::<diesel::sql_types::Text, _>(id)
            .bind::<diesel::sql_types::Text, _>(session_id.to_string())
            .bind::<diesel::sql_types::Text, _>(title)
            .bind::<diesel::sql_types::Binary, _>(doc)
            .execute(&mut conn)
            .expect("insert visual row");
        }
    }

    let (large_doc_mime, fetched_large_doc) = remote
        .fetch_visual_document(session_id, &large_doc_id)
        .await
        .expect("legitimate 11 MiB HTML document beyond 10 MiB picture limit succeeds");
    assert_eq!(large_doc_mime, "text/html; charset=utf-8");
    assert_eq!(fetched_large_doc.len(), large_doc.len());

    let refused = remote
        .fetch_visual_document(session_id, &oversized_id)
        .await
        .expect_err("oversized visual above 25 MiB cap is refused");
    let refusal = refused
        .downcast_ref::<SessionError>()
        .expect("SessionError::VisualTooLarge");
    assert_eq!(refusal.code, SessionErrorCode::VisualTooLarge);
    assert!(refusal.message.contains("25 MiB"), "{}", refusal.message);

    laptop.shutdown().await;
    studio.shutdown().await;
}

#[tokio::test]
async fn paired_visuals_keep_bidirectional_compatibility_across_protocol_floor() {
    let newer_speaking = PairingProtocol {
        version: PROTOCOL_VERSION + 1,
        floor: PROTOCOL_FLOOR,
    };
    let at_floor = PairingProtocol {
        version: PROTOCOL_FLOOR,
        floor: PROTOCOL_FLOOR,
    };
    let too_old = PairingProtocol {
        version: PROTOCOL_FLOOR - 1,
        floor: PROTOCOL_FLOOR - 1,
    };

    // 1. Serving Server newer than Peer (within floor): visual reopening works seamlessly.
    let mut studio = HostedServer::start(
        "paired-visuals-compat-studio",
        ServerTimings {
            pairing_protocol: newer_speaking,
            ..paired_timings(Some(ControlledVisualRunner::small([
                0x80, 0x30, 0xc0, 0xff,
            ])))
        },
    )
    .await;
    studio.serve().await;
    let laptop = HostedServer::start("paired-visuals-compat-laptop", paired_timings(None)).await;
    laptop.pair_with(&studio, REMOTE).await;

    let workspace = studio.workspace().to_owned();
    let (session_id, handoff, turn) = begin_session_on(&mut studio, &workspace).await;
    let mut mcp = McpClient::handed(&handoff);
    mcp.initialize().await;
    let html = "<!doctype html><main><p>Compat visual</p></main>";
    let pv = preview_id_of(
        &mcp.call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": html }))
            .await,
    );
    let published = publish_result_of(
        &mcp.call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv.as_str(),
                "title": "Release cadence",
                "description": "Weekly release frequency across the past two quarters.",
            }),
        )
        .await,
    );
    complete_turn_with_published_visual(
        &turn,
        &published,
        &format!("Cadence summary:\n\n{}", published.markdown_reference),
    )
    .await;

    let laptop_client = laptop.client().await;
    let remote = laptop_client.session_commands_for(Outlook::Remote(REMOTE.to_owned()));
    let (_, doc) = remote
        .fetch_visual_document(session_id, &published.visual_id)
        .await
        .expect("current Peer reads visual from newer Serving Server");
    assert_eq!(doc, html.as_bytes());

    // 2. Peer speaking PROTOCOL_FLOOR (older reader): still reads the Session
    // snapshot cleanly with readable prose and compact publication metadata
    // (no raw HTML or still PNG bytes in transcript events).
    let laptop = laptop.restart_speaking(at_floor).await;
    let studio = studio.restart_speaking(PairingProtocol::CURRENT).await;
    let floor_client = laptop.client().await;
    let floor_remote = floor_client.session_commands_for(Outlook::Remote(REMOTE.to_owned()));
    let snapshot = floor_remote
        .read_session(session_id)
        .await
        .expect("older Peer at PROTOCOL_FLOOR reads Session containing published visual");
    assert!(
        snapshot
            .messages
            .iter()
            .any(|m| m.content.contains("[Release cadence](shaman-visual://")),
        "older reader still receives readable Markdown label"
    );
    let snap_json = serde_json::to_string(&snapshot).unwrap();
    assert!(!snap_json.contains("<p>Compat visual</p>"));

    // 3. Serving Server below floor -> refusal names the server to update and
    // never says "version" or "floor".
    let laptop = laptop.restart_speaking(PairingProtocol::CURRENT).await;
    let studio = studio.restart_speaking(too_old).await;
    let current_client = laptop.client().await;
    let current_remote = current_client.session_commands_for(Outlook::Remote(REMOTE.to_owned()));
    let behind = current_remote
        .fetch_visual_still(session_id, &published.visual_id)
        .await
        .expect_err("Server below floor is refused");
    let refusal = behind.downcast_ref::<SessionError>().expect("SessionError");
    assert_eq!(refusal.code, SessionErrorCode::PairingServerBehind);
    assert!(
        refusal.message.contains("update Shaman there"),
        "{}",
        refusal.message
    );
    assert!(plain_reader_words(&refusal.message), "{}", refusal.message);

    laptop.shutdown().await;
    studio.shutdown().await;
}

#[tokio::test]
async fn paired_remote_visual_export_saves_to_viewing_device_and_enforces_read_capability() {
    let mut studio = HostedServer::start(
        "studio-export",
        paired_timings(Some(ControlledVisualRunner::small([
            0x22, 0x77, 0xaa, 0xff,
        ]))),
    )
    .await;
    studio.serve().await;
    let laptop = HostedServer::start("laptop-export", paired_timings(None)).await;

    // Pair with read-only Grant (SessionsRead ONLY — no SessionsOperate!).
    let read_only = PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Routine);
    let invite = studio.invite_granting(read_only).await;
    laptop.redeem(invite, REMOTE).await;

    let studio_workspace = studio.workspace().to_owned();
    let (session_id, handoff, turn) = begin_session_on(&mut studio, &studio_workspace).await;
    let mut mcp = McpClient::handed(&handoff);
    mcp.initialize().await;

    let html = r#"<!DOCTYPE html>
<html>
<head><script src="shaman-lib://chart.js"></script></head>
<body><main id="remote-visual">Remote Chart Data</main></body>
</html>"#;
    let pv = preview_id_of(
        &mcp.call_tool(PREVIEW_VISUAL_TOOL, json!({ "html": html }))
            .await,
    );
    let published = publish_result_of(
        &mcp.call_tool(
            PUBLISH_VISUAL_TOOL,
            json!({
                "preview_id": pv.as_str(),
                "title": "Remote Throughput",
                "description": "Throughput chart authored on Studio and exported onto Laptop.",
            }),
        )
        .await,
    );
    complete_turn_with_published_visual(
        &turn,
        &published,
        &format!("Throughput:\n\n{}", published.markdown_reference),
    )
    .await;

    // 1. Laptop (viewing device) with read-only Grant fetches standalone HTML over the
    //    Pairing proxy and saves it locally on Laptop without writing to Studio's workspace.
    let laptop_client = laptop.client().await;
    let remote = laptop_client.session_commands_for(Outlook::Remote(REMOTE.to_owned()));
    let (mime, export_bytes) = remote
        .fetch_visual_export(session_id, &published.visual_id)
        .await
        .expect("read-only Peer exports standalone HTML over Pairing");
    assert_eq!(mime, "text/html; charset=utf-8");
    let export_html = String::from_utf8(export_bytes).expect("UTF-8 standalone HTML");
    assert!(export_html.contains("sandbox=\"allow-scripts\""));
    assert!(export_html.contains("Remote Chart Data"));
    assert!(export_html.contains("Third-party library license notice: libs/chart.js/LICENSE.md"));
    assert!(!export_html.contains(&session_id.to_string()));

    let viewing_device_dir = tempfile::tempdir().expect("laptop local dir");
    let local_save =
        viewing_device_dir
            .path()
            .join(shaman::protocol::suggested_visual_export_filename(
                &published.title,
            ));
    std::fs::write(&local_save, &export_html).expect("save on viewing device");
    assert!(local_save.is_file());
    assert!(
        !studio_workspace.join("remote-throughput.html").exists(),
        "remote export never writes into Studio's workspace"
    );

    // 2. Revoking SessionsRead denies fetch_visual_export with PeerCapabilityRequired.
    let peer_id = studio.peers().await[0].id.clone();
    studio
        .client()
        .await
        .update_peer(&peer_id, &UpdatePeerRequest::holding([]))
        .await
        .expect("revoke SessionsRead");
    let denied = remote
        .fetch_visual_export(session_id, &published.visual_id)
        .await
        .expect_err("export denied without SessionsRead");
    let refusal = denied.downcast_ref::<SessionError>().expect("SessionError");
    assert_eq!(refusal.code, SessionErrorCode::PeerCapabilityRequired);
    assert_eq!(
        refusal.required_capability,
        Some(PeerCapability::SessionsRead)
    );
    assert!(plain_reader_words(&refusal.message), "{}", refusal.message);

    laptop.shutdown().await;
    studio.shutdown().await;
}

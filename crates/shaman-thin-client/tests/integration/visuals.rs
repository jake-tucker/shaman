//! Reopening published visuals on a thin Client over real Pairings (`#1225`,
//! `#1211`).
//!
//! Pairs a real [`Phone`] (`ThinClient`) with a real in-process
//! [`ServingServer`] running real Broker `preview_visual` + `publish_visual`
//! tools, verifying remote viewing without the creator's filesystem, read
//! capability enforcement, cross-session denial, disconnect and retry through
//! [`Gate`], missing data, bounded visual transfers past picture limits, and
//! bidirectional compatibility down to `PROTOCOL_FLOOR`.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use serde_json::{Value, json};
use shaman::{
    protocol::{
        MAX_PICTURE_BYTES, PREVIEW_VISUAL_TOOL, PROTOCOL_FLOOR, PROTOCOL_VERSION,
        PUBLISH_VISUAL_TOOL, PeerCapability, PreviewId, PreviewReadiness, PublishVisualResult, Way,
    },
    provider::{
        ProviderActivityId, ProviderEvent, ProviderToolCallStatus, ToolCallInput, ToolCallPictures,
    },
    server::PairingProtocol,
    visual_preview::{
        PreviewError, PreviewRenderOutput, PreviewRequest, PreviewViewportRenderOutput,
        VisualPreviewRunner,
    },
};
use shaman_thin_client::{ItemKind, PairingOutcome, VisualFetchError, WorkKind};

use crate::support::{self, Gate, Phone, SCRIPTED, Script, ServingServer};

fn emit_published_turn(
    script: &Script,
    call_id_str: &str,
    published: &PublishVisualResult,
    answer_text: &str,
) {
    let call_id = ProviderActivityId::new(call_id_str);
    let args = json!({ "title": published.title });
    for event in [
        ProviderEvent::ToolCallStarted {
            activity_id: call_id.clone(),
            server: Some("shaman".to_owned()),
            name: PUBLISH_VISUAL_TOOL.to_owned(),
            input: Some(ToolCallInput::of(
                Some("shaman"),
                PUBLISH_VISUAL_TOOL,
                &args,
            )),
            read: None,
        },
        ProviderEvent::ToolCallOutputDelta {
            activity_id: call_id.clone(),
            content: serde_json::to_string(published).expect("encode publish result"),
        },
        ProviderEvent::ToolCallCompleted {
            activity_id: call_id,
            status: ProviderToolCallStatus::Completed,
            omitted_parts: 0,
            pictures: ToolCallPictures::new(),
        },
        ProviderEvent::AgentMessageStarted,
        ProviderEvent::AgentMessageDelta {
            content: answer_text.to_owned(),
        },
        ProviderEvent::AgentMessageCompleted,
        ProviderEvent::TurnCompleted,
    ] {
        script
            .send(Ok(event.into()))
            .expect("scripted Session accepts event");
    }
}

/// Minimal valid 1x1 RGBA PNG image bytes.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0xf8, 0xcf, 0xc0,
    0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

struct ControlledRunner {
    png: Vec<u8>,
}

impl ControlledRunner {
    fn small() -> Arc<Self> {
        Arc::new(Self {
            png: TINY_PNG.to_vec(),
        })
    }

    fn sized(total_bytes: usize) -> Arc<Self> {
        let mut png = TINY_PNG.to_vec();
        assert!(total_bytes >= png.len());
        png.resize(total_bytes, 0x42);
        Arc::new(Self { png })
    }
}

#[async_trait]
impl VisualPreviewRunner for ControlledRunner {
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

fn preview_id_of(structured: &Value) -> PreviewId {
    let raw = structured["preview_id"]
        .as_str()
        .unwrap_or_else(|| panic!("preview_id missing from: {structured}"));
    PreviewId::parse(raw).expect("valid PreviewId")
}

fn publish_result_of(structured: &Value) -> PublishVisualResult {
    serde_json::from_value(structured.clone()).expect("PublishVisualResult")
}

fn plain(words: &str) -> bool {
    let lowered = words.to_lowercase();
    !lowered.contains("version") && !lowered.contains("floor")
}

async fn pair_at(phone: &Phone, server: &ServingServer, addr: std::net::SocketAddr, name: &str) {
    let invite = server.invite(vec![Way::Direct(addr)]).await;
    let outcome = phone
        .window
        .confirm_pairing(invite, name.to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        outcome,
        PairingOutcome::Paired {
            name: name.to_owned()
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn thin_client_reopens_visual_without_creator_filesystem_enforces_isolation_and_recovers_from_disconnect()
 {
    let server =
        ServingServer::start_with_visual_runner("thin-visuals-main", ControlledRunner::small())
            .await;
    let gate = Gate::open(server.serving_address()).await;
    let phone = Phone::new();
    pair_at(&phone, &server, gate.address(), "desk").await;

    let holder = tempfile::tempdir().expect("workspace holder");
    let ws = holder.path().join(SCRIPTED);
    std::fs::create_dir_all(&ws).expect("create workspace");
    let logo_path = ws.join("badge.png");
    let html_path = ws.join("report.html");
    std::fs::write(&logo_path, TINY_PNG).expect("write local PNG");
    std::fs::write(
        &html_path,
        r#"<!doctype html><main><h1>Quarterly report</h1><img src="./badge.png" alt="Badge"></main>"#,
    )
    .expect("write local HTML");

    // Session A publishes a file-backed visual with a local image asset.
    let session_a_id = server.begin(&ws, "Build report visual").await;
    let script_a = server.script().await;
    let mut broker_a = server.broker().await;

    let pv_a = preview_id_of(
        &broker_a
            .call(
                PREVIEW_VISUAL_TOOL,
                json!({ "file_path": html_path.to_string_lossy() }),
            )
            .await,
    );
    let pub_a = publish_result_of(
        &broker_a
            .call(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_a.as_str(),
                    "title": "Quarterly report",
                    "description": "Summary dashboard comparing revenue and latency by quarter.",
                }),
            )
            .await,
    );
    assert_eq!(pub_a.assets.len(), 1);
    let badge_hash = pub_a.assets[0].content_hash.clone();

    // Leave pub_a unplaced in the final message so thin-client also emits ItemKind::Visual.
    emit_published_turn(&script_a, "pub-a", &pub_a, "Here is the quarterly summary.");

    // Session B publishes a separate inline visual without badge.png.
    let _session_b_id = server.begin(&ws, "Other session").await;
    let script_b = server.script().await;
    let mut broker_b = server.broker().await;
    let pv_b = preview_id_of(
        &broker_b
            .call(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<!doctype html><main><p>Session B</p></main>" }),
            )
            .await,
    );
    let pub_b = publish_result_of(
        &broker_b
            .call(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_b.as_str(),
                    "title": "Other chart",
                    "description": "Independent chart published in a separate session.",
                }),
            )
            .await,
    );
    emit_published_turn(&script_b, "pub-b", &pub_b, "Other session answer.");

    // Delete creator's source files on disk before the phone reads anything.
    std::fs::remove_file(&html_path).expect("remove source HTML");
    std::fs::remove_file(&logo_path).expect("remove source PNG");

    let listing = phone
        .listing_until(|listing| listing.active.len() == 2)
        .await;
    let row_a = listing
        .active
        .iter()
        .find(|row| row.session.ends_with(&session_a_id.to_string()))
        .expect("Session A listed");
    let row_b = listing
        .active
        .iter()
        .find(|row| !row.session.ends_with(&session_a_id.to_string()))
        .expect("Session B listed");

    // Open Session A on the phone and verify the conversation preserves the
    // unplaced visual with title + text alternative and zero raw HTML.
    let open_a = phone.open(&row_a.session);
    let conv_a = open_a
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(
                    &item.kind,
                    ItemKind::Visual {
                        preview,
                        message: None,
                        ..
                    } if preview.visual_id == pub_a.visual_id.as_str()
                        && preview.title == "Quarterly report"
                        && preview.description.contains("revenue and latency")
                )
            })
        })
        .await;
    assert!(
        conv_a
            .items
            .iter()
            .all(|item| !format!("{item:?}").contains("<h1>Quarterly report</h1>")),
        "raw HTML stays out of conversation items"
    );

    // Read-only grant (SessionsRead without SessionsOperate) suffices to reopen
    // summary, still, document, and bound asset.
    server.hold(&[PeerCapability::SessionsRead]).await;

    let summary = open_a
        .session
        .visual_summary(pub_a.visual_id.as_str().to_owned())
        .await
        .expect("fetch visual summary over Pairing");
    assert_eq!(summary.title, "Quarterly report");
    assert_eq!(summary.assets.len(), 1);
    assert_eq!(summary.assets[0].content_hash, badge_hash);

    let still = open_a
        .session
        .visual_still(pub_a.visual_id.as_str().to_owned())
        .await
        .expect("fetch visual still over Pairing");
    assert_eq!(still.mime_type, "image/png");
    assert_eq!(still.bytes, TINY_PNG);

    let doc = open_a
        .session
        .visual_document(pub_a.visual_id.as_str().to_owned())
        .await
        .expect("fetch visual document over Pairing");
    assert_eq!(doc.mime_type, "text/html; charset=utf-8");
    let doc_text = String::from_utf8(doc.bytes).expect("UTF-8 HTML");
    assert!(doc_text.contains("<h1>Quarterly report</h1>"));
    assert!(doc_text.contains(&format!("assets/{badge_hash}")));
    assert!(!doc_text.contains("./badge.png"));

    let asset = open_a
        .session
        .visual_asset(pub_a.visual_id.as_str().to_owned(), badge_hash.clone())
        .await
        .expect("fetch bound asset over Pairing");
    assert_eq!(asset.mime_type, "image/png");
    assert_eq!(asset.bytes, TINY_PNG);

    // Cross-session denial: Session B cannot fetch Session A's visual OR asset
    // by visual ID or content hash alone.
    let open_b = phone.open(&row_b.session);
    assert!(matches!(
        open_b
            .session
            .visual_still(pub_a.visual_id.as_str().to_owned())
            .await,
        Err(VisualFetchError::NotFound { .. })
    ));
    assert!(matches!(
        open_b
            .session
            .visual_document(pub_a.visual_id.as_str().to_owned())
            .await,
        Err(VisualFetchError::NotFound { .. })
    ));
    assert!(matches!(
        open_b
            .session
            .visual_asset(pub_a.visual_id.as_str().to_owned(), badge_hash.clone())
            .await,
        Err(VisualFetchError::NotFound { .. })
    ));
    assert!(matches!(
        open_b
            .session
            .visual_asset(pub_b.visual_id.as_str().to_owned(), badge_hash.clone())
            .await,
        Err(VisualFetchError::NotFound { .. })
    ));

    // Capability denial: pausing access refuses reads with Forbidden.
    server.hold(&[]).await;
    let forbidden = open_a
        .session
        .visual_still(pub_a.visual_id.as_str().to_owned())
        .await
        .expect_err("paused phone cannot read visual");
    assert!(
        matches!(&forbidden, VisualFetchError::Forbidden { message } if plain(message)),
        "{forbidden:?}"
    );
    server.hold(&[PeerCapability::SessionsRead]).await;

    // Disconnect and retry: shutting the Gate fails with Unreachable; reopening
    // lets the phone reconnect before retrying.
    gate.shut_now();
    let disconnected = open_a
        .session
        .visual_document(pub_a.visual_id.as_str().to_owned())
        .await
        .expect_err("shut gate fails fetch");
    assert!(
        matches!(&disconnected, VisualFetchError::Unreachable { message } if plain(message)),
        "{disconnected:?}"
    );
    gate.open_now();
    phone
        .core
        .try_again(server.fingerprint())
        .await
        .expect("reconnect after the gate reopens");
    let recovered = open_a
        .session
        .visual_document(pub_a.visual_id.as_str().to_owned())
        .await
        .expect("retry succeeds once gate reopens");
    assert!(String::from_utf8_lossy(&recovered.bytes).contains("<h1>Quarterly report</h1>"));

    // Missing visual ID & deleted session both return NotFound.
    assert!(matches!(
        open_a
            .session
            .visual_still("vis_00000000000000000000000000000000".to_owned())
            .await,
        Err(VisualFetchError::NotFound { .. })
    ));
    server.delete(session_a_id).await;
    assert!(matches!(
        open_a
            .session
            .visual_still(pub_a.visual_id.as_str().to_owned())
            .await,
        Err(VisualFetchError::NotFound { .. })
    ));

    open_a.session.close();
    open_b.session.close();
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thin_client_reads_visual_beyond_picture_limit_and_handles_protocol_compatibility() {
    let beyond_picture = MAX_PICTURE_BYTES + 256 * 1024;
    let preview_config = shaman::visual_preview::VisualPreviewConfig {
        max_tool_image_bytes: 20 * 1024 * 1024,
        max_tool_payload_bytes: 24 * 1024 * 1024,
        ..Default::default()
    };
    let server = ServingServer::start_with_visual_runner_and_config(
        "thin-visuals-bounds-compat",
        ControlledRunner::sized(beyond_picture),
        preview_config,
    )
    .await;
    let phone = Phone::new();
    pair_at(&phone, &server, server.serving_address(), "desk").await;

    let holder = tempfile::tempdir().expect("workspace holder");
    let ws = holder.path().join(SCRIPTED);
    std::fs::create_dir_all(&ws).expect("create workspace");
    let session_id = server.begin(&ws, "Large visual").await;
    let script = server.script().await;
    let mut broker = server.broker().await;

    let pv = preview_id_of(
        &broker
            .call(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<!doctype html><main><p>Dense chart</p></main>" }),
            )
            .await,
    );
    let published = publish_result_of(
        &broker
            .call(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv.as_str(),
                    "title": "Dense chart",
                    "description": "High-resolution chart exceeding the picture limit.",
                }),
            )
            .await,
    );
    emit_published_turn(
        &script,
        "pub-large",
        &published,
        &format!("Result:\n\n{}", published.markdown_reference),
    );

    let listing = phone.listing_until(|l| l.active.len() == 1).await;
    let session_ref = listing.active[0].session.clone();
    assert!(session_ref.ends_with(&session_id.to_string()));
    let open = phone.open(&session_ref);

    // 1. Legitimate visual still past 10 MiB MAX_PICTURE_BYTES succeeds over PairingTransport.
    let still = open
        .session
        .visual_still(published.visual_id.as_str().to_owned())
        .await
        .expect("visual still past picture limit succeeds on thin client");
    assert_eq!(still.mime_type, "image/png");
    assert_eq!(still.bytes.len(), beyond_picture);

    // 2. Newer Serving Server (within floor) still serves visuals cleanly.
    let newer_speaking = PairingProtocol {
        version: PROTOCOL_VERSION + 1,
        floor: PROTOCOL_FLOOR,
    };
    let server = server.restarted_speaking(newer_speaking).await;
    phone
        .core
        .try_again(server.fingerprint())
        .await
        .expect("reconnect to restarted newer compatible Server");
    let doc = open
        .session
        .visual_document(published.visual_id.as_str().to_owned())
        .await
        .expect("visual document works against newer compatible Server");
    assert!(String::from_utf8_lossy(&doc.bytes).contains("<p>Dense chart</p>"));

    // 3. Server too old (below floor) -> Behind naming "update Shaman there" (no "version"/"floor").
    let older = PairingProtocol {
        version: PROTOCOL_FLOOR - 1,
        floor: PROTOCOL_FLOOR - 1,
    };
    let server = server.restarted_speaking(older).await;
    let _ = phone.core.try_again(server.fingerprint()).await;
    let server_behind = open
        .session
        .visual_still(published.visual_id.as_str().to_owned())
        .await
        .expect_err("older Server refused");
    assert!(
        matches!(
            &server_behind,
            VisualFetchError::Behind { message }
                if message.contains("update Shaman there") && plain(message)
        ),
        "{server_behind:?}"
    );

    // 4. Server requiring newer app -> Behind naming "update the app" (no "version"/"floor").
    let newer = PairingProtocol {
        version: PROTOCOL_VERSION + 1,
        floor: PROTOCOL_VERSION + 1,
    };
    let server = server.restarted_speaking(newer).await;
    let _ = phone.core.try_again(server.fingerprint()).await;
    let app_behind = open
        .session
        .visual_still(published.visual_id.as_str().to_owned())
        .await
        .expect_err("app behind refused");
    assert!(
        matches!(
            &app_behind,
            VisualFetchError::Behind { message }
                if message.contains("update the app") && plain(message)
        ),
        "{app_behind:?}"
    );

    // 5. Older thin client at PROTOCOL_FLOOR can still read the Session's
    // conversation cleanly against a current Server without large payloads.
    let server = server.restarted_speaking(PairingProtocol::CURRENT).await;
    let older_phone = Phone::speaking(
        support::timings(),
        PairingProtocol {
            version: PROTOCOL_FLOOR,
            floor: PROTOCOL_FLOOR,
        },
    );
    pair_at(&older_phone, &server, server.serving_address(), "desk").await;
    let older_listing = older_phone.listing_until(|l| l.active.len() == 1).await;
    let older_open = older_phone.open(&older_listing.active[0].session);
    let older_conv = older_open
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(
                    &item.kind,
                    ItemKind::Visual {
                        preview,
                        message: Some(_),
                        ..
                    } if preview.visual_id == published.visual_id.as_str()
                        && preview.title == "Dense chart"
                )
            })
        })
        .await;
    let visual_count = older_conv
        .items
        .iter()
        .filter(|item| matches!(&item.kind, ItemKind::Visual { .. }))
        .count();
    assert_eq!(visual_count, 1, "placed visual is not duplicated");
    assert!(
        older_conv
            .items
            .iter()
            .all(|item| !format!("{item:?}").contains("<p>Dense chart</p>")),
        "older reader never receives raw HTML in conversation items"
    );

    older_open.session.close();
    older_phone.shutdown();
    open.session.close();
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn visual_export_over_pairing_returns_standalone_html_and_enforces_read_capability() {
    let server =
        ServingServer::start_with_visual_runner("thin-visuals-export", ControlledRunner::small())
            .await;
    let gate = Gate::open(server.serving_address()).await;
    let phone = Phone::new();
    pair_at(&phone, &server, gate.address(), "desk").await;

    let holder = tempfile::tempdir().expect("workspace holder");
    let ws = holder.path().join(SCRIPTED);
    std::fs::create_dir_all(&ws).expect("create workspace");

    // Stage a file-backed visual with a local asset, then delete the source
    // directory before export to prove the pairing export is immutable and
    // never reads local filesystem paths or leaks them into the output.
    let source_dir = ws.join("ephemeral-visual-src");
    std::fs::create_dir_all(&source_dir).expect("create source dir");
    let badge_path = source_dir.join("badge.png");
    std::fs::write(&badge_path, TINY_PNG).expect("write local badge");
    let entry_path = source_dir.join("index.html");
    std::fs::write(
        &entry_path,
        "<!doctype html><main><p>Portable chart</p><img src=\"badge.png\" alt=\"badge\"></main>",
    )
    .expect("write local visual entry");

    let session_id = server.begin(&ws, "Build portable chart").await;
    let script = server.script().await;
    let mut broker = server.broker().await;
    let pv = preview_id_of(
        &broker
            .call(
                PREVIEW_VISUAL_TOOL,
                json!({ "file_path": entry_path.to_string_lossy() }),
            )
            .await,
    );
    let published = publish_result_of(
        &broker
            .call(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv.as_str(),
                    "title": "Portable chart",
                    "description": "Chart exported over a pairing for offline sharing on iOS.",
                }),
            )
            .await,
    );
    emit_published_turn(
        &script,
        "pub-export",
        &published,
        &published.markdown_reference,
    );

    // The script and broker use the latest handoff. Publish in A before B can register.
    let session_b_id = server.begin(&ws, "Unrelated session").await;

    // Delete original creator files after publication.
    std::fs::remove_dir_all(&source_dir).expect("delete creator visual source dir");

    let listing = phone.listing_until(|l| l.active.len() == 2).await;
    let session_ref_a = listing
        .active
        .iter()
        .find(|row| row.session.ends_with(&session_id.to_string()))
        .expect("session A listed")
        .session
        .clone();
    let session_ref_b = listing
        .active
        .iter()
        .find(|row| row.session.ends_with(&session_b_id.to_string()))
        .expect("session B listed")
        .session
        .clone();
    let open = phone.open(&session_ref_a);
    let open_b = phone.open(&session_ref_b);
    let _ = open.conversation_until(|items| !items.is_empty()).await;

    let payload = open
        .session
        .visual_export(published.visual_id.as_str().to_owned())
        .await
        .expect("thin client fetches standalone HTML export over Pairing");
    assert_eq!(payload.mime_type, "text/html; charset=utf-8");
    let html = String::from_utf8(payload.bytes).expect("UTF-8 HTML");
    assert!(html.contains("sandbox=\"allow-scripts\""));
    assert!(html.contains("Content-Security-Policy"));
    assert!(html.contains("Portable chart"));
    assert!(
        html.contains("data:image/png;base64,"),
        "captured local asset should be inlined for offline opening"
    );
    assert!(
        !html.contains(&session_id.to_string()),
        "standalone export must not leak Shaman session IDs"
    );
    assert!(
        !html.contains(&server.fingerprint()),
        "standalone export must not leak server pairing credentials or fingerprints"
    );
    assert!(
        !html.contains("ephemeral-visual-src"),
        "standalone export must not leak creator machine filesystem paths"
    );

    // Unknown and cross-session visual IDs -> NotFound.
    let missing = open
        .session
        .visual_export("vis_00000000000000000000000000000000".to_owned())
        .await
        .expect_err("unknown visual export returns NotFound");
    assert!(matches!(missing, VisualFetchError::NotFound { .. }));
    let cross_session = open_b
        .session
        .visual_export(published.visual_id.as_str().to_owned())
        .await
        .expect_err("cross-session visual export returns NotFound");
    assert!(matches!(cross_session, VisualFetchError::NotFound { .. }));

    // Disconnection -> Unreachable; reopening the gate lets retry succeed.
    gate.shut_now();
    let disconnected = open
        .session
        .visual_export(published.visual_id.as_str().to_owned())
        .await
        .expect_err("disconnected visual export returns Unreachable");
    assert!(
        matches!(disconnected, VisualFetchError::Unreachable { .. }),
        "{disconnected:?}"
    );
    gate.open_now();
    phone
        .core
        .try_again(server.fingerprint())
        .await
        .expect("reconnect after the gate reopens");
    let recovered = open
        .session
        .visual_export(published.visual_id.as_str().to_owned())
        .await
        .expect("visual export recovers once connection returns");
    assert!(String::from_utf8_lossy(&recovered.bytes).contains("Portable chart"));

    // Revoking SessionsRead denies visual_export cleanly.
    server.hold(&[]).await;
    let forbidden = open
        .session
        .visual_export(published.visual_id.as_str().to_owned())
        .await
        .expect_err("export refused without SessionsRead");
    assert!(
        matches!(&forbidden, VisualFetchError::Forbidden { message } if plain(message)),
        "{forbidden:?}"
    );

    // Older serving Server (below floor) -> Behind naming "update Shaman there"
    // without saying "version" or "floor".
    let older = PairingProtocol {
        version: PROTOCOL_FLOOR - 1,
        floor: PROTOCOL_FLOOR - 1,
    };
    let server = server.restarted_speaking(older).await;
    let _ = phone.core.try_again(server.fingerprint()).await;
    let server_behind = open
        .session
        .visual_export(published.visual_id.as_str().to_owned())
        .await
        .expect_err("older Server refused for visual_export");
    assert!(
        matches!(
            &server_behind,
            VisualFetchError::Behind { message }
                if message.contains("update Shaman there") && plain(message)
        ),
        "{server_behind:?}"
    );

    open.session.close();
    open_b.session.close();
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn thin_client_streams_inline_visual_placement_settles_unplaced_visuals_and_keeps_turn_work_clean()
 {
    let server = ServingServer::start_with_visual_runner(
        "thin-visuals-streaming",
        ControlledRunner::small(),
    )
    .await;
    let phone = Phone::new();
    pair_at(&phone, &server, server.serving_address(), "desk").await;

    let holder = tempfile::tempdir().expect("workspace holder");
    let ws = holder.path().join(SCRIPTED);
    std::fs::create_dir_all(&ws).expect("create workspace");

    let _session_id = server.begin(&ws, "Stream charts and settle").await;
    let script = server.script().await;
    let mut broker = server.broker().await;

    let pv_placed = preview_id_of(
        &broker
            .call(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<!doctype html><main><p>Placed chart</p></main>" }),
            )
            .await,
    );
    let pub_placed = publish_result_of(
        &broker
            .call(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_placed.as_str(),
                    "title": "Latency by region",
                    "description": "P50 and P95 latency across regions.",
                }),
            )
            .await,
    );
    let pv_unplaced = preview_id_of(
        &broker
            .call(
                PREVIEW_VISUAL_TOOL,
                json!({ "html": "<!doctype html><main><p>Unplaced chart</p></main>" }),
            )
            .await,
    );
    let pub_unplaced = publish_result_of(
        &broker
            .call(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv_unplaced.as_str(),
                    "title": "Error budget",
                    "description": "Unplaced visual preserved outside folded work.",
                }),
            )
            .await,
    );

    let listing = phone.listing_until(|l| l.active.len() == 1).await;
    let open = phone.open(&listing.active[0].session);

    // Emit both publish_visual calls in an active Turn, then stream the answer
    // across multiple chunks starting with an incomplete visual URI.
    for (suffix, published) in [("placed", &pub_placed), ("unplaced", &pub_unplaced)] {
        let call_id = ProviderActivityId::new(format!("pub-{suffix}"));
        let args = json!({ "title": published.title });
        for event in [
            ProviderEvent::ToolCallStarted {
                activity_id: call_id.clone(),
                server: Some("shaman".to_owned()),
                name: PUBLISH_VISUAL_TOOL.to_owned(),
                input: Some(ToolCallInput::of(
                    Some("shaman"),
                    PUBLISH_VISUAL_TOOL,
                    &args,
                )),
                read: None,
            },
            ProviderEvent::ToolCallOutputDelta {
                activity_id: call_id.clone(),
                content: serde_json::to_string(published).expect("encode publish result"),
            },
            ProviderEvent::ToolCallCompleted {
                activity_id: call_id,
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 0,
                pictures: ToolCallPictures::new(),
            },
        ] {
            script
                .send(Ok(event.into()))
                .expect("scripted Session accepts tool event");
        }
    }

    // Stream an intermediate chunk with a partial URI: must NOT place yet.
    let partial_prefix = &pub_placed.markdown_reference[..pub_placed.markdown_reference.len() - 6];
    script
        .send(Ok(ProviderEvent::AgentMessageStarted.into()))
        .expect("start streaming message");
    script
        .send(Ok(ProviderEvent::AgentMessageDelta {
            content: format!("Summary:\n\n{partial_prefix}"),
        }
        .into()))
        .expect("stream partial URI");
    let streaming_partial = open
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(
                    &item.kind,
                    ItemKind::AgentBlock { markdown, .. } if markdown.contains("Summary:")
                )
            })
        })
        .await;
    assert!(
        !streaming_partial
            .items
            .iter()
            .any(|item| matches!(&item.kind, ItemKind::Visual { .. })),
        "partial streaming URI must not place a visual prematurely"
    );

    // Complete the link and append an unresolved foreign visual reference while
    // the Turn is still active.
    let remainder = &pub_placed.markdown_reference[pub_placed.markdown_reference.len() - 6..];
    script
        .send(Ok(ProviderEvent::AgentMessageDelta {
            content: format!(
                "{remainder}\n\n[Missing foreign visual](shaman-visual://vis_ffffffffffffffffffffffffffffffff)\n\nClosing notes."
            ),
        }
        .into()))
        .expect("stream completed link");
    let streaming_placed = open
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(
                    &item.kind,
                    ItemKind::Visual {
                        preview,
                        message: Some(_),
                        ..
                    } if preview.visual_id == pub_placed.visual_id.as_str()
                )
            })
        })
        .await;
    let placed_item_id = streaming_placed
        .items
        .iter()
        .find_map(|item| match &item.kind {
            ItemKind::Visual {
                preview,
                message: Some(_),
                ..
            } if preview.visual_id == pub_placed.visual_id.as_str() => Some(item.id.clone()),
            _ => None,
        })
        .expect("placed visual id");
    assert!(
        !streaming_placed.items.iter().any(|item| matches!(
            &item.kind,
            ItemKind::Visual { preview, .. }
                if preview.visual_id == pub_unplaced.visual_id.as_str()
        )),
        "unplaced visual stays hidden until the Turn settles"
    );
    assert!(
        streaming_placed.items.iter().any(|item| matches!(
            &item.kind,
            ItemKind::AgentBlock { markdown, .. }
                if markdown == "Missing foreign visual" && !markdown.contains("shaman-visual:")
        )),
        "unresolved visual reference renders as plain readable label"
    );

    // Settle the Turn: placed visual keeps its exact item id, unplaced visual
    // appears outside the folded Turn card, and there are zero duplicates.
    script
        .send(Ok(ProviderEvent::AgentMessageCompleted.into()))
        .expect("complete message");
    script
        .send(Ok(ProviderEvent::TurnCompleted.into()))
        .expect("complete turn");
    let settled = open
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(
                    &item.kind,
                    ItemKind::Visual {
                        preview,
                        message: None,
                        ..
                    } if preview.visual_id == pub_unplaced.visual_id.as_str()
                )
            })
        })
        .await;
    let settled_visuals: Vec<(&str, &str, bool)> = settled
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Visual {
                preview, message, ..
            } => Some((
                item.id.as_str(),
                preview.visual_id.as_str(),
                message.is_some(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        settled_visuals,
        vec![
            (placed_item_id.as_str(), pub_placed.visual_id.as_str(), true),
            (settled_visuals[1].0, pub_unplaced.visual_id.as_str(), false),
        ],
        "placed visual stays inline with stable id and unplaced visual settles once outside folded work"
    );

    // Turn work stays clean: shows publish_visual rows without duplicating the
    // final answer or injecting raw HTML.
    let turn_work_id = settled
        .items
        .iter()
        .find_map(|item| match &item.kind {
            ItemKind::Turn { card } => Some(card.work.clone()),
            _ => None,
        })
        .expect("turn card present");
    let work = open.work(&turn_work_id);
    let turn_work = work.until(|work| work.items.len() >= 2).await;
    assert_eq!(turn_work.items.len(), 2);
    assert!(
        turn_work
            .items
            .iter()
            .all(|item| matches!(&item.kind, WorkKind::Row { .. })),
        "Turn work stays clean with only the publish_visual tool rows"
    );

    open.session.close();
    phone.shutdown();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn visual_document_bundle_and_device_visual_display_setting_work_over_pairing_and_persist() {
    use shaman_thin_client::VisualDisplay;

    let server = ServingServer::start_with_visual_runner(
        "thin-visuals-bundle-and-display",
        ControlledRunner::small(),
    )
    .await;

    let phone = Phone::new();
    pair_at(&phone, &server, server.serving_address(), "desk").await;

    // Default display mode is Interactive; changing it updates listeners and persists across relaunch.
    let initial = phone.device().await;
    assert_eq!(initial.visual_display.selected, VisualDisplay::Interactive);

    phone
        .core
        .set_visual_display(VisualDisplay::OnDemand)
        .await
        .expect("persist on_demand display mode");
    let updated = phone.device().await;
    assert_eq!(updated.visual_display.selected, VisualDisplay::OnDemand);

    // Publish an interactive visual referencing a local asset, then delete source files.
    let holder = tempfile::tempdir().expect("workspace holder");
    let ws = holder.path().join(SCRIPTED);
    std::fs::create_dir_all(&ws).expect("create workspace");
    let badge_path = ws.join("logo.png");
    let html_path = ws.join("interactive.html");
    std::fs::write(&badge_path, TINY_PNG).expect("write PNG");
    std::fs::write(
        &html_path,
        r#"<!doctype html><main><button id="inc">Count</button><img src="./logo.png" alt="Logo"></main>"#,
    )
    .expect("write HTML");

    let _session_id = server.begin(&ws, "Interactive visual bundle").await;
    let script = server.script().await;
    let mut broker = server.broker().await;
    let pv = preview_id_of(
        &broker
            .call(
                PREVIEW_VISUAL_TOOL,
                json!({ "file_path": html_path.to_string_lossy() }),
            )
            .await,
    );
    let published = publish_result_of(
        &broker
            .call(
                PUBLISH_VISUAL_TOOL,
                json!({
                    "preview_id": pv.as_str(),
                    "title": "Interactive counter",
                    "description": "Counter visual with captured asset.",
                }),
            )
            .await,
    );
    emit_published_turn(
        &script,
        "pub-bundle",
        &published,
        &published.markdown_reference,
    );
    std::fs::remove_file(&html_path).expect("delete creator HTML");
    std::fs::remove_file(&badge_path).expect("delete creator PNG");

    let listing = phone.listing_until(|l| l.active.len() == 1).await;
    let open = phone.open(&listing.active[0].session);
    let _ = open.conversation_until(|items| !items.is_empty()).await;

    let bundle = open
        .session
        .visual_document_bundle(published.visual_id.as_str().to_owned())
        .await
        .expect("fetch immutable HTML + bound asset bundle over Pairing");
    let html_str = String::from_utf8(bundle.html).expect("UTF-8 HTML");
    assert!(html_str.contains("id=\"inc\""));
    assert_eq!(bundle.assets.len(), 1);
    assert_eq!(bundle.assets[0].bytes, TINY_PNG);

    // Revoking SessionsRead denies document bundle fetches.
    server.hold(&[]).await;
    let denied = open
        .session
        .visual_document_bundle(published.visual_id.as_str().to_owned())
        .await
        .expect_err("bundle denied without SessionsRead");
    assert!(matches!(denied, VisualFetchError::Forbidden { .. }));

    open.session.close();

    // Relaunching ThinClient from the same core directory keeps visual_display = OnDemand.
    let reopened = phone.relaunched();
    let persisted = reopened.device().await;
    assert_eq!(persisted.visual_display.selected, VisualDisplay::OnDemand);
    reopened.shutdown();
    server.shutdown().await;
}

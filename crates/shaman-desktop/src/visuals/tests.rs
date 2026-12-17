use std::sync::Arc;

use rune::{Key, KeyEvent, Mods, PopupEntry, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::SessionEvent;
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_model::transcript::UnitKey;
use shaman_client_model::visuals::{
    VisualDocumentBundle, VisualDocumentFailure, VisualDocumentRequest, VisualExportBytes,
    VisualExportFailure, VisualExportRequest, VisualStillBytes, VisualStillFailure,
    VisualStillRequest,
};
use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, BROKER_SERVER_NAME, GroupPosture, MessageRole,
    MessageStatus, Outlook, PUBLISH_VISUAL_TOOL, PublishVisualResult, SessionChange,
    SessionReference, SessionRevision, SessionUpdate, TextSelectionPlainText, ToolCallVisibility,
    TranscriptItem, TurnId, TurnStatus, VisualId, VisualMeasurements,
};

use super::{
    VIEWER_CLOSE_KEY, VIEWER_COPY_SOURCE_KEY, VIEWER_DESCRIPTION_KEY, VIEWER_ERROR_KEY,
    VIEWER_IMAGE_KEY, VIEWER_RETRY_KEY, VIEWER_SAVE_HTML_KEY, VIEWER_SCRIM_KEY,
    VIEWER_SOURCE_ERROR_KEY, VIEWER_SOURCE_KEY, VIEWER_SOURCE_RETRY_KEY, VIEWER_STATUS_KEY,
    VIEWER_TITLE_KEY, VIEWER_VIEW_SOURCE_KEY, inline_card_key, inline_description_key,
    inline_expand_key, inline_more_key, inline_preview_key, inline_retry_key, inline_title_key,
    open_button_key, segment_key, unresolved_card_key,
};
use crate::fixtures;
use crate::pictures::assets::solid_png;
use crate::run::Ask;
use crate::testing::{
    Opened, asked, element, find, hand, land, pose, press, running, settings_as, text_of, within,
};
use crate::transcript::{line_key, marker_key, opened_key};
use crate::window::Window;

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(1.0);
    }
}

fn sample_published() -> PublishVisualResult {
    let visual_id = VisualId::parse("vis_0123456789abcdef0123456789abcdef").unwrap();
    PublishVisualResult {
        visual_id: visual_id.clone(),
        title: "Build latency".to_owned(),
        description: "Bar chart comparing p50 and p95 build durations across releases.".to_owned(),
        markdown_reference: visual_id.markdown_reference("Build latency"),
        measurements: VisualMeasurements {
            viewport_width: 760,
            content_width: 760,
            content_height: 420,
            captured_height: 420,
            truncated: false,
            horizontal_overflow: false,
        },
        document_bytes: 2_048,
        still_bytes: 16_384,
        assets: vec![],
    }
}

fn open_with_published_activity(
    turn_status: TurnStatus,
) -> (
    Opened,
    Replies,
    SessionReference,
    ActivityId,
    PublishVisualResult,
) {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.transcript.groups = GroupPosture::Off;
        }),
    );
    asked(&mut replies);

    let published = sample_published();
    let activity_id = ActivityId::new();
    let output_json = r#"{"visual_id":"vis_0123456789abcdef0123456789abcdef","title":"Build latency","description":"Bar chart comparing p50 and p95 build durations across releases.","markdown_reference":"[Build latency](shaman-visual://vis_0123456789abcdef0123456789abcdef)","measurements":{"viewport_width":760,"content_width":760,"content_height":420,"captured_height":420},"document_bytes":2048,"still_bytes":16384}"#;
    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Visual session");
    let turn = fixtures::turn(turn_status);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let activity = Activity::ToolCall {
        id: activity_id,
        turn_id,
        status: ActivityStatus::Completed,
        name: PUBLISH_VISUAL_TOOL.to_owned(),
        server: Some(BROKER_SERVER_NAME.to_owned()),
        input: "{\"preview_id\":\"pv_test\",\"title\":\"Build latency\"}".to_owned(),
        input_truncated: false,
        output: output_json.to_owned(),
        output_truncated: false,
        omitted_parts: 0,
        read: None,
        pictures: Vec::new(),
        progress: None,
    };
    snapshot.activities.push(activity);
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    let listed = fixtures::listed(&session, "Visual session");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);
    asked(&mut replies);
    (opened, replies, session_ref, activity_id, published)
}

fn visual_fetches(replies: &mut Replies) -> Vec<(VisualStillRequest, SessionReference, VisualId)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualStill {
                request,
                session,
                visual_id,
            }) => Some((request, session, visual_id)),
            _ => None,
        })
        .collect()
}

#[test]
fn compact_publication_activity_expands_metadata_and_opens_still_on_demand() {
    let (mut opened, mut replies, session_ref, activity_id, published) =
        open_with_published_activity(TurnStatus::Active);
    let unit = UnitKey::Activity(activity_id).to_string();

    // Compact row shows the title and accessible "Open visual" button; nothing fetched yet.
    let line = element(&opened.rt, &line_key(&unit));
    assert!(
        line.label
            .as_deref()
            .is_some_and(|label| label.contains("Publish visual · Build latency")),
        "compact publication label: {:?}",
        line.label
    );
    let open_key = open_button_key(&unit);
    let open_btn = element(&opened.rt, &open_key);
    assert_eq!(open_btn.role, "button");
    assert_eq!(
        open_btn.label.as_deref(),
        Some("Open visual: Build latency")
    );
    assert!(
        visual_fetches(&mut replies).is_empty(),
        "still preview is fetched strictly on demand"
    );

    // Expanding the activity line shows formatted details without raw HTML or PNG bytes.
    press(&mut opened.rt, &line_key(&unit));
    settle(&mut opened.rt);
    let detail_text = text_of(&opened.rt, &format!("{}-text", opened_key(&unit)));
    assert!(
        detail_text.contains("Title: Build latency"),
        "{detail_text}"
    );
    assert!(
        detail_text.contains("Description: Bar chart comparing p50 and p95 build durations"),
        "{detail_text}"
    );
    assert!(
        detail_text.contains("shaman-visual://vis_0123456789abcdef0123456789abcdef"),
        "{detail_text}"
    );

    // Pressing "Open visual" opens the full-window viewer and requests the still on demand.
    press(&mut opened.rt, &open_key);
    settle(&mut opened.rt);
    assert!(opened.rt.state.visual_viewer_open());
    assert!(find(&opened.rt, VIEWER_SCRIM_KEY).is_some());
    assert_eq!(text_of(&opened.rt, VIEWER_TITLE_KEY), "Build latency");
    assert!(
        text_of(&opened.rt, VIEWER_DESCRIPTION_KEY)
            .contains("Bar chart comparing p50 and p95 build durations")
    );
    assert!(
        element(&opened.rt, VIEWER_IMAGE_KEY).busy,
        "loading state before still bytes arrive"
    );

    let requests = visual_fetches(&mut replies);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1, session_ref);
    assert_eq!(requests[0].2, published.visual_id);

    // Delivering the PNG transitions the viewer to the decoded still image.
    let png = solid_png(760, 420, [0x24, 0x5c, 0x99]);
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: requests[0].0,
            result: Ok(VisualStillBytes(Arc::from(png))),
        },
    );
    opened.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut opened.rt);

    let image = element(&opened.rt, VIEWER_IMAGE_KEY);
    assert_eq!(image.role, "image");
    assert!(!image.busy);
    let image_label = image.label.as_deref().unwrap_or("");
    assert!(image_label.contains("Build latency"), "{image_label}");
    assert!(
        image_label.contains("Bar chart comparing p50 and p95"),
        "{image_label}"
    );

    // Closing via the close button dismisses the viewer cleanly.
    press(&mut opened.rt, VIEWER_CLOSE_KEY);
    settle(&mut opened.rt);
    assert!(!opened.rt.state.visual_viewer_open());
    assert!(find(&opened.rt, VIEWER_SCRIM_KEY).is_none());
}

#[test]
fn failed_visual_still_fetch_preserves_description_and_retries_on_demand() {
    let (mut opened, mut replies, session_ref, activity_id, published) =
        open_with_published_activity(TurnStatus::Active);
    let unit = UnitKey::Activity(activity_id).to_string();
    let open_key = open_button_key(&unit);

    press(&mut opened.rt, &open_key);
    settle(&mut opened.rt);
    let requests = visual_fetches(&mut replies);
    assert_eq!(requests.len(), 1);

    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: requests[0].0,
            result: Err(VisualStillFailure::Unanswered),
        },
    );
    settle(&mut opened.rt);

    assert!(
        text_of(&opened.rt, VIEWER_ERROR_KEY).contains("Could not reach the server"),
        "failure reason shown"
    );
    assert!(
        text_of(&opened.rt, VIEWER_DESCRIPTION_KEY)
            .contains("Bar chart comparing p50 and p95 build durations"),
        "meaningful text alternative stays visible on failure"
    );
    assert!(find(&opened.rt, VIEWER_RETRY_KEY).is_some());

    // Pressing "Try again" dispatches a fresh fetch.
    press(&mut opened.rt, VIEWER_RETRY_KEY);
    settle(&mut opened.rt);
    let retried = visual_fetches(&mut replies);
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].1, session_ref);
    assert_eq!(retried[0].2, published.visual_id);
    assert_ne!(retried[0].0, requests[0].0);
}

#[test]
fn visual_viewer_debug_scene_draws_ready_still_and_metadata() {
    let mut opened = crate::testing::opened();
    pose(&mut opened.rt, "visual-viewer");
    settle(&mut opened.rt);
    assert!(opened.rt.state.visual_viewer_open());
    assert_eq!(
        text_of(&opened.rt, VIEWER_TITLE_KEY),
        "Build latency comparison"
    );
    assert!(
        text_of(&opened.rt, VIEWER_DESCRIPTION_KEY)
            .contains("Bar chart comparing p50 and p95 build times")
    );
    let image = element(&opened.rt, VIEWER_IMAGE_KEY);
    assert_eq!(image.role, "image");
    assert!(!image.busy);
}

#[test]
fn escape_dismisses_visual_viewer_via_semantic_command() {
    let (mut opened, mut replies, _session_ref, activity_id, _published) =
        open_with_published_activity(TurnStatus::Active);
    let unit = UnitKey::Activity(activity_id).to_string();
    let open_key = open_button_key(&unit);

    press(&mut opened.rt, &open_key);
    settle(&mut opened.rt);
    assert!(opened.rt.state.visual_viewer_open());
    assert_eq!(visual_fetches(&mut replies).len(), 1);

    opened.rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut opened.rt);
    assert!(
        !opened.rt.state.visual_viewer_open(),
        "Esc dismisses the visual viewer through VisualViewerClose"
    );
    assert!(find(&opened.rt, VIEWER_SCRIM_KEY).is_none());
}

#[test]
fn rename_origins_rekeys_cached_stills_in_flight_fetches_and_open_viewer() {
    use super::{VisualKey, VisualStore, VisualViewer};
    use crate::pictures::PictureState;
    use shaman_client_model::remotes::RemoteRenamed;
    use shaman_protocol::SessionId;

    let session_id = SessionId::new();
    let old_session = SessionReference::new(Outlook::Remote("workstation".to_owned()), session_id);
    let new_session = SessionReference::new(Outlook::Remote("build-box".to_owned()), session_id);

    let cached_id = VisualId::parse("vis_11111111111111111111111111111111").unwrap();
    let in_flight_id = VisualId::parse("vis_22222222222222222222222222222222").unwrap();
    let failed_id = VisualId::parse("vis_33333333333333333333333333333333").unwrap();

    let mut store = VisualStore::new();
    // 1. Seed one ready cached still under the old Remote name.
    let png = solid_png(64, 48, [0x12, 0x34, 0x56]);
    store.seed_ready(old_session.clone(), cached_id.clone(), png.clone());
    // 2. Start one in-flight still fetch under the old Remote name.
    let ask = store
        .ensure_fetched(VisualKey {
            session: old_session.clone(),
            visual_id: in_flight_id.clone(),
        })
        .expect("dispatches initial fetch");
    let Ask::Runtime(RuntimeRequest::FetchVisualStill { request, .. }) = ask else {
        panic!("expected FetchVisualStill ask");
    };
    // 3. Record one failed fetch under the old Remote name.
    let fail_ask = store
        .ensure_fetched(VisualKey {
            session: old_session.clone(),
            visual_id: failed_id.clone(),
        })
        .expect("dispatches failed fetch");
    let Ask::Runtime(RuntimeRequest::FetchVisualStill {
        request: fail_req, ..
    }) = fail_ask
    else {
        panic!("expected FetchVisualStill ask");
    };
    assert!(store.finish_fetch(fail_req, Err(VisualStillFailure::Unanswered)));
    // 4. Open viewer on the old Remote name.
    store.viewer = Some(VisualViewer {
        session: old_session.clone(),
        visual: sample_published(),
        show_source: false,
        status: None,
        returns_to: None,
    });

    // Rename the Remote and verify every structure is re-keyed.
    let renames = RemoteRenames::from_renamed(&[RemoteRenamed {
        from: "workstation".to_owned(),
        to: "build-box".to_owned(),
    }]);
    store.rename_origins(&renames);

    assert_eq!(
        store.viewer.as_ref().map(|v| &v.session),
        Some(&new_session),
        "open viewer session is re-keyed"
    );
    let new_cached_key = VisualKey {
        session: new_session.clone(),
        visual_id: cached_id,
    };
    assert!(
        matches!(store.state_of(&new_cached_key), PictureState::Ready(_)),
        "cached still remains ready under renamed origin"
    );
    assert!(
        store.ensure_fetched(new_cached_key).is_none(),
        "already-cached still does not re-fetch after rename"
    );

    let new_failed_key = VisualKey {
        session: new_session.clone(),
        visual_id: failed_id,
    };
    assert!(
        store
            .failure_message(&new_failed_key)
            .is_some_and(|msg| msg.contains("Could not reach the server")),
        "recorded failure message is re-keyed"
    );

    // Landing the in-flight request started before the rename populates the new origin key.
    assert!(store.finish_fetch(request, Ok(VisualStillBytes(Arc::from(png)))));
    store.wait_all_decoded();
    let new_in_flight_key = VisualKey {
        session: new_session,
        visual_id: in_flight_id,
    };
    assert!(
        matches!(store.state_of(&new_in_flight_key), PictureState::Ready(_)),
        "in-flight still lands under renamed origin"
    );
}

fn push_published_visual(
    snapshot: &mut shaman_protocol::SessionSnapshot,
    turn_id: TurnId,
    visual_id: &str,
    title: &str,
    description: &str,
) -> (ActivityId, VisualId) {
    let id = VisualId::parse(visual_id).unwrap();
    let output = format!(
        concat!(
            "{{\"visual_id\":\"{id}\",\"title\":\"{title}\",",
            "\"description\":\"{description}\",",
            "\"markdown_reference\":\"[{title}](shaman-visual://{id})\",",
            "\"measurements\":{{\"viewport_width\":760,\"content_width\":760,",
            "\"content_height\":320,\"captured_height\":320}},",
            "\"document_bytes\":2048,\"still_bytes\":16384}}"
        ),
        id = id,
        title = title,
        description = description,
    );
    let activity = Activity::ToolCall {
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        name: PUBLISH_VISUAL_TOOL.to_owned(),
        server: Some(BROKER_SERVER_NAME.to_owned()),
        input: format!("{{\"title\":\"{title}\"}}"),
        input_truncated: false,
        output,
        output_truncated: false,
        omitted_parts: 0,
        read: None,
        pictures: Vec::new(),
        progress: None,
    };
    let activity_id = fixtures::act(snapshot, activity);
    (activity_id, id)
}

#[test]
fn streaming_partial_link_resolves_in_place_once_complete_and_opens_viewer() {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.transcript.groups = GroupPosture::Off;
        }),
    );
    asked(&mut replies);

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Streaming visual");
    let turn = fixtures::turn(TurnStatus::Active);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let (pub_activity, vis_id) = push_published_visual(
        &mut snapshot,
        turn_id,
        "vis_0123456789abcdef0123456789abcdef",
        "Build latency",
        "Bar chart comparing p50 and p95 build durations across releases.",
    );
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        "Before paragraph.\n\n[Build latency](shaman-visual://vis_01234567",
    );
    let msg_unit = UnitKey::Message(msg_id).to_string();
    let pub_unit = UnitKey::Activity(pub_activity).to_string();

    let listed = fixtures::listed(&session, "Streaming visual");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);

    // Partial link: no inline card yet, no auto-fetch yet, compact publication row stays openable.
    let card_key = inline_card_key(&msg_unit, 0);
    assert!(
        find(&opened.rt, &card_key).is_none(),
        "partial streaming link must not render a visual card"
    );
    assert!(
        find(&opened.rt, &open_button_key(&pub_unit)).is_some(),
        "compact publication activity stays manually openable while streaming"
    );
    assert!(
        visual_fetches(&mut replies).is_empty(),
        "no fetch before a complete visual reference arrives"
    );

    // Complete the link in the streaming Agent Message.
    hand(
        &mut opened.rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(2),
            changes: vec![SessionChange::MessageContentAppended {
                message_id: msg_id,
                content: "89abcdef0123456789abcdef)\n\nAfter paragraph.".to_owned(),
            }],
        })),
    );
    settle(&mut opened.rt);

    // Visual resolves in place between paragraphs and fetches its still on demand.
    assert!(find(&opened.rt, &card_key).is_some());
    assert_eq!(
        text_of(&opened.rt, &inline_title_key(&card_key)),
        "Build latency"
    );
    assert!(
        text_of(&opened.rt, &inline_description_key(&card_key))
            .contains("Bar chart comparing p50 and p95")
    );
    let expand_key = inline_expand_key(&msg_unit, 0);
    let expand_btn = element(&opened.rt, &expand_key);
    assert_eq!(expand_btn.role, "button");
    assert_eq!(
        expand_btn.label.as_deref(),
        Some("Expand visual: Build latency")
    );

    let fetches = visual_fetches(&mut replies);
    assert_eq!(fetches.len(), 1);
    assert_eq!(fetches[0].1, session_ref);
    assert_eq!(fetches[0].2, vis_id);

    // Fail the inline fetch first and verify the inline "Try again" control's role/label and retry path.
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: fetches[0].0,
            result: Err(VisualStillFailure::Unanswered),
        },
    );
    settle(&mut opened.rt);
    let retry_key = inline_retry_key(&card_key);
    let retry_btn = element(&opened.rt, &retry_key);
    assert_eq!(retry_btn.role, "button");
    assert_eq!(retry_btn.label.as_deref(), Some("Try again"));

    press(&mut opened.rt, &retry_key);
    settle(&mut opened.rt);
    let retried = visual_fetches(&mut replies);
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].1, session_ref);
    assert_eq!(retried[0].2, vis_id);
    assert_ne!(retried[0].0, fetches[0].0);

    // Deliver the PNG on the retried fetch and verify the inline still renders ready, then Expand opens the viewer.
    let png = solid_png(760, 320, [0x24, 0x5c, 0x99]);
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: retried[0].0,
            result: Ok(VisualStillBytes(Arc::from(png))),
        },
    );
    opened.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut opened.rt);
    let preview = element(&opened.rt, &inline_preview_key(&card_key));
    assert_eq!(preview.role, "image");
    assert!(!preview.busy);

    press(&mut opened.rt, &expand_key);
    settle(&mut opened.rt);
    assert!(opened.rt.state.visual_viewer_open());
    assert_eq!(text_of(&opened.rt, VIEWER_TITLE_KEY), "Build latency");
}

#[test]
fn foreign_unresolved_labels_and_raw_html_never_fetch_or_open_external_links() {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    asked(&mut replies);

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Security & reuse");
    let turn1 = fixtures::turn(TurnStatus::Completed);
    let t1 = turn1.id;
    snapshot.turns.push(turn1);
    let (_, vis_a) = push_published_visual(
        &mut snapshot,
        t1,
        "vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "Own chart",
        "Summary of own session latency measurements.",
    );
    let msg1 = fixtures::say(
        &mut snapshot,
        t1,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Turn 1:\n\n[Own chart](shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)",
    );

    let turn2 = fixtures::turn(TurnStatus::Completed);
    let t2 = turn2.id;
    snapshot.turns.push(turn2);
    let msg2 = fixtures::say(
        &mut snapshot,
        t2,
        MessageRole::Agent,
        MessageStatus::Completed,
        concat!(
            "Reused chart:\n\n",
            "[Own chart revisited](shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)\n\n",
            "[Foreign secret](shaman-visual://vis_ffffffffffffffffffffffffffffffff)\n\n",
            "<div class=\"evil\"><script>alert(1)</script></div>\n\n",
            "<a href=\"shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\">Raw HTML link</a>"
        ),
    );

    let listed = fixtures::listed(&session, "Security & reuse");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);

    let msg1_unit = UnitKey::Message(msg1).to_string();
    let msg2_unit = UnitKey::Message(msg2).to_string();
    assert!(find(&opened.rt, &inline_card_key(&msg1_unit, 0)).is_some());
    assert!(find(&opened.rt, &inline_card_key(&msg2_unit, 0)).is_some());
    assert_eq!(
        text_of(
            &opened.rt,
            &inline_title_key(&inline_card_key(&msg2_unit, 0))
        ),
        "Own chart revisited"
    );
    let reused_expand = element(&opened.rt, &inline_expand_key(&msg2_unit, 0));
    assert_eq!(reused_expand.role, "button");
    assert_eq!(
        reused_expand.label.as_deref(),
        Some("Expand visual: Own chart revisited")
    );
    // Raw HTML never becomes a second visual card.
    assert!(find(&opened.rt, &inline_card_key(&msg2_unit, 1)).is_none());

    // Foreign reference renders as a readable unresolved label and never triggers a fetch.
    let unresolved_key = unresolved_card_key(&msg2_unit, 0);
    let unresolved_el = element(&opened.rt, &unresolved_key);
    assert_eq!(unresolved_el.role, "group");
    assert_eq!(
        unresolved_el.label.as_deref(),
        Some("Foreign secret: visual unavailable")
    );
    assert_eq!(
        text_of(&opened.rt, &inline_title_key(&unresolved_key)),
        "Foreign secret"
    );

    let fetches = visual_fetches(&mut replies);
    assert_eq!(
        fetches.len(),
        1,
        "only the session's own visual is ever fetched (deduplicated across reuse)"
    );
    assert_eq!(fetches[0].2, vis_a);

    // Clicking any foreign shaman-visual URI never reaches OS link opening.
    opened.rt.update(|window, tx| {
        window.open_markdown_link("shaman-visual://vis_ffffffffffffffffffffffffffffffff", tx);
    });
    assert!(
        opened.recorded.opened.borrow().is_empty(),
        "shaman-visual URIs must never open in the system browser"
    );
    assert!(!opened.rt.state.visual_viewer_open());
}

#[test]
fn settled_turn_folding_superseded_work_hidden_tool_calls_and_replay_preserve_unplaced_visuals() {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    asked(&mut replies);

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Unplaced visuals");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Compare builds",
    );
    let (pub_a, vis_a) = push_published_visual(
        &mut snapshot,
        turn_id,
        "vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "First chart",
        "First chart comparing baseline and candidate latency.",
    );
    let (pub_b, vis_b) = push_published_visual(
        &mut snapshot,
        turn_id,
        "vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "Second chart",
        "Second chart showing memory footprint reduction.",
    );
    // Intermediate + superseded messages reference vis_a, while the actual final answer places vis_b only.
    let interim_msg = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Intermediate [First chart](shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)",
    );
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Superseded,
        "Superseded [First chart](shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)",
    );
    let final_msg = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Final answer:\n\n[Second chart](shaman-visual://vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb)",
    );

    let listed = fixtures::listed(&session, "Unplaced visuals");
    opened.rt.update({
        let reference = session_ref.clone();
        let listed = listed.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(&mut opened.rt);

    let final_unit = UnitKey::Message(final_msg).to_string();
    let interim_unit = UnitKey::Message(interim_msg).to_string();
    let fold_marker = marker_key(&UnitKey::TurnFold(turn_id).to_string());
    let unplaced_a_unit = UnitKey::UnplacedVisual(pub_a).to_string();
    let unplaced_b_unit = UnitKey::UnplacedVisual(pub_b).to_string();

    // vis_b is placed in the final answer (no duplicate fallback), vis_a is preserved below it,
    // and the actual final agent message prose stays intact.
    assert!(
        text_of(&opened.rt, &segment_key(&final_unit, 0)).contains("Final answer:"),
        "actual final agent message prose must stay intact"
    );
    assert!(find(&opened.rt, &inline_card_key(&final_unit, 0)).is_some());
    assert!(find(&opened.rt, &unplaced_a_unit).is_some());
    assert!(
        find(&opened.rt, &unplaced_b_unit).is_none(),
        "already-placed vis_b must not produce a duplicate fallback row"
    );
    let initial_fetches: Vec<VisualId> = visual_fetches(&mut replies)
        .into_iter()
        .map(|(_, _, id)| id)
        .collect();
    assert_eq!(initial_fetches.len(), 2);
    assert!(initial_fetches.contains(&vis_a));
    assert!(initial_fetches.contains(&vis_b));

    // Expanding the Turn Fold discloses the interim message placing vis_a inline,
    // so the unplaced fallback row for vis_a is suppressed (no duplicate).
    opened.rt.update({
        let viewport = crate::transcript::viewport_key(&session_ref);
        let target = UnitKey::TurnFold(turn_id).to_string();
        move |_, tx| {
            tx.scroll_into_view_in(viewport, target);
        }
    });
    settle(&mut opened.rt);
    press(&mut opened.rt, &fold_marker);
    settle(&mut opened.rt);
    assert!(
        find(&opened.rt, &inline_card_key(&interim_unit, 0)).is_some(),
        "disclosed interim message renders vis_a inline"
    );
    assert!(
        find(&opened.rt, &unplaced_a_unit).is_none(),
        "opening the turn fold must suppress the duplicate unplaced fallback for vis_a"
    );

    // Collapsing the Turn Fold restores the unplaced fallback row for vis_a.
    press(&mut opened.rt, &fold_marker);
    settle(&mut opened.rt);
    assert!(find(&opened.rt, &unplaced_a_unit).is_some());

    // Hiding Tool Calls keeps both the final answer's placed visual and the unplaced fallback visible.
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.transcript.tool_call_visibility = ToolCallVisibility::Hidden;
        }),
    );
    settle(&mut opened.rt);
    assert!(find(&opened.rt, &inline_card_key(&final_unit, 0)).is_some());
    assert!(find(&opened.rt, &unplaced_a_unit).is_some());

    // Replaying the session snapshot onto a fresh window (cold restart/reconnect)
    // restores the exact same placements and fetches both vis_a and vis_b cleanly.
    let mut replayed = crate::testing::opened();
    let mut replay_replies = running(&mut replayed.rt);
    asked(&mut replay_replies);
    replayed.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut replayed.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref,
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut replayed.rt);
    assert!(find(&replayed.rt, &inline_card_key(&final_unit, 0)).is_some());
    assert!(find(&replayed.rt, &unplaced_a_unit).is_some());
    assert!(find(&replayed.rt, &unplaced_b_unit).is_none());
    let replayed_fetches: Vec<VisualId> = visual_fetches(&mut replay_replies)
        .into_iter()
        .map(|(_, _, id)| id)
        .collect();
    assert_eq!(replayed_fetches.len(), 2);
    assert!(replayed_fetches.contains(&vis_a));
    assert!(replayed_fetches.contains(&vis_b));
}

#[test]
fn copying_markdown_across_placed_visual_preserves_shaman_visual_reference() {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.text_selection.plain_text = TextSelectionPlainText::Markdown;
        }),
    );
    asked(&mut replies);

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Copy markdown");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let (_, vis_id) = push_published_visual(
        &mut snapshot,
        turn_id,
        "vis_1234567890abcdef1234567890abcdef",
        "Latency chart",
        "Bar chart comparing request latency across services.",
    );
    let raw_md = format!(
        "Before chart.\n\n{}\n\nAfter chart.",
        vis_id.markdown_reference("Latency chart")
    );
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &raw_md,
    );

    let listed = fixtures::listed(&session, "Copy markdown");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref,
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);

    // Drag across the Agent Message from the paragraph before the visual to the paragraph after.
    let msg_unit = UnitKey::Message(msg_id).to_string();
    let before_el = element(&opened.rt, &segment_key(&msg_unit, 0));
    let after_el = element(&opened.rt, &segment_key(&msg_unit, 2));
    let [bx, by, _bw, bh] = before_el.rect;
    let [ax, ay, aw, ah] = after_el.rect;
    let start_x = bx + 2.0;
    let start_y = by + bh * 0.5;
    let end_x = ax + aw - 2.0;
    let end_y = ay + ah * 0.5;
    opened.rt.pointer_down(start_x, start_y);
    opened.rt.pointer_move(end_x, end_y);
    opened.rt.pointer_up(end_x, end_y);
    settle(&mut opened.rt);

    let copied = opened
        .rt
        .selection()
        .map(|sel| opened.rt.state.copy_selection_text(&sel))
        .expect("selection spans across placed visual");
    assert_eq!(copied, raw_md);
}

#[test]
fn visual_placed_debug_scene_draws_inline_and_unplaced_visual_stills() {
    let mut opened = crate::testing::opened();
    pose(&mut opened.rt, "visual-placed");
    settle(&mut opened.rt);

    let snapshot = opened
        .rt
        .state
        .model
        .open()
        .snapshot()
        .expect("scene opens session");
    let answer_id = snapshot
        .messages
        .iter()
        .find(|m| m.role == MessageRole::Agent)
        .expect("agent answer")
        .id;
    let unplaced_activity_id = snapshot.activities[1].id();

    let placed_card = inline_card_key(&UnitKey::Message(answer_id).to_string(), 0);
    let unplaced_card = inline_card_key(
        &UnitKey::UnplacedVisual(unplaced_activity_id).to_string(),
        0,
    );

    let placed_preview = element(&opened.rt, &inline_preview_key(&placed_card));
    assert_eq!(placed_preview.role, "image");
    assert!(!placed_preview.busy);

    let unplaced_preview = element(&opened.rt, &inline_preview_key(&unplaced_card));
    assert_eq!(unplaced_preview.role, "image");
    assert!(!unplaced_preview.busy);
}

#[test]
fn interrupted_and_failed_turns_preserve_multiple_unplaced_visuals_in_publication_order() {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    asked(&mut replies);

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Cancelled & failed");

    // Turn 1: Interrupted mid-stream after two publications and a partial link.
    let t_int = fixtures::turn(TurnStatus::Interrupted);
    let t_int_id = t_int.id;
    snapshot.turns.push(t_int);
    fixtures::say(
        &mut snapshot,
        t_int_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Generate two charts",
    );
    let (pub_1, _) = push_published_visual(
        &mut snapshot,
        t_int_id,
        "vis_11111111111111111111111111111111",
        "First interrupted chart",
        "First chart published before user cancelled the turn.",
    );
    let (pub_2, _) = push_published_visual(
        &mut snapshot,
        t_int_id,
        "vis_22222222222222222222222222222222",
        "Second interrupted chart",
        "Second chart published before user cancelled the turn.",
    );
    let partial_msg = fixtures::say(
        &mut snapshot,
        t_int_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Starting explanation:\n\n[First interrupted chart](shaman-visual://vis_11111111",
    );

    // Turn 2: Failed with a terminal Error after one publication.
    let t_fail = fixtures::turn(TurnStatus::Failed);
    let t_fail_id = t_fail.id;
    snapshot.turns.push(t_fail);
    fixtures::say(
        &mut snapshot,
        t_fail_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Generate failure chart",
    );
    let (pub_3, _) = push_published_visual(
        &mut snapshot,
        t_fail_id,
        "vis_33333333333333333333333333333333",
        "Before error chart",
        "Chart committed right before the provider failed.",
    );
    let err_id = fixtures::act(
        &mut snapshot,
        Activity::Error {
            id: ActivityId::new(),
            turn_id: t_fail_id,
            text: "Provider stream closed".to_owned(),
        },
    );

    let listed = fixtures::listed(&session, "Cancelled & failed");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref,
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);

    // Verify exact transcript row order: partial message -> pub_1 -> pub_2 -> ... -> error -> pub_3.
    let rows: Vec<String> = opened
        .rt
        .state
        .model
        .transcript_rows()
        .expect("rows")
        .rows()
        .iter()
        .map(|row| row.key.to_string())
        .collect();
    let pos = |key: String| {
        rows.iter()
            .position(|k| k == &key)
            .unwrap_or_else(|| panic!("missing row {key} in {rows:?}"))
    };
    let p_partial = pos(UnitKey::Message(partial_msg).to_string());
    let p_1 = pos(UnitKey::UnplacedVisual(pub_1).to_string());
    let p_2 = pos(UnitKey::UnplacedVisual(pub_2).to_string());
    let p_err = pos(UnitKey::Activity(err_id).to_string());
    let p_3 = pos(UnitKey::UnplacedVisual(pub_3).to_string());
    assert!(
        p_partial < p_1 && p_1 < p_2,
        "publication order after interrupted turn: {rows:?}"
    );
    assert!(
        p_err < p_3,
        "failed turn visual placed after terminal error: {rows:?}"
    );

    // Actual partial final message stays intact and does not render a broken visual card.
    assert!(
        find(
            &opened.rt,
            &inline_card_key(&UnitKey::Message(partial_msg).to_string(), 0)
        )
        .is_none()
    );
    let card_3 = inline_card_key(&UnitKey::UnplacedVisual(pub_3).to_string(), 0);
    assert_eq!(
        text_of(&opened.rt, &inline_title_key(&card_3)),
        "Before error chart"
    );
}

#[test]
fn mermaid_diagram_and_placed_visual_in_same_message_preserve_keys_stops_and_toggle_state() {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.transcript.groups = GroupPosture::Off;
        }),
    );
    asked(&mut replies);

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Mermaid + visual");
    let turn = fixtures::turn(TurnStatus::Active);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let (_, _vis_id) = push_published_visual(
        &mut snapshot,
        turn_id,
        "vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "Latency chart",
        "Bar chart comparing service p95 latencies.",
    );
    // Start streaming with Mermaid diagram 0 + an incomplete shaman-visual link.
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        concat!(
            "First flow:\n\n",
            "```mermaid\nflowchart LR\n  A --> B\n```\n\n",
            "[Latency chart](shaman-visual://vis_aaaaaaaa"
        ),
    );
    let msg_unit = UnitKey::Message(msg_id).to_string();

    let listed = fixtures::listed(&session, "Mermaid + visual");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);

    // Toggle Mermaid diagram 0 to source while the visual link is still incomplete (unsegmented).
    let toggle_0 = crate::mermaid::toggle_key(&msg_unit, 0);
    let source_0 = crate::mermaid::source_key(&msg_unit, 0);
    assert!(find(&opened.rt, &crate::mermaid::diagram_key(&msg_unit, 0)).is_some());
    press(&mut opened.rt, &toggle_0);
    settle(&mut opened.rt);
    assert!(
        find(&opened.rt, &source_0).is_some(),
        "diagram 0 should show source after toggling"
    );

    // Complete the visual link mid-stream and append a second Mermaid diagram after the visual,
    // then mark the message completed so the message is now visual-segmented around the visual.
    hand(
        &mut opened.rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(2),
            changes: vec![
                SessionChange::MessageContentAppended {
                    message_id: msg_id,
                    content: concat!(
                        "aaaaaaaaaaaaaaaaaaaaaaaa)\n\n",
                        "Second flow:\n\n",
                        "```mermaid\nflowchart TD\n  C --> D\n```"
                    )
                    .to_owned(),
                },
                SessionChange::MessageCompleted { message_id: msg_id },
                SessionChange::TurnStatusChanged {
                    turn_id,
                    status: TurnStatus::Completed,
                    settled_at: Some(shaman_protocol::SessionTimestamp::now()),
                },
            ],
        })),
    );
    settle(&mut opened.rt);

    // Visual card resolves inline, diagram 0 retains its toggled source state across segmentation,
    // and diagram 1 after the visual renders at whole-message index 1 (not clobbered to 0).
    assert!(find(&opened.rt, &inline_card_key(&msg_unit, 0)).is_some());
    assert!(
        find(&opened.rt, &source_0).is_some(),
        "diagram 0 toggle state must survive mid-stream visual segmentation"
    );
    let toggle_1 = crate::mermaid::toggle_key(&msg_unit, 1);
    let source_1 = crate::mermaid::source_key(&msg_unit, 1);
    assert!(find(&opened.rt, &crate::mermaid::diagram_key(&msg_unit, 1)).is_some());
    assert!(find(&opened.rt, &toggle_1).is_some());
    assert!(find(&opened.rt, &source_1).is_none());

    // Keyboard navigation reaches diagram 0, diagram 1, and the placed visual's Expand stop.
    opened.rt.update(|window, tx| {
        window.focus_transcript(tx);
    });
    settle(&mut opened.rt);
    let mut visited: Vec<String> = Vec::new();
    for _ in 0..8 {
        if let Some(active) = opened.rt.state.transcript_focus.active_key(&session_ref) {
            visited.push(active.to_owned());
        }
        opened.rt.key(KeyEvent {
            key: Key::Up,
            mods: Mods::default(),
        });
        settle(&mut opened.rt);
    }
    let visual_expand = inline_expand_key(&msg_unit, 0);
    assert!(
        visited.contains(&toggle_0),
        "keyboard stops must include Mermaid diagram 0 toggle: {visited:?}"
    );
    assert!(
        visited.contains(&toggle_1),
        "keyboard stops must include Mermaid diagram 1 toggle: {visited:?}"
    );
    assert!(
        visited.contains(&visual_expand),
        "keyboard stops must include placed visual Expand button: {visited:?}"
    );

    // Toggling diagram 1 via its button switches diagram 1 to source without disturbing diagram 0.
    press(&mut opened.rt, &toggle_1);
    settle(&mut opened.rt);
    assert!(find(&opened.rt, &source_1).is_some());
    assert!(find(&opened.rt, &source_0).is_some());
}

#[test]
fn segmented_markdown_copy_slices_partial_blocks() {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.text_selection.plain_text = TextSelectionPlainText::Markdown;
        }),
    );
    asked(&mut replies);

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Segmented partial copy");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let (_, vis_a) = push_published_visual(
        &mut snapshot,
        turn_id,
        "vis_1234567890abcdef1234567890abcdef",
        "Latency chart",
        "Bar chart comparing request latency across services.",
    );

    let partial_md = format!(
        "First intro.\n\nSecond intro.\n\n{}\n\nFirst outro.\n\nSecond outro.",
        vis_a.markdown_reference("Latency chart")
    );
    let msg_partial = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &partial_md,
    );

    let listed = fixtures::listed(&session, "Segmented partial copy");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref,
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);

    // 1. Selecting only the first paragraph inside segment 0 copies just that paragraph,
    //    not the neighbouring paragraph in the same segment.
    let partial_unit = UnitKey::Message(msg_partial).to_string();
    let seg0_blocks: Vec<_> = within(&opened.rt, &segment_key(&partial_unit, 0))
        .into_iter()
        .filter(|e| matches!(e.key.as_deref(), Some("b0" | "b1")))
        .collect();
    assert_eq!(seg0_blocks.len(), 2, "segment 0 has two paragraphs");
    let [p1x, p1y, p1w, p1h] = seg0_blocks[0].rect;
    opened.rt.pointer_down(p1x + 1.0, p1y + p1h * 0.5);
    opened.rt.pointer_move(p1x + p1w - 1.0, p1y + p1h * 0.5);
    opened.rt.pointer_up(p1x + p1w - 1.0, p1y + p1h * 0.5);
    settle(&mut opened.rt);
    let copied_p1 = opened
        .rt
        .selection()
        .map(|sel| opened.rt.state.copy_selection_text(&sel))
        .expect("selection inside segment 0");
    assert_eq!(
        copied_p1, "First intro.",
        "selecting a single paragraph must not over-select its neighbour"
    );

    // 2. Dragging from the second intro paragraph across the visual into the first outro
    //    paragraph copies only Second intro + visual reference + First outro.
    let seg2_blocks: Vec<_> = within(&opened.rt, &segment_key(&partial_unit, 2))
        .into_iter()
        .filter(|e| matches!(e.key.as_deref(), Some("b0" | "b1")))
        .collect();
    assert_eq!(seg2_blocks.len(), 2, "segment 2 has two paragraphs");
    let [p2x, p2y, _p2w, p2h] = seg0_blocks[1].rect;
    let [p3x, p3y, p3w, p3h] = seg2_blocks[0].rect;
    opened.rt.pointer_down(p2x + 1.0, p2y + p2h * 0.5);
    opened.rt.pointer_move(p3x + p3w - 1.0, p3y + p3h * 0.5);
    opened.rt.pointer_up(p3x + p3w - 1.0, p3y + p3h * 0.5);
    settle(&mut opened.rt);
    let copied_mid = opened
        .rt
        .selection()
        .map(|sel| opened.rt.state.copy_selection_text(&sel))
        .expect("selection spanning inner paragraphs and visual");
    assert_eq!(
        copied_mid,
        format!(
            "Second intro.\n\n{}\n\nFirst outro.",
            vis_a.markdown_reference("Latency chart")
        )
    );
}

#[test]
fn segmented_markdown_copy_preserves_trailing_reference_definitions() {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.text_selection.plain_text = TextSelectionPlainText::Markdown;
        }),
    );
    asked(&mut replies);

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Reference definition copy");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let (_, vis_b) = push_published_visual(
        &mut snapshot,
        turn_id,
        "vis_fedcba0987654321fedcba0987654321",
        "Memory chart",
        "Line chart comparing heap usage across services.",
    );

    let ref_md = format!(
        "Ref intro.\n\n[Chart B][b]\n\nRef outro.\n\n[b]: {}",
        vis_b.uri()
    );
    let msg_ref = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &ref_md,
    );

    let listed = fixtures::listed(&session, "Reference definition copy");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref,
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);

    // Whole-message copy with a reference-style link `[Chart B][b]` preserves the
    // trailing `[b]: shaman-visual://...` definition.
    let ref_unit = UnitKey::Message(msg_ref).to_string();
    let ref_before = element(&opened.rt, &segment_key(&ref_unit, 0));
    let ref_after = element(&opened.rt, &segment_key(&ref_unit, 2));
    let [rx1, ry1, _rw1, rh1] = ref_before.rect;
    let [rx2, ry2, rw2, rh2] = ref_after.rect;
    opened.rt.pointer_down(rx1 + 1.0, ry1 + rh1 * 0.5);
    opened.rt.pointer_move(rx2 + rw2 - 1.0, ry2 + rh2 * 0.5);
    opened.rt.pointer_up(rx2 + rw2 - 1.0, ry2 + rh2 * 0.5);
    settle(&mut opened.rt);
    let copied_ref = opened
        .rt
        .selection()
        .map(|sel| opened.rt.state.copy_selection_text(&sel))
        .expect("selection across reference-style visual message");
    assert_eq!(copied_ref, ref_md);
}

#[test]
fn transient_remote_visual_failure_retries_on_reconnect_while_permanent_failure_keeps_text_alternative()
 {
    let mut opened = crate::testing::opened();
    let mut replies = running(&mut opened.rt);
    asked(&mut replies);

    let session = fixtures::session();
    let remote_origin = Outlook::Remote("studio".to_owned());
    let session_ref = SessionReference::new(remote_origin, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Remote visuals");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let _ = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Show both remote visuals.",
    );
    let (_, vis_a) = push_published_visual(
        &mut snapshot,
        turn_id,
        "vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "Transient remote chart",
        "Line chart comparing build latency before and after disconnect.",
    );
    let (_, vis_b) = push_published_visual(
        &mut snapshot,
        turn_id,
        "vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "Oversized remote chart",
        "Dense heatmap whose still exceeds the visual size limit.",
    );
    let _ = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!(
            "First:\n\n{}\n\nSecond:\n\n{}",
            vis_a.markdown_reference("Transient remote chart"),
            vis_b.markdown_reference("Oversized remote chart"),
        ),
    );

    let listed = fixtures::listed(&session, "Remote visuals");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(&mut opened.rt);

    // Collect the two FetchVisualStill asks routed to the Remote origin.
    let mut req_a = None;
    let mut req_b = None;
    for ask in asked(&mut replies) {
        if let Ask::Runtime(RuntimeRequest::FetchVisualStill {
            request,
            session,
            visual_id,
        }) = ask
        {
            assert_eq!(session, session_ref);
            if visual_id == vis_a {
                req_a = Some(request);
            } else if visual_id == vis_b {
                req_b = Some(request);
            }
        }
    }
    let req_a = req_a.expect("fetch asked for vis_a");
    let req_b = req_b.expect("fetch asked for vis_b");

    // vis_a fails transiently (disconnect); vis_b fails permanently (TooLarge).
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: req_a,
            result: Err(VisualStillFailure::Unanswered),
        },
    );
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: req_b,
            result: Err(VisualStillFailure::TooLarge),
        },
    );
    settle(&mut opened.rt);

    // Reconnection delivers a fresh SessionEvent::Snapshot: vis_a retries automatically,
    // while vis_b remains failed with its size-limit explanation and text alternative.
    let _ = asked(&mut replies);
    hand(
        &mut opened.rt,
        RuntimeEvent::Session(shaman_client_model::events::SessionEvent::Snapshot(
            Box::new(snapshot),
        )),
    );
    settle(&mut opened.rt);

    let retried: Vec<VisualId> = asked(&mut replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualStill { visual_id, .. }) => Some(visual_id),
            _ => None,
        })
        .collect();
    assert_eq!(
        retried,
        vec![vis_a.clone()],
        "only the transient Unanswered failure auto-retries on reconnect"
    );
    assert_eq!(
        opened.rt.state.visuals.failure_message(&super::VisualKey {
            session: session_ref,
            visual_id: vis_b,
        }),
        Some("This visual preview exceeds the 25 MiB visual size limit.")
    );
}

fn visual_export_fetches(
    replies: &mut Replies,
) -> Vec<(VisualExportRequest, SessionReference, VisualId)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualExport {
                request,
                session,
                visual_id,
            }) => Some((request, session, visual_id)),
            _ => None,
        })
        .collect()
}

fn visual_document_fetches(
    replies: &mut Replies,
) -> Vec<(VisualDocumentRequest, SessionReference, VisualId)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualDocument {
                request,
                session,
                visual_id,
            }) => Some((request, session, visual_id)),
            _ => None,
        })
        .collect()
}

fn open_session_with_placed_visual(
    measurements: VisualMeasurements,
    configure: impl FnOnce(&crate::os::Recorded),
) -> (
    Opened,
    Replies,
    SessionReference,
    shaman_protocol::MessageId,
    VisualId,
) {
    let mut opened = crate::testing::opened();
    configure(&opened.recorded);
    let mut replies = running(&mut opened.rt);
    asked(&mut replies);

    let visual_id = VisualId::parse("vis_live0123456789abcdef0123456789ab").unwrap();
    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Interactive visual");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let output_json = format!(
        concat!(
            "{{\"visual_id\":\"{id}\",\"title\":\"Latency chart\",",
            "\"description\":\"Interactive chart comparing build latencies across commits.\",",
            "\"markdown_reference\":\"[Latency chart](shaman-visual://{id})\",",
            "\"measurements\":{{\"viewport_width\":{vw},\"content_width\":{cw},",
            "\"content_height\":{ch},\"captured_height\":{caph}}},",
            "\"document_bytes\":4096,\"still_bytes\":24576}}"
        ),
        id = visual_id,
        vw = measurements.viewport_width,
        cw = measurements.content_width,
        ch = measurements.content_height,
        caph = measurements.captured_height,
    );
    let activity = Activity::ToolCall {
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        name: PUBLISH_VISUAL_TOOL.to_owned(),
        server: Some(BROKER_SERVER_NAME.to_owned()),
        input: "{\"title\":\"Latency chart\"}".to_owned(),
        input_truncated: false,
        output: output_json,
        output_truncated: false,
        omitted_parts: 0,
        read: None,
        pictures: Vec::new(),
        progress: None,
    };
    fixtures::act(&mut snapshot, activity);
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!(
            "Here is the interactive comparison:\n\n{}\n\nUse the filters to compare branches.",
            visual_id.markdown_reference("Latency chart")
        ),
    );
    let listed = fixtures::listed(&session, "Interactive visual");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);
    (opened, replies, session_ref, msg_id, visual_id)
}

fn sample_document_bundle() -> shaman_client_model::visuals::VisualDocumentBundle {
    shaman_client_model::visuals::VisualDocumentBundle {
        html: Arc::from(
            b"<!doctype html><html><body><button id=\"b\">Filter</button><img src=\"assets/logo.png\"></body></html>"
                .to_vec(),
        ),
        assets: Arc::from(vec![shaman_client_model::visuals::VisualCapturedAsset {
            key: "assets/logo.png".to_owned(),
            content_hash: "deadbeef".to_owned(),
            mime_type: "image/png".to_owned(),
            bytes: Arc::from(solid_png(16, 16, [0x11, 0x22, 0x33])),
        }]),
    }
}

#[test]
fn interactive_visual_shows_still_while_loading_mounts_native_view_updates_theme_live_and_restarts()
{
    let measurements = VisualMeasurements {
        viewport_width: 760,
        content_width: 760,
        content_height: 420,
        captured_height: 420,
        truncated: false,
        horizontal_overflow: false,
    };
    let (mut opened, mut replies, session_ref, msg_id, visual_id) =
        open_session_with_placed_visual(measurements, |_| {});

    let msg_unit = UnitKey::Message(msg_id).to_string();
    let card_key = inline_card_key(&msg_unit, 0);
    let preview_key = inline_preview_key(&card_key);
    let live_key = super::inline_live_key(&card_key);
    let restart_key = super::inline_restart_key(&card_key);
    let expand_key = inline_expand_key(&msg_unit, 0);

    // Collect both the still fetch and the document+assets bundle fetch.
    let mut still_req = None;
    let mut doc_req = None;
    for ask in asked(&mut replies) {
        match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualStill {
                request,
                session,
                visual_id: id,
            }) => {
                assert_eq!(session, session_ref);
                assert_eq!(id, visual_id);
                still_req = Some(request);
            }
            Ask::Runtime(RuntimeRequest::FetchVisualDocument {
                request,
                session,
                visual_id: id,
            }) => {
                assert_eq!(session, session_ref);
                assert_eq!(id, visual_id);
                doc_req = Some(request);
            }
            _ => {}
        }
    }
    let still_req = still_req.expect("still requested");
    let doc_req = doc_req.expect("document bundle requested when visual host is available");

    // Deliver the still first: displayed while the live page is still fetching and loading.
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: still_req,
            result: Ok(VisualStillBytes(Arc::from(solid_png(
                760,
                420,
                [0x24, 0x5c, 0x99],
            )))),
        },
    );
    opened.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut opened.rt);

    let still_el = element(&opened.rt, &preview_key);
    assert_eq!(still_el.role, "image");
    assert!(!still_el.busy);
    assert!(
        opened.rt.native_views().is_empty(),
        "no native view while document is still fetching"
    );
    assert!(
        find(&opened.rt, &restart_key).is_none(),
        "Restart button is not shown before the live view is ready"
    );
    let reserved_rect = still_el.rect;

    // Deliver the captured document + assets bundle: mounts in the VisualHost but stays on the
    // stored still until the web view emits Ready.
    let bundle = sample_document_bundle();
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: doc_req,
            result: Ok(bundle.clone()),
        },
    );
    settle(&mut opened.rt);

    let mounts = opened.recorded.visual_host.mounts();
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0].key.session, session_ref);
    assert_eq!(mounts[0].key.visual_id, visual_id);
    assert_eq!(mounts[0].title, "Latency chart");
    assert_eq!(mounts[0].bundle, bundle);
    assert!(
        mounts[0].initial_size[0] <= crate::transcript::COLUMN - 24.0
            && mounts[0].initial_size[1] >= 120.0
    );
    assert_eq!(mounts[0].themes.len(), 1);
    assert_eq!(mounts[0].themes[0].appearance(), "light");
    assert!(
        !mounts[0].revealed,
        "native web view stays hidden until initial navigation finishes"
    );
    assert!(
        find(&opened.rt, &preview_key).is_some(),
        "stored still stays visible while mounted web view is still loading"
    );
    // Rune attaches and sizes the NativeView inside the reserved non-zero frame
    // while loading (inert so input/Tab stay on the stored still) rather than
    // loading into a detached 0x0 container.
    let loading_live_el = element(&opened.rt, &live_key);
    assert_eq!(
        loading_live_el.rect[2].round(),
        reserved_rect[2].round(),
        "loading native view container has non-zero measured width"
    );
    assert_eq!(
        loading_live_el.rect[3].round(),
        reserved_rect[3].round(),
        "loading native view container has non-zero measured height"
    );
    let loading_views = opened.rt.native_views();
    assert_eq!(loading_views.len(), 1);
    assert_eq!(loading_views[0].view_id, mounts[0].view_id);
    assert!(
        loading_views[0].inert,
        "loading native view slot is inert while the stored still is shown"
    );
    let loading_physical_rect = loading_views[0].rect;
    assert!(
        loading_physical_rect[2] > 0.0 && loading_physical_rect[3] > 0.0,
        "loading native view physical rect is non-zero: {loading_physical_rect:?}"
    );

    // Emit Ready from the web view: reveals the native web view over the same
    // reserved frame with zero layout shift and exposes accessible Expand +
    // Restart controls alongside the text description.
    opened
        .recorded
        .visual_host
        .emit(mounts[0].id, crate::os::VisualInstanceEvent::Ready);
    settle(&mut opened.rt);

    assert!(find(&opened.rt, &preview_key).is_none());
    let live_el = element(&opened.rt, &live_key);
    assert_eq!(live_el.role, "region");
    assert!(
        live_el
            .label
            .as_deref()
            .is_some_and(|l| l.contains("Latency chart") && l.contains("Interactive chart")),
        "live container keeps accessible label: {:?}",
        live_el.label
    );
    assert_eq!(
        live_el.rect[2].round(),
        reserved_rect[2].round(),
        "live width matches reserved still width (no layout shift)"
    );
    assert_eq!(
        live_el.rect[3].round(),
        reserved_rect[3].round(),
        "live height matches reserved still height (no layout shift)"
    );
    let native_views = opened.rt.native_views();
    assert_eq!(native_views.len(), 1);
    assert_eq!(native_views[0].view_id, mounts[0].view_id);
    assert_eq!(
        native_views[0].rect, loading_physical_rect,
        "ready native view keeps the exact physical frame established while loading"
    );
    assert!(
        !native_views[0].inert,
        "ready native view accepts interaction and keyboard focus"
    );
    assert!(
        opened.recorded.visual_host.mounts()[0].revealed,
        "native web view is revealed once Ready fires"
    );

    let expand_btn = element(&opened.rt, &expand_key);
    assert_eq!(expand_btn.role, "button");
    assert_eq!(
        expand_btn.label.as_deref(),
        Some("Expand visual: Latency chart")
    );
    let restart_btn = element(&opened.rt, &restart_key);
    assert_eq!(restart_btn.role, "button");
    assert_eq!(
        restart_btn.label.as_deref(),
        Some("Restart visual: Latency chart")
    );
    assert!(
        text_of(&opened.rt, &inline_description_key(&card_key))
            .contains("Interactive chart comparing build latencies")
    );

    // Switching appearance to dark pushes updated documented CSS variables live WITHOUT
    // remounting or restarting the visual.
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.appearance.mode = shaman_protocol::AppearanceMode::Dark;
        }),
    );
    settle(&mut opened.rt);

    let after_theme = opened.recorded.visual_host.mounts();
    assert_eq!(
        after_theme.len(),
        1,
        "live theme change never remounts the web view"
    );
    assert!(
        after_theme[0].restarts.is_empty(),
        "live theme change never reloads the document"
    );
    assert_eq!(after_theme[0].themes.len(), 2);
    assert_eq!(after_theme[0].themes[0].appearance(), "light");
    assert_eq!(after_theme[0].themes[1].appearance(), "dark");
    for &var in super::theme_css::DOCUMENTED_THEME_VARIABLES {
        assert!(
            after_theme[0].themes[1].get(var).is_some(),
            "dark update includes {var}"
        );
    }
    assert_ne!(
        after_theme[0].themes[0].get("--shaman-bg"),
        after_theme[0].themes[1].get("--shaman-bg")
    );
    assert_ne!(
        after_theme[0].themes[0].get("--shaman-chart-1"),
        after_theme[0].themes[1].get("--shaman-chart-1")
    );

    // Pressing Restart dispatches SemanticCommandId::VisualRestart, shows the still while
    // reloading, and restores the live NativeView once Ready fires again.
    press(&mut opened.rt, &restart_key);
    settle(&mut opened.rt);

    let after_restart = opened.recorded.visual_host.mounts();
    assert_eq!(after_restart[0].restarts.len(), 1);
    assert_eq!(after_restart[0].restarts[0].appearance(), "dark");
    assert!(
        !after_restart[0].revealed,
        "restarted native web view hides behind stored still while reloading"
    );
    assert!(find(&opened.rt, &preview_key).is_some());
    let restarting_views = opened.rt.native_views();
    assert_eq!(restarting_views.len(), 1);
    assert!(
        restarting_views[0].inert,
        "restarting native view stays inert at full measured size while reloading"
    );
    assert_eq!(restarting_views[0].rect, loading_physical_rect);

    opened
        .recorded
        .visual_host
        .emit(mounts[0].id, crate::os::VisualInstanceEvent::Ready);
    settle(&mut opened.rt);
    let restored_views = opened.rt.native_views();
    assert_eq!(restored_views.len(), 1);
    assert!(!restored_views[0].inert);
    assert!(opened.recorded.visual_host.mounts()[0].revealed);
}

#[test]
fn unavailable_or_unsafe_visual_host_fails_closed_to_still_preview() {
    let measurements = VisualMeasurements {
        viewport_width: 760,
        content_width: 760,
        content_height: 360,
        captured_height: 360,
        truncated: false,
        horizontal_overflow: false,
    };

    // Case 1: Host reports Unavailable (e.g. unsupported OS or unsafe environment).
    let (mut opened, mut replies, _session_ref, msg_id, _visual_id) =
        open_session_with_placed_visual(measurements, |recorded| {
            recorded
                .visual_host
                .set_availability(crate::os::VisualHostAvailability::Unavailable(
                    "Interactive visual isolation is unavailable.".to_owned(),
                ));
        });
    let all_asks = asked(&mut replies);
    let still_req = all_asks.iter().find_map(|ask| match ask {
        Ask::Runtime(RuntimeRequest::FetchVisualStill { request, .. }) => Some(*request),
        _ => None,
    });
    let doc_asked = all_asks.iter().any(|ask| {
        matches!(
            ask,
            Ask::Runtime(RuntimeRequest::FetchVisualDocument { .. })
        )
    });
    assert!(
        still_req.is_some(),
        "still preview is still fetched on unavailable hosts"
    );
    assert!(
        !doc_asked,
        "document bundle is never fetched when host is unavailable"
    );
    assert!(opened.recorded.visual_host.mounts().is_empty());
    assert!(opened.rt.native_views().is_empty());

    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: still_req.unwrap(),
            result: Ok(VisualStillBytes(Arc::from(solid_png(
                760,
                360,
                [0x2e, 0x7d, 0x5b],
            )))),
        },
    );
    opened.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut opened.rt);
    let card_key = inline_card_key(&UnitKey::Message(msg_id).to_string(), 0);
    assert_eq!(
        element(&opened.rt, &inline_preview_key(&card_key)).role,
        "image"
    );
    assert!(find(&opened.rt, &super::inline_live_key(&card_key)).is_none());

    // Case 2: Host fails closed at mount time (e.g. WebKit/sandbox setup failure).
    let (mut mount_fail, mut mf_replies, _, mf_msg, _) =
        open_session_with_placed_visual(measurements, |recorded| {
            recorded
                .visual_host
                .set_fail_mounts(Some("isolation unavailable".to_owned()));
        });
    let mf_doc_req = visual_document_fetches(&mut mf_replies)[0].0;
    hand(
        &mut mount_fail.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: mf_doc_req,
            result: Ok(sample_document_bundle()),
        },
    );
    settle(&mut mount_fail.rt);
    assert!(mount_fail.rt.native_views().is_empty());
    let mf_card = inline_card_key(&UnitKey::Message(mf_msg).to_string(), 0);
    assert!(find(&mount_fail.rt, &inline_preview_key(&mf_card)).is_some());
    assert!(find(&mount_fail.rt, &super::inline_live_key(&mf_card)).is_none());

    // Case 3: Host fails closed at runtime (e.g. content rule compilation failed or WebContent
    // process crashed): tears down the native view and falls back to the stored still.
    let (mut runtime_fail, mut rf_replies, _, rf_msg, _) =
        open_session_with_placed_visual(measurements, |recorded| {
            recorded.visual_host.set_auto_ready(true);
        });
    let rf_asks = asked(&mut rf_replies);
    let rf_still = rf_asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualStill { request, .. }) => Some(*request),
            _ => None,
        })
        .unwrap();
    let rf_doc = rf_asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualDocument { request, .. }) => Some(*request),
            _ => None,
        })
        .unwrap();
    hand(
        &mut runtime_fail.rt,
        RuntimeEvent::VisualStillFetched {
            request: rf_still,
            result: Ok(VisualStillBytes(Arc::from(solid_png(
                760,
                360,
                [0x44, 0x55, 0x66],
            )))),
        },
    );
    hand(
        &mut runtime_fail.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: rf_doc,
            result: Ok(sample_document_bundle()),
        },
    );
    runtime_fail.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut runtime_fail.rt);
    assert_eq!(runtime_fail.rt.native_views().len(), 1);

    runtime_fail.recorded.visual_host.emit(
        0,
        crate::os::VisualInstanceEvent::Failed("content rule list failed".to_owned()),
    );
    settle(&mut runtime_fail.rt);

    assert!(runtime_fail.rt.native_views().is_empty());
    assert!(
        runtime_fail.recorded.visual_host.mounts()[0].dropped,
        "failed native web view is torn down immediately"
    );
    let rf_card = inline_card_key(&UnitKey::Message(rf_msg).to_string(), 0);
    assert_eq!(
        element(&runtime_fail.rt, &inline_preview_key(&rf_card)).role,
        "image"
    );
}

#[test]
fn inline_visual_reserves_measured_space_respects_transcript_width_and_viewport_height_cap() {
    // Wide & very tall visual: clamped to transcript width and ~one viewport height (scrolling
    // internally beyond that).
    let wide_tall = VisualMeasurements {
        viewport_width: 1400,
        content_width: 1400,
        content_height: 2400,
        captured_height: 2400,
        truncated: false,
        horizontal_overflow: false,
    };
    let [w, h] = super::measured_inline_frame(&wide_tall, 800.0);
    assert!(
        w <= crate::transcript::COLUMN - 24.0,
        "width {w} respects transcript column"
    );
    assert!(
        (240.0..=800.0).contains(&h),
        "tall visual height {h} fits up to roughly one viewport"
    );

    // Compact visual: preserves its exact measured height without unnecessary stretching.
    let compact = VisualMeasurements {
        viewport_width: 600,
        content_width: 600,
        content_height: 280,
        captured_height: 280,
        truncated: false,
        horizontal_overflow: false,
    };
    let [cw, ch] = super::measured_inline_frame(&compact, 800.0);
    assert_eq!(cw, 600.0);
    assert_eq!(ch, 280.0);

    // Switching Sessions tears down active live visual instances cleanly.
    let (mut opened, mut replies, _, _, _) = open_session_with_placed_visual(compact, |recorded| {
        recorded.visual_host.set_auto_ready(true);
    });
    let doc_req = visual_document_fetches(&mut replies)[0].0;
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: doc_req,
            result: Ok(sample_document_bundle()),
        },
    );
    settle(&mut opened.rt);
    assert_eq!(opened.rt.native_views().len(), 1);
    assert!(!opened.recorded.visual_host.mounts()[0].dropped);

    opened.rt.update(|window, _| {
        window.new_session();
    });
    settle(&mut opened.rt);
    assert!(opened.rt.native_views().is_empty());
    assert!(
        opened.recorded.visual_host.mounts()[0].dropped,
        "leaving the session tears down the live web view instance"
    );
}

#[test]
fn visual_store_seed_document_ready_mounts_live_view_without_server_run() {
    let mut opened = crate::testing::opened();
    opened.recorded.visual_host.set_auto_ready(true);
    pose(&mut opened.rt, "visual-placed");
    settle(&mut opened.rt);

    let session = opened
        .rt
        .state
        .model
        .open()
        .reference()
        .cloned()
        .expect("open session");
    let placed_id =
        VisualId::parse("vis_placed0123456789abcdef0123456789").expect("scene placed id");
    opened.rt.update({
        let session = session.clone();
        let placed_id = placed_id.clone();
        move |window, _| {
            window
                .visuals
                .seed_document_ready(session, placed_id, sample_document_bundle());
        }
    });
    settle(&mut opened.rt);

    assert_eq!(opened.recorded.visual_host.mounts().len(), 1);
    assert_eq!(opened.rt.native_views().len(), 1);
}

#[test]
fn visual_interactive_debug_scene_draws_live_visual_card_and_controls() {
    let mut opened = crate::testing::opened();
    // Posed scene renders cleanly even when the host reports Unavailable (as on non-macOS smoke runs).
    opened
        .recorded
        .visual_host
        .set_availability(crate::os::VisualHostAvailability::Unavailable(
            "non-macOS".to_owned(),
        ));
    pose(&mut opened.rt, "visual-interactive");
    settle(&mut opened.rt);

    let snapshot = opened
        .rt
        .state
        .model
        .open()
        .snapshot()
        .expect("scene opens session");
    let answer_id = snapshot
        .messages
        .iter()
        .find(|m| m.role == MessageRole::Agent)
        .expect("agent answer")
        .id;
    let msg_unit = UnitKey::Message(answer_id).to_string();
    let card_key = inline_card_key(&msg_unit, 0);

    let live_el = element(&opened.rt, &super::inline_live_key(&card_key));
    assert_eq!(live_el.role, "region");
    assert!(live_el.rect[2] > 0.0 && live_el.rect[3] > 0.0);
    assert_eq!(opened.rt.native_views().len(), 1);
    assert!(!opened.rt.native_views()[0].inert);

    let restart_btn = element(&opened.rt, &super::inline_restart_key(&card_key));
    assert_eq!(restart_btn.role, "button");
    assert_eq!(
        restart_btn.label.as_deref(),
        Some("Restart visual: Build latency explorer")
    );
    let expand_btn = element(&opened.rt, &inline_expand_key(&msg_unit, 0));
    assert_eq!(expand_btn.role, "button");
    assert_eq!(
        expand_btn.label.as_deref(),
        Some("Expand visual: Build latency explorer")
    );
    assert!(
        text_of(&opened.rt, &inline_description_key(&card_key))
            .contains("Interactive chart comparing p50 and p95")
    );
}

fn popup_items(rt: &Runtime<Window>) -> Vec<(String, String)> {
    rt.popup_menu()
        .map(|menu| {
            menu.entries()
                .iter()
                .filter_map(|entry| match entry {
                    PopupEntry::Item(item) => Some((item.id().to_owned(), item.title().to_owned())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn secondary_press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing to secondary-press keyed {key:?}"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
}

fn open_with_placed_visual(
    origin: Outlook,
) -> (
    Opened,
    Replies,
    SessionReference,
    String,
    PublishVisualResult,
) {
    let mut opened = crate::testing::opened();
    // Keep the visual host unavailable so View source exercises on-demand document fetches cleanly.
    opened
        .recorded
        .visual_host
        .set_availability(crate::os::VisualHostAvailability::Unavailable(
            "still-only host".to_owned(),
        ));
    let mut replies = running(&mut opened.rt);
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.transcript.groups = GroupPosture::Off;
        }),
    );
    asked(&mut replies);

    let published = sample_published();
    let activity_id = ActivityId::new();
    let output_json = serde_json::to_string(&published).expect("serialize published");
    let session = fixtures::session();
    let session_ref = SessionReference::new(origin, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Visual export session");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    snapshot.activities.push(Activity::ToolCall {
        id: activity_id,
        turn_id,
        status: ActivityStatus::Completed,
        name: PUBLISH_VISUAL_TOOL.to_owned(),
        server: Some(BROKER_SERVER_NAME.to_owned()),
        input: "{\"preview_id\":\"pv_test\",\"title\":\"Build latency\"}".to_owned(),
        input_truncated: false,
        output: output_json,
        output_truncated: false,
        omitted_parts: 0,
        read: None,
        pictures: Vec::new(),
        progress: None,
    });
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!(
            "Here is the chart:\n\n{}\n\nDone.",
            published.markdown_reference
        ),
    );
    let listed = fixtures::listed(&session, "Visual export session");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);
    asked(&mut replies);
    let card_key = inline_card_key(&UnitKey::Message(msg_id).to_string(), 0);
    (opened, replies, session_ref, card_key, published)
}

#[test]
fn inline_frame_menu_and_context_menu_offer_save_as_html_and_view_source_with_safe_local_save() {
    let remote = Outlook::Remote("studio".to_owned());
    let (mut opened, mut replies, session_ref, card_key, published) =
        open_with_placed_visual(remote);

    // 1. Frame "More" button has accessible role + label and opens the semantic menu.
    let more_key = inline_more_key(&card_key);
    let more_btn = element(&opened.rt, &more_key);
    assert_eq!(more_btn.role, "button");
    assert_eq!(
        more_btn.label.as_deref(),
        Some("More actions for visual: Build latency")
    );
    press(&mut opened.rt, &more_key);
    assert_eq!(
        popup_items(&opened.rt),
        vec![
            (
                SemanticCommandId::VisualOpen.as_str().to_owned(),
                "Expand".to_owned(),
            ),
            (
                SemanticCommandId::VisualSaveHtml.as_str().to_owned(),
                "Save as HTML".to_owned(),
            ),
            (
                SemanticCommandId::VisualViewSource.as_str().to_owned(),
                "View source".to_owned(),
            ),
        ]
    );

    // 2. Choosing Save as HTML fetches standalone HTML from the remote Session's Server
    //    and saves it on the viewing device through the native Save dialog without auto-opening.
    let saved_path = std::env::temp_dir().join("build-latency.html");
    opened
        .recorded
        .posed_saves
        .borrow_mut()
        .push_back(Ok(Some(saved_path.clone())));
    opened
        .rt
        .resolve_popup(Some(SemanticCommandId::VisualSaveHtml.as_str()))
        .expect("resolve Save as HTML");
    settle(&mut opened.rt);

    let exports = visual_export_fetches(&mut replies);
    assert_eq!(exports.len(), 1);
    assert_eq!(exports[0].1, session_ref);
    assert_eq!(exports[0].2, published.visual_id);

    let html_payload = b"<!DOCTYPE html><iframe sandbox=\"allow-scripts\" srcdoc=\"ok\"></iframe>";
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualExportFetched {
            request: exports[0].0,
            result: Ok(VisualExportBytes(Arc::from(&html_payload[..]))),
        },
    );
    settle(&mut opened.rt);

    let saves = opened.recorded.save_requests.borrow();
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].request.title, "Save visual as HTML");
    assert_eq!(saves[0].request.file_name, "build-latency.html");
    assert_eq!(saves[0].request.extension, "html");
    assert_eq!(saves[0].bytes, html_payload);
    drop(saves);
    assert!(
        opened.recorded.opened.borrow().is_empty(),
        "standalone HTML export must never auto-open in browser"
    );
    assert!(
        opened.recorded.revealed.borrow().is_empty(),
        "standalone HTML export must never auto-reveal or open"
    );

    // 3. Context menu (secondary press on card) also offers Save as HTML and handles cancellation.
    secondary_press(&mut opened.rt, &card_key);
    assert_eq!(popup_items(&opened.rt).len(), 3);
    opened.recorded.posed_saves.borrow_mut().push_back(Ok(None));
    opened
        .rt
        .resolve_popup(Some(SemanticCommandId::VisualSaveHtml.as_str()))
        .expect("resolve Save as HTML from context menu");
    settle(&mut opened.rt);
    let exports = visual_export_fetches(&mut replies);
    assert_eq!(exports.len(), 1);
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualExportFetched {
            request: exports[0].0,
            result: Ok(VisualExportBytes(Arc::from(&html_payload[..]))),
        },
    );
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.save_requests.borrow().len(), 2);
    assert!(opened.recorded.opened.borrow().is_empty());
}

#[test]
fn expanded_viewer_offers_view_source_copy_retry_and_save_as_html_controls() {
    let (mut opened, mut replies, session_ref, card_key, published) =
        open_with_placed_visual(Outlook::Local);

    // Open expanded viewer directly into View source via the frame menu.
    press(&mut opened.rt, &inline_more_key(&card_key));
    opened
        .rt
        .resolve_popup(Some(SemanticCommandId::VisualViewSource.as_str()))
        .expect("resolve View source");
    settle(&mut opened.rt);
    assert!(opened.rt.state.visual_viewer_open());

    let save_btn = element(&opened.rt, VIEWER_SAVE_HTML_KEY);
    assert_eq!(save_btn.role, "button");
    assert_eq!(
        save_btn.label.as_deref(),
        Some("Save as HTML, Build latency")
    );
    let source_btn = element(&opened.rt, VIEWER_VIEW_SOURCE_KEY);
    assert_eq!(source_btn.role, "button");
    assert_eq!(
        source_btn.label.as_deref(),
        Some("View preview, Build latency")
    );
    assert!(
        element(&opened.rt, VIEWER_SOURCE_KEY).busy,
        "source view shows loading state before authored HTML arrives"
    );

    let doc_fetches = visual_document_fetches(&mut replies);
    assert_eq!(doc_fetches.len(), 1);
    assert_eq!(doc_fetches[0].1, session_ref);
    assert_eq!(doc_fetches[0].2, published.visual_id);

    // Failure shows retry button; retrying succeeds and displays syntax-highlighted non-executing HTML.
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: doc_fetches[0].0,
            result: Err(VisualDocumentFailure::Unanswered),
        },
    );
    settle(&mut opened.rt);
    assert!(find(&opened.rt, VIEWER_SOURCE_ERROR_KEY).is_some());
    let retry_btn = element(&opened.rt, VIEWER_SOURCE_RETRY_KEY);
    assert_eq!(retry_btn.role, "button");
    assert_eq!(retry_btn.label.as_deref(), Some("Try again, Build latency"));
    press(&mut opened.rt, VIEWER_SOURCE_RETRY_KEY);
    settle(&mut opened.rt);
    let retried = visual_document_fetches(&mut replies);
    assert_eq!(retried.len(), 1);

    let authored =
        "<!DOCTYPE html><html><body><h1>Latency</h1><script>alert(1)</script></body></html>";
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: retried[0].0,
            result: Ok(VisualDocumentBundle {
                html: Arc::from(authored.as_bytes().to_vec()),
                assets: Arc::from(Vec::new()),
            }),
        },
    );
    settle(&mut opened.rt);

    let source_el = element(&opened.rt, VIEWER_SOURCE_KEY);
    assert_eq!(source_el.role, "code");
    assert_eq!(
        source_el.label.as_deref(),
        Some("HTML source: Build latency")
    );
    assert!(!source_el.busy);
    let copy_btn = element(&opened.rt, VIEWER_COPY_SOURCE_KEY);
    assert_eq!(copy_btn.role, "button");
    assert_eq!(
        copy_btn.label.as_deref(),
        Some("Copy source, Build latency")
    );
    press(&mut opened.rt, VIEWER_COPY_SOURCE_KEY);
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.copied.borrow().as_slice(), [authored]);
    assert_eq!(text_of(&opened.rt, VIEWER_STATUS_KEY), "Copied source");

    // Save as HTML inside expanded viewer reports export errors without opening a Save dialog.
    press(&mut opened.rt, VIEWER_SAVE_HTML_KEY);
    settle(&mut opened.rt);
    let exports = visual_export_fetches(&mut replies);
    assert_eq!(exports.len(), 1);
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualExportFetched {
            request: exports[0].0,
            result: Err(VisualExportFailure::Refused("Permission denied".to_owned())),
        },
    );
    settle(&mut opened.rt);
    assert!(opened.recorded.save_requests.borrow().is_empty());
    assert_eq!(text_of(&opened.rt, VIEWER_STATUS_KEY), "Permission denied");

    // Toggling back switches cleanly to still preview mode.
    press(&mut opened.rt, VIEWER_VIEW_SOURCE_KEY);
    settle(&mut opened.rt);
    assert_eq!(
        element(&opened.rt, VIEWER_VIEW_SOURCE_KEY).label.as_deref(),
        Some("View source, Build latency")
    );
    assert!(find(&opened.rt, VIEWER_IMAGE_KEY).is_some());
}

#[test]
fn visual_source_debug_scene_draws_non_executing_html_source_and_controls() {
    let mut opened = crate::testing::opened();
    pose(&mut opened.rt, "visual-source");
    settle(&mut opened.rt);

    let source_el = element(&opened.rt, VIEWER_SOURCE_KEY);
    assert_eq!(source_el.role, "code");
    assert_eq!(
        source_el.label.as_deref(),
        Some("HTML source: Build latency comparison")
    );
    assert!(!source_el.busy);

    let save_btn = element(&opened.rt, VIEWER_SAVE_HTML_KEY);
    assert_eq!(save_btn.role, "button");
    assert_eq!(
        save_btn.label.as_deref(),
        Some("Save as HTML, Build latency comparison")
    );

    let toggle_btn = element(&opened.rt, VIEWER_VIEW_SOURCE_KEY);
    assert_eq!(toggle_btn.role, "button");
    assert_eq!(
        toggle_btn.label.as_deref(),
        Some("View preview, Build latency comparison")
    );

    let copy_btn = element(&opened.rt, VIEWER_COPY_SOURCE_KEY);
    assert_eq!(copy_btn.role, "button");
    assert_eq!(
        copy_btn.label.as_deref(),
        Some("Copy source, Build latency comparison")
    );
    press(&mut opened.rt, VIEWER_COPY_SOURCE_KEY);
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.copied.borrow().len(), 1);
    assert!(
        opened.recorded.copied.borrow()[0].contains("<!DOCTYPE html>"),
        "VisualCopySource semantic command copies authored HTML to clipboard"
    );
    assert_eq!(text_of(&opened.rt, VIEWER_STATUS_KEY), "Copied source");
}

#[test]
fn on_demand_visual_shows_still_with_accessible_activation_and_loads_on_command() {
    let measurements = VisualMeasurements {
        viewport_width: 760,
        content_width: 760,
        content_height: 160,
        captured_height: 160,
        truncated: false,
        horizontal_overflow: false,
    };

    let mut opened = crate::testing::opened();
    opened.recorded.visual_host.set_auto_ready(true);
    let mut replies = running(&mut opened.rt);
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::OnDemand;
        }),
    );

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "On demand visuals");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let id_a = VisualId::parse("vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    let id_b = VisualId::parse("vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
    for (id, title, description) in [
        (
            &id_a,
            "Throughput chart",
            "Requests per second across workers.",
        ),
        (&id_b, "Memory chart", "Heap usage over time."),
    ] {
        let output_json = serde_json::to_string(&PublishVisualResult {
            visual_id: id.clone(),
            title: title.to_owned(),
            description: description.to_owned(),
            markdown_reference: id.markdown_reference(title),
            measurements,
            document_bytes: 2048,
            still_bytes: 8192,
            assets: Vec::new(),
        })
        .unwrap();
        fixtures::act(
            &mut snapshot,
            Activity::ToolCall {
                id: ActivityId::new(),
                turn_id,
                status: ActivityStatus::Completed,
                name: PUBLISH_VISUAL_TOOL.to_owned(),
                server: Some(BROKER_SERVER_NAME.to_owned()),
                input: format!("{{\"title\":\"{title}\"}}"),
                input_truncated: false,
                output: output_json,
                output_truncated: false,
                omitted_parts: 0,
                read: None,
                pictures: Vec::new(),
                progress: None,
            },
        );
    }
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!(
            "First:\n\n{}\n\nSecond:\n\n{}",
            id_a.markdown_reference("Throughput chart"),
            id_b.markdown_reference("Memory chart"),
        ),
    );
    let listed = fixtures::listed(&session, "On demand visuals");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);

    // Only still previews are fetched automatically; no documents fetched and no web views mounted.
    let initial_asks = asked(&mut replies);
    let still_reqs: Vec<_> = initial_asks
        .iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualStill {
                request, visual_id, ..
            }) => Some((*request, visual_id.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(still_reqs.len(), 2);
    assert!(
        !initial_asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::FetchVisualDocument { .. })
        )),
        "On demand mode must not fetch visual documents before activation"
    );
    assert!(opened.recorded.visual_host.mounts().is_empty());
    assert!(opened.rt.native_views().is_empty());

    for (req, _) in still_reqs {
        hand(
            &mut opened.rt,
            RuntimeEvent::VisualStillFetched {
                request: req,
                result: Ok(VisualStillBytes(Arc::from(solid_png(
                    760,
                    360,
                    [0x24, 0x5c, 0x99],
                )))),
            },
        );
    }
    opened.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut opened.rt);

    let msg_unit = UnitKey::Message(msg_id).to_string();
    let card_a = inline_card_key(&msg_unit, 0);
    let card_b = inline_card_key(&msg_unit, 1);
    let activate_a = super::inline_activate_key(&card_a);
    let activate_b = super::inline_activate_key(&card_b);

    // Both cards render still preview, description, and an accessible activation button.
    assert_eq!(
        element(&opened.rt, &inline_preview_key(&card_a)).role,
        "image"
    );
    assert_eq!(
        element(&opened.rt, &inline_preview_key(&card_b)).role,
        "image"
    );
    assert_eq!(
        text_of(&opened.rt, &inline_description_key(&card_a)),
        "Requests per second across workers."
    );
    let btn_a = element(&opened.rt, &activate_a);
    assert_eq!(btn_a.role, "button");
    assert_eq!(
        btn_a.label.as_deref(),
        Some("Load interactive visual: Throughput chart")
    );
    let btn_b = element(&opened.rt, &activate_b);
    assert_eq!(btn_b.role, "button");
    assert_eq!(
        btn_b.label.as_deref(),
        Some("Load interactive visual: Memory chart")
    );

    // Activating card A via transcript keyboard navigation (Enter on the activation stop)
    // dispatches SemanticCommandId::VisualActivate and fetches/mounts ONLY card A.
    opened.rt.update(|window, tx| {
        window.focus_transcript(tx);
    });
    settle(&mut opened.rt);
    let mut reached_activate_a = false;
    for _ in 0..8 {
        if opened.rt.state.transcript_focus.active_key(&session_ref) == Some(activate_a.as_str()) {
            reached_activate_a = true;
            break;
        }
        opened.rt.key(KeyEvent {
            key: Key::Up,
            mods: Mods::default(),
        });
        settle(&mut opened.rt);
    }
    assert!(
        reached_activate_a,
        "keyboard transcript navigation must reach card A's activation stop"
    );
    let expand_a = inline_expand_key(&msg_unit, 0);
    opened.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(&mut opened.rt);
    assert_eq!(
        opened.rt.state.transcript_focus.active_key(&session_ref),
        Some(expand_a.as_str()),
        "keyboard activation preserves transcript focus on the card's surviving Expand stop"
    );
    assert_eq!(
        focused(&opened.rt).as_deref(),
        Some(expand_a.as_str()),
        "Rune focus lands on the card's Expand button as Load interactive unmounts"
    );
    // Stepping Down from card A's Expand moves directly to card B's activation stop
    // rather than jumping to the end or blurring the Transcript.
    opened.rt.key(KeyEvent {
        key: Key::Down,
        mods: Mods::default(),
    });
    settle(&mut opened.rt);
    assert_eq!(
        opened.rt.state.transcript_focus.active_key(&session_ref),
        Some(activate_b.as_str()),
        "next Down after activation steps cleanly to card B's activation stop"
    );
    assert_eq!(focused(&opened.rt).as_deref(), Some(activate_b.as_str()));

    let docs_a = visual_document_fetches(&mut replies);
    assert_eq!(docs_a.len(), 1);
    assert_eq!(docs_a[0].2, id_a);

    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: docs_a[0].0,
            result: Ok(sample_document_bundle()),
        },
    );
    settle(&mut opened.rt);

    assert_eq!(opened.recorded.visual_host.mounts().len(), 1);
    assert_eq!(opened.recorded.visual_host.mounts()[0].key.visual_id, id_a);
    assert_eq!(opened.rt.native_views().len(), 1);
    assert!(find(&opened.rt, &activate_a).is_none());
    assert!(find(&opened.rt, &super::inline_restart_key(&card_a)).is_some());

    // Card B remains a still awaiting activation until explicitly activated via its More menu.
    assert!(find(&opened.rt, &activate_b).is_some());
    assert_eq!(
        element(&opened.rt, &inline_preview_key(&card_b)).role,
        "image"
    );

    press(&mut opened.rt, &inline_more_key(&card_b));
    settle(&mut opened.rt);
    assert!(
        popup_items(&opened.rt).iter().any(|(id, label)| id
            == SemanticCommandId::VisualActivate.as_str()
            && label == "Load interactive"),
        "More menu offers VisualActivate on unactivated on-demand cards"
    );
    opened
        .rt
        .resolve_popup(Some(SemanticCommandId::VisualActivate.as_str()))
        .expect("resolve VisualActivate");
    settle(&mut opened.rt);
    let docs_b = visual_document_fetches(&mut replies);
    assert_eq!(docs_b.len(), 1);
    assert_eq!(docs_b[0].2, id_b);
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: docs_b[0].0,
            result: Ok(sample_document_bundle()),
        },
    );
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.visual_host.mounts().len(), 2);
    assert_eq!(opened.rt.native_views().len(), 2);
    assert!(find(&opened.rt, &activate_b).is_none());
}

#[test]
fn static_visual_display_keeps_still_runs_no_scripts_and_preserves_text_and_mermaid() {
    let measurements = VisualMeasurements {
        viewport_width: 760,
        content_width: 760,
        content_height: 360,
        captured_height: 360,
        truncated: false,
        horizontal_overflow: false,
    };

    let mut opened = crate::testing::opened();
    opened.recorded.visual_host.set_auto_ready(true);
    let mut replies = running(&mut opened.rt);
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::Static;
            settings.visuals.preview_browser = shaman_protocol::PreviewBrowserMode::Automatic;
        }),
    );

    let session = fixtures::session();
    let session_ref = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Static visual");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let visual_id = VisualId::parse("vis_cccccccccccccccccccccccccccccccc").unwrap();
    let output_json = serde_json::to_string(&PublishVisualResult {
        visual_id: visual_id.clone(),
        title: "Latency chart".to_owned(),
        description: "Build latency stayed under 2 seconds across all targets.".to_owned(),
        markdown_reference: visual_id.markdown_reference("Latency chart"),
        measurements,
        document_bytes: 2048,
        still_bytes: 8192,
        assets: Vec::new(),
    })
    .unwrap();
    fixtures::act(
        &mut snapshot,
        Activity::ToolCall {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Completed,
            name: PUBLISH_VISUAL_TOOL.to_owned(),
            server: Some(BROKER_SERVER_NAME.to_owned()),
            input: "{\"title\":\"Latency chart\"}".to_owned(),
            input_truncated: false,
            output: output_json,
            output_truncated: false,
            omitted_parts: 0,
            read: None,
            pictures: Vec::new(),
            progress: None,
        },
    );
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!(
            "Architecture:\n\n```mermaid\ngraph LR\n  A[Client] --> B[Server]\n```\n\nMeasured timings:\n\n{}",
            visual_id.markdown_reference("Latency chart"),
        ),
    );
    let listed = fixtures::listed(&session, "Static visual");
    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            fixtures::listing(window, vec![listed]);
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);

    let asks = asked(&mut replies);
    let still_req = asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualStill { request, .. }) => Some(*request),
            _ => None,
        })
        .expect("still preview is fetched in Static mode");
    assert!(
        !asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::FetchVisualDocument { .. })
        )),
        "Static mode never fetches visual documents for inline execution"
    );
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: still_req,
            result: Ok(VisualStillBytes(Arc::from(solid_png(
                760,
                360,
                [0x24, 0x5c, 0x99],
            )))),
        },
    );
    opened.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut opened.rt);

    let msg_unit = UnitKey::Message(msg_id).to_string();
    let card_key = inline_card_key(&msg_unit, 0);
    assert_eq!(
        element(&opened.rt, &inline_preview_key(&card_key)).role,
        "image"
    );
    assert_eq!(
        text_of(&opened.rt, &inline_description_key(&card_key)),
        "Build latency stayed under 2 seconds across all targets."
    );
    assert!(find(&opened.rt, &super::inline_activate_key(&card_key)).is_none());
    assert!(find(&opened.rt, &super::inline_restart_key(&card_key)).is_none());
    assert!(find(&opened.rt, &super::inline_live_key(&card_key)).is_none());
    assert!(opened.recorded.visual_host.mounts().is_empty());
    assert!(opened.rt.native_views().is_empty());

    // Programmatic activation command is refused in Static mode and mounts nothing.
    opened.rt.update({
        let card = card_key.clone();
        let reference = session_ref.clone();
        let id = visual_id.clone();
        move |window, tx| {
            window.dispatch_visual_activate(card, reference, id, tx);
        }
    });
    settle(&mut opened.rt);
    assert!(opened.recorded.visual_host.mounts().is_empty());
    assert!(opened.rt.native_views().is_empty());
    assert!(visual_document_fetches(&mut replies).is_empty());

    // Mermaid diagram in the same message continues rendering natively, independent of visuals.display.
    let mermaid_toggle = crate::mermaid::toggle_key(&msg_unit, 0);
    assert!(
        find(&opened.rt, &mermaid_toggle).is_some(),
        "Mermaid diagram stays rendered in Static visual display mode"
    );

    // Switching live from Static -> Interactive (when no document was ever cached) immediately
    // fetches the immutable document bundle and mounts the live interactive view without
    // disturbing Mermaid.
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::Interactive;
        }),
    );
    settle(&mut opened.rt);
    let live_docs = visual_document_fetches(&mut replies);
    assert_eq!(live_docs.len(), 1);
    assert_eq!(live_docs[0].2, visual_id);
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: live_docs[0].0,
            result: Ok(sample_document_bundle()),
        },
    );
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.visual_host.mounts().len(), 1);
    assert_eq!(opened.rt.native_views().len(), 1);
    assert!(find(&opened.rt, &mermaid_toggle).is_some());
}

#[test]
fn live_visual_display_setting_changes_apply_to_open_visuals_and_session_reopening() {
    let measurements = VisualMeasurements {
        viewport_width: 760,
        content_width: 760,
        content_height: 360,
        captured_height: 360,
        truncated: false,
        horizontal_overflow: false,
    };
    let (mut opened, mut replies, session_ref, msg_id, _visual_id) =
        open_session_with_placed_visual(measurements, |recorded| {
            recorded.visual_host.set_auto_ready(true);
        });

    let msg_unit = UnitKey::Message(msg_id).to_string();
    let card_key = inline_card_key(&msg_unit, 0);
    let preview_key = inline_preview_key(&card_key);
    let activate_key = super::inline_activate_key(&card_key);
    let restart_key = super::inline_restart_key(&card_key);

    let initial_asks = asked(&mut replies);
    let still_req = initial_asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualStill { request, .. }) => Some(*request),
            _ => None,
        })
        .unwrap();
    let doc_req = initial_asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualDocument { request, .. }) => Some(*request),
            _ => None,
        })
        .unwrap();
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: still_req,
            result: Ok(VisualStillBytes(Arc::from(solid_png(
                760,
                360,
                [0x24, 0x5c, 0x99],
            )))),
        },
    );
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: doc_req,
            result: Ok(sample_document_bundle()),
        },
    );
    opened.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.visual_host.mounts().len(), 1);
    assert_eq!(opened.rt.native_views().len(), 1);
    assert!(find(&opened.rt, &restart_key).is_some());

    // Live switch: Interactive -> On demand tears down the open web view and shows still + Activate.
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::OnDemand;
        }),
    );
    settle(&mut opened.rt);
    assert!(opened.recorded.visual_host.mounts()[0].dropped);
    assert!(opened.rt.native_views().is_empty());
    assert_eq!(element(&opened.rt, &preview_key).role, "image");
    assert_eq!(element(&opened.rt, &activate_key).role, "button");
    assert!(find(&opened.rt, &restart_key).is_none());

    // Activating in On demand remounts immediately using the cached immutable document bundle.
    press(&mut opened.rt, &activate_key);
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.visual_host.mounts().len(), 2);
    assert!(!opened.recorded.visual_host.mounts()[1].dropped);
    assert_eq!(opened.rt.native_views().len(), 1);
    assert!(find(&opened.rt, &activate_key).is_none());
    assert!(find(&opened.rt, &restart_key).is_some());

    // Live switch: On demand (activated) -> Static tears down immediately with no activation control.
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::Static;
        }),
    );
    settle(&mut opened.rt);
    assert!(opened.recorded.visual_host.mounts()[1].dropped);
    assert!(opened.rt.native_views().is_empty());
    assert_eq!(element(&opened.rt, &preview_key).role, "image");
    assert!(find(&opened.rt, &activate_key).is_none());
    assert!(find(&opened.rt, &restart_key).is_none());

    // Live switch: Static -> On demand shows Activate without mounting any web view.
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::OnDemand;
        }),
    );
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.visual_host.mounts().len(), 2);
    assert!(opened.rt.native_views().is_empty());
    assert!(find(&opened.rt, &activate_key).is_some());

    // Live switch: On demand -> Interactive mounts automatically even if server authoring is disabled.
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::Interactive;
            settings.visuals.preview_browser = shaman_protocol::PreviewBrowserMode::Disabled;
        }),
    );
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.visual_host.mounts().len(), 3);
    assert!(!opened.recorded.visual_host.mounts()[2].dropped);
    assert_eq!(opened.rt.native_views().len(), 1);
    assert!(find(&opened.rt, &restart_key).is_some());

    // Switch back to On demand, activate, leave the Session, and reopen it:
    // reopening starts fresh on the still awaiting activation rather than auto-running scripts.
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::OnDemand;
        }),
    );
    settle(&mut opened.rt);
    press(&mut opened.rt, &activate_key);
    settle(&mut opened.rt);
    assert_eq!(opened.recorded.visual_host.mounts().len(), 4);
    assert_eq!(opened.rt.native_views().len(), 1);

    let snapshot_for_reopen = opened.rt.state.model.open().snapshot().unwrap().clone();
    opened.rt.update(|window, _| {
        window.new_session();
    });
    settle(&mut opened.rt);
    assert!(opened.recorded.visual_host.mounts()[3].dropped);
    assert!(opened.rt.native_views().is_empty());

    opened.rt.update({
        let reference = session_ref.clone();
        move |window, _| {
            window.open_session(reference);
        }
    });
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref,
            snapshot: Box::new(snapshot_for_reopen),
        },
    );
    settle(&mut opened.rt);
    assert_eq!(
        opened.recorded.visual_host.mounts().len(),
        4,
        "reopening a Session in On demand mode must not auto-mount previously activated visuals"
    );
    assert!(opened.rt.native_views().is_empty());
    assert_eq!(element(&opened.rt, &preview_key).role, "image");
    assert!(find(&opened.rt, &activate_key).is_some());
}

#[test]
fn unavailable_visual_host_respects_still_fallback_and_text_alternative_in_every_display_mode() {
    let measurements = VisualMeasurements {
        viewport_width: 760,
        content_width: 760,
        content_height: 360,
        captured_height: 360,
        truncated: false,
        horizontal_overflow: false,
    };

    for mode in [
        shaman_protocol::VisualDisplayMode::Interactive,
        shaman_protocol::VisualDisplayMode::OnDemand,
        shaman_protocol::VisualDisplayMode::Static,
    ] {
        let (mut opened, mut replies, _session_ref, msg_id, _visual_id) =
            open_session_with_placed_visual(measurements, |recorded| {
                recorded.visual_host.set_availability(
                    crate::os::VisualHostAvailability::Unavailable(
                        "Interactive visual isolation is unavailable.".to_owned(),
                    ),
                );
            });
        land(
            &mut opened.rt,
            settings_as(|settings| {
                settings.visuals.display = mode;
            }),
        );
        settle(&mut opened.rt);

        let all_asks = asked(&mut replies);
        let still_req = all_asks
            .iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::FetchVisualStill { request, .. }) => Some(*request),
                _ => None,
            })
            .expect("still preview is fetched on unavailable host");
        assert!(
            !all_asks.iter().any(|ask| matches!(
                ask,
                Ask::Runtime(RuntimeRequest::FetchVisualDocument { .. })
            )),
            "unavailable host never fetches visual documents in {mode:?}"
        );
        hand(
            &mut opened.rt,
            RuntimeEvent::VisualStillFetched {
                request: still_req,
                result: Ok(VisualStillBytes(Arc::from(solid_png(
                    760,
                    360,
                    [0x2e, 0x7d, 0x5b],
                )))),
            },
        );
        opened.rt.update(|w, _| w.visuals.wait_all_decoded());
        settle(&mut opened.rt);

        let card_key = inline_card_key(&UnitKey::Message(msg_id).to_string(), 0);
        assert_eq!(
            element(&opened.rt, &inline_preview_key(&card_key)).role,
            "image"
        );
        assert!(
            text_of(&opened.rt, &inline_description_key(&card_key))
                .contains("Interactive chart comparing build latencies"),
            "text alternative preserved in {mode:?}"
        );
        assert!(
            find(&opened.rt, &super::inline_activate_key(&card_key)).is_none(),
            "unavailable host never offers misleading activation action in {mode:?}"
        );
        assert!(find(&opened.rt, &super::inline_live_key(&card_key)).is_none());
        assert!(opened.recorded.visual_host.mounts().is_empty());
        assert!(opened.rt.native_views().is_empty());
    }
}

#[test]
fn visual_on_demand_debug_scene_draws_still_and_accessible_activation_action() {
    let mut opened = crate::testing::opened();
    pose(&mut opened.rt, "visual-on-demand");
    settle(&mut opened.rt);

    let msg_id = opened
        .rt
        .state
        .model
        .open()
        .snapshot()
        .unwrap()
        .messages
        .iter()
        .find(|m| m.role == MessageRole::Agent)
        .unwrap()
        .id;
    let card_key = inline_card_key(&UnitKey::Message(msg_id).to_string(), 0);
    assert_eq!(
        element(&opened.rt, &inline_preview_key(&card_key)).role,
        "image"
    );
    let activate_btn = element(&opened.rt, &super::inline_activate_key(&card_key));
    assert_eq!(activate_btn.role, "button");
    assert_eq!(
        activate_btn.label.as_deref(),
        Some("Load interactive visual: Build latency explorer")
    );
    assert!(
        text_of(&opened.rt, &inline_description_key(&card_key))
            .contains("Interactive chart comparing p50 and p95 build times across targets.")
    );
    assert!(opened.rt.native_views().is_empty());
}

fn focused(rt: &rune::Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

#[test]
fn on_demand_activation_recovers_and_retries_after_document_fetch_or_mount_failure() {
    let measurements = VisualMeasurements {
        viewport_width: 760,
        content_width: 760,
        content_height: 240,
        captured_height: 240,
        truncated: false,
        horizontal_overflow: false,
    };

    let (mut opened, mut replies, _session_ref, msg_id, visual_id) =
        open_session_with_placed_visual(measurements, |recorded| {
            recorded.visual_host.set_auto_ready(true);
        });
    // Start cleanly in On demand mode before delivering any document bundle.
    land(
        &mut opened.rt,
        settings_as(|settings| {
            settings.visuals.display = shaman_protocol::VisualDisplayMode::OnDemand;
        }),
    );
    settle(&mut opened.rt);
    let initial_asks = asked(&mut replies);
    let still_req = initial_asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::FetchVisualStill { request, .. }) => Some(*request),
            _ => None,
        })
        .expect("still fetched");
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: still_req,
            result: Ok(VisualStillBytes(Arc::from(solid_png(
                760,
                240,
                [0x24, 0x5c, 0x99],
            )))),
        },
    );
    opened.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut opened.rt);

    let msg_unit = UnitKey::Message(msg_id).to_string();
    let card_key = inline_card_key(&msg_unit, 0);
    let preview_key = inline_preview_key(&card_key);
    let activate_key = super::inline_activate_key(&card_key);
    let restart_key = super::inline_restart_key(&card_key);

    assert!(find(&opened.rt, &activate_key).is_some());

    // 1. Document fetch failure (including non-transient failure):
    //    restores "Load interactive", keeps the stored still, announces the failure,
    //    and allows an immediate explicit retry.
    press(&mut opened.rt, &activate_key);
    settle(&mut opened.rt);
    assert!(find(&opened.rt, &activate_key).is_none());
    let first_doc = visual_document_fetches(&mut replies);
    assert_eq!(first_doc.len(), 1);
    assert_eq!(first_doc[0].2, visual_id);

    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: first_doc[0].0,
            result: Err(
                shaman_client_model::visuals::VisualDocumentFailure::Refused(
                    "Visual bundle unavailable".to_owned(),
                ),
            ),
        },
    );
    settle(&mut opened.rt);

    assert!(
        find(&opened.rt, &activate_key).is_some(),
        "Load interactive returns after a document fetch failure"
    );
    assert_eq!(element(&opened.rt, &preview_key).role, "image");
    assert!(opened.recorded.visual_host.mounts().is_empty());
    assert!(opened.rt.native_views().is_empty());
    let fetch_a11y = opened.rt.accessibility_json().to_string();
    assert!(
        fetch_a11y.contains("Visual bundle unavailable"),
        "document fetch failure reason is announced: {fetch_a11y}"
    );

    // 2. Explicit retry clears prior doc_failures and dispatches a fresh document fetch.
    //    Simulate a host mount failure when that bundle arrives:
    //    restores "Load interactive", announces the failure, and allows a second retry.
    opened
        .recorded
        .visual_host
        .set_fail_mounts(Some("sandbox setup failed".to_owned()));
    press(&mut opened.rt, &activate_key);
    settle(&mut opened.rt);
    let retry_doc = visual_document_fetches(&mut replies);
    assert_eq!(
        retry_doc.len(),
        1,
        "explicit activation clears prior doc_failures and dispatches a fresh fetch"
    );
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualDocumentFetched {
            request: retry_doc[0].0,
            result: Ok(sample_document_bundle()),
        },
    );
    settle(&mut opened.rt);

    assert!(
        find(&opened.rt, &activate_key).is_some(),
        "Load interactive returns after a mount failure"
    );
    assert_eq!(element(&opened.rt, &preview_key).role, "image");
    assert!(opened.rt.native_views().is_empty());
    let mount_a11y = opened.rt.accessibility_json().to_string();
    assert!(
        mount_a11y.contains("sandbox setup failed"),
        "mount failure reason is announced: {mount_a11y}"
    );

    // 3. Clearing the host failure and retrying mounts cleanly and reaches Ready live state.
    opened.recorded.visual_host.set_fail_mounts(None);
    press(&mut opened.rt, &activate_key);
    settle(&mut opened.rt);
    assert_eq!(opened.rt.native_views().len(), 1);
    assert!(find(&opened.rt, &activate_key).is_none());
    assert!(find(&opened.rt, &restart_key).is_some());
}

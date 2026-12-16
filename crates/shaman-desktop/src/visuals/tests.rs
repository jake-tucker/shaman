use std::sync::Arc;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::events::SessionEvent;
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_model::transcript::UnitKey;
use shaman_client_model::visuals::{VisualStillBytes, VisualStillFailure, VisualStillRequest};
use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, BROKER_SERVER_NAME, GroupPosture, MessageRole,
    MessageStatus, Outlook, PUBLISH_VISUAL_TOOL, PublishVisualResult, SessionChange,
    SessionReference, SessionRevision, SessionUpdate, TextSelectionPlainText, ToolCallVisibility,
    TranscriptItem, TurnId, TurnStatus, VisualId, VisualMeasurements,
};

use super::{
    VIEWER_CLOSE_KEY, VIEWER_DESCRIPTION_KEY, VIEWER_ERROR_KEY, VIEWER_IMAGE_KEY, VIEWER_RETRY_KEY,
    VIEWER_SCRIM_KEY, VIEWER_TITLE_KEY, inline_card_key, inline_description_key, inline_expand_key,
    inline_preview_key, inline_title_key, open_button_key, unresolved_card_key,
};
use crate::fixtures;
use crate::pictures::assets::solid_png;
use crate::run::Ask;
use crate::testing::{
    Opened, asked, element, find, hand, land, pose, press, running, settings_as, text_of,
};
use crate::transcript::{line_key, opened_key};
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
    let fetches = visual_fetches(&mut replies);
    assert_eq!(fetches.len(), 1);
    assert_eq!(fetches[0].1, session_ref);
    assert_eq!(fetches[0].2, vis_id);

    // Deliver the PNG and verify the inline still renders ready, then Expand opens the viewer.
    let png = solid_png(760, 320, [0x24, 0x5c, 0x99]);
    hand(
        &mut opened.rt,
        RuntimeEvent::VisualStillFetched {
            request: fetches[0].0,
            result: Ok(VisualStillBytes(Arc::from(png))),
        },
    );
    opened.rt.update(|w, _| w.visuals.wait_all_decoded());
    settle(&mut opened.rt);
    let preview = element(&opened.rt, &inline_preview_key(&card_key));
    assert_eq!(preview.role, "image");
    assert!(!preview.busy);

    press(&mut opened.rt, &inline_expand_key(&msg_unit, 0));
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
    // Raw HTML never becomes a second visual card.
    assert!(find(&opened.rt, &inline_card_key(&msg2_unit, 1)).is_none());

    // Foreign reference renders as a readable unresolved label and never triggers a fetch.
    let unresolved_key = unresolved_card_key(&msg2_unit, 0);
    assert!(find(&opened.rt, &unresolved_key).is_some());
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
    fixtures::say(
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
    let unplaced_a_unit = UnitKey::UnplacedVisual(pub_a).to_string();
    let unplaced_b_unit = UnitKey::UnplacedVisual(pub_b).to_string();

    // vis_b is placed in the final answer (no duplicate fallback), vis_a is preserved below it,
    // and the actual final agent message prose stays intact.
    assert!(
        text_of(&opened.rt, &format!("{final_unit}-s0")).contains("Final answer:"),
        "actual final agent message prose must stay intact"
    );
    assert!(find(&opened.rt, &inline_card_key(&final_unit, 0)).is_some());
    assert!(find(&opened.rt, &unplaced_a_unit).is_some());
    assert!(
        find(&opened.rt, &unplaced_b_unit).is_none(),
        "already-placed vis_b must not produce a duplicate fallback row"
    );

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

    // Replaying the session snapshot after reconnect preserves the exact same state.
    hand(
        &mut opened.rt,
        RuntimeEvent::SessionAttached {
            reference: session_ref,
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut opened.rt);
    assert!(find(&opened.rt, &inline_card_key(&final_unit, 0)).is_some());
    assert!(find(&opened.rt, &unplaced_a_unit).is_some());
    let fetched_ids: Vec<VisualId> = visual_fetches(&mut replies)
        .into_iter()
        .map(|(_, _, id)| id)
        .collect();
    assert!(fetched_ids.contains(&vis_a) || fetched_ids.is_empty());
    let _ = vis_b;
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
    let before_el = element(&opened.rt, &format!("{msg_unit}-s0"));
    let after_el = element(&opened.rt, &format!("{msg_unit}-s2"));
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

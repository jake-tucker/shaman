use std::sync::Arc;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_model::transcript::UnitKey;
use shaman_client_model::visuals::{VisualStillBytes, VisualStillFailure, VisualStillRequest};
use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, BROKER_SERVER_NAME, GroupPosture, Outlook,
    PUBLISH_VISUAL_TOOL, PublishVisualResult, SessionReference, TranscriptItem, TurnStatus,
    VisualId, VisualMeasurements,
};

use super::{
    VIEWER_CLOSE_KEY, VIEWER_DESCRIPTION_KEY, VIEWER_ERROR_KEY, VIEWER_IMAGE_KEY, VIEWER_RETRY_KEY,
    VIEWER_SCRIM_KEY, VIEWER_TITLE_KEY, open_button_key,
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

//! A Picture a Tool Call returned (ADR-0088): kept as the Tool Call settles
//! and before its completion is published, where an Attachment's bytes are
//! kept, said on the Tool Call, joined to the Session it stands in and
//! fetched by id over the Attachment's route, through a real Server and the
//! controlled Provider, whose events stand for any Provider's.

use crate::session_integration::{
    failing_provider_support::FailingProviderRuntime,
    support::{
        WorkingTurn, interrupt, read_session, read_session_until, the_subagent_row,
        working_turn_with_timings,
    },
};
use crate::support::{PROGRESS_DEADLINE, attachments::png};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::StatusCode;
use shaman::{
    protocol::{
        Activity, ActivityStatus, PictureNotKept, PictureOutcome, RuntimeDescriptor,
        SESSION_UPDATED_EVENT, SessionChange, SessionId, SessionSnapshot, SessionUpdate,
    },
    provider::{
        ProviderActivityId, ProviderEvent, ProviderEventAttribution, ProviderSubagentId,
        ProviderToolCallStatus, ToolCallPictures,
    },
    server::{ServerClock, ServerConfig, ServerTimings},
};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

const HOUR: Duration = Duration::from_secs(60 * 60);

async fn fetched(
    descriptor: &RuntimeDescriptor,
    picture: &PictureOutcome,
) -> (StatusCode, Vec<u8>) {
    let kept = picture.kept_picture().expect("the Picture was kept");
    let response = crate::support::loopback_client()
        .get(format!(
            "{}/v1/attachments/{}",
            descriptor.base_url, kept.id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("fetch the Picture by the Attachment's route");
    let status = response.status();
    (
        status,
        response.bytes().await.expect("read the Picture").to_vec(),
    )
}

/// The pictures of the one Tool Call `snapshot` holds, and how it stands.
fn the_tool_call(snapshot: &SessionSnapshot) -> (ActivityStatus, u32, &[PictureOutcome]) {
    let [
        Activity::ToolCall {
            status,
            omitted_parts,
            pictures,
            ..
        },
    ] = &snapshot
        .activities
        .iter()
        .filter(|activity| matches!(activity, Activity::ToolCall { .. }))
        .collect::<Vec<_>>()[..]
    else {
        panic!("one Tool Call: {:?}", snapshot.activities);
    };
    (*status, *omitted_parts, pictures)
}

fn returned(parts: &[&[u8]]) -> ToolCallPictures {
    let mut pictures = ToolCallPictures::new();
    for part in parts {
        pictures.push_image(&STANDARD.encode(part));
    }
    pictures
}

async fn tool_call_starts(fixture: &WorkingTurn, attribution: ProviderEventAttribution) {
    fixture
        .provider_session
        .emit_attributed_and_wait_until_observed(
            attribution,
            ProviderEvent::ToolCallStarted {
                read: None,
                activity_id: ProviderActivityId::new("screenshot"),
                name: "screenshot".to_owned(),
                server: Some("browser".to_owned()),
                input: None,
            },
        )
        .await;
}

#[tokio::test]
async fn a_tool_calls_pictures_are_kept_before_its_completion_is_published_and_go_with_its_session()
{
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let (clock, hand) = ServerClock::manual();
    let fixture = working_turn_with_timings(
        state_dir.path(),
        "tool-call-pictures-test",
        ServerTimings::default()
            .with_attachment_grace(HOUR)
            .with_clock(clock),
    )
    .await;
    let descriptor = fixture.server.descriptor().clone();
    let events = fixture
        .client
        .get(format!(
            "{}/v1/sessions/{}/events",
            descriptor.base_url, fixture.session_id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("open the Session's stream")
        .error_for_status()
        .expect("the Session's stream opens");
    let mut events = events.bytes_stream().eventsource();

    tool_call_starts(&fixture, ProviderEventAttribution::OwningSession).await;
    let screenshot = png(64, 48);
    let again = screenshot.clone();
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::ToolCallCompleted {
            activity_id: ProviderActivityId::new("screenshot"),
            // A failed Tool Call's Pictures are kept as any other's.
            status: ProviderToolCallStatus::Failed,
            omitted_parts: 3,
            pictures: returned(&[&screenshot, b"<svg/>", &again]),
        })
        .await;

    // The completion as it is published: every id it hands over can be
    // fetched the moment a Client hears of it.
    let published = timeout(PROGRESS_DEADLINE, async {
        loop {
            let event = events
                .next()
                .await
                .expect("the Session's stream stays open")
                .expect("an event of the Session's stream");
            if event.event != SESSION_UPDATED_EVENT {
                continue;
            }
            let update = serde_json::from_str::<SessionUpdate>(&event.data).expect("an update");
            let completion = update.changes.into_iter().find_map(|change| match change {
                SessionChange::ToolCallStatusChanged { pictures, .. } => Some(pictures),
                _ => None,
            });
            if let Some(pictures) = completion {
                break pictures;
            }
        }
    })
    .await
    .expect("the completion is published");
    assert_eq!(
        fetched(&descriptor, &published[0]).await,
        (StatusCode::OK, screenshot.clone())
    );

    let snapshot = read_session(&descriptor, fixture.session_id).await;
    let (status, omitted_parts, pictures) = the_tool_call(&snapshot);
    assert_eq!(status, ActivityStatus::Failed);
    assert_eq!(
        omitted_parts, 3,
        "every part that is no text is still counted"
    );
    assert_eq!(pictures, &published[..]);
    assert_eq!(pictures.len(), 3, "an entry for every picture part");
    assert_eq!(
        pictures[0].kept_picture().map(|kept| kept.byte_length),
        Some(screenshot.len() as u64)
    );
    assert_eq!(
        pictures[1].reason_not_kept(),
        Some(PictureNotKept::NotAnImage)
    );
    assert_eq!(pictures[2], pictures[0], "the same bytes are one Picture");
    let pictures = pictures.to_vec();

    let session_id = fixture.session_id;
    let WorkingTurn {
        server,
        provider_session,
        ..
    } = fixture;
    drop(provider_session);
    server.shutdown().await.expect("shut down server");

    // Kept with the Session across a restart, and gone with it.
    let (clock, hand_again) = ServerClock::manual();
    let server = crate::support::enabled_server::spawn_with_provider_and_timings(
        ServerConfig::new(state_dir.path(), "tool-call-pictures-test").expect("configure server"),
        Arc::new(FailingProviderRuntime),
        ServerTimings::default()
            .with_attachment_grace(HOUR)
            .with_clock(clock),
    )
    .await
    .expect("spawn the server again");
    let descriptor = server.descriptor().clone();
    let restored = read_session(&descriptor, session_id).await;
    assert_eq!(the_tool_call(&restored).2, &pictures[..]);
    assert_eq!(fetched(&descriptor, &pictures[0]).await.0, StatusCode::OK);
    drop(hand);
    hand_again.advance(HOUR + Duration::from_secs(60));
    let deleted = crate::support::loopback_client()
        .delete(format!("{}/v1/sessions/{session_id}", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("delete the Session");
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        fetched(&descriptor, &pictures[0]).await.0,
        StatusCode::NOT_FOUND,
        "a Picture goes with its Session"
    );
    server.shutdown().await.expect("shut down server");
}

/// A native Subagent's Tool Call keeps its Pictures in the Subagent's own
/// Session: its row stands there alone, and the Picture is joined to the
/// Session tree, so it outlives its grace across a restart, whose sweep takes
/// every Attachment no Session is joined to, and goes when the tree is
/// deleted. That it is the Subagent's Session and not its parent's the tree
/// is joined through is held by storage's own test, which tells the two
/// apart where the routes cannot: a Subagent's Session goes only with its
/// parent's (`a_tool_calls_pictures_join_the_session_holding_it_and_no_other`).
#[tokio::test]
async fn a_native_subagents_tool_call_keeps_its_pictures_in_the_subagents_own_session() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let (clock, hand) = ServerClock::manual();
    let fixture = working_turn_with_timings(
        state_dir.path(),
        "tool-call-pictures-subagent-test",
        ServerTimings::default()
            .with_attachment_grace(HOUR)
            .with_clock(clock),
    )
    .await;
    let subagent = ProviderSubagentId::new("task-1");
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: subagent.clone(),
            name: "Explore".to_owned(),
            description: "Look at the page".to_owned(),
            delegation: None,
        })
        .await;
    let parent = read_session(fixture.server.descriptor(), fixture.session_id).await;
    let Activity::Subagent {
        session_id: child_id,
        ..
    } = the_subagent_row(&parent)
    else {
        unreachable!()
    };
    let child_id: SessionId = *child_id;
    let attribution = ProviderEventAttribution::Subagent(subagent);
    tool_call_starts(&fixture, attribution.clone()).await;
    fixture
        .provider_session
        .emit_attributed_and_wait_until_observed(
            attribution,
            ProviderEvent::ToolCallCompleted {
                activity_id: ProviderActivityId::new("screenshot"),
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 1,
                pictures: returned(&[&png(10, 10)]),
            },
        )
        .await;

    let child = read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        child_id,
        "the Subagent's Tool Call settles",
        |snapshot| {
            snapshot.activities.iter().any(|activity| {
                matches!(activity, Activity::ToolCall { status, .. } if *status == ActivityStatus::Completed)
            })
        },
    )
    .await;
    let (_, _, pictures) = the_tool_call(&child);
    assert_eq!(pictures.len(), 1);
    let pictures = pictures.to_vec();
    let parent = read_session(fixture.server.descriptor(), fixture.session_id).await;
    assert!(
        !parent
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::ToolCall { .. })),
        "the Tool Call stands in the Subagent's Session alone"
    );

    let parent_id = fixture.session_id;
    let WorkingTurn {
        server,
        provider_session,
        ..
    } = fixture;
    drop(provider_session);
    server.shutdown().await.expect("shut down server");

    // Past the Picture's grace, a restart sweeps every Attachment no Session
    // is joined to.
    let (clock, hand_again) = ServerClock::manual();
    drop(hand);
    hand_again.advance(HOUR + Duration::from_secs(60));
    let server = crate::support::enabled_server::spawn_with_provider_and_timings(
        ServerConfig::new(state_dir.path(), "tool-call-pictures-subagent-test")
            .expect("configure server"),
        Arc::new(FailingProviderRuntime),
        ServerTimings::default()
            .with_attachment_grace(HOUR)
            .with_clock(clock),
    )
    .await
    .expect("spawn the server again");
    let descriptor = server.descriptor().clone();
    assert_eq!(
        the_tool_call(&read_session(&descriptor, child_id).await).2,
        &pictures[..]
    );
    assert_eq!(
        fetched(&descriptor, &pictures[0]).await.0,
        StatusCode::OK,
        "a joined Picture outlives its grace"
    );

    let deleted = crate::support::loopback_client()
        .delete(format!("{}/v1/sessions/{parent_id}", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("delete the Session tree");
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        fetched(&descriptor, &pictures[0]).await.0,
        StatusCode::NOT_FOUND,
        "a Picture goes with the Session it is joined to"
    );
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_tool_call_that_never_completes_holds_no_picture() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn_with_timings(
        state_dir.path(),
        "tool-call-pictures-interrupt-test",
        ServerTimings::default(),
    )
    .await;
    tool_call_starts(&fixture, ProviderEventAttribution::OwningSession).await;
    let (response, ()) = tokio::join!(
        interrupt(
            &fixture.client,
            fixture.server.descriptor(),
            fixture.session_id
        ),
        async {
            timeout(PROGRESS_DEADLINE, fixture.provider_session.next_interrupt())
                .await
                .expect("the interrupt reaches the Provider")
                .succeed();
        }
    );
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    let snapshot = read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        fixture.session_id,
        "the Turn settles",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;
    let (status, omitted_parts, pictures) = the_tool_call(&snapshot);
    assert_eq!(status, ActivityStatus::Interrupted);
    assert_eq!(omitted_parts, 0);
    assert!(pictures.is_empty());

    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// A picture part named by a file, as Codex's `view_image` and a generated
/// picture with no bytes hand one over, is read as the Tool Call settles and
/// before its completion is published, and kept as any other; one the Server
/// cannot read says why. A text its Provider cut short is said to be.
#[tokio::test]
async fn a_file_a_tool_call_names_is_read_as_it_settles_and_kept() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixture = working_turn_with_timings(
        state_dir.path(),
        "tool-call-picture-files-test",
        ServerTimings::default(),
    )
    .await;
    let descriptor = fixture.server.descriptor().clone();
    let files = tempfile::tempdir().expect("create a directory to read");
    let viewed = png(32, 16);
    let path = files.path().join("chart.png");
    std::fs::write(&path, &viewed).expect("write the viewed file");

    tool_call_starts(&fixture, ProviderEventAttribution::OwningSession).await;
    let mut pictures = ToolCallPictures::new();
    pictures.push_file(path.to_str().expect("a path of text"));
    pictures.push_file(files.path().join("gone.png").to_str().unwrap());
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::ToolCallOutputDelta {
            activity_id: ProviderActivityId::new("screenshot"),
            content: r#"{"content":[{"type":"text","text":"…"#.to_owned(),
        })
        .await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::ToolCallOutputTruncated {
            activity_id: ProviderActivityId::new("screenshot"),
        })
        .await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::ToolCallCompleted {
            activity_id: ProviderActivityId::new("screenshot"),
            status: ProviderToolCallStatus::Completed,
            omitted_parts: 2,
            pictures,
        })
        .await;

    // The file is read before the completion is published, after the event
    // is taken from the Provider.
    let snapshot = read_session_until(
        &fixture.client,
        &descriptor,
        fixture.session_id,
        "the Tool Call settles",
        |snapshot| the_tool_call(snapshot).0 != ActivityStatus::Active,
    )
    .await;
    let (status, omitted_parts, pictures) = the_tool_call(&snapshot);
    assert_eq!((status, omitted_parts), (ActivityStatus::Completed, 2));
    assert_eq!(
        pictures[0].kept_picture().map(|kept| kept.byte_length),
        Some(viewed.len() as u64)
    );
    assert_eq!(pictures[1].reason_not_kept(), Some(PictureNotKept::NoFile));
    assert_eq!(
        fetched(&descriptor, &pictures[0]).await,
        (StatusCode::OK, viewed)
    );
    assert!(
        snapshot.activities.iter().any(|activity| matches!(
            activity,
            Activity::ToolCall {
                output_truncated: true,
                ..
            }
        )),
        "the output is marked as cut short"
    );

    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// A Provider's mark that it cut a Tool Call's output short reaches the
/// Session's stream once, whether the output it sent was short or, as every
/// cut text Codex sends is, past what Shaman keeps of an output, which says
/// so as it cuts it.
#[tokio::test]
async fn a_cut_short_output_is_said_to_be_once_however_long_it_ran() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixture = working_turn_with_timings(
        state_dir.path(),
        "tool-call-cut-output-test",
        ServerTimings::default(),
    )
    .await;
    let descriptor = fixture.server.descriptor().clone();
    let events = fixture
        .client
        .get(format!(
            "{}/v1/sessions/{}/events",
            descriptor.base_url, fixture.session_id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("open the Session's stream")
        .error_for_status()
        .expect("the Session's stream opens");
    let mut events = events.bytes_stream().eventsource();

    let opening = r#"{"content":[{"type":"text","text":"#;
    for (call, output) in [
        ("short", format!("{opening}…3 chars truncated…\"}}]}}")),
        (
            "long",
            format!(
                "{opening}{}…7342995 chars truncated…{}\"}}]}}",
                "A".repeat(35_000),
                "A".repeat(35_000)
            ),
        ),
    ] {
        let activity_id = ProviderActivityId::new(call);
        for event in [
            ProviderEvent::ToolCallStarted {
                read: None,
                activity_id: activity_id.clone(),
                name: "big_picture".to_owned(),
                server: Some("pictures".to_owned()),
                input: None,
            },
            ProviderEvent::ToolCallOutputDelta {
                activity_id: activity_id.clone(),
                content: output,
            },
            ProviderEvent::ToolCallOutputTruncated {
                activity_id: activity_id.clone(),
            },
            ProviderEvent::ToolCallCompleted {
                activity_id,
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 0,
                pictures: ToolCallPictures::new(),
            },
        ] {
            fixture
                .provider_session
                .emit_and_wait_until_observed(event)
                .await;
        }

        let marks = timeout(PROGRESS_DEADLINE, async {
            let mut marks = 0;
            loop {
                let event = events
                    .next()
                    .await
                    .expect("the Session's stream stays open")
                    .expect("an event of the Session's stream");
                if event.event != SESSION_UPDATED_EVENT {
                    continue;
                }
                let update = serde_json::from_str::<SessionUpdate>(&event.data).expect("an update");
                for change in update.changes {
                    match change {
                        SessionChange::ToolCallOutputTruncated { .. } => marks += 1,
                        SessionChange::ToolCallStatusChanged { .. } => return marks,
                        _ => {}
                    }
                }
            }
        })
        .await
        .expect("the Tool Call settles");
        assert_eq!(marks, 1, "{call}: said once");
    }

    let snapshot = read_session(&descriptor, fixture.session_id).await;
    let cut = snapshot
        .activities
        .iter()
        .filter(|activity| {
            matches!(
                activity,
                Activity::ToolCall {
                    output_truncated: true,
                    ..
                }
            )
        })
        .count();
    assert_eq!(cut, 2, "both are cut short");

    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

//! A Picture a Message names (ADR-0086): read as an Agent's Message stops
//! being written, kept where an Attachment's bytes are kept, said on the
//! Message, and fetched by id over the Attachment's route, through a real
//! Server and the controlled Provider, whose events stand for any
//! Provider's.

use crate::session_integration::{
    failing_provider_support::FailingProviderRuntime,
    support::{
        WorkingTurn, interrupt, read_session, read_session_until, the_subagent_row,
        working_turn_with_timings,
    },
};
use crate::support::{PROGRESS_DEADLINE, attachments::png};
use reqwest::StatusCode;
use shaman::{
    protocol::{
        Activity, AdmitPromptRequest, InitialPrompt, Message, MessagePicture, MessageRole,
        PictureNaming, PictureNotKept, PromptDelivery, PromptId, RuntimeDescriptor, SessionId,
        SessionSnapshot,
    },
    provider::{ProviderEvent, ProviderEventAttribution, ProviderSubagentId},
    server::{ServerClock, ServerConfig, ServerTimings},
};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::time::timeout;

const HOUR: Duration = Duration::from_secs(60 * 60);

/// The Agent Messages of `snapshot` whose pictures have been read.
fn read_agent_messages(snapshot: &SessionSnapshot) -> Vec<&Message> {
    snapshot
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::Agent && !message.pictures.is_empty())
        .collect()
}

async fn fetched(
    descriptor: &RuntimeDescriptor,
    picture: &MessagePicture,
) -> (StatusCode, Vec<u8>) {
    let kept = picture.kept().expect("the Picture was kept");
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

/// Writes `message` as the fixture's Agent's, attributed as `attribution`.
async fn agent_writes(fixture: &WorkingTurn, attribution: ProviderEventAttribution, message: &str) {
    for event in [
        ProviderEvent::AgentMessageStarted,
        ProviderEvent::AgentMessageDelta {
            content: message.to_owned(),
        },
        ProviderEvent::AgentMessageCompleted,
    ] {
        fixture
            .provider_session
            .emit_attributed_and_wait_until_observed(attribution.clone(), event)
            .await;
    }
}

async fn execution_directory(fixture: &WorkingTurn) -> std::path::PathBuf {
    read_session(fixture.server.descriptor(), fixture.session_id)
        .await
        .session
        .execution_directory
        .path
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("a file has a directory")).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Reads the Session until an Agent Message of it has had its pictures read.
async fn pictures_read(fixture: &WorkingTurn, session_id: SessionId) -> SessionSnapshot {
    read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        session_id,
        "an Agent Message's pictures are read",
        |snapshot| !read_agent_messages(snapshot).is_empty(),
    )
    .await
}

#[tokio::test]
async fn a_message_keeps_the_pictures_it_names_and_a_client_fetches_them_by_id() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let elsewhere = tempfile::tempdir().expect("create a directory outside the Workspace");
    let (clock, hand) = ServerClock::manual();
    let fixture = working_turn_with_timings(
        state_dir.path(),
        "message-pictures-test",
        ServerTimings::default()
            .with_attachment_grace(HOUR)
            .with_clock(clock),
    )
    .await;
    let directory = execution_directory(&fixture).await;
    let shown = png(64, 48);
    let linked = png(32, 16);
    let spanned = png(8, 4);
    write(&directory.join("docs/shown chart.png"), &shown);
    let screenshot = elsewhere.path().join("screens/linked.png");
    write(&screenshot, &linked);
    // Written with `/` between its parts, as an Agent writes a link's
    // destination: CommonMark takes a backslash before punctuation, such as
    // the `.` that opens a temporary directory's name, for an escape.
    let screenshot_name = screenshot
        .to_str()
        .expect("a temporary path is text")
        .replace('\\', "/");
    write(&directory.join("exports/spanned.PNG"), &spanned);
    let message = format!(
        "Here it is: ![chart](<docs/shown chart.png>), saved [here](<{}>), and \
         `exports/spanned.PNG`. ![gone](docs/gone.png) `docs/gone.png` `open docs/shown chart.png`\n\n\
         ```\n![fenced](docs/shown chart.png)\n```",
        screenshot_name
    );
    agent_writes(&fixture, ProviderEventAttribution::OwningSession, &message).await;

    let snapshot = pictures_read(&fixture, fixture.session_id).await;
    let pictures = &read_agent_messages(&snapshot)[0].pictures;
    let said = pictures
        .iter()
        .map(|picture| {
            (
                picture.name(),
                picture.named_as(),
                picture.kept().map(|kept| kept.byte_length),
                picture.reason_not_kept(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        said,
        [
            (
                "docs/shown chart.png",
                PictureNaming::Image,
                Some(shown.len() as u64),
                None
            ),
            (
                "docs/gone.png",
                PictureNaming::Image,
                None,
                Some(PictureNotKept::NoFile)
            ),
            (
                screenshot_name.as_str(),
                PictureNaming::Link,
                Some(linked.len() as u64),
                None
            ),
            (
                "exports/spanned.PNG",
                PictureNaming::CodeSpan,
                Some(spanned.len() as u64),
                None
            ),
        ],
        "images first, then links and code spans; what yields nothing but an image has no entry"
    );
    let descriptor = fixture.server.descriptor().clone();
    for (picture, bytes) in [
        (&pictures[0], &shown),
        (&pictures[2], &linked),
        (&pictures[3], &spanned),
    ] {
        assert_eq!(
            fetched(&descriptor, picture).await,
            (StatusCode::OK, bytes.clone())
        );
    }

    // A Picture outlives its file.
    std::fs::remove_file(directory.join("docs/shown chart.png")).unwrap();
    assert_eq!(fetched(&descriptor, &pictures[0]).await.0, StatusCode::OK);

    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_session_until(
        &fixture.client,
        &descriptor,
        fixture.session_id,
        "the Turn settles",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;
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
        ServerConfig::new(state_dir.path(), "message-pictures-test").expect("configure server"),
        Arc::new(FailingProviderRuntime),
        ServerTimings::default()
            .with_attachment_grace(HOUR)
            .with_clock(clock),
    )
    .await
    .expect("spawn the server again");
    let descriptor = server.descriptor().clone();
    let restored = read_session(&descriptor, session_id).await;
    assert_eq!(&read_agent_messages(&restored)[0].pictures, pictures);
    assert_eq!(fetched(&descriptor, &pictures[2]).await.0, StatusCode::OK);
    drop(hand);
    hand_again.advance(HOUR + Duration::from_secs(60));
    let deleted = crate::support::loopback_client()
        .delete(format!("{}/v1/sessions/{session_id}", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("delete the Session");
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    for picture in [&pictures[0], &pictures[2], &pictures[3]] {
        assert_eq!(
            fetched(&descriptor, picture).await.0,
            StatusCode::NOT_FOUND,
            "a Picture goes with its Session"
        );
    }
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_subagents_message_keeps_its_pictures_in_the_subagents_own_session() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixture = working_turn_with_timings(
        state_dir.path(),
        "message-pictures-subagent-test",
        ServerTimings::default(),
    )
    .await;
    let directory = execution_directory(&fixture).await;
    write(&directory.join("docs/child.png"), &png(10, 10));
    let subagent = ProviderSubagentId::new("task-1");
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: subagent.clone(),
            name: "Explore".to_owned(),
            description: "Draw the chart".to_owned(),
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
    let child_id = *child_id;
    agent_writes(
        &fixture,
        ProviderEventAttribution::Subagent(subagent),
        "The chart is `docs/child.png`.",
    )
    .await;

    let child = pictures_read(&fixture, child_id).await;
    let pictures = &read_agent_messages(&child)[0].pictures;
    assert_eq!(pictures.len(), 1);
    assert_eq!(pictures[0].named_as(), PictureNaming::CodeSpan);
    assert_eq!(
        fetched(fixture.server.descriptor(), &pictures[0]).await.0,
        StatusCode::OK
    );
    let parent = read_session(fixture.server.descriptor(), fixture.session_id).await;
    assert!(read_agent_messages(&parent).is_empty());

    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_message_cut_off_by_an_interrupt_keeps_its_pictures_and_a_prompts_paths_are_never_read() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn_with_timings(
        state_dir.path(),
        "message-pictures-interrupt-test",
        ServerTimings::default(),
    )
    .await;
    let directory = execution_directory(&fixture).await;
    write(&directory.join("docs/cut.png"), &png(10, 10));
    write(&directory.join("docs/asked.png"), &png(20, 20));

    // A Prompt naming a picture reaches the Agent as a user Message.
    let steer = fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/prompts",
            fixture.server.descriptor().base_url,
            fixture.session_id
        ))
        .bearer_auth(&fixture.server.descriptor().token)
        .json(&AdmitPromptRequest {
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Look at ![asked](docs/asked.png) and `docs/asked.png`".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            delivery: PromptDelivery::Steer,
        })
        .send()
        .await
        .expect("admit a steer");
    assert!(steer.status().is_success(), "{}", steer.status());
    timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("the steer reaches the Provider")
        .succeed();

    for event in [
        ProviderEvent::AgentMessageStarted,
        ProviderEvent::AgentMessageDelta {
            content: "Drawing ![cut](docs/cut.png) and then".to_owned(),
        },
    ] {
        fixture
            .provider_session
            .emit_and_wait_until_observed(event)
            .await;
    }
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
    // The Provider closes the Turn as interrupted with its Message still
    // being written, which the Turn's settling completes.
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;

    let snapshot = pictures_read(&fixture, fixture.session_id).await;
    let pictures = &read_agent_messages(&snapshot)[0].pictures;
    assert_eq!(pictures.len(), 1);
    assert_eq!(pictures[0].name(), "docs/cut.png");
    assert!(pictures[0].kept().is_some());
    let prompted = snapshot
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .collect::<Vec<_>>();
    assert!(
        prompted
            .iter()
            .any(|message| message.content.contains("docs/asked.png")),
        "the steer stands as a user Message: {prompted:?}"
    );
    assert!(
        prompted.iter().all(|message| message.pictures.is_empty()),
        "a Prompt's paths are never read"
    );

    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// The time a Message's files are given is the Server's timing, and an
/// image unread when it is out could not be read.
#[tokio::test]
async fn a_message_whose_time_is_out_before_its_files_are_read_says_its_image_could_not_be_read() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let fixture = working_turn_with_timings(
        state_dir.path(),
        "message-pictures-time-test",
        ServerTimings::default().with_picture_file_reading(Duration::ZERO),
    )
    .await;
    let directory = execution_directory(&fixture).await;
    write(&directory.join("docs/a.png"), &png(10, 10));
    agent_writes(
        &fixture,
        ProviderEventAttribution::OwningSession,
        "![a](docs/a.png) `docs/a.png`",
    )
    .await;
    let snapshot = pictures_read(&fixture, fixture.session_id).await;
    let pictures = &read_agent_messages(&snapshot)[0].pictures;
    assert_eq!(pictures.len(), 1);
    assert_eq!(
        pictures[0].reason_not_kept(),
        Some(PictureNotKept::Unreadable)
    );

    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

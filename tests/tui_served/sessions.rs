//! A Session driven from the keys a reader presses to a Server in process, and drawn from what that Server says of it:
//! where the TUI and the Server meet. What the TUI draws of what it is told is tested beside it, in
//! `crates/shaman-tui/tests/tui_local`, which starts no Server.

use std::time::Duration;

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;
use shaman::{
    managed_client::{
        ManagedClient, ManagedClientConfig, ManagedEvent, RecoveryStatus, SessionEvent,
        SessionSubscription,
    },
    protocol::{
        Activity, ActivityId, AttachmentBinding, AttachmentDescriptor, CreateSessionRequest,
        ExecutionDirectory, InitialPrompt, Message, MessageId, MessageRole, MessageStatus, Prompt,
        PromptDelivery, PromptId, PromptOrder, PromptStatus, SessionChange, SessionId,
        SessionSnapshot, TextSpan, Turn, TurnId, TurnStatus,
    },
    server::{AgentOutput, ServerConfig},
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, command_for_terminal_event,
    },
};
use uuid::Uuid;

use crate::support::{
    deadlines::PROGRESS_DEADLINE, drawn::*, failing_provider::spawn_with_failing_provider,
};

/// The Session as the Server holds it once its failed first Turn has settled.
async fn settled(client: &ManagedClient, session_id: SessionId) -> SessionSnapshot {
    tokio::time::timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = client
                .read_session(session_id)
                .await
                .expect("read the session");
            if snapshot.session.working_since.is_none() {
                return snapshot;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the session settles")
}

async fn apply_next_session_event(
    application: &mut Application,
    subscription: &mut SessionSubscription,
) -> SessionEvent {
    let event = tokio::time::timeout(PROGRESS_DEADLINE, subscription.next())
        .await
        .expect("Session event arrives")
        .expect("Session stream remains open")
        .expect("Session event is valid");
    application
        .handle_event(ApplicationEvent::Session(event.clone()))
        .expect("apply session event to headless application");
    event
}

/// Applies what `subscription` says up to the change `sought` looks for, past
/// whatever else the Server has to say of the Session meanwhile.
async fn apply_session_events_until(
    application: &mut Application,
    subscription: &mut SessionSubscription,
    sought: impl Fn(&SessionChange) -> bool,
) {
    loop {
        if let SessionEvent::Updated(update) =
            apply_next_session_event(application, subscription).await
            && update.changes.iter().any(&sought)
        {
            return;
        }
    }
}

#[tokio::test]
async fn headless_application_creates_a_session_and_renders_its_first_turn_through_the_managed_client()
 {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = workspace_dir();
    let server = spawn_with_failing_provider(
        ServerConfig::new(state_dir.path(), "headless-session-test").expect("configure server"),
    )
    .await
    .expect("spawn server");
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir.path(), "headless-session-test")
            .expect("configure managed client"),
    )
    .await
    .expect("connect managed client");
    let mut application = Application::new(workspace.path(), Default::default());

    for _ in 0..2 {
        application
            .handle_event(ApplicationEvent::Managed(
                client.next().await.expect("managed event arrives"),
            ))
            .expect("handle managed event");
    }
    let landing = rendered_application_rows(&application).join("\n");
    assert!(!landing.contains("▀█▙▟█▙▟█▀"));
    assert!(landing.contains("Type a prompt"));

    for character in "Explain this workspace".chars() {
        let command = command_for_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char(character),
            KeyModifiers::NONE,
        )))
        .expect("map typed character to a semantic command");
        assert_eq!(
            application
                .handle_event(ApplicationEvent::Command(command))
                .expect("edit landing composer"),
            ApplicationTransition::Continue
        );
    }
    let submit = command_for_terminal_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )))
    .expect("map Enter to submit command");
    let ApplicationTransition::CreateSession(request) = application
        .handle_event(ApplicationEvent::Command(submit))
        .expect("submit first Prompt")
    else {
        panic!("first Prompt should request atomic Session creation");
    };
    let created = client
        .create_session(request)
        .await
        .expect("create Session through managed client");
    application
        .handle_event(ApplicationEvent::SessionCreated(created.clone()))
        .expect("transition application after Session creation");
    // The Session is answered as it is made, before its Turn has run: what
    // the stream begins with is its Turn failed only once it has.
    settled(&client, created.session.id).await;
    let mut subscription = client
        .attach_session(created.session.id)
        .await
        .expect("subscribe to created Session");
    let session_event = subscription
        .next()
        .await
        .expect("Session snapshot arrives")
        .expect("Session snapshot is valid");
    let SessionEvent::Snapshot(authoritative) = &session_event else {
        panic!("Session attach begins with an authoritative snapshot");
    };
    assert_eq!(authoritative.session.id, created.session.id);
    let authoritative = authoritative.clone();
    application
        .handle_event(ApplicationEvent::Session(session_event))
        .expect("hydrate the Session route from its stream");

    let transcript = rendered_application_rows(&application).join("\n");
    assert!(transcript.contains("Explain this workspace"));
    assert!(transcript.contains("No Provider runtime is configured"));
    assert!(
        transcript.contains(
            workspace
                .path()
                .file_name()
                .expect("Workspace name")
                .to_string_lossy()
                .as_ref()
        )
    );

    let mut observer = Application::new(workspace.path(), Default::default());
    observer
        .handle_event(ApplicationEvent::SessionAttached(
            authoritative.as_ref().clone(),
        ))
        .expect("attach an independent observer to the Session");
    observer
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Observer-only draft".to_owned(),
        )))
        .expect("edit the observer's local draft");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Keep this unsent draft".to_owned(),
        )))
        .expect("edit the client-local Session draft");
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            authoritative.as_ref().clone(),
        )))
        .expect("rehydrate the Session from a fresh snapshot");
    let with_draft = rendered_application_rows(&application).join("\n");
    let observer_with_draft = rendered_application_rows(&observer).join("\n");
    assert!(with_draft.contains("Keep this unsent draft"));
    assert!(!with_draft.contains("Observer-only draft"));
    assert!(observer_with_draft.contains("Observer-only draft"));
    assert!(!observer_with_draft.contains("Keep this unsent draft"));

    let replacement_instance = Uuid::new_v4();
    let original_instance = server.descriptor().instance_id;
    let mut attached_with_landing_draft = Application::new(workspace.path(), Default::default());
    attached_with_landing_draft
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(original_instance, server.descriptor().pid),
        )))
        .expect("connect attached client to original server");
    attached_with_landing_draft
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Saved landing draft".to_owned(),
        )))
        .expect("edit separate landing draft");
    attached_with_landing_draft
        .handle_event(ApplicationEvent::SessionAttached(created.clone()))
        .expect("attach while retaining the landing draft");
    attached_with_landing_draft
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Recovered Session draft".to_owned(),
        )))
        .expect("edit attached Session draft");
    own_server_stops_answering(&mut attached_with_landing_draft);
    attached_with_landing_draft
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(replacement_instance, 84_848),
        )))
        .expect("connect attached client to replacement");
    let stayed = rendered_application_rows(&attached_with_landing_draft).join("\n");
    assert!(
        stayed.contains("Recovered Session draft"),
        "the Session's draft stays in its composer: {stayed}"
    );
    assert!(
        !stayed.contains("Saved landing draft"),
        "the Landing's draft is left where it was: {stayed}"
    );

    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            RecoveryStatus {
                attempt: 1,
                retry_in: Duration::ZERO,
                unreachable: None,
            },
        )))
        .expect("handle replacement recovery");
    let replacement_transition = application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(replacement_instance, 84_848),
        )))
        .expect("handle replacement connection");
    assert_ne!(replacement_transition, ApplicationTransition::SessionEnded);
    // The Session keeps its id across Servers, and its stream reads it afresh
    // from the one that replaced its own.
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            authoritative.as_ref().clone(),
        )))
        .expect("read the Session afresh from the replacement");
    let after_replacement = rendered_application_rows(&application).join("\n");
    assert!(!after_replacement.contains("▀█▙▟█▙▟█▀"));
    assert!(after_replacement.contains("Keep this unsent draft"));
    assert!(
        after_replacement.contains("Shaman's server restarted. Work in progress was stopped."),
        "{after_replacement}"
    );
    assert!(!after_replacement.contains("Session ended because the shared server was replaced"));
    assert!(
        after_replacement.contains("Explain this workspace"),
        "the Session stays open: {after_replacement}"
    );

    drop(subscription);
    drop(client);
    server.shutdown().await.expect("shut down server");
}

/// `/settle` end to end: the slash command a reader types in an open Session
/// reaches a real server, and the Session it names comes back set aside.
///
/// The command is followed from the keystroke to what the server holds, which
/// is the only place the two halves meet — the transition names the Session,
/// and the server is what decides it is settled.
#[tokio::test]
async fn headless_slash_settle_sets_the_open_session_aside_on_a_real_server() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = workspace_dir();
    let server = spawn_with_failing_provider(
        ServerConfig::new(state_dir.path(), "headless-settle-test").expect("configure server"),
    )
    .await
    .expect("spawn server");
    let client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir.path(), "headless-settle-test")
            .expect("configure managed client"),
    )
    .await
    .expect("connect managed client");
    let mut application = Application::new(workspace.path(), Default::default());

    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Explain this workspace".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create session through managed client");
    let session_id = created.session.id;
    application
        .handle_event(ApplicationEvent::SessionCreated(created))
        .expect("open the created session");

    type_terminal_text(&mut application, "/settle");
    let ApplicationTransition::SettleSession {
        session: named,
        settled: set_aside,
    } = application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .expect("invoke the settle command")
    else {
        panic!("/settle in an open session should ask for that session to be set aside");
    };
    assert_eq!(
        named.session_id, session_id,
        "the command names the session the reader is in"
    );
    assert_eq!(named.origin, shaman::protocol::Origin::Local);
    assert!(
        set_aside,
        "and asks for it to be set aside rather than brought back"
    );

    let settled = client
        .settle_session(named.session_id, true)
        .await
        .expect("the server accepts the session the command named");
    assert!(
        settled.settled_at.is_some(),
        "the session the command named comes back set aside"
    );
    assert_eq!(
        client
            .list_sessions(None)
            .await
            .expect("list sessions")
            .into_iter()
            .find(|item| item.id() == session_id)
            .expect("the session remains listed")
            .settled_at(),
        settled.settled_at,
        "every listing of that session now carries the marker"
    );

    server.shutdown().await.expect("stop server");
}

#[tokio::test]
async fn streamed_agent_markdown_updates_one_unboxed_row_through_the_real_session_stream() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = workspace_dir();
    let server = spawn_with_failing_provider(
        ServerConfig::new(state_dir.path(), "headless-agent-stream-test")
            .expect("configure server"),
    )
    .await
    .expect("spawn server");
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir.path(), "headless-agent-stream-test")
            .expect("configure managed client"),
    )
    .await
    .expect("connect managed client");
    let mut application = Application::new(workspace.path(), Default::default());
    for _ in 0..2 {
        application
            .handle_event(ApplicationEvent::Managed(
                client.next().await.expect("managed event arrives"),
            ))
            .expect("handle managed event");
    }

    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
 linked_pull_requests: Vec::new(),
 session_id: None,
 preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Explain the stream\nwhile keeping this deliberately long user message elevated across every wrapped continuation of the transcript block, including its semantic left accent"
                    .to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create session");
    let session_id = created.session.id;
    let prompt_id = PromptId::new();
    let turn_id = TurnId::new();
    // Its own first Turn fails beside what is streamed here: it has before any
    // of that is, so it is in what the stream begins with.
    settled(&client, session_id).await;
    let mut subscription = client
        .subscribe_session(session_id)
        .await
        .expect("subscribe to session");
    assert!(matches!(
        apply_next_session_event(&mut application, &mut subscription).await,
        SessionEvent::Snapshot(_)
    ));

    server
        .session_event_sink()
        .publish(
            session_id,
            vec![
                SessionChange::PromptAdded {
                    prompt: Prompt {
                        id: prompt_id,
                        text: "Continue with an active agent".to_owned(),
                        delivery: PromptDelivery::Steer,
                        admission_order: PromptOrder(2),
                        status: PromptStatus::Delivered,
                        withdrawal: None,
                        taken: None,
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                        author: None,
                        refused_in: None,
                    },
                },
                SessionChange::TurnAdded {
                    turn: Turn {
                        id: turn_id,
                        prompt_id: Some(prompt_id),
                        compaction_requested: None,
                        agent: None,
                        status: TurnStatus::Active,
                        started_at: None,
                        settled_at: None,
                        last_output_at: None,
                        usage: None,
                        cost: None,
                        cost_basis: None,
                        cost_details: None,
                        model_shares: Vec::new(),
                    },
                },
                SessionChange::MessageAdded {
                    message: Message {
                        id: MessageId::new(),
                        turn_id,
                        role: MessageRole::User,
                        status: MessageStatus::Completed,
                        content: "Continue with an active agent".to_owned(),
                        pictures: Vec::new(),
                        truncated: false,
                        model: None,
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                        author: None,
                    },
                },
            ],
        )
        .await
        .expect("start an active turn for agent output");
    apply_session_events_until(&mut application, &mut subscription, |change| matches!(change, SessionChange::MessageAdded { message } if message.turn_id == turn_id)).await;

    let output = server.agent_output();
    output
        .emit(
            session_id,
            AgentOutput::Activity {
                activity: Activity::Status {
                    id: ActivityId::new(),
                    turn_id,
                    text: "Reading files".to_owned(),
                },
            },
        )
        .await
        .expect("publish status activity");
    apply_session_events_until(&mut application, &mut subscription, |change| {
        matches!(change, SessionChange::ActivityAdded { .. })
    })
    .await;

    let message_id = MessageId::new();
    output
        .emit(
            session_id,
            AgentOutput::MessageStarted {
                message_id,
                turn_id,
            },
        )
        .await
        .expect("start agent message");
    apply_session_events_until(&mut application, &mut subscription, |change| matches!(change, SessionChange::MessageAdded { message } if message.id == message_id)).await;
    output
        .emit(
            session_id,
            AgentOutput::MessageDelta {
                message_id,
                content: "# Streamed heading\n\nA *useful* [link](https://example.com) with `inline code`.\n\n- first item\n- second item\n\n```rust\nfn main() {"
                    .to_owned(),
            },
        ).await
        .expect("publish first agent message chunk");
    apply_session_events_until(&mut application, &mut subscription, |change| {
        matches!(change, SessionChange::MessageContentAppended { .. })
    })
    .await;

    let partial = rendered_application_buffer(&application, 100, 35);
    assert_eq!(
        buffer_rows(&partial)
            .iter()
            .filter(|row| row.contains("Streamed heading"))
            .count(),
        1,
        "one streamed message must render once rather than once per chunk"
    );

    output
        .emit(
            session_id,
            AgentOutput::MessageDelta {
                message_id,
                content: "\n\n    println!(\"hi\");\n}\n```\n\n<future>Readable fallback</future>"
                    .to_owned(),
            },
        )
        .await
        .expect("publish final agent message chunk");
    apply_session_events_until(&mut application, &mut subscription, |change| {
        matches!(change, SessionChange::MessageContentAppended { .. })
    })
    .await;
    output
        .emit(session_id, AgentOutput::MessageCompleted { message_id })
        .await
        .expect("complete agent message");
    apply_session_events_until(&mut application, &mut subscription, |change| {
        matches!(change, SessionChange::MessageCompleted { .. })
    })
    .await;

    let completed = rendered_application_buffer(&application, 100, 35);
    let rows = buffer_rows(&completed);
    let screen = rows.join("\n");
    for readable in [
        "Streamed heading",
        "A useful link (https://example.com) with inline code.",
        "• first item",
        "• second item",
        "fn main() {",
        "println!(\"hi\");",
        "Readable fallback",
    ] {
        assert!(
            screen.contains(readable),
            "missing rendered Markdown: {readable}"
        );
    }
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("Streamed heading"))
            .count(),
        1,
        "completion must preserve the stable message row"
    );

    let user_row = rows
        .iter()
        .position(|row| row.contains('┃') && row.contains("Explain the stream"))
        .expect("the prompt appears in the transcript, as well as the header title")
        as u16;
    let error_row = text_position(&completed, "Error:").1;
    let status_row = text_position(&completed, "Reading files").1;
    let agent_row = text_position(&completed, "Streamed heading").1;
    let code_start_row = text_position(&completed, "fn main() {").1;
    let code_after_blank_row = text_position(&completed, "println!(\"hi\");").1;
    let user_accent_column = rows[usize::from(user_row)]
        .chars()
        .position(|ch| ch == '┃')
        .expect("Prompt block accent") as u16;
    let normally_padded_width = completed.area.width.saturating_sub(4);
    let session_content_width = normally_padded_width.min(80);
    let user_block_right_edge = 2_u16
        .saturating_add(normally_padded_width.saturating_sub(session_content_width) / 2)
        .saturating_add(session_content_width.saturating_sub(1));
    assert!(user_row < error_row && error_row < status_row && status_row < agent_row);
    assert_eq!(
        code_after_blank_row,
        code_start_row + 2,
        "fenced code preserves blank lines: {:?}",
        &rows[usize::from(code_start_row)..=usize::from(code_after_blank_row)]
    );
    let accented_user_rows = (user_row..error_row)
        .filter(|row| {
            completed
                .cell((user_accent_column, *row))
                .is_some_and(|cell| cell.symbol() == "┃")
        })
        .collect::<Vec<_>>();
    assert!(
        accented_user_rows.len() >= 3,
        "source and wrapped user lines keep the block accent"
    );
    for row in accented_user_rows {
        assert_eq!(
            completed
                .cell((user_accent_column, row))
                .expect("accent cell")
                .fg,
            PANDA.primary
        );
        assert_eq!(
            completed
                .cell((user_block_right_edge, row))
                .expect("elevated row edge")
                .bg,
            PANDA.panel,
            "the inherited surface spans the full user block width"
        );
    }
    assert_eq!(text_cell(&completed, "┃").fg, PANDA.primary);
    assert_eq!(
        completed
            .cell((user_accent_column + 2, user_row))
            .unwrap()
            .bg,
        PANDA.panel
    );
    assert_eq!(text_cell(&completed, "Error:").fg, PANDA.error);
    assert_eq!(text_cell(&completed, "Reading files").fg, PANDA.muted);
    assert_eq!(text_cell(&completed, "Streamed heading").fg, PANDA.primary);
    assert!(
        text_cell(&completed, "Streamed heading")
            .modifier
            .contains(Modifier::BOLD)
    );
    assert!(
        text_cell(&completed, "useful")
            .modifier
            .contains(Modifier::ITALIC)
    );
    assert_eq!(text_cell(&completed, "link").fg, PANDA.warning);
    assert!(
        text_cell(&completed, "link")
            .modifier
            .contains(Modifier::UNDERLINED)
    );
    assert_eq!(text_cell(&completed, "inline code").fg, PANDA.success);

    drop(subscription);
    drop(client);
    drop(output);
    server.shutdown().await.expect("shut down server");
}

/// Binds `label`, found in `text`, to the Attachment `descriptor` describes.
fn bound(descriptor: &AttachmentDescriptor, text: &str, label: &str) -> AttachmentBinding {
    let start = text.find(label).expect("the label stands in the text");
    AttachmentBinding {
        attachment_id: descriptor.id.clone(),
        label: label.to_owned(),
        span: TextSpan::from(start..start + label.len()),
    }
}

/// A PNG as far as its header, which is all the Server reads of one.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend(13_u32.to_be_bytes());
    bytes.extend(b"IHDR");
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

/// What a client that uploaded nothing draws of the Session's user Message
/// reading `first`, from the Session's snapshot alone.
fn drawn_from(snapshot: SessionSnapshot, first: &str) -> Vec<String> {
    let mut application = Application::new(workspace_dir().path(), Default::default());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach the session");
    message_block(&rendered_application_buffer(&application, 32, 24), first).1
}

#[tokio::test]
async fn every_client_draws_the_same_rows_from_the_snapshot_even_after_a_restart() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let data_dir = tempfile::tempdir().expect("create isolated data directory");
    let workspace = workspace_dir();
    let channel = "attachment-transcript-test";
    let config = ServerConfig::new(state_dir.path(), channel)
        .expect("configure server")
        .with_data_dir(data_dir.path());
    let client_config = ManagedClientConfig::new(state_dir.path(), channel)
        .expect("configure managed client")
        .with_data_dir(data_dir.path());
    let server = spawn_with_failing_provider(config.clone())
        .await
        .expect("spawn server");
    let client = ManagedClient::connect(client_config.clone())
        .await
        .expect("connect managed client");
    let wide = client
        .upload_attachment(png(1280, 720))
        .await
        .expect("upload the first image");
    let tall = client
        .upload_attachment(png(90, 1600))
        .await
        .expect("upload the second image");
    let text = "Compare [Image 1] with [Image 2]";
    let session_id = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: text.to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: vec![
                    bound(&wide, text, "[Image 1]"),
                    bound(&tall, text, "[Image 2]"),
                ],
            },
            approval_posture: None,
        })
        .await
        .expect("create the session")
        .session
        .id;
    let expected = vec![
        " ┃ Compare [Image 1] with",
        " ┃ [Image 2]",
        " ┃ Image 1 · PNG · 1280×720 ·",
        " ┃ 33 B",
        " ┃ Image 2 · PNG · 90×1600 ·",
        " ┃ 33 B",
    ];

    let second = drawn_from(settled(&client, session_id).await, "Compare");
    assert_eq!(second, expected);
    server.shutdown().await.expect("stop the server");
    drop(client);

    let replacement = spawn_with_failing_provider(config)
        .await
        .expect("spawn the replacement server");
    let reconnected = ManagedClient::connect(client_config)
        .await
        .expect("reconnect managed client");
    let restored = reconnected
        .read_session(session_id)
        .await
        .expect("read the restored session");
    assert_eq!(drawn_from(restored, "Compare"), second);

    drop(reconnected);
    replacement
        .shutdown()
        .await
        .expect("stop the replacement server");
}

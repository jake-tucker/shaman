//! Transcript projection, styling, and scroll navigation.

use crate::support::deadlines::PROGRESS_DEADLINE;
use crate::tui_rendering::{
    failing_provider_support::spawn_with_failing_provider,
    support::{
        PANDA, buffer_rows, click_mouse, connected_application,
        connected_application_with_terminal_facts, failed_session_snapshot, model_descriptor,
        navigable_session_snapshot, rendered_application_buffer, rendered_application_rows_at,
        rendered_row, text_position, workspace_dir,
    },
};
use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::{Buffer, Cell},
    style::{Color, Modifier},
};
use shaman::{
    managed_client::{
        ManagedClient, ManagedClientConfig, ManagedEvent, SessionEvent, SessionSubscription,
    },
    protocol::{
        Activity, ActivityId, ActivityStatus, AppearanceSettings, CommandAutoExpand,
        CompactionTrigger, Cost, CostBasis, CreateSessionRequest, EffectiveSettings, FileChange,
        FoldPosture, GroupPosture, InitialPrompt, Message, MessageId, MessageRole, MessageStatus,
        ModelAttribution, ModelAvailability, ModelCatalog, ModelId, NativeMeter, Outlook, Prompt,
        PromptDelivery, PromptId, PromptOrder, PromptStatus, ProviderCatalogStatus, ProviderId,
        ProviderModelCatalog, ReasoningVisibility, Remote, RemoteHealth, RemoteStatus,
        SessionChange, SessionId, SessionReference, SessionRevision, SessionStatus,
        SessionTimestamp, SessionUpdate, SettingsSnapshot, ToolCallVisibility, TranscriptItem,
        TranscriptSettings, Turn, TurnId, TurnStatus, Usage, WatchOutcomeStatus,
    },
    server::{AgentOutput, ServerConfig},
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId,
        TerminalFacts,
    },
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Puts a fixture's Turn — and the Session running it — in flight, which is
/// what a reader watching that work is looking at. A settled Turn folds to its
/// marker, the subject of the Turn Fold tests, while these tests are about how
/// the entries inside a Turn disclose.
#[track_caller]
fn set_turn_in_flight(snapshot: &mut shaman::protocol::SessionSnapshot, turn_id: TurnId) {
    snapshot.session.status = SessionStatus::Active;
    snapshot
        .turns
        .iter_mut()
        .find(|turn| turn.id == turn_id)
        .expect("fixture carries the turn its activities belong to")
        .status = TurnStatus::Active;
}

#[track_caller]
fn assert_no_control_cells(buffer: &Buffer) {
    assert!(
        buffer.content().iter().all(|cell| {
            cell.symbol()
                .chars()
                .all(|character| !character.is_control() && character != '\u{7f}')
        }),
        "terminal control sequences leaked into rendered cells"
    );
}

fn text_cell<'a>(buffer: &'a Buffer, needle: &str) -> &'a Cell {
    buffer
        .cell(text_position(buffer, needle))
        .expect("rendered text position is inside the buffer")
}

const EXTENDED_SGR_PAIRS: &str = concat!(
    "\x1b[38;5;201;48;5;22mindexed pair\x1b[0m ",
    "\x1b[38;2;1;2;3;48;2;4;5;6mtruecolor pair\x1b[0m ",
);

fn assert_extended_sgr_pairs(buffer: &Buffer) {
    let indexed = text_cell(buffer, "indexed pair");
    assert_eq!(indexed.fg, Color::Indexed(201));
    assert_eq!(indexed.bg, Color::Indexed(22));
    let truecolor = text_cell(buffer, "truecolor pair");
    assert_eq!(truecolor.fg, Color::Rgb(1, 2, 3));
    assert_eq!(truecolor.bg, Color::Rgb(4, 5, 6));
}

#[test]
fn wrapped_transcript_lines_keep_source_and_list_indentation() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .expect("fixture contains an agent message")
        .content = concat!(
        "```text\n",
        "    indented-start alpha beta gamma delta epsilon zeta eta source-continuation\n",
        "```\n\n",
        "- bullet-start alpha beta gamma delta epsilon zeta eta bullet-continuation"
    )
    .to_owned();
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with wrapping Markdown");

    let buffer = rendered_application_buffer(&application, 50, 24);
    let rows = buffer_rows(&buffer);
    let continuation_column = |needle: &str| {
        rows.iter()
            .find(|row| row.contains(needle))
            .and_then(|row| row.chars().position(|character| !character.is_whitespace()))
            .unwrap_or_else(|| panic!("rendered frame contains {needle:?}")) as u16
    };
    assert_eq!(
        continuation_column("source-continuation"),
        text_position(&buffer, "indented-start").0,
        "a wrapped source line keeps its leading whitespace:\n{}",
        rows.join("\n")
    );
    assert_eq!(
        continuation_column("bullet-continuation"),
        text_position(&buffer, "bullet-start").0,
        "a wrapped list item uses a hanging indent beneath its text:\n{}",
        rows.join("\n")
    );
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

#[test]
fn terminal_input_capabilities_map_mouse_wheel_to_transcript_navigation() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), workspace.path(), 8),
        ))
        .expect("attach a long session");
    let latest = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(latest.contains("Agent section 8"));

    let mouse_event = |kind| {
        InputEvent::Mouse(MouseEvent {
            kind,
            column: 12,
            row: 6,
            modifiers: KeyModifiers::NONE,
        })
    };
    assert_eq!(
        application
            .handle_terminal_event(mouse_event(MouseEventKind::ScrollUp))
            .expect("scroll up through transcript content"),
        ApplicationTransition::Continue
    );
    let reading_history = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(reading_history.contains("Latest"));
    assert!(!reading_history.contains("Agent section 8"));

    assert_eq!(
        application
            .handle_terminal_event(mouse_event(MouseEventKind::ScrollDown))
            .expect("scroll down through transcript content"),
        ApplicationTransition::Continue
    );
}

/// The Latest hint takes a row from the Transcript, so the bottom reached while
/// it is drawn sits one row past where the Transcript was following. The wheel
/// coming back to where it left resumes following rather than stopping there
/// with the hint drawn over a last row it could as well show.
#[test]
fn wheeling_back_to_the_bottom_resumes_following_with_the_last_row_shown() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), workspace.path(), 8),
        ))
        .expect("attach a long session");
    let following = rendered_application_rows_at(&application, 72, 18);

    let wheel = |kind| {
        InputEvent::Mouse(MouseEvent {
            kind,
            column: 12,
            row: 6,
            modifiers: KeyModifiers::NONE,
        })
    };
    application
        .handle_terminal_event(wheel(MouseEventKind::ScrollUp))
        .expect("wheel up off the bottom");
    assert!(
        rendered_application_rows_at(&application, 72, 18)
            .join("\n")
            .contains("Latest ↓"),
        "a notch up leaves the bottom"
    );
    application
        .handle_terminal_event(wheel(MouseEventKind::ScrollDown))
        .expect("wheel back down to the bottom");

    assert_eq!(
        rendered_application_rows_at(&application, 72, 18),
        following,
        "a notch back down draws what was there before the wheel turned"
    );
}

#[test]
fn transcript_content_with_terminal_escapes_renders_sanitized_cells() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    ungroup(&mut application);
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .expect("fixture contains an agent message")
        .content = "Build finished: \x1b[32mok\x1b(B\x1b[m today".to_owned();
    snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::User)
        .expect("fixture contains a user message")
        .content = "\x1b[31mPrompt section 1\x1b[0m".to_owned();
    let activity_id = ActivityId::new();
    snapshot.activities.push(Activity::Command {
        read: None,
        id: activity_id,
        turn_id,
        status: ActivityStatus::Completed,
        command: "cargo test --all".to_owned(),
        cwd: None,
        output: concat!(
            "\x1b[1;31mtest result\x1b[22;32m: green-ok\x1b[0m. 78 passed;\r\n",
            "\tnext\x07\x1b[2K\x1b]0;hidden title\x07",
            "\x1bPdevice payload\x1b\\\x1b_hidden app data\x1b\\\0\x7fline"
        )
        .to_owned(),
        output_truncated: false,
        exit_status: Some(0),
    });
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with escape-laden content");
    press_leader_chord(&mut application, 'f');

    let buffer = rendered_application_buffer(&application, 90, 20);
    let screen = buffer_rows(&buffer).join("\n");
    assert!(screen.contains("Build finished: ok today"));
    assert!(screen.contains("Prompt section 1"));
    assert!(screen.contains("test result: green-ok. 78 passed;"));
    assert!(screen.contains("    nextline"));
    for hidden in ["hidden title", "device payload", "hidden app data"] {
        assert!(!screen.contains(hidden));
    }
    assert_no_control_cells(&buffer);
    assert_ne!(text_cell(&buffer, "Build finished").fg, PANDA.success);
    assert_ne!(text_cell(&buffer, "Prompt section 1").fg, PANDA.error);
    assert_eq!(text_cell(&buffer, "test result").fg, PANDA.error);
    assert!(
        text_cell(&buffer, "test result")
            .modifier
            .contains(Modifier::BOLD)
    );
    assert_eq!(text_cell(&buffer, "green-ok").fg, PANDA.success);
    assert!(
        !text_cell(&buffer, "green-ok")
            .modifier
            .contains(Modifier::BOLD)
    );
    assert_eq!(text_cell(&buffer, ". 78 passed").fg, PANDA.muted);
}

#[test]
fn default_theme_base_ansi_foregrounds_and_backgrounds_use_pandas_palette() {
    let workspace = workspace_dir();
    let application =
        application_with_ansi_palette_output(workspace.path(), TerminalFacts::default(), None);
    let buffer = rendered_application_buffer(&application, 160, 30);
    let derived = [
        PANDA.panel,
        PANDA.error,
        PANDA.success,
        PANDA.warning,
        PANDA.primary,
        PANDA.secondary,
        PANDA.info,
        PANDA.text,
    ];
    assert_ansi_palette(&buffer, &derived, &derived);
}

#[test]
fn system_theme_base_ansi_foregrounds_and_backgrounds_use_the_terminal_palette() {
    let workspace = workspace_dir();
    let application = application_with_ansi_palette_output(
        workspace.path(),
        TerminalFacts::default(),
        Some("system"),
    );
    let buffer = rendered_application_buffer(&application, 160, 30);
    let normal = [
        Color::Black,
        Color::Red,
        Color::Green,
        Color::Yellow,
        Color::Blue,
        Color::Magenta,
        Color::Cyan,
        Color::Gray,
    ];
    let bright = [
        Color::DarkGray,
        Color::LightRed,
        Color::LightGreen,
        Color::LightYellow,
        Color::LightBlue,
        Color::LightMagenta,
        Color::LightCyan,
        Color::White,
    ];
    assert_ansi_palette(&buffer, &normal, &bright);
}

#[test]
fn named_theme_base_ansi_foregrounds_and_backgrounds_use_its_derived_palette() {
    let workspace = workspace_dir();
    let application = application_with_ansi_palette_output(
        workspace.path(),
        TerminalFacts::unprobed(true),
        Some("catppuccin"),
    );

    let buffer = rendered_application_buffer(&application, 160, 30);
    let derived = [
        Color::Rgb(24, 24, 37),
        Color::Rgb(243, 139, 168),
        Color::Rgb(166, 227, 161),
        Color::Rgb(249, 226, 175),
        Color::Rgb(137, 180, 250),
        Color::Rgb(203, 166, 247),
        Color::Rgb(148, 226, 213),
        Color::Rgb(205, 214, 244),
    ];
    assert_ansi_palette(&buffer, &derived, &derived);
}

pub(super) fn application_with_ansi_palette_output(
    workspace: &std::path::Path,
    terminal_facts: TerminalFacts,
    theme: Option<&str>,
) -> Application {
    let mut application = Application::new(workspace, terminal_facts);
    ungroup_with_theme(&mut application, theme);
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace, 1);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let activity_id = ActivityId::new();
    let mut output = String::new();
    for (prefix, first_code) in [("nfg", 30), ("bfg", 90)] {
        for offset in 0..8 {
            output.push_str(&format!("\x1b[{}m{prefix}{offset} ", first_code + offset));
        }
        output.push('\n');
    }
    for (prefix, first_code) in [("nbg", 40), ("bbg", 100)] {
        output.push_str("\x1b[0m");
        for offset in 0..8 {
            output.push_str(&format!("\x1b[{}m{prefix}{offset} ", first_code + offset));
        }
        output.push('\n');
    }
    snapshot.activities.push(Activity::Command {
        read: None,
        id: activity_id,
        turn_id: snapshot.turns[0].id,
        status: ActivityStatus::Completed,
        command: "show ANSI palette".to_owned(),
        cwd: None,
        output,
        output_truncated: false,
        exit_status: Some(0),
    });
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with every base ANSI color");
    press_leader_chord(&mut application, 'f');
    application
}

pub(super) fn assert_ansi_palette(buffer: &Buffer, normal: &[Color; 8], bright: &[Color; 8]) {
    for (index, expected) in normal.iter().copied().enumerate() {
        assert_eq!(text_cell(buffer, &format!("nfg{index}")).fg, expected);
        assert_eq!(text_cell(buffer, &format!("nbg{index}")).bg, expected);
    }
    for (index, expected) in bright.iter().copied().enumerate() {
        assert_eq!(text_cell(buffer, &format!("bfg{index}")).fg, expected);
        assert_eq!(text_cell(buffer, &format!("bbg{index}")).bg, expected);
    }
}

#[test]
fn escape_laden_transcript_stays_clean_after_scroll_and_session_switch() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    ungroup(&mut application);
    let mut escaped = navigable_session_snapshot(SessionId::new(), workspace.path(), 8);
    let turn_id = escaped.turns[7].id;
    set_turn_in_flight(&mut escaped, turn_id);
    let activity_id = ActivityId::new();
    escaped.activities.push(Activity::Command {
        read: None,
        id: activity_id,
        turn_id,
        status: ActivityStatus::Completed,
        command: "artifact-repro".to_owned(),
        cwd: None,
        output: "artifact marker \x1b[31mred\x1b[0m\x1b[2K\x1b]0;title\x07".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
    });
    escaped
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    application
        .handle_event(ApplicationEvent::SessionAttached(escaped))
        .expect("attach escape-laden session");
    press_leader_chord(&mut application, 'f');

    let mut terminal = Terminal::new(TestBackend::new(72, 18)).expect("create test terminal");
    terminal
        .draw(|frame| application.render(frame))
        .expect("render escape-laden session");
    let escaped_buffer = terminal.backend().buffer();
    assert!(
        buffer_rows(escaped_buffer)
            .join("\n")
            .contains("artifact marker")
    );
    assert_eq!(text_cell(escaped_buffer, "red").fg, PANDA.error);
    assert_no_control_cells(escaped_buffer);
    application
        .handle_event(ApplicationEvent::Command(CommandId::ScrollTranscriptPageUp))
        .expect("scroll escape-laden session");
    terminal
        .draw(|frame| application.render(frame))
        .expect("render scrolled session");

    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), workspace.path(), 1),
        ))
        .expect("switch to clean session");
    terminal
        .draw(|frame| application.render(frame))
        .expect("render clean session after switch");
    let buffer = terminal.backend().buffer();
    let screen = buffer_rows(buffer).join("\n");
    assert!(screen.contains("Agent section 1"));
    assert!(!screen.contains("artifact marker"));
    assert_no_control_cells(buffer);
}

#[test]
fn activity_sgr_styles_patch_over_each_activity_base_style() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    ungroup(&mut application);
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let activities = [
        Activity::Status {
            id: ActivityId::new(),
            turn_id,
            text: "status \x1b[93;104mbright pair\x1b[0m plain status".to_owned(),
        },
        Activity::Error {
            id: ActivityId::new(),
            turn_id,
            text: "failure \x1b[4;7munder reversed\x1b[0m plain error".to_owned(),
        },
        Activity::Command {
            read: None,
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Completed,
            command: "colored-output".to_owned(),
            cwd: None,
            output: format!(
                "{EXTENDED_SGR_PAIRS}\x1b[38:2::7:8:9;48:5:42mcolon pair\x1b[m \
                 \x1b[2mdim text\x1b[0m \x1b[3mitalic text\x1b[0m"
            ),
            output_truncated: false,
            exit_status: Some(0),
        },
    ];
    for activity in activities {
        snapshot.transcript.push(TranscriptItem::Activity {
            activity_id: activity.id(),
        });
        snapshot.activities.push(activity);
    }
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with SGR-styled activities");
    press_leader_chord(&mut application, 'f');

    let buffer = rendered_application_buffer(&application, 120, 28);
    assert_eq!(text_cell(&buffer, "bright pair").fg, PANDA.warning);
    assert_eq!(text_cell(&buffer, "bright pair").bg, PANDA.primary);
    assert_eq!(text_cell(&buffer, "plain status").fg, PANDA.muted);

    let decorated_error = text_cell(&buffer, "under reversed");
    assert_eq!(decorated_error.fg, PANDA.error);
    assert!(decorated_error.modifier.contains(Modifier::UNDERLINED));
    assert!(decorated_error.modifier.contains(Modifier::REVERSED));
    let plain_error = text_cell(&buffer, "plain error");
    assert_eq!(plain_error.fg, PANDA.error);
    assert!(!plain_error.modifier.contains(Modifier::UNDERLINED));
    assert!(!plain_error.modifier.contains(Modifier::REVERSED));

    assert_extended_sgr_pairs(&buffer);
    let colon = text_cell(&buffer, "colon pair");
    assert_eq!(colon.fg, Color::Rgb(7, 8, 9));
    assert_eq!(colon.bg, Color::Indexed(42));
    assert!(
        text_cell(&buffer, "dim text")
            .modifier
            .contains(Modifier::DIM)
    );
    assert!(
        text_cell(&buffer, "italic text")
            .modifier
            .contains(Modifier::ITALIC)
    );
}

#[test]
fn named_themes_leave_extended_sgr_foregrounds_and_backgrounds_untouched() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), TerminalFacts::unprobed(true));
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let activity = Activity::Command {
        read: None,
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        command: "show extended colors".to_owned(),
        cwd: None,
        output: EXTENDED_SGR_PAIRS.to_owned(),
        output_truncated: false,
        exit_status: Some(0),
    };
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: activity.id(),
    });
    snapshot.activities.push(activity);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with extended SGR colors");
    press_leader_chord(&mut application, 'f');
    deliver_settings(
        &mut application,
        EffectiveSettings {
            appearance: AppearanceSettings {
                theme: "catppuccin".to_owned(),
                ..AppearanceSettings::default()
            },
            transcript: TranscriptSettings {
                groups: GroupPosture::Off,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["transcript.groups"],
    );

    let buffer = rendered_application_buffer(&application, 120, 24);
    assert_extended_sgr_pairs(&buffer);
}

#[test]
fn command_output_osc_8_hyperlinks_render_with_link_style() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    ungroup(&mut application);
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let activity = Activity::Command {
        read: None,
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        command: "show links".to_owned(),
        cwd: None,
        output: concat!(
            "BEL: \x1b]8;id=bel;https://example.com/bel\x07bel link\x1b]8;;\x07 ",
            "ST: \x1b]8;;https://example.com/st\x1b\\st link\x1b]8;;\x1b\\"
        )
        .to_owned(),
        output_truncated: false,
        exit_status: Some(0),
    };
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: activity.id(),
    });
    snapshot.activities.push(activity);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with OSC 8-linked command output");
    press_leader_chord(&mut application, 'f');

    let buffer = rendered_application_buffer(&application, 100, 24);
    for link_text in ["bel link", "st link"] {
        let cell = text_cell(&buffer, link_text);
        assert_eq!(cell.fg, PANDA.info);
        assert!(cell.modifier.contains(Modifier::UNDERLINED));
    }
    assert_no_control_cells(&buffer);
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
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                        author: None,
                    },
                },
            ],
        )
        .await
        .expect("start an active turn for agent output");
    apply_next_session_event(&mut application, &mut subscription).await;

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
    apply_next_session_event(&mut application, &mut subscription).await;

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
    apply_next_session_event(&mut application, &mut subscription).await;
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
    apply_next_session_event(&mut application, &mut subscription).await;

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
    apply_next_session_event(&mut application, &mut subscription).await;
    output
        .emit(session_id, AgentOutput::MessageCompleted { message_id })
        .await
        .expect("complete agent message");
    apply_next_session_event(&mut application, &mut subscription).await;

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

#[test]
fn command_activities_render_active_successful_and_failed_states_at_responsive_widths() {
    let workspace = workspace_dir();
    let cases = [
        (ActivityStatus::Active, None, "⠋ cargo test", PANDA.primary),
        (
            ActivityStatus::Completed,
            Some(0),
            "✓ cargo test",
            PANDA.success,
        ),
        (
            ActivityStatus::Failed,
            Some(17),
            "× cargo test (exit 17)",
            PANDA.error,
        ),
    ];

    for (status, exit_status, heading, color) in cases {
        let mut snapshot = failed_session_snapshot(
            SessionId::new(),
            PromptId::new(),
            "Run the test suite",
            workspace.path(),
        );
        let turn_id = snapshot.turns[0].id;
        set_turn_in_flight(&mut snapshot, turn_id);
        let activity_id = snapshot.activities[0].id();
        snapshot.activities[0] = Activity::Command {
            read: None,
            id: activity_id,
            turn_id,
            status,
            command: "cargo test".to_owned(),
            cwd: Some("/fixture/work".into()),
            output: "running tests\ntest result available\n".to_owned(),
            output_truncated: false,
            exit_status,
        };
        let mut application = connected_application(workspace.path());
        ungroup(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach session with command activity");
        press_leader_chord(&mut application, 'f');
        if status == ActivityStatus::Active {
            let folded = rendered_application_rows_at(&application, 43, 18);
            left_click_at(&mut application, rendered_row(&folded, heading) as u16)
                .expect("open the active command whose details this matrix exercises");
        }

        let desktop = rendered_application_buffer(&application, 100, 22);
        let desktop_text = buffer_rows(&desktop).join("\n");
        for expected in [
            heading,
            "in /fixture/work",
            "running tests",
            "test result available",
        ] {
            assert!(
                desktop_text.contains(expected),
                "desktop command activity omitted {expected:?}:\n{desktop_text}"
            );
        }
        assert_eq!(text_cell(&desktop, heading).fg, color);

        let compact = rendered_application_rows_at(&application, 43, 18).join("\n");
        for expected in [
            heading,
            "in /fixture/work",
            "running tests",
            "test result available",
        ] {
            assert!(
                compact.contains(expected),
                "compact command activity omitted {expected:?}:\n{compact}"
            );
        }
    }
}

#[test]
fn file_change_activities_render_active_successful_failed_and_stopped_states_at_responsive_widths()
{
    let workspace = workspace_dir();
    let cases = [
        (
            ActivityStatus::Active,
            [
                "⠋ Renaming src/a.rs → src/b.rs",
                "⠋ Creating tests/new.rs",
                "⠋ Deleting old.rs",
                "⠋ Editing src/lib.rs",
            ],
            PANDA.primary,
        ),
        (
            ActivityStatus::Completed,
            [
                "✓ Renamed src/a.rs → src/b.rs",
                "✓ Created tests/new.rs",
                "✓ Deleted old.rs",
                "✓ Edited src/lib.rs",
            ],
            PANDA.success,
        ),
        (
            ActivityStatus::Failed,
            [
                "× Failed to rename src/a.rs → src/b.rs",
                "× Failed to create tests/new.rs",
                "× Failed to delete old.rs",
                "× Failed to edit src/lib.rs",
            ],
            PANDA.error,
        ),
        // Cut off by an interrupt, which is a stop rather than a failure.
        (
            ActivityStatus::Interrupted,
            [
                "× Stopped renaming src/a.rs → src/b.rs",
                "× Stopped creating tests/new.rs",
                "× Stopped deleting old.rs",
                "× Stopped editing src/lib.rs",
            ],
            PANDA.warning,
        ),
    ];

    for (status, rows, color) in cases {
        let mut snapshot = failed_session_snapshot(
            SessionId::new(),
            PromptId::new(),
            "Change these files",
            workspace.path(),
        );
        let turn_id = snapshot.turns[0].id;
        set_turn_in_flight(&mut snapshot, turn_id);
        let activity_id = snapshot.activities[0].id();
        snapshot.activities[0] = Activity::FileChange {
            id: activity_id,
            turn_id,
            status,
            changes: vec![
                FileChange::Update {
                    path: "src/a.rs".into(),
                    moved_to: Some("src/b.rs".into()),
                },
                FileChange::Add {
                    path: "tests/new.rs".into(),
                },
                FileChange::Delete {
                    path: "old.rs".into(),
                },
                FileChange::Update {
                    path: "src/lib.rs".into(),
                    moved_to: None,
                },
            ],
            diff_summary: None,
        };
        let mut application = connected_application(workspace.path());
        ungroup(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach session with file-change activity");

        let desktop = rendered_application_buffer(&application, 100, 22);
        let desktop_text = buffer_rows(&desktop).join("\n");
        for expected in rows {
            assert!(
                desktop_text.contains(expected),
                "desktop file-change activity omitted {expected:?}:\n{desktop_text}"
            );
            let action = expected
                .split_once(' ')
                .and_then(|(_, rest)| rest.split_once(' '))
                .map_or(expected, |(action, _)| action);
            assert_eq!(text_cell(&desktop, action).fg, color);
        }
        assert_eq!(text_cell(&desktop, "src/a.rs").fg, PANDA.muted);

        let compact = rendered_application_rows_at(&application, 43, 18).join("\n");
        for expected in rows {
            assert!(
                compact.contains(expected),
                "compact file-change activity omitted {expected:?}:\n{compact}"
            );
        }
    }
}

#[test]
fn a_long_file_change_row_end_truncates_instead_of_wrapping() {
    let workspace = workspace_dir();
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Edit the deeply nested file",
        workspace.path(),
    );
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    snapshot.activities[0] = Activity::FileChange {
        id: snapshot.activities[0].id(),
        turn_id,
        status: ActivityStatus::Completed,
        changes: vec![FileChange::Update {
            path: "src/this/is/a/very/long/path/to/a/file/whose/name/does/not/fit.rs".into(),
            moved_to: None,
        }],
        diff_summary: None,
    };
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with an overlong file change row");

    let rows = rendered_application_rows_at(&application, 43, 18);
    let row = rows
        .iter()
        .find(|row| row.contains("✓ Edited"))
        .expect("the compact file change row renders");

    assert!(
        row.trim_end().ends_with('…'),
        "the compact row ends in an ellipsis instead of wrapping: {row}"
    );
    assert!(
        !rows.join("\n").contains("does/not/fit.rs"),
        "the clipped path tail never wraps onto another row: {rows:?}"
    );
}

#[test]
fn streaming_command_updates_reuse_one_folded_projected_transcript_row() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let mut snapshot = failed_session_snapshot(
        session_id,
        PromptId::new(),
        "Run the test suite",
        workspace.path(),
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let turn_id = snapshot.turns[0].id;
    let activity_id = snapshot.activities[0].id();
    snapshot.activities[0] = Activity::Command {
        read: None,
        id: activity_id,
        turn_id,
        status: ActivityStatus::Active,
        command: "cargo test".to_owned(),
        cwd: None,
        output: String::new(),
        output_truncated: false,
        exit_status: None,
    };
    let initial_revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach active command activity");

    for (revision, content) in [
        (initial_revision.0 + 1, "running "),
        (initial_revision.0 + 2, "tests\n"),
    ] {
        application
            .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
                SessionUpdate {
                    session_id,
                    revision: SessionRevision(revision),
                    changes: vec![SessionChange::CommandOutputAppended {
                        activity_id,
                        content: content.to_owned(),
                    }],
                },
            )))
            .expect("project streamed command output");
    }
    let streamed = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert_eq!(streamed.matches("⠋ cargo test").count(), 1);
    assert!(
        !streamed.contains("running tests"),
        "streaming output stays behind the command's one projected row: {streamed}"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(initial_revision.0 + 3),
                changes: vec![SessionChange::CommandStatusChanged {
                    activity_id,
                    status: ActivityStatus::Completed,
                    exit_status: Some(0),
                }],
            },
        )))
        .expect("project command completion");
    let completed = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert_eq!(completed.matches("✓ cargo test").count(), 1);
    assert!(!completed.contains("⠋ cargo test"));
    assert!(
        !completed.contains("running tests"),
        "the settled command folds its output away: {completed}"
    );
}

#[test]
fn page_up_exposes_latest_and_control_end_resumes_following_the_transcript() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), workspace.path(), 8),
        ))
        .expect("attach a long session");

    let latest = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(latest.contains("Agent section 8"));
    assert!(!latest.contains("Latest"));

    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::PageUp,
                KeyModifiers::NONE,
            )))
            .expect("page up through transcript content"),
        ApplicationTransition::Continue
    );
    let reading_history = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(reading_history.contains("Latest"));
    assert!(!reading_history.contains("Agent section 8"));

    for _ in 0..2 {
        assert_eq!(
            application
                .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::PageDown,
                    KeyModifiers::NONE,
                )))
                .expect("page down through transcript content"),
            ApplicationTransition::Continue
        );
        rendered_application_rows_at(&application, 72, 18);
    }
    let paged_to_latest = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(paged_to_latest.contains("Agent section 8"));
    assert!(!paged_to_latest.contains("Latest"));

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::PageUp,
            KeyModifiers::NONE,
        )))
        .expect("page away again before using Ctrl+End");
    assert!(
        rendered_application_rows_at(&application, 72, 18)
            .join("\n")
            .contains("Latest")
    );
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::End,
            KeyModifiers::NONE,
        )))
        .expect("End moves in the composer");
    assert!(
        rendered_application_rows_at(&application, 72, 18)
            .join("\n")
            .contains("Latest ↓ · Ctrl+End"),
        "End leaves the transcript scrolled and the hint names Ctrl+End"
    );
    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::End,
                KeyModifiers::CONTROL,
            )))
            .expect("return to latest transcript content"),
        ApplicationTransition::Continue
    );
    let resumed = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(resumed.contains("Agent section 8"));
    assert!(!resumed.contains("Latest"));
}

#[test]
fn a_scrolled_message_anchor_survives_streaming_and_terminal_resize_per_client() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let mut snapshot = navigable_session_snapshot(session_id, workspace.path(), 8);
    snapshot.session.status = SessionStatus::Active;
    snapshot
        .turns
        .last_mut()
        .expect("fixture has a final turn")
        .status = TurnStatus::Active;
    let streaming_message_id = snapshot
        .messages
        .last_mut()
        .map(|message| {
            message.status = MessageStatus::Streaming;
            message.id
        })
        .expect("fixture has a final agent message");

    let mut reader = Application::new(workspace.path(), Default::default());
    reader
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach historical reader");
    let mut observer = Application::new(workspace.path(), Default::default());
    observer
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach tail-following observer");
    rendered_application_rows_at(&reader, 72, 18);
    rendered_application_rows_at(&observer, 72, 18);
    reader
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::PageUp,
            KeyModifiers::NONE,
        )))
        .expect("reader pages into history");
    let anchored_rows = rendered_application_rows_at(&reader, 72, 18);
    let anchor_row = rendered_row(&anchored_rows, "Agent section 4");
    let anchored = anchored_rows.join("\n");
    assert!(
        anchored.contains("Agent section 4"),
        "expected the fourth agent message to be the visible anchor:\n{anchored}"
    );

    let appended = SessionUpdate {
        session_id,
        revision: SessionRevision(snapshot.revision.0 + 1),
        changes: vec![SessionChange::MessageContentAppended {
            message_id: streaming_message_id,
            content: "\n\nSTREAMED TAIL that only a client following the bottom should see"
                .to_owned(),
        }],
    };
    for application in [&mut reader, &mut observer] {
        application
            .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
                appended.clone(),
            )))
            .expect("append streamed agent content");
    }

    let resized_reader_rows = rendered_application_rows_at(&reader, 42, 15);
    assert_eq!(
        rendered_row(&resized_reader_rows, "Agent section 4"),
        anchor_row,
        "resize must keep the message on the same rendered row"
    );
    let resized_reader = resized_reader_rows.join("\n");
    assert!(
        resized_reader.contains("Agent section 4"),
        "resize must preserve the logical message anchor:\n{resized_reader}"
    );
    assert!(resized_reader.contains("Latest"));
    assert!(!resized_reader.contains("STREAMED TAIL"));
    let following_observer = rendered_application_rows_at(&observer, 42, 15).join("\n");
    assert!(following_observer.contains("STREAMED TAIL"));
    assert!(!following_observer.contains("Latest"));

    let completed = SessionUpdate {
        session_id,
        revision: SessionRevision(appended.revision.0 + 1),
        changes: vec![
            SessionChange::MessageCompleted {
                message_id: streaming_message_id,
            },
            SessionChange::TurnStatusChanged {
                turn_id: snapshot.turns.last().expect("fixture has a final turn").id,
                status: TurnStatus::Completed,
                settled_at: None,
            },
            SessionChange::SessionStatusChanged {
                status: SessionStatus::Idle,
            },
        ],
    };
    for application in [&mut reader, &mut observer] {
        application
            .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
                completed.clone(),
            )))
            .expect("complete streamed agent content");
    }
    let completed_reader_rows = rendered_application_rows_at(&reader, 56, 20);
    assert_eq!(
        rendered_row(&completed_reader_rows, "Agent section 4"),
        anchor_row,
        "completion must keep the message on the same rendered row"
    );
    let completed_reader = completed_reader_rows.join("\n");
    assert!(completed_reader.contains("Agent section 4"));
    assert!(completed_reader.contains("Latest"));
    assert!(
        rendered_application_rows_at(&observer, 56, 20)
            .join("\n")
            .contains("STREAMED TAIL")
    );
}

#[test]
fn resize_that_reveals_the_whole_transcript_resumes_following() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), workspace.path(), 4),
        ))
        .expect("attach a long session");
    rendered_application_rows_at(&application, 40, 12);
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::PageUp,
            KeyModifiers::NONE,
        )))
        .expect("page into transcript history");
    assert!(
        rendered_application_rows_at(&application, 40, 12)
            .join("\n")
            .contains("Latest")
    );

    let expanded = rendered_application_rows_at(&application, 100, 40).join("\n");
    assert!(expanded.contains("Agent section 4"));
    assert!(!expanded.contains("Latest"));

    let compact_again = rendered_application_rows_at(&application, 40, 12).join("\n");
    assert!(compact_again.contains("Agent section 4"));
    assert!(!compact_again.contains("Latest"));
}

#[test]
fn transcript_navigation_remains_correct_beyond_the_terminal_scroll_limit() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let prompt_id = PromptId::new();
    let content = format!("{}TAIL beyond u16", "x\n".repeat(65_700));
    application
        .handle_event(ApplicationEvent::SessionAttached(failed_session_snapshot(
            SessionId::new(),
            prompt_id,
            &content,
            workspace.path(),
        )))
        .expect("attach a transcript longer than Ratatui's local scroll offset");

    let latest = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(latest.contains("TAIL beyond u16"));
    assert!(!latest.contains("Latest"));

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::PageUp,
            KeyModifiers::NONE,
        )))
        .expect("page away from a very long tail");
    assert!(
        rendered_application_rows_at(&application, 72, 18)
            .join("\n")
            .contains("Latest")
    );
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::End,
            KeyModifiers::CONTROL,
        )))
        .expect("return to the very long tail");
    let resumed = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(resumed.contains("TAIL beyond u16"));
    assert!(!resumed.contains("Latest"));
}

#[test]
fn transcript_navigation_reaches_tail_of_one_oversized_wrapped_line() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let terminal_width = 28;
    let transcript_width = terminal_width - 2;
    let agent_message = snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .expect("fixture has an agent message");
    agent_message.content = format!(
        "{} TAIL",
        "x".repeat(usize::from(transcript_width) * 65_700)
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach one agent line longer than Ratatui's local scroll offset");

    let latest = rendered_application_rows_at(&application, terminal_width, 18).join("\n");
    assert!(latest.contains("TAIL"));
    assert!(!latest.contains("Latest"));

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::PageUp,
            KeyModifiers::NONE,
        )))
        .expect("page away from the oversized wrapped line tail");
    assert!(
        rendered_application_rows_at(&application, terminal_width, 18)
            .join("\n")
            .contains("Latest")
    );
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::End,
            KeyModifiers::CONTROL,
        )))
        .expect("return to the oversized wrapped line tail");
    let resumed = rendered_application_rows_at(&application, terminal_width, 18).join("\n");
    assert!(resumed.contains("TAIL"));
    assert!(!resumed.contains("Latest"));
}

#[test]
fn message_anchor_survives_prompt_reconciliation_and_composer_dock_layout_changes() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = navigable_session_snapshot(session_id, workspace.path(), 8);
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach a long session");
    rendered_application_rows_at(&application, 72, 23);
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::PageUp,
            KeyModifiers::NONE,
        )))
        .expect("page into transcript history");
    let anchored_rows = rendered_application_rows_at(&application, 72, 23);
    let anchor_row = rendered_row(&anchored_rows, "Agent section 2");
    let anchored = anchored_rows.join("\n");
    assert!(
        anchored.contains("Agent section 2"),
        "expected the second agent message to be the visible anchor:\n{anchored}"
    );

    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Reconciled line one\nline two\nline three\nline four\nline five\nfinal draft row"
                .to_owned(),
        )))
        .expect("grow the multiline composer");
    let growing_composer_rows = rendered_application_rows_at(&application, 72, 23);
    assert_eq!(
        rendered_row(&growing_composer_rows, "Agent section 2"),
        anchor_row,
        "composer growth must keep the message on the same rendered row"
    );
    let growing_composer = growing_composer_rows.join("\n");
    assert!(growing_composer.contains("Agent section 2"));
    assert!(growing_composer.contains("final draft row"));
    assert!(growing_composer.contains("Latest"));

    let queued_prompt_id = PromptId::new();
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(snapshot.revision.0 + 1),
                changes: vec![SessionChange::PromptAdded {
                    prompt: Prompt {
                        id: queued_prompt_id,
                        text: "Queued dock entry".to_owned(),
                        delivery: PromptDelivery::Queue,
                        admission_order: PromptOrder(9),
                        status: PromptStatus::Pending,
                        withdrawal: None,
                        taken: None,
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                        author: None,
                        refused_in: None,
                    },
                }],
            },
        )))
        .expect("show a queued prompt dock");
    let with_dock_rows = rendered_application_rows_at(&application, 72, 23);
    assert_eq!(
        rendered_row(&with_dock_rows, "Agent section 2"),
        anchor_row,
        "queued dock changes must keep the message on the same rendered row"
    );
    let with_dock = with_dock_rows.join("\n");
    assert!(with_dock.contains("Agent section 2"));
    assert!(with_dock.contains("Queued dock entry"));
    assert!(with_dock.contains("Latest"));

    let ApplicationTransition::AdmitPrompt { request, .. } = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit the multiline steer optimistically")
    else {
        panic!("a session steer should request prompt admission");
    };
    let provisional_rows = rendered_application_rows_at(&application, 72, 23);
    assert_eq!(
        rendered_row(&provisional_rows, "Agent section 2"),
        anchor_row,
        "provisional content must keep the message on the same rendered row"
    );
    let provisional = provisional_rows.join("\n");
    assert!(provisional.contains("Agent section 2"));
    assert!(provisional.contains("Latest"));

    let delivered_turn_id = TurnId::new();
    let delivered_message_id = MessageId::new();
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(snapshot.revision.0 + 2),
                changes: vec![
                    SessionChange::PromptAdded {
                        prompt: Prompt {
                            id: request.prompt.id,
                            text: request.prompt.text.clone(),
                            delivery: PromptDelivery::Steer,
                            admission_order: PromptOrder(10),
                            status: PromptStatus::Delivered,
                            withdrawal: None,
                            taken: None,
                            skill_invocations: Vec::new(),
                            attachments: Vec::new(),
                            author: None,
                            refused_in: None,
                        },
                    },
                    SessionChange::TurnAdded {
                        turn: Turn {
                            id: delivered_turn_id,
                            prompt_id: Some(request.prompt.id),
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
                            id: delivered_message_id,
                            turn_id: delivered_turn_id,
                            role: MessageRole::User,
                            status: MessageStatus::Completed,
                            content: request.prompt.text.clone(),
                            pictures: Vec::new(),
                            truncated: false,
                            model: None,
                            skill_invocations: Vec::new(),
                            attachments: Vec::new(),
                            author: None,
                        },
                    },
                ],
            },
        )))
        .expect("reconcile the optimistic prompt to a stable message");
    let reconciled_anchor_rows = rendered_application_rows_at(&application, 72, 23);
    assert_eq!(
        rendered_row(&reconciled_anchor_rows, "Agent section 2"),
        anchor_row,
        "Message reconciliation must keep the anchor on the same rendered row"
    );
    let reconciled_anchor = reconciled_anchor_rows.join("\n");
    assert!(reconciled_anchor.contains("Agent section 2"));
    assert!(reconciled_anchor.contains("Latest"));

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
        )))
        .expect("start the queued-prompt leader");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::NONE,
        )))
        .expect("open queued-prompt mode");
    for code in [KeyCode::PageUp, KeyCode::PageDown] {
        assert_eq!(
            application
                .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE,)))
                .expect("scoped mode owns transcript navigation keys"),
            ApplicationTransition::Continue
        );
    }
    let ApplicationTransition::PromotePrompt { prompt_id, .. } = application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .expect("queued-prompt selection remains active")
    else {
        panic!("Page keys must not escape queued-prompt mode");
    };
    assert_eq!(prompt_id, queued_prompt_id);

    application
        .handle_event(ApplicationEvent::Command(CommandId::FollowLatest))
        .expect("return to the reconciled tail");
    let latest = rendered_application_rows_at(&application, 72, 23).join("\n");
    assert_eq!(latest.matches("Reconciled line one").count(), 1);
    assert!(!latest.contains("Latest"));
}

/// A Session whose single Activity is a command carrying `output`, so a test
/// can drive one entry's Fold without competing transcript content.
fn command_activity_session(
    workspace: &std::path::Path,
    status: ActivityStatus,
    output: &str,
    output_truncated: bool,
) -> (shaman::protocol::SessionSnapshot, ActivityId) {
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Run the test suite",
        workspace,
    );
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let activity_id = snapshot.activities[0].id();
    snapshot.activities[0] = Activity::Command {
        read: None,
        id: activity_id,
        turn_id,
        status,
        command: "cargo test".to_owned(),
        cwd: None,
        output: output.to_owned(),
        output_truncated,
        exit_status: match status {
            ActivityStatus::Active | ActivityStatus::Interrupted => None,
            ActivityStatus::Completed | ActivityStatus::Failed => Some(0),
            ActivityStatus::Unknown => None,
        },
    };
    (snapshot, activity_id)
}

#[test]
fn an_expanded_command_wraps_beneath_its_text_and_nests_its_details() {
    let workspace = workspace_dir();
    let (mut snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        "output-start",
        false,
    );
    let Activity::Command { command, cwd, .. } = &mut snapshot.activities[0] else {
        panic!("the session's activity is a command");
    };
    *command =
        "command-start alpha beta gamma delta epsilon zeta eta command-continuation".to_owned();
    *cwd = Some("/workspace-start".into());
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with an overlong command");
    press_leader_chord(&mut application, 'f');

    let buffer = rendered_application_buffer(&application, 50, 24);
    let rows = buffer_rows(&buffer);
    let first_occupied_column = |needle: &str| {
        rows.iter()
            .find(|row| row.contains(needle))
            .and_then(|row| row.chars().position(|character| !character.is_whitespace()))
            .unwrap_or_else(|| panic!("rendered frame contains {needle:?}")) as u16
    };
    let command_column = text_position(&buffer, "command-start").0;
    assert_eq!(
        first_occupied_column("command-continuation"),
        command_column,
        "the command continuation hangs beneath the command text:\n{}",
        rows.join("\n")
    );
    for detail in ["in /workspace-start", "output-start"] {
        assert_eq!(
            text_position(&buffer, detail).0,
            command_column + 2,
            "command details sit one level beneath the command text:\n{}",
            rows.join("\n")
        );
    }
}

fn numbered_output(lines: usize) -> String {
    prefixed_output("output", lines)
}

fn left_click_at(application: &mut Application, row: u16) -> anyhow::Result<ApplicationTransition> {
    super::support::click_mouse(
        application,
        MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 6,
            row,
            modifiers: KeyModifiers::NONE,
        },
    )
}

fn auto_model(actual: &str) -> ModelAttribution {
    ModelAttribution {
        provider: ProviderId::new("copilot"),
        selected: ModelId::new("auto"),
        actual: ModelId::new(actual),
    }
}

fn auto_catalog(first: &str, second: &str) -> ModelCatalog {
    ModelCatalog {
        providers: vec![ProviderModelCatalog {
            provider: ProviderId::new("copilot"),
            display_name: "Copilot".to_owned(),
            models: vec![
                model_descriptor(
                    "copilot",
                    "auto",
                    "Auto",
                    true,
                    ModelAvailability::Available,
                ),
                model_descriptor(
                    "copilot",
                    "first",
                    first,
                    false,
                    ModelAvailability::Available,
                ),
                model_descriptor(
                    "copilot",
                    "second",
                    second,
                    false,
                    ModelAvailability::Available,
                ),
            ],
            status: ProviderCatalogStatus::Fresh,
            approval_posture: None,
            kind: None,
            capabilities: None,
        }],
    }
}

fn deliver_auto_catalog(application: &mut Application, first: &str, second: &str) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ModelCatalog(
            auto_catalog(first, second),
        )))
        .expect("cache the Copilot catalog");
}

#[test]
fn auto_message_labels_remain_without_a_model_calls_fold_in_a_settled_turn() {
    let workspace = workspace_dir();
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    let answer = snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .expect("fixture contains an agent message");
    answer.content = "Fixed the tests.".to_owned();
    answer.model = Some(auto_model("first"));
    let activity = Activity::ModelCalls {
        id: ActivityId::new(),
        turn_id,
        calls: vec![
            auto_model("first"),
            auto_model("second"),
            auto_model("second"),
        ],
    };
    let answer_position = snapshot
        .transcript
        .iter()
        .position(|item| matches!(item, TranscriptItem::Message { message_id } if *message_id == answer.id))
        .expect("the answer is in the transcript");
    let without_calls = snapshot.clone();
    snapshot.transcript.insert(
        answer_position,
        TranscriptItem::Activity {
            activity_id: activity.id(),
        },
    );
    snapshot.activities.push(activity);
    let mut application = connected_application(workspace.path());
    deliver_auto_catalog(&mut application, "First model", "Second model");
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a settled session");
    let mut without = connected_application(workspace.path());
    deliver_auto_catalog(&mut without, "First model", "Second model");
    without
        .handle_event(ApplicationEvent::SessionAttached(without_calls))
        .expect("attach the same session without model calls");

    let folded = rendered_application_rows_at(&application, 80, 24);
    let screen = folded.join("\n");
    assert!(
        screen.contains("Auto · First model"),
        "model heading: {screen}"
    );
    assert!(
        screen.contains("Fixed the tests."),
        "answer remains visible: {screen}"
    );
    assert!(
        !screen.contains("model call") && !screen.contains("Second model"),
        "the recorded calls have no transcript row or details: {screen}"
    );
    assert!(
        !screen.contains("Worked"),
        "calls alone do not create a turn fold: {screen}"
    );
    assert_eq!(
        folded,
        rendered_application_rows_at(&without, 80, 24),
        "recorded calls do not change the transcript's spacing"
    );

    for application in [&mut application, &mut without] {
        press_leader_chord(application, 'f');
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::TranscriptTurnsToggle,
            )))
            .expect("open every turn fold");
    }
    assert_eq!(
        rendered_application_rows_at(&application, 80, 24),
        rendered_application_rows_at(&without, 80, 24),
        "opening folds does not reveal the recorded calls"
    );
}

#[test]
fn a_reroute_stands_as_a_status_row_naming_both_models_and_the_reason() {
    let workspace = workspace_dir();
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    let answer = snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .expect("fixture contains an agent message");
    answer.content = "Answered on the fallback.".to_owned();
    let answer_id = answer.id;
    let reroute = Activity::Reroute {
        id: ActivityId::new(),
        turn_id,
        reroute: shaman::protocol::Reroute {
            provider: ProviderId::new("copilot"),
            from: Some(ModelId::new("first")),
            to: ModelId::new("second"),
            reason: Some("the model declined the request".to_owned()),
        },
    };
    let answer_position = snapshot
        .transcript
        .iter()
        .position(|item| matches!(item, TranscriptItem::Message { message_id } if *message_id == answer_id))
        .expect("the answer is in the transcript");
    snapshot.transcript.insert(
        answer_position,
        TranscriptItem::Activity {
            activity_id: reroute.id(),
        },
    );
    snapshot.activities.push(reroute);
    let mut application = connected_application(workspace.path());
    deliver_auto_catalog(&mut application, "First model", "Second model");
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a settled session");

    let rows = rendered_application_rows_at(&application, 100, 24);
    let words = rows
        .iter()
        .flat_map(|row| row.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        words.contains(
            "Copilot rerouted from First model to Second model: the model declined the request"
        ),
        "the row names both models as the catalog does, and why: {rows:#?}"
    );
    assert!(
        rendered_row(&rows, "Copilot rerouted from")
            < rendered_row(&rows, "Answered on the fallback."),
        "the reroute stands where it was reported, before the work after it: {rows:#?}"
    );
}

/// An ACP Provider is named as its Origin's catalog names it, never by its
/// identifier, in the sentences a Transcript tells of it.
#[test]
fn a_reroute_names_an_acp_provider_as_its_catalog_does() {
    let workspace = workspace_dir();
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    let reroute = Activity::Reroute {
        id: ActivityId::new(),
        turn_id,
        reroute: shaman::protocol::Reroute {
            provider: ProviderId::new("gemini"),
            from: Some(ModelId::new("first")),
            to: ModelId::new("second"),
            reason: None,
        },
    };
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: reroute.id(),
    });
    snapshot.activities.push(reroute);
    let mut catalog = auto_catalog("First model", "Second model");
    let gemini = &mut catalog.providers[0];
    gemini.provider = ProviderId::new("gemini");
    gemini.display_name = "Gemini CLI".to_owned();
    gemini.kind = Some(shaman::protocol::ProviderKind::Acp);
    for model in &mut gemini.models {
        model.provider = ProviderId::new("gemini");
    }
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ModelCatalog(
            catalog,
        )))
        .expect("cache the Gemini catalog");
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a settled session");

    let words = rendered_application_rows_at(&application, 100, 24)
        .iter()
        .flat_map(|row| {
            row.split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        words.contains("Gemini CLI rerouted from First model to Second model"),
        "{words}"
    );
}

#[test]
fn model_calls_are_absent_across_turns_even_without_an_answer() {
    let workspace = workspace_dir();
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 3);
    for (index, turn) in snapshot.turns.iter().enumerate() {
        let answer = snapshot
            .messages
            .iter_mut()
            .find(|message| message.turn_id == turn.id && message.role == MessageRole::Agent)
            .expect("each fixture turn has an agent message");
        answer.content = match index {
            0 => "First answer",
            1 => "",
            _ => "Third answer",
        }
        .to_owned();
    }
    let without_calls = snapshot.clone();
    for (index, turn) in snapshot.turns.iter().enumerate() {
        let answer = snapshot
            .messages
            .iter()
            .find(|message| message.turn_id == turn.id && message.role == MessageRole::Agent)
            .expect("each fixture turn has an agent message");
        let answer_position = snapshot
            .transcript
            .iter()
            .position(|item| {
                matches!(
                    item, TranscriptItem::Message { message_id } if *message_id == answer.id
                )
            })
            .unwrap();
        let calls = Activity::ModelCalls {
            id: ActivityId::new(),
            turn_id: turn.id,
            calls: vec![auto_model("first"); index + 1],
        };
        snapshot.transcript.insert(
            answer_position + usize::from(index > 0),
            TranscriptItem::Activity {
                activity_id: calls.id(),
            },
        );
        snapshot.activities.push(calls);
    }
    let mut application = connected_application(workspace.path());
    deliver_auto_catalog(&mut application, "First model", "Second model");
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach three turns");
    let mut without = connected_application(workspace.path());
    deliver_auto_catalog(&mut without, "First model", "Second model");
    without
        .handle_event(ApplicationEvent::SessionAttached(without_calls))
        .expect("attach the same turns without model calls");
    let rows = rendered_application_rows_at(&application, 100, 40);
    let positions = [
        "First answer",
        "Prompt section 2",
        "Prompt section 3",
        "Third answer",
    ]
    .map(|text| rendered_row(&rows, text));
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{rows:?}"
    );
    assert!(!rows.join("\n").contains("model call"), "{rows:?}");
    assert_eq!(
        rows,
        rendered_application_rows_at(&without, 100, 40),
        "recorded calls leave no rows between turns, even without an answer"
    );
}

#[test]
fn auto_model_labels_refresh_without_showing_live_model_calls() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let mut snapshot = navigable_session_snapshot(session_id, workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let message_id = snapshot
        .messages
        .iter()
        .find(|message| message.role == MessageRole::Agent)
        .expect("fixture contains an agent message")
        .id;
    let revision = snapshot.revision.0;
    let activity_id = ActivityId::new();
    let mut application = connected_application(workspace.path());
    deliver_auto_catalog(&mut application, "First model", "Second model");
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a live session");
    let initial = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(!initial.contains("Auto · First model"), "{initial}");

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision + 1),
                changes: vec![
                    SessionChange::MessageModelChanged {
                        message_id,
                        model: Some(auto_model("first")),
                    },
                    SessionChange::ActivityAdded {
                        activity: Activity::ModelCalls {
                            id: activity_id,
                            turn_id,
                            calls: vec![auto_model("first")],
                        },
                    },
                ],
            },
        )))
        .expect("project the first reported model");
    let first = rendered_application_rows_at(&application, 80, 24);
    assert!(first.join("\n").contains("Auto · First model"), "{first:?}");
    assert!(!first.join("\n").contains("model call"), "{first:?}");

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision + 2),
                changes: vec![SessionChange::ModelCallRecorded {
                    activity_id,
                    model: auto_model("second"),
                }],
            },
        )))
        .expect("project another call");
    assert_eq!(
        rendered_application_rows_at(&application, 80, 24),
        first,
        "another recorded call does not change the transcript"
    );

    deliver_auto_catalog(&mut application, "First Renamed", "Second Renamed");
    let renamed = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(renamed.contains("Auto · First Renamed"), "{renamed}");
    assert!(
        !renamed.contains("First model")
            && !renamed.contains("Second model")
            && !renamed.contains("Second Renamed")
            && !renamed.contains("model call"),
        "{renamed}"
    );
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision + 3),
                changes: vec![SessionChange::MessageModelChanged {
                    message_id,
                    model: None,
                }],
            },
        )))
        .expect("retract the message attribution");
    let retracted = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(!retracted.contains("Auto · First Renamed"), "{retracted}");
    assert!(!retracted.contains("model call"), "{retracted}");
}

#[test]
fn working_indicator_names_only_the_current_reported_model() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let mut snapshot = navigable_session_snapshot(session_id, workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    snapshot.session.working_since = Some(shaman::protocol::SessionTimestamp::now());
    snapshot.current_model = Some(shaman::protocol::WorkingModel {
        turn_id,
        model: auto_model("first"),
    });
    let revision = snapshot.revision.0;
    let mut application = connected_application(workspace.path());
    deliver_auto_catalog(&mut application, "First model", "Second model");
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a working session");

    let indicator = |application: &Application| {
        rendered_application_rows_at(application, 100, 24)
            .into_iter()
            .find(|row| row.contains("Working") && row.contains("to interrupt"))
            .expect("the working indicator is drawn")
    };
    let first = indicator(&application);
    assert!(first.contains("Working · First model"), "{first}");
    assert!(first.contains("Esc to interrupt"), "{first}");

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision + 1),
                changes: vec![SessionChange::CurrentModelChanged {
                    turn_id,
                    model: Some(auto_model("second")),
                }],
            },
        )))
        .expect("project the next live model");
    assert!(indicator(&application).contains("Working · Second model"));
    deliver_auto_catalog(&mut application, "First Renamed", "Second Renamed");
    assert!(indicator(&application).contains("Working · Second Renamed"));
    deliver_auto_catalog(
        &mut application,
        "First Renamed",
        "A model name too long for a narrow terminal",
    );
    let narrow = rendered_application_rows_at(&application, 44, 24);
    let narrow_indicator = narrow.iter().find(|row| row.contains("Working")).unwrap();
    assert!(
        narrow_indicator.contains("Esc to interrupt"),
        "{narrow_indicator}"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision + 2),
                changes: vec![SessionChange::CurrentModelChanged {
                    turn_id,
                    model: None,
                }],
            },
        )))
        .expect("clear the ended call");
    let cleared = indicator(&application);
    assert!(!cleared.contains("Second"), "{cleared}");
}

#[test]
fn model_names_follow_the_open_sessions_origin_for_messages_and_working() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let mut snapshot = navigable_session_snapshot(session_id, workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    snapshot.session.working_since = Some(SessionTimestamp::now());
    snapshot.current_model = Some(shaman::protocol::WorkingModel {
        turn_id,
        model: auto_model("first"),
    });
    snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .unwrap()
        .model = Some(auto_model("first"));
    let calls = Activity::ModelCalls {
        id: ActivityId::new(),
        turn_id,
        calls: vec![auto_model("first")],
    };
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: calls.id(),
    });
    snapshot.activities.push(calls);
    let remote = Outlook::Remote("studio".to_owned());
    let mut application = connected_application(workspace.path());
    deliver_auto_catalog(&mut application, "Local Model", "Local Second");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ConnectOpen,
        )))
        .expect("open the Connect picker");
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
            name: "studio".to_owned(),
            fingerprint: "studio-fingerprint".to_owned(),
            ways: Vec::new(),
            status: RemoteStatus::Available,
            icon: None,
        }]))
        .expect("list the remote");
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "studio".to_owned(),
            result: Ok(RemoteHealth {
                protocol_version: Some(shaman::protocol::PROTOCOL_VERSION),
                status: RemoteStatus::Available,
                unreachable: None,
                host: None,
            }),
        })
        .expect("probe the remote");
    for key in [KeyCode::Down, KeyCode::Enter] {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(key, KeyModifiers::NONE)))
            .expect("turn the Outlook toward the remote");
    }
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: remote.clone(),
            event: ManagedEvent::ModelCatalog(auto_catalog("Remote Model", "Remote Second")),
        })
        .expect("cache the remote catalog");
    application
        .handle_event(ApplicationEvent::OriginSessionAttached {
            reference: SessionReference::new(remote.clone(), session_id),
            snapshot,
        })
        .expect("open the remote Session");
    let rows = rendered_application_rows_at(&application, 100, 24);
    let screen = rows.join("\n");
    assert!(screen.contains("Auto · Remote Model"), "{screen}");
    assert!(screen.contains("Working · Remote Model"), "{screen}");
    assert!(!screen.contains("Local Model"), "{screen}");
    assert!(!screen.contains("model call"), "{screen}");

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: remote,
            event: ManagedEvent::ModelCatalog(auto_catalog("Remote Renamed", "Remote Second")),
        })
        .expect("refresh the remote catalog");
    let refreshed = rendered_application_rows_at(&application, 100, 24).join("\n");
    assert!(refreshed.contains("Auto · Remote Renamed"), "{refreshed}");
    assert!(
        refreshed.contains("Working · Remote Renamed"),
        "{refreshed}"
    );
    assert!(!refreshed.contains("Remote Model"), "{refreshed}");
}

/// Presses the Ctrl+X leader chord followed by `key`, the way a reader
/// invokes a leader-bound semantic command.
fn press_leader_chord(application: &mut Application, key: char) {
    for key in [
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE),
    ] {
        application
            .handle_terminal_event(InputEvent::Key(key))
            .expect("invoke the leader-bound semantic command");
    }
}

#[test]
fn a_settled_command_folds_to_a_single_row() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long command activity");

    let folded = rendered_application_rows_at(&application, 60, 24).join("\n");

    assert!(
        folded.contains("✓ cargo test"),
        "the folded row keeps the status marker and command: {folded}"
    );
    assert!(
        !folded.contains("output line"),
        "a folded command shows none of its output: {folded}"
    );
    assert!(
        !folded.contains("… +"),
        "the single folded row carries no fold marker: {folded}"
    );
}

#[test]
fn a_folded_command_row_end_truncates_instead_of_wrapping() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(3),
        false,
    );
    assert_eq!(snapshot.activities[0].id(), activity_id);
    let Activity::Command { command, .. } = &mut snapshot.activities[0] else {
        panic!("the session's activity is a command");
    };
    *command =
        "cargo run --release --bin very-long-binary-name --features one,two,three".to_owned();
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with an overlong command");

    let rows = rendered_application_rows_at(&application, 40, 24);
    let header = rows
        .iter()
        .find(|row| row.contains("✓ cargo run"))
        .expect("the folded command row renders");

    assert!(
        header.trim_end().ends_with('…'),
        "the folded row ends in an ellipsis instead of wrapping: {header}"
    );
    assert!(
        !rows.join("\n").contains("--features"),
        "the clipped end of the command never renders: {rows:?}"
    );
}

#[test]
fn the_fold_marker_counts_logical_lines_so_it_reads_the_same_at_every_width() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long command activity");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ cargo test") as u16,
    )
    .expect("open the command's Peek");

    let narrow = rendered_application_rows_at(&application, 44, 24).join("\n");
    let wide = rendered_application_rows_at(&application, 110, 24).join("\n");

    assert!(narrow.contains("… +6 lines"), "narrow frame: {narrow}");
    assert!(wide.contains("… +6 lines"), "wide frame: {wide}");
}

#[test]
fn long_output_lines_wrap_before_the_clamp_so_a_few_cannot_flood_the_fold() {
    let workspace = workspace_dir();
    let output = (1..=4)
        .map(|line| format!("line {line} {}", "x".repeat(200)))
        .collect::<Vec<_>>()
        .join("\n");
    let (snapshot, _) =
        command_activity_session(workspace.path(), ActivityStatus::Completed, &output, false);
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with very long output lines");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ cargo test") as u16,
    )
    .expect("open the command's Peek");

    let peek = rendered_application_rows_at(&application, 60, 24).join("\n");

    assert!(
        peek.contains("… +3 lines"),
        "the marker counts the three source lines the wrapped-row budget hides: {peek}"
    );
    assert!(
        peek.contains("line 4") && !peek.contains("line 3 "),
        "the Peek keeps only the tail the row budget allows: {peek}"
    );
}

#[test]
fn a_fold_click_waits_for_release_and_a_drag_never_toggles_it() {
    use crossterm::event::MouseButton;

    for (motion_column, release_column, is_click) in [
        (None, 6, true),
        (Some(6), 6, true),
        (None, 7, false),
        (Some(7), 7, false),
        (Some(7), 6, false),
    ] {
        let workspace = workspace_dir();
        let (snapshot, _) = command_activity_session(
            workspace.path(),
            ActivityStatus::Completed,
            &numbered_output(12),
            false,
        );
        let mut application = connected_application(workspace.path());
        ungroup(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .unwrap();
        let before = rendered_application_rows_at(&application, 60, 24);
        let row = rendered_row(&before, "✓ cargo test") as u16;
        let mouse = |kind, column| {
            InputEvent::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        application
            .handle_terminal_event(mouse(MouseEventKind::Down(MouseButton::Left), 6))
            .unwrap();
        assert_eq!(
            rendered_application_rows_at(&application, 60, 24),
            before,
            "pressing alone must not open the fold"
        );
        if let Some(column) = motion_column {
            application
                .handle_terminal_event(mouse(MouseEventKind::Drag(MouseButton::Left), column))
                .unwrap();
            assert_eq!(rendered_application_rows_at(&application, 60, 24), before);
        }
        application
            .handle_terminal_event(mouse(MouseEventKind::Up(MouseButton::Left), release_column))
            .unwrap();
        let after = rendered_application_rows_at(&application, 60, 24);
        if !is_click {
            assert_eq!(
                after, before,
                "a drag must not toggle, even when it returns to the anchor"
            );
        } else {
            assert!(
                after.join("\n").contains("output line 12"),
                "a click opens the fold"
            );
        }
    }
}

#[test]
fn a_command_fold_opens_in_stages_and_folds_back_from_the_header() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long command activity");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);

    assert_eq!(
        left_click_at(
            &mut application,
            rendered_row(&folded_rows, "✓ cargo test") as u16
        )
        .expect("click the folded row"),
        ApplicationTransition::Continue
    );
    let peek_rows = rendered_application_rows_at(&application, 60, 24);
    let peek = peek_rows.join("\n");
    for tail in ["output line 7", "output line 12"] {
        assert!(peek.contains(tail), "the Peek shows the tail: {peek}");
    }
    for hidden in ["output line 1 ", "output line 6"] {
        assert!(!peek.contains(hidden), "the Peek hides the head: {peek}");
    }
    assert!(
        peek.contains("… +6 lines"),
        "the Peek counts what it still hides: {peek}"
    );
    assert!(
        rendered_row(&peek_rows, "… +6 lines") < rendered_row(&peek_rows, "output line 7"),
        "the fold marker sits above the tail it stands in for: {peek}"
    );

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "… +6 lines") as u16,
    )
    .expect("click the fold marker");
    let expanded_rows = rendered_application_rows_at(&application, 60, 24);
    let expanded = expanded_rows.join("\n");
    for line in 1..=12 {
        assert!(
            expanded.contains(&format!("output line {line}")),
            "the marker opens the fold the rest of the way: {expanded}"
        );
    }
    assert!(
        !expanded.contains("… +"),
        "no fold marker remains: {expanded}"
    );

    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "✓ cargo test") as u16,
    )
    .expect("click the entry header");
    let refolded = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        refolded.contains("✓ cargo test") && !refolded.contains("output line"),
        "clicking the header folds the entry back to its single row: {refolded}"
    );
}

#[test]
fn a_failed_command_opens_to_its_peek_by_default() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = command_activity_session(
        workspace.path(),
        ActivityStatus::Failed,
        &numbered_output(12),
        false,
    );
    assert_eq!(snapshot.activities[0].id(), activity_id);
    let Activity::Command { exit_status, .. } = &mut snapshot.activities[0] else {
        panic!("the session's activity is a command");
    };
    *exit_status = Some(3);
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a failed command");

    let rendered = rendered_application_rows_at(&application, 60, 24).join("\n");

    assert!(
        rendered.contains("× cargo test (exit 3)"),
        "the failed header names its exit status: {rendered}"
    );
    assert!(
        rendered.contains("… +6 lines") && rendered.contains("output line 12"),
        "a failed command opens to its Peek, where the error lives: {rendered}"
    );
    assert!(
        !rendered.contains("output line 6"),
        "the Peek still keeps the head behind its marker: {rendered}"
    );
}

#[test]
fn expanding_failed_command_blank_output_keeps_working_tail_visible() {
    let workspace = workspace_dir();
    let output = format!("{}\n\n{}", numbered_output(9), prefixed_output("tail", 3));
    let (mut snapshot, _) =
        command_activity_session(workspace.path(), ActivityStatus::Failed, &output, false);
    snapshot.session.working_since = Some(SessionTimestamp::now());
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a working session with blank command output");

    let peek_rows = rendered_application_rows_at(&application, 60, 24);
    let peek = peek_rows.join("\n");
    assert!(
        peek.contains("Working ("),
        "the Peek keeps the tail: {peek}"
    );
    assert!(
        !peek.contains("Latest ↓"),
        "a view following the tail has no Latest affordance: {peek}"
    );

    left_click_at(&mut application, rendered_row(&peek_rows, "… +") as u16)
        .expect("expand the failed command from its Peek");

    let expanded_rows = rendered_application_rows_at(&application, 60, 24);
    let expanded = expanded_rows.join("\n");
    assert!(
        expanded.contains("Working ("),
        "blank expanded output cannot clip the working tail: {expanded}"
    );
    assert!(
        !expanded.contains("Latest ↓"),
        "expanding a fold does not leave the followed-latest position: {expanded}"
    );

    let resized_rows = rendered_application_rows_at(&application, 72, 20);
    let resized = resized_rows.join("\n");
    assert!(
        resized.contains("Working (") && !resized.contains("Latest ↓"),
        "resizing a followed-latest view keeps its working tail: {resized}"
    );

    let restored_rows = rendered_application_rows_at(&application, 60, 24);
    left_click_at(
        &mut application,
        rendered_row(&restored_rows, "× cargo test") as u16,
    )
    .expect("collapse the expanded failed command");
    let collapsed = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        collapsed.contains("Working (") && !collapsed.contains("Latest ↓"),
        "collapsing the fold keeps the followed working tail: {collapsed}"
    );
}

#[test]
fn streaming_blank_command_output_keeps_working_tail_visible() {
    let workspace = workspace_dir();
    let output = format!("{}\n\n{}", numbered_output(9), prefixed_output("tail", 3));
    let (mut snapshot, activity_id) =
        command_activity_session(workspace.path(), ActivityStatus::Active, &output, false);
    snapshot.session.working_since = Some(SessionTimestamp::now());
    let session_id = snapshot.session.id;
    let revision = snapshot.revision;
    let mut application = session_opened_under(
        workspace.path(),
        EffectiveSettings {
            transcript: TranscriptSettings {
                command_auto_expand: CommandAutoExpand::AfterMillis(0),
                groups: GroupPosture::Off,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["transcript.groups", "transcript.commandAutoExpand"],
        snapshot,
    );
    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("promote the streaming command to its live tail");

    let before = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        before.contains("Working (") && !before.contains("Latest ↓"),
        "expanded blank output keeps the followed working tail: {before}"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::CommandOutputAppended {
                    activity_id,
                    content: "\n\nstreamed tail".to_owned(),
                }],
            },
        )))
        .expect("grow the streaming command through another blank line");

    let grown = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        grown.contains("streamed tail"),
        "streamed output arrives: {grown}"
    );
    assert!(
        grown.contains("Working (") && !grown.contains("Latest ↓"),
        "blank streaming growth keeps the followed working tail: {grown}"
    );
}

#[test]
fn blank_status_and_error_lines_keep_working_tail_visible() {
    let workspace = workspace_dir();
    let text = format!(
        "{}\n\n{}",
        prefixed_output("detail", 9),
        prefixed_output("tail", 3)
    );
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Report progress",
        workspace.path(),
    );
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    snapshot.session.working_since = Some(SessionTimestamp::now());
    snapshot.activities[0] = Activity::Error {
        id: snapshot.activities[0].id(),
        turn_id,
        text: text.clone(),
    };
    let status_id = ActivityId::new();
    snapshot.activities.push(Activity::Status {
        id: status_id,
        turn_id,
        text,
    });
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: status_id,
    });
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a working session with blank Status and Error lines");

    let rendered = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        rendered.contains("Working (") && !rendered.contains("Latest ↓"),
        "blank Status and Error lines keep the followed working tail: {rendered}"
    );
}

#[test]
fn a_failed_command_with_no_exit_status_still_opens_to_its_peek() {
    let workspace = workspace_dir();
    let (mut snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Failed,
        &numbered_output(12),
        false,
    );
    let Activity::Command { exit_status, .. } = &mut snapshot.activities[0] else {
        panic!("the session's activity is a command");
    };
    *exit_status = None;
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a command that failed before it ran");

    let rendered = rendered_application_rows_at(&application, 60, 24).join("\n");

    assert!(
        rendered.contains("× cargo test") && !rendered.contains("(exit"),
        "a command that never ran reports no exit status: {rendered}"
    );
    assert!(
        rendered.contains("… +6 lines") && rendered.contains("output line 12"),
        "a failed command opens to its Peek whether or not it exited: {rendered}"
    );
}

#[test]
fn a_command_interrupted_without_being_watched_folds_to_its_single_row() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Interrupted,
        &numbered_output(12),
        false,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with an interrupted command");

    let buffer = rendered_application_buffer(&application, 60, 24);
    let rendered = buffer_rows(&buffer).join("\n");

    assert!(
        rendered.contains("× cargo test") && !rendered.contains("(exit"),
        "the interrupted row reports no exit status: {rendered}"
    );
    assert_eq!(
        text_cell(&buffer, "× cargo test").fg,
        PANDA.warning,
        "an interrupted command wears the warning face, as a stop rather than a failure"
    );
    assert!(
        !rendered.contains("output line") && !rendered.contains("… +"),
        "without the watcher's interrupt override, an interrupted command folds \
         like a success — its Peek is the override's doing, not a default: {rendered}"
    );
}

#[test]
fn a_tool_call_interrupted_without_being_watched_folds_to_its_single_row() {
    let workspace = workspace_dir();
    let (snapshot, _) = tool_call_output_session(
        workspace.path(),
        ActivityStatus::Interrupted,
        &numbered_output(12),
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with an interrupted tool call");

    let buffer = rendered_application_buffer(&application, 60, 24);
    let rendered = buffer_rows(&buffer).join("\n");

    assert_eq!(
        text_cell(&buffer, "× github/search_issues").fg,
        PANDA.warning,
        "an interrupted tool call wears the warning face: {rendered}"
    );
    assert!(
        !rendered.contains("output line") && !rendered.contains("… +"),
        "an interrupted tool call folds like a success: {rendered}"
    );
}

#[test]
fn a_folded_failed_row_keeps_its_exit_suffix_past_the_clamp() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = command_activity_session(
        workspace.path(),
        ActivityStatus::Failed,
        &numbered_output(12),
        false,
    );
    assert_eq!(snapshot.activities[0].id(), activity_id);
    let Activity::Command {
        command,
        exit_status,
        ..
    } = &mut snapshot.activities[0]
    else {
        panic!("the session's activity is a command");
    };
    *command =
        "cargo run --release --bin very-long-binary-name --features one,two,three".to_owned();
    *exit_status = Some(17);
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long failed command");
    let peek_rows = rendered_application_rows_at(&application, 40, 24);

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "× cargo run") as u16,
    )
    .expect("fold the failed command to its single row");

    let rows = rendered_application_rows_at(&application, 40, 24);
    let header = rows
        .iter()
        .find(|row| row.contains("× cargo run"))
        .expect("the folded failed row renders");
    assert!(
        header.trim_end().ends_with("… (exit 17)"),
        "the clamp eats the command's tail, never the exit suffix: {header}"
    );
}

#[test]
fn the_folded_row_hides_the_cwd_line_until_the_peek() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    assert_eq!(snapshot.activities[0].id(), activity_id);
    let Activity::Command { cwd, .. } = &mut snapshot.activities[0] else {
        panic!("the session's activity is a command");
    };
    *cwd = Some("/fixture/work".into());
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a command that has a cwd");

    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    assert!(
        !folded_rows.join("\n").contains("in /fixture/work"),
        "the single folded row keeps the cwd line back: {folded_rows:?}"
    );

    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ cargo test") as u16,
    )
    .expect("open the command's Peek");
    let peek = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        peek.contains("in /fixture/work"),
        "the Peek brings the full header back, cwd included: {peek}"
    );
}

#[test]
fn a_peek_that_fits_everything_shows_no_marker_and_folds_back_from_its_header() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(4),
        false,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a short-output command");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);

    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ cargo test") as u16,
    )
    .expect("open the command's Peek");
    let peek_rows = rendered_application_rows_at(&application, 60, 24);
    let peek = peek_rows.join("\n");
    for line in 1..=4 {
        assert!(
            peek.contains(&format!("output line {line}")),
            "a Peek whose budget fits everything shows it all: {peek}"
        );
    }
    assert!(
        !peek.contains("… +"),
        "a fold marker never says +0 lines: {peek}"
    );

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "output line 2") as u16,
    )
    .expect("click the revealed output");
    assert!(
        rendered_application_rows_at(&application, 60, 24)
            .join("\n")
            .contains("output line 2"),
        "with nothing left to reveal, an output click changes nothing"
    );

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "✓ cargo test") as u16,
    )
    .expect("click the entry header");
    let refolded = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        !refolded.contains("output line"),
        "the header folds the merged Peek straight back to its single row: {refolded}"
    );
}

#[test]
fn clicks_on_revealed_output_change_nothing() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long command activity");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ cargo test") as u16,
    )
    .expect("open the command's Peek");
    let peek_rows = rendered_application_rows_at(&application, 60, 24);

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "output line 9") as u16,
    )
    .expect("click a revealed tail line");
    let after_peek_click = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        after_peek_click.contains("… +6 lines") && !after_peek_click.contains("output line 6"),
        "a click on the Peek's output moves nothing, keeping the surface free for selection: {after_peek_click}"
    );

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "… +6 lines") as u16,
    )
    .expect("open the fold the rest of the way");
    let expanded_rows = rendered_application_rows_at(&application, 60, 24);
    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "output line 6") as u16,
    )
    .expect("click inside the fully revealed output");

    let after = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        after.contains("output line 6") && !after.contains("… +"),
        "a click on output never folds away the content under the pointer: {after}"
    );
}

#[test]
fn toggling_the_fold_posture_expands_every_entry_and_clears_per_entry_overrides() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long command activity");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ cargo test") as u16,
    )
    .expect("open one entry's Peek by hand");

    press_leader_chord(&mut application, 'f');
    let expanded = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        expanded.contains("output line 6") && !expanded.contains("… +"),
        "the expanded posture shows every entry in full: {expanded}"
    );

    press_leader_chord(&mut application, 'f');
    let refolded = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        refolded.contains("✓ cargo test") && !refolded.contains("output line"),
        "flipping back folds the entry the reader had opened by hand: {refolded}"
    );
}

/// A client that received the effective-settings snapshot on connect and then
/// opened `snapshot`, which is the order the protocol guarantees: the snapshot
/// is the first event on the lifecycle stream, and attaching a Session takes a
/// reader's action after that.
fn session_opened_under(
    workspace: &std::path::Path,
    mut settings: EffectiveSettings,
    pinned: &[&str],
    snapshot: shaman::protocol::SessionSnapshot,
) -> Application {
    // These fixtures exercise Transcript behavior at their stated frame
    // widths. Keep the adjacent Sidebar out of that width unless a test is
    // explicitly about composing the two surfaces.
    settings.sidebar.initial_visibility = shaman::protocol::SidebarVisibility::Hidden;
    settings.aside.initial_visibility = shaman::protocol::AsideVisibility::Hidden;
    let mut application = connected_application(workspace);
    deliver_settings(&mut application, settings, pinned);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("open a session view under the pinned settings");
    application
}

/// Turns grouping off for a client that has not received Settings yet, so a
/// test about how one command, Tool Call or File Change folds, selects, or colors reads
/// that entry's own row rather than the Group of one it would otherwise stand
/// in. The Sidebar and Aside stay hidden, as they are before any Settings
/// arrive, so the frame keeps the width the test was written against.
pub(super) fn ungroup(application: &mut Application) {
    ungroup_with_theme(application, None);
}

fn ungroup_with_theme(application: &mut Application, theme: Option<&str>) {
    let mut settings = settings_with_groups(GroupPosture::Off);
    if let Some(theme) = theme {
        settings.appearance.theme = theme.to_owned();
    }
    settings.sidebar.initial_visibility = shaman::protocol::SidebarVisibility::Hidden;
    settings.aside.initial_visibility = shaman::protocol::AsideVisibility::Hidden;
    deliver_settings(application, settings, &["transcript.groups"]);
}

/// Pushes an effective-settings snapshot at a client, the way the server does
/// on connect and after every accepted edit.
fn deliver_settings(application: &mut Application, settings: EffectiveSettings, pinned: &[&str]) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings,
                pinned: pinned
                    .iter()
                    .map(|key| ((*key).to_owned(), std::path::PathBuf::new()))
                    .collect(),
                diagnostics: Vec::new(),
            },
        )))
        .expect("receive the effective-settings snapshot");
}

/// The same client, opened under one pinned default Fold posture — and with
/// Reasoning shown, because a posture is only visible in entries the reader is
/// shown and these fixtures think as well as work.
fn session_opened_at(
    workspace: &std::path::Path,
    posture: FoldPosture,
    snapshot: shaman::protocol::SessionSnapshot,
) -> Application {
    session_opened_under(
        workspace,
        EffectiveSettings {
            transcript: TranscriptSettings {
                default_fold_posture: posture,
                reasoning_visibility: ReasoningVisibility::Shown,
                // A posture test reads each entry's own Fold, so no entry
                // hides behind a Group.
                groups: GroupPosture::Off,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &[
            "transcript.defaultFoldPosture",
            "transcript.reasoningVisibility",
            "transcript.groups",
        ],
        snapshot,
    )
}

/// A connected client whose reader asked to see Reasoning. Shaman hides it by
/// default — a Transcript leads with the work and the answer rather than the
/// account of how the agent got there — so every test about how a Reasoning
/// row, Group, or Fold presents starts by turning it on.
fn client_showing_reasoning(workspace: &std::path::Path) -> Application {
    let mut application = connected_application(workspace);
    let mut settings = settings_with_reasoning(ReasoningVisibility::Shown);
    // Initial visibility is seeded by the first Settings snapshot, so hide
    // the Sidebar here rather than trying to correct the fixture later.
    settings.sidebar.initial_visibility = shaman::protocol::SidebarVisibility::Hidden;
    settings.aside.initial_visibility = shaman::protocol::AsideVisibility::Hidden;
    deliver_settings(
        &mut application,
        settings,
        &["transcript.reasoningVisibility"],
    );
    application
}

/// Effective settings whose only departure from the built-in defaults is
/// whether a Transcript shows Reasoning at all.
fn settings_with_reasoning(visibility: ReasoningVisibility) -> EffectiveSettings {
    EffectiveSettings {
        transcript: TranscriptSettings {
            reasoning_visibility: visibility,
            ..TranscriptSettings::default()
        },
        ..EffectiveSettings::default()
    }
}

#[test]
fn the_pinned_default_fold_posture_opens_a_fresh_session_view_expanded() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );

    let application = session_opened_at(workspace.path(), FoldPosture::Expanded, snapshot);

    let opened = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        opened.contains("output line 6") && !opened.contains("… +"),
        "the pinned expanded posture opens the view with every fold expanded: {opened}"
    );
}

#[test]
fn the_folded_default_fold_posture_keeps_a_fresh_session_view_folded() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );

    let application = session_opened_at(workspace.path(), FoldPosture::Folded, snapshot);

    let opened = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        opened.contains("✓ cargo test") && !opened.contains("output line"),
        "the folded posture opens the view the way an unpinned setting does: {opened}"
    );
}

#[test]
fn the_expanded_default_fold_posture_leaves_the_fold_toggle_flipping_as_before() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut application = session_opened_at(workspace.path(), FoldPosture::Expanded, snapshot);

    press_leader_chord(&mut application, 'f');
    let folded = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        folded.contains("✓ cargo test") && !folded.contains("output line"),
        "the toggle folds the view away from the pinned posture: {folded}"
    );

    press_leader_chord(&mut application, 'f');
    let expanded = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        expanded.contains("output line 6") && !expanded.contains("… +"),
        "flipping back reaches the expanded posture again: {expanded}"
    );
}

#[test]
fn the_expanded_default_fold_posture_leaves_the_turn_fold_axis_alone() {
    let workspace = workspace_dir();
    let snapshot = settled_turn_session(
        workspace.path(),
        "Run the workflow",
        "The workflow is green.",
    );
    let mut application = session_opened_at(workspace.path(), FoldPosture::Expanded, snapshot);

    let opened = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        opened.contains("✓ Worked") && !opened.contains("Reading the workflow"),
        "the fold setting speaks for folds alone: a settled turn still stands \
         as its turn fold marker: {opened}"
    );

    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::TranscriptTurnsToggle,
        )))
        .expect("open every turn fold");

    let expanded = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        expanded.contains("Reading the workflow"),
        "the turn posture toggle opens every turn fold as it did before: {expanded}"
    );
}

#[test]
fn error_and_status_activities_are_never_folded() {
    let workspace = workspace_dir();
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Run the test suite",
        workspace.path(),
    );
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let status_id = ActivityId::new();
    snapshot.activities[0] = Activity::Error {
        id: snapshot.activities[0].id(),
        turn_id,
        text: (1..=10)
            .map(|line| format!("failure detail {line}"))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    snapshot.activities.push(Activity::Status {
        id: status_id,
        turn_id,
        text: (1..=10)
            .map(|line| format!("status detail {line}"))
            .collect::<Vec<_>>()
            .join("\n"),
    });
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: status_id,
    });
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long Error and Status");

    let rendered = rendered_application_rows_at(&application, 60, 40).join("\n");

    for line in 1..=10 {
        assert!(
            rendered.contains(&format!("failure detail {line}")),
            "a failure the reader cannot see is the one thing a fold must never hide: {rendered}"
        );
        assert!(
            rendered.contains(&format!("status detail {line}")),
            "Status activities are not folded: {rendered}"
        );
    }
    assert!(
        !rendered.contains("… +"),
        "no fold marker appears: {rendered}"
    );
}

#[test]
fn file_change_activities_fold_past_the_path_budget_and_expand_on_click() {
    let workspace = workspace_dir();
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Change these files",
        workspace.path(),
    );
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    snapshot.activities[0] = Activity::FileChange {
        id: snapshot.activities[0].id(),
        turn_id,
        status: ActivityStatus::Completed,
        changes: (1..=7)
            .map(|change| FileChange::Add {
                path: format!("src/file{change}.rs").into(),
            })
            .collect(),
        diff_summary: None,
    };
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with many file changes");

    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    let folded = folded_rows.join("\n");
    assert!(
        folded.contains("✓ Created src/file4.rs"),
        "the budget lists four paths: {folded}"
    );
    assert!(
        !folded.contains("✓ Created src/file5.rs"),
        "paths past the budget are folded away: {folded}"
    );
    assert!(
        folded.contains("… +3 more"),
        "the fold marker counts the paths it hides: {folded}"
    );

    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "… +3 more") as u16,
    )
    .expect("expand the file-change entry");
    let expanded = rendered_application_rows_at(&application, 60, 24).join("\n");
    for change in 1..=7 {
        assert!(
            expanded.contains(&format!("✓ Created src/file{change}.rs")),
            "expanding lists every stored path: {expanded}"
        );
    }
}

/// A Session whose single Activity is a Reasoning block, so a test can drive
/// one entry's Fold without competing transcript content.
fn reasoning_activity_session(
    workspace: &std::path::Path,
    status: ActivityStatus,
    title: Option<&str>,
    content: &str,
    duration_ms: Option<u64>,
) -> (shaman::protocol::SessionSnapshot, ActivityId) {
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Explain the transcript",
        workspace,
    );
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let activity_id = snapshot.activities[0].id();
    snapshot.activities[0] = Activity::Reasoning {
        id: activity_id,
        turn_id,
        status,
        title: title.map(ToOwned::to_owned),
        content: content.to_owned(),
        content_truncated: false,
        duration_ms,
    };
    (snapshot, activity_id)
}

#[test]
fn folded_reasoning_is_one_line_naming_its_title_and_how_long_it_took() {
    let workspace = workspace_dir();
    let (snapshot, _) = reasoning_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        Some("Inspecting the seam"),
        "Reading the projection.\n\nThen the store.",
        Some(72_000),
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a settled reasoning activity");

    let folded_rows = rendered_application_rows_at(&application, 72, 24);
    let folded = folded_rows.join("\n");
    assert_eq!(
        folded_rows[rendered_row(&folded_rows, "Thought: Inspecting the seam")].trim_end(),
        "    ✓ Thought: Inspecting the seam · 1m 12s · +3 lines",
        "a folded reasoning block is one line naming its title, its duration, \
         and how much its fold hides"
    );
    assert!(
        !folded.contains("Reading the projection"),
        "a folded reasoning block hides the summary itself: {folded}"
    );

    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "Thought: Inspecting the seam") as u16,
    )
    .expect("expand the reasoning entry");
    let expanded_rows = rendered_application_rows_at(&application, 72, 24);
    let expanded = expanded_rows.join("\n");
    for revealed in ["Reading the projection.", "Then the store."] {
        assert!(
            expanded.contains(revealed),
            "expanding a reasoning block reveals everything stored: {expanded}"
        );
    }
    assert_eq!(
        expanded_rows[rendered_row(&expanded_rows, "Thought: Inspecting the seam")].trim_end(),
        "    ✓ Thought: Inspecting the seam · 1m 12s",
        "an expanded reasoning block keeps the header that re-folds it, and drops \
         the count of what it is no longer hiding"
    );
}

#[test]
fn reasoning_still_running_heads_with_its_running_label_and_no_duration() {
    let workspace = workspace_dir();
    let (snapshot, _) = reasoning_activity_session(
        workspace.path(),
        ActivityStatus::Active,
        Some("Inspecting the seam"),
        "Reading the projection.",
        None,
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a streaming reasoning activity");

    let streaming_rows = rendered_application_rows_at(&application, 72, 24);
    let streaming = streaming_rows.join("\n");

    let header = &streaming_rows[rendered_row(&streaming_rows, "Thinking: Inspecting the seam")];
    assert_eq!(
        header.trim_end(),
        "    ⠋ Thinking: Inspecting the seam · +1 lines",
        "a reasoning block still running heads with its running label and no duration"
    );
    assert!(
        !streaming.contains("Reading the projection."),
        "a reasoning block still running is folded like any other: {streaming}"
    );
}

#[test]
fn untitled_reasoning_heads_with_the_label_alone() {
    let workspace = workspace_dir();
    let (snapshot, _) = reasoning_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        None,
        "Reading the projection.",
        Some(4_200),
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with an untitled reasoning activity");

    let folded = rendered_application_rows_at(&application, 72, 24).join("\n");

    assert!(
        folded.contains("Thought · 4s · +1 lines"),
        "a reasoning block the provider never titled still heads its fold: {folded}"
    );
}

#[test]
fn a_reasoning_block_that_settled_empty_renders_no_row_in_either_posture() {
    let workspace = workspace_dir();
    let (snapshot, _) = reasoning_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        None,
        "",
        Some(276),
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a reasoning block the provider never described");

    let folded = rendered_application_rows_at(&application, 72, 24).join("\n");
    assert!(
        folded.contains("Explain the transcript"),
        "the rest of the transcript still renders: {folded}"
    );
    assert_reasoning_shows_nothing(
        &folded,
        "a reasoning block that settled with no title and no content shows nothing",
    );

    press_leader_chord(&mut application, 'f');
    let expanded = rendered_application_rows_at(&application, 72, 24).join("\n");
    assert_reasoning_shows_nothing(
        &expanded,
        "the expanded posture has nothing to open for an empty block",
    );
}

/// Asserts a rendered Transcript carries no trace of a Reasoning block: no
/// header in either of its wordings, and none of the fixture duration that
/// would ride one.
#[track_caller]
fn assert_reasoning_shows_nothing(rendered: &str, why: &str) {
    for absent in ["Thought", "Thinking", "276ms"] {
        assert!(
            !rendered.contains(absent),
            "{why}, but {absent:?} rendered: {rendered}"
        );
    }
}

#[test]
fn hidden_reasoning_shows_no_row_however_fully_the_provider_described_it() {
    let workspace = workspace_dir();
    let (snapshot, _) = reasoning_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        Some("Inspecting the seam"),
        "Reading the projection.",
        Some(72_000),
    );
    let mut application = session_opened_under(
        workspace.path(),
        settings_with_reasoning(ReasoningVisibility::Hidden),
        &["transcript.reasoningVisibility"],
        snapshot,
    );

    let folded = rendered_application_rows_at(&application, 72, 24).join("\n");
    assert!(
        folded.contains("Explain the transcript"),
        "the rest of the transcript still renders: {folded}"
    );
    for absent in ["Thought", "Thinking", "Inspecting the seam", "1m 12s"] {
        assert!(
            !folded.contains(absent),
            "a hidden reasoning block draws no row at all, but {absent:?} rendered: {folded}"
        );
    }

    press_leader_chord(&mut application, 'f');
    let expanded = rendered_application_rows_at(&application, 72, 24).join("\n");
    assert!(
        !expanded.contains("Reading the projection."),
        "the expanded posture has nothing to open for a hidden block: {expanded}"
    );
}

#[test]
fn reasoning_stays_hidden_until_a_reader_asks_for_it_and_arrives_in_the_open_view() {
    let workspace = workspace_dir();
    let (snapshot, _) = reasoning_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        Some("Inspecting the seam"),
        "Reading the projection.",
        Some(72_000),
    );
    let mut application = session_opened_under(
        workspace.path(),
        EffectiveSettings::default(),
        &[],
        snapshot,
    );
    assert!(
        !rendered_application_rows_at(&application, 72, 24)
            .join("\n")
            .contains("Thought"),
        "the built-in default keeps thinking out of the transcript"
    );

    deliver_settings(
        &mut application,
        settings_with_reasoning(ReasoningVisibility::Shown),
        &["transcript.reasoningVisibility"],
    );
    assert!(
        rendered_application_rows_at(&application, 72, 24)
            .join("\n")
            .contains("Thought: Inspecting the seam"),
        "asking for reasoning reaches the view the reader already has open — \
         unlike a default fold posture, which only decides where a view starts — \
         and brings back the block that arrived while it was hidden"
    );

    deliver_settings(&mut application, EffectiveSettings::default(), &[]);
    assert!(
        !rendered_application_rows_at(&application, 72, 24)
            .join("\n")
            .contains("Thought"),
        "unpinning the setting returns the transcript to its quiet default"
    );
}

#[test]
fn a_reasoning_block_interrupted_before_it_said_anything_renders_no_row() {
    let workspace = workspace_dir();
    let (snapshot, _) =
        reasoning_activity_session(workspace.path(), ActivityStatus::Failed, None, "", None);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose reasoning block was cut off before it said anything");

    let rendered = rendered_application_rows_at(&application, 72, 24).join("\n");
    assert_reasoning_shows_nothing(
        &rendered,
        "a block cut off before the provider described it settled with nothing to show",
    );
    assert!(
        !rendered.contains("interrupted"),
        "how the thinking ended is the turn's story, not an empty block's: {rendered}"
    );
}

#[test]
fn an_interrupted_reasoning_block_that_said_something_keeps_its_row() {
    let workspace = workspace_dir();
    let (snapshot, _) = reasoning_activity_session(
        workspace.path(),
        ActivityStatus::Failed,
        None,
        "Reading the projection.",
        None,
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose reasoning block was cut off mid-summary");

    let rows = rendered_application_rows_at(&application, 72, 24);
    assert_eq!(
        rows[rendered_row(&rows, "Thinking interrupted")].trim_end(),
        "    × Thinking interrupted · +1 lines",
        "a block that said something before it was cut off still stands for what it said"
    );
}

#[test]
fn a_reasoning_block_whose_content_the_cap_dropped_keeps_its_row() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = reasoning_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        None,
        "",
        Some(276),
    );
    let Some(Activity::Reasoning {
        content_truncated, ..
    }) = snapshot
        .activities
        .iter_mut()
        .find(|activity| activity.id() == activity_id)
    else {
        panic!("the fixture's activity is the reasoning block");
    };
    *content_truncated = true;
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose reasoning block lost its content to the cap");

    let rendered = rendered_application_rows_at(&application, 72, 24).join("\n");
    assert!(
        rendered.contains("Thought · 276ms"),
        "content the cap cut away still happened, so the block keeps its row: {rendered}"
    );

    press_leader_chord(&mut application, 'g');
    let expanded = rendered_application_rows_at(&application, 72, 24).join("\n");
    assert!(
        expanded.contains("[Reasoning truncated]"),
        "and the row opens onto the marker saying what was dropped: {expanded}"
    );
}

#[test]
fn a_live_reasoning_block_that_settles_empty_loses_the_row_it_was_streaming_in() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let (mut snapshot, activity_id) =
        reasoning_activity_session(workspace.path(), ActivityStatus::Active, None, "", None);
    snapshot.session.id = session_id;
    let next_revision = SessionRevision(snapshot.revision.0 + 1);
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose reasoning block has only just started");
    assert!(
        rendered_application_rows_at(&application, 72, 24)
            .join("\n")
            .contains("Thinking"),
        "the reader watching the turn sees that it is thinking"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: next_revision,
                changes: vec![SessionChange::ReasoningStatusChanged {
                    activity_id,
                    status: ActivityStatus::Completed,
                    duration_ms: Some(276),
                }],
            },
        )))
        .expect("project the reasoning block settling with nothing to show");

    assert_reasoning_shows_nothing(
        &rendered_application_rows_at(&application, 72, 24).join("\n"),
        "the block settled empty, so the row it was streaming in goes with it",
    );
}

#[test]
fn a_reasoning_block_the_provider_only_titled_still_renders_its_row() {
    let workspace = workspace_dir();
    let (snapshot, _) = reasoning_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        Some("Inspecting the seam"),
        "",
        Some(4_200),
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a titled but wordless reasoning block");

    let rows = rendered_application_rows_at(&application, 72, 24);
    assert_eq!(
        rows[rendered_row(&rows, "Thought: Inspecting the seam")].trim_end(),
        "    ✓ Thought: Inspecting the seam · 4s",
        "a title is something to say, so the block keeps its row"
    );
}

#[test]
fn a_reasoning_block_still_running_renders_before_the_provider_describes_it() {
    let workspace = workspace_dir();
    let (snapshot, _) =
        reasoning_activity_session(workspace.path(), ActivityStatus::Active, None, "", None);
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose reasoning block has only just started");

    let rows = rendered_application_rows_at(&application, 72, 24);
    assert_eq!(
        rows[rendered_row(&rows, "Thinking")].trim_end(),
        "    ⠋ Thinking",
        "a block that has not settled is live progress, so it keeps its row"
    );
}

/// A Session whose single Activity is a Subagent row, so a test can drive one
/// delegation's presentation without competing transcript content.
fn subagent_activity_session(
    workspace: &std::path::Path,
    status: ActivityStatus,
    description: &str,
    duration_ms: Option<u64>,
) -> (shaman::protocol::SessionSnapshot, ActivityId) {
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Delegate the mapping",
        workspace,
    );
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let activity_id = snapshot.activities[0].id();
    snapshot.activities[0] = Activity::Subagent {
        id: activity_id,
        turn_id,
        status,
        name: "Explore".to_owned(),
        description: description.to_owned(),
        model: None,
        session_id: SessionId::new(),
        brokered: false,
        duration_ms,
        delegated_at: None,
        origin: None,
        origin_fingerprint: None,
        workspace_path: None,
    };
    (snapshot, activity_id)
}

#[test]
fn subagent_rows_render_working_settled_failed_and_stopped_states() {
    let workspace = workspace_dir();
    let cases = [
        (
            ActivityStatus::Active,
            None,
            "⠋ Subagent: Explore: Map the provider seams",
            PANDA.primary,
        ),
        (
            ActivityStatus::Completed,
            Some(12_000),
            "✓ Subagent: Explore: Map the provider seams · 12s",
            PANDA.muted,
        ),
        (
            ActivityStatus::Failed,
            Some(3_000),
            "× Subagent: Explore: Map the provider seams · 3s",
            PANDA.error,
        ),
        // Stopped on request wears the interrupted Turn's own face, so a stop
        // reads as a stop rather than as the Subagent going wrong.
        (
            ActivityStatus::Interrupted,
            Some(8_000),
            "× Subagent: Explore: Map the provider seams · 8s",
            PANDA.warning,
        ),
    ];

    for (status, duration_ms, heading, color) in cases {
        let (snapshot, _) = subagent_activity_session(
            workspace.path(),
            status,
            "Map the provider seams",
            duration_ms,
        );
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach session with a subagent activity");

        let buffer = rendered_application_buffer(&application, 80, 22);
        let text = buffer_rows(&buffer).join("\n");
        assert!(
            text.contains(heading),
            "the subagent row reads {heading:?}:\n{text}"
        );
        assert_eq!(text_cell(&buffer, heading).fg, color);
    }
}

/// A Session whose single Activity is a Tool Call, in a Turn still working so
/// no Turn Fold stands over it.
fn tool_call_activity_session(
    workspace: &std::path::Path,
    status: ActivityStatus,
    server: Option<&str>,
    name: &str,
    input: &str,
) -> shaman::protocol::SessionSnapshot {
    let mut snapshot =
        failed_session_snapshot(SessionId::new(), PromptId::new(), "Use a tool", workspace);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let activity_id = snapshot.activities[0].id();
    snapshot.activities[0] = Activity::ToolCall {
        read: None,
        id: activity_id,
        turn_id,
        status,
        name: name.to_owned(),
        server: server.map(str::to_owned),
        input: input.to_owned(),
        input_truncated: false,
        output: "the result\nof the tool\n".to_owned(),
        output_truncated: false,
        omitted_parts: 0,
        pictures: Vec::new(),
    };
    snapshot
}

#[test]
fn tool_call_rows_lead_with_their_marker_then_their_tool_and_input() {
    let workspace = workspace_dir();
    let cases = [
        (
            ActivityStatus::Active,
            Some("github"),
            "create_issue",
            "title=Fix the seam",
            "⠋ github/create_issue title=Fix the seam",
            PANDA.primary,
        ),
        (
            ActivityStatus::Completed,
            None,
            "Read",
            "file_path=src/lib.rs",
            "✓ Read file_path=src/lib.rs",
            PANDA.success,
        ),
        (
            ActivityStatus::Failed,
            None,
            "WebFetch",
            "url=https://example.com/missing",
            "× WebFetch url=https://example.com/missing",
            PANDA.error,
        ),
        // A Tool given no arguments is its name alone.
        (
            ActivityStatus::Completed,
            Some("shaman"),
            "list_providers",
            "",
            "✓ shaman/list_providers",
            PANDA.success,
        ),
    ];

    for (status, server, name, input, heading, color) in cases {
        let snapshot = tool_call_activity_session(workspace.path(), status, server, name, input);
        let mut application = connected_application(workspace.path());
        ungroup(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach session with a tool call activity");

        let buffer = rendered_application_buffer(&application, 80, 22);
        let rows = buffer_rows(&buffer);
        assert!(
            rows.iter().any(|row| row.trim_end().ends_with(heading)),
            "the tool call row reads {heading:?}:\n{}",
            rows.join("\n")
        );
        assert_eq!(text_cell(&buffer, heading).fg, color);
        // A failed Tool Call opens to its Peek, which its own test covers.
        if status != ActivityStatus::Failed {
            assert!(
                !rows.iter().any(|row| row.contains("the result")),
                "the row alone is drawn, its output kept behind it:\n{}",
                rows.join("\n")
            );
        }
    }
}

/// However long a Tool's input runs, its row stays the one line it is,
/// clipped to the Transcript's width rather than wrapping.
#[test]
fn a_tool_call_row_is_clipped_to_one_line() {
    let workspace = workspace_dir();
    let input = format!("content={}", "y".repeat(300));
    let snapshot = tool_call_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        Some("notes"),
        "save",
        &input,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with a tool call activity");

    let rows = buffer_rows(&rendered_application_buffer(&application, 80, 22));
    let drawn = rows
        .iter()
        .filter(|row| row.contains("yyyy"))
        .collect::<Vec<_>>();
    let [row] = drawn[..] else {
        panic!(
            "the input is drawn on exactly one row:\n{}",
            rows.join("\n")
        );
    };
    assert!(
        row.contains("✓ notes/save content=yyy") && row.trim_end().ends_with('…'),
        "the row is cut short with an ellipsis: {row:?}"
    );
}

/// A Session whose single Activity is a Tool Call that returned `output`, so a
/// test can drive one entry's Fold without competing transcript content.
fn tool_call_output_session(
    workspace: &std::path::Path,
    status: ActivityStatus,
    output: &str,
) -> (shaman::protocol::SessionSnapshot, ActivityId) {
    let mut snapshot = tool_call_activity_session(
        workspace,
        status,
        Some("github"),
        "search_issues",
        "query=fold",
    );
    let activity_id = snapshot.activities[0].id();
    let Activity::ToolCall {
        output: stored_output,
        ..
    } = &mut snapshot.activities[0]
    else {
        panic!("the session's activity is a tool call");
    };
    *stored_output = output.to_owned();
    (snapshot, activity_id)
}

#[test]
fn a_tool_call_fold_opens_in_stages_and_folds_back_from_the_header() {
    let workspace = workspace_dir();
    let (snapshot, _) = tool_call_output_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long tool call result");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    let folded = folded_rows.join("\n");
    assert!(
        folded.contains("✓ github/search_issues query=fold"),
        "the folded row keeps its marker, tool, and input: {folded}"
    );
    assert!(
        !folded.contains("output line") && !folded.contains("… +"),
        "a folded tool call shows none of its output and no fold marker: {folded}"
    );

    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ github/search_issues") as u16,
    )
    .expect("click the folded row");
    let peek_rows = rendered_application_rows_at(&application, 60, 24);
    let peek = peek_rows.join("\n");
    for tail in ["output line 7", "output line 12"] {
        assert!(peek.contains(tail), "the Peek shows the tail: {peek}");
    }
    for hidden in ["output line 1 ", "output line 6"] {
        assert!(!peek.contains(hidden), "the Peek hides the head: {peek}");
    }
    assert!(
        peek.contains("… +6 lines"),
        "the Peek counts what it still hides: {peek}"
    );
    assert!(
        rendered_row(&peek_rows, "✓ github/search_issues") < rendered_row(&peek_rows, "… +6 lines")
            && rendered_row(&peek_rows, "… +6 lines") < rendered_row(&peek_rows, "output line 7"),
        "the fold marker sits between the row and the tail it stands in for: {peek}"
    );

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "… +6 lines") as u16,
    )
    .expect("click the fold marker");
    let expanded_rows = rendered_application_rows_at(&application, 60, 24);
    let expanded = expanded_rows.join("\n");
    for line in 1..=12 {
        assert!(
            expanded.contains(&format!("output line {line}")),
            "the marker opens the fold the rest of the way: {expanded}"
        );
    }
    assert!(
        !expanded.contains("… +") && !expanded.contains("not shown"),
        "no fold marker remains, and a result with no other parts notes none: {expanded}"
    );

    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "✓ github/search_issues") as u16,
    )
    .expect("click the entry header");
    let refolded = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        refolded.contains("✓ github/search_issues query=fold") && !refolded.contains("output line"),
        "clicking the header folds the entry back to its single row: {refolded}"
    );
}

/// The folded row clips a long input to the width; opening the row brings the
/// whole input back, wrapped beneath the Tool it was given to.
#[test]
fn a_tool_call_peek_brings_back_the_input_its_row_clipped() {
    let workspace = workspace_dir();
    let (mut snapshot, _) = tool_call_output_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(2),
    );
    let Activity::ToolCall { input, .. } = &mut snapshot.activities[0] else {
        panic!("the session's activity is a tool call");
    };
    *input = format!("query={} input-end", "fold ".repeat(20).trim_end());
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long tool call input");

    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    let row = &folded_rows[rendered_row(&folded_rows, "✓ github/search_issues")];
    assert!(
        row.trim_end().ends_with('…') && !folded_rows.join("\n").contains("input-end"),
        "the folded row clips its input to one line: {folded_rows:?}"
    );

    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ github/search_issues") as u16,
    )
    .expect("open the tool call's Peek");
    let buffer = rendered_application_buffer(&application, 60, 24);
    let peek_rows = buffer_rows(&buffer);
    let peek = peek_rows.join("\n");
    assert!(
        peek.contains("input-end") && peek.contains("output line 2"),
        "the Peek brings the full input back over the output: {peek}"
    );
    assert!(
        rendered_row(&peek_rows, "input-end") < rendered_row(&peek_rows, "output line 1"),
        "the input reads before the output it produced: {peek}"
    );
    let continuation = &peek_rows[rendered_row(&peek_rows, "input-end")];
    assert_eq!(
        continuation
            .chars()
            .position(|character| !character.is_whitespace()),
        Some(usize::from(
            text_position(&buffer, "github/search_issues").0
        )),
        "the wrapped input hangs beneath the tool it was given to: {peek}"
    );
}

#[test]
fn a_failed_tool_call_opens_to_its_peek_by_default() {
    let workspace = workspace_dir();
    let (snapshot, _) = tool_call_output_session(
        workspace.path(),
        ActivityStatus::Failed,
        &numbered_output(12),
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a failed tool call");

    let rendered = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        rendered.contains("× github/search_issues query=fold"),
        "the failed row is marked failed: {rendered}"
    );
    assert!(
        rendered.contains("… +6 lines") && rendered.contains("output line 12"),
        "a failed tool call opens to its Peek, where its error lives: {rendered}"
    );
    assert!(
        !rendered.contains("output line 6"),
        "the Peek still keeps the head behind its marker: {rendered}"
    );
}

#[test]
fn a_capped_tool_call_draws_a_truncation_marker_after_its_input_and_its_output() {
    let workspace = workspace_dir();
    let (mut snapshot, _) = tool_call_output_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
    );
    let Activity::ToolCall {
        input_truncated,
        output_truncated,
        ..
    } = &mut snapshot.activities[0]
    else {
        panic!("the session's activity is a tool call");
    };
    *input_truncated = true;
    *output_truncated = true;
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a capped tool call");

    let folded_rows = rendered_application_rows_at(&application, 60, 30);
    let folded = folded_rows.join("\n");
    assert!(
        !folded.contains("truncated]"),
        "the single folded row keeps even the truncation markers back: {folded}"
    );

    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ github/search_issues") as u16,
    )
    .expect("open the capped entry's Peek");
    let peek_rows = rendered_application_rows_at(&application, 60, 30);
    let peek = peek_rows.join("\n");
    assert!(
        rendered_row(&peek_rows, "✓ github/search_issues")
            < rendered_row(&peek_rows, "[input truncated]")
            && rendered_row(&peek_rows, "[input truncated]")
                < rendered_row(&peek_rows, "… +6 lines"),
        "the input's marker follows the input, ahead of the output: {peek}"
    );
    assert!(
        rendered_row(&peek_rows, "[output truncated]") > rendered_row(&peek_rows, "output line 12"),
        "the output's marker follows the output: {peek}"
    );

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "… +6 lines") as u16,
    )
    .expect("open the capped entry the rest of the way");
    let expanded_rows = rendered_application_rows_at(&application, 60, 30);
    let expanded = expanded_rows.join("\n");
    for line in 1..=12 {
        assert!(
            expanded.contains(&format!("output line {line}")),
            "expanding the fold reveals everything stored: {expanded}"
        );
    }
    assert!(
        rendered_row(&expanded_rows, "[input truncated]")
            < rendered_row(&expanded_rows, "output line 1 ")
            && rendered_row(&expanded_rows, "[output truncated]")
                > rendered_row(&expanded_rows, "output line 12"),
        "the expanded entry keeps both markers where the cap cut: {expanded}"
    );
}

/// A result's images, audio, and resources are stored only as a count, so the
/// row says how many it left out rather than which.
#[test]
fn a_tool_call_notes_how_many_non_text_parts_its_result_left_out() {
    let workspace = workspace_dir();
    for (omitted_parts, output, output_truncated, note) in [
        (1, String::new(), false, "1 non-text part not shown"),
        (3, numbered_output(12), true, "3 non-text parts not shown"),
    ] {
        let (mut snapshot, _) =
            tool_call_output_session(workspace.path(), ActivityStatus::Completed, &output);
        let Activity::ToolCall {
            omitted_parts: stored_parts,
            output_truncated: stored_truncated,
            ..
        } = &mut snapshot.activities[0]
        else {
            panic!("the session's activity is a tool call");
        };
        *stored_parts = omitted_parts;
        *stored_truncated = output_truncated;
        let mut application = connected_application(workspace.path());
        ungroup(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach a session with a tool call that left parts out");

        let folded_rows = rendered_application_rows_at(&application, 60, 30);
        assert!(
            !folded_rows.join("\n").contains("not shown"),
            "the folded row keeps the note back: {folded_rows:?}"
        );

        left_click_at(
            &mut application,
            rendered_row(&folded_rows, "✓ github/search_issues") as u16,
        )
        .expect("open the tool call's Peek");
        let peek_rows = rendered_application_rows_at(&application, 60, 30);
        let peek = peek_rows.join("\n");
        assert!(peek.contains(note), "the Peek notes {note:?}: {peek}");
        if output_truncated {
            assert!(
                rendered_row(&peek_rows, note) > rendered_row(&peek_rows, "[output truncated]"),
                "the note follows the output and its truncation marker: {peek}"
            );
        }

        press_leader_chord(&mut application, 'f');
        let expanded = rendered_application_rows_at(&application, 60, 30).join("\n");
        assert!(
            expanded.contains(note),
            "the expanded entry keeps the note: {expanded}"
        );
    }
}

#[test]
fn the_fold_posture_opens_and_folds_a_tool_call_like_every_entry() {
    let workspace = workspace_dir();
    let (snapshot, _) = tool_call_output_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
    );
    let mut application = session_opened_at(workspace.path(), FoldPosture::Expanded, snapshot);

    let opened = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        opened.contains("output line 1 ") && opened.contains("output line 12"),
        "the expanded posture opens the tool call in full: {opened}"
    );

    press_leader_chord(&mut application, 'f');
    let folded = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        folded.contains("✓ github/search_issues query=fold") && !folded.contains("output line"),
        "the toggle folds the tool call back to its row: {folded}"
    );
}

#[test]
fn an_active_tool_call_streams_into_its_live_tail_after_the_configured_latency() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = tool_call_output_session(
        workspace.path(),
        ActivityStatus::Active,
        &numbered_output(12),
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let session_id = snapshot.session.id;
    let revision = snapshot.revision;
    let elapsed_ms = Arc::new(AtomicU64::new(0));
    let observed_elapsed_ms = Arc::clone(&elapsed_ms);
    let origin = Instant::now();
    let mut application = Application::new(workspace.path(), Default::default())
        .with_presentation_clock(move || {
            origin + Duration::from_millis(observed_elapsed_ms.load(Ordering::Relaxed))
        });
    deliver_settings(
        &mut application,
        EffectiveSettings {
            transcript: TranscriptSettings {
                command_auto_expand: CommandAutoExpand::AfterMillis(500),
                groups: GroupPosture::Off,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["transcript.commandAutoExpand", "transcript.groups"],
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a running tool call");

    elapsed_ms.store(499, Ordering::Relaxed);
    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("advance the presentation tick before the threshold");
    let before = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        before.contains("⠋ github/search_issues query=fold"),
        "a running tool call starts in its one-line shape: {before}"
    );
    assert!(
        !before.contains("output line") && !before.contains("… +"),
        "the tool call stays folded before the configured latency: {before}"
    );

    elapsed_ms.store(500, Ordering::Relaxed);
    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("advance the presentation tick at the threshold");
    let promoted = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        promoted.contains("… +9 lines")
            && promoted.contains("output line 10")
            && promoted.contains("output line 12")
            && !promoted.contains("output line 9"),
        "the tool call grows into the three-row live tail at the threshold: {promoted}"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::ToolCallOutputAppended {
                    activity_id,
                    content: "\noutput line 13".to_owned(),
                }],
            },
        )))
        .expect("stream more of the tool's output");
    let streamed = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        streamed.contains("… +10 lines")
            && streamed.contains("output line 13")
            && !streamed.contains("output line 10"),
        "the live tail follows the output as it streams in: {streamed}"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 2),
                changes: vec![SessionChange::ToolCallStatusChanged {
                    activity_id,
                    status: ActivityStatus::Completed,
                    omitted_parts: 0,
                    pictures: Vec::new(),
                }],
            },
        )))
        .expect("settle the promoted tool call");
    let settled = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        settled.contains("✓ github/search_issues query=fold")
            && !settled.contains("output line")
            && !settled.contains("… +"),
        "an automatic promotion ends with the tool call and success folds at once: {settled}"
    );
}

#[test]
fn interrupting_a_turn_lands_the_watched_tool_call_in_its_peek() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = tool_call_output_session(
        workspace.path(),
        ActivityStatus::Active,
        &numbered_output(12),
    );
    let session_id = snapshot.session.id;
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a running tool call");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "⠋ github/search_issues") as u16,
    )
    .expect("open the running tool call by hand");
    assert!(
        rendered_application_rows_at(&application, 60, 24)
            .join("\n")
            .contains("output line 1 "),
        "manual disclosure reveals the tool call the reader is watching"
    );

    for _ in 0..2 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )))
            .expect("request and confirm the interrupt");
    }
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                // A Tool Call an interrupt cut off settles Interrupted.
                changes: vec![SessionChange::ToolCallStatusChanged {
                    activity_id,
                    status: ActivityStatus::Interrupted,
                    omitted_parts: 0,
                    pictures: Vec::new(),
                }],
            },
        )))
        .expect("settle the interrupted tool call");

    let interrupted = rendered_application_rows_at(&application, 60, 40).join("\n");
    assert!(
        interrupted.contains("… +6 lines") && interrupted.contains("output line 12"),
        "the tail the reader was watching stays visible as a Peek: {interrupted}"
    );
    assert!(
        !interrupted.contains("output line 6"),
        "the interrupt opens the Peek, not the whole stream: {interrupted}"
    );
}

/// A resume's row reads what the resume asked for, which a delegating Agent
/// may write as a whole paragraph; the row shows only the start of it.
#[test]
fn a_subagent_row_shows_at_most_a_hundred_cells_of_its_description() {
    let workspace = workspace_dir();
    let cases = [
        (
            "Good. One refinement on item 4, then you are done: XTVERSION should win. When the \
             terminal answered XTVERSION with any name, that name decides the iTerm2 question.",
            "✓ Subagent: Explore: Good. One refinement on item 4, then you are done: XTVERSION \
             should win. When the terminal answered… · 12s",
        ),
        // A description that fits the row's allowance is shown whole.
        (
            "Implement #431: probe terminal graphics protocols and declare the previews setting, \
             then report back",
            "✓ Subagent: Explore: Implement #431: probe terminal graphics protocols and declare \
             the previews setting, then report back · 12s",
        ),
    ];

    for (description, heading) in cases {
        let (snapshot, _) = subagent_activity_session(
            workspace.path(),
            ActivityStatus::Completed,
            description,
            Some(12_000),
        );
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach session with a subagent activity");

        // The row wraps at the Transcript's width, so it is read back as one
        // line: each drawn row trimmed, joined at the spaces the wrap broke on.
        let buffer = rendered_application_buffer(&application, 80, 22);
        let text = buffer_rows(&buffer)
            .iter()
            .map(|row| row.trim())
            .filter(|row| !row.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            text.contains(heading),
            "the subagent row reads {heading:?}:\n{text}"
        );
        assert!(
            !text.contains("iTerm2 question"),
            "and nothing past the allowance:\n{text}"
        );
    }
}

/// A description is drawn as the one line the row is, however the Agent that
/// wrote it broke it: a break in it is no way past the row's allowance.
#[test]
fn a_subagent_row_draws_a_description_that_breaks_lines_as_one_line() {
    let workspace = workspace_dir();
    let (snapshot, _) = subagent_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        "Address the review:\n\n  - grace\n  - deletions",
        Some(12_000),
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with a subagent activity");

    let rows = buffer_rows(&rendered_application_buffer(&application, 80, 22));
    let heading = "✓ Subagent: Explore: Address the review: - grace - deletions · 12s";
    assert!(
        rows.iter().any(|row| row.contains(heading)),
        "the row reads {heading:?} on one line:\n{}",
        rows.join("\n")
    );
}

/// A Session whose single Activity is a Watch Outcome, heading the Turn its
/// Watch woke the Agent into.
fn watch_outcome_session(
    workspace: &std::path::Path,
    status: WatchOutcomeStatus,
    description: &str,
    summary: Option<&str>,
) -> shaman::protocol::SessionSnapshot {
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Run the tests in the background",
        workspace,
    );
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    snapshot.activities[0] = Activity::WatchOutcome {
        id: snapshot.activities[0].id(),
        turn_id,
        status,
        description: description.to_owned(),
        summary: summary.map(ToOwned::to_owned),
    };
    snapshot
}

#[test]
fn watch_outcome_rows_wear_the_outcome_marker_for_each_status_beside_the_providers_summary() {
    let workspace = workspace_dir();
    let cases = [
        (
            WatchOutcomeStatus::Completed,
            "cargo test",
            Some(r#"Background command "cargo test" completed (exit code 0)"#),
            r#"    ✓ Background command "cargo test" completed (exit code 0)"#,
            PANDA.muted,
        ),
        (
            WatchOutcomeStatus::Failed,
            "cargo test",
            Some(r#"Background command "cargo test" failed with exit code 1"#),
            r#"    × Background command "cargo test" failed with exit code 1"#,
            PANDA.error,
        ),
        // Stopped wears the face a stopped Subagent does, so a stop reads as
        // a stop rather than as the Watch going wrong.
        (
            WatchOutcomeStatus::Stopped,
            "tail logs",
            Some(r#"Monitor "tail logs" stopped"#),
            r#"    × Monitor "tail logs" stopped"#,
            PANDA.warning,
        ),
        // A Provider that gave no summary still says which Watch it was and
        // how it ended.
        (
            WatchOutcomeStatus::Completed,
            "cargo test",
            None,
            r#"    ✓ "cargo test" completed"#,
            PANDA.muted,
        ),
    ];

    for (status, description, summary, row, color) in cases {
        let snapshot = watch_outcome_session(workspace.path(), status, description, summary);
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach session with a watch outcome");

        let buffer = rendered_application_buffer(&application, 80, 22);
        let rows = buffer_rows(&buffer);
        let text = rows.join("\n");
        let found = rows
            .iter()
            .find(|rendered| rendered.trim_end() == row)
            .unwrap_or_else(|| panic!("the watch outcome row reads {row:?}:\n{text}"));
        let marker = row.trim_start();
        assert_eq!(
            text_cell(&buffer, marker).fg,
            color,
            "the {status:?} marker is drawn in its outcome's style: {found}"
        );
    }
}

#[test]
fn multiline_watch_outcome_is_clamped_to_a_single_row() {
    let workspace = workspace_dir();
    let script = (0..30)
        .map(|index| format!("line_{index} = 'payload_{index}'"))
        .collect::<Vec<_>>()
        .join("\n");
    let summary =
        format!("Background command \"python3 - <<'EOF'\n{script}\nEOF\" completed (exit code 0)");
    let snapshot = watch_outcome_session(
        workspace.path(),
        WatchOutcomeStatus::Completed,
        "python3",
        Some(&summary),
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with a multiline watch outcome");

    let buffer = rendered_application_buffer(&application, 80, 22);
    let rows = buffer_rows(&buffer);
    let text = rows.join("\n");
    let matching = rows
        .iter()
        .filter(|row| row.contains("Background command") || row.contains("line_"))
        .collect::<Vec<_>>();
    assert_eq!(
        matching.len(),
        1,
        "a multiline watch outcome should occupy only one row:\n{text}"
    );
    assert!(
        matching[0].trim_end().ends_with('…'),
        "an overlong watch outcome row should end with an ellipsis: {:?}",
        matching[0]
    );
    assert!(
        !text.contains("line_29"),
        "lines past the single-row clamp should not spill onto subsequent rows:\n{text}"
    );
}

/// A Session whose single Activity is a Compaction in its working Turn.
fn compaction_session(
    workspace: &std::path::Path,
    compaction: impl FnOnce(ActivityId, TurnId) -> Activity,
) -> (shaman::protocol::SessionSnapshot, ActivityId) {
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Keep working on the parser",
        workspace,
    );
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    let activity_id = snapshot.activities[0].id();
    snapshot.activities[0] = compaction(activity_id, turn_id);
    (snapshot, activity_id)
}

#[test]
fn compaction_rows_wear_their_marker_and_say_how_the_context_changed() {
    let workspace = workspace_dir();
    let automatic = CompactionTrigger::Automatic;
    let cases = [
        (
            ActivityStatus::Active,
            automatic,
            None,
            None,
            None,
            "    ⠋ Compacting context",
            PANDA.primary,
        ),
        (
            ActivityStatus::Completed,
            automatic,
            Some(182_000),
            Some(31_000),
            None,
            "    ✓ Compacted context · 182K → 31K (automatic)",
            PANDA.muted,
        ),
        // A side nothing is known for is left out rather than guessed at.
        (
            ActivityStatus::Completed,
            automatic,
            Some(182_000),
            None,
            None,
            "    ✓ Compacted context · 182K → (automatic)",
            PANDA.muted,
        ),
        (
            ActivityStatus::Completed,
            automatic,
            None,
            Some(31_000),
            None,
            "    ✓ Compacted context · → 31K (automatic)",
            PANDA.muted,
        ),
        (
            ActivityStatus::Completed,
            automatic,
            None,
            None,
            None,
            "    ✓ Compacted context (automatic)",
            PANDA.muted,
        ),
        // A short history's summary can outgrow it, and reads as the Provider measured it.
        (
            ActivityStatus::Completed,
            automatic,
            Some(20_000),
            Some(24_000),
            None,
            "    ✓ Compacted context · 20K → 24K (automatic)",
            PANDA.muted,
        ),
        // Only the Provider's own choice says so: a Compaction the user asked
        // for is no surprise to them.
        (
            ActivityStatus::Completed,
            CompactionTrigger::Manual,
            Some(182_000),
            Some(31_000),
            None,
            "    ✓ Compacted context · 182K → 31K",
            PANDA.muted,
        ),
        // One Shaman began of its own accord says so, since nobody asked.
        (
            ActivityStatus::Completed,
            CompactionTrigger::Scheduled,
            Some(182_000),
            Some(31_000),
            None,
            "    ✓ Compacted context · 182K → 31K (scheduled)",
            PANDA.muted,
        ),
        // A failed one stands as any failed Compaction does.
        (
            ActivityStatus::Failed,
            CompactionTrigger::Scheduled,
            Some(182_000),
            None,
            Some("Conversation too long"),
            "    × Compaction failed: Conversation too long",
            PANDA.error,
        ),
        (
            ActivityStatus::Failed,
            automatic,
            Some(182_000),
            None,
            Some("Conversation too long"),
            "    × Compaction failed: Conversation too long",
            PANDA.error,
        ),
        (
            ActivityStatus::Failed,
            automatic,
            None,
            None,
            None,
            "    × Compaction failed",
            PANDA.error,
        ),
        // Cut off by an interrupt, it wears the face a stop does.
        (
            ActivityStatus::Interrupted,
            automatic,
            None,
            None,
            None,
            "    × Compaction stopped",
            PANDA.warning,
        ),
    ];

    for (status, trigger, before_tokens, after_tokens, error, row, color) in cases {
        let (snapshot, _) =
            compaction_session(workspace.path(), |id, turn_id| Activity::Compaction {
                id,
                turn_id,
                status,
                trigger,
                instructions: None,
                before_tokens,
                after_tokens,
                error: error.map(ToOwned::to_owned),
                summary: None,
                summary_truncated: false,
            });
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach a session with a compaction");

        let buffer = rendered_application_buffer(&application, 80, 22);
        let rows = buffer_rows(&buffer);
        let text = rows.join("\n");
        assert!(
            rows.iter().any(|rendered| rendered.trim_end() == row),
            "the {status:?} compaction row reads {row:?}:\n{text}"
        );
        assert_eq!(
            text_cell(&buffer, row.trim_start()).fg,
            color,
            "the {status:?} marker is drawn in its outcome's style"
        );
    }
}

#[test]
fn an_active_compaction_settles_in_place_when_its_outcome_arrives() {
    let workspace = workspace_dir();
    let (snapshot, activity_id) =
        compaction_session(workspace.path(), |id, turn_id| Activity::Compaction {
            id,
            turn_id,
            status: ActivityStatus::Active,
            trigger: CompactionTrigger::Automatic,
            instructions: None,
            before_tokens: None,
            after_tokens: None,
            error: None,
            summary: None,
            summary_truncated: false,
        });
    let session_id = snapshot.session.id;
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session that is compacting");
    let compacting = rendered_application_rows_at(&application, 80, 22);
    let row = rendered_row(&compacting, "Compacting context");

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::CompactionSettled {
                    activity_id,
                    status: ActivityStatus::Completed,
                    before_tokens: Some(182_000),
                    after_tokens: Some(31_000),
                    error: None,
                    summary: None,
                    summary_truncated: false,
                }],
            },
        )))
        .expect("settle the compaction");

    let settled = rendered_application_rows_at(&application, 80, 22);
    assert_eq!(
        settled[row].trim_end(),
        "    ✓ Compacted context · 182K → 31K (automatic)",
        "the row swaps its spinner for the outcome glyph where it stood"
    );
}

#[test]
fn a_compaction_row_reads_the_same_whichever_provider_compacted() {
    use shaman::protocol::{AgentId, AgentIdentity, AgentSelection, ModelId, ProviderId};

    let workspace = workspace_dir();
    // Codex's counts come from Context Fill readings and Claude's from the
    // CLI's boundary, but the Compaction each records is the same data.
    let rows = ["codex", "claude"].map(|provider| {
        let (mut snapshot, _) =
            compaction_session(workspace.path(), |id, turn_id| Activity::Compaction {
                id,
                turn_id,
                status: ActivityStatus::Completed,
                trigger: CompactionTrigger::Automatic,
                instructions: None,
                before_tokens: Some(182_000),
                after_tokens: Some(31_000),
                error: None,
                summary: None,
                summary_truncated: false,
            });
        let selection = AgentSelection {
            provider: ProviderId::new(provider),
            model: ModelId::new(format!("{provider}-model")),
            options: Vec::new(),
        };
        snapshot.session.agent_selection = Some(selection.clone());
        snapshot.turns[0].agent = Some(AgentIdentity {
            agent: AgentId::new(provider),
            selection,
        });
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .unwrap_or_else(|error| panic!("attach a {provider} session that compacted: {error}"));
        let rows = rendered_application_rows_at(&application, 80, 22);
        rows[rendered_row(&rows, "Compacted context")].clone()
    });

    assert_eq!(
        rows[0].trim_end(),
        "    ✓ Compacted context · 182K → 31K (automatic)"
    );
    assert_eq!(
        rows[0], rows[1],
        "a Codex compaction's row is a Claude one's with the same data"
    );
}

#[test]
fn a_completed_compaction_row_gains_its_after_reading_in_place() {
    let workspace = workspace_dir();
    let (snapshot, activity_id) =
        compaction_session(workspace.path(), |id, turn_id| Activity::Compaction {
            id,
            turn_id,
            status: ActivityStatus::Completed,
            trigger: CompactionTrigger::Automatic,
            instructions: None,
            before_tokens: Some(182_000),
            after_tokens: None,
            error: None,
            summary: None,
            summary_truncated: false,
        });
    let session_id = snapshot.session.id;
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session that has compacted");
    let unmeasured = rendered_application_rows_at(&application, 80, 22);
    let row = rendered_row(&unmeasured, "Compacted context · 182K → (automatic)");

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::CompactionAfterMeasured {
                    activity_id,
                    after_tokens: 35_000,
                }],
            },
        )))
        .expect("measure the compaction after it");

    let measured = rendered_application_rows_at(&application, 80, 22);
    assert_eq!(
        measured[row].trim_end(),
        "    ✓ Compacted context · 182K → 35K (automatic)",
        "the row reads the context fill after it where it stood"
    );
}

/// A Session whose single Activity is an automatic Compaction from 182K to
/// 31K that left `summary`, cut by Shaman's cap where `summary_truncated` says.
fn summarised_compaction_session(
    workspace: &std::path::Path,
    summary: &str,
    summary_truncated: bool,
) -> shaman::protocol::SessionSnapshot {
    compaction_session(workspace, |id, turn_id| Activity::Compaction {
        id,
        turn_id,
        status: ActivityStatus::Completed,
        trigger: CompactionTrigger::Automatic,
        instructions: None,
        before_tokens: Some(182_000),
        after_tokens: Some(31_000),
        error: None,
        summary: Some(summary.to_owned()),
        summary_truncated,
    })
    .0
}

#[test]
fn a_compactions_summary_stands_behind_a_fold_that_starts_folded_and_opens_on_click() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(
            summarised_compaction_session(
                workspace.path(),
                "The parser work is half done.\n\nThe lexer is next.",
                false,
            ),
        ))
        .expect("attach a session with a summarised compaction");

    let folded_rows = rendered_application_rows_at(&application, 80, 22);
    let folded = folded_rows.join("\n");
    let row = rendered_row(&folded_rows, "Compacted context");
    assert_eq!(
        folded_rows[row].trim_end(),
        "    ✓ Compacted context · 182K → 31K (automatic) · +3 lines",
        "a folded compaction is its one row, with the fold marker saying how much the summary \
         behind it runs to"
    );
    assert!(
        !folded.contains("The parser work"),
        "the fold starts folded, hiding the summary: {folded}"
    );

    left_click_at(&mut application, row as u16).expect("open the compaction's fold");
    let expanded_rows = rendered_application_rows_at(&application, 80, 22);
    let expanded = expanded_rows.join("\n");
    assert_eq!(
        expanded_rows[row].trim_end(),
        "    ✓ Compacted context · 182K → 31K (automatic)",
        "the opened row keeps its place and drops the count of what it no longer hides"
    );
    let summary = [
        rendered_row(&expanded_rows, "The parser work is half done."),
        rendered_row(&expanded_rows, "The lexer is next."),
    ];
    assert!(
        row < summary[0] && summary[0] < summary[1],
        "the summary opens beneath the row: {expanded}"
    );
    assert!(
        !expanded.contains("[Summary truncated]"),
        "a summary the cap left whole ends with no truncation marker: {expanded}"
    );

    left_click_at(&mut application, row as u16).expect("fold the compaction back");
    assert_eq!(
        rendered_application_rows_at(&application, 80, 22),
        folded_rows,
        "the row folds back to what it was"
    );
}

#[test]
fn the_fold_posture_command_opens_and_folds_a_compactions_summary_with_every_other_fold() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(
            summarised_compaction_session(workspace.path(), "The parser work is half done.", false),
        ))
        .expect("attach a session with a summarised compaction");
    let toggle_posture = |application: &mut Application| {
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::TranscriptFoldsToggle,
            )))
            .expect("flip the fold posture");
        rendered_application_rows_at(application, 80, 22).join("\n")
    };

    let opened = toggle_posture(&mut application);
    assert!(
        opened.contains("The parser work is half done."),
        "opening every fold opens the compaction's: {opened}"
    );
    let folded = toggle_posture(&mut application);
    assert!(
        !folded.contains("The parser work is half done.") && folded.contains("· +1 lines"),
        "folding every fold folds it back: {folded}"
    );
}

#[test]
fn a_summary_the_cap_cut_short_ends_in_its_truncation_marker_once_opened() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(
            summarised_compaction_session(workspace.path(), "The parser work is half", true),
        ))
        .expect("attach a session with a capped summary");

    let folded_rows = rendered_application_rows_at(&application, 80, 22);
    let row = rendered_row(&folded_rows, "Compacted context");
    assert_eq!(
        folded_rows[row].trim_end(),
        "    ✓ Compacted context · 182K → 31K (automatic) · +2 lines",
        "the fold marker counts the truncation marker among what the fold hides"
    );

    left_click_at(&mut application, row as u16).expect("open the compaction's fold");
    let expanded_rows = rendered_application_rows_at(&application, 80, 22);
    assert_eq!(
        rendered_row(&expanded_rows, "[Summary truncated]"),
        rendered_row(&expanded_rows, "The parser work is half") + 1,
        "the truncation marker stands where the cap cut the summary: {}",
        expanded_rows.join("\n")
    );
}

#[test]
fn a_compaction_that_left_no_summary_has_no_fold() {
    let workspace = workspace_dir();
    for (status, summary, row) in [
        (
            ActivityStatus::Completed,
            None,
            "    ✓ Compacted context · 182K → 31K (automatic)",
        ),
        // Nothing to read is nothing to fold.
        (
            ActivityStatus::Completed,
            Some(" \n "),
            "    ✓ Compacted context · 182K → 31K (automatic)",
        ),
        (ActivityStatus::Active, None, "    ⠋ Compacting context"),
        (
            ActivityStatus::Failed,
            None,
            "    × Compaction failed: Conversation too long",
        ),
    ] {
        let (snapshot, _) =
            compaction_session(workspace.path(), |id, turn_id| Activity::Compaction {
                id,
                turn_id,
                status,
                trigger: CompactionTrigger::Automatic,
                instructions: None,
                before_tokens: Some(182_000),
                after_tokens: (status == ActivityStatus::Completed).then_some(31_000),
                error: (status == ActivityStatus::Failed)
                    .then(|| "Conversation too long".to_owned()),
                summary: summary.map(ToOwned::to_owned),
                summary_truncated: false,
            });
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach a session with an unsummarised compaction");

        let before = rendered_application_rows_at(&application, 80, 22);
        let at = rendered_row(&before, row.trim_start());
        assert_eq!(
            before[at].trim_end(),
            row,
            "the {status:?} row carries no fold marker"
        );
        left_click_at(&mut application, at as u16).expect("click the row");
        assert_eq!(
            rendered_application_rows_at(&application, 80, 22),
            before,
            "the {status:?} row has nothing to open"
        );
    }
}

/// A Session whose last Turn a Compaction request began and Settled as its
/// one manual Compaction did: `status`, asked to keep what `instructions`
/// say, and leaving `summary`.
fn requested_compaction_session(
    workspace: &std::path::Path,
    status: ActivityStatus,
    instructions: Option<&str>,
    summary: Option<&str>,
) -> shaman::protocol::SessionSnapshot {
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Map the parser",
        workspace,
    );
    let turn = Turn {
        status: match status {
            ActivityStatus::Completed => TurnStatus::Completed,
            ActivityStatus::Interrupted => TurnStatus::Interrupted,
            _ => TurnStatus::Failed,
        },
        started_at: Some(SessionTimestamp(1_755_000_000_000)),
        settled_at: Some(SessionTimestamp(1_755_000_012_000)),
        ..Turn::requested_compaction(None, shaman::protocol::CompactionRequest::Manual)
    };
    let compaction = ActivityId::new();
    let completed = status == ActivityStatus::Completed;
    snapshot.activities.push(Activity::Compaction {
        id: compaction,
        turn_id: turn.id,
        status,
        trigger: CompactionTrigger::Manual,
        instructions: instructions.map(ToOwned::to_owned),
        before_tokens: completed.then_some(182_000),
        after_tokens: completed.then_some(31_000),
        error: (status == ActivityStatus::Failed).then(|| "Conversation too long".to_owned()),
        summary: summary.map(ToOwned::to_owned),
        summary_truncated: false,
    });
    snapshot.turns.push(turn);
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: compaction,
    });
    snapshot
}

#[test]
fn a_compactions_instructions_stand_behind_its_fold_above_its_summary() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(
            requested_compaction_session(
                workspace.path(),
                ActivityStatus::Completed,
                Some("Keep the parser notes\nand the lexer plan"),
                Some("The parser work is half done."),
            ),
        ))
        .expect("attach a session with a compaction asked to keep something");

    let folded_rows = rendered_application_rows_at(&application, 80, 24);
    let folded = folded_rows.join("\n");
    let row = rendered_row(&folded_rows, "Compacted context");
    assert_eq!(
        folded_rows[row].trim_end(),
        "    ✓ Compacted context · 182K → 31K · +4 lines",
        "folded, the row counts the instructions' two lines, the line setting them apart, and \
         the summary's one among what it hides"
    );
    assert!(
        !folded.contains("Keep the parser notes") && !folded.contains("The parser work"),
        "the fold starts folded, hiding the instructions with the summary: {folded}"
    );

    left_click_at(&mut application, row as u16).expect("open the compaction's fold");
    let expanded_rows = rendered_application_rows_at(&application, 80, 24);
    let expanded = expanded_rows.join("\n");
    let opened = expanded_rows[row + 1..]
        .iter()
        .take(4)
        .map(|rendered| rendered.trim_end())
        .collect::<Vec<_>>();
    assert_eq!(
        opened,
        [
            "      Instructions: Keep the parser notes",
            "                    and the lexer plan",
            "",
            "      The parser work is half done.",
        ],
        "the instructions open beneath the row, labelled as what was asked and above the \
         summary the provider left: {expanded}"
    );
}

#[test]
fn a_compaction_with_instructions_but_no_summary_still_has_a_fold() {
    let workspace = workspace_dir();
    // Whatever became of it, what the user asked stays readable.
    for (status, row) in [
        (
            ActivityStatus::Completed,
            "    ✓ Compacted context · 182K → 31K · +1 lines",
        ),
        (
            ActivityStatus::Failed,
            "    × Compaction failed: Conversation too long · +1 lines",
        ),
        (
            ActivityStatus::Interrupted,
            "    × Compaction stopped · +1 lines",
        ),
    ] {
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(
                requested_compaction_session(
                    workspace.path(),
                    status,
                    Some("Keep the parser notes"),
                    None,
                ),
            ))
            .expect("attach a session with an unsummarised compaction asked to keep something");

        let folded_rows = rendered_application_rows_at(&application, 80, 24);
        let at = rendered_row(&folded_rows, row.trim_start());
        assert_eq!(
            folded_rows[at].trim_end(),
            row,
            "the {status:?} row folds its instructions"
        );
        left_click_at(&mut application, at as u16).expect("open the compaction's fold");
        let expanded_rows = rendered_application_rows_at(&application, 80, 24);
        assert_eq!(
            expanded_rows[at + 1].trim_end(),
            "      Instructions: Keep the parser notes",
            "the {status:?} row opens onto its instructions alone: {}",
            expanded_rows.join("\n")
        );
    }
}

#[test]
fn a_working_subagent_row_settles_in_place_when_its_outcome_arrives() {
    let workspace = workspace_dir();
    let (snapshot, activity_id) = subagent_activity_session(
        workspace.path(),
        ActivityStatus::Active,
        "Map the provider seams",
        None,
    );
    let session_id = snapshot.session.id;
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a working subagent");

    let working = rendered_application_rows_at(&application, 80, 22).join("\n");
    assert!(
        working.contains("⠋ Subagent: Explore: Map the provider seams"),
        "a working subagent wears the marker's spinner: {working}"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::SubagentStatusChanged {
                    activity_id,
                    status: ActivityStatus::Completed,
                    duration_ms: Some(72_000),
                }],
            },
        )))
        .expect("settle the subagent");

    let settled_rows = rendered_application_rows_at(&application, 80, 22);
    assert_eq!(
        settled_rows[rendered_row(&settled_rows, "Explore: Map the provider seams")].trim_end(),
        "    ✓ Subagent: Explore: Map the provider seams · 1m 12s",
        "the settled row swaps its spinner for the outcome glyph and states its duration"
    );
}

/// A resumed Subagent has a row for each stretch of its work, all leading into
/// its one Session: each row reads and settles as its own stretch did.
#[test]
fn each_row_of_a_resumed_subagent_reads_and_settles_as_its_own_stretch() {
    let workspace = workspace_dir();
    let (mut snapshot, _) = subagent_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        "Say hello",
        Some(8_000),
    );
    let Activity::Subagent {
        turn_id,
        session_id: child,
        ..
    } = snapshot.activities[0].clone()
    else {
        unreachable!()
    };
    let resume_id = ActivityId::new();
    snapshot.activities.push(Activity::Subagent {
        id: resume_id,
        turn_id,
        status: ActivityStatus::Active,
        name: "Explore".to_owned(),
        description: "Say goodbye".to_owned(),
        model: None,
        session_id: child,
        brokered: false,
        duration_ms: None,
        delegated_at: None,
        origin: None,
        origin_fingerprint: None,
        workspace_path: None,
    });
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: resume_id,
    });
    let session_id = snapshot.session.id;
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a resumed subagent");

    let rows = rendered_application_rows_at(&application, 80, 22);
    assert_eq!(
        rows[rendered_row(&rows, "Explore: Say hello")].trim_end(),
        "    ✓ Subagent: Explore: Say hello · 8s"
    );
    assert_eq!(
        rows[rendered_row(&rows, "Explore: Say goodbye")].trim_end(),
        "    ⠋ Subagent: Explore: Say goodbye"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::SubagentStatusChanged {
                    activity_id: resume_id,
                    status: ActivityStatus::Completed,
                    duration_ms: Some(3_000),
                }],
            },
        )))
        .expect("settle the resumed stretch");

    let rows = rendered_application_rows_at(&application, 80, 22);
    assert_eq!(
        rows[rendered_row(&rows, "Explore: Say hello")].trim_end(),
        "    ✓ Subagent: Explore: Say hello · 8s",
        "the spawn's row stays as it settled"
    );
    assert_eq!(
        rows[rendered_row(&rows, "Explore: Say goodbye")].trim_end(),
        "    ✓ Subagent: Explore: Say goodbye · 3s",
        "the resume's row states its own stretch's duration"
    );
}

#[test]
fn a_subagent_asked_without_a_description_heads_with_its_prefixed_name() {
    let workspace = workspace_dir();
    let (snapshot, _) =
        subagent_activity_session(workspace.path(), ActivityStatus::Active, "", None);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with an undescribed subagent");

    let rows = rendered_application_rows_at(&application, 80, 22);
    assert_eq!(
        rows[rendered_row(&rows, "⠋ Subagent: Explore")].trim_end(),
        "    ⠋ Subagent: Explore",
        "no separator trails a name with nothing to separate it from"
    );
}

#[test]
fn an_active_command_starts_folded_and_settles_in_place() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = command_activity_session(
        workspace.path(),
        ActivityStatus::Active,
        &numbered_output(12),
        false,
    );
    let session_id = snapshot.session.id;
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a streaming command");

    let streaming = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        streaming.contains("⠋ cargo test"),
        "a streaming command starts in its one-line shape: {streaming}"
    );
    assert!(
        !streaming.contains("output line") && !streaming.contains("… +"),
        "the default keeps a streaming command's output folded: {streaming}"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::CommandStatusChanged {
                    activity_id,
                    status: ActivityStatus::Completed,
                    exit_status: Some(0),
                }],
            },
        )))
        .expect("settle the command");

    let settled = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        settled.contains("✓ cargo test"),
        "the settled command keeps its row: {settled}"
    );
    assert!(
        !settled.contains("output line") && !settled.contains("… +"),
        "a successful command settles into its single folded row: {settled}"
    );
}

#[test]
fn an_active_command_starts_folded_then_auto_promotes_under_the_expanded_opening_posture() {
    let workspace = workspace_dir();
    let (mut snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Active,
        &numbered_output(12),
        false,
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;

    let mut application = session_opened_under(
        workspace.path(),
        EffectiveSettings {
            transcript: TranscriptSettings {
                default_fold_posture: FoldPosture::Expanded,
                command_auto_expand: CommandAutoExpand::AfterMillis(0),
                groups: GroupPosture::Off,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &[
            "transcript.defaultFoldPosture",
            "transcript.commandAutoExpand",
        ],
        snapshot,
    );
    let rendered = rendered_application_rows_at(&application, 60, 24).join("\n");

    assert!(rendered.contains("⠋ cargo test"), "{rendered}");
    assert!(
        !rendered.contains("output line") && !rendered.contains("… +"),
        "every Active command begins folded, independently of the settled-entry posture: {rendered}"
    );

    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("cross the zero-millisecond auto-expansion threshold");
    let promoted = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        promoted.contains("… +9 lines") && promoted.contains("output line 12"),
        "the numeric auto-expansion setting still promotes under the expanded posture: {promoted}"
    );
}

#[test]
fn an_active_command_is_promoted_to_its_live_tail_after_the_configured_latency() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = command_activity_session(
        workspace.path(),
        ActivityStatus::Active,
        &numbered_output(12),
        false,
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let session_id = snapshot.session.id;
    let revision = snapshot.revision;
    let elapsed_ms = Arc::new(AtomicU64::new(0));
    let observed_elapsed_ms = Arc::clone(&elapsed_ms);
    let origin = Instant::now();
    let mut application = Application::new(workspace.path(), Default::default())
        .with_presentation_clock(move || {
            origin + Duration::from_millis(observed_elapsed_ms.load(Ordering::Relaxed))
        });
    deliver_settings(
        &mut application,
        EffectiveSettings {
            transcript: TranscriptSettings {
                command_auto_expand: CommandAutoExpand::AfterMillis(500),
                groups: GroupPosture::Off,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["transcript.commandAutoExpand", "transcript.groups"],
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a streaming command");

    elapsed_ms.store(499, Ordering::Relaxed);
    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("advance the presentation tick before the threshold");
    let before = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        !before.contains("output line") && !before.contains("… +"),
        "the command stays folded before the configured latency: {before}"
    );

    elapsed_ms.store(500, Ordering::Relaxed);
    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("advance the presentation tick at the threshold");
    let promoted = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        promoted.contains("… +9 lines")
            && promoted.contains("output line 10")
            && promoted.contains("output line 12"),
        "the command grows into the three-row live-tail view at the threshold: {promoted}"
    );
    assert!(
        !promoted.contains("output line 9"),
        "promotion reveals the tail rather than the whole stream: {promoted}"
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::CommandStatusChanged {
                    activity_id,
                    status: ActivityStatus::Completed,
                    exit_status: Some(0),
                }],
            },
        )))
        .expect("settle the promoted command");
    let settled = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        settled.contains("✓ cargo test")
            && !settled.contains("output line")
            && !settled.contains("… +"),
        "an automatic promotion ends with the command and success folds at once: {settled}"
    );
}

#[test]
fn a_saturated_live_command_tail_keeps_its_height_as_the_latest_line_wraps() {
    let workspace = workspace_dir();
    let output = format!("{}\n{}", "Z".repeat(80), "Z".repeat(80));
    let (mut snapshot, activity_id) =
        command_activity_session(workspace.path(), ActivityStatus::Active, &output, false);
    let session_id = snapshot.session.id;
    let revision = snapshot.revision;
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let mut application = connected_application(workspace.path());
    deliver_settings(
        &mut application,
        EffectiveSettings {
            transcript: TranscriptSettings {
                command_auto_expand: CommandAutoExpand::AfterMillis(0),
                groups: GroupPosture::Off,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["transcript.commandAutoExpand", "transcript.groups"],
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with wrapping streaming output");
    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("promote the command into its live tail");

    let live_tail_height = |application: &Application| {
        rendered_application_rows_at(application, 60, 24)
            .iter()
            // The Session header spells the Workspace path, and a temp
            // directory's random name spells a Z often enough to be counted as
            // a row of output unless the header is left out of the count.
            .skip(1)
            .filter(|row| row.contains('Z') || row.contains("… +"))
            .count()
    };
    let before = live_tail_height(&application);

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::CommandOutputAppended {
                    activity_id,
                    content: "\nZ".to_owned(),
                }],
            },
        )))
        .expect("append one short source line");
    let with_short_line = live_tail_height(&application);

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 2),
                changes: vec![SessionChange::CommandOutputAppended {
                    activity_id,
                    content: "Z".repeat(79),
                }],
            },
        )))
        .expect("wrap the newest source line");
    let after_wrap = live_tail_height(&application);

    assert_eq!(
        [before, with_short_line, after_wrap],
        [4; 3],
        "the marker plus a saturated three-row live tail keeps one height"
    );
}

#[test]
fn interrupting_a_turn_lands_the_watched_command_in_its_peek() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) = command_activity_session(
        workspace.path(),
        ActivityStatus::Active,
        &numbered_output(12),
        false,
    );
    let session_id = snapshot.session.id;
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a streaming command");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "⠋ cargo test") as u16,
    )
    .expect("open the running command by hand");
    assert!(
        rendered_application_rows_at(&application, 60, 24)
            .join("\n")
            .contains("output line 1"),
        "manual disclosure reveals the command the reader is watching"
    );

    for _ in 0..2 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )))
            .expect("request and confirm the interrupt");
    }
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::CommandStatusChanged {
                    activity_id,
                    status: ActivityStatus::Completed,
                    exit_status: Some(0),
                }],
            },
        )))
        .expect("settle the interrupted command");

    let interrupted = rendered_application_rows_at(&application, 60, 40).join("\n");
    assert!(
        interrupted.contains("… +6 lines") && interrupted.contains("output line 12"),
        "the tail the reader was watching stays visible as a Peek instead of folding away: {interrupted}"
    );
    assert!(
        !interrupted.contains("output line 6"),
        "the interrupt opens the Peek, not the whole stream: {interrupted}"
    );
}

#[test]
fn expanding_a_capped_command_reveals_everything_stored_before_the_truncation_marker() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        true,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with capped command output");

    let folded_rows = rendered_application_rows_at(&application, 60, 30);
    let folded = folded_rows.join("\n");
    assert!(
        !folded.contains("[output truncated]"),
        "the single folded row keeps even the truncation marker back: {folded}"
    );

    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ cargo test") as u16,
    )
    .expect("open the capped entry's Peek");
    let peek_rows = rendered_application_rows_at(&application, 60, 30);
    let peek = peek_rows.join("\n");
    assert!(
        peek.contains("… +6 lines") && peek.contains("[output truncated]"),
        "one entry carries both a fold and a truncation: {peek}"
    );

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "… +6 lines") as u16,
    )
    .expect("open the capped entry the rest of the way");

    let expanded_rows = rendered_application_rows_at(&application, 60, 30);
    let expanded = expanded_rows.join("\n");
    for line in 1..=12 {
        assert!(
            expanded.contains(&format!("output line {line}")),
            "expanding a fold reveals everything stored: {expanded}"
        );
    }
    assert!(
        !expanded.contains("… +"),
        "the fold marker is gone: {expanded}"
    );
    assert!(
        rendered_row(&expanded_rows, "[output truncated]")
            > rendered_row(&expanded_rows, "output line 12"),
        "the expanded entry still ends at the truncation marker: {expanded}"
    );
}

#[test]
fn fold_state_stays_local_to_the_client_that_flipped_it() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut reader = connected_application(workspace.path());
    let mut observer = connected_application(workspace.path());
    for application in [&mut reader, &mut observer] {
        ungroup(application);
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
            .expect("attach both clients to the same session");
    }
    let folded_rows = rendered_application_rows_at(&reader, 60, 24);

    left_click_at(
        &mut reader,
        rendered_row(&folded_rows, "✓ cargo test") as u16,
    )
    .expect("one client opens the entry's Peek");

    assert!(
        rendered_application_rows_at(&reader, 60, 24)
            .join("\n")
            .contains("… +6 lines"),
        "the client that clicked sees the Peek"
    );
    let observed = rendered_application_rows_at(&observer, 60, 24).join("\n");
    assert!(
        !observed.contains("output line") && !observed.contains("… +"),
        "a fold is client-local view state and never reaches another client: {observed}"
    );
}

#[test]
fn clicking_an_entry_that_hides_nothing_records_no_fold_for_its_later_output() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) =
        command_activity_session(workspace.path(), ActivityStatus::Active, "", false);
    let session_id = snapshot.session.id;
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose command has hidden nothing yet");
    let rows = rendered_application_rows_at(&application, 60, 24);
    assert!(
        !rows.join("\n").contains("output line") && !rows.join("\n").contains("… +"),
        "the fixture starts with no content to hide"
    );

    left_click_at(&mut application, rendered_row(&rows, "⠋ cargo test") as u16)
        .expect("click an entry that hides nothing");

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::CommandOutputAppended {
                    activity_id,
                    content: numbered_output(12),
                }],
            },
        )))
        .expect("stream more output than the fold budget");

    let grown = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        !grown.contains("output line") && !grown.contains("… +"),
        "a click on an entry with nothing to hide leaves the default fold in charge: {grown}"
    );
}

#[test]
fn clicking_an_empty_active_row_under_the_expanded_posture_does_not_block_auto_promotion() {
    let workspace = workspace_dir();
    let (mut snapshot, activity_id) =
        command_activity_session(workspace.path(), ActivityStatus::Active, "", false);
    let session_id = snapshot.session.id;
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let revision = snapshot.revision;
    let mut application = session_opened_under(
        workspace.path(),
        EffectiveSettings {
            transcript: TranscriptSettings {
                default_fold_posture: FoldPosture::Expanded,
                command_auto_expand: CommandAutoExpand::AfterMillis(0),
                groups: GroupPosture::Off,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &[
            "transcript.defaultFoldPosture",
            "transcript.commandAutoExpand",
        ],
        snapshot,
    );
    let empty = rendered_application_rows_at(&application, 60, 24);

    left_click_at(
        &mut application,
        rendered_row(&empty, "⠋ cargo test") as u16,
    )
    .expect("click the empty Active row");
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::CommandOutputAppended {
                    activity_id,
                    content: numbered_output(12),
                }],
            },
        )))
        .expect("stream output after the empty-row click");
    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("cross the zero-millisecond auto-expansion threshold");

    let promoted = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        promoted.contains("… +9 lines") && promoted.contains("output line 12"),
        "an empty-row click records no manual fold and leaves automatic promotion free: {promoted}"
    );
}

#[test]
fn clicks_do_not_reach_the_transcript_while_a_picker_covers_it() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a folded command activity");
    let folded_rows = rendered_application_rows_at(&application, 60, 24);
    let command_row = rendered_row(&folded_rows, "✓ cargo test") as u16;

    for key in [
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
    ] {
        application
            .handle_terminal_event(InputEvent::Key(key))
            .expect("open the session picker over the transcript");
    }
    left_click_at(&mut application, command_row)
        .expect("click while the picker covers the transcript");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )))
        .expect("close the session picker");

    let after = rendered_application_rows_at(&application, 60, 24).join("\n");
    assert!(
        !after.contains("output line"),
        "the entry beneath the picker keeps its fold: {after}"
    );
}

/// One transcript entry in a Group scenario, so a test states the shape of the
/// run it drives instead of assembling Activities by hand. Commands are
/// numbered `command 1`, `command 2`, … in transcript order so member rows are
/// assertable by name.
#[derive(Clone, Copy)]
enum RunEntry {
    Command(ActivityStatus, Option<i32>),
    /// A Tool Call, numbered like a command so a test can name each one: the
    /// `n`th reads `tool_n query=n` and returned `result of tool n`.
    ToolCall(ActivityStatus),
    AgentMessage(&'static str),
    UserMessage(&'static str),
    Reasoning(ReasoningBlock),
    FileChange,
    Status(&'static str),
    Error(&'static str),
    /// A completed Watch's outcome, in the words of its summary.
    WatchOutcome(&'static str),
    /// An automatic Compaction that took the context from 182K to 31K.
    Compaction,
}

/// One Reasoning block a run fixture holds. Every property is spelled out
/// because a Reasoning Group reads every one of them off its members: the
/// heading its row leads with, the prose its expansion opens onto, whether the
/// cap cut that prose short, how the block settled, and how long it took.
#[derive(Clone, Copy)]
struct ReasoningBlock {
    status: ActivityStatus,
    title: Option<&'static str>,
    content: &'static str,
    content_truncated: bool,
    duration_ms: Option<u64>,
}

impl ReasoningBlock {
    /// A block that settled with a heading, prose, and a duration — the shape
    /// a described section of thinking arrives in.
    const fn thought(title: &'static str, content: &'static str, duration_ms: u64) -> Self {
        Self {
            status: ActivityStatus::Completed,
            title: Some(title),
            content,
            content_truncated: false,
            duration_ms: Some(duration_ms),
        }
    }

    /// A block that settled with prose the Provider never headed.
    const fn untitled(content: &'static str, duration_ms: u64) -> Self {
        Self {
            status: ActivityStatus::Completed,
            title: None,
            content,
            content_truncated: false,
            duration_ms: Some(duration_ms),
        }
    }

    /// A block stored before Shaman recorded Reasoning durations, so it has a
    /// heading and prose but nothing to contribute to a summed duration.
    const fn untimed(title: &'static str, content: &'static str) -> Self {
        Self {
            status: ActivityStatus::Completed,
            title: Some(title),
            content,
            content_truncated: false,
            duration_ms: None,
        }
    }

    /// A block still streaming its prose under a heading the Provider led the
    /// section with.
    const fn streaming(title: &'static str, content: &'static str) -> Self {
        Self {
            status: ActivityStatus::Active,
            title: Some(title),
            content,
            content_truncated: false,
            duration_ms: None,
        }
    }

    /// A block still streaming a section the Provider has not headed, which is
    /// what a live row has to hold a title across.
    const fn streaming_untitled(content: &'static str) -> Self {
        Self {
            status: ActivityStatus::Active,
            title: None,
            content,
            content_truncated: false,
            duration_ms: None,
        }
    }

    /// A block a Turn cut short partway through its prose.
    const fn interrupted(content: &'static str) -> Self {
        Self {
            status: ActivityStatus::Interrupted,
            title: None,
            content,
            content_truncated: false,
            duration_ms: None,
        }
    }

    /// The same block, with the cap having cut its stored prose short.
    const fn capped(self) -> Self {
        Self {
            content_truncated: true,
            ..self
        }
    }

    /// A block the Provider settled without ever describing: no title, no
    /// content, and only the duration it spent arriving at nothing a reader
    /// could see.
    const EMPTY: Self = Self {
        status: ActivityStatus::Completed,
        title: None,
        content: "",
        content_truncated: false,
        duration_ms: Some(276),
    };
}

/// A Session whose transcript is exactly `entries` under one Turn.
fn command_run_snapshot(
    session_id: SessionId,
    workspace: &std::path::Path,
    entries: &[RunEntry],
) -> shaman::protocol::SessionSnapshot {
    let mut snapshot =
        failed_session_snapshot(session_id, PromptId::new(), "Run the workflow", workspace);
    let turn_id = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, turn_id);
    snapshot.messages.clear();
    snapshot.activities.clear();
    snapshot.transcript.clear();
    let mut command_number = 0;
    let mut tool_number = 0;
    for entry in entries {
        let activity = match entry {
            RunEntry::AgentMessage(content) | RunEntry::UserMessage(content) => {
                let message = Message {
                    id: MessageId::new(),
                    turn_id,
                    role: match entry {
                        RunEntry::UserMessage(_) => MessageRole::User,
                        _ => MessageRole::Agent,
                    },
                    status: MessageStatus::Completed,
                    content: (*content).to_owned(),
                    pictures: Vec::new(),
                    truncated: false,
                    model: None,
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                    author: None,
                };
                snapshot.transcript.push(TranscriptItem::Message {
                    message_id: message.id,
                });
                snapshot.messages.push(message);
                continue;
            }
            RunEntry::Command(status, exit_status) => {
                command_number += 1;
                Activity::Command {
                    read: None,
                    id: ActivityId::new(),
                    turn_id,
                    status: *status,
                    command: format!("command {command_number}"),
                    cwd: None,
                    output: format!("output of command {command_number}"),
                    output_truncated: false,
                    exit_status: *exit_status,
                }
            }
            RunEntry::ToolCall(status) => {
                tool_number += 1;
                Activity::ToolCall {
                    read: None,
                    id: ActivityId::new(),
                    turn_id,
                    status: *status,
                    name: format!("tool_{tool_number}"),
                    server: None,
                    input: format!("query={tool_number}"),
                    input_truncated: false,
                    output: format!("result of tool {tool_number}"),
                    output_truncated: false,
                    omitted_parts: 0,
                    pictures: Vec::new(),
                }
            }
            RunEntry::Reasoning(block) => Activity::Reasoning {
                id: ActivityId::new(),
                turn_id,
                status: block.status,
                title: block.title.map(ToOwned::to_owned),
                content: block.content.to_owned(),
                content_truncated: block.content_truncated,
                duration_ms: block.duration_ms,
            },
            RunEntry::FileChange => Activity::FileChange {
                id: ActivityId::new(),
                turn_id,
                status: ActivityStatus::Completed,
                changes: vec![FileChange::Add {
                    path: "src/new.rs".into(),
                }],
                diff_summary: None,
            },
            RunEntry::Status(text) => Activity::Status {
                id: ActivityId::new(),
                turn_id,
                text: (*text).to_owned(),
            },
            RunEntry::Error(text) => Activity::Error {
                id: ActivityId::new(),
                turn_id,
                text: (*text).to_owned(),
            },
            RunEntry::WatchOutcome(summary) => Activity::WatchOutcome {
                id: ActivityId::new(),
                turn_id,
                status: WatchOutcomeStatus::Completed,
                description: "cargo test".to_owned(),
                summary: Some((*summary).to_owned()),
            },
            RunEntry::Compaction => Activity::Compaction {
                id: ActivityId::new(),
                turn_id,
                status: ActivityStatus::Completed,
                trigger: CompactionTrigger::Automatic,
                instructions: None,
                before_tokens: Some(182_000),
                after_tokens: Some(31_000),
                error: None,
                summary: None,
                summary_truncated: false,
            },
        };
        snapshot.transcript.push(TranscriptItem::Activity {
            activity_id: activity.id(),
        });
        snapshot.activities.push(activity);
    }
    snapshot
}

const SUCCESSFUL_COMMAND: RunEntry = RunEntry::Command(ActivityStatus::Completed, Some(0));

/// The shape a live run has mid-Turn: two settled successful commands then one
/// Active command, inside a Session and Turn still marked Active.
fn live_command_run_snapshot(
    session_id: SessionId,
    workspace: &std::path::Path,
) -> shaman::protocol::SessionSnapshot {
    let mut snapshot = command_run_snapshot(
        session_id,
        workspace,
        &[
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            RunEntry::Command(ActivityStatus::Active, None),
        ],
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    snapshot
}

/// The Session update that settles a running command into `status`.
fn command_settles(
    session_id: SessionId,
    revision: SessionRevision,
    activity_id: ActivityId,
    status: ActivityStatus,
    exit_status: Option<i32>,
) -> ApplicationEvent {
    ApplicationEvent::Session(SessionEvent::Updated(SessionUpdate {
        session_id,
        revision,
        changes: vec![SessionChange::CommandStatusChanged {
            activity_id,
            status,
            exit_status,
        }],
    }))
}

#[test]
fn a_run_of_successful_commands_collapses_to_one_group_row() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a run of successful commands");

    let buffer = rendered_application_buffer(&application, 80, 18);
    let rendered = buffer_rows(&buffer).join("\n");

    assert!(
        rendered.contains("✓ 3 commands"),
        "a run of three successful commands is one group row: {rendered}"
    );
    for member in ["command 1", "command 2", "command 3", "output of command 1"] {
        assert!(
            !rendered.contains(member),
            "a collapsed group hides its member rows, but {member:?} rendered: {rendered}"
        );
    }
    let affordance = text_cell(&buffer, "3 commands");
    assert_eq!(
        affordance.fg, PANDA.primary,
        "the count is the expand affordance, styled action-primary"
    );
    assert!(
        affordance.modifier.contains(Modifier::BOLD),
        "action-primary carries its bold weight"
    );
    assert_eq!(
        text_cell(&buffer, "✓").fg,
        PANDA.success,
        "the header keeps the settled activity-header marker"
    );
    let rows = buffer_rows(&buffer);
    let header = &rows[rendered_row(&rows, "3 commands")];
    assert!(
        header.contains("  ✓ 3 commands"),
        "the group header sits in the activity-header gutter: {header:?}"
    );
}

#[test]
fn every_entry_that_is_not_work_ends_a_work_run() {
    let workspace = workspace_dir();
    let breakers: [(RunEntry, &str); 6] = [
        (
            RunEntry::AgentMessage("A breaking message"),
            "A breaking message",
        ),
        (
            RunEntry::UserMessage("A breaking user message"),
            "A breaking user message",
        ),
        (
            RunEntry::Reasoning(ReasoningBlock::thought(
                "Weighing options",
                "Weighed the options.",
                4_000,
            )),
            "Thought: Weighing options",
        ),
        (
            RunEntry::Status("Agent Selection changed"),
            "Agent Selection changed",
        ),
        (RunEntry::Error("Provider failed"), "Error: Provider failed"),
        // A Watch Outcome is no Command, however its Watch began.
        (
            RunEntry::WatchOutcome("Background command \"cargo test\" completed"),
            "✓ Background command \"cargo test\" completed",
        ),
    ];
    for (breaker, visible) in breakers {
        let snapshot = command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[
                SUCCESSFUL_COMMAND,
                SUCCESSFUL_COMMAND,
                breaker,
                SUCCESSFUL_COMMAND,
                SUCCESSFUL_COMMAND,
            ],
        );
        let mut application = client_showing_reasoning(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach a Session with a broken command run");

        let rows = rendered_application_rows_at(&application, 80, 24);
        let rendered = rows.join("\n");
        assert_eq!(
            rendered.matches("2 commands").count(),
            2,
            "{visible:?} splits the run into two Groups: {rendered}"
        );
        assert!(
            rendered.contains(visible),
            "the breaking entry renders as its own row: {rendered}"
        );
        let first_group = rendered_row(&rows, "2 commands");
        let breaker_row = rendered_row(&rows, visible);
        assert!(
            first_group < breaker_row,
            "presentation order is preserved: {rendered}"
        );
        assert!(
            rows[breaker_row + 1..]
                .iter()
                .any(|row| row.contains("2 commands")),
            "the second Group renders after the breaking entry: {rendered}"
        );
    }
}

#[test]
fn an_empty_reasoning_block_neither_breaks_a_command_run_nor_leaves_a_gap() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let with_empty_blocks = command_run_snapshot(
        session_id,
        workspace.path(),
        &[
            RunEntry::UserMessage("Run the workflow"),
            SUCCESSFUL_COMMAND,
            RunEntry::Reasoning(ReasoningBlock::EMPTY),
            SUCCESSFUL_COMMAND,
            RunEntry::Reasoning(ReasoningBlock::EMPTY),
            RunEntry::AgentMessage("The workflow is green."),
        ],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(with_empty_blocks))
        .expect("attach a session whose command run is interleaved with empty reasoning");
    let rows = rendered_application_rows_at(&application, 80, 24);
    assert!(
        rows.join("\n").contains("✓ 2 commands"),
        "an invisible block neither joins nor ends the run around it: {}",
        rows.join("\n")
    );

    let without_empty_blocks = command_run_snapshot(
        session_id,
        workspace.path(),
        &[
            RunEntry::UserMessage("Run the workflow"),
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            RunEntry::AgentMessage("The workflow is green."),
        ],
    );
    let mut without = connected_application(workspace.path());
    without
        .handle_event(ApplicationEvent::SessionAttached(without_empty_blocks))
        .expect("attach the same session without the empty reasoning blocks");

    assert_eq!(
        rows,
        rendered_application_rows_at(&without, 80, 24),
        "a transcript reads exactly as it would had the empty blocks never happened, \
         down to the rows of air between its entries"
    );
}

#[test]
fn hidden_reasoning_neither_breaks_a_command_run_nor_leaves_a_gap() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let with_reasoning = command_run_snapshot(
        session_id,
        workspace.path(),
        &[
            RunEntry::UserMessage("Run the workflow"),
            SUCCESSFUL_COMMAND,
            RunEntry::Reasoning(ReasoningBlock::thought(
                "Weighing options",
                "The second command settles it.",
                4_000,
            )),
            SUCCESSFUL_COMMAND,
            RunEntry::AgentMessage("The workflow is green."),
        ],
    );
    let hiding = session_opened_under(
        workspace.path(),
        settings_with_reasoning(ReasoningVisibility::Hidden),
        &["transcript.reasoningVisibility"],
        with_reasoning,
    );
    let rows = rendered_application_rows_at(&hiding, 80, 24);
    assert!(
        rows.join("\n").contains("✓ 2 commands"),
        "a hidden block neither joins nor ends the run around it: {}",
        rows.join("\n")
    );

    let without_reasoning = command_run_snapshot(
        session_id,
        workspace.path(),
        &[
            RunEntry::UserMessage("Run the workflow"),
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            RunEntry::AgentMessage("The workflow is green."),
        ],
    );
    let mut without = connected_application(workspace.path());
    without
        .handle_event(ApplicationEvent::SessionAttached(without_reasoning))
        .expect("attach the same session without the reasoning between its commands");

    assert_eq!(
        rows,
        rendered_application_rows_at(&without, 80, 24),
        "a transcript with reasoning hidden reads exactly as it would had the \
         thinking never happened, down to the rows of air between its entries"
    );
}

#[test]
fn model_calls_neither_break_command_groups_nor_leave_a_gap() {
    let workspace = workspace_dir();
    for settled in [false, true] {
        let mut without_calls = command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[
                RunEntry::UserMessage("Run the workflow"),
                SUCCESSFUL_COMMAND,
                SUCCESSFUL_COMMAND,
                RunEntry::AgentMessage("The workflow is green."),
            ],
        );
        if settled {
            without_calls.session.status = SessionStatus::Idle;
            without_calls.turns[0].status = TurnStatus::Completed;
        }
        let mut with_calls = without_calls.clone();
        let calls = Activity::ModelCalls {
            id: ActivityId::new(),
            turn_id: with_calls.turns[0].id,
            calls: vec![auto_model("first"), auto_model("second")],
        };
        let second_command = with_calls.activities[1].id();
        let position = with_calls
            .transcript
            .iter()
            .position(|item| {
                matches!(item, TranscriptItem::Activity { activity_id } if *activity_id == second_command)
            })
            .expect("the second command is in the transcript");
        with_calls.transcript.insert(
            position,
            TranscriptItem::Activity {
                activity_id: calls.id(),
            },
        );
        with_calls.activities.push(calls);

        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(with_calls))
            .expect("attach a command run interleaved with model calls");
        let mut without = connected_application(workspace.path());
        without
            .handle_event(ApplicationEvent::SessionAttached(without_calls))
            .expect("attach the same command run without model calls");
        assert_eq!(
            rendered_application_rows_at(&application, 80, 24),
            rendered_application_rows_at(&without, 80, 24),
            "Model calls leave no trace before opening the turn"
        );

        if settled {
            for application in [&mut application, &mut without] {
                application
                    .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                        SemanticCommandId::TranscriptTurnsToggle,
                    )))
                    .expect("open every turn fold");
            }
        }
        let grouped = rendered_application_rows_at(&application, 80, 24);
        assert!(
            grouped.join("\n").contains("✓ 2 commands"),
            "Model calls do not split the command group: {grouped:?}"
        );
        assert_eq!(
            grouped,
            rendered_application_rows_at(&without, 80, 24),
            "Model calls leave no gap in the command group"
        );

        for application in [&mut application, &mut without] {
            press_leader_chord(application, 'g');
        }
        let expanded = rendered_application_rows_at(&application, 80, 24);
        assert!(
            expanded.join("\n").contains("command 1") && expanded.join("\n").contains("command 2"),
            "the command group still opens onto both members: {expanded:?}"
        );
        assert_eq!(
            expanded,
            rendered_application_rows_at(&without, 80, 24),
            "opening the group does not reveal the model calls"
        );
    }
}

#[test]
fn interrupting_a_turn_does_not_split_a_command_group_at_hidden_reasoning() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = command_run_snapshot(
        session_id,
        workspace.path(),
        &[
            RunEntry::UserMessage("Run the workflow"),
            SUCCESSFUL_COMMAND,
            RunEntry::Reasoning(ReasoningBlock::thought(
                "Checking the result",
                "The second command can run.",
                4_000,
            )),
            SUCCESSFUL_COMMAND,
        ],
    );
    let interrupted_turn = snapshot.turns[0].id;
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a live turn whose command run crosses hidden reasoning");

    let live = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(
        live.contains("✓ 2 commands"),
        "the live turn starts with its command group intact: {live}"
    );

    for _ in 0..2 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )))
            .expect("request and confirm the interrupt");
    }
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![SessionChange::TurnStatusChanged {
                    turn_id: interrupted_turn,
                    status: TurnStatus::Interrupted,
                    settled_at: None,
                }],
            },
        )))
        .expect("settle the interrupted turn");

    let interrupted = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(
        interrupted.contains("✓ 2 commands"),
        "opening the interrupted turn preserves the command group: {interrupted}"
    );
    for member in ["command 1", "command 2"] {
        assert!(
            !interrupted.contains(member),
            "the collapsed group still hides {member:?}: {interrupted}"
        );
    }
}

#[test]
fn groups_have_no_size_cap() {
    let workspace = workspace_dir();
    let entries = std::iter::repeat_with(|| SUCCESSFUL_COMMAND)
        .take(40)
        .collect::<Vec<_>>();
    let snapshot = command_run_snapshot(SessionId::new(), workspace.path(), &entries);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a long run of successful commands");

    let rendered = rendered_application_rows_at(&application, 80, 18).join("\n");

    assert!(
        rendered.contains("✓ 40 commands"),
        "a forty-command run is one row, not several groups: {rendered}"
    );
    assert!(
        !rendered.contains("command 1") && !rendered.contains("command 40"),
        "no member row escapes the group: {rendered}"
    );
}

#[test]
fn a_running_member_settling_settles_its_groups_marker_in_place() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = live_command_run_snapshot(session_id, workspace.path());
    let running_id = snapshot.activities[2].id();
    let next_revision = SessionRevision(snapshot.revision.0 + 1);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a running command after a run");

    let before = rendered_application_rows_at(&application, 80, 18);
    let header = rendered_row(&before, "3 commands · command 3");

    application
        .handle_event(command_settles(
            session_id,
            next_revision,
            running_id,
            ActivityStatus::Completed,
            Some(0),
        ))
        .expect("project the command settling successfully");

    let after = rendered_application_rows_at(&application, 80, 18);
    let rendered = after.join("\n");
    assert_eq!(
        rendered_row(&after, "✓ 3 commands"),
        header,
        "the group row stands where it stood while its member ran: {rendered}"
    );
    assert!(
        !rendered.contains("Running") && !rendered.contains("command 3"),
        "a settled group names no member: {rendered}"
    );
}

#[test]
fn an_interrupted_command_stays_in_its_group_and_opens_at_the_peek_it_was_watched_in() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let mut snapshot = live_command_run_snapshot(session_id, workspace.path());
    if let Activity::Command { output, .. } = &mut snapshot.activities[2] {
        *output = numbered_output(12);
    }
    let running_id = snapshot.activities[2].id();
    let next_revision = SessionRevision(snapshot.revision.0 + 1);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a running command after a run");

    for _ in 0..2 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )))
            .expect("request and confirm the interrupt");
    }
    application
        .handle_event(command_settles(
            session_id,
            next_revision,
            running_id,
            ActivityStatus::Interrupted,
            None,
        ))
        .expect("project the interrupted command settling interrupted");

    let collapsed_rows = rendered_application_rows_at(&application, 80, 40);
    let collapsed = collapsed_rows.join("\n");
    assert!(
        collapsed.contains("× 3 commands · 1 stopped"),
        "the interrupted command stays in its group and is counted as stopped: {collapsed}"
    );
    assert!(
        !collapsed.contains("command 3"),
        "it stays hidden behind the collapsed header: {collapsed}"
    );

    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "3 commands") as u16,
    )
    .expect("expand the group");
    let rendered = rendered_application_rows_at(&application, 80, 40).join("\n");
    assert!(
        rendered.contains("× command 3") && !rendered.contains("(exit"),
        "an interrupt settles the member with no exit status to report: {rendered}"
    );
    assert!(
        rendered.contains("… +6 lines") && rendered.contains("output line 12"),
        "the member opens onto the tail it was streaming as a Peek: {rendered}"
    );
    assert!(
        !rendered.contains("output line 6"),
        "the Peek keeps the head behind its marker: {rendered}"
    );
}

/// Rewrites the output of the run member holding `command`, so a test can give
/// one member more output than its Fold budget without touching the others.
fn set_member_output(
    snapshot: &mut shaman::protocol::SessionSnapshot,
    command: &str,
    output: String,
) {
    let member = snapshot
        .activities
        .iter_mut()
        .find_map(|activity| match activity {
            Activity::Command {
                command: name,
                output: slot,
                ..
            } if name == command => Some(slot),
            _ => None,
        })
        .expect("the run holds the named command");
    *member = output;
}

fn prefixed_output(prefix: &str, lines: usize) -> String {
    (1..=lines)
        .map(|line| format!("{prefix} line {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn clicking_a_collapsed_group_expands_it_into_indented_folded_members() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND],
    );
    set_member_output(&mut snapshot, "command 2", numbered_output(12));
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a run of successful commands");
    let collapsed_rows = rendered_application_rows_at(&application, 80, 30);

    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "3 commands") as u16,
    )
    .expect("click the collapsed group row");

    let rows = rendered_application_rows_at(&application, 80, 30);
    let rendered = rows.join("\n");
    assert!(
        rendered.contains("✓ 3 commands"),
        "the header stays when the group expands: {rendered}"
    );
    for member in ["✓ command 1", "✓ command 2", "✓ command 3"] {
        assert!(
            rows.iter()
                .any(|row| row.starts_with(&format!("      {member}"))),
            "members render indented one gutter past a standalone row, missing {member:?}: {rendered}"
        );
    }
    let header = rendered_row(&rows, "3 commands");
    assert!(
        rendered_row(&rows, "✓ command 1") > header,
        "members render beneath the header: {rendered}"
    );
    assert!(
        !rendered.contains("output line") && !rendered.contains("… +"),
        "a member renders in its default fold presentation — a single row: {rendered}"
    );
}

#[test]
fn a_members_fold_toggles_independently_within_an_expanded_group() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND],
    );
    set_member_output(&mut snapshot, "command 1", prefixed_output("first", 12));
    set_member_output(&mut snapshot, "command 2", prefixed_output("second", 12));
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a run of successful commands");
    let collapsed_rows = rendered_application_rows_at(&application, 80, 36);
    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "2 commands") as u16,
    )
    .expect("expand the group");
    let expanded_rows = rendered_application_rows_at(&application, 80, 36);
    let expanded = expanded_rows.join("\n");
    assert!(
        !expanded.contains("first line") && !expanded.contains("second line"),
        "both members start out as single folded rows: {expanded}"
    );

    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "✓ command 1") as u16,
    )
    .expect("open one member's Peek");

    let rows = rendered_application_rows_at(&application, 80, 36);
    let rendered = rows.join("\n");
    for line in 7..=12 {
        assert!(
            rendered.contains(&format!("first line {line}")),
            "the clicked member opens to its Peek: {rendered}"
        );
    }
    assert!(
        rendered.contains("… +6 lines") && !rendered.contains("second line"),
        "the sibling member's fold is untouched: {rendered}"
    );
    assert!(
        rendered.contains("✓ 2 commands"),
        "a member's fold never collapses the group: {rendered}"
    );

    left_click_at(&mut application, rendered_row(&rows, "✓ command 1") as u16)
        .expect("fold the member back from its header");
    let refolded = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        !refolded.contains("first line") && refolded.contains("✓ 2 commands"),
        "the member folds back while the group stays expanded: {refolded}"
    );
}

#[test]
fn a_members_fold_override_survives_collapse_and_re_expansion() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND],
    );
    set_member_output(&mut snapshot, "command 1", numbered_output(12));
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a run of successful commands");
    let collapsed_rows = rendered_application_rows_at(&application, 80, 36);
    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "2 commands") as u16,
    )
    .expect("expand the group");
    let expanded_rows = rendered_application_rows_at(&application, 80, 36);
    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "✓ command 1") as u16,
    )
    .expect("open the member's Peek");
    let peek_rows = rendered_application_rows_at(&application, 80, 36);
    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "… +6 lines") as u16,
    )
    .expect("open the member's fold the rest of the way");
    let unfolded_rows = rendered_application_rows_at(&application, 80, 36);

    left_click_at(
        &mut application,
        rendered_row(&unfolded_rows, "2 commands") as u16,
    )
    .expect("collapse the group over the unfolded member");
    let recollapsed_rows = rendered_application_rows_at(&application, 80, 36);
    left_click_at(
        &mut application,
        rendered_row(&recollapsed_rows, "2 commands") as u16,
    )
    .expect("expand the group again");

    let rendered = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        rendered.contains("output line 6") && !rendered.contains("… +"),
        "collapsing a group never touches fold state, so the member comes back \
         as the reader left it: {rendered}"
    );
}

#[test]
fn an_expanded_group_recollapses_only_from_its_header_row() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a run of successful commands");
    let collapsed_rows = rendered_application_rows_at(&application, 80, 30);
    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "3 commands") as u16,
    )
    .expect("expand the group");
    let expanded_rows = rendered_application_rows_at(&application, 80, 30);

    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "✓ command 2") as u16,
    )
    .expect("click a member row below the header");
    let still_expanded = rendered_application_rows_at(&application, 80, 30).join("\n");
    assert!(
        still_expanded.contains("✓ command 2"),
        "a click below the header leaves the group expanded: {still_expanded}"
    );

    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "3 commands") as u16,
    )
    .expect("click the group header");
    let collapsed = rendered_application_rows_at(&application, 80, 30).join("\n");
    assert!(
        collapsed.contains("✓ 3 commands"),
        "the header remains after re-collapse: {collapsed}"
    );
    assert!(
        !collapsed.contains("command 1") && !collapsed.contains("output of command"),
        "re-collapsing hides the member rows again: {collapsed}"
    );
}

#[test]
fn group_state_stays_local_to_the_client_that_flipped_it() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND],
    );
    let mut reader = connected_application(workspace.path());
    let mut observer = connected_application(workspace.path());
    for application in [&mut reader, &mut observer] {
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
            .expect("attach both clients to the same session");
    }
    let collapsed_rows = rendered_application_rows_at(&reader, 80, 30);

    left_click_at(
        &mut reader,
        rendered_row(&collapsed_rows, "3 commands") as u16,
    )
    .expect("one client expands the group");

    assert!(
        rendered_application_rows_at(&reader, 80, 30)
            .join("\n")
            .contains("✓ command 1"),
        "the client that expanded sees the members"
    );
    let observed = rendered_application_rows_at(&observer, 80, 30).join("\n");
    assert!(
        observed.contains("✓ 3 commands") && !observed.contains("command 1"),
        "Group state is client-local view state and never reaches another client: {observed}"
    );
}

#[test]
fn a_running_member_of_an_expanded_group_settles_in_its_place() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = live_command_run_snapshot(session_id, workspace.path());
    let running_id = snapshot.activities[2].id();
    let next_revision = SessionRevision(snapshot.revision.0 + 1);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a running command after a run");
    let collapsed_rows = rendered_application_rows_at(&application, 80, 30);
    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "3 commands") as u16,
    )
    .expect("expand the group while the turn runs");
    let expanded_rows = rendered_application_rows_at(&application, 80, 30);
    let running = &expanded_rows[rendered_row(&expanded_rows, "⠋ command 3")];
    assert!(
        running.starts_with("      ⠋ command 3"),
        "the running command is a member of the expanded group: {running:?}"
    );

    application
        .handle_event(command_settles(
            session_id,
            next_revision,
            running_id,
            ActivityStatus::Completed,
            Some(0),
        ))
        .expect("project the command settling successfully");

    let rows = rendered_application_rows_at(&application, 80, 30);
    let rendered = rows.join("\n");
    assert!(
        rendered.contains("✓ 3 commands"),
        "the expanded group's header settles with its member: {rendered}"
    );
    assert!(
        rows.iter().any(|row| row.starts_with("      ✓ command 3")),
        "the settled command stays an indented member: {rendered}"
    );
    assert!(
        !rendered.contains("⠋ command 3"),
        "the member no longer runs: {rendered}"
    );
}

#[test]
fn toggling_the_group_posture_flips_every_group_and_clears_per_group_overrides() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            RunEntry::AgentMessage("Between the runs"),
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
        ],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with two groups");
    let collapsed_rows = rendered_application_rows_at(&application, 80, 36);
    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "2 commands") as u16,
    )
    .expect("expand the first group by hand");

    press_leader_chord(&mut application, 'g');
    let expanded = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert_eq!(
        expanded.matches("2 commands").count(),
        2,
        "both group headers stay when the posture expands: {expanded}"
    );
    for member in ["✓ command 1", "✓ command 2", "✓ command 3", "✓ command 4"] {
        assert!(
            expanded.contains(member),
            "the expanded posture shows every group's members, missing {member:?}: {expanded}"
        );
    }

    press_leader_chord(&mut application, 'g');
    let recollapsed = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert_eq!(
        recollapsed.matches("2 commands").count(),
        2,
        "both groups collapse back to their single rows: {recollapsed}"
    );
    for member in ["command 1", "command 2", "command 3", "command 4"] {
        assert!(
            !recollapsed.contains(member),
            "flipping back collapses even the group the reader expanded by hand, \
             but {member:?} rendered: {recollapsed}"
        );
    }
}

/// Effective settings whose only departure from the built-in defaults is how
/// a Session view gathers its Groups.
fn settings_with_groups(groups: GroupPosture) -> EffectiveSettings {
    EffectiveSettings {
        transcript: TranscriptSettings {
            groups,
            ..TranscriptSettings::default()
        },
        ..EffectiveSettings::default()
    }
}

#[test]
fn a_lone_running_command_is_a_collapsed_group_with_no_member_row() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::Command(ActivityStatus::Active, None)],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with one running command");

    let buffer = rendered_application_buffer(&application, 80, 18);
    let rows = buffer_rows(&buffer);
    let rendered = rows.join("\n");

    let header = &rows[rendered_row(&rows, "1 command")];
    assert!(
        header.contains("  ⠋ 1 command · command 1"),
        "a lone running command is a group of one, its header spinning and naming it: {rendered}"
    );
    assert_eq!(
        rows.iter().filter(|row| row.contains("command 1")).count(),
        1,
        "nothing shows below a collapsed group's header, not even its running member: {rendered}"
    );
    assert!(!rendered.contains("output of command 1"), "{rendered}");
    assert_eq!(
        text_cell(&buffer, "1 command").fg,
        PANDA.primary,
        "the count stays the expand affordance while the group runs"
    );
    assert_eq!(
        text_cell(&buffer, "· command 1").fg,
        PANDA.muted,
        "the running member's summary is a dim suffix"
    );
}

#[test]
fn a_lone_settled_command_tool_call_or_file_change_reads_as_a_group_of_one() {
    let workspace = workspace_dir();
    for (entry, header, member) in [
        (SUCCESSFUL_COMMAND, "✓ 1 command", "command 1"),
        (COMPLETED_TOOL_CALL, "✓ 1 tool", "tool_1"),
        (RunEntry::FileChange, "✓ 1 edit", "src/new.rs"),
    ] {
        let snapshot = command_run_snapshot(SessionId::new(), workspace.path(), &[entry]);
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach a session with one settled member");

        let rendered = rendered_application_rows_at(&application, 80, 18).join("\n");
        assert!(
            rendered.contains(header),
            "a run of one is a group, counted in the singular: {rendered}"
        );
        assert!(
            !rendered.contains(member),
            "its member hides behind the collapsed header: {rendered}"
        );
    }
}

#[test]
fn adjacent_commands_tool_calls_and_file_changes_share_one_group_counted_by_kind() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            SUCCESSFUL_COMMAND,
            RunEntry::FileChange,
            COMPLETED_TOOL_CALL,
            RunEntry::FileChange,
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
        ],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose run mixes commands, tool calls and file changes");

    let rows = rendered_application_rows_at(&application, 80, 18);
    let rendered = rows.join("\n");
    assert!(
        rendered.contains("  ✓ 3 tools · 1 command · 2 edits"),
        "the run is one group whose marker counts each kind in a fixed order: {rendered}"
    );
    for member in ["command 1", "tool_1", "src/new.rs"] {
        assert!(
            !rendered.contains(member),
            "a collapsed group hides its member rows, but {member:?} rendered: {rendered}"
        );
    }
}

#[test]
fn a_failed_member_stays_in_its_group_and_opens_at_its_peek() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            SUCCESSFUL_COMMAND,
            RunEntry::Command(ActivityStatus::Failed, Some(1)),
        ],
    );
    set_member_output(&mut snapshot, "command 2", numbered_output(12));
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a run holding a failed command");

    let collapsed_rows = rendered_application_rows_at(&application, 80, 30);
    let collapsed = collapsed_rows.join("\n");
    assert!(
        collapsed.contains("× 2 commands · 1 failed"),
        "the failed command is counted in its group rather than standing outside it: {collapsed}"
    );
    assert!(!collapsed.contains("command 2"), "{collapsed}");

    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "2 commands") as u16,
    )
    .expect("expand the group");
    let expanded = rendered_application_rows_at(&application, 80, 30).join("\n");
    assert!(
        expanded.contains("✓ command 1") && expanded.contains("× command 2 (exit 1)"),
        "opening the group reveals both members: {expanded}"
    );
    assert!(
        expanded.contains("… +6 lines") && expanded.contains("output line 12"),
        "the failed member opens at its Peek, as it would standing alone: {expanded}"
    );
    assert!(!expanded.contains("output of command 1"), "{expanded}");
}

#[test]
fn a_groups_header_counts_failed_and_stopped_members_and_marks_the_worst() {
    let workspace = workspace_dir();
    for (entries, header, marker_color) in [
        (
            vec![
                SUCCESSFUL_COMMAND,
                RunEntry::Command(ActivityStatus::Failed, Some(1)),
                RunEntry::Command(ActivityStatus::Interrupted, None),
            ],
            "× 3 commands · 1 failed · 1 stopped",
            PANDA.error,
        ),
        (
            vec![
                SUCCESSFUL_COMMAND,
                RunEntry::Command(ActivityStatus::Interrupted, None),
            ],
            "× 2 commands · 1 stopped",
            PANDA.warning,
        ),
        (
            vec![
                COMPLETED_TOOL_CALL,
                RunEntry::ToolCall(ActivityStatus::Failed),
            ],
            "× 2 tools · 1 failed",
            PANDA.error,
        ),
    ] {
        let snapshot = command_run_snapshot(SessionId::new(), workspace.path(), &entries);
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach a session with a run that did not all succeed");

        let buffer = rendered_application_buffer(&application, 80, 18);
        let rendered = buffer_rows(&buffer).join("\n");
        assert!(rendered.contains(header), "{header:?}: {rendered}");
        assert_eq!(
            text_cell(&buffer, "×").fg,
            marker_color,
            "a failure outranks a stop in the marker: {rendered}"
        );
    }
}

#[test]
fn a_running_group_names_its_running_member_and_settles_onto_its_counts() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = live_command_run_snapshot(session_id, workspace.path());
    let running_id = snapshot.activities[2].id();
    let next_revision = SessionRevision(snapshot.revision.0 + 1);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a running command after a run");

    let live = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        live.contains("⠋ 3 commands · command 3"),
        "a running group counts every member and names the one still running: {live}"
    );
    assert!(!live.contains("✓ command"), "{live}");

    application
        .handle_event(command_settles(
            session_id,
            next_revision,
            running_id,
            ActivityStatus::Failed,
            Some(1),
        ))
        .expect("project the command settling failed");
    let settled = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        settled.contains("× 3 commands · 1 failed"),
        "the group stands in the same place as its member settles: {settled}"
    );

    let tools = live_tool_call_run_snapshot(SessionId::new(), workspace.path());
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(tools))
        .expect("attach a session with a running tool call after a run");
    let live = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        live.contains("⠋ 3 tools · tool_3 query=3"),
        "a running group of tool calls reads the same way: {live}"
    );
}

#[test]
fn the_expanded_groups_setting_opens_every_group_onto_its_members() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[SUCCESSFUL_COMMAND, SUCCESSFUL_COMMAND],
    );
    let mut application = session_opened_under(
        workspace.path(),
        settings_with_groups(GroupPosture::Expanded),
        &["transcript.groups"],
        snapshot,
    );

    let expanded = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        expanded.contains("✓ 2 commands")
            && expanded.contains("✓ command 1")
            && expanded.contains("✓ command 2"),
        "a view opening expanded shows each group's members under its header: {expanded}"
    );

    press_leader_chord(&mut application, 'g');
    let collapsed = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        collapsed.contains("✓ 2 commands") && !collapsed.contains("command 1"),
        "the toggle flips the view to collapsed from the posture it opened at: {collapsed}"
    );
}

#[test]
fn the_off_groups_setting_forms_no_groups_and_leaves_the_toggle_nothing_to_do() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::Reasoning(ReasoningBlock::thought("Reading", "Read the plan.", 300)),
            RunEntry::Reasoning(ReasoningBlock::thought("Weighing", "Weighed it.", 400)),
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            COMPLETED_TOOL_CALL,
        ],
    );
    let mut settings = settings_with_groups(GroupPosture::Off);
    settings.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    let mut application = session_opened_under(
        workspace.path(),
        settings,
        &["transcript.groups", "transcript.reasoningVisibility"],
        snapshot,
    );

    let ungrouped = rendered_application_rows_at(&application, 80, 18);
    let rendered = ungrouped.join("\n");
    for row in [
        "✓ Thought: Reading",
        "✓ Thought: Weighing",
        "✓ command 1",
        "✓ command 2",
        "✓ tool_1 query=1",
    ] {
        assert!(
            rendered.contains(row),
            "with grouping off every activity is its own row, missing {row:?}: {rendered}"
        );
    }
    for header in ["2 commands", "1 tool", "steps"] {
        assert!(!rendered.contains(header), "no group forms: {rendered}");
    }

    press_leader_chord(&mut application, 'g');
    let after_toggle = rendered_application_rows_at(&application, 80, 18);
    assert_eq!(
        after_toggle[..17],
        ungrouped[..17],
        "the transcript rows stay untouched while grouping is off"
    );
    assert!(
        after_toggle[17].contains("Transcript grouping is turned off in settings"),
        "refusing the groups toggle says why on the composer line: {}",
        after_toggle[17]
    );

    let mut regrouped = settings_with_groups(GroupPosture::Collapsed);
    regrouped.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    deliver_settings(
        &mut application,
        regrouped,
        &["transcript.groups", "transcript.reasoningVisibility"],
    );
    let grouped = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        grouped.contains("✓ 1 tool · 2 commands"),
        "turning grouping back on gathers the transcript already on screen: {grouped}"
    );
}

#[test]
fn auto_expansion_never_promotes_a_member_hidden_in_a_collapsed_group() {
    let workspace = workspace_dir();
    let mut snapshot = live_command_run_snapshot(SessionId::new(), workspace.path());
    set_member_output(&mut snapshot, "command 3", numbered_output(12));
    let mut application = session_opened_under(
        workspace.path(),
        EffectiveSettings {
            transcript: TranscriptSettings {
                command_auto_expand: CommandAutoExpand::AfterMillis(0),
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["transcript.commandAutoExpand"],
        snapshot,
    );

    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("cross the zero-millisecond auto-expansion threshold");
    let collapsed_rows = rendered_application_rows_at(&application, 80, 30);
    let collapsed = collapsed_rows.join("\n");
    assert!(
        !collapsed.contains("output line"),
        "a member hidden in a collapsed group stays hidden: {collapsed}"
    );

    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "3 commands") as u16,
    )
    .expect("expand the running group");
    let expanded = rendered_application_rows_at(&application, 80, 30).join("\n");
    assert!(
        expanded.contains("⠋ command 3") && !expanded.contains("output line"),
        "expanding the group shows the running member on its one-line row: {expanded}"
    );

    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .expect("promote the member now the reader can see it");
    let promoted = rendered_application_rows_at(&application, 80, 30).join("\n");
    assert!(
        promoted.contains("… +9 lines") && promoted.contains("output line 12"),
        "a member the reader can see grows into its live tail: {promoted}"
    );
}

#[test]
fn each_disclosure_toggle_leaves_the_other_axis_untouched() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            RunEntry::AgentMessage("Between the runs"),
            RunEntry::Command(ActivityStatus::Failed, Some(2)),
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
        ],
    );
    set_member_output(&mut snapshot, "command 1", prefixed_output("member", 12));
    set_member_output(&mut snapshot, "command 3", prefixed_output("breaker", 12));
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with two groups and long outputs");
    let collapsed_rows = rendered_application_rows_at(&application, 80, 50);
    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "2 commands") as u16,
    )
    .expect("expand the first group by hand");
    let member_rows = rendered_application_rows_at(&application, 80, 50);
    left_click_at(
        &mut application,
        rendered_row(&member_rows, "✓ command 1") as u16,
    )
    .expect("open the first member's Peek by hand");
    let peek_rows = rendered_application_rows_at(&application, 80, 50);
    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "… +6 lines") as u16,
    )
    .expect("open the first member's fold the rest of the way");

    press_leader_chord(&mut application, 'g');
    let groups_expanded = rendered_application_rows_at(&application, 80, 50).join("\n");
    assert!(
        groups_expanded.contains("member line 6"),
        "the groups toggle leaves the member's fold override in place: {groups_expanded}"
    );
    assert!(
        !groups_expanded.contains("breaker line 6"),
        "the groups toggle leaves an untouched fold at its own step, a failed member's Peek: \
         {groups_expanded}"
    );

    press_leader_chord(&mut application, 'g');
    let collapsed_again = rendered_application_rows_at(&application, 80, 50);
    left_click_at(
        &mut application,
        rendered_row(&collapsed_again, "2 commands") as u16,
    )
    .expect("expand the first group by hand again");

    press_leader_chord(&mut application, 'f');
    let folds_expanded = rendered_application_rows_at(&application, 80, 50).join("\n");
    assert!(
        folds_expanded.contains("member line 6") && folds_expanded.contains("output of command 2"),
        "the folds toggle expands every fold: {folds_expanded}"
    );
    assert!(
        folds_expanded.contains("✓ command 1"),
        "the folds toggle leaves the hand-expanded group expanded: {folds_expanded}"
    );
    assert!(
        !folds_expanded.contains("command 4") && !folds_expanded.contains("breaker line"),
        "the folds toggle leaves the collapsed group collapsed: {folds_expanded}"
    );
    assert!(
        folds_expanded.contains("2 commands") && folds_expanded.contains("× 3 commands · 1 failed"),
        "both group headers survive the folds toggle: {folds_expanded}"
    );
}

const COMPLETED_TOOL_CALL: RunEntry = RunEntry::ToolCall(ActivityStatus::Completed);

/// The shape a live Tool Call run has mid-Turn: two completed Tool Calls then
/// one still Active, inside a Session and Turn still marked Active.
fn live_tool_call_run_snapshot(
    session_id: SessionId,
    workspace: &std::path::Path,
) -> shaman::protocol::SessionSnapshot {
    let mut snapshot = command_run_snapshot(
        session_id,
        workspace,
        &[
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
            RunEntry::ToolCall(ActivityStatus::Active),
        ],
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    snapshot
}

/// The Session update that settles a running Tool Call into `status`.
fn tool_call_settles(
    session_id: SessionId,
    revision: SessionRevision,
    activity_id: ActivityId,
    status: ActivityStatus,
) -> ApplicationEvent {
    ApplicationEvent::Session(SessionEvent::Updated(SessionUpdate {
        session_id,
        revision,
        changes: vec![SessionChange::ToolCallStatusChanged {
            activity_id,
            status,
            omitted_parts: 0,
            pictures: Vec::new(),
        }],
    }))
}

/// Rewrites the result of the run member named `name`, so a test can give one
/// Tool Call more output than its Fold budget without touching the others.
fn set_tool_call_output(
    snapshot: &mut shaman::protocol::SessionSnapshot,
    name: &str,
    output: String,
) {
    let member = snapshot
        .activities
        .iter_mut()
        .find_map(|activity| match activity {
            Activity::ToolCall {
                name: tool,
                output: slot,
                ..
            } if tool == name => Some(slot),
            _ => None,
        })
        .expect("the run holds the named tool call");
    *member = output;
}

#[test]
fn a_run_of_completed_tool_calls_collapses_to_one_group_row() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
        ],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a run of completed tool calls");

    let buffer = rendered_application_buffer(&application, 80, 18);
    let rows = buffer_rows(&buffer);
    let rendered = rows.join("\n");

    assert!(
        rendered.contains("✓ 3 tools"),
        "a run of three completed tool calls is one group row: {rendered}"
    );
    for member in ["tool_1", "tool_2", "tool_3", "result of tool"] {
        assert!(
            !rendered.contains(member),
            "a collapsed group hides its member rows, but {member:?} rendered: {rendered}"
        );
    }
    let affordance = text_cell(&buffer, "3 tools");
    assert_eq!(
        affordance.fg, PANDA.primary,
        "the count is the expand affordance, styled action-primary"
    );
    assert!(
        affordance.modifier.contains(Modifier::BOLD),
        "action-primary carries its bold weight"
    );
    assert_eq!(
        text_cell(&buffer, "✓").fg,
        PANDA.success,
        "the header keeps the settled activity-header marker"
    );
    let header = &rows[rendered_row(&rows, "3 tools")];
    assert!(
        header.contains("  ✓ 3 tools"),
        "the group header sits in the activity-header gutter: {header:?}"
    );
}

#[test]
fn a_group_names_its_running_file_change_by_the_first_path_it_reports() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            SUCCESSFUL_COMMAND,
            COMPLETED_TOOL_CALL,
            RunEntry::FileChange,
        ],
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let Activity::FileChange {
        status, changes, ..
    } = &mut snapshot.activities[2]
    else {
        panic!("the run ends on its file change");
    };
    *status = ActivityStatus::Active;
    *changes = vec![
        FileChange::Update {
            path: workspace.path().join("src").join("lib.rs"),
            moved_to: None,
        },
        FileChange::Add {
            path: workspace.path().join("src").join("new.rs"),
        },
    ];
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose run ends on a running file change");

    let rendered = rendered_application_rows_at(&application, 80, 18).join("\n");
    let path = std::path::Path::new("src").join("lib.rs");
    let header = format!("⠋ 1 tool · 1 command · 1 edit · {}", path.display());
    assert!(
        rendered.contains(&header),
        "one file change over two files is one edit, named while it runs by its first path as \
         its own row spells it: {rendered}"
    );
}

#[test]
fn a_group_counts_the_members_that_failed_or_were_stopped_whatever_their_kind() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::Command(ActivityStatus::Failed, Some(1)),
            COMPLETED_TOOL_CALL,
            RunEntry::FileChange,
            RunEntry::ToolCall(ActivityStatus::Interrupted),
        ],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose run failed in one kind and was stopped in another");

    let rendered = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        rendered.contains("× 2 tools · 1 command · 1 edit · 1 failed · 1 stopped"),
        "the outcomes trail the kind counts and count across every kind: {rendered}"
    );
}

#[test]
fn a_group_row_too_narrow_for_its_outcomes_keeps_its_kind_counts() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::Command(ActivityStatus::Failed, Some(1)),
            COMPLETED_TOOL_CALL,
            RunEntry::FileChange,
            RunEntry::ToolCall(ActivityStatus::Interrupted),
        ],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose group header outruns a narrow frame");

    let rows = rendered_application_rows_at(&application, 50, 18);
    let header = &rows[rendered_row(&rows, "× 2 tools")];
    assert!(
        header.contains("× 2 tools · 1 command · 1 edit")
            && header.contains('…')
            && !header.contains("1 stopped"),
        "the outcomes trail the kind counts, so they are what a narrow row loses: {header:?}"
    );
}

#[test]
fn shown_reasoning_ends_a_run_of_mixed_work() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            SUCCESSFUL_COMMAND,
            RunEntry::FileChange,
            RunEntry::Reasoning(ReasoningBlock::thought(
                "Weighing options",
                "Weighed the options.",
                4_000,
            )),
            COMPLETED_TOOL_CALL,
            RunEntry::FileChange,
        ],
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose work has reasoning in the middle of it");

    let rows = rendered_application_rows_at(&application, 80, 24);
    let thought = rendered_row(&rows, "Thought: Weighing options");
    assert!(
        rendered_row(&rows, "✓ 1 command · 1 edit") < thought
            && thought < rendered_row(&rows, "✓ 1 tool · 1 edit"),
        "reasoning a reader asked to see never joins a work group, so it splits the run: {}",
        rows.join("\n")
    );
}

#[test]
fn work_of_different_kinds_interleaved_stays_one_group() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            SUCCESSFUL_COMMAND,
            COMPLETED_TOOL_CALL,
            SUCCESSFUL_COMMAND,
            RunEntry::FileChange,
            COMPLETED_TOOL_CALL,
            SUCCESSFUL_COMMAND,
        ],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session interleaving commands, tool calls and a file change");

    let collapsed_rows = rendered_application_rows_at(&application, 80, 24);
    let collapsed = collapsed_rows.join("\n");
    assert_eq!(
        collapsed.matches("✓ 2 tools · 3 commands · 1 edit").count(),
        1,
        "a change of kind does not end the run: {collapsed}"
    );
    assert_eq!(
        collapsed.matches('✓').count(),
        1,
        "the run is the one group and nothing beside it: {collapsed}"
    );

    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "2 tools · 3 commands") as u16,
    )
    .expect("click the collapsed group row");
    let rows = rendered_application_rows_at(&application, 80, 24);
    let members: Vec<usize> = [
        "✓ command 1",
        "✓ tool_1",
        "✓ command 2",
        "✓ Created src/new.rs",
        "✓ tool_2",
        "✓ command 3",
    ]
    .into_iter()
    .map(|member| rendered_row(&rows, member))
    .collect();
    assert!(
        members.is_sorted(),
        "opening the group shows its members in the order they happened, not kind by kind: {}",
        rows.join("\n")
    );
}

#[test]
fn a_failed_tool_call_stays_in_its_run() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
            RunEntry::ToolCall(ActivityStatus::Failed),
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
        ],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose tool call run holds a failure");

    let rendered = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(
        rendered.contains("× 5 tools · 1 failed"),
        "the failure stays in the run, which is one group: {rendered}"
    );
    assert!(!rendered.contains("tool_3"), "{rendered}");
}

#[test]
fn a_running_group_of_tool_calls_settles_in_place() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = live_tool_call_run_snapshot(session_id, workspace.path());
    let running_id = snapshot.activities[2].id();
    let next_revision = SessionRevision(snapshot.revision.0 + 1);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a running tool call after a run");

    let rows = rendered_application_rows_at(&application, 80, 18);
    let rendered = rows.join("\n");
    let header = rendered_row(&rows, "⠋ 3 tools · tool_3 query=3");
    assert!(
        !rendered.contains("tool_1") && !rendered.contains("tool_2"),
        "no member escapes the collapsed group: {rendered}"
    );

    application
        .handle_event(tool_call_settles(
            session_id,
            next_revision,
            running_id,
            ActivityStatus::Completed,
        ))
        .expect("project the tool call completing");

    let after = rendered_application_rows_at(&application, 80, 18);
    assert_eq!(
        rendered_row(&after, "✓ 3 tools"),
        header,
        "the group row stands where it stood while its member ran: {}",
        after.join("\n")
    );
}

#[test]
fn a_running_tool_call_that_fails_is_counted_by_its_group() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = live_tool_call_run_snapshot(session_id, workspace.path());
    let running_id = snapshot.activities[2].id();
    let next_revision = SessionRevision(snapshot.revision.0 + 1);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a running tool call after a run");

    application
        .handle_event(tool_call_settles(
            session_id,
            next_revision,
            running_id,
            ActivityStatus::Failed,
        ))
        .expect("project the tool call failing");

    let rendered = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        rendered.contains("× 3 tools · 1 failed"),
        "a failure stays in the group and is counted there: {rendered}"
    );
    assert!(!rendered.contains("tool_3"), "{rendered}");
}

#[test]
fn opening_a_tool_call_group_reveals_each_member_in_its_own_fold() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
        ],
    );
    set_tool_call_output(&mut snapshot, "tool_2", numbered_output(12));
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a run of completed tool calls");
    let collapsed_rows = rendered_application_rows_at(&application, 80, 36);

    left_click_at(
        &mut application,
        rendered_row(&collapsed_rows, "3 tools") as u16,
    )
    .expect("click the collapsed group row");

    let rows = rendered_application_rows_at(&application, 80, 36);
    let rendered = rows.join("\n");
    let header = rendered_row(&rows, "✓ 3 tools");
    for member in ["✓ tool_1 query=1", "✓ tool_2 query=2", "✓ tool_3 query=3"] {
        let row = rendered_row(&rows, member);
        assert!(
            row > header && rows[row].starts_with(&format!("      {member}")),
            "members render indented beneath the header, but {member:?} did not: {rendered}"
        );
    }
    assert!(
        !rendered.contains("output line") && !rendered.contains("result of tool"),
        "a member opens in its own fold, which starts folded to its single row: {rendered}"
    );

    left_click_at(&mut application, rendered_row(&rows, "✓ tool_2") as u16)
        .expect("open one member's Peek");
    let peek_rows = rendered_application_rows_at(&application, 80, 36);
    let peek = peek_rows.join("\n");
    assert!(
        peek.contains("… +6 lines")
            && peek.contains("output line 12")
            && !peek.contains("output line 6"),
        "the member opens to its Peek, as a standalone tool call does: {peek}"
    );
    assert!(
        peek.contains("✓ 3 tools") && !peek.contains("result of tool"),
        "a member's fold leaves the group and its siblings as they were: {peek}"
    );

    left_click_at(
        &mut application,
        rendered_row(&peek_rows, "… +6 lines") as u16,
    )
    .expect("open the member's fold the rest of the way");
    let unfolded = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        unfolded.contains("output line 6") && !unfolded.contains("… +"),
        "the fold marker opens the member the rest of the way: {unfolded}"
    );

    let unfolded_rows = rendered_application_rows_at(&application, 80, 36);
    left_click_at(
        &mut application,
        rendered_row(&unfolded_rows, "3 tools") as u16,
    )
    .expect("collapse the group from its header");
    let recollapsed = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        recollapsed.contains("✓ 3 tools") && !recollapsed.contains("tool_2"),
        "the header folds the group back to its single row: {recollapsed}"
    );
}

#[test]
fn the_group_posture_opens_and_closes_a_group_of_mixed_work() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
        ],
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a group of commands and tool calls");

    press_leader_chord(&mut application, 'g');
    let rows = rendered_application_rows_at(&application, 80, 36);
    let expanded = rows.join("\n");
    for member in ["✓ command 1", "✓ command 2", "✓ tool_1", "✓ tool_2"] {
        assert!(
            rows.iter()
                .any(|row| row.starts_with(&format!("      {member}"))),
            "the expanded posture opens every group onto its members, missing {member:?}: \
             {expanded}"
        );
    }
    assert!(
        expanded.contains("✓ 2 tools · 2 commands"),
        "the header stays to fold back from: {expanded}"
    );

    press_leader_chord(&mut application, 'g');
    let collapsed = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        collapsed.contains("✓ 2 tools · 2 commands")
            && !collapsed.contains("command 1")
            && !collapsed.contains("tool_1"),
        "flipping back collapses the group over both kinds of member: {collapsed}"
    );
}

/// Effective settings whose only departure from the built-in defaults is
/// whether a Transcript shows Tool Calls at all.
fn settings_with_tool_calls(visibility: ToolCallVisibility) -> EffectiveSettings {
    EffectiveSettings {
        transcript: TranscriptSettings {
            tool_call_visibility: visibility,
            ..TranscriptSettings::default()
        },
        ..EffectiveSettings::default()
    }
}

#[test]
fn hidden_tool_calls_neither_join_nor_break_the_runs_around_them_nor_leave_a_gap() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let mut hiding_them = settings_with_tool_calls(ToolCallVisibility::Hidden);
    hiding_them.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    let mut without_them = EffectiveSettings::default();
    without_them.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    let pinned = [
        "transcript.reasoningVisibility",
        "transcript.toolCallVisibility",
    ];
    let reading = ReasoningBlock::thought("Reading", "Read the plan.", 300);
    let weighing = ReasoningBlock::thought("Weighing", "Weighed it.", 400);
    let cases: [(&[RunEntry], &[RunEntry], &str); 3] = [
        (
            &[
                RunEntry::UserMessage("Run the workflow"),
                SUCCESSFUL_COMMAND,
                COMPLETED_TOOL_CALL,
                COMPLETED_TOOL_CALL,
                SUCCESSFUL_COMMAND,
                RunEntry::AgentMessage("The workflow is green."),
            ],
            &[
                RunEntry::UserMessage("Run the workflow"),
                SUCCESSFUL_COMMAND,
                SUCCESSFUL_COMMAND,
                RunEntry::AgentMessage("The workflow is green."),
            ],
            "✓ 2 commands",
        ),
        (
            &[
                RunEntry::UserMessage("Think it through"),
                RunEntry::Reasoning(reading),
                COMPLETED_TOOL_CALL,
                RunEntry::Reasoning(weighing),
                RunEntry::AgentMessage("Thought it through."),
            ],
            &[
                RunEntry::UserMessage("Think it through"),
                RunEntry::Reasoning(reading),
                RunEntry::Reasoning(weighing),
                RunEntry::AgentMessage("Thought it through."),
            ],
            "· 2 steps · 700ms",
        ),
        (
            &[
                RunEntry::UserMessage("Look it up"),
                COMPLETED_TOOL_CALL,
                RunEntry::ToolCall(ActivityStatus::Failed),
                RunEntry::ToolCall(ActivityStatus::Active),
                RunEntry::AgentMessage("Found it."),
            ],
            &[
                RunEntry::UserMessage("Look it up"),
                RunEntry::AgentMessage("Found it."),
            ],
            "Found it.",
        ),
    ];
    for (with_tool_calls, without_tool_calls, visible) in cases {
        let hiding = session_opened_under(
            workspace.path(),
            hiding_them.clone(),
            &pinned,
            command_run_snapshot(session_id, workspace.path(), with_tool_calls),
        );
        let rows = rendered_application_rows_at(&hiding, 80, 24);
        let rendered = rows.join("\n");
        assert!(
            rendered.contains(visible),
            "hidden tool calls neither join nor end the run around them: {rendered}"
        );
        assert!(
            !rendered.contains("tool_") && !rendered.contains("Used "),
            "a hidden tool call draws nothing, in a group or out of one: {rendered}"
        );
        let without = session_opened_under(
            workspace.path(),
            without_them.clone(),
            &["transcript.reasoningVisibility"],
            command_run_snapshot(session_id, workspace.path(), without_tool_calls),
        );
        assert_eq!(
            rows,
            rendered_application_rows_at(&without, 80, 24),
            "a transcript with tool calls hidden reads exactly as it would had they never \
             happened, down to the rows of air between its entries"
        );
    }
}

#[test]
fn tool_calls_are_shown_by_default_and_the_setting_hides_and_restores_them() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Look it up"),
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
            RunEntry::ToolCall(ActivityStatus::Failed),
            RunEntry::AgentMessage("Found it."),
        ],
    );
    let mut application = session_opened_under(
        workspace.path(),
        EffectiveSettings::default(),
        &[],
        snapshot,
    );
    let shown = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(
        shown.contains("× 3 tools · 1 failed"),
        "the built-in default draws every tool call: {shown}"
    );

    deliver_settings(
        &mut application,
        settings_with_tool_calls(ToolCallVisibility::Hidden),
        &["transcript.toolCallVisibility"],
    );
    let hidden = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(
        !hidden.contains("Used ") && !hidden.contains("tool_"),
        "hiding tool calls reaches the view the reader already has open: {hidden}"
    );
    for kept in ["Look it up", "Found it."] {
        assert!(
            hidden.contains(kept),
            "the rest of the transcript still renders, but {kept:?} is missing: {hidden}"
        );
    }

    deliver_settings(&mut application, EffectiveSettings::default(), &[]);
    let restored = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert_eq!(
        restored, shown,
        "unpinning the setting brings back every tool call, which stayed stored all along"
    );
}

#[test]
fn a_turn_whose_only_work_was_hidden_tool_calls_shows_no_trace_of_them() {
    let workspace = workspace_dir();
    let hiding = |mut snapshot: shaman::protocol::SessionSnapshot, settled: bool| {
        if settled {
            snapshot.session.status = SessionStatus::Idle;
            snapshot.turns[0].status = TurnStatus::Completed;
        }
        session_opened_under(
            workspace.path(),
            settings_with_tool_calls(ToolCallVisibility::Hidden),
            &["transcript.toolCallVisibility"],
            snapshot,
        )
    };

    let only_tools = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Look it up"),
            COMPLETED_TOOL_CALL,
            COMPLETED_TOOL_CALL,
            RunEntry::AgentMessage("Found it."),
        ],
    );
    let settled = hiding(only_tools, true);
    let rows = rendered_application_rows_at(&settled, 80, 24).join("\n");
    assert!(
        !rows.contains("Worked"),
        "a turn fold covering only work the reader hid has nothing left to disclose, \
         so no marker stands for it: {rows}"
    );
    for kept in ["Look it up", "Found it."] {
        assert!(
            rows.contains(kept),
            "the turn's prompt and its answer still render, but {kept:?} is missing: {rows}"
        );
    }

    let tools_and_commands = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Run the workflow"),
            COMPLETED_TOOL_CALL,
            SUCCESSFUL_COMMAND,
            RunEntry::AgentMessage("The workflow is green."),
        ],
    );
    assert!(
        rendered_application_rows_at(&hiding(tools_and_commands, true), 80, 24)
            .join("\n")
            .contains("Worked"),
        "a turn that did anything else still marks how it settled"
    );

    let mut still_running = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Look it up"),
            COMPLETED_TOOL_CALL,
            RunEntry::ToolCall(ActivityStatus::Active),
        ],
    );
    still_running.session.working_since = Some(SessionTimestamp::now());
    let rows = rendered_application_rows_at(&hiding(still_running, false), 80, 24).join("\n");
    assert!(
        rows.contains("Look it up") && rows.contains("Working ("),
        "a turn busy only with hidden tool calls still reads as working: {rows}"
    );
    assert!(
        !rows.contains("tool_"),
        "and draws none of the tool calls it is busy with: {rows}"
    );
}

/// The run of described thinking every Reasoning Group test starts from:
/// three titled sections whose durations sum to a span the humanizer reports
/// in minutes, so a marker that summed them wrongly reads wrongly.
const INSPECTING: ReasoningBlock =
    ReasoningBlock::thought("Inspecting the seam", "Read the projection.", 30_000);
const WEIGHING: ReasoningBlock =
    ReasoningBlock::thought("Weighing the options", "Weighed the options.", 2_000);
const SETTLING: ReasoningBlock =
    ReasoningBlock::thought("Settling on the plan", "Settled on the plan.", 40_000);

const REASONING_RUN: [RunEntry; 3] = [
    RunEntry::Reasoning(INSPECTING),
    RunEntry::Reasoning(WEIGHING),
    RunEntry::Reasoning(SETTLING),
];

/// The prose the run's members hold, read off the members themselves so a
/// test asserting it is hidden cannot drift from what they carry.
const REASONING_RUN_PROSE: [&str; 3] = [INSPECTING.content, WEIGHING.content, SETTLING.content];

/// The shape a Reasoning run has mid-Turn: two settled sections and a third
/// still streaming, inside a Session and Turn still marked Active. The settled
/// members are short-titled so a live row's held title is assertable against
/// the section it was held from.
fn live_reasoning_run_snapshot(
    session_id: SessionId,
    workspace: &std::path::Path,
    streaming: ReasoningBlock,
) -> shaman::protocol::SessionSnapshot {
    let mut snapshot = command_run_snapshot(
        session_id,
        workspace,
        &[
            RunEntry::Reasoning(ReasoningBlock::thought("Reading", "Read the plan.", 300)),
            RunEntry::Reasoning(ReasoningBlock::thought("Weighing", "Weighed it.", 400)),
            RunEntry::Reasoning(streaming),
        ],
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    snapshot
}

#[test]
fn hidden_reasoning_leaves_a_live_run_nothing_to_stream_into() {
    let workspace = workspace_dir();
    let snapshot = live_reasoning_run_snapshot(
        SessionId::new(),
        workspace.path(),
        ReasoningBlock::streaming("Settling on the plan", "Still weighing it."),
    );
    let application = session_opened_under(
        workspace.path(),
        settings_with_reasoning(ReasoningVisibility::Hidden),
        &["transcript.reasoningVisibility"],
        snapshot,
    );

    let rendered = rendered_application_rows_at(&application, 80, 24).join("\n");
    for absent in [
        "Thinking",
        "Thought",
        "Settling on the plan",
        "Still weighing it.",
    ] {
        assert!(
            !rendered.contains(absent),
            "a group forming live has nothing to form from once reasoning is hidden, \
             but {absent:?} rendered: {rendered}"
        );
    }
}

#[test]
fn a_run_of_settled_reasoning_blocks_collapses_to_one_thought_row() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(SessionId::new(), workspace.path(), &REASONING_RUN);
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session with a run of settled Reasoning blocks");

    let buffer = rendered_application_buffer(&application, 80, 18);
    let rows = buffer_rows(&buffer);
    let rendered = rows.join("\n");

    assert_eq!(
        rows[rendered_row(&rows, "Thought")].trim_end(),
        "    ✓ Thought: Settling on the plan · 3 steps · 1m 12s",
        "a run of three settled Reasoning blocks is one row headed by the latest \
         member's title, counting its members and summing their durations: {rendered}"
    );
    assert_eq!(
        rendered.matches("Thought").count(),
        1,
        "the run reads as one row, not one row per member: {rendered}"
    );
    for hidden in ["Inspecting the seam", "Weighing the options"] {
        assert!(
            !rendered.contains(hidden),
            "a collapsed Group shows only the latest member's title, but {hidden:?} \
             rendered: {rendered}"
        );
    }
    for hidden in REASONING_RUN_PROSE {
        assert!(
            !rendered.contains(hidden),
            "a collapsed Group hides its members' prose, but {hidden:?} rendered: {rendered}"
        );
    }
    let affordance = text_cell(&buffer, "3 steps");
    assert_eq!(
        affordance.fg, PANDA.primary,
        "the step count is the expand affordance, styled action-primary"
    );
}

#[test]
fn a_reasoning_group_marker_drops_the_description_when_its_latest_member_has_none() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::Reasoning(ReasoningBlock::thought(
                "Inspecting the seam",
                "Read the projection.",
                30_000,
            )),
            RunEntry::Reasoning(ReasoningBlock::untitled("Kept reading.", 2_000)),
        ],
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose latest reasoning block was never titled");

    let rows = rendered_application_rows_at(&application, 80, 18);

    assert_eq!(
        rows[rendered_row(&rows, "Thought")].trim_end(),
        "    ✓ Thought · 2 steps · 32s",
        "the marker says where the thinking ended up, so an untitled latest member \
         leaves it with no description to give: {}",
        rows.join("\n")
    );
}

#[test]
fn a_run_of_one_visible_reasoning_block_keeps_the_presentation_it_has_alone() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::Reasoning(ReasoningBlock::thought(
            "Inspecting the seam",
            "Read the projection.",
            4_000,
        ))],
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with one settled reasoning block");

    let rows = rendered_application_rows_at(&application, 80, 18);

    assert_eq!(
        rows[rendered_row(&rows, "Thought")].trim_end(),
        "    ✓ Thought: Inspecting the seam · 4s · +1 lines",
        "a lone block keeps its own header-and-fold row, counting the lines it hides \
         rather than steps it does not have: {}",
        rows.join("\n")
    );
}

#[test]
fn clicking_a_reasoning_group_opens_onto_every_members_prose_and_folds_back() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(SessionId::new(), workspace.path(), &REASONING_RUN);
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session with a run of settled Reasoning blocks");

    let collapsed = rendered_application_rows_at(&application, 80, 24);
    left_click_at(&mut application, rendered_row(&collapsed, "Thought") as u16)
        .expect("expand the Reasoning Group");

    let buffer = rendered_application_buffer(&application, 80, 24);
    let expanded_rows = buffer_rows(&buffer);
    let expanded = expanded_rows.join("\n");
    let header = rendered_row(&expanded_rows, "Thought");
    assert_eq!(
        expanded_rows[header..header + 9]
            .iter()
            .map(|row| row.trim_end())
            .collect::<Vec<_>>(),
        [
            "    ✓ Thought: Settling on the plan · 3 steps · 1m 12s",
            "      Inspecting the seam",
            "      Read the projection.",
            "",
            "      Weighing the options",
            "      Weighed the options.",
            "",
            "      Settling on the plan",
            "      Settled on the plan.",
        ],
        "expanding opens straight onto every member's prose in the order it happened, \
         each section under the title that heads it, below the header the Group \
         re-collapses from: {expanded}"
    );
    for heading in ["Inspecting the seam", "Weighing the options"] {
        let cell = text_cell(&buffer, heading);
        assert!(
            cell.modifier.contains(Modifier::BOLD),
            "each member's title heads its own section in bold, but {heading:?} did not: \
             {expanded}"
        );
    }

    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "Thought") as u16,
    )
    .expect("fold the Reasoning Group back");

    let refolded = rendered_application_rows_at(&application, 80, 24);
    assert_eq!(
        refolded, collapsed,
        "folding back returns the Transcript to the single marker it opened from"
    );
}

#[test]
fn clicking_an_expanded_reasoning_groups_prose_leaves_it_open() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(SessionId::new(), workspace.path(), &REASONING_RUN);
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with a run of settled reasoning blocks");

    let collapsed = rendered_application_rows_at(&application, 80, 24);
    left_click_at(&mut application, rendered_row(&collapsed, "Thought") as u16)
        .expect("expand the reasoning group");
    let expanded = rendered_application_rows_at(&application, 80, 24);
    left_click_at(
        &mut application,
        rendered_row(&expanded, "Read the projection.") as u16,
    )
    .expect("click the revealed prose");

    assert_eq!(
        rendered_application_rows_at(&application, 80, 24),
        expanded,
        "revealed prose is reading surface, not an affordance: only the header folds \
         the group back"
    );
}

#[test]
fn a_reasoning_groups_marker_speaks_for_a_member_stopped_before_its_latest() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::Reasoning(ReasoningBlock::thought("Reading", "Read the plan.", 300)),
            RunEntry::Reasoning(ReasoningBlock::interrupted("Got halfway.")),
            RunEntry::Reasoning(ReasoningBlock::thought("Settling", "Settled on it.", 400)),
        ],
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session whose Reasoning run holds a stopped block");

    let buffer = rendered_application_buffer(&application, 80, 24);
    let rows = buffer_rows(&buffer);
    assert_eq!(
        rows[rendered_row(&rows, "Thought")].trim_end(),
        "    × Thought: Settling · 3 steps · 1 stopped · 700ms",
        "the row still says where the run arrived, and counts the block cut short on the way"
    );
    assert_eq!(
        text_cell(&buffer, "×").fg,
        PANDA.warning,
        "a stop wears the warning ×, however the latest member settled"
    );
}

#[test]
fn a_lone_reasoning_block_opens_and_closes_with_its_group() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::Reasoning(ReasoningBlock::thought(
            "Reading",
            "Read the plan.",
            300,
        ))],
    );
    let mut settings = settings_with_groups(GroupPosture::Expanded);
    settings.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    let mut application = session_opened_under(
        workspace.path(),
        settings,
        &["transcript.groups", "transcript.reasoningVisibility"],
        snapshot,
    );

    let expanded = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        expanded.contains("✓ Thought: Reading · 300ms") && expanded.contains("Read the plan."),
        "a group of one opens with the view's group posture, reading as the lone block: \
         {expanded}"
    );

    press_leader_chord(&mut application, 'g');
    let collapsed = rendered_application_rows_at(&application, 80, 18).join("\n");
    assert!(
        collapsed.contains("✓ Thought: Reading · 300ms · +1 lines")
            && !collapsed.contains("Read the plan."),
        "the groups toggle folds it back to the lone block's single row: {collapsed}"
    );
}

#[test]
fn an_interrupted_reasoning_block_stays_in_its_run_and_the_group_reads_as_interrupted() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::Reasoning(ReasoningBlock::thought("Reading", "Read the plan.", 300)),
            RunEntry::Reasoning(ReasoningBlock::thought("Weighing", "Weighed it.", 400)),
            RunEntry::Reasoning(ReasoningBlock::interrupted("Got halfway.")),
        ],
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose reasoning run an interrupt cut short");

    let rows = rendered_application_rows_at(&application, 80, 24);
    let rendered = rows.join("\n");
    assert_eq!(
        rows[rendered_row(&rows, "Thinking interrupted")].trim_end(),
        "    × Thinking interrupted · 3 steps · 1 stopped · 700ms",
        "the interrupted block stays in its run, and the run reads as cut short: {rendered}"
    );
    assert!(
        !rendered.contains("Thought"),
        "no member stands outside the group: {rendered}"
    );
}

#[test]
fn an_empty_reasoning_block_neither_joins_a_reasoning_group_nor_counts_toward_it() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::Reasoning(ReasoningBlock::thought("Reading", "Read the plan.", 300)),
            RunEntry::Reasoning(ReasoningBlock::EMPTY),
            RunEntry::Reasoning(ReasoningBlock::thought("Settling", "Settled on it.", 400)),
        ],
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session whose Reasoning run is interleaved with an empty block");

    let rows = rendered_application_rows_at(&application, 80, 18);

    assert_eq!(
        rows[rendered_row(&rows, "Thought")].trim_end(),
        "    ✓ Thought: Settling · 2 steps · 700ms",
        "an invisible block neither ends the run nor counts toward the step count or \
         the duration the marker sums: {}",
        rows.join("\n")
    );
}

#[test]
fn every_other_visible_entry_kind_ends_a_reasoning_run() {
    let workspace = workspace_dir();
    let breakers: [(RunEntry, &str); 7] = [
        (
            RunEntry::AgentMessage("A breaking message"),
            "A breaking message",
        ),
        (
            RunEntry::UserMessage("A breaking user message"),
            "A breaking user message",
        ),
        (SUCCESSFUL_COMMAND, "✓ 1 command"),
        (RunEntry::ToolCall(ActivityStatus::Completed), "✓ 1 tool"),
        (RunEntry::FileChange, "✓ 1 edit"),
        (
            RunEntry::Status("Agent Selection changed"),
            "Agent Selection changed",
        ),
        (RunEntry::Error("Provider failed"), "Error: Provider failed"),
    ];
    for (breaker, visible) in breakers {
        let snapshot = command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[
                RunEntry::Reasoning(ReasoningBlock::thought("Reading", "Read the plan.", 300)),
                RunEntry::Reasoning(ReasoningBlock::thought("Weighing", "Weighed it.", 400)),
                breaker,
                RunEntry::Reasoning(ReasoningBlock::thought("Retrying", "Read it again.", 300)),
                RunEntry::Reasoning(ReasoningBlock::thought("Settling", "Settled on it.", 400)),
            ],
        );
        let mut application = client_showing_reasoning(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach a Session with a broken Reasoning run");

        let rows = rendered_application_rows_at(&application, 80, 24);
        let rendered = rows.join("\n");
        assert_eq!(
            rendered.matches("· 2 steps · 700ms").count(),
            2,
            "{visible:?} splits the run into two Groups: {rendered}"
        );
        let breaker_row = rendered_row(&rows, visible);
        assert!(
            rendered_row(&rows, "Thought: Weighing") < breaker_row
                && rows[breaker_row + 1..]
                    .iter()
                    .any(|row| row.contains("Thought: Settling")),
            "presentation order is preserved: {rendered}"
        );
    }
}

#[test]
fn a_reasoning_group_whose_members_were_never_timed_reports_no_duration() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::Reasoning(ReasoningBlock::untimed("Reading", "Read the plan.")),
            RunEntry::Reasoning(ReasoningBlock::untimed("Settling", "Settled on it.")),
        ],
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session whose Reasoning blocks predate recorded durations");

    let rows = rendered_application_rows_at(&application, 80, 18);

    assert_eq!(
        rows[rendered_row(&rows, "Thought")].trim_end(),
        "    ✓ Thought: Settling · 2 steps",
        "a run with no durations to sum states none, exactly as a lone block \
         without one does: {}",
        rows.join("\n")
    );
}

#[test]
fn an_expanded_reasoning_group_marks_the_member_whose_prose_the_cap_cut_short() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::Reasoning(ReasoningBlock::thought("Reading", "Read the plan.", 300).capped()),
            RunEntry::Reasoning(ReasoningBlock::thought("Settling", "Settled on it.", 400)),
        ],
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session whose first Reasoning block the cap cut short");

    let collapsed = rendered_application_rows_at(&application, 80, 18);
    left_click_at(&mut application, rendered_row(&collapsed, "Thought") as u16)
        .expect("expand the Reasoning Group");

    let rows = rendered_application_rows_at(&application, 80, 18);
    let header = rendered_row(&rows, "Thought");
    assert_eq!(
        rows[header..header + 6]
            .iter()
            .map(|row| row.trim_end())
            .collect::<Vec<_>>(),
        [
            "    ✓ Thought: Settling · 2 steps · 700ms",
            "      Reading",
            "      Read the plan.",
            "      [Reasoning truncated]",
            "",
            "      Settling",
        ],
        "a member the cap cut short ends in the marker that says so, inside the \
         Group as it does outside one: {}",
        rows.join("\n")
    );
}

#[test]
fn a_streaming_reasoning_block_joins_the_group_as_its_live_thinking_row() {
    let workspace = workspace_dir();
    let snapshot = live_reasoning_run_snapshot(
        SessionId::new(),
        workspace.path(),
        ReasoningBlock::streaming("Settling", "Settling on it."),
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session still thinking after a settled run");

    let rows = rendered_application_rows_at(&application, 80, 18);
    let rendered = rows.join("\n");

    assert_eq!(
        rows[rendered_row(&rows, "Thinking")].trim_end(),
        "    ⠋ Thinking: Settling",
        "a block belongs to its Group from the moment it starts, so the run stands \
         as one live row naming what it is thinking about: {rendered}"
    );
    assert!(
        !rendered.contains("Thought"),
        "the run has not settled, so no row in it speaks of thinking that finished: \
         {rendered}"
    );
    for hidden in ["Read the plan.", "Weighed it.", "Settling on it."] {
        assert!(
            !rendered.contains(hidden),
            "streaming Reasoning prose is hidden until the reader asks for it, but \
             {hidden:?} rendered: {rendered}"
        );
    }
}

#[test]
fn a_live_reasoning_row_holds_its_last_title_while_an_untitled_section_streams() {
    let workspace = workspace_dir();
    let snapshot = live_reasoning_run_snapshot(
        SessionId::new(),
        workspace.path(),
        ReasoningBlock::streaming_untitled("Still going."),
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose streaming section the provider has not headed");

    let rows = rendered_application_rows_at(&application, 80, 18);

    assert_eq!(
        rows[rendered_row(&rows, "Thinking")].trim_end(),
        "    ⠋ Thinking: Weighing",
        "a live row names the most recent topic it knows, so an unheaded section \
         streams under the title before it rather than under none: {}",
        rows.join("\n")
    );
}

#[test]
fn clicking_the_live_reasoning_row_reveals_the_streaming_prose_and_hides_it_again() {
    let workspace = workspace_dir();
    let snapshot = live_reasoning_run_snapshot(
        SessionId::new(),
        workspace.path(),
        ReasoningBlock::streaming("Settling", "Settling on it."),
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session still thinking after a settled run");

    let collapsed = rendered_application_rows_at(&application, 80, 24);
    left_click_at(
        &mut application,
        rendered_row(&collapsed, "Thinking") as u16,
    )
    .expect("open the live Reasoning row");

    let expanded_rows = rendered_application_rows_at(&application, 80, 24);
    let header = rendered_row(&expanded_rows, "Thinking");
    assert_eq!(
        expanded_rows[header..header + 9]
            .iter()
            .map(|row| row.trim_end())
            .collect::<Vec<_>>(),
        [
            "    ⠋ Thinking: Settling",
            "      Reading",
            "      Read the plan.",
            "",
            "      Weighing",
            "      Weighed it.",
            "",
            "      Settling",
            "      Settling on it.",
        ],
        "a reader who asks watches the prose stream under the live row, sections and \
         all: {}",
        expanded_rows.join("\n")
    );

    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "Thinking") as u16,
    )
    .expect("hide the streaming prose again");

    assert_eq!(
        rendered_application_rows_at(&application, 80, 24),
        collapsed,
        "clicking the live row again returns it to the single line it opened from"
    );
}

#[test]
fn a_live_reasoning_group_settles_into_its_thought_row_without_moving() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = live_reasoning_run_snapshot(
        session_id,
        workspace.path(),
        ReasoningBlock::streaming("Settling", "Settling on it."),
    );
    let streaming_id = snapshot.activities[2].id();
    let next_revision = SessionRevision(snapshot.revision.0 + 1);
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session still thinking after a settled run");

    let before = rendered_application_rows_at(&application, 80, 18);
    let row = rendered_row(&before, "Thinking");
    assert_eq!(
        before[row].trim_end(),
        "    ⠋ Thinking: Settling",
        "the run is live in place while its latest member streams: {}",
        before.join("\n")
    );

    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: next_revision,
                changes: vec![SessionChange::ReasoningStatusChanged {
                    activity_id: streaming_id,
                    status: ActivityStatus::Completed,
                    duration_ms: Some(600),
                }],
            },
        )))
        .expect("project the Reasoning block settling");

    let after = rendered_application_rows_at(&application, 80, 18);
    assert_eq!(
        after[row].trim_end(),
        "    ✓ Thought: Settling · 3 steps · 1s",
        "the same row flips to its settled form where it stood, counting every member \
         and summing what they each spent: {}",
        after.join("\n")
    );
    assert!(
        !after.join("\n").contains("Thinking"),
        "the settled run left no live row behind: {}",
        after.join("\n")
    );
}

#[test]
fn an_interrupted_streaming_block_stays_in_the_group_it_was_living_in() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = live_reasoning_run_snapshot(
        session_id,
        workspace.path(),
        ReasoningBlock::streaming("Settling", "Settling on it."),
    );
    let streaming_id = snapshot.activities[2].id();
    let next_revision = SessionRevision(snapshot.revision.0 + 1);
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session still thinking after a settled run");
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: next_revision,
                changes: vec![SessionChange::ReasoningStatusChanged {
                    activity_id: streaming_id,
                    status: ActivityStatus::Failed,
                    duration_ms: None,
                }],
            },
        )))
        .expect("project the Reasoning block being cut off");

    let rows = rendered_application_rows_at(&application, 80, 18);
    let rendered = rows.join("\n");

    assert_eq!(
        rows[rendered_row(&rows, "Thinking interrupted")].trim_end(),
        "    × Thinking interrupted: Settling · 3 steps · 1 failed · 700ms",
        "the block that was cut off stays in the Group it was living in, which now \
         reads as interrupted where it stood: {rendered}"
    );
    assert!(
        !rendered.contains("Thought"),
        "no member leaves the Group: {rendered}"
    );
}

#[test]
fn interrupting_a_turn_keeps_the_live_reasoning_row_the_reader_had_opened() {
    let workspace = workspace_dir();
    let session_id = SessionId::new();
    let snapshot = live_reasoning_run_snapshot(
        session_id,
        workspace.path(),
        ReasoningBlock::streaming("Settling", "Settling on it."),
    );
    let streaming_id = snapshot.activities[2].id();
    let interrupted_turn = snapshot.turns[0].id;
    let revision = snapshot.revision;
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a Session still thinking after a settled run");

    let collapsed = rendered_application_rows_at(&application, 80, 40);
    left_click_at(
        &mut application,
        rendered_row(&collapsed, "Thinking") as u16,
    )
    .expect("open the live Reasoning row to watch the prose stream");
    for _ in 0..2 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )))
            .expect("request and confirm the interrupt");
    }
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id,
                revision: SessionRevision(revision.0 + 1),
                changes: vec![
                    SessionChange::ReasoningStatusChanged {
                        activity_id: streaming_id,
                        status: ActivityStatus::Failed,
                        duration_ms: None,
                    },
                    SessionChange::TurnStatusChanged {
                        turn_id: interrupted_turn,
                        status: TurnStatus::Interrupted,
                        settled_at: None,
                    },
                ],
            },
        )))
        .expect("settle the cut-off block and the Turn it belonged to");

    let rendered = rendered_application_rows_at(&application, 80, 40).join("\n");

    for kept in ["Read the plan.", "Weighed it."] {
        assert!(
            rendered.contains(kept),
            "the reader opened the live row and the interrupt must not close over what \
             they were reading, but {kept:?} went with it: {rendered}"
        );
    }
    assert!(
        rendered.contains("× Thinking interrupted: Settling")
            && rendered.contains("Settling on it."),
        "and the block the interrupt cut short stays in the open Group, heading it and \
         showing the prose it got as far as: {rendered}"
    );
}

#[test]
fn a_turn_fold_reveals_its_reasoning_group_in_the_state_the_reader_left_it() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Explain the transcript"),
            REASONING_RUN[0],
            REASONING_RUN[1],
            REASONING_RUN[2],
            RunEntry::AgentMessage("It is the history of a session."),
        ],
    );
    snapshot.session.status = SessionStatus::Idle;
    snapshot.turns[0].status = TurnStatus::Completed;
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose settled turn only ever thought");

    let folded = rendered_application_rows_at(&application, 80, 24);
    assert!(
        !folded.join("\n").contains("Thought"),
        "the turn fold hides the reasoning group it stands for: {}",
        folded.join("\n")
    );

    let toggle_turn = |application: &mut Application| {
        let rows = rendered_application_rows_at(application, 80, 24);
        left_click_at(application, rendered_row(&rows, "Worked") as u16)
            .expect("toggle the turn fold");
    };

    toggle_turn(&mut application);
    let opened = rendered_application_rows_at(&application, 80, 24);
    assert!(
        opened.join("\n").contains("3 steps")
            && !opened.join("\n").contains("Read the projection."),
        "expanding the turn reveals the group collapsed, so opening a turn spills no \
         thinking prose: {}",
        opened.join("\n")
    );

    left_click_at(&mut application, rendered_row(&opened, "Thought") as u16)
        .expect("expand the reasoning group inside the opened turn");
    let group_expanded = rendered_application_rows_at(&application, 80, 24);
    assert!(
        group_expanded.join("\n").contains("Read the projection."),
        "the group opens onto its members' prose: {}",
        group_expanded.join("\n")
    );

    toggle_turn(&mut application);
    toggle_turn(&mut application);
    assert_eq!(
        rendered_application_rows_at(&application, 80, 24),
        group_expanded,
        "expanding a turn again reveals its group in whatever state the reader left it"
    );
}

#[test]
fn a_settled_turn_renders_as_one_marker_between_its_prompt_and_its_answer() {
    let workspace = workspace_dir();
    let snapshot = settled_turn_session(
        workspace.path(),
        "Run the workflow",
        "The workflow is green.",
    );
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose turn has settled");

    let rows = rendered_application_rows_at(&application, 80, 24).join("\n");

    assert!(
        rows.contains("✓ Worked"),
        "a settled turn stands as its marker: {rows}"
    );
    for hidden in ["2 commands", "command 1", "Thought"] {
        assert!(
            !rows.contains(hidden),
            "the turn fold hides the work it stands for, but {hidden:?} rendered: {rows}"
        );
    }
    for kept in ["Run the workflow", "The workflow is green."] {
        assert!(
            rows.contains(kept),
            "the turn's prompt and its answer stay outside the fold, but {kept:?} is missing: \
             {rows}"
        );
    }
}

/// A Session whose Turn settled after doing work worth folding away: the
/// fixture every Turn Fold interaction test drives.
fn settled_turn_session(
    workspace: &std::path::Path,
    prompt: &'static str,
    answer: &'static str,
) -> shaman::protocol::SessionSnapshot {
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace,
        &[
            RunEntry::UserMessage(prompt),
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            RunEntry::Reasoning(ReasoningBlock::thought(
                "Reading the workflow",
                "Weighed the options.",
                4_000,
            )),
            RunEntry::AgentMessage(answer),
        ],
    );
    // The reader has stopped watching: the Turn settled and the Session went
    // back to idle.
    snapshot.session.status = SessionStatus::Idle;
    snapshot.turns[0].status = TurnStatus::Completed;
    snapshot
}

#[test]
fn a_settled_turn_fold_marker_renders_duration_without_tokens_or_cost() {
    let workspace = workspace_dir();
    let mut snapshot = settled_turn_session(
        workspace.path(),
        "Measure the workflow",
        "The workflow is measured.",
    );
    snapshot.turns[0].started_at = Some(SessionTimestamp(1_755_000_000_000));
    snapshot.turns[0].settled_at = Some(SessionTimestamp(1_755_000_012_000));
    let mut duration_only = connected_application(workspace.path());
    duration_only
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach a settled turn without usage");
    let duration_only_rows = rendered_application_rows_at(&duration_only, 80, 24).join("\n");
    assert!(
        duration_only_rows.contains("✓ Worked for 12s"),
        "a turn without usage retains its duration marker: {duration_only_rows}"
    );
    assert!(!duration_only_rows.contains("tokens"));

    snapshot.turns[0].usage = Some(Usage {
        fresh_input_tokens: Some(1_200),
        cache_read_tokens: Some(8_000),
        cache_write_tokens: Some(400),
        output_tokens: Some(900),
        reasoning_tokens: Some(2_100),
        native_meter: NativeMeter::from_units(3.25),
    });
    snapshot.turns[0].cost = Cost::from_usd(0.03);
    snapshot.turns[0].cost_basis = Some(CostBasis::Reported);
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a measured settled turn");

    let rows = rendered_application_rows_at(&application, 80, 24).join("\n");

    assert!(
        rows.contains("✓ Worked for 12s"),
        "the marker retains the turn duration when usage is known: {rows}"
    );
    assert!(
        !rows.contains("tokens"),
        "token counts stay out of the fold marker: {rows}"
    );
    let marker = rows
        .lines()
        .find(|line| line.contains("✓ Worked"))
        .expect("settled turn fold marker");
    assert_eq!(marker.trim(), "✓ Worked for 12s");
    assert!(
        !rows.contains("3.25"),
        "the provider-native premium-request meter has no turn fold surface: {rows}"
    );
}

/// Appends a second settled Turn to `snapshot`, so a test can watch what one
/// Turn Fold does to the Turns around it.
fn append_settled_turn(
    snapshot: &mut shaman::protocol::SessionSnapshot,
    prompt: &str,
    reasoning: &str,
    answer: &str,
) {
    let turn_id = TurnId::new();
    snapshot.turns.push(Turn {
        id: turn_id,
        prompt_id: Some(PromptId::new()),
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Completed,
        started_at: None,
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    });
    for (role, content) in [(MessageRole::User, prompt), (MessageRole::Agent, answer)] {
        let message = Message {
            id: MessageId::new(),
            turn_id,
            role,
            status: MessageStatus::Completed,
            content: content.to_owned(),
            model: None,
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
        };
        if message.role == MessageRole::Agent {
            let activity = Activity::Reasoning {
                id: ActivityId::new(),
                turn_id,
                status: ActivityStatus::Completed,
                title: Some(reasoning.to_owned()),
                content: "Weighed the options.".to_owned(),
                content_truncated: false,
                duration_ms: None,
            };
            snapshot.transcript.push(TranscriptItem::Activity {
                activity_id: activity.id(),
            });
            snapshot.activities.push(activity);
        }
        snapshot.transcript.push(TranscriptItem::Message {
            message_id: message.id,
        });
        snapshot.messages.push(message);
    }
}

#[test]
fn a_settled_turn_whose_only_work_was_empty_reasoning_shows_no_marker() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Explain the transcript"),
            RunEntry::Reasoning(ReasoningBlock::EMPTY),
            RunEntry::AgentMessage("It is the history of a session."),
        ],
    );
    snapshot.session.status = SessionStatus::Idle;
    snapshot.turns[0].status = TurnStatus::Completed;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose settled turn only ever thought emptily");

    let rows = rendered_application_rows_at(&application, 80, 24).join("\n");

    assert!(
        !rows.contains("Worked"),
        "a turn fold covering only invisible work has nothing to disclose, so no marker \
         stands for it: {rows}"
    );
    for kept in ["Explain the transcript", "It is the history of a session."] {
        assert!(
            rows.contains(kept),
            "the turn's prompt and its answer still render, but {kept:?} is missing: {rows}"
        );
    }
}

#[test]
fn a_settled_turn_whose_only_work_was_an_empty_file_change_shows_no_marker() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Change the file"),
            RunEntry::FileChange,
            RunEntry::AgentMessage("There was nothing to change."),
        ],
    );
    snapshot.session.status = SessionStatus::Idle;
    snapshot.turns[0].status = TurnStatus::Completed;
    let Activity::FileChange { changes, .. } = &mut snapshot.activities[0] else {
        panic!("the fixture carries a file change");
    };
    changes.clear();
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose settled turn changed no files");

    let rows = rendered_application_rows_at(&application, 80, 24).join("\n");

    assert!(
        !rows.contains("Worked"),
        "a turn fold covering an empty file change has nothing to disclose, so no marker \
         stands for it: {rows}"
    );
    for kept in ["Change the file", "There was nothing to change."] {
        assert!(
            rows.contains(kept),
            "the turn's prompt and answer still render, but {kept:?} is missing: {rows}"
        );
    }
}

#[test]
fn a_settled_turn_loses_its_marker_only_when_hidden_reasoning_was_all_it_did() {
    let workspace = workspace_dir();
    let settled_turn_of = |entries: &[RunEntry]| {
        let mut snapshot = command_run_snapshot(SessionId::new(), workspace.path(), entries);
        snapshot.session.status = SessionStatus::Idle;
        snapshot.turns[0].status = TurnStatus::Completed;
        session_opened_under(
            workspace.path(),
            settings_with_reasoning(ReasoningVisibility::Hidden),
            &["transcript.reasoningVisibility"],
            snapshot,
        )
    };

    let only_thinking = settled_turn_of(&[
        RunEntry::UserMessage("Explain the transcript"),
        RunEntry::Reasoning(ReasoningBlock::thought(
            "Reading the projection",
            "It walks the transcript twice.",
            72_000,
        )),
        RunEntry::AgentMessage("It is the history of a session."),
    ]);
    let rows = rendered_application_rows_at(&only_thinking, 80, 24).join("\n");
    assert!(
        !rows.contains("Worked"),
        "a turn fold covering only work the reader hid has nothing left to disclose, \
         so no marker stands for it: {rows}"
    );
    for kept in ["Explain the transcript", "It is the history of a session."] {
        assert!(
            rows.contains(kept),
            "the turn's prompt and its answer still render, but {kept:?} is missing: {rows}"
        );
    }

    let thinking_and_working = settled_turn_of(&[
        RunEntry::UserMessage("Run the workflow"),
        RunEntry::Reasoning(ReasoningBlock::thought(
            "Reading the projection",
            "It walks the transcript twice.",
            72_000,
        )),
        SUCCESSFUL_COMMAND,
        RunEntry::AgentMessage("The workflow is green."),
    ]);
    assert!(
        rendered_application_rows_at(&thinking_and_working, 80, 24)
            .join("\n")
            .contains("Worked"),
        "a turn that did anything else still marks how it settled and how long it took"
    );
}

#[test]
fn a_compaction_stays_outside_its_folded_turn() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Run the workflow"),
            SUCCESSFUL_COMMAND,
            RunEntry::Compaction,
            SUCCESSFUL_COMMAND,
            RunEntry::AgentMessage("The workflow is green."),
        ],
    );
    snapshot.session.status = SessionStatus::Idle;
    snapshot.turns[0].status = TurnStatus::Completed;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a settled turn that compacted");

    let rows = rendered_application_rows_at(&application, 80, 24);
    let text = rows.join("\n");
    assert!(
        !text.contains("1 command"),
        "the turn fold hides the work around the compaction: {text}"
    );
    let order = [
        "Run the workflow",
        "✓ Worked",
        "✓ Compacted context · 182K → 31K (automatic)",
        "The workflow is green.",
    ]
    .map(|needle| rendered_row(&rows, needle));
    assert!(
        order.is_sorted(),
        "the compaction stands outside the fold, where the agent's memory changed, between the \
         marker standing for the work and the answer: {text}"
    );
}

#[test]
fn the_turn_a_compaction_request_began_shows_its_one_row_under_its_turn_fold() {
    let workspace = workspace_dir();
    for (turn_status, status, before_tokens, after_tokens, error, row, color) in [
        (
            TurnStatus::Completed,
            ActivityStatus::Completed,
            Some(182_000),
            Some(31_000),
            None,
            "✓ Compacted context · 182K → 31K",
            PANDA.muted,
        ),
        (
            TurnStatus::Failed,
            ActivityStatus::Failed,
            Some(182_000),
            None,
            Some("No messages to compact"),
            "× Compaction failed: No messages to compact",
            PANDA.error,
        ),
        // Interrupted, it left the context as it was: it measured nothing,
        // and wears the face a stop does rather than a failure's.
        (
            TurnStatus::Interrupted,
            ActivityStatus::Interrupted,
            None,
            None,
            None,
            "× Compaction stopped",
            PANDA.warning,
        ),
    ] {
        let mut snapshot = failed_session_snapshot(
            SessionId::new(),
            PromptId::new(),
            "Map the parser",
            workspace.path(),
        );
        let turn = Turn {
            status: turn_status,
            started_at: Some(SessionTimestamp(1_755_000_000_000)),
            settled_at: Some(SessionTimestamp(1_755_000_012_000)),
            ..Turn::requested_compaction(None, shaman::protocol::CompactionRequest::Manual)
        };
        let compaction = ActivityId::new();
        snapshot.activities.push(Activity::Compaction {
            id: compaction,
            turn_id: turn.id,
            status,
            trigger: CompactionTrigger::Manual,
            instructions: None,
            before_tokens,
            after_tokens,
            error: error.map(ToOwned::to_owned),
            summary: None,
            summary_truncated: false,
        });
        snapshot.turns.push(turn);
        snapshot.transcript.push(TranscriptItem::Activity {
            activity_id: compaction,
        });
        let mut application = connected_application(workspace.path());
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("attach a session whose last turn compacted on request");

        let buffer = rendered_application_buffer(&application, 80, 24);
        let text = buffer_rows(&buffer).join("\n");
        assert!(
            text.contains(row),
            "the turn's one row stands outside its fold, with no message opening it: {text}"
        );
        assert_eq!(
            text_cell(&buffer, row).fg,
            color,
            "the {status:?} compaction's marker is drawn in its outcome's style: {text}"
        );
        assert!(
            !text.contains("(automatic)"),
            "a compaction asked for is no automatic one: {text}"
        );
    }
}

#[test]
fn clicking_a_turn_fold_marker_opens_the_turn_and_folds_it_back() {
    let workspace = workspace_dir();
    let snapshot = settled_turn_session(
        workspace.path(),
        "Run the workflow",
        "The workflow is green.",
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose turn has settled");
    let folded_rows = rendered_application_rows_at(&application, 80, 24);

    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ Worked") as u16,
    )
    .expect("click the turn fold marker");

    let expanded_rows = rendered_application_rows_at(&application, 80, 24);
    let expanded = expanded_rows.join("\n");
    for revealed in ["2 commands", "Reading the workflow"] {
        assert!(
            expanded.contains(revealed),
            "clicking the marker reveals the work the turn fold hid, but {revealed:?} is \
             missing: {expanded}"
        );
    }
    assert!(
        expanded.contains("✓ Worked"),
        "the marker stays as the row the turn folds back from: {expanded}"
    );
    assert_eq!(
        rendered_row(&expanded_rows, "✓ Worked"),
        rendered_row(&folded_rows, "✓ Worked"),
        "the turn's entries open below the marker, so the row the reader clicked stays put"
    );

    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "The workflow is green.") as u16,
    )
    .expect("click the transcript's output body");

    assert_eq!(
        rendered_application_rows_at(&application, 80, 24),
        expanded_rows,
        "clicking transcript body text changes nothing"
    );

    left_click_at(
        &mut application,
        rendered_row(&expanded_rows, "✓ Worked") as u16,
    )
    .expect("click the turn fold marker again");

    let refolded = rendered_application_rows_at(&application, 80, 24).join("\n");
    for hidden in ["2 commands", "Reading the workflow"] {
        assert!(
            !refolded.contains(hidden),
            "clicking the marker again folds the turn back, but {hidden:?} rendered: {refolded}"
        );
    }
    assert!(
        refolded.contains("✓ Worked") && refolded.contains("The workflow is green."),
        "the folded turn is its marker and its answer again: {refolded}"
    );
}

#[test]
fn toggling_the_turn_posture_flips_every_turn_fold_and_clears_per_turn_overrides() {
    let workspace = workspace_dir();
    let mut snapshot = settled_turn_session(
        workspace.path(),
        "Run the workflow",
        "The workflow is green.",
    );
    append_settled_turn(
        &mut snapshot,
        "Now ship it",
        "Checking the release notes",
        "Shipped.",
    );
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session with two settled turns");
    let folded_rows = rendered_application_rows_at(&application, 80, 36);
    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ Worked") as u16,
    )
    .expect("expand the first turn by hand");

    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::TranscriptTurnsToggle,
        )))
        .expect("open every turn fold");

    let expanded = rendered_application_rows_at(&application, 80, 36).join("\n");
    for revealed in [
        "2 commands",
        "Reading the workflow",
        "Checking the release notes",
    ] {
        assert!(
            expanded.contains(revealed),
            "the expanded posture opens every turn fold, but {revealed:?} is missing: {expanded}"
        );
    }

    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::TranscriptTurnsToggle,
        )))
        .expect("fold every turn fold");

    let refolded = rendered_application_rows_at(&application, 80, 36).join("\n");
    for hidden in [
        "2 commands",
        "Reading the workflow",
        "Checking the release notes",
    ] {
        assert!(
            !refolded.contains(hidden),
            "flipping back folds even the turn the reader expanded by hand, but {hidden:?} \
             rendered: {refolded}"
        );
    }
    assert_eq!(
        refolded.matches("✓ Worked").count(),
        2,
        "both turns stand as their markers again: {refolded}"
    );
}

/// The Session update a newer Turn beginning delivers: the Prompt that opened
/// it, the Turn it opened, and the user Message that Turn starts from — the
/// run a client actually reads a Turn starting from.
fn newer_turn_begins(
    session_id: SessionId,
    revision: SessionRevision,
    prompt: &str,
) -> ApplicationEvent {
    let prompt_id = PromptId::new();
    let turn_id = TurnId::new();
    ApplicationEvent::Session(SessionEvent::Updated(SessionUpdate {
        session_id,
        revision,
        changes: vec![
            SessionChange::PromptAdded {
                prompt: Prompt {
                    id: prompt_id,
                    text: prompt.to_owned(),
                    delivery: PromptDelivery::Queue,
                    admission_order: PromptOrder(2),
                    status: PromptStatus::Delivered,
                    withdrawal: None,
                    taken: None,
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
                    content: prompt.to_owned(),
                    pictures: Vec::new(),
                    truncated: false,
                    model: None,
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                    author: None,
                },
            },
        ],
    }))
}

#[test]
fn interrupting_a_turn_holds_its_fold_open_until_a_newer_turn_begins() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Run the workflow"),
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            RunEntry::Reasoning(ReasoningBlock::thought(
                "Reading the workflow",
                "Weighed the options.",
                4_000,
            )),
            RunEntry::AgentMessage("Two suites in, still going."),
        ],
    );
    let session_id = snapshot.session.id;
    let interrupted_turn = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, interrupted_turn);
    let revision = snapshot.revision;
    let mut application = client_showing_reasoning(workspace.path());
    // A second client watching the same Session, so the test reads what the
    // interrupt does to the reader who asked for it and what it does to a view
    // that did not.
    let mut observer = client_showing_reasoning(workspace.path());
    for client in [&mut application, &mut observer] {
        client
            .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
            .expect("attach a session whose turn the reader is watching");
    }

    for _ in 0..2 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )))
            .expect("request and confirm the interrupt");
    }
    let settle = || {
        ApplicationEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id,
            revision: SessionRevision(revision.0 + 1),
            changes: vec![SessionChange::TurnStatusChanged {
                turn_id: interrupted_turn,
                status: TurnStatus::Interrupted,
                settled_at: None,
            }],
        }))
    };
    for client in [&mut application, &mut observer] {
        client
            .handle_event(settle())
            .expect("settle the interrupted turn for both clients");
    }

    let observed = rendered_application_rows_at(&observer, 80, 40).join("\n");
    assert!(
        observed.contains("× Stopped") && !observed.contains("Reading the workflow"),
        "the auto-expand is view state of the client that interrupted, so a fresh view of the \
         session reads the turn as its marker: {observed}"
    );
    let interrupted = rendered_application_rows_at(&application, 80, 40).join("\n");
    assert!(
        interrupted.contains("× Stopped"),
        "the interrupted turn marks how it settled: {interrupted}"
    );
    for kept in ["2 commands", "Reading the workflow"] {
        assert!(
            interrupted.contains(kept),
            "interrupting the turn holds its fold open so the reader keeps their place, but \
             {kept:?} is missing: {interrupted}"
        );
    }

    application
        .handle_event(newer_turn_begins(
            session_id,
            SessionRevision(revision.0 + 2),
            "Now ship it",
        ))
        .expect("begin a newer turn");

    let moved_on = rendered_application_rows_at(&application, 80, 40).join("\n");
    for hidden in ["2 commands", "Reading the workflow"] {
        assert!(
            !moved_on.contains(hidden),
            "a newer turn re-folds the turn the interrupt opened, but {hidden:?} rendered: \
             {moved_on}"
        );
    }
    assert!(
        moved_on.contains("× Stopped") && moved_on.contains("Run the workflow"),
        "the re-folded turn is its marker and its prompt again: {moved_on}"
    );
}

#[test]
fn a_queued_prompt_starting_in_the_settle_commit_refolds_the_interrupted_turn_at_once() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::UserMessage("Run the workflow"),
            SUCCESSFUL_COMMAND,
            SUCCESSFUL_COMMAND,
            RunEntry::Reasoning(ReasoningBlock::thought(
                "Reading the workflow",
                "Weighed the options.",
                4_000,
            )),
            RunEntry::AgentMessage("Two suites in, still going."),
        ],
    );
    let session_id = snapshot.session.id;
    let interrupted_turn = snapshot.turns[0].id;
    set_turn_in_flight(&mut snapshot, interrupted_turn);
    let revision = snapshot.revision;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose turn the reader is watching");

    for _ in 0..2 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )))
            .expect("request and confirm the interrupt");
    }
    // The server settles an interrupted Turn and starts the queued Prompt's
    // Turn in one commit, so the reader's next Turn begins in the very update
    // that settles the one they stopped.
    let ApplicationEvent::Session(SessionEvent::Updated(next_turn)) = newer_turn_begins(
        session_id,
        SessionRevision(revision.0 + 1),
        "Ship it anyway",
    ) else {
        unreachable!("a newer turn arrives as a session update");
    };
    let mut changes = vec![SessionChange::TurnStatusChanged {
        turn_id: interrupted_turn,
        status: TurnStatus::Interrupted,
        settled_at: None,
    }];
    changes.extend(next_turn.changes);
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                changes,
                ..next_turn
            },
        )))
        .expect("settle the interrupted turn and start the queued prompt's turn together");

    let rendered = rendered_application_rows_at(&application, 80, 40).join("\n");
    assert!(
        rendered.contains("× Stopped") && rendered.contains("Ship it anyway"),
        "the stopped turn stands as its marker above the turn that displaced it: {rendered}"
    );
    for hidden in ["2 commands", "Reading the workflow"] {
        assert!(
            !rendered.contains(hidden),
            "the reader's own queued prompt is the newer turn that re-folds the one they \
             stopped, so the interrupt's expansion never outlives the settle, but {hidden:?} \
             rendered: {rendered}"
        );
    }
}

#[test]
fn a_newer_turn_refolds_the_turn_the_reader_expanded_by_hand() {
    let workspace = workspace_dir();
    let snapshot = settled_turn_session(
        workspace.path(),
        "Run the workflow",
        "The workflow is green.",
    );
    let session_id = snapshot.session.id;
    let revision = snapshot.revision;
    let mut application = client_showing_reasoning(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session whose turn has settled");
    let folded_rows = rendered_application_rows_at(&application, 80, 36);
    left_click_at(
        &mut application,
        rendered_row(&folded_rows, "✓ Worked") as u16,
    )
    .expect("expand the settled turn by hand");
    assert!(
        rendered_application_rows_at(&application, 80, 36)
            .join("\n")
            .contains("Reading the workflow")
    );

    application
        .handle_event(newer_turn_begins(
            session_id,
            SessionRevision(revision.0 + 1),
            "Now ship it",
        ))
        .expect("begin a newer turn");

    let moved_on = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        !moved_on.contains("Reading the workflow"),
        "a turn fold's expansion lasts only until the reader moves on, unlike a per-entry \
         fold's sticky override: {moved_on}"
    );
    assert!(
        moved_on.contains("✓ Worked"),
        "the re-folded turn stands as its marker again: {moved_on}"
    );
}

#[test]
fn the_transcript_keeps_a_row_of_air_above_the_composer() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let (session_id, _) =
        crate::tui_rendering::support::enter_session(&mut application, workspace.path());
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            navigable_session_snapshot(session_id, workspace.path(), 8),
        )))
        .expect("attach a transcript longer than the viewport");

    let rows = rendered_application_rows_at(&application, 80, 15);

    let composer_top = rendered_row(&rows, "┌");
    let gap = composer_top
        .checked_sub(1)
        .expect("the composer is not the first row");
    assert!(
        rows[gap].trim().is_empty(),
        "the transcript keeps a row of air above the composer, but row {gap} reads {:?}\nframe:\n{}",
        rows[gap],
        rows.join("\n")
    );
}

#[test]
fn the_transcript_keeps_its_margin_when_a_pending_panel_docks_below_it() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let (session_id, _) =
        crate::tui_rendering::support::enter_session(&mut application, workspace.path());
    let mut snapshot = navigable_session_snapshot(session_id, workspace.path(), 8);
    snapshot.session.status = SessionStatus::Active;
    snapshot.prompts.push(Prompt {
        id: PromptId::new(),
        text: "Run this later".to_owned(),
        delivery: PromptDelivery::Queue,
        admission_order: PromptOrder(99),
        status: PromptStatus::Pending,
        withdrawal: None,
        taken: None,
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        author: None,
        refused_in: None,
    });
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(snapshot)))
        .expect("attach a long transcript with a queued prompt");

    let rows = rendered_application_rows_at(&application, 80, 20);

    let pending_top = rendered_row(&rows, "Pending ·");
    let margin = pending_top
        .checked_sub(1)
        .expect("the pending panel is not the first row");
    assert!(
        rows[margin].trim().is_empty(),
        "the margin belongs to the transcript, so it stays under the last entry whatever docks \
         below it, but row {margin} reads {:?}\nframe:\n{}",
        rows[margin],
        rows.join("\n")
    );
}

#[test]
fn transcript_selection_unwraps_text_and_persists_after_copy() {
    use crossterm::event::MouseButton;
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    pin_release_copy(&mut application);
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    snapshot
        .messages
        .iter_mut()
        .find(|m| m.role == MessageRole::Agent)
        .unwrap()
        .content = "Alpha bravo charlie delta echo foxtrot golf hotel   ".into();
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 32, 24);
    let start = text_position(&buffer, "Alpha");
    let end = text_position(&buffer, "hotel");
    let mouse = |kind, (x, y)| {
        InputEvent::Mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        })
    };
    application
        .handle_terminal_event(mouse(MouseEventKind::Down(MouseButton::Left), start))
        .unwrap();
    application
        .handle_terminal_event(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            (end.0 + 10, end.1),
        ))
        .unwrap();
    let selected = rendered_application_buffer(&application, 32, 24);
    assert!(selected[start].modifier.contains(Modifier::REVERSED));
    let transition = application
        .handle_terminal_event(mouse(
            MouseEventKind::Up(MouseButton::Left),
            (end.0 + 10, end.1),
        ))
        .unwrap();
    assert!(
        matches!(transition, ApplicationTransition::CopyToClipboard(ref text)
        if text.text == "Alpha bravo charlie delta echo foxtrot golf hotel"),
        "{transition:?}"
    );
    assert!(
        rendered_application_buffer(&application, 32, 24)[start]
            .modifier
            .contains(Modifier::REVERSED)
    );
}

fn selection_mouse(kind: MouseEventKind, position: (u16, u16)) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind,
        column: position.0,
        row: position.1,
        modifiers: KeyModifiers::NONE,
    })
}

fn select_transcript_payload(
    application: &mut Application,
    start: (u16, u16),
    end: (u16, u16),
) -> shaman::tui::ClipboardContent {
    use crossterm::event::MouseButton;
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Down(MouseButton::Left),
            start,
        ))
        .unwrap();
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Drag(MouseButton::Left),
            end,
        ))
        .unwrap();
    match application
        .handle_terminal_event(selection_mouse(MouseEventKind::Up(MouseButton::Left), end))
        .unwrap()
    {
        ApplicationTransition::CopyToClipboard(text) => text,
        other => panic!("expected copy, got {other:?}"),
    }
}

fn select_transcript(application: &mut Application, start: (u16, u16), end: (u16, u16)) -> String {
    select_transcript_payload(application, start, end).text
}

#[test]
fn a_word_from_any_block_copies_as_the_word_alone() {
    let workspace = workspace_dir();
    for (source, word) in [
        ("Run `word` now", "word"),
        ("A **word** here", "word"),
        ("# Word", "Word"),
        ("- first\n- word", "word"),
        ("> word", "word"),
        ("| a | b |\n| - | - |\n| one | word |", "word"),
        ("```rust\nlet word = 1;\n```", "word"),
        ("Set foo_bar here", "foo_bar"),
    ] {
        let mut application = connected_application(workspace.path());
        pin_release_copy(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                SessionId::new(),
                workspace.path(),
                &[RunEntry::AgentMessage(source)],
            )))
            .unwrap();
        let buffer = rendered_application_buffer(&application, 80, 24);
        let start = text_position(&buffer, word);
        assert_eq!(
            select_transcript_payload(
                &mut application,
                start,
                (start.0 + word.len() as u16 - 1, start.1)
            ),
            shaman::tui::ClipboardContent::from(word),
            "{source}"
        );
    }
}

#[test]
fn a_selection_across_messages_offers_visible_words_and_their_formatting() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[
                RunEntry::AgentMessage("Run `first` now"),
                RunEntry::AgentMessage("Then **second** word"),
            ],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "Run first");
    let end = text_position(&buffer, "second word");
    let content = select_transcript_payload(&mut application, start, (end.0 + 10, end.1));
    assert_eq!(content.text, "Run first now\n\nThen second word");
    let html = content
        .html
        .expect("formatting crosses to rich destinations");
    assert!(html.contains("<code>first</code>"), "{html}");
    assert!(html.contains("<strong>second</strong>"), "{html}");
}

#[test]
fn the_plain_text_setting_decides_what_a_table_offers_a_text_only_paste() {
    let workspace = workspace_dir();
    let source = "| a | b |\n| - | - |\n| one | two |";
    let html = "<table><thead><tr><th>a</th><th>b</th></tr></thead><tbody>\n<tr><td>one</td><td>two</td></tr>\n</tbody></table>\n";
    for (plain_text, text) in [
        (
            shaman::protocol::TextSelectionPlainText::Visible,
            "a\tb\none\ttwo",
        ),
        (
            shaman::protocol::TextSelectionPlainText::Markdown,
            "| a | b |\n| --- | --- |\n| one | two |",
        ),
    ] {
        let mut application = connected_application(workspace.path());
        let mut settings = EffectiveSettings::default();
        settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
        settings.text_selection.plain_text = plain_text;
        deliver_settings(
            &mut application,
            settings,
            &["textSelection.copy", "textSelection.plainText"],
        );
        application
            .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                SessionId::new(),
                workspace.path(),
                &[RunEntry::AgentMessage(source)],
            )))
            .unwrap();
        let buffer = rendered_application_buffer(&application, 80, 24);
        let start = text_position(&buffer, "a ");
        let end = text_position(&buffer, "two");
        assert_eq!(
            select_transcript_payload(&mut application, start, (end.0 + 2, end.1)),
            shaman::tui::ClipboardContent {
                text: text.into(),
                html: Some(html.into()),
            }
        );
    }
}

#[test]
fn markdown_selection_balances_partial_inline_formatting_without_unselected_words() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(
                "Before **bold *chosen words* after** outside",
            )],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "chosen words");
    assert_eq!(
        select_transcript_payload(&mut application, start, (start.0 + 18, start.1)),
        shaman::tui::ClipboardContent {
            text: "chosen words after".into(),
            html: Some("<p><strong><em>chosen words</em> after</strong></p>\n".into()),
        }
    );
}

#[test]
fn transcript_selection_copies_source_lines_skipping_chrome_and_keeping_separators() {
    let workspace = workspace_dir();
    for (entries, first, last, expected) in [
        (
            vec![RunEntry::AgentMessage(
                "```rust\nlet answer = 42;   \n\nprintln!(\"界🙂\");\n```",
            )],
            "rust",
            "println!",
            "let answer = 42;\n\nprintln!(\"界🙂\");",
        ),
        (
            vec![RunEntry::Command(ActivityStatus::Completed, Some(0))],
            "command 1",
            "command 1",
            "command 1",
        ),
        (
            vec![
                RunEntry::AgentMessage("First source line"),
                RunEntry::UserMessage("Second source line"),
            ],
            "First source",
            "Second source",
            "First source line\n\nSecond source line",
        ),
    ] {
        let snapshot = command_run_snapshot(SessionId::new(), workspace.path(), &entries);
        let mut application = connected_application(workspace.path());
        pin_release_copy_ungrouped(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .unwrap();
        let buffer = rendered_application_buffer(&application, 60, 24);
        let (x, y) = text_position(&buffer, first);
        let (_, end_y) = text_position(&buffer, last);
        let copied = select_transcript(&mut application, (x.saturating_sub(2), y), (58, end_y));
        assert_eq!(copied, expected);
    }
}

#[test]
fn transcript_selection_survives_typing_and_clears_on_press_escape_resize_and_session_switch() {
    use crossterm::event::MouseButton;
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::AgentMessage("Selected words")],
    );
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .unwrap();
    for action in 0..4 {
        let buffer = rendered_application_buffer(&application, 60, 24);
        let start = text_position(&buffer, "Selected words");
        assert_eq!(
            select_transcript(&mut application, start, (start.0 + 13, start.1)),
            "Selected words"
        );
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
            )))
            .unwrap();
        assert!(
            rendered_application_buffer(&application, 60, 24)[start]
                .modifier
                .contains(Modifier::REVERSED)
        );
        let transition = match action {
            0 => application.handle_terminal_event(selection_mouse(
                MouseEventKind::Down(MouseButton::Left),
                (0, 0),
            )),
            1 => application.handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            ))),
            2 => application.handle_terminal_event(InputEvent::Resize(61, 24)),
            _ => application.handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                SessionId::new(),
                workspace.path(),
                &[RunEntry::AgentMessage("Selected words")],
            ))),
        }
        .unwrap();
        assert!(
            action == 3 || matches!(transition, ApplicationTransition::Continue),
            "{transition:?}"
        );
        assert!(
            !rendered_application_buffer(&application, 60, 24)[start]
                .modifier
                .contains(Modifier::REVERSED)
        );
    }
}

#[test]
fn transcript_selection_clears_when_streaming_reprojects_but_survives_a_pure_append() {
    let workspace = workspace_dir();
    for streaming in [false, true] {
        let mut snapshot = command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage("Selected words")],
        );
        snapshot.messages[0].status = MessageStatus::Streaming;
        let mut application = connected_application(workspace.path());
        pin_release_copy(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
            .unwrap();
        let buffer = rendered_application_buffer(&application, 60, 24);
        let start = text_position(&buffer, "Selected words");
        select_transcript(&mut application, start, (start.0 + 13, start.1));
        let change = if streaming {
            SessionChange::MessageContentAppended {
                message_id: snapshot.messages[0].id,
                content: " more words".into(),
            }
        } else {
            let mut message = snapshot.messages[0].clone();
            message.id = MessageId::new();
            message.content = "New message appended".into();
            SessionChange::MessageAdded { message }
        };
        application
            .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
                SessionUpdate {
                    session_id: snapshot.session.id,
                    revision: SessionRevision(snapshot.revision.0 + 1),
                    changes: vec![change],
                },
            )))
            .unwrap();
        let copy = application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::TextSelectionCopy,
            )))
            .unwrap();
        assert_eq!(
            matches!(copy, ApplicationTransition::CopyToClipboard(_)),
            !streaming
        );
        let after = rendered_application_buffer(&application, 60, 24);
        let position = text_position(&after, "Selected words");
        assert_eq!(
            after[position].modifier.contains(Modifier::REVERSED),
            !streaming
        );
    }
}

#[test]
fn transcript_selection_stays_on_text_when_the_wheel_scrolls() {
    use crossterm::event::MouseButton;
    let workspace = workspace_dir();
    let text = (0..35)
        .map(|i| format!("unique row {i:02}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::AgentMessage("placeholder")],
    );
    snapshot.messages[0].content = text;
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 60, 24);
    let start = text_position(&buffer, "unique row 31");
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Down(MouseButton::Left),
            start,
        ))
        .unwrap();
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Drag(MouseButton::Left),
            (start.0 + 12, start.1),
        ))
        .unwrap();
    application
        .handle_terminal_event(selection_mouse(MouseEventKind::ScrollUp, start))
        .unwrap();
    let after = rendered_application_buffer(&application, 60, 24);
    let moved = text_position(&after, "unique row 31");
    assert_ne!(start.1, moved.1);
    assert!(after[moved].modifier.contains(Modifier::REVERSED));
    let copy = application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Up(MouseButton::Left),
            (moved.0 + 12, moved.1),
        ))
        .unwrap();
    assert!(
        matches!(copy, ApplicationTransition::CopyToClipboard(ref text) if text.text == "unique row 31"),
        "{copy:?}"
    );
}

#[test]
fn transcript_selection_joins_an_oversize_split_line() {
    let workspace = workspace_dir();
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::AgentMessage("placeholder")],
    );
    let source = format!("START {} END", "x".repeat(36_000));
    snapshot.messages[0].content = source.clone();
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 32, 1600);
    let start = text_position(&buffer, "START");
    let end = text_position(&buffer, "END");
    assert_eq!(
        select_transcript(&mut application, start, (end.0 + 2, end.1)),
        source
    );
}

#[test]
fn transcript_selection_clamps_to_the_centered_column_and_never_highlights_the_composer_or_sidebar()
{
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::AgentMessage("First line\n\nLast line")],
    );
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 160, 30);
    let start = text_position(&buffer, "First line");
    let end = text_position(&buffer, "Last line");
    // The pointer leaves both the column and the Transcript's vertical extent.
    assert_eq!(
        select_transcript(&mut application, start, (159, 29)),
        "First line\n\nLast line"
    );
    let selected = rendered_application_buffer(&application, 160, 30);
    for y in 0..30 {
        for x in 0..160 {
            if selected[(x, y)].modifier.contains(Modifier::REVERSED)
                && !buffer[(x, y)].modifier.contains(Modifier::REVERSED)
            {
                assert!(y >= start.1 && y <= end.1);
                assert!(x >= start.0 - 2 && x < start.0 - 2 + 80, "{x},{y}");
            }
        }
    }
    // The highlight covers the text a copy would hold and nothing else: the
    // blank row between the lines, the gutter to the left of "Last line", and
    // the empty cells to the right of "First line" all stay as drawn.
    let reversed = |position: (u16, u16)| selected[position].modifier.contains(Modifier::REVERSED);
    for x in 0..160 {
        assert!(!reversed((x, start.1 + 1)), "blank row lit at {x}");
    }
    for x in 0..end.0 {
        assert!(!reversed((x, end.1)), "gutter lit at {x}");
    }
    assert!(!reversed((start.0 + "First line".len() as u16, start.1)));
    assert!(reversed((start.0, start.1)));
    assert!(reversed((start.0 + "First line".len() as u16 - 1, start.1)));
    assert!(reversed((end.0, end.1)));
    assert!(reversed((end.0 + "Last line".len() as u16 - 1, end.1)));
}

#[test]
fn transcript_selection_copies_a_wide_character_once_in_either_direction_and_blank_rows_as_empty_lines()
 {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[
            RunEntry::AgentMessage("A界🙂Z"),
            RunEntry::UserMessage("Last"),
        ],
    );
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 60, 24);
    let start = text_position(&buffer, "A界");
    let last = text_position(&buffer, "Last");
    assert_eq!(
        select_transcript(
            &mut application,
            (start.0 + 1, start.1),
            (start.0 + 2, start.1)
        ),
        "界"
    );
    assert_eq!(
        select_transcript(
            &mut application,
            (start.0 + 4, start.1),
            (start.0 + 1, start.1)
        ),
        "界🙂"
    );
    assert_eq!(
        select_transcript(&mut application, start, (58, last.1 - 1)),
        "A界🙂Z\n"
    );
}

#[test]
fn transcript_selection_clears_when_a_fold_is_toggled() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut application = connected_application(workspace.path());
    pin_release_copy_ungrouped(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 60, 24);
    let start = text_position(&buffer, "cargo test");
    select_transcript(&mut application, start, (start.0 + 9, start.1));
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::TranscriptFoldsToggle,
        )))
        .unwrap();
    let after = rendered_application_buffer(&application, 60, 24);
    assert!(!after[start].modifier.contains(Modifier::REVERSED));
}

#[test]
fn transcript_selection_past_a_wrapped_rows_text_does_not_copy_the_next_rows_character() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::AgentMessage("abcdefghijklmnopqrstuvw界tail")],
    );
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 28, 24);
    let start = text_position(&buffer, "abcdefghijklmnopqrstuvw");
    assert_eq!(
        select_transcript(&mut application, start, (27, start.1)),
        "abcdefghijklmnopqrstuvw"
    );
}

#[test]
fn transcript_selection_drag_returning_to_its_anchor_does_not_select_one_cell_or_click() {
    use crossterm::event::MouseButton;
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::Command(ActivityStatus::Completed, Some(0))],
    );
    let mut application = connected_application(workspace.path());
    pin_release_copy_ungrouped(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let before = rendered_application_buffer(&application, 60, 24);
    let start = text_position(&before, "command 1");
    for (kind, position) in [
        (MouseEventKind::Down(MouseButton::Left), start),
        (
            MouseEventKind::Drag(MouseButton::Left),
            (start.0 + 2, start.1),
        ),
        (MouseEventKind::Drag(MouseButton::Left), start),
        (MouseEventKind::Up(MouseButton::Left), start),
    ] {
        assert_eq!(
            application
                .handle_terminal_event(selection_mouse(kind, position))
                .unwrap(),
            ApplicationTransition::Continue
        );
    }
    assert_eq!(rendered_application_buffer(&application, 60, 24), before);
}

#[test]
fn transcript_selection_highlights_a_wide_glyph_when_dragging_from_its_trailing_cell() {
    let workspace = workspace_dir();
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::AgentMessage("A界🙂Z")],
    );
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let before = rendered_application_buffer(&application, 60, 24);
    let start = text_position(&before, "A界");
    assert_eq!(
        select_transcript(
            &mut application,
            (start.0 + 2, start.1),
            (start.0 + 5, start.1)
        ),
        "界🙂Z"
    );
    let after = rendered_application_buffer(&application, 60, 24);
    assert!(
        after[(start.0 + 1, start.1)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    assert!(!after[start].modifier.contains(Modifier::REVERSED));
}

#[test]
fn transcript_selection_unwraps_user_messages_without_losing_whitespace_or_empty_source_lines() {
    let workspace = workspace_dir();
    let source = "First words                        next words that wrap\n\nLast line   ";
    let snapshot = command_run_snapshot(
        SessionId::new(),
        workspace.path(),
        &[RunEntry::UserMessage(source)],
    );
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 28, 24);
    let start = text_position(&buffer, "First words");
    let end = text_position(&buffer, "Last line");
    assert_eq!(
        select_transcript(&mut application, start, (27, end.1)),
        "First words                        next words that wrap\n\nLast line"
    );
}

#[test]
fn transcript_selection_unwraps_the_visible_tail_of_a_folded_command_line() {
    let workspace = workspace_dir();
    let selected = format!("SELECT {} END", "z".repeat(100));
    let output = format!("{}{}", "x".repeat(500), selected);
    let (snapshot, _) =
        command_activity_session(workspace.path(), ActivityStatus::Completed, &output, false);
    let mut application = connected_application(workspace.path());
    pin_release_copy_ungrouped(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    // Open its Peek, which can start partway through a source line.
    let buffer = rendered_application_buffer(&application, 60, 24);
    let header = text_position(&buffer, "cargo test");
    super::support::click_mouse(
        &mut application,
        MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: header.0,
            row: header.1,
            modifiers: KeyModifiers::NONE,
        },
    )
    .unwrap();
    let buffer = rendered_application_buffer(&application, 60, 24);
    let start = text_position(&buffer, "SELECT");
    let end = text_position(&buffer, "END");
    assert_eq!(
        select_transcript(&mut application, start, (end.0 + 2, end.1)),
        selected
    );
}

#[test]
fn manual_selection_waits_for_copy_and_explicit_copy_clears_in_both_modes() {
    use crossterm::event::MouseButton;
    use shaman::protocol::TextSelectionCopy;
    let workspace = workspace_dir();
    for mode in [TextSelectionCopy::Manual, TextSelectionCopy::Release] {
        for right_click in [false, true] {
            let mut application = connected_application(workspace.path());
            application
                .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                    SessionId::new(),
                    workspace.path(),
                    &[RunEntry::AgentMessage("Selected words")],
                )))
                .unwrap();
            let mut settings = EffectiveSettings::default();
            settings.text_selection.copy = match mode {
                TextSelectionCopy::Manual => TextSelectionCopy::Release,
                TextSelectionCopy::Release => TextSelectionCopy::Manual,
            };
            deliver_settings(&mut application, settings, &["textSelection.copy"]);
            let buffer = rendered_application_buffer(&application, 60, 24);
            let start = text_position(&buffer, "Selected words");
            let end = (start.0 + 13, start.1);
            for (kind, position) in [
                (MouseEventKind::Down(MouseButton::Left), start),
                (MouseEventKind::Drag(MouseButton::Left), end),
            ] {
                application
                    .handle_terminal_event(selection_mouse(kind, position))
                    .unwrap();
            }
            // A settings update during the drag governs this release immediately.
            let mut settings = EffectiveSettings::default();
            settings.text_selection.copy = mode;
            deliver_settings(&mut application, settings, &["textSelection.copy"]);
            let released = application
                .handle_terminal_event(selection_mouse(MouseEventKind::Up(MouseButton::Left), end))
                .unwrap();
            assert_eq!(
                released,
                if mode == TextSelectionCopy::Manual {
                    ApplicationTransition::Continue
                } else {
                    ApplicationTransition::CopyToClipboard("Selected words".into())
                }
            );
            assert!(
                rendered_application_buffer(&application, 60, 24)[start]
                    .modifier
                    .contains(Modifier::REVERSED)
            );
            let event = if right_click {
                selection_mouse(MouseEventKind::Down(MouseButton::Right), (0, 0))
            } else {
                InputEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
            };
            assert_eq!(
                application.handle_terminal_event(event).unwrap(),
                ApplicationTransition::CopyToClipboard("Selected words".into())
            );
            assert!(
                !rendered_application_buffer(&application, 60, 24)[start]
                    .modifier
                    .contains(Modifier::REVERSED)
            );
        }
    }
}

/// Copies on release, offering a text-only paste the selected Markdown.
fn pin_markdown_copy(application: &mut Application) {
    let mut settings = EffectiveSettings::default();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    settings.text_selection.plain_text = shaman::protocol::TextSelectionPlainText::Markdown;
    deliver_settings(
        application,
        settings,
        &["textSelection.copy", "textSelection.plainText"],
    );
}

fn pin_release_copy(application: &mut Application) {
    let mut settings = EffectiveSettings::default();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    deliver_settings(application, settings, &["textSelection.copy"]);
}

/// Pins release-time copying as [`pin_release_copy`] does, with grouping off
/// too, so a selection test reads a lone command's own row rather than the
/// Group of one it would otherwise stand in.
fn pin_release_copy_ungrouped(application: &mut Application) {
    let mut settings = EffectiveSettings::default();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    settings.transcript.groups = GroupPosture::Off;
    deliver_settings(
        application,
        settings,
        &["textSelection.copy", "transcript.groups"],
    );
}

fn edge_drag_application(workspace: &std::path::Path) -> (Application, String) {
    let mut application = connected_application(workspace);
    pin_release_copy(&mut application);
    let lines = (0..60).map(|n| format!("line {n:02}")).collect::<Vec<_>>();
    let text = lines.join("\n");
    let mut snapshot = command_run_snapshot(
        SessionId::new(),
        workspace,
        &[RunEntry::UserMessage("placeholder")],
    );
    snapshot
        .messages
        .iter_mut()
        .find(|m| m.role == MessageRole::User)
        .unwrap()
        .content = text.clone();
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    (application, text)
}

#[test]
fn transcript_edge_drag_scrolls_on_events_and_ticks_and_copies_the_whole_selection() {
    use crossterm::event::MouseButton;
    let workspace = workspace_dir();
    let (mut application, text) = edge_drag_application(workspace.path());
    let buffer = rendered_application_buffer(&application, 80, 20);
    let start = text_position(&buffer, "line 59");
    let top = buffer_rows(&buffer)
        .iter()
        .position(|row| row.contains("line "))
        .unwrap() as u16;
    assert!(top > 0);
    let outside = (start.0, top - 1);
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Down(MouseButton::Left),
            (start.0 + 6, start.1),
        ))
        .unwrap();
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Drag(MouseButton::Left),
            outside,
        ))
        .unwrap();
    assert!(
        application.wants_spinner(),
        "holding above the edge arms presentation ticks"
    );
    let after_drag = rendered_application_buffer(&application, 80, 20);
    assert_ne!(
        buffer_rows(&buffer),
        buffer_rows(&after_drag),
        "the drag itself scrolls one row"
    );
    for _ in 0..80 {
        application
            .handle_event(ApplicationEvent::SpinnerTick)
            .unwrap();
    }
    let selected = rendered_application_buffer(&application, 80, 20);
    let first = text_position(&selected, "line 00");
    assert!(selected[first].modifier.contains(Modifier::REVERSED));
    let transition = application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Up(MouseButton::Left),
            outside,
        ))
        .unwrap();
    assert!(
        matches!(transition, ApplicationTransition::CopyToClipboard(ref copied) if copied.text == text),
        "{transition:?}"
    );
    assert!(
        !application.wants_spinner(),
        "release disarms idle presentation"
    );
    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .unwrap();
    assert_eq!(
        buffer_rows(&selected),
        buffer_rows(&rendered_application_buffer(&application, 80, 20))
    );
}

#[test]
fn transcript_edge_drag_speed_tracks_distance_and_reentry_disarms_ticks() {
    use crossterm::event::MouseButton;
    for distance in [1, 3] {
        let workspace = workspace_dir();
        let (mut application, text) = edge_drag_application(workspace.path());
        rendered_application_buffer(&application, 80, 20);
        for _ in 0..10 {
            application
                .handle_event(ApplicationEvent::Command(CommandId::ScrollTranscriptPageUp))
                .unwrap();
        }
        let buffer = rendered_application_buffer(&application, 80, 20);
        let start = text_position(&buffer, "line 00");
        let rows = buffer_rows(&buffer);
        let bottom = rows
            .iter()
            .rposition(|row| row.contains("┃ line "))
            .unwrap() as u16;
        let last_number = |buffer: &Buffer| -> usize {
            buffer_rows(buffer)
                .iter()
                .filter_map(|row| {
                    row.split_once("line ")
                        .and_then(|(_, tail)| tail.trim().parse().ok())
                })
                .next_back()
                .unwrap()
        };
        let before = last_number(&buffer);
        let outside = (start.0 + 6, bottom + distance);
        application
            .handle_terminal_event(selection_mouse(
                MouseEventKind::Down(MouseButton::Left),
                start,
            ))
            .unwrap();
        application
            .handle_terminal_event(selection_mouse(
                MouseEventKind::Drag(MouseButton::Left),
                outside,
            ))
            .unwrap();
        let selected = rendered_application_buffer(&application, 80, 20);
        assert_eq!(
            last_number(&selected),
            before + 1,
            "every drag event scrolls exactly one row regardless of distance"
        );
        application
            .handle_event(ApplicationEvent::SpinnerTick)
            .unwrap();
        let selected = rendered_application_buffer(&application, 80, 20);
        assert_eq!(
            last_number(&selected),
            before + 1 + usize::from(distance),
            "before {rows:?} after {:?}",
            buffer_rows(&selected)
        );
        let focus = text_position(&selected, &format!("line {:02}", last_number(&selected)));
        assert!(selected[focus].modifier.contains(Modifier::REVERSED));
        application
            .handle_terminal_event(selection_mouse(
                MouseEventKind::Drag(MouseButton::Left),
                (outside.0, bottom),
            ))
            .unwrap();
        assert!(!application.wants_spinner());
        application
            .handle_event(ApplicationEvent::SpinnerTick)
            .unwrap();
        assert_eq!(
            buffer_rows(&selected),
            buffer_rows(&rendered_application_buffer(&application, 80, 20))
        );
        application
            .handle_terminal_event(selection_mouse(
                MouseEventKind::Drag(MouseButton::Left),
                outside,
            ))
            .unwrap();
        assert!(application.wants_spinner());
        for _ in 0..80 {
            application
                .handle_event(ApplicationEvent::SpinnerTick)
                .unwrap();
        }
        let at_end = rendered_application_buffer(&application, 80, 20);
        assert_eq!(last_number(&at_end), 59);
        application
            .handle_event(ApplicationEvent::SpinnerTick)
            .unwrap();
        assert_eq!(
            buffer_rows(&at_end),
            buffer_rows(&rendered_application_buffer(&application, 80, 20))
        );
        let transition = application
            .handle_terminal_event(selection_mouse(
                MouseEventKind::Up(MouseButton::Left),
                outside,
            ))
            .unwrap();
        assert!(
            matches!(transition, ApplicationTransition::CopyToClipboard(ref copied) if copied.text == text),
            "{transition:?}"
        );
        assert!(!application.wants_spinner());
    }
}

#[test]
fn reconnecting_cancels_a_held_transcript_edge_drag() {
    use crossterm::event::MouseButton;
    let workspace = workspace_dir();
    let (mut application, _) = edge_drag_application(workspace.path());
    let buffer = rendered_application_buffer(&application, 80, 20);
    let start = text_position(&buffer, "line 59");
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Down(MouseButton::Left),
            start,
        ))
        .unwrap();
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Drag(MouseButton::Left),
            (start.0, 0),
        ))
        .unwrap();
    assert!(application.wants_spinner());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: Duration::ZERO,
                unreachable: None,
            },
        )))
        .unwrap();
    application
        .handle_event(ApplicationEvent::ReconnectGraceElapsed(
            shaman::protocol::Outlook::Local,
        ))
        .unwrap();
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Up(MouseButton::Left),
            (start.0, 0),
        ))
        .unwrap();
    assert!(
        !application.wants_spinner(),
        "recovery must not retain a held drag behind its overlay"
    );
    let stopped = rendered_application_buffer(&application, 80, 20);
    application
        .handle_event(ApplicationEvent::SpinnerTick)
        .unwrap();
    assert_eq!(
        buffer_rows(&stopped),
        buffer_rows(&rendered_application_buffer(&application, 80, 20))
    );
}

#[test]
fn markdown_selection_keeps_block_structure_and_partial_list_indentation() {
    let workspace = workspace_dir();
    for (source, first, last, last_width, expected, expected_html) in [
        (
            "## Heading\n\nA **bold** and *soft* `value` [link](https://example.test).\n\n> quoted words",
            "Heading",
            "quoted words",
            12,
            "## Heading\n\nA **bold** and *soft* `value` [link](https://example.test).\n\n> quoted words",
            "<h2>Heading</h2>\n<p>A <strong>bold</strong> and <em>soft</em> <code>value</code> <a href=\"https://example.test\">link</a>.</p>\n<blockquote>\n<p>quoted words</p>\n</blockquote>\n",
        ),
        (
            "3. before **chosen words** after\n   - nested *child text*\n4. outside",
            "chosen",
            "child text",
            5,
            "3. **chosen words** after\n   - nested *child*",
            "<ol start=\"3\">\n<li><strong>chosen words</strong> after\n<ul>\n<li>nested <em>child</em></li>\n</ul>\n</li>\n</ol>\n",
        ),
    ] {
        let mut application = connected_application(workspace.path());
        pin_markdown_copy(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                SessionId::new(),
                workspace.path(),
                &[RunEntry::AgentMessage(source)],
            )))
            .unwrap();
        let buffer = rendered_application_buffer(&application, 100, 32);
        let start = text_position(&buffer, first);
        let end = text_position(&buffer, last);
        let content =
            select_transcript_payload(&mut application, start, (end.0 + last_width - 1, end.1));
        assert_eq!(content.text, expected);
        assert_eq!(content.html.as_deref(), Some(expected_html));
    }
}

#[test]
fn markdown_selection_ignores_quote_chrome_across_blocks_and_tables() {
    let workspace = workspace_dir();
    let source = "> first\n>\n> second\n>\n> - alpha\n> - beta\n>\n> | Key | Value |\n> | --- | --- |\n> | one | two |";
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 80, 32);
    let start = text_position(&buffer, "first");
    let end = text_position(&buffer, "two");
    let content = select_transcript_payload(&mut application, start, (end.0 + 2, end.1));

    assert_eq!(content.text, source);
    let html = content.html.expect("Markdown selection carries rich HTML");
    assert!(html.starts_with("<blockquote>\n<p>first</p>"));
    assert!(html.contains("<li>beta</li>"));
    assert!(html.contains("<table><thead>"));
    assert!(html.ends_with("</table>\n</blockquote>\n"));
}

#[test]
fn markdown_selection_preserves_parenthesized_ordinal_shape_and_numbering() {
    let workspace = workspace_dir();
    let source = "9) nine\n10) ten";
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "nine");
    let end = text_position(&buffer, "ten");
    let content = select_transcript_payload(&mut application, start, (end.0 + 2, end.1));

    assert_eq!(content.text, source);
    assert_eq!(
        content.html.as_deref(),
        Some("<ol start=\"9\">\n<li>nine</li>\n<li>ten</li>\n</ol>\n")
    );
}

#[test]
fn markdown_selection_restores_a_heading_nested_in_a_quoted_list() {
    let workspace = workspace_dir();
    let source = "> - ## Title\n\nend";
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "Title");
    let end = text_position(&buffer, "end");
    let content = select_transcript_payload(&mut application, start, (end.0 + 2, end.1));

    assert_eq!(content.text, source);
    let html = content.html.expect("Markdown selection carries rich HTML");
    assert!(html.starts_with("<blockquote>\n<ul>"));
    assert!(html.contains("<h2>Title</h2>"));
    assert!(html.ends_with("</ul>\n</blockquote>\n<p>end</p>\n"));
}

#[test]
fn markdown_selection_round_trips_task_items_and_strikethrough() {
    let workspace = workspace_dir();
    let source = "- [ ] pending\n  - [x] ~~done~~";
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "pending");
    let end = text_position(&buffer, "done");
    let content = select_transcript_payload(&mut application, start, (end.0 + 3, end.1));

    assert_eq!(content.text, source);
    assert_eq!(
        content.html.as_deref(),
        Some(
            "<ul>\n<li><input disabled=\"\" type=\"checkbox\"/>\npending\n<ul>\n<li><input disabled=\"\" type=\"checkbox\" checked=\"\"/>\n<del>done</del></li>\n</ul>\n</li>\n</ul>\n"
        )
    );
}

#[test]
fn markdown_selection_keeps_task_state_from_loose_item_paragraphs() {
    let workspace = workspace_dir();
    let source = "- [x] one\n\n- [ ] two";
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "one");
    let end = text_position(&buffer, "two");
    let content = select_transcript_payload(&mut application, start, (end.0 + 2, end.1));

    assert_eq!(content.text, "- [x] one\n- [ ] two");
    assert_eq!(
        content.html.as_deref(),
        Some(
            "<ul>\n<li><input disabled=\"\" type=\"checkbox\" checked=\"\"/>\none</li>\n<li><input disabled=\"\" type=\"checkbox\"/>\ntwo</li>\n</ul>\n"
        )
    );
}

#[test]
fn markdown_selection_preserves_full_and_partial_standalone_strikethrough() {
    let workspace = workspace_dir();
    for (first, last, last_width, expected, expected_html) in [
        (
            "whole",
            "end",
            3,
            "~~whole strike~~ plain\n\nend",
            "<p><del>whole strike</del> plain</p>\n<p>end</p>\n",
        ),
        (
            "strike",
            "end",
            3,
            "~~strike~~ plain\n\nend",
            "<p><del>strike</del> plain</p>\n<p>end</p>\n",
        ),
    ] {
        let mut application = connected_application(workspace.path());
        pin_markdown_copy(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                SessionId::new(),
                workspace.path(),
                &[RunEntry::AgentMessage("~~whole strike~~ plain\n\nend")],
            )))
            .unwrap();

        let buffer = rendered_application_buffer(&application, 80, 24);
        let start = text_position(&buffer, first);
        let end = text_position(&buffer, last);
        let content =
            select_transcript_payload(&mut application, start, (end.0 + last_width - 1, end.1));

        assert_eq!(content.text, expected);
        assert_eq!(content.html.as_deref(), Some(expected_html));
    }
}

#[test]
fn markdown_selection_keeps_escaped_literal_tildes_literal_in_html() {
    let workspace = workspace_dir();
    let source = "A \\~\\~literal\\~\\~\n\nend";
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "A ~~literal~~");
    let end = text_position(&buffer, "end");
    let content = select_transcript_payload(&mut application, start, (end.0 + 2, end.1));

    assert_eq!(content.text, source);
    assert_eq!(
        content.html.as_deref(),
        Some("<p>A ~~literal~~</p>\n<p>end</p>\n")
    );
}

#[test]
fn markdown_selection_copies_complete_and_partial_pipe_tables() {
    let workspace = workspace_dir();
    let source = "| Name | Value | Empty |\n| :--- | ---: | :---: |\n| **alpha** | `a\\|b` | |\n| beta | left\\|right | |";
    for (first, last, last_width, expected, expected_html) in [
        (
            "Name",
            "left|right",
            14,
            "| Name | Value | Empty |\n| :--- | ---: | :---: |\n| **alpha** | `a\\|b` |  |\n| beta | left\\|right |  |",
            "<table><thead><tr><th style=\"text-align: left\">Name</th><th style=\"text-align: right\">Value</th><th style=\"text-align: center\">Empty</th></tr></thead><tbody>\n<tr><td style=\"text-align: left\"><strong>alpha</strong></td><td style=\"text-align: right\"><code>a|b</code></td><td style=\"text-align: center\"></td></tr>\n<tr><td style=\"text-align: left\">beta</td><td style=\"text-align: right\">left|right</td><td style=\"text-align: center\"></td></tr>\n</tbody></table>\n",
        ),
        (
            "alpha",
            "left|right",
            4,
            "|  |  |  |\n| :--- | ---: | :---: |\n| **alpha** | `a\\|b` |  |\n| beta | left |  |",
            "<table><thead><tr><th style=\"text-align: left\"></th><th style=\"text-align: right\"></th><th style=\"text-align: center\"></th></tr></thead><tbody>\n<tr><td style=\"text-align: left\"><strong>alpha</strong></td><td style=\"text-align: right\"><code>a|b</code></td><td style=\"text-align: center\"></td></tr>\n<tr><td style=\"text-align: left\">beta</td><td style=\"text-align: right\">left</td><td style=\"text-align: center\"></td></tr>\n</tbody></table>\n",
        ),
        (
            "beta",
            "left|right",
            4,
            "|  |  |\n| :--- | ---: |\n| beta | left |",
            "<table><thead><tr><th style=\"text-align: left\"></th><th style=\"text-align: right\"></th></tr></thead><tbody>\n<tr><td style=\"text-align: left\">beta</td><td style=\"text-align: right\">left</td></tr>\n</tbody></table>\n",
        ),
    ] {
        let mut application = connected_application(workspace.path());
        pin_markdown_copy(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                SessionId::new(),
                workspace.path(),
                &[RunEntry::AgentMessage(source)],
            )))
            .unwrap();
        let buffer = rendered_application_buffer(&application, 100, 32);
        let start = text_position(&buffer, first);
        let end = text_position(&buffer, last);
        let content =
            select_transcript_payload(&mut application, start, (end.0 + last_width - 1, end.1));
        assert_eq!(content.text, expected);
        assert_eq!(content.html.as_deref(), Some(expected_html));
    }
}

#[test]
fn markdown_selection_rejoins_a_wrapped_bordered_table_as_pipe_markdown() {
    let workspace = workspace_dir();
    let source =
        "| Name | Value |\n| --- | --- |\n| alpha beta gamma epsilon zeta eta theta | delta |";
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 32, 24);
    let start = text_position(&buffer, "Name");
    let end = text_position(&buffer, "theta");
    let content = select_transcript_payload(&mut application, start, (end.0 + 4, end.1));

    assert_eq!(content.text, source);
    assert_eq!(
        content.html.as_deref(),
        Some(
            "<table><thead><tr><th>Name</th><th>Value</th></tr></thead><tbody>\n<tr><td>alpha beta gamma epsilon zeta eta theta</td><td>delta</td></tr>\n</tbody></table>\n"
        )
    );
}

#[test]
fn markdown_selection_keeps_code_raw_inside_a_block_and_fenced_across_prose() {
    let workspace = workspace_dir();
    let source = "Before **code**\n\n````rust\nlet ticks = \"```\";\nlet 界 = 2;\n````\n\nAfter";
    for (first, last, last_width, expected) in [
        ("ticks", "let 界", 11, "ticks = \"```\";\nlet 界 = 2;"),
        (
            "Before",
            "let 界",
            11,
            "Before **code**\n\n````rust\nlet ticks = \"```\";\nlet 界 = 2;\n````",
        ),
        (
            "ticks",
            "After",
            5,
            "````rust\nticks = \"```\";\nlet 界 = 2;\n````\n\nAfter",
        ),
    ] {
        for reverse in [false, true] {
            let mut application = connected_application(workspace.path());
            pin_markdown_copy(&mut application);
            application
                .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                    SessionId::new(),
                    workspace.path(),
                    &[RunEntry::AgentMessage(source)],
                )))
                .unwrap();
            let buffer = rendered_application_buffer(&application, 60, 32);
            let start = text_position(&buffer, first);
            let end = text_position(&buffer, last);
            let end = (end.0 + last_width - 1, end.1);
            let (start, end) = if reverse { (end, start) } else { (start, end) };
            assert_eq!(select_transcript(&mut application, start, end), expected);
        }
    }
}

#[test]
fn markdown_selection_unwraps_formatted_unicode_across_messages_and_omits_hidden_reasoning() {
    let workspace = workspace_dir();
    let entries = [
        RunEntry::AgentMessage(
            "## First\n\n**one two three four five six seven eight 界🙂 nine ten**",
        ),
        RunEntry::Reasoning(ReasoningBlock::thought("Hidden", "Secret **words**", 20)),
        RunEntry::AgentMessage("## Last\n\n*final words*"),
    ];
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &entries,
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 32, 40);
    let start = text_position(&buffer, "First");
    let end = text_position(&buffer, "final words");
    let content = select_transcript_payload(&mut application, start, (end.0 + 10, end.1));
    assert_eq!(
        content.html.as_deref(),
        Some(
            "<h2>First</h2>\n<p><strong>one two three four five six seven eight 界🙂 nine ten</strong></p>\n<h2>Last</h2>\n<p><em>final words</em></p>\n"
        )
    );
    assert_eq!(
        content.text,
        "## First\n\n**one two three four five six seven eight 界🙂 nine ten**\n\n## Last\n\n*final words*"
    );
}

#[test]
fn markdown_selection_preserves_visible_reasoning_and_excludes_folded_body() {
    let workspace = workspace_dir();
    let mut application = client_showing_reasoning(workspace.path());
    let mut settings = EffectiveSettings::default();
    settings.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    settings.sidebar.initial_visibility = shaman::protocol::SidebarVisibility::Hidden;
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    settings.text_selection.plain_text = shaman::protocol::TextSelectionPlainText::Markdown;
    deliver_settings(
        &mut application,
        settings,
        &[
            "textSelection.copy",
            "textSelection.plainText",
            "transcript.reasoningVisibility",
        ],
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[
                RunEntry::Reasoning(ReasoningBlock::thought(
                    "Inspect",
                    "### Plan\n\nChoose **this** path",
                    20,
                )),
                RunEntry::AgentMessage("Final answer"),
            ],
        )))
        .unwrap();
    let rows = rendered_application_rows_at(&application, 80, 32);
    left_click_at(&mut application, rendered_row(&rows, "Thought") as u16).unwrap();
    let buffer = rendered_application_buffer(&application, 80, 32);
    let start = text_position(&buffer, "Plan");
    let end = text_position(&buffer, "this");
    let content = select_transcript_payload(&mut application, start, (end.0 + 3, end.1));
    assert_eq!(content.text, "### Plan\n\nChoose **this**");
    assert_eq!(
        content.html.as_deref(),
        Some("<h3>Plan</h3>\n<p>Choose <strong>this</strong></p>\n")
    );
}

#[test]
fn markdown_selection_fences_a_code_only_message_when_other_selected_messages_are_prose() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[
                RunEntry::AgentMessage("Example"),
                RunEntry::AgentMessage("```rust\nlet answer = 42;\n```"),
            ],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 32);
    let start = text_position(&buffer, "Example");
    let end = text_position(&buffer, "let answer");
    let content = select_transcript_payload(&mut application, start, (end.0 + 15, end.1));
    assert_eq!(content.text, "Example\n\n```rust\nlet answer = 42;\n```");
    assert_eq!(
        content.html.as_deref(),
        Some(
            "<p>Example</p>\n<pre><code class=\"language-rust\">let answer = 42;\n</code></pre>\n"
        )
    );
}

#[test]
fn markdown_selection_preserves_hard_breaks_inside_inline_formatting() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage("A **bold  \nnext** sentence\n\nend")],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "A bold");
    let end = text_position(&buffer, "end");
    assert_eq!(
        select_transcript(&mut application, start, (end.0 + 2, end.1)),
        "A **bold\\\nnext** sentence\n\nend"
    );
}

#[test]
fn markdown_selection_inside_a_nested_code_block_copies_only_code() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(
                "- context\n\n  ```rust\n  let answer = 42;\n  ```",
            )],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "let answer");
    assert_eq!(
        select_transcript(&mut application, start, (start.0 + 15, start.1)),
        "let answer = 42;"
    );
}

#[test]
fn markdown_selection_keeps_code_as_a_separate_block_in_a_list_item() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(
                "- context\n\n  ```rust\n  let answer = 42;\n  ```",
            )],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "context");
    let end = text_position(&buffer, "let answer");
    assert_eq!(
        select_transcript(&mut application, start, (end.0 + 15, end.1)),
        "- context\n\n  ```rust\n  let answer = 42;\n  ```"
    );
}

#[test]
fn markdown_selection_keeps_literal_entities_and_block_markers_as_selected_text() {
    let workspace = workspace_dir();
    for (source, first, expected) in [
        (
            "&amp;copy; remains\n\nend",
            "&copy;",
            "\\&copy; remains\n\nend",
        ),
        ("before - literal\n\nend", "- literal", "\\- literal\n\nend"),
        (
            "before 1. literal\n\nend",
            "1. literal",
            "1\\. literal\n\nend",
        ),
        ("\\<tag> literal\n\nend", "<tag>", "\\<tag> literal\n\nend"),
    ] {
        let mut application = connected_application(workspace.path());
        pin_markdown_copy(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                SessionId::new(),
                workspace.path(),
                &[RunEntry::AgentMessage(source)],
            )))
            .unwrap();
        let buffer = rendered_application_buffer(&application, 80, 24);
        let start = text_position(&buffer, first);
        let end = text_position(&buffer, "end");
        assert_eq!(
            select_transcript(&mut application, start, (end.0 + 2, end.1)),
            expected
        );
    }
}

#[test]
fn markdown_selection_round_trips_html_and_reordered_footnotes() {
    let workspace = workspace_dir();
    let source = "[^word]: <b>detail</b>\n\nSee <a href='https://example.test/?a=1&amp;b=2'>source</a>[^word].";
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 100, 24);
    let start = text_position(&buffer, "See source");
    let end = text_position(&buffer, "detail");
    let content = select_transcript_payload(&mut application, start, (end.0 + 5, end.1));

    assert_eq!(
        content.text,
        "See [source](https://example.test/?a=1&amp;b=2)[^word].\n\n[^word]: **detail**"
    );
    let html = content.html.expect("Markdown selection carries rich HTML");
    assert!(html.contains("href=\"https://example.test/?a=1&amp;b=2\""));
    assert!(html.contains("<strong>detail</strong>"));
    assert!(html.contains("footnote-reference"));
    assert!(!html.contains("<b>"));
}

#[test]
fn markdown_selection_preserves_escaped_link_metadata() {
    let workspace = workspace_dir();
    let source = r#"[link](https://example.test/a\\ "a&amp;copy;") and [next](https://example.test/a&amp;copy;)

end"#;
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 160, 24);
    let start = text_position(&buffer, "link");
    let end = text_position(&buffer, "end");
    assert_eq!(
        select_transcript(&mut application, start, (end.0 + 2, end.1)),
        source
    );
}

#[test]
fn supported_markdown_link_clicks_open_semantically_and_copy_their_words_and_destination() {
    let workspace = workspace_dir();
    let source = "Read [guide](https://example.test/path).";
    let facts = TerminalFacts::default().with_hyperlinks(true);
    let mut application = connected_application_with_terminal_facts(workspace.path(), facts);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();

    let buffer = rendered_application_buffer(&application, 80, 24);
    let position = text_position(&buffer, "guide");
    assert!(
        !buffer_rows(&buffer)
            .join("\n")
            .contains("https://example.test")
    );
    let transition = click_mouse(
        &mut application,
        MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: position.0,
            row: position.1,
            modifiers: KeyModifiers::NONE,
        },
    )
    .unwrap();
    assert_eq!(
        transition,
        ApplicationTransition::OpenHyperlink("https://example.test/path".to_owned())
    );

    pin_release_copy(&mut application);
    assert_eq!(
        select_transcript_payload(
            &mut application,
            position,
            (position.0 + "guide".len() as u16 - 1, position.1),
        ),
        shaman::tui::ClipboardContent {
            text: "guide".into(),
            html: Some("<p><a href=\"https://example.test/path\">guide</a></p>\n".into()),
        }
    );
}

#[test]
fn dragging_from_a_markdown_link_selects_instead_of_opening_it() {
    use crossterm::event::MouseButton;

    let workspace = workspace_dir();
    let mut application = connected_application_with_terminal_facts(
        workspace.path(),
        TerminalFacts::default().with_hyperlinks(true),
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(
                "Read [guide](https://example.test/path).",
            )],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "guide");
    let end = (start.0 + 2, start.1);

    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        let position = if matches!(kind, MouseEventKind::Down(_)) {
            start
        } else {
            end
        };
        let transition = application
            .handle_terminal_event(selection_mouse(kind, position))
            .unwrap();
        assert!(!matches!(
            transition,
            ApplicationTransition::OpenHyperlink(_)
        ));
    }
}

#[test]
fn markdown_rule_copy_is_valid_from_far_right_partial_cells_at_multiple_widths() {
    let workspace = workspace_dir();
    for width in [50, 83] {
        let mut application = connected_application(workspace.path());
        pin_release_copy(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                SessionId::new(),
                workspace.path(),
                &[RunEntry::AgentMessage("before\n\n---\n\nafter")],
            )))
            .unwrap();
        let buffer = rendered_application_buffer(&application, width, 24);
        let before = text_position(&buffer, "before").1;
        let after = text_position(&buffer, "after").1;
        let rows = buffer_rows(&buffer);
        let (rule_row, rule) = rows
            .iter()
            .enumerate()
            .skip(usize::from(before + 1))
            .take(usize::from(after - before - 1))
            .find(|(_, row)| row.contains('─'))
            .expect("the rule is painted between its neighboring paragraphs");
        let cells = rule.chars().collect::<Vec<_>>();
        let first = cells
            .iter()
            .position(|character| *character == '─')
            .expect("rule start") as u16;
        let last = cells
            .iter()
            .rposition(|character| *character == '─')
            .expect("rule end") as u16;
        let rule_row = rule_row as u16;
        assert!(
            last > first + 2,
            "the rule spans the message at width {width}"
        );

        for start in [last, last - 2] {
            assert_eq!(
                select_transcript_payload(
                    &mut application,
                    (start, rule_row),
                    (first, rule_row + 1),
                ),
                shaman::tui::ClipboardContent {
                    text: "---".into(),
                    html: Some("<hr />\n".into()),
                },
                "copying the far-right {} cell(s) at width {width}",
                last - start + 1,
            );
        }
    }
}

#[test]
fn markdown_image_chrome_is_excluded_from_plain_and_rich_copy() {
    let workspace = workspace_dir();
    let source = "![diagram](https://example.test/diagram.png)";
    let mut application = connected_application(workspace.path());
    pin_release_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 100, 24);
    let start = text_position(&buffer, "[image:");
    let destination = "https://example.test/diagram.png";
    let end = text_position(&buffer, destination);

    assert_eq!(
        select_transcript_payload(
            &mut application,
            start,
            (end.0 + destination.len() as u16 - 1, end.1),
        ),
        shaman::tui::ClipboardContent {
            text: "diagram".into(),
            html: Some("<p><a href=\"https://example.test/diagram.png\">diagram</a></p>\n".into()),
        }
    );
}

#[test]
fn supported_linked_image_copy_keeps_both_authored_destinations() {
    let workspace = workspace_dir();
    let source = "[![diagram](image.png)](https://example.test/page)\n\nend";
    let mut application = connected_application_with_terminal_facts(
        workspace.path(),
        TerminalFacts::default().with_hyperlinks(true),
    );
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(source)],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 100, 24);
    let start = text_position(&buffer, "[image:");
    let end = text_position(&buffer, "end");

    assert_eq!(
        select_transcript(&mut application, start, (end.0 + 2, end.1)),
        source
    );
}

#[test]
fn markdown_selection_uses_valid_fences_for_backticks_in_language_metadata() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(
                "Example\n\n~~~~lang`meta\nlet ticks = \"~~~\";\n~~~~",
            )],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "Example");
    let end = text_position(&buffer, "let ticks");
    assert_eq!(
        select_transcript(&mut application, start, (end.0 + 17, end.1)),
        "Example\n\n~~~~lang`meta\nlet ticks = \"~~~\";\n~~~~"
    );
}

#[test]
fn markdown_selection_keeps_a_leading_tilde_fence_inside_a_list() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(
                "- ~~~lang`meta\n  code\n  ~~~\n\n  after",
            )],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 80, 24);
    let start = text_position(&buffer, "code");
    let end = text_position(&buffer, "after");
    assert_eq!(
        select_transcript(&mut application, start, (end.0 + 4, end.1)),
        "- ~~~lang`meta\n  code\n  ~~~\n\n  after"
    );
}

#[test]
fn rich_selection_escapes_literal_markup_and_keeps_code_literal() {
    let workspace = workspace_dir();
    for (source, first, last, last_width, text, html) in [
        (
            "before \\<script>alert(1)\\</script> after\n\nend",
            "<script>",
            "end",
            3,
            "\\<script>alert(1)\\</script> after\n\nend",
            "<p>&lt;script&gt;alert(1)&lt;/script&gt; after</p>\n<p>end</p>\n",
        ),
        (
            "```html\n<b>**literal** & value</b>   \nlast\n```",
            "<b>",
            "last",
            4,
            "<b>**literal** & value</b>\nlast",
            "<pre><code>&lt;b&gt;**literal** &amp; value&lt;/b&gt;\nlast</code></pre>\n",
        ),
        (
            "[chosen](javascript:alert%281%29) ![picture](https://example.test/image.png)",
            "chosen",
            "picture",
            7,
            "chosen picture",
            "<p><a href=\"\">chosen</a> <a href=\"https://example.test/image.png\">picture</a></p>\n",
        ),
    ] {
        let mut application = connected_application(workspace.path());
        pin_markdown_copy(&mut application);
        application
            .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
                SessionId::new(),
                workspace.path(),
                &[RunEntry::AgentMessage(source)],
            )))
            .unwrap();
        let buffer = rendered_application_buffer(&application, 100, 32);
        let start = text_position(&buffer, first);
        let end = text_position(&buffer, last);
        let content =
            select_transcript_payload(&mut application, start, (end.0 + last_width - 1, end.1));
        assert_eq!(content.text, text, "{source}");
        assert_eq!(content.html.as_deref(), Some(html), "{source}");
    }
}

/// An Application with one agent Message, driven by a clock the test advances.
fn word_click_application(content: &'static str) -> (Application, Arc<AtomicU64>) {
    let workspace = workspace_dir();
    let elapsed_ms = Arc::new(AtomicU64::new(0));
    let observed_elapsed_ms = Arc::clone(&elapsed_ms);
    let origin = Instant::now();
    let mut application = Application::new(workspace.path(), Default::default())
        .with_presentation_clock(move || {
            origin + Duration::from_millis(observed_elapsed_ms.load(Ordering::Relaxed))
        });
    pin_markdown_copy(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[RunEntry::AgentMessage(content)],
        )))
        .unwrap();
    (application, elapsed_ms)
}

/// A press and release at one cell; the release's transition.
fn click_at(application: &mut Application, position: (u16, u16)) -> ApplicationTransition {
    use crossterm::event::MouseButton;
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Down(MouseButton::Left),
            position,
        ))
        .unwrap();
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Up(MouseButton::Left),
            position,
        ))
        .unwrap()
}

/// Two clicks at one cell within the click interval; the second release's
/// transition.
fn double_click_at(
    application: &mut Application,
    clock: &AtomicU64,
    position: (u16, u16),
) -> ApplicationTransition {
    click_at(application, position);
    clock.fetch_add(100, Ordering::Relaxed);
    click_at(application, position)
}

fn reversed_columns(buffer: &Buffer, row: u16) -> Vec<u16> {
    (0..buffer.area.width)
        .filter(|&x| buffer[(x, row)].modifier.contains(Modifier::REVERSED))
        .collect()
}

fn copied_text(transition: &ApplicationTransition) -> Option<&str> {
    match transition {
        ApplicationTransition::CopyToClipboard(content) => Some(content.text.as_str()),
        _ => None,
    }
}

#[test]
fn double_click_highlights_and_copies_the_word_under_the_pointer() {
    let (mut application, clock) = word_click_application("Alpha bravo charlie");
    let buffer = rendered_application_buffer(&application, 60, 24);
    let bravo = text_position(&buffer, "bravo");
    let first = click_at(&mut application, (bravo.0 + 2, bravo.1));
    assert_eq!(first, ApplicationTransition::Continue);
    assert!(
        reversed_columns(&rendered_application_buffer(&application, 60, 24), bravo.1).is_empty()
    );
    clock.fetch_add(100, Ordering::Relaxed);
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            (bravo.0 + 2, bravo.1),
        ))
        .unwrap();
    assert_eq!(
        reversed_columns(&rendered_application_buffer(&application, 60, 24), bravo.1),
        (bravo.0..bravo.0 + 5).collect::<Vec<_>>(),
        "the word highlights on the press"
    );
    let released = application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Up(crossterm::event::MouseButton::Left),
            (bravo.0 + 2, bravo.1),
        ))
        .unwrap();
    assert_eq!(copied_text(&released), Some("bravo"), "{released:?}");
    assert_eq!(
        reversed_columns(&rendered_application_buffer(&application, 60, 24), bravo.1),
        (bravo.0..bravo.0 + 5).collect::<Vec<_>>(),
        "the highlight stands after a release copy"
    );
}

fn press_at(application: &mut Application, position: (u16, u16)) {
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Down(crossterm::event::MouseButton::Left),
            position,
        ))
        .unwrap();
}

fn reversed_cells(buffer: &Buffer) -> Vec<(u16, u16)> {
    let mut cells = Vec::new();
    for y in 0..buffer.area.height {
        for x in reversed_columns(buffer, y) {
            cells.push((x, y));
        }
    }
    cells
}

fn word_cells((x, y): (u16, u16), width: u16) -> Vec<(u16, u16)> {
    (x..x + width).map(|x| (x, y)).collect()
}

#[test]
fn second_press_one_cell_away_within_the_interval_continues_the_count() {
    let (mut application, clock) = word_click_application("Alpha bravo  \ncharlie delta");
    let buffer = rendered_application_buffer(&application, 60, 24);
    let bravo = text_position(&buffer, "bravo");
    let charlie = text_position(&buffer, "charlie");
    assert_eq!(
        charlie.1,
        bravo.1 + 1,
        "the hard break puts charlie one row below"
    );
    click_at(&mut application, bravo);
    clock.fetch_add(499, Ordering::Relaxed);
    let released = click_at(&mut application, (bravo.0 + 1, bravo.1));
    assert_eq!(copied_text(&released), Some("bravo"));
    assert_eq!(
        reversed_cells(&rendered_application_buffer(&application, 60, 24)),
        word_cells(bravo, 5)
    );
    clock.fetch_add(500, Ordering::Relaxed);
    click_at(&mut application, (charlie.0 + 2, bravo.1));
    clock.fetch_add(100, Ordering::Relaxed);
    let released = click_at(&mut application, (charlie.0 + 2, charlie.1));
    assert_eq!(
        copied_text(&released),
        Some("charlie"),
        "one row away still counts"
    );
    assert_eq!(
        reversed_cells(&rendered_application_buffer(&application, 60, 24)),
        word_cells(charlie, 7)
    );
}

#[test]
fn second_press_two_cells_away_after_the_interval_or_on_another_surface_starts_over() {
    let (mut application, clock) = word_click_application("Alpha bravo charlie");
    let buffer = rendered_application_buffer(&application, 60, 24);
    let bravo = text_position(&buffer, "bravo");
    let composer = text_position(&buffer, "Type a prompt");
    click_at(&mut application, bravo);
    clock.fetch_add(100, Ordering::Relaxed);
    let released = click_at(&mut application, (bravo.0 + 2, bravo.1));
    assert_eq!(released, ApplicationTransition::Continue, "two cells away");
    assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());

    clock.fetch_add(1_000, Ordering::Relaxed);
    click_at(&mut application, bravo);
    clock.fetch_add(501, Ordering::Relaxed);
    let released = click_at(&mut application, bravo);
    assert_eq!(
        released,
        ApplicationTransition::Continue,
        "after the interval"
    );
    assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());

    clock.fetch_add(1_000, Ordering::Relaxed);
    click_at(&mut application, composer);
    clock.fetch_add(100, Ordering::Relaxed);
    click_at(&mut application, bravo);
    assert!(
        reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty(),
        "a press on the composer then one on the transcript is a fresh count"
    );
    clock.fetch_add(100, Ordering::Relaxed);
    let released = click_at(&mut application, bravo);
    assert_eq!(
        copied_text(&released),
        Some("bravo"),
        "and the transcript count then continues"
    );
}

#[test]
fn double_click_in_manual_mode_stands_until_ctrl_c_copies_it() {
    let (mut application, clock) = word_click_application("Alpha bravo charlie");
    let mut settings = EffectiveSettings::default();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Manual;
    deliver_settings(&mut application, settings, &["textSelection.copy"]);
    let buffer = rendered_application_buffer(&application, 60, 24);
    let bravo = text_position(&buffer, "bravo");
    let released = double_click_at(&mut application, &clock, bravo);
    assert_eq!(released, ApplicationTransition::Continue);
    assert_eq!(
        reversed_cells(&rendered_application_buffer(&application, 60, 24)),
        word_cells(bravo, 5)
    );
    let copied = application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )))
        .unwrap();
    assert_eq!(copied_text(&copied), Some("bravo"));
    assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());
}

#[test]
fn double_click_selects_whole_tokens_and_runs_by_class() {
    for (content, needle, offset, highlighted, expected) in [
        (
            "See src/tui/state.rs now",
            "tui",
            0,
            ("src/tui/state.rs", 16, 1),
            "src/tui/state.rs",
        ),
        (
            "Open https://example.com/a?b=1 today",
            "example",
            3,
            ("https://example.com/a?b=1", 25, 1),
            "https://example.com/a?b=1",
        ),
        (
            "```sh\ncargo run --dry-run\n```",
            "dry",
            0,
            ("--dry-run", 9, 1),
            "--dry-run",
        ),
        (
            "Say 'quoted' aloud",
            "quoted",
            2,
            ("quoted", 6, 1),
            "quoted",
        ),
        ("Call foo(); now", "(", 0, ("();", 3, 1), "();"),
        ("abc漢字テストxyz", "漢", 2, ("漢", 5, 2), "漢字テスト"),
        ("ok 🙂 go", "🙂", 1, ("🙂", 1, 2), "🙂"),
    ] {
        let (mut application, clock) = word_click_application(content);
        let buffer = rendered_application_buffer(&application, 60, 24);
        let target = text_position(&buffer, needle);
        let released = double_click_at(&mut application, &clock, (target.0 + offset, target.1));
        assert_eq!(
            copied_text(&released),
            Some(expected),
            "{content}: {released:?}"
        );
        let (x, y) = text_position(&buffer, highlighted.0);
        assert_eq!(
            reversed_cells(&rendered_application_buffer(&application, 60, 24)),
            (0..highlighted.1)
                .map(|cell| (x + cell * highlighted.2, y))
                .collect::<Vec<_>>(),
            "{content}"
        );
    }
}

#[test]
fn double_click_on_a_run_of_spaces_highlights_the_run() {
    let (mut application, clock) = word_click_application("```text\nfoo   bar\n```");
    let buffer = rendered_application_buffer(&application, 60, 24);
    let foo = text_position(&buffer, "foo");
    double_click_at(&mut application, &clock, (foo.0 + 4, foo.1));
    assert_eq!(
        reversed_cells(&rendered_application_buffer(&application, 60, 24)),
        word_cells((foo.0 + 3, foo.1), 3)
    );
}

#[test]
fn double_click_on_a_soft_wrapped_word_highlights_both_rows_and_copies_it_whole() {
    let token = "abcdefghij".repeat(5);
    let content: &'static str = Box::leak(format!("start {token} end").into_boxed_str());
    let (mut application, clock) = word_click_application(content);
    let buffer = rendered_application_buffer(&application, 40, 24);
    let start = text_position(&buffer, "start");
    let head = text_position(&buffer, "abcdefghij");
    let released = double_click_at(&mut application, &clock, head);
    assert_eq!(copied_text(&released), Some(token.as_str()), "{released:?}");
    let highlighted = reversed_cells(&rendered_application_buffer(&application, 40, 24));
    let rows: std::collections::BTreeSet<u16> = highlighted.iter().map(|&(_, y)| y).collect();
    assert_eq!(rows.len(), 2, "{highlighted:?}");
    assert_eq!(highlighted.len(), 50, "{highlighted:?}");
    assert!(!highlighted.contains(&start));
}

#[test]
fn double_click_on_chrome_or_a_separator_selects_nothing_and_clicks_as_before() {
    let (mut application, clock) = word_click_application("```rust\nlet answer = 42;\n```");
    let buffer = rendered_application_buffer(&application, 60, 24);
    let info = text_position(&buffer, "rust");
    assert_eq!(
        double_click_at(&mut application, &clock, info),
        ApplicationTransition::Continue
    );
    assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());

    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let elapsed_ms = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&elapsed_ms);
    let origin = Instant::now();
    let mut application =
        connected_application(workspace.path()).with_presentation_clock(move || {
            origin + Duration::from_millis(clock.load(Ordering::Relaxed))
        });
    pin_release_copy_ungrouped(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let rows = rendered_application_rows_at(&application, 60, 24);
    let header = rendered_row(&rows, "✓ cargo test") as u16;
    let separator = (4, header - 1);
    assert_eq!(rows[usize::from(header - 1)].trim(), "");
    assert_eq!(
        double_click_at(&mut application, &elapsed_ms, separator),
        ApplicationTransition::Continue
    );
    assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());

    elapsed_ms.fetch_add(1_000, Ordering::Relaxed);
    let marker = (rows[usize::from(header)].find('✓').unwrap() as u16, header);
    press_at(&mut application, marker);
    assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());
    click_release_at(&mut application, marker);
    let peek = rendered_application_rows_at(&application, 60, 24);
    assert!(
        peek.join("\n").contains("… +6 lines"),
        "first click opens the Peek"
    );
    elapsed_ms.fetch_add(100, Ordering::Relaxed);
    press_at(&mut application, marker);
    assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());
    click_release_at(&mut application, marker);
    assert!(
        !rendered_application_rows_at(&application, 60, 24)
            .join("\n")
            .contains("… +6 lines"),
        "the second click on the marker column folds again"
    );

    elapsed_ms.fetch_add(1_000, Ordering::Relaxed);
    click_at(&mut application, marker);
    let peek = rendered_application_rows_at(&application, 60, 24);
    let fold_marker = (
        peek[rendered_row(&peek, "… +6 lines")].find('…').unwrap() as u16 + 2,
        rendered_row(&peek, "… +6 lines") as u16,
    );
    elapsed_ms.fetch_add(1_000, Ordering::Relaxed);
    press_at(&mut application, fold_marker);
    assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());
    assert_eq!(
        click_release_at(&mut application, fold_marker),
        ApplicationTransition::Continue
    );
    assert!(
        rendered_application_rows_at(&application, 60, 24)
            .join("\n")
            .contains("output line 1 "),
        "the fold marker click expands as before"
    );
}

fn click_release_at(application: &mut Application, position: (u16, u16)) -> ApplicationTransition {
    application
        .handle_terminal_event(selection_mouse(
            MouseEventKind::Up(crossterm::event::MouseButton::Left),
            position,
        ))
        .unwrap()
}

#[test]
fn click_count_survives_a_release_copy_ctrl_c_escape_and_a_fold_toggle() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    for reset in ["release", "ctrl-c", "escape", "fold"] {
        let elapsed_ms = Arc::new(AtomicU64::new(0));
        let clock = Arc::clone(&elapsed_ms);
        let origin = Instant::now();
        let mut application =
            connected_application(workspace.path()).with_presentation_clock(move || {
                origin + Duration::from_millis(clock.load(Ordering::Relaxed))
            });
        let mut settings = EffectiveSettings::default();
        settings.text_selection.copy = if reset == "ctrl-c" {
            shaman::protocol::TextSelectionCopy::Manual
        } else {
            shaman::protocol::TextSelectionCopy::Release
        };
        deliver_settings(&mut application, settings, &["textSelection.copy"]);
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
            .unwrap();
        let buffer = rendered_application_buffer(&application, 60, 24);
        let suite = text_position(&buffer, "suite");
        double_click_at(&mut application, &elapsed_ms, suite);
        assert_eq!(
            reversed_cells(&rendered_application_buffer(&application, 60, 24)),
            word_cells(suite, 5),
            "{reset}"
        );
        let event = match reset {
            "ctrl-c" => Some(InputEvent::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
            ))),
            "escape" => Some(InputEvent::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            ))),
            _ => None,
        };
        if let Some(event) = event {
            application.handle_terminal_event(event).unwrap();
            assert!(
                reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty(),
                "{reset} clears the selection"
            );
        }
        if reset == "fold" {
            application
                .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                    SemanticCommandId::TranscriptFoldsToggle,
                )))
                .unwrap();
        }
        elapsed_ms.fetch_add(100, Ordering::Relaxed);
        press_at(&mut application, suite);
        assert_eq!(
            reversed_cells(&rendered_application_buffer(&application, 60, 24)),
            word_cells(text_position(&buffer, "Run the test suite"), 18),
            "{reset}: the third press selects the line"
        );
        let released = click_release_at(&mut application, suite);
        let copied = if reset == "ctrl-c" {
            assert_eq!(released, ApplicationTransition::Continue);
            application
                .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL,
                )))
                .unwrap()
        } else {
            released
        };
        assert_eq!(copied_text(&copied), Some("Run the test suite"));
    }
}

#[test]
fn the_word_gesture_is_a_semantic_command() {
    assert_eq!(
        SemanticCommandId::TextSelectionWord.as_str(),
        "text_selection.word"
    );
}

#[test]
fn zz_probe_fold_marker() {
    let workspace = workspace_dir();
    let (snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    let mut application = connected_application(workspace.path());
    ungroup(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let rows = rendered_application_rows_at(&application, 60, 24);
    left_click_at(&mut application, rendered_row(&rows, "✓ cargo test") as u16).unwrap();
    let peek = rendered_application_rows_at(&application, 60, 24);
    for (i, r) in peek.iter().enumerate() {
        eprintln!("{i:2}|{r}|");
    }
    left_click_at(&mut application, rendered_row(&peek, "… +6 lines") as u16).unwrap();
    for (i, r) in rendered_application_rows_at(&application, 60, 24)
        .iter()
        .enumerate()
    {
        eprintln!("{i:2}|{r}|");
    }
}

#[test]
fn triple_click_selects_a_wrapped_line_and_fourth_click_keeps_it() {
    let (mut application, clock) =
        word_click_application("Alpha bravo charlie delta echo foxtrot golf hotel india juliet");
    let buffer = rendered_application_buffer(&application, 40, 24);
    let start = text_position(&buffer, "Alpha");
    let end = text_position(&buffer, "juliet");
    let bravo = text_position(&buffer, "bravo");
    assert!(end.1 > start.1);
    double_click_at(&mut application, &clock, bravo);
    for _ in 0..2 {
        clock.fetch_add(100, Ordering::Relaxed);
        press_at(&mut application, bravo);
        let selected = rendered_application_buffer(&application, 40, 24);
        assert!(selected[start].modifier.contains(Modifier::REVERSED));
        assert!(
            selected[(end.0 + 5, end.1)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        for y in start.1..=end.1 {
            assert!(!reversed_columns(&selected, y).is_empty());
            assert!(
                !selected[(start.0 - 1, y)]
                    .modifier
                    .contains(Modifier::REVERSED)
            );
        }
        assert_eq!(
            copied_text(&click_release_at(&mut application, bravo)),
            Some("Alpha bravo charlie delta echo foxtrot golf hotel india juliet")
        );
        assert_eq!(
            click_release_at(&mut application, bravo),
            ApplicationTransition::Continue
        );
    }
}

fn triple_click_at(
    application: &mut Application,
    clock: &AtomicU64,
    position: (u16, u16),
) -> ApplicationTransition {
    double_click_at(application, clock, position);
    clock.fetch_add(100, Ordering::Relaxed);
    click_at(application, position)
}

#[test]
fn triple_click_copies_code_indentation_and_markdown_shape_without_chrome() {
    for (source, needle, offset, expected, html, highlight) in [
        (
            "```rust\n    let answer = 42;   \nnext\n```",
            "let answer",
            0,
            "    let answer = 42;",
            None,
            (4, 20),
        ),
        (
            "Alpha **bravo** charlie",
            "bravo",
            0,
            "Alpha bravo charlie",
            Some("<p>Alpha <strong>bravo</strong> charlie</p>\n"),
            (6, 19),
        ),
    ] {
        let (mut application, clock) = word_click_application(source);
        let buffer = rendered_application_buffer(&application, 60, 24);
        let target = text_position(&buffer, needle);
        let copied = triple_click_at(&mut application, &clock, (target.0 + offset, target.1));
        assert_eq!(copied_text(&copied), Some(expected));
        let ApplicationTransition::CopyToClipboard(content) = copied else {
            panic!("no copy")
        };
        assert_eq!(content.html.as_deref(), html);
        assert_eq!(
            reversed_cells(&rendered_application_buffer(&application, 60, 24)),
            word_cells((target.0 - highlight.0, target.1), highlight.1)
        );
    }
}

#[test]
fn triple_click_on_blank_lines_and_separators_copies_an_empty_line() {
    for source in ["before\n\nafter", "```text\nbefore\n   \nafter\n```"] {
        let (mut application, clock) = word_click_application(source);
        let buffer = rendered_application_buffer(&application, 60, 24);
        let before = text_position(&buffer, "before");
        let after = text_position(&buffer, "after");
        assert_eq!(after.1, before.1 + 2);
        let copied = triple_click_at(&mut application, &clock, (before.0, before.1 + 1));
        assert_eq!(copied_text(&copied), Some(""));
        assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());
    }
}

#[test]
fn triple_click_selects_every_part_of_an_oversize_line() {
    let source: &'static str =
        Box::leak(format!("START {} END", "x".repeat(36_000)).into_boxed_str());
    let (mut application, clock) = word_click_application(source);
    let buffer = rendered_application_buffer(&application, 32, 1600);
    let start = text_position(&buffer, "START");
    let end = text_position(&buffer, "END");
    let copied = triple_click_at(&mut application, &clock, end);
    assert_eq!(copied_text(&copied), Some(source));
    let selected = rendered_application_buffer(&application, 32, 1600);
    for y in start.1..=end.1 {
        assert!(!reversed_columns(&selected, y).is_empty(), "Row {y}");
    }
    assert!(selected[start].modifier.contains(Modifier::REVERSED));
    assert!(
        selected[(end.0 + 2, end.1)]
            .modifier
            .contains(Modifier::REVERSED)
    );
}

#[test]
fn triple_click_copies_command_and_fold_words_without_affordances() {
    let workspace = workspace_dir();
    let (mut snapshot, _) = command_activity_session(
        workspace.path(),
        ActivityStatus::Completed,
        &numbered_output(12),
        false,
    );
    if let Activity::Command { command, .. } = &mut snapshot.activities[0] {
        *command = "   cargo test   ".into();
    }
    let (mut application, clock) = word_click_application("placeholder");
    pin_release_copy_ungrouped(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 60, 24);
    let command = text_position(&buffer, "cargo test");
    let separator = (command.0, command.1 - 1);
    assert_eq!(
        copied_text(&triple_click_at(&mut application, &clock, separator)),
        Some("")
    );
    assert!(reversed_cells(&rendered_application_buffer(&application, 60, 24)).is_empty());
    clock.fetch_add(1_000, Ordering::Relaxed);
    assert_eq!(
        copied_text(&triple_click_at(&mut application, &clock, command)),
        Some("cargo test")
    );
    assert_eq!(
        reversed_cells(&rendered_application_buffer(&application, 60, 24)),
        word_cells(command, 10)
    );
    let mut settings = EffectiveSettings::default();
    settings.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    deliver_settings(
        &mut application,
        settings,
        &["textSelection.copy", "transcript.reasoningVisibility"],
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(command_run_snapshot(
            SessionId::new(),
            workspace.path(),
            &[
                RunEntry::Reasoning(ReasoningBlock::thought("Inspect the files", "Details", 20)),
                RunEntry::AgentMessage("Final answer"),
            ],
        )))
        .unwrap();
    let buffer = rendered_application_buffer(&application, 60, 24);
    let fold = text_position(&buffer, "Inspect the files");
    clock.fetch_add(1_000, Ordering::Relaxed);
    let copied = triple_click_at(&mut application, &clock, fold);
    assert_eq!(
        copied_text(&copied),
        Some("Thought: Inspect the files · 20ms")
    );
    let selected = rendered_application_buffer(&application, 60, 24);
    assert_eq!(
        reversed_cells(&selected),
        word_cells(text_position(&buffer, "Thought"), 33)
    );
}

#[test]
fn the_line_gesture_is_a_semantic_command() {
    assert_eq!(
        SemanticCommandId::TextSelectionLine.as_str(),
        "text_selection.line"
    );
}

/// A Claude catalog whose `default` alias and two other rows resolve to `claude-fixture-1`, the
/// base row listed after its 1M-context variant.
fn resolving_catalog() -> ModelCatalog {
    let row = |id: &str, name: &str, is_default: bool| {
        let mut row =
            model_descriptor("claude", id, name, is_default, ModelAvailability::Available);
        row.details.resolved_model = Some(ModelId::new("claude-fixture-1"));
        row
    };
    ModelCatalog {
        providers: vec![ProviderModelCatalog {
            provider: ProviderId::new("claude"),
            display_name: "Claude".to_owned(),
            models: vec![
                row("default", "Default (recommended)", true),
                row("fixture[1m]", "Fixture (1M context)", false),
                row("fixture", "Fixture", false),
            ],
            status: ProviderCatalogStatus::Fresh,
            approval_posture: None,
            kind: None,
            capabilities: None,
        }],
    }
}

/// The Transcript, every Turn Fold open, of a settled Session whose Agent Message, in `status`,
/// was written on `claude-fixture-1` under the catalog row `selected`.
fn rows_of_a_message_on_the_fixture_model(selected: &str, status: MessageStatus) -> Vec<String> {
    let workspace = workspace_dir();
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let answer = snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .expect("fixture contains an agent message");
    answer.content = "Resolved.".to_owned();
    answer.status = status;
    answer.model = Some(ModelAttribution {
        provider: ProviderId::new("claude"),
        selected: ModelId::new(selected),
        actual: ModelId::new("claude-fixture-1"),
    });
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ModelCatalog(
            resolving_catalog(),
        )))
        .expect("cache the Claude catalog");
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a settled session");
    // A passed-over Message stands behind its Turn's Fold, so every Fold is opened.
    press_leader_chord(&mut application, 'f');
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::TranscriptTurnsToggle,
        )))
        .expect("open every turn fold");
    rendered_application_rows_at(&application, 80, 24)
}

#[test]
fn a_message_names_its_actual_model_by_the_catalog_row_resolving_to_it() {
    let rows = rows_of_a_message_on_the_fixture_model("default", MessageStatus::Completed);
    let heading = rows
        .iter()
        .find(|row| row.contains("Default (recommended) ·"))
        .unwrap_or_else(|| panic!("a model heading: {}", rows.join("\n")));
    assert!(
        heading
            .trim_end()
            .ends_with("Default (recommended) · Fixture"),
        "the Actual model reads as usage metrics names it, from the base row resolving to it: \
         {heading:?}"
    );
}

#[test]
fn a_message_on_the_model_its_selection_is_named_for_has_no_model_heading() {
    let rows = rows_of_a_message_on_the_fixture_model("fixture", MessageStatus::Completed);
    let screen = rows.join("\n");
    assert!(screen.contains("Resolved."), "the answer: {screen}");
    assert!(
        !screen.contains("Fixture"),
        "naming one model twice says nothing the selection has not: {screen}"
    );
}

#[test]
fn a_passed_over_message_on_the_model_its_selection_is_named_for_names_no_model() {
    let rows = rows_of_a_message_on_the_fixture_model("fixture", MessageStatus::Superseded);
    let screen = rows.join("\n");
    assert!(screen.contains("Resolved."), "the message: {screen}");
    assert!(
        rows.iter().any(|row| row.trim() == "Passed over"),
        "the label stands alone: {screen}"
    );
    assert!(!screen.contains("Fixture"), "no model is named: {screen}");
}

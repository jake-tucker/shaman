//! TUI Mermaid diagram rendering via mmdflux Unicode (issue #1213):
//! flow, sequence, state, oversized flow, and unsupported chart across narrow
//! and wide terminals with terminal graphics both present and absent, plus
//! source toggling, resize re-evaluation, streaming fences, unchanged raw
//! prompts and tool output, and fenced Markdown preservation when copying.

use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::buffer::Buffer;
use shaman::{
    managed_client::SessionEvent,
    protocol::{
        Activity, ActivityId, ActivityStatus, EffectiveSettings, FoldPosture, GroupPosture,
        MessageRole, MessageStatus, ReasoningVisibility, SessionChange, SessionId, SessionRevision,
        SessionSnapshot, SessionStatus, SessionUpdate, SidebarVisibility, TextSelectionCopy,
        TextSelectionPlainText, ToolCallVisibility, TranscriptItem, TurnStatus,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CellSize, GraphicsProtocol,
        TerminalFacts,
    },
};

use crate::tui_rendering::support::{
    buffer_rows, connected_application_with_terminal_facts, deliver_settings, left_click_at,
    navigable_session_snapshot, rendered_application_buffer, rendered_application_rows_at,
    text_position, workspace_dir,
};

const CELL: CellSize = CellSize {
    width: 10,
    height: 20,
};

/// Narrow terminal width where oversized diagrams must fall back to source.
const NARROW_WIDTH: u16 = 44;
/// Wide terminal width where oversized diagrams fit as Unicode.
const WIDE_WIDTH: u16 = 130;
const HEIGHT: u16 = 44;

const FLOW_MERMAID: &str = "flowchart TD\n  A[Collect] --> B[Render]";
const SEQUENCE_MERMAID: &str = "sequenceDiagram\n  Alice->>Bob: Request\n  Bob-->>Alice: Reply";
const STATE_MERMAID: &str = "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Running";
/// Wide enough (~57 cols) to exceed `NARROW_WIDTH` content columns while fitting
/// inside the default 80-column wide transcript content column.
const OVERSIZED_FLOW_MERMAID: &str =
    "flowchart LR\n  A[Ingress] --> B[Auth] --> C[Store] --> D[Render]";
const UNSUPPORTED_CHART_MERMAID: &str =
    "pie title Token share\n  \"Input\" : 60\n  \"Output\" : 40";

fn terminal_modes() -> [(&'static str, TerminalFacts); 4] {
    [
        ("text-only", TerminalFacts::unprobed(true)),
        (
            "kitty",
            TerminalFacts::unprobed(true)
                .with_cell_size(Some(CELL))
                .with_graphics_answer(GraphicsProtocol::Kitty),
        ),
        (
            "iterm2",
            TerminalFacts::unprobed(true)
                .with_cell_size(Some(CELL))
                .with_graphics_answer(GraphicsProtocol::Iterm2),
        ),
        (
            "sixel",
            TerminalFacts::unprobed(true)
                .with_cell_size(Some(CELL))
                .with_graphics_answer(GraphicsProtocol::Sixel),
        ),
    ]
}

fn app_with_agent_markdown(
    workspace: &std::path::Path,
    facts: TerminalFacts,
    markdown: &str,
    edit_settings: impl FnOnce(&mut EffectiveSettings),
) -> (Application, SessionSnapshot) {
    let mut application = connected_application_with_terminal_facts(workspace, facts);
    let mut settings = EffectiveSettings::default();
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings.text_selection.copy = TextSelectionCopy::Release;
    edit_settings(&mut settings);
    deliver_settings(&mut application, settings);

    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace, 1);
    let turn_id = snapshot.turns[0].id;
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .expect("fixture contains an agent message")
        .content = markdown.to_owned();
    let _ = turn_id;
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach session with Mermaid message");
    (application, snapshot)
}

fn assert_no_graphics_or_control_leaks(buffer: &Buffer) {
    for cell in buffer.content() {
        let symbol = cell.symbol();
        assert!(
            !symbol.contains('\u{10EEEE}'),
            "Mermaid must never substitute Kitty graphics placeholders"
        );
        assert!(
            !symbol.contains("\x1b]1337") && !symbol.contains("\x1bP"),
            "Mermaid must never emit iTerm2 or Sixel graphics escapes"
        );
        assert!(
            symbol
                .chars()
                .all(|character| !character.is_control() && character != '\u{7f}'),
            "terminal control characters leaked into rendered cell: {symbol:?}"
        );
    }
}

fn has_unicode_box_drawing(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch,
            '┌' | '┐' | '└' | '┘' | '─' | '│' | '╭' | '╮' | '╰' | '╯'
        )
    })
}

fn drag(
    application: &mut Application,
    start: (u16, u16),
    end: (u16, u16),
) -> ApplicationTransition {
    for (kind, pos) in [
        (MouseEventKind::Down(MouseButton::Left), start),
        (MouseEventKind::Drag(MouseButton::Left), end),
        (MouseEventKind::Up(MouseButton::Left), end),
    ] {
        let transition = application
            .handle_terminal_event(InputEvent::Mouse(MouseEvent {
                kind,
                column: pos.0,
                row: pos.1,
                modifiers: KeyModifiers::NONE,
            }))
            .expect("mouse event succeeds");
        if matches!(kind, MouseEventKind::Up(_)) {
            return transition;
        }
    }
    unreachable!()
}

fn send_leader_key(application: &mut Application, letter: char) {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
        )))
        .expect("begin leader");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char(letter),
            KeyModifiers::NONE,
        )))
        .expect("complete leader");
}

#[test]
fn supported_diagrams_render_as_unicode_across_widths_and_graphics_capabilities() {
    let cases = [
        (
            "flow",
            FLOW_MERMAID,
            "Flowchart",
            &["Collect", "Render"][..],
        ),
        (
            "sequence",
            SEQUENCE_MERMAID,
            "Sequence diagram",
            &["Alice", "Bob", "Request", "Reply"][..],
        ),
        (
            "state",
            STATE_MERMAID,
            "State diagram",
            &["Idle", "Running"][..],
        ),
    ];

    for (name, source, kind_label, expected_labels) in cases {
        let markdown = format!("```mermaid\n{source}\n```");
        let workspace = workspace_dir();

        for width in [NARROW_WIDTH, WIDE_WIDTH] {
            let mut baseline_rows: Option<Vec<String>> = None;
            for (mode_name, facts) in terminal_modes() {
                let (application, _) =
                    app_with_agent_markdown(workspace.path(), facts, &markdown, |_| {});
                let buffer = rendered_application_buffer(&application, width, HEIGHT);
                assert_no_graphics_or_control_leaks(&buffer);
                let rows = buffer_rows(&buffer);
                let screen = rows.join("\n");

                assert!(
                    screen.contains(&format!("{kind_label} · Show source")),
                    "{name} ({mode_name}, width={width}) missing header:\n{screen}"
                );
                assert!(
                    has_unicode_box_drawing(&screen),
                    "{name} ({mode_name}, width={width}) should render Unicode box drawing:\n{screen}"
                );
                for label in expected_labels {
                    assert!(
                        screen.contains(label),
                        "{name} ({mode_name}, width={width}) missing label {label:?}:\n{screen}"
                    );
                }

                // Graphics presence must produce identical Unicode output, never a PNG.
                if let Some(expected) = &baseline_rows {
                    assert_eq!(
                        &rows, expected,
                        "{name} at width={width} differed between text-only and {mode_name}"
                    );
                } else {
                    baseline_rows = Some(rows);
                }
            }
        }
    }
}

#[test]
fn oversized_flow_falls_back_narrow_and_reevaluates_on_resize_with_or_without_graphics() {
    let markdown = format!("```mermaid\n{OVERSIZED_FLOW_MERMAID}\n```");
    let workspace = workspace_dir();

    for (mode_name, facts) in terminal_modes() {
        let (application, _) = app_with_agent_markdown(workspace.path(), facts, &markdown, |_| {});

        // Narrow terminal: falls back to readable highlighted source with width reason.
        let narrow_buf = rendered_application_buffer(&application, NARROW_WIDTH, HEIGHT);
        assert_no_graphics_or_control_leaks(&narrow_buf);
        let narrow_screen = buffer_rows(&narrow_buf).join("\n");
        assert!(
            narrow_screen.contains("mermaid · Too wide"),
            "{mode_name} narrow should show width fallback reason:\n{narrow_screen}"
        );
        assert!(
            narrow_screen.contains("flowchart LR") && narrow_screen.contains("Ingress"),
            "{mode_name} narrow should show readable Mermaid source:\n{narrow_screen}"
        );
        assert!(
            !narrow_screen.contains("Show source"),
            "{mode_name} narrow fallback must not offer Show source:\n{narrow_screen}"
        );

        // Resize wide: re-evaluates automatically and renders Unicode diagram.
        let wide_buf = rendered_application_buffer(&application, WIDE_WIDTH, HEIGHT);
        assert_no_graphics_or_control_leaks(&wide_buf);
        let wide_screen = buffer_rows(&wide_buf).join("\n");
        assert!(
            wide_screen.contains("Flowchart · Show source"),
            "{mode_name} wide should render Unicode flowchart:\n{wide_screen}"
        );
        assert!(
            has_unicode_box_drawing(&wide_screen),
            "{mode_name} wide should draw Unicode boxes:\n{wide_screen}"
        );
        assert!(
            wide_screen.contains("Ingress") && wide_screen.contains("Render"),
            "{mode_name} wide should contain node labels:\n{wide_screen}"
        );

        // Resize narrow again: falls back to source again cleanly.
        let narrow_again =
            rendered_application_rows_at(&application, NARROW_WIDTH, HEIGHT).join("\n");
        assert!(
            narrow_again.contains("mermaid · Too wide") && narrow_again.contains("flowchart LR"),
            "{mode_name} resized narrow again should fall back to source:\n{narrow_again}"
        );
    }
}

#[test]
fn unsupported_chart_falls_back_to_readable_source_across_widths_and_graphics() {
    let markdown = format!("```mermaid\n{UNSUPPORTED_CHART_MERMAID}\n```");
    let workspace = workspace_dir();

    for width in [NARROW_WIDTH, WIDE_WIDTH] {
        for (mode_name, facts) in terminal_modes() {
            let (application, _) =
                app_with_agent_markdown(workspace.path(), facts, &markdown, |_| {});
            let buffer = rendered_application_buffer(&application, width, HEIGHT);
            assert_no_graphics_or_control_leaks(&buffer);
            let screen = buffer_rows(&buffer).join("\n");
            let normalized = screen.split_whitespace().collect::<Vec<_>>().join(" ");

            assert!(
                normalized.contains("mermaid · Unsupported diagram type: pie"),
                "{mode_name} width={width} should show unsupported reason:\n{screen}"
            );
            assert!(
                screen.contains("pie title Token share") && screen.contains("\"Input\" : 60"),
                "{mode_name} width={width} should show readable Mermaid source:\n{screen}"
            );
            assert!(
                !screen.contains("Show source"),
                "{mode_name} width={width} unsupported fallback must not show Show source:\n{screen}"
            );
        }
    }
}

#[test]
fn diagrams_toggle_independently_by_click_and_keyboard_and_preserve_original_markdown() {
    let markdown = format!("```mermaid\n{FLOW_MERMAID}\n```\n\n```mermaid\n{STATE_MERMAID}\n```");
    let workspace = workspace_dir();
    let (mut application, _) = app_with_agent_markdown(
        workspace.path(),
        TerminalFacts::unprobed(true),
        &markdown,
        |_| {},
    );

    let initial_buf = rendered_application_buffer(&application, WIDE_WIDTH, HEIGHT);
    let initial = buffer_rows(&initial_buf).join("\n");
    assert!(initial.contains("Flowchart · Show source"), "{initial}");
    assert!(initial.contains("State diagram · Show source"), "{initial}");
    assert!(!initial.contains("A[Collect] --> B[Render]"), "{initial}");
    assert!(!initial.contains("[*] --> Idle"), "{initial}");

    // Click the first diagram's header to toggle only the first diagram to source.
    left_click_at(
        &mut application,
        text_position(&initial_buf, "Flowchart · Show source"),
    );

    let after_first_click = rendered_application_buffer(&application, WIDE_WIDTH, HEIGHT);
    let screen = buffer_rows(&after_first_click).join("\n");
    assert!(
        screen.contains("mermaid · Flowchart · Show diagram"),
        "{screen}"
    );
    assert!(screen.contains("A[Collect] --> B[Render]"), "{screen}");
    assert!(screen.contains("State diagram · Show source"), "{screen}");
    assert!(!screen.contains("[*] --> Idle"), "{screen}");

    // Click the first diagram's header again to restore its Unicode drawing.
    left_click_at(
        &mut application,
        text_position(&after_first_click, "Show diagram"),
    );

    let restored = rendered_application_rows_at(&application, WIDE_WIDTH, HEIGHT).join("\n");
    assert!(restored.contains("Flowchart · Show source"), "{restored}");
    assert!(!restored.contains("A[Collect] --> B[Render]"), "{restored}");

    // Keyboard shortcut (`Ctrl+X D`) toggles the active visible diagram to source and back.
    send_leader_key(&mut application, 'd');
    let after_key = rendered_application_rows_at(&application, WIDE_WIDTH, HEIGHT).join("\n");
    assert!(
        after_key.contains("mermaid · State diagram · Show diagram")
            && after_key.contains("[*] --> Idle"),
        "Ctrl+X D should toggle the active visible diagram to source:\n{after_key}"
    );
    assert!(
        after_key.contains("Flowchart · Show source"),
        "Ctrl+X D must toggle one diagram rather than acting as a global switch:\n{after_key}"
    );

    send_leader_key(&mut application, 'd');
    let after_second_key =
        rendered_application_rows_at(&application, WIDE_WIDTH, HEIGHT).join("\n");
    assert!(
        after_second_key.contains("State diagram · Show source")
            && !after_second_key.contains("[*] --> Idle"),
        "second Ctrl+X D should switch the diagram back to Unicode:\n{after_second_key}"
    );
}

#[test]
fn streaming_mermaid_waits_for_complete_fence_then_renders_unicode() {
    let workspace = workspace_dir();
    let streaming = format!("```mermaid\n{FLOW_MERMAID}");
    let mut application =
        connected_application_with_terminal_facts(workspace.path(), TerminalFacts::unprobed(true));
    let mut settings = EffectiveSettings::default();
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    deliver_settings(&mut application, settings);

    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let agent = snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .expect("agent message");
    agent.status = MessageStatus::Streaming;
    agent.content = streaming;
    let agent_id = agent.id;
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach streaming session");

    let while_streaming = rendered_application_rows_at(&application, WIDE_WIDTH, HEIGHT).join("\n");
    assert!(
        while_streaming.contains("A[Collect] --> B[Render]")
            && !while_streaming.contains("Show source"),
        "unclosed streaming fence should remain readable source:\n{while_streaming}"
    );

    let delta = "\n```".to_owned();
    let mut updated = snapshot.clone();
    updated.revision = SessionRevision(snapshot.revision.0 + 1);
    updated
        .messages
        .iter_mut()
        .find(|message| message.id == agent_id)
        .unwrap()
        .content
        .push_str(&delta);
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::Updated(
            SessionUpdate {
                session_id: snapshot.session.id,
                revision: updated.revision,
                changes: vec![SessionChange::MessageContentAppended {
                    message_id: agent_id,
                    content: delta,
                }],
            },
        )))
        .expect("deliver closing fence delta");

    let closed = rendered_application_rows_at(&application, WIDE_WIDTH, HEIGHT).join("\n");
    assert!(
        closed.contains("Flowchart · Show source")
            && has_unicode_box_drawing(&closed)
            && !closed.contains("A[Collect] --> B[Render]"),
        "closing the fence should render Unicode immediately:\n{closed}"
    );
}

#[test]
fn visible_reasoning_renders_mermaid_and_supports_source_toggle() {
    let workspace = workspace_dir();
    let mut application =
        connected_application_with_terminal_facts(workspace.path(), TerminalFacts::unprobed(true));
    let mut settings = EffectiveSettings::default();
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    settings.transcript.compact_progress = false;
    deliver_settings(&mut application, settings);

    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    let reasoning_id = ActivityId::new();
    snapshot.activities.push(Activity::Reasoning {
        id: reasoning_id,
        turn_id,
        status: ActivityStatus::Completed,
        title: Some("Design sketch".to_owned()),
        content: format!("```mermaid\n{FLOW_MERMAID}\n```"),
        content_truncated: false,
        duration_ms: None,
    });
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: reasoning_id,
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with reasoning Mermaid");

    let buffer = rendered_application_buffer(&application, WIDE_WIDTH, HEIGHT);
    let screen = buffer_rows(&buffer).join("\n");
    assert!(
        screen.contains("Flowchart · Show source") && has_unicode_box_drawing(&screen),
        "visible reasoning should render Mermaid as Unicode:\n{screen}"
    );

    left_click_at(
        &mut application,
        text_position(&buffer, "Flowchart · Show source"),
    );
    let toggled = rendered_application_rows_at(&application, WIDE_WIDTH, HEIGHT).join("\n");
    assert!(
        toggled.contains("mermaid · Flowchart · Show diagram")
            && toggled.contains("A[Collect] --> B[Render]"),
        "reasoning diagram should toggle to source:\n{toggled}"
    );
}

#[test]
fn raw_user_prompts_and_tool_output_keep_mermaid_fences_unchanged() {
    let fenced = format!("```mermaid\n{FLOW_MERMAID}\n```");
    let workspace = workspace_dir();
    let mut application =
        connected_application_with_terminal_facts(workspace.path(), TerminalFacts::unprobed(true));
    let mut settings = EffectiveSettings::default();
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings.transcript.tool_call_visibility = ToolCallVisibility::Shown;
    settings.transcript.default_fold_posture = FoldPosture::Expanded;
    settings.transcript.compact_progress = false;
    settings.transcript.groups = GroupPosture::Off;
    deliver_settings(&mut application, settings);

    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    let turn_id = snapshot.turns[0].id;
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns[0].status = TurnStatus::Active;
    snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::User)
        .expect("user prompt")
        .content = format!("Prompt:\n{fenced}");
    snapshot
        .messages
        .iter_mut()
        .find(|message| message.role == MessageRole::Agent)
        .expect("agent message")
        .content = "Plain text answer.".to_owned();
    let tool_id = ActivityId::new();
    snapshot.activities.push(Activity::ToolCall {
        id: tool_id,
        turn_id,
        status: ActivityStatus::Completed,
        name: "read_file".to_owned(),
        server: None,
        input: "{}".to_owned(),
        input_truncated: false,
        output: format!("Tool output:\n{fenced}"),
        output_truncated: false,
        omitted_parts: 0,
        pictures: Vec::new(),
        read: None,
        progress: None,
    });
    snapshot.transcript.push(TranscriptItem::Activity {
        activity_id: tool_id,
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach session with raw prompt and tool output Mermaid");

    let rows = rendered_application_rows_at(&application, WIDE_WIDTH, HEIGHT);
    let screen = rows.join("\n");
    assert!(
        screen.contains("Prompt:") && screen.contains("Tool output:"),
        "both user prompt and tool output should be visible:\n{screen}"
    );
    assert!(
        screen.matches("```mermaid").count() >= 2
            && screen.matches("A[Collect] --> B[Render]").count() >= 2,
        "raw prompt and tool output must both keep fenced Mermaid verbatim:\n{screen}"
    );
    assert!(
        !screen.contains("Flowchart · Show source"),
        "raw prompt and tool output must never render Mermaid diagrams:\n{screen}"
    );
    assert!(
        !screen.contains("┌─────────┐"),
        "raw prompt and tool output must not draw Unicode diagram boxes:\n{screen}"
    );
}

#[test]
fn copying_rendered_mermaid_preserves_fenced_markdown_and_respects_plain_text_setting() {
    let markdown = format!("Before diagram.\n\n```mermaid\n{FLOW_MERMAID}\n```\n\nAfter diagram.");
    let workspace = workspace_dir();

    // 1. Markdown copy mode preserves the original ```mermaid fence and omits Show source chrome.
    let (mut app_md, _) = app_with_agent_markdown(
        workspace.path(),
        TerminalFacts::unprobed(true),
        &markdown,
        |settings| {
            settings.text_selection.plain_text = TextSelectionPlainText::Markdown;
        },
    );
    let buf_md = rendered_application_buffer(&app_md, WIDE_WIDTH, HEIGHT);
    let start = text_position(&buf_md, "Before diagram.");
    let after = text_position(&buf_md, "After diagram.");
    let end = (after.0 + "After diagram.".len() as u16 - 1, after.1);
    let transition = drag(&mut app_md, start, end);
    match transition {
        ApplicationTransition::CopyToClipboard(content) => {
            assert_eq!(content.text, markdown);
            assert!(
                content
                    .html
                    .as_deref()
                    .is_some_and(|html| html.contains("language-mermaid")),
                "HTML clipboard payload should retain Mermaid code block: {:?}",
                content.html
            );
        }
        other => panic!("expected CopyToClipboard, got {other:?}"),
    }

    // 2. Dragging across only the rendered diagram in Markdown mode still preserves the fence.
    let collect = text_position(&buf_md, "Collect");
    let render = text_position(&buf_md, "Render");
    let diagram_only = drag(
        &mut app_md,
        collect,
        (render.0 + "Render".len() as u16 - 1, render.1),
    );
    match diagram_only {
        ApplicationTransition::CopyToClipboard(content) => {
            assert_eq!(content.text, format!("```mermaid\n{FLOW_MERMAID}\n```"));
        }
        other => panic!("expected CopyToClipboard for diagram selection, got {other:?}"),
    }

    // 3. Visible copy mode (default) copies painted Unicode diagram text alongside prose,
    // without injecting fences, raw Mermaid source, or diagram controls.
    let (mut app_vis, _) = app_with_agent_markdown(
        workspace.path(),
        TerminalFacts::unprobed(true),
        &markdown,
        |settings| {
            settings.text_selection.plain_text = TextSelectionPlainText::Visible;
        },
    );
    let buf_vis = rendered_application_buffer(&app_vis, WIDE_WIDTH, HEIGHT);
    let start = text_position(&buf_vis, "Before diagram.");
    let after = text_position(&buf_vis, "After diagram.");
    let end = (after.0 + "After diagram.".len() as u16 - 1, after.1);
    match drag(&mut app_vis, start, end) {
        ApplicationTransition::CopyToClipboard(content) => {
            assert!(
                content.text.contains("Before diagram."),
                "{:?}",
                content.text
            );
            assert!(
                content.text.contains("After diagram."),
                "{:?}",
                content.text
            );
            assert!(
                has_unicode_box_drawing(&content.text)
                    && content.text.contains("Collect")
                    && content.text.contains("Render"),
                "Visible mode should copy painted Unicode diagram text: {:?}",
                content.text
            );
            assert!(
                !content.text.contains("flowchart TD")
                    && !content.text.contains("A[Collect] --> B[Render]"),
                "Visible mode must not dump raw Mermaid source for a rendered diagram: {:?}",
                content.text
            );
            assert!(
                !content.text.contains("```mermaid"),
                "Visible mode must not inject fences: {:?}",
                content.text
            );
            assert!(
                !content.text.contains("Show source"),
                "Visible mode must not copy diagram controls: {:?}",
                content.text
            );
        }
        other => panic!("expected CopyToClipboard, got {other:?}"),
    }

    // 4. Dragging over part of a rendered Unicode drawing in Visible mode copies only the
    // selected painted text, never the whole raw Mermaid source or fences.
    let collect = text_position(&buf_vis, "Collect");
    let partial_vis = drag(
        &mut app_vis,
        collect,
        (collect.0 + "Collect".len() as u16 - 1, collect.1),
    );
    match partial_vis {
        ApplicationTransition::CopyToClipboard(content) => {
            assert_eq!(content.text, "Collect");
            assert!(
                content.html.is_none(),
                "partial Visible drag inside a rendered diagram should stay plain text: {:?}",
                content.html
            );
        }
        other => panic!("expected CopyToClipboard for partial visible drag, got {other:?}"),
    }
}

#[test]
fn keyboard_diagram_toggle_uses_full_extent_and_ignores_offscreen_diagrams() {
    let tall_flow = concat!(
        "flowchart TD\n",
        "  A[Alpha] --> B[Bravo]\n",
        "  B --> C[Charlie]\n",
        "  C --> D[Delta]\n",
        "  D --> E[Echo]"
    );
    let tail = (0..30)
        .map(|i| format!("Trailing paragraph {i}."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let markdown = format!("```mermaid\n{tall_flow}\n```\n\n{tail}");
    let workspace = workspace_dir();
    let (mut application, _) = app_with_agent_markdown(
        workspace.path(),
        TerminalFacts::unprobed(true),
        &markdown,
        |_| {},
    );
    let short_height: u16 = 18;

    // 1. At the bottom of the transcript, no diagram intersects the viewport: Ctrl+X D is a no-op.
    let at_bottom = rendered_application_rows_at(&application, WIDE_WIDTH, short_height).join("\n");
    assert!(
        at_bottom.contains("Trailing paragraph 29.")
            && !at_bottom.contains("Show source")
            && !at_bottom.contains("Echo"),
        "expected viewport scrolled completely past the diagram:\n{at_bottom}"
    );
    send_leader_key(&mut application, 'd');

    // Scroll up until the diagram's body ("Echo") is in view, while its header stays off the top.
    let scroll_up = |app: &mut Application| {
        app.handle_terminal_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }))
        .expect("scroll up");
    };
    let mut body_only_screen = String::new();
    for _ in 0..80 {
        scroll_up(&mut application);
        let screen =
            rendered_application_rows_at(&application, WIDE_WIDTH, short_height).join("\n");
        if screen.contains("Echo") && !screen.contains("Show source") {
            body_only_screen = screen;
            break;
        }
    }
    assert!(
        body_only_screen.contains("Echo")
            && has_unicode_box_drawing(&body_only_screen)
            && !body_only_screen.contains("Show source")
            && !body_only_screen.contains("A[Alpha] --> B[Bravo]"),
        "earlier off-screen Ctrl+X D must have been a no-op, leaving the diagram rendered as Unicode with header scrolled off-screen:\n{body_only_screen}"
    );

    // 2. With header scrolled off-screen and body visible, Ctrl+X D toggles the diagram to source.
    send_leader_key(&mut application, 'd');
    for _ in 0..20 {
        scroll_up(&mut application);
    }
    let toggled = rendered_application_rows_at(&application, WIDE_WIDTH, short_height).join("\n");
    assert!(
        toggled.contains("mermaid · Flowchart · Show diagram")
            && toggled.contains("A[Alpha] --> B[Bravo]"),
        "Ctrl+X D should toggle a diagram whose header scrolled off-screen while its body stayed visible:\n{toggled}"
    );

    // Pressing Ctrl+X D again restores Unicode rendering.
    send_leader_key(&mut application, 'd');
    let restored = rendered_application_rows_at(&application, WIDE_WIDTH, short_height).join("\n");
    assert!(
        restored.contains("Flowchart · Show source") && has_unicode_box_drawing(&restored),
        "second Ctrl+X D should restore Unicode rendering:\n{restored}"
    );
}

#[test]
fn shared_mermaid_corpus_renders_portable_subset_and_falls_back_cleanly_in_tui() {
    use shaman_client_model::mermaid::corpus;

    let workspace = workspace_dir();

    // Every portable valid diagram renders as Unicode in a standard wide TUI and
    // preserves its common semantic labels plus the per-diagram Show source toggle.
    for case in corpus::PORTABLE_VALID {
        let markdown = format!("```mermaid\n{}\n```", case.source);
        let (application, _) = app_with_agent_markdown(
            workspace.path(),
            TerminalFacts::unprobed(true),
            &markdown,
            |_| {},
        );
        let buffer = rendered_application_buffer(&application, WIDE_WIDTH, 80);
        assert_no_graphics_or_control_leaks(&buffer);
        let screen = buffer_rows(&buffer).join("\n");
        let expected_header = match case.expected_title {
            Some(title) => format!("{}: {title} · Show source", case.expected_kind),
            None => format!("{} · Show source", case.expected_kind),
        };
        assert!(
            screen.contains(&expected_header),
            "portable case {} missing expected header {expected_header:?}:\n{screen}",
            case.id
        );
        assert!(
            has_unicode_box_drawing(&screen),
            "portable case {} should render Unicode box drawing:\n{screen}",
            case.id
        );
        for label in case.semantic_labels {
            assert!(
                screen.contains(label),
                "portable case {} missing semantic label {label:?} in TUI:\n{screen}",
                case.id
            );
        }
    }

    // Partial cases in TUI: styled and lenient unrecognized-statement diagrams
    // render Unicode with Show source accessible; unclosed streaming fence stays
    // readable source until the closing fence arrives.
    for case in corpus::PARTIAL {
        match case.id {
            "partial_styled_flowchart" | "partial_unrecognized_statement" => {
                let markdown = format!("```mermaid\n{}\n```", case.source);
                let (application, _) = app_with_agent_markdown(
                    workspace.path(),
                    TerminalFacts::unprobed(true),
                    &markdown,
                    |_| {},
                );
                let buffer = rendered_application_buffer(&application, WIDE_WIDTH, HEIGHT);
                assert_no_graphics_or_control_leaks(&buffer);
                let screen = buffer_rows(&buffer).join("\n");
                assert!(
                    screen.contains(&format!("{} · Show source", case.expected_kind)),
                    "partial case {} missing Show source header:\n{screen}",
                    case.id
                );
                assert!(
                    has_unicode_box_drawing(&screen),
                    "partial case {} should render Unicode box drawing:\n{screen}",
                    case.id
                );
                for label in case.semantic_labels {
                    assert!(
                        screen.contains(label),
                        "partial case {} missing label {label:?}:\n{screen}",
                        case.id
                    );
                }
            }
            "partial_unclosed_stream_prefix" => {
                let unclosed = format!("```mermaid\n{}", case.source);
                let (application, _) = app_with_agent_markdown(
                    workspace.path(),
                    TerminalFacts::unprobed(true),
                    &unclosed,
                    |_| {},
                );
                let buffer = rendered_application_buffer(&application, WIDE_WIDTH, HEIGHT);
                assert_no_graphics_or_control_leaks(&buffer);
                let screen = buffer_rows(&buffer).join("\n");
                assert!(
                    screen.contains("A[Collect] --> B[Render]") && !screen.contains("Show source"),
                    "unclosed streaming fence must remain readable source in TUI:\n{screen}"
                );
            }
            other => panic!("unhandled partial corpus case: {other}"),
        }
    }

    // Oversized corpus cases in TUI: `oversized_wide_lr_flow` falls back narrow
    // and renders inside the default 80-column wide TUI; `oversized_exceeds_tui_column`
    // (96 cols) exceeds even the 80-column transcript column and falls back with
    // width reason; >64 KiB source falls back with the size reason.
    for case in corpus::OVERSIZED {
        let markdown = format!("```mermaid\n{}\n```", case.source);
        let (application, _) = app_with_agent_markdown(
            workspace.path(),
            TerminalFacts::unprobed(true),
            &markdown,
            |_| {},
        );
        let narrow_buf = rendered_application_buffer(&application, NARROW_WIDTH, HEIGHT);
        assert_no_graphics_or_control_leaks(&narrow_buf);
        let narrow_screen = buffer_rows(&narrow_buf).join("\n");
        assert!(
            narrow_screen.contains("mermaid · Too wide") && !narrow_screen.contains("Show source"),
            "oversized case {} narrow TUI should show width fallback:\n{narrow_screen}",
            case.id
        );

        let wide_buf = rendered_application_buffer(&application, WIDE_WIDTH, HEIGHT);
        assert_no_graphics_or_control_leaks(&wide_buf);
        let wide_screen = buffer_rows(&wide_buf).join("\n");
        match case.id {
            "oversized_wide_lr_flow" => {
                assert!(
                    wide_screen.contains(&format!("{} · Show source", case.expected_kind))
                        && has_unicode_box_drawing(&wide_screen),
                    "oversized case {} wide TUI should render Unicode:\n{wide_screen}",
                    case.id
                );
                for label in case.semantic_labels {
                    assert!(
                        wide_screen.contains(label),
                        "oversized case {} wide TUI missing label {label:?}:\n{wide_screen}",
                        case.id
                    );
                }
            }
            "oversized_exceeds_tui_column" => {
                assert!(
                    wide_screen.contains("mermaid · Too wide")
                        && !wide_screen.contains("Show source"),
                    "oversized case {} exceeds 80-col TUI column and should fall back:\n{wide_screen}",
                    case.id
                );
            }
            other => panic!("unhandled oversized corpus case: {other}"),
        }
    }

    let huge_markdown = format!(
        "```mermaid\n{}\n```",
        corpus::oversized_source_bytes_flowchart()
    );
    let (mut huge_app, _) = app_with_agent_markdown(
        workspace.path(),
        TerminalFacts::unprobed(true),
        &huge_markdown,
        |_| {},
    );
    let huge_bottom_buf = rendered_application_buffer(&huge_app, WIDE_WIDTH, HEIGHT);
    assert_no_graphics_or_control_leaks(&huge_bottom_buf);
    let huge_bottom = buffer_rows(&huge_bottom_buf).join("\n");
    assert!(
        huge_bottom.contains("for byte limit check] --> N") && !huge_bottom.contains("Show source"),
        ">64 KiB source should display readable Mermaid source at bottom without Show source:\n{huge_bottom}"
    );
    let mut huge_top = String::new();
    for _ in 0..80 {
        huge_app
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::PageUp,
                KeyModifiers::NONE,
            )))
            .expect("page up");
        huge_top = rendered_application_rows_at(&huge_app, WIDE_WIDTH, HEIGHT).join("\n");
        if huge_top.contains("mermaid · Diagram is too large to render") {
            break;
        }
    }
    assert!(
        huge_top.contains("mermaid · Diagram is too large to render")
            && !huge_top.contains("Show source"),
        ">64 KiB source must show size fallback header at top in TUI:\n{huge_top}"
    );

    // Desktop-extended diagrams fall back cleanly to readable source with reason in TUI.
    for case in corpus::DESKTOP_EXTENDED {
        let markdown = format!("```mermaid\n{}\n```", case.source);
        let (application, _) = app_with_agent_markdown(
            workspace.path(),
            TerminalFacts::unprobed(true),
            &markdown,
            |_| {},
        );
        let buffer = rendered_application_buffer(&application, WIDE_WIDTH, HEIGHT);
        assert_no_graphics_or_control_leaks(&buffer);
        let screen = buffer_rows(&buffer).join("\n");
        let normalized = screen.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            normalized.contains("mermaid · Unsupported diagram type:"),
            "desktop-extended case {} should show unsupported reason in TUI:\n{screen}",
            case.id
        );
        assert!(
            !screen.contains("Show source"),
            "desktop-extended fallback must not offer Show source:\n{screen}"
        );
    }

    // Unsupported diagrams fall back to readable source without panicking.
    for case in corpus::UNSUPPORTED {
        let markdown = format!("```mermaid\n{}\n```", case.source);
        let (application, _) = app_with_agent_markdown(
            workspace.path(),
            TerminalFacts::unprobed(true),
            &markdown,
            |_| {},
        );
        let buffer = rendered_application_buffer(&application, WIDE_WIDTH, HEIGHT);
        assert_no_graphics_or_control_leaks(&buffer);
        let screen = buffer_rows(&buffer).join("\n");
        assert!(
            screen.contains("mermaid · "),
            "unsupported case {} should show fallback header with reason:\n{screen}",
            case.id
        );
        assert!(
            !screen.contains("Show source"),
            "unsupported fallback must not offer Show source:\n{screen}"
        );
    }
}

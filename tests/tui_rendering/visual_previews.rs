//! Still previews of published HTML visuals in the TUI (`#1226`, `#1211`):
//! Kitty, iTerm2, Sixel, and text-only terminals, `transcript.image_previews`
//! setting, loading and failure states, unresolved and streaming references,
//! resize re-encoding without re-fetching, scrolling without partial images,
//! overlays cleanly obscuring visuals, folded turns and hidden tool calls,
//! unplaced settled-turn visuals, and Mermaid remaining on mmdflux Unicode
//! regardless of terminal graphics capability.

use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use image::DynamicImage;
use ratatui::buffer::{Buffer, Cell};
use shaman::{
    managed_client::SessionEvent,
    protocol::{
        Activity, ActivityId, ActivityStatus, BROKER_SERVER_NAME, EffectiveSettings, Message,
        MessageId, MessageRole, MessageStatus, PUBLISH_VISUAL_TOOL, PublishVisualResult, SessionId,
        SessionReference, SessionRevision, SessionSnapshot, SessionStatus, SidebarVisibility,
        TextSelectionCopy, ToolCallVisibility, TranscriptItem, TurnId, TurnStatus, VisualId,
        VisualMeasurements,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CellSize, GraphicsProtocol,
        SemanticCommandId, TerminalFacts, VisualStill, VisualStillFailure, VisualStillRequest,
    },
};

use crate::tui_rendering::support::{
    connected_application_with_terminal_facts, deliver_settings, invoke, left_click_at,
    navigable_session_snapshot, rendered_application_frame, text_position, workspace_dir,
};

const WIDTH: u16 = 110;
const HEIGHT: u16 = 44;

/// 10×20 px cells: an 800×400 visual capped at 12 rows (240 px tall) scales to
/// 480×240 px = 48 columns × 12 rows.
const CELL: CellSize = CellSize {
    width: 10,
    height: 20,
};

const VIS_A: &str = "vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const VIS_B: &str = "vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const VIS_FOREIGN: &str = "vis_ffffffffffffffffffffffffffffffff";

const KITTY_PLACEHOLDER: char = '\u{10EEEE}';
const ITERM2_IMAGE: &str = "\x1b]1337;File=inline=1;";
const SIXEL_OPENS: &str = "\x1bP";
const SIXEL_CLOSES: &str = "\x1b\\";

const FLOW_MERMAID: &str = "flowchart TD\n  A[Collect] --> B[Render]";
const STATE_MERMAID: &str = "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Ready";

fn graphics_facts(protocol: GraphicsProtocol) -> TerminalFacts {
    TerminalFacts::unprobed(true)
        .with_cell_size(Some(CELL))
        .with_graphics_answer(protocol)
}

fn text_only_facts() -> TerminalFacts {
    TerminalFacts::unprobed(true)
}

macro_rules! in_every_protocol {
    ($($scenario:ident),+ $(,)?) => {
        mod kitty {
            $(#[test]
            fn $scenario() {
                super::$scenario(super::GraphicsProtocol::Kitty);
            })+
        }

        mod iterm2 {
            $(#[test]
            fn $scenario() {
                super::$scenario(super::GraphicsProtocol::Iterm2);
            })+
        }

        mod sixel {
            $(#[test]
            fn $scenario() {
                super::$scenario(super::GraphicsProtocol::Sixel);
            })+
        }
    };
}

in_every_protocol!(
    placed_visual_reserves_measured_rows_and_draws_still_without_layout_shift,
    image_preview_setting_toggles_between_still_and_text_only,
    failed_still_fetch_preserves_title_readable_reason_and_description,
    partially_scrolled_visual_leaves_reserved_rows_blank_and_draws_when_whole,
    overlays_obscure_intersecting_visuals_cleanly_and_restore_when_closed,
    resize_reencodes_cached_still_to_fit_without_refetching,
    unplaced_visuals_follow_settlement_hidden_work_and_turn_fold_rules,
    mermaid_stays_on_mmdflux_unicode_beside_html_visual_on_graphics_terminal,
    switching_sessions_cancels_in_flight_visual_still_fetch,
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mark {
    KittyRow,
    Iterm2Image,
    SixelImage,
    Skipped,
    Unmarked,
}

fn mark_of(cell: &Cell) -> Mark {
    let symbol = cell.symbol();
    if cell.skip {
        Mark::Skipped
    } else if symbol.contains(KITTY_PLACEHOLDER) {
        Mark::KittyRow
    } else if symbol.contains(ITERM2_IMAGE) {
        Mark::Iterm2Image
    } else if symbol.starts_with(SIXEL_OPENS) && symbol.ends_with(SIXEL_CLOSES) {
        Mark::SixelImage
    } else {
        Mark::Unmarked
    }
}

fn expected_mark(protocol: GraphicsProtocol, column: u16, row: u16) -> Mark {
    match (protocol, column, row) {
        (GraphicsProtocol::Kitty, 0, _) => Mark::KittyRow,
        (GraphicsProtocol::Iterm2, 0, 0) => Mark::Iterm2Image,
        (GraphicsProtocol::Sixel, 0, 0) => Mark::SixelImage,
        _ => Mark::Skipped,
    }
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| {
            let cell = &buffer[(x, y)];
            if mark_of(cell) == Mark::Unmarked {
                cell.symbol()
            } else {
                "#"
            }
        })
        .collect()
}

fn readable_rows(buffer: &Buffer) -> Vec<String> {
    (0..buffer.area.height)
        .map(|y| row_text(buffer, y))
        .collect()
}

fn row_of(buffer: &Buffer, needle: &str) -> u16 {
    (0..buffer.area.height)
        .find(|y| row_text(buffer, *y).contains(needle))
        .unwrap_or_else(|| {
            panic!(
                "{needle:?} not found in:\n{}",
                readable_rows(buffer).join("\n")
            )
        })
}

fn draws_no_image(buffer: &Buffer) -> bool {
    buffer
        .content()
        .iter()
        .all(|cell| mark_of(cell) == Mark::Unmarked)
}

fn graphics_bounds(buffer: &Buffer) -> Option<(u16, u16, u16, u16)> {
    let mut min_x = u16::MAX;
    let mut max_x = 0u16;
    let mut min_y = u16::MAX;
    let mut max_y = 0u16;
    let mut found = false;
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            if mark_of(&buffer[(x, y)]) != Mark::Unmarked {
                found = true;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    found.then(|| (min_x, min_y, max_x - min_x + 1, max_y - min_y + 1))
}

fn assert_still_rect(
    buffer: &Buffer,
    protocol: GraphicsProtocol,
    left: u16,
    top: u16,
    columns: u16,
    rows: u16,
) {
    for row in 0..rows {
        let y = top + row;
        let marks: Vec<Mark> = (0..columns)
            .map(|col| mark_of(&buffer[(left + col, y)]))
            .collect();
        let expected: Vec<Mark> = (0..columns)
            .map(|col| expected_mark(protocol, col, row))
            .collect();
        assert_eq!(
            marks,
            expected,
            "{protocol} row {y} (expected {columns}×{rows} at ({left}, {top})):\n{}",
            readable_rows(buffer).join("\n")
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

struct VisualFetch {
    request: VisualStillRequest,
    session: SessionReference,
    visual_id: VisualId,
}

fn take_visual_fetches(application: &mut Application) -> Vec<VisualFetch> {
    std::iter::from_fn(|| match application.take_visual_still_fetch() {
        ApplicationTransition::FetchVisualStill {
            request,
            session,
            visual_id,
        } => Some(VisualFetch {
            request,
            session,
            visual_id,
        }),
        ApplicationTransition::Continue => None,
        other => panic!("unexpected transition while draining visual fetches: {other:?}"),
    })
    .collect()
}

fn answer_visual_fetch(
    application: &mut Application,
    fetch: &VisualFetch,
    width: u32,
    height: u32,
) {
    application
        .handle_event(ApplicationEvent::VisualStill {
            request: fetch.request,
            still: VisualStill::from_image(DynamicImage::new_rgba8(width, height)),
        })
        .expect("deliver visual still");
}

fn fail_visual_fetch(
    application: &mut Application,
    fetch: &VisualFetch,
    failure: VisualStillFailure,
) {
    application
        .handle_event(ApplicationEvent::VisualStillFailed {
            request: fetch.request,
            failure,
        })
        .expect("deliver visual still failure");
}

fn scroll_transcript(application: &mut Application, kind: MouseEventKind) {
    application
        .handle_terminal_event(InputEvent::Mouse(MouseEvent {
            kind,
            column: 10,
            row: 6,
            modifiers: KeyModifiers::NONE,
        }))
        .expect("handle scroll event");
}

fn press(application: &mut Application, code: KeyCode, modifiers: KeyModifiers) {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
        .expect("handle key");
}

fn visual_id(raw: &str) -> VisualId {
    VisualId::parse(raw).expect("valid visual id")
}

fn publish_visual_activity(
    turn_id: TurnId,
    id_str: &str,
    title: &str,
    description: &str,
    width: u32,
    height: u32,
) -> Activity {
    let result = PublishVisualResult {
        visual_id: visual_id(id_str),
        title: title.to_owned(),
        description: description.to_owned(),
        markdown_reference: format!("[{title}](shaman-visual://{id_str})"),
        measurements: VisualMeasurements {
            viewport_width: width,
            content_width: width,
            content_height: height,
            captured_height: height,
            truncated: false,
            horizontal_overflow: false,
        },
        document_bytes: 2048,
        still_bytes: 16384,
        assets: Vec::new(),
    };
    Activity::ToolCall {
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        name: PUBLISH_VISUAL_TOOL.to_owned(),
        server: Some(BROKER_SERVER_NAME.to_owned()),
        input: format!("{{\"title\":\"{title}\"}}"),
        input_truncated: false,
        output: serde_json::to_string(&result).expect("serialize PublishVisualResult"),
        output_truncated: false,
        omitted_parts: 0,
        read: None,
        pictures: Vec::new(),
        progress: None,
    }
}

fn push_message(
    snapshot: &mut SessionSnapshot,
    turn_id: TurnId,
    role: MessageRole,
    status: MessageStatus,
    content: &str,
) -> MessageId {
    let id = MessageId::new();
    snapshot.messages.push(Message {
        id,
        turn_id,
        role,
        status,
        model: None,
        content: content.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        pictures: Vec::new(),
        truncated: false,
        author: None,
    });
    snapshot
        .transcript
        .push(TranscriptItem::Message { message_id: id });
    id
}

fn push_visual(
    snapshot: &mut SessionSnapshot,
    turn_id: TurnId,
    visual_id: &str,
    title: &str,
    description: &str,
    width: u32,
    height: u32,
) -> ActivityId {
    let activity = publish_visual_activity(turn_id, visual_id, title, description, width, height);
    let id = activity.id();
    snapshot.activities.push(activity);
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id: id });
    id
}

fn build_app(
    workspace: &std::path::Path,
    facts: TerminalFacts,
    edit_settings: impl FnOnce(&mut EffectiveSettings),
) -> Application {
    let mut application = connected_application_with_terminal_facts(workspace, facts);
    let mut settings = EffectiveSettings::default();
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    edit_settings(&mut settings);
    deliver_settings(&mut application, settings);
    application
}

fn base_single_turn_snapshot(
    workspace: &std::path::Path,
    turn_status: TurnStatus,
) -> SessionSnapshot {
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace, 1);
    snapshot.session.status = if turn_status == TurnStatus::Active {
        SessionStatus::Active
    } else {
        SessionStatus::Idle
    };
    snapshot.turns[0].status = turn_status;
    snapshot.messages.retain(|m| m.role == MessageRole::User);
    snapshot.activities.clear();
    let user_id = snapshot.messages[0].id;
    snapshot.transcript = vec![TranscriptItem::Message {
        message_id: user_id,
    }];
    snapshot
}

fn attach(application: &mut Application, snapshot: &SessionSnapshot) {
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach session");
}

fn placed_visual_reserves_measured_rows_and_draws_still_without_layout_shift(
    protocol: GraphicsProtocol,
) {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), graphics_facts(protocol), |_| {});
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "Latency comparison",
        "Median latency dropped from 42 ms to 18 ms after caching.",
        800,
        400,
    );
    push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!(
            "Here is the benchmark before and after.\n\n\
             [Latency comparison](shaman-visual://{VIS_A})\n\n\
             Notice the drop at p50."
        ),
    );
    attach(&mut application, &snapshot);

    // Loading frame: reserves 12 rows between title and description, requests one fetch.
    let loading = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(draws_no_image(&loading));
    let before_row = row_of(&loading, "Here is the benchmark before and after.");
    let title_row = row_of(&loading, "Visual · Latency comparison");
    let loading_row = row_of(&loading, "Loading visual preview…");
    let desc_row = row_of(
        &loading,
        "Median latency dropped from 42 ms to 18 ms after caching.",
    );
    let after_row = row_of(&loading, "Notice the drop at p50.");
    assert!(before_row < title_row);
    assert_eq!(loading_row, title_row + 1);
    assert_eq!(desc_row, loading_row + 12, "reserves exactly 12 rows");
    assert!(desc_row < after_row);

    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    assert_eq!(fetches[0].visual_id, visual_id(VIS_A));
    assert_eq!(fetches[0].session.session_id, snapshot.session.id);

    // Answer fetch and redraw: surrounding rows do NOT move and still draws at 48×12.
    answer_visual_fetch(&mut application, &fetches[0], 800, 400);
    let ready = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert_eq!(
        row_of(&ready, "Here is the benchmark before and after."),
        before_row
    );
    assert_eq!(row_of(&ready, "Visual · Latency comparison"), title_row);
    assert_eq!(
        row_of(
            &ready,
            "Median latency dropped from 42 ms to 18 ms after caching."
        ),
        desc_row,
        "layout must not shift when still lands"
    );
    assert_eq!(row_of(&ready, "Notice the drop at p50."), after_row);

    let (left, top, cols, rows) = graphics_bounds(&ready).expect("still image is drawn");
    assert_eq!((top, cols, rows), (title_row + 1, 48, 12));
    assert_still_rect(&ready, protocol, left, top, cols, rows);

    // No duplicate fetch on subsequent frames.
    assert!(take_visual_fetches(&mut application).is_empty());
}

fn image_preview_setting_toggles_between_still_and_text_only(protocol: GraphicsProtocol) {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), graphics_facts(protocol), |settings| {
        settings.transcript.image_previews = false;
    });
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "Throughput",
        "Throughput climbed 2.4x under batching.",
        800,
        400,
    );
    push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!("[Throughput](shaman-visual://{VIS_A})"),
    );
    attach(&mut application, &snapshot);

    // With image_previews = false: title + description immediately adjacent, zero fetches, zero graphics.
    let disabled = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(draws_no_image(&disabled));
    assert!(take_visual_fetches(&mut application).is_empty());
    let title_row = row_of(&disabled, "Visual · Throughput");
    let desc_row = row_of(&disabled, "Throughput climbed 2.4x under batching.");
    assert_eq!(
        desc_row,
        title_row + 1,
        "text-only setting reserves no blank image rows"
    );

    // Re-enabling image_previews starts fetching and draws the still.
    let mut settings = EffectiveSettings::default();
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings.transcript.image_previews = true;
    deliver_settings(&mut application, settings);

    let loading = rendered_application_frame(&application, WIDTH, HEIGHT);
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    assert!(
        readable_rows(&loading)
            .join("\n")
            .contains("Loading visual preview…")
    );

    answer_visual_fetch(&mut application, &fetches[0], 800, 400);
    let enabled = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(!draws_no_image(&enabled));

    // Disabling again drops the still cleanly.
    let mut off = EffectiveSettings::default();
    off.sidebar.initial_visibility = SidebarVisibility::Hidden;
    off.transcript.image_previews = false;
    deliver_settings(&mut application, off);
    let disabled_again = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(draws_no_image(&disabled_again));
    assert_eq!(
        row_of(&disabled_again, "Throughput climbed 2.4x under batching."),
        row_of(&disabled_again, "Visual · Throughput") + 1
    );
}

fn failed_still_fetch_preserves_title_readable_reason_and_description(protocol: GraphicsProtocol) {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), graphics_facts(protocol), |_| {});
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "Memory profile",
        "Heap usage stayed below 64 MiB.",
        800,
        400,
    );
    push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!("[Memory profile](shaman-visual://{VIS_A})"),
    );
    attach(&mut application, &snapshot);

    rendered_application_frame(&application, WIDTH, HEIGHT);
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    fail_visual_fetch(&mut application, &fetches[0], VisualStillFailure::NotFound);

    let failed = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(draws_no_image(&failed));
    let title_row = row_of(&failed, "Visual · Memory profile");
    let reason_row = row_of(&failed, VisualStillFailure::NotFound.message());
    let desc_row = row_of(&failed, "Heap usage stayed below 64 MiB.");
    assert_eq!(reason_row, title_row + 1);
    assert_eq!(
        desc_row,
        reason_row + 1,
        "failed state collapses dead blank rows"
    );
    assert!(take_visual_fetches(&mut application).is_empty());
}

fn partially_scrolled_visual_leaves_reserved_rows_blank_and_draws_when_whole(
    protocol: GraphicsProtocol,
) {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), graphics_facts(protocol), |_| {});
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "Scrollable chart",
        "Shows steady growth over twelve intervals.",
        800,
        400,
    );
    let filler_after = (1..=20)
        .map(|i| format!("Follow-up detail line {i}."))
        .collect::<Vec<_>>()
        .join("\n\n");
    push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!(
            "Intro paragraph.\n\n\
             [Scrollable chart](shaman-visual://{VIS_A})\n\n\
             {filler_after}"
        ),
    );
    attach(&mut application, &snapshot);

    // Render once so transcript pane geometry is recorded, then scroll to the top so the visual is wholly in view.
    rendered_application_frame(&application, WIDTH, HEIGHT);
    for _ in 0..30 {
        scroll_transcript(&mut application, MouseEventKind::ScrollUp);
    }
    rendered_application_frame(&application, WIDTH, HEIGHT);
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    answer_visual_fetch(&mut application, &fetches[0], 800, 400);

    let whole = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(!draws_no_image(&whole), "wholly visible visual draws");

    // Scroll down until the visual's title and top rows scroll past the top edge,
    // while its lower reserved rows and description remain in view.
    let mut saw_partial = false;
    for _ in 0..20 {
        scroll_transcript(&mut application, MouseEventKind::ScrollDown);
        let scrolled = rendered_application_frame(&application, WIDTH, HEIGHT);
        let text = readable_rows(&scrolled).join("\n");
        if !text.contains("Visual · Scrollable chart")
            && text.contains("Shows steady growth over twelve intervals.")
        {
            saw_partial = true;
            assert!(
                draws_no_image(&scrolled),
                "partially scrolled visual must never draw a clipped image:\n{text}"
            );
            break;
        }
    }
    assert!(saw_partial, "expected to reach a partially scrolled frame");

    // Scroll back to the top: the full still draws again.
    for _ in 0..30 {
        scroll_transcript(&mut application, MouseEventKind::ScrollUp);
    }
    let restored = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(!draws_no_image(&restored));

    // Shrink terminal height so the visual's title stands near the bottom and its
    // reserved rows clip past the bottom edge of the transcript viewport: draws nothing.
    let bottom_clipped = (12..24)
        .map(|height| rendered_application_frame(&application, WIDTH, height))
        .find(|buffer| {
            let text = readable_rows(buffer).join("\n");
            text.contains("Visual · Scrollable chart")
                && !text.contains("Shows steady growth over twelve intervals.")
        })
        .expect("some short viewport clips the bottom of the visual");
    assert!(
        draws_no_image(&bottom_clipped),
        "visual clipped at the bottom edge must leave its rows blank:\n{}",
        readable_rows(&bottom_clipped).join("\n")
    );
}

fn overlays_obscure_intersecting_visuals_cleanly_and_restore_when_closed(
    protocol: GraphicsProtocol,
) {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), graphics_facts(protocol), |_| {});
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "Overlay target",
        "Visual covered when a modal opens.",
        800,
        400,
    );
    push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!("[Overlay target](shaman-visual://{VIS_A})"),
    );
    attach(&mut application, &snapshot);

    rendered_application_frame(&application, WIDTH, HEIGHT);
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    answer_visual_fetch(&mut application, &fetches[0], 800, 400);

    // At a compact height where centered overlays intersect the visual still.
    const OVERLAY_HEIGHT: u16 = 26;
    let uncovered = rendered_application_frame(&application, WIDTH, OVERLAY_HEIGHT);
    assert!(!draws_no_image(&uncovered));

    for open in [
        SemanticCommandId::SessionList,
        SemanticCommandId::ThemeList,
        SemanticCommandId::SettingsOpen,
    ] {
        invoke(&mut application, open);
        let covered = rendered_application_frame(&application, WIDTH, OVERLAY_HEIGHT);
        assert!(
            draws_no_image(&covered),
            "{open:?} intersecting the visual still must leave its cells blank:\n{}",
            readable_rows(&covered).join("\n")
        );
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    }

    // Closing the overlay restores the still.
    let restored = rendered_application_frame(&application, WIDTH, OVERLAY_HEIGHT);
    assert!(!draws_no_image(&restored));

    // Sidebar stands beside the main view rather than over it, so the still shifts over and draws.
    invoke(&mut application, SemanticCommandId::SidebarToggle);
    let with_sidebar = rendered_application_frame(&application, 120, HEIGHT);
    assert!(
        !draws_no_image(&with_sidebar),
        "sidebar beside main view leaves visual still drawn"
    );
}

fn resize_reencodes_cached_still_to_fit_without_refetching(protocol: GraphicsProtocol) {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), graphics_facts(protocol), |_| {});
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "Responsive dashboard",
        "Scales smoothly across terminal widths.",
        800,
        400,
    );
    push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!("[Responsive dashboard](shaman-visual://{VIS_A})"),
    );
    attach(&mut application, &snapshot);

    rendered_application_frame(&application, WIDTH, HEIGHT);
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    answer_visual_fetch(&mut application, &fetches[0], 800, 400);

    // Wide frame: 48×12.
    let wide = rendered_application_frame(&application, WIDTH, HEIGHT);
    let (wide_left, wide_top, wide_cols, wide_rows) =
        graphics_bounds(&wide).expect("wide frame draws still");
    assert_eq!((wide_cols, wide_rows), (48, 12));
    assert_still_rect(&wide, protocol, wide_left, wide_top, wide_cols, wide_rows);

    // Narrower frame (width = 40): still shrinks to fit inside narrow width with ZERO re-fetch.
    let narrow = rendered_application_frame(&application, 40, HEIGHT);
    assert!(
        take_visual_fetches(&mut application).is_empty(),
        "resizing must reuse cached decoded still without re-fetching"
    );
    let (narrow_left, narrow_top, narrow_cols, narrow_rows) =
        graphics_bounds(&narrow).expect("narrow frame draws resized still");
    assert!(
        narrow_cols < wide_cols && narrow_rows < wide_rows,
        "expected smaller dimensions on narrow resize: wide=({wide_cols}×{wide_rows}) narrow=({narrow_cols}×{narrow_rows})"
    );
    assert!(
        narrow_left + narrow_cols <= 40,
        "resized still stays strictly within terminal width"
    );
    assert_still_rect(
        &narrow,
        protocol,
        narrow_left,
        narrow_top,
        narrow_cols,
        narrow_rows,
    );

    // Resizing back to wide restores 48×12 without re-fetching.
    let wide_again = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(take_visual_fetches(&mut application).is_empty());
    let (_, _, restored_cols, restored_rows) =
        graphics_bounds(&wide_again).expect("wide again draws still");
    assert_eq!((restored_cols, restored_rows), (48, 12));
}

fn unplaced_visuals_follow_settlement_hidden_work_and_turn_fold_rules(protocol: GraphicsProtocol) {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), graphics_facts(protocol), |settings| {
        settings.transcript.tool_call_visibility = ToolCallVisibility::Hidden;
    });

    // 1. Active turn with published visual not yet placed -> NO unplaced fallback while streaming.
    let mut active = base_single_turn_snapshot(workspace.path(), TurnStatus::Active);
    let turn_id = active.turns[0].id;
    push_visual(
        &mut active,
        turn_id,
        VIS_A,
        "Hidden interim chart",
        "Published during work and referenced only in an interim note.",
        240,
        120,
    );
    push_message(
        &mut active,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!("Interim check: [Hidden interim chart](shaman-visual://{VIS_A})"),
    );
    push_message(
        &mut active,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        "Final summary without a direct link.",
    );
    attach(&mut application, &active);

    // 2. Settle turn (Turn Fold defaults to closed): interim reference is folded away, so
    //    UnplacedVisual MUST appear below the final answer even with Tool Calls hidden!
    let mut settled = active.clone();
    settled.session.status = SessionStatus::Idle;
    settled.turns[0].status = TurnStatus::Completed;
    settled.messages.last_mut().expect("final message").status = MessageStatus::Completed;
    settled.revision = SessionRevision(2);
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            settled.clone(),
        )))
        .expect("deliver settled snapshot");

    let folded_loading = rendered_application_frame(&application, WIDTH, HEIGHT);
    let text = readable_rows(&folded_loading).join("\n");
    assert!(
        text.contains("Final summary without a direct link.")
            && text.contains("Visual · Hidden interim chart")
            && text.contains("Published during work and referenced only in an interim note."),
        "unplaced visual stays visible outside folded turn and hidden tool calls:\n{text}"
    );
    assert_eq!(
        text.matches("Visual · Hidden interim chart").count(),
        1,
        "single visible visual when turn fold is closed"
    );
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    answer_visual_fetch(&mut application, &fetches[0], 240, 120);

    let folded_ready = rendered_application_frame(&application, WIDTH, HEIGHT);
    let (left, top, cols, rows) =
        graphics_bounds(&folded_ready).expect("unplaced visual draws still when fold closed");
    assert_eq!((cols, rows), (24, 6));
    assert_still_rect(&folded_ready, protocol, left, top, cols, rows);

    // 3. Expand the Turn Fold (enable tool calls so the fold header is present and click it):
    //    disclosed interim message now shows the visual inline and suppresses the duplicate fallback!
    let mut show_tools = EffectiveSettings::default();
    show_tools.sidebar.initial_visibility = SidebarVisibility::Hidden;
    show_tools.transcript.tool_call_visibility = ToolCallVisibility::Shown;
    deliver_settings(&mut application, show_tools);

    let with_fold = rendered_application_frame(&application, WIDTH, HEIGHT);
    let fold_pos = text_position(&with_fold, "✓ Worked");
    left_click_at(&mut application, fold_pos);

    let expanded = rendered_application_frame(&application, WIDTH, HEIGHT);
    let expanded_text = readable_rows(&expanded).join("\n");
    assert!(
        expanded_text.contains("Interim check: Hidden interim chart"),
        "expanded turn fold discloses interim message:\n{expanded_text}"
    );
    assert_eq!(
        expanded_text
            .matches("Visual · Hidden interim chart")
            .count(),
        1,
        "expanding turn fold must NOT duplicate the visual as both inline and unplaced:\n{expanded_text}"
    );
    assert!(
        !draws_no_image(&expanded),
        "disclosed inline visual inside expanded turn fold draws its still"
    );

    // 4. Failed turn with unplaced publication keeps the visual at turn end.
    let mut failed_turn = base_single_turn_snapshot(workspace.path(), TurnStatus::Failed);
    let failed_turn_id = failed_turn.turns[0].id;
    push_visual(
        &mut failed_turn,
        failed_turn_id,
        VIS_B,
        "Partial run",
        "Captured before the turn failed.",
        240,
        120,
    );
    attach(&mut application, &failed_turn);
    rendered_application_frame(&application, WIDTH, HEIGHT);
    let failed_fetches = take_visual_fetches(&mut application);
    assert_eq!(failed_fetches.len(), 1);
    answer_visual_fetch(&mut application, &failed_fetches[0], 240, 120);
    let failed_frame = rendered_application_frame(&application, WIDTH, HEIGHT);
    let failed_text = readable_rows(&failed_frame).join("\n");
    assert!(failed_text.contains("Visual · Partial run"));
    assert!(failed_text.contains("Captured before the turn failed."));
    assert!(!draws_no_image(&failed_frame));
}

fn mermaid_stays_on_mmdflux_unicode_beside_html_visual_on_graphics_terminal(
    protocol: GraphicsProtocol,
) {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), graphics_facts(protocol), |_| {});
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "Latency chart",
        "HTML still preview beside two Mermaid diagrams.",
        240,
        120,
    );
    push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!(
            "```mermaid\n{FLOW_MERMAID}\n```\n\n\
             [Latency chart](shaman-visual://{VIS_A})\n\n\
             ```mermaid\n{STATE_MERMAID}\n```"
        ),
    );
    attach(&mut application, &snapshot);

    rendered_application_frame(&application, WIDTH, HEIGHT);
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(
        fetches.len(),
        1,
        "only the HTML visual requests a still fetch — never Mermaid"
    );
    assert_eq!(fetches[0].visual_id, visual_id(VIS_A));
    answer_visual_fetch(&mut application, &fetches[0], 240, 120);

    let frame = rendered_application_frame(&application, WIDTH, 56);
    let text = readable_rows(&frame).join("\n");
    assert!(
        text.contains("Flowchart · Show source")
            && text.contains("State diagram · Show source")
            && has_unicode_box_drawing(&text),
        "Mermaid diagrams render as mmdflux Unicode on {protocol}:\n{text}"
    );

    // Graphics marks appear ONLY in the HTML visual's 24×6 area — zero marks in either Mermaid diagram!
    let visual_title_row = row_of(&frame, "Visual · Latency chart");
    let (left, top, cols, rows) = graphics_bounds(&frame).expect("HTML visual still draws");
    assert_eq!((top, cols, rows), (visual_title_row + 1, 24, 6));
    assert_still_rect(&frame, protocol, left, top, cols, rows);

    // Clicking the SECOND Mermaid diagram's toggle toggles only diagram 1 (verifying Mermaid index offset).
    let second_toggle = text_position(&frame, "State diagram · Show source");
    left_click_at(&mut application, second_toggle);
    let toggled = rendered_application_frame(&application, WIDTH, 56);
    let toggled_text = readable_rows(&toggled).join("\n");
    assert!(
        toggled_text.contains("Flowchart · Show source")
            && toggled_text.contains("mermaid · State diagram · Show diagram")
            && toggled_text.contains("Idle --> Ready"),
        "second Mermaid diagram toggles independently after an HTML visual:\n{toggled_text}"
    );
}

fn switching_sessions_cancels_in_flight_visual_still_fetch(protocol: GraphicsProtocol) {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), graphics_facts(protocol), |_| {});
    let mut first = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = first.turns[0].id;
    push_visual(
        &mut first,
        turn_id,
        VIS_A,
        "First session chart",
        "From the first session.",
        240,
        120,
    );
    push_message(
        &mut first,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!("[First session chart](shaman-visual://{VIS_A})"),
    );
    attach(&mut application, &first);

    rendered_application_frame(&application, WIDTH, HEIGHT);
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    assert!(application.awaits_visual_still(fetches[0].request));

    // Attach a second session: first fetch is no longer awaited.
    let second = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    attach(&mut application, &second);
    assert!(!application.awaits_visual_still(fetches[0].request));
}

#[test]
fn text_only_terminal_shows_title_description_and_unresolved_labels_without_fetching() {
    let workspace = workspace_dir();
    let mut application = build_app(workspace.path(), text_only_facts(), |_| {});
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "CPU breakdown",
        "Parser accounts for 62% of total time.",
        800,
        400,
    );
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_B,
        "Unplaced allocations",
        "Peak allocations occurred during indexing.",
        600,
        300,
    );
    push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!(
            "Before the visual.\n\n\
             [CPU breakdown](shaman-visual://{VIS_A})\n\n\
             [Foreign chart](shaman-visual://{VIS_FOREIGN})\n\n\
             See [Missing inline](shaman-visual://vis_00000000000000000000000000000000) in prose.\n\n\
             <div>Raw HTML stays plain text</div>"
        ),
    );
    attach(&mut application, &snapshot);

    let frame = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(draws_no_image(&frame));
    assert!(
        take_visual_fetches(&mut application).is_empty(),
        "text-only terminal never requests visual stills"
    );

    let text = readable_rows(&frame).join("\n");
    assert!(text.contains("Before the visual."), "{text}");
    assert!(text.contains("Visual · CPU breakdown"), "{text}");
    assert!(
        text.contains("Parser accounts for 62% of total time."),
        "{text}"
    );
    assert!(
        text.contains("Foreign chart · visual unavailable"),
        "{text}"
    );
    assert!(text.contains("See Missing inline in prose."), "{text}");
    assert!(text.contains("Visual · Unplaced allocations"), "{text}");
    assert!(
        text.contains("Peak allocations occurred during indexing."),
        "{text}"
    );
    assert!(
        !text.contains("shaman-visual://"),
        "raw shaman-visual URIs never leak as visible chrome:\n{text}"
    );
    assert!(!text.contains("Loading visual preview"), "{text}");
}

#[test]
fn streaming_partial_visual_reference_waits_for_complete_link_before_placing_or_fetching() {
    let workspace = workspace_dir();
    let mut application = build_app(
        workspace.path(),
        graphics_facts(GraphicsProtocol::Kitty),
        |_| {},
    );
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Active);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "Live chart",
        "Appears once the link completes.",
        240,
        120,
    );
    let msg_id = push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        &format!("Opening [Live chart](shaman-visual://{VIS_A}"),
    );
    attach(&mut application, &snapshot);

    let partial = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(draws_no_image(&partial));
    assert!(
        take_visual_fetches(&mut application).is_empty(),
        "incomplete link must not fetch or place a visual"
    );

    // Complete the Markdown link while still streaming: visual places immediately!
    let mut complete = snapshot.clone();
    complete
        .messages
        .iter_mut()
        .find(|m| m.id == msg_id)
        .expect("agent message")
        .content = format!("Opening\n\n[Live chart](shaman-visual://{VIS_A})");
    complete.revision = SessionRevision(2);
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(complete)))
        .expect("deliver completed reference");

    let placed = rendered_application_frame(&application, WIDTH, HEIGHT);
    assert!(
        readable_rows(&placed)
            .join("\n")
            .contains("Visual · Live chart")
    );
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    assert_eq!(fetches[0].visual_id, visual_id(VIS_A));
}

#[test]
fn kitty_iterm2_and_sixel_reserve_and_cover_the_same_cells_for_html_visuals() {
    let workspace = workspace_dir();
    let normalized_frames = |protocol: GraphicsProtocol| -> Vec<Vec<String>> {
        let mut application = build_app(workspace.path(), graphics_facts(protocol), |_| {});
        let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
        let turn_id = snapshot.turns[0].id;
        push_visual(
            &mut snapshot,
            turn_id,
            VIS_A,
            "Parity chart",
            "Identical reservation across every graphics protocol.",
            800,
            400,
        );
        push_message(
            &mut snapshot,
            turn_id,
            MessageRole::Agent,
            MessageStatus::Completed,
            &format!("[Parity chart](shaman-visual://{VIS_A})"),
        );
        attach(&mut application, &snapshot);

        let mut frames = Vec::new();
        // 1. Loading
        frames.push(readable_rows(&rendered_application_frame(
            &application,
            WIDTH,
            HEIGHT,
        )));
        let fetches = take_visual_fetches(&mut application);
        answer_visual_fetch(&mut application, &fetches[0], 800, 400);
        // 2. Ready wide
        frames.push(readable_rows(&rendered_application_frame(
            &application,
            WIDTH,
            HEIGHT,
        )));
        // 3. Ready narrow (resized)
        frames.push(readable_rows(&rendered_application_frame(
            &application,
            40,
            HEIGHT,
        )));
        // 4. Obscured by overlay
        invoke(&mut application, SemanticCommandId::SessionList);
        frames.push(readable_rows(&rendered_application_frame(
            &application,
            WIDTH,
            26,
        )));
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
        frames
    };

    let kitty = normalized_frames(GraphicsProtocol::Kitty);
    assert!(
        kitty[1].iter().any(|row| row.contains('#')),
        "ready frame draws graphics cells"
    );
    for protocol in [GraphicsProtocol::Iterm2, GraphicsProtocol::Sixel] {
        assert_eq!(normalized_frames(protocol), kitty, "{protocol} parity");
    }
}

#[test]
fn copying_across_rendered_visual_skips_reserved_still_rows() {
    let workspace = workspace_dir();
    let mut application = build_app(
        workspace.path(),
        graphics_facts(GraphicsProtocol::Kitty),
        |settings| {
            settings.text_selection.copy = TextSelectionCopy::Release;
        },
    );
    let mut snapshot = base_single_turn_snapshot(workspace.path(), TurnStatus::Completed);
    let turn_id = snapshot.turns[0].id;
    push_visual(
        &mut snapshot,
        turn_id,
        VIS_A,
        "Copyable chart",
        "Meaningful summary stays intact.",
        800,
        400,
    );
    push_message(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        &format!("[Copyable chart](shaman-visual://{VIS_A})"),
    );
    attach(&mut application, &snapshot);

    rendered_application_frame(&application, WIDTH, HEIGHT);
    let fetches = take_visual_fetches(&mut application);
    assert_eq!(fetches.len(), 1);
    answer_visual_fetch(&mut application, &fetches[0], 800, 400);

    let ready = rendered_application_frame(&application, WIDTH, HEIGHT);
    let start = text_position(&ready, "Copyable chart");
    let end_anchor = text_position(&ready, "intact.");
    let end = (end_anchor.0 + "intact.".len() as u16 - 1, end_anchor.1);

    let mouse = |kind: MouseEventKind, pos: (u16, u16)| {
        InputEvent::Mouse(MouseEvent {
            kind,
            column: pos.0,
            row: pos.1,
            modifiers: KeyModifiers::NONE,
        })
    };
    application
        .handle_terminal_event(mouse(MouseEventKind::Down(MouseButton::Left), start))
        .expect("mouse down");
    application
        .handle_terminal_event(mouse(MouseEventKind::Drag(MouseButton::Left), end))
        .expect("mouse drag");
    let copied = match application
        .handle_terminal_event(mouse(MouseEventKind::Up(MouseButton::Left), end))
        .expect("mouse up")
    {
        ApplicationTransition::CopyToClipboard(content) => content.text,
        other => panic!("expected clipboard copy, got {other:?}"),
    };
    assert_eq!(
        copied, "Copyable chart\nMeaningful summary stays intact.",
        "reserved still rows are chrome and must not insert blank lines into copies"
    );
}

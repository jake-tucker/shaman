//! Headless accessibility-tree, Transcript keyboard-walk, Announcement, Intervention-arrival,
//! and Reduce Motion tests (spec E16, issue #894).

use std::cell::Cell;
use std::rc::Rc;

use rune::rune_json::Value;
use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::SessionEvent;
use shaman_client_model::keys::{FocusedSurface, KeySurface};
use shaman_client_model::notice::NoticeSeverity;
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::RuntimeEvent;
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, Answer, Approval, ApprovalId, ApprovalOutcome,
    ApprovalSubject, AttachmentBinding, AttachmentDescriptor, AttachmentId, AttachmentKind,
    Decision, GroupPosture, Message, MessageId, MessagePicture, MessageRole, MessageStatus,
    ModelAttribution, ModelId, PictureNaming, PictureOutcome, Prompt, PromptDelivery, PromptId,
    PromptOrder, PromptStatus, ProviderId, Question, QuestionAnswer, Questionnaire,
    QuestionnaireId, QuestionnaireOutcome, SessionChange, SessionRevision, SessionTimestamp,
    SessionUpdate, TranscriptItem, Turn, TurnId, TurnStatus,
};

use super::reading::worked;
use super::{conversation, message_key, reading, reading_under};
use crate::approval::APPROVAL_PANEL_KEY;
use crate::composer::queue::QUEUED_PROMPTS_KEY;
use crate::fixtures;
use crate::notice_strip::{StripNotice, StripNoticeId, StripNoticeKind};
use crate::pictures::{inline_image_key, message_tile_key, tool_call_picture_key};
use crate::platform::Platform;
use crate::questionnaire::QUESTIONNAIRE_PANEL_KEY;
use crate::subagent::SUBAGENT_BAR_KEY;
use crate::testing::{find, hand};
use crate::transcript::{LATEST, WORKING_INDICATOR, marker_key, message_focus_key, opened_key};
use crate::window::{SessionClock, Window};

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

const SHIFT: Mods = Mods {
    shift: true,
    ..BARE
};

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn settle_frames(rt: &mut Runtime<Window>) {
    for _ in 0..10 {
        rt.frame(0.016);
    }
}

fn focused_key(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

/// Recursively finds the first accessibility node in `node` whose `"key"` matches `key`.
fn a11y_find<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(Value::as_str) == Some(key) {
        return Some(node);
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            if let Some(found) = a11y_find(child, key) {
                return Some(found);
            }
        }
    }
    None
}

/// Returns the root window's announcer node (`role == "status"` with no `"key"`).
fn a11y_announcer(tree: &Value) -> &Value {
    tree.get("children")
        .and_then(Value::as_array)
        .and_then(|children| {
            children.iter().find(|child| {
                child.get("role").and_then(Value::as_str) == Some("status")
                    && child.get("key").is_none()
            })
        })
        .expect("root accessibility tree always carries Rune's announcer status node")
}

/// The announcer's spoken words, stripping Rune's repeat-busting trailing zero-width space.
fn announced_words(tree: &Value) -> Option<String> {
    a11y_announcer(tree)
        .get("name")
        .and_then(Value::as_str)
        .map(|s| s.trim_end_matches('\u{200B}').to_owned())
}

fn a11y_states(node: &Value) -> Vec<&str> {
    node.get("states")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn fold_key(turn_id: TurnId) -> String {
    UnitKey::TurnFold(turn_id).to_string()
}

fn activity_key(activity_id: ActivityId) -> String {
    UnitKey::Activity(activity_id).to_string()
}

fn group_key(first_activity: ActivityId) -> String {
    UnitKey::Group(first_activity).to_string()
}

fn image_descriptor(id: AttachmentId) -> AttachmentDescriptor {
    AttachmentDescriptor {
        id,
        mime_type: "image/png".to_owned(),
        byte_length: 128,
        kind: AttachmentKind::Image {
            width: 64,
            height: 64,
        },
    }
}

#[test]
fn shift_tab_from_draft_lands_on_queue_then_transcript_latest_row_and_is_one_tab_stop() {
    let (mut snapshot, _) = conversation("Queued walk", 3);
    let last_msg = snapshot.messages.last().unwrap().id;
    let prompt_id = PromptId::new();
    snapshot.prompts.push(Prompt {
        id: prompt_id,
        text: "Follow up after this".to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        status: PromptStatus::Pending,
        admission_order: PromptOrder(10),
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });

    let (mut rt, _) = reading(&snapshot);
    settle_frames(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

    // Shift+Tab from draft lands on queued Prompts first.
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(QUEUED_PROMPTS_KEY),
        "Shift+Tab from draft lands on queued Prompts when present"
    );
    assert_eq!(rt.state.model.key_surface(), KeySurface::QueuedPrompts);

    // Next Shift+Tab lands on the Transcript's latest row.
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_focus_key(&message_key(last_msg)).as_str()),
        "Shift+Tab from queue lands on the Transcript's latest row"
    );
    assert_eq!(rt.state.model.key_surface(), KeySurface::Transcript);

    // Tab forward leaves the Transcript in a single Tab stop back to queued Prompts, then draft.
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(QUEUED_PROMPTS_KEY),
        "Transcript is a single Tab stop before queued Prompts"
    );
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

    // Without queued Prompts: Shift+Tab from draft lands directly on the Transcript's latest row.
    let (plain_snapshot, _) = conversation("No queue", 3);
    let plain_last = plain_snapshot.messages.last().unwrap().id;
    let (mut rt_plain, _) = reading(&plain_snapshot);
    settle_frames(&mut rt_plain);
    assert_eq!(focused_key(&rt_plain).as_deref(), Some("composer"));
    send_key(&mut rt_plain, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt_plain).as_deref(),
        Some(message_focus_key(&message_key(plain_last)).as_str()),
        "Shift+Tab from draft with no queue lands directly on Transcript's latest row"
    );
    assert_eq!(rt_plain.state.model.key_surface(), KeySurface::Transcript);
    send_key(&mut rt_plain, Key::Tab, BARE);
    assert_eq!(focused_key(&rt_plain).as_deref(), Some("composer"));
}

#[test]
fn walking_down_keeps_each_message_above_the_pinned_working_line() {
    let (mut snapshot, _) = conversation("Reading down", 25);
    snapshot.session.working_since = Some(SessionTimestamp(1_000));
    let (mut rt, _) = reading(&snapshot);
    send_key(&mut rt, Key::Tab, SHIFT);
    send_key(&mut rt, Key::Home, BARE);
    super::frames(&mut rt, 45);
    for message in snapshot.messages.iter().skip(1).take(14) {
        send_key(&mut rt, Key::Down, BARE);
        super::frames(&mut rt, 25);
        let row = crate::testing::rect(&rt, &message_key(message.id));
        let indicator = crate::testing::rect(&rt, WORKING_INDICATOR);
        assert!(
            row.bottom() <= indicator.y + 1.0,
            "{row:?} hidden by {indicator:?}"
        );
    }
}

#[test]
fn focusing_the_visible_working_indicator_preserves_the_readers_place_until_end() {
    let (mut snapshot, _) = conversation("Reading back", 25);
    snapshot.session.working_since = Some(SessionTimestamp(1_000));
    let (mut rt, _) = reading(&snapshot);
    send_key(&mut rt, Key::PageUp, BARE);
    super::frames(&mut rt, 40);
    assert!(find(&rt, LATEST).is_some());
    rt.update(|w, tx| assert!(w.run_command(SemanticCommandId::TranscriptFocus, tx)));
    super::frames(&mut rt, 40);
    assert_eq!(focused_key(&rt).as_deref(), Some(WORKING_INDICATOR));
    assert!(find(&rt, LATEST).is_some());
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(focused_key(&rt).as_deref(), Some(WORKING_INDICATOR));
    assert!(find(&rt, LATEST).is_some());
    send_key(&mut rt, Key::End, BARE);
    super::frames(&mut rt, 40);
    assert!(find(&rt, LATEST).is_none());
}

#[test]
fn follow_latest_from_a_transcript_row_lands_on_the_working_indicator() {
    let (mut snapshot, _) = conversation("Follow with the keyboard", 35);
    snapshot.session.working_since = Some(SessionTimestamp(1_000));
    for platform in Platform::ALL {
        let (mut rt, _) = reading(&snapshot);
        rt.update(|window, _| window.platform = platform);
        send_key(&mut rt, Key::Tab, SHIFT);
        settle_frames(&mut rt);
        assert_eq!(focused_key(&rt).as_deref(), Some(WORKING_INDICATOR));
        send_key(&mut rt, Key::Home, BARE);
        super::frames(&mut rt, 40);
        assert!(find(&rt, LATEST).is_some());
        match platform {
            Platform::Mac => send_key(&mut rt, Key::Down, Mods { cmd: true, ..BARE }),
            _ => send_key(&mut rt, Key::End, Mods { ctrl: true, ..BARE }),
        }
        super::frames(&mut rt, 45);
        assert_eq!(focused_key(&rt).as_deref(), Some(WORKING_INDICATOR));
        assert!(find(&rt, LATEST).is_none());
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    }
}

#[test]
fn arrows_home_end_mount_virtual_rows_and_esc_and_focus_transcript_work() {
    // 60 turns = 120 rows: far taller than the 800pt viewport so early rows start unmounted.
    let (snapshot, _) = conversation("Long transcript", 60);
    let first_msg = snapshot.messages.first().unwrap().id;
    let second_msg = snapshot.messages[1].id;
    let prev_msg = snapshot.messages[snapshot.messages.len() - 2].id;
    let last_msg = snapshot.messages.last().unwrap().id;

    let (mut rt, _) = reading(&snapshot);
    settle_frames(&mut rt);

    assert!(
        find(&rt, &message_key(first_msg)).is_none(),
        "first row starts unmounted while scrolled to the foot of a 120-row Transcript"
    );
    assert!(find(&rt, &message_key(last_msg)).is_some());

    // "Focus transcript" lands on the latest row.
    let mut handled = false;
    rt.update(|w, tx| handled = w.run_command(SemanticCommandId::TranscriptFocus, tx));
    rt.frame(0.0);
    settle_frames(&mut rt);
    assert!(handled, "Focus transcript command is handled");
    assert_eq!(rt.state.model.key_surface(), KeySurface::Transcript);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_focus_key(&message_key(last_msg)).as_str()),
        "Focus transcript lands on the latest row"
    );

    // ↑ moves up one row; ↓ moves back down.
    send_key(&mut rt, Key::Up, BARE);
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_key(prev_msg).as_str())
    );
    send_key(&mut rt, Key::Down, BARE);
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_focus_key(&message_key(last_msg)).as_str())
    );

    // On macOS, ⌃P and ⌃N step too.
    rt.update(|w, _| w.platform = Platform::Mac);
    rt.frame(0.0);
    send_key(&mut rt, Key::Command('p'), Mods { ctrl: true, ..BARE });
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_key(prev_msg).as_str()),
        "macOS Ctrl+P moves to previous row"
    );

    // Home jumps to row 0, mounting the previously unmounted first row and focusing it.
    send_key(&mut rt, Key::Home, BARE);
    settle_frames(&mut rt);
    assert!(
        find(&rt, &message_key(first_msg)).is_some(),
        "Home mounts the first row of a virtualized Transcript"
    );
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_key(first_msg).as_str()),
        "Home focuses the first row"
    );

    // ↓ steps from row 0 to row 1.
    send_key(&mut rt, Key::Down, BARE);
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_focus_key(&message_key(second_msg)).as_str())
    );

    // Opening Command Palette from row 1 and dismissing with Esc restores focus to row 1.
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::CommandPaletteOpen, tx);
    });
    rt.frame(0.0);
    assert!(rt.state.model.command_palette().is_open());
    send_key(&mut rt, Key::Escape, BARE);
    settle_frames(&mut rt);
    assert!(!rt.state.model.command_palette().is_open());
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_focus_key(&message_key(second_msg)).as_str()),
        "dismissing Command Palette restores focus to the visited Transcript row"
    );

    // End jumps all the way back to the last row, mounting and focusing it.
    send_key(&mut rt, Key::End, BARE);
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_focus_key(&message_key(last_msg)).as_str()),
        "End mounts and focuses the latest row"
    );

    // Esc returns the keys to the composer.
    send_key(&mut rt, Key::Escape, BARE);
    settle_frames(&mut rt);
    assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
}

#[test]
fn return_and_space_activate_turn_fold_disclosed_group_and_activity() {
    let (snapshot, turn_id, [tool, command, _edit]) = worked();
    let (mut rt, _) = reading(&snapshot);
    settle_frames(&mut rt);

    // Shift+Tab into Transcript (lands on Agent answer), then ↑ onto the Turn Fold marker.
    send_key(&mut rt, Key::Tab, SHIFT);
    send_key(&mut rt, Key::Up, BARE);
    let fold = fold_key(turn_id);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(marker_key(&fold).as_str()),
        "↑ from answer lands on the Turn Fold marker"
    );
    let tree = rt.accessibility_json();
    let marker_node = a11y_find(&tree, &marker_key(&fold)).expect("fold marker in a11y tree");
    assert!(a11y_states(marker_node).contains(&"collapsed"));

    // Return opens the Turn Fold in place; focus stays on the marker and state flips to expanded.
    send_key(&mut rt, Key::Enter, BARE);
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(marker_key(&fold).as_str())
    );
    let tree = rt.accessibility_json();
    let marker_node = a11y_find(&tree, &marker_key(&fold)).expect("fold marker in a11y tree");
    assert!(a11y_states(marker_node).contains(&"expanded"));

    // ↓ steps right into the disclosed Group inside the open Turn Fold.
    send_key(&mut rt, Key::Down, BARE);
    settle_frames(&mut rt);
    let grp = group_key(tool);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(grp.as_str()),
        "↓ from open Turn Fold steps into its disclosed Group"
    );

    // Space opens the Group in place.
    send_key(&mut rt, Key::Text(" ".into()), BARE);
    settle_frames(&mut rt);
    let tree = rt.accessibility_json();
    let grp_node = a11y_find(&tree, &grp).expect("group node in a11y tree");
    assert!(a11y_states(grp_node).contains(&"expanded"));

    // ↓ twice reaches the Command member inside the Group; Return opens its output in place.
    send_key(&mut rt, Key::Down, BARE);
    send_key(&mut rt, Key::Down, BARE);
    settle_frames(&mut rt);
    let cmd = activity_key(command);
    assert_eq!(focused_key(&rt).as_deref(), Some(cmd.as_str()));
    assert!(find(&rt, &opened_key(&cmd)).is_none());

    send_key(&mut rt, Key::Enter, BARE);
    settle_frames(&mut rt);
    assert!(
        find(&rt, &opened_key(&cmd)).is_some(),
        "Return on an Activity opens it in place"
    );

    // Tabbing away leaves the Transcript in ONE Tab stop even with open Turn Fold & Group!
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("composer"),
        "even with open Turn Fold and Group, Transcript remains a single Tab stop"
    );
}

#[test]
fn accessibility_tree_reports_every_row_kind_roles_names_states_and_positions() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Accessibility showcase");

    // Settled Turn 1: Prompt with 2 attachments, Turn Fold, Agent Message with model + pictures + >400B text.
    let att1 = AttachmentId::of_bytes(b"att-1");
    let att2 = AttachmentId::of_bytes(b"att-2");
    let inline_img = AttachmentId::of_bytes(b"inline-img");
    let tile_img = AttachmentId::of_bytes(b"tile-img");
    let tool_img = AttachmentId::of_bytes(b"tool-img");
    for id in [&att1, &att2, &inline_img, &tile_img, &tool_img] {
        snapshot.attachments.push(image_descriptor(id.clone()));
    }

    let t1 = TurnId::new();
    snapshot.turns.push(Turn {
        id: t1,
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Completed,
        started_at: Some(SessionTimestamp(1_000)),
        settled_at: Some(SessionTimestamp(49_000)),
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    });
    let prompt_id = MessageId::new();
    snapshot.messages.push(Message {
        id: prompt_id,
        turn_id: t1,
        role: MessageRole::User,
        content: "Check these screenshots".to_owned(),
        status: MessageStatus::Completed,
        author: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: vec![
            AttachmentBinding {
                attachment_id: att1,
                label: "[Image 1]".to_owned(),
                span: shaman_protocol::TextSpan { start: 0, end: 0 },
            },
            AttachmentBinding {
                attachment_id: att2,
                label: "[Image 2]".to_owned(),
                span: shaman_protocol::TextSpan { start: 0, end: 0 },
            },
        ],
        model: None,
        truncated: false,
        pictures: Vec::new(),
    });
    snapshot.transcript.push(TranscriptItem::Message {
        message_id: prompt_id,
    });

    let _t1_tool = fixtures::act(&mut snapshot, fixtures::tool_call(t1, "read_file", "a.rs"));
    let _t1_cmd = fixtures::act(
        &mut snapshot,
        fixtures::command(t1, "cargo check", ActivityStatus::Completed),
    );
    let _t1_edit = fixtures::act(&mut snapshot, fixtures::edit(t1, "src/lib.rs"));

    let long_prose = "word ".repeat(110);
    let agent_msg_id = MessageId::new();
    snapshot.messages.push(Message {
        id: agent_msg_id,
        turn_id: t1,
        role: MessageRole::Agent,
        content: format!(
            "Summary: {long_prose}\n\n![Revenue chart](chart.png)\n\nSee `diagram.png`."
        ),
        status: MessageStatus::Completed,
        author: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        model: Some(ModelAttribution {
            provider: ProviderId::new("claude"),
            selected: ModelId::new("claude-sonnet-4-6"),
            actual: ModelId::new("claude-sonnet-4-6"),
        }),
        truncated: false,
        pictures: vec![
            MessagePicture::new(
                "chart.png",
                PictureNaming::Image,
                PictureOutcome::kept(image_descriptor(inline_img)),
            ),
            MessagePicture::new(
                "diagram.png",
                PictureNaming::CodeSpan,
                PictureOutcome::kept(image_descriptor(tile_img)),
            ),
        ],
    });
    snapshot.transcript.push(TranscriptItem::Message {
        message_id: agent_msg_id,
    });

    // Active Turn 2: failed Command, settled Approval, settled Questionnaire, Tool Call with Picture,
    // streaming Agent Message, and Working Indicator!
    let (t2, t2_work) = fixtures::still_working(&mut snapshot);
    snapshot.session.working_since = Some(SessionTimestamp(50_000));
    let failed_cmd_id = fixtures::act(
        &mut snapshot,
        Activity::Command {
            id: ActivityId::new(),
            turn_id: t2,
            command: "cargo test".to_owned(),
            cwd: None,
            output: "error\n".to_owned(),
            output_truncated: false,
            status: ActivityStatus::Failed,
            exit_status: Some(101),
            read: None,
        },
    );
    let settled_approval_id = fixtures::act(
        &mut snapshot,
        Activity::Approval {
            id: ActivityId::new(),
            turn_id: t2,
            approval: Approval {
                id: ApprovalId::new(),
                subject: ApprovalSubject::Command {
                    command: "rm -rf target".to_owned(),
                    cwd: None,
                    actions: Vec::new(),
                },
                reason: None,
            },
            tool_activity_id: None,
            detail_truncated: false,
            outcome: ApprovalOutcome::Decided,
            decision: Some(Decision::Accept),
            follow_up_error: None,
            asked_at: Some(SessionTimestamp(50_000)),
        },
    );
    let settled_q_id = fixtures::act(
        &mut snapshot,
        Activity::Questionnaire {
            id: ActivityId::new(),
            turn_id: t2,
            questionnaire: Questionnaire {
                id: QuestionnaireId::new(),
                questions: vec![Question {
                    id: "q1".to_owned(),
                    title: Some("Target".to_owned()),
                    text: "Pick a target".to_owned(),
                    choices: Vec::new(),
                    multiple: false,
                    freeform: true,
                    combine_freeform: false,
                    required: true,
                    secret: false,
                }],
            },
            outcome: QuestionnaireOutcome::Answered,
            answer: Some(Answer {
                questions: vec![QuestionAnswer::Freeform {
                    text: "macos".to_owned(),
                }],
            }),
            author: None,
            asked_at: Some(SessionTimestamp(50_500)),
            settled_at: Some(SessionTimestamp(51_000)),
        },
    );
    let tool_pic_id = fixtures::act(
        &mut snapshot,
        Activity::ToolCall {
            id: ActivityId::new(),
            turn_id: t2,
            name: "browser_screenshot".to_owned(),
            server: None,
            input: String::new(),
            input_truncated: false,
            output: "captured".to_owned(),
            output_truncated: false,
            omitted_parts: 0,
            pictures: vec![PictureOutcome::kept(image_descriptor(tool_img))],
            read: None,
            status: ActivityStatus::Completed,
            progress: None,
        },
    );
    let streaming_msg_id = MessageId::new();
    snapshot.messages.push(Message {
        id: streaming_msg_id,
        turn_id: t2,
        role: MessageRole::Agent,
        content: "Streaming partial output".to_owned(),
        status: MessageStatus::Streaming,
        author: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        model: None,
        truncated: false,
        pictures: Vec::new(),
    });
    snapshot.transcript.push(TranscriptItem::Message {
        message_id: streaming_msg_id,
    });

    // Turn off grouping so the individual Activities and Tool Call stand as their own rows.
    let (mut rt, _, _) = reading_under(&snapshot, |settings| {
        settings.transcript.compact_progress = false;
        settings.transcript.groups = GroupPosture::Off;
    });
    rt.update(|w, _| {
        let since = snapshot.working_since().expect("active turn started_at").0;
        w.session_clock = SessionClock::at(Rc::new(Cell::new(since + 12_000)));
        w.open_further(tool_pic_id);
    });
    settle_frames(&mut rt);

    let tree = rt.accessibility_json();
    // Transcript list container carries the unified setSize (virtual rows + Working Indicator).
    let expected_total = (rt.state.model.transcript_rows().unwrap().len() + 1) as u64;
    let list_node = a11y_find(&tree, "transcript-list").expect("Transcript list node");
    assert_eq!(list_node["role"], "list");
    assert_eq!(list_node["name"], "Transcript");
    assert_eq!(list_node["setSize"].as_u64(), Some(expected_total));

    // Prompt row: "You", its text, then "2 attachments", plus position; setSize is owned uniformly
    // by the `"Transcript"` list container (no conflicting per-row virtual setSize).
    let prompt_node = a11y_find(&tree, &message_key(prompt_id)).expect("Prompt row");
    assert_eq!(prompt_node["role"], "list-item");
    assert_eq!(
        prompt_node["name"],
        "You, Check these screenshots, 2 attachments"
    );
    assert_eq!(prompt_node["position"], 1);
    assert!(
        prompt_node["setSize"].is_null(),
        "virtual row must not carry a conflicting setSize when Working Indicator is present: {prompt_node:?}"
    );

    // Turn Fold row: marker's spoken words, collapsed, position & setSize.
    let fold_node = a11y_find(&tree, &fold_key(t1)).expect("Turn Fold row");
    assert_eq!(fold_node["role"], "list-item");
    assert!(
        fold_node["name"]
            .as_str()
            .unwrap()
            .contains("Worked for 48 seconds"),
        "Turn Fold says its marker words: {fold_node:?}"
    );
    assert!(a11y_states(fold_node).contains(&"collapsed"));
    assert_eq!(fold_node["position"], 2);

    // Agent Message row (> 400 bytes): Agent name + text capped at 400 bytes, not a live region.
    let agent_node = a11y_find(&tree, &message_key(agent_msg_id)).expect("Agent Message row");
    assert_eq!(agent_node["role"], "list-item");
    let agent_name = agent_node["name"].as_str().unwrap();
    assert!(
        agent_name.starts_with("claude-sonnet-4-6, Summary:")
            || agent_name.starts_with("Claude Sonnet 4.6, Summary:"),
        "Agent Message starts with Agent's name then text: {agent_name:?}"
    );
    assert!(
        agent_name.len() <= 400,
        "Agent Message name is capped at Rune's 400 bytes: {} bytes",
        agent_name.len()
    );
    assert_eq!(agent_node["position"], 3);
    let agent_focus_key = message_focus_key(&message_key(agent_msg_id));
    let agent_focus_node =
        a11y_find(&tree, &agent_focus_key).expect("Agent Message roving focus stop");
    assert_eq!(agent_focus_node["name"], agent_node["name"]);
    assert_eq!(agent_focus_node["position"], 3);
    let agent_rect = find(&rt, &message_key(agent_msg_id))
        .expect("Agent Message rect")
        .rect;
    let focus_rect = find(&rt, &agent_focus_key)
        .expect("Agent Message focus stop rect")
        .rect;
    assert!(
        (focus_rect[2] - agent_rect[2]).abs() <= 1.0
            && (focus_rect[3] - agent_rect[3]).abs() <= 1.0,
        "Agent Message focus stop spans full row bounds: focus={focus_rect:?}, row={agent_rect:?}"
    );

    // Pictures: alt text, file name, and "Picture from" the tool's name.
    let inline_pic =
        a11y_find(&tree, &inline_image_key(&message_key(agent_msg_id), 0)).expect("inline image");
    assert_eq!(inline_pic["role"], "image");
    assert_eq!(inline_pic["name"], "Revenue chart");

    let tile_pic =
        a11y_find(&tree, &message_tile_key(&message_key(agent_msg_id), 0)).expect("tile image");
    assert_eq!(tile_pic["role"], "image");
    assert_eq!(tile_pic["name"], "diagram.png");

    let tool_pic = a11y_find(&tree, &tool_call_picture_key(&activity_key(tool_pic_id), 0))
        .expect("tool call picture");
    assert_eq!(tool_pic["role"], "image");
    assert_eq!(tool_pic["name"], "Picture from browser_screenshot");

    // Activity row: kind, subject, status; a failed Command opens its output by default, while a
    // completed Command starts collapsed.
    let cmd_node = a11y_find(&tree, &activity_key(failed_cmd_id)).expect("Command row");
    assert_eq!(cmd_node["role"], "list-item");
    assert_eq!(cmd_node["name"], "Command, cargo test, failed");
    assert!(a11y_states(cmd_node).contains(&"expanded"));

    let completed_cmd = a11y_find(&tree, &activity_key(t2_work[0])).expect("Completed Command row");
    assert_eq!(completed_cmd["role"], "list-item");
    assert_eq!(completed_cmd["name"], "Command, cargo build, completed");
    assert!(a11y_states(completed_cmd).contains(&"collapsed"));

    // Settled Approval & Questionnaire rows: what was asked and how it was answered.
    let approval_row = a11y_find(&tree, &activity_key(settled_approval_id)).expect("Approval row");
    assert_eq!(approval_row["role"], "list-item");
    let approval_name = approval_row["name"].as_str().unwrap();
    assert!(
        approval_name.contains("rm -rf target"),
        "Approval row names what was asked: {approval_name:?}"
    );
    assert!(
        approval_name.contains("Accepted once"),
        "Approval row says how it was answered: {approval_name:?}"
    );

    let q_row = a11y_find(&tree, &activity_key(settled_q_id)).expect("Questionnaire row");
    assert_eq!(q_row["role"], "list-item");
    let q_name = q_row["name"].as_str().unwrap();
    assert!(
        q_name.contains("Target") || q_name.contains("Pick a target"),
        "Questionnaire row names what was asked: {q_name:?}"
    );
    assert!(
        q_name.contains("macos"),
        "Questionnaire row says how it was answered: {q_name:?}"
    );

    // Streaming Message is NOT a live region.
    let stream_node =
        a11y_find(&tree, &message_key(streaming_msg_id)).expect("Streaming Message row");
    assert_eq!(stream_node["role"], "list-item");
    let stream_states = a11y_states(stream_node);
    assert!(!stream_states.contains(&"live-polite"));
    assert!(!stream_states.contains(&"live-assertive"));

    // Working Indicator: its words and elapsed time, position at the end of the list (whose
    // container carries setSize per AccessKit), and NEVER a live region.
    let working_node = a11y_find(&tree, WORKING_INDICATOR).expect("Working Indicator row");
    assert_eq!(working_node["role"], "list-item");
    let working_name = working_node["name"].as_str().unwrap();
    assert!(
        working_name.contains("Working") && working_name.contains("12s"),
        "Working Indicator says its words and elapsed time: {working_name:?}"
    );
    let working_pos = working_node["position"]
        .as_u64()
        .expect("Working Indicator position");
    assert_eq!(
        list_node["setSize"].as_u64(),
        Some(working_pos),
        "Transcript list container reports setSize including the Working Indicator"
    );
    let working_states = a11y_states(working_node);
    assert!(!working_states.contains(&"live-polite"));
    assert!(!working_states.contains(&"live-assertive"));

    // Composer line is a polite status region.
    let composer_status = a11y_find(&tree, "composer-status").expect("composer status region");
    assert_eq!(composer_status["role"], "status");
    assert!(a11y_states(composer_status).contains(&"live-polite"));
}

#[test]
fn announcements_in_tree_announcer_for_open_session_states_and_interventions() {
    let session = fixtures::session();
    let snapshot = fixtures::snapshot(&session, "Live announcements");
    let (mut rt, _) = reading(&snapshot);
    settle_frames(&mut rt);

    // Opening an existing Session announces nothing.
    assert_eq!(announced_words(&rt.accessibility_json()), None);

    // Turn begins -> polite "Working".
    let t1 = TurnId::new();
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![SessionChange::TurnAdded {
                turn: Turn {
                    id: t1,
                    prompt_id: None,
                    compaction_requested: None,
                    agent: None,
                    status: TurnStatus::Active,
                    started_at: Some(SessionTimestamp(1_000)),
                    settled_at: None,
                    last_output_at: None,
                    usage: None,
                    cost: None,
                    cost_basis: None,
                    cost_details: None,
                    model_shares: Vec::new(),
                },
            }],
        })),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(announced_words(&tree).as_deref(), Some("Working"));
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-polite"));

    // Turn completes -> polite "Finished".
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![SessionChange::TurnStatusChanged {
                turn_id: t1,
                status: TurnStatus::Completed,
                settled_at: Some(SessionTimestamp(2_000)),
            }],
        })),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(announced_words(&tree).as_deref(), Some("Finished"));
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-polite"));

    // Turn 2 starts and fails -> polite "Failed".
    let t2 = TurnId::new();
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![SessionChange::TurnAdded {
                turn: Turn {
                    id: t2,
                    prompt_id: None,
                    compaction_requested: None,
                    agent: None,
                    status: TurnStatus::Active,
                    started_at: Some(SessionTimestamp(3_000)),
                    settled_at: None,
                    last_output_at: None,
                    usage: None,
                    cost: None,
                    cost_basis: None,
                    cost_details: None,
                    model_shares: Vec::new(),
                },
            }],
        })),
    );
    rt.frame(0.0);
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![SessionChange::TurnStatusChanged {
                turn_id: t2,
                status: TurnStatus::Failed,
                settled_at: Some(SessionTimestamp(4_000)),
            }],
        })),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(announced_words(&tree).as_deref(), Some("Failed"));
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-polite"));

    // Turn 3 starts; an Approval arrives while composer holds focus (unblocked) ->
    // presents, takes keys, and announces "Approval needed" assertively!
    let t3 = TurnId::new();
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![SessionChange::TurnAdded {
                turn: Turn {
                    id: t3,
                    prompt_id: None,
                    compaction_requested: None,
                    agent: None,
                    status: TurnStatus::Active,
                    started_at: Some(SessionTimestamp(5_000)),
                    settled_at: None,
                    last_output_at: None,
                    usage: None,
                    cost: None,
                    cost_basis: None,
                    cost_details: None,
                    model_shares: Vec::new(),
                },
            }],
        })),
    );
    rt.frame(0.0);

    let approval_id = ApprovalId::new();
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![SessionChange::ActivityAdded {
                activity: Activity::Approval {
                    id: ActivityId::new(),
                    turn_id: t3,
                    approval: Approval {
                        id: approval_id,
                        subject: ApprovalSubject::Command {
                            command: "cargo test".to_owned(),
                            cwd: None,
                            actions: Vec::new(),
                        },
                        reason: None,
                    },
                    tool_activity_id: None,
                    detail_truncated: false,
                    outcome: ApprovalOutcome::Pending,
                    decision: None,
                    follow_up_error: None,
                    asked_at: Some(SessionTimestamp(5_100)),
                },
            }],
        })),
    );
    rt.frame(0.0);
    settle_frames(&mut rt);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_some(),
        "unblocked Approval presents itself"
    );
    assert_eq!(focused_key(&rt).as_deref(), Some(APPROVAL_PANEL_KEY));
    let tree = rt.accessibility_json();
    assert_eq!(announced_words(&tree).as_deref(), Some("Approval needed"));
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-assertive"));
    let approval_node = a11y_find(&tree, APPROVAL_PANEL_KEY).expect("Approval group in a11y tree");
    assert_eq!(approval_node["role"], "group");
    assert_eq!(approval_node["name"], "Approval");
    assert!(
        approval_node["description"]
            .as_str()
            .unwrap()
            .contains("cargo test")
    );

    // Dismiss Approval and walk into the Transcript. A Questionnaire arrives while keys are in
    // the Transcript -> does NOT present or steal keys, and "Question asked" ALONE is said assertively!
    send_key(&mut rt, Key::Escape, BARE);
    settle_frames(&mut rt);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());

    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::TranscriptFocus, tx);
    });
    rt.frame(0.0);
    settle_frames(&mut rt);
    assert_eq!(rt.state.model.key_surface(), KeySurface::Transcript);

    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![SessionChange::ActivityAdded {
                activity: Activity::Questionnaire {
                    id: ActivityId::new(),
                    turn_id: t3,
                    questionnaire: Questionnaire {
                        id: QuestionnaireId::new(),
                        questions: vec![Question {
                            id: "q1".to_owned(),
                            title: Some("Database".to_owned()),
                            text: "SQLite or Postgres?".to_owned(),
                            choices: Vec::new(),
                            multiple: false,
                            freeform: true,
                            combine_freeform: false,
                            required: true,
                            secret: false,
                        }],
                    },
                    outcome: QuestionnaireOutcome::Pending,
                    answer: None,
                    author: None,
                    asked_at: Some(SessionTimestamp(5_500)),
                    settled_at: None,
                },
            }],
        })),
    );
    rt.frame(0.0);
    settle_frames(&mut rt);
    assert!(
        find(&rt, QUESTIONNAIRE_PANEL_KEY).is_none(),
        "Questionnaire does not present while keys are in the Transcript"
    );
    assert_eq!(
        rt.state.model.key_surface(),
        KeySurface::Transcript,
        "keys remain in the Transcript"
    );
    let tree = rt.accessibility_json();
    assert_eq!(announced_words(&tree).as_deref(), Some("Question asked"));
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-assertive"));

    // Turn 3 interrupted -> polite "Stopped".
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![SessionChange::TurnStatusChanged {
                turn_id: t3,
                status: TurnStatus::Interrupted,
                settled_at: Some(SessionTimestamp(6_000)),
            }],
        })),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(announced_words(&tree).as_deref(), Some("Stopped"));
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-polite"));
}

#[test]
fn reduce_motion_opens_turn_fold_without_travel() {
    let (snapshot, turn_id, _) = worked();
    let fold = fold_key(turn_id);

    // Normal motion: opening a Turn Fold glides over frames (first frame is mid-travel).
    let (mut normal, _) = reading(&snapshot);
    normal.set_system_reduced_motion(false);
    settle_frames(&mut normal);
    let shut_normal = find(&normal, &fold).expect("fold").rect[3];
    crate::testing::press(&mut normal, &marker_key(&fold));
    normal.frame(0.016);
    let mid_normal = find(&normal, &fold).expect("fold").rect[3];
    settle_frames(&mut normal);
    let open_normal = find(&normal, &fold).expect("fold").rect[3];
    assert!(
        open_normal > shut_normal + 10.0,
        "opened fold is taller than shut: shut={shut_normal}, open={open_normal}"
    );
    assert!(
        mid_normal < open_normal - 1.0,
        "with Reduce Motion off, Turn Fold glides over frames: shut={shut_normal}, mid={mid_normal}, open={open_normal}"
    );

    // Reduce Motion on: opening the exact same Turn Fold lands at full height immediately with no travel.
    let (mut reduced, _) = reading(&snapshot);
    reduced.set_system_reduced_motion(true);
    settle_frames(&mut reduced);
    let shut_reduced = find(&reduced, &fold).expect("fold").rect[3];
    crate::testing::press(&mut reduced, &marker_key(&fold));
    let immediate = find(&reduced, &fold).expect("fold").rect[3];
    settle_frames(&mut reduced);
    let settled = find(&reduced, &fold).expect("fold").rect[3];
    assert!(
        settled > shut_reduced + 10.0,
        "opened fold is taller than shut under Reduce Motion"
    );
    assert!(
        (immediate - settled).abs() <= 0.5,
        "under Reduce Motion, Turn Fold opens without travel: immediate={immediate}, settled={settled}"
    );
}

#[test]
fn surface_accessibility_properties_and_transcript_row_actions() {
    let session = fixtures::session();
    let subagent_session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Surface properties");
    let t1 = fixtures::turn(TurnStatus::Completed);
    let t1_id = t1.id;
    snapshot.turns.push(t1);
    fixtures::say(
        &mut snapshot,
        t1_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Spawn a helper and run a command",
    );
    let subagent_act_id = fixtures::act(
        &mut snapshot,
        fixtures::subagent_activity(
            t1_id,
            subagent_session.id,
            "explore",
            "Inspect accessibility",
            ActivityStatus::Completed,
            None,
            true,
        ),
    );
    let pending_approval_id = ApprovalId::new();
    let approval_act_id = fixtures::act(
        &mut snapshot,
        Activity::Approval {
            id: ActivityId::new(),
            turn_id: t1_id,
            approval: Approval {
                id: pending_approval_id,
                subject: ApprovalSubject::Command {
                    command: "cargo publish --dry-run".to_owned(),
                    cwd: None,
                    actions: Vec::new(),
                },
                reason: Some("Verify crate package".to_owned()),
            },
            tool_activity_id: None,
            detail_truncated: false,
            outcome: ApprovalOutcome::Pending,
            decision: None,
            follow_up_error: None,
            asked_at: Some(SessionTimestamp(2_000)),
        },
    );
    snapshot.pending_approvals.push(pending_approval_id);

    let (mut rt, mut replies, _) = reading_under(&snapshot, |settings| {
        settings.transcript.compact_progress = false;
        settings.transcript.groups = GroupPosture::Off;
    });
    // Dismiss the auto-opened Approval so keys return to the composer and the pending Approval row
    // remains in the Transcript.
    send_key(&mut rt, Key::Escape, BARE);
    settle_frames(&mut rt);

    // Composer role, name, and value by key on the accessibility tree.
    rt.update(|w, _| {
        w.composer.text = "Draft in progress".to_owned();
    });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let composer = a11y_find(&tree, "composer").expect("composer node");
    assert_eq!(composer["value"], "Draft in progress");
    assert!(composer["name"].as_str().is_some());

    // Command Palette dimmed row reports role, name, description, and disabled state by key;
    // activating "Focus transcript" from the palette lands keys on the Transcript.
    rt.update(|w, _| {
        assert!(w.open_palette());
        w.model.command_palette_mut().set_query("themes");
    });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let dimmed = a11y_find(
        &tree,
        &crate::palette::palette_row_key(SemanticCommandId::ThemeList),
    )
    .expect("dimmed ThemeList palette row");
    assert_eq!(dimmed["role"], "list-box-option");
    assert!(dimmed["name"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(
        dimmed["description"]
            .as_str()
            .is_some_and(|d| !d.is_empty()),
        "dimmed palette row exposes its reason as description: {dimmed:?}"
    );
    assert!(
        a11y_states(dimmed).contains(&"disabled"),
        "dimmed palette row exposes disabled state: {dimmed:?}"
    );

    // Filter to "Focus transcript" and press Return to focus the Transcript via the palette.
    rt.update(|w, _| {
        w.model.command_palette_mut().set_query("focus transcript");
    });
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    settle_frames(&mut rt);
    assert_eq!(rt.state.model.key_surface(), KeySurface::Transcript);
    let expected_fold_marker = marker_key(&fold_key(t1_id));
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(expected_fold_marker.as_str()),
        "Focus transcript lands on the latest row (the settled Turn Fold marker)"
    );

    // Open the Turn Fold with Return, then step down to the Subagent row and the pending Approval row.
    send_key(&mut rt, Key::Enter, BARE);
    settle_frames(&mut rt);
    send_key(&mut rt, Key::Down, BARE);
    settle_frames(&mut rt);
    let expected_subagent_key = UnitKey::Subagent {
        row: subagent_act_id,
        session_id: subagent_session.id,
    }
    .to_string();
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(expected_subagent_key.as_str())
    );
    send_key(&mut rt, Key::Down, BARE);
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(activity_key(approval_act_id).as_str())
    );

    // Return on a pending Approval row opens the Approval panel, which exposes role/name/description.
    send_key(&mut rt, Key::Enter, BARE);
    settle_frames(&mut rt);
    let tree = rt.accessibility_json();
    let panel = a11y_find(&tree, APPROVAL_PANEL_KEY).expect("Approval panel opened by Return");
    assert!(panel["role"].as_str().is_some());
    assert!(panel["name"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(
        panel["description"].as_str().is_some_and(|s| !s.is_empty()),
        "Approval panel exposes its description: {panel:?}"
    );

    // Dismiss Approval, return to Transcript, step up to the Subagent row, and press Return to
    // open the Subagent Session.
    send_key(&mut rt, Key::Escape, BARE);
    settle_frames(&mut rt);
    rt.update(|w, tx| {
        w.focus_transcript(tx);
    });
    settle_frames(&mut rt);
    send_key(&mut rt, Key::Up, BARE);
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(expected_subagent_key.as_str())
    );
    crate::testing::asked(&mut replies);
    send_key(&mut rt, Key::Enter, BARE);
    settle_frames(&mut rt);
    let commands = crate::testing::asked(&mut replies);
    assert!(
        commands.iter().any(|cmd| matches!(
            cmd,
            crate::run::Ask::Runtime(
                shaman_client_runtime::RuntimeRequest::Attach(reference)
                    | shaman_client_runtime::RuntimeRequest::ViewAndAttach(reference)
            ) if reference.session_id == subagent_session.id
        )),
        "Return on a Subagent row asks the runtime to attach the Subagent Session: {commands:?}"
    );
}

#[test]
fn markdown_links_keep_transcript_one_tab_stop_in_every_direction() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Links in messages");
    let t1 = fixtures::turn(TurnStatus::Completed);
    let t1_id = t1.id;
    snapshot.turns.push(t1);
    fixtures::say(
        &mut snapshot,
        t1_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Share the docs links",
    );
    fixtures::say(
        &mut snapshot,
        t1_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Read [Rune](https://example.com/rune) and [Shaman](https://example.com/shaman).",
    );
    let t2 = fixtures::turn(TurnStatus::Completed);
    let t2_id = t2.id;
    snapshot.turns.push(t2);
    fixtures::say(
        &mut snapshot,
        t2_id,
        MessageRole::User,
        MessageStatus::Completed,
        "One more link",
    );
    let last_msg = fixtures::say(
        &mut snapshot,
        t2_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "See [Guide](https://example.com/guide) for details.",
    );

    let (mut rt, _) = reading(&snapshot);
    rt.set_full_keyboard_access(true);
    rt.update(|w, _| {
        w.notices.raise(StripNotice {
            kind: StripNoticeKind::Custom("links-tab"),
            id: StripNoticeId::Custom("links-tab", 1),
            severity: NoticeSeverity::Warning,
            text: "Notice above transcript".to_owned(),
            action: None,
        });
    });
    settle_frames(&mut rt);

    let latest_stop = message_focus_key(&message_key(last_msg));

    // 1. Shift+Tab from composer enters Transcript directly on latest row (not a Markdown link).
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(latest_stop.as_str()),
        "Shift+Tab from composer lands on latest row stop, never a Markdown link"
    );
    assert_eq!(rt.state.model.key_surface(), KeySurface::Transcript);

    // 2. Shift+Tab leaving Transcript crosses in one stop directly to notice-strip-close (never
    //    stepping backward into earlier Markdown links).
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("notice-strip-close"),
        "Shift+Tab leaves Transcript in a single stop directly to the Notice Strip"
    );
    assert_eq!(rt.state.model.key_surface(), KeySurface::NoticeStrip);

    // 3. Tab entering Transcript forward from Notice Strip lands on the Transcript's roving stop,
    //    never on the first Markdown link.
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(latest_stop.as_str()),
        "Tab from Notice Strip enters Transcript on its roving stop, never a Markdown link"
    );
    assert_eq!(rt.state.model.key_surface(), KeySurface::Transcript);

    // 4. Tab leaving Transcript forward crosses in one stop directly to composer.
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("composer"),
        "Tab leaves Transcript in a single stop directly to composer"
    );

    // 5. Shift+Tab from a standing Approval panel (with no queue) enters Transcript on latest row.
    let t3 = TurnId::new();
    let pending_approval_act_id = ActivityId::new();
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![
                SessionChange::TurnAdded {
                    turn: Turn {
                        id: t3,
                        prompt_id: None,
                        compaction_requested: None,
                        agent: None,
                        status: TurnStatus::Active,
                        started_at: Some(SessionTimestamp(10_000)),
                        settled_at: None,
                        last_output_at: None,
                        usage: None,
                        cost: None,
                        cost_basis: None,
                        cost_details: None,
                        model_shares: Vec::new(),
                    },
                },
                SessionChange::ActivityAdded {
                    activity: Activity::Approval {
                        id: pending_approval_act_id,
                        turn_id: t3,
                        approval: Approval {
                            id: ApprovalId::new(),
                            subject: ApprovalSubject::Command {
                                command: "cargo check".to_owned(),
                                cwd: None,
                                actions: Vec::new(),
                            },
                            reason: None,
                        },
                        tool_activity_id: None,
                        detail_truncated: false,
                        outcome: ApprovalOutcome::Pending,
                        decision: None,
                        follow_up_error: None,
                        asked_at: Some(SessionTimestamp(10_500)),
                    },
                },
            ],
        })),
    );
    settle_frames(&mut rt);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert_eq!(focused_key(&rt).as_deref(), Some(APPROVAL_PANEL_KEY));
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(activity_key(pending_approval_act_id).as_str()),
        "Shift+Tab from Approval panel lands on Transcript's latest stop, not a Markdown link"
    );

    // 6. Shift+Tab from a Subagent Session's bar with Markdown links lands on latest row stop.
    let sub_session = fixtures::subagent_session(session.id, "claude", None);
    let mut sub_snapshot = fixtures::snapshot(&sub_session, "Subagent with links");
    let st = fixtures::turn(TurnStatus::Completed);
    let st_id = st.id;
    sub_snapshot.turns.push(st);
    let sub_last = fixtures::say(
        &mut sub_snapshot,
        st_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Subagent found [docs](https://example.com/sub).",
    );
    let (mut rt_sub, _) = reading(&sub_snapshot);
    rt_sub.set_full_keyboard_access(true);
    settle_frames(&mut rt_sub);
    assert_eq!(focused_key(&rt_sub).as_deref(), Some(SUBAGENT_BAR_KEY));
    send_key(&mut rt_sub, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt_sub).as_deref(),
        Some(message_focus_key(&message_key(sub_last)).as_str()),
        "Shift+Tab from Subagent bar lands on Transcript's latest stop, not a Markdown link"
    );
}

#[test]
fn boundary_arrows_and_refocus_do_not_stick_navigating_flag() {
    let (snapshot, _) = conversation("Boundary nav", 3);
    let session_id = snapshot.session.id;
    let last_msg = snapshot.messages.last().unwrap().id;
    let first_msg = snapshot.messages.first().unwrap().id;
    let (mut rt, _) = reading(&snapshot);
    rt.set_full_keyboard_access(true);
    rt.update(|w, _| {
        w.notices.raise(StripNotice {
            kind: StripNoticeKind::Custom("boundary"),
            id: StripNoticeId::Custom("boundary", 1),
            severity: NoticeSeverity::Warning,
            text: "Notice above transcript".to_owned(),
            action: None,
        });
    });
    settle_frames(&mut rt);

    // Enter Transcript on last row; press ↓ and End at boundary, plus "Focus transcript" again.
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_focus_key(&message_key(last_msg)).as_str())
    );
    send_key(&mut rt, Key::Down, BARE);
    assert!(!rt.state.transcript_focus.is_navigating());
    send_key(&mut rt, Key::End, BARE);
    assert!(!rt.state.transcript_focus.is_navigating());
    rt.update(|w, tx| {
        assert!(w.focus_transcript(tx));
    });
    rt.frame(0.0);
    assert!(!rt.state.transcript_focus.is_navigating());

    // Jump to row 0 and press ↑ and Home at the top boundary.
    send_key(&mut rt, Key::Home, BARE);
    settle_frames(&mut rt);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(message_key(first_msg).as_str())
    );
    send_key(&mut rt, Key::Up, BARE);
    assert!(!rt.state.transcript_focus.is_navigating());
    send_key(&mut rt, Key::Home, BARE);
    assert!(!rt.state.transcript_focus.is_navigating());

    // Leaving Transcript via Shift+Tab updates focused_surface cleanly (not stuck on Transcript).
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(focused_key(&rt).as_deref(), Some("notice-strip-close"));
    assert_ne!(rt.state.model.focused_surface(), FocusedSurface::Transcript);

    // Return to composer and stream an Approval: it presents immediately because surface is Main.
    rt.update(|w, tx| w.focus_main_foot(tx));
    settle_frames(&mut rt);
    assert_eq!(rt.state.model.focused_surface(), FocusedSurface::Main);
    let t = TurnId::new();
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![
                SessionChange::TurnAdded {
                    turn: Turn {
                        id: t,
                        prompt_id: None,
                        compaction_requested: None,
                        agent: None,
                        status: TurnStatus::Active,
                        started_at: Some(SessionTimestamp(20_000)),
                        settled_at: None,
                        last_output_at: None,
                        usage: None,
                        cost: None,
                        cost_basis: None,
                        cost_details: None,
                        model_shares: Vec::new(),
                    },
                },
                SessionChange::ActivityAdded {
                    activity: Activity::Approval {
                        id: ActivityId::new(),
                        turn_id: t,
                        approval: Approval {
                            id: ApprovalId::new(),
                            subject: ApprovalSubject::Command {
                                command: "cargo test".to_owned(),
                                cwd: None,
                                actions: Vec::new(),
                            },
                            reason: None,
                        },
                        tool_activity_id: None,
                        detail_truncated: false,
                        outcome: ApprovalOutcome::Pending,
                        decision: None,
                        follow_up_error: None,
                        asked_at: Some(SessionTimestamp(20_500)),
                    },
                },
            ],
        })),
    );
    settle_frames(&mut rt);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_some(),
        "Approval presents once focus returned to composer after boundary Transcript navigation"
    );
}

#[test]
fn intervention_blocked_on_non_search_sidebar_control() {
    let session = fixtures::session();
    let snapshot = fixtures::snapshot(&session, "Blocked interventions");
    let (mut rt, _) = reading(&snapshot);
    rt.set_full_keyboard_access(true);
    settle_frames(&mut rt);

    // Move focus to Sidebar search and Tab to a non-search Sidebar control so
    // `sidebar.search.focused` is false while `focused_surface()` is `FocusedSurface::Sidebar`.
    rt.update(|w, tx| {
        w.switch_session(tx);
    });
    settle_frames(&mut rt);
    assert!(rt.state.sidebar.search.focused);
    send_key(&mut rt, Key::Tab, BARE);
    settle_frames(&mut rt);
    let non_search_sidebar_key = focused_key(&rt).expect("non-search Sidebar button focused");
    assert_ne!(non_search_sidebar_key, "sidebar-search");
    assert!(!rt.state.sidebar.search.focused);
    assert_eq!(rt.state.model.focused_surface(), FocusedSurface::Sidebar);

    // An Approval arriving while a non-search Sidebar control holds focus does NOT present,
    // and speaks "Approval needed" assertively.
    let t1 = TurnId::new();
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: session.id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![
                SessionChange::TurnAdded {
                    turn: Turn {
                        id: t1,
                        prompt_id: None,
                        compaction_requested: None,
                        agent: None,
                        status: TurnStatus::Active,
                        started_at: Some(SessionTimestamp(1_000)),
                        settled_at: None,
                        last_output_at: None,
                        usage: None,
                        cost: None,
                        cost_basis: None,
                        cost_details: None,
                        model_shares: Vec::new(),
                    },
                },
                SessionChange::ActivityAdded {
                    activity: Activity::Approval {
                        id: ActivityId::new(),
                        turn_id: t1,
                        approval: Approval {
                            id: ApprovalId::new(),
                            subject: ApprovalSubject::Command {
                                command: "rm -rf /tmp/demo".to_owned(),
                                cwd: None,
                                actions: Vec::new(),
                            },
                            reason: None,
                        },
                        tool_activity_id: None,
                        detail_truncated: false,
                        outcome: ApprovalOutcome::Pending,
                        decision: None,
                        follow_up_error: None,
                        asked_at: Some(SessionTimestamp(1_500)),
                    },
                },
            ],
        })),
    );
    settle_frames(&mut rt);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_none(),
        "Approval must not steal focus from a non-search Sidebar button"
    );
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(non_search_sidebar_key.as_str())
    );
    let tree = rt.accessibility_json();
    assert_eq!(announced_words(&tree).as_deref(), Some("Approval needed"));
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-assertive"));

    // Once focus leaves the Sidebar back to Main, the waiting Approval presents itself.
    rt.update(|w, tx| w.focus_main_foot(tx));
    settle_frames(&mut rt);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_some(),
        "waiting Approval presents once focus returns from Sidebar to Main"
    );
}

#[test]
fn focus_transcript_from_palette_on_landing_and_empty_session_restores_composer_focus() {
    // 1. On Landing (no open Session): invoking "Focus transcript" restores focus to the composer.
    let session = fixtures::session();
    let (mut rt_landing, _) = super::listing(&[(session.clone(), "Existing session")]);
    settle_frames(&mut rt_landing);
    assert!(find(&rt_landing, "landing").is_some());
    rt_landing.update(|w, _| {
        assert!(w.open_palette());
        w.model.command_palette_mut().set_query("focus transcript");
    });
    rt_landing.frame(0.0);
    // Landing dims "Focus transcript" OR if invoked via activate_palette_command directly, focus
    // must still end up on the composer, never stranded.
    rt_landing.update(|w, tx| {
        w.activate_palette_command(SemanticCommandId::TranscriptFocus, tx);
    });
    settle_frames(&mut rt_landing);
    if rt_landing.state.model.command_palette().is_open() {
        send_key(&mut rt_landing, Key::Escape, BARE);
        settle_frames(&mut rt_landing);
    }
    assert_eq!(rt_landing.state.model.key_surface(), KeySurface::Composer);
    assert_eq!(focused_key(&rt_landing).as_deref(), Some("composer"));

    // 2. On an open empty Session (0 rows): invoking "Focus transcript" from Command Palette
    //    closes the palette and restores focus to the composer.
    let empty_snapshot = fixtures::snapshot(&session, "Empty session");
    let (mut rt_empty, _) = reading(&empty_snapshot);
    settle_frames(&mut rt_empty);
    assert_eq!(focused_key(&rt_empty).as_deref(), Some("composer"));
    rt_empty.update(|w, _| {
        assert!(w.open_palette());
        w.model.command_palette_mut().set_query("focus transcript");
    });
    rt_empty.frame(0.0);
    send_key(&mut rt_empty, Key::Enter, BARE);
    settle_frames(&mut rt_empty);
    assert!(!rt_empty.state.model.command_palette().is_open());
    assert_eq!(rt_empty.state.model.key_surface(), KeySurface::Composer);
    assert_eq!(
        focused_key(&rt_empty).as_deref(),
        Some("composer"),
        "Focus transcript on an empty Session must restore focus to the composer"
    );
}

#[test]
fn direct_non_main_to_non_main_focus_transition_does_not_steal_focus_for_pending_approval() {
    let (snapshot, _) = conversation("Non-main transitions", 2);
    let session_id = snapshot.session.id;
    let (mut rt, _) = reading(&snapshot);
    rt.set_full_keyboard_access(true);
    rt.update(|w, _| {
        w.notices.raise(StripNotice {
            kind: StripNoticeKind::Custom("non-main"),
            id: StripNoticeId::Custom("non-main", 1),
            severity: NoticeSeverity::Warning,
            text: "Notice above transcript".to_owned(),
            action: None,
        });
    });
    settle_frames(&mut rt);

    // Enter Transcript, then stream a pending Approval (stays blocked while in Transcript).
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(rt.state.model.focused_surface(), FocusedSurface::Transcript);

    let t = TurnId::new();
    let cur_rev = rt.state.model.open().snapshot().unwrap().revision;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id,
            revision: SessionRevision(cur_rev.0 + 1),
            changes: vec![
                SessionChange::TurnAdded {
                    turn: Turn {
                        id: t,
                        prompt_id: None,
                        compaction_requested: None,
                        agent: None,
                        status: TurnStatus::Active,
                        started_at: Some(SessionTimestamp(30_000)),
                        settled_at: None,
                        last_output_at: None,
                        usage: None,
                        cost: None,
                        cost_basis: None,
                        cost_details: None,
                        model_shares: Vec::new(),
                    },
                },
                SessionChange::ActivityAdded {
                    activity: Activity::Approval {
                        id: ActivityId::new(),
                        turn_id: t,
                        approval: Approval {
                            id: ApprovalId::new(),
                            subject: ApprovalSubject::Command {
                                command: "cargo clippy".to_owned(),
                                cwd: None,
                                actions: Vec::new(),
                            },
                            reason: None,
                        },
                        tool_activity_id: None,
                        detail_truncated: false,
                        outcome: ApprovalOutcome::Pending,
                        decision: None,
                        follow_up_error: None,
                        asked_at: Some(SessionTimestamp(30_500)),
                    },
                },
            ],
        })),
    );
    settle_frames(&mut rt);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_none(),
        "Approval stays blocked while keys are in the Transcript"
    );

    // Move directly from Transcript -> Notice Strip via Shift+Tab: the momentary leave->enter
    // callback sequence must NOT open the waiting Approval or steal focus.
    send_key(&mut rt, Key::Tab, SHIFT);
    settle_frames(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("notice-strip-close"));
    assert_eq!(
        rt.state.model.focused_surface(),
        FocusedSurface::NoticeStrip
    );
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_none(),
        "Shift+Tab from Transcript to Notice Strip must not trigger the waiting Approval"
    );

    // Move directly back from Notice Strip -> Transcript via Tab: still must NOT steal focus.
    send_key(&mut rt, Key::Tab, BARE);
    settle_frames(&mut rt);
    assert_eq!(rt.state.model.focused_surface(), FocusedSurface::Transcript);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_none(),
        "Tab from Notice Strip to Transcript must not trigger the waiting Approval"
    );

    // Returning from Transcript to the composer (Esc) returns to Main, where the waiting Approval
    // presents cleanly.
    send_key(&mut rt, Key::Escape, BARE);
    settle_frames(&mut rt);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_some(),
        "returning to composer presents the waiting Approval"
    );
}

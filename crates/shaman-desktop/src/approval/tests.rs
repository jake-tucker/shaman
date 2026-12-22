//! Headless tests for the Approval panel, guard timing, Decisions, gated File Change diffs,
//! queued Prompts stacking, cycling (`⌘I` / `Ctrl+I`), Transcript row, and focus rules (issue #873).

use std::time::Duration;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::approval::APPROVAL_DETAIL_TRUNCATED;
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::events::SessionEvent;
use shaman_client_model::transcript::{UnitKey, transcript_path};
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Activity, ActivityId, Approval, ApprovalId, ApprovalOutcome, ApprovalSubject, CommandAction,
    Decision, FileChangeDiffs, FileDiff, GroupPosture, Prompt, PromptDelivery, PromptId,
    PromptStatus, SessionReference, SessionRevision, SessionSnapshot, SessionStanding,
    SessionTimestamp, TurnStatus, Waiting,
};

use super::*;
use crate::diff_sheet::DIFF_SHEET_KEY;
use crate::fixtures;
use crate::platform::Platform;
use crate::testing::{
    Opened, asked, element, find, hand, land, opened, pose, press, rect, running, said_by,
    settings_as, text_of,
};
use crate::transcript::line_key;
use crate::window::Window;

const BARE: Mods = Mods {
    shift: false,
    cmd: false,
    alt: false,
    ctrl: false,
    logo: false,
};

fn primary_mods(platform: Platform) -> Mods {
    match platform {
        Platform::Mac => Mods { cmd: true, ..BARE },
        Platform::Windows | Platform::Linux => Mods { ctrl: true, ..BARE },
    }
}

fn rel(path: &str) -> String {
    transcript_path(&fixtures::workspace().join(path), &fixtures::workspace())
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn send_primary_i(rt: &mut Runtime<Window>, platform: Platform) {
    send_key(rt, Key::Command('i'), primary_mods(platform));
}

fn send_primary_enter(rt: &mut Runtime<Window>, platform: Platform) {
    send_key(rt, Key::Enter, primary_mods(platform));
}

fn submitted_decisions(replies: &mut Replies<crate::run::Desktop>) -> Vec<(ApprovalId, Decision)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Model(ClientTransition::SubmitDecision { id, decision, .. }) => {
                Some((id, decision))
            }
            _ => None,
        })
        .collect()
}

fn diff_requests(replies: &mut Replies<crate::run::Desktop>) -> Vec<(ActivityId, u32)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ReadFileChangeDiffs {
                activity_id,
                revision,
                ..
            }) => Some((activity_id, revision)),
            _ => None,
        })
        .collect()
}

fn open_session(
    snapshot: &SessionSnapshot,
) -> (
    Runtime<Window>,
    Replies<crate::run::Desktop>,
    SessionReference,
) {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        settings_as(|settings| {
            settings.transcript.groups = GroupPosture::Off;
        }),
    );
    let _ = asked(&mut replies);

    let reference = SessionReference::new(Default::default(), snapshot.session.id);
    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    let _ = asked(&mut replies);

    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    rt.frame(0.0);
    (rt, replies, reference)
}

fn working_snapshot() -> (SessionSnapshot, shaman_protocol::TurnId) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Approval test");
    let (turn_id, _) = fixtures::still_working(&mut snapshot);
    (snapshot, turn_id)
}

#[test]
fn guard_presents_with_nothing_chosen_and_ignores_keys_and_taps_until_armed() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (approval_id, _) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        Some("Run tests"),
    );

    let (mut rt, mut replies, _) = open_session(&snapshot);
    let _ = asked(&mut replies);

    // Self-presented Approval takes the composer's place as a named group described by its subject, and takes focus.
    let panel = element(&rt, APPROVAL_PANEL_KEY);
    assert_eq!(panel.role, "group");
    assert_eq!(panel.label.as_deref(), Some("Approval"));
    assert_eq!(panel.description.as_deref(), Some("Command · cargo test"));
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.focused && e.key.as_deref() == Some(APPROVAL_PANEL_KEY)),
        "Approval panel holds Rune focus as it arrives"
    );
    assert!(
        find(&rt, "composer").is_none(),
        "composer is replaced while Approval stands"
    );
    assert_eq!(
        rt.state.model.approval_panel().selected(),
        None,
        "nothing chosen on self-presentation"
    );

    // Inside the 250 ms arming guard: keys and taps do nothing.
    rt.frame(0.1);
    send_key(&mut rt, Key::Text("1".to_owned()), BARE);
    send_key(&mut rt, Key::Down, BARE);
    send_key(&mut rt, Key::Enter, BARE);
    press(&mut rt, &decision_button_key(1));
    assert!(
        submitted_decisions(&mut replies).is_empty(),
        "no decision submitted while arming"
    );
    assert_eq!(
        rt.state.model.approval_panel().selected(),
        None,
        "selection does not move while arming"
    );

    // Past the 250 ms guard: arrow + Return chooses and submits.
    rt.frame(0.2);
    assert!(!rt.state.approval_is_arming());
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(rt.state.model.approval_panel().selected(), Some(0));
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        submitted_decisions(&mut replies),
        vec![(approval_id, Decision::Accept)]
    );
}

#[test]
fn esc_dismisses_while_arming_restores_composer_with_draft_and_leaves_way_back() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (mut rt, mut replies, reference) = open_session(&snapshot);
    let _ = asked(&mut replies);

    // Type a draft before the Approval arrives.
    rt.update(|window, _| {
        window.composer.focused = true;
        window.composer.insert("keep my draft");
        window.composed();
    });
    rt.frame(0.0);

    // Approval arrives on the Session stream and self-presents under the guard.
    let (approval_id, _) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Network {
            host_or_url: "https://api.example.test".to_owned(),
        },
        None,
        None,
    );
    snapshot.revision = SessionRevision(2);
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::snapshot(snapshot)),
    );
    rt.frame(0.0);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert!(rt.state.approval_is_arming());

    // Esc dismisses immediately even while arming.
    send_key(&mut rt, Key::Escape, BARE);
    rt.frame(0.0);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());
    assert!(find(&rt, "composer").is_some());
    assert_eq!(rt.state.composer.text, "keep my draft");
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.focused && e.key.as_deref() == Some("composer")),
        "focus returns to the composer when the Approval is dismissed"
    );

    // Composer line shows the way back.
    let way_back = element(&rt, APPROVAL_WAY_BACK_KEY);
    assert_eq!(way_back.role, "button");
    assert!(
        said_by(&rt, APPROVAL_WAY_BACK_KEY)
            .unwrap_or_default()
            .contains("Approval pending")
    );

    // Pressing the way-back line reopens it immediately armed on Decision 1.
    press(&mut rt, APPROVAL_WAY_BACK_KEY);
    rt.frame(0.0);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert!(!rt.state.approval_is_arming());
    assert_eq!(rt.state.model.approval_panel().selected(), Some(0));

    // Dismissing again and pressing ⌘I / Ctrl+I on each platform also leads right back.
    for platform in Platform::ALL {
        rt.update(move |window, _| window.platform = platform);
        send_key(&mut rt, Key::Escape, BARE);
        rt.frame(0.0);
        assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());
        let expected_chord = intervention_chord_label(platform);
        assert!(
            said_by(&rt, APPROVAL_WAY_BACK_KEY)
                .unwrap_or_default()
                .contains(&expected_chord),
            "{platform:?}: way-back line names {expected_chord}"
        );
        send_primary_i(&mut rt, platform);
        rt.frame(0.0);
        assert_eq!(rt.state.model.approval_panel().id(), Some(approval_id));
        assert!(!rt.state.approval_is_arming());
    }
    let _ = reference;
}

#[test]
fn decision_buttons_name_their_number_keys_and_all_input_paths_submit_each_decision() {
    let expected = [
        (1, "1. Accept once", Decision::Accept),
        (2, "2. Accept for session", Decision::AcceptForSession),
        (3, "3. Decline", Decision::Decline),
        (4, "4. Decline and interrupt", Decision::DeclineAndInterrupt),
    ];

    // 1. Direct number keys 1–4 and accessible button names.
    for (number, label, decision) in expected {
        let (mut snapshot, turn_id) = working_snapshot();
        let (approval_id, _) = fixtures::pending_approval(
            &mut snapshot,
            turn_id,
            ApprovalSubject::Read {
                path: fixtures::workspace().join("README.md"),
            },
            None,
            None,
        );
        let (mut rt, mut replies, _) = open_session(&snapshot);
        rt.frame(0.3);
        let _ = asked(&mut replies);

        let button = element(&rt, &decision_button_key(number));
        assert_eq!(button.role, "button");
        assert_eq!(button.label.as_deref(), Some(label));

        send_key(&mut rt, Key::Text(number.to_string()), BARE);
        assert_eq!(
            submitted_decisions(&mut replies),
            vec![(approval_id, decision)]
        );
    }

    // 2. Arrow keys (and Ctrl+N / Ctrl+P on Mac) + Return.
    for (index, (_, _, decision)) in expected.iter().enumerate() {
        let (mut snapshot, turn_id) = working_snapshot();
        let (approval_id, _) = fixtures::pending_approval(
            &mut snapshot,
            turn_id,
            ApprovalSubject::Read {
                path: fixtures::workspace().join("README.md"),
            },
            None,
            None,
        );
        let (mut rt, mut replies, _) = open_session(&snapshot);
        rt.frame(0.3);
        let _ = asked(&mut replies);

        // First Down selects 0; `index` more Downs reach `index`.
        for _ in 0..=index {
            send_key(&mut rt, Key::Down, BARE);
        }
        assert_eq!(rt.state.model.approval_panel().selected(), Some(index));
        send_key(&mut rt, Key::Enter, BARE);
        assert_eq!(
            submitted_decisions(&mut replies),
            vec![(approval_id, *decision)]
        );
    }

    // Up moves back; on Mac Ctrl+N / Ctrl+P also step.
    {
        let (mut snapshot, turn_id) = working_snapshot();
        fixtures::pending_approval(
            &mut snapshot,
            turn_id,
            ApprovalSubject::Read {
                path: fixtures::workspace().join("README.md"),
            },
            None,
            None,
        );
        let (mut rt, _, _) = open_session(&snapshot);
        rt.update(|w, _| w.platform = Platform::Mac);
        rt.frame(0.3);
        send_key(
            &mut rt,
            Key::Text("n".to_owned()),
            Mods { ctrl: true, ..BARE },
        );
        assert_eq!(rt.state.model.approval_panel().selected(), Some(0));
        send_key(
            &mut rt,
            Key::Text("n".to_owned()),
            Mods { ctrl: true, ..BARE },
        );
        assert_eq!(rt.state.model.approval_panel().selected(), Some(1));
        send_key(
            &mut rt,
            Key::Text("p".to_owned()),
            Mods { ctrl: true, ..BARE },
        );
        assert_eq!(rt.state.model.approval_panel().selected(), Some(0));
    }

    // 3. Clicking each Decision button once armed.
    for (number, _, decision) in expected {
        let (mut snapshot, turn_id) = working_snapshot();
        let (approval_id, _) = fixtures::pending_approval(
            &mut snapshot,
            turn_id,
            ApprovalSubject::Read {
                path: fixtures::workspace().join("README.md"),
            },
            None,
            None,
        );
        let (mut rt, mut replies, _) = open_session(&snapshot);
        rt.frame(0.3);
        let _ = asked(&mut replies);

        press(&mut rt, &decision_button_key(number));
        assert_eq!(
            submitted_decisions(&mut replies),
            vec![(approval_id, decision)]
        );
    }
}

#[test]
fn file_change_approval_draws_gated_rows_proposed_diff_and_opens_diff_sheet_by_chord() {
    let (mut snapshot, turn_id) = working_snapshot();
    let file = "src/transcript.rs";
    let file_path = fixtures::workspace().join(file);
    let edit_id = fixtures::act(&mut snapshot, fixtures::proposed_edit(turn_id, file));
    fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::FileChange {
            paths: vec![file_path.clone()],
            grant_root: None,
        },
        Some(edit_id),
        Some("Widen column"),
    );

    let (mut rt, mut replies, reference) = open_session(&snapshot);
    let asked_diffs = diff_requests(&mut replies);
    assert_eq!(
        asked_diffs,
        vec![(edit_id, 1)],
        "asks for the gated active File Change's proposed diff before anything is written"
    );

    // While loading, the Approval shows the loading card.
    assert!(find(&rt, APPROVAL_DIFF_LOADING_KEY).is_some());

    // Deliver the proposed diff.
    hand(
        &mut rt,
        RuntimeEvent::FileChangeDiffsRead {
            session: reference,
            activity_id: edit_id,
            revision: 1,
            result: Ok(FileChangeDiffs {
                revision: 1,
                files: vec![FileDiff {
                    path: file_path,
                    patch: fixtures::edit_patch(file),
                }],
            }),
        },
    );
    rt.frame(0.3);

    assert!(
        find(&rt, APPROVAL_DIFF_KEY).is_some(),
        "gated File Change diff is drawn inside the Approval panel"
    );
    assert!(find(&rt, APPROVAL_PATHS_KEY).is_none());
    assert!(find(&rt, APPROVAL_OPEN_DIFF_SHEET_KEY).is_some());
    assert_eq!(
        rt.state.approval_diff_state().files().len(),
        1,
        "parsed proposed patch into Rune DiffState"
    );

    // ⌘Return (Mac) / Ctrl+Return (Windows & Linux) opens the Diff Sheet on the gated row,
    // and Esc closes the sheet returning to the Approval panel.
    for platform in Platform::ALL {
        rt.update(move |window, _| window.platform = platform);
        send_primary_enter(&mut rt, platform);
        rt.frame(0.0);
        assert!(
            find(&rt, DIFF_SHEET_KEY).is_some(),
            "{platform:?}: ⌘Return / Ctrl+Return opens the Diff Sheet"
        );
        assert_eq!(
            rt.state.model.diff_sheet().map(|sheet| sheet.selected),
            Some(edit_id)
        );
        assert_eq!(rt.state.sheet_diff_state().files().len(), 1);

        send_key(&mut rt, Key::Escape, BARE);
        rt.frame(0.0);
        assert!(find(&rt, DIFF_SHEET_KEY).is_none());
        assert!(
            find(&rt, APPROVAL_PANEL_KEY).is_some(),
            "{platform:?}: Approval panel remains open after closing Diff Sheet"
        );
    }
}

#[test]
fn file_change_approval_naming_no_row_shows_paths_alone_and_does_not_open_diff_sheet() {
    let (mut snapshot, turn_id) = working_snapshot();
    fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::FileChange {
            paths: vec![
                fixtures::workspace().join("src").join("a.rs"),
                fixtures::workspace().join("src").join("b.rs"),
            ],
            grant_root: Some(fixtures::workspace().join("src")),
        },
        None,
        None,
    );

    let (mut rt, mut replies, _) = open_session(&snapshot);
    rt.frame(0.3);
    assert!(diff_requests(&mut replies).is_empty());

    assert!(find(&rt, APPROVAL_DIFF_KEY).is_none());
    assert!(find(&rt, APPROVAL_OPEN_DIFF_SHEET_KEY).is_none());
    let paths_text = text_of(&rt, APPROVAL_PATHS_KEY);
    assert!(paths_text.contains(&rel("src/a.rs")), "{paths_text}");
    assert!(paths_text.contains(&rel("src/b.rs")), "{paths_text}");

    let platform = rt.state.platform;
    send_primary_enter(&mut rt, platform);
    rt.frame(0.0);
    assert!(find(&rt, DIFF_SHEET_KEY).is_none());
}

#[test]
fn other_approval_kinds_present_the_facts_the_tuis_panel_does() {
    let cases: Vec<(ApprovalSubject, Option<ActivityId>, bool, Vec<String>)> = vec![
        (
            ApprovalSubject::Command {
                command: "cargo check --tests".to_owned(),
                cwd: Some(fixtures::workspace().join("crates").join("app")),
                actions: vec![
                    CommandAction::Read {
                        command: "cat lib.rs".to_owned(),
                        name: "lib.rs".to_owned(),
                        path: fixtures::workspace().join("src").join("lib.rs"),
                    },
                    CommandAction::ListFiles {
                        command: "ls src".to_owned(),
                        path: Some(fixtures::workspace().join("src")),
                    },
                    CommandAction::Search {
                        command: "rg Approval src".to_owned(),
                        query: Some("Approval".to_owned()),
                        path: Some(fixtures::workspace().join("src")),
                    },
                    CommandAction::Unknown {
                        command: "custom-step".to_owned(),
                    },
                ],
            },
            Some(ActivityId::new()),
            true,
            vec![
                "Command: cargo check --tests".to_owned(),
                format!("Directory: {}", rel("crates/app")),
                "Read action: cat lib.rs".to_owned(),
                "Name: lib.rs".to_owned(),
                format!("Path: {}", rel("src/lib.rs")),
                "List files: ls src".to_owned(),
                "Search: rg Approval src".to_owned(),
                "Query: Approval".to_owned(),
                "Action: custom-step".to_owned(),
                "Tool row: Command".to_owned(),
                "Reason: Validate build".to_owned(),
                APPROVAL_DETAIL_TRUNCATED.to_owned(),
            ],
        ),
        (
            ApprovalSubject::Read {
                path: fixtures::workspace().join("secrets").join("example.txt"),
            },
            None,
            false,
            vec![format!("Read: {}", rel("secrets/example.txt"))],
        ),
        (
            ApprovalSubject::Network {
                host_or_url: "https://api.example.test/v1".to_owned(),
            },
            None,
            false,
            vec!["Network: https://api.example.test/v1".to_owned()],
        ),
        (
            ApprovalSubject::PermissionGrant {
                profile: serde_json::json!({ "mode": "workspace-write" }),
            },
            None,
            false,
            vec!["Permission grant:".to_owned(), "workspace-write".to_owned()],
        ),
        (
            ApprovalSubject::OtherTool {
                name: "fetch_release".to_owned(),
                input: serde_json::json!({ "repository": "shaman" }),
            },
            Some(ActivityId::new()),
            false,
            vec![
                "Other tool: fetch_release".to_owned(),
                "Input:".to_owned(),
                "repository".to_owned(),
                "Tool row: Tool".to_owned(),
            ],
        ),
        (
            ApprovalSubject::Unknown,
            None,
            false,
            vec!["Asks for something this Shaman does not know how to show".to_owned()],
        ),
    ];

    for (subject, tool_activity_id, detail_truncated, expected_lines) in cases {
        let (mut snapshot, turn_id) = working_snapshot();
        let id = ApprovalId::new();
        fixtures::act(
            &mut snapshot,
            Activity::Approval {
                id: ActivityId::new(),
                turn_id,
                approval: Approval {
                    id,
                    subject,
                    reason: Some("Validate build".to_owned()),
                },
                tool_activity_id,
                detail_truncated,
                outcome: ApprovalOutcome::Pending,
                decision: None,
                follow_up_error: None,
                asked_at: Some(SessionTimestamp(2_000)),
            },
        );
        snapshot.pending_approvals.push(id);
        snapshot.pending_approvals_revision = SessionRevision(1);

        let (rt, _, _) = open_session(&snapshot);
        let detail = text_of(&rt, APPROVAL_DETAIL_KEY);
        for expected in expected_lines {
            assert!(
                detail.contains(&expected),
                "missing {expected:?} in approval detail:\n{detail}"
            );
        }
    }
}

#[test]
fn approval_leaves_a_row_in_the_transcript_and_updates_when_decided() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (approval_id, activity_id) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );

    let (mut rt, _, reference) = open_session(&snapshot);
    let row_key = UnitKey::Activity(activity_id).to_string();
    let row_text = text_of(&rt, &line_key(&row_key));
    assert!(row_text.contains("Command · cargo test"), "{row_text}");
    assert!(row_text.contains("Pending"), "{row_text}");

    // Dismissing the Approval and clicking its Transcript row reopens it.
    send_key(&mut rt, Key::Escape, BARE);
    rt.frame(0.0);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());
    press(&mut rt, &line_key(&row_key));
    rt.frame(0.0);
    assert_eq!(rt.state.model.approval_panel().id(), Some(approval_id));

    // Reconcile the settled Decision and confirm the Transcript row says how it was answered.
    snapshot.revision = SessionRevision(2);
    snapshot.pending_approvals.clear();
    if let Some(Activity::Approval {
        outcome, decision, ..
    }) = snapshot
        .activities
        .iter_mut()
        .find(|a| a.id() == activity_id)
    {
        *outcome = ApprovalOutcome::Decided;
        *decision = Some(Decision::Accept);
    }
    hand(
        &mut rt,
        RuntimeEvent::ApprovalSubmissionReconciled {
            session: reference,
            id: approval_id,
            snapshot: Some(Box::new(snapshot)),
            error: None,
        },
    );
    rt.frame(0.0);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());
    // Answered, it stands behind its Turn's fold.
    rt.update(move |window, _| window.toggle_turn(turn_id));
    rt.frame(0.0);
    let decided_text = text_of(&rt, &line_key(&row_key));
    assert!(
        decided_text.contains("Accepted once"),
        "settled Transcript row says how it was answered: {decided_text}"
    );
}

#[test]
fn queued_prompts_stack_above_approval_panel_as_they_do_above_composer() {
    let (mut snapshot, turn_id) = working_snapshot();
    let prompt_id = PromptId::new();
    snapshot.prompts.push(Prompt {
        id: prompt_id,
        text: "Follow up after tests pass".to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        status: PromptStatus::Pending,
        admission_order: shaman_protocol::PromptOrder(1),
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );

    let (mut rt, _, _) = open_session(&snapshot);
    rt.frame(0.0);

    // While the Approval stands: queued prompts stack directly above the Approval panel.
    let queue_above_approval = rect(&rt, "queued-prompts");
    let approval_box = rect(&rt, APPROVAL_PANEL_KEY);
    assert!(
        queue_above_approval.bottom() <= approval_box.y,
        "queued prompts stand above Approval panel: queue={queue_above_approval:?}, approval={approval_box:?}"
    );
    assert_eq!(queue_above_approval.w, approval_box.w);
    assert!(
        text_of(&rt, &format!("queued-prompt-{prompt_id}")).contains("Follow up after tests pass")
    );

    // After dismissing the Approval: queued prompts stack identically above the composer.
    send_key(&mut rt, Key::Escape, BARE);
    rt.frame(0.0);
    let queue_above_composer = rect(&rt, "queued-prompts");
    let composer_box = rect(&rt, "composer-foot");
    assert!(
        queue_above_composer.bottom() <= composer_box.y,
        "queued prompts stand above composer: queue={queue_above_composer:?}, composer={composer_box:?}"
    );
    assert_eq!(queue_above_composer.w, composer_box.w);
}

#[test]
fn primary_i_opens_oldest_pending_intervention_and_cycles_to_next() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (first_id, _) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo check".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );
    let (second_id, _) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );

    let (mut rt, _, _) = open_session(&snapshot);
    rt.frame(0.0);
    assert_eq!(rt.state.model.approval_panel().id(), Some(first_id));
    assert_eq!(text_of(&rt, APPROVAL_COUNT_KEY), "1 of 2");

    // Dismiss both, then verify ⌘I / Ctrl+I opens oldest and cycles through next on every platform.
    for platform in Platform::ALL {
        rt.update(move |w, _| w.platform = platform);
        send_key(&mut rt, Key::Escape, BARE);
        rt.frame(0.0);
        assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());

        send_primary_i(&mut rt, platform);
        rt.frame(0.0);
        assert_eq!(rt.state.model.approval_panel().id(), Some(first_id));
        assert_eq!(text_of(&rt, APPROVAL_COUNT_KEY), "1 of 2");

        send_primary_i(&mut rt, platform);
        rt.frame(0.0);
        assert_eq!(rt.state.model.approval_panel().id(), Some(second_id));
        assert_eq!(text_of(&rt, APPROVAL_COUNT_KEY), "2 of 2");

        send_primary_i(&mut rt, platform);
        rt.frame(0.0);
        assert_eq!(rt.state.model.approval_panel().id(), Some(first_id));
    }
}

#[test]
fn approval_does_not_steal_focus_while_sidebar_search_holds_input() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (mut rt, _, _) = open_session(&snapshot);
    rt.update(|window, _| {
        window.sidebar.search.focused = true;
        window.composer.focused = false;
    });
    rt.frame(0.0);

    // An Approval arrives while Sidebar search holds input: does not present or steal focus.
    fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );
    snapshot.revision = SessionRevision(2);
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::snapshot(snapshot)),
    );
    rt.frame(0.0);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_none(),
        "Approval does not present while Sidebar search holds input"
    );
    assert!(rt.state.sidebar.search.focused);

    // Once Sidebar search gives up focus, the Approval presents itself and takes focus.
    rt.update(|window, _| window.sidebar.search.focused = false);
    rt.frame(0.0);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert!(!rt.state.composer.focused);
}

#[test]
fn approval_does_not_steal_focus_while_a_picker_dialog_is_open() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (mut rt, _, _) = open_session(&snapshot);

    // Open the Workspace Picker; its search field takes focus.
    rt.update(|window, _| window.open_workspace_picker());
    rt.frame(0.0);
    assert!(rt.state.model.workspace_picker().is_open());
    assert!(rt.state.pickers.workspace_search.focused);

    // An Approval arrives while the Workspace Picker is open: it must not present or steal focus.
    fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );
    snapshot.revision = SessionRevision(2);
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::snapshot(snapshot)),
    );
    rt.frame(0.0);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_none(),
        "Approval must not present while a picker dialog is open"
    );
    assert!(rt.state.model.workspace_picker().is_open());
    assert!(rt.state.pickers.workspace_search.focused);
    assert!(!rt.state.composer.focused);

    // Closing the picker lets the pending Approval present itself and take focus.
    rt.update(|window, _| window.close_pickers_and_focus_composer());
    rt.frame(0.0);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert!(!rt.state.composer.focused);
    assert!(rt.state.intervention_focused.is_some());

    // Opening a picker over a standing Approval suspends Approval focus without returning focus to the composer.
    rt.update(|window, _| window.open_workspace_picker());
    rt.frame(0.0);
    assert!(rt.state.model.workspace_picker().is_open());
    assert!(rt.state.pickers.workspace_search.focused);
    assert!(!rt.state.composer.focused);
    assert!(rt.state.intervention_focused.is_none());

    // Closing the picker returns focus to the standing Approval, not the composer.
    rt.update(|window, _| window.close_pickers_and_focus_composer());
    rt.frame(0.0);
    assert!(rt.state.intervention_focused.is_some());
    assert!(!rt.state.composer.focused);
}

#[test]
fn another_sessions_approval_marks_its_sidebar_row_and_nothing_else_in_the_window() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        settings_as(|settings| {
            settings.sidebar.row_density = shaman_protocol::SidebarRowDensity::Detailed;
        }),
    );
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("lists Sessions on start");

    let open_s = fixtures::session();
    let other_s = fixtures::session();
    let now = SessionTimestamp::now();
    let open_item = fixtures::listed_at(&open_s, "Open session", now);
    let other_item = fixtures::standing(
        fixtures::listed_at(&other_s, "Other session", now),
        SessionStanding::NeedsIntervention(Waiting {
            approvals: 1,
            questionnaires: 0,
        }),
        now,
    );
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request,
            sessions: vec![open_item, other_item],
        },
    );

    let open_ref = SessionReference::new(Default::default(), open_s.id);
    let other_ref = SessionReference::new(Default::default(), other_s.id);
    let mut open_snap = fixtures::snapshot(&open_s, "Open session");
    let settled = fixtures::turn(TurnStatus::Completed);
    open_snap.turns.push(settled);

    press(&mut rt, &crate::sessions::key_of(&open_ref));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: open_ref,
            snapshot: Box::new(open_snap),
        },
    );
    rt.frame(0.0);

    // Other Session's Sidebar row says it needs approval (both its visible slot and accessible name).
    let other_row_key = crate::sessions::key_of(&other_ref);
    let other_row = element(&rt, &other_row_key);
    assert_eq!(
        other_row.label.as_deref(),
        Some("Other session, needs approval")
    );
    let other_row_text = text_of(&rt, &other_row_key);
    assert!(
        other_row_text.contains("Needs approval"),
        "other Session's Sidebar row says Needs approval: {other_row_text}"
    );

    // Nothing else in the window reflects the other Session's Approval.
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());
    assert!(find(&rt, APPROVAL_WAY_BACK_KEY).is_none());
    assert!(find(&rt, "composer").is_some());
    assert!(rt.state.composer.focused);
}

#[test]
fn injectable_arming_timing_controls_guard_duration_without_sleeping() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (approval_id, _) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "echo hi".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );
    let (mut rt, mut replies, _) = open_session(&snapshot);
    rt.update(|w, _| w.timings.intervention_arming = Duration::from_millis(50));
    let _ = asked(&mut replies);

    rt.frame(0.03);
    send_key(&mut rt, Key::Text("1".to_owned()), BARE);
    assert!(submitted_decisions(&mut replies).is_empty());

    rt.frame(0.03);
    send_key(&mut rt, Key::Text("1".to_owned()), BARE);
    assert_eq!(
        submitted_decisions(&mut replies),
        vec![(approval_id, Decision::Accept)]
    );
}

#[test]
fn approval_scenes_pose_and_draw_cleanly() {
    let mut rt = opened().rt;

    pose(&mut rt, "approval-file-change");
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert!(find(&rt, APPROVAL_DIFF_KEY).is_some());
    assert!(find(&rt, APPROVAL_OPEN_DIFF_SHEET_KEY).is_some());

    pose(&mut rt, "approval-paths-only");
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert!(find(&rt, APPROVAL_PATHS_KEY).is_some());
    assert!(find(&rt, APPROVAL_DIFF_KEY).is_none());

    pose(&mut rt, "approval-command");
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert!(
        text_of(&rt, APPROVAL_DETAIL_KEY).contains("Command: cargo nextest run -p shaman-desktop")
    );

    pose(&mut rt, "approval-dismissed");
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());
    assert!(find(&rt, APPROVAL_WAY_BACK_KEY).is_some());
    assert!(find(&rt, "composer").is_some());
}

#[test]
fn submission_failure_and_unconfirmed_errors_remain_visible_above_approval_panel() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (approval_id, _) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );

    let (mut rt, mut replies, reference) = open_session(&snapshot);
    rt.frame(0.3);
    let _ = asked(&mut replies);

    // Submit Accept once -> panel enters Submitting state.
    send_key(&mut rt, Key::Text("1".to_owned()), BARE);
    assert_eq!(
        submitted_decisions(&mut replies),
        vec![(approval_id, Decision::Accept)]
    );

    // Case 1: authoritative read failed (`snapshot: None`) with unconfirmed error.
    let unconfirmed = "Decision status is unconfirmed. Reconnect to check before retrying.";
    hand(
        &mut rt,
        RuntimeEvent::ApprovalSubmissionReconciled {
            session: reference.clone(),
            id: approval_id,
            snapshot: None,
            error: Some(unconfirmed.to_owned()),
        },
    );
    rt.frame(0.0);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_some(),
        "Approval panel stays open while status is unconfirmed"
    );
    assert_eq!(
        text_of(&rt, "composer-line"),
        unconfirmed,
        "unconfirmed-status error is visible on composer-line while Approval panel stands"
    );
    assert!(
        rect(&rt, "composer-status").bottom() <= rect(&rt, APPROVAL_PANEL_KEY).y,
        "composer status line stands directly above the Approval panel"
    );

    // Case 2: authoritative read returns Pending with delivery-rejected error -> error visible and retry unlocked.
    let retry_msg = "Decision was not delivered. Review and retry.";
    snapshot.revision = SessionRevision(2);
    hand(
        &mut rt,
        RuntimeEvent::ApprovalSubmissionReconciled {
            session: reference,
            id: approval_id,
            snapshot: Some(Box::new(snapshot)),
            error: Some(retry_msg.to_owned()),
        },
    );
    rt.frame(0.0);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert_eq!(text_of(&rt, "composer-line"), retry_msg);
    assert!(!rt.state.model.approval_panel().is_submitting());
    send_key(&mut rt, Key::Text("1".to_owned()), BARE);
    assert_eq!(
        submitted_decisions(&mut replies),
        vec![(approval_id, Decision::Accept)],
        "reader can retry once Pending reconciliation unlocks submission"
    );
}

#[test]
fn approval_does_not_steal_focus_while_sidebar_scope_menu_holds_input() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (mut rt, _, _) = open_session(&snapshot);
    rt.update(|window, _| {
        window.sidebar.choosing_scope = true;
        window.composer.focused = false;
    });
    rt.frame(0.0);

    fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );
    snapshot.revision = SessionRevision(2);
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::snapshot(snapshot)),
    );
    rt.frame(0.0);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_none(),
        "Approval does not present while Sidebar scope menu holds input"
    );

    rt.update(|window, _| window.sidebar.choosing_scope = false);
    rt.frame(0.0);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_some());
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.focused && e.key.as_deref() == Some(APPROVAL_PANEL_KEY)),
        "Approval takes focus once Sidebar scope menu closes"
    );
}

#[test]
fn diff_sheet_chord_and_button_are_blocked_by_arming_guard() {
    let (mut snapshot, turn_id) = working_snapshot();
    let file = "src/transcript.rs";
    let file_path = fixtures::workspace().join(file);
    let edit_id = fixtures::act(&mut snapshot, fixtures::proposed_edit(turn_id, file));
    fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::FileChange {
            paths: vec![file_path.clone()],
            grant_root: None,
        },
        Some(edit_id),
        None,
    );

    let (mut rt, _, reference) = open_session(&snapshot);
    hand(
        &mut rt,
        RuntimeEvent::FileChangeDiffsRead {
            session: reference,
            activity_id: edit_id,
            revision: 1,
            result: Ok(FileChangeDiffs {
                revision: 1,
                files: vec![FileDiff {
                    path: file_path,
                    patch: fixtures::edit_patch(file),
                }],
            }),
        },
    );
    rt.frame(0.1);
    assert!(rt.state.approval_is_arming());

    // Inside the 250 ms arming guard: neither ⌘Return / Ctrl+Return nor clicking the button opens the Diff Sheet.
    let platform = rt.state.platform;
    send_primary_enter(&mut rt, platform);
    rt.frame(0.0);
    assert!(
        find(&rt, DIFF_SHEET_KEY).is_none(),
        "⌘Return / Ctrl+Return must not open Diff Sheet while arming"
    );
    press(&mut rt, APPROVAL_OPEN_DIFF_SHEET_KEY);
    rt.frame(0.0);
    assert!(
        find(&rt, DIFF_SHEET_KEY).is_none(),
        "Diff Sheet button must not open Diff Sheet while arming"
    );

    // Past the guard: ⌘Return / Ctrl+Return opens the Diff Sheet.
    rt.frame(0.2);
    assert!(!rt.state.approval_is_arming());
    send_primary_enter(&mut rt, platform);
    rt.frame(0.0);
    assert!(find(&rt, DIFF_SHEET_KEY).is_some());
}

#[test]
fn primary_i_refocuses_already_standing_approval_from_sidebar_search() {
    let (mut snapshot, turn_id) = working_snapshot();
    let (approval_id, _) = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        None,
    );

    let (mut rt, _, _) = open_session(&snapshot);
    rt.frame(0.3);
    assert_eq!(rt.state.model.approval_panel().id(), Some(approval_id));

    // Focus moves away to the Sidebar search box while the single Approval remains standing.
    press(&mut rt, "sidebar-search");
    rt.frame(0.0);
    assert!(rt.state.sidebar.search.focused);
    assert!(
        !rt.elements()
            .iter()
            .any(|e| !e.exiting && e.focused && e.key.as_deref() == Some(APPROVAL_PANEL_KEY)),
        "Approval panel no longer holds focus while Sidebar search is focused"
    );

    // Pressing ⌘I / Ctrl+I returns focus directly to the standing Approval panel.
    let platform = rt.state.platform;
    send_primary_i(&mut rt, platform);
    rt.frame(0.0);
    assert!(!rt.state.sidebar.search.focused);
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.focused && e.key.as_deref() == Some(APPROVAL_PANEL_KEY)),
        "⌘I / Ctrl+I refocuses the standing Approval panel from Sidebar search"
    );
}

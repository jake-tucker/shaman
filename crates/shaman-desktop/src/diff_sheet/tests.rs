//! Tests for inline File Change diffs, the Diff Sheet modal, keyboard navigation, and parsing each
//! Provider's captured diffs under the Server's header with Rune's diff parser (issue #865).

use std::path::{Path, PathBuf};
use std::time::Duration;

use rune::{Key, KeyEvent, Mods, Runtime};
use rune_kit::diff::{DiffMode, FileStatus};
use shaman::provider::{
    ProviderActivityId, ProviderEvent, ProviderFileChangeStatus, ReportedDiffBody, ReportedFileDiff,
};
use shaman_client_model::events::{ManagedEvent, SessionEvent};
use shaman_client_model::file_diffs::{
    COULD_NOT_LOAD_DIFF, DiffLayout, FileChangeDiffFailure, FileChangeDiffRequest,
    TOO_LARGE_TO_SHOW, TRY_AGAIN, remote_unreachable_diff,
};
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, EffectiveSettings, FileChange, FileChangeDiffSummary,
    FileChangeDiffs, FileDiff, FileDiffSummary, GroupPosture, Outlook, SessionReference,
    SessionRevision, SessionSnapshot, TurnStatus,
};

use super::*;
use crate::fixtures;
use crate::platform::Platform;
use crate::served::{TestServer, say};
use crate::testing::{
    Opened, asked, element, find, hand, land, opened, press, running, said_by, settings_as,
    text_of, within,
};
use crate::transcript::{line_key, opened_key};
use crate::window::Window;

const BARE: Mods = Mods {
    shift: false,
    cmd: false,
    alt: false,
    ctrl: false,
    logo: false,
};

const CTRL: Mods = Mods { ctrl: true, ..BARE };

fn activity_key(activity_id: ActivityId) -> String {
    UnitKey::Activity(activity_id).to_string()
}

fn rel(path: &str) -> String {
    transcript_path(&fixtures::workspace().join(path), &fixtures::workspace())
}

fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(1.0);
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn ctrl_letter(platform: Platform, letter: char) -> Key {
    match platform {
        Platform::Mac => Key::Text(letter.to_string()),
        Platform::Windows | Platform::Linux => Key::Command(letter),
    }
}

fn open_session(
    origin: Outlook,
    snapshot: &SessionSnapshot,
    edit_settings: impl FnOnce(&mut EffectiveSettings),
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
            settings.transcript.compact_progress = false;
            settings.transcript.groups = GroupPosture::Off;
            edit_settings(settings);
        }),
    );
    let _ = asked(&mut replies);

    let reference = SessionReference::new(origin.clone(), snapshot.session.id);
    rt.update({
        let origin = origin.clone();
        let reference = reference.clone();
        let snapshot = snapshot.clone();
        move |window, _| {
            if origin != Outlook::Local {
                fixtures::turned(window, origin);
            }
            window.open_session(reference.clone());
            let _ = window.model.apply(
                shaman_client_model::entrance::ClientEvent::SessionAttached {
                    snapshot: Box::new(snapshot),
                    moment: std::time::Instant::now(),
                },
            );
            window.sync_diffs();
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);
    (rt, replies, reference)
}

fn diff_requests(replies: &mut Replies<crate::run::Desktop>) -> Vec<FileChangeDiffRequest> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ReadFileChangeDiffs {
                session,
                activity_id,
                revision,
            }) => Some(FileChangeDiffRequest {
                session,
                activity_id,
                revision,
            }),
            _ => None,
        })
        .collect()
}

fn hand_diffs(
    rt: &mut Runtime<Window>,
    request: &FileChangeDiffRequest,
    result: Result<FileChangeDiffs, FileChangeDiffFailure>,
) {
    hand(
        rt,
        RuntimeEvent::FileChangeDiffsRead {
            session: request.session.clone(),
            activity_id: request.activity_id,
            revision: request.revision,
            result,
        },
    );
}

fn active_turn_with_activities(
    build: impl FnOnce(shaman_protocol::TurnId) -> Vec<Activity>,
) -> (SessionSnapshot, shaman_protocol::TurnId, Vec<ActivityId>) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Diff test");
    let turn = fixtures::turn(TurnStatus::Active);
    let turn_id = turn.id;
    let ids = build(turn_id)
        .into_iter()
        .map(|activity| fixtures::act(&mut snapshot, activity))
        .collect();
    snapshot.turns.push(turn);
    (snapshot, turn_id, ids)
}

fn long_patch(file: &str, lines: usize) -> String {
    let path = fixtures::workspace().join(file);
    let header = path.to_string_lossy().replace('\\', "/");
    let mut patch = format!("--- a/{header}\n+++ b/{header}\n@@ -1,1 +1,{lines} @@\n-old\n");
    for i in 1..=lines {
        patch.push_str(&format!("+pub const LINE_{i}: usize = {i};\n"));
    }
    patch
}

// ---- Acceptance criteria 1, 2, 3, 4, 5, 6 ----

#[test]
fn a_file_change_with_a_kept_diff_opens_under_its_row_and_has_a_second_way_into_the_diff_sheet() {
    let (snapshot, _, ids) =
        active_turn_with_activities(|turn| vec![fixtures::edit(turn, "src/transcript.rs")]);
    let edit_id = ids[0];
    let (mut rt, mut replies, reference) = open_session(Outlook::Local, &snapshot, |_| ());
    let key = activity_key(edit_id);

    // Clicking the File Change row opens it inline and asks the runtime for its diffs.
    assert!(find(&rt, &opened_key(&key)).is_none());
    press(&mut rt, &line_key(&key));
    let requests = diff_requests(&mut replies);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].activity_id, edit_id);
    assert!(
        find(&rt, &format!("{key}-diff-loading")).is_some(),
        "while loading, the inline slot says so"
    );

    // Deliver the fetched diff.
    hand_diffs(
        &mut rt,
        &requests[0],
        Ok(FileChangeDiffs {
            revision: 1,
            files: vec![FileDiff {
                path: fixtures::workspace().join("src/transcript.rs"),
                patch: fixtures::edit_patch("src/transcript.rs"),
            }],
        }),
    );
    settle(&mut rt);

    assert!(
        find(&rt, &format!("{key}-diff")).is_some(),
        "the unified diff draws under the File Change's row"
    );
    assert_eq!(
        rt.state.inline_diff_state(edit_id).mode(),
        DiffMode::Unified,
        "inline diffs are always unified"
    );
    assert_eq!(
        rt.state.inline_diff_state(edit_id).files()[0].path(),
        rel("src/transcript.rs"),
        "paths are relativized to the Session's Workspace"
    );

    // Second way in: the sibling button opens the Diff Sheet on it without refetching.
    press(&mut rt, &sheet_button_key(&key));
    settle(&mut rt);
    assert!(
        find(&rt, DIFF_SHEET_KEY).is_some(),
        "the Diff Sheet modal opens"
    );
    assert!(
        find(&rt, DIFF_SHEET_DIFF_KEY).is_some(),
        "the Diff Sheet renders the cached diff"
    );
    assert!(
        diff_requests(&mut replies).is_empty(),
        "opening the sheet reuses the cached diff for {reference:?}"
    );
    assert_eq!(
        rt.state.sheet_diff_state().mode(),
        DiffMode::Split,
        "the Diff Sheet opens in side-by-side layout by default"
    );
}

#[test]
fn a_file_change_with_no_diff_shows_its_paths_alone_and_does_not_open_and_too_large_reads_too_large_to_show()
 {
    let (snapshot, _, ids) = active_turn_with_activities(|turn| {
        let single_no_diff = Activity::FileChange {
            id: ActivityId::new(),
            turn_id: turn,
            status: ActivityStatus::Completed,
            changes: vec![FileChange::Update {
                path: fixtures::workspace().join("src/plain.rs"),
                moved_to: None,
            }],
            diff_summary: None,
        };
        let multi_no_diff = Activity::FileChange {
            id: ActivityId::new(),
            turn_id: turn,
            status: ActivityStatus::Completed,
            changes: vec![
                FileChange::Add {
                    path: fixtures::workspace().join("src/one.rs"),
                },
                FileChange::Delete {
                    path: fixtures::workspace().join("src/two.rs"),
                },
            ],
            diff_summary: None,
        };
        let too_large = fixtures::edit_too_large(turn, "src/generated.rs");
        let kept_over_cap = Activity::FileChange {
            id: ActivityId::new(),
            turn_id: turn,
            status: ActivityStatus::Completed,
            changes: vec![FileChange::Update {
                path: fixtures::workspace().join("src/huge.rs"),
                moved_to: None,
            }],
            diff_summary: Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(
                    fixtures::workspace().join("src/huge.rs"),
                    5000,
                    0,
                )],
            }),
        };
        vec![single_no_diff, multi_no_diff, too_large, kept_over_cap]
    });
    let (mut rt, mut replies, _) = open_session(Outlook::Local, &snapshot, |_| ());

    // Single-file no-diff: non-interactive group, no Diff Sheet button, does not open.
    let single_key = activity_key(ids[0]);
    let single_line = element(&rt, &line_key(&single_key));
    assert_eq!(single_line.role, "group");
    assert!(find(&rt, &sheet_button_key(&single_key)).is_none());
    press(&mut rt, &line_key(&single_key));
    assert!(find(&rt, &opened_key(&single_key)).is_none());
    assert!(diff_requests(&mut replies).is_empty());

    // Multi-file no-diff: shows all its paths directly beneath its line and does not open.
    let multi_key = activity_key(ids[1]);
    assert_eq!(element(&rt, &line_key(&multi_key)).role, "group");
    assert!(find(&rt, &sheet_button_key(&multi_key)).is_none());
    let paths_text = text_of(&rt, &format!("{multi_key}-paths"));
    assert!(
        paths_text.contains(&rel("src/one.rs")) && paths_text.contains(&rel("src/two.rs")),
        "all touched paths are shown directly: {paths_text:?}"
    );

    // Server-reported TooLarge file: opens and reads "Too large to show" both inline and in sheet.
    let too_large_key = activity_key(ids[2]);
    press(&mut rt, &line_key(&too_large_key));
    settle(&mut rt);
    assert!(
        diff_requests(&mut replies).is_empty(),
        "no route call is needed when every file is already known to be too large"
    );
    assert!(
        text_of(&rt, &format!("{too_large_key}-too-large-0")).contains(TOO_LARGE_TO_SHOW),
        "inline slot reads {TOO_LARGE_TO_SHOW:?}"
    );
    press(&mut rt, &sheet_button_key(&too_large_key));
    settle(&mut rt);
    assert!(
        text_of(&rt, "diff-sheet-too-large-0").contains(TOO_LARGE_TO_SHOW),
        "Diff Sheet reads {TOO_LARGE_TO_SHOW:?}"
    );
    send_key(&mut rt, Key::Escape, BARE);
    settle(&mut rt);

    // View-side 256 KiB cap before Rune's diff parser: an oversized patch returned by a Server still
    // reads "Too large to show".
    let huge_key = activity_key(ids[3]);
    press(&mut rt, &line_key(&huge_key));
    let requests = diff_requests(&mut replies);
    assert_eq!(requests.len(), 1);
    let huge_patch = format!(
        "--- a/src/huge.rs\n+++ b/src/huge.rs\n@@ -0,0 +1,1 @@\n+{}\n",
        "x".repeat(MAX_FILE_PATCH_BYTES + 128)
    );
    hand_diffs(
        &mut rt,
        &requests[0],
        Ok(FileChangeDiffs {
            revision: 1,
            files: vec![FileDiff {
                path: fixtures::workspace().join("src/huge.rs"),
                patch: huge_patch,
            }],
        }),
    );
    settle(&mut rt);
    assert!(
        find(&rt, &format!("{huge_key}-diff")).is_none(),
        "oversized patch is not passed into Rune's DiffView"
    );
    assert!(
        text_of(&rt, &format!("{huge_key}-too-large-0")).contains(TOO_LARGE_TO_SHOW),
        "view-side cap falls back to {TOO_LARGE_TO_SHOW:?}"
    );
}

#[test]
fn a_working_file_change_shows_its_paths_and_no_growing_diff() {
    let (snapshot, _, ids) = active_turn_with_activities(|turn| {
        vec![Activity::FileChange {
            id: ActivityId::new(),
            turn_id: turn,
            status: ActivityStatus::Active,
            changes: vec![
                FileChange::Update {
                    path: fixtures::workspace().join("src/a.rs"),
                    moved_to: None,
                },
                FileChange::Add {
                    path: fixtures::workspace().join("src/b.rs"),
                },
            ],
            // Even if proposed diff summary already arrived while working, no growing diff opens.
            diff_summary: Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(
                    fixtures::workspace().join("src/a.rs"),
                    3,
                    1,
                )],
            }),
        }]
    });
    let (mut rt, mut replies, _) = open_session(Outlook::Local, &snapshot, |_| ());
    let key = activity_key(ids[0]);

    assert_eq!(element(&rt, &line_key(&key)).role, "group");
    assert!(find(&rt, &sheet_button_key(&key)).is_none());
    let paths = text_of(&rt, &format!("{key}-paths"));
    assert!(paths.contains(&rel("src/a.rs")) && paths.contains(&rel("src/b.rs")));

    press(&mut rt, &line_key(&key));
    assert!(find(&rt, &opened_key(&key)).is_none());
    assert!(diff_requests(&mut replies).is_empty());
}

#[test]
fn an_unreachable_remote_shows_its_message_and_loads_on_recovery_and_other_failure_offers_try_again_and_sheet_opens_either_way()
 {
    let studio = Outlook::Remote("studio".to_owned());
    let (snapshot, _, ids) = active_turn_with_activities(|turn| {
        vec![
            fixtures::edit(turn, "src/first.rs"),
            fixtures::edit(turn, "src/second.rs"),
        ]
    });
    let (first_id, second_id) = (ids[0], ids[1]);
    let (mut rt, mut replies, _) = open_session(studio.clone(), &snapshot, |_| ());

    // Mark "studio" unreachable via its catalog stream.
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: ManagedEvent::Recovering(shaman_managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            }),
        },
    );
    let _ = asked(&mut replies);

    // 1. Unreachable Remote: inline shows the unreachable message, and the Diff Sheet still opens.
    let first_key = activity_key(first_id);
    press(&mut rt, &line_key(&first_key));
    settle(&mut rt);
    assert!(
        diff_requests(&mut replies).is_empty(),
        "no fetch is sent while studio is already known to be unreachable"
    );
    assert_eq!(
        text_of(&rt, &format!("{first_key}-diff-unreachable")),
        remote_unreachable_diff("studio")
    );

    press(&mut rt, &sheet_button_key(&first_key));
    settle(&mut rt);
    assert!(find(&rt, DIFF_SHEET_KEY).is_some());
    assert_eq!(
        text_of(&rt, "diff-sheet-unreachable"),
        "studio is unreachable. This diff loads when it answers."
    );

    // When studio answers again, the diff loads by itself.
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio,
            event: ManagedEvent::RemoteRecovered,
        },
    );
    let recovery_requests = diff_requests(&mut replies);
    assert_eq!(recovery_requests.len(), 1);
    assert_eq!(recovery_requests[0].activity_id, first_id);

    hand_diffs(
        &mut rt,
        &recovery_requests[0],
        Ok(FileChangeDiffs {
            revision: 1,
            files: vec![FileDiff {
                path: fixtures::workspace().join("src/first.rs"),
                patch: fixtures::edit_patch("src/first.rs"),
            }],
        }),
    );
    settle(&mut rt);
    assert!(
        find(&rt, DIFF_SHEET_DIFF_KEY).is_some(),
        "Diff Sheet swaps to the loaded diff once studio answers"
    );
    send_key(&mut rt, Key::Escape, BARE);
    settle(&mut rt);

    // 2. Any other failure: reads "Couldn't load this diff." with "Try again"; sheet opens either way.
    let second_key = activity_key(second_id);
    press(&mut rt, &line_key(&second_key));
    let requests = diff_requests(&mut replies);
    assert_eq!(requests.len(), 1);
    hand_diffs(
        &mut rt,
        &requests[0],
        Err(FileChangeDiffFailure::Failed(
            "unexpected EOF reading diff".to_owned(),
        )),
    );
    settle(&mut rt);
    let inline_failed = text_of(&rt, &format!("{second_key}-diff-failed"));
    assert!(inline_failed.contains(COULD_NOT_LOAD_DIFF));
    assert!(inline_failed.contains(TRY_AGAIN));

    // Diff Sheet still opens on the failed File Change and offers "Try again".
    press(&mut rt, &sheet_button_key(&second_key));
    settle(&mut rt);
    assert!(find(&rt, DIFF_SHEET_KEY).is_some());
    let sheet_failed = text_of(&rt, "diff-sheet-failed");
    assert!(sheet_failed.contains(COULD_NOT_LOAD_DIFF));
    assert!(sheet_failed.contains(TRY_AGAIN));

    press(&mut rt, DIFF_SHEET_RETRY_KEY);
    let retry_requests = diff_requests(&mut replies);
    assert_eq!(retry_requests.len(), 1);
    assert_eq!(retry_requests[0].activity_id, second_id);
}

#[test]
fn a_fetched_diff_is_kept_for_the_session_and_refetched_when_the_activity_summary_changes() {
    let (mut snapshot, _, ids) =
        active_turn_with_activities(|turn| vec![fixtures::edit(turn, "src/lib.rs")]);
    let edit_id = ids[0];
    let (mut rt, mut replies, _) = open_session(Outlook::Local, &snapshot, |_| ());
    let key = activity_key(edit_id);

    // Open -> fetch -> deliver.
    press(&mut rt, &line_key(&key));
    let first = diff_requests(&mut replies);
    assert_eq!(first.len(), 1);
    hand_diffs(
        &mut rt,
        &first[0],
        Ok(FileChangeDiffs {
            revision: 1,
            files: vec![FileDiff {
                path: fixtures::workspace().join("src/lib.rs"),
                patch: fixtures::edit_patch("src/lib.rs"),
            }],
        }),
    );
    settle(&mut rt);

    // Shut and reopen: kept without refetching.
    press(&mut rt, &line_key(&key));
    settle(&mut rt);
    press(&mut rt, &line_key(&key));
    settle(&mut rt);
    assert!(diff_requests(&mut replies).is_empty());
    assert!(find(&rt, &format!("{key}-diff")).is_some());

    // A newer Snapshot reports that the Activity's diff summary changed -> refetches automatically.
    snapshot.revision = SessionRevision(2);
    if let Activity::FileChange { diff_summary, .. } = &mut snapshot.activities[0] {
        *diff_summary = Some(FileChangeDiffSummary {
            revision: 2,
            files: vec![FileDiffSummary::kept(
                fixtures::workspace().join("src/lib.rs"),
                5,
                2,
            )],
        });
    }
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(snapshot))),
    );
    settle(&mut rt);
    let refetched = diff_requests(&mut replies);
    assert_eq!(refetched.len(), 1);
    assert_eq!(refetched[0].activity_id, edit_id);
    assert_eq!(refetched[0].revision, 2);
}

#[test]
fn a_pre_route_remote_answering_empty_reads_as_a_file_change_with_no_diff() {
    let studio = Outlook::Remote("studio".to_owned());
    let (snapshot, _, ids) =
        active_turn_with_activities(|turn| vec![fixtures::edit(turn, "src/old_remote.rs")]);
    let edit_id = ids[0];
    let (mut rt, mut replies, _) = open_session(studio, &snapshot, |_| ());
    let key = activity_key(edit_id);

    press(&mut rt, &line_key(&key));
    let requests = diff_requests(&mut replies);
    assert_eq!(requests.len(), 1);

    // Pre-route Remote returns Ok(FileChangeDiffs::default()) via ServerTooOld handling in shaman-client.
    hand_diffs(&mut rt, &requests[0], Ok(FileChangeDiffs::default()));
    settle(&mut rt);

    assert_eq!(
        element(&rt, &line_key(&key)).role,
        "group",
        "now reads as a non-openable File Change with no diff"
    );
    assert!(find(&rt, &sheet_button_key(&key)).is_none());
    assert!(find(&rt, &opened_key(&key)).is_none());
}

// ---- Acceptance criterion 7: Diff Sheet keyboard navigation ----

#[test]
fn diff_sheet_keyboard_steps_side_list_pages_diff_reaches_layout_switch_by_tab_and_closes_on_esc() {
    let (snapshot, _, ids) = active_turn_with_activities(|turn| {
        vec![
            fixtures::read(turn, "src/read.rs", fixtures::READ),
            fixtures::command(turn, "cargo test", ActivityStatus::Completed),
            fixtures::edit(turn, "src/long.rs"),
        ]
    });
    let (read_id, cmd_id, edit_id) = (ids[0], ids[1], ids[2]);
    let (mut rt, mut replies, _) = open_session(Outlook::Local, &snapshot, |_| ());

    // Ensure the composer holds focus before opening the Diff Sheet so we verify focus returns
    // cleanly on close (spec E10).
    rt.update(|window, _| {
        window.platform = Platform::Mac;
        window.composer.focused = true;
    });
    settle(&mut rt);
    assert!(
        element(&rt, "composer").focused,
        "composer holds focus before opening the Diff Sheet"
    );

    // Open the Diff Sheet via its button and deliver a long diff so PageDown/PageUp scroll it.
    let edit_key = activity_key(edit_id);
    press(&mut rt, &sheet_button_key(&edit_key));
    let requests = diff_requests(&mut replies);
    assert_eq!(requests.len(), 1);
    hand_diffs(
        &mut rt,
        &requests[0],
        Ok(FileChangeDiffs {
            revision: 1,
            files: vec![FileDiff {
                path: fixtures::workspace().join("src/long.rs"),
                patch: long_patch("src/long.rs", 220),
            }],
        }),
    );
    settle(&mut rt);

    // 1. Side list holds the keys on open.
    assert!(
        element(&rt, DIFF_SHEET_LIST_KEY).focused,
        "the side list holds the keys when the Diff Sheet opens"
    );
    assert_eq!(rt.state.model.diff_sheet().unwrap().selected, edit_id);

    // 2. PageDown and PageUp scroll the diff while the side list keeps focus.
    let first_drawn_line = |rt: &Runtime<Window>| {
        within(rt, DIFF_SHEET_DIFF_KEY)
            .into_iter()
            .filter_map(|e| e.text.map(|t| (t, e.rect[1])))
            .find(|(t, _)| t.contains("LINE_"))
            .unwrap_or_default()
    };
    let initial_line = first_drawn_line(&rt);
    send_key(&mut rt, Key::PageDown, BARE);
    settle(&mut rt);
    let paged_down_line = first_drawn_line(&rt);
    assert_ne!(
        paged_down_line, initial_line,
        "PageDown scrolled the diff: {initial_line:?} -> {paged_down_line:?}"
    );
    send_key(&mut rt, Key::PageUp, BARE);
    settle(&mut rt);
    let paged_up_line = first_drawn_line(&rt);
    assert_eq!(
        paged_up_line, initial_line,
        "PageUp scrolled the diff back up: {paged_down_line:?} -> {paged_up_line:?}"
    );
    assert!(
        element(&rt, DIFF_SHEET_LIST_KEY).focused,
        "paging the diff leaves focus on the side list"
    );

    // 3. List keys step through the Turn's work (Up/Down, plus Ctrl+P/Ctrl+N on Mac).
    send_key(&mut rt, Key::Up, BARE);
    assert_eq!(rt.state.model.diff_sheet().unwrap().selected, cmd_id);
    assert!(
        find(&rt, "diff-sheet-command-output").is_some(),
        "stepping onto a Command shows its output"
    );

    send_key(&mut rt, ctrl_letter(Platform::Mac, 'p'), CTRL);
    assert_eq!(
        rt.state.model.diff_sheet().unwrap().selected,
        read_id,
        "Ctrl+P steps up on macOS"
    );
    assert!(
        find(&rt, "diff-sheet-file-read").is_some(),
        "stepping onto a file read shows its file"
    );

    send_key(&mut rt, ctrl_letter(Platform::Mac, 'n'), CTRL);
    assert_eq!(
        rt.state.model.diff_sheet().unwrap().selected,
        cmd_id,
        "Ctrl+N steps down on macOS"
    );

    // On Windows and Linux, Ctrl+N / Ctrl+P do not step the list; Down does.
    for platform in [Platform::Windows, Platform::Linux] {
        rt.update(move |window, _| window.platform = platform);
        send_key(&mut rt, ctrl_letter(platform, 'n'), CTRL);
        assert_eq!(
            rt.state.model.diff_sheet().unwrap().selected,
            cmd_id,
            "Ctrl+N does not step on {platform:?}"
        );
        send_key(&mut rt, ctrl_letter(platform, 'p'), CTRL);
        assert_eq!(
            rt.state.model.diff_sheet().unwrap().selected,
            cmd_id,
            "Ctrl+P does not step on {platform:?}"
        );
    }

    send_key(&mut rt, Key::Down, BARE);
    settle(&mut rt);
    assert_eq!(rt.state.model.diff_sheet().unwrap().selected, edit_id);

    // 4. Tab reaches the Unified / Side by side switch, and switching updates layout.
    send_key(&mut rt, Key::Tab, BARE);
    let layout_focused = within(&rt, DIFF_SHEET_LAYOUT_KEY)
        .into_iter()
        .any(|e| e.focused);
    assert!(
        layout_focused,
        "Tab reached the Unified / Side by side switch"
    );
    // Left moves from Side by side (segment1) to Unified (segment0), and Enter picks it.
    send_key(&mut rt, Key::Left, BARE);
    send_key(&mut rt, Key::Enter, BARE);
    settle(&mut rt);
    assert_eq!(
        rt.state.model.diff_sheet().unwrap().layout,
        DiffLayout::Unified
    );
    assert_eq!(rt.state.sheet_diff_state().mode(), DiffMode::Unified);

    // 5. Esc shuts the Diff Sheet and returns keyboard focus to the composer.
    send_key(&mut rt, Key::Escape, BARE);
    settle(&mut rt);
    assert!(rt.state.model.diff_sheet().is_none());
    assert!(find(&rt, DIFF_SHEET_KEY).is_none());
    assert!(
        element(&rt, "composer").focused,
        "closing the Diff Sheet with Esc returns focus to the composer"
    );

    // Reopening and closing via the header close button also returns focus to the composer.
    press(&mut rt, &sheet_button_key(&edit_key));
    settle(&mut rt);
    assert!(element(&rt, DIFF_SHEET_LIST_KEY).focused);
    press(&mut rt, DIFF_SHEET_CLOSE_KEY);
    settle(&mut rt);
    assert!(find(&rt, DIFF_SHEET_KEY).is_none());
    assert!(
        element(&rt, "composer").focused,
        "closing the Diff Sheet via its close button returns focus to the composer"
    );
    let _ = said_by(&rt, "window");
}

#[test]
fn reconcile_in_window_fetches_diffs_on_expanded_posture_switch_back_and_active_completion() {
    let (mut snapshot, _, ids) = active_turn_with_activities(|turn| {
        let settled = fixtures::edit(turn, "src/settled.rs");
        let active = Activity::FileChange {
            id: ActivityId::new(),
            turn_id: turn,
            status: ActivityStatus::Active,
            changes: vec![FileChange::Update {
                path: fixtures::workspace().join("src/working.rs"),
                moved_to: None,
            }],
            diff_summary: Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(
                    fixtures::workspace().join("src/working.rs"),
                    2,
                    1,
                )],
            }),
        };
        vec![settled, active]
    });
    let (settled_id, active_id) = (ids[0], ids[1]);
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        settings_as(|settings| {
            settings.transcript.compact_progress = false;
            settings.transcript.groups = GroupPosture::Off;
            settings.transcript.default_fold_posture = shaman_protocol::FoldPosture::Expanded;
        }),
    );
    let _ = asked(&mut replies);

    // Attach under expanded posture -> settled File Change fetches immediately.
    let reference = SessionReference::new(Outlook::Local, snapshot.session.id);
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
    settle(&mut rt);
    let initial = diff_requests(&mut replies);
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].activity_id, settled_id);

    // Active File Change completes -> fetches automatically under expanded posture.
    snapshot.revision = SessionRevision(2);
    if let Activity::FileChange { status, .. } = &mut snapshot.activities[1] {
        *status = ActivityStatus::Completed;
    }
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(snapshot.clone()))),
    );
    settle(&mut rt);
    let completed = diff_requests(&mut replies);
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].activity_id, active_id);

    // Switch to Session B and back to Session A -> expanded File Changes refetch on re-attach.
    let other_session = fixtures::session();
    let other_snap = fixtures::snapshot(&other_session, "Other");
    let other_ref = SessionReference::new(Outlook::Local, other_session.id);
    rt.update({
        let other_ref = other_ref.clone();
        move |window, _| window.open_session(other_ref)
    });
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: other_ref,
            snapshot: Box::new(other_snap),
        },
    );
    let _ = asked(&mut replies);

    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    let _ = asked(&mut replies);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut rt);
    let refetched: Vec<ActivityId> = diff_requests(&mut replies)
        .into_iter()
        .map(|req| req.activity_id)
        .collect();
    assert_eq!(refetched, vec![settled_id, active_id]);
}

#[test]
fn mixed_kept_and_paths_only_file_change_renders_both_inline_and_in_diff_sheet() {
    let (snapshot, _, ids) = active_turn_with_activities(|turn| {
        vec![Activity::FileChange {
            id: ActivityId::new(),
            turn_id: turn,
            status: ActivityStatus::Completed,
            changes: vec![
                FileChange::Update {
                    path: fixtures::workspace().join("src/transcript.rs"),
                    moved_to: None,
                },
                FileChange::Add {
                    path: fixtures::workspace().join("src/empty.txt"),
                },
            ],
            // Only src/transcript.rs has a kept diff; src/empty.txt is paths-only.
            diff_summary: Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(
                    fixtures::workspace().join("src/transcript.rs"),
                    2,
                    1,
                )],
            }),
        }]
    });
    let edit_id = ids[0];
    let (mut rt, mut replies, _) = open_session(Outlook::Local, &snapshot, |_| ());
    let key = activity_key(edit_id);

    press(&mut rt, &line_key(&key));
    let requests = diff_requests(&mut replies);
    assert_eq!(requests.len(), 1);
    hand_diffs(
        &mut rt,
        &requests[0],
        Ok(FileChangeDiffs {
            revision: 1,
            files: vec![FileDiff {
                path: fixtures::workspace().join("src/transcript.rs"),
                patch: fixtures::edit_patch("src/transcript.rs"),
            }],
        }),
    );
    settle(&mut rt);

    assert!(find(&rt, &format!("{key}-diff")).is_some());
    assert!(
        text_of(&rt, &format!("{key}-paths-only")).contains(&rel("src/empty.txt")),
        "inline view renders paths-only files beside the kept diff"
    );

    press(&mut rt, &sheet_button_key(&key));
    settle(&mut rt);
    assert!(find(&rt, DIFF_SHEET_DIFF_KEY).is_some());
    assert!(
        text_of(&rt, "diff-sheet-paths-only").contains(&rel("src/empty.txt")),
        "Diff Sheet renders paths-only files beside the kept diff"
    );
}

#[test]
fn too_large_only_file_change_updates_when_summary_revision_changes() {
    let (mut snapshot, _, ids) = active_turn_with_activities(|turn| {
        vec![fixtures::edit_too_large(turn, "src/first_big.rs")]
    });
    let edit_id = ids[0];
    let (mut rt, _replies, _) = open_session(Outlook::Local, &snapshot, |_| ());
    let key = activity_key(edit_id);

    press(&mut rt, &line_key(&key));
    settle(&mut rt);
    assert!(
        text_of(&rt, &format!("{key}-too-large-0")).contains(&rel("src/first_big.rs")),
        "rev 1 shows first_big.rs"
    );

    // Update summary revision to rev 2 with a second too-large file; cached PreparedDiff must rebuild.
    snapshot.revision = SessionRevision(2);
    if let Activity::FileChange {
        changes,
        diff_summary,
        ..
    } = &mut snapshot.activities[0]
    {
        changes.push(FileChange::Update {
            path: fixtures::workspace().join("src/second_big.rs"),
            moved_to: None,
        });
        *diff_summary = Some(FileChangeDiffSummary {
            revision: 2,
            files: vec![
                FileDiffSummary::not_kept_because(
                    fixtures::workspace().join("src/first_big.rs"),
                    812,
                    340,
                    shaman_protocol::DiffNotKept::TooLarge,
                ),
                FileDiffSummary::not_kept_because(
                    fixtures::workspace().join("src/second_big.rs"),
                    900,
                    100,
                    shaman_protocol::DiffNotKept::TooLarge,
                ),
            ],
        });
    }
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(snapshot))),
    );
    settle(&mut rt);
    assert!(
        text_of(&rt, &format!("{key}-too-large-1")).contains(&rel("src/second_big.rs")),
        "rev 2 rebuilds prepared.too_large with second_big.rs"
    );
}

#[test]
fn prepare_slots_enforces_one_mib_file_change_cap_while_keeping_later_small_files() {
    let ws = fixtures::workspace();
    let make_patch = |name: &str, body_len: usize| -> String {
        let path = ws.join(name);
        let header = path.to_string_lossy().replace('\\', "/");
        format!(
            "--- a/{header}\n+++ b/{header}\n@@ -0,0 +1,1 @@\n+{}\n",
            "x".repeat(body_len)
        )
    };

    // Five ~250 KiB files (each under 256 KiB): first four total ~1000 KiB <= 1 MiB and parse;
    // the fifth would exceed 1 MiB so it lands in `too_large`; a small sixth file still fits.
    let names = ["f1.rs", "f2.rs", "f3.rs", "f4.rs", "f5.rs", "f6.rs"];
    let patches = [
        make_patch(names[0], 250 * 1024),
        make_patch(names[1], 250 * 1024),
        make_patch(names[2], 250 * 1024),
        make_patch(names[3], 250 * 1024),
        make_patch(names[4], 250 * 1024),
        make_patch(names[5], 128),
    ];
    let changes: Vec<FileChange> = names
        .iter()
        .map(|name| FileChange::Add {
            path: ws.join(name),
        })
        .collect();
    let summaries: Vec<FileDiffSummary> = names
        .iter()
        .map(|name| FileDiffSummary::kept(ws.join(name), 1, 0))
        .collect();
    let slots: Vec<FileDiffSlot<'_>> = (0..6)
        .map(|i| FileDiffSlot::Kept {
            change: &changes[i],
            summary: &summaries[i],
            patch: &patches[i],
        })
        .collect();

    let prepared = prepare_slots(&slots, &ws, DiffMode::Unified);
    let parsed_paths: Vec<&str> = prepared.state.files().iter().map(|f| f.path()).collect();
    assert_eq!(
        parsed_paths,
        vec![
            rel("f1.rs"),
            rel("f2.rs"),
            rel("f3.rs"),
            rel("f4.rs"),
            rel("f6.rs"),
        ],
        "first four ~250 KiB files and the small sixth file parse under the 1 MiB cap"
    );
    assert_eq!(prepared.too_large.len(), 1);
    assert_eq!(prepared.too_large[0].path, ws.join("f5.rs"));
}

// ---- Acceptance criterion 8: Each Provider's captured diff under the Server's header ----

#[test]
fn each_providers_captured_diff_under_the_servers_header_parses_with_runes_diff_parser() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();

    // 1. Codex captured fixtures (including absolute paths `--- a//work/...`, add, delete, rename, multi-hunk).
    assert_fixture_dir_parses(
        &repo_root.join("tests/fixtures/codex_file_changes"),
        "/work",
    );

    // 2. Claude captured fixtures under both POSIX and Windows workspace roots.
    let claude_dir = repo_root.join("tests/fixtures/claude_file_changes");
    assert_fixture_dir_parses(&claude_dir, "/work");
    assert_fixture_dir_parses(&claude_dir, "C:/work");

    // 3. Copilot captured diffs through a real in-process Shaman Server's header + Rune's diff parser:
    //    - `create file mode 100644`
    //    - `copilot:whole-file-v1` (create and delete)
    //    - a hunk that counts a line past its end (`@@ -1,7 +1,7 @@` on a 6-line file)
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(assert_copilot_captured_diffs_parse_through_server());
}

fn assert_fixture_dir_parses(dir: &Path, workspace_str: &str) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.ends_with(".expected.json"))
        })
        .collect();
    entries.sort();
    assert!(
        !entries.is_empty(),
        "expected fixtures in {}",
        dir.display()
    );

    let mut checked_patches = 0usize;
    for path in entries {
        let raw = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let obj = value.as_object().expect("top-level fixture object");
        for (name, outcome) in obj {
            let mut batches = Vec::new();
            if let Some(proposed) = outcome.get("proposed").and_then(|v| v.as_array()) {
                batches.extend(proposed.iter());
            }
            if let Some(reported) = outcome.get("reported").filter(|v| !v.is_null()) {
                batches.push(reported);
            }
            for batch in batches {
                let summaries = batch["summaries"].as_array().unwrap();
                let diffs = batch["diffs"].as_array().unwrap();
                for diff in diffs {
                    let expected_path = diff["path"]
                        .as_str()
                        .unwrap()
                        .replace("{workspace}", workspace_str);
                    let patch = diff["patch"]
                        .as_str()
                        .unwrap()
                        .replace("{workspace}", workspace_str);
                    let summary = summaries
                        .iter()
                        .find(|s| {
                            s["path"]
                                .as_str()
                                .unwrap()
                                .replace("{workspace}", workspace_str)
                                == expected_path
                        })
                        .expect("matching summary");
                    let expected_added = summary["added"].as_u64().unwrap() as usize;
                    let expected_removed = summary["removed"].as_u64().unwrap() as usize;

                    let parsed = rune_kit::diff::parse(&patch);
                    assert_eq!(
                        parsed.len(),
                        1,
                        "{} ({name}, ws={workspace_str}): expected 1 file for patch:\n{patch}",
                        path.display()
                    );
                    let file = &parsed[0];
                    assert!(
                        !file.hunks.is_empty(),
                        "{} ({name}): expected non-empty hunks",
                        path.display()
                    );
                    assert_eq!(
                        file.additions(),
                        expected_added,
                        "{} ({name}): additions mismatch",
                        path.display()
                    );
                    assert_eq!(
                        file.deletions(),
                        expected_removed,
                        "{} ({name}): deletions mismatch",
                        path.display()
                    );
                    let parsed_path = file
                        .old_path
                        .as_deref()
                        .or(file.new_path.as_deref())
                        .expect("file has a path");
                    assert_eq!(
                        parsed_path,
                        expected_path,
                        "{} ({name}): path mismatch",
                        path.display()
                    );
                    checked_patches += 1;
                }
            }
        }
    }
    assert!(
        checked_patches > 0,
        "expected at least one kept patch in {}",
        dir.display()
    );
}

async fn assert_copilot_captured_diffs_parse_through_server() {
    let server = TestServer::start("issue-865-copilot-diff").await;
    let workspace = tempfile::tempdir().expect("workspace");
    let session_id = server
        .begin(workspace.path(), "capture copilot diffs")
        .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let script = loop {
        if let Some(script) = server.script() {
            break script;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for scripted session"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    let created_path = workspace.path().join("created.txt");
    let whole_added_path = workspace.path().join("whole_added.txt");
    let whole_deleted_path = workspace.path().join("whole_deleted.txt");
    let long_hunk_path = workspace.path().join("short.txt");

    let reported = vec![
        // 1. Copilot `create` with `create file mode 100644` and `--- a/dev/null`.
        ReportedFileDiff {
            change: FileChange::Add {
                path: created_path.clone(),
            },
            body: ReportedDiffBody::Hunks(
                "create file mode 100644\n\
                 --- a/dev/null\n\
                 +++ b/created.txt\n\
                 @@ -1,0 +1,3 @@\n\
                 +alpha\n\
                 +beta\n\
                 +gamma\n"
                    .to_owned(),
            ),
        },
        // 2. Copilot `apply_patch` create with `copilot:whole-file-v1`.
        ReportedFileDiff {
            change: FileChange::Add {
                path: whole_added_path.clone(),
            },
            body: ReportedDiffBody::Hunks(
                "create file mode 100644\n\
                 --- a/dev/null\n\
                 +++ b/whole_added.txt\n\
                 copilot:whole-file-v1\n\
                 @@ -1,0 +1,2 @@\n\
                 +one\n\
                 +two\n"
                    .to_owned(),
            ),
        },
        // 3. Copilot `apply_patch` delete with `copilot:whole-file-v1`.
        ReportedFileDiff {
            change: FileChange::Delete {
                path: whole_deleted_path.clone(),
            },
            body: ReportedDiffBody::Hunks(
                "--- a/whole_deleted.txt\n\
                 +++ b/dev/null\n\
                 copilot:whole-file-v1\n\
                 @@ -1,2 +0,0 @@\n\
                 -old one\n\
                 -old two\n"
                    .to_owned(),
            ),
        },
        // 4. Copilot hunk counting a line past EOF (6-line file with `@@ -1,7 +1,7 @@`).
        ReportedFileDiff {
            change: FileChange::Update {
                path: long_hunk_path.clone(),
                moved_to: None,
            },
            body: ReportedDiffBody::Hunks(
                "--- a/short.txt\n\
                 +++ b/short.txt\n\
                 @@ -1,7 +1,7 @@\n \
                 line 1\n \
                 line 2\n\
                 -line 3\n\
                 +LINE 3\n \
                 line 4\n \
                 line 5\n \
                 line 6\n"
                    .to_owned(),
            ),
        },
    ];
    let changes: Vec<FileChange> = reported.iter().map(|r| r.change.clone()).collect();
    let native = ProviderActivityId::new("copilot-fc-1");

    say(
        &script,
        [
            ProviderEvent::FileChangeStarted {
                activity_id: native.clone(),
                changes,
            },
            ProviderEvent::FileChangeCompleted {
                activity_id: native,
                status: ProviderFileChangeStatus::Completed,
                diffs: Some(reported),
            },
            ProviderEvent::TurnCompleted,
        ],
    );

    let activity_id = loop {
        let snapshot = server
            .user
            .read_session(session_id)
            .await
            .expect("read session");
        if let Some(activity_id) = snapshot.activities.iter().find_map(|a| match a {
            Activity::FileChange {
                id,
                status: ActivityStatus::Completed,
                diff_summary: Some(_),
                ..
            } => Some(*id),
            _ => None,
        }) {
            break activity_id;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for File Change activity to settle"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let diffs = server
        .user
        .outlook(Outlook::Local)
        .file_change_diffs(session_id, activity_id)
        .await
        .expect("fetch file_change_diffs");
    assert_eq!(diffs.files.len(), 4, "all four Copilot diffs kept");

    // Parse each Server-headed patch with Rune's diff parser and check files, statuses, and hunks.
    let parsed_created = parse_patch(&diffs.files[0].patch, workspace.path());
    assert_eq!(parsed_created.len(), 1);
    assert_eq!(parsed_created[0].status, FileStatus::Added);
    assert_eq!(parsed_created[0].path(), "created.txt");
    assert_eq!(parsed_created[0].additions(), 3);
    assert_eq!(parsed_created[0].deletions(), 0);
    assert_eq!(parsed_created[0].hunks.len(), 1);

    let parsed_whole_add = parse_patch(&diffs.files[1].patch, workspace.path());
    assert_eq!(parsed_whole_add.len(), 1);
    assert_eq!(parsed_whole_add[0].status, FileStatus::Added);
    assert_eq!(parsed_whole_add[0].path(), "whole_added.txt");
    assert_eq!(parsed_whole_add[0].additions(), 2);
    assert_eq!(parsed_whole_add[0].deletions(), 0);

    let parsed_whole_del = parse_patch(&diffs.files[2].patch, workspace.path());
    assert_eq!(parsed_whole_del.len(), 1);
    assert_eq!(parsed_whole_del[0].status, FileStatus::Deleted);
    assert_eq!(parsed_whole_del[0].path(), "whole_deleted.txt");
    assert_eq!(parsed_whole_del[0].additions(), 0);
    assert_eq!(parsed_whole_del[0].deletions(), 2);

    let parsed_long = parse_patch(&diffs.files[3].patch, workspace.path());
    assert_eq!(parsed_long.len(), 1);
    assert_eq!(parsed_long[0].status, FileStatus::Modified);
    assert_eq!(parsed_long[0].path(), "short.txt");
    assert_eq!(parsed_long[0].additions(), 1);
    assert_eq!(parsed_long[0].deletions(), 1);
    assert_eq!(parsed_long[0].hunks.len(), 1);
    // Rune trimmed the over-counted hunk to the 6 lines actually present.
    assert_eq!(parsed_long[0].hunks[0].old_count, 6);
    assert_eq!(parsed_long[0].hunks[0].new_count, 6);

    let TestServer { server, user, .. } = server;
    drop(user);
    server.shutdown().await.expect("shutdown server");
}

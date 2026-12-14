//! Headless tests for the Aside's Changes Section, file-history Diff Sheet,
//! `"Show in transcript"` reveal, secondary-press menu, Subagent-scoped
//! changes, and two Sections sharing a short Aside (issue #866).

use std::path::Path;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::events::{SessionEvent, SubagentTreeEvent};
use shaman_client_model::file_diffs::{FileChangeDiffRequest, TOO_LARGE_TO_SHOW};
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Activity, ActivityStatus, DiffNotKept, FileChange, FileChangeDiffSummary, FileChangeDiffs,
    FileDiff, FileDiffSummary, GroupPosture, MessageRole, MessageStatus, Outlook, SessionReference,
    SessionRevision, SessionSnapshot, SessionStatus, SessionTimestamp, SubagentTreeRevision,
    SubagentTreeSnapshot, TurnStatus,
};

use super::*;
use crate::diff_sheet::{
    self, DIFF_SHEET_DIFF_KEY, DIFF_SHEET_KEY, DIFF_SHEET_LIST_KEY,
    DIFF_SHEET_SHOW_IN_TRANSCRIPT_KEY, side_item_key, side_item_mark_key,
};
use crate::fixtures::{self, MINUTE};
use crate::testing::{
    NOW, Opened, Opening, asked, element, find, hand, land, opened, press, rect, running,
    settings_as, text_of, within,
};
use crate::theme::{self, Form, Theme};
use crate::transcript;
use crate::window::Window;

const BARE: Mods = Mods {
    shift: false,
    cmd: false,
    alt: false,
    ctrl: false,
    logo: false,
};

fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(0.25);
    }
}

/// Steps frames until animations and scroll glides finish, without calling
/// `Runtime::settle_all` (which intentionally re-pins `stick_bottom` viewports
/// to their end).
fn run_frames(rt: &mut Runtime<Window>) {
    for _ in 0..240 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn secondary_press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing to secondary-press keyed {key:?}"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
}

fn popup_titles(rt: &Runtime<Window>) -> Vec<String> {
    rt.popup_menu()
        .map(|menu| {
            menu.entries()
                .iter()
                .filter_map(|entry| match entry {
                    rune::PopupEntry::Item(item) => Some(item.title().to_owned()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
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

fn hand_diffs(rt: &mut Runtime<Window>, request: &FileChangeDiffRequest, files: Vec<FileDiff>) {
    hand(
        rt,
        RuntimeEvent::FileChangeDiffsRead {
            session: request.session.clone(),
            activity_id: request.activity_id,
            revision: request.revision,
            result: Ok(FileChangeDiffs {
                revision: request.revision,
                files,
            }),
        },
    );
    settle(rt);
}

fn open_with_snapshot(
    os: Form,
    snapshot: SessionSnapshot,
    groups: GroupPosture,
) -> (
    Runtime<Window>,
    Replies<crate::run::Desktop>,
    crate::os::Recorded,
    SessionReference,
) {
    let Opened {
        mut rt, recorded, ..
    } = Opening::new().os(os).open();
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        settings_as(|settings| {
            settings.transcript.groups = groups;
        }),
    );
    let _ = asked(&mut replies);

    let reference = SessionReference::new(Outlook::Local, snapshot.session.id);
    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    rt.frame(0.0);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut rt);
    let _ = asked(&mut replies);
    (rt, replies, recorded, reference)
}

fn fc(
    turn_id: shaman_protocol::TurnId,
    status: ActivityStatus,
    changes: Vec<FileChange>,
    diff_summary: Option<FileChangeDiffSummary>,
) -> Activity {
    Activity::FileChange {
        id: shaman_protocol::ActivityId::new(),
        turn_id,
        status,
        changes,
        diff_summary,
    }
}

fn kept_file(path: &Path, added: u32, removed: u32) -> FileDiffSummary {
    FileDiffSummary::kept(path.to_path_buf(), added, removed)
}

fn patch_for(path: &Path, old: &str, new: &str) -> FileDiff {
    let header = path.to_string_lossy().replace('\\', "/");
    FileDiff {
        path: path.to_path_buf(),
        patch: format!("--- a/{header}\n+++ b/{header}\n@@ -1 +1 @@\n-{old}\n+{new}\n"),
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key) {
    rt.key(KeyEvent { key, mods: BARE });
    rt.frame(0.0);
}

// ---- Acceptance criteria 1, 2, 4, 5, 12 ----

#[test]
fn header_is_blank_while_awaiting_transcript_and_entries_reorder_while_a_turn_works() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    land(&mut rt, settings_as(|_| ()));
    let _ = asked(&mut replies);

    // 1. Opening a Session before the Transcript is in hand: header has no count, body is blank.
    let session = fixtures::session();
    let reference = SessionReference::new(Outlook::Local, session.id);
    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    settle(&mut rt);
    assert_eq!(text_of(&rt, "aside-changes-header"), "Changes");
    assert!(
        find(&rt, "aside-changes-count").is_none(),
        "before the Transcript is in hand the header has no count"
    );
    assert_eq!(
        element(&rt, "aside-changes-head").label.as_deref(),
        Some("Changes")
    );
    assert!(
        find(&rt, "aside-changes-none").is_none() && find(&rt, "aside-changes-list").is_none(),
        "before the Transcript is in hand the body is blank"
    );

    // 2. Empty hydrated Session says "None yet" and header reads "Changes 0".
    let mut snapshot = fixtures::snapshot(&session, "Working turn");
    snapshot.session.status = SessionStatus::Active;
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(&mut rt);
    assert_eq!(text_of(&rt, "aside-changes-count"), "0");
    assert_eq!(text_of(&rt, "aside-changes-none"), NONE_YET);

    // 3. Turn in progress: declined/failed/stopped/pending-approval add nothing; made changes list
    //    most recently changed first, with root files keeping an empty second line of equal height.
    let ws = fixtures::workspace();
    let a_path = ws.join("src/alpha.rs");
    let b_path = ws.join("Cargo.toml");
    let plain_path = ws.join("src/plain.rs");
    let active_path = ws.join("src/pending_approval.rs");
    let failed_path = ws.join("src/declined.rs");
    let stopped_path = ws.join("src/stopped.rs");

    let turn = fixtures::turn(TurnStatus::Active);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    snapshot.revision = SessionRevision(2);

    fixtures::act(
        &mut snapshot,
        fc(
            turn_id,
            ActivityStatus::Active,
            vec![FileChange::Update {
                path: active_path.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&active_path, 4, 1)],
            }),
        ),
    );
    fixtures::act(
        &mut snapshot,
        fc(
            turn_id,
            ActivityStatus::Failed,
            vec![FileChange::Update {
                path: failed_path.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&failed_path, 3, 2)],
            }),
        ),
    );
    fixtures::act(
        &mut snapshot,
        fc(
            turn_id,
            ActivityStatus::Interrupted,
            vec![FileChange::Update {
                path: stopped_path.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&stopped_path, 2, 1)],
            }),
        ),
    );
    fixtures::act(
        &mut snapshot,
        fc(
            turn_id,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: a_path.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&a_path, 1, 1)],
            }),
        ),
    );
    fixtures::act(
        &mut snapshot,
        fc(
            turn_id,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: b_path.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&b_path, 2, 0)],
            }),
        ),
    );
    fixtures::act(
        &mut snapshot,
        fc(
            turn_id,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: plain_path.clone(),
                moved_to: None,
            }],
            None,
        ),
    );

    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(snapshot.clone()))),
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, "aside-changes-count"), "3");
    assert_eq!(
        element(&rt, "aside-changes-head").label.as_deref(),
        Some("Changes 3")
    );
    for excluded in [&active_path, &failed_path, &stopped_path] {
        assert!(
            find(&rt, &change_entry_key(excluded)).is_none(),
            "non-made File Change {excluded:?} adds nothing"
        );
    }

    // Order: plain.rs (most recent) -> Cargo.toml -> alpha.rs.
    let plain_key = change_entry_key(&plain_path);
    let b_key = change_entry_key(&b_path);
    let a_key = change_entry_key(&a_path);
    assert!(rect(&rt, &plain_key).y < rect(&rt, &b_key).y);
    assert!(rect(&rt, &b_key).y < rect(&rt, &a_key).y);

    // Two lines: name beside counts, then directory dimmed; root file keeps equal height.
    assert_eq!(text_of(&rt, &format!("{a_key}-name")), "alpha.rs");
    assert_eq!(text_of(&rt, &format!("{a_key}-dir")), "src");
    assert_eq!(text_of(&rt, &format!("{b_key}-name")), "Cargo.toml");
    assert!(
        (rect(&rt, &a_key).h - rect(&rt, &b_key).h).abs() < 1.0,
        "root file entry keeps the same two-line height as a nested file entry: {} vs {}",
        rect(&rt, &a_key).h,
        rect(&rt, &b_key).h
    );

    // No-count / no-diff entry shows its path alone and takes no press.
    assert!(find(&rt, &format!("{plain_key}-counts")).is_none());
    assert_eq!(element(&rt, &plain_key).role, "listitem");
    press(&mut rt, &plain_key);
    assert!(
        find(&rt, DIFF_SHEET_KEY).is_none(),
        "an entry with no kept diff takes no press"
    );

    // 4. While the Turn is still working, a second File Change on alpha.rs starts Active:
    //    alpha.rs stays below Cargo.toml and counts remain +1 -1.
    snapshot.revision = SessionRevision(3);
    let second_a = fixtures::act(
        &mut snapshot,
        fc(
            turn_id,
            ActivityStatus::Active,
            vec![FileChange::Update {
                path: a_path.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&a_path, 1, 1)],
            }),
        ),
    );
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(snapshot.clone()))),
    );
    settle(&mut rt);
    assert!(
        rect(&rt, &b_key).y < rect(&rt, &a_key).y,
        "alpha.rs does not move to the top while its File Change is still Active"
    );
    let counts_before = text_of(&rt, &format!("{a_key}-counts"));
    assert!(
        counts_before.contains("+1") && counts_before.contains("-1"),
        "{counts_before:?}"
    );

    // 5. Once that File Change completes, alpha.rs moves to the very top and sums +2 -2.
    snapshot.revision = SessionRevision(4);
    for activity in &mut snapshot.activities {
        if activity.id() == second_a
            && let Activity::FileChange { status, .. } = activity
        {
            *status = ActivityStatus::Completed;
        }
    }
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(snapshot))),
    );
    settle(&mut rt);
    assert!(
        rect(&rt, &a_key).y < rect(&rt, &plain_key).y,
        "alpha.rs moved to the top as its File Change completed"
    );
    let counts_after = text_of(&rt, &format!("{a_key}-counts"));
    assert!(
        counts_after.contains("+2") && counts_after.contains("-2"),
        "counts are summed (+2 -2), not net: {counts_after:?}"
    );
}

// ---- Acceptance criteria 3, 11, 12 ----

#[test]
fn added_deleted_and_renamed_marks_use_theme_success_and_danger_with_words_in_accessible_names() {
    let ws = fixtures::workspace();
    let created_path = ws.join("src/created.rs");
    let created_then_deleted = ws.join("src/ephemeral.rs");
    let deleted_path = ws.join("src/gone.rs");
    let old_path = ws.join("src/old.rs");
    let renamed_path = ws.join("src/nested/renamed.rs");

    for form in [Form::Light, Form::Dark] {
        let session = fixtures::session();
        let mut snapshot = fixtures::snapshot(&session, "Marks");
        let turn = fixtures::turn(TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);

        // Created then edited -> stays marked added.
        fixtures::act(
            &mut snapshot,
            fc(
                turn_id,
                ActivityStatus::Completed,
                vec![FileChange::Add {
                    path: created_path.clone(),
                }],
                Some(FileChangeDiffSummary {
                    revision: 1,
                    files: vec![kept_file(&created_path, 8, 0)],
                }),
            ),
        );
        fixtures::act(
            &mut snapshot,
            fc(
                turn_id,
                ActivityStatus::Completed,
                vec![FileChange::Update {
                    path: created_path.clone(),
                    moved_to: None,
                }],
                Some(FileChangeDiffSummary {
                    revision: 1,
                    files: vec![kept_file(&created_path, 2, 1)],
                }),
            ),
        );
        // Created then deleted -> stays listed and marked deleted.
        fixtures::act(
            &mut snapshot,
            fc(
                turn_id,
                ActivityStatus::Completed,
                vec![FileChange::Add {
                    path: created_then_deleted.clone(),
                }],
                Some(FileChangeDiffSummary {
                    revision: 1,
                    files: vec![kept_file(&created_then_deleted, 5, 0)],
                }),
            ),
        );
        fixtures::act(
            &mut snapshot,
            fc(
                turn_id,
                ActivityStatus::Completed,
                vec![FileChange::Delete {
                    path: created_then_deleted.clone(),
                }],
                Some(FileChangeDiffSummary {
                    revision: 1,
                    files: vec![kept_file(&created_then_deleted, 0, 5)],
                }),
            ),
        );
        // Deleted directly -> stays listed and marked deleted.
        fixtures::act(
            &mut snapshot,
            fc(
                turn_id,
                ActivityStatus::Completed,
                vec![FileChange::Delete {
                    path: deleted_path.clone(),
                }],
                Some(FileChangeDiffSummary {
                    revision: 1,
                    files: vec![kept_file(&deleted_path, 0, 12)],
                }),
            ),
        );
        // Edited then renamed -> one entry under new path keeping earlier counts.
        fixtures::act(
            &mut snapshot,
            fc(
                turn_id,
                ActivityStatus::Completed,
                vec![FileChange::Update {
                    path: old_path.clone(),
                    moved_to: None,
                }],
                Some(FileChangeDiffSummary {
                    revision: 1,
                    files: vec![kept_file(&old_path, 4, 2)],
                }),
            ),
        );
        fixtures::act(
            &mut snapshot,
            fc(
                turn_id,
                ActivityStatus::Completed,
                vec![FileChange::Update {
                    path: old_path.clone(),
                    moved_to: Some(renamed_path.clone()),
                }],
                Some(FileChangeDiffSummary {
                    revision: 1,
                    files: vec![kept_file(&old_path, 1, 0)],
                }),
            ),
        );

        let (rt, _, _, _) = open_with_snapshot(form, snapshot, GroupPosture::Collapsed);
        let kit = theme::styles(Theme::NEUTRAL, form).kit;

        assert_eq!(text_of(&rt, "aside-changes-count"), "4");
        assert!(
            find(&rt, &change_entry_key(&old_path)).is_none(),
            "renamed file keeps one entry under its new path"
        );

        // Added mark in theme's success with "added" in accessible name.
        let created_el = element(&rt, &change_entry_key(&created_path));
        assert!(
            created_el
                .label
                .as_deref()
                .is_some_and(|l| l.contains("added")),
            "added entry accessible name contains 'added': {:?}",
            created_el.label
        );
        assert_eq!(
            element(&rt, &change_mark_key(&created_path)).text_color,
            Some(kit.c.success.fg),
            "added mark uses theme's success colour in {form:?}"
        );

        // Deleted marks (both created-then-deleted and plain deleted) in theme's danger with "deleted" in accessible name.
        for path in [&created_then_deleted, &deleted_path] {
            let el = element(&rt, &change_entry_key(path));
            assert!(
                el.label.as_deref().is_some_and(|l| l.contains("deleted")),
                "deleted entry accessible name contains 'deleted': {:?}",
                el.label
            );
            assert_eq!(
                element(&rt, &change_mark_key(path)).text_color,
                Some(kit.c.danger.fg),
                "deleted mark uses theme's danger colour in {form:?}"
            );
        }

        // Renamed entry holds new path, dimmed directory, no mark, and summed counts (+5 -2).
        let renamed_key = change_entry_key(&renamed_path);
        assert_eq!(text_of(&rt, &format!("{renamed_key}-name")), "renamed.rs");
        assert!(find(&rt, &change_mark_key(&renamed_path)).is_none());
        let renamed_counts = text_of(&rt, &format!("{renamed_key}-counts"));
        assert!(
            renamed_counts.contains("+5") && renamed_counts.contains("-2"),
            "renamed file kept its earlier counts: {renamed_counts:?}"
        );
    }
}

// ---- Acceptance criteria 6, 11, 12 ----

#[test]
fn opening_an_entry_opens_diff_sheet_on_latest_diff_beside_the_files_history() {
    let ws = fixtures::workspace();
    let target = ws.join("src/widget.rs");
    let sibling = ws.join("src/sibling.rs");
    let large = ws.join("src/huge.rs");

    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "History");

    let mut t1 = fixtures::turn(TurnStatus::Completed);
    t1.started_at = Some(SessionTimestamp(NOW - 11 * MINUTE));
    t1.settled_at = Some(SessionTimestamp(NOW - 10 * MINUTE));
    let t1_id = t1.id;

    let mut t2 = fixtures::turn(TurnStatus::Completed);
    t2.started_at = Some(SessionTimestamp(NOW - 4 * MINUTE));
    t2.settled_at = Some(SessionTimestamp(NOW - 3 * MINUTE));
    let t2_id = t2.id;

    let mut t3 = fixtures::turn(TurnStatus::Completed);
    t3.started_at = Some(SessionTimestamp(NOW - 2 * MINUTE));
    t3.settled_at = Some(SessionTimestamp(NOW - MINUTE));
    let t3_id = t3.id;

    snapshot.turns.extend([t1, t2, t3]);

    // 1. Created 10m ago
    let created_id = fixtures::act(
        &mut snapshot,
        fc(
            t1_id,
            ActivityStatus::Completed,
            vec![FileChange::Add {
                path: target.clone(),
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&target, 12, 0)],
            }),
        ),
    );
    // 2. Edited 3m ago in a multi-file File Change alongside sibling.rs
    let edited_id = fixtures::act(
        &mut snapshot,
        fc(
            t2_id,
            ActivityStatus::Completed,
            vec![
                FileChange::Update {
                    path: target.clone(),
                    moved_to: None,
                },
                FileChange::Update {
                    path: sibling.clone(),
                    moved_to: None,
                },
            ],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&target, 4, 2), kept_file(&sibling, 99, 1)],
            }),
        ),
    );
    // 3. Deleted 1m ago
    let deleted_id = fixtures::act(
        &mut snapshot,
        fc(
            t3_id,
            ActivityStatus::Completed,
            vec![FileChange::Delete {
                path: target.clone(),
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&target, 0, 14)],
            }),
        ),
    );
    // 4. TooLarge entry
    fixtures::act(
        &mut snapshot,
        fc(
            t3_id,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: large.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::not_kept_because(
                    large.clone(),
                    500,
                    20,
                    DiffNotKept::TooLarge,
                )],
            }),
        ),
    );

    let (mut rt, mut replies, _, _) = open_with_snapshot(Form::Light, snapshot, GroupPosture::Off);
    let kit = theme::styles(Theme::NEUTRAL, Form::Light).kit;

    // Opening target opens Diff Sheet on its latest File Change (deleted_id).
    press(&mut rt, &change_entry_key(&target));
    let reqs = diff_requests(&mut replies);
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].activity_id, deleted_id);
    hand_diffs(
        &mut rt,
        &reqs[0],
        vec![patch_for(&target, "pub fn w() {}", "")],
    );

    assert!(find(&rt, DIFF_SHEET_KEY).is_some());
    assert!(find(&rt, DIFF_SHEET_DIFF_KEY).is_some());
    assert_eq!(
        element(&rt, DIFF_SHEET_LIST_KEY).label.as_deref(),
        Some("File history")
    );
    assert_eq!(rt.state.model.diff_sheet().unwrap().selected, deleted_id);

    // Side list is newest first: Deleted (1m) -> Edited (3m) -> Created (10m).
    let del_key = side_item_key(deleted_id);
    let edit_key = side_item_key(edited_id);
    let add_key = side_item_key(created_id);
    assert!(rect(&rt, &del_key).y < rect(&rt, &edit_key).y);
    assert!(rect(&rt, &edit_key).y < rect(&rt, &add_key).y);

    let del_text = text_of(&rt, &del_key);
    assert!(
        del_text.contains("Deleted") && del_text.contains("-14") && del_text.contains("1m"),
        "{del_text:?}"
    );
    assert_eq!(
        element(&rt, &side_item_mark_key(deleted_id)).text_color,
        Some(kit.c.danger.fg)
    );
    assert!(
        element(&rt, &del_key)
            .label
            .as_deref()
            .is_some_and(|l| l.to_ascii_lowercase().contains("deleted"))
    );

    let edit_text = text_of(&rt, &edit_key);
    assert!(
        edit_text.contains("Edited")
            && edit_text.contains("+4")
            && edit_text.contains("-2")
            && !edit_text.contains("+99")
            && edit_text.contains("3m"),
        "history item shows only this file's counts, not sibling's: {edit_text:?}"
    );

    let add_text = text_of(&rt, &add_key);
    assert!(
        add_text.contains("Created") && add_text.contains("+12") && add_text.contains("10m"),
        "{add_text:?}"
    );
    assert_eq!(
        element(&rt, &side_item_mark_key(created_id)).text_color,
        Some(kit.c.success.fg)
    );
    assert!(
        element(&rt, &add_key)
            .label
            .as_deref()
            .is_some_and(|l| l.contains("added"))
    );

    // Stepping to the multi-file edit fetches and shows ONLY target's diff, not sibling's.
    press(&mut rt, &edit_key);
    let edit_reqs = diff_requests(&mut replies);
    assert_eq!(edit_reqs.len(), 1);
    assert_eq!(edit_reqs[0].activity_id, edited_id);
    hand_diffs(
        &mut rt,
        &edit_reqs[0],
        vec![
            patch_for(&target, "v1", "v2"),
            patch_for(&sibling, "sib1", "sib2"),
        ],
    );
    assert_eq!(
        rt.state.sheet_diff_state().files().len(),
        1,
        "file-history sheet shows only this file's diff from a multi-file File Change"
    );

    // Close and open the TooLarge entry -> opens directly on "Too large to show".
    send_key(&mut rt, Key::Escape);
    settle(&mut rt);
    press(&mut rt, &change_entry_key(&large));
    settle(&mut rt);
    assert!(diff_requests(&mut replies).is_empty());
    assert!(find(&rt, DIFF_SHEET_KEY).is_some());
    assert!(text_of(&rt, "diff-sheet-too-large-0").contains(TOO_LARGE_TO_SHOW));
}

// ---- Acceptance criteria 7, 8, 12 ----

#[test]
fn show_in_transcript_and_secondary_press_menu_open_folds_scroll_to_row_and_copy_path() {
    let ws = fixtures::workspace();
    let target = ws.join("src/deep.rs");

    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Reveal test");

    // Turn 1 (settled): Command + FileChange together so they form a collapsed Work Group
    // inside a shut Turn Fold!
    let t1 = fixtures::turn(TurnStatus::Completed);
    let t1_id = t1.id;
    snapshot.turns.push(t1);
    fixtures::say(
        &mut snapshot,
        t1_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Edit deep.rs",
    );
    fixtures::act(
        &mut snapshot,
        fixtures::command(t1_id, "cargo check", ActivityStatus::Completed),
    );
    let edit_id = fixtures::act(
        &mut snapshot,
        fc(
            t1_id,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: target.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&target, 3, 1)],
            }),
        ),
    );
    fixtures::say(
        &mut snapshot,
        t1_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Done editing deep.rs.",
    );

    // Many later Turns push Turn 1 well off-screen above the scroll viewport.
    for i in 0..18 {
        let later = fixtures::turn(TurnStatus::Completed);
        let lid = later.id;
        snapshot.turns.push(later);
        fixtures::say(
            &mut snapshot,
            lid,
            MessageRole::User,
            MessageStatus::Completed,
            &format!("Follow-up question {i}"),
        );
        fixtures::say(
            &mut snapshot,
            lid,
            MessageRole::Agent,
            MessageStatus::Completed,
            &format!(
                "Detailed answer number {i} with enough lines to ensure the transcript scrolls.\n\nLine two of {i}.\n\nLine three of {i}."
            ),
        );
    }

    let (mut rt, mut replies, recorded, reference) =
        open_with_snapshot(Form::Light, snapshot, GroupPosture::Collapsed);

    let activity_key = UnitKey::Activity(edit_id).to_string();
    let viewport = transcript::viewport_key(&reference);
    assert!(
        find(&rt, &activity_key).is_none(),
        "initially hidden behind shut Turn Fold and collapsed Work Group"
    );

    // 1. Open Diff Sheet from Changes Section, then press "Show in transcript".
    press(&mut rt, &change_entry_key(&target));
    let reqs = diff_requests(&mut replies);
    assert_eq!(reqs.len(), 1);
    hand_diffs(&mut rt, &reqs[0], vec![patch_for(&target, "a", "b")]);
    assert!(find(&rt, DIFF_SHEET_KEY).is_some());
    assert_eq!(
        text_of(&rt, DIFF_SHEET_SHOW_IN_TRANSCRIPT_KEY),
        diff_sheet::SHOW_IN_TRANSCRIPT
    );

    press(&mut rt, DIFF_SHEET_SHOW_IN_TRANSCRIPT_KEY);
    run_frames(&mut rt);

    assert!(
        find(&rt, DIFF_SHEET_KEY).is_none(),
        "Show in transcript closes the Diff Sheet"
    );
    let revealed = element(&rt, &activity_key);
    let vp_rect = rect(&rt, &viewport);
    assert!(
        revealed.rect[1] + revealed.rect[3] >= vp_rect.y && revealed.rect[1] <= vp_rect.bottom(),
        "Transcript opened Turn Fold & Group and scrolled the row into view: row={:?}, viewport={vp_rect:?}",
        revealed.rect
    );

    // 2. Secondary press on the entry offers "Copy path" and "Show in transcript".
    secondary_press(&mut rt, &change_entry_key(&target));
    assert_eq!(
        popup_titles(&rt),
        [COPY_PATH.1, SHOW_IN_TRANSCRIPT.1],
        "secondary press offers Copy path and Show in transcript"
    );
    rt.resolve_popup(Some(COPY_PATH.0)).unwrap();
    rt.frame(0.0);
    assert_eq!(
        recorded.copied.borrow().as_slice(),
        [target.to_string_lossy().as_ref()]
    );

    // 3. Re-fold Turn 1 and jump to bottom; secondary press -> "Show in transcript" reveals it again.
    rt.update({
        let viewport = viewport.clone();
        move |window, tx| {
            window.toggle_turn(t1_id);
            tx.scroll_to_bottom_instant(viewport);
        }
    });
    settle(&mut rt);
    assert!(find(&rt, &activity_key).is_none());

    secondary_press(&mut rt, &change_entry_key(&target));
    rt.resolve_popup(Some(SHOW_IN_TRANSCRIPT.0)).unwrap();
    run_frames(&mut rt);
    let revealed_again = element(&rt, &activity_key);
    assert!(
        revealed_again.rect[1] + revealed_again.rect[3] >= vp_rect.y
            && revealed_again.rect[1] <= vp_rect.bottom(),
        "secondary press Show in transcript opens folds and scrolls to the row"
    );
}

#[test]
fn aside_context_menu_key_and_shift_f10_open_changes_entry_menu() {
    let ws = fixtures::workspace();
    let openable = ws.join("src").join("openable.rs");
    let plain = ws.join("src").join("plain.rs");

    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Keyboard menu test");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::act(
        &mut snapshot,
        fc(
            turn_id,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: openable.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&openable, 3, 1)],
            }),
        ),
    );
    fixtures::act(
        &mut snapshot,
        fc(
            turn_id,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: plain.clone(),
                moved_to: None,
            }],
            None,
        ),
    );

    let (mut rt, _, recorded, _) =
        open_with_snapshot(Form::Light, snapshot, GroupPosture::Expanded);

    // Focus the Aside; the most recently changed entry (`plain.rs`, non-openable) is highlighted.
    rt.update(|window, tx| window.focus_aside(tx));
    rt.frame(0.0);
    assert!(
        element(&rt, &change_entry_key(&plain)).item_selected,
        "non-openable Changes entry reports focus_selected while highlighted"
    );

    // Menu key opens the highlighted non-openable entry's menu via active_descendant.
    send_key(&mut rt, Key::ContextMenu);
    assert_eq!(
        popup_titles(&rt),
        [COPY_PATH.1, SHOW_IN_TRANSCRIPT.1],
        "Menu key opens Changes entry menu"
    );
    rt.resolve_popup(Some(COPY_PATH.0)).unwrap();
    rt.frame(0.0);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some(plain.to_string_lossy().as_ref())
    );

    // Step down to the openable entry and open its menu via Shift+F10.
    send_key(&mut rt, Key::Down);
    assert!(
        element(&rt, &change_entry_key(&openable)).item_selected,
        "Down moves highlight to next Changes entry"
    );
    rt.key(KeyEvent {
        key: Key::Function(10),
        mods: Mods {
            shift: true,
            ..BARE
        },
    });
    rt.frame(0.0);
    assert_eq!(
        popup_titles(&rt),
        [COPY_PATH.1, SHOW_IN_TRANSCRIPT.1],
        "Shift+F10 opens Changes entry menu"
    );
    rt.resolve_popup(Some(COPY_PATH.0)).unwrap();
    rt.frame(0.0);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some(openable.to_string_lossy().as_ref())
    );
}

// ---- Acceptance criterion 9 ----

#[test]
fn subagents_changes_are_listed_where_that_subagents_session_is_open() {
    let ws = fixtures::workspace();
    let parent_file = ws.join("src/parent.rs");
    let child_file = ws.join("src/child.rs");

    let parent = fixtures::session();
    let child = fixtures::subagent_session(parent.id, "claude", Some("claude-sonnet-4-6"));
    let parent_ref = SessionReference::new(Outlook::Local, parent.id);
    let child_ref = SessionReference::new(Outlook::Local, child.id);

    let mut parent_snap = fixtures::snapshot(&parent, "Parent session");
    let pt = fixtures::turn(TurnStatus::Completed);
    let pt_id = pt.id;
    parent_snap.turns.push(pt);
    fixtures::act(
        &mut parent_snap,
        fc(
            pt_id,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: parent_file.clone(),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&parent_file, 3, 1)],
            }),
        ),
    );

    let mut child_snap = fixtures::snapshot(&child, "Scout work");
    let ct = fixtures::turn(TurnStatus::Completed);
    let ct_id = ct.id;
    child_snap.turns.push(ct);
    fixtures::act(
        &mut child_snap,
        fc(
            ct_id,
            ActivityStatus::Completed,
            vec![FileChange::Add {
                path: child_file.clone(),
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![kept_file(&child_file, 15, 0)],
            }),
        ),
    );

    let tree = SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &parent,
            "Parent session",
            Some("claude"),
            Some(ActivityStatus::Completed),
        ),
        subagents: vec![fixtures::tree_entry(
            child.id,
            parent.id,
            0,
            "Scout",
            "Scout work",
            ActivityStatus::Completed,
            Some("claude-sonnet-4-6"),
        )],
    };

    let (mut rt, _, _, _) = open_with_snapshot(Form::Light, parent_snap, GroupPosture::Collapsed);
    hand(
        &mut rt,
        RuntimeEvent::SubagentTree {
            through: parent_ref,
            event: SubagentTreeEvent::Snapshot(tree),
        },
    );
    settle(&mut rt);

    // Parent open -> Changes lists only parent.rs.
    assert_eq!(text_of(&rt, "aside-changes-count"), "1");
    assert!(find(&rt, &change_entry_key(&parent_file)).is_some());
    assert!(find(&rt, &change_entry_key(&child_file)).is_none());

    // Open the Subagent from the Aside -> Changes lists only child.rs while Subagents Section stands.
    press(&mut rt, &entry_key(&child_ref));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: child_ref,
            snapshot: Box::new(child_snap),
        },
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, "aside-subagents-count"), "1");
    assert_eq!(text_of(&rt, "aside-changes-count"), "1");
    assert!(find(&rt, &change_entry_key(&child_file)).is_some());
    assert!(find(&rt, &change_entry_key(&parent_file)).is_none());
}

// ---- Acceptance criteria 10, 12 ----

#[test]
fn aside_section_caps_shares_height_by_need() {
    // Both fit -> neither capped.
    assert_eq!(aside_section_caps(400.0, 120.0, 180.0), (None, None));
    // Subagents < half, Changes overflows -> Subagents keeps natural, Changes takes rest.
    assert_eq!(aside_section_caps(400.0, 100.0, 500.0), (None, Some(300.0)));
    // Changes < half, Subagents overflows -> Changes keeps natural, Subagents takes rest.
    assert_eq!(aside_section_caps(400.0, 500.0, 90.0), (Some(310.0), None));
    // Both > half -> each gets half.
    assert_eq!(
        aside_section_caps(400.0, 350.0, 450.0),
        (Some(200.0), Some(200.0))
    );
}

#[test]
fn two_sections_share_a_short_aside_by_need_and_neither_collapses() {
    let ws = fixtures::workspace();
    let build_case = |subagent_count: usize, file_count: usize| -> Runtime<Window> {
        let parent = fixtures::session();
        let parent_ref = SessionReference::new(Outlook::Local, parent.id);
        let mut snapshot = fixtures::snapshot(&parent, "Short aside");
        let turn = fixtures::turn(TurnStatus::Completed);
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        for i in 0..file_count {
            let path = ws.join(format!("src/file_{i}.rs"));
            fixtures::act(
                &mut snapshot,
                fc(
                    turn_id,
                    ActivityStatus::Completed,
                    vec![FileChange::Update {
                        path: path.clone(),
                        moved_to: None,
                    }],
                    Some(FileChangeDiffSummary {
                        revision: 1,
                        files: vec![kept_file(&path, 2, 1)],
                    }),
                ),
            );
        }
        let subagents = (0..subagent_count)
            .map(|i| {
                let child =
                    fixtures::subagent_session(parent.id, "claude", Some("claude-sonnet-4-6"));
                fixtures::tree_entry(
                    child.id,
                    parent.id,
                    i as u32,
                    &format!("Agent {i}"),
                    &format!("Work item {i}"),
                    ActivityStatus::Completed,
                    Some("claude-sonnet-4-6"),
                )
            })
            .collect();
        let tree = SubagentTreeSnapshot {
            revision: SubagentTreeRevision::INITIAL,
            top_level: fixtures::tree_top_level(
                &parent,
                "Short aside",
                Some("claude"),
                Some(ActivityStatus::Completed),
            ),
            subagents,
        };

        let (mut rt, _, _, _) = open_with_snapshot(Form::Light, snapshot, GroupPosture::Collapsed);
        hand(
            &mut rt,
            RuntimeEvent::SubagentTree {
                through: parent_ref,
                event: SubagentTreeEvent::Snapshot(tree),
            },
        );
        // Short window height (360 pt) forces the two Sections to share ~300 pt of Aside height.
        rt.set_viewport((1280.0, 360.0), 2.0);
        settle(&mut rt);
        rt
    };

    // 1. Subagents small (< half), Changes large (overflows):
    //    Subagents keeps what it needs, Changes gets the rest (> half) and scrolls.
    let rt_changes_tall = build_case(0, 14);
    let aside_r = rect(&rt_changes_tall, "aside");
    let avail = aside_r.h - 2.0 * ASIDE_PAD - 2.0 * ASIDE_GAP - ASIDE_RULE_H;
    let half = avail * 0.5;
    let sub_r = rect(&rt_changes_tall, "aside-subagents");
    let chg_r = rect(&rt_changes_tall, "aside-changes");
    assert!(
        sub_r.h > 0.0 && sub_r.h < half,
        "subagents={sub_r:?} half={half}"
    );
    assert!(
        chg_r.h > half && (sub_r.h + chg_r.h - avail).abs() < 2.0,
        "changes gets the rest of the Aside: sub={sub_r:?} chg={chg_r:?} avail={avail}"
    );
    assert!(
        within(&rt_changes_tall, "aside-changes").len() > 2,
        "Changes Section did not collapse"
    );

    // 2. Changes small (< half), Subagents large (overflows):
    //    Changes keeps what it needs, Subagents gets the rest (> half) and scrolls.
    let rt_subagents_tall = build_case(10, 1);
    let sub_r = rect(&rt_subagents_tall, "aside-subagents");
    let chg_r = rect(&rt_subagents_tall, "aside-changes");
    assert!(
        chg_r.h > 0.0 && chg_r.h < half,
        "changes={chg_r:?} half={half}"
    );
    assert!(
        sub_r.h > half && (sub_r.h + chg_r.h - avail).abs() < 2.0,
        "subagents gets the rest of the Aside: sub={sub_r:?} chg={chg_r:?} avail={avail}"
    );

    // 3. Both need more than half: each gets half and scrolls independently.
    let rt_both_tall = build_case(10, 14);
    let sub_r = rect(&rt_both_tall, "aside-subagents");
    let chg_r = rect(&rt_both_tall, "aside-changes");
    assert!(
        (sub_r.h - half).abs() < 2.0 && (chg_r.h - half).abs() < 2.0,
        "both > half share 50/50: sub={sub_r:?} chg={chg_r:?} half={half}"
    );
    assert!(
        find(&rt_both_tall, "aside-subagents-head").is_some()
            && find(&rt_both_tall, "aside-changes-head").is_some(),
        "neither Section collapses"
    );
}

/// A Session on a paired Remote is drawn in the Aside by its Provider as the Remote's own catalog names it: an ACP
/// Provider the Remote lists by the plug and its own name, as one on this machine is.
#[test]
fn a_paired_remotes_acp_provider_is_drawn_by_the_plug_in_the_aside() {
    let studio = Outlook::Remote("studio".to_owned());
    let mut session = fixtures::session();
    session.agent_selection = Some(shaman_protocol::AgentSelection {
        provider: shaman_protocol::ProviderId::new("gemini"),
        model: shaman_protocol::ModelId::new("gemini-pro"),
        options: Vec::new(),
    });
    let snapshot = fixtures::snapshot(&session, "Remote work");
    let Opened { mut rt, .. } = Opening::new().open();
    let mut replies = running(&mut rt);
    let reference = SessionReference::new(studio.clone(), session.id);
    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    rt.frame(0.0);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio,
            event: shaman_client_model::events::ManagedEvent::ModelCatalog(
                shaman_protocol::ModelCatalog {
                    providers: vec![shaman_protocol::ProviderModelCatalog {
                        provider: shaman_protocol::ProviderId::new("gemini"),
                        display_name: "Gemini".to_owned(),
                        models: Vec::new(),
                        status: shaman_protocol::ProviderCatalogStatus::Fresh,
                        approval_posture: None,
                        kind: Some(shaman_protocol::ProviderKind::Acp),
                        capabilities: Some(shaman_protocol::ProviderCapabilities::default()),
                    }],
                },
            ),
        },
    );
    hand(
        &mut rt,
        RuntimeEvent::SubagentTree {
            through: reference.clone(),
            event: SubagentTreeEvent::Snapshot(SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: fixtures::tree_top_level(
                    &session,
                    "Remote work",
                    Some("gemini"),
                    Some(ActivityStatus::Completed),
                ),
                subagents: vec![fixtures::tree_entry(
                    shaman_protocol::SessionId::new(),
                    session.id,
                    0,
                    "Scout",
                    "Scout work",
                    ActivityStatus::Completed,
                    None,
                )],
            }),
        },
    );
    settle(&mut rt);
    let _ = asked(&mut replies);

    let drawn = within(&rt, &entry_key(&reference));
    let plug = shaman_icons::ACP_PROVIDER.to_string();
    assert!(
        drawn
            .iter()
            .any(|element| element.text.as_deref() == Some(plug.as_str())),
        "the plug names the Remote's ACP Provider: {:?}",
        drawn
            .iter()
            .filter_map(|e| e.text.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        drawn.iter().any(|element| element
            .text
            .as_deref()
            .is_some_and(|text| text.starts_with("Gemini"))),
        "the Remote's catalog names it"
    );
}

#[test]
fn switching_sessions_keeps_aside_changes_mounted_and_restores_visited_sessions() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    land(&mut rt, settings_as(|_| ()));
    let _ = asked(&mut replies);

    // 1. Hydrate Session A with one changed file.
    let session_a = fixtures::session();
    let ref_a = SessionReference::new(Outlook::Local, session_a.id);
    let mut snap_a = fixtures::snapshot(&session_a, "Session A");
    let turn_a = fixtures::turn(shaman_protocol::TurnStatus::Completed);
    let turn_a_id = turn_a.id;
    snap_a.turns.push(turn_a);
    let _ = fixtures::act(&mut snap_a, fixtures::edit(turn_a_id, "src/lib.rs"));

    rt.update({
        let ref_a = ref_a.clone();
        move |w, _| w.open_session(ref_a)
    });
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: ref_a.clone(),
            snapshot: Box::new(snap_a),
        },
    );
    settle(&mut rt);

    let lib_path = fixtures::workspace().join("src/lib.rs");
    let app_path = fixtures::workspace().join("src/app.rs");

    assert_eq!(text_of(&rt, "aside-changes-count"), "1");
    assert!(find(&rt, &change_entry_key(&lib_path)).is_some());

    // 2. Switch to an unvisited Session B — before SessionAttached arrives, Changes stays mounted.
    let session_b = fixtures::session();
    let ref_b = SessionReference::new(Outlook::Local, session_b.id);
    rt.update({
        let ref_b = ref_b.clone();
        move |w, _| w.open_session(ref_b)
    });
    rt.frame(0.0);

    assert_eq!(
        text_of(&rt, "aside-changes-count"),
        "1",
        "changes count must not disappear while switching to an unvisited session"
    );
    assert!(
        find(&rt, &change_entry_key(&lib_path)).is_some(),
        "changes list stays mounted while loading an unvisited session"
    );

    // 3. Hydrate Session B with two changed files.
    let mut snap_b = fixtures::snapshot(&session_b, "Session B");
    let turn_b = fixtures::turn(shaman_protocol::TurnStatus::Completed);
    let turn_b_id = turn_b.id;
    snap_b.turns.push(turn_b);
    let _ = fixtures::act(&mut snap_b, fixtures::edit(turn_b_id, "src/main.rs"));
    let _ = fixtures::act(&mut snap_b, fixtures::edit(turn_b_id, "src/app.rs"));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: ref_b,
            snapshot: Box::new(snap_b),
        },
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, "aside-changes-count"), "2");
    assert!(find(&rt, &change_entry_key(&app_path)).is_some());

    // 4. Switch back to visited Session A — its cached Changes list appears on frame 0.
    rt.update({
        let ref_a = ref_a.clone();
        move |w, _| w.open_session(ref_a)
    });
    rt.frame(0.0);

    assert_eq!(
        text_of(&rt, "aside-changes-count"),
        "1",
        "returning to a visited session restores its cached changes count on frame 0"
    );
    assert!(find(&rt, &change_entry_key(&lib_path)).is_some());

    // 5. Leaving to Landing clears held changes state.
    rt.update(|w, _| w.leave_session());
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "aside-changes-count"), "0");
    assert_eq!(text_of(&rt, "aside-changes-none"), NONE_YET);
}

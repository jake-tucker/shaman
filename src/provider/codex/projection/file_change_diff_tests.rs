//! Codex's reports of a File Change, as its app-server writes them, through
//! the adapter to the patches the Server keeps (ADR-0085).
//!
//! The reports are in the shape of Codex's `FileUpdateChange` at the pinned
//! reference: an update's `diff` is the hunks `similar` writes with one line
//! of context and no header, `Moved to:` and its path after them where the
//! file moved, and a created or deleted file's `diff` is its whole text
//! (`convert_patch_changes` in `app-server-protocol/src/protocol/item_builders.rs`).

use serde_json::{Value, json};

use crate::file_diffs::{ReportedDiffBody, ReportedFileDiff, keep};
use crate::protocol::{
    AgentSelection, FileChange, FileDiffSummary, FilePatch, ModelId, ProviderId,
};
use crate::provider::{ProviderEvent, ProviderFileChangeStatus};

use super::super::transport::decode_notification;
use super::{NativeCorrelation, project_native_notification};

const THREAD: &str = "019a-thread";
const TURN: &str = "019a-turn";
const ITEM: &str = "call_patch";

fn turn() -> NativeCorrelation {
    let mut correlation = NativeCorrelation::new(
        THREAD.to_owned(),
        ModelId::new("gpt-fixture"),
        Default::default(),
        Default::default(),
    );
    correlation.begin_turn_start().expect("claim the Turn slot");
    correlation
        .finish_turn_start(
            Ok(TURN.to_owned()),
            AgentSelection {
                provider: ProviderId::new("codex"),
                model: ModelId::new("gpt-fixture"),
                options: Vec::new(),
            },
        )
        .expect("install the native Turn");
    correlation
}

/// What the adapter makes of one notification Codex wrote as `method` with
/// `params`.
fn reported(
    correlation: &mut NativeCorrelation,
    method: &str,
    params: Value,
) -> Vec<ProviderEvent> {
    let Some(notification) = decode_notification(method, Some(&params)).expect("decode") else {
        return Vec::new();
    };
    project_native_notification(correlation, notification)
        .expect("project the notification")
        .into_iter()
        .map(|attributed| attributed.event)
        .collect()
}

fn file_change_item(status: &str, changes: Value) -> Value {
    json!({
        "threadId": THREAD,
        "turnId": TURN,
        "item": { "type": "fileChange", "id": ITEM, "changes": changes, "status": status },
    })
}

/// The changes of one `apply_patch` call as Codex reports them before it
/// writes them: an update that moves the file, a created file and a
/// deleted one, sorted by path as Codex sorts them.
fn proposed_changes() -> Value {
    json!([
        {
            "path": "/work/README.md",
            "kind": { "type": "add" },
            "diff": "# Notes\nnew line\n",
        },
        {
            "path": "/work/obsolete.txt",
            "kind": { "type": "delete" },
            "diff": "stale\n",
        },
        {
            "path": "/work/src/lib.rs",
            "kind": { "type": "update", "move_path": "/work/src/core.rs" },
            "diff": "@@ -1,3 +1,3 @@\n fn a() {}\n-fn b() {}\n+fn b() -> u8 { 1 }\n fn c() {}\n@@ -9 +9,2 @@\n-}\n+    tail();\n+}\n\n\nMoved to: /work/src/core.rs",
        },
    ])
}

fn expected_patches() -> Vec<FilePatch> {
    vec![
        FilePatch {
            path: "/work/README.md".into(),
            patch: "--- /dev/null\n+++ b//work/README.md\n@@ -0,0 +1,2 @@\n+# Notes\n+new line\n"
                .to_owned(),
        },
        FilePatch {
            path: "/work/obsolete.txt".into(),
            patch: "--- a//work/obsolete.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-stale\n".to_owned(),
        },
        FilePatch {
            path: "/work/src/lib.rs".into(),
            patch: "--- a//work/src/lib.rs\n+++ b//work/src/core.rs\n@@ -1,3 +1,3 @@\n fn a() {}\n-fn b() {}\n+fn b() -> u8 { 1 }\n fn c() {}\n@@ -9 +9,2 @@\n-}\n+    tail();\n+}\n"
                .to_owned(),
        },
    ]
}

fn proposed(events: &[ProviderEvent]) -> Option<&[ReportedFileDiff]> {
    events.iter().find_map(|event| match event {
        ProviderEvent::FileChangeProposed { diffs, .. } => Some(diffs.as_slice()),
        _ => None,
    })
}

#[test]
fn a_started_file_change_proposes_its_diffs_and_the_completed_one_reports_them_made() {
    let mut correlation = turn();

    let started = reported(
        &mut correlation,
        "item/started",
        file_change_item("inProgress", proposed_changes()),
    );
    assert!(matches!(
        started.first(),
        Some(ProviderEvent::FileChangeStarted { changes, .. }) if changes.len() == 3
    ));
    let diffs = proposed(&started).expect("the started item proposes its diffs");
    assert_eq!(
        diffs[2],
        ReportedFileDiff {
            change: FileChange::Update {
                path: "/work/src/lib.rs".into(),
                moved_to: Some("/work/src/core.rs".into()),
            },
            body: ReportedDiffBody::Hunks(
                proposed_changes()[2]["diff"].as_str().unwrap().to_owned()
            ),
        }
    );
    let kept = keep(diffs);
    assert_eq!(kept.patches, expected_patches());
    assert_eq!(
        kept.files,
        [
            FileDiffSummary {
                path: "/work/README.md".into(),
                kept: true,
                added: 2,
                removed: 0,
            },
            FileDiffSummary {
                path: "/work/obsolete.txt".into(),
                kept: true,
                added: 0,
                removed: 1,
            },
            FileDiffSummary {
                path: "/work/src/lib.rs".into(),
                kept: true,
                added: 3,
                removed: 2,
            },
        ]
    );

    // What Codex streams while the model is still writing the patch carries
    // its paths, and no diff.
    let streamed = reported(
        &mut correlation,
        "item/fileChange/patchUpdated",
        json!({
            "threadId": THREAD, "turnId": TURN, "itemId": ITEM,
            "changes": proposed_changes(),
        }),
    );
    assert!(proposed(&streamed).is_none(), "{streamed:?}");

    // Codex's diff of the whole Turn is dropped.
    assert!(
        decode_notification(
            "turn/diff/updated",
            Some(&json!({ "threadId": THREAD, "turnId": TURN, "diff": "diff --git a/x b/x\n" })),
        )
        .expect("decode")
        .is_none()
    );

    let mut made = proposed_changes();
    made[0]["diff"] = json!("# Notes\nnew line\nmore\n");
    let completed = reported(
        &mut correlation,
        "item/completed",
        file_change_item("completed", made),
    );
    let Some(ProviderEvent::FileChangeCompleted {
        status: ProviderFileChangeStatus::Completed,
        diffs: Some(diffs),
        ..
    }) = completed.last()
    else {
        panic!("the completed item reports its diffs made: {completed:?}");
    };
    let kept = keep(diffs);
    assert_eq!(
        kept.patches[0].patch,
        "--- /dev/null\n+++ b//work/README.md\n@@ -0,0 +1,3 @@\n+# Notes\n+new line\n+more\n"
    );
    assert_eq!(kept.patches[1..], expected_patches()[1..]);
}

#[test]
fn a_declined_file_change_settles_as_not_made() {
    let mut correlation = turn();
    reported(
        &mut correlation,
        "item/started",
        file_change_item("inProgress", proposed_changes()),
    );

    let declined = reported(
        &mut correlation,
        "item/completed",
        file_change_item("declined", proposed_changes()),
    );

    assert!(
        matches!(
            declined.last(),
            Some(ProviderEvent::FileChangeCompleted {
                status: ProviderFileChangeStatus::Failed,
                ..
            })
        ),
        "{declined:?}"
    );
}

#[test]
fn a_commands_edits_get_no_diff() {
    let mut correlation = turn();
    let command = |status: &str| {
        json!({
            "threadId": THREAD, "turnId": TURN,
            "item": {
                "type": "commandExecution", "id": "call_sed",
                "command": "sed -i 's/a/b/' src/lib.rs", "cwd": "/work",
                "status": status, "aggregatedOutput": "", "exitCode": 0,
            },
        })
    };

    let events = [
        reported(&mut correlation, "item/started", command("inProgress")),
        reported(&mut correlation, "item/completed", command("completed")),
    ]
    .concat();

    assert!(!events.is_empty());
    assert!(
        events.iter().all(|event| !matches!(
            event,
            ProviderEvent::FileChangeStarted { .. }
                | ProviderEvent::FileChangeProposed { .. }
                | ProviderEvent::FileChangeCompleted { .. }
        )),
        "{events:?}"
    );
}

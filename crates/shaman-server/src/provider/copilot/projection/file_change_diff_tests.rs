//! Copilot's reports of File Changes, as its CLI writes them, through the adapter to the diffs the
//! Server keeps (ADR-0085).
//!
//! The reports are the fixtures in `tests/fixtures/copilot_file_changes`, scrubbed captures from
//! Copilot CLI 1.0.114 beside the diffs each is expected to give. Each runs through
//! [`CopilotCorrelation`] and [`project_session_event`], as a Copilot Session's timeline projects
//! them, with `{workspace}` rooted in a temporary directory holding `work/` as the Session's
//! execution directory.

use std::{collections::HashMap, path::Path};

use copilot_sdk::SessionEvent;
use serde_json::{Value, json};

use super::super::pricing::CopilotPricing;
use super::{CopilotCorrelation, project_session_event};
use crate::file_diffs::fixtures::{Outcomes, assert_expected, fixtures, root, unroot};
use crate::protocol::{AgentSelection, ModelId, ProviderId};
use crate::provider::{
    ProviderActivityId, ProviderEvent, ProviderEventAttribution, ProviderSubagentId,
};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/copilot_file_changes"
);

/// Fields holding JSON-encoded strings inside telemetry, where a Windows workspace path needs
/// JSON escaping when rooted.
const JSON_TEXT_FIELDS: [&str; 3] = ["filePaths", "addedPaths", "deletedPaths"];

fn correlation_in(execution_directory: &Path) -> CopilotCorrelation {
    let mut correlation = CopilotCorrelation::working_in(
        execution_directory.to_owned(),
        CopilotPricing::default(),
        AgentSelection {
            provider: ProviderId::new("copilot"),
            model: ModelId::new("gpt-5.6-luna"),
            options: Vec::new(),
        },
    );
    correlation.begin_turn().expect("open the Turn");
    correlation
}

/// Runs every `SessionEvent` line in `path` through [`CopilotCorrelation`] in `workspace/work`,
/// returning each File Change's outcome keyed by its `toolCallId`, unrooted back to `{workspace}`.
fn run_in(path: &Path, workspace: &Path) -> Value {
    let work = workspace.join("work");
    std::fs::create_dir_all(&work).expect("create work directory");
    let workspace_str = workspace
        .to_str()
        .expect("a temporary directory is Unicode");
    let lines: Vec<Value> = std::fs::read_to_string(path)
        .expect("read the fixture")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            root(
                serde_json::from_str(line).expect("each line is JSON"),
                workspace_str,
                &JSON_TEXT_FIELDS,
            )
        })
        .collect();

    let mut correlation = correlation_in(&work);
    let mut rows = HashMap::<ProviderActivityId, String>::new();
    let mut outcomes = Outcomes::default();

    for value in lines {
        if value["type"] == "tool.execution_start"
            && let Some(tool_call_id) = value["data"]["toolCallId"].as_str()
        {
            rows.insert(
                ProviderActivityId::new(format!("tool:{tool_call_id}")),
                tool_call_id.to_owned(),
            );
        }
        let session_event: SessionEvent =
            serde_json::from_value(value).expect("each fixture line is a SessionEvent");
        for attributed in
            project_session_event(&mut correlation, session_event).expect("projection succeeds")
        {
            let activity_id = match &attributed.event {
                ProviderEvent::FileChangeStarted { activity_id, .. }
                | ProviderEvent::FileChangeProposed { activity_id, .. }
                | ProviderEvent::FileChangeCompleted { activity_id, .. } => activity_id,
                _ => continue,
            };
            if let Some(tool_call_id) = rows.get(activity_id) {
                outcomes.record(tool_call_id, &attributed.event);
            }
        }
    }

    unroot(outcomes.into_json(), workspace_str)
}

fn run(path: &Path) -> Value {
    let workspace = tempfile::tempdir().expect("make a workspace");
    run_in(path, workspace.path())
}

#[test]
fn copilots_reports_of_file_changes_reach_the_diffs_expected() {
    for fixture in fixtures(FIXTURES, 5) {
        assert_expected(&fixture, &run(&fixture));
    }
}

/// Even when the temporary file named in Copilot's `[Truncated — …]` closing line exists on disk
/// with valid unified diff text, the adapter never opens or reads it.
#[test]
fn a_cut_completion_never_reads_the_temporary_file_its_truncation_line_names() {
    let workspace = tempfile::tempdir().expect("make a workspace");
    let temp_saved = workspace.path().join("temp-tool-output.txt");
    let over_path = workspace.path().join("work").join("over.txt");
    std::fs::write(
        &temp_saved,
        format!(
            "\ndiff --git a{0} b/dev/null\n--- a{0}\n+++ b/dev/null\n@@ -1,2 +0,0 @@\n-from\n-disk\n",
            over_path.display()
        ),
    )
    .expect("seed temp output file");

    let fixture = Path::new(FIXTURES).join("cut_completions_unasked.jsonl");
    assert_expected(&fixture, &run_in(&fixture, workspace.path()));
}

/// A native Subagent's write carries `agentId` on its `tool.execution_start`,
/// `permission.requested`, and `tool.execution_complete`, so its proposed and completed diffs
/// land in the Subagent's own conversation attribution.
#[test]
fn a_native_subagents_write_proposes_and_completes_diffs_in_its_own_conversation() {
    let workspace = tempfile::tempdir().expect("make a workspace");
    let work = workspace.path().join("work");
    std::fs::create_dir_all(&work).expect("create work directory");
    let note = work.join("sub.txt");
    let note_str = note.to_str().expect("Unicode path");

    let mut correlation = correlation_in(&work);
    let diff = format!(
        "\ndiff --git a{note_str} b{note_str}\ncreate file mode 100644\n--- a/dev/null\n+++ b{note_str}\n@@ -1,0 +1,2 @@\n+sub line 1\n+sub line 2\n"
    );

    let events = [
        json!({
            "id": "e1",
            "timestamp": "2026-11-27T11:19:28Z",
            "type": "subagent.started",
            "agentId": "sub-1",
            "data": {
                "toolCallId": "spawn-1",
                "agentName": "worker",
                "agentDisplayName": "Worker",
                "agentDescription": "Edit file"
            }
        }),
        json!({
            "id": "e2",
            "timestamp": "2026-11-27T11:19:29Z",
            "type": "tool.execution_start",
            "agentId": "sub-1",
            "data": {
                "toolCallId": "sub-write-1",
                "toolName": "create",
                "arguments": { "path": note_str, "file_text": "sub line 1\nsub line 2\n" }
            }
        }),
        json!({
            "id": "e3",
            "timestamp": "2026-11-27T11:19:30Z",
            "type": "permission.requested",
            "agentId": "sub-1",
            "data": {
                "requestId": "req-sub-1",
                "permissionRequest": {
                    "kind": "write",
                    "toolCallId": "sub-write-1",
                    "intention": "Create file",
                    "fileName": note_str,
                    "diff": diff,
                }
            }
        }),
        json!({
            "id": "e4",
            "timestamp": "2026-11-27T11:19:31Z",
            "type": "tool.execution_complete",
            "agentId": "sub-1",
            "data": {
                "toolCallId": "sub-write-1",
                "success": true,
                "result": {
                    "content": "Created file",
                    "detailedContent": diff,
                }
            }
        }),
    ];

    let expected_attr = ProviderEventAttribution::Subagent(ProviderSubagentId::new("sub-1"));
    let mut saw_started = false;
    let mut saw_proposed = false;
    let mut saw_completed = false;

    for value in events {
        let ev: SessionEvent = serde_json::from_value(value).expect("SessionEvent");
        for attributed in project_session_event(&mut correlation, ev).expect("project") {
            match attributed.event {
                ProviderEvent::FileChangeStarted { .. } => {
                    assert_eq!(attributed.attribution, expected_attr);
                    saw_started = true;
                }
                ProviderEvent::FileChangeProposed { diffs, .. } => {
                    assert_eq!(attributed.attribution, expected_attr);
                    assert_eq!(diffs.len(), 1);
                    saw_proposed = true;
                }
                ProviderEvent::FileChangeCompleted { diffs, .. } => {
                    assert_eq!(attributed.attribution, expected_attr);
                    assert_eq!(diffs.as_ref().map(Vec::len), Some(1));
                    saw_completed = true;
                }
                _ => {}
            }
        }
    }

    assert!(saw_started && saw_proposed && saw_completed);
}

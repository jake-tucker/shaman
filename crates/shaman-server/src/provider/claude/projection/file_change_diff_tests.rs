//! Claude's reports of File Changes, as its CLI writes them, through the adapter to the diffs the
//! Server keeps (ADR-0085).
//!
//! The reports are the fixtures in `tests/fixtures/claude_file_changes`, one Turn of a live CLI's
//! stream-json a file, beside the files of its workspace as they stood before the Turn and the
//! diffs it is expected to give, as that directory's README says. Each runs through the stream
//! a Claude Session's events come from, as the Server reads it: an Approval's request reads the
//! untouched file for the diff it proposes, and Shaman's answers to the Approvals, which the
//! fixture keeps beside the CLI's output, decline what they declined.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, mpsc as blocking},
    time::Duration,
};

use futures_util::StreamExt as _;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::super::{
    approval::ClaudeApprovals, context::ContextQueries, edits::SourceReader,
    questionnaire::ClaudeQuestionnaires, transport::ConversationItem,
};
use super::{ClaudeCacheLifetimes, ClaudeProjection, ClaudeResumeState, TurnInFlight};
use crate::file_diffs::fixtures::{Outcomes, assert_expected, expected, fixtures, root, unroot};
use crate::provider::{ProviderActivityId, ProviderEvent};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/claude_file_changes"
);

/// The field of a stream event holding a piece of a tool's input as JSON text, in which a path
/// is written as a JSON string within the string.
const JSON_TEXT_FIELDS: [&str; 1] = ["partial_json"];

/// The files of a workspace, by name, to what each holds.
type Files = BTreeMap<String, String>;

/// The fixture `path` in a workspace of its own holding `files`, or else the files its
/// `.files.json` names: each line the CLI wrote, and each `{"stdin": …}` line Shaman wrote to it,
/// with the workspace's path written where the fixture writes the workspace.
fn read_fixture(path: &Path, workspace: &Path, files: Option<Files>) -> Vec<Value> {
    let files = files.unwrap_or_else(|| {
        let files = path.with_extension("files.json");
        if !files.exists() {
            return Files::new();
        }
        serde_json::from_str(&std::fs::read_to_string(&files).expect("read the fixture's files"))
            .expect("the fixture's files are JSON")
    });
    for (name, text) in files {
        std::fs::write(workspace.join(name), text).expect("write a fixture's file");
    }
    let workspace = workspace
        .to_str()
        .expect("a temporary directory is Unicode");
    std::fs::read_to_string(path)
        .expect("read the fixture")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            root(
                serde_json::from_str(line).expect("each line is JSON"),
                workspace,
                &JSON_TEXT_FIELDS,
            )
        })
        .collect()
}

/// How a test runs a fixture otherwise than as it was captured.
#[derive(Default)]
struct Variant {
    /// The files its workspace holds in place of the fixture's own.
    files: Option<Files>,
    /// How the files an Approval's diff is built against are read, and how long the projection
    /// waits on a read, in place of how every Session reads them.
    reading: Option<(SourceReader, Duration)>,
    /// What is changed of each line the CLI wrote before it is read.
    alter: Option<fn(&mut Value)>,
}

/// Every line of the fixture `path` through the Claude adapter, as a Session reads its CLI, in a
/// workspace holding the fixture's own files, but where `variant` says otherwise: what each File
/// Change, by the tool use it records, came to.
async fn run(path: &Path, variant: Variant) -> Value {
    let Variant {
        files,
        reading,
        alter,
    } = variant;
    let workspace = tempfile::tempdir().expect("make a workspace");
    let mut lines = read_fixture(path, workspace.path(), files);
    if let Some(alter) = alter {
        lines
            .iter_mut()
            .filter(|line| line.get("stdin").is_none())
            .for_each(alter);
    }
    let mut projection = ClaudeProjection::new(
        TurnInFlight::new(),
        ClaudeResumeState::default(),
        workspace.path().to_owned(),
        ClaudeCacheLifetimes::default(),
    );
    if let Some((read, timeout)) = reading {
        projection = projection.reading_sources_with(read, timeout);
    }
    let (conversation, messages) = mpsc::unbounded_channel();
    let (context, reports) = ContextQueries::new(Duration::from_secs(1));
    let mut events = super::provider_events(
        messages,
        projection,
        Arc::new(ClaudeQuestionnaires::default()),
        Arc::new(ClaudeApprovals::default()),
        context,
        reports,
    );
    // The edits' rows, by the identity each opens under, to the tool use it records.
    let mut rows = HashMap::new();
    // Each Approval's request, by its identity, to the tool use it gates and its input.
    let mut requests = BTreeMap::new();
    for line in lines {
        if let Some(sent) = line.get("stdin") {
            // Shaman's answer declining an Approval is what tells the projection the use will
            // never run, as the Session tells it on sending one.
            let response = &sent["response"];
            if sent["type"] == "control_response"
                && response["response"]["behavior"] == "deny"
                && let Some((tool_use_id, input)) = requests.remove(
                    response["request_id"]
                        .as_str()
                        .expect("an answer names its request"),
                )
            {
                conversation
                    .send(Ok(ConversationItem::ToolUseDeclined {
                        tool_use_id,
                        input,
                        message: response["response"]["message"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    }))
                    .expect("the stream reads on");
            }
            continue;
        }
        let block = &line["event"]["content_block"];
        if block["type"] == "tool_use"
            && let (Some(id), Some("Edit" | "MultiEdit" | "Write")) =
                (block["id"].as_str(), block["name"].as_str())
        {
            rows.insert(
                ProviderActivityId::new(format!("file_change:{id}")),
                id.to_owned(),
            );
        }
        if line["type"] == "control_request" && line["request"]["subtype"] == "can_use_tool" {
            requests.insert(
                line["request_id"]
                    .as_str()
                    .expect("a request has an identity")
                    .to_owned(),
                (
                    line["request"]["tool_use_id"]
                        .as_str()
                        .expect("a request names its use")
                        .to_owned(),
                    line["request"]["input"].clone(),
                ),
            );
        }
        conversation
            .send(Ok(ConversationItem::Message(line)))
            .expect("the stream reads on");
    }
    drop(conversation);
    let mut outcomes = Outcomes::default();
    while let Some(event) = events.next().await {
        let event = event.expect("the stream projects without failing").event;
        let activity_id = match &event {
            ProviderEvent::FileChangeStarted { activity_id, .. }
            | ProviderEvent::FileChangeProposed { activity_id, .. }
            | ProviderEvent::FileChangeCompleted { activity_id, .. }
            | ProviderEvent::ApprovalRequested {
                tool_activity_id: Some(activity_id),
                ..
            } => activity_id,
            _ => continue,
        };
        if let Some(tool_use) = rows.get(activity_id) {
            outcomes.record(tool_use, &event);
        }
    }
    unroot(
        outcomes.into_json(),
        workspace
            .path()
            .to_str()
            .expect("a temporary directory is Unicode"),
    )
}

#[tokio::test]
async fn claudes_reports_of_file_changes_reach_the_diffs_expected() {
    for fixture in fixtures(FIXTURES, 13) {
        assert_expected(&fixture, &run(&fixture, Variant::default()).await);
    }
}

/// The one File Change of the fixture `name`, as it is expected to come to.
fn the_file_change(name: &str) -> (String, Value) {
    let expected = expected(&Path::new(FIXTURES).join(name));
    let (tool_use, outcome) = expected
        .as_object()
        .and_then(|uses| uses.iter().next())
        .expect("the fixture holds one File Change");
    (tool_use.clone(), outcome.clone())
}

/// The Edit of `edit_approved` read against a file that does not hold the string it replaces, as
/// one changed since the agent read it would not: the Approval is offered with no diff, the change
/// still goes ahead as Claude makes it, and what it reports as it completes is the diff kept.
#[tokio::test]
async fn a_string_not_found_proposes_nothing_and_the_change_completes_with_its_diff() {
    let fixture = Path::new(FIXTURES).join("edit_approved.jsonl");
    let (tool_use, made) = the_file_change("edit_approved.jsonl");

    let outcome = run(
        &fixture,
        Variant {
            files: Some(Files::from([(
                "notes.txt".to_owned(),
                "no such line here\n".to_owned(),
            )])),
            ..Variant::default()
        },
    )
    .await;

    assert_eq!(
        outcome[&tool_use],
        json!({
            "events": ["started", "approval", "settled"],
            "proposed": [],
            "settled": "completed",
            "reported": made["reported"],
        })
    );
}

/// The Edit of `edit_approved`, its file read by a reader that does not finish until the run is
/// over: the Approval is offered once the projection gives up on the read, a few milliseconds on,
/// with no diff, and the change completes with the diff it reports.
#[tokio::test]
async fn a_read_that_does_not_finish_in_time_offers_the_approval_without_a_diff() {
    let fixture = Path::new(FIXTURES).join("edit_approved.jsonl");
    let (tool_use, made) = the_file_change("edit_approved.jsonl");
    let (release, held) = blocking::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let stalled: SourceReader = Arc::new(move |_| {
        held.lock().expect("the reader's lock").recv().ok();
        None
    });

    let outcome = run(
        &fixture,
        Variant {
            reading: Some((stalled, Duration::from_millis(20))),
            ..Variant::default()
        },
    )
    .await;
    release.send(()).ok();

    assert_eq!(
        outcome[&tool_use],
        json!({
            "events": ["started", "approval", "settled"],
            "proposed": [],
            "settled": "completed",
            "reported": made["reported"],
        })
    );
}

/// The Edit of `edit_approved`, its result saying it was held for the machine's owner to review,
/// as the CLI says of a write it stages, in a plain tool result that is no error: the file is
/// unchanged, so the change settles failed, as not made, and keeps the diff it proposed.
#[tokio::test]
async fn a_change_held_for_review_settles_failed_keeping_what_it_proposed() {
    let fixture = Path::new(FIXTURES).join("edit_approved.jsonl");
    let (tool_use, made) = the_file_change("edit_approved.jsonl");

    let outcome = run(
        &fixture,
        Variant {
            alter: Some(|line| {
                if line["tool_use_result"].is_object() {
                    line["tool_use_result"]["staged"] = json!(true);
                }
            }),
            ..Variant::default()
        },
    )
    .await;

    assert_eq!(
        outcome[&tool_use],
        json!({
            "events": ["started", "proposed", "approval", "settled"],
            "proposed": made["proposed"],
            "settled": "failed",
            "reported": null,
        })
    );
}

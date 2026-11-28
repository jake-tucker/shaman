//! Codex's reports of File Changes, as its app-server writes them, through
//! the adapter to the diffs the Server keeps (ADR-0085).
//!
//! The reports are the fixtures in `tests/fixtures/codex_file_changes`, one
//! Turn's stdout a file beside the diffs it is expected to give. None is a
//! capture of a live Codex: each was written from Codex's source at the
//! pinned reference, as that directory's README says, and a capture can be
//! dropped in beside them without changing this test.

use std::{collections::BTreeMap, path::Path};

use serde_json::{Value, json};

use crate::file_diffs::{KeptDiffs, ReportedFileDiff, keep};
use crate::protocol::{AgentSelection, ModelId, ProviderId};
use crate::provider::{ProviderActivityId, ProviderEvent, ProviderFileChangeStatus};

use super::super::transport::decode_notification;
use super::{NativeCorrelation, project_native_notification};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/codex_file_changes"
);

/// A correlation holding the native Turn `turn` of the thread `thread` at
/// work, as it stands once `turn/start` is answered.
fn turn(thread: &str, turn: &str) -> NativeCorrelation {
    let mut correlation = NativeCorrelation::new(
        thread.to_owned(),
        ModelId::new("gpt-fixture"),
        Default::default(),
        Default::default(),
    );
    correlation.begin_turn_start().expect("claim the Turn slot");
    correlation
        .finish_turn_start(
            Ok(turn.to_owned()),
            AgentSelection {
                provider: ProviderId::new("codex"),
                model: ModelId::new("gpt-fixture"),
                options: Vec::new(),
            },
        )
        .expect("install the native Turn");
    correlation
}

/// What one File Change's reports came to, as its expected file spells it:
/// each proposal in turn, so one made of what Codex streams as the model
/// writes the patch would show.
#[derive(Default)]
struct Reported {
    proposed: Vec<Value>,
    settled: Option<&'static str>,
    reported: Option<Value>,
}

fn kept(diffs: &[ReportedFileDiff]) -> Value {
    let KeptDiffs { summaries, diffs } = keep(diffs);
    json!({ "summaries": summaries, "diffs": diffs })
}

/// Every notification of the Turn `path` holds, through the adapter: what
/// each File Change, by its item's id, proposed, how it settled and what it
/// reported then.
fn run(path: &Path) -> Value {
    let notifications = std::fs::read_to_string(path)
        .expect("read the fixture")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).expect("each line is JSON"))
        // A response or a request carries an id; a notification does not.
        .filter(|message| message.get("id").is_none())
        .filter_map(|message| {
            Some((
                message["method"].as_str()?.to_owned(),
                message["params"].clone(),
            ))
        })
        .collect::<Vec<_>>();
    let (thread, turn_id) = notifications
        .iter()
        .find_map(|(_, params)| Some((params["threadId"].as_str()?, params["turnId"].as_str()?)))
        .expect("the Turn names its thread and Turn");
    let mut correlation = turn(thread, turn_id);
    let mut by_item = Vec::<(ProviderActivityId, String, Reported)>::new();
    for (method, params) in &notifications {
        let item = params["item"]["id"]
            .as_str()
            .or(params["itemId"].as_str())
            .unwrap_or_default()
            .to_owned();
        let Some(notification) = decode_notification(method, Some(params)).expect("decode") else {
            continue;
        };
        for event in project_native_notification(&mut correlation, notification)
            .expect("project the notification")
        {
            let activity_id = match &event.event {
                ProviderEvent::FileChangeStarted { activity_id, .. }
                | ProviderEvent::FileChangeProposed { activity_id, .. }
                | ProviderEvent::FileChangeCompleted { activity_id, .. } => activity_id.clone(),
                _ => continue,
            };
            let position = by_item
                .iter()
                .position(|(id, _, _)| *id == activity_id)
                .unwrap_or_else(|| {
                    by_item.push((activity_id, item.clone(), Reported::default()));
                    by_item.len() - 1
                });
            let reported = &mut by_item[position].2;
            match event.event {
                ProviderEvent::FileChangeProposed { diffs, .. } => {
                    reported.proposed.push(kept(&diffs));
                }
                ProviderEvent::FileChangeCompleted { status, diffs, .. } => {
                    reported.settled = Some(match status {
                        ProviderFileChangeStatus::Completed => "completed",
                        ProviderFileChangeStatus::Failed => "failed",
                        ProviderFileChangeStatus::Interrupted => "interrupted",
                    });
                    reported.reported = diffs.as_deref().map(kept);
                }
                _ => {}
            }
        }
    }
    let outcome = by_item
        .into_iter()
        .map(|(_, item, reported)| {
            (
                item,
                json!({
                    "proposed": reported.proposed,
                    "settled": reported.settled,
                    "reported": reported.reported,
                }),
            )
        })
        .collect::<BTreeMap<_, _>>();
    json!(outcome)
}

#[test]
fn codexs_reports_of_file_changes_reach_the_diffs_expected() {
    let mut fixtures = std::fs::read_dir(FIXTURES)
        .expect("read the fixtures")
        .map(|entry| entry.expect("a fixture").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .collect::<Vec<_>>();
    fixtures.sort();
    assert!(fixtures.len() >= 3, "{fixtures:?}");
    for fixture in fixtures {
        let expected_path = fixture.with_extension("expected.json");
        let expected: Value = serde_json::from_str(
            &std::fs::read_to_string(&expected_path)
                .unwrap_or_else(|error| panic!("{}: {error}", expected_path.display())),
        )
        .expect("the expected diffs are JSON");
        assert_eq!(run(&fixture), expected, "{}", fixture.display());
    }
}

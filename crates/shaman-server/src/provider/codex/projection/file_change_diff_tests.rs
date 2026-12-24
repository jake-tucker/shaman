//! Codex's reports of File Changes, as its app-server writes them, through
//! the adapter to the diffs the Server keeps (ADR-0085).
//!
//! The reports are the fixtures in `tests/fixtures/codex_file_changes`, one
//! Turn's stdout a file beside the diffs it is expected to give. None is a
//! capture of a live Codex: each was written from Codex's source at the
//! pinned reference, as that directory's README says, and a capture can be
//! dropped in beside them without changing this test.

use std::path::Path;

use serde_json::Value;

use crate::file_diffs::fixtures::{Outcomes, assert_expected, fixtures};
use crate::protocol::{AgentSelection, ModelId, ProviderId};
use crate::provider::{ProviderActivityId, ProviderEvent};

use super::super::transport::decode_notification;
use super::{NativeCorrelation, project_native_notification};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/codex_file_changes"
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

/// Every notification of the Turn `path` holds, through the adapter: what
/// each File Change, by its item's id, came to.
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
    // Each File Change's row, by the identity it opens under, to the item it is.
    let mut items = Vec::<(ProviderActivityId, String)>::new();
    let mut outcomes = Outcomes::default();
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
                | ProviderEvent::FileChangeCompleted { activity_id, .. } => activity_id,
                _ => continue,
            };
            let name = match items.iter().find(|(id, _)| id == activity_id) {
                Some((_, name)) => name.clone(),
                None => {
                    items.push((activity_id.clone(), item.clone()));
                    item.clone()
                }
            };
            outcomes.record(&name, &event.event);
        }
    }
    outcomes.into_json()
}

#[test]
fn codexs_reports_of_file_changes_reach_the_diffs_expected() {
    for fixture in fixtures(FIXTURES, 3) {
        assert_expected(&fixture, &run(&fixture));
    }
}

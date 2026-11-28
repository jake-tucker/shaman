//! What every Provider's fixture test of File Change diffs shares (ADR-0085): the fixtures of a
//! directory, each a Provider's own report run through its adapter beside the diffs it is expected
//! to give, and the shape those diffs are written in, so an adapter's test brings its fixtures and
//! how it runs one, and nothing else.
//!
//! A fixture that names the directory its agent worked in writes [`WORKSPACE`] there, and its test
//! [`root`]s it in a directory of its own, as each platform roots one, and [`unroot`]s what came of
//! it before comparing.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use super::{KeptDiffs, ReportedFileDiff, keep};
use crate::provider::{ProviderEvent, ProviderFileChangeStatus};

/// What a fixture writes in place of the directory its agent worked in.
pub(crate) const WORKSPACE: &str = "{workspace}";

/// The `.jsonl` fixtures of `directory`, in order, of which there are at least `at_least`.
pub(crate) fn fixtures(directory: &str, at_least: usize) -> Vec<PathBuf> {
    let mut fixtures = std::fs::read_dir(directory)
        .expect("read the fixtures")
        .map(|entry| entry.expect("a fixture").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
        })
        .collect::<Vec<_>>();
    fixtures.sort();
    assert!(fixtures.len() >= at_least, "{fixtures:?}");
    fixtures
}

/// The diffs `fixture` is expected to give, as its `.expected.json` spells them.
pub(crate) fn expected(fixture: &Path) -> Value {
    let path = fixture.with_extension("expected.json");
    serde_json::from_str(
        &std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    )
    .expect("the expected diffs are JSON")
}

/// Asserts that `outcome`, what `fixture` came to, is what it is expected to give.
pub(crate) fn assert_expected(fixture: &Path, outcome: &Value) {
    assert_eq!(
        outcome,
        &expected(fixture),
        "{}, which came to:\n{}",
        fixture.display(),
        serde_json::to_string_pretty(outcome).expect("the outcome is JSON")
    );
}

/// What the Server keeps of `diffs`, one report of a File Change's.
fn kept(diffs: &[ReportedFileDiff]) -> Value {
    let KeptDiffs { summaries, diffs } = keep(diffs);
    json!({ "summaries": summaries, "diffs": diffs })
}

/// What one File Change came to: its events in order, an Approval among them where one names its
/// row, each diff it proposed, how it settled and what it reported then.
#[derive(Default)]
struct Outcome {
    events: Vec<&'static str>,
    proposed: Vec<Value>,
    settled: Option<&'static str>,
    reported: Option<Value>,
}

/// What each File Change of a fixture came to, by the name its Provider knows it by.
#[derive(Default)]
pub(crate) struct Outcomes(BTreeMap<String, Outcome>);

impl Outcomes {
    /// Records `event` of the File Change known as `name`, where it is one of a File Change's own
    /// or an Approval naming its row. Every other event is passed over.
    pub(crate) fn record(&mut self, name: &str, event: &ProviderEvent) {
        let entry = match event {
            ProviderEvent::FileChangeStarted { .. } => "started",
            ProviderEvent::FileChangeProposed { .. } => "proposed",
            ProviderEvent::FileChangeCompleted { .. } => "settled",
            ProviderEvent::ApprovalRequested {
                tool_activity_id: Some(_),
                ..
            } => "approval",
            _ => return,
        };
        let outcome = self.0.entry(name.to_owned()).or_default();
        outcome.events.push(entry);
        match event {
            ProviderEvent::FileChangeProposed { diffs, .. } => outcome.proposed.push(kept(diffs)),
            ProviderEvent::FileChangeCompleted { status, diffs, .. } => {
                outcome.settled = Some(match status {
                    ProviderFileChangeStatus::Completed => "completed",
                    ProviderFileChangeStatus::Failed => "failed",
                    ProviderFileChangeStatus::Interrupted => "interrupted",
                });
                outcome.reported = diffs.as_deref().map(kept);
            }
            _ => {}
        }
    }

    /// Every File Change's outcome, by name, as an expected file spells it.
    pub(crate) fn into_json(self) -> Value {
        json!(
            self.0
                .into_iter()
                .map(|(name, outcome)| (
                    name,
                    json!({
                        "events": outcome.events,
                        "proposed": outcome.proposed,
                        "settled": outcome.settled,
                        "reported": outcome.reported,
                    }),
                ))
                .collect::<BTreeMap<_, _>>()
        )
    }
}

/// `line` with `workspace` written wherever it writes [`WORKSPACE`]: as the path itself in a
/// string, and as a JSON string's text in a string that is itself JSON text, which a field of
/// `json_text_fields` holds: as a Provider's stream may give a piece of a tool's input.
pub(crate) fn root(line: Value, workspace: &str, json_text_fields: &[&str]) -> Value {
    let escaped = serde_json::to_string(workspace).expect("a path is JSON");
    let escaped = &escaped[1..escaped.len() - 1];
    rewrite(line, &|field, text| {
        let path = if field.is_some_and(|field| json_text_fields.contains(&field)) {
            escaped
        } else {
            workspace
        };
        text.replace(WORKSPACE, path)
    })
}

/// `outcome` with [`WORKSPACE`] written back wherever it names `workspace`: as a path names it, and
/// as a patch's header does, with `/` between its parts.
pub(crate) fn unroot(outcome: Value, workspace: &str) -> Value {
    let slashed = workspace.replace('\\', "/");
    rewrite(outcome, &|_, text| {
        text.replace(workspace, WORKSPACE)
            .replace(&slashed, WORKSPACE)
    })
}

/// `value` with every string in it rewritten by `rewrite_text`, which is told the field the string
/// stands in, where it stands in one.
fn rewrite(value: Value, rewrite_text: &dyn Fn(Option<&str>, &str) -> String) -> Value {
    fn walk(
        value: Value,
        field: Option<&str>,
        rewrite_text: &dyn Fn(Option<&str>, &str) -> String,
    ) -> Value {
        match value {
            Value::String(text) => Value::String(rewrite_text(field, &text)),
            Value::Array(items) => Value::Array(
                items
                    .into_iter()
                    .map(|item| walk(item, field, rewrite_text))
                    .collect(),
            ),
            Value::Object(fields) => Value::Object(
                fields
                    .into_iter()
                    .map(|(name, value)| {
                        let value = walk(value, Some(&name), rewrite_text);
                        (name, value)
                    })
                    .collect(),
            ),
            other => other,
        }
    }
    walk(value, None, rewrite_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory as Windows roots one, rooted on every platform, so what a Windows runner meets
    /// is held here too.
    const WINDOWS_WORKSPACE: &str = r"C:\Users\me\AppData\Local\Temp\.tmpAB12";

    #[test]
    fn a_workspace_is_rooted_at_each_nesting_a_line_writes_it_in() {
        let line = json!({
            "cwd": "{workspace}",
            "event": {"delta": {
                "type": "input_json_delta",
                "partial_json": "{\"file_path\":\"{workspace}/notes.txt\",\"old_string\":\"a\"}",
            }},
        });

        let rooted = root(line, WINDOWS_WORKSPACE, &["partial_json"]);

        assert_eq!(rooted["cwd"], WINDOWS_WORKSPACE);
        let input: Value = serde_json::from_str(
            rooted["event"]["delta"]["partial_json"]
                .as_str()
                .expect("the piece stays text"),
        )
        .expect("the piece of input is still JSON");
        assert_eq!(
            input["file_path"],
            format!(r"{WINDOWS_WORKSPACE}/notes.txt"),
            "the path is the workspace's, as the line named it"
        );
    }

    #[test]
    fn a_workspace_is_written_back_as_a_path_and_as_a_header_names_it() {
        let outcome = json!({
            "path": format!(r"{WINDOWS_WORKSPACE}/notes.txt"),
            "patch": "--- a/C:/Users/me/AppData/Local/Temp/.tmpAB12/notes.txt\n",
        });

        assert_eq!(
            unroot(outcome, WINDOWS_WORKSPACE),
            json!({
                "path": "{workspace}/notes.txt",
                "patch": "--- a/{workspace}/notes.txt\n",
            })
        );
    }
}

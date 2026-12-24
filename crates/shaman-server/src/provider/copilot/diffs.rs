//! Copilot's File Change diffs: gathered from permission requests (whose diff is never cut) and
//! reconciled on completion (ADR-0085).
//!
//! Copilot reports a file's unified diff in two places:
//!
//! - **`permission.requested`** (for `kind: "write"`): holds one file's whole, uncut unified diff.
//!   An `apply_patch` over several files asks once a file, so each request adds its file to the
//!   call's gathered proposals and reports all of them together.
//! - **`tool.execution_complete`**: holds `result.detailedContent`, each file's diff in order
//!   joined by a newline, cut to its first ~5,000 characters followed by a closing
//!   `[Truncated — …]` line once the call's whole diff passes ~20 KiB.
//!
//! When a completion arrives cut short, neither the cut text nor the temporary file its closing
//! line names is ever read. If permission requests already proposed whole diffs for the call,
//! completion leaves them standing; otherwise (when Copilot wrote unasked under rules outside
//! Shaman), no file gets a patch and a single-file call takes its line counts from telemetry.

use std::path::{Component, Path, PathBuf};

use copilot_sdk::{SessionEvent, session_events::ToolExecutionCompleteData};
use serde_json::Value;

use crate::file_diffs::{ReportedDiffBody, ReportedFileDiff, keep};
use crate::protocol::FileChange;

/// The state a running Copilot File Change holds between `tool.execution_start` and
/// `tool.execution_complete`: the changes its Activity names, and any diffs proposed so far by
/// write permission requests for those files.
pub(super) struct PendingFileChange {
    changes: Vec<FileChange>,
    proposed: Vec<Option<ReportedFileDiff>>,
}

impl PendingFileChange {
    pub(super) fn new(changes: Vec<FileChange>) -> Self {
        let count = changes.len();
        Self {
            changes,
            proposed: vec![None; count],
        }
    }

    /// Records the diff carried by a write `permission.requested` event for one file of this
    /// File Change, returning the whole list of diffs proposed so far in the order the Activity
    /// lists its files, or `None` when the event proposes no readable diff for any of them.
    pub(super) fn propose_from_permission(
        &mut self,
        event: &SessionEvent,
        execution_directory: &Path,
    ) -> Option<Vec<ReportedFileDiff>> {
        let request = event.data.get("permissionRequest").unwrap_or(&event.data);
        if request.get("kind").and_then(Value::as_str) != Some("write") {
            return None;
        }
        let file_name = request.get("fileName").and_then(Value::as_str)?;
        let diff = request.get("diff").and_then(Value::as_str)?;
        let idx = find_change_index(&self.changes, &[file_name], execution_directory, |_| true)?;
        let reported = ReportedFileDiff {
            change: self.changes[idx].clone(),
            body: ReportedDiffBody::Hunks(diff.to_owned()),
        };
        if keep(std::slice::from_ref(&reported)).is_empty() {
            return None;
        }
        self.proposed[idx] = Some(reported);
        Some(self.proposed.iter().flatten().cloned().collect())
    }

    /// The diffs `completed` reports for this File Change, or `None` when what was already
    /// proposed (if anything) should stand unchanged:
    ///
    /// - A failed execution reports no diffs, so a declined or failed File Change keeps its
    ///   proposal.
    /// - A completion ending in Copilot's `[Truncated — …]` line never reads the cut text or the
    ///   temporary file it names. Where requests already proposed diffs, returns `None` so those
    ///   whole diffs stand; otherwise, for a single-file call carrying telemetry line counts,
    ///   returns counts alone with no patch and no reason, and `None` for any other call.
    /// - An uncut completion splits `result.detailedContent` into per-file diffs matched against
    ///   this File Change's files.
    pub(super) fn diffs_on_completion(
        &self,
        completed: &ToolExecutionCompleteData,
        execution_directory: &Path,
    ) -> Option<Vec<ReportedFileDiff>> {
        if !completed.success {
            return None;
        }
        let content = completed
            .result
            .as_ref()
            .and_then(|result| result.detailed_content.as_deref())?;
        if is_truncated_completion(content) {
            if self.proposed.iter().any(Option::is_some) {
                return None;
            }
            let single_file = self.changes.len() == 1
                && completed
                    .file_edits
                    .as_ref()
                    .is_none_or(|edits| edits.len() == 1);
            if !single_file {
                return None;
            }
            let (added, removed) = telemetry_counts(completed)?;
            return Some(vec![ReportedFileDiff {
                change: self.changes[0].clone(),
                body: ReportedDiffBody::Counts { added, removed },
            }]);
        }
        parse_completion_diffs(content, &self.changes, execution_directory)
    }
}

/// The tool call a write `permission.requested` event belongs to, if any.
pub(super) fn write_permission_tool_call_id(event: &SessionEvent) -> Option<&str> {
    let request = event.data.get("permissionRequest").unwrap_or(&event.data);
    if request.get("kind").and_then(Value::as_str) != Some("write") {
        return None;
    }
    request
        .get("toolCallId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

/// Whether `content` ends in Copilot's truncation marker line (`[Truncated — …]`).
///
/// Inside a unified diff hunk every content line begins with `' '`, `'+'`, `'-'`, or `'\\'`, so
/// a file whose own text ends in `[Truncated — …]` never starts that line at column 0.
fn is_truncated_completion(content: &str) -> bool {
    content
        .trim_end_matches(['\r', '\n'])
        .rsplit('\n')
        .next()
        .is_some_and(|line| line.starts_with("[Truncated \u{2014} ") && line.ends_with(']'))
}

/// The call's `linesAdded` and `linesRemoved` from `toolTelemetry.metrics`, where both are
/// reported as non-negative whole numbers.
fn telemetry_counts(completed: &ToolExecutionCompleteData) -> Option<(u32, u32)> {
    let metrics = completed
        .tool_telemetry
        .as_ref()?
        .get("metrics")?
        .as_object()?;
    let added = metric_u32(metrics.get("linesAdded")?)?;
    let removed = metric_u32(metrics.get("linesRemoved")?)?;
    Some((added, removed))
}

fn metric_u32(value: &Value) -> Option<u32> {
    if let Some(count) = value.as_u64() {
        return Some(u32::try_from(count).unwrap_or(u32::MAX));
    }
    let float = value.as_f64()?;
    if float.is_finite() && float >= 0.0 && float.fract() == 0.0 {
        return Some(if float >= f64::from(u32::MAX) {
            u32::MAX
        } else {
            float as u32
        });
    }
    None
}

/// Splits uncut `detailedContent` into per-file diffs matched against `changes`, in the order
/// `changes` lists them.
fn parse_completion_diffs(
    content: &str,
    changes: &[FileChange],
    execution_directory: &Path,
) -> Option<Vec<ReportedFileDiff>> {
    let blocks = split_git_diff_blocks(content);
    if blocks.is_empty() {
        let [only] = changes else {
            return None;
        };
        let reported = ReportedFileDiff {
            change: only.clone(),
            body: ReportedDiffBody::Hunks(content.to_owned()),
        };
        return (!keep(std::slice::from_ref(&reported)).is_empty()).then(|| vec![reported]);
    }
    let mut matched: Vec<Option<ReportedFileDiff>> = vec![None; changes.len()];
    for block in blocks {
        let candidates = block_header_candidates(block);
        let Some(idx) = find_change_index(changes, &candidates, execution_directory, |idx| {
            matched[idx].is_none()
        }) else {
            continue;
        };
        let reported = ReportedFileDiff {
            change: changes[idx].clone(),
            body: ReportedDiffBody::Hunks(block.to_owned()),
        };
        if !keep(std::slice::from_ref(&reported)).is_empty() {
            matched[idx] = Some(reported);
        }
    }
    let diffs: Vec<ReportedFileDiff> = matched.into_iter().flatten().collect();
    (!diffs.is_empty()).then_some(diffs)
}

/// Splits `content` at every line starting with `"diff --git "` at column 0.
///
/// Inside a hunk, file content lines always start with `' '`, `'+'`, `'-'`, or `'\\'`, so a file
/// mentioning `diff --git ` in its own text never splits a block.
fn split_git_diff_blocks(content: &str) -> Vec<&str> {
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            starts.push(offset);
        }
        offset += line.len();
    }
    starts
        .iter()
        .enumerate()
        .map(|(idx, &start)| {
            let end = starts.get(idx + 1).copied().unwrap_or(content.len());
            &content[start..end]
        })
        .collect()
}

/// Candidate paths named by the `--- ` and `+++ ` headers ahead of the first `@@` hunk in `block`.
fn block_header_candidates(block: &str) -> Vec<&str> {
    let mut candidates = Vec::new();
    for raw in block.lines() {
        let line = raw.trim_end_matches('\r');
        if line.starts_with("@@") {
            break;
        }
        if line.starts_with("--- ") {
            candidates.extend(header_candidates(line, 'a'));
        } else if line.starts_with("+++ ") {
            candidates.extend(header_candidates(line, 'b'));
        }
    }
    candidates
}

/// Candidate paths named by a `--- ` or `+++ ` header line whose Copilot prefix is `side` (`'a'`
/// or `'b'`), or none for `/dev/null`.
///
/// Copilot writes `a` or `b` straight onto an absolute POSIX path (`a/work/x`), whereas git writes
/// `a/` ahead of a relative or Windows path (`a/x`, `a/C:/work/x`), and concatenating `a` directly
/// onto a Windows path writes `aC:\work\x`. Returning each valid interpretation lets path matching
/// find the File Change's own path whichever dialect produced the header.
fn header_candidates(line: &str, side: char) -> Vec<&str> {
    let prefix = if side == 'a' { "--- " } else { "+++ " };
    let Some(rest) = line.strip_prefix(prefix) else {
        return Vec::new();
    };
    if rest.is_empty() || rest == "/dev/null" || rest == "a/dev/null" || rest == "b/dev/null" {
        return Vec::new();
    }
    let mut candidates = Vec::with_capacity(2);
    if let Some(after_side) = rest.strip_prefix(side) {
        if let Some(after_slash) = after_side.strip_prefix('/') {
            candidates.push(after_side);
            if !after_slash.is_empty() {
                candidates.push(after_slash);
            }
        } else if starts_with_drive_letter(after_side) {
            candidates.push(after_side);
        } else {
            candidates.push(rest);
        }
    } else {
        candidates.push(rest);
    }
    candidates
}

fn starts_with_drive_letter(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// Finds the first index in `changes` matching `allowed` whose path (or `moved_to`) refers to the
/// same file as any of `candidates`.
fn find_change_index(
    changes: &[FileChange],
    candidates: &[&str],
    execution_directory: &Path,
    allowed: impl Fn(usize) -> bool,
) -> Option<usize> {
    changes.iter().enumerate().find_map(|(idx, change)| {
        if !allowed(idx) {
            return None;
        }
        let change_paths: [&Path; 2] = match change {
            FileChange::Add { path } | FileChange::Delete { path } => {
                [path.as_path(), Path::new("")]
            }
            FileChange::Update { path, moved_to } => [
                path.as_path(),
                moved_to.as_deref().unwrap_or_else(|| Path::new("")),
            ],
            FileChange::Unknown => return None,
        };
        candidates
            .iter()
            .any(|candidate| {
                let candidate = Path::new(candidate);
                change_paths
                    .iter()
                    .filter(|path| !path.as_os_str().is_empty())
                    .any(|path| same_path(path, candidate, execution_directory))
            })
            .then_some(idx)
    })
}

/// Whether `recorded` and `reported` name the same file when resolved against
/// `execution_directory`, without reading file contents.
fn same_path(recorded: &Path, reported: &Path, execution_directory: &Path) -> bool {
    let recorded = normalize_lexical(&execution_directory.join(recorded));
    let reported = normalize_lexical(&execution_directory.join(reported));
    if paths_equal(&recorded, &reported) {
        return true;
    }
    resolved_parent(&recorded)
        .zip(resolved_parent(&reported))
        .is_some_and(|(one, other)| paths_equal(&one, &other))
}

fn paths_equal(one: &Path, other: &Path) -> bool {
    if one == other {
        return true;
    }
    #[cfg(windows)]
    {
        one.to_string_lossy()
            .eq_ignore_ascii_case(&other.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Folds `.` and `..` components without touching the filesystem.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                } else {
                    normalized.push(component.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// `path` with its deepest existing ancestor directory canonicalized and any not-yet-created
/// trailing components re-appended, so symlinked workspaces (such as `/var` and `/private/var`
/// on macOS) match even when a write creates a file inside nested directories that do not exist
/// yet. Never opens `path` itself.
fn resolved_parent(path: &Path) -> Option<PathBuf> {
    let mut suffix = vec![path.file_name()?.to_os_string()];
    let mut ancestor = path.parent()?;
    loop {
        if let Ok(canonical) = dunce::canonicalize(ancestor) {
            let mut resolved = canonical;
            for component in suffix.into_iter().rev() {
                resolved.push(component);
            }
            return Some(resolved);
        }
        suffix.push(ancestor.file_name()?.to_os_string());
        ancestor = ancestor.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use copilot_sdk::session_events::{
        ToolExecutionCompleteFileEdit, ToolExecutionCompleteFileEditKind,
        ToolExecutionCompleteResult,
    };
    use serde_json::json;

    use super::*;
    use crate::protocol::FileDiffSummary;

    fn workspace_root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\work")
        } else {
            PathBuf::from("/work")
        }
    }

    fn permission_event(tool_call_id: &str, file_name: &str, diff: &str) -> SessionEvent {
        serde_json::from_value(json!({
            "id": "perm-1",
            "timestamp": "2026-11-27T11:19:28Z",
            "type": "permission.requested",
            "data": {
                "requestId": "req-1",
                "permissionRequest": {
                    "kind": "write",
                    "toolCallId": tool_call_id,
                    "intention": "Edit file",
                    "fileName": file_name,
                    "diff": diff,
                }
            }
        }))
        .expect("permission event")
    }

    fn completion(
        tool_call_id: &str,
        success: bool,
        detailed_content: Option<&str>,
        file_edits: Option<Vec<(&str, ToolExecutionCompleteFileEditKind)>>,
        metrics: Option<Value>,
    ) -> ToolExecutionCompleteData {
        ToolExecutionCompleteData {
            tool_call_id: tool_call_id.to_owned(),
            success,
            result: detailed_content.map(|detailed| ToolExecutionCompleteResult {
                content: "Done".to_owned(),
                detailed_content: Some(detailed.to_owned()),
                ..Default::default()
            }),
            file_edits: file_edits.map(|edits| {
                edits
                    .into_iter()
                    .map(|(path, kind)| ToolExecutionCompleteFileEdit {
                        path: path.to_owned(),
                        kind,
                    })
                    .collect()
            }),
            tool_telemetry: metrics.map(|metrics| HashMap::from([("metrics".to_owned(), metrics)])),
            ..Default::default()
        }
    }

    #[test]
    fn multi_file_permission_requests_gather_in_activity_order() {
        let root = workspace_root();
        let mut pending = PendingFileChange::new(vec![
            FileChange::Update {
                path: "notes.txt".into(),
                moved_to: None,
            },
            FileChange::Add {
                path: "added.txt".into(),
            },
            FileChange::Delete {
                path: "old.txt".into(),
            },
        ]);

        let notes_abs = root.join("notes.txt").to_string_lossy().into_owned();
        let added_abs = root.join("added.txt").to_string_lossy().into_owned();
        let old_abs = root.join("old.txt").to_string_lossy().into_owned();

        let notes_diff = format!(
            "\ndiff --git a{notes_abs} b{notes_abs}\nindex 0000000..0000000 100644\n--- a{notes_abs}\n+++ b{notes_abs}\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"
        );
        let added_diff = format!(
            "\ndiff --git a{added_abs} b{added_abs}\ncreate file mode 100644\n--- a/dev/null\n+++ b{added_abs}\ncopilot:whole-file-v1\n@@ -1,0 +1,2 @@\n+one\n+two\n"
        );
        let old_diff = format!(
            "\ndiff --git a{old_abs} b/dev/null\n--- a{old_abs}\n+++ b/dev/null\ncopilot:whole-file-v1\n@@ -1,1 +0,0 @@\n-bye\n"
        );

        let first = pending
            .propose_from_permission(&permission_event("t1", &notes_abs, &notes_diff), &root)
            .expect("first proposal");
        assert_eq!(first.len(), 1);
        assert_eq!(
            keep(&first).summaries,
            [FileDiffSummary::kept("notes.txt", 1, 1)]
        );

        // Third file arrives before second: reported list still follows Activity order.
        let second = pending
            .propose_from_permission(&permission_event("t1", &old_abs, &old_diff), &root)
            .expect("second proposal");
        assert_eq!(
            keep(&second).summaries,
            [
                FileDiffSummary::kept("notes.txt", 1, 1),
                FileDiffSummary::kept("old.txt", 0, 1),
            ]
        );

        let all = pending
            .propose_from_permission(&permission_event("t1", &added_abs, &added_diff), &root)
            .expect("third proposal");
        assert_eq!(
            keep(&all).summaries,
            [
                FileDiffSummary::kept("notes.txt", 1, 1),
                FileDiffSummary::kept("added.txt", 2, 0),
                FileDiffSummary::kept("old.txt", 0, 1),
            ]
        );
    }

    #[test]
    fn cut_completion_without_proposal_reads_single_file_telemetry_counts_and_never_reads_cut_text_or_temp_file()
     {
        let dir = tempfile::tempdir().expect("tempdir");
        let temp_saved = dir.path().join("copilot-tool-output.txt");
        // Even if the temporary file named in the truncation line exists on disk with a valid
        // diff, Shaman must never read it.
        std::fs::write(
            &temp_saved,
            "diff --git a/over.txt b/dev/null\n--- a/over.txt\n+++ b/dev/null\n@@ -1,1 +0,0 @@\n-secret\n",
        )
        .expect("write temp file");

        let pending = PendingFileChange::new(vec![FileChange::Delete {
            path: "over.txt".into(),
        }]);
        let cut = format!(
            "\ndiff --git a{0} b/dev/null\n--- a{0}\n+++ b/dev/null\n@@ -1,420 +0,0 @@\n-line 1\n-line 2\n\n[Truncated \u{2014} full output (21.2 KB) temporarily saved to {1}]",
            dir.path().join("over.txt").display(),
            temp_saved.display(),
        );
        let done = completion(
            "t1",
            true,
            Some(&cut),
            Some(vec![(
                "over.txt",
                ToolExecutionCompleteFileEditKind::Delete,
            )]),
            Some(json!({ "linesAdded": 0, "linesRemoved": 420.0 })),
        );

        let diffs = pending
            .diffs_on_completion(&done, dir.path())
            .expect("single-file cut reports counts");
        let kept = keep(&diffs);
        assert_eq!(
            kept.summaries,
            [FileDiffSummary::not_kept("over.txt", 0, 420)]
        );
        assert_eq!(kept.summaries[0].reason_not_kept(), None);
        assert!(kept.diffs.is_empty());
    }

    #[test]
    fn cut_completion_over_multiple_files_without_proposal_gives_no_file_a_diff_or_counts() {
        let root = workspace_root();
        let pending = PendingFileChange::new(vec![
            FileChange::Delete {
                path: "a.txt".into(),
            },
            FileChange::Delete {
                path: "b.txt".into(),
            },
        ]);
        let a_abs = root.join("a.txt");
        let cut = format!(
            "\ndiff --git a{0} b/dev/null\n--- a{0}\n+++ b/dev/null\n@@ -1,2 +0,0 @@\n-one\n-two\n\n[Truncated \u{2014} full output (24.9 KB) temporarily saved to /tmp/out.txt]",
            a_abs.display(),
        );
        let done = completion(
            "t1",
            true,
            Some(&cut),
            Some(vec![
                ("a.txt", ToolExecutionCompleteFileEditKind::Delete),
                ("b.txt", ToolExecutionCompleteFileEditKind::Delete),
            ]),
            Some(json!({ "linesAdded": 0, "linesRemoved": 480 })),
        );

        assert!(
            pending.diffs_on_completion(&done, &root).is_none(),
            "even a file whose part arrived whole before the cut gets no diff or counts"
        );
    }

    #[test]
    fn cut_completion_after_permission_proposal_keeps_proposed_whole_diff() {
        let root = workspace_root();
        let mut pending = PendingFileChange::new(vec![FileChange::Add {
            path: "wide.txt".into(),
        }]);
        let wide_abs = root.join("wide.txt").to_string_lossy().into_owned();
        let whole_diff = format!(
            "\ndiff --git a{wide_abs} b{wide_abs}\ncreate file mode 100644\n--- a/dev/null\n+++ b{wide_abs}\n@@ -1,0 +1,2 @@\n+line 1\n+line 2\n"
        );
        assert!(
            pending
                .propose_from_permission(&permission_event("t1", &wide_abs, &whole_diff), &root)
                .is_some()
        );

        let cut = format!(
            "\ndiff --git a{wide_abs} b{wide_abs}\n--- a/dev/null\n+++ b{wide_abs}\n@@ -1,0 +1,2 @@\n+line 1\n\n[Truncated \u{2014} full output (22.9 KB) temporarily saved to /tmp/out.txt]"
        );
        let done = completion(
            "t1",
            true,
            Some(&cut),
            Some(vec![(&wide_abs, ToolExecutionCompleteFileEditKind::Create)]),
            Some(json!({ "linesAdded": 2, "linesRemoved": 0 })),
        );

        assert!(
            pending.diffs_on_completion(&done, &root).is_none(),
            "completion cut short does not replace the whole diff already proposed"
        );
    }

    #[test]
    fn a_file_containing_a_truncation_line_in_its_own_content_is_not_mistaken_for_cut() {
        let root = workspace_root();
        let pending = PendingFileChange::new(vec![FileChange::Add {
            path: "doc.txt".into(),
        }]);
        let doc_abs = root.join("doc.txt").to_string_lossy().into_owned();
        let content = format!(
            "\ndiff --git a{doc_abs} b{doc_abs}\ncreate file mode 100644\n--- a/dev/null\n+++ b{doc_abs}\n@@ -1,0 +1,2 @@\n+note\n+[Truncated \u{2014} full output (1 KB) temporarily saved to /tmp/x.txt]\n"
        );
        let done = completion("t1", true, Some(&content), None, None);

        let diffs = pending
            .diffs_on_completion(&done, &root)
            .expect("content line starting with '+' is not a truncation marker");
        assert_eq!(
            keep(&diffs).summaries,
            [FileDiffSummary::kept("doc.txt", 2, 0)]
        );
    }

    #[test]
    fn header_candidates_handle_posix_relative_windows_and_spaces() {
        assert_eq!(
            header_candidates("--- a/var/folders/work/my notes.txt", 'a'),
            [
                "/var/folders/work/my notes.txt",
                "var/folders/work/my notes.txt"
            ]
        );
        assert_eq!(
            header_candidates("--- a/src/lib.rs", 'a'),
            ["/src/lib.rs", "src/lib.rs"]
        );
        assert_eq!(
            header_candidates("--- aC:\\work\\notes.txt", 'a'),
            ["C:\\work\\notes.txt"]
        );
        assert_eq!(
            header_candidates("+++ b/C:\\work\\notes.txt", 'b'),
            ["/C:\\work\\notes.txt", "C:\\work\\notes.txt"]
        );
        assert_eq!(
            header_candidates("+++ b/C:/work/notes.txt", 'b'),
            ["/C:/work/notes.txt", "C:/work/notes.txt"]
        );
        assert_eq!(header_candidates("--- added.txt", 'a'), ["added.txt"]);
        assert!(header_candidates("--- a/dev/null", 'a').is_empty());
        assert!(header_candidates("+++ b/dev/null", 'b').is_empty());
        assert!(header_candidates("--- /dev/null", 'a').is_empty());
        assert!(header_candidates("+++ /dev/null", 'b').is_empty());
    }

    #[test]
    fn multi_file_uncut_completion_splits_blocks_even_when_file_content_mentions_diff_git() {
        let root = workspace_root();
        let pending = PendingFileChange::new(vec![
            FileChange::Update {
                path: "notes.txt".into(),
                moved_to: None,
            },
            FileChange::Update {
                path: "old name.rs".into(),
                moved_to: Some("new name.rs".into()),
            },
        ]);
        let notes = root.join("notes.txt").to_string_lossy().into_owned();
        let old = root.join("old name.rs").to_string_lossy().into_owned();
        let new = root.join("new name.rs").to_string_lossy().into_owned();
        let detailed = format!(
            "\ndiff --git a{notes} b{notes}\n--- a{notes}\n+++ b{notes}\n@@ -1,2 +1,2 @@\n-diff --git a/fake b/fake\n+real\n \n\n\ndiff --git a{old} b{new}\n--- a{old}\n+++ b{new}\n@@ -1,1 +1,1 @@\n-old\n+new\n"
        );
        let done = completion("t1", true, Some(&detailed), None, None);

        let diffs = pending
            .diffs_on_completion(&done, &root)
            .expect("both blocks parse");
        let kept = keep(&diffs);
        assert_eq!(
            kept.summaries,
            [
                FileDiffSummary::kept("notes.txt", 1, 1),
                FileDiffSummary::kept("old name.rs", 1, 1),
            ]
        );
        assert!(
            kept.diffs[1]
                .patch
                .starts_with("--- a/old name.rs\n+++ b/new name.rs\n")
        );
    }

    #[test]
    fn failed_completion_reports_no_diffs_so_proposed_diff_stands() {
        let root = workspace_root();
        let pending = PendingFileChange::new(vec![FileChange::Update {
            path: "notes.txt".into(),
            moved_to: None,
        }]);
        let notes = root.join("notes.txt").to_string_lossy().into_owned();
        let detailed = format!(
            "\ndiff --git a{notes} b{notes}\n--- a{notes}\n+++ b{notes}\n@@ -1,1 +1,1 @@\n-a\n+b\n"
        );
        let failed = completion("t1", false, Some(&detailed), None, None);
        assert!(pending.diffs_on_completion(&failed, &root).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_workspace_matches_uncreated_nested_subdirectory() {
        let temp = tempfile::tempdir().expect("tempdir");
        let real_ws = temp.path().join("real");
        let link_ws = temp.path().join("link");
        std::fs::create_dir(&real_ws).expect("create real workspace");
        std::os::unix::fs::symlink(&real_ws, &link_ws).expect("symlink workspace");
        let canonical_ws = dunce::canonicalize(&real_ws).expect("canonical workspace");

        // `sub/dir` does NOT exist yet when `permission.requested` arrives with Copilot's realpath.
        let mut pending = PendingFileChange::new(vec![FileChange::Add {
            path: "sub/dir/wide.txt".into(),
        }]);
        let reported_abs = canonical_ws
            .join("sub/dir/wide.txt")
            .to_string_lossy()
            .into_owned();
        let diff = format!(
            "\ndiff --git a{reported_abs} b{reported_abs}\ncreate file mode 100644\n--- a/dev/null\n+++ b{reported_abs}\n@@ -1,0 +1,2 @@\n+line 1\n+line 2\n"
        );

        let proposed = pending
            .propose_from_permission(&permission_event("t1", &reported_abs, &diff), &link_ws)
            .expect("proposed diff matches across symlinked workspace and uncreated subdirs");
        assert_eq!(
            keep(&proposed).summaries,
            [FileDiffSummary::kept("sub/dir/wide.txt", 2, 0)]
        );

        // Uncut completion also matches the same path even before `sub/dir` exists.
        let done = completion("t1", true, Some(&diff), None, None);
        let completed = pending
            .diffs_on_completion(&done, &link_ws)
            .expect("completion diff matches across symlinked workspace and uncreated subdirs");
        assert_eq!(
            keep(&completed).summaries,
            [FileDiffSummary::kept("sub/dir/wide.txt", 2, 0)]
        );
    }
}

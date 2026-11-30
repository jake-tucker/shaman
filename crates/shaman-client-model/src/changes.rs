//! The open Session's changed files: a pure derivation of the Transcript kept
//! in the shared model (ADR-0084, spec E3).
//!
//! Lists every file touched by the open Session's own made File Changes
//! (`ActivityStatus::Completed`), over the whole Session, as its Provider
//! reported them and never as the Worktree stands now. Declined, failed,
//! stopped, and still-working (including Approval-gated) File Changes add
//! nothing. Entries stand most recently changed first; a file changed again
//! moves to the top as its File Change completes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, DiffNotKept, FileChange, SessionSnapshot,
    SessionTimestamp, TranscriptItem, Turn, TurnId,
};

use crate::sidebar::words::compact_age;
use crate::transcript::{PathChange, transcript_path};

/// Summed line additions and removals reported for a file (never a net figure).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct LineCounts {
    pub added: u32,
    pub removed: u32,
}

impl LineCounts {
    /// Whether either count is non-zero.
    pub const fn is_nonzero(self) -> bool {
        self.added > 0 || self.removed > 0
    }

    /// Sums two sets of counts without overflowing.
    pub const fn summed(self, other: Self) -> Self {
        Self {
            added: self.added.saturating_add(other.added),
            removed: self.removed.saturating_add(other.removed),
        }
    }
}

/// Lifecycle mark for a file in the Changes Section or a file's history.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FileChangeMark {
    /// The Session's first made File Change of this file created it, and it has
    /// not since been deleted.
    Added,
    /// The file's latest made File Change deleted it (even if the Session
    /// earlier created it).
    Deleted,
}

impl FileChangeMark {
    /// Plain lowercase word for accessible names.
    pub const fn word(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Deleted => "deleted",
        }
    }
}

/// One made File Change in a file's history, newest first in [`ChangedFile::history`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileChangeHistoryEntry {
    pub activity_id: ActivityId,
    pub turn_id: TurnId,
    /// What this File Change did to the file (`Add`, `Edit`, `Delete`, `Rename`).
    pub change: PathChange,
    /// The path this File Change names for the file (for a rename, the path it
    /// moved from — matching `FileDiffSummary::path`).
    pub path_in_activity: PathBuf,
    /// Destination path when `change == PathChange::Rename`.
    pub moved_to: Option<PathBuf>,
    /// Lines added and removed for this file in this File Change, if reported.
    pub counts: Option<LineCounts>,
    /// Whether this File Change has a showable diff for this file (kept and not
    /// answered empty by an older Remote, or omitted as `TooLarge`).
    pub has_showable_diff: bool,
    /// Best available timestamp for this File Change from its Turn (`settled_at`,
    /// falling back to `last_output_at` then `started_at`).
    pub timestamp: Option<SessionTimestamp>,
}

impl FileChangeHistoryEntry {
    /// Plain word for what this made File Change did (`Created`, `Edited`,
    /// `Deleted`, `Renamed`).
    pub const fn action(&self) -> &'static str {
        self.change.action(ActivityStatus::Completed)
    }

    /// Mark for added (`Add`) or deleted (`Delete`) history entries.
    pub const fn mark(&self) -> Option<FileChangeMark> {
        match self.change {
            PathChange::Add => Some(FileChangeMark::Added),
            PathChange::Delete => Some(FileChangeMark::Deleted),
            PathChange::Edit | PathChange::Rename | PathChange::Unknown => None,
        }
    }

    /// Compact time since this File Change relative to `now` (`now`, `9m`, `5h`,
    /// `3d`), or `None` when the Turn carries no timestamp.
    pub fn compact_time(&self, now: u64) -> Option<String> {
        self.timestamp.map(|at| compact_age(at, now).to_string())
    }

    /// Accessible name for this history row, carrying `"added"` / `"deleted"`
    /// when marked, its counts, and its compact time since.
    pub fn spoken(&self, now: u64) -> String {
        let mut parts = vec![self.action().to_owned()];
        if self.mark() == Some(FileChangeMark::Added) {
            parts.push(FileChangeMark::Added.word().to_owned());
        }
        if let Some(counts) = self.counts {
            if counts.added > 0 {
                parts.push(format!("+{}", counts.added));
            }
            if counts.removed > 0 {
                parts.push(format!("-{}", counts.removed));
            }
        }
        if let Some(age) = self.compact_time(now) {
            parts.push(age);
        }
        parts.join(", ")
    }
}

/// One file listed in the Changes Section, aggregating every made File Change
/// that touched it over the whole Session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangedFile {
    /// Current path as the Provider reported it (after any renames).
    pub path: PathBuf,
    /// Path as the Transcript names it: relative inside the Session's Workspace,
    /// whole outside it.
    pub shown_path: String,
    /// File's base name (line 1 of the entry).
    pub file_name: String,
    /// File's directory (line 2 of the entry, dimmed; empty at Workspace root).
    pub directory: String,
    /// Summed additions and removals across all made File Changes that reported
    /// counts for this file, or `None` when none reported counts.
    pub counts: Option<LineCounts>,
    /// Added or deleted mark, if any.
    pub mark: Option<FileChangeMark>,
    /// Every made File Change that touched this file, newest first.
    pub history: Vec<FileChangeHistoryEntry>,
    /// Whether pressing this entry opens the Diff Sheet (true when at least one
    /// made File Change for this file has a kept or `TooLarge` diff).
    pub can_open: bool,
}

impl ChangedFile {
    /// The latest made File Change that touched this file.
    pub fn latest_activity_id(&self) -> ActivityId {
        self.history[0].activity_id
    }

    /// Accessible name for this Changes Section entry, including `"added"` or
    /// `"deleted"` when marked, its directory, and its counts.
    pub fn spoken(&self) -> String {
        let mut parts = vec![self.file_name.clone()];
        if let Some(mark) = self.mark {
            parts.push(mark.word().to_owned());
        }
        if !self.directory.is_empty() {
            parts.push(self.directory.clone());
        }
        if let Some(counts) = self.counts {
            if counts.added > 0 {
                parts.push(format!("+{}", counts.added));
            }
            if counts.removed > 0 {
                parts.push(format!("-{}", counts.removed));
            }
        }
        parts.join(", ")
    }
}

/// What the Changes Section reads from the model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChangesReading {
    /// A Session is on its way open (or failed to open) and its Transcript is
    /// not yet in hand: the header shows no count and the body is blank.
    AwaitingTranscript,
    /// Ready to draw (on the Landing, beside a Provisional Session, or in a
    /// hydrated Session): the header counts the entries, and an empty list says
    /// `"None yet"`.
    Ready(Vec<ChangedFile>),
}

impl ChangesReading {
    /// Entries when ready, or empty while awaiting the Transcript.
    pub fn entries(&self) -> &[ChangedFile] {
        match self {
            Self::AwaitingTranscript => &[],
            Self::Ready(entries) => entries,
        }
    }
}

struct Accumulator {
    path: PathBuf,
    first_was_add: bool,
    deleted: bool,
    counts: Option<LineCounts>,
    history: Vec<FileChangeHistoryEntry>,
}

/// Derives the open Session's changed-files list from `snapshot`, most recently
/// changed first, with each file's history ordered newest first.
///
/// `answered_empty` reports whether a pre-route Remote already answered empty
/// for an `ActivityId`, so entries whose only diffs came from such an Activity
/// do not offer to open.
pub fn derive_changed_files(
    snapshot: &SessionSnapshot,
    answered_empty: impl Fn(ActivityId) -> bool,
) -> Vec<ChangedFile> {
    let activities: HashMap<ActivityId, &Activity> = snapshot
        .activities
        .iter()
        .map(|activity| (activity.id(), activity))
        .collect();
    let turns: HashMap<TurnId, &Turn> = snapshot.turns.iter().map(|turn| (turn.id, turn)).collect();

    let mut entries: Vec<Accumulator> = Vec::new();

    for item in &snapshot.transcript {
        let TranscriptItem::Activity { activity_id } = item else {
            continue;
        };
        let Some(Activity::FileChange {
            id,
            turn_id,
            status: ActivityStatus::Completed,
            changes,
            diff_summary,
        }) = activities.get(activity_id).copied()
        else {
            continue;
        };
        let timestamp = turns
            .get(turn_id)
            .and_then(|turn| turn.settled_at.or(turn.last_output_at).or(turn.started_at));

        for change in changes {
            let (kind, lookup_path, after_path, moved_to) = match change {
                FileChange::Add { path } => (PathChange::Add, path.as_path(), path.as_path(), None),
                FileChange::Delete { path } => {
                    (PathChange::Delete, path.as_path(), path.as_path(), None)
                }
                FileChange::Update {
                    path,
                    moved_to: None,
                } => (PathChange::Edit, path.as_path(), path.as_path(), None),
                FileChange::Update {
                    path,
                    moved_to: Some(moved_to),
                } => (
                    PathChange::Rename,
                    path.as_path(),
                    moved_to.as_path(),
                    Some(moved_to.as_path()),
                ),
                FileChange::Unknown => continue,
            };

            let file_summary = diff_summary.as_ref().and_then(|summary| {
                summary
                    .file(lookup_path)
                    .or_else(|| moved_to.and_then(|dest| summary.file(dest)))
            });
            let entry_counts = file_summary.map(|summary| LineCounts {
                added: summary.added(),
                removed: summary.removed(),
            });
            let has_showable_diff = file_summary.is_some_and(|summary| {
                let too_large = summary.reason_not_kept() == Some(DiffNotKept::TooLarge);
                too_large || (summary.is_kept() && !answered_empty(*id))
            });

            let mut acc = if moved_to.is_some() {
                if let Some(old_idx) = entries.iter().position(|e| e.path == lookup_path) {
                    let mut existing = entries.remove(old_idx);
                    existing.path = after_path.to_path_buf();
                    // Keep one entry per current path if a rename overwrote an earlier path.
                    if let Some(dup_idx) = entries.iter().position(|e| e.path == after_path) {
                        entries.remove(dup_idx);
                    }
                    existing
                } else if let Some(new_idx) = entries.iter().position(|e| e.path == after_path) {
                    entries.remove(new_idx)
                } else {
                    Accumulator {
                        path: after_path.to_path_buf(),
                        first_was_add: false,
                        deleted: false,
                        counts: None,
                        history: Vec::new(),
                    }
                }
            } else if let Some(idx) = entries.iter().position(|e| e.path == after_path) {
                entries.remove(idx)
            } else {
                Accumulator {
                    path: after_path.to_path_buf(),
                    first_was_add: kind == PathChange::Add,
                    deleted: false,
                    counts: None,
                    history: Vec::new(),
                }
            };

            acc.deleted = kind == PathChange::Delete;
            if let Some(counts) = entry_counts {
                acc.counts = Some(match acc.counts {
                    Some(prev) => prev.summed(counts),
                    None => counts,
                });
            }

            if let Some(last) = acc.history.last_mut()
                && last.activity_id == *id
            {
                last.change = kind;
                last.path_in_activity = lookup_path.to_path_buf();
                last.moved_to = moved_to.map(Path::to_path_buf);
                if let Some(counts) = entry_counts {
                    last.counts = Some(match last.counts {
                        Some(prev) => prev.summed(counts),
                        None => counts,
                    });
                }
                last.has_showable_diff |= has_showable_diff;
            } else {
                acc.history.push(FileChangeHistoryEntry {
                    activity_id: *id,
                    turn_id: *turn_id,
                    change: kind,
                    path_in_activity: lookup_path.to_path_buf(),
                    moved_to: moved_to.map(Path::to_path_buf),
                    counts: entry_counts,
                    has_showable_diff,
                    timestamp,
                });
            }

            entries.push(acc);
        }
    }

    let workspace = &snapshot.session.execution_directory.path;
    entries
        .into_iter()
        .rev()
        .map(|mut acc| {
            acc.history.reverse();
            let (shown_path, file_name, directory) = split_display_path(&acc.path, workspace);
            let mark = if acc.deleted {
                Some(FileChangeMark::Deleted)
            } else if acc.first_was_add {
                Some(FileChangeMark::Added)
            } else {
                None
            };
            let can_open = acc.history.iter().any(|entry| entry.has_showable_diff);
            ChangedFile {
                path: acc.path,
                shown_path,
                file_name,
                directory,
                counts: acc.counts,
                mark,
                history: acc.history,
                can_open,
            }
        })
        .collect()
}

/// Splits `raw_path` (formatted via [`transcript_path`] against `workspace`)
/// into `(shown_path, file_name, directory)` without relying on the host OS's
/// `std::path::Path` separator rules, so Windows paths read identically on
/// macOS/Linux and POSIX paths (including backslashes in filenames) read
/// identically on Windows.
pub fn split_display_path(raw_path: &Path, workspace: &Path) -> (String, String, String) {
    let shown = transcript_path(raw_path, workspace);
    let raw = raw_path.to_string_lossy();
    let windows = is_windows_path(&raw);

    let (file_name, directory) = if !windows {
        let trimmed = if shown.len() > 1 {
            shown.trim_end_matches('/')
        } else {
            shown.as_str()
        };
        match trimmed.rsplit_once('/') {
            Some(("", name)) => (name.to_owned(), "/".to_owned()),
            Some((dir, name)) => (name.to_owned(), dir.to_owned()),
            None => (trimmed.to_owned(), String::new()),
        }
    } else {
        let trimmed = trim_windows_trailing_sep(&shown);
        match trimmed.rfind(['/', '\\']) {
            Some(idx) => {
                let dir = &trimmed[..idx];
                let sep = &trimmed[idx..idx + 1];
                let name = &trimmed[idx + 1..];
                if dir.is_empty() {
                    (name.to_owned(), sep.to_owned())
                } else if is_drive_only(dir) {
                    (name.to_owned(), format!("{dir}{sep}"))
                } else {
                    (name.to_owned(), dir.to_owned())
                }
            }
            None => (trimmed.to_owned(), String::new()),
        }
    };

    (shown, file_name, directory)
}

fn is_windows_path(path: &str) -> bool {
    if path.starts_with(r"\\") {
        return true;
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    !path.starts_with('/') && path.contains('\\')
}

fn is_drive_only(dir: &str) -> bool {
    let bytes = dir.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn trim_windows_trailing_sep(shown: &str) -> &str {
    let trimmed = shown.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || is_drive_only(trimmed) {
        shown
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{
        FileChangeDiffSummary, FileDiffSummary, SessionRevision, SessionStatus, TurnStatus,
    };

    use super::*;
    use crate::fixtures;

    fn ws() -> PathBuf {
        PathBuf::from("/work/shaman")
    }

    /// Builds a POSIX path under `/work/shaman` without `Path::join`, so POSIX
    /// fixture inputs never pick up Windows `\` separators on Windows hosts.
    fn posix(rel: &str) -> PathBuf {
        PathBuf::from(format!("/work/shaman/{rel}"))
    }

    fn snap() -> SessionSnapshot {
        let mut s = fixtures::snapshot();
        s.session.execution_directory.path = ws();
        s.session.status = SessionStatus::Active;
        s.revision = SessionRevision(1);
        s
    }

    fn add_turn(
        snap: &mut SessionSnapshot,
        status: TurnStatus,
        started_at: Option<u64>,
        settled_at: Option<u64>,
    ) -> TurnId {
        let id = TurnId::new();
        snap.turns.push(Turn {
            id,
            prompt_id: None,
            compaction_requested: None,
            agent: None,
            status,
            started_at: started_at.map(SessionTimestamp),
            settled_at: settled_at.map(SessionTimestamp),
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        });
        id
    }

    fn push_fc(
        snap: &mut SessionSnapshot,
        turn_id: TurnId,
        status: ActivityStatus,
        changes: Vec<FileChange>,
        diff_summary: Option<FileChangeDiffSummary>,
    ) -> ActivityId {
        let id = ActivityId::new();
        snap.activities.push(Activity::FileChange {
            id,
            turn_id,
            status,
            changes,
            diff_summary,
        });
        snap.transcript
            .push(TranscriptItem::Activity { activity_id: id });
        id
    }

    #[test]
    fn only_completed_file_changes_count_and_unknown_changes_are_skipped() {
        let mut s = snap();
        let turn = add_turn(&mut s, TurnStatus::Active, Some(1_000), None);
        let kept = |p: &str| {
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix(p), 3, 1)],
            })
        };
        push_fc(
            &mut s,
            turn,
            ActivityStatus::Active,
            vec![FileChange::Update {
                path: posix("src/active.rs"),
                moved_to: None,
            }],
            kept("src/active.rs"),
        );
        push_fc(
            &mut s,
            turn,
            ActivityStatus::Failed,
            vec![FileChange::Update {
                path: posix("src/failed.rs"),
                moved_to: None,
            }],
            kept("src/failed.rs"),
        );
        push_fc(
            &mut s,
            turn,
            ActivityStatus::Interrupted,
            vec![FileChange::Update {
                path: posix("src/stopped.rs"),
                moved_to: None,
            }],
            kept("src/stopped.rs"),
        );
        push_fc(
            &mut s,
            turn,
            ActivityStatus::Unknown,
            vec![FileChange::Update {
                path: posix("src/unknown_status.rs"),
                moved_to: None,
            }],
            kept("src/unknown_status.rs"),
        );
        push_fc(
            &mut s,
            turn,
            ActivityStatus::Completed,
            vec![FileChange::Unknown],
            None,
        );
        let made = push_fc(
            &mut s,
            turn,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: posix("src/kept.rs"),
                moved_to: None,
            }],
            kept("src/kept.rs"),
        );

        let files = derive_changed_files(&s, |_| false);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_name, "kept.rs");
        assert_eq!(files[0].directory, "src");
        assert_eq!(files[0].latest_activity_id(), made);
    }

    #[test]
    fn counts_are_summed_across_made_changes_and_entries_reorder_to_top() {
        let mut s = snap();
        let t1 = add_turn(&mut s, TurnStatus::Completed, Some(1_000), Some(60_000));
        let t2 = add_turn(&mut s, TurnStatus::Completed, Some(65_000), Some(180_000));

        let a1 = push_fc(
            &mut s,
            t1,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: posix("src/a.rs"),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix("src/a.rs"), 1, 1)],
            }),
        );
        let b1 = push_fc(
            &mut s,
            t1,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: posix("src/b.rs"),
                moved_to: None,
            }],
            None,
        );

        let before = derive_changed_files(&s, |_| false);
        assert_eq!(
            before
                .iter()
                .map(|f| f.file_name.as_str())
                .collect::<Vec<_>>(),
            ["b.rs", "a.rs"]
        );
        assert_eq!(before[0].counts, None);
        assert!(
            !before[0].can_open,
            "no diff kept means entry does not open"
        );

        // Second edit to a.rs: while Active it does not reorder or add counts.
        let a2 = push_fc(
            &mut s,
            t2,
            ActivityStatus::Active,
            vec![FileChange::Update {
                path: posix("src/a.rs"),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix("src/a.rs"), 1, 1)],
            }),
        );
        let while_active = derive_changed_files(&s, |_| false);
        assert_eq!(
            while_active
                .iter()
                .map(|f| f.file_name.as_str())
                .collect::<Vec<_>>(),
            ["b.rs", "a.rs"]
        );
        assert_eq!(
            while_active[1].counts,
            Some(LineCounts {
                added: 1,
                removed: 1
            })
        );

        // Once completed, a.rs moves to top and sums +2 -2 (not net 0).
        if let Activity::FileChange { status, .. } = s.activities.last_mut().unwrap() {
            *status = ActivityStatus::Completed;
        }
        let after = derive_changed_files(&s, |_| false);
        assert_eq!(
            after
                .iter()
                .map(|f| f.file_name.as_str())
                .collect::<Vec<_>>(),
            ["a.rs", "b.rs"]
        );
        assert_eq!(
            after[0].counts,
            Some(LineCounts {
                added: 2,
                removed: 2
            })
        );
        assert_eq!(
            after[0]
                .history
                .iter()
                .map(|h| h.activity_id)
                .collect::<Vec<_>>(),
            [a2, a1],
            "history is newest first"
        );
        assert_eq!(
            after[0].history[0].timestamp,
            Some(SessionTimestamp(180_000))
        );
        assert_eq!(
            after[0].history[1].timestamp,
            Some(SessionTimestamp(60_000))
        );
        assert_eq!(after[1].latest_activity_id(), b1);
    }

    #[test]
    fn created_deleted_and_renamed_marks_and_continuity_match_spec() {
        let mut s = snap();
        let t = add_turn(&mut s, TurnStatus::Completed, Some(1_000), Some(10_000));

        // 1. Created then edited -> stays Added.
        push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Add {
                path: posix("src/created.rs"),
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix("src/created.rs"), 10, 0)],
            }),
        );
        push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: posix("src/created.rs"),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix("src/created.rs"), 2, 1)],
            }),
        );

        // 2. Created then deleted -> marked Deleted.
        push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Add {
                path: posix("src/ephemeral.rs"),
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix("src/ephemeral.rs"), 5, 0)],
            }),
        );
        push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Delete {
                path: posix("src/ephemeral.rs"),
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix("src/ephemeral.rs"), 0, 5)],
            }),
        );

        // 3. Edited then renamed -> one entry under new path keeping earlier counts and history.
        let edit_old = push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: posix("src/old.rs"),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix("src/old.rs"), 4, 2)],
            }),
        );
        let rename = push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: posix("src/old.rs"),
                moved_to: Some(posix("src/moved/new.rs")),
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix("src/old.rs"), 1, 0)],
            }),
        );

        // 4. Existing file deleted then re-created -> not marked Added or Deleted.
        push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Delete {
                path: posix("Cargo.toml"),
            }],
            None,
        );
        push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Add {
                path: posix("Cargo.toml"),
            }],
            None,
        );

        let files = derive_changed_files(&s, |_| false);
        assert_eq!(files.len(), 4);

        let cargo = files.iter().find(|f| f.file_name == "Cargo.toml").unwrap();
        assert_eq!(cargo.directory, "");
        assert_eq!(cargo.mark, None);

        let renamed = files.iter().find(|f| f.file_name == "new.rs").unwrap();
        assert_eq!(renamed.directory, "src/moved");
        assert_eq!(renamed.mark, None);
        assert_eq!(
            renamed.counts,
            Some(LineCounts {
                added: 5,
                removed: 2
            })
        );
        assert_eq!(
            renamed
                .history
                .iter()
                .map(|h| (h.activity_id, h.action()))
                .collect::<Vec<_>>(),
            [(rename, "Renamed"), (edit_old, "Edited")]
        );
        assert_eq!(renamed.history[0].path_in_activity, posix("src/old.rs"));
        assert_eq!(
            renamed.history[0].moved_to.as_deref(),
            Some(posix("src/moved/new.rs").as_path())
        );

        let ephemeral = files
            .iter()
            .find(|f| f.file_name == "ephemeral.rs")
            .unwrap();
        assert_eq!(ephemeral.mark, Some(FileChangeMark::Deleted));
        assert!(ephemeral.spoken().contains("deleted"));

        let created = files.iter().find(|f| f.file_name == "created.rs").unwrap();
        assert_eq!(created.mark, Some(FileChangeMark::Added));
        assert_eq!(
            created.counts,
            Some(LineCounts {
                added: 12,
                removed: 1
            })
        );
        assert!(created.spoken().contains("added"));
    }

    #[test]
    fn cross_platform_path_splitting_handles_posix_and_windows_paths() {
        let posix_ws = Path::new("/work/shaman");
        assert_eq!(
            split_display_path(Path::new("/work/shaman/src/aside.rs"), posix_ws),
            ("src/aside.rs".into(), "aside.rs".into(), "src".into())
        );
        assert_eq!(
            split_display_path(Path::new("/work/shaman/Cargo.toml"), posix_ws),
            ("Cargo.toml".into(), "Cargo.toml".into(), "".into())
        );
        assert_eq!(
            split_display_path(Path::new("/etc/hosts"), posix_ws),
            ("/etc/hosts".into(), "hosts".into(), "/etc".into())
        );
        assert_eq!(
            split_display_path(Path::new("/hosts"), posix_ws),
            ("/hosts".into(), "hosts".into(), "/".into())
        );
        assert_eq!(
            split_display_path(Path::new(r"/work/shaman/odd\name.rs"), posix_ws),
            (r"odd\name.rs".into(), r"odd\name.rs".into(), "".into())
        );

        let win_ws = Path::new(r"C:\work\shaman");
        assert_eq!(
            split_display_path(Path::new(r"C:\work\shaman\src\aside.rs"), win_ws),
            (r"src\aside.rs".into(), "aside.rs".into(), "src".into())
        );
        assert_eq!(
            split_display_path(Path::new(r"C:\work\shaman\Cargo.toml"), win_ws),
            ("Cargo.toml".into(), "Cargo.toml".into(), "".into())
        );
        assert_eq!(
            split_display_path(Path::new(r"D:\other\dir\file.rs"), win_ws),
            (
                r"D:\other\dir\file.rs".into(),
                "file.rs".into(),
                r"D:\other\dir".into()
            )
        );
        assert_eq!(
            split_display_path(Path::new(r"D:\file.rs"), win_ws),
            (r"D:\file.rs".into(), "file.rs".into(), r"D:\".into())
        );
    }

    #[test]
    fn too_large_entries_can_open_and_pre_route_empty_entries_cannot() {
        let mut s = snap();
        let t = add_turn(&mut s, TurnStatus::Completed, Some(1_000), Some(10_000));
        let large_id = push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: posix("src/big.rs"),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::not_kept_because(
                    posix("src/big.rs"),
                    500,
                    10,
                    DiffNotKept::TooLarge,
                )],
            }),
        );
        let old_remote_id = push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: posix("src/old.rs"),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(posix("src/old.rs"), 2, 1)],
            }),
        );

        let files = derive_changed_files(&s, |id| id == old_remote_id);
        let big = files.iter().find(|f| f.file_name == "big.rs").unwrap();
        let old = files.iter().find(|f| f.file_name == "old.rs").unwrap();
        assert_eq!(big.latest_activity_id(), large_id);
        assert!(big.can_open, "TooLarge opens on 'Too large to show'");
        assert!(!old.can_open, "pre-route empty answer does not open");
    }

    #[test]
    fn windows_workspace_derives_relative_directories_and_renames() {
        let mut s = snap();
        s.session.execution_directory.path = PathBuf::from(r"C:\work\shaman");
        let t = add_turn(&mut s, TurnStatus::Completed, Some(1_000), Some(10_000));
        push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: PathBuf::from(r"C:\work\shaman\src\old.rs"),
                moved_to: None,
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(
                    PathBuf::from(r"C:\work\shaman\src\old.rs"),
                    3,
                    1,
                )],
            }),
        );
        push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Update {
                path: PathBuf::from(r"C:\work\shaman\src\old.rs"),
                moved_to: Some(PathBuf::from(r"C:\work\shaman\src\nested\new.rs")),
            }],
            Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(
                    PathBuf::from(r"C:\work\shaman\src\nested\new.rs"),
                    2,
                    0,
                )],
            }),
        );
        push_fc(
            &mut s,
            t,
            ActivityStatus::Completed,
            vec![FileChange::Add {
                path: PathBuf::from(r"C:\work\shaman\Cargo.toml"),
            }],
            None,
        );

        let files = derive_changed_files(&s, |_| false);
        assert_eq!(files.len(), 2);
        let cargo = files.iter().find(|f| f.file_name == "Cargo.toml").unwrap();
        assert_eq!(cargo.directory, "");
        assert_eq!(cargo.mark, Some(FileChangeMark::Added));
        let renamed = files.iter().find(|f| f.file_name == "new.rs").unwrap();
        assert_eq!(renamed.directory, r"src\nested");
        assert_eq!(
            renamed.counts,
            Some(LineCounts {
                added: 5,
                removed: 1,
            })
        );
    }
}

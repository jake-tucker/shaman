//! A File Change's diffs: what its Activity says of each file's, and the
//! diffs themselves, which a Client asks for by the File Change's id
//! (ADR-0085).
//!
//! The Server keeps one diff a file beside the Activity, never in it, so a
//! Client handed a whole Transcript carries none of them. The Activity
//! carries only its [`FileChangeDiffSummary`], what a closed row needs: for
//! each file, whether its diff was kept and the lines it added and removed,
//! under a revision that moves each time the diffs kept change, so a Client
//! holding some knows to ask again.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{ActivityId, SessionId};

/// Where a Server's Session API answers the diffs of one File Change.
pub const FILE_CHANGE_DIFFS_PATH: &str = "/v1/sessions/{session_id}/activities/{activity_id}/diffs";

/// [`FILE_CHANGE_DIFFS_PATH`] for one File Change of one Session.
pub fn file_change_diffs_path(session_id: SessionId, activity_id: ActivityId) -> String {
    FILE_CHANGE_DIFFS_PATH
        .replace("{session_id}", &session_id.to_string())
        .replace("{activity_id}", &activity_id.to_string())
}

/// What a File Change's Activity says of the diffs the Server keeps for it.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileChangeDiffSummary {
    /// Moves each time what the Server keeps of the File Change's diffs
    /// changes: from the diff proposed to the one made, say. The diffs a
    /// Client was answered name the revision they are of.
    pub revision: u32,
    /// Each file its Provider reported a diff for, in the order it reported
    /// them. A file it reported none for is absent.
    pub files: Vec<FileDiffSummary>,
}

impl FileChangeDiffSummary {
    /// What the Activity says of the file at `path`, where it says anything.
    pub fn file(&self, path: &std::path::Path) -> Option<&FileDiffSummary> {
        self.files.iter().find(|file| file.path == path)
    }
}

/// What a File Change's Activity says of one file's diff.
///
/// It is built only as one of the three things it may say: a diff kept, a
/// diff not kept, or a diff not kept for a reason a reader is told. A reason
/// stands only where no diff was kept, and a reader takes [`Self::kept`]
/// first, so a summary read off the wire saying both is read as kept.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileDiffSummary {
    /// The file, as the File Change's own list of changes names it: for one
    /// it moved, where it moved from.
    path: PathBuf,
    /// Whether the Server kept the file's diff: what every reader can read,
    /// however old, and read before [`Self::not_kept`].
    kept: bool,
    /// How many lines the diff added.
    added: u32,
    /// How many lines the diff removed.
    removed: u32,
    /// Why the diff was not kept, where a reader is to be told; it stands
    /// only where `kept` is false. Absent for a diff kept, and for one the
    /// file has its counts without, which shows nothing in its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_kept: Option<DiffNotKept>,
}

impl FileDiffSummary {
    /// A file whose diff the Server kept.
    pub fn kept(path: impl Into<PathBuf>, added: u32, removed: u32) -> Self {
        Self {
            path: path.into(),
            kept: true,
            added,
            removed,
            not_kept: None,
        }
    }

    /// A file with its counts and no diff kept, and nothing shown in its
    /// diff's place.
    pub fn not_kept(path: impl Into<PathBuf>, added: u32, removed: u32) -> Self {
        Self {
            kept: false,
            ..Self::kept(path, added, removed)
        }
    }

    /// A file with its counts and no diff kept, for `reason`, which its
    /// place reads.
    pub fn not_kept_because(
        path: impl Into<PathBuf>,
        added: u32,
        removed: u32,
        reason: DiffNotKept,
    ) -> Self {
        Self {
            not_kept: Some(reason),
            ..Self::not_kept(path, added, removed)
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Whether the Server kept the file's diff.
    pub fn is_kept(&self) -> bool {
        self.kept
    }

    pub fn added(&self) -> u32 {
        self.added
    }

    pub fn removed(&self) -> u32 {
        self.removed
    }

    /// Why no diff was kept, where a reader is to be told: never for a diff
    /// kept, whatever a summary read off the wire says.
    pub fn reason_not_kept(&self) -> Option<DiffNotKept> {
        self.not_kept.filter(|_| !self.kept)
    }
}

/// Why a file of a File Change has its counts and no diff kept.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DiffNotKept {
    /// The diff was too large to keep: past what one file may keep, or past
    /// what was left of what its File Change may keep. Its place reads that
    /// it is too large to show.
    TooLarge,
    /// A reason this build does not know, from a side newer than it: the
    /// file shows its counts and nothing in its diff's place.
    #[serde(other)]
    Unknown,
}

/// The diffs the Server keeps for one File Change, as its route answers
/// them. A File Change it keeps none for — one recorded before diffs were,
/// one its Provider said nothing of, one whose every diff was too large, or
/// no File Change at all — is answered with none, and so is a Client asking
/// a Server from before the route.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileChangeDiffs {
    /// The revision of the File Change's diffs these are, as its
    /// [`FileChangeDiffSummary`] names it; nothing where there are none.
    #[serde(default)]
    pub revision: u32,
    /// Each kept diff, in the order the summary lists its file.
    #[serde(default)]
    pub files: Vec<FileDiff>,
}

/// One file's kept diff.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileDiff {
    /// The file, as the summary's [`FileDiffSummary::path`] names it.
    pub path: PathBuf,
    /// The diff as one unified patch: a header the Server writes the same
    /// whichever Provider reported it — `--- a/` and the path, or
    /// `--- /dev/null` for a created file, then `+++ b/` and the path it
    /// stands at after, or `+++ /dev/null` for a deleted one, each path
    /// written with `/` between its parts — and then the hunks as the
    /// Provider gave them, with the context it gave.
    pub patch: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_built_says_one_of_three_things_and_a_reason_stands_only_where_none_was_kept() {
        let kept = FileDiffSummary::kept("a.rs", 2, 1);
        assert!(kept.is_kept());
        assert_eq!(kept.reason_not_kept(), None);
        let plain = FileDiffSummary::not_kept("b.rs", 2, 1);
        assert!(!plain.is_kept());
        assert_eq!(plain.reason_not_kept(), None);
        let large = FileDiffSummary::not_kept_because("c.rs", 2, 1, DiffNotKept::TooLarge);
        assert!(!large.is_kept());
        assert_eq!(large.reason_not_kept(), Some(DiffNotKept::TooLarge));
        assert_eq!((large.added(), large.removed()), (2, 1));

        // A summary saying both, as no Server builds one, reads as kept.
        let both: FileDiffSummary = serde_json::from_value(serde_json::json!({
            "path": "d.rs", "kept": true, "added": 1, "removed": 0, "not_kept": "too_large",
        }))
        .unwrap();
        assert!(both.is_kept());
        assert_eq!(both.reason_not_kept(), None);
        // A reason this build does not know still leaves no diff kept.
        let newer: FileDiffSummary = serde_json::from_value(serde_json::json!({
            "path": "e.rs", "kept": false, "added": 1, "removed": 0, "not_kept": "cut_short",
        }))
        .unwrap();
        assert!(!newer.is_kept());
        assert_eq!(newer.reason_not_kept(), Some(DiffNotKept::Unknown));
    }
}

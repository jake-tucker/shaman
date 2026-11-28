//! A File Change's diffs: what its Activity says of each file's, and the
//! patches a Client asks for by the File Change's id (ADR-0085).
//!
//! The Server keeps one unified patch a file beside the Activity, never in it,
//! so a Client handed a whole Transcript carries none of them. The Activity
//! carries only what a closed row needs: for each file, whether its patch was
//! kept and the lines it added and removed, under a revision that moves each
//! time the patches kept change, so a Client holding some knows to ask again.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{ActivityId, SessionId};

/// Where a Server's Session API answers the patches of one File Change.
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
pub struct FileChangeDiffs {
    /// Moves each time what the Server keeps of the File Change's diffs
    /// changes: from the one proposed to the one made, say. The patches a
    /// Client was answered name the revision they are of.
    pub revision: u32,
    /// Each file its Provider reported a diff for, in the order it reported
    /// them. A file it reported none for is absent.
    pub files: Vec<FileDiffSummary>,
}

impl FileChangeDiffs {
    /// What the Activity says of the file at `path`, where it says anything.
    pub fn file(&self, path: &std::path::Path) -> Option<&FileDiffSummary> {
        self.files.iter().find(|file| file.path == path)
    }
}

/// What a File Change's Activity says of one file's diff.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileDiffSummary {
    /// The file, as the File Change's own list of changes names it: for one
    /// it moved, where it moved from.
    pub path: PathBuf,
    /// Whether the Server kept the file's patch. One too large to keep is
    /// not, and keeps its counts.
    pub kept: bool,
    /// How many lines the patch added.
    pub added: u32,
    /// How many lines the patch removed.
    pub removed: u32,
}

/// The patches the Server keeps for one File Change, as its route answers
/// them. A File Change it keeps none for — one recorded before diffs were,
/// one its Provider said nothing of, one whose every patch was too large, or
/// no File Change at all — is answered with none, and so is a Client asking
/// a Server from before the route.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileChangePatches {
    /// The revision of the File Change's diffs these are, as its Activity
    /// names it; nothing where there are none.
    #[serde(default)]
    pub revision: u32,
    /// Each kept patch, in the order the Activity lists its file.
    #[serde(default)]
    pub files: Vec<FilePatch>,
}

/// One file's kept patch.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FilePatch {
    /// The file, as the Activity's [`FileDiffSummary::path`] names it.
    pub path: PathBuf,
    /// The file's change as unified diff text: a header the Server writes
    /// the same whichever Provider reported it — `--- a/` and the path, or
    /// `--- /dev/null` for a created file, then `+++ b/` and the path it
    /// stands at after, or `+++ /dev/null` for a deleted one — and then the
    /// hunks as the Provider gave them, with the context it gave.
    pub patch: String,
}

//! Where the destination pickers conclude. The Worktree Selector, the Workspace
//! Picker and the Directory Browser each choose somewhere on the Landing's
//! Server; none of them decides what choosing it does. Each is opened for a
//! [`DestinationPurpose`] and answers the [`Destination`] the reader chose,
//! which the purpose then acts on, so a picker opened for another purpose draws
//! and behaves as it always does and only concludes differently.

use shaman_protocol::{SessionReference, Workspace};

use crate::{
    directory_browser::ChosenDirectory, landing::LandedBy, worktree_picker::WorktreeChoice,
};

/// What a destination picker was opened for, which says what choosing in it
/// does. A picker hands its own to any picker a row of it opens, so the chain
/// concludes as the first would have. There is no default: every opening names
/// its purpose, and a closed picker holds none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DestinationPurpose {
    /// Opens the Landing where the reader chose, so the next Session begins
    /// there: chosen for itself, or to begin from an issue in.
    Landing(LandedBy),
    /// Moves `session` where the reader chose. It names the Session it was
    /// opened on, whose Server every picker in the chain reads and the Move
    /// goes to, and nothing of the Client's own location moves until the
    /// Session does.
    Move { session: SessionReference },
}

impl DestinationPurpose {
    pub const fn is_move(&self) -> bool {
        matches!(self, Self::Move { .. })
    }

    /// Re-keys the Session origin when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if let Self::Move { session } = self {
            renames.apply_reference(session);
        }
    }
}

/// Where the reader chose to go, as the picker they chose it in names it.
#[derive(Clone, Debug)]
pub enum Destination {
    /// A Worktree of the Repository the Worktree Selector read, or a new one
    /// Shaman is to make. The one the reader already stands in is chosen like
    /// any other, and the purpose decides it has nowhere to go.
    Worktree(WorktreeChoice),
    /// A Workspace chosen in the Workspace Picker, which its Server resolves
    /// to a directory within it.
    Workspace(Workspace),
    /// A directory chosen in the Directory Browser, whichever Workspace holds
    /// it.
    Directory(ChosenDirectory),
}

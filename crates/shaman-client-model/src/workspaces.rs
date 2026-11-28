//! What names a Client's asks about Workspaces, so each answer reaches what
//! asked for it: the Workspace Picker's listing, and which surface a
//! resolution of where the Client works answers.

use shaman_protocol::Outlook;

/// The Workspace Picker's request for the Workspaces its Outlook's Server
/// lists from its Workspace Registry. Each opening of the picker numbers a
/// new one, so only the reply to the latest lands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceListRequest {
    id: u64,
    outlook: Outlook,
}

impl WorkspaceListRequest {
    /// The `id`th listing asked of `outlook`'s Server.
    pub const fn new(id: u64, outlook: Outlook) -> Self {
        Self { id, outlook }
    }

    pub fn outlook(&self) -> &Outlook {
        &self.outlook
    }
}

/// Which surface a Workspace resolution answers. Each surface's latest
/// resolution alone is answered.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WorkspaceResolutionSurface {
    WorktreeList,
    WorktreeSelection,
    Outlook,
    /// A Workspace chosen in the Workspace Picker, or a directory chosen in
    /// the Directory Browser, whose Landing the reader already stands on
    /// while its Server answers.
    WorkspacePicker,
    /// `/sidekick`, which opens the Landing in the Sidekick Workspace once
    /// the Outlook's Server has answered with it.
    Sidekick,
    /// Where the open Session now works after it Moved, which the Client's
    /// current Workspace follows once the Session's Server has resolved it.
    Move,
    /// The open Session's Repository, read for the Move picker to list. Nothing
    /// of the Client's own location adopts the answer.
    MovePicker,
    /// A Workspace chosen to Move the open Session to, whose Server says where
    /// in it that is, or a bare Repository chosen in the Directory Browser. The
    /// picker that chose stands while it answers, holding the purpose the
    /// answer concludes by.
    MoveWorkspace,
}

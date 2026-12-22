//! What names a Client's asks about Workspaces, so each answer reaches what
//! asked for it: the Workspace Picker's listing, and which surface a
//! resolution of where the Client works answers.

use shaman_protocol::Origin;

/// The Workspace Picker's request for the Workspaces its Server lists from its
/// Workspace Registry. Each opening of the picker numbers a new one, so only
/// the reply to the latest lands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceListRequest {
    id: u64,
    origin: Origin,
}

impl WorkspaceListRequest {
    /// The `id`th listing asked of `origin`'s Server.
    pub const fn new(id: u64, origin: Origin) -> Self {
        Self { id, origin }
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }
}

/// Which surface a Workspace resolution answers. Each surface's latest
/// resolution alone is answered.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WorkspaceResolutionSurface {
    WorktreeList,
    WorktreeSelection,
    Landing,
    /// A Workspace chosen in the Workspace Picker, or a directory chosen in
    /// the Directory Browser, whose Landing the reader already stands on
    /// while its Server answers.
    WorkspacePicker,
    /// `/sidekick`, which opens the Landing in the Sidekick Workspace once the
    /// Landing's Server has answered with it.
    Sidekick,
    /// The open Session's Repository, read for the Move picker to list. Nothing
    /// of the Client's own location adopts the answer.
    MovePicker,
    /// A Workspace chosen to Move the open Session to, whose Server says where
    /// in it that is, or a bare Repository chosen in the Directory Browser. The
    /// picker that chose stands while it answers, holding the purpose the
    /// answer concludes by.
    MoveWorkspace,
}

/// What may let go of a resolution still on its way, whose late answer then
/// moves nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LettingGo {
    /// A later resolution asked for, for this surface.
    AskedAfter(WorkspaceResolutionSurface),
    /// The Landing moved to another Server.
    LandingMoved,
    /// The view was left for another Session, or a Session for the Landing.
    RouteLeft,
    /// `/new`, asked for on the Landing itself.
    BegunAnew,
}

impl WorkspaceResolutionSurface {
    /// Whether it says where the open Session might Move, and so nothing of
    /// where the Landing stands.
    pub const fn moves_a_session(self) -> bool {
        matches!(self, Self::MovePicker | Self::MoveWorkspace)
    }

    /// Whether it answers the reader's own choice of where to begin, which once
    /// answered stands in place of where the Landing opened.
    pub const fn chooses_where_to_begin(self) -> bool {
        matches!(
            self,
            Self::WorkspacePicker | Self::WorktreeSelection | Self::Sidekick
        )
    }

    /// Whether `by` lets go of this surface's resolution where it is still on
    /// its way.
    ///
    /// A choice of where to begin gives way to whatever is asked of the
    /// Landing after it, and to beginning anew there. Opening a Session leaves
    /// it, being the Landing's, but for `/sidekick`, which would carry the
    /// reader out of that Session as it is answered. Where the Landing opened,
    /// which nobody chose, gives way only as a choice is answered: one refused
    /// leaves the Landing standing there.
    pub const fn let_go_by(self, by: LettingGo) -> bool {
        match by {
            LettingGo::AskedAfter(later) => {
                !later.moves_a_session() && self.chooses_where_to_begin()
            }
            LettingGo::LandingMoved => !self.moves_a_session(),
            LettingGo::RouteLeft => self.moves_a_session() || matches!(self, Self::Sidekick),
            LettingGo::BegunAnew => self.moves_a_session() || self.chooses_where_to_begin(),
        }
    }
}

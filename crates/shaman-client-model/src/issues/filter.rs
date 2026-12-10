//! What the inbox shows: the filter its trackers are searched by, kept in
//! the wire's own terms so a Saved View holds exactly it; the Workspaces
//! left out; the Origin read; and the views — the built-in presets no Server
//! keeps, and the Saved Views this machine's Server does.

use std::collections::BTreeSet;

use shaman_protocol::{
    HiddenWorkspace, IssueFilter, IssueListRequest, IssueListSort, IssueListState, IssueSavedView,
    IssueSavedViewInput, Outlook, WorkspaceId,
};

/// The viewer, as a filter names them.
const ME: &str = "@me";

/// How the viewer takes part in the issues shown.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Involvement {
    #[default]
    Everyone,
    AssignedToMe,
    CreatedByMe,
    MentioningMe,
}

impl Involvement {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Everyone => "Everyone",
            Self::AssignedToMe => "Assigned to me",
            Self::CreatedByMe => "Created by me",
            Self::MentioningMe => "Mentioning me",
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::Everyone => Self::AssignedToMe,
            Self::AssignedToMe => Self::CreatedByMe,
            Self::CreatedByMe => Self::MentioningMe,
            Self::MentioningMe => Self::Everyone,
        }
    }
}

/// Which Servers' issues the inbox shows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum OriginScope {
    #[default]
    Everywhere,
    One(Outlook),
}

impl OriginScope {
    pub fn label(&self) -> String {
        match self {
            Self::Everywhere => "Everywhere".to_owned(),
            Self::One(Outlook::Local) => super::THIS_MACHINE.to_owned(),
            Self::One(Outlook::Remote(name)) => name.clone(),
        }
    }

    pub fn includes(&self, origin: &Outlook) -> bool {
        match self {
            Self::Everywhere => true,
            Self::One(one) => one == origin,
        }
    }

    /// The scope after this one, around every Server of `origins`.
    pub(super) fn next(&self, origins: &[Outlook]) -> Self {
        let next = match self {
            Self::Everywhere => origins.first(),
            Self::One(one) => origins
                .iter()
                .position(|origin| origin == one)
                .and_then(|at| origins.get(at + 1)),
        };
        next.map_or(Self::Everywhere, |origin| Self::One(origin.clone()))
    }
}

/// The filter the inbox shows, and the Workspaces it leaves out.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InboxFilter {
    pub wire: IssueFilter,
    /// The Workspaces left out, by the Server each lives on: one added later
    /// shows.
    pub hide_workspaces: BTreeSet<(Outlook, WorkspaceId)>,
}

impl InboxFilter {
    pub fn involvement(&self) -> Involvement {
        let me = |named: &Option<String>| named.as_deref() == Some(ME);
        if me(&self.wire.assignee) {
            Involvement::AssignedToMe
        } else if me(&self.wire.author) {
            Involvement::CreatedByMe
        } else if me(&self.wire.mentions) {
            Involvement::MentioningMe
        } else {
            Involvement::Everyone
        }
    }

    pub fn set_involvement(&mut self, involvement: Involvement) {
        for named in [
            &mut self.wire.assignee,
            &mut self.wire.author,
            &mut self.wire.mentions,
        ] {
            named.take_if(|named| named == ME);
        }
        let named = match involvement {
            Involvement::Everyone => return,
            Involvement::AssignedToMe => &mut self.wire.assignee,
            Involvement::CreatedByMe => &mut self.wire.author,
            Involvement::MentioningMe => &mut self.wire.mentions,
        };
        *named = Some(ME.to_owned());
    }

    pub(super) fn cycle_involvement(&mut self) {
        self.set_involvement(self.involvement().next());
    }

    pub const fn state_label(&self) -> &'static str {
        match self.wire.state {
            IssueListState::Open => "Open",
            IssueListState::Closed => "Closed",
            IssueListState::All | IssueListState::Unknown => "All",
        }
    }

    pub(super) fn cycle_state(&mut self) {
        self.wire.state = match self.wire.state {
            IssueListState::Open => IssueListState::Closed,
            IssueListState::Closed => IssueListState::All,
            IssueListState::All | IssueListState::Unknown => IssueListState::Open,
        };
    }

    pub const fn sort_label(&self) -> &'static str {
        match self.wire.sort {
            IssueListSort::Updated | IssueListSort::Unknown => "Recently updated",
            IssueListSort::Created => "Newest",
        }
    }

    pub(super) fn cycle_sort(&mut self) {
        self.wire.sort = match self.wire.sort {
            IssueListSort::Updated | IssueListSort::Unknown => IssueListSort::Created,
            IssueListSort::Created => IssueListSort::Updated,
        };
    }

    /// The person issues are assigned to, where one other than the viewer is
    /// named.
    pub fn assignee(&self) -> Option<&str> {
        self.wire.assignee.as_deref().filter(|named| *named != ME)
    }

    /// Names whom issues are assigned to, or nobody where `login` is blank.
    /// Naming one other than the viewer leaves `Assigned to me`, the two
    /// being one thing to the tracker.
    pub(super) fn set_assignee(&mut self, login: &str) {
        let login = login.trim().trim_start_matches('@');
        if !login.is_empty() {
            self.wire.assignee = Some(if login.eq_ignore_ascii_case("me") {
                ME.to_owned()
            } else {
                login.to_owned()
            });
        } else if self.assignee().is_some() {
            self.wire.assignee = None;
        }
    }

    /// Names the labels issues carry, each parted from the next by a comma.
    pub(super) fn set_labels(&mut self, labels: &str) {
        self.wire.labels = labels
            .split(',')
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_owned)
            .collect();
    }

    /// How many of its filters narrow the inbox: the Workspaces left out
    /// count once, and the words searched for, which the search line shows,
    /// not at all.
    pub fn active(&self) -> usize {
        usize::from(self.wire.state != IssueListState::Open)
            + usize::from(self.involvement() != Involvement::Everyone)
            + usize::from(!self.wire.labels.is_empty())
            + usize::from(self.assignee().is_some())
            + usize::from(self.wire.sort == IssueListSort::Created)
            + usize::from(!self.hide_workspaces.is_empty())
    }

    /// What `origin`'s Server is asked, from the start of its listing.
    pub(super) fn request(&self, origin: &Outlook) -> IssueListRequest {
        IssueListRequest {
            hide_workspaces: self
                .hide_workspaces
                .iter()
                .filter(|(hidden, _)| hidden == origin)
                .map(|(_, workspace)| workspace.clone())
                .collect(),
            filter: self.wire.clone(),
            ..IssueListRequest::default()
        }
    }

    /// What a Saved View named `name` keeps of it.
    pub(super) fn as_view(&self, name: &str) -> IssueSavedViewInput {
        IssueSavedViewInput {
            name: name.to_owned(),
            filter: self.wire.clone(),
            hide_workspaces: self
                .hide_workspaces
                .iter()
                .map(|(origin, workspace)| HiddenWorkspace {
                    origin: origin.remote_name().map(str::to_owned),
                    workspace_id: workspace.clone(),
                })
                .collect(),
        }
    }

    /// The filter `view` keeps.
    pub(super) fn of_view(view: &IssueSavedView) -> Self {
        Self {
            wire: view.filter.clone(),
            hide_workspaces: view
                .hide_workspaces
                .iter()
                .map(|hidden| {
                    (
                        hidden
                            .origin
                            .clone()
                            .map_or(Outlook::Local, Outlook::Remote),
                        hidden.workspace_id.clone(),
                    )
                })
                .collect(),
        }
    }
}

/// One filter set to a value outright, as a Client whose controls show every
/// value sets it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FilterChoice {
    State(IssueListState),
    Involvement(Involvement),
    Sort(IssueListSort),
    /// The labels an issue carries, parted by commas.
    Labels(String),
    /// Whom issues are assigned to, or nobody where blank.
    Assignee(String),
    /// Whether one Workspace's issues are shown.
    Workspace {
        origin: Outlook,
        id: WorkspaceId,
        shown: bool,
    },
}

impl InboxFilter {
    pub(super) fn choose(&mut self, choice: FilterChoice) {
        match choice {
            FilterChoice::State(state) => self.wire.state = state,
            FilterChoice::Involvement(involvement) => self.set_involvement(involvement),
            FilterChoice::Sort(sort) => self.wire.sort = sort,
            FilterChoice::Labels(labels) => self.set_labels(&labels),
            FilterChoice::Assignee(login) => self.set_assignee(&login),
            FilterChoice::Workspace { origin, id, shown } => {
                if shown {
                    self.hide_workspaces.remove(&(origin, id));
                } else {
                    self.hide_workspaces.insert((origin, id));
                }
            }
        }
    }
}

/// A view every Client offers and no Server keeps.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Preset {
    #[default]
    AllOpen,
    AssignedToMe,
    CreatedByMe,
}

impl Preset {
    pub const ALL: [Self; 3] = [Self::AllOpen, Self::AssignedToMe, Self::CreatedByMe];

    pub const fn label(self) -> &'static str {
        match self {
            Self::AllOpen => "All open",
            Self::AssignedToMe => Involvement::AssignedToMe.label(),
            Self::CreatedByMe => Involvement::CreatedByMe.label(),
        }
    }

    pub(super) fn filter(self) -> InboxFilter {
        let mut filter = InboxFilter::default();
        filter.set_involvement(match self {
            Self::AllOpen => Involvement::Everyone,
            Self::AssignedToMe => Involvement::AssignedToMe,
            Self::CreatedByMe => Involvement::CreatedByMe,
        });
        filter
    }
}

/// A view, by what names it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ViewId {
    Preset(Preset),
    /// A Saved View, by its Server's identity for it.
    Saved(String),
}

impl Default for ViewId {
    fn default() -> Self {
        Self::Preset(Preset::default())
    }
}

/// One view, as it is offered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ViewReading {
    pub id: ViewId,
    pub name: String,
    /// Whether the inbox shows it.
    pub active: bool,
}

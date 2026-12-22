//! Which Workspace a Landing comes to stand in on a machine nobody said where
//! on (ADR-0129), as every Client finds it: the rule, which asks nothing and
//! knows no Client. Choosing a machine is choosing where a Session runs and
//! not which Workspace, so the Landing finds one there, in this order:
//!
//! 1. one Cloned from the URL of the one the Landing leaves
//!    ([`RepositoryAddress`]): the last chosen there where it is among them,
//!    or else the first its Server lists;
//! 2. the last chosen there;
//! 3. that of the Session most recently active there;
//! 4. none, until the reader chooses one.
//!
//! A Landing nobody moved leaves nothing, so it begins at the second.
//!
//! A Workspace its Server refuses is passed over for the next. Nothing is
//! decided before what it depends on is heard.

use std::{collections::HashSet, path::Path};

use shaman_protocol::{
    ExecutionDirectoryStatus, ResolvedWorkspace, Workspace, WorkspaceId, WorkspacePaths,
};

use crate::repository_address::RepositoryAddress;

/// The Landing finding where it stands on its machine.
#[derive(Clone, Debug)]
pub struct Finding {
    way: Way,
    /// What it waits on its Server to answer for.
    trying: Option<Trying>,
    /// The Workspaces its Server refused.
    passed_over: HashSet<WorkspaceId>,
    /// Whether it refused the directory the Client was launched in.
    launch_refused: bool,
    /// Whether it is over, nothing having been found, which only the reader's
    /// choice changes.
    pub(super) over: bool,
    /// Whether it asked for the Sessions there, which it does once: where
    /// they can't be read, a listing asked for since is what settles it.
    pub(super) asked_for_sessions: bool,
    /// Whether the reader was told that they can't be.
    pub(super) said_unread: bool,
}

/// How the Landing came to its machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Way {
    /// The reader chose the machine, the Landing leaving a Workspace Cloned
    /// from `leaving`.
    Chosen { leaving: Option<RepositoryAddress> },
    /// It stands there without the reader having moved it: on the machine it
    /// opens on, or on one it was sent to.
    Home,
    /// The Client was launched in the directory it already stands in.
    Launched,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Trying {
    /// A Workspace, and whether by a directory last worked in there, which
    /// may be gone without the Workspace being.
    Workspace { id: WorkspaceId, by_directory: bool },
    /// The directory the Client was launched in.
    LaunchedIn,
    /// Where the Landing already stands, or would on opening here.
    WhereItStands,
}

/// What a Client knows of a machine, as the Landing finds where to stand on
/// it.
#[derive(Clone, Debug)]
pub struct KnownMachine<'a> {
    /// Whether its Sessions, and so its Workspaces, may be read.
    pub reads: bool,
    /// Whether its directories may be.
    pub browses: bool,
    /// The Workspaces its Server lists, once it has.
    pub listed: Option<&'a [Workspace]>,
    /// The Workspace last chosen there.
    pub last_chosen: Option<LastChosen<'a>>,
    /// Those its Sessions work in, the most recently active first, once it
    /// has said.
    pub worked_in: Option<Vec<Workspace>>,
    /// How it spells its paths, once it has said.
    pub paths: Option<&'a WorkspacePaths>,
}

/// The Workspace last chosen on a machine, which its Server need not list.
#[derive(Clone, Copy, Debug)]
pub struct LastChosen<'a> {
    pub id: &'a WorkspaceId,
    pub path: &'a Path,
}

/// What the rule comes to with what is known so far.
#[derive(Clone, Debug)]
pub enum Found {
    /// It turns on something not heard yet.
    NotYet,
    /// Here, once its Server resolves it, or at once where the machine's
    /// directories may not be read.
    Workspace(Workspace),
    Nothing,
}

impl Finding {
    pub fn new(way: Way) -> Self {
        Self {
            way,
            trying: None,
            passed_over: HashSet::new(),
            launch_refused: false,
            over: false,
            asked_for_sessions: false,
            said_unread: false,
        }
    }

    /// The Repository the Landing left, where the reader moved it.
    pub fn leaving(&self) -> Option<&RepositoryAddress> {
        match &self.way {
            Way::Chosen { leaving } => leaving.as_ref(),
            Way::Home | Way::Launched => None,
        }
    }

    pub(crate) fn is_by(&self, way: &Way) -> bool {
        self.way == *way
    }

    pub(super) fn launch_refused(&self) -> bool {
        self.launch_refused
    }

    /// Finds it from the start, what its Server said until now standing no
    /// longer.
    pub fn begin_again(&mut self) {
        *self = Self::new(self.way.clone());
    }

    pub(super) fn try_out(&mut self, trying: Trying) {
        self.trying = Some(trying);
    }

    /// Waits on the machine's Server to resolve `workspace`, by its own
    /// directory.
    pub fn asking_about(&mut self, workspace: &Workspace) {
        self.try_out(Trying::Workspace {
            id: workspace.id.clone(),
            by_directory: false,
        });
    }

    /// Where the rule has the Landing stand on `machine`.
    pub fn find_on(&self, machine: &KnownMachine<'_>) -> Found {
        self.cloned_or_last_chosen(machine)
            .unwrap_or_else(|| self.last_worked_in(machine))
    }

    /// Whether the Landing may stand in the Workspace `id`, as `machine` is
    /// known.
    fn may_stand_in(&self, id: &WorkspaceId, machine: &KnownMachine<'_>) -> bool {
        !self.passed_over.contains(id)
            && !machine
                .listed
                .unwrap_or_default()
                .iter()
                .any(|listed| listed.id == *id && listed.unavailable.is_some())
    }

    /// The first two of the rule: `None` where neither names a Workspace.
    pub(super) fn cloned_or_last_chosen(&self, machine: &KnownMachine<'_>) -> Option<Found> {
        let last_chosen = machine
            .last_chosen
            .filter(|chosen| self.may_stand_in(chosen.id, machine));

        if let Some(leaving) = self.leaving()
            && machine.reads
        {
            let Some(listed) = machine.listed else {
                return Some(Found::NotYet);
            };
            let clones = || {
                listed.iter().filter(|listed| {
                    self.may_stand_in(&listed.id, machine)
                        && RepositoryAddress::of(listed).as_ref() == Some(leaving)
                })
            };
            let found = last_chosen
                .and_then(|chosen| clones().find(|listed| listed.id == *chosen.id))
                .or_else(|| clones().next());
            if let Some(found) = found {
                return Some(Found::Workspace(found.clone()));
            }
        }

        let chosen = last_chosen?;
        let known = machine
            .listed
            .unwrap_or_default()
            .iter()
            .find(|listed| listed.id == *chosen.id);
        if let Some(known) = known {
            return Some(Found::Workspace(known.clone()));
        }
        if machine.browses {
            return Some(Found::Workspace(Workspace {
                id: chosen.id.clone(),
                ..Workspace::directory(chosen.path.to_owned())
            }));
        }
        // It can be stood in only as it is listed.
        (machine.reads && machine.listed.is_none()).then_some(Found::NotYet)
    }

    /// The third of the rule, and what is left where it names none either.
    pub(super) fn last_worked_in(&self, machine: &KnownMachine<'_>) -> Found {
        if !machine.reads {
            return Found::Nothing;
        }
        let Some(worked_in) = &machine.worked_in else {
            return Found::NotYet;
        };
        worked_in
            .iter()
            .find(|worked| {
                self.may_stand_in(&worked.id, machine)
                    && !machine
                        .paths
                        .is_some_and(|paths| paths.is_sidekick_workspace(&worked.path))
            })
            .cloned()
            .map_or(Found::Nothing, Found::Workspace)
    }

    /// Takes its Server's answer to what it last asked about. `None` where it
    /// moves nothing: nothing is awaited, or what was asked about is passed
    /// over for the next. Otherwise where the Landing is to stand, or why it
    /// stays where it was, to be said.
    pub fn answer(
        &mut self,
        answer: Result<ResolvedWorkspace, String>,
    ) -> Option<Result<ResolvedWorkspace, String>> {
        let gone = match &answer {
            Ok(context) => matches!(
                context.execution_status,
                ExecutionDirectoryStatus::Unavailable { .. }
            ),
            Err(_) => true,
        };
        match self.trying.take()? {
            Trying::Workspace { id, by_directory } if gone && !(by_directory && answer.is_ok()) => {
                self.passed_over.insert(id);
                None
            }
            Trying::LaunchedIn if gone => {
                self.launch_refused = true;
                None
            }
            Trying::Workspace { .. } | Trying::LaunchedIn | Trying::WhereItStands => Some(answer),
        }
    }
}

/// The Repository `stood` is of, by its URL, as itself or as `listed`, what
/// its Server lists, says it: its Server may have read the URL only since the
/// Landing stood there.
pub fn repository_of(stood: &Workspace, listed: Option<&[Workspace]>) -> Option<RepositoryAddress> {
    RepositoryAddress::of(stood).or_else(|| {
        listed?
            .iter()
            .find(|listed| listed.id == stood.id)
            .and_then(RepositoryAddress::of)
    })
}

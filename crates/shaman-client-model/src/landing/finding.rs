//! Which Workspace the Landing comes to stand in on a machine nobody said
//! where on (ADR-0129). Choosing a machine is choosing where a Session runs
//! and not which Workspace, so the Landing finds one there, in this order:
//!
//! 1. one Cloned from the URL of the one the Landing leaves
//!    ([`RepositoryAddress`]): the last chosen there where it is among them,
//!    or else the first its Server lists;
//! 2. the last chosen there;
//! 3. that of the Session most recently active there;
//! 4. on this machine, that of the directory the Client was launched in,
//!    where it was in one;
//! 5. none, until the reader chooses one ([`CHOOSE_WORKSPACE`]).
//!
//! A Landing nobody moved leaves nothing, so it begins at the second: one
//! opening, and one sent to this machine as its Remote ended. Here it stands
//! where it stood, or opens where work last was, in place of the third.
//!
//! A Workspace its Server refuses is passed over for the next. Nothing is
//! decided before what it depends on is heard, nor while that Server is out of
//! reach, nor by an answer it failed to give, which is said, and the first place the Landing is stood in, found or chosen, ends
//! it: whatever is answered after that moves nothing.
//!
//! The rule is here. A Client asks for the next step after each thing it hears
//! ([`ClientModel::next_landing_step`]), carries it out, and hands back the
//! answer ([`ClientModel::take_resolution`]).
//!
//! [`CHOOSE_WORKSPACE`]: super::CHOOSE_WORKSPACE

use std::{collections::HashSet, path::PathBuf};

#[cfg(test)]
pub(crate) mod tests;

use shaman_protocol::{
    ExecutionDirectoryStatus, Origin, RecentWorkspaceRequest, ResolveWorkspaceRequest,
    ResolvedWorkspace, Workspace, WorkspaceId,
};

use crate::{
    client::ClientModel, repository_address::RepositoryAddress, submission::HeldSaid,
    workspaces::WorkspaceResolutionSurface,
};

/// The Landing finding where it stands on its machine.
#[derive(Clone, Debug)]
pub(crate) struct Finding {
    way: Way,
    /// What it waits on its Server to answer for.
    trying: Option<Trying>,
    /// The Workspaces its Server refused.
    passed_over: HashSet<WorkspaceId>,
    /// Whether it refused the directory the Client was launched in.
    launch_refused: bool,
    /// Whether it is over, nothing having been found, which only the reader's
    /// choice changes.
    over: bool,
    /// Whether it asked for the Sessions there, which it does once: where
    /// they can't be read, a listing asked for since is what settles it.
    asked_for_sessions: bool,
    /// Whether the reader was told that they can't be.
    said_unread: bool,
}

/// How the Landing came to its machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Way {
    /// The reader chose the machine, the Landing leaving a Workspace Cloned
    /// from `leaving`.
    Chosen { leaving: Option<RepositoryAddress> },
    /// It stands there without the reader having moved it: on the machine it
    /// opens on, or on this one, sent there.
    Home,
    /// The Client was launched in the directory it already stands in.
    Launched,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Trying {
    /// A Workspace, and whether by a directory last worked in there, which
    /// may be gone without the Workspace being.
    Workspace { id: WorkspaceId, by_directory: bool },
    /// The directory the Client was launched in.
    LaunchedIn,
    /// Where the Landing already stands, or would on opening here.
    WhereItStands,
}

/// What a Client is to do next for the Landing to come to stand somewhere.
#[derive(Clone, Debug)]
pub enum LandingStep {
    /// Ask the Landing's Server to resolve this, for
    /// [`WorkspaceResolutionSurface::Landing`].
    Resolve {
        request_id: u64,
        request: ResolveWorkspaceRequest,
    },
    /// Ask this machine's Server where work was last, for the same.
    Recent {
        request_id: u64,
        request: RecentWorkspaceRequest,
    },
    /// Stand the Landing here: its Server isn't to be asked.
    Stand(Box<ResolvedWorkspace>),
}

/// What the rule comes to with what is known so far.
enum Found {
    /// It turns on something not heard yet.
    NotYet,
    Workspace(Workspace),
    LaunchedIn(PathBuf),
    WhereItStands,
    Nothing,
}

impl Finding {
    pub(crate) fn new(way: Way) -> Self {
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

    pub(crate) fn leaving(&self) -> Option<&RepositoryAddress> {
        match &self.way {
            Way::Chosen { leaving } => leaving.as_ref(),
            Way::Home | Way::Launched => None,
        }
    }

    pub(crate) fn is_by(&self, way: &Way) -> bool {
        self.way == *way
    }

    /// Finds it from the start, what its Server said until now standing no
    /// longer.
    pub(crate) fn begin_again(&mut self) {
        *self = Self::new(self.way.clone());
    }
}

impl ClientModel {
    /// The Landing, launched in the directory it stands in, asks its Server
    /// about that directory.
    pub fn find_where_it_launched(&mut self) {
        self.landing.launched_in = self.landing.execution_directory.clone();
        self.landing.finding = Some(Finding::new(Way::Launched));
    }

    /// The Client has no directory of its own to begin in: the Landing opens
    /// on the machine last chosen, in the Workspace last chosen there. With
    /// none chosen on this machine it opens where work last was or, where
    /// nowhere worked in can be opened, in the directory it stands in
    /// meanwhile. It waits to be told what was chosen
    /// ([`ManagedEvent::LandingMemory`](crate::events::ManagedEvent::LandingMemory)).
    pub fn open_where_it_was_left(&mut self) {
        self.landing.opens_in = self.landing.execution_directory.clone();
        self.landing.finding = Some(Finding::new(Way::Home));
    }

    /// Whether the Landing is still to say where it stands, so nothing may be
    /// begun from it.
    pub fn landing_is_being_found(&self) -> bool {
        self.landing
            .finding
            .as_ref()
            .is_some_and(|finding| !finding.over && finding.way != Way::Launched)
    }

    /// Whether the Landing stands nowhere ([`is_nowhere`]) and is no longer
    /// being found: the reader has a Workspace to choose. [`CHOOSE_WORKSPACE`]
    /// is what it says then.
    ///
    /// [`CHOOSE_WORKSPACE`]: super::CHOOSE_WORKSPACE
    pub fn landing_stands_nowhere(&self) -> bool {
        is_nowhere(self.landing.workspace()) && !self.landing_is_being_found()
    }

    /// Whether the Landing's Server answers, as far as this Client has heard.
    /// What it was asked before it stopped is not worth waiting on.
    pub fn landing_server_answers(&self) -> bool {
        !self.connection().is_recovering(self.landing_origin())
    }

    /// What to do next for the Landing to come to stand somewhere, where there
    /// is anything. A place the reader chose comes first, so nothing is while
    /// that is awaited, nor while the last step is.
    pub fn next_landing_step(&mut self) -> Option<LandingStep> {
        let answers = self.landing_server_answers();
        let finding = self.landing.finding.as_mut()?;
        if !answers {
            finding.begin_again();
            self.resolutions.cancel(WorkspaceResolutionSurface::Landing);
            return None;
        }
        if finding.over || self.awaits_where_to_stand() {
            return None;
        }
        let begin = |model: &mut Self| model.resolutions.begin(WorkspaceResolutionSurface::Landing);
        let (trying, step) = match self.find_landing_place() {
            Found::NotYet => {
                self.say_it_cannot_be_found();
                return None;
            }
            Found::Nothing => {
                self.landing.finding.as_mut()?.over = true;
                self.landing.leave_where_it_stood();
                self.follow_landing_to(self.landing_origin().clone());
                return None;
            }
            Found::Workspace(workspace) => {
                if self
                    .why_browsing_not_allowed(self.landing_origin())
                    .is_some()
                {
                    let listed = self.workspace_as_listed(workspace);
                    return Some(LandingStep::Stand(Box::new(listed)));
                }
                let request = self
                    .landing
                    .workspace_request(self.landing_origin(), &workspace);
                let trying = Trying::Workspace {
                    id: workspace.id,
                    by_directory: request.remembered_execution_directory.is_some(),
                };
                (
                    trying,
                    LandingStep::Resolve {
                        request_id: begin(self),
                        request,
                    },
                )
            }
            Found::LaunchedIn(path) => (
                Trying::LaunchedIn,
                LandingStep::Resolve {
                    request_id: begin(self),
                    request: ResolveWorkspaceRequest {
                        checkout_id: None,
                        remembered_execution_directory: None,
                        workspace_id: None,
                        base: None,
                        path,
                    },
                },
            ),
            Found::WhereItStands => (
                Trying::WhereItStands,
                match self.landing.opens_in.clone() {
                    Some(fallback) => LandingStep::Recent {
                        request_id: begin(self),
                        request: RecentWorkspaceRequest { fallback },
                    },
                    None => LandingStep::Resolve {
                        request_id: begin(self),
                        request: self.landing.current_request(self.landing_origin()),
                    },
                },
            ),
        };
        self.landing.finding.as_mut()?.trying = Some(trying);
        Some(step)
    }

    /// Takes the answer to the last step. `None` where it moves nothing: the
    /// Landing has come to stand somewhere since, or the Workspace asked about
    /// is passed over for the next. Otherwise where the Landing is to stand,
    /// or why it stays where it was, to be said.
    pub(super) fn answer_landing_step(
        &mut self,
        answer: Result<ResolvedWorkspace, String>,
    ) -> Option<Result<ResolvedWorkspace, String>> {
        let finding = self.landing.finding.as_mut()?;
        match (finding.trying.take()?, answer) {
            (Trying::WhereItStands, Err(error)) => {
                self.landing.finding = None;
                Some(Err(error))
            }
            (Trying::Workspace { id, .. }, Err(_)) => {
                finding.passed_over.insert(id);
                None
            }
            (Trying::LaunchedIn, Err(_)) => {
                finding.launch_refused = true;
                None
            }
            (Trying::LaunchedIn, Ok(context))
                if matches!(
                    context.execution_status,
                    ExecutionDirectoryStatus::Unavailable { .. }
                ) =>
            {
                finding.launch_refused = true;
                None
            }
            (
                Trying::Workspace {
                    id,
                    by_directory: false,
                },
                Ok(context),
            ) if matches!(
                context.execution_status,
                ExecutionDirectoryStatus::Unavailable { .. }
            ) =>
            {
                finding.passed_over.insert(id);
                None
            }
            (_, Ok(context)) => Some(Ok(context)),
        }
    }

    /// The Repository the Landing leaves as it moves: that of where it stands,
    /// or of where it was before a machine it has yet to stand anywhere on.
    pub(crate) fn repository_left(&self) -> Option<RepositoryAddress> {
        if let Some(leaving) = self.landing.finding.as_ref().and_then(Finding::leaving) {
            return Some(leaving.clone());
        }
        let stood = self.landing.workspace();
        // Its Server may have read the URL only since the Landing stood there.
        RepositoryAddress::of(stood).or_else(|| {
            self.workspace_picker
                .heard(self.landing_origin())?
                .iter()
                .find(|listed| listed.id == stood.id)
                .and_then(RepositoryAddress::of)
        })
    }

    /// Why nowhere can be found on the Landing's machine yet, where that is a
    /// failure to read its Sessions. The reader may choose a Workspace still.
    pub(super) fn why_it_cannot_be_found(&self) -> Option<String> {
        if !self.landing.finding.as_ref()?.asked_for_sessions {
            return None;
        }
        self.sidebar()
            .why_sessions_unread(self.landing_origin())
            .map(|error| format!("{error}; choose a workspace to start a session"))
    }

    /// Tells a reader on the Landing so, once for each failure.
    fn say_it_cannot_be_found(&mut self) {
        let why = self.why_it_cannot_be_found();
        let in_view = self.open().route().is_none();
        let Some(finding) = &mut self.landing.finding else {
            return;
        };
        match why {
            None => finding.said_unread = false,
            Some(why) if in_view && !finding.said_unread => {
                finding.said_unread = true;
                self.submissions.say_held(HeldSaid::Watching, why);
            }
            Some(_) => {}
        }
    }

    fn find_landing_place(&mut self) -> Found {
        let Some(finding) = &self.landing.finding else {
            return Found::NotYet;
        };
        if self.landing.is_opening() && !self.knows_what_was_chosen() {
            return Found::NotYet;
        }
        let origin = self.landing_origin();
        let reads = self.access_on(origin).reads();
        let listed = self.workspace_picker().heard(origin);
        if finding.way == Way::Launched {
            return Found::WhereItStands;
        }
        let may_stand_in = |id: &WorkspaceId| {
            !finding.passed_over.contains(id)
                && !listed
                    .unwrap_or_default()
                    .iter()
                    .any(|listed| listed.id == *id && listed.unavailable.is_some())
        };
        let last_chosen = self
            .last_chosen_on(origin)
            .filter(|chosen| may_stand_in(&chosen.workspace_id));

        if let Some(leaving) = finding.leaving()
            && reads
        {
            let Some(listed) = listed else {
                return Found::NotYet;
            };
            let clones = || {
                listed.iter().filter(|listed| {
                    may_stand_in(&listed.id)
                        && RepositoryAddress::of(listed).as_ref() == Some(leaving)
                })
            };
            let found = last_chosen
                .and_then(|chosen| clones().find(|listed| listed.id == chosen.workspace_id))
                .or_else(|| clones().next());
            if let Some(found) = found {
                return Found::Workspace(found.clone());
            }
        }

        if let Some(chosen) = last_chosen {
            let known = listed
                .unwrap_or_default()
                .iter()
                .find(|listed| listed.id == chosen.workspace_id);
            if let Some(known) = known {
                return Found::Workspace(known.clone());
            }
            if self.why_browsing_not_allowed(origin).is_none() {
                return Found::Workspace(Workspace {
                    id: chosen.workspace_id.clone(),
                    ..Workspace::directory(chosen.path.clone())
                });
            }
            // It can be stood in only as it is listed.
            if reads && listed.is_none() {
                return Found::NotYet;
            }
        }

        if finding.way == Way::Home && *origin == Origin::Local {
            return Found::WhereItStands;
        }
        if !reads {
            return Found::Nothing;
        }
        let Some(worked_in) = self.sidebar().workspaces_worked_in(origin) else {
            let origin = origin.clone();
            let asked =
                self.landing.finding.as_mut().is_some_and(|finding| {
                    std::mem::replace(&mut finding.asked_for_sessions, true)
                });
            if !asked {
                self.sidebar_mut().want_sessions_of(origin);
            }
            return Found::NotYet;
        };
        let paths = self.checkouts_and_paths().paths_for(origin);
        worked_in
            .into_iter()
            .find(|worked| {
                may_stand_in(&worked.id)
                    && !paths
                        .as_ref()
                        .is_some_and(|paths| paths.is_sidekick_workspace(&worked.path))
            })
            .map(Found::Workspace)
            .or_else(|| {
                (*origin == Origin::Local && !finding.launch_refused)
                    .then(|| self.landing.launched_in.clone())?
                    .map(Found::LaunchedIn)
            })
            .unwrap_or(Found::Nothing)
    }
}

/// Where the Landing is said to stand while it stands nowhere: no Workspace of
/// any Server's.
pub(crate) fn nowhere() -> Workspace {
    Workspace::directory(PathBuf::from("."))
}

/// Whether `workspace` is [`nowhere`]: what tells it of the Landing's, and of
/// the copies kept of that to say which Workspace the reader is in.
pub(crate) fn is_nowhere(workspace: &Workspace) -> bool {
    workspace.path.as_os_str() == "."
}

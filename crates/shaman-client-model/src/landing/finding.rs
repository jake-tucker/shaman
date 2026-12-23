//! The Landing of a Client of a machine's own Server finding where it stands
//! on a machine nobody said where on (ADR-0129), by the rule every Client
//! shares ([`super::place`]). Two places are such a Client's alone:
//!
//! - One opening, or sent to this machine as its Remote ended, stands here
//!   where it stood, or opens where work last was, in place of the Session
//!   most recently active.
//! - On this machine, where nothing else is found, it stands in the directory
//!   the Client was launched in, where it was in one, before none at all
//!   ([`CHOOSE_WORKSPACE`]).
//!
//! Nothing is decided while the Landing's Server is out of reach, nor by an
//! answer it failed to give, which is said, and the first place the Landing is
//! stood in, found or chosen, ends it: whatever is answered after that moves
//! nothing.
//!
//! A Client asks for the next step after each thing it hears
//! ([`ClientModel::next_landing_step`]), carries it out, and hands back the
//! answer ([`ClientModel::take_resolution`]).
//!
//! [`CHOOSE_WORKSPACE`]: super::CHOOSE_WORKSPACE

use std::path::PathBuf;

#[cfg(test)]
pub(crate) mod tests;

use shaman_protocol::{
    Origin, RecentWorkspaceRequest, ResolveWorkspaceRequest, ResolvedWorkspace, Workspace,
};

use super::place::{Finding, Found, KnownMachine, LastChosen, Way, is_gone, repository_of};
use crate::{
    client::ClientModel, repository_address::RepositoryAddress, submission::HeldSaid,
    workspaces::WorkspaceResolutionSurface,
};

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

/// What a Client of a machine's own Server comes to: the shared rule, and the
/// places only such a Client has.
enum FoundHere {
    /// It turns on something not heard yet.
    NotYet,
    Workspace(Workspace),
    LaunchedIn(PathBuf),
    WhereItStands,
    Nothing,
}

impl From<Found> for FoundHere {
    fn from(found: Found) -> Self {
        match found {
            Found::NotYet => Self::NotYet,
            Found::Workspace(workspace) => Self::Workspace(workspace),
            Found::Nothing => Self::Nothing,
        }
    }
}

/// The Landing of such a Client finding where it stands: by the shared rule,
/// and by what only this Client asks and tells its reader.
#[derive(Clone, Debug)]
pub(super) struct FindingHere {
    rule: Finding,
    /// Whether the Client was launched in the directory it already stands in,
    /// which is all it asks about.
    launched: bool,
    /// What its Server was last asked about, until it answers.
    asked: Option<Asked>,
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Asked {
    /// The Workspace the rule named, and whether by a directory last worked
    /// in there, which may be gone without the Workspace being.
    Workspace { by_directory: bool },
    /// The directory the Client was launched in.
    LaunchedIn,
    /// Where the Landing already stands, or would on opening here.
    WhereItStands,
}

impl FindingHere {
    pub(super) fn new(way: Way) -> Self {
        Self::by(Finding::new(way), false)
    }

    fn launched() -> Self {
        Self::by(Finding::new(Way::Home), true)
    }

    fn by(rule: Finding, launched: bool) -> Self {
        Self {
            rule,
            launched,
            asked: None,
            launch_refused: false,
            over: false,
            asked_for_sessions: false,
            said_unread: false,
        }
    }

    /// Whether the Landing stands on its machine without the reader having
    /// moved it, nor the Client having been launched where it stands.
    pub(super) fn is_home(&self) -> bool {
        !self.launched && self.rule.is_home()
    }

    /// Finds it from the start, what its Server said until now standing no
    /// longer.
    pub(super) fn begin_again(&mut self) {
        self.rule.begin_again();
        *self = Self::by(self.rule.clone(), self.launched);
    }

    /// Takes its Server's answer to what it last asked about. `None` where it
    /// moves nothing: nothing is awaited, or what was asked about is passed
    /// over for the next. Otherwise where the Landing is to stand, or why it
    /// stays where it was, to be said.
    fn answer(
        &mut self,
        answer: Result<ResolvedWorkspace, String>,
    ) -> Option<Result<ResolvedWorkspace, String>> {
        match self.asked.take()? {
            Asked::Workspace { by_directory } if !(by_directory && answer.is_ok()) => {
                self.rule.answer(answer)
            }
            Asked::LaunchedIn if is_gone(&answer) => {
                self.launch_refused = true;
                None
            }
            Asked::Workspace { .. } | Asked::LaunchedIn | Asked::WhereItStands => Some(answer),
        }
    }
}

impl ClientModel {
    /// The Landing, launched in the directory it stands in, asks its Server
    /// about that directory.
    pub fn find_where_it_launched(&mut self) {
        self.landing.launched_in = self.landing.execution_directory.clone();
        self.landing.finding = Some(FindingHere::launched());
    }

    /// The Client has no directory of its own to begin in: the Landing opens
    /// on the machine last chosen, in the Workspace last chosen there. With
    /// none chosen on this machine it opens where work last was or, where
    /// nowhere worked in can be opened, in the directory it stands in
    /// meanwhile. It waits to be told what was chosen
    /// ([`ManagedEvent::LandingMemory`](crate::events::ManagedEvent::LandingMemory)).
    pub fn open_where_it_was_left(&mut self) {
        self.landing.opens_in = self.landing.execution_directory.clone();
        self.landing.finding = Some(FindingHere::new(Way::Home));
    }

    /// Whether the Landing is still to say where it stands, so nothing may be
    /// begun from it.
    pub fn landing_is_being_found(&self) -> bool {
        self.landing
            .finding
            .as_ref()
            .is_some_and(|finding| !finding.over && !finding.launched)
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
        let (asked, step) = match self.find_landing_place() {
            FoundHere::NotYet => {
                self.say_it_cannot_be_found();
                return None;
            }
            FoundHere::Nothing => {
                self.landing.finding.as_mut()?.over = true;
                self.landing.leave_where_it_stood();
                self.follow_landing_to(self.landing_origin().clone());
                return None;
            }
            FoundHere::Workspace(workspace) => {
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
                self.landing
                    .finding
                    .as_mut()?
                    .rule
                    .asking_about(&workspace.id);
                let asked = Asked::Workspace {
                    by_directory: request.remembered_execution_directory.is_some(),
                };
                (
                    asked,
                    LandingStep::Resolve {
                        request_id: begin(self),
                        request,
                    },
                )
            }
            FoundHere::LaunchedIn(path) => (
                Asked::LaunchedIn,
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
            FoundHere::WhereItStands => (
                Asked::WhereItStands,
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
        self.landing.finding.as_mut()?.asked = Some(asked);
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
        let told = self.landing.finding.as_mut()?.answer(answer);
        if matches!(told, Some(Err(_))) {
            self.landing.finding = None;
        }
        told
    }

    /// The Repository the Landing leaves as it moves: that of where it stands,
    /// or of where it was before a machine it has yet to stand anywhere on.
    pub(crate) fn repository_left(&self) -> Option<RepositoryAddress> {
        if let Some(leaving) = self
            .landing
            .finding
            .as_ref()
            .and_then(|finding| finding.rule.leaving())
        {
            return Some(leaving.clone());
        }
        repository_of(
            self.landing.workspace(),
            self.workspace_picker.heard(self.landing_origin()),
        )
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

    fn find_landing_place(&mut self) -> FoundHere {
        let Some(finding) = &self.landing.finding else {
            return FoundHere::NotYet;
        };
        if self.landing.is_opening() && !self.knows_what_was_chosen() {
            return FoundHere::NotYet;
        }
        if finding.launched {
            return FoundHere::WhereItStands;
        }
        let origin = self.landing_origin();
        let paths = self.checkouts_and_paths().paths_for(origin);
        let machine = KnownMachine {
            reads: self.access_on(origin).reads(),
            browses: self.why_browsing_not_allowed(origin).is_none(),
            listed: self.workspace_picker().heard(origin),
            last_chosen: self.last_chosen_on(origin).map(|chosen| LastChosen {
                id: &chosen.workspace_id,
                path: &chosen.path,
            }),
            worked_in: self.sidebar().workspaces_worked_in(origin),
            paths: paths.as_ref(),
        };
        if let Some(found) = finding.rule.cloned_or_last_chosen(&machine) {
            return found.into();
        }
        if finding.is_home() && *origin == Origin::Local {
            return FoundHere::WhereItStands;
        }
        let found = finding.rule.last_worked_in(&machine);
        match found {
            Found::NotYet => {
                let origin = origin.clone();
                let asked = self.landing.finding.as_mut().is_some_and(|finding| {
                    std::mem::replace(&mut finding.asked_for_sessions, true)
                });
                if !asked {
                    self.sidebar_mut().want_sessions_of(origin);
                }
                FoundHere::NotYet
            }
            Found::Nothing
                if machine.reads && *origin == Origin::Local && !finding.launch_refused =>
            {
                self.landing
                    .launched_in
                    .clone()
                    .map_or(FoundHere::Nothing, FoundHere::LaunchedIn)
            }
            found => found.into(),
        }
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

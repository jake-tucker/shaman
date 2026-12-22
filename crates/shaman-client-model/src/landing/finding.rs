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

use super::place::{Finding, Found, KnownMachine, LastChosen, Trying, Way, repository_of};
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
            .is_some_and(|finding| !finding.over && !finding.is_by(&Way::Launched))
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
            FoundHere::LaunchedIn(path) => (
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
            FoundHere::WhereItStands => (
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
        self.landing.finding.as_mut()?.try_out(trying);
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
        if let Some(leaving) = self.landing.finding.as_ref().and_then(Finding::leaving) {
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
        if finding.is_by(&Way::Launched) {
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
        if let Some(found) = finding.cloned_or_last_chosen(&machine) {
            return found.into();
        }
        if finding.is_by(&Way::Home) && *origin == Origin::Local {
            return FoundHere::WhereItStands;
        }
        let found = finding.last_worked_in(&machine);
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
                if machine.reads && *origin == Origin::Local && !finding.launch_refused() =>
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

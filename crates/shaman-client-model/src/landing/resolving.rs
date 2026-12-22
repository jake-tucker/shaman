//! What a Client awaits of a Server about where to work, and what each answer
//! comes to: which ask is the latest of its surface, the Workspace the reader
//! chose while its Server resolves it, and what of the Landing's gives way to
//! what. A Client sends each ask under the number it is given here, hands the
//! answer back ([`ClientModel::take_resolution`]), and draws.

use std::collections::HashMap;

use shaman_protocol::{Origin, ResolvedWorkspace, Workspace};

use super::LandedBy;
use crate::{
    client::ClientModel,
    workspaces::{LettingGo, WorkspaceResolutionSurface},
};

/// A Workspace the Landing was put in, while its Server resolves it.
#[derive(Clone, Debug)]
struct Chosen {
    request_id: u64,
    workspace: Workspace,
    landed_by: LandedBy,
}

/// The resolutions a Client awaits, the latest of each surface alone.
#[derive(Clone, Debug, Default)]
pub struct Resolutions {
    asked: u64,
    pending: HashMap<WorkspaceResolutionSurface, u64>,
    chosen: Option<Chosen>,
}

/// What becomes of a Workspace or directory the reader chose for the Landing.
#[derive(Clone, Debug)]
pub enum LandingChosen {
    /// The Landing names it while its Server is asked, under this number, for
    /// [`WorkspaceResolutionSurface::WorkspacePicker`].
    Resolve { request_id: u64 },
    /// The Landing stands here at once: its Server isn't to be asked.
    Stand(Box<ResolvedWorkspace>),
}

/// An answer that was awaited.
#[derive(Clone, Debug)]
pub struct Resolved {
    /// Where to stand, or why not, to be said.
    pub result: Result<ResolvedWorkspace, String>,
    /// What put the Landing there, where it is the Landing's to say once it
    /// stands ([`ReaderAct::LandedIn`](crate::entrance::ReaderAct::LandedIn)).
    pub landed_by: Option<LandedBy>,
}

impl Resolutions {
    /// Numbers a new ask for `surface`, which lets go of the one before it and
    /// of what gives way to it ([`WorkspaceResolutionSurface::let_go_by`]).
    pub fn begin(&mut self, surface: WorkspaceResolutionSurface) -> u64 {
        self.asked += 1;
        self.let_go(LettingGo::AskedAfter(surface));
        self.pending.insert(surface, self.asked);
        self.asked
    }

    /// Whether an answer is awaited for `surface`.
    pub fn is_pending(&self, surface: WorkspaceResolutionSurface) -> bool {
        self.pending.contains_key(&surface)
    }

    /// The number of the ask awaited for `surface`.
    pub fn awaited(&self, surface: WorkspaceResolutionSurface) -> Option<u64> {
        self.pending.get(&surface).copied()
    }

    /// Lets go of what is awaited for `surface`, answering whether anything
    /// was.
    pub fn cancel(&mut self, surface: WorkspaceResolutionSurface) -> bool {
        if surface == WorkspaceResolutionSurface::WorkspacePicker {
            self.chosen = None;
        }
        self.pending.remove(&surface).is_some()
    }

    /// Lets go of everything awaited that `by` ends, answering the surfaces.
    pub fn let_go(&mut self, by: LettingGo) -> Vec<WorkspaceResolutionSurface> {
        let dropped = self
            .pending
            .keys()
            .copied()
            .filter(|surface| surface.let_go_by(by))
            .collect::<Vec<_>>();
        for surface in &dropped {
            self.cancel(*surface);
        }
        dropped
    }

    fn awaits_a_choice(&self) -> bool {
        self.pending
            .keys()
            .any(|surface| surface.chooses_where_to_begin())
    }

    fn accept(&mut self, surface: WorkspaceResolutionSurface, request_id: u64) -> bool {
        let awaited = self.awaited(surface) == Some(request_id);
        if awaited {
            self.pending.remove(&surface);
        }
        awaited
    }
}

impl ClientModel {
    pub fn resolutions(&self) -> &Resolutions {
        &self.resolutions
    }

    pub fn resolutions_mut(&mut self) -> &mut Resolutions {
        &mut self.resolutions
    }

    /// The Workspace the reader chose for the Landing, which its Server has
    /// yet to resolve: the Landing names it at once, its name being all the
    /// Client knows of it, and everything else that reads where the Landing
    /// stands waits.
    pub fn resolving_workspace(&self) -> Option<&Workspace> {
        self.resolutions
            .chosen
            .as_ref()
            .map(|chosen| &chosen.workspace)
    }

    /// Whether the Landing in view is still to stand somewhere a Session may
    /// begin. An open Session waits on nothing of the Landing's.
    pub fn landing_is_resolving(&self) -> bool {
        self.open().route().is_none()
            && (self.resolving_workspace().is_some() || self.landing_is_being_found())
    }

    /// The copies of a Workspace the Landing may name: the one it stands in,
    /// and the one chosen for it.
    pub fn landing_workspaces_mut(&mut self) -> impl Iterator<Item = &mut Workspace> {
        std::iter::once(self.landing.workspace_mut()).chain(
            self.resolutions
                .chosen
                .as_mut()
                .map(|chosen| &mut chosen.workspace),
        )
    }

    /// Puts the Landing in `workspace`, as `landed_by` says. A Server that
    /// does not let its directories be read resolves none, and begins a
    /// Session in a Workspace it listed all the same.
    pub fn choose_landing_workspace(
        &mut self,
        workspace: Workspace,
        landed_by: LandedBy,
    ) -> LandingChosen {
        if self
            .why_browsing_not_allowed(self.landing_origin())
            .is_some()
        {
            self.resolutions.cancel(WorkspaceResolutionSurface::Landing);
            return LandingChosen::Stand(Box::new(self.workspace_as_listed(workspace)));
        }
        let request_id = self
            .resolutions
            .begin(WorkspaceResolutionSurface::WorkspacePicker);
        self.resolutions.chosen = Some(Chosen {
            request_id,
            workspace,
            landed_by,
        });
        LandingChosen::Resolve { request_id }
    }

    /// Takes the answer of `origin`'s Server to the ask numbered `request_id`
    /// for `surface`. `None` where nothing awaits it, or it moves nothing.
    ///
    /// A place the reader chose is where the Landing stands once it is
    /// answered, so what was asked to find it one is let go of; one refused
    /// leaves that awaited.
    pub fn take_resolution(
        &mut self,
        origin: &Origin,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
        result: Result<ResolvedWorkspace, String>,
    ) -> Option<Resolved> {
        if origin != self.resolution_origin(surface)
            || !self.resolutions.accept(surface, request_id)
        {
            return None;
        }
        let (result, landed_by) = match surface {
            WorkspaceResolutionSurface::Landing => (self.answer_landing_step(result)?, None),
            WorkspaceResolutionSurface::Sidekick => (result, Some(LandedBy::Choice)),
            WorkspaceResolutionSurface::WorkspacePicker => {
                let chosen = self
                    .resolutions
                    .chosen
                    .take()
                    .filter(|chosen| chosen.request_id == request_id)?;
                let result = match result {
                    Ok(resolved) => Ok(resolved),
                    // It stopped letting its directories be read meanwhile.
                    Err(_) if self.why_browsing_not_allowed(origin).is_some() => {
                        Ok(self.workspace_as_listed(chosen.workspace))
                    }
                    Err(error) => {
                        let name = self
                            .checkouts_and_paths()
                            .workspace_name(origin, &chosen.workspace.path);
                        Err(format!("Could not open the {name} workspace: {error}"))
                    }
                };
                (result, Some(chosen.landed_by))
            }
            _ => (result, None),
        };
        if result.is_ok() && surface.chooses_where_to_begin() {
            self.resolutions.cancel(WorkspaceResolutionSurface::Landing);
        }
        Some(Resolved { result, landed_by })
    }

    /// Whether anything is awaited that says where the Landing stands.
    pub fn awaits_where_to_stand(&self) -> bool {
        self.resolutions
            .is_pending(WorkspaceResolutionSurface::Landing)
            || self.resolutions.awaits_a_choice()
    }
}

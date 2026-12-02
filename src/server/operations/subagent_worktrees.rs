//! The Worktree a delegating Agent names for a brokered Subagent to begin in
//! (CONTEXT.md: Managed Worktree, Subagent): a Worktree of the Repository the
//! Agent works in, addressed by a name the Agent gives outright. No Errand
//! names it and nothing numbers it: a Worktree standing at that name's
//! location is shared as it stands, whoever made it; a branch surviving
//! without its location is recovered there from its tip, as a Turn recovers
//! a Worktree that has gone (worktree spec, decision 19); and only where
//! neither stands is a new Managed Worktree made, from the commit the
//! Agent's own Worktree stands at, through the same steps the Landing's
//! preparations and a Move's take.
//!
//! Finding and making it are serialised behind the preparation serial, so of
//! spawns naming one Worktree at once the first makes it and the rest find it
//! standing. The serial and the Repository's mutation guard are held until
//! the Subagent stands there, so no Reclaim takes the Worktree from under its
//! spawn. A Worktree made for a spawn that then fails is kept, and a spawn
//! naming it again shares it.

use std::path::PathBuf;

use serde::Serialize;

use super::SessionOperations;
use crate::{
    protocol::{CheckoutRevision, PreparationId, SessionId, SourceControlCapability},
    sessions::BrokeredLocation,
    source_control::{NamedCheckout, NamedCheckoutRefusal},
};

/// The Worktree a brokered Subagent begins in, as its spawn found or made it,
/// holding the locks it was found under until the Subagent stands there.
pub(crate) struct SubagentWorktree<'a> {
    /// Where the Subagent begins: the Worktree's root, in its caller's
    /// Workspace.
    pub(crate) location: BrokeredLocation,
    /// The branch the Worktree stands at, as read once it stood; `None` for
    /// one at no branch.
    pub(crate) branch: Option<String>,
    pub(crate) outcome: WorktreeOutcome,
    _serial: tokio::sync::MutexGuard<'a, ()>,
    _mutation: tokio::sync::OwnedMutexGuard<()>,
}

/// What a spawn found for the Worktree it named.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorktreeOutcome {
    /// Nothing held the name, so a new Managed Worktree was made.
    Created,
    /// A Worktree stood there already, and is shared as it stands.
    Reused,
    /// Its branch survived without it, and it was recovered there.
    Recovered,
}

/// Why no Worktree was found or made for a brokered Subagent.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SubagentWorktreeRefusal {
    /// The calling Session is not one this Server holds.
    CallerNotFound,
    /// The caller works in the Sidekick Workspace, which is no Repository:
    /// a Sidekick's own Session, where `sidekick`, or one of its Subagents.
    SidekickWorkspace { sidekick: bool },
    /// The caller works in `directory`, which lies in no Repository.
    OutsideRepository { directory: PathBuf },
    /// The name addresses nothing that may be made, shared or recovered.
    Named(NamedCheckoutRefusal),
    /// Making the new Worktree failed, as this says.
    NotMade(String),
    /// Recovering the Worktree at `location` from `branch` failed, as `error`
    /// says.
    NotRecovered {
        location: PathBuf,
        branch: String,
        error: String,
    },
}

impl SessionOperations {
    /// Finds, makes or recovers the Worktree `name` addresses in the
    /// Repository the Agent of `caller` works in, for a brokered Subagent to
    /// begin at its root, and answers where that is, the branch the Worktree
    /// stands at, and what was found. `name` is already shaped as every
    /// Managed Worktree's name is.
    pub(crate) async fn worktree_for_subagent(
        &self,
        caller: SessionId,
        name: &str,
    ) -> Result<SubagentWorktree<'_>, SubagentWorktreeRefusal> {
        let session = self
            .sessions
            .session(caller)
            .ok_or(SubagentWorktreeRefusal::CallerNotFound)?;
        if self.sidekick_workspace.holds(&session.workspace) {
            return Err(SubagentWorktreeRefusal::SidekickWorkspace {
                sidekick: self.sidekick_workspace.is_sidekicks(&session),
            });
        }
        let Some(repository) = session.workspace.repository.as_deref() else {
            return Err(SubagentWorktreeRefusal::OutsideRepository {
                directory: session.execution_directory.path,
            });
        };
        if let SourceControlCapability::Unsupported { reason } =
            &repository.capabilities.create_checkout
        {
            return Err(SubagentWorktreeRefusal::Named(
                NamedCheckoutRefusal::Unavailable(reason.clone()),
            ));
        }
        let serial = self.preparations.serial.lock().await;
        let (found, repository, mutation) = self
            .source_control
            .find_named_worktree(
                PreparationId::default(),
                &session.execution_directory.path,
                name,
                &self.preparations.intended_destinations(),
            )
            .await
            .map_err(SubagentWorktreeRefusal::Named)?;
        if session
            .workspace
            .repository
            .as_ref()
            .is_none_or(|known| known.id != repository.id)
        {
            return Err(SubagentWorktreeRefusal::NotMade(format!(
                "{} now leads into another Repository than the one you work in",
                session.execution_directory.path.display()
            )));
        }
        let (root, outcome) = match found {
            NamedCheckout::Standing(root) => (root, WorktreeOutcome::Reused),
            NamedCheckout::Retained(checkout) => {
                let branch = match &checkout.recovery_revision {
                    Some(CheckoutRevision::Branch { name, .. }) => name.clone(),
                    _ => String::new(),
                };
                self.source_control
                    .recover_checkout(&repository, &checkout)
                    .await
                    .map_err(|error| SubagentWorktreeRefusal::NotRecovered {
                        location: checkout.root.clone(),
                        branch,
                        error,
                    })?;
                tracing::info!(
                    %caller,
                    destination = %checkout.root.display(),
                    "Worktree recovered for a brokered Subagent"
                );
                (checkout.root, WorktreeOutcome::Recovered)
            }
            NamedCheckout::Absent(plan) => {
                let mut preparation = *plan;
                // As a Move's: no Session begins there on a first Prompt of
                // its own, so none is left owing one should this not finish.
                preparation.for_move = true;
                let made = async {
                    self.preparations.save(&preparation)?;
                    self.create_planned_checkout(&mut preparation).await?;
                    preparation.ready = true;
                    self.preparations.save(&preparation)
                }
                .await;
                if let Err(error) = made {
                    self.retire_where_nothing_was_made(&preparation).await;
                    return Err(SubagentWorktreeRefusal::NotMade(error));
                }
                // The Worktree stands whole, and stays whatever becomes of the
                // spawn, so nothing of its making is left to resume.
                if let Err(error) = self.preparations.delete_after_admission(&preparation) {
                    tracing::warn!(
                        %caller,
                        "A brokered Subagent's Worktree preparation intent could not be deleted: \
                         {error}"
                    );
                }
                tracing::info!(
                    %caller,
                    destination = %preparation.destination.path.display(),
                    "Managed Worktree made for a brokered Subagent"
                );
                (preparation.destination.path, WorktreeOutcome::Created)
            }
        };
        let resolved = self.source_control.resolve(&root, None).await;
        let not_standing = || {
            SubagentWorktreeRefusal::NotMade(format!(
                "{} does not stand as a Worktree of the Repository you work in",
                root.display()
            ))
        };
        // The Subagent begins at the root as a Session begun there would, by
        // the directory read there rather than the root as Git spells it.
        let execution_directory = resolved.execution_directory.ok_or_else(not_standing)?;
        let checkout = resolved
            .checkout
            .filter(|checkout| {
                execution_directory.path == checkout.root
                    && resolved.workspace.id == session.workspace.id
            })
            .ok_or_else(not_standing)?;
        let branch = match self.source_control.observe(&checkout).await.revision {
            Some(CheckoutRevision::Branch { name, .. }) => Some(name),
            _ => None,
        };
        Ok(SubagentWorktree {
            location: BrokeredLocation {
                execution_directory,
                workspace: session.workspace,
                checkout,
            },
            branch,
            outcome,
            _serial: serial,
            _mutation: mutation,
        })
    }
}

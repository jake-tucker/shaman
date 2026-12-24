//! Where a delegating Agent names for a brokered Subagent to begin
//! (CONTEXT.md: Managed Worktree, Subagent): a directory of this Server's,
//! read as a Move reads its destination, and refused where it cannot be read,
//! where it lies within the Sidekick Workspace however it is spelled, and at
//! a bare Repository's root, where nothing can work but in a Worktree; and a
//! Worktree of the Repository the Agent works in or that directory lies in,
//! addressed by a name the Agent gives outright. No Errand names it and
//! nothing numbers it: a Worktree standing at that name's location is reused
//! as it stands, whoever made it; a branch surviving without its location is
//! recovered there from its tip, as a Turn recovers a Worktree that has gone
//! (worktree spec, decision 19); and only where neither stands is a new
//! Managed Worktree made, from the commit the Agent's own Worktree — or the
//! directory named — stands at, through the same steps the Landing's
//! preparations and a Move's take.
//!
//! Finding and making it are serialised behind the preparation serial, so of
//! spawns naming one Worktree at once the first creates it and the rest reuse
//! it. The serial and the Repository's mutation guard are held until
//! the Subagent stands there, so no Reclaim takes the Worktree from under its
//! spawn. A Worktree made for a spawn that then fails is kept, and a spawn
//! naming it again reuses it.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{SessionOperations, session_moves::Unworkable};
use crate::{
    protocol::{
        CheckoutRevision, PreparationId, ResolvedWorkspace, SessionId, SourceControlCapability,
        Workspace,
    },
    sessions::BrokeredLocation,
    source_control::{NamedCheckout, NamedCheckoutRefusal},
};

/// A directory a delegating Agent named for a brokered Subagent to work in,
/// read as this Server reads it: where it resolves, and the Workspace, and
/// Worktree, it stands in.
#[derive(Clone, Debug)]
pub(crate) struct SubagentDirectory {
    /// The directory, read canonically.
    directory: PathBuf,
    resolved: ResolvedWorkspace,
}

impl SubagentDirectory {
    /// Where a Subagent working in the directory itself begins: refused at a
    /// bare Repository's root, where nothing works but in a Worktree.
    pub(crate) fn location(&self) -> Result<BrokeredLocation, SubagentDirectoryRefusal> {
        let execution_directory = self.resolved.execution_directory.clone().ok_or_else(|| {
            SubagentDirectoryRefusal::BareRepository {
                directory: self.directory.clone(),
            }
        })?;
        Ok(BrokeredLocation {
            execution_directory,
            workspace: self.resolved.workspace.clone(),
            checkout: self.resolved.checkout.clone(),
        })
    }
}

/// Why no directory a delegating Agent named could be had for a brokered
/// Subagent.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SubagentDirectoryRefusal {
    /// It begins with `~`, and this Server knows no home of its user's to
    /// read it against, or it names another user's.
    Home { written: String },
    /// It is not an absolute path as this Server writes paths: written as
    /// another platform writes them, say, or relative.
    NotAbsoluteHere { written: String },
    /// Nothing this Server can read as a directory stands there, as `reason`
    /// says.
    Unreadable { written: String, reason: String },
    /// It is, or lies within, the Sidekick Workspace.
    SidekickWorkspace { directory: PathBuf },
    /// It is a bare Repository's root, where nothing works but in a Worktree.
    BareRepository { directory: PathBuf },
}

/// The Worktree a brokered Subagent begins in, as its spawn found or made it,
/// holding the locks it was found under until the Subagent stands there.
pub(crate) struct SubagentWorktree<'a> {
    /// Where the Subagent begins: the Worktree's root, in the Workspace of
    /// the Repository it was found in.
    pub(crate) location: BrokeredLocation,
    /// The branch the Worktree stands at, as read once it stood; `None` for
    /// one at no branch.
    pub(crate) branch: Option<String>,
    pub(crate) outcome: WorktreeOutcome,
    /// What the Repository would have had run for it and was not, each in
    /// words.
    pub(crate) not_run: Vec<String>,
    _serial: tokio::sync::MutexGuard<'a, ()>,
    _mutation: tokio::sync::OwnedMutexGuard<()>,
}

/// What a spawn found for the Worktree it named.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorktreeOutcome {
    /// Nothing held the name, so a new Managed Worktree was made.
    Created,
    /// A Worktree stood there already, and is reused as it stands.
    Reused,
    /// Its branch survived without it, and it was recovered there.
    Recovered,
}

impl From<WorktreeOutcome> for crate::protocol::WorktreeOutcome {
    fn from(outcome: WorktreeOutcome) -> Self {
        match outcome {
            WorktreeOutcome::Created => Self::Created,
            WorktreeOutcome::Reused => Self::Reused,
            WorktreeOutcome::Recovered => Self::Recovered,
        }
    }
}

/// Why no Worktree was found or made for a brokered Subagent.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SubagentWorktreeRefusal {
    /// The calling Session is not one this Server holds.
    CallerNotFound,
    /// The caller, named no directory, is a Sidekick, working in the
    /// Sidekick Workspace, which is in no Repository.
    Sidekick,
    /// The caller, named no directory, is a Subagent working in the Sidekick
    /// Workspace, as a Subagent a Sidekick spawned there does.
    SidekicksSubagent,
    /// The caller works in `directory`, which lies in no Repository, and
    /// named no other.
    OutsideRepository { directory: PathBuf },
    /// The directory the caller named, `directory`, lies in no Repository.
    NamedOutsideRepository { directory: PathBuf },
    /// The name addresses nothing that may be created, reused or recovered.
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

/// The path `written` names on this Server: beneath `home` where it begins
/// with `~`, and as written where it is absolute as this Server writes
/// paths. Refused where it begins with `~` and no home of this Server's user
/// reads it, and where it is not absolute here — another platform's path is
/// one this Server cannot read, however absolute it is there.
fn path_written(written: &str, home: Option<&Path>) -> Result<PathBuf, SubagentDirectoryRefusal> {
    if written.starts_with('~') {
        return crate::paths::expand_home(written, home)
            .filter(|expanded| expanded.is_absolute())
            .ok_or_else(|| SubagentDirectoryRefusal::Home {
                written: written.to_owned(),
            });
    }
    let path = PathBuf::from(written);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(SubagentDirectoryRefusal::NotAbsoluteHere {
            written: written.to_owned(),
        })
    }
}

impl SessionOperations {
    /// The directory `written` names for a brokered Subagent to work in: an
    /// absolute path, or one beginning with `~` read against this Server's
    /// home, read canonically as a Move reads its destination. Refused where
    /// no directory this Server can read stands there, and where it is or
    /// lies within the Sidekick Workspace, read canonically, through
    /// symlinks and in any case — whoever names it — so no Subagent is sent
    /// to work there and become what only a top-level Session there is (ADR
    /// 0042).
    pub(crate) async fn directory_for_subagent(
        &self,
        written: &str,
    ) -> Result<SubagentDirectory, SubagentDirectoryRefusal> {
        let path = path_written(written, self.home.as_deref())?;
        let (directory, reading) = self
            .directory_to_work_in(path)
            .await
            .map_err(|unworkable| match unworkable {
                Unworkable::Unreadable(reason) => SubagentDirectoryRefusal::Unreadable {
                    written: written.to_owned(),
                    reason,
                },
                Unworkable::Sheltered(directory) => {
                    SubagentDirectoryRefusal::SidekickWorkspace { directory }
                }
            })?;
        let resolved = self.source_control.resolve_read(reading).await;
        if self.sidekick_workspace.holds(&resolved.workspace) {
            return Err(SubagentDirectoryRefusal::SidekickWorkspace { directory });
        }
        Ok(SubagentDirectory {
            directory,
            resolved,
        })
    }

    /// Finds, makes or recovers the Worktree `name` addresses in the
    /// Repository `named` lies in, where the Agent of `caller` named a
    /// directory, and otherwise in the one that Agent works in, for a
    /// brokered Subagent to begin at its root, and answers where that is, the
    /// branch the Worktree stands at, and what was found. `name` is already
    /// shaped as every Managed Worktree's name is. A new Worktree starts from
    /// the commit the directory it is found from stands at: the one named,
    /// or where the caller works.
    pub(crate) async fn worktree_for_subagent(
        &self,
        caller: SessionId,
        named: Option<&SubagentDirectory>,
        name: &str,
    ) -> Result<SubagentWorktree<'_>, SubagentWorktreeRefusal> {
        let session = self
            .sessions
            .session(caller)
            .ok_or(SubagentWorktreeRefusal::CallerNotFound)?;
        let (source, workspace): (PathBuf, Workspace) = match named {
            Some(named) => (named.directory.clone(), named.resolved.workspace.clone()),
            None => {
                if self.sidekick_workspace.holds(&session.workspace) {
                    return Err(if self.sidekick_workspace.is_sidekicks(&session) {
                        SubagentWorktreeRefusal::Sidekick
                    } else {
                        SubagentWorktreeRefusal::SidekicksSubagent
                    });
                }
                (session.execution_directory.path, session.workspace)
            }
        };
        let unrestricted = self.sessions.runs_unrestricted(caller);
        self.worktree_at(source, workspace, named.is_some(), name, unrestricted)
            .await
    }

    /// Finds, makes or recovers the Worktree `name` addresses in the
    /// Repository the directory `named` lies in, for a remote brokered
    /// Subagent a Peer spawns here to begin at its root, as
    /// [`Self::worktree_for_subagent`] does for a local one naming a
    /// directory (ADR-0095). `unrestricted` where the Agent spawning it there
    /// runs whatever it likes.
    pub(crate) async fn worktree_for_peer_subagent(
        &self,
        named: &SubagentDirectory,
        name: &str,
        unrestricted: bool,
    ) -> Result<SubagentWorktree<'_>, SubagentWorktreeRefusal> {
        self.worktree_at(
            named.directory.clone(),
            named.resolved.workspace.clone(),
            true,
            name,
            unrestricted,
        )
        .await
    }

    /// Finds, makes or recovers the Worktree `name` addresses in the
    /// Repository of `workspace`, from `source`: a directory named for the
    /// Subagent where `named`, and otherwise where its caller works.
    async fn worktree_at(
        &self,
        source: PathBuf,
        workspace: Workspace,
        named: bool,
        name: &str,
        unrestricted: bool,
    ) -> Result<SubagentWorktree<'_>, SubagentWorktreeRefusal> {
        let Some(repository) = workspace.repository.as_deref() else {
            return Err(if named {
                SubagentWorktreeRefusal::NamedOutsideRepository { directory: source }
            } else {
                SubagentWorktreeRefusal::OutsideRepository { directory: source }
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
                &source,
                name,
                &self.preparations.intended_destinations(),
            )
            .await
            .map_err(SubagentWorktreeRefusal::Named)?;
        if workspace
            .repository
            .as_ref()
            .is_none_or(|known| known.id != repository.id)
        {
            return Err(SubagentWorktreeRefusal::NotMade(format!(
                "{} now leads into another Repository than the one it lay in",
                source.display()
            )));
        }
        let (root, outcome, not_run) = match found {
            NamedCheckout::Reuse(root) => (root, WorktreeOutcome::Reused, Vec::new()),
            NamedCheckout::Recover { checkout, branch } => {
                let recovering = self.source_control.recover_checkout(&repository, &checkout);
                let (recovered, not_run) = self
                    .source_control
                    .making_worktree_for_agent(&source, unrestricted, recovering)
                    .await
                    .unwrap_or_else(|why| (Err(why), Vec::new()));
                recovered.map_err(|error| SubagentWorktreeRefusal::NotRecovered {
                    location: checkout.root.clone(),
                    branch,
                    error,
                })?;
                tracing::info!(
                    destination = %checkout.root.display(),
                    "Worktree recovered for a brokered Subagent"
                );
                (checkout.root, WorktreeOutcome::Recovered, not_run)
            }
            NamedCheckout::Create(plan) => {
                let mut preparation = *plan;
                // The Subagent begins there on its Delegation, so no Session
                // is left owing a first Prompt should this not finish.
                preparation.begins_no_session = true;
                let making = async {
                    let made = async {
                        self.preparations.save(&preparation)?;
                        self.create_planned_checkout(&mut preparation).await?;
                        preparation.ready = true;
                        self.preparations.save(&preparation)
                    }
                    .await;
                    if made.is_err() {
                        self.retire_where_nothing_was_made(&preparation).await;
                    }
                    made.map(|()| preparation)
                };
                let (made, not_run) = self
                    .source_control
                    .making_worktree_for_agent(&source, unrestricted, making)
                    .await
                    .map_err(SubagentWorktreeRefusal::NotMade)?;
                let preparation = made.map_err(SubagentWorktreeRefusal::NotMade)?;
                // The Worktree stands whole, and stays whatever becomes of the
                // spawn, so nothing of its making is left to resume.
                if let Err(error) = self.preparations.delete_after_admission(&preparation) {
                    tracing::warn!(
                        "A brokered Subagent's Worktree preparation intent could not be deleted: \
                         {error}"
                    );
                }
                tracing::info!(
                    destination = %preparation.destination.path.display(),
                    "Managed Worktree made for a brokered Subagent"
                );
                (
                    preparation.destination.path,
                    WorktreeOutcome::Created,
                    not_run,
                )
            }
        };
        let resolved = self.source_control.resolve(&root, None).await;
        let not_standing = || {
            SubagentWorktreeRefusal::NotMade(format!(
                "{} does not stand as a Worktree of the Repository it was made in",
                root.display()
            ))
        };
        // The Subagent begins at the root as a Session begun there would, by
        // the directory read there rather than the root as Git spells it.
        let execution_directory = resolved.execution_directory.ok_or_else(not_standing)?;
        let checkout = resolved
            .checkout
            .filter(|checkout| {
                execution_directory.path == checkout.root && resolved.workspace.id == workspace.id
            })
            .ok_or_else(not_standing)?;
        let branch = match self.source_control.observe(&checkout).await.revision {
            Some(CheckoutRevision::Branch { name, .. }) => Some(name),
            _ => None,
        };
        Ok(SubagentWorktree {
            location: BrokeredLocation {
                execution_directory,
                workspace,
                checkout: Some(checkout),
            },
            branch,
            outcome,
            not_run,
            _serial: serial,
            _mutation: mutation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path for another platform is no path this Server can read, however
    /// absolute it is there: it is refused as not absolute here, never as a
    /// home this Server cannot find.
    #[test]
    fn a_path_absolute_only_on_another_platform_is_refused_as_not_absolute_here() {
        let (here, foreign) = if cfg!(windows) {
            (r"C:\Users\ada\atlas", "/srv/atlas")
        } else {
            ("/srv/atlas", r"C:\Users\ada\atlas")
        };
        let home = PathBuf::from(if cfg!(windows) {
            r"C:\Users\ada"
        } else {
            "/home/ada"
        });
        assert_eq!(path_written(here, Some(&home)), Ok(PathBuf::from(here)));
        assert_eq!(
            path_written(foreign, Some(&home)),
            Err(SubagentDirectoryRefusal::NotAbsoluteHere {
                written: foreign.to_owned()
            })
        );
        assert_eq!(
            path_written("~/atlas", Some(&home)),
            Ok(home.join("atlas")),
            "a home of this Server's reads one beginning with ~"
        );
        assert_eq!(
            path_written("~/atlas", None),
            Err(SubagentDirectoryRefusal::Home {
                written: "~/atlas".to_owned()
            })
        );
        assert_eq!(
            path_written("~ada/atlas", Some(&home)),
            Err(SubagentDirectoryRefusal::Home {
                written: "~ada/atlas".to_owned()
            }),
            "and never another user's"
        );
    }
}

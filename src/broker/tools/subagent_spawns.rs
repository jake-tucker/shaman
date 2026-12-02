//! `spawn_subagent`: a brokered Subagent spawned on any Provider Shaman
//! hosts, beginning where its delegating Agent works or, where that Agent
//! names a Worktree of its Repository for it, at that Worktree's root.
//!
//! Everything that can refuse the spawn itself — the Agent it is to run on,
//! and the user's limits on how deep brokered Subagents nest and how many
//! work at once — is asked before any Worktree is found or made, so a spawn
//! refused for those leaves nothing behind. The spawn itself asks them again,
//! as it is made; a Worktree made for one refused then is kept, and a spawn
//! naming it again reuses it.

use serde::Serialize;
use serde_json::Value;

use super::{
    BrokerTools, SpawnArguments, ToolCall, ToolRefusal, requested_selection, spawn_refusal,
};
use crate::{
    protocol::SessionId,
    provider::{BrokeredSpawnRefusal, BrokeredSubagentRequest},
    server::operations::{SubagentWorktree, SubagentWorktreeRefusal, WorktreeOutcome},
    source_control::{BranchClash, NamedCheckoutRefusal},
};

impl BrokerTools {
    /// Answers `spawn_subagent`: spawns the Subagent the call asks for, in the
    /// Worktree it names where it names one, and answers its Session, and
    /// that Worktree as the spawn found it.
    pub(super) async fn spawn_subagent(&self, call: ToolCall) -> Result<Value, ToolRefusal> {
        let spawn = SpawnArguments::read(&call.arguments)?;
        let caller = call.caller.session_id();
        let selection = requested_selection(
            &self.model_catalog.known().await,
            &spawn.provider,
            &spawn.model,
            &spawn.options,
        )?;
        let mut request = BrokeredSubagentRequest {
            selection,
            name: spawn.name,
            description: spawn.description,
            delegation: spawn.prompt,
            location: None,
        };
        let worktree = match spawn.worktree {
            None => None,
            Some(name) => {
                if let Some(refusal) = self.providers.brokered_spawn_refusal(caller, &request) {
                    return Err(spawn_refusal(refusal));
                }
                let found = self
                    .operations
                    .worktree_for_subagent(caller, &name)
                    .await
                    .map_err(|refusal| worktree_refusal(&name, refusal))?;
                request.location = Some(found.location.clone());
                Some((name, found))
            }
        };
        let spawned = self.providers.spawn_brokered_subagent(caller, request);
        // The Worktree's locks are let go once the Subagent stands there, or
        // once its spawn was refused, which leaves the Worktree for another.
        let worktree = worktree.map(|(name, found)| SpawnedWorktree::from_found(name, found));
        let session_id = spawned.map_err(|refusal| match &worktree {
            Some(worktree) => kept_worktree_refusal(refusal, worktree),
            None => spawn_refusal(refusal),
        })?;
        Ok(serde_json::to_value(SpawnAnswer {
            session_id,
            worktree,
        })
        .expect("a spawn's answer always serializes"))
    }
}

/// What `spawn_subagent` answers: the Subagent's Session, and the Worktree it
/// begins in, where the spawn named one.
#[derive(Debug, Serialize)]
struct SpawnAnswer {
    session_id: SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<SpawnedWorktree>,
}

/// The Worktree a spawn named, as the spawn found it: its name, its root, the
/// branch it stands at — `None` where it stands at none — and whether it was
/// created, reused or recovered.
#[derive(Debug, Serialize)]
struct SpawnedWorktree {
    name: String,
    directory: std::path::PathBuf,
    branch: Option<String>,
    outcome: WorktreeOutcome,
}

impl SpawnedWorktree {
    fn from_found(name: String, found: SubagentWorktree<'_>) -> Self {
        Self {
            name,
            directory: found.location.execution_directory.path.clone(),
            branch: found.branch.clone(),
            outcome: found.outcome,
        }
    }
}

/// What a spawn refused once its Worktree was found or made tells the
/// delegating Agent: why, and that a Worktree it made or recovered stands
/// for a spawn naming it again.
fn kept_worktree_refusal(refusal: BrokeredSpawnRefusal, worktree: &SpawnedWorktree) -> ToolRefusal {
    let refused = spawn_refusal(refusal);
    match worktree.outcome {
        WorktreeOutcome::Reused => refused,
        WorktreeOutcome::Created | WorktreeOutcome::Recovered => ToolRefusal::new(format!(
            "{refused} The Worktree `{}` stands at {} all the same, and a spawn naming it again \
             works there.",
            worktree.name,
            worktree.directory.display()
        )),
    }
}

/// Why a caller in the Sidekick Workspace has no Worktree `name` for its
/// Subagent.
fn in_the_sidekick_workspace(name: &str) -> String {
    format!(
        "You work in the Sidekick Workspace, which is in no Repository, so it has no Worktree \
         `{name}` for a Subagent to work in; leave `worktree` out for the Subagent to work where \
         you do."
    )
}

/// What a delegating Agent is told of a Worktree named `name` that could not
/// be found or made for its Subagent.
fn worktree_refusal(name: &str, refusal: SubagentWorktreeRefusal) -> ToolRefusal {
    const NOT_SPAWNED: &str = "Nothing was spawned.";
    ToolRefusal::new(match refusal {
        SubagentWorktreeRefusal::CallerNotFound => format!(
            "Shaman holds your Session no longer, so no Worktree `{name}` was made. {NOT_SPAWNED}"
        ),
        SubagentWorktreeRefusal::Sidekick => format!(
            "{} To have work done in a new Worktree of a Repository, begin a Session there with \
             begin_session and \"new_worktree\": true. {NOT_SPAWNED}",
            in_the_sidekick_workspace(name)
        ),
        SubagentWorktreeRefusal::SidekicksSubagent => {
            format!("{} {NOT_SPAWNED}", in_the_sidekick_workspace(name))
        }
        SubagentWorktreeRefusal::OutsideRepository { directory } => format!(
            "You work in {}, which is in no Repository, so it has no Worktree `{name}` for a \
             Subagent to work in; leave `worktree` out for the Subagent to work where you do. \
             {NOT_SPAWNED}",
            directory.display()
        ),
        SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::NotAWorktree { location }) => {
            format!(
                "Something stands at {} that is not a Worktree of your Repository, so no \
                 Worktree `{name}` can be made there; choose another name. {NOT_SPAWNED}",
                location.display()
            )
        }
        SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::CheckedOutElsewhere {
            branch,
            location,
            at,
        }) => format!(
            "Branch `{branch}`, which the Worktree `{name}` would be recovered on at {}, is \
             checked out in the Worktree at {}, and Git checks a branch out in only one Worktree \
             at once; choose another name, or work there yourself. {NOT_SPAWNED}",
            location.display(),
            at.display()
        ),
        SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::BranchConflict {
            branch,
            existing,
            clash,
        }) => {
            let why = match clash {
                BranchClash::CaseVariant => "which differs from it only in case",
                BranchClash::Beneath => "which needs it to stand as a directory",
                BranchClash::Encloses => "which it needs to stand as a directory",
            };
            format!(
                "Git would refuse the branch `{branch}` the Worktree `{name}` takes beside the \
                 existing branch `{existing}`, {why}; choose another name. {NOT_SPAWNED}"
            )
        }
        SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::Reserved { location }) => format!(
            "An unfinished Worktree preparation means to make its Worktree at {}, so the \
             Worktree `{name}` cannot be made there; choose another name. {NOT_SPAWNED}",
            location.display()
        ),
        SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::Unavailable(reason)) => {
            format!("No Worktree `{name}` can be made in your Repository: {reason}. {NOT_SPAWNED}")
        }
        SubagentWorktreeRefusal::NotMade(error) => {
            format!("The Worktree `{name}` could not be made: {error}. {NOT_SPAWNED}")
        }
        SubagentWorktreeRefusal::NotRecovered {
            location,
            branch,
            error,
        } => format!(
            "The Worktree `{name}` could not be recovered at {} from branch `{branch}`: {error}. \
             {NOT_SPAWNED}",
            location.display()
        ),
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn rooted(path: &str) -> PathBuf {
        let root = if cfg!(windows) {
            PathBuf::from(r"C:\")
        } else {
            PathBuf::from("/")
        };
        root.join(path)
    }

    #[test]
    fn a_worktree_that_cannot_be_had_is_refused_saying_why_and_what_to_do() {
        let location = rooted("repository").join(".worktrees").join("impl-936");
        let main = rooted("repository");
        for (refusal, says) in [
            (
                SubagentWorktreeRefusal::OutsideRepository {
                    directory: rooted("notes"),
                },
                vec!["which is in no Repository", "leave `worktree` out"],
            ),
            (
                SubagentWorktreeRefusal::Sidekick,
                vec![
                    "Sidekick Workspace",
                    "begin_session and \"new_worktree\": true",
                ],
            ),
            (
                SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::NotAWorktree {
                    location: location.clone(),
                }),
                vec!["not a Worktree of your Repository", "choose another name"],
            ),
            (
                SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::CheckedOutElsewhere {
                    branch: "feature/impl-936".to_owned(),
                    location: location.clone(),
                    at: main.clone(),
                }),
                vec![
                    "Branch `feature/impl-936`",
                    "is checked out in the Worktree at",
                    "work there yourself",
                ],
            ),
            (
                SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::BranchConflict {
                    branch: "feature/impl-936".to_owned(),
                    existing: "feature/Impl-936".to_owned(),
                    clash: BranchClash::CaseVariant,
                }),
                vec!["`feature/Impl-936`", "differs from it only in case"],
            ),
            (
                SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::BranchConflict {
                    branch: "feature/impl-936".to_owned(),
                    existing: "feature/impl-936/old".to_owned(),
                    clash: BranchClash::Beneath,
                }),
                vec![
                    "`feature/impl-936/old`",
                    "which needs it to stand as a directory",
                ],
            ),
        ] {
            let refused = worktree_refusal("impl-936", refusal).to_string();
            for said in says {
                assert!(refused.contains(said), "{said:?} is said in {refused:?}");
            }
            assert!(refused.ends_with("Nothing was spawned."), "{refused}");
        }
        assert!(
            !worktree_refusal("impl-936", SubagentWorktreeRefusal::SidekicksSubagent)
                .to_string()
                .contains("begin_session"),
            "a Sidekick's Subagent is offered no begin_session"
        );
        assert!(
            worktree_refusal(
                "impl-936",
                SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::CheckedOutElsewhere {
                    branch: "feature/impl-936".to_owned(),
                    location,
                    at: main.clone(),
                }),
            )
            .to_string()
            .contains(&main.display().to_string()),
            "and saying where"
        );
    }
}

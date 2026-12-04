//! `spawn_subagent`: a brokered Subagent spawned on any Provider Shaman
//! hosts, beginning where its delegating Agent works, in another directory
//! of this Server's the Agent names where it reaches one, or, where the Agent
//! names a Worktree — of its own Repository, or of the one that directory
//! lies in — at that Worktree's root.
//!
//! Everything that can refuse the spawn itself — the Agent it is to run on,
//! the directory it is to work in, and the user's limits on how deep
//! brokered Subagents nest and how many work at once — is asked before any
//! Worktree is found or made, so a spawn refused for those leaves nothing
//! behind. The spawn itself asks the limits again, as it is made; a Worktree
//! made for one refused then is kept, and a spawn naming it again reuses it.
//!
//! What a caller may name is its profile's (ADR 0042, ADR 0095): a
//! `directory` where it reaches other directories, and an `origin` where it
//! reaches Remotes, which is checked against that Remote's own Providers and
//! carried no further here.

use serde::Serialize;
use serde_json::{Value, json};

use super::{
    BrokerProfile, BrokerTool, BrokerTools, SpawnArguments, ToolCall, ToolRefusal, origins,
    requested_selection, spawn_refusal,
};
use crate::{
    protocol::SessionId,
    provider::{BrokeredSpawnRefusal, BrokeredSubagentRequest},
    server::operations::{
        SubagentDirectoryRefusal, SubagentWorktree, SubagentWorktreeRefusal, WorktreeOutcome,
    },
    source_control::{BranchClash, NamedCheckoutRefusal},
};

/// What a caller offered what `profile` offers reads of `spawn_subagent`:
/// where its Subagents may work — another directory, a Remote — only where it
/// reaches there.
pub(super) fn spawn_subagent_description(profile: BrokerProfile) -> String {
    let directories = profile.reaches_directories();
    let remotes = BrokerTool::SpawnSubagent.takes_origin_from(profile);
    let directory = if directories {
        " Optionally \"directory\", the directory the Subagent is to work in instead of \
         where you work: an absolute path, or one beginning with ~ for the home of the \
         machine it is on, such as a Workspace's \"path\" as list_workspaces gives it. A \
         relative path is refused, as is a directory that cannot be read, one within a \
         Sidekick Workspace, and a bare Repository's root unless \"worktree\" is given."
    } else {
        ""
    };
    let origin = if remotes {
        " Optionally \"origin\", the name of a Remote as list_remotes gives it, to spawn the \
         Subagent on that machine instead, on a Provider and Model list_providers with the \
         same \"origin\" offers; \"directory\" must be given beside it, written as that \
         machine writes paths, and \"everywhere\" is refused, since a Subagent works on one \
         server. A Remote this server is not paired with, or one that does not answer, is \
         refused saying so."
    } else {
        ""
    };
    let (repository, head) = if directories {
        (
            "the Repository the Subagent works in — yours, or the one \"directory\" lies in —",
            "the commit that directory, or your HEAD where none is given, stands at",
        )
    } else {
        ("your Repository", "the commit your HEAD stands at")
    };
    let answer_directory = if remotes {
        "{\"session_id\": \"...\", \"directory\": \"...\"}: the id of the Subagent's own \
         Session and the directory it works in, beside \"origin\", the Remote it works on, \
         where it works on one,"
    } else {
        "{\"session_id\": \"...\", \"directory\": \"...\"}: the id of the Subagent's own \
         Session and the directory it works in,"
    };
    let outside = if directories {
        "where the Subagent would work outside a Repository"
    } else {
        "where you work outside a Repository"
    };
    format!(
        "Spawn a Subagent on any Provider Shaman hosts, your own or another, to do a piece of \
         work for you; it answers at once while the Subagent works on its own. Call \
         list_providers first to learn which Providers, Models and Model Options may be chosen. \
         Takes \"provider\" and \"model\", ids as list_providers gives them; \"options\", an \
         object from Model Option id to a choice id for a \"select\" option or true or false \
         for a \"toggle\" option, where any option left out takes the Model's default; \
         \"name\", a short name for the Subagent, such as the kind of work it does; \
         \"description\", a few words on what it is asked to do, which titles its Session; and \
         \"prompt\", everything it needs to do the work, since it sees none of your \
         conversation.{directory}{origin} Optionally \"worktree\", the name of a Worktree of \
         {repository} for the Subagent to work in, at its root. Given, Shaman makes it now on a \
         new branch from {head}, without uncommitted changes, unless a Worktree of that name \
         stands already, which the Subagent then shares as it stands, uncommitted changes and \
         all, or its branch survives without one, which Shaman checks out there again. A name \
         is lowercase words joined by hyphens, at most five words and 32 characters; another is \
         refused, naming the shape it would take. Left out, the Subagent works in the same \
         directory and checkout as you, or in the directory given. Answers with JSON of the \
         shape {answer_directory} and, given \"worktree\", \"worktree\": {{\"name\": \"...\", \
         \"directory\": \"...\", \"branch\": \"...\", \"outcome\": \"...\"}}: \"outcome\" is \
         \"created\", \"reused\" or \"recovered\", and \"branch\" is null where the Worktree \
         stands at no branch. If you meant a fresh Worktree and \"outcome\" is not \
         \"created\", the name was taken, so choose another. The Subagent stands as a row in \
         your Transcript while it works and once it settles. A Provider that is turned off or \
         cannot be used now, a Model it does not offer, or an option value the Model does not \
         take is refused, saying what was wrong. So is a spawn that would pass the user's \
         limits on how deep Subagents spawned this way nest or how many work at once beneath \
         the top-level Session; it is never queued. A \"worktree\" is refused {outside}, and \
         where its branch is checked out elsewhere, saying where."
    )
}

/// The JSON Schema of `spawn_subagent`'s arguments, as a caller offered what
/// `profile` offers may give them.
pub(super) fn spawn_subagent_schema(profile: BrokerProfile) -> Value {
    let mut properties = json!({
        "provider": {
            "type": "string",
            "description": "The id of the Provider to run the Subagent on, as list_providers \
                gives it.",
        },
        "model": {
            "type": "string",
            "description": "The id of one of that Provider's Models, as list_providers gives it.",
        },
        "options": {
            "type": "object",
            "description": "Model Option id to value: a choice id for a select option, true or \
                false for a toggle. Options left out take the Model's defaults.",
            "additionalProperties": { "type": ["string", "boolean"] },
        },
        "name": {
            "type": "string",
            "description": "A short name for the Subagent, such as the kind of work it does.",
        },
        "description": {
            "type": "string",
            "description": "A few words on what the Subagent is asked to do.",
        },
        "prompt": {
            "type": "string",
            "description": "Everything the Subagent needs to do the work; it sees none of your \
                conversation.",
        },
        "worktree": {
            "type": "string",
            "description": "Optionally, the name of a Worktree of the Repository the Subagent \
                works in for it to work in, at its root: lowercase words joined by hyphens, at \
                most five words and 32 characters. Shaman makes it, or reuses or recovers the \
                one of that name. Left out, the Subagent works where you do, or in the \
                directory given.",
        },
    });
    let Value::Object(listed) = &mut properties else {
        unreachable!("the properties are a JSON object");
    };
    if profile.reaches_directories() {
        listed.insert(
            "directory".to_owned(),
            json!({
                "type": "string",
                "description": "Optionally, the directory for the Subagent to work in instead \
                    of where you work: an absolute path, or one beginning with ~, such as a \
                    Workspace's path as list_workspaces gives it. Never a relative path, nor \
                    within a Sidekick Workspace.",
            }),
        );
    }
    if BrokerTool::SpawnSubagent.takes_origin_from(profile) {
        listed.insert(
            "origin".to_owned(),
            origins::remote_property(
                "to spawn the Subagent on, with \"directory\" written as that machine writes \
                 paths",
            ),
        );
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": SpawnArguments::REQUIRED,
        "additionalProperties": false,
    })
}

impl BrokerTools {
    /// Answers `spawn_subagent`: spawns the Subagent the call asks for —
    /// in the directory it names, and in the Worktree it names, where it
    /// names either — and answers its Session, where it works, and that
    /// Worktree as the spawn found it.
    pub(super) async fn spawn_subagent(&self, call: ToolCall) -> Result<Value, ToolRefusal> {
        let spawn = SpawnArguments::read(call.profile, &call.arguments)?;
        if let Some(origin) = &spawn.origin {
            return self.spawn_remote_subagent(origin, &spawn).await;
        }
        let caller = call.caller.session_id();
        let selection = requested_selection(
            &self.model_catalog.known().await,
            &spawn.provider,
            &spawn.model,
            &spawn.options,
        )?;
        let named = match &spawn.directory {
            None => None,
            Some(written) => Some(
                self.operations
                    .directory_for_subagent(written)
                    .await
                    .map_err(directory_refusal)?,
            ),
        };
        let mut request = BrokeredSubagentRequest {
            selection,
            name: spawn.name,
            description: spawn.description,
            delegation: spawn.prompt,
            location: None,
        };
        let worktree = match spawn.worktree {
            None => {
                if let Some(named) = &named {
                    request.location = Some(named.location().map_err(directory_refusal)?);
                }
                None
            }
            Some(name) => {
                if let Some(refusal) = self.providers.brokered_spawn_refusal(caller, &request) {
                    return Err(spawn_refusal(refusal));
                }
                let found = self
                    .operations
                    .worktree_for_subagent(caller, named.as_ref(), &name)
                    .await
                    .map_err(|refusal| {
                        worktree_refusal(&name, refusal, call.profile.reaches_directories())
                    })?;
                request.location = Some(found.location.clone());
                Some((name, found))
            }
        };
        let directory = request.location.as_ref().map_or_else(
            || {
                self.sessions
                    .session(caller)
                    .map(|session| session.execution_directory.path)
                    .unwrap_or_default()
            },
            |location| location.execution_directory.path.clone(),
        );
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
            origin: None,
            directory,
            worktree,
        })
        .expect("a spawn's answer always serializes"))
    }

    /// Answers `spawn_subagent` naming the Remote `origin`: what the spawn
    /// asks is checked against that Remote's own Providers, as list_providers
    /// with the same `origin` offers them, and the Remote is asked nothing
    /// more — spawning on a Remote is carried no further by this server, which
    /// says so, so nothing is spawned anywhere.
    async fn spawn_remote_subagent(
        &self,
        origin: &str,
        spawn: &SpawnArguments,
    ) -> Result<Value, ToolRefusal> {
        let catalog = self
            .operations
            .remote_model_catalog(origin)
            .await
            .map_err(|refusal| origins::origin_refusal(refusal, "Nothing was spawned."))?;
        requested_selection(&catalog, &spawn.provider, &spawn.model, &spawn.options)?;
        Err(ToolRefusal::new(format!(
            "This Shaman server cannot yet spawn a Subagent on the Remote `{origin}`, so nothing \
             was spawned; spawn it on this server instead, leaving `origin` out."
        )))
    }
}

/// What `spawn_subagent` answers: the Subagent's Session, the Remote it
/// works on where it works on one, the directory it works in, and the
/// Worktree it begins in, where the spawn named one.
#[derive(Debug, Serialize)]
struct SpawnAnswer {
    session_id: SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    directory: std::path::PathBuf,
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

/// What a delegating Agent is told of a directory it named that could not
/// be had for its Subagent.
fn directory_refusal(refusal: SubagentDirectoryRefusal) -> ToolRefusal {
    ToolRefusal::new(match refusal {
        SubagentDirectoryRefusal::Home { written } => format!(
            "Shaman reads a `directory` beginning with ~ only against the home of the user this \
             server runs as, and cannot read `{written}` so; give its absolute path. Nothing was \
             spawned."
        ),
        SubagentDirectoryRefusal::NotAbsoluteHere { written } => format!(
            "`{written}` is not an absolute path on this server, which reads only its own; give \
             the whole path as this machine writes it, such as a workspace's \"path\" as \
             list_workspaces gives it. Nothing was spawned."
        ),
        SubagentDirectoryRefusal::Unreadable { written, reason } => format!(
            "No directory Shaman can read stands at `{written}`: {}. Nothing was spawned.",
            reason.trim_end_matches('.')
        ),
        SubagentDirectoryRefusal::SidekickWorkspace { directory } => format!(
            "{} lies within the Sidekick Workspace, where no Subagent is sent to work; choose \
             a directory outside it. Nothing was spawned.",
            directory.display()
        ),
        SubagentDirectoryRefusal::BareRepository { directory } => format!(
            "{} is the root of a bare Repository, where nothing works but in a Worktree; give \
             `worktree` beside it for the Subagent to work in a Worktree of that Repository. \
             Nothing was spawned.",
            directory.display()
        ),
    })
}

/// Why a caller in the Sidekick Workspace, which named no directory, has no
/// Worktree `name` for its Subagent: and, where it may name one,
/// `offers_directory`, which to name.
fn in_the_sidekick_workspace(name: &str, offers_directory: bool) -> String {
    if offers_directory {
        format!(
            "You work in the Sidekick Workspace, which is in no Repository, so it has no \
             Worktree `{name}` for a Subagent to work in; give `directory`, a directory of the \
             Repository the Worktree is to be made in, beside `worktree`, or leave `worktree` \
             out for the Subagent to work where you do."
        )
    } else {
        format!(
            "You work in the Sidekick Workspace, which is in no Repository, so it has no \
             Worktree `{name}` for a Subagent to work in; leave `worktree` out for the Subagent \
             to work where you do."
        )
    }
}

/// What a delegating Agent is told of a Worktree named `name` that could not
/// be found or made for its Subagent, where it may name a directory to find
/// one in as `offers_directory` says.
fn worktree_refusal(
    name: &str,
    refusal: SubagentWorktreeRefusal,
    offers_directory: bool,
) -> ToolRefusal {
    const NOT_SPAWNED: &str = "Nothing was spawned.";
    ToolRefusal::new(match refusal {
        SubagentWorktreeRefusal::CallerNotFound => format!(
            "Shaman holds your Session no longer, so no Worktree `{name}` was made. {NOT_SPAWNED}"
        ),
        SubagentWorktreeRefusal::Sidekick | SubagentWorktreeRefusal::SidekicksSubagent => {
            format!(
                "{} {NOT_SPAWNED}",
                in_the_sidekick_workspace(name, offers_directory)
            )
        }
        SubagentWorktreeRefusal::OutsideRepository { directory } => format!(
            "You work in {}, which is in no Repository, so it has no Worktree `{name}` for a \
             Subagent to work in; leave `worktree` out for the Subagent to work where you do. \
             {NOT_SPAWNED}",
            directory.display()
        ),
        SubagentWorktreeRefusal::NamedOutsideRepository { directory } => format!(
            "{} is in no Repository, so it has no Worktree `{name}` for a Subagent to work in; \
             leave `worktree` out for the Subagent to work in that directory itself. \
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
            format!("No Worktree `{name}` can be made in that Repository: {reason}. {NOT_SPAWNED}")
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
                vec!["Sidekick Workspace"],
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
            let refused = worktree_refusal("impl-936", refusal, false).to_string();
            for said in says {
                assert!(refused.contains(said), "{said:?} is said in {refused:?}");
            }
            assert!(refused.ends_with("Nothing was spawned."), "{refused}");
        }
        assert!(
            worktree_refusal(
                "impl-936",
                SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::CheckedOutElsewhere {
                    branch: "feature/impl-936".to_owned(),
                    location,
                    at: main.clone(),
                }),
                false,
            )
            .to_string()
            .contains(&main.display().to_string()),
            "and saying where"
        );
    }
}

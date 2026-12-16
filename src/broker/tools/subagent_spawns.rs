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
//! spawns the Subagent there, its Remote reading the directory it names
//! (ADR-0095).

use serde::Serialize;
use serde_json::{Value, json};

use super::{
    BrokerProfile, BrokerTool, BrokerTools, SpawnArguments, ToolCall, ToolRefusal, origins,
    requested_selection, spawn_refusal,
};
use crate::{
    protocol::{SessionId, WorktreeOutcome},
    provider::{BrokeredSpawnRefusal, BrokeredSubagentRequest},
    server::operations::{
        OriginRefusal, RemoteSpawnAsk, RemoteSpawnRefusal, SubagentDirectoryRefusal,
        SubagentWorktree, SubagentWorktreeRefusal,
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
        " Optionally \"directory\", the directory the subagent is to work in instead of \
         where you work: an absolute path, or one beginning with ~ for the home of the \
         machine it is on, such as a workspace's \"path\" as list_workspaces gives it. A \
         relative path is refused, as is a directory that cannot be read, one within a \
         sidekick workspace, and a bare repository's root unless \"worktree\" is given."
    } else {
        ""
    };
    let origin = if remotes {
        " Optionally \"origin\", the name of a remote as list_remotes gives it, to spawn the \
         subagent on that machine instead, on a provider and model list_providers with the \
         same \"origin\" offers; \"directory\" must be given beside it, written as that \
         machine writes paths, and \"everywhere\" is refused, since a subagent works on one \
         server. A remote this server is not paired with, or one that does not answer, is \
         refused saying so."
    } else {
        ""
    };
    let (repository, head) = if directories {
        (
            "the repository the subagent works in — yours, or the one \"directory\" lies in —",
            "the commit that directory, or your HEAD where none is given, stands at",
        )
    } else {
        ("your repository", "the commit your HEAD stands at")
    };
    let answer_directory = if remotes {
        "{\"session_id\": \"...\", \"directory\": \"...\"}: the id of the subagent's own \
         session and the directory it works in, beside \"origin\", the remote it works on, \
         where it works on one,"
    } else {
        "{\"session_id\": \"...\", \"directory\": \"...\"}: the id of the subagent's own \
         session and the directory it works in,"
    };
    let outside = if directories {
        "where the subagent would work outside a repository"
    } else {
        "where you work outside a repository"
    };
    format!(
        "Spawn a subagent on any provider Shaman hosts, your own or another, to do a piece of \
         work for you; it answers at once while the subagent works on its own. Call \
         list_providers first to learn which providers, models and model options may be chosen. \
         Takes \"provider\" and \"model\", ids as list_providers gives them; \"options\", an \
         object from model option id to a choice id for a \"select\" option or true or false \
         for a \"toggle\" option, where any option left out takes the model's default; \
         \"name\", a short name for the subagent, such as the kind of work it does; \
         \"description\", a few words on what it is asked to do, which titles its session; and \
         \"prompt\", everything it needs to do the work, since it sees none of your \
         conversation.{directory}{origin} Optionally \"worktree\", the name of a worktree of \
         {repository} for the subagent to work in, at its root. Given, Shaman makes it now on a \
         new branch from {head}, without uncommitted changes, unless a worktree of that name \
         stands already, which the subagent then shares as it stands, uncommitted changes and \
         all, or its branch survives without one, which Shaman checks out there again. A name \
         is lowercase words joined by hyphens, at most five words and 32 characters; another is \
         refused, naming the shape it would take. Left out, the subagent works in the same \
         directory and checkout as you, or in the directory given. Answers with JSON of the \
         shape {answer_directory} and, given \"worktree\", \"worktree\": {{\"name\": \"...\", \
         \"directory\": \"...\", \"branch\": \"...\", \"outcome\": \"...\"}}: \"outcome\" is \
         \"created\", \"reused\" or \"recovered\", and \"branch\" is null where the worktree \
         stands at no branch. If you meant a fresh worktree and \"outcome\" is not \
         \"created\", the name was taken, so choose another; and where the repository has a \
         hook or a checkout filter that was not run as the worktree was made, \"note\" says so. \
         The subagent stands as a row in \
         your transcript while it works and once it settles. A provider that is turned off or \
         cannot be used now, a model it does not offer, or an option value the model does not \
         take is refused, saying what was wrong. So is a spawn that would pass the user's \
         limits on how deep subagents spawned this way nest or how many work at once beneath \
         the top-level session; it is never queued. A \"worktree\" is refused {outside}, and \
         where its branch is checked out elsewhere, saying where. \
         Investigate inactivity notices with read_subagent. Silence alone can be normal. \
         For slow work set \"inactivity_timeout_seconds\" (at least 60) here or adjust it with \
         send_to_subagent. Consider intervening if repeated notices show no progress."
    )
}

/// The JSON Schema of `spawn_subagent`'s arguments, as a caller offered what
/// `profile` offers may give them.
pub(super) fn spawn_subagent_schema(profile: BrokerProfile) -> Value {
    let mut properties = json!({
        "inactivity_timeout_seconds": super::inactivity_property(),
        "provider": {
            "type": "string",
            "description": "The id of the provider to run the subagent on, as list_providers \
                gives it.",
        },
        "model": {
            "type": "string",
            "description": "The id of one of that provider's models, as list_providers gives it.",
        },
        "options": {
            "type": "object",
            "description": "Model option id to value: a choice id for a select option, true or \
                false for a toggle. Options left out take the model's defaults.",
            "additionalProperties": { "type": ["string", "boolean"] },
        },
        "name": {
            "type": "string",
            "description": "A short name for the subagent, such as the kind of work it does.",
        },
        "description": {
            "type": "string",
            "description": "A few words on what the subagent is asked to do.",
        },
        "prompt": {
            "type": "string",
            "description": "Everything the subagent needs to do the work; it sees none of your \
                conversation.",
        },
        "worktree": {
            "type": "string",
            "description": "Optionally, the name of a worktree of the repository the subagent \
                works in for it to work in, at its root: lowercase words joined by hyphens, at \
                most five words and 32 characters. Shaman makes it, or reuses or recovers the \
                one of that name. Left out, the subagent works where you do, or in the \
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
                "description": "Optionally, the directory for the subagent to work in instead \
                    of where you work: an absolute path, or one beginning with ~, such as a \
                    workspace's path as list_workspaces gives it. Never a relative path, nor \
                    within a sidekick workspace.",
            }),
        );
    }
    if BrokerTool::SpawnSubagent.takes_origin_from(profile) {
        listed.insert(
            "origin".to_owned(),
            origins::remote_property(
                "to spawn the subagent on, with \"directory\" written as that machine writes \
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
        let seconds = super::inactivity_interval(&call.arguments)?;
        let caller = call.caller.delegates_as();
        if let Some(origin) = spawn.origin.clone() {
            return self
                .spawn_remote_subagent(caller, &origin, spawn, seconds)
                .await;
        }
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
        self.sessions
            .configure_interval(caller, session_id, seconds);
        Ok(serde_json::to_value(SpawnAnswer {
            session_id,
            origin: None,
            directory,
            worktree,
        })
        .expect("a spawn's answer always serializes"))
    }

    /// Answers `spawn_subagent` naming the Remote `origin` (ADR-0095): what
    /// the spawn asks is checked against that Remote's own Providers, as
    /// list_providers with the same `origin` offers them, and the Remote
    /// spawns it there, beneath `caller`, in the directory it names read as
    /// that Remote reads paths, and in the Worktree it names there.
    async fn spawn_remote_subagent(
        &self,
        caller: SessionId,
        origin: &str,
        spawn: SpawnArguments,
        seconds: Option<u64>,
    ) -> Result<Value, ToolRefusal> {
        let catalog = self
            .operations
            .remote_model_catalog(origin)
            .await
            .map_err(|refusal| origins::origin_refusal(refusal, "Nothing was spawned."))?;
        let selection =
            requested_selection(&catalog, &spawn.provider, &spawn.model, &spawn.options)?;
        let spawned = self
            .operations
            .spawn_remote_subagent(
                caller,
                origin,
                RemoteSpawnAsk {
                    selection,
                    name: spawn.name,
                    description: spawn.description,
                    delegation: spawn.prompt,
                    directory: spawn.directory.unwrap_or_default(),
                    worktree: spawn.worktree,
                },
            )
            .await
            .map_err(|refusal| remote_spawn_refusal(origin, refusal))?;
        self.sessions
            .configure_interval(caller, spawned.session_id, seconds);
        let response = spawned.response;
        Ok(serde_json::to_value(SpawnAnswer {
            session_id: spawned.session_id,
            origin: Some(origin.to_owned()),
            directory: response.execution_directory.path,
            worktree: response.worktree.map(|worktree| SpawnedWorktree {
                name: worktree.name,
                directory: worktree.directory,
                // A Remote names no branch as an empty one.
                branch: Some(worktree.branch).filter(|branch| !branch.is_empty()),
                outcome: worktree.outcome,
                note: not_run_for_you(&worktree.not_run),
            }),
        })
        .expect("a spawn's answer always serializes"))
    }
}

/// What a delegating Agent is told of a spawn on the Remote `origin` that
/// was refused.
fn remote_spawn_refusal(origin: &str, refusal: RemoteSpawnRefusal) -> ToolRefusal {
    match refusal {
        RemoteSpawnRefusal::CallerNotFound => ToolRefusal::new(
            "The Session calling the Broker no longer exists on this Shaman server. Nothing was \
             spawned.",
        ),
        RemoteSpawnRefusal::Capped(cap) => spawn_refusal(BrokeredSpawnRefusal::Capped(cap)),
        RemoteSpawnRefusal::Refused(reason) => ToolRefusal::new(reason),
        RemoteSpawnRefusal::Storage(error) => ToolRefusal::new(format!(
            "Shaman could not record the subagent the remote `{origin}` spawned, so it is being \
             deleted there: {error}. Spawn it again."
        )),
        RemoteSpawnRefusal::Origin(OriginRefusal::UnknownRemote(name)) => {
            ToolRefusal::new(origins::unknown_remote(&name))
        }
        // Where it may have begun one before its answer was lost, that is
        // deleted there once it answers; where nothing was done there,
        // nothing is.
        RemoteSpawnRefusal::Origin(OriginRefusal::Silent(silent)) if silent.may_have_acted() => {
            ToolRefusal::new(format!(
                "{silent} No subagent was spawned for you: whatever it may have begun there is \
                 deleted once it answers. Spawn it again, or spawn it on this server, leaving \
                 `origin` out."
            ))
        }
        RemoteSpawnRefusal::Origin(OriginRefusal::Silent(silent)) => ToolRefusal::new(format!(
            "{silent} No subagent was spawned. Spawn it again later, or spawn it on this server, \
             leaving `origin` out."
        )),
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
    /// What its Repository would have had run as it was made and was not,
    /// where there was any such thing.
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

impl SpawnedWorktree {
    fn from_found(name: String, found: SubagentWorktree<'_>) -> Self {
        Self {
            name,
            directory: found.location.execution_directory.path.clone(),
            branch: found.branch.clone(),
            outcome: found.outcome.into(),
            note: not_run_for_you(&found.not_run),
        }
    }
}

/// The most of what was not run that an answer names, and the most characters
/// of each, which may be a name somebody chose, at a Remote too.
const MOST_NOT_RUN: usize = 10;
const NOT_RUN_CHARS: usize = 120;

/// What the Agent that asked for a Worktree is told of what its Repository
/// would have had run as it was made; none where there was nothing.
pub(super) fn not_run_for_you(not_run: &[String]) -> Option<String> {
    if not_run.is_empty() {
        return None;
    }
    let named = not_run
        .iter()
        .take(MOST_NOT_RUN)
        .map(|program| crate::forge::hygiene::clean_line(program, NOT_RUN_CHARS))
        .collect::<Vec<_>>()
        .join(" and ");
    Some(format!(
        "The repository has {named}, not run as this worktree was made. Whatever that sets up is \
         missing here: run it from the worktree if the work needs it."
    ))
}

/// What a spawn refused once its Worktree was found or made tells the
/// delegating Agent: why, and that a Worktree it made or recovered stands
/// for a spawn naming it again.
fn kept_worktree_refusal(refusal: BrokeredSpawnRefusal, worktree: &SpawnedWorktree) -> ToolRefusal {
    let refused = spawn_refusal(refusal);
    match worktree.outcome {
        WorktreeOutcome::Reused | WorktreeOutcome::Unknown => refused,
        WorktreeOutcome::Created | WorktreeOutcome::Recovered => ToolRefusal::new(format!(
            "{refused} The worktree `{}` stands at {} all the same, and a spawn naming it again \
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
            "{} lies within the sidekick workspace, where no subagent is sent to work; choose \
             a directory outside it. Nothing was spawned.",
            directory.display()
        ),
        SubagentDirectoryRefusal::BareRepository { directory } => format!(
            "{} is the root of a bare repository, where nothing works but in a worktree; give \
             `worktree` beside it for the subagent to work in a worktree of that repository. \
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
            "You work in the sidekick workspace, which is in no repository, so it has no \
             worktree `{name}` for a subagent to work in; give `directory`, a directory of the \
             repository the worktree is to be made in, beside `worktree`, or leave `worktree` \
             out for the subagent to work where you do."
        )
    } else {
        format!(
            "You work in the sidekick workspace, which is in no repository, so it has no \
             worktree `{name}` for a subagent to work in; leave `worktree` out for the subagent \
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
            "Shaman holds your session no longer, so no worktree `{name}` was made. {NOT_SPAWNED}"
        ),
        SubagentWorktreeRefusal::Sidekick | SubagentWorktreeRefusal::SidekicksSubagent => {
            format!(
                "{} {NOT_SPAWNED}",
                in_the_sidekick_workspace(name, offers_directory)
            )
        }
        SubagentWorktreeRefusal::OutsideRepository { directory } => format!(
            "You work in {}, which is in no repository, so it has no worktree `{name}` for a \
             subagent to work in; leave `worktree` out for the subagent to work where you do. \
             {NOT_SPAWNED}",
            directory.display()
        ),
        SubagentWorktreeRefusal::NamedOutsideRepository { directory } => format!(
            "{} is in no repository, so it has no worktree `{name}` for a subagent to work in; \
             leave `worktree` out for the subagent to work in that directory itself. \
             {NOT_SPAWNED}",
            directory.display()
        ),
        SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::NotAWorktree { location }) => {
            format!(
                "Something stands at {} that is not a worktree of your repository, so no \
                 worktree `{name}` can be made there; choose another name. {NOT_SPAWNED}",
                location.display()
            )
        }
        SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::CheckedOutElsewhere {
            branch,
            location,
            at,
        }) => format!(
            "Branch `{branch}`, which the worktree `{name}` would be recovered on at {}, is \
             checked out in the worktree at {}, and Git checks a branch out in only one worktree \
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
                "Git would refuse the branch `{branch}` the worktree `{name}` takes beside the \
                 existing branch `{existing}`, {why}; choose another name. {NOT_SPAWNED}"
            )
        }
        SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::Reserved { location }) => format!(
            "An unfinished worktree preparation means to make its worktree at {}, so the \
             worktree `{name}` cannot be made there; choose another name. {NOT_SPAWNED}",
            location.display()
        ),
        SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::Unavailable(reason)) => {
            format!("No worktree `{name}` can be made in that repository: {reason}. {NOT_SPAWNED}")
        }
        SubagentWorktreeRefusal::NotMade(error) => {
            format!("The worktree `{name}` could not be made: {error}. {NOT_SPAWNED}")
        }
        SubagentWorktreeRefusal::NotRecovered {
            location,
            branch,
            error,
        } => format!(
            "The worktree `{name}` could not be recovered at {} from branch `{branch}`: {error}. \
             {NOT_SPAWNED}",
            location.display()
        ),
    })
}

/// What the delegating Agent on a Peer spawning a remote brokered Subagent
/// here is told of the directory it named, refused: as this Server's own
/// Broker tells one of its own (ADR-0095).
pub(crate) fn refused_directory_words(refusal: SubagentDirectoryRefusal) -> String {
    directory_refusal(refusal).0
}

/// What the delegating Agent on a Peer spawning a remote brokered Subagent
/// here is told of the Worktree `name` it named, refused, having named a
/// directory beside it.
pub(crate) fn refused_worktree_words(name: &str, refusal: SubagentWorktreeRefusal) -> String {
    worktree_refusal(name, refusal, true).0
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::server::operations::SilentRemote;

    /// A spawn a remote may have begun before its answer was lost is told
    /// that what it began goes; one never asked of it is told only that
    /// nothing was spawned, naming the remote in lowercase either way.
    #[test]
    fn a_spawn_refused_by_a_silent_remote_speaks_of_deleting_only_what_it_may_have_begun() {
        let refused = |silent| {
            remote_spawn_refusal(
                "studio",
                RemoteSpawnRefusal::Origin(OriginRefusal::Silent(silent)),
            )
            .0
        };
        let never_asked = refused(SilentRemote::behind("studio"));
        assert!(
            never_asked.starts_with("The remote `studio` "),
            "{never_asked}"
        );
        assert!(
            never_asked.ends_with(
                "nothing was asked of it; it works again once Shaman there is updated. No \
                 subagent was spawned. Spawn it again later, or spawn it on this server, \
                 leaving `origin` out."
            ),
            "{never_asked}"
        );
        assert!(!never_asked.contains("deleted"), "{never_asked}");
        let may_have_begun = refused(SilentRemote::broke_off("studio"));
        assert!(
            may_have_begun.starts_with("The remote `studio` "),
            "{may_have_begun}"
        );
        assert!(
            may_have_begun.contains("whatever it may have begun there is deleted once it answers"),
            "{may_have_begun}"
        );
    }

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
                vec!["which is in no repository", "leave `worktree` out"],
            ),
            (
                SubagentWorktreeRefusal::Sidekick,
                vec!["sidekick workspace"],
            ),
            (
                SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::NotAWorktree {
                    location: location.clone(),
                }),
                vec!["not a worktree of your repository", "choose another name"],
            ),
            (
                SubagentWorktreeRefusal::Named(NamedCheckoutRefusal::CheckedOutElsewhere {
                    branch: "feature/impl-936".to_owned(),
                    location: location.clone(),
                    at: main.clone(),
                }),
                vec![
                    "Branch `feature/impl-936`",
                    "is checked out in the worktree at",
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

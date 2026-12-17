//! What a Sidekick may still do while a Peer it has taken words of is held to
//! a Posture Ceiling below `unrestricted` (ADR-0107).
//!
//! Such a Sidekick carries on what the Peer told it, so it would reach for the
//! Peer what the Peer may not reach itself: this Server's own Remotes, which
//! the Peer never paired with, and what is its user's alone — its Settings,
//! the Memories every later Sidekick begins from, and which Repositories are
//! Cloned onto it. So it does nothing on a Remote but spawn Subagents there
//! and work with those, changes no Setting and no Memory, and Clones nothing
//! anywhere; it reads Settings and Memories as ever. What it does to the
//! Sessions here is judged by each Session's own posture, where the Session is
//! asked (see `sessions::posture`).
//!
//! Every Tool is classed here, and every call judged here once, as it is made
//! and before anything is asked of a Remote. A call by anyone else — an
//! ordinary Agent, a Sidekick's own Subagent — is judged by none of it.

use serde_json::{Map, Value};

use super::{BrokerTool, BrokerTools, ToolCall, ToolRefusal, origins};
use crate::{
    protocol::{Outlook, SessionId},
    server::operations::Origins,
    sessions::{SidekickLimit, UsersAlone},
};

/// What a Tool is to a Sidekick so held.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WhileHeld {
    /// It stays as it is, whatever it is given: it reaches no Remote, or it
    /// reaches one only to spawn a Subagent there, to learn what spawning
    /// there takes, or to work with a Subagent spawned beneath the caller.
    Stays,
    /// It stays on this Server, and on a Remote for a Session of the tree the
    /// caller spawned there, the one its `session_id` names; it is refused any
    /// other there.
    HereAndItsOwn,
    /// It stays on this Server, and is refused a Remote.
    HereAlone,
    /// It lists this Server's, and is refused a Remote; a listing of every
    /// Server's lists this one's and says why it lists no other's.
    ListsHereAlone,
    /// It is refused whatever it is given, for what it would do is the
    /// user's alone.
    Refused(UsersAlone),
}

impl BrokerTool {
    /// What the Tool is to a Sidekick held to a limit. A Tool that reaches a
    /// Remote for anything but spawning there is never [`WhileHeld::Stays`],
    /// nor is one only a Sidekick is offered that changes anything.
    pub(super) const fn while_held(self) -> WhileHeld {
        match self {
            // What spawning on a Remote takes.
            Self::SpawnSubagent
            | Self::ListRemotes
            | Self::ListProviders
            | Self::ListWorkspaces
            | Self::ReadVisualGuide
            | Self::PreviewVisual
            | Self::PublishVisual
            | Self::ExportVisual => WhileHeld::Stays,
            // The Subagents beneath the caller, wherever they work.
            Self::ReadSubagent
            | Self::SendToSubagent
            | Self::WaitSubagents
            | Self::StopSubagent => WhileHeld::Stays,
            // This Server's Settings and its Memories, read.
            Self::ListSettings
            | Self::DescribeSetting
            | Self::SearchMemory
            | Self::RecallMemory => WhileHeld::Stays,
            // What a Subagent it spawned asks is read and answered by these,
            // and would wait on the user otherwise.
            Self::ReadSession | Self::AnswerQuestionnaire => WhileHeld::HereAndItsOwn,
            // A Session or a Workspace of the one Server it names.
            Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::MoveSession
            | Self::SetWorkspaceDescription => WhileHeld::HereAlone,
            Self::ListSessions => WhileHeld::ListsHereAlone,
            Self::SetSetting => WhileHeld::Refused(UsersAlone::Settings),
            Self::StoreMemory | Self::UpdateMemory | Self::ForgetMemory => {
                WhileHeld::Refused(UsersAlone::Memories)
            }
            Self::CloneWorkspace => WhileHeld::Refused(UsersAlone::Clones),
            Self::Forge(tool) => tool.while_held(),
        }
    }
}

/// A call let through, as it is to be answered.
pub(super) enum HeldCall {
    AsAsked,
    /// A listing of every Server's, to list this one's alone and say so, its
    /// caller being held to the limit.
    ListingThisServerAlone(SidekickLimit),
}

impl BrokerTools {
    /// How `call` of `tool` is to be answered: refused, where its caller is a
    /// Sidekick held to a limit now and the call goes past it, and otherwise as
    /// it was asked, but for a listing of every Server's.
    pub(super) async fn held_call(
        &self,
        tool: BrokerTool,
        call: &ToolCall,
    ) -> Result<HeldCall, ToolRefusal> {
        if !call.profile.is_sidekick() {
            return Ok(HeldCall::AsAsked);
        }
        let sidekick = call.caller.session_id();
        let Some(limit) = self.sessions.sidekick_limit(sidekick) else {
            return Ok(HeldCall::AsAsked);
        };
        let stays = match tool.while_held() {
            WhileHeld::Stays => true,
            WhileHeld::Refused(what) => return Err(ToolRefusal::new(limit.refuses(what))),
            WhileHeld::HereAlone => {
                matches!(origins::origin(tool, &call.arguments)?, Outlook::Local)
            }
            WhileHeld::HereAndItsOwn => match origins::origin(tool, &call.arguments)? {
                Outlook::Local => true,
                Outlook::Remote(name) => match session_named(&call.arguments) {
                    Some(session_id) => {
                        self.operations
                            .stands_in_own_remote_tree(sidekick, &name, session_id)
                            .await
                    }
                    None => false,
                },
            },
            WhileHeld::ListsHereAlone => match origins::origins(tool, &call.arguments)? {
                Origins::One(Outlook::Local) => true,
                Origins::One(Outlook::Remote(_)) => false,
                Origins::Everywhere => return Ok(HeldCall::ListingThisServerAlone(limit)),
            },
        };
        if stays {
            Ok(HeldCall::AsAsked)
        } else {
            Err(ToolRefusal::new(limit.refuses_a_remote()))
        }
    }
}

/// The Session a call names by its `session_id`, read as every Tool that takes
/// one reads it; `None` where it names none, which is no Session of anyone's.
fn session_named(arguments: &Map<String, Value>) -> Option<SessionId> {
    serde_json::from_value(arguments.get("session_id")?.clone()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{BrokerProfile, BrokerRole};

    /// The classes agree with who gives a Tool an `origin`. A Tool an ordinary
    /// Agent reaching Remotes gives one is what spawning there takes, and
    /// stays; a Tool only a Sidekick gives one is held to this Server, or
    /// refused on every one.
    #[test]
    fn a_tool_reaching_a_remote_for_anything_but_spawning_is_held_to_this_server() {
        let agent = BrokerProfile::new(BrokerRole::Agent, true);
        assert!(agent.reaches_remotes());
        for tool in BrokerTool::ALL {
            if tool.takes_origin_from(agent) {
                assert_eq!(tool.while_held(), WhileHeld::Stays, "{}", tool.name());
            } else if tool.takes_origin_from(BrokerProfile::SIDEKICK) {
                assert_ne!(tool.while_held(), WhileHeld::Stays, "{}", tool.name());
            }
        }
    }

    /// What only a Sidekick is offered and changes something is held to this
    /// Server's Sessions and Workspaces or refused, and nothing that only reads
    /// is refused outright.
    #[test]
    fn a_tool_of_a_sidekicks_own_that_changes_anything_never_stays_as_it_is() {
        for tool in BrokerTool::ALL {
            let class = tool.while_held();
            if tool.is_sidekicks() && !tool.is_read_only() {
                assert_ne!(class, WhileHeld::Stays, "{}", tool.name());
            }
            if tool.is_read_only() {
                assert!(!matches!(class, WhileHeld::Refused(_)), "{}", tool.name());
            }
        }
    }
}

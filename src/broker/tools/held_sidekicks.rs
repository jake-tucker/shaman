//! What a Sidekick may still do while a Peer it has taken words of is held to
//! a Posture Ceiling below `unrestricted` (ADR-0107).
//!
//! Such a Sidekick carries on what the Peer told it, so it would reach for the
//! Peer what the Peer may not reach itself: this Server's own Remotes, which
//! the Peer never paired with, and this Server's Settings. So it does nothing
//! on a Remote but spawn Subagents there and work with those, and changes no
//! Setting. What it does to the Sessions here is judged by each Session's own
//! posture, where the Session is asked (see `sessions::posture`).
//!
//! Every Tool is classed here, and every call judged here once, as it is made
//! and before anything is asked of a Remote. A call by anyone else — an
//! ordinary Agent, a Sidekick's own Subagent — is judged by none of it.

use serde_json::{Map, Value};

use super::{BrokerTool, BrokerTools, ToolCall, ToolRefusal, origins};
use crate::{
    protocol::{Outlook, SessionId},
    server::operations::Origins,
    sessions::SidekickLimit,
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
    /// It changes this Server's Settings, and is refused.
    RefusedSettings,
}

impl BrokerTool {
    /// What the Tool is to a Sidekick held to a limit. A Tool that reaches a
    /// Remote for anything but spawning there is never [`WhileHeld::Stays`].
    pub(super) const fn while_held(self) -> WhileHeld {
        match self {
            // What spawning on a Remote takes.
            Self::SpawnSubagent
            | Self::ListRemotes
            | Self::ListProviders
            | Self::ListWorkspaces => WhileHeld::Stays,
            // The Subagents beneath the caller, wherever they work.
            Self::ReadSubagent
            | Self::SendToSubagent
            | Self::WaitSubagents
            | Self::StopSubagent => WhileHeld::Stays,
            // This Server's Settings read, and its Memories.
            Self::ListSettings
            | Self::DescribeSetting
            | Self::StoreMemory
            | Self::SearchMemory
            | Self::RecallMemory
            | Self::UpdateMemory
            | Self::ForgetMemory => WhileHeld::Stays,
            // What a Subagent it spawned asks is read and answered by these,
            // and would wait on the user otherwise.
            Self::ReadSession | Self::AnswerQuestionnaire => WhileHeld::HereAndItsOwn,
            // A Session or a Workspace of the one Server it names.
            Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::MoveSession
            | Self::SetWorkspaceDescription
            | Self::CloneWorkspace => WhileHeld::HereAlone,
            Self::ListSessions => WhileHeld::ListsHereAlone,
            Self::SetSetting => WhileHeld::RefusedSettings,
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
            WhileHeld::RefusedSettings => {
                return Err(ToolRefusal::new(limit.refuses_settings()));
            }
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
    /// stays; a Tool only a Sidekick gives one is held to this Server.
    #[test]
    fn a_tool_reaching_a_remote_for_anything_but_spawning_is_held_to_this_server() {
        let agent = BrokerProfile::new(BrokerRole::Agent, true);
        assert!(agent.reaches_remotes());
        for tool in BrokerTool::ALL {
            let held = matches!(
                tool.while_held(),
                WhileHeld::HereAlone | WhileHeld::HereAndItsOwn | WhileHeld::ListsHereAlone
            );
            assert_eq!(
                held,
                tool.takes_origin_from(BrokerProfile::SIDEKICK) && !tool.takes_origin_from(agent),
                "{}",
                tool.name()
            );
        }
    }
}

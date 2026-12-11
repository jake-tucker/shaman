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

use serde_json::{Value, json};

use super::{BrokerTool, BrokerTools, ToolCall, ToolRefusal, origins};
use crate::{protocol::Outlook, server::operations::Origins, sessions::SidekickLimit};

/// What a Tool is to a Sidekick so held.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WhileHeld {
    /// It stays as it is, whatever it is given: it reaches no Remote, or it
    /// reaches one only to spawn a Subagent there, to learn what spawning
    /// there takes, or to work with a Subagent spawned beneath the caller.
    Stays,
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
            // A Session or a Workspace of the one Server it names.
            Self::ReadSession
            | Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::AnswerQuestionnaire
            | Self::MoveSession
            | Self::SetWorkspaceDescription
            | Self::CloneWorkspace => WhileHeld::HereAlone,
            Self::ListSessions => WhileHeld::ListsHereAlone,
            Self::SetSetting => WhileHeld::RefusedSettings,
        }
    }
}

/// That a listing of every Server's was narrowed to this one's, and the limit
/// it was narrowed for.
pub(super) struct RemotesLeftOut(SidekickLimit);

impl RemotesLeftOut {
    /// Says so in the listing `answer`.
    pub(super) fn say_in(self, answer: &mut Value) {
        answer["remotes_left_out"] = json!(self.0.leaves_remotes_out());
    }
}

impl BrokerTools {
    /// Refuses `call` of `tool` where its caller is a Sidekick held to a limit
    /// now and that call goes past it; and narrows a listing of every
    /// Server's to this one's, answering so.
    pub(super) fn hold_sidekick(
        &self,
        tool: BrokerTool,
        call: &mut ToolCall,
    ) -> Result<Option<RemotesLeftOut>, ToolRefusal> {
        if !call.profile.is_sidekick() {
            return Ok(None);
        }
        let Some(limit) = self.sessions.sidekick_limit(call.caller.session_id()) else {
            return Ok(None);
        };
        let remote = || ToolRefusal::new(limit.refuses_a_remote());
        match tool.while_held() {
            WhileHeld::Stays => Ok(None),
            WhileHeld::RefusedSettings => Err(ToolRefusal::new(limit.refuses_settings())),
            WhileHeld::HereAlone => match origins::origin(tool, &call.arguments)? {
                Outlook::Local => Ok(None),
                Outlook::Remote(_) => Err(remote()),
            },
            WhileHeld::ListsHereAlone => match origins::origins(tool, &call.arguments)? {
                Origins::One(Outlook::Local) => Ok(None),
                Origins::One(Outlook::Remote(_)) => Err(remote()),
                Origins::Everywhere => {
                    call.arguments.remove("origin");
                    Ok(Some(RemotesLeftOut(limit)))
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The classes agree with which Tools take an `origin`: one that does is
    /// held to this Server unless spawning on a Remote takes it.
    #[test]
    fn a_tool_reaching_a_remote_for_anything_but_spawning_is_held_to_this_server() {
        for tool in BrokerTool::ALL {
            let held = matches!(
                tool.while_held(),
                WhileHeld::HereAlone | WhileHeld::ListsHereAlone
            );
            let spawns = matches!(
                tool.name(),
                "spawn_subagent" | "list_providers" | "list_workspaces"
            );
            assert_eq!(held, tool.takes_origin() && !spawns, "{}", tool.name());
        }
    }
}

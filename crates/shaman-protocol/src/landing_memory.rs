//! What this machine's own Server remembers was chosen on the Landing, for
//! every Client of this machine (ADR-0129): the machine last chosen, the
//! Workspace last chosen on each, and one Agent Selection for all of them.
//!
//! It is administration of this machine. It crosses the loopback wire alone:
//! no Peer reads it or writes it, and nothing that crosses a Pairing names it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{AgentSelection, Remote, WorkspaceId};

/// Where a Client's own Server is told of a [`LandingChoice`].
pub const LANDING_MEMORY_PATH: &str = "/v1/landing-memory";

/// What is remembered of the Landing, as a [`LandingMemory`]: pushed to the
/// Server's own Clients once, after the Remotes, as each one's stream opens.
/// A choice made while a Client runs is no news to another, whose Landing it
/// never moves, so nothing is pushed as one is remembered.
pub const LANDING_MEMORY_EVENT: &str = "landing_memory";

/// A machine the Landing may stand on, as it is remembered: a Remote by the
/// fingerprint of its identity key, so renaming it keeps what is remembered
/// of it and pairing its name to another key inherits none of it.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingMachine {
    #[default]
    ThisMachine,
    Remote {
        fingerprint: String,
    },
}

/// The Workspace last chosen on `machine`. Its path is remembered beside its
/// identity since one chosen by its directory need not be among those its
/// Server lists.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LandingWorkspace {
    pub machine: LandingMachine,
    pub workspace_id: WorkspaceId,
    pub path: PathBuf,
}

/// One choice made on the Landing, as a Client hands it to its own Server to
/// remember.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingChoice {
    Machine(LandingMachine),
    Workspace(LandingWorkspace),
    AgentSelection(AgentSelection),
}

impl LandingChoice {
    /// The machine this choice names, where it names one.
    pub fn machine(&self) -> Option<&LandingMachine> {
        match self {
            Self::Machine(machine) => Some(machine),
            Self::Workspace(workspace) => Some(&workspace.machine),
            Self::AgentSelection(_) => None,
        }
    }
}

/// Everything remembered of the Landing.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct LandingMemory {
    /// The machine last chosen: this one until another is.
    pub machine: LandingMachine,
    /// What the Remote last chosen was called when this Server last knew it,
    /// which is all there is to name it by once its Pairing has gone.
    pub remote_name: Option<String>,
    /// The Workspace last chosen on each machine, one for each at most.
    pub workspaces: Vec<LandingWorkspace>,
    /// The Agent Selection last chosen, whichever machine it was chosen on.
    pub agent_selection: Option<AgentSelection>,
}

impl LandingMemory {
    /// Remembers `choice` in place of the one like it.
    pub fn remember(&mut self, choice: LandingChoice) {
        match choice {
            LandingChoice::Machine(machine) => {
                self.machine = machine;
                self.remote_name = None;
            }
            LandingChoice::Workspace(workspace) => {
                self.workspaces
                    .retain(|held| held.machine != workspace.machine);
                self.workspaces.push(workspace);
            }
            LandingChoice::AgentSelection(selection) => self.agent_selection = Some(selection),
        }
    }

    /// The Workspace last chosen on `machine`.
    pub fn workspace_on(&self, machine: &LandingMachine) -> Option<&LandingWorkspace> {
        self.workspaces
            .iter()
            .find(|workspace| &workspace.machine == machine)
    }

    /// Takes the Remotes this machine is paired with as they stand: the
    /// Workspace chosen on any other is forgotten, and the Remote last chosen
    /// is known by the name it has now.
    ///
    /// Which machine was last chosen outlives its Pairing, so a Client opening
    /// can say why it isn't there.
    pub fn follow_remotes(&mut self, remotes: &[Remote]) {
        let paired = |machine: &LandingMachine| match machine {
            LandingMachine::ThisMachine => None,
            LandingMachine::Remote { fingerprint } => remotes
                .iter()
                .find(|remote| &remote.fingerprint == fingerprint),
        };
        self.workspaces.retain(|workspace| {
            workspace.machine == LandingMachine::ThisMachine || paired(&workspace.machine).is_some()
        });
        if let Some(remote) = paired(&self.machine) {
            self.remote_name = Some(remote.name.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ModelId, ProviderId, RemoteStatus};

    fn remote(name: &str, fingerprint: &str) -> Remote {
        Remote {
            edit_revision: Default::default(),
            name: name.into(),
            fingerprint: fingerprint.into(),
            ways: Vec::new(),
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }
    }

    fn on(fingerprint: &str) -> LandingMachine {
        LandingMachine::Remote {
            fingerprint: fingerprint.into(),
        }
    }

    fn workspace(machine: LandingMachine, name: &str) -> LandingWorkspace {
        LandingWorkspace {
            machine,
            workspace_id: WorkspaceId(name.into()),
            path: name.into(),
        }
    }

    #[test]
    fn each_choice_replaces_only_the_one_like_it() {
        let mut memory = LandingMemory::default();
        let selection = AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("one"),
            options: Vec::new(),
        };
        for choice in [
            LandingChoice::Machine(on("aa")),
            LandingChoice::Workspace(workspace(LandingMachine::ThisMachine, "here")),
            LandingChoice::Workspace(workspace(on("aa"), "first")),
            LandingChoice::Workspace(workspace(on("aa"), "second")),
            LandingChoice::AgentSelection(selection.clone()),
        ] {
            memory.remember(choice);
        }

        assert_eq!(memory.machine, on("aa"));
        assert_eq!(
            memory.workspace_on(&LandingMachine::ThisMachine),
            Some(&workspace(LandingMachine::ThisMachine, "here"))
        );
        assert_eq!(
            memory.workspace_on(&on("aa")),
            Some(&workspace(on("aa"), "second"))
        );
        assert_eq!(memory.workspaces.len(), 2);
        assert_eq!(memory.agent_selection, Some(selection));
    }

    #[test]
    fn a_remote_is_remembered_by_its_key_through_a_rename_and_not_by_its_name() {
        let mut memory = LandingMemory::default();
        memory.remember(LandingChoice::Machine(on("aa")));
        memory.remember(LandingChoice::Workspace(workspace(on("aa"), "work")));
        memory.follow_remotes(&[remote("den", "aa")]);

        memory.follow_remotes(&[remote("study", "aa")]);
        assert_eq!(memory.remote_name.as_deref(), Some("study"));
        assert!(memory.workspace_on(&on("aa")).is_some());

        memory.follow_remotes(&[remote("study", "bb")]);
        assert_eq!(memory.workspaces, [], "the name's new key inherits nothing");
        assert_eq!(memory.machine, on("aa"));
        assert_eq!(
            memory.remote_name.as_deref(),
            Some("study"),
            "a machine gone is still named by what it was called"
        );
    }
}

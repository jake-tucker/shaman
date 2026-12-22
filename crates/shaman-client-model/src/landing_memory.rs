//! What a Client holds of what its own Server remembers was chosen on the
//! Landing: that Server's word as the Client opened, and every choice this
//! Client's reader has made since.

use shaman_protocol::{
    AgentSelection, LandingChoice, LandingMachine, LandingMemory, LandingWorkspace, Remote,
};

/// What was chosen on the Landing, as this Client knows it.
#[derive(Clone, Debug, Default)]
pub(crate) struct RememberedLanding {
    memory: LandingMemory,
    heard: bool,
    /// What the reader chose before the Server's word came, which is newer
    /// than it.
    chosen_before_heard: Vec<LandingChoice>,
}

impl RememberedLanding {
    /// Takes what the Client's own Server remembers, as the Client opens.
    /// Only the first word is taken: a Landing already open never moves
    /// because another Client chose something, which a later one may be.
    /// Answers whether this was the first.
    pub(crate) fn hear(&mut self, memory: LandingMemory) -> bool {
        if self.heard {
            return false;
        }
        self.heard = true;
        self.memory = memory;
        for choice in std::mem::take(&mut self.chosen_before_heard) {
            self.memory.remember(choice);
        }
        true
    }

    /// Whether the Client's own Server has said what it remembers.
    pub(crate) fn is_heard(&self) -> bool {
        self.heard
    }

    /// The machine last chosen, and the name a Remote last went by.
    pub(crate) fn machine(&self) -> (&LandingMachine, Option<&str>) {
        (&self.memory.machine, self.memory.remote_name.as_deref())
    }

    /// The reader chose `choice` here.
    pub(crate) fn choose(&mut self, choice: LandingChoice) {
        if !self.heard {
            self.chosen_before_heard.push(choice.clone());
        }
        self.memory.remember(choice);
    }

    /// Forgets the Workspaces of every machine this one is paired with no more.
    pub(crate) fn follow_remotes(&mut self, remotes: &[Remote]) {
        self.memory.follow_remotes(remotes);
    }

    /// The Workspace last chosen on `machine`.
    pub(crate) fn workspace_on(&self, machine: &LandingMachine) -> Option<&LandingWorkspace> {
        self.memory.workspace_on(machine)
    }

    /// The Agent Selection last chosen, whether or not the machine the
    /// Landing stands on offers it.
    pub(crate) fn agent_selection(&self) -> Option<&AgentSelection> {
        self.memory.agent_selection.as_ref()
    }
}

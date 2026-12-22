//! What was chosen on the Landing, handed to the Client's own Server to
//! remember and heard from it as the Client opens (ADR-0129).

use shaman_protocol::{LandingChoice, LandingMachine, LandingMemory, LandingWorkspace, Origin};

use super::ClientModel;
use crate::{
    entrance::{Applied, ClientTransition},
    landing::finding::Way,
    remotes::RemoteLeftReason,
};

impl ClientModel {
    /// `origin` as a machine the Landing is remembered on. `None` for a Remote
    /// this machine is no longer paired with.
    pub(crate) fn landing_machine(&self, origin: &Origin) -> Option<LandingMachine> {
        match origin.remote_name() {
            None => Some(LandingMachine::ThisMachine),
            Some(name) => self
                .remotes
                .named(name)
                .map(|remote| LandingMachine::Remote {
                    fingerprint: remote.fingerprint.clone(),
                }),
        }
    }

    /// Whether the Client's own Server has said what was chosen on the Landing.
    pub(crate) fn knows_what_was_chosen(&self) -> bool {
        self.remembered.is_heard()
    }

    /// The Workspace last chosen on `origin`.
    pub(crate) fn last_chosen_on(&self, origin: &Origin) -> Option<&LandingWorkspace> {
        self.remembered.workspace_on(&self.landing_machine(origin)?)
    }

    /// Remembers the machine the Landing stands on, as the one last chosen,
    /// answering what its own Server is to be told.
    pub(crate) fn remember_landing_machine(&mut self) -> Option<LandingChoice> {
        let machine = self.landing_machine(&self.landing_origin)?;
        Some(self.remember_landing(LandingChoice::Machine(machine)))
    }

    /// Remembers the Workspace the Landing stands in, as the one last chosen
    /// on its machine, answering what its own Server is to be told.
    pub(crate) fn remember_landing_workspace(&mut self) -> Option<LandingChoice> {
        let machine = self.landing_machine(&self.landing_origin)?;
        let workspace = self.landing.workspace();
        let choice = LandingChoice::Workspace(LandingWorkspace {
            machine,
            workspace_id: workspace.id.clone(),
            path: workspace.path.clone(),
        });
        Some(self.remember_landing(choice))
    }

    fn remember_landing(&mut self, choice: LandingChoice) -> LandingChoice {
        self.remembered.choose(choice.clone());
        choice
    }

    /// Takes what the Client's own Server remembers was chosen on the Landing.
    /// It is read once, as the Client opens: one with no directory of its own
    /// opens on the machine last chosen, `news` saying whether the Landing
    /// moved to a Remote for that and what is to be remembered instead.
    pub(crate) fn hear_landing_memory(&mut self, memory: LandingMemory, news: &mut Applied) {
        if !self.remembered.hear(memory) {
            return;
        }
        if self.landing().is_opening() {
            self.open_on_the_machine_last_chosen(news);
        }
        self.clear_mismatched_landing_posture();
    }

    /// Opens the Landing on the machine last chosen, where that is another
    /// this one may still begin on. Where it isn't, the Landing opens on this
    /// machine and says why. A side too old may be updated yet, so what is
    /// remembered stands and it is said each time; a pairing that ended is
    /// said once, this machine being the one remembered from then on.
    fn open_on_the_machine_last_chosen(&mut self, news: &mut Applied) {
        let (LandingMachine::Remote { fingerprint }, name) = self.remembered.machine() else {
            return;
        };
        let remote = self
            .remotes
            .listed()
            .iter()
            .find(|remote| remote.fingerprint == *fingerprint);
        let (name, left) = match remote {
            Some(remote) => (
                Some(remote.name.as_str()),
                RemoteLeftReason::from_terminal_status(remote.status),
            ),
            None => (name, Some(RemoteLeftReason::RemovedFromThisMachine)),
        };
        let name = name.unwrap_or("The machine last chosen").to_owned();
        if let Some(reason) = left {
            self.say_at_landing(reason.notice_text(&name));
            if reason.ends_the_pairing() {
                news.transition = ClientTransition::RememberLandingChoice(
                    self.remember_landing(LandingChoice::Machine(LandingMachine::ThisMachine)),
                );
            }
            return;
        }
        self.stand_landing_on(Origin::Remote(name), Way::Home);
        news.landing_opened_elsewhere = true;
    }

    /// The Client's own Server could not remember what was chosen on the
    /// Landing, for `error`. The choice stands in this Client.
    pub(crate) fn landing_choice_not_remembered(&mut self, error: &str) {
        self.say_at_landing(format!("Your choice won't be remembered: {error}"));
    }
}

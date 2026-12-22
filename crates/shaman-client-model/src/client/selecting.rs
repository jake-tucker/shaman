//! The Agent Selection, as the model sequences it over what the Client holds.

use shaman_protocol::{
    AgentSelection, AgentSelectionOperationId, LandingChoice, LandingMemory, Origin,
    ProviderCapabilities, ProviderId,
};

use super::ClientModel;
use crate::{
    agent_selection::{SelectionAsk, SelectionTaken},
    model_picker::ModelOffer,
};

/// What may be said of the Agent the composer in view writes to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentInView {
    /// Nothing yet: a Session on its way has not said which it runs on, or the
    /// Landing's Server has not said which Models it offers.
    NotKnown,
    /// There is none to work with.
    Unavailable,
    Selected(AgentSelection),
}

impl ClientModel {
    /// The Agent Selection the composer in view reads: the Landing's, a
    /// Subagent's as its latest Turn began it, or the open Session's, a
    /// choice the reader made there standing in front of its Server's word
    /// until that word catches up. A Session still on its way has none to read
    /// yet, rather than the Landing's.
    pub fn agent_selection(&self) -> Option<AgentSelection> {
        match self.open.reference().zip(self.open.snapshot()) {
            Some((session, snapshot)) => self.selections.of_session(session, snapshot).cloned(),
            None if self.open.is_loading() => None,
            None => self.landing_agent_selection(),
        }
    }

    /// What may be said of the Agent the composer in view writes to.
    pub fn agent_in_view(&self) -> AgentInView {
        let on_the_landing = self.open.reference().zip(self.open.snapshot()).is_none();
        if self.open.is_loading() || (on_the_landing && !self.landing_agent_is_known()) {
            return AgentInView::NotKnown;
        }
        self.agent_selection()
            .map_or(AgentInView::Unavailable, AgentInView::Selected)
    }

    /// The Agent Selection a Session begun on the Landing begins from: the one
    /// remembered, wherever it was chosen, held to the Model Options the
    /// Landing's Server offers on that Model; or, where that Server does not
    /// offer the Model or nothing is remembered, that Server's own default.
    /// What is remembered stands either way, for a machine that offers it.
    pub fn landing_agent_selection(&self) -> Option<AgentSelection> {
        let origin = &self.landing_origin;
        if let Some(remembered) = self.remembered.agent_selection() {
            match self.model_picker.offer_on(origin, remembered) {
                ModelOffer::NotKnown => return Some(remembered.clone()),
                ModelOffer::Offered(selection) => return Some(selection),
                ModelOffer::NotOffered => {}
            }
        }
        self.selections
            .server_default(origin)
            .cloned()
            .or_else(|| self.model_picker.default_selection_on(origin))
    }

    /// Whether the Landing's Server has said enough of its Models to say what
    /// a Session begun there begins with.
    pub(super) fn landing_agent_is_known(&self) -> bool {
        self.remembered.agent_selection().is_none_or(|remembered| {
            self.model_picker.offer_on(&self.landing_origin, remembered) != ModelOffer::NotKnown
        })
    }

    /// The Provider a new Worktree on the Landing is prepared for: that of
    /// the Agent a Session begun there begins with. `None` where no Agent is
    /// available on that Server.
    pub fn worktree_provider(&self) -> Option<ProviderId> {
        self.landing_agent_selection()
            .map(|selection| selection.provider)
    }

    /// The open Session's Provider, as its Server runs it, beside the Origin
    /// whose catalog speaks for it.
    pub(crate) fn open_session_provider(&self) -> Option<(&Origin, &ProviderId)> {
        let reference = self.open.reference()?;
        let selection = self.open.snapshot()?.session.agent_selection.as_ref()?;
        Some((&reference.origin, &selection.provider))
    }

    /// What the open Session's Provider can do, as its Origin's catalog
    /// declares it; `None` where no Session with a Provider is open.
    pub fn open_session_capabilities(&self) -> Option<ProviderCapabilities> {
        let (origin, provider) = self.open_session_provider()?;
        Some(self.model_picker.capabilities_on(origin, provider))
    }

    /// What the open Session's Provider is called, as its Origin's catalog
    /// names it.
    pub fn open_session_provider_name(&self) -> Option<String> {
        let (origin, provider) = self.open_session_provider()?;
        Some(
            self.model_picker
                .display_name_on(origin, provider)
                .to_owned(),
        )
    }

    /// The Provider the composer in view writes to, beside the Origin whose
    /// catalog speaks for it: the routed Session's, once it has hydrated, or
    /// the one a Session begun on the Landing would begin with. A Session on
    /// its way has no Provider known yet, so none is answered for its draft,
    /// rather than the Landing's.
    pub(crate) fn provider_in_view(&self) -> Option<(Origin, ProviderId)> {
        if let Some(route) = self.open.route() {
            return self
                .open_session_provider()
                .filter(|(origin, _)| {
                    self.open.reference() == Some(route) && *origin == &route.origin
                })
                .map(|(origin, provider)| (origin.clone(), provider.clone()));
        }
        self.worktree_provider()
            .map(|provider| (self.landing_origin.clone(), provider))
    }

    /// What the Provider the composer in view writes to can do, as
    /// [`Self::provider_in_view`] finds it.
    #[cfg(test)]
    pub(crate) fn capabilities_in_view(&self) -> Option<ProviderCapabilities> {
        let (origin, provider) = self.provider_in_view()?;
        Some(self.model_picker.capabilities_on(&origin, &provider))
    }

    /// Whether an Agent Selection the reader chose for the open Session is
    /// on its way, or waiting to be: what a reader does next waits on it.
    pub fn selection_update_pending(&self) -> bool {
        self.selections.update_pending()
    }

    /// The reader chose `selection`: for the Landing, where no Session is
    /// open, or for the open Session. Answers what to ask of a Server, where
    /// anything; a choice made while another is in flight waits for its
    /// answer. A Session still loading has no Selection to change, and the
    /// Landing it has already left is not the one to change instead.
    pub(crate) fn choose_agent_selection(
        &mut self,
        selection: AgentSelection,
    ) -> Option<SelectionAsk> {
        if self.open.is_loading() {
            return None;
        }
        self.model_picker.remember_selection(Some(&selection));
        let Some(session) = self.open.reference().cloned() else {
            self.remembered
                .choose(LandingChoice::AgentSelection(selection.clone()));
            // Turning to a Provider that takes no images leaves the draft's
            // images where they are, under the standing warning
            // `composer_notice` reads; turning back takes it away.
            self.clear_mismatched_landing_posture();
            self.submissions.clear_line();
            return Some(SelectionAsk::RememberForLanding(selection));
        };
        self.submissions.clear_line();
        self.selections.choose_for_session(session, selection)
    }

    /// A Session's Server took the Agent Selection `operation_id` asked for,
    /// as `selection`.
    pub(crate) fn take_selection_update(
        &mut self,
        operation_id: AgentSelectionOperationId,
        selection: AgentSelection,
    ) -> Option<SelectionAsk> {
        let answer = self.selections.take_update(operation_id, selection);
        self.settled_clearing(answer)
    }

    /// A Session's Server refused the Agent Selection `operation_id` asked
    /// for, for `error`.
    pub(crate) fn take_selection_update_failure(
        &mut self,
        operation_id: AgentSelectionOperationId,
        error: String,
    ) -> Option<SelectionAsk> {
        let answer = self.selections.take_update_refusal(operation_id);
        self.settled_saying(answer, error)
    }

    /// What an acceptance came to: the composer line is cleared once it
    /// answers anything in flight.
    fn settled_clearing(&mut self, answer: SelectionTaken) -> Option<SelectionAsk> {
        match answer {
            SelectionTaken::Stale => None,
            SelectionTaken::Asks(ask) => {
                self.submissions.clear_line();
                Some(ask)
            }
            SelectionTaken::Settled => {
                self.submissions.clear_line();
                None
            }
        }
    }

    /// What a refusal came to: `error` is said where nothing newer supersedes
    /// it.
    fn settled_saying(&mut self, answer: SelectionTaken, error: String) -> Option<SelectionAsk> {
        match answer {
            SelectionTaken::Stale => None,
            SelectionTaken::Asks(ask) => Some(ask),
            SelectionTaken::Settled => {
                self.submissions.say(error);
                None
            }
        }
    }

    /// Takes what the Client's own Server remembers was chosen on the Landing.
    /// It is read once, as the Client opens.
    pub(crate) fn hear_landing_memory(&mut self, memory: LandingMemory) {
        if self.remembered.hear(memory) {
            self.clear_mismatched_landing_posture();
        }
    }

    /// The Client's own Server could not remember what was chosen on the
    /// Landing, for `error`. The choice stands in this Client.
    pub(crate) fn landing_choice_not_remembered(&mut self, error: &str) {
        self.say_at_landing(format!("Your choice won't be remembered: {error}"));
    }
}

//! The Agent Selection, as the model sequences it over what the Client holds.

use shaman_protocol::{
    AgentSelection, AgentSelectionOperationId, Origin, ProviderCapabilities, ProviderId,
};

use super::ClientModel;
use crate::agent_selection::{SelectionAsk, SelectionTaken};

impl ClientModel {
    /// The Agent Selection the composer in view reads: the Landing's, a
    /// Subagent's as its latest Turn began it, or the open Session's, a
    /// choice the reader made there standing in front of its Server's word
    /// until that word catches up. A Session still on its way has none to read
    /// yet, rather than the Landing's.
    pub fn agent_selection(&self) -> Option<&AgentSelection> {
        let open = self.open.reference().zip(self.open.snapshot());
        if open.is_none() && self.open.is_loading() {
            return None;
        }
        self.selections.reading(open)
    }

    /// The Agent Selection a Session begun on the Landing begins from.
    pub fn landing_agent_selection(&self) -> Option<&AgentSelection> {
        self.selections.landing()
    }

    /// The Provider a new Worktree on the Landing is prepared for: the
    /// Landing's explicit Agent Selection where one is chosen, or else the
    /// Landing's Server's `new_session_agent` from its latest `Health`. `None`
    /// where no Agent is available on that Server.
    pub fn worktree_provider(&self) -> Option<ProviderId> {
        self.landing_agent_selection()
            .map(|selection| selection.provider.clone())
            .or_else(|| {
                self.selections
                    .server_worktree_provider(&self.landing_origin)
            })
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
            let origin = self.landing_origin.clone();
            self.clear_mismatched_landing_posture(&origin, Some(&selection));
            // Turning to a Provider that takes no images leaves the draft's
            // images where they are, under the standing warning
            // `composer_notice` reads; turning back takes it away.
            return self.selections.choose_for_landing(selection);
        };
        self.submissions.clear_line();
        self.selections.choose_for_session(session, selection)
    }

    /// The Client's own Server confirmed `selection` for the Landing.
    pub(crate) fn take_landing_confirmation(
        &mut self,
        selection: AgentSelection,
    ) -> Option<SelectionAsk> {
        let answer = self
            .selections
            .take_landing_confirmation(selection, &self.landing_origin);
        self.settled_clearing(answer)
    }

    /// The Client's own Server refused the Landing's selection, for `error`.
    pub(crate) fn take_landing_confirmation_failure(
        &mut self,
        error: String,
    ) -> Option<SelectionAsk> {
        let answer = self.selections.take_landing_refusal();
        let origin = self.landing_origin.clone();
        let reverted = self.selections.landing().cloned();
        self.clear_mismatched_landing_posture(&origin, reverted.as_ref());
        self.settled_saying(answer, error)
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

    /// Forgets the Landing's selection remembered for `origin`, whose Pairing
    /// has ended.
    pub(crate) fn forget_landing_selection(&mut self, origin: &Origin) {
        self.selections.forget_landing_for(origin);
    }

    /// The Client's own Server said, as it connected, what a Session begun on
    /// its Landing begins from. The Landing takes it while it is in view on
    /// that Server, and otherwise where nothing was chosen there yet; answers
    /// whether it did.
    pub(crate) fn take_server_landing_selection(
        &mut self,
        selection: Option<AgentSelection>,
    ) -> bool {
        let taken = self.landing_origin == Origin::Local
            && (self.open.projection().is_none() || self.landing_agent_selection().is_none());
        if taken || self.landing_origin != Origin::Local {
            self.clear_mismatched_landing_posture(&Origin::Local, selection.as_ref());
        }
        self.selections.take_server_landing(selection, taken);
        taken
    }
}

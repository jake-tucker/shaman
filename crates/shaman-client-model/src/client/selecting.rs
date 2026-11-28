//! The Agent Selection, as the model sequences it over what the Client holds.

use shaman_protocol::{AgentSelection, AgentSelectionOperationId, Outlook};

use super::ClientModel;
use crate::agent_selection::{SelectionAnswer, SelectionAsk};

impl ClientModel {
    /// The Agent Selection the composer in view reads: the Landing's, a
    /// Subagent's as its latest Turn began it, or the open Session's, a
    /// choice the reader made there standing in front of its Server's word
    /// until that word catches up.
    pub fn agent_selection(&self) -> Option<&AgentSelection> {
        let open = self.open.reference().zip(self.open.snapshot());
        self.selections.reading(open)
    }

    /// The Agent Selection a Session begun on the Landing begins from.
    pub fn landing_agent_selection(&self) -> Option<&AgentSelection> {
        self.selections.landing()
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
        let Some(session) = self.open.reference().cloned() else {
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
            .take_landing_confirmation(selection, &self.outlook);
        self.settled_clearing(answer)
    }

    /// The Client's own Server refused the Landing's selection, for `error`.
    pub(crate) fn take_landing_confirmation_failure(
        &mut self,
        error: String,
    ) -> Option<SelectionAsk> {
        let answer = self.selections.take_landing_refusal();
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
    fn settled_clearing(&mut self, answer: SelectionAnswer) -> Option<SelectionAsk> {
        match answer {
            SelectionAnswer::Stale => None,
            SelectionAnswer::Asks(ask) => {
                self.submissions.clear_line();
                Some(ask)
            }
            SelectionAnswer::Settled => {
                self.submissions.clear_line();
                None
            }
        }
    }

    /// What a refusal came to: `error` is said where nothing newer supersedes
    /// it.
    fn settled_saying(&mut self, answer: SelectionAnswer, error: String) -> Option<SelectionAsk> {
        match answer {
            SelectionAnswer::Stale => None,
            SelectionAnswer::Asks(ask) => Some(ask),
            SelectionAnswer::Settled => {
                self.submissions.say(error);
                None
            }
        }
    }

    /// Forgets the Landing's selection remembered for `outlook`, whose
    /// Pairing has ended.
    pub(crate) fn forget_landing_selection(&mut self, outlook: &Outlook) {
        self.selections.forget_landing_for(outlook);
    }

    /// The Client's own Server said, as it connected, what a Session begun on
    /// its Landing begins from. The Landing takes it where it is in view, and
    /// answers whether it was.
    pub(crate) fn take_server_landing_selection(
        &mut self,
        selection: Option<AgentSelection>,
    ) -> bool {
        let in_view = self.open.projection().is_none() && self.outlook == Outlook::Local;
        self.selections.take_server_landing(selection, in_view);
        in_view
    }
}

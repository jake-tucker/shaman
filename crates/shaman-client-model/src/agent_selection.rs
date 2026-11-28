//! The Agent Selection a Client holds: the Landing's, which a Session begun
//! there begins from, remembered for each Outlook; and the one a reader asked
//! of the open Session, from the moment they chose it until its Server
//! confirmed it. Each is sent one at a time, a newer choice made meanwhile
//! waiting for the answer to the one in flight, so transport stays
//! serialized and only the newest complete choice is sent.

use std::collections::HashMap;

use shaman_protocol::{
    AgentSelection, AgentSelectionOperationId, Outlook, SessionReference,
    UpdateAgentSelectionRequest,
};

use crate::client::ClientModel;

#[cfg(test)]
mod tests;

/// What a Client asks a Server for the Agent Selection a reader chose.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SelectionAsk {
    /// Ask the Client's own Server to confirm what a Session begun on the
    /// Landing would begin from.
    ConfirmLanding(AgentSelection),
    /// Ask `session`'s Server to take a new Agent Selection.
    Update {
        session: SessionReference,
        request: UpdateAgentSelectionRequest,
    },
}

#[derive(Clone, Debug)]
struct PendingAgentSelection {
    session: SessionReference,
    operation_id: AgentSelectionOperationId,
    selection: AgentSelection,
}

/// The Agent Selections a Client holds.
#[derive(Clone, Debug, Default)]
pub(crate) struct AgentSelections {
    /// The Landing's selection on each Outlook this Client has turned from.
    by_outlook: HashMap<Outlook, Option<AgentSelection>>,
    landing: Option<AgentSelection>,
    confirmed_landing: Option<AgentSelection>,
    pending_landing: Option<AgentSelection>,
    queued_landing: Option<AgentSelection>,
    pending: Option<PendingAgentSelection>,
    /// Newest complete Agent Selection awaiting the in-flight request; rapid
    /// cycles coalesce here so transport stays serialized per Session.
    queued: Option<(SessionReference, AgentSelection)>,
    confirmed: Option<(SessionReference, AgentSelection)>,
}

impl ClientModel {
    /// The Agent Selection the composer in view reads: the Landing's, a
    /// Subagent's as its latest Turn began it, or the open Session's, a
    /// choice the reader made there standing in front of its Server's word
    /// until that word catches up.
    pub fn agent_selection(&self) -> Option<&AgentSelection> {
        let Some(snapshot) = self.open.snapshot() else {
            return self.selections.landing.as_ref();
        };
        if snapshot.session.is_subagent() {
            return snapshot
                .turns
                .last()
                .and_then(|turn| turn.agent.as_ref())
                .map(|agent| &agent.selection);
        }
        let session = self
            .open
            .reference()
            .expect("a session projection carries its reference");
        let selections = &self.selections;
        selections
            .queued
            .as_ref()
            .filter(|(queued_session, _)| queued_session == session)
            .map(|(_, selection)| selection)
            .or_else(|| {
                selections
                    .pending
                    .as_ref()
                    .filter(|pending| &pending.session == session)
                    .map(|pending| &pending.selection)
            })
            .or_else(|| {
                selections
                    .confirmed
                    .as_ref()
                    .filter(|(confirmed_session, _)| confirmed_session == session)
                    .map(|(_, selection)| selection)
            })
            .or(snapshot.session.agent_selection.as_ref())
    }

    /// The Agent Selection a Session begun on the Landing begins from.
    pub fn landing_agent_selection(&self) -> Option<&AgentSelection> {
        self.selections.landing.as_ref()
    }

    /// Whether an Agent Selection the reader chose for the open Session is
    /// on its way, or waiting to be: what a reader does next waits on it.
    pub fn selection_update_pending(&self) -> bool {
        self.selections.pending.is_some() || self.selections.queued.is_some()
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
            self.selections.landing = Some(selection.clone());
            if self.selections.pending_landing.is_some() {
                self.selections.queued_landing = Some(selection);
                return None;
            }
            return Some(self.begin_landing_confirmation(selection));
        };
        self.clear_composer_line();
        if self.selections.pending.is_some() {
            // Transport stays serialized: coalesce to the newest complete
            // Agent Selection instead of sending every intermediate state.
            self.selections.queued = Some((session, selection));
            return None;
        }
        Some(self.begin_selection_update(session, selection))
    }

    fn begin_landing_confirmation(&mut self, selection: AgentSelection) -> SelectionAsk {
        self.selections.pending_landing = Some(selection.clone());
        SelectionAsk::ConfirmLanding(selection)
    }

    fn begin_selection_update(
        &mut self,
        session: SessionReference,
        selection: AgentSelection,
    ) -> SelectionAsk {
        let operation_id = AgentSelectionOperationId::new();
        self.selections.pending = Some(PendingAgentSelection {
            session: session.clone(),
            operation_id,
            selection: selection.clone(),
        });
        SelectionAsk::Update {
            session,
            request: UpdateAgentSelectionRequest {
                operation_id,
                selection,
            },
        }
    }

    /// The Client's own Server confirmed `selection` for the Landing.
    pub(crate) fn take_landing_confirmation(
        &mut self,
        selection: AgentSelection,
    ) -> Option<SelectionAsk> {
        self.selections.pending_landing.take()?;
        self.selections.confirmed_landing = Some(selection.clone());
        self.clear_composer_line();
        if let Some(queued) = self.selections.queued_landing.take()
            && queued != selection
        {
            return Some(self.begin_landing_confirmation(queued));
        }
        self.selections.landing = Some(selection);
        self.selections
            .by_outlook
            .insert(self.outlook.clone(), self.selections.landing.clone());
        None
    }

    /// The Client's own Server refused the Landing's selection, for `error`.
    pub(crate) fn take_landing_confirmation_failure(
        &mut self,
        error: String,
    ) -> Option<SelectionAsk> {
        self.selections.pending_landing.take()?;
        if let Some(queued) = self.selections.queued_landing.take() {
            return Some(self.begin_landing_confirmation(queued));
        }
        self.selections.landing = self.selections.confirmed_landing.clone();
        self.say(error);
        None
    }

    /// Retires the in-flight Agent Selection update named by `operation_id`,
    /// reporting the Session it targeted. `None` means a newer operation has
    /// already replaced it, so the result is stale.
    fn take_pending_selection(
        &mut self,
        operation_id: AgentSelectionOperationId,
    ) -> Option<SessionReference> {
        let settles = self
            .selections
            .pending
            .as_ref()
            .is_some_and(|pending| pending.operation_id == operation_id);
        settles.then(|| {
            self.selections
                .pending
                .take()
                .expect("matching pending agent selection exists")
                .session
        })
    }

    /// A Session's Server took the Agent Selection `operation_id` asked for,
    /// as `selection`.
    pub(crate) fn take_selection_update(
        &mut self,
        operation_id: AgentSelectionOperationId,
        selection: AgentSelection,
    ) -> Option<SelectionAsk> {
        let session = self.take_pending_selection(operation_id)?;
        self.clear_composer_line();
        if let Some((queued_session, queued)) = self.selections.queued.take()
            && queued_session == session
            && queued != selection
        {
            self.selections.confirmed = Some((session, selection));
            return Some(self.begin_selection_update(queued_session, queued));
        }
        self.selections.confirmed = Some((session, selection));
        None
    }

    /// A Session's Server refused the Agent Selection `operation_id` asked
    /// for, for `error`.
    pub(crate) fn take_selection_update_failure(
        &mut self,
        operation_id: AgentSelectionOperationId,
        error: String,
    ) -> Option<SelectionAsk> {
        let session = self.take_pending_selection(operation_id)?;
        if let Some((queued_session, queued)) = self.selections.queued.take()
            && queued_session == session
        {
            // A newer queued selection supersedes this failure.
            return Some(self.begin_selection_update(queued_session, queued));
        }
        // Keep any prior confirmed acceptance: it is newer authoritative state
        // than the snapshot base.
        self.say(error);
        None
    }

    /// Lets go of every Agent Selection asked of a Session, as leaving the
    /// Server it is on does.
    pub fn forget_session_selections(&mut self) {
        self.selections.pending = None;
        self.selections.queued = None;
        self.selections.confirmed = None;
    }

    /// Lets go of every Agent Selection asked of `session`, which is gone.
    pub fn forget_selections_of(&mut self, session: &SessionReference) {
        let selections = &mut self.selections;
        if selections
            .pending
            .as_ref()
            .is_some_and(|pending| &pending.session == session)
        {
            selections.pending = None;
        }
        if selections
            .queued
            .as_ref()
            .is_some_and(|(queued, _)| queued == session)
        {
            selections.queued = None;
        }
        if selections
            .confirmed
            .as_ref()
            .is_some_and(|(confirmed, _)| confirmed == session)
        {
            selections.confirmed = None;
        }
    }

    /// The Landing begins from `selection`, as one opened from a Session left
    /// carries on what that Session would have used.
    pub fn land_with_agent_selection(&mut self, selection: Option<AgentSelection>) {
        let selections = &mut self.selections;
        selections.landing = selection.clone();
        selections.confirmed_landing = selection;
        selections.pending_landing = None;
        selections.queued_landing = None;
        selections.confirmed = None;
    }

    /// Remembers the Landing's selection for the Outlook the Client is turned
    /// toward, as it turns from it.
    pub fn remember_landing_selection(&mut self) {
        self.selections
            .by_outlook
            .insert(self.outlook.clone(), self.selections.landing.clone());
    }

    /// Takes up the Landing's selection remembered for the Outlook the Client
    /// is now turned toward, letting go of what it asked of the Server it
    /// turned from.
    pub fn resume_landing_selection(&mut self) {
        self.forget_session_selections();
        let selections = &mut self.selections;
        selections.landing = selections.by_outlook.get(&self.outlook).cloned().flatten();
        selections.confirmed_landing = selections.landing.clone();
        selections.pending_landing = None;
        selections.queued_landing = None;
    }

    /// Forgets the Landing's selection remembered for `outlook`, whose
    /// Pairing has ended.
    pub fn forget_landing_selection(&mut self, outlook: &Outlook) {
        self.selections.by_outlook.remove(outlook);
    }

    /// The Client's own Server said, as it connected, what a Session begun on
    /// its Landing begins from. The Landing takes it where it is in view.
    pub fn take_server_landing_selection(&mut self, selection: Option<AgentSelection>) {
        self.selections
            .by_outlook
            .insert(Outlook::Local, selection.clone());
        if self.open.projection().is_none() && self.outlook == Outlook::Local {
            let selections = &mut self.selections;
            selections.landing = selection.clone();
            selections.confirmed_landing = selection;
            selections.pending_landing = None;
            selections.queued_landing = None;
        }
    }

    /// A Session landed whose Agent Selection may have changed, which its
    /// Server's word now answers for in place of what it confirmed.
    pub(crate) fn agent_selection_landed(&mut self) {
        self.selections.confirmed = None;
    }
}

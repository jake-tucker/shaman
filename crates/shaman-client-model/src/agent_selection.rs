//! The Agent Selection a Client holds: the Landing's, which a Session begun
//! there begins from, remembered for each Outlook; and the one a reader asked
//! of the open Session, from the moment they chose it until its Server
//! confirmed it. Each is sent one at a time, a newer choice made meanwhile
//! waiting for the answer to the one in flight, so transport stays
//! serialized and only the newest complete choice is sent.

use std::collections::HashMap;

use shaman_protocol::{
    AgentSelection, AgentSelectionOperationId, Health, NewSessionAgent, Outlook, ProviderId,
    SessionReference, SessionSnapshot, UpdateAgentSelectionRequest,
};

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

/// What the model took of a Server's word on an Agent Selection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SelectionTaken {
    /// It answered nothing in flight: a newer ask replaced the one it
    /// answers, or none was asked.
    Stale,
    /// It settled the ask in flight, and a newer choice waiting behind it is
    /// asked next.
    Asks(SelectionAsk),
    /// It settled the ask in flight, and nothing waits behind it.
    Settled,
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
    /// The Provider a new Worktree is prepared for on each Server, as that
    /// Server's latest `Health` said it (`new_session_agent`), when the user
    /// has not pinned a Landing selection of their own.
    server_worktree_provider: HashMap<Outlook, Option<ProviderId>>,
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

impl AgentSelections {
    /// The selection the composer reads with `open` the Session open, if
    /// any: the Landing's, a Subagent's as its latest Turn began it, or the
    /// open Session's, a choice the reader made there standing in front of
    /// its Server's word until that word catches up.
    pub(crate) fn reading<'a>(
        &'a self,
        open: Option<(&SessionReference, &'a SessionSnapshot)>,
    ) -> Option<&'a AgentSelection> {
        let Some((session, snapshot)) = open else {
            return self.landing.as_ref();
        };
        if snapshot.session.is_subagent() {
            return snapshot
                .turns
                .last()
                .and_then(|turn| turn.agent.as_ref())
                .map(|agent| &agent.selection);
        }
        self.queued
            .as_ref()
            .filter(|(queued_session, _)| queued_session == session)
            .map(|(_, selection)| selection)
            .or_else(|| {
                self.pending
                    .as_ref()
                    .filter(|pending| &pending.session == session)
                    .map(|pending| &pending.selection)
            })
            .or_else(|| {
                self.confirmed
                    .as_ref()
                    .filter(|(confirmed_session, _)| confirmed_session == session)
                    .map(|(_, selection)| selection)
            })
            .or(snapshot.session.agent_selection.as_ref())
    }

    pub(crate) fn landing(&self) -> Option<&AgentSelection> {
        self.landing.as_ref()
    }

    pub(crate) fn update_pending(&self) -> bool {
        self.pending.is_some() || self.queued.is_some()
    }

    /// The reader chose `selection` for the Landing.
    pub(crate) fn choose_for_landing(&mut self, selection: AgentSelection) -> Option<SelectionAsk> {
        self.landing = Some(selection.clone());
        if self.pending_landing.is_some() {
            self.queued_landing = Some(selection);
            return None;
        }
        Some(self.begin_landing_confirmation(selection))
    }

    /// The reader chose `selection` for `session`, the open Session.
    pub(crate) fn choose_for_session(
        &mut self,
        session: SessionReference,
        selection: AgentSelection,
    ) -> Option<SelectionAsk> {
        if self.pending.is_some() {
            // Transport stays serialized: coalesce to the newest complete
            // Agent Selection instead of sending every intermediate state.
            self.queued = Some((session, selection));
            return None;
        }
        Some(self.begin_update(session, selection))
    }

    fn begin_landing_confirmation(&mut self, selection: AgentSelection) -> SelectionAsk {
        self.pending_landing = Some(selection.clone());
        SelectionAsk::ConfirmLanding(selection)
    }

    fn begin_update(
        &mut self,
        session: SessionReference,
        selection: AgentSelection,
    ) -> SelectionAsk {
        let operation_id = AgentSelectionOperationId::new();
        self.pending = Some(PendingAgentSelection {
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

    /// The Client's own Server confirmed `selection` for the Landing, which
    /// `outlook` is the Landing of. Stale where no confirmation was awaited.
    pub(crate) fn take_landing_confirmation(
        &mut self,
        selection: AgentSelection,
        outlook: &Outlook,
    ) -> SelectionTaken {
        if self.pending_landing.take().is_none() {
            return SelectionTaken::Stale;
        }
        self.confirmed_landing = Some(selection.clone());
        if let Some(queued) = self.queued_landing.take()
            && queued != selection
        {
            return SelectionTaken::Asks(self.begin_landing_confirmation(queued));
        }
        self.landing = Some(selection);
        self.by_outlook
            .insert(outlook.clone(), self.landing.clone());
        SelectionTaken::Settled
    }

    /// The Client's own Server refused the Landing's selection: Stale where no
    /// confirmation was awaited, a newer choice asked where one supersedes the
    /// refusal, and otherwise Settled with the last confirmed selection back
    /// in force and the refusal the reader's to be told.
    pub(crate) fn take_landing_refusal(&mut self) -> SelectionTaken {
        if self.pending_landing.take().is_none() {
            return SelectionTaken::Stale;
        }
        if let Some(queued) = self.queued_landing.take() {
            return SelectionTaken::Asks(self.begin_landing_confirmation(queued));
        }
        self.landing = self.confirmed_landing.clone();
        SelectionTaken::Settled
    }

    /// Retires the in-flight Agent Selection update named by `operation_id`,
    /// reporting the Session it targeted. `None` means a newer operation has
    /// already replaced it, so the result is stale.
    fn take_pending(
        &mut self,
        operation_id: AgentSelectionOperationId,
    ) -> Option<SessionReference> {
        let settles = self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.operation_id == operation_id);
        settles.then(|| {
            self.pending
                .take()
                .expect("matching pending agent selection exists")
                .session
        })
    }

    /// A Session's Server took the Agent Selection `operation_id` asked for,
    /// as `selection`, Stale where a newer ask replaced it.
    pub(crate) fn take_update(
        &mut self,
        operation_id: AgentSelectionOperationId,
        selection: AgentSelection,
    ) -> SelectionTaken {
        let Some(session) = self.take_pending(operation_id) else {
            return SelectionTaken::Stale;
        };
        if let Some((queued_session, queued)) = self.queued.take()
            && queued_session == session
            && queued != selection
        {
            self.confirmed = Some((session, selection));
            return SelectionTaken::Asks(self.begin_update(queued_session, queued));
        }
        self.confirmed = Some((session, selection));
        SelectionTaken::Settled
    }

    /// A Session's Server refused the Agent Selection `operation_id` asked
    /// for: Stale where a newer ask replaced it, a newer choice asked where
    /// one supersedes the refusal, and otherwise Settled with the refusal the
    /// reader's to be told. Any prior confirmed acceptance is kept: it is
    /// newer authoritative state than the snapshot base.
    pub(crate) fn take_update_refusal(
        &mut self,
        operation_id: AgentSelectionOperationId,
    ) -> SelectionTaken {
        let Some(session) = self.take_pending(operation_id) else {
            return SelectionTaken::Stale;
        };
        if let Some((queued_session, queued)) = self.queued.take()
            && queued_session == session
        {
            return SelectionTaken::Asks(self.begin_update(queued_session, queued));
        }
        SelectionTaken::Settled
    }

    /// Lets go of every Agent Selection asked of a Session.
    pub(crate) fn forget_session_selections(&mut self) {
        self.pending = None;
        self.queued = None;
        self.confirmed = None;
    }

    /// Lets go of every Agent Selection asked of `session`.
    pub(crate) fn forget_selections_of(&mut self, session: &SessionReference) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| &pending.session == session)
        {
            self.pending = None;
        }
        if self
            .queued
            .as_ref()
            .is_some_and(|(queued, _)| queued == session)
        {
            self.queued = None;
        }
        if self
            .confirmed
            .as_ref()
            .is_some_and(|(confirmed, _)| confirmed == session)
        {
            self.confirmed = None;
        }
    }

    /// The Landing begins from `selection`, as one opened from a Session left
    /// carries on what that Session would have used.
    pub(crate) fn land_with(&mut self, selection: Option<AgentSelection>) {
        self.landing = selection.clone();
        self.confirmed_landing = selection;
        self.pending_landing = None;
        self.queued_landing = None;
        self.confirmed = None;
    }

    /// Remembers the Landing's selection as `outlook`'s.
    pub(crate) fn remember_landing_for(&mut self, outlook: &Outlook) {
        self.by_outlook
            .insert(outlook.clone(), self.landing.clone());
    }

    /// Takes up the Landing's selection remembered for `outlook`, letting go
    /// of what was asked of the Server turned from.
    pub(crate) fn resume_landing_for(&mut self, outlook: &Outlook) {
        self.forget_session_selections();
        self.landing = self.by_outlook.get(outlook).cloned().flatten();
        self.confirmed_landing = self.landing.clone();
        self.pending_landing = None;
        self.queued_landing = None;
    }

    pub(crate) fn forget_landing_for(&mut self, outlook: &Outlook) {
        self.by_outlook.remove(outlook);
        self.server_worktree_provider.remove(outlook);
    }

    /// Records the Provider a Server's `Health` says a new Session would get,
    /// matching `shaman-thin-client`'s rule: `new_session_agent()`, falling
    /// back to `landing_agent_selection` only when a Server is too old to say.
    pub(crate) fn note_server_health(&mut self, origin: &Outlook, health: &Health) {
        let provider = match health.new_session_agent() {
            NewSessionAgent::Agent(selection) => Some(selection.provider),
            NewSessionAgent::NoAgent => None,
            NewSessionAgent::NotSaid => health
                .landing_agent_selection
                .as_ref()
                .map(|selection| selection.provider.clone()),
        };
        self.server_worktree_provider
            .insert(origin.clone(), provider);
    }

    /// The Provider a new Worktree should be prepared for on `origin`, from
    /// that Server's latest `Health`.
    pub(crate) fn server_worktree_provider(&self, origin: &Outlook) -> Option<ProviderId> {
        self.server_worktree_provider.get(origin).cloned().flatten()
    }

    /// The Client's own Server said what a Session begun on its Landing
    /// begins from; the Landing takes it where `in_view`.
    pub(crate) fn take_server_landing(&mut self, selection: Option<AgentSelection>, in_view: bool) {
        self.by_outlook.insert(Outlook::Local, selection.clone());
        if in_view {
            self.landing = selection.clone();
            self.confirmed_landing = selection;
            self.pending_landing = None;
            self.queued_landing = None;
        }
    }

    /// A Session landed whose Agent Selection may have changed, which its
    /// Server's word now answers for in place of what it confirmed.
    pub(crate) fn session_selection_landed(&mut self) {
        self.confirmed = None;
    }

    /// Re-keys every selection remembered or in flight in one atomic pass when
    /// Remotes are renamed.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        renames.rekey_origin_map(&mut self.by_outlook);
        renames.rekey_origin_map(&mut self.server_worktree_provider);
        if let Some(pending) = &mut self.pending {
            renames.apply_reference(&mut pending.session);
        }
        if let Some((session, _)) = &mut self.queued {
            renames.apply_reference(session);
        }
        if let Some((session, _)) = &mut self.confirmed {
            renames.apply_reference(session);
        }
    }
}

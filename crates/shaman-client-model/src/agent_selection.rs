//! The Agent Selection a reader asked of the open Session, from the moment
//! they chose it until its Server confirmed it; and the one each Server gives
//! a Session that names none. A choice is sent one at a time, a newer one made
//! meanwhile waiting for the answer to the one in flight, so transport stays
//! serialized and only the newest complete choice is sent.

use std::collections::HashMap;

use shaman_protocol::{
    AgentSelection, AgentSelectionOperationId, NewSessionAgent, Origin, SessionReference,
    SessionSnapshot, UpdateAgentSelectionRequest,
};

#[cfg(test)]
mod tests;

/// What a Client asks a Server for the Agent Selection a reader chose.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SelectionAsk {
    /// Ask the Client's own Server to remember what was chosen on the
    /// Landing.
    RememberForLanding(AgentSelection),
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

/// Which reading of a Server's a Client wants: one taken since the Landing
/// came to stand there and since that Server's catalog last changed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ReadingOf {
    pub(crate) landed: u64,
    pub(crate) catalog: u64,
}

/// Asks the Server of the Landing's Origin what a Session begun there with no
/// Agent Selection would get. Its answer is taken where it is still the one
/// wanted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewSessionAgentRequest {
    origin: Origin,
    of: ReadingOf,
}

impl NewSessionAgentRequest {
    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The same, of the Remote by the name it goes by now.
    pub fn asked_of(mut self, origin: Origin) -> Self {
        self.origin = origin;
        self
    }
}

/// What a Server gives a Session begun with no Agent Selection.
#[derive(Clone, Debug)]
struct ServerDefault {
    /// `None` where it could not be read.
    said: Option<NewSessionAgent>,
    of: ReadingOf,
}

/// The Agent Selections a Client holds.
#[derive(Clone, Debug, Default)]
pub(crate) struct AgentSelections {
    /// What each Server gives a Session begun with no Agent Selection, as it
    /// was last read.
    server_defaults: HashMap<Origin, ServerDefault>,
    pending: Option<PendingAgentSelection>,
    /// Newest complete Agent Selection awaiting the in-flight request; rapid
    /// cycles coalesce here so transport stays serialized per Session.
    queued: Option<(SessionReference, AgentSelection)>,
    confirmed: Option<(SessionReference, AgentSelection)>,
}

impl AgentSelections {
    /// The selection the composer reads with `session` open, as `snapshot`
    /// last said it: a Subagent's as its latest Turn began it, or the open
    /// Session's, a choice the reader made there standing in front of its
    /// Server's word until that word catches up.
    pub(crate) fn of_session<'a>(
        &'a self,
        session: &SessionReference,
        snapshot: &'a SessionSnapshot,
    ) -> Option<&'a AgentSelection> {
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

    pub(crate) fn update_pending(&self) -> bool {
        self.pending.is_some() || self.queued.is_some()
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

    /// Takes what `origin`'s Server says a Session begun with no Agent
    /// Selection would get, or that it could not be read, as the reading `of`.
    pub(crate) fn note_server_default(
        &mut self,
        origin: &Origin,
        said: Option<NewSessionAgent>,
        of: ReadingOf,
    ) {
        self.server_defaults
            .insert(origin.clone(), ServerDefault { said, of });
    }

    /// What to ask `origin`'s Server to have the reading `of`, where it isn't
    /// held.
    pub(crate) fn wanted_of(
        &self,
        origin: &Origin,
        of: ReadingOf,
    ) -> Option<NewSessionAgentRequest> {
        self.server_defaults
            .get(origin)
            .is_none_or(|held| held.of != of)
            .then(|| NewSessionAgentRequest {
                origin: origin.clone(),
                of,
            })
    }

    /// Whether `request` asked for the reading `of`.
    pub(crate) fn answers(request: &NewSessionAgentRequest, of: ReadingOf) -> bool {
        request.of == of
    }

    /// What a Session begun on `origin` with no Agent Selection would get, as
    /// its Server last said it. One said before the reading `of` stands until
    /// that comes, but for there being none, which may only have been so then.
    pub(crate) fn server_default(
        &self,
        origin: &Origin,
        of: ReadingOf,
    ) -> Option<&NewSessionAgent> {
        let held = self.server_defaults.get(origin)?;
        held.said
            .as_ref()
            .filter(|said| held.of == of || **said != NewSessionAgent::NoAgent)
    }

    pub(crate) fn forget_origin(&mut self, origin: &Origin) {
        self.server_defaults.remove(origin);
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
        renames.rekey_origin_map(&mut self.server_defaults);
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

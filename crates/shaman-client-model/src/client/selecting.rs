//! The Agent Selection, as the model sequences it over what the Client holds.

use shaman_protocol::{
    AgentSelection, AgentSelectionOperationId, Health, LandingChoice, NewSessionAgent, Origin,
    ProviderCapabilities, ProviderId,
};

use super::ClientModel;
use crate::{
    agent_selection::{
        AgentSelections, NewSessionAgentRequest, ReadingOf, SelectionAsk, SelectionTaken,
    },
    model_picker::ModelOffer,
};

/// What a reader is told of a new Worktree the Landing's Server names no Agent
/// for.
const NO_AGENT_FOR_WORKTREE: &str =
    "The server names no agent to prepare a new worktree for; choose one to go on";

/// What a reader is told of an Approval Posture chosen for a Session the
/// Landing's Server names no Agent for.
const NO_AGENT_FOR_POSTURE: &str =
    "The server names no agent to take the approval posture chosen; choose one to go on";

/// What may be said of the Agent the composer in view writes to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentInView {
    /// Nothing: a Session on its way has not said which it runs on, or the
    /// Landing's Server has not said, or could not be read for, which Models it
    /// offers or what it gives a Session naming none.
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
        if self.open.is_loading() {
            return AgentInView::NotKnown;
        }
        if self.open.reference().zip(self.open.snapshot()).is_none() {
            return self.landing_agent();
        }
        self.agent_selection()
            .map_or(AgentInView::Unavailable, AgentInView::Selected)
    }

    /// What the Landing's Server makes of the Agent Selection remembered,
    /// wherever it was chosen. `None` where nothing is.
    fn remembered_offer(&self) -> Option<ModelOffer> {
        let origin = &self.landing_origin;
        match self.remembered.agent_selection() {
            Some(remembered) => Some(self.model_picker.offer_on(origin, remembered)),
            // This machine's Server begins with what is remembered by itself.
            None if self.knows_what_was_chosen() || *origin == Origin::Local => None,
            None => Some(ModelOffer::NotKnown),
        }
    }

    /// The Agent a Session begun on the Landing begins with: the one
    /// remembered, held to what the Landing's Server takes of it; or, where
    /// that Server does not offer its Model or nothing is remembered, what that
    /// Server says it gives a Session naming none. What is remembered stands
    /// either way, for a machine that offers it.
    fn landing_agent(&self) -> AgentInView {
        match self.remembered_offer() {
            Some(ModelOffer::NotKnown) => return AgentInView::NotKnown,
            Some(ModelOffer::Offered(selection)) => return AgentInView::Selected(selection),
            Some(ModelOffer::NotOffered) | None => {}
        }
        let origin = &self.landing_origin;
        match self
            .selections
            .server_default(origin, self.landing_reading())
        {
            None => AgentInView::NotKnown,
            Some(NewSessionAgent::NoAgent) => AgentInView::Unavailable,
            // It said so before its catalog lost it.
            Some(NewSessionAgent::Agent(selection))
                if self.model_picker.offer_on(origin, selection) == ModelOffer::NotOffered =>
            {
                AgentInView::NotKnown
            }
            Some(NewSessionAgent::Agent(selection)) => AgentInView::Selected(selection.clone()),
        }
    }

    /// The Agent Selection the Landing works with: that of
    /// [`Self::agent_in_view`] there, or the one remembered while it is not
    /// known whether its Server offers it.
    pub fn landing_agent_selection(&self) -> Option<AgentSelection> {
        match self.landing_agent() {
            AgentInView::Selected(selection) => Some(selection),
            AgentInView::NotKnown if self.remembered_offer() == Some(ModelOffer::NotKnown) => {
                self.remembered.agent_selection().cloned()
            }
            AgentInView::NotKnown | AgentInView::Unavailable => None,
        }
    }

    /// The Agent Selection a Session begun on the Landing is asked for with:
    /// the one remembered, where the Landing's Server offers it, and otherwise
    /// none, which leaves that Server to choose. One asked for again while its
    /// Models are not known names what is remembered, never another in silence.
    pub(super) fn agent_to_ask_for(&self) -> Option<AgentSelection> {
        match self.remembered_offer()? {
            ModelOffer::Offered(selection) => Some(selection),
            ModelOffer::NotOffered => None,
            ModelOffer::NotKnown => self.remembered.agent_selection().cloned(),
        }
    }

    /// What is remembered, where the Landing stands on this machine and has not
    /// heard whether its Server offers it. A Session is begun with it all the
    /// same: the machine's own Server refuses, or fails the Turn of, one it
    /// can't begin, and says so.
    fn remembered_unheard_here(&self) -> Option<&AgentSelection> {
        (self.landing_origin == Origin::Local
            && self.remembered_offer() == Some(ModelOffer::NotKnown))
        .then(|| self.remembered.agent_selection())
        .flatten()
    }

    /// What a Prompt submitted from the Landing waits for before its Agent is
    /// known, as its reader is told it: whether a Remote offers the Model
    /// remembered, which this machine's own Server is not waited on for, or the
    /// Agent that a new Worktree is to be made for or that the Approval Posture
    /// chosen is to be one of.
    pub(crate) fn why_the_agent_waits(&self) -> Option<String> {
        const LOADING: &str = "The models are still loading; this waits until their server answers";
        let origin = &self.landing_origin;
        if self.remembered_unheard_here().is_some() {
            return None;
        }
        if self.remembered_offer() == Some(ModelOffer::NotKnown) {
            let unread = self
                .remembered
                .agent_selection()
                .and_then(|remembered| self.model_picker.why_models_unread(origin, remembered));
            return Some(unread.map_or_else(
                || LOADING.to_owned(),
                |error| {
                    format!(
                        "Could not load the models here: {error}; choose another to start a session"
                    )
                },
            ));
        }
        let unnamed = if self.landing.wants_new_worktree() {
            NO_AGENT_FOR_WORKTREE
        } else if self.landing_approval_posture().is_some() {
            NO_AGENT_FOR_POSTURE
        } else {
            return None;
        };
        if self.worktree_provider().is_some() {
            return None;
        }
        let wait = if self.new_session_agent_wanted().is_some() {
            LOADING
        } else {
            unnamed
        };
        Some(wait.to_owned())
    }

    /// The reading of the Landing's Server's `Health` that says what it gives a
    /// Session naming no Agent now.
    fn landing_reading(&self) -> ReadingOf {
        ReadingOf {
            landed: self.landings,
            catalog: self.model_picker.catalog_revision_of(&self.landing_origin),
        }
    }

    /// What to ask the Landing's Server for what it gives a Session naming no
    /// Agent, for a Client to keep in flight: as the Landing comes to stand
    /// there, and again as its catalog changes, which is where a change of its
    /// Provider Settings shows.
    pub fn new_session_agent_wanted(&self) -> Option<NewSessionAgentRequest> {
        self.landing_server_answers()
            .then(|| {
                self.selections
                    .wanted_of(&self.landing_origin, self.landing_reading())
            })
            .flatten()
    }

    /// Takes the answer to `request`, `None` where it could not be read. One
    /// for a machine the Landing has left, or asked before its catalog
    /// changed, says nothing.
    pub(crate) fn take_new_session_agent(
        &mut self,
        request: &NewSessionAgentRequest,
        said: Option<NewSessionAgent>,
    ) {
        let of = self.landing_reading();
        if *request.origin() == self.landing_origin && AgentSelections::answers(request, of) {
            self.selections
                .note_server_default(&self.landing_origin, said, of);
            self.clear_mismatched_landing_posture();
        }
    }

    /// Takes what `origin`'s Server says in the `Health` it connected with.
    pub(crate) fn note_server_health(&mut self, origin: &Origin, health: &Health) {
        let of = ReadingOf {
            landed: self.landings,
            catalog: self.model_picker.catalog_revision_of(origin),
        };
        self.selections
            .note_server_default(origin, Some(health.new_session_agent()), of);
    }

    /// The Provider a Session begun on the Landing is asked for with, which a
    /// new Worktree there is prepared for and an Approval Posture chosen there
    /// is one of: that of [`Self::landing_provider`] or, on this machine while
    /// that is not known, the one remembered.
    pub fn worktree_provider(&self) -> Option<ProviderId> {
        self.landing_provider().or_else(|| {
            self.remembered_unheard_here()
                .map(|remembered| remembered.provider.clone())
        })
    }

    /// The Provider the Landing says a Session begun on it begins with. `None`
    /// where that is not known, or no Agent is available on that Server.
    pub(crate) fn landing_provider(&self) -> Option<ProviderId> {
        match self.landing_agent() {
            AgentInView::Selected(selection) => Some(selection.provider),
            AgentInView::NotKnown | AgentInView::Unavailable => None,
        }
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
        self.landing_provider()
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
}

//! Holding Peers to their Posture Ceilings (ADR-0107): what one asks of the
//! Sessions here is refused where it would run past its ceiling, and what its
//! remote brokered Subagents inherit is held to it, with everything beneath
//! them here.
//!
//! Every judgement is made under the store's lock, against the ceiling as it
//! stands then rather than as it stood when the Serving listener let the
//! request through. A ceiling is lowered before anything is held to it, so
//! what is judged before that is found by the holding that follows
//! ([`SessionStore::hold_to_ceilings`]), and what is judged after it is
//! judged by the lower one: nothing passes between the two.

use super::{ApprovalPostureUpdate, HeldPosture, PostureDelivery};
use crate::protocol::{
    ApprovalPosture, EffectiveSettings, PostureCeiling, ProviderId, SessionError, SessionId,
};
use crate::sessions::{SessionRecord, SessionStore, SessionStoreState};
use crate::storage::StorageSink;

/// How far each Peer's work may run on its own here, as it stands at the
/// moment of asking: a Peer's Grant is edited while the Server runs, so
/// nothing here is recorded once. Asked under the store's lock, which
/// [`SessionStore`] says what may run under.
pub(crate) trait PeerCeilings: Send + Sync {
    /// The ceiling of the Peer with fingerprint `peer`, where one is enrolled.
    fn posture_ceiling(&self, peer: &str) -> Option<PostureCeiling>;
}

/// What a Peer was refused for asking past its Posture Ceiling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PastCeiling {
    pub(crate) ceiling: PostureCeiling,
    asked: PastCeilingAsk,
}

/// What a Peer asked too much of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PastCeilingAsk {
    /// An Approval Posture to be taken.
    Posture,
    /// Work of a Session that already holds one past the ceiling.
    Work,
    /// Work of a Session brought down to the ceiling while it, or a Subagent
    /// beneath it, is at work still under the posture it held before.
    WorkUnderWay,
    /// A Model Option only a Peer held to nothing may choose, an ACP
    /// Provider's `mode` (ADR-0093).
    Mode,
}

impl PastCeiling {
    /// The refusal as the Session API answers it.
    pub(crate) fn error(self) -> SessionError {
        SessionError::posture_ceiling_exceeded(self.ceiling, self.to_string())
    }
}

impl std::fmt::Display for PastCeiling {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let limit = self.ceiling.wire_name();
        match self.asked {
            PastCeilingAsk::Posture => write!(
                formatter,
                "That approval posture is above the `{limit}` limit that server sets here. Its \
                 owner can raise it there."
            ),
            PastCeilingAsk::Work => write!(
                formatter,
                "This session's approval posture is above the `{limit}` limit that server sets \
                 here. Lower it to go on, or have its owner raise the limit there."
            ),
            PastCeilingAsk::WorkUnderWay => write!(
                formatter,
                "This session is still working under an approval posture above the `{limit}` \
                 limit that server sets here. Stop it, or wait until it is done, to go on."
            ),
            PastCeilingAsk::Mode => write!(
                formatter,
                "Choosing a mode takes unrestricted access on that server, and its limit here is \
                 `{limit}`. Its owner can raise it there."
            ),
        }
    }
}

/// A Peer asking for work, and the Settings it is judged by, read before the
/// store's lock is taken and only where a Peer does ask.
pub(in crate::sessions) struct AskingPeer<'a> {
    /// The Peer's fingerprint.
    peer: &'a str,
    settings: EffectiveSettings,
}

/// An Agent Selection as a Peer asks for it, judged against its ceiling.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PeerSelection<'a> {
    /// The Peer's fingerprint.
    pub(crate) peer: &'a str,
    /// Whether the Selection chooses a Mode, as the Model Catalog tells one.
    pub(crate) names_mode: bool,
}

/// A Session as a Peer asks to begin one.
#[derive(Clone, Debug)]
pub(crate) struct PeerBeginning<'a> {
    pub(crate) selection: PeerSelection<'a>,
    /// The Provider it will open on, where any is to be had: its Agent
    /// Selection's, or the one the Server would give it.
    pub(crate) provider: Option<ProviderId>,
}

impl SessionStore {
    /// Holds Peers to `ceilings`, as they stand whenever they are asked. The
    /// server always chains this, over the Peers it has enrolled; a store
    /// given none knows no Peer, and holds any named to the lowest there is.
    pub(crate) fn with_peer_ceilings(self, ceilings: std::sync::Arc<dyn PeerCeilings>) -> Self {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .peer_ceilings = Some(ceilings);
        self
    }

    /// How far the Peer `peer`'s work may run on its own here now.
    pub(crate) fn ceiling_of(&self, peer: &str) -> PostureCeiling {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .ceiling_of(peer)
    }

    /// Refuses the Peer `peer` having `session_id` work while that would run
    /// past its ceiling, as admitting its Prompt would
    /// ([`Self::admit_asked_by`]): asked ahead of what a Prompt is made ready
    /// with, so a Prompt bound to be refused leaves nothing behind.
    pub(crate) fn refuse_work_past_ceiling(
        &self,
        session_id: SessionId,
        peer: &str,
    ) -> Result<(), PastCeiling> {
        let asking = self.asking(Some(peer));
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .refuse_work_past_ceiling(session_id, asking.as_ref())
    }

    /// The Peer `peer` as one asking for work, where one does.
    pub(in crate::sessions) fn asking<'a>(&self, peer: Option<&'a str>) -> Option<AskingPeer<'a>> {
        peer.map(|peer| AskingPeer {
            peer,
            settings: self.settings.borrow().settings.clone(),
        })
    }

    /// Refuses a Selection that chooses a Mode past its Peer's ceiling, where
    /// it is asked for no Session.
    pub(crate) fn refuse_mode_past_ceiling(
        &self,
        selection: PeerSelection<'_>,
    ) -> Result<(), PastCeiling> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .refuse_mode_past_ceiling(selection)
    }

    /// Records the Approval Posture `session_id`, which owns its Provider
    /// actor, is to run `provider` under as it stands now, and answers it, for
    /// the Turn or the start about to be handed it: the one it is held to run
    /// under until its Provider says it has taken another, or it begins
    /// another Turn.
    ///
    /// A pinned posture and a Subagent's are the Session's own, where they
    /// are of the Provider it runs on; any other is what `settings` give that
    /// Provider, read as the kind the Server hosts it as now, so a Provider
    /// hosted as Native under an ID an ACP Provider could take acts under
    /// none. What runs for a Peer is held to its ceiling here too, so no Turn
    /// beginning as that is lowered slips past it.
    pub(crate) fn record_running_posture(
        &self,
        session_id: SessionId,
        provider: &ProviderId,
        settings: &EffectiveSettings,
    ) -> Option<ApprovalPosture> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let posture = state.posture_in_force(session_id, provider, settings);
        match &posture {
            Some(posture) => {
                state.running_postures.insert(session_id, posture.clone());
            }
            None => {
                state.running_postures.remove(&session_id);
            }
        }
        posture
    }

    /// Holds every remote brokered Subagent `which` names, by its Session and
    /// the Peer owning it, to that Peer's ceiling as it stands now, and
    /// everything beneath each here: answering what each Provider actor among
    /// them is owed to deliver of it. It only ever lowers what they hold, so a
    /// ceiling raised has none of them run any further than they did. One
    /// whose history is not read in runs nothing, and is held as it is read.
    pub(crate) fn hold_to_ceilings(
        &self,
        which: impl Fn(SessionId, &str) -> bool,
    ) -> Vec<ApprovalPostureUpdate> {
        let settings = self.settings.borrow().settings.clone();
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let heads = state.heads_held(which);
        state.inherit_tree_postures(
            &self.storage,
            heads.iter().map(|(head, _)| *head),
            &settings,
            PostureDelivery::Owed,
        );
        let mut updates = Vec::new();
        for (head, _) in heads {
            updates.extend(state.outstanding_posture_update(head));
            updates.extend(state.brokered_updates_beneath(head));
        }
        updates
    }

    /// The Sessions, among every remote brokered Subagent `which` names and
    /// everything beneath each here, that own a Provider actor at work under
    /// a posture past the owning Peer's ceiling as it stands now: what has
    /// not been brought down to it by being told of it. Each comes after
    /// whatever stands above it.
    pub(crate) fn working_past_ceilings(
        &self,
        which: impl Fn(SessionId, &str) -> bool,
    ) -> Vec<SessionId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .heads_held(which)
            .into_iter()
            .flat_map(|(head, ceiling)| {
                let mut owners = state.owners_headed_by(&[head]);
                owners.retain(|owner| state.works_past(*owner, ceiling));
                owners
            })
            .collect()
    }
}

impl SessionStoreState {
    /// [`SessionStore::ceiling_of`], under the store's lock: the lowest there
    /// is for a Peer enrolled no longer.
    pub(in crate::sessions) fn ceiling_of(&self, peer: &str) -> PostureCeiling {
        self.peer_ceilings
            .as_ref()
            .and_then(|ceilings| ceilings.posture_ceiling(peer))
            .unwrap_or(PostureCeiling::Ask)
            .in_force()
    }

    /// The ceiling `session_id` is held to as a Peer's own work: the Peer's
    /// heading the tree it stands in, where one does.
    pub(in crate::sessions) fn ceiling_over(
        &self,
        session_id: SessionId,
    ) -> Option<PostureCeiling> {
        self.owning_peer_of_tree(session_id)
            .map(|peer| self.ceiling_of(&peer))
    }

    /// Every remote brokered Subagent `which` names whose history is read in,
    /// beside the ceiling it is held to.
    fn heads_held(
        &self,
        which: impl Fn(SessionId, &str) -> bool,
    ) -> Vec<(SessionId, PostureCeiling)> {
        self.sessions
            .iter()
            .filter_map(|(head, record)| {
                let peer = &record
                    .snapshot
                    .session
                    .remote_parent
                    .as_ref()?
                    .peer_fingerprint;
                (which(*head, peer) && !self.is_deferred(*head))
                    .then(|| (*head, self.ceiling_of(peer)))
            })
            .collect()
    }

    /// Whether anything is at work on the Provider actor `owner` owns under a
    /// posture `ceiling` does not allow: a Turn, or a Watch, whose outcome
    /// wakes its Agent to a Turn its Provider begins by itself, under whatever
    /// posture it last took.
    fn works_past(&self, owner: SessionId, ceiling: PostureCeiling) -> bool {
        self.running_postures
            .get(&owner)
            .is_some_and(|running| !ceiling.allows(running))
            && self.actor_subtree(owner).into_iter().any(|session_id| {
                !self.own_watches(session_id).is_empty()
                    || self
                        .sessions
                        .get(&session_id)
                        .is_some_and(SessionRecord::is_at_work_itself)
            })
    }

    /// The posture `session_id` would run `provider` under were it to begin
    /// now, as [`SessionStore::record_running_posture`] says.
    fn posture_in_force(
        &self,
        session_id: SessionId,
        provider: &ProviderId,
        settings: &EffectiveSettings,
    ) -> Option<ApprovalPosture> {
        let posture = self
            .sessions
            .get(&session_id)
            .map(|record| &record.snapshot.session)
            .and_then(|session| {
                session
                    .approval_posture
                    .as_ref()
                    .filter(|posture| posture.pinned || session.is_subagent())
            })
            .map(|posture| posture.value.clone())
            .filter(|posture| posture.governs(provider))
            .or_else(|| self.setting_posture(provider, settings))?;
        Some(
            self.ceiling_over(session_id)
                .and_then(|ceiling| ceiling.clamped(&posture))
                .unwrap_or(posture),
        )
    }

    /// Refuses the Peer `asking`, where one is, having `session_id` work
    /// while any of it would run past its ceiling, leaving what the Session
    /// holds as it is. The Session is judged by each posture the work might
    /// come to run under:
    ///
    /// - the one it holds;
    /// - the one its next Turn would begin under, which differs from that
    ///   while a change of the Settings is being taken up, and which refuses
    ///   the Peer wherever it cannot be named, as how far it runs is not
    ///   known then;
    /// - the one its Provider is at work under, which outlives a lower one
    ///   until its Provider takes that: from its next Turn alone, as Codex
    ///   does, or never, where Claude fails to answer. Until then a steer
    ///   would join work past the ceiling, so nothing is taken behind it
    ///   either. Nor is it while a Subagent beneath the Session works so,
    ///   which its Agent could steer in turn.
    pub(in crate::sessions) fn refuse_work_past_ceiling(
        &self,
        session_id: SessionId,
        asking: Option<&AskingPeer<'_>>,
    ) -> Result<(), PastCeiling> {
        let Some(AskingPeer { peer, settings }) = asking else {
            return Ok(());
        };
        let ceiling = self.ceiling_of(peer);
        if ceiling.is_unrestricted() {
            return Ok(());
        }
        let Some(session) = self
            .sessions
            .get(&session_id)
            .map(|record| &record.snapshot.session)
        else {
            return Ok(());
        };
        let held = session.approval_posture.as_ref().map(|held| &held.value);
        let next = match &session.agent_selection {
            Some(selection) => self.posture_in_force(session_id, &selection.provider, settings),
            None => held.cloned(),
        };
        let asked = if held.is_some_and(|held| !ceiling.allows(held))
            || next.is_none_or(|next| !ceiling.allows(&next))
        {
            PastCeilingAsk::Work
        } else if std::iter::once(session_id)
            .chain(self.actor_owners_beneath(session_id))
            .any(|owner| self.works_past(owner, ceiling))
        {
            PastCeilingAsk::WorkUnderWay
        } else {
            return Ok(());
        };
        Err(PastCeiling { ceiling, asked })
    }

    /// Refuses the Peer `peer`, where one asks, having a Session take
    /// `posture` where that is past its ceiling.
    pub(super) fn refuse_posture_past_ceiling(
        &self,
        posture: &ApprovalPosture,
        peer: Option<&str>,
    ) -> Result<(), PastCeiling> {
        match peer.map(|peer| self.ceiling_of(peer)) {
            Some(ceiling) if !ceiling.allows(posture) => Err(PastCeiling {
                ceiling,
                asked: PastCeilingAsk::Posture,
            }),
            _ => Ok(()),
        }
    }

    /// Refuses `selection` where it chooses a Mode its Peer may not: some
    /// Providers' relax what they ask permission for, so a Peer chooses one
    /// only where it is held to nothing (ADR-0093).
    pub(in crate::sessions) fn refuse_mode_past_ceiling(
        &self,
        selection: PeerSelection<'_>,
    ) -> Result<(), PastCeiling> {
        let ceiling = self.ceiling_of(selection.peer);
        if selection.names_mode && !ceiling.is_unrestricted() {
            return Err(PastCeiling {
                ceiling,
                asked: PastCeilingAsk::Mode,
            });
        }
        Ok(())
    }

    /// The posture a Session a Peer asks for is begun under, where it is to be
    /// an override of its own: `asked`, which is refused past its Peer's
    /// ceiling; or, with none asked for and its Provider's Setting
    /// past that, the Setting's held to it. That is pinned as any override
    /// is, so no change of the Settings takes the Session past the ceiling
    /// its Peer began it under.
    pub(in crate::sessions) fn opening_posture(
        &self,
        asked: Option<&ApprovalPosture>,
        beginning: &PeerBeginning<'_>,
        settings: &EffectiveSettings,
    ) -> Result<Option<ApprovalPosture>, PastCeiling> {
        self.refuse_mode_past_ceiling(beginning.selection)?;
        let peer = beginning.selection.peer;
        if let Some(asked) = asked {
            self.refuse_posture_past_ceiling(asked, Some(peer))?;
            return Ok(Some(asked.clone()));
        }
        // With no Provider to be had its first Turn fails, running nothing.
        let Some(provider) = &beginning.provider else {
            return Ok(None);
        };
        let ceiling = self.ceiling_of(peer);
        match self.setting_posture(provider, settings) {
            Some(setting) => Ok(ceiling.clamped(&setting)),
            None if ceiling.is_unrestricted() => Ok(None),
            None => Err(PastCeiling {
                ceiling,
                asked: PastCeilingAsk::Posture,
            }),
        }
    }

    /// Holds the remote brokered Subagent `head` to `ceiling`, where what it
    /// holds is past it. Reports whether what it is to hold landed.
    pub(super) fn hold_head_to_ceiling(
        &mut self,
        storage: &StorageSink,
        head: SessionId,
        ceiling: PostureCeiling,
        delivery: PostureDelivery,
    ) -> bool {
        let Some(current) = self
            .sessions
            .get(&head)
            .and_then(|record| record.snapshot.session.approval_posture.clone())
        else {
            return true;
        };
        let Some(value) = ceiling.clamped(&current.value) else {
            return true;
        };
        let held = HeldPosture {
            value,
            pinned: current.pinned,
            clamped: true,
        };
        self.hold_posture(storage, head, held.reading(Some(&current), delivery))
    }
}

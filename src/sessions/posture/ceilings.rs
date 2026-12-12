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

use std::collections::{BTreeSet, VecDeque};

use tokio::sync::watch;

use super::{ApprovalPostureUpdate, HeldPosture, PostureDelivery};
use crate::protocol::{
    ApprovalPosture, Author, EffectiveSettings, PeerCapability, PostureCeiling, ProviderId,
    SessionError, SessionId, SettingsSnapshot,
};
use crate::provider::Report;
use crate::sessions::{SessionRecord, SessionStore, SessionStoreState};
use crate::storage::StorageSink;

/// How far each Peer's work may run on its own here, as it stands at the
/// moment of asking: a Peer's Grant is edited while the Server runs, so
/// nothing here is recorded once. Asked under the store's lock, which
/// [`SessionStore`] says what may run under.
pub(crate) trait PeerCeilings: Send + Sync {
    /// The ceiling of the Peer with fingerprint `peer`, where one is enrolled.
    fn posture_ceiling(&self, peer: &str) -> Option<PostureCeiling>;

    /// Whether the Peer with fingerprint `peer` is enrolled and allowed what
    /// `capability` allows: what its words, in the work they set going here,
    /// reach of GitHub through the Broker (ADR-0114).
    fn allows(&self, peer: &str, capability: PeerCapability) -> bool;
}

/// What was refused for going past a Peer's Posture Ceiling: asked by the Peer,
/// or by a Sidekick here that has taken words of it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PastCeiling {
    pub(crate) ceiling: PostureCeiling,
    refused: Refused,
}

/// What was refused, and who asked it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Refused {
    /// An Approval Posture a Peer would have a Session take.
    Posture,
    /// A Session a Peer would begin on a Provider Shaman can name no posture
    /// of.
    UnnamedPosture,
    /// A Model Option only a Peer held to nothing may choose, an ACP
    /// Provider's `mode` (ADR-0093).
    Mode,
    /// Work a Peer asked of a Session.
    PeersWork(Overreach),
    /// Work a Sidekick asked of a Session here.
    SidekicksWork(Overreach),
}

/// How a Session's work would run past a ceiling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Overreach {
    /// It holds a posture past it, or follows a Setting past it.
    Above,
    /// It holds one past it and has no Provider yet, until when it can be set
    /// no other.
    AboveBeforeItsProvider,
    /// Shaman can name no posture of it, so how far it runs is not known.
    Unnamed,
    /// It was brought down to it while it, or a Subagent beneath it, is at
    /// work still under the posture it held before.
    UnderWay,
}

impl PastCeiling {
    /// The refusal as the Session API answers it.
    pub(crate) fn error(self) -> SessionError {
        SessionError::posture_ceiling_exceeded(self.ceiling, self.to_string())
    }
}

/// Each says only what is so and what can be done: a Peer held to the lowest
/// ceiling may be one since removed, whose limit nobody can raise.
impl std::fmt::Display for PastCeiling {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let limit = self.ceiling.wire_name();
        match self.refused {
            Refused::Posture => write!(
                formatter,
                "That approval posture is above the `{limit}` limit that server sets here. Its \
                 owner can raise it there."
            ),
            Refused::UnnamedPosture => write!(
                formatter,
                "How far that provider's agent works on its own is not known, and that server \
                 limits it to `{limit}` here. Its owner can raise the limit there."
            ),
            Refused::Mode => write!(
                formatter,
                "Choosing a mode takes unrestricted access on that server, and its limit here is \
                 `{limit}`. Its owner can raise it there."
            ),
            Refused::PeersWork(Overreach::Above) => write!(
                formatter,
                "This session's approval posture is above the `{limit}` limit that server sets \
                 here. Lower it to go on, or have its owner raise the limit there."
            ),
            Refused::PeersWork(Overreach::AboveBeforeItsProvider) => write!(
                formatter,
                "This session's approval posture is above the `{limit}` limit that server sets \
                 here. It can be lowered once the session's provider has started, or that \
                 server's owner can raise the limit there."
            ),
            Refused::PeersWork(Overreach::Unnamed) => write!(
                formatter,
                "How far this session works on its own is not known yet, and that server limits \
                 it to `{limit}` here. Try again once the session's provider is running, or have \
                 that server's owner raise the limit there."
            ),
            Refused::PeersWork(Overreach::UnderWay) => write!(
                formatter,
                "This session is still working under an approval posture above the `{limit}` \
                 limit that server sets here. Stop it, or wait until it is done, to go on."
            ),
            Refused::SidekicksWork(overreach) => {
                let (why, remedy) = match overreach {
                    Overreach::Above => (
                        "That session's approval posture is above",
                        "The user can lower that session's approval posture",
                    ),
                    Overreach::AboveBeforeItsProvider => (
                        "That session's approval posture is above",
                        "The user can lower it once that session's provider has started",
                    ),
                    Overreach::Unnamed => (
                        "That session may work on its own further than",
                        "Try again once that session's provider is running",
                    ),
                    Overreach::UnderWay => (
                        "That session is still working under an approval posture above",
                        "Try again once it is done",
                    ),
                };
                write!(
                    formatter,
                    "{why} `{limit}`, the limit on {HEARD}, so nothing was sent. {remedy}, or \
                     {UNHEARD}."
                )
            }
        }
    }
}

/// Whose limit a Sidekick is refused by, removed since or not.
const HEARD: &str = "work for a device that paired with this server and has given this Sidekick \
                     session instructions";

/// The way on that is always open to a Sidekick so refused.
const UNHEARD: &str = "ask from a Sidekick session no paired device has written to";

/// The limit the Sidekick of a Session here is held to now, being the lowest
/// ceiling of the Peers it has taken words of and below `unrestricted`. It
/// holds what the Sidekick does that no Session here has a posture to judge it
/// by: it does nothing on a Remote but spawn Subagents there and work with
/// those, and nothing that is [`UsersAlone`]. A Remote judges what this Server
/// asks by the Grant this Server holds there and knows nothing of the Peer,
/// which would so reach, one machine on, what it never paired with (ADR-0105).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SidekickLimit(PostureCeiling);

/// What a Sidekick held to a limit is refused wherever it would do it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsersAlone {
    /// Changing a Setting: this Server's administration, which no Peer is let
    /// do.
    Settings,
    /// Storing, changing or forgetting a Memory, which no Peer reaches and
    /// every later Sidekick goes by, the user's own included.
    Memories,
    /// Cloning a Repository, which brings what a Peer names onto a machine as a
    /// Workspace of the user's.
    Clones,
    /// Linking or unlinking an issue or a pull request to a Session, or
    /// watching one, which a Peer's words would so do here through the user's
    /// own sign-in to a Forge (ADR-0112).
    Links,
    /// Changing anything on a Forge, as the user signed in to it here.
    ForgeWrites,
}

impl SidekickLimit {
    /// Why it is refused anything on a Remote but what spawning there takes.
    pub(crate) fn refuses_a_remote(self) -> String {
        format!(
            "While held to `{}`, the limit on {HEARD}, a Sidekick does nothing on another server \
             but spawn subagents there, and read, message, answer and stop those, so that server \
             was asked nothing. The user can do this themselves, or {UNHEARD}.",
            self.0.wire_name()
        )
    }

    /// Why a listing ranging over every Server lists none of a Remote's.
    pub(crate) fn leaves_remotes_out(self) -> String {
        format!(
            "Only what is on this server is listed, and nothing of any remote: while held to \
             `{}`, the limit on {HEARD}, a Sidekick lists no sessions on another server. The user \
             can look there themselves, or {UNHEARD}.",
            self.0.wire_name()
        )
    }

    /// Why it may not do `what`, on this Server or any other.
    pub(crate) fn refuses(self, what: UsersAlone) -> String {
        let (does, undone, yet) = match what {
            UsersAlone::Settings => (
                "can change no setting",
                "nothing was changed",
                "change it themselves, or ",
            ),
            // No Client reaches a Memory, so its user has no other way to it.
            UsersAlone::Memories => (
                "can store, change and forget no memory",
                "every memory stands as it did",
                "",
            ),
            UsersAlone::Clones => (
                "can clone no repository, here or on another server",
                "nothing was cloned",
                "clone it themselves, or ",
            ),
            UsersAlone::Links => (
                "can link, unlink and watch no issue or pull request",
                "every session links and watches what it did",
                "link it themselves, or ",
            ),
            UsersAlone::ForgeWrites => (
                "can change nothing on GitHub",
                "nothing there was changed",
                "make the change themselves, or ",
            ),
        };
        format!(
            "While held to `{}`, the limit on {HEARD}, a Sidekick {does}, so {undone}. The user \
             can {yet}{UNHEARD}.",
            self.0.wire_name()
        )
    }

    /// Why a Report of work it set going on a Remote gives nothing written
    /// there.
    fn withholds_a_report(self) -> String {
        format!(
            "What was written there is left out: while held to `{}`, the limit on {HEARD}, a \
             Sidekick reads nothing on another server but the subagents it spawned there. The \
             user can look there themselves, or {UNHEARD}.",
            self.0.wire_name()
        )
    }
}

/// The Peers each Session deleted by this process had taken words of, where
/// it had of any: what its Sidekick had on its way as it was deleted is held to
/// their ceilings still. Only the latest are kept, as a Prompt on its way
/// outlives its Sidekick by moments and no more.
#[derive(Default)]
pub(in crate::sessions) struct HeardByDeleted(VecDeque<(SessionId, BTreeSet<String>)>);

/// How many deleted Sessions are remembered for the Peers they had heard.
const DELETED_HEARD_KEPT: usize = 1024;

impl HeardByDeleted {
    pub(in crate::sessions) fn keep(&mut self, session_id: SessionId, heard: BTreeSet<String>) {
        if heard.is_empty() {
            return;
        }
        if self.0.len() == DELETED_HEARD_KEPT {
            self.0.pop_front();
        }
        self.0.push_back((session_id, heard));
    }

    fn of(&self, session_id: SessionId) -> Option<&BTreeSet<String>> {
        self.0
            .iter()
            .rev()
            .find_map(|(deleted, heard)| (*deleted == session_id).then_some(heard))
    }
}

/// Who asks for work that a ceiling may hold.
#[derive(Clone, Copy)]
pub(in crate::sessions) enum Asker<'a> {
    /// A Peer, by its fingerprint.
    Peer(&'a str),
    /// The Sidekick of a Session here, which carries on what each Peer it has
    /// taken words of told it.
    Sidekick(SessionId),
}

impl<'a> Asker<'a> {
    /// The Peer `peer`, where work is asked for through one, whoever there it
    /// is asked by; or the Sidekick here `author` names. `None` for the user
    /// here, whom nothing holds.
    pub(in crate::sessions) fn of(peer: Option<&'a str>, author: Option<&Author>) -> Option<Self> {
        peer.map(Self::Peer).or_else(|| {
            author
                .and_then(Author::sidekick_session)
                .map(Self::Sidekick)
        })
    }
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

    /// Refuses the Peer `peer`, or the Sidekick here `author` names, having
    /// `session_id` work past a ceiling it is held to, as admitting its Prompt
    /// would ([`Self::admit_asked_by`]): asked ahead of what a Prompt is made
    /// ready with, so a Prompt bound to be refused leaves nothing behind.
    pub(crate) fn refuse_work_past_ceiling(
        &self,
        session_id: SessionId,
        peer: Option<&str>,
        author: Option<&Author>,
    ) -> Result<(), PastCeiling> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .refuse_work_past_ceiling(session_id, Asker::of(peer, author), &self.settings)
    }

    /// The limit the Sidekick of `sidekick` is held to now, where it is held
    /// to any: asked as it calls, so a ceiling raised or lowered since it took
    /// a Peer's words counts from its next call.
    pub(crate) fn sidekick_limit(&self, sidekick: SessionId) -> Option<SidekickLimit> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sidekick_limit(sidekick)
    }

    /// Notes that `session_id` is about to take words of the Peer `peer`, as
    /// [`SessionStoreState::note_heard`] does, ahead of handing them to its
    /// Provider.
    pub(crate) fn note_heard(&self, session_id: SessionId, peer: &str) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .note_heard(session_id, Some(peer));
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

    /// Notes that `session_id` takes words of the Peer `peer`, where one
    /// speaks: for the Session heading its tree, whose Agent hears of all that
    /// is done beneath it. Noted before what was said is committed, so no save
    /// holds the words and not whose they are.
    pub(in crate::sessions) fn note_heard(&mut self, session_id: SessionId, peer: Option<&str>) {
        let Some(peer) = peer else {
            return;
        };
        let head = self.top_level_of(session_id).unwrap_or(session_id);
        if let Some(record) = self.sessions.get_mut(&head)
            && record.heard_peers.insert(peer.to_owned())
        {
            record.unsaved.note_summary();
        }
    }

    /// The ceiling `asker` is held to, where it is held to any: a Peer's own,
    /// and for a Sidekick the lowest of those of the Peers it has taken words
    /// of. A Peer enrolled no longer holds it to the lowest there is, as what
    /// it said is in the conversation still.
    fn ceiling_on(&self, asker: Asker<'_>) -> Option<PostureCeiling> {
        match asker {
            Asker::Peer(peer) => Some(self.ceiling_of(peer)),
            Asker::Sidekick(sidekick) => self
                .sessions
                .get(&sidekick)
                .map(|record| &record.heard_peers)
                .or_else(|| self.heard_by_deleted.of(sidekick))?
                .iter()
                .map(|peer| self.ceiling_of(peer))
                .min_by_key(|ceiling| ceiling.level()),
        }
    }

    /// The lowest Posture Ceiling of the Peers whose work the tree of
    /// `session_id` is, where any Peer's it is: the Peer owning it, where one
    /// spawned it here, and each whose words the Session heading it has taken.
    pub(in crate::sessions) fn peers_ceiling_over(
        &self,
        session_id: SessionId,
    ) -> Option<PostureCeiling> {
        let heard = self
            .top_level_of(session_id)
            .and_then(|head| self.ceiling_on(Asker::Sidekick(head)));
        self.ceiling_over(session_id)
            .into_iter()
            .chain(heard)
            .min_by_key(|ceiling| ceiling.level())
    }

    /// Whether every Peer whose work the tree of `session_id` is, as
    /// [`Self::peers_ceiling_over`] finds them, allows what `capability`
    /// allows: so where no Peer's it is. One removed allows nothing.
    pub(in crate::sessions) fn peers_allow_over(
        &self,
        session_id: SessionId,
        capability: PeerCapability,
    ) -> bool {
        let Some(ceilings) = self.peer_ceilings.as_ref() else {
            return true;
        };
        let owner = self.owning_peer_of_tree(session_id);
        let heard = self
            .top_level_of(session_id)
            .and_then(|head| {
                self.sessions
                    .get(&head)
                    .map(|record| &record.heard_peers)
                    .or_else(|| self.heard_by_deleted.of(head))
            })
            .into_iter()
            .flatten()
            .cloned();
        owner
            .into_iter()
            .chain(heard)
            .all(|peer| ceilings.allows(&peer, capability))
    }

    /// [`SessionStore::sidekick_limit`], under the store's lock.
    fn sidekick_limit(&self, sidekick: SessionId) -> Option<SidekickLimit> {
        self.ceiling_on(Asker::Sidekick(sidekick))
            .filter(|ceiling| !ceiling.is_unrestricted())
            .map(SidekickLimit)
    }

    /// `reports`, about to be handed to `session_id`'s Agent, as it may be
    /// given them now: one of work a Sidekick set going on a Remote says,
    /// while the Sidekick is held to a limit, what became of that work and
    /// nothing written there, since a Report of it reads that Remote for the
    /// Sidekick. Judged each time they are taken, and as they are taken rather
    /// than as they were raised: a Peer's own words may be what begins the
    /// Turn that carries one raised before them, and one its Provider never
    /// took is told as the limit stands when it is taken again.
    pub(in crate::sessions) fn withhold_remote_words(
        &self,
        session_id: SessionId,
        reports: Vec<Report>,
    ) -> Vec<Report> {
        let why = self
            .sidekick_limit(session_id)
            .map(SidekickLimit::withholds_a_report);
        reports
            .into_iter()
            .map(|report| match report {
                Report::Sidekick(report) => report.withholding_a_remotes(why.clone()).into(),
                report => report,
            })
            .collect()
    }

    /// Refuses `asker`, where one held to a ceiling asks, having `session_id`
    /// work while any of it would run past that, leaving what the Session
    /// holds as it is. The Session is judged by each posture the work might
    /// come to run under:
    ///
    /// - the one it holds;
    /// - the one its next Turn would begin under, which differs from that
    ///   while a change of the Settings is being taken up, and which refuses
    ///   it wherever it cannot be named, as how far it runs is not known then;
    /// - the one its Provider is at work under, which outlives a lower one
    ///   until its Provider takes that: from its next Turn alone, as Codex
    ///   does, or never, where Claude fails to answer. Until then a steer
    ///   would join work past the ceiling, so nothing is taken behind it
    ///   either. Nor is it while a Subagent beneath the Session works so,
    ///   which its Agent could steer in turn.
    pub(in crate::sessions) fn refuse_work_past_ceiling(
        &self,
        session_id: SessionId,
        asker: Option<Asker<'_>>,
        settings: &watch::Receiver<SettingsSnapshot>,
    ) -> Result<(), PastCeiling> {
        let Some(asker) = asker else {
            return Ok(());
        };
        let Some(ceiling) = self.ceiling_on(asker) else {
            return Ok(());
        };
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
            Some(selection) => {
                let settings = settings.borrow().settings.clone();
                self.posture_in_force(session_id, &selection.provider, &settings)
            }
            None => held.cloned(),
        };
        let above = held.is_some_and(|held| !ceiling.allows(held))
            || next.as_ref().is_some_and(|next| !ceiling.allows(next));
        let overreach = if above && session.agent_selection.is_some() {
            Overreach::Above
        } else if above {
            Overreach::AboveBeforeItsProvider
        } else if next.is_none() {
            Overreach::Unnamed
        } else if std::iter::once(session_id)
            .chain(self.actor_owners_beneath(session_id))
            .any(|owner| self.works_past(owner, ceiling))
        {
            Overreach::UnderWay
        } else {
            return Ok(());
        };
        Err(PastCeiling {
            ceiling,
            refused: match asker {
                Asker::Peer(_) => Refused::PeersWork(overreach),
                Asker::Sidekick(_) => Refused::SidekicksWork(overreach),
            },
        })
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
                refused: Refused::Posture,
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
                refused: Refused::Mode,
            });
        }
        Ok(())
    }

    /// The posture a Session a Peer asks for is begun under, where it is to be
    /// an override of its own: `asked`, which is refused past its Peer's
    /// ceiling; or, with none asked for and its Provider's Setting past that,
    /// the Setting's held to it. That is pinned as any override is, so no
    /// change of the Settings takes the Session past the ceiling its Peer
    /// began it under.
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
                refused: Refused::UnnamedPosture,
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

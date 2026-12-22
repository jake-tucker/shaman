//! The plan of a Session's Transcript: which entries a reader sees, which of
//! them share a unit, and how far each unit's disclosure is open.
//!
//! The plan walks units. A unit owns the Transcript entries that a Client
//! draws as one block, and is what keying, memoization and a press address,
//! so which entries share a unit is answered in one walk rather than in each
//! of those places. Most units hold exactly one entry; a Group holds a run of
//! adjacent Activities that form one sort of Group; a Turn Fold's marker
//! holds none, standing instead where the entries its Turn hides would have
//! been. Which entries a folded Turn hides is decided before the walk, in
//! `TurnFolding`, because a Turn Fold keys on the Turn rather than
//! on the entry adjacency the walk reads.
//!
//! Disclosure is a Client's own: the Fold, Group and Turn Fold axes are held
//! per Session view, never reach the Session and die with the process. How a
//! unit is drawn, and what is counted in wrapped rows, is each Client's; the
//! plan names no cell, no row and no colour.

#[cfg(any(test, feature = "test-support"))]
use std::cell::Cell;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    sync::atomic::{AtomicU64, Ordering},
};

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, Author, CompactionTrigger, FoldPosture, GroupPosture,
    InitialPrompt, Message, MessageId, MessageRole, PromptId, PublishVisualResult,
    ReasoningVisibility, SessionId, SessionRevision, SessionSnapshot, ToolCallVisibility,
    TranscriptItem, TranscriptSettings, Turn, TurnId, TurnStatus,
};

use crate::visuals::{UnplacedTurnVisual, unplaced_turn_visuals_for_folds};

/// Which way a disclosure axis leans before any per-entry override.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum DisclosurePosture {
    /// Entries keep their compact presentation unless the reader opened that
    /// one.
    #[default]
    Closed,
    /// Entries show everything unless the reader closed that one.
    Open,
}

/// The Fold axis is the one a Setting speaks for, so the posture a Session
/// view opens at is stated in the protocol's terms and lowered here.
impl From<FoldPosture> for DisclosurePosture {
    fn from(posture: FoldPosture) -> Self {
        match posture {
            FoldPosture::Folded => Self::Closed,
            FoldPosture::Expanded => Self::Open,
        }
    }
}

/// A fresh stamp for a disclosure axis whose state just moved, so a reading
/// kept against that state can tell it from a changed one without hashing
/// every override the axis holds. Stamps come from one count across the
/// process, so no two states share one — not even those of two axes built
/// afresh — save the stamp `0` every empty default carries, and those are
/// the same state.
fn next_disclosure_stamp() -> u64 {
    static STAMPS: AtomicU64 = AtomicU64::new(1);
    STAMPS.fetch_add(1, Ordering::Relaxed)
}

/// One client's state for one disclosure axis of one Session's Transcript:
/// the posture the view leans to, plus the entries the reader flipped away
/// from it. Disclosure is presentation only, so this never reaches the
/// Session, never syncs between clients, and dies with the process. The axis
/// is generic over what it keys on because the Transcript's axes disclose
/// different things: Groups and Folds key on an Activity, a Turn Fold on the
/// Turn it stands for.
#[derive(Clone, Debug)]
struct DisclosureAxis<Id> {
    posture: DisclosurePosture,
    overrides: HashSet<Id>,
    /// Moves with every change to the two fields above; see
    /// [`next_disclosure_stamp`].
    stamp: u64,
}

/// Written out rather than derived because a derived `Default` would demand
/// one of the key type, which an empty axis has no use for.
impl<Id> Default for DisclosureAxis<Id> {
    fn default() -> Self {
        Self {
            posture: DisclosurePosture::default(),
            overrides: HashSet::new(),
            stamp: 0,
        }
    }
}

impl<Id: Copy + Eq + Hash> DisclosureAxis<Id> {
    fn is_closed(&self, id: Id) -> bool {
        (self.posture == DisclosurePosture::Closed) != self.overrides.contains(&id)
    }

    /// Flips the whole axis between closed-by-default and open-by-default.
    /// Per-entry overrides are dropped so one invocation always reaches a
    /// posture the reader can predict.
    fn toggle_posture(&mut self) {
        let next = match self.posture {
            DisclosurePosture::Closed => DisclosurePosture::Open,
            DisclosurePosture::Open => DisclosurePosture::Closed,
        };
        self.reset_to(next);
    }

    /// Resets the whole axis to `posture`, dropping every per-entry override
    /// and moving the stamp so any cached plan re-reads the axis.
    fn reset_to(&mut self, posture: DisclosurePosture) {
        self.posture = posture;
        self.overrides.clear();
        self.stamp = next_disclosure_stamp();
    }

    /// Drops the overrides holding entries open, leaving the ones holding
    /// entries closed. Under the closed posture every override is an opening,
    /// so all of them go; under the open posture none is, so none does — which
    /// is what makes this a one-way close rather than a reset to the posture.
    fn close_opened_entries(&mut self) {
        if self.posture == DisclosurePosture::Closed && !self.overrides.is_empty() {
            self.overrides.clear();
            self.stamp = next_disclosure_stamp();
        }
    }

    /// Flips one entry between the axis's two steps, whichever way the reader
    /// left it.
    fn toggle(&mut self, id: Id) {
        self.set_closed(id, !self.is_closed(id));
    }

    fn set_closed(&mut self, id: Id, closed: bool) {
        let moved = if (self.posture == DisclosurePosture::Closed) == closed {
            self.overrides.remove(&id)
        } else {
            self.overrides.insert(id)
        };
        if moved {
            self.stamp = next_disclosure_stamp();
        }
    }

    /// Digest of the axis state, so the view cache rebuilds when it changes.
    fn fingerprint(&self) -> u64 {
        let mut hasher = std::hash::DefaultHasher::new();
        (self.posture as u8).hash(&mut hasher);
        self.overrides.len().hash(&mut hasher);
        id_set_digest(&self.overrides).hash(&mut hasher);
        hasher.finish()
    }

    fn stamp(&self) -> u64 {
        self.stamp
    }
}

/// How far one entry's Fold is open. A Fold may open in stages: every
/// foldable entry has `Folded` and `Expanded`, and a settled command Activity
/// or Tool Call adds `Peek` between them — the tail of its output behind a
/// fold marker.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FoldStep {
    /// The entry's most compact presentation.
    Folded,
    /// The intermediate step of a staged Fold: part of what the Fold hides,
    /// behind a marker counting the rest.
    Peek,
    /// Everything stored.
    Expanded,
}

/// One client's Fold state for one Session's Transcript: the posture the view
/// leans to, plus the step the reader put each entry at. Like every disclosure
/// axis this is presentation only, so it never reaches the Session, never
/// syncs between clients, and dies with the process.
#[derive(Clone, Debug, Default)]
pub struct TranscriptFolds {
    posture: DisclosurePosture,
    overrides: HashMap<ActivityId, FoldOverride>,
    /// Moves with every change to the two fields above; see
    /// [`next_disclosure_stamp`].
    stamp: u64,
}

#[derive(Clone, Copy, Debug)]
struct FoldOverride {
    step: FoldStep,
    source: FoldOverrideSource,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FoldOverrideSource {
    Persistent,
    Automatic,
}

impl TranscriptFolds {
    /// A fresh Session view's Fold state: nothing the reader has touched yet,
    /// leaning the way the `transcript.defaultFoldPosture` Setting says a view
    /// opens.
    pub fn opening_at(posture: FoldPosture) -> Self {
        Self {
            posture: posture.into(),
            overrides: HashMap::new(),
            stamp: next_disclosure_stamp(),
        }
    }

    /// Resets the whole axis to `posture`, dropping every per-Activity
    /// override — manual folds and automatic promotions alike — and moving the
    /// stamp so cached rows re-read the axis.
    pub fn reset_to(&mut self, posture: FoldPosture) {
        self.posture = posture.into();
        self.overrides.clear();
        self.stamp = next_disclosure_stamp();
    }

    /// The step an entry presents at: the reader's override if they set one,
    /// otherwise `default` under the closed posture and everything under the
    /// open one. The default is the entry's own because it depends on what the
    /// entry is — a failed command or Tool Call opens to its Peek where a
    /// successful one folds away.
    pub fn resolve(&self, activity_id: ActivityId, default: FoldStep) -> FoldStep {
        if let Some(fold_override) = self.overrides.get(&activity_id) {
            return fold_override.step;
        }
        match self.posture {
            DisclosurePosture::Closed => default,
            DisclosurePosture::Open => FoldStep::Expanded,
        }
    }

    /// An Active Command or Tool Call always enters on its one-line shape. The
    /// posture is for stored entries opening with a Session view; only a
    /// per-Activity override can disclose work that is still running.
    fn resolve_active_output(&self, activity_id: ActivityId) -> FoldStep {
        self.overrides
            .get(&activity_id)
            .map(|fold_override| fold_override.step)
            .unwrap_or(FoldStep::Folded)
    }

    /// The binary reading entries without a Peek use: anything short of
    /// `Expanded` is folded.
    pub fn is_folded(&self, activity_id: ActivityId) -> bool {
        self.resolve(activity_id, FoldStep::Folded) != FoldStep::Expanded
    }

    /// Whether the whole axis stands expanded-by-default.
    pub fn is_open(&self) -> bool {
        self.posture == DisclosurePosture::Open
    }

    /// Flips the whole axis between closed-by-default and open-by-default.
    /// Per-entry steps are dropped so one invocation always reaches a posture
    /// the reader can predict.
    pub fn toggle_posture(&mut self) {
        self.posture = match self.posture {
            DisclosurePosture::Closed => DisclosurePosture::Open,
            DisclosurePosture::Open => DisclosurePosture::Closed,
        };
        self.overrides.clear();
        self.stamp = next_disclosure_stamp();
    }

    pub fn set_step(&mut self, activity_id: ActivityId, step: FoldStep) {
        self.overrides.insert(
            activity_id,
            FoldOverride {
                step,
                source: FoldOverrideSource::Persistent,
            },
        );
        self.stamp = next_disclosure_stamp();
    }

    /// Whether an automatic live-tail promotion may claim this Activity. Any
    /// persistent per-Activity override wins; the general opening posture does
    /// not, because every Active Command or Tool Call begins Folded
    /// independently of it.
    pub fn can_auto_promote(&self, activity_id: ActivityId) -> bool {
        !self.overrides.contains_key(&activity_id)
    }

    pub fn auto_promote(&mut self, activity_id: ActivityId) {
        if self.can_auto_promote(activity_id) {
            self.overrides.insert(
                activity_id,
                FoldOverride {
                    step: FoldStep::Peek,
                    source: FoldOverrideSource::Automatic,
                },
            );
            self.stamp = next_disclosure_stamp();
        }
    }

    /// Drops presentation overrides whose Active Command or Tool Call has
    /// settled. A persistent Fold step carries its provenance beside the step,
    /// so it survives the same status transition.
    pub fn retain_automatic_promotions(&mut self, active: &HashSet<ActivityId>) {
        let before = self.overrides.len();
        self.overrides.retain(|activity_id, fold_override| {
            fold_override.source != FoldOverrideSource::Automatic || active.contains(activity_id)
        });
        if self.overrides.len() != before {
            self.stamp = next_disclosure_stamp();
        }
    }

    pub fn clear_automatic_promotions(&mut self) {
        self.retain_automatic_promotions(&HashSet::new());
    }

    pub fn expand(&mut self, activity_id: ActivityId) {
        self.set_step(activity_id, FoldStep::Expanded);
    }

    pub fn fold(&mut self, activity_id: ActivityId) {
        self.set_step(activity_id, FoldStep::Folded);
    }

    /// Digest of the axis state, so a Client's cache of what it drew rebuilds
    /// when it changes.
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = std::hash::DefaultHasher::new();
        (self.posture as u8).hash(&mut hasher);
        self.overrides.len().hash(&mut hasher);
        let mut digest = 0u64;
        for (id, fold_override) in &self.overrides {
            let mut entry = std::hash::DefaultHasher::new();
            id.hash(&mut entry);
            (fold_override.step as u8).hash(&mut entry);
            digest ^= entry.finish();
        }
        digest.hash(&mut hasher);
        hasher.finish()
    }

    pub(crate) fn stamp(&self) -> u64 {
        self.stamp
    }
}

/// Order-independent digest of a set of ids, so a view-state fingerprint over
/// one never depends on hash iteration order.
fn id_set_digest<Id: Hash>(ids: &HashSet<Id>) -> u64 {
    let mut digest = 0u64;
    for id in ids {
        let mut hasher = std::hash::DefaultHasher::new();
        id.hash(&mut hasher);
        digest ^= hasher.finish();
    }
    digest
}

/// One client's Group state for one Session's Transcript: a Group, named by
/// its first member, collapses to its single header row while its axis is
/// closed. See `DisclosureAxis` for the posture and locality semantics.
#[derive(Clone, Debug, Default)]
pub struct TranscriptGroups(DisclosureAxis<ActivityId>);

impl TranscriptGroups {
    const fn posture_of(posture: GroupPosture) -> DisclosurePosture {
        match posture {
            GroupPosture::Expanded => DisclosurePosture::Open,
            GroupPosture::Collapsed | GroupPosture::Off => DisclosurePosture::Closed,
        }
    }

    /// A fresh Session view's Group state, leaning the way the
    /// `transcript.groups` Setting says a view opens. Under `off` no Group
    /// forms, so the posture it leans to is one nothing reads.
    pub fn opening_at(posture: GroupPosture) -> Self {
        Self(DisclosureAxis {
            posture: Self::posture_of(posture),
            overrides: HashSet::new(),
            stamp: next_disclosure_stamp(),
        })
    }

    /// Resets the whole axis to `posture`, dropping every per-Group override
    /// the reader made and moving the stamp so cached plans re-read the axis.
    pub fn reset_to(&mut self, posture: GroupPosture) {
        self.0.reset_to(Self::posture_of(posture));
    }

    pub fn is_collapsed(&self, group_id: ActivityId) -> bool {
        self.0.is_closed(group_id)
    }

    /// Whether the whole axis stands expanded-by-default.
    pub fn is_open(&self) -> bool {
        self.0.posture == DisclosurePosture::Open
    }

    pub fn toggle_posture(&mut self) {
        self.0.toggle_posture();
    }

    pub fn expand(&mut self, group_id: ActivityId) {
        self.0.set_closed(group_id, false);
    }

    pub fn collapse(&mut self, group_id: ActivityId) {
        self.0.set_closed(group_id, true);
    }

    /// Digest of the axis state; see [`TranscriptFolds::fingerprint`].
    pub fn fingerprint(&self) -> u64 {
        self.0.fingerprint()
    }

    fn stamp(&self) -> u64 {
        self.0.stamp()
    }
}

/// One client's Turn Fold state for one Session's Transcript: a Turn
/// stands as its single marker row while its axis is closed. The axis is
/// binary — a Turn Fold has no Peek — and, like the other two, it is view
/// state of the client that holds it. See `DisclosureAxis` for the posture and
/// locality semantics.
#[derive(Clone, Debug, Default)]
pub struct TranscriptTurnFolds(DisclosureAxis<TurnId>);

impl TranscriptTurnFolds {
    pub fn is_folded(&self, turn_id: TurnId) -> bool {
        self.0.is_closed(turn_id)
    }

    /// Flips the whole axis between folded-by-default and expanded-by-default.
    /// Per-Turn flips are dropped so one invocation always reaches a posture
    /// the reader can predict.
    pub fn toggle_posture(&mut self) {
        self.0.toggle_posture();
    }

    /// Flips one Turn between its marker and the work behind it, which is what
    /// a reader asks for by clicking that marker.
    pub fn toggle(&mut self, turn_id: TurnId) {
        self.0.toggle(turn_id);
    }

    /// Opens one Turn against the axis, which is what interrupting a Turn
    /// asks for: the reader was watching that work, so the fold it settles
    /// into must not close over the place they had reached.
    pub fn expand(&mut self, turn_id: TurnId) {
        self.0.set_closed(turn_id, false);
    }

    /// Folds back every Turn the reader had opened, which is what a newer Turn
    /// beginning does to the ones before it. This is deliberately unlike a
    /// per-entry Fold, whose override is sticky: a Turn Fold exists to compress
    /// past work, so an expansion taken against a Turn lasts only until the
    /// reader moves on to the next one. It only ever closes: a Turn the reader
    /// folded by hand under the expanded posture stays folded, because
    /// compressing past work is no reason to open anything.
    pub fn refold_expanded_turns(&mut self) {
        self.0.close_opened_entries();
    }

    /// Digest of the axis state; see [`TranscriptFolds::fingerprint`].
    pub fn fingerprint(&self) -> u64 {
        self.0.fingerprint()
    }

    fn stamp(&self) -> u64 {
        self.0.stamp()
    }
}

/// The disclosure axes a client renders a Transcript through: which kinds of
/// Activity are visible and Turn Folds decide which entries reach the
/// projection at all, grouping and Groups which of the survivors share a row,
/// and Folds how much of a row shows. Rendering reads all five, so they travel
/// as one input. Three are the reader's own clicks, held per Session; the
/// other two are decided by Settings, which is why they arrive by value from
/// the effective settings rather than as view state a Session keeps.
#[derive(Clone, Copy)]
pub struct TranscriptDisclosure<'a> {
    pub folds: &'a TranscriptFolds,
    pub groups: &'a TranscriptGroups,
    pub turns: &'a TranscriptTurnFolds,
    pub visibility: TranscriptVisibility,
    pub grouping: Grouping,
}

/// Whether a Transcript gathers runs of Activities into Groups at all, read
/// off the `transcript.groups` Setting. Turning grouping off lays every
/// Activity out as its own row in the Transcript already on screen, and any
/// change to `transcript.groups` refolds every held Session view's Group axis
/// to the new posture at once.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Grouping {
    Formed,
    Off,
}

impl Grouping {
    pub const fn of(settings: &TranscriptSettings) -> Self {
        match settings.groups {
            GroupPosture::Off => Self::Off,
            GroupPosture::Collapsed | GroupPosture::Expanded => Self::Formed,
        }
    }
}

/// How a reader sees work in progress and which kinds of Activity a
/// Setting may hide wholesale — read off the effective settings as one value,
/// so the walk deciding which entries are there to be read and the cache key
/// deciding when to read them again cannot disagree about any kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptVisibility {
    pub compact_progress: bool,
    pub reasoning: ReasoningVisibility,
    pub tool_calls: ToolCallVisibility,
}

impl TranscriptVisibility {
    pub const fn of(settings: &TranscriptSettings) -> Self {
        Self {
            compact_progress: settings.compact_progress,
            reasoning: settings.reasoning_visibility,
            tool_calls: settings.tool_call_visibility,
        }
    }
}

/// A Prompt not yet delivered, drawn in the Transcript's position as the user
/// Message it will become: what it asks, and who sent it on the user's behalf
/// where the user did not, so it is drawn apart from the user's own words
/// before it is delivered as after.
#[derive(Clone, Debug)]
pub struct PendingPrompt {
    pub prompt: InitialPrompt,
    pub author: Option<Author>,
}

impl PendingPrompt {
    /// A Prompt the user sent themselves.
    pub fn users(prompt: InitialPrompt) -> Self {
        Self {
            prompt,
            author: None,
        }
    }
}

/// One block of the Transcript a Client draws as a whole: the entries that
/// share a key, a cached drawing, and a press. A unit answers for its key
/// itself, so drawing, memoization, and hit-testing address the unit rather
/// than what it holds.
#[derive(Clone, Debug)]
pub enum TranscriptUnit<'a> {
    /// A Message, with the parent of the Session whose Transcript holds it —
    /// a Delegation names its sender to the reader against that parent.
    Message(&'a Message, Option<SessionId>),
    Activity(&'a Activity),
    /// A Group: a run of one or more adjacent Activities that form one sort
    /// of Group. Collapsed it is the run's single row; expanded it is the header
    /// the run re-collapses from, followed by whatever its sort opens onto.
    /// Never empty: the walk closes a run only once it holds a member.
    Group {
        kind: GroupableKind,
        members: Vec<&'a Activity>,
        expanded: bool,
    },
    /// One member of an expanded Group: an ordinary Activity drawn in the
    /// member gutter. A member is its own unit so its Fold, its cached lines,
    /// and its click target all work exactly as they do standalone. Only the
    /// kinds whose expansion opens onto their members plan these.
    GroupMember(&'a Activity),
    /// A unit an expanded Turn Fold disclosed: the unit it would be
    /// standalone, drawn in the member gutter so the disclosed work reads as
    /// subordinate to the marker it folds back into, exactly as an expanded
    /// Group's members read under their header. Wrapping rather than flagging
    /// keeps member-ness one seam: the inner unit's key, Fold, and click
    /// target all work exactly as they do standalone.
    TurnMember(Box<TranscriptUnit<'a>>),
    /// A Turn's fold: the single marker row standing where the work
    /// the fold hides happened. The entries behind it are absent from the
    /// plan rather than held by this unit, because a Turn Fold hides entries
    /// that are not adjacent — a steer Message and the final agent Message
    /// stay outside a fold whose hidden work surrounds them.
    TurnFold(TurnMarker),
    /// A Prompt not yet delivered — one this client sent that the Session has
    /// not echoed back, or one admitted to begin a Turn its Provider has yet
    /// to start — presenting its Attachments, and whoever sent it on the
    /// user's behalf, as its Message will.
    Provisional(&'a PendingPrompt),
    /// A visual published during a settled Turn that was not placed in that
    /// Turn's visible final Agent Message, preserved outside the Turn Fold and
    /// when Tool Calls are hidden, in publication order.
    UnplacedVisual {
        turn_id: TurnId,
        activity: &'a Activity,
        visual: PublishVisualResult,
    },
}

impl TranscriptUnit<'_> {
    /// The unit's identity across rebuilds and what a press on it resolves
    /// to; see [`UnitKey`].
    pub fn key(&self) -> UnitKey {
        match self {
            Self::Message(message, ..) => match &message.author {
                Some(Author::Sidekick { session_id, .. }) => UnitKey::SidekickMessage {
                    message: message.id,
                    sidekick: *session_id,
                },
                // A Sidekick on a Peer is named, and leads nowhere: its
                // Session is on that Peer, and nothing here reaches it.
                Some(Author::PeerSidekick { .. }) | None => UnitKey::Message(message.id),
                Some(Author::Unknown) => UnitKey::Message(message.id),
            },
            Self::Activity(activity) | Self::GroupMember(activity) => {
                Self::activity_unit_key(activity)
            }
            Self::Group { members, .. } => UnitKey::Group(members[0].id()),
            Self::TurnMember(unit) => unit.key(),
            Self::TurnFold(marker) => match marker.after_steer {
                Some(message) => UnitKey::TurnFoldAfterSteer(marker.turn_id, message),
                None => UnitKey::TurnFold(marker.turn_id),
            },
            Self::Provisional(pending) => match &pending.author {
                Some(Author::Sidekick { session_id, .. }) => UnitKey::SidekickPrompt {
                    prompt: pending.prompt.id,
                    sidekick: *session_id,
                },
                Some(Author::PeerSidekick { .. }) | None => UnitKey::Provisional(pending.prompt.id),
                Some(Author::Unknown) => UnitKey::Provisional(pending.prompt.id),
            },
            Self::UnplacedVisual { activity, .. } => UnitKey::UnplacedVisual(activity.id()),
        }
    }

    fn activity_unit_key(activity: &Activity) -> UnitKey {
        match activity {
            Activity::Subagent { id, session_id, .. } => UnitKey::Subagent {
                row: *id,
                session_id: *session_id,
            },
            Activity::Questionnaire {
                id,
                author: Some(Author::Sidekick { session_id, .. }),
                ..
            } => UnitKey::SidekickAnswer {
                row: *id,
                sidekick: *session_id,
            },
            _ => UnitKey::Activity(activity.id()),
        }
    }

    /// The Message a scroll anchor holds onto when it lands on this unit.
    /// Anchoring tracks conversation, so only a unit holding one answers.
    pub fn message_id(&self) -> Option<MessageId> {
        match self {
            Self::Message(message, ..) => Some(message.id),
            Self::TurnMember(unit) => unit.message_id(),
            Self::Activity(_)
            | Self::Group { .. }
            | Self::GroupMember(_)
            | Self::TurnFold(_)
            | Self::Provisional(..)
            | Self::UnplacedVisual { .. } => None,
        }
    }
}

/// The live action or the outcome shown by a turn fold.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum TurnState {
    Working(LiveProgress),
    Completed,
    Interrupted,
    Failed,
}

impl TurnState {
    pub(crate) fn of(status: TurnStatus, compact: bool) -> Option<Self> {
        Some(match status {
            TurnStatus::Active if compact => Self::Working(LiveProgress::default()),
            TurnStatus::Active | TurnStatus::Unknown => return None,
            TurnStatus::Completed => Self::Completed,
            TurnStatus::Interrupted => Self::Interrupted,
            TurnStatus::Failed => Self::Failed,
        })
    }
}

/// The current action, concurrent work and outcomes a live marker reports.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct LiveProgress {
    action: Option<std::sync::Arc<str>>,
    running: usize,
    settled: SettledTally,
}

/// The marker keeps its identity through expansion and settlement. A steer
/// starts another live segment under the same disclosure control.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct TurnMarker {
    pub turn_id: TurnId,
    after_steer: Option<MessageId>,
    pub state: TurnState,
    pub duration_ms: Option<u64>,
    pub work: WorkTally,
    pub folded: bool,
}

impl TurnMarker {
    fn of(turn: &Turn, folded: bool, compact: bool) -> Option<Self> {
        let state = TurnState::of(turn.status, compact)?;
        Some(Self {
            turn_id: turn.id,
            after_steer: None,
            state,
            duration_ms: turn_duration_ms(turn),
            work: WorkTally::default(),
            folded,
        })
    }

    pub fn is_live(&self) -> bool {
        matches!(self.state, TurnState::Working(_))
    }
}

/// How many Activities of each kind a work Group or a Turn Fold counts, in
/// the order its marker names them. Each count is of Activities, so a File
/// Change over several files is one.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct WorkTally {
    tool_calls: u32,
    commands: u32,
    file_changes: u32,
}

impl WorkTally {
    /// The tally of `activities`, leaving out every one that is no work.
    pub fn of<'a>(activities: impl IntoIterator<Item = &'a Activity>) -> Self {
        let mut tally = Self::default();
        for activity in activities {
            tally.add(activity);
        }
        tally
    }

    /// Counts `activity`, where it is work.
    fn add(&mut self, activity: &Activity) {
        let count = match WorkKind::of(activity) {
            Some(WorkKind::ToolCall) => &mut self.tool_calls,
            Some(WorkKind::Command) => &mut self.commands,
            Some(WorkKind::FileChange) => &mut self.file_changes,
            None => return,
        };
        *count = count.saturating_add(1);
    }

    /// How many of `kind` it counts.
    pub const fn count(self, kind: WorkKind) -> usize {
        (match kind {
            WorkKind::ToolCall => self.tool_calls,
            WorkKind::Command => self.commands,
            WorkKind::FileChange => self.file_changes,
        }) as usize
    }
}

/// How long a Turn ran: the span between the commit that delivered its opening
/// Prompt and the commit that settled it. A Turn missing either timestamp has
/// no span to report rather than a zero-length one, and neither does one whose
/// settle somehow stamped before its start — a marker saying nothing about how
/// long a Turn took is honest, where one saying `0ms` is not.
fn turn_duration_ms(turn: &Turn) -> Option<u64> {
    let started_at = turn.started_at?;
    let settled_at = turn.settled_at?;
    settled_at.0.checked_sub(started_at.0)
}

/// Which of the roles a Turn Fold keeps outside it a Transcript entry plays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TurnEntryRole {
    /// A Message the user authored: the Turn's opening Prompt or a steer.
    /// Every one of them stays outside the fold, because a fold that hid what
    /// the reader asked for would hide the question its marker answers.
    UserMessage,
    /// A Delegation: what the delegating Agent asked of a Subagent, which
    /// opens the Turn its spawn or resume began. It stays outside the fold on
    /// the same terms as a user Message, because it is the question that
    /// Turn's marker answers.
    Delegation,
    /// A Message the agent authored that can answer its Turn. Only the Turn's
    /// last one survives its fold: that is the answer the Turn arrived at, and
    /// the ones before it are work. A Superseded Message is work wherever it
    /// stands, and one with nothing in it is no entry of a fold's at all.
    AgentMessage,
    /// An Error Activity. The last one a failed Turn recorded is its
    /// outcome and stays outside the fold; the ones it worked past are work.
    Error,
    /// A Compaction that began its own Turn, as one asked for or scheduled
    /// does. It stays outside the fold, because it is all its Turn holds. An
    /// automatic one falls in the middle of a Turn's work, and is work.
    Compaction,
    /// A Route's decision, or a Reroute. Every one stays outside the fold,
    /// because it says which Model answered and why it changed, which the
    /// work beneath it does not.
    Route,
    /// Everything else, which is the work a Turn Fold hides.
    Work,
}

/// What a Turn Fold needs to know about one Transcript entry.
#[derive(Clone, Copy, Debug)]
struct TurnEntry {
    turn_id: TurnId,
    role: TurnEntryRole,
}

/// A Session's Messages and Activities by id, so the walks over its Transcript
/// resolve what each entry names in one lookup — and, in the same lookup,
/// whether the Transcript shows anything for it at all. Gathered once and
/// shared, because the projection walks the Transcript twice: once to decide
/// the Turn Folds, once to plan the units, and the two must agree on which
/// entries are there to be read.
struct TranscriptContent<'a> {
    snapshot: &'a SessionSnapshot,
    /// Where each Message and Activity stands in the snapshot's lists, which
    /// is how a kept plan names what each unit holds.
    messages: HashMap<MessageId, usize>,
    activities: HashMap<ActivityId, usize>,
    /// Which kinds of Activity this reader is shown, which the lookup answers
    /// alongside every other reason an entry draws nothing.
    visibility: TranscriptVisibility,
}

impl<'a> TranscriptContent<'a> {
    fn of(snapshot: &'a SessionSnapshot, visibility: TranscriptVisibility) -> Self {
        Self {
            snapshot,
            visibility,
            messages: snapshot
                .messages
                .iter()
                .enumerate()
                .map(|(index, message)| (message.id, index))
                .collect(),
            activities: snapshot
                .activities
                .iter()
                .enumerate()
                .map(|(index, activity)| (activity.id(), index))
                .collect(),
        }
    }

    /// What a Transcript entry names, or `None` when the Transcript shows
    /// nothing for it — because the snapshot does not carry what it names, or
    /// because what it names projects no rows at all. Both walks over the
    /// Transcript ask the same question of an entry, which is whether it is
    /// one of the entries a reader sees, so both are answered here.
    fn entry(&self, item: &TranscriptItem) -> Option<TranscriptEntry<'a>> {
        match item {
            TranscriptItem::Message { message_id } => {
                let index = *self.messages.get(message_id)?;
                Some(TranscriptEntry::Message(
                    index,
                    &self.snapshot.messages[index],
                ))
            }
            TranscriptItem::Activity { activity_id } => {
                let index = *self.activities.get(activity_id)?;
                let activity = &self.snapshot.activities[index];
                (!transcript_shows_nothing(activity, self.visibility))
                    .then_some(TranscriptEntry::Activity(index, activity))
            }
            TranscriptItem::Unknown => None,
        }
    }
}

/// Whether the Transcript shows nothing at all for an Activity. A reader who
/// has not asked for Reasoning — which is every reader until one does, since
/// Shaman hides it by default — is shown none of it, however fully the Provider
/// described it: the Setting decides the whole kind at once, where the rules
/// below decide one block at a time. Either way the Activity stays stored and
/// is simply absent from the projection, so asking for Reasoning brings back
/// every block that arrived while it was hidden — and a settled Turn whose only
/// work was Reasoning has no Turn Fold marker while it is, because a fold with
/// nothing left to disclose stands for nothing. A Turn that did anything else
/// keeps its marker, and the duration that marker reports.
///
/// A reader who hid Tool Calls — which Shaman shows by default — is shown none of
/// them on exactly those terms: every one stays stored and keeps arriving, none
/// joins or ends the run around it or leaves a gap, and a settled Turn whose
/// only work was hidden Tool Calls has no marker while they are.
///
/// A Reasoning block that settles without the Provider ever describing it — no
/// heading and no content — has nothing a row could carry, so the Transcript
/// draws none: not a folded row, not an expanded one, and not the duration it
/// spent arriving at nothing. The Activity stays stored exactly as it arrived;
/// it is simply absent from the projection rather than empty within it, which
/// is what makes it neither join nor end the run around it and leave no gap in
/// the Transcript's spacing.
///
/// The rule reads Settle rather than success, so a block the Provider failed
/// or a Turn interrupted before either arrived is as invisible as one that
/// completed empty: how the thinking ended is the Turn's story to tell, and
/// its marker tells it. A block still running is never this, even before its
/// first delta — that an agent is thinking is itself progress worth a row —
/// and neither is one whose content the cap cut away, because content the
/// reader cannot see still happened and its truncation marker says so.
///
/// A File Change with no paths is absent on the same terms: there is no file
/// row to draw while it streams and no work for a settled Turn Fold to stand
/// for if it never receives one.
///
/// Model Calls remain recorded but are not shown in the Transcript.
fn transcript_shows_nothing(activity: &Activity, visibility: TranscriptVisibility) -> bool {
    match activity {
        Activity::FileChange { changes, .. } => changes.is_empty(),
        Activity::ModelCalls { .. } => true,
        Activity::ToolCall { .. } => visibility.tool_calls == ToolCallVisibility::Hidden,
        Activity::Reasoning { .. } if visibility.reasoning == ReasoningVisibility::Hidden => true,
        Activity::Reasoning {
            status,
            title,
            content,
            content_truncated,
            ..
        } => {
            *status != shaman_protocol::ActivityStatus::Active
                && reasoning_heading(title.as_deref()).is_none()
                && content.trim().is_empty()
                && !content_truncated
        }
        _ => false,
    }
}

/// The heading a Reasoning block leads with, which is a title that says
/// something: a Provider that sent only blank space named the block no better
/// than one that sent no title at all. Both readings of a title pass through
/// here — the header that would otherwise print an empty heading, and the rule
/// deciding whether the block is shown at all — so the two cannot disagree
/// about which blocks the Provider described.
pub fn reasoning_heading(title: Option<&str>) -> Option<&str> {
    title.filter(|title| !title.trim().is_empty())
}

/// One Transcript entry resolved to the content it names, with where that
/// stands in the snapshot's list of its kind.
#[derive(Clone, Copy, Debug)]
enum TranscriptEntry<'a> {
    Message(usize, &'a Message),
    Activity(usize, &'a Activity),
}

impl TranscriptEntry<'_> {
    /// What a Turn Fold reads off the entry: whose Turn it belongs to, and
    /// which of the roles a fold keeps outside it the entry plays. A Move
    /// belongs to no Turn, so no fold covers it.
    fn in_turn(self) -> Option<TurnEntry> {
        Some(match self {
            Self::Message(_, message) => TurnEntry {
                turn_id: message.turn_id,
                role: match message.role {
                    MessageRole::User => TurnEntryRole::UserMessage,
                    MessageRole::Delegation(_) => TurnEntryRole::Delegation,
                    MessageRole::Agent if message.may_answer_its_turn() => {
                        TurnEntryRole::AgentMessage
                    }
                    MessageRole::Agent if message.content.is_empty() => return None,
                    MessageRole::Agent => TurnEntryRole::Work,
                    MessageRole::Unknown => TurnEntryRole::Work,
                },
            },
            Self::Activity(_, activity) => TurnEntry {
                turn_id: activity.turn_id()?,
                role: match activity {
                    Activity::Error { .. } => TurnEntryRole::Error,
                    Activity::Compaction {
                        trigger: CompactionTrigger::Automatic,
                        ..
                    } => TurnEntryRole::Work,
                    Activity::Compaction { .. } => TurnEntryRole::Compaction,
                    Activity::Route { .. } | Activity::Reroute { .. } => TurnEntryRole::Route,
                    _ => TurnEntryRole::Work,
                },
            },
        })
    }
}

/// What each Turn's fold covers, decided in one pass over the
/// Transcript so the unit walk only has to ask by position. A Turn Fold keys on
/// the Turn rather than on entry adjacency, so it is answered here
/// rather than inside the walk that gathers adjacent entries into Groups.
#[derive(Debug, Default)]
struct TurnFolding {
    /// Whether the entry at each Transcript position is hidden by its Turn's
    /// fold, which only a closed fold does.
    hidden: Vec<bool>,
    /// Whether the entry at each Transcript position is covered by a fold the
    /// reader expanded: work the marker stands for, shown because they asked.
    /// A disclosed entry renders in the member gutter, so the disclosure
    /// reads as subordinate to the marker it folds back into.
    disclosed: Vec<bool>,
    /// The Turn whose marker stands at a Transcript position, which is the
    /// position of the first entry that Turn's fold covers, or of its final
    /// agent Message when every covered entry trails that — so the marker
    /// stands where the hidden work happened without ever falling past the
    /// answer. A marker stands in the same place open or closed, so expanding
    /// a Turn never moves the row the reader clicked. A Turn whose fold covers
    /// nothing has no entry here, which is how a marker that would disclose
    /// nothing is suppressed.
    markers: HashMap<usize, TurnMarker>,
    /// Where each run of a fold's work after the first begins, by the
    /// Transcript position of its first entry: what the fold keeps outside it
    /// (a steer, a Route, the answer) breaks the work it covers into runs, and
    /// each run after the first stands where it happened, after what broke
    /// it, open or shut.
    run_starts: HashMap<usize, FoldRunStart>,
}

/// Where one run of a fold's work after its first begins: the Turn whose fold
/// it is, the entry that begins it, and whether the fold stands shut.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct FoldRunStart {
    pub(crate) turn_id: TurnId,
    /// The key of the entry the run begins with, which names the run.
    pub(crate) first: UnitKey,
    pub(crate) folded: bool,
}

/// A run of a fold's work after its first, as the plan places it: where it
/// begins, and the place among the plan's units its row stands at, which is
/// that of its first unit while the fold stands open, and of whatever follows
/// it while the fold stands shut and its units are hidden.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FoldRun {
    pub(crate) start: FoldRunStart,
    pub(crate) at: usize,
}

impl TurnFolding {
    /// Plan both open and closed folds, using the same disclosure identity
    /// when a compact live turn settles.
    fn plan(
        snapshot: &SessionSnapshot,
        content: &TranscriptContent<'_>,
        axis: &TranscriptTurnFolds,
    ) -> Self {
        let foldable: HashMap<TurnId, TurnMarker> = snapshot
            .turns
            .iter()
            .filter_map(|turn| {
                TurnMarker::of(
                    turn,
                    axis.is_folded(turn.id),
                    content.visibility.compact_progress,
                )
                .map(|marker| (turn.id, marker))
            })
            .collect();
        if foldable.is_empty() {
            return Self::default();
        }
        let mut entries: Vec<Option<TurnEntry>> = Vec::with_capacity(snapshot.transcript.len());
        let mut positions: HashMap<TurnId, Vec<usize>> = HashMap::new();
        for (position, item) in snapshot.transcript.iter().enumerate() {
            // An entry the Transcript shows nothing for is not one of the
            // entries a fold decides about: a fold covering only those would
            // disclose nothing, so no marker stands for it.
            let entry = content.entry(item).and_then(TranscriptEntry::in_turn);
            if let Some(entry) = entry
                && foldable.contains_key(&entry.turn_id)
            {
                positions.entry(entry.turn_id).or_default().push(position);
            }
            entries.push(entry);
        }
        let mut hidden = vec![false; snapshot.transcript.len()];
        let mut disclosed = vec![false; snapshot.transcript.len()];
        let mut markers = HashMap::new();
        let mut run_starts = HashMap::new();
        let mut covered_by = HashMap::new();
        for (turn_id, positions) in positions {
            let template = &foldable[&turn_id];
            let role_at = |position: usize| entries[position].map(|entry| entry.role);
            let final_agent_message = positions
                .iter()
                .copied()
                .rev()
                .find(|position| role_at(*position) == Some(TurnEntryRole::AgentMessage));
            // A failed Turn's outcome is the last Error it recorded: the ones
            // it worked past are work, but the one it ended on stays outside
            // the fold even when a closing Message trails it, because a
            // failure is the one thing a reader must never have to hunt for.
            let terminal_error = (template.state == TurnState::Failed)
                .then(|| {
                    positions
                        .iter()
                        .copied()
                        .rev()
                        .find(|position| role_at(*position) == Some(TurnEntryRole::Error))
                })
                .flatten();
            // Keep the current action below the instruction that caused it.
            // On settlement all segments return to the one historical fold.
            let segments = positions.chunk_by(|_, &next| {
                !template.is_live()
                    || !matches!(
                        role_at(next),
                        Some(TurnEntryRole::UserMessage | TurnEntryRole::Delegation)
                    )
            });
            let mut has_marker = false;
            for segment in segments {
                let mut turn_marker = template.clone();
                if has_marker
                    && let Some(TranscriptEntry::Message(_, message)) =
                        content.entry(&snapshot.transcript[segment[0]])
                {
                    turn_marker.after_steer = Some(message.id);
                }
                let mut marker = None;
                let mut work = Vec::new();
                for &position in segment {
                    if matches!(
                        role_at(position),
                        Some(
                            TurnEntryRole::UserMessage
                                | TurnEntryRole::Delegation
                                | TurnEntryRole::Compaction
                                | TurnEntryRole::Route
                        )
                    ) || Some(position) == final_agent_message
                        || Some(position) == terminal_error
                    {
                        continue;
                    }
                    if let Some(TranscriptEntry::Activity(_, activity)) =
                        content.entry(&snapshot.transcript[position])
                    {
                        if template.is_live() {
                            if !folds_while_working(activity) {
                                continue;
                            }
                            work.push(activity);
                        }
                        turn_marker.work.add(activity);
                    }
                    // What the fold covers is the same whichever way the reader
                    // left it; only a closed one hides what it covers, and only
                    // an open one discloses it.
                    hidden[position] = turn_marker.folded;
                    disclosed[position] = !turn_marker.folded;
                    covered_by.insert(position, turn_id);
                    marker.get_or_insert(position);
                }
                if let Some(position) = marker {
                    if let TurnState::Working(progress) = &mut turn_marker.state {
                        *progress =
                            LiveProgress::of(&work, &snapshot.session.execution_directory.path);
                    }
                    // Even if the first call followed the commentary, put the
                    // marker above it, without crossing a steer.
                    let position = final_agent_message
                        .filter(|answer| *answer >= segment[0])
                        .map_or(position, |answer| position.min(answer));
                    markers.insert(position, turn_marker);
                    has_marker = true;
                }
            }
        }
        // Each Turn's covered work falls into runs, read in the order
        // the Transcript is read: from its marker on, any entry planned as a
        // unit of its own between two of its covered entries ends the run
        // before it, whether the fold keeps it outside (a steer, a Route, the
        // answer), it belongs to no fold (an empty Agent Message, a Move, an
        // Activity of no Turn) or to another Turn's. The first run is the
        // marker's own, and each later one begins a row of its own where it
        // happened, there open or shut.
        //
        // A Turn is read only from its marker to its last covered entry, so
        // a plan of a long Transcript walks each entry against the few Turns
        // whose work stands around it, not against every Turn before it.
        let reading = snapshot.transcript_in_reading_order();
        let mut last_covered = HashMap::new();
        for (read, (at, _)) in reading.iter().enumerate() {
            if let Some(&turn_id) = covered_by.get(at) {
                last_covered.insert(turn_id, read);
            }
        }
        let mut runs: HashMap<TurnId, (bool, bool)> = HashMap::new();
        for (read, (at, item)) in reading.into_iter().enumerate() {
            if let Some(marker) = markers.get(&at) {
                // Not broken yet, and no run begun.
                runs.insert(marker.turn_id, (false, false));
            }
            let Some(entry) = content.entry(item) else {
                continue;
            };
            let covering = covered_by.get(&at).copied();
            for (turn_id, (broken, in_run)) in &mut runs {
                if covering != Some(*turn_id) {
                    *broken = true;
                    *in_run = false;
                    continue;
                }
                if !*in_run && *broken {
                    let first = match entry {
                        TranscriptEntry::Message(_, message) => {
                            TranscriptUnit::Message(message, snapshot.session.parent).key()
                        }
                        TranscriptEntry::Activity(_, activity) => {
                            TranscriptUnit::Activity(activity).key()
                        }
                    };
                    run_starts.insert(
                        at,
                        FoldRunStart {
                            turn_id: *turn_id,
                            first,
                            folded: foldable[turn_id].folded,
                        },
                    );
                }
                *in_run = true;
            }
            // Past its last covered entry a Turn has no run left to begin.
            if let Some(turn_id) = covering
                && last_covered.get(&turn_id) == Some(&read)
            {
                runs.remove(&turn_id);
            }
        }
        Self {
            hidden,
            disclosed,
            markers,
            run_starts,
        }
    }

    fn run_start_at(&self, position: usize) -> Option<FoldRunStart> {
        self.run_starts.get(&position).copied()
    }

    fn hides(&self, position: usize) -> bool {
        self.hidden.get(position).copied().unwrap_or(false)
    }

    fn discloses(&self, position: usize) -> bool {
        self.disclosed.get(position).copied().unwrap_or(false)
    }

    fn marker_at(&self, position: usize) -> Option<TurnMarker> {
        self.markers.get(&position).cloned()
    }
}

/// Whether a working Turn's fold takes `activity`. Errors, status updates and
/// Interventions still owed an answer stay in view, and so does an
/// Intervention that ended any way but answered, which the reader may have
/// to act on.
fn folds_while_working(activity: &Activity) -> bool {
    match activity {
        Activity::Command { .. }
        | Activity::ToolCall { .. }
        | Activity::FileChange { .. }
        | Activity::Reasoning { .. }
        | Activity::Subagent { .. }
        | Activity::WatchOutcome { .. }
        | Activity::Compaction { .. } => true,
        Activity::Approval {
            follow_up_error, ..
        } => follow_up_error.is_none() && activity.status() == Some(ActivityStatus::Completed),
        Activity::Questionnaire { .. } => activity.status() == Some(ActivityStatus::Completed),
        _ => false,
    }
}

/// A sort of Group a Transcript gathers runs of Activities into. Everything a
/// Group's presentation depends on hangs off its sort — which Activities join
/// a run, what the marker reads, and what expanding it opens onto — so adding
/// one is a matter of answering those three questions rather than of finding
/// every place that quietly assumed another.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum GroupableKind {
    /// A work Group: commands, Tool Calls and File Changes, whatever their
    /// mix, every one of which belongs to its run's Group from the moment it
    /// starts, however it settles.
    Work,
}

impl GroupableKind {
    /// The kind of run an Activity extends, or `None` when it groups with
    /// nothing and so ends whatever run it follows. Membership reads the kind
    /// alone, never the status: an Activity joins its run as it starts and
    /// stays there however it settles — failed and interrupted included — so
    /// a Group stands in one place for its whole run and the Transcript's
    /// shape holds still while a Turn works. Commands, Tool Calls and File
    /// Changes extend one another's run, so a stretch of work is one Group
    /// however many kinds of Tool it took; Reasoning never joins a Group and
    /// ends any work run it follows when shown. An entry the reader sees
    /// nothing for never reaches here at all, because the walk resolves it to
    /// no entry.
    const fn joined_by(activity: &Activity) -> Option<Self> {
        if WorkKind::of(activity).is_some() {
            Some(Self::Work)
        } else {
            None
        }
    }

    /// The units an expanded Group plans after its header. A work Group opens
    /// onto its members in the order they happened, each as its own unit, so
    /// a member's Fold, its cached lines, and its click target need no
    /// Group-specific machinery.
    fn expansion_units(self, members: &[usize]) -> Vec<PlannedUnit> {
        match self {
            Self::Work => members
                .iter()
                .copied()
                .map(PlannedUnit::GroupMember)
                .collect(),
        }
    }
}

/// The run of adjacent Activities a walk is gathering: the sort of Group they
/// form and the members so far. A run only ever holds one sort, because an
/// Activity of another ends it before starting its own.
struct GroupRun {
    kind: GroupableKind,
    /// Whether an expanded Turn Fold disclosed the run's members, which the
    /// whole run shares: a run never spans a fold boundary, so its Group and
    /// every unit it opens onto sit in one gutter.
    disclosed: bool,
    /// The first member, which names the Group the reader opens and closes.
    leader: ActivityId,
    members: Vec<usize>,
}

/// One unit of a plan as it is kept: each entry it holds by where that stands
/// in the snapshot's list of its kind, since what it holds belongs to the
/// snapshot rather than to the plan. [`PlannedUnit::resolve`] reads it back
/// as the [`TranscriptUnit`] it stands for.
#[derive(Clone, Debug)]
enum PlannedUnit {
    Message(usize),
    Activity(usize),
    Group {
        kind: GroupableKind,
        members: Vec<usize>,
        expanded: bool,
    },
    GroupMember(usize),
    TurnMember(Box<PlannedUnit>),
    TurnFold(TurnMarker),
    UnplacedVisual {
        turn_id: TurnId,
        activity_index: usize,
        visual: PublishVisualResult,
    },
}

impl PlannedUnit {
    /// The unit this stands for in `snapshot`, the one it was planned over.
    /// A unit naming what the snapshot does not hold resolves to nothing,
    /// which only a plan kept past its snapshot could ask for.
    fn resolve<'a>(&self, snapshot: &'a SessionSnapshot) -> Option<TranscriptUnit<'a>> {
        let activity = |index: &usize| snapshot.activities.get(*index);
        Some(match self {
            Self::Message(index) => {
                TranscriptUnit::Message(snapshot.messages.get(*index)?, snapshot.session.parent)
            }
            Self::Activity(index) => TranscriptUnit::Activity(activity(index)?),
            Self::Group {
                kind,
                members,
                expanded,
            } => TranscriptUnit::Group {
                kind: *kind,
                members: members.iter().map(activity).collect::<Option<Vec<_>>>()?,
                expanded: *expanded,
            },
            Self::GroupMember(index) => TranscriptUnit::GroupMember(activity(index)?),
            Self::TurnMember(unit) => TranscriptUnit::TurnMember(Box::new(unit.resolve(snapshot)?)),
            Self::TurnFold(marker) => TranscriptUnit::TurnFold(marker.clone()),
            Self::UnplacedVisual {
                turn_id,
                activity_index,
                visual,
            } => TranscriptUnit::UnplacedVisual {
                turn_id: *turn_id,
                activity: activity(activity_index)?,
                visual: visual.clone(),
            },
        })
    }

    /// The Active command or Tool Call this unit draws as a row of its own,
    /// which is one a reader can see stream.
    fn streams_where_seen(&self, snapshot: &SessionSnapshot) -> Option<ActivityId> {
        match self {
            Self::Activity(index) | Self::GroupMember(index) => {
                let activity = snapshot.activities.get(*index)?;
                streams_live_output(activity).then(|| activity.id())
            }
            Self::TurnMember(unit) => unit.streams_where_seen(snapshot),
            _ => None,
        }
    }
}

/// Walks a Session's transcript into the units a view draws. Which entries
/// share a unit is decided here and nowhere else, so gathering a run of them
/// into one stays a change to this walk rather than to drawing or layout.
/// The Prompts not yet delivered follow every unit it plans, so they are not
/// its to walk: [`TranscriptPlanner::units`] sets them after the plan.
fn plan_units(
    snapshot: &SessionSnapshot,
    disclosure: TranscriptDisclosure<'_>,
) -> (Vec<PlannedUnit>, Vec<FoldRun>) {
    let groups = disclosure.groups;
    let content = TranscriptContent::of(snapshot, disclosure.visibility);
    let folding = TurnFolding::plan(snapshot, &content, disclosure.turns);
    let unplaced =
        unplaced_turn_visuals_for_folds(snapshot, |turn_id| disclosure.turns.is_folded(turn_id));
    let mut unplaced_after: HashMap<usize, Vec<UnplacedTurnVisual>> = HashMap::new();
    for entry in unplaced {
        unplaced_after
            .entry(entry.after_transcript_position)
            .or_default()
            .push(entry);
    }
    let mut units = Vec::with_capacity(snapshot.transcript.len());
    let mut fold_runs = Vec::new();
    let mut run: Option<GroupRun> = None;
    // A transcript entry the Transcript shows nothing for projects nothing
    // rather than a gap, so it does not end a run either: the entries around
    // it are still adjacent as presented. An entry a Turn Fold hides projects
    // nothing for the same reason and is read the same way.
    for (position, item) in snapshot.transcript_in_reading_order() {
        if let Some(marker) = folding.marker_at(position) {
            close_run(&mut units, &mut run, groups);
            units.push(PlannedUnit::TurnFold(marker));
        }
        // A later run of a fold's work stands where it begins whether the
        // fold hides it or not, so its row is there open or shut.
        if let Some(start) = folding.run_start_at(position) {
            close_run(&mut units, &mut run, groups);
            fold_runs.push(FoldRun {
                start,
                at: units.len(),
            });
        }
        if !folding.hides(position)
            && let Some(entry) = content.entry(item)
        {
            let disclosed = folding.discloses(position);
            // A run never crosses a fold boundary: an Activity inside the
            // disclosure and one outside it sit in different gutters, so they
            // never share a Group row.
            if run.as_ref().is_some_and(|open| open.disclosed != disclosed) {
                close_run(&mut units, &mut run, groups);
            }
            match entry {
                TranscriptEntry::Message(index, _) => {
                    close_run(&mut units, &mut run, groups);
                    units.push(in_turn_gutter(PlannedUnit::Message(index), disclosed));
                }
                TranscriptEntry::Activity(index, activity) => {
                    match GroupableKind::joined_by(activity)
                        .filter(|_| disclosure.grouping == Grouping::Formed)
                    {
                        Some(kind) => {
                            if run.as_ref().is_some_and(|open| open.kind != kind) {
                                close_run(&mut units, &mut run, groups);
                            }
                            run.get_or_insert(GroupRun {
                                kind,
                                disclosed,
                                leader: activity.id(),
                                members: Vec::new(),
                            })
                            .members
                            .push(index);
                        }
                        None => {
                            close_run(&mut units, &mut run, groups);
                            units.push(in_turn_gutter(PlannedUnit::Activity(index), disclosed));
                        }
                    }
                }
            }
        }
        // Unplaced visuals from settled Turns always stand outside the Turn
        // Fold and remain visible even when Tool Calls are hidden.
        if let Some(visuals_here) = unplaced_after.remove(&position) {
            close_run(&mut units, &mut run, groups);
            for visual in visuals_here {
                units.push(PlannedUnit::UnplacedVisual {
                    turn_id: visual.turn_id,
                    activity_index: visual.activity_index,
                    visual: visual.visual,
                });
            }
        }
    }
    close_run(&mut units, &mut run, groups);
    (units, fold_runs)
}

/// Ends the run in progress, which becomes one Group however few members it
/// holds: collapsed it is its header alone — every member, running or not,
/// hidden behind it — and expanded it is its header followed by whatever its
/// kind opens onto. A run is begun with its first member, so no Group is ever
/// empty.
fn close_run(units: &mut Vec<PlannedUnit>, run: &mut Option<GroupRun>, groups: &TranscriptGroups) {
    let Some(GroupRun {
        kind,
        disclosed,
        leader,
        members,
    }) = run.take()
    else {
        return;
    };
    let mut closed = Vec::new();
    if groups.is_collapsed(leader) {
        closed.push(PlannedUnit::Group {
            kind,
            members,
            expanded: false,
        });
    } else {
        let expansion = kind.expansion_units(&members);
        closed.push(PlannedUnit::Group {
            kind,
            members,
            expanded: true,
        });
        closed.extend(expansion);
    }
    units.extend(
        closed
            .into_iter()
            .map(|unit| in_turn_gutter(unit, disclosed)),
    );
}

/// Seats a unit in the member gutter when an expanded Turn Fold disclosed it,
/// and leaves it standalone otherwise, so every planning path speaks one rule.
fn in_turn_gutter(unit: PlannedUnit, disclosed: bool) -> PlannedUnit {
    if disclosed {
        PlannedUnit::TurnMember(Box::new(unit))
    } else {
        unit
    }
}

/// The plan of the Transcript a Client has open, kept with everything it was
/// planned from and planned again only once one of those moves: the snapshot
/// it was planned over, or the reader's disclosure — a Group or Turn they
/// open is what changes which entries share a unit and which are seen.
///
/// Planning walks the whole Transcript, and it is asked for far more often
/// than the Transcript moves: whenever a Client draws what it has not drawn
/// before, and on every tick of a presentation clock while an Active command
/// waits to grow into its live tail. Both readings come from one plan. What a
/// Client counts in wrapped rows, and the cache of its drawing, are its own
/// and are kept beside this rather than in it.
///
/// No reading lends out what the planner keeps, so a Client may hold one
/// reading while it asks for another.
#[derive(Clone, Debug, Default)]
pub struct TranscriptPlanner {
    planned: RefCell<Option<TranscriptPlan>>,
    /// The rows a Client draws the plan as, kept beside it; see
    /// [`TranscriptRows`].
    rows: RefCell<rows::KeptRows>,
    /// How many times the Transcript was planned, so a test can tell a plan
    /// kept from one made again.
    #[cfg(any(test, feature = "test-support"))]
    plans: Cell<usize>,
}

/// Everything [`plan_units`] reads, so a kept plan is never one made from a
/// Transcript that has since moved. The snapshot is named the way a Client's
/// cache of its drawing names it (ADR 0007): a revision only orders the
/// updates of one snapshot, so the generation a Client moves whenever a
/// snapshot is replaced — a fresh one after a reconnect, or the same Session
/// id on another Origin — stands beside it. Disclosure is named by each
/// axis's stamp rather than a digest of its overrides, since a waiting
/// promotion asks on every tick and a stamp costs nothing to read. The Fold
/// axis is not named: Folds say how much of a unit shows, never which units
/// there are.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PlanKey {
    generation: u64,
    session_id: SessionId,
    revision: SessionRevision,
    visibility: TranscriptVisibility,
    grouping: Grouping,
    groups_stamp: u64,
    turns_stamp: u64,
}

impl PlanKey {
    fn of(
        generation: u64,
        snapshot: &SessionSnapshot,
        disclosure: TranscriptDisclosure<'_>,
    ) -> Self {
        Self {
            generation,
            session_id: snapshot.session.id,
            revision: snapshot.revision,
            visibility: disclosure.visibility,
            grouping: disclosure.grouping,
            groups_stamp: disclosure.groups.stamp(),
            turns_stamp: disclosure.turns.stamp(),
        }
    }
}

/// One plan as it is kept, with the reading that would otherwise walk it
/// again on every tick.
#[derive(Clone, Debug)]
struct TranscriptPlan {
    key: PlanKey,
    units: Vec<PlannedUnit>,
    /// Where each later run of a fold's work stands among `units`, in order.
    fold_runs: Vec<FoldRun>,
    live_outputs: HashSet<ActivityId>,
}

impl TranscriptPlanner {
    /// The units `snapshot` lays out under `disclosure`, in reading order,
    /// with `provisional` — the Prompts not yet delivered — after them.
    /// `generation` is the one a Client moves whenever it replaces the
    /// snapshot.
    pub fn units<'a>(
        &self,
        generation: u64,
        snapshot: &'a SessionSnapshot,
        provisional: &[&'a PendingPrompt],
        disclosure: TranscriptDisclosure<'_>,
    ) -> Vec<TranscriptUnit<'a>> {
        self.with_plan(generation, snapshot, disclosure, |plan| {
            let mut units = Vec::with_capacity(plan.units.len() + provisional.len());
            units.extend(plan.units.iter().filter_map(|unit| unit.resolve(snapshot)));
            units.extend(
                provisional
                    .iter()
                    .map(|pending| TranscriptUnit::Provisional(pending)),
            );
            units
        })
    }

    /// The Active commands and Tool Calls a reader can see stream in
    /// `snapshot` laid out under `disclosure`: every one drawn as a unit of
    /// its own, standalone or as a member of an expanded Group, rather than
    /// hidden behind a collapsed Group's header or a folded Turn. Only these
    /// may grow into their live tail on their own, because growing a row
    /// nobody can see changes nothing but what the reader finds when they open
    /// it.
    pub fn live_outputs(
        &self,
        generation: u64,
        snapshot: &SessionSnapshot,
        disclosure: TranscriptDisclosure<'_>,
    ) -> HashSet<ActivityId> {
        self.with_plan(generation, snapshot, disclosure, |plan| {
            plan.live_outputs.clone()
        })
    }

    /// How many times this planner has walked a Transcript, which only a test
    /// asks: a plan kept is a reading that did not walk.
    #[cfg(any(test, feature = "test-support"))]
    pub fn plans(&self) -> usize {
        self.plans.get()
    }

    /// Reads the plan for `snapshot` under `disclosure`, planning it first
    /// where the plan kept was made from anything else. The plan is lent to
    /// `read` alone, so nothing borrowed from it outlives the call.
    fn with_plan<T>(
        &self,
        generation: u64,
        snapshot: &SessionSnapshot,
        disclosure: TranscriptDisclosure<'_>,
        read: impl FnOnce(&TranscriptPlan) -> T,
    ) -> T {
        let key = PlanKey::of(generation, snapshot, disclosure);
        let mut planned = self.planned.borrow_mut();
        if planned.as_ref().is_none_or(|plan| plan.key != key) {
            #[cfg(any(test, feature = "test-support"))]
            self.plans.set(self.plans.get() + 1);
            let (units, fold_runs) = plan_units(snapshot, disclosure);
            let live_outputs = units
                .iter()
                .filter_map(|unit| unit.streams_where_seen(snapshot))
                .collect();
            *planned = Some(TranscriptPlan {
                key,
                fold_runs,
                units,
                live_outputs,
            });
        }
        read(planned.as_ref().expect("the transcript was just planned"))
    }
}

/// A unit's identity across rebuilds, taken from the entries it holds so the
/// cache recognizes the same unit in the next frame, and what a click resolves
/// to, so the interaction layer learns what it landed on without re-deriving
/// the projection. A unit that grows must keep the key it had, or the cache
/// reads it as a new unit and re-renders what only gained a line.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UnitKey {
    Message(MessageId),
    Activity(ActivityId),
    /// A Subagent's row, carrying the child Session it stands for: a press on
    /// it opens that Session rather than toggling a Fold, so the key carries
    /// what the invocation needs. The row itself identifies the unit, since
    /// every row of a resumed Subagent leads into the one Session.
    Subagent {
        row: ActivityId,
        session_id: SessionId,
    },
    /// A Message a Sidekick sent on the user's behalf, carrying the
    /// Sidekick's Session: a press on its heading opens that Session, so the
    /// key carries what the invocation needs, as a Subagent's row's does.
    SidekickMessage {
        message: MessageId,
        sidekick: SessionId,
    },
    /// A Prompt a Sidekick sent that is not yet delivered, carrying the
    /// Sidekick's Session as a delivered one's Message does.
    SidekickPrompt {
        prompt: PromptId,
        sidekick: SessionId,
    },
    /// A Questionnaire a Sidekick answered on the user's behalf, carrying the
    /// Sidekick's Session as a Message it sent does: its own row folds it as
    /// any Questionnaire's does, and the row beneath, naming the Sidekick,
    /// opens the Sidekick's Session.
    SidekickAnswer {
        row: ActivityId,
        sidekick: SessionId,
    },
    /// A Group, identified by its first member: the anchor a run keeps as it
    /// absorbs the next Activity to join it, where a key over the member set
    /// would read the grown Group as a new unit and re-render it every time.
    Group(ActivityId),
    /// A Turn Fold, identified by the Turn it stands for: the marker keeps its
    /// key as the Turn's hidden work grows behind it.
    TurnFold(TurnId),
    TurnFoldAfterSteer(TurnId, MessageId),
    Provisional(PromptId),
    /// A visual published during a settled Turn that was not placed in that
    /// Turn's visible final Agent Message, identified by the publication
    /// Activity that created it so its key stays distinct from the compact
    /// Activity row itself.
    UnplacedVisual(ActivityId),
}

/// The step an Activity's Fold rests at before the reader touches it. A
/// failed command or Tool Call opens to its Peek — the tail is where the error
/// lives — so the one output worth reading is on screen, while everything else
/// folds away. Whether a command exited says nothing of how it settled: one
/// that failed before it ran opens all the same. Work an interrupt cut off
/// settles Interrupted and folds like a success; the reader who was watching
/// it still gets a Peek, but through the interrupt-time override rather than
/// this default.
fn default_fold_step(activity: &Activity) -> FoldStep {
    match activity {
        Activity::Command {
            status: shaman_protocol::ActivityStatus::Failed,
            ..
        }
        | Activity::ToolCall {
            status: shaman_protocol::ActivityStatus::Failed,
            ..
        } => FoldStep::Peek,
        _ => FoldStep::Folded,
    }
}

/// Whether an Activity is still producing the output its Fold tails: an
/// Active command or Tool Call, which enters on its one-line shape and grows
/// into its live tail only by an override.
pub fn streams_live_output(activity: &Activity) -> bool {
    matches!(
        activity,
        Activity::Command {
            status: shaman_protocol::ActivityStatus::Active,
            ..
        } | Activity::ToolCall {
            status: shaman_protocol::ActivityStatus::Active,
            ..
        }
    )
}

/// The step an Activity presents at under the client's Fold state.
pub fn resolved_fold_step(folds: &TranscriptFolds, activity: &Activity) -> FoldStep {
    if streams_live_output(activity) {
        folds.resolve_active_output(activity.id())
    } else {
        folds.resolve(activity.id(), default_fold_step(activity))
    }
}

/// A kind of Activity a work Group counts, in the order its header names
/// them. The order is fixed rather than the order the kinds first appeared
/// in, so a header reads the same way in every Group and never reshuffles
/// while a Turn works.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WorkKind {
    ToolCall,
    Command,
    FileChange,
}

impl WorkKind {
    pub const ALL: [Self; 3] = [Self::ToolCall, Self::Command, Self::FileChange];

    pub const fn of(member: &Activity) -> Option<Self> {
        match member {
            Activity::ToolCall { .. } => Some(Self::ToolCall),
            Activity::Command { .. } => Some(Self::Command),
            Activity::FileChange { .. } => Some(Self::FileChange),
            _ => None,
        }
    }
}

mod opening;
mod output;
mod rows;
#[cfg(test)]
mod tests;
mod words;

pub use opening::{
    ChangedPath, LIVE_TAIL, OUTPUT_TRUNCATED, Opening, Output, PEEK_TAIL, PathChange, ShownOutput,
    ShownRead, earlier_lines, output_disclosure, show_all_lines,
};
pub use output::{OutputLine, OutputRun, RunColour, RunStyle, output_lines};
pub use rows::{KeysVersion, RevealedActivity, RowKey, RowRevision, TranscriptRow, TranscriptRows};
pub use words::{
    CutShort, MemberSummary, REASONING_PLACEHOLDER, REASONING_TRUNCATED, SettledTally,
    activity_kind, compaction_activity_line, humanized_duration, move_activity_line,
    reasoning_header, reasoning_label, running_member, spoken_duration, tool_call_label,
    transcript_path, unknown_activity, watch_outcome_line, work_counted,
};

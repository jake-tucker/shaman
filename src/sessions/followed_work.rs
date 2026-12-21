//! The work an Agent set going, followed for the Reports it is owed of it
//! until all of it has settled (CONTEXT.md: Sidekick Report, Subagent Report).
//!
//! An Agent that sets work going in a Session is owed Reports of a Turn of
//! that work as it settles, and — past its settling — of what that Turn left
//! going: the Subagents it set working, while any works on, the Watches it
//! left running, for as long as one is live, and — where the recipient is
//! owed it — a Move of the Session its Agent asked for, until the
//! Continuation Shaman wakes it into once it applies. A Continuation begun in the
//! Session meanwhile, or that their settling wakes, is that Agent's as the
//! Turn that set them going was: reported as it settles, and carrying the
//! work on through what it leaves going in its turn. Where the last of those
//! Watches ends and no such Continuation comes of it — it woke no one, or
//! settled within a Turn someone else began — the Agent is told so once,
//! unless its own stop ended them. A Continuation begun only to hold a
//! Subagent's row is none of anyone's work.
//!
//! A Watch belongs to the Turn that was working when it started, so it is the
//! work of whoever that Turn is the work of — however much later another Turn
//! takes the Session up — and a Continuation begun while Watches of several
//! Agents' work are live is the work of each, an account too many costing
//! less than one missed.
//!
//! The rule is written once, here, keyed by who is owed — `R`, the recipient
//! — and driven by each kind of Report that follows work so: a Sidekick, by
//! its own Session, of the Sessions it set to work (see `sidekick_reports`),
//! and a delegating Agent, by its own Session, of the brokered Subagent it
//! delegated to (see `subagent_reports`). Each says what sets work going in
//! the first place — a Prompt a Sidekick sent or an Answer it gave, a
//! Delegation — and holds that Turn here as at work ([`Work::working`]);
//! each puts what it is owed in its own words. Only a delegating Agent is
//! owed the Continuation a Move wakes its Subagent into (see
//! [`Recipient::OWED_MOVES`]). A Sidekick is owed its whole branch, the Turns of
//! the Subagents its Turn set working included, while a delegating Agent is
//! owed only its Subagent's own Session's (see [`Recipient::FOLLOWS_BRANCH`]).
//!
//! The rule reads what it needs of a Server's Sessions, and holds the work
//! owed in them, through a [`WorkTree`]: this Server's own Sessions as the
//! store holds them, or a Remote's as a reading of it gives them, replayed
//! in the order the Remote stamped what happened there. Where whether a
//! Session still works is not known, no branch is taken to have settled.
//!
//! Nothing here reaches a Transcript, and nothing is stored: all of it is
//! held in memory beside the Session, lost with everything else held when
//! Shaman stops.

use crate::protocol::{
    Activity, ActivityStatus, SessionId, SessionSnapshot, SessionTimestamp, Turn, TurnId,
    TurnStatus,
};

use crate::provider::WorkEnding;

use super::{SessionStoreState, brokered::delegating_session, session_moves::AgentMove};

/// One piece of work a recipient set going in a Session, of which it is
/// owed Reports for as long as it lasts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Work<R> {
    /// Who is owed Reports of it.
    pub(super) recipient: R,
    stage: Stage,
}

/// How far a piece of work has gone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stage {
    /// A Turn of the recipient's work, still working.
    Working(TurnId),
    /// Such a Turn, settled and reported, whose Subagents work on.
    Delegated(TurnId),
    /// Subagents its settled Turns set working in the Session are followed
    /// for the Continuations they wake: they work on — or have settled, the
    /// Continuation that wakes yet to begin — and a Continuation begun
    /// meanwhile is the recipient's.
    FollowingSubagents,
    /// Watches its work left running in the Session, of which one at least
    /// is live — or may be, where that is not known: a Continuation begun
    /// meanwhile is the recipient's.
    Watching,
    /// The last such Watch settled waking the Agent while no Turn was
    /// active: the Continuation it wakes into is the recipient's.
    Woken,
    /// The Turn `TurnId`, settled and reported, asked for a Move of its own
    /// Session that is to wake its Agent into a Continuation once it
    /// applies: that Continuation is the recipient's, where the recipient is
    /// owed one (see [`Recipient::OWED_MOVES`]).
    Moving(TurnId),
}

/// What the rule holds of recipients' work in one Session: the work owed,
/// and whose the Session's latest stretch was.
#[derive(Debug)]
pub(super) struct HeldWork<R> {
    /// Each piece of work recipients are owed Reports of there.
    owed: Vec<Work<R>>,
    /// The recipients whose work the Session's latest stretch of work was,
    /// settled and reported: owed nothing more of it, but kept until another
    /// Turn begins, so what its Agent is heard to set going only after it
    /// settled — a Watch its Provider tells of late, a Subagent spawned in a
    /// Continuation begun only to hold its row — is their work still.
    latest: Vec<R>,
}

impl<R> Default for HeldWork<R> {
    fn default() -> Self {
        Self {
            owed: Vec::new(),
            latest: Vec::new(),
        }
    }
}

impl<R: Copy + PartialEq> HeldWork<R> {
    /// Each piece of work owed there.
    pub(super) fn owed(&self) -> &[Work<R>] {
        &self.owed
    }

    /// Whether anything is owed there.
    pub(super) fn is_empty(&self) -> bool {
        self.owed.is_empty()
    }

    /// Whether neither owed work nor latest-stretch recipients are held.
    pub(super) fn is_default(&self) -> bool {
        self.owed.is_empty() && self.latest.is_empty()
    }

    /// Holds `work` among what is owed there.
    pub(super) fn hold(&mut self, work: Work<R>) {
        hold_work(&mut self.owed, work);
    }

    /// Lets go of everything owed `recipient` there, and of its being the
    /// latest stretch's.
    pub(super) fn forget(&mut self, recipient: R) {
        self.owed.retain(|work| work.recipient != recipient);
        self.latest.retain(|held| *held != recipient);
    }
}

/// How a Watch ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WatchEnd {
    /// It settled, waking its Agent.
    Woke,
    /// It settled waking no one: stopped, or settling as nothing to tell.
    Silent,
    /// It was lost with the Provider process that ran it, as was any wake
    /// still to come of one settled before.
    Lost,
}

impl<R> Work<R> {
    /// The Turn `turn_id`, at work, as the work of `recipient`.
    pub(super) fn working(recipient: R, turn_id: TurnId) -> Self {
        Self {
            recipient,
            stage: Stage::Working(turn_id),
        }
    }

    pub(super) fn awaiting_subagent_report(recipient: R) -> Self {
        Self {
            recipient,
            stage: Stage::FollowingSubagents,
        }
    }

    /// Whether this piece of work is a settled Turn's Subagents working on.
    pub(super) fn is_delegated(&self) -> bool {
        matches!(self.stage, Stage::Delegated(_))
    }

    /// The Turn at work this piece of work is, where it is one.
    pub(super) fn working_turn(&self) -> Option<TurnId> {
        match self.stage {
            Stage::Working(turn_id) => Some(turn_id),
            _ => None,
        }
    }
}

/// Who is owed Reports of the work it set going, and what of it the rule
/// owes each kind of recipient.
pub(super) trait Recipient: Copy + Eq {
    /// Whether it is owed its whole branch — the work of each Subagent a
    /// Turn of its set working, as well as that Turn's own Session's — or
    /// only what happens in the Session the work is held in.
    const FOLLOWS_BRANCH: bool;
    /// Whether it is owed the Continuation a Move its work's Agent asked for
    /// wakes that Agent into.
    const OWED_MOVES: bool;
    /// Whether it is told when the Subagents its work set working end with
    /// no Continuation of that work to come of them: what they had to say
    /// went into a Turn someone else began, or waits for a next Turn that
    /// nothing running will begin.
    const TOLD_SUBAGENTS_ENDED: bool;
}

/// What the rule reads of the Sessions of one Server, whoever is owed.
pub(super) trait SessionTree {
    /// What the Session `session_id` holds, as far as it is known here: its
    /// Turns and who opened each, its Prompts, its rows into Subagents.
    fn snapshot(&self, session_id: SessionId) -> Option<&SessionSnapshot>;
    /// Whether anything in the subtree of `session_id` works now: `None`
    /// where that is not known, which never counts as its having settled.
    fn works_now(&self, session_id: SessionId) -> Option<bool>;
    /// Whether the Agent of `session_id` is still to be woken into a
    /// Continuation for a Move it asked for in its Turn `turn_id`: a Move
    /// pending, or applied with the Continuation yet to begin.
    fn move_wakes(&self, session_id: SessionId, turn_id: TurnId) -> bool;
    /// How many Sessions there are: no line of delegations is longer, so
    /// every walk through them stops within it.
    fn bound(&self) -> usize;
}

/// Where the rule holds the work recipients `R` set going in the Sessions of
/// one Server, and what it needs to know of them beside those Sessions.
pub(super) trait WorkTree<R: Recipient>: SessionTree {
    /// Whether a Watch the work of `recipient` left running in `session_id`
    /// is live now: `None` where that is not known, which never counts as
    /// their having ended.
    fn watches_live(&self, session_id: SessionId, recipient: R) -> Option<bool>;
    /// What is held of the work recipients set going in `session_id`.
    fn held(&self, session_id: SessionId) -> Option<&HeldWork<R>>;
    fn held_mut(&mut self, session_id: SessionId) -> Option<&mut HeldWork<R>>;
    /// The work recipients set going in `session_id`.
    fn works(&self, session_id: SessionId) -> &[Work<R>] {
        self.held(session_id)
            .map_or(&[], |held| held.owed.as_slice())
    }
    fn works_mut(&mut self, session_id: SessionId) -> Option<&mut Vec<Work<R>>> {
        self.held_mut(session_id).map(|held| &mut held.owed)
    }
    /// Whether `recipient`'s own Session is held still: nothing is owed one
    /// that is not, there being no Agent left to tell.
    fn recipient_held(&self, recipient: R) -> bool;
    /// The recipient whose act opened `turn` of `session_id` — the Prompt
    /// or Delegation it began for — where one did.
    fn opened_by(&self, session_id: SessionId, turn: &Turn) -> Option<R>;
}

/// Whether a recipient `R` is owed the Continuation a Move the Agent of
/// `session_id` asked for in its Turn `turn_id` is still to wake it into.
fn wakes_after_move<R: Recipient>(
    tree: &impl SessionTree,
    session_id: SessionId,
    turn_id: TurnId,
) -> bool {
    R::OWED_MOVES && tree.move_wakes(session_id, turn_id)
}

/// One thing a recipient is owed a Report of, as the rule raises it, for
/// whoever holds the Sessions to put in words.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Followed<R> {
    /// The Turn `turn_id` of `session_id`, the recipient's work, settled.
    Settled {
        recipient: R,
        session_id: SessionId,
        turn_id: TurnId,
    },
    /// The work the recipient set going in `session_id` ended, nothing
    /// more owed of it, as `ending` says.
    Ended {
        recipient: R,
        session_id: SessionId,
        ending: WorkEnding,
    },
}

/// Raises, where `recipient` is still held and nothing more of its work in
/// `session_id` is owed, that its work there ended as `ending`.
fn ended_if_done<R: Recipient>(
    tree: &impl WorkTree<R>,
    session_id: SessionId,
    recipient: R,
    ending: WorkEnding,
    owed: &mut Vec<Followed<R>>,
) {
    let told = Followed::Ended {
        recipient,
        session_id,
        ending,
    };
    if tree.recipient_held(recipient)
        && !owes_more(tree, session_id, &[recipient])
        && !owed.contains(&told)
    {
        owed.push(told);
    }
}

/// Holds `work` among what recipients set going in a Session, `works`,
/// unless the same recipient already holds that very piece: a Turn it both
/// steered and answered is one Turn to be told of.
pub(super) fn hold_work<R: PartialEq>(works: &mut Vec<Work<R>>, work: Work<R>) {
    if !works.contains(&work) {
        works.push(work);
    }
}

/// What each recipient is owed of the Turns `settled` of `session_id` at the
/// moment `at` — now, where `None` — each of which was its work: one each as
/// it settles. The branch each set going is held on to where its Subagents
/// work on, and where Watches it left running are live — or where whether
/// they do, or are, is not known.
pub(super) fn turns_settled<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
    settled: &[TurnId],
    at: Option<SessionTimestamp>,
) -> Vec<Followed<R>> {
    let reported = tree
        .works(session_id)
        .iter()
        .filter_map(|work| match work.stage {
            Stage::Working(turn_id) if settled.contains(&turn_id) => Some((*work, turn_id)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut owed = Vec::new();
    let mut moved = Vec::new();
    for (work, turn_id) in reported {
        owed.push(Followed::Settled {
            recipient: work.recipient,
            session_id,
            turn_id,
        });
        let delegated = (branch_works_on(tree, session_id, turn_id, at) != Some(false))
            .then_some(Stage::Delegated(turn_id));
        // Subagents all known to have settled by then wake nothing after.
        let delegates = (delegated.is_some()
            && !subagents_settled_by(tree, session_id, turn_id, at))
        .then_some(Stage::FollowingSubagents);
        let watching = (tree.watches_live(session_id, work.recipient) != Some(false))
            .then_some(Stage::Watching);
        let moving =
            wakes_after_move::<R>(tree, session_id, turn_id).then_some(Stage::Moving(turn_id));
        moved.push((work, [delegated, delegates, watching, moving]));
    }
    if let Some(held) = tree.held_mut(session_id) {
        for (work, next) in moved {
            held.owed.retain(|owed| *owed != work);
            if !held.latest.contains(&work.recipient) {
                held.latest.push(work.recipient);
            }
            for stage in next.into_iter().flatten() {
                held.hold(Work {
                    recipient: work.recipient,
                    stage,
                });
            }
        }
    }
    owed
}

/// Takes up that a Watch started in `session_id` at the moment `at` — now,
/// where `None` — while its Turn `active` worked, answering the recipients
/// whose work left it running, each of which follows the Session's Watches
/// from then on: those whose work that Turn is. A Watch heard to start with
/// no Turn active was started in the Turn before, its Provider telling of it
/// late, and is the work of whoever opened that Turn.
pub(super) fn watch_started<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
    active: Option<TurnId>,
    at: Option<SessionTimestamp>,
) -> Vec<R> {
    let mut owners = Vec::new();
    let found = match active {
        Some(turn_id) => recipients_concerned(tree, session_id, turn_id, at),
        None => latest_stretch_owners(tree, session_id),
    };
    for recipient in found {
        if !owners.contains(&recipient) {
            owners.push(recipient);
        }
    }
    for recipient in &owners {
        follow_watches(tree, session_id, *recipient);
    }
    owners
}

/// The recipients whose work the latest stretch of `session_id` — its
/// latest Turn, passing over Continuations begun only to hold a row — was,
/// now it has settled: those it was reported to, and, where none of them is
/// known, whoever opened it.
fn latest_stretch_owners<R: Recipient>(tree: &impl WorkTree<R>, session_id: SessionId) -> Vec<R> {
    let mut owners = tree
        .held(session_id)
        .map(|held| held.latest.clone())
        .unwrap_or_default();
    if owners.is_empty() {
        owners.extend(
            tree.snapshot(session_id)
                .and_then(|snapshot| {
                    snapshot
                        .turns
                        .iter()
                        .rev()
                        .find(|turn| !holds_only_rows(snapshot, turn))
                })
                .and_then(|turn| tree.opened_by(session_id, turn)),
        );
    }
    owners.retain(|recipient| tree.recipient_held(*recipient));
    owners.dedup();
    owners
}

/// Has `recipient` follow the Watches its work left running in `session_id`,
/// one of them being live: a wake the last to settle had yet to bring is
/// followed with them.
pub(super) fn follow_watches<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
    recipient: R,
) {
    if let Some(works) = tree.works_mut(session_id) {
        works.retain(|work| {
            *work
                != Work {
                    recipient,
                    stage: Stage::Woken,
                }
        });
        hold_work(
            works,
            Work {
                recipient,
                stage: Stage::Watching,
            },
        );
    }
}

/// Whether the Turn `turn_id` of `session_id` is work of `recipient`.
fn is_work_of<R: Recipient>(
    tree: &impl WorkTree<R>,
    session_id: SessionId,
    turn_id: TurnId,
    recipient: R,
) -> bool {
    recipients_concerned(tree, session_id, turn_id, None).contains(&recipient)
}

/// Takes up that the Turn `turn_id` began in `session_id` at the moment `at`
/// — now, where `None` — for the Subagents recipients' settled Turns set
/// working there and the Watches their work left running there. A
/// Continuation — a Turn nothing asked for, which no Delegation opened — is
/// work of each such recipient, as the Turn that set them going was; one
/// begun only to hold a Subagent's row is no Turn at all here. Any other
/// Turn is its own beginner's, and takes what Subagents already settled, or
/// a Watch already ended, had yet to wake the Agent with: a recipient whose
/// Watches have all ended by then is owed the telling that they ended
/// within it, unless the Turn is its own work, and of its Subagents nothing
/// is told. Either way, Subagents still working and Watches still live are
/// followed on, and Watches not known to be are followed no further than
/// this Turn: a Continuation carries them on in what it leaves running
/// itself.
pub(super) fn turn_began<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
    turn_id: TurnId,
    at: Option<SessionTimestamp>,
) -> Vec<Followed<R>> {
    let Some(snapshot) = tree.snapshot(session_id) else {
        return Vec::new();
    };
    let Some(turn) = snapshot.turns.iter().find(|turn| turn.id == turn_id) else {
        return Vec::new();
    };
    let continuation = is_continuation(snapshot, turn);
    if holds_only_rows(snapshot, turn) {
        // The Subagents its rows set working are the latest stretch's work.
        let owners = latest_stretch_owners(tree, session_id);
        let works_on = branch_works_on(tree, session_id, turn_id, at) != Some(false);
        if let Some(works) = tree.works_mut(session_id).filter(|_| works_on) {
            for recipient in owners {
                for stage in [Stage::Delegated(turn_id), Stage::FollowingSubagents] {
                    hold_work(works, Work { recipient, stage });
                }
            }
        }
        return Vec::new();
    }
    // Another stretch of work begins: what the last could still be owed of
    // being heard of late is owed no longer.
    if let Some(held) = tree.held_mut(session_id) {
        held.latest.clear();
    }
    let delegating = tree
        .works(session_id)
        .iter()
        .filter(|work| work.stage == Stage::FollowingSubagents)
        .copied()
        .collect::<Vec<_>>();
    let mut owed = Vec::new();
    for work in delegating {
        let live = subagents_live(tree, session_id, work.recipient, at);
        let held = tree.recipient_held(work.recipient);
        let is_own = is_work_of(tree, session_id, turn_id, work.recipient);
        let Some(works) = tree.works_mut(session_id) else {
            continue;
        };
        // A Continuation is the recipient's, and what its Subagents wake
        // after it is too while they work on, or may. Any other Turn takes
        // what Subagents already settled had to say, and a Turn of someone
        // else's ends the following where they are not known to work on.
        let followed_on = if continuation && held {
            hold_work(works, Work::working(work.recipient, turn_id));
            live != Some(false)
        } else if is_own {
            live != Some(false)
        } else {
            live == Some(true)
        };
        if !followed_on {
            works.retain(|held| *held != work);
            if R::TOLD_SUBAGENTS_ENDED && !continuation && !is_own && live == Some(false) {
                ended_if_done(
                    tree,
                    session_id,
                    work.recipient,
                    WorkEnding::SubagentsReportedWithinAnotherTurn,
                    &mut owed,
                );
            }
        }
    }
    let watched = tree
        .works(session_id)
        .iter()
        .filter_map(|work| match work.stage {
            Stage::Watching => Some((*work, tree.watches_live(session_id, work.recipient))),
            Stage::Woken => Some((*work, Some(false))),
            _ => None,
        })
        .collect::<Vec<_>>();
    for (work, live) in watched {
        let own = Work::working(work.recipient, turn_id);
        let held = tree.recipient_held(work.recipient);
        let is_own = is_work_of(tree, session_id, turn_id, work.recipient);
        let Some(works) = tree.works_mut(session_id) else {
            continue;
        };
        if continuation && held {
            hold_work(works, own);
        } else if !is_own && live != Some(true) && held {
            owed.push(Followed::Ended {
                recipient: work.recipient,
                session_id,
                ending: WorkEnding::WatchesSettledWithinAnotherTurn,
            });
        }
        // Watches not known to be live are followed on through the Turn
        // that took them up, where one did, and no further otherwise.
        if live != Some(true) {
            works.retain(|held| *held != work);
        }
    }
    // A Move's Continuation is the first Turn to begin once it applies, or
    // none: any other Turn takes up the Move's note in its place.
    let moving = tree
        .works(session_id)
        .iter()
        .filter(|work| matches!(work.stage, Stage::Moving(_)))
        .copied()
        .collect::<Vec<_>>();
    for work in moving {
        let held = tree.recipient_held(work.recipient);
        let is_own = is_work_of(tree, session_id, turn_id, work.recipient);
        let Some(works) = tree.works_mut(session_id) else {
            continue;
        };
        works.retain(|held| *held != work);
        if continuation && held {
            hold_work(works, Work::working(work.recipient, turn_id));
        } else if !is_own {
            ended_if_done(
                tree,
                session_id,
                work.recipient,
                WorkEnding::MoveTakenWithinAnotherTurn,
                &mut owed,
            );
        }
    }
    owed
}

/// Lets go of each Move a recipient's settled Turn in `session_id` asked for
/// that is no longer to wake its Agent: replaced, cancelled, failed, or its
/// wake given up on. No Continuation comes of it, so each recipient owed
/// nothing more there is owed the telling that its work ended so.
pub(super) fn let_go_of_moves_given_up<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
) -> Vec<Followed<R>> {
    let given_up = tree
        .works(session_id)
        .iter()
        .filter(|work| match work.stage {
            Stage::Moving(turn_id) => !wakes_after_move::<R>(tree, session_id, turn_id),
            _ => false,
        })
        .copied()
        .collect::<Vec<_>>();
    if let Some(works) = tree.works_mut(session_id) {
        works.retain(|work| !given_up.contains(work));
    }
    let mut owed = Vec::new();
    for work in given_up {
        ended_if_done(
            tree,
            session_id,
            work.recipient,
            WorkEnding::MoveWakesNoOne,
            &mut owed,
        );
    }
    owed
}

/// Whether a Turn of `recipient`'s work in `session_id` asked for a Move
/// that is still to wake its Agent into a Continuation of that work.
pub(super) fn moving_for<R: Recipient>(
    tree: &impl WorkTree<R>,
    session_id: SessionId,
    recipient: R,
) -> bool {
    tree.works(session_id).iter().any(|work| match work.stage {
        Stage::Moving(turn_id) => {
            work.recipient == recipient && wakes_after_move::<R>(tree, session_id, turn_id)
        }
        _ => false,
    })
}

/// Whether more is owed to any of `recipients` of the work it set going in
/// `session_id`: a Turn of it working, or anything it left going —
/// Subagents, Watches, a wake or a Move — that may yet bring a
/// Continuation.
pub(super) fn owes_more<R: Recipient>(
    tree: &impl WorkTree<R>,
    session_id: SessionId,
    recipients: &[R],
) -> bool {
    tree.works(session_id).iter().any(|work| {
        recipients.contains(&work.recipient)
            && tree.recipient_held(work.recipient)
            && match work.stage {
                Stage::Moving(turn_id) => wakes_after_move::<R>(tree, session_id, turn_id),
                _ => true,
            }
    })
}

/// Takes up that a Watch of `session_id` ended as `end`, for each recipient
/// whose work left Watches running there of which none is live now. With a
/// Turn active, the wake lands in that Turn: its own beginner's, so the
/// recipient is owed the telling that its Watches ended within it, unless
/// the Turn is its own work. With none, a Watch that woke its Agent leaves
/// the Continuation to come the recipient's; one that woke no one leaves
/// nothing to come, which the recipient is owed the telling of. A recipient
/// among `stopped_by`, whose own stop was stopping that Watch, is owed no
/// telling of its ending waking no one.
pub(super) fn watch_ended<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
    end: WatchEnd,
    stopped_by: &[R],
) -> Vec<Followed<R>> {
    let Some(snapshot) = tree.snapshot(session_id) else {
        return Vec::new();
    };
    let active = snapshot
        .turns
        .iter()
        .find(|turn| turn.status == TurnStatus::Active)
        .map(|turn| turn.id);
    let ended = tree
        .works(session_id)
        .iter()
        .filter(|work| match work.stage {
            Stage::Watching => tree.watches_live(session_id, work.recipient) == Some(false),
            Stage::Woken => end == WatchEnd::Lost,
            _ => false,
        })
        .copied()
        .collect::<Vec<_>>();
    // Lost with its Provider process is any Continuation that Subagents
    // already settled had yet to wake.
    if end == WatchEnd::Lost {
        let_go_of_settled_subagents(tree, session_id);
    }
    let mut owed = Vec::new();
    for work in ended {
        let is_own =
            active.is_some_and(|active| is_work_of(tree, session_id, active, work.recipient));
        let held = tree.recipient_held(work.recipient);
        let Some(works) = tree.works_mut(session_id) else {
            continue;
        };
        works.retain(|held| *held != work);
        if active.is_none() && end == WatchEnd::Woke {
            hold_work(
                works,
                Work {
                    recipient: work.recipient,
                    stage: Stage::Woken,
                },
            );
            continue;
        }
        let stopped = end == WatchEnd::Silent && stopped_by.contains(&work.recipient);
        if !is_own && held && !stopped {
            owed.push(Followed::Ended {
                recipient: work.recipient,
                session_id,
                ending: if active.is_some() {
                    WorkEnding::WatchesSettledWithinAnotherTurn
                } else {
                    WorkEnding::WatchesWokeNoOne
                },
            });
        }
    }
    owed
}

/// Lets go of the Watches each recipient's work left running in
/// `session_id` that are known to have ended, answering what each recipient
/// is owed the telling of: for a tree read whole at one moment, where no
/// Watch's ending is heard of as it happens.
pub(super) fn let_go_of_ended_watches<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
) -> Vec<Followed<R>> {
    let ended = tree
        .works(session_id)
        .iter()
        .filter(|work| {
            work.stage == Stage::Watching
                && tree.watches_live(session_id, work.recipient) == Some(false)
        })
        .copied()
        .collect::<Vec<_>>();
    let mut owed = Vec::new();
    for work in ended {
        if let Some(works) = tree.works_mut(session_id) {
            works.retain(|held| *held != work);
        }
        if tree.recipient_held(work.recipient) {
            owed.push(Followed::Ended {
                recipient: work.recipient,
                session_id,
                ending: WorkEnding::WatchesWokeNoOne,
            });
        }
    }
    owed
}

/// Whether a Subagent the settled Turns of `recipient`'s work set working
/// in `session_id` worked on at the moment `at` — now, where `None`: `None`
/// where it may have, not being known. Of a moment past, each row says
/// first, by when it set its Subagent working and how long that worked.
pub(super) fn subagents_live<R: Recipient>(
    tree: &impl WorkTree<R>,
    session_id: SessionId,
    recipient: R,
    at: Option<SessionTimestamp>,
) -> Option<bool> {
    let mut known = true;
    for work in tree.works(session_id) {
        let Stage::Delegated(turn_id) = work.stage else {
            continue;
        };
        if work.recipient != recipient {
            continue;
        }
        if subagents_settled_by(tree, session_id, turn_id, at) {
            continue;
        }
        if subagent_worked_at(tree, session_id, turn_id, at) {
            return Some(true);
        }
        match branch_works_on(tree, session_id, turn_id, at) {
            Some(true) => return Some(true),
            Some(false) => {}
            None => known = false,
        }
    }
    known.then_some(false)
}

/// The Subagents the Turns of `recipient`'s work set working in
/// `session_id` — still working, or settled — that work on now, in the order their rows stand: each whose
/// latest row there stands in such a Turn, still open, or its Session still
/// working.
pub(super) fn subagents_working_for<R: Recipient>(
    tree: &impl WorkTree<R>,
    session_id: SessionId,
    recipient: R,
) -> Vec<SessionId> {
    let Some(snapshot) = tree.snapshot(session_id) else {
        return Vec::new();
    };
    let delegated = tree
        .works(session_id)
        .iter()
        .filter_map(|work| match work.stage {
            Stage::Working(turn_id) | Stage::Delegated(turn_id) if work.recipient == recipient => {
                Some(turn_id)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut working = Vec::new();
    for activity in &snapshot.activities {
        let Activity::Subagent {
            session_id: subagent,
            turn_id,
            status,
            ..
        } = activity
        else {
            continue;
        };
        if delegated.contains(turn_id)
            && spawning_turn_at(snapshot, *subagent, None) == Some(*turn_id)
            && !working.contains(subagent)
            && (*status == ActivityStatus::Active || tree.works_now(*subagent) == Some(true))
        {
            working.push(*subagent);
        }
    }
    working
}

/// Whether every Subagent the Turn `turn_id` of `session_id` set working is
/// known to have settled by the moment `at`, each by how long its row says
/// it worked: never known of now, where `at` is `None`, which the Sessions'
/// own liveness says instead.
fn subagents_settled_by(
    tree: &impl SessionTree,
    session_id: SessionId,
    turn_id: TurnId,
    at: Option<SessionTimestamp>,
) -> bool {
    let (Some(at), Some(snapshot)) = (at, tree.snapshot(session_id)) else {
        return false;
    };
    snapshot.activities.iter().all(|activity| match activity {
        Activity::Subagent {
            turn_id: spawned_in,
            status,
            duration_ms,
            delegated_at,
            ..
        } if *spawned_in == turn_id => {
            *status != ActivityStatus::Active
                && delegated_at
                    .zip(*duration_ms)
                    .is_some_and(|(began, worked)| began.0.saturating_add(worked) <= at.0)
        }
        _ => true,
    })
}

/// Whether a Subagent the Turn `turn_id` of `session_id` set working is
/// known to have been working at the moment `at`, by its row: set working
/// by then, and working still or for longer than until then. Never known of
/// now, where `at` is `None`.
fn subagent_worked_at(
    tree: &impl SessionTree,
    session_id: SessionId,
    turn_id: TurnId,
    at: Option<SessionTimestamp>,
) -> bool {
    let (Some(at), Some(snapshot)) = (at, tree.snapshot(session_id)) else {
        return false;
    };
    snapshot.activities.iter().any(|activity| match activity {
        Activity::Subagent {
            turn_id: spawned_in,
            status,
            duration_ms,
            delegated_at: Some(began),
            ..
        } if *spawned_in == turn_id && *began <= at => match duration_ms {
            Some(worked) => began.0.saturating_add(*worked) > at.0,
            None => *status == ActivityStatus::Active,
        },
        _ => false,
    })
}

/// Whether `turn` of the Session `snapshot` holds is a Continuation begun
/// only to hold a Subagent's row, settled in the commit that began it:
/// nothing was written or asked in it, so no one worked in it (as
/// `subagents::stretches_of_work` tells them apart).
fn holds_only_rows(snapshot: &SessionSnapshot, turn: &Turn) -> bool {
    turn.is_continuation()
        && turn.settled_at.is_some()
        && turn.started_at == turn.settled_at
        && !snapshot
            .messages
            .iter()
            .any(|message| message.turn_id == turn.id)
        && snapshot.activities.iter().all(|activity| {
            activity.turn_id() != Some(turn.id) || matches!(activity, Activity::Subagent { .. })
        })
        && snapshot.activities.iter().any(|activity| {
            activity.turn_id() == Some(turn.id) && matches!(activity, Activity::Subagent { .. })
        })
}

/// Takes up that the Reports held for `session_id`'s Agent woke it into no
/// Continuation: a Turn already open there takes them, or — with none open
/// — nothing running will begin one before its next Turn. Each recipient
/// that followed Subagents there, all settled, lets go of them, and where
/// nothing more of its work is owed there it is owed the telling that its
/// work ended so — but for one whose work the open Turn is, which carries
/// that work on.
pub(super) fn reports_woke_no_continuation<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
) -> Vec<Followed<R>> {
    let open = tree.snapshot(session_id).and_then(|snapshot| {
        snapshot
            .turns
            .iter()
            .find(|turn| turn.status == TurnStatus::Active)
            .map(|turn| turn.id)
    });
    let mut owed = Vec::new();
    for recipient in let_go_of_settled_subagents(tree, session_id) {
        let ending = match open {
            Some(turn_id) if is_work_of(tree, session_id, turn_id, recipient) => continue,
            Some(_) => WorkEnding::SubagentsReportedWithinAnotherTurn,
            None => WorkEnding::SubagentsWakeNoOne,
        };
        if R::TOLD_SUBAGENTS_ENDED {
            ended_if_done(tree, session_id, recipient, ending, &mut owed);
        }
    }
    owed
}

/// Lets go of the Subagents each recipient's settled Turns set working in
/// `session_id` that are known to have settled whole with no Continuation
/// begun since, answering each recipient that followed them: for a tree
/// read whole at one moment, which says of no Continuation yet to begin.
pub(super) fn let_go_of_settled_subagents<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
) -> Vec<R> {
    let settled = tree
        .works(session_id)
        .iter()
        .filter(|work| {
            work.stage == Stage::FollowingSubagents
                && subagents_live(tree, session_id, work.recipient, None) == Some(false)
        })
        .copied()
        .collect::<Vec<_>>();
    if let Some(works) = tree.works_mut(session_id) {
        works.retain(|work| !settled.contains(work));
    }
    settled.into_iter().map(|work| work.recipient).collect()
}

/// Lets go of each branch a recipient's settled Turn set going, in
/// `session_id` or a Session above it, known to have settled whole. Where a
/// Turn is at work in the Session holding it, that Turn takes what the
/// Subagents had to say, so no Continuation they wake is followed for: a
/// recipient whose work that Turn is not is owed the telling that its work
/// there ended so, where nothing more of it is owed.
pub(super) fn let_go_of_settled_branches<R: Recipient>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
) -> Vec<Followed<R>> {
    let mut owed = Vec::new();
    for holder in lineage(tree, session_id) {
        let settled = tree
            .works(holder)
            .iter()
            .filter(|work| match work.stage {
                Stage::Delegated(turn_id) => {
                    branch_works_on(tree, holder, turn_id, None) == Some(false)
                }
                _ => false,
            })
            .copied()
            .collect::<Vec<_>>();
        if let Some(works) = tree.works_mut(holder) {
            works.retain(|work| !settled.contains(work));
        }
        let taken = tree.snapshot(holder).and_then(|snapshot| {
            snapshot
                .turns
                .iter()
                .find(|turn| turn.status == TurnStatus::Active)
                .map(|turn| turn.id)
        });
        let Some(taken) = taken else {
            continue;
        };
        let spoken = settled
            .iter()
            .map(|work| work.recipient)
            .filter(|recipient| subagents_live(tree, holder, *recipient, None) == Some(false))
            .collect::<Vec<_>>();
        if let Some(works) = tree.works_mut(holder) {
            works.retain(|work| {
                !(work.stage == Stage::FollowingSubagents && spoken.contains(&work.recipient))
            });
        }
        for recipient in spoken {
            if R::TOLD_SUBAGENTS_ENDED && !is_work_of(tree, holder, taken, recipient) {
                ended_if_done(
                    tree,
                    holder,
                    recipient,
                    WorkEnding::SubagentsReportedWithinAnotherTurn,
                    &mut owed,
                );
            }
        }
    }
    owed
}

/// `session_id` and every Session above it, nearest first.
fn lineage(tree: &impl SessionTree, session_id: SessionId) -> Vec<SessionId> {
    let mut lineage = vec![session_id];
    let mut at = session_id;
    while let Some(parent) = tree
        .snapshot(at)
        .and_then(|snapshot| snapshot.session.parent)
    {
        if lineage.len() > tree.bound() || lineage.contains(&parent) {
            break;
        }
        lineage.push(parent);
        at = parent;
    }
    lineage
}

/// The recipients whose work something asked in Turn `turn_id` of
/// `session_id` at the moment `at` — now, where `None` — is part of: those
/// whose work that Turn is, and — where recipients are owed their whole
/// branch, up through each delegation that had set the Session asking
/// working at that moment — those whose Turn set that Subagent working,
/// while that Turn works or its branch works on.
pub(super) fn recipients_concerned<R: Recipient>(
    tree: &impl WorkTree<R>,
    session_id: SessionId,
    turn_id: TurnId,
    at: Option<SessionTimestamp>,
) -> Vec<R> {
    let mut concerned = Vec::new();
    let mut stretch = Some((session_id, turn_id));
    let mut remaining = tree.bound();
    while let Some((holder, turn)) = stretch {
        concerned.extend(tree.works(holder).iter().filter_map(|work| {
            let concerns = match work.stage {
                Stage::Working(working) => working == turn,
                Stage::Delegated(delegated) => {
                    delegated == turn && branch_works_on(tree, holder, delegated, at) != Some(false)
                }
                Stage::FollowingSubagents | Stage::Watching | Stage::Woken | Stage::Moving(_) => {
                    false
                }
            };
            (concerns && tree.recipient_held(work.recipient)).then_some(work.recipient)
        }));
        if !R::FOLLOWS_BRANCH {
            break;
        }
        remaining = match remaining.checked_sub(1) {
            Some(remaining) => remaining,
            None => break,
        };
        stretch = delegation_of(tree, holder, turn, at);
    }
    concerned
}

/// The Session, and its Turn, that had set `session_id` working on its Turn
/// `turn_id` at the moment `at` — now, where `None`: the Session whose
/// Delegation opened that Turn — or, for a Turn no Delegation opened, the
/// latest before it that one did — else the Session it was spawned beneath;
/// by that Session's latest row leading into it by then, which stands in the
/// Turn that delegated. `None` for a top-level Session, which no one sets
/// working.
fn delegation_of(
    tree: &impl SessionTree,
    session_id: SessionId,
    turn_id: TurnId,
    at: Option<SessionTimestamp>,
) -> Option<(SessionId, TurnId)> {
    let snapshot = tree.snapshot(session_id)?;
    let parent = snapshot.session.parent?;
    let through = snapshot
        .turns
        .iter()
        .position(|turn| turn.id == turn_id)
        .map_or(snapshot.turns.len(), |index| index + 1);
    let delegator = snapshot.turns[..through]
        .iter()
        .rev()
        .find_map(|turn| delegating_session(snapshot, turn.id))
        .unwrap_or(parent);
    [delegator, parent].into_iter().find_map(|holder| {
        let row = spawning_turn_at(tree.snapshot(holder)?, session_id, at)?;
        Some((holder, row))
    })
}

/// Whether anything the Turn `turn_id` of `session_id` spawned still works
/// on what that Turn gave it at the moment `at` — now, where `None`: a
/// Subagent whose row there — its latest by then, so a Subagent another Turn
/// had resumed is that Turn's — has yet to settle, or whose Session still
/// works, a Subagent of its own included. `None` where it may, not being
/// known.
fn branch_works_on(
    tree: &impl SessionTree,
    session_id: SessionId,
    turn_id: TurnId,
    at: Option<SessionTimestamp>,
) -> Option<bool> {
    let Some(snapshot) = tree.snapshot(session_id) else {
        return Some(false);
    };
    let mut known = true;
    for activity in &snapshot.activities {
        let Activity::Subagent {
            session_id: subagent,
            turn_id: spawned_in,
            status,
            ..
        } = activity
        else {
            continue;
        };
        if *spawned_in != turn_id || spawning_turn_at(snapshot, *subagent, at) != Some(turn_id) {
            continue;
        }
        if *status == ActivityStatus::Active {
            return Some(true);
        }
        match tree.works_now(*subagent) {
            Some(true) => return Some(true),
            Some(false) => {}
            None => known = false,
        }
    }
    known.then_some(false)
}

/// The Turn of `snapshot` whose row leads into `subagent` at the moment `at`
/// — now, where `None`: the latest such row that had set it working by then,
/// since a Subagent resumed stands in a row of each Turn that resumed it. A
/// row stood before Shaman recorded when is taken to have stood before
/// anything else it says.
fn spawning_turn_at(
    snapshot: &SessionSnapshot,
    subagent: SessionId,
    at: Option<SessionTimestamp>,
) -> Option<TurnId> {
    snapshot
        .activities
        .iter()
        .rev()
        .find_map(|activity| match activity {
            Activity::Subagent {
                session_id,
                turn_id,
                delegated_at,
                ..
            } if *session_id == subagent
                && at.is_none_or(|at| delegated_at.unwrap_or(SessionTimestamp(0)) <= at) =>
            {
                Some(*turn_id)
            }
            _ => None,
        })
}

/// Whether a Watch heard to start at `started_at` started while `turn`
/// worked: from when it began — whenever that was, for one stood before
/// Shaman recorded it — until it settled.
pub(super) fn started_within(turn: &Turn, started_at: SessionTimestamp) -> bool {
    turn.started_at.is_none_or(|began| began <= started_at)
        && turn.settled_at.is_none_or(|settled| started_at <= settled)
}

/// Whether `turn` of the Session `snapshot` holds is a Continuation: a Turn
/// nothing asked for, which no Delegation opened.
pub(super) fn is_continuation(snapshot: &SessionSnapshot, turn: &Turn) -> bool {
    turn.is_continuation() && delegating_session(snapshot, turn.id).is_none()
}

/// This Server's own Sessions, as the store holds them.
impl SessionTree for SessionStoreState {
    fn snapshot(&self, session_id: SessionId) -> Option<&SessionSnapshot> {
        self.sessions
            .get(&session_id)
            .map(|record| &record.snapshot)
    }

    fn works_now(&self, session_id: SessionId) -> Option<bool> {
        Some(
            self.sessions
                .get(&session_id)
                .is_some_and(|record| record.snapshot.session.working_since.is_some()),
        )
    }

    /// A Move its Agent asked for in that Turn, pending still or applied
    /// with its Continuation yet to begin. One a native Subagent asked with
    /// no Turn of the Session's open stands for the Session's latest Turn.
    fn move_wakes(&self, session_id: SessionId, turn_id: TurnId) -> bool {
        match self.agent_moves.get(&session_id) {
            Some(AgentMove::Continues) => true,
            Some(AgentMove::Asked {
                turn: Some(asked), ..
            }) => *asked == turn_id,
            Some(AgentMove::Asked { turn: None, .. }) => self
                .sessions
                .get(&session_id)
                .and_then(|record| record.snapshot.turns.last())
                .is_some_and(|turn| turn.id == turn_id),
            None => false,
        }
    }

    fn bound(&self) -> usize {
        self.sessions.len()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;
    use crate::protocol::PromptId;
    use crate::sessions::{restoration_tests::persisted, subagents::opening_brokered_subagent_row};

    /// Who is owed, here: an Agent by a number of its own.
    type Agent = u8;

    /// A Server's Sessions as far as the rule reads them, held by hand: each
    /// Session's Turns and rows, which Sessions work, the Watches live in
    /// each by whose work left them running, the Moves still to wake an
    /// Agent, and who opened each Turn an Agent asked for.
    #[derive(Default)]
    struct Tree {
        snapshots: HashMap<SessionId, SessionSnapshot>,
        works: HashMap<SessionId, HeldWork<Agent>>,
        working: HashSet<SessionId>,
        watches: HashMap<SessionId, Vec<(&'static str, Vec<Agent>)>>,
        moves: HashSet<(SessionId, TurnId)>,
        openers: HashMap<TurnId, Agent>,
        departed: HashSet<Agent>,
    }

    /// As a delegating Agent is: owed only what happens in the Session its
    /// work is held in, and the Continuation a Move wakes.
    impl Recipient for Agent {
        const FOLLOWS_BRANCH: bool = false;
        const OWED_MOVES: bool = true;
        const TOLD_SUBAGENTS_ENDED: bool = true;
    }

    impl SessionTree for Tree {
        fn snapshot(&self, session_id: SessionId) -> Option<&SessionSnapshot> {
            self.snapshots.get(&session_id)
        }

        fn works_now(&self, session_id: SessionId) -> Option<bool> {
            Some(self.working.contains(&session_id))
        }

        fn move_wakes(&self, session_id: SessionId, turn_id: TurnId) -> bool {
            self.moves.contains(&(session_id, turn_id))
        }

        fn bound(&self) -> usize {
            self.snapshots.len()
        }
    }

    impl WorkTree<Agent> for Tree {
        fn watches_live(&self, session_id: SessionId, recipient: Agent) -> Option<bool> {
            Some(
                self.watches
                    .get(&session_id)
                    .is_some_and(|live| live.iter().any(|(_, owners)| owners.contains(&recipient))),
            )
        }

        fn held(&self, session_id: SessionId) -> Option<&HeldWork<Agent>> {
            self.works.get(&session_id)
        }

        fn held_mut(&mut self, session_id: SessionId) -> Option<&mut HeldWork<Agent>> {
            self.snapshots
                .contains_key(&session_id)
                .then(|| self.works.entry(session_id).or_default())
        }

        fn recipient_held(&self, recipient: Agent) -> bool {
            !self.departed.contains(&recipient)
        }

        fn opened_by(&self, _: SessionId, turn: &Turn) -> Option<Agent> {
            self.openers.get(&turn.id).copied()
        }
    }

    impl Tree {
        /// Whether more is owed of any Agent's work in `session_id`.
        fn owes(&self, session_id: SessionId) -> bool {
            owes_more(self, session_id, &[ASKER, OTHER])
        }

        /// A Session of its own, beneath `parent` where there is one.
        fn session(&mut self, parent: Option<SessionId>) -> SessionId {
            let snapshot = persisted(&std::env::temp_dir(), parent).snapshot;
            let session_id = snapshot.session.id;
            self.snapshots.insert(session_id, snapshot);
            session_id
        }

        fn push_turn(&mut self, session_id: SessionId, asked: bool) -> TurnId {
            let mut turn = Turn::unprompted(None);
            turn.prompt_id = asked.then(PromptId::new);
            let turn_id = turn.id;
            self.snapshots
                .get_mut(&session_id)
                .unwrap()
                .turns
                .push(turn);
            self.working.insert(session_id);
            turn_id
        }

        /// A Turn `agent` asked for in `session_id`, begun and held as its
        /// work, answering it and what its beginning raised.
        fn push_turn_by(
            &mut self,
            session_id: SessionId,
            agent: Agent,
        ) -> (TurnId, Vec<Followed<Agent>>) {
            let turn_id = self.push_turn(session_id, true);
            self.openers.insert(turn_id, agent);
            hold_work(
                self.works_mut(session_id).unwrap(),
                Work::working(agent, turn_id),
            );
            let owed = turn_began(self, session_id, turn_id, None);
            (turn_id, owed)
        }

        /// A Turn `agent` asked for in `session_id`, begun and held as its
        /// work, as each kind of Report says what sets work going.
        fn asks(&mut self, session_id: SessionId, agent: Agent) -> TurnId {
            let turn_id = self.push_turn(session_id, true);
            self.openers.insert(turn_id, agent);
            hold_work(
                self.works_mut(session_id).unwrap(),
                Work::working(agent, turn_id),
            );
            let owed = turn_began(self, session_id, turn_id, None);
            assert_eq!(owed, [], "a Turn of its own tells it nothing");
            turn_id
        }

        /// A Turn begun in `session_id` that nothing asked for, answering
        /// what its beginning raised.
        fn continues(&mut self, session_id: SessionId) -> (TurnId, Vec<Followed<Agent>>) {
            let turn_id = self.push_turn(session_id, false);
            (turn_id, turn_began(self, session_id, turn_id, None))
        }

        /// Settles `turn_id`, answering what its settling raised.
        fn settles(&mut self, session_id: SessionId, turn_id: TurnId) -> Vec<Followed<Agent>> {
            let snapshot = self.snapshots.get_mut(&session_id).unwrap();
            let turn = snapshot
                .turns
                .iter_mut()
                .find(|turn| turn.id == turn_id)
                .unwrap();
            turn.status = TurnStatus::Completed;
            self.working.remove(&session_id);
            let mut owed = turns_settled(self, session_id, &[turn_id], None);
            owed.extend(let_go_of_settled_branches(self, session_id));
            owed
        }

        /// Has the Agent of `session_id` leave the Watch `watch` running.
        fn watches(&mut self, session_id: SessionId, watch: &'static str) {
            let active = self.snapshots[&session_id]
                .turns
                .iter()
                .find(|turn| turn.status == TurnStatus::Active)
                .map(|turn| turn.id);
            let owners = watch_started(self, session_id, active, None);
            self.watches
                .entry(session_id)
                .or_default()
                .push((watch, owners));
        }

        /// Has `watch` end as `end`, `stopped_by` those stopping it,
        /// answering what its ending raised.
        fn ends(
            &mut self,
            session_id: SessionId,
            watch: &str,
            end: WatchEnd,
            stopped_by: &[Agent],
        ) -> Vec<Followed<Agent>> {
            self.watches
                .get_mut(&session_id)
                .unwrap()
                .retain(|(live, _)| *live != watch);
            watch_ended(self, session_id, end, stopped_by)
        }

        /// Has the Turn `turn_id` of `session_id` set a Subagent working in
        /// a Session of its own, by a row, answering that Session.
        fn delegates(&mut self, session_id: SessionId, turn_id: TurnId) -> SessionId {
            let subagent = self.session(Some(session_id));
            self.snapshots
                .get_mut(&session_id)
                .unwrap()
                .activities
                .push(opening_brokered_subagent_row(
                    turn_id,
                    "Researcher".to_owned(),
                    "Survey the seams".to_owned(),
                    subagent,
                    None,
                ));
            self.working.insert(subagent);
            subagent
        }

        /// Settles the row of `session_id` leading into `subagent`, answering
        /// what its settling raised.
        fn subagent_settles(
            &mut self,
            session_id: SessionId,
            subagent: SessionId,
        ) -> Vec<Followed<Agent>> {
            self.working.remove(&subagent);
            for activity in &mut self.snapshots.get_mut(&session_id).unwrap().activities {
                if let Activity::Subagent {
                    session_id: row,
                    status,
                    ..
                } = activity
                    && *row == subagent
                {
                    *status = ActivityStatus::Completed;
                }
            }
            let_go_of_settled_branches(self, subagent)
        }
    }

    fn settled(recipient: Agent, session_id: SessionId, turn_id: TurnId) -> Followed<Agent> {
        Followed::Settled {
            recipient,
            session_id,
            turn_id,
        }
    }

    fn ended(recipient: Agent, session_id: SessionId, within: bool) -> Followed<Agent> {
        Followed::Ended {
            recipient,
            session_id,
            ending: if within {
                WorkEnding::WatchesSettledWithinAnotherTurn
            } else {
                WorkEnding::WatchesWokeNoOne
            },
        }
    }

    const ASKER: Agent = 1;
    const OTHER: Agent = 2;

    #[test]
    fn a_continuation_a_watch_wakes_is_the_work_of_whoever_its_turn_was() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        tree.watches(session, "cargo test");
        assert_eq!(tree.settles(session, turn), [settled(ASKER, session, turn)]);
        assert!(tree.owes(session), "the Watch runs on");

        assert_eq!(tree.ends(session, "cargo test", WatchEnd::Woke, &[]), []);
        assert!(tree.owes(session), "the wake is yet to come");
        let (continuation, owed) = tree.continues(session);
        assert_eq!(owed, []);
        assert_eq!(
            tree.settles(session, continuation),
            [settled(ASKER, session, continuation)]
        );
        assert!(!tree.owes(session), "and nothing more is owed");
    }

    #[test]
    fn a_continuation_its_subagents_settling_wakes_is_reported_and_carries_the_work_on() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        let subagent = tree.delegates(session, turn);
        assert_eq!(tree.settles(session, turn), [settled(ASKER, session, turn)]);
        assert_eq!(
            subagents_live(&tree, session, ASKER, None),
            Some(true),
            "its Subagent works on"
        );

        tree.subagent_settles(session, subagent);
        assert!(tree.owes(session), "the Continuation it wakes is to come");
        let (continuation, _) = tree.continues(session);
        tree.watches(session, "tail -f deploy.log");
        assert_eq!(
            tree.settles(session, continuation),
            [settled(ASKER, session, continuation)]
        );
        assert!(
            tree.owes(session),
            "the Watch the Continuation left runs on as the same work"
        );
        assert_eq!(
            tree.ends(session, "tail -f deploy.log", WatchEnd::Silent, &[]),
            [ended(ASKER, session, false)]
        );
        assert!(!tree.owes(session));
    }

    #[test]
    fn watches_ending_waking_no_one_are_told_once_and_not_to_the_one_that_stopped_them() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        tree.watches(session, "cargo build");
        tree.watches(session, "cargo test");
        tree.settles(session, turn);
        assert_eq!(
            tree.ends(session, "cargo build", WatchEnd::Silent, &[]),
            [],
            "one runs on"
        );
        assert_eq!(
            tree.ends(session, "cargo test", WatchEnd::Silent, &[]),
            [ended(ASKER, session, false)]
        );
        assert!(!tree.owes(session));

        let turn = tree.asks(session, ASKER);
        tree.watches(session, "cargo build");
        tree.settles(session, turn);
        assert_eq!(
            tree.ends(session, "cargo build", WatchEnd::Silent, &[ASKER]),
            [],
            "its own stop ended them"
        );
        assert!(!tree.owes(session));

        let turn = tree.asks(session, ASKER);
        tree.watches(session, "cargo build");
        tree.settles(session, turn);
        tree.watches.clear();
        assert_eq!(
            watch_ended(&mut tree, session, WatchEnd::Lost, &[]),
            [ended(ASKER, session, false)],
            "lost with their Provider process"
        );
    }

    #[test]
    fn a_watch_belongs_to_the_turn_it_started_in_across_a_later_turn_of_another() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let first = tree.asks(session, ASKER);
        tree.watches(session, "npm run dev");
        tree.settles(session, first);

        // Another Agent takes the Session up while the Watch runs on: its
        // Turn is its own, and the Watch stays the first Agent's.
        let second = tree.asks(session, OTHER);
        tree.watches(session, "cargo test");
        assert_eq!(
            tree.settles(session, second),
            [settled(OTHER, session, second)]
        );
        assert_eq!(tree.watches_live(session, ASKER), Some(true));

        // A Continuation begun while both are live is each one's.
        let (continuation, owed) = tree.continues(session);
        assert_eq!(owed, []);
        let mut owed = tree.settles(session, continuation);
        owed.sort_by_key(|owed| match owed {
            Followed::Settled { recipient, .. } | Followed::Ended { recipient, .. } => *recipient,
        });
        assert_eq!(
            owed,
            [
                settled(ASKER, session, continuation),
                settled(OTHER, session, continuation)
            ]
        );
    }

    #[test]
    fn a_turn_the_same_agent_asks_for_carries_its_watches_on() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let first = tree.asks(session, ASKER);
        tree.watches(session, "cargo test");
        tree.settles(session, first);

        let second = tree.asks(session, ASKER);
        assert_eq!(
            tree.ends(session, "cargo test", WatchEnd::Silent, &[]),
            [],
            "settling within a Turn of its own work tells it nothing"
        );
        tree.settles(session, second);
        assert!(!tree.owes(session));
    }

    #[test]
    fn a_watch_heard_of_once_its_turn_settled_is_that_turns() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        tree.settles(session, turn);
        assert!(!tree.owes(session));

        tree.watches(session, "cargo test");
        assert!(tree.owes(session));
        assert_eq!(
            tree.ends(session, "cargo test", WatchEnd::Silent, &[]),
            [ended(ASKER, session, false)]
        );
    }

    /// Has `session_id` begin and settle, in one step, a Continuation only
    /// to hold the row of a Subagent its Agent set working then, answering
    /// that Subagent's Session.
    fn delegates_after_settling(tree: &mut Tree, session_id: SessionId) -> SessionId {
        let mut holding = Turn::unprompted(None);
        holding.status = TurnStatus::Completed;
        holding.started_at = Some(SessionTimestamp(7));
        holding.settled_at = Some(SessionTimestamp(7));
        let holding_id = holding.id;
        tree.snapshots
            .get_mut(&session_id)
            .unwrap()
            .turns
            .push(holding);
        let subagent = tree.delegates(session_id, holding_id);
        assert_eq!(turn_began(tree, session_id, holding_id, None), []);
        assert_eq!(turns_settled(tree, session_id, &[holding_id], None), []);
        subagent
    }

    #[test]
    fn a_watch_heard_of_once_a_continuation_of_the_work_settled_is_that_continuations() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        tree.watches(session, "cargo build");
        tree.settles(session, turn);
        tree.ends(session, "cargo build", WatchEnd::Woke, &[]);
        let (continuation, _) = tree.continues(session);
        assert_eq!(
            tree.settles(session, continuation),
            [settled(ASKER, session, continuation)]
        );
        assert!(!tree.owes(session));

        // Its Provider tells of a Watch the Continuation started only now.
        tree.watches(session, "cargo test");
        assert!(tree.owes(session), "the Watch is the work's");
        assert_eq!(
            tree.ends(session, "cargo test", WatchEnd::Silent, &[]),
            [ended(ASKER, session, false)]
        );
    }

    #[test]
    fn the_subagents_a_turn_still_working_set_working_are_its_works() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        let subagent = tree.delegates(session, turn);
        assert_eq!(subagents_working_for(&tree, session, ASKER), [subagent]);
        assert_eq!(subagents_working_for(&tree, session, OTHER), []);
    }

    #[test]
    fn a_subagent_set_working_once_the_turn_settled_carries_the_work_on() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        assert_eq!(tree.settles(session, turn), [settled(ASKER, session, turn)]);
        assert!(!tree.owes(session));

        let subagent = delegates_after_settling(&mut tree, session);
        assert!(tree.owes(session), "the Subagent works on the work");
        assert_eq!(subagents_working_for(&tree, session, ASKER), [subagent]);
        tree.subagent_settles(session, subagent);
        assert!(tree.owes(session), "the Continuation it wakes is to come");
        let (continuation, _) = tree.continues(session);
        assert_eq!(
            tree.settles(session, continuation),
            [settled(ASKER, session, continuation)]
        );
        assert!(!tree.owes(session));
    }

    #[test]
    fn a_turn_someone_else_began_ends_what_the_last_one_could_still_be_owed() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        tree.settles(session, turn);
        let other = tree.asks(session, OTHER);
        tree.settles(session, other);

        tree.watches(session, "cargo test");
        assert_eq!(tree.watches_live(session, ASKER), Some(false));
        assert_eq!(tree.watches_live(session, OTHER), Some(true));
    }

    #[test]
    fn the_continuation_a_move_wakes_is_the_work_of_the_turn_that_asked_for_it() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        tree.moves.insert((session, turn));
        tree.settles(session, turn);
        assert!(tree.owes(session), "the Move is yet to wake it");

        let (continuation, _) = tree.continues(session);
        tree.moves.clear();
        assert_eq!(
            tree.settles(session, continuation),
            [settled(ASKER, session, continuation)]
        );
        assert!(!tree.owes(session));

        // A Move given up on leaves nothing to come.
        let turn = tree.asks(session, ASKER);
        tree.moves.insert((session, turn));
        tree.settles(session, turn);
        tree.moves.clear();
        assert!(!tree.owes(session));
        let_go_of_moves_given_up(&mut tree, session);
        assert_eq!(tree.works(session), []);
    }

    fn ending(recipient: Agent, session_id: SessionId, ending: WorkEnding) -> Followed<Agent> {
        Followed::Ended {
            recipient,
            session_id,
            ending,
        }
    }

    #[test]
    fn subagents_whose_reports_wake_no_continuation_end_the_work_as_they_were_taken() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        let subagent = tree.delegates(session, turn);
        tree.settles(session, turn);
        tree.subagent_settles(session, subagent);
        assert_eq!(
            reports_woke_no_continuation(&mut tree, session),
            [ending(ASKER, session, WorkEnding::SubagentsWakeNoOne)],
            "with no Turn open, nothing running wakes the Agent"
        );
        assert!(!tree.owes(session));

        let turn = tree.asks(session, ASKER);
        let subagent = tree.delegates(session, turn);
        tree.settles(session, turn);
        let other = tree.asks(session, OTHER);
        assert_eq!(
            tree.subagent_settles(session, subagent),
            [ending(
                ASKER,
                session,
                WorkEnding::SubagentsReportedWithinAnotherTurn
            )],
            "a Turn of another's open there takes what they had to say"
        );
        assert_eq!(reports_woke_no_continuation(&mut tree, session), []);
        tree.settles(session, other);

        let turn = tree.asks(session, ASKER);
        let subagent = tree.delegates(session, turn);
        tree.settles(session, turn);
        tree.subagent_settles(session, subagent);
        let (_, owed) = tree.push_turn_by(session, OTHER);
        assert_eq!(
            owed,
            [ending(
                ASKER,
                session,
                WorkEnding::SubagentsReportedWithinAnotherTurn
            )],
            "and so does one of another's that begins after they settled"
        );
    }

    #[test]
    fn a_move_that_will_not_wake_the_agent_ends_the_work_once() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        tree.moves.insert((session, turn));
        tree.settles(session, turn);
        tree.moves.clear();
        assert_eq!(
            let_go_of_moves_given_up(&mut tree, session),
            [ending(ASKER, session, WorkEnding::MoveWakesNoOne)]
        );
        assert_eq!(let_go_of_moves_given_up(&mut tree, session), []);

        let turn = tree.asks(session, ASKER);
        tree.moves.insert((session, turn));
        tree.settles(session, turn);
        let (_, owed) = tree.push_turn_by(session, OTHER);
        assert_eq!(
            owed,
            [ending(
                ASKER,
                session,
                WorkEnding::MoveTakenWithinAnotherTurn
            )],
            "another's Turn takes the Move's note up in its place"
        );
    }

    #[test]
    fn a_continuation_begun_only_to_hold_a_row_is_no_ones_work() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        tree.watches(session, "cargo test");
        tree.settles(session, turn);

        let mut holding = Turn::unprompted(None);
        holding.status = TurnStatus::Completed;
        holding.started_at = Some(SessionTimestamp(7));
        holding.settled_at = Some(SessionTimestamp(7));
        let holding_id = holding.id;
        let snapshot = tree.snapshots.get_mut(&session).unwrap();
        snapshot.turns.push(holding);
        snapshot.activities.push(opening_brokered_subagent_row(
            holding_id,
            "Researcher".to_owned(),
            "Survey the seams".to_owned(),
            SessionId::new(),
            None,
        ));
        assert_eq!(turn_began(&mut tree, session, holding_id, None), []);
        assert_eq!(
            turns_settled(&mut tree, session, &[holding_id], None),
            [],
            "the row's Continuation is reported to no one"
        );
        assert!(tree.owes(session), "and the Watch is followed still");
    }

    #[test]
    fn a_subagents_own_turns_are_not_owed_to_an_agent_owed_only_its_own_session() {
        let mut tree = Tree::default();
        let session = tree.session(None);
        let turn = tree.asks(session, ASKER);
        let subagent = tree.delegates(session, turn);
        let (continuation, _) = tree.continues(subagent);
        assert_eq!(tree.settles(subagent, continuation), []);
        tree.watches(subagent, "cargo test");
        assert_eq!(tree.watches_live(subagent, ASKER), Some(false));
    }
}

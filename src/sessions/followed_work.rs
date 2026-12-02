//! The work an Agent set going, followed for the Reports it is owed of it
//! until all of it has settled (CONTEXT.md: Sidekick Report, Subagent Report).
//!
//! An Agent that sets work going in a Session is owed Reports of a Turn of
//! that work as it settles, and — past its settling — of what that Turn left
//! going: the Subagents it set working, while any works on, and the Watches
//! it left running, for as long as one is live. A Continuation begun in the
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
//! delegated to (see `brokered`). Each says what sets work going in the first
//! place — a Prompt a Sidekick sent or an Answer it gave, a Delegation — and
//! holds that Turn here as at work ([`Work::working`]); each puts what it is
//! owed in its own words. A Sidekick is owed its whole branch, the Turns of
//! the Subagents its Turn set working included, while a delegating Agent is
//! owed only its Subagent's own Session's (see [`WorkTree::follows_branch`]).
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

use super::brokered::delegating_session;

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

/// What the rule needs to know of the Sessions of one Server to follow the
/// work recipients `R` set going in them, and where it holds that work.
pub(super) trait WorkTree<R> {
    /// What the Session `session_id` holds, as far as it is known here: its
    /// Turns and who opened each, its Prompts, its rows into Subagents.
    fn snapshot(&self, session_id: SessionId) -> Option<&SessionSnapshot>;
    /// Whether anything in the subtree of `session_id` works now: `None`
    /// where that is not known, which never counts as its having settled.
    fn works_now(&self, session_id: SessionId) -> Option<bool>;
    /// Whether a Watch the work of `recipient` left running in `session_id`
    /// is live now: `None` where that is not known, which never counts as
    /// their having ended.
    fn watches_live(&self, session_id: SessionId, recipient: R) -> Option<bool>;
    /// The work recipients set going in `session_id`.
    fn works(&self, session_id: SessionId) -> &[Work<R>];
    fn works_mut(&mut self, session_id: SessionId) -> Option<&mut Vec<Work<R>>>;
    /// Whether `recipient`'s own Session is held still: nothing is owed one
    /// that is not, there being no Agent left to tell.
    fn recipient_held(&self, recipient: R) -> bool;
    /// The recipient whose act opened `turn` of `session_id` — the Prompt
    /// or Delegation it began for — where one did.
    fn opened_by(&self, session_id: SessionId, turn: &Turn) -> Option<R>;
    /// Whether a recipient is owed its whole branch — the work of each
    /// Subagent a Turn of its set working, as well as that Turn's own
    /// Session's — or only what happens in the Session the work is held in.
    fn follows_branch(&self) -> bool;
    /// How many Sessions there are: no line of delegations is longer, so
    /// every walk through them stops within it.
    fn bound(&self) -> usize;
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
    /// The Watches the recipient's work left running in `session_id` ended
    /// with no Continuation of the recipient's to come of them: the last
    /// settling within a Turn someone else began, where
    /// `within_another_turn`, and waking no one otherwise.
    WatchesEnded {
        recipient: R,
        session_id: SessionId,
        within_another_turn: bool,
    },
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
pub(super) fn turns_settled<R: Copy + Eq>(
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
        moved.push((work, [delegated, delegates, watching]));
    }
    if let Some(works) = tree.works_mut(session_id) {
        for (work, next) in moved {
            works.retain(|held| *held != work);
            for stage in next.into_iter().flatten() {
                hold_work(
                    works,
                    Work {
                        recipient: work.recipient,
                        stage,
                    },
                );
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
pub(super) fn watch_started<R: Copy + Eq>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
    active: Option<TurnId>,
    at: Option<SessionTimestamp>,
) -> Vec<R> {
    let mut owners = Vec::new();
    let found = match active {
        Some(turn_id) => recipients_concerned(tree, session_id, turn_id, at),
        None => tree
            .snapshot(session_id)
            .and_then(|snapshot| snapshot.turns.last())
            .and_then(|turn| tree.opened_by(session_id, turn))
            .filter(|recipient| tree.recipient_held(*recipient))
            .into_iter()
            .collect(),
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

/// Has `recipient` follow the Watches its work left running in `session_id`,
/// one of them being live: a wake the last to settle had yet to bring is
/// followed with them.
pub(super) fn follow_watches<R: Copy + Eq>(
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
fn is_work_of<R: Copy + Eq>(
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
pub(super) fn turn_began<R: Copy + Eq>(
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
    if holds_only_rows(snapshot, turn) {
        return Vec::new();
    }
    let continuation = is_continuation(snapshot, turn);
    let delegating = tree
        .works(session_id)
        .iter()
        .filter(|work| work.stage == Stage::FollowingSubagents)
        .copied()
        .collect::<Vec<_>>();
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
    let mut owed = Vec::new();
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
            owed.push(Followed::WatchesEnded {
                recipient: work.recipient,
                session_id,
                within_another_turn: true,
            });
        }
        // Watches not known to be live are followed on through the Turn
        // that took them up, where one did, and no further otherwise.
        if live != Some(true) {
            works.retain(|held| *held != work);
        }
    }
    owed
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
pub(super) fn watch_ended<R: Copy + Eq>(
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
            owed.push(Followed::WatchesEnded {
                recipient: work.recipient,
                session_id,
                within_another_turn: active.is_some(),
            });
        }
    }
    owed
}

/// Lets go of the Watches each recipient's work left running in
/// `session_id` that are known to have ended, answering what each recipient
/// is owed the telling of: for a tree read whole at one moment, where no
/// Watch's ending is heard of as it happens.
pub(super) fn let_go_of_ended_watches<R: Copy + Eq>(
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
            owed.push(Followed::WatchesEnded {
                recipient: work.recipient,
                session_id,
                within_another_turn: false,
            });
        }
    }
    owed
}

/// Whether a Subagent the settled Turns of `recipient`'s work set working
/// in `session_id` worked on at the moment `at` — now, where `None`: `None`
/// where it may have, not being known. Of a moment past, each row says
/// first, by when it set its Subagent working and how long that worked.
pub(super) fn subagents_live<R: Copy + Eq>(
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

/// Whether every Subagent the Turn `turn_id` of `session_id` set working is
/// known to have settled by the moment `at`, each by how long its row says
/// it worked: never known of now, where `at` is `None`, which the Sessions'
/// own liveness says instead.
fn subagents_settled_by<R>(
    tree: &impl WorkTree<R>,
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
fn subagent_worked_at<R>(
    tree: &impl WorkTree<R>,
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

/// Lets go of the Subagents each recipient's settled Turns set working in
/// `session_id` that are known to have settled whole with no Continuation
/// begun since, answering each recipient that followed them: for a tree
/// read whole at one moment, which says of no Continuation yet to begin.
pub(super) fn let_go_of_settled_subagents<R: Copy + Eq>(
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
/// Subagents had to say, so no Continuation they wake is followed for.
pub(super) fn let_go_of_settled_branches<R: Copy + Eq>(
    tree: &mut impl WorkTree<R>,
    session_id: SessionId,
) {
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
        let taken = tree.snapshot(holder).is_some_and(|snapshot| {
            snapshot
                .turns
                .iter()
                .any(|turn| turn.status == TurnStatus::Active)
        });
        if !taken {
            continue;
        }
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
    }
}

/// `session_id` and every Session above it, nearest first.
fn lineage<R>(tree: &impl WorkTree<R>, session_id: SessionId) -> Vec<SessionId> {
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
pub(super) fn recipients_concerned<R: Copy + Eq>(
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
                Stage::FollowingSubagents | Stage::Watching | Stage::Woken => false,
            };
            (concerns && tree.recipient_held(work.recipient)).then_some(work.recipient)
        }));
        if !tree.follows_branch() {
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
fn delegation_of<R>(
    tree: &impl WorkTree<R>,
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
fn branch_works_on<R>(
    tree: &impl WorkTree<R>,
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

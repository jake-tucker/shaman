//! Sidekick Reports owed, and raised (CONTEXT.md: Sidekick Report).
//!
//! A Sidekick is owed Reports of the work it sets going, piece by piece, and
//! of nothing else. Each piece is held against the Session it went to, as
//! what the Sidekick contributed there:
//!
//! - a Prompt it sent — the first of a Session it began among them — owed
//!   from the moment it is admitted, in the same step that admits it, until a
//!   Turn takes it: a Turn begun for it, or the working Turn its Provider took
//!   it into as a steer, or the next Turn a steer its working Turn never took
//!   begins once that Turn completes. One no Turn takes — withdrawn, a steer
//!   among them given back as the Turn it was meant for failed or was
//!   interrupted (ADR 0087) — set nothing going and is owed nothing more;
//! - the Turn that takes such a Prompt, or the Turn an Answer it gave went on
//!   in — owed once that Answer is delivered, in the same step that records
//!   it, so an Answer that never reached the Agent is owed nothing — which is
//!   reported when it settles. An Answer given in a Session standing beneath
//!   the Sidekick's own — its own tree — owes nothing here: the Subagent
//!   Reports of the work it delegated already tell it of that Turn;
//! - and, past that Turn's settling, the branch it set going: the Subagents
//!   it set working and the Watches that work left running — each a
//!   Sidekick's where it started while a Turn of the Sidekick's worked in its
//!   Session, or a Subagent such a Turn had set working did — and the
//!   Continuations they wake, followed as `followed_work` follows the work
//!   any Agent set going, the Sidekick being owed its whole branch.
//!
//! A Continuation begun in the Session of such a Turn while a Subagent it set
//! working works on — or the first begun once the last has settled, with no
//! Turn of anyone else's between — is the Sidekick's likewise. No ending is
//! told of those: where no Continuation comes, nothing more does.
//!
//! A Subagent's work belongs to whichever Turn most recently set it working:
//! the one that spawned it, or a later one — of any Session above it — that
//! resumed it. So what a Subagent comes to owe is told to the Sidekick whose
//! Turn that is, followed up through each such delegation, never through a
//! delegation since superseded. Nothing is owed a Sidekick whose own Session
//! is no longer held.
//!
//! While a Turn of the Sidekick's is working, or its branch works on, each
//! Questionnaire or Approval it — or a Subagent beneath it — comes to owe is
//! reported once. A Turn the user, or anyone else, begins in the same Session
//! is no work of the Sidekick's, so it tells the Sidekick nothing, whatever
//! else it set going there. Reading, listing, interrupting, settling or
//! unsettling a Session sets nothing going.
//!
//! The rule is written once, over what it needs to know of a Server's
//! Sessions and where it holds the work owed in them (see [`SidekickTree`]),
//! and fed from two places: this Server's own Sessions, followed live
//! through the store's commits (see
//! [`SessionStoreState::follow_sidekick_reports`]), and a Remote's, replayed
//! from a reading of it in the order the Remote stamped what happened there
//! (see `remote_reports`).
//!
//! All of it is held in memory beside the Session: lost with everything else
//! held when Shaman stops, so a Turn a restart settles tells no one; gone with
//! the Session when it is deleted; and dropped when the Sidekick's own
//! Session is. A Report names the top-level Session it is about, and the
//! Subagent's Session where what it tells of happened in one.
//!
//! A Sidekick is told besides of each Questionnaire asked anywhere beneath a
//! brokered Subagent it delegated to, once, as it is asked, in a Subagent
//! Report's voice (see [`SubagentQuestionnaire`]): an Answer is input it may
//! give, and its own Subagents are its own work. No other delegating Agent is
//! told of an Intervention, and no Sidekick of an Approval.
//!
//! Nothing here reaches a Transcript: a Report stands in none.

use crate::protocol::{
    Activity, ActivityId, ApprovalOutcome, Outlook, PromptId, PromptStatus, QuestionnaireId,
    QuestionnaireOutcome, SessionChange, SessionId, SessionReference, SessionSnapshot,
    SessionTimestamp, Turn, TurnId, TurnStatus,
};
use crate::provider::{
    SidekickIntervention, SidekickReport, SidekickReportSubject, SidekickTurnOutcome,
    SubagentQuestionnaire, WorkEnding,
};
use crate::session_projection::agent_reading;

use super::{
    SessionStoreState,
    brokered::turn_failure,
    followed_work::{
        Followed, HeldWork, Recipient, SessionTree, WatchEnd, Work, WorkTree, follow_watches,
        hold_work, is_continuation, let_go_of_settled_branches, recipients_concerned,
        started_within, subagents_live, turn_began, turns_settled, watch_ended,
    },
};

/// One piece of work a Sidekick set going in a Session, of which it is owed
/// Reports for as long as it lasts: the Sidekick is its recipient, by its own
/// Session.
pub(super) type SidekickWork = Work<SessionId>;

/// A Prompt a Sidekick sent a Session, which no Turn has taken yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SentPrompt {
    /// The Sidekick's own Session.
    pub(super) sidekick: SessionId,
    pub(super) prompt_id: PromptId,
}

impl SentPrompt {
    /// The Prompt `prompt_id`, which the Sidekick of `sidekick` sent.
    pub(super) fn new(sidekick: SessionId, prompt_id: PromptId) -> Self {
        Self {
            sidekick,
            prompt_id,
        }
    }
}

/// What the rule needs to know of the Sessions of one Server to follow the
/// work Sidekicks set going in them, and where it holds that work: the work
/// every recipient's is followed as, and the Prompts Sidekicks sent that no
/// Turn has taken yet.
pub(super) trait SidekickTree: WorkTree<SessionId> {
    /// The Prompts Sidekicks sent `session_id` that no Turn has taken yet.
    fn sent(&self, session_id: SessionId) -> &[SentPrompt];
    fn sent_mut(&mut self, session_id: SessionId) -> Option<&mut Vec<SentPrompt>>;
}

/// One thing a Sidekick is owed a Report of, as the rule raises it, for
/// whoever holds the Sessions to put in words.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Owed {
    /// The Turn `turn_id` of `session_id`, the Sidekick's work, settled.
    Settled {
        sidekick: SessionId,
        session_id: SessionId,
        turn_id: TurnId,
    },
    /// `session_id` asked `intervention`, as its Activity `activity_id`, in
    /// work the Sidekick set going.
    Asked {
        sidekick: SessionId,
        session_id: SessionId,
        activity_id: ActivityId,
        intervention: SidekickIntervention,
    },
    /// What the Sidekick's work left going in `session_id` ended as
    /// `ending` says, with no Continuation of the Sidekick's to come of it.
    WorkEnded {
        sidekick: SessionId,
        session_id: SessionId,
        ending: WorkEnding,
    },
}

impl Owed {
    /// The Sidekick it is owed.
    pub(crate) fn sidekick(self) -> SessionId {
        match self {
            Self::Settled { sidekick, .. }
            | Self::Asked { sidekick, .. }
            | Self::WorkEnded { sidekick, .. } => sidekick,
        }
    }

    /// What the rule following the Sidekicks' work raised, as owed.
    pub(super) fn all(followed: Vec<Followed<SessionId>>) -> impl Iterator<Item = Self> {
        followed.into_iter().map(Self::from)
    }
}

impl From<Followed<SessionId>> for Owed {
    fn from(followed: Followed<SessionId>) -> Self {
        match followed {
            Followed::Settled {
                recipient,
                session_id,
                turn_id,
            } => Self::Settled {
                sidekick: recipient,
                session_id,
                turn_id,
            },
            Followed::Ended {
                recipient,
                session_id,
                ending,
            } => Self::WorkEnded {
                sidekick: recipient,
                session_id,
                ending,
            },
        }
    }
}

/// Moves the Prompt `prompt_id` a Sidekick sent `session_id` on to the Turn
/// `turn_id`, which took it: a Turn begun for it, or the working Turn its
/// Agent took it into as a steer. Nothing else moves a Prompt on.
pub(super) fn take_prompt(
    tree: &mut impl SidekickTree,
    session_id: SessionId,
    prompt_id: PromptId,
    turn_id: TurnId,
) {
    let Some(sent) = tree.sent_mut(session_id) else {
        return;
    };
    let taken = sent
        .iter()
        .filter(|sent| sent.prompt_id == prompt_id)
        .copied()
        .collect::<Vec<_>>();
    sent.retain(|sent| sent.prompt_id != prompt_id);
    let Some(works) = tree.works_mut(session_id) else {
        return;
    };
    for sent in taken {
        hold_work(works, SidekickWork::working(sent.sidekick, turn_id));
    }
}

/// Holds the Turn `turn_id` of `session_id` as the Sidekick of `sidekick`'s
/// work, an Answer it gave having been delivered to the Agent there — unless
/// its own Session has gone meanwhile, leaving no one to tell.
pub(super) fn answer_delivered(
    tree: &mut impl SidekickTree,
    session_id: SessionId,
    sidekick: SessionId,
    turn_id: TurnId,
) {
    if !tree.recipient_held(sidekick) {
        return;
    }
    if let Some(works) = tree.works_mut(session_id) {
        hold_work(works, SidekickWork::working(sidekick, turn_id));
    }
}

/// Lets go of each Prompt a Sidekick sent `session_id` that no longer waits
/// for a Turn, none having taken it (see [`take_prompt`]): withdrawn or
/// failed. It set nothing going, so there is nothing to tell.
pub(super) fn let_go_of_untaken_prompts(tree: &mut impl SidekickTree, session_id: SessionId) {
    let Some(snapshot) = tree.snapshot(session_id) else {
        return;
    };
    let untaken =
        tree.sent(session_id)
            .iter()
            .filter(|sent| {
                !snapshot.prompts.iter().any(|prompt| {
                    prompt.id == sent.prompt_id && prompt.status == PromptStatus::Pending
                })
            })
            .copied()
            .collect::<Vec<_>>();
    if let Some(sent) = tree.sent_mut(session_id) {
        sent.retain(|sent| !untaken.contains(sent));
    }
}

/// What each Sidekick whose work it concerns is owed of `intervention`,
/// asked in Turn `turn_id` of `session_id` as its Activity `activity_id`, at
/// the moment `at` — now, where `None`: one each, where it was asked in a
/// Turn of the Sidekick's, or anywhere beneath a Subagent such a Turn had set
/// working at that moment, while that Turn works or its branch works on.
pub(super) fn intervention_asked(
    tree: &impl SidekickTree,
    session_id: SessionId,
    turn_id: TurnId,
    activity_id: ActivityId,
    intervention: SidekickIntervention,
    at: Option<SessionTimestamp>,
) -> Vec<Owed> {
    let mut owed = Vec::new();
    for sidekick in recipients_concerned(tree, session_id, turn_id, at) {
        let asked = Owed::Asked {
            sidekick,
            session_id,
            activity_id,
            intervention,
        };
        if !owed.contains(&asked) {
            owed.push(asked);
        }
    }
    owed
}

/// The Sidekick whose Prompt began `turn` of the Session `snapshot` holds,
/// where a Sidekick's did.
pub(super) fn prompting_sidekick(snapshot: &SessionSnapshot, turn: &Turn) -> Option<SessionId> {
    let prompt_id = turn.prompt_id?;
    let prompt = snapshot
        .prompts
        .iter()
        .find(|prompt| prompt.id == prompt_id)?;
    prompt.author.as_ref()?.sidekick_session()
}

/// A Sidekick, by its own Session, is owed its whole branch, and no
/// Continuation a Move wakes its work's Agent into, and is told nothing of
/// its Subagents ending with none to come of them (CONTEXT.md: Sidekick
/// Report).
impl Recipient for SessionId {
    const FOLLOWS_BRANCH: bool = true;
    const OWED_MOVES: bool = false;
    const TOLD_SUBAGENTS_ENDED: bool = false;
}

impl WorkTree<SessionId> for SessionStoreState {
    fn watches_live(&self, session_id: SessionId, sidekick: SessionId) -> Option<bool> {
        Some(self.sessions.get(&session_id).is_some_and(|record| {
            record.live().is_some_and(|live| {
                live.watches
                    .values()
                    .any(|watch| watch.sidekicks.follows(sidekick))
            })
        }))
    }

    fn held(&self, session_id: SessionId) -> Option<&HeldWork<SessionId>> {
        self.sessions
            .get(&session_id)
            .and_then(|record| record.live())
            .map(|live| &live.sidekick_work)
    }

    fn held_mut(&mut self, session_id: SessionId) -> Option<&mut HeldWork<SessionId>> {
        self.sessions
            .get_mut(&session_id)
            .map(|record| &mut record.live_mut().sidekick_work)
    }

    fn recipient_held(&self, sidekick: SessionId) -> bool {
        self.sessions.contains_key(&sidekick)
    }

    fn opened_by(&self, session_id: SessionId, turn: &Turn) -> Option<SessionId> {
        prompting_sidekick(&self.sessions.get(&session_id)?.snapshot, turn)
    }
}

impl SidekickTree for SessionStoreState {
    fn sent(&self, session_id: SessionId) -> &[SentPrompt] {
        self.sessions
            .get(&session_id)
            .and_then(|record| record.live())
            .map_or(&[], |live| &live.sidekick_prompts)
    }

    fn sent_mut(&mut self, session_id: SessionId) -> Option<&mut Vec<SentPrompt>> {
        self.sessions
            .get_mut(&session_id)
            .map(|record| &mut record.live_mut().sidekick_prompts)
    }
}

impl SessionStoreState {
    /// Follows the Sidekicks' work in `session_id` through a commit of
    /// `changes` there: the Prompts it had Turns take, the Answers it
    /// delivered and the Prompts it left untaken, the Turns it began, the
    /// Interventions it asked, and the Turns it settled — reporting each
    /// owed one — and lets go of the branches beneath that have settled. A
    /// Turn in `repaired`, which a restart settled, raises nothing.
    pub(super) fn follow_sidekick_reports(
        &mut self,
        session_id: SessionId,
        changes: &[SessionChange],
        repaired: &[TurnId],
    ) {
        for change in changes {
            if let SessionChange::PromptTaken { prompt_id, taking } = change {
                take_prompt(self, session_id, *prompt_id, taking.turn_id);
            }
        }
        for (sidekick, activity_id) in delivered_answers(changes) {
            // An Answer within the Sidekick's own tree went on in work it
            // delegated, which its Subagent Reports already tell it of.
            if self.stands_beneath(sidekick, session_id) {
                continue;
            }
            let turn_id = SessionTree::snapshot(self, session_id).and_then(|snapshot| {
                snapshot
                    .activities
                    .iter()
                    .find(|activity| activity.id() == activity_id)
                    .and_then(Activity::turn_id)
            });
            if let Some(turn_id) = turn_id {
                answer_delivered(self, session_id, sidekick, turn_id);
            }
        }
        let_go_of_untaken_prompts(self, session_id);
        self.adopt_watches(session_id);
        let mut owed = Vec::new();
        for change in changes {
            if let SessionChange::TurnAdded { turn } = change {
                owed.extend(Owed::all(turn_began::<SessionId>(
                    self, session_id, turn.id, None,
                )));
            }
        }
        self.report_subtree_questionnaires(session_id, changes);
        self.tell_peer_questionnaires(session_id, &asked_questionnaires_summarized(changes));
        for (turn_id, activity_id, intervention) in asked_interventions(changes) {
            owed.extend(intervention_asked(
                self,
                session_id,
                turn_id,
                activity_id,
                intervention,
                None,
            ));
        }
        owed.extend(Owed::all(turns_settled::<SessionId>(
            self,
            session_id,
            &settled_turns(changes, repaired),
            None,
        )));
        owed.extend(Owed::all(let_go_of_settled_branches::<SessionId>(
            self, session_id,
        )));
        for owed in owed {
            if let Some(report) = self.local_report(owed) {
                self.hold_report(owed.sidekick(), report);
            }
        }
    }

    /// Tells the Sidekick heading `session_id`'s tree of each Questionnaire
    /// `changes` newly ask there, where `session_id` is, or stands beneath, a
    /// brokered Subagent that Sidekick delegated to: once each, as it is
    /// asked, naming that Subagent and the Session asking. No other
    /// delegating Agent is told of an Intervention, and no Sidekick of an
    /// Approval, which is the user's alone to decide.
    fn report_subtree_questionnaires(&mut self, session_id: SessionId, changes: &[SessionChange]) {
        let asked = asked_questionnaires(changes);
        if asked.is_empty() {
            return;
        }
        let Some(sidekick_workspace) = self.sidekick_workspace.as_ref() else {
            return;
        };
        let line = self.ancestors(session_id).collect::<Vec<_>>();
        // The top-level Session heads the line, the Subagent directly beneath
        // it next; a line that stops short of a top-level Session is broken.
        let [.., (subagent, subagent_record), (sidekick, sidekick_record)] = line.as_slice() else {
            return;
        };
        if sidekick_record.snapshot.session.parent.is_some()
            || !sidekick_workspace.is_sidekicks(&sidekick_record.snapshot.session)
            || !subagent_record.is_brokered_subagent()
        {
            return;
        }
        let (subagent, sidekick) = (*subagent, *sidekick);
        let name = super::subagents::delegator(&self.sessions, subagent)
            .name
            .unwrap_or_default();
        for questionnaire_id in asked {
            self.hold_report(
                sidekick,
                SubagentQuestionnaire {
                    subagent,
                    name: name.clone(),
                    asking: session_id,
                    questionnaire_id,
                    origin: None,
                    subagent_origin: None,
                },
            );
        }
    }

    /// Makes each Watch live in `session_id` that started while a Turn at
    /// work there worked the work of every Sidekick whose Turn that has
    /// since become — its Prompt taken into it as a steer, or its Answer
    /// delivered in it — as one started after would be.
    fn adopt_watches(&mut self, session_id: SessionId) {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return;
        };
        let Some(live) = record.live.as_deref_mut() else {
            return;
        };
        let mut adopted = Vec::new();
        for work in live.sidekick_work.owed() {
            let Some(turn) = work
                .working_turn()
                .and_then(|turn_id| record.snapshot.turns.iter().find(|turn| turn.id == turn_id))
            else {
                continue;
            };
            for watch in live.watches.values_mut() {
                if started_within(turn, watch.started_at)
                    && !watch.sidekicks.follows(work.recipient)
                {
                    watch.sidekicks.adopt(work.recipient);
                    adopted.push(work.recipient);
                }
            }
        }
        for sidekick in adopted {
            follow_watches(self, session_id, sidekick);
        }
    }

    /// Follows the Sidekicks' work in `session_id` through a Watch of its
    /// ending as `end`, which no commit tells of: reporting to each Sidekick
    /// whose Watches there have all ended, with no Continuation of its own to
    /// come of them, that they did — but for those among `stopped_by`, whose
    /// own interrupt was stopping it.
    pub(super) fn follow_sidekick_watch_end(
        &mut self,
        session_id: SessionId,
        end: WatchEnd,
        stopped_by: &[SessionId],
    ) {
        for owed in Owed::all(watch_ended(self, session_id, end, stopped_by)) {
            if let Some(report) = self.local_report(owed) {
                self.hold_report(owed.sidekick(), report);
            }
        }
    }

    /// Drops every piece of work of a Sidekick whose Session is among
    /// `deleted`, here and at Remotes: there is no Agent left to tell.
    pub(super) fn forget_sidekicks(&mut self, deleted: &[SessionId]) {
        for record in self.sessions.values_mut() {
            let Some(live) = record.live.as_deref_mut() else {
                continue;
            };
            for sidekick in deleted {
                live.sidekick_work.forget(*sidekick);
            }
            live.sidekick_prompts
                .retain(|sent| !deleted.contains(&sent.sidekick));
        }
        self.forget_remote_sidekicks(deleted);
    }

    /// The Report `owed` of this Server's own Sessions is told in.
    fn local_report(&self, owed: Owed) -> Option<SidekickReport> {
        match owed {
            Owed::Settled {
                sidekick,
                session_id,
                turn_id,
            } => {
                let snapshot = SessionTree::snapshot(self, session_id)?;
                let turn = snapshot.turns.iter().find(|turn| turn.id == turn_id)?;
                settled_report(
                    self.subject_of(session_id),
                    snapshot,
                    turn,
                    self.watches_left_by(session_id, sidekick),
                    subagents_live(self, session_id, sidekick, None) == Some(true),
                )
            }
            Owed::WorkEnded {
                session_id, ending, ..
            } => Some(SidekickReport::work_ended(
                self.subject_of(session_id),
                ending,
            )),
            Owed::Asked {
                session_id,
                intervention,
                ..
            } => Some(SidekickReport::intervention_owed(
                self.subject_of(session_id),
                intervention,
            )),
        }
    }

    /// What a Report of something in `session_id` is about: the top-level
    /// Session heading its tree, by that Session's Title, and `session_id`
    /// itself as the Subagent's Session beneath it where it is one.
    fn subject_of(&self, session_id: SessionId) -> SidekickReportSubject {
        let top_level = self.top_level_of(session_id).unwrap_or(session_id);
        SidekickReportSubject {
            session: SessionReference::new(Outlook::Local, top_level),
            title: self
                .sessions
                .get(&top_level)
                .map(|record| record.snapshot.title.clone())
                .unwrap_or_default(),
            subagent: (top_level != session_id).then_some(session_id),
        }
    }
}

/// The Turns `changes` settle that a Report may be owed of: all but those in
/// `repaired`, which a restart settled.
pub(super) fn settled_turns(changes: &[SessionChange], repaired: &[TurnId]) -> Vec<TurnId> {
    changes
        .iter()
        .filter_map(|change| match change {
            SessionChange::TurnAdded { turn } if turn.status.is_terminal() => Some(turn.id),
            SessionChange::TurnStatusChanged {
                turn_id, status, ..
            } if status.is_terminal() => Some(*turn_id),
            _ => None,
        })
        .filter(|turn_id| !repaired.contains(turn_id))
        .collect()
}

/// Each Answer a Sidekick of this Server gave that `changes` record as
/// delivered to the Agent, by the Sidekick and the Questionnaire's Activity.
fn delivered_answers(changes: &[SessionChange]) -> Vec<(SessionId, ActivityId)> {
    changes
        .iter()
        .filter_map(|change| match change {
            SessionChange::QuestionnaireSettled {
                activity_id,
                answer: Some(_),
                author: Some(author),
                ..
            } => author
                .sidekick_session()
                .map(|sidekick| (sidekick, *activity_id)),
            _ => None,
        })
        .collect()
}

/// Each Questionnaire `changes` newly ask, by its own id.
fn asked_questionnaires(changes: &[SessionChange]) -> Vec<QuestionnaireId> {
    changes
        .iter()
        .filter_map(|change| match change {
            SessionChange::ActivityAdded {
                activity:
                    Activity::Questionnaire {
                        questionnaire,
                        outcome: QuestionnaireOutcome::Pending,
                        ..
                    },
            } => Some(questionnaire.id),
            _ => None,
        })
        .collect()
}

/// Each Questionnaire `changes` newly ask, by its Activity, and its first
/// question, in a line, for a reader told of it elsewhere.
fn asked_questionnaires_summarized(
    changes: &[SessionChange],
) -> Vec<(ActivityId, crate::protocol::QuestionnaireId, String)> {
    changes
        .iter()
        .filter_map(|change| match change {
            SessionChange::ActivityAdded {
                activity:
                    Activity::Questionnaire {
                        id,
                        questionnaire,
                        outcome: QuestionnaireOutcome::Pending,
                        ..
                    },
            } => {
                let summary = questionnaire
                    .questions
                    .first()
                    .map(|question| {
                        question
                            .title
                            .clone()
                            .filter(|title| !title.trim().is_empty())
                            .unwrap_or_else(|| question.text.clone())
                    })
                    .and_then(|text| crate::provider::first_line(&text))
                    .unwrap_or_default();
                Some((*id, questionnaire.id, summary))
            }
            _ => None,
        })
        .collect()
}

/// Each Questionnaire or Approval `changes` newly ask, by the Turn it was
/// asked in and its Activity.
fn asked_interventions(
    changes: &[SessionChange],
) -> Vec<(TurnId, ActivityId, SidekickIntervention)> {
    changes
        .iter()
        .filter_map(|change| match change {
            SessionChange::ActivityAdded {
                activity:
                    Activity::Questionnaire {
                        id,
                        turn_id,
                        outcome: QuestionnaireOutcome::Pending,
                        ..
                    },
            } => Some((*turn_id, *id, SidekickIntervention::Questionnaire)),
            SessionChange::ActivityAdded {
                activity:
                    Activity::Approval {
                        id,
                        turn_id,
                        outcome: ApprovalOutcome::Pending,
                        ..
                    },
            } => Some((*turn_id, *id, SidekickIntervention::Approval)),
            _ => None,
        })
        .collect()
}

/// The Report that `turn` settled in the Session `snapshot` holds, about
/// `subject`: how it settled and after how long, what it failed with, the
/// final Message its Agent wrote in it, whether it was a Continuation, and
/// `watches`: what each Watch the work of the Sidekick told left running in
/// that Session, live still, is doing — and whether Subagents its work set
/// working there work on. `None` for a Turn still at work.
pub(crate) fn settled_report(
    subject: SidekickReportSubject,
    snapshot: &SessionSnapshot,
    turn: &Turn,
    watches: Vec<String>,
    subagents_work_on: bool,
) -> Option<SidekickReport> {
    let outcome = match turn.status {
        TurnStatus::Active => return None,
        TurnStatus::Completed => SidekickTurnOutcome::Completed,
        TurnStatus::Failed => SidekickTurnOutcome::Failed,
        TurnStatus::Interrupted => SidekickTurnOutcome::Interrupted,
        TurnStatus::Unknown => return None,
    };
    Some(
        SidekickReport::turn_settled(
            subject,
            outcome,
            turn.worked_ms(),
            turn_failure(snapshot, turn),
            agent_reading::final_message(snapshot, turn.id),
        )
        .left_working(is_continuation(snapshot, turn), watches, subagents_work_on),
    )
}

/// The Report of `turn`, settled, of `subject`, a Remote's Session holding
/// more than this Server reads of a Remote at once — read from an outline of
/// it, `snapshot`, which holds nothing its Agent wrote — told without its
/// final Message, and with `watches` and `subagents_work_on` as
/// [`settled_report`] tells them. `None` for a Turn still working.
pub(crate) fn settled_report_past_budget(
    subject: SidekickReportSubject,
    snapshot: &SessionSnapshot,
    turn: &Turn,
    watches: Vec<String>,
    subagents_work_on: bool,
) -> Option<SidekickReport> {
    let outcome = match turn.status {
        TurnStatus::Active => return None,
        TurnStatus::Completed => SidekickTurnOutcome::Completed,
        TurnStatus::Failed => SidekickTurnOutcome::Failed,
        TurnStatus::Interrupted => SidekickTurnOutcome::Interrupted,
        TurnStatus::Unknown => return None,
    };
    Some(
        SidekickReport::turn_settled_past_budget(subject, outcome, turn.worked_ms()).left_working(
            is_continuation(snapshot, turn),
            watches,
            subagents_work_on,
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::{
        protocol::{
            ActivityId, AdmitPromptRequest, AgentId, AgentIdentity, AgentSelection, Answer, Author,
            CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelId, PromptDelivery,
            ProviderId, QuestionAnswer, Questionnaire, QuestionnaireId,
        },
        provider::ProviderWatchId,
        questionnaire::Question,
        sessions::{
            DeliveredTurnStatus, ProviderTurnOutcome, SessionStore, StoreOutcome,
            TrailingCommandOutput,
        },
        storage::{RestoredSessions, StorageRepository, StorageWriter},
    };

    fn asking(text: &str) -> InitialPrompt {
        InitialPrompt {
            id: PromptId::new(),
            text: text.to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        }
    }

    /// A first Prompt asking `text` of a Session in `workspace`.
    fn beginning(workspace: &Path, text: &str) -> CreateSessionRequest {
        CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory {
                path: workspace.to_owned(),
            },
            prompt: asking(text),
            approval_posture: None,
        }
    }

    fn sidekick(session_id: SessionId) -> Author {
        Author::Sidekick {
            session_id,
            title: "Plan the work".to_owned(),
        }
    }

    async fn empty_store(directory: &Path) -> (StorageWriter, SessionStore) {
        let repository = StorageRepository::open(directory).await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository);
        let store = SessionStore::new(
            RestoredSessions::default(),
            sink,
            Vec::new(),
            Default::default(),
        );
        (writer, store)
    }

    /// Delivers `session_id`'s Prompt `prompt_id` to begin a Turn, answering
    /// that Turn.
    fn deliver(store: &SessionStore, session_id: SessionId, prompt_id: PromptId) -> TurnId {
        store
            .deliver_prompt(session_id, prompt_id, None, DeliveredTurnStatus::Active)
            .unwrap()
            .expect("the Prompt begins a Turn")
            .turn_id
    }

    /// A Session the user began in `workspace` asking `text`, its first Turn
    /// begun, and that Turn.
    fn working(store: &SessionStore, workspace: &Path, text: &str) -> (SessionId, TurnId) {
        let StoreOutcome::Created(snapshot) = store.create(beginning(workspace, text)).unwrap()
        else {
            panic!("the Session is begun afresh");
        };
        let session_id = snapshot.session.id;
        (
            session_id,
            deliver(store, session_id, snapshot.prompts[0].id),
        )
    }

    /// Settles `session_id`'s Turn `turn_id` as completed.
    fn completes(store: &SessionStore, session_id: SessionId, turn_id: TurnId) {
        store
            .finish_provider_turn(
                session_id,
                turn_id,
                ProviderTurnOutcome::Completed {
                    trailing_output: TrailingCommandOutput::new(),
                },
            )
            .unwrap();
    }

    /// Has `session_id`'s Turn `turn_id` ask a Questionnaire, answering its
    /// Activity.
    fn asks(store: &SessionStore, session_id: SessionId, turn_id: TurnId) -> ActivityId {
        let id = ActivityId::new();
        store
            .publish(
                session_id,
                vec![SessionChange::ActivityAdded {
                    activity: Activity::Questionnaire {
                        id,
                        turn_id,
                        questionnaire: Questionnaire {
                            id: QuestionnaireId::new(),
                            questions: vec![Question {
                                id: "machine".to_owned(),
                                title: None,
                                text: "Where should the tests run?".to_owned(),
                                choices: Vec::new(),
                                multiple: false,
                                freeform: true,
                                combine_freeform: false,
                                secret: false,
                                required: true,
                            }],
                        },
                        outcome: QuestionnaireOutcome::Pending,
                        answer: None,
                        author: None,
                        asked_at: None,
                        settled_at: None,
                    },
                }],
            )
            .unwrap();
        id
    }

    /// One thing a Sidekick is owed Reports of in a Session.
    #[derive(Debug, PartialEq)]
    enum Owing {
        /// A Prompt it sent, which no Turn has taken yet.
        Sent(SentPrompt),
        /// Work it set going there.
        Work(SidekickWork),
    }

    /// The work Sidekicks set going in `session_id` that they are owed
    /// Reports of: the Prompts no Turn has taken yet first.
    fn work_in(store: &SessionStore, session_id: SessionId) -> Vec<Owing> {
        let state = store.state.lock().unwrap();
        let record = &state.sessions[&session_id];
        let Some(live) = record.live() else {
            return Vec::new();
        };
        live.sidekick_prompts
            .iter()
            .copied()
            .map(Owing::Sent)
            .chain(live.sidekick_work.owed().iter().copied().map(Owing::Work))
            .collect()
    }

    /// The Reports held for the Agent of `session_id`, as it would read them.
    fn held_for(store: &SessionStore, session_id: SessionId) -> Vec<String> {
        store
            .take_held_reports(session_id)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// A Sidekick's Prompt is owed in the step that admits it, before any
    /// change it makes can be seen: so the Turn it begins, asking at once, is
    /// told, with nothing outside the store's own admission to register it.
    #[tokio::test]
    async fn a_sidekicks_prompt_is_owed_in_the_very_step_that_admits_it() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, sidekick_turn) = working(&store, &workspace, "Plan the work");
        let (target, first) = working(&store, &workspace, "Run the auth suite.");
        completes(&store, target, first);
        let (_, mut updates) = {
            let feed = store.subscribe(target).expect("the Session is held");
            (feed.snapshot, feed.updates)
        };

        let StoreOutcome::Created(admission) = store
            .admit(
                target,
                AdmitPromptRequest {
                    prompt: asking("Fix the flaky login test."),
                    delivery: PromptDelivery::Steer,
                },
                Vec::new(),
                Some(sidekick(sidekick_id)),
            )
            .unwrap()
        else {
            panic!("the Prompt is admitted afresh");
        };
        assert!(
            updates.try_recv().is_ok(),
            "the admission is published as the store admits it"
        );
        assert_eq!(
            work_in(&store, target),
            [Owing::Sent(SentPrompt::new(
                sidekick_id,
                admission.prompt.id
            ))],
            "and the Prompt is owed by then, in that same step"
        );

        let turn = deliver(&store, target, admission.prompt.id);
        asks(&store, target, turn);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(
            held[0].contains("asks a Questionnaire"),
            "the Questionnaire the Prompt's Turn asked at once is told: {held:?}"
        );
        completes(&store, sidekick_id, sidekick_turn);

        writer.shutdown().await.unwrap();
    }

    /// An Answer whose delivery completes after its Sidekick's Session was
    /// deleted owes nothing: no Agent is left to tell, and nothing of the
    /// deleted Sidekick lingers to be owed.
    #[tokio::test]
    async fn an_answer_delivered_after_its_sidekick_was_deleted_owes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, sidekick_turn) = working(&store, &workspace, "Plan the work");
        completes(&store, sidekick_id, sidekick_turn);
        let (target, turn) = working(&store, &workspace, "Run the auth suite.");
        let activity_id = asks(&store, target, turn);

        // The Sidekick's Answer is on its way when its Session is deleted.
        store
            .publish(
                target,
                vec![SessionChange::QuestionnaireAccepted { activity_id }],
            )
            .unwrap();
        store
            .delete(sidekick_id)
            .expect("the Sidekick's Session is deleted");
        store
            .publish(
                target,
                vec![SessionChange::QuestionnaireSettled {
                    activity_id,
                    outcome: QuestionnaireOutcome::Answered,
                    answer: Some(Answer {
                        questions: vec![QuestionAnswer::Freeform {
                            text: "staging".to_owned(),
                        }],
                    }),
                    author: Some(sidekick(sidekick_id)),
                    settled_at: None,
                }],
            )
            .unwrap();
        assert_eq!(
            work_in(&store, target),
            [],
            "the delivered Answer owes the deleted Sidekick nothing"
        );

        writer.shutdown().await.unwrap();
    }

    /// The store says when each Questionnaire is asked and settles, on the
    /// clock it says when each Turn began and settled by — what a Peer's
    /// Server orders a Remote's Interventions against its Sidekick's work by.
    #[tokio::test]
    async fn an_intervention_is_stamped_when_asked_and_a_questionnaire_when_it_settles() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (session_id, turn_id) = working(&store, &workspace, "Run the auth suite.");
        let activity_id = asks(&store, session_id, turn_id);
        let stamped = |store: &SessionStore| {
            let snapshot = store.snapshot(session_id).expect("the Session is held");
            let started_at = snapshot.turns[0].started_at;
            snapshot
                .activities
                .iter()
                .find_map(|activity| match activity {
                    Activity::Questionnaire {
                        id,
                        asked_at,
                        settled_at,
                        ..
                    } if *id == activity_id => Some((started_at, *asked_at, *settled_at)),
                    _ => None,
                })
                .expect("the Questionnaire stands")
        };
        let (started_at, asked_at, settled_at) = stamped(&store);
        assert!(asked_at > started_at, "{started_at:?} {asked_at:?}");
        assert_eq!(settled_at, None, "it waits");

        store
            .publish(
                session_id,
                vec![SessionChange::QuestionnaireSettled {
                    activity_id,
                    outcome: QuestionnaireOutcome::Declined,
                    answer: None,
                    author: None,
                    settled_at: None,
                }],
            )
            .unwrap();
        let (_, asked_again, settled_at) = stamped(&store);
        assert_eq!(asked_again, asked_at);
        assert!(settled_at > asked_at, "{asked_at:?} {settled_at:?}");

        writer.shutdown().await.unwrap();
    }

    fn agent() -> AgentIdentity {
        AgentIdentity {
            agent: AgentId::new("claude-agent"),
            selection: AgentSelection {
                provider: ProviderId::new("claude"),
                model: ModelId::new("claude-opus"),
                options: Vec::new(),
            },
        }
    }

    /// A Session the user began in `workspace`, its first Turn settled,
    /// that the Sidekick of `sidekick_id` then prompted, and the Turn its
    /// Prompt began.
    fn prompted_by(
        store: &SessionStore,
        workspace: &Path,
        sidekick_id: SessionId,
    ) -> (SessionId, TurnId) {
        let (session_id, first) = working(store, workspace, "Look over the release.");
        completes(store, session_id, first);
        let StoreOutcome::Created(admission) = store
            .admit(
                session_id,
                AdmitPromptRequest {
                    prompt: asking("Build the release."),
                    delivery: PromptDelivery::Steer,
                },
                Vec::new(),
                Some(sidekick(sidekick_id)),
            )
            .unwrap()
        else {
            panic!("the Prompt is admitted afresh");
        };
        (session_id, deliver(store, session_id, admission.prompt.id))
    }

    /// Has `session_id`'s Agent leave the Watch `watch` running.
    fn watches(store: &SessionStore, session_id: SessionId, watch: &str) -> ProviderWatchId {
        let watch_id = ProviderWatchId::new(watch.to_owned());
        store
            .start_watch(session_id, watch_id.clone(), watch.to_owned())
            .unwrap();
        watch_id
    }

    /// A Turn that settles leaving a Watch running is reported as it settles,
    /// saying the Session is Monitoring it; and the Continuation the Watch's
    /// settling wakes is the Sidekick's, reported as it settles, after which
    /// nothing more is owed.
    #[tokio::test]
    async fn a_continuation_a_watch_the_sidekicks_turn_left_wakes_is_reported_as_it_settles() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let (target, turn) = prompted_by(&store, &workspace, sidekick_id);
        let build = watches(&store, target, "cargo build --release");

        completes(&store, target, turn);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(
            held[0].contains("has settled its Turn")
                && held[0].contains("It left Watches running")
                && held[0].contains("\"cargo build --release\""),
            "the Turn's settling says what it left running: {held:?}"
        );

        assert!(store.settle_watch(target, &build, true).is_some());
        assert_eq!(held_for(&store, sidekick_id), Vec::<String>::new());
        let continuation = store.begin_continuation(target, agent()).unwrap();
        completes(&store, target, continuation);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(
            held[0].contains("has settled a Continuation of the work you set going there")
                && !held[0].contains("left Watches running"),
            "the Continuation is told as one, with nothing left running: {held:?}"
        );
        assert_eq!(work_in(&store, target), [], "and nothing more is owed");

        writer.shutdown().await.unwrap();
    }

    /// A Continuation begun while a Watch of the Sidekick's Turn is live — a
    /// monitor reporting short of settling — is the Sidekick's too, and its
    /// Report says the Watch runs on; the next is as well.
    #[tokio::test]
    async fn a_continuation_begun_while_the_watch_runs_on_is_the_sidekicks_and_so_is_the_next() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let (target, turn) = prompted_by(&store, &workspace, sidekick_id);
        watches(&store, target, "tail -f deploy.log");
        completes(&store, target, turn);
        held_for(&store, sidekick_id);

        for _ in 0..2 {
            let continuation = store.begin_continuation(target, agent()).unwrap();
            completes(&store, target, continuation);
            let held = held_for(&store, sidekick_id);
            assert_eq!(held.len(), 1, "{held:?}");
            assert!(
                held[0].contains("has settled a Continuation")
                    && held[0].contains("It left Watches running")
                    && held[0].contains("\"tail -f deploy.log\""),
                "{held:?}"
            );
        }

        writer.shutdown().await.unwrap();
    }

    /// A Watch already running when the Sidekick's Turn began is none of the
    /// Sidekick's: its Turn's Report says nothing of it, and a Continuation
    /// it wakes tells the Sidekick nothing.
    #[tokio::test]
    async fn a_watch_running_before_the_sidekicks_turn_began_is_not_the_sidekicks() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let (target, first) = working(&store, &workspace, "Start the dev server.");
        let server = watches(&store, target, "npm run dev");
        completes(&store, target, first);

        let StoreOutcome::Created(admission) = store
            .admit(
                target,
                AdmitPromptRequest {
                    prompt: asking("Fix the flaky login test."),
                    delivery: PromptDelivery::Steer,
                },
                Vec::new(),
                Some(sidekick(sidekick_id)),
            )
            .unwrap()
        else {
            panic!("the Prompt is admitted afresh");
        };
        let turn = deliver(&store, target, admission.prompt.id);
        completes(&store, target, turn);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(!held[0].contains("left Watches running"), "{held:?}");
        assert_eq!(work_in(&store, target), []);

        store.settle_watch(target, &server, true);
        let continuation = store.begin_continuation(target, agent()).unwrap();
        completes(&store, target, continuation);
        assert_eq!(held_for(&store, sidekick_id), Vec::<String>::new());

        writer.shutdown().await.unwrap();
    }

    /// Watches that end waking no one — stopped, or lost with their Provider
    /// process, as is the wake one already settled had yet to bring — are
    /// told once, and nothing more is owed.
    #[tokio::test]
    async fn watches_that_end_waking_no_one_are_told_once() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let ended = |held: Vec<String>| {
            assert_eq!(held.len(), 1, "{held:?}");
            assert!(
                held[0].contains("ended without waking its Agent"),
                "{held:?}"
            );
        };

        let (stopped, turn) = prompted_by(&store, &workspace, sidekick_id);
        let build = watches(&store, stopped, "cargo build");
        let tests = watches(&store, stopped, "cargo test");
        completes(&store, stopped, turn);
        held_for(&store, sidekick_id);
        store.settle_watch(stopped, &build, false);
        assert_eq!(
            held_for(&store, sidekick_id),
            Vec::<String>::new(),
            "one of them runs on"
        );
        store.settle_watch(stopped, &tests, false);
        ended(held_for(&store, sidekick_id));
        assert_eq!(work_in(&store, stopped), []);

        let (lost, turn) = prompted_by(&store, &workspace, sidekick_id);
        watches(&store, lost, "cargo build");
        completes(&store, lost, turn);
        held_for(&store, sidekick_id);
        store.lose_watches(lost);
        ended(held_for(&store, sidekick_id));

        let (woken, turn) = prompted_by(&store, &workspace, sidekick_id);
        let build = watches(&store, woken, "cargo build");
        completes(&store, woken, turn);
        held_for(&store, sidekick_id);
        store.settle_watch(woken, &build, true);
        store.lose_watches(woken);
        ended(held_for(&store, sidekick_id));
        assert_eq!(work_in(&store, woken), []);

        writer.shutdown().await.unwrap();
    }

    /// A Watch settling within a Turn someone else began is told once as
    /// that, and that Turn stays theirs: its settling tells the Sidekick
    /// nothing.
    #[tokio::test]
    async fn a_watch_settling_within_a_turn_someone_else_began_is_told_and_the_turn_stays_theirs() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let users_turn = |store: &SessionStore, session_id| {
            let StoreOutcome::Created(admission) = store
                .admit(
                    session_id,
                    AdmitPromptRequest {
                        prompt: asking("While you wait, tidy the changelog."),
                        delivery: PromptDelivery::Steer,
                    },
                    Vec::new(),
                    None,
                )
                .unwrap()
            else {
                panic!("the Prompt is admitted afresh");
            };
            deliver(store, session_id, admission.prompt.id)
        };
        let within = |held: Vec<String>| {
            assert_eq!(held.len(), 1, "{held:?}");
            assert!(
                held[0].contains("settled within a Turn someone else began"),
                "{held:?}"
            );
        };

        // Settling while the user's Turn works.
        let (target, turn) = prompted_by(&store, &workspace, sidekick_id);
        let build = watches(&store, target, "cargo build");
        completes(&store, target, turn);
        held_for(&store, sidekick_id);
        let theirs = users_turn(&store, target);
        assert_eq!(
            held_for(&store, sidekick_id),
            Vec::<String>::new(),
            "the Watch runs on beneath their Turn"
        );
        store.settle_watch(target, &build, true);
        within(held_for(&store, sidekick_id));
        completes(&store, target, theirs);
        assert_eq!(held_for(&store, sidekick_id), Vec::<String>::new());
        assert_eq!(work_in(&store, target), []);

        // Settled, its wake landing in the Turn the user began first.
        let (target, turn) = prompted_by(&store, &workspace, sidekick_id);
        let build = watches(&store, target, "cargo build");
        completes(&store, target, turn);
        held_for(&store, sidekick_id);
        store.settle_watch(target, &build, true);
        let theirs = users_turn(&store, target);
        within(held_for(&store, sidekick_id));
        completes(&store, target, theirs);
        assert_eq!(held_for(&store, sidekick_id), Vec::<String>::new());

        writer.shutdown().await.unwrap();
    }

    /// A Sidekick that itself stops the Watches its work left running is
    /// told nothing of their ending; one whose stop stopped none is owed it
    /// still, and so is the Continuation of one that settled of itself first.
    #[tokio::test]
    async fn a_sidekick_stopping_its_own_watches_is_told_nothing_of_their_ending() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let left_watching = || {
            let (target, turn) = prompted_by(&store, &workspace, sidekick_id);
            let build = watches(&store, target, "cargo build");
            completes(&store, target, turn);
            held_for(&store, sidekick_id);
            (target, build)
        };

        let (target, build) = left_watching();
        store.sidekick_stops_watches(sidekick_id, target);
        store.settle_watch(target, &build, false);
        assert_eq!(held_for(&store, sidekick_id), Vec::<String>::new());
        assert_eq!(work_in(&store, target), []);

        let (target, build) = left_watching();
        store.sidekick_stops_watches(sidekick_id, target);
        store.sidekick_stopped_no_watches(sidekick_id, target);
        store.settle_watch(target, &build, false);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "the stop stopped nothing: {held:?}");
        assert!(
            held[0].contains("ended without waking its Agent"),
            "{held:?}"
        );

        let (target, build) = left_watching();
        store.sidekick_stops_watches(sidekick_id, target);
        store.settle_watch(target, &build, true);
        let continuation = store.begin_continuation(target, agent()).unwrap();
        completes(&store, target, continuation);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(held[0].contains("has settled a Continuation"), "{held:?}");

        writer.shutdown().await.unwrap();
    }

    /// Watches left by a Turn and by the Continuation it woke into end as
    /// one: their ending is told once, when the last of them ends.
    #[tokio::test]
    async fn watches_left_across_a_turn_and_its_continuation_end_as_one() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let (target, turn) = prompted_by(&store, &workspace, sidekick_id);
        let build = watches(&store, target, "cargo build");
        completes(&store, target, turn);
        let continuation = store.begin_continuation(target, agent()).unwrap();
        let tests = watches(&store, target, "cargo test");
        completes(&store, target, continuation);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 2, "{held:?}");
        assert!(
            held[1].contains("\"cargo build\"; \"cargo test\""),
            "the Continuation's Report names both: {held:?}"
        );

        store.settle_watch(target, &build, false);
        assert_eq!(held_for(&store, sidekick_id), Vec::<String>::new());
        store.settle_watch(target, &tests, false);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(
            held[0].contains("ended without waking its Agent"),
            "{held:?}"
        );
        assert_eq!(work_in(&store, target), []);

        writer.shutdown().await.unwrap();
    }

    /// A Watch started in a Turn before the Sidekick's steer was taken into
    /// it is the Sidekick's as the Turn is, it having started in that Turn.
    #[tokio::test]
    async fn a_watch_started_in_a_turn_before_it_took_the_sidekicks_steer_is_the_sidekicks() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let (target, turn) = working(&store, &workspace, "Run the auth suite.");
        let build = watches(&store, target, "cargo build");
        let StoreOutcome::Created(admission) = store
            .admit(
                target,
                AdmitPromptRequest {
                    prompt: asking("And fix the flaky login test."),
                    delivery: PromptDelivery::Steer,
                },
                Vec::new(),
                Some(sidekick(sidekick_id)),
            )
            .unwrap()
        else {
            panic!("the Prompt is admitted afresh");
        };
        store
            .deliver_steer(target, turn, admission.prompt.id)
            .unwrap()
            .expect("the working Turn takes the steer");

        completes(&store, target, turn);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(held[0].contains("\"cargo build\""), "{held:?}");
        store.settle_watch(target, &build, true);
        let continuation = store.begin_continuation(target, agent()).unwrap();
        completes(&store, target, continuation);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(held[0].contains("has settled a Continuation"), "{held:?}");

        writer.shutdown().await.unwrap();
    }

    /// A Watch its Provider tells of only once its Turn has settled is the
    /// Sidekick's whose Prompt began that Turn.
    #[tokio::test]
    async fn a_watch_heard_of_after_its_turn_settled_is_that_turns_sidekicks() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let (target, turn) = prompted_by(&store, &workspace, sidekick_id);
        completes(&store, target, turn);
        held_for(&store, sidekick_id);

        let build = watches(&store, target, "cargo build");
        store.settle_watch(target, &build, true);
        let continuation = store.begin_continuation(target, agent()).unwrap();
        completes(&store, target, continuation);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(held[0].contains("has settled a Continuation"), "{held:?}");

        writer.shutdown().await.unwrap();
    }

    /// So is one told of only once a Continuation of the Sidekick's work
    /// has settled: that Continuation's, and so the Sidekick's, whose
    /// ending waking no one it is told of.
    #[tokio::test]
    async fn a_watch_heard_of_after_a_continuation_of_its_work_settled_is_the_sidekicks() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let (target, turn) = prompted_by(&store, &workspace, sidekick_id);
        let build = watches(&store, target, "cargo build");
        completes(&store, target, turn);
        held_for(&store, sidekick_id);
        store.settle_watch(target, &build, true);
        let continuation = store.begin_continuation(target, agent()).unwrap();
        completes(&store, target, continuation);
        assert_eq!(held_for(&store, sidekick_id).len(), 1);

        let tests = watches(&store, target, "cargo test");
        store.settle_watch(target, &tests, false);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(
            held[0].contains("ended without waking its Agent"),
            "{held:?}"
        );

        writer.shutdown().await.unwrap();
    }

    /// Has `session_id`'s Agent, its Turn settled, delegate through the
    /// Broker: a Continuation begun only to hold the row, and the brokered
    /// Subagent it leads into, at work.
    fn delegates_after_settling(
        store: &SessionStore,
        session_id: SessionId,
    ) -> crate::sessions::brokered::SpawnedBrokeredSubagent {
        store
            .spawn_brokered_subagent(
                session_id,
                crate::sessions::BrokeredSpawn {
                    selection: AgentSelection {
                        provider: ProviderId::new("codex"),
                        model: ModelId::new("gpt-5.5"),
                        options: Vec::new(),
                    },
                    name: "Researcher".to_owned(),
                    description: "Survey the seams".to_owned(),
                    delegation: crate::ansi::NormalizedText {
                        content: "Survey the seams.".to_owned(),
                        truncated: false,
                    },
                    location: None,
                },
            )
            .unwrap()
    }

    /// A Subagent the Session's Agent sets working once the Sidekick's Turn
    /// settled — its row held by a Continuation begun only for it — carries
    /// the branch on: the Continuation its settling wakes is the
    /// Sidekick's.
    #[tokio::test]
    async fn a_subagent_set_working_once_the_sidekicks_turn_settled_carries_the_branch_on() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, _) = working(&store, &workspace, "Plan the work");
        let (target, turn) = prompted_by(&store, &workspace, sidekick_id);
        completes(&store, target, turn);
        assert_eq!(held_for(&store, sidekick_id).len(), 1);
        assert_eq!(work_in(&store, target), []);

        let child = delegates_after_settling(&store, target);
        assert_ne!(work_in(&store, target), [], "the branch carries on");
        completes(&store, child.session_id, child.turn_id);
        assert_eq!(held_for(&store, sidekick_id), Vec::<String>::new());
        let continuation = store.begin_continuation(target, agent()).unwrap();
        completes(&store, target, continuation);
        let held = held_for(&store, sidekick_id);
        assert_eq!(held.len(), 1, "{held:?}");
        assert!(held[0].contains("has settled a Continuation"), "{held:?}");
        assert_eq!(work_in(&store, target), [], "and nothing more is owed");

        writer.shutdown().await.unwrap();
    }

    /// Nor does a Prompt a Sidekick sends after its Session was deleted.
    #[tokio::test]
    async fn a_prompt_admitted_for_a_deleted_sidekick_owes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = crate::paths::canonical(directory.path()).unwrap();
        let (writer, store) = empty_store(&workspace).await;
        let (sidekick_id, sidekick_turn) = working(&store, &workspace, "Plan the work");
        completes(&store, sidekick_id, sidekick_turn);
        let (target, turn) = working(&store, &workspace, "Run the auth suite.");
        store
            .delete(sidekick_id)
            .expect("the Sidekick's Session is deleted");

        store
            .admit(
                target,
                AdmitPromptRequest {
                    prompt: asking("Fix the flaky login test."),
                    delivery: PromptDelivery::Steer,
                },
                Vec::new(),
                Some(sidekick(sidekick_id)),
            )
            .unwrap();
        assert_eq!(work_in(&store, target), []);
        completes(&store, target, turn);

        writer.shutdown().await.unwrap();
    }
}

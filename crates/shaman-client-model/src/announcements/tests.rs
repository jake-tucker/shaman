use shaman_protocol::{
    Activity, ActivityId, Approval, ApprovalId, ApprovalOutcome, ApprovalSubject, Message,
    MessageId, MessageRole, MessageStatus, Prompt, PromptDelivery, PromptId, PromptOrder,
    PromptStatus, Question, Questionnaire, QuestionnaireId, QuestionnaireOutcome, SessionChange,
    SessionId, SessionRevision, SessionTimestamp, SubagentInterventions, TranscriptItem, TurnId,
    TurnStatus,
};

use super::{Announcement, AnnouncementPriority};
use crate::{
    entrance::{ClientEvent, ReaderAct},
    fixtures::{act, apply, model, moment, open_on, snapshot, turn, update},
};

fn pending_approval_activity(turn_id: TurnId) -> (ApprovalId, Activity) {
    let approval_id = ApprovalId::new();
    let activity = Activity::Approval {
        id: ActivityId::new(),
        turn_id,
        approval: Approval {
            id: approval_id,
            subject: ApprovalSubject::Command {
                command: "cargo test".to_owned(),
                cwd: None,
                actions: Vec::new(),
            },
            reason: None,
        },
        tool_activity_id: None,
        detail_truncated: false,
        outcome: ApprovalOutcome::Pending,
        decision: None,
        follow_up_error: None,
        asked_at: Some(SessionTimestamp(1_500)),
    };
    (approval_id, activity)
}

fn pending_questionnaire_activity(turn_id: TurnId) -> (QuestionnaireId, Activity) {
    let qid = QuestionnaireId::new();
    let activity = Activity::Questionnaire {
        id: ActivityId::new(),
        turn_id,
        questionnaire: Questionnaire {
            id: qid,
            questions: vec![Question {
                id: "q1".to_owned(),
                title: Some("Database".to_owned()),
                text: "Which database should we use?".to_owned(),
                choices: Vec::new(),
                multiple: false,
                freeform: true,
                combine_freeform: false,
                required: true,
                secret: false,
            }],
        },
        outcome: QuestionnaireOutcome::Pending,
        answer: None,
        author: None,
        asked_at: Some(SessionTimestamp(1_600)),
        settled_at: None,
    };
    (qid, activity)
}

#[test]
fn fixed_words_and_priorities_match_spec_e16() {
    assert_eq!(
        (
            Announcement::Working.words(),
            Announcement::Working.priority()
        ),
        ("Working", AnnouncementPriority::Polite)
    );
    assert_eq!(
        (
            Announcement::Finished.words(),
            Announcement::Finished.priority()
        ),
        ("Finished", AnnouncementPriority::Polite)
    );
    assert_eq!(
        (
            Announcement::Failed.words(),
            Announcement::Failed.priority()
        ),
        ("Failed", AnnouncementPriority::Polite)
    );
    assert_eq!(
        (
            Announcement::Stopped.words(),
            Announcement::Stopped.priority()
        ),
        ("Stopped", AnnouncementPriority::Polite)
    );
    assert_eq!(
        (
            Announcement::ApprovalNeeded.words(),
            Announcement::ApprovalNeeded.priority()
        ),
        ("Approval needed", AnnouncementPriority::Assertive)
    );
    assert_eq!(
        (
            Announcement::QuestionAsked.words(),
            Announcement::QuestionAsked.priority()
        ),
        ("Question asked", AnnouncementPriority::Assertive)
    );
}

#[test]
fn attaching_an_existing_session_announces_nothing() {
    let mut session = snapshot();
    let active = turn(None, TurnStatus::Active);
    let turn_id = active.id;
    session.turns.push(active);
    let (approval_id, approval_act) = pending_approval_activity(turn_id);
    session.transcript.push(TranscriptItem::Activity {
        activity_id: approval_act.id(),
    });
    session.activities.push(approval_act);
    session.pending_approvals.push(approval_id);

    let mut m = model();
    let target = m.on_landing_origin(session.session.id);
    let _ = act(&mut m, ReaderAct::OpenSession(target, moment()));
    let applied = apply(
        &mut m,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session),
            moment: moment(),
        },
    );
    assert!(
        applied.announcements.is_empty(),
        "attaching an existing session establishes baseline silently: {:?}",
        applied.announcements
    );
}

#[test]
fn open_session_state_transitions_announce_working_finished_failed_and_stopped_politely() {
    let mut m = open_on(&snapshot());

    // 1. Working -> Finished
    let t1 = turn(None, TurnStatus::Active);
    let t1_id = t1.id;
    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::TurnAdded { turn: t1 }],
    );
    assert_eq!(applied.announcements, vec![Announcement::Working]);

    // Streaming message additions emit nothing.
    let current = m.open().snapshot().unwrap().clone();
    let msg_id = MessageId::new();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::MessageAdded {
            message: Message {
                id: msg_id,
                turn_id: t1_id,
                role: MessageRole::Agent,
                content: "Streaming reply".to_owned(),
                status: MessageStatus::Streaming,
                author: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                model: None,
                truncated: false,
                pictures: Vec::new(),
            },
        }],
    );
    assert!(
        applied.announcements.is_empty(),
        "a streaming message never announces"
    );

    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::TurnStatusChanged {
            turn_id: t1_id,
            status: TurnStatus::Completed,
            settled_at: Some(SessionTimestamp(2_000)),
        }],
    );
    assert_eq!(applied.announcements, vec![Announcement::Finished]);

    // 2. Working -> Failed
    let t2 = turn(None, TurnStatus::Active);
    let t2_id = t2.id;
    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::TurnAdded { turn: t2 }],
    );
    assert_eq!(applied.announcements, vec![Announcement::Working]);

    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::TurnStatusChanged {
            turn_id: t2_id,
            status: TurnStatus::Failed,
            settled_at: Some(SessionTimestamp(3_000)),
        }],
    );
    assert_eq!(applied.announcements, vec![Announcement::Failed]);

    // 3. Working -> Stopped (Interrupted)
    let t3 = turn(None, TurnStatus::Active);
    let t3_id = t3.id;
    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::TurnAdded { turn: t3 }],
    );
    assert_eq!(applied.announcements, vec![Announcement::Working]);

    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::TurnStatusChanged {
            turn_id: t3_id,
            status: TurnStatus::Interrupted,
            settled_at: Some(SessionTimestamp(4_000)),
        }],
    );
    assert_eq!(applied.announcements, vec![Announcement::Stopped]);
}

#[test]
fn intervention_arrivals_in_open_session_announce_assertively_and_never_repeat() {
    let mut session = snapshot();
    let active = turn(None, TurnStatus::Active);
    let turn_id = active.id;
    session.turns.push(active);
    let mut m = open_on(&session);

    // An Approval arrives -> "Approval needed" (assertive).
    let (_approval_id, approval_act) = pending_approval_activity(turn_id);
    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::ActivityAdded {
            activity: approval_act,
        }],
    );
    assert_eq!(applied.announcements, vec![Announcement::ApprovalNeeded]);

    // Dismissing it and receiving an unrelated update does not re-announce the same Approval.
    let _ = act(&mut m, ReaderAct::DismissIntervention);
    let current = m.open().snapshot().unwrap().clone();
    let msg_id = MessageId::new();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::MessageAdded {
            message: Message {
                id: msg_id,
                turn_id,
                role: MessageRole::Agent,
                content: "Waiting".to_owned(),
                status: MessageStatus::Completed,
                author: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                model: None,
                truncated: false,
                pictures: Vec::new(),
            },
        }],
    );
    assert!(applied.announcements.is_empty());

    // A Questionnaire arrives -> "Question asked" (assertive).
    let (_qid, q_activity) = pending_questionnaire_activity(turn_id);
    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::ActivityAdded {
            activity: q_activity,
        }],
    );
    assert_eq!(applied.announcements, vec![Announcement::QuestionAsked]);
}

#[test]
fn subagent_intervention_in_open_parent_session_does_not_announce() {
    let mut session = snapshot();
    let active = turn(None, TurnStatus::Active);
    session.turns.push(active);
    let mut m = open_on(&session);

    let child_id = SessionId::new();
    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![SessionChange::SubagentInterventionsChanged {
            subagent_interventions: vec![SubagentInterventions {
                session_id: child_id,
                via_session_id: child_id,
                pending_approvals: vec![ApprovalId::new()],
                submitting_approvals: Vec::new(),
                pending_questionnaires: Vec::new(),
                submitting_questionnaires: Vec::new(),
                revision: SessionRevision(1),
                origin: None,
                origin_fingerprint: None,
                via_origin: None,
            }],
        }],
    );
    assert!(
        applied.announcements.is_empty(),
        "a subagent's intervention is spoken by Notification, not an Announcement in the parent"
    );
}

#[test]
fn newly_created_session_announces_working_once() {
    let mut m = model();
    let prompt_id = PromptId::new();
    let mut created = snapshot();
    let active = turn(Some(prompt_id), TurnStatus::Active);
    created.prompts.push(Prompt {
        id: prompt_id,
        text: "Hello".to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        status: PromptStatus::Delivered,
        admission_order: PromptOrder(1),
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    created.turns.push(active);

    let applied = apply(
        &mut m,
        ClientEvent::SessionCreated {
            snapshot: Box::new(created),
            moment: moment(),
        },
    );
    assert_eq!(applied.announcements, vec![Announcement::Working]);
}

#[test]
fn state_change_and_intervention_in_one_update_order_assertive_last() {
    let mut m = open_on(&snapshot());
    let active = turn(None, TurnStatus::Active);
    let turn_id = active.id;
    let (_approval_id, approval_act) = pending_approval_activity(turn_id);
    let current = m.open().snapshot().unwrap().clone();
    let applied = update(
        &mut m,
        &current,
        vec![
            SessionChange::TurnAdded { turn: active },
            SessionChange::ActivityAdded {
                activity: approval_act,
            },
        ],
    );
    assert_eq!(
        applied.announcements,
        vec![Announcement::Working, Announcement::ApprovalNeeded]
    );
}

#[test]
fn leaving_and_reopening_a_session_resets_baseline_silently() {
    let mut session = snapshot();
    let active = turn(None, TurnStatus::Active);
    let turn_id = active.id;
    session.turns.push(active);
    let mut m = open_on(&session);

    // Leave the Session for the Landing.
    let left = crate::fixtures::open_landing(&mut m);
    assert!(left.announcements.is_empty());

    // Reopen the same Session with its Turn already Completed -> silent baseline.
    let mut settled = session.clone();
    settled.turns[0].status = TurnStatus::Completed;
    settled.turns[0].settled_at = Some(SessionTimestamp(2_000));
    let target = m.on_landing_origin(settled.session.id);
    let _ = act(&mut m, ReaderAct::OpenSession(target, moment()));
    let reattached = apply(
        &mut m,
        ClientEvent::SessionAttached {
            snapshot: Box::new(settled),
            moment: moment(),
        },
    );
    assert!(reattached.announcements.is_empty());

    // A brand-new Turn starting afterward still announces Working.
    let next = turn(None, TurnStatus::Active);
    let current = m.open().snapshot().unwrap().clone();
    let started = update(
        &mut m,
        &current,
        vec![SessionChange::TurnAdded { turn: next }],
    );
    assert_eq!(started.announcements, vec![Announcement::Working]);
    let _ = turn_id;
}

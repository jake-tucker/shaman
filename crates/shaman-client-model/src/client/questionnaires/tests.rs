use std::path::PathBuf;
use std::time::{Duration, Instant};

use shaman_protocol::{
    Activity, ActivityId, Answer, Approval, ApprovalId, ApprovalOutcome, ApprovalSubject, Author,
    ExecutionDirectory, ModelAvailability, Origin, Question, QuestionAnswer, QuestionChoice,
    Questionnaire, QuestionnaireId, QuestionnaireOutcome, QuestionnaireSubmission, Remote,
    RemoteStatus, Session, SessionId, SessionReference, SessionRevision, SessionSnapshot,
    SessionStatus, SessionTimestamp, TranscriptItem, Turn, TurnId, TurnStatus, Workspace,
};

use crate::{
    approval::{INTERVENTION_ARMING_DELAY, InterventionId},
    client::ClientModel,
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    events::{ManagedEvent, SessionEvent},
    keys::KeySurface,
    questionnaire::{self, QuestionText},
    transcript::{FoldStep, Opening},
};

fn workspace() -> PathBuf {
    std::env::temp_dir().join("shaman-model-questionnaire-tests")
}

fn choice(id: &str, label: &str, recommended: bool) -> QuestionChoice {
    QuestionChoice {
        id: id.to_owned(),
        label: label.to_owned(),
        description: None,
        recommended,
    }
}

fn single_choice_question(id: &str, text: &str, required: bool) -> Question {
    Question {
        id: id.to_owned(),
        title: Some("Environment".to_owned()),
        text: text.to_owned(),
        choices: vec![
            choice("local", "Local", true),
            choice("staging", "Staging", false),
            choice("prod", "Production", false),
        ],
        multiple: false,
        freeform: false,
        combine_freeform: false,
        secret: false,
        required,
    }
}

fn multi_choice_question(id: &str, text: &str, required: bool) -> Question {
    Question {
        id: id.to_owned(),
        title: Some("Checks".to_owned()),
        text: text.to_owned(),
        choices: vec![
            choice("fmt", "Format", false),
            choice("clippy", "Clippy", true),
            choice("test", "Tests", false),
        ],
        multiple: true,
        freeform: false,
        combine_freeform: false,
        secret: false,
        required,
    }
}

fn freeform_question(id: &str, text: &str, secret: bool, required: bool) -> Question {
    Question {
        id: id.to_owned(),
        title: None,
        text: text.to_owned(),
        choices: Vec::new(),
        multiple: false,
        freeform: true,
        combine_freeform: false,
        secret,
        required,
    }
}

fn choices_or_freeform_question(id: &str, text: &str, combine: bool) -> Question {
    Question {
        id: id.to_owned(),
        title: None,
        text: text.to_owned(),
        choices: vec![
            choice("a", "Option A", false),
            choice("b", "Option B", false),
        ],
        multiple: false,
        freeform: true,
        combine_freeform: combine,
        secret: false,
        required: true,
    }
}

fn questionnaire_activity(
    turn_id: TurnId,
    questions: Vec<Question>,
    outcome: QuestionnaireOutcome,
    answer: Option<Answer>,
) -> (QuestionnaireId, Activity) {
    let id = QuestionnaireId::new();
    let activity = Activity::Questionnaire {
        id: ActivityId::new(),
        turn_id,
        questionnaire: Questionnaire { id, questions },
        outcome,
        answer,
        author: None,
        asked_at: Some(SessionTimestamp(1_500)),
        settled_at: None,
    };
    (id, activity)
}

fn command_approval(turn_id: TurnId, command: &str) -> (ApprovalId, Activity) {
    let id = ApprovalId::new();
    let activity = Activity::Approval {
        id: ActivityId::new(),
        turn_id,
        approval: Approval {
            id,
            subject: ApprovalSubject::Command {
                command: command.to_owned(),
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
    (id, activity)
}

fn make_snapshot(
    activities: Vec<Activity>,
    pending_approvals: Vec<ApprovalId>,
    turn_id: TurnId,
    turn_status: TurnStatus,
) -> SessionSnapshot {
    let session = Session {
        pending_move: None,
        checkout: None,
        context_fill: None,
        prompt_cache: None,
        id: SessionId::new(),
        execution_directory: ExecutionDirectory { path: workspace() },
        workspace: Workspace::directory(workspace()),
        agent_selection: None,
        agent_selection_availability: ModelAvailability::Available,
        approval_posture: None,
        status: SessionStatus::Active,
        working_since: Some(SessionTimestamp(1_000)),
        monitoring_since: None,
        parent: None,
        remote_parent: None,
    };
    let transcript = activities
        .iter()
        .map(|activity| TranscriptItem::Activity {
            activity_id: activity.id(),
        })
        .collect();
    SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: "Questionnaire test".to_owned(),
        title_pending: false,
        icon: None,
        session,
        revision: SessionRevision(1),
        prompts: Vec::new(),
        turns: vec![Turn {
            id: turn_id,
            prompt_id: None,
            compaction_requested: None,
            agent: None,
            status: turn_status,
            started_at: Some(SessionTimestamp(1_000)),
            settled_at: None,
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        }],
        messages: Vec::new(),
        activities,
        transcript,
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        subagent_interventions: Vec::new(),
        pending_approvals,
        submitting_approvals: Vec::new(),
        pending_approvals_revision: SessionRevision(1),
        watches: Vec::new(),
        attachments: Vec::new(),
        waiting_on_subagents: None,
        running_subagents: 0,
        current_model: None,
        queued_delegations: 0,
    }
}

fn open_model(snapshot: SessionSnapshot, at: Instant) -> (ClientModel, SessionReference) {
    let mut model = ClientModel::new(Workspace::directory(workspace()));
    let reference = SessionReference::new(Origin::Local, snapshot.session.id);
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            reference.clone(),
            at,
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: at,
        })
        .unwrap();
    (model, reference)
}

#[test]
fn multi_question_steps_validation_back_and_submit() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (qid, activity) = questionnaire_activity(
        turn_id,
        vec![
            single_choice_question("env", "Which environment?", true),
            multi_choice_question("checks", "Which checks?", true),
            freeform_question("notes", "Any notes?", false, false),
        ],
        QuestionnaireOutcome::Pending,
        None,
    );
    let snapshot = make_snapshot(vec![activity], Vec::new(), turn_id, TurnStatus::Active);
    let (mut model, session) = open_model(snapshot, t0);

    // Self-presentation opens Questionnaire 1 with arming guard and KeySurface::Intervention.
    assert!(model.present_intervention(true, t0).is_none());
    assert!(model.open_questionnaire().is_none());
    assert!(model.present_intervention(false, t0).is_none());
    assert!(model.open_questionnaire().is_some());
    assert_eq!(model.key_surface(), KeySurface::Intervention);
    assert!(model.is_intervention_arming(t0 + Duration::from_millis(100)));
    assert!(!model.is_intervention_arming(t0 + INTERVENTION_ARMING_DELAY));

    // Required Q1 cannot advance with nothing selected.
    let applied = model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit))
        .unwrap();
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current(),
        0
    );
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .error(),
        Some("Question 1 requires a supported answer")
    );

    // Omitting a required Question does nothing.
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireOmit))
        .unwrap();

    // Move down to "Staging" and select it, then advance to Q2.
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireStepChoice(1)))
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireToggleChoice(
            None,
        )))
        .unwrap();
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .choices(),
        ["staging"]
    );
    let applied = model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit))
        .unwrap();
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current(),
        1
    );

    // Multi-select Q2 lets several choices be selected.
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireToggleChoice(
            None,
        )))
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireStepChoice(1)))
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireToggleChoice(
            None,
        )))
        .unwrap();
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .choices(),
        ["fmt", "clippy"]
    );

    // Advance to optional Q3.
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit))
        .unwrap();
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current(),
        2
    );

    // Shift+Return steps back to Q2 with staged choices intact, then Return returns to Q3.
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireBack))
        .unwrap();
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current(),
        1
    );
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .choices(),
        ["fmt", "clippy"]
    );
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit))
        .unwrap();
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current(),
        2
    );

    // Type text then omit optional Q3 -> clears draft to Omitted.
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireSetText(
            QuestionText::from("temp note"),
        )))
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireOmit))
        .unwrap();
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .text(),
        ""
    );

    // Return on last Question submits all answers.
    let applied = model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit))
        .unwrap();
    assert_eq!(
        applied.transition,
        ClientTransition::SubmitQuestionnaire {
            session,
            id: qid,
            submission: QuestionnaireSubmission::Answer {
                answer: Answer {
                    questions: vec![
                        QuestionAnswer::Selected {
                            choices: vec!["staging".to_owned()],
                        },
                        QuestionAnswer::Selected {
                            choices: vec!["fmt".to_owned(), "clippy".to_owned()],
                        },
                        QuestionAnswer::Omitted,
                    ],
                },
            },
        }
    );
    assert!(model.questionnaire_panel().awaits_confirmation());
}

#[test]
fn freeform_exclusive_and_combined_rules_match_tui() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (qid, activity) = questionnaire_activity(
        turn_id,
        vec![
            choices_or_freeform_question("exclusive", "Pick or type", false),
            choices_or_freeform_question("combined", "Pick and explain", true),
        ],
        QuestionnaireOutcome::Pending,
        None,
    );
    let snapshot = make_snapshot(vec![activity], Vec::new(), turn_id, TurnStatus::Active);
    let (mut model, _session) = open_model(snapshot, t0);
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenQuestionnaire(qid)))
        .unwrap();

    // Exclusive: selecting a choice, then typing clears the choice; selecting again clears text.
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireToggleChoice(
            Some(0),
        )))
        .unwrap();
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .choices(),
        ["a"]
    );
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireSetText(
            QuestionText::from("custom"),
        )))
        .unwrap();
    assert!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .choices()
            .is_empty()
    );
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .text(),
        "custom"
    );

    // Advance to combined Question.
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit))
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireToggleChoice(
            Some(1),
        )))
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireSetText(
            QuestionText::from("extra context"),
        )))
        .unwrap();
    let applied = model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit))
        .unwrap();
    let ClientTransition::SubmitQuestionnaire {
        submission: QuestionnaireSubmission::Answer { answer },
        ..
    } = applied.transition
    else {
        panic!("expected answer submission");
    };
    assert_eq!(
        answer.questions,
        vec![
            QuestionAnswer::Freeform {
                text: "custom".to_owned(),
            },
            QuestionAnswer::SelectedWithFreeform {
                choices: vec!["b".to_owned()],
                text: "extra context".to_owned(),
            },
        ]
    );
}

#[test]
fn dismiss_keeps_draft_and_unreachable_remote_holds_and_restores_draft() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (qid, activity) = questionnaire_activity(
        turn_id,
        vec![freeform_question("token", "Enter API token", true, true)],
        QuestionnaireOutcome::Pending,
        None,
    );
    let mut snapshot = make_snapshot(vec![activity], Vec::new(), turn_id, TurnStatus::Active);
    snapshot.session.execution_directory = ExecutionDirectory { path: workspace() };

    let mut model = ClientModel::new(Workspace::directory(workspace()));
    let remote = Origin::Remote("studio".to_owned());
    model
        .apply(ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Remotes(vec![Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "aa".to_owned(),
                ways: Vec::new(),
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }])),
            moment: t0,
        })
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::MoveLanding(remote.clone())))
        .unwrap();
    let session = SessionReference::new(remote.clone(), snapshot.session.id);
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenSession(
            session.clone(),
            t0,
        )))
        .unwrap();
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot),
            moment: t0,
        })
        .unwrap();

    // Present and stage secret text; verify ClientEvent/ReaderAct Debug is redacted too.
    model.present_intervention(false, t0);
    let set_text_event = ClientEvent::Reader(ReaderAct::QuestionnaireSetText(QuestionText::new(
        "super-secret-value",
    )));
    let event_debug = format!("{set_text_event:?}");
    assert!(
        !event_debug.contains("super-secret-value"),
        "ReaderAct::QuestionnaireSetText Debug must redact secret text: {event_debug}"
    );
    assert!(event_debug.contains("redacted"));
    model.apply(set_text_event).unwrap();
    // Debug formatting redacts QuestionDraft.
    let debug = format!(
        "{:?}",
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
    );
    assert!(!debug.contains("super-secret-value"));
    assert!(debug.contains("redacted"));

    // Dismissing hides panel, keeps staged draft, and prevents re-presentation until reopened.
    model
        .apply(ClientEvent::Reader(ReaderAct::DismissIntervention))
        .unwrap();
    assert!(model.open_questionnaire().is_none());
    assert_eq!(model.key_surface(), KeySurface::Composer);
    model.present_intervention(false, t0 + INTERVENTION_ARMING_DELAY);
    assert!(model.open_questionnaire().is_none());

    // Reopening restores the staged draft with no guard.
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    assert!(model.open_questionnaire().is_some());
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .text(),
        "super-secret-value"
    );

    // Remote becomes Unreachable -> Questionnaire leaves composer's place, keeping its draft.
    model
        .apply(ClientEvent::Catalog {
            origin: remote.clone(),
            event: Box::new(ManagedEvent::Recovering(crate::events::RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_secs(1),
                unreachable: None,
            })),
            moment: t0 + Duration::from_secs(1),
        })
        .unwrap();
    assert!(model.interventions_are_held());
    assert!(model.open_questionnaire().is_none());
    assert_eq!(model.key_surface(), KeySurface::Composer);

    // Remote answers again -> Questionnaire retakes composer's place with its staged draft intact.
    model
        .apply(ClientEvent::Catalog {
            origin: remote,
            event: Box::new(ManagedEvent::RemoteRecovered),
            moment: t0 + Duration::from_secs(2),
        })
        .unwrap();
    assert!(!model.interventions_are_held());
    model.present_intervention(false, t0 + Duration::from_secs(2));
    assert_eq!(model.questionnaire_panel().id(), Some(qid));
    assert_eq!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .current_question()
            .unwrap()
            .text(),
        "super-secret-value"
    );
}

#[test]
fn open_intervention_cycles_mixed_approvals_and_questionnaires_in_transcript_order() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (aid, approval_act) = command_approval(turn_id, "cargo test");
    let (qid, quest_act) = questionnaire_activity(
        turn_id,
        vec![single_choice_question("env", "Which environment?", true)],
        QuestionnaireOutcome::Pending,
        None,
    );
    let snapshot = make_snapshot(
        vec![approval_act, quest_act],
        vec![aid],
        turn_id,
        TurnStatus::Active,
    );
    let (mut model, _) = open_model(snapshot, t0);

    assert_eq!(
        model.pending_interventions(),
        vec![
            InterventionId::Approval(aid),
            InterventionId::Questionnaire(qid),
        ]
    );

    // First ⌘I opens the oldest (Approval).
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    assert_eq!(
        model.open_intervention(),
        Some(InterventionId::Approval(aid))
    );
    assert_eq!(model.open_approval_position(), Some((1, 2)));

    // Second ⌘I cycles to Questionnaire.
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    assert_eq!(
        model.open_intervention(),
        Some(InterventionId::Questionnaire(qid))
    );
    assert_eq!(model.open_questionnaire_position(), Some((2, 2)));

    // Third ⌘I wraps back to Approval.
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenIntervention))
        .unwrap();
    assert_eq!(
        model.open_intervention(),
        Some(InterventionId::Approval(aid))
    );
}

#[test]
fn decline_and_reconcile_submission_and_rejection() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (qid, activity) = questionnaire_activity(
        turn_id,
        vec![single_choice_question("env", "Which environment?", true)],
        QuestionnaireOutcome::Pending,
        None,
    );
    let mut snapshot = make_snapshot(vec![activity], Vec::new(), turn_id, TurnStatus::Active);
    let (mut model, session) = open_model(snapshot.clone(), t0);

    model
        .apply(ClientEvent::Reader(ReaderAct::OpenQuestionnaire(qid)))
        .unwrap();
    let applied = model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireDecline))
        .unwrap();
    assert_eq!(
        applied.transition,
        ClientTransition::SubmitQuestionnaire {
            session: session.clone(),
            id: qid,
            submission: QuestionnaireSubmission::Decline,
        }
    );
    assert!(model.questionnaire_panel().awaits_confirmation());

    // Dismissing while awaiting confirmation is ignored.
    model
        .apply(ClientEvent::Reader(ReaderAct::DismissIntervention))
        .unwrap();
    assert!(model.open_questionnaire().is_some());

    // Reconciling a SubmissionRejected lets the reader retry and displays the error.
    snapshot.revision = SessionRevision(2);
    if let Activity::Questionnaire { outcome, .. } = &mut snapshot.activities[0] {
        *outcome = QuestionnaireOutcome::SubmissionRejected;
    }
    model
        .apply(ClientEvent::QuestionnaireSubmissionReconciled {
            session: session.clone(),
            id: qid,
            snapshot: Some(Box::new(snapshot.clone())),
            error: Some("Answer was not delivered. Review your draft and retry.".to_owned()),
            moment: t0 + Duration::from_secs(1),
        })
        .unwrap();
    assert!(!model.questionnaire_panel().awaits_confirmation());
    assert!(!model.questionnaire_panel().is_submitting());
    assert!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .submission_rejected()
    );
    assert_eq!(
        model.composer_line(),
        Some("Answer was not delivered. Review your draft and retry.")
    );

    // Reconciling Declined closes the panel and clears the composer line error.
    snapshot.revision = SessionRevision(3);
    if let Activity::Questionnaire { outcome, .. } = &mut snapshot.activities[0] {
        *outcome = QuestionnaireOutcome::Declined;
    }
    model
        .apply(ClientEvent::QuestionnaireSubmissionReconciled {
            session,
            id: qid,
            snapshot: Some(Box::new(snapshot)),
            error: None,
            moment: t0 + Duration::from_secs(2),
        })
        .unwrap();
    assert!(model.open_questionnaire().is_none());
    assert_eq!(model.composer_line(), None);
}

#[test]
fn transcript_row_text_and_opening_respect_secrets_and_outcomes() {
    let turn_id = TurnId::new();
    let q_single = single_choice_question("env", "Which environment?", true);
    let (_, answered_single) = questionnaire_activity(
        turn_id,
        vec![q_single],
        QuestionnaireOutcome::Answered,
        Some(Answer {
            questions: vec![QuestionAnswer::Selected {
                choices: vec!["staging".to_owned()],
            }],
        }),
    );
    assert_eq!(
        questionnaire::transcript_row_text(&answered_single),
        "Which environment? · Staging"
    );
    assert_eq!(
        Opening::of(&answered_single, FoldStep::Expanded),
        Opening::QuestionnaireDetail
    );
    assert!(Opening::disclosure(&answered_single, FoldStep::Folded).is_some());

    // Secret Question never exposes plaintext in transcript row or detail entries.
    let q_secret = freeform_question("api_key", "Enter API token", true, true);
    let (_, answered_secret_placeholder) = questionnaire_activity(
        turn_id,
        vec![q_secret.clone()],
        QuestionnaireOutcome::Answered,
        Some(Answer {
            questions: vec![QuestionAnswer::SecretAnswered],
        }),
    );
    assert_eq!(
        questionnaire::transcript_row_text(&answered_secret_placeholder),
        "Enter API token · Answered (secret)"
    );
    let (_, answered_secret_raw) = questionnaire_activity(
        turn_id,
        vec![q_secret],
        QuestionnaireOutcome::Answered,
        Some(Answer {
            questions: vec![QuestionAnswer::Freeform {
                text: "top-secret-token".to_owned(),
            }],
        }),
    );
    let row_text = questionnaire::transcript_row_text(&answered_secret_raw);
    assert!(!row_text.contains("top-secret-token"));
    assert_eq!(row_text, "Enter API token · ••••••••");

    // Declined multi-question row.
    let (_, declined) = questionnaire_activity(
        turn_id,
        vec![
            single_choice_question("a", "First question?", true),
            freeform_question("b", "Second question?", false, false),
        ],
        QuestionnaireOutcome::Declined,
        None,
    );
    assert_eq!(
        questionnaire::transcript_row_text(&declined),
        "First question? (+1 more) · Declined"
    );

    // Sidekick author wording.
    let author = Author::Sidekick {
        session_id: SessionId::new(),
        title: "Helper".to_owned(),
    };
    assert_eq!(
        questionnaire::author_text(QuestionnaireOutcome::Answered, &author),
        "Answered by sidekick · Helper"
    );
}

#[test]
fn unconfirmed_submission_unlocks_on_reconnect_snapshot_and_live_submission_rejected() {
    let t0 = Instant::now();
    let turn_id = TurnId::new();
    let (qid, activity) = questionnaire_activity(
        turn_id,
        vec![single_choice_question("env", "Which environment?", true)],
        QuestionnaireOutcome::Pending,
        None,
    );
    let mut snapshot = make_snapshot(vec![activity], Vec::new(), turn_id, TurnStatus::Active);
    let (mut model, session) = open_model(snapshot.clone(), t0);

    // Path (a): User submits, both delivery and authoritative read fail (snapshot: None),
    // then reconnect delivers an authoritative SessionAttached snapshot still Pending.
    model
        .apply(ClientEvent::Reader(ReaderAct::OpenQuestionnaire(qid)))
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireToggleChoice(
            Some(0),
        )))
        .unwrap();
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit))
        .unwrap();
    assert!(model.questionnaire_panel().awaits_confirmation());
    assert!(model.questionnaire_panel().is_submitting());

    model
        .apply(ClientEvent::QuestionnaireSubmissionReconciled {
            session: session.clone(),
            id: qid,
            snapshot: None,
            error: Some(
                "Submission status is unconfirmed. Reconnect to check before retrying.".to_owned(),
            ),
            moment: t0 + Duration::from_secs(1),
        })
        .unwrap();
    // Still locked until an authoritative snapshot lands.
    assert!(model.questionnaire_panel().awaits_confirmation());

    snapshot.revision = SessionRevision(2);
    model
        .apply(ClientEvent::SessionAttached {
            snapshot: Box::new(snapshot.clone()),
            moment: t0 + Duration::from_secs(2),
        })
        .unwrap();
    assert!(
        !model.questionnaire_panel().awaits_confirmation(),
        "authoritative SessionAttached snapshot must unlock Pending Questionnaire"
    );
    assert!(!model.questionnaire_panel().is_submitting());

    // Path (b): User retries, authoritative read observes Submitting (stays locked),
    // then live stream sends ActivityUpdated with SubmissionRejected -> must unlock for retry & Esc.
    model
        .apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit))
        .unwrap();
    assert!(model.questionnaire_panel().awaits_confirmation());

    snapshot.revision = SessionRevision(3);
    if let Activity::Questionnaire { outcome, .. } = &mut snapshot.activities[0] {
        *outcome = QuestionnaireOutcome::Submitting;
    }
    model
        .apply(ClientEvent::QuestionnaireSubmissionReconciled {
            session,
            id: qid,
            snapshot: Some(Box::new(snapshot.clone())),
            error: None,
            moment: t0 + Duration::from_secs(3),
        })
        .unwrap();
    assert!(model.questionnaire_panel().awaits_confirmation());
    assert!(model.questionnaire_panel().is_submitting());

    snapshot.revision = SessionRevision(4);
    let rejected_activity = {
        let mut act = snapshot.activities[0].clone();
        if let Activity::Questionnaire { outcome, .. } = &mut act {
            *outcome = QuestionnaireOutcome::SubmissionRejected;
        }
        act
    };
    let update = shaman_protocol::SessionUpdate {
        session_id: snapshot.session.id,
        revision: SessionRevision(4),
        changes: vec![shaman_protocol::SessionChange::QuestionnaireSettled {
            activity_id: rejected_activity.id(),
            outcome: QuestionnaireOutcome::SubmissionRejected,
            answer: None,
            author: None,
            settled_at: None,
        }],
    };
    model
        .apply(ClientEvent::Session {
            event: SessionEvent::Updated(update),
            moment: t0 + Duration::from_secs(4),
        })
        .unwrap();
    assert!(
        !model.questionnaire_panel().awaits_confirmation(),
        "live SubmissionRejected must clear awaiting_confirmation"
    );
    assert!(
        !model.questionnaire_panel().is_submitting(),
        "live SubmissionRejected must clear submitting"
    );
    assert!(
        model
            .questionnaire_panel()
            .active_draft()
            .unwrap()
            .submission_rejected()
    );

    // Esc dismissal now works again (not wedged).
    model
        .apply(ClientEvent::Reader(ReaderAct::DismissIntervention))
        .unwrap();
    assert!(model.open_questionnaire().is_none());
}

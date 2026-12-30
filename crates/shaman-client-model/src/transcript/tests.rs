//! The plan read from a Session's snapshot and the reader's disclosure, with
//! no Server and no Client: snapshots and disclosure in, units and their keys
//! out.

use std::path::Path;

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, Author, FoldPosture, GroupPosture, InitialPrompt,
    Message, MessageId, MessageRole, MessageStatus, PromptId, QuestionnaireId, ReasoningVisibility,
    Session, SessionId, SessionRevision, SessionSnapshot, SessionTimestamp, TranscriptItem,
    TranscriptSettings, Turn, TurnId, TurnStatus, Workspace,
    questionnaire::{Questionnaire, QuestionnaireOutcome},
};

use super::{
    FoldStep, GroupableKind, Grouping, PendingPrompt, TranscriptDisclosure, TranscriptFolds,
    TranscriptGroups, TranscriptPlanner, TranscriptTurnFolds, TranscriptUnit, TranscriptVisibility,
    TurnState, UnitKey, resolved_fold_step,
};

/// The reader's three disclosure axes for one Session view, and the two
/// Settings that decide which entries reach the plan and whether runs gather.
struct View {
    folds: TranscriptFolds,
    groups: TranscriptGroups,
    turns: TranscriptTurnFolds,
    settings: TranscriptSettings,
}

impl View {
    fn opening_at(groups: GroupPosture) -> Self {
        let settings = TranscriptSettings {
            groups,
            compact_progress: false,
            ..TranscriptSettings::default()
        };
        Self {
            folds: TranscriptFolds::opening_at(FoldPosture::Folded),
            groups: TranscriptGroups::opening_at(groups),
            turns: TranscriptTurnFolds::default(),
            settings,
        }
    }

    fn disclosure(&self) -> TranscriptDisclosure<'_> {
        TranscriptDisclosure {
            folds: &self.folds,
            groups: &self.groups,
            turns: &self.turns,
            visibility: TranscriptVisibility::of(&self.settings),
            grouping: Grouping::of(&self.settings),
        }
    }
}

/// A Session in its first Turn, which stands as `status`, holding `entries`
/// in the order they were written.
fn session(status: TurnStatus, entries: Vec<Entry>) -> SessionSnapshot {
    let turn_id = TurnId::new();
    let mut snapshot = SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: String::new(),
        title_pending: false,
        icon: None,
        session: Session::for_tests(Workspace::directory(root().to_path_buf())),
        revision: SessionRevision::INITIAL,
        prompts: Vec::new(),
        turns: vec![Turn {
            id: turn_id,
            prompt_id: None,
            compaction_requested: None,
            agent: None,
            status,
            started_at: Some(SessionTimestamp(1_000)),
            settled_at: (status != TurnStatus::Active).then_some(SessionTimestamp(4_000)),
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        }],
        messages: Vec::new(),
        activities: Vec::new(),
        transcript: Vec::new(),
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: SessionRevision(0),
        watches: Vec::new(),
        attachments: Vec::new(),
        waiting_on_subagents: None,
        running_subagents: 0,
        current_model: None,
        queued_delegations: 0,
    };
    for entry in entries {
        match entry.build(turn_id) {
            Built::Message(message) => {
                snapshot.transcript.push(TranscriptItem::Message {
                    message_id: message.id,
                });
                snapshot.messages.push(message);
            }
            Built::Activity(activity) => {
                snapshot.transcript.push(TranscriptItem::Activity {
                    activity_id: activity.id(),
                });
                snapshot.activities.push(activity);
            }
        }
    }
    snapshot
}

/// One entry a fixture Session's Turn writes.
enum Entry {
    User(&'static str),
    Agent(&'static str),
    /// A Message a Sidekick sent on the user's behalf from its Session.
    SidekickMessage(SessionId),
    Command(&'static str, ActivityStatus),
    ToolCall(&'static str),
    /// A File Change editing each of the files named.
    Edit(&'static [&'static str]),
    Reasoning(&'static str),
    Error(&'static str),
    /// A Subagent's row, leading into its child Session.
    Subagent(SessionId),
    /// A Questionnaire the Sidekick of that Session answered for the user.
    SidekickAnswer(SessionId),
}

enum Built {
    Message(Message),
    Activity(Activity),
}

impl Entry {
    fn build(self, turn_id: TurnId) -> Built {
        let message = |role, content: &str, author| {
            Built::Message(Message {
                id: MessageId::new(),
                turn_id,
                role,
                status: MessageStatus::Completed,
                content: content.to_owned(),
                model: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                pictures: Vec::new(),
                truncated: false,
                author,
            })
        };
        match self {
            Self::User(content) => message(MessageRole::User, content, None),
            Self::Agent(content) => message(MessageRole::Agent, content, None),
            Self::SidekickMessage(sidekick) => message(
                MessageRole::User,
                "Carry on",
                Some(sidekick_author(sidekick)),
            ),
            Self::Error(text) => Built::Activity(Activity::Error {
                id: ActivityId::new(),
                turn_id,
                text: text.to_owned(),
            }),
            Self::Subagent(session_id) => Built::Activity(Activity::Subagent {
                id: ActivityId::new(),
                turn_id,
                status: ActivityStatus::Completed,
                name: "explorer".to_owned(),
                description: "Look around".to_owned(),
                model: None,
                session_id,
                brokered: false,
                duration_ms: None,
                delegated_at: None,
                origin: None,
                origin_fingerprint: None,
                workspace_path: None,
            }),
            Self::SidekickAnswer(sidekick) => Built::Activity(Activity::Questionnaire {
                id: ActivityId::new(),
                turn_id,
                questionnaire: Questionnaire {
                    id: QuestionnaireId::new(),
                    questions: Vec::new(),
                },
                outcome: QuestionnaireOutcome::Answered,
                answer: None,
                author: Some(sidekick_author(sidekick)),
                asked_at: None,
                settled_at: None,
            }),
            Self::Command(command, status) => Built::Activity(Activity::Command {
                read: None,
                id: ActivityId::new(),
                turn_id,
                status,
                command: command.to_owned(),
                cwd: None,
                output: format!("{command} printed this"),
                output_truncated: false,
                exit_status: None,
            }),
            Self::ToolCall(name) => Built::Activity(Activity::ToolCall {
                read: None,
                id: ActivityId::new(),
                turn_id,
                status: ActivityStatus::Completed,
                name: name.to_owned(),
                server: None,
                input: String::new(),
                input_truncated: false,
                output: String::new(),
                output_truncated: false,
                omitted_parts: 0,
                pictures: Vec::new(),
                progress: None,
            }),
            Self::Edit(paths) => Built::Activity(Activity::FileChange {
                id: ActivityId::new(),
                turn_id,
                status: ActivityStatus::Completed,
                changes: paths
                    .iter()
                    .map(|path| shaman_protocol::FileChange::Update {
                        path: root().join(path),
                        moved_to: None,
                    })
                    .collect(),
                diff_summary: None,
            }),
            Self::Reasoning(title) => Built::Activity(Activity::Reasoning {
                id: ActivityId::new(),
                turn_id,
                status: ActivityStatus::Completed,
                title: Some(title.to_owned()),
                content: "Weighing it up.".to_owned(),
                content_truncated: false,
                duration_ms: Some(200),
            }),
        }
    }
}

fn sidekick_author(session_id: SessionId) -> Author {
    Author::Sidekick {
        session_id,
        title: "Sidekick".to_owned(),
    }
}

fn root() -> &'static Path {
    Path::new(if cfg!(windows) { r"C:\work" } else { "/work" })
}

fn activity_ids(snapshot: &SessionSnapshot) -> Vec<ActivityId> {
    snapshot.activities.iter().map(Activity::id).collect()
}

fn message_ids(snapshot: &SessionSnapshot) -> Vec<MessageId> {
    snapshot.messages.iter().map(|message| message.id).collect()
}

fn keys(units: &[TranscriptUnit<'_>]) -> Vec<UnitKey> {
    units.iter().map(TranscriptUnit::key).collect()
}

/// What a unit is in the plan, without what it holds: whether it is a Turn's
/// disclosed work, and for a Group how many members it holds and whether it
/// is open.
#[derive(Debug, Eq, PartialEq)]
enum Shape {
    Message,
    Activity,
    Group { members: usize, expanded: bool },
    GroupMember,
    TurnMember(Box<Shape>),
    TurnFold { outcome: TurnState, folded: bool },
    Provisional,
    UnplacedVisual,
}

fn shape(unit: &TranscriptUnit<'_>) -> Shape {
    match unit {
        TranscriptUnit::Message(..) => Shape::Message,
        TranscriptUnit::Activity(_) => Shape::Activity,
        TranscriptUnit::Group {
            members, expanded, ..
        } => Shape::Group {
            members: members.len(),
            expanded: *expanded,
        },
        TranscriptUnit::GroupMember(_) => Shape::GroupMember,
        TranscriptUnit::TurnMember(unit) => Shape::TurnMember(Box::new(shape(unit))),
        TranscriptUnit::TurnFold(marker) => Shape::TurnFold {
            outcome: marker.state.clone(),
            folded: marker.folded,
        },
        TranscriptUnit::Provisional(_) => Shape::Provisional,
        TranscriptUnit::UnplacedVisual { .. } => Shape::UnplacedVisual,
    }
}

fn shapes(units: &[TranscriptUnit<'_>]) -> Vec<Shape> {
    units.iter().map(shape).collect()
}

#[test]
fn a_run_of_commands_is_one_group_keyed_by_its_first_member() {
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::User("Build it"),
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Command("cargo test", ActivityStatus::Completed),
            Entry::Command("cargo clippy", ActivityStatus::Active),
        ],
    );
    let view = View::opening_at(GroupPosture::Collapsed);
    let units = TranscriptPlanner::default().units(0, &snapshot, &[], view.disclosure());

    let commands = activity_ids(&snapshot);
    assert_eq!(
        keys(&units),
        vec![
            UnitKey::Message(message_ids(&snapshot)[0]),
            UnitKey::Group(commands[0]),
        ]
    );
    assert_eq!(
        shapes(&units),
        vec![
            Shape::Message,
            Shape::Group {
                members: 3,
                expanded: false
            }
        ]
    );
    assert!(matches!(
        units[1],
        TranscriptUnit::Group {
            kind: GroupableKind::Work,
            ..
        }
    ));
}

#[test]
fn an_expanded_group_opens_onto_its_members_each_keyed_as_itself() {
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Command("cargo test", ActivityStatus::Active),
        ],
    );
    let mut view = View::opening_at(GroupPosture::Collapsed);
    let commands = activity_ids(&snapshot);
    view.groups.expand(commands[0]);
    let units = TranscriptPlanner::default().units(0, &snapshot, &[], view.disclosure());

    assert_eq!(
        keys(&units),
        vec![
            UnitKey::Group(commands[0]),
            UnitKey::Activity(commands[0]),
            UnitKey::Activity(commands[1]),
        ]
    );
    assert_eq!(
        shapes(&units),
        vec![
            Shape::Group {
                members: 2,
                expanded: true
            },
            Shape::GroupMember,
            Shape::GroupMember,
        ]
    );
}

#[test]
fn with_grouping_off_every_activity_is_a_unit_of_its_own() {
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Command("cargo test", ActivityStatus::Active),
        ],
    );
    let view = View::opening_at(GroupPosture::Off);
    let units = TranscriptPlanner::default().units(0, &snapshot, &[], view.disclosure());

    assert_eq!(
        keys(&units),
        activity_ids(&snapshot)
            .into_iter()
            .map(UnitKey::Activity)
            .collect::<Vec<_>>()
    );
}

#[test]
fn reasoning_stays_ungrouped_breaks_work_groups_and_is_absent_while_hidden() {
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Reasoning("Planning"),
            Entry::Reasoning("Checking"),
            Entry::Command("cargo test", ActivityStatus::Active),
        ],
    );
    let mut view = View::opening_at(GroupPosture::Collapsed);
    view.settings.reasoning_visibility = ReasoningVisibility::Shown;
    let ids = activity_ids(&snapshot);
    let planner = TranscriptPlanner::default();

    assert_eq!(
        keys(&planner.units(0, &snapshot, &[], view.disclosure())),
        vec![
            UnitKey::Group(ids[0]),
            UnitKey::Activity(ids[1]),
            UnitKey::Activity(ids[2]),
            UnitKey::Group(ids[3]),
        ],
        "Reasoning never groups with itself or with work, and breaks work Groups around it"
    );

    view.settings.reasoning_visibility = ReasoningVisibility::Hidden;
    assert_eq!(
        keys(&planner.units(0, &snapshot, &[], view.disclosure())),
        vec![UnitKey::Group(ids[0])],
        "hidden Reasoning is absent from the plan and does not break the work Group"
    );
}

#[test]
fn a_settled_turn_folds_its_work_behind_a_marker_between_question_and_answer() {
    let snapshot = session(
        TurnStatus::Completed,
        vec![
            Entry::User("Build it"),
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Agent("Thinking out loud"),
            Entry::Command("cargo test", ActivityStatus::Completed),
            Entry::Agent("It builds."),
        ],
    );
    let mut view = View::opening_at(GroupPosture::Collapsed);
    let turn_id = snapshot.turns[0].id;
    let messages = message_ids(&snapshot);
    let planner = TranscriptPlanner::default();

    let units = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&units),
        vec![
            UnitKey::Message(messages[0]),
            UnitKey::TurnFold(turn_id),
            UnitKey::Message(messages[2]),
        ],
        "the question and the answer stand outside the fold, and the work hides behind it"
    );
    let TranscriptUnit::TurnFold(marker) = &units[1] else {
        unreachable!("the plan's second unit is the Turn's marker")
    };
    assert_eq!(
        (marker.state.clone(), marker.duration_ms, marker.folded),
        (TurnState::Completed, Some(3_000), true)
    );

    view.turns.toggle(turn_id);
    let commands = activity_ids(&snapshot);
    let units = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&units),
        vec![
            UnitKey::Message(messages[0]),
            UnitKey::TurnFold(turn_id),
            UnitKey::Group(commands[0]),
            UnitKey::Message(messages[1]),
            UnitKey::Group(commands[1]),
            UnitKey::Message(messages[2]),
        ],
        "opened, the marker stays where it stood and heads the work it disclosed"
    );
    assert_eq!(
        shapes(&units)[1..5],
        [
            Shape::TurnFold {
                outcome: TurnState::Completed,
                folded: false
            },
            Shape::TurnMember(Box::new(Shape::Group {
                members: 1,
                expanded: false
            })),
            Shape::TurnMember(Box::new(Shape::Message)),
            Shape::TurnMember(Box::new(Shape::Group {
                members: 1,
                expanded: false
            })),
        ]
    );
}

#[test]
fn a_turn_folds_marker_counts_the_work_it_stands_for_open_or_shut() {
    let snapshot = session(
        TurnStatus::Completed,
        vec![
            Entry::User("Build it"),
            Entry::ToolCall("read_file"),
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Reasoning("Which test?"),
            Entry::Edit(&["src/main.rs", "src/lib.rs"]),
            Entry::Command("cargo test", ActivityStatus::Failed),
            Entry::Agent("It builds."),
        ],
    );
    let mut view = View::opening_at(GroupPosture::Collapsed);
    let turn_id = snapshot.turns[0].id;
    let planner = TranscriptPlanner::default();
    let marker = |view: &View| {
        planner
            .units(0, &snapshot, &[], view.disclosure())
            .into_iter()
            .find_map(|unit| match unit {
                TranscriptUnit::TurnFold(marker) => Some(marker),
                _ => None,
            })
            .expect("the settled Turn has its marker")
    };

    let shut = marker(&view);
    assert_eq!(
        shut.counted(),
        "Worked for 3s · 1 tool · 2 commands · 1 edit",
        "kind by kind, an edit of two files one edit, and Reasoning no work"
    );
    assert_eq!(
        shut.spoken(),
        "Worked for 3 seconds, 1 tool, 2 commands, 1 edit"
    );
    assert_eq!(
        shut.label(),
        "Worked for 3s",
        "the TUI's marker counts nothing"
    );

    view.turns.toggle(turn_id);
    assert_eq!(marker(&view).work, shut.work, "open, it counts the same");

    view.settings.tool_call_visibility = shaman_protocol::ToolCallVisibility::Hidden;
    assert_eq!(
        marker(&view).counted(),
        "Worked for 3s · 2 commands · 1 edit",
        "a Tool Call the reader hides is not counted"
    );
}

#[test]
fn compact_progress_keeps_failed_work_in_the_fold_and_standalone_errors_in_view() {
    let mut snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Reasoning("How to fix it"),
            Entry::ToolCall("read_file"),
            Entry::Edit(&["src/main.rs"]),
            Entry::Command("cargo test", ActivityStatus::Failed),
            Entry::Error("Retrying the connection"),
        ],
    );
    for activity in &mut snapshot.activities {
        match activity {
            Activity::Reasoning { status, .. }
            | Activity::ToolCall { status, .. }
            | Activity::FileChange { status, .. } => *status = ActivityStatus::Failed,
            _ => {}
        }
    }
    let mut view = View::opening_at(GroupPosture::Collapsed);
    view.settings.compact_progress = true;
    view.settings.reasoning_visibility = ReasoningVisibility::Shown;
    let planner = TranscriptPlanner::default();
    let turn = snapshot.turns[0].id;
    let [reasoning, tool, edit, command, error] = &snapshot.activities[..] else {
        unreachable!("the turn holds four failed activities and a standalone error")
    };
    let error = UnitKey::Activity(error.id());

    let units = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(keys(&units), vec![UnitKey::TurnFold(turn), error]);
    let TranscriptUnit::TurnFold(marker) = &units[0] else {
        unreachable!("the first unit is the live marker")
    };
    assert_eq!(
        marker.counted(),
        "Failed cargo test · 4 failed · 1 tool · 1 command · 1 edit"
    );

    view.turns.toggle(turn);
    view.groups.expand(tool.id());
    let opened = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&opened),
        vec![
            UnitKey::TurnFold(turn),
            UnitKey::Activity(reasoning.id()),
            UnitKey::Group(tool.id()),
            UnitKey::Activity(tool.id()),
            UnitKey::Activity(edit.id()),
            UnitKey::Activity(command.id()),
            error,
        ]
    );
    for member in [tool, command] {
        assert_eq!(resolved_fold_step(&view.folds, member), FoldStep::Peek);
    }
}

#[test]
fn compact_progress_folds_subagents_and_names_them_on_the_marker() {
    let mut snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Subagent(SessionId::new()),
        ],
    );
    let mut view = View::opening_at(GroupPosture::Off);
    view.settings.compact_progress = true;
    let turn = snapshot.turns[0].id;

    for (settled_as, reads) in [
        (
            ActivityStatus::Active,
            "Running subagent explorer: Look around · 1 command",
        ),
        (
            ActivityStatus::Completed,
            "Ran subagent explorer: Look around · 1 command",
        ),
        (
            ActivityStatus::Failed,
            "Failed subagent explorer: Look around · 1 failed · 1 command",
        ),
    ] {
        let Activity::Subagent { status, .. } = &mut snapshot.activities[1] else {
            unreachable!("the second activity is the subagent")
        };
        *status = settled_as;
        let planner = TranscriptPlanner::default();
        let units = planner.units(0, &snapshot, &[], view.disclosure());
        assert_eq!(keys(&units), vec![UnitKey::TurnFold(turn)]);
        let TranscriptUnit::TurnFold(marker) = &units[0] else {
            unreachable!("the only unit is the live marker")
        };
        assert_eq!(marker.counted(), reads);
    }

    view.turns.toggle(turn);
    let planner = TranscriptPlanner::default();
    let opened = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(opened.len(), 3, "opened, the subagent's row is there again");
    assert!(matches!(opened[2].key(), UnitKey::Subagent { .. }));
}

#[test]
fn compact_progress_folds_watch_outcomes_and_answered_interventions_but_none_still_owed() {
    let watch = |status| {
        move |id, turn_id| Activity::WatchOutcome {
            id,
            turn_id,
            status,
            description: "cargo test".to_owned(),
            summary: None,
        }
    };
    let compaction = |trigger| {
        move |id, turn_id| Activity::Compaction {
            id,
            turn_id,
            status: ActivityStatus::Active,
            trigger,
            instructions: None,
            before_tokens: None,
            after_tokens: None,
            error: None,
            summary: None,
            summary_truncated: false,
        }
    };
    let approval = |outcome, follow_up_error: Option<&'static str>| {
        move |id, turn_id| Activity::Approval {
            id,
            turn_id,
            approval: shaman_protocol::Approval {
                id: shaman_protocol::ApprovalId::new(),
                subject: shaman_protocol::ApprovalSubject::Command {
                    command: "cargo publish".to_owned(),
                    cwd: None,
                    actions: Vec::new(),
                },
                reason: None,
            },
            tool_activity_id: None,
            detail_truncated: false,
            outcome,
            decision: Some(shaman_protocol::Decision::Accept),
            follow_up_error: follow_up_error.map(ToOwned::to_owned),
            asked_at: None,
        }
    };
    let questionnaire = |outcome| {
        move |id, turn_id| Activity::Questionnaire {
            id,
            turn_id,
            questionnaire: Questionnaire {
                id: QuestionnaireId::new(),
                questions: Vec::new(),
            },
            outcome,
            answer: None,
            author: None,
            asked_at: None,
            settled_at: None,
        }
    };
    use shaman_protocol::{ApprovalOutcome, CompactionTrigger, WatchOutcomeStatus};
    type Built = Box<dyn Fn(ActivityId, TurnId) -> Activity>;
    // Each beside what the marker reads, or none where its row stays in view.
    let cases: Vec<(Built, Option<&str>)> = vec![
        (
            Box::new(watch(WatchOutcomeStatus::Completed)),
            Some("\"cargo test\" completed"),
        ),
        (
            Box::new(watch(WatchOutcomeStatus::Failed)),
            Some("\"cargo test\" failed · 1 failed"),
        ),
        (
            Box::new(compaction(CompactionTrigger::Automatic)),
            Some("Compacting context"),
        ),
        (Box::new(compaction(CompactionTrigger::Manual)), None),
        (Box::new(compaction(CompactionTrigger::Scheduled)), None),
        (
            Box::new(approval(ApprovalOutcome::Decided, None)),
            Some("Approval: Accepted once"),
        ),
        (
            Box::new(approval(ApprovalOutcome::Decided, Some("it broke"))),
            None,
        ),
        (Box::new(approval(ApprovalOutcome::Pending, None)), None),
        (
            Box::new(approval(ApprovalOutcome::DeliveryUncertain, None)),
            None,
        ),
        (
            Box::new(questionnaire(QuestionnaireOutcome::Answered)),
            Some("Questionnaire: Answered"),
        ),
        (Box::new(questionnaire(QuestionnaireOutcome::Pending)), None),
        (
            Box::new(questionnaire(QuestionnaireOutcome::Withdrawn)),
            None,
        ),
    ];
    for (build, reads) in cases {
        let mut snapshot = session(TurnStatus::Active, vec![Entry::Error("replaced")]);
        let turn = snapshot.turns[0].id;
        let id = snapshot.activities[0].id();
        snapshot.activities[0] = build(id, turn);
        let mut view = View::opening_at(GroupPosture::Off);
        view.settings.compact_progress = true;
        let planner = TranscriptPlanner::default();
        let units = planner.units(0, &snapshot, &[], view.disclosure());
        let marker = match &units[..] {
            [TranscriptUnit::TurnFold(marker)] => Some(marker.counted()),
            _ => {
                assert_eq!(keys(&units), vec![UnitKey::Activity(id)]);
                None
            }
        };
        assert_eq!(marker.as_deref(), reads, "{:?}", snapshot.activities[0]);
    }
}

#[test]
fn an_answer_a_sidekick_gave_says_so_on_the_live_marker() {
    let mut snapshot = session(
        TurnStatus::Active,
        vec![Entry::SidekickAnswer(SessionId::new())],
    );
    let mut view = View::opening_at(GroupPosture::Off);
    view.settings.compact_progress = true;
    for (named, reads) in [
        ("Tidy up", "Questionnaire: Answered by sidekick · Tidy up"),
        (" ", "Questionnaire: Answered by a sidekick"),
    ] {
        let Activity::Questionnaire {
            author: Some(Author::Sidekick { title, .. }),
            ..
        } = &mut snapshot.activities[0]
        else {
            unreachable!("a Sidekick answered it")
        };
        *title = named.to_owned();
        let planner = TranscriptPlanner::default();
        let units = planner.units(0, &snapshot, &[], view.disclosure());
        let [TranscriptUnit::TurnFold(marker)] = &units[..] else {
            unreachable!("the only unit is the live marker")
        };
        assert_eq!(marker.counted(), reads);
    }
}

#[test]
fn an_active_turn_has_no_fold_with_compact_progress_off() {
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::User("Build it"),
            Entry::Command("cargo build", ActivityStatus::Active),
        ],
    );
    let view = View::opening_at(GroupPosture::Off);
    let units = TranscriptPlanner::default().units(0, &snapshot, &[], view.disclosure());

    assert_eq!(shapes(&units), vec![Shape::Message, Shape::Activity]);
}

#[test]
fn prompts_not_yet_delivered_follow_the_plan_keyed_by_their_prompt() {
    let snapshot = session(TurnStatus::Completed, vec![Entry::User("Build it")]);
    let view = View::opening_at(GroupPosture::Collapsed);
    let pending = PendingPrompt::users(InitialPrompt {
        id: PromptId::new(),
        text: "And test it".to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    });
    let units = TranscriptPlanner::default().units(0, &snapshot, &[&pending], view.disclosure());

    assert_eq!(
        keys(&units),
        vec![
            UnitKey::Message(message_ids(&snapshot)[0]),
            UnitKey::Provisional(pending.prompt.id),
        ]
    );
}

#[test]
fn the_plan_is_kept_until_the_transcript_or_what_it_is_laid_out_by_moves() {
    let mut snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Command("cargo test", ActivityStatus::Active),
        ],
    );
    let mut view = View::opening_at(GroupPosture::Collapsed);
    let commands = activity_ids(&snapshot);
    let planner = TranscriptPlanner::default();

    planner.units(0, &snapshot, &[], view.disclosure());
    planner.live_outputs(0, &snapshot, view.disclosure());
    assert_eq!(planner.plans(), 1, "drawing and the tick read one plan");

    view.folds.expand(commands[0]);
    planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        planner.plans(),
        1,
        "a Fold says how much of a unit shows, not which units there are"
    );

    view.groups.expand(commands[0]);
    planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(planner.plans(), 2, "opening a Group plans afresh");

    snapshot.revision = SessionRevision(snapshot.revision.0 + 1);
    planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(planner.plans(), 3, "a newer revision plans afresh");

    planner.units(1, &snapshot, &[], view.disclosure());
    assert_eq!(
        planner.plans(),
        4,
        "a replaced snapshot plans afresh whatever its revision"
    );

    view.settings.groups = GroupPosture::Off;
    assert_eq!(
        planner.units(1, &snapshot, &[], view.disclosure()).len(),
        2,
        "turning grouping off lays each command out alone"
    );
    assert_eq!(planner.plans(), 5, "a change of grouping plans afresh");

    let mut elsewhere = snapshot.clone();
    elsewhere.session.id = SessionId::new();
    planner.units(1, &elsewhere, &[], view.disclosure());
    assert_eq!(
        planner.plans(),
        6,
        "another Session at the same generation and revision plans afresh"
    );
}

#[test]
fn a_reading_held_does_not_stop_the_plan_moving() {
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Command("cargo test", ActivityStatus::Active),
        ],
    );
    let mut view = View::opening_at(GroupPosture::Collapsed);
    let planner = TranscriptPlanner::default();
    let held = planner.live_outputs(0, &snapshot, view.disclosure());

    view.groups.expand(snapshot.activities[0].id());
    let units = planner.units(0, &snapshot, &[], view.disclosure());

    assert!(held.is_empty());
    assert_eq!(units.len(), 3, "the Group opened onto its members");
}

#[test]
fn a_unit_that_leads_into_a_session_carries_it_in_its_key() {
    let (child, sidekick) = (SessionId::new(), SessionId::new());
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::SidekickMessage(sidekick),
            Entry::Subagent(child),
            Entry::SidekickAnswer(sidekick),
        ],
    );
    let view = View::opening_at(GroupPosture::Collapsed);
    let pending = PendingPrompt {
        prompt: InitialPrompt {
            id: PromptId::new(),
            text: "And then".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        author: Some(sidekick_author(sidekick)),
    };
    let units = TranscriptPlanner::default().units(0, &snapshot, &[&pending], view.disclosure());

    let rows = activity_ids(&snapshot);
    assert_eq!(
        keys(&units),
        vec![
            UnitKey::SidekickMessage {
                message: message_ids(&snapshot)[0],
                sidekick,
            },
            UnitKey::Subagent {
                row: rows[0],
                session_id: child,
            },
            UnitKey::SidekickAnswer {
                row: rows[1],
                sidekick,
            },
            UnitKey::SidekickPrompt {
                prompt: pending.prompt.id,
                sidekick,
            },
        ]
    );
}

#[test]
fn a_failed_turn_keeps_the_error_it_ended_on_outside_its_fold() {
    let snapshot = session(
        TurnStatus::Failed,
        vec![
            Entry::User("Build it"),
            Entry::Error("first attempt failed"),
            Entry::Command("cargo build", ActivityStatus::Failed),
            Entry::Error("the build failed"),
            Entry::Agent("I could not build it."),
        ],
    );
    let view = View::opening_at(GroupPosture::Collapsed);
    let units = TranscriptPlanner::default().units(0, &snapshot, &[], view.disclosure());

    let (messages, activities) = (message_ids(&snapshot), activity_ids(&snapshot));
    assert_eq!(
        keys(&units),
        vec![
            UnitKey::Message(messages[0]),
            UnitKey::TurnFold(snapshot.turns[0].id),
            UnitKey::Activity(activities[2]),
            UnitKey::Message(messages[1]),
        ],
        "the Errors it worked past fold away with its work, and the last stays in sight"
    );
    let TranscriptUnit::TurnFold(marker) = &units[1] else {
        unreachable!("the plan's second unit is the Turn's marker")
    };
    assert_eq!(marker.state.clone(), TurnState::Failed);
}

#[test]
fn only_an_active_command_drawn_as_a_row_of_its_own_is_seen_streaming() {
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Command("cargo test", ActivityStatus::Active),
        ],
    );
    let mut view = View::opening_at(GroupPosture::Collapsed);
    let commands = activity_ids(&snapshot);
    let planner = TranscriptPlanner::default();

    assert!(
        planner
            .live_outputs(0, &snapshot, view.disclosure())
            .is_empty(),
        "a command behind a collapsed Group's header is out of sight"
    );

    view.groups.expand(commands[0]);
    assert_eq!(
        planner
            .live_outputs(0, &snapshot, view.disclosure())
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![commands[1]],
        "opened, the Group's running member is seen, and its settled one does not stream"
    );
}

#[test]
fn a_failed_command_rests_at_its_peek_and_a_running_one_folded() {
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Command("cargo build", ActivityStatus::Failed),
            Entry::Command("cargo build", ActivityStatus::Completed),
            Entry::Command("cargo test", ActivityStatus::Active),
        ],
    );
    let [failed, completed, running] = &snapshot.activities[..] else {
        unreachable!("the fixture holds three commands")
    };
    let mut folds = TranscriptFolds::opening_at(FoldPosture::Folded);

    assert_eq!(
        [failed, completed, running].map(|activity| resolved_fold_step(&folds, activity)),
        [FoldStep::Peek, FoldStep::Folded, FoldStep::Folded]
    );

    folds.toggle_posture();
    assert_eq!(
        [failed, completed, running].map(|activity| resolved_fold_step(&folds, activity)),
        [FoldStep::Expanded, FoldStep::Expanded, FoldStep::Folded],
        "the open posture discloses what is stored, never work still running"
    );

    folds.auto_promote(running.id());
    assert_eq!(resolved_fold_step(&folds, running), FoldStep::Peek);
    folds.clear_automatic_promotions();
    assert_eq!(
        resolved_fold_step(&folds, running),
        FoldStep::Folded,
        "a promotion is given up as its command settles"
    );
}

#[test]
fn a_newer_turn_refolds_only_the_turns_the_reader_opened() {
    let (opened, folded_by_hand) = (TurnId::new(), TurnId::new());
    let mut turns = TranscriptTurnFolds::default();
    turns.toggle(opened);
    assert!(!turns.is_folded(opened));

    turns.refold_expanded_turns();
    assert!(turns.is_folded(opened));

    turns.toggle_posture();
    turns.toggle(folded_by_hand);
    turns.refold_expanded_turns();
    assert!(
        turns.is_folded(folded_by_hand) && !turns.is_folded(opened),
        "under the open posture a refold opens nothing and closes nothing"
    );
}

fn publish_visual_activity(
    turn_id: TurnId,
    visual_id: &str,
    title: &str,
    status: ActivityStatus,
) -> Activity {
    let output = format!(
        concat!(
            "{{\"visual_id\":\"{id}\",\"title\":\"{title}\",",
            "\"description\":\"Chart detailing {title} across runs.\",",
            "\"markdown_reference\":\"[{title}](shaman-visual://{id})\",",
            "\"measurements\":{{\"viewport_width\":760,\"content_width\":760,",
            "\"content_height\":420,\"captured_height\":420}},",
            "\"document_bytes\":2048,\"still_bytes\":16384}}"
        ),
        id = visual_id,
        title = title
    );
    Activity::ToolCall {
        id: ActivityId::new(),
        turn_id,
        status,
        name: shaman_protocol::PUBLISH_VISUAL_TOOL.to_owned(),
        server: Some(shaman_protocol::BROKER_SERVER_NAME.to_owned()),
        input: format!("{{\"title\":\"{title}\"}}"),
        input_truncated: false,
        output,
        output_truncated: false,
        omitted_parts: 0,
        read: None,
        pictures: Vec::new(),
        progress: None,
    }
}

fn push_visual_activity(
    snapshot: &mut SessionSnapshot,
    turn_id: TurnId,
    visual_id: &str,
    title: &str,
) -> ActivityId {
    let activity = publish_visual_activity(turn_id, visual_id, title, ActivityStatus::Completed);
    let activity_id = activity.id();
    snapshot.activities.push(activity);
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id });
    activity_id
}

fn push_msg(
    snapshot: &mut SessionSnapshot,
    turn_id: TurnId,
    role: MessageRole,
    status: MessageStatus,
    content: &str,
) -> MessageId {
    let message_id = MessageId::new();
    snapshot.messages.push(Message {
        id: message_id,
        turn_id,
        role,
        status,
        model: None,
        content: content.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        pictures: Vec::new(),
        truncated: false,
        author: None,
    });
    snapshot
        .transcript
        .push(TranscriptItem::Message { message_id });
    message_id
}

#[test]
fn unplaced_visuals_append_below_answer_outside_fold_and_with_hidden_tool_calls() {
    let mut snapshot = session(TurnStatus::Completed, vec![]);
    let turn_id = snapshot.turns[0].id;
    let prompt_id = push_msg(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Compare builds",
    );
    let pub_a = push_visual_activity(
        &mut snapshot,
        turn_id,
        "vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "First chart",
    );
    let pub_b = push_visual_activity(
        &mut snapshot,
        turn_id,
        "vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "Second chart",
    );
    let answer_id = push_msg(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Builds improved after caching.",
    );

    let planner = TranscriptPlanner::default();
    let mut view = View::opening_at(GroupPosture::Collapsed);

    // Folded Turn: prompt, TurnFold marker, final answer, then both unplaced visuals in publication order.
    let folded_units = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&folded_units),
        vec![
            UnitKey::Message(prompt_id),
            UnitKey::TurnFold(turn_id),
            UnitKey::Message(answer_id),
            UnitKey::UnplacedVisual(pub_a),
            UnitKey::UnplacedVisual(pub_b),
        ]
    );
    assert_eq!(
        shapes(&folded_units),
        vec![
            Shape::Message,
            Shape::TurnFold {
                outcome: TurnState::Completed,
                folded: true,
            },
            Shape::Message,
            Shape::UnplacedVisual,
            Shape::UnplacedVisual,
        ]
    );

    // Expanding the Turn Fold discloses the compact tool calls inside the fold
    // while keeping both unplaced visuals stably outside below the answer.
    let revisions = crate::session::EntryRevisions::default();
    let folded_rows = planner
        .rows(0, &snapshot, &revisions, &[], view.disclosure())
        .rows()
        .iter()
        .map(|row| row.key)
        .collect::<Vec<_>>();
    let keys_version_before = planner
        .rows(0, &snapshot, &revisions, &[], view.disclosure())
        .keys_version();

    view.turns.toggle(turn_id);
    let expanded_rows = planner
        .rows(0, &snapshot, &revisions, &[], view.disclosure())
        .rows()
        .iter()
        .map(|row| row.key)
        .collect::<Vec<_>>();
    let keys_version_after = planner
        .rows(0, &snapshot, &revisions, &[], view.disclosure())
        .keys_version();
    assert_eq!(folded_rows, expanded_rows);
    assert_eq!(
        keys_version_before, keys_version_after,
        "toggling a Turn Fold preserves row keys around unplaced visuals"
    );

    // Hiding Tool Calls hides the publish_visual tool calls (and empty Turn Fold)
    // while keeping both unplaced visuals visible below the answer.
    view.settings.tool_call_visibility = shaman_protocol::ToolCallVisibility::Hidden;
    let hidden_units = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&hidden_units),
        vec![
            UnitKey::Message(prompt_id),
            UnitKey::Message(answer_id),
            UnitKey::UnplacedVisual(pub_a),
            UnitKey::UnplacedVisual(pub_b),
        ]
    );
}

#[test]
fn placed_visual_in_final_answer_avoids_duplicate_while_folded_or_superseded_work_preserves_fallback()
 {
    let mut snapshot = session(TurnStatus::Completed, vec![]);
    let turn_id = snapshot.turns[0].id;
    let prompt_id = push_msg(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Show latency",
    );
    let pub_a = push_visual_activity(
        &mut snapshot,
        turn_id,
        "vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "Chart A",
    );
    let pub_b = push_visual_activity(
        &mut snapshot,
        turn_id,
        "vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "Chart B",
    );
    // Intermediate message placed Chart A, then superseded message placed Chart A too;
    // actual final answer placed ONLY Chart B.
    let _intermediate = push_msg(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Interim look: [Chart A](shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)",
    );
    let _superseded = push_msg(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Superseded,
        "Passed over: [Chart A](shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)",
    );
    let final_answer = push_msg(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Summary:\n\n[Chart B](shaman-visual://vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb)",
    );

    let planner = TranscriptPlanner::default();
    let view = View::opening_at(GroupPosture::Collapsed);
    let units = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&units),
        vec![
            UnitKey::Message(prompt_id),
            UnitKey::TurnFold(turn_id),
            UnitKey::Message(final_answer),
            UnitKey::UnplacedVisual(pub_a),
        ],
        "Chart A must not vanish when intermediate/superseded work folds; Chart B must not duplicate; actual final answer stays in place"
    );
    let _ = pub_b;
}

#[test]
fn opening_turn_fold_suppresses_duplicate_unplaced_fallback_for_disclosed_visual() {
    let mut snapshot = session(TurnStatus::Completed, vec![]);
    let turn_id = snapshot.turns[0].id;
    let prompt_id = push_msg(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Compare charts",
    );
    let pub_a = push_visual_activity(
        &mut snapshot,
        turn_id,
        "vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "Chart A",
    );
    let pub_b = push_visual_activity(
        &mut snapshot,
        turn_id,
        "vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "Chart B",
    );
    let pub_c = push_visual_activity(
        &mut snapshot,
        turn_id,
        "vis_cccccccccccccccccccccccccccccccc",
        "Chart C",
    );
    let intermediate = push_msg(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Draft:\n\n[Chart A](shaman-visual://vis_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)",
    );
    let final_answer = push_msg(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Final:\n\n[Chart B](shaman-visual://vis_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb)",
    );

    let planner = TranscriptPlanner::default();
    let mut view = View::opening_at(GroupPosture::Collapsed);

    // Fold closed: Chart A (hidden in interim) and Chart C (never placed) both
    // appear as unplaced fallbacks; Chart B is already in the final answer.
    let closed_units = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&closed_units),
        vec![
            UnitKey::Message(prompt_id),
            UnitKey::TurnFold(turn_id),
            UnitKey::Message(final_answer),
            UnitKey::UnplacedVisual(pub_a),
            UnitKey::UnplacedVisual(pub_c),
        ]
    );

    // Toggle Turn Fold open: interim message is disclosed inline, so Chart A's
    // fallback disappears (no duplicate), while Chart C remains unplaced.
    view.turns.toggle(turn_id);
    let open_units = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&open_units),
        vec![
            UnitKey::Message(prompt_id),
            UnitKey::TurnFold(turn_id),
            UnitKey::Group(pub_a),
            UnitKey::Message(intermediate),
            UnitKey::Message(final_answer),
            UnitKey::UnplacedVisual(pub_c),
        ],
        "opening the turn fold discloses Chart A inline and suppresses its duplicate fallback, while unplaced Chart C stays visible"
    );

    // With tool calls hidden while the fold is open, interim message is still
    // disclosed so Chart A stays suppressed and Chart C stays visible.
    view.settings.tool_call_visibility = shaman_protocol::ToolCallVisibility::Hidden;
    let open_hidden_tools = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&open_hidden_tools),
        vec![
            UnitKey::Message(prompt_id),
            UnitKey::TurnFold(turn_id),
            UnitKey::Message(intermediate),
            UnitKey::Message(final_answer),
            UnitKey::UnplacedVisual(pub_c),
        ]
    );

    // Folding the turn back closed restores Chart A's fallback row.
    view.turns.toggle(turn_id);
    let refolded_units = planner.units(0, &snapshot, &[], view.disclosure());
    assert_eq!(
        keys(&refolded_units),
        vec![
            UnitKey::Message(prompt_id),
            UnitKey::TurnFold(turn_id),
            UnitKey::Message(final_answer),
            UnitKey::UnplacedVisual(pub_a),
            UnitKey::UnplacedVisual(pub_c),
        ]
    );

    // Open-by-default Turn Fold posture starts without duplicating Chart A.
    let mut open_default = View::opening_at(GroupPosture::Collapsed);
    open_default.turns.toggle_posture();
    let open_default_units = planner.units(0, &snapshot, &[], open_default.disclosure());
    assert!(
        !keys(&open_default_units).contains(&UnitKey::UnplacedVisual(pub_a)),
        "open-by-default turn fold must not duplicate Chart A"
    );
    assert!(
        keys(&open_default_units).contains(&UnitKey::UnplacedVisual(pub_c)),
        "unplaced Chart C stays visible when turn fold is open by default"
    );
    let _ = pub_b;
}

#[test]
fn failed_and_interrupted_turns_append_unplaced_visuals_at_turn_end() {
    // Interrupted turn with a partial link cut off mid-stream.
    let mut interrupted = session(TurnStatus::Interrupted, vec![]);
    let t_int = interrupted.turns[0].id;
    let prompt_id = push_msg(
        &mut interrupted,
        t_int,
        MessageRole::User,
        MessageStatus::Completed,
        "Plot metrics",
    );
    let pub_int = push_visual_activity(
        &mut interrupted,
        t_int,
        "vis_cccccccccccccccccccccccccccccccc",
        "Partial stream chart",
    );
    let partial_msg = push_msg(
        &mut interrupted,
        t_int,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Here it is:\n\n[Partial stream chart](shaman-visual://vis_cccccccccccccccc",
    );

    let planner = TranscriptPlanner::default();
    let view = View::opening_at(GroupPosture::Collapsed);
    let units = planner.units(0, &interrupted, &[], view.disclosure());
    assert_eq!(
        keys(&units),
        vec![
            UnitKey::Message(prompt_id),
            UnitKey::TurnFold(t_int),
            UnitKey::Message(partial_msg),
            UnitKey::UnplacedVisual(pub_int),
        ],
        "partial link on interruption does not suppress the unplaced visual fallback"
    );

    // Failed turn with error after publication and no final answer.
    let mut failed = session(TurnStatus::Failed, vec![]);
    let t_fail = failed.turns[0].id;
    let prompt_fail = push_msg(
        &mut failed,
        t_fail,
        MessageRole::User,
        MessageStatus::Completed,
        "Plot metrics",
    );
    let pub_fail = push_visual_activity(
        &mut failed,
        t_fail,
        "vis_dddddddddddddddddddddddddddddddd",
        "Before failure",
    );
    let err_id = ActivityId::new();
    failed.activities.push(Activity::Error {
        id: err_id,
        turn_id: t_fail,
        text: "Turn aborted".to_owned(),
    });
    failed.transcript.push(TranscriptItem::Activity {
        activity_id: err_id,
    });

    let units = planner.units(0, &failed, &[], view.disclosure());
    assert_eq!(
        keys(&units),
        vec![
            UnitKey::Message(prompt_fail),
            UnitKey::TurnFold(t_fail),
            UnitKey::Activity(err_id),
            UnitKey::UnplacedVisual(pub_fail),
        ],
        "failed turn places unplaced visual at the end of the turn after the terminal error"
    );
}

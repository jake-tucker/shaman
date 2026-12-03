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
    ActivityVisibility, FoldStep, GroupableKind, Grouping, PendingPrompt, SettledTurn,
    TranscriptDisclosure, TranscriptFolds, TranscriptGroups, TranscriptPlanner,
    TranscriptTurnFolds, TranscriptUnit, UnitKey, resolved_fold_step,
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
            visibility: ActivityVisibility::of(&self.settings),
            grouping: Grouping::of(&self.settings),
        }
    }
}

/// A Session in its first Turn, which stands as `status`, holding `entries`
/// in the order they were written.
fn session(status: TurnStatus, entries: Vec<Entry>) -> SessionSnapshot {
    let turn_id = TurnId::new();
    let mut snapshot = SessionSnapshot {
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
        current_model: None,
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
    /// The row recording a Sidekick began a Subsession.
    Subsession(SessionId),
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
            }),
            Self::Subsession(session_id) => Built::Activity(Activity::Subsession {
                id: ActivityId::new(),
                turn_id,
                session_id,
                origin: None,
                origin_fingerprint: None,
                title: "A side quest".to_owned(),
                prompt: "Go and look".to_owned(),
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
    TurnFold { outcome: SettledTurn, folded: bool },
    Provisional,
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
            outcome: marker.outcome,
            folded: marker.folded,
        },
        TranscriptUnit::Provisional(_) => Shape::Provisional,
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
fn reasoning_is_its_own_run_and_absent_while_the_reader_hides_it() {
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::Reasoning("Planning"),
            Entry::Command("cargo build", ActivityStatus::Active),
        ],
    );
    let mut view = View::opening_at(GroupPosture::Collapsed);
    view.settings.reasoning_visibility = ReasoningVisibility::Shown;
    let ids = activity_ids(&snapshot);
    let planner = TranscriptPlanner::default();

    assert_eq!(
        keys(&planner.units(0, &snapshot, &[], view.disclosure())),
        vec![UnitKey::Group(ids[0]), UnitKey::Group(ids[1])],
        "Reasoning never joins a work Group"
    );

    view.settings.reasoning_visibility = ReasoningVisibility::Hidden;
    assert_eq!(
        keys(&planner.units(0, &snapshot, &[], view.disclosure())),
        vec![UnitKey::Group(ids[1])],
        "hidden Reasoning is absent from the plan"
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
    let TranscriptUnit::TurnFold(marker) = units[1] else {
        unreachable!("the plan's second unit is the Turn's marker")
    };
    assert_eq!(
        (marker.outcome, marker.duration_ms, marker.folded),
        (SettledTurn::Completed, Some(3_000), true)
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
                outcome: SettledTurn::Completed,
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
fn an_active_turn_has_no_fold() {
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
    let (child, subsession, sidekick) = (SessionId::new(), SessionId::new(), SessionId::new());
    let snapshot = session(
        TurnStatus::Active,
        vec![
            Entry::SidekickMessage(sidekick),
            Entry::Subagent(child),
            Entry::Subsession(subsession),
            Entry::SidekickAnswer(sidekick),
        ],
    );
    let view = View::opening_at(GroupPosture::Collapsed);
    let pending = PendingPrompt {
        prompt: InitialPrompt {
            id: PromptId::new(),
            text: "And then".to_owned(),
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
            UnitKey::Subsession {
                row: rows[1],
                session_id: subsession,
            },
            UnitKey::SidekickAnswer {
                row: rows[2],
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
    let TranscriptUnit::TurnFold(marker) = units[1] else {
        unreachable!("the plan's second unit is the Turn's marker")
    };
    assert_eq!(marker.outcome, SettledTurn::Failed);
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

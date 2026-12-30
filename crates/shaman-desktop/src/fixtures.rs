//! Sessions with no Server behind them, which the scenes pose the window in and the tests feed it: compiled where the
//! scenes are, in debug and test builds only, so a released executable holds no fake Sessions.

use std::path::PathBuf;

use shaman_client_model::{entrance::ClientEvent, events::ManagedEvent};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, AppearanceMode, CheckoutAssociation, CheckoutId,
    CheckoutKind, CheckoutRevision, CheckoutStateChanged, CheckoutSummary, EffectiveSettings,
    ExecutionDirectory, FileChange, FileChangeDiffSummary, FileChangeDiffs, FileDiff,
    FileDiffSummary, Message, MessageId, MessageRole, MessageStatus, ModelAvailability, Origin,
    RepositoryId, Session, SessionId, SessionListItem, SessionReference, SessionRevision,
    SessionSnapshot, SessionStatus, SessionSummary, SessionTimestamp, SettingsSnapshot,
    SourceControlAvailability, TranscriptItem, Turn, TurnId, TurnStatus, Workspace,
};
use shaman_protocol::{
    ApprovalId, LatestTurnStatus, QuestionnaireId, SessionStanding, UnreadableSessionSummary,
};

use crate::window::Window;

pub(crate) mod forge;
pub(crate) mod issues;
pub(crate) mod pr;
pub(crate) mod remote_tree;

/// Where the fixtures' Sessions work: a path absolute on the platform the build runs on.
pub(crate) fn workspace() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\Users\someone\work")
    } else {
        PathBuf::from("/Users/someone/work")
    }
}

/// A Session with nothing in it, at rest.
pub(crate) fn session() -> Session {
    Session {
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
        status: SessionStatus::Idle,
        working_since: None,
        monitoring_since: None,
        parent: None,
        remote_parent: None,
    }
}

/// A minute, in the milliseconds a Session's timestamps are measured in.
pub(crate) const MINUTE: u64 = 60_000;

/// The moment `ago` milliseconds before `now`.
pub(crate) fn before(now: SessionTimestamp, ago: u64) -> SessionTimestamp {
    SessionTimestamp(now.0.saturating_sub(ago))
}

/// `session` as a listing names it, titled `title`, as of the wall clock's now: see [`listed_at`].
#[cfg(test)]
pub(crate) fn listed(session: &Session, title: &str) -> SessionListItem {
    listed_at(session, title, SessionTimestamp::now())
}

/// `session` as a listing names it as of `now`, titled `title`: begun an hour before and last moving two minutes
/// before, so it stands among the active. A listing of several is stamped from one `now`, so no two are told apart by
/// the moments the clock was read at.
pub(crate) fn listed_at(session: &Session, title: &str, now: SessionTimestamp) -> SessionListItem {
    SessionListItem::Readable(Box::new(SessionSummary {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        checkout_state: None,
        session: session.clone(),
        title: title.to_owned(),
        title_pending: false,
        icon: None,
        settled_at: None,
        standing_inputs: Default::default(),
        total_usage: None,
        own_cost: None,
        created_at: before(now, 60 * MINUTE),
        updated_at: before(now, 2 * MINUTE),
    }))
}

/// The summary a readable listed Session carries, to pose it.
pub(crate) fn summary_of(item: &mut SessionListItem) -> &mut SessionSummary {
    match item {
        SessionListItem::Readable(summary) => summary,
        SessionListItem::Unreadable(_) => {
            panic!("an unreadable Session carries no summary to pose")
        }
    }
}

/// `item` standing as `standing` says as of `now`, as its listing would carry it.
pub(crate) fn standing(
    mut item: SessionListItem,
    standing: SessionStanding,
    now: SessionTimestamp,
) -> SessionListItem {
    let summary = summary_of(&mut item);
    let settled = |status| {
        Some(LatestTurnStatus {
            status,
            settled_at: Some(before(now, MINUTE)),
        })
    };
    match standing {
        SessionStanding::NeedsIntervention(waiting) => {
            let inputs = &mut summary.standing_inputs;
            for _ in 0..waiting.approvals {
                inputs.pending_approvals.push(ApprovalId::new());
            }
            for _ in 0..waiting.questionnaires {
                inputs.pending_questionnaires.push(QuestionnaireId::new());
            }
        }
        SessionStanding::Working => {
            summary.session.working_since = Some(before(now, 4 * MINUTE + 12_000))
        }
        SessionStanding::Monitoring => {
            summary.session.monitoring_since = Some(before(now, 18 * MINUTE))
        }
        SessionStanding::Failed => {
            summary.standing_inputs.latest_turn = settled(TurnStatus::Failed)
        }
        SessionStanding::Done => {
            summary.standing_inputs.latest_turn = settled(TurnStatus::Completed)
        }
    }
    item
}

/// `item` set aside by its reader `days` days before `now`.
pub(crate) fn set_aside(
    mut item: SessionListItem,
    days: u64,
    now: SessionTimestamp,
) -> SessionListItem {
    let summary = summary_of(&mut item);
    summary.settled_at = Some(before(now, days * 24 * 60 * MINUTE));
    item
}

/// `item` working in a main Worktree its listing reads as standing on `branch`.
pub(crate) fn on_branch(mut item: SessionListItem, branch: &str) -> SessionListItem {
    let summary = summary_of(&mut item);
    summary.checkout_state = Some(CheckoutSummary {
        association: worktree(workspace(), CheckoutKind::Main),
        revision: Some(CheckoutRevision::Branch {
            name: branch.to_owned(),
            commit: Some("0123456789abcdef".to_owned()),
        }),
        availability: SourceControlAvailability::Available,
    });
    item
}

/// A Session the Client could not read, titled `title`.
pub(crate) fn unreadable(session: &Session, title: &str, now: SessionTimestamp) -> SessionListItem {
    let SessionListItem::Readable(summary) = listed_at(session, title, now) else {
        unreachable!("a listed Session is readable")
    };
    SessionListItem::Unreadable(UnreadableSessionSummary {
        id: summary.session.id,
        title: summary.title,
        created_at: summary.created_at,
        updated_at: summary.updated_at,
        workspace: Some(summary.session.workspace),
    })
}

/// `session`'s snapshot, titled `title`, holding nothing yet.
pub(crate) fn snapshot(session: &Session, title: &str) -> SessionSnapshot {
    SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: title.to_owned(),
        title_pending: false,
        icon: None,
        session: session.clone(),
        revision: SessionRevision::INITIAL,
        prompts: Vec::new(),
        turns: Vec::new(),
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
    }
}

/// A Turn at `status`.
pub(crate) fn turn(status: TurnStatus) -> Turn {
    Turn {
        id: TurnId::new(),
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
    }
}

/// Puts a Message of `role` saying `content` at the foot of `snapshot`, in its Turn `turn_id`, at `status`, and
/// answers its id.
pub(crate) fn say(
    snapshot: &mut SessionSnapshot,
    turn_id: TurnId,
    role: MessageRole,
    status: MessageStatus,
    content: &str,
) -> MessageId {
    let id = MessageId::new();
    snapshot.messages.push(Message {
        id,
        turn_id,
        role,
        status,
        content: content.to_owned(),
        model: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        truncated: false,
        pictures: Vec::new(),
        author: None,
    });
    snapshot
        .transcript
        .push(TranscriptItem::Message { message_id: id });
    id
}

/// The words of the Prompt [`invoked`] puts in a Transcript, and the Skills it invokes in them.
pub(crate) const INVOKING: (&str, [&str; 2]) = (
    "Check this diff with $review, then run $lint before merging",
    ["$review", "$lint"],
);

/// Puts a settled Turn at the foot of `snapshot` whose Prompt, [`INVOKING`]'s words, invokes its Skills, and answers
/// that Prompt's Message.
pub(crate) fn invoked(snapshot: &mut SessionSnapshot) -> MessageId {
    let (said, skills) = INVOKING;
    let settled = turn(TurnStatus::Completed);
    let id = say(
        snapshot,
        settled.id,
        MessageRole::User,
        MessageStatus::Completed,
        said,
    );
    let message = snapshot
        .messages
        .iter_mut()
        .find(|message| message.id == id)
        .expect("the Prompt was just said");
    message.skill_invocations = skills
        .iter()
        .map(|written| {
            let start = said.find(written).expect("the Prompt writes each Skill");
            let name = &written[1..];
            shaman_protocol::SkillInvocation {
                skill_id: shaman_protocol::SkillId::new(format!("skill:{name}")),
                name: name.to_owned(),
                scope: None,
                span: shaman_protocol::TextSpan::from(start..start + written.len()),
            }
        })
        .collect();
    say(
        snapshot,
        settled.id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "The diff reads cleanly, and lint passes.",
    );
    snapshot.turns.push(settled);
    id
}

/// Puts `activity` at the foot of `snapshot`'s Transcript.
pub(crate) fn act(snapshot: &mut SessionSnapshot, activity: Activity) -> ActivityId {
    let id = activity.id();
    snapshot
        .transcript
        .push(TranscriptItem::Activity { activity_id: id });
    snapshot.activities.push(activity);
    id
}

/// A command of `turn_id`'s that ran `command` and stands at `status`.
pub(crate) fn command(turn_id: TurnId, command: &str, status: ActivityStatus) -> Activity {
    Activity::Command {
        read: None,
        id: ActivityId::new(),
        turn_id,
        status,
        command: command.to_owned(),
        cwd: None,
        output: format!("{command}\n   Compiling shaman-desktop\n    Finished in 1.2s"),
        output_truncated: false,
        exit_status: (status != ActivityStatus::Active).then_some(0),
    }
}

/// A Tool Call of `turn_id`'s, of the Tool `name` given `input`, settled.
pub(crate) fn tool_call(turn_id: TurnId, name: &str, input: &str) -> Activity {
    Activity::ToolCall {
        read: None,
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        name: name.to_owned(),
        server: None,
        input: input.to_owned(),
        input_truncated: false,
        output: "Read 120 lines".to_owned(),
        output_truncated: false,
        omitted_parts: 0,
        pictures: Vec::new(),
        progress: None,
    }
}

/// A Tool Call of `turn_id`'s reading the file `file`, its input rendered as Shaman renders `{"path": file}`, that
/// read what `content` says, its lines as they stand, as its Provider says.
pub(crate) fn read(turn_id: TurnId, file: &str, content: &str) -> Activity {
    let mut read = tool_call(turn_id, "read_file", &format!("path={file}"));
    if let Activity::ToolCall {
        output,
        read: reads,
        ..
    } = &mut read
    {
        *output = content.to_owned();
        *reads = Some(shaman_protocol::FileRead {
            path: PathBuf::from(file),
            layout: shaman_protocol::ReadLayout::Plain,
        });
    }
    read
}

/// A command of `turn_id`'s, settled, whose output names colours every way a terminal's may: the 16 ANSI colours by
/// number, plain and then bright and bold, the backgrounds, one of the other 240, and one given outright, with italic,
/// underline, dim and reversed text.
pub(crate) fn coloured(turn_id: TurnId) -> Activity {
    let mut ran = command(
        turn_id,
        "cargo test --color always",
        ActivityStatus::Completed,
    );
    let names = [
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    ];
    let mut said = String::new();
    for (shift, form) in [(30, "plain"), (90, "bright")] {
        said.push_str(&format!("{form:<7}"));
        for (n, name) in names.iter().enumerate() {
            said.push_str(&format!(" \x1b[{}m{name}\x1b[0m", shift + n));
        }
        said.push('\n');
    }
    said.push_str("bold   ");
    for (n, name) in names.iter().enumerate() {
        said.push_str(&format!(" \x1b[1;{}m{name}\x1b[0m", 30 + n));
    }
    said.push('\n');
    said.push_str("back   ");
    for n in 0..8 {
        said.push_str(&format!(" \x1b[{}m  {n}  \x1b[0m", 40 + n));
    }
    said.push('\n');
    said.push_str(concat!(
        "\x1b[38;5;208m208 of the 256\x1b[0m \x1b[38;2;64;160;255mgiven outright\x1b[0m ",
        "\x1b[3mitalic\x1b[0m \x1b[4munderlined\x1b[0m \x1b[2mdim\x1b[0m \x1b[7mreversed\x1b[0m\n",
        "\x1b[1;32mtest result: ok.\x1b[0m 12 passed; \x1b[31m0 failed\x1b[0m\n",
    ));
    if let Activity::Command { output, .. } = &mut ran {
        *output = said;
    }
    ran
}

/// What the fixtures' file read reads: a Rust file's head.
pub(crate) const READ: &str = "//! The Transcript.\n\nuse std::rc::Rc;\n\n/// The widest the column grows.\npub(crate) const COLUMN: f32 = 760.0;\n";

/// A File Change of `turn_id`'s editing the file `file` in the fixtures' Workspace, settled, with a kept diff.
pub(crate) fn edit(turn_id: TurnId, file: &str) -> Activity {
    let path = workspace().join(file);
    Activity::FileChange {
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        changes: vec![FileChange::Update {
            path: path.clone(),
            moved_to: None,
        }],
        diff_summary: Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![FileDiffSummary::kept(path, 2, 1)],
        }),
    }
}

/// A File Change of `turn_id`'s editing `file` in the fixtures' Workspace, settled, with a patch too large to keep.
pub(crate) fn edit_too_large(turn_id: TurnId, file: &str) -> Activity {
    let path = workspace().join(file);
    Activity::FileChange {
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Completed,
        changes: vec![FileChange::Update {
            path: path.clone(),
            moved_to: None,
        }],
        diff_summary: Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![FileDiffSummary::not_kept_because(
                path,
                812,
                340,
                shaman_protocol::DiffNotKept::TooLarge,
            )],
        }),
    }
}

/// A realistic unified patch for `file` under the fixtures' Workspace, in the Server's header format.
pub(crate) fn edit_patch(file: &str) -> String {
    let path = workspace().join(file);
    let header = path.to_string_lossy().replace('\\', "/");
    format!(
        "--- a/{header}\n\
         +++ b/{header}\n\
         @@ -1,5 +1,6 @@\n \
         //! The Transcript.\n \
         \n \
         use std::rc::Rc;\n \
         \n\
         -pub(crate) const COLUMN: f32 = 720.0;\n\
         +/// The widest the column grows.\n\
         +pub(crate) const COLUMN: f32 = 760.0;\n"
    )
}

/// Delivers the fixtures' patch for `file` to `window`'s model for `activity_id` as a
/// [`ClientEvent::FileChangeDiffsRead`] answer and syncs the window's diff views.
pub(crate) fn deliver_edit_diff(window: &mut Window, activity_id: ActivityId, file: &str) {
    let Some(session) = window.model.open().reference().cloned() else {
        return;
    };
    let path = workspace().join(file);
    let _ = window.model.apply(ClientEvent::FileChangeDiffsRead {
        session,
        activity_id,
        revision: 1,
        result: Ok(FileChangeDiffs {
            revision: 1,
            files: vec![FileDiff {
                path,
                patch: edit_patch(file),
            }],
        }),
    });
    window.sync_diffs();
}

/// A Turn that settled after 48 seconds of work, put at the foot of `snapshot`: its Prompt, a Tool Call, a command
/// and an edit, then its answer in Markdown with a link. Answers the Turn and its work, in the order done.
pub(crate) fn worked(snapshot: &mut SessionSnapshot) -> (TurnId, [ActivityId; 3]) {
    let mut settled = turn(TurnStatus::Completed);
    settled.started_at = Some(SessionTimestamp(1_000));
    settled.settled_at = Some(SessionTimestamp(49_000));
    say(
        snapshot,
        settled.id,
        MessageRole::User,
        MessageStatus::Completed,
        "Fold the Turn's work away",
    );
    let work = [
        act(snapshot, read(settled.id, "src/transcript.rs", READ)),
        act(
            snapshot,
            command(settled.id, "cargo test", ActivityStatus::Completed),
        ),
        act(snapshot, edit(settled.id, "src/transcript.rs")),
    ];
    say(
        snapshot,
        settled.id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "The work now stands behind its **fold**. Its spring glides.\n\n[Rune](https://example.com/rune)",
    );
    snapshot.turns.push(settled);
    (settled_id(snapshot), work)
}

/// A conversation of `turns` Turns, each a question and its answer, all of them settled: what stands before a Turn
/// put after it.
pub(crate) fn settled_conversation(snapshot: &mut SessionSnapshot, turns: usize) {
    conversation(snapshot, turns.saturating_sub(1));
    let last = snapshot.turns.last_mut().expect("a Turn stands");
    last.status = TurnStatus::Completed;
    last.settled_at = last.started_at;
    for message in &mut snapshot.messages {
        message.status = MessageStatus::Completed;
    }
    snapshot.session.status = SessionStatus::Idle;
}

/// The latest Turn of `snapshot`.
fn settled_id(snapshot: &SessionSnapshot) -> TurnId {
    snapshot.turns.last().expect("a Turn stands").id
}

/// A Turn still working, put at the foot of `snapshot`: its Prompt, then a Group of a command done and one running.
/// Answers the Turn and its two commands.
pub(crate) fn still_working(snapshot: &mut SessionSnapshot) -> (TurnId, [ActivityId; 2]) {
    let working = turn(TurnStatus::Active);
    say(
        snapshot,
        working.id,
        MessageRole::User,
        MessageStatus::Completed,
        "Build it and test it",
    );
    let work = [
        act(
            snapshot,
            command(working.id, "cargo build", ActivityStatus::Completed),
        ),
        act(
            snapshot,
            command(working.id, "cargo test", ActivityStatus::Active),
        ),
    ];
    snapshot.turns.push(working);
    snapshot.session.status = SessionStatus::Active;
    (settled_id(snapshot), work)
}

/// A conversation of `turns` settled Turns, each a question and its answer, and one more whose answer is still
/// streaming in at the foot, answering that answer's id.
pub(crate) fn conversation(snapshot: &mut SessionSnapshot, turns: usize) -> MessageId {
    for at in 1..=turns {
        let settled = turn(TurnStatus::Completed);
        say(
            snapshot,
            settled.id,
            MessageRole::User,
            MessageStatus::Completed,
            &format!("Question {at}: what does the module at step {at} do?"),
        );
        say(
            snapshot,
            settled.id,
            MessageRole::Agent,
            MessageStatus::Completed,
            &format!(
                "Answer {at}: it reads what the Server says and lands it in the model, one event at a time, \
                 so the view draws from one place and nothing it shows is held anywhere else."
            ),
        );
        snapshot.turns.push(settled);
    }
    let working = turn(TurnStatus::Active);
    say(
        snapshot,
        working.id,
        MessageRole::User,
        MessageStatus::Completed,
        "And the window?",
    );
    let answer = say(
        snapshot,
        working.id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        "The window draws the rows the model keeps",
    );
    snapshot.turns.push(working);
    snapshot.session.status = SessionStatus::Active;
    answer
}

/// The model takes Settings whose `appearance.mode` says `mode`, as its Server's would land, with no frame forced:
/// a scene sets state, and the frame is the window's to force as Settings land.
pub(crate) fn settled(window: &mut Window, mode: AppearanceMode) {
    let _ = window
        .model
        .apply(settings_event(|settings| settings.appearance.mode = mode));
}

/// Settings as a Server pushes them, as `edit` leaves their defaults.
pub(crate) fn settings_pushed(edit: impl FnOnce(&mut EffectiveSettings)) -> ManagedEvent {
    let mut snapshot = SettingsSnapshot::default();
    edit(&mut snapshot.settings);
    ManagedEvent::SettingsSnapshot(snapshot)
}

/// Settings as a Server pushes them, as `edit` leaves their defaults, for the model to take.
pub(crate) fn settings_event(edit: impl FnOnce(&mut EffectiveSettings)) -> ClientEvent {
    ClientEvent::Lifecycle {
        event: Box::new(settings_pushed(edit)),
        moment: std::time::Instant::now(),
    }
}

/// Settings snapshot (effective values, pinned Config Document map, diagnostics) as a Server pushes it.
pub(crate) fn settings_snapshot_event(edit: impl FnOnce(&mut SettingsSnapshot)) -> ClientEvent {
    let mut snapshot = SettingsSnapshot::default();
    edit(&mut snapshot);
    ClientEvent::Lifecycle {
        event: Box::new(ManagedEvent::SettingsSnapshot(snapshot)),
        moment: std::time::Instant::now(),
    }
}

/// The listing the window's model holds is `sessions`, as the Server the reader is working on answered the window's ask
/// for them, and none of any other's.
pub(crate) fn listing(window: &mut Window, sessions: Vec<SessionListItem>) {
    let there = window.model.landing_origin().clone();
    let sidebar = window.model.sidebar_mut();
    sidebar.ask_for_sessions();
    for request in sidebar.take_listing_requests() {
        let held = if *request.origin() == there {
            sessions.clone()
        } else {
            Vec::new()
        };
        sidebar.load(&request, held);
    }
}

/// The window's model carried into the Session `session_id`, as the reader opening it does, nothing of it read yet;
/// answers where it is carried.
pub(crate) fn on_its_way(window: &mut Window, session_id: SessionId) -> SessionReference {
    let reference = window.model.on_landing_origin(session_id);
    let _ = window.model.apply(ClientEvent::Reader(
        shaman_client_model::entrance::ReaderAct::OpenSession(
            reference.clone(),
            std::time::Instant::now(),
        ),
    ));
    reference
}

/// The window's model has `snapshot` open, as its Server answered the window's opening it.
pub(crate) fn open(window: &mut Window, snapshot: SessionSnapshot) {
    on_its_way(window, snapshot.session.id);
    let _ = window.model.apply(ClientEvent::SessionAttached {
        snapshot: Box::new(snapshot),
        moment: std::time::Instant::now(),
    });
}

/// A Worktree at `root`, of the kind `kind`, as a Session working in it is associated with it.
pub(crate) fn worktree(root: PathBuf, kind: CheckoutKind) -> CheckoutAssociation {
    let repository = RepositoryId("repository".to_owned());
    CheckoutAssociation {
        recovery_revision: None,
        reclaim: None,
        id: CheckoutId::from_root(&repository, &root),
        repository,
        root,
        kind,
    }
}

/// `origin`'s Server reads the Worktree `association` names as standing on `branch`, as its Session catalog says.
pub(crate) fn reads_branch(
    window: &mut Window,
    origin: &Origin,
    association: &CheckoutAssociation,
    branch: &str,
) {
    let event = Box::new(ManagedEvent::CheckoutStateChanged(CheckoutStateChanged {
        checkout_id: association.id.clone(),
        checkout_state: Some(CheckoutSummary {
            association: association.clone(),
            revision: Some(CheckoutRevision::Branch {
                name: branch.to_owned(),
                commit: Some("0123456789abcdef".to_owned()),
            }),
            availability: SourceControlAvailability::Available,
        }),
    }));
    let moment = std::time::Instant::now();
    let _ = window.model.apply(match origin {
        Origin::Local => ClientEvent::Lifecycle { event, moment },
        Origin::Remote(_) => ClientEvent::Catalog {
            origin: origin.clone(),
            event,
            moment,
        },
    });
}

/// The window's Landing standing on `origin`, as the reader moving it does, in the fixtures' Workspace there.
pub(crate) fn landing_moved(window: &mut Window, origin: Origin) {
    let _ = window.model.apply(ClientEvent::Reader(
        shaman_client_model::entrance::ReaderAct::MoveLanding(origin),
    ));
    window
        .model
        .adopt_landing(shaman_protocol::ResolvedWorkspace::directory(workspace()));
}

/// A paired Remote named `name`, keyed by `fingerprint`, standing at `status`.
pub(crate) fn remote(
    name: &str,
    fingerprint: &str,
    status: shaman_protocol::RemoteStatus,
) -> shaman_protocol::Remote {
    shaman_protocol::Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: fingerprint.to_owned(),
        ways: Vec::new(),
        status,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    }
}

/// The Remote `name`, answering, which grants this side `grant`.
pub(crate) fn granting(name: &str, grant: shaman_protocol::PeerGrant) -> shaman_protocol::Remote {
    shaman_protocol::Remote {
        capabilities: Some(grant.capabilities().to_vec()),
        posture_ceiling: Some(grant.posture_ceiling()),
        ..remote(
            name,
            &format!("{name}-fp"),
            shaman_protocol::RemoteStatus::Available,
        )
    }
}

/// A Peer of this machine's Server named `name`, whose key's fingerprint begins with `begins`, which holds `grant` and
/// was never heard of but for that.
pub(crate) fn peer(
    name: &str,
    begins: &str,
    grant: shaman_protocol::PeerGrant,
) -> shaman_protocol::Peer {
    let fingerprint = format!("{begins:0<64}");
    shaman_protocol::Peer {
        id: fingerprint.clone(),
        fingerprint,
        name: name.to_owned(),
        behind: false,
        connected: false,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        paired_at: None,
        last_seen_at: None,
        grant: grant.into(),
        identity: None,
        network_sharing: Default::default(),
    }
}

/// Publish a public relay listing through the same lifecycle event as a live server.
pub(crate) fn relay_listing(window: &mut Window, listing: shaman_protocol::RelayListing) {
    let _ = window.model.apply(ClientEvent::Lifecycle {
        event: Box::new(ManagedEvent::Relays(listing)),
        moment: std::time::Instant::now(),
    });
}

/// Feeds `peers` as this machine's Server's pushed list of its Peers (`ManagedEvent::Peers`).
pub(crate) fn peers(window: &mut Window, peers: Vec<shaman_protocol::Peer>) {
    let _ = window.model.apply(ClientEvent::Lifecycle {
        event: Box::new(ManagedEvent::Peers(peers)),
        moment: std::time::Instant::now(),
    });
}

/// Feeds `remotes` as the Server's pushed list of paired Remotes (`ManagedEvent::Remotes`), each joining the Sidebar's
/// listing with nothing read of it yet.
pub(crate) fn remotes(window: &mut Window, remotes: Vec<shaman_protocol::Remote>) {
    let _ = window.model.sidebar_mut().take_remotes(&remotes);
    let _ = window.model.apply(ClientEvent::Lifecycle {
        event: Box::new(ManagedEvent::Remotes(remotes)),
        moment: std::time::Instant::now(),
    });
}

/// Last event of the ordered access snapshot.
pub(crate) fn identity_standing() -> ManagedEvent {
    ManagedEvent::IdentityStanding(shaman_protocol::IdentityStanding {
        review: Some([1; 32]),
        backing: shaman_protocol::IdentityBacking::None,
        allow_software: None,
        release_build: false,
        blast_radius: Default::default(),
        startup_serving_blocked: None,
        runtime_permanent_failure: None,
        record: None,
        upgrade_offer: None,
        software_consent: None,
    })
}

/// Has the Sidebar list `by_origin` of this machine and each of the paired Remotes `remotes_list`.
pub(crate) fn listing_across(
    window: &mut Window,
    remotes_list: Vec<shaman_protocol::Remote>,
    by_origin: Vec<(Origin, Vec<SessionListItem>)>,
) {
    remotes(window, remotes_list);
    let sidebar = window.model.sidebar_mut();
    sidebar.ask_for_sessions();
    for request in sidebar.take_listing_requests() {
        let sessions = by_origin
            .iter()
            .find(|(origin, _)| origin == request.origin())
            .map(|(_, sessions)| sessions.clone())
            .unwrap_or_default();
        sidebar.load(&request, sessions);
    }
}

/// Marks `origin` as Unreachable (recovering), as its catalog stream reporting recovery does.
pub(crate) fn mark_unreachable(window: &mut Window, origin: Origin) {
    let recovering = ManagedEvent::Recovering(shaman_managed_client::RecoveryStatus {
        attempt: 1,
        retry_in: std::time::Duration::from_millis(50),
        unreachable: None,
    });
    window
        .model
        .sidebar_mut()
        .mark_origin_recovering(origin.clone());
    let _ = window.model.apply(ClientEvent::Catalog {
        origin,
        event: Box::new(recovering),
        moment: std::time::Instant::now(),
    });
}

/// A Repository's main Worktree at `root`, standing on `branch`, as a Server resolves the Landing's directory
/// `directory` in it.
pub(crate) fn in_a_repository(
    root: &std::path::Path,
    directory: &std::path::Path,
    branch: &str,
) -> shaman_protocol::ResolvedWorkspace {
    use shaman_protocol::{
        ExecutionDirectoryStatus, Repository, RepositoryLocation, SourceControlCapabilities,
    };
    let association = worktree(root.to_owned(), CheckoutKind::Main);
    let repository = Repository {
        id: RepositoryId("repository".to_owned()),
        system: "git".to_owned(),
        metadata_directory: root.join(".git"),
        location: RepositoryLocation::Main {
            root: root.to_owned(),
        },
        availability: SourceControlAvailability::Available,
        capabilities: SourceControlCapabilities::discovery_only(),
        origin_url: None,
    };
    let mut workspace = Workspace::directory(root.to_owned());
    workspace.repository = Some(Box::new(repository));
    workspace.source_control = SourceControlAvailability::Available;
    shaman_protocol::ResolvedWorkspace {
        execution_status: ExecutionDirectoryStatus::Available,
        workspace,
        execution_directory: Some(ExecutionDirectory {
            path: directory.to_owned(),
        }),
        checkout: Some(association.clone()),
        checkouts: vec![CheckoutSummary {
            association,
            revision: Some(CheckoutRevision::Branch {
                name: branch.to_owned(),
                commit: Some("0123456789abcdef".to_owned()),
            }),
            availability: SourceControlAvailability::Available,
        }],
    }
}

/// The window's Landing stands in the fixtures' Repository, on `main`, as its Server resolved it: a window still
/// waiting to be told where it opens waits no longer.
pub(crate) fn landing_in_repository(window: &mut Window) {
    landing_in(window, &workspace(), "main");
}

/// The window's Server offers one Model, `provider`'s, and gives it to a Session naming no Agent.
#[cfg(test)]
pub(crate) fn gives_a_new_session(window: &mut Window, provider: shaman_protocol::ProviderId) {
    let gpt = shaman_protocol::ModelDescriptor {
        provider: provider.clone(),
        id: shaman_protocol::ModelId::new("gpt"),
        display_name: "GPT".to_owned(),
        description: String::new(),
        is_default: true,
        availability: shaman_protocol::ModelAvailability::Available,
        options: Vec::new(),
        details: shaman_protocol::ModelDetails::default(),
    };
    let selection = gpt.default_agent_selection();
    let catalog = shaman_protocol::ModelCatalog {
        providers: vec![shaman_protocol::ProviderModelCatalog {
            display_name: provider.to_string(),
            provider,
            models: vec![gpt],
            status: shaman_protocol::ProviderCatalogStatus::Fresh,
            approval_posture: None,
            kind: None,
            capabilities: None,
        }],
    };
    let _ = window.apply(ClientEvent::Lifecycle {
        event: Box::new(ManagedEvent::ModelCatalog(catalog)),
        moment: std::time::Instant::now(),
    });
    let request = window
        .model
        .new_session_agent_wanted()
        .expect("the window wants to know");
    let _ = window.apply(ClientEvent::NewSessionAgentRead {
        request,
        said: Some(shaman_protocol::NewSessionAgent::Agent(selection)),
    });
}

/// The window's Landing stands in the Worktree at `root`, on `branch`, as its Server resolved it.
pub(crate) fn landing_in(window: &mut Window, root: &std::path::Path, branch: &str) {
    window
        .model
        .resolutions_mut()
        .cancel(shaman_client_model::workspaces::WorkspaceResolutionSurface::Landing);
    window
        .model
        .adopt_landing(in_a_repository(root, root, branch));
}

/// The reader has written `said` on the Landing and sent it, as the first Prompt of a Session, which the window shows
/// as the Provisional Session.
pub(crate) fn first_prompt(window: &mut Window, said: &str) {
    let draft = window
        .model
        .drafts_mut()
        .draft_mut(shaman_client_model::draft::DraftKey::Landing);
    draft.replace(0..0, said).expect("the start is a span");
    window.submit(shaman_protocol::PromptDelivery::Steer);
}

/// The intent to begin in a new Worktree of the fixtures' Repository.
pub(crate) fn worktree_intent() -> shaman_protocol::PrepareCheckoutRequest {
    shaman_protocol::PrepareCheckoutRequest {
        id: shaman_protocol::PreparationId::default(),
        source: ExecutionDirectory { path: workspace() },
        prompt: shaman_protocol::PreparationPrompt::default(),
        provider: shaman_protocol::ProviderId::new("none"),
        intended_session: None,
    }
}

/// An active (unwritten) File Change for `file`, carrying a proposed diff summary at revision 1.
pub(crate) fn proposed_edit(turn_id: TurnId, file: &str) -> Activity {
    let path = workspace().join(file);
    Activity::FileChange {
        id: ActivityId::new(),
        turn_id,
        status: ActivityStatus::Active,
        changes: vec![FileChange::Update {
            path: path.clone(),
            moved_to: None,
        }],
        diff_summary: Some(FileChangeDiffSummary {
            revision: 1,
            files: vec![FileDiffSummary::kept(path, 2, 1)],
        }),
    }
}

/// Adds a pending Approval with `subject`, optional `tool_activity_id`, and optional `reason` to `snapshot`'s
/// Transcript and `pending_approvals`. Returns `(approval_id, activity_id)`.
pub(crate) fn pending_approval(
    snapshot: &mut SessionSnapshot,
    turn_id: TurnId,
    subject: shaman_protocol::ApprovalSubject,
    tool_activity_id: Option<ActivityId>,
    reason: Option<&str>,
) -> (ApprovalId, ActivityId) {
    let id = ApprovalId::new();
    let activity = Activity::Approval {
        id: ActivityId::new(),
        turn_id,
        approval: shaman_protocol::Approval {
            id,
            subject,
            reason: reason.map(str::to_owned),
        },
        tool_activity_id,
        detail_truncated: false,
        outcome: shaman_protocol::ApprovalOutcome::Pending,
        decision: None,
        follow_up_error: None,
        asked_at: Some(SessionTimestamp(2_000)),
    };
    let activity_id = act(snapshot, activity);
    snapshot.pending_approvals.push(id);
    snapshot.pending_approvals_revision =
        SessionRevision(snapshot.pending_approvals_revision.0 + 1);
    (id, activity_id)
}

/// Appends a pending Questionnaire to `snapshot` under `turn_id` and returns its Questionnaire and Activity IDs.
pub(crate) fn pending_questionnaire(
    snapshot: &mut SessionSnapshot,
    turn_id: TurnId,
    questions: Vec<shaman_protocol::Question>,
) -> (shaman_protocol::QuestionnaireId, ActivityId) {
    let id = shaman_protocol::QuestionnaireId::new();
    let activity = Activity::Questionnaire {
        id: ActivityId::new(),
        turn_id,
        questionnaire: shaman_protocol::Questionnaire { id, questions },
        outcome: shaman_protocol::QuestionnaireOutcome::Pending,
        answer: None,
        author: None,
        asked_at: Some(SessionTimestamp(2_000)),
        settled_at: None,
    };
    let activity_id = act(snapshot, activity);
    (id, activity_id)
}

/// A Subagent's Session spawned by `parent`, configured with `provider` and
/// optional confirmed `model`.
pub(crate) fn subagent_session(parent: SessionId, provider: &str, model: Option<&str>) -> Session {
    let mut s = session();
    s.parent = Some(parent);
    s.agent_selection = Some(shaman_protocol::AgentSelection {
        provider: shaman_protocol::ProviderId::new(provider),
        model: shaman_protocol::ModelId::new(model.unwrap_or("claude-sonnet-4-6")),
        options: Default::default(),
    });
    s
}

/// A `WorkingModel` confirming `model` on `provider` for `turn_id`.
pub(crate) fn working_model(
    turn_id: TurnId,
    provider: &str,
    model: &str,
) -> shaman_protocol::WorkingModel {
    shaman_protocol::WorkingModel {
        turn_id,
        model: shaman_protocol::ModelAttribution {
            provider: shaman_protocol::ProviderId::new(provider),
            selected: shaman_protocol::ModelId::new(model),
            actual: shaman_protocol::ModelId::new(model),
        },
    }
}

/// A `SubagentInterventions` entry with one pending Approval for `session_id`
/// reached via `via_session_id`.
pub(crate) fn subagent_pending_intervention(
    session_id: SessionId,
    via_session_id: SessionId,
) -> shaman_protocol::SubagentInterventions {
    shaman_protocol::SubagentInterventions {
        session_id,
        via_session_id,
        revision: SessionRevision::INITIAL,
        pending_questionnaires: Vec::new(),
        submitting_questionnaires: Vec::new(),
        pending_approvals: vec![ApprovalId::new()],
        submitting_approvals: Vec::new(),
        origin: None,
        origin_fingerprint: None,
        via_origin: None,
    }
}

/// A Subagent spawn Activity in `turn_id` pointing at `child_id`.
pub(crate) fn subagent_activity(
    turn_id: TurnId,
    child_id: SessionId,
    name: &str,
    description: &str,
    status: ActivityStatus,
    model: Option<&str>,
    brokered: bool,
) -> Activity {
    Activity::Subagent {
        id: ActivityId::new(),
        turn_id,
        status,
        session_id: child_id,
        name: name.to_owned(),
        description: description.to_owned(),
        model: model.map(shaman_protocol::ModelId::new),
        brokered,
        duration_ms: (status != ActivityStatus::Active).then_some(24_000),
        delegated_at: Some(SessionTimestamp(1_000)),
        origin: None,
        origin_fingerprint: None,
        workspace_path: None,
    }
}

/// A `SubagentTreeTopLevel` for `session` titled `title`.
pub(crate) fn tree_top_level(
    session: &Session,
    title: &str,
    provider: Option<&str>,
    status: Option<ActivityStatus>,
) -> shaman_protocol::SubagentTreeTopLevel {
    shaman_protocol::SubagentTreeTopLevel {
        session_id: session.id,
        title: title.to_owned(),
        title_pending: false,
        working_since: (status == Some(ActivityStatus::Active)).then_some(SessionTimestamp(1_000)),
        monitoring_since: None,
        status,
        worked_ms: Some(12_000),
        own_working_since: (status == Some(ActivityStatus::Active))
            .then_some(SessionTimestamp(1_000)),
        needs_intervention: false,
        waiting: Default::default(),
        remote_parent: None,
        workspace_path: session.workspace.path.clone(),
        workspace_icon: None,
        provider: provider.map(shaman_protocol::ProviderId::new),
        model: None,
    }
}

/// A `SubagentTreeEntry` for a Subagent in a tree.
pub(crate) fn tree_entry(
    session_id: SessionId,
    parent_session_id: SessionId,
    spawn_order: u32,
    name: &str,
    title: &str,
    status: ActivityStatus,
    model: Option<&str>,
) -> shaman_protocol::SubagentTreeEntry {
    shaman_protocol::SubagentTreeEntry {
        session_id,
        origin: None,
        origin_fingerprint: None,
        unanswered: false,
        parent_session_id,
        spawn_order,
        name: name.to_owned(),
        title: title.to_owned(),
        model: model.map(shaman_protocol::ModelId::new),
        status,
        worked_ms: Some(14_000),
        working_since: (status == ActivityStatus::Active).then_some(SessionTimestamp(2_000)),
        monitoring_since: None,
        needs_intervention: false,
        waiting: Default::default(),
        parent_origin: None,
        workspace_path: workspace(),
        workspace_icon: None,
        brokered: false,
        provider: None,
        queued_delegations: 0,
    }
}

/// Feeds a `SubagentTreeSnapshot` into `window`'s model as asked through `through`.
pub(crate) fn subagent_tree(
    window: &mut Window,
    through: SessionReference,
    snapshot: shaman_protocol::SubagentTreeSnapshot,
) {
    let _ = window.model.apply(ClientEvent::SubagentTree {
        through,
        event: shaman_client_model::events::SubagentTreeEvent::Snapshot(snapshot),
    });
}

/// A rich fixture `ModelCatalog` covering Claude (Fresh, with warning box, info advisory, token prices, limits,
/// reasoning effort, and speed toggle), Codex (Unavailable with reason and fix), and Copilot (Fresh Auto model
/// with Routing Tier).
pub(crate) fn sample_model_catalog() -> shaman_protocol::ModelCatalog {
    use shaman_protocol::{
        ModelAdvisory, ModelAdvisorySeverity, ModelCatalog, ModelDescriptor, ModelDetails, ModelId,
        ModelOptionChoice, ModelOptionChoiceId, ModelOptionDescriptor, ModelOptionId,
        ModelOptionKind, ModelOptionRole, ModelPrice, ModelPriceCategory, ModelPriceTier,
        ModelPrices, ProviderCatalogStatus, ProviderId, ProviderModelCatalog,
        ProviderUnavailability,
    };

    let reasoning = |default: &str| ModelOptionDescriptor {
        id: ModelOptionId::new("reasoning_effort"),
        label: "Reasoning effort".to_owned(),
        description: Some("How much reasoning to spend".to_owned()),
        role: ModelOptionRole::ReasoningEffort,
        kind: ModelOptionKind::Select {
            choices: vec![
                ModelOptionChoice {
                    id: ModelOptionChoiceId::new("low"),
                    label: "Low".to_owned(),
                    description: None,
                    availability: ModelAvailability::Available,
                },
                ModelOptionChoice {
                    id: ModelOptionChoiceId::new("medium"),
                    label: "Medium".to_owned(),
                    description: None,
                    availability: ModelAvailability::Available,
                },
                ModelOptionChoice {
                    id: ModelOptionChoiceId::new("high"),
                    label: "High".to_owned(),
                    description: None,
                    availability: ModelAvailability::Available,
                },
            ],
            default: ModelOptionChoiceId::new(default),
        },
    };

    let sonnet = ModelDescriptor {
        provider: ProviderId::new("claude"),
        id: ModelId::new("claude-sonnet-4-6"),
        display_name: "Sonnet 4.6".to_owned(),
        description: "Fast everyday coding model".to_owned(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: vec![
            reasoning("medium"),
            ModelOptionDescriptor {
                id: ModelOptionId::new("fast"),
                label: "Speed".to_owned(),
                description: None,
                role: ModelOptionRole::Speed,
                kind: ModelOptionKind::Toggle { default: false },
            },
        ],
        details: ModelDetails {
            price_category: Some(ModelPriceCategory::Medium),
            context_window_tokens: Some(200_000),
            output_limit_tokens: Some(64_000),
            accepts_images: Some(true),
            prices: Some(ModelPrices {
                unit: "USD".to_owned(),
                per_tokens: 1_000_000,
                tiers: vec![ModelPriceTier {
                    label: "Standard".to_owned(),
                    max_prompt_tokens: Some(200_000),
                    input: ModelPrice::from_units(3.0),
                    output: ModelPrice::from_units(15.0),
                    cache_read: ModelPrice::from_units(0.3),
                    cache_write: ModelPrice::from_units(3.75),
                    cache_write_1h: None,
                }],
            }),
            advisories: vec![
                ModelAdvisory {
                    severity: ModelAdvisorySeverity::Warning,
                    title: Some("Data retention".to_owned()),
                    text: "Prompts may be retained per [policy](https://example.test/policy)."
                        .to_owned(),
                },
                ModelAdvisory {
                    severity: ModelAdvisorySeverity::Info,
                    title: Some("Extended thinking".to_owned()),
                    text: "Balances speed with step-by-step reasoning.".to_owned(),
                },
            ],
            resolved_model: None,
        },
    };

    let opus = ModelDescriptor {
        provider: ProviderId::new("claude"),
        id: ModelId::new("claude-opus-4-6"),
        display_name: "Opus 4.6".to_owned(),
        description: "Deepest reasoning model for complex edits".to_owned(),
        is_default: false,
        availability: ModelAvailability::Available,
        options: vec![reasoning("high")],
        details: ModelDetails {
            price_category: Some(ModelPriceCategory::VeryHigh),
            context_window_tokens: Some(1_000_000),
            output_limit_tokens: Some(128_000),
            accepts_images: Some(true),
            prices: Some(ModelPrices {
                unit: "USD".to_owned(),
                per_tokens: 1_000_000,
                tiers: vec![ModelPriceTier {
                    label: "Standard".to_owned(),
                    max_prompt_tokens: Some(200_000),
                    input: ModelPrice::from_units(15.0),
                    output: ModelPrice::from_units(75.0),
                    cache_read: ModelPrice::from_units(1.5),
                    cache_write: ModelPrice::from_units(18.75),
                    cache_write_1h: None,
                }],
            }),
            advisories: Vec::new(),
            resolved_model: None,
        },
    };

    let codex_model = ModelDescriptor {
        provider: ProviderId::new("codex"),
        id: ModelId::new("gpt-5.4"),
        display_name: "GPT-5.4".to_owned(),
        description: "Codex flagship coding model".to_owned(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: vec![reasoning("medium")],
        details: ModelDetails {
            price_category: Some(ModelPriceCategory::High),
            context_window_tokens: Some(400_000),
            output_limit_tokens: Some(128_000),
            accepts_images: Some(false),
            prices: None,
            advisories: Vec::new(),
            resolved_model: None,
        },
    };

    let copilot_auto = ModelDescriptor {
        provider: ProviderId::new("copilot"),
        id: ModelId::new("auto"),
        display_name: "Auto".to_owned(),
        description: "Routes each turn across models".to_owned(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: vec![ModelOptionDescriptor {
            id: ModelOptionId::new("routing_tier"),
            label: "Routing tier".to_owned(),
            description: Some("How Copilot weighs capability against cost".to_owned()),
            role: ModelOptionRole::RoutingTier,
            kind: ModelOptionKind::Select {
                choices: vec![
                    ModelOptionChoice {
                        id: ModelOptionChoiceId::new("standard"),
                        label: "Standard".to_owned(),
                        description: None,
                        availability: ModelAvailability::Available,
                    },
                    ModelOptionChoice {
                        id: ModelOptionChoiceId::new("hydrafusion"),
                        label: "High".to_owned(),
                        description: None,
                        availability: ModelAvailability::Available,
                    },
                ],
                default: ModelOptionChoiceId::new("standard"),
            },
        }],
        details: ModelDetails {
            price_category: Some(ModelPriceCategory::Low),
            context_window_tokens: Some(128_000),
            output_limit_tokens: Some(32_000),
            accepts_images: Some(true),
            prices: None,
            advisories: Vec::new(),
            resolved_model: None,
        },
    };

    ModelCatalog {
        providers: vec![
            ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                models: vec![sonnet, opus],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: None,
                capabilities: None,
            },
            ProviderModelCatalog {
                provider: ProviderId::new("codex"),
                display_name: "Codex".to_owned(),
                models: vec![codex_model],
                status: ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotSignedIn,
                    message: "Not signed in to Codex".to_owned(),
                    fix: "Run `codex login` in a terminal.".to_owned(),
                },
                approval_posture: None,
                kind: None,
                capabilities: None,
            },
            ProviderModelCatalog {
                provider: ProviderId::new("copilot"),
                display_name: "Copilot".to_owned(),
                models: vec![copilot_auto],
                status: ProviderCatalogStatus::Fresh,
                approval_posture: None,
                kind: None,
                capabilities: None,
            },
        ],
    }
}

/// Every Provider a Server hosts as `GET /v1/providers` answers it, one of each kind the Providers tab draws: the
/// three Native Providers (Copilot not signed in), an ACP Provider found on this machine and never turned on
/// (`gemini`), one defined by hand over a binary found on this machine (`goose`), one installed from the ACP Registry
/// with an update offered (`opencode`), and one installed unverified and turned off (`qwen-code`, off where the
/// Settings [`provider_settings`] gives pin it so).
pub(crate) fn provider_inventory() -> shaman_protocol::ProviderInventory {
    use shaman_protocol::{
        AcpChannel, AcpEnv, AcpLaunch, AcpLaunchOutline, ManualAcpProvider, ProviderCatalogStatus,
        ProviderId, ProviderInventoryEntry, ProviderKind, ProviderSource, ProviderUnavailability,
        RegistryInstall,
    };
    let native = |id: &str, name: &str, availability| ProviderInventoryEntry {
        id: ProviderId::new(id),
        display_name: name.to_owned(),
        kind: ProviderKind::Native,
        source: ProviderSource::Native,
        shadowed: Vec::new(),
        enabled: true,
        availability,
        launch: None,
        registry: None,
        manual: None,
    };
    let outline = |command: &str, args: &[&str], env: &[&str]| AcpLaunchOutline {
        command: command.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: env.iter().map(|key| (*key).to_owned()).collect(),
    };
    let goose_launch = AcpLaunch {
        command: "goose".to_owned(),
        args: vec!["acp".to_owned()],
        env: AcpEnv::from([
            ("GOOSE_PROVIDER", "openai"),
            ("OPENAI_API_KEY", "sk-not-shown"),
        ]),
    };
    shaman_protocol::ProviderInventory {
        providers: vec![
            native("codex", "Codex", ProviderCatalogStatus::Fresh),
            native(
                "copilot",
                "Copilot",
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotSignedIn,
                    message: "Copilot is not signed in to GitHub.".to_owned(),
                    fix: "Run `copilot login` in a terminal, then re-check.".to_owned(),
                },
            ),
            native("claude", "Claude", ProviderCatalogStatus::Fresh),
            ProviderInventoryEntry {
                id: ProviderId::new("gemini"),
                display_name: "Gemini CLI".to_owned(),
                kind: ProviderKind::Acp,
                source: ProviderSource::AutoDetected,
                shadowed: Vec::new(),
                enabled: false,
                availability: ProviderCatalogStatus::Disabled,
                launch: Some(outline("gemini", &["--acp"], &[])),
                registry: None,
                manual: None,
            },
            ProviderInventoryEntry {
                id: ProviderId::new("goose"),
                display_name: "Goose".to_owned(),
                kind: ProviderKind::Acp,
                source: ProviderSource::Manual,
                shadowed: vec![ProviderSource::AutoDetected],
                enabled: true,
                availability: ProviderCatalogStatus::Fresh,
                launch: Some(goose_launch.outline()),
                registry: None,
                manual: Some(ManualAcpProvider {
                    display_name: Some("Goose".to_owned()),
                    acp: goose_launch,
                }),
            },
            ProviderInventoryEntry {
                id: ProviderId::new("opencode"),
                display_name: "OpenCode".to_owned(),
                kind: ProviderKind::Acp,
                source: ProviderSource::Registry,
                shadowed: Vec::new(),
                enabled: true,
                availability: ProviderCatalogStatus::Fresh,
                launch: Some(outline("npx", &["-y", "opencode-ai@1.4.2", "acp"], &[])),
                registry: Some(RegistryInstall {
                    id: ProviderId::new("opencode"),
                    name: "OpenCode".to_owned(),
                    version: "1.4.2".to_owned(),
                    channel: AcpChannel::Npx,
                    checksum_verified: None,
                    update_available: Some("1.5.0".to_owned()),
                }),
                manual: None,
            },
            ProviderInventoryEntry {
                id: ProviderId::new("qwen-code"),
                display_name: "Qwen Code".to_owned(),
                kind: ProviderKind::Acp,
                source: ProviderSource::Registry,
                shadowed: Vec::new(),
                enabled: false,
                availability: ProviderCatalogStatus::Disabled,
                launch: Some(outline("qwen", &["--acp", "--experimental-skills"], &[])),
                registry: Some(RegistryInstall {
                    id: ProviderId::new("qwen-code"),
                    name: "Qwen Code".to_owned(),
                    version: "0.9.1".to_owned(),
                    channel: AcpChannel::Binary,
                    checksum_verified: Some(false),
                    update_available: None,
                }),
                manual: None,
            },
        ],
    }
}

/// The Settings [`provider_inventory`] stands under: `qwen-code` turned off, `goose` allowed everything, and Codex's
/// reasoning summary changed from its default.
pub(crate) fn provider_settings(settings: &mut EffectiveSettings) {
    use shaman_protocol::{
        AcpPermissions, AcpProviderSettings, ProviderId, ReasoningSummaryDetail,
    };
    settings.provider.codex.enabled = true;
    settings.provider.copilot.enabled = true;
    settings.provider.claude.enabled = true;
    settings.provider.acp.insert(
        ProviderId::new("qwen-code"),
        AcpProviderSettings {
            enabled: Some(false),
            ..AcpProviderSettings::default()
        },
    );
    settings.provider.acp.insert(
        ProviderId::new("goose"),
        AcpProviderSettings {
            permissions: Some(AcpPermissions::AllowAll),
            ..AcpProviderSettings::default()
        },
    );
    settings.provider.codex.reasoning_summary = ReasoningSummaryDetail::Concise;
}

/// The full [`SettingsSnapshot`] (effective values + pinned Config Document entries) [`provider_inventory`] stands
/// under, using a platform-rooted Config Document path so `Path::is_absolute` holds on every OS.
pub(crate) fn provider_settings_snapshot(snapshot: &mut SettingsSnapshot) {
    use shaman_protocol::settings::keys;
    provider_settings(&mut snapshot.settings);
    let home = workspace()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(workspace);
    let config_file = home.join(".config").join("shaman").join("shaman.jsonc");
    for key in [
        keys::PROVIDER_CODEX_ENABLED,
        keys::PROVIDER_COPILOT_ENABLED,
        keys::PROVIDER_CLAUDE_ENABLED,
        keys::PROVIDER_CODEX_REASONING_SUMMARY,
        "provider.qwen-code.enabled",
        "provider.goose.permissions",
    ] {
        snapshot.pinned.insert(key.to_owned(), config_file.clone());
    }
}

/// What the ACP Registry offers as `GET /v1/providers/registry` answers it, one entry of each kind the browser draws:
/// one installed with an update offered (`opencode`, against [`provider_inventory`]'s install), one installed at the
/// version offered (`qwen-code`), one offering a `binary` build whose checksum the ACP Registry does not publish
/// (`kimi-code`), one the ACP Registry has quarantined (`cline`), a plain one (`auggie`), and one with no build for this
/// machine (`vtcode`). It was read three hours ago, and `stale` says whether the ACP Registry could be reached since.
pub(crate) fn registry_catalog(stale: bool) -> shaman_protocol::RegistryCatalog {
    use shaman_protocol::{AcpChannel, ProviderId, RegistryCatalog, RegistryCatalogEntry};
    let entry = |id: &str, name: &str, version: &str, description: &str| RegistryCatalogEntry {
        id: ProviderId::new(id),
        name: name.to_owned(),
        version: version.to_owned(),
        description: description.to_owned(),
        website: None,
        repository: None,
        available_channels: vec![AcpChannel::Npx],
        default_channel: Some(AcpChannel::Npx),
        platform_supported: true,
        quarantine_reason: None,
        installed_version: None,
        checksum_published: None,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    RegistryCatalog {
        entries: vec![
            RegistryCatalogEntry {
                installed_version: Some("1.4.2".to_owned()),
                available_channels: vec![AcpChannel::Binary, AcpChannel::Npx],
                default_channel: Some(AcpChannel::Binary),
                checksum_published: Some(true),
                ..entry(
                    "opencode",
                    "OpenCode",
                    "1.5.0",
                    "The open source coding agent, over ACP.",
                )
            },
            RegistryCatalogEntry {
                installed_version: Some("0.9.1".to_owned()),
                available_channels: vec![AcpChannel::Binary],
                default_channel: Some(AcpChannel::Binary),
                checksum_published: Some(false),
                ..entry(
                    "qwen-code",
                    "Qwen Code",
                    "0.9.1",
                    "Qwen's command-line coding agent.",
                )
            },
            RegistryCatalogEntry {
                available_channels: vec![AcpChannel::Binary, AcpChannel::Npx, AcpChannel::Uvx],
                default_channel: Some(AcpChannel::Binary),
                checksum_published: Some(false),
                ..entry(
                    "kimi-code",
                    "Kimi Code",
                    "2.1.0",
                    "Moonshot's Kimi coding agent in the terminal.",
                )
            },
            RegistryCatalogEntry {
                quarantine_reason: Some(
                    "Version 3.2.0 sends telemetry before the user agrees to it.".to_owned(),
                ),
                ..entry(
                    "cline",
                    "Cline",
                    "3.2.0",
                    "Autonomous coding agent with plans and checkpoints.",
                )
            },
            entry(
                "auggie",
                "Auggie",
                "0.6.3",
                "Augment Code's context engine as a command-line agent.",
            ),
            RegistryCatalogEntry {
                available_channels: Vec::new(),
                default_channel: None,
                platform_supported: false,
                ..entry(
                    "vtcode",
                    "VT Code",
                    "0.40.1",
                    "A Rust coding agent built on tree-sitter.",
                )
            },
        ],
        stale,
        fetched_at_millis: now.saturating_sub(3 * 3_600_000),
    }
}

/// The software update as a Server's updater would stand: what it says, what it reads and what an apply's helper
/// writes, landed in the model as the runtime would answer them.
pub(crate) mod update {
    use std::path::PathBuf;

    use shaman_client_model::update::{JournalReading, UpdateAnswer, UpdateAsk};
    use shaman_protocol::SessionTimestamp;
    use shaman_protocol::update::{
        ApplyJournal, ApplyPhase, InstallKind, ManualGuidance, ManualReason, ReleaseNoteEntry,
        ReleaseNotesResponse, ReleaseSummary, ReleaseTrack, RollbackNotice, UpdateEligibility,
        UpdateSnapshot, UpdateState, VerificationSummary,
    };

    use crate::window::Window;

    /// The version every fixture runs.
    pub(crate) const CURRENT: &str = "0.5.3";

    /// The version every fixture's release moves to.
    pub(crate) const TARGET: &str = "0.6.0";

    /// The release every fixture's updater knows of.
    pub(crate) fn release() -> ReleaseSummary {
        ReleaseSummary {
            version: TARGET.to_owned(),
            tag: format!("v{TARGET}"),
            published_at: Some(SessionTimestamp(1_764_806_400_000)),
            release_url: format!("https://github.com/jake-tucker/shaman/releases/tag/v{TARGET}"),
        }
    }

    /// Every check a staged update passes, as macOS checks one.
    pub(crate) fn checks() -> VerificationSummary {
        VerificationSummary {
            manifest_signature: true,
            archive_digest: true,
            code_signature: Some(true),
            smoke_check: true,
        }
    }

    /// The release staged and verified.
    pub(crate) fn ready() -> UpdateState {
        UpdateState::Ready {
            release: release(),
            staged_at: SessionTimestamp(1_764_806_500_000),
            checks: checks(),
        }
    }

    /// The release found, not staged.
    pub(crate) fn available() -> UpdateState {
        UpdateState::Available {
            release: release(),
            manual_only: None,
        }
    }

    /// The release found, for an install Homebrew manages.
    pub(crate) fn manual() -> UpdateState {
        UpdateState::Available {
            release: release(),
            manual_only: Some(ManualGuidance {
                reason: ManualReason::ExternallyManaged,
                message: "Homebrew manages this install. Upgrade it with Homebrew.".to_owned(),
                suggested_command: Some("brew upgrade shaman".to_owned()),
                release_url: Some(release().release_url),
            }),
        }
    }

    /// The release downloading, `percent` of the way.
    pub(crate) fn downloading(percent: u64) -> UpdateState {
        UpdateState::Downloading {
            release: release(),
            bytes_downloaded: percent * 300_000,
            total_bytes: 30_000_000,
        }
    }

    /// A download the reader asked for, failed.
    pub(crate) fn failed() -> UpdateState {
        UpdateState::Failed {
            phase: shaman_protocol::update::UpdateFailurePhase::Download,
            message: "The download stopped before it finished.".to_owned(),
            retry_at: None,
            release: Some(release()),
            user_initiated: true,
            manual: None,
        }
    }

    /// How the updater of a desktop install stands at `state`.
    pub(crate) fn snapshot(state: UpdateState) -> UpdateSnapshot {
        UpdateSnapshot {
            current_version: CURRENT.to_owned(),
            track: ReleaseTrack::Stable,
            install_kind: InstallKind::Desktop,
            install_path: PathBuf::from("/Applications/Shaman.app"),
            eligibility: UpdateEligibility::Eligible,
            snoozed_version: None,
            state,
            rollback_notice: None,
        }
    }

    /// The release notes of the two releases the fixture's update brings, newest first.
    pub(crate) fn notes() -> ReleaseNotesResponse {
        ReleaseNotesResponse {
            entries: vec![
                ReleaseNoteEntry {
                    version: TARGET.to_owned(),
                    tag: format!("v{TARGET}"),
                    published_at: Some(SessionTimestamp(1_764_806_400_000)),
                    markdown: "### Features\n\
                        - **updater**: Automated updates, verified by Ed25519 signature and rolled back if the new build fails to start ([a1b2c3d](https://github.com/jake-tucker/shaman/commit/a1b2c3d))\n\
                        - **metrics**: Usage metrics view with spending trends and per-model token breakdowns ([b2c3d4e](https://github.com/jake-tucker/shaman/commit/b2c3d4e))\n\
                        - **onboarding**: Guided setup for providers and workspace roots on first launch ([c3d4e5f](https://github.com/jake-tucker/shaman/commit/c3d4e5f))\n\
                        ### Fixes\n\
                        - **transcript**: Keep the `context` breakdown steady while a turn streams ([d4e5f60](https://github.com/jake-tucker/shaman/commit/d4e5f60))"
                        .to_owned(),
                },
                ReleaseNoteEntry {
                    version: "0.5.4".to_owned(),
                    tag: "v0.5.4".to_owned(),
                    published_at: Some(SessionTimestamp(1_764_288_000_000)),
                    markdown: "### Fixes\n\
                        - **server**: Keep the login shell's environment across restarts ([e5f6012](https://github.com/jake-tucker/shaman/commit/e5f6012))\n\
                        - **skills**: Load a provider's skills before the first turn begins ([f601234](https://github.com/jake-tucker/shaman/commit/f601234))"
                        .to_owned(),
                },
            ],
            release_url: release().release_url,
            compare_url: format!("https://github.com/jake-tucker/shaman/compare/v{CURRENT}...v{TARGET}"),
            truncated: false,
        }
    }

    /// The updater heard standing as `snapshot` says, with the release notes of its release read.
    pub(crate) fn stand(window: &mut Window, snapshot: UpdateSnapshot) {
        let has_release = snapshot.state.release().is_some();
        let standing = window.model.update_mut();
        standing.hear(snapshot);
        if has_release {
            standing.want_release_notes();
            standing.hear_answer(UpdateAnswer::ReleaseNotes {
                target: TARGET.to_owned(),
                notes: Ok(notes()),
            });
        }
        // What the model would have asked of a Server, which a scene has none of.
        let _ = standing.take_asks(false);
    }

    /// An apply the window asked for of the staged release, its helper at `phase`.
    pub(crate) fn applying(window: &mut Window, phase: ApplyPhase) {
        stand(window, snapshot(ready()));
        let standing = window.model.update_mut();
        assert!(standing.ask_apply(), "a staged update may be applied");
        let _ = standing.hear_answer(UpdateAnswer::Applying);
        let _ = standing.hear_answer(UpdateAnswer::Journal(Box::new(JournalReading {
            journal: Some(journal(phase)),
            helper_running: true,
        })));
        let _ = standing.take_asks(false);
    }

    /// The apply helper's journal at `phase`, moving [`CURRENT`] to [`TARGET`].
    pub(crate) fn journal(phase: ApplyPhase) -> ApplyJournal {
        ApplyJournal {
            from_version: CURRENT.to_owned(),
            target_version: TARGET.to_owned(),
            phase,
            install_kind: InstallKind::Desktop,
            started_at: SessionTimestamp(1_764_806_600_000),
            replacements: Vec::new(),
            db_backup_path: None,
            target_identity: None,
            new_server: Default::default(),
            db_existed: None,
            rollback_notice: None,
        }
    }

    /// The rollback of an apply of [`TARGET`], back to [`CURRENT`].
    pub(crate) fn rollback() -> RollbackNotice {
        RollbackNotice {
            id: uuid::Uuid::from_u128(0x1002),
            attempted_version: TARGET.to_owned(),
            restored_version: CURRENT.to_owned(),
            reason: "v0.6.0 did not answer /health in time".to_owned(),
            log_path: PathBuf::from("/Users/me/Library/Application Support/shaman/update.log"),
        }
    }

    /// A rollback whose Notice the Server gave the window, landed as the runtime would answer its claim.
    pub(crate) fn rolled_back(window: &mut Window) {
        let notice = rollback();
        let mut rolled_back = snapshot(UpdateState::UpToDate {
            checked_at: SessionTimestamp(1_764_806_700_000),
        });
        rolled_back.rollback_notice = Some(notice.clone());
        window.model.update_mut().hear(rolled_back);
        let asks = window.model.update_mut().take_asks(true);
        assert!(asks.contains(&UpdateAsk::ClaimRollback(notice.id)));
        window.take_update_answer(UpdateAnswer::RollbackClaimed {
            notice: notice.id,
            claimed: true,
        });
        window.sync_notices();
    }
}

pub(crate) fn lapsed_relay(
    window: &Window,
    lapse: Option<uuid::Uuid>,
) -> shaman_protocol::RelayListing {
    use shaman_protocol::{Relay, RelayListing, RelayState};
    RelayListing {
        instance: window
            .model
            .connection()
            .identity()
            .map_or(uuid::Uuid::nil(), |i| i.instance_id),
        revision: 1,
        relays: vec![Relay {
            address: "https://relay.example".into(),
            state: RelayState::LoginNeeded,
            login_needed_notice: lapse,
            login: None,
            account: None,
            serve_through: false,
            pinned_in: None,
            unreachable: None,
        }],
    }
}

/// One of `provider`'s Models, available and with no Model Options, for a catalog that offers it.
#[cfg(test)]
pub(crate) fn model_of(provider: &str, id: &str, name: &str) -> shaman_protocol::ModelDescriptor {
    shaman_protocol::ModelDescriptor {
        id: shaman_protocol::ModelId::new(id),
        provider: shaman_protocol::ProviderId::new(provider),
        display_name: name.to_owned(),
        description: String::new(),
        is_default: true,
        availability: shaman_protocol::ModelAvailability::Available,
        options: Vec::new(),
        details: shaman_protocol::ModelDetails::default(),
    }
}

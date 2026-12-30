//! The tree's sheet in the Subagents Section's order and words, what an open
//! Session's frame takes from it, where a Subagent can be stopped alone, and
//! that a tree is read in one stream for as long as any Session of it is
//! open. A real Serving Server is read in `shaman-served-tests`'s `tests/thin_client/subagents.rs`.

use std::sync::atomic::{AtomicUsize, Ordering};

use shaman_client::{SessionCommandTimings, SessionCommands};
use shaman_protocol::{
    ModelId, SUBAGENT_TREE_SNAPSHOT_EVENT, SUBAGENT_TREE_UPDATED_EVENT, SubagentTreeChange,
    SubagentTreeRevision, SubagentTreeTopLevel, SubagentTreeUpdate,
};

use super::*;

const REMOTE: &str = "desk-key";

fn top_level(session_id: SessionId) -> SubagentTreeTopLevel {
    SubagentTreeTopLevel {
        session_id,
        title: "Tidy the build".to_owned(),
        title_pending: false,
        working_since: None,
        monitoring_since: None,
        status: Some(ActivityStatus::Completed),
        worked_ms: Some(192_000),
        own_working_since: None,
        needs_intervention: false,
        waiting: Default::default(),
        remote_parent: None,
        workspace_path: std::path::PathBuf::from("shaman"),
        workspace_icon: None,
        provider: Some(ProviderId::new("claude")),
        model: Some(ModelId::new("opus")),
    }
}

fn entry(
    name: &str,
    parent: SessionId,
    spawn_order: u32,
    status: ActivityStatus,
) -> SubagentTreeEntry {
    SubagentTreeEntry {
        session_id: SessionId::new(),
        origin: None,
        origin_fingerprint: None,
        unanswered: false,
        parent_session_id: parent,
        spawn_order,
        name: name.to_owned(),
        title: format!("{name}'s task"),
        model: None,
        status,
        worked_ms: Some(41_000),
        working_since: (status == ActivityStatus::Active).then_some(SessionTimestamp(100_000)),
        monitoring_since: None,
        needs_intervention: false,
        waiting: Default::default(),
        parent_origin: None,
        workspace_path: std::path::PathBuf::from("shaman"),
        workspace_icon: None,
        brokered: false,
        provider: None,
        queued_delegations: 0,
    }
}

fn tree(top: SessionId, subagents: Vec<SubagentTreeEntry>) -> SubagentTreeSnapshot {
    SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: top_level(top),
        subagents,
    }
}

fn read(tree: SubagentTreeSnapshot) -> TreeState {
    TreeState {
        reading: Reading::Read(Box::new(tree)),
        known: HashMap::new(),
    }
}

fn titles(sheet: &SubagentTree) -> Vec<(u32, String)> {
    sheet
        .rows
        .iter()
        .map(|row| (row.depth, row.title.clone()))
        .collect()
}

#[test]
fn the_sheet_stands_the_top_level_first_then_working_branches_ahead_newest_spawn_first() {
    let top = SessionId::new();
    let older = entry("Reader", top, 0, ActivityStatus::Completed);
    let newer = entry("Writer", top, 1, ActivityStatus::Failed);
    let working = entry("Planner", top, 2, ActivityStatus::Completed);
    // A settled Subagent whose own Subagent still works stands with the work.
    let beneath = entry("Explorer", working.session_id, 0, ActivityStatus::Active);
    let state = read(tree(
        top,
        vec![
            older.clone(),
            newer.clone(),
            working.clone(),
            beneath.clone(),
        ],
    ));
    let sheet = sheet(
        &state,
        REMOTE,
        &reference(REMOTE, beneath.session_id),
        &Pairings::default(),
    );
    assert_eq!(
        titles(&sheet),
        [
            (0, "Tidy the build".to_owned()),
            (1, "Planner's task".to_owned()),
            (2, "Explorer's task".to_owned()),
            (1, "Writer's task".to_owned()),
            (1, "Reader's task".to_owned()),
        ]
    );
    assert_eq!(sheet.title, "Subagents");
    assert_eq!(sheet.count.as_deref(), Some("4 · 1 working"));
    let open = sheet.rows.iter().filter(|row| row.open).collect::<Vec<_>>();
    assert_eq!(open.len(), 1, "the open Session alone is highlighted");
    assert_eq!(open[0].title, "Explorer's task");
    assert_eq!(
        sheet.rows[1].session.as_deref(),
        Some(format!("{REMOTE}/{}", working.session_id).as_str()),
        "choosing an entry opens its Session"
    );
}

#[test]
fn an_entry_reads_as_the_sections_does() {
    let top = SessionId::new();
    let mut failed = entry("Writer", top, 0, ActivityStatus::Failed);
    failed.model = Some(ModelId::new("haiku"));
    let working = entry("Explorer", top, 1, ActivityStatus::Active);
    let mut monitoring = entry("Watcher", top, 2, ActivityStatus::Completed);
    monitoring.monitoring_since = Some(SessionTimestamp(5_000));
    let mut waiting = entry("Asker", top, 3, ActivityStatus::Active);
    waiting.needs_intervention = true;
    let mut approving = entry("Approver", top, 4, ActivityStatus::Active);
    approving.needs_intervention = true;
    approving.waiting = Waiting {
        approvals: 2,
        questionnaires: 0,
    };
    let state = read(tree(
        top,
        vec![
            failed.clone(),
            working.clone(),
            monitoring.clone(),
            waiting,
            approving,
        ],
    ));
    let sheet = sheet(
        &state,
        REMOTE,
        &reference(REMOTE, top),
        &Pairings::default(),
    );
    let row = |name: &str| {
        sheet
            .rows
            .iter()
            .find(|row| {
                row.line
                    .as_deref()
                    .is_some_and(|line| line.starts_with(name))
            })
            .unwrap_or_else(|| panic!("{name}'s entry"))
            .clone()
    };

    let top_row = &sheet.rows[0];
    assert!(top_row.open);
    assert_eq!(top_row.marker, Some(Tone::Succeeded));
    assert_eq!(top_row.line.as_deref(), Some("Claude · opus"));
    assert_eq!(top_row.trailing.as_deref(), Some("3m 12s"));

    let failed = row("Writer");
    assert_eq!(failed.marker, Some(Tone::Failed));
    assert_eq!(failed.line.as_deref(), Some("Writer · haiku · Failed"));
    assert_eq!(failed.trailing.as_deref(), Some("41s"));
    assert_eq!(failed.since, None);

    let working = row("Explorer");
    assert_eq!(working.marker, Some(Tone::Running));
    assert_eq!(
        working.trailing, None,
        "its time counts, and Swift draws it"
    );
    assert_eq!(
        working.since,
        Some(UNIX_EPOCH + Duration::from_millis(100_000 - 41_000)),
        "counted from as long before this work as its earlier work took"
    );

    let monitoring = row("Watcher");
    assert_eq!(
        monitoring.marker,
        Some(Tone::Running),
        "one Monitoring moves as one Working does"
    );
    assert_eq!(monitoring.trailing.as_deref(), Some("Monitoring"));
    assert_eq!(
        monitoring.since,
        Some(UNIX_EPOCH + Duration::from_millis(5_000))
    );

    let waiting = row("Asker");
    assert_eq!(
        waiting.trailing.as_deref(),
        Some("Needs you"),
        "what it waits on is not known where neither its Server nor a Session above it says"
    );
    assert!(waiting.needs_you);

    let approving = row("Approver");
    assert_eq!(
        approving.trailing.as_deref(),
        Some("Needs approval"),
        "its Server says what it waits on, though no Session above it is open"
    );
    assert!(approving.needs_you);
}

#[test]
fn an_entry_waiting_on_the_reader_says_what_it_waits_on_as_a_session_open_above_it_read() {
    let top = SessionId::new();
    let mut approving = entry("Explorer", top, 0, ActivityStatus::Active);
    approving.needs_intervention = true;
    let mut asking = entry("Grepper", approving.session_id, 0, ActivityStatus::Active);
    asking.needs_intervention = true;
    let mut both = entry("Tester", top, 1, ActivityStatus::Active);
    both.needs_intervention = true;
    let mut state = read(tree(
        top,
        vec![approving.clone(), asking.clone(), both.clone()],
    ));
    let owed = |approvals, questionnaires| Waiting {
        approvals,
        questionnaires,
    };
    state.known.insert(
        top,
        Known {
            owed: vec![
                (approving.session_id, owed(1, 0)),
                (asking.session_id, owed(0, 1)),
                (both.session_id, owed(1, 1)),
            ],
            ..Known::default()
        },
    );
    let sheet = sheet(
        &state,
        REMOTE,
        &reference(REMOTE, top),
        &Pairings::default(),
    );
    let said = |name: &str| {
        let row = sheet
            .rows
            .iter()
            .find(|row| {
                row.line
                    .as_deref()
                    .is_some_and(|line| line.starts_with(name))
            })
            .unwrap_or_else(|| panic!("{name}'s entry"));
        assert!(row.needs_you, "{name}'s says so in orange");
        row.trailing.clone()
    };
    assert_eq!(said("Explorer").as_deref(), Some("Needs approval"));
    assert_eq!(said("Grepper").as_deref(), Some("Needs an answer"));
    assert_eq!(said("Tester").as_deref(), Some("Needs you"));

    // What a Session read of its own, where it is open, is what it says.
    state.known.insert(
        asking.session_id,
        Known {
            owed: vec![(asking.session_id, owed(0, 2))],
            ..Known::default()
        },
    );
    let sheet = super::sheet(
        &state,
        REMOTE,
        &reference(REMOTE, top),
        &Pairings::default(),
    );
    let grepper = sheet
        .rows
        .iter()
        .find(|row| row.title == "Grepper's task")
        .expect("Grepper's entry");
    assert_eq!(
        grepper.trailing.as_deref(),
        Some("Needs an answer"),
        "two Questionnaires are still only Questionnaires"
    );
}

#[test]
fn a_tree_not_in_hand_says_loading_and_one_that_cannot_be_read_says_why() {
    let open = SessionId::new();
    let loading = sheet(
        &TreeState::default(),
        REMOTE,
        &reference(REMOTE, open),
        &Pairings::default(),
    );
    assert_eq!(loading.loading.as_deref(), Some("Loading"));
    assert!(loading.rows.is_empty());
    let failed = sheet(
        &TreeState {
            reading: Reading::Failed("Remote revoked this pairing".to_owned()),
            known: HashMap::new(),
        },
        REMOTE,
        &reference(REMOTE, open),
        &Pairings::default(),
    );
    assert_eq!(
        failed.failed.as_deref(),
        Some("Could not load subagents: Remote revoked this pairing")
    );
    assert_eq!(failed.loading, None);
}

#[test]
fn the_button_stands_only_where_the_tree_has_subagents_and_counts_those_working() {
    let top = SessionId::new();
    assert_eq!(
        in_tree(
            &read(tree(top, Vec::new())),
            REMOTE,
            &reference(REMOTE, top),
            None,
            &Pairings::default()
        )
        .button,
        None
    );
    assert_eq!(
        in_tree(
            &TreeState::default(),
            REMOTE,
            &reference(REMOTE, top),
            None,
            &Pairings::default()
        )
        .button,
        None
    );

    let settled = entry("Reader", top, 0, ActivityStatus::Completed);
    let working = entry("Explorer", top, 1, ActivityStatus::Active);
    let one = in_tree(
        &read(tree(top, vec![settled.clone()])),
        REMOTE,
        &reference(REMOTE, top),
        None,
        &Pairings::default(),
    );
    assert_eq!(
        one.button,
        Some(TreeButton {
            working: None,
            label: "1 subagent".to_owned(),
            title: "Subagents".to_owned()
        })
    );
    assert!(!one.subagent, "the top-level Session is no Subagent's");
    let two = in_tree(
        &read(tree(top, vec![settled, working])),
        REMOTE,
        &reference(REMOTE, top),
        None,
        &Pairings::default(),
    );
    assert_eq!(
        two.button,
        Some(TreeButton {
            working: Some("1".to_owned()),
            label: "2 subagents, 1 working".to_owned(),
            title: "Subagents".to_owned()
        })
    );
}

#[test]
fn a_subagents_session_is_named_by_its_name_and_model() {
    let top = SessionId::new();
    let mut explorer = entry("Explorer", top, 0, ActivityStatus::Active);
    explorer.model = Some(ModelId::new("haiku"));
    let framed = in_tree(
        &read(tree(top, vec![explorer.clone()])),
        REMOTE,
        &reference(REMOTE, explorer.session_id),
        None,
        &Pairings::default(),
    );
    assert!(framed.subagent);
    assert_eq!(framed.named.as_deref(), Some("Explorer · haiku"));
    assert_eq!(
        framed.title.as_deref(),
        Some("Explorer's task"),
        "what it was asked titles it until it is read"
    );
}

#[test]
fn a_subagent_is_stopped_alone_where_brokered_or_where_its_provider_can() {
    let top = SessionId::new();
    let child = entry("Explorer", top, 0, ActivityStatus::Active);
    let grandchild = entry("Reader", child.session_id, 0, ActivityStatus::Active);
    let mut state = read(tree(top, vec![child.clone(), grandchild.clone()]));
    let stops = |state: &TreeState, session: SessionId| {
        let offered = in_tree(
            state,
            REMOTE,
            &reference(REMOTE, session),
            None,
            &Pairings::default(),
        )
        .stoppable;
        let swiped = sheet(state, REMOTE, &reference(REMOTE, top), &Pairings::default())
            .rows
            .iter()
            .find(|row| row.session.as_deref() == Some(&*format!("{REMOTE}/{session}")))
            .expect("its entry")
            .stop
            .is_some();
        assert_eq!(offered, swiped, "its bar and its swipe agree");
        offered
    };
    // Beneath a Session on Claude, a native Subagent runs on Claude too.
    assert!(stops(&state, child.session_id));
    assert!(stops(&state, grandchild.session_id));

    // On a Provider that cannot, neither is offered.
    let Reading::Read(tree) = &mut state.reading else {
        unreachable!()
    };
    tree.top_level.provider = Some(ProviderId::new("copilot"));
    assert!(!stops(&state, child.session_id));
    // What an open Subagent read of its own says where it runs.
    state.known.insert(
        child.session_id,
        Known {
            provider: Some(ProviderId::new("codex")),
            ..Known::default()
        },
    );
    assert!(stops(&state, child.session_id));
    assert!(
        stops(&state, grandchild.session_id),
        "and its own beneath it"
    );

    // One Shaman spawned through the Broker always may.
    state.known.clear();
    assert!(!stops(&state, grandchild.session_id));
    state.known.insert(
        child.session_id,
        Known {
            brokered: vec![grandchild.session_id],
            ..Known::default()
        },
    );
    assert!(stops(&state, grandchild.session_id));

    // A settled one offers nothing to stop.
    let settled = entry("Writer", top, 1, ActivityStatus::Completed);
    let state = read(self::tree(top, vec![settled.clone()]));
    assert!(
        sheet(
            &state,
            REMOTE,
            &reference(REMOTE, top),
            &Pairings::default()
        )
        .rows[1]
            .stop
            .is_none()
    );
}

/// A Session's snapshot holding a row of the Subagent `name`, or, where
/// `parent` names one, a Subagent's own.
fn snapshot_with_subagents(parent: Option<SessionId>) -> SessionSnapshot {
    let mut snapshot = shaman_client::testing::session_snapshot(SessionId::new(), 1);
    snapshot.session.parent = parent;
    if parent.is_none() {
        snapshot.activities.push(Activity::Subagent {
            id: shaman_protocol::ActivityId::new(),
            turn_id: shaman_protocol::TurnId::new(),
            status: ActivityStatus::Active,
            name: "Explorer".to_owned(),
            description: String::new(),
            model: None,
            session_id: SessionId::new(),
            brokered: false,
            duration_ms: None,
            delegated_at: None,
            origin: None,
            origin_fingerprint: None,
            workspace_path: None,
        });
    }
    snapshot
}

#[test]
fn the_button_stands_where_the_session_shows_subagents_though_its_tree_is_not_read() {
    let open = SessionId::new();
    let uncounted = Some(TreeButton {
        working: None,
        label: "Subagents".to_owned(),
        title: "Subagents".to_owned(),
    });
    let spawner = snapshot_with_subagents(None);
    let subagent = snapshot_with_subagents(Some(SessionId::new()));
    let lone = shaman_client::testing::session_snapshot(SessionId::new(), 1);
    let failed = TreeState {
        reading: Reading::Failed("No such session".to_owned()),
        known: HashMap::new(),
    };
    for state in [&TreeState::default(), &failed] {
        assert_eq!(
            in_tree(
                state,
                REMOTE,
                &reference(REMOTE, open),
                Some(&spawner),
                &Pairings::default()
            )
            .button,
            uncounted
        );
        assert_eq!(
            in_tree(
                state,
                REMOTE,
                &reference(REMOTE, open),
                Some(&subagent),
                &Pairings::default()
            )
            .button,
            uncounted
        );
        assert_eq!(
            in_tree(
                state,
                REMOTE,
                &reference(REMOTE, open),
                Some(&lone),
                &Pairings::default()
            )
            .button,
            None,
            "no subagents"
        );
    }
    // A tree read that has yet to hear of the spawn still offers it.
    assert_eq!(
        in_tree(
            &read(tree(open, Vec::new())),
            REMOTE,
            &reference(REMOTE, open),
            Some(&spawner),
            &Pairings::default()
        )
        .button,
        uncounted
    );
}

/// A Remote whose trees stream as `trees` says, counting each one asked for
/// and each one let go.
struct Remote {
    commands: SessionCommands,
    asked: Arc<AtomicUsize>,
    open: Arc<AtomicUsize>,
    changes: Arc<Mutex<Vec<tokio::sync::mpsc::UnboundedSender<bytes::Bytes>>>>,
}

/// Counts down the streams open as it drops with one.
struct Open(Arc<AtomicUsize>);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Remote {
    fn new(answered: SubagentTreeSnapshot) -> Self {
        Self::answering(move |_| answered.clone())
    }

    /// A Remote answering the tree asked for through each Session as
    /// `answer` says.
    fn answering(
        answer: impl Fn(SessionId) -> SubagentTreeSnapshot + Send + Sync + 'static,
    ) -> Self {
        let answer = Arc::new(answer);
        let asked = Arc::new(AtomicUsize::new(0));
        let open = Arc::new(AtomicUsize::new(0));
        let changes = Arc::new(Mutex::new(Vec::new()));
        let transport = {
            let (asked, open, changes) = (asked.clone(), open.clone(), changes.clone());
            let answer = answer.clone();
            shaman_client::testing::Answering::new(move |request| {
                assert!(request.uri().path().ends_with("/subagent-tree"));
                asked.fetch_add(1, Ordering::AcqRel);
                open.fetch_add(1, Ordering::AcqRel);
                let held = Open(open.clone());
                let (more, rest) = tokio::sync::mpsc::unbounded_channel();
                changes.lock().unwrap().push(more);
                let through = request
                    .uri()
                    .path()
                    .trim_end_matches("/subagent-tree")
                    .rsplit('/')
                    .next()
                    .and_then(|id| {
                        serde_json::from_value(serde_json::Value::String(id.to_owned())).ok()
                    })
                    .expect("a tree is asked for through a Session");
                let first = bytes::Bytes::from(format!(
                    "event: {SUBAGENT_TREE_SNAPSHOT_EVENT}\nid: 1\ndata: {}\n\n",
                    serde_json::to_string(&answer(through)).unwrap()
                ));
                let rest = futures_util::stream::unfold((rest, held), |(mut rest, held)| async {
                    rest.recv().await.map(|chunk| (chunk, (rest, held)))
                });
                async move {
                    Ok(http::Response::new(shaman_client::testing::streamed(
                        futures_util::stream::StreamExt::chain(
                            futures_util::stream::iter([first]),
                            rest,
                        ),
                    )))
                }
            })
        };
        Self {
            commands: SessionCommands::new(
                transport,
                SessionCommandTimings {
                    initial_recovery_backoff: Duration::from_millis(5),
                    max_recovery_backoff: Duration::from_millis(5),
                    attachment_fetch_timeout: Duration::from_secs(5),
                    session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
                },
            ),
            asked,
            open,
            changes,
        }
    }

    /// Sends `change` down every stream still open.
    fn change(&self, revision: u64, change: SubagentTreeChange) {
        let data = serde_json::to_string(&SubagentTreeUpdate {
            revision: SubagentTreeRevision(revision),
            change,
        })
        .unwrap();
        for more in self.changes.lock().unwrap().iter() {
            let _ = more.send(bytes::Bytes::from(format!(
                "event: {SUBAGENT_TREE_UPDATED_EVENT}\nid: {revision}\ndata: {data}\n\n"
            )));
        }
    }
}

impl Remote {
    /// Sends, down every stream still open, a change of a kind only a newer
    /// Server knows.
    fn change_unknown(&self, revision: u64) {
        let data = serde_json::json!({
            "revision": revision,
            "change": { "type": "subagent_mood_changed", "mood": "sunny" },
        });
        for more in self.changes.lock().unwrap().iter() {
            let _ = more.send(bytes::Bytes::from(format!(
                "event: {SUBAGENT_TREE_UPDATED_EVENT}\nid: {revision}\ndata: {data}\n\n"
            )));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_a_newer_server_sent_on_a_tree_is_passed_over_and_its_remote_said_newer() {
    let top = SessionId::new();
    let child = entry("Explorer", top, 0, ActivityStatus::Active);
    let remote = Remote::new(tree(top, vec![child]));
    let notices = Notices::default();
    let trees = Trees::new(Handle::current(), notices.clone());
    let window = notices.window();
    let mut shown = window.shown();

    let held = trees.hold(REMOTE, top, &remote.commands, never_apart());
    seen_until(&held, is_read).await;
    remote.change_unknown(2);
    remote.change_unknown(3);

    let said = tokio::time::timeout(WITHIN, shown.wait_for(Option::is_some))
        .await
        .expect("said in time")
        .expect("the notices stand")
        .clone()
        .unwrap();
    assert_eq!(
        said.words,
        "The server runs a newer Shaman; some things may not show"
    );
    window.seen(said.id);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(*shown.borrow(), None, "said once, for both");
    assert!(is_read(&held.seen().borrow()), "the tree reads on");
}

const WITHIN: Duration = Duration::from_secs(5);

/// A Remote's reading that never says it and the phone are apart.
fn never_apart() -> watch::Receiver<Option<Behind>> {
    watch::channel(None).1
}

async fn until(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(WITHIN, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} in time"));
}

async fn seen_until(lease: &Lease, shown: impl Fn(&TreeState) -> bool) -> TreeState {
    let mut seen = lease.seen();
    tokio::time::timeout(WITHIN, seen.wait_for(|state| shown(state)))
        .await
        .expect("seen in time")
        .expect("the tree stands")
        .clone()
}

fn is_read(state: &TreeState) -> bool {
    matches!(state.reading, Reading::Read(_))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tree_is_read_once_for_as_long_as_any_session_of_it_is_open() {
    let top = SessionId::new();
    let child = entry("Explorer", top, 0, ActivityStatus::Active);
    let remote = Remote::new(tree(top, vec![child.clone()]));
    let trees = Trees::new(Handle::current(), Notices::default());

    let parent = trees.hold(REMOTE, top, &remote.commands, never_apart());
    seen_until(&parent, is_read).await;
    // The Subagent opened from it joins the tree already read.
    let subagent = trees.hold(REMOTE, child.session_id, &remote.commands, never_apart());
    assert!(is_read(&subagent.seen().borrow()), "read at once");
    assert_eq!(remote.asked.load(Ordering::Acquire), 1);
    assert_eq!(trees.read(), 1);

    // The parent popped, the Subagent still open keeps the tree read.
    drop(parent);
    remote.change(
        2,
        SubagentTreeChange::SubagentWorkingChanged {
            session_id: child.session_id,
            status: ActivityStatus::Completed,
            worked_ms: Some(9_000),
            working_since: None,
            monitoring_since: None,
        },
    );
    let settled = seen_until(&subagent, |state| {
        matches!(&state.reading, Reading::Read(tree)
            if tree.subagents[0].status == ActivityStatus::Completed)
    })
    .await;
    assert!(matches!(settled.reading, Reading::Read(_)));
    assert_eq!(remote.open.load(Ordering::Acquire), 1);

    // The last let go, the stream ends.
    drop(subagent);
    until("the stream let go", || {
        remote.open.load(Ordering::Acquire) == 0
    })
    .await;
    assert_eq!(trees.read(), 0);
    assert_eq!(remote.asked.load(Ordering::Acquire), 1, "never asked again");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_sessions_of_one_tree_opened_before_it_is_read_are_made_one_tree() {
    let top = SessionId::new();
    let child = entry("Explorer", top, 0, ActivityStatus::Active);
    let remote = Remote::new(tree(top, vec![child.clone()]));
    let trees = Trees::new(Handle::current(), Notices::default());

    let (parent, subagent) = {
        // Held together, before either stream has answered.
        let parent = trees.hold(REMOTE, top, &remote.commands, never_apart());
        let subagent = trees.hold(REMOTE, child.session_id, &remote.commands, never_apart());
        (parent, subagent)
    };
    seen_until(&parent, is_read).await;
    seen_until(&subagent, is_read).await;
    until("one stream let go", || {
        remote.open.load(Ordering::Acquire) == 1
    })
    .await;
    assert_eq!(trees.read(), 1);

    // What each knows of its own reaches the other.
    subagent.know(Known {
        provider: Some(ProviderId::new("codex")),
        ..Known::default()
    });
    let known = seen_until(&parent, |state| state.known.contains_key(&child.session_id)).await;
    assert_eq!(
        known.known[&child.session_id].provider,
        Some(ProviderId::new("codex"))
    );
    drop(parent);
    drop(subagent);
    until("the stream let go", || {
        remote.open.load(Ordering::Acquire) == 0
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_tree_could_not_be_read_joins_it_once_another_reads_it() {
    let top = SessionId::new();
    let child = entry("Explorer", top, 0, ActivityStatus::Active);
    let refusing = SessionCommands::new(
        Arc::new(shaman_client::testing::ScriptedTransport::new(vec![Ok(
            shaman_client::testing::refusal(
                http::StatusCode::NOT_FOUND,
                &shaman_protocol::SessionError::new(
                    shaman_protocol::SessionErrorCode::SessionNotFound,
                    "No such session",
                ),
            ),
        )])),
        SessionCommandTimings {
            initial_recovery_backoff: Duration::from_millis(5),
            max_recovery_backoff: Duration::from_millis(5),
            attachment_fetch_timeout: Duration::from_secs(5),
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
        },
    );
    let remote = Remote::new(tree(top, vec![child.clone()]));
    let trees = Trees::new(Handle::current(), Notices::default());

    let first = trees.hold(REMOTE, child.session_id, &refusing, never_apart());
    let failed = seen_until(&first, |state| matches!(state.reading, Reading::Failed(_))).await;
    let Reading::Failed(why) = failed.reading else {
        unreachable!()
    };
    assert!(why.contains("No such session"), "{why}");

    // The parent opened, its tree read, the Subagent's screen reads it too.
    let parent = trees.hold(REMOTE, top, &remote.commands, never_apart());
    seen_until(&parent, is_read).await;
    seen_until(&first, is_read).await;
    assert_eq!(trees.read(), 1, "the failure went with the Session it held");
    drop(parent);
    drop(first);
    until("the stream let go", || {
        remote.open.load(Ordering::Acquire) == 0
    })
    .await;
}

/// The key of a Server the heading Server is paired with, which this phone
/// holds a Pairing with too.
use super::fixtures::LAB;

/// The key of a Server the heading Server is paired with, which this phone
/// is not.
const ATTIC: &str = "attic-key";

/// The phone's Pairings: the Server heading the tree, which it calls
/// "desk", and the lab, which it calls "lab" and the desk calls "build".
fn pairings() -> Pairings {
    super::fixtures::desk_and_lab()
}

/// What the button and the sheet over the Session `snapshot` is of head its
/// tree by while it is read as `reading`, with what the Session has read of
/// its own known.
fn headed(reading: Reading, snapshot: &SessionSnapshot) -> (String, String) {
    let open = snapshot.session.id;
    let state = TreeState {
        reading,
        known: HashMap::from([(open, Known::of(snapshot))]),
    };
    let button = in_tree(
        &state,
        REMOTE,
        &reference(REMOTE, open),
        Some(snapshot),
        &Pairings::default(),
    )
    .button;
    (
        button.expect("the button stands").title,
        sheet(&state, REMOTE, &reference(REMOTE, open), &pairings()).title,
    )
}

#[test]
fn every_tree_is_headed_subagents_read_or_not_whoever_heads_it() {
    // A Sidekick's own Session, which works in the Sidekick's Workspace.
    let mut sidekicks_own = snapshot_with_subagents(None);
    sidekicks_own.session.workspace.path = std::path::PathBuf::from("/data/sidekick");
    let lone = snapshot_with_subagents(None);
    let subagent = snapshot_with_subagents(Some(lone.session.id));
    for reading in [
        Reading::Loading,
        Reading::Failed("Remote revoked this pairing".to_owned()),
        Reading::Read(Box::new(tree(sidekicks_own.session.id, Vec::new()))),
    ] {
        for snapshot in [&sidekicks_own, &lone, &subagent] {
            assert_eq!(
                headed(reading.clone(), snapshot),
                ("Subagents".to_owned(), "Subagents".to_owned())
            );
        }
    }
}

#[test]
fn a_session_is_reached_through_the_pairing_its_key_names() {
    let session = SessionId::new();
    let pairings = pairings();
    assert_eq!(
        pairings.reach(Naming {
            heading: REMOTE,
            origin: None,
            origin_fingerprint: None,
            session_id: session,
        }),
        Reached::Opens {
            reference: format!("{REMOTE}/{session}"),
            on: None
        }
    );
    assert_eq!(
        pairings.reach(Naming {
            heading: REMOTE,
            origin: Some("build"),
            origin_fingerprint: Some(LAB),
            session_id: session,
        }),
        Reached::Opens {
            reference: format!("{LAB}/{session}"),
            on: Some("lab".to_owned())
        },
        "named as the phone names it, whatever the heading Server calls it"
    );
    assert_eq!(
        pairings.reach(Naming {
            heading: REMOTE,
            origin: Some("lab"),
            origin_fingerprint: Some(ATTIC),
            session_id: session,
        }),
        Reached::Closed {
            on: "lab".to_owned(),
            why: "This phone is not paired with lab".to_owned()
        },
        "a name the phone knows another Server by means nothing: only the key does"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tree_whose_top_level_session_is_deleted_is_gone_for_every_session_of_it() {
    let top = SessionId::new();
    let reading = entry("Reader", top, 0, ActivityStatus::Active);
    let writing = entry("Writer", reading.session_id, 0, ActivityStatus::Active);
    let (reader, writer) = (reading.session_id, writing.session_id);
    let remote = Remote::new(tree(top, vec![reading, writing]));
    let trees = Trees::new(Handle::current(), Notices::default());
    let heading = trees.hold(REMOTE, top, &remote.commands, never_apart());
    seen_until(&heading, is_read).await;
    // A Subagent and the Subagent beneath it, opened here, join the tree
    // already read.
    let subagent = trees.hold(REMOTE, reader, &remote.commands, never_apart());
    let beneath = trees.hold(REMOTE, writer, &remote.commands, never_apart());
    until("the trees are made one", || trees.read() == 1).await;

    remote.change(2, SubagentTreeChange::TreeDeleted);
    for lease in [&heading, &subagent, &beneath] {
        seen_until(lease, |state| state.reading == Reading::Gone).await;
    }
    assert_eq!(remote.asked.load(Ordering::Acquire), 1, "none read again");
}

/// The Server heading the tree, its catalog naming its one Provider, an ACP
/// Provider called "Gemini CLI" that can do what `capabilities` says.
fn heading_on_gemini(capabilities: shaman_protocol::ProviderCapabilities) -> Pairings {
    Pairings(vec![Paired {
        paths: None,
        answers: true,
        access: shaman_client_model::remote_access::RemoteAccess::new("desk", None),
        fingerprint: REMOTE.to_owned(),
        name: "desk".to_owned(),
        providers: Providers::acp("gemini", "Gemini CLI", capabilities),
    }])
}

#[test]
fn an_acp_providers_entry_is_named_and_led_as_its_servers_catalog_says() {
    let top = SessionId::new();
    let mut tree = tree(top, Vec::new());
    tree.top_level.provider = Some(ProviderId::new("gemini"));
    tree.top_level.model = Some(ModelId::new("gemini-3-pro"));
    let state = read(tree);

    let named = sheet(
        &state,
        REMOTE,
        &reference(REMOTE, top),
        &heading_on_gemini(shaman_protocol::ProviderCapabilities::default()),
    );
    assert_eq!(
        named.rows[0].line.as_deref(),
        Some("Gemini CLI · gemini-3-pro")
    );
    assert_eq!(
        named.rows[0].provider_glyph,
        Some(shaman_icons::ACP_PROVIDER.to_string())
    );

    // Before its catalog is in hand, it goes by its identifier, text alone.
    let bare = sheet(
        &state,
        REMOTE,
        &reference(REMOTE, top),
        &Pairings::default(),
    );
    assert_eq!(bare.rows[0].line.as_deref(), Some("gemini · gemini-3-pro"));
    assert_eq!(bare.rows[0].provider_glyph, None);

    // A Native Provider is led by its own, catalogued or not.
    let mut native = tree_of(&state);
    native.top_level.provider = Some(ProviderId::new("claude"));
    let native = sheet(
        &read(native),
        REMOTE,
        &reference(REMOTE, top),
        &Pairings::default(),
    );
    assert_eq!(
        native.rows[0].line.as_deref(),
        Some("Claude · gemini-3-pro")
    );
    assert_eq!(
        native.rows[0].provider_glyph,
        shaman_icons::provider_glyph("claude").map(String::from)
    );
}

/// The tree `state` has read.
fn tree_of(state: &TreeState) -> SubagentTreeSnapshot {
    let Reading::Read(tree) = &state.reading else {
        unreachable!("read")
    };
    (**tree).clone()
}

#[test]
fn a_subagent_is_stopped_alone_where_its_servers_catalog_says_its_provider_can() {
    let top = SessionId::new();
    let child = entry("Explorer", top, 0, ActivityStatus::Active);
    let mut tree = tree(top, vec![child.clone()]);
    tree.top_level.provider = Some(ProviderId::new("gemini"));
    let state = read(tree);
    let stops = |pairings: &Pairings| {
        let offered = in_tree(
            &state,
            REMOTE,
            &reference(REMOTE, child.session_id),
            None,
            pairings,
        )
        .stoppable;
        let swiped = sheet(&state, REMOTE, &reference(REMOTE, top), pairings).rows[1]
            .stop
            .is_some();
        assert_eq!(offered, swiped, "its bar and its swipe agree");
        offered
    };
    let can = shaman_protocol::ProviderCapabilities {
        supports_subagent_stop: true,
        ..shaman_protocol::ProviderCapabilities::default()
    };
    assert!(stops(&heading_on_gemini(can)));
    assert!(!stops(&heading_on_gemini(
        shaman_protocol::ProviderCapabilities::default()
    )));
    assert!(
        !stops(&Pairings::default()),
        "a Provider no catalog says can is not taken to"
    );
}

/// Where an entry says its Session works, as one line.
fn placed(row: &TreeRow) -> Option<String> {
    row.place.as_ref().map(|place| place.words.clone())
}

/// The phone's Pairings with the desk heading the tree and the lab, each
/// having said how it spells its paths: the desk as Unix does, the lab as
/// Windows does.
fn pairings_with_paths() -> Pairings {
    let spelled = |style| WorkspacePaths {
        home: None,
        style,
        sidekick_workspace: None,
    };
    let Pairings(mut paired) = pairings();
    paired[0].paths = Some(spelled(shaman_protocol::PathStyle::Unix));
    paired[1].paths = Some(spelled(shaman_protocol::PathStyle::Windows));
    Pairings(paired)
}

/// A remote brokered Subagent `name` of the tree, spawned by `parent` on
/// the desk, living on the Server the desk calls `origin` whose key is
/// `key`, and working in `workspace` there.
fn remote_entry(
    name: &str,
    parent: SessionId,
    (origin, key): (&str, &str),
    workspace: &str,
) -> SubagentTreeEntry {
    SubagentTreeEntry {
        origin: Some(origin.to_owned()),
        origin_fingerprint: Some(key.to_owned()),
        workspace_path: std::path::PathBuf::from(workspace),
        brokered: true,
        ..entry(name, parent, 0, ActivityStatus::Active)
    }
}

#[test]
fn an_entry_names_where_it_works_only_where_that_differs_from_its_spawners() {
    let top = SessionId::new();
    let mut tree = tree(top, Vec::new());
    tree.top_level.workspace_path = std::path::PathBuf::from("/work/shaman");
    // Where its spawner works, it says nothing of where.
    let mut beside = entry("Reader", top, 0, ActivityStatus::Completed);
    beside.workspace_path = std::path::PathBuf::from("/work/shaman");
    // In another Workspace of the desk's, its Workspace alone.
    let mut elsewhere = entry("Writer", top, 1, ActivityStatus::Completed);
    elsewhere.workspace_path = std::path::PathBuf::from("/work/docs");
    elsewhere.workspace_icon = Some("md-bug".to_owned());
    // On the lab, which the desk calls "build": the phone's own name for it,
    // and its Workspace in the lab's own spelling.
    let on_lab = remote_entry("Parser", top, ("build", LAB), r"C:\src\parser");
    // Beneath it on the lab, where it works: nothing.
    let mut below_on_lab = entry("Lexer", on_lab.session_id, 0, ActivityStatus::Active);
    below_on_lab.origin = Some("build".to_owned());
    below_on_lab.origin_fingerprint = Some(LAB.to_owned());
    below_on_lab.parent_origin = Some("build".to_owned());
    below_on_lab.workspace_path = std::path::PathBuf::from(r"C:\src\parser");
    // Beneath it on the lab, moved to another Workspace there: the lab is
    // still named, as it is not the Server heading the tree.
    let mut moved_on_lab = below_on_lab.clone();
    moved_on_lab.session_id = SessionId::new();
    moved_on_lab.name = "Linter".to_owned();
    moved_on_lab.spawn_order = 1;
    moved_on_lab.workspace_path = std::path::PathBuf::from(r"C:\src\lint");
    tree.subagents = vec![
        beside.clone(),
        elsewhere.clone(),
        on_lab.clone(),
        below_on_lab.clone(),
        moved_on_lab.clone(),
    ];
    let state = read(tree);
    let sheet = sheet(
        &state,
        REMOTE,
        &reference(REMOTE, top),
        &pairings_with_paths(),
    );
    let row = |name: &str| {
        sheet
            .rows
            .iter()
            .find(|row| {
                row.line
                    .as_deref()
                    .is_some_and(|line| line.starts_with(name))
            })
            .unwrap_or_else(|| panic!("{name}'s entry"))
            .clone()
    };

    // The top-level Session names its own Workspace, as the tree spans more
    // than one place.
    assert_eq!(placed(&sheet.rows[0]).as_deref(), Some("shaman"));
    assert_eq!(placed(&row("Reader")), None);
    let writer = row("Writer");
    assert_eq!(placed(&writer).as_deref(), Some("docs"));
    let place = writer.place.expect("where it works");
    assert_eq!(place.remote_glyph, None);
    assert_eq!(
        place.workspace_glyph,
        shaman_icons::glyph("md-bug").map(String::from)
    );
    let parser = row("Parser");
    assert_eq!(placed(&parser).as_deref(), Some("lab · parser"));
    assert_eq!(
        parser.place.expect("where it works").remote_glyph,
        Some(shaman_icons::MONITOR.to_string())
    );
    assert_eq!(placed(&row("Lexer")), None);
    assert_eq!(placed(&row("Linter")).as_deref(), Some("lab · lint"));

    // A tree all in one place names no place at all.
    let lone = read(self::tree(
        top,
        vec![entry("Reader", top, 0, ActivityStatus::Active)],
    ));
    let lone = super::sheet(
        &lone,
        REMOTE,
        &reference(REMOTE, top),
        &pairings_with_paths(),
    );
    assert!(lone.rows.iter().all(|row| row.place.is_none()));
}

#[test]
fn an_entry_on_a_server_the_phone_holds_no_pairing_with_names_it_as_the_heading_server_does() {
    let top = SessionId::new();
    // The attic, which the phone holds no Pairing with, so has not heard how
    // it spells its paths: its Workspace is named on either separator.
    let in_attic = remote_entry("Lights", top, ("attic", ATTIC), r"D:\home\lights\");
    // One from a Server too old to give the key of the Server it names.
    let mut keyless = remote_entry("Parser", top, ("build", LAB), "/srv/parser");
    keyless.origin_fingerprint = None;
    keyless.spawn_order = 1;
    let state = read(tree(top, vec![in_attic.clone(), keyless.clone()]));
    let sheet = sheet(&state, REMOTE, &reference(REMOTE, top), &pairings());
    let lights = &sheet.rows[2];
    assert_eq!(lights.title, "Lights's task");
    assert_eq!(placed(lights).as_deref(), Some("attic · lights"));
    assert_eq!(lights.session, None, "it opens nothing here");
    assert_eq!(
        lights.note.as_deref(),
        Some("This phone is not paired with attic")
    );
    assert_eq!(lights.stop, None, "nor is it stopped from here");
    let parser = &sheet.rows[1];
    assert_eq!(placed(parser).as_deref(), Some("build · parser"));
    assert_eq!(parser.session, None);
    assert_eq!(
        parser.note.as_deref(),
        Some("Update desk to open this here")
    );
    assert_eq!(parser.stop, None);
}

#[test]
fn a_remote_subagent_on_a_server_the_phone_is_paired_with_opens_and_stops_there() {
    let top = SessionId::new();
    let on_lab = remote_entry("Parser", top, ("build", LAB), "/srv/parser");
    let state = read(tree(top, vec![on_lab.clone()]));
    let opens_on_lab = reference(LAB, on_lab.session_id);
    let sheet = sheet(&state, REMOTE, &opens_on_lab, &pairings());
    let parser = &sheet.rows[1];
    assert_eq!(parser.session.as_deref(), Some(opens_on_lab.as_str()));
    assert_eq!(parser.note, None);
    assert_eq!(
        parser.stop.as_deref(),
        Some("Stop"),
        "a brokered one stops alone"
    );
    assert!(
        parser.open,
        "open on the lab, it is highlighted in the desk's tree"
    );
    assert!(!sheet.rows[0].open);
    assert_eq!(parser.id, format!("{}@build", on_lab.session_id));

    // Its own screen, open on the lab from inside the desk's tree, is the
    // Subagent's, which can be stopped alone, and names where it works.
    let framed = in_tree(&state, REMOTE, &opens_on_lab, None, &pairings());
    assert!(framed.subagent);
    assert!(framed.stoppable);
    assert_eq!(framed.named.as_deref(), Some("Parser"));
    assert_eq!(
        framed.place.map(|place| place.words).as_deref(),
        Some("lab · parser")
    );
    assert!(framed.place_differs);
    assert_eq!(
        framed.names,
        [SubagentName {
            opens: opens_on_lab.clone(),
            name: "Parser".to_owned()
        }],
        "its bar names it by the reference it opens by"
    );

    // Its Server not answering the desk, it is drawn dimmed, opens nothing
    // and offers nothing to stop, and keeps where it last worked.
    let mut silent = on_lab;
    silent.unanswered = true;
    let state = read(tree(top, vec![silent]));
    let sheet = super::sheet(&state, REMOTE, &reference(REMOTE, top), &pairings());
    let parser = &sheet.rows[1];
    assert!(parser.dimmed);
    assert_eq!(parser.line.as_deref(), Some("Parser · not answering"));
    assert_eq!(parser.session, None);
    assert_eq!(parser.stop, None);
    assert_eq!(parser.trailing, None);
    assert_eq!(placed(parser).as_deref(), Some("lab · parser"));
}

#[test]
fn a_subagent_a_peer_spawned_opened_apart_from_its_tree_says_whose_it_is() {
    let top = SessionId::new();
    let mut tree = tree(top, Vec::new());
    tree.top_level.remote_parent = Some(shaman_protocol::RemoteParent {
        peer_fingerprint: "desk-key".to_owned(),
        peer_name: "desk".to_owned(),
        parent_session_id: SessionId::new(),
        root_session_id: SessionId::new(),
        delegator_name: None,
        subagent_name: Some("Parser".to_owned()),
        ancestor_depth: 1,
        origin_max_depth: 4,
        origin_max_concurrent: 10,
        forge: Default::default(),
    });
    let state = read(tree);
    let framed = in_tree(
        &state,
        LAB,
        &reference(LAB, top),
        None,
        &Pairings::default(),
    );
    assert!(framed.subagent);
    assert!(framed.stoppable, "a peer-owned Subagent is a brokered one");
    assert_eq!(framed.named.as_deref(), Some("Parser · opus"));
    assert_eq!(framed.from.as_deref(), Some("desk"));
    assert_eq!(framed.place, None);
    // Nothing leads back to the Session that spawned it on its Peer: its
    // sheet is headed by itself.
    let sheet = sheet(&state, LAB, &reference(LAB, top), &Pairings::default());
    assert_eq!(sheet.rows.len(), 1);
    assert_eq!(sheet.rows[0].session, Some(reference(LAB, top)));
    assert!(sheet.rows[0].open);
}

/// The phone's Pairings with the desk and the lab, the lab's catalog naming
/// its one Provider, "codex", able to do what `capabilities` says, and the
/// lab answering this phone as `answers` says.
fn lab_on_codex(capabilities: shaman_protocol::ProviderCapabilities, answers: bool) -> Pairings {
    let Pairings(mut paired) = pairings();
    paired[1].providers = Providers::acp("codex", "Codex", capabilities);
    paired[1].answers = answers;
    Pairings(paired)
}

#[test]
fn a_native_subagent_on_another_server_stops_where_that_servers_catalog_says_its_provider_can() {
    let top = SessionId::new();
    let mut native = remote_entry("Parser", top, ("build", LAB), "/srv/parser");
    native.brokered = false;
    native.provider = Some(ProviderId::new("codex"));
    let state = read(tree(top, vec![native.clone()]));
    let opens = reference(LAB, native.session_id);
    let stops = |pairings: &Pairings| {
        let offered = in_tree(&state, REMOTE, &opens, None, pairings).stoppable;
        let swiped = sheet(&state, REMOTE, &reference(REMOTE, top), pairings).rows[1]
            .stop
            .is_some();
        assert_eq!(offered, swiped, "its bar and its swipe agree");
        offered
    };
    let can = shaman_protocol::ProviderCapabilities {
        supports_subagent_stop: true,
        ..shaman_protocol::ProviderCapabilities::default()
    };
    assert!(stops(&lab_on_codex(can.clone(), true)));
    assert!(
        !stops(&lab_on_codex(
            shaman_protocol::ProviderCapabilities::default(),
            true
        )),
        "as the lab's catalog says, not the desk's"
    );
}

#[test]
fn a_native_subagents_own_provider_says_whether_it_stops_alone_before_its_spawners() {
    let top = SessionId::new();
    let mut child = entry("Explorer", top, 0, ActivityStatus::Active);
    child.provider = Some(ProviderId::new("gemini"));
    let mut tree = tree(top, vec![child.clone()]);
    // The top-level Session runs on Claude, which can; the Subagent on an
    // ACP Provider, which cannot.
    tree.top_level.provider = Some(ProviderId::new("claude"));
    let state = read(tree);
    let framed = in_tree(
        &state,
        REMOTE,
        &reference(REMOTE, child.session_id),
        None,
        &heading_on_gemini(shaman_protocol::ProviderCapabilities::default()),
    );
    assert!(!framed.stoppable);
}

#[test]
fn a_subagent_is_offered_no_stop_while_the_phone_does_not_reach_its_server() {
    let top = SessionId::new();
    let on_lab = remote_entry("Parser", top, ("build", LAB), "/srv/parser");
    let state = read(tree(top, vec![on_lab.clone()]));
    let opens = reference(LAB, on_lab.session_id);
    let unreached = lab_on_codex(shaman_protocol::ProviderCapabilities::default(), false);
    let sheet = sheet(&state, REMOTE, &reference(REMOTE, top), &unreached);
    assert_eq!(
        sheet.rows[1].session.as_deref(),
        Some(opens.as_str()),
        "it still opens"
    );
    assert_eq!(sheet.rows[1].stop, None, "but offers no stop");
    assert!(!in_tree(&state, REMOTE, &opens, None, &unreached).stoppable);
}

#[test]
fn a_session_named_by_a_server_too_old_to_give_its_key_says_to_update_the_server_heading_it() {
    let session = SessionId::new();
    let keyless = |heading| Naming {
        heading,
        origin: Some("build"),
        origin_fingerprint: None,
        session_id: session,
    };
    assert_eq!(
        pairings().reach(keyless(REMOTE)),
        Reached::Closed {
            on: "build".to_owned(),
            why: "Update desk to open this here".to_owned(),
        }
    );
    assert_eq!(
        pairings().reach(keyless(ATTIC)),
        Reached::Closed {
            on: "build".to_owned(),
            why: "Update its server to open this here".to_owned(),
        },
        "a heading Server the phone holds no Pairing with is named by none"
    );
}

/// The Server heading the tree, letting this phone do what `grant` says.
fn heading_granting(grant: shaman_protocol::PeerGrant) -> Pairings {
    let mut pairings = heading_on_gemini(shaman_protocol::ProviderCapabilities::default());
    pairings.0[0].access = RemoteAccess::new("desk", Some(grant));
    pairings
}

#[test]
fn a_subagent_where_this_phone_may_only_read_offers_no_stop() {
    let top = SessionId::new();
    let mut explorer = entry("Explorer", top, 0, ActivityStatus::Active);
    explorer.brokered = true;
    let state = read(tree(top, vec![explorer]));
    let stop = |grant| {
        sheet(
            &state,
            REMOTE,
            &reference(REMOTE, top),
            &heading_granting(grant),
        )
        .rows[1]
            .stop
            .clone()
    };
    use shaman_protocol::PeerGrantPreset::{Observe, Operate};
    assert_eq!(stop(Operate.grant()).as_deref(), Some(STOP));
    assert_eq!(stop(Observe.grant()), None);
}

#[test]
fn a_tree_not_yet_read_where_none_may_be_says_why_and_one_read_before_stands() {
    let top = SessionId::new();
    let paused = heading_granting(shaman_protocol::PeerGrant::new(
        [],
        shaman_protocol::PostureCeiling::Ask,
    ));
    let open = reference(REMOTE, top);
    let unread = sheet(&TreeState::default(), REMOTE, &open, &paused);
    assert_eq!(unread.loading, None);
    assert_eq!(
        unread.failed.as_deref(),
        Some("Access to desk is paused. Its owner can resume it there.")
    );
    let stands = sheet(&read(tree(top, Vec::new())), REMOTE, &open, &paused);
    assert_eq!((stands.failed, stands.rows.len()), (None, 1));
}

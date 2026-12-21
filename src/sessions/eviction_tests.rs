//! A tree nothing uses is evicted to the deferred state and read back as it
//! was; one anything holds stays.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use diesel::{Connection, SqliteConnection, connection::SimpleConnection};

use super::{
    DeliveredTurnStatus, ProviderActors, ProviderTurnOutcome, Released, SessionStore, StoreOutcome,
};
use crate::{
    file_diffs::{ReportedDiffBody, ReportedFileDiff},
    protocol::{
        Activity, ActivityId, ActivityStatus, AdmitPromptRequest, AttachmentDescriptor,
        CreateSessionRequest, FileChange, FileChangeDiffs, InitialPrompt, Message, MessageId,
        MessageRole, MessageStatus, PromptDelivery, PromptId, SessionChange, SessionId,
        SessionListItem, SessionSnapshot, TurnId,
    },
    provider::{ProviderSubagentId, ProviderWatchId},
    storage::{StorageRepository, StorageWriter, StoredSubagentIdentity},
};

/// No Provider actor runs for any Session here.
struct NoActors;

impl ProviderActors for NoActors {
    fn release(&self, _owners: &[SessionId]) -> Released {
        Box::pin(async {})
    }
}

/// A store over storage the way the Server opens one, so a tree it evicts
/// can be read back, with the writer it saves through.
async fn store(data_dir: &Path) -> (StorageRepository, StorageWriter, SessionStore) {
    store_over(StorageRepository::open(data_dir).await.unwrap()).await
}

/// A store over `repository`, with the writer it saves through.
async fn store_over(
    repository: StorageRepository,
) -> (StorageRepository, StorageWriter, SessionStore) {
    let restored = repository.load_sessions().await.unwrap();
    let (writer, sink) = StorageWriter::spawn(repository.clone());
    let store = SessionStore::new(restored, sink, Vec::new(), Default::default());
    (repository, writer, store)
}

/// A Session begun by its first Prompt, at work on the Turn it began.
fn working(store: &SessionStore, workspace: &Path) -> (SessionId, TurnId) {
    let StoreOutcome::Created(snapshot) = store
        .create(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: crate::protocol::ExecutionDirectory {
                path: workspace.to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Map the storage writer".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .unwrap()
    else {
        panic!("a fresh Prompt creates a Session");
    };
    let session_id = snapshot.session.id;
    let turn_id = store
        .deliver_prompt(
            session_id,
            snapshot.prompts[0].id,
            None,
            DeliveredTurnStatus::Active,
        )
        .unwrap()
        .expect("the Prompt was still owed a Turn")
        .turn_id;
    (session_id, turn_id)
}

fn reply(turn_id: TurnId, content: &str) -> SessionChange {
    SessionChange::MessageAdded {
        message: Message {
            id: MessageId::new(),
            turn_id,
            role: MessageRole::Agent,
            status: MessageStatus::Completed,
            content: content.to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
        },
    }
}

fn settle(store: &SessionStore, session_id: SessionId, turn_id: TurnId) {
    store
        .finish_provider_turn(
            session_id,
            turn_id,
            ProviderTurnOutcome::Completed {
                trailing_output: Default::default(),
            },
        )
        .unwrap();
}

/// A settled tree: a top-level Session whose Turn spawned a native Subagent,
/// each having written a Message, every Turn settled.
fn settled_tree(store: &SessionStore, workspace: &Path) -> (SessionId, SessionId) {
    let (root_id, root_turn) = working(store, workspace);
    let child = store
        .create_subagent(
            root_id,
            StoredSubagentIdentity {
                provider: crate::protocol::ProviderId::new("codex"),
                subagent_id: ProviderSubagentId::new("explorer"),
            },
            "explorer",
            "map the seams",
            None,
        )
        .unwrap();
    store
        .publish(child.session_id, vec![reply(child.turn_id, "Two seams.")])
        .unwrap();
    settle(store, child.session_id, child.turn_id);
    store
        .publish(root_id, vec![reply(root_turn, "The writer holds a copy.")])
        .unwrap();
    settle(store, root_id, root_turn);
    (root_id, child.session_id)
}

fn snapshot(store: &SessionStore, session_id: SessionId) -> SessionSnapshot {
    store
        .snapshot(session_id)
        .expect("the Session's history is held")
}

fn database(data_dir: &Path) -> SqliteConnection {
    let mut connection =
        SqliteConnection::establish(data_dir.join("shaman.db").to_str().unwrap()).unwrap();
    connection
        .batch_execute("PRAGMA busy_timeout = 5000;")
        .unwrap();
    connection
}

#[tokio::test]
async fn a_settled_tree_nothing_holds_is_evicted_once_idle_and_reads_back_as_it_was() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (root_id, child_id) = settled_tree(&store, workspace.path());
    // A change no Turn boundary saved, which eviction lands first.
    store
        .publish(
            root_id,
            vec![SessionChange::TitleChanged {
                title: "Evicting idle trees".to_owned(),
                title_pending: false,
                icon: None,
            }],
        )
        .unwrap();

    assert!(
        store
            .evict_idle_trees(Duration::from_secs(60 * 60), &NoActors)
            .await
            .is_empty(),
        "a tree just used is not idle yet"
    );
    let (root, child) = (snapshot(&store, root_id), snapshot(&store, child_id));

    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![root_id]
    );
    assert!(store.snapshot(root_id).is_none(), "its history is evicted");
    assert!(
        store.snapshot(child_id).is_none(),
        "a tree is evicted whole"
    );
    assert!(
        store.list(None).iter().any(|item| matches!(
            item,
            SessionListItem::Readable(summary)
                if summary.session.id == root_id && summary.title == "Evicting idle trees"
        )),
        "it is listed as it was"
    );

    // Reading any Session of it reads the whole tree back.
    drop(store.hydrate(child_id).await.unwrap());
    assert_eq!(snapshot(&store, root_id), root);
    assert_eq!(snapshot(&store, child_id), child);

    // And it is evicted again once nothing uses it.
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![root_id]
    );
    drop(store.hydrate(root_id).await.unwrap());
    assert_eq!(snapshot(&store, root_id), root);
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_tree_anything_holds_stays_until_nothing_does() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;

    // Work running in it.
    let (root_id, turn_id) = working(&store, workspace.path());
    assert!(
        store
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await
            .is_empty()
    );

    // A Prompt owed a Turn by this process, which reading the history back
    // would withdraw.
    let queued = PromptId::new();
    store
        .admit(
            root_id,
            AdmitPromptRequest {
                delivery: PromptDelivery::Queue,
                prompt: InitialPrompt {
                    id: queued,
                    text: "And the tests".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
            },
            Vec::new(),
            None,
        )
        .unwrap();
    settle(&store, root_id, turn_id);
    assert!(
        store
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await
            .is_empty()
    );
    let next_turn = store
        .deliver_prompt(root_id, queued, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("the Prompt was still owed a Turn")
        .turn_id;
    settle(&store, root_id, next_turn);

    // A reader subscribed to it.
    let feed = store.subscribe(root_id).unwrap();
    assert!(
        store
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await
            .is_empty()
    );
    drop(feed);

    // A reader following its tree.
    let tree = store.subscribe_subagent_tree(root_id).unwrap();
    assert!(
        store
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await
            .is_empty()
    );
    drop(tree);

    // A Watch its Agent left running, which keeps it Monitoring.
    let watch = ProviderWatchId::new("build");
    store
        .start_watch(root_id, watch.clone(), "the build".to_owned())
        .unwrap();
    assert!(
        store
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await
            .is_empty()
    );
    store.settle_watch(root_id, &watch, false).unwrap();

    // What it owes storage, while storage refuses it.
    database(data_dir.path())
        .batch_execute(
            "CREATE TRIGGER refuse_saves BEFORE INSERT ON sessions \
             BEGIN SELECT RAISE(ROLLBACK, 'database or disk is full'); END;",
        )
        .unwrap();
    store
        .publish(
            root_id,
            vec![SessionChange::TitleChanged {
                title: "Unsaved".to_owned(),
                title_pending: false,
                icon: None,
            }],
        )
        .unwrap();
    assert!(
        store
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await
            .is_empty()
    );
    assert!(store.snapshot(root_id).is_some(), "its history stays held");
    database(data_dir.path())
        .batch_execute("DROP TRIGGER refuse_saves;")
        .unwrap();

    // Once nothing holds it, it goes.
    let held = snapshot(&store, root_id);
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![root_id]
    );
    drop(store.hydrate(root_id).await.unwrap());
    assert_eq!(snapshot(&store, root_id), held);
    assert_eq!(snapshot(&store, root_id).title, "Unsaved");
    writer.shutdown().await.unwrap();
}

/// However the test is scheduled, a tree evicted had gone unused for the
/// whole idle period since whatever last used it.
#[tokio::test]
async fn a_tree_is_evicted_only_once_idle_for_the_whole_period() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let idle = Duration::from_millis(50);

    let before = Instant::now();
    let (root_id, _) = settled_tree(&store, workspace.path());
    let evicted = store.evict_idle_trees(idle, &NoActors).await;
    assert!(evicted.is_empty() || before.elapsed() >= idle);
    if !evicted.is_empty() {
        drop(store.hydrate(root_id).await.unwrap());
    }

    // An access entering the hydration boundary uses it again.
    tokio::time::sleep(idle).await;
    let before = Instant::now();
    drop(store.hydrate(root_id).await.unwrap());
    let evicted = store.evict_idle_trees(idle, &NoActors).await;
    assert!(evicted.is_empty() || before.elapsed() >= idle);
    if !evicted.is_empty() {
        drop(store.hydrate(root_id).await.unwrap());
    }

    tokio::time::sleep(idle).await;
    assert_eq!(store.evict_idle_trees(idle, &NoActors).await, vec![root_id]);
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_store_sweeps_idle_trees_at_the_cadence_it_is_given() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (root_id, _) = settled_tree(&store, workspace.path());
    let (stop, shutdown) = tokio::sync::watch::channel(false);

    store.evict_idle_sessions(
        Duration::from_millis(1),
        Duration::from_millis(5),
        std::sync::Arc::new(NoActors),
        shutdown,
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while store.snapshot(root_id).is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the sweep evicts the idle tree");
    stop.send_replace(true);
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_session_owing_a_save_is_deleted_with_nothing_of_it_left_stored() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store(data_dir.path()).await;
    let (root_id, child_id) = settled_tree(&store, workspace.path());
    store
        .publish(
            root_id,
            vec![SessionChange::TitleChanged {
                title: "Doomed".to_owned(),
                title_pending: false,
                icon: None,
            }],
        )
        .unwrap();

    store.delete(root_id).unwrap();
    writer.shutdown().await.unwrap();

    assert!(repository.session(root_id).await.unwrap().is_none());
    assert!(repository.session(child_id).await.unwrap().is_none());
    assert!(
        repository
            .load_sessions()
            .await
            .unwrap()
            .readable
            .is_empty(),
        "no save of it lands after its deletion"
    );
}

/// The Provider actors a release was asked to stop, and what each release
/// does before it finishes.
struct RecordingActors {
    released: std::sync::Mutex<Vec<SessionId>>,
    /// A commit the stopping actor still lands before it has stopped.
    last_word: Option<(SessionStore, SessionId)>,
}

impl ProviderActors for RecordingActors {
    fn release(&self, owners: &[SessionId]) -> Released {
        self.released.lock().unwrap().extend_from_slice(owners);
        let last_word = self.last_word.clone();
        Box::pin(async move {
            if let Some((store, session_id)) = last_word {
                store
                    .publish(
                        session_id,
                        vec![SessionChange::TitleChanged {
                            title: "A last word".to_owned(),
                            title_pending: false,
                            icon: None,
                        }],
                    )
                    .unwrap();
            }
        })
    }
}

#[tokio::test]
async fn a_tree_is_evicted_only_once_its_provider_actors_have_stopped_saying_anything() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (root_id, child_id) = settled_tree(&store, workspace.path());

    // What a stopping actor says lands on the history it holds, and the tree
    // it used stays held: nothing it says is dropped on a deferred record.
    let speaking = RecordingActors {
        released: Default::default(),
        last_word: Some((store.clone(), root_id)),
    };
    assert!(
        store
            .evict_idle_trees(Duration::ZERO, &speaking)
            .await
            .is_empty()
    );
    assert_eq!(snapshot(&store, root_id).title, "A last word");
    assert_eq!(
        *speaking.released.lock().unwrap(),
        vec![root_id],
        "only a Session owning its actor has one to stop; a native Subagent rides its root's"
    );

    // Once its actors stop without a word, it goes.
    let quiet = RecordingActors {
        released: Default::default(),
        last_word: None,
    };
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &quiet).await,
        vec![root_id]
    );
    assert_eq!(*quiet.released.lock().unwrap(), vec![root_id]);
    assert!(store.snapshot(child_id).is_none());
    writer.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_tree_that_cannot_be_encoded_is_kept_and_stopping_says_so() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (root_id, _) = settled_tree(&store, workspace.path());
    // A moment no stored column can hold, which the Session now owes
    // storage.
    {
        let mut state = store.state.lock().unwrap();
        let record = state.sessions.get_mut(&root_id).unwrap();
        record.summary.created_at = crate::protocol::SessionTimestamp(u64::MAX);
        record.unsaved.note_summary();
    }

    assert!(
        store
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await
            .is_empty(),
        "its history is the only copy of what storage lacks"
    );
    assert!(store.snapshot(root_id).is_some());
    assert!(
        writer.shutdown().await.is_err(),
        "stopping with a Session never saved fails"
    );
}

#[tokio::test]
async fn retrying_a_creation_after_its_tree_was_evicted_finds_the_session_it_made() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let request = CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session_id: None,
        preparation_id: None,
        agent_selection: Some(crate::protocol::AgentSelection {
            provider: crate::protocol::ProviderId::new("codex"),
            model: crate::protocol::ModelId::new("gpt-5.5"),
            options: Vec::new(),
        }),
        execution_directory: crate::protocol::ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
        prompt: InitialPrompt {
            id: PromptId::new(),
            text: "Map the storage writer".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        approval_posture: None,
    };
    let StoreOutcome::Created(created) = store.create(request.clone()).unwrap() else {
        panic!("a fresh Prompt creates a Session");
    };
    let session_id = created.session.id;
    let turn_id = store
        .deliver_prompt(
            session_id,
            request.prompt.id,
            None,
            DeliveredTurnStatus::Active,
        )
        .unwrap()
        .expect("the Prompt was still owed a Turn")
        .turn_id;
    settle(&store, session_id, turn_id);
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![session_id]
    );

    // The response was lost, and the client asks again, as admission does.
    drop(store.hydrate_prompt_owner(request.prompt.id).await.unwrap());
    assert!(
        matches!(
            store.existing_creation(&request),
            Ok(Some(existing)) if existing.session.id == session_id
        ),
        "the retry is answered with the Session it made"
    );
    assert!(
        matches!(
            store.create(request),
            Ok(StoreOutcome::Existing(existing)) if existing.session.id == session_id
        ),
        "and creating again finds it"
    );
    writer.shutdown().await.unwrap();
}

/// An Attachment `bytes`, bound in a Prompt of its own added to the settled
/// Session `session_id` with its description.
fn bind(store: &SessionStore, session_id: SessionId, attachment: &AttachmentDescriptor) {
    let snapshot = snapshot(store, session_id);
    let label = "[Image 1]";
    store
        .publish(
            session_id,
            vec![
                SessionChange::AttachmentsDescribed {
                    attachments: vec![attachment.clone()],
                },
                SessionChange::PromptAdded {
                    prompt: crate::protocol::Prompt {
                        id: PromptId::new(),
                        text: label.to_owned(),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: vec![crate::protocol::AttachmentBinding {
                            attachment_id: attachment.id.clone(),
                            label: label.to_owned(),
                            span: crate::protocol::TextSpan {
                                start: 0,
                                end: label.len() as u32,
                            },
                        }],
                        delivery: PromptDelivery::Queue,
                        admission_order: crate::protocol::PromptOrder(
                            snapshot.prompts.len() as u64 + 1,
                        ),
                        status: crate::protocol::PromptStatus::Cancelled,
                        withdrawal: None,
                        author: None,
                        taken: None,
                        refused_in: None,
                    },
                },
            ],
        )
        .unwrap();
}

/// Lands what `session_id` owes storage now, as saving its Resume State does.
fn save_now(store: &SessionStore, session_id: SessionId) {
    store
        .save_resume_state(
            session_id,
            crate::protocol::ProviderId::new("codex"),
            crate::provider::ProviderResumeState::new(serde_json::json!({ "thread": "t" })),
        )
        .unwrap();
}

/// Session B binds an Attachment only Session A's stored rows join, and B's
/// save finds storage out of step with B, so the save that would have joined
/// B is let go until B is written whole. Deleting A must not reclaim the
/// Attachment before then.
#[tokio::test]
async fn a_deletion_waits_for_a_session_storage_is_out_of_step_with_to_be_written_whole() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    // The Attachment's grace runs on a clock only the test moves, so no
    // idle sweep reclaims it before the bindings that matter are made.
    let grace = Duration::from_secs(60 * 60);
    let (clock, hand) = crate::clock::ServerClock::manual();
    let repository = StorageRepository::open(data_dir.path())
        .await
        .unwrap()
        .with_attachment_grace(grace)
        .with_clock(clock);
    let attachments = crate::attachments::AttachmentStore::new(repository.clone());
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::new(4, 4))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let Ok(uploaded) = attachments.upload(png.into_inner()).await else {
        panic!("the fixture uploads");
    };
    let attachment = uploaded.descriptor;
    let restored = repository.load_sessions().await.unwrap();
    let (writer, sink) = StorageWriter::spawn(repository.clone());
    let store = SessionStore::new(restored, sink, Vec::new(), Default::default());

    let (a_id, a_turn) = working(&store, workspace.path());
    settle(&store, a_id, a_turn);
    bind(&store, a_id, &attachment);
    save_now(&store, a_id);

    let (b_id, b_turn) = working(&store, workspace.path());
    settle(&store, b_id, b_turn);
    database(data_dir.path())
        .batch_execute(&format!("DELETE FROM turns WHERE id = '{b_turn}';"))
        .unwrap();
    bind(&store, b_id, &attachment);
    store
        .publish(
            b_id,
            vec![SessionChange::TurnOutputObserved {
                turn_id: b_turn,
                observed_at: crate::protocol::SessionTimestamp(1),
            }],
        )
        .unwrap();
    save_now(&store, b_id);

    // Past the grace period the Attachment was uploaded at, with A's binding
    // stored and B's yet to be.
    hand.advance(grace + Duration::from_secs(1));
    store.delete(a_id).unwrap();

    assert!(
        attachments
            .fetch(attachment.id.clone())
            .await
            .unwrap()
            .is_some(),
        "the Attachment B binds outlives A's deletion"
    );
    writer.shutdown().await.unwrap();
    let stored = repository.session(b_id).await.unwrap().unwrap();
    assert_eq!(stored.snapshot.prompts.len(), 2, "B is stored whole");
    assert!(attachments.fetch(attachment.id).await.unwrap().is_some());
}

/// A Session storage is out of step with whose deletion fails stays held,
/// still owed whole: it is kept from eviction, and written whole once storage
/// takes it, rather than its dropped save being forgotten.
#[tokio::test]
async fn a_session_out_of_step_whose_deletion_fails_is_still_written_whole() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    // The writer takes no idle tick before the assertions below are made, so
    // none finds the store quiet enough to take the whole rewrite first: only
    // the deletion's failure is left to account for it.
    let (repository, writer, store) = store_over(
        StorageRepository::open(data_dir.path())
            .await
            .unwrap()
            .with_idle_flush_delay(Duration::from_secs(60 * 60)),
    )
    .await;
    let (session_id, turn_id) = working(&store, workspace.path());
    settle(&store, session_id, turn_id);
    database(data_dir.path())
        .batch_execute(&format!("DELETE FROM turns WHERE id = '{turn_id}';"))
        .unwrap();
    store
        .publish(
            session_id,
            vec![SessionChange::TurnOutputObserved {
                turn_id,
                observed_at: crate::protocol::SessionTimestamp(1),
            }],
        )
        .unwrap();
    // The save building on the lost row is let go, the Session owed whole.
    save_now(&store, session_id);

    database(data_dir.path())
        .batch_execute(
            "CREATE TRIGGER refuse_deletions BEFORE DELETE ON sessions \
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
    assert!(
        store.delete(session_id).is_err(),
        "storage refuses the deletion"
    );
    assert!(
        store
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await
            .is_empty(),
        "its history is the only complete copy, so it is not evicted"
    );
    database(data_dir.path())
        .batch_execute("DROP TRIGGER refuse_deletions;")
        .unwrap();

    let held = snapshot(&store, session_id);
    writer.shutdown().await.unwrap();
    let stored = repository.session(session_id).await.unwrap().unwrap();
    assert_eq!(stored.snapshot.turns, held.turns, "it is written whole");
    assert_eq!(stored.snapshot.messages, held.messages);
}

/// The prices a Lapse Penalty is forecast at, answered while the Session's
/// tree stood evicted — read in ahead of a scheduled Compaction, asked for,
/// and let go before the answer came — are taken all the same, so the
/// Session read in again forecasts its penalty from them rather than asking
/// for nothing more until its next Turn.
#[tokio::test]
async fn prices_answered_while_a_tree_stood_evicted_are_taken_for_its_next_read_in() {
    use crate::protocol::{AgentSelection, ContextFill, ModelId, ProviderId};
    use crate::sessions::{CacheOutput, RatesAnswer, RatesFor};

    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let selection = AgentSelection {
        provider: ProviderId::new("controlled"),
        model: ModelId::new("gpt-fixture"),
        options: Vec::new(),
    };
    let StoreOutcome::Created(created) = store
        .create(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(selection.clone()),
            execution_directory: crate::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Read the parser".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .unwrap()
    else {
        panic!("a fresh Prompt creates a Session");
    };
    let session_id = created.session.id;
    let turn_id = store
        .deliver_prompt(
            session_id,
            created.prompts[0].id,
            None,
            DeliveredTurnStatus::Active,
        )
        .unwrap()
        .expect("the Prompt was still owed a Turn")
        .turn_id;
    let lifetime = crate::provider::CacheLifetime::Assumed(Duration::from_secs(600));
    store.note_prompt_cache_turn(session_id, turn_id, lifetime, false);
    store.note_prompt_cache_output(
        session_id,
        turn_id,
        lifetime,
        crate::protocol::SessionTimestamp(1_800_000_000_000),
        CacheOutput::Written,
    );
    store
        .publish(
            session_id,
            vec![
                reply(turn_id, "Read."),
                SessionChange::ContextFillChanged {
                    context_fill: Some(ContextFill {
                        occupied_tokens: 400_000,
                        capacity_tokens: Some(2_000_000),
                    }),
                },
            ],
        )
        .unwrap();
    settle(&store, session_id, turn_id);
    let cache = snapshot(&store, session_id)
        .session
        .prompt_cache
        .expect("the Turn wrote the cache");
    assert_eq!(cache.lapse_penalty, None, "no prices are known yet");

    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![session_id]
    );
    store
        .price_prompt_cache(
            session_id,
            &RatesFor {
                selection,
                written_by: cache.written_by.clone(),
            },
            RatesAnswer::Priced(crate::pricing::PromptRates::flat(
                crate::pricing::CacheRates {
                    input: 3.0,
                    cache_read: Some(0.3),
                    cache_write: Some(3.75),
                },
            )),
        )
        .unwrap();
    drop(store.hydrate(session_id).await.unwrap());
    assert_eq!(
        snapshot(&store, session_id)
            .session
            .prompt_cache
            .and_then(|cache| cache.lapse_penalty),
        crate::protocol::LapsePenalty::from_usd(1.38),
        "read in again, it is forecast at the prices that came meanwhile"
    );
    writer.shutdown().await.unwrap();
}

/// A Subagent that once had an Intervention keeps an entry in its parent's
/// roll-up, its lists empty, once the Intervention closes; a tree holding
/// nothing else is evicted for idleness all the same.
#[tokio::test]
async fn a_tree_whose_subagents_intervention_has_closed_is_evicted_once_idle() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (root_id, root_turn) = working(&store, workspace.path());
    let child = store
        .create_subagent(
            root_id,
            StoredSubagentIdentity {
                provider: crate::protocol::ProviderId::new("codex"),
                subagent_id: ProviderSubagentId::new("explorer"),
            },
            "explorer",
            "run the tests",
            None,
        )
        .unwrap();
    store
        .publish(
            child.session_id,
            vec![SessionChange::ActivityAdded {
                activity: crate::protocol::Activity::Approval {
                    id: crate::protocol::ActivityId::new(),
                    turn_id: child.turn_id,
                    approval: crate::protocol::Approval {
                        id: crate::protocol::ApprovalId::new(),
                        subject: crate::protocol::ApprovalSubject::Command {
                            command: "cargo test".to_owned(),
                            cwd: None,
                            actions: Vec::new(),
                        },
                        reason: None,
                    },
                    tool_activity_id: None,
                    detail_truncated: false,
                    outcome: crate::protocol::ApprovalOutcome::Pending,
                    decision: None,
                    follow_up_error: None,
                    asked_at: None,
                },
            }],
        )
        .unwrap();
    settle(&store, child.session_id, child.turn_id);
    settle(&store, root_id, root_turn);
    let parent = snapshot(&store, root_id);
    assert!(
        !parent.subagent_interventions.is_empty()
            && parent
                .subagent_interventions
                .iter()
                .all(|below| !below.is_open()),
        "the entry stays, with nothing open in it: {:?}",
        parent.subagent_interventions
    );

    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![root_id]
    );
    writer.shutdown().await.unwrap();
}

/// A store whose writer takes no idle tick of its own, so a test says when
/// each save is taken and landed.
async fn store_ticking_never(data_dir: &Path) -> (StorageRepository, StorageWriter, SessionStore) {
    store_over(
        StorageRepository::open(data_dir)
            .await
            .unwrap()
            .with_idle_flush_delay(Duration::from_secs(60 * 60)),
    )
    .await
}

/// A File Change of `turn_id` added to `session_id`, at work.
fn file_change(store: &SessionStore, session_id: SessionId, turn_id: TurnId) -> ActivityId {
    let activity_id = ActivityId::new();
    store
        .publish(
            session_id,
            vec![SessionChange::ActivityAdded {
                activity: Activity::FileChange {
                    id: activity_id,
                    turn_id,
                    status: ActivityStatus::Active,
                    changes: vec![lib_rs()],
                    diff_summary: None,
                },
            }],
        )
        .unwrap();
    activity_id
}

fn lib_rs() -> FileChange {
    FileChange::Update {
        path: "src/lib.rs".into(),
        moved_to: None,
    }
}

/// Records the diffs of the File Change `activity_id`, settling it made.
fn made(store: &SessionStore, session_id: SessionId, activity_id: ActivityId) -> FileChangeDiffs {
    store
        .publish_file_change_diffs(
            session_id,
            activity_id,
            &[ReportedFileDiff {
                change: lib_rs(),
                body: ReportedDiffBody::Hunks("@@ -1 +1 @@\n-a\n+b\n".to_owned()),
            }],
            vec![SessionChange::FileChangeStatusChanged {
                activity_id,
                status: ActivityStatus::Completed,
            }],
        )
        .unwrap();
    store.state.lock().unwrap().sessions[&session_id]
        .live()
        .expect("file diffs held")
        .file_diffs[&activity_id]
        .diffs()
        .clone()
}

/// How many File Changes' diffs `session_id` holds in memory.
fn held(store: &SessionStore, session_id: SessionId) -> usize {
    store.state.lock().unwrap().sessions[&session_id]
        .live()
        .map_or(0, |live| live.file_diffs.len())
}

/// Takes what every Session owes storage, as the writer's idle tick does,
/// without landing it; letting go first of what landed saves wrote.
fn take(store: &SessionStore) -> Vec<crate::storage::SessionSave> {
    store.state.lock().unwrap().take_saves(None).saves
}

async fn answered(
    store: &SessionStore,
    session_id: SessionId,
    activity_id: ActivityId,
) -> FileChangeDiffs {
    store
        .file_change_diffs(session_id, activity_id)
        .await
        .unwrap()
        .expect("the Session is held")
}

/// A settled File Change's diffs are held until the save writing them has
/// landed, answered from memory until then and from storage after; an open
/// one's stay held.
#[tokio::test]
async fn a_file_changes_diffs_are_held_until_it_settles_and_their_save_lands() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store_ticking_never(data_dir.path()).await;
    let (session_id, turn_id) = working(&store, workspace.path());
    let settled = file_change(&store, session_id, turn_id);
    let recorded = made(&store, session_id, settled);
    let open = file_change(&store, session_id, turn_id);
    store
        .publish_file_change_diffs(
            session_id,
            open,
            &[ReportedFileDiff {
                change: lib_rs(),
                body: ReportedDiffBody::Hunks("@@ -1 +1 @@\n-b\n+c\n".to_owned()),
            }],
            Vec::new(),
        )
        .unwrap();
    assert_eq!(held(&store, session_id), 2);

    // Taken and queued, not yet landed: still answered from memory.
    let saves = take(&store);
    assert!(!saves.is_empty());
    assert!(take(&store).is_empty(), "nothing more is owed");
    assert_eq!(held(&store, session_id), 2, "no save has landed");
    assert_eq!(answered(&store, session_id, settled).await, recorded);
    assert_eq!(
        repository
            .file_change_diffs(session_id, settled)
            .await
            .unwrap(),
        None,
        "storage has yet to take them"
    );

    assert!(store.storage.save(saves).unwrap(), "the save lands");
    take(&store);
    assert_eq!(
        held(&store, session_id),
        1,
        "the settled File Change's are let go, the open one's kept"
    );
    assert!(
        store.state.lock().unwrap().sessions[&session_id]
            .live()
            .is_some_and(|live| live.file_diffs.contains_key(&open))
    );
    assert_eq!(
        answered(&store, session_id, settled).await,
        recorded,
        "answered from storage now"
    );

    // An evicted Session holds none, and reading it in reads none back.
    settle(&store, session_id, turn_id);
    save_now(&store, session_id);
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![session_id]
    );
    assert_eq!(held(&store, session_id), 0);
    drop(store.hydrate(session_id).await.unwrap());
    assert_eq!(
        held(&store, session_id),
        0,
        "reading the history in reads none"
    );
    assert_eq!(answered(&store, session_id, settled).await, recorded);
    assert_eq!(
        answered(&store, session_id, ActivityId::new()).await,
        FileChangeDiffs::default(),
        "what keeps none is answered with none"
    );
    writer.shutdown().await.unwrap();
}

/// A save storage refuses is tried again, and the diffs it carries stay
/// held, and answered, until it lands.
#[tokio::test]
async fn a_refused_save_lets_go_of_no_diff_until_it_lands() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store_ticking_never(data_dir.path()).await;
    let (session_id, turn_id) = working(&store, workspace.path());
    save_now(&store, session_id);
    let activity_id = file_change(&store, session_id, turn_id);
    let recorded = made(&store, session_id, activity_id);
    database(data_dir.path())
        .batch_execute(
            "CREATE TRIGGER refuse_diffs BEFORE INSERT ON file_change_diffs \
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();

    assert!(
        !store.storage.save(take(&store)).unwrap(),
        "storage refuses it"
    );
    take(&store);
    assert_eq!(
        held(&store, session_id),
        1,
        "the refused save has not landed"
    );
    assert_eq!(answered(&store, session_id, activity_id).await, recorded);

    database(data_dir.path())
        .batch_execute("DROP TRIGGER refuse_diffs;")
        .unwrap();
    assert!(
        store.storage.save(Vec::new()).unwrap(),
        "it lands when tried again"
    );
    take(&store);
    assert_eq!(held(&store, session_id), 0);
    assert_eq!(
        repository
            .file_change_diffs(session_id, activity_id)
            .await
            .unwrap(),
        Some(recorded)
    );
    writer.shutdown().await.unwrap();
}

/// A save storage is found out of step with is let go, and the diffs it
/// carried stay held for the Session's save written whole.
#[tokio::test]
async fn a_save_out_of_step_lets_go_of_no_diff_and_the_whole_save_writes_it() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store_ticking_never(data_dir.path()).await;
    let (session_id, turn_id) = working(&store, workspace.path());
    let activity_id = file_change(&store, session_id, turn_id);
    save_now(&store, session_id);
    // Storage loses the File Change's row, so the save settling it finds
    // nothing to build on.
    database(data_dir.path())
        .batch_execute(&format!(
            "DELETE FROM activities WHERE id = '{activity_id}';"
        ))
        .unwrap();
    let recorded = made(&store, session_id, activity_id);

    store.storage.save(take(&store)).unwrap();
    take(&store);
    assert_eq!(held(&store, session_id), 1, "the save let go never landed");
    assert_eq!(answered(&store, session_id, activity_id).await, recorded);
    assert_eq!(
        repository
            .file_change_diffs(session_id, activity_id)
            .await
            .unwrap(),
        None
    );

    // Stopping, the writer takes the Session's save written whole.
    writer.shutdown().await.unwrap();
    assert_eq!(
        repository
            .file_change_diffs(session_id, activity_id)
            .await
            .unwrap(),
        Some(recorded)
    );
}

/// An act upon a Session reads it in and then waits on one thing and another
/// before it changes it, for longer than a tree may go unused: the tree stays
/// until the act is done, whichever Session of it the act is upon, and is
/// evicted once it has gone unused since.
#[tokio::test]
async fn a_tree_an_act_is_under_way_upon_stays_until_it_is_done() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (root_id, child_id) = settled_tree(&store, workspace.path());
    let evict = async || store.evict_idle_trees(Duration::ZERO, &NoActors).await;

    for upon in [root_id, child_id] {
        let acting = store.hydrate(upon).await.unwrap();
        let also = store.hydrate(upon).await.unwrap();
        assert_eq!(evict().await, []);
        drop(acting);
        assert_eq!(evict().await, [], "another act upon it goes on");
        drop(also);
        assert_eq!(evict().await, [root_id]);
        // Read in again by an act that began while it waited in storage.
        drop(store.hydrate(upon).await.unwrap());
        assert_eq!(evict().await, [root_id]);
    }
    writer.shutdown().await.unwrap();
}

/// An act asked again under a Prompt already admitted reads in the Session
/// that Prompt is of, and waits on Git and a Provider before it compares the
/// two: that tree stays until the act is done too, whether its owner was still
/// known here or was found in storage, and one of no Prompt holds nothing.
#[tokio::test]
async fn the_tree_a_prompt_is_of_stays_until_the_act_asked_under_it_is_done() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, first) = store(data_dir.path()).await;
    let (root_id, _) = settled_tree(&first, workspace.path());
    let prompt_id = snapshot(&first, root_id).prompts[0].id;
    let evict =
        async |store: &SessionStore| store.evict_idle_trees(Duration::ZERO, &NoActors).await;

    let held_for_the_act = async |store: &SessionStore| {
        let acting = store.hydrate_prompt_owner(prompt_id).await.unwrap();
        assert_eq!(evict(store).await, []);
        assert!(store.knows_prompt(prompt_id) && store.snapshot(root_id).is_some());
        drop(acting);
        assert_eq!(evict(store).await, [root_id]);
    };
    held_for_the_act(&first).await;
    // Once more, its history waiting in storage and its owner known here.
    held_for_the_act(&first).await;
    let unknown = first.hydrate_prompt_owner(PromptId::new()).await.unwrap();
    assert_eq!(evict(&first).await, []);
    drop(unknown);
    writer.shutdown().await.unwrap();

    // A Server begun since knows it by what is stored alone.
    let (_repository, writer, restarted) = store_over(repository).await;
    assert!(!restarted.knows_prompt(prompt_id));
    held_for_the_act(&restarted).await;
    writer.shutdown().await.unwrap();
}

/// Update broadcast channels are allocated on first subscription and released
/// at the next send or eviction sweep after the last subscriber leaves, so
/// deferred and unwatched sessions do not keep a ring buffer pinned.
#[tokio::test]
async fn session_update_channel_is_allocated_lazily_and_released_when_unsubscribed() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store(data_dir.path()).await;
    let (root_id, child_id) = settled_tree(&store, workspace.path());

    assert!(
        !store.has_allocated_update_channel(root_id),
        "a freshly created session allocates no update channel without subscribers"
    );
    assert!(
        !store.has_allocated_update_channel(child_id),
        "a freshly created child session allocates no update channel without subscribers"
    );

    // Subscribing allocates the channel and delivers subsequent updates.
    let mut feed = store
        .subscribe(root_id)
        .expect("hydrated session subscribes");
    assert!(store.has_allocated_update_channel(root_id));
    store
        .set_title(root_id, "First title")
        .expect("rename succeeds");
    let update = feed.updates.try_recv().expect("subscriber receives update");
    assert!(matches!(
        update.changes.as_slice(),
        [SessionChange::TitleChanged { title, .. }] if title == "First title"
    ));

    // Once the subscriber drops, a later commit releases the channel immediately.
    drop(feed);
    store
        .set_title(root_id, "Second title")
        .expect("rename without subscriber succeeds");
    assert!(
        !store.has_allocated_update_channel(root_id),
        "a commit with no subscribers drops the idle channel"
    );

    // Even when a session stays held and is not evicted, an eviction sweep
    // still releases its unsubscribed update channel.
    let held = store.hydrate(root_id).await.unwrap();
    let second_feed = store.subscribe(root_id).expect("re-subscribe works");
    assert!(store.has_allocated_update_channel(root_id));
    drop(second_feed);
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        [],
        "in-use guard keeps the tree from being evicted"
    );
    assert!(
        !store.has_allocated_update_channel(root_id),
        "the eviction sweep releases unsubscribed channels even on held sessions"
    );
    drop(held);

    // Evicting and re-hydrating leaves no channel allocated until re-subscribed,
    // and re-subscribing delivers subsequent updates as before.
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        [root_id]
    );
    let rehydrated = store.hydrate(root_id).await.unwrap();
    assert!(!store.has_allocated_update_channel(root_id));
    let mut third_feed = store
        .subscribe(root_id)
        .expect("re-subscribe after rehydration works");
    assert!(store.has_allocated_update_channel(root_id));
    store
        .set_title(root_id, "Third title")
        .expect("rename reaches re-subscribed reader");
    let update = third_feed
        .updates
        .try_recv()
        .expect("re-subscribed reader receives update");
    assert!(matches!(
        update.changes.as_slice(),
        [SessionChange::TitleChanged { title, .. }] if title == "Third title"
    ));
    drop(third_feed);
    drop(rehydrated);
    writer.shutdown().await.unwrap();

    // Restored deferred sessions allocate no update channels at startup either.
    let (_repository, writer, restarted) = store_over(repository).await;
    assert!(restarted.has_session(root_id));
    assert!(restarted.has_session(child_id));
    assert!(!restarted.has_allocated_update_channel(root_id));
    assert!(!restarted.has_allocated_update_channel(child_id));
    writer.shutdown().await.unwrap();
}

/// Deferred session records stay compact (no duplicate `SessionSummary` and no
/// eagerly allocated live-only runtime maps) while preserving exact summary
/// projections and unreadable-session fallback metadata across restart.
#[tokio::test]
async fn deferred_session_records_stay_compact_and_preserve_summary_metadata() {
    let record_size = std::mem::size_of::<super::SessionRecord>();
    assert!(
        record_size <= 2048,
        "SessionRecord should stay compact (<= 2048 bytes), got {record_size} bytes"
    );

    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store(data_dir.path()).await;
    let (root_id, child_id) = settled_tree(&store, workspace.path());
    store
        .publish(
            root_id,
            vec![SessionChange::TitleChanged {
                title: "Compact summary check".to_owned(),
                title_pending: false,
                icon: Some("flame".to_owned()),
            }],
        )
        .expect("title and icon update succeeds");
    let listed_summary = |store: &SessionStore, id: SessionId| {
        store
            .list(None)
            .into_iter()
            .find_map(|item| match item {
                SessionListItem::Readable(summary) if summary.session.id == id => Some(*summary),
                _ => None,
            })
            .expect("summary listed")
    };
    let before = listed_summary(&store, root_id);
    assert_eq!(before.title, "Compact summary check");
    assert_eq!(before.icon.as_deref(), Some("flame"));
    writer.shutdown().await.unwrap();

    // Restart into deferred mode: summary metadata must match before restart
    // without hydrating the history or allocating live-only runtime state.
    let (_repository, writer, restarted) = store_over(repository).await;
    assert!(restarted.snapshot(root_id).is_none());
    assert!(!restarted.has_allocated_live_state(root_id));
    assert!(!restarted.has_allocated_live_state(child_id));
    let after = listed_summary(&restarted, root_id);
    assert_eq!(after.session.id, before.session.id);
    assert_eq!(after.title, before.title);
    assert_eq!(after.icon, before.icon);
    assert_eq!(after.session.workspace, before.session.workspace);
    assert_eq!(after.standing_inputs, before.standing_inputs);
    assert_eq!(after.linked_issues, before.linked_issues);
    assert_eq!(after.linked_pull_requests, before.linked_pull_requests);
    assert_eq!(after.checkout_state, before.checkout_state);
    assert_eq!(after.created_at, before.created_at);
    assert_eq!(after.updated_at, before.updated_at);
    assert_eq!(after.total_usage, before.total_usage);
    assert_eq!(after.own_cost, before.own_cost);
    assert_eq!(after.settled_at, before.settled_at);

    // Hydrate, allocate clearable live state (file diffs) and mark title
    // derivation pending, then evict: eviction clears the file diffs, compacts
    // `live` back to None, and preserves `title_pending` across rehydration.
    drop(restarted.hydrate(root_id).await.unwrap());
    assert!(restarted.snapshot(root_id).is_some());
    let prompt_id = PromptId::new();
    restarted
        .admit(
            root_id,
            AdmitPromptRequest {
                delivery: PromptDelivery::Queue,
                prompt: InitialPrompt {
                    id: prompt_id,
                    text: "Record a file diff".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
            },
            Vec::new(),
            None,
        )
        .unwrap();
    let turn_id = restarted
        .deliver_prompt(root_id, prompt_id, None, DeliveredTurnStatus::Active)
        .unwrap()
        .unwrap()
        .turn_id;
    let change_id = file_change(&restarted, root_id, turn_id);
    let _ = made(&restarted, root_id, change_id);
    settle(&restarted, root_id, turn_id);
    restarted
        .publish(
            root_id,
            vec![SessionChange::TitlePendingChanged {
                title_pending: true,
            }],
        )
        .unwrap();
    assert!(
        restarted.has_allocated_live_state(root_id),
        "live state is allocated while file diffs are held"
    );
    assert_eq!(
        restarted.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![root_id]
    );
    assert!(restarted.snapshot(root_id).is_none());
    assert!(
        !restarted.has_allocated_live_state(root_id),
        "evicting drops cleared live state back to None"
    );

    // Rehydrating preserves in-flight `title_pending` so finishing derivation
    // still publishes `TitlePendingChanged`.
    drop(restarted.hydrate(root_id).await.unwrap());
    assert!(
        restarted
            .snapshot(root_id)
            .expect("rehydrated")
            .title_pending
    );
    assert_eq!(
        restarted.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![root_id]
    );

    // If a deferred session disappears or becomes unreadable in storage before
    // hydration, invalidation still builds its UnreadableSessionSummary from
    // the deferred record without a separate deferred summary copy.
    database(data_dir.path())
        .batch_execute(&format!("DELETE FROM sessions WHERE id = '{root_id}';"))
        .unwrap();
    drop(restarted.hydrate(root_id).await.unwrap());
    let unreadable = restarted
        .list(None)
        .into_iter()
        .find_map(|item| match item {
            SessionListItem::Unreadable(summary) if summary.id == root_id => Some(summary),
            _ => None,
        })
        .expect("invalidated deferred session is listed as unreadable");
    assert_eq!(unreadable.title, before.title);
    assert_eq!(unreadable.created_at, before.created_at);
    assert!(unreadable.updated_at >= before.updated_at);
    assert_eq!(unreadable.workspace, Some(before.session.workspace));
    writer.shutdown().await.unwrap();
}

/// Eviction sweeps and `announce_tree_change` prune unsubscribed subagent tree
/// channels, even when the session itself stays held or the store has no
/// deferred repository.
#[tokio::test]
async fn eviction_sweep_prunes_unsubscribed_subagent_trees() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store(data_dir.path()).await;
    let (root_id, _child_id) = settled_tree(&store, workspace.path());
    writer.shutdown().await.unwrap();

    let (_repository, writer, restarted) = store_over(repository).await;
    let held = restarted.hydrate(root_id).await.unwrap();
    let feed = restarted
        .subscribe_subagent_tree(root_id)
        .expect("subscribe to subagent tree");
    assert_eq!(restarted.subagent_tree_channel_count(), 1);

    // While subscribed, sweep keeps the channel.
    assert_eq!(
        restarted.evict_idle_trees(Duration::ZERO, &NoActors).await,
        []
    );
    assert_eq!(restarted.subagent_tree_channel_count(), 1);

    // Once the subscriber drops, the eviction sweep prunes the dead tree
    // channel even though `held` prevents evicting the session tree itself.
    drop(feed);
    assert_eq!(
        restarted.evict_idle_trees(Duration::ZERO, &NoActors).await,
        []
    );
    assert_eq!(restarted.subagent_tree_channel_count(), 0);

    // Re-subscribing after pruning works and delivers subsequent updates.
    let mut second_feed = restarted
        .subscribe_subagent_tree(root_id)
        .expect("re-subscribe to subagent tree");
    assert_eq!(restarted.subagent_tree_channel_count(), 1);
    restarted
        .set_title(root_id, "Retitled after tree prune")
        .expect("rename triggers tree update");
    let update = second_feed
        .updates
        .try_recv()
        .expect("re-subscribed tree receives update");
    assert!(matches!(
        update.change,
        crate::protocol::SubagentTreeChange::TopLevelRetitled { ref title, .. }
            if title == "Retitled after tree prune"
    ));

    // `announce_tree_change` also removes a dead channel immediately.
    drop(second_feed);
    assert!(!restarted.announce_tree_change(
        root_id,
        crate::protocol::SubagentTreeChange::TopLevelRetitled {
            title: "Nobody listening".to_owned(),
            title_pending: false,
        },
    ));
    assert_eq!(restarted.subagent_tree_channel_count(), 0);
    drop(held);
    writer.shutdown().await.unwrap();

    // Even a store without a deferred repository still sweeps unsubscribed
    // update and subagent-tree channels.
    let (_discard_writer, discard_sink) = StorageWriter::discard();
    let memory_store = SessionStore::new(
        Default::default(),
        discard_sink,
        Vec::new(),
        Default::default(),
    );
    let (mem_id, mem_turn) = working(&memory_store, workspace.path());
    settle(&memory_store, mem_id, mem_turn);
    let session_feed = memory_store.subscribe(mem_id).unwrap();
    let tree_feed = memory_store.subscribe_subagent_tree(mem_id).unwrap();
    assert!(memory_store.has_allocated_update_channel(mem_id));
    assert_eq!(memory_store.subagent_tree_channel_count(), 1);
    drop(session_feed);
    drop(tree_feed);
    assert_eq!(
        memory_store
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await,
        []
    );
    assert!(!memory_store.has_allocated_update_channel(mem_id));
    assert_eq!(memory_store.subagent_tree_channel_count(), 0);
}

/// Evicting an idle tree releases reloadable per-session live state
/// (`resume_states`, `subagent_identity`, `context_breakdown`) so both roots
/// and native subagents compact `live` back to `None`, and drops restored
/// historical `PromptOwner` entries while keeping prompts admitted by this
/// process (ADR-0022).
#[tokio::test]
async fn evicting_idle_tree_releases_reloadable_live_state_and_restored_prompt_owners() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store(data_dir.path()).await;
    let (root_id, child_id) = settled_tree(&store, workspace.path());
    let historical_prompt_id = PromptId::new();
    let historical_request = AdmitPromptRequest {
        delivery: PromptDelivery::Queue,
        prompt: InitialPrompt {
            id: historical_prompt_id,
            text: "Admitted before restart".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
    };
    store
        .admit(root_id, historical_request.clone(), Vec::new(), None)
        .unwrap();
    let historical_turn = store
        .deliver_prompt(
            root_id,
            historical_prompt_id,
            None,
            DeliveredTurnStatus::Active,
        )
        .unwrap()
        .unwrap()
        .turn_id;
    settle(&store, root_id, historical_turn);

    let provider = crate::protocol::ProviderId::new("codex");
    let resume =
        crate::provider::ProviderResumeState::new(serde_json::json!({ "thread": "evict-me" }));
    store
        .save_resume_state(root_id, provider.clone(), resume.clone())
        .unwrap();
    let breakdown = crate::protocol::ContextBreakdown {
        fill: crate::protocol::ContextFill {
            occupied_tokens: 1_000,
            capacity_tokens: Some(100_000),
        },
        reserved_tokens: None,
        parts: vec![crate::protocol::ContextPart {
            source: crate::protocol::ContextSource::Messages,
            tokens: 1_000,
            items: Vec::new(),
        }],
        recorded: false,
    };
    let last_turn_id = snapshot(&store, root_id).turns.last().map(|turn| turn.id);
    store.record_context_breakdown(root_id, last_turn_id, breakdown.clone());
    writer.shutdown().await.unwrap();

    // Restart into deferred mode, hydrate, read breakdown, and admit one new
    // prompt in this process so ADR-0022 retention is tested alongside pruning.
    let (_repository, writer, restarted) = store_over(repository).await;
    let guard = restarted.hydrate(root_id).await.unwrap();
    assert!(restarted.has_allocated_live_state(root_id));
    assert!(restarted.has_allocated_live_state(child_id));
    assert_eq!(
        restarted.recorded_context_breakdown(root_id).await.unwrap(),
        Some(breakdown.clone())
    );
    assert!(restarted.has_indexed_prompt(historical_prompt_id));

    let admitted_prompt_id = PromptId::new();
    let admitted_request = AdmitPromptRequest {
        delivery: PromptDelivery::Queue,
        prompt: InitialPrompt {
            id: admitted_prompt_id,
            text: "Admitted in this process".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
    };
    restarted
        .admit(root_id, admitted_request.clone(), Vec::new(), None)
        .unwrap();
    let turn_id = restarted
        .deliver_prompt(
            root_id,
            admitted_prompt_id,
            None,
            DeliveredTurnStatus::Active,
        )
        .unwrap()
        .unwrap()
        .turn_id;
    settle(&restarted, root_id, turn_id);
    assert!(restarted.has_indexed_prompt(admitted_prompt_id));
    drop(guard);

    // Evict the idle tree: both root and native child compact `live` to None,
    // restored historical prompt owners are pruned, and the in-process
    // admitted prompt owner stays indexed.
    assert_eq!(
        restarted.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![root_id]
    );
    assert!(
        !restarted.has_allocated_live_state(root_id),
        "evicted root frees reloadable live state"
    );
    assert!(
        !restarted.has_allocated_live_state(child_id),
        "evicted native child frees reloadable subagent_identity live state"
    );
    assert!(
        !restarted.has_indexed_prompt(historical_prompt_id),
        "restored historical prompt owner is pruned on eviction"
    );
    assert!(
        restarted.has_indexed_prompt(admitted_prompt_id),
        "in-process admitted prompt owner stays indexed across eviction (ADR-0022)"
    );

    // Rehydrating via the historical prompt owner resolves through SQLite,
    // reloads resume_state, context_breakdown, and native subagent_identity,
    // and retrying either prompt returns `StoreOutcome::Existing`.
    let owner_guard = restarted
        .hydrate_prompt_owner(historical_prompt_id)
        .await
        .unwrap();
    assert_eq!(restarted.resume_state(root_id, &provider), Some(resume));
    assert_eq!(
        restarted.recorded_context_breakdown(root_id).await.unwrap(),
        Some(breakdown)
    );
    assert!(
        restarted.has_indexed_prompt(historical_prompt_id),
        "rehydrating restores the historical prompt index entry"
    );
    assert!(
        matches!(
            restarted
                .admit(root_id, historical_request, Vec::new(), None)
                .unwrap(),
            StoreOutcome::Existing(admission) if admission.prompt.id == historical_prompt_id
        ),
        "retrying the historical prompt after rehydration returns Existing"
    );
    assert!(
        matches!(
            restarted
                .admit(root_id, admitted_request, Vec::new(), None)
                .unwrap(),
            StoreOutcome::Existing(admission) if admission.prompt.id == admitted_prompt_id
        ),
        "retrying the in-process admitted prompt after eviction returns Existing"
    );
    assert!(
        restarted
            .state
            .lock()
            .unwrap()
            .sessions
            .get(&child_id)
            .and_then(|record| record.live())
            .and_then(|live| live.subagent_identity.as_ref())
            .is_some(),
        "rehydrating reloads native subagent_identity from storage"
    );
    drop(owner_guard);
    writer.shutdown().await.unwrap();
}

/// Brokered event logs allocate their broadcast follower channel lazily on
/// subscription and release it on a later event or eviction sweep when
/// unsubscribed, while keeping `last_seq` and buffered events intact for
/// reconnecting peers.
#[tokio::test]
async fn brokered_event_logs_allocate_follower_channels_lazily_and_release_when_unsubscribed() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (session_id, turn_id) = working(&store, workspace.path());
    settle(&store, session_id, turn_id);
    store
        .state
        .lock()
        .unwrap()
        .sessions
        .get_mut(&session_id)
        .unwrap()
        .snapshot
        .session
        .remote_parent = Some(crate::protocol::RemoteParent {
        peer_fingerprint: "peer-fp".to_owned(),
        peer_name: "remote".to_owned(),
        parent_session_id: SessionId::new(),
        root_session_id: SessionId::new(),
        delegator_name: None,
        subagent_name: Some("worker".to_owned()),
        ancestor_depth: 1,
        origin_max_depth: 3,
        origin_max_concurrent: 4,
        forge: Box::default(),
    });

    // Telling an event before any peer follows buffers it without allocating a
    // broadcast follower channel.
    assert!(store.tell_owning_peer(
        session_id,
        crate::protocol::BrokeredSubagentEvent::DelegationStarted {
            act_id: crate::protocol::ActId::new(),
            turn_id,
        },
    ));
    assert!(
        !store.has_allocated_brokered_event_channel(session_id),
        "unfollowed brokered event log allocates no follower channel"
    );

    // Following allocates the channel and delivers buffered + live events.
    let mut feed = store
        .follow_brokered_events(session_id, None)
        .expect("follow peer-owned subagent");
    assert!(store.has_allocated_brokered_event_channel(session_id));
    assert_eq!(feed.snapshot.buffered_events.len(), 1);
    let first_seq = feed.snapshot.seq;

    assert!(store.tell_owning_peer(
        session_id,
        crate::protocol::BrokeredSubagentEvent::DelegationStarted {
            act_id: crate::protocol::ActId::new(),
            turn_id,
        },
    ));
    let live = feed
        .told
        .try_recv()
        .expect("follower receives live brokered event");
    assert!(live.seq > first_seq);

    // Dropping the follower and sending another event releases the channel
    // immediately without waiting for a sweep.
    drop(feed);
    assert!(store.tell_owning_peer(
        session_id,
        crate::protocol::BrokeredSubagentEvent::DelegationStarted {
            act_id: crate::protocol::ActId::new(),
            turn_id,
        },
    ));
    assert!(
        !store.has_allocated_brokered_event_channel(session_id),
        "telling an unfollowed brokered event log releases its follower channel"
    );

    // Reconnecting receives both missed buffered events in sequence order, and
    // an eviction sweep also releases the channel when dropped without further
    // events.
    let reconnected = store
        .follow_brokered_events(session_id, Some(first_seq))
        .expect("reconnect receives missed buffered events");
    assert!(store.has_allocated_brokered_event_channel(session_id));
    assert_eq!(reconnected.snapshot.buffered_events.len(), 2);
    assert_eq!(reconnected.snapshot.buffered_events[0].seq, live.seq);
    assert!(reconnected.snapshot.buffered_events[1].seq > live.seq);
    drop(reconnected);
    let held = store.hydrate(session_id).await.unwrap();
    assert_eq!(store.evict_idle_trees(Duration::ZERO, &NoActors).await, []);
    assert!(
        !store.has_allocated_brokered_event_channel(session_id),
        "eviction sweep releases unsubscribed brokered event follower channel"
    );
    drop(held);
    writer.shutdown().await.unwrap();
}

/// Prompt owners hash prompt payloads instead of cloning prompt text,
/// references, skill invocations, attachments, and authors onto the server-wide
/// prompt index, keeping `PromptOwner` compact while preserving exact retry
/// matching and conflict detection across eviction.
#[tokio::test]
async fn prompt_owners_stay_compact_without_retaining_prompt_payloads_and_preserve_retry_matching()
{
    let owner_size = std::mem::size_of::<super::prompts::PromptOwner>();
    assert!(
        owner_size <= 128,
        "PromptOwner should stay compact (<= 128 bytes), got {owner_size} bytes"
    );

    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store(data_dir.path()).await;

    let large_text = "x".repeat(64 * 1024);
    let create_prompt_id = PromptId::new();
    let mut target =
        crate::protocol::ComposerReference::of_page("https://github.com/acme/repo/issues/1")
            .unwrap();
    target.title = Some("Original title".to_owned());
    target.state = Some("open".to_owned());
    let reference = crate::protocol::ReferenceBinding {
        span: crate::protocol::TextSpan { start: 0, end: 4 },
        target,
    };
    let create_request = CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session_id: None,
        preparation_id: None,
        agent_selection: None,
        execution_directory: crate::protocol::ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
        prompt: InitialPrompt {
            id: create_prompt_id,
            text: large_text.clone(),
            references: vec![reference.clone()],
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        approval_posture: None,
    };
    let StoreOutcome::Created(created) = store.create(create_request.clone()).unwrap() else {
        panic!("fresh creation prompt creates a session");
    };
    let session_id = created.session.id;
    let first_turn = store
        .deliver_prompt(
            session_id,
            create_prompt_id,
            None,
            DeliveredTurnStatus::Active,
        )
        .unwrap()
        .unwrap()
        .turn_id;
    settle(&store, session_id, first_turn);

    // Same creation request matches, even when non-compared reference metadata
    // (title/state) differs per `same_references`.
    let mut equivalent_create = create_request.clone();
    equivalent_create.prompt.references[0].target.title = Some("Different title".to_owned());
    equivalent_create.prompt.references[0].target.state = None;
    assert!(matches!(
        store.create(equivalent_create).unwrap(),
        StoreOutcome::Existing(snapshot) if snapshot.session.id == session_id
    ));

    // Changing text, reference URL, or reference span triggers PromptConflict.
    let mut different_text = create_request.clone();
    different_text.prompt.text.push('!');
    assert!(matches!(
        store.create(different_text),
        Err(super::CreateSessionError::PromptConflict)
    ));
    let mut different_url = create_request.clone();
    different_url.prompt.references[0].target.url =
        "https://github.com/acme/repo/issues/2".to_owned();
    assert!(matches!(
        store.create(different_url),
        Err(super::CreateSessionError::PromptConflict)
    ));
    let mut different_span = create_request.clone();
    different_span.prompt.references[0].span.end = 5;
    assert!(matches!(
        store.create(different_span),
        Err(super::CreateSessionError::PromptConflict)
    ));

    // Admission retry checks author as well as payload and delivery.
    let admit_prompt_id = PromptId::new();
    let author = crate::protocol::Author::Sidekick {
        session_id: SessionId::new(),
        title: "Sidekick A".to_owned(),
    };
    let admit_request = AdmitPromptRequest {
        delivery: PromptDelivery::Queue,
        prompt: InitialPrompt {
            id: admit_prompt_id,
            text: large_text,
            references: vec![reference],
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
    };
    let StoreOutcome::Created(_) = store
        .admit(
            session_id,
            admit_request.clone(),
            Vec::new(),
            Some(author.clone()),
        )
        .unwrap()
    else {
        panic!("fresh admission prompt succeeds");
    };
    let second_turn = store
        .deliver_prompt(
            session_id,
            admit_prompt_id,
            None,
            DeliveredTurnStatus::Active,
        )
        .unwrap()
        .unwrap()
        .turn_id;
    settle(&store, session_id, second_turn);

    // Evict and rehydrate: retries still match (including delivery and author
    // mismatches, plus creation retry after eviction).
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![session_id]
    );
    let _create_guard = store.hydrate_prompt_owner(create_prompt_id).await.unwrap();
    assert!(matches!(
        store.create(create_request.clone()).unwrap(),
        StoreOutcome::Existing(snapshot) if snapshot.session.id == session_id
    ));
    let mut different_create_after_evict = create_request.clone();
    different_create_after_evict.prompt.text.push('?');
    assert!(matches!(
        store.create(different_create_after_evict),
        Err(super::CreateSessionError::PromptConflict)
    ));
    drop(_create_guard);

    let _guard = store.hydrate_prompt_owner(admit_prompt_id).await.unwrap();
    assert!(matches!(
        store
            .admit(
                session_id,
                admit_request.clone(),
                Vec::new(),
                Some(author.clone())
            )
            .unwrap(),
        StoreOutcome::Existing(admission) if admission.prompt.id == admit_prompt_id
    ));
    let mut wrong_delivery = admit_request.clone();
    wrong_delivery.delivery = PromptDelivery::Steer;
    assert!(matches!(
        store.admit(session_id, wrong_delivery, Vec::new(), Some(author.clone())),
        Err(super::AdmitPromptError::PromptConflict)
    ));
    assert!(matches!(
        store.admit(session_id, admit_request.clone(), Vec::new(), None),
        Err(super::AdmitPromptError::PromptConflict)
    ));
    let other_author = crate::protocol::Author::Sidekick {
        session_id: SessionId::new(),
        title: "Sidekick B".to_owned(),
    };
    assert!(matches!(
        store.admit(
            session_id,
            admit_request.clone(),
            Vec::new(),
            Some(other_author)
        ),
        Err(super::AdmitPromptError::PromptConflict)
    ));
    drop(_guard);
    writer.shutdown().await.unwrap();

    // Restart into deferred mode so `restored_record` rebuilds the hash from
    // SQLite with references and author, and verify retries still match.
    let (_repository, writer, restarted) = store_over(repository).await;
    let _restarted_guard = restarted
        .hydrate_prompt_owner(admit_prompt_id)
        .await
        .unwrap();
    assert!(matches!(
        restarted
            .admit(
                session_id,
                admit_request.clone(),
                Vec::new(),
                Some(author.clone())
            )
            .unwrap(),
        StoreOutcome::Existing(admission) if admission.prompt.id == admit_prompt_id
    ));
    assert!(matches!(
        restarted.admit(session_id, admit_request, Vec::new(), None),
        Err(super::AdmitPromptError::PromptConflict)
    ));
    drop(_restarted_guard);
    writer.shutdown().await.unwrap();
}

/// Every field of `PromptPayloadHash` and `PromptAuthorHash` affects the hash
/// independently, while non-compared `ComposerReference` metadata does not.
#[test]
fn prompt_hashes_cover_every_identity_field_and_match_same_references() {
    use super::prompts::{PromptAuthorHash, PromptPayloadHash};
    use crate::protocol::{
        ActId, AttachmentBinding, AttachmentId, Author, ComposerReference, ReferenceBinding,
        SkillId, SkillInvocation, TextSpan,
    };

    let base_ref = ReferenceBinding {
        span: TextSpan { start: 0, end: 4 },
        target: ComposerReference::of_page("https://github.com/acme/repo/issues/1").unwrap(),
    };
    let base_skill = SkillInvocation {
        skill_id: SkillId::new("skill-1"),
        name: "implement".to_owned(),
        scope: Some("user".to_owned()),
        span: TextSpan { start: 5, end: 15 },
    };
    let base_attachment = AttachmentBinding {
        attachment_id: AttachmentId::new("att-1"),
        label: "diagram.png".to_owned(),
        span: TextSpan { start: 16, end: 27 },
    };
    let base = InitialPrompt {
        id: PromptId::new(),
        text: "Prompt body".to_owned(),
        references: vec![base_ref],
        skill_invocations: vec![base_skill],
        attachments: vec![base_attachment],
    };
    let base_hash = PromptPayloadHash::from(&base);

    // Non-compared reference metadata leaves the hash unchanged (`same_references`).
    let mut metadata_only = base.clone();
    metadata_only.references[0].target.title = Some("Changed".to_owned());
    metadata_only.references[0].target.state = Some("closed".to_owned());
    metadata_only.references[0].target.display_key = "#999".to_owned();
    assert!(crate::protocol::same_references(
        &base.references,
        &metadata_only.references
    ));
    assert_eq!(PromptPayloadHash::from(&metadata_only), base_hash);

    // Mutating each individual identity field changes the hash.
    type PromptMutation = (&'static str, fn(&mut InitialPrompt));
    let mutations: [PromptMutation; 10] = [
        ("text", |p| p.text.push('!')),
        ("ref span", |p| p.references[0].span.end += 1),
        ("ref url", |p| p.references[0].target.url.push('2')),
        ("skill_id", |p| {
            p.skill_invocations[0].skill_id = SkillId::new("skill-2")
        }),
        ("skill name", |p| p.skill_invocations[0].name.push('2')),
        ("skill scope", |p| p.skill_invocations[0].scope = None),
        ("skill span", |p| p.skill_invocations[0].span.start += 1),
        ("attachment_id", |p| {
            p.attachments[0].attachment_id = AttachmentId::new("att-2")
        }),
        ("attachment label", |p| p.attachments[0].label.push('2')),
        ("attachment span", |p| p.attachments[0].span.end += 1),
    ];
    for (label, mutate) in mutations {
        let mut mutated = base.clone();
        mutate(&mut mutated);
        assert_ne!(
            PromptPayloadHash::from(&mutated),
            base_hash,
            "mutating {label} must change PromptPayloadHash"
        );
    }

    // Author variants and individual fields produce distinct hashes.
    let sid_a = SessionId::new();
    let sid_b = SessionId::new();
    let act_a = ActId::new();
    let act_b = ActId::new();
    let authors = [
        Author::Sidekick {
            session_id: sid_a,
            title: "One".to_owned(),
        },
        Author::Sidekick {
            session_id: sid_b,
            title: "One".to_owned(),
        },
        Author::Sidekick {
            session_id: sid_a,
            title: "Two".to_owned(),
        },
        Author::PeerSidekick {
            peer: "mac".to_owned(),
            fingerprint: "fp-1".to_owned(),
            act: None,
        },
        Author::PeerSidekick {
            peer: "mac-2".to_owned(),
            fingerprint: "fp-1".to_owned(),
            act: None,
        },
        Author::PeerSidekick {
            peer: "mac".to_owned(),
            fingerprint: "fp-2".to_owned(),
            act: None,
        },
        Author::PeerSidekick {
            peer: "mac".to_owned(),
            fingerprint: "fp-1".to_owned(),
            act: Some(act_a),
        },
        Author::PeerSidekick {
            peer: "mac".to_owned(),
            fingerprint: "fp-1".to_owned(),
            act: Some(act_b),
        },
        Author::Unknown,
    ];
    let hashes: std::collections::HashSet<_> = authors.iter().map(PromptAuthorHash::of).collect();
    assert_eq!(
        hashes.len(),
        authors.len(),
        "every distinct Author value must produce a distinct PromptAuthorHash"
    );
}

/// Viewing a session, updating its agent selection, promoting a queued prompt
/// to steer, interrupting a non-brokered session, and resolving prompt-cache
/// pricing must not leave `Box<SessionLiveState>` pinned on the record after
/// eviction, while recent view/selection operation retries remain idempotent.
#[tokio::test]
async fn viewed_selected_steered_interrupted_and_priced_sessions_compact_live_state_on_eviction() {
    use crate::protocol::{
        AgentSelection, AgentSelectionOperationId, ModelId, ProviderId,
        UpdateAgentSelectionRequest, ViewSessionOperationId, ViewSessionRequest,
    };

    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store(data_dir.path()).await;
    let (session_id, first_turn) = working(&store, workspace.path());

    // Queue two follow-up prompts while Turn 1 is active, promote both to
    // steer so `steered_since` is populated, deliver the first, and confirm
    // `close_revision` prunes the delivered steer while keeping the pending
    // one before eviction.
    let promoted_id = PromptId::new();
    let still_pending_id = PromptId::new();
    for (id, text) in [
        (promoted_id, "Promote me to steer"),
        (still_pending_id, "Keep me pending"),
    ] {
        store
            .admit(
                session_id,
                AdmitPromptRequest {
                    delivery: PromptDelivery::Queue,
                    prompt: InitialPrompt {
                        id,
                        text: text.to_owned(),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                    },
                },
                Vec::new(),
                None,
            )
            .unwrap();
        store
            .promote(session_id, id, super::SteerSupport::Supported)
            .unwrap();
    }
    let steered_since_contains = |id: PromptId| {
        store
            .state
            .lock()
            .unwrap()
            .sessions
            .get(&session_id)
            .and_then(|record| record.live())
            .is_some_and(|live| live.steered_since.contains_key(&id))
    };
    assert!(steered_since_contains(promoted_id));
    assert!(steered_since_contains(still_pending_id));
    store
        .deliver_steer(session_id, first_turn, promoted_id)
        .unwrap();
    assert!(
        !steered_since_contains(promoted_id),
        "delivering a promoted steer prunes its steered_since entry immediately"
    );
    assert!(
        steered_since_contains(still_pending_id),
        "a still-pending promoted steer keeps its steered_since entry"
    );
    store
        .deliver_steer(session_id, first_turn, still_pending_id)
        .unwrap();
    assert!(!steered_since_contains(still_pending_id));

    // Interrupt the turn (sets `work_interrupted_at`), then settle it.
    let _ = store.interrupt_or_withdraw(session_id).unwrap();
    store
        .finish_provider_turn(
            session_id,
            first_turn,
            ProviderTurnOutcome::Interrupted {
                trailing_output: Default::default(),
            },
        )
        .unwrap();

    // Record a view operation and an agent-selection operation.
    let view_op = ViewSessionOperationId::new();
    let first_viewed_at = store
        .view(
            session_id,
            ViewSessionRequest {
                operation_id: view_op,
            },
        )
        .unwrap()
        .standing_inputs
        .viewed_at
        .expect("first view stamps viewed_at");
    let selection_op = AgentSelectionOperationId::new();
    let selection = AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-5.5"),
        options: Vec::new(),
    };
    store
        .apply_agent_selection_command(
            session_id,
            UpdateAgentSelectionRequest {
                operation_id: selection_op,
                selection: selection.clone(),
            },
            None,
        )
        .unwrap();

    // Resolve prompt-cache pricing so `lapse_rates` holds a resolved `Priced`
    // entry (no lookup in flight).
    let turn_id = {
        let next_prompt = PromptId::new();
        store
            .admit(
                session_id,
                AdmitPromptRequest {
                    delivery: PromptDelivery::Queue,
                    prompt: InitialPrompt {
                        id: next_prompt,
                        text: "Cache write".to_owned(),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                    },
                },
                Vec::new(),
                None,
            )
            .unwrap();
        store
            .deliver_prompt(session_id, next_prompt, None, DeliveredTurnStatus::Active)
            .unwrap()
            .unwrap()
            .turn_id
    };
    store.note_prompt_cache_turn(
        session_id,
        turn_id,
        crate::provider::CacheLifetime::Assumed(Duration::from_secs(600)),
        false,
    );
    store.note_prompt_cache_output(
        session_id,
        turn_id,
        crate::provider::CacheLifetime::Assumed(Duration::from_secs(600)),
        crate::protocol::SessionTimestamp(1_000),
        super::prompt_cache::CacheOutput::Written,
    );
    settle(&store, session_id, turn_id);
    let written_by = snapshot(&store, session_id)
        .session
        .prompt_cache
        .expect("cache written")
        .written_by;
    store
        .price_prompt_cache(
            session_id,
            &super::prompt_cache::RatesFor {
                selection: selection.clone(),
                written_by,
            },
            super::prompt_cache::RatesAnswer::Priced(crate::pricing::PromptRates::flat(
                crate::pricing::CacheRates {
                    input: 3.0,
                    cache_read: Some(0.3),
                    cache_write: Some(3.75),
                },
            )),
        )
        .unwrap();

    assert!(store.has_allocated_live_state(session_id));

    // Evicting the idle tree must compact `live` all the way back to `None`.
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![session_id]
    );
    assert!(
        !store.has_allocated_live_state(session_id),
        "evicting a viewed, selected, steered, interrupted, and priced session compacts live state to None"
    );

    // Retrying the view operation on the deferred session stays idempotent
    // (preserves the exact original `viewed_at` timestamp) and does NOT
    // allocate `Box<SessionLiveState>`.
    let viewed_again = store
        .view(
            session_id,
            ViewSessionRequest {
                operation_id: view_op,
            },
        )
        .unwrap();
    assert_eq!(
        viewed_again.standing_inputs.viewed_at,
        Some(first_viewed_at)
    );
    assert!(
        !store.has_allocated_live_state(session_id),
        "viewing a deferred session must not allocate SessionLiveState"
    );

    // Send the conflicting selection FIRST after eviction & rehydration so the
    // assertion genuinely proves the ring retained `selection_op` across
    // eviction, then verify the matching replay returns the stored selection.
    let guard = store.hydrate(session_id).await.unwrap();
    let conflicting = AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-5.4"),
        options: Vec::new(),
    };
    assert!(matches!(
        store.apply_agent_selection_command(
            session_id,
            UpdateAgentSelectionRequest {
                operation_id: selection_op,
                selection: conflicting,
            },
            None,
        ),
        Err(super::AgentSelectionMutationError::OperationConflict)
    ));
    let retried = store
        .apply_agent_selection_command(
            session_id,
            UpdateAgentSelectionRequest {
                operation_id: selection_op,
                selection: selection.clone(),
            },
            None,
        )
        .unwrap();
    assert_eq!(retried.selection, selection);
    drop(guard);
    writer.shutdown().await.unwrap();

    // Viewing a freshly restarted deferred session with a brand new operation
    // also must not allocate `Box<SessionLiveState>`, and deleting the session
    // removes its entries from both store-wide operation rings.
    let (_repository, writer, restarted) = store_over(repository).await;
    let restarted_view_op = ViewSessionOperationId::new();
    restarted
        .view(
            session_id,
            ViewSessionRequest {
                operation_id: restarted_view_op,
            },
        )
        .unwrap();
    assert!(
        !restarted.has_allocated_live_state(session_id),
        "viewing a deferred session after restart must not allocate SessionLiveState"
    );
    let restarted_sel_op = AgentSelectionOperationId::new();
    let guard = restarted.hydrate(session_id).await.unwrap();
    restarted
        .apply_agent_selection_command(
            session_id,
            UpdateAgentSelectionRequest {
                operation_id: restarted_sel_op,
                selection,
            },
            None,
        )
        .unwrap();
    drop(guard);
    assert!(
        restarted
            .state
            .lock()
            .unwrap()
            .viewed_operations
            .contains(&(session_id, restarted_view_op))
    );
    assert!(
        restarted
            .state
            .lock()
            .unwrap()
            .selection_operations
            .contains(&(session_id, restarted_sel_op))
    );
    restarted.delete(session_id).unwrap();
    assert!(
        !restarted
            .state
            .lock()
            .unwrap()
            .viewed_operations
            .contains(&(session_id, restarted_view_op)),
        "deleting a session drops its viewed_operations ring entries"
    );
    assert!(
        !restarted
            .state
            .lock()
            .unwrap()
            .selection_operations
            .contains(&(session_id, restarted_sel_op)),
        "deleting a session drops its selection_operations ring entries"
    );
    writer.shutdown().await.unwrap();
}

/// Evicting a tree that contains a brokered subagent retains
/// `work_interrupted_at` and `stopped_by_ancestor` across eviction so
/// `owes_continuation_to_brokered_subagents` stays false after rehydration.
#[tokio::test]
async fn evicted_tree_with_brokered_subagent_retains_interrupt_marks_across_rehydration() {
    use crate::protocol::{AgentSelection, ModelId, ProviderId};

    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (parent_id, parent_turn) = working(&store, workspace.path());
    let spawned = store
        .spawn_brokered_subagent(
            parent_id,
            super::BrokeredSpawn {
                selection: AgentSelection {
                    provider: ProviderId::new("codex"),
                    model: ModelId::new("gpt-5.5"),
                    options: Vec::new(),
                },
                name: "worker".to_owned(),
                description: "Inspect module".to_owned(),
                delegation: crate::ansi::NormalizedText {
                    content: "Inspect module".to_owned(),
                    truncated: false,
                },
                location: None,
            },
        )
        .unwrap();
    let child_id = spawned.session_id;
    let child_turn = spawned.turn_id;

    // Parent turn settles while the brokered subagent is still running, then
    // the parent is interrupted from above (setting `work_interrupted_at` on
    // the parent and `stopped_by_ancestor` on the brokered child), and the
    // brokered child settles as Interrupted AFTER the interrupt timestamp.
    settle(&store, parent_id, parent_turn);
    let _ = store.interrupt_or_withdraw(parent_id).unwrap();
    store.mark_stopped_by_ancestor(&[child_id]);
    store
        .finish_provider_turn(
            child_id,
            child_turn,
            ProviderTurnOutcome::Interrupted {
                trailing_output: Default::default(),
            },
        )
        .unwrap();
    assert!(
        !store.owes_continuation_to_brokered_subagents(parent_id),
        "interrupted brokered child owes no continuation before eviction"
    );

    // Evict and rehydrate: interrupt marks must survive so the brokered child's
    // stretch still does not owe a continuation.
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![parent_id]
    );
    let _guard = store.hydrate(parent_id).await.unwrap();
    assert!(
        !store.owes_continuation_to_brokered_subagents(parent_id),
        "rehydrated brokered tree still owes no continuation after eviction"
    );
    writer.shutdown().await.unwrap();
}

/// Store-wide answered-operation rings cap memory in FIFO order and drop
/// entries for deleted sessions.
#[test]
fn answered_operations_ring_evicts_oldest_and_retains_by_predicate() {
    let mut ring = super::AnsweredOperations::with_limit(2);
    ring.insert((1u8, 10u8), "a");
    ring.insert((1u8, 20u8), "b");
    assert_eq!(ring.len(), 2);
    // Re-inserting an existing key updates in place without evicting.
    ring.insert((1u8, 10u8), "a2");
    assert_eq!(ring.len(), 2);
    assert_eq!(ring.get(&(1, 10)), Some(&"a2"));
    // Inserting past the cap evicts the oldest key `(1, 10)`.
    ring.insert((2u8, 30u8), "c");
    assert_eq!(ring.len(), 2);
    assert!(!ring.contains(&(1, 10)));
    assert_eq!(ring.get(&(1, 20)), Some(&"b"));
    assert_eq!(ring.get(&(2, 30)), Some(&"c"));
    // Retaining drops matching session entries cleanly.
    ring.retain(|(session, _)| *session != 1);
    assert_eq!(ring.len(), 1);
    assert!(!ring.contains(&(1, 20)));
    assert_eq!(ring.get(&(2, 30)), Some(&"c"));
}

/// Deleting a session removes both the session and its doomed subtree children
/// from every auxiliary per-session map and set in `SessionStoreState`
/// (including title renames, forge pins, remote notices, resumable
/// preparations, awaited continuations, and actors owing work).
#[tokio::test]
async fn delete_clears_auxiliary_per_session_maps() {
    use crate::protocol::{AgentSelection, ModelId, ProviderId};

    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (session_id, turn_id) = working(&store, workspace.path());
    let spawned = store
        .spawn_brokered_subagent(
            session_id,
            super::BrokeredSpawn {
                selection: AgentSelection {
                    provider: ProviderId::new("codex"),
                    model: ModelId::new("gpt-5.5"),
                    options: Vec::new(),
                },
                name: "child".to_owned(),
                description: "Child task".to_owned(),
                delegation: crate::ansi::NormalizedText {
                    content: "Child task".to_owned(),
                    truncated: false,
                },
                location: None,
            },
        )
        .unwrap();
    let child_id = spawned.session_id;
    settle(&store, child_id, spawned.turn_id);
    settle(&store, session_id, turn_id);

    // Populate all six auxiliary maps/sets for both parent and child.
    let pin = vec![super::PinnedRemote {
        repository: crate::protocol::PinnedForgeRepository {
            host: "github.com".to_owned(),
            repository: "org/repo".to_owned(),
        },
        leads_to: vec!["origin".to_owned()],
    }];
    store.set_title(session_id, "Renamed parent").unwrap();
    store.set_title(child_id, "Renamed child").unwrap();
    store.pin_forge_remotes(session_id, pin.clone());
    {
        let mut state = store.state.lock().unwrap();
        state.forge_pins.insert(child_id, pin);
        for id in [session_id, child_id] {
            state.resumable_preparations.insert(id);
            state.continuations_awaited.insert(id);
            state.actors_owing_work.insert(id);
            store.tell_under_lock(&mut state, id, "Remotes moved".to_owned());

            assert!(state.title_renames.contains_key(&id));
            assert!(state.forge_pins.contains_key(&id));
            assert!(state.remote_notices.contains_key(&id));
            assert!(state.resumable_preparations.contains(&id));
            assert!(state.continuations_awaited.contains(&id));
            assert!(state.actors_owing_work.contains(&id));
        }
    }

    store.delete(session_id).unwrap();

    {
        let state = store.state.lock().unwrap();
        for id in [session_id, child_id] {
            assert!(
                !state.title_renames.contains_key(&id),
                "delete must clear title_renames for {id}"
            );
            assert!(
                !state.forge_pins.contains_key(&id),
                "delete must clear forge_pins for {id}"
            );
            assert!(
                !state.remote_notices.contains_key(&id),
                "delete must clear remote_notices for {id}"
            );
            assert!(
                !state.resumable_preparations.contains(&id),
                "delete must clear resumable_preparations for {id}"
            );
            assert!(
                !state.continuations_awaited.contains(&id),
                "delete must clear continuations_awaited for {id}"
            );
            assert!(
                !state.actors_owing_work.contains(&id),
                "delete must clear actors_owing_work for {id}"
            );
        }
    }
    writer.shutdown().await.unwrap();
}

/// Eviction sweeps prune stale `guarded_checkout_recordings` entries once they
/// are neither observed nor referenced by any session and have aged past
/// `idle`, while keeping active and recently recorded checkouts intact.
#[tokio::test]
async fn eviction_sweep_prunes_stale_guarded_checkout_recordings() {
    use crate::protocol::{
        ActivityId, CheckoutAssociation, CheckoutId, CheckoutKind, CheckoutSummary,
        ExecutionDirectory, PendingMove, RepositoryId, SourceControlAvailability,
    };

    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (session_id, turn_id) = working(&store, workspace.path());
    settle(&store, session_id, turn_id);

    let repo_id = RepositoryId::from_metadata("git", &workspace.path().join(".git"));
    let make_summary = |name: &str| {
        let root = workspace.path().join(name);
        CheckoutSummary {
            association: CheckoutAssociation {
                id: CheckoutId::from_root(&repo_id, &root),
                repository: repo_id.clone(),
                root,
                kind: CheckoutKind::Linked,
                recovery_revision: None,
                reclaim: None,
            },
            revision: None,
            availability: SourceControlAvailability::Available,
        }
    };

    let session_checkout = make_summary("wt-session");
    let pending_move_checkout = make_summary("wt-move");
    let observed_checkout = make_summary("wt-observed");
    let orphan_checkout = make_summary("wt-orphan");

    // Attach `session_checkout` and `pending_move_checkout` to the session, and
    // keep a catalog subscriber open while recording `observed_checkout`.
    {
        let mut state = store.state.lock().unwrap();
        let record = state.sessions.get_mut(&session_id).unwrap();
        record.snapshot.session.checkout = Some(session_checkout.association.clone());
        record.snapshot.session.pending_move = Some(PendingMove {
            activity_id: ActivityId::new(),
            destination: ExecutionDirectory {
                path: pending_move_checkout.association.root.clone(),
            },
            checkout: Some(pending_move_checkout.association.id.clone()),
        });
    }
    store.record_checkout(session_checkout.clone()).unwrap();
    store
        .record_checkout(pending_move_checkout.clone())
        .unwrap();
    store.record_checkout(orphan_checkout.clone()).unwrap();
    let _catalog = store.subscribe_catalog(Default::default());
    store.record_checkout(observed_checkout.clone()).unwrap();

    // Before `idle` has elapsed, even the unreferenced orphan stays guarded so
    // an in-flight observation cannot race with pruning.
    let _ = store
        .evict_idle_trees(Duration::from_secs(60), &NoActors)
        .await;
    {
        let state = store.state.lock().unwrap();
        assert!(
            state
                .guarded_checkout_recordings
                .contains_key(&orphan_checkout.association.id),
            "recently recorded orphan checkout stays guarded until idle elapses"
        );
    }

    // Once `idle` elapses, the unreferenced orphan is pruned while all three
    // active checkouts remain.
    let _ = store.evict_idle_trees(Duration::ZERO, &NoActors).await;
    {
        let state = store.state.lock().unwrap();
        assert!(
            !state
                .guarded_checkout_recordings
                .contains_key(&orphan_checkout.association.id),
            "unreferenced, unobserved checkout recording is pruned after idle"
        );
        assert!(
            state
                .guarded_checkout_recordings
                .contains_key(&session_checkout.association.id),
            "checkout referenced by a session is retained"
        );
        assert!(
            state
                .guarded_checkout_recordings
                .contains_key(&pending_move_checkout.association.id),
            "checkout referenced by a pending move is retained"
        );
        assert!(
            state
                .guarded_checkout_recordings
                .contains_key(&observed_checkout.association.id),
            "currently observed checkout is retained"
        );
    }

    // Pruning also runs when the store has no deferred storage (so the early
    // `deferred.is_none()` return does not skip cleanup). Drop `_catalog` first
    // so `record_checkout` does not mark `no_deferred_orphan` as observed.
    drop(_catalog);
    let no_deferred_orphan = make_summary("wt-no-deferred");
    store.record_checkout(no_deferred_orphan.clone()).unwrap();
    store.state.lock().unwrap().deferred = None;
    let _ = store.evict_idle_trees(Duration::ZERO, &NoActors).await;
    assert!(
        !store
            .state
            .lock()
            .unwrap()
            .guarded_checkout_recordings
            .contains_key(&no_deferred_orphan.association.id),
        "stale guarded checkout recordings are pruned even when deferred storage is absent"
    );

    writer.shutdown().await.unwrap();
}

/// Eviction sweeps prune buffered events in `BrokeredEventLog.kept` once a
/// settled, unfollowed peer-owned subagent has gone idle, preserving `last_seq`
/// monotonicity while never pruning while the subagent is still working or
/// actively followed.
#[tokio::test]
async fn eviction_sweep_prunes_idle_brokered_event_buffer_while_preserving_sequence() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (_repository, writer, store) = store(data_dir.path()).await;
    let (session_id, turn_id) = working(&store, workspace.path());

    // Mark the session as a peer-owned remote brokered subagent while its turn
    // is still actively running.
    store
        .state
        .lock()
        .unwrap()
        .sessions
        .get_mut(&session_id)
        .unwrap()
        .snapshot
        .session
        .remote_parent = Some(crate::protocol::RemoteParent {
        peer_fingerprint: "peer-fp".to_owned(),
        peer_name: "remote".to_owned(),
        parent_session_id: SessionId::new(),
        root_session_id: SessionId::new(),
        delegator_name: None,
        subagent_name: Some("worker".to_owned()),
        ancestor_depth: 1,
        origin_max_depth: 3,
        origin_max_concurrent: 4,
        forge: Box::default(),
    });

    assert!(store.tell_owning_peer(
        session_id,
        crate::protocol::BrokeredSubagentEvent::DelegationStarted {
            act_id: crate::protocol::ActId::new(),
            turn_id,
        },
    ));

    // While the subagent holds work, an idle sweep must NOT prune `kept`.
    let _ = store.evict_idle_trees(Duration::ZERO, &NoActors).await;
    // Settle the turn without any follower attached: a non-zero idle window
    // must still preserve `kept` right after work settles.
    settle(&store, session_id, turn_id);
    let _ = store
        .evict_idle_trees(Duration::from_secs(60), &NoActors)
        .await;
    let feed = store
        .follow_brokered_events(session_id, None)
        .expect("follow within idle grace window after settlement");
    assert_eq!(
        feed.snapshot.buffered_events.len(),
        1,
        "buffered events survive within the idle window after work settles"
    );
    let seq_before_prune = feed.snapshot.seq;

    // While a follower is subscribed, sweeps must NOT prune `kept` even with
    // `Duration::ZERO`.
    let _ = store.evict_idle_trees(Duration::ZERO, &NoActors).await;
    let feed2 = store
        .follow_brokered_events(session_id, None)
        .expect("second follower while first is live");
    assert_eq!(
        feed2.snapshot.buffered_events.len(),
        1,
        "followed peer-owned subagent keeps its buffered events across sweeps"
    );
    drop(feed);
    drop(feed2);

    // Immediately after the last follower leaves, a non-zero idle window must
    // still preserve `kept` for reconnect catch-up.
    let _ = store
        .evict_idle_trees(Duration::from_secs(60), &NoActors)
        .await;
    let reconnected = store
        .follow_brokered_events(session_id, None)
        .expect("reconnect within idle grace period");
    assert_eq!(
        reconnected.snapshot.buffered_events.len(),
        1,
        "buffered events survive within the idle reconnect grace window"
    );
    drop(reconnected);

    // Once the settled, unfollowed subagent has gone idle for `idle`, the sweep
    // drops `kept` while keeping `last_seq` intact (even across eviction &
    // rehydration).
    assert_eq!(
        store.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![session_id]
    );
    let _hydrated = store.hydrate(session_id).await.unwrap();
    let after_prune = store
        .follow_brokered_events(session_id, None)
        .expect("follow after idle prune");
    assert!(
        after_prune.snapshot.buffered_events.is_empty(),
        "idle settled unfollowed brokered event log prunes its kept buffer"
    );
    assert_eq!(
        after_prune.snapshot.seq, seq_before_prune,
        "pruning kept events preserves last_seq"
    );
    drop(after_prune);

    // A later event stamps a strictly greater sequence number.
    assert!(store.tell_owning_peer(
        session_id,
        crate::protocol::BrokeredSubagentEvent::DelegationStarted {
            act_id: crate::protocol::ActId::new(),
            turn_id,
        },
    ));
    let after_new_event = store
        .follow_brokered_events(session_id, Some(seq_before_prune))
        .expect("follow after new event");
    assert_eq!(after_new_event.snapshot.buffered_events.len(), 1);
    assert!(after_new_event.snapshot.buffered_events[0].seq > seq_before_prune);
    let seq_before_no_deferred = after_new_event.snapshot.seq;
    drop(after_new_event);

    // Pruning also runs when the store has no deferred storage (before the
    // `deferred.is_none()` early return).
    store.state.lock().unwrap().deferred = None;
    let _ = store.evict_idle_trees(Duration::ZERO, &NoActors).await;
    let after_no_deferred = store
        .follow_brokered_events(session_id, None)
        .expect("follow after no-deferred idle prune");
    assert!(
        after_no_deferred.snapshot.buffered_events.is_empty(),
        "brokered event buffer is pruned even when deferred storage is absent"
    );
    assert_eq!(after_no_deferred.snapshot.seq, seq_before_no_deferred);
    drop(after_no_deferred);

    writer.shutdown().await.unwrap();
}

/// Eviction sweeps reclaim high-water-mark bucket capacity from empty and
/// sparse store maps (including `prompts` after evicting restored prompt
/// owners, `observed_checkouts`, `guarded_checkout_recordings`, `in_use`,
/// `subagent_trees`, `viewed_operations`, and `selection_operations`), both
/// during normal tree eviction and when `deferred` storage is absent.
#[tokio::test]
async fn eviction_sweep_reclaims_sparse_map_capacity() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (repository, writer, store) = store(data_dir.path()).await;
    let (session_id, first_turn) = working(&store, workspace.path());
    settle(&store, session_id, first_turn);

    // Admit >150 prompts so `state.prompts` grows well past 64 buckets, then
    // restart so they become historical (`admitted_here: false`) prompts in
    // storage.
    for index in 0..160 {
        let prompt_id = PromptId::new();
        store
            .admit(
                session_id,
                AdmitPromptRequest {
                    delivery: PromptDelivery::Queue,
                    prompt: InitialPrompt {
                        id: prompt_id,
                        text: format!("Prompt {index}"),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                    },
                },
                Vec::new(),
                None,
            )
            .unwrap();
        let delivered = store
            .deliver_prompt(session_id, prompt_id, None, DeliveredTurnStatus::Active)
            .unwrap()
            .unwrap();
        settle(&store, session_id, delivered.turn_id);
    }
    writer.shutdown().await.unwrap();

    // Restart and hydrate `session_id`: `state.prompts` fills with all 161
    // historical prompt owners, then admit 1 process-local prompt so `prompts`
    // stays non-empty (sparse) after eviction.
    let (_repository, writer, restarted) = store_over(repository).await;
    let guard = restarted.hydrate(session_id).await.unwrap();
    let kept_prompt = PromptId::new();
    restarted
        .admit(
            session_id,
            AdmitPromptRequest {
                delivery: PromptDelivery::Queue,
                prompt: InitialPrompt {
                    id: kept_prompt,
                    text: "Admitted in this process".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
            },
            Vec::new(),
            None,
        )
        .unwrap();
    let delivered = restarted
        .deliver_prompt(session_id, kept_prompt, None, DeliveredTurnStatus::Active)
        .unwrap()
        .unwrap();
    settle(&restarted, session_id, delivered.turn_id);
    drop(guard);

    let prompts_cap_before = {
        let mut state = restarted.state.lock().unwrap();
        // Inflate auxiliary maps/sets/rings to simulate high-water-mark spikes
        // after bursts of activity, checkouts, and deletions.
        state.observed_checkouts.reserve(256);
        state.guarded_checkout_recordings.reserve(256);
        state.in_use.reserve(256);
        state.title_renames.reserve(256);
        state.forge_pins.reserve(256);
        state.remote_notices.reserve(256);
        state.brokered_event_logs.reserve(256);
        state.subagent_trees.reserve_for_test(256);
        state.viewed_operations.reserve_for_test(256);
        state.selection_operations.reserve_for_test(256);
        assert!(state.prompts.capacity() >= 160);
        state.prompts.capacity()
    };

    // Evicting the idle tree prunes the 161 historical prompt owners (leaving
    // only `kept_prompt`) and reclaims sparse capacity across the store.
    assert_eq!(
        restarted.evict_idle_trees(Duration::ZERO, &NoActors).await,
        vec![session_id]
    );
    {
        let state = restarted.state.lock().unwrap();
        assert_eq!(state.prompts.len(), 1);
        assert!(state.prompts.contains_key(&kept_prompt));
        assert!(
            state.prompts.capacity() < prompts_cap_before && state.prompts.capacity() <= 64,
            "sparse prompts map capacity should shrink after eviction (before={prompts_cap_before}, after={})",
            state.prompts.capacity()
        );
        assert_eq!(state.observed_checkouts.capacity(), 0);
        assert_eq!(state.guarded_checkout_recordings.capacity(), 0);
        assert_eq!(state.in_use.capacity(), 0);
        assert_eq!(state.title_renames.capacity(), 0);
        assert_eq!(state.forge_pins.capacity(), 0);
        assert_eq!(state.remote_notices.capacity(), 0);
        assert_eq!(state.brokered_event_logs.capacity(), 0);
        assert_eq!(state.subagent_trees.capacity_for_test(), 0);
        assert_eq!(state.viewed_operations.capacity_for_test(), (0, 0));
        assert_eq!(state.selection_operations.capacity_for_test(), (0, 0));
    }

    // Sparse capacity reclamation also runs when deferred storage is absent
    // (before the `deferred.is_none()` early return).
    {
        let mut state = restarted.state.lock().unwrap();
        state.deferred = None;
        state.observed_checkouts.reserve(256);
        state.in_use.reserve(256);
    }
    assert!(
        restarted
            .evict_idle_trees(Duration::ZERO, &NoActors)
            .await
            .is_empty()
    );
    {
        let state = restarted.state.lock().unwrap();
        assert_eq!(state.observed_checkouts.capacity(), 0);
        assert_eq!(state.in_use.capacity(), 0);
    }

    writer.shutdown().await.unwrap();
}

/// Sparse capacity reclamation drops empty (including heavily tombstoned)
/// tables to zero, shrinks large sparse or tombstoned tables down to their
/// hysteresis floor, and leaves small or dense tables untouched across maps,
/// sets, deques, and `AnsweredOperations`.
#[test]
fn shrink_sparse_helpers_respect_empty_hysteresis_and_density() {
    use std::collections::{HashMap, HashSet, VecDeque};

    // Empty collections (both freshly reserved and filled-then-drained with
    // tombstones) drop all heap capacity to zero.
    let mut empty_map: HashMap<u32, u32> = HashMap::with_capacity(256);
    super::shrink_sparse_map(&mut empty_map);
    assert_eq!(empty_map.capacity(), 0);

    let mut tombstoned_empty_map: HashMap<u32, u32> = HashMap::new();
    for i in 0..224 {
        tombstoned_empty_map.insert(i, i);
    }
    for i in 0..224 {
        tombstoned_empty_map.remove(&i);
    }
    super::shrink_sparse_map(&mut tombstoned_empty_map);
    assert_eq!(tombstoned_empty_map.capacity(), 0);

    let mut empty_set: HashSet<u32> = HashSet::with_capacity(256);
    super::shrink_sparse_set(&mut empty_set);
    assert_eq!(empty_set.capacity(), 0);

    let mut empty_deque: VecDeque<u32> = VecDeque::with_capacity(256);
    super::shrink_sparse_deque(&mut empty_deque);
    assert_eq!(empty_deque.capacity(), 0);

    // Small non-empty collections keep their capacity without churning.
    let mut small_map: HashMap<u32, u32> = HashMap::with_capacity(32);
    small_map.insert(1, 1);
    let small_map_cap = small_map.capacity();
    super::shrink_sparse_map(&mut small_map);
    assert_eq!(small_map.capacity(), small_map_cap);

    let mut small_set: HashSet<u32> = HashSet::with_capacity(32);
    small_set.insert(1);
    let small_set_cap = small_set.capacity();
    super::shrink_sparse_set(&mut small_set);
    assert_eq!(small_set.capacity(), small_set_cap);

    let mut small_deque: VecDeque<u32> = VecDeque::with_capacity(32);
    small_deque.push_back(1);
    let small_deque_cap = small_deque.capacity();
    super::shrink_sparse_deque(&mut small_deque);
    assert_eq!(small_deque.capacity(), small_deque_cap);

    // Dense large collections (`len * 4 >= capacity`, including exact boundary)
    // keep their capacity untouched.
    let mut dense_map: HashMap<u32, u32> = HashMap::with_capacity(224);
    let dense_map_cap = dense_map.capacity();
    for i in 0..(dense_map_cap / 4) as u32 {
        dense_map.insert(i, i);
    }
    super::shrink_sparse_map(&mut dense_map);
    assert_eq!(dense_map.capacity(), dense_map_cap);

    let mut dense_set: HashSet<u32> = HashSet::with_capacity(224);
    let dense_set_cap = dense_set.capacity();
    for i in 0..(dense_set_cap / 4) as u32 {
        dense_set.insert(i);
    }
    super::shrink_sparse_set(&mut dense_set);
    assert_eq!(dense_set.capacity(), dense_set_cap);

    let mut dense_deque: VecDeque<u32> = VecDeque::with_capacity(128);
    let dense_deque_cap = dense_deque.capacity();
    for i in 0..(dense_deque_cap / 4) as u32 {
        dense_deque.push_back(i);
    }
    super::shrink_sparse_deque(&mut dense_deque);
    assert_eq!(dense_deque.capacity(), dense_deque_cap);

    // Heavily tombstoned non-empty HashMap (filled to 224 entries, drained to 5
    // entries) still shrinks cleanly even though tombstones deflate `capacity()`.
    let mut tombstoned_sparse_map: HashMap<u32, u32> = HashMap::new();
    for i in 0..224 {
        tombstoned_sparse_map.insert(i, i * 2);
    }
    let peak_cap = tombstoned_sparse_map.capacity();
    assert!(peak_cap >= 224);
    for i in 5..224 {
        tombstoned_sparse_map.remove(&i);
    }
    super::shrink_sparse_map(&mut tombstoned_sparse_map);
    // Shrinking reallocates to a 64-bucket (56-slot) table and clears tombstones,
    // so reported capacity lands in [32, 64] (< peak_cap) with all 5 entries intact.
    assert!(
        tombstoned_sparse_map.capacity() >= super::SPARSE_RECLAIM_MIN_CAPACITY
            && tombstoned_sparse_map.capacity() <= 64
            && tombstoned_sparse_map.capacity() < peak_cap,
        "tombstoned sparse map should shrink to floor (peak={peak_cap}, after={})",
        tombstoned_sparse_map.capacity()
    );
    for i in 0..5 {
        assert_eq!(tombstoned_sparse_map.get(&i), Some(&(i * 2)));
    }

    // Large sparse HashSet and VecDeque shrink to floor while retaining entries.
    let mut sparse_set: HashSet<u32> = HashSet::with_capacity(512);
    let sparse_set_cap = sparse_set.capacity();
    sparse_set.insert(42);
    super::shrink_sparse_set(&mut sparse_set);
    assert!(sparse_set.capacity() < sparse_set_cap);
    assert!(sparse_set.contains(&42));

    let mut sparse_deque: VecDeque<u32> = VecDeque::with_capacity(512);
    let sparse_deque_cap = sparse_deque.capacity();
    sparse_deque.push_back(7);
    super::shrink_sparse_deque(&mut sparse_deque);
    assert!(sparse_deque.capacity() < sparse_deque_cap);
    assert_eq!(sparse_deque.front(), Some(&7));

    // Populated `AnsweredOperations` shrinks after retaining only a few entries
    // while preserving entries and FIFO eviction order.
    let mut ring = super::AnsweredOperations::with_limit(512);
    for i in 0..256u32 {
        ring.insert((i / 4, i), i);
    }
    let (entries_before, order_before) = ring.capacity_for_test();
    ring.retain(|(session, _)| *session == 0);
    ring.shrink_sparse();
    let (entries_after, order_after) = ring.capacity_for_test();
    assert!(entries_after < entries_before);
    assert!(order_after < order_before);
    assert_eq!(ring.len(), 4);
    for i in 0..4u32 {
        assert_eq!(ring.get(&(0, i)), Some(&i));
    }
}

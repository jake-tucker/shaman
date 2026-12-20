//! The pull requests each Session links (Pull Request Links): linked by
//! something done — a person, the Session's own Agent, the Session creating
//! one, or the Session being begun to work on one checked out — and never by
//! a branch merely seen. A link belongs to its Session wherever it Moves,
//! carries what was last read of its pull request, and is saved with the
//! Session itself.

use crate::protocol::{
    PullRequestLinkSource, PullRequestRef, PullRequestSnapshot, SessionCatalogChange,
    SessionChange, SessionId, SessionPullRequestLink,
};

use super::{HoldsNoLinks, SessionStore, links::MOST_LINKS};

/// Why a Session could not link, or unlink, a pull request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PullRequestLinkError {
    /// The Session holds no links of any kind.
    HoldsNone(HoldsNoLinks),
    /// The pull request is named by no host and `owner/name` a link may
    /// hold.
    InvalidPullRequest,
    /// It links [`MOST_LINKS`] already.
    TooMany,
    Storage,
}

/// `links` with `link` among them, in place of one naming the same pull
/// request, its pull request normalized and its snapshot kept where it
/// brings none.
pub(super) fn with_link(
    mut links: Vec<SessionPullRequestLink>,
    mut link: SessionPullRequestLink,
) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
    link.pull_request = link
        .pull_request
        .normalized()
        .ok_or(PullRequestLinkError::InvalidPullRequest)?;
    let full = links.len() >= MOST_LINKS;
    match links
        .iter_mut()
        .find(|held| held.pull_request.same_as(&link.pull_request))
    {
        Some(held) => {
            if link.snapshot.is_none() {
                link.snapshot = held.snapshot.take();
            }
            if link.url.is_none() {
                link.url = held.url.take();
            }
            // A link stands from when it was first made, whatever made it
            // again.
            link.linked_at = held.linked_at;
            link.source = held.source;
            link.watch = held.watch;
            *held = link;
        }
        None if full => return Err(PullRequestLinkError::TooMany),
        None => links.push(link),
    }
    Ok(links)
}

/// The links a Session begins with, as its creation asked for them: each
/// normalized, once, and stamped as linked at `now`. What made it is this
/// Server's to say: the pull request checked out for the Session, or else a
/// person, since nothing the Session has yet to do can have. One no link may
/// hold is passed over.
pub(crate) fn beginning_links(
    asked: &[SessionPullRequestLink],
    now: crate::protocol::SessionTimestamp,
) -> Vec<SessionPullRequestLink> {
    let mut links = Vec::new();
    for link in asked {
        let mut link = link.clone();
        link.linked_at = now;
        // Nothing watches it yet, whatever the asker says.
        link.watch = None;
        link.source = match link.source {
            PullRequestLinkSource::Checkout => PullRequestLinkSource::Checkout,
            _ => PullRequestLinkSource::Manual,
        };
        link.url = link.pull_request.normalized().map(|named| named.page());
        if let Ok(with) = with_link(links.clone(), link) {
            links = with;
        } else {
            tracing::warn!(
                "a Session was begun with a pull request no link may hold; it is not linked"
            );
        }
    }
    links
}

impl SessionStore {
    /// Links `link`'s pull request to `session_id`, or refreshes the link it
    /// has to it, answering every link the Session has after.
    pub(crate) fn link_pull_request(
        &self,
        session_id: SessionId,
        mut link: SessionPullRequestLink,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let now = state.next_timestamp();
        let held = state.linked_pull_requests(session_id)?;
        link.linked_at = now;
        // Only an explicit link promotes a reference. Starting a watch also
        // uses with_link, but must leave a link already there as it was.
        let mut links = held.clone();
        if link.source == PullRequestLinkSource::Manual
            && let Some(reference) = links.iter_mut().find(|held| {
                held.source == PullRequestLinkSource::Referenced
                    && held.pull_request.same_as(&link.pull_request)
            })
        {
            reference.source = PullRequestLinkSource::Manual;
        }
        let links = with_link(links, link)?;
        if links == held {
            return Ok(links);
        }
        state.change_pull_request_links(&self.storage, session_id, links)
    }

    /// Every pull request `session_id` links, where it may link any.
    pub(crate) fn pull_request_links(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .linked_pull_requests(session_id)
    }

    /// Unlinks `pull_request` from `session_id`, answering every link the
    /// Session has after. Unlinking one it does not link changes nothing.
    pub(crate) fn unlink_pull_request(
        &self,
        session_id: SessionId,
        pull_request: &PullRequestRef,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let held = state.linked_pull_requests(session_id)?;
        let links = held
            .iter()
            .filter(|link| !link.pull_request.same_as(pull_request))
            .cloned()
            .collect::<Vec<_>>();
        if links.len() == held.len() {
            return Ok(held);
        }
        state.change_pull_request_links(&self.storage, session_id, links)
    }

    /// Records `snapshot`, just read of `pull_request` at `url`, on every
    /// Session linking it whose link says otherwise of it: what moves no
    /// field but when it was read is neither written nor announced.
    pub(crate) fn record_pull_request_snapshot(
        &self,
        pull_request: &PullRequestRef,
        url: Option<&str>,
        snapshot: &PullRequestSnapshot,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let changed = state
            .sessions
            .iter()
            .filter_map(|(session_id, record)| {
                let links = &record.snapshot.linked_pull_requests;
                let at = links
                    .iter()
                    .position(|link| link.pull_request.same_as(pull_request))?;
                let held = &links[at];
                let moved = held
                    .snapshot
                    .as_ref()
                    .is_none_or(|held| held.differs_from(snapshot))
                    || url.is_some_and(|url| held.url.as_deref() != Some(url));
                moved.then(|| {
                    let mut links = links.clone();
                    links[at].snapshot = Some(snapshot.clone());
                    if let Some(url) = url {
                        links[at].url = Some(url.to_owned());
                    }
                    (*session_id, links)
                })
            })
            .collect::<Vec<_>>();
        for (session_id, links) in changed {
            if let Err(error) = state.change_pull_request_links(&self.storage, session_id, links) {
                tracing::warn!(%session_id, ?error, "a pull request's snapshot was not recorded");
            }
        }
        // One seen to have ended is told of now, rather than when it is next
        // looked at.
        if snapshot.state != crate::protocol::PullRequestState::Open && state.watches(pull_request)
        {
            state.tell_server_watcher(super::ServerWatchNotice::Read(pull_request.clone()));
        }
    }

    /// Every Session held here linking `pull_request`.
    pub(crate) fn sessions_linking_pull_request(
        &self,
        pull_request: &PullRequestRef,
    ) -> Vec<SessionId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut sessions = state
            .sessions
            .iter()
            .filter(|(_, record)| {
                record
                    .summary
                    .linked_pull_requests
                    .iter()
                    .any(|link| link.pull_request.same_as(pull_request))
            })
            .map(|(session_id, _)| *session_id)
            .collect::<Vec<_>>();
        sessions.sort_by_key(ToString::to_string);
        sessions
    }

    /// The summary `session_id` is listed by, whether or not its history is
    /// held.
    #[cfg(test)]
    pub(crate) fn session_summary(
        &self,
        session_id: SessionId,
    ) -> Option<crate::protocol::SessionSummary> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .map(|record| record.summary.clone())
    }

    /// Owes `session_id`'s Agent `context` at the head of its first Turn.
    pub(crate) fn owe_pull_request_context(
        &self,
        session_id: SessionId,
        context: crate::provider::PullRequestContext,
    ) {
        if let Some(record) = self
            .state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get_mut(&session_id)
        {
            record.owe_pull_request_context(context);
        }
    }
}

impl SessionStore {
    /// Tells every reader of the catalog which pull request a branch has now.
    pub(crate) fn publish_branch_pull_request(
        &self,
        status: crate::protocol::BranchPullRequestStatus,
    ) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .publish_catalog_change(SessionCatalogChange::BranchPullRequestChanged { status });
    }

    /// Where every Worktree whose branch may have moved is told from now on,
    /// in place of wherever it was told before.
    pub(crate) fn hear_checkout_moves(
        &self,
    ) -> tokio::sync::mpsc::UnboundedReceiver<super::CheckoutMove> {
        let (moves, heard) = tokio::sync::mpsc::unbounded_channel();
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .checkout_moves = Some(moves);
        heard
    }
}

impl super::SessionStoreState {
    /// Whether any Session watches `pull_request`.
    fn watches(&self, pull_request: &PullRequestRef) -> bool {
        self.sessions.values().any(|record| {
            record
                .server_watches
                .pull_requests
                .iter()
                .any(|held| held.active.is_some() && held.pull_request.same_as(pull_request))
        })
    }

    /// The pull requests `session_id` links, where it may link any.
    pub(super) fn linked_pull_requests(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        self.may_hold_links(session_id)
            .map_err(PullRequestLinkError::HoldsNone)?;
        Ok(self
            .sessions
            .get(&session_id)
            .map(|record| record.snapshot.linked_pull_requests.clone())
            .unwrap_or_default())
    }

    /// Has `session_id` link `links`, in place of what it linked, each
    /// saying what its Watch now does: committed as the Session's own change,
    /// saved with it and with their Watches, and announced to every reader
    /// listing it. Where the links say what they did already, whatever their
    /// Watches remember is saved alone. It is no use of the Session, whose
    /// history may be let go of however often its pull requests are read.
    pub(super) fn change_pull_request_links(
        &mut self,
        storage: &crate::storage::StorageSink,
        session_id: SessionId,
        mut links: Vec<SessionPullRequestLink>,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        // Asked first, so that what could never be stored moves nothing here.
        storage.running().map_err(|error| {
            tracing::warn!(%session_id, "pull request links could not be recorded: {error}");
            PullRequestLinkError::Storage
        })?;
        let now = self.next_timestamp();
        let record = self
            .sessions
            .get_mut(&session_id)
            .ok_or(PullRequestLinkError::HoldsNone(
                HoldsNoLinks::SessionNotFound,
            ))?;
        record.dress_links(&mut links, now);
        let watches = record.server_watches.clone();
        let used_at = record.used_at;
        if links == record.snapshot.linked_pull_requests {
            record.unsaved.note_links();
        } else {
            self.commit_links(
                storage,
                session_id,
                SessionChange::LinkedPullRequestsChanged {
                    linked_pull_requests: links.clone(),
                },
            )
            .map_err(|error| {
                tracing::warn!(%session_id, "pull request links could not be recorded: {error:#}");
                PullRequestLinkError::Storage
            })?;
        }
        // One whose history waits in storage owes no save to land them with.
        if self.is_deferred(session_id) {
            storage.save_links_and_watches(session_id, links.clone(), watches);
        }
        // What holds it Monitoring may have moved with nothing of its links to
        // show for it: the merge told of, say, of a Watch ended before.
        self.reconcile_liveness(storage, session_id);
        self.announce_subagent_tree(session_id);
        if let Some(record) = self.sessions.get_mut(&session_id) {
            record.used_at = used_at;
        }
        Ok(links)
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use super::*;

    /// A Session links so many and no more, and goes on taking up what is read
    /// of those it has.
    #[test]
    fn a_session_links_no_more_than_so_many() {
        let one = |number| SessionPullRequestLink {
            pull_request: PullRequestRef {
                forge: ForgeKind::GitHub,
                host: "github.com".to_owned(),
                repository: "acme/widget".to_owned(),
                number,
            },
            url: None,
            source: PullRequestLinkSource::Agent,
            linked_at: SessionTimestamp(0),
            snapshot: None,
            watch: None,
        };
        let most = u64::try_from(MOST_LINKS).unwrap();
        let full = (1..=most).fold(Vec::new(), |links, number| {
            with_link(links, one(number)).unwrap()
        });
        assert_eq!(
            with_link(full.clone(), one(most + 1)),
            Err(PullRequestLinkError::TooMany)
        );
        assert_eq!(with_link(full, one(1)).unwrap().len(), MOST_LINKS);
    }
    use crate::{
        protocol::{
            CreateSessionRequest, ExecutionDirectory, ForgeKind, InitialPrompt, IssueLinkRequest,
            IssueRef, IssueTrackerKind, PromptId, PullRequestChecksState, PullRequestLinkSource,
            PullRequestMergeability, PullRequestReviewDecision, PullRequestState,
            ResolvedWorkspace, SessionTimestamp,
        },
        provider::{
            IssueAccount, IssueContext, PullRequestContext, PullRequestDescription, Report,
        },
        sessions::{DeliveredTurnStatus, ProviderTurnOutcome, StoreOutcome},
        storage::{StorageRepository, StorageWriter},
    };

    fn link(
        repository: &str,
        number: u64,
        source: PullRequestLinkSource,
    ) -> SessionPullRequestLink {
        SessionPullRequestLink {
            pull_request: PullRequestRef {
                forge: ForgeKind::GitHub,
                host: "GitHub.com".into(),
                repository: repository.into(),
                number,
            },
            url: None,
            source,
            linked_at: SessionTimestamp(5),
            snapshot: None,
            watch: None,
        }
    }

    fn snapshot(title: &str, synced_at: u64) -> PullRequestSnapshot {
        PullRequestSnapshot {
            state: PullRequestState::Open,
            is_draft: false,
            title: title.into(),
            head_branch: "fix".into(),
            base_branch: "main".into(),
            author: Some("octo".into()),
            checks_state: PullRequestChecksState::Pending,
            review_decision: PullRequestReviewDecision::ReviewRequired,
            mergeability: PullRequestMergeability::Mergeable,
            additions: 3,
            deletions: 1,
            changed_files: 2,
            updated_at: SessionTimestamp(100),
            synced_at: SessionTimestamp(synced_at),
        }
    }

    #[test]
    fn a_pull_request_is_linked_once_whatever_its_case() {
        let links = beginning_links(
            &[
                link("Octo/Repo", 7, PullRequestLinkSource::Checkout),
                link("octo/repo", 7, PullRequestLinkSource::Manual),
                link("octo/repo", 8, PullRequestLinkSource::Manual),
                link("not-a-repository", 9, PullRequestLinkSource::Manual),
            ],
            SessionTimestamp(10),
        );
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].pull_request.repository, "octo/repo");
        assert_eq!(links[0].pull_request.host, "github.com");
        // The first link stands, from when it was first made.
        assert_eq!(links[0].source, PullRequestLinkSource::Checkout);
        assert_eq!(links[0].linked_at, SessionTimestamp(10));
        assert_eq!(links[1].pull_request.number, 8);
    }

    /// A store over storage in `data_dir`, as a Server starting there opens
    /// it, with its writer.
    async fn store(data_dir: &Path) -> (StorageRepository, StorageWriter, SessionStore) {
        let repository = StorageRepository::open(data_dir)
            .await
            .unwrap()
            .with_idle_flush_delay(Duration::from_millis(1));
        let restored = repository.load_sessions().await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository.clone());
        let store = SessionStore::new(restored, sink, Vec::new(), Default::default());
        (repository, writer, store)
    }

    fn begin(
        store: &SessionStore,
        directory: &Path,
        linked_pull_requests: Vec<SessionPullRequestLink>,
    ) -> SessionId {
        begin_from(store, directory, Vec::new(), linked_pull_requests)
    }

    fn begin_from(
        store: &SessionStore,
        directory: &Path,
        linked_issues: Vec<IssueLinkRequest>,
        linked_pull_requests: Vec<SessionPullRequestLink>,
    ) -> SessionId {
        let StoreOutcome::Created(snapshot) = store
            .create(CreateSessionRequest {
                linked_issues,
                linked_pull_requests,
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: directory.to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Work on PR #7: Fix it".to_owned(),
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
        snapshot.session.id
    }

    fn complete_first_turn(store: &SessionStore, session_id: SessionId) {
        let prompt = store.snapshot(session_id).unwrap().prompts[0].id;
        let delivered = store
            .deliver_prompt(session_id, prompt, None, DeliveredTurnStatus::Active)
            .unwrap()
            .unwrap();
        store
            .finish_provider_turn(
                session_id,
                delivered.turn_id,
                ProviderTurnOutcome::Completed {
                    trailing_output: Default::default(),
                },
            )
            .unwrap();
    }

    #[tokio::test]
    async fn links_outlive_a_move_and_a_restart_and_go_with_their_session() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let (_repository, writer, store) = store(data_dir.path()).await;
        let mut checked_out = link("Acme/Widget", 7, PullRequestLinkSource::Checkout);
        checked_out.snapshot = Some(snapshot("Fix it", 1));
        let session_id = begin(&store, origin.path(), vec![checked_out]);
        complete_first_turn(&store, session_id);
        let linked = store
            .link_pull_request(
                session_id,
                link("acme/widget", 9, PullRequestLinkSource::Agent),
            )
            .unwrap();
        assert_eq!(linked.len(), 2);
        let destination_path = crate::paths::canonical(destination.path()).unwrap();
        store
            .move_to(
                session_id,
                ResolvedWorkspace::directory(destination_path.clone()),
                Vec::new(),
            )
            .unwrap();
        let moved = store.session_summary(session_id).unwrap();
        assert_eq!(moved.session.execution_directory.path, destination_path);
        assert_eq!(moved.linked_pull_requests, linked);
        writer.shutdown().await.unwrap();
        drop(store);

        let (repository, writer, store) = self::store(data_dir.path()).await;
        assert_eq!(
            store
                .session_summary(session_id)
                .unwrap()
                .linked_pull_requests,
            linked
        );
        drop(store.hydrate(session_id).await.unwrap());
        assert_eq!(
            store.snapshot(session_id).unwrap().linked_pull_requests,
            linked
        );
        assert_eq!(
            repository.pull_request_links(session_id).await.unwrap(),
            linked
        );
        assert_eq!(
            store.sessions_linking_pull_request(
                &link("ACME/widget", 9, PullRequestLinkSource::Manual).pull_request
            ),
            [session_id]
        );
        store.delete(session_id).unwrap();
        writer.shutdown().await.unwrap();
        assert!(
            repository
                .pull_request_links(session_id)
                .await
                .unwrap()
                .is_empty()
        );
        drop(repository);
    }

    #[tokio::test]
    async fn a_snapshot_is_written_and_announced_only_where_it_says_something_new() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (_repository, writer, store) = store(data_dir.path()).await;
        let linked = link("acme/widget", 7, PullRequestLinkSource::Manual);
        let session_id = begin(&store, origin.path(), vec![linked.clone()]);
        let mut feed = store.subscribe(session_id).unwrap().updates;
        let changes =
            |feed: &mut tokio::sync::broadcast::Receiver<crate::protocol::SessionUpdate>| {
                let mut changes = Vec::new();
                while let Ok(update) = feed.try_recv() {
                    changes.extend(update.changes.into_iter().filter(|change| {
                        matches!(change, SessionChange::LinkedPullRequestsChanged { .. })
                    }));
                }
                changes
            };
        store.record_pull_request_snapshot(&linked.pull_request, None, &snapshot("Fix it", 1));
        assert_eq!(changes(&mut feed).len(), 1);
        // Read again, saying nothing new but when: neither written nor told.
        store.record_pull_request_snapshot(&linked.pull_request, None, &snapshot("Fix it", 2));
        assert!(changes(&mut feed).is_empty());
        store.record_pull_request_snapshot(
            &linked.pull_request,
            None,
            &snapshot("Fix it properly", 3),
        );
        let told = changes(&mut feed);
        assert_eq!(told.len(), 1);
        let SessionChange::LinkedPullRequestsChanged {
            linked_pull_requests,
        } = &told[0]
        else {
            unreachable!()
        };
        assert_eq!(
            linked_pull_requests[0].snapshot.as_ref().unwrap().title,
            "Fix it properly"
        );
        // A pull request no Session links moves nothing.
        store.record_pull_request_snapshot(
            &link("acme/widget", 8, PullRequestLinkSource::Manual).pull_request,
            None,
            &snapshot("Other", 4),
        );
        assert!(changes(&mut feed).is_empty());
        writer.shutdown().await.unwrap();
    }

    /// A pull request read while a Session's history waits in storage is
    /// kept on its link once the history is read in, and the history whole.
    #[tokio::test]
    async fn a_snapshot_read_while_a_history_waits_in_storage_stands_once_it_is_read_in() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let linked = link("acme/widget", 7, PullRequestLinkSource::Manual);
        let (_repository, writer, first) = store(data_dir.path()).await;
        let session_id = begin(&first, origin.path(), vec![linked.clone()]);
        complete_first_turn(&first, session_id);
        writer.shutdown().await.unwrap();
        drop(first);

        let (_repository, writer, second) = store(data_dir.path()).await;
        second.record_pull_request_snapshot(&linked.pull_request, None, &snapshot("First", 8));
        writer.shutdown().await.unwrap();
        drop(second);

        // Written though its history was never read in.
        let (_repository, writer, second) = store(data_dir.path()).await;
        let listed = second.session_summary(session_id).unwrap();
        let read = listed.linked_pull_requests[0].snapshot.as_ref().unwrap();
        assert_eq!(read.title, "First");
        second.record_pull_request_snapshot(&linked.pull_request, None, &snapshot("Anew", 9));
        drop(second.hydrate(session_id).await.unwrap());
        // A later change of the Session takes nothing of it back.
        second.set_title(session_id, "Renamed").unwrap();
        let held = second.snapshot(session_id).unwrap();
        assert_eq!((held.prompts.len(), held.turns.len()), (1, 1));
        let title = |links: &[SessionPullRequestLink]| {
            links[0].snapshot.as_ref().map(|read| read.title.clone())
        };
        assert_eq!(title(&held.linked_pull_requests).as_deref(), Some("Anew"));
        writer.shutdown().await.unwrap();
        drop(second);

        let (_repository, writer, third) = store(data_dir.path()).await;
        drop(third.hydrate(session_id).await.unwrap());
        let read = third.snapshot(session_id).unwrap();
        assert_eq!((read.prompts.len(), read.turns.len()), (1, 1));
        assert_eq!(read.title, "Renamed");
        assert_eq!(title(&read.linked_pull_requests).as_deref(), Some("Anew"));
        writer.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn a_session_is_linked_only_by_something_done() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (_repository, writer, store) = store(data_dir.path()).await;
        let session_id = begin(&store, origin.path(), Vec::new());
        // Seeing a branch's pull request, as every read of one does, links
        // nothing.
        store.record_pull_request_snapshot(
            &link("acme/widget", 7, PullRequestLinkSource::Manual).pull_request,
            None,
            &snapshot("Fix it", 1),
        );
        assert!(
            store
                .session_summary(session_id)
                .unwrap()
                .linked_pull_requests
                .is_empty()
        );
        assert_eq!(
            store.link_pull_request(session_id, link("bad", 7, PullRequestLinkSource::Manual)),
            Err(PullRequestLinkError::InvalidPullRequest)
        );
        assert_eq!(
            store.link_pull_request(
                SessionId::new(),
                link("a/b", 7, PullRequestLinkSource::Manual)
            ),
            Err(PullRequestLinkError::HoldsNone(
                HoldsNoLinks::SessionNotFound
            ))
        );
        let linked = store
            .link_pull_request(session_id, link("a/b", 7, PullRequestLinkSource::Manual))
            .unwrap();
        assert_eq!(linked.len(), 1);
        assert!(
            store
                .unlink_pull_request(
                    session_id,
                    &link("A/B", 7, PullRequestLinkSource::Manual).pull_request
                )
                .unwrap()
                .is_empty()
        );
        writer.shutdown().await.unwrap();
    }

    /// Owed until its first Turn begins, through a restart before it; then
    /// never again, and never a word of it in the Transcript.
    #[tokio::test]
    async fn the_first_turn_alone_carries_the_pull_request_it_was_begun_on() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let mut checked_out = link("acme/widget", 7, PullRequestLinkSource::Checkout);
        checked_out.snapshot = Some(snapshot("Fix it", 1));
        let context = PullRequestContext::of_link(
            &checked_out,
            Some(PullRequestDescription::of("It wobbled.", 11)),
            false,
        )
        .unwrap();
        let (_repository, writer, first) = store(data_dir.path()).await;
        let session_id = begin(&first, origin.path(), vec![checked_out]);
        first.owe_pull_request_context(session_id, context.clone());
        writer.shutdown().await.unwrap();
        drop(first);

        let (repository, writer, second) = store(data_dir.path()).await;
        drop(second.hydrate(session_id).await.unwrap());
        assert_eq!(
            second.take_turn_head(session_id),
            [Report::from(context.clone())]
        );
        // Its Provider never took it, so it waits for the Turn that does.
        second.hold_reports_again(session_id, vec![Report::from(context.clone())]);
        assert_eq!(second.take_turn_head(session_id), [Report::from(context)]);
        assert!(second.take_turn_head(session_id).is_empty());
        writer.shutdown().await.unwrap();
        let held = repository.session(session_id).await.unwrap().unwrap();
        assert_eq!(held.pull_request_context, None);
        assert_eq!(held.snapshot.prompts[0].text, "Work on PR #7: Fix it");
        assert!(held.snapshot.messages.is_empty());
    }

    /// A Session is stored with the links it was begun with or not at all:
    /// they land in the transaction that first writes it.
    #[tokio::test]
    async fn a_session_is_never_stored_without_the_links_it_was_begun_with() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (repository, writer, store) = store(data_dir.path()).await;
        let session_id = begin(
            &store,
            origin.path(),
            vec![link("acme/widget", 7, PullRequestLinkSource::Checkout)],
        );
        let stored = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(stored) = repository.session(session_id).await.unwrap() {
                    break stored;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the Session is stored");
        assert_eq!(stored.snapshot.linked_pull_requests.len(), 1);
        writer.shutdown().await.unwrap();
    }

    /// A Session's issues and pull requests are linked apart, though one save
    /// lands both: neither's change loses the other, and its first Turn is
    /// told of each.
    #[tokio::test]
    async fn issues_and_pull_requests_are_linked_and_told_of_side_by_side() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let issue = |key: &str| IssueRef {
            tracker: IssueTrackerKind::GitHub,
            host: "github.com".into(),
            site: String::new(),
            scope: "acme/widget".into(),
            key: key.into(),
            connection_id: None,
        };
        let mut checked_out = link("acme/widget", 7, PullRequestLinkSource::Checkout);
        checked_out.snapshot = Some(snapshot("Fix it", 1));
        let issues = IssueContext {
            issues: vec![IssueAccount {
                display_key: "#3".into(),
                title: "It wobbles".into(),
                url: String::new(),
                read: None,
            }],
            broker: false,
        };
        let pull_request = PullRequestContext::of_link(&checked_out, None, false).unwrap();
        let (_repository, writer, first) = store(data_dir.path()).await;
        let asked = IssueLinkRequest {
            issue: issue("3"),
            display_key: None,
            title: None,
            url: None,
        };
        let session_id = begin_from(
            &first,
            origin.path(),
            vec![asked],
            vec![checked_out.clone()],
        );
        first.owe_issue_context(session_id, issues.clone());
        first.owe_pull_request_context(session_id, pull_request.clone());
        writer.shutdown().await.unwrap();
        drop(first);

        let (_repository, writer, second) = store(data_dir.path()).await;
        drop(second.hydrate(session_id).await.unwrap());
        assert_eq!(
            second.take_turn_head(session_id),
            [Report::from(issues), Report::from(pull_request)]
        );
        let held = |store: &SessionStore| {
            let summary = store.session_summary(session_id).unwrap();
            let issues = summary.linked_issues.into_iter().map(|link| link.issue.key);
            let pull_requests = summary.linked_pull_requests.into_iter();
            (
                issues.collect::<Vec<_>>(),
                pull_requests
                    .map(|link| link.pull_request.number)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(held(&second), (vec!["3".to_owned()], vec![7]));
        second
            .unlink_pull_request(session_id, &checked_out.pull_request)
            .unwrap();
        writer.shutdown().await.unwrap();
        drop(second);

        let (_repository, writer, third) = store(data_dir.path()).await;
        assert_eq!(held(&third), (vec!["3".to_owned()], Vec::new()));
        drop(third.hydrate(session_id).await.unwrap());
        assert!(third.take_turn_head(session_id).is_empty());
        third
            .link_pull_request(
                session_id,
                link("acme/widget", 8, PullRequestLinkSource::Manual),
            )
            .unwrap();
        third.unlink_issue(session_id, &issue("3")).unwrap();
        writer.shutdown().await.unwrap();
        drop(third);

        let (_repository, writer, fourth) = store(data_dir.path()).await;
        assert_eq!(held(&fourth), (Vec::new(), vec![8]));
        writer.shutdown().await.unwrap();
    }

    #[test]
    fn a_session_begins_linked_by_its_checkout_or_by_a_person() {
        for (asked, recorded) in [
            (
                PullRequestLinkSource::Checkout,
                PullRequestLinkSource::Checkout,
            ),
            (PullRequestLinkSource::Manual, PullRequestLinkSource::Manual),
            (PullRequestLinkSource::Agent, PullRequestLinkSource::Manual),
            (
                PullRequestLinkSource::Created,
                PullRequestLinkSource::Manual,
            ),
            (
                PullRequestLinkSource::Unknown,
                PullRequestLinkSource::Manual,
            ),
        ] {
            let mut link = link("Acme/Widget", 7, asked);
            link.url = Some("https://elsewhere.example/phish".into());
            let begun = beginning_links(&[link], SessionTimestamp(1));
            assert_eq!(begun[0].source, recorded, "{asked:?}");
            assert_eq!(
                begun[0].url.as_deref(),
                Some("https://github.com/acme/widget/pull/7")
            );
        }
    }
}

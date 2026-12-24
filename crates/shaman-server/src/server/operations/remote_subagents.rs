//! Driving the brokered Subagents this Server's Sessions spawn on paired
//! Remotes (ADR-0095): spawning each over the Remote's Pairing routes,
//! sending it more work, stopping it, and following it on its
//! `brokered-events` stream while anything is owed of it or a Client watches
//! the tree it stands in, telling the Session store all it hears.
//!
//! Every request is this Server's own, made as the Peer the Remote knows it
//! as; the Remote never asks anything of this Server (ADR-0017). A spawn and
//! a Delegation each name themselves ahead of asking — the Subagent's
//! Session, the Delegation's act — so a request whose answer was lost is
//! asked again a few times, and the Remote answers a retry as it answered
//! the first. A spawn whose answer never came back is refused to the Agent
//! that asked, and its Subagent — which the Remote may have made all the
//! same — is owed a deletion there, asked again each retry interval until
//! the Remote answers it or its Pairing ends. So is the Subagent of a Session
//! deleted here while its Remote does not answer. A stop an interrupt here
//! could not carry to a Remote is owed it likewise, until this Server
//! restarts or the Pairing ends; so is the stop a restart owes the Remote of
//! each Subagent whose stretch it failed, until that Remote answers it or
//! the Pairing ends, however often this Server restarts meanwhile.
//!
//! A followed Subagent's stream is opened past the last event taken up from
//! it, so nothing it kept is heard twice or missed, and opened again
//! whenever it ends or its Remote does not answer — at once after a stream
//! that was heard, and otherwise after a wait that doubles up to a cap.
//! Meanwhile the Subagent reads as not answering. A Remote that refuses this
//! Server's key, or holds the Subagent no longer, is tried no more: the
//! Subagent ends here, as one whose Pairing ended here does. Each time the
//! stream opens, and each time the posture the Subagent inherits changes
//! here, that posture is told its Remote where it was told another.
//!
//! What is held of each Subagent is recorded by one writer, which records
//! each as the store holds it when it writes, so no write lands out of turn:
//! at once for what a restart must find, and otherwise a little later,
//! however many events came meanwhile.
//!
//! Nothing here asks a Remote of a Subagent recorded before this Server
//! started until every one is taken up again; until then, the Broker's Tools
//! that reach one wait.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::http::Method;
use futures_util::{StreamExt, future::join_all};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};

use super::{
    OriginRefusal, Refusal, RemoteActRefusal, RemoteReach, SessionOperations,
    origins::SESSIONS_PATH,
};
use crate::protocol::{
    ActId, BROKERED_DELEGATIONS_PATH, BROKERED_EVENTS_PATH, BROKERED_READING_PATH,
    BROKERED_SUBAGENT_EVENT, BROKERED_SUBAGENT_SNAPSHOT_EVENT, BROKERED_SUBAGENTS_PATH,
    BrokeredDelegationDelivery, BrokeredDelegationOutcome, BrokeredEventsQuery,
    BrokeredSubagentEvent, BrokeredSubagentReading, BrokeredSubagentSnapshotEvent, PeerCapability,
    REMOTE_PARENT_POSTURE_PATH, SendBrokeredDelegationRequest, SendBrokeredDelegationResponse,
    SequencedBrokeredEvent, SessionErrorCode, SessionId, SessionTimestamp,
    SpawnBrokeredSubagentRequest, SpawnBrokeredSubagentResponse, UpdateRemoteParentPostureRequest,
};
use crate::sessions::{
    BrokeredReadError, BrokeredSpawnCap, BrokeredSpawnError, Heard, Persist, RemoteDeletions,
    RemoteEnding, RemoteSpawned, RemoteSubagentReading, RemoteTarget,
};
use crate::storage::{RemoteSubagentRow, StorageRepository};

/// How this Server drives the brokered Subagents it spawns on Remotes: how
/// many times a spawn or a Delegation whose answer was lost is asked, and
/// how long apart; how long a followed Subagent's Remote that does not
/// answer is first waited on before it is tried again, and the most that
/// wait doubles to; how often a deletion or stop owed one is asked again;
/// how long a followed stream may say nothing before it is held as not
/// answering; and how long what was heard of a Subagent may wait to be
/// recorded.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RemoteSubagentTimings {
    pub(crate) attempts: u32,
    pub(crate) attempt_interval: Duration,
    pub(crate) retry: Duration,
    pub(crate) retry_max: Duration,
    pub(crate) silence_limit: Duration,
    pub(crate) write_delay: Duration,
}

/// The brokered Subagents this Server drives on Remotes: which are followed
/// now, which are owed a deletion there, and where each is recorded.
#[derive(Clone)]
pub(crate) struct RemoteSubagents {
    repository: StorageRepository,
    timings: RemoteSubagentTimings,
    /// The task following each Subagent followed now.
    followers: Arc<Mutex<HashMap<SessionId, JoinHandle<()>>>>,
    /// The Subagents owed a deletion on their Remotes, by their Sessions.
    orphans: Arc<Mutex<HashMap<SessionId, RemoteSubagentRow>>>,
    /// Where each change to what is held of a Subagent is told the writer.
    writes: mpsc::UnboundedSender<Written>,
    /// What the writer reads them from, until it begins.
    unwritten: Arc<Mutex<Option<mpsc::UnboundedReceiver<Written>>>>,
    /// Whether the Subagents recorded before this Server started have been
    /// taken up.
    taken_up: watch::Sender<bool>,
    /// Whether the deletions and stops owed are being asked now.
    asking_owed: Arc<AtomicBool>,
    /// Whether this Server is stopping, which ends every follower and
    /// begins none.
    stopping: watch::Sender<bool>,
}

impl RemoteSubagents {
    pub(crate) fn new(repository: StorageRepository, timings: RemoteSubagentTimings) -> Self {
        let (writes, unwritten) = mpsc::unbounded_channel();
        Self {
            repository,
            timings,
            followers: Arc::default(),
            orphans: Arc::default(),
            writes,
            unwritten: Arc::new(Mutex::new(Some(unwritten))),
            taken_up: watch::channel(false).0,
            asking_owed: Arc::default(),
            stopping: watch::channel(false).0,
        }
    }

    /// Tells the writer that what is held of `subagent` changed, to be
    /// recorded as `persist` says.
    fn write(&self, subagent: SessionId, persist: Persist) {
        if self.writes.send((subagent, persist)).is_err() {
            tracing::warn!(
                session_id = %subagent,
                "what is held of a remote brokered subagent changed once this Server had written \
                 what it holds of them, and is not recorded"
            );
        }
    }

    fn orphans(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, RemoteSubagentRow>> {
        self.orphans
            .lock()
            .expect("remote orphans lock is not poisoned")
    }

    fn followers(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, JoinHandle<()>>> {
        self.followers
            .lock()
            .expect("followed remote subagents lock is not poisoned")
    }

    /// Stops following every Subagent, answering once nobody follows any.
    async fn stop_following_all(&self) {
        let followers = std::mem::take(&mut *self.followers());
        for follower in followers.values() {
            follower.abort();
        }
        join_all(followers.into_values()).await;
    }

    /// Stops following each of `subagents`.
    fn stop_following(&self, subagents: &[SessionId]) {
        let mut followers = self.followers();
        for subagent in subagents {
            if let Some(follower) = followers.remove(subagent) {
                follower.abort();
            }
        }
    }
}

/// What drives the brokered Subagents of a Server on Remotes, and what records
/// them.
#[must_use = "what is yet to be written is lost where it is not finished"]
pub(crate) struct DrivenRemoteSubagents {
    /// Follows them, and has let go of every one it followed as it ends.
    driving: JoinHandle<()>,
    finish: oneshot::Sender<()>,
    writing: JoinHandle<()>,
}

impl DrivenRemoteSubagents {
    /// Waits, for no longer than `within`, until none is followed and then
    /// until everything told of them is written, the Server having told what
    /// drives them to stop. What drives them has half of that: however it goes
    /// on, what was told is written.
    pub(crate) async fn finish(self, within: Duration) {
        let until = tokio::time::Instant::now() + within;
        match tokio::time::timeout(within / 2, self.driving).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::error!(
                "what followed the Subagents on Remotes had ended before the server stopped; what \
                 they said since may not be recorded: {error}"
            ),
            Err(_) => tracing::warn!(
                "the Subagents on Remotes were still followed as the server stopped; what is \
                 heard of them from here is not recorded"
            ),
        }
        let _ = self.finish.send(());
        match tokio::time::timeout_at(until, self.writing).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!("remote brokered subagents may be left unrecorded: {error}");
            }
            Err(_) => tracing::warn!(
                "what is held of the Subagents on Remotes was still being written as the server \
                 stopped; one spawned just before may be lost track of"
            ),
        }
    }
}

/// A Subagent whose record changed, and how soon it is to be written.
type Written = (SessionId, Persist);

/// What spawning a brokered Subagent on a Remote came to, refused.
#[derive(Debug)]
pub(crate) enum RemoteSpawnRefusal {
    /// The Session calling is not held here.
    CallerNotFound,
    /// The spawn would pass one of this Server's caps.
    Capped(BrokeredSpawnCap),
    /// The Remote could not be asked, or did not answer: where it may have
    /// spawned the Subagent all the same, that Subagent is owed a deletion.
    Origin(OriginRefusal),
    /// The Remote refused it, in its own words.
    Refused(String),
    /// What it spawned could not be recorded here.
    Storage(String),
}

/// A brokered Subagent a Remote spawned, as the Agent asking is answered.
#[derive(Debug)]
pub(crate) struct RemoteSpawnAnswer {
    pub(crate) session_id: SessionId,
    pub(crate) response: SpawnBrokeredSubagentResponse,
}

/// What a spawn on a Remote asks for, beside where.
pub(crate) struct RemoteSpawnAsk {
    pub(crate) selection: crate::protocol::AgentSelection,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) delegation: String,
    pub(crate) directory: String,
    pub(crate) worktree: Option<String>,
}

/// What sending a remote brokered Subagent more work came to, refused.
#[derive(Debug)]
pub(crate) enum RemoteSendRefusal {
    Capped(BrokeredSpawnCap),
    /// The Remote could not be asked, or did not answer.
    Origin(OriginRefusal),
    /// The Remote refused it, in its own words.
    Refused(String),
}

/// The slot a spawn on a Remote holds under the concurrency cap, let go of
/// as the spawn ends: the Subagent's own once it stands, and otherwise free.
struct ReservedSpawn<'a> {
    sessions: &'a crate::sessions::SessionStore,
    session_id: SessionId,
}

impl Drop for ReservedSpawn<'_> {
    fn drop(&mut self) {
        self.sessions.release_remote_spawn(self.session_id);
    }
}

/// How stopping a remote brokered Subagent went.
#[derive(Debug)]
pub(crate) enum RemoteStopOutcome {
    Stopped,
    NothingRunning,
}

impl SessionOperations {
    /// Takes up the brokered Subagents this Server's Sessions spawned on
    /// Remotes before it started, and drives them from here until
    /// `shutdown`: recording what is held of each, following each wanted
    /// followed, asking each Remote owed a deletion or a stop again each
    /// retry interval, and letting go of each whose Pairing ends. Each
    /// follower stops as `shutdown` does. Answers with what does so, which is
    /// to be finished once nothing else tells of them, and before the Server
    /// has stopped.
    pub(crate) fn drive_remote_subagents(
        &self,
        mut shutdown: watch::Receiver<bool>,
    ) -> DrivenRemoteSubagents {
        let (notices, mut wanted) = mpsc::unbounded_channel();
        self.sessions.announce_remote_follows_to(notices);
        let unwritten = self
            .remote_subagents
            .unwritten
            .lock()
            .expect("remote subagent writer lock is not poisoned")
            .take()
            .expect("a Server's remote Subagents are driven once");
        let (finish, finishing) = oneshot::channel();
        let writing = tokio::spawn(self.clone().write_remote_subagents(unwritten, finishing));
        let operations = self.clone();
        let driving = tokio::spawn(async move {
            operations.take_up_recorded_remote_subagents().await;
            let mut pairings = operations.remotes.pairing_changes();
            let mut retry = tokio::time::interval(operations.remote_subagents.timings.retry);
            retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            operations.reconcile_remote_pairings();
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => break,
                    Some(subagent) = wanted.recv() => operations.follow_remote_subagent(subagent),
                    changed = pairings.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        operations.reconcile_remote_pairings();
                    }
                    _ = retry.tick() => operations.ask_owed_remotes(),
                }
            }
            operations.remote_subagents.stopping.send_replace(true);
            operations.remote_subagents.stop_following_all().await;
        });
        DrivenRemoteSubagents {
            driving,
            finish,
            writing,
        }
    }

    /// Records each Subagent told changed as the store — or, for one owed a
    /// deletion, the orphans held here — holds it when it is written, and
    /// forgets one held by neither: at once where told so, and otherwise
    /// once the write delay has passed since the first change unwritten.
    /// Asked to finish, or let go of by the Server, it writes every one still
    /// unwritten, those told it meanwhile included.
    async fn write_remote_subagents(
        self,
        mut told: mpsc::UnboundedReceiver<Written>,
        mut finishing: oneshot::Receiver<()>,
    ) {
        let mut unwritten = HashSet::new();
        let mut due: Option<tokio::time::Instant> = None;
        loop {
            let deadline = async {
                match due {
                    Some(due) => tokio::time::sleep_until(due).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                _ = &mut finishing => loop {
                    while let Ok((subagent, _)) = told.try_recv() {
                        unwritten.insert(subagent);
                    }
                    if unwritten.is_empty() {
                        return;
                    }
                    self.write_unwritten(&mut unwritten).await;
                },
                next = told.recv() => {
                    let Some((subagent, persist)) = next else {
                        self.write_unwritten(&mut unwritten).await;
                        return;
                    };
                    unwritten.insert(subagent);
                    if persist == Persist::Now {
                        self.write_unwritten(&mut unwritten).await;
                        due = None;
                    } else if due.is_none() {
                        due = Some(
                            tokio::time::Instant::now()
                                + self.remote_subagents.timings.write_delay,
                        );
                    }
                }
                () = deadline => {
                    self.write_unwritten(&mut unwritten).await;
                    due = None;
                }
            }
        }
    }

    /// Writes each of `unwritten` as it is held now.
    async fn write_unwritten(&self, unwritten: &mut HashSet<SessionId>) {
        let repository = &self.remote_subagents.repository;
        for subagent in unwritten.drain() {
            let held = self
                .sessions
                .remote_link_row(subagent)
                .or_else(|| self.remote_subagents.orphans().get(&subagent).cloned());
            let written = match held {
                Some(row) => repository.record_remote_subagent(row).await,
                None => repository.forget_remote_subagent(subagent).await,
            };
            if let Err(error) = written {
                tracing::warn!(
                    session_id = %subagent,
                    "a remote brokered subagent could not be recorded: {error}"
                );
            }
        }
    }

    /// Takes up the brokered Subagents recorded before this Server started,
    /// as [`crate::sessions::SessionStore::take_up_remote_subagents`] does,
    /// following each wanted followed — each whose Remote a restart owes a
    /// stop among them, so it is told the stop once it answers; then lets
    /// the Broker's Tools reach them.
    async fn take_up_recorded_remote_subagents(&self) {
        let driven = &self.remote_subagents;
        match driven.repository.remote_subagents().await {
            Ok(rows) => {
                let taken = self.sessions.take_up_remote_subagents(rows);
                driven
                    .orphans()
                    .extend(taken.orphans.into_iter().map(|row| (row.session_id, row)));
                for subagent in taken.rerecorded {
                    driven.write(subagent, Persist::Now);
                }
                for subagent in taken.to_follow {
                    self.follow_remote_subagent(subagent);
                }
            }
            Err(error) => {
                tracing::warn!("the remote brokered subagents recorded could not be read: {error}");
            }
        }
        driven.taken_up.send_replace(true);
    }

    /// Waits until the brokered Subagents recorded before this Server
    /// started are taken up again, so none reads as unknown meanwhile.
    pub(crate) async fn remote_subagents_taken_up(&self) {
        let mut taken_up = self.remote_subagents.taken_up.subscribe();
        let _ = taken_up.wait_for(|taken_up| *taken_up).await;
    }

    /// The remote brokered Subagent `subagent`, where the Agent of `caller`
    /// may reach it, once those recorded before this Server started are
    /// taken up; `None` where it names none.
    pub(crate) async fn remote_subagent(
        &self,
        caller: SessionId,
        subagent: SessionId,
    ) -> Option<Result<RemoteTarget, BrokeredReadError>> {
        self.remote_subagents_taken_up().await;
        self.sessions.remote_subagent(caller, subagent)
    }

    /// Whether the Session `session_id` of the Remote paired as `origin` now
    /// stands in the tree the Agent of `caller` heads there: a Subagent spawned
    /// there from its own tree, or a Session beneath one. Told by what this
    /// Server holds of what it spawned, asking the Remote nothing, and by the
    /// key the Remote is paired with: neither a Session some other work there
    /// is, nor another Server paired by that name since, is taken for one.
    pub(crate) async fn stands_in_own_remote_tree(
        &self,
        caller: SessionId,
        origin: &str,
        session_id: SessionId,
    ) -> bool {
        self.remote_subagents_taken_up().await;
        self.remotes.named(origin).is_ok_and(|remote| {
            self.sessions
                .stands_in_own_remote_tree(caller, &remote.fingerprint, session_id)
        })
    }

    /// Spawns a brokered Subagent for the Agent of `caller` on the Remote
    /// `origin`, as `ask` asks, beneath `caller`: the Subagent's Session
    /// named here first, so a spawn whose answer was lost is asked again as
    /// itself. Once the Remote answers, the Subagent stands beneath `caller`
    /// and is followed.
    pub(crate) async fn spawn_remote_subagent(
        &self,
        caller: SessionId,
        origin: &str,
        ask: RemoteSpawnAsk,
    ) -> Result<RemoteSpawnAnswer, RemoteSpawnRefusal> {
        let paired = self
            .remotes
            .pairing(origin)
            .map_err(RemoteSpawnRefusal::Origin)?;
        let session_id = SessionId::new();
        let terms = self
            .sessions
            .remote_spawn_terms(caller, session_id)
            .map_err(|refusal| match refusal {
                BrokeredSpawnError::CallerNotFound => RemoteSpawnRefusal::CallerNotFound,
                BrokeredSpawnError::Capped(cap) => RemoteSpawnRefusal::Capped(cap),
                BrokeredSpawnError::Storage(error) => RemoteSpawnRefusal::Storage(error),
            })?;
        // Its slot under the concurrency cap is let go of however the spawn
        // ends short of standing, its asking abandoned included.
        let _reserved = ReservedSpawn {
            sessions: &self.sessions,
            session_id,
        };
        let orphan = RemoteSubagentRow {
            session_id,
            parent_session_id: caller,
            remote_name: origin.to_owned(),
            fingerprint: paired.remote.fingerprint.clone(),
            spawn_order: 0,
            cached_meta_json: "{}".to_owned(),
            last_seq: 0,
            pending_delete: true,
            pending_stop: false,
            created_at: SessionTimestamp::now(),
        };
        let provider = ask.selection.provider.clone();
        let request = SpawnBrokeredSubagentRequest {
            session_id,
            parent_session_id: caller,
            root_session_id: terms.root_session_id,
            delegator_name: terms.delegator_name,
            ancestor_depth: terms.ancestor_depth,
            origin_max_depth: terms.max_depth,
            origin_max_concurrent: terms.max_concurrent,
            selection: ask.selection,
            name: ask.name.clone(),
            description: ask.description.clone(),
            delegation: ask.delegation,
            directory: ask.directory,
            worktree: ask.worktree.clone(),
            spawner_posture: terms.inherited.posture.clone(),
            spawner_forge: terms.inherited.forge.clone(),
        };
        // Making a Worktree there takes as long as it takes here.
        let reach = if ask.worktree.is_some() {
            self.remotes.making_a_worktree()
        } else {
            self.remotes.clone()
        };
        let response = match self
            .ask_again_while_unanswered::<SpawnBrokeredSubagentResponse>(
                &reach,
                origin,
                Method::POST,
                BROKERED_SUBAGENTS_PATH,
                &request,
            )
            .await
        {
            Ok(response) => response,
            Err(RemoteActRefusal::Refused { remote, reason, .. }) => {
                return Err(RemoteSpawnRefusal::Refused(said(&remote, reason)));
            }
            Err(RemoteActRefusal::Origin(refusal)) => {
                // The Remote may have made it before its answer was lost,
                // so it is owed a deletion there.
                self.owe_remote_deletion(orphan);
                return Err(RemoteSpawnRefusal::Origin(refusal));
            }
        };
        if let Err(error) = self.sessions.stand_remote_subagent(
            caller,
            RemoteSpawned {
                session_id,
                turn_id: response.turn_id,
                remote_name: origin.to_owned(),
                fingerprint: paired.remote.fingerprint.clone(),
                name: ask.name,
                description: ask.description,
                provider,
                workspace_path: response.workspace_path.clone(),
                workspace_icon: response.workspace_icon.clone(),
                inherited: terms.inherited,
            },
        ) {
            // A Subagent no row stands for works where no one here could
            // reach it, so it goes.
            self.owe_remote_deletion(orphan);
            return Err(RemoteSpawnRefusal::Storage(error.to_string()));
        }
        self.remote_subagents.write(session_id, Persist::Now);
        self.follow_remote_subagent(session_id);
        Ok(RemoteSpawnAnswer {
            session_id,
            response,
        })
    }

    /// What the Remote `name` answers `method` of `path` with `body`,
    /// decoded as `T`, asked again — after the attempt interval, up to the
    /// attempts allowed — while it does not answer, since what is asked
    /// names itself and is done there once however often it is asked. Where
    /// none is answered, the refusal is of the last ask that may have been
    /// carried there: one after it that never was says nothing of what that
    /// one did.
    async fn ask_again_while_unanswered<T: DeserializeOwned>(
        &self,
        reach: &RemoteReach,
        name: &str,
        method: Method,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, RemoteActRefusal> {
        let timings = self.remote_subagents.timings;
        let mut attempt = 0;
        let mut may_have_acted = None;
        loop {
            attempt += 1;
            let refusal = match reach
                .ask_as_peer(name, method.clone(), path, Some(body))
                .await
                .and_then(|exchanged| exchanged.read::<T>())
            {
                Err(RemoteActRefusal::Origin(refusal)) => refusal,
                answered => return answered,
            };
            if attempt >= timings.attempts.max(1) {
                let told = if refusal.may_have_acted() {
                    refusal
                } else {
                    may_have_acted.unwrap_or(refusal)
                };
                return Err(RemoteActRefusal::Origin(told));
            }
            tracing::debug!(
                "{method} {path} on the remote {name} went unanswered, and is asked again: \
                 {refusal:?}"
            );
            if refusal.may_have_acted() {
                may_have_acted = Some(refusal);
            }
            tokio::time::sleep(timings.attempt_interval).await;
        }
    }

    /// How the remote brokered Subagent `subagent` stands, for the Agent of
    /// `caller`: as its Remote says now, or — where it does not answer — as
    /// it last said. `None` where `subagent` names no remote brokered
    /// Subagent at all.
    pub(crate) async fn read_remote_subagent(
        &self,
        caller: SessionId,
        subagent: SessionId,
    ) -> Option<Result<RemoteSubagentReading, BrokeredReadError>> {
        let target = match self.remote_subagent(caller, subagent).await? {
            Ok(target) => target,
            Err(error) => return Some(Err(error)),
        };
        // A Remote known not to answer is read as it last stood, without
        // waiting on it again.
        let unanswered = self
            .sessions
            .remote_subagent_reading(subagent)
            .is_some_and(|reading| reading.unanswered);
        if !unanswered {
            self.read_afresh(&target).await;
        }
        self.sessions.remote_subagent_reading(subagent).map(Ok)
    }

    /// Reads how `target` stands from its Remote, taking up what it answers.
    async fn read_afresh(&self, target: &RemoteTarget) {
        let subagent = target.session_id;
        let asked = self.sessions.remote_reading_asked(subagent);
        let path = BROKERED_READING_PATH.replace("{session_id}", &subagent.to_string());
        if let Ok(read) = self
            .remotes
            .get::<BrokeredSubagentReading>(&target.remote_name, &path)
            .await
            && let Some(persist) = self.sessions.take_up_remote_reading(subagent, asked, read)
        {
            self.remote_subagents.write(subagent, persist);
        }
    }

    /// Sends the remote brokered Subagent `target` more work for the Agent
    /// of `caller`, as `delivery` says it is to reach it: the Delegation
    /// named here first, so one whose answer was lost is asked again as
    /// itself and delivered once. What the Remote answers stands a row for a
    /// stretch it began, or holds one queued behind its work to stand once
    /// that begins there, described as `description`.
    pub(crate) async fn send_to_remote_subagent(
        &self,
        caller: SessionId,
        target: &RemoteTarget,
        message: &str,
        description: String,
        delivery: BrokeredDelegationDelivery,
        seconds: Option<u64>,
    ) -> Result<BrokeredDelegationOutcome, RemoteSendRefusal> {
        let subagent = target.session_id;
        let (max_concurrent, inherited) = self
            .sessions
            .remote_delegation_terms(caller, subagent)
            .map_err(RemoteSendRefusal::Capped)?;
        let act = ActId::new();
        let request = SendBrokeredDelegationRequest {
            act_id: act,
            delegator_session_id: caller,
            delegator_name: self.sessions.delegator_name(caller),
            message: message.to_owned(),
            origin_max_concurrent: max_concurrent,
            delivery,
            spawner_posture: inherited.posture.clone(),
            spawner_forge: inherited.forge.clone(),
        };
        let path = BROKERED_DELEGATIONS_PATH.replace("{session_id}", &subagent.to_string());
        let answer = self
            .ask_again_while_unanswered::<SendBrokeredDelegationResponse>(
                &self.remotes,
                &target.remote_name,
                Method::POST,
                &path,
                &request,
            )
            .await
            .map_err(|refusal| match refusal {
                RemoteActRefusal::Refused { remote, reason, .. } => {
                    RemoteSendRefusal::Refused(said(&remote, reason))
                }
                RemoteActRefusal::Origin(refusal) => RemoteSendRefusal::Origin(refusal),
            })?;
        if let Some(persist) = self.sessions.remote_inheritance_told(subagent, inherited) {
            self.remote_subagents.write(subagent, persist);
        }
        match (answer.delivered, answer.turn_id) {
            (BrokeredDelegationOutcome::Resumed, Some(turn_id)) => {
                self.sessions.configure_interval(caller, subagent, seconds);
                if let Err(error) =
                    self.sessions
                        .open_remote_resume(caller, subagent, turn_id, description)
                {
                    tracing::warn!(
                        session_id = %subagent,
                        "a remote subagent's resumed stretch stands no row here: {error}"
                    );
                }
            }
            (BrokeredDelegationOutcome::Queued, _) => {
                self.sessions
                    .queue_remote_delegation(caller, subagent, act, description, seconds);
            }
            _ => {
                if let Some(seconds) = seconds {
                    self.sessions.adjust_interval(caller, subagent, seconds);
                }
                self.sessions.remote_delegated(caller, subagent);
            }
        }
        self.remote_subagents.write(subagent, Persist::Now);
        self.follow_remote_subagent(subagent);
        Ok(answer.delivered)
    }

    /// Stops the remote brokered Subagent `target` for the Agent above it
    /// that asked, as any Client of its Remote stops it there, dropping what
    /// was queued behind its work.
    pub(crate) async fn stop_remote_subagent(
        &self,
        target: &RemoteTarget,
    ) -> Result<RemoteStopOutcome, RemoteActRefusal> {
        let outcome = match self.interrupt_on_remote(target).await {
            Ok(()) => RemoteStopOutcome::Stopped,
            Err(RemoteActRefusal::Refused {
                code: Some(SessionErrorCode::NothingToInterrupt),
                ..
            }) => RemoteStopOutcome::NothingRunning,
            Err(refusal) => return Err(refusal),
        };
        self.sessions.remote_subagent_stopped(target.session_id);
        Ok(outcome)
    }

    /// Stops every remote brokered Subagent beneath `session_id`, which an
    /// interrupt of it stops: each is let go of here at once, its open rows
    /// settling as interrupted, and its Remote is asked to stop it beside
    /// this, each at once; one that cannot be asked is owed the stop until
    /// it answers. Answers whether any was.
    pub(crate) fn interrupt_remote_beneath(&self, session_id: SessionId) -> bool {
        let stopped = self.sessions.interrupt_remote_beneath(session_id);
        if stopped.is_empty() {
            return false;
        }
        for target in &stopped {
            self.remote_subagents.write(target.session_id, Persist::Now);
        }
        let operations = self.clone();
        tokio::spawn(async move {
            join_all(stopped.iter().map(|target| operations.stop_or_owe(target))).await;
        });
        true
    }

    /// Asks the Remote of `target` to stop it; one that cannot be asked is
    /// owed the stop, and followed so it is told once it answers.
    async fn stop_or_owe(&self, target: &RemoteTarget) {
        if let Err(RemoteActRefusal::Origin(refusal)) = self.interrupt_on_remote(target).await {
            tracing::debug!(
                session_id = %target.session_id,
                "a remote subagent an interrupt stopped is owed the stop: {refusal:?}"
            );
            if let Some(persist) = self.sessions.remote_stop_owed(target.session_id) {
                self.remote_subagents.write(target.session_id, persist);
            }
            self.follow_remote_subagent(target.session_id);
        }
    }

    /// Deletes on its Remote each brokered Subagent a deletion here took
    /// with it, following it no more; one whose Remote does not answer is
    /// owed the deletion until it does.
    pub(crate) async fn delete_remote_subagents(&self, deletions: RemoteDeletions) {
        let deleted = deletions
            .iter()
            .map(|row| row.session_id)
            .collect::<Vec<_>>();
        self.remote_subagents.stop_following(&deleted);
        for row in &deletions {
            self.owe_remote_deletion(row.clone());
        }
        join_all(deletions.iter().map(|row| self.delete_owed(row))).await;
    }

    /// Asks the Remote of `row` to delete its Subagent, letting go of the
    /// deletion owed once it holds it no longer.
    async fn delete_owed(&self, row: &RemoteSubagentRow) {
        let path = format!("{SESSIONS_PATH}/{}", row.session_id);
        let deleted = match self
            .remotes
            .ask_as_peer(
                &row.remote_name,
                Method::DELETE,
                &path,
                None::<&serde_json::Value>,
            )
            .await
        {
            Ok(_) => true,
            // Refused, it is gone all the same where no Agent here may act
            // there, as the Remote let go of it then.
            Err(refusal) => {
                refusal.is_session_not_found()
                    || (refusal.lacks_capability()
                        && !self
                            .remotes
                            .lets(&row.remote_name, PeerCapability::AgentsRemote))
            }
        };
        if deleted {
            self.remote_subagents.orphans().remove(&row.session_id);
            self.remote_subagents.write(row.session_id, Persist::Now);
        }
    }

    /// Asks the Remote of `target` to stop it.
    async fn interrupt_on_remote(&self, target: &RemoteTarget) -> Result<(), RemoteActRefusal> {
        let path = format!("{SESSIONS_PATH}/{}/interrupt", target.session_id);
        self.remotes
            .ask_as_peer(
                &target.remote_name,
                Method::POST,
                &path,
                None::<&serde_json::Value>,
            )
            .await
            .map(|_| ())
    }

    /// Records `row` as owed a deletion on its Remote, and holds it to ask
    /// again.
    fn owe_remote_deletion(&self, mut row: RemoteSubagentRow) {
        row.pending_delete = true;
        let session_id = row.session_id;
        self.remote_subagents.orphans().insert(session_id, row);
        self.remote_subagents.write(session_id, Persist::Now);
    }

    /// Asks again, beside whatever else goes on, each Remote owed a deletion
    /// or a stop, every one at once — unless the last asking still goes on.
    fn ask_owed_remotes(&self) {
        if self
            .remote_subagents
            .asking_owed
            .swap(true, Ordering::AcqRel)
        {
            return;
        }
        let operations = self.clone();
        tokio::spawn(async move {
            let orphans = operations
                .remote_subagents
                .orphans()
                .values()
                // A Remote that lets this Server change no Session there is
                // asked once it does.
                .filter(|row| {
                    let lets = |capability| operations.remotes.lets(&row.remote_name, capability);
                    lets(PeerCapability::SessionsOperate) || !lets(PeerCapability::AgentsRemote)
                })
                .cloned()
                .collect::<Vec<_>>();
            let stops = operations.sessions.remote_stops_owed();
            tokio::join!(
                join_all(orphans.iter().map(|row| operations.delete_owed(row))),
                join_all(
                    stops
                        .iter()
                        .map(|target| operations.deliver_owed_stop(target))
                ),
            );
            operations
                .remote_subagents
                .asking_owed
                .store(false, Ordering::Release);
        });
    }

    /// Carries the stop owed the Remote of `target` there, letting go of it
    /// once the Remote has answered it, whatever it answered.
    async fn deliver_owed_stop(&self, target: &RemoteTarget) {
        if !self.sessions.remote_stop_is_owed(target.session_id) {
            return;
        }
        let answered = !matches!(
            self.interrupt_on_remote(target).await,
            Err(RemoteActRefusal::Origin(_))
        );
        if answered && let Some(persist) = self.sessions.remote_stop_delivered(target.session_id) {
            self.remote_subagents.write(target.session_id, persist);
        }
    }

    /// Lets go of every remote brokered Subagent, and every deletion owed
    /// one, whose Remote is paired no longer by the key it was spawned under:
    /// each ends as its Pairing did. One whose Remote was renamed is driven
    /// under its new name.
    fn reconcile_remote_pairings(&self) {
        let paired = self.remotes.paired_by_fingerprint();
        let mut ended = Vec::new();
        for target in self.sessions.remote_targets() {
            match paired.get(&target.fingerprint) {
                Some(name) if *name == target.remote_name => {}
                Some(name) => {
                    for renamed in self.sessions.remote_renamed(&target.fingerprint, name) {
                        self.remote_subagents.write(renamed, Persist::Later);
                    }
                }
                None => ended.push(target.session_id),
            }
        }
        self.end_remote_subagents(&ended, RemoteEnding::PairingEnded);
        let forgotten = {
            let mut orphans = self.remote_subagents.orphans();
            let gone = orphans
                .values()
                .filter(|row| !paired.contains_key(&row.fingerprint))
                .map(|row| row.session_id)
                .collect::<Vec<_>>();
            for session_id in &gone {
                orphans.remove(session_id);
            }
            for row in orphans.values_mut() {
                if let Some(name) = paired.get(&row.fingerprint) {
                    row.remote_name.clone_from(name);
                }
            }
            gone
        };
        for session_id in forgotten {
            self.remote_subagents.write(session_id, Persist::Now);
        }
    }

    /// Ends each of `ended` here for `ending`, following none of them more.
    fn end_remote_subagents(&self, ended: &[SessionId], ending: RemoteEnding) {
        if ended.is_empty() {
            return;
        }
        self.remote_subagents.stop_following(ended);
        for session_id in self.sessions.end_remote_subagents(ended, ending) {
            self.remote_subagents.write(session_id, Persist::Now);
        }
    }

    /// Follows the remote brokered Subagent `subagent` on its Remote's
    /// stream, unless it is followed already.
    pub(crate) fn follow_remote_subagent(&self, subagent: SessionId) {
        let mut followers = self.remote_subagents.followers();
        if *self.remote_subagents.stopping.borrow() {
            return;
        }
        if followers
            .get(&subagent)
            .is_some_and(|follower| !follower.is_finished())
        {
            return;
        }
        let operations = self.clone();
        let mut stopping = self.remote_subagents.stopping.subscribe();
        // Held until the task is listed, so it lists itself gone only after.
        followers.insert(
            subagent,
            tokio::spawn(async move {
                tokio::select! {
                    () = operations.keep_following(subagent) => {}
                    _ = stopping.wait_for(|stopping| *stopping) => {}
                }
            }),
        );
    }

    /// Follows `subagent` for as long as it is wanted followed and held,
    /// opening its stream again once it ends: at once after one that was
    /// heard, and otherwise after a wait doubling from the retry interval up
    /// to its cap. A Remote refusing this Server's key, or holding the
    /// Subagent no longer, ends it here.
    async fn keep_following(&self, subagent: SessionId) {
        let timings = self.remote_subagents.timings;
        let mut wait = timings.retry;
        loop {
            if self.sessions.remote_follow_wanted(subagent) != Some(true) {
                let mut followers = self.remote_subagents.followers();
                // Asked again under the lock a follow is begun under, so
                // nothing wanting it followed meanwhile is lost.
                if self.sessions.remote_follow_wanted(subagent) != Some(true) {
                    followers.remove(&subagent);
                    return;
                }
                continue;
            }
            let Some(target) = self.sessions.remote_target(subagent) else {
                continue;
            };
            match self.follow_once(&target).await {
                Followed::Heard => wait = timings.retry,
                Followed::Ended => {}
                Followed::Unanswered => {
                    self.sessions.remote_unanswered(subagent);
                    tokio::time::sleep(wait).await;
                    wait = wait.saturating_mul(2).min(timings.retry_max);
                }
                gone @ (Followed::Deleted | Followed::Gone(_)) => {
                    let ending = match gone {
                        Followed::Gone(ending) => ending,
                        _ => self.why_deleted(&target).await,
                    };
                    self.remote_subagents.followers().remove(&subagent);
                    if let Some(gone) = self.sessions.remote_target(subagent) {
                        for session_id in self
                            .sessions
                            .end_remote_subagents(&[gone.session_id], ending)
                        {
                            self.remote_subagents.write(session_id, Persist::Now);
                        }
                    }
                    return;
                }
            }
        }
    }

    /// Follows `target`'s stream from where it was last taken up, until it
    /// ends, its Remote stops answering, or it is wanted followed no longer.
    async fn follow_once(&self, target: &RemoteTarget) -> Followed {
        let subagent = target.session_id;
        let asked = self.sessions.remote_reading_asked(subagent);
        let path = brokered_events_path(
            subagent,
            BrokeredEventsQuery {
                after_seq: self.sessions.remote_last_seq(subagent),
            },
        );
        let mut events = match self
            .remotes
            .events(
                &target.remote_name,
                &path,
                self.remote_subagents.timings.silence_limit,
            )
            .await
        {
            Ok(events) => events,
            Err(OriginRefusal::Silent(silent)) if silent.is_revoked() => {
                return Followed::Gone(RemoteEnding::PairingEnded);
            }
            // A Remote that lets no Agent here act there holds no Subagent of
            // this Server's either: it let go of each as it stopped letting
            // them.
            // One that only limits how far they run still holds each, at
            // that limit (ADR-0107): it refuses no following for it, and were
            // one ever to, the Subagent is tried again as any other is.
            Err(OriginRefusal::Silent(silent))
                if silent.forbidden().and_then(|refusal| refusal.required)
                    == Some(PeerCapability::AgentsRemote) =>
            {
                return Followed::Gone(RemoteEnding::Disallowed);
            }
            Err(OriginRefusal::Silent(silent)) if silent.holds_no_such_session() => {
                return Followed::Deleted;
            }
            Err(_) => return Followed::Unanswered,
        };
        let mut parent = self
            .sessions
            .subscribe(target.parent)
            .map(|feed| feed.updates);
        let mut changes = self.sessions.remote_subagent_changes();
        let mut settings = self.sessions.settings_changes();
        let mut heard = false;
        loop {
            tokio::select! {
                event = events.next() => {
                    let Some(Ok(event)) = event else {
                        return if heard { Followed::Heard } else { Followed::Unanswered };
                    };
                    let taken = match event.event.as_str() {
                        BROKERED_SUBAGENT_SNAPSHOT_EVENT => {
                            let Ok(snapshot) =
                                serde_json::from_str::<BrokeredSubagentSnapshotEvent>(&event.data)
                            else {
                                return Followed::Unanswered;
                            };
                            heard = true;
                            let heard =
                                self.sessions.take_up_remote_snapshot(subagent, asked, snapshot);
                            if heard != Heard::Deleted {
                                self.tell_owed(target).await;
                            }
                            heard
                        }
                        BROKERED_SUBAGENT_EVENT => {
                            let Ok(event) =
                                serde_json::from_str::<SequencedBrokeredEvent>(&event.data)
                            else {
                                continue;
                            };
                            let reading = matches!(
                                event.event,
                                BrokeredSubagentEvent::ReadingChanged { .. }
                            );
                            let heard = self
                                .sessions
                                .take_up_remote_event(subagent, event.seq, event.event);
                            // What was queued there is settled by a reading
                            // asked for after it was.
                            if reading && self.sessions.remote_queue_in_doubt(subagent) {
                                let operations = self.clone();
                                let target = target.clone();
                                tokio::spawn(async move {
                                    operations.read_afresh(&target).await;
                                });
                            }
                            heard
                        }
                        _ => continue,
                    };
                    match taken {
                        Heard::Changed(persist) => self.remote_subagents.write(subagent, persist),
                        Heard::Deleted => return Followed::Deleted,
                        // Its link was let go of.
                        Heard::Nothing if self.sessions.remote_target(subagent).is_none() => {
                            self.remote_subagents.write(subagent, Persist::Now);
                            return Followed::Ended;
                        }
                        Heard::Nothing => {}
                    }
                }
                changed = next_change(&mut parent) => {
                    if !changed {
                        parent = None;
                        continue;
                    }
                }
                changed = settings.changed() => {
                    if changed.is_err() {
                        return Followed::Ended;
                    }
                }
                changed = changes.changed() => {
                    if changed.is_err() {
                        return Followed::Ended;
                    }
                }
            }
            if self.sessions.remote_follow_wanted(subagent) != Some(true) {
                return Followed::Ended;
            }
            // What it inherits is told its Remote as it changes — its
            // spawner's posture, one further above, or a Setting here — and
            // again until it has heard.
            if heard {
                self.tell_inheritance(target).await;
            }
        }
    }

    /// Why `target`'s Remote deleted it, which this Server did not ask: the one
    /// place that is judged, however the deletion was heard of. One whose
    /// Pairing with this Server ended, on either side, deletes all it ran for
    /// it, and says so on the streams it has yet to close: asked again, it
    /// knows this Server no longer, where one that only deleted the Subagent
    /// still does. One that does not answer is asked again a few times, the
    /// connection it was heard on being the first thing to go with a Pairing.
    async fn why_deleted(&self, target: &RemoteTarget) -> RemoteEnding {
        const ASKED_AT_MOST: u32 = 5;
        let path = format!("{SESSIONS_PATH}/{}", target.session_id);
        let mut wait = self.remote_subagents.timings.retry;
        for asking in 1..=ASKED_AT_MOST {
            let paired = || {
                self.remotes
                    .paired_by_fingerprint()
                    .contains_key(&target.fingerprint)
            };
            if !paired() {
                return RemoteEnding::PairingEnded;
            }
            let asked = self
                .remotes
                .ask_as_peer(
                    &target.remote_name,
                    Method::GET,
                    &path,
                    None::<&serde_json::Value>,
                )
                .await;
            match asked {
                Err(RemoteActRefusal::Origin(OriginRefusal::Silent(silent)))
                    if silent.is_revoked() =>
                {
                    return RemoteEnding::PairingEnded;
                }
                Err(RemoteActRefusal::Origin(OriginRefusal::Silent(silent)))
                    if !silent.holds_no_such_session() && asking < ASKED_AT_MOST =>
                {
                    tokio::time::sleep(wait).await;
                    wait = wait
                        .saturating_mul(2)
                        .min(self.remote_subagents.timings.retry_max);
                }
                // Let go of here while it was asked, it is asked of nobody.
                _ if !paired() => return RemoteEnding::PairingEnded,
                _ => break,
            }
        }
        RemoteEnding::Gone
    }

    /// Tells `target`'s Remote, now it answers, what it is owed: a stop, and
    /// the posture it inherits where it was told another.
    async fn tell_owed(&self, target: &RemoteTarget) {
        self.deliver_owed_stop(target).await;
        self.tell_inheritance(target).await;
    }

    /// Tells `target`'s Remote what it inherits now, where it was last told
    /// otherwise: its Approval Posture (ADR-0036), and how far it may change
    /// things on a Forge (ADR-0112).
    async fn tell_inheritance(&self, target: &RemoteTarget) {
        let Some((now, told)) = self.sessions.remote_inheritance(target.session_id) else {
            return;
        };
        if told.as_ref() == Some(&now) {
            return;
        }
        let path =
            REMOTE_PARENT_POSTURE_PATH.replace("{session_id}", &target.session_id.to_string());
        let told = self
            .remotes
            .ask_as_peer(
                &target.remote_name,
                Method::PUT,
                &path,
                Some(&UpdateRemoteParentPostureRequest {
                    spawner_posture: now.posture.clone(),
                    spawner_forge: now.forge.clone(),
                }),
            )
            .await;
        if told.is_ok()
            && let Some(persist) = self
                .sessions
                .remote_inheritance_told(target.session_id, now)
        {
            self.remote_subagents.write(target.session_id, persist);
        }
    }
}

/// How following a Subagent's stream once ended.
enum Followed {
    /// It ended having been heard: its Remote answers.
    Heard,
    /// Nothing more of it is wanted followed, or nothing of it is held.
    Ended,
    /// Its Remote stopped answering, or never did.
    Unanswered,
    /// Its Remote deleted it, or holds it no longer, whyever that is.
    Deleted,
    /// Its Remote will never answer for it again: it takes this Server's key
    /// no longer, or lets no Agent here act there.
    Gone(RemoteEnding),
}

/// Where `subagent`'s `brokered-events` stream is opened, asking what
/// `query` asks.
fn brokered_events_path(subagent: SessionId, query: BrokeredEventsQuery) -> String {
    let path = BROKERED_EVENTS_PATH.replace("{session_id}", &subagent.to_string());
    match query.after_seq {
        Some(after_seq) => format!("{path}?after_seq={after_seq}"),
        None => path,
    }
}

/// Waits for the next change of a Session followed, answering whether one
/// came; `false` once its stream ends. With none followed, never.
async fn next_change(
    updates: &mut Option<tokio::sync::broadcast::Receiver<crate::protocol::SessionUpdate>>,
) -> bool {
    let Some(receiver) = updates else {
        return std::future::pending().await;
    };
    match receiver.recv().await {
        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
        Err(tokio::sync::broadcast::error::RecvError::Closed) => false,
    }
}

/// What a Remote that refused a request said of why, for the Agent that
/// asked: its own words — a Remote words what it refuses a Peer's Agent as it
/// words what it refuses its own — or the error it answered with.
fn said(remote: &str, reason: Refusal) -> String {
    match reason {
        Refusal::Said(reason) => reason,
        Refusal::Failed(reason) => format!("The remote `{remote}` could not do it: {reason}."),
    }
}

#[cfg(test)]
mod tests {
    use diesel::{Connection, SqliteConnection, connection::SimpleConnection};

    use super::*;
    use crate::server::{ServerConfig, ServerTimings, spawn_with_providers_and_timings};

    /// What drives them has nobody else to tell that it ended.
    #[tokio::test]
    async fn what_drives_them_having_panicked_is_logged_as_the_server_stops() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("stop.log");
        let logging = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(Arc::new(std::fs::File::create(&path).unwrap()))
                .finish(),
        );
        let (finish, finished) = oneshot::channel();
        let driven = DrivenRemoteSubagents {
            driving: tokio::spawn(async { panic!("it lost its place") }),
            finish,
            writing: tokio::spawn(async move {
                finished.await.expect("it is told to finish all the same");
            }),
        };
        driven.finish(Duration::from_secs(10)).await;
        drop(logging);
        let logged = std::fs::read_to_string(path).unwrap();
        assert!(
            logged.contains("ERROR") && logged.contains("it lost its place"),
            "{logged}"
        );
    }

    /// What a spawn just recorded, and what is told as the Server stops, is
    /// written by the time it has stopped, however long storage is about it:
    /// a Subagent whose record is lost is one its Remote runs for nobody.
    #[tokio::test]
    async fn a_server_stops_only_once_what_it_holds_of_its_remote_subagents_is_written() {
        let state = tempfile::tempdir().unwrap();
        let config = ServerConfig::new(state.path(), "remote-subagents-written").unwrap();
        let data_dir = config.data_dir().to_owned();
        let server = spawn_with_providers_and_timings(config, Vec::new(), ServerTimings::default())
            .await
            .unwrap();
        // What is told before the Server has taken up what it recorded is judged
        // with it, and let go of where its Remote is paired no longer.
        server.operations().remote_subagents_taken_up().await;
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        let driven = server.operations().remote_subagents.clone();
        let hold = || {
            let database = data_dir.join("shaman.db");
            let mut connection = SqliteConnection::establish(database.to_str().unwrap()).unwrap();
            connection
                .batch_execute("PRAGMA busy_timeout = 5000; BEGIN IMMEDIATE;")
                .unwrap();
            connection
        };
        let tell = || {
            let row = RemoteSubagentRow {
                session_id: SessionId::new(),
                parent_session_id: SessionId::new(),
                remote_name: "studio".to_owned(),
                fingerprint: "SHA256:abc".to_owned(),
                spawn_order: 0,
                cached_meta_json: "{}".to_owned(),
                last_seq: 0,
                pending_delete: true,
                pending_stop: false,
                created_at: SessionTimestamp::now(),
            };
            let subagent = row.session_id;
            driven.orphans().insert(subagent, row);
            driven.write(subagent, Persist::Now);
            subagent
        };

        // Storage is busy as the first is told, and the Server asked to stop.
        let mut busy = hold();
        let first = tell();
        server.request_shutdown();
        let mut stopping = tokio::spawn(server.shutdown());
        tokio::time::timeout(Duration::from_millis(300), &mut stopping)
            .await
            .expect_err("it stops only once its records are written");
        let second = tell();
        busy.batch_execute("COMMIT;").unwrap();
        stopping.await.unwrap().unwrap();

        let recorded = StorageRepository::open(&data_dir)
            .await
            .unwrap()
            .remote_subagents()
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.session_id)
            .collect::<HashSet<_>>();
        assert_eq!(
            (recorded.contains(&first), recorded.contains(&second)),
            (true, true)
        );
    }

    /// What drives them is waited on before they are written for the last
    /// time, so what it tells as it ends is recorded; but one that never ends
    /// keeps nothing from being written, nor the stop past its share.
    #[tokio::test(start_paused = true)]
    async fn what_drives_them_is_waited_on_first_and_for_no_longer_than_its_share() {
        let within = Duration::from_secs(4);
        for (drives_for, waited) in [
            (Duration::from_secs(1), Duration::from_secs(1)),
            (Duration::from_secs(60), within / 2),
        ] {
            let (tell, mut told) = mpsc::unbounded_channel();
            let (finish, finishing) = oneshot::channel();
            let driven = DrivenRemoteSubagents {
                driving: tokio::spawn(async move {
                    tokio::time::sleep(drives_for).await;
                    let _ = tell.send(());
                }),
                finish,
                writing: tokio::spawn(async move {
                    finishing.await.expect("it is asked to finish");
                    let last = told.try_recv().is_ok();
                    assert_eq!(last, drives_for < within / 2);
                }),
            };
            let began = tokio::time::Instant::now();
            let writing = driven.writing.abort_handle();
            driven.finish(within).await;
            assert_eq!(began.elapsed(), waited, "driving for {drives_for:?}");
            assert!(writing.is_finished());
        }

        // Nor does one that is never done writing.
        let (finish, _finishing) = oneshot::channel();
        let stuck = DrivenRemoteSubagents {
            driving: tokio::spawn(async {}),
            finish,
            writing: tokio::spawn(std::future::pending()),
        };
        let began = tokio::time::Instant::now();
        stuck.finish(within).await;
        assert_eq!(began.elapsed(), within);
    }
}

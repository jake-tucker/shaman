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
//! deleted here while its Remote does not answer, and a stop of one an
//! interrupt here could not reach.
//!
//! A followed Subagent's stream is opened past the last event taken up from
//! it, so nothing it kept is heard twice or missed, and opened again after
//! the retry interval whenever it ends or its Remote does not answer.
//! Meanwhile the Subagent reads as not answering. Each time the stream opens,
//! and each time the Session that spawned it changes, the Approval Posture
//! the Subagent inherits is told its Remote where it was told another.
//! Whenever this Server's Pairings change, every Subagent on a Remote no
//! longer paired by the key it was spawned under is let go of.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::http::Method;
use futures_util::StreamExt;
use tokio::sync::{mpsc, watch};

use super::{OriginRefusal, Refusal, RemoteActRefusal, SessionOperations};
use crate::protocol::{
    ActId, BROKERED_SUBAGENT_EVENT, BROKERED_SUBAGENT_SNAPSHOT_EVENT, BrokeredDelegationDelivery,
    BrokeredDelegationOutcome, BrokeredSubagentReading, BrokeredSubagentSnapshotEvent,
    SendBrokeredDelegationRequest, SendBrokeredDelegationResponse, SequencedBrokeredEvent,
    SessionErrorCode, SessionId, SpawnBrokeredSubagentRequest, SpawnBrokeredSubagentResponse,
    UpdateRemoteParentPostureRequest,
};
use crate::sessions::{
    BrokeredReadError, BrokeredSpawnCap, BrokeredSpawnError, RemoteDeletions, RemoteSpawned,
    RemoteSubagentReading, RemoteTarget,
};
use crate::storage::{RemoteSubagentRow, StorageRepository};

/// How this Server drives the brokered Subagents it spawns on Remotes: how
/// many times a spawn or a Delegation whose answer was lost is asked, and
/// how long apart; how long a followed Subagent's Remote that does not
/// answer, or a deletion or stop owed one, waits before it is tried again;
/// and how long a followed stream may say nothing before it is held as not
/// answering.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RemoteSubagentTimings {
    pub(crate) attempts: u32,
    pub(crate) attempt_interval: Duration,
    pub(crate) retry: Duration,
    pub(crate) silence_limit: Duration,
}

/// The brokered Subagents this Server drives on Remotes: which are followed
/// now, which are owed a deletion there, and where each is recorded.
#[derive(Clone)]
pub(crate) struct RemoteSubagents {
    repository: StorageRepository,
    timings: RemoteSubagentTimings,
    followed: Arc<Mutex<HashSet<SessionId>>>,
    /// The Subagents owed a deletion on their Remotes, by their Sessions.
    orphans: Arc<Mutex<HashMap<SessionId, RemoteSubagentRow>>>,
    /// Held across each write, so what is recorded of a Subagent lands in
    /// the order it was learned.
    writes: Arc<tokio::sync::Mutex<()>>,
}

impl RemoteSubagents {
    pub(crate) fn new(repository: StorageRepository, timings: RemoteSubagentTimings) -> Self {
        Self {
            repository,
            timings,
            followed: Arc::default(),
            orphans: Arc::default(),
            writes: Arc::default(),
        }
    }

    async fn record(&self, row: RemoteSubagentRow) {
        let _write = self.writes.lock().await;
        if let Err(error) = self.repository.record_remote_subagent(row).await {
            tracing::warn!("a remote brokered subagent could not be recorded: {error}");
        }
    }

    async fn forget(&self, session_id: SessionId) {
        let _write = self.writes.lock().await;
        if let Err(error) = self.repository.forget_remote_subagent(session_id).await {
            tracing::warn!("a remote brokered subagent could not be forgotten: {error}");
        }
    }
}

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

/// How stopping a remote brokered Subagent went.
#[derive(Debug)]
pub(crate) enum RemoteStopOutcome {
    Stopped,
    NothingRunning,
}

impl SessionOperations {
    /// Takes up the brokered Subagents this Server's Sessions spawned on
    /// Remotes before it started, and drives them from here until
    /// `shutdown`: following each wanted followed, asking each Remote owed a
    /// deletion or a stop again each retry interval, and letting go of each
    /// whose Pairing ends.
    pub(crate) fn drive_remote_subagents(&self, mut shutdown: watch::Receiver<bool>) {
        let (notices, mut wanted) = mpsc::unbounded_channel();
        self.sessions.announce_remote_follows_to(notices);
        let operations = self.clone();
        tokio::spawn(async move {
            operations.take_up_recorded_remote_subagents().await;
            let mut pairings = operations.remotes.pairing_changes();
            let mut retry = tokio::time::interval(operations.remote_subagents.timings.retry);
            retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            operations.reconcile_remote_pairings().await;
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => break,
                    Some(subagent) = wanted.recv() => operations.follow_remote_subagent(subagent),
                    changed = pairings.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        operations.reconcile_remote_pairings().await;
                    }
                    _ = retry.tick() => operations.ask_owed_remotes().await,
                }
            }
        });
    }

    /// Takes up the brokered Subagents recorded before this Server started:
    /// each still standing linked to its parent again, and each owed a
    /// deletion on its Remote held to ask again.
    async fn take_up_recorded_remote_subagents(&self) {
        let driven = &self.remote_subagents;
        match driven.repository.remote_subagents().await {
            Ok(rows) => {
                let (orphans, rerecorded) = self.sessions.take_up_remote_subagents(rows);
                for row in rerecorded {
                    driven.record(row).await;
                }
                driven
                    .orphans
                    .lock()
                    .expect("remote orphans lock is not poisoned")
                    .extend(orphans.into_iter().map(|row| (row.session_id, row)));
            }
            Err(error) => {
                tracing::warn!("the remote brokered subagents recorded could not be read: {error}");
            }
        }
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
        let terms = self
            .sessions
            .remote_spawn_terms(caller)
            .map_err(|refusal| match refusal {
                BrokeredSpawnError::CallerNotFound => RemoteSpawnRefusal::CallerNotFound,
                BrokeredSpawnError::Capped(cap) => RemoteSpawnRefusal::Capped(cap),
                BrokeredSpawnError::Storage(error) => RemoteSpawnRefusal::Storage(error),
            })?;
        let session_id = SessionId::new();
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
            spawner_posture: terms.spawner_posture.clone(),
        };
        // Making a Worktree there takes as long as it takes here.
        let reach = if ask.worktree.is_some() {
            self.remotes.making_a_worktree()
        } else {
            self.remotes.clone()
        };
        let mut attempt = 0;
        let response = loop {
            attempt += 1;
            match reach
                .ask_as_peer(
                    origin,
                    Method::POST,
                    crate::protocol::BROKERED_SUBAGENTS_PATH,
                    Some(&request),
                )
                .await
                .and_then(|exchanged| exchanged.read::<SpawnBrokeredSubagentResponse>())
            {
                Ok(response) => break response,
                Err(RemoteActRefusal::Refused { remote, reason, .. }) => {
                    return Err(RemoteSpawnRefusal::Refused(said(&remote, reason)));
                }
                Err(RemoteActRefusal::Origin(refusal))
                    if attempt < self.remote_subagents.timings.attempts.max(1) =>
                {
                    tracing::debug!(
                        session_id = %session_id,
                        "a spawn on the remote {origin} went unanswered, and is asked again: \
                         {refusal:?}"
                    );
                    tokio::time::sleep(self.remote_subagents.timings.attempt_interval).await;
                }
                Err(RemoteActRefusal::Origin(refusal)) => {
                    // The Remote may have made it before its answer was lost,
                    // so it is owed a deletion there.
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
                        created_at: crate::protocol::SessionTimestamp::now(),
                    };
                    self.owe_remote_deletion(orphan).await;
                    return Err(RemoteSpawnRefusal::Origin(refusal));
                }
            }
        };
        let row = self
            .sessions
            .stand_remote_subagent(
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
                    spawner_posture: terms.spawner_posture,
                },
            )
            .map_err(|error| RemoteSpawnRefusal::Storage(error.to_string()));
        let row = match row {
            Ok(row) => row,
            Err(refusal) => {
                // A Subagent no row stands for works where no one here could
                // reach it, so it goes.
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
                    created_at: crate::protocol::SessionTimestamp::now(),
                };
                self.owe_remote_deletion(orphan).await;
                return Err(refusal);
            }
        };
        self.remote_subagents.record(row).await;
        self.follow_remote_subagent(session_id);
        Ok(RemoteSpawnAnswer {
            session_id,
            response,
        })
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
        let target = match self.sessions.remote_subagent(caller, subagent)? {
            Ok(target) => target,
            Err(error) => return Some(Err(error)),
        };
        // A Remote known not to answer is read as it last stood, without
        // waiting on it again.
        let unanswered = self
            .sessions
            .remote_subagent_reading(subagent)
            .is_some_and(|reading| reading.unanswered);
        let path =
            crate::protocol::BROKERED_READING_PATH.replace("{session_id}", &subagent.to_string());
        if !unanswered
            && let Ok(read) = self
                .remotes
                .get::<BrokeredSubagentReading>(&target.remote_name, &path)
                .await
        {
            self.sessions.take_up_remote_reading(subagent, read);
        }
        self.sessions.remote_subagent_reading(subagent).map(Ok)
    }

    /// Sends the remote brokered Subagent `subagent` more work for the Agent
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
    ) -> Result<BrokeredDelegationOutcome, RemoteSendRefusal> {
        let subagent = target.session_id;
        let (max_concurrent, spawner_posture) = self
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
            spawner_posture: spawner_posture.clone(),
        };
        let path = crate::protocol::BROKERED_DELEGATIONS_PATH
            .replace("{session_id}", &subagent.to_string());
        let mut attempt = 0;
        let answer = loop {
            attempt += 1;
            match self
                .remotes
                .ask_as_peer(&target.remote_name, Method::POST, &path, Some(&request))
                .await
                .and_then(|exchanged| exchanged.read::<SendBrokeredDelegationResponse>())
            {
                Ok(answer) => break answer,
                Err(RemoteActRefusal::Refused { remote, reason, .. }) => {
                    return Err(RemoteSendRefusal::Refused(said(&remote, reason)));
                }
                Err(RemoteActRefusal::Origin(refusal))
                    if attempt < self.remote_subagents.timings.attempts.max(1) =>
                {
                    tracing::debug!(
                        session_id = %subagent,
                        "a delegation to a remote subagent went unanswered, and is asked again: \
                         {refusal:?}"
                    );
                    tokio::time::sleep(self.remote_subagents.timings.attempt_interval).await;
                }
                Err(RemoteActRefusal::Origin(refusal)) => {
                    return Err(RemoteSendRefusal::Origin(refusal));
                }
            }
        };
        if let Some(row) = self.sessions.remote_posture_told(subagent, spawner_posture) {
            self.remote_subagents.record(row).await;
        }
        match (answer.delivered, answer.turn_id) {
            (BrokeredDelegationOutcome::Resumed, Some(turn_id)) => {
                match self
                    .sessions
                    .open_remote_resume(caller, subagent, turn_id, description)
                {
                    Ok(Some(row)) => self.remote_subagents.record(row).await,
                    Ok(None) => {}
                    Err(error) => tracing::warn!(
                        session_id = %subagent,
                        "a remote subagent's resumed stretch stands no row here: {error}"
                    ),
                }
            }
            (BrokeredDelegationOutcome::Queued, _) => {
                self.sessions
                    .queue_remote_delegation(caller, subagent, act, description);
            }
            _ => self.sessions.remote_delegated(caller, subagent),
        }
        self.follow_remote_subagent(subagent);
        Ok(answer.delivered)
    }

    /// Stops the remote brokered Subagent `target` for the Agent above it
    /// that asked, as any Client of its Remote stops it there.
    pub(crate) async fn stop_remote_subagent(
        &self,
        target: &RemoteTarget,
    ) -> Result<RemoteStopOutcome, RemoteActRefusal> {
        match self.interrupt_on_remote(target).await {
            Ok(()) => Ok(RemoteStopOutcome::Stopped),
            Err(RemoteActRefusal::Refused {
                code: Some(SessionErrorCode::NothingToInterrupt),
                ..
            }) => Ok(RemoteStopOutcome::NothingRunning),
            Err(refusal) => Err(refusal),
        }
    }

    /// Stops every remote brokered Subagent beneath `session_id`, which an
    /// interrupt of it stops: each Remote is asked at once, and one that
    /// cannot be asked has the Subagent's open rows settle as interrupted
    /// here and is owed the stop until it answers. Answers whether any was.
    pub(crate) async fn interrupt_remote_beneath(&self, session_id: SessionId) -> bool {
        let stops = self.sessions.interrupt_remote_beneath(session_id);
        let any = !stops.is_empty();
        for stop in stops {
            let target = RemoteTarget {
                session_id: stop.session_id,
                parent: session_id,
                remote_name: stop.remote_name,
                fingerprint: stop.fingerprint,
            };
            // A Remote that answered stops it, and reports the stretch it
            // stopped, which tells no one; one that did not is owed the stop.
            if let Err(RemoteActRefusal::Origin(refusal)) = self.interrupt_on_remote(&target).await
            {
                tracing::debug!(
                    session_id = %target.session_id,
                    "a remote subagent an interrupt stopped is owed the stop: {refusal:?}"
                );
                if let Some(row) = self.sessions.remote_stop_owed(target.session_id) {
                    self.remote_subagents.record(row).await;
                }
                self.follow_remote_subagent(target.session_id);
            }
        }
        any
    }

    /// Deletes on its Remote each brokered Subagent a deletion here took
    /// with it; one whose Remote does not answer is owed the deletion until
    /// it does.
    pub(crate) async fn delete_remote_subagents(&self, deletions: RemoteDeletions) {
        for row in deletions {
            if !self.delete_on_remote(&row).await {
                self.owe_remote_deletion(row).await;
            } else {
                self.remote_subagents.forget(row.session_id).await;
            }
        }
    }

    /// Asks the Remote of `target` to stop it.
    async fn interrupt_on_remote(&self, target: &RemoteTarget) -> Result<(), RemoteActRefusal> {
        let path = format!("/v1/sessions/{}/interrupt", target.session_id);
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

    /// Asks the Remote of `row` to delete its Subagent, answering whether it
    /// holds it no longer.
    async fn delete_on_remote(&self, row: &RemoteSubagentRow) -> bool {
        let path = format!("/v1/sessions/{}", row.session_id);
        match self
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
            Err(refusal) => refusal.is_session_not_found(),
        }
    }

    /// Records `row` as owed a deletion on its Remote, and holds it to ask
    /// again.
    async fn owe_remote_deletion(&self, mut row: RemoteSubagentRow) {
        row.pending_delete = true;
        self.remote_subagents
            .orphans
            .lock()
            .expect("remote orphans lock is not poisoned")
            .insert(row.session_id, row.clone());
        self.remote_subagents.record(row).await;
    }

    /// Asks again each Remote owed a deletion or a stop.
    async fn ask_owed_remotes(&self) {
        let orphans = self
            .remote_subagents
            .orphans
            .lock()
            .expect("remote orphans lock is not poisoned")
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for row in orphans {
            if self.delete_on_remote(&row).await {
                self.remote_subagents
                    .orphans
                    .lock()
                    .expect("remote orphans lock is not poisoned")
                    .remove(&row.session_id);
                self.remote_subagents.forget(row.session_id).await;
            }
        }
        for stop in self.sessions.remote_stops_owed() {
            let target = RemoteTarget {
                session_id: stop.session_id,
                parent: stop.session_id,
                remote_name: stop.remote_name,
                fingerprint: stop.fingerprint,
            };
            let stopped = match self.interrupt_on_remote(&target).await {
                Ok(()) => true,
                Err(refusal) => !matches!(refusal, RemoteActRefusal::Origin(_)),
            };
            if stopped && let Some(row) = self.sessions.remote_stop_delivered(target.session_id) {
                self.remote_subagents.record(row).await;
            }
        }
    }

    /// Lets go of every remote brokered Subagent, and every deletion owed
    /// one, whose Remote is paired no longer by the key it was spawned under:
    /// its open rows settle as failed, reported so to the Agents owed them.
    /// One whose Remote was renamed is driven under its new name.
    async fn reconcile_remote_pairings(&self) {
        let paired = self.remotes.paired_by_fingerprint();
        let mut ended = Vec::new();
        for target in self.sessions.remote_targets() {
            match paired.get(&target.fingerprint) {
                Some(name) if *name == target.remote_name => {}
                Some(name) => self.sessions.remote_renamed(&target.fingerprint, name),
                None => ended.push(target.session_id),
            }
        }
        for session_id in self.sessions.remote_pairings_ended(&ended) {
            self.remote_subagents.forget(session_id).await;
        }
        let gone = {
            let mut orphans = self
                .remote_subagents
                .orphans
                .lock()
                .expect("remote orphans lock is not poisoned");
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
        for session_id in gone {
            self.remote_subagents.forget(session_id).await;
        }
    }

    /// Follows the remote brokered Subagent `subagent` on its Remote's
    /// stream, unless it is followed already.
    pub(crate) fn follow_remote_subagent(&self, subagent: SessionId) {
        {
            let mut followed = self
                .remote_subagents
                .followed
                .lock()
                .expect("followed remote subagents lock is not poisoned");
            if !followed.insert(subagent) {
                return;
            }
        }
        let operations = self.clone();
        tokio::spawn(async move { operations.keep_following(subagent).await });
    }

    /// Follows `subagent` for as long as it is wanted followed and held.
    async fn keep_following(&self, subagent: SessionId) {
        loop {
            let wanted = self.sessions.remote_follow_wanted(subagent);
            if wanted != Some(true) {
                let mut followed = self
                    .remote_subagents
                    .followed
                    .lock()
                    .expect("followed remote subagents lock is not poisoned");
                // Asked again under the lock a follow is begun under, so
                // nothing wanting it followed meanwhile is lost.
                if self.sessions.remote_follow_wanted(subagent) != Some(true) {
                    followed.remove(&subagent);
                    return;
                }
                continue;
            }
            let Some(target) = self
                .sessions
                .remote_targets()
                .into_iter()
                .find(|target| target.session_id == subagent)
            else {
                continue;
            };
            match self.follow_once(&target).await {
                Followed::Ended => {}
                Followed::Unanswered => {
                    self.sessions.remote_unanswered(subagent);
                    tokio::time::sleep(self.remote_subagents.timings.retry).await;
                }
            }
        }
    }

    /// Follows `target`'s stream from where it was last taken up, until it
    /// ends, its Remote stops answering, or it is wanted followed no longer.
    async fn follow_once(&self, target: &RemoteTarget) -> Followed {
        let subagent = target.session_id;
        let after = self.sessions.remote_last_seq(subagent).unwrap_or_default();
        let path = format!("/v1/sessions/{subagent}/brokered-events?after_seq={after}");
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
            Err(_) => return Followed::Unanswered,
        };
        let mut parent = self
            .sessions
            .subscribe(target.parent)
            .map(|feed| feed.updates);
        let mut changes = self.sessions.remote_subagent_changes();
        loop {
            tokio::select! {
                event = events.next() => {
                    let Some(Ok(event)) = event else {
                        return Followed::Unanswered;
                    };
                    let row = match event.event.as_str() {
                        BROKERED_SUBAGENT_SNAPSHOT_EVENT => {
                            let Ok(snapshot) =
                                serde_json::from_str::<BrokeredSubagentSnapshotEvent>(&event.data)
                            else {
                                return Followed::Unanswered;
                            };
                            let row = self.sessions.take_up_remote_snapshot(subagent, snapshot);
                            self.tell_owed(target).await;
                            row
                        }
                        BROKERED_SUBAGENT_EVENT => {
                            let Ok(event) =
                                serde_json::from_str::<SequencedBrokeredEvent>(&event.data)
                            else {
                                continue;
                            };
                            self.sessions
                                .take_up_remote_event(subagent, event.seq, event.event)
                        }
                        _ => continue,
                    };
                    match row {
                        Some(row) => self.remote_subagents.record(row).await,
                        // Its Remote deleted it, or its link was let go of.
                        None => {
                            self.remote_subagents.forget(subagent).await;
                            return Followed::Ended;
                        }
                    }
                }
                changed = next_change(&mut parent) => {
                    if changed {
                        self.tell_posture(target).await;
                    } else {
                        parent = None;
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
        }
    }

    /// Tells `target`'s Remote, now it answers, what it is owed: a stop, and
    /// the posture it inherits where it was told another.
    async fn tell_owed(&self, target: &RemoteTarget) {
        if self
            .sessions
            .remote_stops_owed()
            .iter()
            .any(|stop| stop.session_id == target.session_id)
        {
            let stopped = match self.interrupt_on_remote(target).await {
                Ok(()) => true,
                Err(refusal) => !matches!(refusal, RemoteActRefusal::Origin(_)),
            };
            if stopped && let Some(row) = self.sessions.remote_stop_delivered(target.session_id) {
                self.remote_subagents.record(row).await;
            }
        }
        self.tell_posture(target).await;
    }

    /// Tells `target`'s Remote the Approval Posture it inherits now, where
    /// it was last told another (ADR-0036).
    async fn tell_posture(&self, target: &RemoteTarget) {
        let Some(posture) = self.sessions.remote_posture_owed(target.session_id) else {
            return;
        };
        let path = crate::protocol::REMOTE_PARENT_POSTURE_PATH
            .replace("{session_id}", &target.session_id.to_string());
        let told = self
            .remotes
            .ask_as_peer(
                &target.remote_name,
                Method::PUT,
                &path,
                Some(&UpdateRemoteParentPostureRequest {
                    spawner_posture: posture.clone(),
                }),
            )
            .await;
        if told.is_ok()
            && let Some(row) = self
                .sessions
                .remote_posture_told(target.session_id, posture)
        {
            self.remote_subagents.record(row).await;
        }
    }
}

/// How following a Subagent's stream once ended.
enum Followed {
    /// It ended, nothing more of it wanted followed, or nothing of it held.
    Ended,
    /// Its Remote stopped answering, or never did.
    Unanswered,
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

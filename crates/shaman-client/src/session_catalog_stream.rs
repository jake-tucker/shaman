//! Snapshot-first Session catalog stream and reconnect reconciliation.

use std::{collections::HashSet, sync::Arc};

use crate::sse::{Event, EventStreamError, Eventsource};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::Duration,
};

use crate::protocol::{
    BranchPullRequestStatus, CheckoutStateChanged, CheckoutSummary, MODEL_CATALOG_EVENT,
    ModelCatalog, PeerRefusal, RemoteStatus, SESSION_CATALOG_SNAPSHOT_EVENT,
    SESSION_CATALOG_UPDATED_EVENT, SKILL_CATALOG_UPDATED_EVENT, SessionCatalogChange,
    SessionCatalogRevision, SessionCatalogSnapshot, SessionCatalogUpdate, SessionCreated,
    SessionDeleted, SessionId, SessionLinkedIssuesChanged, SessionLinkedPullRequestsChanged,
    SessionMonitoringChanged, SessionSettlementChanged, SessionStandingInputsChanged,
    SessionTitleChanged, SessionTitlePendingChanged, SessionUsageChanged, SessionWorkingChanged,
    SkillCatalog, UnreachableReason, WORKSPACE_LISTING_EVENT, WorkspaceDescriptionChanged,
    WorkspaceIconChanged, WorkspaceListing,
};

// What the managed Client hands a Client of a catalog's events, which the conversion below is the managed Client's
// way to; it stands here, beside the catalog's own event, as only a crate that defines one of the two may write it.
use shaman_client_model::events::ManagedEvent;

use crate::{
    RecoveryBackoff, RecoveryStatus,
    remote_connection::{self, Parking, RemoteConnectionFailure},
    transport::{
        self, ConnectionChanges, PublisherFence, PublisherPermit, Transport, TransportResponse,
        TryNow,
    },
};

/// What a Session catalog reader tells its reader: how its Server's catalog
/// moves, what the Server pushes beside it, and how the reading stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionCatalogEvent {
    /// The Server's Model Catalog, pushed on connect and whenever it changes.
    ModelCatalog(ModelCatalog),
    /// A server-authoritative Skill Catalog changed after discovery or
    /// invalidation.
    SkillCatalogUpdated(SkillCatalog),
    /// The Server's Workspace listing, as its `GET /v1/workspaces` answers
    /// it: pushed after the Model Catalog on every connect, and again
    /// whenever what it lists moves (ADR 0052).
    WorkspaceListing(WorkspaceListing),
    /// The reading failed and is tried again when the status says.
    Recovering(RecoveryStatus),
    /// The reading resumed after a transient failure, its snapshot taken.
    RemoteRecovered,
    /// The Remote rejected further use of its Pairing. Unlike a transient
    /// failure, this ends the reading, which is not tried again.
    RemoteFailed {
        status: RemoteStatus,
        message: String,
    },
    /// The Remote does not let this side read its catalog, though its Pairing
    /// stands and it answers: nothing more is heard, and nothing asked,
    /// until it does, when [`Self::SessionCatalogReconciled`] says the
    /// catalog stands again. Told once, however long that takes.
    RemoteForbidden(PeerRefusal),
    /// The local Server no longer holds the Remote: removed or renamed by
    /// whichever Client or command. This ends the reading, which is not
    /// tried again.
    RemoteRemoved,
    /// A Session joined the catalog. It carries an id and no more.
    SessionCreated(SessionCreated),
    SessionCatalogInvalidated {
        session_id: SessionId,
    },
    CheckoutStateChanged(CheckoutStateChanged),
    SessionDeleted(SessionDeleted),
    SessionTitleChanged(SessionTitleChanged),
    SessionTitlePendingChanged(SessionTitlePendingChanged),
    SessionSettlementChanged(SessionSettlementChanged),
    SessionWorkingChanged(SessionWorkingChanged),
    SessionMonitoringChanged(SessionMonitoringChanged),
    SessionStandingInputsChanged(SessionStandingInputsChanged),
    SessionUsageChanged(SessionUsageChanged),
    /// A Session's Issue Links changed.
    SessionLinkedIssuesChanged(SessionLinkedIssuesChanged),
    /// A Workspace's Icon changed. It names no Session: a Workspace may hold
    /// none the reader lists.
    WorkspaceIconChanged(WorkspaceIconChanged),
    /// A Workspace's Description was derived, set, or cleared.
    WorkspaceDescriptionChanged(WorkspaceDescriptionChanged),
    /// Which pull request a Repository's branch has changed.
    BranchPullRequestChanged(BranchPullRequestStatus),
    /// A Session's Pull Request Links changed.
    SessionLinkedPullRequestsChanged(SessionLinkedPullRequestsChanged),
    /// The whole catalog as a fresh connection's snapshot has it, every
    /// Session deleted while the reader was away already announced.
    SessionCatalogReconciled(SessionCatalogSnapshot),
    /// The Server sent a change of a kind this build does not know, being
    /// newer than it, and it was passed over (ADR-0078): some of what it
    /// moved may not show.
    ChangeSkipped,
}

/// The catalog reader's event as the managed Client hands it on, among the
/// rest of what a Client hears of its Servers.
impl From<SessionCatalogEvent> for ManagedEvent {
    fn from(event: SessionCatalogEvent) -> Self {
        match event {
            SessionCatalogEvent::ModelCatalog(catalog) => ManagedEvent::ModelCatalog(catalog),
            SessionCatalogEvent::SkillCatalogUpdated(catalog) => {
                ManagedEvent::SkillCatalogUpdated(catalog)
            }
            SessionCatalogEvent::WorkspaceListing(listing) => {
                ManagedEvent::WorkspaceListing(listing)
            }
            SessionCatalogEvent::Recovering(status) => ManagedEvent::Recovering(status),
            SessionCatalogEvent::RemoteRecovered => ManagedEvent::RemoteRecovered,
            SessionCatalogEvent::RemoteFailed { status, message } => {
                ManagedEvent::RemoteFailed { status, message }
            }
            SessionCatalogEvent::RemoteForbidden(refusal) => ManagedEvent::RemoteForbidden(refusal),
            SessionCatalogEvent::RemoteRemoved => ManagedEvent::RemoteRemoved,
            SessionCatalogEvent::SessionCreated(created) => ManagedEvent::SessionCreated(created),
            SessionCatalogEvent::SessionCatalogInvalidated { session_id } => {
                ManagedEvent::SessionCatalogInvalidated { session_id }
            }
            SessionCatalogEvent::CheckoutStateChanged(changed) => {
                ManagedEvent::CheckoutStateChanged(changed)
            }
            SessionCatalogEvent::SessionDeleted(deleted) => ManagedEvent::SessionDeleted(deleted),
            SessionCatalogEvent::SessionTitleChanged(changed) => {
                ManagedEvent::SessionTitleChanged(changed)
            }
            SessionCatalogEvent::SessionTitlePendingChanged(changed) => {
                ManagedEvent::SessionTitlePendingChanged(changed)
            }
            SessionCatalogEvent::SessionSettlementChanged(changed) => {
                ManagedEvent::SessionSettlementChanged(changed)
            }
            SessionCatalogEvent::SessionWorkingChanged(changed) => {
                ManagedEvent::SessionWorkingChanged(changed)
            }
            SessionCatalogEvent::SessionMonitoringChanged(changed) => {
                ManagedEvent::SessionMonitoringChanged(changed)
            }
            SessionCatalogEvent::SessionStandingInputsChanged(changed) => {
                ManagedEvent::SessionStandingInputsChanged(changed)
            }
            SessionCatalogEvent::SessionUsageChanged(changed) => {
                ManagedEvent::SessionUsageChanged(changed)
            }
            SessionCatalogEvent::SessionLinkedIssuesChanged(changed) => {
                ManagedEvent::SessionLinkedIssuesChanged(changed)
            }
            SessionCatalogEvent::BranchPullRequestChanged(status) => {
                ManagedEvent::BranchPullRequestChanged(status)
            }
            SessionCatalogEvent::SessionLinkedPullRequestsChanged(changed) => {
                ManagedEvent::SessionLinkedPullRequestsChanged(changed)
            }
            SessionCatalogEvent::WorkspaceIconChanged(changed) => {
                ManagedEvent::WorkspaceIconChanged(changed)
            }
            SessionCatalogEvent::WorkspaceDescriptionChanged(changed) => {
                ManagedEvent::WorkspaceDescriptionChanged(changed)
            }
            SessionCatalogEvent::SessionCatalogReconciled(snapshot) => {
                ManagedEvent::SessionCatalogReconciled(snapshot)
            }
            SessionCatalogEvent::ChangeSkipped => ManagedEvent::ChangeSkipped,
        }
    }
}

async fn open_over(
    transport: &dyn Transport,
) -> std::result::Result<TransportResponse, RemoteConnectionFailure> {
    remote_connection::classify(
        transport
            .send(transport::get("/v1/session-events?warm_models=true"))
            .await,
    )
    .await
}

/// A reconnecting catalog stream for the Server one transport reaches.
/// Its lifetime is the interest: dropping it aborts the task and releases the
/// connection its transport holds for it.
pub struct SessionCatalogSubscription {
    events: mpsc::Receiver<SessionCatalogEvent>,
    task: JoinHandle<()>,
}

impl SessionCatalogSubscription {
    pub(crate) fn open_attached(
        transport: Arc<dyn Transport>,
        initial_backoff: Duration,
        max_backoff: Duration,
    ) -> Self {
        let (events_tx, events_rx) = mpsc::channel(32);
        let task = tokio::spawn(run_attached(
            transport,
            events_tx,
            RecoveryBackoff::new(initial_backoff, max_backoff),
        ));
        Self {
            events: events_rx,
            task,
        }
    }

    pub async fn next(&mut self) -> Option<SessionCatalogEvent> {
        self.events.recv().await
    }
}

impl Drop for SessionCatalogSubscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct RemoteRecovery {
    attempt: u32,
    backoff: RecoveryBackoff,
    active: bool,
}

impl RemoteRecovery {
    fn new(backoff: RecoveryBackoff) -> Self {
        Self {
            attempt: 0,
            backoff,
            active: false,
        }
    }

    /// Says the Remote is recovering — because `unreachable`, where that is
    /// something its user can act on — and waits until it is next tried.
    async fn wait_after_failure(
        &mut self,
        events: &mpsc::Sender<SessionCatalogEvent>,
        try_now: &mut TryNow,
        connection_replaced: &mut ConnectionChanges,
        unreachable: Option<UnreachableReason>,
    ) -> bool {
        let retry_in = self.backoff.next();
        self.attempt = self.attempt.saturating_add(1);
        self.active = true;
        if events
            .send(SessionCatalogEvent::Recovering(RecoveryStatus {
                attempt: self.attempt,
                retry_in,
                unreachable,
            }))
            .await
            .is_err()
        {
            return false;
        }
        // Told to try now or notified of a replacement connection, try on a
        // fresh schedule immediately.
        let woke = tokio::select! {
            biased;
            _ = connection_replaced.changed() => true,
            woke = try_now.or_after(retry_in) => woke,
        };
        if woke {
            self.reset_schedule();
        }
        true
    }

    /// A snapshot is the point at which the familiar reconnect presentation
    /// can honestly clear: response headers alone have not restored the
    /// catalog the reader was looking at.
    fn hydrated(&mut self) -> bool {
        let recovered = std::mem::replace(&mut self.active, false);
        self.reset_schedule();
        recovered
    }

    fn reset_schedule(&mut self) {
        self.backoff.reset();
        self.attempt = 0;
    }
}

async fn run_attached(
    transport: Arc<dyn Transport>,
    events: mpsc::Sender<SessionCatalogEvent>,
    backoff: RecoveryBackoff,
) {
    let mut try_now = transport.try_now();
    let mut connection_replaced = transport.connection_replaced();
    let fence = PublisherFence::new();
    // Nothing hydrated the reader's catalog before this stream opened. Its
    // first snapshot is treated as a reconciliation all the same, so a reader
    // refreshes any listing it took while the stream was opening.
    let mut known_session_ids = Some(HashSet::new());
    let mut recovery = RemoteRecovery::new(backoff);
    let mut parking = Parking::default();
    loop {
        if events.is_closed() {
            return;
        }
        tokio::select! {
            biased;
            () = events.closed() => return,
            () = transport.wait_for_stream_reconnect() => {}
        }
        let _ = connection_replaced.mark_current();
        let opened = tokio::select! {
            biased;
            _ = connection_replaced.changed() => {
                fence.fence();
                recovery.reset_schedule();
                continue;
            }
            opened = open_over(transport.as_ref()) => opened,
        };
        let response = match opened {
            Ok(response) => response,
            Err(RemoteConnectionFailure::Replaced) => return,
            Err(RemoteConnectionFailure::Terminal { status, message }) => {
                let _ = events
                    .send(SessionCatalogEvent::RemoteFailed { status, message })
                    .await;
                return;
            }
            // Parked, it is recovering from nothing: the Remote answers, and
            // is asked nothing more until it allows what was asked.
            Err(RemoteConnectionFailure::Forbidden(refusal)) => {
                recovery.active = false;
                let wanted = refusal.required;
                let forbidden = SessionCatalogEvent::RemoteForbidden(refusal);
                if !parking.refused_before() && events.send(forbidden).await.is_err() {
                    return;
                }
                parking
                    .wait(transport.allowed_again(wanted), &mut recovery.backoff)
                    .await;
                continue;
            }
            // A Remote no longer held is reached by no retry: once removed it
            // is gone, and renamed it is read under its new name.
            Err(RemoteConnectionFailure::Removed(_)) => {
                let _ = events.send(SessionCatalogEvent::RemoteRemoved).await;
                return;
            }
            Err(RemoteConnectionFailure::Transient(unreachable)) => {
                if !recovery
                    .wait_after_failure(
                        &events,
                        &mut try_now,
                        &mut connection_replaced,
                        unreachable,
                    )
                    .await
                {
                    return;
                }
                continue;
            }
            Err(RemoteConnectionFailure::Rejected(_) | RemoteConnectionFailure::Missing(_)) => {
                if !recovery
                    .wait_after_failure(&events, &mut try_now, &mut connection_replaced, None)
                    .await
                {
                    return;
                }
                continue;
            }
        };
        let permit = fence.advance();
        let (hydrated, hydration) = oneshot::channel();
        let replaced_outcome = {
            let consumption = consume_session_catalog_inner(
                response,
                &events,
                &mut known_session_ids,
                hydrated,
                true,
                None,
                Some(&permit),
            );
            tokio::pin!(consumption);
            tokio::pin!(hydration);
            tokio::select! {
                biased;
                _ = connection_replaced.changed() => {
                    fence.fence();
                    None
                }
                outcome = &mut consumption => {
                    if (&mut hydration).await.is_ok() {
                        parking.allowed();
                        if recovery.hydrated()
                            && events.send(SessionCatalogEvent::RemoteRecovered).await.is_err()
                        {
                            return;
                        }
                    }
                    Some(outcome)
                }
                hydrated = &mut hydration => {
                    if hydrated.is_err() {
                        return;
                    }
                    parking.allowed();
                    if recovery.hydrated()
                        && events.send(SessionCatalogEvent::RemoteRecovered).await.is_err()
                    {
                        return;
                    }
                    tokio::select! {
                        biased;
                        _ = connection_replaced.changed() => {
                            fence.fence();
                            None
                        }
                        outcome = consumption => Some(outcome),
                    }
                }
            }
        };
        let Some(outcome) = replaced_outcome else {
            // Connection replaced: old publisher fenced and body dropped
            // immediately without waiting on a vanished producer; reopen on
            // the replacement connection right away.
            recovery.reset_schedule();
            continue;
        };
        match outcome {
            Ok(SessionCatalogOutcome::ReceiverClosed) => return,
            Ok(SessionCatalogOutcome::Disconnected) | Err(_) => {
                if !recovery
                    .wait_after_failure(&events, &mut try_now, &mut connection_replaced, None)
                    .await
                {
                    return;
                }
            }
        }
    }
}

/// How a Session catalog stream's reading ended.
pub enum SessionCatalogOutcome {
    /// The stream ended, cleanly or not, for its reader to open again.
    Disconnected,
    /// Nothing is left to hear what it reads.
    ReceiverClosed,
}

/// Reads the Session catalog stream `response` opened into `events`, saying
/// through `hydrated` when its snapshot has been taken. The Model Catalog it
/// pushes is passed on only where `forward_models` says so. Where
/// `announced` is given, nothing after the snapshot is passed on until it
/// says the connection the snapshot hydrates has been announced, so a reader
/// hears it is connected before anything the stream pushes.
///
/// Each event is passed on as the `E` it makes, so a reader with an event
/// type of its own hears this one's among them.
pub async fn consume_session_catalog<E: From<SessionCatalogEvent>>(
    response: TransportResponse,
    events: &mpsc::Sender<E>,
    known_session_ids: &mut Option<HashSet<SessionId>>,
    hydrated: oneshot::Sender<Vec<CheckoutSummary>>,
    forward_models: bool,
    announced: Option<oneshot::Receiver<()>>,
) -> Result<SessionCatalogOutcome> {
    consume_session_catalog_inner(
        response,
        events,
        known_session_ids,
        hydrated,
        forward_models,
        announced,
        None,
    )
    .await
}

async fn publish_catalog_event<E: From<SessionCatalogEvent>>(
    events: &mpsc::Sender<E>,
    permit: Option<&PublisherPermit>,
    event: SessionCatalogEvent,
) -> std::result::Result<bool, ()> {
    match permit {
        Some(permit) => permit.publish(events, E::from(event)).await,
        None => events
            .send(E::from(event))
            .await
            .map(|()| true)
            .map_err(|_| ()),
    }
}

async fn consume_session_catalog_inner<E: From<SessionCatalogEvent>>(
    response: TransportResponse,
    events: &mpsc::Sender<E>,
    known_session_ids: &mut Option<HashSet<SessionId>>,
    hydrated: oneshot::Sender<Vec<CheckoutSummary>>,
    forward_models: bool,
    mut announced: Option<oneshot::Receiver<()>>,
    permit: Option<&PublisherPermit>,
) -> Result<SessionCatalogOutcome> {
    let mut stream = response.into_body().into_data_stream().eventsource();
    let mut revision = None;
    let mut hydrated = Some(hydrated);
    while let Some(next) = stream.next().await {
        let event = match next {
            Ok(event) => event,
            Err(EventStreamError::Transport(_)) => return Ok(SessionCatalogOutcome::Disconnected),
            Err(error) => bail!("Session catalog stream failed: {error}"),
        };
        let Some(event) = decode_event(event, revision)? else {
            continue;
        };
        match event {
            Pushed::Snapshot(snapshot) => {
                let initial_checkout_states = snapshot.checkout_states.clone();
                let reconnect_snapshot = known_session_ids.is_some().then(|| snapshot.clone());
                let snapshot_revision = snapshot.revision;
                let deleted = reconcile_snapshot(known_session_ids, snapshot);
                revision = Some(snapshot_revision);
                for session_id in deleted {
                    match publish_catalog_event(
                        events,
                        permit,
                        SessionCatalogEvent::SessionDeleted(SessionDeleted { session_id }),
                    )
                    .await
                    {
                        Ok(true) => {}
                        Ok(false) => return Ok(SessionCatalogOutcome::Disconnected),
                        Err(()) => return Ok(SessionCatalogOutcome::ReceiverClosed),
                    }
                }
                if let Some(snapshot) = reconnect_snapshot {
                    match publish_catalog_event(
                        events,
                        permit,
                        SessionCatalogEvent::SessionCatalogReconciled(snapshot),
                    )
                    .await
                    {
                        Ok(true) => {}
                        Ok(false) => return Ok(SessionCatalogOutcome::Disconnected),
                        Err(()) => return Ok(SessionCatalogOutcome::ReceiverClosed),
                    }
                }
                if let Some(hydrated) = hydrated.take() {
                    let _ = hydrated.send(initial_checkout_states);
                    if let Some(announced) = announced.take() {
                        // A connection given up on before it was announced
                        // lets the stream go on all the same.
                        let _ = announced.await;
                    }
                }
            }
            Pushed::Update(update) => {
                let announced = apply_update(known_session_ids, update.change)?;
                revision = Some(update.revision);
                match publish_catalog_event(events, permit, announced).await {
                    Ok(true) => {}
                    Ok(false) => return Ok(SessionCatalogOutcome::Disconnected),
                    Err(()) => return Ok(SessionCatalogOutcome::ReceiverClosed),
                }
            }
            Pushed::Models(catalog) => {
                if forward_models {
                    match publish_catalog_event(
                        events,
                        permit,
                        SessionCatalogEvent::ModelCatalog(catalog),
                    )
                    .await
                    {
                        Ok(true) => {}
                        Ok(false) => return Ok(SessionCatalogOutcome::Disconnected),
                        Err(()) => return Ok(SessionCatalogOutcome::ReceiverClosed),
                    }
                }
            }
            Pushed::Skill(catalog) => {
                match publish_catalog_event(
                    events,
                    permit,
                    SessionCatalogEvent::SkillCatalogUpdated(catalog),
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => return Ok(SessionCatalogOutcome::Disconnected),
                    Err(()) => return Ok(SessionCatalogOutcome::ReceiverClosed),
                }
            }
            Pushed::Workspaces(listing) => {
                match publish_catalog_event(
                    events,
                    permit,
                    SessionCatalogEvent::WorkspaceListing(listing),
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => return Ok(SessionCatalogOutcome::Disconnected),
                    Err(()) => return Ok(SessionCatalogOutcome::ReceiverClosed),
                }
            }
        }
    }
    Ok(SessionCatalogOutcome::Disconnected)
}

fn reconcile_snapshot(
    known_session_ids: &mut Option<HashSet<SessionId>>,
    snapshot: SessionCatalogSnapshot,
) -> Vec<SessionId> {
    let next_ids = snapshot.session_ids.into_iter().collect::<HashSet<_>>();
    let mut deleted = known_session_ids
        .as_ref()
        .map(|known| known.difference(&next_ids).copied().collect::<Vec<_>>())
        .unwrap_or_default();
    deleted.sort_unstable_by_key(ToString::to_string);
    *known_session_ids = Some(next_ids);
    deleted
}

/// Folds one catalog change into what this client knows the catalog holds, and
/// answers with the event a reader should hear about. Every change is worth
/// hearing: a surface listing Sessions is only as truthful as the last change
/// it was told about.
fn apply_update(
    known_session_ids: &mut Option<HashSet<SessionId>>,
    change: SessionCatalogChange,
) -> Result<SessionCatalogEvent> {
    let known = known_session_ids
        .as_mut()
        .expect("a catalog update is decoded only after its snapshot");
    match change {
        SessionCatalogChange::Invalidated { session_id } => {
            if !known.contains(&session_id) {
                bail!("Session catalog invalidated an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionCatalogInvalidated { session_id })
        }
        SessionCatalogChange::CheckoutStateChanged {
            checkout_id,
            checkout_state,
        } => Ok(SessionCatalogEvent::CheckoutStateChanged(
            CheckoutStateChanged {
                checkout_id,
                checkout_state,
            },
        )),
        SessionCatalogChange::Created { session_id } => {
            if !known.insert(session_id) {
                bail!("Session catalog created an existing Session");
            }
            Ok(SessionCatalogEvent::SessionCreated(SessionCreated {
                session_id,
            }))
        }
        SessionCatalogChange::Deleted { session_id } => {
            if !known.remove(&session_id) {
                bail!("Session catalog deleted an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionDeleted(SessionDeleted {
                session_id,
            }))
        }
        SessionCatalogChange::TitleChanged {
            session_id,
            title,
            icon,
            title_pending,
        } => {
            if !known.contains(&session_id) {
                bail!("Session catalog retitled an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionTitleChanged(
                SessionTitleChanged {
                    session_id,
                    title,
                    icon,
                    title_pending,
                },
            ))
        }
        SessionCatalogChange::TitlePendingChanged {
            session_id,
            title_pending,
        } => {
            if !known.contains(&session_id) {
                bail!("Session catalog changed title_pending on an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionTitlePendingChanged(
                SessionTitlePendingChanged {
                    session_id,
                    title_pending,
                },
            ))
        }
        SessionCatalogChange::SettlementChanged {
            session_id,
            settled_at,
        } => {
            if !known.contains(&session_id) {
                bail!("Session catalog settled an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionSettlementChanged(
                SessionSettlementChanged {
                    session_id,
                    settled_at,
                },
            ))
        }
        SessionCatalogChange::WorkingChanged {
            session_id,
            working_since,
        } => {
            if !known.contains(&session_id) {
                bail!("Session catalog reported work on an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionWorkingChanged(
                SessionWorkingChanged {
                    session_id,
                    working_since,
                },
            ))
        }
        SessionCatalogChange::MonitoringChanged {
            session_id,
            monitoring_since,
        } => {
            if !known.contains(&session_id) {
                bail!("Session catalog reported Monitoring on an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionMonitoringChanged(
                SessionMonitoringChanged {
                    session_id,
                    monitoring_since,
                },
            ))
        }
        SessionCatalogChange::StandingInputsChanged { session_id, inputs } => {
            if !known.contains(&session_id) {
                bail!("Session catalog reported Standing on an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionStandingInputsChanged(
                SessionStandingInputsChanged { session_id, inputs },
            ))
        }
        SessionCatalogChange::UsageChanged {
            session_id,
            total_usage,
            own_cost,
        } => {
            if !known.contains(&session_id) {
                bail!("Session catalog reported Usage on an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionUsageChanged(
                SessionUsageChanged {
                    session_id,
                    total_usage,
                    own_cost,
                },
            ))
        }
        SessionCatalogChange::LinkedPullRequestsChanged {
            session_id,
            linked_pull_requests,
        } => {
            if !known.contains(&session_id) {
                bail!("Session catalog linked pull requests to an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionLinkedPullRequestsChanged(
                SessionLinkedPullRequestsChanged {
                    session_id,
                    linked_pull_requests,
                },
            ))
        }
        // Like a Workspace's Icon, a branch's pull request names no Session.
        SessionCatalogChange::BranchPullRequestChanged { status } => {
            Ok(SessionCatalogEvent::BranchPullRequestChanged(status))
        }
        // Unlike every other change here, this names no Session at all: a
        // Workspace may hold none this client currently lists, and it is
        // still worth telling every surface that lists one — the Landing
        // draws its current Workspace whether or not it has ever held work.
        SessionCatalogChange::WorkspaceIconChanged { workspace_id, icon } => Ok(
            SessionCatalogEvent::WorkspaceIconChanged(WorkspaceIconChanged { workspace_id, icon }),
        ),
        SessionCatalogChange::WorkspaceDescriptionChanged {
            workspace_id,
            description,
        } => Ok(SessionCatalogEvent::WorkspaceDescriptionChanged(
            WorkspaceDescriptionChanged {
                workspace_id,
                description,
            },
        )),
        SessionCatalogChange::LinkedIssuesChanged {
            session_id,
            linked_issues,
        } => {
            if !known.contains(&session_id) {
                bail!("Session catalog linked issues to an unknown Session");
            }
            Ok(SessionCatalogEvent::SessionLinkedIssuesChanged(
                SessionLinkedIssuesChanged {
                    session_id,
                    linked_issues,
                },
            ))
        }
        // A newer Server's change moves nothing this client knows the catalog
        // holds, and its reader hears that one was passed over.
        SessionCatalogChange::Unknown => Ok(SessionCatalogEvent::ChangeSkipped),
    }
}

enum Pushed {
    Snapshot(SessionCatalogSnapshot),
    Update(SessionCatalogUpdate),
    Skill(SkillCatalog),
    Models(ModelCatalog),
    Workspaces(WorkspaceListing),
}

/// What `event` carries, and `None` for an event under a name this reader was
/// built without, which a newer Server may send and which is passed over
/// (ADR-0078).
fn decode_event(event: Event, revision: Option<SessionCatalogRevision>) -> Result<Option<Pushed>> {
    let decoded = match event.event.as_str() {
        SESSION_CATALOG_SNAPSHOT_EVENT if revision.is_none() => {
            let snapshot: SessionCatalogSnapshot =
                serde_json::from_str(&event.data).context("decode Session catalog snapshot")?;
            validate_event_id(&event.id, snapshot.revision)?;
            Ok(Pushed::Snapshot(snapshot))
        }
        SESSION_CATALOG_SNAPSHOT_EVENT => bail!("Session catalog sent more than one snapshot"),
        SESSION_CATALOG_UPDATED_EVENT => {
            let Some(previous) = revision else {
                bail!("Session catalog updated before its snapshot");
            };
            let update: SessionCatalogUpdate =
                serde_json::from_str(&event.data).context("decode Session catalog update")?;
            validate_event_id(&event.id, update.revision)?;
            if !update.revision.immediately_follows(previous) {
                bail!("Session catalog revision sequence is discontinuous");
            }
            Ok(Pushed::Update(update))
        }
        MODEL_CATALOG_EVENT => {
            let catalog = serde_json::from_str(&event.data).context("decode Model Catalog")?;
            Ok(Pushed::Models(catalog))
        }
        SKILL_CATALOG_UPDATED_EVENT => {
            let catalog: SkillCatalog =
                serde_json::from_str(&event.data).context("decode Skill Catalog update")?;
            Ok(Pushed::Skill(catalog))
        }
        WORKSPACE_LISTING_EVENT => {
            let listing = serde_json::from_str(&event.data).context("decode Workspace listing")?;
            Ok(Pushed::Workspaces(listing))
        }
        name => {
            tracing::debug!(
                event = name,
                "passed over a Session catalog event this build does not know"
            );
            return Ok(None);
        }
    };
    decoded.map(Some)
}

fn validate_event_id(id: &str, revision: SessionCatalogRevision) -> Result<()> {
    if id == revision.0.to_string() {
        Ok(())
    } else {
        bail!("Session catalog event id does not match its revision")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::{PeerCapability, SessionErrorCode, SessionTimestamp},
        testing::{ScriptedTransport, open_stream_of, stream_of, unreachable},
    };

    #[test]
    fn reconnect_snapshot_recovers_a_missed_deletion() {
        let retained = SessionId::new();
        let deleted = SessionId::new();
        let created_after_connect = SessionId::new();
        let mut known = None;

        assert!(
            reconcile_snapshot(
                &mut known,
                SessionCatalogSnapshot {
                    workspace_paths: Default::default(),
                    revision: SessionCatalogRevision::INITIAL,
                    session_ids: vec![retained, deleted],
                    checkout_states: Vec::new(),
                },
            )
            .is_empty(),
            "initial hydration does not report historical deletions"
        );
        assert_eq!(
            apply_update(
                &mut known,
                SessionCatalogChange::Created {
                    session_id: created_after_connect,
                },
            )
            .expect("track the created Session"),
            SessionCatalogEvent::SessionCreated(SessionCreated {
                session_id: created_after_connect,
            }),
            "a Session another client made is announced to every client listing Sessions"
        );

        assert_eq!(
            reconcile_snapshot(
                &mut known,
                SessionCatalogSnapshot {
                    workspace_paths: Default::default(),
                    revision: SessionCatalogRevision(4),
                    session_ids: vec![retained, created_after_connect],
                    checkout_states: Vec::new(),
                },
            ),
            vec![deleted],
            "reconnect reconciliation reports the deletion missed while disconnected"
        );
    }

    #[test]
    fn a_working_change_is_announced_for_a_listed_session_and_refused_for_an_unknown_one() {
        let listed = SessionId::new();
        let mut known = None;
        reconcile_snapshot(
            &mut known,
            SessionCatalogSnapshot {
                workspace_paths: Default::default(),
                revision: SessionCatalogRevision::INITIAL,
                session_ids: vec![listed],
                checkout_states: Vec::new(),
            },
        );

        assert_eq!(
            apply_update(
                &mut known,
                SessionCatalogChange::WorkingChanged {
                    session_id: listed,
                    working_since: Some(SessionTimestamp(7)),
                },
            )
            .expect("announce the Turn another client's Session is running"),
            SessionCatalogEvent::SessionWorkingChanged(SessionWorkingChanged {
                session_id: listed,
                working_since: Some(SessionTimestamp(7)),
            }),
            "a Turn starting in a Session this client never opened is \
             announced to every surface listing it"
        );
        assert!(
            apply_update(
                &mut known,
                SessionCatalogChange::WorkingChanged {
                    session_id: SessionId::new(),
                    working_since: None,
                },
            )
            .is_err(),
            "work reported on a Session the catalog never listed is a \
             discontinuity, not something to draw"
        );
    }

    #[test]
    fn a_monitoring_change_is_announced_for_a_listed_session_and_refused_for_an_unknown_one() {
        let listed = SessionId::new();
        let mut known = None;
        reconcile_snapshot(
            &mut known,
            SessionCatalogSnapshot {
                workspace_paths: Default::default(),
                revision: SessionCatalogRevision::INITIAL,
                session_ids: vec![listed],
                checkout_states: Vec::new(),
            },
        );

        assert_eq!(
            apply_update(
                &mut known,
                SessionCatalogChange::MonitoringChanged {
                    session_id: listed,
                    monitoring_since: Some(SessionTimestamp(9)),
                },
            )
            .expect("announce the Watch another client's Session is waiting on"),
            SessionCatalogEvent::SessionMonitoringChanged(SessionMonitoringChanged {
                session_id: listed,
                monitoring_since: Some(SessionTimestamp(9)),
            })
        );
        assert!(
            apply_update(
                &mut known,
                SessionCatalogChange::MonitoringChanged {
                    session_id: SessionId::new(),
                    monitoring_since: None,
                },
            )
            .is_err(),
            "Monitoring reported on a Session the catalog never listed is a discontinuity"
        );
    }

    #[tokio::test]
    async fn an_event_a_newer_server_added_is_passed_over_and_the_stream_goes_on() {
        let listed = SessionId::new();
        let created = SessionId::new();
        let snapshot = SessionCatalogSnapshot {
            workspace_paths: Default::default(),
            revision: SessionCatalogRevision(2),
            session_ids: vec![listed],
            checkout_states: Vec::new(),
        };
        let update = SessionCatalogUpdate {
            revision: SessionCatalogRevision(3),
            change: SessionCatalogChange::Created {
                session_id: created,
            },
        };
        let response = stream_of(&[
            (
                SESSION_CATALOG_SNAPSHOT_EVENT,
                Some(2),
                serde_json::to_string(&snapshot).expect("encode the snapshot"),
            ),
            // One a newer Server sends with no revision of its own, and one
            // with a shape this build could not read even if it knew the name.
            (
                "session_catalog_weather",
                None,
                r#"{"sky":"clear"}"#.to_owned(),
            ),
            ("server_horoscope", Some(9), "not json at all".to_owned()),
            (
                SESSION_CATALOG_UPDATED_EVENT,
                Some(3),
                serde_json::to_string(&update).expect("encode the update"),
            ),
        ]);
        let (events, mut received) = mpsc::channel::<SessionCatalogEvent>(8);
        let (hydrated, was_hydrated) = oneshot::channel();
        let mut known = None;

        let outcome = consume_session_catalog(response, &events, &mut known, hydrated, true, None)
            .await
            .expect("an event this build does not know breaks nothing");

        assert!(matches!(outcome, SessionCatalogOutcome::Disconnected));
        was_hydrated
            .await
            .expect("the snapshot hydrated the stream");
        drop(events);
        assert_eq!(
            received.recv().await,
            Some(SessionCatalogEvent::SessionCreated(SessionCreated {
                session_id: created
            })),
            "the change after the events passed over follows its snapshot unbroken"
        );
        assert_eq!(received.recv().await, None);
        assert_eq!(known, Some(HashSet::from([listed, created])));
    }

    #[tokio::test]
    async fn a_change_a_newer_server_added_is_said_skipped_and_the_stream_goes_on() {
        let listed = SessionId::new();
        let created = SessionId::new();
        let snapshot = SessionCatalogSnapshot {
            workspace_paths: Default::default(),
            revision: SessionCatalogRevision(2),
            session_ids: vec![listed],
            checkout_states: Vec::new(),
        };
        let update = SessionCatalogUpdate {
            revision: SessionCatalogRevision(4),
            change: SessionCatalogChange::Created {
                session_id: created,
            },
        };
        let response = stream_of(&[
            (
                SESSION_CATALOG_SNAPSHOT_EVENT,
                Some(2),
                serde_json::to_string(&snapshot).expect("encode the snapshot"),
            ),
            (
                SESSION_CATALOG_UPDATED_EVENT,
                Some(3),
                serde_json::json!({
                    "revision": 3,
                    "change": { "type": "session_mood_changed", "session_id": listed },
                })
                .to_string(),
            ),
            (
                SESSION_CATALOG_UPDATED_EVENT,
                Some(4),
                serde_json::to_string(&update).expect("encode the update"),
            ),
        ]);
        let (events, mut received) = mpsc::channel::<SessionCatalogEvent>(8);
        let (hydrated, _was_hydrated) = oneshot::channel();
        let mut known = None;

        let outcome = consume_session_catalog(response, &events, &mut known, hydrated, true, None)
            .await
            .expect("a change this build does not know ends nothing");

        assert!(matches!(outcome, SessionCatalogOutcome::Disconnected));
        drop(events);
        assert_eq!(
            received.recv().await,
            Some(SessionCatalogEvent::ChangeSkipped),
            "the reader is told something was passed over"
        );
        assert_eq!(
            received.recv().await,
            Some(SessionCatalogEvent::SessionCreated(SessionCreated {
                session_id: created
            })),
            "the revision it carried counts, so the next follows it unbroken"
        );
        assert_eq!(received.recv().await, None);
        assert_eq!(known, Some(HashSet::from([listed, created])));
    }

    #[tokio::test]
    async fn a_subscription_told_to_try_now_skips_its_backoff() {
        let listed = SessionId::new();
        let snapshot = SessionCatalogSnapshot {
            workspace_paths: Default::default(),
            revision: SessionCatalogRevision(2),
            session_ids: vec![listed],
            checkout_states: Vec::new(),
        };
        let transport = Arc::new(ScriptedTransport::new(vec![
            Err(unreachable()),
            Ok(open_stream_of(&[(
                SESSION_CATALOG_SNAPSHOT_EVENT,
                Some(2),
                serde_json::to_string(&snapshot).expect("encode the snapshot"),
            )])),
        ]));
        let hour = Duration::from_secs(3600);
        let mut subscription =
            SessionCatalogSubscription::open_attached(transport.clone(), hour, hour);
        let deadline = Duration::from_secs(10);
        let mut next = async || {
            tokio::time::timeout(deadline, subscription.next())
                .await
                .expect("the subscription answers in time")
        };

        assert!(
            matches!(
                next().await,
                Some(SessionCatalogEvent::Recovering(status))
                    if status.retry_in >= hour / 2 && status.retry_in <= hour
            ),
            "the first try fails, and the next is jittered within [hour/2, hour]"
        );
        transport.say_try_now();

        assert_eq!(
            next().await,
            Some(SessionCatalogEvent::SessionCatalogReconciled(snapshot)),
            "the catalog is read again at once rather than an hour on"
        );
        assert_eq!(next().await, Some(SessionCatalogEvent::RemoteRecovered));
    }

    /// A catalog's snapshot listing `session_ids` at `revision`.
    fn catalog_snapshot(revision: u64, session_ids: Vec<SessionId>) -> SessionCatalogSnapshot {
        SessionCatalogSnapshot {
            workspace_paths: Default::default(),
            revision: SessionCatalogRevision(revision),
            session_ids,
            checkout_states: Vec::new(),
        }
    }

    /// The stream of `snapshot` and then `updates`, left open after them as a
    /// live stream stays open.
    fn catalog_stream(
        snapshot: &SessionCatalogSnapshot,
        updates: &[SessionCatalogUpdate],
    ) -> std::result::Result<TransportResponse, crate::protocol::SessionError> {
        let mut events = vec![(
            SESSION_CATALOG_SNAPSHOT_EVENT,
            Some(snapshot.revision.0),
            serde_json::to_string(snapshot).expect("encode the snapshot"),
        )];
        events.extend(updates.iter().map(|update| {
            (
                SESSION_CATALOG_UPDATED_EVENT,
                Some(update.revision.0),
                serde_json::to_string(update).expect("encode the update"),
            )
        }));
        Ok(open_stream_of(&events))
    }

    fn catalog_at(revision: u64, open: bool) -> TransportResponse {
        let snapshot = SessionCatalogSnapshot {
            workspace_paths: Default::default(),
            revision: SessionCatalogRevision(revision),
            session_ids: Vec::new(),
            checkout_states: Vec::new(),
        };
        let events = [(
            SESSION_CATALOG_SNAPSHOT_EVENT,
            Some(revision),
            serde_json::to_string(&snapshot).expect("encode the snapshot"),
        )];
        if open {
            open_stream_of(&events)
        } else {
            stream_of(&events)
        }
    }

    fn withheld() -> TransportResponse {
        crate::testing::refusal(
            http::StatusCode::FORBIDDEN,
            &crate::protocol::SessionError::capability_required(PeerCapability::SessionsRead),
        )
    }

    /// A catalog withheld is said to be once, and asked for again only once it
    /// is said to be allowed: the hour its reader would wait between tries is
    /// never waited, since nothing is tried. It reads on with no word of a
    /// recovery, as it was never out of reach.
    #[tokio::test(start_paused = true)]
    async fn a_catalog_withheld_is_asked_for_again_only_once_it_is_allowed() {
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(withheld()),
            Ok(catalog_at(2, true)),
        ]));
        let backoff = Duration::from_millis(5);
        let mut subscription =
            SessionCatalogSubscription::open_attached(transport.clone(), backoff, backoff);

        assert_eq!(
            subscription.next().await,
            Some(SessionCatalogEvent::RemoteForbidden(PeerRefusal {
                code: SessionErrorCode::PeerCapabilityRequired,
                message: PeerCapability::SessionsRead.refusal().to_owned(),
                required: Some(PeerCapability::SessionsRead),
                posture_ceiling: None,
            }))
        );
        let silent = tokio::time::timeout(Duration::from_secs(86_400), subscription.next()).await;
        assert!(silent.is_err(), "nothing more is said in a day: {silent:?}");
        // Told to try now, as a new network path tells every reader, it still
        // has nothing to ask.
        transport.say_try_now();
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(transport.asked(), 1, "and nothing more asked");
        assert_eq!(
            transport.waited_for(),
            [Some(PeerCapability::SessionsRead)],
            "it waits for what it was refused for want of"
        );

        transport.say_allowed();
        assert!(matches!(
            subscription.next().await,
            Some(SessionCatalogEvent::SessionCatalogReconciled(_))
        ));
        assert_eq!(transport.asked(), 2);
    }

    /// A Server that says a catalog is allowed and refuses it all the same is
    /// asked no faster than one failing is.
    #[tokio::test(start_paused = true)]
    async fn a_catalog_refused_though_said_to_be_allowed_waits_out_its_backoff() {
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(withheld()),
            Ok(withheld()),
            Ok(catalog_at(2, true)),
        ]));
        let hour = Duration::from_secs(3600);
        let mut subscription =
            SessionCatalogSubscription::open_attached(transport.clone(), hour, hour);
        let until_waiting = async |times: usize| {
            while transport.waited_for().len() < times {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        until_waiting(1).await;
        let begun = tokio::time::Instant::now();
        transport.say_allowed();
        until_waiting(2).await;
        assert!(
            begun.elapsed() >= hour / 2 && begun.elapsed() <= hour + Duration::from_secs(1),
            "{:?}",
            begun.elapsed()
        );
        assert_eq!(transport.asked(), 2);
        transport.say_allowed();

        assert!(matches!(
            subscription.next().await,
            Some(SessionCatalogEvent::RemoteForbidden(_))
        ));
        assert!(
            matches!(
                subscription.next().await,
                Some(SessionCatalogEvent::SessionCatalogReconciled(_))
            ),
            "it is said to be withheld once"
        );
    }

    #[tokio::test]
    async fn a_gap_in_the_catalog_is_recovered_by_a_fresh_snapshot_that_reports_what_went_missing()
    {
        let kept = SessionId::new();
        let gone = SessionId::new();
        let before = catalog_snapshot(2, vec![kept, gone]);
        // A change after a missing one: revision 3 never arrived.
        let skipped = SessionCatalogUpdate {
            revision: SessionCatalogRevision(4),
            change: SessionCatalogChange::Created {
                session_id: SessionId::new(),
            },
        };
        // Meanwhile `gone` was deleted, and the fresh connection counts its
        // revisions afresh.
        let after = catalog_snapshot(1, vec![kept]);
        let transport = Arc::new(ScriptedTransport::new(vec![
            catalog_stream(&before, &[skipped]),
            catalog_stream(&after, &[]),
        ]));
        let backoff = Duration::from_millis(1);
        let mut subscription =
            SessionCatalogSubscription::open_attached(transport.clone(), backoff, backoff);
        let deadline = Duration::from_secs(10);
        let mut next = async || {
            tokio::time::timeout(deadline, subscription.next())
                .await
                .expect("the subscription answers in time")
        };

        assert_eq!(
            next().await,
            Some(SessionCatalogEvent::SessionCatalogReconciled(before)),
            "the first snapshot reconciles whatever was listed as the stream opened"
        );
        assert!(
            matches!(
                next().await,
                Some(SessionCatalogEvent::Recovering(RecoveryStatus {
                    attempt: 1,
                    ..
                }))
            ),
            "a change after a missing one is not passed on: the reading recovers"
        );
        assert_eq!(
            next().await,
            Some(SessionCatalogEvent::SessionDeleted(SessionDeleted {
                session_id: gone
            })),
            "the Session deleted while the reader was away is announced"
        );
        assert_eq!(
            next().await,
            Some(SessionCatalogEvent::SessionCatalogReconciled(after))
        );
        assert_eq!(next().await, Some(SessionCatalogEvent::RemoteRecovered));
        assert_eq!(transport.asked(), 2);
    }

    #[tokio::test]
    async fn a_catalog_whose_pairing_is_refused_fails_without_trying_again() {
        let transport = Arc::new(ScriptedTransport::new(vec![Err(
            crate::protocol::SessionError::new(
                crate::protocol::SessionErrorCode::PairingAuthenticationFailed,
                "refused",
            ),
        )]));
        let backoff = Duration::from_millis(1);
        let mut subscription =
            SessionCatalogSubscription::open_attached(transport.clone(), backoff, backoff);
        let deadline = Duration::from_secs(10);
        let mut next = async || {
            tokio::time::timeout(deadline, subscription.next())
                .await
                .expect("the subscription answers in time")
        };

        assert!(matches!(
            next().await,
            Some(SessionCatalogEvent::RemoteFailed {
                status: RemoteStatus::Revoked,
                ..
            })
        ));
        assert_eq!(next().await, None, "the reading has ended");
        assert_eq!(
            transport.asked(),
            1,
            "nothing tries a revoked Pairing again"
        );
    }

    #[tokio::test]
    async fn a_catalog_whose_remote_is_not_found_ends_as_removed_without_recovering() {
        let transport = Arc::new(ScriptedTransport::new(vec![Err(
            crate::protocol::SessionError::new(
                crate::protocol::SessionErrorCode::RemoteNotFound,
                "Remote not found",
            ),
        )]));
        let backoff = Duration::from_millis(1);
        let mut subscription =
            SessionCatalogSubscription::open_attached(transport.clone(), backoff, backoff);
        let deadline = Duration::from_secs(10);
        let mut next = async || {
            tokio::time::timeout(deadline, subscription.next())
                .await
                .expect("the subscription answers in time")
        };

        assert_eq!(
            next().await,
            Some(SessionCatalogEvent::RemoteRemoved),
            "RemoteNotFound ends directly as removed with no transient Recovering"
        );
        assert_eq!(next().await, None, "the reading has ended");
        assert_eq!(transport.asked(), 1, "nothing tries a removed Remote again");
    }

    #[tokio::test]
    async fn connection_replacement_fences_vanished_catalog_producer_and_reconciles_lower_revision()
    {
        let kept = SessionId::new();
        let deleted = SessionId::new();
        let before = catalog_snapshot(9, vec![kept, deleted]);
        let after = catalog_snapshot(2, vec![kept]);

        let (old_tx, old_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
        let old_event = format!(
            "event: {SESSION_CATALOG_SNAPSHOT_EVENT}\nid: 9\ndata: {}\n\n",
            serde_json::to_string(&before).unwrap()
        );
        old_tx.send(bytes::Bytes::from(old_event)).unwrap();
        let old_stream = futures_util::stream::unfold(old_rx, |mut rx| async move {
            let chunk = rx.recv().await?;
            Some((
                Ok::<_, crate::transport::BodyError>(http_body::Frame::data(chunk)),
                rx,
            ))
        });
        let old_response =
            http::Response::new(http_body_util::StreamBody::new(old_stream).boxed_unsync());

        let hour = Duration::from_secs(3600);
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(old_response),
            catalog_stream(&after, &[]),
        ]));
        let mut subscription =
            SessionCatalogSubscription::open_attached(transport.clone(), hour, hour);
        let deadline = Duration::from_secs(10);
        let mut next = async || {
            tokio::time::timeout(deadline, subscription.next())
                .await
                .expect("catalog answers in time")
        };

        assert_eq!(
            next().await,
            Some(SessionCatalogEvent::SessionCatalogReconciled(before)),
        );

        // Replace connection while old producer stays open (vanished producer).
        transport.say_connection_replaced();

        assert_eq!(
            next().await,
            Some(SessionCatalogEvent::SessionDeleted(SessionDeleted {
                session_id: deleted,
            })),
        );
        assert_eq!(
            next().await,
            Some(SessionCatalogEvent::SessionCatalogReconciled(after)),
            "lower revision accepted after restart without waiting out backoff"
        );
        assert!(
            old_tx.is_closed(),
            "fenced old catalog body must be dropped immediately"
        );
        assert_eq!(transport.asked(), 2);
    }
}

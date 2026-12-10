//! The Session stream over a transport, and provider-neutral event decoding.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use tokio::{sync::mpsc, task::JoinHandle};

use crate::protocol::{
    PeerCapability, RemoteStatus, SESSION_SNAPSHOT_EVENT, SESSION_UPDATED_EVENT, SessionErrorCode,
    SessionId, SessionSnapshot, SessionUpdate,
};

use crate::{
    RecoveryBackoff, SessionEvent,
    remote_connection::{self, Parking, RemoteConnectionFailure},
    transport::{self, BodyError, Transport, TransportResponse, TryNow},
};

#[derive(Debug, Eq, PartialEq)]
pub struct SessionStreamError {
    kind: SessionStreamErrorKind,
    message: String,
}

#[derive(Debug, Eq, PartialEq)]
enum SessionStreamErrorKind {
    Transport,
    Protocol,
    Remote(RemoteStatus),
    /// The local Server no longer holds the Remote this stream was opened
    /// against (removed or renamed).
    RemoteRemoved,
    /// The Server holds no such Session.
    Missing(SessionId),
    /// The Remote does not let this side read it.
    Forbidden(Refused),
}

/// What a Remote refused a reader for what it may not do there under.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Refused {
    pub code: SessionErrorCode,
    /// The Capability wanting, where the Remote named one this build knows.
    pub required: Option<PeerCapability>,
}

impl SessionStreamError {
    fn transport(message: impl Into<String>) -> Self {
        Self {
            kind: SessionStreamErrorKind::Transport,
            message: message.into(),
        }
    }

    /// The stream's transport was bound to a Server replaced before the
    /// stream opened, which a fresh attach reaches the new one past.
    fn replaced() -> Self {
        Self::transport("The server this stream was opened against has been replaced")
    }

    fn protocol(error: anyhow::Error) -> Self {
        Self {
            kind: SessionStreamErrorKind::Protocol,
            message: error.to_string(),
        }
    }

    fn event_source(error: EventStreamError<BodyError>) -> Self {
        let message = format!("Session event stream failed: {error}");
        match error {
            EventStreamError::Transport(_) => Self::transport(message),
            EventStreamError::Utf8(_) | EventStreamError::Parser(_) => Self {
                kind: SessionStreamErrorKind::Protocol,
                message,
            },
        }
    }

    /// A stream the Remote it reads refused further use of its Pairing.
    pub fn remote(status: RemoteStatus, message: impl Into<String>) -> Self {
        Self {
            kind: SessionStreamErrorKind::Remote(status),
            message: message.into(),
        }
    }

    /// A stream whose local Server no longer holds the Remote it asked for.
    pub fn remote_removed(message: impl Into<String>) -> Self {
        Self {
            kind: SessionStreamErrorKind::RemoteRemoved,
            message: message.into(),
        }
    }

    /// A stream that sent what this build cannot read, which no recovery
    /// mends, for a test of what a Client does with one.
    #[cfg(any(test, feature = "test-support"))]
    pub fn unreadable_for_tests(message: impl Into<String>) -> Self {
        Self {
            kind: SessionStreamErrorKind::Protocol,
            message: message.into(),
        }
    }

    fn missing(session_id: SessionId, message: impl Into<String>) -> Self {
        Self {
            kind: SessionStreamErrorKind::Missing(session_id),
            message: message.into(),
        }
    }

    pub fn is_recoverable(&self) -> bool {
        self.kind == SessionStreamErrorKind::Transport
    }

    pub fn is_remote_removed(&self) -> bool {
        self.kind == SessionStreamErrorKind::RemoteRemoved
    }

    pub fn remote_status(&self) -> Option<RemoteStatus> {
        match self.kind {
            SessionStreamErrorKind::Remote(status) => Some(status),
            SessionStreamErrorKind::Transport
            | SessionStreamErrorKind::Protocol
            | SessionStreamErrorKind::RemoteRemoved
            | SessionStreamErrorKind::Forbidden(_)
            | SessionStreamErrorKind::Missing(_) => None,
        }
    }

    /// What the Remote refused this stream under, where it does not let this
    /// side read the Session. The Pairing stands and the Session may too, so
    /// it is worth opening again once the Remote allows it, and not before.
    pub fn forbidden(&self) -> Option<Refused> {
        match self.kind {
            SessionStreamErrorKind::Forbidden(refused) => Some(refused),
            _ => None,
        }
    }

    /// The Session this stream's Server says it no longer holds. A subscription
    /// only reports this having already heard from that Session, so it reads as
    /// the Session having been deleted — which may be news no catalog brings:
    /// a Subagent's Session goes unannounced with its parent.
    pub fn deleted_session(&self) -> Option<SessionId> {
        match self.kind {
            SessionStreamErrorKind::Missing(session_id) => Some(session_id),
            SessionStreamErrorKind::Transport
            | SessionStreamErrorKind::Protocol
            | SessionStreamErrorKind::Remote(_)
            | SessionStreamErrorKind::Forbidden(_)
            | SessionStreamErrorKind::RemoteRemoved => None,
        }
    }
}

impl std::fmt::Display for SessionStreamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SessionStreamError {}

/// How many decoded Session events a subscription holds that its reader has
/// not yet taken: how far a Server streaming a Turn may run ahead of the
/// client drawing it before the stream waits on the client.
pub const SESSION_EVENT_CAPACITY: usize = 32;

pub struct SessionSubscription {
    events: mpsc::Receiver<Result<SessionEvent, SessionStreamError>>,
    task: JoinHandle<()>,
}

impl SessionSubscription {
    /// The Session's stream as `transport` opens it, read to its end and not
    /// reopened.
    pub(crate) async fn open(transport: &dyn Transport, session_id: SessionId) -> Result<Self> {
        let response = open_response(transport, session_id)
            .await
            .map_err(|error| error.unwrap_or_else(SessionStreamError::replaced))
            .context("server rejected the Session event stream")?;
        let (events_tx, events_rx) = mpsc::channel(SESSION_EVENT_CAPACITY);
        let task = tokio::spawn(consume_once(response, session_id, events_tx));
        Ok(Self {
            events: events_rx,
            task,
        })
    }

    /// The Session's stream as `transport` opens it, opened again whenever
    /// it drops, and sooner where the transport says to try now. It ends
    /// once the transport says it never will be again, as a loopback
    /// transport bound to a local Server since replaced does.
    pub(crate) async fn open_attached(
        transport: Arc<dyn Transport>,
        session_id: SessionId,
        initial_backoff: Duration,
        max_backoff: Duration,
    ) -> Result<Self> {
        let try_now = transport.try_now();
        let response = open_response(transport.as_ref(), session_id)
            .await
            .map_err(|error| error.unwrap_or_else(SessionStreamError::replaced))
            .context("server rejected the Session event stream")?;
        let (events_tx, events_rx) = mpsc::channel(SESSION_EVENT_CAPACITY);
        let task = tokio::spawn(run_attached(
            transport,
            try_now,
            session_id,
            response,
            events_tx,
            RecoveryBackoff::new(initial_backoff, max_backoff),
        ));
        Ok(Self {
            events: events_rx,
            task,
        })
    }

    pub async fn next(&mut self) -> Option<Result<SessionEvent, SessionStreamError>> {
        self.events.recv().await
    }

    /// The next event if one is already waiting, without waiting for one:
    /// `None` when nothing has arrived yet, and `Some(None)` when the stream
    /// has ended — the end [`Self::next`] answers `None` for.
    ///
    /// A streaming Turn arrives as a run of small events, so a reader that
    /// draws what it holds can take every one already here before drawing
    /// once, rather than drawing once per event.
    pub fn try_next(&mut self) -> Option<Option<Result<SessionEvent, SessionStreamError>>> {
        match self.events.try_recv() {
            Ok(event) => Some(Some(event)),
            Err(mpsc::error::TryRecvError::Empty) => None,
            Err(mpsc::error::TryRecvError::Disconnected) => Some(None),
        }
    }

    /// A subscription fed by the sender it is returned with rather than by a
    /// Server, holding up to `capacity` events not yet taken.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fed_by(
        capacity: usize,
    ) -> (mpsc::Sender<Result<SessionEvent, SessionStreamError>>, Self) {
        let (events_tx, events_rx) = mpsc::channel(capacity);
        let subscription = Self {
            events: events_rx,
            task: tokio::spawn(std::future::ready(())),
        };
        (events_tx, subscription)
    }
}

/// The Session's stream as `transport` opens it, or why it would not open:
/// `None` where the transport will never open it again.
async fn open_response(
    transport: &dyn Transport,
    session_id: SessionId,
) -> std::result::Result<TransportResponse, Option<SessionStreamError>> {
    let response = transport
        .send(transport::get(&format!("/v1/sessions/{session_id}/events")))
        .await;
    remote_connection::classify(response)
        .await
        .map_err(|error| match error {
            RemoteConnectionFailure::Transient(_) => Some(SessionStreamError::transport(
                "Session stream is unavailable",
            )),
            RemoteConnectionFailure::Terminal { status, message } => {
                Some(SessionStreamError::remote(status, message))
            }
            RemoteConnectionFailure::Missing(message) => {
                Some(SessionStreamError::missing(session_id, message))
            }
            RemoteConnectionFailure::Removed(message) => {
                Some(SessionStreamError::remote_removed(message))
            }
            RemoteConnectionFailure::Forbidden {
                code,
                message,
                required,
            } => Some(SessionStreamError {
                kind: SessionStreamErrorKind::Forbidden(Refused { code, required }),
                message,
            }),
            // Whatever its code, a code this build does not know among
            // them, the refusal says why in its own words.
            RemoteConnectionFailure::Rejected(message) => {
                Some(SessionStreamError::protocol(anyhow::anyhow!(message)))
            }
            RemoteConnectionFailure::Replaced => None,
        })
}

impl Drop for SessionSubscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum StreamOutcome {
    Disconnected {
        hydrated: bool,
    },
    ReceiverClosed,
    Failed {
        error: SessionStreamError,
        hydrated: bool,
    },
}

async fn consume_once(
    response: TransportResponse,
    session_id: SessionId,
    events: mpsc::Sender<Result<SessionEvent, SessionStreamError>>,
) {
    if let StreamOutcome::Failed { error, .. } = consume(response, session_id, &events).await {
        let _ = events.send(Err(error)).await;
    }
}

async fn run_attached(
    transport: Arc<dyn Transport>,
    mut try_now: TryNow,
    session_id: SessionId,
    initial_response: TransportResponse,
    events: mpsc::Sender<Result<SessionEvent, SessionStreamError>>,
    mut backoff: RecoveryBackoff,
) {
    let mut response = Some(initial_response);
    let mut parking = Parking::default();
    loop {
        let next_response = match response.take() {
            Some(response) => Ok(response),
            None => open_response(transport.as_ref(), session_id).await,
        };
        let next_response = match next_response {
            Ok(response) => response,
            // The transport will not open it again: the stream ends, and its
            // reader attaches afresh.
            Err(None) => return,
            // What was read of the Session stands, and its reader hears of it
            // again once the Remote lets it be read.
            Err(Some(SessionStreamError {
                kind: SessionStreamErrorKind::Forbidden(refused),
                ..
            })) => {
                parking
                    .wait(transport.as_ref(), refused.required, &mut backoff)
                    .await;
                continue;
            }
            Err(Some(error)) if !error.is_recoverable() => {
                let _ = events.send(Err(error)).await;
                return;
            }
            Err(Some(_)) => {
                try_now.or_after(backoff.next()).await;
                continue;
            }
        };
        let hydrated = match consume(next_response, session_id, &events).await {
            StreamOutcome::Disconnected { hydrated } => hydrated,
            StreamOutcome::ReceiverClosed => return,
            StreamOutcome::Failed { error, hydrated } if error.is_recoverable() => hydrated,
            StreamOutcome::Failed { error, .. } => {
                let _ = events.send(Err(error)).await;
                return;
            }
        };
        if hydrated {
            parking.allowed();
            backoff.reset();
        }
        try_now.or_after(backoff.next()).await;
    }
}

/// Passes on what one opening of the Session's stream carries. Each opening
/// begins with a snapshot, which is taken as the Session stands, whatever
/// an earlier opening said: a Server stopped before it saved what it streamed
/// starts again behind it, and goes on from where it stands.
async fn consume(
    response: TransportResponse,
    session_id: SessionId,
    events: &mpsc::Sender<Result<SessionEvent, SessionStreamError>>,
) -> StreamOutcome {
    let mut stream = response.into_body().into_data_stream().eventsource();
    let mut saw_snapshot = false;
    let mut last_revision = None;
    while let Some(next) = stream.next().await {
        let event = match next {
            Ok(event) => {
                match decode_event(event, session_id, &mut saw_snapshot, &mut last_revision) {
                    Ok(Some(event)) => event,
                    Ok(None) => continue,
                    Err(error) => {
                        return StreamOutcome::Failed {
                            error: SessionStreamError::protocol(error),
                            hydrated: saw_snapshot,
                        };
                    }
                }
            }
            Err(error) => {
                return StreamOutcome::Failed {
                    error: SessionStreamError::event_source(error),
                    hydrated: saw_snapshot,
                };
            }
        };
        if events.send(Ok(event)).await.is_err() {
            return StreamOutcome::ReceiverClosed;
        }
    }
    StreamOutcome::Disconnected {
        hydrated: saw_snapshot,
    }
}

/// The Session event `event` carries, and `None` for one under a name this
/// reader was built without, which a newer Server may send and which is
/// passed over (ADR-0078).
fn decode_event(
    event: eventsource_stream::Event,
    session_id: SessionId,
    saw_snapshot: &mut bool,
    last_revision: &mut Option<crate::protocol::SessionRevision>,
) -> Result<Option<SessionEvent>> {
    let event_revision = || {
        event
            .id
            .parse::<u64>()
            .context("Session event has an invalid revision ID")
    };
    match event.event.as_str() {
        SESSION_SNAPSHOT_EVENT => {
            let event_revision = event_revision()?;
            if *saw_snapshot {
                bail!("Session stream sent more than one snapshot");
            }
            let snapshot: SessionSnapshot =
                serde_json::from_str(&event.data).context("decode Session snapshot")?;
            if snapshot.session.id != session_id {
                bail!("Session snapshot came from an unexpected Session");
            }
            if snapshot.revision.0 != event_revision {
                bail!("Session snapshot revision does not match its SSE ID");
            }
            *saw_snapshot = true;
            *last_revision = Some(snapshot.revision);
            Ok(Some(SessionEvent::snapshot(snapshot)))
        }
        SESSION_UPDATED_EVENT => {
            let event_revision = event_revision()?;
            if !*saw_snapshot {
                bail!("Session stream sent an update before its snapshot");
            }
            let update: SessionUpdate =
                serde_json::from_str(&event.data).context("decode Session update")?;
            if update.session_id != session_id {
                bail!("Session update came from an unexpected Session");
            }
            if update.revision.0 != event_revision {
                bail!("Session update revision does not match its SSE ID");
            }
            if !last_revision.is_some_and(|previous| update.revision.immediately_follows(previous))
            {
                bail!("Session update revision is not monotonic");
            }
            *last_revision = Some(update.revision);
            Ok(Some(SessionEvent::Updated(update)))
        }
        name => {
            tracing::debug!(
                event = name,
                "passed over a Session event this build does not know"
            );
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::{SessionChange, SessionError, SessionRevision},
        testing::{ScriptedTransport, session_snapshot as snapshot, stream_of, unreachable},
    };

    #[tokio::test]
    async fn an_event_a_newer_server_added_is_passed_over_and_the_stream_goes_on() {
        let session_id = SessionId::new();
        let opened = snapshot(session_id, 3);
        let retitled = SessionUpdate {
            session_id,
            revision: SessionRevision(4),
            changes: vec![SessionChange::TitleChanged {
                title: "Map the seams".to_owned(),
                icon: None,
                title_pending: false,
            }],
        };
        let response = stream_of(&[
            (
                SESSION_SNAPSHOT_EVENT,
                Some(3),
                serde_json::to_string(&opened).expect("encode the snapshot"),
            ),
            // One a newer Server sends with no revision of its own, and one
            // with a shape this build could not read even if it knew the name.
            (
                "session_mood_changed",
                None,
                r#"{"mood":"sunny"}"#.to_owned(),
            ),
            ("session_forecast", Some(99), "not json at all".to_owned()),
            (
                SESSION_UPDATED_EVENT,
                Some(4),
                serde_json::to_string(&retitled).expect("encode the update"),
            ),
        ]);
        let (events, mut received) = mpsc::channel(SESSION_EVENT_CAPACITY);

        let outcome = consume(response, session_id, &events).await;

        assert!(
            matches!(outcome, StreamOutcome::Disconnected { hydrated: true }),
            "the stream ends as its body does, not as a broken protocol"
        );
        drop(events);
        let mut read = Vec::new();
        while let Some(event) = received.recv().await {
            read.push(event.expect("nothing the stream carried was an error"));
        }
        assert_eq!(
            read,
            [
                SessionEvent::snapshot(opened),
                SessionEvent::Updated(retitled)
            ],
            "the events this build knows arrive in order, the others not at all"
        );
    }

    #[tokio::test]
    async fn a_change_or_activity_a_newer_server_added_arrives_without_ending_the_stream() {
        let session_id = SessionId::new();
        let opened = snapshot(session_id, 3);
        let activity_id = crate::protocol::ActivityId::new();
        let response = stream_of(&[
            (
                SESSION_SNAPSHOT_EVENT,
                Some(3),
                serde_json::to_string(&opened).expect("encode the snapshot"),
            ),
            (
                SESSION_UPDATED_EVENT,
                Some(4),
                serde_json::json!({
                    "session_id": session_id,
                    "revision": 4,
                    "changes": [
                        { "type": "session_mood_changed", "mood": "sunny" },
                        { "type": "activity_added", "activity": {
                            "kind": "deploy_preview", "id": activity_id,
                        } },
                    ],
                })
                .to_string(),
            ),
        ]);
        let (events, mut received) = mpsc::channel(SESSION_EVENT_CAPACITY);

        let outcome = consume(response, session_id, &events).await;

        assert!(
            matches!(outcome, StreamOutcome::Disconnected { hydrated: true }),
            "neither breaks the protocol"
        );
        drop(events);
        assert_eq!(
            received.recv().await,
            Some(Ok(SessionEvent::snapshot(opened)))
        );
        let Some(Ok(SessionEvent::Updated(update))) = received.recv().await else {
            panic!("the update arrives");
        };
        assert!(
            update.skips_a_change(),
            "its reader can tell one was skipped"
        );
        assert_eq!(
            update.changes[1],
            SessionChange::ActivityAdded {
                activity: crate::protocol::Activity::Unknown {
                    id: activity_id,
                    turn_id: None,
                    kind: "deploy_preview".to_owned(),
                },
            },
            "the Activity arrives as its placeholder"
        );
    }

    /// The stream of a Session's snapshot at `revision` alone, as a Server
    /// sends it before the Server ends it.
    fn snapshot_stream(session_id: SessionId, revision: u64) -> TransportResponse {
        stream_of(&[(
            SESSION_SNAPSHOT_EVENT,
            Some(revision),
            serde_json::to_string(&snapshot(session_id, revision)).expect("encode the snapshot"),
        )])
    }

    const DEADLINE: Duration = Duration::from_secs(10);

    async fn next_event(
        subscription: &mut SessionSubscription,
    ) -> Option<Result<SessionEvent, SessionStreamError>> {
        tokio::time::timeout(DEADLINE, subscription.next())
            .await
            .expect("the subscription answers in time")
    }

    /// Waits until `transport` has been sent `count` requests.
    async fn until_asked(transport: &ScriptedTransport, count: usize) {
        tokio::time::timeout(DEADLINE, async {
            while transport.asked() < count {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the reader asks in time");
    }

    #[tokio::test]
    async fn an_attached_stream_told_to_try_now_skips_its_backoff() {
        let session_id = SessionId::new();
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(snapshot_stream(session_id, 3)),
            Err(unreachable()),
            Ok(snapshot_stream(session_id, 4)),
        ]));
        let hour = Duration::from_secs(3600);
        let mut subscription =
            SessionSubscription::open_attached(transport.clone(), session_id, hour, hour)
                .await
                .expect("the stream opens");
        assert!(matches!(
            next_event(&mut subscription).await,
            Some(Ok(SessionEvent::Snapshot(_)))
        ));

        // Each wait is an hour long, and each is cut short.
        until_asked(&transport, 1).await;
        transport.say_try_now();
        until_asked(&transport, 2).await;
        transport.say_try_now();

        let Some(Ok(SessionEvent::Snapshot(reopened))) = next_event(&mut subscription).await else {
            panic!("the stream reopens without waiting out its backoff");
        };
        assert_eq!(reopened.revision, SessionRevision(4));
    }

    #[tokio::test]
    async fn an_attached_stream_whose_transport_will_not_reopen_it_ends_without_complaint() {
        let session_id = SessionId::new();
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(snapshot_stream(session_id, 3)),
            Err(SessionError::new(
                SessionErrorCode::ServerReplaced,
                "replaced",
            )),
        ]));
        let backoff = Duration::from_millis(1);
        let mut subscription =
            SessionSubscription::open_attached(transport, session_id, backoff, backoff)
                .await
                .expect("the stream opens");

        assert!(matches!(
            next_event(&mut subscription).await,
            Some(Ok(SessionEvent::Snapshot(_)))
        ));
        assert_eq!(
            next_event(&mut subscription).await,
            None,
            "the stream ends, for its reader to attach afresh, rather than fail"
        );
    }

    #[tokio::test]
    async fn a_gap_in_a_sessions_changes_fails_the_stream_rather_than_passing_it_on() {
        let session_id = SessionId::new();
        let skipped = SessionUpdate {
            session_id,
            // Revision 4 never arrived.
            revision: SessionRevision(5),
            changes: Vec::new(),
        };
        let transport = Arc::new(ScriptedTransport::new(vec![Ok(stream_of(&[
            (
                SESSION_SNAPSHOT_EVENT,
                Some(3),
                serde_json::to_string(&snapshot(session_id, 3)).expect("encode the snapshot"),
            ),
            (
                SESSION_UPDATED_EVENT,
                Some(5),
                serde_json::to_string(&skipped).expect("encode the update"),
            ),
        ]))]));
        let backoff = Duration::from_millis(1);
        let mut subscription =
            SessionSubscription::open_attached(transport.clone(), session_id, backoff, backoff)
                .await
                .expect("the stream opens");

        assert!(matches!(
            next_event(&mut subscription).await,
            Some(Ok(SessionEvent::Snapshot(_)))
        ));
        let Some(Err(error)) = next_event(&mut subscription).await else {
            panic!("a change after a missing one is no change to apply");
        };
        assert!(!error.is_recoverable(), "{error}");
        assert_eq!(error.deleted_session(), None);
        assert_eq!(
            next_event(&mut subscription).await,
            None,
            "the stream ends, for its reader to attach afresh"
        );
        assert_eq!(transport.asked(), 1, "nothing reopens a broken stream");
    }

    /// A Session withheld partway stands as it was read, and is read on once
    /// its Remote lets it be: the stream neither fails nor asks meanwhile.
    #[tokio::test(start_paused = true)]
    async fn a_session_withheld_on_reopening_is_read_on_once_it_is_allowed() {
        let session_id = SessionId::new();
        let withheld = || {
            Ok(crate::testing::refusal(
                http::StatusCode::FORBIDDEN,
                &SessionError::capability_required(PeerCapability::SessionsRead),
            ))
        };
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(snapshot_stream(session_id, 3)),
            withheld(),
            Ok(snapshot_stream(session_id, 4)),
            withheld(),
        ]));
        let backoff = Duration::from_millis(1);
        let mut subscription =
            SessionSubscription::open_attached(transport.clone(), session_id, backoff, backoff)
                .await
                .expect("the stream opens");
        assert!(matches!(
            subscription.next().await,
            Some(Ok(SessionEvent::Snapshot(_)))
        ));

        let silent = tokio::time::timeout(Duration::from_secs(86_400), subscription.next()).await;
        assert!(silent.is_err(), "{silent:?}");
        assert_eq!(transport.asked(), 2);
        assert_eq!(transport.waited_for(), [Some(PeerCapability::SessionsRead)]);

        transport.say_allowed();
        let Some(Ok(SessionEvent::Snapshot(resumed))) = subscription.next().await else {
            panic!("the Session is read on");
        };
        assert_eq!(resumed.revision, SessionRevision(4));

        // One never read says why it may not be, for its reader to open again
        // once it may.
        let refused = SessionSubscription::open_attached(
            Arc::new(ScriptedTransport::new(vec![withheld()])),
            session_id,
            backoff,
            backoff,
        )
        .await
        .err()
        .expect("nothing was read of it to stand");
        let refused = refused
            .downcast_ref::<SessionStreamError>()
            .expect("in the stream's own terms");
        assert_eq!(
            refused.forbidden(),
            Some(Refused {
                code: SessionErrorCode::PeerCapabilityRequired,
                required: Some(PeerCapability::SessionsRead),
            })
        );
        assert!(!refused.is_recoverable());
        assert_eq!(refused.remote_status(), None, "its Remote answers");
    }

    #[tokio::test]
    async fn a_session_not_found_on_reopening_reads_as_deleted() {
        let session_id = SessionId::new();
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(snapshot_stream(session_id, 3)),
            Ok(crate::testing::refusal(
                http::StatusCode::NOT_FOUND,
                &SessionError::new(
                    SessionErrorCode::SessionNotFound,
                    "Session does not exist on this server instance",
                ),
            )),
        ]));
        let backoff = Duration::from_millis(1);
        let mut subscription =
            SessionSubscription::open_attached(transport.clone(), session_id, backoff, backoff)
                .await
                .expect("the stream opens");

        assert!(matches!(
            next_event(&mut subscription).await,
            Some(Ok(SessionEvent::Snapshot(_)))
        ));
        let Some(Err(error)) = next_event(&mut subscription).await else {
            panic!("a Session once heard and then not found was deleted");
        };
        assert_eq!(error.deleted_session(), Some(session_id));
        assert!(!error.is_recoverable());
        assert_eq!(next_event(&mut subscription).await, None);
        assert_eq!(transport.asked(), 2);
    }

    #[tokio::test]
    async fn a_server_restarted_behind_what_it_streamed_is_read_afresh_from_where_it_stands() {
        let session_id = SessionId::new();
        let retitled = |revision| SessionUpdate {
            session_id,
            revision: SessionRevision(revision),
            changes: vec![SessionChange::TitleChanged {
                title: "Map the seams".to_owned(),
                icon: None,
                title_pending: false,
            }],
        };
        let encoded = |update: &SessionUpdate| serde_json::to_string(update).expect("encode");
        // It streamed up to revision 6 and was stopped before saving past 3,
        // so, started again, it stands at 3 and goes on from there.
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(stream_of(&[
                (
                    SESSION_SNAPSHOT_EVENT,
                    Some(5),
                    serde_json::to_string(&snapshot(session_id, 5)).expect("encode"),
                ),
                (SESSION_UPDATED_EVENT, Some(6), encoded(&retitled(6))),
            ])),
            Ok(stream_of(&[
                (
                    SESSION_SNAPSHOT_EVENT,
                    Some(3),
                    serde_json::to_string(&snapshot(session_id, 3)).expect("encode"),
                ),
                (SESSION_UPDATED_EVENT, Some(4), encoded(&retitled(4))),
            ])),
        ]));
        let backoff = Duration::from_millis(1);
        let mut subscription =
            SessionSubscription::open_attached(transport, session_id, backoff, backoff)
                .await
                .expect("the stream opens");

        assert!(matches!(
            next_event(&mut subscription).await,
            Some(Ok(SessionEvent::Snapshot(_)))
        ));
        assert!(matches!(
            next_event(&mut subscription).await,
            Some(Ok(SessionEvent::Updated(_)))
        ));
        let Some(Ok(SessionEvent::Snapshot(reopened))) = next_event(&mut subscription).await else {
            panic!("the Session is read afresh where its Server stands now");
        };
        assert_eq!(reopened.revision, SessionRevision(3));
        let Some(Ok(SessionEvent::Updated(update))) = next_event(&mut subscription).await else {
            panic!("what follows where it stands now is passed on");
        };
        assert_eq!(update.revision, SessionRevision(4));
    }

    #[tokio::test]
    async fn a_session_stream_whose_remote_is_not_found_ends_as_remote_removed_without_retrying() {
        let session_id = SessionId::new();
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(stream_of(&[(
                SESSION_SNAPSHOT_EVENT,
                Some(1),
                serde_json::to_string(&snapshot(session_id, 1)).expect("encode"),
            )])),
            Ok(crate::testing::refusal(
                http::StatusCode::NOT_FOUND,
                &SessionError::new(SessionErrorCode::RemoteNotFound, "Remote not found"),
            )),
        ]));
        let backoff = Duration::from_millis(1);
        let mut subscription =
            SessionSubscription::open_attached(transport.clone(), session_id, backoff, backoff)
                .await
                .expect("the stream opens");

        assert!(matches!(
            next_event(&mut subscription).await,
            Some(Ok(SessionEvent::Snapshot(_)))
        ));
        let Some(Err(error)) = next_event(&mut subscription).await else {
            panic!("RemoteNotFound ends the session stream with RemoteRemoved");
        };
        assert!(error.is_remote_removed());
        assert!(!error.is_recoverable());
        assert_eq!(error.remote_status(), None);
        assert_eq!(next_event(&mut subscription).await, None);
        assert_eq!(transport.asked(), 2);
    }
}

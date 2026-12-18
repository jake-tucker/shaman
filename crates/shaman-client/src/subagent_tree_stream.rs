//! The per-tree Subagent stream: a snapshot of the tree a top-level Session
//! heads, then every change to it, reconnecting on its own.

use std::sync::Arc;

use crate::sse::{Event, EventStreamError, Eventsource};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use tokio::{sync::mpsc, task::JoinHandle, time::Duration};

use crate::protocol::{
    SUBAGENT_TREE_SNAPSHOT_EVENT, SUBAGENT_TREE_UPDATED_EVENT, SessionId, SubagentTreeChange,
    SubagentTreeRevision, SubagentTreeSnapshot, SubagentTreeUpdate,
};

use crate::{
    RecoveryBackoff, SubagentTreeEvent,
    remote_connection::{self, Parking, RemoteConnectionFailure},
    transport::{
        self, ConnectionChanges, PublisherFence, PublisherPermit, Transport, TransportResponse,
    },
};

/// A reconnecting subscription to the tree one Session belongs to, on the
/// Server one transport reaches. Its lifetime is the interest: dropping it aborts
/// the task and releases the connection.
pub struct SubagentTreeSubscription {
    events: mpsc::Receiver<SubagentTreeEvent>,
    task: JoinHandle<()>,
}

impl SubagentTreeSubscription {
    pub(crate) fn open(
        transport: Arc<dyn Transport>,
        session_id: SessionId,
        initial_backoff: Duration,
        max_backoff: Duration,
    ) -> Self {
        let (events_tx, events_rx) = mpsc::channel(32);
        let task = tokio::spawn(run(
            transport,
            session_id,
            events_tx,
            RecoveryBackoff::new(initial_backoff, max_backoff),
        ));
        Self {
            events: events_rx,
            task,
        }
    }

    /// The next event, or `None` once the subscription has ended.
    pub async fn next(&mut self) -> Option<SubagentTreeEvent> {
        self.events.recv().await
    }
}

impl Drop for SubagentTreeSubscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run(
    transport: Arc<dyn Transport>,
    session_id: SessionId,
    events: mpsc::Sender<SubagentTreeEvent>,
    mut backoff: RecoveryBackoff,
) {
    let mut try_now = transport.try_now();
    let mut connection_replaced = transport.connection_replaced();
    let fence = PublisherFence::new();
    // Whether any connection has delivered the tree. Once one has, the tree
    // missing on a later connection was deleted while this one was away;
    // missing from the first, it was never there to subscribe to.
    let mut heard = false;
    let mut parking = Parking::default();
    loop {
        if events.is_closed() {
            return;
        }
        let _ = connection_replaced.mark_current();
        let opened = tokio::select! {
            biased;
            _ = connection_replaced.changed() => {
                fence.fence();
                backoff.reset();
                continue;
            }
            opened = open(transport.as_ref(), session_id) => opened,
        };
        match opened {
            Ok(response) => {
                let permit = fence.advance();
                match consume(response, &events, &fence, &permit, &mut connection_replaced).await {
                    StreamOutcome::Ended => return,
                    StreamOutcome::Replaced { hydrated } => {
                        if hydrated {
                            parking.allowed();
                            heard = true;
                        }
                        backoff.reset();
                        continue;
                    }
                    StreamOutcome::Disconnected { hydrated } => {
                        if hydrated {
                            parking.allowed();
                            heard = true;
                            backoff.reset();
                        }
                    }
                }
            }
            // What the reader holds of the tree stands, and is read afresh
            // once the Remote lets it be.
            Err(RemoteConnectionFailure::Forbidden(refusal)) => {
                parking
                    .wait(transport.allowed_again(refusal.required), &mut backoff)
                    .await;
                continue;
            }
            Err(RemoteConnectionFailure::Missing(_)) if heard => {
                let _ = events.send(SubagentTreeEvent::Deleted).await;
                return;
            }
            Err(
                RemoteConnectionFailure::Terminal { message, .. }
                | RemoteConnectionFailure::Rejected(message)
                | RemoteConnectionFailure::Removed(message)
                | RemoteConnectionFailure::Missing(message),
            ) => {
                let _ = events.send(SubagentTreeEvent::Failed(message)).await;
                return;
            }
            Err(RemoteConnectionFailure::Replaced) => return,
            Err(RemoteConnectionFailure::Transient(_)) => {}
        }
        // Told to try now or notified of a replacement connection, try on a
        // fresh schedule immediately.
        let woke = tokio::select! {
            biased;
            _ = connection_replaced.changed() => {
                fence.fence();
                true
            }
            woke = try_now.or_after(backoff.next()) => woke,
        };
        if woke {
            backoff.reset();
        }
    }
}

async fn open(
    transport: &dyn Transport,
    session_id: SessionId,
) -> std::result::Result<TransportResponse, RemoteConnectionFailure> {
    remote_connection::classify(
        transport
            .send(transport::get(&format!(
                "/v1/sessions/{session_id}/subagent-tree"
            )))
            .await,
    )
    .await
}

enum StreamOutcome {
    /// The connection ended, cleanly or not, or said something that cannot
    /// be trusted; a fresh connection's snapshot sets it right. `hydrated`
    /// says whether a snapshot arrived first.
    Disconnected { hydrated: bool },
    /// The underlying ordinary connection was replaced; the old publisher has
    /// already been fenced locally and the stream dropped so reopening starts
    /// immediately on the replacement connection.
    Replaced { hydrated: bool },
    /// The subscription is over: its reader went away, or the tree was
    /// deleted and the reader has been told.
    Ended,
}

async fn consume(
    response: TransportResponse,
    events: &mpsc::Sender<SubagentTreeEvent>,
    fence: &PublisherFence,
    permit: &PublisherPermit,
    connection_replaced: &mut ConnectionChanges,
) -> StreamOutcome {
    let mut stream = response.into_body().into_data_stream().eventsource();
    let mut revision = None;
    loop {
        let next = tokio::select! {
            biased;
            _ = connection_replaced.changed() => {
                fence.fence();
                return StreamOutcome::Replaced {
                    hydrated: revision.is_some(),
                };
            }
            next = stream.next() => next,
        };
        let Some(next) = next else {
            return StreamOutcome::Disconnected {
                hydrated: revision.is_some(),
            };
        };
        let hydrated = revision.is_some();
        let event = match next {
            Ok(event) => event,
            Err(EventStreamError::Transport(_)) => return StreamOutcome::Disconnected { hydrated },
            Err(error) => {
                tracing::warn!(%error, "Subagent tree stream is unreadable");
                return StreamOutcome::Disconnected { hydrated };
            }
        };
        let event = match decode_event(event, &mut revision) {
            Ok(Some(event)) => event,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(%error, "Subagent tree stream broke its protocol");
                return StreamOutcome::Disconnected { hydrated };
            }
        };
        let deleted = event == SubagentTreeEvent::Deleted;
        match permit.publish(events, event).await {
            Ok(true) if deleted => return StreamOutcome::Ended,
            Ok(true) => {}
            Ok(false) => {
                return StreamOutcome::Replaced {
                    hydrated: revision.is_some(),
                };
            }
            Err(()) => return StreamOutcome::Ended,
        }
    }
}

/// What `event` carries, and `None` for an event under a name this reader was
/// built without, which a newer Server may send and which is passed over
/// (ADR-0078).
fn decode_event(
    event: Event,
    revision: &mut Option<SubagentTreeRevision>,
) -> Result<Option<SubagentTreeEvent>> {
    let decoded = match event.event.as_str() {
        SUBAGENT_TREE_SNAPSHOT_EVENT => {
            if revision.is_some() {
                bail!("Subagent tree stream sent more than one snapshot");
            }
            let snapshot: SubagentTreeSnapshot =
                serde_json::from_str(&event.data).context("decode Subagent tree snapshot")?;
            validate_event_id(&event.id, snapshot.revision)?;
            *revision = Some(snapshot.revision);
            Ok(SubagentTreeEvent::Snapshot(snapshot))
        }
        SUBAGENT_TREE_UPDATED_EVENT => {
            let Some(previous) = *revision else {
                bail!("Subagent tree stream sent an update before its snapshot");
            };
            let update: SubagentTreeUpdate =
                serde_json::from_str(&event.data).context("decode Subagent tree update")?;
            validate_event_id(&event.id, update.revision)?;
            if !update.revision.immediately_follows(previous) {
                bail!("Subagent tree revision sequence is discontinuous");
            }
            *revision = Some(update.revision);
            Ok(match update.change {
                SubagentTreeChange::TreeDeleted => SubagentTreeEvent::Deleted,
                SubagentTreeChange::Unknown => SubagentTreeEvent::ChangeSkipped,
                change => SubagentTreeEvent::Changed(change),
            })
        }
        name => {
            tracing::debug!(
                event = name,
                "passed over a Subagent tree event this build does not know"
            );
            return Ok(None);
        }
    };
    decoded.map(Some)
}

fn validate_event_id(id: &str, revision: SubagentTreeRevision) -> Result<()> {
    if id == revision.0.to_string() {
        Ok(())
    } else {
        bail!("Subagent tree event id does not match its revision")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::{ActivityStatus, SessionError, SessionErrorCode, SubagentTreeTopLevel},
        testing::{ScriptedTransport, open_stream_of, refusal, stream_of, unreachable},
    };

    fn event(name: &str, id: u64, data: &impl serde::Serialize) -> Event {
        Event {
            event: name.to_owned(),
            data: serde_json::to_string(data).expect("encode event data"),
            id: id.to_string(),
        }
    }

    fn snapshot(revision: u64) -> SubagentTreeSnapshot {
        SubagentTreeSnapshot {
            revision: SubagentTreeRevision(revision),
            top_level: SubagentTreeTopLevel {
                own_working_since: None,
                status: None,
                worked_ms: None,
                session_id: SessionId::new(),
                title: "Delegate".to_owned(),
                title_pending: false,
                working_since: Some(crate::protocol::SessionTimestamp(500)),
                monitoring_since: None,
                needs_intervention: false,
                waiting: Default::default(),
                workspace_path: std::path::PathBuf::new(),
                workspace_icon: None,
                provider: None,
                model: None,
                remote_parent: None,
            },
            subagents: Vec::new(),
        }
    }

    fn settle(revision: u64) -> SubagentTreeUpdate {
        SubagentTreeUpdate {
            revision: SubagentTreeRevision(revision),
            change: SubagentTreeChange::SubagentWorkingChanged {
                session_id: SessionId::new(),
                status: ActivityStatus::Completed,
                worked_ms: Some(5),
                working_since: None,
                monitoring_since: None,
            },
        }
    }

    #[test]
    fn changes_follow_their_snapshot_without_a_gap() {
        let mut revision = None;
        let opened = snapshot(4);
        assert_eq!(
            decode_event(
                event(SUBAGENT_TREE_SNAPSHOT_EVENT, 4, &opened),
                &mut revision
            )
            .expect("the snapshot opens the stream"),
            Some(SubagentTreeEvent::Snapshot(opened))
        );
        let next = settle(5);
        assert_eq!(
            decode_event(event(SUBAGENT_TREE_UPDATED_EVENT, 5, &next), &mut revision)
                .expect("the next revision follows"),
            Some(SubagentTreeEvent::Changed(next.change))
        );
        assert!(
            decode_event(
                event(SUBAGENT_TREE_UPDATED_EVENT, 7, &settle(7)),
                &mut revision
            )
            .is_err(),
            "a skipped revision is a missed change, which only a fresh snapshot recovers"
        );
    }

    #[test]
    fn the_trees_deletion_is_its_own_event_rather_than_a_change() {
        let mut revision = None;
        decode_event(
            event(SUBAGENT_TREE_SNAPSHOT_EVENT, 1, &snapshot(1)),
            &mut revision,
        )
        .expect("the snapshot opens the stream");
        let deleted = SubagentTreeUpdate {
            revision: SubagentTreeRevision(2),
            change: SubagentTreeChange::TreeDeleted,
        };
        assert_eq!(
            decode_event(
                event(SUBAGENT_TREE_UPDATED_EVENT, 2, &deleted),
                &mut revision
            )
            .expect("the deletion follows in sequence"),
            Some(SubagentTreeEvent::Deleted)
        );
    }

    const DEADLINE: Duration = Duration::from_secs(10);

    /// The stream of `tree`'s snapshot and then `updates`, the stream left
    /// open after them where `stays` says, as a live stream stays open, and
    /// otherwise ended, as a Server shutting down or dropping a lagging
    /// subscriber ends it.
    fn tree_stream(
        tree: &SubagentTreeSnapshot,
        updates: &[SubagentTreeUpdate],
        stays: bool,
    ) -> Result<TransportResponse, SessionError> {
        let mut events = vec![(
            SUBAGENT_TREE_SNAPSHOT_EVENT,
            Some(tree.revision.0),
            serde_json::to_string(tree).expect("encode the snapshot"),
        )];
        events.extend(updates.iter().map(|update| {
            (
                SUBAGENT_TREE_UPDATED_EVENT,
                Some(update.revision.0),
                serde_json::to_string(update).expect("encode the update"),
            )
        }));
        Ok(if stays {
            open_stream_of(&events)
        } else {
            stream_of(&events)
        })
    }

    /// The refusal a Server holding no such Session gives.
    fn not_found() -> Result<TransportResponse, SessionError> {
        Ok(refusal(
            http::StatusCode::NOT_FOUND,
            &SessionError::new(
                SessionErrorCode::SessionNotFound,
                "Session does not exist on this server instance",
            ),
        ))
    }

    fn subscribe(transport: &Arc<ScriptedTransport>) -> SubagentTreeSubscription {
        SubagentTreeSubscription::open(
            transport.clone(),
            SessionId::new(),
            Duration::from_millis(1),
            Duration::from_millis(5),
        )
    }

    async fn next_event(subscription: &mut SubagentTreeSubscription) -> Option<SubagentTreeEvent> {
        tokio::time::timeout(DEADLINE, subscription.next())
            .await
            .expect("the subscription answers in time")
    }

    /// A tree with one working Subagent in it.
    fn working_tree(revision: u64) -> (SubagentTreeSnapshot, SessionId) {
        let mut tree = snapshot(revision);
        let subagent = SessionId::new();
        tree.subagents.push(crate::protocol::SubagentTreeEntry {
            unanswered: false,
            origin: None,
            origin_fingerprint: None,
            session_id: subagent,
            parent_session_id: tree.top_level.session_id,
            spawn_order: 0,
            name: "Explore".to_owned(),
            title: "Map the seams".to_owned(),
            model: None,
            status: ActivityStatus::Active,
            worked_ms: Some(0),
            working_since: Some(crate::protocol::SessionTimestamp(1_000)),
            monitoring_since: None,
            needs_intervention: false,
            waiting: Default::default(),
            brokered: false,
            parent_origin: None,
            provider: None,
            queued_delegations: 0,
            workspace_icon: None,
            workspace_path: std::path::PathBuf::new(),
        });
        (tree, subagent)
    }

    #[tokio::test]
    async fn a_reconnection_recovers_a_settle_missed_while_disconnected() {
        let (before, _) = working_tree(1);
        let mut after = before.clone();
        // A fresh connection counts its revisions afresh, and its snapshot is
        // authoritative whatever it says.
        after.revision = SubagentTreeRevision::INITIAL;
        after.subagents[0].status = ActivityStatus::Completed;
        after.subagents[0].worked_ms = Some(40);
        after.subagents[0].working_since = None;
        let transport = Arc::new(ScriptedTransport::new(vec![
            tree_stream(&before, &[], false),
            tree_stream(&after, &[], true),
        ]));
        let mut subscription = subscribe(&transport);

        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Snapshot(before))
        );
        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Snapshot(after)),
            "the connection lost, the subscription reconnects on its own and its fresh \
             snapshot carries the settle it missed"
        );
        assert_eq!(transport.asked(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_tree_withheld_stands_and_is_read_afresh_once_it_is_allowed() {
        let (before, _) = working_tree(1);
        let (after, _) = working_tree(1);
        let transport = Arc::new(ScriptedTransport::new(vec![
            tree_stream(&before, &[], false),
            Ok(refusal(
                http::StatusCode::FORBIDDEN,
                &SessionError::capability_required(crate::protocol::PeerCapability::SessionsRead),
            )),
            tree_stream(&after, &[], true),
        ]));
        let mut subscription = subscribe(&transport);
        assert_eq!(
            subscription.next().await,
            Some(SubagentTreeEvent::Snapshot(before))
        );

        let silent = tokio::time::timeout(Duration::from_secs(86_400), subscription.next()).await;
        assert!(silent.is_err(), "{silent:?}");
        assert_eq!(transport.asked(), 2, "nothing is asked of it meanwhile");

        transport.say_allowed();
        assert_eq!(
            subscription.next().await,
            Some(SubagentTreeEvent::Snapshot(after))
        );
    }

    #[tokio::test]
    async fn a_gap_in_the_changes_is_answered_by_a_fresh_snapshot_rather_than_passed_on() {
        let (before, subagent) = working_tree(1);
        let mut after = before.clone();
        after.subagents[0].status = ActivityStatus::Failed;
        after.subagents[0].worked_ms = None;
        after.subagents[0].working_since = None;
        let skipped = SubagentTreeUpdate {
            revision: SubagentTreeRevision(3),
            change: SubagentTreeChange::SubagentWorkingChanged {
                session_id: subagent,
                status: ActivityStatus::Failed,
                worked_ms: None,
                working_since: None,
                monitoring_since: None,
            },
        };
        let transport = Arc::new(ScriptedTransport::new(vec![
            tree_stream(&before, &[skipped], true),
            tree_stream(&after, &[], true),
        ]));
        let mut subscription = subscribe(&transport);

        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Snapshot(before))
        );
        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Snapshot(after)),
            "a change after a missing one is not trusted; the reconnection's snapshot is"
        );
    }

    #[tokio::test]
    async fn a_tree_deleted_on_the_live_stream_ends_the_subscription_without_reconnecting() {
        let (tree, _) = working_tree(1);
        let deleted = SubagentTreeUpdate {
            revision: SubagentTreeRevision(2),
            change: SubagentTreeChange::TreeDeleted,
        };
        let transport = Arc::new(ScriptedTransport::new(vec![tree_stream(
            &tree,
            &[deleted],
            true,
        )]));
        let mut subscription = subscribe(&transport);

        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Snapshot(tree))
        );
        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Deleted)
        );
        assert_eq!(
            next_event(&mut subscription).await,
            None,
            "the deletion is the subscription's last word"
        );
        assert_eq!(transport.asked(), 1, "nothing reconnects to a deleted tree");
    }

    #[tokio::test]
    async fn a_tree_deleted_while_disconnected_ends_the_subscription_as_deleted() {
        let (tree, _) = working_tree(1);
        let transport = Arc::new(ScriptedTransport::new(vec![
            tree_stream(&tree, &[], false),
            not_found(),
        ]));
        let mut subscription = subscribe(&transport);

        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Snapshot(tree))
        );
        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Deleted),
            "a tree once heard and then not found was deleted while the subscription was away"
        );
        assert_eq!(next_event(&mut subscription).await, None);
        assert_eq!(transport.asked(), 2);
    }

    #[tokio::test]
    async fn a_tree_never_found_fails_rather_than_reading_as_deleted() {
        let transport = Arc::new(ScriptedTransport::new(vec![not_found()]));
        let mut subscription = subscribe(&transport);

        assert!(matches!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Failed(_))
        ));
        assert_eq!(next_event(&mut subscription).await, None);
        assert_eq!(transport.asked(), 1);
    }

    #[tokio::test]
    async fn an_event_a_newer_server_added_is_passed_over_and_the_stream_goes_on() {
        let opened = snapshot(4);
        let next = settle(5);
        let response = stream_of(&[
            (
                SUBAGENT_TREE_SNAPSHOT_EVENT,
                Some(4),
                serde_json::to_string(&opened).expect("encode the snapshot"),
            ),
            // One a newer Server sends with no revision of its own, and one
            // with a shape this build could not read even if it knew the name.
            ("subagent_tree_pruned", None, r#"{"leaves":3}"#.to_owned()),
            (
                "subagent_tree_watered",
                Some(40),
                "not json at all".to_owned(),
            ),
            (
                SUBAGENT_TREE_UPDATED_EVENT,
                Some(5),
                serde_json::to_string(&next).expect("encode the update"),
            ),
        ]);
        let (events, mut received) = mpsc::channel(8);
        let fence = PublisherFence::new();
        let permit = fence.advance();
        let mut replaced = ConnectionChanges::never();

        let outcome = consume(response, &events, &fence, &permit, &mut replaced).await;

        assert!(
            matches!(outcome, StreamOutcome::Disconnected { hydrated: true }),
            "the stream ends as its body does, its snapshot taken"
        );
        drop(events);
        assert_eq!(
            received.recv().await,
            Some(SubagentTreeEvent::Snapshot(opened))
        );
        assert_eq!(
            received.recv().await,
            Some(SubagentTreeEvent::Changed(next.change)),
            "the change after the events passed over follows its snapshot unbroken"
        );
        assert_eq!(received.recv().await, None);
    }

    #[tokio::test]
    async fn a_change_a_newer_server_added_is_said_skipped_and_the_stream_goes_on() {
        let opened = snapshot(4);
        let next = settle(6);
        let response = stream_of(&[
            (
                SUBAGENT_TREE_SNAPSHOT_EVENT,
                Some(4),
                serde_json::to_string(&opened).expect("encode the snapshot"),
            ),
            (
                SUBAGENT_TREE_UPDATED_EVENT,
                Some(5),
                serde_json::json!({
                    "revision": 5,
                    "change": { "type": "subagent_mood_changed", "mood": "sunny" },
                })
                .to_string(),
            ),
            (
                SUBAGENT_TREE_UPDATED_EVENT,
                Some(6),
                serde_json::to_string(&next).expect("encode the update"),
            ),
        ]);
        let (events, mut received) = mpsc::channel(8);
        let fence = PublisherFence::new();
        let permit = fence.advance();
        let mut replaced = ConnectionChanges::never();

        let outcome = consume(response, &events, &fence, &permit, &mut replaced).await;

        assert!(
            matches!(outcome, StreamOutcome::Disconnected { hydrated: true }),
            "a change this build does not know ends nothing"
        );
        drop(events);
        assert_eq!(
            received.recv().await,
            Some(SubagentTreeEvent::Snapshot(opened))
        );
        assert_eq!(
            received.recv().await,
            Some(SubagentTreeEvent::ChangeSkipped),
            "the reader is told something was passed over"
        );
        assert_eq!(
            received.recv().await,
            Some(SubagentTreeEvent::Changed(next.change)),
            "the revision it carried counts, so the next follows it unbroken"
        );
        assert_eq!(received.recv().await, None);
    }

    #[test]
    fn a_change_before_any_snapshot_is_refused() {
        assert!(
            decode_event(event(SUBAGENT_TREE_UPDATED_EVENT, 2, &settle(2)), &mut None).is_err()
        );
    }

    #[tokio::test]
    async fn a_subscription_told_to_try_now_skips_its_backoff() {
        let opened = snapshot(1);
        let transport = Arc::new(ScriptedTransport::new(vec![
            Err(unreachable()),
            Ok(open_stream_of(&[(
                SUBAGENT_TREE_SNAPSHOT_EVENT,
                Some(1),
                serde_json::to_string(&opened).expect("encode the snapshot"),
            )])),
        ]));
        let hour = Duration::from_secs(3600);
        let mut subscription =
            SubagentTreeSubscription::open(transport.clone(), SessionId::new(), hour, hour);

        tokio::time::timeout(DEADLINE, async {
            while transport.asked() < 1 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the subscription asks in time");
        transport.say_try_now();

        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Snapshot(opened)),
            "the tree is read again at once rather than an hour on"
        );
    }

    #[tokio::test]
    async fn connection_replacement_fences_vanished_tree_producer_and_accepts_lower_revision() {
        let before = snapshot(8);
        let after = snapshot(1);

        let (old_tx, old_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
        let old_event = format!(
            "event: {SUBAGENT_TREE_SNAPSHOT_EVENT}\nid: 8\ndata: {}\n\n",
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
            Ok(open_stream_of(&[(
                SUBAGENT_TREE_SNAPSHOT_EVENT,
                Some(1),
                serde_json::to_string(&after).unwrap(),
            )])),
        ]));
        let mut subscription =
            SubagentTreeSubscription::open(transport.clone(), SessionId::new(), hour, hour);

        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Snapshot(before)),
        );

        transport.say_connection_replaced();

        assert_eq!(
            next_event(&mut subscription).await,
            Some(SubagentTreeEvent::Snapshot(after)),
            "reopened tree snapshot accepts lower revision without blocking on vanished producer"
        );
        assert!(
            old_tx.is_closed(),
            "fenced old tree body must be dropped immediately"
        );
        assert_eq!(transport.asked(), 2);
    }
}

//! `GET /v1/sessions/{session_id}/brokered-events`: the stream the Peer
//! owning a remote brokered Subagent follows it by (ADR-0095). What every
//! follower is told alike — its Reports, a queued Delegation beginning, a
//! Questionnaire asked in its tree — comes from the Subagent's stream in the
//! store; how its tree, its reading and what waits on the user in it change
//! is read afresh for each follower, as its tree or its own Session moves.
//! Every event is stamped from the one sequence, and sent in it.

use std::collections::VecDeque;

use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, Sse},
    },
};
use futures_util::{StreamExt, stream};
use tokio::sync::{broadcast, watch};

use super::{AppState, owner_asks, session_not_found};
use crate::protocol::{
    BROKERED_SUBAGENT_EVENT, BROKERED_SUBAGENT_SNAPSHOT_EVENT, BrokeredEventsQuery,
    BrokeredSubagentEvent, BrokeredSubagentReading, SequencedBrokeredEvent, ServerShutdown,
    SessionId, SessionUpdate, SubagentInterventions, SubagentTreeChange, SubagentTreeUpdate,
};
use crate::sessions::{BrokeredEventsFeed, SessionStore};

/// `GET /v1/sessions/{session_id}/brokered-events`: the remote brokered
/// Subagent's stream, for the Peer owning it — a snapshot of how it stands,
/// its tree here, what waits on the user in it and what the stream kept past
/// `after_seq`, then each change as it happens, every one stamped with the
/// stream's next sequence number.
pub(in crate::server) async fn brokered_subagent_events(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    Query(query): Query<BrokeredEventsQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = owner_asks(&state, &headers, session_id, "follow it").await {
        return response;
    }
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(feed) = state
        .sessions
        .follow_brokered_events(session_id, query.after_seq)
    else {
        return session_not_found();
    };
    Sse::new(brokered_event_stream(
        state.sessions.clone(),
        session_id,
        feed,
        shutdown,
        state.timings.sse_keepalive_interval,
    ))
    .into_response()
}

/// One follower's `brokered-events` stream as it goes: what it has told so
/// far beyond the sequence — how the Subagent last stood and what last
/// waited in its tree, so each change is told once — and what it follows.
struct Following {
    sessions: SessionStore,
    session_id: SessionId,
    reading: BrokeredSubagentReading,
    interventions: Vec<SubagentInterventions>,
    /// What every follower is told alike, until the Subagent is deleted.
    told: Option<broadcast::Receiver<SequencedBrokeredEvent>>,
    tree: broadcast::Receiver<SubagentTreeUpdate>,
    session: Option<broadcast::Receiver<SessionUpdate>>,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    keepalive: tokio::time::Interval,
    /// Events read but not yet sent.
    owed: VecDeque<SequencedBrokeredEvent>,
    /// The sequence number of the last event sent.
    last_seq: u64,
    ended: bool,
}

impl Following {
    /// Stamps `event`, read for this follower alone. Once the Subagent is
    /// deleted its stream is gone, so the last event is stamped next after
    /// what this follower was sent.
    fn stamp(&mut self, event: BrokeredSubagentEvent) {
        let last = self
            .owed
            .iter()
            .map(|event| event.seq)
            .max()
            .unwrap_or(self.last_seq);
        let stamped = self
            .sessions
            .stamp_brokered_event(self.session_id, event.clone())
            .unwrap_or(SequencedBrokeredEvent {
                seq: last.saturating_add(1),
                event,
            });
        self.owed.push_back(stamped);
    }

    /// What changed of how the Subagent stands and what waits in its tree
    /// since the follower last heard, each stamped in turn.
    fn read_again(&mut self) {
        if let Some(reading) = self.sessions.peer_owned_reading(self.session_id)
            && reading != self.reading
        {
            self.reading = reading.clone();
            self.stamp(BrokeredSubagentEvent::ReadingChanged { reading });
        }
        let interventions = self.sessions.peer_owned_interventions(self.session_id);
        if interventions != self.interventions {
            self.interventions = interventions.clone();
            self.stamp(BrokeredSubagentEvent::InterventionsChanged { interventions });
        }
    }

    /// Takes everything told so far, so what is sent goes in sequence: an
    /// event stamped before one this follower stamped was told as it was
    /// stamped, under the same lock.
    fn take_told(&mut self) -> Result<(), ()> {
        let Some(told) = self.told.as_mut() else {
            return Ok(());
        };
        loop {
            match told.try_recv() {
                Ok(event) => self.owed.push_back(event),
                Err(broadcast::error::TryRecvError::Empty) => return Ok(()),
                // The Subagent was deleted, its stream with it: what its tree
                // says of that is the last event.
                Err(broadcast::error::TryRecvError::Closed) => {
                    self.told = None;
                    return Ok(());
                }
                Err(broadcast::error::TryRecvError::Lagged(_)) => return Err(()),
            }
        }
    }

    /// Takes every change to the Subagent's own Session so far, reading it
    /// again once for all of them.
    fn take_session_changes(&mut self) -> Result<(), ()> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        loop {
            match session.try_recv() {
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Closed) => {
                    self.session = None;
                    break;
                }
                // Missing some says no more than any change did: read again.
                Err(broadcast::error::TryRecvError::Lagged(_)) => {}
            }
        }
        self.read_again();
        Ok(())
    }
}

/// The SSE event an event travels as.
fn sse_event(name: &'static str, seq: u64, data: &impl serde::Serialize) -> Event {
    Event::default()
        .event(name)
        .id(seq.to_string())
        .json_data(data)
        .expect("brokered event payloads always serialize")
}

/// Waits for what a receiver held only while it is held says next.
async fn next_or_never<T: Clone>(
    receiver: &mut Option<broadcast::Receiver<T>>,
) -> Result<T, broadcast::error::RecvError> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

/// A `brokered-events` stream: `feed`'s snapshot, then each change to the
/// Subagent `session_id` as it happens, until Shaman stops, the Subagent is
/// deleted — which its last event, its tree's deletion, says — or the
/// follower falls too far behind to be told all it missed, which ends the
/// stream for it to open again past what it heard.
fn brokered_event_stream(
    sessions: SessionStore,
    session_id: SessionId,
    feed: BrokeredEventsFeed,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    keepalive_interval: std::time::Duration,
) -> impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>> {
    let opening = sse_event(
        BROKERED_SUBAGENT_SNAPSHOT_EVENT,
        feed.snapshot.seq,
        &feed.snapshot,
    );
    let following = Following {
        sessions,
        session_id,
        reading: feed.snapshot.reading.clone(),
        interventions: feed.snapshot.interventions.clone(),
        told: Some(feed.told),
        tree: feed.tree,
        session: Some(feed.session),
        shutdown,
        keepalive: tokio::time::interval_at(
            tokio::time::Instant::now() + keepalive_interval,
            keepalive_interval,
        ),
        owed: VecDeque::new(),
        last_seq: feed.snapshot.seq,
        ended: false,
    };
    stream::once(async move { Ok(opening) }).chain(stream::unfold(
        following,
        |mut following| async move {
            loop {
                following.take_told().ok()?;
                following
                    .owed
                    .make_contiguous()
                    .sort_unstable_by_key(|event| event.seq);
                if let Some(event) = following.owed.pop_front() {
                    following.last_seq = event.seq;
                    let sent = sse_event(BROKERED_SUBAGENT_EVENT, event.seq, &event);
                    return Some((Ok(sent), following));
                }
                if following.ended || following.shutdown.borrow().is_some() {
                    return None;
                }
                tokio::select! {
                    biased;
                    _ = following.shutdown.changed() => return None,
                    told = next_or_never(&mut following.told) => match told {
                        Ok(event) => {
                            following.owed.push_back(event);
                            following.read_again();
                        }
                        Err(broadcast::error::RecvError::Closed) => following.told = None,
                        Err(broadcast::error::RecvError::Lagged(_)) => return None,
                    },
                    update = following.tree.recv() => match update {
                        Ok(update) => {
                            let deleted = update.change == SubagentTreeChange::TreeDeleted;
                            following.stamp(BrokeredSubagentEvent::TreeChanged { update });
                            if deleted {
                                following.ended = true;
                            } else {
                                following.read_again();
                            }
                        }
                        Err(_) => return None,
                    },
                    changed = next_or_never(&mut following.session) => match changed {
                        Ok(_) => following.take_session_changes().ok()?,
                        Err(broadcast::error::RecvError::Closed) => following.session = None,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            following.take_session_changes().ok()?;
                        }
                    },
                    _ = following.keepalive.tick() => {
                        return Some((Ok(Event::default().comment("keep-alive")), following));
                    }
                }
            }
        },
    ))
}

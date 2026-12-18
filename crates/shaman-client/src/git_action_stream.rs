//! A stacked git action's stream: everything it did from its first event to
//! its last, taken up again past the last one heard whenever it is lost.

use std::sync::Arc;

use crate::sse::Eventsource;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use tokio::{sync::mpsc, task::JoinHandle, time::Duration};

use crate::{
    RecoveryBackoff,
    protocol::{GIT_ACTION_EVENT, GitActionEvent, GitActionId, git_stacked_action_events_path},
    remote_connection::{self, RemoteConnectionFailure},
    transport::{
        self, ConnectionChanges, PublisherFence, PublisherPermit, Transport, TransportResponse,
    },
};

/// What one hears of an action it can no longer follow.
const REPLACED: &str = "the server following the git action was replaced";
const UNREADABLE: &str = "the server told of the git action in a way this Shaman can't read";

/// A reconnecting subscription to one stacked git action, on the Server one
/// transport reaches. Its lifetime is the interest: dropping it aborts the
/// task and releases the connection, the action going on without it.
pub struct GitActionSubscription {
    events: mpsc::Receiver<Result<GitActionEvent, String>>,
    task: JoinHandle<()>,
}

impl GitActionSubscription {
    pub(crate) fn open(
        transport: Arc<dyn Transport>,
        action_id: GitActionId,
        initial_backoff: Duration,
        max_backoff: Duration,
    ) -> Self {
        let (events_tx, events) = mpsc::channel(64);
        let task = tokio::spawn(run(
            transport,
            action_id,
            events_tx,
            RecoveryBackoff::new(initial_backoff, max_backoff),
        ));
        Self { events, task }
    }

    /// The next thing the action did, each once and in order, however often
    /// the stream was lost between. After its last, or after why it can be
    /// followed no further, there is none.
    pub async fn next(&mut self) -> Option<Result<GitActionEvent, String>> {
        self.events.recv().await
    }
}

impl Drop for GitActionSubscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum ConsumeOutcome {
    Ended,
    Disconnected,
    Replaced,
}

async fn run(
    transport: Arc<dyn Transport>,
    action_id: GitActionId,
    events: mpsc::Sender<Result<GitActionEvent, String>>,
    mut backoff: RecoveryBackoff,
) {
    let mut try_now = transport.try_now();
    let mut connection_replaced = transport.connection_replaced();
    let fence = PublisherFence::new();
    let mut heard = 0;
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
            opened = open(transport.as_ref(), action_id, heard) => opened,
        };
        match opened {
            Ok(response) => {
                let before = heard;
                let permit = fence.advance();
                match consume(
                    response,
                    &events,
                    &mut heard,
                    &fence,
                    &permit,
                    &mut connection_replaced,
                )
                .await
                {
                    ConsumeOutcome::Ended => return,
                    ConsumeOutcome::Replaced => {
                        backoff.reset();
                        continue;
                    }
                    ConsumeOutcome::Disconnected => {
                        if heard > before {
                            backoff.reset();
                        }
                    }
                }
            }
            Err(RemoteConnectionFailure::Transient(_)) => {}
            Err(failure) => {
                let why = match failure {
                    RemoteConnectionFailure::Terminal { message, .. }
                    | RemoteConnectionFailure::Rejected(message)
                    | RemoteConnectionFailure::Removed(message)
                    | RemoteConnectionFailure::Missing(message) => message,
                    // A Server that no longer lets this side follow what it
                    // began says why, and it is followed no further.
                    RemoteConnectionFailure::Forbidden(refusal) => refusal.message,
                    RemoteConnectionFailure::Replaced | RemoteConnectionFailure::Transient(_) => {
                        REPLACED.to_owned()
                    }
                };
                let _ = events.send(Err(why)).await;
                return;
            }
        }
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
    action_id: GitActionId,
    heard: u64,
) -> Result<TransportResponse, RemoteConnectionFailure> {
    let path = git_stacked_action_events_path(action_id);
    let path = if heard == 0 {
        path
    } else {
        format!("{path}?after_seq={heard}")
    };
    remote_connection::classify(transport.send(transport::get(&path)).await).await
}

/// Reads one connection until it is lost or fenced by ordinary connection
/// replacement, `heard` the last event heard of any.
async fn consume(
    response: TransportResponse,
    events: &mpsc::Sender<Result<GitActionEvent, String>>,
    heard: &mut u64,
    fence: &PublisherFence,
    permit: &PublisherPermit,
    connection_replaced: &mut ConnectionChanges,
) -> ConsumeOutcome {
    let mut stream = response.into_body().into_data_stream().eventsource();
    loop {
        let next = tokio::select! {
            biased;
            _ = connection_replaced.changed() => {
                fence.fence();
                return ConsumeOutcome::Replaced;
            }
            next = stream.next() => next,
        };
        let Some(Ok(next)) = next else {
            return ConsumeOutcome::Disconnected;
        };
        // One under a name a newer Server gave something else is passed over
        // (ADR-0078).
        if next.event != GIT_ACTION_EVENT {
            continue;
        }
        let event = match serde_json::from_str::<GitActionEvent>(&next.data) {
            Ok(event) => event,
            Err(error) => {
                tracing::warn!(%error, "a git action's event is unreadable");
                let _ = permit.publish(events, Err(UNREADABLE.to_owned())).await;
                return ConsumeOutcome::Ended;
            }
        };
        if event.seq <= *heard {
            continue;
        }
        let ends = event.event.ends();
        let next_seq = event.seq;
        match permit.publish(events, Ok(event)).await {
            Ok(true) => {
                *heard = next_seq;
                if ends {
                    return ConsumeOutcome::Ended;
                }
            }
            Ok(false) => return ConsumeOutcome::Replaced,
            Err(()) => return ConsumeOutcome::Ended,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::{
            GitActionEventKind, GitActionOutcome, GitActionPhase, SessionError, SessionErrorCode,
            SessionTimestamp,
        },
        testing::{Answering, ScriptedTransport, refusal, stream_of, unreachable},
    };

    const DEADLINE: Duration = Duration::from_secs(10);

    fn phase(seq: u64) -> GitActionEvent {
        GitActionEvent {
            seq,
            at: SessionTimestamp(seq),
            event: GitActionEventKind::PhaseStarted {
                phase: GitActionPhase::Push,
            },
        }
    }

    fn finished(seq: u64) -> GitActionEvent {
        GitActionEvent {
            seq,
            at: SessionTimestamp(seq),
            event: GitActionEventKind::ActionFinished {
                outcome: Box::new(GitActionOutcome {
                    branch: None,
                    commit: None,
                    push: None,
                    pr: None,
                    failed_phase: None,
                    error: None,
                }),
            },
        }
    }

    fn told(events: &[GitActionEvent]) -> TransportResponse {
        let events = events
            .iter()
            .map(|event| {
                (
                    GIT_ACTION_EVENT,
                    Some(event.seq),
                    serde_json::to_string(event).expect("encode an event"),
                )
            })
            .collect::<Vec<_>>();
        stream_of(&events)
    }

    fn follow(transport: Arc<dyn Transport>) -> GitActionSubscription {
        GitActionSubscription::open(
            transport,
            GitActionId::default(),
            Duration::from_millis(1),
            Duration::from_millis(5),
        )
    }

    async fn heard(subscription: &mut GitActionSubscription) -> Vec<Result<u64, String>> {
        let mut heard = Vec::new();
        tokio::time::timeout(DEADLINE, async {
            while let Some(next) = subscription.next().await {
                heard.push(next.map(|event| event.seq));
            }
        })
        .await
        .expect("the action is followed to its end in time");
        heard
    }

    #[tokio::test]
    async fn a_lost_stream_is_taken_up_past_what_was_heard_and_each_event_told_once() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let queries = asked.clone();
        let transport = Answering::new(move |request| {
            let mut asked = queries.lock().expect("the asked lock");
            asked.push(request.uri().query().map(str::to_owned));
            let answer = match asked.len() {
                1 => Ok(told(&[phase(1), phase(2)])),
                2 => Err(unreachable()),
                // A Server replays what it was not told was heard.
                _ => Ok(told(&[phase(2), phase(3), finished(4)])),
            };
            async move { answer }
        });
        let mut subscription = follow(transport);
        assert_eq!(heard(&mut subscription).await, [Ok(1), Ok(2), Ok(3), Ok(4)]);
        assert_eq!(
            *asked.lock().expect("the asked lock"),
            [
                None,
                Some("after_seq=2".to_owned()),
                Some("after_seq=2".to_owned())
            ]
        );
    }

    #[tokio::test]
    async fn an_action_its_server_keeps_no_longer_is_followed_no_further() {
        let transport = ScriptedTransport::new(vec![
            Ok(told(&[phase(1)])),
            Ok(refusal(
                http::StatusCode::NOT_FOUND,
                &SessionError {
                    code: SessionErrorCode::GitActionRefused,
                    message: "this server keeps no such git action".to_owned(),
                    unreachable: None,
                    identity_problem: None,
                    required_capability: None,
                    posture_ceiling: None,
                    forge: None,
                    issue: None,
                    git_action: None,
                },
            )),
        ]);
        let mut subscription = follow(Arc::new(transport));
        assert_eq!(
            heard(&mut subscription).await,
            [
                Ok(1),
                Err("this server keeps no such git action".to_owned())
            ]
        );
    }

    #[tokio::test]
    async fn connection_replacement_fences_vanished_producer_and_resumes_by_cursor_without_duplicates()
     {
        let (old_tx, old_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
        let encode = |ev: &GitActionEvent| {
            format!(
                "event: {GIT_ACTION_EVENT}\nid: {}\ndata: {}\n\n",
                ev.seq,
                serde_json::to_string(ev).unwrap()
            )
        };
        old_tx.send(bytes::Bytes::from(encode(&phase(1)))).unwrap();
        old_tx.send(bytes::Bytes::from(encode(&phase(2)))).unwrap();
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
        // Second response replays seq 2 alongside 3 & 4 to prove cursor dedup.
        let transport = Arc::new(ScriptedTransport::new(vec![
            Ok(old_response),
            Ok(told(&[phase(2), phase(3), finished(4)])),
        ]));
        let mut subscription =
            GitActionSubscription::open(transport.clone(), GitActionId::default(), hour, hour);

        assert_eq!(
            tokio::time::timeout(DEADLINE, subscription.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .seq,
            1
        );
        assert_eq!(
            tokio::time::timeout(DEADLINE, subscription.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .seq,
            2
        );

        // Connection replaced while `old_tx` stays open (vanished producer).
        transport.say_connection_replaced();

        let mut remaining = Vec::new();
        while let Some(next) = tokio::time::timeout(DEADLINE, subscription.next())
            .await
            .unwrap()
        {
            remaining.push(next.unwrap().seq);
        }
        assert_eq!(
            remaining,
            vec![3, 4],
            "reopened stream resumes past cursor 2 strictly in order with zero duplicates"
        );
        assert!(
            old_tx.is_closed(),
            "fenced old git action body must be dropped immediately"
        );
        assert_eq!(transport.asked(), 2);
    }
}

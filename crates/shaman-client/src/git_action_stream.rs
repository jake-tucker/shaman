//! A stacked git action's stream: everything it did from its first event to
//! its last, taken up again past the last one heard whenever it is lost.

use std::sync::Arc;

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use tokio::{sync::mpsc, task::JoinHandle, time::Duration};

use crate::{
    RecoveryBackoff,
    protocol::{GIT_ACTION_EVENT, GitActionEvent, GitActionId, git_stacked_action_events_path},
    remote_connection::{self, RemoteConnectionFailure},
    transport::{self, Transport, TransportResponse},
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

async fn run(
    transport: Arc<dyn Transport>,
    action_id: GitActionId,
    events: mpsc::Sender<Result<GitActionEvent, String>>,
    mut backoff: RecoveryBackoff,
) {
    let mut try_now = transport.try_now();
    let mut heard = 0;
    loop {
        if events.is_closed() {
            return;
        }
        match open(transport.as_ref(), action_id, heard).await {
            Ok(response) => {
                let before = heard;
                if consume(response, &events, &mut heard).await {
                    return;
                }
                if heard > before {
                    backoff.reset();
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
        if try_now.or_after(backoff.next()).await {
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

/// Reads one connection until it is lost, `heard` the last event heard of any.
/// Answers whether there is nothing more to follow: the action ended, or its
/// reader went away.
async fn consume(
    response: TransportResponse,
    events: &mpsc::Sender<Result<GitActionEvent, String>>,
    heard: &mut u64,
) -> bool {
    let mut stream = response.into_body().into_data_stream().eventsource();
    while let Some(Ok(next)) = stream.next().await {
        // One under a name a newer Server gave something else is passed over
        // (ADR-0078).
        if next.event != GIT_ACTION_EVENT {
            continue;
        }
        let event = match serde_json::from_str::<GitActionEvent>(&next.data) {
            Ok(event) => event,
            Err(error) => {
                tracing::warn!(%error, "a git action's event is unreadable");
                let _ = events.send(Err(UNREADABLE.to_owned())).await;
                return true;
            }
        };
        if event.seq <= *heard {
            continue;
        }
        *heard = event.seq;
        let ends = event.event.ends();
        if events.send(Ok(event)).await.is_err() || ends {
            return true;
        }
    }
    false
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
}

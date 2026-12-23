//! How an act reaches its Server, and what Swift is told of acts under way.
//!
//! An act asked while its Remote is being redialed waits and goes when the
//! Remote answers: a request no way carried is asked again, at once when the
//! transport says to try now and otherwise on the readers' backoff, until an
//! act's bound passes. One that may have reached the Remote is never asked
//! again, so a request whose answer was lost, or still to come when the bound
//! passed, fails as one that may have been done.
//!
//! The core tells Swift when acts begin and end, as whether any is under way,
//! so Swift holds iOS background time only between the two.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use shaman_client::{NotReached, RecoveryBackoff, TryNow};
use shaman_client_model::remote_access::RemoteAccess;
use shaman_protocol::{ApprovalPosture, SessionError, SessionErrorCode};
use tokio::sync::watch;

use crate::{ActError, behind::Behind};

/// How many acts are under way, and whether any is, which Swift is told.
#[derive(Clone)]
pub(crate) struct Acts {
    under_way: Arc<Mutex<usize>>,
    busy: watch::Sender<bool>,
    /// Done as the last act under way ends, before Swift is told none is,
    /// so what the acts changed is kept before iOS may suspend the app.
    settled: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for Acts {
    fn default() -> Self {
        Self {
            under_way: Arc::default(),
            busy: watch::Sender::new(false),
            settled: None,
        }
    }
}

impl Acts {
    /// Acts that do `settled` as the last under way ends, before Swift is
    /// told none is.
    pub fn settling_with(settled: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            settled: Some(Arc::new(settled)),
            ..Self::default()
        }
    }

    /// Whether any act is under way, now and on every change.
    pub fn busy(&self) -> watch::Receiver<bool> {
        self.busy.subscribe()
    }

    /// Marks an act under way until what this answers is dropped.
    pub fn begin(&self) -> UnderWay {
        self.count(|under_way| *under_way += 1);
        UnderWay(self.clone())
    }

    fn count(&self, change: impl FnOnce(&mut usize)) {
        let mut under_way = self
            .under_way
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        change(&mut under_way);
        let busy = *under_way > 0;
        if !busy
            && *self.busy.borrow()
            && let Some(settled) = &self.settled
        {
            settled();
        }
        self.busy.send_if_modified(|was| {
            let changed = *was != busy;
            *was = busy;
            changed
        });
    }
}

/// One act under way, until it is dropped.
pub(crate) struct UnderWay(Acts);

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.0
            .count(|under_way| *under_way = under_way.saturating_sub(1));
    }
}

/// How an act's asking of its Server waits: between one undelivered attempt
/// and the next, and in all.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Asking {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    /// How long it waits on an answer before it fails as Unreachable.
    pub bound: Duration,
    /// How much longer an attempt under way as the bound passes is let run:
    /// as long as a dial may take, so an attempt still dialling is told from
    /// one that reached the Server and waits on its answer.
    pub dialling: Duration,
}

/// Why an act's request was not answered as asked.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unanswered {
    /// It was not done: the Server refused it, or no way carried it before
    /// the bound passed. Said as it is to be shown.
    NotDone(ActError),
    /// It may have reached the Server: its answer was lost, or had yet to
    /// come when the bound passed and any dial would have ended.
    MaybeDone,
}

/// What a request's failure says of where it got.
enum Reached {
    /// No way carried it, so it is safe to ask again.
    Undelivered,
    /// It was carried, and what came back was lost or unreadable: a Server
    /// that took it answers with success, or refuses in its own words.
    Lost,
    /// The Server refused it, in its own words.
    Refused,
}

fn reached(error: &anyhow::Error) -> Reached {
    if error.downcast_ref::<NotReached>().is_some() {
        return Reached::Undelivered;
    }
    match error
        .downcast_ref::<SessionError>()
        .map(|refusal| refusal.code)
    {
        Some(SessionErrorCode::PairingConnectionFailed) => Reached::Undelivered,
        Some(SessionErrorCode::PairingOutcomeUnknown) => Reached::Lost,
        Some(_) => Reached::Refused,
        // Not the Server's refusal: an answer whose body could not be read
        // or made sense of, which may well have been its success.
        None => Reached::Lost,
    }
}

/// Whether `error` is a Server's refusal, in its own words: an answer, which
/// asking again would only have refused again.
pub(crate) fn refused(error: &anyhow::Error) -> bool {
    matches!(reached(error), Reached::Refused)
}

/// Whether `error` is a Server's refusal for what this phone may not do
/// there, which stands until the Server allows it.
pub(crate) fn forbidden(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<SessionError>()
        .is_some_and(|refusal| refusal.peer_refusal().is_some())
}

/// What a refusal says for one side being too old for the other, naming the
/// Server it is of, said ahead of the Server's own words.
#[derive(Clone, Debug)]
pub(crate) struct Apart(pub String);

impl std::fmt::Display for Apart {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// `error` in the words the phone says it in: a Server's refusal for what
/// this phone may not do there, or for one side being too old for the other,
/// as `access` names the Server, `held` being the Approval Posture last read
/// of the Session whose work was asked for, where any was; and anything else
/// as it came.
pub(crate) fn worded(
    error: anyhow::Error,
    access: &RemoteAccess,
    held: Option<&ApprovalPosture>,
) -> anyhow::Error {
    match error.downcast::<SessionError>() {
        Ok(error) => match error.peer_refusal() {
            Some(refused) => SessionError {
                message: access.refusal(&refused, held),
                ..error
            }
            .into(),
            None => {
                let apart = Behind::of_code(error.code)
                    .map(|behind| Apart(behind.refusal(access.leading())));
                match apart {
                    Some(apart) => anyhow::Error::from(error).context(apart),
                    None => error.into(),
                }
            }
        },
        Err(error) => error,
    }
}

/// What a request said no Server reached, as the banner says it.
const NOT_IN_TIME: &str = "The server did not answer in time";

/// Asks `ask` of a Server, again each time no way carried it, at once where
/// `try_now` says to, until it is answered or `asking`'s bound passes. An
/// attempt under way as the bound passes is let run as long as a dial may
/// take, and only one still unanswered after that may have been done.
pub(crate) async fn deliver<T, F>(
    asking: Asking,
    try_now: &mut TryNow,
    mut ask: impl FnMut() -> F,
) -> Result<T, Unanswered>
where
    F: Future<Output = anyhow::Result<T>>,
{
    let deadline = tokio::time::Instant::now() + asking.bound;
    let mut backoff = RecoveryBackoff::new(asking.initial_backoff, asking.max_backoff);
    loop {
        let attempt = ask();
        tokio::pin!(attempt);
        let (error, last) = match tokio::time::timeout_at(deadline, &mut attempt).await {
            Ok(Ok(answered)) => return Ok(answered),
            Ok(Err(error)) => (error, false),
            Err(_) => match tokio::time::timeout(asking.dialling, attempt).await {
                Ok(Ok(answered)) => return Ok(answered),
                Ok(Err(error)) => (error, true),
                // Past any dial: it reached the Server, and waits on it.
                Err(_) => return Err(Unanswered::MaybeDone),
            },
        };
        let not_in_time = || {
            Err(Unanswered::NotDone(ActError::Unreachable {
                message: NOT_IN_TIME.to_owned(),
            }))
        };
        match reached(&error) {
            Reached::Undelivered if last => return not_in_time(),
            Reached::Undelivered => {
                tracing::debug!("an act went undelivered, and waits to go: {error:#}");
                let retry_in = backoff.next();
                if tokio::time::timeout_at(deadline, try_now.or_after(retry_in))
                    .await
                    .is_err()
                {
                    return not_in_time();
                }
            }
            Reached::Lost => {
                tracing::debug!("an act's answer was lost: {error:#}");
                return Err(Unanswered::MaybeDone);
            }
            Reached::Refused => return Err(Unanswered::NotDone(crate::listing::failed(error))),
        }
    }
}

/// [`deliver`], for a request its Server answers the same however often it
/// is asked: one whose answer was lost is asked again too, until it is
/// answered or `asking`'s bound passes. Once any attempt may have reached the
/// Server, the request may have been done however the attempts after it go
/// unreached, so it never fails as unreached; a later refusal in the
/// Server's own words is its answer to the same request, and stands.
pub(crate) async fn deliver_again<T, F>(
    asking: Asking,
    try_now: &mut TryNow,
    mut ask: impl FnMut() -> F,
) -> Result<T, Unanswered>
where
    F: Future<Output = anyhow::Result<T>>,
{
    let deadline = tokio::time::Instant::now() + asking.bound;
    let mut backoff = RecoveryBackoff::new(asking.initial_backoff, asking.max_backoff);
    let mut reached = false;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let answered = deliver(
            Asking {
                bound: left,
                ..asking
            },
            try_now,
            &mut ask,
        )
        .await;
        match answered {
            Ok(answered) => return Ok(answered),
            Err(Unanswered::MaybeDone) => {
                reached = true;
                if tokio::time::Instant::now() >= deadline {
                    return Err(Unanswered::MaybeDone);
                }
                tracing::debug!(
                    "a request its Server answers alike went unanswered, and goes again"
                );
                let retry_in = backoff.next();
                if tokio::time::timeout_at(deadline, try_now.or_after(retry_in))
                    .await
                    .is_err()
                {
                    return Err(Unanswered::MaybeDone);
                }
            }
            Err(Unanswered::NotDone(ActError::Unreachable { .. })) if reached => {
                return Err(Unanswered::MaybeDone);
            }
            Err(not_done) => return Err(not_done),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use shaman_client::{
        SessionCommandTimings, SessionCommands, Transport as _, testing::ScriptedTransport,
    };
    use shaman_protocol::SessionId;

    use super::*;

    fn asking(bound: Duration) -> Asking {
        Asking {
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(5),
            bound,
            dialling: Duration::from_millis(20),
        }
    }

    fn failure(code: SessionErrorCode, message: &str) -> SessionError {
        SessionError::new(code, message.to_owned())
    }

    fn commands(transport: &Arc<ScriptedTransport>) -> SessionCommands {
        SessionCommands::new(
            transport.clone(),
            SessionCommandTimings {
                initial_recovery_backoff: Duration::from_millis(1),
                max_recovery_backoff: Duration::from_millis(5),
                attachment_fetch_timeout: Duration::from_secs(5),
                session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            },
        )
    }

    fn interrupted() -> shaman_client::TransportResponse {
        http::Response::new(shaman_client::full_body(Vec::new()))
    }

    #[test]
    fn what_is_kept_as_the_last_act_ends_is_done_before_swift_is_told_none_is_under_way() {
        let busy = Arc::new(std::sync::OnceLock::<watch::Receiver<bool>>::new());
        let told_then = Arc::new(std::sync::Mutex::new(Vec::new()));
        let acts = {
            let (busy, told_then) = (busy.clone(), told_then.clone());
            Acts::settling_with(move || {
                let told = busy.get().map(|busy| *busy.borrow());
                told_then.lock().unwrap().push(told);
            })
        };
        busy.set(acts.busy()).unwrap();
        let (first, second) = (acts.begin(), acts.begin());
        drop(first);
        assert!(
            told_then.lock().unwrap().is_empty(),
            "one is still under way"
        );
        drop(second);
        assert_eq!(
            *told_then.lock().unwrap(),
            [Some(true)],
            "done once, as the last ends, while Swift still holds one under way"
        );
        assert!(!*acts.busy().borrow());
    }

    #[tokio::test]
    async fn an_act_no_way_carried_waits_and_goes_when_its_server_answers() {
        let transport = Arc::new(ScriptedTransport::new(vec![
            Err(failure(
                SessionErrorCode::PairingConnectionFailed,
                "could not reach Remote at any paired address",
            )),
            Err(shaman_client::testing::unreachable()),
            Ok(interrupted()),
        ]));
        let commands = commands(&transport);
        let mut try_now = transport.try_now();
        let session = SessionId::new();
        let answered = deliver(asking(Duration::from_secs(5)), &mut try_now, || {
            commands.interrupt_session(session)
        })
        .await;
        assert_eq!(answered, Ok(()));
        assert_eq!(
            transport.asked(),
            3,
            "asked again each time it went undelivered"
        );
    }

    #[tokio::test]
    async fn an_act_whose_answer_was_lost_is_never_asked_again() {
        let transport = Arc::new(ScriptedTransport::new(vec![
            Err(failure(
                SessionErrorCode::PairingOutcomeUnknown,
                "Remote API request was delivered, and its answer was lost",
            )),
            Ok(interrupted()),
        ]));
        let commands = commands(&transport);
        let mut try_now = transport.try_now();
        let session = SessionId::new();
        let lost = deliver(asking(Duration::from_secs(5)), &mut try_now, || {
            commands.interrupt_session(session)
        })
        .await;
        assert_eq!(lost, Err(Unanswered::MaybeDone));
        assert_eq!(transport.asked(), 1);
    }

    #[tokio::test]
    async fn a_request_its_server_answers_alike_whose_answer_was_lost_is_asked_again() {
        let transport = Arc::new(ScriptedTransport::new(vec![
            Err(failure(
                SessionErrorCode::PairingOutcomeUnknown,
                "Remote API request was delivered, and its answer was lost",
            )),
            Ok(interrupted()),
        ]));
        let commands = commands(&transport);
        let mut try_now = transport.try_now();
        let session = SessionId::new();
        let answered = deliver_again(asking(Duration::from_secs(5)), &mut try_now, || {
            commands.interrupt_session(session)
        })
        .await;
        assert_eq!(answered, Ok(()));
        assert_eq!(transport.asked(), 2);
    }

    #[tokio::test]
    async fn a_request_its_server_answers_alike_lost_and_then_unreached_at_its_bound_may_have_been_done()
     {
        // Lost once, and carried by no way after, until the bound passes.
        let mut answers = vec![Err(failure(
            SessionErrorCode::PairingOutcomeUnknown,
            "Remote API request was delivered, and its answer was lost",
        ))];
        answers.extend((0..1_000).map(|_| {
            Err(failure(
                SessionErrorCode::PairingConnectionFailed,
                "could not reach Remote at any paired address",
            ))
        }));
        let transport = Arc::new(ScriptedTransport::new(answers));
        let commands = commands(&transport);
        let mut try_now = transport.try_now();
        let session = SessionId::new();
        let unanswered = deliver_again(asking(Duration::from_millis(60)), &mut try_now, || {
            commands.interrupt_session(session)
        })
        .await;
        assert_eq!(unanswered, Err(Unanswered::MaybeDone), "never as not done");
        assert!(transport.asked() > 1, "asked again until the bound passed");
    }

    #[tokio::test]
    async fn a_request_its_server_answers_alike_lost_and_then_refused_is_refused_in_its_words() {
        let refused = failure(SessionErrorCode::PromptConflict, "Prompt conflict");
        let transport = Arc::new(ScriptedTransport::new(vec![
            Err(failure(
                SessionErrorCode::PairingOutcomeUnknown,
                "Remote API request was delivered, and its answer was lost",
            )),
            Ok(shaman_client::testing::refusal(
                http::StatusCode::CONFLICT,
                &refused,
            )),
        ]));
        let commands = commands(&transport);
        let mut try_now = transport.try_now();
        let session = SessionId::new();
        let unanswered = deliver_again(asking(Duration::from_secs(5)), &mut try_now, || {
            commands.interrupt_session(session)
        })
        .await;
        assert_eq!(
            unanswered,
            Err(Unanswered::NotDone(ActError::Refused {
                message: "Prompt conflict".to_owned()
            })),
            "the Server's answer to the same request"
        );
    }

    #[tokio::test]
    async fn a_request_its_server_answers_alike_still_unanswered_at_its_bound_may_have_been_done() {
        let stalled = shaman_client::testing::Answering::new(|_| std::future::pending());
        let commands = SessionCommands::new(
            stalled,
            SessionCommandTimings {
                initial_recovery_backoff: Duration::from_millis(1),
                max_recovery_backoff: Duration::from_millis(5),
                attachment_fetch_timeout: Duration::from_secs(5),
                session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            },
        );
        let session = SessionId::new();
        let unanswered = deliver_again(
            asking(Duration::from_millis(20)),
            &mut TryNow::never(),
            || commands.interrupt_session(session),
        )
        .await;
        assert_eq!(unanswered, Err(Unanswered::MaybeDone));
    }

    #[tokio::test]
    async fn an_act_still_dialling_as_its_bound_passes_and_carried_by_no_way_was_not_done() {
        // The one attempt is under way as the bound passes, and its dial
        // fails a moment later: nothing was sent.
        let dialling = shaman_client::testing::Answering::new(|_| async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            Err(failure(
                SessionErrorCode::PairingConnectionFailed,
                "could not reach Remote at any paired address",
            ))
        });
        let commands = SessionCommands::new(
            dialling,
            SessionCommandTimings {
                initial_recovery_backoff: Duration::from_millis(1),
                max_recovery_backoff: Duration::from_millis(5),
                attachment_fetch_timeout: Duration::from_secs(5),
                session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            },
        );
        let session = SessionId::new();
        let mut asked = asking(Duration::from_millis(20));
        asked.dialling = Duration::from_secs(5);
        let unanswered = deliver(asked, &mut TryNow::never(), || {
            commands.interrupt_session(session)
        })
        .await;
        assert_eq!(
            unanswered,
            Err(Unanswered::NotDone(ActError::Unreachable {
                message: NOT_IN_TIME.to_owned()
            }))
        );
    }

    #[tokio::test]
    async fn an_answer_that_could_not_be_read_may_have_been_success_and_is_never_asked_again() {
        // A success whose body was cut off: the Server took it.
        let cut = || {
            Ok(http::Response::new(shaman_client::full_body(
                br#"{"outcome":"withdrew_prompt","prompt":{"id":"#.to_vec(),
            )))
        };
        let transport = Arc::new(ScriptedTransport::new(vec![cut(), cut()]));
        let commands = commands(&transport);
        let mut try_now = transport.try_now();
        let session = SessionId::new();
        let lost = deliver(asking(Duration::from_secs(5)), &mut try_now, || {
            commands.interrupt_session_reporting_outcome(session)
        })
        .await;
        assert_eq!(lost, Err(Unanswered::MaybeDone));
        assert_eq!(transport.asked(), 1);
    }

    #[tokio::test]
    async fn an_act_still_unanswered_when_its_bound_passes_may_have_been_done() {
        let stalled = shaman_client::testing::Answering::new(|_| std::future::pending());
        let commands = SessionCommands::new(
            stalled,
            SessionCommandTimings {
                initial_recovery_backoff: Duration::from_millis(1),
                max_recovery_backoff: Duration::from_millis(5),
                attachment_fetch_timeout: Duration::from_secs(5),
                session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            },
        );
        let session = SessionId::new();
        let unanswered = deliver(
            asking(Duration::from_millis(20)),
            &mut TryNow::never(),
            || commands.interrupt_session(session),
        )
        .await;
        assert_eq!(unanswered, Err(Unanswered::MaybeDone));
    }

    #[tokio::test]
    async fn an_act_no_way_carried_by_its_bound_was_not_done_and_says_so() {
        let transport = Arc::new(ScriptedTransport::new(Vec::new()));
        let commands = commands(&transport);
        let session = SessionId::new();
        let unreached = deliver(
            asking(Duration::from_millis(30)),
            &mut TryNow::never(),
            || commands.interrupt_session(session),
        )
        .await;
        assert_eq!(
            unreached,
            Err(Unanswered::NotDone(ActError::Unreachable {
                message: NOT_IN_TIME.to_owned()
            }))
        );
        assert!(transport.asked() > 1, "asked until the bound passed");
    }

    #[tokio::test]
    async fn an_act_its_server_refused_fails_in_its_words_at_once() {
        let refused = failure(SessionErrorCode::SessionNotFound, "Session not found");
        let transport = Arc::new(ScriptedTransport::new(vec![Ok(
            shaman_client::testing::refusal(http::StatusCode::NOT_FOUND, &refused),
        )]));
        let commands = commands(&transport);
        let mut try_now = transport.try_now();
        let session = SessionId::new();
        let gone = deliver(asking(Duration::from_secs(5)), &mut try_now, || {
            commands.interrupt_session(session)
        })
        .await;
        assert_eq!(
            gone,
            Err(Unanswered::NotDone(ActError::Gone {
                message: "Session not found".to_owned()
            }))
        );
        assert_eq!(transport.asked(), 1);
    }

    #[test]
    fn swift_is_told_whether_any_act_is_under_way_only_as_that_changes() {
        let acts = Acts::default();
        let mut busy = acts.busy();
        assert!(!*busy.borrow_and_update());
        let first = acts.begin();
        assert!(busy.has_changed().unwrap());
        assert!(*busy.borrow_and_update());
        let second = acts.begin();
        drop(first);
        assert!(!busy.has_changed().unwrap(), "one is still under way");
        drop(second);
        assert!(!*busy.borrow_and_update());
    }
}

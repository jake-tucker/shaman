//! What the runtime hands out of what it was answered, and what a reply
//! settles, at its own seam: answers are put to it as the work it spawned
//! would put them, with no Server behind it.

use shaman_client_model::{attachments::ClipboardRead, submission::PreparationAttempt};
use shaman_managed_client::{ManagedClient, SessionSubscription};
use shaman_protocol::{
    AgentSelection, AgentSelectionOperationId, ModelId, Origin, PromptId, ProviderId, SessionId,
    SessionReference,
};

use futures_util::FutureExt as _;

use super::Runtime;

mod interleaving;
use crate::{
    Client, Event, OwnRequestContext, Reply, RuntimeEvent, RuntimeTimings, Ticket, Whereabouts,
    attach::AttachOperationId,
    spawn::{Arrival, ListingOrAttach, SubmissionResult},
};

/// A Client supplying nothing a test here reaches.
struct Nothing;

impl Client for Nothing {
    type Request = ();
    type Answer = ();
    type DrawnAt = ();
    type Drawable = ();

    fn carry_out(&mut self, (): (), _: OwnRequestContext<'_, ()>) {}

    fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>) {
        done(ClipboardRead::Empty);
    }

    fn open_link(&mut self, _: &str) {}

    fn drawable(_: &(), _: Vec<u8>) -> anyhow::Result<()> {
        Ok(())
    }
}

fn studio() -> Origin {
    Origin::Remote("studio".to_owned())
}

/// A runtime of no Server whose Client is where `whereabouts` says.
fn whereabouts_as(whereabouts: Whereabouts) -> Runtime<Nothing> {
    Runtime::new(
        ManagedClient::offline(),
        Nothing,
        whereabouts,
        RuntimeTimings::default(),
    )
}

fn handed(runtime: &mut Runtime<Nothing>, arrival: Arrival) -> Option<RuntimeEvent> {
    match runtime.arrival(arrival)? {
        Event::Runtime(event) => Some(event),
        Event::Thumbnail { .. } | Event::Own(()) => None,
    }
}

fn selection_updated(session: &SessionReference) -> Arrival {
    Arrival::Submission(SubmissionResult::AgentSelectionUpdated {
        session: session.clone(),
        operation_id: AgentSelectionOperationId::new(),
        selection: AgentSelection {
            provider: ProviderId::new("none"),
            model: ModelId::new("scripted"),
            options: Vec::new(),
        },
    })
}

fn preparation_failed(origin: Origin) -> Arrival {
    Arrival::Submission(SubmissionResult::CheckoutPreparationFailed {
        origin,
        attempt: PreparationAttempt::from_count(1),
        prompt_id: PromptId::new(),
        failure: shaman_client_model::submission::PreparationFailure::other(
            "the Worktree could not be made",
        ),
    })
}

/// A Session's Server answering for a Session the Client has left is no
/// answer to it: what it says is dropped, and what it says of the Session
/// open is handed over.
#[tokio::test]
async fn an_answer_for_a_session_left_is_dropped() {
    let (left, open) = (
        SessionReference::new(Origin::Local, SessionId::new()),
        SessionReference::new(Origin::Local, SessionId::new()),
    );
    let mut runtime = whereabouts_as(Whereabouts {
        landing_origin: Origin::Local,
        session: Some(open.clone()),
        held_posture: None,
    });

    assert!(handed(&mut runtime, selection_updated(&left)).is_none());
    assert!(matches!(
        handed(&mut runtime, selection_updated(&open)),
        Some(RuntimeEvent::AgentSelectionUpdated { .. })
    ));
}

/// A Server the Landing has moved away from answers nothing the Client still
/// awaits: its answer is dropped, and the Server it stands on now is heard.
#[tokio::test]
async fn an_answer_from_a_server_turned_away_from_is_dropped() {
    let mut runtime = whereabouts_as(Whereabouts {
        landing_origin: studio(),
        session: None,
        held_posture: None,
    });

    assert!(handed(&mut runtime, preparation_failed(Origin::Local)).is_none());
    assert!(matches!(
        handed(&mut runtime, preparation_failed(studio())),
        Some(RuntimeEvent::CheckoutPreparationFailed { .. })
    ));
}

/// The Skills listed are those of the Server of what is in view, whichever
/// the Landing stands on.
#[tokio::test]
async fn skills_are_heard_from_the_server_of_what_is_in_view() {
    let listing_failed = |origin: Origin| {
        Arrival::Skills(crate::spawn::SkillCatalogResult::Failed {
            origin,
            request: shaman_protocol::SkillCatalogRequest {
                execution_directory: shaman_protocol::ExecutionDirectory {
                    path: std::env::temp_dir(),
                },
                provider: ProviderId::new("none"),
            },
            error: "unread".to_owned(),
        })
    };
    for (landing, open) in [(Origin::Local, studio()), (studio(), Origin::Local)] {
        let mut runtime = whereabouts_as(Whereabouts {
            landing_origin: landing.clone(),
            session: Some(SessionReference::new(open.clone(), SessionId::new())),
            held_posture: None,
        });
        assert!(handed(&mut runtime, listing_failed(landing.clone())).is_none());
        assert!(handed(&mut runtime, listing_failed(open)).is_some());

        runtime.whereabouts.session = None;
        assert!(handed(&mut runtime, listing_failed(landing)).is_some());
    }
}

/// An attach answered is adopted by the reply that answers it, where that
/// reply has its Session open, and by no reply the reader's act made
/// meanwhile, whatever that one says is open.
#[tokio::test]
async fn an_attach_is_settled_by_its_own_reply_and_by_no_act() {
    let session = SessionReference::new(Origin::Local, SessionId::new());
    let mut runtime = whereabouts_as(Whereabouts::default());
    let (_feed, subscription) = SessionSubscription::fed_by(1);
    let operation = attach_awaited(&mut runtime, &session);
    let event = runtime
        .arrival(Arrival::Picker(ListingOrAttach::Attached {
            reference: session.clone(),
            operation,
            snapshot: Box::new(snapshot_of(session.session_id)),
            subscription,
        }))
        .expect("the attach awaited is handed over");
    let ticket = runtime.hand_out(event).ticket;
    let open = Whereabouts {
        landing_origin: Origin::Local,
        session: Some(session),
        held_posture: None,
    };

    let _ = runtime.carry_out(Reply::asking(open.clone(), []));
    assert!(
        runtime.subscription_for_tests().is_none(),
        "an act adopted the attach's stream"
    );

    let _ = runtime.carry_out(Reply::answering(ticket, open, []));
    assert!(
        runtime.subscription_for_tests().is_some(),
        "the attach's own reply adopts its stream"
    );
}

/// An idle Session `session_id`, with nothing in it.
fn snapshot_of(session_id: SessionId) -> shaman_protocol::SessionSnapshot {
    let mut session = shaman_protocol::Session::for_tests(shaman_protocol::Workspace::directory(
        std::env::temp_dir(),
    ));
    session.id = session_id;
    shaman_protocol::SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: String::new(),
        title_pending: false,
        icon: None,
        session,
        revision: shaman_protocol::SessionRevision::INITIAL,
        prompts: Vec::new(),
        turns: Vec::new(),
        messages: Vec::new(),
        activities: Vec::new(),
        transcript: Vec::new(),
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: shaman_protocol::SessionRevision(0),
        watches: Vec::new(),
        waiting_on_subagents: None,
        running_subagents: 0,
        current_model: None,
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        attachments: Vec::new(),
        queued_delegations: 0,
    }
}

/// Begins an attach of `session` whose work never answers, and answers the
/// operation it was given, as the answer it awaits names.
fn attach_awaited(runtime: &mut Runtime<Nothing>, session: &SessionReference) -> AttachOperationId {
    let mut begun = None;
    runtime.tasks.attach_with(session.clone(), |_, operation| {
        begun = Some(operation);
        tokio::spawn(std::future::pending())
    });
    begun.expect("the attach began")
}

/// `run` hands out one event at a time: with two answers waiting, the
/// second goes out only once the reply naming the first's ticket is carried
/// out, and neither a reader's act nor a reply naming another ticket lets it
/// go.
#[tokio::test(start_paused = true)]
async fn run_hands_out_the_next_event_only_once_the_one_before_is_answered() {
    let (_lifecycle, managed) = ManagedClient::fed_by(1);
    let runtime = Runtime::new(
        managed,
        Nothing,
        Whereabouts::default(),
        RuntimeTimings::default(),
    );
    let first_paste = shaman_client_model::attachments::PasteId::default();
    for paste in [first_paste, first_paste.after()] {
        runtime
            .arrivals
            .send(Arrival::Answer(RuntimeEvent::ClipboardRead {
                paste,
                read: ClipboardRead::Empty,
            }))
            .expect("the runtime takes answers");
    }
    let (mut replier, replies) = crate::replies::<Nothing>();
    let (handed, mut handed_out) = tokio::sync::mpsc::unbounded_channel();
    let running =
        tokio::spawn(runtime.run(move |event| handed.send(event.ticket).is_ok(), replies));
    let wait = std::time::Duration::from_secs(1);
    let first = tokio::time::timeout(wait, handed_out.recv())
        .await
        .expect("the first answer is handed out")
        .expect("the runtime runs");

    replier.send(Reply::asking(Whereabouts::default(), []));
    assert!(
        tokio::time::timeout(wait, handed_out.recv()).await.is_err(),
        "a reader's act answers no event"
    );
    replier.send(Reply::answering(
        Ticket(first.0 + 7),
        Whereabouts::default(),
        [],
    ));
    assert!(
        tokio::time::timeout(wait, handed_out.recv()).await.is_err(),
        "a reply naming another ticket does not answer the first"
    );
    replier.send(Reply::answering(first, Whereabouts::default(), []));
    let second = tokio::time::timeout(wait, handed_out.recv())
        .await
        .expect("the second answer is handed out once the first is answered")
        .expect("the runtime runs");
    assert_ne!(second, first);

    replier.send(Reply::asking(Whereabouts::default(), [crate::Ask::Exit]));
    running
        .await
        .expect("the runtime's task ends")
        .expect("the runtime ends cleanly");
}

/// A refused answer is judged afresh as it goes out again, against every
/// reply carried out by then: the reader having left after refusing an
/// attach, its answer is dropped whole rather than handed out stamped with
/// a count it was never judged against, and no stream of the Session left is
/// held.
#[tokio::test]
async fn a_refused_attach_is_judged_again_as_it_goes_out_again() {
    let session = SessionReference::new(Origin::Local, SessionId::new());
    let (_lifecycle, managed) = ManagedClient::fed_by(1);
    let mut runtime = Runtime::new(
        managed,
        Nothing,
        Whereabouts::default(),
        RuntimeTimings::default(),
    );
    let (_feed, subscription) = SessionSubscription::fed_by(1);
    let operation = attach_awaited(&mut runtime, &session);
    let (mut replier, mut replies) = crate::replies::<Nothing>();
    let open = Whereabouts {
        landing_origin: Origin::Local,
        session: Some(session.clone()),
        held_posture: None,
    };

    // The reader asks something while the attach's answer is on its way.
    replier.send(Reply::asking(
        open.clone(),
        [crate::Ask::Runtime(crate::RuntimeRequest::OpenLink(
            "https://example.invalid".to_owned(),
        ))],
    ));
    runtime
        .arrivals
        .send(Arrival::Picker(ListingOrAttach::Attached {
            reference: session.clone(),
            operation,
            snapshot: Box::new(snapshot_of(session.session_id)),
            subscription,
        }))
        .expect("the runtime takes answers");
    let handed = runtime.next().await.expect("handed out");
    assert!(!replier.takes(&handed), "the model has replied since");
    replier.send(Reply::refusing(handed, open));
    // And leaves, right after refusing it.
    replier.send(Reply::asking(
        Whereabouts::default(),
        [crate::Ask::Runtime(crate::RuntimeRequest::LeaveSession)],
    ));
    for _ in 0..3 {
        let reply = replies.ready().expect("a reply made");
        let _ = runtime.carry_out(reply);
    }

    assert!(
        runtime.next().now_or_never().is_none(),
        "the attach left behind is not handed out again"
    );
    assert!(runtime.subscription_for_tests().is_none());
    assert!(!runtime.tasks.awaits_attach(operation));
}

#[tokio::test]
async fn a_session_stream_hitting_remote_removed_ends_cleanly_without_failing_the_runtime() {
    let studio = Origin::Remote("studio".to_owned());
    let session = SessionReference::new(studio.clone(), SessionId::new());
    let (_lifecycle, managed) = ManagedClient::fed_by(1);
    let mut runtime = Runtime::new(
        managed,
        Nothing,
        Whereabouts {
            landing_origin: Origin::Local,
            session: Some(session.clone()),
            held_posture: None,
        },
        RuntimeTimings::default(),
    );
    let (feed, subscription) = SessionSubscription::fed_by(2);
    runtime.tasks.subscription = Some(subscription);
    feed.send(Err(
        shaman_managed_client::SessionStreamError::remote_removed("Remote not found"),
    ))
    .await
    .expect("send RemoteRemoved on open session stream");

    let handed = runtime
        .next()
        .await
        .expect("RemoteRemoved does not fail Runtime::next()");
    assert!(
        matches!(
            handed.event,
            Event::Runtime(RuntimeEvent::SessionStreamFailed {
                ref origin,
                event: shaman_client_model::events::ManagedEvent::RemoteRemoved,
            }) if *origin == studio
        ),
        "expected SessionStreamFailed(RemoteRemoved), got {:?}",
        handed.event
    );
    assert!(
        runtime.subscription_for_tests().is_none(),
        "subscription is ended once the Remote is no longer held"
    );
}

#[tokio::test]
async fn revoked_or_incompatible_session_stream_ends_subscription_and_hands_out_failure() {
    let (_events, managed) = ManagedClient::fed_by(4);
    let studio = Origin::Remote("studio".to_owned());
    let session = SessionReference::new(studio.clone(), SessionId::new());
    let mut runtime = Runtime::new(
        managed,
        Nothing,
        Whereabouts {
            landing_origin: Origin::Local,
            session: Some(session),
            held_posture: None,
        },
        RuntimeTimings::default(),
    );
    let (feed, subscription) = SessionSubscription::fed_by(2);
    runtime.tasks.subscription = Some(subscription);
    feed.send(Err(shaman_managed_client::SessionStreamError::remote(
        shaman_protocol::RemoteStatus::Revoked,
        "Remote revoked this pairing",
    )))
    .await
    .expect("send terminal Remote failure on open session stream");

    let handed = runtime
        .next()
        .await
        .expect("terminal Remote failure does not fail Runtime::next()");
    assert!(
        matches!(
            handed.event,
            Event::Runtime(RuntimeEvent::SessionStreamFailed {
                ref origin,
                event: shaman_client_model::events::ManagedEvent::RemoteFailed {
                    status: shaman_protocol::RemoteStatus::Revoked,
                    ..
                },
            }) if *origin == studio
        ),
        "expected SessionStreamFailed(RemoteFailed(Revoked)), got {:?}",
        handed.event
    );
    assert!(
        runtime.subscription_for_tests().is_none(),
        "subscription is ended once the Remote's Pairing fails terminally"
    );
}

#[tokio::test]
async fn a_lost_attachment_discards_both_queued_and_late_access_answers() {
    use shaman_managed_client::ManagedEvent;

    let (_feed, client) = ManagedClient::fed_by(1);
    let mut runtime = Runtime::new(
        client,
        Nothing,
        Whereabouts::default(),
        RuntimeTimings::default(),
    );
    let old = runtime.access_answers.clone();
    old.send(()).unwrap();
    runtime.lifecycle(ManagedEvent::Recovering(
        shaman_managed_client::RecoveryStatus {
            attempt: 1,
            retry_in: std::time::Duration::from_millis(1),
            unreachable: None,
        },
    ));
    assert!(old.send(()).is_err());
    assert!(runtime.next().now_or_never().is_none());
    runtime.access_answers.send(()).unwrap();
    assert!(runtime.next().now_or_never().is_some());
}

#[tokio::test]
async fn pairing_rejects_a_late_result_from_a_previous_server_run() {
    let mut runtime = whereabouts_as(Whereabouts {
        landing_origin: Origin::Local,
        session: None,
        held_posture: None,
    });
    let run = uuid::Uuid::new_v4();
    let id = uuid::Uuid::new_v4();
    let answer = || {
        Arrival::Answer(RuntimeEvent::PairingFinished(
            Some(run),
            id,
            Box::new(Err(shaman_protocol::SessionError::new(
                shaman_protocol::SessionErrorCode::PairingOutcomeUnknown,
                "lost",
            ))),
        ))
    };
    assert!(handed(&mut runtime, answer()).is_none());
    runtime.server_run = Some(uuid::Uuid::new_v4());
    assert!(handed(&mut runtime, answer()).is_none());
    runtime.server_run = Some(run);
    assert!(
        matches!(handed(&mut runtime,answer()),Some(RuntimeEvent::PairingFinished(_,key,_)) if key==id)
    );
}

#[tokio::test]
async fn pairing_local_pre_send_failure_is_not_issuer_uncertainty_and_save_remains_retryable() {
    use shaman_client_model::invite::{PairCommand, ReviewLease, Verified};
    use shaman_protocol::{
        InviteCompletion, InviteVerification, PreparedInvite, RedeemInviteRequest, Remote,
        RemoteStatus,
    };
    struct Lease;
    impl ReviewLease for Lease {}
    let id = uuid::Uuid::new_v4();
    let review = InviteVerification {
        reference: id,
        previous: vec![],
        replaces_offer: false,
        terms: PreparedInvite {
            hostname: "studio".into(),
            fingerprint: "issuer".into(),
            grant: Default::default(),
            serving_share: None,
            supports_network_sharing_review: false,
            retained_identity: false,
            existing_local_share: None,
            initial_local_share: false,
        },
    };
    let command = PairCommand::Confirm(Box::new((
        Verified {
            review,
            lease: std::sync::Arc::new(Lease),
        },
        RedeemInviteRequest::unreviewed("private".into(), Some("studio".into()), vec![], false),
    )));
    let local = ManagedClient::offline().attached_administration(None);
    let interval = std::time::Duration::from_millis(1);
    let error = super::complete_pairing(&local, command, interval)
        .await
        .unwrap_err();
    assert_eq!(
        error.code,
        shaman_protocol::SessionErrorCode::PairingConnectionFailed
    );
    assert!(error.message.contains("local server"));
    let remote = Remote {
        edit_revision: uuid::Uuid::new_v4(),
        name: "studio".into(),
        fingerprint: "issuer".into(),
        status: RemoteStatus::Available,
        ways: vec![],
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    let retry = PairCommand::Save(id, Box::new(remote.clone()));
    assert!(
        matches!(super::complete_pairing(&local,retry,interval).await.unwrap(),InviteCompletion::RetrySaving(saved) if saved==remote)
    );
}

#[tokio::test]
async fn discovery_cannot_cross_a_server_run() {
    let mut runtime = whereabouts_as(Whereabouts::default());
    let ticket = shaman_client_model::discovery::ConnectRequest(42);
    runtime.server_run = Some(uuid::Uuid::new_v4());
    runtime.runtime(crate::RuntimeRequest::Discover(ticket));
    let arrival = runtime.arrived.recv().await.unwrap();
    assert!(
        matches!(handed(&mut runtime,arrival),Some(RuntimeEvent::Discovery(id,shaman_client_model::discovery::Answer::Offline)) if id==ticket)
    );
}

#[tokio::test]
async fn interactive_stream_preserves_refusals_eof_and_owned_cancellation() {
    use crate::RuntimeRequest;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use shaman_client_model::interactive::{Start, Update};
    use shaman_protocol::{SessionError, SessionErrorCode, interactive_pairing::*};
    use uuid::Uuid;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = ManagedClient::reaching(&format!("http://{}", listener.local_addr().unwrap()));
    let run = local.fed_instance_id();
    let mut runtime = Runtime::new(
        local,
        Nothing,
        Whereabouts::default(),
        RuntimeTimings::default(),
    );
    runtime.server_run = Some(run);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let opened = tx.clone();
    let app = Router::new()
        .route(
            "/v1/pairing/interactive/laptop",
            post(async move |Json(r): Json<StartInteractiveLaptopRequest>| {
                match r.selected_relay.as_str() {
                    "eof" => Ok(""),
                    "wait" => {
                        opened.send(r.owner_id).unwrap();
                        std::future::pending().await
                    }
                    _ => Err((
                        StatusCode::CONFLICT,
                        Json(SessionError::new(
                            SessionErrorCode::InvalidCommand,
                            "Already busy.",
                        )),
                    )),
                }
            }),
        )
        .route(
            "/v1/pairing/interactive/laptop/cancel",
            post(async move |Json(r): Json<CancelInteractiveRequest>| {
                tx.send(r.owner_id).unwrap();
                Json(InteractiveLaptopCancelAnswer::Ok)
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let start = |relay: &str, id| {
        RuntimeRequest::Interactive(Start::Receive(StartInteractiveLaptopRequest {
            owner_id: id,
            expected_serving_pin: "aa".repeat(32),
            selected_relay: relay.into(),
        }))
    };
    tokio::time::timeout(std::time::Duration::from_secs(3),async {
        for relay in ["refused","eof"]{
            let id=Uuid::new_v4();
            runtime.runtime(start(relay,id));
            let arrival=runtime.arrived.recv().await.unwrap();
            let Some(RuntimeEvent::Interactive(owner,update))=handed(&mut runtime,arrival) else{panic!("missing interactive update")};
            assert_eq!(owner,id);
            if relay=="refused"{
                assert!(matches!(update,Update::Refused{sending:false,error} if error.message=="Already busy." && error.code==SessionErrorCode::InvalidCommand));
            }else{
                assert!(matches!(update,Update::Receiving(InteractiveLaptopState::Closed{reason:InteractiveLaptopCloseReason::Disconnected})));
            }
        }
        let id=Uuid::new_v4();
        runtime.runtime(start("wait",id));
        assert_eq!(rx.recv().await,Some(id));
        runtime.runtime(RuntimeRequest::EndInteractive(Uuid::new_v4()));
        assert!(runtime.interactive.is_some());
        runtime.runtime(RuntimeRequest::EndInteractive(id));
        assert_eq!(rx.recv().await,Some(id));
        assert!(runtime.interactive.is_none());
    }).await.unwrap();
    task.abort();
}

#[tokio::test]
async fn interactive_verification_checks_ownership_and_preserves_cancel_racing_release() {
    use crate::RuntimeRequest;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use shaman_client_model::interactive::{Start, Update};
    use shaman_protocol::interactive_pairing::*;
    use tokio::sync::{mpsc, oneshot};
    use uuid::Uuid;

    async fn next(runtime: &mut Runtime<Nothing>, id: Uuid) -> Update {
        let arrival = runtime.arrived.recv().await.unwrap();
        let Some(RuntimeEvent::Interactive(owner, update)) = handed(runtime, arrival) else {
            panic!("missing answer")
        };
        assert_eq!(owner, id);
        update
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = ManagedClient::reaching(&format!("http://{}", listener.local_addr().unwrap()));
    let run = local.fed_instance_id();
    let mut runtime = Runtime::new(
        local,
        Nothing,
        Whereabouts::default(),
        RuntimeTimings::default(),
    );
    runtime.server_run = Some(run);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let verify = post(
        async move |Json(request): Json<SubmitInteractiveCodeRequest>| {
            let (answer, wait) = oneshot::channel::<Result<axum::response::Response, StatusCode>>();
            tx.send((request, answer)).unwrap();
            wait.await.unwrap()
        },
    );
    let app = Router::new()
        .route(
            "/v1/pairing/interactive/desktop",
            post(async || std::future::pending::<String>().await),
        )
        .route(
            "/v1/pairing/interactive/laptop",
            post(async || std::future::pending::<String>().await),
        )
        .route("/v1/pairing/interactive/desktop/code", verify.clone())
        .route("/v1/pairing/interactive/laptop/code", verify)
        .route(
            "/v1/pairing/interactive/desktop/cancel",
            post(async || {
                Json(InteractiveDesktopCancelAnswer::Ok {
                    outcome: InteractiveDesktopCancelOutcome::UncertainDelivery,
                })
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let send = |id| {
        RuntimeRequest::VerifyInteractive(SubmitInteractiveCodeRequest {
            owner_id: id,
            code: InteractiveCode::parse("K7QF-2MXP").unwrap(),
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        use axum::response::IntoResponse;
        for sending in [false, true] {
            let id = Uuid::new_v4();
            let relay = "https://relay.example".to_owned();
            let start = if sending {
                Start::Send(OpenInteractiveDesktopRequest {
                    owner_id: id,
                    invite: shaman_protocol::InviteText("fixture".into()),
                    offered_relays: vec![relay],
                })
            } else {
                Start::Receive(StartInteractiveLaptopRequest {
                    owner_id: id,
                    expected_serving_pin: "42".repeat(32),
                    selected_relay: relay,
                })
            };
            runtime.runtime(RuntimeRequest::Interactive(start));
            runtime.runtime(send(Uuid::new_v4()));
            runtime.runtime(send(id));
            let (request, answer) = rx.recv().await.unwrap();
            assert_eq!(request.owner_id, id);
            assert_eq!(request.code.canonical(), "K7QF2MXP");
            answer.send(Err(StatusCode::BAD_GATEWAY)).unwrap();
            let update = next(&mut runtime, id).await;
            if sending {
                assert!(matches!(
                    update,
                    Update::Sending(InteractiveDesktopState::Closed {
                        reason: InteractiveDesktopCloseReason::UncertainDelivery
                    })
                ));
            } else {
                assert!(matches!(
                    update,
                    Update::Receiving(InteractiveLaptopState::Closed {
                        reason: InteractiveLaptopCloseReason::Disconnected
                    })
                ));
            }
            runtime.runtime(send(id));
            let (request, answer) = rx.recv().await.unwrap();
            assert_eq!(request.owner_id, id);
            if sending {
                runtime.runtime(RuntimeRequest::EndInteractive(id));
                assert!(matches!(
                    next(&mut runtime, id).await,
                    Update::Cancelled(InteractiveDesktopCancelAnswer::Ok {
                        outcome: InteractiveDesktopCancelOutcome::UncertainDelivery
                    })
                ));
                answer
                    .send(Ok(Json(InteractiveDesktopSubmitAnswer::Ok {
                        outcome: InteractiveDesktopSubmitOutcome::Delivered,
                    })
                    .into_response()))
                    .unwrap();
                assert!(matches!(
                    next(&mut runtime, id).await,
                    Update::SenderAnswer(InteractiveDesktopSubmitAnswer::Ok {
                        outcome: InteractiveDesktopSubmitOutcome::Delivered
                    })
                ));
            } else {
                answer
                    .send(Ok(Json(InteractiveLaptopSubmitAnswer::Ok {
                        outcome: InteractiveLaptopSubmitOutcome::VerifiedRevealSecondCode,
                    })
                    .into_response()))
                    .unwrap();
                assert!(matches!(
                    next(&mut runtime, id).await,
                    Update::ReceiverAnswer(InteractiveLaptopSubmitAnswer::Ok { .. })
                ));
            }
        }
        assert!(rx.try_recv().is_err());
    })
    .await
    .unwrap();
    task.abort();
}

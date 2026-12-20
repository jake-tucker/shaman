use std::{collections::HashSet, sync::Arc};

use shaman_client::testing::{ScriptedTransport, open_stream_of, refusal, session_snapshot};
use shaman_client_model::{
    attachments::{ClipboardRead, ThumbnailRequest},
    context::ContextBreakdownRefusal,
    metrics::MetricsReadRefusal,
    remote_access::KnownAccess,
    submission::PreparationAttempt,
};
use shaman_managed_client::{
    ManagedClient, SessionCommandTimings, SessionCommands, SessionStreamError,
};
use shaman_protocol::{
    ApprovalPosture, AttachmentId, ClaudePermissionMode, CompactSessionRequest, ExecutionDirectory,
    InsightsQuery, Outlook, PeerCapability, PeerGrant, PostureCeiling, PrepareCheckoutRequest,
    ProviderId, RemoteStatus, SESSION_SNAPSHOT_EVENT, SessionError, SessionErrorCode, SessionId,
    SessionReference, SessionTimestamp, UsageMetricsInterval,
};

use super::{
    Arrival, Arrivals, SubmissionResult, compaction_refusal, context_breakdown_refusal,
    interrupt_result, remote_failure_from_session_error, session_listing_failure_reason,
    spawn_checkout_preparation, spawn_session_subscription, thumbnail_answer,
    upload_failure_reason, usage_metrics_refusal, workspace_listing_failure_reason,
};
use crate::{Client, OwnRequestContext, Whereabouts, refusals::peer_refusal, tasks::SessionTasks};

fn arrivals() -> Arrivals {
    Arrivals::new(tokio::sync::mpsc::unbounded_channel().0)
}

fn refused(code: SessionErrorCode) -> anyhow::Error {
    anyhow::Error::new(SessionError::new(code, "the server's own words"))
}

/// A Session its Remote withholds is asked for again only once the Remote
/// lets it be read, and is then read with nothing asked of its reader.
#[tokio::test(start_paused = true)]
async fn a_session_withheld_is_subscribed_to_once_it_is_allowed() {
    let session_id = SessionId::new();
    let snapshot = serde_json::to_string(&session_snapshot(session_id, 3)).unwrap();
    let transport = Arc::new(ScriptedTransport::new(vec![
        Ok(refusal(
            http::StatusCode::FORBIDDEN,
            &SessionError::capability_required(PeerCapability::SessionsRead),
        )),
        Ok(open_stream_of(&[(
            SESSION_SNAPSHOT_EVENT,
            Some(3),
            snapshot,
        )])),
    ]));
    let backoff = std::time::Duration::from_millis(5);
    let commands = SessionCommands::new(
        transport.clone(),
        SessionCommandTimings {
            initial_recovery_backoff: backoff,
            max_recovery_backoff: backoff,
            attachment_fetch_timeout: backoff,
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
        },
    );
    let (arrivals, mut arrived) = tokio::sync::mpsc::unbounded_channel();
    let reference = SessionReference::new(Outlook::Remote("desk".to_owned()), session_id);
    let subscribing =
        spawn_session_subscription(commands, reference.clone(), Arrivals::new(arrivals));

    tokio::time::sleep(std::time::Duration::from_secs(86_400)).await;
    assert_eq!(transport.asked(), 1, "nothing more is asked in a day");
    assert_eq!(transport.waited_for(), [Some(PeerCapability::SessionsRead)]);

    transport.say_allowed();
    assert!(matches!(
        arrived.recv().await,
        Some(Arrival::Connected { reference: connected, .. }) if connected == reference
    ));
    subscribing
        .await
        .expect("the task ends, its stream handed over");
}

/// What a Remote refuses for what this side may not do there is said as each
/// Client says it before asking; naming what this build does not know, or no
/// refusal at all, in the words it came with (ADR-0078).
#[test]
fn a_refusal_for_what_is_not_allowed_is_said_in_the_shared_words() {
    let desk = Outlook::Remote("desk".to_owned());
    let refused = |required: Option<PeerCapability>| {
        anyhow::Error::new(SessionError {
            required_capability: required,
            ..SessionError::new(
                SessionErrorCode::PeerCapabilityRequired,
                "Opening terminals is not allowed on that server.",
            )
        })
    };
    let operating = refused(Some(PeerCapability::SessionsOperate));
    let arrivals = arrivals();
    assert_eq!(
        arrivals.said(&desk, &operating),
        "Read-only access on desk — ask its owner to allow operating sessions"
    );
    assert_eq!(
        arrivals.said(&desk, &refused(None)),
        "Opening terminals is not allowed on that server."
    );
    assert_eq!(
        arrivals.said(
            &desk,
            &super::tests::refused(SessionErrorCode::SessionNotFound)
        ),
        "the server's own words"
    );

    // Paused as it was being asked, it says so.
    arrivals
        .refusals()
        .know_access(granting(PeerGrant::new([], PostureCeiling::Routine)));
    assert_eq!(
        arrivals.said(&desk, &operating),
        "Access to desk is paused. Its owner can resume it there."
    );
}

/// What each Remote allows where "desk" grants `grant`.
fn granting(grant: PeerGrant) -> KnownAccess {
    KnownAccess::of(&[shaman_protocol::Remote {
        edit_revision: Default::default(),
        capabilities: Some(grant.capabilities().to_vec()),
        posture_ceiling: Some(grant.posture_ceiling()),
        name: "desk".to_owned(),
        fingerprint: "desk-fp".to_owned(),
        ways: Vec::new(),
        status: RemoteStatus::Available,
        icon: None,
        identity: None,
        network_sharing: Default::default(),
    }])
}

/// A refusal for the Posture Ceiling is said as the Session's being above it
/// only of work on the Session held to be: one refused for work still under way
/// from before it was lowered, for a posture chosen, or of another Session is
/// said in the Server's own words, which alone tell which.
#[test]
fn a_refusal_for_the_posture_ceiling_is_said_by_the_posture_the_session_holds() {
    let desk = Outlook::Remote("desk".to_owned());
    let session = SessionReference::new(desk.clone(), SessionId::new());
    let other = SessionReference::new(desk.clone(), SessionId::new());
    let refused = anyhow::Error::new(SessionError::posture_ceiling_exceeded(
        PostureCeiling::Routine,
        "the server's own words",
    ))
    .context("Prompt admission");
    let claude = |permission_mode| ApprovalPosture::Claude { permission_mode };
    let arrivals = arrivals();
    let open_under = |posture| {
        arrivals.refusals().know_whereabouts(&Whereabouts {
            outlook: desk.clone(),
            session: Some(session.clone()),
            held_posture: Some(posture),
        });
    };

    open_under(claude(ClaudePermissionMode::BypassPermissions));
    assert_eq!(
        arrivals.said_of(&session, &refused),
        "This session's approval posture (Allow everything) exceeds your routine limit on desk. \
         Lower it to send prompts."
    );
    assert_eq!(arrivals.said_of(&other, &refused), "the server's own words");
    assert_eq!(arrivals.said(&desk, &refused), "the server's own words");
    open_under(claude(ClaudePermissionMode::AcceptEdits));
    assert_eq!(
        arrivals.said_of(&session, &refused),
        "the server's own words"
    );
}

/// However a refusal is wrapped, what says it and what offers no "Try again"
/// read it alike.
#[tokio::test]
async fn a_preparation_refused_for_what_is_not_allowed_is_forbidden_and_says_so() {
    let commands = SessionCommands::new(
        shaman_client::testing::Answering::new(|_| async {
            Ok(refusal(
                http::StatusCode::FORBIDDEN,
                &SessionError::capability_required(PeerCapability::SessionsOperate),
            ))
        }),
        SessionCommandTimings {
            initial_recovery_backoff: std::time::Duration::from_millis(1),
            max_recovery_backoff: std::time::Duration::from_millis(1),
            attachment_fetch_timeout: std::time::Duration::from_secs(5),
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
        },
    );
    let (sender, mut arrived) = tokio::sync::mpsc::unbounded_channel();
    spawn_checkout_preparation(
        commands,
        Outlook::Remote("desk".to_owned()),
        PreparationAttempt::from_count(1),
        shaman_protocol::PromptId::new(),
        PrepareCheckoutRequest {
            intended_session: None,
            id: Default::default(),
            source: ExecutionDirectory {
                path: "work".into(),
            },
            prompt: Default::default(),
            provider: ProviderId::new("claude"),
        },
        Arrivals::new(sender),
    );
    let Some(Arrival::Submission(SubmissionResult::CheckoutPreparationFailed { failure, .. })) =
        arrived.recv().await
    else {
        panic!("a refused preparation is a failure");
    };
    assert!(failure.forbidden);
    assert_eq!(
        failure.error,
        "Read-only access on desk — ask its owner to allow operating sessions"
    );
    let wrapped = anyhow::Error::new(SessionError::capability_required(
        PeerCapability::SessionsOperate,
    ))
    .context("once")
    .context("and again");
    assert!(peer_refusal(&wrapped).is_some());
}

/// An interrupt finding nothing left to stop raises no error, the work it
/// was asked to stop having ended, or the Move it would have let go having
/// applied; any other refusal still says why.
#[test]
fn an_interrupt_finding_nothing_left_to_stop_is_no_failure() {
    let session = SessionReference::new(Outlook::Local, SessionId::new());

    assert!(matches!(
        interrupt_result(
            &arrivals(),
            session.clone(),
            Err(refused(SessionErrorCode::NothingToInterrupt))
        ),
        SubmissionResult::OperationSucceeded
    ));
    assert!(matches!(
        interrupt_result(
            &arrivals(),
            session,
            Err(refused(SessionErrorCode::SessionNotFound))
        ),
        SubmissionResult::OperationFailed { .. }
    ));
}

#[test]
fn each_typed_refusal_of_a_compaction_is_explained_and_anything_else_said_as_it_came() {
    for (code, explained) in [
        (SessionErrorCode::WorkingSession, "still working"),
        (SessionErrorCode::PendingIntervention, "waiting on you"),
        (SessionErrorCode::SubagentSession, "A subagent's context"),
        (
            SessionErrorCode::CompactionUnsupported,
            "compacts only when it chooses to",
        ),
        (
            SessionErrorCode::CompactionInstructionsUnsupported,
            "takes no instructions",
        ),
    ] {
        let explanation = compaction_refusal(&refused(code));
        assert!(
            explanation.contains(explained),
            "{code:?} is explained: {explanation}"
        );
    }
    assert_eq!(
        compaction_refusal(&refused(SessionErrorCode::SessionNotFound)),
        "the server's own words"
    );
}

#[tokio::test]
async fn a_refused_upload_is_worded_as_the_server_refused_it_and_any_other_failure_plainly() {
    let refused = anyhow::Error::new(SessionError::new(
        SessionErrorCode::UnsupportedAttachment,
        "Only PNG, JPEG, GIF, and WebP images can be attached",
    ))
    .context("Attachment upload");
    assert_eq!(
        upload_failure_reason(&refused),
        "Only PNG, JPEG, GIF, and WebP images can be attached"
    );

    let unreachable = commands()
        .upload_attachment(vec![0_u8; 8])
        .await
        .expect_err("no Server answers an offline client");
    assert_eq!(
        upload_failure_reason(&unreachable),
        "Could not upload the image"
    );
}

#[tokio::test]
async fn a_listing_failure_uses_server_words_or_a_plain_account() {
    let refusal = refused(SessionErrorCode::Other);
    assert_eq!(
        session_listing_failure_reason(&refusal),
        "the server's own words"
    );
    assert_eq!(
        workspace_listing_failure_reason(&refusal),
        "the server's own words"
    );

    let unreachable_sessions = commands()
        .list_workspace_sessions(None)
        .await
        .expect_err("no Server answers an offline client");
    assert_eq!(
        session_listing_failure_reason(&unreachable_sessions),
        "Could not reach the server to load sessions"
    );

    let unreachable_workspaces = commands()
        .list_workspaces()
        .await
        .expect_err("no Server answers an offline client");
    assert_eq!(
        workspace_listing_failure_reason(&unreachable_workspaces),
        "Could not reach the server to load workspaces"
    );

    let decode_failure = anyhow::anyhow!("decode Session listing response");
    assert_eq!(
        session_listing_failure_reason(&decode_failure),
        "Could not load sessions"
    );
    assert_eq!(
        workspace_listing_failure_reason(&decode_failure),
        "Could not load workspaces"
    );
}

fn commands() -> SessionCommands {
    ManagedClient::offline().session_commands()
}

/// Whether `words` say the request could not be sent, and why beneath.
fn says_why_it_was_not_sent(words: &str) -> bool {
    words
        .split_once("error sending request for url (")
        .and_then(|(_, rest)| rest.split_once("): "))
        .is_some_and(|(_, cause)| !cause.is_empty())
}

/// A local Server that cannot be reached at all refused nothing: a metrics
/// read asked of it failed as one that could not be asked, with the cause
/// its transport gave, rather than in the words of a refusal.
#[tokio::test]
async fn a_metrics_read_that_reaches_no_server_failed_rather_than_was_refused() {
    let error = commands()
        .insights(&InsightsQuery {
            interval: UsageMetricsInterval {
                start: SessionTimestamp(0),
                end: SessionTimestamp(1),
            },
        })
        .await
        .expect_err("no Server answers an offline client");

    let MetricsReadRefusal::Failed(reason) = usage_metrics_refusal(&error) else {
        panic!("a read no Server answered was refused by none: {error:#}");
    };
    assert!(
        reason.starts_with("send Insights read command: "),
        "{reason}"
    );
    assert!(says_why_it_was_not_sent(&reason), "{reason}");
}

#[tokio::test]
async fn a_context_breakdown_that_reaches_no_server_says_why_it_failed() {
    let error = commands()
        .context_breakdown(SessionId::new())
        .await
        .expect_err("no Server answers an offline client");

    let ContextBreakdownRefusal::Failed(reason) = context_breakdown_refusal(&error) else {
        panic!("a read no Server answered is no unsupported Provider: {error:#}");
    };
    assert!(reason.starts_with("send Context Breakdown: "), "{reason}");
    assert!(says_why_it_was_not_sent(&reason), "{reason}");
}

#[test]
fn an_unavailable_context_breakdown_maps_to_unavailable_not_failed() {
    let error = anyhow::Error::new(shaman_protocol::SessionError::new(
        shaman_protocol::SessionErrorCode::ContextBreakdownUnavailable,
        "This session's provider is not running",
    ));
    assert_eq!(
        context_breakdown_refusal(&error),
        ContextBreakdownRefusal::Unavailable("This session's provider is not running".to_owned())
    );
}

#[tokio::test]
async fn a_compaction_that_reaches_no_server_is_said_as_it_came() {
    let error = commands()
        .compact_session(SessionId::new(), CompactSessionRequest::default())
        .await
        .expect_err("no Server answers an offline client");

    assert_eq!(compaction_refusal(&error), "send Session compaction");
}

#[test]
fn a_remote_session_failure_says_the_remote_failed_for_good() {
    let event = remote_failure_from_session_error(&SessionStreamError::remote(
        RemoteStatus::Revoked,
        "Remote revoked this pairing",
    ))
    .expect("a Remote's refusal of the Pairing fails its Outlook");

    assert!(matches!(
        event,
        shaman_client_model::events::ManagedEvent::RemoteFailed {
            status: RemoteStatus::Revoked,
            ref message,
        } if message == "Remote revoked this pairing"
    ));
}

/// A Client that turns an image's bytes into their length, fails on bytes
/// that are none, and panics, as a decoder may, on a lone zero byte.
struct Counting;

impl Client for Counting {
    type Request = ();
    type Answer = ();
    type DrawnAt = &'static str;
    type Drawable = usize;

    fn carry_out(&mut self, (): (), _: OwnRequestContext<'_, ()>) {}

    fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>) {
        done(ClipboardRead::Empty);
    }

    fn open_link(&mut self, _: &str) {}

    fn drawable(_: &&'static str, bytes: Vec<u8>) -> anyhow::Result<usize> {
        match bytes.as_slice() {
            [] => anyhow::bail!("no image"),
            [0] => panic!("the decoder fell over"),
            _ => Ok(bytes.len()),
        }
    }
}

/// The bytes fetched become what the Client draws, made by the Client, and
/// a fetch refused, bytes that are no image, or a Client that falls over
/// making it, a failure; whichever, the answer names the request that asked
/// and hands back what it was asked at, so the thumbnail awaited is answered.
#[tokio::test]
async fn fetched_bytes_become_what_the_client_draws_and_any_failure_still_answers() {
    let request = ThumbnailRequest::numbered(7);
    let id = AttachmentId::new("screenshot-hash");

    let made = thumbnail_answer::<Counting>(
        request,
        id.clone(),
        "at 10x20",
        Ok(("image/png".to_owned(), vec![1; 12])),
    )
    .await;
    assert_eq!(
        (made.request, made.attachment_id, made.at, made.drawable),
        (request, id.clone(), "at 10x20", Some(12))
    );

    for fetched in [
        Err(anyhow::anyhow!(
            "the fetched attachment is larger than an attachment may be"
        )),
        Ok(("image/png".to_owned(), Vec::new())),
        Ok(("image/png".to_owned(), vec![0])),
    ] {
        let failed = thumbnail_answer::<Counting>(request, id.clone(), "at 10x20", fetched).await;
        assert_eq!(
            (
                failed.request,
                failed.attachment_id,
                failed.at,
                failed.drawable
            ),
            (request, id.clone(), "at 10x20", None)
        );
    }
}

/// A thumbnail fetch the Client no longer awaits is stopped, and one it
/// still awaits runs on.
#[tokio::test]
async fn a_fetch_no_longer_awaited_is_stopped() {
    let (kept, awaited) = (ThumbnailRequest::numbered(1), ThumbnailRequest::numbered(2));
    let mut tasks = SessionTasks::default();
    let parked = || {
        let (held, dropped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _held = held;
            std::future::pending::<()>().await;
        });
        (task, dropped)
    };
    let (task, mut kept_dropped) = parked();
    tasks.fetch_thumbnail(kept, task);
    let (task, given_up) = parked();
    tasks.fetch_thumbnail(awaited, task);

    tasks.abort_unawaited_thumbnails(&HashSet::from([kept]));

    tokio::time::timeout(std::time::Duration::from_secs(5), given_up)
        .await
        .expect("the fetch given up is dropped")
        .expect_err("dropped before it was answered");
    tokio::task::yield_now().await;
    assert_eq!(
        kept_dropped.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty),
        "a fetch still awaited runs on"
    );
    assert_eq!(
        tasks.fetching_thumbnails.keys().collect::<Vec<_>>(),
        vec![&kept]
    );
}

/// A promotion the Server refuses says why on the composer line: a
/// compaction running in the client model's own words, and a refusal its
/// admission as a steer would give in the Server's, as a refused admission
/// is said. Asked through the operation the runtime runs for "Steer now",
/// against a Server answering with the refusal.
#[tokio::test]
async fn a_refused_promotion_says_why() {
    use shaman_client::testing::{Answering, refusal};
    let said = |code| async move {
        let commands = SessionCommands::new(
            Answering::new(move |_| async move {
                Ok(refusal(
                    http::StatusCode::CONFLICT,
                    &SessionError::new(
                        code,
                        "Claude does not support Skill Invocations for Steer Prompts; \
                                  queue this Prompt instead",
                    ),
                ))
            }),
            shaman_client::SessionCommandTimings {
                initial_recovery_backoff: std::time::Duration::from_millis(1),
                max_recovery_backoff: std::time::Duration::from_millis(1),
                attachment_fetch_timeout: std::time::Duration::from_secs(5),
                session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            },
        );
        let session_id = SessionId::new();
        let promoted = super::SessionOperation::PromotePrompt {
            session_id,
            prompt_id: shaman_protocol::PromptId::new(),
        }
        .run(
            commands,
            SessionReference::new(Outlook::Local, session_id),
            &arrivals(),
        )
        .await;
        match promoted {
            SubmissionResult::OperationFailed { error, .. } => error,
            _ => panic!("a refused promotion is a failure"),
        }
    };
    assert_eq!(
        said(SessionErrorCode::CompactionInProgress).await,
        "A compaction is running and takes no steer; the prompt stays queued"
    );
    assert!(
        said(SessionErrorCode::InvalidSkillInvocation)
            .await
            .contains("queue this Prompt instead")
    );
}

/// A queued Prompt a Remote refuses to steer with or take back, its Grant not
/// heard of yet, is answered with why in the words said before asking.
#[tokio::test]
async fn a_queued_prompt_a_remote_does_not_let_go_of_says_why() {
    use shaman_client::testing::{Answering, refusal};
    let session = SessionReference::new(Outlook::Remote("desk".to_owned()), SessionId::new());
    let (session_id, prompt_id) = (session.session_id, shaman_protocol::PromptId::new());
    for operation in [
        super::SessionOperation::PromotePrompt {
            session_id,
            prompt_id,
        },
        super::SessionOperation::CancelPrompt {
            session_id,
            prompt_id,
        },
    ] {
        let commands = SessionCommands::new(
            Answering::new(|_| async {
                Ok(refusal(
                    http::StatusCode::FORBIDDEN,
                    &SessionError::capability_required(PeerCapability::SessionsOperate),
                ))
            }),
            shaman_client::SessionCommandTimings {
                initial_recovery_backoff: std::time::Duration::from_millis(1),
                max_recovery_backoff: std::time::Duration::from_millis(1),
                attachment_fetch_timeout: std::time::Duration::from_secs(5),
                session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            },
        );
        let (SubmissionResult::OperationFailed { error, .. }
        | SubmissionResult::PromptCancelFailed { error, .. }) =
            operation.run(commands, session.clone(), &arrivals()).await
        else {
            panic!("a refusal is a failure");
        };
        assert_eq!(
            error,
            "Read-only access on desk — ask its owner to allow operating sessions"
        );
    }
}

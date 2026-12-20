//! The run over a client whose lifecycle a test feeds: exactly what it lands, when it attaches the window, when it ends
//! the start and why, and when it lets go of its client.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use shaman_client::SessionSubscription;
use shaman_client_runtime::{Reply, RuntimeTimings, Whereabouts};
use shaman_managed_client::{ManagedClientConfig, RecoveryStatus};
use shaman_protocol::{
    Health, LifecycleState, ServerIdentity, ServerShutdown, SettingsSnapshot, ShutdownReason,
};

use super::*;
use crate::testing::RELEASES;

/// What the run landed, as a test reads it.
#[derive(Debug, PartialEq)]
enum Landed {
    Running,
    /// A lifecycle event handed over, by what it was.
    Lifecycle(&'static str),
    /// A start or run that failed, for its cause, with what it kept of what was said of it.
    Failed(Cause, Option<String>),
    Stopped,
    AnotherRelease(shaman_managed_client::AnotherRelease),
}

use Landed::{Failed, Lifecycle, Running, Stopped};

fn answered() -> ManagedEvent {
    ManagedEvent::Connected(Health::new(
        ServerIdentity {
            instance_id: uuid::Uuid::nil(),
            pid: 1,
            protocol_version: shaman_protocol::PROTOCOL_VERSION,
            build_identity: "shaman-build-v1:test".to_owned(),
        },
        LifecycleState::Ready,
    ))
}

fn settings() -> ManagedEvent {
    ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())
}

fn manual_stop() -> ManagedEvent {
    ManagedEvent::ServerShutdown(ServerShutdown {
        instance_id: uuid::Uuid::nil(),
        reason: ShutdownReason::Manual,
    })
}

fn recovering() -> ManagedEvent {
    ManagedEvent::Recovering(RecoveryStatus {
        attempt: 1,
        retry_in: Duration::ZERO,
        unreachable: None,
    })
}

fn fatal() -> ManagedEvent {
    ManagedEvent::Fatal("server sent unknown event type 'future_event'".to_owned())
}

fn lifecycle_name(event: &ManagedEvent) -> &'static str {
    match event {
        ManagedEvent::Connected(_) => "answered",
        ManagedEvent::SettingsSnapshot(_) => "settings",
        ManagedEvent::Recovering(_) => "recovering",
        ManagedEvent::Fatal(_) => "fatal",
        _ => "other",
    }
}

/// How the client a test feeds goes on once it has said what it says.
#[derive(Clone, Copy, PartialEq)]
enum Then {
    /// It says nothing more, and holds on.
    Holds,
    /// Its stream ends.
    Ends,
    /// It holds on, but the open Session's stream sends what this build cannot read once the window has attached.
    SessionUnreadable,
}

/// What the run landed over a client that said `said` and then went on as `then` says, with an attach limit of a few
/// milliseconds, each event handed over answered as a window answers it; and whether the run ended, letting go of the
/// client, rather than holding it. Answers the runtime spawned on its own (the Server's Remotes, which this one cannot
/// list) are no news here and are left out.
fn ran(said: Vec<ManagedEvent>, then: Then) -> (Vec<Landed>, bool) {
    let state = tempfile::tempdir().unwrap();
    let client = ManagedClientConfig::new(state.path(), "issue-859-run").unwrap();
    let config = StartConfig::new(client, state.path().join("shaman"))
        .with_attach_limit(Duration::from_millis(30));
    let landed = Arc::new(Mutex::new(Vec::new()));
    let kept = landed.clone();
    let replier = Mutex::new(None::<Replier>);
    let session_feed = Arc::new(Mutex::new(None));
    let feeding = session_feed.clone();
    let land: Land = Arc::new(move |event| {
        let read = match event {
            StartEvent::Running(route) => {
                *replier.lock().unwrap() = Some(route);
                Some(Running)
            }
            StartEvent::Handed(handed) => {
                let read =
                    lifecycle_of(&handed.event).map(|event| Lifecycle(lifecycle_name(event)));
                let mut replier = replier.lock().unwrap();
                let replier = replier.as_mut().expect("the run began first");
                if let Some((ticket, _)) = replier.take(*handed, Whereabouts::default()) {
                    replier.send(Reply::answering(ticket, Whereabouts::default(), []));
                }
                if read == Some(Lifecycle("settings"))
                    && let Some(feed) = feeding.lock().unwrap().take()
                {
                    let feed: tokio::sync::mpsc::Sender<_> = feed;
                    feed.try_send(Err(SessionStreamError::unreadable_for_tests(
                        "Session event stream failed: unreadable",
                    )))
                    .unwrap();
                }
                read
            }
            StartEvent::Failed(failure) => Some(Failed(failure.cause, failure.error)),
            StartEvent::Stopped => Some(Stopped),
            StartEvent::AnotherRelease(release) => Some(Landed::AnotherRelease(release)),
            StartEvent::ServerLog(_)
            | StartEvent::ShellEnvironment(_)
            | StartEvent::RestartStage(_)
            | StartEvent::RestartFailed { .. } => None,
            StartEvent::Stage(_) => unreachable!("a run reports no stage"),
        };
        kept.lock().unwrap().extend(read);
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ended = runtime.block_on(async {
        let (feed, client) = ManagedClient::fed_by(said.len() + 1);
        for event in said {
            feed.send(event).await.unwrap();
        }
        let feed = (then != Then::Ends).then_some(feed);
        let mut runtime = Runtime::new(
            client,
            Desktop::default(),
            Whereabouts::default(),
            RuntimeTimings::default(),
        );
        if then == Then::SessionUnreadable {
            let (sender, subscription) = SessionSubscription::fed_by(1);
            runtime.adopt_for_tests(subscription);
            *session_feed.lock().unwrap() = Some(sender);
        }
        // A run that never ends follows its Server for good, holding its client; one that ends lets go of it.
        let ended = tokio::time::timeout(Duration::from_millis(300), drive(runtime, config, land))
            .await
            .is_ok();
        drop(feed);
        ended
    });
    let landed = std::mem::take(&mut *landed.lock().unwrap());
    (landed, ended)
}

#[test]
fn the_servers_first_answer_and_its_settings_pass_through_the_run_and_attach_the_window() {
    // The runtime does what it does as a Server answers only as it reads that answer: the start reads none itself.
    let (landed, let_go) = ran(vec![answered(), settings()], Then::Holds);
    assert_eq!(
        landed,
        [Running, Lifecycle("answered"), Lifecycle("settings")],
        "and nothing fails once attached, past the limit"
    );
    assert!(!let_go, "the client is held, for good");
}

#[test]
fn once_attached_a_server_replaced_by_one_of_the_same_release_is_followed_and_nothing_fails() {
    let said = vec![answered(), settings(), recovering(), answered(), settings()];
    let (landed, let_go) = ran(said, Then::Holds);
    assert_eq!(
        landed,
        [
            Running,
            Lifecycle("answered"),
            Lifecycle("settings"),
            Lifecycle("recovering"),
            Lifecycle("answered"),
            Lifecycle("settings"),
        ]
    );
    assert!(!let_go);
}

#[test]
fn a_server_lost_before_its_settings_is_followed_through_recovery_within_the_attach_limit() {
    // Recovery that comes to nothing within the limit fails the start, keeping none of the client's words, and lets
    // go of the client.
    let (landed, let_go) = ran(vec![answered(), recovering()], Then::Holds);
    assert_eq!(
        landed,
        [
            Running,
            Lifecycle("answered"),
            Lifecycle("recovering"),
            Failed(Cause::Lost, None)
        ]
    );
    assert!(let_go, "the client, and with it its recovery, is let go of");
    // Recovery that finds a Server, which answers afresh with its Settings, attaches.
    let said = vec![answered(), recovering(), answered(), settings()];
    let (landed, let_go) = ran(said, Then::Holds);
    assert_eq!(
        landed,
        [
            Running,
            Lifecycle("answered"),
            Lifecycle("recovering"),
            Lifecycle("answered"),
            Lifecycle("settings"),
        ]
    );
    assert!(!let_go);
}

#[test]
fn a_server_that_goes_quiet_before_its_settings_fails_the_start_at_the_attach_limit() {
    let (landed, let_go) = ran(vec![answered()], Then::Holds);
    assert_eq!(
        landed,
        [Running, Lifecycle("answered"), Failed(Cause::Lost, None)]
    );
    assert!(let_go);
}

#[test]
fn a_stream_that_fails_or_ends_before_the_settings_fails_the_start_as_lost_keeping_none_of_its_words()
 {
    for (said, then) in [
        (vec![answered(), fatal()], Then::Holds),
        (vec![answered()], Then::Ends),
    ] {
        let (landed, let_go) = ran(said, then);
        assert_eq!(
            landed,
            [Running, Lifecycle("answered"), Failed(Cause::Lost, None)]
        );
        assert!(let_go);
    }
}

#[test]
fn once_attached_a_stream_that_fails_is_the_models_and_one_that_ends_ends_the_run() {
    let (landed, let_go) = ran(vec![answered(), settings(), fatal()], Then::Holds);
    assert_eq!(
        landed,
        [
            Running,
            Lifecycle("answered"),
            Lifecycle("settings"),
            Lifecycle("fatal")
        ]
    );
    assert!(!let_go);
    let (landed, let_go) = ran(vec![answered(), settings()], Then::Ends);
    assert!(
        matches!(
            &landed[..],
            [
                Running,
                Lifecycle("answered"),
                Lifecycle("settings"),
                Failed(Cause::Ended, Some(_))
            ]
        ),
        "{landed:?}"
    );
    assert!(let_go);
}

#[test]
fn once_attached_a_session_stream_that_cannot_be_read_ends_the_run_saying_so() {
    let (landed, let_go) = ran(vec![answered(), settings()], Then::SessionUnreadable);
    assert!(
        matches!(
            &landed[..],
            [
                Running,
                Lifecycle("answered"),
                Lifecycle("settings"),
                Failed(Cause::SessionUnreadable, Some(error))
            ] if error.contains("unreadable")
        ),
        "{landed:?}"
    );
    assert!(let_go);
}

#[test]
fn a_manual_stop_ends_the_start_as_stopped_whenever_it_lands() {
    for (said, before) in [
        (
            vec![answered(), manual_stop()],
            vec![Running, Lifecycle("answered")],
        ),
        (
            vec![answered(), recovering(), manual_stop()],
            vec![Running, Lifecycle("answered"), Lifecycle("recovering")],
        ),
        (
            vec![answered(), settings(), manual_stop()],
            vec![Running, Lifecycle("answered"), Lifecycle("settings")],
        ),
        // The client recovering its Server finds the Channel stopped, and says so as the Server would have.
        (
            vec![answered(), settings(), recovering(), manual_stop()],
            vec![
                Running,
                Lifecycle("answered"),
                Lifecycle("settings"),
                Lifecycle("recovering"),
            ],
        ),
    ] {
        let (landed, let_go) = ran(said, Then::Holds);
        let mut expected = before;
        expected.push(Stopped);
        assert_eq!(landed, expected);
        assert!(let_go, "the client is let go of, and starts nothing");
    }
}

#[test]
fn a_server_of_another_release_ends_the_start_saying_which_whenever_it_lands() {
    for release in RELEASES {
        for (said, before) in [
            (
                vec![
                    answered(),
                    recovering(),
                    ManagedEvent::AnotherRelease(release),
                ],
                vec![Running, Lifecycle("answered"), Lifecycle("recovering")],
            ),
            (
                vec![
                    answered(),
                    settings(),
                    recovering(),
                    ManagedEvent::AnotherRelease(release),
                ],
                vec![
                    Running,
                    Lifecycle("answered"),
                    Lifecycle("settings"),
                    Lifecycle("recovering"),
                ],
            ),
        ] {
            let (landed, let_go) = ran(said, Then::Holds);
            let mut expected = before;
            expected.push(Landed::AnotherRelease(release));
            assert_eq!(landed, expected);
            assert!(let_go, "the client is let go of, and replaces nothing");
        }
    }
}

//! The run over a client whose lifecycle a test feeds: what it lands, when it attaches the window, when it ends the
//! start, and when it lets go of its client.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use shaman_client_runtime::{Reply, Whereabouts};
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
    /// Any other event handed over.
    Handed,
    Failed(Cause),
    Stopped,
    AnotherRelease(shaman_managed_client::AnotherRelease),
}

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

fn lifecycle_name(event: &ManagedEvent) -> &'static str {
    match event {
        ManagedEvent::Connected(_) => "answered",
        ManagedEvent::SettingsSnapshot(_) => "settings",
        ManagedEvent::Recovering(_) => "recovering",
        ManagedEvent::Fatal(_) => "fatal",
        _ => "other",
    }
}

/// What the run landed over a client that said `said` and then nothing more, with an attach limit of a few
/// milliseconds, each event handed over answered as a window answers it; and whether it let go of the client.
fn ran(said: Vec<ManagedEvent>) -> (Vec<Landed>, bool) {
    let state = tempfile::tempdir().unwrap();
    let client = ManagedClientConfig::new(state.path(), "issue-859-run").unwrap();
    let config = StartConfig::new(client, state.path().join("shaman"))
        .with_attach_limit(Duration::from_millis(30));
    let landed = Arc::new(Mutex::new(Vec::new()));
    let kept = landed.clone();
    let replier = Mutex::new(None::<Replier>);
    let land: Land = Arc::new(move |event| {
        let read = match event {
            StartEvent::Running(route) => {
                *replier.lock().unwrap() = Some(route);
                Landed::Running
            }
            StartEvent::Handed(handed) => {
                let read = match &handed.event {
                    Event::Runtime(RuntimeEvent::Lifecycle(event)) => {
                        Landed::Lifecycle(lifecycle_name(event))
                    }
                    _ => Landed::Handed,
                };
                let mut replier = replier.lock().unwrap();
                let replier = replier.as_mut().expect("the run began first");
                if let Some((ticket, _)) = replier.take(*handed, Whereabouts::default()) {
                    replier.send(Reply::answering(ticket, Whereabouts::default(), []));
                }
                read
            }
            StartEvent::Failed(failure) => Landed::Failed(failure.cause),
            StartEvent::Stopped => Landed::Stopped,
            StartEvent::AnotherRelease(release) => Landed::AnotherRelease(release),
            StartEvent::Stage(_) => unreachable!("a run reports no stage"),
        };
        kept.lock().unwrap().push(read);
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let let_go = runtime.block_on(async {
        let (feed, client) = ManagedClient::fed_by(said.len() + 1);
        for event in said {
            feed.send(event).await.unwrap();
        }
        // A run that never ends follows its Server for good, holding its client; one that ends lets go of it.
        let ended = tokio::time::timeout(Duration::from_millis(300), run(client, config, land))
            .await
            .is_ok();
        drop(feed);
        ended
    });
    let landed = std::mem::take(&mut *landed.lock().unwrap());
    // Answers the runtime spawned on its own (the Server's Remotes, which this one cannot list) are no news here.
    let landed = landed
        .into_iter()
        .filter(|landed| *landed != Landed::Handed)
        .collect();
    (landed, let_go)
}

#[test]
fn the_servers_first_answer_and_its_settings_pass_through_the_run_and_attach_the_window() {
    // The runtime does what it does as a Server answers only as it reads that answer: the start reads none itself.
    let (landed, let_go) = ran(vec![answered(), settings()]);
    assert_eq!(
        landed,
        [
            Landed::Running,
            Landed::Lifecycle("answered"),
            Landed::Lifecycle("settings")
        ],
        "and nothing fails once attached, past the limit"
    );
    assert!(!let_go, "the client is held, for good");
}

#[test]
fn a_server_lost_before_its_settings_is_followed_through_recovery_within_the_attach_limit() {
    // Recovery that comes to nothing within the limit fails the start, and lets go of the client.
    let (landed, let_go) = ran(vec![answered(), recovering()]);
    assert_eq!(
        landed.last(),
        Some(&Landed::Failed(Cause::Lost)),
        "{landed:?}"
    );
    assert!(let_go, "the client, and with it its recovery, is let go of");
    // Recovery that finds a Server, which answers afresh with its Settings, attaches.
    let (landed, let_go) = ran(vec![answered(), recovering(), answered(), settings()]);
    assert_eq!(
        landed.last(),
        Some(&Landed::Lifecycle("settings")),
        "{landed:?}"
    );
    assert!(!landed.contains(&Landed::Failed(Cause::Lost)), "{landed:?}");
    assert!(!let_go);
}

#[test]
fn a_server_that_goes_quiet_before_its_settings_fails_the_start_at_the_attach_limit() {
    let (landed, let_go) = ran(vec![answered()]);
    assert_eq!(
        landed.last(),
        Some(&Landed::Failed(Cause::Lost)),
        "{landed:?}"
    );
    assert!(let_go);
}

#[test]
fn a_stream_that_fails_before_the_settings_fails_the_start_and_after_them_is_the_models() {
    let fatal = || ManagedEvent::Fatal("server sent unknown event type 'future_event'".to_owned());
    let (landed, let_go) = ran(vec![answered(), fatal()]);
    assert_eq!(
        landed,
        [
            Landed::Running,
            Landed::Lifecycle("answered"),
            Landed::Failed(Cause::Lost)
        ]
    );
    assert!(let_go);
    let (landed, let_go) = ran(vec![answered(), settings(), fatal()]);
    assert_eq!(
        landed.last(),
        Some(&Landed::Lifecycle("fatal")),
        "{landed:?}"
    );
    assert!(!let_go);
}

#[test]
fn a_manual_stop_ends_the_start_as_stopped_whenever_it_lands() {
    for said in [
        vec![answered(), manual_stop()],
        vec![answered(), recovering(), manual_stop()],
        vec![answered(), settings(), manual_stop()],
        // The client recovering its Server finds the Channel stopped, and says so as the Server would have.
        vec![answered(), settings(), recovering(), manual_stop()],
    ] {
        let (landed, let_go) = ran(said);
        assert_eq!(landed.last(), Some(&Landed::Stopped), "{landed:?}");
        assert!(let_go, "the client is let go of, and starts nothing");
    }
}

#[test]
fn a_server_of_another_release_ends_the_start_saying_which_whenever_it_lands() {
    for release in RELEASES {
        for said in [
            vec![
                answered(),
                recovering(),
                ManagedEvent::AnotherRelease(release),
            ],
            vec![
                answered(),
                settings(),
                recovering(),
                ManagedEvent::AnotherRelease(release),
            ],
        ] {
            let (landed, let_go) = ran(said);
            assert_eq!(
                landed.last(),
                Some(&Landed::AnotherRelease(release)),
                "{landed:?}"
            );
            assert!(let_go, "the client is let go of, and replaces nothing");
        }
    }
}

//! How the Servers a Client reads stand, with no Server: lifecycle and
//! catalog events in, the standing and its readings out.

use shaman_protocol::{
    Outlook, ServerShutdown, SessionCatalogRevision, SessionCatalogSnapshot, SessionId,
    ShutdownReason, UnreachableReason, WorkspacePaths,
};

use super::{Connection, Lifecycle};
use crate::{
    another_release::AnotherRelease,
    events::ManagedEvent,
    fixtures::{health, recovering},
};

fn remote() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

#[test]
fn a_server_answering_as_another_instance_than_last_replaced_it() {
    let mut connection = Connection::default();
    let first = SessionId::new();

    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connected(health(first))),
        Lifecycle::Connected
    );
    assert_eq!(
        connection.identity().map(|identity| identity.instance_id),
        Some(first.as_uuid())
    );
    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connected(health(first))),
        Lifecycle::Connected
    );

    let second = SessionId::new();
    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connected(health(second))),
        Lifecycle::Replaced { asked: false }
    );
    assert_eq!(
        connection.identity().map(|identity| identity.instance_id),
        Some(second.as_uuid())
    );
}

/// A Client connecting afresh, as a desktop app's every start after a stop
/// does, forgets the Server it read from, but still judges the next to answer
/// against the instance it last heard: another one replaced it.
#[test]
fn connecting_afresh_still_judges_the_next_to_answer_against_the_last_heard() {
    let mut connection = Connection::default();
    let first = SessionId::new();
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connected(health(first)));

    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connecting),
        Lifecycle::Unmoved
    );
    assert!(connection.identity().is_none());
    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connected(health(first))),
        Lifecycle::Connected,
        "the same instance, answering a fresh connection"
    );

    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connecting);
    assert_eq!(
        connection.take_lifecycle(
            &Outlook::Local,
            &ManagedEvent::Connected(health(SessionId::new()))
        ),
        Lifecycle::Replaced { asked: false }
    );
}

#[test]
fn a_new_instance_asked_for_is_answered_by_the_next_to_answer_whichever_it_is() {
    let mut connection = Connection::default();
    let first = SessionId::new();
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connected(health(first)));

    connection.note_new_instance_asked();
    assert!(connection.new_instance_asked());
    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connected(health(first))),
        Lifecycle::Connected
    );
    assert!(!connection.new_instance_asked(), "spent all the same");

    connection.note_new_instance_asked();
    assert_eq!(
        connection.take_lifecycle(
            &Outlook::Local,
            &ManagedEvent::Connected(health(SessionId::new()))
        ),
        Lifecycle::Replaced { asked: true }
    );
}

#[test]
fn a_loss_is_held_through_its_grace_and_presented_once_it_is_served() {
    let mut connection = Connection::default();

    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));
    assert!(!connection.local_loss_presented());
    assert_eq!(
        connection
            .origins_awaiting_grace()
            .into_iter()
            .collect::<Vec<_>>(),
        [Outlook::Local]
    );

    connection.present_recovery(&Outlook::Local);
    assert!(connection.local_loss_presented());
    assert!(connection.origins_awaiting_grace().is_empty());

    // A later attempt of the same loss goes on being drawn and asks for no
    // second grace.
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(2)));
    assert_eq!(
        connection
            .presented_recovery(&Outlook::Local)
            .map(|status| status.attempt),
        Some(2)
    );
    assert!(connection.origins_awaiting_grace().is_empty());

    // Answering again takes the loss away silently.
    connection.take_lifecycle(
        &Outlook::Local,
        &ManagedEvent::Connected(health(SessionId::new())),
    );
    assert!(!connection.local_loss_presented());
    assert!(connection.recovery(&Outlook::Local).is_none());
}

#[test]
fn a_failed_recovery_attempt_records_its_error_across_retries_until_reattached() {
    let mut connection = Connection::default();

    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));
    assert_eq!(connection.local_recovery_error(), None);

    // An error arriving before the grace elapses stays withheld with the overlay
    // until the grace is served.
    connection.take_lifecycle(
        &Outlook::Local,
        &ManagedEvent::RecoveryAttemptFailed(crate::events::RecoveryFailure::Exited),
    );
    assert_eq!(connection.local_recovery_error(), None);

    connection.present_recovery(&Outlook::Local);
    assert_eq!(
        connection.local_recovery_error(),
        Some(crate::events::RecoveryFailure::Exited)
    );

    // Subsequent retries keep the last error until a newer failure replaces it.
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(2)));
    assert_eq!(
        connection.local_recovery_error(),
        Some(crate::events::RecoveryFailure::Exited)
    );
    connection.take_lifecycle(
        &Outlook::Local,
        &ManagedEvent::RecoveryAttemptFailed(crate::events::RecoveryFailure::TimedOut),
    );
    assert_eq!(
        connection.local_recovery_error(),
        Some(crate::events::RecoveryFailure::TimedOut)
    );

    // Answering clears the error with the recovery.
    connection.take_lifecycle(
        &Outlook::Local,
        &ManagedEvent::Connected(health(SessionId::new())),
    );
    assert_eq!(connection.local_recovery_error(), None);
}

#[test]
fn a_fatal_error_takes_the_loss_off_the_frame_and_a_served_grace_does_not_put_it_back() {
    let mut connection = Connection::default();
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));
    connection.present_recovery(&Outlook::Local);

    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Fatal("gone".to_owned())),
        Lifecycle::Unmoved
    );
    assert_eq!(connection.fatal_error(), Some("gone"));
    assert!(!connection.local_loss_presented());
    assert!(connection.recovery(&Outlook::Local).is_some());

    connection.present_recovery(&Outlook::Local);
    assert!(!connection.local_loss_presented());
}

#[test]
fn a_server_of_another_release_takes_the_loss_off_the_frame_and_holds_the_side_to_update() {
    let mut connection = Connection::default();
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));
    connection.present_recovery(&Outlook::Local);

    let older = ManagedEvent::AnotherRelease(AnotherRelease::ServerOlder);
    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &older),
        Lifecycle::Unmoved
    );
    assert_eq!(
        connection.another_release(),
        Some(AnotherRelease::ServerOlder)
    );
    assert!(!connection.local_loss_presented());

    connection.take_lifecycle(
        &Outlook::Local,
        &ManagedEvent::Connected(health(SessionId::new())),
    );
    assert_eq!(connection.another_release(), None);
}

#[test]
fn a_manual_stop_ends_the_loss_and_keeps_the_last_identity() {
    let mut connection = Connection::default();
    let instance = SessionId::new();
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connected(health(instance)));
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));

    let manual = ManagedEvent::ServerShutdown(ServerShutdown {
        instance_id: instance.as_uuid(),
        reason: ShutdownReason::Manual,
    });
    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &manual),
        Lifecycle::Unmoved
    );
    assert!(connection.manually_stopped());
    assert!(connection.recovery(&Outlook::Local).is_none());
    assert!(connection.identity().is_some());

    let replacement = ManagedEvent::ServerShutdown(ServerShutdown {
        instance_id: instance.as_uuid(),
        reason: ShutdownReason::Replacement,
    });
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));
    assert_eq!(
        connection.take_lifecycle(&Outlook::Local, &replacement),
        Lifecycle::Unmoved
    );
    assert!(!connection.manually_stopped());
    assert!(connection.recovery(&Outlook::Local).is_some());
}

#[test]
fn only_a_remote_recovering_is_unreachable_and_its_catalog_read_afresh_recovers_it() {
    let mut connection = Connection::default();
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));
    assert!(!connection.is_unreachable(&Outlook::Local));

    let mut status = recovering(1);
    status.unreachable = Some(UnreachableReason::RelayLoginNeeded {
        relay: "relay.example".to_owned(),
    });
    connection.take_origin_reachability(&remote(), &ManagedEvent::Recovering(status));
    assert!(connection.is_unreachable(&remote()));
    assert_eq!(
        connection.unreachable_reason(&remote()),
        Some(&UnreachableReason::RelayLoginNeeded {
            relay: "relay.example".to_owned()
        })
    );

    connection.take_origin_reachability(
        &remote(),
        &ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            workspace_paths: WorkspacePaths::default(),
            revision: SessionCatalogRevision(1),
            session_ids: Vec::new(),
            checkout_states: Vec::new(),
        }),
    );
    assert!(!connection.is_unreachable(&remote()));
    assert!(connection.unreachable_reason(&remote()).is_none());
    // The local Server's own loss is no business of a Remote's catalog.
    assert!(connection.recovery(&Outlook::Local).is_some());
}

#[test]
fn recovering_again_clears_a_manual_stop_and_a_fatal_error() {
    let mut connection = Connection::default();
    connection.take_lifecycle(
        &Outlook::Local,
        &ManagedEvent::ServerShutdown(ServerShutdown {
            instance_id: SessionId::new().as_uuid(),
            reason: ShutdownReason::Manual,
        }),
    );
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Fatal("gone".to_owned()));
    assert!(connection.manually_stopped());
    assert_eq!(connection.fatal_error(), Some("gone"));

    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));

    assert!(!connection.manually_stopped());
    assert!(connection.fatal_error().is_none());
    assert!(connection.recovery(&Outlook::Local).is_some());
}

#[test]
fn a_lifecycle_event_heard_from_a_remote_is_not_the_clients_own_servers_to_take() {
    let mut connection = Connection::default();
    let instance = SessionId::new();
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Connected(health(instance)));

    for event in [
        ManagedEvent::Recovering(recovering(1)),
        ManagedEvent::Connecting,
        ManagedEvent::Connected(health(SessionId::new())),
        ManagedEvent::RemoteRecovered,
        ManagedEvent::ServerShutdown(ServerShutdown {
            instance_id: instance.as_uuid(),
            reason: ShutdownReason::Manual,
        }),
    ] {
        assert_eq!(
            connection.take_lifecycle(&remote(), &event),
            Lifecycle::Unmoved
        );
    }

    assert!(!connection.local_loss_presented());
    assert!(connection.recovery(&Outlook::Local).is_none());
    assert!(connection.recovery(&remote()).is_none());
    assert!(!connection.manually_stopped());
    assert_eq!(
        connection.identity().map(|identity| identity.instance_id),
        Some(instance.as_uuid())
    );
}

#[test]
fn a_fatal_error_is_taken_from_the_clients_own_server_alone() {
    let mut connection = Connection::default();
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));
    connection.present_recovery(&Outlook::Local);

    connection.take_lifecycle(&remote(), &ManagedEvent::Fatal("elsewhere".to_owned()));
    assert!(connection.fatal_error().is_none());
    assert!(connection.local_loss_presented());

    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Fatal("gone".to_owned()));
    assert_eq!(connection.fatal_error(), Some("gone"));
    assert!(!connection.local_loss_presented());
}

#[test]
fn a_remote_answering_again_does_not_end_the_clients_own_servers_loss() {
    let mut connection = Connection::default();
    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::Recovering(recovering(1)));

    assert_eq!(
        connection.take_lifecycle(&remote(), &ManagedEvent::RemoteRecovered),
        Lifecycle::Unmoved
    );
    assert!(connection.recovery(&Outlook::Local).is_some());

    connection.take_lifecycle(&Outlook::Local, &ManagedEvent::RemoteRecovered);
    assert!(connection.recovery(&Outlook::Local).is_none());
}

#[test]
fn retry_state_presents_recovery_resets_on_failed_attempt_and_clears_on_recovery() {
    let mut connection = Connection::default();
    connection.take_origin_reachability(&remote(), &ManagedEvent::Recovering(recovering(1)));
    assert!(connection.presented_recovery(&remote()).is_none());
    assert!(!connection.is_retrying(&remote()));

    connection.begin_retry(&remote());
    assert!(connection.is_retrying(&remote()));
    assert!(connection.presented_recovery(&remote()).is_some());

    // A subsequent Recovering event means the retry attempt failed: returns to "Try again".
    connection.take_origin_reachability(&remote(), &ManagedEvent::Recovering(recovering(2)));
    assert!(!connection.is_retrying(&remote()));
    assert!(connection.presented_recovery(&remote()).is_some());

    // Answering clears recovery and retrying state altogether.
    connection.begin_retry(&remote());
    assert!(connection.is_retrying(&remote()));
    connection.take_origin_reachability(&remote(), &ManagedEvent::RemoteRecovered);
    assert!(!connection.is_retrying(&remote()));
    assert!(!connection.is_unreachable(&remote()));
}

#[test]
fn the_three_actionable_reasons_match_the_tuis_exact_sentences_and_login_command() {
    use super::{relay_login_command, unreachable_reason_actionable_in_full};
    use shaman_protocol::RelayAccount;

    let login = UnreachableReason::RelayLoginNeeded {
        relay: "relay.example".to_owned(),
    };
    assert_eq!(
        unreachable_reason_actionable_in_full(&login).as_deref(),
        Some(
            "Login needed at the relay at relay.example: it joins this server to nothing until \
             this server logs in there, so log in to try again"
        )
    );
    assert_eq!(
        relay_login_command("relay.example"),
        "shaman relay login relay.example"
    );

    let cap_one = UnreachableReason::RelayCapReached {
        relay: "relay.example".to_owned(),
        limit: 1,
    };
    assert_eq!(
        unreachable_reason_actionable_in_full(&cap_one).as_deref(),
        Some(
            "Your account has reached the relay's cap of 1 connection joined at once at \
             relay.example, so it joins no more until one ends; ask the relay's operator to raise \
             the cap if that is too few"
        )
    );

    let accounts = UnreachableReason::RelayDifferentAccounts {
        relay: "relay.example".to_owned(),
        account: Box::new(RelayAccount {
            provider: "github".to_owned(),
            username: "octocat".to_owned(),
        }),
    };
    assert_eq!(
        unreachable_reason_actionable_in_full(&accounts).as_deref(),
        Some(
            "Accounts differ at the relay at relay.example: this server is logged in there as \
             octocat (github) and the remote under another account, and a relay joins only \
             servers logged in under the same one, so log this server in there as the user the \
             remote is logged in as, or pair the two directly"
        )
    );

    assert_eq!(
        unreachable_reason_actionable_in_full(&UnreachableReason::Unknown),
        None
    );
}

#[test]
fn wsl_unreachable_reasons_render_brief_and_actionable_wording() {
    use super::{unreachable_reason_actionable_in_full, unreachable_reason_brief};
    use crate::events::RecoveryStatus;
    use std::time::Duration;

    let cases = [
        (
            UnreachableReason::WslDistroMissing {
                distro: "Ubuntu".to_owned(),
            },
            "WSL distro Ubuntu is missing",
            "WSL distro Ubuntu is no longer registered on this machine; remove this remote, or \
             set it up again if you recreated the distro",
        ),
        (
            UnreachableReason::WslServerStopped {
                distro: "Ubuntu".to_owned(),
            },
            "Shaman in Ubuntu is stopped",
            "Shaman inside WSL distro Ubuntu was stopped manually; try again to start it",
        ),
        (
            UnreachableReason::WslDistroStopped {
                distro: "Debian".to_owned(),
            },
            "WSL distro Debian is stopped",
            "WSL distro Debian is stopped; try again to wake it",
        ),
        (
            UnreachableReason::WslUnavailable {
                detail: "wsl.exe missing".to_owned(),
            },
            "WSL unavailable: wsl.exe missing",
            "WSL is unavailable on this machine: wsl.exe missing",
        ),
    ];
    for (reason, expected_brief, expected_full) in cases {
        let brief = unreachable_reason_brief(&reason);
        assert_eq!(brief, expected_brief);
        let full = unreachable_reason_actionable_in_full(&reason)
            .expect("WSL reasons carry actionable full wording");
        assert_eq!(full, expected_full);
        assert!(
            !full.contains("Remote") && !full.contains("Server"),
            "domain terms stay lowercase in user-facing copy: {full}"
        );

        let mut connection = Connection::default();
        let wsl_remote = Outlook::Remote("ubuntu".to_owned());
        connection.begin_recovery(
            wsl_remote.clone(),
            RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_secs(5),
                unreachable: Some(reason),
            },
        );
        let refusal = connection
            .unreachable_refusal(&wsl_remote)
            .expect("unreachable refusal present");
        assert!(
            refusal.contains(expected_brief),
            "refusal includes brief reason: {refusal}"
        );
    }
}

//! A Remote that stops answering while the Outlook is turned toward it.
//!
//! Losing a Remote is scoped to that Remote: everything the Client offers that
//! does not touch it stays as live as it ever was, and only the local Server's
//! own loss still stands the whole frame down.

use crate::tui_rendering::support::{
    PANDA, application_looking_at_studio, grace_elapses, navigable_session_snapshot,
    rendered_application_rows, rendered_application_rows_at, studio_stops_answering,
    studio_stops_answering_because, type_terminal_text,
};
use crossterm::event::KeyCode;
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        Outlook, Relay, RelayAccount, RelayListing, RelayLogin, RelayLoginOutcome, RelayState,
        SessionId, UnreachableReason,
    },
    tui::{Application, ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId},
};
use std::time::Duration;

fn studio() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

#[test]
fn a_remote_that_stops_answering_never_raises_the_whole_frame_modal() {
    let mut application = application_looking_at_studio();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), std::path::Path::new("."), 1),
        ))
        .expect("attach the remote session");
    type_terminal_text(&mut application, "unfinished thought");

    studio_stops_answering(&mut application, 3, Duration::from_secs(4));
    grace_elapses(&mut application, studio());

    let screen = rendered_application_rows(&application).join("\n");
    assert!(
        !screen.contains("Reconnecting to Shaman"),
        "only the local server's own loss stands the whole frame down: {screen}"
    );
    assert!(
        screen.contains("unfinished thought"),
        "the composer keeps what the reader wrote: {screen}"
    );
}

#[test]
fn revoked_pairing_banner_names_the_invite_source_even_with_an_earlier_relay_failure() {
    use shaman::protocol::{RemoteHealth, RemoteStatus};
    for reason in [None, Some(relay_login_needed())] {
        let mut application = application_looking_at_studio();
        studio_stops_answering_because(&mut application, 1, Duration::from_secs(4), reason);
        grace_elapses(&mut application, studio());
        application
            .handle_event(ApplicationEvent::RemoteProbed {
                name: "studio".into(),
                result: Ok(RemoteHealth {
                    protocol_version: None,
                    status: RemoteStatus::Revoked,
                    unreachable: None,
                    wrong_pin: false,
                    host: None,
                }),
            })
            .unwrap();
        let rows = rendered_application_rows_at(&application, 120, 20);
        let banner = rows
            .iter()
            .position(|row| row.contains("studio is unreachable"))
            .unwrap();
        assert!(rows[banner].contains("Pair again"), "{rows:?}");
        assert!(
            rows[banner - 1].contains("Pairing ended. Use a fresh invite from studio with /pair."),
            "{rows:?}"
        );
    }
}

#[test]
fn the_banner_names_the_remote_above_the_composer_and_leaves_when_it_answers() {
    let mut application = application_looking_at_studio();
    studio_stops_answering(&mut application, 3, Duration::from_secs(4));

    let before_grace = rendered_application_rows(&application).join("\n");
    assert!(
        !before_grace.contains("unreachable"),
        "a loss inside the grace period is not drawn at all: {before_grace}"
    );

    grace_elapses(&mut application, studio());
    let rows = rendered_application_rows_at(&application, 80, 15);
    let banner = rows
        .iter()
        .position(|row| row.contains("studio is unreachable"))
        .unwrap_or_else(|| panic!("draw the unreachable banner: {rows:?}"));
    assert!(
        rows[banner].contains("retrying in 4s (attempt 3)") && rows[banner].contains("Try again"),
        "the banner reports the schedule and offers a retry: {:?}",
        rows[banner]
    );
    let composer_top = rows
        .iter()
        .position(|row| row.contains('┌'))
        .expect("draw the composer");
    assert_eq!(
        banner + 1,
        composer_top,
        "the banner stands directly above the composer: {rows:?}"
    );

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take the remote answering again");
    let recovered = rendered_application_rows(&application).join("\n");
    assert!(
        !recovered.contains("is unreachable"),
        "reconnection is silent: the banner simply leaves: {recovered}"
    );
}

/// Why `studio` cannot be reached: the Relay it is reached through joins no
/// more connections at once for the Account.
fn relay_cap_reached() -> UnreachableReason {
    UnreachableReason::RelayCapReached {
        relay: "https://relay.company.example".to_owned(),
        limit: 256,
    }
}

/// `rows` as one run of prose, each trimmed of what frames it.
fn prose(rows: &[String]) -> String {
    rows.iter()
        .map(|row| row.trim().trim_matches('│').trim())
        .filter(|row| !row.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_remote_its_relay_joins_nothing_more_for_says_which_cap_and_what_to_do_until_it_answers() {
    let mut application = application_looking_at_studio();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), std::path::Path::new("."), 1),
        ))
        .expect("attach the remote session");
    studio_stops_answering_because(
        &mut application,
        3,
        Duration::from_secs(4),
        Some(relay_cap_reached()),
    );
    grace_elapses(&mut application, studio());

    for width in [80, 56] {
        let rows = rendered_application_rows_at(&application, width, 15);
        let banner = rows
            .iter()
            .position(|row| row.contains("studio is unreachable"))
            .unwrap_or_else(|| panic!("draw the unreachable banner: {rows:?}"));
        let composer_top = rows
            .iter()
            .position(|row| row.contains('┌'))
            .expect("draw the composer");
        assert_eq!(banner + 1, composer_top, "{rows:?}");
        let why = prose(&rows[..banner]);
        assert!(
            why.contains(
                "Your account has reached the relay's cap of 256 connections joined at once at \
                 https://relay.company.example"
            ) && why.contains("ask the relay's operator to raise the cap"),
            "the cap, its limit, the relay and what to do are said above the banner: {rows:?}"
        );
    }
    let rows = rendered_application_rows_at(&application, 80, 15);
    assert!(
        rows.iter()
            .any(|row| row
                .contains("studio is unreachable · retrying in 4s (attempt 3) · Try again")),
        "the banner itself reads as it does for any loss: {rows:?}"
    );

    // What the reader asks of the Remote meanwhile is refused naming the cap.
    type_terminal_text(&mut application, "words worth keeping");
    application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("refuse the prompt");
    let screen = prose(&rendered_application_rows_at(&application, 120, 15));
    assert!(
        screen.contains("Error: studio is unreachable · Relay cap reached: 256 joined connections"),
        "{screen}"
    );

    // A later loss for no reason the reader can act on says no more than
    // that, and the Remote answering again takes everything away.
    studio_stops_answering(&mut application, 4, Duration::from_secs(8));
    let rows = rendered_application_rows_at(&application, 80, 15);
    let banner = rows
        .iter()
        .position(|row| row.contains("studio is unreachable · retrying in 8s (attempt 4)"))
        .unwrap_or_else(|| panic!("draw the unreachable banner: {rows:?}"));
    assert!(!prose(&rows[..=banner]).contains("relay's cap"), "{rows:?}");
    studio_stops_answering_because(
        &mut application,
        5,
        Duration::from_secs(8),
        Some(relay_cap_reached()),
    );
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take the remote answering again");
    let recovered = rendered_application_rows_at(&application, 80, 15).join("\n");
    assert!(
        !recovered.contains("retrying in") && !recovered.contains("relay's cap"),
        "the banner and why it stood leave together: {recovered}"
    );
}

/// Why `studio` cannot be reached: the Relay it is reached through joins
/// this Server, logged in there as `octocat`, to nothing but a Server logged
/// in there under the same Account, and `studio`'s stands under another.
fn relay_accounts_differ() -> UnreachableReason {
    UnreachableReason::RelayDifferentAccounts {
        relay: "https://relay.company.example".to_owned(),
        account: Box::new(RelayAccount {
            provider: "github".to_owned(),
            username: "octocat".to_owned(),
        }),
    }
}

#[test]
fn a_remote_its_relay_joins_under_another_account_says_so_and_what_to_do_until_it_answers() {
    let mut application = application_looking_at_studio();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), std::path::Path::new("."), 1),
        ))
        .expect("attach the remote session");
    studio_stops_answering_because(
        &mut application,
        3,
        Duration::from_secs(4),
        Some(relay_accounts_differ()),
    );
    grace_elapses(&mut application, studio());

    // Why, and what to do, are said in full above the banner however narrow
    // the terminal, the Account this Server stands under among them.
    for width in [80, 48] {
        let rows = rendered_application_rows_at(&application, width, 15);
        let banner = rows
            .iter()
            .position(|row| row.contains("studio is unreachable"))
            .unwrap_or_else(|| panic!("draw the unreachable banner: {rows:?}"));
        let why = prose(&rows[..banner]);
        assert!(
            why.contains(
                "Accounts differ at the relay at https://relay.company.example: this server is \
                 logged in there as octocat (github) and the remote under another account, and a \
                 relay joins only servers logged in under the same one, so log this server in \
                 there as the user the remote is logged in as, or pair the two directly"
            ),
            "the relay, the account and what to do are said at {width} columns: {rows:?}"
        );
    }
    // Review the current account without starting another login.
    let rows = rendered_application_rows_at(&application, 96, 15);
    assert!(
        rows.iter().any(|row| row.contains("· Review relay")),
        "{rows:?}"
    );
    let ApplicationTransition::ListRelays(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::RemoteRetry,
        )))
        .expect("review the relay")
    else {
        panic!("open local relays")
    };
    let answer = application
        .handle_event(ApplicationEvent::RelaysListed {
            request,
            listing: RelayListing {
                instance: SERVER,
                revision: 1,
                relays: vec![company_relay(RelayState::LoggedIn)],
            },
        })
        .unwrap();
    assert_eq!(answer, ApplicationTransition::Continue);
    crate::tui_rendering::support::key(&mut application, KeyCode::Esc);

    // What the reader asks of the Remote meanwhile is refused saying so.
    type_terminal_text(&mut application, "words worth keeping");
    application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("refuse the prompt");
    let screen = prose(&rendered_application_rows_at(&application, 120, 15));
    assert!(
        screen.contains(
            "Error: studio is unreachable · Accounts differ at https://relay.company.example"
        ),
        "{screen}"
    );

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take the remote answering again");
    let recovered = rendered_application_rows_at(&application, 80, 15).join("\n");
    assert!(
        !recovered.contains("retrying in") && !recovered.contains("Accounts differ at the relay"),
        "the banner and why it stood leave together: {recovered}"
    );
}

#[test]
fn the_status_line_says_the_accounts_differ_at_the_relay_a_remote_is_unreachable_through() {
    let mut application = application_looking_at_studio();
    studio_stops_answering_because(
        &mut application,
        2,
        Duration::from_secs(7),
        Some(relay_accounts_differ()),
    );
    grace_elapses(&mut application, studio());
    let reported = rendered_application_rows_at(&application, 120, 15);
    let status = reported.last().expect("draw a status line");
    assert!(
        status.contains(
            "studio is unreachable · Accounts differ at https://relay.company.example (attempt 2, \
             retry in 7s)"
        ),
        "{status}"
    );
}

/// Why `studio` cannot be reached: the Relay it is reached through joins
/// nothing for this Server until it logs in there.
fn relay_login_needed() -> UnreachableReason {
    UnreachableReason::RelayLoginNeeded {
        relay: "https://relay.company.example".to_owned(),
    }
}

/// The Relay `studio` is reached through, as the Server pushes it.
fn company_relay(state: RelayState) -> Relay {
    Relay {
        address: "https://relay.company.example".to_owned(),
        state,
        unreachable: None,
        account: None,
        login: None,
        serve_through: false,
        login_needed_notice: None,
        pinned_in: None,
    }
}

/// The run of the Client's own Server the tests' listings come from.
const SERVER: uuid::Uuid = uuid::Uuid::from_u128(7);

fn push_relays(application: &mut Application, revision: u64, relays: Vec<Relay>) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Relays(
            RelayListing {
                instance: SERVER,
                revision,
                relays,
            },
        )))
        .expect("take the pushed relays");
}

#[test]
fn a_remote_out_of_reach_for_want_of_a_login_says_so_and_its_offer_leads_to_the_login() {
    let mut application = application_looking_at_studio();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), std::path::Path::new("."), 1),
        ))
        .expect("attach the remote session");
    studio_stops_answering_because(
        &mut application,
        3,
        Duration::from_secs(4),
        Some(relay_login_needed()),
    );
    grace_elapses(&mut application, studio());

    push_relays(
        &mut application,
        0,
        vec![company_relay(RelayState::LoginNeeded)],
    );
    // Unreachable like any other, its offer to try again saying a login is
    // needed, and why said in full above it however narrow the terminal.
    for width in [80, 56] {
        let rows = rendered_application_rows_at(&application, width, 15);
        let banner = rows
            .iter()
            .position(|row| row.contains("studio is unreachable"))
            .unwrap_or_else(|| panic!("draw the unreachable banner: {rows:?}"));
        let why = prose(&rows[..banner]);
        assert!(
            why.contains(
                "Login needed at the relay at https://relay.company.example: it joins this \
                 server to nothing until this server logs in there, so log in to try again"
            ),
            "{rows:?}"
        );
    }
    let rows = rendered_application_rows_at(&application, 100, 15);
    assert!(
        rows.iter().any(|row| row
            .contains("studio is unreachable · retrying in 4s (attempt 3) · Log in to reconnect")),
        "{rows:?}"
    );

    // The offer, by key, opens the Relay list and logs in there once it
    // lands, rather than trying again at once.
    let ApplicationTransition::ListRelays(listing) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::RemoteRetry,
        )))
        .expect("take the offer by key")
    else {
        panic!("the offer leads to the relay list, not a retry");
    };
    let transition = application
        .handle_event(ApplicationEvent::RelaysListed {
            request: listing,
            listing: RelayListing {
                instance: SERVER,
                revision: 1,
                relays: vec![company_relay(RelayState::LoginNeeded)],
            },
        })
        .expect("list the relays");
    let ApplicationTransition::BeginRelayLogin { address, .. } = transition else {
        panic!("the list logs in at the relay the remote waits on: {transition:?}");
    };
    assert_eq!(address, "https://relay.company.example");

    // And by pointer, the same.
    crate::tui_rendering::support::key(&mut application, KeyCode::Esc);
    let buffer = crate::tui_rendering::support::rendered_application_buffer(&application, 100, 15);
    let (column, row) =
        crate::tui_rendering::support::text_position(&buffer, "Log in to reconnect");
    let pressed = crate::tui_rendering::support::click_mouse(
        &mut application,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        },
    )
    .expect("take the offer by pointer");
    assert!(
        matches!(pressed, ApplicationTransition::ListRelays(_)),
        "{pressed:?}"
    );

    // Anything asked of the Remote meanwhile is refused saying so too.
    crate::tui_rendering::support::key(&mut application, KeyCode::Esc);
    type_terminal_text(&mut application, "words worth keeping");
    application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("refuse the prompt");
    let screen = prose(&rendered_application_rows_at(&application, 120, 15));
    assert!(
        screen.contains(
            "Error: studio is unreachable · login needed at https://relay.company.example"
        ),
        "{screen}"
    );
}

#[test]
fn the_status_line_says_a_login_is_needed_at_the_relay_a_remote_waits_on() {
    let mut application = application_looking_at_studio();
    studio_stops_answering_because(
        &mut application,
        2,
        Duration::from_secs(7),
        Some(relay_login_needed()),
    );
    grace_elapses(&mut application, studio());
    let reported = rendered_application_rows_at(&application, 140, 15);
    let status = reported.last().expect("draw a status line");
    assert!(
        status.contains(
            "studio is unreachable · login needed at https://relay.company.example (attempt 2, \
             retry in 7s)"
        ),
        "{status}"
    );
}

/// A login the offer led to, done, has the Remote tried again at once rather
/// than on its schedule, which may be seconds off yet.
#[test]
fn a_login_the_offer_led_to_has_the_remote_tried_again_at_once_once_done() {
    let mut application = application_looking_at_studio();
    studio_stops_answering_because(
        &mut application,
        5,
        Duration::from_secs(5),
        Some(relay_login_needed()),
    );
    let ApplicationTransition::ListRelays(listing) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::RemoteRetry,
        )))
        .expect("take the offer")
    else {
        panic!("the offer leads to the relay list");
    };
    let ApplicationTransition::BeginRelayLogin { request, .. } = application
        .handle_event(ApplicationEvent::RelaysListed {
            request: listing,
            listing: RelayListing {
                instance: SERVER,
                revision: 1,
                relays: vec![company_relay(RelayState::LoginNeeded)],
            },
        })
        .expect("list the relays")
    else {
        panic!("the list logs in at the relay");
    };
    let login = RelayLogin {
        attempt: uuid::Uuid::from_u128(1),
        instructions: Some(shaman_protocol::RelayLoginInstructions {
            verification_uri: "https://github.com/login/device".to_owned(),
            user_code: "WDJB-MJHT".to_owned(),
        }),
        outcome: RelayLoginOutcome::Pending,
    };
    let ApplicationTransition::FollowRelayLogins(follows) = application
        .handle_event(ApplicationEvent::RelayLoginBegun {
            request,
            login: login.clone(),
        })
        .expect("take the begun login")
    else {
        panic!("the login is followed");
    };
    assert!(
        application.take_relay_retries().is_empty(),
        "nothing is tried again while the login is under way"
    );

    let settled = application
        .handle_event(ApplicationEvent::RelayLoginSettled {
            request: follows[0].request,
            login: RelayLogin {
                outcome: RelayLoginOutcome::Done {
                    account: RelayAccount {
                        provider: "github".to_owned(),
                        username: "octocat".to_owned(),
                    },
                },
                ..login
            },
        })
        .expect("take the login done");
    // The Client hears the Login stands again as the Relays, asked for
    // afresh, are listed — or as they are pushed, whichever comes first.
    let ApplicationTransition::ListRelays(refresh) = settled else {
        panic!("a login ended asks for the relays afresh: {settled:?}");
    };
    application
        .handle_event(ApplicationEvent::RelaysListed {
            request: refresh,
            listing: RelayListing {
                instance: SERVER,
                revision: 2,
                relays: vec![company_relay(RelayState::LoggedIn)],
            },
        })
        .expect("list the relays");
    let retries = application.take_relay_retries();
    let [ApplicationTransition::RetryCatalogOrigin(retry)] = retries.as_slice() else {
        panic!("the remote waiting on the relay is tried again at once: {retries:?}");
    };
    assert_eq!(retry.outlook(), &studio());
    assert!(application.take_relay_retries().is_empty(), "and once only");
}

#[test]
fn once_its_relay_is_logged_in_at_again_the_remote_offers_to_try_again() {
    let mut application = application_looking_at_studio();
    push_relays(
        &mut application,
        1,
        vec![company_relay(RelayState::LoginNeeded)],
    );
    studio_stops_answering_because(
        &mut application,
        3,
        Duration::from_secs(4),
        Some(relay_login_needed()),
    );
    grace_elapses(&mut application, studio());
    assert!(
        rendered_application_rows_at(&application, 100, 15)
            .iter()
            .any(|row| row.contains("Log in to reconnect"))
    );

    // Logged in at again — from this Client or any Server of the Account —
    // the Relay is no longer why, though the Remote has yet to be tried.
    push_relays(
        &mut application,
        2,
        vec![company_relay(RelayState::LoggedIn)],
    );
    let rows = rendered_application_rows_at(&application, 100, 15);
    let banner = rows
        .iter()
        .position(|row| row.contains("studio is unreachable"))
        .unwrap_or_else(|| panic!("draw the unreachable banner: {rows:?}"));
    assert!(
        rows[banner].contains("· Try again") && !rows[banner].contains("Log in"),
        "{rows:?}"
    );
    assert!(!prose(&rows).contains("Login needed"), "{rows:?}");
    let ApplicationTransition::RetryCatalogOrigin(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::RemoteRetry,
        )))
        .expect("try the remote again")
    else {
        panic!("with the login standing again, the offer tries the remote again at once");
    };
    assert_eq!(request.outlook(), &studio());
}

#[test]
fn unreachable_relay_routes_retry_to_review_without_requesting_new_credentials() {
    let mut app = application_looking_at_studio();
    push_relays(&mut app, 1, vec![company_relay(RelayState::Unreachable)]);
    studio_stops_answering_because(
        &mut app,
        1,
        Duration::from_secs(5),
        Some(relay_login_needed()),
    );
    grace_elapses(&mut app, studio());
    let screen = prose(&rendered_application_rows_at(&app, 110, 15));
    assert!(
        screen.contains("Review relay") && !screen.contains("Log in to reconnect"),
        "{screen}"
    );
    let ApplicationTransition::ListRelays(request) = app
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::RemoteRetry,
        )))
        .unwrap()
    else {
        panic!("review the unreachable relay")
    };
    let answer = app
        .handle_event(ApplicationEvent::RelaysListed {
            request,
            listing: RelayListing {
                instance: SERVER,
                revision: 2,
                relays: vec![company_relay(RelayState::Unreachable)],
            },
        })
        .unwrap();
    assert_eq!(answer, ApplicationTransition::Continue);
}

#[test]
fn a_relay_the_server_holds_no_entry_for_is_offered_to_be_added_and_logged_in_at() {
    let mut application = application_looking_at_studio();
    studio_stops_answering_because(
        &mut application,
        1,
        Duration::from_secs(5),
        Some(relay_login_needed()),
    );
    push_relays(&mut application, 1, Vec::new());
    grace_elapses(&mut application, studio());
    let screen = prose(&rendered_application_rows_at(&application, 140, 24));
    assert!(screen.contains("Review and add relay"), "{screen}");
    let ApplicationTransition::ListRelays(listing) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::RemoteRetry,
        )))
        .expect("take the offer")
    else {
        panic!("the offer leads to the relay list");
    };
    application
        .handle_event(ApplicationEvent::RelaysListed {
            request: listing,
            listing: RelayListing {
                instance: SERVER,
                revision: 1,
                relays: Vec::new(),
            },
        })
        .expect("list the relays");
    let screen = rendered_application_rows(&application).join("\n");
    assert!(
        screen.contains("Add a relay") && screen.contains("> https://relay.company.example"),
        "the relay is ready to be added, its address typed in: {screen}"
    );
    let added = crate::tui_rendering::support::key(&mut application, KeyCode::Enter);
    assert!(
        matches!(
            &added,
            ApplicationTransition::AddRelay { address, .. }
                if address == "https://relay.company.example"
        ),
        "{added:?}"
    );
}

#[test]
fn the_status_line_names_the_cap_a_remote_is_unreachable_for() {
    let mut application = application_looking_at_studio();
    studio_stops_answering_because(
        &mut application,
        2,
        Duration::from_secs(7),
        Some(relay_cap_reached()),
    );
    grace_elapses(&mut application, studio());
    let reported = rendered_application_rows_at(&application, 120, 15);
    let status = reported.last().expect("draw a status line");
    assert!(
        status.contains(
            "studio is unreachable · Relay cap reached: 256 joined connections (attempt 2, \
             retry in 7s)"
        ),
        "the status line names the cap before the schedule: {status}"
    );
}

#[test]
fn a_prompt_to_an_unreachable_origin_is_refused_in_view_and_keeps_its_draft() {
    let mut application = application_looking_at_studio();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), std::path::Path::new("."), 1),
        ))
        .expect("attach the remote session");
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    type_terminal_text(&mut application, "words worth keeping");

    // Inside the grace period, before anything is drawn about the loss.
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
            .expect("refuse the prompt"),
        ApplicationTransition::Continue,
        "a prompt bound for an unreachable origin never leaves"
    );
    let screen = rendered_application_rows(&application).join("\n");
    assert!(
        screen.contains("studio") && screen.contains("unreachable"),
        "the refusal names the remote where the reader can see it: {screen}"
    );
    assert!(
        screen.contains("words worth keeping"),
        "the draft stays in the composer: {screen}"
    );
}

#[test]
fn the_client_stays_live_around_an_unreachable_remote() {
    let mut application = application_looking_at_studio();
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    grace_elapses(&mut application, studio());

    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SidebarToggle,
        )))
        .expect("the sidebar stays live");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SettingsOpen,
        )))
        .expect("Settings stays live");
    let settings = rendered_application_rows(&application).join("\n");
    assert!(
        settings.contains("Settings"),
        "the settings panel opens over an unreachable remote: {settings}"
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SettingsClose,
        )))
        .expect("close settings");

    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::ApplicationExit,
            )))
            .expect("exit stays live"),
        ApplicationTransition::Exit,
    );
}

#[test]
fn exit_passes_even_under_the_local_servers_own_modal() {
    let mut application = shaman::tui::Application::default();
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_secs(1),
                unreachable: None,
            },
        )))
        .expect("lose the local server");
    grace_elapses(&mut application, Outlook::Local);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Reconnecting to Shaman"),
        "the local server's own loss still stands the whole frame down"
    );

    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::ApplicationExit,
            )))
            .expect("exit under the modal"),
        ApplicationTransition::Exit,
    );
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::ClearOrExit))
            .expect("clear-or-exit under the modal"),
        ApplicationTransition::Exit,
    );
}

#[test]
fn turning_the_outlook_away_from_an_unreachable_remote_still_works() {
    let mut application = application_looking_at_studio();
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    grace_elapses(&mut application, studio());

    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ConnectOpen,
        )))
        .expect("open the Connect picker");
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![
            shaman::protocol::Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "studio-fingerprint".to_owned(),
                ways: vec![shaman::protocol::Way::Direct(
                    "10.0.0.8:7777".parse().expect("parse the address"),
                )],
                status: shaman::protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
        ]))
        .expect("list the paired remotes");
    let picker = rendered_application_rows(&application).join("\n");
    assert!(
        picker.contains("studio"),
        "the Connect picker is drawn over an unreachable remote: {picker}"
    );
    crate::tui_rendering::support::key(&mut application, KeyCode::Up);
    let transition = crate::tui_rendering::support::key(&mut application, KeyCode::Enter);
    assert!(
        matches!(transition, ApplicationTransition::TurnOutlook { .. }),
        "turning the outlook back to Local is the reader's own to do: {transition:?}"
    );
}

#[test]
fn the_banners_try_again_invokes_the_command_the_sidebar_row_invokes() {
    let mut application = application_looking_at_studio();
    studio_stops_answering(&mut application, 2, Duration::from_secs(3));
    grace_elapses(&mut application, studio());

    // A key naming no Remote means the one the Outlook is turned toward.
    let ApplicationTransition::RetryCatalogOrigin(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::RemoteRetry,
        )))
        .expect("retry by key")
    else {
        panic!("a retry restarts the remote's catalog stream and asks it afresh");
    };
    assert_eq!(request.outlook(), &studio());

    studio_stops_answering(&mut application, 3, Duration::from_secs(3));
    grace_elapses(&mut application, studio());
    let buffer = crate::tui_rendering::support::rendered_application_buffer(&application, 80, 15);
    let (column, row) = crate::tui_rendering::support::text_position(&buffer, "Try again");
    let ApplicationTransition::RetryCatalogOrigin(clicked) =
        crate::tui_rendering::support::click_mouse(
            &mut application,
            crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column,
                row,
                modifiers: crossterm::event::KeyModifiers::NONE,
            },
        )
        .expect("retry by pointer")
    else {
        panic!("a press on the banner's affordance retries the same remote");
    };
    assert_eq!(clicked.outlook(), &studio());
}

#[test]
fn an_unreachable_remote_is_marked_and_dimmed_outside_everywhere() {
    let mut application = application_looking_at_studio();
    let ApplicationTransition::ListSessions(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SidebarToggle,
        )))
        .expect("reveal the sidebar")
    else {
        panic!("revealing the sidebar asks its origin for sessions");
    };
    assert_eq!(
        request.scope(),
        &shaman::tui::SessionListScope::AllWorkspaces,
        "the sidebar opens on a scope narrower than Everywhere"
    );
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: vec![listed("Studio work")],
        })
        .expect("hydrate the sidebar");

    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    let buffer = crate::tui_rendering::support::rendered_application_buffer(&application, 120, 20);
    let rows = crate::tui_rendering::support::buffer_rows(&buffer);
    assert!(
        rows.iter().any(|row| row.contains("studio [unreachable]")),
        "the unreachable row stands in every scope, not only Everywhere: {rows:?}"
    );
    let work = crate::tui_rendering::support::text_position(&buffer, "Studio work");
    assert_eq!(
        buffer.cell(work).expect("draw the Studio row").fg,
        PANDA.muted,
        "the remote's cached rows are dimmed in every scope"
    );
}

#[test]
fn the_sidebar_still_walks_and_reads_while_its_remote_is_unreachable() {
    let mut application = application_looking_at_studio();
    let ApplicationTransition::ListSessions(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SidebarToggle,
        )))
        .expect("reveal the sidebar")
    else {
        panic!("revealing the sidebar asks its origin for sessions");
    };
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: vec![listed("Studio work")],
        })
        .expect("hydrate the sidebar");
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    grace_elapses(&mut application, studio());

    crate::tui_rendering::support::key(&mut application, KeyCode::Down);
    crate::tui_rendering::support::key(&mut application, KeyCode::Down);
    let opened = crate::tui_rendering::support::key(&mut application, KeyCode::Enter);
    assert!(
        matches!(
            opened,
            ApplicationTransition::ViewSession(_) | ApplicationTransition::ViewAndAttachSession(_)
        ),
        "a session of an unreachable remote may still be opened and read: {opened:?}"
    );
}

#[test]
fn local_work_is_untouched_while_a_remote_is_unreachable() {
    let mut application = application_looking_at_studio();
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    grace_elapses(&mut application, studio());

    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ConnectOpen,
        )))
        .expect("open the Connect picker");
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![
            shaman::protocol::Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "studio-fingerprint".to_owned(),
                ways: vec![shaman::protocol::Way::Direct(
                    "10.0.0.8:7777".parse().expect("parse the address"),
                )],
                status: shaman::protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
        ]))
        .expect("list the paired remotes");
    crate::tui_rendering::support::key(&mut application, KeyCode::Up);
    crate::tui_rendering::support::key(&mut application, KeyCode::Enter);

    type_terminal_text(&mut application, "local work begins");
    let begun = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit on the local landing");
    assert_ne!(
        begun,
        ApplicationTransition::Continue,
        "a remote that stopped answering blocks nothing on another server"
    );
}

#[test]
fn an_intervention_waits_out_of_sight_until_its_remote_answers() {
    let workspace = crate::tui_rendering::support::workspace_dir();
    let mut application = application_looking_at_studio();
    let (_, mut snapshot, turn_id) =
        crate::tui_rendering::support::enter_active_session(&mut application, workspace.path());
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));

    pend_an_approval(&mut snapshot, turn_id);
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::snapshot(snapshot.clone()),
        ))
        .expect("deliver the session snapshot");

    let held = rendered_application_rows(&application).join("\n");
    assert!(
        !held.contains("Approval · Choose decision"),
        "an intervention whose origin cannot be reached waits out of sight: {held}"
    );

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take the remote answering again");
    let presented = rendered_application_rows(&application).join("\n");
    assert!(
        presented.contains("Approval · Choose decision"),
        "the intervention presents itself as soon as the remote answers: {presented}"
    );
}

#[test]
fn the_outlook_stays_turned_toward_a_remote_that_merely_stops_answering() {
    let mut application = application_looking_at_studio();
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    grace_elapses(&mut application, studio());

    let landing = rendered_application_rows(&application).join("\n");
    assert!(
        landing.contains("studio · ."),
        "a remote that becomes unreachable does not turn the outlook: {landing}"
    );
}

fn listed(title: &str) -> shaman::protocol::SessionListItem {
    crate::tui_rendering::support::listed_session(
        SessionId::new(),
        title,
        &crate::tui_rendering::support::named_workspace_path("studio"),
        1,
        1,
    )
}

#[test]
fn what_reaches_into_an_unreachable_sessions_turn_is_refused_too() {
    for command in [
        CommandId::RequestInterrupt,
        CommandId::ConfirmInterrupt,
        CommandId::PromoteSelectedPrompt,
        CommandId::CancelSelectedPrompt,
    ] {
        let workspace = crate::tui_rendering::support::workspace_dir();
        let mut application = application_looking_at_studio();
        crate::tui_rendering::support::enter_active_session(&mut application, workspace.path());
        studio_stops_answering(&mut application, 1, Duration::from_secs(5));

        assert_eq!(
            application
                .handle_event(ApplicationEvent::Command(command.clone()))
                .expect("refuse work bound for the session's own server"),
            ApplicationTransition::Continue,
            "{command:?} is asked of the session's server"
        );
        let screen = rendered_application_rows(&application).join("\n");
        assert!(
            screen.contains("studio is unreachable"),
            "{command:?} is refused where the reader can see it: {screen}"
        );
    }
}

#[test]
fn a_held_intervention_does_not_advertise_a_key_that_would_be_refused() {
    let workspace = crate::tui_rendering::support::workspace_dir();
    let mut application = application_looking_at_studio();
    let (_, mut snapshot, turn_id) =
        crate::tui_rendering::support::enter_active_session(&mut application, workspace.path());
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    pend_an_approval(&mut snapshot, turn_id);
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::snapshot(snapshot.clone()),
        ))
        .expect("deliver the session snapshot");

    let held = rendered_application_rows(&application).join("\n");
    assert!(
        !held.contains("Ctrl+Y decide"),
        "an intervention waiting out of sight names no key to answer it: {held}"
    );

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take the remote answering again");
    // The panel presents itself rather than leaving a notice standing, which
    // is the whole of what the notice was offering.
    let answered = rendered_application_rows(&application).join("\n");
    assert!(
        answered.contains("Approval · Choose decision"),
        "the intervention presents itself once the remote answers: {answered}"
    );
}

#[test]
fn the_banners_retry_works_with_the_sidebar_narrowed_away_from_the_remote() {
    let mut application = application_looking_at_studio();
    // No Sidebar has been revealed and no listing asked for, so the column
    // holds nothing at all about this Remote.
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    grace_elapses(&mut application, studio());

    let ApplicationTransition::RetryCatalogOrigin(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::RemoteRetry,
        )))
        .expect("retry the remote the outlook is turned toward")
    else {
        panic!("the banner's retry does not depend on the sidebar listing the remote");
    };
    assert_eq!(request.outlook(), &studio());

    // A Remote that is answering has nothing to retry.
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take the remote answering again");
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::RemoteRetry,
            )))
            .expect("nothing to retry"),
        ApplicationTransition::Continue,
    );
}

#[test]
fn the_status_line_says_nothing_until_the_grace_runs_out() {
    let mut application = application_looking_at_studio();
    studio_stops_answering(&mut application, 2, Duration::from_secs(7));

    let inside_grace = rendered_application_rows(&application).join("\n");
    assert!(
        !inside_grace.contains("unreachable"),
        "a loss inside its grace is reported nowhere, the status line least of all: {inside_grace}"
    );

    grace_elapses(&mut application, studio());
    let reported = rendered_application_rows_at(&application, 80, 15);
    let status = reported.last().expect("draw a status line");
    assert!(
        status.contains("studio is unreachable (attempt 2, retry in 7s)"),
        "the status line names the remote and its schedule: {status}"
    );
}

fn pend_an_approval(
    snapshot: &mut shaman::protocol::SessionSnapshot,
    turn_id: shaman::protocol::TurnId,
) {
    let activity = crate::tui_rendering::support::approval_activity(
        turn_id,
        shaman::protocol::ApprovalSubject::Network {
            host_or_url: "https://api.example.test/v1".to_owned(),
        },
        None,
        shaman::protocol::ApprovalOutcome::Pending,
        None,
    );
    let shaman::protocol::Activity::Approval { approval, .. } = &activity else {
        unreachable!("an approval activity carries an approval")
    };
    snapshot.pending_approvals.push(approval.id);
    snapshot.pending_approvals_revision = snapshot.revision;
    crate::tui_rendering::support::add_activity(snapshot, activity.clone());
}

#[test]
fn a_fatal_error_that_lowers_the_modal_is_not_overruled_by_a_later_grace() {
    let mut application = application_looking_at_studio();
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_secs(1),
                unreachable: None,
            },
        )))
        .expect("lose the local server");
    grace_elapses(&mut application, Outlook::Local);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Reconnecting to Shaman"),
        "the local server's own loss stands the whole frame down"
    );

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::Fatal("the connection cannot be made".to_owned()),
        })
        .expect("take the fatal error");
    let failed = rendered_application_rows(&application).join("\n");
    assert!(
        !failed.contains("Reconnecting to Shaman"),
        "a fatal error takes the modal down: {failed}"
    );

    // The recovery goes on retrying beneath it. A grace coming due again must
    // not put the modal back over what the reader is being told.
    grace_elapses(&mut application, Outlook::Local);
    let still_failed = rendered_application_rows(&application).join("\n");
    assert!(
        !still_failed.contains("Reconnecting to Shaman"),
        "a grace already served cannot raise the modal over a fatal error: {still_failed}"
    );
    assert!(
        still_failed.contains("the connection cannot be made"),
        "the reader goes on being told what actually happened: {still_failed}"
    );
}

#[test]
fn a_remote_whose_pairing_ends_stops_being_merely_unreachable() {
    let mut application = shaman::tui::Application::default();
    // The Outlook is Local throughout; studio is reached only as a background
    // Origin, the way Everywhere keeps it.
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteFailed {
                status: shaman::protocol::RemoteStatus::Revoked,
                message: "the pairing was ended".to_owned(),
            },
        })
        .expect("take the ended pairing");

    // Pairing afresh and turning toward it must find a Remote like any other,
    // not one this Client is still holding a lost connection for.
    turn_toward_studio(&mut application);
    assert_ne!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::ModelList,
            )))
            .expect("ask the re-paired remote for its models"),
        ApplicationTransition::Continue,
        "a remote whose pairing ended is not left standing as unreachable"
    );
}

#[test]
fn an_open_panel_leaves_the_frame_when_its_origin_stops_answering() {
    let workspace = crate::tui_rendering::support::workspace_dir();
    let mut application = application_looking_at_studio();
    let (_, mut snapshot, turn_id) =
        crate::tui_rendering::support::enter_active_session(&mut application, workspace.path());
    pend_an_approval(&mut snapshot, turn_id);
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::snapshot(snapshot.clone()),
        ))
        .expect("deliver the session snapshot");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Approval · Choose decision"),
        "the panel presents itself while the remote is answering"
    );

    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    let held = rendered_application_rows(&application).join("\n");
    assert!(
        !held.contains("Approval · Choose decision"),
        "a panel no key reaches and no decision leaves does not stand: {held}"
    );

    // The keys the panel would have taken belong to the composer again, and
    // nothing is typed under a panel that is no longer there.
    type_terminal_text(&mut application, "back in the composer");
    let composing = rendered_application_rows(&application).join("\n");
    assert!(composing.contains("back in the composer"), "{composing}");
    assert!(
        !composing.contains("Approval · Choose decision"),
        "{composing}"
    );

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take the remote answering again");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Approval · Choose decision"),
        "the intervention was hidden, not dismissed: it presents itself again"
    );
}

/// Turns the Outlook toward `studio` through the Connect picker, the way a
/// reader does.
fn turn_toward_studio(application: &mut Application) {
    if !application.client_model().access_reading().ready {
        crate::support::drawn::access_snapshot(application);
    }
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ConnectOpen,
        )))
        .expect("open the Connect picker");
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![
            shaman::protocol::Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "studio-fingerprint".to_owned(),
                ways: vec![shaman::protocol::Way::Direct(
                    "10.0.0.8:7777".parse().expect("parse the address"),
                )],
                status: shaman::protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
        ]))
        .expect("list the paired remotes");
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "studio".to_owned(),
            result: Ok(shaman::protocol::RemoteHealth {
                protocol_version: Some(shaman::protocol::PROTOCOL_VERSION),
                status: shaman::protocol::RemoteStatus::Available,
                unreachable: None,
                wrong_pin: false,
                host: None,
            }),
        })
        .expect("probe the remote");
    crate::tui_rendering::support::key(application, KeyCode::Down);
    let turned = crate::tui_rendering::support::key(application, KeyCode::Enter);
    assert!(
        matches!(
            turned,
            ApplicationTransition::TurnOutlook {
                outlook: Outlook::Remote(_),
                ..
            }
        ),
        "the fixture turns the outlook toward studio: {turned:?}"
    );
}

#[test]
fn choosing_an_icon_or_a_worktree_goes_to_the_origin_and_is_refused_with_it() {
    for command in [
        SemanticCommandId::IconPickerChoose,
        SemanticCommandId::WorktreeSelect,
    ] {
        let mut application = application_looking_at_studio();
        studio_stops_answering(&mut application, 1, Duration::from_secs(5));
        assert_eq!(
            application
                .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                    command
                )))
                .expect("refuse work bound for the remote"),
            ApplicationTransition::Continue,
            "{command:?} is applied on the origin"
        );
        let screen = rendered_application_rows(&application).join("\n");
        assert!(
            screen.contains("studio is unreachable"),
            "{command:?} is refused where the reader can see it: {screen}"
        );
    }
}

#[test]
fn a_refused_semantic_command_says_so_exactly_once() {
    let mut application = application_looking_at_studio();
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ModelList,
        )))
        .expect("refuse the remote-bound command");

    let screen = rendered_application_rows_at(&application, 120, 20).join("\n");
    assert_eq!(
        screen.matches("studio is unreachable").count(),
        1,
        "the refusal is decided at one choke point and said once: {screen}"
    );
}

#[test]
fn a_working_turn_is_stilled_with_no_interrupt_while_keeping_the_tui_banner_and_refusal_on_press() {
    let workspace = crate::tui_rendering::support::workspace_dir();
    let mut application = application_looking_at_studio();
    crate::tui_rendering::support::enter_active_session(&mut application, workspace.path());

    let live = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        live.contains("Working") && live.contains("Esc to interrupt"),
        "while studio answers the Working Indicator counts and offers interrupt guidance: {live}"
    );
    assert!(
        application.wants_spinner(),
        "a live Working Indicator animates"
    );

    studio_stops_answering(&mut application, 2, Duration::from_secs(7));
    grace_elapses(&mut application, studio());
    let stilled = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        stilled.contains("Working when studio last answered"),
        "the stilled Working Indicator names the Remote that stopped answering: {stilled}"
    );
    assert!(
        !stilled.contains("Esc to interrupt") && !stilled.contains("Esc again to interrupt"),
        "a stilled Working Indicator offers no interrupt guidance: {stilled}"
    );
    assert!(
        !stilled.contains("Working when studio last answered ("),
        "a stilled Working Indicator stops counting elapsed time: {stilled}"
    );
    assert!(
        stilled.contains("studio is unreachable · retrying in 7s (attempt 2) · Try again"),
        "the TUI keeps its own banner with the attempt and countdown: {stilled}"
    );
    assert!(
        !application.wants_spinner(),
        "a stilled Working Indicator stops shimmering"
    );

    // The TUI keeps refusing on a press (Esc).
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::RequestInterrupt))
            .expect("refuse Esc on press while studio is unreachable"),
        ApplicationTransition::Continue
    );
    let refused = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        refused.contains("studio is unreachable; this waits until it answers"),
        "the TUI still refuses on a press: {refused}"
    );

    // When studio answers again, counting and interrupt guidance return and the banner leaves.
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take studio answering again");
    let recovered = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        recovered.contains("Working") && recovered.contains("Esc to interrupt"),
        "live Working Indicator returns when studio answers: {recovered}"
    );
    assert!(
        !recovered.contains("Working when studio last answered"),
        "stilled wording leaves when studio answers: {recovered}"
    );
}

#[test]
fn a_subagent_intervention_notice_is_held_while_its_remote_is_unreachable_and_returns_on_recovery()
{
    let workspace = crate::tui_rendering::support::workspace_dir();
    let mut application = application_looking_at_studio();
    let (_, mut snapshot, _) =
        crate::tui_rendering::support::enter_active_session(&mut application, workspace.path());
    let child_id = SessionId::new();
    snapshot.subagent_interventions = vec![shaman::protocol::SubagentInterventions {
        session_id: child_id,
        via_session_id: child_id,
        revision: snapshot.revision,
        pending_questionnaires: vec![shaman::protocol::QuestionnaireId::new()],
        submitting_questionnaires: Vec::new(),
        pending_approvals: vec![
            shaman::protocol::ApprovalId::new(),
            shaman::protocol::ApprovalId::new(),
        ],
        submitting_approvals: Vec::new(),
        origin: None,
        origin_fingerprint: None,
        via_origin: None,
    }];
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::snapshot(snapshot),
        ))
        .expect("deliver snapshot with subagent interventions");

    let live = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        live.contains("1 subagent questionnaire · 2 approvals pending · ↓ browse subagents"),
        "the subagent intervention notice shows while studio answers: {live}"
    );

    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    let held = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        !held.contains("subagent questionnaire") && !held.contains("browse subagents"),
        "the subagent intervention notice is held while studio is unreachable: {held}"
    );

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take studio answering again");
    let returned = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        returned.contains("1 subagent questionnaire · 2 approvals pending · ↓ browse subagents"),
        "the subagent intervention notice returns when studio answers: {returned}"
    );
}

#[test]
fn opening_an_unheld_session_of_an_unreachable_remote_waits_and_reattaches_when_it_answers() {
    let mut application = application_looking_at_studio();
    let ApplicationTransition::ListSessions(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SidebarToggle,
        )))
        .expect("reveal the sidebar")
    else {
        panic!("revealing the sidebar asks its origin for sessions");
    };
    let row = listed("Studio work");
    let target = shaman::protocol::SessionReference::new(studio(), row.id());
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: vec![row],
        })
        .expect("hydrate the sidebar");
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));

    // Open the unheld Session from the Sidebar while studio is Unreachable.
    crate::tui_rendering::support::key(&mut application, KeyCode::Down);
    crate::tui_rendering::support::key(&mut application, KeyCode::Down);
    let opened = crate::tui_rendering::support::key(&mut application, KeyCode::Enter);
    assert_eq!(
        opened,
        ApplicationTransition::ViewAndAttachSession(target.clone())
    );
    let waiting = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        waiting.contains("studio is unreachable. This session opens when it answers."),
        "opening an unheld Session of an unreachable Remote waits and says so: {waiting}"
    );
    assert!(
        !waiting.contains("Could not load session") && !waiting.contains("Loading"),
        "a waiting Session neither fails nor shimmers Loading: {waiting}"
    );

    // The initial attach failing because studio is unreachable keeps waiting cleanly.
    application
        .handle_event(ApplicationEvent::OriginSessionAttachFailed {
            reference: target.clone(),
            failure: shaman::tui::AttachFailure::remote_unreachable(
                "Session stream is unavailable",
            ),
        })
        .expect("take unreachable attach failure");
    let still_waiting = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        still_waiting.contains("studio is unreachable. This session opens when it answers."),
        "an unreachable attach failure keeps the waiting message: {still_waiting}"
    );
    assert!(
        !still_waiting.contains("Could not load session"),
        "an unreachable attach failure does not show Could not load session: {still_waiting}"
    );

    // When studio answers, the TUI queues AttachSession to open the Session automatically.
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::SessionCatalogReconciled(
                shaman::protocol::SessionCatalogSnapshot {
                    session_ids: vec![target.session_id],
                    workspace_paths: shaman::protocol::WorkspacePaths::default(),
                    revision: shaman::protocol::SessionCatalogRevision(1),
                    checkout_states: Vec::new(),
                },
            ),
        })
        .expect("take reconciled catalog on recovery");
    assert_eq!(
        application.take_asked_again(),
        [ApplicationTransition::AttachSession(target.clone())],
        "recovering studio reattaches the waiting Session automatically"
    );

    // If the reader leaves (turns Outlook back to Local) before studio answers,
    // recovery does not pull them back.
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    application
        .handle_event(ApplicationEvent::OriginSessionAttachFailed {
            reference: target,
            failure: shaman::tui::AttachFailure::remote_unreachable(
                "Session stream is unavailable",
            ),
        })
        .expect("wait again after a second drop");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ConnectOpen,
        )))
        .expect("open Connect picker to leave studio");
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![
            shaman::protocol::Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "studio-fingerprint".to_owned(),
                ways: vec![shaman::protocol::Way::Direct(
                    "10.0.0.8:7777".parse().expect("parse the address"),
                )],
                status: shaman::protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
        ]))
        .expect("list paired remotes");
    crate::tui_rendering::support::key(&mut application, KeyCode::Up);
    let turned = crate::tui_rendering::support::key(&mut application, KeyCode::Enter);
    assert!(
        matches!(
            turned,
            ApplicationTransition::TurnOutlook {
                outlook: Outlook::Local,
                ..
            }
        ),
        "reader turns Outlook back to Local: {turned:?}"
    );
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take studio answering after reader left");
    assert!(
        application.take_asked_again().is_empty(),
        "leaving a waiting Session cancels automatic reopen on recovery"
    );
}

#[test]
fn a_monitoring_session_with_watches_weaves_them_into_its_stilled_indicator() {
    let workspace = crate::tui_rendering::support::workspace_dir();
    let mut application = application_looking_at_studio();
    let (_, mut snapshot, _) =
        crate::tui_rendering::support::enter_active_session(&mut application, workspace.path());
    snapshot.session.status = shaman::protocol::SessionStatus::Idle;
    snapshot.session.working_since = None;
    snapshot.session.monitoring_since = Some(shaman::protocol::SessionTimestamp(5_000));
    snapshot.turns[0].status = shaman::protocol::TurnStatus::Completed;
    snapshot.watches = (1..=3)
        .map(|index| shaman::protocol::WatchSummary {
            description: format!("watch {index}"),
            started_at: shaman::protocol::SessionTimestamp(5_000),
            kind: shaman::protocol::WatchKind::Provider,
        })
        .collect();
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::snapshot(snapshot),
        ))
        .expect("deliver monitoring snapshot");

    let live = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        live.contains("Monitoring 3 watches") && live.contains("Esc to stop"),
        "while studio answers Monitoring shows watches and stop guidance: {live}"
    );

    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    let stilled = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        stilled.contains("Monitoring 3 watches when studio last answered"),
        "stilled Monitoring weaves its watches before the Remote clause: {stilled}"
    );
    assert!(
        !stilled.contains("Esc to stop") && !stilled.contains("last answered 3 watches"),
        "stilled Monitoring drops stop guidance and does not repeat watches after the clause: {stilled}"
    );
}

#[test]
fn subagent_picker_holds_intervention_suffixes_and_subagent_open_waits_while_unreachable() {
    let workspace = crate::tui_rendering::support::workspace_dir();
    let mut application = application_looking_at_studio();
    let (_, mut snapshot, turn_id) =
        crate::tui_rendering::support::enter_active_session(&mut application, workspace.path());
    let child_id = SessionId::new();
    let subagent_activity = shaman::protocol::Activity::Subagent {
        id: shaman::protocol::ActivityId::new(),
        turn_id,
        session_id: child_id,
        name: "Explore".to_owned(),
        description: "Map the remote seams".to_owned(),
        status: shaman::protocol::ActivityStatus::Active,
        duration_ms: None,
        brokered: false,
        delegated_at: None,
        model: None,
        origin: None,
        origin_fingerprint: None,
        workspace_path: None,
    };
    crate::tui_rendering::support::add_activity(&mut snapshot, subagent_activity);
    snapshot.subagent_interventions = vec![shaman::protocol::SubagentInterventions {
        session_id: child_id,
        via_session_id: child_id,
        revision: snapshot.revision,
        pending_questionnaires: vec![shaman::protocol::QuestionnaireId::new()],
        submitting_questionnaires: Vec::new(),
        pending_approvals: vec![shaman::protocol::ApprovalId::new()],
        submitting_approvals: Vec::new(),
        origin: None,
        origin_fingerprint: None,
        via_origin: None,
    }];
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::snapshot(snapshot),
        ))
        .expect("deliver snapshot with working subagent and pending interventions");

    // Open the Subagent Picker while studio answers: pending suffixes show.
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SubagentBrowse,
        )))
        .expect("open subagent picker");
    let live_picker = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        live_picker.contains(" · Needs you"),
        "subagent picker says what waits while studio answers: {live_picker}"
    );

    // While studio is Unreachable, pending suffixes are held out of the picker.
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));
    let held_picker = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        held_picker.contains("Explore") && !held_picker.contains("Needs "),
        "subagent picker holds what waits while studio is unreachable: {held_picker}"
    );

    // Opening the unheld Subagent Session while Unreachable waits and reattaches when studio answers.
    let child_ref = shaman::protocol::SessionReference::new(studio(), child_id);
    let opened = crate::tui_rendering::support::key(&mut application, KeyCode::Enter);
    assert_eq!(
        opened,
        ApplicationTransition::AttachSession(child_ref.clone())
    );
    let waiting = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        waiting.contains("studio is unreachable. This session opens when it answers."),
        "opening an unheld Subagent Session of an unreachable Remote waits and says so: {waiting}"
    );

    application
        .handle_event(ApplicationEvent::OriginSessionAttachFailed {
            reference: child_ref.clone(),
            failure: shaman::tui::AttachFailure::remote_unreachable(
                "Session stream is unavailable",
            ),
        })
        .expect("take unreachable attach failure on subagent");
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: studio(),
            event: ManagedEvent::RemoteRecovered,
        })
        .expect("take studio answering again");
    assert_eq!(
        application.take_asked_again(),
        [ApplicationTransition::AttachSession(child_ref)],
        "recovering studio automatically reattaches the waiting Subagent Session"
    );
}

#[test]
fn session_event_refreshing_shows_refreshing_session_banner_disables_stale_actions_and_clears_on_snapshot()
 {
    let mut application = application_looking_at_studio();
    let snapshot = navigable_session_snapshot(SessionId::new(), std::path::Path::new("."), 1);
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("attach remote session");

    // Stalled single session stream emits SessionEvent::Refreshing on a working connection.
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::Refreshing,
        ))
        .expect("handle SessionEvent::Refreshing");
    let refreshing = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        refreshing.contains("Refreshing session…"),
        "TUI must show session-only Refreshing session banner: {refreshing}"
    );
    assert!(
        !refreshing.contains("studio is unreachable"),
        "session-only refresh must not claim the whole remote is unreachable: {refreshing}"
    );
    // Stale actions targeting the refreshing session are refused immediately.
    type_terminal_text(&mut application, "stale send");
    assert_eq!(
        crate::tui_rendering::support::key(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "stale session submit must be refused while refreshing"
    );

    // Authoritative recovery snapshot clears the banner quietly.
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::Snapshot(Box::new(snapshot)),
        ))
        .expect("handle recovery snapshot");
    let recovered = rendered_application_rows_at(&application, 120, 24).join("\n");
    assert!(
        !recovered.contains("Refreshing session"),
        "recovery snapshot must clear Refreshing session banner quietly: {recovered}"
    );
}

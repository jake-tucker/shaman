//! Pairing two machines through a Relay from the Client: choosing in `/relay`
//! whether the Server Serves through each Relay, offering the Relays it
//! Serves through among the ways `/serve` issues an Invite with, seeing in
//! the Invite preview the Relay an Invite travels through, and redeeming an
//! Invite through a Relay this Server is not logged in at — which begins that
//! login and carries on with the same redemption once it is done, so pairing
//! a new machine comes to one login and one paste. A Relay `/serve` cannot
//! offer is put right from its row there, without leaving for `/relay`.
//!
//! Keys are taken the whole way the run loop takes them, and every request
//! names itself, so an answer is delivered here to the request it answers —
//! or, where a test says so, to one the reader has since moved past. How the
//! Server's Relays stand reaches the Client as the Server pushes them.

use std::net::{Ipv4Addr, SocketAddr};

use crate::tui_rendering::support::{
    begin_invite, deliver_listener, deliver_settings, offering, open_at, rendered_application_rows,
    rendered_application_rows_at, type_terminal_text,
};
use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        EffectiveSettings, InvitePreview, IssueInviteRequest, IssuedInvite, ListenerState,
        PeerGrantPreset, PreparedInvite, RedeemInviteRequest, Relay, RelayAccount, RelayListing,
        RelayLogin, RelayLoginOutcome, RelayLoginRefusal, RelayState, Remote, RemoteStatus,
        SidebarVisibility, Way,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, ConnectRequest,
        RelayLoginFollow, RelayRequest, SemanticCommandId, ServeRequest,
    },
};

const COMPANY: &str = "https://relay.company.example";
const HOME: &str = "https://home.example.net";
const OTHER: &str = "https://other.example.org";
const VISIT: &str = "https://github.com/login/device";
const CODE: &str = "WDJB-MJHT";
const LATER_CODE: &str = "KQTR-VXZB";
const INVITE: &str = "shaman-v2-through-the-relay";
const FINGERPRINT: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// The run of the Client's own Server the tests' Relays come from.
const SERVER: uuid::Uuid = uuid::Uuid::from_u128(7);
/// What `/serve` says in place of the machine's addresses while the Serving
/// listener is off.
const LISTENER_OFF: &str =
    "The serving listener is off, so an invite offers none of this machine's addresses";
/// What `/serve` says where the listener is off and no Relay can be offered.
const NO_WAY: &str = "An invite has no way to offer: turn the serving listener on in the \
                      settings panel, or have this server serve through a relay from here";
/// What `/serve` says in place of the machine's addresses where the Serving
/// listener is asked to listen and does not, before why.
const LISTENER_FAILED: &str =
    "The serving listener is not listening, so an invite offers none of this machine's addresses:";
/// Why the Serving listener does not listen, as the Server tells it.
const BIND_FAILURE: &str =
    "bind serving listener to [::]:7777: bind serving socket: Address already in use (os error 98)";
/// What `/serve` says where the listener does not listen and no Relay can be
/// offered.
const NO_WAY_UNTIL_LISTENING: &str = "An invite has no way to offer until the serving listener \
                                      listens, or this server serves through a relay from here";
const NO_LOGIN: &str = "this server holds no login at the relay at https://relay.company.example; \
                        log in there, then try again";
const DIFFERENT_ACCOUNTS: &str = "this server is logged in at the relay at \
                                  https://relay.company.example as someone-else (github), and \
                                  the server it would reach there under another account; a \
                                  relay joins only servers logged in under the same one, so log \
                                  this server in there as the user that server is logged in as, \
                                  or pair the two directly";

// The Serve-through choice, in `/relay`.

#[test]
fn relay_lets_the_user_choose_per_relay_whether_the_server_serves_through_it() {
    let mut application = serving_application(true);
    push(&mut application, 1, vec![logged_in(COMPANY), relay(HOME)]);
    let listing = open_relays(&mut application);
    list(
        &mut application,
        listing,
        1,
        vec![logged_in(COMPANY), relay(HOME)],
    );

    let shown = rendered_application_rows(&application).join("\n");
    assert!(
        entry(&shown, COMPANY).contains("Serve through · Off"),
        "a relay is served through only once its user chooses to: {shown}"
    );
    assert!(
        prose(&application).contains(
            "↑↓ choose · a add · Enter log in again · s serve through · x remove · Esc close"
        ),
        "{}",
        prose(&application)
    );

    review_preference(&mut application);
    let request = serve_through(press(&mut application, KeyCode::Char('s')), COMPANY, true);
    let pending = rendered_application_rows(&application).join("\n");
    assert!(
        pending.contains("Turning serve through on…"),
        "the choice is pending until the server answers it: {pending}"
    );
    let ApplicationTransition::ListRelays(refresh) = chosen(
        &mut application,
        request,
        Relay {
            serve_through: true,
            ..logged_in(COMPANY)
        },
    ) else {
        panic!("what the server answered is pictured afresh");
    };
    assert!(
        prose(&application).contains(&format!("{COMPANY} · Serve through · On")),
        "{}",
        prose(&application)
    );
    list(
        &mut application,
        refresh,
        2,
        vec![serving_through(logged_in(COMPANY)), relay(HOME)],
    );
    let shown = rendered_application_rows(&application).join("\n");
    assert!(
        entry(&shown, COMPANY).contains("Logged in as octocat (github) · Serve through · On"),
        "{shown}"
    );
    assert!(
        prose(&application).contains(
            "↑↓ choose · a add · Enter log in again · s stop serving through · x remove · Esc close"
        ),
        "{}",
        prose(&application)
    );

    // The choice is the entry's, and stored whether or not the Server is
    // logged in there — though it opens nothing until it is.
    press(&mut application, KeyCode::Down);
    review_preference(&mut application);
    let request = serve_through(press(&mut application, KeyCode::Char('s')), HOME, true);
    let ApplicationTransition::ListRelays(refresh) =
        chosen(&mut application, request, serving_through(relay(HOME)))
    else {
        panic!("what the server answered is pictured afresh");
    };
    assert!(
        prose(&application).contains(&format!("{HOME} · Serve through · On after login")),
        "{}",
        prose(&application)
    );
    list(
        &mut application,
        refresh,
        3,
        vec![
            serving_through(logged_in(COMPANY)),
            serving_through(relay(HOME)),
        ],
    );
    let shown = rendered_application_rows(&application).join("\n");
    assert!(
        entry(&shown, HOME).contains("Login needed · Serve through · On after login"),
        "{shown}"
    );
    assert!(
        prose(&application).contains(
            "↑↓ choose · a add · Enter log in · s stop serving through · x remove · Esc close"
        ),
        "{}",
        prose(&application)
    );

    // Turned off again, from the row as the Server pictures it.
    review_preference(&mut application);
    let request = serve_through(press(&mut application, KeyCode::Char('s')), HOME, false);
    chosen(&mut application, request, relay(HOME));
    assert!(
        prose(&application).contains(&format!("{HOME} · Serve through · Off")),
        "{}",
        prose(&application)
    );
}

#[test]
fn a_serve_through_choice_while_serving_is_off_says_serving_must_be_on_too() {
    let mut application = serving_application(false);
    push(
        &mut application,
        1,
        vec![serving_through(logged_in(COMPANY)), logged_in(HOME)],
    );
    let listing = open_relays(&mut application);
    list(
        &mut application,
        listing,
        1,
        vec![serving_through(logged_in(COMPANY)), logged_in(HOME)],
    );
    let shown = rendered_application_rows(&application).join("\n");
    assert!(
        entry(&shown, COMPANY).contains("Serve through · On when serving starts"),
        "{shown}"
    );

    press(&mut application, KeyCode::Down);
    review_preference(&mut application);
    let request = serve_through(press(&mut application, KeyCode::Char('s')), HOME, true);
    chosen(&mut application, request, serving_through(logged_in(HOME)));
    assert!(
        prose(&application).contains(&format!("{HOME} · Serve through · On when serving starts")),
        "{}",
        prose(&application)
    );
}

#[test]
fn the_serve_through_choice_is_only_ever_shown_as_the_server_pictures_it() {
    let mut application = serving_application(true);
    push(&mut application, 1, vec![logged_in(COMPANY)]);
    let listing = open_relays(&mut application);
    list(&mut application, listing, 1, vec![logged_in(COMPANY)]);

    review_preference(&mut application);
    let request = serve_through(press(&mut application, KeyCode::Char('s')), COMPANY, true);
    let ApplicationTransition::ListRelays(_) = chosen(
        &mut application,
        request,
        Relay {
            serve_through: true,
            ..logged_in(COMPANY)
        },
    ) else {
        panic!("what the server answered is pictured afresh");
    };
    // Another Client turns it off again before the listing asked for lands,
    // and the Server pushes that: the row says what the Server holds.
    push(&mut application, 3, vec![logged_in(COMPANY)]);
    let shown = rendered_application_rows(&application).join("\n");
    assert!(
        entry(&shown, COMPANY).contains("Serve through · Off"),
        "nothing the list was answered is written over the server's picture: {shown}"
    );
    assert!(
        prose(&application).contains(
            "↑↓ choose · a add · Enter log in again · s serve through · x remove · Esc close"
        ),
        "{}",
        prose(&application)
    );
}

#[test]
fn a_late_serve_through_answer_resolves_nothing_newer() {
    let mut application = serving_application(true);
    push(&mut application, 1, vec![logged_in(COMPANY)]);
    let listing = open_relays(&mut application);
    list(&mut application, listing, 1, vec![logged_in(COMPANY)]);
    review_preference(&mut application);
    let earlier = serve_through(press(&mut application, KeyCode::Char('s')), COMPANY, true);

    // The reader closes the list and opens it again before the Server
    // answers, and makes the choice afresh.
    press(&mut application, KeyCode::Esc);
    let listing = open_relays(&mut application);
    list(&mut application, listing, 1, vec![logged_in(COMPANY)]);
    review_preference(&mut application);
    let later = serve_through(press(&mut application, KeyCode::Char('s')), COMPANY, true);
    assert_ne!(earlier, later);

    application
        .handle_event(ApplicationEvent::RelayServeThroughFailed {
            request: earlier,
            error: "send relay serve-through choice".to_owned(),
        })
        .expect("take the late refusal");
    chosen(
        &mut application,
        earlier,
        serving_through(logged_in(COMPANY)),
    );
    let shown = prose(&application);
    assert!(
        shown.contains("Turning serve through on…"),
        "the choice made afresh still waits on its own answer: {shown}"
    );

    application
        .handle_event(ApplicationEvent::RelayServeThroughFailed {
            request: later,
            error: "the server could not store its relays".to_owned(),
        })
        .expect("take the refusal");
    let shown = prose(&application);
    assert!(
        shown.contains("the server could not store its relays"),
        "{shown}"
    );
}

#[test]
fn restarting_during_a_serve_through_change_shows_the_saved_choice_and_accepts_input() {
    for saved in [false, true] {
        let mut application = serving_application(true);
        let listing = open_relays(&mut application);
        list(&mut application, listing, 4, vec![logged_in(COMPANY)]);
        review_preference(&mut application);
        let request = serve_through(press(&mut application, KeyCode::Char('s')), COMPANY, true);
        assert!(prose(&application).contains("Turning serve through on"));
        application
            .handle_event(ApplicationEvent::Managed(ManagedEvent::Relays(
                RelayListing {
                    instance: uuid::Uuid::from_u128(8),
                    revision: 1,
                    relays: vec![Relay {
                        serve_through: saved,
                        ..logged_in(COMPANY)
                    }],
                },
            )))
            .unwrap();
        let shown = prose(&application);
        assert!(!shown.contains("Turning serve through"), "{shown}");
        assert!(
            shown.contains(if saved {
                "Serve through · On"
            } else {
                "Serve through · Off"
            }),
            "{shown}"
        );
        application
            .handle_event(ApplicationEvent::RelayServeThroughFailed {
                request,
                error: "obsolete reply".into(),
            })
            .unwrap();
        assert!(!prose(&application).contains("obsolete reply"));
        review_preference(&mut application);
    }
}

#[test]
fn only_a_missing_login_warns_that_serving_can_resume() {
    let mut application = serving_application(true);
    let listing = open_relays(&mut application);
    list(
        &mut application,
        listing,
        1,
        vec![serving_through(logged_in(COMPANY))],
    );
    let warning = "Serving through this relay can resume.";
    assert!(!prose(&application).contains(warning));
    push(&mut application, 2, vec![serving_through(relay(COMPANY))]);
    assert!(prose(&application).contains(warning));
}

#[test]
fn another_clients_change_retires_the_confirmation_even_if_the_address_returns() {
    let mut application = serving_application(true);
    let listing = open_relays(&mut application);
    list(&mut application, listing, 1, vec![logged_in(COMPANY)]);
    review_preference(&mut application);
    push(&mut application, 2, vec![]);
    push(&mut application, 3, vec![logged_in(COMPANY)]);
    assert!(prose(&application).contains("Relays changed"));
    review_preference(&mut application);
}

#[test]
fn the_serve_through_choice_is_a_semantic_command() {
    assert_eq!(
        SemanticCommandId::RelayServeThroughToggle.as_str(),
        "relay.serve-through.toggle"
    );
    let mut application = serving_application(true);
    let ApplicationTransition::ListRelays(listing) =
        invoke(&mut application, SemanticCommandId::RelayOpen)
    else {
        panic!("opening asks for the relays");
    };
    list(&mut application, listing, 1, vec![logged_in(COMPANY)]);
    invoke(&mut application, SemanticCommandId::RelayServeThroughToggle);
    serve_through(
        invoke(&mut application, SemanticCommandId::RelayServeThroughToggle),
        COMPANY,
        true,
    );
}

// Relays among the ways `/serve` offers.

#[test]
fn serve_offers_each_relay_served_through_and_logged_in_at_and_the_invite_carries_exactly_the_ways_chosen()
 {
    let mut application = serving_application(true);
    push(
        &mut application,
        1,
        vec![
            serving_through(logged_in(COMPANY)),
            serving_through(relay(HOME)),
            logged_in(OTHER),
        ],
    );
    open_serve(&mut application, vec![direct()]);

    let ways = rendered_application_rows_at(&application, 120, 26).join("\n");
    assert!(ways.contains("Choose invite addresses"), "{ways}");
    assert!(
        ways.contains("[x] Automatic direct ways (10.0.0.8:7777)"),
        "{ways}"
    );
    assert!(ways.contains(&format!("[x] Relay {COMPANY}")), "{ways}");
    assert!(
        ways.contains(&format!("[-] Relay {HOME} · login needed")),
        "a relay the server needs a login at is shown, and why it is not offered: {ways}"
    );
    assert!(
        ways.contains(&format!("[-] Relay {OTHER} · not served through")),
        "{ways}"
    );

    // The address left out, the Invite offers the Relay alone.
    press_with_no_frame(&mut application, KeyCode::Char(' '));
    let (request, issuance) = issuance(press_with_no_frame(&mut application, KeyCode::Enter));
    assert_eq!(
        issuance,
        offering(vec![Way::Relay(COMPANY.to_owned())]).with_reviewed_sharing(true, false, false)
    );
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: INVITE.into(),
                serial: 1,
                ways: vec![Way::Relay(COMPANY.to_owned())],
            },
        })
        .expect("show the fresh invite");
    let issued = rendered_application_rows(&application).join("\n");
    assert!(issued.contains("Fresh invite"), "{issued}");
    assert!(!issued.contains(INVITE), "{issued}");
}

#[test]
fn selected_relay_lapse_stops_issuance_without_substituting_another_way() {
    let mut app = serving_application(true);
    push(&mut app, 1, vec![serving_through(logged_in(COMPANY))]);
    open_serve(&mut app, vec![direct()]);
    push(
        &mut app,
        2,
        vec![
            serving_through(relay(COMPANY)),
            serving_through(logged_in(OTHER)),
        ],
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(prose(&app).contains("Restore login"));
    push(
        &mut app,
        3,
        vec![
            serving_through(logged_in(COMPANY)),
            serving_through(logged_in(OTHER)),
        ],
    );
    let (_, asked) = issuance(press(&mut app, KeyCode::Enter));
    assert_eq!(asked.ways, vec![direct(), Way::Relay(COMPANY.to_owned())]);
}

#[test]
fn serve_follows_the_relays_as_the_server_pushes_them_while_the_ways_are_chosen() {
    let mut application = serving_application(true);
    push(&mut application, 1, vec![logged_in(COMPANY)]);
    open_serve(&mut application, vec![direct()]);
    assert!(
        prose(&application).contains(&format!("[-] Relay {COMPANY} · not served through")),
        "{}",
        prose(&application)
    );

    push(
        &mut application,
        2,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );

    // Its Login lapses before the Invite is issued, so the Invite does not
    // offer it.
    push(
        &mut application,
        3,
        vec![serving_through(Relay {
            state: RelayState::LoginNeeded,
            ..logged_in(COMPANY)
        })],
    );
    assert!(
        prose(&application).contains(&format!("[-] Relay {COMPANY} · login needed")),
        "{}",
        prose(&application)
    );
    let (_, issuance) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(issuance.ways, vec![direct()]);
}

/// While the Serving listener is off, `/serve` lists none of the machine's
/// addresses and says why, following the listener as the Server tells of it
/// while the ways are chosen, as it follows the Relays, and an Invite then
/// offers the Relays alone.
#[test]
fn serve_offers_no_address_while_the_listener_is_off_and_follows_it_as_it_turns() {
    let mut application = listening_application(ListenerState::Off);
    push(
        &mut application,
        1,
        vec![serving_through(logged_in(COMPANY))],
    );
    open_serve(&mut application, vec![direct()]);
    let ways = prose(&application);
    assert!(ways.contains(LISTENER_OFF), "{ways}");
    assert!(
        !ways.contains("10.0.0.8"),
        "no address of the machine's is offered while nothing listens there: {ways}"
    );
    assert!(ways.contains(&format!("[x] Relay {COMPANY}")), "{ways}");
    assert!(
        !ways.contains(NO_WAY),
        "the relay is a way to offer: {ways}"
    );

    // Opened while the ways are chosen, the listener offers the address.
    deliver_settings(&mut application, listening(true));
    deliver_listener(&mut application, open_at(7777));
    let ways = prose(&application);
    assert!(
        ways.contains("[x] Automatic direct ways (10.0.0.8:7777)"),
        "{ways}"
    );
    assert!(!ways.contains(LISTENER_OFF), "{ways}");

    // Losing a selected group must not silently turn this into a relay-only invite.
    deliver_settings(&mut application, listening(false));
    deliver_listener(&mut application, ListenerState::Off);
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    press(&mut application, KeyCode::Char(' '));
    let (_, issuance) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(issuance.ways, vec![Way::Relay(COMPANY.to_owned())]);
}

/// With the Serving listener off and no Relay an Invite can offer, there is
/// no way to offer at all: `/serve` says so, and what would give it one,
/// wrapped whole however narrow, and asks for no Invite — until a Relay is
/// Served through.
#[test]
fn serve_says_an_invite_has_no_way_to_offer_with_the_listener_off_and_no_relay_served_through() {
    for width in [80, 48] {
        let mut application = listening_application(ListenerState::Off);
        push(&mut application, 1, vec![logged_in(OTHER)]);
        open_serve(&mut application, vec![direct()]);
        let shown = prose_at(&application, width);
        assert!(
            shown.contains(LISTENER_OFF)
                && shown.contains(NO_WAY)
                && shown.contains(&format!("[-] Relay {OTHER}"))
                && shown.contains("not served through"),
            "at {width} columns: {shown}"
        );
        assert!(
            shown.contains("Enter issue invite · Esc back"),
            "the keys stay in the box: {shown}"
        );
        assert_eq!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::Continue,
            "no invite is asked for with no way to offer"
        );
        assert!(prose_at(&application, width).contains(NO_WAY));

        push(&mut application, 2, Vec::new());
        let shown = prose_at(&application, width);
        assert!(
            shown.contains(LISTENER_OFF) && shown.contains(NO_WAY),
            "with no relay at all, the same: {shown}"
        );

        push(&mut application, 3, vec![serving_through(logged_in(OTHER))]);
        assert!(!prose_at(&application, width).contains(NO_WAY));
        assert_eq!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::Continue
        );
        press(&mut application, KeyCode::Char(' '));
        let (_, issuance) = issuance(press(&mut application, KeyCode::Enter));
        assert_eq!(issuance.ways, vec![Way::Relay(OTHER.to_owned())]);
    }
}

/// A Relay an earlier Shaman stored at a plain `http://` address elsewhere
/// than this machine is listed as one an Invite cannot offer, saying why, and
/// nothing at its row does anything: no choice makes such an address usable
/// (ADR-0105).
#[test]
fn serve_lists_a_relay_at_an_address_that_cannot_be_used_and_offers_the_others() {
    const PLAIN: &str = "http://relay.home.example";
    let mut application = serving_application(true);
    push(&mut application, 1, vec![serving_through(logged_in(PLAIN))]);
    open_serve(&mut application, vec![direct()]);
    let row = format!("[-] Relay {PLAIN} · at an address that cannot be used");
    assert!(
        prose(&application).contains(&row),
        "{}",
        prose(&application)
    );

    assert!(prose(&application).contains("Space toggle"));

    press(&mut application, KeyCode::Down);
    assert_eq!(
        press(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue
    );
    let shown = prose(&application);
    assert!(shown.contains(&row), "{shown}");
    assert!(
        shown.contains("move · a add relay") && !shown.contains("Space"),
        "no key is taught that does nothing: {shown}"
    );
    let (_, issuance) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(issuance.ways, vec![direct()]);
}

/// A listener turned on that cannot open — its port taken — offers none of
/// the machine's addresses to a picker already open, though the Settings in
/// force now have it on: `/serve` says it is not listening and why, as the
/// Server tells it, wrapped whole however narrow, and an Invite offers the
/// Relays alone.
#[test]
fn serve_offers_no_address_where_the_listener_could_not_open_and_says_why() {
    for width in [80, 48] {
        let mut application = listening_application(ListenerState::Off);
        push(
            &mut application,
            1,
            vec![serving_through(logged_in(COMPANY))],
        );
        open_serve(&mut application, vec![direct()]);

        // Another Client turns the listener on, where its port is taken.
        deliver_settings(&mut application, listening(true));
        deliver_listener(&mut application, failed());
        let shown = prose_at(&application, width);
        assert!(
            shown.contains(&format!("{LISTENER_FAILED} {BIND_FAILURE}")),
            "at {width} columns: {shown}"
        );
        assert!(
            !shown.contains("10.0.0.8"),
            "no address is offered where nothing listens: {shown}"
        );
        assert!(shown.contains(&format!("[x] Relay {COMPANY}")), "{shown}");
        assert!(
            shown.contains("Enter issue invite · Esc back"),
            "the keys stay in the box: {shown}"
        );
        let (_, issuance) = issuance(press(&mut application, KeyCode::Enter));
        assert_eq!(issuance.ways, vec![Way::Relay(COMPANY.to_owned())]);
    }
}

/// `/serve` opened again after the listener could not open offers none of
/// the machine's addresses and says why, and offers them once the listener
/// listens — at the port it listens on.
#[test]
fn serve_opened_after_the_listener_could_not_open_offers_its_addresses_once_it_listens() {
    for width in [80, 48] {
        let mut application = listening_application(failed());
        push(
            &mut application,
            1,
            vec![serving_through(logged_in(COMPANY))],
        );
        open_serve(&mut application, vec![direct()]);
        press(&mut application, KeyCode::Esc);
        open_serve(&mut application, vec![direct()]);
        let shown = prose_at(&application, width);
        assert!(
            shown.contains(LISTENER_FAILED) && !shown.contains("10.0.0.8"),
            "at {width} columns: {shown}"
        );
        assert!(shown.contains(&format!("[x] Relay {COMPANY}")), "{shown}");

        deliver_listener(&mut application, open_at(9000));
        let shown = prose_at(&application, width);
        assert!(
            shown.contains("[x] Automatic direct ways (10.0.0.8:9000)"),
            "{shown}"
        );
        assert!(!shown.contains(LISTENER_FAILED), "{shown}");
        let (_, issuance) = issuance(press(&mut application, KeyCode::Enter));
        assert_eq!(
            issuance.ways,
            vec![
                Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 9000))),
                Way::Relay(COMPANY.to_owned())
            ]
        );
    }
}

/// With the Serving listener not listening and no Relay an Invite can
/// offer, `/serve` says an Invite has no way to offer until one of them can,
/// and asks for no Invite.
#[test]
fn serve_says_an_invite_has_no_way_to_offer_until_the_listener_listens() {
    let mut application = listening_application(failed());
    push(&mut application, 1, vec![logged_in(OTHER)]);
    open_serve(&mut application, vec![direct()]);
    let shown = prose(&application);
    assert!(
        shown.contains(LISTENER_FAILED) && shown.contains(NO_WAY_UNTIL_LISTENING),
        "{shown}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
}

/// The Server lists no address for a listener only this machine can reach, so
/// the picker says why it lists none, rather than nothing at all.
#[test]
fn serve_says_a_listener_only_this_machine_can_reach_offers_none_of_its_addresses() {
    let mut application = listening_application(ListenerState::Open {
        address: "127.0.0.1:7777".parse().unwrap(),
    });
    push(&mut application, 1, vec![logged_in(OTHER)]);
    open_serve(&mut application, Vec::new());
    let shown = prose(&application);
    assert!(
        shown.contains("listens where only this machine can reach it"),
        "{shown}"
    );
    assert!(
        shown.contains("until the serving listener listens where another machine can reach it"),
        "{shown}"
    );
}

#[test]
fn an_invite_the_server_refuses_says_why_and_keeps_the_ways_chosen() {
    let refusal = format!(
        "an invite offers a relay only where this server serves through it and is logged in \
         there, and the relay at {COMPANY} is not one"
    );
    for width in [80, 48] {
        let mut application = serving_application(true);
        push(
            &mut application,
            1,
            vec![serving_through(logged_in(COMPANY))],
        );
        open_serve(&mut application, vec![direct()]);
        press(&mut application, KeyCode::Char(' '));
        let (request, _) = issuance(press(&mut application, KeyCode::Enter));
        application
            .handle_event(ApplicationEvent::InviteIssuanceFailed {
                request,
                error: shaman_client_model::invite_ways::IssueFailure::Refused(Box::new(
                    shaman::protocol::SessionError {
                        identity_problem: None,
                        ..shaman::protocol::SessionError::new(
                            shaman::protocol::SessionErrorCode::InvalidInviteWays,
                            refusal.clone(),
                        )
                    },
                )),
            })
            .expect("take the refusal");

        let shown = prose_at(&application, width);
        assert!(shown.contains("Choose invite addresses"), "{shown}");
        assert!(
            shown.contains(&refusal),
            "the refusal is wrapped whole at {width} columns: {shown}"
        );
        assert!(
            shown.contains("[ ] Automatic direct ways (omitted from this invite)")
                && shown.contains(&format!("[x] Relay {COMPANY}")),
            "the ways stay as the reader chose them: {shown}"
        );
        assert!(
            shown.contains("Enter issue invite · Esc back"),
            "the keys stay in the box: {shown}"
        );
    }
}

#[test]
fn a_late_invite_is_retained_privately_and_blocks_a_second_submission() {
    let mut application = serving_application(true);
    push(
        &mut application,
        1,
        vec![serving_through(logged_in(COMPANY))],
    );
    open_serve(&mut application, vec![direct()]);
    let (earlier, _) = issuance(press(&mut application, KeyCode::Enter));

    press(&mut application, KeyCode::Esc);
    press(&mut application, KeyCode::Esc);
    type_terminal_text(&mut application, "/serve");
    press(&mut application, KeyCode::Enter);
    assert_eq!(
        press(&mut application, KeyCode::Char('i')),
        ApplicationTransition::Continue
    );
    assert!(application.client_model().issuance().pending());
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request: earlier,
            invite: IssuedInvite {
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: "shaman-v1-superseded".into(),
                serial: 1,
                ways: vec![direct()],
            },
        })
        .expect("take the late invite");
    let shown = prose(&application);
    assert!(!shown.contains("shaman-v1-superseded"), "{shown}");
    assert!(!application.client_model().issuance().pending());
    assert_eq!(
        application
            .client_model()
            .private_invite(std::time::SystemTime::now())
            .unwrap()
            .invite
            .0,
        "shaman-v1-superseded"
    );
}

// The Relay in the Invite preview.

#[test]
fn the_invite_preview_shows_the_relay_it_travels_through_beside_the_fingerprint() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![logged_in(COMPANY)]);
    begin_pairing(&mut application);
    preview(
        &mut application,
        vec![
            direct(),
            Way::Relay(COMPANY.to_owned()),
            Way::Relay(HOME.to_owned()),
        ],
    );

    let shown = rendered_application_rows_at(&application, 80, 40).join("\n");
    assert!(shown.contains("Confirm serving server"), "{shown}");
    assert!(shown.contains(FINGERPRINT), "{shown}");
    assert!(shown.contains("Reached by"), "{shown}");
    assert!(shown.contains("10.0.0.8:7777"), "{shown}");
    assert!(
        shown.contains(&format!("Relay {COMPANY} · logged in")),
        "{shown}"
    );
    assert!(
        shown.contains(&format!("Relay {HOME} · login needed")),
        "a relay this server holds no login at says so before it is trusted: {shown}"
    );
    assert!(
        prose(&application).contains(
            "To pair through a relay that needs a login, this server logs in there first"
        ),
        "{}",
        prose(&application)
    );
    assert!(
        shown.contains("Enter verify · y copy fingerprint · Esc cancel"),
        "{shown}"
    );

    // However narrow, each Relay is shown whole, and what is said of it
    // beneath where there is no room beside it.
    let narrow = boxed_rows_sized(&application, 40, 48).concat();
    assert!(
        narrow.contains(COMPANY) && narrow.contains(HOME),
        "{narrow}"
    );
    let narrow = boxed_rows_sized(&application, 40, 48).join(" ");
    assert!(
        narrow.contains(&format!("{COMPANY} logged in"))
            && narrow.contains(&format!("{HOME} login needed")),
        "{narrow}"
    );
    assert!(
        narrow.contains("Enter verify · y copy fingerprint · Esc cancel"),
        "{narrow}"
    );

    // It follows the Relays as the Server pushes them.
    push(
        &mut application,
        2,
        vec![logged_in(COMPANY), logged_in(HOME)],
    );
    let shown = rendered_application_rows_at(&application, 80, 40).join("\n");
    assert!(
        shown.contains(&format!("Relay {HOME} · logged in")),
        "{shown}"
    );
    assert!(
        !prose(&application).contains("this server logs in there first"),
        "{}",
        prose(&application)
    );
}

// Redeeming an Invite that begins a login.

#[test]
fn redeeming_through_a_relay_this_server_is_not_logged_in_at_logs_in_there_and_carries_on_pairing()
{
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, redemption) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    assert_eq!(
        redemption,
        RedeemInviteRequest {
            invite: INVITE.into(),
            name: Some("studio".to_owned()),
            ways: vec![Way::Relay(COMPANY.to_owned())],
            pair_back: false,
            network_sharing: Some(true),
            network_sharing_reviewed: true,
            acked_serving_share: Some(true),
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        }
    );

    let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
    assert!(
        prose(&application).contains("Beginning login…"),
        "{}",
        prose(&application)
    );
    let follower = followed_at(begun(&mut application, beginning, pending()), COMPANY);
    let shown = prose(&application);
    for expected in [
        format!("Log in at {COMPANY}"),
        "To pair through this relay, this server logs in there first".to_owned(),
        "Visit this address on any device".to_owned(),
        VISIT.to_owned(),
        "and enter this code".to_owned(),
        CODE.to_owned(),
        "Waiting for the login…".to_owned(),
        "a copy address · c copy code · Esc back".to_owned(),
    ] {
        assert!(shown.contains(&expected), "{expected}: {shown}");
    }
    assert_eq!(
        press(&mut application, KeyCode::Char('a')),
        ApplicationTransition::CopyToClipboard(VISIT.into())
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::CopyToClipboard(CODE.into())
    );
    assert!(
        application.take_relay_retries().is_empty(),
        "nothing carries on while the login is under way"
    );

    settle(&mut application, follower, done(pending()));
    let (second, resumed) = confirm_after_login(&mut application);
    assert_ne!(first, second, "the redemption carried on is asked afresh");
    assert_eq!(resumed, redemption, "and is the same redemption");
    assert!(
        application.take_relay_retries().is_empty(),
        "and is carried on once only"
    );
    assert!(
        prose(&application).contains("Pairing remote…"),
        "{}",
        prose(&application)
    );
    redeemed(&mut application, second);
    let picker = rendered_application_rows(&application).join("\n");
    assert!(picker.contains("Paired remotes"), "{picker}");
    assert!(picker.contains("studio  Available"), "{picker}");
}

#[test]
fn a_relay_this_server_holds_no_entry_for_is_added_before_its_login_begins() {
    let mut application = super::support::access_application();
    push(&mut application, 1, Vec::new());
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);

    assert_eq!(
        refused_for_login(&mut application, first),
        ApplicationTransition::Continue
    );
    assert!(prose(&application).contains("add and log in"));
    let ApplicationTransition::AddRelay { request, address } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("a relay the server holds no entry for is added first");
    };
    assert_eq!(address, COMPANY);
    assert!(
        prose(&application).contains("Adding relay…"),
        "{}",
        prose(&application)
    );
    let beginning = beginning(
        application
            .handle_event(ApplicationEvent::RelayAdded {
                request,
                relay: relay(COMPANY),
            })
            .expect("take the added relay"),
        COMPANY,
    );
    let follower = followed_at(begun(&mut application, beginning, pending()), COMPANY);

    // The Server pushes the login done before the follower answers: the
    // redemption carries on all the same, once.
    push(
        &mut application,
        3,
        vec![with_login(logged_in(COMPANY), done(pending()))],
    );
    let (second, _) = confirm_after_login(&mut application);
    settle(&mut application, follower, done(pending()));
    assert!(
        application.take_relay_retries().is_empty(),
        "the follower answering after carries nothing on again"
    );
    redeemed(&mut application, second);
    assert!(
        prose(&application).contains("Paired remotes"),
        "{}",
        prose(&application)
    );
}

#[test]
fn an_addition_the_server_refuses_stops_the_redemption_there() {
    let mut application = super::support::access_application();
    push(&mut application, 1, Vec::new());
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    assert_eq!(
        refused_for_login(&mut application, first),
        ApplicationTransition::Continue
    );
    assert!(prose(&application).contains("add and log in"));
    let ApplicationTransition::AddRelay { request, .. } = press(&mut application, KeyCode::Enter)
    else {
        panic!("a relay the server holds no entry for is added first");
    };
    application
        .handle_event(ApplicationEvent::RelayAdditionFailed {
            request,
            error: "the server could not store its relays".to_owned(),
        })
        .expect("take the refusal");
    let shown = prose(&application);
    assert!(
        shown.contains(&format!(
            "Could not add the relay at {COMPANY}: the server could not store its relays"
        )),
        "{shown}"
    );
    assert!(shown.contains("Enter try again · Esc back"), "{shown}");
    // Trying again asks for the redemption afresh, which says what it needs.
    redemption(press(&mut application, KeyCode::Enter));
}

#[test]
fn a_login_that_ends_without_a_login_stops_the_redemption_on_that_step_saying_why() {
    for (outcome, why) in [
        (
            RelayLoginOutcome::Refused {
                reason: RelayLoginRefusal::NotAdmitted,
                message: "the relay does not admit this account".to_owned(),
            },
            format!("You are not admitted to {COMPANY}; ask the relay's operator to admit you"),
        ),
        (
            RelayLoginOutcome::Refused {
                reason: RelayLoginRefusal::LoginsCapReached { limit: 3 },
                message: "cap".to_owned(),
            },
            format!(
                "Your account already has 3 servers logged in at {COMPANY}, as many as the \
                 relay's operator allows"
            ),
        ),
        (
            RelayLoginOutcome::Refused {
                reason: RelayLoginRefusal::Expired,
                message: "nobody finished the login before it expired".to_owned(),
            },
            format!("The login at {COMPANY} ended: nobody finished the login before it expired"),
        ),
    ] {
        let mut application = super::support::access_application();
        push(&mut application, 1, vec![relay(COMPANY)]);
        let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
        let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
        let follower = followed_at(begun(&mut application, beginning, pending()), COMPANY);
        settle(
            &mut application,
            follower,
            RelayLogin {
                outcome,
                ..pending()
            },
        );

        let shown = prose_at(&application, 48);
        assert!(shown.contains(&why), "{why}: {shown}");
        assert!(shown.contains("Enter try again · Esc back"), "{shown}");
        assert!(application.take_relay_retries().is_empty(), "{shown}");

        // Tried again, the redemption is asked afresh, and its refusal
        // begins a login anew.
        let (again, _) = redemption(press(&mut application, KeyCode::Enter));
        beginning_at(refused_for_login(&mut application, again), COMPANY);
    }
}

#[test]
fn a_login_followed_no_further_stops_the_redemption_and_trying_again_follows_it_afresh() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
    let follower = followed_at(begun(&mut application, beginning, pending()), COMPANY);
    push(
        &mut application,
        2,
        vec![with_login(relay(COMPANY), pending())],
    );
    application
        .handle_event(ApplicationEvent::RelayLoginLost {
            request: follower,
            error: "read relay login progress".to_owned(),
        })
        .expect("take the lost follower");
    let shown = prose(&application);
    assert!(
        shown.contains(&format!(
            "Stopped following the login at {COMPANY}: read relay login progress"
        )),
        "{shown}"
    );

    let (again, _) = redemption(press(&mut application, KeyCode::Enter));
    // The login goes on at the Server, so it is shown again, not begun anew.
    followed_at(refused_for_login(&mut application, again), COMPANY);
    assert!(
        prose(&application).contains(CODE),
        "{}",
        prose(&application)
    );
}

#[test]
fn esc_steps_back_from_the_login_and_pairing_again_shows_the_same_login_rather_than_begin_another()
{
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
    let follower = followed_at(begun(&mut application, beginning, pending()), COMPANY);

    press(&mut application, KeyCode::Esc);
    let shown = prose(&application);
    assert!(shown.contains("Configure remote"), "{shown}");
    assert!(
        shown.contains(NO_LOGIN),
        "the step it stepped back to says what is needed: {shown}"
    );
    press(&mut application, KeyCode::Esc);
    assert!(
        !prose(&application).contains("Configure remote"),
        "{}",
        prose(&application)
    );

    // The overlay is opened afresh while the login goes on at the Server.
    let (again, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    assert_eq!(
        refused_for_login(&mut application, again),
        ApplicationTransition::Continue,
        "the login under way is followed already, and no other begins"
    );
    assert!(
        prose(&application).contains(CODE),
        "{}",
        prose(&application)
    );

    settle(&mut application, follower, done(pending()));
    let (resumed_request, _) = confirm_after_login(&mut application);
    redeemed(&mut application, resumed_request);
    assert!(
        prose(&application).contains("Paired remotes"),
        "{}",
        prose(&application)
    );
}

#[test]
fn a_login_under_way_that_this_client_did_not_begin_is_followed_rather_than_begun_again() {
    let mut application = super::support::access_application();
    push(
        &mut application,
        1,
        vec![with_login(relay(COMPANY), pending())],
    );
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let follower = followed_at(refused_for_login(&mut application, first), COMPANY);
    assert!(
        prose(&application).contains(CODE),
        "{}",
        prose(&application)
    );

    // A later login begun elsewhere at the same Relay supersedes it; the one
    // on display ended, so it stops the redemption.
    settle(
        &mut application,
        follower,
        RelayLogin {
            outcome: RelayLoginOutcome::Refused {
                reason: RelayLoginRefusal::Interrupted,
                message: "the login was given up for a later one at the same relay".to_owned(),
            },
            ..pending()
        },
    );
    assert!(
        prose(&application).contains("Enter try again · Esc back"),
        "{}",
        prose(&application)
    );
    push(
        &mut application,
        2,
        vec![with_login(
            relay(COMPANY),
            RelayLogin {
                attempt: uuid::Uuid::from_u128(2),
                instructions: Some(shaman_protocol::RelayLoginInstructions {
                    verification_uri: VISIT.to_owned(),
                    user_code: LATER_CODE.to_owned(),
                }),
                ..pending()
            },
        )],
    );
    let (again, _) = redemption(press(&mut application, KeyCode::Enter));
    followed_at(refused_for_login(&mut application, again), COMPANY);
    assert!(
        prose(&application).contains(LATER_CODE),
        "{}",
        prose(&application)
    );
}

#[test]
fn a_login_restored_from_another_server_of_the_account_carries_the_redemption_on() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
    followed_at(begun(&mut application, beginning, pending()), COMPANY);

    push(&mut application, 2, vec![logged_in(COMPANY)]);
    confirm_after_login(&mut application);
}

#[test]
fn a_direct_way_is_tried_first_and_no_login_begins_where_one_carried_the_redemption() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (request, redemption) = pair(
        &mut application,
        vec![direct(), Way::Relay(COMPANY.to_owned())],
    );
    assert_eq!(
        redemption.ways,
        vec![direct(), Way::Relay(COMPANY.to_owned())],
        "the redemption is asked first, whatever the relay needs"
    );
    redeemed(&mut application, request);
    assert!(
        prose(&application).contains("Paired remotes"),
        "{}",
        prose(&application)
    );

    // Refused for any other reason, nothing is logged in at.
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (request, _) = pair(
        &mut application,
        vec![direct(), Way::Relay(COMPANY.to_owned())],
    );
    assert_eq!(
        application
            .handle_event(ApplicationEvent::InviteRedemptionFailed {
                request,
                error: "could not reach an offered address with the invite's pinned key".to_owned(),
                login_needed_at: None,
                identity_problem: None,
            })
            .expect("take the refusal"),
        ApplicationTransition::Continue
    );
    let shown = prose(&application);
    assert!(shown.contains("Configure remote"), "{shown}");
    assert!(
        shown.contains("could not reach an offered address with the invite's pinned key"),
        "{shown}"
    );
}

#[test]
fn a_refusal_under_different_accounts_is_said_on_the_step_that_failed_in_words_to_act_on() {
    for width in [80, 48] {
        let mut application = super::support::access_application();
        push(&mut application, 1, vec![relay(COMPANY)]);
        let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
        let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
        let follower = followed_at(begun(&mut application, beginning, pending()), COMPANY);
        settle(&mut application, follower, done(pending()));
        let (second, _) = confirm_after_login(&mut application);

        application
            .handle_event(ApplicationEvent::InviteRedemptionFailed {
                request: second,
                error: DIFFERENT_ACCOUNTS.to_owned(),
                login_needed_at: None,
                identity_problem: None,
            })
            .expect("take the refusal");
        let shown = prose_at(&application, width);
        assert!(shown.contains("Configure remote"), "{shown}");
        assert!(
            shown.contains(DIFFERENT_ACCOUNTS),
            "the refusal is wrapped whole at {width} columns: {shown}"
        );
        assert!(
            application.take_relay_retries().is_empty(),
            "nothing is logged in at for it"
        );
        // And the redemption can be asked again from there.
        redemption(press(&mut application, KeyCode::Enter));
    }
}

#[test]
fn late_answers_to_a_redemption_or_a_login_left_behind_move_nothing() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
    press(&mut application, KeyCode::Esc);
    assert_eq!(
        begun(&mut application, beginning, pending()),
        ApplicationTransition::Continue,
        "a login begun for a step the reader left is not followed from it"
    );
    let shown = prose(&application);
    assert!(shown.contains("Configure remote"), "{shown}");
    assert!(!shown.contains(CODE), "{shown}");

    // A redemption the reader moved past lands nowhere.
    let (second, _) = redemption(press(&mut application, KeyCode::Enter));
    press(&mut application, KeyCode::Esc);
    let (third, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    redeemed(&mut application, second);
    assert!(
        prose(&application).contains("Pairing remote…"),
        "{}",
        prose(&application)
    );
    refused_for_login(&mut application, second);
    assert!(
        prose(&application).contains("Pairing remote…"),
        "{}",
        prose(&application)
    );
    redeemed(&mut application, third);
    assert!(
        prose(&application).contains("Paired remotes"),
        "{}",
        prose(&application)
    );
}

#[test]
fn the_login_a_redemption_waits_on_is_copied_by_the_relay_logins_own_commands() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
    begun(&mut application, beginning, pending());
    assert_eq!(
        invoke(&mut application, SemanticCommandId::RelayCopyAddress),
        ApplicationTransition::CopyToClipboard(VISIT.into())
    );
    assert_eq!(
        invoke(&mut application, SemanticCommandId::RelayCopyCode),
        ApplicationTransition::CopyToClipboard(CODE.into())
    );

    // However narrow, the code and the keys stay in the box.
    let narrow = prose_at(&application, 40);
    assert!(narrow.contains(CODE), "{narrow}");
    assert!(
        narrow.contains("a copy address · c copy code · Esc back"),
        "{narrow}"
    );
}

// Seeing every way an Invite offers, whole, before trusting it.

/// A Relay's address long enough to wrap however wide the box, whose
/// registrable domain — the part that says who controls it — comes last.
const LONG: &str =
    "https://relay.company.example.a-rather-long-label-before-the-real-one.evil.example";

#[test]
fn the_invite_preview_shows_each_relays_whole_address_however_narrow() {
    for width in [80, 48, 40] {
        let mut application = super::support::access_application();
        push(&mut application, 1, Vec::new());
        begin_pairing(&mut application);
        preview(
            &mut application,
            vec![direct(), Way::Relay(LONG.to_owned())],
        );

        let shown = boxed_rows_sized(&application, width, 48).concat();
        assert!(
            shown.contains(LONG),
            "the whole address is shown at {width} columns, never shortened: {shown}"
        );
        assert!(
            boxed_rows_sized(&application, width, 48)
                .join(" ")
                .contains("login needed"),
            "{}",
            boxed_rows_sized(&application, width, 48).join(" ")
        );
        assert!(
            !boxed_rows_sized(&application, width, 48)
                .join(" ")
                .contains('…'),
            "{}",
            boxed_rows_sized(&application, width, 48).join(" ")
        );
        assert!(
            boxed_rows_sized(&application, width, 48)
                .join(" ")
                .contains("Enter verify · y copy fingerprint · Esc cancel"),
            "{}",
            boxed_rows_sized(&application, width, 48).join(" ")
        );

        // And as the Remote's ways are ordered, once it is trusted.
        prepare_after_confirm(&mut application);
        let shown = unbroken_at(&application, width);
        assert!(shown.contains("Configure remote"), "{shown}");
        assert!(
            shown.contains(LONG),
            "the whole address is shown at {width} columns: {shown}"
        );
        assert!(!shown.contains('…'), "{shown}");
    }
}

#[test]
fn every_way_an_invite_offers_can_be_read_before_it_is_trusted() {
    let mut ways = (1..=20)
        .map(|last| Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, last), 7777))))
        .collect::<Vec<_>>();
    ways.push(Way::Relay(COMPANY.to_owned()));
    let mut application = super::support::access_application();
    push(&mut application, 1, Vec::new());
    begin_pairing(&mut application);
    preview(&mut application, ways);

    let shown = prose(&application);
    assert!(
        !shown.contains(COMPANY),
        "more ways than fit, so the relay offered last is out of view: {shown}"
    );
    assert!(!shown.contains("… and"), "{shown}");
    assert!(
        shown.contains("↓ more below")
            && shown.contains("↑↓ scroll · Enter verify · y copy fingerprint · Esc cancel"),
        "and the reader is told so, and how to see it: {shown}"
    );
    for _ in 0..30 {
        press(&mut application, KeyCode::Down);
    }
    let shown = prose(&application);
    assert!(
        shown.contains(&format!("Relay {COMPANY} · login needed")),
        "every way can be scrolled to before it is trusted: {shown}"
    );
    assert!(shown.contains("↑ more above"), "{shown}");
    assert!(
        shown.contains("Enter verify · y copy fingerprint · Esc cancel"),
        "the keys stay in view: {shown}"
    );
    for _ in 0..30 {
        press(&mut application, KeyCode::Up);
    }
    assert!(
        prose(&application).contains("Fingerprint"),
        "{}",
        prose(&application)
    );
    prepare_after_confirm(&mut application);
    assert!(
        prose(&application).contains("Configure remote"),
        "{}",
        prose(&application)
    );
}

#[test]
fn the_relay_being_added_and_logged_in_at_is_shown_by_its_whole_address() {
    let mut application = super::support::access_application();
    push(&mut application, 1, Vec::new());
    begin_pairing(&mut application);
    preview(&mut application, vec![Way::Relay(LONG.to_owned())]);
    prepare_after_confirm(&mut application);
    let (request, _) = redemption(press(&mut application, KeyCode::Enter));
    assert_eq!(
        refused_for_login_at(&mut application, request, LONG),
        ApplicationTransition::Continue
    );
    assert!(prose(&application).contains("add and log in"));
    let ApplicationTransition::AddRelay { request, .. } = press(&mut application, KeyCode::Enter)
    else {
        panic!("a relay the server holds no entry for is added first");
    };
    let adding = unbroken_at(&application, 40);
    assert!(adding.contains(LONG), "{adding}");
    assert!(adding.contains("Adding relay…"), "{adding}");

    let beginning = beginning(
        application
            .handle_event(ApplicationEvent::RelayAdded {
                request,
                relay: relay(LONG),
            })
            .expect("take the added relay"),
        LONG,
    );
    assert!(
        unbroken_at(&application, 40).contains(LONG),
        "{}",
        unbroken_at(&application, 40)
    );
    begun(&mut application, beginning, pending());
    let shown = unbroken_at(&application, 40);
    assert!(shown.contains(LONG), "{shown}");
    assert!(shown.contains(CODE), "{shown}");
}

#[test]
fn the_relay_list_shows_each_relays_whole_address_however_narrow() {
    let mut application = serving_application(true);
    push(&mut application, 1, vec![logged_in(LONG)]);
    let listing = open_relays(&mut application);
    list(&mut application, listing, 1, vec![logged_in(LONG)]);
    for width in [80, 40] {
        let shown = unbroken_at(&application, width);
        assert!(
            shown.contains(LONG),
            "the whole address is listed at {width} columns: {shown}"
        );
        assert!(
            prose_at(&application, width).contains("Logged in as octocat (github)"),
            "{}",
            prose_at(&application, width)
        );
    }
}

// A Login restored while the redemption waits on one.

#[test]
fn a_login_restored_while_its_login_is_being_begun_carries_the_redemption_on_and_shows_no_code() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let beginning = beginning(refused_for_login(&mut application, first), COMPANY);

    // Another Server of the Account restores the Login before the Server
    // answers the login begun here.
    push(&mut application, 2, vec![logged_in(COMPANY)]);
    let (second, _) = confirm_after_login(&mut application);
    assert_eq!(
        begun(&mut application, beginning, pending()),
        ApplicationTransition::Continue,
        "the login begun meanwhile is not followed from here"
    );
    let shown = prose(&application);
    assert!(!shown.contains(CODE), "{shown}");
    assert!(shown.contains("Pairing remote…"), "{shown}");
    assert!(
        application.take_relay_retries().is_empty(),
        "carried on once"
    );
    redeemed(&mut application, second);
}

/// The Server, deciding with the entry held, finds another Client's login formed
/// the Login the redemption waited on: it carries on, and no code is shown.
#[test]
fn a_login_the_server_finds_standing_as_it_is_asked_carries_the_redemption_on() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let request = beginning(refused_for_login(&mut application, first), COMPANY);
    let ApplicationTransition::Continue = application
        .handle_event(ApplicationEvent::RelayLoginStands {
            request,
            relay: Box::new(logged_in(COMPANY)),
        })
        .expect("take the login that stands")
    else {
        panic!("login must stop at review");
    };
    assert!(!prose(&application).contains(CODE));
}

/// `/serve`'s row, asked to log in, is answered by another Client's login under
/// way as by its own, and by a Login that stands with what the row then says.
#[test]
fn a_rows_login_shows_one_found_under_way_and_says_of_one_found_standing() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    let request = beginning(press(&mut application, KeyCode::Char(' ')), COMPANY);
    followed_at(begun(&mut application, request, pending()), COMPANY);
    let shown = prose(&application);
    assert!(shown.contains(VISIT) && shown.contains(CODE), "{shown}");

    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    let request = beginning(press(&mut application, KeyCode::Char(' ')), COMPANY);
    let ApplicationTransition::ListRelays(refresh) = application
        .handle_event(ApplicationEvent::RelayLoginStands {
            request,
            relay: Box::new(serving_through(logged_in(COMPANY))),
        })
        .expect("take the login that stands")
    else {
        panic!("how the relay stands is asked for afresh");
    };
    list(
        &mut application,
        refresh,
        2,
        vec![serving_through(logged_in(COMPANY))],
    );
    let shown = prose(&application);
    assert!(
        shown.contains(&format!("{COMPANY} needs no login")),
        "{shown}"
    );
    assert!(shown.contains("[x]"), "offered now: {shown}");
}

#[test]
fn a_login_restored_while_its_relay_is_being_added_carries_the_redemption_on() {
    let mut application = super::support::access_application();
    push(&mut application, 1, Vec::new());
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    assert_eq!(
        refused_for_login(&mut application, first),
        ApplicationTransition::Continue
    );
    assert!(prose(&application).contains("add and log in"));
    let ApplicationTransition::AddRelay { request, .. } = press(&mut application, KeyCode::Enter)
    else {
        panic!("a relay the server holds no entry for is added first");
    };
    push(&mut application, 2, vec![logged_in(COMPANY)]);
    confirm_after_login(&mut application);
    assert!(
        !matches!(
            application
                .handle_event(ApplicationEvent::RelayAdded {
                    request,
                    relay: relay(COMPANY),
                })
                .expect("take the added relay"),
            ApplicationTransition::BeginRelayLogin { .. }
        ),
        "no login is begun for a redemption already carried on"
    );
    assert!(application.take_relay_retries().is_empty());
}

#[test]
fn a_login_the_client_already_hears_stands_carries_the_redemption_on_at_once() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, redemption_asked) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    // The Login was restored between the Server refusing and this Client
    // hearing of it.
    push(&mut application, 2, vec![logged_in(COMPANY)]);
    assert_eq!(
        refused_for_login(&mut application, first),
        ApplicationTransition::Continue
    );
    let (second, again) = confirm_after_login(&mut application);
    assert_ne!(first, second);
    assert_eq!(again, redemption_asked);
}

// A follower that ends on a later login.

#[test]
fn a_follower_that_ends_on_a_later_login_never_leaves_the_redemption_waiting() {
    for (later, succeeded) in [
        (
            RelayLogin {
                attempt: uuid::Uuid::from_u128(2),
                instructions: Some(shaman_protocol::RelayLoginInstructions {
                    verification_uri: VISIT.to_owned(),
                    user_code: LATER_CODE.to_owned(),
                }),
                outcome: RelayLoginOutcome::Refused {
                    reason: RelayLoginRefusal::Expired,
                    message: "nobody finished the login before it expired".to_owned(),
                },
            },
            false,
        ),
        (
            done(RelayLogin {
                attempt: uuid::Uuid::from_u128(2),
                instructions: Some(shaman_protocol::RelayLoginInstructions {
                    verification_uri: VISIT.to_owned(),
                    user_code: LATER_CODE.to_owned(),
                }),
                ..pending()
            }),
            true,
        ),
    ] {
        let mut application = super::support::access_application();
        push(&mut application, 1, vec![relay(COMPANY)]);
        let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
        let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
        let follower = followed_at(begun(&mut application, beginning, pending()), COMPANY);

        // Another Client began a later login there before this follower
        // reached the Server, which it followed in its place.
        settle(&mut application, follower, later);
        let shown = prose(&application);
        assert!(
            !shown.contains("Waiting for the login…"),
            "nothing is left waiting on a login no follower follows: {shown}"
        );
        if succeeded {
            assert!(application.take_relay_retries().is_empty());
            assert!(shown.contains("replaced this one"), "{shown}");
        } else {
            assert!(
                shown.contains(&format!(
                    "Another login begun at {COMPANY} replaced this one. The login at {COMPANY} \
                     ended: nobody finished the login before it expired"
                )),
                "{shown}"
            );
            assert!(shown.contains("Enter try again · Esc back"), "{shown}");
            redemption(press(&mut application, KeyCode::Enter));
        }
    }
}

// `/serve` keeps the keys on the way they were on.

#[test]
fn a_relay_a_push_removes_above_the_keys_leaves_them_on_the_way_they_were_on() {
    let mut application = serving_application(true);
    let a = "https://a.example.com";
    let b = "https://b.example.com";
    let c = "https://c.example.com";
    let offered = |address: &str| serving_through(logged_in(address));
    push(
        &mut application,
        1,
        vec![offered(a), offered(b), offered(c)],
    );
    open_serve(&mut application, vec![direct()]);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);

    // Another Client removes the Relay above the one the keys are on.
    push(&mut application, 2, vec![offered(b), offered(c)]);
    press(&mut application, KeyCode::Char(' '));
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    // The withdrawn selection remains at the end until cleared.
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Char(' '));
    let (_, asked) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(
        asked.ways,
        vec![direct(), Way::Relay(c.to_owned())],
        "Space left out the way the keys were on, not the one that moved under them"
    );

    // Where the selected way itself goes, focus follows it to its recovery row.
    let mut application = serving_application(true);
    push(
        &mut application,
        1,
        vec![offered(a), offered(b), offered(c)],
    );
    open_serve(&mut application, vec![direct()]);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    push(&mut application, 2, vec![offered(a), offered(c)]);
    press(&mut application, KeyCode::Char(' '));
    let (_, asked) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(
        asked.ways,
        vec![direct(), Way::Relay(a.to_owned()), Way::Relay(c.to_owned())]
    );
}

// Answers the reader has moved past.

#[test]
fn a_late_preview_lands_nowhere() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    begin_pairing_with(&mut application, "shaman-v1-first");
    let first = inspecting(press(&mut application, KeyCode::Enter), "shaman-v1-first");
    press(&mut application, KeyCode::Esc);
    let (second, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let beginning = beginning(refused_for_login(&mut application, second), COMPANY);
    begun(&mut application, beginning, pending());

    // The preview of the Invite pasted first answers at last.
    previewed(
        &mut application,
        first,
        "shaman-v1-first",
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
        vec![direct()],
    );
    application
        .handle_event(ApplicationEvent::InvitePreviewFailed {
            request: first,
            invite: "shaman-v1-first".to_owned().into(),
            error: "Invite is malformed".to_owned(),
        })
        .expect("take the late refusal");
    let shown = prose(&application);
    assert!(
        shown.contains(CODE) && shown.contains("Waiting for the login…"),
        "the login the redemption waits on stands: {shown}"
    );
    assert!(!shown.contains("ffffffff"), "{shown}");
    assert!(!shown.contains("Invite is malformed"), "{shown}");
}

#[test]
fn a_late_serving_preparation_lands_nowhere() {
    let mut application = serving_application(true);
    let first = begin_serving(&mut application);
    press(&mut application, KeyCode::Esc);
    prepared(&mut application, first, vec![direct()]);
    assert!(
        !prose(&application).contains("Choose invite addresses"),
        "a closed picker stays closed: {}",
        prose(&application)
    );

    let second = begin_serving(&mut application);
    let other = Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 9), 7777)));
    prepared(&mut application, second, vec![direct(), other.clone()]);
    press(&mut application, KeyCode::Char(' '));
    prepared(&mut application, first, vec![direct(), other.clone()]);
    application
        .handle_event(ApplicationEvent::ServingPreparationFailed {
            request: first,
            error: "could not list the machine's addresses".to_owned(),
            identity_problem: None,
        })
        .expect("take the late failure");
    let shown = prose(&application);
    assert!(
        shown.contains("[ ] Automatic direct ways (omitted from this invite)"),
        "what the reader left out stays left out: {shown}"
    );
    assert!(!shown.contains("could not list"), "{shown}");
}

// A long refusal on the Remote's details.

#[test]
fn a_long_refusal_on_the_remotes_details_reads_whole_with_the_keys_in_view() {
    let account = "a-thirty-nine-character-github-username";
    assert_eq!(account.len(), 39);
    let refusal = format!(
        "this server is logged in at the relay at {LONG} as {account} (github), and the server \
         it would reach there under another account; a relay joins only servers logged in \
         under the same one, so log this server in there as the user that server is logged in \
         as, or pair the two directly"
    );
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![logged_in(LONG)]);
    begin_pairing(&mut application);
    preview(&mut application, vec![Way::Relay(LONG.to_owned())]);
    prepare_after_confirm(&mut application);
    let (request, _) = redemption(press(&mut application, KeyCode::Enter));
    application
        .handle_event(ApplicationEvent::InviteRedemptionFailed {
            request,
            error: refusal.clone(),
            login_needed_at: None,
            identity_problem: None,
        })
        .expect("take the refusal");

    let keys = "↑↓ move · Shift+↑↓ reorder · Tab field · Enter pair · Esc cancel";
    let shown = prose_at(&application, 40);
    assert!(shown.contains("this server is logged in at"), "{shown}");
    assert!(shown.contains(keys), "the keys stay in view: {shown}");
    assert!(shown.contains("PgUp/PgDn"), "and how to read on: {shown}");
    assert!(!shown.contains("or pair the two directly"), "{shown}");

    let mut read = vec![shown];
    for _ in 0..20 {
        press_with_no_frame(&mut application, KeyCode::PageDown);
        read.push(prose_at(&application, 40));
    }
    let end = read.last().expect("read at least once");
    assert!(
        end.contains("or pair the two directly"),
        "the refusal's last instruction is reached: {end}"
    );
    assert!(end.contains(keys), "the keys stay in view: {end}");
    press_with_no_frame(&mut application, KeyCode::PageUp);
    for _ in 0..20 {
        press_with_no_frame(&mut application, KeyCode::PageUp);
    }
    assert!(
        prose_at(&application, 40).contains("this server is logged in at"),
        "{}",
        prose_at(&application, 40)
    );
}

// No login is begun again for a redemption already carried on.

#[test]
fn a_redemption_carried_on_and_refused_for_a_login_again_stops_rather_than_log_in_again() {
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let beginning = beginning(refused_for_login(&mut application, first), COMPANY);
    let follower = followed_at(begun(&mut application, beginning, pending()), COMPANY);
    settle(&mut application, follower, done(pending()));
    let (second, _) = confirm_after_login(&mut application);

    assert_eq!(
        refused_for_login(&mut application, second),
        ApplicationTransition::Continue,
        "no login begins a second time on its own"
    );
    let shown = prose(&application);
    assert!(
        shown.contains(&format!("Pairing was refused again: {NO_LOGIN}")),
        "{shown}"
    );
    assert!(shown.contains("Enter try again · Esc back"), "{shown}");

    // Tried again by the reader, the redemption logs in anew.
    let (third, _) = redemption(press(&mut application, KeyCode::Enter));
    beginning_at(refused_for_login(&mut application, third), COMPANY);
}

#[test]
fn a_login_done_once_the_reader_left_it_says_the_invite_now_pairs() {
    // The reader stepped back to the Remote's details.
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let begin = beginning(refused_for_login(&mut application, first), COMPANY);
    let follower = followed_at(begun(&mut application, begin, pending()), COMPANY);
    press(&mut application, KeyCode::Esc);
    settle(&mut application, follower, done(pending()));
    let shown = prose(&application);
    assert!(
        shown.contains(&format!(
            "Logged in at {COMPANY}; Enter pairs through it now"
        )),
        "{shown}"
    );
    assert!(!shown.contains(NO_LOGIN), "{shown}");
    assert!(
        application.take_relay_retries().is_empty(),
        "the reader stepped back, so nothing pairs without them"
    );

    // The reader closed the overlay altogether.
    let mut application = super::support::access_application();
    push(&mut application, 1, vec![relay(COMPANY)]);
    let (first, _) = pair(&mut application, vec![Way::Relay(COMPANY.to_owned())]);
    let begin = beginning(refused_for_login(&mut application, first), COMPANY);
    let follower = followed_at(begun(&mut application, begin, pending()), COMPANY);
    press(&mut application, KeyCode::Esc);
    press(&mut application, KeyCode::Esc);
    settle(&mut application, follower, done(pending()));
    type_terminal_text(&mut application, "/pair");
    press(&mut application, KeyCode::Enter);
    let shown = prose(&application);
    assert!(shown.contains("Paste invite"), "{shown}");
    assert!(
        shown.contains(&format!(
            "Logged in at {COMPANY}; paste the invite again to pair through it"
        )),
        "{shown}"
    );
}

// Putting a Relay right from `/serve`.

/// A Client Serving at the machine's address, with `/serve` open on `relays`
/// and the keys on the first of them.
fn serve_on(relays: Vec<Relay>) -> Application {
    let mut application = serving_application(true);
    push(&mut application, 1, relays);
    open_serve(&mut application, vec![direct()]);
    press(&mut application, KeyCode::Down);
    application
}

/// Has the listing `transition` asks for land at `revision`, showing `relays`.
fn relisted(
    application: &mut Application,
    transition: ApplicationTransition,
    revision: u64,
    relays: Vec<Relay>,
) {
    let ApplicationTransition::ListRelays(request) = transition else {
        panic!("expected the relays listed afresh, got {transition:?}");
    };
    list(application, request, revision, relays);
}

/// Has the login `follower` follows end as `login`, answering what that asks
/// of the Server.
fn settled(
    application: &mut Application,
    follower: RelayRequest,
    login: RelayLogin,
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::RelayLoginSettled {
            request: follower,
            login,
        })
        .expect("take how the login ended")
}

/// Presses Space on the Relay the keys are on, at `address`, and has the
/// Server begin `login` there, answering what follows it.
fn log_in_from_serve(
    application: &mut Application,
    address: &str,
    login: RelayLogin,
) -> RelayRequest {
    let request = beginning(press(application, KeyCode::Char(' ')), address);
    followed_at(begun(application, request, login), address)
}

/// The addition `transition` asks for, of the Relay at `address`.
fn addition(transition: ApplicationTransition, address: &str) -> RelayRequest {
    match transition {
        ApplicationTransition::AddRelay {
            request,
            address: asked,
        } if asked == address => request,
        other => panic!("expected the relay at {address} added, got {other:?}"),
    }
}

fn refused(login: RelayLogin, reason: RelayLoginRefusal) -> RelayLogin {
    RelayLogin {
        outcome: RelayLoginOutcome::Refused {
            reason,
            message: "the relay does not admit this account".to_owned(),
        },
        ..login
    }
}

const NOT_ADMITTED: &str =
    "You are not admitted to https://relay.company.example; ask the relay's operator to admit you";
const REACHABLE: &str = "Serving through it makes this machine reachable through this relay";
const NO_RELAY: &str = "This server holds no relay; press a to add one";

#[test]
fn space_on_a_row_needing_a_login_begins_it_in_place_and_the_row_is_offered_once_it_is_done() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    assert!(
        prose(&application).contains("Space log in"),
        "the keys say what Space does on this row: {}",
        prose(&application)
    );

    let request = beginning(press(&mut application, KeyCode::Char(' ')), COMPANY);
    let waiting = prose(&application);
    assert!(waiting.contains("Beginning login"), "{waiting}");
    assert!(
        rendered_application_rows(&application)
            .iter()
            .any(|row| row.contains("┌ Serve ")),
        "the reader is still in /serve"
    );

    // The login is followed by what follows every other.
    followed_at(begun(&mut application, request, pending()), COMPANY);
    let shown = prose(&application);
    assert!(shown.contains(&format!("Log in at {COMPANY}")), "{shown}");
    assert!(shown.contains(VISIT) && shown.contains(CODE), "{shown}");
    assert!(shown.contains("a copy address · c copy code"), "{shown}");

    // `a` copies the address here: adding a Relay is the picker's key.
    assert_eq!(
        press(&mut application, KeyCode::Char('a')),
        ApplicationTransition::CopyToClipboard(VISIT.to_owned().into())
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::CopyToClipboard(CODE.to_owned().into())
    );
    assert!(prose(&application).contains(CODE));
}

#[test]
fn a_login_done_in_place_leaves_the_newly_eligible_relay_unchecked() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    let follower = log_in_from_serve(&mut application, COMPANY, pending());

    let asked = settled(&mut application, follower, done(pending()));
    relisted(
        &mut application,
        asked,
        2,
        vec![serving_through(logged_in(COMPANY))],
    );

    let shown = prose(&application);
    assert!(shown.contains("Choose invite addresses"), "{shown}");
    assert!(shown.contains(&format!("[ ] Relay {COMPANY}")), "{shown}");
    assert!(
        shown.contains(&format!("Logged in at {COMPANY} as octocat")),
        "{shown}"
    );
    press(&mut application, KeyCode::Char(' '));
    let (_, asked) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(
        asked.ways,
        vec![direct(), Way::Relay(COMPANY.to_owned())],
        "the relay put right is offered with the rest"
    );
}

/// What was begun from the picker goes back to the picker, never to the list
/// the reader did not open — and the list opened afterwards is the list.
#[test]
fn relay_opened_after_a_relay_was_put_right_from_serve_is_the_list_as_ever() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    let follower = log_in_from_serve(&mut application, COMPANY, pending());
    let asked = settled(&mut application, follower, done(pending()));
    relisted(
        &mut application,
        asked,
        2,
        vec![serving_through(logged_in(COMPANY))],
    );
    press(&mut application, KeyCode::Esc);
    press(&mut application, KeyCode::Esc);
    assert!(!prose(&application).contains("Choose invite addresses"));

    let request = open_relays(&mut application);
    list(
        &mut application,
        request,
        3,
        vec![serving_through(relay(COMPANY))],
    );
    assert!(prose(&application).contains("Relays"));
    let beginning_request = beginning(press(&mut application, KeyCode::Enter), COMPANY);
    let follower = followed_at(
        begun(&mut application, beginning_request, pending()),
        COMPANY,
    );
    settled(&mut application, follower, done(pending()));
    let shown = prose(&application);
    assert!(
        shown.contains(&format!("Logged in at {COMPANY} as octocat")) && shown.contains("x remove"),
        "a login begun in /relay returns to the list: {shown}"
    );
}

#[test]
fn leaving_serve_during_a_login_leaves_it_under_way_and_reopening_serve_finds_it() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    let follower = log_in_from_serve(&mut application, COMPANY, pending());
    push(
        &mut application,
        2,
        vec![with_login(serving_through(relay(COMPANY)), pending())],
    );

    // Esc steps back to the picker, whose row says where the login stands.
    press(&mut application, KeyCode::Esc);
    let shown = prose(&application);
    assert!(shown.contains("Choose invite addresses"), "{shown}");
    assert!(shown.contains("Login in progress"), "{shown}");
    assert!(shown.contains("Space show login"), "{shown}");

    // Esc again closes /serve, and reopening finds the same login: shown
    // again, and neither begun afresh nor followed twice.
    press(&mut application, KeyCode::Esc);
    open_serve(&mut application, vec![direct()]);
    press(&mut application, KeyCode::Down);
    assert!(
        prose(&application).contains("Login in progress"),
        "{}",
        prose(&application)
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue,
        "the login already followed is not begun or followed again"
    );
    assert!(prose(&application).contains(CODE));
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::CopyToClipboard(CODE.to_owned().into())
    );

    // It ends as ever, and the row is put right.
    let asked = settled(&mut application, follower, done(pending()));
    relisted(
        &mut application,
        asked,
        3,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );
}

#[test]
fn a_login_left_in_serve_is_found_by_relay() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    log_in_from_serve(&mut application, COMPANY, pending());
    // Out of the login, the picker, and the view beneath it.
    for _ in 0..3 {
        press(&mut application, KeyCode::Esc);
    }

    let request = open_relays(&mut application);
    let landed = application
        .handle_event(ApplicationEvent::RelaysListed {
            request,
            listing: RelayListing {
                instance: SERVER,
                revision: 2,
                relays: vec![with_login(serving_through(relay(COMPANY)), pending())],
            },
        })
        .expect("list the relays");
    assert_eq!(
        landed,
        ApplicationTransition::Continue,
        "/relay does not follow again the login /serve follows"
    );
    assert!(
        prose(&application).contains("Login in progress"),
        "{}",
        prose(&application)
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(prose(&application).contains(CODE));
}

#[test]
fn a_login_left_in_relay_is_found_by_serve() {
    let mut application = serving_application(true);
    let request = open_relays(&mut application);
    list(
        &mut application,
        request,
        1,
        vec![serving_through(relay(COMPANY))],
    );
    let request = beginning(press(&mut application, KeyCode::Enter), COMPANY);
    followed_at(begun(&mut application, request, pending()), COMPANY);
    press(&mut application, KeyCode::Esc);
    press(&mut application, KeyCode::Esc);

    open_serve(&mut application, vec![direct()]);
    press(&mut application, KeyCode::Down);
    let shown = prose(&application);
    assert!(shown.contains("Login in progress"), "{shown}");
    assert_eq!(
        press(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue,
        "the login /relay began is shown, not begun again"
    );
    assert!(prose(&application).contains(CODE));
}

/// A login begun by another Client, which nothing here follows yet, is
/// followed once the reader is shown it.
#[test]
fn a_login_another_client_began_is_shown_and_followed_from_serve() {
    let mut application = serve_on(vec![with_login(serving_through(relay(COMPANY)), pending())]);
    let follower = followed_at(press(&mut application, KeyCode::Char(' ')), COMPANY);
    assert!(prose(&application).contains(CODE));

    let asked = settled(&mut application, follower, done(pending()));
    relisted(
        &mut application,
        asked,
        2,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );
}

/// A picture showing the login done ends the display as the follower's answer
/// would: pictures and followers cross either way.
#[test]
fn a_picture_showing_the_login_done_returns_the_display_to_the_picker() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    let follower = log_in_from_serve(&mut application, COMPANY, pending());
    push(
        &mut application,
        2,
        vec![with_login(serving_through(relay(COMPANY)), pending())],
    );
    assert!(
        prose(&application).contains(&format!("Log in at {COMPANY}")),
        "a picture of the login still under way leaves it on display"
    );

    push(
        &mut application,
        3,
        vec![with_login(
            serving_through(logged_in(COMPANY)),
            done(pending()),
        )],
    );
    let shown = prose(&application);
    assert!(shown.contains(&format!("[ ] Relay {COMPANY}")), "{shown}");

    // The follower's answer, arriving after, moves nothing on screen.
    assert_eq!(
        settled(&mut application, follower, done(pending())),
        ApplicationTransition::Continue
    );
    assert!(prose(&application).contains(&format!("[ ] Relay {COMPANY}")));
}

#[test]
fn space_on_a_row_not_served_through_turns_it_on_having_said_what_that_does() {
    let mut application = serve_on(vec![logged_in(COMPANY)]);
    let before = prose(&application);
    assert!(
        before.contains(&format!("[-] Relay {COMPANY} · not served through")),
        "{before}"
    );
    assert!(
        before.contains(REACHABLE),
        "the row says what the key does before it is pressed: {before}"
    );
    assert!(before.contains("Space Serve through"), "{before}");

    let request = serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
    assert!(
        prose(&application).contains("Turning serve through on"),
        "{}",
        prose(&application)
    );
    let asked = chosen(
        &mut application,
        request,
        serving_through(logged_in(COMPANY)),
    );
    relisted(
        &mut application,
        asked,
        2,
        vec![serving_through(logged_in(COMPANY))],
    );

    let shown = prose(&application);
    assert!(shown.contains(&format!("[ ] Relay {COMPANY}")), "{shown}");
    assert!(
        !shown.contains(REACHABLE),
        "a relay served through is no longer offered that: {shown}"
    );
    let (_, asked) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(asked.ways, vec![direct()]);
}

#[test]
fn what_serving_through_does_is_said_whole_however_narrow_the_box() {
    let application = serve_on(vec![logged_in(COMPANY)]);
    for width in [80, 48, 30] {
        assert!(
            prose_at(&application, width).contains(REACHABLE),
            "at {width} columns: {}",
            prose_at(&application, width)
        );
    }
}

/// Each step is its own press: the login ending asks nothing of Serving
/// through, and the row then says what the second press does before it is
/// made.
#[test]
fn a_relay_needing_both_takes_a_key_for_the_login_and_another_to_serve_through_it() {
    let mut application = serve_on(vec![relay(COMPANY)]);
    assert!(
        prose(&application).contains(&format!("[-] Relay {COMPANY} · login needed")),
        "{}",
        prose(&application)
    );
    let follower = log_in_from_serve(&mut application, COMPANY, pending());

    let asked = settled(&mut application, follower, done(pending()));
    assert!(
        matches!(asked, ApplicationTransition::ListRelays(_)),
        "the login ending asks only for the relays afresh: {asked:?}"
    );
    relisted(&mut application, asked, 2, vec![logged_in(COMPANY)]);

    let shown = prose(&application);
    assert!(
        shown.contains(&format!("[-] Relay {COMPANY} · not served through"))
            && shown.contains(REACHABLE),
        "{shown}"
    );
    let (_, asked) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(
        asked.ways,
        vec![direct()],
        "a login alone offers nothing through the relay"
    );
}

#[test]
fn a_relay_needing_both_serves_through_only_on_the_second_press() {
    let mut application = serve_on(vec![relay(COMPANY)]);
    let follower = log_in_from_serve(&mut application, COMPANY, pending());
    let asked = settled(&mut application, follower, done(pending()));
    relisted(&mut application, asked, 2, vec![logged_in(COMPANY)]);

    let request = serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
    let asked = chosen(
        &mut application,
        request,
        serving_through(logged_in(COMPANY)),
    );
    relisted(
        &mut application,
        asked,
        3,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );
}

/// Serving through is a key on a row naming the Relay and nothing else: the
/// command acts only on the row it is aimed at, and only where that row wants
/// it.
#[test]
fn the_commands_act_only_on_a_row_that_wants_them() {
    let mut application = serve_on(vec![
        serving_through(logged_in(COMPANY)),
        relay(HOME),
        logged_in(OTHER),
    ]);
    // On a Relay offered already.
    for command in [
        SemanticCommandId::ServeRelayServeThrough,
        SemanticCommandId::ServeRelayLogin,
    ] {
        assert_eq!(
            invoke(&mut application, command),
            ApplicationTransition::Continue,
            "{command:?} on a relay offered already"
        );
    }
    // On one needing a login, Serving through is not what is wanted first.
    press(&mut application, KeyCode::Down);
    assert_eq!(
        invoke(&mut application, SemanticCommandId::ServeRelayServeThrough),
        ApplicationTransition::Continue
    );
    beginning(
        invoke(&mut application, SemanticCommandId::ServeRelayLogin),
        HOME,
    );
    press(&mut application, KeyCode::Esc);
    // And on one logged in at, no login is wanted.
    let mut application = serve_on(vec![logged_in(OTHER)]);
    assert_eq!(
        invoke(&mut application, SemanticCommandId::ServeRelayLogin),
        ApplicationTransition::Continue
    );
    serve_through(
        invoke(&mut application, SemanticCommandId::ServeRelayServeThrough),
        OTHER,
        true,
    );
}

#[test]
fn the_serve_rows_actions_are_semantic_commands() {
    assert_eq!(
        SemanticCommandId::ServeRelayLogin.as_str(),
        "serve.relay.login"
    );
    assert_eq!(
        SemanticCommandId::ServeRelayServeThrough.as_str(),
        "serve.relay.serve-through"
    );
    assert_eq!(SemanticCommandId::ServeRelayAdd.as_str(), "serve.relay.add");

    let mut application = serve_on(vec![serving_through(logged_in(COMPANY))]);
    invoke(&mut application, SemanticCommandId::ServeRelayAdd);
    assert!(prose(&application).contains("Add a relay"));
}

/// Login must preserve the reader's explicit exclusion.
#[test]
fn logging_in_does_not_select_a_relay_the_reader_left_out() {
    let mut application = serve_on(vec![serving_through(logged_in(COMPANY))]);
    press(&mut application, KeyCode::Char(' '));
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );

    // Its Login lapses, and the reader logs in there again from its row.
    push(
        &mut application,
        2,
        vec![serving_through(Relay {
            state: RelayState::LoginNeeded,
            ..logged_in(COMPANY)
        })],
    );
    let follower = log_in_from_serve(&mut application, COMPANY, pending());
    let asked = settled(&mut application, follower, done(pending()));
    relisted(
        &mut application,
        asked,
        3,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );
    let (_, asked) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(asked.ways, vec![direct()]);
}

/// Only the Relay put right: what else the reader left out stays left out, and
/// the keys stay on the row they were on.
#[test]
fn putting_a_relay_right_leaves_every_other_choice_as_the_reader_made_it() {
    let mut application = serving_application(true);
    push(
        &mut application,
        1,
        vec![serving_through(logged_in(COMPANY)), logged_in(HOME)],
    );
    open_serve(&mut application, vec![direct()]);
    press(&mut application, KeyCode::Char(' '));
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Char(' '));
    press(&mut application, KeyCode::Down);

    let request = serve_through(press(&mut application, KeyCode::Char(' ')), HOME, true);
    let served = vec![
        serving_through(logged_in(COMPANY)),
        serving_through(logged_in(HOME)),
    ];
    let asked = chosen(&mut application, request, served[1].clone());
    relisted(&mut application, asked, 2, served);

    let shown = prose(&application);
    assert!(
        shown.contains("[ ] Automatic direct ways (omitted from this invite)"),
        "{shown}"
    );
    assert!(shown.contains(&format!("[ ] Relay {COMPANY}")), "{shown}");
    assert!(shown.contains(&format!("[ ] Relay {HOME}")), "{shown}");
    press(&mut application, KeyCode::Char(' '));
    assert!(
        prose(&application).contains(&format!("[x] Relay {HOME}")),
        "Space now toggles the row the keys stayed on: {}",
        prose(&application)
    );
}

/// The same for the Serve-through key.
#[test]
fn a_relay_served_through_from_its_row_stays_unchecked_when_the_reader_left_it_out() {
    let mut application = serve_on(vec![serving_through(logged_in(COMPANY))]);
    press(&mut application, KeyCode::Char(' '));
    push(&mut application, 2, vec![logged_in(COMPANY)]);

    let request = serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
    let asked = chosen(
        &mut application,
        request,
        serving_through(logged_in(COMPANY)),
    );
    relisted(
        &mut application,
        asked,
        3,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );
}

/// A Relay put right by anything but its row in the picker — another Client,
/// another Server of the Account — says nothing of whether the reader wants
/// it offered, so what they left out stays left out.
#[test]
fn a_relay_put_right_elsewhere_stays_left_out_where_the_reader_left_it_out() {
    let mut application = serve_on(vec![serving_through(logged_in(COMPANY))]);
    press(&mut application, KeyCode::Char(' '));
    push(
        &mut application,
        2,
        vec![serving_through(Relay {
            state: RelayState::LoginNeeded,
            ..logged_in(COMPANY)
        })],
    );
    push(
        &mut application,
        3,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );
    let (_, asked) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(asked.ways, vec![direct()]);
}

/// The row is never shown as it was before what was just done, so no Invite
/// is asked for on a picture from before it: the keys wait for the picture
/// the answer asked for, whatever else lands meanwhile.
#[test]
fn nothing_can_be_issued_on_a_picture_from_before_the_relay_was_put_right() {
    let mut application = serve_on(vec![logged_in(COMPANY)]);
    let request = serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
    let asked = chosen(
        &mut application,
        request,
        serving_through(logged_in(COMPANY)),
    );

    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "the picture asked for has yet to land"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue
    );

    // A picture from before lands as any other does, and the picker waits on.
    push(&mut application, 1, vec![logged_in(COMPANY)]);
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );

    relisted(
        &mut application,
        asked,
        2,
        vec![serving_through(logged_in(COMPANY))],
    );
    let (_, asked) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(asked.ways, vec![direct()]);
}

/// A listing superseded while the picker waits lands nowhere, as any does, so
/// the wait ends only with the latest asked for: the one that can show what
/// was done, whichever else crossed it.
#[test]
fn a_listing_superseded_while_the_picker_waits_does_not_end_the_wait() {
    let mut application = serve_on(vec![relay(HOME), logged_in(COMPANY)]);
    let follower = log_in_from_serve(&mut application, HOME, pending());
    press(&mut application, KeyCode::Esc);
    press(&mut application, KeyCode::Down);

    let request = serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
    let superseded = chosen(
        &mut application,
        request,
        serving_through(logged_in(COMPANY)),
    );
    // The login left at the other Relay ends, which asks for the Relays afresh.
    let latest = settled(&mut application, follower, done(pending()));

    relisted(
        &mut application,
        superseded,
        2,
        vec![logged_in(HOME), logged_in(COMPANY)],
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "the picker waits on the latest"
    );
    assert!(prose(&application).contains("Updating the relays"));

    relisted(
        &mut application,
        latest,
        3,
        vec![logged_in(HOME), serving_through(logged_in(COMPANY))],
    );
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );
}

#[test]
fn a_picture_that_cannot_be_asked_for_returns_to_the_picker_saying_why() {
    let mut application = serve_on(vec![logged_in(COMPANY)]);
    let request = serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
    let ApplicationTransition::ListRelays(request) = chosen(
        &mut application,
        request,
        serving_through(logged_in(COMPANY)),
    ) else {
        panic!("expected the Relays listed afresh");
    };
    application
        .handle_event(ApplicationEvent::RelayListingFailed {
            request,
            error: "the Server stopped answering".to_owned(),
        })
        .expect("take the failed listing");
    let shown = prose(&application);
    assert!(shown.contains("Choose invite addresses"), "{shown}");
    assert!(shown.contains("the Server stopped answering"), "{shown}");

    // Pushed afresh, the row is put right all the same.
    push(
        &mut application,
        2,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(prose(&application).contains(&format!("[ ] Relay {COMPANY}")));
}

#[test]
fn esc_while_waiting_on_a_picture_steps_back_to_the_picker_as_it_stands() {
    let mut application = serve_on(vec![logged_in(COMPANY)]);
    let request = serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
    let asked = chosen(
        &mut application,
        request,
        serving_through(logged_in(COMPANY)),
    );
    press(&mut application, KeyCode::Esc);
    assert!(prose(&application).contains("Choose invite addresses"));
    relisted(
        &mut application,
        asked,
        2,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(prose(&application).contains(&format!("[ ] Relay {COMPANY}")));
}

#[test]
fn a_login_refused_says_so_on_the_row_where_the_reader_is() {
    for width in [80, 48] {
        let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
        let follower = log_in_from_serve(&mut application, COMPANY, pending());
        let ended = refused(pending(), RelayLoginRefusal::NotAdmitted);
        let asked = settled(&mut application, follower, ended.clone());
        relisted(
            &mut application,
            asked,
            2,
            vec![with_login(serving_through(relay(COMPANY)), ended)],
        );

        let shown = prose_at(&application, width);
        assert!(
            shown.contains("Choose invite addresses") && shown.contains(NOT_ADMITTED),
            "at {width} columns: {shown}"
        );
        assert_eq!(
            shown.matches("ask the relay's operator").count(),
            1,
            "said once, whichever told it: {shown}"
        );

        // The Relay still says so as the keys move: it is how it stands, and
        // Space there tries again.
        press(&mut application, KeyCode::Up);
        let shown = prose_at(&application, width);
        assert!(shown.contains(NOT_ADMITTED), "{shown}");
        press(&mut application, KeyCode::Down);
        beginning(press(&mut application, KeyCode::Char(' ')), COMPANY);
    }
}

/// A login the reader stepped away from and that the Relay then refused says
/// so on its row all the same, from the picture alone.
#[test]
fn a_login_refused_after_the_reader_stepped_away_says_so_on_its_row() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    log_in_from_serve(&mut application, COMPANY, pending());
    press(&mut application, KeyCode::Esc);
    push(
        &mut application,
        2,
        vec![with_login(
            serving_through(relay(COMPANY)),
            refused(pending(), RelayLoginRefusal::NotAdmitted),
        )],
    );
    let shown = prose(&application);
    assert!(shown.contains(NOT_ADMITTED), "{shown}");
    assert!(shown.contains("Space log in"), "{shown}");
}

#[test]
fn a_login_that_cannot_begin_says_why_on_the_row_where_the_reader_is() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    let request = beginning(press(&mut application, KeyCode::Char(' ')), COMPANY);
    application
        .handle_event(ApplicationEvent::RelayLoginNotBegun {
            request,
            error: "the relay stopped answering".to_owned(),
            address: COMPANY.to_owned(),
            identity_problem: None,
        })
        .expect("take the failure");
    let rows = boxed_rows_at(&application, 80);
    let row = rows
        .iter()
        .position(|row| row.contains(COMPANY) && row.contains("login needed"))
        .unwrap_or_else(|| panic!("the row names the relay: {rows:#?}"));
    assert!(
        rows[row + 1].contains("Could not begin a login at"),
        "beneath the row: {rows:#?}"
    );

    // The next key puts it down, as every note the Relay list leaves.
    press(&mut application, KeyCode::Up);
    assert!(!prose(&application).contains("Could not begin"));
}

#[test]
fn a_serve_through_refused_says_why_on_the_row_where_the_reader_is() {
    let limit = "this server already serves through 8 relays, as many as it tells the servers paired \
                 with it of; stop serving through one of them first";
    for width in [80, 48] {
        let mut application = serve_on(vec![logged_in(COMPANY)]);
        let request = serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
        application
            .handle_event(ApplicationEvent::RelayServeThroughFailed {
                request,
                error: limit.to_owned(),
            })
            .expect("take the refusal");
        let shown = prose_at(&application, width);
        assert!(
            shown.contains(&format!("[-] Relay {COMPANY}")) && shown.contains(limit),
            "at {width} columns: {shown}"
        );
        assert!(
            shown.contains(REACHABLE),
            "and still what the key would do: {shown}"
        );
    }
}

/// With a following lost, the login may go on at the Server, so it is shown
/// again from the row by following it afresh.
#[test]
fn a_following_lost_says_so_on_the_row_and_the_login_can_be_shown_again() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    let follower = log_in_from_serve(&mut application, COMPANY, pending());
    push(
        &mut application,
        2,
        vec![with_login(serving_through(relay(COMPANY)), pending())],
    );
    application
        .handle_event(ApplicationEvent::RelayLoginLost {
            request: follower,
            error: "the server stopped answering".to_owned(),
        })
        .expect("take the lost following");
    let shown = prose(&application);
    assert!(
        shown.contains(&format!("Stopped following the login at {COMPANY}")),
        "{shown}"
    );
    followed_at(press(&mut application, KeyCode::Char(' ')), COMPANY);
    assert!(prose(&application).contains(CODE));
}

#[test]
fn a_server_holding_no_relay_is_told_it_can_add_one_and_a_adds_it_from_serve() {
    let mut application = serving_application(true);
    push(&mut application, 1, Vec::new());
    open_serve(&mut application, vec![direct()]);
    let shown = prose(&application);
    assert!(shown.contains(NO_RELAY), "{shown}");
    assert!(shown.contains("a add relay"), "{shown}");

    assert_eq!(
        press(&mut application, KeyCode::Char('a')),
        ApplicationTransition::Continue
    );
    let entry = prose(&application);
    assert!(entry.contains("Add a relay"), "{entry}");
    assert!(entry.contains("Enter add · Esc back"), "{entry}");

    // An empty address is refused as it is in /relay.
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(prose(&application).contains("Type a relay's address first"));

    type_terminal_text(&mut application, COMPANY);
    let request = addition(press(&mut application, KeyCode::Enter), COMPANY);
    assert!(prose(&application).contains("Adding relay"));

    let asked = application
        .handle_event(ApplicationEvent::RelayAdded {
            request,
            relay: relay(COMPANY),
        })
        .expect("take the relay added");
    assert!(
        !prose(&application).contains(NO_RELAY),
        "{}",
        prose(&application)
    );
    relisted(&mut application, asked, 2, vec![relay(COMPANY)]);
    let shown = prose(&application);
    assert!(shown.contains("Choose invite addresses"), "{shown}");
    assert!(
        shown.contains(&format!("[-] Relay {COMPANY} · login needed")),
        "{shown}"
    );
    assert!(shown.contains(&format!("Added {COMPANY}")), "{shown}");
    assert!(!shown.contains(NO_RELAY), "{shown}");

    // The keys stand on the Relay just added, so Space logs in there next.
    beginning(press(&mut application, KeyCode::Char(' ')), COMPANY);
}

#[test]
fn a_relay_added_lands_the_keys_on_it_among_others_and_in_a_listing_that_later_shows_it() {
    let mut application = serve_on(vec![logged_in(HOME)]);
    press(&mut application, KeyCode::Char('a'));
    type_terminal_text(&mut application, COMPANY);
    let request = addition(press(&mut application, KeyCode::Enter), COMPANY);
    let asked = application
        .handle_event(ApplicationEvent::RelayAdded {
            request,
            relay: relay(COMPANY),
        })
        .expect("take the relay added");
    relisted(
        &mut application,
        asked,
        2,
        vec![relay(COMPANY), logged_in(HOME)],
    );
    beginning(press(&mut application, KeyCode::Char(' ')), COMPANY);
}

#[test]
fn an_address_refused_from_serve_stays_as_typed_with_why_and_esc_steps_back_to_the_picker() {
    let mut application = serve_on(vec![logged_in(HOME)]);
    press(&mut application, KeyCode::Char('a'));
    type_terminal_text(&mut application, HOME);
    let request = addition(press(&mut application, KeyCode::Enter), HOME);
    let refusal = format!("the relay at {HOME} is already added");
    application
        .handle_event(ApplicationEvent::RelayAdditionFailed {
            request,
            error: refusal.clone(),
        })
        .expect("take the refusal");
    let shown = prose(&application);
    assert!(
        shown.contains(&refusal) && shown.contains(HOME) && shown.contains("Add a relay"),
        "{shown}"
    );

    press(&mut application, KeyCode::Esc);
    let shown = prose(&application);
    assert!(shown.contains("Choose invite addresses"), "{shown}");
    assert!(
        shown.contains(&format!("[-] Relay {HOME}")),
        "the reader is back where they were: {shown}"
    );
}

/// The entry takes every key the picker has a use for as what is typed, as
/// `/relay`'s does, and pastes.
#[test]
fn the_address_entry_from_serve_takes_every_key_the_picker_uses_as_text() {
    let mut application = serve_on(vec![logged_in(HOME)]);
    press(&mut application, KeyCode::Char('a'));
    for typed in ['a', 'c', 'x', ' '] {
        assert_eq!(
            press(&mut application, KeyCode::Char(typed)),
            ApplicationTransition::Continue
        );
    }
    assert!(
        prose(&application).contains("> acx ▏"),
        "{}",
        prose(&application)
    );
    assert_eq!(
        press(&mut application, KeyCode::Up),
        ApplicationTransition::Continue
    );
    press(&mut application, KeyCode::Backspace);
    press(&mut application, KeyCode::Backspace);
    press(&mut application, KeyCode::Backspace);
    press(&mut application, KeyCode::Backspace);
    application
        .take_terminal_event(InputEvent::Paste(COMPANY.to_owned()))
        .expect("paste the address");
    addition(press(&mut application, KeyCode::Enter), COMPANY);
}

/// A login the reader stepped away from going on at the Server, ending or
/// not, leaves the address they are typing as it is, and the keys with it.
#[test]
fn a_login_going_on_beneath_the_address_entry_leaves_it_as_it_is() {
    let mut application = serve_on(vec![serving_through(relay(HOME))]);
    let follower = log_in_from_serve(&mut application, HOME, pending());
    press(&mut application, KeyCode::Esc);
    press(&mut application, KeyCode::Char('a'));
    press(&mut application, KeyCode::Char('c'));
    assert!(prose(&application).contains("> c▏"));

    // Pictured under way, the entry stands, and `a` and `c` are still typed.
    push(
        &mut application,
        2,
        vec![with_login(serving_through(relay(HOME)), pending())],
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('a')),
        ApplicationTransition::Continue
    );
    assert!(prose(&application).contains("> ca▏"));

    // Its ending leaves it too, and asks only for the Relays afresh.
    let asked = settled(&mut application, follower, done(pending()));
    relisted(
        &mut application,
        asked,
        3,
        vec![serving_through(logged_in(HOME))],
    );
    assert!(
        prose(&application).contains("> ca▏"),
        "{}",
        prose(&application)
    );
    press(&mut application, KeyCode::Char('c'));
    assert!(prose(&application).contains("> cac▏"));

    press(&mut application, KeyCode::Esc);
    assert!(
        prose(&application).contains(&format!("[ ] Relay {HOME}")),
        "{}",
        prose(&application)
    );
}

/// Whatever the terminal, Space Serves through a Relay only where the frame
/// the reader last saw named it and said the whole of what that does, and says
/// otherwise that the terminal is too small to.
#[test]
fn space_serves_through_only_where_the_frame_showed_the_row_and_what_it_does() {
    let mut acted = 0;
    let mut too_small = 0;
    for (listener, keys_down) in [(open_at(7777), 1), (ListenerState::Off, 0), (failed(), 0)] {
        for after_login in [false, true] {
            for (width, height) in [
                // Where a reader found it clipped.
                (80, 12),
                (80, 11),
                (40, 24),
                (60, 16),
                (80, 8),
                (80, 13),
                (80, 9),
                // Short.
                (80, 3),
                (80, 4),
                (80, 5),
                (80, 6),
                (80, 7),
                (80, 10),
                (120, 8),
                // Narrow.
                (12, 24),
                (16, 24),
                (20, 24),
                (24, 24),
                (30, 24),
                (40, 12),
                // Both.
                (20, 8),
                (30, 10),
                (40, 8),
                (48, 10),
                (60, 8),
            ] {
                let mut application = listening_application(listener.clone());
                push(&mut application, 1, vec![relay(COMPANY)]);
                open_serve(&mut application, vec![direct()]);
                for _ in 0..keys_down {
                    press(&mut application, KeyCode::Down);
                }
                if after_login {
                    let follower = log_in_from_serve(&mut application, COMPANY, pending());
                    let asked = settled(&mut application, follower, done(pending()));
                    relisted(&mut application, asked, 2, vec![logged_in(COMPANY)]);
                } else {
                    push(&mut application, 2, vec![logged_in(COMPANY)]);
                }
                let shown = says_what_serving_through_does(&application, COMPANY, width, height);
                let screen = boxed_rows_sized(&application, width, height).concat();
                let asked = press_with_no_frame(&mut application, KeyCode::Char(' '));
                let context = format!(
                    "at {width}x{height}, listener {listener:?}, after a login {after_login}: \
                     {screen}"
                );
                if shown {
                    acted += 1;
                    serve_through(asked, COMPANY, true);
                } else {
                    too_small += 1;
                    assert_eq!(asked, ApplicationTransition::Continue, "{context}");
                    // At its very shortest the whole frame says so in its stead.
                    assert!(
                        screen.is_empty()
                            || screen.to_lowercase().contains("too small")
                            || spaceless(&screen).contains("Thisterminal"),
                        "says the terminal is too small: {context}"
                    );
                }
            }
        }
    }
    assert!(
        acted > 0 && too_small > 0,
        "both are reached: {acted} acted, {too_small} too small"
    );
}

/// The sizes a reader found the row clipped at hold the row and all it says
/// wherever the Rows are there to hold them, ahead of the rest of the picker.
#[test]
fn the_row_and_what_serving_through_does_come_ahead_of_the_rest_of_the_picker() {
    for (listener, keys_down, width, height) in [
        (ListenerState::Off, 0, 80, 12),
        (ListenerState::Off, 0, 80, 11),
        (ListenerState::Off, 0, 40, 24),
        (failed(), 0, 60, 16),
        (open_at(7777), 1, 80, 8),
    ] {
        let mut application = listening_application(listener);
        push(&mut application, 1, vec![logged_in(COMPANY)]);
        open_serve(&mut application, vec![direct()]);
        for _ in 0..keys_down {
            press(&mut application, KeyCode::Down);
        }
        assert!(
            says_what_serving_through_does(&application, COMPANY, width, height),
            "at {width}x{height}: {:#?}",
            boxed_rows_sized(&application, width, height)
        );
    }
}

/// Among other Relays, and however the frame shrinks, the row the keys are on
/// is the one that must say it.
#[test]
fn space_serves_through_among_other_relays_only_where_its_own_row_says_it() {
    let others = vec![
        serving_through(logged_in("https://a.example.com")),
        logged_in("https://b.example.com"),
        logged_in("https://c.example.com"),
        logged_in(COMPANY),
    ];
    let mut acted = 0;
    let mut withheld = 0;
    for height in 3..=24 {
        for width in [24, 40, 80] {
            let mut application = listening_application(ListenerState::Off);
            push(&mut application, 1, others.clone());
            open_serve(&mut application, Vec::new());
            for _ in 0..3 {
                press(&mut application, KeyCode::Down);
            }
            // A taller frame first, whose window the shorter one inherits.
            rendered_application_rows_at(&application, width, 24);
            let shown = says_what_serving_through_does(&application, COMPANY, width, height);
            let asked = press_with_no_frame(&mut application, KeyCode::Char(' '));
            if shown {
                acted += 1;
                serve_through(asked, COMPANY, true);
            } else {
                withheld += 1;
                assert_eq!(
                    asked,
                    ApplicationTransition::Continue,
                    "at {width}x{height}"
                );
            }
        }
    }
    assert!(
        acted > 0 && withheld > 0,
        "{acted} acted, {withheld} withheld"
    );
}

/// Only a row with something it must say first can be too small to say it: any
/// other keeps its key, however little of it the frame can hold.
#[test]
fn a_row_with_nothing_it_must_say_first_is_never_too_small_for_its_key() {
    for relays in [
        vec![serving_through(logged_in(COMPANY))],
        vec![serving_through(relay(COMPANY))],
    ] {
        for (width, height) in [(16, 8), (16, 10), (20, 8), (24, 9), (30, 8), (80, 8)] {
            let mut application = listening_application(ListenerState::Off);
            push(&mut application, 1, relays.clone());
            open_serve(&mut application, Vec::new());
            let screen = boxed_rows_sized(&application, width, height).concat();
            assert!(
                !spaceless(&screen).contains("Thisterminal"),
                "at {width}x{height}: {screen}"
            );
        }
    }
}

/// The key answers the frame the reader last saw, not one yet to be drawn:
/// keys that join one frame cannot Serve through a row none has shown.
#[test]
fn replacement_at_the_same_address_requires_another_frame_before_enabling() {
    let mut application = serve_on(vec![logged_in(COMPANY)]);
    assert!(prose(&application).contains(REACHABLE));
    push(&mut application, 3, vec![logged_in(COMPANY)]);
    assert_eq!(
        press_with_no_frame(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue
    );
}

#[test]
fn space_joining_the_key_that_moved_to_a_row_serves_through_nothing_until_a_frame_shows_it() {
    let mut application = serve_on(vec![logged_in(HOME), logged_in(COMPANY)]);
    rendered_application_rows(&application);
    press_with_no_frame(&mut application, KeyCode::Down);
    assert_eq!(
        press_with_no_frame(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue
    );
    serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
}

/// A row beneath what stands over the picker is not on screen, whatever the
/// frame beneath drew.
#[test]
fn a_row_covered_by_what_stood_over_the_picker_serves_through_nothing_until_a_frame_shows_it() {
    let mut application = serve_on(vec![logged_in(COMPANY)]);
    press(&mut application, KeyCode::Char('a'));
    rendered_application_rows(&application);
    press_with_no_frame(&mut application, KeyCode::Esc);
    assert_eq!(
        press_with_no_frame(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue
    );
    serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
}

/// What a frame showed before `/serve` closed is nothing to go on once it is
/// open again, with no frame showing it since.
#[test]
fn reopening_serve_forgets_what_the_frame_before_it_closed_showed() {
    let mut application = listening_application(ListenerState::Off);
    push(&mut application, 1, vec![logged_in(COMPANY)]);
    open_serve(&mut application, Vec::new());
    assert!(says_what_serving_through_does(
        &application,
        COMPANY,
        80,
        24
    ));
    press_with_no_frame(&mut application, KeyCode::Esc);
    press_with_no_frame(&mut application, KeyCode::Esc);

    type_terminal_text(&mut application, "/serve");
    press_with_no_frame(&mut application, KeyCode::Enter);
    let ApplicationTransition::BeginServing { request, .. } =
        press_with_no_frame(&mut application, KeyCode::Char('i'))
    else {
        panic!("beginning an invite prepares serving");
    };
    prepared(&mut application, request, Vec::new());
    assert_eq!(
        press_with_no_frame(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue
    );
    serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
}

/// A refusal of a Relay since gone is said once it comes, with no row to say it
/// on, and goes with the next key like any other, the Server holding no Relay
/// said all the while.
#[test]
fn a_refusal_of_a_relay_since_gone_gives_way_to_the_next_key() {
    let mut application = serve_on(vec![logged_in(COMPANY)]);
    let request = serve_through(press(&mut application, KeyCode::Char(' ')), COMPANY, true);
    push(&mut application, 2, Vec::new());
    application
        .handle_event(ApplicationEvent::RelayServeThroughFailed {
            request,
            error: "the relay is not one this server holds".to_owned(),
        })
        .expect("take the refusal");
    let shown = prose(&application);
    assert!(
        shown.contains("the relay is not one this server holds"),
        "{shown}"
    );
    assert!(shown.contains(NO_RELAY), "{shown}");

    press(&mut application, KeyCode::Down);
    let shown = prose(&application);
    assert!(
        !shown.contains("the relay is not one this server holds"),
        "{shown}"
    );
    assert!(shown.contains(NO_RELAY), "{shown}");
}

/// A Relay added whose listing failed is awaited only until a picture says
/// otherwise: one taken since that does not show it says it is gone.
#[test]
fn a_relay_added_whose_listing_failed_gives_way_once_a_picture_does_not_show_it() {
    let mut application = serving_application(true);
    push(&mut application, 1, Vec::new());
    open_serve(&mut application, vec![direct()]);
    press(&mut application, KeyCode::Char('a'));
    type_terminal_text(&mut application, COMPANY);
    let request = addition(press(&mut application, KeyCode::Enter), COMPANY);
    let ApplicationTransition::ListRelays(request) = application
        .handle_event(ApplicationEvent::RelayAdded {
            request,
            relay: relay(COMPANY),
        })
        .expect("take the relay added")
    else {
        panic!("expected the relays listed afresh");
    };
    application
        .handle_event(ApplicationEvent::RelayListingFailed {
            request,
            error: "the server stopped answering".to_owned(),
        })
        .expect("take the failed listing");
    press(&mut application, KeyCode::Down);
    let shown = prose(&application);
    assert!(shown.contains(&format!("Added {COMPANY}")), "{shown}");
    assert!(!shown.contains(NO_RELAY), "{shown}");

    push(&mut application, 2, Vec::new());
    assert!(
        prose(&application).contains(NO_RELAY),
        "{}",
        prose(&application)
    );
    press(&mut application, KeyCode::Down);
    let shown = prose(&application);
    assert!(!shown.contains(&format!("Added {COMPANY}")), "{shown}");
    assert!(shown.contains(NO_RELAY), "{shown}");
}

/// Refused for want of room, Space leaves what the reader left out as it is.
#[test]
fn space_refused_for_want_of_room_changes_no_choice() {
    let mut application = serve_on(vec![serving_through(logged_in(COMPANY))]);
    press(&mut application, KeyCode::Char(' '));
    push(&mut application, 2, vec![logged_in(COMPANY)]);
    rendered_application_rows_at(&application, 80, 4);
    assert_eq!(
        press_with_no_frame(&mut application, KeyCode::Char(' ')),
        ApplicationTransition::Continue
    );
    push(
        &mut application,
        3,
        vec![serving_through(logged_in(COMPANY))],
    );
    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );
}

/// Only looking at a login another Client began says nothing of whether the
/// reader wants the Relay offered, so what they left out stays left out.
#[test]
fn looking_at_a_login_under_way_leaves_a_relay_left_out_as_it_is() {
    let mut application = serve_on(vec![serving_through(logged_in(COMPANY))]);
    press(&mut application, KeyCode::Char(' '));
    let lapsed = serving_through(Relay {
        state: RelayState::LoginNeeded,
        ..logged_in(COMPANY)
    });
    push(&mut application, 2, vec![with_login(lapsed, pending())]);

    let follower = followed_at(press(&mut application, KeyCode::Char(' ')), COMPANY);
    assert!(prose(&application).contains(CODE));
    press(&mut application, KeyCode::Esc);
    let asked = settled(&mut application, follower, done(pending()));
    relisted(
        &mut application,
        asked,
        3,
        vec![serving_through(logged_in(COMPANY))],
    );

    assert!(
        prose(&application).contains(&format!("[ ] Relay {COMPANY}")),
        "{}",
        prose(&application)
    );
    let (_, asked) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(asked.ways, vec![direct()]);
}

/// A refusal that a listing asked for afresh was to show stays said where that
/// listing fails, beside why it did.
#[test]
fn a_login_refused_stays_said_where_the_listing_that_would_show_it_fails() {
    let mut application = serve_on(vec![serving_through(relay(COMPANY))]);
    let follower = log_in_from_serve(&mut application, COMPANY, pending());
    let ApplicationTransition::ListRelays(request) = settled(
        &mut application,
        follower,
        refused(pending(), RelayLoginRefusal::NotAdmitted),
    ) else {
        panic!("expected the relays listed afresh");
    };
    application
        .handle_event(ApplicationEvent::RelayListingFailed {
            request,
            error: "the server stopped answering".to_owned(),
        })
        .expect("take the failed listing");
    let shown = prose(&application);
    assert!(
        shown.contains(NOT_ADMITTED) && shown.contains("the server stopped answering"),
        "{shown}"
    );
}

/// A Relay added whose listing fails has no row to say so on: the picker says
/// so all the same, and not that the Server holds none, until a picture shows
/// it — whatever keys are pressed meanwhile.
#[test]
fn a_relay_added_whose_listing_fails_is_said_though_no_row_shows_it() {
    let mut application = serving_application(true);
    push(&mut application, 1, Vec::new());
    open_serve(&mut application, vec![direct()]);
    press(&mut application, KeyCode::Char('a'));
    type_terminal_text(&mut application, COMPANY);
    let request = addition(press(&mut application, KeyCode::Enter), COMPANY);
    let ApplicationTransition::ListRelays(request) = application
        .handle_event(ApplicationEvent::RelayAdded {
            request,
            relay: relay(COMPANY),
        })
        .expect("take the relay added")
    else {
        panic!("expected the relays listed afresh");
    };
    application
        .handle_event(ApplicationEvent::RelayListingFailed {
            request,
            error: "the server stopped answering".to_owned(),
        })
        .expect("take the failed listing");

    let told = |application: &Application| {
        let shown = prose(application);
        assert!(shown.contains(&format!("Added {COMPANY}")), "{shown}");
        assert!(shown.contains("the server stopped answering"), "{shown}");
        assert!(!shown.contains(NO_RELAY), "{shown}");
    };
    told(&application);
    press(&mut application, KeyCode::Down);
    told(&application);

    push(&mut application, 2, vec![relay(COMPANY)]);
    let shown = prose(&application);
    assert!(
        shown.contains(&format!("[-] Relay {COMPANY} · login needed")),
        "{shown}"
    );
    press(&mut application, KeyCode::Up);
    assert!(
        !prose(&application).contains("the server stopped answering"),
        "with a row to stand on, the next key puts it down: {}",
        prose(&application)
    );
}

/// `a` is the picker's alone: on the Invite shown it does nothing, and
/// nothing about adding reaches anything behind it.
#[test]
fn a_adds_a_relay_only_from_the_picker() {
    let mut application = serving_application(true);
    push(&mut application, 1, Vec::new());
    open_serve(&mut application, vec![direct()]);
    let (request, _) = issuance(press(&mut application, KeyCode::Enter));
    assert_eq!(
        press(&mut application, KeyCode::Char('a')),
        ApplicationTransition::Continue,
        "while the invite is being issued"
    );
    assert!(!prose(&application).contains("Add a relay"));
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: INVITE.into(),
                serial: 1,
                ways: vec![direct()],
            },
        })
        .expect("show the invite");
    press(&mut application, KeyCode::Char('a'));
    assert!(!prose(&application).contains("Add a relay"));
    assert!(prose(&application).contains("Fresh invite"));
}

/// Whether a frame `width` by `height` shows the Relay at `address` and, beneath
/// it on its own row, the whole of what Serving through it does: read with all
/// spacing gone, so a word split across Rows reads whole.
fn says_what_serving_through_does(
    application: &Application,
    address: &str,
    width: u16,
    height: u16,
) -> bool {
    let screen = spaceless(&boxed_rows_sized(application, width, height).concat());
    let Some(named) = screen.find(address) else {
        return false;
    };
    let row = screen[named..].split('[').next().unwrap_or_default();
    row.contains(&spaceless(REACHABLE))
}

fn spaceless(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Takes a key the whole way the run loop takes it, a frame drawn since
/// whatever came before it.
fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    rendered_application_rows(application);
    press_with_no_frame(application, code)
}

/// Takes a key that joined whatever came before it in one frame, as the run
/// loop takes whatever is waiting together.
fn press_with_no_frame(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    application
        .take_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
        .expect("take the key")
        .transition
}

fn invoke(application: &mut Application, command: SemanticCommandId) -> ApplicationTransition {
    rendered_application_rows(application);
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            command,
        )))
        .expect("invoke the semantic command")
}

/// A Client whose Server is Serving, or not, as `serving` says — listening,
/// where it is, at port 7777 of every address — with the Sidebar off the
/// frame so the overlays have it to themselves.
fn serving_application(serving: bool) -> Application {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = serving;
    settings.serving.port = 7777;
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    deliver_settings(&mut application, settings);
    if serving {
        deliver_listener(&mut application, open_at(7777));
    }
    application
}

/// What a Client whose Server is Serving with its listener on or off, as
/// `listener` says, holds of the Settings in force.
fn listening(listener: bool) -> EffectiveSettings {
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    settings.serving.listener = listener;
    settings.serving.port = 7777;
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings
}

/// A Client whose Server is Serving with its listener standing as `state`,
/// the listener Setting on wherever the listener is not off.
fn listening_application(state: ListenerState) -> Application {
    let mut application = super::support::access_application();
    deliver_settings(
        &mut application,
        listening(!matches!(state, ListenerState::Off)),
    );
    deliver_listener(&mut application, state);
    application
}

/// A listener asked to listen at port 7777 of every address, which another
/// program holds.
fn failed() -> ListenerState {
    ListenerState::Failed {
        reason: BIND_FAILURE.to_owned(),
    }
}

/// The Server pushes its Relays as they stood at `revision`.
fn push(application: &mut Application, revision: u64, relays: Vec<Relay>) {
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

/// Types `/relay`, answering the listing it asks for.
fn open_relays(application: &mut Application) -> RelayRequest {
    type_terminal_text(application, "/relay");
    let ApplicationTransition::ListRelays(request) = press(application, KeyCode::Enter) else {
        panic!("/relay asks the client's own server for its relays");
    };
    request
}

fn list(application: &mut Application, request: RelayRequest, revision: u64, relays: Vec<Relay>) {
    application
        .handle_event(ApplicationEvent::RelaysListed {
            request,
            listing: RelayListing {
                instance: SERVER,
                revision,
                relays,
            },
        })
        .expect("list the relays");
}

fn review_preference(application: &mut Application) {
    assert_eq!(
        press(application, KeyCode::Char('s')),
        ApplicationTransition::Continue
    );
    assert!(prose(application).contains("s confirm"));
}

/// The Serve-through choice `transition` asks for, at the Relay at
/// `address`.
fn serve_through(transition: ApplicationTransition, address: &str, on: bool) -> RelayRequest {
    match transition {
        ApplicationTransition::SetRelayServeThrough {
            request,
            address: asked,
            serve_through,
            ..
        } if asked == address && serve_through == on => request,
        other => panic!("expected serve through {address} set to {on}, got {other:?}"),
    }
}

/// Has the Server answer the Serve-through choice `request` asked for with
/// the Relay as it then stands.
fn chosen(
    application: &mut Application,
    request: RelayRequest,
    relay: Relay,
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::RelayServeThroughSet { request, relay })
        .expect("take the serve-through choice")
}

/// Types `/serve`, and finds the machine's addresses to be `addresses`.
fn open_serve(application: &mut Application, addresses: Vec<Way>) {
    let request = begin_serving(application);
    prepared(application, request, addresses);
}

/// Types `/serve`, answering the preparation it asks for.
fn begin_serving(application: &mut Application) -> ServeRequest {
    begin_invite(application)
}

/// Has the preparation `request` asked for find the machine's addresses to
/// be `addresses`.
fn prepared(application: &mut Application, request: ServeRequest, addresses: Vec<Way>) {
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: addresses,
            addresses_unavailable: None,
        })
        .expect("load the machine's addresses");
}

/// The Invite `transition` asks the Server to issue.
fn issuance(transition: ApplicationTransition) -> (ServeRequest, IssueInviteRequest) {
    match transition {
        ApplicationTransition::IssueInvite { request, issuance } => (request, issuance),
        other => panic!("expected an invite issued, got {other:?}"),
    }
}

/// Opens `/pair`, with the Remote listing it asks for answered, and pastes
/// the Invite there.
fn begin_pairing(application: &mut Application) {
    begin_pairing_with(application, INVITE);
}

fn begin_pairing_with(application: &mut Application, invite: &str) {
    type_terminal_text(application, "/pair");
    press(application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(Vec::new()))
        .expect("list the remotes");
    application
        .take_terminal_event(InputEvent::Paste(invite.to_owned()))
        .expect("paste the invite");
}

/// Inspects the Invite pasted, which offers `ways`.
fn preview(application: &mut Application, ways: Vec<Way>) {
    let request = inspecting(press(application, KeyCode::Enter), INVITE);
    previewed(application, request, INVITE, FINGERPRINT, ways);
}

/// The preview `transition` asks for, of `invite`.
fn inspecting(transition: ApplicationTransition, invite: &str) -> ConnectRequest {
    match transition {
        ApplicationTransition::PreviewInvite {
            request,
            invite: asked,
        } if asked == invite => request,
        other => panic!("expected {invite} previewed, got {other:?}"),
    }
}

/// Has the preview `request` asked for show `invite` as offering `ways`,
/// under `fingerprint`.
fn previewed(
    application: &mut Application,
    request: ConnectRequest,
    invite: &str,
    fingerprint: &str,
    ways: Vec<Way>,
) {
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite: invite.into(),
            preview: InvitePreview {
                hostname: "studio".to_owned(),
                fingerprint: fingerprint.to_owned(),
                ways,
                reaches_here: false,
            },
        })
        .expect("show the preview");
}

fn prepare_after_confirm(application: &mut Application) {
    let ApplicationTransition::PrepareInvite { request, .. } = press(application, KeyCode::Enter)
    else {
        panic!("Enter prepares the invite after fingerprint confirmation");
    };
    application
        .handle_event(ApplicationEvent::InvitePrepared {
            request,
            prepared: PreparedInvite {
                hostname: "studio".to_owned(),
                fingerprint: FINGERPRINT.to_owned(),
                grant: PeerGrantPreset::Operate.grant().into(),
                serving_share: Some(true),
                supports_network_sharing_review: true,
                retained_identity: false,
                existing_local_share: None,
                initial_local_share: true,
            },
        })
        .expect("deliver prepared invite");
}

/// Pastes the Invite into `/pair`, previews it offering `ways`, trusts it,
/// and pairs, answering the redemption asked for.
fn pair(application: &mut Application, ways: Vec<Way>) -> (ConnectRequest, RedeemInviteRequest) {
    begin_pairing(application);
    preview(application, ways);
    prepare_after_confirm(application);
    redemption(press(application, KeyCode::Enter))
}

fn redemption(transition: ApplicationTransition) -> (ConnectRequest, RedeemInviteRequest) {
    match transition {
        ApplicationTransition::RedeemInvite {
            request,
            redemption,
        } => (request, redemption),
        other => panic!("expected the invite redeemed, got {other:?}"),
    }
}

/// Login returns to review. Only another explicit press can pair.
fn confirm_after_login(application: &mut Application) -> (ConnectRequest, RedeemInviteRequest) {
    assert!(application.take_relay_retries().is_empty());
    assert!(!prose(application).contains(CODE));
    redemption(press(application, KeyCode::Enter))
}

/// Has the Server refuse the redemption `request` asked for, for want of a
/// Login at the company Relay.
fn refused_for_login(
    application: &mut Application,
    request: ConnectRequest,
) -> ApplicationTransition {
    refused_for_login_at(application, request, COMPANY)
}

/// Has the Server refuse the redemption `request` asked for, for want of a
/// Login at the Relay at `relay`.
fn refused_for_login_at(
    application: &mut Application,
    request: ConnectRequest,
    relay: &str,
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::InviteRedemptionFailed {
            request,
            error: format!(
                "this server holds no login at the relay at {relay}; log in there, then try again"
            ),
            login_needed_at: Some(relay.to_owned()),
            identity_problem: None,
        })
        .expect("take the refusal")
}

fn redeemed(application: &mut Application, request: ConnectRequest) {
    application
        .handle_event(ApplicationEvent::RemoteRedeemed {
            request,
            remote: Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: FINGERPRINT.to_owned(),
                ways: vec![Way::Relay(COMPANY.to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
        })
        .expect("take the remote redeemed");
}

/// The login `transition` asks to begin, at the Relay at `address`.
fn beginning(transition: ApplicationTransition, address: &str) -> RelayRequest {
    match transition {
        ApplicationTransition::BeginRelayLogin {
            request,
            address: asked,
            ..
        } if asked == address => request,
        other => panic!("expected a login begun at {address}, got {other:?}"),
    }
}

fn beginning_at(transition: ApplicationTransition, address: &str) {
    beginning(transition, address);
}

/// The one follower `transition` asks for, of the login at `address`.
fn followed_at(transition: ApplicationTransition, address: &str) -> RelayRequest {
    match transition {
        ApplicationTransition::FollowRelayLogins(follows) => match follows.as_slice() {
            [
                RelayLoginFollow {
                    request,
                    address: asked,
                },
            ] if asked == address => *request,
            follows => panic!("expected the login at {address} followed, got {follows:?}"),
        },
        other => panic!("expected the login at {address} followed, got {other:?}"),
    }
}

fn begun(
    application: &mut Application,
    request: RelayRequest,
    login: RelayLogin,
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::RelayLoginBegun { request, login })
        .expect("take the begun login")
}

fn settle(application: &mut Application, follower: RelayRequest, login: RelayLogin) {
    application
        .handle_event(ApplicationEvent::RelayLoginSettled {
            request: follower,
            login,
        })
        .expect("take how the login ended");
}

/// What the screen says, its wrapped Rows read on as one line of prose.
fn prose(application: &Application) -> String {
    prose_at(application, 80)
}

/// What the screen `width` columns wide says, read as [`prose_at`] reads it.
fn prose_at(application: &Application, width: u16) -> String {
    boxed_rows_at(application, width).join(" ")
}

/// What the screen `width` columns wide says, its Rows run together with
/// nothing between them, so a word split across Rows reads whole.
fn unbroken_at(application: &Application, width: u16) -> String {
    boxed_rows_at(application, width).concat()
}

/// The Rows of the screen `width` columns wide that say anything — what the
/// overlay open says, where one is, read from inside its box so nothing
/// drawn beside it is read with it — each trimmed.
fn boxed_rows_at(application: &Application, width: u16) -> Vec<String> {
    boxed_rows_sized(application, width, 24)
}

/// [`boxed_rows_at`] for a screen `height` Rows tall, the last frame drawn.
fn boxed_rows_sized(application: &Application, width: u16, height: u16) -> Vec<String> {
    let rows = rendered_application_rows_at(application, width, height)
        .into_iter()
        .map(|row| row.chars().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let boxed = rows.iter().enumerate().find_map(|(top, row)| {
        let text = row.iter().collect::<String>();
        ["┌ Connect ", "┌ Serve ", "┌ Relay "]
            .iter()
            .any(|title| text.contains(title))
            .then(|| {
                let left = row.iter().position(|cell| *cell == '┌')?;
                let right = row.iter().position(|cell| *cell == '┐')?;
                Some((top, left, right))
            })
            .flatten()
    });
    let inside = |row: &[char]| -> String {
        match boxed {
            Some((_, left, right)) => row
                .get(left + 1..right.min(row.len()))
                .unwrap_or_default()
                .iter()
                .collect(),
            None => row.iter().collect(),
        }
    };
    rows.iter()
        .skip(boxed.map_or(0, |(top, _, _)| top + 1))
        .take_while(|row| boxed.is_none_or(|(_, left, _)| row.get(left) != Some(&'└')))
        .map(|row| inside(row).trim().to_owned())
        .filter(|row| !row.is_empty())
        .collect()
}

/// The rendered entry for the Relay at `address`: the row naming it, and how
/// it stands on the row beneath.
fn entry(screen: &str, address: &str) -> String {
    let rows = screen.lines().collect::<Vec<_>>();
    let named = rows
        .iter()
        .position(|row| row.contains(address))
        .unwrap_or_else(|| panic!("a row names {address}: {screen}"));
    rows[named..=(named + 1).min(rows.len() - 1)].join("\n")
}

fn direct() -> Way {
    Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7777)))
}

fn relay(address: &str) -> Relay {
    Relay {
        address: address.to_owned(),
        state: RelayState::LoginNeeded,
        unreachable: None,
        account: None,
        login: None,
        serve_through: false,
        login_needed_notice: None,
        pinned_in: None,
    }
}

fn logged_in(address: &str) -> Relay {
    Relay {
        state: RelayState::LoggedIn,
        account: Some(octocat()),
        ..relay(address)
    }
}

fn serving_through(relay: Relay) -> Relay {
    Relay {
        serve_through: true,
        ..relay
    }
}

fn with_login(relay: Relay, login: RelayLogin) -> Relay {
    Relay {
        login: Some(login),
        ..relay
    }
}

fn octocat() -> RelayAccount {
    RelayAccount {
        provider: "github".to_owned(),
        username: "octocat".to_owned(),
    }
}

fn pending() -> RelayLogin {
    RelayLogin {
        attempt: uuid::Uuid::from_u128(1),
        instructions: Some(shaman_protocol::RelayLoginInstructions {
            verification_uri: VISIT.to_owned(),
            user_code: CODE.to_owned(),
        }),
        outcome: RelayLoginOutcome::Pending,
    }
}

fn done(login: RelayLogin) -> RelayLogin {
    RelayLogin {
        outcome: RelayLoginOutcome::Done { account: octocat() },
        ..login
    }
}

#[test]
fn selected_relay_has_one_keyboard_row_after_lapse_and_clear_exposes_recovery() {
    for lapsed in [serving_through(relay(COMPANY)), logged_in(COMPANY)] {
        let mut app = serve_on(vec![serving_through(logged_in(COMPANY))]);
        push(&mut app, 2, vec![lapsed]);
        let shown = prose(&app);
        assert_eq!(shown.matches(COMPANY).count(), 1, "{shown}");
        assert!(shown.contains("Space clears"), "{shown}");
        assert_eq!(
            press(&mut app, KeyCode::Char(' ')),
            ApplicationTransition::Continue
        );
        assert!(prose(&app).contains("[-] Relay"));
        assert_eq!(issuance(press(&mut app, KeyCode::Enter)).1.ways, [direct()]);
    }
}

#[test]
fn sole_relay_becoming_unreachable_requires_a_frame_but_allows_creation() {
    let mut app = listening_application(ListenerState::Off);
    push(&mut app, 1, vec![serving_through(logged_in(COMPANY))]);
    open_serve(&mut app, vec![]);
    assert!(prose(&app).contains("[x] Relay"));
    let unreachable = serving_through(Relay {
        state: RelayState::Unreachable,
        ..logged_in(COMPANY)
    });
    push(&mut app, 2, vec![unreachable.clone()]);
    assert_eq!(
        press_with_no_frame(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let shown = prose(&app);
    assert!(
        shown.contains("only selected relay is unreachable"),
        "{shown}"
    );
    push(
        &mut app,
        3,
        vec![unreachable, serving_through(logged_in(OTHER))],
    );
    let (_, offer) = issuance(press_with_no_frame(&mut app, KeyCode::Enter));
    assert_eq!(offer.ways, [Way::Relay(COMPANY.into())]);
}

#[test]
fn serving_refresh_retains_issuance_refusal_and_distinguishes_failed_from_empty_scans() {
    let mut app = serving_application(true);
    open_serve(&mut app, vec![direct()]);
    let (request, _) = issuance(press(&mut app, KeyCode::Enter));
    let error = "Network addresses changed. Review the ways and create the invite again.";
    app.handle_event(ApplicationEvent::InviteIssuanceFailed {
        request,
        error: shaman_client_model::invite_ways::IssueFailure::Refused(Box::new(
            shaman::protocol::SessionError {
                identity_problem: None,
                ..shaman::protocol::SessionError::new(
                    shaman::protocol::SessionErrorCode::InvalidInviteWays,
                    error,
                )
            },
        )),
    })
    .unwrap();
    let refresh = |app: &mut Application, addresses, scan_error| {
        assert_eq!(
            app.handle_event(ApplicationEvent::Managed(
                ManagedEvent::ServingDirectAddresses(shaman::protocol::InviteSources {
                    addresses,
                    scan_error,
                    ..Default::default()
                })
            ))
            .unwrap(),
            ApplicationTransition::Continue
        );
    };
    let Way::Direct(address) = direct() else {
        unreachable!()
    };
    refresh(&mut app, vec![address], None);
    assert!(prose(&app).contains(error));
    refresh(
        &mut app,
        vec![address],
        Some("Interface scan failed".into()),
    );
    assert!(prose(&app).contains("10.0.0.8"));
    refresh(&mut app, vec![], None);
    let shown = prose(&app);
    assert!(
        shown.contains("No usable network addresses") && !shown.contains("10.0.0.8"),
        "{shown}"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
}

#[test]
fn failed_serving_preparation_keeps_available_relay_selectable() {
    let mut app = listening_application(ListenerState::Off);
    push(&mut app, 1, vec![serving_through(logged_in(COMPANY))]);
    let request = begin_serving(&mut app);
    app.handle_event(ApplicationEvent::ServingPreparationFailed {
        request,
        error: "Listener failed".into(),
        identity_problem: None,
    })
    .unwrap();
    assert!(prose(&app).contains("[x] Relay"));
    press(&mut app, KeyCode::Char(' '));
    assert!(prose(&app).contains("[ ] Relay"));
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(
        issuance(press(&mut app, KeyCode::Enter)).1.ways,
        [Way::Relay(COMPANY.into())]
    );
}

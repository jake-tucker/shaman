//! The view `/serve` opens on: how this machine serves, the Peers paired with
//! it and the Invite that stands, with what each Peer may do edited there and
//! Peers removed. Opening it turns nothing on and issues nothing.

use shaman_client_model::access::{PeerAnswer, PeerAsk};

use std::net::{Ipv4Addr, SocketAddr};

use crate::tui_rendering::support::{
    assert_says, begin_invite, deliver_listener, deliver_peers, deliver_settings, offering,
    open_at, rendered_application_rows_at, said, type_terminal_text,
};
use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        EffectiveSettings, InviteStanding, InviteState, IssuedInvite, ListenerState, Peer,
        PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling, SessionTimestamp, StatedGrant,
        UpdatePeerRequest, Way,
    },
    tui::{Application, ApplicationEvent, ApplicationTransition, SemanticCommandId, ServeRequest},
};

fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    // A terminal says Shift beside a capital where it can tell.
    let modifiers = match code {
        KeyCode::Char(character) if character.is_uppercase() => KeyModifiers::SHIFT,
        _ => KeyModifiers::NONE,
    };
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
        .expect("take a key")
}

fn press_each(application: &mut Application, codes: impl IntoIterator<Item = KeyCode>) {
    for code in codes {
        assert_eq!(press(application, code), ApplicationTransition::Continue);
    }
}

fn peer(name: &str, grant: PeerGrant) -> Peer {
    Peer {
        id: format!("peer-{name}"),
        fingerprint: format!("{name}0123456789abcdef"),
        name: name.to_owned(),
        behind: false,
        connected: false,
        paired_at: None,
        last_seen_at: None,
        grant: grant.into(),
        identity: None,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        network_sharing: Default::default(),
    }
}

fn ago(minutes: u64) -> Option<SessionTimestamp> {
    Some(SessionTimestamp(
        SessionTimestamp::now().0 - minutes * 60_000,
    ))
}

/// A desk that works here, connected, and a phone that only reads, which went a
/// while ago and is too old to be let in.
pub(super) fn two_peers() -> Vec<Peer> {
    vec![
        Peer {
            connected: true,
            paired_at: ago(3 * 24 * 60),
            ..peer("desk", PeerGrantPreset::Full.grant())
        },
        Peer {
            behind: true,
            paired_at: ago(90),
            last_seen_at: ago(2 * 60),
            ..peer("phone", PeerGrantPreset::Observe.grant())
        },
    ]
}

/// An Application whose Server serves, or does not, with `peers` paired.
fn application(serving: bool, peers: Vec<Peer>) -> Application {
    let mut application = super::support::access_application();
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = serving;
    settings.serving.port = 7777;
    deliver_settings(&mut application, settings);
    let listener = if serving {
        open_at(7777)
    } else {
        ListenerState::Off
    };
    deliver_listener(&mut application, listener);
    deliver_peers(&mut application, peers);
    application
}

pub(super) fn opened(serving: bool, peers: Vec<Peer>) -> Application {
    let mut application = application(serving, peers);
    type_terminal_text(&mut application, "/serve");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "nothing is asked of the server"
    );
    application
}

#[test]
fn serve_and_peers_open_on_the_peers_turning_nothing_on_and_issuing_nothing() {
    for command in ["/serve", "/peers"] {
        let mut application = application(false, two_peers());
        type_terminal_text(&mut application, command);
        assert_eq!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::Continue,
            "{command} asks nothing of the server"
        );
        assert_says(
            &application,
            "Serving is off, so no peer can connect. Serving saved off",
        );
        assert_says(&application, "i review serving and invite");
        let titled = rendered_application_rows_at(&application, 120, 40).join("\n");
        assert!(titled.contains("┌ Serving and peers "), "{titled}");
        assert_says(&application, "Paired peers (2)");
        assert_says(&application, "desk · Connected");
        assert_says(&application, "Full · desk0123 · Paired 3 days ago");
        assert_says(&application, "phone · Last seen 2 hours ago");
        assert_says(&application, "Observe · ask · phone012 · Paired 1 hour ago");
        assert_says(&application, "Too old · update Shaman there");
        let text = said(&application, (120, 40));
        assert!(!text.contains("Fresh invite"), "{text}");
        let lower = text.to_lowercase();
        assert!(
            !lower.contains("version") && !lower.contains("floor"),
            "{text}"
        );
    }
}

#[test]
fn the_view_says_how_serving_stands_and_follows_it() {
    let mut application = opened(true, Vec::new());
    assert_says(&application, "Serving is on · listening on TCP [::]:7777");
    assert_says(&application, "No peers paired yet");

    deliver_listener(
        &mut application,
        ListenerState::Failed {
            reason: "address already in use".to_owned(),
        },
    );
    assert_says(
        &application,
        "Serving is on, and its TCP listener is not listening: address already in use",
    );
    deliver_listener(&mut application, ListenerState::Off);
    assert_says(&application, "Serving is on · its listener is off");
}

#[test]
fn the_peers_are_followed_as_they_come_go_and_change_with_the_keys_on_the_same_one() {
    let mut application = opened(true, two_peers());
    press_each(&mut application, [KeyCode::Down]);
    assert_says(&application, "› phone");

    let mut peers = two_peers();
    peers.insert(0, peer("attic", PeerGrant::new([], PostureCeiling::Ask)));
    peers[1].connected = false;
    peers[2].connected = true;
    deliver_peers(&mut application, peers);
    assert_says(&application, "Paired peers (3)");
    assert_says(&application, "attic · Last seen not recorded Paused");
    assert_says(&application, "› phone · Connected");

    deliver_peers(&mut application, vec![two_peers().remove(0)]);
    assert_says(&application, "› desk");
}

#[test]
fn an_invite_is_begun_by_a_key_of_its_own_and_gives_what_is_chosen() {
    let mut application = application(false, Vec::new());
    let request = begin_invite(&mut application);
    let way = Way::Direct(SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 7777)));
    deliver_listener(&mut application, open_at(7777));
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![way.clone()],
            addresses_unavailable: None,
        })
        .expect("load the ways");
    let review = said(&application, (140, 40));
    for detail in [
        "Observe / ask",
        "Operate / routine",
        "Full / unrestricted",
        "Read GitHub",
        "Change GitHub",
        "as this machine is signed in to GitHub",
        "first device gets access here",
        "entire previous grant",
    ] {
        assert!(review.contains(detail), "{detail}: {review}");
    }
    assert_says(&application, "Whoever redeems it gets: Operate · routine");

    // Let go of, what was changed there changes nothing.
    press_each(
        &mut application,
        [KeyCode::Char('g'), KeyCode::Right, KeyCode::Esc],
    );
    assert_says(&application, "Whoever redeems it gets: Operate · routine");

    press_each(&mut application, [KeyCode::Char('g')]);
    assert_says(&application, "What whoever redeems the invite may do here");
    assert_says(&application, "› Preset  ‹ Operate ›");
    press_each(&mut application, [KeyCode::Left]);
    assert_says(&application, "[x] Read sessions [ ] Operate sessions");
    // Reading what agents used, and work up to the contained limit, besides.
    press_each(&mut application, [KeyCode::Down; 4]);
    press_each(&mut application, [KeyCode::Char(' ')]);
    // Past reading and changing GitHub, network read, and letting its agents act.
    press_each(&mut application, [KeyCode::Down; 5]);
    press_each(&mut application, [KeyCode::Right; 2]);
    press_each(&mut application, [KeyCode::Enter]);
    assert_says(&application, "Whoever redeems it gets: Custom · contained");
    // Render at a standard 80×24 terminal so the inline sharing disclosure is
    // visible before pressing Enter (assert_says finishes on a tiny terminal
    // where the disclosure intentionally yields).
    let _ = said(&application, (80, 24));

    let ApplicationTransition::IssueInvite { request, issuance } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter issues the invite");
    };
    let grant = PeerGrant::new(
        [PeerCapability::SessionsRead, PeerCapability::UsageRead],
        PostureCeiling::Contained,
    );
    assert_eq!(
        issuance,
        offering(vec![way.clone()])
            .granting(grant)
            .with_reviewed_sharing(true, false, true)
    );
    application
        .handle_event(ApplicationEvent::InviteIssued {
            request,
            invite: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: "shaman-v1-example".into(),
                serial: 1,
                ways: vec![way],
            },
        })
        .expect("show the invite");
    assert_says(&application, "Fresh invite · Custom · contained");
    assert!(!said(&application, (120, 40)).contains("shaman-v1-example"));
    press_each(&mut application, [KeyCode::Char('t')]);
    assert_says(&application, "shaman-v1-example");

    // It is there as long as it stands, whatever is closed meanwhile.
    press_each(&mut application, [KeyCode::Esc]);
    type_terminal_text(&mut application, "/peers");
    press_each(&mut application, [KeyCode::Enter]);
    assert!(!said(&application, (120, 40)).contains("shaman-v1-example"));
    press_each(&mut application, [KeyCode::Char('t')]);
    assert_says(&application, "shaman-v1-example");
    press_each(&mut application, [KeyCode::Esc]);
    stands(&mut application, 1, InviteState::Expired);
    type_terminal_text(&mut application, "/peers");
    press_each(&mut application, [KeyCode::Enter]);
    let text = said(&application, (120, 40));
    assert!(
        !text.contains("shaman-v1-example") && !text.contains("no longer works"),
        "one that ended unseen says nothing: {text}"
    );
}

fn stands(application: &mut Application, serial: u64, state: InviteState) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::InviteStanding(
            InviteStanding {
                bound: vec![],
                serial,
                state,
                live: None,
                redeemed_by: None,
            },
        )))
        .expect("hear how the invite stands");
}

#[test]
fn an_invite_issued_elsewhere_is_said_to_stand() {
    let mut application = opened(true, Vec::new());
    let elsewhere = "An invite not shown here still stands; issuing another replaces it";
    stands(&mut application, 4, InviteState::Standing);
    assert_says(&application, elsewhere);
    stands(&mut application, 4, InviteState::Spent);
    let text = said(&application, (120, 40));
    assert!(!text.contains(elsewhere), "{text}");
}

/// Going back from the picker leaves the view, which is closed from there.
#[test]
fn esc_goes_back_from_an_invite_to_the_peers() {
    let mut application = application(true, two_peers());
    begin_invite(&mut application);
    press_each(&mut application, [KeyCode::Esc]);
    assert_says(&application, "Paired peers (2)");
    press_each(&mut application, [KeyCode::Esc]);
    let closed = rendered_application_rows_at(&application, 120, 40).join("\n");
    assert!(!closed.contains("Paired peers"), "{closed}");
}

/// The one change `transition` asks for, under its request, of the Peer it
/// names.
fn saving(transition: ApplicationTransition) -> (ServeRequest, String, UpdatePeerRequest) {
    let ApplicationTransition::Peers(PeerAsk::Update {
        request_id: request,
        peer_id,
        request: update,
    }) = transition
    else {
        panic!("saving asks for one change: {transition:?}");
    };
    (request, peer_id, update)
}

fn answer(application: &mut Application, request: ServeRequest, result: Result<(), String>) {
    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::Updated {
            request_id: request,
            result,
        }))
        .expect("hear what came of the change");
}

#[test]
fn what_a_peer_may_do_is_edited_in_place_and_saved_as_one_change() {
    for begin in [KeyCode::Enter, KeyCode::Char('e')] {
        let mut application = opened(true, two_peers());
        press_each(&mut application, [begin]);
        assert_says(&application, "What desk may do here");
        assert_says(&application, "‹ Full ›");
        assert_says(&application, "[x] Let its agents act here");
        assert_says(&application, "‹ Unrestricted ›");

        // Down to letting its Agents act, past GitHub's two and network read,
        // and then to the limit.
        press_each(&mut application, [KeyCode::Down; 8]);
        press_each(&mut application, [KeyCode::Char(' ')]);
        assert_says(&application, "[ ] Let its agents act here");
        assert_says(
            &application,
            "Saving stops and deletes this peer's delegated work. Top-level sessions stay.",
        );
        press_each(&mut application, [KeyCode::Down, KeyCode::Left]);
        assert_says(&application, "‹ Contained ›");

        press_each(&mut application, [KeyCode::Enter]);
        assert_says(&application, "Enter cancel");
        press_each(&mut application, [KeyCode::Right]);
        assert_says(&application, "Enter confirm");
        let (request, peer_id, update) = saving(press(&mut application, KeyCode::Enter));
        assert_eq!(peer_id, "peer-desk");
        assert_eq!(
            update,
            UpdatePeerRequest {
                grant: StatedGrant {
                    capabilities: None,
                    posture_ceiling: Some(PostureCeiling::Contained),
                },
                add_capabilities: Vec::new(),
                expected_revision: Some(0),
                remove_capabilities: vec![PeerCapability::AgentsRemote],
            }
        );
        assert_says(&application, "Saving…");
        press_each(&mut application, [KeyCode::Enter, KeyCode::Left]);
        assert_says(&application, "‹ Contained ›");

        answer(&mut application, request, Ok(()));
        let mut peers = two_peers();
        peers[0].grant = PeerGrant::new(
            PeerGrantPreset::Operate.capabilities().iter().copied(),
            PostureCeiling::Contained,
        )
        .into();
        deliver_peers(&mut application, peers);
        assert_says(&application, "Operate · contained · desk0123");
    }
}

#[test]
fn expanding_network_read_in_tui_peer_and_invite_editors_shows_review_and_requires_confirmation() {
    // 1. Peer editor: upgrading an existing Full peer (without network:read)
    //    shows the review text and requires confirmation before saving.
    let upgraded_full = Peer {
        id: "peer-studio".to_owned(),
        fingerprint: "11223344".repeat(8),
        name: "studio".to_owned(),
        behind: false,
        connected: true,
        saved_grant: None,
        grant_revision: 0,
        active_paths: Vec::new(),
        paired_at: None,
        last_seen_at: None,
        grant: PeerGrantPreset::Full.unreviewed_grant().into(),
        identity: None,
        network_sharing: Default::default(),
    };
    let mut application = opened(true, vec![upgraded_full]);
    press_each(&mut application, [KeyCode::Enter]);
    // Toggle Read network observations (row 7 under Preset).
    press_each(&mut application, [KeyCode::Down; 7]);
    press_each(&mut application, [KeyCode::Char(' ')]);
    assert_says(&application, "Review network read access");
    assert_says(&application, "Reading is separate from connection sharing");
    assert_says(&application, "Enter review");

    // First Enter arms confirmation without saving.
    let first = press(&mut application, KeyCode::Enter);
    assert!(
        !matches!(first, ApplicationTransition::Peers(PeerAsk::Update { .. })),
        "first Enter must not save without review confirmation: {first:?}"
    );
    assert_says(
        &application,
        "Press Enter again to confirm granting network read access.",
    );
    assert_says(&application, "Enter confirm");

    assert_says(&application, "+ Read network observations");
    // Second Enter confirms and emits the UpdatePeer request.
    let (_request, peer_id, update) = saving(press(&mut application, KeyCode::Enter));
    assert_eq!(peer_id, "peer-studio");
    assert!(
        update
            .add_capabilities
            .contains(&PeerCapability::NetworkRead)
    );

    // 2. Invite editor: ordinary fresh invites start with Operate (including
    //    network:read) and sharing on (#1292). Switching to Observe removes
    //    network:read; re-enabling network:read shows the review text and
    //    requires confirmation before keeping the grant.
    let mut invite_app = self::application(true, Vec::new());
    let way = Way::Direct("192.168.1.20:7777".parse().unwrap());
    let request = begin_invite(&mut invite_app);
    deliver_listener(&mut invite_app, open_at(7777));
    invite_app
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![way.clone()],
            addresses_unavailable: None,
        })
        .expect("load the ways");
    // Default fresh invite starts with Operate (network:read on) and sharing on.
    press_each(&mut invite_app, [KeyCode::Char('g')]);
    // Switch from Operate to Observe (removes network:read) and keep it.
    press_each(&mut invite_app, [KeyCode::Left, KeyCode::Enter]);
    // Re-open grant editor and expand network:read -> requires review confirmation.
    press_each(&mut invite_app, [KeyCode::Char('g')]);
    press_each(&mut invite_app, [KeyCode::Down; 7]);
    press_each(&mut invite_app, [KeyCode::Char(' ')]);
    assert_says(&invite_app, "Review network read access");
    assert!(
        said(&invite_app, (140, 40)).contains("Relationships this machine may currently report:")
    );
    assert_says(&invite_app, "Enter review");

    // First Enter keeps the editor open and arms confirmation.
    press_each(&mut invite_app, [KeyCode::Enter]);
    assert_says(
        &invite_app,
        "Press Enter again to confirm granting network read access.",
    );
    assert_says(&invite_app, "Enter confirm");

    // Esc cancels without granting network:read on the invite; render the picker
    // so the inline disclosure is shown before issuing.
    press_each(&mut invite_app, [KeyCode::Esc]);
    assert!(said(&invite_app, (140, 40)).contains("[x] Share connection details (s to toggle)"));
    let ApplicationTransition::IssueInvite { issuance, .. } =
        press(&mut invite_app, KeyCode::Enter)
    else {
        panic!("Enter issues the invite");
    };
    assert!(
        !issuance.grant.grant().unwrap().reads_network(),
        "cancelled invite review must not grant network:read"
    );
    assert!(issuance.network_sharing_reviewed);
    assert_eq!(issuance.network_sharing, Some(true));

    // Fresh default invite: after rendering inline disclosure + local eligible
    // relationships preview, pressing `s` toggles sharing off explicitly;
    // without rendering disclosure, issuing stays unreviewed/private.
    let mut unshown_app = self::application(true, Vec::new());
    let request = begin_invite(&mut unshown_app);
    deliver_listener(&mut unshown_app, open_at(7777));
    unshown_app
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![way.clone()],
            addresses_unavailable: None,
        })
        .expect("load the ways");
    let ApplicationTransition::IssueInvite { issuance, .. } =
        press(&mut unshown_app, KeyCode::Enter)
    else {
        panic!("Enter issues unreviewed private invite when disclosure was never shown");
    };
    assert!(!issuance.network_sharing_reviewed);
    assert_eq!(issuance.network_sharing, None);
    assert!(!issuance.grant.grant().unwrap().reads_network());

    let mut confirmed_app = self::application(true, Vec::new());
    let request = begin_invite(&mut confirmed_app);
    deliver_listener(&mut confirmed_app, open_at(7777));
    confirmed_app
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![way],
            addresses_unavailable: None,
        })
        .expect("load the ways");
    let picker_text = said(&confirmed_app, (140, 40));
    assert!(picker_text.contains("[x] Share connection details (s to toggle)"));
    assert!(picker_text.contains("Relationships this machine may currently report:"));
    assert!(picker_text.contains("full identity fingerprints"));
    press_each(&mut confirmed_app, [KeyCode::Char('s')]);
    assert!(said(&confirmed_app, (140, 40)).contains("[ ] Share connection details (s to toggle)"));
    let ApplicationTransition::IssueInvite { issuance, .. } =
        press(&mut confirmed_app, KeyCode::Enter)
    else {
        panic!("Enter issues the reviewed invite after toggling sharing");
    };
    assert!(issuance.network_sharing_reviewed);
    assert_eq!(issuance.network_sharing, Some(false));
    assert!(issuance.network_sharing_explicit);
    assert!(issuance.grant.grant().unwrap().reads_network());
}

#[test]
fn an_edit_is_let_go_of_by_esc_and_asks_for_nothing_where_nothing_changed() {
    let mut application = opened(true, two_peers());
    press_each(
        &mut application,
        [KeyCode::Enter, KeyCode::Right, KeyCode::Esc],
    );
    assert_says(&application, "Full · desk0123");
    assert_says(&application, "Paired peers (2)");

    press_each(&mut application, [KeyCode::Enter, KeyCode::Enter]);
    assert_says(&application, "Paired peers (2)");
}

#[test]
fn lowering_a_limit_says_what_it_does_to_what_is_running() {
    let mut application = opened(true, two_peers());
    press_each(&mut application, [KeyCode::Enter, KeyCode::Up]);
    assert_says(&application, "Nothing asks, and nothing is refused");
    press_each(&mut application, [KeyCode::Left]);
    assert_says(
        &application,
        "Saving holds whatever its agents have running here to this limit, and interrupts what \
         cannot change while it works.",
    );
}

#[test]
fn a_change_refused_says_why_and_is_still_there_to_save() {
    let mut application = opened(true, two_peers());
    press_each(&mut application, [KeyCode::Enter, KeyCode::Right]);
    assert_says(&application, "‹ Paused ›");
    press_each(&mut application, [KeyCode::Enter]);
    press_each(&mut application, [KeyCode::Right]);
    let (first, _, asked) = saving(press(&mut application, KeyCode::Enter));
    let why = "the peers could not be written";
    answer(&mut application, first, Err(why.to_owned()));
    assert_says(&application, why);
    assert_says(&application, "‹ Paused ›");
    press_each(&mut application, [KeyCode::Enter, KeyCode::Right]);
    let (again, _, asked_again) = saving(press(&mut application, KeyCode::Enter));
    assert_eq!(asked_again, asked);

    // An answer to the first, come late, is not one to the second.
    answer(&mut application, first, Ok(()));
    assert_says(&application, "Saving…");
    answer(&mut application, again, Ok(()));
    assert_says(&application, "Paired peers (2)");
}

/// Left before its answer, an edit refused says so beside the peers.
#[test]
fn a_change_refused_once_its_editor_is_left_says_why_beside_the_peers() {
    let mut application = opened(true, two_peers());
    press_each(&mut application, [KeyCode::Enter, KeyCode::Right]);
    press_each(&mut application, [KeyCode::Enter]);
    press_each(&mut application, [KeyCode::Right]);
    let (request, ..) = saving(press(&mut application, KeyCode::Enter));
    press_each(&mut application, [KeyCode::Esc]);
    answer(
        &mut application,
        request,
        Err("the peers could not be written".to_owned()),
    );
    assert_says(&application, "the peers could not be written");
    assert_says(&application, "Paired peers (2)");
}

/// With Peers paired and Serving deliberately off, beginning an Invite lets them
/// in, and going back leaves it so: both are said before and after.
#[test]
fn beginning_an_invite_says_it_turns_serving_on_and_whom_that_lets_in() {
    let mut application = application(false, two_peers());
    let request = begin_invite(&mut application);
    let mut settings = EffectiveSettings::default();
    settings.serving.enabled = true;
    deliver_settings(&mut application, settings);
    deliver_listener(&mut application, open_at(7777));
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: Vec::new(),
            addresses_unavailable: None,
        })
        .expect("load the ways");
    assert_says(
        &application,
        "Serving was off and is now on, so the 2 peers paired with it can connect. Going back \
         leaves it on; /settings turns it off",
    );
    press_each(&mut application, [KeyCode::Esc]);
    assert_says(&application, "Serving is on · listening on TCP");
    assert_says(&application, "i issue invite");

    // Where it was on already, nothing of that is said.
    let mut application = self::application(true, two_peers());
    let request = begin_invite(&mut application);
    application
        .handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: Vec::new(),
            addresses_unavailable: None,
        })
        .expect("load the ways");
    let picker = said(&application, (140, 40));
    assert!(!picker.contains("now on"), "{picker}");
}

#[test]
fn an_edit_is_over_where_its_peer_is_removed_from_elsewhere() {
    let mut application = opened(true, two_peers());
    press_each(&mut application, [KeyCode::Enter, KeyCode::Right]);
    deliver_peers(&mut application, vec![two_peers().remove(1)]);
    assert_says(
        &application,
        "That peer is no longer paired with this machine",
    );
    assert_says(&application, "Paired peers (1)");
}

#[test]
fn one_peer_is_removed_by_a_key_pressed_twice() {
    let mut application = opened(true, two_peers());
    press_each(&mut application, [KeyCode::Down, KeyCode::Char('x')]);
    assert_says(&application, "Remove “phone”?");
    assert_says(&application, "Ordinary sessions remain.");
    assert_says(&application, "x confirm removal");
    // Every other key puts it down, and does nothing else.
    press_each(&mut application, [KeyCode::Char('i')]);
    let text = said(&application, (120, 40));
    assert!(!text.contains("Remove “phone”?"), "{text}");
    press_each(&mut application, [KeyCode::Char('x')]);
    press_each(&mut application, [KeyCode::Char('X')]);
    let text = said(&application, (120, 40));
    assert!(!text.contains("Remove"), "{text}");

    press_each(&mut application, [KeyCode::Char('x')]);
    let ApplicationTransition::Peers(PeerAsk::Remove {
        paired_at: _,
        request_id,
        peer_id,
    }) = press(&mut application, KeyCode::Char('x'))
    else {
        panic!("second press removes one peer")
    };
    assert_eq!(peer_id, "peer-phone");
    assert_says(&application, "Removing…");
    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::Removed {
            request_id,
            result: Err("the server did not answer".to_owned()),
        }))
        .expect("hear it failed");
    assert_says(&application, "the server did not answer");
}

/// The key is pressed on a Peer, and stays on it however the list moves before
/// the second press.
#[test]
fn a_removal_armed_is_of_the_peer_it_was_armed_on_wherever_that_moves() {
    let mut peers = two_peers();
    let mut application = opened(true, peers.clone());
    press_each(&mut application, [KeyCode::Char('x')]);
    assert_says(&application, "Remove “desk”?");
    peers.insert(0, peer("attic", PeerGrantPreset::Operate.grant()));
    deliver_peers(&mut application, peers);
    assert_says(&application, "Remove “desk”?");
    assert_says(&application, "› desk");
    let ApplicationTransition::Peers(PeerAsk::Remove {
        paired_at: _,
        request_id: _,
        peer_id,
    }) = press(&mut application, KeyCode::Char('x'))
    else {
        panic!("second press removes one peer")
    };
    assert_eq!(peer_id, "peer-desk");
}

#[test]
fn every_peer_is_removed_at_once_by_a_key_pressed_twice_naming_how_many() {
    let mut application = opened(true, two_peers());
    press_each(&mut application, [KeyCode::Char('X')]);
    assert_says(&application, "Remove all 2 peers of this server?");
    assert_says(
        &application,
        "any invite not yet redeemed stops working. X confirm removing all 2",
    );

    // Another pairing meanwhile puts it down: it was asked of two.
    let mut three = two_peers();
    three.push(peer("attic", PeerGrantPreset::Operate.grant()));
    deliver_peers(&mut application, three);
    let text = said(&application, (120, 40));
    assert!(!text.contains("Remove all"), "{text}");

    press_each(&mut application, [KeyCode::Char('X')]);
    assert_says(&application, "Remove all 3 peers of this server?");
    let ApplicationTransition::Peers(PeerAsk::RemoveEvery { request_id, .. }) =
        press(&mut application, KeyCode::Char('X'))
    else {
        panic!("second press removes all peers")
    };
    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::Removed {
            request_id,
            result: Ok(()),
        }))
        .expect("hear they are removed");
    deliver_peers(&mut application, Vec::new());
    assert_says(&application, "No peers paired yet");
}

/// What asks for the second press, and the keys, are whole at any size, as is
/// the Peer it is of.
#[test]
fn a_removal_is_asked_for_whole_however_short_the_terminal() {
    let mut application = opened(
        true,
        (0..12)
            .map(|index| {
                peer(
                    &format!("machine-{index:02}"),
                    PeerGrantPreset::Full.grant(),
                )
            })
            .collect(),
    );
    press_each(&mut application, [KeyCode::Down; 7]);
    press_each(&mut application, [KeyCode::Char('x')]);
    for size in [(120, 40), (80, 24), (80, 14), (60, 14)] {
        let text = said(&application, size);
        for wanted in [
            "Remove “machine-07”?",
            "Ordinary sessions remain.",
            "› machine-07",
            "x confirm removal",
            "any other key cancels",
        ] {
            assert!(text.contains(wanted), "{wanted:?} at {size:?}: {text}");
        }
    }
}

#[test]
fn the_acts_of_the_view_have_names_of_their_own() {
    for (command, id) in [
        (SemanticCommandId::ServeIssueInvite, "serve.invite.begin"),
        (SemanticCommandId::ServeInvitePhone, "serve.invite.phone"),
        (SemanticCommandId::ServeInviteGrant, "serve.invite.grant"),
        (SemanticCommandId::ServeEditPeer, "serve.peer.edit"),
        (SemanticCommandId::ServeGrantSave, "serve.grant.save"),
        (SemanticCommandId::ServeGrantCancel, "serve.grant.cancel"),
        (SemanticCommandId::ServeRemovePeer, "serve.peer.remove"),
        (
            SemanticCommandId::ServeRemoveEveryPeer,
            "serve.peers.remove",
        ),
    ] {
        assert_eq!(command.as_str(), id);
    }
}

#[test]
fn a_connected_paused_peer_reviews_saved_access_before_resuming() {
    let mut peers = two_peers();
    peers[0].grant = PeerGrant::new([], PostureCeiling::Routine).into();
    peers[0].saved_grant = Some(PeerGrantPreset::Observe.grant());
    let mut application = opened(true, peers);
    press_each(&mut application, [KeyCode::Enter]);
    assert_says(&application, "Review saved access");
    let (_, _, update) = saving(press(&mut application, KeyCode::Enter));
    assert_eq!(update.add_capabilities, vec![PeerCapability::SessionsRead]);
    assert_eq!(update.grant.posture_ceiling, Some(PostureCeiling::Ask));
}

#[test]
fn destructive_confirmation_defaults_to_cancel_and_legacy_pause_requires_selection() {
    let mut app = opened(true, two_peers());
    press_each(&mut app, [KeyCode::Enter, KeyCode::Right, KeyCode::Enter]);
    assert_says(&app, "Enter cancel");
    press_each(&mut app, [KeyCode::Enter]);
    assert_says(&app, "Paired peers (2)");
    let mut peers = two_peers();
    peers[0].grant = PeerGrant::new([], PostureCeiling::Ask).into();
    let mut app = opened(true, peers);
    press_each(&mut app, [KeyCode::Enter]);
    assert_says(&app, "Choose permissions to resume access");
    press_each(&mut app, [KeyCode::Enter, KeyCode::Enter, KeyCode::Right]);
    let (_, _, update) = saving(press(&mut app, KeyCode::Enter));
    assert_eq!(update.add_capabilities, vec![PeerCapability::SessionsRead]);
}

#[test]
fn ending_an_invite_is_separate_and_a_replacement_needs_fresh_confirmation() {
    let mut application = opened(true, two_peers());
    stands(&mut application, 41, InviteState::Standing);
    press_each(&mut application, [KeyCode::Char('d')]);
    assert_says(&application, "End invite?");
    stands(&mut application, 42, InviteState::Standing);
    assert_eq!(
        press(&mut application, KeyCode::Char('d')),
        ApplicationTransition::Continue
    );
    assert!(matches!(
        press(&mut application, KeyCode::Char('d')),
        ApplicationTransition::Peers(PeerAsk::EndInvite { serial: 42, .. })
    ));
}

#[test]
fn bulk_removal_with_no_peers_rechecks_an_invite_of_the_same_count() {
    let mut app = opened(true, vec![]);
    stands(&mut app, 41, InviteState::Standing);
    press_each(&mut app, [KeyCode::Char('X')]);
    assert_says(&app, "no peers paired");
    stands(&mut app, 42, InviteState::Standing);
    assert_eq!(
        press(&mut app, KeyCode::Char('X')),
        ApplicationTransition::Continue
    );
    let ApplicationTransition::Peers(PeerAsk::RemoveEvery { review, .. }) =
        press(&mut app, KeyCode::Char('X'))
    else {
        panic!("fresh confirmation")
    };
    assert_eq!(review.invite, Some(42));
}

#[test]
fn bulk_removal_disarms_immediately_on_peer_rename_and_delegated_work_changes() {
    let mut peers = two_peers();
    let mut app = opened(true, peers.clone());
    press_each(&mut app, [KeyCode::Char('X')]);
    peers[0].name = "renamed".into();
    deliver_peers(&mut app, peers.clone());
    assert!(!said(&app, (120, 40)).contains("X confirm"));
    press_each(&mut app, [KeyCode::Char('X')]);
    assert_says(&app, "renamed");
    let mut offers = shaman_protocol::PairBackOffers::default();
    offers.work.push(shaman_protocol::InboundWork {
        owner: peers[0].id.clone(),
        session: shaman_protocol::SessionId::new(),
        name: "task".into(),
    });
    for _ in 0..2 {
        app.handle_event(ApplicationEvent::Managed(ManagedEvent::PairBack(
            offers.clone(),
        )))
        .unwrap();
        assert!(!said(&app, (120, 40)).contains("X confirm"));
        press_each(&mut app, [KeyCode::Char('X')]);
        assert_says(&app, "X confirm");
        offers.work[0].session = shaman_protocol::SessionId::new();
    }
}

#[test]
fn replacement_needs_a_second_enter_again_if_another_client_wins() {
    let mut app = opened(true, vec![]);
    stands(&mut app, 41, InviteState::Standing);
    let ApplicationTransition::BeginServing { request, .. } = press(&mut app, KeyCode::Char('r'))
    else {
        panic!("r reviews a replacement")
    };
    deliver_listener(&mut app, open_at(7777));
    app.handle_event(ApplicationEvent::ServingPrepared {
        request,
        candidates: vec![Way::Direct(SocketAddr::from(([10, 0, 0, 8], 7777)))],
        addresses_unavailable: None,
    })
    .unwrap();
    for serial in [41, 42] {
        stands(&mut app, serial, InviteState::Standing);
        let _ = said(&app, (140, 40));
        press_each(&mut app, [KeyCode::Enter]);
        let review = said(&app, (140, 40));
        assert!(review.contains("every previous copy"), "{review}");
    }
    let ApplicationTransition::IssueInvite { issuance, .. } = press(&mut app, KeyCode::Enter)
    else {
        panic!("confirmed replacement")
    };
    assert_eq!(issuance.reviewed_invite, Some(42));
}

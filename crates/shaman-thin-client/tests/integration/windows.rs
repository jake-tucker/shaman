//! Two windows of the app over one core, against real Serving Servers in
//! process: each a Client of its own, with its own Landing, listing and
//! notices, over the phone's one identity, Pairings and connections, and one
//! draft kept for both.

use std::sync::{Arc, Mutex};

use crate::support::{self, Gate, Phone, ServingServer, Window, workspace_row};
use shaman::protocol::{PROTOCOL_FLOOR, PROTOCOL_VERSION, Way};
use shaman_pairing::PairingProtocol;
use shaman_thin_client::{
    ActError, BeginsIn, ConversationItem, Draft, DraftListener, ItemKind, LandingOrigin, Listing,
    PairingOutcome, ScopeChoice, WorkspacePicker,
};

/// A side newer than this build that still works with it.
const NEWER_SPEAKING: PairingProtocol = PairingProtocol {
    version: PROTOCOL_VERSION + 1,
    floor: PROTOCOL_FLOOR,
};

/// Pairs `phone` with `server` from its first window, naming it `name`.
async fn pair(phone: &Phone, server: &ServingServer, name: &str) {
    pair_through(phone, server, server.serving_address(), name).await;
}

/// Pairs `phone` with `server` from its first window, by the way at
/// `address`, naming it `name`.
async fn pair_through(
    phone: &Phone,
    server: &ServingServer,
    address: std::net::SocketAddr,
    name: &str,
) {
    let invite = server.invite(vec![Way::Direct(address)]).await;
    assert_eq!(
        phone
            .window
            .confirm_pairing(invite, name.to_owned(), "Pocket".to_owned())
            .await,
        PairingOutcome::Paired {
            name: name.to_owned()
        }
    );
}

fn workspace(holder: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    let path = holder.path().join(name);
    std::fs::create_dir_all(&path).expect("make the Workspace");
    path
}

fn origin(name: &str, workspace: Option<&str>) -> LandingOrigin {
    LandingOrigin::Remote {
        name: name.to_owned(),
        begins_in: BeginsIn::remote(name, workspace),
    }
}

fn choice(listing: &Listing, words: &str) -> Option<ScopeChoice> {
    listing
        .scopes
        .iter()
        .flat_map(|section| &section.choices)
        .find(|choice| choice.words == words)
        .cloned()
}

/// The reference of the Session `window`'s listing shows titled `title`.
async fn listed(window: &Window, title: &str) -> String {
    window
        .listing_until(|listing| listing.active.iter().any(|row| row.title == title))
        .await
        .active
        .into_iter()
        .find(|row| row.title == title)
        .expect("listed")
        .session
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_choice_of_where_to_begin_moves_a_landing_and_nothing_done_in_one_window_moves_anothers()
 {
    let desk = ServingServer::start("thin-windows-landing-desk").await;
    let lab = ServingServer::start("thin-windows-landing-lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    lab.begin(&workspace(&holder, "notes"), "Sort the notes")
        .await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let other = phone.another_window();
    for window in [&*phone, &other] {
        window
            .landing_origin_until(|shown| *shown == origin("desk", Some("shaman")))
            .await;
    }

    // A Session opened elsewhere is read from where it lives.
    let sorted = listed(&phone, "Sort the notes").await;
    let reading = phone.open(&sorted);
    reading
        .frame_until(|frame| frame.place == "lab · notes")
        .await;
    reading.frame_until(|frame| frame.composer.is_some()).await;
    // Narrowing a listing narrows that window's alone.
    let listing = other
        .listing_until(|listing| choice(listing, "All of lab").is_some())
        .await;
    other
        .window
        .narrow_listing(choice(&listing, "All of lab").expect("offered").scope);
    other.listing_until(|listing| listing.title == "lab").await;
    assert_eq!(phone.listing_until(|_| true).await.title, "All workspaces");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    for window in [&*phone, &other] {
        assert_eq!(
            window.landing_origin().await,
            origin("desk", Some("shaman")),
            "neither moves a Landing"
        );
    }
    drop(reading);

    // So does a search.
    phone.window.search_listing("notes".to_owned());
    phone
        .listing_until(|listing| listing.found.as_ref().is_some_and(|found| found.len() == 1))
        .await;
    assert_eq!(other.listing_until(|_| true).await.found, None);

    // Each window's Workspace Picker is searched for itself: searched in one
    // while the other's stands open, the other's is not narrowed.
    let (_open_here, mut here) = phone.hear_workspaces();
    let found_notes = |picker: &Option<WorkspacePicker>| {
        picker
            .as_ref()
            .is_some_and(|picker| workspace_row(picker, "lab", "notes").is_some())
    };
    let picker = tokio::time::timeout(support::PROGRESS_DEADLINE, here.wait_for(found_notes))
        .await
        .expect("listed in time")
        .expect("heard")
        .clone()
        .expect("heard");
    let notes = workspace_row(&picker, "lab", "notes").expect("offered");
    let (_open_there, mut there) = other.hear_workspaces();
    other.window.search_workspaces("shaman".to_owned());
    tokio::time::timeout(
        support::PROGRESS_DEADLINE,
        there.wait_for(|picker| {
            picker.as_ref().is_some_and(|picker| {
                !picker.sections.is_empty() && workspace_row(picker, "lab", "notes").is_none()
            })
        }),
    )
    .await
    .expect("searched in time")
    .expect("heard");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        found_notes(&here.borrow()),
        "the other window's search does not narrow this one's open picker"
    );

    // Choosing in a Workspace Picker moves that window's Landing alone.
    phone.window.choose_workspace(notes).await.expect("chosen");
    phone
        .landing_origin_until(|shown| *shown == origin("lab", Some("notes")))
        .await;
    assert_eq!(other.landing_origin().await, origin("desk", Some("shaman")));

    // A window made now begins at the Remote last chosen in any window, in the
    // Workspace last chosen there, listing every Workspace.
    let third = phone.another_window();
    third
        .landing_origin_until(|shown| *shown == origin("lab", Some("notes")))
        .await;
    assert_eq!(third.listing_until(|_| true).await.title, "All workspaces");

    // The phone keeps the last choice of any window.
    drop((other, third));
    let phone = phone.relaunched();
    phone
        .landing_origin_until(|shown| *shown == origin("lab", Some("notes")))
        .await;

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_workspace_a_landing_stands_in_is_each_windows_own_while_it_lives() {
    let desk = ServingServer::start("thin-windows-remembered").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    desk.begin(&workspace(&holder, "dotfiles"), "Tidy zsh")
        .await;
    let other = phone.another_window();
    phone.choose_workspace("desk", "shaman").await;
    other.choose_workspace("desk", "dotfiles").await;

    let landing = phone
        .landing_until(|landing| landing.workspace.is_some())
        .await;
    assert_eq!(
        landing.workspace.map(|workspace| workspace.name).as_deref(),
        Some("shaman")
    );
    let landing = other
        .landing_until(|landing| landing.workspace.is_some())
        .await;
    assert_eq!(
        landing.workspace.map(|workspace| workspace.name).as_deref(),
        Some("dotfiles")
    );

    // Opening a Session in another Workspace moves neither.
    let zsh = listed(&other, "Tidy zsh").await;
    drop(phone.open(&zsh));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(phone.landing_origin().await, origin("desk", Some("shaman")));

    phone.shutdown();
    desk.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notice_is_each_windows_to_say_and_a_window_made_later_says_it_again() {
    let server = ServingServer::start("thin-windows-notices").await;
    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    let server = server.restarted_speaking(NEWER_SPEAKING).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = server
        .begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    let other = phone.another_window();
    let reference = listed(&phone, "Map the workspace").await;
    let reading = phone.open(&reference);
    reading
        .conversation_until(|items: &[ConversationItem]| {
            items.iter().any(
                |item| matches!(&item.kind, ItemKind::UserMessage { text, .. } if text == "Map the workspace"),
            )
        })
        .await;

    server.send_unknown_change(session).await;
    let said = phone.notice_until(Option::is_some).await.expect("said");
    let words = "The server runs a newer Shaman; some things may not show";
    assert_eq!(said.words, words);
    assert_eq!(
        other
            .notice_until(Option::is_some)
            .await
            .map(|notice| notice.words)
            .as_deref(),
        Some(words),
        "said in the other window too"
    );

    // Seen in one, it stands in the other until it is seen there.
    phone.window.notice_seen(said.id);
    phone.notice_until(Option::is_none).await;
    assert!(other.notice_until(|_| true).await.is_some());

    // A window made later says it again, once.
    let later = phone.another_window();
    let again = later.notice_until(Option::is_some).await.expect("said");
    assert_eq!(again.words, words);
    later.window.notice_seen(again.id);
    server.send_unknown_change(session).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        later.notice_until(|_| true).await,
        None,
        "never said again there"
    );
    assert_eq!(phone.notice_until(|_| true).await, None);

    drop(reading);
    phone.shutdown();
    server.shutdown().await;
}

/// Every draft a listener has been told, in order.
struct Told(Mutex<Vec<Draft>>);

impl DraftListener for Told {
    fn changed(&self, draft: Draft) {
        self.0.lock().unwrap().push(draft);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_draft_is_kept_for_both_windows_and_a_prompt_given_back_lands_in_each() {
    let desk = ServingServer::start("thin-windows-drafts").await;
    let gate = Gate::open(desk.serving_address()).await;
    let mut timings = support::timings();
    // A send still dialling when its bound passes was not sent, and its text
    // goes back.
    timings.redeemer.handshake_timeout = std::time::Duration::from_millis(500);
    timings.act_bound = std::time::Duration::from_millis(200);
    let phone = Phone::with(timings);
    pair_through(&phone, &desk, gate.address(), "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    let other = phone.another_window();
    let reference = listed(&phone, "Map the workspace").await;
    let reading = phone.open(&reference);
    let beside = other.open(&reference);
    reading.frame_until(|frame| frame.composer.is_some()).await;

    // Each field writes over the version it read; what is kept is whichever
    // was written last, and that is what a window opening later reads.
    phone
        .window
        .set_draft(reference.clone(), "Tidy the build".to_owned(), 0);
    other
        .window
        .set_draft(reference.clone(), "Map the docs".to_owned(), 0);
    assert_eq!(phone.window.draft(reference.clone()).text, "Map the docs");
    assert!(
        !phone.window.draft(reference.clone()).written_here,
        "the other window wrote it last"
    );
    assert!(other.window.draft(reference.clone()).written_here);
    let later = phone.another_window();
    assert_eq!(later.window.draft(reference.clone()).text, "Map the docs");
    phone.core.left_front();
    drop(later);

    // Neither field is pushed the other's typing.
    let (told, told_beside) = (
        Arc::new(Told(Mutex::default())),
        Arc::new(Told(Mutex::default())),
    );
    let _subscriptions = [
        phone.window.watch_draft(reference.clone(), told.clone()),
        other
            .window
            .watch_draft(reference.clone(), told_beside.clone()),
    ];
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    phone
        .window
        .set_draft(reference.clone(), "Tidy the build again".to_owned(), 0);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(told_beside.0.lock().unwrap().len(), 1, "told at once alone");

    // A Prompt the core gives back lands in every field of the Session.
    gate.shut_now();
    reading
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|composer| composer.unreachable.is_some())
        })
        .await;
    let failed = reading.session.send("One more thing".to_owned()).await;
    assert!(
        matches!(failed, Err(ActError::Unreachable { .. })),
        "{failed:?}"
    );
    // Each is told what was given back, above the version it holds, to put
    // ahead of its own text.
    let given_back = |told: &Told| {
        told.0.lock().unwrap().last().is_some_and(|draft| {
            draft.version > 0
                && draft
                    .given
                    .iter()
                    .any(|given| given.version == draft.version && given.text == "One more thing")
        })
    };
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        while !given_back(&told) || !given_back(&told_beside) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("given back to both windows' fields");

    drop((reading, beside));
    phone.shutdown();
    desk.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_moves_no_landing_but_to_the_only_remote_and_a_removal_is_said_where_one_stood() {
    let desk = ServingServer::start("thin-windows-pairing-desk").await;
    let lab = ServingServer::start("thin-windows-pairing-lab").await;
    let attic = ServingServer::start("thin-windows-pairing-attic").await;
    let phone = Phone::new();
    let other = phone.another_window();
    assert_eq!(other.landing_origin().await, LandingOrigin::Nowhere);

    // The first Remote paired is where every Landing stands, there being no
    // other; pairing the next moves none.
    pair(&phone, &desk, "desk").await;
    for window in [&*phone, &other] {
        window
            .landing_origin_until(|shown| *shown == origin("desk", None))
            .await;
    }
    pair(&phone, &lab, "lab").await;
    pair(&phone, &attic, "attic").await;
    phone
        .listing_until(|listing| choice(listing, "All of attic").is_some())
        .await;
    for window in [&*phone, &other] {
        assert_eq!(window.landing_origin().await, origin("desk", None));
    }

    phone.choose_remote("lab").await.expect("chosen");
    phone.choose_remote("attic").await.expect("chosen");
    assert_eq!(phone.landing_origin().await, origin("attic", None));
    let servers = phone.servers().await;
    let row = |name: &str| {
        servers
            .remotes
            .iter()
            .find(|row| row.name == name)
            .expect("listed")
            .remote
            .clone()
    };

    // Removed, a Remote is said gone where a Landing stood at it, which goes
    // to the one chosen before it.
    phone
        .core
        .remove_remote(row("attic"))
        .await
        .expect("removed");
    let said = phone.notice_until(Option::is_some).await.expect("said");
    assert_eq!(said.words, "attic was removed. New sessions begin in lab");
    phone
        .landing_origin_until(|shown| *shown == origin("lab", None))
        .await;
    assert_eq!(other.landing_origin().await, origin("desk", None));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        other.notice_until(|_| true).await,
        None,
        "said nothing there"
    );

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
    attic.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_ended_before_any_window_is_said_by_the_first_window_that_stands() {
    let desk = ServingServer::start("thin-windows-ended-early-desk").await;
    let lab = ServingServer::start("thin-windows-ended-early-lab").await;
    let phone = Phone::new();
    pair(&phone, &lab, "lab").await;
    pair(&phone, &desk, "desk").await;
    phone.choose_remote("desk").await.expect("chosen");

    // The app is ended; the desk removes this phone; the core opens again
    // and hears of it before the app asks for any window.
    let fingerprint = phone.fingerprint();
    let ended = phone.ended();
    desk.remove_peer(&fingerprint).await;
    let phone = ended.launched_before_a_window();
    phone
        .servers_until(|servers| servers.remotes.iter().all(|row| row.name != "desk"))
        .await;

    // A window made and never shown, as SwiftUI may make one and let it go,
    // takes nothing; the first to stand says it, and where it now stands, as
    // it was handed back nothing and would have begun there.
    let never = phone.another_window();
    let first = phone.another_window();
    let said = first.notice_until(Option::is_some).await.expect("said");
    drop(never);
    assert_eq!(
        said.words,
        "desk removed this phone; pair with it again to reach it. New sessions begin in lab"
    );
    assert_eq!(first.landing_origin().await, origin("lab", None));
    let second = phone.another_window();
    assert_eq!(second.notice_until(|_| true).await, None, "said once");

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_window_is_handed_back_its_kept_landing_and_scope_and_one_whose_remote_is_gone_falls_to_the_last_chosen_held()
 {
    let desk = ServingServer::start("thin-windows-kept-desk").await;
    let lab = ServingServer::start("thin-windows-kept-lab").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    lab.begin(&workspace(&holder, "notes"), "Sort the notes")
        .await;
    let other = phone.another_window();

    // The first window stands in the desk's shaman and narrows to it; the
    // other is moved to the lab's notes last, where the next would begin.
    phone.choose_workspace("desk", "shaman").await;
    let listing = phone
        .listing_until(|listing| choice(listing, "shaman").is_some())
        .await;
    let shaman = choice(&listing, "shaman").expect("offered").scope;
    phone.window.narrow_listing(shaman.clone());
    other.choose_workspace("lab", "notes").await;
    let kept_here = phone.window.kept_landing().expect("stands somewhere");
    let kept_there = other.window.kept_landing().expect("stands somewhere");
    let scope_here = phone.listing_until(|_| true).await.scope;
    let scope_there = other.listing_until(|_| true).await.scope;
    assert_eq!(scope_here, shaman);

    // After a cold start each window is handed back where its own Landing stood, and
    // its own scope, whatever was last chosen in another.
    drop(other);
    let phone = phone.relaunched_before_a_window();
    // A window begins where one was last chosen.
    phone
        .another_window()
        .landing_origin_until(|shown| *shown == origin("lab", Some("notes")))
        .await;
    let here = phone.window_kept(&kept_here);
    here.window.restore_listing(scope_here);
    let there = phone.window_kept(&kept_there);
    there.window.restore_listing(scope_there);
    assert_eq!(here.landing_origin().await, origin("desk", Some("shaman")));
    assert_eq!(
        here.listing_until(|listing| listing.title != "All workspaces")
            .await
            .scope,
        shaman
    );
    assert_eq!(there.landing_origin().await, origin("lab", Some("notes")));
    assert_eq!(there.listing_until(|_| true).await.title, "All workspaces");

    // Handed back, it is no choice: a window made now begins where one was
    // last chosen.
    let later = phone.another_window();
    later
        .landing_origin_until(|shown| *shown == origin("lab", Some("notes")))
        .await;
    drop(later);

    // One whose Remote is gone falls to the Remote last chosen that is still
    // held, and its scope to every Workspace.
    let desk_row = phone
        .servers()
        .await
        .remotes
        .into_iter()
        .find(|row| row.name == "desk")
        .expect("listed")
        .remote;
    phone.core.remove_remote(desk_row).await.expect("removed");
    drop((here, there));
    let phone = phone.relaunched_before_a_window();
    let here = phone.window_kept(&kept_here);
    here.window.restore_listing(shaman);
    here.landing_origin_until(|shown| *shown == origin("lab", Some("notes")))
        .await;
    assert_eq!(
        here.listing_until(|listing| !listing.active.is_empty())
            .await
            .title,
        "All workspaces"
    );

    // What this build cannot read of what the scene kept moves nothing.
    let unread = phone.window_kept("not a landing");
    unread
        .landing_origin_until(|shown| *shown == origin("lab", Some("notes")))
        .await;

    drop((here, unread));
    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_ended_there_moves_and_is_said_only_where_a_landing_stood_and_once_where_none_stood()
 {
    let desk = ServingServer::start("thin-windows-ended-desk").await;
    let lab = ServingServer::start("thin-windows-ended-lab").await;
    let attic = ServingServer::start("thin-windows-ended-attic").await;
    let phone = Phone::new();
    pair(&phone, &attic, "attic").await;
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let other = phone.another_window();
    let row = |servers: &shaman_thin_client::Servers, name: &str| {
        servers
            .remotes
            .iter()
            .find(|row| row.name == name)
            .expect("listed")
            .remote
            .clone()
    };
    let servers = phone.servers().await;
    // The first window's Landing stands at the lab and the other's at the
    // desk, chosen last, both narrowed to the lab.
    phone.choose_remote("lab").await.expect("chosen");
    other.choose_remote("desk").await.expect("chosen");
    other
        .landing_origin_until(|shown| *shown == origin("desk", None))
        .await;
    let lab_scope = format!("remote/{}", row(&servers, "lab"));
    phone.window.restore_listing(lab_scope.clone());
    other.window.restore_listing(lab_scope);
    phone.listing_until(|listing| listing.title == "lab").await;
    other.listing_until(|listing| listing.title == "lab").await;
    assert_eq!(phone.landing_origin().await, origin("lab", None));
    // Both stand, as windows on screen do.
    assert_eq!(phone.notice_until(|_| true).await, None);
    assert_eq!(other.notice_until(|_| true).await, None);

    // The lab removes this phone: the Landing that stood there goes to the
    // Remote last chosen that is still held, its window saying so; the other
    // says nothing and stays. A scope naming the lab widens in each.
    lab.remove_peer(&phone.fingerprint()).await;
    let said = phone.notice_until(Option::is_some).await.expect("said");
    assert_eq!(
        said.words,
        "lab removed this phone; pair with it again to reach it. New sessions begin in desk"
    );
    phone
        .landing_origin_until(|shown| *shown == origin("desk", None))
        .await;
    phone
        .listing_until(|listing| listing.title == "All workspaces")
        .await;
    other
        .listing_until(|listing| listing.title == "All workspaces")
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        other.notice_until(|_| true).await,
        None,
        "said nothing there"
    );
    assert_eq!(other.landing_origin().await, origin("desk", None));
    phone.window.notice_seen(said.id);

    // Where no window's Landing stood, what the phone is to hear of its
    // Pairing ending is said once, by the first window that stood, and moves
    // nothing.
    attic.remove_peer(&phone.fingerprint()).await;
    let said = phone
        .notice_until(|notice| {
            notice
                .as_ref()
                .is_some_and(|notice| notice.words.starts_with("attic"))
        })
        .await
        .expect("said");
    assert_eq!(
        said.words,
        "attic removed this phone; pair with it again to reach it"
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(other.notice_until(|_| true).await, None, "said once");
    assert_eq!(phone.landing_origin().await, origin("desk", None));
    assert_eq!(other.landing_origin().await, origin("desk", None));

    // The last Remote going leaves pairing alone in every window.
    let desk_row = row(&phone.servers().await, "desk");
    phone.core.remove_remote(desk_row).await.expect("removed");
    phone
        .landing_origin_until(|shown| *shown == LandingOrigin::Nowhere)
        .await;
    other
        .landing_origin_until(|shown| *shown == LandingOrigin::Nowhere)
        .await;

    drop(other);
    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
    attic.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_ended_before_any_window_is_said_by_the_window_whose_kept_landing_stood_there() {
    let attic = ServingServer::start("thin-windows-kept-ended-attic").await;
    let desk = ServingServer::start("thin-windows-kept-ended-desk").await;
    let lab = ServingServer::start("thin-windows-kept-ended-lab").await;
    let phone = Phone::new();
    pair(&phone, &attic, "attic").await;
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    // One window is kept at the attic and the other at the desk, chosen last
    // after the lab.
    let other = phone.another_window();
    phone.choose_remote("attic").await.expect("chosen");
    for name in ["lab", "desk"] {
        other.choose_remote(name).await.expect("chosen");
    }
    other
        .landing_origin_until(|shown| *shown == origin("desk", None))
        .await;
    let kept_attic = phone.window.kept_landing().expect("stands somewhere");
    let kept_desk = other.window.kept_landing().expect("stands somewhere");

    // The app is ended; the desk removes this phone; the core opens again
    // and hears of it before the app asks for any window.
    drop(other);
    let fingerprint = phone.fingerprint();
    let ended = phone.ended();
    desk.remove_peer(&fingerprint).await;
    let phone = ended.launched_before_a_window();
    phone
        .servers_until(|servers| servers.remotes.iter().all(|row| row.name != "desk"))
        .await;

    // The attic's window stands first, and says nothing of a move not its
    // own; the desk's, handed back after, moves and says where it now
    // stands, and the attic's says nothing at all.
    let at_attic = phone.window_kept(&kept_attic);
    let first = at_attic.notice_until(Option::is_some).await.expect("said");
    assert_eq!(
        first.words,
        "desk removed this phone; pair with it again to reach it"
    );
    let at_desk = phone.window_kept(&kept_desk);
    let said = at_desk.notice_until(Option::is_some).await.expect("said");
    assert_eq!(
        said.words,
        "desk removed this phone; pair with it again to reach it. New sessions begin in lab"
    );
    assert_eq!(at_desk.landing_origin().await, origin("lab", None));
    at_attic.notice_until(Option::is_none).await;
    assert_eq!(at_attic.landing_origin().await, origin("attic", None));

    drop((at_attic, at_desk));
    phone.shutdown();
    attic.shutdown().await;
    desk.shutdown().await;
    lab.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kept_landing_finds_its_remote_renamed_and_the_workspace_it_kept_or_the_last_chosen() {
    let desk = ServingServer::start("thin-windows-kept-renamed").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    // Kept standing in no Workspace, the desk having none to find.
    phone.landing_until(|landing| landing.asks.is_some()).await;
    let bare = phone.another_window();
    let kept_bare = bare.window.kept_landing().expect("stands somewhere");
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    phone.choose_workspace("desk", "shaman").await;
    let kept_shaman = phone.window.kept_landing().expect("stands somewhere");

    // Renamed after it was kept, the Remote is found by its key.
    let remote = phone.servers().await.remotes[0].remote.clone();
    phone
        .core
        .rename_remote(remote, "studio".to_owned())
        .await
        .expect("renamed");
    drop(bare);
    let phone = phone.relaunched_before_a_window();
    phone
        .another_window()
        .landing_origin_until(|shown| *shown == origin("studio", Some("shaman")))
        .await;
    let here = phone.window_kept(&kept_bare);
    here.landing_origin_until(|shown| *shown == origin("studio", Some("shaman")))
        .await;
    let there = phone.window_kept(&kept_shaman);
    assert_eq!(
        there.landing_origin().await,
        origin("studio", Some("shaman"))
    );

    drop((here, there));
    phone.shutdown();
    desk.shutdown().await;
}

//! Managing the Remotes a phone holds, over real Serving Servers in process:
//! a Remote renamed keeps its Pairing and everything remembered for it, and
//! one removed is asked to withdraw this phone's Peer where it answers and
//! is forgotten either way, with its drafts and what was remembered for it.
//! Where the Pairing under the Outlook ends, by removal on either side, the
//! Outlook turns to the Remote turned toward before it, saying why, or to
//! none.

use std::time::Duration;

use shaman::protocol::{Peer, Way};
use shaman_thin_client::{ActError, Listing, Outlook, PairingOutcome, WayState};

use crate::support::{self, Gate, Phone, ServingServer};

/// Pairs `phone` with `server` by the way `way`, naming it `name`.
async fn pair_by(phone: &Phone, server: &ServingServer, way: Way, name: &str) {
    let invite = server.invite(vec![way]).await;
    let paired = phone
        .window
        .confirm_pairing(invite, name.to_owned(), "Pocket".to_owned())
        .await;
    assert_eq!(
        paired,
        PairingOutcome::Paired {
            name: name.to_owned()
        }
    );
}

/// Pairs `phone` with `server`, naming it `name`.
async fn pair(phone: &Phone, server: &ServingServer, name: &str) {
    pair_by(phone, server, Way::Direct(server.serving_address()), name).await;
}

/// A Workspace directory named `name`, in a directory the test holds.
fn workspace(holder: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    let path = holder.path().join(name);
    std::fs::create_dir_all(&path).expect("make the Workspace");
    path
}

/// The Remote the Outlook stands at, by name, and where a Session begun now
/// would begin.
fn standing(outlook: &Outlook) -> Option<(&str, &str)> {
    match outlook {
        Outlook::Nowhere => None,
        Outlook::Remote {
            name, begins_in, ..
        } => Some((name.as_str(), begins_in.place.as_str())),
    }
}

/// The names of the Remotes the Servers section lists, in its order.
async fn listed(phone: &Phone) -> Vec<String> {
    phone
        .servers()
        .await
        .remotes
        .into_iter()
        .map(|row| row.name)
        .collect()
}

/// The reference of the row titled `title`, once the listing shows it.
async fn row(phone: &Phone, title: &str) -> String {
    let listing = phone
        .listing_until(|listing| listing.active.iter().any(|row| row.title == title))
        .await;
    listing
        .active
        .into_iter()
        .find(|row| row.title == title)
        .expect("listed")
        .session
}

/// The fingerprint the Servers section hands back for the Remote `name`.
async fn reference(phone: &Phone, name: &str) -> String {
    phone
        .servers()
        .await
        .remotes
        .into_iter()
        .find(|row| row.name == name)
        .expect("the Remote is listed")
        .remote
}

fn places(listing: &Listing) -> Vec<(&str, &str)> {
    listing
        .active
        .iter()
        .map(|row| (row.title.as_str(), row.place.as_str()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_renamed_keeps_its_pairing_and_what_was_remembered_for_it() {
    let desk = ServingServer::start("thin-rename-desk").await;
    let lab = ServingServer::start("thin-rename-lab").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_by(&phone, &desk, Way::Direct(gate.address()), "desk").await;
    pair(&phone, &lab, "lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    let session = row(&phone, "Map the workspace").await;
    phone
        .window
        .set_draft(session.clone(), "half a thought".to_owned(), 0);
    // Opening it turns the Outlook toward desk and its Workspace.
    drop(phone.open(&session));
    phone
        .outlook_until(|outlook| standing(outlook) == Some(("desk", "desk · shaman")))
        .await;
    let peers = desk.peers().await;
    let desk_key = reference(&phone, "desk").await;
    let lab_key = reference(&phone, "lab").await;
    phone
        .core
        .check_connectivity(desk_key.clone())
        .await
        .expect("check desk connectivity");
    phone
        .core
        .check_connectivity(lab_key)
        .await
        .expect("check lab connectivity");
    phone
        .servers_until(|servers| {
            servers
                .remotes
                .iter()
                .all(|row| row.ways.iter().all(|way| way.state == WayState::Answering))
        })
        .await;
    let (dialled, signed) = (gate.dialled(), phone.signed());

    phone
        .core
        .rename_remote(desk_key.clone(), " study ".to_owned())
        .await
        .expect("renamed");

    assert_eq!(
        listed(&phone).await,
        ["study", "lab"],
        "in the order paired"
    );
    assert_eq!(
        reference(&phone, "study").await,
        desk_key,
        "the same Remote"
    );
    let outlook = phone.outlook().await;
    assert_eq!(
        standing(&outlook),
        Some(("study", "study · shaman")),
        "the Outlook and its Workspace go with the name"
    );
    let listing = phone
        .listing_until(|listing| places(listing).contains(&("Map the workspace", "study · shaman")))
        .await;
    assert_eq!(listing.active.len(), 1);
    assert_eq!(
        phone.window.draft(session.clone()).text,
        "half a thought",
        "a draft is the Session's, whatever its Remote is called"
    );
    let enrolled = |peers: &[Peer]| {
        peers
            .iter()
            .map(|peer| (peer.id.clone(), peer.name.clone(), peer.paired_at))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        enrolled(&desk.peers().await),
        enrolled(&peers),
        "the Pairing stands as it was on the Server"
    );

    // Still the one Pairing: what the Server begins next is read under the
    // new name, and the name survives a relaunch.
    desk.begin(&workspace(&holder, "shaman"), "Tidy the build")
        .await;
    row(&phone, "Tidy the build").await;
    assert_eq!(
        (gate.dialled(), phone.signed()),
        (dialled, signed),
        "asked over what it was asked over before, dialling and signing nothing more"
    );
    assert_eq!(
        phone.servers().await.remotes[0].ways[0].state,
        WayState::Answering,
        "its ways read as they stood"
    );
    let phone = phone.relaunched();
    assert_eq!(listed(&phone).await, ["study", "lab"]);
    assert_eq!(
        standing(&phone.outlook().await),
        Some(("study", "study · shaman"))
    );
    phone
        .listing_until(|listing| places(listing).contains(&("Tidy the build", "study · shaman")))
        .await;

    desk.shutdown().await;
    lab.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_view_is_passive_and_explicit_check_connectivity_updates_ways() {
    let desk = ServingServer::start("thin-explicit-check").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_by(&phone, &desk, Way::Direct(gate.address()), "desk").await;
    // The app is opened while the way is closed: passive Servers view does NOT
    // poll automatically; ways read NotChecked until Check connectivity runs.
    gate.shut_now();
    let phone = phone.relaunched();
    let reads = |servers: &shaman_thin_client::Servers, state| {
        servers.remotes[0].ways.iter().all(|way| way.state == state)
    };
    let sheet = phone.hear_servers();
    let initial = phone.servers().await;
    assert!(
        reads(&initial, WayState::NotChecked),
        "opening Servers must be strictly passive: {initial:?}"
    );
    assert!(!initial.discovery_status.to_lowercase().contains("udp"));

    // Explicit Check connectivity while shut reports NotAnswering.
    let desk_key = reference(&phone, "desk").await;
    phone
        .core
        .check_connectivity(desk_key.clone())
        .await
        .expect("check while shut");
    phone
        .servers_until(|servers| reads(servers, WayState::NotAnswering))
        .await;

    // Opening the gate does NOT flip the sheet automatically (no background polling);
    // calling Check connectivity concurrently from two callers coalesces cleanly
    // and updates the sheet to Answering.
    gate.open_now();
    let (first, second) = tokio::join!(
        phone.core.check_connectivity(desk_key.clone()),
        phone.core.check_connectivity(desk_key.clone()),
    );
    first.expect("first coalesced check");
    second.expect("second coalesced check");
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        while !sheet
            .heard()
            .last()
            .is_some_and(|servers| reads(servers, WayState::Answering))
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("explicit check reports answering");

    // Network path change expires prior check results back to NotChecked.
    phone
        .core
        .network_path_updated(shaman_thin_client::NetworkPathUpdate {
            has_path: true,
            interface_signature: "utun0:1:vpn".to_owned(),
            has_vpn: true,
        });
    phone
        .servers_until(|servers| reads(servers, WayState::NotChecked))
        .await;

    // Confirmed iOS local network denial surfaces the Settings remedy passively.
    let _ = phone
        .core
        .report_lan_discovery_permission(shaman_thin_client::LanDiscoveryPermission::Denied);
    let denied = phone
        .servers_until(|servers| servers.discovery_remedy.is_some())
        .await;
    assert_eq!(denied.discovery_status, "local network access denied");
    assert!(
        denied
            .discovery_remedy
            .as_deref()
            .is_some_and(|remedy| remedy.to_lowercase().contains("local network"))
    );

    drop(sheet);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn check_connectivity_reports_wrong_pin_without_revoking_saved_pairing() {
    let desk = ServingServer::start("thin-wrong-pin-desk").await;
    let impostor = ServingServer::start("thin-wrong-pin-impostor").await;
    let phone = Phone::new();
    let invite = desk
        .invite(vec![
            Way::Direct(desk.serving_address()),
            Way::Direct(impostor.serving_address()),
        ])
        .await;
    assert_eq!(
        phone
            .window
            .confirm_pairing(invite, "desk".to_owned(), "Pocket".to_owned())
            .await,
        PairingOutcome::Paired {
            name: "desk".to_owned()
        }
    );

    let desk_key = reference(&phone, "desk").await;
    phone
        .core
        .check_connectivity(desk_key)
        .await
        .expect("check connectivity");
    let servers = phone
        .servers_until(|servers| {
            servers.remotes.first().is_some_and(|row| {
                row.ways.len() == 2
                    && row.ways[0].state == WayState::Answering
                    && row.ways[1].state == WayState::WrongPin
            })
        })
        .await;
    let row = &servers.remotes[0];
    assert_eq!(row.fingerprint, desk.fingerprint());
    assert_eq!(row.ways[1].words, "wrong server identity");
    let note = row
        .wrong_pin_note
        .as_deref()
        .expect("wrong-pin guidance shown");
    assert!(
        !note.to_lowercase().contains("revoked"),
        "wrong pin must never say revoked: {note}"
    );
    assert!(
        note.to_lowercase().contains("saved pairing"),
        "wrong pin must state saved pairing is intact: {note}"
    );

    desk.shutdown().await;
    impostor.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn coalesced_concurrent_check_connectivity_burst_never_deadlocks() {
    let desk = ServingServer::start("thin-coalesce-burst").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    let desk_key = reference(&phone, "desk").await;

    // Hammer concurrent check_connectivity calls repeatedly across tight races
    // where the leader can finish before followers await completion.
    for _ in 0..10 {
        let checks = (0..6).map(|_| phone.core.check_connectivity(desk_key.clone()));
        let results = tokio::time::timeout(
            support::PROGRESS_DEADLINE,
            futures_util::future::join_all(checks),
        )
        .await
        .expect("coalesced checks must never miss completion notification or deadlock");
        for result in results {
            result.expect("coalesced check succeeds");
        }
    }

    assert_eq!(
        phone.servers().await.remotes[0].ways[0].state,
        WayState::Answering
    );
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_the_shared_rule_refuses_or_another_remote_holds_is_refused_beside_it() {
    let desk = ServingServer::start("thin-rename-refused-desk").await;
    let lab = ServingServer::start("thin-rename-refused-lab").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let desk_key = reference(&phone, "desk").await;

    for (name, said) in [
        ("   ", "A remote's name must contain"),
        ("Everywhere", "names every server at once"),
        ("lab", "This phone holds another server as lab"),
    ] {
        let refused = phone
            .core
            .rename_remote(desk_key.clone(), name.to_owned())
            .await
            .expect_err("refused");
        let ActError::Invalid { message } = refused else {
            panic!("refused as other than invalid: {refused:?}");
        };
        assert!(message.contains(said), "{name:?}: {message}");
    }
    assert_eq!(listed(&phone).await, ["desk", "lab"], "nothing changed");

    phone
        .core
        .rename_remote(desk_key.clone(), "desk".to_owned())
        .await
        .expect("its own name is no change");
    let gone = phone
        .core
        .rename_remote("not-a-remote".to_owned(), "study".to_owned())
        .await
        .expect_err("gone");
    assert!(matches!(gone, ActError::Gone { .. }), "{gone:?}");

    desk.shutdown().await;
    lab.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_remote_withdraws_its_peer_and_forgets_it_with_its_drafts_and_memories() {
    let desk = ServingServer::start("thin-remove-desk").await;
    let lab = ServingServer::start("thin-remove-lab").await;
    let phone = Phone::new();
    pair(&phone, &lab, "lab").await;
    pair(&phone, &desk, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    lab.begin(&workspace(&holder, "notes"), "Tidy the build")
        .await;
    let on_desk = row(&phone, "Map the workspace").await;
    let on_lab = row(&phone, "Tidy the build").await;
    phone
        .window
        .set_draft(on_desk.clone(), "half a thought".to_owned(), 0);
    phone
        .window
        .set_draft(on_lab.clone(), "another".to_owned(), 0);
    // lab, then desk, were turned toward: desk is where the Outlook stands.
    drop(phone.open(&on_lab));
    phone
        .outlook_until(|outlook| standing(outlook) == Some(("lab", "lab · notes")))
        .await;
    drop(phone.open(&on_desk));
    phone
        .outlook_until(|outlook| standing(outlook) == Some(("desk", "desk · shaman")))
        .await;
    assert_eq!(desk.peers().await.len(), 1);
    // The new-session screen's draft is written for desk, where the Outlook
    // stands.
    let landing = phone.landing_until(|_| true).await.draft;
    phone
        .window
        .set_draft(landing.clone(), "Begin on the desk".to_owned(), 0);

    let removal = &phone
        .servers()
        .await
        .remotes
        .into_iter()
        .find(|row| row.name == "desk")
        .expect("listed")
        .removal;
    assert!(removal.contains("desk"), "{removal}");
    phone
        .core
        .remove_remote(reference(&phone, "desk").await)
        .await
        .expect("removed");

    assert!(
        desk.peers().await.is_empty(),
        "its Peer was withdrawn there"
    );
    assert_eq!(listed(&phone).await, ["lab"]);
    let outlook = phone.outlook().await;
    assert_eq!(
        standing(&outlook),
        Some(("lab", "lab · notes")),
        "turned to the Remote turned toward before"
    );
    let notice = phone.notice_until(Option::is_some).await.expect("said");
    assert_eq!(
        notice.words,
        "desk was removed. New sessions begin in lab · notes"
    );
    let listing = phone
        .listing_until(|listing| listing.active.len() == 1)
        .await;
    assert_eq!(
        places(&listing),
        [("Tidy the build", "notes")],
        "naming no Origin beside no other"
    );
    assert_eq!(
        phone.window.draft(on_desk.clone()).text,
        "",
        "its draft goes"
    );
    assert_eq!(
        phone.window.draft(on_lab).text,
        "another",
        "another's stays"
    );
    assert_eq!(
        phone.window.draft(landing).text,
        "",
        "the new-session screen's, written for it, goes too"
    );

    // Paired again, nothing remembered of it comes back.
    let phone = phone.relaunched();
    assert_eq!(listed(&phone).await, ["lab"]);
    pair(&phone, &desk, "desk").await;
    assert_eq!(
        standing(&phone.outlook().await),
        Some(("desk", "desk")),
        "no Workspace remembered for it"
    );
    assert_eq!(phone.window.draft(on_desk).text, "");

    desk.shutdown().await;
    lab.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_that_does_not_answer_is_forgotten_all_the_same_saying_so() {
    let desk = ServingServer::start("thin-remove-silent").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_by(&phone, &desk, Way::Direct(gate.address()), "desk").await;
    let desk_key = reference(&phone, "desk").await;
    gate.shut_now();

    tokio::time::timeout(
        Duration::from_secs(5),
        phone.core.remove_remote(desk_key.clone()),
    )
    .await
    .expect("given up within the withdrawal's own while")
    .expect("removed");

    assert!(listed(&phone).await.is_empty());
    assert_eq!(phone.outlook().await, Outlook::Nowhere, "pairing alone");
    let notice = phone.notice_until(Option::is_some).await.expect("said");
    assert_eq!(
        notice.words,
        "desk did not answer, so it may still list this phone until it is removed there"
    );
    assert_eq!(desk.peers().await.len(), 1, "never told");
    let gone = phone
        .core
        .remove_remote(desk_key)
        .await
        .expect_err("removed once");
    assert!(matches!(gone, ActError::Gone { .. }), "{gone:?}");

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_remote_removed_leaves_the_outlook_nowhere() {
    let desk = ServingServer::start("thin-remove-last").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;

    phone
        .core
        .remove_remote(reference(&phone, "desk").await)
        .await
        .expect("removed");

    assert_eq!(phone.outlook().await, Outlook::Nowhere);
    assert!(desk.peers().await.is_empty());
    let listing = phone.listing_until(|_| true).await;
    assert!(listing.active.is_empty() && listing.unreachable.is_empty());
    let phone = phone.relaunched();
    assert_eq!(phone.outlook().await, Outlook::Nowhere);

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_its_server_ends_turns_the_outlook_to_the_remote_turned_toward_before() {
    let desk = ServingServer::start("thin-ended-desk").await;
    let lab = ServingServer::start("thin-ended-lab").await;
    let phone = Phone::new();
    pair(&phone, &lab, "lab").await;
    pair(&phone, &desk, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    let on_desk = row(&phone, "Map the workspace").await;
    phone
        .window
        .set_draft(on_desk.clone(), "half a thought".to_owned(), 0);
    phone
        .outlook_until(|outlook| standing(outlook) == Some(("desk", "desk")))
        .await;

    desk.remove_peer(&phone.fingerprint()).await;

    let outlook = phone
        .outlook_until(|outlook| standing(outlook).is_some_and(|(name, _)| name == "lab"))
        .await;
    assert_eq!(standing(&outlook), Some(("lab", "lab")));
    let notice = phone.notice_until(Option::is_some).await.expect("said");
    assert_eq!(
        notice.words,
        "desk removed this phone; pair with it again to reach it. New sessions begin in lab"
    );
    assert_eq!(listed(&phone).await, ["lab"]);
    phone
        .listing_until(|listing| listing.active.is_empty())
        .await;
    assert_eq!(phone.window.draft(on_desk).text, "", "its draft goes");

    desk.shutdown().await;
    lab.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_whose_one_server_ended_its_pairing_offers_pairing_alone() {
    let desk = ServingServer::start("thin-ended-last").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    phone.listing_until(|listing| listing.empty.is_some()).await;

    desk.remove_peer(&phone.fingerprint()).await;

    phone
        .outlook_until(|outlook| *outlook == Outlook::Nowhere)
        .await;
    let notice = phone.notice_until(Option::is_some).await.expect("said");
    assert_eq!(
        notice.words,
        "desk removed this phone; pair with it again to reach it"
    );
    assert!(listed(&phone).await.is_empty());

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_read_across_a_rename_is_read_on_under_the_new_name() {
    let desk = ServingServer::start("thin-rename-reading").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = desk
        .begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    let reference = row(&phone, "Map the workspace").await;
    let reading = phone.open(&reference);
    reading.conversation_until(|items| !items.is_empty()).await;

    phone
        .core
        .rename_remote(reference_of(&phone).await, "study".to_owned())
        .await
        .expect("renamed");
    // A moment for it to be read again under the new name.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(reading.frame().await.gone, None, "still read");

    desk.delete(session).await;
    let frame = reading.frame_until(|frame| frame.gone.is_some()).await;
    assert_eq!(
        frame.gone.as_deref(),
        Some("This session no longer exists"),
        "heard from its Server under the new name"
    );

    phone.shutdown();
    desk.shutdown().await;
}

/// The reference the Servers section hands back for the one Remote held.
async fn reference_of(phone: &Phone) -> String {
    phone.servers().await.remotes[0].remote.clone()
}

//! A Session on another Server opened from inside a tree, over two real
//! Serving Servers in process, as a remote brokered Subagent is opened from
//! inside its parent's tree (ADR-0089, ADR-0095): opened there, it holds the
//! tree it was opened from, so its sheet is that whole tree, and the window's
//! Outlook stays on the Server heading it; opened apart from any tree, it
//! shows the part its own Server holds, and turns the Outlook toward it. Its
//! Server's Pairing ending while it is open, its screen steps back to the
//! Session it was pushed over, and the window says why.
//!
//! A Subagent its Agent spawned on the other Server through the Broker stands
//! in the tree of the Session that spawned it, named by its key, and opens
//! and stops there; and a Session opened from inside a tree on its own
//! Server is that tree's as any is.

mod support;

use shaman::protocol::Way;
use shaman_thin_client::{Outlook, PairingOutcome};
use support::{Phone, SCRIPTED, ServingServer, WORKING};

async fn pair(phone: &Phone, server: &ServingServer, name: &str) {
    let invite = server
        .invite(vec![Way::Direct(server.serving_address())])
        .await;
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

/// The reference of the Session titled `title`, once the listing carries
/// it, at work or settled.
async fn listed(phone: &Phone, title: &str) -> String {
    let listing = phone
        .listing_until(|listing| {
            listing.active.iter().any(|row| row.title == title)
                || listing.settled.iter().any(|row| row.title == title)
        })
        .await;
    listing
        .active
        .into_iter()
        .map(|row| (row.title, row.session))
        .chain(
            listing
                .settled
                .into_iter()
                .map(|row| (row.title, row.session)),
        )
        .find(|(listed, _)| listed == title)
        .expect("listed")
        .1
}

/// The name of the Remote the Outlook stands at.
fn standing(outlook: &Outlook) -> Option<&str> {
    match outlook {
        Outlook::Remote { name, .. } => Some(name),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_opened_from_inside_another_servers_tree_shows_that_tree_and_turns_no_outlook() {
    let desk = ServingServer::start("thin-remote-subagent-desk").await;
    let lab = ServingServer::start("thin-remote-subagent-lab").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let here = holder.path().join("desk").join(WORKING);
    let there = holder.path().join("lab").join(WORKING);
    std::fs::create_dir_all(&here).expect("make the desk's Workspace");
    std::fs::create_dir_all(&there).expect("make the lab's Workspace");
    desk.begin(&here, "Plan the week").await;
    lab.begin(&there, "Write the parser").await;

    let plan = listed(&phone, "Plan the week").await;
    let parser = listed(&phone, "Write the parser").await;
    let planning = phone.open(&plan);
    planning
        .frame_until(|frame| frame.title == "Plan the week")
        .await;
    assert_eq!(
        standing(
            &phone
                .outlook_until(|outlook| standing(outlook) == Some("desk"))
                .await
        ),
        Some("desk")
    );

    // Pushed from inside the desk's tree, the lab's Session shows the desk's
    // tree, and the Outlook stays on the desk.
    let within = support::Window::reading(
        phone
            .window
            .open_session_within(parser.clone(), plan.clone()),
    );
    within
        .frame_until(|frame| frame.title == "Write the parser")
        .await;
    let sheet = within
        .tree()
        .until(|sheet| {
            sheet
                .rows
                .first()
                .is_some_and(|row| row.title == "Plan the week")
        })
        .await;
    assert_eq!(sheet.rows[0].session.as_deref(), Some(plan.as_str()));
    assert_eq!(standing(&phone.outlook().await), Some("desk"));

    // Opened apart from any tree, it shows the part its own Server holds, and
    // turns the Outlook toward it.
    let apart = phone.open(&parser);
    apart
        .tree()
        .until(|sheet| {
            sheet
                .rows
                .first()
                .is_some_and(|row| row.title == "Write the parser")
        })
        .await;
    assert_eq!(
        standing(
            &phone
                .outlook_until(|outlook| standing(outlook) == Some("lab"))
                .await
        ),
        Some("lab")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_opened_from_inside_another_servers_tree_steps_back_as_its_servers_pairing_ends()
{
    let desk = ServingServer::start("thin-remote-subagent-end-desk").await;
    let lab = ServingServer::start("thin-remote-subagent-end-lab").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let here = holder.path().join("desk").join(WORKING);
    let there = holder.path().join("lab").join(WORKING);
    std::fs::create_dir_all(&here).expect("make the desk's Workspace");
    std::fs::create_dir_all(&there).expect("make the lab's Workspace");
    desk.begin(&here, "Plan the week").await;
    lab.begin(&there, "Write the parser").await;

    let plan = listed(&phone, "Plan the week").await;
    let parser = listed(&phone, "Write the parser").await;
    let planning = phone.open(&plan);
    planning
        .frame_until(|frame| frame.title == "Plan the week")
        .await;
    phone
        .outlook_until(|outlook| standing(outlook) == Some("desk"))
        .await;
    let within = support::Window::reading(
        phone
            .window
            .open_session_within(parser.clone(), plan.clone()),
    );
    let framed = within
        .frame_until(|frame| frame.title == "Write the parser")
        .await;
    assert!(!framed.stepped_back);

    let lab_key = parser.split_once('/').expect("a reference").0.to_owned();
    phone.core.remove_remote(lab_key).await.expect("removed");

    within.frame_until(|frame| frame.stepped_back).await;
    phone
        .notice_until(|notice| {
            notice.as_ref().is_some_and(|notice| {
                notice.words == "This phone is no longer paired with lab, where that subagent works"
            })
        })
        .await;
    assert_eq!(standing(&phone.outlook().await), Some("desk"));
    // The Session it was pushed over stands as it stood.
    assert!(!planning.frame().await.stepped_back);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_spawned_on_another_server_opens_there_inside_its_parents_tree_and_stops_there()
{
    let desk = ServingServer::start_offering_a_model("thin-remote-spawn-desk").await;
    let lab = ServingServer::start_offering_a_model("thin-remote-spawn-lab").await;
    // The desk knows the lab as "build"; the phone will know it as "lab".
    desk.pair_with(&lab, "build").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let here = holder.path().join("desk").join(SCRIPTED);
    let there = holder.path().join("lab").join(SCRIPTED);
    std::fs::create_dir_all(&here).expect("make the desk's Workspace");
    std::fs::create_dir_all(&there).expect("make the lab's Workspace");
    desk.begin(&here, "Plan the week").await;
    let mut broker = desk.broker().await;
    broker
        .call(
            "spawn_subagent",
            serde_json::json!({
                "provider": "none",
                "model": "scripted",
                "name": "Parser",
                "description": "Write the parser",
                "prompt": "Write the parser.",
                "origin": "build",
                "directory": there,
            }),
        )
        .await;

    let plan = listed(&phone, "Plan the week").await;
    let planning = phone.open(&plan);
    planning
        .frame_until(|frame| frame.title == "Plan the week")
        .await;
    phone
        .outlook_until(|outlook| standing(outlook) == Some("desk"))
        .await;
    let tree = planning.tree();
    let lab_key = lab.fingerprint();
    let sheet = tree
        .until(|sheet| {
            sheet.rows.iter().any(|row| {
                row.title == "Write the parser"
                    && row
                        .session
                        .as_deref()
                        .is_some_and(|session| session.starts_with(&format!("{lab_key}/")))
                    && row.stop.is_some()
            })
        })
        .await;
    // Named by the phone's own name for the Server it lives on, matched by
    // its key, though the desk calls it otherwise.
    let parser = sheet
        .rows
        .iter()
        .find(|row| row.title == "Write the parser")
        .expect("its entry")
        .clone();
    let place = parser.place.expect("where it works");
    assert_eq!(place.remote.as_deref(), Some("lab"));
    assert_eq!(place.words, format!("lab · {SCRIPTED}"));
    assert_eq!(parser.note, None);
    let session = parser.session.expect("it opens on the lab");

    // Opened from inside the desk's tree, it is the Subagent's, named by it
    // and where it works, and offers its stop.
    let within = support::Window::reading(
        phone
            .window
            .open_session_within(session.clone(), plan.clone()),
    );
    let framed = within
        .frame_until(|frame| frame.place.starts_with("Parser") && frame.bar.is_some())
        .await;
    assert_eq!(
        framed.place,
        format!("Parser · scripted · lab · {SCRIPTED}")
    );
    assert!(framed.composer.is_none(), "a Subagent takes no Prompt");
    assert_eq!(framed.bar.and_then(|bar| bar.stop).as_deref(), Some("Stop"));
    assert_eq!(standing(&phone.outlook().await), Some("desk"));

    // Stopped from its swipe in the desk's tree, it stops on the lab.
    planning
        .session
        .stop_subagent(session.clone())
        .await
        .expect("stopped");
    tree.until(|sheet| {
        sheet
            .rows
            .iter()
            .any(|row| row.title == "Write the parser" && row.stop.is_none())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_opened_from_inside_a_tree_on_its_own_server_is_that_trees_as_any_is() {
    let desk = ServingServer::start("thin-remote-within-same-desk").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let here = holder.path().join("desk").join(WORKING);
    std::fs::create_dir_all(&here).expect("make the desk's Workspace");
    desk.begin(&here, "Plan the week").await;
    desk.begin(&here, "Tidy the docs").await;
    let plan = listed(&phone, "Plan the week").await;
    let docs = listed(&phone, "Tidy the docs").await;
    let planning = phone.open(&plan);
    planning
        .frame_until(|frame| frame.title == "Plan the week")
        .await;

    // On the same Server it holds the tree it belongs to, headed by itself.
    let within =
        support::Window::reading(phone.window.open_session_within(docs.clone(), plan.clone()));
    within
        .frame_until(|frame| frame.title == "Tidy the docs")
        .await;
    within
        .tree()
        .until(|sheet| {
            sheet
                .rows
                .first()
                .is_some_and(|row| row.title == "Tidy the docs" && row.open)
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_opened_from_inside_another_servers_tree_steps_back_as_that_server_removes_the_phone_saying_so_once()
 {
    let desk = ServingServer::start("thin-remote-subagent-revoked-desk").await;
    let lab = ServingServer::start("thin-remote-subagent-revoked-lab").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let here = holder.path().join("desk").join(WORKING);
    let there = holder.path().join("lab").join(WORKING);
    std::fs::create_dir_all(&here).expect("make the desk's Workspace");
    std::fs::create_dir_all(&there).expect("make the lab's Workspace");
    desk.begin(&here, "Plan the week").await;
    lab.begin(&there, "Write the parser").await;
    let plan = listed(&phone, "Plan the week").await;
    let parser = listed(&phone, "Write the parser").await;
    let planning = phone.open(&plan);
    planning
        .frame_until(|frame| frame.title == "Plan the week")
        .await;
    phone
        .outlook_until(|outlook| standing(outlook) == Some("desk"))
        .await;
    let within = support::Window::reading(
        phone
            .window
            .open_session_within(parser.clone(), plan.clone()),
    );
    within
        .frame_until(|frame| frame.title == "Write the parser")
        .await;

    // The lab removes this phone.
    lab.remove_peer(&phone.fingerprint()).await;

    within.frame_until(|frame| frame.stepped_back).await;
    let said = phone
        .notice_until(|notice| notice.is_some())
        .await
        .expect("a notice");
    assert_eq!(
        said.words,
        "lab removed this phone, where that subagent works; pair with it again to reach it"
    );
    // Said once, in place of the rest.
    phone.window.notice_seen(said.id);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(phone.notice_until(|_| true).await, None);
    assert_eq!(standing(&phone.outlook().await), Some("desk"));
}

//! A Session on another Server opened from inside a tree, over two real
//! Serving Servers in process, as a remote brokered Subagent is opened from
//! inside its parent's tree (ADR-0089, ADR-0095): opened there, it holds the
//! tree it was opened from, so its sheet is that whole tree, and the window's
//! Outlook stays on the Server heading it; opened apart from any tree, it
//! shows the part its own Server holds, and turns the Outlook toward it. Its
//! Server's Pairing ending while it is open, its screen steps back to the
//! Session it was pushed over, and the window says why.
//!
//! The tree a Server heads names a Subagent on another Server once that
//! Server follows it there, which these tests do not need: which entry opens
//! where is held in the core's own tests, from trees made for them.

mod support;

use shaman::protocol::Way;
use shaman_thin_client::{Outlook, PairingOutcome};
use support::{Phone, ServingServer, WORKING};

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
    assert!(!framed.steps_back);

    let lab_key = parser.split_once('/').expect("a reference").0.to_owned();
    phone.core.remove_remote(lab_key).await.expect("removed");

    within.frame_until(|frame| frame.steps_back).await;
    phone
        .notice_until(|notice| {
            notice.as_ref().is_some_and(|notice| {
                notice.words == "This phone is no longer paired with lab, where that subagent works"
            })
        })
        .await;
    assert_eq!(standing(&phone.outlook().await), Some("desk"));
    // The Session it was pushed over stands as it stood.
    assert!(!planning.frame().await.steps_back);
}

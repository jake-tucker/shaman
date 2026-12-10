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
//! and stops there; what it asks there is answered from the phone inside
//! that tree; while its Server does not answer the Server heading the tree,
//! its entry stands dimmed and does nothing, until it answers again; and a
//! Session opened from inside a tree on its own Server is that tree's as any
//! is.

mod support;

use shaman::{
    protocol::{Approval, ApprovalId, ApprovalSubject, Decision, SessionId, TurnStatus, Way},
    provider::{AttributedProviderEvent, ProviderEvent, ProviderEventAttribution},
};
use shaman_thin_client::{
    BarKind, DecisionKind, Intervention, Outlook, PairingOutcome, Review, ReviewOpens,
    SubagentTree, TreeRow,
};
use support::{Cut, Gate, Phone, SCRIPTED, Script, ServingServer, WORKING};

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
    // Its Model is named once its Provider has confirmed it to the desk, which
    // may come after the rest.
    let place = format!("Parser · scripted · lab · {SCRIPTED}");
    let framed = within
        .frame_until(|frame| frame.place == place && frame.bar.is_some())
        .await;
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
    stopped_on(&lab, &session).await;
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

/// Has the scripted Session `script` is of hear `event`, as its own.
fn say(script: &Script, event: ProviderEvent) {
    script
        .send(Ok(AttributedProviderEvent {
            attribution: ProviderEventAttribution::OwningSession,
            event,
        }))
        .expect("the scripted Session hears");
}

/// Reads the Session a tree's `reference` names on `server`, the Server
/// holding it, until its latest Turn settles interrupted: the stop the phone
/// asked reached it there.
async fn stopped_on(server: &ServingServer, reference: &str) {
    let (_, id) = reference
        .rsplit_once('/')
        .expect("a reference names its Session");
    let session: SessionId =
        serde_json::from_value(serde_json::json!(id)).expect("a reference's Session reads");
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        loop {
            let read = server.read(session).await;
            if read.turns.last().map(|turn| turn.status) == Some(TurnStatus::Interrupted) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the stop reaches the Subagent where it works, which settles interrupted");
}

/// The row of the Subagent titled `title` in `sheet`.
fn row_titled<'a>(sheet: &'a SubagentTree, title: &str) -> Option<&'a TreeRow> {
    sheet.rows.iter().find(|row| row.title == title)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_on_another_server_is_answered_from_the_phone_and_stands_dimmed_while_that_server_is_silent()
 {
    let desk = ServingServer::start_heeding_remotes_closely("thin-remote-answer-desk").await;
    let lab = ServingServer::start_heeding_remotes_closely("thin-remote-answer-lab").await;
    // The desk reaches the lab through a way the test can cut; the phone
    // reaches it directly.
    let way = Gate::open(lab.serving_address()).await;
    desk.pair_with_through(&lab, "build", way.address()).await;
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
    let parsing = lab.script().await;

    let plan = listed(&phone, "Plan the week").await;
    let planning = phone.open(&plan);
    let tree = planning.tree();
    let sheet = tree
        .until(|sheet| row_titled(sheet, "Write the parser").is_some_and(|row| row.stop.is_some()))
        .await;
    let session = row_titled(&sheet, "Write the parser")
        .and_then(|row| row.session.clone())
        .expect("it opens on the lab");

    // Intervene: what it asks on the lab marks the parent's bar, whose
    // Review pushes it inside the desk's tree, where the phone answers it.
    let asked = Approval {
        id: ApprovalId::new(),
        subject: ApprovalSubject::Command {
            command: "cargo nextest run".to_owned(),
            cwd: None,
            actions: Vec::new(),
        },
        reason: None,
    };
    say(
        &parsing,
        ProviderEvent::ApprovalRequested {
            approval: asked.clone(),
            tool_activity_id: None,
        },
    );
    let framed = planning
        .frame_until(|frame| {
            frame.bar.as_ref().is_some_and(|bar| {
                bar.kind == BarKind::Waiting && bar.words == "Parser needs approval"
            })
        })
        .await;
    let Some(Review {
        opens: ReviewOpens::Session { session: reviewed },
        ..
    }) = framed.bar.and_then(|bar| bar.review)
    else {
        panic!("Review pushes the remote Subagent's Session");
    };
    assert_eq!(reviewed, session);
    let within = support::Window::reading(
        phone
            .window
            .open_session_within(session.clone(), plan.clone()),
    );
    let presenting = within
        .frame_until(|frame| matches!(frame.intervention, Some(Intervention::Approval { .. })))
        .await;
    let Some(Intervention::Approval { approval }) = presenting.intervention else {
        unreachable!()
    };
    assert_eq!(approval.reference, asked.id.to_string());
    within
        .session
        .decide(approval.reference, DecisionKind::AcceptOnce)
        .await
        .expect("answered from the phone");
    assert_eq!(
        lab.decisions_until(1).await,
        [(asked.id, Decision::Accept)],
        "the phone's answer reaches the Subagent on the lab"
    );
    planning
        .frame_until(|frame| {
            frame
                .bar
                .as_ref()
                .is_some_and(|bar| bar.kind == BarKind::Working)
        })
        .await;

    // Disconnect: the lab silent to the desk, the desk's tree stands its
    // entry dimmed, not answering, with no stop.
    way.cut(Cut::Refusing);
    way.shut_now();
    let silent = tree
        .until(|sheet| row_titled(sheet, "Write the parser").is_some_and(|row| row.dimmed))
        .await;
    let row = row_titled(&silent, "Write the parser").expect("its entry stays");
    assert_eq!(row.stop, None, "nothing not answering is stopped");
    assert_eq!(row.session, None, "nothing not answering opens");
    assert_eq!(
        row.line.as_deref(),
        Some("Parser · not answering"),
        "{row:?}"
    );

    // The lab answering again, the entry is the phone's to act on again,
    // and stopped from the phone, it stops on the lab.
    way.mend();
    way.open_now();
    tree.until(|sheet| {
        row_titled(sheet, "Write the parser").is_some_and(|row| !row.dimmed && row.stop.is_some())
    })
    .await;
    planning
        .session
        .stop_subagent(session.clone())
        .await
        .expect("stopped");
    stopped_on(&lab, &session).await;
    tree.until(|sheet| {
        row_titled(sheet, "Write the parser").is_some_and(|row| row.stop.is_none() && !row.dimmed)
    })
    .await;
}

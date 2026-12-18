//! Beginning a Session where the Outlook stands, over a real Serving Server
//! in process: the Landing naming where it begins and whether send is
//! offered there, and a first Prompt turning it into the Provisional Session
//! and then into the Session its Server made, under an identity the core
//! chose; a refusal standing where the work would be, asked again or
//! replaced, and kept as the Landing's draft when it is left.
//!
//! Each Server stops before its phone, answering whatever the phone asked of
//! it as a Landing opened, rather than waiting on what a phone gone left
//! unread.

use std::path::{Path, PathBuf};

use crate::support::{self, Gate, Phone, ServingServer, WORKING};
use shaman::protocol::Way;
use shaman_thin_client::{
    ActError, BarKind, ConversationItem, ItemKind, Landing, Outlook, PairingOutcome,
};

/// A phone paired with `desk` through `gate`.
async fn paired_through(desk: &ServingServer, gate: &Gate) -> Phone {
    let phone = Phone::new();
    let invite = desk.invite(vec![Way::Direct(gate.address())]).await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, "desk".to_owned(), "Pocket".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    phone
}

fn workspace(holder: &tempfile::TempDir, name: &str) -> PathBuf {
    let path = holder.path().join(name);
    std::fs::create_dir_all(&path).expect("make the Workspace");
    path
}

/// Has the phone remember the Workspace `path`, named `name`, for `desk`, as
/// opening a Session there does.
async fn remember(phone: &Phone, desk: &ServingServer, path: &Path, name: &str) {
    desk.begin(path, "Map the workspace").await;
    let listing = phone
        .listing_until(|listing| {
            listing
                .active
                .iter()
                .any(|row| row.title == "Map the workspace")
        })
        .await;
    let row = listing
        .active
        .into_iter()
        .find(|row| row.title == "Map the workspace")
        .expect("listed");
    let reading = phone.open(&row.session);
    let place = format!("desk · {name}");
    phone
        .outlook_until(
            |outlook| matches!(outlook, Outlook::Remote { begins_in, .. } if begins_in.place == place),
        )
        .await;
    drop(reading);
}

fn ready(landing: &Landing) -> bool {
    landing.can_send
}

/// Each item, in a word and its words.
fn read_as(items: &[ConversationItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| match &item.kind {
            ItemKind::UserMessage { text, sending, .. } => {
                format!("user{}: {text}", if *sending { " (sending)" } else { "" })
            }
            ItemKind::Refused {
                words,
                may_have_begun,
                try_again,
            } => format!(
                "{}: {words} [{}]",
                if *may_have_begun { "maybe" } else { "refused" },
                try_again.as_deref().unwrap_or("nothing to try")
            ),
            ItemKind::Loading { .. } => "loading".to_owned(),
            ItemKind::Unread { words, .. } => format!("unread: {words}"),
            ItemKind::Delegation { .. } => "delegation".to_owned(),
            ItemKind::AgentBlock { .. } => "agent".to_owned(),
            ItemKind::Turn { .. } => "card".to_owned(),
            ItemKind::Error { .. } => "error".to_owned(),
            ItemKind::Compaction { .. } => "compaction".to_owned(),
            ItemKind::Visual { preview, .. } => format!("visual: {}", preview.title),
        })
        .collect()
}

fn refused(items: &[ConversationItem]) -> bool {
    items
        .iter()
        .any(|item| matches!(item.kind, ItemKind::Refused { .. }))
}

/// `path` as the file system resolves it, so a temporary directory reached
/// through a link reads as itself.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).expect("the directory stands")
}

fn session_id(reference: &str) -> shaman::protocol::SessionId {
    let (_, id) = reference.split_once('/').expect("a reference");
    serde_json::from_value(serde_json::Value::String(id.to_owned())).expect("a Session id")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_prompt_turns_the_landing_into_the_session_it_begins_where_the_outlook_stands() {
    let desk = ServingServer::start("thin-begin").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = paired_through(&desk, &gate).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let working = workspace(&holder, WORKING);
    remember(&phone, &desk, &working, WORKING).await;

    let landing = phone.landing_until(ready).await;
    assert_eq!(landing.title, "New session");
    assert_eq!(
        landing.place, "working",
        "where it will begin, and with one Remote no Origin"
    );
    let named = landing.workspace.expect("the Workspace is named");
    assert_eq!(named.name, WORKING);
    assert_eq!(named.origin, "desk");
    assert_eq!(landing.asks, None);
    assert_eq!(landing.unreachable, None);

    // The Server is not reached until the way opens, so the Provisional
    // Session is seen as it stands.
    gate.shut_now();
    let reading = phone.begin("Tidy the build\nand its warnings");
    let reference = reading.session.reference();
    let frame = reading.frame().await;
    assert_eq!(frame.title, "Tidy the build", "its first line");
    assert_eq!(frame.place, WORKING);
    let bar = frame.bar.expect("a bar");
    assert_eq!(
        (bar.kind, bar.words.as_str(), bar.since, bar.stop),
        (BarKind::Working, "Starting", None, None),
        "with no elapsed time and no Stop"
    );
    let composer = frame.composer.expect("a composer");
    assert!(!composer.can_send, "nothing is sent until it begins");
    let conversation = reading.conversation_until(|_| true).await;
    assert_eq!(
        read_as(&conversation.items),
        ["user (sending): Tidy the build\nand its warnings"]
    );
    let bubble = conversation.items[0].id.clone();
    phone.acts_until(true).await;
    // Its work is none yet, and nothing is loading.
    let work = reading.latest_work();
    let none = work.until(|_| true).await;
    assert_eq!(none.empty.as_deref(), Some("Nothing done yet"));
    assert_eq!((none.title.as_str(), none.items.len()), ("", 0));

    gate.open_now();
    let frame = reading
        .frame_until(|frame| frame.bar.as_ref().is_some_and(|bar| bar.since.is_some()))
        .await;
    let bar = frame.bar.expect("a bar");
    assert_eq!(bar.words, "Working", "the real Session, in place");
    assert_eq!(bar.stop.as_deref(), Some("Stop"));
    assert!(frame.composer.expect("a composer").can_send);
    phone.acts_until(false).await;
    let conversation = reading
        .conversation_until(|items| {
            items
                .iter()
                .any(|item| matches!(&item.kind, ItemKind::UserMessage { sending: false, .. }))
        })
        .await;
    assert!(
        !conversation
            .told
            .iter()
            .flat_map(|told| match told {
                shaman_thin_client::ConversationChange::Whole { items }
                | shaman_thin_client::ConversationChange::Changed { items, .. } => items.iter(),
            })
            .any(|item| matches!(item.kind, ItemKind::Loading { .. })),
        "no loading mark stands between the Provisional Session and the real one"
    );
    assert_eq!(
        conversation.items.first().map(|item| item.id.as_str()),
        Some(bubble.as_str()),
        "the Prompt's bubble stands in place: {:?}",
        read_as(&conversation.items)
    );

    // Begun under the identity the core chose, in the Workspace, and listed.
    let held = desk.read(session_id(&reference)).await;
    assert_eq!(
        canonical(&held.session.execution_directory.path),
        canonical(&working)
    );
    phone
        .listing_until(|listing| listing.active.iter().any(|row| row.session == reference))
        .await;

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_the_screen_before_its_server_answers_stops_nothing() {
    let desk = ServingServer::start("thin-begin-left").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = paired_through(&desk, &gate).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    remember(&phone, &desk, &workspace(&holder, WORKING), WORKING).await;
    phone.landing_until(ready).await;

    gate.shut_now();
    let reading = phone.begin("Trim the shell");
    let reference = reading.session.reference();
    reading.frame().await;
    reading.session.close();
    drop(reading);
    phone.acts_until(true).await;

    gate.open_now();
    let listing = phone
        .listing_until(|listing| listing.active.iter().any(|row| row.session == reference))
        .await;
    let row = listing
        .active
        .iter()
        .find(|row| row.session == reference)
        .expect("listed");
    assert_eq!(row.title, "Trim the shell");
    phone.acts_until(false).await;
    assert_eq!(
        canonical(
            &desk
                .read(session_id(&reference))
                .await
                .session
                .execution_directory
                .path
        ),
        canonical(&holder.path().join(WORKING))
    );

    desk.shutdown().await;
    phone.shutdown();
}

/// A phone paired with `desk`, remembering its Workspace [`WORKING`], whose
/// directory has gone since, so a Session begun there is refused.
async fn refusing(desk: &ServingServer, gate: &Gate, holder: &tempfile::TempDir) -> Phone {
    let phone = paired_through(desk, gate).await;
    let working = workspace(holder, WORKING);
    remember(&phone, desk, &working, WORKING).await;
    phone.landing_until(ready).await;
    std::fs::remove_dir_all(&working).expect("take the Workspace's directory away");
    phone
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_stands_where_the_work_would_be_and_trying_again_begins_the_same_prompt() {
    let desk = ServingServer::start("thin-begin-refused").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = refusing(&desk, &gate, &holder).await;

    let reading = phone.begin("Tidy the build");
    let conversation = reading.conversation_until(refused).await;
    let said = read_as(&conversation.items);
    assert_eq!(said[0], "user: Tidy the build");
    assert!(
        said[1].starts_with("refused: Could not create session: ")
            && said[1].ends_with("[Try again]"),
        "{said:?}"
    );
    let frame = reading.frame_until(|frame| frame.bar.is_none()).await;
    assert_eq!(frame.title, "Tidy the build");
    let composer = frame.composer.expect("a composer");
    assert!(composer.can_send, "a Prompt may be written instead");
    assert_eq!(composer.placeholder, "Write a new prompt instead");
    phone.acts_until(false).await;
    assert!(
        phone
            .listing_until(|listing| !listing.active.is_empty())
            .await
            .active
            .iter()
            .all(|row| row.session != reading.session.reference()),
        "a Provisional Session is never listed"
    );

    workspace(&holder, WORKING);
    reading.session.try_again().await.expect("asked again");
    let frame = reading
        .frame_until(|frame| frame.bar.as_ref().is_some_and(|bar| bar.since.is_some()))
        .await;
    assert_eq!(frame.bar.expect("a bar").words, "Working");
    let held = desk.read(session_id(&reading.session.reference())).await;
    assert_eq!(held.prompts[0].text, "Tidy the build", "the same Prompt");

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_written_instead_of_a_refused_one_replaces_it() {
    let desk = ServingServer::start("thin-begin-replaced").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = refusing(&desk, &gate, &holder).await;

    let reading = phone.begin("Tidy the build");
    reading.conversation_until(refused).await;
    workspace(&holder, WORKING);
    reading
        .session
        .send("Trim the shell".to_owned())
        .await
        .expect("sent in its place");
    let frame = reading
        .frame_until(|frame| frame.bar.as_ref().is_some_and(|bar| bar.since.is_some()))
        .await;
    assert_eq!(frame.bar.expect("a bar").words, "Working");
    let conversation = reading
        .conversation_until(|items| !refused(items) && items.len() == 1)
        .await;
    assert!(
        read_as(&conversation.items)
            .iter()
            .all(|said| !said.contains("Tidy the build")),
        "{:?}",
        read_as(&conversation.items)
    );
    let held = desk.read(session_id(&reading.session.reference())).await;
    assert_eq!(
        held.prompts
            .iter()
            .map(|prompt| prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["Trim the shell"]
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_a_refused_beginning_discards_it_and_keeps_its_text_as_the_landings_draft() {
    let desk = ServingServer::start("thin-begin-discarded").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = refusing(&desk, &gate, &holder).await;
    let landing = phone.landing_until(|_| true).await;
    assert_eq!(phone.window.draft(landing.draft.clone()).text, "");

    let reading = phone.begin("Tidy the build");
    reading.conversation_until(refused).await;
    drop(reading);
    let draft = phone.window.draft(landing.draft.clone());
    assert_eq!(draft.text, "Tidy the build");
    assert_eq!(draft.version, 1, "given back, as Swift is told");

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn on_an_unreachable_remote_the_landing_takes_a_draft_and_offers_no_send() {
    let desk = ServingServer::start("thin-begin-unreachable").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = paired_through(&desk, &gate).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    remember(&phone, &desk, &workspace(&holder, WORKING), WORKING).await;
    phone.landing_until(ready).await;

    gate.shut_now();
    phone.core.came_to_front();
    let landing = phone
        .landing_until(|landing| landing.unreachable.is_some())
        .await;
    assert_eq!(
        landing.unreachable.as_deref(),
        Some("The server is unreachable. Nothing begins there until it answers.")
    );
    assert!(!landing.can_send);
    assert!(landing.workspace.is_some(), "it still says where");

    // Its composer keeps a draft of its own.
    phone
        .window
        .set_draft(landing.draft.clone(), "Half a thought".to_owned(), 0);
    assert_eq!(phone.window.draft(landing.draft).text, "Half a thought");

    gate.open_now();
    phone.core.came_to_front();
    phone.landing_until(ready).await;

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn where_no_workspace_is_remembered_the_landing_asks_for_one_and_nothing_begins() {
    let desk = ServingServer::start("thin-begin-nowhere").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = paired_through(&desk, &gate).await;

    let landing = phone.landing_until(|_| true).await;
    assert_eq!(landing.place, "", "with one Remote no Origin is named");
    assert_eq!(landing.workspace, None);
    let asks = landing.asks.expect("it asks for a Workspace");
    assert!(asks.starts_with("Choose a workspace to begin in"), "{asks}");
    assert!(!landing.can_send);
    let Err(ActError::Invalid { message }) = phone
        .window
        .begin_session("Tidy the build".to_owned(), false)
    else {
        panic!("began with nowhere to begin");
    };
    assert_eq!(message, asks);

    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    remember(&phone, &desk, &workspace(&holder, WORKING), WORKING).await;
    let Err(ActError::Invalid { .. }) = phone.window.begin_session("  \n ".to_owned(), false)
    else {
        panic!("began with nothing written");
    };

    desk.shutdown().await;
    phone.shutdown();
}

fn may_have_begun(items: &[ConversationItem]) -> bool {
    items.iter().any(|item| {
        matches!(
            item.kind,
            ItemKind::Refused {
                may_have_begun: true,
                ..
            }
        )
    })
}

fn working(frame: &shaman_thin_client::SessionFrame) -> bool {
    frame.bar.as_ref().is_some_and(|bar| bar.since.is_some())
}

/// A phone paired with `desk` through `gate`, remembering its Workspace
/// [`WORKING`], whose acts are given up as unanswered within a moment.
async fn hurried(desk: &ServingServer, gate: &Gate, holder: &tempfile::TempDir) -> Phone {
    let phone = Phone::with(shaman_thin_client::CoreTimings {
        act_bound: std::time::Duration::from_millis(800),
        ..support::timings()
    });
    let invite = desk.invite(vec![Way::Direct(gate.address())]).await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, "desk".to_owned(), "Pocket".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    remember(&phone, desk, &workspace(holder, WORKING), WORKING).await;
    phone.landing_until(ready).await;
    phone
}

#[tokio::test(flavor = "multi_thread")]
async fn a_beginning_whose_answer_was_lost_may_have_begun_and_turns_into_the_session_once_seen() {
    let desk = ServingServer::start("thin-begin-lost").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = hurried(&desk, &gate, &holder).await;

    // What the phone says reaches the Server, and nothing comes back.
    gate.mute_now();
    let reading = phone.begin("Tidy the build");
    let reference = reading.session.reference();
    let conversation = reading.conversation_until(may_have_begun).await;
    assert_eq!(
        read_as(&conversation.items),
        [
            "user: Tidy the build",
            "maybe: The server did not answer, so the session may have begun [Try again]"
        ],
        "never that it could not be created"
    );
    assert_eq!(reading.frame().await.bar, None);
    let held = desk.read(session_id(&reference)).await;
    assert_eq!(held.prompts.len(), 1, "the Server holds it");

    // Once the way carries answers again the Session is seen, and asked
    // again it is the same creation.
    gate.unmute_now();
    phone.core.came_to_front();
    let _ = reading.session.try_again().await;
    let frame = reading.frame_until(working).await;
    assert_eq!(frame.bar.expect("a bar").words, "Working");
    let conversation = reading
        .conversation_until(|items| !may_have_begun(items))
        .await;
    assert_eq!(
        read_as(&conversation.items)
            .iter()
            .filter(|said| said.starts_with("user"))
            .count(),
        1
    );
    assert_eq!(
        desk.read(session_id(&reference))
            .await
            .prompts
            .iter()
            .map(|prompt| prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["Tidy the build"],
        "one Session, one Prompt"
    );
    let listing = phone
        .listing_until(|listing| listing.active.iter().any(|row| row.session == reference))
        .await;
    assert_eq!(
        listing
            .active
            .iter()
            .filter(|row| row.title.starts_with("Tidy the build"))
            .count(),
        1,
        "one Session"
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_beginning_left_while_it_may_have_begun_keeps_its_text_and_the_landing_says_so() {
    let desk = ServingServer::start("thin-begin-lost-left").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = hurried(&desk, &gate, &holder).await;

    gate.mute_now();
    let reading = phone.begin("Tidy the build");
    reading.conversation_until(may_have_begun).await;
    drop(reading);
    let landing = phone.landing_until(|landing| landing.note.is_some()).await;
    let note = landing.note.expect("a note");
    assert!(note.contains("may have begun"), "{note}");
    assert_eq!(
        phone.window.draft(landing.draft.clone()).text,
        "Tidy the build"
    );

    // A Session begun anew says nothing more of it.
    gate.unmute_now();
    phone.core.came_to_front();
    phone.landing_until(ready).await;
    let again = phone.begin("Trim the shell");
    phone.landing_until(|landing| landing.note.is_none()).await;
    drop(again);

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_ended_while_a_refusal_stands_keeps_its_text_and_never_says_it_may_have_begun() {
    let desk = ServingServer::start("thin-begin-refused-ended").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = refusing(&desk, &gate, &holder).await;

    let reading = phone.begin("Tidy the build");
    reading.conversation_until(refused).await;
    // iOS ends the app while the refusal stands where the work would be:
    // nothing more of it runs, the screen closing included.
    phone.core.left_front();
    let phone = phone.relaunched();

    let landing = phone.landing_until(|_| true).await;
    assert_eq!(
        phone.window.draft(landing.draft.clone()).text,
        "Tidy the build",
        "kept"
    );
    assert_eq!(landing.note, None, "refused, it did not begin");

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

/// A beginning on `phone` whose answer was lost, so that it may have begun,
/// asked again with no network path, so that the asking is carried nowhere:
/// it still may have begun, and never reads refused.
async fn maybe_begun_then_not_carried(phone: &Phone, gate: &Gate) -> support::Reading {
    gate.mute_now();
    let reading = phone.begin("Tidy the build");
    reading.conversation_until(may_have_begun).await;
    phone
        .core
        .network_path_updated(shaman_thin_client::NetworkPathUpdate {
            has_path: false,
            interface_signature: String::new(),
            has_vpn: false,
        });
    let _ = reading.session.try_again().await;
    let conversation = reading.conversation_until(may_have_begun).await;
    assert_eq!(
        read_as(&conversation.items),
        [
            "user: Tidy the build",
            "maybe: The server did not answer, so the session may have begun [Try again]"
        ],
        "never that it could not be created"
    );
    reading
}

#[tokio::test(flavor = "multi_thread")]
async fn a_beginning_that_may_have_begun_still_may_have_once_a_later_asking_is_not_carried() {
    let desk = ServingServer::start("thin-begin-lost-refused").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = hurried(&desk, &gate, &holder).await;

    let reading = maybe_begun_then_not_carried(&phone, &gate).await;
    // iOS ends the app while it stands so.
    phone.core.left_front();
    let phone = phone.relaunched();
    let landing = phone.landing_until(|_| true).await;
    assert_eq!(
        phone.window.draft(landing.draft.clone()).text,
        "Tidy the build"
    );
    let note = landing.note.expect("a note");
    assert!(note.contains("may have begun"), "{note}");

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_a_beginning_not_carried_after_it_may_have_begun_says_it_may_have() {
    let desk = ServingServer::start("thin-begin-lost-refused-left").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = hurried(&desk, &gate, &holder).await;

    let reading = maybe_begun_then_not_carried(&phone, &gate).await;
    drop(reading);
    let landing = phone.landing_until(|landing| landing.note.is_some()).await;
    let note = landing.note.expect("a note");
    assert!(note.contains("may have begun"), "{note}");
    assert_eq!(
        phone.window.draft(landing.draft.clone()).text,
        "Tidy the build"
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_arriving_once_the_screen_has_gone_gives_its_text_back_to_the_landing() {
    let desk = ServingServer::start("thin-begin-refused-left").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = refusing(&desk, &gate, &holder).await;
    let draft = phone.landing_until(|_| true).await.draft;

    gate.shut_now();
    let reading = phone.begin("Tidy the build");
    reading.frame().await;
    drop(reading);
    assert_eq!(
        phone.window.draft(draft.clone()).text,
        "",
        "not yet answered"
    );
    gate.open_now();
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        while phone.window.draft(draft.clone()).text != "Tidy the build" {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the refused Prompt's text is the Landing's draft again");
    assert_eq!(
        phone.landing_until(|_| true).await.note,
        None,
        "refused, it did not begin"
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn where_the_server_holds_the_session_already_the_screen_turns_into_it() {
    let desk = ServingServer::start("thin-begin-held").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = paired_through(&desk, &gate).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let working = workspace(&holder, WORKING);
    remember(&phone, &desk, &working, WORKING).await;
    phone.landing_until(ready).await;

    // An earlier asking began it, under the identity the core chose, and its
    // answer never came: this asking is refused for it.
    gate.shut_now();
    let reading = phone.begin("Tidy the build");
    let reference = reading.session.reference();
    desk.begin_as(&working, "Map the workspace first", session_id(&reference))
        .await;
    gate.open_now();

    let frame = reading.frame_until(working_frame).await;
    assert_eq!(frame.bar.expect("a bar").words, "Working");
    assert_eq!(
        frame.composer.expect("a composer").note.as_deref(),
        Some("The session had begun with its first prompt, so this one was not sent")
    );
    let conversation = reading
        .conversation_until(|items| {
            read_as(items)
                .iter()
                .any(|said| said == "user: Map the workspace first")
        })
        .await;
    assert!(
        read_as(&conversation.items)
            .iter()
            .all(|said| !said.contains("Tidy the build")),
        "{:?}",
        read_as(&conversation.items)
    );
    assert_eq!(
        phone.window.draft(reference.clone()).text,
        "Tidy the build",
        "back in the composer"
    );
    assert_eq!(
        desk.read(session_id(&reference))
            .await
            .prompts
            .iter()
            .map(|prompt| prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["Map the workspace first"]
    );

    desk.shutdown().await;
    phone.shutdown();
}

fn working_frame(frame: &shaman_thin_client::SessionFrame) -> bool {
    working(frame)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_written_instead_once_the_first_began_the_session_goes_back_as_it_turns_into_it() {
    let desk = ServingServer::start("thin-begin-instead-held").await;
    let gate = Gate::open(desk.serving_address()).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let phone = refusing(&desk, &gate, &holder).await;

    let reading = phone.begin("Tidy the build");
    reading.conversation_until(refused).await;
    let reference = reading.session.reference();
    // The first had begun it after all, its answer lost.
    let working = workspace(&holder, WORKING);
    desk.begin_as(&working, "Tidy the build", session_id(&reference))
        .await;

    reading
        .session
        .send("Trim the shell".to_owned())
        .await
        .expect("asked in its place");
    let frame = reading.frame_until(working_frame).await;
    assert_eq!(
        frame.composer.expect("a composer").note.as_deref(),
        Some("The session had begun with its first prompt, so this one was not sent")
    );
    assert_eq!(phone.window.draft(reference.clone()).text, "Trim the shell");
    assert_eq!(
        desk.read(session_id(&reference))
            .await
            .prompts
            .iter()
            .map(|prompt| prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["Tidy the build"],
        "one Session, begun with the first"
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_landing_shows_the_agent_its_server_says_a_new_session_would_get() {
    let desk = ServingServer::start("thin-begin-agent").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = paired_through(&desk, &gate).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    remember(&phone, &desk, &workspace(&holder, WORKING), WORKING).await;

    // The test Server's one Provider lists no Models, so a Session begun
    // now would get none, and its health says so.
    let landing = phone.landing_until(|landing| landing.agent.is_some()).await;
    assert_eq!(landing.agent.as_deref(), Some("Agent unavailable"));
    assert!(landing.can_send, "the Server's refusal says the rest");

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_creation_whose_reply_is_lost_repeats_automatically_with_the_exact_request() {
    let desk = ServingServer::start("thin-begin-lost-reply-auto").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = paired_through(&desk, &gate).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let working = workspace(&holder, WORKING);
    remember(&phone, &desk, &working, WORKING).await;
    phone.landing_until(ready).await;

    // Mute replies so `POST /v1/sessions` reaches and commits on the real
    // Serving Server while its reply is lost on the wire.
    gate.mute_now();
    let reading = phone.begin("Build the release");
    let reference = reading.session.reference();
    let created_id = session_id(&reference);

    // Wait until the real Serving Server commits the session from attempt 1.
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        loop {
            if desk.holds(created_id).await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first create_session committed on the Serving Server while muted");

    // Break the muted HTTP/2 connection and restore the gate so `deliver_again`
    // sees the lost reply (`PairingOutcomeUnknown`) and automatically repeats
    // the exact same `CreateSessionRequest` without user intervention.
    gate.shut_now();
    gate.unmute_now();
    gate.open_now();

    let frame = reading.frame_until(working_frame).await;
    assert_eq!(frame.bar.expect("working bar").words, "Working");
    assert_eq!(
        frame.composer.expect("composer").note,
        None,
        "exact-request automatic retry succeeded cleanly with no conflict note"
    );

    let snapshot = desk.read(created_id).await;
    assert_eq!(
        snapshot
            .prompts
            .iter()
            .map(|prompt| prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["Build the release"],
        "exact-request automatic retry never duplicates the prompt"
    );
    assert_eq!(
        desk.session_count().await,
        2,
        "only the remembered session and the single newly created session exist (no duplicates)"
    );

    desk.shutdown().await;
    phone.shutdown();
}

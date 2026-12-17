//! Each composer's unsent text kept from one run to the next, over a real
//! Serving Server in process: there after the app is ended, a Prompt on its
//! way kept in its draft until its Server answers, and a draft dropped as its
//! Prompt is answered, as its Session is absent from a listing its Remote
//! answered with, and as its Remote is no longer held, the Landing's with the
//! Remote it was written for; while a Remote that does not answer drops
//! nothing, a Session being begun keeps its draft until a listing holds it,
//! what may have been sent says so the next run, and nothing dropped is pushed
//! into a field.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::support::{self, Gate, Phone, SCRIPTED, ServingServer, WORKING};
use shaman::{
    protocol::{PeerGrantPreset, PromptDelivery, Way},
    provider::ProviderEvent,
};
use shaman_thin_client::{
    ActError, Draft, DraftListener, ItemKind, Listing, Outlook, PairingOutcome,
};

/// The file the core keeps its drafts in.
const DRAFTS_FILE: &str = "drafts.json";

/// A phone paired with `server`, named `name`, through `gate`.
async fn pair_through(phone: &Phone, server: &ServingServer, gate: &Gate, name: &str) {
    let invite = server.invite(vec![Way::Direct(gate.address())]).await;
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

fn workspace(holder: &tempfile::TempDir, name: &str) -> PathBuf {
    let path = holder.path().join(name);
    std::fs::create_dir_all(&path).expect("make the Workspace");
    path
}

/// The reference of the Session the listing shows titled `title`.
async fn listed(phone: &Phone, title: &str) -> String {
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

/// Whether the listing shows a row for the Session `reference`.
fn lists(listing: &Listing, reference: &str) -> bool {
    listing.active.iter().any(|row| row.session == reference)
        || listing.settled.iter().any(|row| row.session == reference)
}

/// What the file of drafts in `directory` keeps, by key.
fn on_disk(directory: &Path) -> serde_json::Map<String, serde_json::Value> {
    match std::fs::read(directory.join(DRAFTS_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).expect("drafts kept as JSON"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(error) => panic!("the drafts could not be read: {error}"),
    }
}

/// The text the file of drafts in `directory` keeps under `key`.
fn kept(directory: &Path, key: &str) -> Option<String> {
    on_disk(directory).get(key).map(|kept| {
        kept["text"]
            .as_str()
            .expect("kept with its text")
            .to_owned()
    })
}

/// The pending existing-Session prompts persisted under `key`.
fn kept_pending(directory: &Path, key: &str) -> Vec<serde_json::Value> {
    on_disk(directory)
        .get(key)
        .and_then(|kept| kept.get("pending"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Every draft a composer's listener is told, in the order told.
struct Told(Mutex<Vec<Draft>>);

impl DraftListener for Told {
    fn changed(&self, draft: Draft) {
        self.0.lock().unwrap().push(draft);
    }
}

/// Swift sending what the composer of `key` holds: the field empties as the
/// send begins.
fn emptied(phone: &Phone, key: &str) {
    let version = phone.window.draft(key.to_owned()).version;
    phone
        .window
        .set_draft(key.to_owned(), String::new(), version);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sessions_draft_is_there_the_next_run_and_an_unreachable_remote_drops_nothing() {
    let desk = ServingServer::start("thin-drafts-kept").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let (kept_one, deleted) = (
        desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
            .await,
        desk.begin(&workspace(&holder, "dotfiles"), "Tidy the dotfiles")
            .await,
    );
    let kept_one = (kept_one, listed(&phone, "Map the workspace").await);
    let deleted = (deleted, listed(&phone, "Tidy the dotfiles").await);
    phone
        .window
        .set_draft(kept_one.1.clone(), "half a thought".to_owned(), 0);
    phone
        .window
        .set_draft(deleted.1.clone(), "another thought".to_owned(), 0);
    phone.core.left_front();
    assert_eq!(
        kept(phone.directory(), &kept_one.1).as_deref(),
        Some("half a thought"),
        "as text alone"
    );

    // The Remote answers no more, and while the app is not running a Session
    // is deleted there.
    gate.shut_now();
    desk.delete(deleted.0).await;
    let phone = phone.relaunched();
    assert_eq!(
        phone.window.draft(kept_one.1.clone()),
        Draft {
            text: "half a thought".to_owned(),
            version: 0,
            given: Vec::new(),
            written_here: true,
        }
    );
    phone
        .listing_until(|listing| !listing.unreachable.is_empty())
        .await;
    assert_eq!(
        phone.window.draft(deleted.1.clone()).text,
        "another thought",
        "an Unreachable Remote drops nothing"
    );
    phone.core.left_front();
    let phone = phone.relaunched();
    assert_eq!(
        phone.window.draft(deleted.1.clone()).text,
        "another thought"
    );

    // Once it answers, its listing holds one Session and not the other.
    gate.open_now();
    phone
        .listing_until(|listing| {
            listing.unreachable.is_empty()
                && lists(listing, &kept_one.1)
                && !lists(listing, &deleted.1)
        })
        .await;
    assert_eq!(phone.window.draft(deleted.1.clone()), Draft::default());
    assert_eq!(
        phone.window.draft(kept_one.1.clone()).text,
        "half a thought"
    );
    phone.core.left_front();
    assert_eq!(kept(phone.directory(), &deleted.1), None);
    assert_eq!(
        kept(phone.directory(), &kept_one.1).as_deref(),
        Some("half a thought")
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_whose_session_is_deleted_while_it_is_open_is_dropped_and_not_pushed_into_its_field()
 {
    let desk = ServingServer::start("thin-drafts-deleted").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = desk
        .begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    let reference = listed(&phone, "Map the workspace").await;
    let reading = phone.open(&reference);
    let told = Arc::new(Told(Mutex::default()));
    let _subscription = phone.window.watch_draft(reference.clone(), told.clone());
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        while told.0.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("told at once");
    phone
        .window
        .set_draft(reference.clone(), "half a thought".to_owned(), 0);

    desk.delete(session).await;
    phone
        .listing_until(|listing| !lists(listing, &reference))
        .await;
    // A listing asked before the draft was written does not speak for it;
    // the one asked as the deletion is heard does.
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        while !phone.window.draft(reference.clone()).text.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("dropped once its Remote answered without it");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        *told.0.lock().unwrap(),
        [Draft::default()],
        "told at once, and of nothing the core dropped"
    );
    phone.core.left_front();
    assert_eq!(kept(phone.directory(), &reference), None);

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_is_kept_in_its_draft_until_its_server_answers_and_dropped_once_it_has() {
    let desk = ServingServer::start("thin-drafts-sent").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, WORKING), "Tidy the build")
        .await;
    let reference = listed(&phone, "Tidy the build").await;
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;
    phone
        .window
        .set_draft(reference.clone(), "and the docs".to_owned(), 0);

    // Sent while no way answers: it waits, and the app is ended meanwhile.
    gate.shut_now();
    reading
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|composer| composer.unreachable.is_some())
        })
        .await;
    emptied(&phone, &reference);
    let session = reading.session.clone();
    let sending = tokio::spawn(async move { session.send("and the docs".to_owned()).await });
    reading
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(&item.kind, ItemKind::UserMessage { text, sending: true, .. }
                    if text == "and the docs")
            })
        })
        .await;
    phone.core.left_front();
    assert_eq!(
        kept(phone.directory(), &reference).as_deref(),
        Some(""),
        "later typing stays distinct from pending sends"
    );
    let pending = kept_pending(phone.directory(), &reference);
    assert_eq!(pending.len(), 1, "kept in pending until its Server answers");
    assert_eq!(pending[0]["text"], "and the docs");
    assert_eq!(pending[0]["delivery"], "steer");
    drop(reading);
    let phone = phone.relaunched();
    assert!(sending.await.expect("the send ends").is_err());
    assert_eq!(
        phone.window.draft(reference.clone()).text,
        "and the docs",
        "its text is in the composer the next run"
    );

    gate.open_now();
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;
    emptied(&phone, &reference);
    reading
        .session
        .send("and the docs".to_owned())
        .await
        .expect("sent and answered");
    phone.core.left_front();
    assert_eq!(kept(phone.directory(), &reference), None, "answered");
    assert_eq!(phone.window.draft(reference.clone()).text, "");

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_sent_from_the_landing_is_kept_in_its_draft_until_its_session_is_begun() {
    let desk = ServingServer::start("thin-drafts-landing").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let working = workspace(&holder, WORKING);
    desk.begin(&working, "Map the workspace").await;
    let first = listed(&phone, "Map the workspace").await;
    drop(phone.open(&first));
    phone
        .outlook_until(|outlook| matches!(outlook, Outlook::Remote { .. }))
        .await;
    let landing = phone.landing_until(|landing| landing.can_send).await;
    let key = landing.draft;
    phone
        .window
        .set_draft(key.clone(), "Tidy the build".to_owned(), 0);

    // Begun while no way answers, and the app is ended meanwhile.
    gate.shut_now();
    let reading = phone.begin("Tidy the build");
    emptied(&phone, &key);
    phone.core.left_front();
    assert_eq!(
        kept(phone.directory(), &key).as_deref(),
        Some("Tidy the build")
    );
    drop(reading);
    let phone = phone.relaunched();
    assert_eq!(phone.window.draft(key.clone()).text, "Tidy the build");

    gate.open_now();
    phone.landing_until(|landing| landing.can_send).await;
    emptied(&phone, &key);
    let reading = phone.begin("Tidy the build");
    reading
        .frame_until(|frame| {
            frame
                .bar
                .as_ref()
                .is_some_and(|bar| !bar.words.contains("Starting"))
        })
        .await;
    phone.core.left_front();
    assert_eq!(kept(phone.directory(), &key), None, "begun");

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_drafts_of_a_remote_no_longer_held_are_dropped_and_no_others() {
    let desk = ServingServer::start("thin-drafts-desk").await;
    let lab = ServingServer::start("thin-drafts-lab").await;
    let (desk_way, lab_way) = (
        Gate::open(desk.serving_address()).await,
        Gate::open(lab.serving_address()).await,
    );
    let phone = Phone::new();
    pair_through(&phone, &desk, &desk_way, "desk").await;
    pair_through(&phone, &lab, &lab_way, "lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "On the desk")
        .await;
    lab.begin(&workspace(&holder, "notes"), "In the lab").await;
    let (on_desk, in_lab) = (
        listed(&phone, "On the desk").await,
        listed(&phone, "In the lab").await,
    );
    phone
        .window
        .set_draft(on_desk.clone(), "for the desk".to_owned(), 0);
    phone
        .window
        .set_draft(in_lab.clone(), "for the lab".to_owned(), 0);
    // The Landing's is written where the Outlook stands, at the lab, paired
    // last; the Outlook turning toward the desk drops nothing.
    let landing = phone.landing_until(|_| true).await.draft;
    phone
        .outlook_until(|outlook| matches!(outlook, Outlook::Remote { name, .. } if name == "lab"))
        .await;
    phone
        .window
        .set_draft(landing.clone(), "to begin in the lab".to_owned(), 0);
    drop(phone.open(&on_desk));
    phone
        .outlook_until(|outlook| matches!(outlook, Outlook::Remote { name, .. } if name == "desk"))
        .await;
    assert_eq!(
        phone.window.draft(landing.clone()).text,
        "to begin in the lab"
    );
    phone.core.left_front();

    // The lab is no longer held, as once it is removed.
    let phone = phone.relaunched_after(|directory| {
        let path = directory.join("remotes.json");
        let remotes: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let held = remotes
            .into_iter()
            .filter(|remote| remote["name"] != "lab")
            .collect::<Vec<_>>();
        std::fs::write(&path, serde_json::to_vec(&held).unwrap()).unwrap();
    });
    assert_eq!(phone.window.draft(in_lab.clone()), Draft::default());
    assert_eq!(
        phone.window.draft(landing.clone()),
        Draft::default(),
        "the Landing's, written for the lab"
    );
    assert_eq!(phone.window.draft(on_desk.clone()).text, "for the desk");
    phone.core.left_front();
    assert_eq!(kept(phone.directory(), &in_lab), None);
    assert_eq!(kept(phone.directory(), &landing), None);

    desk.shutdown().await;
    lab.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_answered_after_the_app_left_the_front_is_not_in_its_composer_the_next_run() {
    let desk = ServingServer::start("thin-drafts-answered-away").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, WORKING), "Tidy the build")
        .await;
    let reference = listed(&phone, "Tidy the build").await;
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;

    gate.shut_now();
    reading
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|composer| composer.unreachable.is_some())
        })
        .await;
    emptied(&phone, &reference);
    let session = reading.session.clone();
    let sending = tokio::spawn(async move { session.send("and the docs".to_owned()).await });
    reading
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(&item.kind, ItemKind::UserMessage { text, sending: true, .. }
                    if text == "and the docs")
            })
        })
        .await;
    // The app leaves the front with it on its way, and it is answered in the
    // background time held for it; then iOS suspends the app and ends it,
    // with no moment waited.
    phone.core.left_front();
    assert_eq!(
        kept(phone.directory(), &reference).as_deref(),
        Some(""),
        "later typing stays distinct from pending sends"
    );
    let pending = kept_pending(phone.directory(), &reference);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["text"], "and the docs");
    gate.open_now();
    sending
        .await
        .expect("the send ends")
        .expect("sent and answered");
    phone.acts_until(false).await;
    drop(reading);
    let phone = phone.relaunched();
    assert_eq!(phone.window.draft(reference.clone()), Draft::default());

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_written_in_a_session_being_begun_is_not_dropped_by_a_listing_that_does_not_hold_it_yet()
 {
    let desk = ServingServer::start("thin-drafts-provisional").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let working = workspace(&holder, WORKING);
    desk.begin(&working, "Map the workspace").await;
    drop(phone.open(&listed(&phone, "Map the workspace").await));
    phone.landing_until(|landing| landing.can_send).await;
    // Its Workspace's directory goes, so the Session begun there is refused,
    // and stands where it is being begun.
    std::fs::remove_dir_all(&working).expect("take the Workspace's directory away");
    let reading = phone.begin("Tidy the build");
    let provisional = reading.session.reference();
    reading
        .conversation_until(|items| {
            items
                .iter()
                .any(|item| matches!(item.kind, ItemKind::Refused { .. }))
        })
        .await;
    phone
        .window
        .set_draft(provisional.clone(), "Tidy the whole build".to_owned(), 0);

    // The Remote answers with a listing asked since, which does not hold it.
    desk.begin(&workspace(&holder, "shaman"), "Asked meanwhile")
        .await;
    listed(&phone, "Asked meanwhile").await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        phone.window.draft(provisional.clone()).text,
        "Tidy the whole build"
    );

    // Left, it is discarded unmade, and its own composer's draft with it.
    reading.session.close();
    assert_eq!(phone.window.draft(provisional), Draft::default());

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_that_may_have_been_sent_says_so_the_next_run_until_it_is_sent_again() {
    let desk = ServingServer::start("thin-drafts-maybe-sent").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = desk
        .begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    let reference = listed(&phone, "Map the workspace").await;
    let reading = phone.open(&reference);
    reading.conversation_until(|items| items.len() > 1).await;

    // What the phone says reaches the Server and commits, and nothing comes back.
    gate.mute_now();
    emptied(&phone, &reference);
    reading
        .session
        .send("One more thing".to_owned())
        .await
        .expect_err("its answer was lost");
    let committed_before_retry: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "One more thing")
        .collect();
    assert_eq!(
        committed_before_retry.len(),
        1,
        "server committed the prompt before the reply was lost"
    );
    let original_id = committed_before_retry[0].id;
    drop(reading);
    let phone = phone.relaunched();
    gate.unmute_now();

    let note = |frame: &shaman_thin_client::SessionFrame| {
        frame
            .composer
            .as_ref()
            .and_then(|composer| composer.note.clone())
    };
    let reading = phone.open(&reference);
    let frame = reading.frame_until(|frame| frame.composer.is_some()).await;
    assert_eq!(
        note(&frame).as_deref(),
        Some("The server did not answer, so this prompt may have been sent")
    );
    assert_eq!(phone.window.draft(reference.clone()).text, "One more thing");

    reading.frame_until(|frame| frame.bar.is_none()).await;
    // Never auto-send on reconnect or relaunch: still one admission before explicit retry.
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        desk.read(session)
            .await
            .prompts
            .iter()
            .filter(|prompt| prompt.text == "One more thing")
            .count(),
        1
    );

    emptied(&phone, &reference);
    reading
        .session
        .send("One more thing".to_owned())
        .await
        .expect("sent again, and answered idempotently");
    let after_retry: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "One more thing")
        .collect();
    assert_eq!(
        after_retry.len(),
        1,
        "explicit unchanged retry after relaunch must hit server idempotence for one admission"
    );
    assert_eq!(after_retry[0].id, original_id);
    reading.frame_until(|frame| note(frame).is_none()).await;
    drop(reading);
    let phone = phone.relaunched();
    let reading = phone.open(&reference);
    let frame = reading.frame_until(|frame| frame.composer.is_some()).await;
    assert_eq!(note(&frame), None, "nothing it holds may have been sent");

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_reply_after_commit_relaunch_and_unchanged_queue_retry_admits_once() {
    let desk = ServingServer::start("thin-drafts-queue-idempotent").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = desk
        .begin(&workspace(&holder, WORKING), "Working session")
        .await;
    let reference = listed(&phone, "Working session").await;
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;

    // Queue a prompt while the reply is dropped after the server commits it.
    gate.mute_now();
    emptied(&phone, &reference);
    reading
        .session
        .queue("Follow up after turn".to_owned())
        .await
        .expect_err("reply lost");
    let committed: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Follow up after turn")
        .collect();
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].delivery, PromptDelivery::Queue);
    let original_id = committed[0].id;

    // Verify disk persisted the prompt ID, content, delivery choice, and
    // remote/session association.
    let disk = on_disk(phone.directory());
    let uncertain = &disk[&reference]["uncertain"];
    assert_eq!(uncertain["id"], serde_json::to_value(original_id).unwrap());
    assert_eq!(uncertain["text"], "Follow up after turn");
    assert_eq!(uncertain["delivery"], "queue");
    assert_eq!(
        uncertain["session_id"],
        serde_json::to_value(session).unwrap()
    );

    drop(reading);
    let phone = phone.relaunched();
    gate.unmute_now();
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;

    // Explicit unchanged Queue retry -> identical request -> one admission.
    emptied(&phone, &reference);
    reading
        .session
        .queue("Follow up after turn".to_owned())
        .await
        .expect("unchanged queue retry succeeds idempotently");
    let after: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Follow up after turn")
        .collect();
    assert_eq!(after.len(), 1, "one admission on unchanged queue retry");
    assert_eq!(after[0].id, original_id);
    assert_eq!(after[0].delivery, PromptDelivery::Queue);

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn edit_changed_delivery_and_newer_draft_after_lost_reply_start_new_prompts() {
    let desk = ServingServer::start("thin-drafts-edit-delivery").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = desk
        .begin(&workspace(&holder, WORKING), "Working session")
        .await;
    let reference = listed(&phone, "Working session").await;
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;

    // 1. Lose reply on Steer, relaunch, then change delivery to Queue -> new prompt (no PromptConflict!).
    gate.mute_now();
    emptied(&phone, &reference);
    reading
        .session
        .send("Change my delivery".to_owned())
        .await
        .expect_err("reply lost");
    drop(reading);
    let phone = phone.relaunched();
    gate.unmute_now();
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;
    emptied(&phone, &reference);
    reading
        .session
        .queue("Change my delivery".to_owned())
        .await
        .expect("changed delivery starts a fresh prompt without conflict");
    let changed_delivery: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Change my delivery")
        .collect();
    assert_eq!(
        changed_delivery.len(),
        2,
        "original Steer + new Queue prompt"
    );
    assert_ne!(changed_delivery[0].id, changed_delivery[1].id);
    assert_eq!(changed_delivery[0].delivery, PromptDelivery::Steer);
    assert_eq!(changed_delivery[1].delivery, PromptDelivery::Queue);

    // 2. Lose reply, edit text (newer draft), relaunch, then send -> new prompt.
    gate.mute_now();
    emptied(&phone, &reference);
    reading
        .session
        .send("Original wording".to_owned())
        .await
        .expect_err("reply lost");
    let version = phone.window.draft(reference.clone()).version;
    phone
        .window
        .set_draft(reference.clone(), "Edited wording".to_owned(), version);
    phone.core.left_front();
    assert!(
        on_disk(phone.directory())[&reference]
            .get("uncertain")
            .is_none(),
        "newer edited draft clears old uncertain ID on disk"
    );
    drop(reading);
    let phone = phone.relaunched();
    gate.unmute_now();
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;
    assert_eq!(phone.window.draft(reference.clone()).text, "Edited wording");
    emptied(&phone, &reference);
    reading
        .session
        .send("Edited wording".to_owned())
        .await
        .expect("edited prompt admits fresh");
    let prompts = desk.read(session).await.prompts;
    let orig = prompts
        .iter()
        .find(|p| p.text == "Original wording")
        .expect("original committed before lost reply");
    let edited = prompts
        .iter()
        .find(|p| p.text == "Edited wording")
        .expect("edited admitted as a new prompt");
    assert_ne!(orig.id, edited.id);

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn later_typing_stays_distinct_from_pending_sends_and_survives_answer() {
    let desk = ServingServer::start("thin-drafts-later-typing").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, WORKING), "Working session")
        .await;
    let reference = listed(&phone, "Working session").await;
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;

    gate.shut_now();
    reading
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|composer| composer.unreachable.is_some())
        })
        .await;
    emptied(&phone, &reference);
    let session = reading.session.clone();
    let sending = tokio::spawn(async move { session.send("First pending".to_owned()).await });
    reading
        .conversation_until(|items| {
            items.iter().any(|item| {
                matches!(&item.kind, ItemKind::UserMessage { text, sending: true, .. } if text == "First pending")
            })
        })
        .await;

    // Type a newer draft while the first send is still pending.
    let version = phone.window.draft(reference.clone()).version;
    phone
        .window
        .set_draft(reference.clone(), "Second typed later".to_owned(), version);
    phone.core.left_front();
    assert_eq!(
        kept(phone.directory(), &reference).as_deref(),
        Some("Second typed later"),
        "later typing stays separate in text"
    );
    let pending = kept_pending(phone.directory(), &reference);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["text"], "First pending");

    // Once the pending send answers, later typing remains cleanly without uncertainty.
    gate.open_now();
    sending
        .await
        .expect("send task joins")
        .expect("pending send answered");
    phone.acts_until(false).await;
    assert_eq!(
        phone.window.draft(reference.clone()).text,
        "Second typed later"
    );
    assert!(kept_pending(phone.directory(), &reference).is_empty());
    assert_eq!(
        kept(phone.directory(), &reference).as_deref(),
        Some("Second typed later")
    );
    assert!(
        on_disk(phone.directory())[&reference]
            .get("maybe_sent")
            .is_none()
    );

    drop(reading);
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_prompt_clears_uncertainty_and_simultaneous_windows_share_retry_id() {
    let desk = ServingServer::start("thin-drafts-refused-windows").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = desk
        .begin(&workspace(&holder, WORKING), "Working session")
        .await;
    let reference = listed(&phone, "Working session").await;
    let other = phone.another_window();
    let reading = phone.open(&reference);
    let beside = other.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;
    beside.frame_until(|frame| frame.bar.is_some()).await;

    // 1. Refused prompt (Observe grant forbids operating) must not persist uncertainty.
    let phone_fp = phone.device().await.fingerprint;
    desk.grant(&phone_fp, PeerGrantPreset::Observe.grant())
        .await;
    emptied(&phone, &reference);
    let refused = reading.session.send("Refused work".to_owned()).await;
    assert!(
        matches!(refused, Err(ActError::Forbidden { .. })),
        "{refused:?}"
    );
    let disk = on_disk(phone.directory());
    assert!(disk[&reference].get("uncertain").is_none());
    assert!(disk[&reference].get("maybe_sent").is_none());
    desk.grant(&phone_fp, PeerGrantPreset::Full.grant()).await;
    reading
        .frame_until(|frame| frame.composer.as_ref().is_some_and(|c| c.can_send))
        .await;

    // 2. Window 1 loses a reply after server commits; Window 2 retries unchanged -> ONE admission!
    gate.mute_now();
    emptied(&phone, &reference);
    reading
        .session
        .send("Shared across windows".to_owned())
        .await
        .expect_err("reply lost");
    let before: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Shared across windows")
        .collect();
    assert_eq!(before.len(), 1);
    let original_id = before[0].id;

    gate.unmute_now();
    beside
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|composer| composer.unreachable.is_none())
        })
        .await;
    let v2 = other.window.draft(reference.clone()).version;
    other.window.set_draft(reference.clone(), String::new(), v2);
    beside
        .session
        .send("Shared across windows".to_owned())
        .await
        .expect("window 2 unchanged retry succeeds idempotently");
    let after: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Shared across windows")
        .collect();
    assert_eq!(after.len(), 1, "simultaneous windows retry must admit once");
    assert_eq!(after[0].id, original_id);

    drop((reading, beside));
    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_draft_without_id_and_remote_removal_behave_safely() {
    let desk = ServingServer::start("thin-drafts-legacy-desk").await;
    let lab = ServingServer::start("thin-drafts-legacy-lab").await;
    let (desk_way, lab_way) = (
        Gate::open(desk.serving_address()).await,
        Gate::open(lab.serving_address()).await,
    );
    let phone = Phone::new();
    pair_through(&phone, &desk, &desk_way, "desk").await;
    pair_through(&phone, &lab, &lab_way, "lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let desk_session = desk
        .begin(&workspace(&holder, WORKING), "Desk session")
        .await;
    lab.begin(&workspace(&holder, WORKING), "Lab session").await;
    let desk_ref = listed(&phone, "Desk session").await;
    let lab_ref = listed(&phone, "Lab session").await;

    // Create an uncertain prompt on `lab` with a real preserved ID.
    let lab_reading = phone.open(&lab_ref);
    lab_reading.frame_until(|frame| frame.bar.is_some()).await;
    lab_way.mute_now();
    emptied(&phone, &lab_ref);
    lab_reading
        .session
        .send("Uncertain on lab".to_owned())
        .await
        .expect_err("reply lost");
    assert!(
        on_disk(phone.directory())[&lab_ref]
            .get("uncertain")
            .is_some()
    );
    drop(lab_reading);
    lab_way.unmute_now();

    // Inject a legacy uncertain draft (no `uncertain` ID field) for `desk`.
    let phone = phone.relaunched_after(|directory| {
        let path = directory.join(DRAFTS_FILE);
        let mut map: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        map.insert(
            desk_ref.clone(),
            serde_json::json!({
                "text": "Legacy without ID",
                "maybe_sent": true
            }),
        );
        std::fs::write(&path, serde_json::to_vec(&map).unwrap()).unwrap();
    });

    // Legacy draft preserves text and uncertainty note without claiming an old ID.
    let desk_reading = phone.open(&desk_ref);
    let frame = desk_reading
        .frame_until(|frame| frame.composer.is_some())
        .await;
    assert_eq!(
        frame.composer.as_ref().and_then(|c| c.note.as_deref()),
        Some("The server did not answer, so this prompt may have been sent")
    );
    assert_eq!(
        phone.window.draft(desk_ref.clone()).text,
        "Legacy without ID"
    );
    desk_reading.frame_until(|frame| frame.bar.is_some()).await;
    emptied(&phone, &desk_ref);
    desk_reading
        .session
        .send("Legacy without ID".to_owned())
        .await
        .expect("legacy draft sends with fresh ID");
    assert_eq!(
        desk.read(desk_session)
            .await
            .prompts
            .iter()
            .filter(|p| p.text == "Legacy without ID")
            .count(),
        1
    );

    // Removing `lab` immediately removes its uncertain prompt and ID from memory and disk.
    let servers = phone.servers().await;
    let lab_remote = servers
        .remotes
        .into_iter()
        .find(|row| row.name == "lab")
        .expect("lab paired")
        .remote;
    phone
        .core
        .remove_remote(lab_remote)
        .await
        .expect("remove lab");
    assert_eq!(phone.window.draft(lab_ref.clone()), Draft::default());
    assert!(
        !on_disk(phone.directory()).contains_key(&lab_ref),
        "removing a remote removes its persisted uncertain prompt"
    );

    drop(desk_reading);
    desk.shutdown().await;
    lab.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn sole_send_reconstructs_delivery_when_turn_finishes_on_acp_working_and_before_snapshot() {
    // Part A: Queued prompt retried after Turn settles (becomes idle), AND
    // explicit switch from Queue to Steer while working on a steering provider.
    let desk = ServingServer::start("thin-drafts-delivery-state").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = desk
        .begin(&workspace(&holder, SCRIPTED), "Working session")
        .await;
    let script = desk.script().await;
    let reference = listed(&phone, "Working session").await;
    let reading = phone.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;

    // 1. Queue while working -> server commits -> reply lost -> turns finish (idle) -> relaunch -> sole send()!
    gate.mute_now();
    emptied(&phone, &reference);
    reading
        .session
        .queue("Queued then idle".to_owned())
        .await
        .expect_err("reply lost");
    let committed_idle: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Queued then idle")
        .collect();
    assert_eq!(committed_idle.len(), 1);
    assert_eq!(committed_idle[0].delivery, PromptDelivery::Queue);
    let queued_idle_id = committed_idle[0].id;
    // Complete turn 1 (which starts the queued turn 2), then complete turn 2
    // so the session becomes idle (composer.queue == None).
    script
        .send(Ok(ProviderEvent::TurnCompleted.into()))
        .expect("complete first turn");
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        while desk.read(session).await.turns.len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("queued turn started");
    script
        .send(Ok(ProviderEvent::TurnCompleted.into()))
        .expect("complete queued turn");
    drop(reading);
    let phone = phone.relaunched();
    gate.unmute_now();
    let reading = phone.open(&reference);
    reading
        .frame_until(|frame| {
            frame.bar.is_none()
                && frame
                    .composer
                    .as_ref()
                    .is_some_and(|composer| composer.queue.is_none())
        })
        .await;
    emptied(&phone, &reference);
    reading
        .session
        .send("Queued then idle".to_owned())
        .await
        .expect("sole send on idle session reconstructs Queue delivery and hits idempotence");
    let after_idle: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Queued then idle")
        .collect();
    assert_eq!(
        after_idle.len(),
        1,
        "retrying a queued prompt after turn settles must admit once"
    );
    assert_eq!(after_idle[0].id, queued_idle_id);
    assert_eq!(after_idle[0].delivery, PromptDelivery::Queue);

    // 2. While working on a steering provider (composer.queue.is_some()),
    // explicitly tapping send() on a persisted Queue prompt switches delivery -> NEW prompt.
    let working_session = desk
        .begin(&workspace(&holder, WORKING), "Working switch")
        .await;
    let working_ref = listed(&phone, "Working switch").await;
    let working_reading = phone.open(&working_ref);
    working_reading
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|composer| composer.queue.is_some())
        })
        .await;
    gate.mute_now();
    emptied(&phone, &working_ref);
    working_reading
        .session
        .queue("Explicitly switch to steer".to_owned())
        .await
        .expect_err("reply lost");
    drop((reading, working_reading));
    let phone = phone.relaunched();
    gate.unmute_now();
    let working_reading = phone.open(&working_ref);
    working_reading
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|composer| composer.queue.is_some())
        })
        .await;
    emptied(&phone, &working_ref);
    working_reading
        .session
        .send("Explicitly switch to steer".to_owned())
        .await
        .expect("explicit Steer when Queue choice is offered starts a new prompt");
    let switched: Vec<_> = desk
        .read(working_session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Explicitly switch to steer")
        .collect();
    assert_eq!(switched.len(), 2, "original Queue + explicit Steer");
    assert_ne!(switched[0].id, switched[1].id);
    assert_eq!(switched[0].delivery, PromptDelivery::Queue);
    assert_eq!(switched[1].delivery, PromptDelivery::Steer);

    drop(working_reading);
    desk.shutdown().await;
    phone.shutdown();

    // Part B: Non-steering ACP provider — idle send (Steer) commits and starts
    // working before reply is lost; after relaunch, session is working so
    // default delivery is Queue (composer.queue == None); sole send() must
    // reconstruct Steer + original ID for ONE admission!
    let acp = ServingServer::start_hosting_an_acp_provider("thin-drafts-acp-delivery").await;
    let acp_gate = Gate::open(acp.serving_address()).await;
    let acp_phone = Phone::new();
    pair_through(&acp_phone, &acp, &acp_gate, "acp").await;
    let acp_holder = tempfile::tempdir().expect("make ACP Workspace");
    let acp_session = acp
        .begin(&workspace(&acp_holder, SCRIPTED), "ACP session")
        .await;
    let acp_script = acp.script().await;
    // Settle initial turn so the ACP session is idle first.
    acp_script
        .send(Ok(ProviderEvent::TurnCompleted.into()))
        .expect("complete initial ACP turn");
    let acp_ref = listed(&acp_phone, "ACP session").await;
    let acp_reading = acp_phone.open(&acp_ref);
    acp_reading
        .frame_until(|frame| frame.bar.is_none() && frame.composer.is_some())
        .await;

    // Send from idle -> uses Steer; server commits and starts a working turn
    // while reply is lost.
    acp_gate.mute_now();
    emptied(&acp_phone, &acp_ref);
    acp_reading
        .session
        .send("ACP idle prompt".to_owned())
        .await
        .expect_err("reply lost");
    let acp_before: Vec<_> = acp
        .read(acp_session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "ACP idle prompt")
        .collect();
    assert_eq!(acp_before.len(), 1);
    assert_eq!(acp_before[0].delivery, PromptDelivery::Steer);
    let acp_original_id = acp_before[0].id;
    drop(acp_reading);

    let acp_phone = acp_phone.relaunched();
    acp_gate.unmute_now();
    let acp_reading = acp_phone.open(&acp_ref);
    // Wait until the ACP session snapshot shows it is Working (composer.queue == None,
    // default delivery flipped to Queue!).
    acp_reading
        .frame_until(|frame| {
            frame.bar.is_some()
                && frame
                    .composer
                    .as_ref()
                    .is_some_and(|composer| composer.queue.is_none())
        })
        .await;
    emptied(&acp_phone, &acp_ref);
    acp_reading
        .session
        .send("ACP idle prompt".to_owned())
        .await
        .expect("sole send on working ACP session reconstructs Steer and hits idempotence");
    let acp_after: Vec<_> = acp
        .read(acp_session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "ACP idle prompt")
        .collect();
    assert_eq!(
        acp_after.len(),
        1,
        "retrying idle ACP prompt after turn starts working must admit once"
    );
    assert_eq!(acp_after[0].id, acp_original_id);
    assert_eq!(acp_after[0].delivery, PromptDelivery::Steer);

    drop(acp_reading);
    acp.shutdown().await;
    acp_phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn temporary_forbidden_preserves_uncertain_id_and_window_echo_race_admits_once() {
    let desk = ServingServer::start("thin-drafts-forbidden-race").await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_through(&phone, &desk, &gate, "desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let session = desk
        .begin(&workspace(&holder, WORKING), "Working session")
        .await;
    let reference = listed(&phone, "Working session").await;
    let other = phone.another_window();
    let reading = phone.open(&reference);
    let beside = other.open(&reference);
    reading.frame_until(|frame| frame.bar.is_some()).await;
    beside.frame_until(|frame| frame.bar.is_some()).await;

    // 1. Lose reply after commit -> temporary grant downgrade to Observe ->
    // Forbidden retry must NOT erase preserved ID -> restore Full -> retry admits once!
    gate.mute_now();
    emptied(&phone, &reference);
    reading
        .session
        .send("Survive forbidden".to_owned())
        .await
        .expect_err("reply lost");
    let committed: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Survive forbidden")
        .collect();
    assert_eq!(committed.len(), 1);
    let original_id = committed[0].id;

    gate.unmute_now();
    let phone_fp = phone.device().await.fingerprint;
    desk.grant(&phone_fp, PeerGrantPreset::Observe.grant())
        .await;
    reading.frame_until(|frame| frame.composer.is_none()).await;
    emptied(&phone, &reference);
    let forbidden = reading.session.send("Survive forbidden".to_owned()).await;
    assert!(
        matches!(forbidden, Err(ActError::Forbidden { .. })),
        "{forbidden:?}"
    );
    assert_eq!(
        on_disk(phone.directory())[&reference]["uncertain"]["id"],
        serde_json::to_value(original_id).unwrap(),
        "temporary Forbidden must keep the preserved uncertain ID on disk"
    );

    desk.grant(&phone_fp, PeerGrantPreset::Full.grant()).await;
    reading
        .frame_until(|frame| frame.composer.as_ref().is_some_and(|c| c.can_send))
        .await;
    emptied(&phone, &reference);
    reading
        .session
        .send("Survive forbidden".to_owned())
        .await
        .expect("unchanged retry after grant restored hits server idempotence");
    let after_forbidden: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Survive forbidden")
        .collect();
    assert_eq!(
        after_forbidden.len(),
        1,
        "retry after temporary Forbidden must admit once"
    );
    assert_eq!(after_forbidden[0].id, original_id);

    // 2. Simultaneous-window race: Window 1 clears its field right before
    // sending, Window 2 echoes the unchanged given-back text in the gap, and
    // Window 1 then calls `send(...)` -> must STILL reuse the preserved ID for ONE admission!
    gate.mute_now();
    emptied(&phone, &reference);
    reading
        .session
        .send("Window echo race".to_owned())
        .await
        .expect_err("reply lost");
    let race_before: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Window echo race")
        .collect();
    assert_eq!(race_before.len(), 1);
    let race_id = race_before[0].id;
    gate.unmute_now();
    reading
        .frame_until(|frame| {
            frame
                .composer
                .as_ref()
                .is_some_and(|composer| composer.unreachable.is_none())
        })
        .await;

    let v = phone.window.draft(reference.clone()).version;
    // Window 1 empties synchronously before calling send()...
    phone.window.set_draft(reference.clone(), String::new(), v);
    // ...Window 2's followDraft()/take() echoes the unchanged text in that gap...
    other
        .window
        .set_draft(reference.clone(), "Window echo race".to_owned(), v);
    // ...Window 1's send() now runs!
    reading
        .session
        .send("Window echo race".to_owned())
        .await
        .expect("window 1 retry survives window 2 echo and hits idempotence");
    let race_after: Vec<_> = desk
        .read(session)
        .await
        .prompts
        .into_iter()
        .filter(|prompt| prompt.text == "Window echo race")
        .collect();
    assert_eq!(
        race_after.len(),
        1,
        "simultaneous window echo between empty and send must admit once"
    );
    assert_eq!(race_after[0].id, race_id);

    drop((reading, beside));
    desk.shutdown().await;
    phone.shutdown();
}

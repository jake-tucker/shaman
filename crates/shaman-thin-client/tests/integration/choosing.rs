//! Choosing where a Session begins, over real Serving Servers in process:
//! the Workspace Picker listing every Remote's Workspaces, choosing one
//! turning the Outlook and leaving the listing's scope, the Worktree choice
//! the Landing offers by what the Workspace is, and a Session begun in a new
//! Worktree its Server prepares first.
//!
//! Each Server stops before its phone, answering whatever the phone asked of
//! it as a Landing opened, rather than waiting on what a phone gone left
//! unread.

use std::path::{Path, PathBuf};

use shaman::protocol::{PeerCapability, PeerGrantPreset, Way};
use std::sync::{Arc, Mutex};

use crate::support::{self, Phone, ServingServer, WORKING};
use shaman_thin_client::{
    ActError, FrameListener, ItemKind, Landing, ModelOptionControl, ModelOptionRow, PairingOutcome,
    SessionFrame, WorkspacePicker, WorkspaceRow,
};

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

/// `path` as the file system resolves it, so a temporary directory reached
/// through a link reads as itself.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).expect("the directory stands")
}

fn git(directory: &Path, arguments: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Shaman")
        .env("GIT_AUTHOR_EMAIL", "shaman@example.com")
        .env("GIT_COMMITTER_NAME", "Shaman")
        .env("GIT_COMMITTER_EMAIL", "shaman@example.com")
        .status()
        .expect("run git");
    assert!(status.success(), "git {arguments:?} failed");
}

/// A Repository named `name` in `root`, on the branch `branch` with a first
/// commit.
fn repository(root: &Path, name: &str, branch: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).expect("make the Repository");
    git(&path, &["init", "-b", branch]);
    git(
        &path,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    path
}

/// A bare Repository named `name` in `root`.
fn bare(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    git(
        root,
        &["init", "--bare", "-b", "main", &path.to_string_lossy()],
    );
    path
}

/// The directory the Workspace Roots of a test's Server name, canonical so
/// what the Server lists reads as what the test made.
fn roots() -> (tempfile::TempDir, PathBuf) {
    let holder = tempfile::tempdir().expect("make the Workspace Root");
    let root = shaman::paths::canonical(holder.path()).expect("the Workspace Root stands");
    (holder, root)
}

fn row<'a>(
    picker: &'a WorkspacePicker,
    remote: Option<&str>,
    name: &str,
) -> Option<&'a WorkspaceRow> {
    picker
        .sections
        .iter()
        .filter(|section| remote.is_none_or(|remote| section.header.as_deref() == Some(remote)))
        .flat_map(|section| &section.rows)
        .find(|row| row.name == name)
}

fn names(picker: &WorkspacePicker) -> Vec<(Option<String>, Vec<String>)> {
    picker
        .sections
        .iter()
        .map(|section| {
            (
                section.header.clone(),
                section.rows.iter().map(|row| row.name.clone()).collect(),
            )
        })
        .collect()
}

/// Turns the Outlook toward the Workspace `name`, as choosing its row of the
/// picker does, and waits on the Landing standing there.
async fn choose(phone: &Phone, remote: Option<&str>, name: &str) -> Landing {
    let picker = phone
        .workspaces_until("", |picker| row(picker, remote, name).is_some())
        .await;
    let chosen = row(&picker, remote, name)
        .expect("offered")
        .workspace
        .clone();
    phone.window.choose_workspace(chosen).await.expect("chosen");
    phone
        .landing_until(|landing| {
            landing
                .workspace
                .as_ref()
                .is_some_and(|workspace| workspace.name == name)
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_picker_lists_every_remotes_workspaces_and_choosing_one_turns_the_outlook_alone() {
    let desk = ServingServer::start_offering_a_model("thin-choose-desk").await;
    let lab = ServingServer::start("thin-choose-lab").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let (_desk_holder, desk_root) = roots();
    repository(&desk_root, "shaman", "main");
    repository(&desk_root, "dotfiles", "main");
    desk.set_workspace_roots(&[&desk_root]).await;
    let (_lab_holder, lab_root) = roots();
    repository(&lab_root, "home-assistant", "main");
    lab.set_workspace_roots(&[&lab_root]).await;

    let picker = phone
        .workspaces_until("", |picker| {
            row(picker, Some("desk"), "dotfiles").is_some()
                && row(picker, Some("lab"), "home-assistant").is_some()
        })
        .await;
    assert_eq!(picker.title, "Begin in");
    assert_eq!(
        names(&picker),
        [
            (
                Some("desk".to_owned()),
                vec!["dotfiles".to_owned(), "shaman".to_owned()]
            ),
            (Some("lab".to_owned()), vec!["home-assistant".to_owned()]),
        ],
        "under a header for each Remote"
    );
    assert!(
        picker
            .sections
            .iter()
            .flat_map(|section| &section.rows)
            .all(|row| !row.chosen),
        "the Outlook, at the Remote paired last, stands in no Workspace yet"
    );

    // The listing is narrowed to the lab, and stays so.
    let listing = phone
        .listing_until(|listing| {
            listing
                .scopes
                .iter()
                .flat_map(|section| &section.choices)
                .any(|choice| choice.words == "All of lab")
        })
        .await;
    let lab_whole = listing
        .scopes
        .iter()
        .flat_map(|section| &section.choices)
        .find(|choice| choice.words == "All of lab")
        .expect("offered")
        .scope
        .clone();
    phone
        .window
        .narrow_listing(lab_whole)
        .await
        .expect("narrowed");
    phone.listing_until(|listing| listing.title == "lab").await;
    let landing = phone.landing_until(|landing| landing.agent.is_some()).await;
    assert_eq!(landing.agent.as_deref(), Some("Agent unavailable"));

    let landing = choose(&phone, Some("desk"), "shaman").await;
    assert_eq!(landing.place, "desk · shaman");
    assert_eq!(landing.elsewhere.as_deref(), Some("Begin somewhere else"));
    // Where its Server names an Agent, the selector says it, in the Agent
    // line's place.
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    assert_eq!(landing.agent, None);
    let tile = &landing.models.expect("a selector").tiles[0];
    assert_eq!(
        (tile.name.as_str(), tile.detail.as_str(), tile.chosen),
        ("Scripted", "none · default", true)
    );
    let picker = phone
        .workspaces_until("", |picker| {
            row(picker, Some("desk"), "shaman").is_some_and(|row| row.chosen)
        })
        .await;
    assert!(!row(&picker, Some("desk"), "dotfiles").unwrap().chosen);
    assert_eq!(
        phone.listing_until(|_| true).await.title,
        "lab",
        "the listing's scope stays where it was"
    );

    let searched = phone
        .workspaces_until("HOME", |picker| picker.sections.len() == 1)
        .await;
    assert_eq!(
        names(&searched),
        [(Some("lab".to_owned()), vec!["home-assistant".to_owned()])]
    );
    let nothing = phone
        .workspaces_until("kernel", |picker| picker.empty.is_some())
        .await;
    assert_eq!(nothing.empty.as_deref(), Some("No workspaces found"));
    assert!(nothing.sections.is_empty());

    desk.shutdown().await;
    lab.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_whose_server_cannot_read_it_is_dimmed_and_cannot_be_chosen() {
    let desk = ServingServer::start("thin-choose-gone").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    let (_holder, root) = roots();
    let gone = root.join("photo-archive");
    std::fs::create_dir_all(&gone).expect("make the Workspace");
    desk.begin(&gone, "Sort the photos").await;
    std::fs::remove_dir_all(&gone).expect("take the Workspace's directory away");
    // Each listing has the Server read every directory behind it, which the
    // listing after says, so the picker asks afresh each time it opens.
    let dimmed = |picker: &WorkspacePicker| {
        row(picker, None, "photo-archive").is_some_and(|row| row.unavailable.is_some())
    };
    let mut opened = 0;
    let picker = loop {
        if let Some(picker) = phone
            .workspaces_within(std::time::Duration::from_millis(200), dimmed)
            .await
        {
            break picker;
        }
        opened += 1;
        assert!(opened < 100, "the picker never dimmed the Workspace");
    };
    let archive = row(&picker, None, "photo-archive").expect("listed");
    assert_eq!(
        archive.unavailable.as_deref(),
        Some("Unavailable: its directory is gone")
    );
    let refused = phone
        .window
        .choose_workspace(archive.workspace.clone())
        .await
        .expect_err("refused");
    assert_eq!(
        refused,
        ActError::Invalid {
            message: "Unavailable: its directory is gone".to_owned()
        }
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_worktree_choice_names_the_main_worktree_and_a_workspace_outside_one_offers_none() {
    let desk = ServingServer::start("thin-choose-worktree").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    let (_holder, root) = roots();
    repository(&root, "shaman", "develop");
    bare(&root, "mirror.git");
    let notes = root.join("notes");
    std::fs::create_dir_all(&notes).expect("make the Workspace");
    desk.begin(&notes, "Gather the notes").await;
    desk.set_workspace_roots(&[&root]).await;

    choose(&phone, None, "shaman").await;
    let landing = phone
        .landing_until(|landing| {
            landing
                .worktree
                .as_ref()
                .is_some_and(|choice| choice.main != "On the main worktree")
        })
        .await;
    let choice = landing.worktree.expect("a Worktree choice");
    assert_eq!(choice.main, "On develop", "its Checkout State");
    assert_eq!(choice.new, "In a new worktree");
    assert_eq!(landing.working_copy, None);
    assert!(landing.can_send);

    let landing = choose(&phone, None, "notes").await;
    assert_eq!(landing.worktree, None, "outside source control");
    assert_eq!(landing.working_copy, None);
    assert!(landing.can_send);
    let refused = phone
        .window
        .begin_session("Gather more".to_owned(), true)
        .err()
        .expect("refused");
    assert!(matches!(refused, ActError::Invalid { .. }), "{refused:?}");

    choose(&phone, None, "mirror.git").await;
    let landing = phone
        .landing_until(|landing| landing.working_copy.is_some())
        .await;
    assert_eq!(landing.worktree, None, "a bare Repository");
    assert!(!landing.can_send, "it has no main Worktree to begin on");
    let refused = phone
        .window
        .begin_session("Mirror the tags".to_owned(), false)
        .err()
        .expect("refused");
    assert_eq!(
        refused,
        ActError::Invalid {
            message: landing.working_copy.clone().unwrap()
        }
    );

    desk.shutdown().await;
    phone.shutdown();
}

fn refused(items: &[shaman_thin_client::ConversationItem]) -> Option<String> {
    items.iter().find_map(|item| match &item.kind {
        ItemKind::Refused { words, .. } => Some(words.clone()),
        _ => None,
    })
}

fn session_id(reference: &str) -> shaman::protocol::SessionId {
    let (_, id) = reference.split_once('/').expect("a reference");
    serde_json::from_value(serde_json::Value::String(id.to_owned())).expect("a Session id")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_begun_in_a_new_worktree_has_it_prepared_first() {
    let desk = ServingServer::start_offering_a_model("thin-choose-new-worktree").await;
    let gate = support::Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    let invite = desk.invite(vec![Way::Direct(gate.address())]).await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, "desk".to_owned(), "Pocket".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    let (_holder, root) = roots();
    let main = repository(&root, WORKING, "main");
    desk.set_workspace_roots(&[&root]).await;
    choose(&phone, None, WORKING).await;
    phone
        .landing_until(|landing| landing.worktree.is_some() && landing.models.is_some())
        .await;

    // The Server is not reached until the way opens, so the preparation is
    // seen as it stands.
    gate.shut_now();
    let reading = phone.begin_in_new_worktree("Tidy the build");
    let bars = Bars::default();
    let _told = reading.session.watch_frame(Arc::new(bars.clone()));
    let frame = reading.frame().await;
    let bar = frame.bar.expect("a bar");
    assert_eq!(
        (bar.words.as_str(), bar.since, bar.stop),
        ("Creating worktree", None, None)
    );
    gate.open_now();
    let frame = reading
        .frame_until(|frame| frame.bar.as_ref().is_some_and(|bar| bar.since.is_some()))
        .await;
    assert_eq!(frame.bar.expect("a bar").words, "Working");
    assert_eq!(
        bars.read(),
        ["Creating worktree", "Starting", "Working"],
        "made first, then started"
    );

    let held = desk.read(session_id(&reading.session.reference())).await;
    let directory = canonical(&held.session.execution_directory.path);
    assert_ne!(directory, canonical(&main), "not the main Worktree");
    assert!(
        directory.join(".git").is_file(),
        "a linked Worktree of the Repository: {}",
        directory.display()
    );
    phone
        .listing_until(|listing| {
            listing
                .active
                .iter()
                .any(|row| row.session == reading.session.reference())
        })
        .await;

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_worktree_where_the_server_names_no_agent_is_refused_and_nothing_begins() {
    let desk = ServingServer::start("thin-choose-no-agent").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    let (_holder, root) = roots();
    repository(&root, WORKING, "main");
    desk.set_workspace_roots(&[&root]).await;
    choose(&phone, None, WORKING).await;
    phone
        .landing_until(|landing| landing.worktree.is_some())
        .await;

    let reading = phone.begin_in_new_worktree("Tidy the build");
    let conversation = reading
        .conversation_until(|items| refused(items).is_some())
        .await;
    assert_eq!(
        refused(&conversation.items).as_deref(),
        Some("Could not create session: the server names no agent to prepare a new worktree for")
    );
    phone.acts_until(false).await;

    desk.shutdown().await;
    phone.shutdown();
}

/// Every bar a Session's frame read, in order, each once however often it was
/// told again.
#[derive(Clone, Default)]
struct Bars(Arc<Mutex<Vec<String>>>);

impl Bars {
    fn read(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl FrameListener for Bars {
    fn changed(&self, frame: SessionFrame) {
        let Some(bar) = frame.bar else { return };
        let mut read = self.0.lock().unwrap();
        if read.last() != Some(&bar.words) {
            read.push(bar.words);
        }
    }
}

/// How many Worktrees the Repository at `main` has besides its main one.
fn linked_worktrees(main: &Path) -> usize {
    let listed = std::process::Command::new("git")
        .arg("-C")
        .arg(main)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .expect("list the Worktrees");
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count()
        - 1
}

/// A phone standing in a Repository of `desk`'s, whose Worktree preparation
/// is refused as not ready once, the Worktree made and kept.
async fn refused_preparation(desk: &ServingServer, phone: &Phone) -> (tempfile::TempDir, PathBuf) {
    pair(phone, desk, "desk").await;
    let (holder, root) = roots();
    let main = repository(&root, WORKING, "main");
    desk.set_workspace_roots(&[&root]).await;
    choose(phone, None, WORKING).await;
    phone
        .landing_until(|landing| landing.worktree.is_some() && landing.models.is_some())
        .await;
    desk.refuse_skills(true);
    (holder, main)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preparation_refused_is_resumed_when_tried_again_and_makes_one_worktree() {
    let desk = ServingServer::start_offering_a_model("thin-choose-resume").await;
    let phone = Phone::new();
    let (_holder, main) = refused_preparation(&desk, &phone).await;

    let reading = phone.begin_in_new_worktree("Tidy the build");
    let conversation = reading
        .conversation_until(|items| refused(items).is_some())
        .await;
    let why = refused(&conversation.items).unwrap();
    assert!(
        why.starts_with("Could not create session: ") && why.contains("retained for retry"),
        "{why}"
    );
    assert_eq!(linked_worktrees(&main), 1, "made, and kept");

    desk.refuse_skills(false);
    reading.session.try_again().await.expect("asked again");
    reading
        .frame_until(|frame| frame.bar.as_ref().is_some_and(|bar| bar.since.is_some()))
        .await;
    assert_eq!(linked_worktrees(&main), 1, "the same Worktree, resumed");
    let held = desk.read(session_id(&reading.session.reference())).await;
    assert_ne!(
        canonical(&held.session.execution_directory.path),
        canonical(&main)
    );
    assert_eq!(held.prompts[0].text, "Tidy the build");

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_written_instead_of_a_refused_preparation_resumes_it_too() {
    let desk = ServingServer::start_offering_a_model("thin-choose-resume-instead").await;
    let phone = Phone::new();
    let (_holder, main) = refused_preparation(&desk, &phone).await;

    let reading = phone.begin_in_new_worktree("Tidy the build");
    reading
        .conversation_until(|items| refused(items).is_some())
        .await;
    desk.refuse_skills(false);
    reading
        .session
        .send("Trim the shell".to_owned())
        .await
        .expect("sent in its place");
    reading
        .frame_until(|frame| frame.bar.as_ref().is_some_and(|bar| bar.since.is_some()))
        .await;
    assert_eq!(
        linked_worktrees(&main),
        1,
        "one Worktree, whatever the Prompt"
    );
    let held = desk.read(session_id(&reading.session.reference())).await;
    assert_eq!(held.prompts[0].text, "Trim the shell");

    desk.shutdown().await;
    phone.shutdown();
}

/// Each tile of the Landing's selector as its name, its detail and whether
/// it is chosen.
fn tiles(landing: &Landing) -> Vec<(String, String, bool)> {
    landing
        .models
        .iter()
        .flat_map(|selector| &selector.tiles)
        .map(|tile| (tile.name.clone(), tile.detail.clone(), tile.chosen))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_begun_runs_on_the_agent_chosen_which_is_kept_among_the_tiles_from_then_on() {
    let desk = ServingServer::start_offering_a_model("thin-choose-model").await;
    let gate = support::Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    let invite = desk.invite(vec![Way::Direct(gate.address())]).await;
    assert!(matches!(
        phone
            .window
            .confirm_pairing(invite, "desk".to_owned(), "Pocket".to_owned())
            .await,
        PairingOutcome::Paired { .. }
    ));
    let (_holder, root) = roots();
    repository(&root, WORKING, "main");
    desk.set_workspace_roots(&[&root]).await;
    choose(&phone, None, WORKING).await;
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    let own = ("Scripted".to_owned(), "none · default".to_owned());
    assert_eq!(tiles(&landing), [(own.0.clone(), own.1.clone(), true)]);
    let sheet = landing.models.expect("a selector").sheet;
    assert_eq!(
        sheet.providers[0]
            .models
            .iter()
            .map(|row| (row.name.as_str(), row.line.as_deref(), row.chosen))
            .collect::<Vec<_>>(),
        [
            ("Scripted", None, true),
            ("Thorough", Some("Slower, for hard work"), false)
        ]
    );

    // Chosen in the sheet, a Model stands among the tiles at once, and its
    // options at the sheet's foot.
    let thorough = sheet.providers[0].models[1].id.clone();
    phone.window.choose_model(thorough).expect("chosen");
    phone
        .window
        .choose_model_option("effort".to_owned(), "high".to_owned())
        .expect("set");
    let chosen = ("Thorough".to_owned(), "none · high".to_owned());
    let landing = phone
        .landing_until(|landing| tiles(landing).len() == 2 && tiles(landing)[1].1 == chosen.1)
        .await;
    assert_eq!(
        tiles(&landing),
        [
            (own.0.clone(), own.1.clone(), false),
            (chosen.0.clone(), chosen.1.clone(), true)
        ]
    );

    // Another new-session screen starts on the Server's own, the choice not
    // kept: no Session was begun with it.
    let (sender, mut heard) = tokio::sync::watch::channel(None);
    let another = phone
        .window
        .watch_landing("another".to_owned(), Arc::new(Told(sender)));
    let landing = heard
        .wait_for(|landing: &Option<Landing>| {
            landing
                .as_ref()
                .is_some_and(|landing| landing.models.is_some())
        })
        .await
        .expect("heard")
        .clone()
        .expect("a Landing");
    assert_eq!(tiles(&landing), [(own.0.clone(), own.1.clone(), true)]);
    drop(another);

    // Begun with it, the Session runs on it, in a Worktree prepared for it.
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    let thorough = landing.models.expect("a selector").sheet.providers[0].models[1]
        .id
        .clone();
    phone.window.choose_model(thorough).expect("chosen");
    phone
        .window
        .choose_model_option("effort".to_owned(), "high".to_owned())
        .expect("set");
    let reading = phone.begin_in_new_worktree("Tidy the build");
    reading
        .frame_until(|frame| frame.bar.as_ref().is_some_and(|bar| bar.since.is_some()))
        .await;
    let held = desk.read(session_id(&reading.session.reference())).await;
    let selection = held.session.agent_selection.expect("an Agent");
    assert_eq!(selection.model.as_str(), "thorough");
    assert_eq!(
        serde_json::to_value(&selection.options).expect("options"),
        serde_json::json!([{"id": "effort", "value": {"type": "select", "choice": "high"}}])
    );

    // What was begun with is kept by the phone, and stands among the tiles
    // after a relaunch: beside the Server's own, or as the Server's own
    // where the Server has come to give a new Session what its last ran on.
    phone
        .landing_until(|landing| tiles(landing).iter().any(|tile| tile.0 == chosen.0))
        .await;
    drop(reading);
    let phone = phone.relaunched();
    let landing = phone
        .landing_until(|landing| tiles(landing).iter().any(|tile| tile.0 == chosen.0))
        .await;
    if tiles(&landing)[0].0 == own.0 {
        assert_eq!(
            tiles(&landing),
            [
                (own.0.clone(), own.1.clone(), true),
                (chosen.0.clone(), chosen.1.clone(), false),
            ]
        );
    } else {
        assert_eq!(
            tiles(&landing),
            [(chosen.0.clone(), "none · high · default".to_owned(), true)],
            "once, as the Server's own"
        );
    }

    desk.shutdown().await;
    phone.shutdown();
}

/// A phone paired with `desk`, which offers its Models, standing in its
/// Workspace [`WORKING`], a Repository, and its directory.
async fn choosing_on(desk: &ServingServer) -> (Phone, tempfile::TempDir, PathBuf) {
    let phone = Phone::new();
    pair(&phone, desk, "desk").await;
    let (holder, root) = roots();
    let working = repository(&root, WORKING, "main");
    desk.set_workspace_roots(&[&root]).await;
    choose(&phone, None, WORKING).await;
    (phone, holder, working)
}

/// Chooses the Model named `name` in the sheet of the Landing's selector.
async fn choose_model(phone: &Phone, name: &str) {
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    let row = landing
        .models
        .expect("a selector")
        .sheet
        .providers
        .into_iter()
        .flat_map(|section| section.models)
        .find(|row| row.name == name)
        .expect("listed");
    phone.window.choose_model(row.id).expect("chosen");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_is_kept_among_the_tiles_only_once_a_session_is_begun_with_it() {
    let desk = ServingServer::start_offering_a_model("thin-choose-refused").await;
    let (phone, _holder, working) = choosing_on(&desk).await;
    choose_model(&phone, "Thorough").await;
    phone
        .landing_until(|landing| tiles(landing).len() == 2)
        .await;

    // Its Workspace's directory gone, the beginning is refused: nothing
    // began, so what it was to run on is not kept, and the Landing stands
    // on the Server's own alone.
    std::fs::remove_dir_all(&working).expect("take the Workspace's directory away");
    let reading = phone.begin("Tidy the build");
    reading
        .conversation_until(|items| refused(items).is_some())
        .await;
    phone.acts_until(false).await;
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    assert_eq!(
        tiles(&landing),
        [("Scripted".to_owned(), "none · default".to_owned(), true)],
        "a refused beginning keeps nothing"
    );

    // Tried again where it can begin, it begins, and is kept from then on.
    std::fs::create_dir_all(&working).expect("make the Workspace again");
    reading.session.try_again().await.expect("asked again");
    reading
        .frame_until(|frame| frame.bar.as_ref().is_some_and(|bar| bar.since.is_some()))
        .await;
    let landing = phone
        .landing_until(|landing| tiles(landing).iter().any(|tile| tile.0 == "Thorough"))
        .await;
    assert!(
        tiles(&landing)
            .iter()
            .any(|tile| tile.0 == "Thorough" && tile.1.starts_with("none · low")),
        "{:?}",
        tiles(&landing)
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_to_another_remote_and_back_starts_on_the_servers_own_again() {
    let desk = ServingServer::start_offering_a_model("thin-choose-turn-desk").await;
    let lab = ServingServer::start_offering_a_model("thin-choose-turn-lab").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    let (_desk_holder, desk_root) = roots();
    let (_lab_holder, lab_root) = roots();
    repository(&desk_root, "shaman", "main");
    repository(&lab_root, "assistant", "main");
    desk.set_workspace_roots(&[&desk_root]).await;
    lab.set_workspace_roots(&[&lab_root]).await;

    choose(&phone, Some("desk"), "shaman").await;
    choose_model(&phone, "Thorough").await;
    let landing = phone
        .landing_until(|landing| tiles(landing).len() == 2)
        .await;
    assert!(tiles(&landing)[1].2, "chosen on the desk");
    // The same screen followed again keeps what it chose.
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    assert!(tiles(&landing)[1].2, "{:?}", tiles(&landing));

    // Turned to the lab, nothing is chosen there; and turned back, what was
    // chosen on the desk is chosen no more.
    choose(&phone, Some("lab"), "assistant").await;
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    let own = [("Scripted".to_owned(), "none · default".to_owned(), true)];
    assert_eq!(tiles(&landing), own);
    choose(&phone, Some("desk"), "shaman").await;
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    assert_eq!(tiles(&landing), own);

    desk.shutdown().await;
    lab.shutdown().await;
    phone.shutdown();
}

/// Sends on each Landing it is told.
struct Told(tokio::sync::watch::Sender<Option<Landing>>);

impl shaman_thin_client::LandingListener for Told {
    fn changed(&self, landing: Landing) {
        self.0.send_replace(Some(landing));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_whose_directories_the_phone_may_not_read_is_asked_to_resolve_none_until_it_may() {
    let server = ServingServer::start_offering_a_model("thin-choosing-unbrowsed").await;
    let phone = Phone::new();
    pair(&phone, &server, "desk").await;
    let (_holder, root) = roots();
    repository(&root, "shaman", "develop");
    server.set_workspace_roots(&[&root]).await;
    let browsing = PeerCapability::FilesystemRead;
    server
        .hold(&PeerCapability::ALL.map(|held| {
            if held == browsing {
                PeerCapability::SessionsRead
            } else {
                held
            }
        }))
        .await;
    let picker = phone
        .workspaces_until("", |picker| {
            row(picker, None, "shaman").is_some() && picker.sections[0].note.is_some()
        })
        .await;
    assert_eq!(
        picker.sections[0].note.as_deref(),
        Some("Directory browsing is not allowed on the server")
    );

    let main = |landing: &Landing| {
        landing
            .worktree
            .as_ref()
            .map(|choice| choice.main.as_str().to_owned())
    };
    let landing = choose(&phone, None, "shaman").await;
    assert_eq!(main(&landing).as_deref(), Some("On the main worktree"));
    assert!(landing.can_send, "a session may begin there all the same");

    // One Landing up throughout, which names the branch as soon as it may.
    tokio::join!(
        phone.landing_until(|landing| main(landing).as_deref() == Some("On develop")),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            server.hold(&PeerCapability::ALL).await;
        }
    );

    server.shutdown().await;
    phone.shutdown();
}

/// A phone paired with `desk`, which hosts an ACP Provider, standing in a
/// Repository whose Sessions each begin and fail their first Turn: one left
/// Working holds the Repository, and no other begins there.
async fn choosing_modes_on(desk: &ServingServer) -> (Phone, tempfile::TempDir) {
    let phone = Phone::new();
    pair(&phone, desk, "desk").await;
    let (holder, root) = roots();
    repository(&root, "shaman", "main");
    desk.set_workspace_roots(&[&root]).await;
    choose(&phone, None, "shaman").await;
    (phone, holder)
}

/// Has `desk` hold the phone to routine work, and waits until it has heard.
async fn limited(desk: &ServingServer, phone: &Phone) -> Landing {
    desk.grant(&phone.fingerprint(), PeerGrantPreset::Operate.grant())
        .await;
    phone
        .landing_until(|landing| landing.tag.as_deref() == Some("routine limit"))
        .await
}

/// A combination as the Session `reference` names runs on it: its Model, and
/// each option it names with the choice made.
async fn runs_on(desk: &ServingServer, reference: &str) -> (String, Vec<(String, String)>) {
    let held = desk.read(session_id(reference)).await;
    let selection = held.session.agent_selection.expect("an Agent");
    let options = serde_json::to_value(&selection.options).expect("options");
    let text = |value: &serde_json::Value| value.as_str().expect("text").to_owned();
    let options = options
        .as_array()
        .expect("a list")
        .iter()
        .map(|option| (text(&option["id"]), text(&option["value"]["choice"])))
        .collect();
    (selection.model.as_str().to_owned(), options)
}

/// Waits until the Session `reading` begins is the one its Server made.
async fn begun(reading: &support::Reading) {
    reading
        .conversation_until(|items| {
            refused(items).is_none()
                && items
                    .iter()
                    .any(|item| matches!(&item.kind, ItemKind::UserMessage { sending: false, .. }))
        })
        .await;
}

/// Begins a Session with the Prompt `text`, and answers what it [`runs_on`]
/// once its Server has made it.
async fn begun_on(
    desk: &ServingServer,
    phone: &Phone,
    text: &str,
) -> (String, Vec<(String, String)>) {
    let reading = phone.begin(text);
    begun(&reading).await;
    runs_on(desk, &reading.session.reference()).await
}

fn thorough(options: &[(&str, &str)]) -> (String, Vec<(String, String)>) {
    let options = options
        .iter()
        .map(|(id, choice)| ((*id).to_owned(), (*choice).to_owned()))
        .collect();
    ("thorough".to_owned(), options)
}

fn set(phone: &Phone, option: &str, choice: &str) -> Result<(), ActError> {
    phone
        .window
        .choose_model_option(option.to_owned(), choice.to_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acp_model_chosen_below_unrestricted_begins_and_names_no_mode() {
    let desk = ServingServer::start_hosting_an_acp_provider("thin-choose-mode-model").await;
    let (phone, _holder) = choosing_modes_on(&desk).await;
    limited(&desk, &phone).await;
    choose_model(&phone, "Thorough").await;
    assert_eq!(
        begun_on(&desk, &phone, "Tidy the build").await,
        thorough(&[("effort", "low")])
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mode_chosen_before_the_phones_limit_fell_is_left_out_of_what_is_begun() {
    let desk = ServingServer::start_hosting_an_acp_provider("thin-choose-mode-chosen").await;
    let (phone, _holder) = choosing_modes_on(&desk).await;
    choose_model(&phone, "Thorough").await;
    set(&phone, "mode", "yolo").expect("set");
    let landing = phone
        .landing_until(|landing| tiles(landing).len() == 2)
        .await;
    assert_eq!(tiles(&landing)[1].1, "Gemini CLI · low · yolo");

    let landing = limited(&desk, &phone).await;
    assert_eq!(
        tiles(&landing)[1],
        ("Thorough".to_owned(), "Gemini CLI · low".to_owned(), true),
        "still chosen, and claiming no mode"
    );
    assert_eq!(
        begun_on(&desk, &phone, "Tidy the build").await,
        thorough(&[("effort", "low")])
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_combination_kept_with_a_mode_stands_and_begins_without_it_below_unrestricted() {
    let desk = ServingServer::start_hosting_an_acp_provider("thin-choose-mode-kept").await;
    let (phone, _holder) = choosing_modes_on(&desk).await;
    choose_model(&phone, "Thorough").await;
    set(&phone, "effort", "high").expect("set");
    set(&phone, "mode", "yolo").expect("set");
    assert_eq!(
        begun_on(&desk, &phone, "Map the workspace").await,
        thorough(&[("effort", "high"), ("mode", "yolo")]),
        "held to nothing, it runs in the mode chosen"
    );

    limited(&desk, &phone).await;
    let landing = phone
        .landing_until(|landing| tiles(landing).iter().any(|tile| tile.0 == "Thorough"))
        .await;
    let kept = landing
        .models
        .expect("a selector")
        .tiles
        .into_iter()
        .find(|tile| tile.name == "Thorough")
        .expect("kept");
    assert!(!kept.detail.contains("yolo"), "{}", kept.detail);
    phone.window.choose_model_tile(kept.id).expect("chosen");
    assert_eq!(
        begun_on(&desk, &phone, "Tidy the build").await,
        thorough(&[("effort", "high")])
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_servers_own_agent_at_another_effort_names_none_of_its_mode_below_unrestricted() {
    let desk = ServingServer::start_hosting_an_acp_provider("thin-choose-mode-own").await;
    let (phone, _holder) = choosing_modes_on(&desk).await;
    choose_model(&phone, "Thorough").await;
    set(&phone, "mode", "yolo").expect("set");
    let reading = phone.begin("Map the workspace");
    begun(&reading).await;
    // Its own from now on, mode and all, which the phone gets without it.
    desk.begin_as_session_does(session_id(&reading.session.reference()))
        .await;
    limited(&desk, &phone).await;
    let phone = phone.relaunched();
    let landing = phone
        .landing_until(|landing| {
            // Launched again, it may have yet to hear the limit afresh.
            landing.tag.is_some() && tiles(landing).iter().any(|tile| tile.0 == "Thorough")
        })
        .await;
    assert_eq!(
        tiles(&landing),
        [(
            "Thorough".to_owned(),
            "Gemini CLI · low · default".to_owned(),
            true
        )],
        "the Server's own, and the same one kept, without the mode of either"
    );
    set(&phone, "effort", "high").expect("set");
    assert_eq!(
        begun_on(&desk, &phone, "Tidy the build").await,
        thorough(&[("effort", "high")])
    );

    desk.shutdown().await;
    phone.shutdown();
}

/// The row of the Model Option `id` at the foot of the Landing's sheet.
fn option_row(landing: &Landing, id: &str) -> Option<ModelOptionRow> {
    let options = &landing.models.as_ref()?.sheet.options;
    options.iter().find(|option| option.id == id).cloned()
}

const UNRESTRICTED: &str = "Requires unrestricted access on the server";

#[tokio::test(flavor = "multi_thread")]
async fn a_mode_stands_disabled_saying_why_while_the_phone_is_limited_and_is_chosen_again_after() {
    let desk = ServingServer::start_hosting_an_acp_provider("thin-choose-mode-row").await;
    let (phone, _holder) = choosing_modes_on(&desk).await;
    choose_model(&phone, "Thorough").await;
    set(&phone, "mode", "yolo").expect("set");
    let landing = phone
        .landing_until(|landing| tiles(landing).len() == 2)
        .await;
    let mode = option_row(&landing, "mode").expect("at the sheet's foot");
    assert_eq!(mode.why_not_allowed, None);

    // Narrowed while the sheet is up.
    let landing = limited(&desk, &phone).await;
    let mode = option_row(&landing, "mode").expect("shown all the same");
    assert_eq!(mode.why_not_allowed.as_deref(), Some(UNRESTRICTED));
    let ModelOptionControl::Select { choices, chosen } = mode.control else {
        panic!("a menu");
    };
    assert_eq!(chosen, "ask", "at its own, as it is left to its Provider");
    assert!(choices.iter().all(|choice| !choice.available));
    let effort = option_row(&landing, "effort").expect("beside it");
    assert_eq!(effort.why_not_allowed, None);
    assert_eq!(
        set(&phone, "mode", "ask"),
        Err(ActError::Forbidden {
            message: UNRESTRICTED.to_owned()
        })
    );
    phone
        .window
        .choose_model_option("effort".to_owned(), "low".to_owned())
        .expect("as ever");

    // Widened again, it is chosen as any option is.
    desk.grant(&phone.fingerprint(), PeerGrantPreset::Full.grant())
        .await;
    phone
        .landing_until(|landing| {
            option_row(landing, "mode").is_some_and(|mode| mode.why_not_allowed.is_none())
        })
        .await;
    set(&phone, "mode", "yolo").expect("set");
    assert_eq!(
        begun_on(&desk, &phone, "Tidy the build").await,
        thorough(&[("effort", "low"), ("mode", "yolo")])
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mode_chosen_before_the_limit_fell_is_left_out_as_the_beginning_is_tried_again() {
    let desk = ServingServer::start_hosting_an_acp_provider("thin-choose-mode-again").await;
    let phone = Phone::new();
    let (_holder, main) = refused_preparation(&desk, &phone).await;
    choose_model(&phone, "Thorough").await;
    set(&phone, "mode", "yolo").expect("set");
    let reading = phone.begin_in_new_worktree("Tidy the build");
    reading
        .conversation_until(|items| refused(items).is_some())
        .await;

    limited(&desk, &phone).await;
    desk.refuse_skills(false);
    reading.session.try_again().await.expect("asked again");
    begun(&reading).await;
    assert_eq!(
        runs_on(&desk, &reading.session.reference()).await,
        thorough(&[("effort", "low")])
    );
    assert_eq!(linked_worktrees(&main), 1);

    // Kept as it ran, so nothing of the mode is there once it is allowed.
    phone
        .landing_until(|landing| tiles(landing).iter().any(|tile| tile.0 == "Thorough"))
        .await;
    desk.grant(&phone.fingerprint(), PeerGrantPreset::Full.grant())
        .await;
    let landing = phone.landing_until(|landing| landing.tag.is_none()).await;
    assert!(
        tiles(&landing).iter().all(|tile| !tile.1.contains("yolo")),
        "{:?}",
        tiles(&landing)
    );

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn no_selector_stands_where_no_session_may_begin_and_what_was_chosen_is_there_after() {
    let desk = ServingServer::start_offering_a_model("thin-choose-withheld").await;
    let (phone, _holder, _) = choosing_on(&desk).await;
    choose_model(&phone, "Thorough").await;
    phone
        .landing_until(|landing| tiles(landing).len() == 2)
        .await;

    desk.hold(&[PeerCapability::SessionsRead]).await;
    let landing = phone
        .landing_until(|landing| landing.withheld.is_some())
        .await;
    assert_eq!(landing.models, None, "there is nothing to choose for");
    assert!(!landing.can_send);
    assert_eq!(landing.agent.as_deref(), Some("none · Scripted"));
    assert!(
        matches!(set(&phone, "effort", "high"), Err(ActError::Gone { .. })),
        "nor by an act its sheet was still up for"
    );

    desk.hold(&PeerCapability::ALL).await;
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    assert!(landing.can_send);
    assert_eq!(
        tiles(&landing)[1],
        ("Thorough".to_owned(), "none · low".to_owned(), true)
    );

    desk.shutdown().await;
    phone.shutdown();
}

/// What the row a beginning stands refused as says, and whether trying again
/// is offered, once it stands so.
async fn stands_refused(reading: &support::Reading) -> (String, bool) {
    let stood = reading
        .conversation_until(|items| refused(items).is_some())
        .await;
    stood
        .items
        .into_iter()
        .find_map(|item| match item.kind {
            ItemKind::Refused {
                words, try_again, ..
            } => Some((words, try_again.is_some())),
            _ => None,
        })
        .expect("refused")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_chosen_for_a_beginning_its_server_does_not_allow_is_not_kept() {
    // Its Provider's postures are none a limit can be told by, so it begins
    // nothing for a phone held to one, whichever Model is chosen.
    let desk = ServingServer::start_offering_a_model("thin-choose-forbidden").await;
    let (phone, _holder, _) = choosing_on(&desk).await;
    limited(&desk, &phone).await;
    choose_model(&phone, "Thorough").await;
    let reading = phone.begin("Tidy the build");
    let (words, try_again) = stands_refused(&reading).await;
    assert!(words.starts_with("Could not create session: "), "{words}");
    assert!(!try_again, "asking again would change nothing");
    let own = [("Scripted".to_owned(), "none · default".to_owned(), true)];
    let landing = phone.landing_until(|_| true).await;
    assert_eq!(tiles(&landing), own);

    desk.shutdown().await;
    phone.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worktree_no_longer_allowed_for_the_agent_chosen_is_refused_in_the_words_shared() {
    let desk = ServingServer::start_offering_a_model("thin-choose-forbidden-worktree").await;
    let phone = Phone::new();
    let (_holder, _) = refused_preparation(&desk, &phone).await;
    choose_model(&phone, "Thorough").await;
    let reading = phone.begin_in_new_worktree("Tidy the build");
    let (_, try_again) = stands_refused(&reading).await;
    assert!(try_again);

    desk.hold(&[PeerCapability::SessionsRead]).await;
    let landing = phone
        .landing_until(|landing| landing.withheld.is_some())
        .await;
    let why = landing.withheld.expect("why");
    reading.session.try_again().await.expect("asked again");
    let forbidden = format!("Could not create session: {why}");
    reading
        .conversation_until(|items| refused(items).as_ref() == Some(&forbidden))
        .await;
    assert_eq!(stands_refused(&reading).await, (forbidden, false));

    // Nothing was begun with it, so it is none of those kept.
    desk.hold(&PeerCapability::ALL).await;
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    assert_eq!(tiles(&landing).len(), 1, "{:?}", tiles(&landing));

    desk.shutdown().await;
    phone.shutdown();
}

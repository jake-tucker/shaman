//! Where a Landing stands, over real Serving Servers in process (ADR-0129): a
//! Remote chosen on it finds a Workspace there by itself, one of the
//! Repository it leaves before the last chosen there before the one worked in
//! last; one out of reach may be chosen and is waited for; one the phone and
//! it can no longer work together across is asked again before it is moved to;
//! what is found or answered late moves nothing chosen since; and what was
//! chosen, the Agent with it, is remembered for the windows made after.

use std::path::{Path, PathBuf};

use shaman::{
    protocol::{PROTOCOL_FLOOR, Way},
    server::PairingProtocol,
};
use shaman_thin_client::{
    ActError, BeginsIn, Landing, LandingOrigin, LandingRemote, PairingOutcome, UnreachableHint,
};

use crate::support::{self, Gate, Phone, ServingServer};

/// A side too old for this build to work with.
const OLDER: PairingProtocol = PairingProtocol {
    version: PROTOCOL_FLOOR - 1,
    floor: PROTOCOL_FLOOR - 1,
};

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

async fn pair(phone: &Phone, server: &ServingServer, name: &str) {
    pair_by(phone, server, Way::Direct(server.serving_address()), name).await;
}

fn workspace(holder: &tempfile::TempDir, name: &str) -> PathBuf {
    let path = holder.path().join(name);
    std::fs::create_dir_all(&path).expect("make the Workspace");
    path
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

/// Begins a Session in `workspace` and waits for its Turn to have ended, so
/// what is begun after is what is worked in last.
async fn worked(server: &ServingServer, workspace: &Path, text: &str) {
    let session = server.begin(workspace, text).await;
    tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        while server.read(session).await.working_since().is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("its Turn ends in time");
}

/// A Repository named `name` in `holder`, cloned from `address`.
fn clone_of(holder: &tempfile::TempDir, name: &str, address: &str) -> PathBuf {
    let path = workspace(holder, name);
    git(&path, &["init", "-b", "main"]);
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
    git(&path, &["remote", "add", "origin", address]);
    path
}

fn stands(remote: &str, workspace: Option<&str>) -> LandingOrigin {
    LandingOrigin::Remote {
        name: remote.to_owned(),
        begins_in: BeginsIn::remote(remote, workspace),
    }
}

/// The Landing's Remotes, in the order it lists them.
fn offered(landing: &Landing) -> &[LandingRemote] {
    landing
        .remotes
        .as_ref()
        .map_or(&[], |offered| &offered.remotes)
}

/// The reference of the Remote `name`, as its key's fingerprint.
async fn reference(phone: &Phone, name: &str) -> String {
    phone
        .servers()
        .await
        .remotes
        .into_iter()
        .find(|row| row.name == name)
        .expect("the Remote is held")
        .remote
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_chosen_finds_the_repository_left_then_the_last_chosen_then_the_one_worked_in_last()
 {
    let desk = ServingServer::start("thin-landing-find-desk").await;
    let lab = ServingServer::start("thin-landing-find-lab").await;
    let attic = ServingServer::start("thin-landing-find-attic").await;
    let desk_holder = tempfile::tempdir().expect("make the desk's directory");
    let lab_holder = tempfile::tempdir().expect("make the lab's directory");
    // The same Repository, cloned by another address and under another name.
    let shaman = clone_of(&desk_holder, "shaman", "git@example.com:shaman/shaman.git");
    let copy = clone_of(&lab_holder, "copy", "https://example.com/shaman/shaman");
    desk.begin(&shaman, "Map the workspace").await;
    desk.begin(&workspace(&desk_holder, "dotfiles"), "Tidy zsh")
        .await;
    worked(&lab, &copy, "Map it there").await;
    worked(&lab, &workspace(&lab_holder, "notes"), "Sort the notes").await;
    lab.begin(&workspace(&lab_holder, "latest"), "Write the latest")
        .await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    pair(&phone, &attic, "attic").await;

    // Nothing chosen on the lab, and nothing of the Repository left there:
    // the one worked in last.
    phone.choose_workspace("desk", "dotfiles").await;
    phone.choose_remote("lab").await.expect("chosen");
    phone
        .landing_origin_until(|shown| *shown == stands("lab", Some("latest")))
        .await;

    // Last chosen there, before the one worked in last.
    phone.choose_workspace("lab", "notes").await;
    phone.choose_workspace("desk", "dotfiles").await;
    phone.choose_remote("lab").await.expect("chosen");
    phone
        .landing_origin_until(|shown| *shown == stands("lab", Some("notes")))
        .await;

    // Of the Repository it leaves, before the one last chosen there.
    phone.choose_workspace("desk", "shaman").await;
    phone.choose_remote("lab").await.expect("chosen");
    phone
        .landing_origin_until(|shown| *shown == stands("lab", Some("copy")))
        .await;

    // Where there is none, it asks for one, and nothing is begun.
    phone.choose_remote("attic").await.expect("chosen");
    let landing = phone
        .landing_until(|landing| landing.finding.is_none() && landing.workspace.is_none())
        .await;
    assert!(landing.asks.is_some() && !landing.can_send, "{landing:?}");
    assert_eq!(phone.landing_origin().await, stands("attic", None));

    // Moved on from there, it still leaves the Repository it stood in.
    phone.choose_workspace("lab", "notes").await;
    phone.choose_workspace("desk", "shaman").await;
    phone.choose_remote("attic").await.expect("chosen");
    phone
        .landing_until(|landing| landing.finding.is_none() && landing.workspace.is_none())
        .await;
    phone.choose_remote("lab").await.expect("chosen");
    phone
        .landing_origin_until(|shown| *shown == stands("lab", Some("copy")))
        .await;

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
    attic.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_out_of_reach_may_be_chosen_and_nothing_found_there_late_moves_a_later_choice() {
    let desk = ServingServer::start("thin-landing-reach-desk").await;
    let lab = ServingServer::start("thin-landing-reach-lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    lab.begin(&workspace(&holder, "notes"), "Sort the notes")
        .await;
    let gate = Gate::open(lab.serving_address()).await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair_by(&phone, &lab, Way::Direct(gate.address()), "lab").await;
    phone.choose_workspace("desk", "shaman").await;
    let draft = phone.landing_until(|_| true).await.draft;
    phone
        .window
        .set_draft(draft.clone(), "Tidy the build".to_owned(), 0);

    gate.shut_now();
    let landing = phone
        .landing_until(|landing| {
            offered(landing)
                .iter()
                .any(|remote| remote.name == "lab" && remote.tag.as_deref() == Some("Unreachable"))
        })
        .await;
    assert_eq!(
        offered(&landing)
            .iter()
            .map(|remote| (remote.name.as_str(), remote.chosen))
            .collect::<Vec<_>>(),
        [("desk", true), ("lab", false)],
        "in the order the servers are listed"
    );

    phone.choose_remote("lab").await.expect("chosen");
    assert_eq!(phone.landing_origin().await, stands("lab", None));
    let landing = phone
        .landing_until(|landing| landing.unreachable.is_some())
        .await;
    assert!(!landing.can_send);
    let Err(ActError::Invalid { .. }) = phone
        .window
        .begin_session("Tidy the build".to_owned(), false)
    else {
        panic!("began from where nothing is settled");
    };
    assert_eq!(
        phone.window.draft(draft.clone()).text,
        "Tidy the build",
        "what is written stays"
    );

    // As it comes back, a Workspace is found there.
    let lab_key = reference(&phone, "lab").await;
    gate.open_now();
    phone.core.came_to_front();
    phone
        .landing_origin_until(|shown| *shown == stands("lab", Some("notes")))
        .await;

    // Left again before it could be, nothing found moves the choice since.
    phone.choose_workspace("desk", "shaman").await;
    gate.shut_now();
    phone
        .landing_until(|landing| {
            offered(landing)
                .iter()
                .any(|remote| remote.name == "lab" && remote.tag.is_some())
        })
        .await;
    phone.choose_remote("lab").await.expect("chosen");
    phone.choose_workspace("desk", "shaman").await;
    gate.open_now();
    phone
        .core
        .try_again(lab_key)
        .await
        .expect("it answers again");
    phone
        .landing_until(|landing| {
            offered(landing)
                .iter()
                .any(|remote| remote.name == "lab" && remote.tag.is_none())
        })
        .await;
    assert_eq!(phone.landing_origin().await, stands("desk", Some("shaman")));

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_too_old_is_asked_again_as_it_is_chosen_and_moved_to_only_where_it_answers() {
    let desk = ServingServer::start("thin-landing-old-desk").await;
    let lab = ServingServer::start("thin-landing-old-lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    lab.begin(&workspace(&holder, "notes"), "Sort the notes")
        .await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    phone.choose_workspace("desk", "shaman").await;
    let lab_key = reference(&phone, "lab").await;
    let (_landing, mut heard) = phone.hear_landing();

    let lab = lab.restarted_speaking(OLDER).await;
    phone
        .listing_until(|listing| {
            listing
                .unreachable
                .iter()
                .any(|row| row.sheet.hint == UnreachableHint::UpdateServer)
        })
        .await;
    let refused = phone.window.choose_remote(lab_key.clone()).await;
    let Err(ActError::Refused { message }) = refused else {
        panic!("refused as too old: {refused:?}");
    };
    assert_eq!(
        message,
        "lab runs a Shaman too old to work with this app: update Shaman there, and the pairing \
         works again",
        "named, the list it was chosen from having closed"
    );
    assert_eq!(phone.landing_origin().await, stands("desk", Some("shaman")));

    // Updated since the phone last heard of it, it is moved to there and then.
    let lab = lab.restarted_speaking(PairingProtocol::CURRENT).await;
    phone.window.choose_remote(lab_key).await.expect("chosen");
    phone
        .landing_origin_until(|shown| *shown == stands("lab", Some("notes")))
        .await;
    let settled = tokio::time::timeout(
        support::PROGRESS_DEADLINE,
        heard.wait_for(|landing| landing.as_ref().is_some_and(|landing| landing.can_send)),
    )
    .await
    .expect("it settles in time")
    .expect("heard")
    .clone();
    assert!(
        offered(&settled.expect("shown"))
            .iter()
            .any(|remote| remote.name == "lab" && remote.chosen)
    );

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_remote_the_workspace_on_each_and_the_agent_chosen_are_remembered_for_the_next_window()
{
    let desk = ServingServer::start_offering_a_model("thin-landing-kept-desk").await;
    let lab = ServingServer::start_offering_a_model("thin-landing-kept-lab").await;
    let attic = ServingServer::start("thin-landing-kept-attic").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    desk.begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    desk.begin(&workspace(&holder, "dotfiles"), "Tidy zsh")
        .await;
    lab.begin(&workspace(&holder, "notes"), "Sort the notes")
        .await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    pair(&phone, &attic, "attic").await;
    let other = phone.another_window();
    phone.choose_workspace("desk", "shaman").await;

    let chosen = |landing: &Landing| {
        landing
            .models
            .as_ref()
            .and_then(|models| models.tiles.iter().find(|tile| tile.chosen))
            .map(|tile| tile.name.clone())
    };
    let landing = phone
        .landing_until(|landing| landing.models.is_some())
        .await;
    let thorough = landing.models.expect("a selector").sheet.providers[0]
        .models
        .iter()
        .find(|model| model.name == "Thorough")
        .expect("listed")
        .id
        .clone();
    phone.window.choose_model(thorough).expect("chosen");
    phone.choose_workspace("lab", "notes").await;
    let landing = phone
        .landing_until(|landing| chosen(landing).as_deref() == Some("Thorough"))
        .await;
    assert_eq!(landing.place, "notes", "one Agent for every Remote");

    // A window open already is moved by neither, and one made now is.
    assert!(
        matches!(other.landing_origin().await, LandingOrigin::Remote { name, .. } if name == "desk"),
        "left where it stood"
    );
    let next = phone.another_window();
    next.landing_origin_until(|shown| *shown == stands("lab", Some("notes")))
        .await;

    // Where the Remote offers no such Agent, its Server's own stands, and what
    // is remembered stays.
    phone.choose_remote("attic").await.expect("chosen");
    phone.landing_until(|landing| landing.agent.is_some()).await;
    let phone = phone.relaunched();
    assert_eq!(phone.landing_origin().await, stands("attic", None));
    phone.choose_remote("desk").await.expect("chosen");
    phone
        .landing_origin_until(|shown| *shown == stands("desk", Some("shaman")))
        .await;
    phone
        .landing_until(|landing| chosen(landing).as_deref() == Some("Thorough"))
        .await;

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
    attic.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_remembered_that_is_gone_is_passed_over_for_a_window_made_after() {
    let desk = ServingServer::start("thin-landing-gone-desk").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let gone = workspace(&holder, "gone");
    worked(&desk, &gone, "Map what goes").await;
    worked(&desk, &workspace(&holder, "notes"), "Sort the notes").await;
    let phone = Phone::new();
    pair(&phone, &desk, "desk").await;
    phone.choose_workspace("desk", "gone").await;
    assert_eq!(phone.landing_origin().await, stands("desk", Some("gone")));

    std::fs::remove_dir_all(&gone).expect("it goes");
    let next = phone.another_window();
    next.landing_origin_until(|shown| *shown == stands("desk", Some("notes")))
        .await;
    let phone = phone.relaunched();
    phone
        .landing_origin_until(|shown| *shown == stands("desk", Some("notes")))
        .await;

    phone.shutdown();
    desk.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_cold_start_a_remote_out_of_reach_is_left_for_the_clone_of_its_repository() {
    let desk = ServingServer::start("thin-landing-cold-desk").await;
    let lab = ServingServer::start("thin-landing-cold-lab").await;
    let desk_holder = tempfile::tempdir().expect("make the desk's directory");
    let lab_holder = tempfile::tempdir().expect("make the lab's directory");
    let shaman = clone_of(
        &desk_holder,
        "shaman",
        "https://someone:secret@example.com/shaman/shaman.git",
    );
    let copy = clone_of(&lab_holder, "copy", "git@example.com:shaman/shaman.git");
    desk.begin(&shaman, "Map the workspace").await;
    worked(&lab, &copy, "Map it there").await;
    lab.begin(&workspace(&lab_holder, "latest"), "Write the latest")
        .await;
    let gate = Gate::open(desk.serving_address()).await;
    let phone = Phone::new();
    pair_by(&phone, &desk, Way::Direct(gate.address()), "desk").await;
    pair(&phone, &lab, "lab").await;
    phone.choose_workspace("desk", "shaman").await;
    let kept = phone.window.kept_landing().expect("stands somewhere");
    assert!(!kept.contains("secret"), "{kept}");

    // Launched again with the desk quiet, a window handed back its Landing and
    // one begun where one was last chosen each leave the desk's Repository.
    gate.shut_now();
    let phone = phone.relaunched_before_a_window();
    for window in [phone.window_kept(&kept), phone.another_window()] {
        window
            .landing_until(|landing| landing.unreachable.is_some())
            .await;
        window.choose_remote("lab").await.expect("chosen");
        window
            .landing_origin_until(|shown| *shown == stands("lab", Some("copy")))
            .await;
        window.choose_remote("desk").await.expect("chosen");
    }

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
}

/// What a window says as its Landing leaves the lab, too old to work with,
/// for the desk.
const LEFT_FOR_THE_DESK: &str = "lab runs a Shaman too old to work with this app: update Shaman \
                                 there. New sessions begin in desk";

#[tokio::test(flavor = "multi_thread")]
async fn a_landing_leaves_a_remote_too_old_for_the_one_chosen_before_and_the_next_returns_once_updated()
 {
    let attic = ServingServer::start("thin-landing-leaves-attic").await;
    let desk = ServingServer::start("thin-landing-leaves-desk").await;
    let lab = ServingServer::start("thin-landing-leaves-lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let mapped = desk
        .begin(&workspace(&holder, "shaman"), "Map the workspace")
        .await;
    lab.begin(&workspace(&holder, "notes"), "Sort the notes")
        .await;
    let phone = Phone::new();
    pair(&phone, &attic, "attic").await;
    pair(&phone, &desk, "desk").await;
    pair(&phone, &lab, "lab").await;
    phone.choose_workspace("lab", "notes").await;
    let draft = phone.landing_until(|_| true).await.draft;
    phone
        .window
        .set_draft(draft.clone(), "Tidy the build".to_owned(), 0);
    // Another window stands at the attic, a Session of the desk open in it.
    let other = phone.another_window();
    other.choose_remote("attic").await.expect("chosen");
    let desk_key = reference(&phone, "desk").await;
    let reading = other.open(&format!("{desk_key}/{mapped}"));
    let frame = reading.frame_until(|frame| frame.composer.is_some()).await;
    // The lab is the one last chosen, after the desk.
    phone.choose_workspace("desk", "shaman").await;
    phone.choose_workspace("lab", "notes").await;

    let lab = lab.restarted_speaking(OLDER).await;
    phone
        .landing_origin_until(|shown| *shown == stands("desk", Some("shaman")))
        .await;
    let said = phone.notice_until(Option::is_some).await.expect("said");
    assert_eq!(said.words, LEFT_FOR_THE_DESK);
    phone.window.notice_seen(said.id);
    assert_eq!(phone.notice_until(|_| true).await, None, "said once");
    assert_eq!(
        phone.window.draft(draft).text,
        "Tidy the build",
        "what is written goes with it"
    );
    assert_eq!(other.landing_origin().await, stands("attic", None));
    assert_eq!(
        other.notice_until(|_| true).await,
        None,
        "no move of its own"
    );
    assert_eq!(
        reading.frame_until(|_| true).await.place,
        frame.place,
        "an open session is undisturbed"
    );
    drop((reading, other));

    // It is no choice: a window made now, and one after a cold start, begins
    // at the lab, and leaves it as this one did.
    let next = phone.another_window();
    next.landing_origin_until(|shown| *shown == stands("desk", Some("shaman")))
        .await;
    let said = next.notice_until(Option::is_some).await.expect("said");
    assert_eq!(said.words, LEFT_FOR_THE_DESK);
    drop(next);
    let phone = phone.relaunched();
    phone
        .landing_origin_until(|shown| *shown == stands("desk", Some("shaman")))
        .await;
    let said = phone.notice_until(Option::is_some).await.expect("said");
    assert_eq!(said.words, LEFT_FOR_THE_DESK);

    // Updated, it moves no Landing back, and the next window stands there.
    let lab = lab.restarted_speaking(PairingProtocol::CURRENT).await;
    phone.core.came_to_front();
    phone
        .landing_until(|landing| {
            offered(landing)
                .iter()
                .any(|remote| remote.name == "lab" && remote.tag.is_none())
        })
        .await;
    assert_eq!(phone.landing_origin().await, stands("desk", Some("shaman")));
    phone
        .another_window()
        .landing_origin_until(|shown| *shown == stands("lab", Some("notes")))
        .await;

    phone.shutdown();
    attic.shutdown().await;
    desk.shutdown().await;
    lab.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landing_leaves_a_remote_too_old_for_any_other_that_can_be_spoken_with_and_stays_where_none_can()
 {
    let desk = ServingServer::start("thin-landing-stays-desk").await;
    let lab = ServingServer::start("thin-landing-stays-lab").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    lab.begin(&workspace(&holder, "notes"), "Sort the notes")
        .await;
    let phone = Phone::new();
    pair(&phone, &lab, "lab").await;
    pair(&phone, &desk, "desk").await;
    phone.choose_workspace("lab", "notes").await;

    let desk = desk.restarted_speaking(OLDER).await;
    let too_old = |name: &'static str| {
        move |landing: &Landing| {
            offered(landing).iter().any(|remote| {
                remote.name == name && remote.tag.as_deref() == Some("Update Shaman there")
            })
        }
    };
    phone
        .listing_until(|listing| {
            listing
                .unreachable
                .iter()
                .any(|row| row.sheet.hint == UnreachableHint::UpdateServer)
        })
        .await;
    let lab = lab.restarted_speaking(OLDER).await;
    let landing = phone
        .landing_until(|landing| too_old("lab")(landing) && too_old("desk")(landing))
        .await;
    assert_eq!(
        landing.unreachable.as_deref(),
        Some(
            "lab runs a Shaman too old to work with this app: update Shaman there. Nothing \
             begins there until then."
        )
    );
    assert_eq!(phone.landing_origin().await, stands("lab", Some("notes")));
    assert_eq!(phone.notice_until(|_| true).await, None);

    // The desk was never chosen, and can be spoken with again.
    let desk = desk.restarted_speaking(PairingProtocol::CURRENT).await;
    phone.core.came_to_front();
    phone
        .landing_origin_until(|shown| *shown == stands("desk", None))
        .await;
    let said = phone.notice_until(Option::is_some).await.expect("said");
    assert_eq!(said.words, LEFT_FOR_THE_DESK);

    phone.shutdown();
    desk.shutdown().await;
    lab.shutdown().await;
}

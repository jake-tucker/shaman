//! The Landing on a Remote end to end: the TUI's own run loop over a Server in
//! process paired with another, driven by the keys a reader presses and read
//! by the frames it draws.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyModifiers};
use shaman::{
    protocol::{
        AgentSelection, LandingChoice, LandingMachine, LandingWorkspace, ModelId, Origin,
        PROTOCOL_FLOOR, RemoteStatus, Workspace,
    },
    server::{PairingProtocol, ServerTimings},
};
use shaman_client_model::client::{AgentInView, ClientModel};
use shaman_tui::{Application, HeadlessRun, TerminalFacts};

use crate::{
    support::{
        deadlines::PROGRESS_DEADLINE,
        paired_servers::{PairedServers, REMOTE},
    },
    tui_served::issues::{Reader, opus},
};

/// A side too old for this build to work with.
const OLDER: PairingProtocol = PairingProtocol {
    version: PROTOCOL_FLOOR - 1,
    floor: PROTOCOL_FLOOR - 1,
};

fn timings() -> ServerTimings {
    ServerTimings {
        sse_keepalive_interval: Duration::from_millis(50),
        ..ServerTimings::default()
    }
    .with_errand_timeout(Duration::from_millis(50))
}

/// A reader on the Landing of `paired`'s Peer, Onboarding behind them.
async fn on_the_landing(paired: &PairedServers) -> Reader {
    on_the_landing_with(paired, opus()).await
}

/// The same, `chosen` the Agent they last chose.
async fn on_the_landing_with(paired: &PairedServers, chosen: AgentSelection) -> Reader {
    let client = paired.peer.client().await;
    client
        .remember_landing_choice(&LandingChoice::AgentSelection(chosen))
        .await
        .expect("choose the agent");
    // Where the remote comes to be begun on.
    let remotes = client.list_remotes().await.expect("list the remotes");
    let [remote] = remotes.as_slice() else {
        panic!("one remote is paired with: {remotes:?}");
    };
    let there = Workspace::directory(
        shaman::paths::canonical(paired.serving.workspace()).expect("read the workspace"),
    );
    client
        .remember_landing_choice(&LandingChoice::Workspace(LandingWorkspace {
            machine: LandingMachine::Remote {
                fingerprint: remote.fingerprint.clone(),
            },
            workspace_id: there.id,
            path: there.path,
        }))
        .await
        .expect("remember a workspace of the remote's");
    // One attached as it is chosen is told nothing of it.
    let client = paired.peer.client().await;
    let application = Application::new(paired.peer.workspace(), TerminalFacts::default());
    let mut reader = Reader(HeadlessRun::new(application, client));
    reader.sees(&["Onboarding"]).await;
    reader.press(KeyCode::Esc, KeyModifiers::NONE);
    reader.sees(&["Connected", "This machine"]).await;
    // A list open as the attach is still being told closes with it.
    comes_to(&mut reader, "everything is told", |model| {
        model.access_reading().ready
    })
    .await;
    reader
}

/// Opens `/connect` and puts its selection on the Remote.
async fn list_the_machines(reader: &mut Reader) {
    reader.write("/connect");
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    reader.sees(&["This machine [current]", REMOTE]).await;
    reader.press(KeyCode::Down, KeyModifiers::NONE);
}

fn on_the_remote(model: &ClientModel) -> bool {
    *model.landing_origin() == Origin::Remote(REMOTE.to_owned())
}

/// Waits until `holds` of what the TUI knows.
async fn comes_to(reader: &mut Reader, what: &str, holds: impl Fn(&ClientModel) -> bool) {
    tokio::time::timeout(
        PROGRESS_DEADLINE,
        reader
            .0
            .until(|application| holds(application.client_model()).then_some(())),
    )
    .await
    .unwrap_or_else(|_| panic!("never comes to pass: {what}"))
    .expect("the run goes on");
}

/// Whether the Remote has said where the Landing stands on it.
fn stands_there(model: &ClientModel) -> bool {
    on_the_remote(model)
        && !model.landing_is_being_found()
        && model.landing().source_directory().is_absolute()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_lost_as_it_is_chosen_is_asked_where_it_would_begin_as_it_answers_again() {
    let mut paired = PairedServers::start("tui-landing-lost", timings()).await;
    let mut reader = on_the_landing(&paired).await;
    list_the_machines(&mut reader).await;

    // Nothing here has heard of the loss as it is chosen, so it is asked where
    // it would begin, which fails with the connection.
    paired.serving.route_mut().set_online(false).await;
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    assert!(on_the_remote(reader.0.application().client_model()));
    comes_to(&mut reader, "the remote is out of reach", |model| {
        model.connection().is_unreachable(model.landing_origin())
    })
    .await;
    assert!(!stands_there(reader.0.application().client_model()));

    paired.serving.route_mut().set_online(true).await;
    comes_to(&mut reader, "it says where it would begin", stands_there).await;
    drop(reader);
    paired.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_chosen_while_out_of_reach_is_asked_where_it_would_begin_as_it_answers() {
    let mut paired = PairedServers::start("tui-landing-away", timings()).await;
    let mut reader = on_the_landing(&paired).await;
    paired.serving.route_mut().set_online(false).await;
    comes_to(&mut reader, "the remote is out of reach", |model| {
        model
            .connection()
            .is_unreachable(&Origin::Remote(REMOTE.to_owned()))
    })
    .await;
    list_the_machines(&mut reader).await;
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    reader.sees(&[&format!("On {REMOTE}")]).await;
    assert!(!stands_there(reader.0.application().client_model()));

    paired.serving.route_mut().set_online(true).await;
    comes_to(&mut reader, "it says where it would begin", stands_there).await;
    // A prompt sent before the models are told of is held for the reader to
    // send again.
    comes_to(&mut reader, "it says which agent it begins with", |model| {
        matches!(model.agent_in_view(), AgentInView::Selected(_))
    })
    .await;

    // And a prompt begins there, in the directory it answered with.
    reader.write("Steady the menu");
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    drop(
        reader
            .waiting_on(paired.serving.provider.next_start())
            .await,
    );
    drop(reader);
    paired.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_too_old_is_asked_again_as_it_is_chosen_and_begun_on_once_updated() {
    let mut paired = PairedServers::start("tui-landing-behind", timings()).await;
    paired.serving = paired.serving.restart_speaking(OLDER).await;
    let mut reader = on_the_landing(&paired).await;
    comes_to(&mut reader, "the remote is found too old", |model| {
        model
            .remotes()
            .named(REMOTE)
            .is_some_and(|remote| remote.status == RemoteStatus::Behind)
    })
    .await;
    list_the_machines(&mut reader).await;
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    reader.sees(&["Checking…"]).await;
    reader.sees(&["runs an older Shaman", "Begin on"]).await;
    assert!(!on_the_remote(reader.0.application().client_model()));

    // Updated there, which nothing here follows it to hear.
    paired.serving = paired
        .serving
        .restart_speaking(PairingProtocol::CURRENT)
        .await;
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    comes_to(&mut reader, "the landing stands there", stands_there).await;
    drop(reader);
    paired.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_without_the_model_last_chosen_shows_what_it_says_it_gives_itself() {
    let paired = PairedServers::start("tui-landing-agent", timings()).await;
    let theirs = AgentSelection {
        model: ModelId::new("haiku"),
        ..opus()
    };
    let there = paired.serving.client().await;
    there
        .remember_landing_choice(&LandingChoice::AgentSelection(theirs.clone()))
        .await
        .expect("choose the agent there");
    let retired = AgentSelection {
        model: ModelId::new("retired"),
        ..opus()
    };
    let mut reader = on_the_landing_with(&paired, retired).await;
    list_the_machines(&mut reader).await;
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    comes_to(&mut reader, "the remote says what it gives", |model| {
        on_the_remote(model) && model.agent_in_view() == AgentInView::Selected(theirs.clone())
    })
    .await;
    drop(reader);
    paired.shutdown().await;
}

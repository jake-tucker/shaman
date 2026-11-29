//! The runtime against a real Server in process over loopback, driven for a
//! Client that is neither the TUI nor the desktop app: its model lives on a
//! thread of its own, and each event crosses to it and each reply back, as
//! the desktop app's would. What it does is what the desktop app's first
//! cut needs: list Sessions, open one, read it live as a Turn runs, send a
//! Prompt, and stay in it when its Server is replaced.

mod support;

use shaman::provider::ProviderEvent;
use shaman_client_model::transcript::TranscriptUnit;
use shaman_protocol::Activity;
use support::{TestClient, TestServer, say};

/// A directory named for the Session working in it, which the scripted
/// Provider takes as any other.
fn workspace(holder: &tempfile::TempDir) -> std::path::PathBuf {
    let workspace = holder.path().join("scripted");
    std::fs::create_dir_all(&workspace).expect("make the Workspace");
    workspace
}

/// A Client lists the Sessions its Server holds, opens one and reads it live
/// as its Turn streams, then sends it a Prompt the Provider is given.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_lists_opens_and_reads_a_session_live_and_sends_it_a_prompt() {
    let server = TestServer::start("runtime-live").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let workspace = workspace(&holder);
    let session = server.begin(&workspace, "Draw the invite").await;
    let script = server.script_after(0).await;
    let client = TestClient::start(server.connect().await, &workspace);

    client.act(|held| held.list()).await;
    client
        .until("the Session is listed", move |held| {
            held.listing
                .sessions()
                .iter()
                .any(|listed| listed.reference().session_id == session)
                .then_some(())
        })
        .await;

    client.act(move |held| held.open(session)).await;
    client
        .until("the Session opens", move |held| {
            (held.model.open().snapshot().map(|open| open.session.id) == Some(session))
                .then_some(())
        })
        .await;

    say(
        &script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "Looking at the overlay".to_owned(),
            },
        ],
    );
    client
        .until("the streaming Message is read", |held| {
            held.messages()
                .iter()
                .any(|message| message.contains("Looking at the overlay"))
                .then_some(())
        })
        .await;
    say(
        &script,
        [
            ProviderEvent::AgentMessageDelta {
                content: " first.".to_owned(),
            },
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ],
    );
    client
        .until("the Message grows as it streams", |held| {
            held.messages()
                .iter()
                .any(|message| message.contains("Looking at the overlay first."))
                .then_some(())
        })
        .await;

    let landing = workspace.clone();
    client
        .act(move |held| held.submit("Now the short code", &landing))
        .await;
    assert_eq!(
        server.prompts_until(2).await,
        vec![
            "Draw the invite".to_owned(),
            "Now the short code".to_owned()
        ],
        "the Prompt the Client sent reached the Provider"
    );
    client
        .until("the Prompt is admitted and read back", |held| {
            held.messages()
                .iter()
                .any(|message| message == "Now the short code")
                .then_some(())
        })
        .await;

    let taken = client.read(|held| held.taken.clone()).await;
    for kind in ["lifecycle", "listed", "attached", "session", "admitted"] {
        assert!(taken.contains(&kind), "{kind} was taken: {taken:?}");
    }
    let passed_over = client.read(|held| held.passed_over.clone()).await;
    assert!(
        passed_over.is_empty(),
        "nothing of the Session read live was passed over: {passed_over:?}"
    );
    client.stop().await;
}

/// A Client settles the Session it has open and brings it back: settled, it
/// leaves that Session for the Landing, and its listing follows as the
/// Server's Session catalog reports each change.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_settles_a_session_and_unsettles_it() {
    let server = TestServer::start("runtime-settle").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let workspace = workspace(&holder);
    let session = server.begin(&workspace, "Set this aside").await;
    let client = TestClient::start(server.connect().await, &workspace);
    client.act(|held| held.list()).await;
    let settled_at = move |held: &support::Held| {
        held.listing
            .sessions()
            .iter()
            .find(|listed| listed.reference().session_id == session)
            .map(|listed| listed.settled_at())
    };
    client
        .until("the Session is listed", move |held| settled_at(held))
        .await;
    client.act(move |held| held.open(session)).await;
    client
        .until("the Session opens", move |held| {
            (held.model.open().snapshot().map(|open| open.session.id) == Some(session))
                .then_some(())
        })
        .await;
    client.act(move |held| held.settle(session, true)).await;
    client
        .until("the Session is settled", move |held| {
            settled_at(held).flatten()
        })
        .await;
    client
        .until(
            "the Client that settled it leaves it for the Landing",
            |held| held.model.open().route().is_none().then_some(()),
        )
        .await;
    client.act(move |held| held.settle(session, false)).await;
    client
        .until("the Session is active again", move |held| {
            settled_at(held)
                .is_some_and(|at| at.is_none())
                .then_some(())
        })
        .await;
    client.stop().await;
}

/// A Session begun from the Landing is the one the Client opens on, and its
/// stream is read from the Session the Server made.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_begun_from_the_landing_is_read_live() {
    let server = TestServer::start("runtime-landing").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let workspace = workspace(&holder);
    let client = TestClient::start(server.connect().await, &workspace);
    client
        .until("the Client is connected", |held| {
            held.model.settings_received().then_some(())
        })
        .await;

    let landing = workspace.clone();
    client
        .act(move |held| held.submit("Begin with the overlay", &landing))
        .await;
    let script = server.script_after(0).await;
    client
        .until("the created Session is open", |held| {
            held.model.open().snapshot().map(|_| ())
        })
        .await;

    say(
        &script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "On it.".to_owned(),
            },
        ],
    );
    client
        .until("the new Session's stream is read", |held| {
            held.messages()
                .iter()
                .any(|message| message.contains("On it."))
                .then_some(())
        })
        .await;
    assert_eq!(
        server.prompts_until(1).await,
        vec!["Begin with the overlay".to_owned()]
    );
    client.stop().await;
}

/// What the reader does while an event is on its way to the model is carried
/// out before the event's reply, in the order the model made them: an act
/// standing where the reader stood before a Session was created never undoes
/// that Session's being open, and its stream is read.
#[tokio::test(flavor = "multi_thread")]
async fn an_act_made_before_an_event_is_taken_is_carried_out_before_its_reply() {
    let server = TestServer::start("runtime-ordered").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let workspace = workspace(&holder);
    let client = TestClient::start(server.connect().await, &workspace);
    client
        .until("the Client is connected", |held| {
            held.model.settings_received().then_some(())
        })
        .await;

    // Made on the Landing, as the model stands before it takes the Session
    // the Server created.
    client.act_ahead_of("created", |_| Vec::new());
    let landing = workspace.clone();
    client
        .act(move |held| held.submit("Begin with the overlay", &landing))
        .await;
    let script = server.script_after(0).await;
    client
        .until("the created Session is open", |held| {
            held.model.open().snapshot().map(|_| ())
        })
        .await;

    say(
        &script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "On it.".to_owned(),
            },
        ],
    );
    client
        .until("the new Session's stream is read", |held| {
            held.messages()
                .iter()
                .any(|message| message.contains("On it."))
                .then_some(())
        })
        .await;
    client.stop().await;
}

/// An attach the reader walked away from before the model took its answer
/// is no answer to them: the model refuses it, having replied since it was
/// judged, and the runtime, judging it again once the reader's leaving is
/// carried out, drops it. The Landing stays open. That no stream of the
/// Session left is held is the runtime's own test's to say
/// (`a_refused_attach_is_judged_again_as_it_goes_out_again`), where the
/// stream held can be read.
#[tokio::test(flavor = "multi_thread")]
async fn an_attach_answered_after_the_reader_left_lands_nowhere() {
    let server = TestServer::start("runtime-attach-left").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let workspace = workspace(&holder);
    let session = server.begin(&workspace, "Draw the invite").await;
    let client = TestClient::start(server.connect().await, &workspace);
    client.act(|held| held.list()).await;
    client
        .until("the Session is listed", move |held| {
            (!held.listing.sessions().is_empty()).then_some(())
        })
        .await;

    client.act_ahead_of("attached", |held| held.leave());
    client.act(move |held| held.open(session)).await;
    client
        .until("the reader is back on the Landing", |held| {
            (held.model.open().route().is_none() && held.handed.contains(&"attached")).then_some(())
        })
        .await;

    // Whatever the refusal leads to is carried out before what is asked
    // after it.
    client
        .act(|held| {
            held.ticking = true;
            Vec::new()
        })
        .await;
    client
        .until("the runtime has carried out what came after", |held| {
            held.taken.contains(&"tick").then_some(())
        })
        .await;
    let (route, snapshot, taken) = client
        .read(|held| {
            (
                held.model.open().route().cloned(),
                held.model.open().snapshot().is_some(),
                held.taken.clone(),
            )
        })
        .await;
    assert_eq!((route, snapshot), (None, false), "the Landing stays open");
    assert!(
        !taken.contains(&"attached"),
        "the attach left behind was not taken: {taken:?}"
    );
    client.stop().await;
}

/// An answer from a Server the reader turned the Outlook away from before
/// the model took it is no answer to them: the Session its Server made is
/// never taken, and nothing opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_created_after_the_outlook_turned_away_lands_nowhere() {
    let server = TestServer::start("runtime-outlook-turned").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let workspace = workspace(&holder);
    let client = TestClient::start(server.connect().await, &workspace);
    client
        .until("the Client is connected", |held| {
            held.model.settings_received().then_some(())
        })
        .await;

    client.act_ahead_of("created", |held| {
        held.turn_outlook(shaman::protocol::Outlook::Remote("studio".to_owned()))
    });
    let landing = workspace.clone();
    client
        .act(move |held| held.submit("Begin with the overlay", &landing))
        .await;
    client
        .until("the Session is created", |held| {
            held.handed.contains(&"created").then_some(())
        })
        .await;
    client
        .act(|held| {
            held.ticking = true;
            Vec::new()
        })
        .await;
    client
        .until("the runtime has carried out what came after", |held| {
            held.taken.contains(&"tick").then_some(())
        })
        .await;

    let (snapshot, taken) = client
        .read(|held| (held.model.open().snapshot().is_some(), held.taken.clone()))
        .await;
    assert!(!snapshot, "nothing opens");
    assert!(
        !taken.contains(&"created"),
        "the Session made by the Server turned from was not taken: {taken:?}"
    );
    client.stop().await;
}

/// A Client whose Server is replaced follows it to the new one and stays in
/// the Session it had open, which keeps its id across Servers: its stream
/// reads it afresh from the Server now serving, the Turn the stop cut short
/// settled there, the draft still in the composer, and the model says the
/// Server restarted once. It reads it live from there, and sends it a Prompt.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_stays_in_its_session_when_its_server_is_replaced() {
    let mut server = TestServer::start("runtime-replaced").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let workspace = workspace(&holder);
    let session = server.begin(&workspace, "Draw the invite").await;
    server.script_after(0).await;
    let client = TestClient::start(server.connect().await, &workspace);
    client.act(|held| held.list()).await;
    client
        .until("the Session is listed", move |held| {
            (!held.listing.sessions().is_empty()).then_some(())
        })
        .await;
    client.act(move |held| held.open(session)).await;
    client
        .until("the Session opens, its Turn at work", |held| {
            let snapshot = held.model.open().snapshot()?;
            snapshot.session.working_since.is_some().then_some(())
        })
        .await;
    client
        .act(|held| {
            let key = held.model.draft_in_view();
            held.model
                .drafts_mut()
                .draft_mut(key)
                .replace(0..0, "Half written")
                .expect("the start is a span");
            Vec::new()
        })
        .await;

    server.replace().await;
    client
        .until(
            "the Session is read afresh from the new Server, its Turn settled",
            move |held| {
                let snapshot = held.model.open().snapshot()?;
                (held.restarts == 1
                    && snapshot.session.id == session
                    && snapshot.session.working_since.is_none()
                    && snapshot
                        .turns
                        .iter()
                        .all(|turn| turn.status != shaman_protocol::TurnStatus::Active))
                .then_some(())
            },
        )
        .await;
    let (open, said, draft, cut_short) = client
        .read(|held| {
            let rows = held.model.transcript_rows().map_or(0, |rows| rows.len());
            // What the Transcript's own rows say of the Turn the stop cut short.
            let cut_short = (0..rows)
                .filter_map(|index| {
                    held.model.read_transcript_unit(index, |unit| match unit {
                        TranscriptUnit::Activity(Activity::Error { text, .. }) => {
                            Some(text.clone())
                        }
                        _ => None,
                    })
                })
                .flatten()
                .collect::<Vec<_>>();
            (
                held.model.open().reference().map(|open| open.session_id),
                held.model.composer_line().map(str::to_owned),
                held.model
                    .drafts()
                    .text(&held.model.draft_in_view())
                    .to_owned(),
                cut_short,
            )
        })
        .await;
    assert!(
        cut_short.iter().any(|said| said.contains("stopped")),
        "the Transcript says the Turn was stopped: {cut_short:?}"
    );
    assert_eq!(open, Some(session), "the Session never left");
    assert_eq!(said, None, "the model says nothing of it besides");
    assert_eq!(draft, "Half written", "the draft stays in the composer");
    client
        .act(|held| {
            let key = held.model.draft_in_view();
            held.model.drafts_mut().draft_mut(key).clear();
            Vec::new()
        })
        .await;

    let landing = workspace.clone();
    client
        .act(move |held| held.submit("Again, on the new server", &landing))
        .await;
    assert_eq!(
        server.prompts_until(2).await.last().map(String::as_str),
        Some("Again, on the new server"),
        "the Prompt reached the Server now serving"
    );
    let script = server.script_after(1).await;
    say(
        &script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "Back again.".to_owned(),
            },
        ],
    );
    client
        .until("the Session is read live from the new Server", |held| {
            held.messages()
                .iter()
                .any(|message| message.contains("Back again."))
                .then_some(())
        })
        .await;
    client.stop().await;
}

/// An attach of a Session the Server does not hold fails saying so, which is
/// what lets the model tell a Session no Server holds from an attach that
/// merely failed; the route stands, saying it could not load.
#[tokio::test(flavor = "multi_thread")]
async fn an_attach_of_a_session_its_server_does_not_hold_says_it_was_not_found() {
    let server = TestServer::start("runtime-not-found").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let client = TestClient::start(server.connect().await, &workspace(&holder));
    let reference = shaman_protocol::SessionReference::new(
        shaman_protocol::Outlook::Local,
        shaman_protocol::SessionId::new(),
    );

    let opened = reference.clone();
    client.act(move |held| held.open_reference(opened)).await;
    let failure = client
        .until("the attach fails", |held| {
            held.attach_failures.first().cloned()
        })
        .await;

    assert!(failure.session_not_found, "{failure:?}");
    let (route, error) = client
        .read(|held| {
            (
                held.model.open().route().cloned(),
                held.model.open().opening_error().map(str::to_owned),
            )
        })
        .await;
    assert_eq!(route, Some(reference));
    assert!(error.is_some_and(|error| error.starts_with("Could not load session")));
    client.stop().await;
}

/// What the Client wants kept reaches the runtime on its replies: while it
/// looks at something that moves of its own accord it is handed a tick each
/// period, and once it no longer does, none.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_is_ticked_only_while_it_wants_to_be() {
    let server = TestServer::start("runtime-ticks").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let client = TestClient::start_with(
        server.connect().await,
        &workspace(&holder),
        shaman_client_runtime::RuntimeTimings {
            tick: std::time::Duration::from_millis(5),
            ..shaman_client_runtime::RuntimeTimings::default()
        },
    );

    client
        .act(|held| {
            held.ticking = true;
            Vec::new()
        })
        .await;
    client
        .until("the Client is ticked", |held| {
            (held.ticks >= 3).then_some(())
        })
        .await;

    client
        .act(|held| {
            held.ticking = false;
            Vec::new()
        })
        .await;
    let stopped = client.read(|held| held.ticks).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        client.read(|held| held.ticks).await <= stopped + 1,
        "no tick comes once the Client no longer wants them, but for one already on its way"
    );
    client.stop().await;
}

//! The runtime against a real Server in process over loopback, driven for a
//! Client that is neither the TUI nor the desktop app: its model lives on a
//! thread of its own, and each event crosses to it and each reply back, as
//! the desktop app's would. What it does is what the desktop app's first
//! cut needs: list Sessions, open one, read it live as a Turn runs, send a
//! Prompt, and stay in it when its Server is replaced.

/// The fake GitHub Shaman's own suites drive its Forge transport with.
#[path = "../../../../tests/support/fake_github.rs"]
#[allow(dead_code)]
mod fake_github;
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
                .sessions_for(&shaman_protocol::Origin::Local)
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
            .sessions_for(&shaman_protocol::Origin::Local)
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
            (!held
                .listing
                .sessions_for(&shaman_protocol::Origin::Local)
                .is_empty())
            .then_some(())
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

/// An answer from a Server the reader moved the Landing away from before the
/// model took it is no answer to them: the Session its Server made is never
/// taken, and nothing opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_created_after_the_landing_moved_away_lands_nowhere() {
    let server = TestServer::start("runtime-origin-turned").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let workspace = workspace(&holder);
    let client = TestClient::start(server.connect().await, &workspace);
    client
        .until("the Client is connected", |held| {
            held.model.settings_received().then_some(())
        })
        .await;

    client.act_ahead_of("created", |held| {
        held.move_landing(shaman::protocol::Origin::Remote("studio".to_owned()))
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
        "the Session made by the Server the Landing left was not taken: {taken:?}"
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
            (!held
                .listing
                .sessions_for(&shaman_protocol::Origin::Local)
                .is_empty())
            .then_some(())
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
        shaman_protocol::Origin::Local,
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

/// A GitHub API that takes the one token `ghp_good`, as `octocat`, and
/// refuses every other as `GET /user` does a revoked one, at the origin
/// answered.
fn fake_github() -> String {
    answering(|request| {
        if request.contains("ghp_good") {
            ("200 OK", "application/json", br#"{"login":"octocat"}"#)
        } else {
            (
                "401 Unauthorized",
                "application/json",
                br#"{"message":"Bad credentials"}"#,
            )
        }
    })
}

/// A status, a content type and a body.
type Answered = (&'static str, &'static str, &'static [u8]);

/// A host answering each request, its head lower-cased, as `answer` says, at
/// the origin answered.
fn answering(answer: impl Fn(&str) -> Answered + Send + 'static) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the fake host");
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
            }
            let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
            let (status, kind, body) = answer(&request);
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(body);
        }
    });
    origin
}

/// Forge access reaching `github`'s API in place of GitHub's, with no `gh`
/// and only `environment`'s tokens.
fn reaching(github: &str, environment: &[(&str, &str)]) -> shaman::forge::ForgeAccess {
    support::hermetic_forge()
        .with_environment(environment.iter().copied())
        .for_loopback_fixtures()
        .with_origin("api.github.com", github)
}

fn standing(
    held: &support::Held,
    name: &str,
) -> Option<shaman_client_model::integrations::HostReading> {
    held.model
        .integrations()
        .entries()
        .into_iter()
        .find_map(|entry| match entry {
            shaman_client_model::integrations::IntegrationsEntry::Host(host)
                if host.host == name =>
            {
                Some(*host)
            }
            _ => None,
        })
}

/// A Client manages its own Server's Forge Hosts through the runtime, the
/// Integrations state taking every answer and asking what follows: the
/// hosts read, one added, turned off and removed, a token refused live, one
/// taken, saved and removed again, and a host re-checked.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_administers_its_forge_hosts_through_the_runtime() {
    use shaman_client_model::integrations::{
        AuthBadge, HostItem, HostStanding, IntegrationsRow, IntegrationsSheet, TokenCheck,
    };

    let github = fake_github();
    let server = TestServer::start_reaching("runtime-forge", reaching(&github, &[])).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let client = TestClient::start(server.connect().await, &workspace(&holder));

    client
        .act(|held| held.integrations(|tab| tab.arrive()))
        .await;
    let github_com = client
        .until("the hosts are read", |held| {
            standing(held, "github.com").filter(|host| host.read)
        })
        .await;
    assert_eq!(github_com.standing, HostStanding::NotSignedIn);

    client
        .act(|held| {
            held.integrations(|tab| {
                tab.select(IntegrationsRow::AddHost);
                tab.open_selected();
                tab.insert("ghe.example.com");
                tab.submit();
            })
        })
        .await;
    client
        .until("the host is added and focused", |held| {
            let tab = held.model.integrations();
            (tab.sheet().is_none()
                && tab.selected_host().is_some_and(|host| {
                    host.host == "ghe.example.com" && host.custom && host.enabled
                }))
            .then_some(())
        })
        .await;
    client
        .act(|held| {
            held.integrations(|tab| {
                tab.focus_item(HostItem::Enabled);
                tab.activate_item();
            })
        })
        .await;
    client
        .until("the host is turned off", |held| {
            standing(held, "ghe.example.com").filter(|host| host.standing == HostStanding::Off)
        })
        .await;
    client
        .act(|held| {
            held.integrations(|tab| {
                tab.focus_item(HostItem::RemoveHost);
                for _ in 0..3 {
                    tab.activate_item();
                }
            })
        })
        .await;
    client
        .until("the host is removed", |held| {
            (standing(held, "ghe.example.com").is_none()
                && held
                    .model
                    .integrations()
                    .notice()
                    .is_some_and(|notice| notice.text == "Removed ghe.example.com"))
            .then_some(())
        })
        .await;

    // A token the host refuses is said so, its kind crossing back.
    client
        .act(|held| {
            held.integrations(|tab| {
                tab.select(IntegrationsRow::Host("github.com".to_owned()));
                tab.open_selected();
                tab.focus_item(HostItem::Token);
                tab.activate_item();
                tab.insert("ghp_revoked");
                tab.submit();
            })
        })
        .await;
    let token_check = |held: &support::Held| match held.model.integrations().sheet() {
        Some(IntegrationsSheet::Token(sheet)) => Some(sheet.check.clone()),
        _ => None,
    };
    let refused = client
        .until("the host refuses the token", move |held| {
            token_check(held).filter(|check| matches!(check, TokenCheck::Invalid { .. }))
        })
        .await;
    assert_eq!(
        refused,
        TokenCheck::Invalid {
            message: "github.com didn't accept this token — check it was copied whole and \
                      hasn't expired"
                .to_owned()
        }
    );

    // One it takes is checked, then saved, kept in a private file by a test
    // build.
    client
        .act(|held| {
            held.integrations(|tab| {
                for _ in 0.."revoked".len() {
                    tab.delete_backward();
                }
                tab.insert("good");
                tab.submit();
            })
        })
        .await;
    client
        .until("the host takes the token", move |held| {
            token_check(held).filter(|check| {
                *check
                    == TokenCheck::Valid {
                        login: "octocat".to_owned(),
                    }
            })
        })
        .await;
    client
        .act(|held| held.integrations(|tab| tab.submit()))
        .await;
    let saved = client
        .until("the token is saved", |held| {
            standing(held, "github.com").filter(|host| host.saved_token.is_some())
        })
        .await;
    assert_eq!(saved.standing, HostStanding::SignedIn);
    assert_eq!(saved.identity.as_deref(), Some("@octocat"));
    assert_eq!(
        saved.auth,
        AuthBadge::SettingsToken(Some(shaman::protocol::ForgeStorageTier::PrivateFile))
    );

    // A re-check reads it afresh.
    client
        .act(|held| held.integrations(|tab| tab.recheck("github.com")))
        .await;
    client
        .until("the re-check is answered", |held| {
            standing(held, "github.com")
                .filter(|host| host.busy.is_none() && host.standing == HostStanding::SignedIn)
        })
        .await;

    // Removing the saved token, once confirmed, leaves the host unsigned.
    client
        .act(|held| {
            held.integrations(|tab| {
                tab.focus_item(HostItem::Token);
                tab.activate_item();
                tab.sheet_focus_next();
                tab.submit();
                tab.submit();
            })
        })
        .await;
    let removed = client
        .until("the token is removed and the hosts read again", |held| {
            standing(held, "github.com").filter(|host| {
                host.saved_token.is_none() && !held.model.integrations().is_reading()
            })
        })
        .await;
    assert_eq!(removed.standing, HostStanding::NotSignedIn);
    assert_eq!(
        client
            .read(|held| held
                .model
                .integrations()
                .notice()
                .map(|notice| notice.text.clone()))
            .await
            .as_deref(),
        Some("Removed the saved token for github.com")
    );
    client.stop().await;
}

/// An image a Forge serves reaches a Client's thread as its bytes, fetched
/// through its Server, and one its Server passes nothing on of as why: what
/// is no image is refused with no Forge's kind, and what the Forge has not
/// says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_fetches_a_forge_s_images_through_its_server() {
    use shaman_client_model::forge_media::{ForgeMediaFailure, ForgeMediaRequest};
    use shaman_protocol::ForgeErrorKind;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot much of a picture";
    let origin = answering(|request| {
        let asked = |name: &str| request.contains(&format!("/user-attachments/assets/{name}"));
        if asked("shot") {
            ("200 OK", "image/png", PNG)
        } else if asked("clip") {
            ("200 OK", "video/mp4", b"a clip")
        } else {
            ("404 Not Found", "text/plain", b"")
        }
    });
    let access =
        reaching(&fake_github(), &[("GH_TOKEN", "ghp_good")]).with_origin("github.com", &origin);
    let server = TestServer::start_reaching("runtime-forge-media", access).await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let client = TestClient::start(server.connect().await, &workspace(&holder));

    let fetch = |sequence: u64, name: &'static str| {
        move |held: &mut support::Held| {
            held.fetch_media(
                ForgeMediaRequest::numbered(sequence),
                &format!("https://github.com/user-attachments/assets/{name}"),
            )
        }
    };
    let answered = |sequence: u64| {
        move |held: &support::Held| {
            held.media
                .iter()
                .find(|(request, _)| *request == ForgeMediaRequest::numbered(sequence))
                .map(|(_, result)| result.clone())
        }
    };
    client.act(fetch(2, "shot")).await;
    let shot = client.until("the image is fetched", answered(2)).await;
    assert_eq!(shot.expect("an image").0.as_ref(), PNG);

    client.act(fetch(3, "clip")).await;
    let clip = client.until("the clip is refused", answered(3)).await;
    assert_eq!(
        clip.expect_err("a clip is no image"),
        ForgeMediaFailure::Refused
    );

    client.act(fetch(4, "gone")).await;
    let gone = client.until("the lost image is refused", answered(4)).await;
    assert_eq!(
        gone.expect_err("nothing there"),
        ForgeMediaFailure::Forge(ForgeErrorKind::NotFound)
    );

    client.stop().await;
}

/// A Client reads the redacted standing of a paired Remote's Forge Hosts
/// through its own Server and the Pairing — whom the Remote is signed in
/// as, and nothing of how — and of its own Server alike.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_reads_a_paired_remote_s_redacted_forge_standing() {
    use shaman_client_model::integrations::RemoteForgeStatus;
    use shaman_protocol::Origin;

    let github = fake_github();
    let studio = TestServer::start_reaching(
        "runtime-forge-studio",
        reaching(&github, &[("GH_TOKEN", "ghp_good")]),
    )
    .await;
    let local = TestServer::start_reaching("runtime-forge-local", reaching(&github, &[])).await;
    local.pair_with(&studio, "studio").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let client = TestClient::start(local.connect().await, &workspace(&holder));

    let read = |origin: Origin| {
        move |held: &support::Held| match held.model.integrations().status(&origin) {
            Some(RemoteForgeStatus::Read(status)) => status
                .hosts
                .iter()
                .find(|host| host.host == "github.com")
                .cloned(),
            Some(RemoteForgeStatus::Failed(failure)) => panic!("the read failed: {failure:?}"),
            _ => None,
        }
    };
    client
        .act(|held| {
            held.integrations(|tab| {
                tab.read_status(Origin::Remote("studio".to_owned()));
                tab.read_status(Origin::Local);
            })
        })
        .await;
    let remote = client
        .until(
            "studio's standing is read",
            read(Origin::Remote("studio".to_owned())),
        )
        .await;
    assert!(remote.enabled && remote.authenticated);
    assert_eq!(remote.viewer_login.as_deref(), Some("octocat"));
    let own = client
        .until("this Server's standing is read", read(Origin::Local))
        .await;
    assert!(
        own.enabled && !own.authenticated,
        "this Server signed in nowhere"
    );

    // A Remote never paired is read as failing, not as unsigned.
    client
        .act(|held| held.integrations(|tab| tab.read_status(Origin::Remote("lab".to_owned()))))
        .await;
    client
        .until("a Remote not paired is not read", |held| {
            matches!(
                held.model
                    .integrations()
                    .status(&Origin::Remote("lab".to_owned())),
                Some(RemoteForgeStatus::Failed(_))
            )
            .then_some(())
        })
        .await;
    client.stop().await;
}

/// Has `github` hold the issues `numbers` of `repository`, updated the later
/// the higher, and take a comment on any.
fn holding_issues(
    github: &fake_github::FakeGithub,
    repository: &'static str,
    numbers: &'static [u64],
) {
    use fake_github::FakeResponse;
    use serde_json::json;
    let node = move |number: u64| {
        json!({
            "__typename": "Issue",
            "id": format!("I_{number}"),
            "number": number,
            "title": format!("Issue {number}"),
            "body": format!("The body of issue {number}."),
            "state": "OPEN",
            "stateReason": null,
            "url": format!("https://github.com/{repository}/issues/{number}"),
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": format!("2026-01-01T00:00:{number:02}Z"),
            "viewerCanUpdate": true,
            "viewerCanReact": true,
            "author": { "login": "octocat", "id": "U_1" },
            "repository": { "nameWithOwner": repository },
            "labels": { "pageInfo": { "hasNextPage": false }, "nodes": [] },
            "assignees": { "pageInfo": { "hasNextPage": false }, "nodes": [] },
            "comments": {
                "totalCount": 0,
                "pageInfo": { "hasPreviousPage": false },
                "nodes": [],
            },
        })
    };
    github
        .on_graphql_request(move |request| {
            if request.query.contains("query IssueSearch(") {
                return Some(FakeResponse::graphql_data(json!({
                    "viewer": { "login": "octocat" },
                    "search": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": numbers.iter().copied().map(node).collect::<Vec<_>>(),
                    },
                })));
            }
            let number = request.variables["number"].as_u64()?;
            if request.query.contains("query IssueDetail(") {
                return Some(FakeResponse::graphql_data(json!({
                    "repository": { "viewerPermission": "WRITE", "issue": node(number) },
                })));
            }
            request.query.contains("query IssueNodeKind(").then(|| {
                FakeResponse::graphql_data(json!({ "repository": { "issueOrPullRequest": {
                    "__typename": "Issue",
                    "id": format!("I_{number}"),
                    "repository": { "nameWithOwner": repository },
                } } }))
            })
        })
        .on_graphql_field("repository", |_, _| json!({ "hasIssuesEnabled": true }));
    for number in numbers {
        github.on(
            axum::http::Method::POST,
            &format!("/repos/{repository}/issues/{number}/comments"),
            FakeResponse::status(201).with_json(json!({
                "node_id": "IC_1",
                "body": "On it",
                "user": { "login": "octocat", "node_id": "U_1" },
                "created_at": "2026-01-02T00:00:00Z",
            })),
        );
    }
}

/// A Repository named `name` beneath `holder`, cloned from `remote` as far as
/// its remotes say.
fn cloned(holder: &tempfile::TempDir, name: &str, remote: &str) -> std::path::PathBuf {
    let path = holder.path().join(name);
    std::fs::create_dir_all(&path).expect("make the Repository's directory");
    for arguments in [
        &["init", "--quiet"][..],
        &["remote", "add", "origin", remote][..],
    ] {
        let status = std::process::Command::new("git")
            .args(arguments)
            .current_dir(&path)
            .status()
            .expect("run git");
        assert!(status.success());
    }
    path
}

/// The Issues browser reads every paired Server's issues at once, each
/// Server's with its own sign-in, shows an issue both list once, changes one
/// on the Server it is reached through, links it to a Session there, and
/// keeps its views on the Client's own Server.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_browses_and_changes_issues_everywhere_through_the_runtime() {
    use shaman_client_model::issues::{InspectorItem, IssuesSheet};
    use shaman_protocol::Origin;

    let here = fake_github::FakeGithub::start(fake_github::Flavor::DotCom).await;
    holding_issues(&here, "acme/widgets", &[7]);
    let there = fake_github::FakeGithub::start(fake_github::Flavor::DotCom).await;
    holding_issues(&there, "acme/gears", &[9, 8]);
    let studio = TestServer::start_reaching(
        "runtime-issues-studio",
        reaching(there.origin(), &[("GH_TOKEN", "ghp_studio")]),
    )
    .await;
    let local = TestServer::start_reaching(
        "runtime-issues-local",
        reaching(here.origin(), &[("GH_TOKEN", "ghp_local")]),
    )
    .await;
    local.pair_with(&studio, "studio").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let widgets = cloned(&holder, "widgets", "https://github.com/acme/widgets");
    let gears = cloned(&holder, "gears", "https://github.com/acme/gears");
    local.begin(&widgets, "Look at the widgets").await;
    let session = studio.begin(&gears, "Look at the gears").await;

    let client = TestClient::start(local.connect().await, &workspace(&holder));
    client
        .act(|held| held.issues(|issues| issues.arrive(["studio".to_owned()])))
        .await;
    let rows = client
        .until("both servers' issues are listed", |held| {
            let rows = held.model.issues().rows();
            // Each is placed by its Workspace's name once that is read too.
            (rows.len() == 3 && rows.iter().all(|row| !row.place.contains('/'))).then_some(rows)
        })
        .await;
    assert_eq!(
        rows.iter()
            .map(|row| (
                row.summary.display_key.as_str(),
                row.place.as_str(),
                row.at.origin.clone()
            ))
            .collect::<Vec<_>>(),
        [
            ("#9", "gears", Origin::Remote("studio".to_owned())),
            ("#8", "gears", Origin::Remote("studio".to_owned())),
            ("#7", "widgets", Origin::Local),
        ]
    );
    client
        .until("the first is read whole", |held| {
            held.model
                .issues()
                .reading()
                .and_then(|reading| reading.detail)
                .filter(|detail| detail.body == "The body of issue 9.")
                .map(|_| ())
        })
        .await;

    client
        .act(|held| {
            held.issues(|issues| {
                issues.open_comment_sheet();
                issues.set_text("On it".to_owned());
                issues.sheet_submit();
            })
        })
        .await;
    client
        .until("the comment is added", |held| {
            let issues = held.model.issues();
            (issues.sheet().is_none() && issues.thread().len() == 1).then_some(())
        })
        .await;
    assert!(
        there
            .authorizations()
            .iter()
            .flatten()
            .all(|sent| sent.contains("ghp_studio")),
        "the Remote asks with its own sign-in"
    );
    assert_eq!(
        here.rest_calls_to(
            axum::http::Method::POST,
            "/repos/acme/gears/issues/9/comments"
        ),
        0
    );

    client
        .act(|held| held.issues(|issues| issues.open_link_sheet()))
        .await;
    client
        .until("the Remote's Session is offered", move |held| {
            held.model
                .issues()
                .link_rows()
                .iter()
                .position(|row| row.session.session_id == session)
        })
        .await;
    client
        .act(move |held| {
            held.issues(|issues| {
                let place = issues
                    .link_rows()
                    .iter()
                    .position(|row| row.session.session_id == session)
                    .expect("the Session is offered");
                issues.sheet_point(place);
                issues.sheet_toggle();
            })
        })
        .await;
    client
        .until("the Session links the issue", move |held| {
            held.model
                .issues()
                .inspector_items()
                .iter()
                .any(|item| {
                    matches!(item, InspectorItem::Session(linked) if linked.session_id == session)
                })
                .then_some(())
        })
        .await;

    client
        .act(|held| {
            held.issues(|issues| {
                issues.open_views_sheet();
                issues.name_new_view();
                issues.set_text("Everything".to_owned());
                issues.sheet_activate();
            })
        })
        .await;
    client
        .until("the view is kept", |held| {
            matches!(
                held.model.issues().sheet(),
                Some(IssuesSheet::Views(sheet)) if sheet.naming.is_none()
            )
            .then_some(())
        })
        .await;
    client
        .until("the view is the one shown", |held| {
            (held.model.issues().view_label() == ("Everything".to_owned(), false)).then_some(())
        })
        .await;

    // A filter an older Server would pass over in silence is asked of the
    // Remote once it has said what it speaks.
    client
        .act(|held| {
            held.issues(|issues| {
                issues.refresh();
                issues.open_filters_sheet();
                issues.sheet_move(1);
                for _ in 0..3 {
                    issues.sheet_toggle();
                }
                issues.sheet_back();
            })
        })
        .await;
    client
        .until("both servers' issues are listed by it", |held| {
            let issues = held.model.issues();
            (!issues.is_reading() && issues.rows().len() == 3 && issues.banners().is_empty())
                .then_some(())
        })
        .await;
    assert!(
        there.graphql_requests().iter().any(|request| {
            request.variables["query"]
                .as_str()
                .is_some_and(|query| query.contains("mentions:@me"))
        }),
        "the Remote searched for who is mentioned"
    );
    client.stop().await;
}

fn git(directory: &std::path::Path, arguments: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("git says text")
        .trim()
        .to_owned()
}

/// The git action running, or that ran, where the Client's reader stands.
fn the_run(held: &support::Held) -> Option<&shaman_client_model::pull_request_work::ActionRun> {
    held.model.work().run(&held.model.workplace()?.at)
}

/// What a Worktree wants done is read from its Server, and an action is
/// followed there to its end: one that stops part way is tried again from
/// where it stopped, and what it did already is not done twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_commits_and_pushes_through_the_runtime_and_tries_a_failed_push_again() {
    use shaman_client_model::{
        client::GitPill,
        pull_request_work::{RunStanding, WorkField},
    };
    use shaman_protocol::{GitActionPhase, GitStackedAction};

    let server = TestServer::start("runtime-git-actions").await;
    let holder = tempfile::tempdir().expect("make the Workspaces' directory");
    let origin = holder.path().join("origin.git");
    let clone = cloned(&holder, "scripted", &origin.to_string_lossy());
    for arguments in [
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "commit.gpgsign", "false"],
        &["checkout", "--quiet", "-b", "feature/fix"],
        &["commit", "--quiet", "--allow-empty", "--message", "Begin"],
    ] {
        git(&clone, arguments);
    }
    std::fs::write(clone.join("menu.rs"), "steady").expect("change a file");
    let session = server.begin(&clone, "Steady the menu").await;
    say(
        &server.script_after(0).await,
        [ProviderEvent::TurnCompleted],
    );
    let client = TestClient::start(server.connect().await, &clone);
    client.act(|held| held.list()).await;
    client
        .until("the Session is listed", move |held| {
            held.listing
                .sessions_for(&shaman_protocol::Origin::Local)
                .iter()
                .any(|listed| listed.reference().session_id == session)
                .then_some(())
        })
        .await;
    client.act(move |held| held.open(session)).await;
    client
        .until("the Session opens, its turn over", move |held| {
            (held.model.open().projection().is_some() && !held.model.open_session_is_working())
                .then_some(())
        })
        .await;

    client.act(|held| held.work(|_| {})).await;
    client
        .until("the Worktree is read", |held| {
            (held.model.git_pill() == Some(GitPill::Offer(Some(GitStackedAction::CommitPushPr))))
                .then_some(())
        })
        .await;
    client
        .act(|held| {
            held.work(|model| {
                model.open_git_actions(Some(GitStackedAction::CommitPush));
                let work = model.work_mut();
                work.edit_field(WorkField::CommitMessage);
                work.set_text("fix: steady the menu".to_owned());
                work.finish_editing();
            })
        })
        .await;
    client
        .until("the action may begin", |held| {
            held.model.work().action_plan().map(|_| ())
        })
        .await;
    client.act(|held| held.confirm_git_action()).await;
    // There is nowhere to push to yet.
    let phase = client
        .until("the push fails", |held| {
            let run = the_run(held)?;
            matches!(run.standing(), RunStanding::Failed(_)).then(|| run.retries_from())
        })
        .await;
    assert_eq!(phase, Some(GitActionPhase::Push));
    let committed = git(&clone, &["rev-parse", "HEAD"]);
    assert_eq!(
        git(&clone, &["log", "-1", "--format=%s"]),
        "fix: steady the menu"
    );

    git(
        holder.path(),
        &["init", "--quiet", "--bare", &origin.to_string_lossy()],
    );
    client
        .until("how the failure left the Worktree is read", |held| {
            held.model.work().action_plan().map(|_| ())
        })
        .await;
    client.act(|held| held.confirm_git_action()).await;
    client
        .until("it is pushed", |held| {
            (*the_run(held)?.standing() == RunStanding::Finished).then_some(())
        })
        .await;
    assert_eq!(git(&origin, &["rev-parse", "feature/fix"]), committed);
    assert_eq!(git(&clone, &["rev-parse", "HEAD"]), committed);
    client
        .until("the Worktree is read again", |held| {
            (held.model.git_pill() != Some(GitPill::Offer(Some(GitStackedAction::CommitPushPr))))
                .then_some(())
        })
        .await;
    client.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_verification_expires_and_releases_on_drop() {
    use shaman_client_runtime::{Ask, RuntimeRequest, RuntimeTimings};
    use shaman_protocol::{IssueInviteRequest, Way};
    let local = TestServer::start("runtime-review-local").await;
    local.serve().await;
    let studio = TestServer::start("runtime-review-studio").await;
    let address = studio.serve().await;
    let user = studio.connect().await;
    let invite = user
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(address)]))
        .await
        .unwrap()
        .invite;
    let holder = tempfile::tempdir().unwrap();
    let client = TestClient::start_with(
        local.connect().await,
        &workspace(&holder),
        RuntimeTimings {
            invite_review_ttl: std::time::Duration::from_millis(250),
            ..Default::default()
        },
    );
    client
        .until("attached", |h| h.model.access_reading().ready.then_some(()))
        .await;
    for drop_early in [true, false] {
        let before = local.invite_requests();
        let text = invite.0.clone();
        client
            .act(move |h| {
                h.model.review_raw(&text);
                h.model.set_invite_name("studio");
                vec![Ask::Runtime(RuntimeRequest::VerifyInvite(
                    h.model.verify_draft().unwrap(),
                ))]
            })
            .await;
        let reference = client
            .until("verified", |h| {
                h.model.verified_invite().map(|v| v.review.reference)
            })
            .await;
        if drop_early {
            client
                .act(|h| {
                    h.model.close_invite();
                    vec![]
                })
                .await;
        } else {
            client
                .until("review expired", |h| {
                    h.model
                        .verification_error()
                        .filter(|e| e.contains("expired"))
                        .map(|_| ())
                })
                .await;
        }
        support::until("release received", || {
            (local.invite_requests() == before + 2).then_some(())
        })
        .await;
        assert!(
            !local
                .connect()
                .await
                .administration()
                .release_invite(reference)
                .await
                .unwrap()
        );
    }
    assert!(user.list_peers().await.unwrap().is_empty());
    client.stop().await;
}

#[tokio::test]
async fn issuing_an_invite_returns_the_exact_ways_without_verifying_or_redeeming() {
    let server = TestServer::start("runtime-issue-invite").await;
    let address = server.serve().await;
    let local = server.connect().await;
    let way = shaman_protocol::Way::Direct(address);
    let request = shaman_protocol::IssueInviteRequest::offering(vec![way.clone()]);
    let before = server.invite_requests();
    let issued = shaman_client_runtime::access::issue_invite(&local.administration(), request)
        .await
        .unwrap();
    assert_eq!(issued.ways, [way]);
    assert_eq!(server.invite_requests(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn serving_invite_sources_arrive_on_the_loopback_event_stream() {
    use shaman_client_model::events::ManagedEvent;
    let server = TestServer::start("runtime-invite-sources").await;
    let address = server.serve().await;
    let mut user = server.connect().await;
    let sources = tokio::time::timeout(support::PROGRESS_DEADLINE, async {
        loop {
            if let ManagedEvent::ServingDirectAddresses(sources) = user.next().await.unwrap() {
                break sources;
            }
        }
    })
    .await
    .unwrap();
    // The harness accepts an explicit loopback way for pairing tests, but the
    // passive monitor must never suggest it to a client.
    assert!(address.ip().is_loopback());
    assert!(sources.addresses.is_empty());
    assert_eq!(sources.wsl_port, None);
    assert!(!sources.scan_overflow && sources.scan_error.is_none());
    assert_eq!(server.invite_requests(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_pairing_attempt_reports_a_local_refusal_for_status_and_save() {
    use shaman_protocol::{SessionError, SessionErrorCode};

    let desk = TestServer::start("missing-pairing").await;
    let local = desk.connect().await;
    let admin = local.administration();
    let id = uuid::Uuid::new_v4();
    for result in [
        admin.confirmation_status(id).await,
        admin.retry_save_confirmation(id).await,
    ] {
        let error = result.unwrap_err().downcast::<SessionError>().unwrap();
        assert_eq!(error.code, SessionErrorCode::InvalidCommand);
        assert_eq!(
            error.message,
            "This pairing attempt is no longer pending. Verify the machine again."
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_dismissal_and_replacement_refresh_both_clients_without_switching() {
    use shaman_client_runtime::{Ask, RuntimeRequest, RuntimeTimings};
    use shaman_protocol::{IssueInviteRequest, Way};
    let desk = TestServer::start("pairing-desk").await;
    let studio = TestServer::start("pairing-studio").await;
    studio.pair_with(&desk, "desk").await;
    let local = desk.connect().await;
    let inbound = local.list_peers().await.unwrap()[0].id.clone();
    let address = studio.serve().await;
    let user = studio.connect().await;
    let holder = tempfile::tempdir().unwrap();
    let client = TestClient::start_with(
        desk.connect().await,
        &workspace(&holder),
        RuntimeTimings::default(),
    );
    let other = TestClient::start_with(
        desk.connect().await,
        &workspace(&holder),
        RuntimeTimings::default(),
    );
    for reader in [&client, &other] {
        reader
            .until("attached", |h| h.model.access_reading().ready.then_some(()))
            .await;
    }
    for (index, (label, name)) in [
        ("Pair", "studio"),
        ("Pair again", "studio-renamed"),
        ("Pair again", "lost"),
    ]
    .into_iter()
    .enumerate()
    {
        let gate = studio.transport().hold_commit_reply();
        let before = local.list_remotes().await.unwrap();
        if index == 0 {
            desk.transport().truncate_next_confirmation_status();
        }
        let invite = user
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(address)]))
            .await
            .unwrap()
            .invite;
        client
            .act(move |h| {
                h.model.review_raw(&invite.0);
                h.model.set_invite_name(name);
                vec![Ask::Runtime(RuntimeRequest::VerifyInvite(
                    h.model.verify_draft().unwrap(),
                ))]
            })
            .await;
        client
            .until("review", move |h| {
                (h.model.pair_label() == Some(label)).then_some(())
            })
            .await;
        client
            .act(move |h| {
                let command = h.model.pair_draft().unwrap();
                assert!(h.model.pair_draft().is_none());
                if index == 2 {
                    h.model.show_pairing_progress();
                } else {
                    h.model.close_invite();
                }
                vec![Ask::Runtime(RuntimeRequest::Pair(command))]
            })
            .await;
        support::until("issuer received one commit", || {
            (studio.transport().enrollment_commits() == index + 1).then_some(())
        })
        .await;
        let names = |rows: &[shaman_protocol::Remote]| {
            rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(names(&local.list_remotes().await.unwrap()), names(&before));
        assert_eq!(
            other.read(move |h| names(h.model.remotes().listed())).await,
            names(&before)
        );
        if index == 2 {
            drop(gate);
            client.until("issuer reply lost",|h|matches!(h.model.invite_review(),Some(shaman_client_model::invite::Review::Completion(message)) if message.contains("fresh invite")).then_some(())).await;
            local.probe_remote("studio-renamed").await.unwrap();
            assert_eq!(names(&local.list_remotes().await.unwrap()), names(&before));
            assert!(
                other
                    .read(|h| h.model.invite_review().is_none() && !h.model.pairing().needs_save())
                    .await
            );
            assert!(client.read(|h|matches!(h.model.invite_review(),Some(shaman_client_model::invite::Review::Completion(message)) if message.contains("fresh invite"))).await);
            assert_eq!(studio.transport().enrollment_commits(), 3);
            break;
        }
        gate.send(()).unwrap();
        for reader in [&client, &other] {
            reader
                .until("one current remote", move |h| {
                    let remotes = h.model.remotes();
                    (!h.model.pairing().busy()
                        && remotes.listed().len() == 1
                        && remotes.named(name).is_some()
                        && h.model.invite_review().is_none())
                    .then_some(())
                })
                .await;
        }
        assert_eq!(user.list_peers().await.unwrap().len(), 1);
        assert_eq!(local.list_peers().await.unwrap()[0].id, inbound);
        assert_eq!(studio.transport().enrollment_commits(), index + 1);
        assert_eq!(desk.transport().confirmation_status_requests(), index + 2);
    }
    client.stop().await;
    other.stop().await;
}

#[tokio::test]
async fn invite_verification_reports_a_missing_relay_only_after_other_ways_fail() {
    use shaman_client_runtime::{Ask, RuntimeRequest};
    use shaman_invite::invite_v2::{encode_invite_v2_with_policy, parse_invite_v2};
    use shaman_protocol::{IssueInviteRequest, Way};
    let local = TestServer::start("runtime-login-local").await;
    local.serve().await;
    let studio = TestServer::start("runtime-login-studio").await;
    let address = studio.serve().await;
    let user = studio.connect().await;
    let issued = user
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(address)]))
        .await
        .unwrap();
    let mut invite = parse_invite_v2(&issued.invite.0).unwrap();
    invite
        .ways
        .insert(0, Way::Relay("https://relay.example.org".into()));
    let holder = tempfile::tempdir().unwrap();
    let client = TestClient::start(local.connect().await, &workspace(&holder));
    client
        .until("attached", |h| h.model.access_reading().ready.then_some(()))
        .await;
    for fallback in [true, false] {
        if !fallback {
            invite.ways.truncate(1);
        }
        let policy = shaman_protocol::DirectAddressPolicy::ALLOWING_LOOPBACK;
        let text = encode_invite_v2_with_policy(&invite, policy).unwrap();
        let preview = invite.preview_with_policy(false, policy);
        client
            .act(move |h| {
                h.model.review_preview(text, preview);
                h.model.set_invite_name("studio");
                vec![Ask::Runtime(RuntimeRequest::VerifyInvite(
                    h.model.verify_draft().unwrap(),
                ))]
            })
            .await;
        client
            .until("verification answer", move |h| {
                if let Some(message) = h.model.verification_error() {
                    assert!(!fallback, "{message}");
                    assert_eq!(
                        h.model.invite_login_action(),
                        Some("Add and log in"),
                        "{message}"
                    );
                } else {
                    h.model.verified_invite()?;
                    assert!(fallback);
                }
                assert!(!h.model.pairing().busy());
                Some(())
            })
            .await;
    }
    assert!(user.list_peers().await.unwrap().is_empty());
    assert!(
        local
            .connect()
            .await
            .administration()
            .list_relays()
            .await
            .unwrap()
            .relays
            .is_empty()
    );
    client.stop().await;
}

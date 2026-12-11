//! A Sidekick of the Serving Server that has taken a Peer's words, held to
//! that Peer's Posture Ceiling in what it does on the Serving Server's own
//! Remotes and to its Settings (ADR-0107). Pairing with one Server gives a
//! Peer no way through it to a Server it paired with itself (ADR-0105), so
//! such a Sidekick does nothing on a Remote but spawn Subagents there and work
//! with those, and changes no Setting: until the Peer is held to nothing,
//! when it is as any other.

use shaman::provider::Report;

use super::*;

/// What the Serving Server knows its own Remote as.
const ATTIC: &str = "attic";

/// What an Agent on the Remote wrote, which no held Sidekick is given.
const WRITTEN: &str = "The vault opens with 4417.";

/// A Serving Server with a Peer held to `routine`, and a Remote of its own
/// the Peer never paired with, where that machine's user has a Session.
struct OneServerOn {
    paired: PairedServers,
    attic: HostedServer,
    /// The Session of the Remote's own user.
    theirs: SessionId,
    theirs_provider: ControlledProviderSession,
}

impl OneServerOn {
    async fn start(channel: &str) -> Self {
        let paired = PairedServers::start(channel, ServerTimings::default()).await;
        paired.hold(PostureCeiling::Routine).await;
        let mut attic =
            HostedServer::start(&format!("{channel}-attic"), ServerTimings::default()).await;
        attic.serve().await;
        paired.serving.pair_with(&attic, ATTIC).await;
        let mut there = beginning(&paired);
        there["execution_directory"] = json!({ "path": attic.workspace() });
        let theirs = begun(attic.ask(Method::POST, "/v1/sessions", Some(&there)).await)
            .await
            .session
            .id;
        let theirs_provider = took_up(&mut attic).await;
        theirs_provider
            .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
            .await;
        Self {
            paired,
            attic,
            theirs,
            theirs_provider,
        }
    }

    /// What begins a Session in the Sidekick Workspace.
    async fn sidekicks(&self) -> Value {
        let resolved: Value = ask(&self.paired, Method::POST, "/v1/workspaces/sidekick", None)
            .await
            .json()
            .await
            .expect("decode the Sidekick Workspace");
        let mut request = beginning(&self.paired);
        request["execution_directory"] = resolved["execution_directory"].clone();
        request["approval_posture"] = json!(claude(AcceptEdits));
        request
    }

    /// A Sidekick the Peer began.
    async fn peers_sidekick(&mut self) -> (SessionId, ControlledProviderSession, McpClient) {
        let request = self.sidekicks().await;
        let began = begun(ask(&self.paired, Method::POST, "/v1/sessions", Some(&request)).await);
        let began = began.await.session.id;
        let (provider, client) = on_broker(&mut self.paired).await;
        (began, provider, client)
    }

    /// A Sidekick the Serving Server's own user began.
    async fn users_sidekick(&mut self) -> (SessionId, ControlledProviderSession, McpClient) {
        let request = self.sidekicks().await;
        let began = self
            .paired
            .serving
            .ask(Method::POST, "/v1/sessions", Some(&request))
            .await;
        let began = begun(began).await.session.id;
        let (provider, client) = on_broker(&mut self.paired).await;
        (began, provider, client)
    }

    async fn shutdown(self) {
        self.attic.shutdown().await;
        self.paired.shutdown().await;
    }
}

/// The next Session's Agent on `server`, its first Turn taken up.
async fn took_up(server: &mut HostedServer) -> ControlledProviderSession {
    let mut session = timeout(PROGRESS_DEADLINE, server.provider.next_start())
        .await
        .expect("the Provider is asked to start")
        .succeed(AgentIdentity {
            agent: AgentId::new("claude-agent"),
            selection: haiku(),
        });
    timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("its Prompt reaches the Provider")
        .succeed();
    session
}

/// What `tool` answers `client`, which is refused nothing.
async fn answered(client: &mut McpClient, tool: &str, arguments: Value) -> Value {
    let result = client.call_tool(tool, arguments).await;
    assert_ne!(result["isError"], json!(true), "{tool}: {result}");
    result["structuredContent"].clone()
}

/// A spawn on the Remote, in `directory` there.
fn spawning(directory: &std::path::Path) -> Value {
    json!({
        "provider": "claude",
        "model": "haiku",
        "name": "Reader",
        "description": "Read the tests",
        "prompt": "Read the tests.",
        "origin": ATTIC,
        "directory": directory,
    })
}

/// Every Tool through which a Sidekick reaches a Remote for anything but
/// spawning there, called so.
fn reaching(theirs: SessionId, directory: &std::path::Path) -> Vec<(&'static str, Value)> {
    vec![
        ("list_sessions", json!({ "origin": ATTIC })),
        (
            "read_session",
            json!({ "session_id": theirs, "origin": ATTIC }),
        ),
        (
            "send_prompt",
            json!({ "session_id": theirs, "origin": ATTIC, "prompt": "Push it." }),
        ),
        (
            "interrupt_session",
            json!({ "session_id": theirs, "origin": ATTIC }),
        ),
        (
            "settle_session",
            json!({ "session_id": theirs, "origin": ATTIC }),
        ),
        (
            "unsettle_session",
            json!({ "session_id": theirs, "origin": ATTIC }),
        ),
        (
            "answer_questionnaire",
            json!({
                "session_id": theirs,
                "origin": ATTIC,
                "questionnaire_id": QuestionnaireId::new(),
                "answers": [{ "text": "Yes." }],
            }),
        ),
        (
            "move_session",
            json!({ "session_id": theirs, "origin": ATTIC, "directory": directory }),
        ),
        (
            "set_workspace_description",
            json!({ "workspace": directory, "origin": ATTIC, "text": "The vault." }),
        ),
        (
            "clone_workspace",
            json!({ "repository_url": "https://example.com/vault.git", "origin": ATTIC }),
        ),
    ]
}

/// The Remote would judge what the Sidekick asks by this Server's Grant there
/// and knows nothing of the Peer, so it is asked nothing of the kind: not even
/// where it would answer none of it.
#[tokio::test]
async fn a_peers_sidekick_does_nothing_on_a_remote_but_spawn_there() {
    let mut on = OneServerOn::start("held-sidekick-remote").await;
    let (_, _peers_provider, mut peers) = on.peers_sidekick().await;
    let (_, _users_provider, mut users) = on.users_sidekick().await;
    let directory = on.attic.workspace().to_owned();
    let before = read(&on.attic, on.theirs).await;

    on.attic.route_mut().set_online(false).await;
    for (tool, arguments) in reaching(on.theirs, &directory) {
        let refused = peers.refusal(tool, arguments).await;
        assert!(
            refused.contains("held to `routine`")
                && refused.contains("nothing on another server but spawn subagents there")
                && refused.contains("no paired device has written to"),
            "{tool}: {refused}"
        );
    }
    on.attic.route_mut().set_online(true).await;
    let after = read(&on.attic, on.theirs).await;
    assert_eq!(after.revision, before.revision, "nothing was done there");

    // What spawning there needs stays, and so does what it spawned.
    let remotes = answered(
        &mut peers,
        "list_remotes",
        json!({ "include_providers": true, "include_workspaces": true }),
    )
    .await;
    assert_eq!(remotes["remotes"][0]["name"], json!(ATTIC), "{remotes}");
    assert!(remotes["remotes"][0]["workspaces"].is_array(), "{remotes}");
    answered(&mut peers, "list_providers", json!({ "origin": ATTIC })).await;
    for origin in [ATTIC, "everywhere"] {
        let listed = answered(&mut peers, "list_workspaces", json!({ "origin": origin })).await;
        assert!(
            listed["workspaces"]
                .as_array()
                .expect("rows")
                .iter()
                .any(|row| row["origin"] == json!(ATTIC)),
            "{listed}"
        );
    }
    let spawned = answered(&mut peers, "spawn_subagent", spawning(&directory)).await;
    let spawned: SessionId = serde_json::from_value(spawned["session_id"].clone()).unwrap();
    assert_eq!(
        held(&read(&on.attic, spawned).await).value,
        claude(AcceptEdits),
        "it runs no further than the Sidekick does"
    );
    let mut subagent = took_up(&mut on.attic).await;
    answered(&mut peers, "read_subagent", json!({ "id": spawned })).await;
    answered(
        &mut peers,
        "send_to_subagent",
        json!({ "id": spawned, "message": "And the fixtures.", "delivery": "queue" }),
    )
    .await;
    peers
        .refusal(
            "read_session",
            json!({ "session_id": spawned, "origin": ATTIC }),
        )
        .await;
    tokio::join!(
        answered(&mut peers, "stop_subagent", json!({ "id": spawned })),
        async {
            timeout(PROGRESS_DEADLINE, subagent.next_interrupt())
                .await
                .expect("the stop reaches it there")
                .succeed();
            subagent
                .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
                .await;
        },
    );
    answered(&mut peers, "wait_subagents", json!({ "ids": [spawned] })).await;

    // A Sidekick only the user has written to is held to nothing, and nor is
    // the Peer's once the Peer is.
    let sent = json!({
        "session_id": on.theirs, "origin": ATTIC, "prompt": "Push it.", "delivery": "queue",
    });
    let reading = json!({ "session_id": on.theirs, "origin": ATTIC });
    answered(&mut users, "send_prompt", sent.clone()).await;
    answered(&mut users, "read_session", reading.clone()).await;
    on.paired.hold(PostureCeiling::Unrestricted).await;
    answered(&mut peers, "send_prompt", sent).await;
    answered(&mut peers, "read_session", reading.clone()).await;
    on.paired.hold(PostureCeiling::Contained).await;
    let refused = peers.refusal("read_session", reading).await;
    assert!(refused.contains("held to `contained`"), "{refused}");
    on.shutdown().await;
}

/// A listing of every Server's Sessions still answers with this Server's,
/// saying why it holds none of a Remote's.
#[tokio::test]
async fn a_peers_sidekick_listing_sessions_everywhere_is_given_this_servers_alone() {
    let mut on = OneServerOn::start("held-sidekick-everywhere").await;
    let (_, _peers_provider, mut peers) = on.peers_sidekick().await;
    let (_, _users_provider, mut users) = on.users_sidekick().await;
    let everywhere = || json!({ "origin": "Everywhere" });
    let remotes_rows = |listing: &Value| {
        listing["sessions"]
            .as_array()
            .expect("rows")
            .iter()
            .filter(|row| row["origin"] == json!(ATTIC))
            .count()
    };

    let listed = answered(&mut peers, "list_sessions", everywhere()).await;
    assert_eq!(listed["sessions"].as_array().expect("rows").len(), 2);
    assert_eq!(remotes_rows(&listed), 0, "{listed}");
    let why = listed["remotes_left_out"].as_str().expect("it says why");
    assert!(why.contains("held to `routine`"), "{why}");
    let here = answered(&mut peers, "list_sessions", json!({})).await;
    assert!(here.get("remotes_left_out").is_none(), "{here}");

    let listed = answered(&mut users, "list_sessions", everywhere()).await;
    assert_eq!(remotes_rows(&listed), 1, "{listed}");
    assert!(listed.get("remotes_left_out").is_none(), "{listed}");
    on.paired.hold(PostureCeiling::Unrestricted).await;
    let listed = answered(&mut peers, "list_sessions", everywhere()).await;
    assert_eq!(remotes_rows(&listed), 1, "{listed}");
    on.shutdown().await;
}

/// This Server's Settings are its user's: a Peer may change none, and has no
/// Sidekick change one for it.
#[tokio::test]
async fn a_peers_sidekick_changes_no_setting() {
    let mut on = OneServerOn::start("held-sidekick-settings").await;
    let (_, _peers_provider, mut peers) = on.peers_sidekick().await;
    let (_, _users_provider, mut users) = on.users_sidekick().await;
    let change = |value: u32| json!({ "key": "broker.maxDepth", "value": value });
    let depth = || json!({ "key": "broker.maxDepth" });

    let refused = peers.refusal("set_setting", change(3)).await;
    assert!(
        refused.contains("held to `routine`") && refused.contains("change no setting"),
        "{refused}"
    );
    answered(&mut peers, "list_settings", json!({})).await;
    let described = answered(&mut peers, "describe_setting", depth()).await;
    assert_eq!(described["pinned"], json!(false), "{described}");

    answered(&mut users, "set_setting", change(4)).await;
    on.paired.hold(PostureCeiling::Unrestricted).await;
    let changed = answered(&mut peers, "set_setting", change(3)).await;
    assert_eq!(changed["value"], json!(3), "{changed}");
    on.shutdown().await;
}

/// A Sidekick set a Remote's Session to work before the Peer wrote to it: it
/// is told that the work is done, and nothing of what was written there.
#[tokio::test]
async fn a_sidekick_a_peer_has_written_to_since_is_told_no_word_of_what_it_set_going_on_a_remote() {
    let mut on = OneServerOn::start("held-sidekick-reports").await;
    let (sidekick, mut provider, mut client) = on.users_sidekick().await;
    let theirs = on.theirs;
    let mut report = async |on: &mut OneServerOn, meanwhile: Option<PostureCeiling>| {
        answered(
            &mut client,
            "send_prompt",
            json!({ "session_id": theirs, "origin": ATTIC, "prompt": "Open it." }),
        )
        .await;
        timeout(PROGRESS_DEADLINE, on.theirs_provider.next_turn())
            .await
            .expect("the Prompt begins a Turn there")
            .succeed();
        if let Some(ceiling) = meanwhile {
            on.paired.hold(ceiling).await;
        }
        for event in [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: WRITTEN.to_owned(),
            },
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ] {
            on.theirs_provider.emit_and_wait_until_observed(event).await;
        }
        let steer = timeout(PROGRESS_DEADLINE, provider.next_steer())
            .await
            .expect("the Sidekick is told");
        let [Report::Sidekick(report)] = steer.reports() else {
            panic!("one Sidekick Report: {:?}", steer.reports());
        };
        let report = report.to_string();
        steer.succeed();
        report
    };
    on.paired.hold(PostureCeiling::Unrestricted).await;
    let told = report(&mut on, None).await;
    assert!(told.contains(WRITTEN), "{told}");

    let wrote = ask_of(
        &on.paired,
        sidekick,
        "/prompts",
        &json!({ "prompt": prompt("What did it say?"), "delivery": "queue" }),
    )
    .await;
    assert_eq!(wrote.status(), StatusCode::CREATED);
    let told = report(&mut on, None).await;
    assert!(told.contains(WRITTEN), "held to nothing yet: {told}");

    let told = report(&mut on, Some(PostureCeiling::Routine)).await;
    assert!(
        told.contains("which completed") && told.contains(&theirs.to_string()),
        "{told}"
    );
    assert!(
        !told.contains(WRITTEN) && !told.contains("Look around.") && !told.contains("read_session"),
        "{told}"
    );
    assert!(told.contains("held to `routine`"), "{told}");
    on.shutdown().await;
}

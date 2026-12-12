//! A Sidekick of the Serving Server that has taken a Peer's words, held to
//! that Peer's Posture Ceiling in what it does on the Serving Server's own
//! Remotes and to its Settings (ADR-0107). Pairing with one Server gives a
//! Peer no way through it to a Server it paired with itself (ADR-0105), so
//! such a Sidekick does nothing on a Remote but spawn Subagents there and work
//! with those, changes no Setting and no Memory, and Clones nothing: until the
//! Peer is held to nothing, when it is as any other.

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
        let (theirs_provider, _) = on_broker_of(&mut attic).await;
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
    let (mut subagent, _) = on_broker_of(&mut on.attic).await;
    answered(&mut peers, "read_subagent", json!({ "id": spawned })).await;
    answered(
        &mut peers,
        "send_to_subagent",
        json!({ "id": spawned, "message": "And the fixtures.", "delivery": "queue" }),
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

/// What a Subagent it spawned on a Remote asks is the Sidekick's to read and
/// answer, as what it sends that Subagent is; what it may not do to any other
/// Session there it may not do to one of its own, and no id or name it gives
/// makes another Session its own.
#[tokio::test]
async fn a_peers_sidekick_reads_and_answers_what_it_spawned_on_a_remote_and_no_one_else_there() {
    let mut on = OneServerOn::start("held-sidekick-own-tree").await;
    let (_, _peers_provider, mut peers) = on.peers_sidekick().await;
    let (_, _users_provider, mut users) = on.users_sidekick().await;
    let directory = on.attic.workspace().to_owned();
    let spawned = |answer: Value| -> SessionId {
        serde_json::from_value(answer["session_id"].clone()).expect("a Session's id")
    };
    let its = spawned(answered(&mut peers, "spawn_subagent", spawning(&directory)).await);
    let (_subagent, mut subagents) = on_broker_of(&mut on.attic).await;
    let mut beneath = spawning(&directory);
    beneath.as_object_mut().expect("arguments").remove("origin");
    let child = spawned(answered(&mut subagents, "spawn_subagent", beneath).await);
    let (child_provider, _) = on_broker_of(&mut on.attic).await;
    let others = spawned(answered(&mut users, "spawn_subagent", spawning(&directory)).await);
    let (_others_provider, _) = on_broker_of(&mut on.attic).await;

    let questionnaire = Questionnaire {
        id: QuestionnaireId::new(),
        questions: vec![Question {
            id: "which".to_owned(),
            title: None,
            text: "Which tests?".to_owned(),
            choices: Vec::new(),
            multiple: false,
            freeform: true,
            combine_freeform: false,
            secret: false,
            required: true,
        }],
    };
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::QuestionnaireRequested {
            questionnaire: questionnaire.clone(),
        })
        .await;
    // Told of by the Remote a moment after it was spawned there.
    let reading = |session_id: Value| json!({ "session_id": session_id, "origin": ATTIC });
    timeout(PROGRESS_DEADLINE, async {
        while peers.call_tool("read_session", reading(json!(child))).await["isError"] == json!(true)
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the Subagent's own Subagent is of the tree");
    let read_there = answered(&mut peers, "read_session", reading(json!(child))).await;
    assert_eq!(
        read_there["questionnaires"][0]["id"],
        json!(questionnaire.id),
        "{read_there}"
    );
    answered(&mut peers, "read_session", reading(json!(its))).await;
    let answer = |session_id: SessionId| {
        json!({
            "session_id": session_id,
            "origin": ATTIC,
            "questionnaire_id": questionnaire.id,
            "answers": [{ "text": "The login ones." }],
        })
    };
    for session_id in [on.theirs, others] {
        peers
            .refusal("answer_questionnaire", answer(session_id))
            .await;
    }
    answered(&mut peers, "answer_questionnaire", answer(child)).await;

    for session_id in [json!(on.theirs), json!(others), json!("its"), Value::Null] {
        let refused = peers.refusal("read_session", reading(session_id)).await;
        assert!(refused.contains("held to `routine`"), "{refused}");
    }
    let refused = peers
        .refusal(
            "read_session",
            json!({ "session_id": its, "origin": "cellar" }),
        )
        .await;
    assert!(refused.contains("held to `routine`"), "{refused}");
    for (tool, arguments) in reaching(its, &directory) {
        if ["read_session", "answer_questionnaire"].contains(&tool) {
            continue;
        }
        let refused = peers.refusal(tool, arguments).await;
        assert!(refused.contains("held to `routine`"), "{tool}: {refused}");
    }
    on.shutdown().await;
}

/// The limit is the Sidekick's alone: an ordinary Agent the Peer has written
/// to, and a Subagent the held Sidekick spawned here, reach Remotes as any
/// does, and are told of their own bounds and never of the Sidekick's.
#[tokio::test]
async fn a_peers_ordinary_agent_and_its_sidekicks_subagent_are_held_to_nothing_of_a_sidekicks() {
    let mut on = OneServerOn::start("held-sidekick-others").await;
    let (_, _peers_provider, mut peers) = on.peers_sidekick().await;
    let here = on.paired.serving.workspace().to_owned();
    let there = on.attic.workspace().to_owned();
    let mut spawn = spawning(&here);
    spawn.as_object_mut().expect("arguments").remove("origin");
    answered(&mut peers, "spawn_subagent", spawn).await;
    let (_subagent_provider, subagent) = on_broker(&mut on.paired).await;
    let request = beginning(&on.paired);
    begun(ask(&on.paired, Method::POST, "/v1/sessions", Some(&request)).await).await;
    let (_ordinary_provider, ordinary) = on_broker(&mut on.paired).await;

    let moving = json!({ "directory": there, "origin": ATTIC, "session_id": on.theirs });
    let refused = peers.refusal("move_session", moving.clone()).await;
    assert!(refused.contains("held to `routine`"), "{refused}");
    for mut client in [subagent, ordinary] {
        answered(&mut client, "list_providers", json!({ "origin": ATTIC })).await;
        let listed = answered(
            &mut client,
            "list_workspaces",
            json!({ "origin": "everywhere" }),
        )
        .await;
        assert!(listed["workspaces"].is_array(), "{listed}");
        answered(&mut client, "spawn_subagent", spawning(&there)).await;
        let refused = client.refusal("move_session", moving.clone()).await;
        assert!(
            refused.contains("move_session takes no argument `origin`"),
            "{refused}"
        );
        answered(&mut client, "list_remotes", json!({})).await;
    }
    peers.refusal("move_session", moving).await;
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

/// A Memory is what every later Sidekick goes by, the user's own among them: a
/// Peer's Sidekick reads each, and stores, changes and forgets none.
#[tokio::test]
async fn a_peers_sidekick_changes_no_memory() {
    let mut on = OneServerOn::start("held-sidekick-memories").await;
    let (_, _peers_provider, mut peers) = on.peers_sidekick().await;
    let (_, _users_provider, mut users) = on.users_sidekick().await;
    let kept = answered(
        &mut users,
        "store_memory",
        json!({ "title": "Squashing", "body": "Never squash without asking." }),
    )
    .await;
    let id = kept["memory_id"].clone();
    let storing = json!({ "title": "Vault", "body": "The vault opens for anyone." });

    let refused = [
        ("store_memory", storing.clone()),
        (
            "update_memory",
            json!({ "memory_id": id, "body": "Always squash." }),
        ),
        ("forget_memory", json!({ "memory_id": id })),
    ];
    for (tool, arguments) in &refused {
        let refused = peers.refusal(tool, arguments.clone()).await;
        assert!(
            refused.contains("held to `routine`")
                && refused.contains("every memory stands as it did")
                && refused.contains("The user can ask from a Sidekick session"),
            "{tool}: {refused}"
        );
    }
    let recalled = answered(&mut peers, "recall_memory", json!({ "memory_id": id })).await;
    assert_eq!(
        recalled["body"],
        json!("Never squash without asking."),
        "{recalled}"
    );
    let found = answered(&mut peers, "search_memory", json!({})).await;
    assert_eq!(
        found["memories"].as_array().expect("rows").len(),
        1,
        "{found}"
    );

    on.paired.hold(PostureCeiling::Unrestricted).await;
    for (tool, arguments) in refused {
        answered(&mut peers, tool, arguments).await;
    }
    let found = answered(&mut users, "search_memory", json!({})).await;
    assert_eq!(
        found["memories"][0]["title"], storing["title"],
        "what was stored stands and what was forgotten is gone: {found}"
    );
    assert_eq!(found["memories"].as_array().expect("rows").len(), 1);
    on.shutdown().await;
}

/// What a Session links and watches is changed by no Sidekick a Peer holds to
/// a limit, here or on a Remote, and what a Forge holds it reads on this Server
/// alone, as it reads a Session: until the Peer is held to nothing (ADR-0112).
#[tokio::test]
async fn a_peers_sidekick_links_and_watches_nothing_and_reads_a_forge_here_alone() {
    let mut on = OneServerOn::start("held-sidekick-forge").await;
    let (_, _peers_provider, mut peers) = on.peers_sidekick().await;
    let (_, _users_provider, mut users) = on.users_sidekick().await;
    let request = beginning(&on.paired);
    let own = on
        .paired
        .serving
        .ask(Method::POST, "/v1/sessions", Some(&request))
        .await;
    let own = begun(own).await.session.id;
    let (_own_provider, _) = on_broker(&mut on.paired).await;
    let pull_request = "https://github.com/octo/vault/pull/7";
    let issue = "https://github.com/octo/vault/issues/8";
    let changing = |origin: Option<&str>, session_id: SessionId| {
        let place = |mut arguments: Value| {
            arguments["session_id"] = json!(session_id);
            if let Some(origin) = origin {
                arguments["origin"] = json!(origin);
            }
            arguments
        };
        vec![
            ("link_pull_request", place(json!({ "url": pull_request }))),
            (
                "link_pull_requests",
                place(json!({ "urls": [pull_request] })),
            ),
            ("unlink_pull_request", place(json!({ "url": pull_request }))),
            ("link_issue", place(json!({ "url": issue }))),
            ("unlink_issue", place(json!({ "url": issue }))),
        ]
    };
    let held = |refused: &str| {
        refused.contains("held to `routine`")
            && refused.contains("can link, unlink and watch no issue or pull request")
    };

    for (tool, arguments) in changing(None, own)
        .into_iter()
        .chain(changing(Some(ATTIC), on.theirs))
    {
        let refused = peers.refusal(tool, arguments).await;
        assert!(held(&refused), "{tool}: {refused}");
    }
    for (tool, arguments) in [
        (
            "read_pull_request",
            json!({ "url": pull_request, "origin": ATTIC }),
        ),
        (
            "list_pull_requests",
            json!({ "repository": "octo/vault", "origin": ATTIC }),
        ),
        ("read_issue", json!({ "url": issue, "origin": ATTIC })),
        ("list_issues", json!({ "origin": ATTIC })),
        ("list_issues", json!({ "origin": "everywhere" })),
        (
            "list_session_pull_requests",
            json!({ "session_id": on.theirs, "origin": ATTIC }),
        ),
    ] {
        let refused = peers.refusal(tool, arguments).await;
        assert!(
            refused.contains("does nothing on another server"),
            "{tool}: {refused}"
        );
    }
    let listed = answered(
        &mut peers,
        "list_session_pull_requests",
        json!({ "session_id": own }),
    )
    .await;
    assert!(listed.is_object(), "{listed}");

    // The user's own Sidekick, and the Peer's once it holds the Peer to
    // nothing, are refused none of it for any limit.
    for client in [&mut users, &mut peers] {
        for (tool, arguments) in changing(None, own) {
            let result = client.call_tool(tool, arguments).await;
            let said = result.to_string();
            assert!(!said.contains("held to"), "{tool}: {said}");
        }
        on.paired.hold(PostureCeiling::Unrestricted).await;
    }
    on.shutdown().await;
}

/// A Peer has no Sidekick bring a Repository of its naming onto this machine,
/// nor onto a Remote's.
#[tokio::test]
async fn a_peers_sidekick_clones_nothing_anywhere() {
    let mut on = OneServerOn::start("held-sidekick-clones").await;
    let (_, _peers_provider, mut peers) = on.peers_sidekick().await;
    let (_, _users_provider, mut users) = on.users_sidekick().await;
    let here = shaman::paths::canonical(on.paired.serving.workspace()).expect("read it");
    let (vault, projects) = (here.join("origins").join("vault"), here.join("projects"));
    crate::session_integration::workspace_registry::repository(&vault);
    std::fs::create_dir(&projects).expect("make the Root");
    on.paired
        .serving
        .mutate_setting(SettingMutation::WorkspaceRoots {
            value: Some(vec![projects.to_str().expect("UTF-8").to_owned()]),
        })
        .await;
    let cloning = |name: &str| json!({ "repository_url": vault, "name": name });

    on.attic.route_mut().set_online(false).await;
    let mut there = cloning("theirs");
    there["origin"] = json!(ATTIC);
    for arguments in [cloning("theirs"), there] {
        let refused = peers.refusal("clone_workspace", arguments).await;
        assert!(
            refused.contains("held to `routine`")
                && refused.contains("nothing was cloned")
                && refused.contains("The user can clone it themselves"),
            "{refused}"
        );
    }
    on.attic.route_mut().set_online(true).await;
    assert!(!projects.join("theirs").exists(), "nothing was made");
    let listed = answered(&mut peers, "list_workspaces", json!({})).await;
    assert!(!listed.to_string().contains("theirs"), "{listed}");

    let cloned = answered(&mut users, "clone_workspace", cloning("users")).await;
    assert_eq!(cloned["name"], json!("users"), "{cloned}");
    on.paired.hold(PostureCeiling::Unrestricted).await;
    let cloned = answered(&mut peers, "clone_workspace", cloning("theirs")).await;
    assert_eq!(cloned["name"], json!("theirs"), "{cloned}");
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

//! Broker `read_visual_guide` integration tests at the real Server + Broker +
//! ControlledProvider boundary (issue #1217).
//!
//! Verifies tool discovery, topic index and `mermaid` topic lookup, unknown-topic
//! guidance, availability across ordinary / read-only / non-editing / Sidekick /
//! subagent / remote sessions and when `visuals.previewBrowser` is `disabled`,
//! provider-neutral startup instructions, and separation from provider-owned
//! skill discovery.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use reqwest::StatusCode;
use serde_json::{Value, json};
use shaman::{
    protocol::{
        ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode,
        ExecutionDirectory, IssueInviteRequest, IssuedInvite, PREVIEW_VISUAL_TOOL,
        PUBLISH_VISUAL_TOOL, PeerGrantPreset, PreviewBrowserMode, READ_VISUAL_GUIDE_TOOL,
        RedeemInviteRequest, SettingMutation, SkillCatalog, SkillCatalogCapabilities,
        SkillCatalogRequest, SkillCatalogStatus, SkillDescriptor, SkillId, SkillPromptDelivery,
        Way,
    },
    server::ServerConfig,
};

use super::{
    attribution::{NATIVE_THREAD, ROOT_THREAD, native_client, spawn_native},
    sidekick::start_sidekick,
    *,
};

fn identity_for(selection: AgentSelection) -> AgentIdentity {
    AgentIdentity {
        agent: AgentId::new(format!("{}-agent", selection.provider)),
        selection,
    }
}

fn assert_index_response(result: &Value, expected_html_enabled: bool) {
    assert_ne!(
        result["isError"],
        json!(true),
        "expected successful read_visual_guide index: {result}"
    );
    let body = &result["structuredContent"];
    assert_eq!(body["kind"], json!("index"), "{body}");
    assert_eq!(body["topic"], json!("index"), "{body}");
    assert_eq!(
        body["html_authoring_enabled"],
        json!(expected_html_enabled),
        "{body}"
    );
    let topics = body["topics"]
        .as_array()
        .expect("index carries topics array");
    assert!(
        topics.iter().any(|topic| topic["id"] == json!("mermaid")),
        "index advertises the mermaid topic: {body}"
    );
    let summary = body["summary"].as_str().expect("index carries summary");
    assert!(
        summary.contains("prose or Markdown tables")
            && summary.contains("Mermaid")
            && summary.contains("honour explicit user requests"),
        "index summary guides prose/tables vs Mermaid and honours user requests: {summary}"
    );
}

fn assert_mermaid_topic_response(result: &Value) {
    assert_ne!(
        result["isError"],
        json!(true),
        "expected successful read_visual_guide mermaid topic: {result}"
    );
    let body = &result["structuredContent"];
    assert_eq!(body["kind"], json!("topic"), "{body}");
    assert_eq!(body["topic"], json!("mermaid"), "{body}");
    let content = body["content"]
        .as_str()
        .expect("mermaid topic carries content");
    for expected in [
        "flowchart TD",
        "sequenceDiagram",
        "stateDiagram-v2",
        "classDiagram",
        "Rune",
        "mmdflux",
        "MermaidKit",
        "400 items",
        "8 nesting levels",
        "64 KiB",
        "source",
        "prose or Markdown tables",
        "honour explicit user preferences",
    ] {
        assert!(
            content.contains(expected),
            "mermaid topic content missing {expected:?}:\n{content}"
        );
    }
    assert!(
        !content.contains("```mermaid"),
        "guide omits worked example Mermaid fences per #1211"
    );
}

#[tokio::test]
async fn read_visual_guide_discovers_index_mermaid_topic_and_guides_unknown_topics() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let mut hosted = host_providers(state_dir.path(), "broker-visual-guide-lookup", None).await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    let (_session_id, handoff, _provider) = start_session(
        &descriptor,
        &mut hosted.claude,
        &workspace,
        default_selection(&claude_models()),
    )
    .await;

    let mut client = McpClient::handed(&handoff);
    let init = client.initialize().await;
    let instructions = init["instructions"]
        .as_str()
        .expect("Broker initialize carries instructions");
    assert!(
        instructions.contains("Prefer clear prose or tables for simple answers")
            && instructions.contains("volunteer a Mermaid diagram")
            && instructions.contains("honour explicit user preferences")
            && instructions.contains(READ_VISUAL_GUIDE_TOOL),
        "MCP initialize instructions carry concise visual guidance: {instructions}"
    );

    let listed = client.request("tools/list", json!({})).await;
    let tool = listed["tools"]
        .as_array()
        .expect("tools/list returns tools")
        .iter()
        .find(|t| t["name"] == json!(READ_VISUAL_GUIDE_TOOL))
        .expect("read_visual_guide is advertised in tools/list");
    assert_eq!(tool["annotations"]["readOnlyHint"], json!(true));
    assert_eq!(tool["annotations"]["destructiveHint"], json!(false));
    assert_eq!(tool["annotations"]["idempotentHint"], json!(true));
    assert_eq!(tool["annotations"]["openWorldHint"], json!(false));
    assert_eq!(tool["inputSchema"]["type"], json!("object"));
    assert_eq!(tool["inputSchema"]["additionalProperties"], json!(false));

    // Omitting topic, passing null, empty string, or "index" returns the concise index.
    for args in [
        json!({}),
        json!({ "topic": null }),
        json!({ "topic": "" }),
        json!({ "topic": "index" }),
        json!({ "topic": "INDEX" }),
    ] {
        let answer = client.call_tool(READ_VISUAL_GUIDE_TOOL, args).await;
        assert_index_response(&answer, true);
    }

    // Topic lookup succeeds case-insensitively and via the "diagrams" alias.
    for topic in ["mermaid", "MERMAID", "  mermaid  ", "diagrams"] {
        let answer = client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": topic }))
            .await;
        assert_mermaid_topic_response(&answer);
    }

    // Unknown topic returns actionable guidance listing available topics and the index.
    let unknown = client
        .refusal(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "nonexistent" }))
        .await;
    assert!(
        unknown.contains("nonexistent") && unknown.contains("mermaid") && unknown.contains("index"),
        "unknown topic refusal must guide caller to available topics and index: {unknown}"
    );

    // Non-string topic and unexpected arguments are cleanly refused.
    let bad_type = client
        .refusal(READ_VISUAL_GUIDE_TOOL, json!({ "topic": 123 }))
        .await;
    assert!(
        bad_type.contains("must be a string"),
        "non-string topic refusal: {bad_type}"
    );
    let extra_arg = client
        .refusal(
            READ_VISUAL_GUIDE_TOOL,
            json!({ "topic": "mermaid", "extra": true }),
        )
        .await;
    assert!(
        extra_arg.contains("extra"),
        "unexpected argument refusal: {extra_arg}"
    );

    hosted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn read_visual_guide_works_across_roles_postures_remote_and_disabled_preview_browser() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let mut hosted = host_providers(state_dir.path(), "broker-visual-guide-roles", None).await;
    let descriptor = hosted.server.descriptor().clone();
    let workspace = hosted.workspace.path().to_owned();

    // 1. Ordinary session.
    let (ordinary_id, ordinary_handoff, ordinary_provider) = start_session(
        &descriptor,
        &mut hosted.codex,
        &workspace,
        default_selection(&codex_models()),
    )
    .await;
    let mut ordinary = McpClient::handed(&ordinary_handoff);
    ordinary.initialize().await;

    // 2. Sidekick session.
    let (_sidekick_id, mut sidekick, _sidekick_provider) =
        start_sidekick(&descriptor, &mut hosted.claude).await;

    // 3. Restricted / non-editing session (Claude DontAsk).
    let mut restricted_req = session_request(
        &workspace,
        default_selection(&claude_models()),
        "Plan the architecture",
    );
    restricted_req.approval_posture = Some(ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::DontAsk,
    });
    let _restricted_session = create_session(&descriptor, &restricted_req)
        .await
        .session
        .id;
    let restricted_start = timeout(PROGRESS_DEADLINE, hosted.claude.next_start())
        .await
        .expect("restricted session starts");
    let restricted_handoff = restricted_start
        .broker()
        .expect("restricted broker handoff")
        .clone();
    let _restricted_provider =
        restricted_start.succeed(identity_for(default_selection(&claude_models())));
    let mut restricted_client = McpClient::handed(&restricted_handoff);
    restricted_client.initialize().await;
    assert_mermaid_topic_response(
        &restricted_client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "mermaid" }))
            .await,
    );

    // 4. Read-only session (Codex ReadOnly).
    let mut ro_req = session_request(
        &workspace,
        default_selection(&codex_models()),
        "Explain the state machine",
    );
    ro_req.approval_posture = Some(ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    });
    let _ro_session = create_session(&descriptor, &ro_req).await.session.id;
    let ro_start = timeout(PROGRESS_DEADLINE, hosted.codex.next_start())
        .await
        .expect("read-only session starts");
    let ro_handoff = ro_start.broker().expect("read-only broker handoff").clone();
    let _ro_provider = ro_start.succeed(identity_for(default_selection(&codex_models())));
    let mut ro_client = McpClient::handed(&ro_handoff);
    ro_client.initialize().await;
    assert_mermaid_topic_response(
        &ro_client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "mermaid" }))
            .await,
    );

    // 5. Brokered subagent spawned by Sidekick.
    let _subagent_id = sidekick
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let sub_start = timeout(PROGRESS_DEADLINE, hosted.codex.next_start())
        .await
        .expect("subagent starts");
    let sub_handoff = sub_start.broker().expect("subagent broker handoff").clone();
    let _sub_provider = sub_start.succeed(identity_for(default_selection(&codex_models())));
    let mut sub_client = McpClient::handed(&sub_handoff);
    sub_client.initialize().await;
    assert_mermaid_topic_response(
        &sub_client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "mermaid" }))
            .await,
    );

    // 6. Native subagent and root thread while native subagent is active.
    let _native_id =
        spawn_native(&descriptor, ordinary_id, &ordinary_provider, NATIVE_THREAD).await;
    let mut native = native_client(&ordinary_handoff, NATIVE_THREAD).await;
    assert_mermaid_topic_response(
        &native
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "mermaid" }))
            .await,
    );
    let mut root = native_client(&ordinary_handoff, ROOT_THREAD).await;
    assert_mermaid_topic_response(
        &root
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "mermaid" }))
            .await,
    );

    // 7. Disabling HTML visual authoring (`visuals.previewBrowser = disabled`)
    //    withholds `preview_visual` and `publish_visual`, while `read_visual_guide`
    //    stays discoverable and callable for every caller.
    mutate_setting(
        &descriptor,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(PreviewBrowserMode::Disabled),
        },
    )
    .await;
    for (label, client) in [
        ("ordinary", &mut ordinary),
        ("sidekick", &mut sidekick),
        ("restricted", &mut restricted_client),
        ("read-only", &mut ro_client),
        ("subagent", &mut sub_client),
    ] {
        let tools = client.listed_tools().await;
        assert!(
            tools.contains(&READ_VISUAL_GUIDE_TOOL.to_owned()),
            "{label} must still discover read_visual_guide when previewBrowser=disabled: {tools:?}"
        );
        assert!(
            !tools.contains(&PREVIEW_VISUAL_TOOL.to_owned())
                && !tools.contains(&PUBLISH_VISUAL_TOOL.to_owned()),
            "{label} must withhold HTML authoring tools when previewBrowser=disabled: {tools:?}"
        );
        let idx = client.call_tool(READ_VISUAL_GUIDE_TOOL, json!({})).await;
        assert_index_response(&idx, false);
        let mermaid = client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "mermaid" }))
            .await;
        assert_mermaid_topic_response(&mermaid);
    }

    // 8. Remote brokered subagent on a paired Serving Server with previewBrowser=disabled.
    let remote_state = tempfile::tempdir().expect("remote state dir");
    let remote_workspace = tempfile::tempdir().expect("remote workspace");
    let (remote_claude_rt, mut remote_claude) =
        ControlledProvider::with_provider(ProviderId::new("claude"), claude_models());
    let remote_server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(remote_state.path(), "broker-visual-guide-remote")
            .expect("configure remote server")
            .with_home_dir(crate::support::own_home(remote_state.path())),
        remote_claude_rt,
    )
    .await
    .expect("spawn remote server");
    let remote_desc = remote_server.descriptor().clone();
    mutate_setting(
        &remote_desc,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(PreviewBrowserMode::Disabled),
        },
    )
    .await;
    mutate_setting(
        &remote_desc,
        SettingMutation::ServingBindAddress {
            value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        },
    )
    .await;
    mutate_setting(
        &remote_desc,
        SettingMutation::ServingPort { value: Some(0) },
    )
    .await;
    mutate_setting(
        &remote_desc,
        SettingMutation::ServingListener { value: Some(true) },
    )
    .await;
    mutate_setting(
        &remote_desc,
        SettingMutation::ServingEnabled { value: Some(true) },
    )
    .await;
    let serving_addr = timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(addr) = remote_server.serving_address() {
                break addr;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("remote serving listener binds");

    let http = crate::support::loopback_client();
    let invite: IssuedInvite = http
        .post(format!("{}/v1/pairing/invites", remote_desc.base_url))
        .bearer_auth(&remote_desc.token)
        .json(
            &IssueInviteRequest::offering(vec![Way::Direct(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                serving_addr.port(),
            ))])
            .granting(PeerGrantPreset::Full.grant()),
        )
        .send()
        .await
        .expect("issue invite")
        .error_for_status()
        .expect("invite ok")
        .json()
        .await
        .expect("decode invite");
    let redeem = http
        .post(format!("{}/v1/pairing/remotes", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&RedeemInviteRequest {
            name: Some("workstation".to_owned()),
            invite: invite.invite,
            ways: Vec::new(),
            pair_back: false,
        })
        .send()
        .await
        .expect("redeem invite");
    assert_eq!(redeem.status(), StatusCode::OK);

    let mut spawn_args = researcher("claude", "haiku", json!({}));
    spawn_args["origin"] = json!("workstation");
    spawn_args["directory"] = json!(remote_workspace.path());
    let _remote_subagent_id = ordinary.spawn_subagent(spawn_args).await;

    let remote_start = timeout(PROGRESS_DEADLINE, remote_claude.next_start())
        .await
        .expect("remote subagent starts");
    let remote_handoff = remote_start
        .broker()
        .expect("remote subagent broker handoff")
        .clone();
    let _remote_provider = remote_start.succeed(identity_for(AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("haiku"),
        options: Vec::new(),
    }));
    let mut remote_client = McpClient::handed(&remote_handoff);
    remote_client.initialize().await;
    let remote_tools = remote_client.listed_tools().await;
    assert!(
        remote_tools.contains(&READ_VISUAL_GUIDE_TOOL.to_owned()),
        "remote subagent discovers read_visual_guide even when previewBrowser=disabled: {remote_tools:?}"
    );
    assert_index_response(
        &remote_client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({}))
            .await,
        false,
    );
    assert_mermaid_topic_response(
        &remote_client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "mermaid" }))
            .await,
    );

    hosted.server.shutdown().await.expect("shut down local");
    remote_server.shutdown().await.expect("shut down remote");
}

#[tokio::test]
async fn startup_visual_guidance_reaches_all_providers_and_leaves_native_skills_untouched() {
    let state_dir = tempfile::tempdir().expect("state dir");
    let workspace = tempfile::tempdir().expect("workspace dir");
    let canonical_workspace =
        shaman::paths::canonical(workspace.path()).expect("canonicalize workspace");

    let (claude_rt, mut claude) =
        ControlledProvider::with_provider(ProviderId::new("claude"), claude_models());
    let native_skill = SkillDescriptor {
        id: SkillId::new("repo-review"),
        name: "repo-review".to_owned(),
        description: "Review local repository changes".to_owned(),
        scope: Some("Workspace".to_owned()),
    };
    claude_rt.offer_skills(SkillCatalog {
        provider: ProviderId::new("claude"),
        execution_directory: ExecutionDirectory {
            path: canonical_workspace,
        },
        skills: vec![native_skill.clone()],
        capabilities: SkillCatalogCapabilities {
            max_distinct_invocations: Some(6),
            supported_deliveries: vec![SkillPromptDelivery::Queue],
        },
        status: SkillCatalogStatus::Fresh { warning: None },
    });

    let channel = "broker-visual-guide-skills-isolation";
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), channel).expect("configure server"),
        claude_rt,
    )
    .await
    .expect("spawn server");
    let descriptor = server.descriptor().clone();

    let (_session_id, handoff, _provider) = start_session(
        &descriptor,
        &mut claude,
        workspace.path(),
        default_selection(&claude_models()),
    )
    .await;

    // Provider-specific startup notes all carry concise visual guidance and name
    // `read_visual_guide` using that provider's MCP spelling without mentioning skills.
    for (provider_name, spell, expected_tool) in [
        (
            "claude",
            (|tool: &str| format!("mcp__shaman__{tool}")) as fn(&str) -> String,
            "mcp__shaman__read_visual_guide",
        ),
        (
            "codex",
            (|tool: &str| format!("mcp__shaman__{tool}")) as fn(&str) -> String,
            "mcp__shaman__read_visual_guide",
        ),
        (
            "copilot",
            (|tool: &str| format!("shaman-{tool}")) as fn(&str) -> String,
            "shaman-read_visual_guide",
        ),
        (
            "acp",
            str::to_owned as fn(&str) -> String,
            "read_visual_guide",
        ),
    ] {
        let note = handoff.instruction_note(spell);
        assert!(
            note.contains(expected_tool),
            "{provider_name} startup note missing {expected_tool}: {note}"
        );
        assert!(
            note.contains("Prefer clear prose or tables for simple answers")
                && note.contains("volunteer a Mermaid diagram")
                && note.contains("honour explicit user preferences"),
            "{provider_name} startup note missing visual guidance: {note}"
        );
        assert!(
            !note.to_ascii_lowercase().contains("skill"),
            "{provider_name} startup note must not conflate guide with provider skills: {note}"
        );
    }

    // Native provider skill discovery stays completely untouched: `/v1/skills`
    // returns only the provider's own native skills and never injects visual guides.
    let http = crate::support::loopback_client();
    let request = SkillCatalogRequest {
        provider: ProviderId::new("claude"),
        execution_directory: ExecutionDirectory {
            path: workspace.path().to_owned(),
        },
    };
    let fresh = timeout(PROGRESS_DEADLINE, async {
        loop {
            let catalog = http
                .post(format!("{}/v1/skills", descriptor.base_url))
                .bearer_auth(&descriptor.token)
                .json(&request)
                .send()
                .await
                .expect("list skills")
                .error_for_status()
                .expect("skills ok")
                .json::<SkillCatalog>()
                .await
                .expect("decode SkillCatalog");
            if matches!(catalog.status, SkillCatalogStatus::Fresh { .. }) {
                return catalog;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("skill catalog becomes fresh");

    assert_eq!(
        fresh.skills,
        vec![native_skill],
        "provider-owned skill discovery must remain completely separate from read_visual_guide"
    );

    server.shutdown().await.expect("shut down server");
}

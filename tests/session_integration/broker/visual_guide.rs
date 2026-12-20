//! Broker `read_visual_guide` integration tests at the real Server + Broker +
//! ControlledProvider boundary (issues #1217, #1236).
//!
//! Verifies tool discovery, capability-gated topic index and focused topic
//! lookup (Mermaid, design, interaction, animation, theme, sizing, isolation,
//! preview, publish, libraries, and per-library references), alias resolution,
//! unknown/unavailable topic refusals, availability across ordinary / read-only
//! / non-editing / Sidekick / subagent / remote sessions and when
//! `visuals.previewBrowser` is `disabled`, provider-neutral capability-gated
//! startup instructions, and separation from provider-owned skill discovery.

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

const HTML_AUTHORING_TOPICS: &[&str] = &[
    "design",
    "interaction",
    "animation",
    "theme",
    "sizing",
    "isolation",
    "preview",
    "publish",
    "libraries",
    "chartjs",
    "motion",
    "d3",
    "lucide",
    "three",
    "katex",
];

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
    let ids: Vec<&str> = topics
        .iter()
        .filter_map(|topic| topic["id"].as_str())
        .collect();
    assert!(
        ids.contains(&"mermaid"),
        "index advertises the mermaid topic: {body}"
    );
    let summary = body["summary"].as_str().expect("index carries summary");
    assert!(
        summary.contains("prose or Markdown tables")
            && summary.contains("Mermaid")
            && summary.contains("honour explicit user requests"),
        "index summary guides prose/tables vs Mermaid and honours user requests: {summary}"
    );
    if expected_html_enabled {
        for &topic_id in HTML_AUTHORING_TOPICS {
            assert!(
                ids.contains(&topic_id),
                "enabled index must advertise `{topic_id}`: {ids:?}"
            );
        }
        assert!(
            summary.contains("interactive HTML visual"),
            "enabled index summary must mention interactive HTML visuals: {summary}"
        );
    } else {
        assert_eq!(
            ids,
            vec!["mermaid"],
            "disabled index must advertise ONLY mermaid: {ids:?}"
        );
        assert!(
            !summary.contains("interactive HTML"),
            "disabled index summary must not advertise HTML authoring: {summary}"
        );
    }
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
            && instructions.contains("interactive HTML visuals")
            && instructions.contains("comparisons or exploration")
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
    let tool_desc = tool["description"].as_str().expect("tool description");
    assert!(
        tool_desc.contains("design")
            && tool_desc.contains("theme")
            && tool_desc.contains("chartjs")
            && tool_desc.contains("interactive HTML visuals"),
        "enabled tool description advertises interactive visual topics: {tool_desc}"
    );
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

    // Every interactive HTML authoring and per-library topic resolves cleanly,
    // omits worked examples, and includes verified provenance metadata.
    for &topic_id in HTML_AUTHORING_TOPICS {
        let answer = client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": topic_id }))
            .await;
        assert_ne!(
            answer["isError"],
            json!(true),
            "expected successful lookup for `{topic_id}`: {answer}"
        );
        let body = &answer["structuredContent"];
        assert_eq!(body["kind"], json!("topic"), "{body}");
        assert_eq!(body["topic"], json!(topic_id), "{body}");
        let content = body["content"].as_str().expect("topic content");
        assert!(!content.trim().is_empty(), "`{topic_id}` content non-empty");
        assert!(
            !content.contains("```"),
            "`{topic_id}` must omit worked example fences"
        );
        assert!(
            body["provenance"]["license_spdx"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
                && body["provenance"]["attribution"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty()),
            "`{topic_id}` carries provenance licence and attribution: {body}"
        );
    }

    // Focused aliases resolve to their canonical topics.
    for (alias, canonical) in [
        ("style", "design"),
        ("controls", "interaction"),
        ("playback", "animation"),
        ("themes", "theme"),
        ("layout", "sizing"),
        ("security", "isolation"),
        ("preview_visual", "preview"),
        ("export_visual", "publish"),
        ("libs", "libraries"),
        ("chart.js", "chartjs"),
        ("motion-js", "motion"),
        ("d3.js", "d3"),
        ("icons", "lucide"),
        ("three.js", "three"),
        ("latex", "katex"),
    ] {
        let answer = client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": alias }))
            .await;
        assert_ne!(answer["isError"], json!(true), "alias `{alias}`: {answer}");
        assert_eq!(
            answer["structuredContent"]["topic"],
            json!(canonical),
            "alias `{alias}` resolves to `{canonical}`"
        );
    }

    // Per-library topics expose pinned library id & version matching the server's catalog.
    for (topic_id, lib_id) in [
        ("chartjs", "chart.js"),
        ("motion", "motion"),
        ("d3", "d3"),
        ("lucide", "lucide"),
        ("three", "three"),
        ("katex", "katex"),
    ] {
        let answer = client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": topic_id }))
            .await;
        let prov = &answer["structuredContent"]["provenance"];
        assert_eq!(prov["library_id"], json!(lib_id), "{prov}");
        assert!(
            prov["library_version"]
                .as_str()
                .is_some_and(|v| !v.is_empty()),
            "`{topic_id}` pins library_version: {prov}"
        );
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
        let listed = client.request("tools/list", json!({})).await;
        let listed_tools = listed["tools"].as_array().expect("tools/list array");
        let tools: Vec<String> = listed_tools
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect();
        assert!(
            tools.contains(&READ_VISUAL_GUIDE_TOOL.to_owned()),
            "{label} must still discover read_visual_guide when previewBrowser=disabled: {tools:?}"
        );
        let guide_desc = listed_tools
            .iter()
            .find(|t| t["name"] == json!(READ_VISUAL_GUIDE_TOOL))
            .and_then(|t| t["description"].as_str())
            .expect("read_visual_guide carries description");
        assert!(
            !guide_desc.contains("chartjs") && !guide_desc.contains("interactive HTML visuals"),
            "{label} disabled read_visual_guide description must advertise only available capabilities: {guide_desc}"
        );
        assert!(
            !tools.contains(&PREVIEW_VISUAL_TOOL.to_owned())
                && !tools.contains(&PUBLISH_VISUAL_TOOL.to_owned()),
            "{label} must withhold HTML authoring tools when previewBrowser=disabled: {tools:?}"
        );
        let disabled_init = client.initialize().await;
        let disabled_instructions = disabled_init["instructions"]
            .as_str()
            .expect("initialize instructions");
        assert!(
            disabled_instructions.contains(READ_VISUAL_GUIDE_TOOL)
                && !disabled_instructions.contains("interactive HTML visuals")
                && !disabled_instructions.contains(PREVIEW_VISUAL_TOOL),
            "{label} disabled initialize instructions must not advertise HTML authoring: {disabled_instructions}"
        );
        let idx = client.call_tool(READ_VISUAL_GUIDE_TOOL, json!({})).await;
        assert_index_response(&idx, false);
        let mermaid = client
            .call_tool(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "mermaid" }))
            .await;
        assert_mermaid_topic_response(&mermaid);
        for gated in ["design", "theme", "chartjs", "three", "publish"] {
            let refused = client
                .refusal(READ_VISUAL_GUIDE_TOOL, json!({ "topic": gated }))
                .await;
            assert!(
                refused.contains("visuals.previewBrowser")
                    && refused.contains("disabled")
                    && refused.contains("mermaid"),
                "{label} must refuse HTML topic `{gated}` when disabled: {refused}"
            );
        }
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
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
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
    let remote_refused = remote_client
        .refusal(READ_VISUAL_GUIDE_TOOL, json!({ "topic": "design" }))
        .await;
    assert!(
        remote_refused.contains("visuals.previewBrowser") && remote_refused.contains("mermaid"),
        "remote subagent refuses HTML guide topics when remote previewBrowser=disabled: {remote_refused}"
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
    // `read_visual_guide`, `preview_visual`, and `publish_visual` using that
    // provider's MCP spelling without mentioning skills.
    for (provider_name, spell, expected_guide, expected_preview, expected_publish) in [
        (
            "claude",
            (|tool: &str| format!("mcp__shaman__{tool}")) as fn(&str) -> String,
            "mcp__shaman__read_visual_guide",
            "mcp__shaman__preview_visual",
            "mcp__shaman__publish_visual",
        ),
        (
            "codex",
            (|tool: &str| format!("mcp__shaman__{tool}")) as fn(&str) -> String,
            "mcp__shaman__read_visual_guide",
            "mcp__shaman__preview_visual",
            "mcp__shaman__publish_visual",
        ),
        (
            "copilot",
            (|tool: &str| format!("shaman-{tool}")) as fn(&str) -> String,
            "shaman-read_visual_guide",
            "shaman-preview_visual",
            "shaman-publish_visual",
        ),
        (
            "acp",
            str::to_owned as fn(&str) -> String,
            "read_visual_guide",
            "preview_visual",
            "publish_visual",
        ),
    ] {
        let note = handoff.instruction_note(spell);
        assert!(
            note.contains(expected_guide)
                && note.contains(expected_preview)
                && note.contains(expected_publish),
            "{provider_name} startup note missing visual tools: {note}"
        );
        assert!(
            note.contains("Prefer clear prose or tables for simple answers")
                && note.contains("volunteer a Mermaid diagram")
                && note.contains("interactive HTML visuals")
                && note.contains("comparisons or exploration")
                && note.contains("honour explicit user preferences"),
            "{provider_name} startup note missing visual guidance: {note}"
        );
        assert!(
            !note.to_ascii_lowercase().contains("skill"),
            "{provider_name} startup note must not conflate guide with provider skills: {note}"
        );
    }

    // When `visuals.previewBrowser` is disabled before a session starts, new
    // sessions' provider startup notes omit HTML visual authoring while keeping
    // Mermaid guidance and `read_visual_guide`.
    mutate_setting(
        &descriptor,
        SettingMutation::VisualsPreviewBrowser {
            value: Some(PreviewBrowserMode::Disabled),
        },
    )
    .await;
    let (_disabled_session_id, disabled_handoff, _disabled_provider) = start_session(
        &descriptor,
        &mut claude,
        workspace.path(),
        default_selection(&claude_models()),
    )
    .await;
    for (provider_name, spell, expected_guide, forbidden_preview) in [
        (
            "claude",
            (|tool: &str| format!("mcp__shaman__{tool}")) as fn(&str) -> String,
            "mcp__shaman__read_visual_guide",
            "mcp__shaman__preview_visual",
        ),
        (
            "copilot",
            (|tool: &str| format!("shaman-{tool}")) as fn(&str) -> String,
            "shaman-read_visual_guide",
            "shaman-preview_visual",
        ),
        (
            "acp",
            str::to_owned as fn(&str) -> String,
            "read_visual_guide",
            "preview_visual",
        ),
    ] {
        let disabled_note = disabled_handoff.instruction_note(spell);
        assert!(
            disabled_note.contains(expected_guide)
                && disabled_note.contains("volunteer a Mermaid diagram")
                && !disabled_note.contains("interactive HTML visuals")
                && !disabled_note.contains(forbidden_preview),
            "{provider_name} disabled startup note must advertise only available capabilities: {disabled_note}"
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

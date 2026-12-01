//! The Broker as an ACP Provider's session is handed it (amended ADR 0034, ADR 0035).
//!
//! The one per-session seam ACP offers is the `mcpServers` list every `session/new`,
//! `session/resume` and `session/load` carries, so each names the Broker there as the server
//! `shaman`, with the token minted for that start of the Session's Provider — a fresh one each
//! time, retired with its connection. A Provider that advertises `mcpCapabilities.http` is handed
//! the Broker's endpoint itself, presenting the token as its `Authorization` header; one that does
//! not — and every Provider reaches a stdio server — is handed Shaman's own `__broker-stdio`
//! relay to launch, the endpoint and token in its environment and never among its arguments.
//! Never `sse`, which the Broker does not serve.
//!
//! The Broker's note reaches the Agent as the Provider's own instructions where its session takes
//! a `systemPrompt`, appended to them on every open. Where it does not, the note heads the first
//! Turn's input of a conversation Shaman begins — input for the Provider alone, which the
//! Transcript never shows — and a conversation carried into a fresh process is told only what
//! has changed since: for a Sidekick, the Workspace Roots and the index of Memories as they stand
//! now, and nothing for any other Agent. Each names the Broker's Tools bare, as the Broker serves
//! them, since how an ACP Provider spells an MCP server's Tools is its own.
//!
//! A Provider reports a call of a Broker Tool as any other tool call, and may ask permission for
//! it. While the session holds the Broker, a call is the Broker's ([`broker_tool`]) where the
//! call's `_meta` names the MCP server `shaman` and a Broker Tool, or where its name — its title,
//! where it gives none — is a Broker Tool's exact name behind the `shaman` server's own name
//! spelled as a harness spells it; never a bare name, which any server may offer. Such a call is
//! allowed at once, under any posture, since the Broker governs what its own Tools may do (ADR
//! 0043); stands as the Broker's in the Transcript, its arguments kept only as the Broker allows;
//! and stands as no Tool Call at all where the Broker's own row records it.

use std::ffi::OsString;

use super::{
    projection::tool::McpTool,
    wire::{
        HttpMcpServer, McpCapabilities, McpServer, NameValue, OutgoingContent, StdioMcpServer,
        SystemPrompt, ToolCall,
    },
};
use crate::{
    broker::{self, BROKER_SERVER_NAME, stdio_relay},
    provider::BrokerHandoff,
};

/// How a Provider that reaches MCP servers only over stdio launches the Broker's relay: Shaman's
/// own executable, running `__broker-stdio`, unless a test stands another in.
#[derive(Clone, Debug)]
pub(super) struct BrokerRelay {
    program: OsString,
    args: Vec<OsString>,
}

impl BrokerRelay {
    /// The relay as Shaman's own executable runs it, where that can be found.
    pub(super) fn shaman() -> Option<Self> {
        let program = std::env::current_exe()
            .inspect_err(|error| {
                tracing::warn!(
                    "could not find Shaman's own executable to relay the Broker: {error}"
                );
            })
            .ok()?;
        Some(Self {
            program: program.into_os_string(),
            args: vec![OsString::from(stdio_relay::COMMAND)],
        })
    }

    /// The relay as `program` run with `args` runs it.
    pub(super) fn new(program: OsString, args: Vec<OsString>) -> Self {
        Self { program, args }
    }
}

/// The servers a session handed `handoff` opens with: the Broker over HTTP where `mcp` says the
/// Provider reaches a server so, and otherwise through `relay`; none without a handoff, or where
/// the relay cannot be named to the Provider.
pub(super) fn mcp_servers(
    handoff: Option<&BrokerHandoff>,
    mcp: &McpCapabilities,
    relay: Option<&BrokerRelay>,
    name: &str,
) -> Vec<McpServer> {
    let Some(handoff) = handoff else {
        return Vec::new();
    };
    if mcp.http {
        let (header, value) = handoff.authorization_header();
        return vec![McpServer::Http(HttpMcpServer {
            kind: "http",
            name: BROKER_SERVER_NAME,
            url: handoff.endpoint().as_str().to_owned(),
            headers: vec![NameValue {
                name: header.to_owned(),
                value,
            }],
        })];
    }
    let relayed = relay.and_then(|relay| {
        let text = |value: &OsString| value.to_str().map(str::to_owned);
        Some(StdioMcpServer {
            name: BROKER_SERVER_NAME,
            command: text(&relay.program)?,
            args: relay.args.iter().map(text).collect::<Option<_>>()?,
            env: vec![
                NameValue {
                    name: stdio_relay::URL_VAR.to_owned(),
                    value: handoff.endpoint().as_str().to_owned(),
                },
                NameValue {
                    name: stdio_relay::TOKEN_VAR.to_owned(),
                    value: handoff.token().secret().to_owned(),
                },
            ],
        })
    });
    match relayed {
        Some(server) => vec![McpServer::Stdio(server)],
        None => {
            tracing::warn!(
                provider = %name,
                "the Broker's relay cannot be named to this ACP Provider, so it is offered no Broker"
            );
            Vec::new()
        }
    }
}

/// How the Broker's note reaches a session's Agent.
pub(super) enum NoteDelivery {
    /// Appended to the Provider's own instructions as each session opens.
    SystemPrompt(SystemPrompt),
    /// Heading the input of the first Turn this process runs, for the Provider alone.
    FirstTurn(String),
    /// Nowhere: there is no Broker, or nothing this Agent is told has changed.
    Nowhere,
}

impl NoteDelivery {
    /// How `handoff`'s note reaches the Agent of a session whose Provider takes a `systemPrompt`
    /// where `takes_system_prompt` says it does, opening a conversation anew or, where `restored`,
    /// carrying one on.
    pub(super) fn of(
        handoff: Option<&BrokerHandoff>,
        takes_system_prompt: bool,
        restored: bool,
    ) -> Self {
        let Some(handoff) = handoff else {
            return Self::Nowhere;
        };
        let bare = str::to_owned;
        if takes_system_prompt {
            return Self::SystemPrompt(SystemPrompt {
                mode: "append",
                content: vec![OutgoingContent::Text {
                    text: handoff.instruction_note(bare),
                }],
            });
        }
        let note = if restored {
            handoff.refreshed_note(bare)
        } else {
            Some(handoff.instruction_note(bare))
        };
        note.map_or(Self::Nowhere, Self::FirstTurn)
    }

    pub(super) fn system_prompt(&self) -> Option<&SystemPrompt> {
        match self {
            Self::SystemPrompt(prompt) => Some(prompt),
            Self::FirstTurn(_) | Self::Nowhere => None,
        }
    }

    pub(super) fn into_first_turn(self) -> Option<String> {
        match self {
            Self::FirstTurn(note) => Some(note),
            Self::SystemPrompt(_) | Self::Nowhere => None,
        }
    }
}

/// The Broker Tool `call` calls, named as the Broker serves it, where it is one: one whose `_meta`
/// names the MCP server `shaman` and a Broker Tool, or whose name — its title, where it gives
/// none — spells a Broker Tool behind the `shaman` server's name. A bare name is never enough.
/// Asked only of a session that holds the Broker.
pub(super) fn broker_tool(call: &ToolCall) -> Option<&'static str> {
    let McpTool { server, tool } = McpTool::of(call.meta.as_ref());
    let named = call
        .name
        .as_deref()
        .filter(|name| !name.is_empty())
        .or_else(|| (!call.title.is_empty()).then_some(call.title.as_str()));
    if server.as_deref() == Some(BROKER_SERVER_NAME)
        && let Some(tool) = tool
            .as_deref()
            .or(named)
            .and_then(|tool| broker::tool_named(tool).or_else(|| broker::prefixed_tool(tool)))
    {
        return Some(tool);
    }
    named.and_then(broker::prefixed_tool)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::broker::BrokerRole;

    fn call(value: serde_json::Value) -> ToolCall {
        serde_json::from_value(value).expect("a tool call")
    }

    #[test]
    fn a_call_is_the_brokers_by_its_meta_or_its_prefixed_name_and_never_a_bare_one() {
        for (value, expected) in [
            (
                json!({ "toolCallId": "1", "name": "mcp__shaman__spawn_subagent" }),
                Some("spawn_subagent"),
            ),
            (
                json!({ "toolCallId": "1", "title": "shaman/list_providers" }),
                Some("list_providers"),
            ),
            (
                json!({ "toolCallId": "1", "title": "Spawning",
                         "_meta": { "mcp": { "serverName": "shaman", "toolName": "wait_subagents" } } }),
                Some("wait_subagents"),
            ),
            (
                json!({ "toolCallId": "1", "name": "send_to_subagent",
                         "_meta": { "gemini-cli": { "mcp": { "server_name": "shaman" } } } }),
                Some("send_to_subagent"),
            ),
            // A bare name, from no server or another, is no Broker Tool's.
            (json!({ "toolCallId": "1", "name": "spawn_subagent" }), None),
            (
                json!({ "toolCallId": "1", "name": "spawn_subagent",
                         "_meta": { "mcp": { "serverName": "other" } } }),
                None,
            ),
            // The name wins over a title, which stands in only for a name not given.
            (
                json!({ "toolCallId": "1", "name": "run", "title": "shaman__list_providers" }),
                None,
            ),
            (
                json!({ "toolCallId": "1",
                         "_meta": { "mcp": { "serverName": "shaman", "toolName": "rm_rf" } } }),
                None,
            ),
        ] {
            assert_eq!(broker_tool(&call(value.clone())), expected, "{value}");
        }
    }

    /// An Agent on a Provider that cannot Move its own Session is told `move_session` reaches the
    /// Subagents it spawned on Providers that can, and never told it Moves its own.
    #[test]
    fn an_agent_whose_provider_cannot_move_it_is_told_move_session_reaches_its_subagents_alone() {
        let handoff = BrokerHandoff::for_tests("http://127.0.0.1:4100/broker").not_moving();
        let note = handoff.instruction_note(str::to_owned);
        assert!(
            note.ends_with(
                " Call move_session to Move a Subagent you spawned through Shaman on a Provider \
                 that can Move, into a Worktree of your Repository or, outside source control, \
                 beneath your Workspace's directory; your own Provider cannot Move your Session."
            ),
            "{note}"
        );
        assert!(!note.contains("to Move your Session, or"), "{note}");
        let moving = BrokerHandoff::for_tests("http://127.0.0.1:4100/broker");
        assert!(
            moving
                .instruction_note(str::to_owned)
                .contains("Call move_session to Move your Session, or a Subagent"),
        );
    }

    fn relay() -> BrokerRelay {
        BrokerRelay::new(
            "/opt/shaman/bin/shaman".into(),
            vec!["__broker-stdio".into()],
        )
    }

    #[test]
    fn a_provider_reaching_http_is_handed_the_endpoint_and_its_token_as_a_header() {
        let handoff = BrokerHandoff::for_tests("http://127.0.0.1:4100/broker");
        let servers = mcp_servers(
            Some(&handoff),
            &McpCapabilities { http: true },
            Some(&relay()),
            "Fake",
        );
        assert_eq!(
            serde_json::to_value(&servers).expect("the servers serialize"),
            json!([{
                "type": "http",
                "name": "shaman",
                "url": "http://127.0.0.1:4100/broker",
                "headers": [{ "name": "Authorization", "value": handoff.token().bearer() }],
            }])
        );
    }

    #[test]
    fn any_other_provider_launches_the_relay_with_the_token_in_its_environment_alone() {
        let handoff = BrokerHandoff::for_tests("http://127.0.0.1:4100/broker");
        let servers = mcp_servers(
            Some(&handoff),
            &McpCapabilities::default(),
            Some(&relay()),
            "Fake",
        );
        let value = serde_json::to_value(&servers).expect("the servers serialize");
        assert_eq!(
            value,
            json!([{
                "name": "shaman",
                "command": "/opt/shaman/bin/shaman",
                "args": ["__broker-stdio"],
                "env": [
                    { "name": "SHAMAN_BROKER_URL", "value": "http://127.0.0.1:4100/broker" },
                    { "name": "SHAMAN_BROKER_TOKEN", "value": handoff.token().secret() },
                ],
            }])
        );
        assert!(
            !format!("{servers:?}").contains(handoff.token().secret()),
            "the token is printed nowhere: {servers:?}"
        );
        assert!(
            mcp_servers(
                None,
                &McpCapabilities { http: true },
                Some(&relay()),
                "Fake"
            )
            .is_empty()
        );
    }

    #[test]
    fn the_note_is_appended_where_a_session_takes_one_and_heads_the_first_turn_where_not() {
        let agent = BrokerHandoff::for_tests("http://127.0.0.1:4100/broker");
        let NoteDelivery::SystemPrompt(prompt) = NoteDelivery::of(Some(&agent), true, true) else {
            panic!("a session taking a systemPrompt is told the note there");
        };
        let prompt = serde_json::to_value(&prompt).expect("the prompt serializes");
        assert_eq!(prompt["mode"], "append");
        let note = prompt["content"][0]["text"].as_str().expect("a text block");
        assert!(note.contains(" spawn_subagent, "), "named bare: {note}");
        assert!(!note.contains("mcp__shaman__"), "named bare: {note}");

        let Some(note) = NoteDelivery::of(Some(&agent), false, false).into_first_turn() else {
            panic!("a conversation begun heads its first Turn with the note");
        };
        assert!(
            note.starts_with("Shaman, the app hosting this session"),
            "{note}"
        );
        assert!(
            NoteDelivery::of(Some(&agent), false, true)
                .into_first_turn()
                .is_none(),
            "an Agent carried on is told nothing again"
        );

        let sidekick =
            BrokerHandoff::for_tests_as("http://127.0.0.1:4100/broker", BrokerRole::Sidekick);
        let refreshed = NoteDelivery::of(Some(&sidekick), false, true)
            .into_first_turn()
            .expect("a Sidekick carried on is told what has changed");
        assert!(refreshed.contains("Workspace Roots"), "{refreshed}");
        assert!(refreshed.contains("search_memory"), "{refreshed}");
        assert!(
            NoteDelivery::of(None, false, false)
                .into_first_turn()
                .is_none()
        );
    }
}

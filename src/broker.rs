//! The Broker: the Tools Shaman itself offers every Provider Session, served as
//! a streamable-HTTP MCP endpoint on the Server's loopback listener (ADR 0034).
//!
//! Each time a Session's Provider is started it is handed a [`BrokerHandoff`]
//! — the endpoint, and a bearer token naming that Session — on its start
//! request, beside the Approval Posture it already carries. The token lives in
//! a [`BrokerGrant`] held beside that Provider connection and is retired when
//! the connection closes, so a relaunch is handed a fresh one. Every request
//! to the endpoint resolves its token to a [`BrokerCaller`] before any Tool
//! runs, and a token never minted or already retired is refused. A caller is
//! also what its Session's Agent is to the Broker, fixed when its token is
//! minted: a Sidekick — the Agent of a top-level Session in the Sidekick
//! Workspace — or any other Agent. Which Tools `tools/list` names, which a
//! call may name, and the note the Agent is told all follow from it, so a
//! Tool that is a Sidekick's alone is neither listed to nor callable by
//! anyone else (ADR 0042). A native Subagent shares its parent's Provider
//! connection, and so its token; a call that names the native Subagent making
//! it, as Codex's name the calling thread, or a tool use its Provider says is
//! that Subagent's, as Claude's and Copilot's do ([`calls`]), is attributed to
//! that Subagent's Session, which is no Sidekick's, and every other call to the
//! token's (ADR 0035). One of those two's that cannot be matched while a native
//! Subagent is at work may be that one's, and has no more than it would.
//!
//! The endpoint is loopback only: Serving never forwards it to a Peer, and
//! nothing about it is written into the runtime descriptor, whose token grants
//! the whole API rather than one Session's Agent. Errands carry no Tools, so
//! they are never handed the Broker. With the `broker.enabled` Setting off no
//! Provider start is handed an endpoint and the endpoint answers nothing.
//!
//! Everything MCP-specific stays in [`mcp`]; the Tools themselves, in Shaman's
//! own terms, are in [`tools`]. What each harness is handed is lowered by that
//! harness onto its own per-Session seam, from the handoff and the constants
//! here, which are the same in every one — and so is the note each harness
//! appends to its Agent's instructions, in [`instructions`], which the handoff
//! carries written for its Agent so no harness learns what that Agent is.

mod access;
mod calls;
mod instructions;
mod mcp;
mod tools;
mod wait;

pub(crate) use tools::{refused_directory_words, refused_spawn_words, refused_worktree_words};

use std::{borrow::Cow, time::Duration};

use serde_json::Value;
use tokio::sync::watch;

pub(crate) use access::{
    BrokerAccess, BrokerCaller, BrokerGrant, BrokerProfile, BrokerRole, ForgeStanding, GrantTerms,
    McpInstructions, NativeSubagents, OwnSession, TreeHead,
};
pub use access::{BrokerEndpoint, BrokerHandoff, BrokerToken};
pub(crate) use calls::{BrokerCalls, CallMaker, Harness, PLACED_WITHIN as CALL_PLACED_WITHIN};
use instructions::{note_for, refresh_for};
pub(crate) use tools::BrokerTools;
pub(crate) use wait::WaitTimings;

/// Where the Broker is served on the Server's loopback listener.
pub(crate) const BROKER_PATH: &str = "/broker";

// The Broker's name among a harness's MCP servers is the protocol's, since a
// client reads it off the Tool Calls of the Broker's Tools.
pub(crate) use crate::protocol::BROKER_SERVER_NAME;

/// Whether a call of the Broker Tool `name` — named as the Broker names it,
/// without the prefix a harness adds — is recorded by the row it opens or
/// settles in the caller's Transcript, a Subagent's, and so
/// is no Tool Call on any Provider.
pub(crate) fn tool_is_recorded_by_its_row(name: &str) -> bool {
    tools::BrokerTool::named(name).is_some_and(tools::BrokerTool::is_recorded_by_its_row)
}

/// Whether a call of the Broker Tool `name` withholds image content blocks it
/// returns from persistent Tool Call Picture storage (for example,
/// `preview_visual`, whose unpublished screenshots stay private to the
/// authoring workflow and out of ordinary tool details).
pub(crate) fn tool_withholds_returned_pictures(name: &str) -> bool {
    tools::BrokerTool::named(name).is_some_and(tools::BrokerTool::withholds_returned_pictures)
}

/// The Broker Tool called `name`, named as the Broker names it, where it is
/// one: the name as the Broker serves it, which the note and every row use.
pub(crate) fn tool_named(name: &str) -> Option<&'static str> {
    tools::BrokerTool::named(name).map(tools::BrokerTool::name)
}

/// How Claude and Codex spell a Tool of the MCP server `shaman`: this, then
/// the Tool's name.
pub(crate) const MCP_SPELLING: &str = "mcp__shaman__";

/// How Copilot spells a Tool of the MCP server `shaman`: this, then the Tool's
/// name.
pub(crate) const HYPHEN_SPELLING: &str = "shaman-";

/// The ways a harness spells a Tool of the MCP server `shaman` it names in
/// one string: Claude's and Codex's, Copilot's, and the other separators
/// harnesses put between a server and its Tool.
const PREFIXES: [&str; 6] = [
    MCP_SPELLING,
    "shaman__",
    "shaman_",
    HYPHEN_SPELLING,
    "shaman:",
    "shaman/",
];

/// The Broker Tool `name` spells as Claude and Codex spell one, where it is
/// one.
pub(crate) fn mcp_spelled_tool(name: &str) -> Option<&'static str> {
    tool_named(name.strip_prefix(MCP_SPELLING)?)
}

/// The Broker Tool `name` spells with the `shaman` server's name ahead of it,
/// as a harness that names a server's Tools in one string spells it — the
/// rest exactly a Broker Tool's name. A bare name is no Broker Tool's here,
/// since any server may offer a Tool of that name.
pub(crate) fn prefixed_tool(name: &str) -> Option<&'static str> {
    debug_assert!(
        PREFIXES
            .iter()
            .all(|prefix| prefix.contains(BROKER_SERVER_NAME))
    );
    PREFIXES
        .iter()
        .find_map(|prefix| tool_named(name.strip_prefix(prefix)?))
}

/// What a Transcript may keep of the arguments a call of the Broker Tool
/// `name` — named as the Broker names it — was made with, wherever a Provider
/// records the call as a Tool Call: the arguments themselves, except where a
/// Tool's carry what no Transcript keeps, which that Tool reduces to what may
/// stand. Every Provider's record of such a call passes through here before
/// it is stored or sent to a Client, so none need know which Tools those are.
pub(crate) fn recorded_tool_arguments<'a>(name: &str, arguments: &'a Value) -> Cow<'a, Value> {
    tools::BrokerTool::named(name).map_or(Cow::Borrowed(arguments), |tool| {
        tool.recorded_arguments(arguments)
    })
}

/// How long a harness lets one Broker call run, in the milliseconds Claude's
/// and Copilot's per-server `timeout` take. Each harness takes its per-server
/// timeout as a hard limit on the whole call — progress extends neither
/// Claude's nor Codex's, and Copilot's replaces the 180 seconds of silence it
/// otherwise allows — so this stands above the Broker's longest call, a wait
/// at its 600-second ceiling (`docs/validation/0408-*`). A `u32`, so every
/// harness's integer type holds it without a fallible conversion.
pub(crate) const BROKER_CALL_TIMEOUT_MS: u32 = 900_000;

/// [`BROKER_CALL_TIMEOUT_MS`] as a duration, for a harness that takes the
/// timeout in other units — Codex's `tool_timeout_sec`.
pub(crate) const BROKER_CALL_TIMEOUT: Duration =
    Duration::from_millis(BROKER_CALL_TIMEOUT_MS as u64);

/// Whether `path` addresses the Broker, which is never forwarded to a Peer.
pub(crate) fn is_broker_path(path: &str) -> bool {
    path.strip_prefix(BROKER_PATH)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The Broker's routes, for the loopback router to merge. They stop answering
/// long calls once `shutdown` is signalled.
pub(crate) fn router(
    access: BrokerAccess,
    tools: BrokerTools,
    shutdown: watch::Receiver<bool>,
) -> axum::Router {
    mcp::router(access, tools, shutdown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_spelling_names_the_brokers_own_server() {
        for prefix in PREFIXES {
            assert!(
                prefix
                    .trim_start_matches("mcp__")
                    .starts_with(BROKER_SERVER_NAME),
                "{prefix}"
            );
        }
    }

    #[test]
    fn a_broker_tool_is_known_by_the_shaman_prefix_and_its_exact_name_alone() {
        for name in [
            "mcp__shaman__spawn_subagent",
            "shaman__spawn_subagent",
            "shaman_spawn_subagent",
            "shaman-spawn_subagent",
            "shaman:spawn_subagent",
            "shaman/spawn_subagent",
        ] {
            assert_eq!(prefixed_tool(name), Some("spawn_subagent"), "{name}");
        }
        for name in [
            "spawn_subagent",
            "other__spawn_subagent",
            "mcp__other__spawn_subagent",
            "shaman__spawn_subagents",
            "Shaman__spawn_subagent",
            "shaman__",
            "shamanspawn_subagent",
        ] {
            assert_eq!(prefixed_tool(name), None, "{name}");
        }
    }

    #[test]
    fn only_the_broker_and_what_lies_beneath_it_are_broker_paths() {
        for path in ["/broker", "/broker/", "/broker/mcp"] {
            assert!(is_broker_path(path), "{path}");
        }
        for path in ["/", "/brokers", "/v1/broker", "/v1/sessions"] {
            assert!(!is_broker_path(path), "{path}");
        }
    }
}

//! The ACP v1 messages Shaman sends and receives, as JSON-RPC 2.0 over an ACP Provider's stdio.
//!
//! What Shaman sends is exact: it is Shaman's own word. What it receives is permissive (ADR
//! 0092): ACP Providers are third-party programs at every stage of the protocol, legacy `models`
//! and `modes` included, so every enum read from one has a fallback for a kind this build does
//! not know, every capability a Provider might spell oddly is read as "not advertised" rather
//! than failing the handshake, and a `session/update` whose payload does not decode is kept as
//! its tag alone rather than ending the Session.
//!
//! What is decoded here is read by the Transcript projection, the Model Catalog's mapping
//! ([`super::catalog`]) and Approvals ([`super::permission`]); a little of it is decoded for what
//! later cuts will read.

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::Value;

/// The one ACP protocol revision this client speaks.
pub(super) const PROTOCOL_VERSION: u16 = 1;

/// JSON-RPC's answer to a request for a method the receiver does not implement, which ACP also
/// gives a method whose capability was never advertised.
pub(super) const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC's answer to a request whose params do not decode.
pub(super) const INVALID_PARAMS: i64 = -32602;
/// ACP's answer to a request that needs the user signed in first.
pub(super) const AUTH_REQUIRED: i64 = -32000;
/// ACP's answer to a request naming a session, or another resource, the Provider does not have.
pub(super) const RESOURCE_NOT_FOUND: i64 = -32002;

const JSONRPC: &str = "2.0";

/// Decodes a `T` from whatever the field holds, falling back to `T::default()` where it does not
/// decode, so one oddly spelled field never fails the message around it.
pub(super) fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// A capability object ACP advertises by its presence, such as `sessionCapabilities.resume: {}`.
/// Absent, `null` or `false` is not advertised; anything else is.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Advertised(pub(super) bool);

impl<'de> Deserialize<'de> for Advertised {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(Self(!matches!(value, Value::Null | Value::Bool(false))))
    }
}

// --- JSON-RPC envelopes -------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct OutgoingRequest<'a, T: Serialize + ?Sized> {
    pub(super) jsonrpc: &'static str,
    pub(super) id: i64,
    pub(super) method: &'a str,
    pub(super) params: &'a T,
}

impl<'a, T: Serialize + ?Sized> OutgoingRequest<'a, T> {
    pub(super) fn new(id: i64, method: &'a str, params: &'a T) -> Self {
        Self {
            jsonrpc: JSONRPC,
            id,
            method,
            params,
        }
    }
}

#[derive(Serialize)]
pub(super) struct OutgoingNotification<'a, T: Serialize + ?Sized> {
    pub(super) jsonrpc: &'static str,
    pub(super) method: &'a str,
    pub(super) params: &'a T,
}

impl<'a, T: Serialize + ?Sized> OutgoingNotification<'a, T> {
    pub(super) fn new(method: &'a str, params: &'a T) -> Self {
        Self {
            jsonrpc: JSONRPC,
            method,
            params,
        }
    }
}

/// Shaman's answer to a request the Provider made of it.
#[derive(Serialize)]
pub(super) struct OutgoingResponse<'a, T: Serialize + ?Sized> {
    pub(super) jsonrpc: &'static str,
    /// The Provider's own request ID, echoed exactly as it was sent: a number or a string.
    pub(super) id: &'a Value,
    pub(super) result: &'a T,
}

impl<'a, T: Serialize + ?Sized> OutgoingResponse<'a, T> {
    pub(super) fn new(id: &'a Value, result: &'a T) -> Self {
        Self {
            jsonrpc: JSONRPC,
            id,
            result,
        }
    }
}

/// Shaman's refusal of a request the Provider made of it.
#[derive(Serialize)]
pub(super) struct OutgoingError<'a> {
    pub(super) jsonrpc: &'static str,
    pub(super) id: &'a Value,
    pub(super) error: RpcError,
}

impl<'a> OutgoingError<'a> {
    pub(super) fn new(id: &'a Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: JSONRPC,
            id,
            error: RpcError {
                code,
                message: message.into(),
                data: None,
            },
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct RpcError {
    pub(super) code: i64,
    #[serde(default)]
    pub(super) message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) data: Option<Value>,
}

/// One message the Provider wrote, before it is told apart: a request has a method and an ID, a
/// notification a method alone, and a response an ID alone.
#[derive(Debug, Deserialize)]
pub(super) struct IncomingMessage {
    #[serde(default)]
    pub(super) id: Option<Value>,
    #[serde(default)]
    pub(super) method: Option<String>,
    #[serde(default)]
    pub(super) params: Option<Value>,
    #[serde(default)]
    pub(super) result: Option<Value>,
    #[serde(default)]
    pub(super) error: Option<RpcError>,
}

// --- initialize ---------------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InitializeParams {
    pub(super) protocol_version: u16,
    pub(super) client_capabilities: ClientCapabilities,
    pub(super) client_info: ClientInfo,
}

impl InitializeParams {
    /// What Shaman asks every interactive ACP Provider session at the handshake: protocol 1, under
    /// Shaman's own name — never one borrowed from an IDE a Provider might allow — offering form
    /// elicitation beside session compaction, boolean config options, and notices. It offers no
    /// URL elicitation, `fs/*`, `terminal/*`, `plan`, `subagents` or terminal sign-in, so a
    /// Provider uses its own file and shell tooling and signs in outside Shaman (ADR 0092).
    pub(super) fn shaman() -> Self {
        Self::with_elicitation(true)
    }

    /// What Shaman asks an ACP Provider launched for an unattended Errand: everything [`Self::shaman`]
    /// offers except `elicitation`, since no user is there to answer a Questionnaire.
    pub(super) fn unattended() -> Self {
        Self::with_elicitation(false)
    }

    fn with_elicitation(offer_elicitation: bool) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            client_capabilities: ClientCapabilities {
                elicitation: offer_elicitation
                    .then_some(ElicitationClientCapabilities { form: Empty {} }),
                session: SessionClientCapabilities {
                    compaction: Empty {},
                    config_options: ConfigOptionsClientCapabilities { boolean: Empty {} },
                    notices: Empty {},
                },
            },
            client_info: ClientInfo {
                name: "shaman",
                title: "Shaman",
                version: env!("CARGO_PKG_VERSION"),
            },
        }
    }
}

#[derive(Serialize)]
pub(super) struct ClientInfo {
    pub(super) name: &'static str,
    pub(super) title: &'static str,
    pub(super) version: &'static str,
}

#[derive(Serialize)]
pub(super) struct ClientCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) elicitation: Option<ElicitationClientCapabilities>,
    pub(super) session: SessionClientCapabilities,
}

#[derive(Serialize)]
pub(super) struct ElicitationClientCapabilities {
    pub(super) form: Empty,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionClientCapabilities {
    pub(super) compaction: Empty,
    pub(super) config_options: ConfigOptionsClientCapabilities,
    pub(super) notices: Empty,
}

#[derive(Serialize)]
pub(super) struct ConfigOptionsClientCapabilities {
    pub(super) boolean: Empty,
}

/// A capability object advertised by its presence alone: `{}`.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub(super) struct Empty {}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "agentInfo is for the Provider's own views to name"
    )
)]
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InitializeResponse {
    /// The protocol the Provider agreed to speak: Shaman's own where it speaks it, and otherwise
    /// the latest it does. Kept as whatever was sent, so an answer of any form is still read.
    #[serde(default)]
    pub(super) protocol_version: Option<Value>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) agent_capabilities: AgentCapabilities,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) agent_info: Option<AgentInfo>,
    /// How the Provider is signed in to, which Shaman never does itself but reads to tell the
    /// user how to.
    #[serde(default, deserialize_with = "lenient")]
    pub(super) auth_methods: Vec<AuthMethod>,
}

/// One way the Provider is signed in to, as far as Shaman reads it: what it says of itself.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct AuthMethod {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) description: Option<String>,
}

#[expect(
    dead_code,
    reason = "agentInfo is for the Provider's own views to name"
)]
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct AgentInfo {
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) version: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentCapabilities {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) load_session: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) prompt_capabilities: PromptCapabilities,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) mcp_capabilities: McpCapabilities,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) session_capabilities: SessionCapabilities,
}

impl AgentCapabilities {
    /// Whether the Provider can carry one of its sessions into a fresh process, by `session/resume`
    /// or `session/load`: what decides whether a Session of it may be stopped while idle.
    pub(super) fn can_resume(&self) -> bool {
        self.load_session || self.session_capabilities.resume.0
    }
}

#[expect(
    dead_code,
    reason = "Shaman lowers no audio or embedded context to a Provider yet"
)]
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptCapabilities {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) image: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) audio: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) embedded_context: bool,
}

/// Which transports the Provider reaches an MCP server over besides stdio, which every Provider
/// does: only `http` decides how the Broker is offered, since Shaman never offers it over `sse`.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct McpCapabilities {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) http: bool,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "Shaman lists no Provider's sessions yet")
)]
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionCapabilities {
    #[serde(default)]
    pub(super) resume: Advertised,
    #[serde(default)]
    pub(super) close: Advertised,
    #[serde(default)]
    pub(super) list: Advertised,
    #[serde(default)]
    pub(super) delete: Advertised,
    /// Whether a session takes `systemPrompt` as it opens, new, resumed or loaded: how the
    /// Broker's note reaches the Provider's instructions where it does.
    #[serde(default)]
    pub(super) system_prompt: Advertised,
}

// --- session setup ------------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NewSessionParams<'a> {
    pub(super) cwd: &'a str,
    /// Required by ACP v1, even empty.
    pub(super) mcp_servers: &'a [McpServer],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) system_prompt: Option<&'a SystemPrompt>,
}

/// What `session/load` and `session/resume` both take.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RestoreSessionParams<'a> {
    pub(super) session_id: &'a str,
    pub(super) cwd: &'a str,
    pub(super) mcp_servers: &'a [McpServer],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) system_prompt: Option<&'a SystemPrompt>,
}

/// An MCP server a session is handed as it opens. ACP's stdio server carries no `type`; every
/// other transport is told apart by one.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub(super) enum McpServer {
    Http(HttpMcpServer),
    Stdio(StdioMcpServer),
}

/// An MCP server reached over streamable HTTP, presenting `headers` on every request.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(super) struct HttpMcpServer {
    /// Always `http`.
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) name: &'static str,
    pub(super) url: String,
    pub(super) headers: Vec<NameValue>,
}

/// An MCP server the Provider launches itself and speaks to over the launched process's stdio.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(super) struct StdioMcpServer {
    pub(super) name: &'static str,
    pub(super) command: String,
    pub(super) args: Vec<String>,
    pub(super) env: Vec<NameValue>,
}

/// One header, or one environment variable, as ACP names it.
#[derive(Clone, Eq, PartialEq, Serialize)]
pub(super) struct NameValue {
    pub(super) name: String,
    pub(super) value: String,
}

/// Names the header or variable and never its value, which carries the Broker's token.
impl std::fmt::Debug for NameValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NameValue")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// What a session is told to add to the Provider's own instructions as it opens.
#[derive(Serialize)]
pub(super) struct SystemPrompt {
    /// Always `append`: added to the Provider's instructions, never replacing them.
    pub(super) mode: &'static str,
    pub(super) content: Vec<OutgoingContent>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionIdParams<'a> {
    pub(super) session_id: &'a str,
}

/// What `session/new` answers. `session/load` and `session/resume` answer the same, without
/// the identifier.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionSetupResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) config_options: Option<Vec<SessionConfigOption>>,
    /// The deprecated `modes`, which Providers such as Gemini CLI still send in place of a `mode`
    /// config option.
    #[serde(default, deserialize_with = "lenient")]
    pub(super) modes: Option<SessionModeState>,
    /// The legacy `models`, removed from the ACP schema but still sent by Gemini CLI and Qwen
    /// Code, which take `session/set_model` to change it.
    #[serde(default, deserialize_with = "lenient")]
    pub(super) models: Option<SessionModelState>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionModeState {
    #[serde(default)]
    pub(super) current_mode_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) available_modes: Vec<SessionMode>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct SessionMode {
    pub(super) id: String,
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionModelState {
    #[serde(default)]
    pub(super) current_model_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) available_models: Vec<SessionModel>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionModel {
    pub(super) model_id: String,
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: Option<String>,
}

/// One `configOptions` entry. Its kind and category are open strings, and its value whatever the
/// Provider sent, since only the kind says how to read it.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionConfigOption {
    pub(super) id: String,
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) category: Option<String>,
    #[serde(rename = "type", default, deserialize_with = "lenient")]
    pub(super) kind: ConfigOptionKind,
    #[serde(default)]
    pub(super) current_value: Value,
    /// A `select`'s choices, flat or in groups; a list mixing both keeps each entry as it reads.
    #[serde(default, deserialize_with = "lenient")]
    pub(super) options: Vec<ConfigSelectEntry>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ConfigOptionKind {
    Select,
    Boolean,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub(super) enum ConfigSelectEntry {
    Group {
        group: String,
        #[serde(default)]
        name: String,
        #[serde(default, deserialize_with = "lenient")]
        options: Vec<ConfigSelectOption>,
    },
    Option(ConfigSelectOption),
    /// An entry that is neither, kept so the rest of the list still reads.
    Unknown(Value),
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct ConfigSelectOption {
    pub(super) value: String,
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: Option<String>,
}

/// `session/set_config_option`: `value` is a choice's `value` for a `select`, and a bool for a
/// `boolean`, which must also say `type: "boolean"`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetConfigOptionParams<'a> {
    pub(super) session_id: &'a str,
    pub(super) config_id: &'a str,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub(super) kind: Option<&'static str>,
    pub(super) value: Value,
}

/// What `session/set_config_option` answers: every config option as it now stands.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetConfigOptionResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) config_options: Option<Vec<SessionConfigOption>>,
}

/// The deprecated `session/set_mode`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetModeParams<'a> {
    pub(super) session_id: &'a str,
    pub(super) mode_id: &'a str,
}

/// The legacy `session/set_model`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetModelParams<'a> {
    pub(super) session_id: &'a str,
    pub(super) model_id: &'a str,
}

// --- prompting ----------------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptParams<'a> {
    pub(super) session_id: &'a str,
    pub(super) prompt: Vec<OutgoingContent>,
}

/// A content block Shaman sends in a Prompt.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum OutgoingContent {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) stop_reason: StopReason,
    /// The Turn's Usage, unstable in ACP and read opportunistically where it is sent.
    #[serde(default, deserialize_with = "lenient")]
    pub(super) usage: Option<PromptUsage>,
}

/// The Usage a `session/prompt` answer gives its Turn, thought tokens part of its output. ACP
/// leaves open whether cache reads and writes are part of its input, and Providers answer both
/// ways; its total, input and output added up, with the cache counts too where the input holds
/// none of them, says which. Each count is read where it is a number and is absent otherwise, so
/// one oddly spelled count never loses the rest.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptUsage {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) total_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) input_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) output_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) thought_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) cached_read_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) cached_write_tokens: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    #[default]
    #[serde(other)]
    Unknown,
}

// --- session/update -----------------------------------------------------------------------------

/// A `session/update` notification: an update to one of the Provider's sessions.
#[derive(Debug)]
pub(super) struct SessionNotification {
    pub(super) session_id: String,
    pub(super) update: SessionUpdate,
}

impl SessionNotification {
    /// Reads a `session/update`'s params, or `None` where they name no session.
    pub(super) fn decode(params: Option<Value>) -> Option<Self> {
        let Value::Object(mut params) = params? else {
            return None;
        };
        let session_id = match params.remove("sessionId") {
            Some(Value::String(session_id)) => session_id,
            _ => return None,
        };
        let update = SessionUpdate::decode(params.remove("update").unwrap_or(Value::Null));
        Some(Self { session_id, update })
    }
}

/// Declares [`SessionUpdate`] from one table of its kinds: each variant, the payload it reads,
/// and the `sessionUpdate` tag it is sent under, so decoding a tag and naming it never disagree.
macro_rules! session_updates {
    ($($(#[$attribute:meta])* $variant:ident($payload:ty) = $tag:literal,)*) => {
        /// One update to a Provider's session, by its `sessionUpdate` tag. An update whose tag
        /// this build does not know, or whose payload does not read as its tag says, is kept as
        /// its tag alone, which is all a Log may say of it: the payload may hold the
        /// conversation.
        #[expect(
            dead_code,
            reason = "an update Shaman passes over — the user's own message, a plan, the \
                      commands on offer, the session's title — is decoded for its tag alone"
        )]
        #[derive(Debug)]
        pub(super) enum SessionUpdate {
            $($(#[$attribute])* $variant($payload),)*
            Unknown { tag: String },
        }

        impl SessionUpdate {
            pub(super) fn decode(update: Value) -> Self {
                let tag = update
                    .get("sessionUpdate")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let decoded = match tag.as_str() {
                    $($tag => serde_json::from_value(update).ok().map(Self::$variant),)*
                    _ => None,
                };
                decoded.unwrap_or(Self::Unknown { tag })
            }

            /// Whether the update says what the session runs under has changed: its config
            /// options, or its mode.
            pub(super) fn changes_selection(&self) -> bool {
                matches!(self, Self::ConfigOptionUpdate(_) | Self::CurrentModeUpdate(_))
            }

            /// The update's `sessionUpdate` tag, the one thing a Log may name of it.
            pub(super) fn tag(&self) -> &str {
                match self {
                    $(Self::$variant(_) => $tag,)*
                    Self::Unknown { tag } => tag,
                }
            }
        }
    };
}

session_updates! {
    UserMessageChunk(ContentChunk) = "user_message_chunk",
    AgentMessageChunk(ContentChunk) = "agent_message_chunk",
    AgentThoughtChunk(ContentChunk) = "agent_thought_chunk",
    ToolCall(ToolCall) = "tool_call",
    ToolCallUpdate(ToolCallUpdate) = "tool_call_update",
    /// Legacy plans, which cut 1 does not show.
    Plan(IgnoredAny) = "plan",
    AvailableCommandsUpdate(IgnoredAny) = "available_commands_update",
    CurrentModeUpdate(CurrentModeUpdate) = "current_mode_update",
    ConfigOptionUpdate(ConfigOptionUpdate) = "config_option_update",
    SessionInfoUpdate(IgnoredAny) = "session_info_update",
    UsageUpdate(UsageUpdate) = "usage_update",
    Notice(Notice) = "notice",
    CompactionUpdate(CompactionUpdate) = "compaction_update",
    CompactionSummaryChunk(CompactionSummaryChunk) = "compaction_summary_chunk",
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ContentChunk {
    #[serde(default)]
    pub(super) content: ContentBlock,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) message_id: Option<String>,
}

/// A content block the Provider sent, by its `type`. A block of a type this build does not know,
/// or one that does not read as its type says, is kept as its type alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        mime_type: String,
        uri: Option<String>,
    },
    Audio {
        data: String,
        mime_type: String,
    },
    ResourceLink {
        uri: String,
        name: String,
        mime_type: Option<String>,
    },
    Resource {
        resource: Value,
    },
    #[default]
    Missing,
    Unknown {
        kind: String,
    },
}

impl ContentBlock {
    /// The block's `type`, the one thing a Log may name of it.
    pub(super) fn kind(&self) -> &str {
        match self {
            Self::Text { .. } => "text",
            Self::Image { .. } => "image",
            Self::Audio { .. } => "audio",
            Self::ResourceLink { .. } => "resource_link",
            Self::Resource { .. } => "resource",
            Self::Missing => "",
            Self::Unknown { kind } => kind,
        }
    }
}

impl<'de> Deserialize<'de> for ContentBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Text {
            text: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Media {
            data: String,
            mime_type: String,
            #[serde(default)]
            uri: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Link {
            uri: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            mime_type: Option<String>,
        }
        #[derive(Deserialize)]
        struct Embedded {
            resource: Value,
        }

        let value = Value::deserialize(deserializer)?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let unknown = || ContentBlock::Unknown { kind: kind.clone() };
        Ok(match kind.as_str() {
            "text" => serde_json::from_value::<Text>(value)
                .map(|block| Self::Text { text: block.text })
                .unwrap_or_else(|_| unknown()),
            "image" => serde_json::from_value::<Media>(value)
                .map(|block| Self::Image {
                    data: block.data,
                    mime_type: block.mime_type,
                    uri: block.uri,
                })
                .unwrap_or_else(|_| unknown()),
            "audio" => serde_json::from_value::<Media>(value)
                .map(|block| Self::Audio {
                    data: block.data,
                    mime_type: block.mime_type,
                })
                .unwrap_or_else(|_| unknown()),
            "resource_link" => serde_json::from_value::<Link>(value)
                .map(|block| Self::ResourceLink {
                    uri: block.uri,
                    name: block.name,
                    mime_type: block.mime_type,
                })
                .unwrap_or_else(|_| unknown()),
            "resource" => serde_json::from_value::<Embedded>(value)
                .map(|block| Self::Resource {
                    resource: block.resource,
                })
                .unwrap_or_else(|_| unknown()),
            _ => unknown(),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ToolCallStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Failed,
    #[serde(other)]
    Unknown,
}

/// A `tool_call`: a Tool Call the Provider opened.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ToolCall {
    pub(super) tool_call_id: String,
    #[serde(default)]
    pub(super) title: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) kind: ToolKind,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) status: ToolCallStatus,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) content: Vec<ToolCallContent>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) locations: Vec<ToolCallLocation>,
    #[serde(default)]
    pub(super) raw_input: Option<Value>,
    #[serde(default)]
    pub(super) raw_output: Option<Value>,
    #[serde(rename = "_meta", default)]
    pub(super) meta: Option<Value>,
}

impl ToolCall {
    /// A call the Provider updated before it opened it, opened with what the update says.
    pub(super) fn from_update(update: ToolCallUpdate) -> Self {
        let mut call = Self {
            tool_call_id: update.tool_call_id.clone(),
            ..Self::default()
        };
        call.merge(update);
        call
    }

    /// Takes in what `update` says, each field it names replacing the one before, whole.
    pub(super) fn merge(&mut self, update: ToolCallUpdate) {
        let ToolCallUpdate {
            tool_call_id: _,
            title,
            name,
            kind,
            status,
            content,
            locations,
            raw_input,
            raw_output,
            meta,
        } = update;
        fn replace<T>(field: &mut T, update: Option<T>) {
            if let Some(update) = update {
                *field = update;
            }
        }
        replace(&mut self.title, title);
        replace(&mut self.kind, kind);
        replace(&mut self.status, status);
        replace(&mut self.content, content);
        replace(&mut self.locations, locations);
        if name.is_some() {
            self.name = name;
        }
        if raw_input.is_some() {
            self.raw_input = raw_input;
        }
        if raw_output.is_some() {
            self.raw_output = raw_output;
        }
        if meta.is_some() {
            self.meta = meta;
        }
    }
}

/// The MCP server hosting a call and the tool's name there, as a Provider's `_meta` names them:
/// under `mcp` at its top, or under one key of its own, as Gemini CLI's `gemini-cli` does.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct McpTool {
    pub(super) server: Option<String>,
    pub(super) tool: Option<String>,
}

impl McpTool {
    pub(super) fn of(meta: Option<&Value>) -> Self {
        let Some(Value::Object(meta)) = meta else {
            return Self::default();
        };
        let mcp = meta
            .get("mcp")
            .or_else(|| meta.values().find_map(|value| value.get("mcp")));
        let field = |names: [&str; 2]| {
            names
                .iter()
                .find_map(|name| mcp?.get(name)?.as_str())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        Self {
            server: field(["server_name", "serverName"]),
            tool: field(["tool_name", "toolName"]),
        }
    }
}

/// A `tool_call_update`, and the `toolCall` a `session/request_permission` carries: a partial
/// update, every field but the identifier optional, and `content` and `locations` replacing the
/// arrays they name whole.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ToolCallUpdate {
    #[serde(default)]
    pub(super) tool_call_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) kind: Option<ToolKind>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) status: Option<ToolCallStatus>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) content: Option<Vec<ToolCallContent>>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) locations: Option<Vec<ToolCallLocation>>,
    #[serde(default)]
    pub(super) raw_input: Option<Value>,
    #[serde(default)]
    pub(super) raw_output: Option<Value>,
    #[serde(rename = "_meta", default)]
    pub(super) meta: Option<Value>,
}

impl ToolCallUpdate {
    /// A `tool_call` sent again for a call already open, read as an update restating it whole.
    pub(super) fn restating(call: ToolCall) -> Self {
        Self {
            tool_call_id: call.tool_call_id,
            title: Some(call.title),
            name: call.name,
            kind: Some(call.kind),
            status: Some(call.status),
            content: Some(call.content),
            locations: Some(call.locations),
            raw_input: call.raw_input,
            raw_output: call.raw_output,
            meta: call.meta,
        }
    }
}

/// One entry of a Tool Call's `content`, by its `type`.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ToolCallContent {
    Content {
        content: ContentBlock,
    },
    Diff {
        path: String,
        old_text: Option<String>,
        new_text: String,
    },
    Terminal {
        terminal_id: String,
    },
    Unknown {
        kind: String,
    },
}

impl<'de> Deserialize<'de> for ToolCallContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Content {
            content: ContentBlock,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Diff {
            path: String,
            #[serde(default)]
            old_text: Option<String>,
            new_text: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Terminal {
            terminal_id: String,
        }

        let value = Value::deserialize(deserializer)?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let unknown = || ToolCallContent::Unknown { kind: kind.clone() };
        Ok(match kind.as_str() {
            "content" => serde_json::from_value::<Content>(value)
                .map(|entry| Self::Content {
                    content: entry.content,
                })
                .unwrap_or_else(|_| unknown()),
            "diff" => serde_json::from_value::<Diff>(value)
                .map(|entry| Self::Diff {
                    path: entry.path,
                    old_text: entry.old_text,
                    new_text: entry.new_text,
                })
                .unwrap_or_else(|_| unknown()),
            "terminal" => serde_json::from_value::<Terminal>(value)
                .map(|entry| Self::Terminal {
                    terminal_id: entry.terminal_id,
                })
                .unwrap_or_else(|_| unknown()),
            _ => unknown(),
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
pub(super) struct ToolCallLocation {
    pub(super) path: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) line: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CurrentModeUpdate {
    pub(super) current_mode_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConfigOptionUpdate {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) config_options: Vec<SessionConfigOption>,
}

#[derive(Debug, Deserialize)]
pub(super) struct UsageUpdate {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) used: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) size: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) cost: Option<UsageCost>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct UsageCost {
    pub(super) amount: f64,
    #[serde(default)]
    pub(super) currency: String,
}

impl UsageCost {
    /// The cost in US dollars, the one currency Shaman records; one in any other, credits
    /// among them, is not read as one.
    pub(super) fn usd(&self) -> Option<crate::protocol::Cost> {
        self.currency
            .eq_ignore_ascii_case("USD")
            .then(|| crate::protocol::Cost::from_usd(self.amount))
            .flatten()
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct Notice {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) severity: NoticeSeverity,
    #[serde(default)]
    pub(super) title: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) description: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum NoticeSeverity {
    Info,
    Warning,
    Error,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CompactionUpdate {
    pub(super) compaction_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) status: CompactionStatus,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) summary: Option<Vec<ContentBlock>>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum CompactionStatus {
    InProgress,
    Completed,
    Failed,
    Cancelled,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CompactionSummaryChunk {
    pub(super) compaction_id: String,
    #[serde(default)]
    pub(super) content: ContentBlock,
}

// --- session/request_permission -----------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RequestPermissionParams {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) tool_call: ToolCallUpdate,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) options: Vec<PermissionOption>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PermissionOption {
    pub(super) option_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) kind: PermissionOptionKind,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Shaman's answer to a `session/request_permission`.
#[derive(Serialize)]
pub(super) struct RequestPermissionResponse {
    pub(super) outcome: PermissionOutcome,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(super) enum PermissionOutcome {
    Cancelled,
    Selected {
        #[serde(rename = "optionId")]
        option_id: String,
    },
}

// --- elicitation/create and $/cancel_request ----------------------------------------------------

/// An `elicitation/create` request from the Provider: either a form-mode request carrying a flat
/// JSON Schema, or a URL/unknown mode which Shaman refuses because it advertises `form` alone.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CreateElicitationParams {
    #[serde(default, deserialize_with = "lenient")]
    pub(super) session_id: Option<String>,
    #[serde(default)]
    pub(super) request_id: Option<Value>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) mode: ElicitationMode,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) message: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) requested_schema: Option<ElicitationSchema>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ElicitationMode {
    Form,
    Url,
    #[default]
    #[serde(other)]
    Unknown,
}

/// The flat object schema a form-mode `elicitation/create` asks the user to fill.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct ElicitationSchema {
    /// Kept raw so a non-string `"type"` (e.g. `123`) is rejected rather than defaulted to `None`.
    #[serde(rename = "type", default)]
    pub(super) kind: Option<Value>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) description: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) properties: serde_json::Map<String, Value>,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) required: Vec<String>,
}

/// One titled choice in a single-select (`oneOf`) or multi-select (`items.anyOf`) property.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(super) struct ElicitationEnumOption {
    #[serde(rename = "const")]
    pub(super) value: String,
    pub(super) title: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(super) description: Option<String>,
}

/// Shaman's answer to an `elicitation/create` request.
#[derive(Clone, Eq, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum CreateElicitationResponse {
    Accept {
        content: serde_json::Map<String, Value>,
    },
    Decline,
    Cancel,
}

impl std::fmt::Debug for CreateElicitationResponse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Accept { content } => formatter
                .debug_struct("Accept")
                .field("fields", &content.len())
                .finish_non_exhaustive(),
            Self::Decline => formatter.write_str("Decline"),
            Self::Cancel => formatter.write_str("Cancel"),
        }
    }
}

/// A `$/cancel_request` notification from the Provider naming an earlier request ID to withdraw.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CancelRequestParams {
    pub(super) request_id: Value,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_handshake_offers_protocol_one_under_shamans_own_name_and_supported_capabilities() {
        let sent = serde_json::to_value(InitializeParams::shaman()).unwrap();

        assert_eq!(sent["protocolVersion"], 1);
        assert_eq!(
            sent["clientCapabilities"],
            json!({
                "elicitation": { "form": {} },
                "session": {
                    "compaction": {},
                    "configOptions": { "boolean": {} },
                    "notices": {}
                }
            }),
            "form elicitation is offered; no url elicitation, fs, terminal, plan, subagents or terminal sign-in"
        );
        assert_eq!(sent["clientInfo"]["name"], "shaman");
        assert_eq!(sent["clientInfo"]["version"], env!("CARGO_PKG_VERSION"));

        let unattended = serde_json::to_value(InitializeParams::unattended()).unwrap();
        assert_eq!(
            unattended["clientCapabilities"],
            json!({
                "session": {
                    "compaction": {},
                    "configOptions": { "boolean": {} },
                    "notices": {}
                }
            }),
            "unattended Errands offer no elicitation"
        );
    }

    #[test]
    fn elicitation_wire_messages_decode_permissively_and_encode_exact_actions() {
        let params: CreateElicitationParams = serde_json::from_value(json!({
            "sessionId": "s",
            "toolCallId": "call-1",
            "mode": "form",
            "message": "Pick a color",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "color": {
                        "type": "string",
                        "title": "Favorite color?",
                        "oneOf": [
                            { "const": "1", "title": "Red" },
                            { "const": "2", "title": "Blue", "description": "Like the sky" }
                        ]
                    }
                },
                "required": ["color"]
            }
        }))
        .unwrap();
        assert_eq!(params.mode, ElicitationMode::Form);
        assert_eq!(params.session_id.as_deref(), Some("s"));
        assert_eq!(params.message, "Pick a color");
        assert!(params.requested_schema.is_some());

        let unknown_mode: CreateElicitationParams = serde_json::from_value(json!({
            "sessionId": "s",
            "mode": "hologram",
            "message": "x"
        }))
        .unwrap();
        assert_eq!(unknown_mode.mode, ElicitationMode::Unknown);

        let url_mode: CreateElicitationParams = serde_json::from_value(json!({
            "requestId": 12,
            "mode": "url",
            "elicitationId": "oauth-1",
            "url": "https://example.com/auth",
            "message": "Sign in"
        }))
        .unwrap();
        assert_eq!(url_mode.mode, ElicitationMode::Url);
        assert_eq!(url_mode.request_id, Some(json!(12)));

        let mut content = serde_json::Map::new();
        content.insert("color".to_owned(), json!("secret-choice-value"));
        let accept = CreateElicitationResponse::Accept { content };
        assert!(
            !format!("{accept:?}").contains("secret-choice-value"),
            "Debug formatting never leaks submitted answers"
        );
        assert_eq!(
            serde_json::to_value(accept).unwrap(),
            json!({ "action": "accept", "content": { "color": "secret-choice-value" } })
        );
        assert_eq!(
            serde_json::to_value(CreateElicitationResponse::Decline).unwrap(),
            json!({ "action": "decline" })
        );
        assert_eq!(
            serde_json::to_value(CreateElicitationResponse::Cancel).unwrap(),
            json!({ "action": "cancel" })
        );

        let cancel: CancelRequestParams =
            serde_json::from_value(json!({ "requestId": "req-1" })).unwrap();
        assert_eq!(cancel.request_id, json!("req-1"));
    }

    #[test]
    fn capabilities_spelled_oddly_read_as_not_advertised_rather_than_failing_the_handshake() {
        let response: InitializeResponse = serde_json::from_value(json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": "yes",
                "promptCapabilities": { "image": true, "audio": 3 },
                "sessionCapabilities": { "resume": {}, "close": null, "list": false },
                "mcpCapabilities": [],
                "somethingNew": { "deeply": ["nested"] }
            },
            "agentInfo": 7,
            "authMethods": [{ "id": "x", "type": "a kind from later" }]
        }))
        .unwrap();

        let capabilities = response.agent_capabilities;
        assert!(!capabilities.load_session);
        assert!(capabilities.prompt_capabilities.image);
        assert!(!capabilities.prompt_capabilities.audio);
        assert!(capabilities.session_capabilities.resume.0);
        assert!(!capabilities.session_capabilities.close.0);
        assert!(!capabilities.session_capabilities.list.0);
        assert!(capabilities.can_resume());
        assert!(response.agent_info.is_none());
    }

    #[test]
    fn an_update_of_a_kind_not_known_or_not_reading_as_its_kind_is_kept_as_its_tag_alone() {
        let unknown = SessionUpdate::decode(json!({
            "sessionUpdate": "hologram_update",
            "secret": "conversation text"
        }));
        let malformed = SessionUpdate::decode(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": 42
        }));
        let untagged = SessionUpdate::decode(json!("not even an object"));

        assert!(matches!(unknown, SessionUpdate::Unknown { ref tag } if tag == "hologram_update"));
        assert!(matches!(malformed, SessionUpdate::Unknown { ref tag } if tag == "tool_call"));
        assert!(matches!(untagged, SessionUpdate::Unknown { ref tag } if tag.is_empty()));
    }

    #[test]
    fn every_received_enum_has_a_fallback_for_a_kind_it_does_not_know() {
        let update = SessionUpdate::decode(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-1",
            "title": "Teleport",
            "kind": "teleport",
            "status": "levitating",
            "content": [
                { "type": "content", "content": { "type": "hologram", "beam": 1 } },
                { "type": "diff", "path": "/a", "newText": "b" },
                { "type": "portal" }
            ]
        }));
        let SessionUpdate::ToolCall(call) = update else {
            panic!("a Tool Call of unknown kinds is still a Tool Call: {update:?}");
        };
        assert_eq!(call.kind, ToolKind::Other);
        assert_eq!(call.status, ToolCallStatus::Unknown);
        assert_eq!(
            call.content,
            vec![
                ToolCallContent::Content {
                    content: ContentBlock::Unknown {
                        kind: "hologram".to_owned()
                    }
                },
                ToolCallContent::Diff {
                    path: "/a".to_owned(),
                    old_text: None,
                    new_text: "b".to_owned()
                },
                ToolCallContent::Unknown {
                    kind: "portal".to_owned()
                },
            ]
        );

        let prompt: PromptResponse =
            serde_json::from_value(json!({ "stopReason": "ran_out_of_coffee" })).unwrap();
        assert_eq!(prompt.stop_reason, StopReason::Unknown);
        let permission: RequestPermissionParams = serde_json::from_value(json!({
            "sessionId": "s",
            "toolCall": { "toolCallId": "call-1", "kind": "teleport" },
            "options": [{ "optionId": "o", "name": "Maybe", "kind": "allow_sometimes" }]
        }))
        .unwrap();
        assert_eq!(permission.options[0].kind, PermissionOptionKind::Unknown);
        assert_eq!(permission.tool_call.kind, Some(ToolKind::Other));
        let SessionUpdate::Notice(notice) = SessionUpdate::decode(json!({
            "sessionUpdate": "notice", "severity": "catastrophic", "title": "t"
        })) else {
            panic!("a notice of unknown severity is still a notice");
        };
        assert_eq!(notice.severity, NoticeSeverity::Unknown);
        let SessionUpdate::CompactionUpdate(compaction) = SessionUpdate::decode(json!({
            "sessionUpdate": "compaction_update", "compactionId": "c", "status": "pondering"
        })) else {
            panic!("a compaction of unknown status is still a compaction");
        };
        assert_eq!(compaction.status, CompactionStatus::Unknown);
    }

    #[test]
    fn legacy_models_and_modes_read_beside_config_options() {
        let setup: SessionSetupResponse = serde_json::from_value(json!({
            "sessionId": "s",
            "models": {
                "currentModelId": "gemini-pro",
                "availableModels": [{ "modelId": "gemini-pro", "name": "Pro" }]
            },
            "modes": {
                "currentModeId": "default",
                "availableModes": [{ "id": "default", "name": "Default" }, { "id": "yolo" }]
            },
            "configOptions": [{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "a",
                "options": [
                    { "group": "g", "name": "Group", "options": [{ "value": "a", "name": "A" }] },
                    { "value": "b", "name": "B" },
                    42
                ]
            }, {
                "id": "brave",
                "name": "Brave",
                "type": "slider",
                "currentValue": 0.5
            }]
        }))
        .unwrap();

        let models = setup.models.unwrap();
        assert_eq!(models.current_model_id, "gemini-pro");
        assert_eq!(models.available_models[0].model_id, "gemini-pro");
        assert_eq!(setup.modes.unwrap().available_modes.len(), 2);
        let options = setup.config_options.unwrap();
        assert_eq!(options[0].kind, ConfigOptionKind::Select);
        assert!(matches!(
            options[0].options.as_slice(),
            [
                ConfigSelectEntry::Group { .. },
                ConfigSelectEntry::Option(_),
                ConfigSelectEntry::Unknown(_)
            ]
        ));
        assert_eq!(options[1].kind, ConfigOptionKind::Unknown);
        assert_eq!(
            serde_json::to_value(SetModelParams {
                session_id: "s",
                model_id: "gemini-pro"
            })
            .unwrap(),
            json!({ "sessionId": "s", "modelId": "gemini-pro" })
        );
    }

    #[test]
    fn a_cancelled_permission_answer_reads_as_acp_spells_it() {
        assert_eq!(
            serde_json::to_value(RequestPermissionResponse {
                outcome: PermissionOutcome::Cancelled
            })
            .unwrap(),
            json!({ "outcome": { "outcome": "cancelled" } })
        );
    }
}

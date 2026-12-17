//! The Broker as MCP: rmcp's streamable-HTTP server transport mounted on the
//! Server's loopback router, behind a gate that answers nothing while the
//! Broker is off and refuses any request whose bearer token names no live
//! Session.
//!
//! What a request is answered also depends on who makes it: `tools/list` names
//! only the Tools its caller is offered, and a call of a Tool its caller is not
//! offered is answered as a call of a Tool the Broker does not have, so a
//! Sidekick's Tools are neither shown to nor run for anyone else (ADR 0042).
//! What a caller is offered is read at each request, as
//! `broker.crossWorkspaceSubagents` stands then, so the list says it is stale
//! at once and a change reaches the very next call (ADR 0095).
//! So may what `initialize` and `server/discover` give as the server's
//! instructions: a few sentences on the Broker for a caller whose harness
//! appends the Agent's whole note to its instructions, as every Native
//! Provider's does, and otherwise — an ACP Provider's, which may have had no
//! other way to be told it — the note itself, written for what that Agent is
//! to the Broker and naming each Tool as the Broker serves it.
//!
//! The transport runs statelessly: every POST is answered on its own, with no
//! MCP session for the Server to keep or expire when a Provider goes away, and
//! a request's caller is whatever its own token names — or, where a call's
//! `_meta` names a native Subagent riding that token's Provider connection,
//! that Subagent (see [`calling_agent`]). An answer is plain JSON
//! unless the Tool reports progress before it finishes, when rmcp answers with
//! an event stream instead so nothing is lost — which is how a long call keeps
//! a harness's idle window open: take the progress token from
//! `context.meta.get_progress_token()` and send `context.peer.notify_progress`.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header::WWW_AUTHENTICATE, request::Parts},
    response::{IntoResponse, Response},
    routing::any,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
        DiscoverResult, Implementation, InitializeRequestParams, InitializeResult, ListToolsResult,
        PaginatedRequestParams, ProgressNotificationParam, RequestMetaObject, ServerCapabilities,
        Tool, ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use serde_json::Value;
use tokio::sync::watch;

use super::{
    BROKER_PATH, BrokerAccess, BrokerCaller, BrokerCalls, BrokerProfile,
    access::CallNames,
    tools::{
        BrokerTool, BrokerTools, ProgressReporter, ToolCall, ToolContent, ToolProgress,
        any_forge_tool_offered,
    },
};
use crate::provider::{ProviderSubagentId, wait_for_shutdown};

/// What the Broker tells an Agent about itself as the MCP session opens, where its harness
/// already appends the Agent's whole note to its instructions, as every Native Provider's does.
const INSTRUCTIONS: &str = "\
Shaman's Broker offers Tools for working across every Provider Shaman hosts, \
beside the Tools your own Provider gives you. Call list_providers to learn \
which Providers, Models and Model Options may be chosen, and spawn_subagent to \
delegate a piece of work to a Subagent on any of them. \
Each tool's description says where it reaches: which workspaces and machines \
a subagent may work in, and how a message reaches one at work. \
Unless the user specifies otherwise, prefer a subagent over working directly \
when exploring or making changes in another workspace, as working there \
directly may require additional approvals. \
Call read_subagent with the session_id spawn_subagent answered with to learn \
how that Subagent is doing and read what it last wrote, send_to_subagent to \
send it more work, and stop_subagent to stop one whose work you no longer need. \
When a subagent settles, Shaman reports it to you as a new message that wakes you \
if your turn has ended, and reports again each further stretch of that work its \
watches or its own subagents wake it into, until nothing of it still runs, so \
once you have nothing left to do but wait on one, end your turn. Call \
wait_subagents only when you must have a subagent's result before your turn ends. \
Call list_workspaces to learn where the user's other work lives: the workspaces \
they work in (often called \"projects\"), each with what it is for. Call move_session to change where a \
session works; its description says which sessions and directories you reach.";

/// Visual authoring sentence appended to [`INSTRUCTIONS`] when HTML visual
/// authoring (`visuals.previewBrowser != disabled`) is available.
const VISUAL_INSTRUCTIONS_WITH_HTML: &str = "\
Prefer clear prose or tables for simple answers, volunteer a Mermaid diagram for flows or \
relationships, volunteer interactive HTML visuals (preview_visual, publish_visual) when \
comparisons or exploration benefit, and honour explicit user preferences; call read_visual_guide \
for authoring and library topics.";

/// Visual authoring sentence appended to [`INSTRUCTIONS`] when HTML visual
/// authoring is disabled (`visuals.previewBrowser == disabled`).
const VISUAL_INSTRUCTIONS_MERMAID_ONLY: &str = "\
Prefer clear prose or tables for simple answers, volunteer a Mermaid diagram when it clarifies \
relationships or flows, and honour explicit user preferences for plain text or a specific format; \
call read_visual_guide for the portable Mermaid subset and renderer limits.";

/// What the Broker adds to [`INSTRUCTIONS`] for an Agent offered any Tool
/// reaching a Forge as the MCP session opens (ADR-0112).
const FORGE_INSTRUCTIONS: &str = "The Broker also offers tools for GitHub pull requests, their checks, \
workflows and issues. Where watch tools are available, use one pull request watch for its checks \
and comments. Reserve workflow watches for specific runs. These tools share the user's rate limit, \
so ask for no more than you need.";

type Transport = StreamableHttpService<BrokerServer, NeverSessionManager>;

#[derive(Clone)]
struct BrokerRoute {
    access: BrokerAccess,
    transport: Transport,
}

/// The Broker's one route, for the loopback router to merge. The transport
/// stops answering its streams once `shutdown` is signalled, so a Server
/// shutting down never waits on a long Tool call.
pub(super) fn router(
    access: BrokerAccess,
    tools: BrokerTools,
    mut shutdown: watch::Receiver<bool>,
) -> Router {
    let config = transport_config();
    let stop = config.cancellation_token.clone();
    tokio::spawn(async move {
        wait_for_shutdown(&mut shutdown).await;
        stop.cancel();
    });
    let transport = StreamableHttpService::new(
        move || Ok(BrokerServer::new(tools.clone())),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    Router::new()
        .route(BROKER_PATH, any(serve))
        .with_state(BrokerRoute { access, transport })
}

/// Stateless, answering in JSON wherever a Tool reports nothing before its
/// result, and — rmcp's default — accepting only loopback `Host` headers.
fn transport_config() -> StreamableHttpServerConfig {
    StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
}

/// Answers nothing while the Broker is off, refuses a request presenting no
/// live token, and otherwise hands the request to the transport carrying the
/// Session its token names.
async fn serve(State(route): State<BrokerRoute>, mut request: Request) -> Response {
    if !route.access.is_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(presented) = route.access.presented(request.headers()) else {
        return (
            StatusCode::UNAUTHORIZED,
            [(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
            "The Broker token is unknown or has been retired",
        )
            .into_response();
    };
    request.extensions_mut().insert(presented.caller);
    request.extensions_mut().insert(presented.calls);
    request.extensions_mut().insert(CallerNote(presented.note));
    route.transport.handle(request).await.map(Body::new)
}

/// The note the calling Agent is told of the Broker, written for what it is to the Broker and
/// naming each Tool as the Broker serves it, where `initialize` answers it rather than the brief
/// [`INSTRUCTIONS`], as the gate in [`serve`] found it beside the caller.
#[derive(Clone)]
struct CallerNote(Option<Arc<str>>);

/// One request's view of the Broker as an MCP server. rmcp builds one per
/// request, so it holds nothing a request could leave behind for the next.
struct BrokerServer {
    tools: BrokerTools,
}

impl BrokerServer {
    fn new(tools: BrokerTools) -> Self {
        Self { tools }
    }

    /// What `initialize` gives the caller as the server's instructions: its
    /// Agent's note, where the gate in [`serve`] carried one, and otherwise
    /// the brief [`INSTRUCTIONS`].
    async fn instructions(&self, context: &RequestContext<RoleServer>) -> String {
        if let Some(note) = caller_note(context) {
            return note.to_string();
        }
        let profile = match caller(context) {
            Some(caller) => Some(self.tools.profile(caller).await),
            None => None,
        };
        let visual = if profile.is_some_and(BrokerProfile::html_authoring_enabled) {
            VISUAL_INSTRUCTIONS_WITH_HTML
        } else {
            VISUAL_INSTRUCTIONS_MERMAID_ONLY
        };
        let note = format!(
            "{INSTRUCTIONS} {} {visual}",
            super::instructions::INACTIVITY_GUIDANCE
        );
        let reaches_a_forge = profile.is_some_and(any_forge_tool_offered);
        if reaches_a_forge {
            format!("{note} {FORGE_INSTRUCTIONS}")
        } else {
            note
        }
    }
}

/// `tool` as a caller offered what `profile` offers is shown it.
fn described(tool: BrokerTool, profile: BrokerProfile) -> Tool {
    Tool::new(
        tool.name(),
        tool.description(profile),
        tool.input_schema(profile),
    )
    .with_title(tool.title())
    .with_annotations(
        ToolAnnotations::with_title(tool.title())
            .read_only(tool.is_read_only())
            .destructive(tool.is_destructive())
            .idempotent(tool.is_idempotent())
            .open_world(tool.is_open_world()),
    )
}

/// The Session whose token the request carried, as the gate in [`serve`]
/// resolved it before the transport saw the request.
fn caller(context: &RequestContext<RoleServer>) -> Option<BrokerCaller> {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<BrokerCaller>())
        .copied()
}

/// The Agent's own note, where the gate in [`serve`] carried one.
fn caller_note(context: &RequestContext<RoleServer>) -> Option<Arc<str>> {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<CallerNote>())
        .and_then(|note| note.0.clone())
}

/// The keys a call's `_meta` names the tool use it is under, as Claude and
/// Copilot spell them. Copilot's is a contract of its own documentation's, which
/// versions before it do not send; Claude's is written of nowhere, and may go. A
/// call under neither names no one.
const TOOL_USE_KEYS: [&str; 2] = ["claudecode/toolUseId", "com.github.copilot/toolCallId"];

/// How a call's `_meta` names the Agent making it. Codex names the thread
/// making each call in `_meta.threadId` — a native Subagent's own thread for
/// that Subagent's call — and a native Codex Subagent is known by its thread's
/// id. The `_meta.sessionId` beside it names the thread at the top of the tree
/// whichever thread calls, so it is never read. Claude's and Copilot's calls
/// name no Agent, but the tool use each is
/// (`docs/validation/0408-subagent-mcp-attribution.md`).
fn calling_agent(meta: &RequestMetaObject) -> CallNames {
    let named = |key: &str| meta.get(key).and_then(Value::as_str);
    CallNames {
        agent: named("threadId").map(ProviderSubagentId::new),
        root_session: named("sessionId").map(ProviderSubagentId::new),
        malformed_agent: meta.get("threadId").is_some_and(|v| !v.is_string()),
        tool_use: TOOL_USE_KEYS.into_iter().find_map(named).map(str::to_owned),
    }
}

impl ServerHandler for BrokerServer {
    fn get_info(&self) -> InitializeResult {
        InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("shaman", env!("CARGO_PKG_VERSION"))
                    .with_title("Shaman Broker"),
            )
    }

    /// Answers as rmcp would, with the caller's instructions: the brief [`INSTRUCTIONS`] for a
    /// harness that appends the Agent's whole note to its instructions already, and otherwise the
    /// note itself, so an Agent nothing else told of the Broker is told by its Broker.
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        context.peer.set_peer_info(request.clone());
        let mut answer = self.negotiate_initialize(&request)?;
        answer.instructions = Some(self.instructions(&context).await);
        Ok(answer)
    }

    /// As rmcp answers `server/discover`, with the caller's own note as [`Self::initialize`]
    /// gives it.
    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        let mut answer = DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.get_info(),
        );
        answer.instructions = Some(self.instructions(&context).await);
        Ok(answer)
    }

    /// Every Tool the Broker serves, saying — as the 2026-07-28 revision
    /// requires of every list — how long the list stays fresh and who may
    /// cache it. Claude 2.1.283 speaks that revision to the Broker once
    /// `server/discover` offers it, and registers none of the Tools from a list
    /// that says neither (`docs/validation/0421-broker-smoke.md`); earlier
    /// revisions carry no such fields, and their clients pass over them.
    ///
    /// The answer promises nothing a harness could hold on to: it is stale at
    /// once, so a harness asks again whenever it wants the list, and it is for
    /// the holder of the token that asked alone — which matters, since what it
    /// lists is what that token's caller is offered. rmcp answers
    /// `server/discover` the same way.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let Some(caller) = caller(&context) else {
            return Err(unidentified_caller());
        };
        let profile = self.tools.profile(caller).await;
        Ok(ListToolsResult::with_all_items(
            BrokerTool::offered_to(profile)
                .map(|tool| described(tool, profile))
                .collect(),
        )
        .with_ttl_ms(0)
        .with_cache_scope(CacheScope::Private))
    }

    /// A Tool's description, which rmcp reads for the shape of its arguments
    /// alone, and so the widest any caller is shown — a Sidekick's; whether a
    /// caller is offered the Tool, and what it may give it, is asked where it
    /// is listed and where it is called.
    fn get_tool(&self, name: &str) -> Option<Tool> {
        BrokerTool::named(name).map(|tool| described(tool, BrokerProfile::SIDEKICK))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(caller) = caller(&context) else {
            return Err(unidentified_caller());
        };
        // Put beside the caller by the same gate, so neither is there without
        // the other.
        let Some(calls) = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<BrokerCalls>())
            .cloned()
        else {
            return Err(unidentified_caller());
        };
        let whole = caller;
        let caller = self
            .tools
            .attribute(caller, &calling_agent(&context.meta), &calls)
            .await;
        // What the caller is offered is read as the Settings stand now, so a
        // change reaches the very next call. A Tool the caller is not offered
        // is no Tool of the Broker's as far as that caller can tell, so the
        // refusal says no more than it would of a name the Broker never had.
        let profile = self.tools.profile(caller).await;
        let named = BrokerTool::named(&request.name);
        // One whose maker cannot be told has what either may; what its parent
        // alone may have had is kept back saying so.
        if let Some(unplaced) = caller.unplaced()
            && let Some(tool) = named.filter(|tool| !tool.is_offered_to(profile))
            && tool.is_offered_to(self.tools.profile(whole).await)
        {
            let refusal = unplaced.refusal(tool.name());
            return Ok(CallToolResult::error(vec![ContentBlock::text(refusal)]).into());
        }
        // One reaching a Forge that a Setting, a posture or a Workspace keeps
        // from a caller it might otherwise be offered to says which: a list
        // read a moment ago may well have named it (ADR-0112).
        if let Some((tool, withheld)) = named
            .and_then(BrokerTool::forge)
            .and_then(|tool| Some((tool, tool.withheld(profile)?)))
        {
            let moved = if tool.changes_a_forge() {
                self.tools.remotes_moved(caller, profile).await
            } else {
                None
            };
            let withheld = moved.map_or(withheld, |moved| {
                format!("{} is not offered: {moved}.", tool.name())
            });
            return Ok(CallToolResult::error(vec![ContentBlock::text(withheld)]).into());
        }
        // When HTML visual authoring is disabled via `visuals.previewBrowser`,
        // withhold `preview_visual` and `publish_visual` at invocation as well
        // as discovery with a clear explanation (a list read moments earlier
        // may still have named them).
        if let Some(tool @ (BrokerTool::PreviewVisual | BrokerTool::PublishVisual)) = named
            && !profile.html_authoring_enabled()
        {
            let withheld = format!(
                "{} is not offered: HTML visual authoring is disabled on this server \
                 (`visuals.previewBrowser` is `disabled`). {}",
                tool.name(),
                crate::preview_browser::FALLBACK_NOTE
            );
            return Ok(CallToolResult::error(vec![ContentBlock::text(withheld)]).into());
        }
        let Some(tool) = named.filter(|tool| tool.is_offered_to(profile)) else {
            return Err(ErrorData::invalid_params(
                format!("The Broker offers no Tool named `{}`", request.name),
                None,
            ));
        };
        if tool.requires_certain_attribution()
            && let Some(refusal) = caller.uncertain_attribution_refusal(tool.name())
        {
            return Ok(CallToolResult::error(vec![ContentBlock::text(refusal)]).into());
        }
        let call = ToolCall {
            caller,
            profile,
            arguments: request.arguments.unwrap_or_default(),
            progress: progress_reporter(&context),
        };
        // A call whose client has gone is cancelled, and a wait stops waiting
        // with it: while the call has answered nothing, once the transport
        // sees the connection close; once it streams progress, when the
        // stream's next write — progress, or the transport's keep-alive every
        // 15 seconds — finds the connection closed and the stream is dropped;
        // and when a stopping Server ends every stream. A client's
        // `notifications/cancelled` comes on a request of its own, which this
        // stateless transport ties to no call, so it cancels nothing; the
        // wait's own timeout bounds it then.
        let answered = tokio::select! {
            answered = self.tools.call(tool, call) => answered,
            () = context.ct.cancelled() => {
                return Err(ErrorData::internal_error("The Broker call was cancelled", None));
            }
        };
        let result = match answered {
            Ok(answer) => {
                let mut result = CallToolResult::structured(answer.structured);
                for extra in answer.extras {
                    match extra {
                        ToolContent::Text(text) => result.content.push(ContentBlock::text(text)),
                        ToolContent::Image {
                            base64_data,
                            mime_type,
                        } => result
                            .content
                            .push(ContentBlock::image(base64_data, mime_type)),
                    }
                }
                result
            }
            Err(refusal) => CallToolResult::error(vec![ContentBlock::text(refusal.to_string())]),
        };
        Ok(result.into())
    }
}

/// What a request is refused with when the gate in [`serve`] carried no
/// caller to it, which every request the transport is handed carries.
fn unidentified_caller() -> ErrorData {
    ErrorData::internal_error("The Broker could not tell which Session is calling", None)
}

/// Where a call reports its progress: an MCP progress notification against
/// the `progressToken` it carried, sent ahead of its answer — which turns that
/// answer into an event stream at once — or nowhere for a call that carried
/// none, since a notification may only name a token its call gave.
fn progress_reporter(context: &RequestContext<RoleServer>) -> Option<ProgressReporter> {
    let token = context.meta.get_progress_token()?;
    let peer = context.peer.clone();
    Some(Box::new(move |progress: ToolProgress| {
        let peer = peer.clone();
        let notification = ProgressNotificationParam::new(token.clone(), progress.progress)
            .with_total(progress.total)
            .with_message(progress.message);
        Box::pin(async move {
            // A client gone before its answer hears nothing more; the call
            // stops with its cancellation.
            if let Err(error) = peer.notify_progress(notification).await {
                tracing::debug!("a Broker call's progress went unheard: {error}");
            }
        })
    }))
}

#[cfg(test)]
mod tests {
    use axum::http::{
        Method,
        header::{ACCEPT, CONTENT_TYPE, HOST},
    };
    use serde_json::{Value, json};

    use super::*;

    /// A Tool that reports progress before it answers, as a long wait must so
    /// a harness's idle window never closes on it.
    struct ReportingProgress;

    impl ServerHandler for ReportingProgress {
        async fn call_tool(
            &self,
            _request: CallToolRequestParams,
            context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            let token = context
                .meta
                .get_progress_token()
                .expect("the call asked for progress");
            context
                .peer
                .notify_progress(ProgressNotificationParam::new(token, 1.0).with_message("waiting"))
                .await
                .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
            Ok(CallToolResult::structured(json!({ "settled": true })).into())
        }
    }

    /// The transport the Broker is served over carries progress notifications
    /// ahead of a long call's answer: its JSON answers turn into an event
    /// stream as soon as a Tool reports progress, rather than losing it.
    #[tokio::test]
    async fn a_tool_reporting_progress_is_answered_with_its_progress_first() {
        let transport = StreamableHttpService::new(
            || Ok(ReportingProgress),
            Arc::new(NeverSessionManager::default()),
            transport_config(),
        );
        let request = Request::builder()
            .method(Method::POST)
            .uri(BROKER_PATH)
            .header(HOST, "127.0.0.1")
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 7,
                    "method": "tools/call",
                    "params": {
                        "name": "wait",
                        "arguments": {},
                        "_meta": { "progressToken": "wait-7" },
                    },
                })
                .to_string(),
            ))
            .expect("a well-formed request");

        let response = transport.handle(request).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("text/event-stream")),
            "progress turns the answer into an event stream"
        );
        let body = axum::body::to_bytes(Body::new(response.into_body()), 64 * 1024)
            .await
            .expect("read the event stream");
        let messages = String::from_utf8(body.to_vec())
            .expect("the event stream is text")
            .split("\n\n")
            .filter_map(|event| {
                let data = event
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<String>();
                serde_json::from_str::<Value>(&data).ok()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            messages
                .iter()
                .map(|message| {
                    message["method"]
                        .as_str()
                        .map_or_else(|| format!("result {}", message["id"]), str::to_owned)
                })
                .collect::<Vec<_>>(),
            ["notifications/progress", "result 7"]
        );
        assert_eq!(messages[0]["params"]["progressToken"], json!("wait-7"));
        assert_eq!(
            messages[1]["result"]["structuredContent"],
            json!({ "settled": true })
        );
    }

    /// A Tool that reports progress until its call is cancelled, and says when
    /// it was, as a wait still waiting does.
    struct ReportingUntilCancelled {
        cancelled: tokio::sync::mpsc::UnboundedSender<()>,
    }

    impl ServerHandler for ReportingUntilCancelled {
        async fn call_tool(
            &self,
            _request: CallToolRequestParams,
            context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            let token = context
                .meta
                .get_progress_token()
                .expect("the call asked for progress");
            let mut progress = 0.0;
            loop {
                tokio::select! {
                    () = context.ct.cancelled() => {
                        let _ = self.cancelled.send(());
                        return Err(ErrorData::internal_error("cancelled", None));
                    }
                    () = tokio::time::sleep(std::time::Duration::from_millis(5)) => {
                        progress += 1.0;
                        let _ = context
                            .peer
                            .notify_progress(ProgressNotificationParam::new(token.clone(), progress))
                            .await;
                    }
                }
            }
        }
    }

    /// A call whose answer is already streaming progress is still cancelled
    /// once its client goes: the event stream, dropped when a write finds the
    /// connection closed, cancels the call — which is how a wait stops waiting
    /// for a harness that gave up on it, at the next progress or keep-alive
    /// it writes.
    #[tokio::test]
    async fn a_call_streaming_progress_is_cancelled_once_its_client_goes() {
        let (cancelled, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let transport = StreamableHttpService::new(
            move || {
                Ok(ReportingUntilCancelled {
                    cancelled: cancelled.clone(),
                })
            },
            Arc::new(NeverSessionManager::default()),
            transport_config(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback listener");
        let address = listener.local_addr().expect("the listener has an address");
        let app = Router::new().route(
            BROKER_PATH,
            any(move |request: Request| {
                let transport = transport.clone();
                async move { transport.handle(request).await.map(Body::new) }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        let mut response = crate::runtime::loopback_http_client()
            .post(format!("http://{address}{BROKER_PATH}"))
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .body(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "wait",
                        "arguments": {},
                        "_meta": { "progressToken": "wait-1" },
                    },
                })
                .to_string(),
            )
            .send()
            .await
            .expect("reach the transport");
        let mut streamed = String::new();
        while !streamed.contains("notifications/progress") {
            let chunk = response
                .chunk()
                .await
                .expect("read the event stream")
                .expect("the call streams progress before it answers");
            streamed.push_str(&String::from_utf8_lossy(&chunk));
        }
        assert!(
            heard.try_recv().is_err(),
            "a call its client still reads is not cancelled"
        );

        drop(response);
        tokio::time::timeout(std::time::Duration::from_secs(10), heard.recv())
            .await
            .expect("the call is cancelled once its client has gone")
            .expect("the Tool says it was cancelled");
        server.abort();
    }
}

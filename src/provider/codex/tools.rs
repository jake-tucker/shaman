//! What one Codex Tool use is to a Transcript, for the items that report nothing but a Tool's
//! use: an MCP tool call, a web search, an image view, an image generation, and a sleep.
//!
//! Codex reports a shell run, an edit, and a collab delegation as items of kinds their own
//! Activities read, so every use reaching here is a Tool Call — but a Broker call that spawns,
//! sends to, or stops a Subagent, which the Subagent row it affects records, so that the call
//! itself is recorded as nothing more.
//!
//! An MCP server's Tool is named by that server and the name it goes by there. Codex's own Tools
//! are named as Codex names them to the Model: `web_search` and `view_image`, and the namespaced
//! `image_gen.imagegen` and `clock.sleep` spelled as Codex's own descriptions of them spell them.
//!
//! Each input reads as the arguments the Tool was called with would, on the one line a
//! [`ToolCallInput`] renders them on — an MCP call's own arguments, and for Codex's own
//! Tools what the item reports of theirs: a search's query, or the page it opened or the pattern
//! it looked for there; the path an image was viewed at; the prompt an image was drawn from; how
//! long a sleep lasted. The output is the text a result carried — an MCP result's text, with the
//! error of a failed call below it, or the path a generated image was saved at, or the reason a
//! generation failed with its message below it — and a Tool whose result the item does not carry
//! has none.
//!
//! Each picture a use returned is handed over as Codex reports it (ADR-0088), and counted among the
//! parts the output leaves out:
//!
//! - An MCP result's image blocks and embedded resources, as the tool sent them. Past about 1 MiB
//!   Codex sends a result as one text block holding the result's JSON with its middle cut out, on a
//!   call marked completed; where that text opens with an image block, the Tool Call has no output
//!   and one picture part, too large, and otherwise it stays text, marked truncated.
//! - `view_image`'s, by the absolute path the item names and nothing else, which the Server reads.
//! - A generated picture's, by the bytes in the item's `result`, or where there are none by the
//!   file it was saved to, which the Server reads; with neither it could not be read. Its output
//!   stays the saved path, the one place a reader learns where the file is.

use serde_json::{Map, Value};

use super::wire::{
    NativeImageGenerationFailure, NativeImageGenerationStatus, NativeMcpContent, NativeMcpToolCall,
    NativeToolCallStatus, NativeToolUse, NativeWebSearch, NativeWebSearchAction,
};
use crate::{
    broker::{BROKER_SERVER_NAME, tool_is_recorded_by_its_row},
    provider::{ProviderToolCallStatus, ToolCallInput, ToolCallPictures},
};

/// Codex's web search Tool, which searches the web and opens and looks through the pages it finds.
const WEB_SEARCH_TOOL: &str = "web_search";

/// Codex's Tool for showing the Model an image from the filesystem.
const VIEW_IMAGE_TOOL: &str = "view_image";

/// Codex's image generation Tool: `imagegen` in the `image_gen` namespace.
const IMAGE_GENERATION_TOOL: &str = "image_gen.imagegen";

/// Codex's interruptible sleep: `sleep` in the `clock` namespace.
const SLEEP_TOOL: &str = "clock.sleep";

/// How the text Codex sends for an MCP result too large for its event opens: as the result's JSON.
const CUT_RESULT_OPENING: &str = r#"{"content":["#;

/// How that text opens where the result's first block is an image. Codex reads each block the tool
/// sent into its MCP library's typed content and writes it out again from there, so a block's
/// `type` comes first whatever order the tool wrote its fields in.
const CUT_IMAGE_OPENING: &str = r#"{"content":[{"type":"image""#;

/// The mark Codex leaves where it cut the middle out of a text: `…` and the count of characters
/// cut, then this, and `…`.
const CUT_MARK: &str = " chars truncated…";

/// A Tool Call as far as one item of its use says: the Tool's name, the MCP server hosting it
/// where one does, and its input, where the item already carries it.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct PresentedToolCall {
    pub(super) name: String,
    pub(super) server: Option<String>,
    pub(super) input: Option<ToolCallInput>,
}

/// How a Tool Call settles, read from the completed item of its use.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct ToolCallOutcome {
    pub(super) output: String,
    /// Whether `output` is a text Codex cut short.
    pub(super) output_truncated: bool,
    pub(super) status: ProviderToolCallStatus,
    /// How many parts of the result were no text and so are left out of `output`, every picture
    /// part among them.
    pub(super) omitted_parts: u32,
    /// Each picture part the result returned, in its order.
    pub(super) pictures: ToolCallPictures,
}

impl ToolCallOutcome {
    /// A Tool Call settling `status` with `output` and nothing left out of it.
    fn of(output: String, status: ProviderToolCallStatus) -> Self {
        Self {
            output,
            output_truncated: false,
            status,
            omitted_parts: 0,
            pictures: ToolCallPictures::new(),
        }
    }

    /// The same, with one part left out of it: the picture part `pictures` holds.
    fn with_picture(mut self, pictures: ToolCallPictures) -> Self {
        self.omitted_parts = u32::try_from(pictures.len()).unwrap_or(u32::MAX);
        self.pictures = pictures;
        self
    }
}

impl NativeToolUse {
    /// The item this use is reported as, whose identity names its Tool Call.
    pub(super) fn item_id(&self) -> &str {
        match self {
            Self::Mcp(call) => &call.id,
            Self::WebSearch(search) => &search.id,
            Self::ImageView(view) => &view.id,
            Self::ImageGeneration(generation) => &generation.id,
            Self::Sleep(sleep) => &sleep.id,
        }
    }

    /// Whether another Activity records this use, so that it is no Tool Call: a Broker call whose
    /// effect is the row it opens or settles: a Subagent it spawns, sends to, or stops, or a Session
    /// it begins.
    pub(super) fn is_recorded_elsewhere(&self) -> bool {
        matches!(
            self,
            Self::Mcp(call)
                if call.server == BROKER_SERVER_NAME && tool_is_recorded_by_its_row(&call.tool)
        )
    }

    /// The Tool Call this use is recorded as, as far as this item of it says.
    pub(super) fn tool_call(&self) -> PresentedToolCall {
        let (name, server, arguments) = match self {
            Self::Mcp(call) => (
                call.tool.clone(),
                Some(call.server.clone()),
                Some(call.arguments.clone()),
            ),
            Self::WebSearch(search) => (WEB_SEARCH_TOOL.to_owned(), None, web_search_input(search)),
            Self::ImageView(view) => (
                VIEW_IMAGE_TOOL.to_owned(),
                None,
                Some(arguments([("path", Some(Value::from(view.path.as_str())))])),
            ),
            Self::ImageGeneration(generation) => (
                IMAGE_GENERATION_TOOL.to_owned(),
                None,
                generation
                    .revised_prompt
                    .as_deref()
                    .map(|prompt| arguments([("prompt", Some(Value::from(prompt)))])),
            ),
            Self::Sleep(sleep) => (
                SLEEP_TOOL.to_owned(),
                None,
                sleep
                    .duration_ms
                    .map(|duration| arguments([("duration_ms", Some(Value::from(duration)))])),
            ),
        };
        PresentedToolCall {
            input: arguments
                .map(|arguments| ToolCallInput::of(server.as_deref(), &name, &arguments)),
            name,
            server,
        }
    }

    /// How the Tool Call settles, when this is the completed item of its use.
    pub(super) fn outcome(&self) -> ToolCallOutcome {
        match self {
            Self::Mcp(call) => mcp_outcome(call),
            Self::ImageGeneration(generation) => {
                if generation.status == NativeImageGenerationStatus::Failed {
                    return ToolCallOutcome::of(
                        generation
                            .failure
                            .as_ref()
                            .map(image_generation_failure)
                            .unwrap_or_default(),
                        ProviderToolCallStatus::Failed,
                    );
                }
                let saved_path = generation
                    .saved_path
                    .clone()
                    .filter(|path| !path.is_empty());
                let mut pictures = ToolCallPictures::new();
                match (&generation.result, &saved_path) {
                    (Some(result), _) => pictures.push_image(result),
                    (None, Some(saved_path)) => pictures.push_file(saved_path),
                    (None, None) => pictures.push_without_bytes(),
                }
                ToolCallOutcome::of(
                    saved_path.unwrap_or_default(),
                    ProviderToolCallStatus::Completed,
                )
                .with_picture(pictures)
            }
            Self::ImageView(view) => {
                let mut pictures = ToolCallPictures::new();
                pictures.push_file(&view.path);
                ToolCallOutcome::of(String::new(), ProviderToolCallStatus::Completed)
                    .with_picture(pictures)
            }
            Self::WebSearch(_) | Self::Sleep(_) => {
                ToolCallOutcome::of(String::new(), ProviderToolCallStatus::Completed)
            }
        }
    }
}

/// How an MCP call settles: its result's text, with the error of a failed call below it, and each
/// image block and embedded resource it returned, as the tool sent them; or, where Codex cut the
/// result short, what [`cut_result`] reads of it.
fn mcp_outcome(call: &NativeMcpToolCall) -> ToolCallOutcome {
    let status = if call.status == NativeToolCallStatus::Failed || call.error.is_some() {
        ProviderToolCallStatus::Failed
    } else {
        ProviderToolCallStatus::Completed
    };
    let content = call
        .result
        .as_ref()
        .map_or(&[][..], |result| result.content.as_slice());
    if let Some(cut) = cut_result(call) {
        if cut.starts_with(CUT_IMAGE_OPENING) {
            let mut pictures = ToolCallPictures::new();
            pictures.push_too_large();
            return ToolCallOutcome::of(String::new(), status).with_picture(pictures);
        }
        return ToolCallOutcome {
            output_truncated: true,
            ..ToolCallOutcome::of(cut.to_owned(), status)
        };
    }
    let mut output = content
        .iter()
        .filter_map(|block| match block {
            NativeMcpContent::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut omitted = 0_u32;
    let mut pictures = ToolCallPictures::new();
    for block in content {
        match block {
            NativeMcpContent::Text(_) => continue,
            NativeMcpContent::Image(Some(data)) => pictures.push_image(data),
            NativeMcpContent::Image(None) => pictures.push_without_bytes(),
            NativeMcpContent::Blob(blob) => pictures.push_blob(blob),
            NativeMcpContent::Omitted => {}
        }
        omitted = omitted.saturating_add(1);
    }
    if let Some(error) = &call.error {
        push_error(&mut output, &error.message);
    }
    ToolCallOutcome {
        omitted_parts: omitted,
        pictures,
        ..ToolCallOutcome::of(output, status)
    }
}

/// The text Codex sent in place of an MCP result past about 1 MiB, where `call`'s result is one:
/// a call marked completed whose only block is text that opens as a result's JSON and holds the
/// mark Codex leaves where it cut the middle out. Known that narrowly, since nothing else says it
/// is one; fitted to Codex 0.167.0, and looked at again when its pin moves.
fn cut_result(call: &NativeMcpToolCall) -> Option<&str> {
    if call.status != NativeToolCallStatus::Completed || call.error.is_some() {
        return None;
    }
    let [NativeMcpContent::Text(text)] = call.result.as_ref()?.content.as_slice() else {
        return None;
    };
    (text.starts_with(CUT_RESULT_OPENING) && holds_a_cut_mark(text)).then_some(text.as_str())
}

/// Whether `text` holds the mark Codex leaves where it cut a text's middle out:
/// `…7342995 chars truncated…`.
fn holds_a_cut_mark(text: &str) -> bool {
    text.match_indices('…').any(|(at, opening)| {
        let after = &text[at + opening.len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && after[digits..].starts_with(CUT_MARK)
    })
}

/// A web search's input: the query it searched — or, where it gave several and no one query,
/// them all — or the page it opened, or the page and the pattern it looked for there. Codex's
/// own reading of the search stands in for an action this build does not know, and a search not
/// yet named has no input.
fn web_search_input(search: &NativeWebSearch) -> Option<Value> {
    let read = search
        .query
        .as_deref()
        .filter(|query| !query.is_empty())
        .map(Value::from);
    let input = match &search.action {
        Some(NativeWebSearchAction::Search { query, queries }) => {
            match (query.as_deref().filter(|query| !query.is_empty()), queries) {
                (None, Some(queries)) if !queries.is_empty() => {
                    arguments([("queries", Some(Value::from(queries.clone())))])
                }
                (query, _) => arguments([("query", query.map(Value::from).or(read))]),
            }
        }
        Some(NativeWebSearchAction::OpenPage { url }) => {
            arguments([("url", url.as_deref().map(Value::from))])
        }
        Some(NativeWebSearchAction::FindInPage { url, pattern }) => arguments([
            ("url", url.as_deref().map(Value::from)),
            ("pattern", pattern.as_deref().map(Value::from)),
        ]),
        Some(NativeWebSearchAction::Other) | None => arguments([("query", read)]),
    };
    input
        .as_object()
        .is_some_and(|arguments| !arguments.is_empty())
        .then_some(input)
}

/// The arguments a Tool called with `pairs` was given, leaving out each it was not.
fn arguments<const N: usize>(pairs: [(&str, Option<Value>); N]) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .filter_map(|(key, value)| Some((key.to_owned(), value?)))
            .collect::<Map<_, _>>(),
    )
}

/// What a failed image generation's output reads: the reason Codex gave, as Codex spells it, with
/// any message that came with it below.
fn image_generation_failure(failure: &NativeImageGenerationFailure) -> String {
    let mut output = failure.reason.clone();
    if let Some(message) = &failure.message {
        push_error(&mut output, message);
    }
    output
}

/// Adds a failed call's error below the result text `output` holds, unless the result already
/// ends by saying it.
fn push_error(output: &mut String, error: &str) {
    if error.trim().is_empty() || output.trim_end().ends_with(error.trim_end()) {
        return;
    }
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(error);
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::wire::{NativeToolUse, tool_use_item as tool_use};
    use super::{PresentedToolCall, ToolCallInput, ToolCallOutcome, ToolCallPictures};
    use crate::provider::ProviderToolCallStatus;

    fn mcp(server: &str, tool: &str, status: &str, result: Value, error: Value) -> NativeToolUse {
        tool_use(json!({
            "type": "mcpToolCall",
            "id": "call",
            "server": server,
            "tool": tool,
            "status": status,
            "arguments": {"session_id": "child"},
            "result": result,
            "error": error,
            "durationMs": null,
        }))
    }

    /// The picture parts `push` hands over.
    fn pictures(push: impl FnOnce(&mut ToolCallPictures)) -> ToolCallPictures {
        let mut pictures = ToolCallPictures::new();
        push(&mut pictures);
        pictures
    }

    fn presented(name: &str, server: Option<&str>, input: Option<&str>) -> PresentedToolCall {
        PresentedToolCall {
            name: name.to_owned(),
            server: server.map(str::to_owned),
            input: input.map(ToolCallInput::rendered),
        }
    }

    #[test]
    fn only_the_brokers_calls_that_stand_as_a_row_of_their_own_are_recorded_elsewhere() {
        for tool in [
            "spawn_subagent",
            "send_to_subagent",
            "stop_subagent",
            "begin_session",
        ] {
            assert!(
                mcp("shaman", tool, "inProgress", Value::Null, Value::Null).is_recorded_elsewhere(),
                "{tool} is its row's to record"
            );
        }
        for tool in [
            "list_providers",
            "read_subagent",
            "wait_subagents",
            "list_sessions",
            "send_prompt",
            "move_session",
        ] {
            let call = mcp("shaman", tool, "inProgress", Value::Null, Value::Null);
            assert!(!call.is_recorded_elsewhere(), "{tool} is a Tool Call");
            assert_eq!(
                call.tool_call(),
                presented(tool, Some("shaman"), Some("session_id=child"))
            );
        }
        assert!(
            !mcp(
                "elsewhere",
                "spawn_subagent",
                "inProgress",
                Value::Null,
                Value::Null
            )
            .is_recorded_elsewhere(),
            "another server's Tool of the same name is a Tool Call"
        );
    }

    #[test]
    fn an_mcp_result_reads_its_text_and_counts_every_other_block_as_omitted() {
        let call = mcp(
            "browser",
            "screenshot",
            "completed",
            json!({"content": [
                {"type": "text", "text": "Captured"},
                {"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"},
                {"type": "resource", "resource": {"uri": "file:///a", "text": "not output"}},
                {"type": "text", "text": "Saved"},
                {"type": "futureBlock"},
                {"no": "type"},
            ]}),
            Value::Null,
        );
        assert_eq!(
            call.outcome(),
            ToolCallOutcome {
                output: "Captured\nSaved".to_owned(),
                output_truncated: false,
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 4,
                // The image block is a picture part; a resource holding text is none.
                pictures: pictures(|pictures| pictures.push_image("iVBORw0KGgo=")),
            }
        );
    }

    #[test]
    fn a_failed_mcp_call_is_failed_with_its_error_below_any_result() {
        let error_only = mcp(
            "linear",
            "list_issues",
            "failed",
            Value::Null,
            json!({"message": "connection refused"}),
        );
        assert_eq!(
            error_only.outcome(),
            ToolCallOutcome {
                output: "connection refused".to_owned(),
                output_truncated: false,
                status: ProviderToolCallStatus::Failed,
                omitted_parts: 0,
                pictures: ToolCallPictures::new(),
            }
        );
        let both = mcp(
            "linear",
            "list_issues",
            "failed",
            json!({"content": [{"type": "text", "text": "partial"}]}),
            json!({"message": "timed out"}),
        );
        assert_eq!(both.outcome().output, "partial\ntimed out");
        let restated = mcp(
            "linear",
            "list_issues",
            "failed",
            json!({"content": [{"type": "text", "text": "Error: timed out\n"}]}),
            json!({"message": "timed out"}),
        );
        assert_eq!(
            restated.outcome().output,
            "Error: timed out\n",
            "an error the result already ends by saying is not repeated"
        );
        let error_result = mcp(
            "github",
            "create_issue",
            "failed",
            json!({"content": [{"type": "text", "text": "A title is required"}]}),
            Value::Null,
        );
        assert_eq!(
            error_result.outcome(),
            ToolCallOutcome {
                output: "A title is required".to_owned(),
                output_truncated: false,
                status: ProviderToolCallStatus::Failed,
                omitted_parts: 0,
                pictures: ToolCallPictures::new(),
            },
            "a result the Tool marked as an error fails the call with the result standing"
        );
        let unknown = mcp(
            "github",
            "create_issue",
            "futureStatus",
            Value::Null,
            json!({"message": "refused"}),
        );
        assert_eq!(
            unknown.outcome().status,
            ProviderToolCallStatus::Failed,
            "an error fails a call whatever status it is reported under"
        );
    }

    fn web_search(query: &str, action: Value) -> NativeToolUse {
        tool_use(json!({"type": "webSearch", "id": "ws", "query": query, "action": action}))
    }

    #[test]
    fn a_web_search_reads_what_it_searched_once_codex_says() {
        let input = |search: NativeToolUse| search.tool_call().input;
        assert_eq!(
            input(web_search("", Value::Null)),
            None,
            "a search started before Codex knows its query has no input yet"
        );
        assert_eq!(
            input(web_search(
                "rust",
                json!({"type": "search", "query": "rust", "queries": null})
            ))
            .as_ref()
            .map(ToolCallInput::as_str),
            Some("query=rust")
        );
        assert_eq!(
            input(web_search(
                "rust ...",
                json!({"type": "search", "query": null, "queries": ["rust", "tokio"]})
            ))
            .as_ref()
            .map(ToolCallInput::as_str),
            Some(r#"queries=["rust","tokio"]"#),
            "several queries with no one query are read in full"
        );
        assert_eq!(
            input(web_search(
                "https://docs.rs",
                json!({"type": "openPage", "url": "https://docs.rs"})
            ))
            .as_ref()
            .map(ToolCallInput::as_str),
            Some("url=https://docs.rs")
        );
        assert_eq!(
            input(web_search(
                "spawn in https://docs.rs",
                json!({"type": "findInPage", "url": "https://docs.rs", "pattern": "spawn"})
            ))
            .as_ref()
            .map(ToolCallInput::as_str),
            Some("url=https://docs.rs pattern=spawn")
        );
        assert_eq!(
            input(web_search(
                "what Codex read",
                json!({"type": "futureAction"})
            ))
            .as_ref()
            .map(ToolCallInput::as_str),
            Some("query=what Codex read"),
            "Codex's own reading stands in for an action this build does not know"
        );
        assert_eq!(
            web_search("rust", Value::Null).tool_call(),
            presented("web_search", None, Some("query=rust"))
        );
        assert_eq!(
            web_search("rust", Value::Null).outcome(),
            ToolCallOutcome {
                output: String::new(),
                output_truncated: false,
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 0,
                pictures: ToolCallPictures::new(),
            }
        );
    }

    #[test]
    fn codexs_own_tools_are_named_as_codex_names_them() {
        let view = tool_use(json!({"type": "imageView", "id": "view", "path": "chart.png"}));
        assert_eq!(
            view.tool_call(),
            presented("view_image", None, Some("path=chart.png"))
        );
        assert_eq!(view.outcome().output, "");

        let sleep = tool_use(json!({"type": "sleep", "id": "nap", "durationMs": 1500}));
        assert_eq!(
            sleep.tool_call(),
            presented("clock.sleep", None, Some("duration_ms=1500"))
        );
        assert_eq!(sleep.outcome().status, ProviderToolCallStatus::Completed);

        let started = tool_use(json!({
            "type": "imageGeneration", "id": "gen", "status": "in_progress",
            "revisedPrompt": null, "result": "",
        }));
        assert_eq!(
            started.tool_call(),
            presented("image_gen.imagegen", None, None),
            "a generation started before its prompt is settled has no input yet"
        );
        let drawn = tool_use(json!({
            "type": "imageGeneration", "id": "gen", "status": "completed",
            "revisedPrompt": "A fox", "result": "iVBORw0KGgo=", "savedPath": "fox.png",
        }));
        assert_eq!(
            drawn.tool_call().input.as_ref().map(ToolCallInput::as_str),
            Some("prompt=A fox")
        );
        assert_eq!(
            drawn.outcome(),
            ToolCallOutcome {
                output: "fox.png".to_owned(),
                output_truncated: false,
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 1,
                pictures: pictures(|pictures| pictures.push_image("iVBORw0KGgo=")),
            }
        );
        let failed = tool_use(json!({
            "type": "imageGeneration", "id": "gen", "status": "failed",
            "revisedPrompt": "A fox", "result": "",
            "failure": {"type": "usageLimitExceeded", "limitId": "images", "resetsAt": null},
        }));
        assert_eq!(
            failed.outcome(),
            ToolCallOutcome {
                output: "usageLimitExceeded".to_owned(),
                output_truncated: false,
                status: ProviderToolCallStatus::Failed,
                omitted_parts: 0,
                pictures: ToolCallPictures::new(),
            }
        );
    }

    #[test]
    fn a_failed_image_generation_says_why_it_failed() {
        let failed = |failure: Value| {
            tool_use(json!({
                "type": "imageGeneration", "id": "gen", "status": "failed",
                "revisedPrompt": "A fox", "result": "", "failure": failure,
            }))
            .outcome()
        };
        assert_eq!(
            failed(json!({"type": "contentPolicy", "message": "The prompt was refused."})).output,
            "contentPolicy\nThe prompt was refused.",
            "a failure this build has not heard of is read by its reason, its message below"
        );
        assert_eq!(
            failed(json!({"type": "usageLimitExceeded", "message": ""})).output,
            "usageLimitExceeded",
            "an empty message adds nothing"
        );
        assert_eq!(
            failed(Value::Null),
            ToolCallOutcome {
                output: String::new(),
                output_truncated: false,
                status: ProviderToolCallStatus::Failed,
                omitted_parts: 0,
                pictures: ToolCallPictures::new(),
            },
            "a failure Codex gives no reason for is still failed"
        );
        let completed = tool_use(json!({
            "type": "imageGeneration", "id": "gen", "status": "completed",
            "revisedPrompt": "A fox", "result": "iVBORw0KGgo=", "savedPath": "fox.png",
            "failure": null,
        }));
        assert_eq!(completed.outcome().output, "fox.png");
    }

    /// `path` under a root of this platform's own, so it is absolute here: `/work/a.png` is a
    /// relative path on Windows.
    fn rooted(path: &str) -> String {
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        std::path::Path::new(root)
            .join(path)
            .to_str()
            .expect("a path of text")
            .to_owned()
    }

    #[test]
    fn view_image_hands_over_the_path_it_names_and_counts_one_part() {
        let path = rooted("work/chart.png");
        let path = path.as_str();
        let view = tool_use(json!({"type": "imageView", "id": "view", "path": path}));
        assert_eq!(
            view.outcome(),
            ToolCallOutcome {
                output: String::new(),
                output_truncated: false,
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 1,
                pictures: pictures(|pictures| pictures.push_file(path)),
            }
        );
        assert_eq!(
            view.outcome().pictures.files(),
            [std::path::Path::new(path)],
            "the file is to be read"
        );
    }

    /// A generated picture is its `result`'s bytes; with none, the file it was saved to; with
    /// neither, it could not be read. Its output stays the saved path whichever is read.
    #[test]
    fn a_generated_picture_is_its_result_or_else_its_saved_file_and_counts_one_part() {
        let generation = |fields: Value| {
            let mut item = json!({
                "type": "imageGeneration", "id": "gen", "status": "completed",
                "revisedPrompt": "A fox",
            });
            item.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            tool_use(item).outcome()
        };
        let saved_path = rooted("generated/fox.png");
        let saved_path = saved_path.as_str();
        let with_both = generation(json!({"result": "iVBORw0KGgo=", "savedPath": saved_path}));
        assert_eq!(with_both.output, saved_path);
        assert_eq!(with_both.omitted_parts, 1);
        assert_eq!(
            with_both.pictures,
            pictures(|pictures| pictures.push_image("iVBORw0KGgo="))
        );
        for no_result in [
            json!({"result": "", "savedPath": saved_path}),
            json!({"fileId": "file_1", "savedPath": saved_path}),
        ] {
            let saved = generation(no_result.clone());
            assert_eq!(saved.output, saved_path, "{no_result}");
            assert_eq!(saved.omitted_parts, 1);
            assert_eq!(
                saved.pictures.files(),
                [std::path::Path::new(saved_path)],
                "{no_result}: the saved file is to be read"
            );
        }
        let neither = generation(json!({"result": ""}));
        assert_eq!(neither.output, "");
        assert_eq!(neither.omitted_parts, 1);
        assert_eq!(
            neither.pictures,
            pictures(ToolCallPictures::push_without_bytes)
        );
    }

    /// The text Codex sends for an MCP result past about 1 MiB, as it cuts one: the result's JSON
    /// with `…N chars truncated…` in place of its middle.
    fn cut(opening: &str) -> Value {
        json!({"content": [{
            "type": "text",
            "text": format!(
                r#"{opening}iVBORw0KGgo…7342995 chars truncated…AAAAASUVORK5CYII=","mimeType":"image/png"}}],"isError":false}}"#
            ),
        }]})
    }

    #[test]
    fn a_cut_result_opening_with_an_image_block_has_no_output_and_one_part_too_large() {
        let call = mcp(
            "pictures",
            "big_picture",
            "completed",
            cut(r#"{"content":[{"type":"image","data":""#),
            Value::Null,
        );
        assert_eq!(
            call.outcome(),
            ToolCallOutcome {
                output: String::new(),
                output_truncated: false,
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 1,
                pictures: pictures(ToolCallPictures::push_too_large),
            }
        );
    }

    #[test]
    fn a_cut_result_opening_with_anything_else_stays_text_marked_truncated() {
        let opening = r#"{"content":[{"type":"text","text":"Captured"},{"type":"image","data":""#;
        let outcome = mcp("pictures", "two", "completed", cut(opening), Value::Null).outcome();
        assert!(outcome.output.starts_with(opening));
        assert!(outcome.output_truncated);
        assert_eq!(outcome.omitted_parts, 0);
        assert!(outcome.pictures.is_empty());
    }

    /// The cut result is known narrowly: anything short of its whole shape reads as it is.
    #[test]
    fn only_a_completed_calls_one_text_block_shaped_as_a_cut_result_is_one() {
        let shaped = r#"{"content":[{"type":"image","data":""#;
        let read = |status: &str, result: Value, error: Value| {
            mcp("pictures", "big_picture", status, result, error).outcome()
        };
        let not_cut = [
            read("failed", cut(shaped), Value::Null),
            read("completed", cut(shaped), json!({"message": "refused"})),
            read(
                "completed",
                json!({"content": [{"type": "text", "text": format!("{shaped}AAAA\"}}]}}")}]}),
                Value::Null,
            ),
            read(
                "completed",
                json!({"content": [
                    {"type": "text", "text": format!("Read {shaped}…3 chars truncated…")},
                ]}),
                Value::Null,
            ),
            read(
                "completed",
                json!({"content": [
                    cut(shaped)["content"][0].clone(),
                    {"type": "text", "text": "after"},
                ]}),
                Value::Null,
            ),
            read(
                "completed",
                json!({"content": [{
                    "type": "text",
                    "text": format!("{shaped}…many chars truncated…"),
                }]}),
                Value::Null,
            ),
        ];
        for outcome in not_cut {
            assert!(!outcome.output_truncated, "{outcome:?}");
            assert!(outcome.pictures.is_empty(), "{outcome:?}");
            assert!(outcome.output.contains(shaped), "{outcome:?}");
        }
    }

    #[test]
    fn an_mcp_results_pictures_are_its_image_blocks_and_its_resources_holding_one() {
        let call = mcp(
            "pictures",
            "mixed",
            "failed",
            json!({"content": [
                {"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"},
                {"type": "image", "mimeType": "image/png"},
                {"type": "resource", "resource": {"uri": "file:///a.png", "blob": "iVBORw0KGgo="}},
                {"type": "resource", "resource": {"uri": "file:///a.bin", "blob": "AAAA"}},
                {"type": "resource_link", "uri": "file:///a.png", "name": "a.png"},
            ]}),
            Value::Null,
        );
        let outcome = call.outcome();
        assert_eq!(outcome.status, ProviderToolCallStatus::Failed);
        assert_eq!(outcome.omitted_parts, 5, "every part that is no text");
        assert_eq!(
            outcome.pictures,
            pictures(|pictures| {
                pictures.push_image("iVBORw0KGgo=");
                pictures.push_without_bytes();
                pictures.push_blob("iVBORw0KGgo=");
                pictures.push_blob("AAAA");
            }),
            "a failed call's pictures are handed over all the same"
        );
        assert_eq!(
            outcome.pictures.len(),
            3,
            "a blob that is no picture is no part"
        );
    }
}

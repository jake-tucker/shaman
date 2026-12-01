//! One ACP tool call, projected onto the row it stands as in the Transcript.
//!
//! The row is chosen from the call's kind as it opens and kept, whatever a later update says of
//! its kind, so an Approval asked for the call finds the row it gates: an `execute` call is a
//! Command, an `edit`, `delete` or `move` a File Change, and every other a Tool Call. Updates
//! replace what they name of the call whole, and each brings the row what it now says: a Tool
//! Call's input, a File Change's files and the diff it proposes, the output each replacement of
//! `content` appends to what streamed before it, and the call's settling.
//!
//! A Command's text cannot change once its row stands, so an `execute` call that opens with no
//! command among its arguments, and is not yet running, waits for them before its row opens: it
//! opens as its arguments name a command, as it starts to run or report output, or as it settles,
//! standing as its title where its arguments never named one.
//!
//! In a session holding the Broker, a call of one of its Tools stands as a Tool Call of the
//! server `shaman`, named as the Broker serves it, whatever kind the Provider gives it, so what
//! the Broker withholds of its arguments is withheld; and one whose own row records it, in the
//! caller's Transcript or a Subagent's, stands in no row at all.

use std::path::PathBuf;

use serde_json::Value;

use super::text_of;
use crate::{
    broker::{BROKER_SERVER_NAME, tool_is_recorded_by_its_row},
    protocol::{FileChange, FileRead, ReadLayout},
    provider::{
        ProviderActivityId, ProviderCommandStatus, ProviderEvent, ProviderFileChangeStatus,
        ProviderToolCallStatus, ReportedDiffBody, ReportedFileDiff, ToolCallInput,
        ToolCallPictures,
        acp::wire::{
            ContentBlock, ToolCall, ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolKind,
        },
        command_presentation::present_command,
        unified_hunks::hunks,
    },
};

/// The row a tool call stands as, chosen as it opens and kept.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    Command,
    FileChange,
    ToolCall,
}

impl Row {
    fn of(kind: ToolKind) -> Self {
        match kind {
            ToolKind::Execute => Self::Command,
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move => Self::FileChange,
            ToolKind::Read
            | ToolKind::Search
            | ToolKind::Think
            | ToolKind::Fetch
            | ToolKind::SwitchMode
            | ToolKind::Other => Self::ToolCall,
        }
    }
}

/// How far a Tool Call row's input is known.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InputSource {
    /// Not at all.
    Unknown,
    /// Only from the title describing the call, which its arguments replace once they arrive.
    Described,
    /// From its arguments.
    Arguments,
}

/// How a row settles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Settling {
    Completed,
    Failed,
    Interrupted,
}

impl Settling {
    fn command(self) -> ProviderCommandStatus {
        match self {
            Self::Completed => ProviderCommandStatus::Completed,
            Self::Failed => ProviderCommandStatus::Failed,
            Self::Interrupted => ProviderCommandStatus::Interrupted,
        }
    }

    fn file_change(self) -> ProviderFileChangeStatus {
        match self {
            Self::Completed => ProviderFileChangeStatus::Completed,
            Self::Failed => ProviderFileChangeStatus::Failed,
            Self::Interrupted => ProviderFileChangeStatus::Interrupted,
        }
    }

    fn tool_call(self) -> ProviderToolCallStatus {
        match self {
            Self::Completed => ProviderToolCallStatus::Completed,
            Self::Failed => ProviderToolCallStatus::Failed,
            Self::Interrupted => ProviderToolCallStatus::Interrupted,
        }
    }
}

/// What advancing a call brought its row, and whether its row opened with it: an Activity that
/// stands after the Message and Reasoning being written, and so closes them.
pub(super) struct Advance {
    pub(super) opened: bool,
    pub(super) events: Vec<ProviderEvent>,
}

/// One tool call of the running Turn, as every update of it so far says it stands.
pub(super) struct Tool {
    activity_id: ProviderActivityId,
    row: Row,
    /// The kind it opened as, which decides how its files change.
    kind: ToolKind,
    call: ToolCall,
    /// Whether its row stands in the Transcript yet.
    opened: bool,
    /// The output streamed so far.
    streamed: String,
    /// A Tool Call row's name and MCP server, fixed as it opens, and how far its input is known.
    name: String,
    server: Option<String>,
    input: InputSource,
    /// A File Change's files, and the diffs it last proposed.
    changes: Vec<FileChange>,
    proposed: Vec<ReportedFileDiff>,
    settled: bool,
    /// Whether it stands in no row at all: a call of a Broker Tool whose own row, in the
    /// caller's Transcript or a Subagent's, records it.
    unrecorded: bool,
}

impl Tool {
    /// The call as it opens, in a session that holds the Broker where `holds_broker` says so, in
    /// which a call of one of its Tools stands as the Broker's own.
    pub(super) fn new(call: ToolCall, holds_broker: bool) -> Self {
        let brokered = holds_broker
            .then(|| super::super::broker::broker_tool(&call))
            .flatten();
        let (name, server) = match brokered {
            Some(tool) => (tool.to_owned(), Some(BROKER_SERVER_NAME.to_owned())),
            None => {
                let McpTool { server, tool } = McpTool::of(call.meta.as_ref());
                let name = call
                    .name
                    .clone()
                    .filter(|name| !name.is_empty())
                    .or(tool)
                    .or_else(|| (!call.title.is_empty()).then(|| call.title.clone()))
                    .unwrap_or_else(|| "tool".to_owned());
                (name, server)
            }
        };
        Self {
            activity_id: ProviderActivityId::new(call.tool_call_id.clone()),
            // A Broker Tool's call is a Tool Call whatever kind the Provider gives it.
            row: if brokered.is_some() {
                Row::ToolCall
            } else {
                Row::of(call.kind)
            },
            unrecorded: brokered.is_some_and(tool_is_recorded_by_its_row),
            kind: call.kind,
            call,
            opened: false,
            streamed: String::new(),
            name,
            server,
            input: InputSource::Unknown,
            changes: Vec::new(),
            proposed: Vec::new(),
            settled: false,
        }
    }

    pub(super) fn is_settled(&self) -> bool {
        self.settled
    }

    /// The call as every update of it so far says it stands.
    pub(super) fn call(&self) -> &ToolCall {
        &self.call
    }

    pub(super) fn merge(&mut self, update: ToolCallUpdate) {
        self.call.merge(update);
    }

    /// What the call's latest state says that its row has not yet been told: nothing ever, for a
    /// call that stands in no row.
    pub(super) fn advance(&mut self) -> Advance {
        if self.unrecorded {
            self.settled |= self.settling().is_some();
            return Advance {
                opened: false,
                events: Vec::new(),
            };
        }
        let mut events = Vec::new();
        let opened = !self.opened && self.may_open();
        if opened {
            self.opened = true;
            events.push(self.open());
        }
        if !self.opened {
            return Advance { opened, events };
        }
        match self.row {
            Row::ToolCall => events.extend(self.input_known()),
            Row::FileChange => events.extend(self.files_reported()),
            Row::Command => {}
        }
        events.extend(self.output_delta());
        if let Some(settling) = self.settling() {
            self.settled = true;
            events.push(self.completion(settling));
        }
        Advance { opened, events }
    }

    /// The settling of a row still standing open as its Turn is interrupted.
    pub(super) fn interrupted(&mut self) -> Option<ProviderEvent> {
        if !self.opened || self.settled {
            return None;
        }
        self.settled = true;
        Some(self.completion(Settling::Interrupted))
    }

    /// Whether the call's row may stand yet: a Command's only once its command is known or it
    /// runs, and every other at once.
    fn may_open(&self) -> bool {
        self.row != Row::Command
            || command_argument(self.call.raw_input.as_ref()).is_some()
            || self.call.status != ToolCallStatus::Pending
            || !output_text(&self.call.content).is_empty()
    }

    fn open(&mut self) -> ProviderEvent {
        let activity_id = self.activity_id.clone();
        match self.row {
            Row::Command => {
                let (command, cwd) = command_line(&self.call);
                ProviderEvent::CommandStarted {
                    activity_id,
                    command,
                    cwd,
                    read: None,
                }
            }
            Row::FileChange => {
                self.changes = file_changes(self.kind, &self.call);
                ProviderEvent::FileChangeStarted {
                    activity_id,
                    changes: self.changes.clone(),
                }
            }
            Row::ToolCall => {
                let input = self.input().map(|(input, source)| {
                    self.input = source;
                    input
                });
                ProviderEvent::ToolCallStarted {
                    activity_id,
                    name: self.name.clone(),
                    server: self.server.clone(),
                    input,
                    read: self.read(),
                }
            }
        }
    }

    /// A Tool Call's input as it becomes known after its row opened: arguments arriving replace
    /// whatever stood for them, and a title is taken only where nothing did.
    fn input_known(&mut self) -> Option<ProviderEvent> {
        let (input, source) = self.input()?;
        let replaces = match self.input {
            InputSource::Unknown => true,
            InputSource::Described => source == InputSource::Arguments,
            InputSource::Arguments => false,
        };
        if !replaces {
            return None;
        }
        self.input = source;
        Some(ProviderEvent::ToolCallInputKnown {
            activity_id: self.activity_id.clone(),
            input,
            read: self.read(),
        })
    }

    /// A File Change's files, where they changed, and the diff it proposes before it settles.
    fn files_reported(&mut self) -> Vec<ProviderEvent> {
        let mut events = Vec::new();
        let changes = file_changes(self.kind, &self.call);
        if changes != self.changes {
            self.changes = changes;
            events.push(ProviderEvent::FileChangeUpdated {
                activity_id: self.activity_id.clone(),
                changes: self.changes.clone(),
            });
        }
        let diffs = reported_diffs(self.kind, &self.call);
        if self.settling().is_none() && !diffs.is_empty() && diffs != self.proposed {
            self.proposed = diffs.clone();
            events.push(ProviderEvent::FileChangeProposed {
                activity_id: self.activity_id.clone(),
                diffs,
            });
        }
        events
    }

    /// What the call's output now appends to what has streamed of it: a replacement that does not
    /// begin with what streamed is a rewrite, and adds nothing. A File Change streams none.
    fn output_delta(&mut self) -> Option<ProviderEvent> {
        if self.row == Row::FileChange {
            return None;
        }
        let output = output_text(&self.call.content);
        let content = output
            .strip_prefix(self.streamed.as_str())
            .filter(|appended| !appended.is_empty())?
            .to_owned();
        self.streamed = output;
        let activity_id = self.activity_id.clone();
        Some(match self.row {
            Row::Command => ProviderEvent::CommandOutputDelta {
                activity_id,
                content,
            },
            Row::ToolCall | Row::FileChange => ProviderEvent::ToolCallOutputDelta {
                activity_id,
                content,
            },
        })
    }

    fn settling(&self) -> Option<Settling> {
        match self.call.status {
            ToolCallStatus::Completed => Some(Settling::Completed),
            ToolCallStatus::Failed => Some(Settling::Failed),
            ToolCallStatus::Pending | ToolCallStatus::InProgress | ToolCallStatus::Unknown => None,
        }
    }

    fn completion(&self, settling: Settling) -> ProviderEvent {
        let activity_id = self.activity_id.clone();
        match self.row {
            Row::Command => ProviderEvent::CommandCompleted {
                activity_id,
                status: settling.command(),
                exit_status: exit_status(self.call.raw_output.as_ref()),
            },
            Row::FileChange => {
                let diffs = reported_diffs(self.kind, &self.call);
                ProviderEvent::FileChangeCompleted {
                    activity_id,
                    status: settling.file_change(),
                    // A change not made keeps the diff it proposed (ADR-0085).
                    diffs: (settling == Settling::Completed && !diffs.is_empty()).then_some(diffs),
                }
            }
            Row::ToolCall => {
                let (omitted_parts, pictures) = returned_parts(&self.call.content);
                ProviderEvent::ToolCallCompleted {
                    activity_id,
                    status: settling.tool_call(),
                    omitted_parts,
                    pictures,
                }
            }
        }
    }

    /// A Tool Call row's input, and where it is read from: its arguments, or failing them the
    /// title describing the call, where that says more than its name.
    fn input(&self) -> Option<(ToolCallInput, InputSource)> {
        match &self.call.raw_input {
            Some(arguments) if !arguments.is_null() => Some((
                ToolCallInput::of(self.server.as_deref(), &self.name, arguments),
                InputSource::Arguments,
            )),
            _ if !self.call.title.is_empty() && self.call.title != self.name => Some((
                ToolCallInput::described(&self.call.title),
                InputSource::Described,
            )),
            _ => None,
        }
    }

    /// The one file a `read` names, where it names one.
    fn read(&self) -> Option<FileRead> {
        match (self.call.kind, self.call.locations.as_slice()) {
            (ToolKind::Read, [only]) if !only.path.is_empty() => Some(FileRead {
                path: PathBuf::from(&only.path),
                layout: ReadLayout::Plain,
            }),
            _ => None,
        }
    }
}

/// The MCP server hosting a call and the tool's name there, as a Provider's `_meta` names them:
/// under `mcp` at its top, or under one key of its own, as Gemini CLI's `gemini-cli` does.
#[derive(Debug, Default, Eq, PartialEq)]
pub(in crate::provider::acp) struct McpTool {
    pub(in crate::provider::acp) server: Option<String>,
    pub(in crate::provider::acp) tool: Option<String>,
}

impl McpTool {
    pub(in crate::provider::acp) fn of(meta: Option<&Value>) -> Self {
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

/// The command an `execute` call's arguments name, in `command` or `cmd`, a string or an argv.
pub(in crate::provider::acp) fn command_argument(arguments: Option<&Value>) -> Option<String> {
    ["command", "cmd"]
        .iter()
        .find_map(|field| match arguments?.get(field)? {
            Value::String(command) if !command.is_empty() => Some(command.clone()),
            Value::Array(argv) => {
                let argv = argv.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?;
                (!argv.is_empty()).then(|| {
                    shlex::try_join(argv.iter().copied()).unwrap_or_else(|_| argv.join(" "))
                })
            }
            _ => None,
        })
}

/// The command an `execute` call runs, and the directory it runs in where the call says, read
/// from its arguments' command and `cwd`; a command reported with no directory has any leading
/// change of directory lifted out as one. A call whose arguments name no command stands as its
/// title.
pub(in crate::provider::acp) fn command_line(call: &ToolCall) -> (String, Option<PathBuf>) {
    let arguments = call.raw_input.as_ref();
    let cwd = arguments
        .and_then(|arguments| arguments.get("cwd")?.as_str())
        .filter(|cwd| !cwd.is_empty())
        .map(PathBuf::from);
    match (command_argument(arguments), cwd) {
        (Some(command), Some(cwd)) => (command, Some(cwd)),
        (Some(command), None) => {
            let presented = present_command(command);
            (presented.command, presented.cwd)
        }
        (None, _) => (call.title.clone(), None),
    }
}

/// The text a call's content holds, each text block in order, a line apart.
fn output_text(content: &[ToolCallContent]) -> String {
    text_of(content.iter().filter_map(|entry| match entry {
        ToolCallContent::Content { content } => Some(content),
        _ => None,
    }))
}

/// How many parts of a call's result are not text, and the pictures among them (ADR-0088).
fn returned_parts(content: &[ToolCallContent]) -> (u32, ToolCallPictures) {
    let mut omitted = 0_u32;
    let mut pictures = ToolCallPictures::new();
    for entry in content {
        let ToolCallContent::Content { content } = entry else {
            continue;
        };
        match content {
            ContentBlock::Image { data, .. } if !data.is_empty() => pictures.push_image(data),
            ContentBlock::Image { .. } => pictures.push_without_bytes(),
            ContentBlock::Resource { resource } => {
                if let Some(blob) = resource.get("blob").and_then(Value::as_str) {
                    pictures.push_blob(blob);
                }
            }
            ContentBlock::Audio { .. } | ContentBlock::ResourceLink { .. } => {}
            ContentBlock::Text { .. } | ContentBlock::Missing | ContentBlock::Unknown { .. } => {
                continue;
            }
        }
        omitted = omitted.saturating_add(1);
    }
    (omitted, pictures)
}

/// The exit status a command's raw output states, where it states one.
fn exit_status(raw_output: Option<&Value>) -> Option<i32> {
    ["exitCode", "exit_code", "exitStatus", "exit_status"]
        .iter()
        .find_map(|field| raw_output?.get(field)?.as_i64())
        .and_then(|status| i32::try_from(status).ok())
}

/// The files a File Change changes: those its diffs name, or failing any, its locations, a
/// `move` naming two of them moving the first to the second.
fn file_changes(kind: ToolKind, call: &ToolCall) -> Vec<FileChange> {
    let mut changes = Vec::<FileChange>::new();
    let mut push = |change: FileChange| {
        if !changes.contains(&change) {
            changes.push(change);
        }
    };
    let mut any_diff = false;
    for entry in &call.content {
        if let ToolCallContent::Diff {
            path,
            old_text,
            new_text,
        } = entry
            && !path.is_empty()
        {
            any_diff = true;
            push(diff_change(kind, path, old_text.as_deref(), new_text));
        }
    }
    if any_diff {
        return changes;
    }
    let paths = call
        .locations
        .iter()
        .filter(|location| !location.path.is_empty())
        .map(|location| PathBuf::from(&location.path))
        .collect::<Vec<_>>();
    match (kind, paths.as_slice()) {
        (ToolKind::Move, [from, to]) => push(FileChange::Update {
            path: from.clone(),
            moved_to: Some(to.clone()),
        }),
        (ToolKind::Delete, paths) => paths
            .iter()
            .for_each(|path| push(FileChange::Delete { path: path.clone() })),
        (_, paths) => paths.iter().for_each(|path| {
            push(FileChange::Update {
                path: path.clone(),
                moved_to: None,
            });
        }),
    }
    changes
}

/// What a `diff` says became of its file: deleted, where a deletion leaves it empty; created,
/// where it had no text before; and otherwise updated.
fn diff_change(kind: ToolKind, path: &str, old_text: Option<&str>, new_text: &str) -> FileChange {
    let path = PathBuf::from(path);
    match old_text {
        _ if kind == ToolKind::Delete && new_text.is_empty() => FileChange::Delete { path },
        None => FileChange::Add { path },
        Some(_) => FileChange::Update {
            path,
            moved_to: None,
        },
    }
}

/// The diffs a File Change's `diff` content reports (ADR-0085): a deleted file's whole old text,
/// a created file's whole new text, and an updated file's hunks, built with three lines of
/// context. An update that changes nothing gives no diff.
fn reported_diffs(kind: ToolKind, call: &ToolCall) -> Vec<ReportedFileDiff> {
    call.content
        .iter()
        .filter_map(|entry| {
            let ToolCallContent::Diff {
                path,
                old_text,
                new_text,
            } = entry
            else {
                return None;
            };
            if path.is_empty() {
                return None;
            }
            let change = diff_change(kind, path, old_text.as_deref(), new_text);
            let body = match (&change, old_text) {
                (FileChange::Delete { .. }, old) => {
                    ReportedDiffBody::WholeText(old.clone().unwrap_or_default())
                }
                (_, None) => ReportedDiffBody::WholeText(new_text.clone()),
                (_, Some(old)) => ReportedDiffBody::Hunks(hunks(old, new_text)?),
            };
            Some(ReportedFileDiff { change, body })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_diff_updating_a_file_reports_three_line_hunks_and_one_creating_or_deleting_whole_text() {
        let call = |kind, content: Value| -> ToolCall {
            serde_json::from_value(json!({
                "toolCallId": "c", "kind": kind, "content": content
            }))
            .unwrap()
        };
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let new = "1\n2\n3\n4\nfive\n6\n7\n8\n";

        let updated = reported_diffs(
            ToolKind::Edit,
            &call(
                "edit",
                json!([{ "type": "diff", "path": "/w/a", "oldText": old, "newText": new }]),
            ),
        );
        assert_eq!(
            updated,
            vec![ReportedFileDiff {
                change: FileChange::Update {
                    path: PathBuf::from("/w/a"),
                    moved_to: None
                },
                body: ReportedDiffBody::Hunks(
                    "@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n".to_owned()
                ),
            }]
        );
        let created = reported_diffs(
            ToolKind::Edit,
            &call(
                "edit",
                json!([{ "type": "diff", "path": "/w/b", "newText": "new\n" }]),
            ),
        );
        assert_eq!(
            created[0],
            ReportedFileDiff {
                change: FileChange::Add {
                    path: PathBuf::from("/w/b")
                },
                body: ReportedDiffBody::WholeText("new\n".to_owned()),
            }
        );
        let deleted = reported_diffs(
            ToolKind::Delete,
            &call(
                "delete",
                json!([{ "type": "diff", "path": "/w/c", "oldText": "gone\n", "newText": "" }]),
            ),
        );
        assert_eq!(
            deleted[0],
            ReportedFileDiff {
                change: FileChange::Delete {
                    path: PathBuf::from("/w/c")
                },
                body: ReportedDiffBody::WholeText("gone\n".to_owned()),
            }
        );
        let unchanged = reported_diffs(
            ToolKind::Edit,
            &call(
                "edit",
                json!([{ "type": "diff", "path": "/w/d", "oldText": "x\n", "newText": "x\n" }]),
            ),
        );
        assert!(
            unchanged.is_empty(),
            "an update changing nothing gives no diff"
        );
    }

    #[test]
    fn a_command_is_read_from_its_arguments_with_a_leading_change_of_directory_lifted() {
        let call = |raw_input: Value, title: &str| -> ToolCall {
            serde_json::from_value(json!({
                "toolCallId": "c", "kind": "execute", "title": title, "rawInput": raw_input
            }))
            .unwrap()
        };
        let root = if cfg!(windows) { "C:/w" } else { "/w" };
        assert_eq!(
            command_line(&call(
                json!({ "command": format!("cd {root} && cargo test") }),
                "Run"
            )),
            ("cargo test".to_owned(), Some(PathBuf::from(root)))
        );
        assert_eq!(
            command_line(&call(json!({ "cmd": ["ls", "-la", "a b"] }), "Run")),
            ("ls -la 'a b'".to_owned(), None)
        );
        assert_eq!(
            command_line(&call(
                json!({ "command": "cd /x && make", "cwd": root }),
                "Run"
            )),
            ("cd /x && make".to_owned(), Some(PathBuf::from(root))),
            "a directory the call names is the one it runs in, and the command stands whole"
        );
        assert_eq!(
            command_line(&call(Value::Null, "git status --short")),
            ("git status --short".to_owned(), None),
            "with no command among its arguments, its title stands verbatim"
        );
    }

    #[test]
    fn an_mcp_tool_is_named_by_the_server_and_tool_its_meta_gives() {
        let named = |server: &str, tool: &str| McpTool {
            server: Some(server.to_owned()),
            tool: Some(tool.to_owned()),
        };
        assert_eq!(
            McpTool::of(Some(&json!({
                "gemini-cli": { "mcp": { "server_name": "shaman", "tool_name": "list_providers" } }
            }))),
            named("shaman", "list_providers")
        );
        assert_eq!(
            McpTool::of(Some(
                &json!({ "mcp": { "serverName": "docs", "toolName": "search" } })
            )),
            named("docs", "search")
        );
        assert_eq!(McpTool::of(Some(&json!(["no"]))), McpTool::default());
    }
}

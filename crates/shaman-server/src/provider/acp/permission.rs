//! What an ACP Provider asks permission for, governed by Shaman under `ApprovalPosture::Acp`
//! (ADR 0093).
//!
//! ACP defines how a Provider asks — `session/request_permission`, naming the tool call and the
//! options it may be answered with — but no posture deciding which asks reach the user. Shaman
//! holds its own: `ask` raises each as an Approval, `dontAsk` declines each and `allowAll` allows
//! each, neither raising one. Whatever the answer, it is the Provider's first `allow_once` or
//! `reject_once` option, never an `*_always` one, which some Providers write into their own
//! configuration; where the option needed is not offered, the request is answered `cancelled`.
//!
//! Accepting for the session allows once and remembers, for the rest of the Session's life on
//! this Server, an allowance [`Scope`]d to what was asked: a command's executable, edits apart
//! from deletions, reads apart from searches, a fetch's host, or one named tool. The allowance
//! lives in the runtime's memory alone, under the Shaman Session it was given in
//! ([`SessionMemory`]), so it outlasts the Provider's process stopping while the Session waits
//! idle, goes with the Session, and is never written anywhere.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex as StdMutex,
};

use serde_json::Value;

use super::{
    broker::{BrokerHold, broker_tool},
    memory::SessionMemory,
    projection::tool::{command_argument, command_line},
    wire::{
        McpTool, PermissionOption, PermissionOptionKind, PermissionOutcome, ToolCall,
        ToolCallContent, ToolKind,
    },
};
use crate::{
    protocol::{
        AcpPermissions, Approval, ApprovalId, ApprovalPosture, ApprovalSubject, ProviderId,
        SessionId,
    },
    provider::{ProviderActivityId, ProviderError},
};

/// How Shaman answers a permission request, before it is matched to the options offered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Reply {
    Allow,
    Reject,
}

impl Reply {
    /// What `posture` answers a request with on its own, where it answers any.
    pub(super) fn under(posture: AcpPermissions) -> Option<Self> {
        match posture {
            AcpPermissions::DontAsk => Some(Self::Reject),
            AcpPermissions::AllowAll => Some(Self::Allow),
            // A posture this build does not know errs toward asking.
            AcpPermissions::Ask | AcpPermissions::Unknown => None,
        }
    }

    /// The first option offered that answers this way once, or `cancelled` where none does.
    pub(super) fn outcome(self, options: &[PermissionOption]) -> PermissionOutcome {
        let kind = match self {
            Self::Allow => PermissionOptionKind::AllowOnce,
            Self::Reject => PermissionOptionKind::RejectOnce,
        };
        options.iter().find(|option| option.kind == kind).map_or(
            PermissionOutcome::Cancelled,
            |option| PermissionOutcome::Selected {
                option_id: option.option_id.clone(),
            },
        )
    }
}

/// What a request asks permission for, as an Approval names it: an `execute` call a Command, an
/// `edit`, `delete` or `move` a File Change, a `read` a Read, a `fetch` a Network request, and
/// every other a Tool.
pub(super) fn subject(call: &ToolCall, execution_directory: &Path) -> ApprovalSubject {
    match call.kind {
        ToolKind::Execute => {
            let (command, cwd) = command_line(call);
            ApprovalSubject::Command {
                command,
                cwd: cwd.or_else(|| Some(execution_directory.to_owned())),
                actions: Vec::new(),
            }
        }
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => ApprovalSubject::FileChange {
            paths: paths(call),
            grant_root: None,
        },
        ToolKind::Read => match paths(call).into_iter().next() {
            Some(path) => ApprovalSubject::Read { path },
            None => other_tool(call),
        },
        ToolKind::Fetch => ApprovalSubject::Network {
            host_or_url: target(call).unwrap_or_else(|| call.title.clone()),
        },
        ToolKind::Search | ToolKind::Think | ToolKind::SwitchMode | ToolKind::Other => {
            other_tool(call)
        }
    }
}

/// What the request says of itself beyond its subject: the call's title, where it says more.
pub(super) fn reason(call: &ToolCall, subject: &ApprovalSubject) -> Option<String> {
    let title = call.title.trim();
    let said = match subject {
        ApprovalSubject::Command { command, .. } => command.as_str(),
        ApprovalSubject::OtherTool { name, .. } => name.as_str(),
        ApprovalSubject::Network { host_or_url } => host_or_url.as_str(),
        _ => "",
    };
    (!title.is_empty() && title != said).then(|| title.to_owned())
}

fn other_tool(call: &ToolCall) -> ApprovalSubject {
    let McpTool { server, tool } = McpTool::of(call.meta.as_ref());
    let name = named(call)
        .or(tool)
        .or_else(|| (!call.title.is_empty()).then(|| call.title.clone()))
        .unwrap_or_else(|| "tool".to_owned());
    ApprovalSubject::OtherTool {
        name: match server {
            Some(server) => format!("{server}/{name}"),
            None => name,
        },
        input: call.raw_input.clone().unwrap_or(Value::Null),
    }
}

/// The name the Provider gives the call's tool, where it gives one.
fn named(call: &ToolCall) -> Option<String> {
    call.name.clone().filter(|name| !name.trim().is_empty())
}

/// Every file a call names: in the diffs it proposes, the locations it reports, and the path its
/// arguments give, each once.
fn paths(call: &ToolCall) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut push = |path: &str| {
        let path = PathBuf::from(path);
        if !path.as_os_str().is_empty() && !paths.contains(&path) {
            paths.push(path);
        }
    };
    for entry in &call.content {
        if let ToolCallContent::Diff { path, .. } = entry {
            push(path);
        }
    }
    for location in &call.locations {
        push(&location.path);
    }
    if let Some(arguments) = &call.raw_input {
        for field in ["path", "file_path", "filePath", "abs_path"] {
            if let Some(path) = arguments.get(field).and_then(Value::as_str) {
                push(path);
            }
        }
    }
    paths
}

/// The URL a `fetch` call's arguments name.
fn target(call: &ToolCall) -> Option<String> {
    let arguments = call.raw_input.as_ref()?;
    ["url", "uri", "href"]
        .iter()
        .find_map(|field| arguments.get(field)?.as_str())
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
}

/// What one Accept for Session allows from then on.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum Scope {
    /// Every command running this executable, as a command's first word names it.
    Executable(String),
    /// This command exactly, where its first word cannot safely stand for it.
    Command(String),
    /// Every edit and move of a file.
    FileEdits,
    /// Every deletion of a file.
    FileDeletes,
    Reads,
    Searches,
    /// Every fetch from this host.
    Host(String),
    /// This fetch exactly, where it names no host.
    Target(String),
    /// Every call of this named tool, on this MCP server where it runs on one.
    Tool {
        server: Option<String>,
        name: String,
    },
}

/// Programs that run whatever follows them, by name without any extension, so an allowance of
/// one would allow every command.
const RUNS_ANOTHER: [&str; 24] = [
    "sudo",
    "doas",
    "runas",
    "env",
    "command",
    "exec",
    "eval",
    "xargs",
    "nohup",
    "time",
    "nice",
    "timeout",
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ksh",
    "cmd",
    "powershell",
    "pwsh",
    "wsl",
    "start",
    "busybox",
];

/// What accepting `call` for the session allows from then on, where accepting it for the session
/// allows anything beyond it: never every command, every switch of mode, or every unnamed tool,
/// and nothing at all for a command or fetch whose arguments do not name what it runs or reaches.
pub(super) fn scope(call: &ToolCall) -> Option<Scope> {
    match call.kind {
        ToolKind::Execute => {
            // The command exactly as it runs, never as it is presented to a reader, which may
            // lift a shell or a change of directory out of it.
            if let Some(command) = command_argument(call.raw_input.as_ref()) {
                let command = command.trim();
                return Some(match executable(command) {
                    Some(executable) => Scope::Executable(executable),
                    None => Scope::Command(command.to_owned()),
                });
            }
            // A title only describes the command, and may be the same for every one ("Terminal"),
            // so it stands for nothing: accepting such a call allows it once and records nothing.
            None
        }
        ToolKind::Edit | ToolKind::Move => Some(Scope::FileEdits),
        ToolKind::Delete => Some(Scope::FileDeletes),
        ToolKind::Read => Some(Scope::Reads),
        ToolKind::Search => Some(Scope::Searches),
        ToolKind::Fetch => {
            // As for a command, a title alone stands for no fetch in particular.
            let target = target(call)?;
            Some(
                match reqwest::Url::parse(&target)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                {
                    Some(host) => Scope::Host(host),
                    None => Scope::Target(target),
                },
            )
        }
        ToolKind::SwitchMode => None,
        ToolKind::Think | ToolKind::Other => {
            let McpTool { server, tool } = McpTool::of(call.meta.as_ref());
            let name = named(call).or(tool)?;
            Some(Scope::Tool { server, name })
        }
    }
}

/// The executable a command runs, where its first word can safely stand for the whole: one
/// command of plain words — no shell joining another to it, redirecting it or expanding into
/// it, no quoting or escape whose reading differs between shells, no variable set ahead of it —
/// whose program does not run whatever follows it.
fn executable(command: &str) -> Option<String> {
    if command.contains([
        ';', '&', '|', '<', '>', '`', '$', '\\', '"', '\'', '\n', '\r',
    ]) {
        return None;
    }
    let first = command.split_whitespace().next()?;
    if first.contains('=') {
        return None;
    }
    if RUNS_ANOTHER
        .iter()
        .any(|runs| program_name(first).eq_ignore_ascii_case(runs))
    {
        return None;
    }
    Some(first.to_owned())
}

/// A command's first word as the program it names, on any platform: the last part of a path
/// split at either kind of separator, without its extension, so `C:/Windows/System32/cmd.exe`
/// and `/bin/sh` are `cmd` and `sh` wherever the Server runs.
fn program_name(word: &str) -> &str {
    let file = word.rsplit(['/', '\\']).next().unwrap_or(word);
    match file.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => file,
    }
}

/// One Session's permission requests: the posture they are met with, which changes as the user
/// changes it, and every one raised as an Approval and not yet decided.
pub(super) struct PermissionRequests {
    provider: ProviderId,
    /// The Shaman Session the requests are made in, whose allowances outlast this process;
    /// none for a session an Errand opens, which keeps none.
    session_id: Option<SessionId>,
    execution_directory: PathBuf,
    posture: StdMutex<AcpPermissions>,
    held: StdMutex<HashMap<ApprovalId, Held>>,
    memory: SessionMemory,
    /// Whether the session holds the Broker, whose Tools are allowed whatever the posture.
    broker: BrokerHold,
}

/// A request raised as an Approval: what answers it, and what accepting it for the session would
/// allow.
pub(super) struct Held {
    pub(super) request_id: Value,
    pub(super) options: Vec<PermissionOption>,
    pub(super) scope: Option<Scope>,
}

/// What a Session makes of a permission request.
pub(super) enum Handling {
    /// Answered at once, raising nothing.
    Answer(PermissionOutcome),
    /// Raised to the user as this Approval, linked to the tool call's row where there is one.
    Raise {
        approval: Approval,
        tool_activity_id: ProviderActivityId,
    },
}

impl PermissionRequests {
    pub(super) fn new(
        provider: ProviderId,
        session_id: Option<SessionId>,
        execution_directory: PathBuf,
        posture: Option<&ApprovalPosture>,
        memory: SessionMemory,
    ) -> Self {
        let requests = Self {
            provider,
            session_id,
            execution_directory,
            posture: StdMutex::new(AcpPermissions::default()),
            held: StdMutex::new(HashMap::new()),
            memory,
            broker: BrokerHold::NotHeld,
        };
        if let Some(posture) = posture {
            // A posture of another Provider's governs nothing here; this one asks.
            let _ = requests.adopt(posture);
        }
        requests
    }

    /// The requests of a session holding the Broker where `broker` says so: a request for a call
    /// of one of its Tools is then allowed at once, raising nothing under any posture, since the
    /// Broker governs what its own Tools may do (ADR 0043).
    pub(super) fn holding_broker(mut self, broker: BrokerHold) -> Self {
        self.broker = broker;
        self
    }

    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<ApprovalId, Held>> {
        self.held.lock().expect("ACP Approval lock is not poisoned")
    }

    /// Meets every permission request from now on as `posture` says, leaving every Approval
    /// already raised to the user, who has yet to decide it.
    pub(super) fn adopt(&self, posture: &ApprovalPosture) -> Result<(), ProviderError> {
        match posture {
            ApprovalPosture::Acp {
                provider_id,
                permissions,
            } if *provider_id == self.provider => {
                *self
                    .posture
                    .lock()
                    .expect("ACP posture lock is not poisoned") = *permissions;
                Ok(())
            }
            _ => Err(ProviderError::new(
                "the approval posture belongs to another provider",
            )),
        }
    }

    /// What the Session makes of a request for `call`, which `options` may answer.
    pub(super) fn handle(
        &self,
        request_id: Value,
        call: &ToolCall,
        options: Vec<PermissionOption>,
    ) -> Handling {
        if self.broker == BrokerHold::Held && broker_tool(call).is_some() {
            return Handling::Answer(Reply::Allow.outcome(&options));
        }
        let posture = *self
            .posture
            .lock()
            .expect("ACP posture lock is not poisoned");
        if let Some(reply) = Reply::under(posture) {
            return Handling::Answer(reply.outcome(&options));
        }
        let scope = scope(call);
        if let (Some(session_id), Some(scope)) = (self.session_id, &scope)
            && self.memory.allows(session_id, scope)
        {
            return Handling::Answer(Reply::Allow.outcome(&options));
        }
        let subject = subject(call, &self.execution_directory);
        let approval = Approval {
            id: ApprovalId::new(),
            reason: reason(call, &subject),
            subject,
        };
        self.held().insert(
            approval.id,
            Held {
                request_id,
                options,
                scope,
            },
        );
        Handling::Raise {
            approval,
            tool_activity_id: ProviderActivityId::new(call.tool_call_id.clone()),
        }
    }

    /// Takes the request Approval `id` was raised for out of those waiting on a Decision.
    pub(super) fn take(&self, id: ApprovalId) -> Option<Held> {
        self.held().remove(&id)
    }

    /// Lets go of every Approval raised: their Turn has settled, or its requests were answered
    /// `cancelled`.
    pub(super) fn forget_all(&self) {
        self.held().clear();
    }

    /// Allows `scope` for the rest of the Session's life on this Server, where the requests are
    /// a Session's at all.
    pub(super) fn allow_for_session(&self, scope: Scope) {
        if let Some(session_id) = self.session_id {
            self.memory.allow(session_id, scope);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(value: Value) -> ToolCall {
        serde_json::from_value(value).expect("a tool call")
    }

    fn option(id: &str, kind: &str) -> PermissionOption {
        serde_json::from_value(json!({ "optionId": id, "name": id, "kind": kind })).unwrap()
    }

    fn selected(outcome: PermissionOutcome) -> Option<String> {
        match outcome {
            PermissionOutcome::Selected { option_id } => Some(option_id),
            PermissionOutcome::Cancelled => None,
        }
    }

    #[test]
    fn a_reply_takes_the_first_once_option_and_never_an_always_one() {
        let options = [
            option("always", "allow_always"),
            option("yes", "allow_once"),
            option("yes-too", "allow_once"),
            option("never", "reject_always"),
            option("no", "reject_once"),
        ];

        assert_eq!(
            selected(Reply::Allow.outcome(&options)).as_deref(),
            Some("yes")
        );
        assert_eq!(
            selected(Reply::Reject.outcome(&options)).as_deref(),
            Some("no")
        );
        assert_eq!(
            selected(Reply::Allow.outcome(&[option("always", "allow_always")])),
            None,
            "an allowance only offered for always is answered cancelled"
        );
        assert_eq!(
            selected(Reply::Reject.outcome(&[option("never", "reject_always")])),
            None
        );
    }

    #[test]
    fn a_posture_answers_on_its_own_only_where_it_does_not_ask() {
        assert_eq!(Reply::under(AcpPermissions::Ask), None);
        assert_eq!(Reply::under(AcpPermissions::Unknown), None);
        assert_eq!(Reply::under(AcpPermissions::DontAsk), Some(Reply::Reject));
        assert_eq!(Reply::under(AcpPermissions::AllowAll), Some(Reply::Allow));
    }

    #[test]
    fn each_kind_of_call_is_the_subject_its_approval_names() {
        let workspace = PathBuf::from("workspace");
        assert_eq!(
            subject(
                &call(
                    json!({ "toolCallId": "c", "kind": "execute", "title": "Run tests",
                              "rawInput": { "command": "cargo test" } })
                ),
                &workspace
            ),
            ApprovalSubject::Command {
                command: "cargo test".to_owned(),
                cwd: Some(workspace.clone()),
                actions: Vec::new(),
            }
        );
        assert_eq!(
            subject(
                &call(json!({ "toolCallId": "c", "kind": "move",
                              "locations": [{ "path": "a.rs" }, { "path": "b.rs" }] })),
                &workspace
            ),
            ApprovalSubject::FileChange {
                paths: vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")],
                grant_root: None,
            }
        );
        assert_eq!(
            subject(
                &call(json!({ "toolCallId": "c", "kind": "edit", "content": [
                    { "type": "diff", "path": "src/lib.rs", "newText": "x" }
                ]})),
                &workspace
            ),
            ApprovalSubject::FileChange {
                paths: vec![PathBuf::from("src/lib.rs")],
                grant_root: None,
            }
        );
        assert_eq!(
            subject(
                &call(
                    json!({ "toolCallId": "c", "kind": "read", "rawInput": { "path": "README.md" } })
                ),
                &workspace
            ),
            ApprovalSubject::Read {
                path: PathBuf::from("README.md")
            }
        );
        assert_eq!(
            subject(
                &call(json!({ "toolCallId": "c", "kind": "fetch",
                              "rawInput": { "url": "https://docs.rs/serde" } })),
                &workspace
            ),
            ApprovalSubject::Network {
                host_or_url: "https://docs.rs/serde".to_owned()
            }
        );
        assert_eq!(
            subject(
                &call(
                    json!({ "toolCallId": "c", "kind": "other", "title": "Look it up",
                              "_meta": { "mcp": { "serverName": "docs", "toolName": "lookup" } },
                              "rawInput": { "q": "x" } })
                ),
                &workspace
            ),
            ApprovalSubject::OtherTool {
                name: "docs/lookup".to_owned(),
                input: json!({ "q": "x" }),
            }
        );
    }

    fn scope_of(value: Value) -> Option<Scope> {
        scope(&call(value))
    }

    #[test]
    fn accepting_a_command_for_the_session_allows_its_executable_alone_where_that_is_safe() {
        let execute = |command: &str| {
            scope_of(json!({ "toolCallId": "c", "kind": "execute",
                             "rawInput": { "command": command } }))
        };
        assert_eq!(
            execute("git status --short"),
            Some(Scope::Executable("git".to_owned()))
        );
        for unsafe_to_widen in [
            "git status; rm -rf /",
            "cat a | sh",
            "echo $(whoami)",
            "FOO=1 make",
            "sudo make install",
            "bash -c 'rm -rf /'",
            "echo 'unterminated",
        ] {
            assert_eq!(
                execute(unsafe_to_widen),
                Some(Scope::Command(unsafe_to_widen.to_owned())),
                "{unsafe_to_widen} is allowed exactly, never by its first word"
            );
        }
        assert_eq!(
            scope_of(json!({ "toolCallId": "c", "kind": "execute" })),
            None,
            "a command never named allows nothing more"
        );
    }

    /// A title may be the same for every call ("Terminal"), so an allowance scoped by one would
    /// allow every later command or fetch.
    #[test]
    fn a_command_or_fetch_known_only_by_its_title_allows_nothing_more() {
        for title in ["Run cargo test", "Terminal"] {
            assert_eq!(
                scope_of(json!({ "toolCallId": "c", "kind": "execute", "title": title })),
                None,
                "{title} stands for no command in particular"
            );
        }
        assert_eq!(
            scope_of(json!({ "toolCallId": "c", "kind": "fetch", "title": "Fetch" })),
            None,
            "a fetch naming no URL allows nothing more"
        );
    }

    /// Every spelling of a program that runs whatever follows it, Windows' and Unix's alike, is
    /// read the same wherever the Server runs.
    #[test]
    fn a_program_running_another_is_never_allowed_by_name_however_it_is_spelled() {
        for command in [
            "powershell.exe -Command Remove-Item x",
            "PowerShell -Command x",
            "pwsh.exe -c x",
            "bash.exe -lc x",
            "sh.exe x",
            "CMD.EXE /c del x",
            "C:/Windows/System32/cmd.exe /c del x",
            "C:\\Windows\\System32\\cmd.exe /c del x",
            "/usr/bin/env make",
            "/bin/sh x",
            "wsl rm -rf x",
            "sudo.exe make",
        ] {
            assert_eq!(
                scope_of(json!({ "toolCallId": "c", "kind": "execute",
                                 "rawInput": { "command": command } })),
                Some(Scope::Command(command.to_owned())),
                "{command} is allowed exactly"
            );
        }
        assert_eq!(program_name("C:\\Tools\\git.exe"), "git");
        assert_eq!(program_name("/usr/bin/python3"), "python3");
        assert_eq!(
            scope_of(json!({ "toolCallId": "c", "kind": "execute",
                             "rawInput": { "command": "git.exe status" } })),
            Some(Scope::Executable("git.exe".to_owned()))
        );
    }

    #[test]
    fn accepting_for_the_session_is_scoped_by_what_was_asked() {
        let of_kind = |kind: &str| scope_of(json!({ "toolCallId": "c", "kind": kind }));
        assert_eq!(of_kind("edit"), Some(Scope::FileEdits));
        assert_eq!(of_kind("move"), Some(Scope::FileEdits));
        assert_eq!(of_kind("delete"), Some(Scope::FileDeletes));
        assert_eq!(of_kind("read"), Some(Scope::Reads));
        assert_eq!(of_kind("search"), Some(Scope::Searches));
        assert_eq!(of_kind("switch_mode"), None, "never every switch of mode");
        assert_eq!(of_kind("other"), None, "never every unnamed tool");
        assert_eq!(
            scope_of(json!({ "toolCallId": "c", "kind": "switch_mode", "name": "switch_mode" })),
            None
        );
        assert_eq!(
            scope_of(json!({ "toolCallId": "c", "kind": "fetch",
                             "rawInput": { "url": "https://docs.rs/serde/latest" } })),
            Some(Scope::Host("docs.rs".to_owned()))
        );
        assert_eq!(
            scope_of(
                json!({ "toolCallId": "c", "kind": "fetch", "title": "the docs",
                             "rawInput": { "url": "docs/index.html" } })
            ),
            Some(Scope::Target("docs/index.html".to_owned())),
            "a fetch naming no host is allowed exactly"
        );
        assert_eq!(
            scope_of(json!({ "toolCallId": "c", "kind": "other", "name": "web_search" })),
            Some(Scope::Tool {
                server: None,
                name: "web_search".to_owned()
            })
        );
        assert_eq!(
            scope_of(json!({ "toolCallId": "c", "kind": "other",
                             "_meta": { "mcp": { "serverName": "docs", "toolName": "lookup" } } })),
            Some(Scope::Tool {
                server: Some("docs".to_owned()),
                name: "lookup".to_owned()
            })
        );
    }
}

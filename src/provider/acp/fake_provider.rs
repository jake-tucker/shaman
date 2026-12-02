//! A scripted ACP Provider for tests, run as a real subprocess on every platform: this test
//! binary itself, re-entered at [`fake_acp_provider`] with a [`Script`] in its environment.
//!
//! The script is a list of [`Rule`]s, each answering the first message of its method that
//! arrives while it stands — or Shaman's answer to a request of the fake's own
//! ([`Rule::on_reply`]) — writing lines to stdout first, then answering a request with a result
//! or an error, or holding it unanswered, optionally answering a request it held earlier, and
//! then writing lines after its answer, as a Provider reporting between Turns does. Everything
//! the fake reads is appended to a log, beside one opening line saying what directory and
//! environment it started in, which is how a test reads what Shaman sent.
//!
//! The libtest harness the fake runs under writes a line or two of its own to stdout, which a
//! client tolerating non-JSON stdout passes over as it would any Provider's stray output.
//!
//! A fake is also an MCP client of the Broker its session is handed, as a Provider is: a rule may
//! send the Broker requests ([`Rule::broker`]) over whichever server the latest `session/new`,
//! `session/resume` or `session/load` named — POSTing to its URL with its headers where it is an
//! HTTP server, and otherwise launching its command with its environment and speaking to it over
//! stdio, as a Provider does Shaman's `__broker-stdio`. Every message the Broker answers, progress
//! included, is logged as `{"broker": message}` as it is read. The `__broker-stdio` a test hands
//! its fakes is this test binary too, re-entered at [`broker_stdio`] ([`broker_stdio_invocation`]).

use std::{
    ffi::OsString,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const SCRIPT_VAR: &str = "SHAMAN_ACP_FAKE_SCRIPT";
/// What a rule firing on Shaman's answer to one of the fake's own requests is keyed by, ahead of
/// that request's ID.
const REPLY: &str = "reply:";
const LOG_VAR: &str = "SHAMAN_ACP_FAKE_LOG";
/// A variable a test sets through the Provider's own environment, which the fake reports.
pub(in crate::provider) const PROBE_VAR: &str = "SHAMAN_ACP_FAKE_PROBE";
/// What a Broker request names the Subagent the fake last spawned by.
pub(in crate::provider) const SPAWNED: &str = "$spawned";
/// The longest a fake lingers after its stdin closes, so one a failing test never ends is gone.
const LINGER_LIMIT: Duration = Duration::from_secs(30);

/// What a fake ACP Provider does.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(in crate::provider) struct Script {
    rules: Vec<Rule>,
    /// Lines written as the fake starts, before it reads anything.
    preamble: Vec<Value>,
    /// Runs on after its stdin closes, as a Provider ignoring the close would.
    linger_after_eof: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(in crate::provider) struct Rule {
    method: String,
    once: bool,
    send: Vec<Value>,
    result: Option<Value>,
    error: Option<(i64, String)>,
    hold: bool,
    answer_held: Option<(String, Value)>,
    then_send: Vec<Value>,
    exit: bool,
    /// Fires only on a message whose line holds this text.
    matching: Option<String>,
    /// How long the rule waits before it answers, as a Provider at work does.
    delay_ms: u64,
    /// Requests sent the Broker once the rule's lines before its answer are written, each
    /// waited on in turn.
    broker: Vec<Value>,
}

impl Script {
    /// A Provider speaking protocol 1 that advertises `capabilities`, opens session
    /// `acp-session`, and resumes or loads whatever session it is asked to, ahead of whatever
    /// rules the test adds.
    pub(in crate::provider) fn acp(capabilities: Value) -> Self {
        Self::default()
            .rule(Rule::on("initialize").result(json!({
                "protocolVersion": 1,
                "agentCapabilities": capabilities,
                "agentInfo": { "name": "fake", "version": "0.0.0" }
            })))
            .rule(Rule::on("session/new").result(json!({ "sessionId": "acp-session" })))
            .rule(Rule::on("session/resume"))
            .rule(Rule::on("session/load"))
    }

    /// The script with `rule` matched ahead of every rule already in it.
    pub(in crate::provider) fn rule(mut self, rule: Rule) -> Self {
        self.rules.insert(0, rule);
        self
    }

    pub(in crate::provider) fn preamble(mut self, line: Value) -> Self {
        self.preamble.push(line);
        self
    }

    pub(in crate::provider) fn linger_after_eof(mut self) -> Self {
        self.linger_after_eof = true;
        self
    }
}

impl Rule {
    /// Answers `method` with an empty result, as long as the script stands.
    pub(in crate::provider) fn on(method: &str) -> Self {
        Self {
            method: method.to_owned(),
            ..Self::default()
        }
    }

    /// Fires as Shaman answers the request the fake sent under `id`, such as a permission
    /// request, as a Provider carrying on once it is answered does.
    pub(in crate::provider) fn on_reply(id: &str) -> Self {
        Self::on(&format!("{REPLY}{id}"))
    }

    /// Answers only the first `method` it meets.
    pub(in crate::provider) fn once(mut self) -> Self {
        self.once = true;
        self
    }

    /// Writes `line` before answering: a JSON value as one line, a string as it is.
    pub(in crate::provider) fn send(mut self, line: Value) -> Self {
        self.send.push(line);
        self
    }

    pub(in crate::provider) fn result(mut self, result: Value) -> Self {
        self.result = Some(result);
        self
    }

    pub(in crate::provider) fn error(mut self, code: i64, message: &str) -> Self {
        self.error = Some((code, message.to_owned()));
        self
    }

    /// Leaves the request unanswered, for a later rule to answer with [`Self::answer_held`].
    pub(in crate::provider) fn hold(mut self) -> Self {
        self.hold = true;
        self
    }

    /// Answers the earliest request of `method` held unanswered with `result`.
    pub(in crate::provider) fn answer_held(mut self, method: &str, result: Value) -> Self {
        self.answer_held = Some((method.to_owned(), result));
        self
    }

    /// Writes `line` after answering, as [`Self::send`] writes one before.
    pub(in crate::provider) fn then_send(mut self, line: Value) -> Self {
        self.then_send.push(line);
        self
    }

    /// Exits once the rule is done, as a Provider crashing would.
    pub(in crate::provider) fn exit(mut self) -> Self {
        self.exit = true;
        self
    }

    /// Fires only on a message whose line holds `text`, such as one Prompt among several.
    pub(in crate::provider) fn matching(mut self, text: &str) -> Self {
        self.matching = Some(text.to_owned());
        self
    }

    /// Waits `delay` before answering.
    pub(in crate::provider) fn delay(mut self, delay: Duration) -> Self {
        self.delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
        self
    }

    /// Sends the Broker `request`, a JSON-RPC message, and waits for its answer before going on.
    /// A string in it reading [`SPAWNED`] is replaced by the session_id the last `spawn_subagent`
    /// this fake made was answered with.
    pub(in crate::provider) fn broker(mut self, request: Value) -> Self {
        self.broker.push(request);
        self
    }
}

/// A fake ACP Provider's directory: where its log goes.
pub(in crate::provider) struct Fake {
    directory: tempfile::TempDir,
}

impl Fake {
    pub(in crate::provider) fn new() -> Self {
        Self {
            directory: tempfile::tempdir().expect("create a fake ACP Provider directory"),
        }
    }

    fn log_path(&self) -> PathBuf {
        self.directory.path().join("received.jsonl")
    }

    /// The program, arguments and environment that run `script` as a fake ACP Provider.
    pub(in crate::provider) fn invocation(
        &self,
        script: &Script,
    ) -> (OsString, Vec<OsString>, Vec<(OsString, OsString)>) {
        let program = std::env::current_exe()
            .expect("the test binary has a path")
            .into_os_string();
        let args = [
            "provider::acp::fake_provider::fake_acp_provider",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
            "-q",
        ]
        .map(OsString::from)
        .to_vec();
        let env = vec![
            (
                SCRIPT_VAR.into(),
                serde_json::to_string(script)
                    .expect("a script serializes")
                    .into(),
            ),
            (LOG_VAR.into(), self.log_path().into_os_string()),
        ];
        (program, args, env)
    }

    /// Everything the fake has logged so far, each line one JSON value.
    pub(in crate::provider) fn logged(&self) -> Vec<Value> {
        std::fs::read_to_string(self.log_path())
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// Every message the Broker has answered the fake so far, progress among them, in order.
    pub(in crate::provider) fn broker_said(&self) -> Vec<Value> {
        self.logged()
            .into_iter()
            .filter_map(|line| line.get("broker").cloned())
            .collect()
    }

    /// Waits until the Broker has answered the fake's request `id`, answering that answer.
    pub(in crate::provider) async fn broker_answer(&self, id: &str) -> Value {
        self.wait_for(&format!("the Broker's answer to {id}"), |line| {
            line["broker"]["id"] == id && line["broker"].get("method").is_none()
        })
        .await["broker"]
            .clone()
    }

    /// Every message of `method` the fake has read so far.
    pub(in crate::provider) fn received(&self, method: &str) -> Vec<Value> {
        self.logged()
            .into_iter()
            .filter(|message| message["method"] == method)
            .collect()
    }

    /// Waits until the fake has logged something `found` matches, answering it.
    pub(in crate::provider) async fn wait_for(
        &self,
        what: &str,
        found: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(line) = self.logged().into_iter().find(|line| found(line)) {
                return line;
            }
            assert!(
                Instant::now() < deadline,
                "the fake ACP Provider never logged {what}: {:#?}",
                self.logged()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// How many of the fake's processes not launched as a catalog probe have closed their
    /// stdin. A probe runs in `acp-probe`, whichever reader of the catalog asked for it.
    pub(in crate::provider) fn stopped_outside_probes(&self) -> usize {
        let logged = self.logged();
        let probes: Vec<&Value> = logged
            .iter()
            .filter(|line| {
                line.get("started").is_some()
                    && line["cwd"].as_str().is_some_and(|cwd| {
                        cwd.contains(crate::provider::registry::ACP_PROBE_DIRECTORY)
                    })
            })
            .map(|line| &line["pid"])
            .collect();
        logged
            .iter()
            .filter(|line| line.get("stdin_closed").is_some() && !probes.contains(&&line["pid"]))
            .count()
    }

    /// The opening line each fake process logged, one for each launch.
    pub(in crate::provider) fn launches(&self) -> Vec<Value> {
        self.logged()
            .into_iter()
            .filter(|line| line.get("started").is_some())
            .collect()
    }
}

/// The program and arguments that run Shaman's `__broker-stdio` from this test binary, re-entered
/// at [`broker_stdio`].
pub(in crate::provider) fn broker_stdio_invocation() -> (OsString, Vec<OsString>) {
    let program = std::env::current_exe()
        .expect("the test binary has a path")
        .into_os_string();
    let args = [
        "provider::acp::fake_provider::broker_stdio",
        "--exact",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
        "-q",
    ]
    .map(OsString::from)
    .to_vec();
    (program, args)
}

/// Shaman's `__broker-stdio`, run from this test binary as a Provider launches it, which does
/// nothing unless this binary was re-entered as one.
#[test]
#[ignore = "run only as Shaman's `__broker-stdio`"]
fn broker_stdio() {
    if std::env::var_os(crate::broker_stdio::URL_VAR).is_none() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime for `__broker-stdio`");
    let code = runtime.block_on(crate::broker_stdio::run());
    // Whatever the harness would write after the test is no line the Provider should read.
    std::process::exit(if code == std::process::ExitCode::SUCCESS {
        0
    } else {
        1
    });
}

/// The fake ACP Provider's entry point, which does nothing unless this binary was re-entered
/// as one.
#[test]
#[ignore = "run only as a fake ACP Provider's process"]
fn fake_acp_provider() {
    let (Some(script), Some(log)) = (std::env::var_os(SCRIPT_VAR), std::env::var_os(LOG_VAR))
    else {
        return;
    };
    let script: Script = serde_json::from_str(&script.to_string_lossy()).expect("a fake's script");
    serve(script, Path::new(&log));
    std::process::exit(0);
}

fn serve(mut script: Script, log: &Path) {
    let append = |line: &Value| {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .expect("open the fake's log");
        // One write a line, so fakes sharing a log never splice their lines together.
        file.write_all(format!("{line}\n").as_bytes())
            .expect("write the fake's log");
    };
    append(&json!({
        "started": true,
        "pid": std::process::id(),
        "cwd": std::env::current_dir().ok(),
        "probe": std::env::var(PROBE_VAR).ok(),
        "inherited": std::env::var("CARGO_MANIFEST_DIR").ok(),
    }));
    let stdout = std::io::stdout();
    let write = |line: &Value| {
        let mut stdout = stdout.lock();
        match line {
            Value::String(raw) => writeln!(stdout, "{raw}"),
            line => writeln!(stdout, "{line}"),
        }
        .and_then(|()| stdout.flush())
        .expect("write to the fake's stdout");
    };
    for line in std::mem::take(&mut script.preamble) {
        write(&line);
    }
    let mut held: Vec<(String, Value)> = Vec::new();
    let mut broker = BrokerClient::default();
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            append(&json!({ "unreadable": line }));
            continue;
        };
        append(&message);
        let reply_to;
        let method = match (message["method"].as_str(), message.get("id")) {
            (Some(method), _) => method,
            (None, Some(id)) => {
                reply_to = format!(
                    "{REPLY}{}",
                    id.as_str().map_or_else(|| id.to_string(), str::to_owned)
                );
                reply_to.as_str()
            }
            (None, None) => continue,
        };
        let replying = message["method"].is_null();
        // An answer of Shaman's is answered nothing in turn.
        let id = message.get("id").cloned().filter(|_| !replying);
        if matches!(method, "session/new" | "session/resume" | "session/load") {
            broker.handed(message["params"]["mcpServers"].clone());
        }
        let Some(index) = script.rules.iter().position(|rule| {
            rule.method == method
                && rule
                    .matching
                    .as_deref()
                    .is_none_or(|text| line.contains(text))
        }) else {
            if let Some(id) = id {
                write(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": { "code": -32601, "message": "Method not found" }
                }));
            }
            continue;
        };
        let rule = if script.rules[index].once {
            script.rules.remove(index)
        } else {
            script.rules[index].clone()
        };
        for line in &rule.send {
            write(line);
        }
        for request in &rule.broker {
            broker.ask(request, &append);
        }
        if rule.delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(rule.delay_ms));
        }
        if let Some((method, result)) = &rule.answer_held
            && let Some(position) = held.iter().position(|(held, _)| held == method)
        {
            let (_, id) = held.remove(position);
            write(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
        }
        if let Some(id) = id {
            if rule.hold {
                held.push((method.to_owned(), id));
            } else if let Some((code, message)) = &rule.error {
                write(&json!({
                    "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message }
                }));
            } else {
                write(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": rule.result.clone().unwrap_or_else(|| json!({}))
                }));
            }
        }
        for line in &rule.then_send {
            write(line);
        }
        if rule.exit {
            std::process::exit(3);
        }
    }
    append(&json!({ "stdin_closed": true, "pid": std::process::id() }));
    if script.linger_after_eof {
        std::thread::sleep(LINGER_LIMIT);
    }
}

/// The fake as an MCP client of the Broker its session was last handed.
#[derive(Default)]
struct BrokerClient {
    /// The `mcpServers` the latest session setup named.
    servers: Value,
    /// The stdio server launched, once a request needs it.
    stdio: Option<StdioServer>,
    /// The session_id the last `spawn_subagent` was answered with.
    spawned: Option<Value>,
}

struct StdioServer {
    _child: Child,
    stdin: ChildStdin,
    stdout: std::io::Lines<BufReader<ChildStdout>>,
}

impl BrokerClient {
    fn handed(&mut self, servers: Value) {
        self.servers = servers;
        // A server launched for an earlier session holds that session's token.
        self.stdio = None;
    }

    /// Sends the Broker `request` over the server the session was handed, logging every message
    /// it answers through `append` until the answer to `request` itself, if it has an ID.
    fn ask(&mut self, request: &Value, append: &impl Fn(&Value)) {
        let mut request = request.clone();
        if let Some(spawned) = &self.spawned {
            replace_spawned(&mut request, spawned);
        }
        let spawning = request["params"]["name"] == "spawn_subagent";
        let spawned = std::cell::RefCell::new(None);
        let append = |said: &Value| {
            if spawning
                && let Some(id) = said["broker"]["result"]["structuredContent"].get("session_id")
            {
                *spawned.borrow_mut() = Some(id.clone());
            }
            append(said);
        };
        let request = &request;
        let server = self
            .servers
            .get(0)
            .cloned()
            .expect("the session was handed the Broker");
        if server["type"] == "http" {
            ask_over_http(&server, request, &append);
        } else {
            self.ask_over_stdio(&server, request, &append);
        }
        if let Some(id) = spawned.into_inner() {
            self.spawned = Some(id);
        }
    }

    /// Sends `request` to the stdio server `server` names, launching it first where it is not yet
    /// running, and logs every message it answers until the answer to `request` itself.
    fn ask_over_stdio(&mut self, server: &Value, request: &Value, append: &impl Fn(&Value)) {
        let stdio = self
            .stdio
            .get_or_insert_with(|| launch_stdio_server(server));
        writeln!(stdio.stdin, "{request}").expect("write to the stdio server");
        stdio.stdin.flush().expect("flush the stdio server");
        let Some(id) = request.get("id") else {
            return;
        };
        for line in stdio.stdout.by_ref() {
            let line = line.expect("read the stdio server");
            let Ok(said) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            append(&json!({ "broker": said }));
            if said.get("id") == Some(id) && said.get("method").is_none() {
                return;
            }
        }
        panic!("the stdio server ended before it answered {request}");
    }
}

/// Replaces every string in `value` reading [`SPAWNED`] with `spawned`.
fn replace_spawned(value: &mut Value, spawned: &Value) {
    match value {
        Value::String(text) if text == SPAWNED => *value = spawned.clone(),
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| replace_spawned(value, spawned)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|value| replace_spawned(value, spawned)),
        _ => {}
    }
}

/// Launches the stdio server `server` names, with its arguments and environment.
fn launch_stdio_server(server: &Value) -> StdioServer {
    let text = |value: &Value| value.as_str().expect("a string").to_owned();
    let mut command = Command::new(text(&server["command"]));
    command
        .args(server["args"].as_array().into_iter().flatten().map(text))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for variable in server["env"].as_array().into_iter().flatten() {
        command.env(text(&variable["name"]), text(&variable["value"]));
    }
    let mut child = command.spawn().expect("launch the stdio server");
    let stdin = child.stdin.take().expect("the stdio server's stdin");
    let stdout = BufReader::new(child.stdout.take().expect("the stdio server's stdout")).lines();
    StdioServer {
        _child: child,
        stdin,
        stdout,
    }
}

/// POSTs `request` to the HTTP server `server` names, with its headers, logging every message it
/// answers, as JSON or as an event stream.
fn ask_over_http(server: &Value, request: &Value, append: &impl Fn(&Value)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime for the fake's HTTP client");
    runtime.block_on(async {
        let mut post = crate::runtime::loopback_http_client()
            .post(server["url"].as_str().expect("a URL"))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(request.to_string());
        for header in server["headers"].as_array().into_iter().flatten() {
            post = post.header(
                header["name"].as_str().expect("a header name"),
                header["value"].as_str().expect("a header value"),
            );
        }
        if request["method"] != "initialize" {
            post = post.header("mcp-protocol-version", "2025-06-18");
        }
        let response = post.send().await.expect("reach the Broker");
        let status = response.status();
        let body = response.text().await.expect("read the Broker's answer");
        if let Ok(said) = serde_json::from_str::<Value>(&body) {
            append(&json!({ "broker": said }));
            return;
        }
        let events: Vec<Value> = body
            .split("\n\n")
            .filter_map(|event| {
                let data = event
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<String>();
                serde_json::from_str(&data).ok()
            })
            .collect();
        if events.is_empty() && request.get("id").is_some() {
            append(&json!({ "broker": {
                "id": request["id"], "error": { "status": status.as_u16(), "body": body }
            }}));
        }
        for said in events {
            append(&json!({ "broker": said }));
        }
    });
}

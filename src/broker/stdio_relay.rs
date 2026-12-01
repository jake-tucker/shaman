//! `shaman __broker-stdio`: the Broker for a Provider that can reach an MCP server only over
//! stdio (amended ADR 0034).
//!
//! An ACP Provider that does not advertise `mcpCapabilities.http` is handed the Broker as a stdio
//! MCP server: this hidden subcommand of Shaman's own executable, launched by the Provider itself
//! with the Broker's endpoint and token in its environment — never among its arguments, which any
//! process on the machine may read. It keeps no state of its own and adds no Tool: each
//! line-delimited JSON-RPC message read on stdin is POSTed to the endpoint as the Broker's own
//! streamable-HTTP clients POST it, presenting the token, and whatever the Broker answers is
//! written back to stdout one message to a line — every progress notification a long call such as
//! `wait_subagents` streams ahead of its answer included, as it arrives. Calls run side by side,
//! so a long wait holds up nothing else the Provider asks. A `notifications/cancelled` naming a
//! call still running drops its request, which is how the Broker hears that its client gave up on
//! it. The relay ends, cleanly, as its stdin closes; a Provider that never closes it is torn down
//! with the rest of its Session's process tree, the relay among it.
//!
//! Nothing but JSON-RPC goes to stdout. What goes wrong is told on stderr and, for a request,
//! answered as a JSON-RPC error, so the Provider waits on nothing; the token is told nowhere.

use std::{
    collections::HashMap,
    process::ExitCode,
    sync::{Arc, Mutex},
};

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::{
    StatusCode, Url,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::mpsc,
    task::AbortHandle,
};

/// The hidden subcommand an ACP Provider launches to reach the Broker over stdio.
pub const COMMAND: &str = "__broker-stdio";
/// The variable naming the Broker's endpoint in the relay's environment.
pub const URL_VAR: &str = "SHAMAN_BROKER_URL";
/// The variable carrying the Broker token in the relay's environment.
pub const TOKEN_VAR: &str = "SHAMAN_BROKER_TOKEN";

/// The header naming the MCP revision a request speaks.
const PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";
/// Where a request of the 2026-07-28 revision names the revision it speaks.
const PROTOCOL_VERSION_META: &str = "io.modelcontextprotocol/protocolVersion";
/// JSON-RPC's code for a line that is not JSON.
const PARSE_ERROR: i64 = -32700;
/// JSON-RPC's code for a failure of the server's own, which the relay gives every request the
/// Broker could not be asked or did not answer in MCP.
const INTERNAL_ERROR: i64 = -32603;
/// The most of a refusal's body told back to the Provider.
const MAX_REFUSAL_CHARS: usize = 512;

/// Runs the relay over this process's stdin and stdout, reaching the Broker its environment
/// names, and answers how the process exits: cleanly once stdin closes, and otherwise with what
/// went wrong on stderr.
pub async fn run() -> ExitCode {
    let endpoint = match endpoint_from_env() {
        Ok(endpoint) => endpoint,
        Err(message) => {
            eprintln!("shaman {COMMAND}: {message}");
            return ExitCode::FAILURE;
        }
    };
    let Some(token) = std::env::var(TOKEN_VAR)
        .ok()
        .filter(|token| !token.is_empty())
    else {
        eprintln!("shaman {COMMAND}: {TOKEN_VAR} is not set");
        return ExitCode::FAILURE;
    };
    match relay(tokio::io::stdin(), tokio::io::stdout(), endpoint, token).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("shaman {COMMAND}: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The endpoint the environment names, which must be a plain HTTP URL on this machine's loopback:
/// the token goes nowhere else.
fn endpoint_from_env() -> Result<Url, String> {
    endpoint(&std::env::var(URL_VAR).map_err(|_| format!("{URL_VAR} is not set"))?)
}

/// `url` as the endpoint to relay to, where it is a plain HTTP URL on this machine's loopback.
fn endpoint(url: &str) -> Result<Url, String> {
    let url = Url::parse(url).map_err(|error| format!("{URL_VAR} is not a URL: {error}"))?;
    let loopback = url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    });
    if url.scheme() != "http" || !loopback {
        return Err(format!(
            "{URL_VAR} must name Shaman's Broker on this machine's loopback"
        ));
    }
    Ok(url)
}

/// What every call the relay is running shares: how to reach the Broker, the MCP revision the
/// Provider agreed with it, and the calls still running, by their JSON-RPC ID.
struct Relay {
    client: reqwest::Client,
    endpoint: Url,
    bearer: String,
    negotiated: Mutex<Option<String>>,
    running: Mutex<HashMap<String, AbortHandle>>,
}

/// Relays every line read from `input` to the Broker at `endpoint`, presenting `token`, writing
/// what it answers to `output`, until `input` ends.
pub(crate) async fn relay(
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin + Send + 'static,
    endpoint: Url,
    token: String,
) -> std::io::Result<()> {
    let relay = Arc::new(Relay {
        client: crate::runtime::loopback_http_client(),
        endpoint,
        bearer: format!("Bearer {token}"),
        negotiated: Mutex::new(None),
        running: Mutex::new(HashMap::new()),
    });
    let (lines, written) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(write_lines(output, written));
    let mut input = BufReader::new(input).lines();
    while let Some(line) = input.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            let _ = lines.send(error_line(
                &Value::Null,
                PARSE_ERROR,
                "the line is not JSON",
            ));
            continue;
        };
        if message["method"] == "notifications/cancelled" {
            relay.cancel(&message["params"]["requestId"]);
            continue;
        }
        let key = request_key(&message);
        let task = tokio::spawn({
            let relay = relay.clone();
            let lines = lines.clone();
            let body = line.to_owned();
            async move {
                relay.forward(&message, body, &lines).await;
                if let Some(key) = request_key(&message) {
                    relay.running().remove(&key);
                }
            }
        });
        if let Some(key) = key {
            relay.running().insert(key, task.abort_handle());
        }
    }
    // The Provider has gone: nothing still running has anyone to answer.
    for (_, call) in relay.running().drain() {
        call.abort();
    }
    drop(lines);
    writer.await.map_err(std::io::Error::other)?
}

/// Writes each line handed it to `output`, flushed as it is written, until every sender is gone.
async fn write_lines(
    mut output: impl AsyncWrite + Unpin,
    mut lines: mpsc::UnboundedReceiver<String>,
) -> std::io::Result<()> {
    while let Some(mut line) = lines.recv().await {
        line.push('\n');
        output.write_all(line.as_bytes()).await?;
        output.flush().await?;
    }
    Ok(())
}

/// How a request is known among those running: its ID, as JSON spells it. A notification has
/// none.
fn request_key(message: &Value) -> Option<String> {
    message
        .get("id")
        .filter(|id| !id.is_null() && message.get("method").is_some())
        .map(Value::to_string)
}

impl Relay {
    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<String, AbortHandle>> {
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Drops the request `id` names, where it is still running, which the Broker hears as its
    /// client going.
    fn cancel(&self, id: &Value) {
        if let Some(call) = self.running().remove(&id.to_string()) {
            call.abort();
        }
    }

    /// The MCP revision `message` is sent under: the one it names itself, else the one the
    /// Provider agreed at `initialize`, which itself is sent under none.
    fn protocol_version(&self, message: &Value) -> Option<String> {
        if message["method"] == "initialize" {
            return None;
        }
        message["params"]["_meta"][PROTOCOL_VERSION_META]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                self.negotiated
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            })
    }

    /// Takes note of the revision an answer to `initialize` agreed.
    fn note_agreement(&self, request: &Value, answer: &Value) {
        if request["method"] == "initialize"
            && let Some(version) = answer["result"]["protocolVersion"].as_str()
        {
            *self
                .negotiated
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(version.to_owned());
        }
    }

    /// POSTs `body`, the line `message` was read from, to the Broker and writes whatever it
    /// answers to `lines`; a request the Broker answered nothing in MCP for is answered an error.
    async fn forward(&self, message: &Value, body: String, lines: &mpsc::UnboundedSender<String>) {
        let id = message
            .get("id")
            .filter(|_| message.get("method").is_some());
        let fail = |reason: String| {
            tracing::debug!("a Broker request relayed over stdio failed: {reason}");
            if let Some(id) = id {
                let _ = lines.send(error_line(id, INTERNAL_ERROR, &reason));
            }
        };
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(AUTHORIZATION, &self.bearer)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(body);
        if let Some(version) = self.protocol_version(message) {
            request = request.header(PROTOCOL_VERSION_HEADER, version);
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                return fail(format!(
                    "Shaman's Broker could not be reached: {}",
                    error.without_url()
                ));
            }
        };
        let status = response.status();
        let streamed = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"));
        if streamed && status.is_success() {
            let mut answered = false;
            let mut events = response.bytes_stream().eventsource();
            while let Some(event) = events.next().await {
                let event = match event {
                    Ok(event) => event,
                    Err(error) => {
                        if !answered {
                            fail(format!("Shaman's Broker stopped answering: {error}"));
                        }
                        return;
                    }
                };
                // An event carrying nothing, such as a keep-alive, has nothing to relay.
                let Ok(said) = serde_json::from_str::<Value>(&event.data) else {
                    continue;
                };
                answered |= said.get("id").is_some() && said.get("method").is_none();
                self.note_agreement(message, &said);
                let _ = lines.send(said.to_string());
            }
            if !answered {
                fail("Shaman's Broker ended its answer without one".to_owned());
            }
            return;
        }
        let text = match response.text().await {
            Ok(text) => text,
            Err(error) => return fail(format!("Shaman's Broker stopped answering: {error}")),
        };
        // A JSON-RPC message, a refusal among them, goes back as it is.
        if let Ok(said) = serde_json::from_str::<Value>(&text)
            && said.get("jsonrpc").is_some()
        {
            self.note_agreement(message, &said);
            let _ = lines.send(said.to_string());
            return;
        }
        if status.is_success() || status == StatusCode::ACCEPTED {
            // Accepted with nothing to say, as a notification is.
            if id.is_some() && !text.trim().is_empty() {
                fail("Shaman's Broker answered with what is not JSON-RPC".to_owned());
            }
            return;
        }
        let said: String = text.trim().chars().take(MAX_REFUSAL_CHARS).collect();
        fail(if said.is_empty() {
            format!("Shaman's Broker refused the request ({status})")
        } else {
            format!("Shaman's Broker refused the request ({status}): {said}")
        });
    }
}

/// A JSON-RPC error answering request `id`, as one line.
fn error_line(id: &Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::{
        Router,
        body::Body,
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
        routing::post,
    };
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;

    const TOKEN: &str = "relay-test-token";
    const DEADLINE: Duration = Duration::from_secs(10);

    /// A stand-in Broker: answers `slow` with progress streamed ahead of a result once `release`
    /// fires, `quick` in JSON at once, a notification with nothing, and a wrong token with 401,
    /// telling `seen` each request's headers and body.
    async fn broker(
        seen: tokio::sync::mpsc::UnboundedSender<(HeaderMap, Value)>,
        release: Arc<tokio::sync::Notify>,
    ) -> Url {
        let app = Router::new().route(
            "/broker",
            post(move |headers: HeaderMap, body: String| {
                let seen = seen.clone();
                let release = release.clone();
                async move {
                    let message: Value = serde_json::from_str(&body).expect("a JSON body");
                    let _ = seen.send((headers.clone(), message.clone()));
                    if headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok())
                        != Some(&format!("Bearer {TOKEN}"))
                    {
                        return (StatusCode::UNAUTHORIZED, "unknown token").into_response();
                    }
                    let id = message["id"].clone();
                    match message["method"].as_str() {
                        Some("initialize") => axum::Json(json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": { "protocolVersion": "2025-06-18" }
                        }))
                        .into_response(),
                        Some("slow") => {
                            let progress = json!({
                                "jsonrpc": "2.0", "method": "notifications/progress",
                                "params": { "progressToken": "p", "progress": 1 }
                            });
                            let stream = futures_util::stream::once(async move {
                                Ok::<_, std::convert::Infallible>(format!(
                                    "data: {progress}\n\n"
                                ))
                            })
                            .chain(futures_util::stream::once(async move {
                                release.notified().await;
                                Ok(format!(
                                    "data: {}\n\n",
                                    json!({ "jsonrpc": "2.0", "id": id, "result": { "done": true } })
                                ))
                            }));
                            Response::builder()
                                .header(CONTENT_TYPE, "text/event-stream")
                                .body(Body::from_stream(stream))
                                .expect("an event stream")
                        }
                        Some(method) if method.starts_with("notifications/") => {
                            StatusCode::ACCEPTED.into_response()
                        }
                        _ => axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} }))
                            .into_response(),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback listener");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(async move { axum::serve(listener, app).await });
        Url::parse(&format!("http://{address}/broker")).expect("a URL")
    }

    struct Running {
        stdin: tokio::io::DuplexStream,
        stdout: tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
        relay: tokio::task::JoinHandle<std::io::Result<()>>,
    }

    impl Running {
        fn start(endpoint: Url, token: &str) -> Self {
            let (stdin, relay_in) = tokio::io::duplex(64 * 1024);
            let (relay_out, stdout) = tokio::io::duplex(64 * 1024);
            let relay = tokio::spawn(relay(relay_in, relay_out, endpoint, token.to_owned()));
            Self {
                stdin,
                stdout: BufReader::new(stdout).lines(),
                relay,
            }
        }

        async fn send(&mut self, message: Value) {
            self.stdin
                .write_all(format!("{message}\n").as_bytes())
                .await
                .expect("write to the relay");
        }

        async fn read(&mut self) -> Value {
            let line = tokio::time::timeout(DEADLINE, self.stdout.next_line())
                .await
                .expect("the relay answers in time")
                .expect("read the relay")
                .expect("the relay is still writing");
            serde_json::from_str(&line).expect("the relay writes JSON lines")
        }
    }

    #[tokio::test]
    async fn requests_go_to_the_broker_presenting_the_token_and_their_answers_come_back() {
        let (seen, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let endpoint = broker(seen, Arc::default()).await;
        let mut relay = Running::start(endpoint, TOKEN);

        relay
            .send(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
            .await;
        assert_eq!(
            relay.read().await["result"]["protocolVersion"],
            "2025-06-18"
        );
        let (headers, _) = heard.recv().await.expect("the Broker was asked");
        assert_eq!(
            headers.get(ACCEPT).and_then(|v| v.to_str().ok()),
            Some("application/json, text/event-stream")
        );
        assert!(
            headers.get(PROTOCOL_VERSION_HEADER).is_none(),
            "initialize names no revision"
        );

        relay
            .send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await;
        relay
            .send(json!({ "jsonrpc": "2.0", "id": "two", "method": "tools/list" }))
            .await;
        let answer = relay.read().await;
        assert_eq!(answer["id"], "two", "a notification is answered nothing");
        let _ = heard.recv().await;
        let (headers, message) = heard.recv().await.expect("the Broker was asked");
        assert_eq!(message["method"], "tools/list");
        assert_eq!(
            headers
                .get(PROTOCOL_VERSION_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("2025-06-18"),
            "what initialize agreed is named on every request after it"
        );

        drop(relay.stdin);
        tokio::time::timeout(DEADLINE, relay.relay)
            .await
            .expect("the relay ends as its stdin closes")
            .expect("the relay does not panic")
            .expect("the relay ends cleanly");
    }

    /// A long call's progress reaches the Provider as it streams, and another call is answered
    /// meanwhile.
    #[tokio::test]
    async fn progress_streams_back_ahead_of_a_long_calls_answer_while_others_are_answered() {
        let (seen, _heard) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let endpoint = broker(seen, release.clone()).await;
        let mut relay = Running::start(endpoint, TOKEN);

        relay
            .send(json!({ "jsonrpc": "2.0", "id": 1, "method": "slow" }))
            .await;
        assert_eq!(relay.read().await["method"], "notifications/progress");
        relay
            .send(json!({ "jsonrpc": "2.0", "id": 2, "method": "quick" }))
            .await;
        assert_eq!(relay.read().await["id"], 2);
        release.notify_one();
        let answer = relay.read().await;
        assert_eq!(
            (answer["id"].clone(), answer["result"]["done"].clone()),
            (json!(1), json!(true))
        );
    }

    #[tokio::test]
    async fn a_refused_or_unreadable_request_is_answered_an_error_naming_no_token() {
        let (seen, _heard) = tokio::sync::mpsc::unbounded_channel();
        let endpoint = broker(seen, Arc::default()).await;
        let mut relay = Running::start(endpoint, "a-retired-token");

        relay
            .send(json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/list" }))
            .await;
        let answer = relay.read().await;
        assert_eq!(answer["id"], 9);
        assert_eq!(answer["error"]["code"], INTERNAL_ERROR);
        let message = answer["error"]["message"].as_str().expect("a message");
        assert!(message.contains("401"), "{message}");
        assert!(!message.contains("a-retired-token"), "{message}");

        relay.stdin.write_all(b"not json\n").await.expect("write");
        let answer = relay.read().await;
        assert_eq!(answer["error"]["code"], PARSE_ERROR);
        assert!(answer["id"].is_null());
    }

    #[test]
    fn only_a_loopback_http_endpoint_is_relayed_to() {
        for (url, allowed) in [
            ("http://127.0.0.1:4100/broker", true),
            ("http://[::1]:4100/broker", true),
            ("http://localhost:4100/broker", true),
            ("https://127.0.0.1:4100/broker", false),
            ("http://example.com/broker", false),
            ("http://10.0.0.2/broker", false),
        ] {
            assert_eq!(endpoint(url).is_ok(), allowed, "{url}");
        }
    }
}

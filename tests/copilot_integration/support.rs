//! The scripted Copilot CLI stand-in the Copilot tests drive the real runtime against.
//!
//! The fixture is a `sh` program speaking the Copilot CLI's own wire — Content-Length-framed
//! JSON-RPC over stdio — so a test exercises the SDK transport, the shared-harness machinery, and
//! the catalog normalization exactly as a real CLI would. It answers requests from `case` arms the
//! test supplies, matched against the request body, with `$COPILOT_FIXTURE_ID` standing for the
//! request's JSON-RPC ID and `reply` framing a response body.

use crate::support::PROGRESS_DEADLINE;
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig, SessionSubscription},
    protocol::{
        Activity, CreateSessionRequest, Delegator, DerivationErrand, InitialPrompt, Message,
        MessageRole, MessageStatus, ModelCatalog, ModelId, PromptId, ProviderId,
        ProviderModelCatalog, SessionId, SessionSnapshot, TranscriptItem, TurnId, TurnStatus,
    },
    provider::CopilotRuntime,
    server::{self, RunningServer, ServerConfig},
};
use tokio::time::{Duration, timeout};

use crate::copilot_integration::{
    scripted_binary_support::{captured_methods, captured_requests, write_executable},
    server_support::{config_root_pinning, receive_initial_state},
};

/// The catalog the picker — and the Agent Selection a test names — draws on.
pub const COPILOT_MODELS: &str = concat!(
    r#"[{"id":"auto","name":"Auto","capabilities":{}},"#,
    r#"{"id":"claude-fixture","name":"Claude Fixture","capabilities":{},"#,
    r#""supportedReasoningEfforts":["low","high"],"defaultReasoningEffort":"high","#,
    r#""supportedContextTiers":["default","long_context"],"#,
    r#""billing":{"tokenPrices":{"batchSize":1000,"inputPrice":2.0,"#,
    r#""outputPrice":8.0,"cacheReadPrice":0.5,"cacheWritePrice":2.5,"#,
    r#""cacheWrite1hPrice":5.0}}},"#,
    r#"{"id":"incomplete-cache-fixture","name":"Incomplete Cache Fixture","#,
    r#""capabilities":{},"billing":{"tokenPrices":{"batchSize":1000,"#,
    r#""inputPrice":2.0,"outputPrice":8.0}}}]"#,
);

/// Reads one Content-Length-framed request at a time, records it, and dispatches it to the test's
/// arms. `read` on a pipe consumes a byte at a time, so `dd` picks up exactly where the blank line
/// after the header left off.
const SCRIPT_PREFIX: &str = r#"#!/bin/sh
attempt=1
if [ -e "$COPILOT_FIXTURE_ATTEMPTS" ]; then
  IFS= read -r attempt < "$COPILOT_FIXTURE_ATTEMPTS"
  attempt=$(( attempt + 1 ))
fi
printf '%s\n' "$attempt" > "$COPILOT_FIXTURE_ATTEMPTS"
printf '%s\n' "$*" > "$COPILOT_FIXTURE_ARGV"
trap 'printf exited > "$COPILOT_FIXTURE_EXITED"' EXIT

# One frame at a time on stdout. macOS's shell flushes `printf` at each line, so a frame leaves as
# several writes, and a timeline played on a background subshell would interleave its frames with
# the main loop's replies, corrupting the stream until the SDK drops the connection. A `noclobber`
# create is the atomic test-and-set, and builtin, as is the C locale's byte count of the frame: the
# only process a frame costs is the `rm` that releases it. `$$` names the main process in a subshell
# too, so a fixture killed holding the lock strands none for the one restarted after it.
reply() {
  local LC_ALL=C
  set -C
  until { true > "$COPILOT_FIXTURE_LOG.writing-$$"; } 2>/dev/null; do
    test_running || exit 1
  done
  set +C
  printf 'Content-Length: %s\r\n\r\n%s' "${#1}" "$1"
  rm -f "$COPILOT_FIXTURE_LOG.writing-$$"
}

# One entry on the Session's timeline: `event <id> <type> <data-object>`. The Session it belongs to
# is the one the create arm recorded, so the SDK routes it to the Session Shaman is driving. The
# entries a `session.sendAndWait` completes on are remembered for its answer: the last assistant
# message, and the idle or error that ends the request.
event() {
  fixture_event='{"id":"'"$1"'","timestamp":"2026-01-01T00:00:00Z","type":"'"$2"'","data":'"$3"'}'
  reply '{"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"'"$sid"'","event":'"$fixture_event"'}}'
  case "$2" in
    assistant.message) fixture_response=$fixture_event ;;
    session.idle)
      fixture_completion=$1
      case "$3" in *'"aborted":true'*) fixture_aborted=true ;; esac
      ;;
    session.error)
      fixture_completion=$1
      fixture_error=
      case "$3" in
        *'"message":"'*)
          _m=${3##*'"message":"'}
          fixture_error=${_m%%'"'*}
          ;;
      esac
      ;;
  esac
}

# The same entry stamped with a sub-agent's envelope attribution: `agent_event <id> <agentId>
# <type> <data-object>`, the shape the CLI gives every event a sub-agent originates.
agent_event() {
  reply '{"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"'"$sid"'","event":{"id":"'"$1"'","timestamp":"2026-01-01T00:00:00Z","agentId":"'"$2"'","type":"'"$3"'","data":'"$4"'}}}'
}

# An entry exactly as a live CLI wrote it, envelope and all: `raw_event <event-object>`. This is how
# a sanitized capture replays in stream order.
raw_event() {
  reply '{"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"'"$sid"'","event":'"$1"'}}'
}

while IFS= read -r header; do
  case "$header" in
    Content-Length:*) ;;
    *) continue ;;
  esac
  length=${header#Content-Length:}
  length=${length#"${length%%[! 	]*}"}
  length=${length%"${length##*[0-9]}"}
  IFS= read -r blank
  body=$(dd bs=1 count="$length" 2>/dev/null)
  append_line "$COPILOT_FIXTURE_LOG" "$body"
  id=
  case "$body" in
    '{"jsonrpc":"2.0","id":'*)
      _i=${body#'{"jsonrpc":"2.0","id":'}
      id=${_i%%[!0-9]*}
      ;;
  esac
  case "$body" in
"#;

/// Answers the protocol-version handshake with the version this SDK build speaks, so the fixture
/// stays compatible when the SDK is upgraded.
pub fn connect_arm() -> String {
    connect_arm_with_version(COPILOT_SUGGESTED_VERSION)
}

/// The Copilot CLI version this build suggests, matching the live CLI it was verified against.
pub const COPILOT_SUGGESTED_VERSION: &str = "1.0.125";

/// Answers both startup version requests with a compatible protocol and `version` as the CLI
/// package version.
pub fn connect_arm_with_version(version: &str) -> String {
    format!(
        r#"    *'"method":"connect"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"ok":true,"protocolVersion":{protocol},"version":"{version}"}}}}'
      ;;
    *'"method":"status.get"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"version":"{version}","protocolVersion":{protocol}}}}}'
      ;;
"#,
        protocol = copilot_sdk::SDK_PROTOCOL_VERSION,
    )
}

/// A protocol version newer than any this SDK build speaks, standing in for a CLI ahead of Shaman.
pub const NEWER_PROTOCOL: u32 = copilot_sdk::SDK_PROTOCOL_VERSION + 1_000;

/// A protocol version older than any this SDK build speaks, standing in for a CLI behind Shaman.
pub const OLDER_PROTOCOL: u32 = 1;

/// A `connect` arm reporting `drifted`, a protocol version outside the range this SDK build
/// speaks — until [`ScriptedCopilot::upgrade`] leaves the marker that makes the same fixture answer
/// compatibly, which is the user bringing the two sides back together outside Shaman.
pub fn upgradable_connect_arm(drifted: u32) -> String {
    format!(
        r#"    *'"method":"connect"'*)
      if [ -e "$COPILOT_FIXTURE_UPGRADED" ]; then
        reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"ok":true,"protocolVersion":{compatible},"version":"0.0.0-fixture"}}}}'
      else
        reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"ok":true,"protocolVersion":{drifted},"version":"9.9.9-fixture"}}}}'
      fi
      ;;
    *'"method":"status.get"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"version":"{suggested}","protocolVersion":{compatible}}}}}'
      ;;
"#,
        compatible = copilot_sdk::SDK_PROTOCOL_VERSION,
        suggested = COPILOT_SUGGESTED_VERSION,
    )
}

/// What the CLI answers the sign-in check with once it holds credentials it can work with, as CLI
/// 1.0.88 answers for its own login: the account, never the credentials themselves.
const SIGNED_IN: &str = r#"{"authInfo":{"type":"user","host":"https://github.com","login":"fixture-user","copilotUser":{"login":"fixture-user"}}}"#;

/// What it answers while it holds none, which is all a signed-out CLI has to say about why.
const SIGNED_OUT: &str = r#"{"authErrors":["no credentials on file"]}"#;

/// What a CLI signed in through the gh CLI answers, as CLI 1.0.88 does: the credentials stay with
/// the CLI, so the answer names the account and how it was resolved and carries no token. The
/// SDK's own typing of this answer expects one, which is the shape Shaman must not depend on
/// (docs/validation/copilot-signin-credential-shape.md).
const SIGNED_IN_THROUGH_GH_CLI: &str = r#"{"authInfo":{"type":"gh-cli","host":"https://github.com","login":"fixture-user","copilotUser":{"login":"fixture-user"}}}"#;

/// An `account.getCurrentAuth` arm answering every sign-in check with `answer`, a JSON result
/// literal.
fn current_auth_arm(answer: &str) -> String {
    format!(
        r#"    *'"method":"account.getCurrentAuth"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{answer}}}'
      ;;
"#
    )
}

/// An `account.getCurrentAuth` arm for a CLI a user is already signed in to, which is what every
/// fixture that gets as far as a catalog needs.
pub fn signed_in_arm() -> String {
    current_auth_arm(SIGNED_IN)
}

/// An `account.getCurrentAuth` arm for a CLI whose credentials come from the gh CLI rather than
/// its own sign-in, which is what a user who never ran `copilot login` has.
pub fn gh_cli_signed_in_arm() -> String {
    current_auth_arm(SIGNED_IN_THROUGH_GH_CLI)
}

/// The same arm for a CLI holding no credentials at all — until [`ScriptedCopilot::sign_in`] leaves
/// the marker that makes it answer signed in, which is the user signing in with the Copilot CLI
/// while Shaman is running.
pub fn signed_out_arm() -> String {
    format!(
        r#"    *'"method":"account.getCurrentAuth"'*)
      if [ -e "$COPILOT_FIXTURE_SIGNED_IN" ]; then
        reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{SIGNED_IN}}}'
      else
        reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{SIGNED_OUT}}}'
      fi
      ;;
"#
    )
}

/// An `account.getCurrentAuth` arm from a CLI that has never heard of the method, which is how one
/// too old for the protocol Shaman speaks answers a query it predates.
pub fn unknown_method_arm() -> String {
    r#"    *'"method":"account.getCurrentAuth"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"error":{"code":-32601,"message":"unknown method"}}'
      ;;
"#
    .to_owned()
}

/// A `session.create` arm answering with the identifier Shaman generated for the Session, and holding
/// on to it so the arms that follow can address their events at that Session. It brings the
/// permission-mode arm with it, because every Session Shaman opens sets one.
pub fn create_session_arm() -> String {
    r#"    *'"method":"session.create"'*)
      sid=$(printf '%s' "$body" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"sessionId":"'"$sid"'"}}'
      ;;
"#
    .to_owned()
        + &permission_mode_arm()
}

/// A `session.resume` arm answering with the identifier Shaman asked to resume, and holding on to it
/// so the arms that follow can address their events at that Session — a resumed Session carries on
/// under the identifier it was created with.
pub fn resume_session_arm() -> String {
    r#"    *'"method":"session.resume"'*)
      sid=$(printf '%s' "$body" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"sessionId":"'"$sid"'"}}'
      ;;
"#
    .to_owned()
        + &permission_mode_arm()
}

/// A `session.permissions.setMode` arm applying whichever mode Shaman asks for, as a CLI whose
/// policy permits every mode does.
pub fn permission_mode_arm() -> String {
    r#"    *'"method":"session.permissions.setMode"'*)
      mode=$(printf '%s' "$body" | sed -n 's/.*"mode":"\([^"]*\)".*/\1/p')
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"mode":"'"$mode"'","success":true}}'
      ;;
"#
    .to_owned()
}

/// A `session.resume` arm refusing the resume, standing in for a CLI that no longer holds the
/// Session the Resume State names.
pub fn forgotten_session_arm() -> String {
    r#"    *'"method":"session.resume"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"error":{"code":-32602,"message":"session not found"}}'
      ;;
"#
    .to_owned()
}

/// A `session.skills.reload` arm, which the SDK issues on every resume and waits for before it
/// hands the Session back.
pub fn skills_reload_arm() -> String {
    r#"    *'"method":"session.skills.reload"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{}}'
      ;;
"#
    .to_owned()
}

/// A `session.model.getCurrent` arm reporting the Model the Session resolved to, with the reasoning
/// effort and context tier in force on it.
pub fn current_model_arm(model: &str, effort: &str, tier: &str) -> String {
    format!(
        r#"    *'"method":"session.model.getCurrent"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"modelId":"{model}","reasoningEffort":"{effort}","contextTier":"{tier}"}}}}'
      ;;
"#
    )
}

/// A `session.model.getCurrent` arm from a CLI with no Model in force on the Session — what a
/// real CLI reports for a fresh Session created without a Model, before anything has resolved one.
pub fn modelless_current_model_arm() -> String {
    r#"    *'"method":"session.model.getCurrent"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{}}'
      ;;
"#
    .to_owned()
}

/// A `session.model.list` arm answering with the Session's own catalog — empty, since Shaman asks
/// only so the CLI resolves it before a switch — and noting, for [`cold_switch_refusing_arm`],
/// that this Session's was asked for.
pub fn session_models_arm() -> String {
    r#"    *'"method":"session.model.list"'*)
      sid=$(printf '%s' "$body" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      : > "$COPILOT_FIXTURE_LOG.listed-$sid"
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"list":[]}}'
      ;;
"#
    .to_owned()
}

/// Copilot's Auto routing metadata as it lists it beside its Models, in the CLI's order: visible
/// tiers, one of them disabled with Copilot's reason, and two it keeps out of a picker. The Fusion
/// tiers carry the name Copilot asks to be told them by, as CLI 1.0.114 lists them.
pub const AUTO_TIERS: &str = concat!(
    r#"{"defaultTier":"hydrafusion","tiers":["#,
    r#"{"id":"balance","displayName":"Standard","type":"auto","fusionTier":"standard","#,
    r#""description":"Versatile models.","status":{"enabled":true,"pickerVisible":true}},"#,
    r#"{"id":"hydrafusion-max","displayName":"Max","type":"fusion","fusionTier":"max","#,
    r#""description":"The most capable models.","status":{"enabled":false,"pickerVisible":true,"#,
    r#""reason":"plan","message":"Not on your plan."}},"#,
    r#"{"id":"hydrafusion","displayName":"High","type":"fusion","fusionTier":"high","#,
    r#""description":"Capable models.","status":{"enabled":true}},"#,
    r#"{"id":"secret","displayName":"Secret","type":"auto","#,
    r#""description":"Hidden.","status":{"enabled":true,"pickerVisible":false}},"#,
    r#"{"id":"fast","displayName":"Fast","type":"auto","#,
    r#""description":"Latency.","status":{"enabled":true,"pickerVisible":true}}]}"#,
);

/// `session.model.switchTo` and `session.model.getCurrent` arms keeping a Session's Model and tier as
/// the CLI does: a switch naming no tier leaves it alone, and it stays even while a concrete Model is
/// selected. A tier asked for by its Fusion name is held, and reported, under the routing ID that
/// name stands for. A switch to `autoTier` `not-a-tier` is refused.
pub fn tiered_model_arms() -> String {
    r#"    *'"method":"session.model.switchTo"'*'"autoTier":"not-a-tier"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"error":{"code":-32603,"message":"Auto preference not-a-tier is unavailable for this account"}}'
      ;;
    *'"method":"session.model.switchTo"'*)
      printf '%s' "$body" | sed -n 's/.*"modelId":"\([^"]*\)".*/\1/p' > "$COPILOT_FIXTURE_LOG.model"
      case "$body" in
        *'"autoTier":null'*) rm -f "$COPILOT_FIXTURE_LOG.tier" ;;
        *'"autoTier":"'*) printf '%s' "$body" | sed -n 's/.*"autoTier":"\([^"]*\)".*/\1/p' > "$COPILOT_FIXTURE_LOG.tier" ;;
        *'"fusionTier":"standard"'*) printf '%s' balance > "$COPILOT_FIXTURE_LOG.tier" ;;
        *'"fusionTier":"high"'*) printf '%s' hydrafusion > "$COPILOT_FIXTURE_LOG.tier" ;;
        *'"fusionTier":"max"'*) printf '%s' hydrafusion-max > "$COPILOT_FIXTURE_LOG.tier" ;;
      esac
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"modelId":"switched"}}'
      ;;
    *'"method":"session.model.getCurrent"'*)
      current='{}'
      if [ -s "$COPILOT_FIXTURE_LOG.model" ]; then
        current='{"modelId":"'"$(cat "$COPILOT_FIXTURE_LOG.model")"'"'
        if [ -s "$COPILOT_FIXTURE_LOG.tier" ]; then
          current="$current"',"autoTier":"'"$(cat "$COPILOT_FIXTURE_LOG.tier")"'"'
        fi
        current="$current"'}'
      fi
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":'"$current"'}'
      ;;
"#
    .to_owned()
}

/// A `session.model.switchTo` arm judging a reasoning effort as CLI 1.0.88 does: a switch naming
/// one on a Session whose own Models were never listed is refused as unsupported, whatever the
/// effort and whether or not the flat catalog offers it, and accepted once they were.
pub fn cold_switch_refusing_arm() -> String {
    r#"    *'"method":"session.model.switchTo"'*'"reasoningEffort"'*)
      sid=$(printf '%s' "$body" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      effort=$(printf '%s' "$body" | sed -n 's/.*"reasoningEffort":"\([^"]*\)".*/\1/p')
      model=$(printf '%s' "$body" | sed -n 's/.*"modelId":"\([^"]*\)".*/\1/p')
      if [ -e "$COPILOT_FIXTURE_LOG.listed-$sid" ]; then
        reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"modelId":"'"$model"'"}}'
      else
        reply '{"jsonrpc":"2.0","id":'"$id"',"error":{"code":-32603,"message":"Request session.model.switchTo failed with message: Reasoning effort '\'"$effort"\'' is not supported for model '\'"$model"\''."}}'
      fi
      ;;
"#
    .to_owned()
}

/// A `session.model.switchTo` arm that accepts whatever Model the Turn asks for.
pub fn switch_model_arm() -> String {
    r#"    *'"method":"session.model.switchTo"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"modelId":"switched"}}'
      ;;
"#
    .to_owned()
}

/// The `session.send` and `session.sendAndWait` arms that accept the Prompt and then play
/// `timeline` — `event` lines, and whatever else the test wants the CLI to do while the Turn runs.
///
/// Like the CLI, each opens the timeline with the `user.message` the Prompt became, carrying the ID
/// the request is answered with. `session.send` answers before the timeline plays;
/// `session.sendAndWait` answers once the timeline's idle or error ends the request, naming that
/// entry and the last assistant message, and never if the timeline holds neither.
///
/// The Session the timeline plays against is the one the Prompt was addressed to rather than the
/// one created most recently, because a server running an Errand alongside a Turn holds two Copilot
/// Sessions at once and each one's events belong to it alone.
pub fn send_arm(timeline: &str) -> String {
    format!(
        r#"    *'"method":"session.send"'*)
      sid=$(printf '%s' "$body" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"messageId":"fixture-message"}}}}'
      event fixture-user-message user.message '{{"content":"","messageId":"fixture-message","delivery":"idle"}}'
{timeline}      ;;
    *'"method":"session.sendAndWait"'*)
      sid=$(printf '%s' "$body" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      waited=$id
      fixture_response= fixture_completion= fixture_aborted=false fixture_error=
      event fixture-user-message user.message '{{"content":"","messageId":"fixture-message","delivery":"idle"}}'
{timeline}      if [ -n "$fixture_error" ]; then
        reply '{{"jsonrpc":"2.0","id":'"$waited"',"error":{{"code":-32603,"message":"'"$fixture_error"'","data":{{"completionEventId":"'"$fixture_completion"'"}}}}}}'
      elif [ -n "$fixture_completion" ]; then
        reply '{{"jsonrpc":"2.0","id":'"$waited"',"result":{{"messageId":"fixture-message","aborted":'"$fixture_aborted"',"completionEventId":"'"$fixture_completion"'"'"${{fixture_response:+,\"response\":$fixture_response}}"'}}}}'
      fi
      ;;
"#
    )
}

/// A `session.detach` arm acknowledging that the client is done with the Session, which is what
/// the SDK sends when a Session is disconnected.
pub fn detach_session_arm() -> String {
    r#"    *'"method":"session.detach"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"success":true}}'
      ;;
"#
    .to_owned()
}

/// A `session.delete` arm acknowledging that everything the CLI filed under the Session is gone,
/// which is what a real CLI answers once it has stopped listing it.
pub fn delete_session_arm() -> String {
    r#"    *'"method":"session.delete"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"success":true}}'
      ;;
"#
    .to_owned()
}

/// A `session.abort` arm that acknowledges the whole-loop abort and then plays `timeline` — the
/// aborted idle a real CLI reports once its loop has stopped, and whatever else the test wants.
pub fn abort_arm(timeline: &str) -> String {
    format!(
        r#"    *'"method":"session.abort"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{}}}}'
{timeline}      ;;
"#
    )
}

/// A `session.abort` arm that never answers, standing in for a CLI that has stopped acknowledging
/// while its read loop still runs.
pub fn silent_abort_arm() -> String {
    r#"    *'"method":"session.abort"'*)
      :
      ;;
"#
    .to_owned()
}

/// An arm accepting the permission decision the harness answers a request with, so a fixture that
/// asks for one is not left waiting.
pub fn permission_decision_arm() -> String {
    r#"    *'"method":"session.permissions.handlePendingPermissionRequest"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{}}'
      ;;
"#
    .to_owned()
}

/// A `models.list` arm answering with `models`, a JSON array literal.
pub fn models_arm(models: &str) -> String {
    format!(
        r#"    *'"method":"models.list"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"models":{models}}}}}'
      ;;
"#
    )
}

/// A `models.list` arm answering with `models` and, beside them, `auto`: the routing tiers Copilot
/// offers its `auto` Model, a JSON object literal.
pub fn tiered_models_arm(models: &str, auto: &str) -> String {
    format!(
        r#"    *'"method":"models.list"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"models":{models},"auto":{auto}}}}}'
      ;;
"#
    )
}

pub struct ScriptedCopilot {
    _directory: tempfile::TempDir,
    executable: std::path::PathBuf,
    script: String,
    log: std::path::PathBuf,
    attempts: std::path::PathBuf,
    argv: std::path::PathBuf,
    exited: std::path::PathBuf,
    release: std::path::PathBuf,
    signed_in: std::path::PathBuf,
    upgraded: std::path::PathBuf,
}

impl ScriptedCopilot {
    /// A fixture that handles the handshake, answers a discovery's sign-in check with a signed-in
    /// user, and answers `models.list` with `models`.
    pub fn with_models(models: &str) -> Self {
        Self::new(&format!(
            "{}{}{}",
            connect_arm(),
            signed_in_arm(),
            models_arm(models)
        ))
    }

    /// A fixture whose request handling is exactly `case_arms`, each an `sh` `case` arm over the
    /// request body.
    pub fn new(case_arms: &str) -> Self {
        let directory = tempfile::tempdir().expect("create scripted Copilot directory");
        let path = |name: &str| directory.path().join(name);
        let executable = path("copilot");
        let log = path("requests.jsonl");
        let attempts = path("attempts");
        let argv = path("argv");
        let exited = path("exited");
        let release = path("release");
        let signed_in = path("signed-in");
        let upgraded = path("upgraded");
        let script = format!("{SCRIPT_PREFIX}{case_arms}  esac\ndone\n")
            .replace("$COPILOT_FIXTURE_LOG", fixture_path(&log))
            .replace("$COPILOT_FIXTURE_ATTEMPTS", fixture_path(&attempts))
            .replace("$COPILOT_FIXTURE_ARGV", fixture_path(&argv))
            .replace("$COPILOT_FIXTURE_EXITED", fixture_path(&exited))
            .replace("$COPILOT_FIXTURE_RELEASE", fixture_path(&release))
            .replace("$COPILOT_FIXTURE_SIGNED_IN", fixture_path(&signed_in))
            .replace("$COPILOT_FIXTURE_UPGRADED", fixture_path(&upgraded));
        write_executable(&executable, &script);
        Self {
            _directory: directory,
            executable,
            script,
            log,
            attempts,
            argv,
            exited,
            release,
            signed_in,
            upgraded,
        }
    }

    /// Takes the program off disk, standing in for a Copilot CLI the user has not installed. The
    /// runtime already holds the path, so [`install`](Self::install) is the user installing it
    /// while Shaman runs.
    pub fn uninstall(&self) {
        std::fs::remove_file(&self.executable).expect("uninstall the scripted Copilot");
    }

    /// Puts the program back at the path the runtime resolves.
    pub fn install(&self) {
        write_executable(&self.executable, &self.script);
    }

    /// Signs the fixture's user in, which is what [`sign_in_arm`] answers a discovery with from
    /// here on.
    pub fn sign_in(&self) {
        std::fs::write(&self.signed_in, b"signed in").expect("sign the scripted Copilot in");
    }

    /// Moves the fixture to a protocol version Shaman speaks, which is what
    /// [`upgradable_connect_arm`] answers the handshake with from here on.
    pub fn upgrade(&self) {
        std::fs::write(&self.upgraded, b"upgraded").expect("upgrade the scripted Copilot");
    }

    /// Lets a fixture holding at `$COPILOT_FIXTURE_RELEASE` carry on, so a test can arrange the
    /// Session it wants before the CLI plays the rest of its timeline.
    pub fn release(&self) {
        std::fs::write(&self.release, b"release").expect("release the scripted Copilot timeline");
    }

    /// Lets a fixture holding at `$COPILOT_FIXTURE_RELEASE-<gate>` carry on — a second hold in a
    /// timeline that already waited on [`release`](Self::release), so a test can read the Session
    /// at each of two moments.
    pub fn release_gate(&self, gate: &str) {
        let mut path = self.release.clone().into_os_string();
        path.push(format!("-{gate}"));
        std::fs::write(path, b"release").expect("release the scripted Copilot timeline's gate");
    }

    pub fn executable(&self) -> &std::path::Path {
        &self.executable
    }

    /// Where everything the runtime sent the CLI is written, a line a request.
    pub fn log(&self) -> &std::path::Path {
        &self.log
    }

    /// How many times the fixture has been launched — one per shared-harness process.
    pub fn launches(&self) -> usize {
        std::fs::read_to_string(&self.attempts)
            .unwrap_or_default()
            .trim()
            .parse()
            .unwrap_or(0)
    }

    /// The arguments the runtime launched the CLI with.
    pub fn arguments(&self) -> Vec<String> {
        std::fs::read_to_string(&self.argv)
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }

    /// The methods the runtime asked the CLI for, in the order they arrived.
    pub fn methods(&self) -> Vec<String> {
        captured_methods(&self.log)
    }

    /// Everything the runtime sent the CLI, in the order it arrived.
    pub fn requests(&self) -> Vec<serde_json::Value> {
        captured_requests(&self.log)
    }

    /// The first request the runtime made for `method`, once it has.
    pub async fn wait_for_request(&self, method: &str) -> serde_json::Value {
        timeout(PROGRESS_DEADLINE, async {
            loop {
                if let Some(request) = self.requests().into_iter().find(|request| {
                    request.get("method").and_then(serde_json::Value::as_str) == Some(method)
                }) {
                    return request;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "scripted Copilot receives {method}; captured methods: {:?}",
                self.methods()
            )
        })
    }

    pub async fn wait_for_exit(&self) {
        timeout(PROGRESS_DEADLINE, async {
            while !self.exited.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("scripted Copilot exits cooperatively");
    }
}

fn fixture_path(path: &std::path::Path) -> &str {
    path.to_str().expect("fixture path is UTF-8")
}

/// The arms every Copilot conversation needs before a Prompt reaches it — the handshake, the
/// catalog, Session creation, and the Model the Session runs under — for a test that adds arms of
/// its own beside them.
pub fn conversation_arms() -> String {
    conversation_arms_with_version(COPILOT_SUGGESTED_VERSION)
}

pub fn conversation_arms_with_version(version: &str) -> String {
    format!(
        "{}{}{}{}{}{}{}{}",
        connect_arm_with_version(version),
        signed_in_arm(),
        models_arm(COPILOT_MODELS),
        create_session_arm(),
        current_model_arm("claude-fixture", "high", "default"),
        session_models_arm(),
        switch_model_arm(),
        permission_decision_arm(),
    )
}

/// A fixture that carries a Session from creation through one Turn, playing `timeline` while it
/// runs.
pub fn conversation_fixture(timeline: &str) -> ScriptedCopilot {
    ScriptedCopilot::new(&format!("{}{}", conversation_arms(), send_arm(timeline)))
}

/// The same fixture for a Session that outlives the CLI process it was created on: it answers the
/// resume Shaman comes back with, and plays `timeline` for every Turn either side of that.
pub fn resumable_conversation_fixture(timeline: &str) -> ScriptedCopilot {
    ScriptedCopilot::new(&format!(
        "{}{}{}{}",
        conversation_arms(),
        resume_session_arm(),
        skills_reload_arm(),
        send_arm(timeline),
    ))
}

fn test_server_timings() -> server::ServerTimings {
    server::ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        ..server::ServerTimings::default()
    }
}

/// A Copilot Session whose first Turn is running, which is what a steer or an interrupt needs
/// something to act on. Holds everything the Turn runs on for as long as the test does — the state
/// directory and Workspace included, which are only alive while this is.
pub struct LiveTurn {
    _state_dir: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    _config_dir: Option<tempfile::TempDir>,
    server: RunningServer,
    pub client: ManagedClient,
    pub feed: SessionSubscription,
    pub session_id: SessionId,
    pub turn_id: TurnId,
}

impl LiveTurn {
    /// Opens a Session on `runtime` under `name`, delivers `prompt`, and comes back once the Turn
    /// it began is running. `name` is the client channel, so each test needs its own.
    pub async fn start(runtime: CopilotRuntime, name: &'static str, prompt: &str) -> Self {
        Self::start_with_config(runtime, name, prompt, None, test_server_timings()).await
    }

    /// As [`Self::start`], on a server whose Broker waits `within` to be told whose a call is.
    pub async fn start_placing_calls_within(
        runtime: CopilotRuntime,
        name: &'static str,
        prompt: &str,
        within: Duration,
    ) -> Self {
        let timings = test_server_timings().with_broker_call_placed_within(within);
        Self::start_with_config(runtime, name, prompt, None, timings).await
    }

    pub async fn start_configured(
        runtime: CopilotRuntime,
        name: &'static str,
        prompt: &str,
        document: &str,
    ) -> Self {
        Self::start_with_config(runtime, name, prompt, Some(document), test_server_timings()).await
    }

    async fn start_with_config(
        runtime: CopilotRuntime,
        name: &'static str,
        prompt: &str,
        document: Option<&str>,
        timings: server::ServerTimings,
    ) -> Self {
        let state_dir = tempfile::tempdir().expect("create isolated state directory");
        let workspace = tempfile::tempdir().expect("create valid Workspace");
        let config_dir = document.map(|document| {
            let directory = tempfile::tempdir().expect("create isolated config directory");
            crate::support::write_config_enabling(directory.path(), document, "copilot");
            directory
        });
        let mut config = ServerConfig::new(state_dir.path(), name).expect("configure server");
        if let Some(directory) = &config_dir {
            config = config.with_config_dir(directory.path());
        }
        let server = crate::support::enabled_server::spawn_with_provider_and_timings(
            config,
            std::sync::Arc::new(runtime),
            timings,
        )
        .await
        .expect("spawn server");
        let client = connect(state_dir.path(), name).await;
        let created = client
            .create_session(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: shaman::protocol::ExecutionDirectory {
                    path: workspace.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: prompt.to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .await
            .expect("create Session");
        let mut feed = client
            .subscribe_session(created.session.id)
            .await
            .expect("subscribe to Session SSE");
        let running = session_where(
            &client,
            &mut feed,
            created.session.id,
            "the Prompt begins a Turn Copilot is running",
            |snapshot| {
                snapshot.turns.first().is_some_and(|turn| {
                    matches!(turn.status, TurnStatus::Active | TurnStatus::Completed)
                })
            },
        )
        .await;
        Self {
            _state_dir: state_dir,
            _workspace: workspace,
            _config_dir: config_dir,
            server,
            client,
            feed,
            session_id: created.session.id,
            turn_id: running.turns[0].id,
        }
    }

    /// The Session once `predicate` holds of it, over this fixture's own feed.
    pub async fn wait_for(
        &mut self,
        what: &str,
        predicate: impl Fn(&SessionSnapshot) -> bool,
    ) -> SessionSnapshot {
        session_where(
            &self.client,
            &mut self.feed,
            self.session_id,
            what,
            predicate,
        )
        .await
    }

    pub async fn shutdown(self) {
        let Self {
            server,
            client,
            feed,
            ..
        } = self;
        drop(feed);
        drop(client);
        server.shutdown().await.expect("shut the server down");
    }
}

/// A Session opened on `copilot` with `prompt` delivered, holding everything the Turn runs on for
/// as long as the test does — without waiting on the Turn, which may settle before a test could
/// see it running. `name` is the client channel, so each test needs its own.
pub struct Opened {
    _state_dir: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    pub server: RunningServer,
    pub client: ManagedClient,
    pub session_id: SessionId,
}

pub async fn opened_session(copilot: &ScriptedCopilot, name: &'static str, prompt: &str) -> Opened {
    opened_session_on(CopilotRuntime::new(copilot.executable()), name, prompt).await
}

/// The same Session opened in `workspace`, which the test made — so a timeline can name its paths,
/// and the files in it are what the test put there.
pub async fn opened_session_in(
    copilot: &ScriptedCopilot,
    name: &'static str,
    prompt: &str,
    workspace: tempfile::TempDir,
) -> Opened {
    open_session(
        CopilotRuntime::new(copilot.executable()),
        name,
        prompt,
        workspace,
    )
    .await
}

/// The same Session opened on a `runtime` the caller has already tuned — injected timings above
/// all.
pub async fn opened_session_on(
    runtime: CopilotRuntime,
    name: &'static str,
    prompt: &str,
) -> Opened {
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    open_session(runtime, name, prompt, workspace).await
}

async fn open_session(
    runtime: CopilotRuntime,
    name: &'static str,
    prompt: &str,
    workspace: tempfile::TempDir,
) -> Opened {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), name).expect("configure server"),
        std::sync::Arc::new(runtime),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), name).await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: prompt.to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session");
    Opened {
        _state_dir: state_dir,
        _workspace: workspace,
        server,
        client,
        session_id: created.session.id,
    }
}

/// A server hosting Copilot alone, driven against `copilot`, and a client connected to it. `name`
/// is the client channel, so each test needs its own.
pub async fn hosting(
    copilot: &ScriptedCopilot,
    name: &'static str,
    state_dir: &std::path::Path,
) -> (RunningServer, ManagedClient) {
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir, name).expect("configure server"),
        std::sync::Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    (server, connect(state_dir, name).await)
}

/// Copilot's own place in a catalog covering every hosted Provider.
pub fn copilot_catalog(catalog: &ModelCatalog) -> &ProviderModelCatalog {
    catalog
        .providers
        .iter()
        .find(|provider| provider.provider == ProviderId::new("copilot"))
        .expect("the catalog lists the Copilot Provider")
}

pub async fn connect(state_dir: &std::path::Path, name: &str) -> ManagedClient {
    connect_in(ManagedClientConfig::new(state_dir, name).expect("configure client")).await
}

/// The same connection over a client `config` the caller has already tuned — a test that outlives
/// one server needs its own data directory pinned so the replacement finds the same Sessions.
pub async fn connect_in(config: ManagedClientConfig) -> ManagedClient {
    let mut client = ManagedClient::connect(config)
        .await
        .expect("connect client");
    receive_initial_state(&mut client).await;
    client
}

/// The agent Messages in `snapshot`, in Transcript order — the Prompt's own Message is a Message
/// too, and it is never what a Provider produced.
pub fn agent_messages(snapshot: &SessionSnapshot) -> Vec<&Message> {
    snapshot
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::Agent)
        .collect()
}

/// The Session once the Turn at `turn_index` has stopped running, whatever it settled as, read
/// from a Session feed opened for the wait.
pub async fn settled_session(
    client: &ManagedClient,
    session_id: SessionId,
    turn_index: usize,
) -> SessionSnapshot {
    let mut feed = client
        .subscribe_session(session_id)
        .await
        .expect("subscribe to Session SSE");
    settled_session_on(client, &mut feed, session_id, turn_index).await
}

/// The same wait over a feed the caller already holds, for a test that must be subscribed before
/// it delivers the Prompt it is waiting on.
pub async fn settled_session_on(
    client: &ManagedClient,
    feed: &mut SessionSubscription,
    session_id: SessionId,
    turn_index: usize,
) -> SessionSnapshot {
    session_where(
        client,
        feed,
        session_id,
        &format!("Copilot Turn {turn_index} settles"),
        |snapshot| {
            snapshot
                .turns
                .get(turn_index)
                .is_some_and(|turn| turn.status != TurnStatus::Active)
        },
    )
    .await
}

/// The Session once `predicate` holds of it, read from a feed the caller already holds. `what`
/// names what was being waited for, so a wait that runs out says which one did.
pub async fn session_where(
    client: &ManagedClient,
    feed: &mut SessionSubscription,
    session_id: SessionId,
    what: &str,
    predicate: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = client
                .read_session(session_id)
                .await
                .expect("read Session while its Turn runs");
            if predicate(&snapshot) {
                return snapshot;
            }
            feed.next()
                .await
                .expect("Session feed remains open")
                .expect("Session event is valid");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"))
}

/// A config root turning Title derivation off, for a test whose subject is the Turn rather than the
/// Errand Shaman runs beside it. Both land on the same Copilot CLI, so a Session that named an Agent
/// Selection — which is what makes it a Session worth deriving a Title for — would otherwise have
/// the Errand's own Copilot Session interleaving with its own.
pub fn titling_turned_off() -> tempfile::TempDir {
    config_root_pinning(&DerivationErrand::Off)
}

/// A timeline replaying a sanitized live capture — one timeline entry per line — as the scripted
/// CLI's output for the Prompt, keeping only the lines `keep` accepts.
///
/// The captures ran under approve-all, so each `permission.requested` was answered the moment it
/// was asked. Replayed with no one to answer it, it opens an Approval whose settle races the
/// timeline, which is nothing to do with what the captures record, so the permission entries are
/// left out.
pub fn replay_capture(capture: &str, keep: impl Fn(&str) -> bool) -> String {
    capture
        .lines()
        .filter(|line| {
            !line.trim().is_empty() && !line.contains(r#""type":"permission."#) && keep(line)
        })
        .map(|line| format!("      raw_event '{}'\n", line.replace('\'', r"'\''")))
        .collect()
}

/// `snapshot`'s Transcript, in order, as lines naming each Turn by its place and each item by
/// what a reader meets: a Message by who it is from and what it says, an Activity by its kind and
/// what it ran, used, or was asked. `parent` is the Session a Delegation from the parent names.
pub fn transcript_outline(snapshot: &SessionSnapshot, parent: Option<SessionId>) -> Vec<String> {
    let turn = |turn_id| {
        snapshot
            .turns
            .iter()
            .position(|turn| turn.id == turn_id)
            .expect("every item stands in one of the Session's Turns")
    };
    snapshot
        .transcript
        .iter()
        .map(|item| match item {
            TranscriptItem::Message { message_id } => {
                let message = snapshot
                    .messages
                    .iter()
                    .find(|message| message.id == *message_id)
                    .expect("the Transcript names a Message the Session holds");
                let from = match &message.role {
                    MessageRole::Delegation(Delegator { session_id, name }) => {
                        if Some(*session_id) == parent {
                            "delegation from the parent".to_owned()
                        } else {
                            format!("delegation from {}", name.as_deref().unwrap_or("?"))
                        }
                    }
                    role if message.status == MessageStatus::Superseded => {
                        format!("{role:?}, passed over")
                    }
                    role => format!("{role:?}"),
                };
                format!(
                    "turn {}: {from}: {}",
                    turn(message.turn_id),
                    message.content
                )
            }
            TranscriptItem::Activity { activity_id } => {
                let activity = snapshot
                    .activities
                    .iter()
                    .find(|activity| activity.id() == *activity_id)
                    .expect("the Transcript names an Activity the Session holds");
                let what = match activity {
                    Activity::Command { command, .. } => format!("command {command}"),
                    Activity::ToolCall {
                        server,
                        name,
                        input,
                        ..
                    } => match server {
                        Some(server) => format!("tool call {server}/{name} {input}"),
                        None => format!("tool call {name} {input}"),
                    },
                    Activity::Subagent {
                        name,
                        description,
                        status,
                        ..
                    } => format!("subagent {name} ({description}) {status:?}"),
                    Activity::Reasoning { .. } => "reasoning".to_owned(),
                    Activity::Route { decision, .. } => {
                        decision.sentence(shaman::provider::provider_name)
                    }
                    Activity::Reroute { reroute, .. } => {
                        reroute.sentence(shaman::provider::provider_name, ModelId::to_string)
                    }
                    other => format!("{other:?}"),
                };
                format!(
                    "turn {}: {what}",
                    turn(activity.turn_id().expect("the Activity belongs to a Turn"))
                )
            }
            TranscriptItem::Unknown => {
                panic!("a Server of this build writes no item of a kind it does not know")
            }
        })
        .collect()
}

/// The child Sessions `parent`'s Subagent rows lead into, by the name each row gives.
pub fn subagent_children(parent: &SessionSnapshot) -> Vec<(String, SessionId)> {
    parent
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::Subagent {
                name, session_id, ..
            } => Some((name.clone(), *session_id)),
            _ => None,
        })
        .collect()
}

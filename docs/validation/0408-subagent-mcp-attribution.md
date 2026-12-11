# Per-Subagent signals on MCP calls (#408)

Captured 2026-09-27 with `examples/broker_harness_capture.rs`. In each run the
main agent called the loopback MCP endpoint's `echo_context` itself, then had
one native Subagent call it. The endpoint recorded every header and the whole
JSON-RPC request. Each harness was driven the way Shaman drives it:

- **Claude Code 2.1.283**, Model `haiku` (`claude-haiku-4-5-20251001`). One
  stream-json process with `--mcp-config` naming an HTTP server `capture`
  (`Authorization: Bearer capture-token-claude`), `--allowedTools
  'mcp__capture__*'`, `--permission-prompt-tool stdio`. The Subagent was
  launched through the `Agent` tool, once in the foreground and once with
  `run_in_background: true` (`claude attribution [--background 1]`).
- **GitHub Copilot CLI 1.0.88**, through `github-copilot-sdk`
  1.0.15-preview.3, Model `gpt-5-mini`. One Session whose `mcp_servers` named
  `capture` over HTTP (`Authorization: Bearer capture-token-copilot`), with a
  permission handler that logs each request and approves it. The Subagent was a
  `task` agent (`agent_type: general-purpose`, `mode: sync`), also on
  `gpt-5-mini` (`copilot attribution`).
- **Codex CLI 0.157.1**, Model `gpt-5.6-luna`, for comparison. The server came
  through the per-thread `config` map (`0408-codex-per-thread-mcp-config.md`),
  and the Subagent was spawned with `spawn_agent` (`codex subagent --reviewer
  user`).

## Findings

### Claude: no signal in headers; `_meta` names the calling `tool_use`

The main agent's call and the Subagent's call carried the same headers,
byte for byte apart from `content-length`, over the same MCP session:

```
authorization: Bearer capture-token-claude
mcp-session-id: capture-session-1
mcp-protocol-version: 2025-11-25
user-agent: claude-code/2.1.283 (sdk-cli)
```

Each call's `_meta` held two keys:

```json
{"claudecode/toolUseId": "toolu_01X4Ei…", "progressToken": 3}
```

`claudecode/toolUseId` is the id of the `tool_use` block the calling agent
emitted, and stream-json prints that block before the call arrives. The
Subagent's block comes in an `assistant` message whose `parent_tool_use_id`
names the `Agent` call that spawned it:

| Run | Caller | stream-json `tool_use` (`parent_tool_use_id`) | stdout at | MCP call at | `_meta["claudecode/toolUseId"]` |
| --- | --- | --- | --- | --- | --- |
| foreground | main agent | `toolu_01UHKT…` (none) | 4.901 s | 4.906 s | `toolu_01UHKT…` |
| foreground | Subagent | `toolu_01X4Ei…` (`toolu_0197m3…`, the `Agent` call) | 9.337 s | 9.338 s | `toolu_01X4Ei…` |
| background | main agent | `toolu_01SEZT…` (none) | 5.378 s | 5.381 s | `toolu_01SEZT…` |
| background | Subagent | `toolu_0122Vh…` (`toolu_019PcV…`, the `Agent` call) | 9.861 s | 9.866 s | `toolu_0122Vh…` |

In the background run, the parent's Turn had already ended (`result` at
8.377 s) when the Subagent's call arrived. `system` `task_started` names the
same `Agent` call as `tool_use_id`, beside the `task_id`. The Subagent used the
parent's MCP connection; no second `initialize` was seen. Neither call raised a
`can_use_tool` request, so the allowlist covers Subagents.

### Copilot: no signal in headers or `_meta`

The main agent's call and the `task` agent's call carried the same headers over
the same MCP session:

```
authorization: Bearer capture-token-copilot
mcp-session-id: capture-session-1
mcp-protocol-version: 2025-11-25
user-agent: copilot-cli
```

Each call's `_meta` held only a counter, `{"progressToken": 1}` and then
`{"progressToken": 2}`. The Subagent is visible only on the SDK's event stream:

- `tool.execution_start` for the Subagent's call carries its instance id in the
  envelope's `agentId` (`6d14c337-…`), the `toolCallId` (`call_7JUr…`), and
  `parentToolCallId` naming the `task` call.
- The permission request Shaman's handler receives names the root Session's
  `sessionId`, `kind: "mcp"`, `serverName: "capture"`, `toolName:
  "capture-echo_context"` and the same `toolCallId`, but no agent. The
  `permission.requested` event that mirrors it carries the `agentId` in its
  envelope.
- The handler was asked 2 ms before the MCP request, and the request itself
  carries nothing that names `call_7JUr…`.

Joining a call to a Subagent would therefore have to match on timing and
arguments.

### Codex, for comparison: `_meta.threadId` names the calling thread

| Caller | `_meta.threadId` | `_meta.sessionId` | `x-codex-turn-metadata` extras | MCP session |
| --- | --- | --- | --- | --- |
| parent | parent thread `01a0e25a-60f7…` | parent thread | none | `capture-session-1` |
| native child | child thread `01a0e25a-8213…` | parent thread | `parent_thread_id` (parent thread), `subagent_kind: "thread_spawn"`, `thread_source: "subagent"`, the child's `turn_id` | `capture-session-2` |

The child thread id is the `receiverThreadIds[0]` of the `collabAgentToolCall`
item (`tool: "spawnAgent"`) that Shaman's Codex projection already reads. Both
calls carried the parent's token. Every call's `_meta` also had `callId`,
`itemId`, `windowId` and `progressToken`.

## Decision

- **Codex:** the Broker attributes a call to the Session of the thread named by
  `_meta.threadId`, as ADR 0034 and ADR 0035 expect. `sessionId` names the root
  and must not be used for this. Fallback: the token's Session, when `threadId`
  names no Session the Broker knows.
- **Claude: attribution stays at the token's Session.** No header tells a
  Subagent's call apart. The Broker therefore attributes a native Claude
  Subagent's spawn to the Session its token names, as spec #407 and ADR 0035
  decide. Fallback: none needed; the token's Session is the path.

  The capture does leave a candidate for a later spec.
  `_meta["claudecode/toolUseId"]` names the calling `tool_use`, which Shaman's
  Claude projection already places under a native Subagent through
  `parent_tool_use_id`. Joining the two would attribute by identity rather than
  by timing and arguments. But the join runs through the projection's tool_use
  stream, which spec #407 keeps out of scope. It would also depend on the
  projection having read the id when the call arrives: the `tool_use` reached
  stdout 1–5 ms before its call in every run, but over another channel, so
  nothing guarantees that order. The key is vendor-prefixed and undocumented.
- **Copilot: attribution stays at the token's Session.** Nothing on the call
  names the Subagent, and pairing it with the permission request or
  `tool.execution_start` would be the correlation ADR 0035 refused. Fallback:
  none needed; the token's Session is the path.
- **`tools/list` stays at the token's Session for every harness (#540).** Only a
  call names its thread. Codex sets `threadId` and `sessionId` on a
  `tools/call`'s `_meta` (`with_mcp_tool_call_ids_meta` in
  `codex-rs/core/src/mcp_tool_call.rs`), but a `tools/list` carries only the W3C
  trace context `traced_pagination` adds (`codex-rs/rmcp-client/src/trace_context.rs`).
  A native child opens its own MCP session (`capture-session-2` above) with its
  parent's headers, token and all, so nothing names it before its first call. This was read from the Codex source at
  `references/codex` `8f195c9` (2026-09-27), not captured. Claude's and
  Copilot's Subagents share the parent's connection and its listing, and their
  calls stay with the token's Session too, so what they are listed and how
  their calls are answered agree. A native Codex Subagent of a Sidekick is
  therefore listed the Sidekick's Tools and schemas, while its calls are
  answered as its own Session's. A call of one of the Sidekick's own Tools is
  refused as a call of a Tool the Broker does not have. `list_workspaces` is
  offered to it, but the Sidekick's schema for it offers `origin`, which only
  a Sidekick may give, so an `origin` it gives is refused in words telling it
  to call again without `origin`. Fallback: none needed; the call that follows
  is answered.
- **A native Claude or Copilot Subagent of a Sidekick is answered as the
  Sidekick (#544).** Its calls stay with the token's Session, as above, and
  that Session is the Sidekick's, so it is listed and may call every Tool
  that is the Sidekick's alone, though ADR 0042 offers a Sidekick's Subagents
  none of them. That includes `clone_workspace`, which writes a new
  Workspace to the user's disk within a Workspace Root. A brokered Subagent
  presents a token of its own and is refused them, and a native Codex
  Subagent's call is attributed to its own Session and refused them, as
  above. Fallback: none within the Broker; closing it waits on attributing a
  Claude or Copilot Subagent's call by identity, the candidate the Claude
  bullet names.

## Captured again for attributing Claude's and Copilot's calls (2026-12-11)

Claude Code 2.1.331 and GitHub Copilot CLI 1.0.115 were each run against a
loopback stand-in for their Model's API, which scripted the same steps: the
main agent calls the MCP endpoint's `echo_context`, then starts one native
Subagent, which calls it too. No account was signed in to and no Model asked,
so this shows what the harnesses send and nothing of what a Model would do.
Claude was pointed at the stand-in with `ANTHROPIC_BASE_URL`, and Copilot with
`COPILOT_PROVIDER_BASE_URL` in its offline mode, over `--server --stdio`.

| Harness | Caller | Named in its stream as | Read at | MCP call at | `_meta` |
| --- | --- | --- | --- | --- | --- |
| Claude | main agent | `tool_use` `…01`, `parent_tool_use_id: null` | 2.060 s | 2.068 s | `claudecode/toolUseId: …01` |
| Claude | Subagent | `tool_use` `…04`, `parent_tool_use_id: …02`, the `Agent` call | 2.146 s | 2.149 s | `claudecode/toolUseId: …04` |
| Copilot | main agent | `tool.execution_start` `…01`, no `agentId` | 2.588 s | 2.590 s | `com.github.copilot/toolCallId: …01` |
| Copilot | Subagent | `tool.execution_start` `…03`, `agentId: f6edd994-…` | 2.720 s | 2.723 s | `com.github.copilot/toolCallId: …03` |

Copilot's key is new since 1.0.88. Its SDK documents it, beside the
`preMcpToolCall` hook, as a stable contract: the `toolCallId` of the call's
`tool.execution_start`, added whatever a hook does, and not sent by a runtime
from before it. Claude's is undocumented still, and unchanged since 2.1.283. In
both, the stream named the call before the endpoint had it, by 2 to 8 ms.

**Decision, which replaces those above for Claude and Copilot.** A call is
matched to the Agent that made it by that id (ADR-0035), so a native Claude or
Copilot Subagent is held to what any Subagent is, a Sidekick's included (#544).
`tools/list` still names no one and lists what the token's Session is offered; a
call of a Tool that is not the Subagent's is refused, as a native Codex
Subagent's is. A call may come before its stream has shown even that a native
Subagent began, so one that names a tool use is the token's Session's only once
the stream has shown that tool use as the main agent's. Fallbacks:

- A tool use the stream does not show within two seconds: what a native Subagent
  may have, whether or not one is known to be at work. Shaman logs a warning
  naming the tool use.
- A harness that names no tool use, or names one of the main agent's whose call
  came before: the same while a native Subagent is at work, and otherwise the
  token's Session, at once.

A `threadId` in either's call is passed over: neither sends one.

**Restarts and resumes.** What tells of calls is held with the Session's
connection, so it outlasts a Claude process replaced within it; a Server started
again mints a new token and reads a new stream. A resumed conversation goes on
with new tool uses, which the new stream shows: Claude closes one cut off as
interrupted, and Shaman never asks Copilot to continue pending work
(`continue_pending_work`). The one way found for an old id to be called is a
hook of the user's own deferring Claude's call until a resume. Within one
connection that tool use was told of already, and is taken as usual. After the
Server restarted nothing has shown it, so it has the first fallback, and the
Agent is told to call again, which makes a new tool use. Read from Claude Code
2.1.331's program and the Copilot SDK 2.0.1, not captured.

### Checking it again

A Server logs a warning, once for each harness, that it "names no tool use in
what it asks of the Broker" where a call came under neither key, and one for
every call it "did not say in time who made". Do this when either is seen,
and when either harness is taken up in a new major version:

1. Have the harness make the calls above against an endpoint that records them.
   `SHAMAN_BROKER_CAPTURE=1 cargo run --example broker_harness_capture -- claude
   attribution` (and `copilot attribution`) does so signed in, asking a Model.
   To do it with neither, point the harness at a loopback server that answers its
   Model's API with the two tool uses: `ANTHROPIC_BASE_URL` with any
   `ANTHROPIC_API_KEY` and `ENABLE_TOOL_SEARCH=false` for Claude;
   `COPILOT_OFFLINE=true`, `COPILOT_PROVIDER_BASE_URL` and `COPILOT_MODEL` for
   Copilot. Give it an empty `HOME`.
2. Read each `tools/call`'s `params._meta` for a value that equals the id the
   stream gave the same tool use: `tool_use.id` for Claude, `toolCallId` of
   `tool.execution_start` for Copilot. It must differ between the main agent's
   call and the Subagent's.
3. Read whether the stream still says whose each is: `parent_tool_use_id` beside
   Claude's, `agentId` in the envelope of Copilot's.
4. Where the key is only named otherwise, add it to `TOOL_USE_KEYS` in
   `src/broker/mcp.rs`. Where no key is sent at all, nothing need be done: the
   second fallback above is what then holds. Where a key is sent but the stream
   names its tool uses or the Broker's Tools otherwise, correct what reads the
   stream (`broker_calls_in` in `src/provider/claude/projection.rs`,
   `broker_call_started` in `src/provider/copilot/projection.rs`): until then
   the main agent's own calls have only what a native Subagent may.

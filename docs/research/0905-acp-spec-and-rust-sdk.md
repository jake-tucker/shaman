# What the ACP specification and Rust `agent-client-protocol` crate provide and omit

Research for [#905](https://github.com/jake-tucker/shaman/issues/905), part of map [#904](https://github.com/jake-tucker/shaman/issues/904).

## Sources and method

- **ACP specification and schema repository:** [`agentclientprotocol/agent-client-protocol`](https://github.com/agentclientprotocol/agent-client-protocol) at `927e31867b31b1e3c961c7edee7e3680b90be718` (branch `main`, 2026-11-26 14:01 UTC). Paths prefixed `spec:` refer to files in that repository at that commit (`docs/protocol/v1/*`, `docs/protocol/v2/*`, `docs/rfds/*`, `schema/v1/*`, `schema/v2/*`, `agent-client-protocol-schema/src/*`).
- **ACP Rust SDK repository:** [`agentclientprotocol/rust-sdk`](https://github.com/agentclientprotocol/rust-sdk) at `4656755a625c6747ecde84b3358a0a9e8af9f9b0` (tag `v5.6.1`, 2026-11-25 12:56 UTC). Paths prefixed `sdk:` refer to files in that repository at that commit.
- **crates.io metadata:** Queried via `https://crates.io/api/v1/crates/agent-client-protocol` and `https://crates.io/api/v1/crates/agent-client-protocol-schema` on 2026-11-30.
- **Method:** Direct inspection of the spec Markdown/MDX guides, RFDs, machine-generated `meta.json` / `meta.unstable.json`, Rust schema source, SDK source, Cargo manifests, CI workflows, and crates.io version records. Nothing in the ACP repos was compiled or executed against live agents (agent runtime behavior is covered separately by #906). Inferences and unverified items are listed at the end.

---

## Risks, Shaman domain mismatches, and spec ambiguities

Ordered heaviest first for downstream design tickets (#909, #911, #912, #913).

1. **No pre-session model catalog or option discovery in stable ACP v1 — and no pricing, limits, advisories, or actual-model reporting.**
   - In stable ACP v1, `configOptions` (and deprecated `modes`) are returned only *after* a session is created or restored (`session/new`, `session/load`, `session/resume`; `spec:docs/protocol/v1/session-config-options.mdx:17`, `spec:docs/rfds/session-options.mdx:23`). There is no stable pre-session query.
   - Pre-session discovery (`session/options` plus initial `configOptions` on `session/new`/`load`/`resume`) is **unstable** (`unstable_session_options`, capability `sessionCapabilities.options`, drafted 2026-11-03; `spec:docs/rfds/session-options.mdx:166,286`). Even when implemented, the RFD allows an agent to spawn its underlying runtime on every call and warns clients not to poll it (`spec:docs/rfds/session-options.mdx:117,249-251`).
   - Legacy `models` / `session/set_model` (`unstable_session_model`) was **removed** from `agent-client-protocol-schema` after `0.13.4` (2026-05-27), before `1.0.0` (crates.io metadata; `spec:agent-client-protocol-schema/src/v1/agent.rs`). Current schema crates have no types for older agents that still speak it.
   - `SessionConfigSelectOption` carries only `{ value, name, description?, _meta? }` (`spec:docs/protocol/v1/session-config-options.mdx:132-145`). ACP has **no** fields for token prices, relative cost, model advisories, routing tiers, or pre-turn context window limits (`usage_update.size` arrives only after a session is active).
   - ACP has **no** actual-model, model-call, route, or reroute reporting (`CONTEXT.md`: Actual Model, Model Share, Route, Reroute). A `config_option_update` can report an agent-side model fallback (`spec:docs/protocol/v1/session-config-options.mdx:470`), which updates the session selection rather than attributing individual model calls.

2. **`cwd` is immutable after session setup — direct mismatch with Shaman's move.**
   - `spec:docs/protocol/v1/session-list.mdx:214`: "`cwd` is immutable after session setup, and ACP does not currently define mid-session mutation for `additionalDirectories`."
   - `spec:docs/protocol/v1/session-setup.mdx:360` (and v2 `spec:docs/protocol/v2/session-setup.mdx:515`): on `session/load` and `session/resume`, `additionalDirectories` may change only "as long as the request `cwd` matches the session's `cwd`".
   - Neither v1 nor v2 defines a method to change a session's `cwd`. Moving a Shaman session's execution directory (ADR-0059) cannot keep the same ACP session with a new `cwd` under the spec.

3. **No mid-turn steering or concurrent prompts in v1, and no completion signal for v1 parent continuations.**
   - In ACP v1, `session/prompt` stays pending for the whole turn and ends with `{ stopReason }` (`spec:docs/protocol/v1/prompt-turn.mdx:537-547`). There is no steering RPC, and v1 is silent on overlapping `session/prompt` calls on the same session; the v2 migration guide confirms that many v1 agents reject prompts while work is active (`spec:docs/protocol/v2/migration.mdx:365`).
   - In v1 subagent mode (`clientCapabilities.subagents: {}`), a child session may keep running after the parent's `session/prompt` finishes, and when it reports back the parent may resume work with no pending `session/prompt` (a Shaman continuation). However, `spec:docs/protocol/v1/subagents.mdx:408-412` explicitly notes that **no signal reports when that parent continuation ends**, and `session/cancel` on the parent receives **no confirmation response**. Only v2's `state_update` closes this gap (`spec:docs/protocol/v2/migration.mdx:331-342,415-425`).

4. **Metering, compaction, and prompt-cache gaps — plus a primary-source contradiction in `Usage`.**
   - Stable `usage_update` carries only `{ used, size, cost?: { amount, currency } }` (`spec:docs/protocol/v1/prompt-turn.mdx:510-533`). That gives **context fill** (`used`/`size`) and **cumulative whole-tree cost** (including exposed descendants; `spec:docs/protocol/v1/subagents.mdx:539-545`), **not** Shaman's five-part per-turn token usage. Moreover, `cost.currency` is an open string (`"USD"`, `"credits"`, etc.; `spec:docs/protocol/v1/prompt-turn.mdx:531`), whereas Shaman records USD.
   - Five-part token usage (`PromptResponse.usage`: `totalTokens`, `inputTokens`, `outputTokens`, `thoughtTokens?`, `cachedReadTokens?`, `cachedWriteTokens?`) is **unstable** (`unstable_end_turn_token_usage`, explicitly "not ready for Preview"; `spec:docs/rfds/end-turn-token-usage.mdx:80`) and **contradicts itself across primary sources**: `PromptResponse.usage` (`spec:agent-client-protocol-schema/src/v1/agent.rs:4835`) and the RFD (`spec:docs/rfds/end-turn-token-usage.mdx:84`) say "for this turn", while the `Usage` struct fields (`spec:agent-client-protocol-schema/src/v1/agent.rs:4930-4935`) say "across session" / "across all turns", and the RFD lists per-turn vs cumulative as Open Question #1 (`spec:docs/rfds/end-turn-token-usage.mdx:97`).
   - **Compaction** (`compaction_update` and `compaction_summary_chunk`) is **stabilized** in v1 (gated by `clientCapabilities.session.compaction: {}`), but it is strictly **observational** (`spec:docs/protocol/v1/prompt-turn.mdx:358-506`). There is **no** client-initiated `session/compact` RPC, no way to pass compaction instructions, no prompt-cache lifetime/TTL signal (needed for scheduled compaction, ADR-0073), and no context-breakdown RPC.

5. **HTTP MCP pass-through (`mcpCapabilities.http`) is optional, has no per-server timeout, and `mcp/message` is unstable.**
   - ADR-0034 serves Shaman's Broker over loopback Streamable HTTP with a per-session `Authorization: Bearer <token>` header.
   - ACP v1 makes `stdio` the only mandatory MCP transport; `mcpCapabilities.http` is optional (default `false`), though new agents SHOULD support it (`spec:docs/protocol/v1/session-setup.mdx:459-461`). When supported, `McpServer::Http` accepts static `headers: [{ name, value }]` on `session/new`, `session/load`, and `session/resume` — directly matching ADR-0034's header seam (`spec:docs/protocol/v1/session-setup.mdx:510-557`).
   - Any agent that does not advertise `mcpCapabilities.http: true` cannot reach Shaman's HTTP Broker unless Shaman either degrades Broker-dependent features or introduces a stdio proxy (rejected for native providers in ADR-0034).
   - `McpServerHttp` has **no `timeout` field** (`spec:agent-client-protocol-schema/src/v1/agent.rs:4281-4299`), unlike Claude/Codex/Copilot per ADR-0034; long-running Broker tool calls rely on the agent's own MCP client timeout and SSE progress handling.
   - Native MCP-over-ACP (`type: "acp"`, `mcp/message`, `unstable_mcp_over_acp`) is unstable and targets MCP `2026-07-28` only (`spec:docs/rfds/mcp-over-acp.mdx:11`).

6. **Auth state is unqueryable in stable v1, creating friction with provider availability.**
   - Stable ACP v1 has no way to ask whether an agent is signed in before calling `session/new`, and `session/new` is not required to check credentials (some agents validate lazily on the first `session/prompt`; `spec:docs/rfds/get-auth-state.mdx:18-28,323`).
   - `auth/status` and `auth/status_update` (`agentCapabilities.auth.status`) are **unstable** (`unstable_auth_status`; `spec:docs/rfds/get-auth-state.mdx:83-102`).
   - Note method naming: v1 stable methods are **`authenticate`** and **`logout`**; **`auth/login`** and **`auth/logout`** exist only in **v2 Preview** (`spec:schema/v1/meta.json`, `spec:schema/v2/meta.json`, `spec:docs/protocol/v2/migration.mdx:41-42`).

7. **Approval posture and `allow_always`/`reject_always` collide with ADR-0026.**
   - ACP has no standardized approval-posture concept. Agents may expose a `category: "mode"` config option, a boolean toggle (e.g., `brave_mode`), deprecated `modes`, or nothing at all (`spec:docs/protocol/v1/session-config-options.mdx:27-44,197-205`).
   - In `session/request_permission`, `PermissionOptionKind` (`allow_once`, `allow_always`, `reject_once`, `reject_always`) is explicitly "only a UI hint", and **the agent owns the scope and persistence** of remembered decisions (`spec:docs/protocol/v1/tool-calls.mdx:237-241`). An agent may persist an `allow_always` or `reject_always` decision to its own config files, which conflicts with ADR-0026's rule against offering decisions that write persistent provider-side rules on the user's behalf.
   - Cancellation ownership flips between v1 and v2: in v1 the **client** MUST answer all pending `session/request_permission` requests with `outcome: "cancelled"` when it sends `session/cancel` (`spec:docs/protocol/v1/prompt-turn.mdx:648`); in v2 the **agent** cancels them via `$/cancel_request` (`spec:docs/protocol/v2/migration.mdx:1009,1037`).

8. **ACP v2 Preview is a breaking redesign running alongside v1, and the Rust SDK has high major-version churn and Linux-only CI.**
   - ACP v2 (`protocolVersion: 2`, Preview / not frozen) removes `session/load`, `session/set_mode`, `fs/*`, `terminal/*`, and SSE MCP, renames `authenticate`/`logout` to `auth/login`/`auth/logout`, and replaces blocking `session/prompt` turns with immediate acceptance (`{ messageId }`) plus `state_update` lifecycle notifications (`spec:docs/protocol/v2/migration.mdx:10-89`). The spec recommends supporting v1 and v2 side by side because v1 agents will remain common (`spec:docs/protocol/v2/migration.mdx:8,1056`).
   - **Myth busted on the Rust crate:** `agent-client-protocol` v5.6.1 does **NOT** require `!Send` or `tokio::task::LocalSet`. It was rewritten around `Send` futures/handlers and runtime-agnostic `futures::AsyncRead`/`AsyncWrite` (`sdk:src/agent-client-protocol/README.md:185`, `sdk:md/transport-architecture.md:317,336`).
   - **Real SDK hazards:**
     - **Churn:** `agent-client-protocol` shipped **four semver-major releases in five months** (`1.0.0` 2026-06-24, `2.0.0` 2026-07-23, `3.0.0` 2026-10-06, `5.0.0` 2026-11-02; `4.x` was skipped to unify versions with `agent-client-protocol-rmcp`; `sdk:md/migration-v5.md:6-9`). Because all SDK crates share one version number, a major bump to `axum` or `reqwest` in `agent-client-protocol-http` forces a major bump of `agent-client-protocol` (`sdk:md/versioning.md:15-17`). It also pins `agent-client-protocol-schema` with an exact `=` requirement (`=1.22.0`; `sdk:Cargo.toml:40`), which already lags `acp-spec` `main` (where `speed` stabilized on 2026-11-26).
     - **Second async reactor & Windows process tree:** Enabling the SDK's `process` feature (`AcpAgent`) pulls in `async-io` + `async-process` alongside Shaman's `tokio` runtime (`sdk:src/agent-client-protocol/Cargo.toml:47`), hardcodes non-injectable shutdown timeouts (`1s` stdin-EOF + `2s` SIGTERM; `sdk:src/agent-client-protocol/src/acp_agent.rs:24-47`), provides no `current_dir` setter (`sdk:src/agent-client-protocol/src/acp_agent.rs:80-86`), and on Windows calls `Child::kill()` without a Job Object (`sdk:src/agent-client-protocol/src/acp_agent.rs:366-375,677-685`), leaving wrapper-spawned (`npx.cmd`/`uvx`) descendants unkilled.
     - **Linux-only CI:** `sdk:.github/workflows/ci.yml` runs every job exclusively on `ubuntu-latest` (zero macOS or Windows CI coverage).
     - **Closed enums in v1 schema:** `v1::SessionUpdate`, `v1::StopReason`, `v1::ToolKind`, `v1::ToolCallStatus`, `v1::PermissionOptionKind`, and `v1::ContentBlock` have no unknown-variant catch-all in v1 (`spec:agent-client-protocol-schema/src/v1/client.rs:95-190`, `agent.rs:4894-4915`, `tool_call.rs:476-523`), so an unexpected wire discriminator fails deserialization of the enclosing enum.

9. **Skills have no v1 protocol surface.**
   - Stable ACP v1 has no skill discovery or invocation primitive; agents either omit skills (Gemini CLI, OpenCode per `spec:docs/rfds/agent-skills.mdx:33`) or smuggle them through `available_commands_update` with vendor-specific `_meta` or name prefixes (`$name`, `skill:name`; `spec:docs/rfds/agent-skills.mdx:25-33`).
   - Structured Agent Skills (`unstable_agent_skills`) is **v2-only and unstable**, and deliberately adds no way for a client to pass skill content inline (`spec:docs/rfds/agent-skills.mdx:11,17,320-322`).

---

## Area-by-area specification reference

Stability notation used below:
- **v1 stable** — in `spec:schema/v1/schema.json` and `spec:schema/v1/meta.json` (unconditional in `agent-client-protocol-schema` `1.22.0`).
- **v1 unstable** — gated behind `unstable_*` Cargo features in `spec:schema/v1/schema.unstable.json` and `spec:schema/v1/meta.unstable.json`.
- **v2 Preview** — in `spec:schema/v2/schema.json` (`unstable_protocol_v2`, not frozen).

### 1. Handshake, capabilities, authentication, and error codes

**Transport framing (stdio):** Newline-delimited (`\n`) UTF-8 JSON-RPC 2.0 messages over child `stdin`/`stdout`; messages MUST NOT contain embedded newlines; `stderr` is free-form UTF-8 logging; client shuts down by closing `stdin` (`spec:docs/protocol/v1/transports.mdx:6-39`). JSON-RPC batches are forbidden in v2 and unsupported by the Rust SDK (`spec:docs/protocol/v2/migration.mdx:32,966`, `sdk:md/transport-architecture.md:169-182`).

| Method / Field | Direction | Stability | Wire shape & rules | Source |
|---|---|---|---|---|
| `initialize` | Client -> Agent | v1 stable | Request: `{ protocolVersion: u16, clientCapabilities?, clientInfo?: { name, title?, version }, _meta? }`. Response: `{ protocolVersion: u16, agentCapabilities?, agentInfo?: { name, title?, version }, authMethods?: AuthMethod[], _meta? }`. `protocolVersion` is a single major integer (`1` for v1, `2` for v2). Client sends latest supported; agent echoes it if supported or returns its latest supported version; client SHOULD close if unsupported. | `spec:docs/protocol/v1/initialization.mdx:24-102,344-360` |
| `clientCapabilities` | Client -> Agent (in `initialize`) | v1 stable (except noted) | All optional (omitted = unsupported): `fs: { readTextFile?: bool, writeTextFile?: bool }`, `terminal?: bool`, `auth: { terminal?: bool }`, `elicitation?: { form?: {}, url?: {} }`, `plan?: {}`, `subagents?: {}`, `session?: { configOptions?: { boolean?: {} }, compaction?: {}, notices?: {} }`. **v1 unstable:** `session.promptSuggestions`, `session.cursors`. | `spec:docs/protocol/v1/initialization.mdx:117-247`, `spec:agent-client-protocol-schema/src/v1/client.rs:3946-4001` |
| `agentCapabilities` | Agent -> Client (in `initialize`) | v1 stable (except noted) | All optional (omitted = unsupported): `loadSession?: bool`, `promptCapabilities: { image?: bool, audio?: bool, embeddedContext?: bool }`, `mcpCapabilities: { http?: bool, sse?: bool }` (**v1 unstable:** `acp?: bool`), `auth: { logout?: {} }` (**v1 unstable:** `status?: {}`), `sessionCapabilities: { list?: {}, resume?: {}, close?: {}, delete?: {}, additionalDirectories?: {}, systemPrompt?: { mode?: { override?: {} } } }` (**v1 unstable:** `fork?: {}`, `archive?: {}`, `options?: {}`, `status?: {}`, `title?: {}`). **v1 unstable:** top-level `providers?: {}`. | `spec:docs/protocol/v1/initialization.mdx:249-340`, `spec:agent-client-protocol-schema/src/v1/agent.rs:5526-5838` |
| `authMethods` | Agent -> Client (in `initialize`) | v1 stable | Array of `AuthMethod` descriptors: (1) `agent` (default when `type` omitted): `{ id, name, description?, type?: "agent" }`; (2) `terminal` (ONLY if client sent `clientCapabilities.auth.terminal: true`): `{ id, name, description?, type: "terminal", args?: string[], env?: Record<string, string> }`. | `spec:docs/protocol/v1/authentication.mdx:78-128`, `spec:agent-client-protocol-schema/src/v1/agent.rs:1008-1036` |
| `authenticate` | Client -> Agent | v1 stable | `{ methodId: string }` -> `{}`. Only for `type: "agent"` methods; clients MUST NOT pass a `terminal` method. For `terminal` methods, client launches the configured agent binary interactively with appended `args`/`env`, checks exit status `0`, then reconnects and re-initializes. | `spec:docs/protocol/v1/authentication.mdx:134-188` |
| `logout` | Client -> Agent | v1 stable | `{}` -> `{}`. Gated by `agentCapabilities.auth.logout: {}`. Clients MUST NOT call if omitted/null. Effect on active sessions is unspecified (agent MAY terminate, keep running, or return `-32000`). | `spec:docs/protocol/v1/authentication.mdx:74-76,196-232` |
| `auth/login`, `auth/logout` | Client -> Agent | **v2 Preview** | Renamed from `authenticate` / `logout`. In v2, non-empty `authMethods` requires both methods (no logout capability marker); `AuthMethod` uses `methodId` + required `type`, and terminal `env` becomes `[{ name, value }]`. | `spec:docs/protocol/v2/migration.mdx:41-42,265-327` |
| `auth/status` + `auth/status_update` | Client -> Agent / Agent -> Client | **v1 unstable** (`unstable_auth_status`) | Gated by `agentCapabilities.auth.status: {}`. Pure query returning `{ state: "authenticated" \| "unauthenticated" \| "not_required" \| "unknown" \| string, accounts?: [{ label, description?, active?, name?, email?, organization? }] }`. MUST NOT fail with `-32000`. | `spec:docs/rfds/get-auth-state.mdx:126-205,303` |

**Standard ACP v1 JSON-RPC error codes** (`spec:docs/protocol/v1/error.mdx:24-63`, `spec:agent-client-protocol-schema/src/v1/error.rs:157-200`):

| Code | Constant | Meaning & ACP rules |
|---|---|---|
| `-32700` | `ParseError` | Invalid JSON. |
| `-32600` | `InvalidRequest` | Malformed request object, or any request other than `initialize` before initialization completes (SHOULD in v1, MUST in v2). |
| `-32601` | `MethodNotFound` | Unimplemented method or unadvertised capability-gated method (SHOULD in v1, MUST in v2). |
| `-32602` | `InvalidParams` | Malformed params, invalid cursor, unknown `configId`/`modeId`, unadvertised `systemPrompt` mode, unadvertised elicitation mode, or disallowed method targeting a child session. |
| `-32603` | `InternalError` | Unexpected internal failure. |
| `-32800` | `RequestCancelled` | Request cancelled via `$/cancel_request` or internal cancellation (borrowed from LSP range `-32899..-32800`). |
| `-32000` | `AuthRequired` | Request requires authentication first (`session/new` etc. MAY return this). |
| `-32002` | `ResourceNotFound` | Unknown/inactive session (SHOULD set `data: { sessionId }`), missing file in `fs/read_text_file`, or unknown terminal in `terminal/*`. |
| `-32022` | *(v2 only)* | `UnsupportedProtocolVersion` with `{ requested, supported }` data (`spec:docs/protocol/v2/migration.mdx:26`). |

Receivers MUST treat unrecognized codes as generic failures (`spec:docs/protocol/v1/error.mdx:37`).

---

### 2. Session lifecycle

Baseline methods every v1 agent MUST implement: `session/new`, `session/prompt`, `session/cancel`, `session/update` (`spec:docs/protocol/v1/initialization.mdx:310`). All other session methods are capability-gated in v1 (v2 makes `session/list`, `session/resume`, and `session/close` mandatory whenever `capabilities.session` is advertised; `spec:docs/protocol/v2/migration.mdx:204,816`).

| Method | Kind | Capability gate (v1) | Stability | Params & Result | Notes / Gaps |
|---|---|---|---|---|---|
| `session/new` | Request | Baseline (none) | v1 stable | Params: `{ cwd: AbsPath, mcpServers: McpServer[], additionalDirectories?: AbsPath[], systemPrompt?: { mode: "append"\|"override", content: [TextBlock] }, _meta? }` (+ unstable `configOptions?`). Result: `{ sessionId, modes?, configOptions?, _meta? }`. | `mcpServers` is **required** (even `[]`) in v1 (`spec:docs/protocol/v2/migration.mdx:810`). `cwd` MUST be absolute and MUST be used regardless of subprocess `cwd` (`spec:docs/protocol/v1/session-setup.mdx:440-441`). |
| `session/load` | Request | `agentCapabilities.loadSession == true` | v1 stable (**removed in v2**) | Params: `{ sessionId, cwd, mcpServers, additionalDirectories?, systemPrompt?, _meta? }` (+ unstable `configOptions?`). Result: `{ modes?, configOptions?, _meta? }`. | Replays full conversation as `session/update` notifications *before* returning the response (`spec:docs/protocol/v1/session-setup.mdx:136,191`). No explicit replay-end marker in v1 besides the response itself (v2 adds `replay_complete`). |
| `session/resume` | Request | `agentCapabilities.sessionCapabilities.resume: {}` | v1 stable (baseline in v2) | Same params/result as `session/load` (in v2 gains optional `replayFrom: { type: "start" }`). | Restores session context and reconnects `mcpServers` **without** replaying history (`spec:docs/protocol/v1/session-setup.mdx:258`). |
| `session/list` | Request | `agentCapabilities.sessionCapabilities.list: {}` | v1 stable (baseline in v2) | Params: `{ cwd?: AbsPath, cursor?: string, _meta? }`. Result: `{ sessions: [{ sessionId, cwd, additionalDirectories?, title?, updatedAt?, _meta? }], nextCursor? }`. | Cursor-based pagination; opaque cursors; does NOT return child/subagent sessions (`spec:docs/protocol/v1/session-list.mdx:168-176`, `subagents.mdx:435`). |
| `session/close` | Request | `agentCapabilities.sessionCapabilities.close: {}` | v1 stable (baseline in v2) | Params: `{ sessionId, _meta? }`. Result: `{}`. | Cancels ongoing work (including all descendant subagents) and frees active resources. Idempotent; clients SHOULD treat `-32002` as success (`spec:docs/protocol/v1/session-setup.mdx:314-329`, `subagents.mdx:480`). |
| `session/delete` | Request | `agentCapabilities.sessionCapabilities.delete: {}` | v1 stable (optional in v2) | Params: `{ sessionId, _meta? }`. Result: `{}`. | Removes session from `session/list`. Idempotent (`-32002` treated as success). Soft vs hard delete, deleting an active session, and later `session/load` are all **implementation-defined** in v1 (`spec:docs/protocol/v1/session-delete.mdx:83-90`; v2 defines cancelling active work and failing later resumes with `-32002`). |
| `session/cancel` | Notification | Baseline (none) | v1 stable | Params: `{ sessionId, _meta? }`. No response. | Stops active prompt turn; agent MUST finish pending updates and answer `session/prompt` with `stopReason: "cancelled"` (`spec:docs/protocol/v1/prompt-turn.mdx:634-665`). For a child session, permitted ONLY while `subagent_update.capabilities.cancel` is `{}` (`spec:docs/protocol/v1/subagents.mdx:428,440`). |
| `$/cancel_request` | Notification | Optional (no capability) | v1 stable | Params: `{ requestId }`. No response. | Generic JSON-RPC request cancellation; optional for implementations; receiver answers original request with either a domain cancelled result or `-32800` (`spec:docs/protocol/v1/cancellation.mdx:10-25`). |
| `session/fork`, `session/archive`/`unarchive`, `session/status`, `session/options`, `session/set_title` | Requests | `sessionCapabilities.{fork,archive,status,options,title}` | **v1 unstable** | Feature-gated (`unstable_session_*`). | Not part of stable v1; see `spec:schema/v1/meta.unstable.json`. |

**`cwd` across `session/load` and `session/resume`:**
- `cwd` is **immutable** after session creation (`spec:docs/protocol/v1/session-list.mdx:214`).
- `additionalDirectories` (gated by `sessionCapabilities.additionalDirectories: {}`) *can* be changed on `session/load` and `session/resume` (the client MUST resend the full intended list every time), **only** "as long as the request `cwd` matches the session's `cwd`" (`spec:docs/protocol/v1/session-setup.mdx:360`).
- **Ambiguity:** `spec:docs/protocol/v1/session-setup.mdx` does not specify what error code an agent should return if a client passes a mismatched `cwd` on `session/load` or `session/resume`, though `-32602` is standard for invalid params.
- **Note on `systemPrompt` (`sessionCapabilities.systemPrompt`):** Stabilized in v1! Supports `mode: "append"` (base capability `{}`) and optional `mode: "override"` (`{ mode: { override: {} } }`), text content blocks only, non-empty `content` required (`spec:docs/protocol/v1/session-setup.mdx:364-422`). Useful for Shaman's Sidekick/Errands/Move notes when advertised.

---

### 3. Prompting and streaming

#### `session/prompt` content blocks
Request: `{ sessionId, prompt: ContentBlock[], _meta? }`. Response (v1): `{ stopReason: StopReason, usage?: Usage [unstable], _meta? }` (`spec:agent-client-protocol-schema/src/v1/agent.rs:4766-4851`).

| Block `type` | Capability gate | Required fields | Optional fields | Source |
|---|---|---|---|---|
| `text` | Baseline (**MUST**) | `text: string` | `annotations?`, `_meta?` | `spec:docs/protocol/v1/content.mdx:20-40` |
| `resource_link` | Baseline (**MUST**) | `uri: string`, `name: string` | `mimeType?`, `title?`, `description?`, `size?`, `annotations?`, `_meta?` | `spec:docs/protocol/v1/content.mdx:166-209` |
| `image` | `promptCapabilities.image` | `data: base64 string`, `mimeType: string` | `uri?`, `annotations?`, `_meta?` | `spec:docs/protocol/v1/content.mdx:42-74` |
| `audio` | `promptCapabilities.audio` | `data: base64 string`, `mimeType: string` | `annotations?`, `_meta?` | `spec:docs/protocol/v1/content.mdx:75-103` |
| `resource` | `promptCapabilities.embeddedContext` | `resource: { uri, text, mimeType? } \| { uri, blob: base64, mimeType? }` | `annotations?`, `_meta?` | `spec:docs/protocol/v1/content.mdx:104-165` |

Clients MUST restrict prompt blocks to advertised `promptCapabilities` (`spec:docs/protocol/v1/prompt-turn.mdx:198`). Text blocks may contain Markdown; `ContentBlock` is a superset of MCP 2025-06-18 `ContentBlock` (`spec:docs/protocol/v1/content.mdx:18-22`).

#### `session/update` notification variants (complete v1 inventory)
Envelope: `{ sessionId: SessionId, update: SessionUpdate, _meta? }` (`spec:docs/protocol/v1/prompt-turn.mdx:10-36`, `spec:agent-client-protocol-schema/src/v1/client.rs:95-190`).

| `sessionUpdate` tag | Stability | Client capability gate (v1) | Key payload fields & semantics |
|---|---|---|---|
| `user_message_chunk` | v1 stable | None | `{ content: ContentBlock, messageId?: string, _meta? }`. Used primarily during `session/load` replay; `messageId` is optional in v1 (required in v2). |
| `agent_message_chunk` | v1 stable | None | `{ content: ContentBlock, messageId?: string, _meta? }`. Appends to message; changed `messageId` starts a new message (`spec:docs/protocol/v1/prompt-turn.mdx:275`). |
| `agent_thought_chunk` | v1 stable | None | `{ content: ContentBlock, messageId?: string, _meta? }`. Agent reasoning stream. |
| `tool_call` | v1 stable (**removed in v2**) | None | `{ toolCallId, title, name?, kind?: ToolKind, status?: ToolCallStatus, content?: ToolCallContent[], locations?: [{ path, line? }], rawInput?, rawOutput?, _meta? }`. `ToolKind`: `read\|edit\|delete\|move\|search\|execute\|think\|fetch\|switch_mode\|other` (default `other`). `ToolCallStatus`: `pending\|in_progress\|completed\|failed` (default `pending`). `ToolCallContent`: `content` (`ContentBlock`), `diff` (`{ path, oldText?, newText }`), `terminal` (`{ terminalId }`), `session` (`{ sessionId }`, requires `subagents` cap). |
| `tool_call_update` | v1 stable | None | `{ toolCallId, title?, name?, kind?, status?, content?, locations?, rawInput?, rawOutput?, _meta? }`. Partial update; `content` and `locations` replace whole arrays; omission and `null` both leave prior value unchanged (`spec:docs/protocol/v1/tool-calls.mdx:96-134,361`). |
| `plan` | v1 stable (**removed in v2**) | None | `{ entries: [{ content, priority: high\|medium\|low, status: pending\|in_progress\|completed }] }`. Full-list replacement. |
| `plan_update` | v1 stable | `clientCapabilities.plan: {}` | `{ plan: { type: "items", planId, entries } \| { type: "markdown", planId, content, path? } }`. Replaces whole plan for `planId` (`spec:docs/protocol/v1/agent-plan.mdx:51-114`). |
| `plan_removed` | v1 stable | `clientCapabilities.plan: {}` | `{ planId }`. Removes plan; ignore unknown `planId` (`spec:docs/protocol/v1/agent-plan.mdx:115-131`). |
| `available_commands_update` | v1 stable | None | `{ availableCommands: [{ name, description, input?: { hint } }] }`. Full-list replacement; invoked as `/name ...` text in `session/prompt` (`spec:docs/protocol/v1/slash-commands.mdx:10-96`). |
| `current_mode_update` | v1 stable (deprecated; **removed in v2**) | None | `{ currentModeId }`. Legacy mode change (`spec:docs/protocol/v1/session-modes.mdx:106-122`). |
| `config_option_update` | v1 stable | None | `{ configOptions: SessionConfigOption[] }`. Complete replacement of all config options (`spec:docs/protocol/v1/session-config-options.mdx:392-472`). |
| `session_info_update` | v1 stable | None | `{ title?: string\|null, updatedAt?: string\|null, _meta? }`. Partial patch (`null` clears; omitted unchanged; `spec:docs/protocol/v1/session-list.mdx:177-218`). |
| `usage_update` | v1 stable | None | `{ used: u64, size: u64, cost?: { amount: f64, currency: string }, _meta? }`. `used`/`size` = current session context window fill (NOT summed across subagents); `cost` = cumulative whole-tree cost including descendants (`spec:docs/protocol/v1/prompt-turn.mdx:508-534`, `subagents.mdx:535-545`). |
| `notice` | v1 stable | `clientCapabilities.session.notices: {}` | `{ severity: "info"\|"warning"\|"error"\|string, title, description?, _meta? }`. Live-only, no ID, not replayed, MUST NOT carry protocol-critical state (`spec:docs/protocol/v1/prompt-turn.mdx:296-356`). |
| `compaction_update` | v1 stable | `clientCapabilities.session.compaction: {}` | `{ compactionId, status: "in_progress"\|"completed"\|"failed"\|"cancelled"\|string, summary?: ContentBlock[]\|null, error?: string\|null, _meta? }`. ID-addressed entity; patch semantics (`null` or `[]` clears `summary`); MUST end in terminal status; replayed on `session/load` (`spec:docs/protocol/v1/prompt-turn.mdx:358-506`). |
| `compaction_summary_chunk` | v1 stable | `clientCapabilities.session.compaction: {}` | `{ compactionId, content: ContentBlock, _meta? }`. Appends block to summary for `compactionId`. |
| `subagent_update` | v1 stable | `clientCapabilities.subagents: {}` | Sent on **parent** `sessionId`; `{ sessionId: childId, title?, description?, capabilities?: { cancel?: {} }, state?: { state: running\|requires_action\|idle\|unknown, stopReason?, error? }, cwd?, additionalDirectories?, _meta? }`. First update announces child (MUST precede any child update/request); later updates patch (`spec:docs/protocol/v1/subagents.mdx:63-146,330-402`). |
| `session_message` | v1 stable | `clientCapabilities.subagents: {}` | `{ messageId, senderSessionId?, recipientSessionId?, senderMessageId?, recipientMessageId?, content?: ContentBlock[]\|null, _meta? }`. Inter-session messages (e.g. parent->child delegation instead of `user_message_chunk`; `spec:docs/protocol/v1/prompt-turn.mdx:40-116`, `subagents.mdx:274-313`). |
| `session_message_chunk` | v1 stable | `clientCapabilities.subagents: {}` | `{ messageId, content: ContentBlock, _meta? }`. Appends to `session_message`. |
| `prompt_suggestions_update` | **v1 unstable** | `clientCapabilities.session.promptSuggestions` | Behind `unstable_prompt_suggestions` (`spec:agent-client-protocol-schema/src/v1/client.rs:155`). |
| `cursor_update` | **v1 unstable** | `clientCapabilities.session.cursors` | Behind `unstable_session_cursors` (`spec:agent-client-protocol-schema/src/v1/client.rs:165`). |

**Stop reasons (v1 stable):** Closed enum `end_turn | max_tokens | max_turn_requests | refusal | cancelled` (`spec:docs/protocol/v1/prompt-turn.mdx:612-631`, `spec:agent-client-protocol-schema/src/v1/agent.rs:4896-4915`). Note: in `subagent_update.state` (and v2 `state_update`), `stopReason` is open and adds `"error"` accompanied by a JSON-RPC `error` object (`spec:docs/protocol/v1/subagents.mdx:363,380-402`).

**Mid-turn steering & concurrent prompts:**
- **v1:** Does **not** exist. `session/prompt` blocks until turn end; no steer RPC exists; concurrent prompts on the same session are unspecified and rejected by many v1 agents (`spec:docs/protocol/v2/migration.mdx:365`).
- **v2 Preview:** `session/prompt` returns `{ messageId }` upon insertion and MAY be sent while foreground work is running; agents MUST NOT reject a prompt solely because work is active (they insert immediately or hold and insert in order; `spec:docs/protocol/v2/migration.mdx:355-366`).

---

### 4. Configuration and models

| Mechanism | Stability | Wire shape & rules | Source |
|---|---|---|---|
| `configOptions` + `session/set_config_option` + `config_option_update` | v1 stable (`boolean` requires `clientCapabilities.session.configOptions.boolean: {}`) | Each `SessionConfigOption`: `{ id, name, description?, category?, type: "select"\|"boolean", currentValue: string\|bool, options?: SessionConfigSelectOption[] \| SessionConfigSelectGroup[] }` (groups: `{ group, name, options }`, cannot mix flat & grouped). **Set request:** `{ sessionId, configId, value }` (for `select`, `type` optional/defaults to `"id"`; for `boolean`, MUST send `type: "boolean"` with bool `value`). **Set response:** full updated `{ configOptions }` array (to capture dependent changes, e.g., changing model changes reasoning options). Changeable whether idle or generating. | `spec:docs/protocol/v1/session-config-options.mdx:15-391`, `spec:agent-client-protocol-schema/src/v1/agent.rs:3855-4165` |
| Option `category` values | v1 stable (`speed` stabilized 2026-11-26 in `acp-spec` `96d752a`, still behind `unstable_speed_config_category` in `agent-client-protocol` 5.6.1) | Open enum: `mode`, `model`, `model_config` (e.g. context size), `speed`, `thought_level`, plus `_`-prefixed custom categories. Categories are **UX hints only** and MUST NOT be required for correctness; ties resolved by array order. | `spec:docs/protocol/v1/session-config-options.mdx:211-255` |
| `modes` + `session/set_mode` + `current_mode_update` | v1 stable (**deprecated**, removed in v2) | `modes: { currentModeId, availableModes: [{ id, name, description? }] }`; set via `{ sessionId, modeId } -> {}`. If an agent sends both `configOptions` and `modes`, clients supporting `configOptions` SHOULD use `configOptions` exclusively and ignore `modes`. | `spec:docs/protocol/v1/session-modes.mdx:6-123`, `session-config-options.mdx:473-485` |
| Legacy `models` / `session/set_model` | **Removed** from schema before `1.0.0` | Existed behind `unstable_session_model` through `agent-client-protocol-schema` `0.13.4` (2026-05-27); absent in `1.0.0..1.22.0` (crates.io API). Superseded by `configOptions` with `category: "model"`. | crates.io metadata; `spec:agent-client-protocol-schema/src/v1/agent.rs` |
| `session/options` + initial `configOptions` on setup | **v1 unstable** (`unstable_session_options`) | Gated by `sessionCapabilities.options: {}`. Request: `{ cwd, additionalDirectories?, sessionId? }` -> `{ configOptions?, modes? }` (v2 also returns advisory `availableCommands`). MUST NOT create/resume a session, emit `session/update`, or add to `session/list`. Setup requests (`session/new`/`load`/`resume`/`fork`) gain optional `configOptions: [{ configId, type?, value }]` applied in list order; unknown/stale values MUST be ignored (response returns effective values). | `spec:docs/rfds/session-options.mdx:38-181` |

**Pre-session discoverability summary:** In stable ACP v1, **nothing** about models, model options, or modes is discoverable before `session/new`. Only agents implementing the unstable `session/options` RFD expose pre-session options without creating a throwaway session.

---

### 5. Permissions and elicitation

#### `session/request_permission` (Client method, v1 stable baseline)
- **Request:** `{ sessionId, toolCall: ToolCallUpdate, options: PermissionOption[], _meta? }` (`spec:docs/protocol/v1/tool-calls.mdx:137-177`).
- **`PermissionOption`:** `{ optionId: string, name: string, kind: PermissionOptionKind, _meta? }` where `PermissionOptionKind` is `allow_once | allow_always | reject_once | reject_always` (`spec:docs/protocol/v1/tool-calls.mdx:215-241`, `spec:agent-client-protocol-schema/src/v1/client.rs:2970-2979`).
- **Response:** `{ outcome: { outcome: "selected", optionId } | { outcome: "cancelled" }, _meta? }` (`spec:docs/protocol/v1/tool-calls.mdx:178-213`).
- **Auto-approval:** Clients MAY auto-allow or auto-reject according to user settings, and SHOULD match by option `kind` (never by `title` or option `name` alone; `spec:docs/protocol/v1/tool-calls.mdx:193,247`).
- **Remembered decisions:** Owned by the agent (`allow_always` / `reject_always` scope and duration are agent-defined; `name` describes scope; `spec:docs/protocol/v1/tool-calls.mdx:237-241,250`).
- **Cancellation:** When the client sends `session/cancel` in v1, it **MUST** immediately answer all pending `session/request_permission` requests for that session with `{ outcome: "cancelled" }` (`spec:docs/protocol/v1/prompt-turn.mdx:648`, `subagents.mdx:471`). (Note: v1 `session/cancel` on a parent does NOT cancel a still-running descendant's pending permission requests until that descendant reports `idle` with `stopReason: "cancelled"`; `spec:docs/protocol/v1/subagents.mdx:472`.)
- **Interaction with modes / config options:** Modes or `configOptions` (e.g., `category: "mode"` or boolean `brave_mode`) can suppress or trigger agent permission requests, and an agent's `switch_mode` tool (e.g. exiting plan mode) typically calls `session/request_permission` with `toolCall.kind: "switch_mode"` and options that switch mode on approval (`spec:docs/protocol/v1/session-modes.mdx:124-174`). Security guidance states agents SHOULD NOT switch to a less-supervised mode/config without user action (`spec:docs/protocol/v1/tool-calls.mdx:251`), and permission requests are advisory—the agent enforces its own execution (`spec:docs/protocol/v1/security.mdx:12`).

#### `elicitation/create` & `elicitation/complete` (Client method + notification, v1 stable, optional)
- Gated by `clientCapabilities.elicitation: { form?: {}, url?: {} }` (omitted/null or `{}` advertises **no** modes — intentionally stricter than MCP; `spec:docs/protocol/v1/elicitation.mdx:26-52`).
- **Form mode:** flat JSON Schema object for non-sensitive structured user input (MUST NOT request secrets/credentials). **URL mode:** out-of-band browser URL with `elicitationId` and optional `elicitation/complete` notification (`spec:docs/protocol/v1/elicitation.mdx:73-168`).
- Response: `{ action: "accept" | "decline" | "cancel", content? }`. Agents MUST NOT request unadvertised modes (client returns `-32602` in v1).

---

### 6. Client capabilities (`fs/*` and `terminal/*`)

All client filesystem and terminal methods are **optional** in ACP v1 and **removed entirely in ACP v2 Preview** (`spec:docs/protocol/v1/initialization.mdx:107-109`, `spec:docs/protocol/v2/migration.mdx:858-868`).

| Capability flag (v1) | Client methods enabled | Wire summary | Source |
|---|---|---|---|
| `clientCapabilities.fs.readTextFile: true` | `fs/read_text_file` | `{ sessionId, path: AbsPath, line?: u32 (1-based), limit?: u32 }` -> `{ content: string }`. Return `-32002` if file missing. | `spec:docs/protocol/v1/file-system.mdx:31-76`, `error.mdx:59` |
| `clientCapabilities.fs.writeTextFile: true` | `fs/write_text_file` | `{ sessionId, path: AbsPath, content: string }` -> `{}`. Client MUST create the file if it doesn't exist. | `spec:docs/protocol/v1/file-system.mdx:78-119` |
| `clientCapabilities.terminal: true` | `terminal/create`, `terminal/output`, `terminal/wait_for_exit`, `terminal/kill`, `terminal/release` | `create`: `{ sessionId, command, args?, env?: [{ name, value }], cwd?: AbsPath, outputByteLimit? }` -> `{ terminalId }` (returns immediately; byte-limit truncates from start at UTF-8 char boundary). `output` -> `{ output, truncated, exitStatus?: { exitCode?, signal? } }`. `wait_for_exit` -> `{ exitCode?, signal? }`. `kill` -> `{}` (terminal stays valid for `output`/`wait_for_exit`). `release` -> `{}` (kills if running, invalidates ID; embedded tool calls SHOULD keep showing output). Return `-32002` for unknown terminal. | `spec:docs/protocol/v1/terminals.mdx:28-283`, `error.mdx:59` |

**What happens when a client declines `fs/*` and `terminal/*`:**
- Normative v1 rule: if `readTextFile`, `writeTextFile`, or `terminal` is `false` or omitted, the agent **MUST NOT** attempt to call the corresponding methods (`spec:docs/protocol/v1/file-system.mdx:29`, `terminals.mdx:26`), and "Clients and Agents **SHOULD** support all possible combinations of their peer's capabilities" (`spec:docs/protocol/v1/initialization.mdx:107`).
- **What the v1 spec omits:** Neither `file-system.mdx` nor `terminals.mdx` explicitly dictates an agent-side fallback mechanism when a client declines them (no "agents MUST fall back to local fs/shell" sentence). However, the v2 migration guide states directly why v2 removed them: *"In practice these methods were inconsistently implemented outside of a few IDEs, and Agents already needed their own file and execution handling for Clients that didn't offer it"* (`spec:docs/protocol/v2/migration.mdx:865`).
- **Security implication for Shaman (#909):** If a client *does* advertise `fs/*` or `terminal/*`, the client executes those operations itself and is responsible for enforcing workspace root-set checks, sensitive-file prompts, and command/env approval policies (`spec:docs/protocol/v1/file-system.mdx:121-126`, `terminals.mdx:284-289`, `security.mdx:12`). Declining both lets local CLI agents use their own file/shell tooling and sandboxes — and aligns cleanly with ACP v2, which drops both APIs.

---

### 7. MCP pass-through (`mcpServers`)

Passed on `session/new`, `session/load`, and `session/resume` (required array in v1, optional in v2; on `session/load`/`resume` it is the complete active set — prior servers are not restored implicitly; `spec:docs/protocol/v1/session-setup.mdx:455-641`, `spec:docs/protocol/v2/migration.mdx:878-879`).

| Transport | Capability gate (v1) | Stability | Exact v1 wire shape | Notes |
|---|---|---|---|---|
| `stdio` | Baseline (**all agents MUST support**) | v1 stable (explicit `session.mcp.stdio` + required `type: "stdio"` in v2) | `{ name: string, command: AbsPath, args: string[], env: [{ name, value }], _meta? }` (no `type` field in v1; `agent-client-protocol-schema` deserializes omitted `type` or `"stdio"`) | `args` and `env` are required (even `[]`) in v1 (`spec:docs/protocol/v2/migration.mdx:879`). |
| `http` | `agentCapabilities.mcpCapabilities.http == true` | v1 stable (v2: `session.mcp.http: {}`) | `{ type: "http", name: string, url: string, headers: [{ name, value }], _meta? }` | Static HTTP headers (`Authorization: Bearer ...`) are first-class and required (even `[]`) in v1! Agents SHOULD send `headers` only to the configured origin and MUST/SHOULD NOT log, persist, or leak `headers`/`env` in updates, errors, or model context (`spec:docs/protocol/v1/session-setup.mdx:635-641`). **No `timeout` field.** |
| `sse` | `agentCapabilities.mcpCapabilities.sse == true` | v1 stable (**deprecated**, removed in v2) | `{ type: "sse", name: string, url: string, headers: [{ name, value }], _meta? }` | Deprecated by MCP spec (`spec:docs/protocol/v1/session-setup.mdx:563`). |
| `acp` (MCP-over-ACP) | `agentCapabilities.mcpCapabilities.acp == true` | **v1 unstable** (`unstable_mcp_over_acp`) | `{ type: "acp", name: string, serverId: string, _meta? }` + bidirectional `mcp/message` RPCs with optional `sessionId`/`toolCallId` attribution | Targets **MCP 2026-07-28 only** (stateless, no MCP `initialize` handshake; `spec:docs/rfds/mcp-over-acp.mdx:11,46-57,224-258`). |

---

### 8. The `agent-client-protocol` Rust crate vs thin custom JSON-RPC client

#### Exact crate facts (verified 2026-11-30 from crates.io & `sdk:` / `spec:`)

| Attribute | `agent-client-protocol` | `agent-client-protocol-schema` |
|---|---|---|
| **Latest version** | `5.6.1` (published 2026-11-25) | `1.22.0` (published 2026-11-23) |
| **License** | `Apache-2.0` | `Apache-2.0` |
| **Edition / MSRV** | Rust 2024 / `1.88.0` (Shaman is Rust 2024 / `1.99.1`) | Rust 2024 / `1.88.0` |
| **Repository** | `agentclientprotocol/rust-sdk` | `agentclientprotocol/agent-client-protocol` |
| **Default features** | `[]` (lean; no I/O, no `schemars`) | `["schemars"]` (disable with `default-features = false`) |
| **Schema pin** | Exact `=1.22.0` with `unstable_proxy_chains` enabled (`sdk:Cargo.toml:40`, `sdk:src/agent-client-protocol/Cargo.toml:95`) | Standalone; no async runtime dependency |
| **Sibling crates in workspace** | `agent-client-protocol-derive` (`=5.6.1`), `-http`, `-rmcp`, `-conductor`, `-polyfill`, `-trace-viewer`, `-cookbook`, `-test`, `-yopo` (`sdk:Cargo.toml:1-17`) | None (pure data + serde + optional `schemars` + dispatch helpers) |
| **Async / `Send` model** | **100% `Send` everywhere, NO `LocalSet` / `!Send`!** Closure/actor dispatch loop (`Client.v1().on_receive_request(...).connect_with(...)`). Runtime-agnostic over `futures::io::{AsyncRead, AsyncWrite}` (`ByteStreams`), `Sink`/`Stream` (`Lines`), or in-process `Channel`. | Pure sync data structs/enums (`serde`, `serde_json`, `serde_with`, `indexmap`, `strum`, `derive_more`, `anyhow`). |
| **Stdio & subprocess transport** | `stdio` feature (`blocking::Unblock` on current process stdio); `process` feature (`AcpAgent` using `async-process` + `async-io` + `rustix` on Unix + `windows-sys` on Windows). Or supply `tokio::process` streams wrapped via `tokio_util::compat` into `ByteStreams::new(stdin, stdout)` with **zero** extra features! | None (bring your own transport). |
| **Windows / macOS / Linux** | Core protocol is platform-neutral (even compiles for `wasm32-*`). `AcpAgent` sets `process_group(0)` + `SIGTERM`->`SIGKILL` on Unix, and `CREATE_NO_WINDOW` + `Child::kill()` (no Job Object) on Windows (`sdk:src/agent-client-protocol/src/acp_agent.rs:296-375`). **CI tests `ubuntu-latest` only** (`sdk:.github/workflows/ci.yml`). | Pure Rust, platform-neutral. |
| **Feature coverage** | Full v1 stable + all `unstable_*` opt-ins + `unstable_protocol_v2` (opt-in) + dual-version routers (`ClientProtocolConnector`, `AgentProtocolRouter`, `ProxyProtocolRouter`). | Full v1 stable + all `unstable_*` opt-ins + `v2` (`unstable_protocol_v2`), plus `from_method_and_params` / `from_method_and_result` dispatch helpers and resilient `DefaultOnError` / `VecSkipError` deserializers (`spec:agent-client-protocol-schema/src/dispatch.rs`). |
| **Release churn (Jun–Nov 2026)** | **High:** 4 semver-major bumps in 5 months (`1.0.0`, `2.0.0`, `3.0.0`, `5.0.0`) + 6 minor releases in Nov 2026 (`5.0`–`5.6.1`). Tied to shared version group with `-http` (`axum`/`reqwest`). | **Steady:** `1.0.0` -> `1.22.0` (zero breaking major bumps in 5 months; only removes `unstable_*` feature flags upon stabilization). |

#### Three-way trade-off matrix for #909

| Dimension | Option A: `agent-client-protocol` (with `ByteStreams` over `tokio::process`, no `process` feature) | Option B: `agent-client-protocol-schema` (`default-features = false`) + thin custom `tokio` JSON-RPC 2.0 client | Option C: Fully custom JSON-RPC 2.0 client + custom wire types |
|---|---|---|---|
| **Runtime & process control** | Stays on `tokio` (via `tokio_util::compat`), avoids `async-io`/`async-process`; Shaman owns subprocess spawning, Windows Job Objects, injectable timeouts, and stderr diagnostics. | Pure `tokio` (`tokio::process`, `tokio::io::BufReader::lines`), full control over process trees, Windows Job Objects, timeouts, and shutdown. | Same as B. |
| **Protocol plumbing** | Built-in request-ID correlation, `$/cancel_request`, clean EOF / `ConnectionTermination` semantics, lossy UTF-8 framing, v1/v2 version guards, dual-stack `ClientProtocolConnector`, and `Channel::duplex()` test mocks. | ~300–500 LOC to write (very similar to Shaman's existing Codex/Copilot JSON-RPC stdio transports): line reader/writer, pending-request `HashMap`, bidirectional request/notification dispatch, cancellation, EOF erroring. | Same as B + maintaining all schema types manually. |
| **Resilience to real-world v1 quirks** | SDK's typed v1 handlers deserialize into closed `v1::SessionUpdate`; handling legacy `models`/`session/set_model` or unknown `sessionUpdate` variants requires intercepting raw `UntypedMessage` before typed dispatch. | Full control at the JSON envelope layer: can inspect unknown `sessionUpdate` tags before passing to `v1::SessionUpdate`, AND can parse legacy `models` / call `session/set_model` on raw `serde_json::Value` if #906 shows Gemini CLI / OpenCode still use them! | Full control, highest maintenance cost. |
| **Dependency churn** | High: shared version group forces frequent major upgrades; exact `=1.22.0` schema pin prevents independent schema bumps. | Low: `agent-client-protocol-schema` has stayed semver-compatible across `1.0`–`1.22` (only `unstable_*` flags churn when stabilized). | Zero external churn, but manual tracking of ACP v1/v2 changes. |
| **Future ACP v2 adoption** | Built-in `v2` module + `ClientProtocolConnector` when v2 stabilizes. | Schema crate already ships `v2` behind `unstable_protocol_v2`; custom transport needs v2 handshake/dispatch wiring. | Manual v2 implementation. |

---

## Inferences and what was not verified

- **Nothing was compiled or executed.** All Rust trait bounds, feature gates, and `AcpAgent` behaviors were verified by reading source files, `Cargo.toml`, and `ci.yml`, not by compiling `agent-client-protocol` on Windows/macOS/Linux.
- **Live agent compliance is out of scope here (#906).** This report establishes what the official ACP spec and Rust crates specify, stabilize, and omit — not which optional capabilities (`loadSession`, `resume`, `close`, `list`, `mcpCapabilities.http`, `configOptions`, `subagents`, `compaction`, `session/options`) Gemini CLI, OpenCode, Goose, or Qwen Code actually implement today.
- **Exact error code for mismatched `cwd` on `session/load` / `session/resume`:** Not explicitly stated in `spec:docs/protocol/v1/session-setup.mdx` (inferred `-32602` from general invalid-params rules in `spec:docs/protocol/v1/error.mdx:47`).
- **Behavior of `agent-client-protocol` v5.6.1 when receiving an unknown `sessionUpdate` discriminator on a typed `Client.v1()` handler:** Inferred from `v1::SessionUpdate`'s closed serde enum (`spec:agent-client-protocol-schema/src/v1/client.rs:95-190`) and `sdk:md/design.md:31-35` (malformed incoming params map to `-32602` for requests; notification parse behavior in the dispatch loop was not traced line-by-line).
- **Exact commit/PR that deleted `unstable_session_model` from `agent-client-protocol-schema`:** Confirmed via crates.io API (`0.13.4` on 2026-05-27 had it; `1.0.0` through `1.22.0` do not) and absence in `spec:agent-client-protocol-schema/src/v1/`, rather than full git history (shallow clone depth 50).

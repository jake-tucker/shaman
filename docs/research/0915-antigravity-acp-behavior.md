# How Antigravity CLI (`agy acp`) and Registry `antigravity-acp` behave over ACP

Research for [#915](https://github.com/jake-tucker/shaman/issues/915), part of the map
[#904](https://github.com/jake-tucker/shaman/issues/904).

- **Primary sources inspected (2026-12-01):**
  - **Official Antigravity documentation (raw `.md` mirrors):**
    - `https://antigravity.google/llms.txt` (sitemap index)
    - `https://antigravity.google/docs/cli/acp.md` and `https://antigravity.google/docs/ide/extensions/acp.md` (ACP server guide, flags, auth, models, permissions, sessions)
    - `https://antigravity.google/docs/cli/reference.md`, `https://antigravity.google/docs/cli/conversations.md`, `https://antigravity.google/docs/cli/troubleshooting.md`
    - `https://antigravity.google/docs/getting-started.md`, `https://antigravity.google/docs/install.md`, `https://antigravity.google/docs/models.md`, `https://antigravity.google/docs/mcp.md`, `https://antigravity.google/docs/permissions.md`, `https://antigravity.google/docs/skills.md`, `https://antigravity.google/docs/enterprise.md`, `https://antigravity.google/docs/faq.md`
    - `https://antigravity.google/docs/changelog.md` (complete release notes for `## Antigravity CLI` through `v1.5.16` and `## IDE Extensions` for `antigravity-acp` `v1.0.0`–`v1.5.0`)
    - Official CLI installers & release manifest (read-only inspection): `https://antigravity.google/cli/install.sh`, `https://antigravity.google/cli/install.ps1`, `https://antigravity.google/cli/install.cmd`, `https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/darwin_arm64.json` (`1.5.21`), and GitHub releases on [google-antigravity/antigravity-cli](https://github.com/google-antigravity/antigravity-cli/releases) (`1.5.14`–`1.5.21`, latest `1.5.21` published `2026-12-01T07:58:47Z`).
  - **Live ACP Registry & `agentclientprotocol/registry`:**
    - `https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json` (`antigravity-acp` `1.5.2`)
    - `agentclientprotocol/registry` `antigravity-acp/agent.json`, `quarantine.json`, `.protocol-matrix/latest.json` (probed `2026-11-30T16:58:44+00:00`), PR [#795](https://github.com/agentclientprotocol/registry/pull/795) (`antigravity-cli` separate Registry entry), PR [#542](https://github.com/agentclientprotocol/registry/pull/542), [#685](https://github.com/agentclientprotocol/registry/pull/685), and issues [#547](https://github.com/agentclientprotocol/registry/issues/547), [#554](https://github.com/agentclientprotocol/registry/issues/554), [#607](https://github.com/agentclientprotocol/registry/issues/607), [#663](https://github.com/agentclientprotocol/registry/issues/663), [#665](https://github.com/agentclientprotocol/registry/issues/665), [#741](https://github.com/agentclientprotocol/registry/issues/741).
  - **Official `google-antigravity/antigravity-cli` issue tracker (Google collaborator confirmations + captured JSON-RPC wire traces):**
    - Collaborator responses: [#1505](https://github.com/google-antigravity/antigravity-cli/issues/1505) (`@manirajc` on `agy acp` vs Registry `antigravity-acp`, `clientInfo`, `systemPrompt.append`, ToS), [#1581](https://github.com/google-antigravity/antigravity-cli/issues/1581) (`@chandrashakherkamasani`), [#1469](https://github.com/google-antigravity/antigravity-cli/issues/1469) (`@yaoshengzhe`), [#1610](https://github.com/google-antigravity/antigravity-cli/issues/1610) (`@manirajc`), [#1540](https://github.com/google-antigravity/antigravity-cli/issues/1540) / [#1554](https://github.com/google-antigravity/antigravity-cli/issues/1554) / [#1573](https://github.com/google-antigravity/antigravity-cli/issues/1573) (`@Adib234`).
    - Protocol wire captures & bug reports: [#1309](https://github.com/google-antigravity/antigravity-cli/issues/1309), [#1318](https://github.com/google-antigravity/antigravity-cli/issues/1318), [#1439](https://github.com/google-antigravity/antigravity-cli/issues/1439), [#1448](https://github.com/google-antigravity/antigravity-cli/issues/1448), [#1449](https://github.com/google-antigravity/antigravity-cli/issues/1449), [#1450](https://github.com/google-antigravity/antigravity-cli/issues/1450), [#1460](https://github.com/google-antigravity/antigravity-cli/issues/1460), [#1489](https://github.com/google-antigravity/antigravity-cli/issues/1489), [#1494](https://github.com/google-antigravity/antigravity-cli/issues/1494), [#1506](https://github.com/google-antigravity/antigravity-cli/issues/1506), [#1508](https://github.com/google-antigravity/antigravity-cli/issues/1508), [#1509](https://github.com/google-antigravity/antigravity-cli/issues/1509), [#1530](https://github.com/google-antigravity/antigravity-cli/issues/1530), [#1558](https://github.com/google-antigravity/antigravity-cli/issues/1558), [#1559](https://github.com/google-antigravity/antigravity-cli/issues/1559), [#1603](https://github.com/google-antigravity/antigravity-cli/issues/1603), [#1604](https://github.com/google-antigravity/antigravity-cli/issues/1604), [#1672](https://github.com/google-antigravity/antigravity-cli/issues/1672), [#1684](https://github.com/google-antigravity/antigravity-cli/issues/1684), [#1698](https://github.com/google-antigravity/antigravity-cli/issues/1698), [#1737](https://github.com/google-antigravity/antigravity-cli/issues/1737), [#1746](https://github.com/google-antigravity/antigravity-cli/issues/1746), [#1750](https://github.com/google-antigravity/antigravity-cli/issues/1750), [#1760](https://github.com/google-antigravity/antigravity-cli/issues/1760), [#1776](https://github.com/google-antigravity/antigravity-cli/issues/1776), [#1778](https://github.com/google-antigravity/antigravity-cli/issues/1778), [#1784](https://github.com/google-antigravity/antigravity-cli/issues/1784), [#1833](https://github.com/google-antigravity/antigravity-cli/issues/1833), [#1861](https://github.com/google-antigravity/antigravity-cli/issues/1861), [#1866](https://github.com/google-antigravity/antigravity-cli/issues/1866), [#1872](https://github.com/google-antigravity/antigravity-cli/issues/1872), [#1897](https://github.com/google-antigravity/antigravity-cli/issues/1897), [#1964](https://github.com/google-antigravity/antigravity-cli/issues/1964), [#1966](https://github.com/google-antigravity/antigravity-cli/issues/1966), [#1996](https://github.com/google-antigravity/antigravity-cli/issues/1996), [#2018](https://github.com/google-antigravity/antigravity-cli/issues/2018), [#2037](https://github.com/google-antigravity/antigravity-cli/issues/2037), [#2063](https://github.com/google-antigravity/antigravity-cli/issues/2063), [#2079](https://github.com/google-antigravity/antigravity-cli/issues/2079).
  - **ACP v1 Elicitation specification & third-party ACP integrator wire captures** (used only for concrete JSON-RPC traces cross-checked against official docs):
    - `agentclientprotocol/agent-client-protocol` `docs/protocol/v1/elicitation.mdx`
    - `gitkraken/gitkraken-kepler#122` (captured `agy 1.5.15`/`1.5.16` `elicitation/create` payload), `pingdotgg/t3code#43675`, `getpaseo/paseo#10776` & `#11034`, `squadroom/squadroom#89`, `WhiteTowerAI/ohmygame-plugins#86`, `zeronsh/zeron#1507`, `CodeAlta/CodeAlta#494`.
- **Method.** Neither `agy` nor `agy_acp_server` is installed on this machine, and neither was installed or executed locally (both binaries are proprietary). Every claim below is traced to the primary documentation, live Registry manifest, nightly Registry `.protocol-matrix/latest.json` probe, official release notes, Google collaborator statements, or captured wire payloads in the official issue tracker. Unverified items requiring a live probe are listed explicitly at the end.

---

## Surprises and blockers (heaviest first)

1. **`agy acp` and Registry `antigravity-acp` (`agy_acp_server`) are two completely different binaries and codebases — do NOT unify them under one Provider ID.**
   - **`agy acp`** (Antigravity CLI, native Go binary, `v1.5.21`, ACP added in `1.5.0`): fast startup (`~0.1 s` `initialize`), all plan models including Claude for *every* ACP client (`v1.5.1+`), streams `agent_thought_chunk`, supports `agy acp --login`, advertises workspace/user skills in `available_commands_update`, uses `~/.gemini/antigravity-cli/settings.json`, modes `default` / `accept-edits` / `auto` / `plan`, and uses standard `elicitation/create` (with plain-chat fallback) for `ask_question`.
   - **Registry `antigravity-acp`** (`agy_acp_server.par` / `.exe`, proprietary Python PAR + `localharness_external` subprocess over loopback WebSocket, live Registry `v1.5.2`): slow cold start (`~4.5 s` `initialize`, `8.6 s` Registry probe), **Gemini-only for non-allowlisted `clientInfo.name`** (`"shaman"` cannot see Claude/GPT-OSS), **streams zero `agent_thought_chunk`** (`#1309`), has **no `--login` helper**, **hardcodes `available_commands_update` to built-ins only** (no skills, `registry#663`), uses `<GEMINI_HOME>/antigravity-acp/settings.json`, modes `default` / `auto_edit` / `yolo`, **pollutes the user's repo root with `skills/system/run-workflow/SKILL.md`** (`#1778`), **crashes on macOS with a system SOCKS proxy** (`#1489`), and **encodes `ask_question` as `session/request_permission` buttons** (`#1573`).
   - Under #908's precedence (`Manual > Registry > Auto-detected`), sharing Provider ID `antigravity-acp` would let installing the Registry binary **silently shadow the vastly superior `agy acp` binary** and break saved model/mode IDs. Even upstream ACP Registry PR [`agentclientprotocol/registry#795`](https://github.com/agentclientprotocol/registry/pull/795) proposes `antigravity-cli` as a separate Registry ID.

2. **CRITICAL FOR #909 (1-process-per-session): `agy 1.5.17+` multi-process conversation hijacking across concurrent `agy acp` processes (`#1872`, `t3code#43675`, `paseo#10776`).**
   - Starting in `agy 1.5.17`, `agy` enabled `enable-resume-conversations-from-restart: true` in its defaults. Every newly spawned `agy acp` process (including a second Shaman Session or a catalog probe — **even with `--process-per-session`**) scans the shared `--app-data-dir` (`~/.gemini/antigravity-cli`) via `InterruptedConversationIDs()` and calls `ResumeConversationsFromRestart`.
   - That hijacks another live `agy acp` process's mid-turn conversation, injects `[Notice] All your background tasks have been stopped due to server restart`, corrupts step indices (`expected pending tool step...`), and if the new session's MCP preload hits its 10 s deadline, **routes the new session's MCP tool calls to the hijacked session's MCP server**!
   - Meanwhile, running multiple `agy acp --process-per-session` workers sharing `~/.gemini/antigravity-cli` with ~500 saved conversations triggers `GetConversationDetail` log storms (23 GB), `conversation_metadata.json` thrashing, and macOS `fseventsd` wedging (`#1737`).
   - T3 Code worked around `#1872` by giving each session its own `--app-data-dir` slot (symlinking shared auth/MCP files back to canonical storage) and disposable slots for catalog probes (`t3code#43675`). Shaman should track upstream `#1872` / `#1737` closely and decide whether to isolate probe/session `--app-data-dir` or multiplex `agy acp` if upstream does not fix `#1872` before shipping.

3. **CRITICAL FOR #913 (Broker / HTTP MCP): `agy acp` omits `mcpCapabilities.http` in `initialize` UNLESS `--process-per-session` is passed — even though `session/new` accepts `type: "http"` either way (`#1604`, `squadroom#89`, `ohmygame-plugins#86`).**
   - Without `--process-per-session`, `agy acp` `initialize` omits `mcpCapabilities` completely (`#1604`), causing spec-compliant ACP clients that gate HTTP MCP on `agentCapabilities.mcpCapabilities.http == true` to skip HTTP MCP (`pandacode#356`, `ohmygame-plugins#86`).
   - With `--process-per-session`, `agy acp` advertises `"mcpCapabilities": { "http": true }` (`squadroom#89`, `ohmygame-plugins#86`, `deskfleet#692`), matching Google's official docs (`ide/extensions/acp.md`: *"Required for HTTP MCP servers that your editor configures"*).
   - **Broker tool-budget & preload hazards on `agy acp`:** `session/new` `mcpServers` hardcodes `ForceAllToolsEager = true` and **silently drops tools exceeding the shared ~20k-token (`~16–58 KB` JSON) customization budget** (shared with user skills and plugins!) instead of demoting them to lazy (`#1530`, `#2055`), enforces a **hardcoded 10 s shared MCP preload deadline** that drops all session MCP servers if one stalls (`#1746`), and **drops all `session/new` `mcpServers` when `--agent <name>` is passed** (`#1603`). Keep Shaman's Broker tool schemas compact and loopback-fast!

4. **CRITICAL FOR #911 (`ApprovalPosture::Acp` `allowAll`): Registry `antigravity-acp` (`agy_acp_server`) implements `ask_question` via `session/request_permission` (`#1573`, `zeron#1507`).**
   - `agy_acp_server` encodes multiple-choice question options as `allow_once` buttons inside `session/request_permission`. Under Shaman #911's `ApprovalPosture::Acp { permissions: AllowAll }` (which auto-replies the first `allow_once` option), **`agy_acp_server` questions are silently auto-answered with Option 1 without ever prompting the user**.
   - `agy acp` does *not* have this bug: it uses ACP v1 `elicitation/create` when the client advertises `clientCapabilities.elicitation.form: {}`, and otherwise falls back to plain chat (`agent_message_chunk` + `end_turn`, fixed in `1.5.15` so `session/load` no longer wedges `#1581`).

5. **CRITICAL FOR #912 (Transcript & Steering): `agy acp` omits `messageId` on `agent_message_chunk` and relays native subagent `tool_call`s onto the parent stream (`#2079`), while concurrent `session/prompt` steering has no ack on `agy 1.5.9+` (`#1760`) and kills `agy_acp_server` (`#1448`).**
   - When `agy acp` runs native subagents (`invoke_subagent` / `run_workflow`) in parallel with parent streaming, subagent `tool_call` / `tool_call_update` frames land directly on the parent's `sessionId` (`toolCallId: "<subagent-uuid>:call_<N>"`, no `_meta`), and `agent_message_chunk` omits `messageId` (`#2079`). Under #912's boundary rule, interleaved subagent tool calls will split a single streaming parent Message into multiple fragmented Messages.
   - `supports_steer: false` (#912) is strongly validated: `agy acp` uses non-standard concurrent `session/prompt` (no `_session/steering`, no `user_message_chunk` ack since `1.5.9`, `#1750`, `#1760`), and sending a concurrent `session/prompt` to Registry `antigravity-acp` crashes the session (`#1448`).

6. **Policy & ToS clearance for Shaman (including Brokered Subagents):**
   - Antigravity's updated official [FAQ](https://antigravity.google/docs/faq.md) explicitly permits running the unmodified Antigravity harness via ACP, including *"wrapping it with a third-party UI (for example, via Agent Client Protocol), calling it as a tool or subagent from another harness, using the Antigravity CLI in headless mode, or configuring it through supported customization and extension mechanisms (such as custom agents, MCP servers, skills, rules, hooks, plugins, or supported prompt extensions)"*, provided credentials are never extracted/proxied and Antigravity is not repurposed as a raw model proxy or shared/pooled across users. Google collaborator `@manirajc` (`#1505`) also specifies sending accurate `clientInfo` (`name` and `version`), never spoofing allowlisted IDE names.

---

## Side-by-side comparison: `agy acp` vs Registry `antigravity-acp`

| Dimension | Antigravity CLI (`agy acp`) | Registry `antigravity-acp` (`agy_acp_server`) |
| --- | --- | --- |
| **Binary & runtime** | Native Go binary (`1.5.21`, 2026-12-01; ACP since `1.5.0`) | Python PAR archive (`agy_acp_server.par` / `.exe`, `1.5.2`) + `localharness_external` Go subprocess over loopback WS |
| **Platforms** | macOS arm64/x64, Linux glibc **and musl** arm64/x64, Windows arm64/x64, Android/Termux (`install.sh`, PR `#795`) | macOS arm64/x64, Linux **glibc only** arm64/x64 (requires `args: ["--uid="]`), Windows arm64/x64 (`registry.json`); crashes on 16K-page ARM64 Linux (`#547`) |
| **Registry status** | Not yet in live `registry.json` (open PR `agentclientprotocol/registry#795` as `antigravity-cli`) | Published in live `registry.json` as `antigravity-acp` `1.5.2` (all 6 targets have `sha256`; not quarantined) |
| **Cold start** | `~0.1 s` `initialize`, `~1.0–1.2 s` `session/new` (`CodeAlta#494`) | `~4.4–4.6 s` `initialize`, `~3.6 s` `session/new` (`CodeAlta#494`; `8.6 s` Registry matrix probe) |
| **ACP `agentInfo.name`** | `"Antigravity ACP Server"` (`ide/extensions/acp.md`, `#1604`) | `"Antigravity ACP Server"` (unverified exact string on `1.5.2`; `agentInfoVersion: "1.5.2"` in `.protocol-matrix/latest.json`) |
| **`mcpCapabilities.http`** | **Omitted** without `--process-per-session` (`#1604`); **`{"http": true}`** with `--process-per-session` (`squadroom#89`, `ohmygame-plugins#86`) | **Does not accept `--process-per-session`**; accepts HTTP/stdio `mcpServers` (`#1450`, `#665`), exact `initialize.mcpCapabilities` JSON unverified |
| **Third-party models (Claude)** | **All ACP clients** (`v1.5.1+` changelog, `#1505`) | **`clientInfo.name` allowlist only** (`jetbrains`, `android_studio`, `zed`, `xcode`; Gemini-only for `"shaman"`, `#1318`, `#1505`) |
| **`configOptions` / `modes`** | `model`, `thought_level` (`Low`/`Medium`/`High`/`Extra`/`Max`), `mode` (`default`, `accept-edits`, `auto`, `plan`) | `model`, `thinking_level` (`thought_level`), `mode` (`default`, `auto_edit`, `yolo`) |
| **`session/request_permission`** | **2 options only**: `allow` (`allow_once`) and `deny` (`reject_once`) (`#1897`) | `allow_once`, `allow_always` (workspace-scoped), `reject_once`; **also misuses `request_permission` for `ask_question`** (`#1573`, `zeron#1507`) |
| **Structured questions (`ask_question`)** | ACP v1 `elicitation/create` (`mode: "form"`) when `clientCapabilities.elicitation.form: {}` is advertised (`kepler#122`); plain chat + `end_turn` fallback (`#1581`) | `session/request_permission` buttons (`#1573`, `zeron#1507`) |
| **Mid-turn steering** | Concurrent `session/prompt` (non-standard; no `user_message_chunk` ack since `1.5.9`, `#1750`, `#1760`) | **Broken** — concurrent `session/prompt` kills session (`#1448`) |
| **Reasoning (`agent_thought_chunk`)** | **Yes** (`CodeAlta#494`) | **No** — `0` `agent_thought_chunk` emitted (`#1309`, still broken in `1.5.0`) |
| **`usage_update` / `PromptResponse.usage`** | `usage_update { used, size }` (no `cost`, `1.5.8+`); 6-field `PromptResponse.usage` (single turn total, omits subagents, `#1776`) | `usage_update { used, size }` (no `cost`, `1.3.0+`; ~2× inflation race `#1439`); per-turn breakdown added in `1.5.0` |
| **`compaction_update`** | **No** (still absent in `1.5.20`, `#1509`) | No evidence (unverified locally) |
| **`subagent_update`** | **No** (subagent tool calls relayed onto parent `sessionId` with `<uuid>:call_<N>` and no `_meta`, `#2079`) | **No** (subagent tool calls relayed onto parent with `<uuid>:<step>`, `monocode#893`) |
| **`available_commands_update` (Skills)** | Advertises CLI slash commands **and discovered skills** (`1.5.2+`, `#1509`) | **Built-ins only** (`/plan`, `/logout`, `/usage`); omits user/workspace skills (`registry#663`) |
| **Rules (`AGENTS.md` / `GEMINI.md`)** | Loads workspace & global rules (interactive parity; `#1540` notes `agy_acp_server` gap) | **Not loaded** (`#1540`, still broken in `1.5.0`) |
| **Workspace pollution** | None documented | **Writes `<workspace>/skills/system/run-workflow/SKILL.md` into repo root** (`#1778` on `1.5.2`) |
| **Session persistence / `delete`** | `load`, `resume`, `list`, `close` — **no `delete`** (`-32601`, `#1559`), **no `fork`** | `load`, `resume`, `list` (`.protocol-matrix/latest.json`); `session/stop` `-32601`; no `delete` |
| **`additionalDirectories`** | Advertised (`sessionCapabilities.additionalDirectories: {}`), **bug:** lexicographic sort can hijack shell `cwd` (`#1469`, `#1132`) | Multi-root added in `1.5.0` changelog (exact capability flag unverified) |
| **`systemPrompt`** | Proprietary `_meta.antigravity.systemPrompt.append` only (`#1604`, `#1505`); marks `agentScript=true` in `1.5.17+` (`#2037`) | Proprietary `_meta.antigravity.systemPrompt.append` (`1.4.0` changelog) |
| **Auth / external login** | `agy` interactive TUI, `agy acp --login` (SSH-friendly), `GEMINI_API_KEY` + `modelProvider: "gemini"`, `AGY_ADC_AUTH=true` | **No `--login` CLI helper** (`#1505`); shares OS keyring (`gemini`/`antigravity`) or `<GEMINI_HOME>/antigravity-acp/settings.json` (`auth.type`) |
| **`GEMINI_HOME` env var** | **Ignored** (`agy acp` uses `--gemini-dir` / `--app-data-dir` flags; `#1784`) | **Honored** (verified in `.protocol-matrix/latest.json` error `"Session not found in the current GEMINI_HOME"`, changelog `1.0.0`, `#1489`) |
| **App data & config path** | `~/.gemini/antigravity-cli/` (`settings.json`, `conversations/*.db`, `log/acp-*.log`) | `<GEMINI_HOME>/antigravity-acp/` (`settings.json` Hjson, artifacts/sessions) |

---

## Detailed findings by ticket question

### 1. CLI vs Registry binary, `--process-per-session` / HTTP MCP, and shared storage

#### Exact `initialize.agentCapabilities`
- **`agy acp` without `--process-per-session`** (captured directly on `agy 1.5.9` in [`google-antigravity/antigravity-cli#1604`](https://github.com/google-antigravity/antigravity-cli/issues/1604) and [`#1559`](https://github.com/google-antigravity/antigravity-cli/issues/1559), confirmed unchanged through `1.5.14` and `1.5.20` in `squadroom#89` and `ohmygame-plugins#86`):
  ```json
  {
    "protocolVersion": 1,
    "agentCapabilities": {
      "loadSession": true,
      "load_session": true,
      "promptCapabilities": { "image": true, "audio": false, "embeddedContext": true },
      "sessionCapabilities": {
        "resume": {}, "close": {}, "load": {}, "list": {}, "additionalDirectories": {}
      },
      "session_capabilities": {
        "resume": {}, "close": {}, "load": {}, "list": {}, "additionalDirectories": {}
      },
      "auth": { "logout": {} },
      "_meta": {
        "antigravity": { "tier": true, "systemPrompt": { "append": true } }
      }
    },
    "agentInfo": { "name": "Antigravity ACP Server", "version": "1.5.9" }
  }
  ```
  Notice both camelCase and snake_case duplicates (`loadSession`/`load_session`, `sessionCapabilities`/`session_capabilities`) — Shaman's custom permissive JSON-RPC parser (#909) handles these cleanly. `mcpCapabilities` is completely absent.
- **`agy acp --process-per-session`**: Adds `"mcpCapabilities": { "http": true }` to `agentCapabilities` (`squadroom#89` on `1.5.14`, `WhiteTowerAI/ohmygame-plugins#86` on `1.5.20`, `deskfleet#692`).
- **Registry `antigravity-acp` (`agy_acp_server.par` / `.exe`, `1.5.2`):** `.protocol-matrix/latest.json` (2026-11-30) records `protocolVersion: 1`, `agentInfoVersion: "1.5.2"`, `authMethods: ["agent"]` (representing `oauth-personal`, `oauth-business`, `gemini-api-key`, `agent-platform` — `registry#542`, `#695`), `capabilities: { loadSession: true, sessionList: true, sessionFork: false, sessionResume: true, sessionStop: false, setModel: false }`, and `session/new` -> `-32000 Authentication required`. The matrix does not record `mcpCapabilities` or `promptCapabilities`, though `registry#665` confirms `promptCapabilities.image == true` and `antigravity-cli#1450` / `#1448` show `agy_acp_server` processes `session/new.mcpServers`. `agy_acp_server` is a separate Python binary and does **not** take `--process-per-session`; its Linux Registry manifest passes `"args": ["--uid="]` solely to prevent `init_google.cc` from crashing when group `nobody` is absent on Debian/Ubuntu (`registry#607`).

#### HTTP MCP with custom Bearer headers (Shaman's Broker, ADR-0034)
- `agy acp` supports Streamable HTTP MCP servers (`type: "http"`) with custom `headers` (including `Authorization: Bearer ...`, verified in `docs/mcp.md`, `#1494`, `#1604`, `#1450`; legacy HTTP+SSE is unsupported per `docs/mcp.md`). Custom headers are restricted to the server's own origin on redirects (fixed in `1.5.9` changelog).
- **The `--process-per-session` quirk:** Even without `--process-per-session`, `agy acp` connects to `type: "http"` entries passed in `session/new.mcpServers` (`#1604`, `#1450`, `#1494`). However, `initialize` only advertises `mcpCapabilities.http: true` when `--process-per-session` is passed (`docs/ide/extensions/acp.md`, `squadroom#89`, `ohmygame-plugins#86`). Because a spec-compliant ACP client checks `agentCapabilities.mcpCapabilities.http`, launching `agy acp` without `--process-per-session` causes capability checks to fail (`pandacode#356`, `ohmygame-plugins#86`) unless the client falls back to a stdio bridge or overrides capability detection.
- **Four operational hazards on `agy acp` MCP:**
  1. **`ForceAllToolsEager = true` & 20k-token eviction (`#1530`, `#2055`, still open on `1.5.20`):** Every tool from `session/new.mcpServers` is forced eager into the shared customization budget (~16–58 KB JSON across all session MCP servers, workspace skills, and installed plugins). Largest tools past the budget are **silently dropped** rather than demoted to lazy (`call_mcp_tool`).
  2. **Hardcoded 10 s shared preload deadline (`#1746`):** All `session/new.mcpServers` share a 10 s preload deadline; if one stalls, all session MCP servers are dropped.
  3. **`--agent <name>` drops `session/new.mcpServers` (`#1603`, still open on `1.5.20`):** Do not pass `--agent` when attaching Broker.
  4. **Every MCP tool call asks permission in `default` and `auto` modes (`#1897`, `#1966`):** `agy acp` ignores `settings.json` `permissions.allow: ["mcp(*)"]` and emits `session/request_permission` on every MCP call (with only `allow_once` / `reject_once`).

#### Shared backend, credentials, and `GEMINI_HOME` / `~/.gemini/` storage
- **Auth & keyring:** Official docs (`docs/install.md`) describe a unified auth layer across App, CLI, IDE extensions, and SDK. Both `agy` and `agy_acp_server` store personal OAuth tokens in the OS secure keyring under a single shared entry (`service="gemini"`, `account="antigravity"` on macOS Keychain, Linux Secret Service, Windows Credential Manager, with `0600` file fallback — `#1610`, `#1833`, changelog `1.0.0`). Signing in with interactive `agy` or `agy acp --login` authenticates `agy acp` (and populates the shared keyring), though note that concurrent macOS Keychain refreshes across multiple `agy` processes can collide (`#1959`, `#1692`).
- **Separate app-data directories & settings:**
  - `agy` / `agy acp`: `~/.gemini/antigravity-cli/` (`settings.json`, `conversations/*.db`, `conversation_summaries.db`, `log/acp-*.log`, `updater/update.lock`).
  - `agy_acp_server`: `<GEMINI_HOME>/antigravity-acp/` (`settings.json` in Hjson with `auth.type`, `gcp.project`, `gcp.location`; artifacts & session state).
  - Shared user customizations: `~/.gemini/config/` (`mcp_config.json`, `skills/`, `hooks.json`, `plugins/`, `config.json`).
- **`GEMINI_HOME` asymmetry:** `agy_acp_server` reads `GEMINI_HOME` (confirmed verbatim by `.protocol-matrix/latest.json`'s error `"Session not found in the current GEMINI_HOME"` and changelog `1.0.0`). **`agy` CLI ignores `GEMINI_HOME`** — `agy acp` accepts `--gemini-dir <path>` and `--app-data-dir <name>` CLI flags instead (`#1784`).

---

### 2. Models, `configOptions`, `modes`, `clientInfo.name` gating, and `session/request_permission`

- **`configOptions` and `modes`:**
  - **`agy acp`:** Returns `configOptions` for:
    - `model`: all account-eligible models (Gemini 4 Neon / Carbon / Hydrogen / Argon, Gemini 3.x Flash/Pro, Orchestrator, Claude Sonnet 5.5, Claude Opus 5.5, etc. — `docs/models.md`). Orchestrator's planner/executor sub-pickers are *not* exposed over ACP (`#2063`).
    - `thought_level`: `Low`, `Medium`, `High`, `Extra` (`xhigh`), `Max` (model-dependent; `docs/ide/extensions/acp.md`, `#1460`).
    - `mode`: `default`, `accept-edits`, `auto` (added in `1.5.4`, hidden when OS terminal sandbox is unavailable or on enterprise accounts), `plan` (`1.5.0`/`1.5.4` changelogs, `#1460`, `#1964`). Also supports legacy `modes` / `session/set_mode`.
    - **Quirks:** Transient startup slowness can intermittently omit `model` from `session/new.configOptions` (`paseo#11034`). Across process restarts (`session/resume` / `session/load` in a new process), `agy acp` resets to default model / effort / mode (`#1460`, `#2060`) — confirming #911's rule to always re-apply selected model and options on Turn start! In `auto` mode, `#1964` reports `BypassSandbox` commands running without `session/request_permission` even when flagged risky.
  - **Registry `antigravity-acp` (`agy_acp_server`):** Returns `configOptions` for `model`, `thinking_level` (`category: "thought_level"`, grouped for Gemini in `1.4.0` and Claude in `1.4.1`), and `mode` (`default`, `auto_edit`, `yolo` — different IDs from `agy acp`!). Legacy `session/set_model` is auth-gated (`-32000` in `.protocol-matrix/latest.json`, `setModel: false`); `session/set_config_option` is the canonical path (`oar#35`).
- **`clientInfo.name` third-party model gating:**
  - **Registry `antigravity-acp` (`agy_acp_server`):** Enforces a hardcoded allowlist in `model_selection.py::supports_third_party_models` (`is_jetbrains`, `is_android_studio`, `is_zed`, `is_xcode`; `docs/ide/extensions/acp.md` also lists JetBrains Air and Android Performance Analyzer). Any other `clientInfo.name` (including `"shaman"`) receives Gemini models only and gets `-32602 Model '...' is not available for the current authentication method` if selecting Claude (`#1318`, confirmed by Google `@manirajc` in `#1505`).
  - **`agy acp` (`v1.5.1+`):** Restriction **removed** (`1.5.1` changelog: *"Changed `agy acp` to offer every model available to your account to every ACP client, where previously only a fixed list of editors were offered models other than Gemini"*; confirmed by `@manirajc` in `#1505`). Note that `docs/ide/extensions/acp.md` still has an outdated paragraph describing the pre-1.5.1 editor allowlist.
- **`session/request_permission` option shapes:**
  - **`agy acp`:** Emits **only two options** for both built-in tools and MCP tools (`#1897`, captured on `1.5.18`):
    ```json
    "options": [
      { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
      { "optionId": "deny",  "name": "Deny",  "kind": "reject_once" }
    ]
    ```
    Never advertises `allow_always` or `reject_always`. This pairs seamlessly with #911's fail-closed `allow_once` / `reject_once` selection and Shaman-side in-memory `AcceptForSession`.
  - **Registry `antigravity-acp` (`agy_acp_server`):** Emits `allow_once`, workspace-scoped `allow_always` (changelog `1.0.0`), and `reject_once`. **Hazard:** Also reuses `session/request_permission` for `ask_question` with each answer choice as an `allow_once` option (`#1573`, `zeron#1507`), so Shaman's `ApprovalPosture::Acp { permissions: AllowAll }` silently picks Option 1 without asking the user! Also note `KiroCrew#45322` reported a `toolCallId` mismatch between permission requests (32-char hex) and `tool_call_update` completion (`<session_uuid>:<step_index>`) on `1.4.4` (status on `1.5.2` unverified).

---

### 3. Structured questions (`elicitation/create`) and mid-turn steering

- **Structured questions (`elicitation/create`):**
  - On `agy acp`, when the client advertises `clientCapabilities.elicitation.form: {}` (ACP v1 requires explicit `form: {}`, `docs/protocol/v1/elicitation.mdx:26-52`), `ask_question` sends standard ACP v1 `elicitation/create` (`mode: "form"`). Exact captured wire payload (`gitkraken/gitkraken-kepler#122`, `agy 1.5.15`/`1.5.16`):
    ```json
    {
      "jsonrpc": "2.0",
      "id": "1",
      "method": "elicitation/create",
      "params": {
        "sessionId": "<session-id>",
        "toolCallId": "<tool-call-id>",
        "mode": "form",
        "message": "The agent has a question.",
        "requestedSchema": {
          "type": "object",
          "properties": {
            "q1": {
              "type": "string",
              "title": "How would you like to proceed?",
              "oneOf": [
                { "const": "1", "title": "(Recommended) Apply fix A" },
                { "const": "2", "title": "Combine A and B" },
                { "const": "3", "title": "Skip and leave unchanged" }
              ]
            },
            "q1_other": {
              "type": "string",
              "title": "Other",
              "description": "Optional free-form answer to: How would you like to proceed?"
            }
          }
        }
      }
    }
    ```
    Multi-select questions use `type: "array"` with `items: { anyOf: [{ const, title }, ...] }`.
  - **Fit with Shaman's `Questionnaire` / `Question` / `QuestionAnswer` (`crates/shaman-protocol/src/questionnaire.rs`):** Maps very cleanly! Each `qN` plus its optional sibling `qN_other` collapses into a single `Question` (`id: "q1"`, `text: title`, `choices` from `oneOf` / `items.anyOf` displaying `title` while submitting `const`, `multiple: type == "array"`, `freeform: true` when `qN_other` is present, `secret: false`). Responses return `{ action: "accept", content: { ... } }` or `{ action: "decline" }` / `{ action: "cancel" }`.
  - **Graceful fallback when `elicitation` is declined (Shaman #909 cut 1):** When `clientCapabilities.elicitation.form` is omitted, `agy acp` streams the question and numbered options as `agent_message_chunk` and ends the turn (`end_turn`; `1.5.15` fixed the `session/load` wedge reported in `#1581`). By contrast, `agy_acp_server` falls back to `session/request_permission` (`#1573`).
- **Mid-turn steering:**
  - **`agy acp`:** Uses a **concurrent standard `session/prompt`** on the same `sessionId` while a turn is active (`docs/ide/extensions/acp.md`, `1.5.0` changelog, `#1750`, `#1760`, `tern-sdk#386`). It does **not** implement `_session/steering` or a `_meta` steering extension (`#1750`). Since `agy 1.5.9`, `agy acp` stopped echoing `user_message_chunk` (`#1760`), so the client gets **no ingestion acknowledgement** until the whole turn finishes.
  - **Registry `antigravity-acp` (`agy_acp_server`):** A concurrent `session/prompt` during a tool-using turn **destroys the session** (`Concurrent receive_steps` -> `"connection unrecoverable"`, `#1448`).
  - **Conclusion:** Validates #912's decision to keep `supports_steer: false` for ACP v1 in cut 1.

---

### 4. Session persistence, probe cleanup, and `cwd` on resume/load (Shaman Move)

- **Disk state & probe cleanup:**
  - `agy acp` stores per-conversation SQLite databases in `~/.gemini/antigravity-cli/conversations/<id>.db` indexed by `conversation_summaries.db` (`docs/cli/conversations.md`, `#1558`, `#1672`). `agy_acp_server` stores conversation state under `<GEMINI_HOME>/antigravity-acp/` (changelog `1.0.0`, `#1554`).
  - **Neither implements `session/delete`:** `agy acp` returns `-32601 Method not found: session/delete` (`#1559`); `agy_acp_server` does not advertise `delete` (`.protocol-matrix/latest.json`).
  - **`session/close` on `agy acp`:** Detaches the live session and **cancels running subagents and background tasks** (`ForceStopCascadeTree` with `kill_background_tasks=true`, changelog `1.5.10`, `#2018`, writing `[Notice] All your subagents and background tasks have been stopped due to user force cancellation`). It does **not** delete persisted conversations (`#1559`). Whether an *unprompted* `session/new` followed immediately by `session/close` leaves an empty `(untitled)` DB row on disk is **unverified locally** (T3 Code avoids disk pollution and `#1872` collisions by running catalog probes with an ephemeral `--app-data-dir disposable/<slotId>` deleted on teardown, `t3code#43675`).
  - **Other session-store quirks:** `1.5.20` fixed `session/list` / `session/resume` accepting Antigravity desktop-app sessions only to fail with `trajectory not found` on `session/prompt` (now rejected upfront with `-32002`, `#1672`). `session/list` returns URL percent-encoded `cwd` paths for spaces/non-ASCII (`#1861`, harmless for Shaman since Shaman persists its own `cwd`).
- **`cwd` changes on `session/resume` / `session/load` (Shaman Move):**
  - ACP v1 specifies `cwd` is immutable after session setup (`0905`).
  - On `agy acp`, conversations are keyed by UUID rather than hashed under per-`cwd` project directories (unlike Gemini CLI), with `workspace_uris` recorded in `conversation_summaries.db` (`#1558`). However, **passing a different `cwd` to `session/resume` / `session/load` is undocumented and unverified locally**, and `agy acp` exhibits multi-workspace URI accumulation/lexicographic sorting bugs (`#1469`, `#1558`, `#1657`). Shaman #913 should **not** assume Move can keep an existing `agy` or `antigravity-acp` session across a `cwd` change without a live probe.

---

### 5. Metering, Compaction, Subagents, Skills, `systemPrompt`, and `additionalDirectories`

- **`usage_update` (Context Fill & Cost):**
  - **`agy acp` (`1.5.8+`):** Emits `usage_update` with `{ used, size }` (context fill only, **no `cost` field**) on session start/reload, after each model call, and after model/thinking-level changes (`1.5.8` changelog, `#1776`).
  - **Registry `antigravity-acp` (`1.3.0+` / `1.5.0+`):** Emits `usage_update` with `{ used, size }` (**no `cost` field**, `1.3.0` / `1.5.0` changelogs, `#1309`). Suffers a WebSocket race bug (`#1439`) that can report ~2× inflated `used` values during multi-step tool turns.
- **`PromptResponse.usage` (Per-turn tokens):**
  - **`agy acp`:** Populates `PromptResponse.usage` with `{ inputTokens, outputTokens, totalTokens, cachedReadTokens, cachedWriteTokens, thoughtTokens }` (`#1509`, `#1776`, `#2075`). Single aggregated turn total — mixes Orchestrator planner + executor calls and **omits subagent tokens** (`#1776`, measured on `1.5.15`).
  - **Registry `antigravity-acp` (`1.5.0+`):** Changelog `1.5.0` added end-of-turn token usage summaries covering input, output, thinking, and cached tokens (exact JSON field names unverified locally).
- **`compaction_update`:**
  - **`agy acp`:** **Not implemented** through `1.5.20` (`#1509`: emits zero `compaction_update` frames even when `clientCapabilities.session.compaction: {}` is advertised, for both `/compact` and automatic compaction at ~510K tokens).
  - **Registry `antigravity-acp`:** No evidence of `compaction_update` (unverified locally).
- **`subagent_update` & background-task streaming:**
  - **Neither emits standard `subagent_update`** (`#1698`, `#2079`, `herdr-mobile#84`, `monocode#893`).
  - On `agy acp 1.5.15+`, `session/prompt` stays open until non-daemon background tasks and subagents complete (`1.5.15` changelog, `#1698`), whereas daemon tasks let `session/prompt` return `end_turn` and later emit autonomous updates with no turn boundary (`#1698`).
  - **Streaming bug (`#2079`, `1.5.20`):** Native subagent `tool_call` / `tool_call_update` frames are relayed onto the parent `sessionId` with `toolCallId: "<subagent-uuid>:call_<N>"` and no `_meta`, while `agent_message_chunk` omits `messageId`. Also `run_command` `rawOutput`/`content` includes model-facing `Created At:` / `Completed At:` headers (`#1506`).
- **`available_commands_update` (Skills):**
  - **`agy acp`:** Advertises CLI slash commands and discovered skills (`1.5.2+` changelog, `#1509`). Discovers skills from `<workspace>/.agents/skills/` (and parent dirs to repo root; legacy `.agent/skills`), `~/.gemini/config/skills/`, `~/.agents/skills/` (`1.5.16+`), `~/.gemini/antigravity-cli/skills/`, `~/.gemini/skills/`, and installed plugins (`docs/skills.md`).
  - **Registry `antigravity-acp`:** Hardcodes `available_commands_update` to built-ins (`/plan`, `/logout`, `/usage`), omitting user/workspace skills (`registry#663`), though the harness still loads `<skills>` into prompt context from `<workspace>/.agents/skills/` and `~/.gemini/config/skills/` (`#1540`). Bug `#1778` (`1.5.2`): writes `<workspace>/skills/system/run-workflow/SKILL.md` into the repo root on session start/resume.
- **`systemPrompt`:**
  - Neither advertises standard ACP `sessionCapabilities.systemPrompt`.
  - Both accept proprietary `_meta.antigravity.systemPrompt.append` on `session/new` / `session/load` / `session/resume` (`1.4.0` changelog, `#1604`, `#1505`).
  - **Caveats:** Must be re-sent on `session/resume` across process restarts (`#1505`); from `agy 1.5.17+` a non-empty append reportedly marks the session as a custom agent (`agentScript=true`, `#2037`); and certain tool-name strings such as `"tools.opencode.session_move"` inside `systemPrompt.append` trigger HTTP 429 `RESOURCE_EXHAUSTED` (`#1684`).
- **`additionalDirectories`:**
  - **`agy acp`:** Advertises `sessionCapabilities.additionalDirectories: {}` (`#1604`, `#1559`, `docs/ide/extensions/acp.md`). **Bug (`#1469`, `#1132`, `#1657`):** Workspace URIs are sorted lexicographically, so any `additionalDirectories` path sorting before `cwd` hijacks `run_command`'s working directory.
  - **Registry `antigravity-acp`:** Multi-root workspace support added in `1.5.0` changelog (exact `sessionCapabilities.additionalDirectories` wire flag unverified locally).

---

### 6. Auto-detection paths, `login_start` environment, and Provider ID unification

- **Default install locations (verified in `install.sh`, `install.ps1`, `install.cmd`, `docs/getting-started.md`, `docs/cli/troubleshooting.md`):**
  - **macOS & Linux:** `~/.local/bin/agy` (`TARGET_DIR="$HOME/.local/bin"`).
  - **Windows:** `%LOCALAPPDATA%\agy\bin\agy.exe` (`Join-Path $env:LOCALAPPDATA "agy\bin"` in `install.ps1`; `!LOCALAPPDATA!\agy\bin\agy.exe` in `install.cmd`).
  - **Auto-updater caveat:** `agy` runs a background self-updater using `~/.gemini/antigravity-cli/updater/update.lock` (`docs/cli/troubleshooting.md`) which flashes a visible console window on Windows (`#1866`). Setting `AGY_CLI_DISABLE_AUTO_UPDATE=true` (as upstream Registry PR `#795` does) disables it cleanly when Shaman spawns `agy acp`.
- **`login_start` environment variables (`src/login_start/environment.rs`):**
  - **Carry universally (non-secret location var):** Add **`GEMINI_HOME`** alongside `XDG_DATA_HOME` and `XDG_CACHE_HOME` (#908). `agy_acp_server` (and Gemini CLI) read `GEMINI_HOME` to locate config/state; it holds a path, never a secret (matching `CODEX_HOME`, `COPILOT_HOME`, `CLAUDE_CONFIG_DIR`), and is harmless for `agy` CLI (which ignores it).
  - **Warn as uncarried (`uncarried_variables` prefixes):** `AGY_`, `GEMINI_`, `GOOGLE_` (already planned in #908 + addendum) cover every documented Antigravity auth/gateway/behavior variable:
    - `AGY_ADC_AUTH`, `AGY_CLI_DISABLE_AUTO_UPDATE`, `AGY_CLI_AUTO_COMPACT_OVERRIDE`, `AGY_LLM_GATEWAY_*`, `AGY_ACP_FORCE_FILE_STORAGE`, `AGY_ACP_DEFAULT_MODEL`
    - `GEMINI_API_KEY` (also caught by `*_API_KEY`)
    - `GOOGLE_CLOUD_PROJECT`, `GOOGLE_CLOUD_QUOTA_PROJECT`, `GOOGLE_CLOUD_LOCATION`, `GOOGLE_GENAI_USE_VERTEXAI`, `GOOGLE_GEMINI_BASE_URL`, `GOOGLE_APPLICATION_CREDENTIALS`
    - Optionally add `ANTIGRAVITY_` to also catch `ANTIGRAVITY_HARNESS_PATH` / `ANTIGRAVITY_CREDENTIAL_SCOPE`.
- **Provider ID unification (`antigravity-acp` vs `agy` / `antigravity-cli`):**
  - **Do NOT unify auto-detected `agy` under Registry ID `antigravity-acp`.** They are distinct binaries with incompatible model catalogs, mode IDs (`accept-edits`/`auto`/`plan` vs `auto_edit`/`yolo`), reasoning support, skill advertisement, settings paths, and CLI flags (`--process-per-session` vs `--uid=`). Sharing `antigravity-acp` would cause Registry installation of `agy_acp_server` to silently shadow a user's far better local `agy acp` install under #908's `Manual > Registry > Auto-detected` precedence.
  - **Recommended ID for auto-detected `agy`:** **`antigravity-cli`** (display name `"Google Antigravity CLI"`) — matches open upstream Registry PR [`agentclientprotocol/registry#795`](https://github.com/agentclientprotocol/registry/pull/795) so if/when `antigravity-cli` is merged into `registry.json`, auto-detected `agy` and Registry `antigravity-cli` unify naturally (just like `opencode` and `goose`), while `antigravity-acp` remains the standalone Registry `agy_acp_server` entry. (If Shaman prefers a shorter non-Registry ID until PR `#795` merges, `agy` also avoids collision with `antigravity-acp`, at the cost of a later alias/migration if `#795` lands.)

---

## Implications for map tickets (#908–#913)

- **#908 (Dynamic Providers & `login_start`):** Add `GEMINI_HOME` to universal carried non-secret location vars; keep `AGY_`, `GEMINI_`, `GOOGLE_` (and optionally `ANTIGRAVITY_`) in `uncarried_variables`.
- **#909 (Process architecture & host capabilities) — REVISIT CANDIDATE:**
  - `agy 1.5.17+` multi-process restart hijacking (`#1872`) directly collides with Shaman's 1-process-per-session architecture whenever ≥ 2 `agy acp` processes (or a live Session + catalog probe) share `~/.gemini/antigravity-cli` — even with `--process-per-session`. Before implementation, verify whether upstream has fixed `#1872` (and `#1737` worker log storms), or plan per-session `--app-data-dir` isolation / ephemeral probe `--app-data-dir`.
  - Pass `AGY_CLI_DISABLE_AUTO_UPDATE=true` on auto-detected `agy` spawns to prevent Windows console-window flashes (`#1866`) and `update.lock` races.
  - Declining `elicitation` in cut 1 works cleanly on `agy acp 1.5.15+`; `elicitation/create` form support is a clean cut-2 candidate that maps directly onto Shaman's `Questionnaire`.
- **#910 (Registry, auto-detection, lifecycle) — FINALIZES ADDENDUM:**
  - Auto-detect `agy` under a **separate** ID (`antigravity-cli`, or `agy`) — **never** `antigravity-acp` — scanning `PATH`, `~/.local/bin/agy` (Unix), and `%LOCALAPPDATA%\agy\bin\agy.exe` (Windows), with args `["acp", "--process-per-session"]` (if Broker requires `mcpCapabilities.http` advertisement; weigh `#1737` vs `#1604` in #913) and env `AGY_CLI_DISABLE_AUTO_UPDATE=true`.
  - Expect no `session/delete` on either binary; `session/close` detaches and stops background tasks without deleting DB files.
  - Document/diagnose Registry `antigravity-acp`'s Linux glibc-only builds, 16K-page ARM64 abort (`#547`), and macOS system SOCKS proxy failure (`#1489`, worked around by `NO_PROXY=localhost,127.0.0.1,::1`).
- **#911 (Model Catalog, `configOptions`, `ApprovalPosture`):**
  - Guard against `agy_acp_server`'s `ask_question`-over-`session/request_permission` hazard under `ApprovalPosture::Acp { permissions: AllowAll }` (or note it as a known upstream `antigravity-acp` limitation while preferring `agy acp`).
  - Guard against transient `agy acp` startup probes omitting `model` (`paseo#11034`) overwriting a remembered real Model Catalog with synthetic `"default"`.
  - #911's re-apply-on-resume rule and Shaman-side in-memory `AcceptForSession` are both directly validated by `agy acp` (`#1460`, `#1897`). Never spoof `clientInfo.name`.
- **#912 (Transcript, Turns, Metering, Compaction):**
  - `supports_steer: false`, USD-only `usage_update.cost`, opportunistic `PromptResponse.usage`, and observational `compaction_update` are all validated.
  - Note two `agy acp` transcript quirks: missing `messageId` + interleaved subagent `tool_call` updates fragmenting streaming parent Messages (`#2079`), and `Created At` / `Completed At` header lines in `run_command` output (`#1506`).
- **#913 (Broker, Subagents, Sidekick, Skills, Move, Errands):**
  - **Broker (ADR-0034):** Either launch `agy acp` with `--process-per-session` so `initialize` advertises `mcpCapabilities.http: true`, or decide whether Shaman's Broker falls back to a stdio-to-HTTP bridge for agents that omit `mcpCapabilities.http` (which also covers any stdio-only Registry agent!). Keep Broker tool schemas compact (`#1530` 20k-token eager eviction) and fast (`#1746` 10 s preload deadline), and never pass `--agent` (`#1603`). Note that under `ask` posture, `agy acp` prompts permission on every Broker MCP call (`#1897`, `#1966`).
  - **Subagents / Sidekick / Errands:** Permitted under Antigravity's updated FAQ when running the unmodified harness over ACP.
  - **Skills:** Works natively on `agy acp` (`available_commands_update` + `.agents/skills/` + `~/.agents/skills/`); absent from `available_commands_update` on Registry `antigravity-acp` (`registry#663`).
  - **Move (`cwd` change):** Treat as unsupported / requiring a fresh ACP session until verified live; do not rely on `additionalDirectories` as a workaround (`#1469` lexicographic `cwd` hijack).
  - **`systemPrompt`:** Do not rely on proprietary `_meta.antigravity.systemPrompt.append` in cut 1 (non-standard, dropped on resume `#1505`, triggers `agentScript=true` `#2037`, and trips 429 keyword filters `#1684`).

---

## Not verified by live execution

Because neither `agy` nor `agy_acp_server` is installed on this host (and neither was installed locally), the following items require a brief live probe once a developer runs `agy` / `antigravity-acp`:

1. **Exact `agy acp` `1.5.21` `initialize` payload with and without `--process-per-session`:** Verified on `1.5.9`, `1.5.14`, and `1.5.20` from upstream wire captures (`#1604`, `squadroom#89`, `ohmygame-plugins#86`); confirm whether `1.5.21` changed `mcpCapabilities` or fixed `#1872` / `#1737`.
2. **Exact Registry `antigravity-acp` `1.5.2` `initialize.agentCapabilities` JSON and `PromptResponse.usage` field names:** `.protocol-matrix/latest.json` confirms `protocolVersion: 1`, `loadSession`, `sessionList`, `sessionResume`, `authMethods`, and `-32000` on `session/new`, but does not record `mcpCapabilities`, `promptCapabilities`, `sessionCapabilities.close` / `additionalDirectories`, or authenticated `PromptResponse.usage`.
3. **Unprompted `session/new` + `session/close` disk residue:** Whether an unprompted catalog probe leaves an empty `(untitled)` `.db` row in `~/.gemini/antigravity-cli/conversations/` or `<GEMINI_HOME>/antigravity-acp/` after `session/close`.
4. **Live `cwd` mutation on `session/resume` / `session/load`:** Whether `agy acp` or `agy_acp_server` accepts a different `cwd` (same-repo worktree or cross-workspace) and whether subsequent shell commands actually execute in the new `cwd`.
5. **Registry `antigravity-acp` `1.5.2` `session/request_permission` exact `optionId` strings and `toolCallId` correlation** (`KiroCrew#45322` was reported on `1.4.4`).
6. **Live `agy acp` `compaction_update` on `1.5.21`:** Confirmed absent through `1.5.20` (`#1509`); re-check on `1.5.21+`.

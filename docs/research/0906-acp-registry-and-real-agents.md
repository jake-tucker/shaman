# How the ACP Registry works and how Gemini CLI, OpenCode, and peers behave over ACP

Research for [#906](https://github.com/jake-tucker/shaman/issues/906), part of the map
[#904](https://github.com/jake-tucker/shaman/issues/904).

- **Primary sources inspected (2026-11-30):**
  - Live ACP Registry CDN manifest: `https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`
    (`etag: "3f1c51237a874b2d06720599bc7bf62f"`, `last-modified: Mon, 30 Nov 2026 08:28:17 GMT`, 75,571 bytes, 46 agents).
  - [agentclientprotocol/registry](https://github.com/agentclientprotocol/registry) at `8faada4e255fa2b44e8ac17c8b38c1247e9ae8e5`
    (`main`, 2026-11-30): `FORMAT.md`, `AUTHENTICATION.md`, `README.md`, `registry.schema.json`, `agent.schema.json`,
    `quarantine.json`, `.github/workflows/build-registry.yml`, `build_registry.py`, `registry_utils.py`, `verify_agents.py`,
    `update-versions.yml`, `github-copilot/agent.json`, and the live nightly probe report `.protocol-matrix/latest.json`
    & `.protocol-matrix/latest.md` (generated `2026-11-29T14:17:55+00:00`).
  - [google-gemini/gemini-cli](https://github.com/google-gemini/gemini-cli) at `60f8082b14ffa7f10b608270232f3f57b5abbec8`
    (`main`, Registry `0.71.1`): `docs/cli/acp-mode.md`, `packages/cli/src/acp/{acpRpcDispatcher,acpSessionManager,acpSession,acpFileSystemService,acpUtils}.ts`,
    `packages/core/src/config/storage.ts`, `packages/core/src/services/chatRecordingService.ts`, `packages/cli/package.json`.
  - [anomalyco/opencode](https://github.com/anomalyco/opencode) at `8e9826e837d498e49b725e7c35b9eefd201f1d7f`
    (`dev`, verified matching tag `v2.4.3`, Registry `2.4.3`): `packages/cli-rs/crates/acp/src/{agent,capabilities,catalog,child,compaction,config_option,error,permission,replay,service,sessions,tools,translate,turn,update}.rs`.
    *(Note: `./references/opencode` in this worktree is an uninitialized submodule, so upstream `anomalyco/opencode` was inspected directly; v2.4.3 ships the Rust `opencode-acp` crate in `packages/cli-rs/crates/acp`.)*
  - [block/goose](https://github.com/block/goose) at `61d77abc2ff9e19328e7376b29c541328663cdc1`
    (`main`, Registry `1.61.1`, `binary` peer): `crates/goose/src/acp/{server.rs,response_builder.rs}`,
    `crates/goose/src/acp/server/{new_session,load_session,extensions,config,tool_notifications,tool_calls/conversion}.rs`,
    `crates/oi-kit-provider-types/src/goose_mode.rs`.
  - [QwenLM/qwen-code](https://github.com/QwenLM/qwen-code) at `a17a2eac15c23f4ce4d93674c646800c836393d6`
    (`main`, Registry `0.29.1`, `npx` peer): `packages/cli/src/acp-integration/{acpAgent,authMethods,service/filesystem}.ts`,
    `packages/cli/src/acp-integration/session/{Session,SubAgentTracker,history-replayer,emitters/MessageEmitter,emitters/tool-call-emitter}.ts`,
    `packages/acp-bridge/src/transcript-replay.ts`, `packages/cli/package.json`.
  - [evalstate/fast-agent](https://github.com/evalstate/fast-agent) at `73a988369ffdbd5516a6f68ea961ed597de54ac6`
    (`main`, Registry `0.10.66`, `uvx` peer): `docs/docs/acp/index.md`, `publish/fast-agent-acp/pyproject.toml`,
    `src/fast_agent/acp/{server/agent_acp_server,server/mcp_server_conversion,server/prompt_flow,server/session_runtime,server/session_store,filesystem_runtime,terminal_runtime,tool_permissions,tool_progress}.py`.
- **Method.** Read the live CDN JSON, HTTP response headers, Registry build/verification scripts, the Registry's own nightly
  JSON-RPC probe outputs (`.protocol-matrix/latest.json`), and the upstream ACP server source code of all five agents. None
  of the five ACP agents were executed locally on this machine (`gemini`, `opencode`, `goose`, `qwen`, `fast-agent`, and `uvx`
  are not installed on `PATH`); probe timings and unauthenticated RPC responses come from `.protocol-matrix/latest.json`,
  and runtime behavior comes from reading the shipping source code. Unverified items are listed at the end.

---

## Surprises and blockers (heaviest first)

### Primary target: Gemini CLI (`gemini`, `0.71.1`, `npx`)

1. **No `configOptions` at all — legacy `models` and `modes` only.** `AcpSessionManager.newSession` returns `{ sessionId, modes, models }` and never sets `configOptions`, and `GeminiAgent` implements `setSessionMode` and `unstable_setSessionModel` (`session/set_model`), not `session/set_config_option` (`packages/cli/src/acp/acpSessionManager.ts:162-172`, `acpRpcDispatcher.ts:211-235`). A Shaman implementation that reads only `configOptions` will discover zero models and zero modes from Gemini CLI.
2. **Shaman Move (`cwd` change on `session/load`) fails by design.** `AcpSessionManager.loadSession` creates `new Storage(cwd)` and resolves `sessionId` inside that `cwd`'s project directory via `~/.gemini/projects.json` (`acpSessionManager.ts:212-219`, `packages/core/src/config/storage.ts:289-300`). Calling `session/load` with a moved `cwd` looks in the new project's temp `chats/` directory and cannot find the session. Gemini CLI also lacks `session/resume`, `session/list`, `session/fork`, `session/close`, and `session/delete` (`acpRpcDispatcher.ts:91-102`; `.protocol-matrix/latest.json`).
3. **Every probe `session/new` leaves a persistent `.jsonl` file on disk with no delete API.** `newSession` calls `geminiClient.startChat()`, whose `ChatRecordingService.doInitialize()` immediately creates `~/.gemini/tmp/<project>/chats/session-<timestamp>-<shortId>.jsonl` and writes the initial metadata record (`packages/core/src/services/chatRecordingService.ts:813-882`). Because Gemini CLI implements neither `session/close` nor `session/delete`, repeated Model Catalog probes in a user's workspace will pollute Gemini CLI's session history unless probed against a disposable temp `cwd` or cached aggressively.
4. **Env-var-only auth breaks on `loadSession`.** `newSession` defaults `authType` to `AuthType.USE_GEMINI` when `security.auth.selectedType` is unset in `~/.gemini/settings.json` (so `GEMINI_API_KEY` works out of the box), whereas `loadSession` calls `prepareSessionConfig`, which throws `-32000 authRequired` if `selectedType` is unset and `GOOGLE_GEMINI_BASE_URL` is unset (`acpSessionManager.ts:79-83,324-332`).
5. **No cost, no compaction updates, no subagent updates.** Gemini CLI emits `usage_update` with `{ used, size }` only (no `cost`), returns turn tokens in `PromptResponse.usage` + `_meta.quota`, and emits neither `compaction_update` nor `subagent_update` (`acpSession.ts:399-427,525-531`).
6. **`npx`-only distribution with slow cold start.** Gemini CLI has no `binary` distribution in the Registry; the Registry's nightly probe took `11.241 s` (`npx` launch + init + probes, `.protocol-matrix/latest.json`).

### Primary target: OpenCode (`opencode`, `2.4.3`, `binary`)

7. **The exact inverse of Gemini CLI: `configOptions` only, no `models`, and `session/set_model` returns `-32601 Method not found`.** `Service::new_session` returns `{ sessionId, configOptions }` with `id: "model"` (`category: "model"`, values `"<provider>/<model>"`), `id: "effort"` (`category: "thought_level"`), and `id: "mode"` (`category: "mode"`). `Agent::request` does not handle `session/set_model` (`packages/cli-rs/crates/acp/src/service.rs:120`, `config_option.rs:36-96`, `agent.rs:26-71`; confirmed in `.protocol-matrix/latest.json`). **Shaman #911 must support both `configOptions` and legacy `models`/`modes` + `session/set_model`.**
8. **OpenCode's `mode` is NOT Approval Posture.** Its `mode` options come from OpenCode's primary agents (`agent_list`, e.g., `build`, `plan`), not tool-approval levels (`catalog.rs:277-284`, `config_option.rs:81-95`). Tool approval happens only via `session/request_permission` (`once`, `always`, `reject`, `permission.rs:43-92`). Shaman #911 cannot assume ACP `mode` maps uniformly to `ApprovalPosture` across all agents (Gemini CLI, Goose, and Qwen Code use `mode` for approval posture; OpenCode and fast-agent use `mode` for agent/persona selection).
9. **`session/new` succeeds WITHOUT authentication — signed-out state only surfaces on `session/prompt`.** In the Registry's unauthenticated CI sandbox, OpenCode's `session/new` returns `success` (`.protocol-matrix/latest.json`). In OpenCode's source, `Failure::AuthRequired` (`-32000`) is raised only in `translate::failure` when a prompt turn fails with `error.type == "provider.auth"` (`translate.rs:281-285`, `error.rs:172`); if zero models are enabled, `Catalogs::read` fails with `CatalogNotReady` mapped to `-32603 Internal error` (`catalog.rs:276`, `error.rs:194-201`). **A `session/new` probe cannot reliably distinguish signed-in from signed-out OpenCode.**
10. **Move (`cwd` change on `session/load` / `session/resume`) rejects cross-project moves AND stays bound to the original directory on worktree moves.** `Service::get_session` rejects a mismatched `cwd` with `-32602 SessionDirectoryMismatch` unless the new `cwd` belongs to the same non-`"global"` git project (a worktree); even when the worktree check passes, `load_session` and `resume_session` still call `self.sessions.attach(&session, &session.location.directory.0, ...)` — keeping the original directory (`service.rs:128-129,205-206,316-338`).
11. **Probe `session/new` persists a session unless `session/close` is called.** OpenCode persists on `session_create`, tracks `unprompted` IDs, and deletes empty sessions in `session/close` (`discard_unprompted`, `service.rs:47-49,119,210-242`). Calling `session/close` (or `session/delete`) after a probe cleanly avoids disk clutter; killing the process without closing leaves empty sessions behind.
12. **Compaction and subagents require client opt-in (and subagents are vendor-custom).** Standard `compaction_update` / `compaction_summary_chunk` fire **only** when the client sends `clientCapabilities.session.compaction` (otherwise OpenCode sends `session_info_update` with `_meta["opencode/compaction"]`, `capabilities.rs:19`, `compaction.rs:52-54,128-149`). OpenCode never emits standard ACP `subagent_update`; it advertises `agentCapabilities._meta["opencode/child-session-updates"]: true` and emits custom `opencode/session/child_update` notifications when opted in (`child.rs:9-10`, `service.rs:87`).
13. **Duplicate compatibility entry in live `registry.json`.** Live `registry.json` contains **both** `opencode` and `opencode-v2` (`"OpenCode (legacy ID)"`, identical version/binaries), synthesized by `COMPATIBILITY_IDS` in `registry_utils.py:16,95-111`. Shaman should filter compatibility alias IDs out of the default Registry catalog UI.
14. **SSE MCP servers are rejected.** OpenCode advertises `mcpCapabilities: { http: true, sse: false }` and rejects non-`stdio`/non-`http` MCP servers with `-32602` (`service.rs:77,341-354`). Shaman's Broker uses `http` with custom bearer headers, which OpenCode supports (`sessions.rs:516-524`).

### Registry & Peer surprises

15. **Both `uvx` agents in the entire live Registry are quarantined (`quarantine.json`), yet still published in `registry.json`.** Out of 46 live entries, only two use `uvx`: `fast-agent` (`"fast-agent-acp wheel ships no fast_agent_acp module; launcher conflicts with fast-agent-mcp"`) and `minion-code` (`"Python dependency issue"`). `quarantine.json` skips CI auth checks and the nightly protocol matrix (`verify_agents.py:974-997`), **not** `build_registry.py` — so broken entries still ship in `registry.json`.
16. **Live `registry.json` violates its own `registry.schema.json`.** `registry.schema.json:22` specifies `"additionalProperties": false` with only `version` and `agents`, yet `build_registry.py:910` writes `"extensions": []` into live `registry.json`. Rust deserializers MUST NOT use `#[serde(deny_unknown_fields)]`.
17. **Archive integrity (`sha256`) is optional and unverified by signatures.** 106 of 143 binary targets (17 of 24 binary agents) include `sha256`; 7 binary agents omit it entirely or partially (`cortex-code`, `corust-agent`, `cursor`, `devin`, `junie`, partial on `stakpak`, `vtcode`). There are no cryptographic signatures anywhere in the Registry schema.
18. **Raw binaries, query-string download URLs, and Windows path quirks in `binary` distributions.** 10 binary targets are raw executables rather than archives — including query-string URLs (`muse-code`) and extensionless paths (`sigit`) — and `cmd` values vary across `./bin`, bare `foo.exe`, nested Windows backslash paths (`./goose-package\goose.exe`), macOS `.app` interiors (`./Applications/junie.app/Contents/MacOS/junie`), and `.cmd` shims (`./dist-package\cursor-agent.cmd`).
19. **Goose returns `-32603 Internal error` (not `-32000`) on `session/new` when unconfigured.** `configure_new_session` wraps `resolve_provider_and_model_config` with `.internal_err_ctx(...)`, so unconfigured Goose does not send `AUTH_REQUIRED` (`crates/goose/src/acp/server/new_session.rs:149-152`; `.protocol-matrix/latest.json`).
20. **None of the 5 agents expose models before `session/new`, and none emit standard `subagent_update`.** Model discovery universally requires a `session/new` call (after auth for Gemini/Qwen/Goose). Subagent activity is vendor-proprietary everywhere (OpenCode `opencode/session/child_update`, Goose `_meta.goose.subagentSessionId`, Qwen `_meta` on `tool_call`, none in Gemini or fast-agent).

---

## 1. ACP Registry schema and mechanics

### CDN URLs, variants, and caching

Published by `.github/workflows/build-registry.yml` on every push to `main` touching `*/agent.json`, `*/icon.svg`, `*.schema.json`, `quarantine.json`, or `.github/workflows/**` (`build-registry.yml:3-19,120-243`):

| URL | Purpose | `Cache-Control` |
| --- | --- | --- |
| `https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json` | Canonical public index (46 agents on 2026-11-30; excludes `github-copilot`) | `public, max-age=300` |
| `https://cdn.agentclientprotocol.com/registry/v1/latest/<id>.svg` | Per-agent monochrome SVG icon (all 46 agents have one) | `public, max-age=300` |
| `https://cdn.agentclientprotocol.com/registry/v1/latest/{registry,agent}.schema.json` | JSON Schema Draft-07 files | `public, max-age=300` |
| `https://cdn.agentclientprotocol.com/registry/v1/vYYYY.MM.DD-<shortsha>/...` | Immutable dated snapshot uploaded alongside `latest/` (`build-registry.yml:146-155`) | `public, max-age=31536000, immutable` |
| `registry-for-jetbrains.json`, `registry-for-jetbrains-preview.json`, `registry-for-jetbrains-air.json` | JetBrains-specific feeds (add `environments.node`, bundle `claude-acp` npx-only with `--hide-claude-auth`, swap `github-copilot-cli` for `github-copilot`, etc.) | `public, max-age=300` |

Live HTTP response headers observed on `GET https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json` (2026-11-30):
- Hosted on Cloudflare R2 behind Cloudflare (`server: cloudflare`, `build-registry.yml:138-165`).
- Returns `etag: "3f1c51237a874b2d06720599bc7bf62f"`, `last-modified: Mon, 30 Nov 2026 08:28:17 GMT`, `cache-control: public, max-age=300`, `access-control-allow-origin: *`.
- Every publish also creates a GitHub Release (`vYYYY.MM.DD-<shortsha>`) on `agentclientprotocol/registry` attaching all JSON feeds, schemas, and `.svg` files (`build-registry.yml:232-243`).

### Top-level and agent JSON structure

Live `registry.json` top-level shape (`build_registry.py:39,910`):
```json
{
  "version": "1.0.0",
  "agents": [ /* 46 agent objects sorted by id */ ],
  "extensions": []
}
```
Note: `registry.schema.json` declares `"additionalProperties": false` with only `version` and `agents`, omitting `extensions` — a schema bug in the upstream repo. Shaman's parser must ignore unknown fields.

Per-agent fields (`agent.schema.json:7-87`, `FORMAT.md:14-48`):
- **Required:** `id` (`^[a-z][a-z0-9-]*$`), `name` (display name), `version` (`^[0-9]+\.[0-9]+\.[0-9]+$`, strict 3-part semver; prereleases are forbidden in stable `version`), `description`, `license_url` (URI; `dimcode` is the sole schema exemption), `distribution` (object with ≥ 1 of `binary`, `npx`, `uvx`).
- **Auto-populated by build:** `icon` (`https://cdn.agentclientprotocol.com/registry/v1/latest/<id>.svg`, required `icon.svg` in repo; `build_registry.py:666-674,825-826`).
- **Optional:** `repository` (URI), `website` (URI), `authors` (`string[]`), `license` (SPDX or `"proprietary"`).
- **Stripped before publication:** `preview` (`{ version, distribution }`) is stripped from `registry.json` and only resolved into `registry-for-jetbrains-preview.json` (`FORMAT.md:97-115`, `build_registry.py:833`).

### Icons

Every published agent has a valid `icon` URL pointing to an SVG (`build_registry.py:307-445`, `FORMAT.md:132-137`):
- Validated by `validate_icon` to be valid XML with `<svg>` root, **no HTML comments**, **square 16×16** (`width`/`height` or `viewBox`), and **monochrome using `currentColor`** (only `currentColor`, `none`, or `inherit` allowed in `fill`/`stroke` attributes, inline styles, and `<style>` blocks).
- Because they are monochrome 16×16 `currentColor` SVGs, Shaman's desktop app can tint them directly to match theme foreground colors; TUI / thin Clients without SVG rendering will need a fallback glyph.

### `distribution` schemas (live breakdown across 46 agents)

Across the 46 live entries (3 agents — `claude-acp`, `kilo`, `sigit` — declare both `binary` and `npx`):

| Kind | Agents | Schema fields (`agent.schema.json:119-198`) | Live observations & edge cases |
| --- | ---: | --- | --- |
| `binary` | 24 | Map of platform key → `{ archive (URI, req), cmd (string, req), sha256? (64 hex), args? (string[]), env? (map<string,string>) }` | 8 allowed platform keys: `darwin-aarch64`, `darwin-x86_64`, `linux-aarch64`, `linux-aarch64-musl`, `linux-x86_64`, `linux-x86_64-musl`, `windows-aarch64`, `windows-x86_64`. `FORMAT.md:151-167`: on musl Linux, use `-musl` only — **do not fall back to glibc** if absent; on glibc, prefer unsuffixed. Supported archive types: `.zip`, `.tar.gz`, `.tgz`, `.tar.bz2`, `.tbz2`, or **raw binary** (`.dmg`/`.pkg`/`.deb`/`.rpm`/`.msi`/`.appimage` rejected). Live archives: `.tar.gz`, `.tar.bz2`, `.zip`, `.exe`, and 10 raw binaries (incl. query-string URLs like `muse-code` and extensionless URLs like `sigit`). `sha256` present on **106 / 143** targets (17 of 24 binary agents have full coverage; 7 omit all or some). **No cryptographic signatures.** |
| `npx` | 23 | `{ package (string, req), args? (string[]), env? (map<string,string>) }` | `package` pins an exact version matching `agent.version` (e.g., `@google/gemini-cli@0.71.1`); `@latest` is forbidden by `build_registry.py:218-226`. |
| `uvx` | 2 | `{ package (string, req), args? (string[]), env? (map<string,string>) }` | `package` pins version with either `==` (`fast-agent-acp==0.10.66`) or `@` (`minion-code@0.1.44`); `@latest` forbidden (`build_registry.py:230-242`). **Both `uvx` agents are currently in `quarantine.json`.** |

**Security note on `env`:** `registry_utils.py:30-143` explicitly sanitizes `distribution.*.env` before spawning in CI by stripping reserved env names and prefixes (`PATH`, `HOME`, `LD_*`, `DYLD_*`, `NODE_*`, `NPM_*`, `PYTHON_*`, `UV_*`, `AWS_*`, `GITHUB_*`, `SSH_*`, `SSL_CERT_*`, etc.) so a compromised manifest entry cannot hijack the dynamic linker, CA store, or package registry. Shaman #910 should adopt a similar env allow/deny policy when executing Registry-supplied `env` maps.

### Updates and version signaling

- An automated hourly GitHub Actions job (`update-versions.yml`, `README.md:39-41`) polls npm, PyPI, and GitHub Releases, updates `agent.json` manifests, runs `build_registry.py` + `verify_agents.py --auth-check`, and commits straight to `main`, triggering `build-registry.yml` to republish `latest/registry.json` + a new immutable snapshot + a GitHub Release.
- There is no separate changelog/delta feed or push mechanism. Clients detect updates by conditionally fetching `registry.json` (`If-None-Match` / `If-Modified-Since` against the 300 s CDN cache) and comparing each agent's `version` string (`X.Y.Z`) against the locally installed version. For `npx`/`uvx`, the pinned version is baked directly into `distribution.{npx,uvx}.package`; for `binary`, the archive URL and `sha256` change with `version`.

---

## 2. Native Provider overlaps and suppression

Shaman's three built-in Native Providers (`codex`, `claude`, `copilot`) correspond to **four** entries in `agentclientprotocol/registry` (three in live `registry.json`, plus one JetBrains-only entry in the repo):

| Shaman Native Provider | Registry `id` | Published in `registry.json`? | Distribution & version (2026-11-30) | Upstream repository |
| --- | --- | --- | --- | --- |
| `codex` | `codex-acp` | Yes | `npx`: `@agentclientprotocol/codex-acp@2.12.1`, `args: []` | `https://github.com/agentclientprotocol/codex-acp` |
| `claude` | `claude-acp` | Yes | `binary` (6 targets, no Windows in binary!) + `npx`: `@agentclientprotocol/claude-agent-acp@0.113.0`, `args: []` | `https://github.com/agentclientprotocol/claude-agent-acp` |
| `copilot` | `github-copilot-cli` | Yes | `npx`: `@github/copilot@1.0.117`, `args: ["--acp"]` | `https://github.com/github/copilot-cli` |
| `copilot` | `github-copilot` | **No** (in `DEFAULT_EXCLUDE_IDS`; JetBrains feeds only, `build_registry.py:832-836`) | `npx`: `@github/copilot-language-server@1.575.0`, `args: ["--acp"]` | `https://github.com/github/copilot-language-server-release` |

*(Also note `opencode-v2` in live `registry.json`: not a Native Provider overlap, but a synthesized legacy alias of `opencode` via `COMPATIBILITY_IDS` that should be suppressed from new-install UI.)*

### Recommended reliable suppression strategy

Registry IDs have already been renamed/split once (`github-copilot` → `github-copilot-cli`, `opencode-v2` → `opencode`, `kimi` → `kimi-code`). Relying on Registry ID alone is good as the primary check, but pairing it with secondary identifiers prevents regressions if the Registry adds a compatibility alias or renames an adapter:
1. **Primary (Registry feed):** Suppress exact IDs `codex-acp`, `claude-acp`, `github-copilot-cli`, and `github-copilot`.
2. **Secondary (defense-in-depth on Registry metadata):** Suppress entries whose `repository` or unversioned `npx.package` matches known Native Provider adapters (`@agentclientprotocol/codex-acp`, `@agentclientprotocol/claude-agent-acp`, `@github/copilot`, `@github/copilot-language-server`).
3. **Auto-detection on `PATH`:** Never emit ACP Providers for Native Provider executables (`codex`, `claude`, `copilot`, `codex-acp`, `claude-agent-acp`, `copilot-language-server`).
4. **Compatibility aliases:** Detect and hide Registry compatibility aliases (`opencode-v2`, or entries whose `name` ends with `(legacy ID)` / description matches the generated `"Compatibility entry for existing ..."` template) unless the user already has that ID configured.

---

## 3. Auto-detection on Windows, macOS, and Linux

### Launch patterns across the 46 live Registry entries

Inspecting all 46 entries in `registry.json` shows **no universal ACP flag or binary naming convention**:

| Pattern | Count (examples) |
| --- | --- |
| Dedicated ACP binary (`args: []`) | 9 (`claude-agent-acp`, `codex-acp`, `vibe-acp`, `amp-acp`, `corust-agent-acp`, `pi-acp`, `glm-acp-agent`, `deepagents-acp`, `sigit`) |
| `acp` subcommand (`args: ["acp"]`) | 17 (`opencode acp`, `goose acp`, `kilo acp`, `kimi acp`, `kiro-cli acp`, `cursor-agent acp`, `devin acp`, `crow-cli acp`, `stakpak acp`, `vtcode acp`, `muse acp`, `pool acp`, `bob acp`, `dimcode acp`, `minion-code acp`, `nova acp`, `minimax-code`) |
| `--acp` flag (`args: ["--acp", ...]`) | 10 (`gemini --acp`, `copilot --acp`, `qwen --acp --experimental-skills`, `cline --acp`, `auggie --acp`, `autohand --acp`, `codebuddy-code --acp`, `dirac --acp`, `qodercli --acp`, `agoragentic-mcp --acp`) |
| Bespoke subcommands / flags | 7 (`cortex acp serve`, `harn serve acp`, `junie --acp=true`, `kimchi --mode acp`, `droid exec --output-format acp-daemon`, `grok agent stdio`, `fast-agent-acp -x`) |

### Target agents when already installed on `PATH`

| Agent | Registry ID | Installed executable on `PATH` (macOS / Linux / Windows) | ACP invocation | Source |
| --- | --- | --- | --- | --- |
| **Gemini CLI** | `gemini` | `gemini` / `gemini` / `gemini.cmd` (npm global shim for `@google/gemini-cli`) | `gemini --acp` | `google-gemini/gemini-cli` `package.json` (`bin.gemini`), `docs/cli/acp-mode.md:8-12` |
| **OpenCode** | `opencode` | `opencode` / `opencode` / `opencode.exe` (often `~/.opencode/bin/opencode`, Homebrew, or npm) | `opencode acp` | `anomalyco/opencode` `registry.json` `opencode` entry, `packages/cli-rs/crates/cli/src/commands/acp.rs` |
| **Goose** | `goose` | `goose` / `goose` / `goose.exe` (often `~/.local/bin/goose`, Homebrew) | `goose acp` | `block/goose` `registry.json` `goose` entry |
| **Qwen Code** | `qwen-code` | `qwen` / `qwen` / `qwen.cmd` (npm global shim for `@qwen-code/qwen-code`) | `qwen --acp` (Registry adds `--experimental-skills`) | `QwenLM/qwen-code` `package.json` (`bin.qwen`), `registry.json` `qwen-code` entry |
| **fast-agent** | `fast-agent` | `fast-agent-acp` (or `fast-agent`) / `.exe` on Windows | `fast-agent-acp -x` (or `fast-agent serve --transport acp`) | `evalstate/fast-agent` `publish/fast-agent-acp/pyproject.toml`, `docs/docs/acp/index.md` |

### Cheap detection without spawning on startup

Yes — **startup auto-detection should do zero subprocess spawns**:
- Walk `PATH` (respecting `PATHEXT` / `.exe` / `.cmd` / `.bat` on Windows and executable permission bits on macOS/Linux, plus optionally checking standard non-`PATH` install locations like `~/.opencode/bin` and `~/.local/bin`) against a curated detection table mapping `(registry_id, candidate_exe_names, acp_args)`.
- **Why a curated mapping is required for `npx`/`uvx` agents:** Registry `npx` entries list the npm package (`@google/gemini-cli`, `@qwen-code/qwen-code`), **not** the installed CLI binary name (`gemini`, `qwen`). By contrast, `binary` entries give the executable basename in `cmd` + `args`, though some strip platform/directory prefixes (`./pool-darwin-arm64`, `./goose-package\goose.exe`).
- **Deferred validation caveat:** A `PATH` check alone cannot guarantee the installed binary is new enough to support ACP (e.g., an old `gemini` predating `--acp` or an old `opencode` v1). Because auto-detected ACP Providers start **disabled by default** (settled on #904), Shaman can detect presence cheaply via filesystem `stat` on startup and defer spawning `--version` / ACP `initialize` until the user enables or probes that Provider.
- **Windows shim gotcha:** Globally installed npm CLIs (`gemini`, `qwen`) on Windows are `.cmd` batch wrappers (`gemini.cmd`, `qwen.cmd`), not PE `.exe` binaries; spawning them directly via `std::process::Command` without resolving `.cmd` (or invoking via `cmd.exe` / resolving the underlying `node` + `.js` entrypoint) fails on Windows. Native Rust/Go binaries (`opencode.exe`, `goose.exe`) spawn directly.

---

## 4. Real agent capability matrix

All five agents below were inspected against primary source code and the Registry's 2026-11-29 `.protocol-matrix/latest.json` probe results.

| Capability | **Gemini CLI** (`gemini` `0.71.1`, `npx`) | **OpenCode** (`opencode` `2.4.3`, `binary`) | **Goose** (`goose` `1.61.1`, `binary`) | **Qwen Code** (`qwen-code` `0.29.1`, `npx`) | **fast-agent** (`fast-agent` `0.10.66`, `uvx`, *quarantined*) |
| --- | --- | --- | --- | --- | --- |
| **External auth outside ACP?** | **Yes** (`gemini` CLI OAuth in `~/.gemini/`, `GEMINI_API_KEY`, Vertex AI, or `GOOGLE_GEMINI_BASE_URL` gateway) | **Yes** (`opencode auth login` or provider env vars like `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`) | **Yes** (`goose configure` or provider env vars / config file) | **Yes** (`qwen` `/auth` / `--auth-type=openai` or `OPENAI_API_KEY` / Qwen OAuth) | **Yes** (`fast-agent.secrets.yaml`, keyring, or env vars like `HF_TOKEN`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`) |
| **`authMethods` in `initialize`** | 4 `agent` methods (`oauth-personal`, `gemini-api-key`, `vertex-ai`, `gateway`) | 1 `terminal` method (`opencode-login`, `args: ["--login"]` or `_meta.terminal-auth`: `opencode auth login`) | 1 `agent` method (`goose-provider`: "Run `goose configure`...") | 1 method (`openai`, `_meta.type: "terminal"`, `args: ["--auth-type=openai"]`; matrix sees `agent` since top-level `type` unset) | 1 `agent` method (`fast-agent-config`: set keys in `fast-agent.secrets.yaml` / env vars) |
| **Signed-out error & when it fires** | `session/new` returns **`-32000`** (`"Gemini API key is missing or not configured."`) | **`session/new` succeeds!** **`-32000`** (`"Authentication required: provider authentication required"`) fires only on **`session/prompt`** (or **`-32603`** `CatalogNotReady` if 0 enabled models) | `session/new` returns **`-32603`** (`"Internal error"`) — **not `-32000`!** | `session/new` returns **`-32000`** (`"Authentication required: Use /auth to sign in or configure a model first."`) | `session/new` succeeds; **`-32000`** `AUTH_REQUIRED` fires on **`session/prompt`** when LLM provider call fails auth |
| **Models before `session/new`?** | **No** | **No** | **No** | **No** | **No** |
| **Returned by `session/new`** | `modes` (approval modes) + `models` (legacy). **No `configOptions`!** | `configOptions` ONLY (`model`, `effort` [`thought_level`], `mode` [agent personas]). **No `models`, no `modes`!** | `modes` (approval modes) + `configOptions` (`provider`, `mode`, `model`, `thought_level`). No legacy `models`. | `models` + `modes` (approval modes) + `configOptions` (`mode`, `model`, optional `workflow_mode`, optional reasoning effort) | `modes` (defined fast-agent Agents). **No `models`, no `configOptions`!** |
| **Model / option mutation RPC** | `session/set_mode` + `session/set_model` (`unstable_setSessionModel`). **No `session/set_config_option`.** | `session/set_config_option` + `session/set_mode`. **`session/set_model` → `-32601`.** | `session/set_config_option` + `session/set_mode`. **`session/set_model` → `-32601`.** | `session/set_config_option` + `session/set_mode` + `session/set_model` (all 3!) | `session/set_mode` only. **`session/set_config_option` → `-32601`.** |
| **What `mode` means** | **Approval posture** (`default`, `autoEdit`, `yolo`, optional `plan`) | **Agent persona** (`build`, `plan`, …) — **NOT approval posture** | **Approval posture** (`auto`, `approve`, `smart_approve`) | **Approval posture** (`APPROVAL_MODES`, incl. `plan`) | **Agent persona** (configured fast-agent Agent cards) |
| **Probe speed (`.protocol-matrix` total duration)** | `11.24 s` (`npx` cold start + init + probes) | `3.24 s` (`binary` cold start + init + `session/new` + probes; catalog load polls up to 5 s on cold location) | `5.98 s` (`binary` cold start + init + probes) | `4.81 s` (`npx` cold start + init + probes) | *Not in matrix (quarantined)* |
| **Probe `session/new` leaves disk files?** | **Yes** — immediately writes `~/.gemini/tmp/<proj>/chats/session-*.jsonl`; **no `session/close` or `session/delete`** | **Yes, unless `session/close` called** — `session/close` auto-deletes unprompted sessions (`discard_unprompted`); also supports `session/delete` | **Yes** — `create_session` writes DB row immediately; supports `session/delete` (note: `session/close` detaches only, does not delete!) | Writes via `ChatRecordingService` unless `general.chatRecording: false` (unverified whether file is created before first prompt) | Lazy/on-save via `SessionManager` (generates ID in memory on `new_session`) |
| **Client `fs/*` / `terminal/*` required?** | **No.** Uses `AcpFileSystemService` only if client advertises `fs`; falls back to native FS. Never uses `terminal/*`. | **No.** Never reads `clientCapabilities.fs` or `terminal`; uses built-in tools exclusively. | **No.** Never reads `clientCapabilities.fs` or `terminal`; uses built-in extensions. | **No.** Wraps FS only if `clientCapabilities.fs` is present (with local fallback). Never uses `terminal/*`. | **No (optional).** Only injects `ACPFilesystemRuntime` / `ACPTerminalRuntime` when client advertises them (and `-x` enabled); otherwise keeps local shell/MCP tools. |
| **MCP `http` w/ bearer headers (Shaman Broker)?** | **Yes** (`mcpCapabilities: { http: true, sse: true }`; forwards all `headers` into `MCPServerConfig`) | **Yes** (`mcpCapabilities: { http: true, sse: false }`; forwards `headers` with `oauth: false`; rejects `sse`!) | **Yes** (`mcpCapabilities: { http: true }`; maps `McpServer::Http` + `headers` to `StreamableHttp`) | **Yes** (`mcpCapabilities: { http: true, sse: true }`; forwards `httpUrl` + headers) | **Yes** (`mcpCapabilities: { http: true, sse: true }` when agent supports MCP; forwards `headers`) |
| **Session persistence RPCs** | `session/load` ONLY (no `list`, `resume`, `fork`, `close`, `delete`) | `load`, `resume`, `list`, `fork`, `close`, `delete` (+ `additionalDirectories`, `_session/steering`) | `load`, `list`, `close`, `delete` (note: `fork` fails `-32603` when unconfigured; no `resume`) | `load`, `list`, `resume` (no `fork`, `close`, `delete`) | `load`, `list`, `resume` (`resume` is alias of `load`! No `fork`, `close`, `delete`) |
| **`session/load` history replay?** | **Yes** — streams `user_message_chunk`, `agent_thought_chunk`, `agent_message_chunk`, `tool_call` before response | **Yes** — paginates stored messages and streams full `session/update` notifications (incl. completed diffs & compaction) before response | **Yes** — replays visible messages, images, tool calls before response (supports custom `_meta.replayTail`) | **Yes** — `HistoryReplayer` replays history as `session/update` notifications | **Yes** — `hydrate_session_state(..., send_history_updates=True)` replays history (even on `session/resume`!) |
| **`cwd` change on load/resume (Move)?** | **Fails** — `new Storage(cwd)` scopes session lookup to `cwd`'s project hash/slug | **Same-project git worktree only, and keeps original `cwd`!** Different project/non-git → `-32602 SessionDirectoryMismatch` | **Works!** `if cwd != session.working_dir { builder.working_dir(cwd) }` updates session working dir! | **Fails** — `assertLiveSessionScope` checks `resolve(projectRoot) === resolve(cwd)` and `new SessionService(cwd)` scopes persisted lookup to `cwd` | **Fails** — rejects if `persisted_cwd != request_cwd` (`acp_load_session_cwd_mismatch` → session not found) |
| **Thoughts / reasoning (`agent_thought_chunk`)** | **Yes** (live + replay; also uses it for retry notices) | **Yes** (live + replay) | **Yes** (`SessionUpdate::AgentThoughtChunk`) | **Yes** (`MessageEmitter` with `isThought`) | **Yes** (`AgentThoughtChunk`) |
| **Tool call diffs (`type: "diff"`)** | **Yes** (`acpUtils.ts:103-117`) | **Yes** (`permission.rs:111-125`, live + replay) | **No** (`ToolCallContent::Content` text/image only) | **Yes** (`packages/acp-bridge/src/transcript-replay.ts:2613`) | **Yes** (when using `ACPFilesystemRuntime` `FileEditToolCallContent`) |
| **Tool call `locations`** | **Yes** (`invocation.toolLocations()`) | **Yes** (`tools.rs` + `permission.rs`) | **Yes** (`ToolCallLocation` from response meta or request) | **Yes** (`invocation.toolLocations()`) | **No** (not emitted in `tool_progress.py`) |
| **Permission prompts (`session/request_permission`)** | **Yes** (`allow_once`, `allow_always`, `reject_once`; tags MCP with `_meta['gemini-cli'].mcp`) | **Yes** (`once`, `always`, `reject`) | **Yes** (`allow_once`, `allow_always`, `reject_once`, `reject_always`) | **Yes** (queued `requestPermission`, incl. subagents) | **Yes** (`ToolPermissionHandler`, fail-closed deny) |
| **Image attachments (`promptCapabilities.image`)** | **Yes** (`image: true`, `audio: true`, `embeddedContext: true`) | **Yes** (`image: true`, `embeddedContext: true`) | **Yes** (`image: true`, `audio: false`, `embeddedContext: true`) | **Yes** (`image: true`, `audio: true`, `embeddedContext: true`) | **Yes** (`image: true`, `audio: false`, `embeddedContext: true`) |
| **`usage_update` (tokens & cost)** | **Tokens only** (`used`, `size`; **no `cost`**). Also `PromptResponse.usage` + `_meta.quota` | **Tokens + Cost** (`used`, `size`, `cost: { amount, currency: "USD" }` incl. subagent spend) + `PromptResponse.usage` | **Tokens + Cost** (`used`, `size`, optional `cost: { amount, currency: "USD" }`) + custom `GooseSessionUpdate::UsageUpdate` | **Tokens only** (`used`, `size`; **no `cost`**) + private `_meta.usage` | **No** (no `usage_update` emitted) |
| **`compaction_update`** | **No** | **Yes (opt-in!)** — requires `clientCapabilities.session.compaction`; otherwise `session_info_update` w/ `_meta["opencode/compaction"]` | **No** (emits custom `GooseSessionUpdate::StatusMessage` `"Context compacted..."` + post-compaction `usage_update`) | **No** (internal bridge journal compaction only) | **No** |
| **`subagent_update`** | **No** | **No** (vendor-custom `opencode/session/child_update` opt-in, else inline `_meta["opencode/child-session"]`) | **No** (vendor-custom `_meta.goose.subagentSessionId` + logger notifications) | **No** (`SubAgentTracker` emits nested `tool_call` with `subagentMeta` in `_meta`) | **No** (nests under tool call IDs) |
| **`available_commands_update`** | **Yes** (sent async after `newSession`/`loadSession`) | **Yes** (sent after response; includes commands, `compact`, and skills!) | **Yes** (`available_commands_for_working_dir`) | **Yes** | **Yes** (`_send_available_commands_update`) |

---

## 5. Per-agent primary-source notes

### Gemini CLI (`google-gemini/gemini-cli`)
- **Initialize & Auth:** Advertises `loadSession: true`, `promptCapabilities: { image: true, audio: true, embeddedContext: true }`, `mcpCapabilities: { http: true, sse: true }`, and 4 `authMethods` (`LOGIN_WITH_GOOGLE`, `USE_GEMINI`, `USE_VERTEX_AI`, `GATEWAY`; `acpRpcDispatcher.ts:47-103`). `newSession` reads `security.auth.selectedType` from `~/.gemini/settings.json` (or falls back to `GATEWAY` / `USE_GEMINI` if unset) and calls `config.refreshAuth(...)`; if `USE_GEMINI` has no API key, throws `-32000` `"Gemini API key is missing or not configured."` (`acpSessionManager.ts:79-123`).
- **Models & Modes:** `buildAvailableModels` returns Gemini aliases (`auto`, pro, flash, flash-lite, plus preview models if entitled); `buildAvailableModes` returns `default`, `autoEdit`, `yolo`, and `plan` if enabled (`acpUtils.ts:268-422`). No `configOptions` are returned.
- **MCP permission metadata:** `docs/cli/acp-mode.md:73-79` documents that `session/request_permission` attaches `toolCall._meta['gemini-cli'].mcp = { server_name, tool_name }` so Shaman can recognize its own Broker MCP server cleanly instead of parsing titles.
- **FS proxy:** `AcpFileSystemService` delegates `readTextFile`/`writeTextFile` to the client only when `clientCapabilities.fs` is present AND the path is inside `cwd` and outside `~/.gemini`; otherwise falls back to native FS (`acpFileSystemService.ts:26-87`).
- **Mode change quirk:** When `CoreEvent.ApprovalModeChanged` fires internally, Gemini CLI emits an `agent_message_chunk` with literal text `[MODE_UPDATE] <mode>` instead of `current_mode_update` (`acpSession.ts:181-191`).

### OpenCode (`anomalyco/opencode`)
- **Architecture:** As of v2.4.3, OpenCode ships a Rust binary (`packages/cli-rs/crates/acp`, crate `opencode-acp`) that talks to an OpenCode backend over its local API (`opencode_api::client::Client`).
- **Initialize & Auth:** Advertises `loadSession: true`, `mcpCapabilities: { http: true, sse: false }`, `promptCapabilities: { embeddedContext: true, image: true }`, `sessionCapabilities: { additionalDirectories, close, delete, fork, list, resume }`, `agentCapabilities._meta["opencode/child-session-updates"]: true`, and top-level `_meta.steering.supported: true` (supporting interim `_session/steering`, `service.rs:73-92`, `agent.rs:66-69`). Declares terminal auth (`opencode-login`, `opencode auth login`). `authenticate` only validates `methodId == "opencode-login"` and returns `{}` (`service.rs:95-100`).
- **Catalog & Config Options:** `Catalogs::load` polls `plugin_list` and `read` for up to 5 seconds on a cold directory while providers initialize (`catalog.rs:77-78,223-243`). Returns `configOptions` for `model`, `effort` (`category: "thought_level"`, when the model has variants), and `mode` (filtered primary agents, `config_option.rs:36-96`). Dynamically pushes `config_option_update` and `available_commands_update` (which includes built-in `compact` and OpenCode skills!) whenever the backend catalog changes (`sessions.rs:289-312`, `config_option.rs:99-119`).
- **Usage & Cost:** After a turn finishes, `Turns::send_usage_update` queries `session_get` and recursively sums `subagent_cost`, then sends `usage_update` with `{ used, size, cost: { amount, currency: "USD" } }` (`turn.rs:93-114,578-601`). `PromptResponse` also includes `usage` (`inputTokens`, `outputTokens`, `totalTokens`, `thoughtTokens`, `cachedReadTokens`, `cachedWriteTokens`, `translate.rs:310-331`).
- **Compaction:** Supports full standard ACP `compaction_update` (`in_progress`, `completed` with summary, `cancelled`, `failed`) plus streaming `compaction_summary_chunk` when the client advertises `clientCapabilities.session.compaction` (`compaction.rs:51-149`).

### Goose (`block/goose`)
- **Initialize & Auth:** Built on the Rust `agent-client-protocol` crate (`SacpAgent`). Advertises `loadSession: true`, `sessionCapabilities: { list, delete, close }`, `promptCapabilities: { image: true, audio: false, embeddedContext: true }`, `mcpCapabilities: { http: true }`, and `authMethods: [AuthMethod::Agent("goose-provider")]` (`server.rs:1805-1827`).
- **Models & Config Options:** `build_config_options` emits 4 select options: `provider`, `mode` (`GooseMode`: `auto`, `approve`, `smart_approve`), `model`, and `thought_level` (`response_builder.rs:281-334`, `crates/oi-kit-provider-types/src/goose_mode.rs:18-45`). Also returns `modes` (`SessionModeState`).
- **Move (`cwd`) support:** Unlike Gemini CLI, OpenCode, Qwen Code, and fast-agent, Goose explicitly updates `session.working_dir` when `session/load` receives a different `cwd` (`server.rs:1151-1152`)!
- **Usage & Compaction:** Emits standard `UsageUpdate` with `used`, `size`, and optional `Cost { amount, currency: "USD" }` (`server.rs:835-840,2088`). Compaction emits a Goose-custom `StatusMessage` plus a post-compaction `usage_update` (`server.rs:2209-2219`).
- **Windows distribution quirk:** No `windows-aarch64` binary in `registry.json`; `windows-x86_64` uses `"cmd": "./goose-package\\goose.exe"`.

### Qwen Code (`QwenLM/qwen-code`)
- **Initialize & Auth:** Advertises `loadSession: true`, `promptCapabilities: { image: true, audio: true, embeddedContext: true }`, `sessionCapabilities: { list, resume }`, `mcpCapabilities: { sse: true, http: true }` (`acpAgent.ts:5878-5905`). Forked/evolved from Gemini CLI's architecture, but adds `configOptions` (`mode`, `model`, optional `workflow_mode`, optional reasoning effort) alongside legacy `models` and `modes`, plus `session/set_config_option`, `unstable_listSessions`, and `unstable_resumeSession` (`acpAgent.ts:6322-6328,7278-7368,18975-19060`).
- **Signed-out behavior:** Returns `-32000` `"Authentication required: Use /auth to sign in or configure a model first."` on `session/new` (`.protocol-matrix/latest.json`).
- **Usage:** Emits standard `usage_update` with `{ used, size }` (no `cost`) on live main-session turns, specifically suppressing it for replays and subagents (`MessageEmitter.ts:326-357`).
- **Move (`cwd`):** Rejects `loadSession` with a different `cwd` on live sessions (`assertLiveSessionScope`, `acpAgent.ts:5773-5783`) and scopes persisted lookup via `new SessionService(params.cwd)` (`acpAgent.ts:6622-6626`).

### fast-agent (`evalstate/fast-agent`)
- **Registry quarantine status:** Currently listed in `quarantine.json` (`"fast-agent-acp wheel ships no fast_agent_acp module; launcher conflicts with fast-agent-mcp"`) while still present in live `registry.json` (`uvx` `fast-agent-acp==0.10.66`, `args: ["-x"]`, `env: { "FAST_AGENT_MODEL": "codexplan" }`). Note also `publish/fast-agent-acp/pyproject.toml` pins `requires-python = ">=3.12,<3.16"`.
- **Initialize & Capabilities:** Advertises `loadSession: true`, `promptCapabilities: { image: true, embeddedContext: true, audio: false }`, `mcpCapabilities: { http: true, sse: true }` (when agent supports MCP), `sessionCapabilities: { list, resume }` (`agent_acp_server.py:323-348`).
- **Models & Modes:** Returns `modes` (configured fast-agent Agents) only; `set_config_option`, `fork_session`, and `close_session` all return `-32601 Method not found` (`agent_acp_server.py:601-624,721`).
- **Client `fs`/`terminal`:** Injects `ACPTerminalRuntime` / `ACPFilesystemRuntime` only when `-x` (`_use_client_tools`) is active AND the client advertises `terminal` / `fs`; otherwise silently skips injection (`session_runtime.py:1060-1145`).
- **Session resume & Move:** `resume_session` simply delegates to `load_session` (which replays history!), and `load_session` skips any persisted session whose recorded `cwd` does not equal `request_cwd` (`session_store.py:422-432,499-520`).

---

## 6. Implications for downstream tickets (#908–#913)

- **#909 (SDK & host capabilities):** Shaman does **not** need to implement `fs/*` or `terminal/*` host callbacks for any of the 5 studied agents — all 5 work with their own built-in tools when the client advertises neither. Shaman **should** advertise `clientCapabilities.session.compaction: {}` so OpenCode emits standard `compaction_update` frames.
- **#910 (Registry, auto-detection, install, lifecycle):**
  - Parse `registry.json` permissively (ignore unknown fields like `extensions`).
  - Handle raw binaries (including query-string/extensionless URLs), `.tar.gz`/`.tar.bz2`/`.zip`, optional `sha256` (verify when present, do not fail when absent unless policy requires it), musl vs glibc Linux keys (no musl→glibc fallback), and nested/backslash Windows `cmd` paths.
  - Sanitize Registry `env` maps (mirroring `registry_utils.py`).
  - Suppress Native Provider counterparts (`codex-acp`, `claude-acp`, `github-copilot-cli`, `github-copilot`) and hide `opencode-v2` legacy compatibility alias.
  - Keep startup auto-detection spawn-free using a curated `(id, exe_names, acp_args)` map (handling Windows `.cmd` npm shims) and defer ACP verification until enablement.
  - Warn users (or flag) that `uvx` Registry entries are sparse (2/46) and both are currently quarantined upstream.
- **#911 (Model Catalog, `configOptions`, modes, `ApprovalPosture`):**
  - Must support **both** `configOptions` (OpenCode, Goose, Qwen Code) **and** legacy `models`/`modes` + `session/set_model` (Gemini CLI).
  - Must distinguish `mode` meaning approval posture (Gemini CLI, Goose, Qwen Code) from `mode` meaning agent persona (OpenCode, fast-agent) — never blindly map every `mode` option to Shaman's `ApprovalPosture`.
  - Clean up probe `session/new` calls: call `session/close` (OpenCode) or `session/delete` (Goose) when advertised; for Gemini CLI (which writes a `.jsonl` file on `newSession` and has no close/delete RPC), probe with a disposable temp `cwd` or cache catalog results carefully.
  - Expect signed-out state to surface inconsistently: `-32000` on `session/new` (Gemini, Qwen), `-32603` on `session/new` (Goose), or `-32000` only on `session/prompt` (OpenCode, fast-agent).
- **#912 (Transcript, Turns, Metering, Compaction):**
  - Support `usage_update` with optional `cost` (present on OpenCode & Goose, absent on Gemini & Qwen) plus `PromptResponse.usage` (Gemini & OpenCode).
  - Support `compaction_update` (OpenCode when opted in) with graceful degradation when absent (Gemini, Goose, Qwen, fast-agent).
  - Do not rely on standard `subagent_update` yet — none of the 5 agents emit it.
- **#913 (Broker, Subagents, Sidekick, Skills, Move, Errands):**
  - **Broker (ADR-0034):** All 5 studied agents support `http` MCP servers with custom headers (including `Authorization: Bearer ...`) — **no `stdio` shim is needed** for Gemini CLI, OpenCode, Goose, Qwen Code, or fast-agent! Never pass `sse` MCP servers (OpenCode rejects them).
  - **Move (`cwd` change):** Only **Goose** supports changing `cwd` on `session/load`. Gemini CLI, Qwen Code, and fast-agent fail on `cwd` change, and OpenCode only permits same-project worktrees while staying bound to the original directory. Move over ACP will require graceful degradation (e.g., starting a fresh session with summary/context handoff or gating Move by capability/testing).

---

## Not verified by live execution

- **Local execution of the 5 agents:** None of `gemini`, `opencode`, `goose`, `qwen`, `fast-agent`, or `uvx` were installed on this machine; findings come from live `registry.json`, `.protocol-matrix/latest.json` (2026-11-29), and upstream source code at the pinned commits above.
- **Warm-cache probe timings:** `.protocol-matrix/latest.json` measures cold-sandbox runs (`3.2 s`–`11.2 s` including `npx` resolution and multi-method probes); warm `session/new` latency for already-installed binaries/packages was not benchmarked.
- **Qwen Code `newSession` disk write before first prompt:** Confirmed `ChatRecordingService` is wired in `acpAgent.ts` and controllable via `general.chatRecording`, but did not verify line-by-line whether Qwen writes the `.jsonl` header eagerly in `newSession` (as Gemini CLI does) or lazily on first message.
- **Minion Code (`minion-code`):** Confirmed its `registry.json` `uvx` entry (`minion-code@0.1.44`, `args: ["acp"]`) and `quarantine.json` status (`"Python dependency issue"`), but did not audit its full Python source beyond distribution mechanics.

# Shaman Codebase Seams for GitHub Issues, PR Workflows, Broker Tools, and Server-Side PR Watches

_Research for wayfinder ticket #1046 (map #1043). Audited against `main` at commit `08a3a368` (`PROTOCOL_VERSION = 139`, `PROTOCOL_FLOOR = 136`, SQLite schema `20261204000000`)._

---

## Executive Summary & Key Architectural Constraints

Shaman already has mature, cross-platform, test-hardened seams for almost every layer needed by GitHub Issues, PR workflows, Broker forge tools, and server-side PR watches. Six high-leverage constraints and non-obvious findings govern the design:

1. **`Repository.origin_url` already exists and is read spawn-free on disk**, but `GitSourceControl` currently performs only read/worktree/clone/removal operations — there are **no** working-tree diff/stage/commit/push/fetch/PR-ref primitives yet, and `on_disk.rs` only inspects `[remote "origin"]` (not arbitrary remotes such as `upstream`).
2. **Never store GitHub PATs in `shaman.jsonc` (`Config Document`)**: Settings documents are plaintext JSONC (often dotfile-synced and readable by any Agent). Shaman already owns a zero-C-dependency, timeout-bounded (`BoundedCalls`) cross-platform credential store (`LoginKeychain` on macOS, `CredentialManagerStore` on Windows, `SecretServiceStore` via pure-Rust `secret-service`+`zbus` on Linux) plus `shaman-private-files` (`0o600` / protected Windows DACL) fallback — currently hardcoded to namespace `ai.shaman.server-identity` and `ItemId(Uuid)`. Generalizing that store by namespace is the idiomatic seam for GitHub PATs.
3. **`ErrandRunner` fits commit-message and PR title/description generation directly**, requiring only new `ErrandPurpose` variants and caller-side JSON schema validation + fallback. Note that `derivation.errand` is explicitly scoped in `shaman-protocol` to titles/icons/branch names (`keys::DERIVATION_ERRAND`), so forge generation should either reuse its resolved selection intentionally or declare its own key rather than silently coupling.
4. **The Broker (`rmcp` stateless streamable HTTP at `/broker`) is loopback-only (ADR-0034/0044) and evaluates `BrokerProfile` per request** (`ttl_ms = 0`, `CacheScope::Private`). New forge/PR/CI/Issue tools slot cleanly into `BrokerTool`, but `mcp.rs` currently hardcodes `open_world(false)` on all `ToolAnnotations`, and `BrokerProfile` only carries `(role, cross_workspace_subagents)` — forge availability/enablement must become part of dynamic tool gating, and cross-Origin remote calls must proxy through the Serving Server's Session API (`PeerRouteClass::Api`), never by forwarding `/broker`.
5. **Server-side PR watches conflict with current Provider-run `Watch` semantics (ADR-0030) and idle Provider shutdown (ADR-0058)**: Today's `Watch` is strictly ephemeral, in-memory, keyed by `ProviderWatchId`, dies with the Provider process, and **pins the Provider process open** against ADR-0058's 10-minute idle shutdown. Furthermore, `wake_idle_agent` (`src/provider/orchestration.rs:5985`) only cold-starts a stopped Provider connection for `owes_move_continuation` — never for ordinary Reports. Server-side PR watches should therefore follow **ADR-0102** (`compaction_wakes.rs` — durable server-owned state held outside any Provider actor, hydrating evicted trees and starting/resuming the Provider process on demand when an event fires) while either rolling up into `Monitoring` without blocking ADR-0058 idle shutdown or presenting a distinct server-watch state.
6. **Every wire change crossing a Pairing is held to ADR-0078 additive compatibility** (`PROTOCOL_FLOOR = 136`, `x-unknown-kinds` + `fallbacks.rs` + `pairing-wire.json`), and **private GitHub media cannot reuse `src/pictures` directly**: ADR-0086 explicitly forbids fetching web URLs from Agent messages, while `shaman-desktop` fetches kept image bytes strictly from its Server via `GET /v1/attachments/{id}` (`Ask::Thumbnail`) and `src/outbound_tls.rs` already provides OS-trust-store `reqwest` HTTPS for corporate proxies.

---

## Existing Workspace Dependencies Relevant to GitHub Integration

From [`Cargo.toml`](../../Cargo.toml):

| Capability | Already in Workspace | Notes |
|---|---|---|
| Outbound HTTPS + OS trust store + proxy | `reqwest 0.12.23` (`json`, `rustls-tls`, `stream`, `system-proxy`), `rustls 0.23.43`, `rustls-platform-verifier 0.7.1`, `src/outbound_tls.rs` | `platform_tls_config(target)` trusts OS root store (corporate TLS-inspecting proxies) and negotiates HTTP/1.1. Already used by `src/pricing.rs`, `src/updater/fetch.rs`, `src/provider/acp_registry/http.rs`. |
| GraphQL | **None** | GitHub GraphQL v4 is plain JSON-over-HTTPS POST to `/graphql` — can be called directly with `reqwest` + `serde_json` without adding a GraphQL client crate. |
| SQLite + Migrations | `diesel 2` (`sqlite`), `diesel_migrations 2`, `libsqlite3-sys 0.38.2` (`bundled`) | Embedded migrations in `migrations/`, dedicated writer thread (`src/storage/writer.rs`). |
| Cross-platform credential stores | macOS: `security-framework 3.7.0`, `core-foundation 0.10.1`; Windows: `windows-sys 0.61.2` (`Win32_Security_Credentials`, `Win32_Security_Authorization`); Linux: `secret-service 5.2.0` (`rt-tokio-crypto-rust`), `zbus 5.19.0`; zeroization: `zeroize 1.9.0` | Pure Rust / OS-native APIs (no `libdbus`, no `keyring` crate needed). |
| Private files | `crates/shaman-private-files` (`tempfile`, `windows-sys`) | Atomic durable replace (`0o600` Unix, protected current-user DACL Windows). |
| MCP server | `rmcp 3.4.1` (`server`, `transport-streamable-http-server`), `axum 0.8.4` | Stateless streamable HTTP at `/broker`. |
| Diffs & syntax | `similar 3.2.1`, `syntect 5.3`, `two-face 0.5`, `pulldown-cmark 0.13.4` | Used for File Change diffs (ADR-0085), Markdown parsing/rendering, and desktop `rune_kit::diff::DiffView`. |
| Images | `image 0.25` (`png`, `jpeg`, `gif`, `webp`), `ratatui-image 9.0.0` (TUI), `rune::ImageCache` (Desktop) | Strictly four admitted formats (ADR-0037/0038). |

---

## 1. Source Control & Git Layer

### Current Structure & Capabilities

**Domain definitions (`CONTEXT.md`)**: `Workspace` (L83), `Workspace Registry` (L87), `Repository` (L95), `Repository URL` (L99), `Workspace Root` (L103), `Clone` (L107), `Worktree` (L111), `Managed Worktree` (L115), `Reclaimable` / `Reclaim` (L119–123), `Checkout State` (L134). Key invariant (ADR-0023): sharing a `Repository URL` does **not** make separate clones the same `Repository` or `Workspace` — identity is `RepositoryId::from_metadata("git", &common_dir)`.

**Protocol types (`crates/shaman-protocol/src/source_control.rs`)**:
- `Repository`: holds `id: RepositoryId`, `system: String` (`"git"`), `metadata_directory: PathBuf`, `location: RepositoryLocation` (`Main { root } | Bare { root } | UnknownMain | Unknown`), `availability: SourceControlAvailability`, `capabilities: SourceControlCapabilities`, and **`origin_url: Option<String>`** (L136 — already redacted of embedded credentials via `redacted_repository_url`).
- `CheckoutSummary`: `association: CheckoutAssociation` (`id`, `repository`, `root`, `kind: Main | Linked`, `recovery_revision`, `reclaim`), `revision: Option<CheckoutRevision>` (`Branch { name, commit } | Detached { commit } | Unknown`), `availability`.

**Service & trait seam (`src/source_control.rs`)**:
- `SourceControl` trait (L289–526) wrapped by `SourceControlService` (L529), which holds per-repository async serialization locks (`mutations: Arc<Mutex<HashMap<RepositoryId, Arc<tokio::sync::Mutex<()>>>>>`, accessed via `mutation_guard` / `try_mutation_guard` at L664–689), checkout recreation `incarnations`, `SidekickWorkspace` override, and `CloneStaging`.
- Existing `SourceControl` methods:
  - `discover(&self, directory: &Path) -> ResolvedWorkspace`
  - `observe(&self, checkout: &CheckoutAssociation) -> CheckoutSummary`
  - `list_checkouts(&self, repository: &Repository) -> Result<Vec<CheckoutAssociation>, String>`
  - `plan_checkout` / `find_named_checkout` / `prepare_checkout` / `recover_checkout`
  - `inspect_removal` / `removal_branch_outcome` / `remove_checkout` / `reclaim_checkout` / `retire_preparation` / `made_checkout`
  - `clone_capability` / `clone_repository` / `settle_clones` / `sweep_abandoned_clones`

**`GitSourceControl` (`src/source_control/git.rs` + submodules)**:
- **Subprocess runner (`git.rs:392–488`)**: runs `git -C <dir> ...` inside an isolated process tree (`crate::process_tree::output`) with `GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0`, ambient `GIT_*` overrides stripped, `timeout` (5s default) for reads, `mutation_timeout` (120s default) for mutations, and automatic credential redaction in logs (`Shown`, `without_credentials`).
- **Spawn-free fast path (`src/source_control/git/on_disk.rs`)**: reads `.git/HEAD`, loose refs, cached `packed-refs` (validated by mtime/size/inode `Stamp`), `worktrees/*/gitdir`, and `config` directly without spawning Git — declining to `GitSourceControl` subprocesses whenever reftables, `includeIf`, `url.*.insteadOf`, or per-worktree config appear.
  - **`origin_url` resolution (`on_disk.rs:200–222`, `git.rs:1145–1156`)**: parses `[remote "origin"]` on disk and falls back to `git remote get-url origin`, redacting embedded credentials. **Limitation**: only `origin` is read today; fork workflows that push to `origin` and open PRs against `upstream` (or have a non-`origin` GitHub remote) will need a multi-remote reader (`git remote -v` / `on_disk` remote map).
- **Managed Worktree naming, preparation, recovery, removal**:
  - `src/source_control/naming.rs`: `BRANCH_PREFIX = "feature/"`, `MAX_WORDS = 5`, `MAX_CHARS = 32`, `NAME_ATTEMPTS = 32`, `name_fragment`, `proposed_fragment`, `numbered`, `without_bound_spans`, Windows reserved device-name escaping.
  - `src/source_control/git/branches.rs`: `branch_names` (`for-each-ref refs/heads/`), `managed_branch`, `conflicting` (`CaseVariant`, `Beneath`, `Encloses`).
  - `src/source_control/git/preparation.rs`: atomic dual-ref claim (`refs/heads/<branch>` + `refs/shaman/preparations/<id>` via `git update-ref --stdin`), BLAKE3 provenance token in reflog + registration marker (`shaman-preparation`), **`branch.<name>.shaman-base` and `branch.<name>.shaman-base-branch` recorded in local git config** (`L69–93`), `shaman-managed` marker (ADR-0062), `.git/info/exclude` entry for `/.worktrees/`.
  - `src/source_control/git/named.rs`: `find_named_checkout` resolves `.worktrees/<name>` into `Create | Reuse | Recover` (used by brokered Subagents' explicit `worktree` param).
  - `src/source_control/git/recovery.rs`: recreates reclaimed linked worktrees from retained branch/detached commit.
  - `src/source_control/git/removal.rs`: `inspect_linked_removal` runs `git status --porcelain=v1 -z --untracked-files=all --ignored=matching` + `git ls-files --stage -z` (submodules), and `branch_outcome` uses `git merge-base --is-ancestor` against `shaman-base-branch` or `refs/remotes/*`.
  - `src/source_control/git/cloning.rs`: atomic hidden staging directory (`.<name>.shaman-clone-<8hex>`), `protocol.ext.allow=never`, `GIT_ALLOW_PROTOCOL=file:git:http:https:ssh`, non-interactive SSH wrapper (`unasking_ssh`), durable `clone_staging` SQLite records swept on restart.
- **Checkout observation loop (`src/sessions/checkouts.rs`)**: one bounded poll loop per Server while any catalog subscriber is active; reads every Worktree of every known Repository once per poll and publishes `SessionCatalogChange::CheckoutStateChanged` (`crates/shaman-protocol/src/lib.rs:6400`). **Note**: `CheckoutSummary` currently carries only branch/detached commit + availability — it has no dirty/ahead/behind counts or PR association.
- **Workspace Registry (`src/sessions/workspaces.rs`, ADR-0051/0052)**: persisted in SQLite `workspaces` table (`id`, `icon`, `description`, `description_set`, `path`, `provenance`, `presentation`). Note that `presented_repository` (L32–64) sets `origin_url: None` until `SourceControl::discover` actually reads the Repository after startup.

### Gap Analysis: Git Operations Needed for GitHub / PR Workflows

| Needed Capability | Status in `src/source_control/**` | Recommended Seam / Extension |
|---|---|---|
| Remote URL resolution (`owner/repo`, GitHub host) | `Repository.origin_url` exists for `origin` only | Add `list_remotes(&self, repo) -> Vec<GitRemote>` (reading `origin`, `upstream`, etc., push/fetch URLs) + pure URL parser for HTTPS/SSH/GHE host + `owner/repo`. Keep `Repository` identity untouched (ADR-0023). |
| Working-tree status & diff (for commit/PR generation & dirty badges) | Only `inspect_linked_removal` runs `git status --porcelain=v1 -z` (for linked worktrees only, with `--ignored=matching`) | Add lightweight `working_tree_status(root)` (`git status --porcelain=v2 --branch -z`, giving ahead/behind + upstream + staged/unstaged/untracked) and `diff_text(root, scope)` (`git diff` / `git diff --cached` / `git diff <base>...HEAD`, byte-capped for Errands). |
| Stacked git actions (stage, commit, push, create/switch branch) | **Absent** (no `add`, `commit`, `push`, `checkout`, `switch`, `fetch`) | Add explicit mutating operations on `SourceControl` / `GitSourceControl` serialized under `SourceControlService::mutation_guard(&repo.id)`, reusing `unasking_ssh` + `GIT_TERMINAL_PROMPT=0` + credential redaction. Note `branch.<name>.shaman-base-branch` is already stored for Managed Worktrees and gives the default PR base branch for free! |
| Fork PR checkout (`refs/pull/<n>/head`) | **Absent** (`find_named_checkout` / `plan_checkout` only branch from local `HEAD` commit) | Add `fetch_ref(repo, remote, refspec)` (`git fetch <remote> +refs/pull/<n>/head:refs/remotes/<remote>/pr/<n>` or local branch) and extend `prepare_checkout` / a `prepare_pr_checkout` plan variant so a Managed Worktree can be materialized from a fetched PR commit/branch (handling fork read-only vs maintainer push remote cleanly). |
| Branch-to-PR status tracking | **Absent** (`CheckoutSummary` carries branch/commit only) | Do **not** bloat `CheckoutSummary` with network-polled GitHub state inside the fast local disk poll loop (`src/sessions/checkouts.rs`). Instead, keep a separate Server-owned forge cache keyed by `(RepositoryId, branch)` / `(host, owner, repo, pr_number)` that reacts to `CheckoutStateChanged` branch changes and pushes additive SSE events. |

---

## 2. Settings, Config Documents & Cross-Platform Secret Storage

### Settings Declaration & Config Documents

- **Two-half compile-time schema** (`AGENTS.md`, `CONTEXT.md` L638–648):
  1. **Client-visible half**: `SCHEMA` in `crates/shaman-protocol/src/settings.rs` declares `SettingDescriptor` (`key`, `label`, `description`, `group: SettingGroup`, `scope: SettingScope`, `sidekick: SidekickAccess`, `values: SettingValues`, `reset: SettingMutation`).
     - Existing `SettingGroup::ALL` (L130): `Appearance`, `General`, `Transcript`, `Providers`, `SourceControl`, `Orchestration`, `Experimental`. GitHub non-secret preferences (e.g., default PR draft mode, polling cadence, GitHub Enterprise host) fit under `SourceControl` or a new `Integrations`/`GitHub` group.
     - Existing `SettingChoiceSurface` (L293): `AgentSelection`, `Numeric`, `Theme`, `TextList`. **There is currently no single-line free-text or masked-secret editor surface in `SettingChoiceSurface`**.
     - `SidekickAccess` (L182): `ReadAndChange`, `ReadOnly { why }`, `Hidden`.
  2. **Server-only half**: `server_declaration` in `src/settings.rs:155` exhaustively matches every `SettingMutation` variant and declares `outside_edit: OutsideEdit` (`AtNextStart` vs `Followed`) + `apply: fn(&mut EffectiveSettings, &Value) -> Applied`.
- **Config Documents (`src/settings.rs`, ADR-0067)**:
  - Stored under config root as `shaman.jsonc` (`PRIMARY_CONFIG_FILE`) or `shaman.json` (`FALLBACK_CONFIG_FILE`).
  - Edits go through `jsonc-parser` CST format-preserving edits, written exclusively by the Server.
  - **Outside-edit security invariant (ADR-0067)**: Every Setting defaults to `OutsideEdit::AtNextStart` (except `serving.relays`) because Agents run as the OS user and can write `shaman.jsonc`. Any new GitHub Setting that widens network targets or automation (e.g., GHE base URL, auto-wake watches, auto-push) **must** declare `OutsideEdit::AtNextStart` and `SidekickAccess::ReadOnly` or `Hidden`.
  - **Diagnostics log keys, never values** (ADR-0067 L32), and `src/serving.rs:2398` classifies `POST /v1/settings` as `PeerRouteClass::Administration` (refused to paired Peers).

### Cross-Platform Secret Storage for GitHub PATs

**Why GitHub PATs must NOT live in `shaman.jsonc`**:
1. ADR-0096 (L16) explicitly rejects storing machine-local security state in `shaman.jsonc` because users sync dotfiles across machines.
2. `shaman.jsonc` is plaintext on disk with normal user permissions, readable by any Agent/tool, and parsed by the Config Document loader/watcher.
3. Settings snapshots (`SettingsSnapshot`) are sent to every attached Client on `/v1/events`.

**Shaman's existing secret-storage stack (ADR-0050, ADR-0096, ADR-0097)**:
1. **Platform credential store (`src/serving/identity_store.rs`)**:
   - Trait `IdentityStore: Send + Sync` (`put`, `get`, `delete`) keyed by `ItemId(Uuid)` + human-readable `label`, returning `Result<Stored, StoreUnavailable>`.
   - Wrapped by **`BoundedCalls`** (`L177–261`, `CALLS_AT_ONCE = 4`): spawns a dedicated OS thread per call with a timeout + `abandoned` cleanup hook so a locked keychain or hanging D-Bus prompt can never stall the Tokio runtime.
   - **macOS (`src/serving/identity_store/login_keychain.rs`)**: `LoginKeychain` using `security-framework` + `core-foundation` generic passwords in `login.keychain` (`SERVICE = "ai.shaman.server-identity"`). Checks `SecKeychainGetStatus` (`kSecUnlockStateStatus`) before and after a `NoSuchItem` search so a locked keychain never masquerades as "token deleted". Release builds are Developer-ID-signed under `ai.shaman.cli` (ADR-0050/0083/0096) so upgrades do not re-prompt Keychain Access; debug builds default to file storage to avoid per-build hash prompts.
   - **Windows (`src/serving/identity_store/credential_manager_store.rs`)**: `CredentialManagerStore` using `windows-sys` `CredWriteW` / `CredReadW` / `CredDeleteW`, `CRED_TYPE_GENERIC`, `CRED_PERSIST_LOCAL_MACHINE`, `TARGET_PREFIX = "ai.shaman.server-identity/"`, `BLOB_LIMIT = 2560` bytes (plenty for any GitHub classic/fine-grained PAT), and explicit `zeroize()` on `ReadCredential::drop`.
   - **Linux (`src/serving/identity_store/secret_service_store.rs`)**: `SecretServiceStore` using pure-Rust `secret-service` + `zbus` over Unix-socket D-Bus (`EncryptionType::Dh`, `APPLICATION = ("application", "ai.shaman.server-identity")`, `GIVE_UP_AFTER = 30s`). Never prompts to unlock locked collections; fails cleanly to `StoreUnavailable` on headless/container Linux.
2. **Owner-only private file fallback (`crates/shaman-private-files/src/lib.rs`)**:
   - `replace_private_file(path, contents)`: writes `.replacing-*.tmp` in the target directory, applies `protect_current_user_file` (`0o600` on Unix; protected `D:P(A;;FA;;;{current_user_sid})` DACL on Windows), calls `sync_all()`, and atomically renames (`persist` + dir `sync_all` on Unix; `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH` on Windows).
   - Used for runtime tokens, peer records, and ADR-0050/0096 fallback key files in `data_dir`.
3. **Hardware keys (ADR-0096/0097)**: Non-exportable Secure Enclave / TPM 2.0 keys are **signing-only** (ECDSA P-256) and cannot hold arbitrary bearer strings like GitHub PATs. PATs therefore belong in the **ADR-0050 tier**: platform credential store first, with explicit/warned owner-only file fallback (`shaman-private-files`) on headless Linux/containers/debug builds, plus a UUID-keyed marker file in `data_dir` (e.g. `github-accounts.json` storing non-secret metadata: host, login, scopes, token storage tier, `ItemId`) so deleting or moving `data_dir` stays isolated per Channel/data-dir and never sends the raw PAT over `SettingsSnapshot`.

**Recommended seam**:
- Extract/generalize `src/serving/identity_store` into a reusable `SecretStore` parameterized by `namespace` (e.g., `"ai.shaman.server-identity"` vs `"ai.shaman.github-token"`), reusing `LoginKeychain`, `CredentialManagerStore`, `SecretServiceStore`, `BoundedCalls`, and `Zeroizing<Vec<u8>>`.
- Manage PATs via dedicated local-only administration routes (e.g., `/v1/github/auth` or `/v1/forge/tokens`, classified `PeerRouteClass::Administration` in `src/serving.rs:2393` and never exposed to Sidekick Tools), exposing only redacted status (`connected`, `host`, `login`, `token_prefix`/last-4, `storage_tier`) to the Settings UI.

---

## 3. Errands (`src/errands.rs`, ADR-0011 & ADR-0057)

### How `ErrandRunner` Works Today

- **Core abstraction (`src/errands.rs`)**:
  - `ProviderErrand { prompt: String, schema: Value, selection: AgentSelection, execution_directory: PathBuf }` — one prompt in, one JSON reply shaped by `schema`, **carrying no Tools**, **never handed the Broker**, belonging to **no Session**, appearing in **no Transcript**, and **never a Turn** (ADR-0011).
  - `ErrandRunner::run(purpose: ErrandPurpose, errand: ProviderErrand) -> Result<Value, ErrandFailure>` (`L205–256`):
    - Looks up `ProviderRuntime` in `ProviderRegistry` and holds a runtime lease (`self.registry.lease(&runtime)`).
    - Re-checks `runtime.is_enabled(&self.settings.borrow().settings)` at run time — **never falls back to another Provider** if the chosen Provider is disabled or not hosted (`ErrandFailure::ProviderDisabled` / `ProviderNotHosted`).
    - Races `runtime.run_errand(errand)` against `self.timeout` (`DEFAULT_ERRAND_TIMEOUT = 30s`, or narrower via `runner.within(limit)`, e.g. `DEFAULT_WORKTREE_NAMING_TIMEOUT = 8s`) and `wait_for_shutdown`.
  - **Provider execution strategies (ADR-0011/0057)**:
    - **Claude**: `claude -p` (one-shot print mode, parses `usage` + `total_cost_usd` as `Reported` cost, validates structured output).
    - **Codex**: `codex exec --ephemeral` with JSON events + output file (`turn.completed` usage priced from in-hand models.dev table as `Estimated` cost).
    - **Copilot**: ephemeral Provider-side session started and discarded, collecting `assistant.usage` events priced from in-hand Copilot catalog as `Reported` cost.
    - **ACP (`src/provider/acp/errand.rs`)**: runs via ACP harness without user-only mode options.
- **Model selection (`src/model_catalog.rs:546,774,1196`, `src/sessions/title.rs:663–691`)**:
  - `ErrandAt::Provider(provider_id)` uses `runtime.errand_selection()` (each Provider's cheap/fast default), while `ErrandAt::Selection(pinned)` uses a pinned `AgentSelection` (e.g., from `derivation.errand`).
  - `ModelCatalogService::resolved_errand_selection(provider, pinned)` validates against the live catalog, strips user-only options (such as `RoutingTier` or ACP mode — `CONTEXT.md` L40, L44), and falls back to the Provider's default model if the declared/pinned model disappeared.
- **Usage & cost recording (ADR-0057, `src/storage/errand_table.rs`, `migrations/20261029000000_record_errands/up.sql`)**:
  - `Reached` RAII guard (`src/errands.rs:270–306`) guarantees every Errand that reached a Provider is recorded asynchronously via `ErrandLedger` into SQLite `errands (id, purpose, provider, model, began_at, ended_at, outcome, usage, cost_nano_usd, cost_basis)` — even on failure, timeout, shutdown, or caller future drop (`Abandoned`).
  - `Usage Metrics` and `Insights` automatically roll up all `errands` rows under the reserved `Errands` key (`CONTEXT.md` L219–223), regardless of `ErrandPurpose`.
- **Schema contract (ADR-0011 L11)**: the JSON schema is a **request, not a guarantee** — callers must parse/validate the returned `Value` themselves and always hold a deterministic fallback.

### Fitting Commit Message & PR Title/Description Generation

1. **Add `ErrandPurpose` variants** (`src/errands.rs:74`): e.g., `CommitMessage` and `PullRequestDraft` (serialized via `#[serde(rename_all = "snake_case")]` into the existing `errands.purpose TEXT` column — **zero SQLite migration needed**).
2. **Selection policy**:
   - Note the comment on `keys::DERIVATION_ERRAND` (`crates/shaman-protocol/src/settings.rs:53–56`): *"Scoped to Titles and Icons alone rather than Errand-wide, so a compaction Errand arriving later gets its own key and turning these off can never silently disable work that has nothing to do with them."*
   - Therefore, commit/PR generation should **not** be disabled when `derivation.errand = "off"`. Instead, resolve `ErrandAt::Provider(session_or_landing_provider)` via `ModelCatalogService::resolved_errand_selection` (with optional dedicated setting later if users want a separate generation model, or falling back to any enabled available Provider when triggered from a workspace view with no active Session).
3. **Timeouts & fallbacks**:
   - Because commit/PR generation is user-triggered (like `TitleProposal`), use `DEFAULT_ERRAND_TIMEOUT` (30s) with caller-side cancellation (aborting the request automatically records `ErrandOutcome::Abandoned` via `Reached::drop`).
   - Deterministic fallback if the Errand fails/times out/returns malformed JSON: derive commit subject from branch name / changed file summary, and PR title/body from commit log (`git log <base>..HEAD`).
   - Bound diff/log input size before constructing `ProviderErrand.prompt` so large diffs do not blow small errand-model context windows.

---

## 4. Broker (MCP) & Caller Gating

### Current Architecture (`src/broker.rs`, `src/broker/**`, ADR-0034/0042/0043/0044/0094/0095)

- **Transport & Auth (`src/broker/mcp.rs`, `src/broker/access.rs`)**:
  - Mounted on the loopback Axum router alone at `BROKER_PATH = "/broker"` (`is_broker_path` -> `PeerRouteClass::LoopbackOnly` in `src/serving.rs:2420`). Never forwarded to paired Peers (ADR-0044).
  - Uses `rmcp::transport::streamable_http_server::StreamableHttpService` with `NeverSessionManager` (fully stateless per HTTP POST; `with_json_response(true)`, upgrading to SSE only when a tool calls `context.peer.notify_progress`).
  - Each Provider start mints a 244-bit hex `BrokerToken` inside a `BrokerGrant` held for the life of that Provider connection.
  - `BROKER_CALL_TIMEOUT_MS = 900_000` (15 minutes) is passed to Claude/Codex/Copilot harnesses.
  - Native Subagents riding their parent's connection (Codex `_meta.threadId`) are narrowed via `BrokerCaller::attributed` (`access.rs:387`), automatically stripping `Sidekick` role.
- **Caller roles & dynamic gating (`src/broker/access.rs:93–193`, `src/broker/tools.rs:70–313`)**:
  - `BrokerRole`:
    - `Agent`: ordinary workspace Session or local Subagent (including a Sidekick's Subagents).
    - `Sidekick`: top-level Session in the `SidekickWorkspace` (determined solely by `sidekick.is_sidekicks(session)`).
    - `PeersSubagent`: remote brokered Subagent spawned on this Serving Server by a paired Peer (never offered `list_remotes` or `origin`, preventing two-hop remote-of-remote — ADR-0095).
  - `BrokerProfile { role, cross_workspace_subagents }` is computed **fresh on every `tools/list` and `tools/call`** (`mcp.rs:272,305`).
  - `tools/list` returns `.with_ttl_ms(0).with_cache_scope(CacheScope::Private)` (`mcp.rs:278–279`) so harnesses supporting MCP 2026-07-28 cache hints (like Claude) always refresh per caller.
  - Calling an unoffered tool returns `ErrorData::invalid_params("The Broker offers no Tool named ...")` — disclosing nothing about hidden tools (ADR-0042).
  - Currently 26 variants in `BrokerTool::ALL` (`tools.rs:132`): 9 agent-wide (`ListProviders`..`MoveSession`, with `ListRemotes` gated by `reaches_remotes()`) and 17 Sidekick-only (`ListSessions`..`ForgetMemory`).
- **Remote `origin` routing (`src/broker/tools/origins.rs`, ADR-0044)**:
  - Tools opting in via `BrokerTool::takes_origin()` / `takes_origin_from(profile)` accept an optional `origin` string (`Outlook::Local`, `Outlook::Remote(name)`, or `Origins::Everywhere` for listings).
  - **No Broker forwarding**: the local Server translates the Broker call into an ordinary `SessionOperations` call proxied over the Pairing TLS connection to the Remote's `/v1/...` Session API. Refusals preserve uncertainty semantics (`may_have_acted()`).
- **Instruction injection (`src/broker/instructions.rs`, `src/broker/access.rs:258–318`)**:
  - `BrokerHandoff::instruction_note(tool_name)` builds a single-line prompt note tailored to `(profile, memories, roots, own_session, native_subagents)` and mapped through each harness's MCP tool naming prefix (`mcp__shaman__` for Claude/Codex, `shaman-` for Copilot, bare names for ACP `initialize.instructions` via `McpInstructions::Note`).
  - `delegation_note` (`L173`) and `sidekick_note` (`L236`) dynamically enumerate tools from `BrokerTool::offered_to(profile)` — **however**, note that `BrokerHandoff` captures `profile` at Provider start time, while `tools/list` re-reads live settings on each request.
- **Transcript recording hooks (`src/broker.rs:68,125`)**:
  - `tool_is_recorded_by_its_row(name)` suppresses duplicate Tool Call rows only for `SpawnSubagent | SendToSubagent | StopSubagent`; all other Broker tools (including future PR/Issue/CI tools) record normally as `ToolCall` Activities in the Transcript.
  - `recorded_tool_arguments(name, args)` provides a centralized hook to redact or trim arguments before Transcript persistence.

### Plugging In GitHub PR / CI / Issue Tool Groups

1. **Extend `BrokerProfile` for forge availability**: add e.g. `github_configured: bool` (and/or workspace-scoped repo resolution) read dynamically per request in `BrokerTools::profile(caller)` so GitHub tools are only listed/callable when GitHub auth is configured (and respect any future enablement Setting).
2. **Caller gating**:
   - Workspace `Agent` and `PeersSubagent` (working inside a Repository with a GitHub remote): read/comment/status/CI-log/PR-create/issue-read tools scoped by default to the caller's Session Repository (with optional explicit `repo` or `workspace_id` where permitted).
   - `Sidekick`: cross-workspace and cross-Origin (`origin` parameter) GitHub triage/PR/issue tools, respecting ADR-0043's safety boundary (e.g., whether destructive/external-irreversible actions like merging a PR or closing/deleting issues require confirmation or stay read/draft-only for Sidekick).
   - **Important `ToolAnnotations` fix (`src/broker/mcp.rs:172–176`)**: currently `described()` hardcodes `.open_world(false)`. Add `BrokerTool::is_open_world(self) -> bool` (and optionally `is_destructive(self)`) so GitHub API tools accurately advertise `open_world(true)` to MCP harnesses.
   - **No Approval bypass surprise**: `CONTEXT.md` L271 states *"a Broker Tool never asks an Approval"*. Because Broker tools bypass Provider Approvals, any Broker tool that mutates external GitHub state (merge PR, force-push, post public review/comment, close issue) must carefully consider whether it is allowed under the Session's posture or gated by explicit user settings/scope!
3. **Instruction injection**: update `src/broker/instructions.rs` (`note_for`) and `src/broker/mcp.rs` (`INSTRUCTIONS`) to add a brief, conditional sentence naming the forge tool group only when offered (avoiding instruction bloat when GitHub is unconfigured), and check whether `refresh_for` needs updates when GitHub auth changes mid-session.
4. **Remote `origin` routing for forge tools**: if a Sidekick or cross-workspace Agent asks about a PR/branch on a Remote (`origin`), either:
   - Execute GitHub API calls from the local Server using the Remote's reported `Repository.origin_url` + branch (no PAT needed on the Remote!), **or**
   - Proxy git-dependent operations (like branch status / push / PR checkout) through additive `PeerRouteClass::Api` routes on the Remote's Session API (never forwarding `/broker`, per ADR-0044).

---

## 5. Watches, Monitoring, SQLite & Pairing Wire

### Current `Watch`, `Monitoring`, Idle Shutdown & Continuation Wakeups

| Mechanism | Primary Source | Exact Current Behavior |
|---|---|---|
| **Watch & Monitoring** | `src/sessions/watches.rs`, `src/sessions/projection.rs:363–413,567–594`, ADR-0030 | `LiveWatch { description, started_at, sidekicks, delegators }` lives strictly in memory on `SessionRecord.watches: HashMap<ProviderWatchId, LiveWatch>`. `subtree_liveness` derives `monitoring_since` when `working_since.is_none()` and any watch exists in the subtree (or remote Subagent subtree). `reconcile_liveness` emits `SessionChange::SessionMonitoringChanged` + `SessionWatchesChanged` and `SessionCatalogChange::MonitoringChanged`. |
| **Housekeeping protection** | `src/sessions/checkouts.rs:10–40`, ADR-0030 L18 | `CheckoutActivity::unfinished()` checks `working != 0 \|\| monitoring != 0 \|\| pending_moves != 0`, blocking Managed Worktree Reclaim and auto-settle while Monitoring. |
| **Process loss & restart** | `src/sessions/watches.rs:207–233`, ADR-0030 L16 | `lose_watches(owner)` clears all watches on the actor subtree when the Provider process closes; nothing is persisted in SQLite, so zero Sessions are Monitoring after a Server restart. |
| **Interrupting Monitoring** | `src/sessions/watches.rs:105–129`, `CONTEXT.md` L167 | Interrupting a Monitoring Session collects `live_watches(session_id)` across `actor_subtree`, asks the Provider to stop them without prompting, and leaves the Session idle with no Turn to settle. |
| **Idle Provider shutdown** | `src/provider/orchestration.rs:3418,3837`, `src/server.rs:241`, ADR-0058 | Claude and Codex (`launches_a_process_per_session() == true`) stop their idle OS process after `provider_idle_shutdown` (default 10 min) **only when nothing is owed** — live `record.watches`, owed Reports, open Interventions, or active Subagents all block shutdown. |
| **Continuation wakeups** | `src/provider/orchestration.rs:5985–6080` (`wake_idle_agent`), `src/sessions/settlement.rs:223` (`begin_continuation`), ADR-0035, ADR-0059 | When a Report arrives for an idle Session, `wake_idle_agent` checks `let opens_a_connection = sessions.owes_move_continuation(session_id)`. If `provider.is_none() && !opens_a_connection`, it returns `AgentWake::Waiting` (it does **not** cold-start a stopped Provider process for ordinary Subagent/Sidekick Reports!). Only a `Move` continuation cold-starts via `lease_worktree` + `connector.open` + `sessions.begin_report_continuation`. |
| **Evicted-tree / actorless wake** | `src/provider/orchestration/compaction_wakes.rs`, ADR-0102 | **Crucial precedent**: `hold_scheduled_compaction_wakes` holds timers outside any Provider actor, lets idle processes stop (ADR-0058) and trees evict (ADR-0022), persists due timestamps in SQLite, and when a wake fires calls `sessions.hydrate(session_id).await` → `orchestrator.resolve_runtime(session_id)` → `orchestrator.get_or_spawn_actor_commands(session_id, runtime)`. |

### Architectural Implications for Server-Side PR Watches

A GitHub PR watch (waiting for CI checks to pass/fail, new review comments, or merge conflicts) differs fundamentally from a Provider-run `Watch`:
- **Must survive ADR-0058 idle shutdown, ADR-0022 tree eviction, and Server restarts**: A PR can stay open for hours or days. Storing PR watches in `record.watches` (or treating them as Provider-run watches that block ADR-0058) would pin `claude` / `codex` OS processes open and re-introduce the macOS 256-FD exhaustion bug (#587).
- **Recommended design**:
  1. **Persist PR watches in SQLite** (new Diesel migration, e.g., `github_watches` table keyed by watch id / `session_id`, storing repo, PR number, subscribed triggers, last-seen ETag/check-state/comment cursor, `started_at`, `active` state) and run a dedicated Server-owned poller loop outside any Provider actor (mirroring `compaction_wakes.rs` / ADR-0102).
  2. **Separate "process-bound Provider Watch" from "Server-owned Watch"** in `SessionStoreState`:
     - Both can contribute to `SessionSummary.monitoring_since` and `SessionSnapshot.watches` (so Sidebar Rail, `Monitoring` Standing, auto-settle suppression, and Worktree Reclaim protection all work seamlessly), **OR** keep a clean distinction in `SessionStoreState` so `provider_idle_shutdown` and `lose_watches(owner)` **only** inspect Provider-run watches while `subtree_liveness` + `interrupt` inspect both!
     - Interrupting a Monitoring Session (`POST /v1/sessions/{id}/interrupt`) should also cancel/deactivate active server-side PR watches for that Session (or provide an explicit watch cancel action) so a user is never stuck in permanent `Monitoring`.
  3. **Cold-waking an idle/evicted Session on PR event**:
     - When the PR poller detects a matching event, record a durable pending wakeup/report for `session_id`, hydrate the tree if deferred (`sessions.hydrate(session_id).await`), spawn/obtain the actor (`get_or_spawn_actor_commands`), and allow `wake_idle_agent` to set `opens_a_connection = true` for server-watch wakes (just as `owes_move_continuation` does today), re-leasing the Worktree (recovering it if Reclaimed!), resuming the Provider from `provider_resume_states`, and beginning a Continuation Turn (`begin_report_continuation`) with a structured Watch/Forge event Activity or input!
     - Check `runtime.is_enabled` and handle Provider disabled / deleted Session gracefully (cancel or mark watch failed rather than spinning).

### SQLite Migrations (`src/storage.rs`, `migrations/`)

- Database file: `data_dir/shaman.db` (owner-only via `protect_current_user_file`).
- Migrations embedded via `diesel_migrations::embed_migrations!("migrations")` (`src/storage.rs:58–59`), pinned by `CURRENT_SCHEMA_VERSION = "20261204000000"`. Newer DBs than the running binary are refused (ADR-0078 L32).
- Dedicated background writer (`src/storage/writer.rs`, `StorageSink`) batches high-frequency Transcript writes on `IDLE_FLUSH_DELAY` / turn boundaries, while domain tables (`errands`, `memories`, `workspaces`, `clone_staging`, `attachments`) have dedicated table modules (`src/storage/*_table.rs`). New tables for GitHub metadata/cache/watches follow this exact `migrations/<timestamp>_<name>/up.sql` + `src/storage/<domain>_table.rs` pattern.

### Pairing Wire Compatibility (`crates/shaman-pairing-wire/**`, ADR-0078)

- **Current constants (`crates/shaman-protocol/src/lib.rs:96–105`)**: `PROTOCOL_VERSION = 139`, `PROTOCOL_FLOOR = 136`.
- **Two wires**:
  - **Loopback wire**: Client and Server match `PROTOCOL_VERSION` exactly; administration routes (`/v1/settings`, `/v1/providers/*`, `/v1/server/*`, `/v1/events`, etc.) stay `PeerRouteClass::Administration` (`src/serving.rs:2393–2436`) and are **not** held to `PROTOCOL_FLOOR`.
  - **Pairing wire**: Everything classified `PeerRouteClass::Api` in `src/serving.rs` and listed in `crates/shaman-pairing-wire/src/pairing.rs`.
- **Strict rules for every Pairing-wire change (ADR-0078, `AGENTS.md`)**:
  1. **Additive only** (unless intentionally raising `PROTOCOL_FLOOR` with a dedicated ADR): never remove, rename, or retype fields; never add newly required request fields; mark all new response fields optional/defaulted (`#[serde(default)]`).
  2. **Bump `PROTOCOL_VERSION`** on every wire change.
  3. **Unknown-kind fallbacks**: every enum carried in a response (e.g., new `Activity` variant, new `SessionChange` / `SessionCatalogChange` variant, PR/CI status enum) **must** include an `Unknown` fallback annotated with `x-unknown-kinds` in its JSON schema and registered in `crates/shaman-pairing-wire/src/fallbacks.rs` (`readers![]`), which CI tests against invented variants!
  4. **Register every new `PeerRouteClass::Api` route** in `crates/shaman-pairing-wire/src/pairing.rs` and regenerate + commit `crates/shaman-pairing-wire/pairing-wire.json` with `cargo run -p shaman-pairing-wire -- write`.
  5. **Unknown SSE event degradation**: older Clients skip unknown `SessionChange` / `SessionCatalogChange` variants and show a quiet "Server is newer" note — so never make a new event variant the sole carrier of a state change an older Client already displays (like `MonitoringChanged`).

---

## 6. UI Architecture (Desktop & TUI) and Private Media Rendering

### Shared Model & Client Cut (`crates/shaman-client-model`, `src/tui`, `crates/shaman-desktop`, ADR-0083/0084)

- **Layering (ADR-0083 & ADR-0084)**:
  - `shaman-protocol`: wire DTOs, `SCHEMA`, `EffectiveSettings`, `CheckoutSummary`, `SessionSnapshot`, etc.
  - `shaman-client`: HTTP/SSE readers over loopback or Pairing.
  - `shaman-client-model`: pure state machine (`ClientModel::apply(ClientEvent) -> transition + asks`), zero async/terminal/Rune deps. Also linked by `shaman-thin-client` (iOS) for reader events.
  - `shaman-client-runtime`: tokio streams, effect runner, reconnects, timers.
  - **TUI (`src/tui/**`)**: Ratatui + Crossterm shell wrapping `ClientModel`, plus crate-private `src/tui/slots.rs` (`Placement::{Prepend, Replace, Append}`, `SlotText`, `SlotPress`) for header/footer/composer-top composition.
  - **Desktop (`crates/shaman-desktop/**`)**: separate executable carrying and launching `shaman` (ADR-0083), rendered with Rune (`rune` + `rune_kit`) inside `Window` (`crates/shaman-desktop/src/window.rs`), excluded from Cargo `default-members` (check via `cargo clippy --locked -p shaman-desktop --all-targets -- -D warnings` & `cargo nextest run --locked -p shaman-desktop`).

### Surface Map: Where GitHub UI Affordances Plug In

| Surface | Shared Model (`crates/shaman-client-model/src/`) | Desktop (`crates/shaman-desktop/src/`) | TUI (`src/tui/`) |
|---|---|---|---|
| **Semantic Commands / Palette / Slash Commands** | `commands.rs` (`SemanticCommandId`, `commands/catalog.rs`), `palette.rs`, `completion.rs` | `palette.rs`, `chords.rs`, `band.rs` | `commands.rs`, `keymap.rs`, `completion.rs` |
| **Sidebar & Checkout State** | `sidebar.rs`, `checkouts_and_paths.rs` (`CheckoutsAndPaths`, `CheckoutStateReading`), `header.rs` | `sessions.rs`, `band.rs`, `landing.rs` | `sidebar.rs`, `slots.rs` |
| **Aside & Sections** | `subagent_tree.rs`, `changes.rs` (`ChangesReading`), `subagent_picker.rs` (`AsideItemKey`) | `aside.rs` (`SECTIONS`: Subagents + Changes; unified keyboard focus across sections) | `aside.rs`, `aside/section.rs`, `aside/subagents.rs` (currently Subagents only — no Changes Section) |
| **Diff Sheet / Modals / Pickers** | `file_diffs.rs`, `workspace_picker.rs`, `worktree_picker.rs`, `moves.rs`, `rename_dialog.rs`, `context.rs` | `diff_sheet.rs` (modal with side list + `rune_kit::diff::DiffView`), `dialogs.rs` (`SessionDialogs`), `pickers.rs` | `workspace_picker.rs`, `worktree_picker.rs`, `session_picker.rs`, `context_overlay.rs`, `rename_dialog.rs` |
| **Settings** | `settings.rs`, `provider_management.rs` | `settings.rs` + `settings/*` | `settings_panel.rs`, `setting_details.rs` |
| **Notices & OS Notifications** | `notice.rs`, `notifications.rs`, `announcements.rs` | `notice_strip.rs`, `os.rs` | `notice.rs`, `slots.rs` (`ApplicationNoticeSlotContext`) |

**Key UI seams for GitHub features**:
- **PR status badge / Checkout State**: `CheckoutsAndPaths` (`crates/shaman-client-model/src/checkouts_and_paths.rs`) already maintains `(Outlook, CheckoutId) -> CheckoutSummary` and projects `CheckoutStateReading` into Sidebar rows, Session headers (`header.rs`), and Landing. Adding a sibling `PullRequestStates` map keyed by `(Outlook, RepositoryId, branch)` in `ClientModel` lets Sidebar rows, Session headers, and the Desktop band display live PR number / CI status / review state without mutating `CheckoutSummary`.
- **Issue & PR Pickers / Views**: Both Desktop and TUI share picker state machines in `shaman-client-model` (following `workspace_picker.rs` / `worktree_picker.rs`) driven by `SemanticCommandId` + slash commands (e.g., `/pr`, `/issues`) + Desktop Command Palette (`palette.rs`).
- **Aside & Diff Sheet**: Desktop's `aside.rs` already manages stacked scrollable `Section`s with unified keyboard focus and height sharing (`CONTEXT.md` L415) — a PR/Checks/Reviews section or PR action bar integrates directly alongside Subagents and Changes. `diff_sheet.rs` already renders unified/side-by-side diffs via `rune_kit::diff::DiffView` (with 256 KiB per-file / 1 MiB total safety caps), reusable for working-tree or PR diffs.

### Images & Private GitHub Media: Desktop vs TUI (`src/pictures/**`, `src/attachments/**`)

**Current media pipelines**:
1. **User Attachments (ADR-0037/0038, `src/attachments.rs`, `src/attachments/image_header.rs`)**:
   - Content-addressed bytes stored in SQLite `attachments` + `session_attachments` tables (`MAX_ATTACHMENT_BYTES = 5 MiB`, 4 magic-byte-verified formats: PNG, JPEG, GIF, WebP; `MAX_ATTACHMENTS_PER_PROMPT = 10`).
   - Served over `GET /v1/attachments/{attachment_id}` (both loopback and Pairing wire, `pairing.rs:148`).
   - **TUI (`src/tui/attachment_preview.rs`)**: decodes the 4 formats off-thread and renders thumbnails via `ratatui-image` (`Kitty`, `Iterm2`, `Sixel` — probed explicitly per ADR-0038) in fixed 6-row strips, gated by `transcript.imagePreviews`.
   - **Desktop (`crates/shaman-desktop/src/pictures.rs`)**: fetches bytes via `shaman-client-runtime`'s `Ask::Thumbnail`, caches up to 64 MiB (`PictureByteCache`), rejects dimensions > 8,192 px, decodes via `rune::ImageCache` off the UI thread, and opens a full-window zoomable `PictureViewer` (`ImageZoom`).
2. **Agent Pictures (ADR-0086/0088, `src/pictures/**`)**:
   - Captures local files named by Agent Messages (up to 10 MiB per image, 20 MiB / 16 names per Message) and Tool Call image results into the same `attachments` content-addressed store, served over `GET /v1/attachments/{id}`.
   - **Explicit invariant (`CONTEXT.md` L235, ADR-0086 L19, `crates/shaman-desktop/src/pictures.rs:4`)**: *"An address on the web is never fetched and stays a link"* — neither the Server nor Desktop ever fetches arbitrary web URLs inside Transcript Markdown. And the **TUI and thin Client draw no Pictures** (TUI only renders Attachment previews).

**How Private GitHub Media (Issue/PR screenshots, `user-attachments/assets/...`, private repo raw images) Must Work**:
- Private GitHub issue/PR bodies frequently embed images (`https://github.com/user-attachments/assets/...`, `https://private-user-images.githubusercontent.com/...`, or `https://raw.githubusercontent.com/<owner>/<repo>/...`) that require the user's GitHub PAT (or short-lived signed redirect URL resolved with the PAT) — so a Client cannot fetch them directly, and a Remote Client does not even hold the Serving Server's PAT.
- **Recommended seam**:
  - Add a **dedicated, allowlisted Server-side media proxy/cache route** (e.g., `GET /v1/github/media?...` or content-addressed cache endpoint, **strictly separate** from ADR-0086's untrusted Transcript Picture pipeline) that:
    1. Validates the target URL against strict GitHub/configured-GHE host allowlists (preventing SSRF and PAT leakage to arbitrary third-party hosts — critically, **strip the `Authorization` header on cross-host redirects** to `objects.githubusercontent.com` / S3 presigned URLs!).
    2. Fetches through `src/outbound_tls.rs` (`platform_tls_config`) with `reqwest`, enforcing the same 10 MiB size cap and 4-format magic-byte sniffing (`src/attachments/image_header.rs`).
    3. Serves bytes to **Desktop** into `PictureStore` / `rune::ImageCache` (reusing `PictureByteCache` + `PictureViewer` zoom modal!) and optionally to **TUI** through `ratatui-image` (`attachment_preview.rs` `Thumbnail::decode`, falling back cleanly to clickable OSC 8 hyperlinks via `src/tui/hyperlink.rs` when `transcript.imagePreviews` is off or the terminal lacks graphics support).

---

## Summary of Notable ADR Conflicts, Constraints & Surprises

1. **Provider `Watch` vs Server-Side PR Watch (ADR-0030 vs ADR-0058 vs ADR-0102)**: Current `Watch` is ephemeral/in-memory and holds the Provider process open against ADR-0058's 10-minute idle shutdown. PR watches **must not** pin Provider processes; model them as durable server-owned watches following ADR-0102's actorless wake pattern, and extend `wake_idle_agent` (`opens_a_connection`) beyond Move continuations so PR events can cold-resume a stopped Provider.
2. **Broker tools never ask for Approvals (`CONTEXT.md` L271) & `open_world(false)` hardcoded (`src/broker/mcp.rs:175`)**: External-mutating GitHub Broker tools (merge PR, post review/comment, close issue) cannot rely on Provider Approval prompts; they need explicit policy/gating (and `open_world(true)` annotations).
3. **No secrets in `shaman.jsonc` (ADR-0067 & ADR-0096)**: Config Documents are plaintext, dotfile-synced, and Agent-writable; GitHub PATs should generalize `src/serving/identity_store` (macOS Keychain / Windows Credential Manager / Linux Secret Service) + `shaman-private-files` fallback, with local-only `PeerRouteClass::Administration` routes.
4. **No single-line text / secret surface in `SettingChoiceSurface` (`crates/shaman-protocol/src/settings.rs:293`)**: Settings UI currently supports only `Fixed`, `AgentSelection`, `Numeric`, `Theme`, and `TextList`. GitHub auth setup needs a dedicated Settings section (paralleling `provider_management.rs` / `updates.rs`) rather than squeezing a PAT into `SCHEMA`.
5. **Pairing wire additive discipline (ADR-0078)**: Every new Session/Catalog/Watch/PR type sent to Peers requires `#[serde(default)]`, `x-unknown-kinds` + `fallbacks.rs`, `pairing.rs` route registration, `PROTOCOL_VERSION` bump, and regenerated `pairing-wire.json` — while administration/auth routes stay strictly local (`PeerRouteClass::Administration`).
6. **ADR-0086 forbids web URL fetching in Transcript Pictures**: Private GitHub images in Issue/PR views need their own host-allowlisted, redirect-auth-stripping Server media proxy (never weakening ADR-0086's Transcript invariant), feeding Desktop's `PictureStore` / `PictureViewer` and TUI's OSC 8 links (or optional `ratatui-image` thumbnails).

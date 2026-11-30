# Shaman Dynamic Provider and Pairing Seam Audit (#907)

**Audited commit:** `7699209d753972c0445e1d7037f106a9d6270763` (`main`, `PROTOCOL_VERSION = 127`, `PROTOCOL_FLOOR = 117`)  
**Parent map:** [#904 — Map: ACP Provider support for Shaman](https://github.com/jake-tucker/shaman/issues/904)  
**Primary sources:** `src/`, `crates/shaman-protocol/`, `crates/shaman-pairing-wire/`, `crates/shaman-pairing/`, `crates/shaman-client-model/`, `crates/shaman-client/`, `crates/shaman-client-runtime/`, `crates/shaman-managed-client/`, `crates/shaman-desktop/`, `crates/shaman-thin-client/`, `crates/shaman-icons/`, `ios/`, and ADRs `0004`, `0011`, `0014`, `0026`, `0034`, `0035`, `0036`, `0067`, `0078`.

---

## 1. Highest-Friction Seams and ADR-0078 (`PROTOCOL_FLOOR`) Hazards

Ranked heaviest first — these are the load-bearing assumptions and compatibility constraints that downstream tickets (`#908`, `#910`, `#911`, `#912`, `#913`) must design around.

### 1.1. Compile-time closed Settings schema and Config Document loader (`crates/shaman-protocol/src/settings.rs`, `src/settings.rs`)

Shaman's Settings machinery assumes every Setting key is a compile-time `&'static str` mapped 1:1 to a closed Rust enum variant:

- `EffectiveSettings.provider` is `ProviderSettings { codex: CodexSettings, copilot: CopilotSettings, claude: ClaudeSettings }` (`crates/shaman-protocol/src/lib.rs:2416-2420`), `#[derive(Copy)]`.
- `EffectiveSettings::provider_enabled(&self, provider: &ProviderId) -> bool` (`crates/shaman-protocol/src/lib.rs:3408-3415`) matches `"codex" | "copilot" | "claude"` and defaults `_ => true`. **Direct collision with #904:** auto-detected installed ACP Providers must default to **disabled**, whereas the current wildcard returns `true`.
- `SettingMutation` (`crates/shaman-protocol/src/lib.rs:3427-3572`) is a closed tagged enum with per-provider variants (`ProviderCodexEnabled`, `ProviderCopilotEnabled`, `ProviderClaudeEnabled`, etc.). Every `SettingDescriptor` in `SCHEMA: &[SettingDescriptor]` (`crates/shaman-protocol/src/settings.rs:153-174`) holds `key: &'static str` and a unique `reset: SettingMutation` variant (`every_setting_resets_through_a_mutation_of_its_own`, `settings.rs:2260`).
- `server_declaration(setting: &SettingDescriptor)` (`src/settings.rs:181-628`) and `pin_for(mutation: &SettingMutation) -> (&'static str, Option<Value>)` (`src/settings.rs:1119-1222`) exhaustively switch on `SettingMutation`.
- `apply_key` (`src/settings.rs:1565-1620`) emits a `Warning` diagnostic and ignores any Config Document key that is neither in `SCHEMA` nor a prefix of a key in `SCHEMA`. It also rejects property names containing `.` (`src/settings.rs:1580`) because `edited_document` splits key paths on `.` (`src/settings.rs:1302`) — constraining dynamic Provider ID syntax if stored under `provider.<id>.*`.
- `next_in_force` (`src/settings.rs:1031-1083`) enforces ADR-0067 (`OutsideEdit::AtNextStart` vs `OutsideEdit::Followed`) by iterating `for descriptor in SCHEMA`.
- **ADR-0067 & ADR-0043 security boundary:** An Agent runs as the user and can write `shaman.jsonc` if its Provider permits. Any dynamic ACP Provider definition in a Config Document (`command`, `args`, `env`, approval posture) **must** honor `OutsideEdit::AtNextStart` (ADR-0067) so a running Agent cannot inject an arbitrary command and execute it live, and **must** be `SidekickAccess::ReadOnly` or `Hidden` for command/env/posture fields (ADR-0043).
- **Good news for Pairing:** Settings administration routes (`/v1/settings`, etc.) are loopback-only and **absent from `crates/shaman-pairing-wire/src/pairing.rs`** (ADR-0078). Widening `EffectiveSettings`, `SettingMutation`, `SCHEMA`, and Config Document loading **does not threaten `PROTOCOL_FLOOR`**.

### 1.2. `ApprovalPosture` enum shape, `provider()` matching, and ADR-0078 hazards (`crates/shaman-protocol/src/lib.rs`, `src/sessions/posture/`, `crates/shaman-client-model/`)

`ApprovalPosture` (`crates/shaman-protocol/src/lib.rs:3232-3250`) is on the Pairing wire (`ModelCatalog`, `CreateSessionRequest`, `SessionSnapshot`, `SessionUpdate`, `UpdateApprovalPostureRequest`) and is the **only Pairing-wire type** that hardcodes the three built-in Providers by variant:

```rust
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum ApprovalPosture {
    Codex { approval_policy: CodexApprovalPolicy, sandbox_mode: CodexSandboxMode },
    Claude { permission_mode: ClaudePermissionMode },
    Copilot { permissions: CopilotPermissions },
    #[serde(other)]
    Unknown,
}
```

Key friction points and **ADR-0078 hazards**:

1. **Adding a variant is additive (`PROTOCOL_FLOOR` holds); modifying existing variants or changing the tag breaks `PROTOCOL_FLOOR`.**
   - In `crates/shaman-pairing-wire/src/compare.rs:845-857`, adding a new `oneOf` alternative to `ApprovalPosture` is classified as `ChangeKind::Added`, provided `Codex`, `Claude`, `Copilot`, and `Unknown` retain their exact wire shapes and `x-unknown-kinds = "tolerated"` stays on `ApprovalPosture` and any new nested enums (registered in `crates/shaman-pairing-wire/src/fallbacks.rs:41-142`).
   - Retyping the tag (`#[serde(tag = "provider")]`), making it untagged, or adding a required field to existing variants triggers `ChangeKind::Retyped` / `NewlyRequired` and fails CI unless `PROTOCOL_FLOOR` rises (`compare.rs:138-151`).
2. **Tag-name collision and `ApprovalPosture::provider()` equality checks.**
   - Because `#[serde(tag = "provider")]` reserves `"provider"` as the serde discriminant, a shared `Acp { ... }` variant serializes `"provider": "acp"` and cannot also have a field named `provider`.
   - Six call sites enforce `posture.provider() == selection.provider` (or key staged maps by `posture.provider()`):
     - `crates/shaman-protocol/src/lib.rs:3286-3293` (`ApprovalPosture::provider(&self) -> ProviderId`)
     - `src/sessions/posture.rs:67` (`apply_approval_posture_command`)
     - `src/sessions/posture.rs:327` (`derived_posture` — same-provider verbatim inheritance check)
     - `src/server/operations.rs:640` (`begin_or_rejoin` — `CreateSessionRequest.approval_posture`)
     - `crates/shaman-client-model/src/client.rs:493` (`plan_approval_posture_cycle`)
     - `crates/shaman-client-model/src/model_picker.rs:1022, 1583, 1593` (`choose_posture_override`, `effective_setting_posture`)
   - If `ApprovalPosture::Acp` holds a `ProviderId` (e.g. `provider_id: ProviderId`) or dynamic strings (e.g. ACP mode/config IDs), `ApprovalPosture` and `SessionApprovalPosture` must drop `Copy` (pure Rust refactor, zero wire impact). Alternatively, if `ApprovalPosture::Acp` is provider-agnostic, every equality check above must distinguish harness-kind compatibility from exact `ProviderId` equality — and `derived_posture` (`src/sessions/posture.rs:327`) must still distinguish two *different* ACP Providers (`gemini` vs `opencode`) whose mode vocabularies differ.
3. **ADR-0078 hazard — Older TUI (`v117`–`v127`) blames the wrong side when cycling an unknown posture:**
   - When a newer Serving Server sends a new `ApprovalPosture` variant on `SessionSnapshot`, older Peers (`v117`–`v127`) deserialize it as `ApprovalPosture::Unknown` (`crates/shaman-protocol/src/lib.rs:3248-3249`).
   - Unlike Desktop (`crates/shaman-client-model/src/client.rs:462-465`, which checks `is_known()` and shows `UNKNOWN_POSTURE_UPDATE_NOTICE`), **the TUI (`src/tui/state.rs:10633-10648`) does not check `is_known()`** before sending `UpdateApprovalPostureRequest { posture: Some(posture.value.cycle_primary()) }`. Since `ApprovalPosture::Unknown.cycle_primary()` returns `ApprovalPosture::Unknown`, an older TUI sends `{"posture":{"provider":"unknown"}}` to the newer Serving Server!
   - The Serving Server's `update_approval_posture` (`src/server.rs:3745-3747`) rejects `!posture.is_known()` with `too_old_for_this()` (`"That server is too old for this; update Shaman there"`), **naming the wrong side to update** (violating ADR-0078's rule that a gap names who is behind). A newer Server should detect `"provider": "unknown"` (or a peer `protocol_version` older than the ACP posture version) and return a message naming the Peer/Client to update instead.
4. **ADR-0078 hazard — Older Desktop (`v127`) hides Landing posture for unknown Providers (`provider_has_approval_posture`):**
   - On Landing, `crates/shaman-client-model/src/client.rs:638` filters through `provider_has_approval_posture` (`crates/shaman-client-model/src/model_picker.rs:58-60`), which calls `ApprovalPosture::for_provider(provider, &EffectiveSettings::default()).is_some()`.
   - For any dynamic ACP Provider ID (`"gemini"`, `"opencode"`), an older `v127` Desktop Client sees `provider_has_approval_posture == false`, omits the posture pill on Landing, and sends `CreateSessionRequest { approval_posture: None }` — which **degrades safely** (the Serving Server's own Setting governs). On an open Session, it shows `"Unknown posture"` and `UNKNOWN_POSTURE_UPDATE_NOTICE` in the Model Picker (`model_picker.rs:998-1013`), and guards `cycle_primary` cleanly (`client.rs:462-465`).
5. **Brokered Subagent posture derivation table (`src/sessions/posture/table.rs`, ADR-0036):**
   - `PostureLevel::of` (`table.rs:34-76`) and `PostureLevel::canonical` (`table.rs:82-119`, matching `"claude" | "codex" | "copilot" | _ => return None`) hardcode the three built-in Providers (with `const PROVIDERS: [&str; 3]` in tests at `table.rs:138`).
   - `derived_posture` (`src/sessions/posture.rs:320-343`) falls back to `ApprovalPosture::for_provider(provider, settings)` when `canonical` returns `None`, which also returns `None` for any non-built-in Provider today.

### 1.3. Immutable startup-only Provider registry fanned out across 9 Server services (`src/provider.rs`, `src/server.rs`)

Production Server startup constructs a single fixed `Vec<Arc<dyn ProviderRuntime>>` from `built_in_runtimes(config.data_dir())` (`src/provider.rs:239-264`, called at `src/server.rs:1588, 1608`) and clones `Arc<Vec<Arc<dyn ProviderRuntime>>>` (plus `Arc<Vec<ProviderId>>`) into **nine** independent long-lived Server structures that have no dynamic add/remove/reload seam:

| Server owner | Exact location | Immutable assumption |
|---|---|---|
| `SessionOperations.hosted_providers` | `src/server/operations.rs:431` (wired `src/server.rs:1658, 2091`) | Fixed `Arc<Vec<ProviderId>>`; asserts `!runtimes.is_empty()` at `src/server.rs:1655` |
| `SettingsAdoption.runtimes` | `src/server/operations/settings.rs:57` (wired `src/server.rs:1817`) | Iterates fixed `Arc<Vec<Arc<dyn ProviderRuntime>>>` in `adopt()` (`settings.rs:87-89`) |
| `HostedCacheDeclarations.runtimes` | `src/provider/orchestration/prompt_cache.rs:172` (wired `src/server.rs:1852`) | Fixed snapshot passed into `SessionStore` |
| `ModelCatalogService.providers` | `src/model_catalog.rs:51` (wired `src/server.rs:1978`) | Fixed `Arc<Vec<ProviderCatalog>>`; `refresh_providers_as_they_are_enabled` (`231-284`) zips parallel `Vec`s of fixed length |
| `SkillCatalogService` (`SkillCatalogInner.runtimes`) | `src/skill_catalog.rs:28` (wired `src/server.rs:1991`) | Fixed `Arc<Vec<...>>`; spawns invalidation watchers once at startup (`96-107`) |
| `ProviderOrchestrator.runtimes` | `src/provider/orchestration.rs:183` (wired `src/server.rs:2013`) | Fixed `Arc<Vec<...>>`; asserts `!runtimes.is_empty()` (`1681`); shutdown iterates it (`2822, 2840`) |
| `ScheduledCompactionRules.runtimes` | `src/provider/orchestration/scheduled_compaction_rules.rs:35` (`orchestration.rs:1727`) | Cloned `Arc<Vec<...>>` |
| `HostedLapseRates.runtimes` | `src/provider/orchestration/prompt_cache.rs:204` (`orchestration.rs:1736`) | Cloned `Arc<Vec<...>>` |
| `ErrandRunner.runtimes` & `HostedCacheRates` | `src/errands.rs:144` (`server.rs:2063`); `src/provider.rs:269` (`server.rs:2177`) | Cloned `Arc<Vec<...>>` |

Dynamic installation/removal or live-enabling of ACP Providers (or starting a Server when zero Native Providers are installed, if dynamic runtimes are added later) requires replacing these cloned `Arc<Vec<...>>` snapshots with a shared dynamic registry (e.g., `Arc<RwLock<...>>` or `watch::Receiver<Arc<...>>`) and lifting the `ModelCatalogService` / `SkillCatalogService` startup-only loops.

### 1.4. Global `OnceLock` `built_in_providers()` and missing wire capability flags (`src/provider.rs`, `src/tui/`, `crates/shaman-client-model/`, `crates/shaman-thin-client/`)

`built_in_providers() -> &'static [BuiltInProvider]` (`src/provider.rs:326-340`) caches the three compiled-in runtimes forever in a process-global `OnceLock`. Because the TUI links the root `shaman` crate, it bypasses the wire and reads `built_in_providers()` directly for:

- Listing Providers in the **Settings panel** (`src/tui/settings_panel.rs:862, 1137, 1282`) and **Onboarding** (`src/tui/onboarding.rs:445-449, 1609`)
- Checking **`supports_subagent_stop`** (`src/tui/state.rs:2849`)
- Checking **`manual_compaction`** before `/compact` (`src/tui/state.rs:8691-8699`)
- Resolving **display names** in `/context` (`src/tui/state.rs:8803`), Transcript `Route`/`Reroute` sentences (`src/tui/transcript.rs:1916, 2546, 4395`), Aside fallback (`src/tui/aside/subagents.rs:442`), and Broker `read_session` (`src/session_projection/agent_reading.rs:1061, 1361, 1370`)
- Resolving **Nerd Font glyphs** (`src/tui/provider_icons.rs:11-16`)

Meanwhile, crates that do not link `built_in_providers()` duplicate hardcoded lists:

- `STOPS_A_SUBAGENT_ALONE: [&str; 2] = ["claude", "codex"]` is duplicated in **two** places:
  - `crates/shaman-client-model/src/subagent_tree.rs:33`
  - `crates/shaman-thin-client/src/tree.rs:246` (tested against `built_in_providers()` at `crates/shaman-thin-client/src/tree/tests.rs:390-400`)
- Hardcoded `"claude" => "Claude" | "codex" => "Codex" | "copilot" => "Copilot"` fallback display-name maps are duplicated in **three** places:
  - `crates/shaman-desktop/src/aside.rs:1427-1434`
  - `crates/shaman-desktop/src/dialogs/context.rs:383-388` (after checking `model_picker.provider_display_name`)
  - `crates/shaman-thin-client/src/work.rs:1387-1394` (also called from `crates/shaman-thin-client/src/tree.rs:1475`)

None of `supports_subagent_stop`, `manual_compaction`, or `offers_context_breakdown` currently crosses the wire on `ProviderModelCatalog` (`crates/shaman-protocol/src/lib.rs:743-759`). Adding them as optional/defaulted fields on `ProviderModelCatalog` is **strictly additive under ADR-0078** and eliminates local/Remote capability drift.

### 1.5. Desktop app currently lacks BOTH a Providers Settings UI and Onboarding (`crates/shaman-desktop/`)

This is an important scope finding for map #904 ("configured from the Server, TUI, and desktop app"):

- `crates/shaman-desktop/src/settings.rs:139-143` (`lists_setting`) explicitly filters to `SettingScope::Client` + `SettingValues::Fixed` only, and displays `FOOT_NOTE = "Providers, serving and other settings are changed in the TUI for now."` (`settings.rs:53-54`). There is **no** Server/Providers settings tab in `shaman-desktop` today.
- `crates/shaman-desktop` has **no** Onboarding UI: `/onboarding` returns `"/onboarding isn't in the desktop app yet. Run `shaman` in a terminal and use /onboarding there."` (`crates/shaman-desktop/src/composer/completion_tests.rs:693`), and an un-onboarded Server shows only a notice strip pointing at the terminal (`crates/shaman-desktop/src/scenes.rs:965-971`).

---

## 2. Detailed File-and-Symbol Inventory

### 2.1. Server Provider Registry, Runtimes, Orchestration, and Integrations (`src/`)

| Area | File & Lines | Symbol(s) | Hardcoded / Fixed Assumption | Notes for Dynamic ACP Providers |
|---|---|---|---|---|
| Built-in runtime construction | `src/provider.rs:239-264` | `built_in_runtimes`, `runtimes` | Returns `[CodexRuntime, CopilotRuntime, ClaudeRuntime]` in fixed Landing default order; constructs `PricingSource` for Codex/Claude only. | Entry point to merge dynamic ACP runtimes alongside Native runtimes; also check if ACP runtimes should share `PricingSource` for cost estimation. |
| Built-in static metadata | `src/provider.rs:85-101, 326-352` | `BuiltInProvider`, `built_in_providers()` (`OnceLock`), `provider_name` | Process-lifetime `OnceLock` over `runtimes(None)`. `provider_name` falls back to `provider.to_string()`. | Replace TUI/Server callers with live `ModelCatalog` or Server registry reads. |
| `ProviderRuntime` trait | `src/provider.rs:1993-2243` | `ProviderRuntime` | Already generic (`Send + Sync + 'static`). Required methods: `provider_id`, `display_name`, `list_models`, `start_session`, `run_errand`, `errand_selection`, `shutdown`. Optional/defaulted: `skill_catalog`, `prompt_rates`, `supports_subagent_stop`, `environment`, `manual_compaction`, `cache_lifetime`, `offers_context_breakdown`, `launches_a_process_per_session`, `apply_settings`, `takes_routing_tier`, `routes_calls`, `catalog_settings_fingerprint`, `models_offered_under`. | **Clean seam:** defaults already allow graceful capability degradation (`ManualCompaction::Unsupported`, `CacheLifetime::None`, `skill_catalog` -> `Unavailable`, `offers_context_breakdown` -> `false`). `errand_selection` returns `Option<AgentSelection>` (can return `None` to fall back to default Model). |
| `ProviderSession` trait | `src/provider.rs:2311-2444` | `ProviderSession` | Required: `update_approval_posture`, `start_turn`, `steer_turn`, `interrupt_turn`, `stop_subagents`, `shutdown`. Defaulted refusals: `submit_decision`, `submit_questionnaire`, `compact`, `context_breakdown`, `stop_subagent`, `deliver_to_subagent`, `stop_watches`. | **Clean seam:** `update_approval_posture` takes `ApprovalPosture`; `stop_subagents` is required (trivial no-op for ACP agents without native subagents). |
| Server startup fan-out | `src/server.rs:1588-1670, 1813-2178` | `spawn`, `spawn_with_providers*`, `AppState` | Asserts `!runtimes.is_empty()` (`1655`), deduplicates `hosted_providers` (`1658-1670`), passes `Arc<Vec<Arc<dyn ProviderRuntime>>>` to 8 services + `Arc<Vec<ProviderId>>` to `SessionOperations`. | Must be unified behind a dynamic Provider registry if Providers can be added/removed without restarting the Server. |
| Orchestrator | `src/provider/orchestration.rs:179-183, 1681, 1867-1888, 1989-2011, 2822-2840` | `ProviderOrchestrator`, `spawn_brokered_subagent`, `resolve_runtime`, `shutdown` | Holds fixed `runtimes: Arc<Vec<...>>`; `resolve_runtime` picks first enabled runtime in list order when a Session has no selection; `disabled_provider_failure` (`1979`) and `spawn_brokered_subagent` (`1885`) interpolate `provider.{provider}.enabled`. | Must observe dynamic runtime additions/removals and shut down removed runtimes cleanly. |
| Model Catalog service | `src/model_catalog.rs:49-71, 127-284, 436-458` | `ModelCatalogService`, `ProviderCatalog`, `refresh_providers_as_they_are_enabled`, `is_enabled`, `approval_posture` | Holds fixed `Arc<Vec<ProviderCatalog>>`; background task zips fixed-length `was_enabled`, `was_under`, `was_posture` vectors; calls `settings.provider_enabled(&self.provider)` and `ApprovalPosture::for_provider(&self.provider, ...)`. | Needs dynamic add/remove of `ProviderCatalog` entries, per-provider map state in the settings watcher, and `changes` notification on membership changes. `CatalogMemory` (`remembered`) already keys by `ProviderId` string (`src/storage.rs:118-119`). |
| Skill Catalog service | `src/skill_catalog.rs:22-33, 81-109` | `SkillCatalogService`, `SkillCatalogInner` | Holds fixed `Arc<Vec<Arc<dyn ProviderRuntime>>>`; spawns invalidation watchers once in `new()`. | Already generic per ADR-0014; only needs dynamic runtime lookup + watcher registration for newly added runtimes. |
| Login start (`shaman server install`) | `src/provider.rs:302-320`, `src/login_start.rs:163`, `src/login_start/environment.rs:17-85` | `ProviderEnvironment`, `built_in_environments()`, `carried_environment`, `uncarried_variables` | Reads `runtimes(None)` only; `ProviderEnvironment` uses `'static` slices (`carried: &'static [&'static str]`, `uncarried_prefixes: &'static [&'static str]`). Always carries `PATH` and `XDG_CONFIG_HOME` (`environment.rs:17`), flags `*_API_KEY`/`*_TOKEN`/`*_SECRET`/`*_PROXY` generically (`environment.rs:41`). | Static `'static` slices prevent dynamic ACP Providers from declaring custom carried env vars; also `login_start::install` doesn't read Config Documents today (`PATH`/`XDG_CONFIG_HOME` cover most CLI/npx/uvx discovery, but custom env vars or prefixes from ACP configs wouldn't be reported unless `ProviderEnvironment` owns `String`s or reads config). |
| Errands & Derivation | `src/errands.rs:140-145, 203-224`; `src/sessions/title.rs:185-225, 535-565` | `ErrandRunner`, `Derivation`, `errand_at` | `ErrandRunner` holds fixed `runtimes: Arc<Vec<...>>`, checks `settings.provider_enabled`. `Derivation` is fully Provider-neutral (follows Session's `ProviderId` or `derivation.errand` pinned `AgentSelection`). | Only needs dynamic runtime lookup in `ErrandRunner`; ACP Providers with no one-shot mode fulfill Errands via ephemeral start-and-discard session (ADR-0011). |
| Sidekick | `src/sidekick.rs:1-190`; `src/broker/instructions.rs:59-250`; `src/broker/tools/session_beginning.rs:1-560`; `src/broker/tools/settings.rs` | `SidekickWorkspace`, `instruction_note`, `begin_session`, `list_settings`/`set_setting` | `SidekickWorkspace` and `begin_session` are Provider-neutral (read `ModelCatalog` dynamically). `instruction_note` is Provider-neutral (each harness lowers it onto its own seam — ADR-0034/0042). `broker/tools/settings.rs` iterates static `SCHEMA` and enforces `server_declaration(d).sidekick`. | ACP harnesses must decide how to inject Broker MCP endpoint + `instruction_note` (#913); Sidekick Settings tools need policy rules for any dynamic ACP config surface. |
| Broker | `src/broker/mcp.rs:50-175`; `src/broker/tools.rs` | `BrokerTools`, `list_providers`, `spawn_subagent`, `calling_agent` | `list_providers` and `spawn_subagent` read `ModelCatalogService` dynamically (fully generic!). `calling_agent` checks `_meta.threadId` (Codex-specific attribution; others fall back to token's Session per ADR-0035). | Broker tools already work for any dynamic `ProviderId` once in `ModelCatalogService` and `ProviderOrchestrator`. Broker tool auto-approval (ADR-0035) must be handled per ACP harness (#913). |
| Usage Metrics & Insights | `src/sessions/usage_metrics.rs:628, 1151-1200`; `src/sessions/usage_metrics/insights.rs:190, 407-480`; `src/provider.rs:269-297` | `usage_metrics`, `provider_label`, `HostedCacheRates` | `usage_metrics` keys by `ProviderId` string and reads `display_name` from `ModelCatalog` (falls back to raw ID if uninstalled). `HostedCacheRates` holds fixed `Arc<Vec<Arc<dyn ProviderRuntime>>>`. | Metrics are already Provider-neutral; only `HostedCacheRates` needs dynamic runtime lookup. |
| Session Projection (Agent reading) | `src/session_projection/agent_reading.rs:55, 1061, 1361, 1370` | `provider_name` | Calls `crate::provider::provider_name` (reads `built_in_providers()` `OnceLock`). | Dynamic ACP Providers fall back to raw `ProviderId` in `Route`/`Reroute` sentences read by Sidekick. |
| Move & Selection | `src/sessions/selection.rs:92, 180`; `src/sessions/session_moves.rs` | `AgentSelection` mutation & Move | Fully Provider-neutral (`ProviderId` equality only). | No hardcoded trio assumptions. |
| Storage (SQLite) | `src/storage.rs:118-155`; `src/storage/rows.rs:73, 412, 447, 852, 1349, 1386` | `model_catalog`, `provider_resume_states`, `provider_subagent_identities`, `SessionMetadata.approval_posture` | All provider columns are `TEXT` (`ProviderId` string). `approval_posture` is stored as JSON (`Option<SessionApprovalPosture>`). | **Clean seam:** zero SQLite schema changes needed for dynamic `ProviderId`s; additive `ApprovalPosture` variants deserialize cleanly. |
| Server tests locking built-in trio | `src/provider.rs:2647-2689, 2777-2789`; `src/settings.rs:2178-2190, 2708-2770` | `clients_read_each_providers_manual_compaction_as_its_runtime_declares_it`, `each_built_in_runtime_declares_the_cache_lifetime_its_provider_has`, `every_built_in_provider_has_an_enabled_setting` | Explicitly assert exact 3-element arrays and schema presence for `built_in_providers()`. | Keep scoping these guards to Native Providers (built-ins) vs dynamic Providers. |

---

### 2.2. Settings and Config Documents (`crates/shaman-protocol/src/settings.rs`, `src/settings.rs`, `src/server/operations/settings.rs`)

| File & Lines | Symbol(s) | Hardcoded / Fixed Assumption |
|---|---|---|
| `crates/shaman-protocol/src/lib.rs:2414-2420` | `ProviderSettings` | Fixed 3-field `Copy` struct: `codex: CodexSettings`, `copilot: CopilotSettings`, `claude: ClaudeSettings`. |
| `crates/shaman-protocol/src/lib.rs:3206-3228` | `EffectiveSettings` | Holds `pub provider: ProviderSettings` (no dynamic provider map). |
| `crates/shaman-protocol/src/lib.rs:3408-3415` | `EffectiveSettings::provider_enabled` | Matches `"codex" | "copilot" | "claude"`, returns `true` for anything else. Collides with disabled-by-default auto-detected ACP Providers. |
| `crates/shaman-protocol/src/lib.rs:3427-3572` | `SettingMutation` | Closed enum; 9 hardcoded provider variants (`3515-3541`). Every Setting must own a distinct enum variant. |
| `crates/shaman-protocol/src/settings.rs:68-76` | `keys::PROVIDER_*` | 9 `&'static str` dotted key constants (`provider.codex.*`, `provider.copilot.*`, `provider.claude.*`). |
| `crates/shaman-protocol/src/settings.rs:153-174` | `SettingDescriptor`, `SCHEMA` | Static slice `&[SettingDescriptor]` with `key: &'static str`, `reset: SettingMutation`. Provider entries at lines `1677-1960` and `2130-2150`. |
| `crates/shaman-protocol/src/settings.rs:812-950` | `in_force` | Exhaustive match on `SettingMutation` reading `settings.provider.{codex,copilot,claude}.*` (`912-949`). |
| `crates/shaman-protocol/src/settings.rs:2223-2248` | `provider_enablement`, `provider_settings` | Linear scan of static `SCHEMA` for `"provider.{provider}.enabled"` and `"provider.{provider}."`, returning `Option<&'static SettingDescriptor>` / `Vec<&'static SettingDescriptor>`. Returns `None`/`vec![]` for any dynamic Provider. |
| `crates/shaman-protocol/src/settings.rs:2516-2563` | `posture_settings` (test) | Exhaustive match on `ApprovalPosture` mapping to `SettingMutation::Provider*`. |
| `src/settings.rs:181-628` | `server_declaration` | Exhaustive match on `SettingMutation`; provider arms at `438-509` and `588-599`. |
| `src/settings.rs:1031-1083` | `next_in_force` | Enforces ADR-0067 by looping strictly over `SCHEMA`; cannot track `AtNextStart` diffs for keys outside `SCHEMA` without widening. |
| `src/settings.rs:1119-1222` | `pin_for` | Exhaustive match returning `(&'static str, Option<Value>)`; provider arms at `1177-1201`. |
| `src/settings.rs:1284-1352` | `edited_document` | Splits `key` on `.` (`1302`) to navigate JSONC CST objects. |
| `src/settings.rs:1565-1625` | `apply_key` | Rejects property names containing `.` (`1580`) and any key not found in `SCHEMA` (`1589-1620`) as a `Warning` diagnostic. |
| `src/server/operations/settings.rs:51-95, 154-365` | `SettingsAdoption`, `SessionOperations::change_setting` | Holds fixed `runtimes: Arc<Vec<...>>`; calls `runtime.apply_settings`, then `reconcile_approval_postures` and `apply_live_posture_updates`. |

---

### 2.3. Approval Posture (`crates/shaman-protocol/`, `src/`, `crates/shaman-client-model/`, `crates/shaman-desktop/`, `crates/shaman-thin-client/`, `ios/`)

| Layer | File & Lines | Symbol(s) | Hardcoded / Fixed Assumption |
|---|---|---|---|
| Protocol | `crates/shaman-protocol/src/lib.rs:3232-3366` | `ApprovalPosture`, `for_provider`, `is_known`, `provider`, `cycle_primary`, `summary` | `Copy` internally-tagged enum (`tag = "provider"`): `Codex`, `Claude`, `Copilot`, `Unknown`. `for_provider` matches `"codex" | "claude" | "copilot" | _ => None`. `provider()` returns `"codex" | "claude" | "copilot" | "unknown"`. `cycle_primary` and `summary` switch on the 3 variants + `Unknown`. Note: `summary()` currently has **no production callers** (Desktop uses `posture_plain_words` in `shaman-client-model`). |
| Protocol | `crates/shaman-protocol/src/lib.rs:3372-3396` | `SessionApprovalPosture`, `ApprovalPostureApplication` | `SessionApprovalPosture` derives `Copy` (will drop `Copy` if `ApprovalPosture` holds heap data). `ApprovalPostureApplication` is provider-neutral. |
| Protocol | `crates/shaman-protocol/src/lib.rs:757-758, 109-112` | `ProviderModelCatalog.approval_posture`, `NEW_SESSION_APPROVAL_POSTURE_SINCE = 127` | Carries a Provider's Server-Setting posture on the catalog. |
| Server HTTP | `src/server.rs:3730-3808` | `update_approval_posture` | Rejects `!posture.is_known()` with `too_old_for_this()` (`3745-3747`), regardless of whether an older Peer sent `"provider": "unknown"` or a newer Peer sent a future variant. |
| Server operations | `src/server/operations.rs:560-568, 636-643` | `begin_or_rejoin` | Rejects `!posture.is_known()` (`560-565`) and checks `posture.provider() != provider` (`640`). |
| Server proxy | `src/serving.rs:2271-2313` | Remote `POST /v1/sessions` proxy | Inspects JSON body for non-null `approval_posture` and blocks Remotes `< NEW_SESSION_APPROVAL_POSTURE_SINCE` (127). Provider-neutral. |
| Server session store | `src/sessions/posture.rs:42-130, 301-343, 458-545` | `apply_approval_posture_command`, `derived_posture`, `follow_settings`, `inherit_tree_postures` | Checks `posture.provider() != selection.provider` (`67`) and `spawner.value.provider() == *provider` (`327`); calls `ApprovalPosture::for_provider` (`73, 338, 476`); derives cross-provider posture via `PostureLevel`. |
| Server ADR-0036 table | `src/sessions/posture/table.rs:20-120, 138-285` | `PostureLevel::of`, `PostureLevel::canonical` | Exhaustive match on `ApprovalPosture` (`of`) and `"claude" | "codex" | "copilot"` (`canonical`). `Unknown` maps to `AsksForConsent` (level 1); unknown provider IDs return `None` from `canonical`. |
| Server provider sessions | `src/provider/{claude,codex,copilot}/session.rs` | `update_approval_posture` | Each Native harness extracts its own variant (`Claude`, `Codex`, `Copilot`). |
| Shared client model | `crates/shaman-client-model/src/model_picker.rs:58-60, 949-1043, 1225-1259, 1572-1910` | `provider_has_approval_posture`, `posture_section`, `effective_setting_posture`, `posture_plain_words`, `posture_groups_for_provider` | `provider_has_approval_posture` checks `ApprovalPosture::for_provider(_, &default).is_some()`. `posture_plain_words` (`1636-1667`) switches on the 3 variants + `Unknown` and reads labels from static `SCHEMA`. `posture_groups_for_provider` (`1696-1910`) matches `"claude" | "codex" | "copilot" | _ => Vec::new()`. `choose_posture_override` (`1022`) and `effective_setting_posture` (`1583, 1593`) rely on `posture.provider()`. |
| Shared client model | `crates/shaman-client-model/src/client.rs:390-525, 576-720` | `plan_approval_posture_cycle`, `composer_agent_reading`, `retry_posture_request` | Checks `posture.provider() == provider` (`493`), `provider_has_approval_posture` (`638`), calls `cycle_primary()` and guards `is_known()`. |
| TUI | `src/tui/approval_posture_picker.rs:99-191` | `ApprovalPosturePicker`, `rows` | Hardcoded picker choices for `Codex` (6 combinations), `Claude` (5 modes), `Copilot` (3 modes); `Unknown => Vec::new()` + `"Follow server settings (reset)"`. |
| TUI | `src/tui/state.rs:10615-10665` | `ApprovalPostureOpen`, `ApprovalPostureCycle` | **`ApprovalPostureCycle` (`10633-10648`) omits `is_known()` guard** and sends `Unknown.cycle_primary()` (`Unknown`) over the wire! |
| Desktop | `crates/shaman-desktop/src/pickers/model.rs`, `composer.rs`, `chords.rs`, `model.rs` | Model Picker posture UI, composer pill, `⌘G` cycle | Delegates all posture logic to `shaman-client-model` (no direct 3-provider match in `shaman-desktop` production code!). |
| Thin Client & iOS | `crates/shaman-thin-client/src/beginning.rs:535`; `ios/` | `CreateSessionRequest` | Always sends `approval_posture: None`; never displays or mutates `approval_posture`. Tolerates `ApprovalPosture::Unknown` silently. |

---

### 2.4. Pairing Wire and Cross-Version Compatibility (`crates/shaman-pairing-wire/`, ADR-0078)

`PROTOCOL_VERSION = 127`, `PROTOCOL_FLOOR = 117` (`crates/shaman-protocol/src/lib.rs:94-102`).

#### What is on the Pairing wire (`crates/shaman-pairing-wire/src/pairing.rs`)

- **Included:** Listener pairing ceremony, `GET /health`, `GET /v1/session-events` (carries `ModelCatalog`, `SkillCatalog`, `WorkspaceListing`, `SessionCatalogSnapshot/Update`), `GET /v1/models`, `POST /v1/models/refresh`, `POST /v1/models/warm`, `POST /v1/skills{,/refresh}`, `PUT /v1/landing-agent-selection`, `GET/POST /v1/sessions`, all `/v1/sessions/{session_id}/*` routes (including `POST /approval-posture`), `POST /v1/usage-metrics{,/insights}`, workspaces/checkouts/attachments.
- **Excluded (loopback-only, free to break without touching `PROTOCOL_FLOOR`):** All Settings endpoints, Onboarding, Provider installation/Registry/config management, Pairing/Relay administration.

#### End-to-end trace: Newer Serving Server (with dynamic ACP Provider `"gemini"`) <-> Older Peer (`v117`–`v127`)

| Wire event / flow | What the older Peer receives | How `v117`–`v127` handles it | Additive vs `PROTOCOL_FLOOR` hazard? |
|---|---|---|---|
| `ModelCatalog` advertises `ProviderModelCatalog { provider: "gemini", display_name: "Gemini CLI", status: Fresh, models: [...], approval_posture: Some(ApprovalPosture::Acp { ... }) }` | `provider` reads as `ProviderId("gemini")`; `display_name` reads as `"Gemini CLI"`; `approval_posture` deserializes via `#[serde(other)]` as `ApprovalPosture::Unknown` (ignored on `v117`–`v126` since field was added at `v127`). | **Model Picker (TUI & Desktop):** Lists `"Gemini CLI"` and all its Models/Options cleanly (`normalize_catalog` sorts by `provider.as_str()`, `display_name` comes from catalog). **Thin Client / iOS:** `selection_words` (`beginning.rs:355-392`) uses `display_name` cleanly; `work.rs:1387` & `tree.rs:1475` fall back to raw `"gemini"`. **Glyphs:** `shaman_icons::provider_glyph("gemini")` returns `None` (clean text-only fallback). | **Additive (`PROTOCOL_FLOOR` holds).** |
| `ProviderModelCatalog` with a new `ProviderUnavailability` reason (e.g., missing `npx`/`uvx`) | Deserializes as `ProviderUnavailability::Unknown` (`label() == "unavailable"`), while preserving `message` and `fix` strings. | Older Clients show `"unavailable"` + the Server's `message` and `fix` verbatim. | **Additive** (already `x-unknown-kinds = "tolerated"` in `fallbacks.rs:113`). |
| `ProviderModelCatalog` gains optional capability fields (`supports_subagent_stop`, `manual_compaction`, `offers_context_breakdown`, ACP posture options/descriptors) | Older Peer ignores unknown JSON object fields (tolerant deserialization per ADR-0078). | Older Peer falls back to existing defaults (`STOPS_A_SUBAGENT_ALONE` -> false for native ACP subagents; TUI `/compact` sends request and lets Server refuse if unsupported). | **Additive** as long as new fields are `Option<T>` or `#[serde(default)]` and any new enums have `#[serde(other)] Unknown` + `x-unknown-kinds = "tolerated"` + entry in `fallbacks.rs`. |
| Older Peer creates a Session on `"gemini"` (`POST /v1/sessions`) | Older Peer sends `agent_selection: Some({ provider: "gemini", model: "..." })` and `approval_posture: None` (Desktop hides Landing posture via `provider_has_approval_posture`; TUI & Thin Client never send Landing posture). | Serving Server creates Session on `"gemini"` under its own Server Setting posture. | **Works cleanly; no hazard.** |
| Older Peer views an open Session bound to `"gemini"` with `approval_posture: Some(SessionApprovalPosture { value: Acp { .. }, .. })` | `value` deserializes as `ApprovalPosture::Unknown`. | **Desktop:** Shows `"Unknown posture"`, disables cycling with `UNKNOWN_POSTURE_UPDATE_NOTICE`, shows update notice in Model Picker. **Thin Client / iOS:** Ignores `approval_posture` completely. **TUI (`v117`–`v127`):** `ApprovalPostureOpen` shows only `"Follow server settings (reset)"` (sends `posture: None`); **`ApprovalPostureCycle` (`src/tui/state.rs:10645`) sends `{"posture":{"provider":"unknown"}}` -> newer Server's `src/server.rs:3745` answers `TOO_OLD_FOR_THIS` blaming the Server instead of the older TUI!** | **Wire-additive, but UX bug on older TUI -> newer Server** unless the newer Server inspects `"provider":"unknown"` (or Peer protocol version) and names the Client to update. |
| Newer Client talks to Older Serving Server (`v117`–`v127`) | Older Server only advertises Native Providers (`codex`, `claude`, `copilot`) and omits new optional fields. | Newer Client reads missing optional fields as defaults; `NEW_SESSION_APPROVAL_POSTURE_SINCE = 127` guard stays intact; sending an ACP posture to an older Server (if ever attempted) is refused by `src/server.rs:3745` / `operations.rs:564` with `TOO_OLD_FOR_THIS`. | **Works cleanly; no hazard.** |
| Changing `ApprovalPosture` tag or existing variant fields | Fails `cargo test -p shaman-pairing-wire` (`compare.rs:138-151`). | Breaks `v117`–`v127` deserialization. | **Breaks `PROTOCOL_FLOOR` — DO NOT DO.** |

---

### 2.5. Client UI Surfaces (Onboarding, Settings, Model Picker, Landing, Sidebar, Transcript, Icons, Thin Client, iOS)

| Surface | Crate / File & Lines | Current Behaviour for Unknown / Dynamic Providers | Hardcoded Seams to Widen |
|---|---|---|---|
| **TUI Onboarding** | `src/tui/onboarding.rs:37-39, 445-507, 1609-1612` | Iterates `built_in_providers()` filtered by `provider_enablement(&provider.id).is_some()`. Toggles via `provider_enablement(&provider.id)?.next_choice(settings)?.mutation()`. Icons step (`1609`) samples glyphs from `built_in_providers()`. | Completely invisible to dynamic/auto-detected ACP Providers; must switch to live Server Provider list + dynamic enablement/install actions. |
| **Desktop Onboarding** | `crates/shaman-desktop/src/scenes.rs:965-971`; `composer/completion_tests.rs:691-693` | **Does not exist yet** — Desktop shows a notice strip telling the user to run `/onboarding` in a terminal. | Must be built if Desktop Onboarding is in scope (#904). |
| **TUI Settings Panel** | `src/tui/settings_panel.rs:50-53, 520, 862, 882, 978, 1137-1185, 1282-1291` | `SettingsTab::Providers` lists `built_in_providers()` filtered by `provider_enablement()`; further settings come from `provider_settings(provider)` (static `SCHEMA` scan); availability reads seed from `built_in_providers()`. | Cannot list, toggle, configure, add, or remove dynamic ACP Providers while tied to `built_in_providers()` + static `SCHEMA` `SettingDescriptor`s. |
| **Desktop Settings View** | `crates/shaman-desktop/src/settings.rs:53-54, 139-143, 204-230` | **Providers tab does not exist yet** — `lists_setting` accepts only `SettingScope::Client` + `SettingValues::Fixed`, and renders `"Providers, serving and other settings are changed in the TUI for now."` | Needs a whole Server/Providers settings section in `shaman-desktop` to meet #904's Desktop configuration goal. |
| **Model Picker (shared + TUI + Desktop)** | `crates/shaman-client-model/src/model_picker.rs:58-60, 949-1043, 1636-1910, 2210-2310`; `src/tui/agent_selection_list.rs:599-643`; `src/tui/model_picker.rs:320-325, 388-417`; `crates/shaman-desktop/src/pickers/model.rs:460, 702` | **Model listing is already dynamic-Provider-ready:** reads `ModelCatalog`, renders `provider.display_name`, sorts alphabetically, degrades gracefully when `provider_glyph` is `None`. **Posture pane in `shaman-client-model` is hardcoded:** `posture_groups_for_provider` (`1696-1910`), `posture_plain_words` (`1636-1667`), and `provider_has_approval_posture` (`58-60`) only know `"claude"`, `"codex"`, `"copilot"`. Also `merge_providers` (`model_picker.rs:2210-2220`) and `AgentSelectionList::merge` (`agent_selection_list.rs:599-609`) mark removed Providers' models `Unavailable` rather than dropping removed Providers while the picker stays open. | Widen `posture_groups_for_provider`, `posture_plain_words`, and `provider_has_approval_posture` for ACP postures; prune removed Providers if dynamic uninstall happens while picker is open. |
| **Landing & Composer** | `crates/shaman-client-model/src/client.rs:390-525, 610-720`; `crates/shaman-desktop/src/composer.rs:439-510` | Selection display reads `ModelCatalog` (`selection_readings`) and optional `provider_glyph`. Landing posture pill and cycling are gated by `provider_has_approval_posture` and `ApprovalPosture::cycle_primary`. | Widen posture helpers; selection itself is already generic. |
| **Sidebar / Aside / Subagent Tree** | `crates/shaman-client-model/src/subagent_tree.rs:33-40`; `src/tui/state.rs:2849`; `src/tui/aside/subagents.rs:435-443`; `crates/shaman-desktop/src/aside.rs:1266, 1427-1434` | `subagent_tree.rs` hardcodes `STOPS_A_SUBAGENT_ALONE = ["claude", "codex"]`; TUI checks `built_in_providers()` for `supports_subagent_stop` (`state.rs:2849`); `desktop/aside.rs:1427-1434` hardcodes 3-provider display names without checking `ModelCatalog` first (`tui/aside/subagents.rs:441` checks `catalog_names` first, falling back to `provider_name`). | Drive `supports_subagent_stop` from `ModelCatalog` (or Session metadata); pass `ModelCatalog` display names to `desktop/aside.rs`. |
| **Transcript & Context Dialog** | `src/tui/transcript.rs:60, 1916, 2546, 4395`; `src/tui/state.rs:8683-8700, 8800-8807`; `crates/shaman-desktop/src/transcript.rs:2023-2048`; `crates/shaman-desktop/src/dialogs/context.rs:378-389`; `crates/shaman-desktop/src/palette.rs:536-549` | `desktop/transcript.rs` and `desktop/dialogs/context.rs` read `model_picker.provider_display_name` first (good!). `tui/transcript.rs` calls `crate::provider::provider_name` (bypasses catalog -> raw ID for ACP). `tui/state.rs:8691` & `8803` look up `built_in_providers()` for `/compact` refusal and `/context` display name (whereas `desktop/palette.rs:543` passes `compaction_refusal: None` and lets Server refuse). | Use catalog `display_name` in TUI transcript and `/context`; publish `manual_compaction` on `ProviderModelCatalog` for pre-flight `/compact` guidance across local and Remote Sessions. |
| **Provider Icons / Glyphs** | `crates/shaman-icons/src/lib.rs:83-119`; `src/tui/provider_icons.rs:6-25`; `crates/shaman-desktop/src/{composer,aside,pickers/model}.rs` | `PROVIDER_GLYPHS` maps `"claude"`, `"codex"`, `"copilot"` to Nerd Font 3.5.1 glyphs (`\u{ec82}`, `\u{ec81}`, `\u{ec1e}`) and returns `None` for any unknown ID. Every caller treats `None` cleanly as text-only! Note: `src/tui/provider_icons.rs:11-16` reads via `built_in_providers()` instead of `shaman_icons::provider_glyph` directly — if `shaman-icons` adds glyphs for popular ACP agents (e.g. Gemini) or a generic ACP glyph later, `src/tui/provider_icons.rs` would miss them unless switched to `shaman_icons::provider_glyph(provider.as_str())`. | Clean fallback already exists; switch `src/tui/provider_icons.rs` to call `shaman_icons::provider_glyph` directly (and optionally carry/resolve icons for dynamic ACP Providers). |
| **Thin Client (`shaman-thin-client`)** | `crates/shaman-thin-client/src/beginning.rs:355-392, 535`; `work.rs:574, 807, 937, 1382-1394`; `tree.rs:246, 987-1000, 1467-1484` | `beginning.rs` uses `ModelCatalog` `display_name` (generic!). `work.rs:1387-1394` (`provider_name`, also used by `tree.rs:1475`) hardcodes `"claude" | "codex" | "copilot"` -> falls back to raw `ProviderId`. `tree.rs:246` duplicates `STOPS_A_SUBAGENT_ALONE = ["claude", "codex"]` (brokered subagents are always stoppable when their spawner is open, `tree.rs:988-994`). Does not display or edit `ApprovalPosture`. | Feed `ModelCatalog` display names into `work.rs`/`tree.rs` (removing hardcoded `provider_name` fallback mismatch for dynamic Providers); drive native subagent stoppability from catalog capability if ACP agents ever expose native subagent stops. |
| **iOS (`ios/`)** | `ios/Shaman/`, `ios/ShamanUI/Sources/` | **Zero hardcoded Provider names, IDs, or Approval Posture logic.** All labels and optional Nerd Font glyphs come pre-projected from `shaman-thin-client` over UniFFI. | No iOS Swift changes required merely to render dynamic ACP Providers. |

---

## 3. Summary of What Already Works vs What Must Change

- **Already dynamic-Provider-ready:** `ProviderId` wire type (`String` newtype), `ProviderModelCatalog.display_name`, SQLite storage (`TEXT` provider columns), Broker `list_providers` / `spawn_subagent` / `begin_session`, `Derivation` / `ErrandRunner` logic, `SkillCatalogService` capability model (ADR-0014), `UsageMetrics` & `Insights` keying, `ModelPicker` listing/filtering, `shaman_icons::provider_glyph` `Option<char>` fallback, and the entire `ios/` SwiftUI layer.
- **Must be widened for dynamic ACP Providers:**
  1. **Settings & Config Documents:** Dynamic provider config namespace alongside `ProviderSettings`, disabled-by-default enablement semantics for auto-detected ACP Providers, `AtNextStart` (ADR-0067) + `SidekickAccess` (ADR-0043) enforcement outside static `SCHEMA`.
  2. **Dynamic Server Provider Registry:** Replace cloned `Arc<Vec<Arc<dyn ProviderRuntime>>>` / `Arc<Vec<ProviderId>>` snapshots across 9 Server services (`ModelCatalogService`, `ProviderOrchestrator`, `SkillCatalogService`, `ErrandRunner`, `SettingsAdoption`, `HostedCacheRates`, `HostedCacheDeclarations`, `HostedLapseRates`, `ScheduledCompactionRules`, `SessionOperations`) and stop TUI/Server from reading `built_in_providers()` `OnceLock`.
  3. **`ApprovalPosture` (additive wire extension) & ADR-0036 table:** Add an ACP posture representation to `ApprovalPosture` without modifying existing variants or the `"provider"` tag (preserving `PROTOCOL_FLOOR`), decouple `posture.provider() == selection.provider`, extend `PostureLevel` (`src/sessions/posture/table.rs`), widen `shaman-client-model` & TUI posture pickers, and fix the older-TUI `"provider":"unknown"` misattribution path on the Server.
  4. **Wire-carried Provider capabilities:** Add optional/defaulted capability fields to `ProviderModelCatalog` (`supports_subagent_stop`, `manual_compaction`, `offers_context_breakdown`, and any ACP posture metadata) to retire `built_in_providers()` reads and duplicate `STOPS_A_SUBAGENT_ALONE` constants.
  5. **Desktop Settings & Onboarding:** Build the missing Providers Settings and Onboarding UI in `crates/shaman-desktop/`, since today both are TUI-only stubs.

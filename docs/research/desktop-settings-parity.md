# Desktop Settings Parity Audit

Primary-source audit for [Wayfinder ticket #1007](https://github.com/jake-tucker/shaman/issues/1007) (child of [map #1006](https://github.com/jake-tucker/shaman/issues/1006)). Every claim below is verified against the codebase as of this commit.

---

## 1. Providers Tab & Software Update Card: Desktop vs. TUI Parity Gaps

### 1.1 Providers tab (`crates/shaman-desktop/src/settings/providers.rs` + `providers/` vs. `src/tui/settings_panel.rs` + `src/tui/setting_details.rs`)

Both surfaces share `shaman_client_model::provider_management` for grouping (Native → Configured ACP → Detected), source/shadowing words, availability copy, update confirmation (`DetailsUpdates`), registry browsing (`browse`), and manual definition validation (`ManualDraft`). Both support Browse ACP Registry (search, channel picker, install/update, quarantine confirmation, unverified checksum warning, offline cache banner), Add/Edit manual ACP provider (secret-masked env vars, 409 conflict banner), Check for updates, Update, Uninstall/Remove, and Re-check availability.

| Area | TUI (`src/tui/settings_panel.rs`, `setting_details.rs`) | Desktop (`crates/shaman-desktop/src/settings/providers.rs`) | Gap / Follow-up note |
|---|---|---|---|
| **Config Document diagnostics** | `PanelFocus.speaks_for` collects a Provider's enablement key plus all of its own Settings' keys (`settings_panel.rs:1590–1603`); `DetailsPane` displays matching `SettingsDiagnostic`s with `WorkspacePaths::label(&file)` (`setting_details.rs:257–274`). | Not shown anywhere in the Providers tab (only `SAVE_FAILED_MESSAGE` on a failed mutation, `providers.rs:1359–1367`). | **Parity gap.** Needs decision in #1009. |
| **Resetting Provider enablement** | `r` resets `provider.<id>.enabled` to its built-in/source default (`settings_panel.rs:840–846, 2183–2184`). | On/Off `Switch` only (`providers.rs:1440–1445`); no Reset control or pinned indicator for enablement. | **Parity gap.** |
| **Pinned vs. modified-from-default** | Distinguishes **pinned** (`SettingsSnapshot.pinned`) from **built-in default** even when the pinned value equals the default; `r` always sends `reset`. | Uses `!descriptor.holds_default(settings)` / `shown != AcpPermissions::default()` (`providers.rs:1906, 1943–1945, 2134–2136`); a Setting pinned to its default shows no dot and no Reset button. | **Parity gap** (also applies to General tab). |
| **Setting metadata in detail** | Shows dotted Config Document key (enablement key under Provider heading + picked Setting's key), built-in `default` tag, `Applies`, and `Sidekicks` (`setting_details.rs:453, 495–503`). | Shows `entry.id` and Approval Posture choice spellings (`providers.rs:1473, 2044–2047`), but no dotted Config Document keys, no built-in default tag, no `Applies`, no `Sidekicks`. | **Parity gap.** Needs decision in #1009. |
| **Pre-load / failed-load fallback** | Uses `listed_with_natives(inventory.latest())` (`settings_panel.rs:953–961`), so Native Providers stay visible even before inventory arrives or if the first read fails. | Uses `view.inventory.as_ref().map(provider_management::listed)` (`providers.rs:1010–1014`); when `inventory` is `None`, shows `"Reading providers…"` or error + `"Try again"` (no Native fallback). Subsequent refresh failures keep the stale list (`REFRESH_FAILED_KEY`, `providers.rs:1138–1151`). | Minor behavioral difference. |
| **Check-for-updates outcome copy** | `settle_update_check` (`settings_panel.rs:1463–1484`) always reports a summary (`"Every installed provider is up to date."` or `"Updates available: …."`, prefixed with offline note if stale). | `UpdatesChecked` (`providers.rs:611–619`) only sets `foot_notice` when stale or on error; a fresh successful check sets `foot_notice = None` (relies on row badges appearing, giving no `"up to date"` confirmation). | **Parity gap** (quiet UX omission). |
| **Non-posture Provider Settings (`other_settings`)** | Renders any `SettingDescriptor` in `SettingGroup::Providers` (including Open surfaces via `descriptor.chosen_at()`, `settings_panel.rs:2010–2014`). | `other_settings` (`providers.rs:1972–1980`) filters to `SettingValues::Fixed` only. Currently only `provider.codex.reasoningSummary` (`Fixed`) exists, so nothing is dropped today, but future Open Provider Settings would be silently omitted. | Future-proofing gap. |
| **Group headings** | Headings shown only when at least one `Detected` provider exists (`settings_panel.rs:2226–2237`). | Headings shown for every non-empty group (`providers.rs:1159–1176`). | Minor presentation difference. |
| **Approval Posture `PlainWords`** | TUI `DetailsPane` lists raw Config Document `choice.value` spellings only (`setting_details.rs:564–571`) and a one-line string for ACP `permissions` (`settings_panel.rs:2495–2506`). | Desktop renders `PlainWords.words` + `PlainWords.meaning` beside `choice.spelling` for both Native posture Settings and ACP `permissions` (`providers.rs:1877–1967, 2012–2123`). | **Desktop is richer than TUI.** |
| **Healthy availability & Update button visibility** | Healthy providers stay quiet; `Update` row is always shown for any registry-installed provider (`settings_panel.rs:863–865`). | Availability card shows explicit green `"Ready"` state (`providers.rs:1686`); `update_callout` is shown only when `install.update_available.is_some()` (`providers.rs:1549–1552`). | Intentional desktop ergonomics. |

### 1.2 Software update card (`crates/shaman-desktop/src/update/card.rs` vs. `src/tui/settings_panel.rs` + `src/tui/update.rs`)

Both surfaces read `shaman_client_model::update::UpdateStanding` and open their respective full update views (TUI `/update` overlay vs. Desktop `update::sheet`).

| Area | TUI (`settings_panel.rs`, `tui/update.rs`) | Desktop (`update/card.rs`, `update/parts.rs`) | Gap / Follow-up note |
|---|---|---|---|
| **`updates.mode` deduplication hazard** | `General` explicitly partitions `UPDATES_MODE` immediately beneath the `Software update` row (`settings_panel.rs:2215–2222`). | `card.rs:5–6` embeds `updates.mode` directly inside the card, relying on `settings::lists_setting` excluding `SettingScope::Server`. | **Must handle during parity work:** broadening `lists_setting` to include `SettingScope::Server` will render `updates.mode` twice unless `General` explicitly excludes it from generic rows (or moves it out of the card). |
| **`updates.mode` controls & metadata** | First-class Setting row: supports `r` (reset to `auto`), shows pinned marker, participates in `↑`/`↓` row navigation, shows full `DetailsPane` (key, choices with `default` tag, `Applies`, `Sidekicks`, diagnostics). | Renders label, description, `SegmentedControl`, and save-failure error only (`card.rs:141–185`). **No modified-from-default dot, no "Reset" button, not in `listed_rows` (`↑`/`↓` / `⌘D` don't reach it), no diagnostics.** | **Parity gap.** |
| **Opening update sheet when up-to-date or ineligible** | Pressing `Enter` on `Software update` always opens `/update` (`settings_panel.rs:2006`), and `DetailsPane` shows `DEV_BUILD` / `NON_LASTING` explanations (`tui/update.rs:315–316`). | `card.rs:34–89` shows `"Review v<target>"` only when `standing.newer_release()` is `Some`; otherwise `"Check now"`, `"Retry…"`, `"Checking…"`, or **no button** (for `DevBuild`, `NonLastingPath`, `Downloading`, `Verifying`, `Applying`). The update sheet is reachable via Command Palette / menu bar, not from the card, and `DEV_BUILD` / `NON_LASTING` copy is not shown inline on the card. | **Parity gap** (minor; sheet remains accessible via palette/menu). |
| **Inline verification badge** | Verification checks shown inside `/update`. | Card facts line appends `"Signed & verified"` inline when `UpdateState::Ready` and all checks pass (`card.rs:100–104`). | **Desktop is richer than TUI.** |

---

## 2. Schema Inventory for Desktop + Server

Source: `SCHEMA` in `crates/shaman-protocol/src/settings.rs:1019–2275` and `SettingScope::offered_to` in `crates/shaman-protocol/src/lib.rs:1800–1805`.

- **Total in `SCHEMA`**: 48 `SettingDescriptor`s.
- **Excluded (`SettingScope::TUI` only)**: 8 (`appearance.theme`, `appearance.landingPage`, `appearance.showIcons`, `transcript.imagePreviews`, `session.contentWidth`, `sidebar.initialWidth`, `aside.initialWidth`, `textSelection.copy`).
- **In scope for Desktop (`Server` or offered to `ClientKind::Desktop`)**: **40** `SettingDescriptor`s across all 7 `SettingGroup`s (**29 Fixed**, **11 Open**).
  - Currently rendered in Desktop: **22** (13 Fixed Client Settings in General tab + 1 `updates.mode` in Software update card + 8 Fixed Native Provider Settings in Providers tab).
  - Currently missing from Desktop: **18** (**7 Fixed Server Settings** + **all 11 Open Settings**).

### Appearance (1 Setting: 1 Fixed, 0 Open)

| Key | Label | Scope | Values | Choice surface | Named choices w/ Open? | `PlainWords` |
|---|---|---|---|---|---|---|
| `appearance.mode` | Mode | `EVERY_CLIENT` | `Fixed` (`system`, `dark`, `light`) | — | — | No |

### General (10 Settings: 8 Fixed, 2 Open)

| Key | Label | Scope | Values | Choice surface | Named choices w/ Open? | `PlainWords` |
|---|---|---|---|---|---|---|
| `derivation.errand` | Title, icon, and branch derivation | `Server` | `Open` (`session`, `off` + an agent selection) | `AgentSelection` | **Yes** (`session`, `off`) | No |
| `sidebar.initialVisibility` | Sidebar at launch | `EVERY_CLIENT` | `Fixed` (`shown`, `hidden`) | — | — | No |
| `sidebar.initialScope` | Sidebar scope at launch | `EVERY_CLIENT` | `Fixed` (`all_workspaces`, `current_workspace`, `everywhere`) | — | — | No |
| `sidebar.rowDensity` | Sidebar row density | `DESKTOP` | `Fixed` (`detailed`, `balanced`, `compact`) | — | — | No |
| `sidebar.autoSettle` | Settle idle sessions | `EVERY_CLIENT` | `Open` (`off` + whole days ≥ 1) | `Numeric` ("Days idle", min 1, spells `"{n} day(s)"`) | **Yes** (`off`) | No |
| `aside.initialVisibility` | Aside at launch | `EVERY_CLIENT` | `Fixed` (`shown`, `hidden`) | — | — | No |
| `textSelection.plainText` | Copy as plain text | `EVERY_CLIENT` | `Fixed` (`visible`, `markdown`) | — | — | No |
| `composer.collapsePastes` | Collapse large pastes | `EVERY_CLIENT` | `Fixed` (`true`, `false`) | — | — | No |
| `notifications.events` | Notifications | `DESKTOP` | `Fixed` (`all`, `attention`, `none`) | — | — | No |
| `updates.mode` | Software updates | `Server` | `Fixed` (`auto`, `check_only`, `off`) | — | — | No |

### Transcript (5 Settings: 4 Fixed, 1 Open)

| Key | Label | Scope | Values | Choice surface | Named choices w/ Open? | `PlainWords` |
|---|---|---|---|---|---|---|
| `transcript.defaultFoldPosture` | Default fold posture | `EVERY_CLIENT` | `Fixed` (`folded`, `expanded`) | — | — | No |
| `transcript.groups` | Groups | `EVERY_CLIENT` | `Fixed` (`collapsed`, `expanded`, `off`) | — | — | No |
| `transcript.reasoningVisibility` | Reasoning visibility | `EVERY_CLIENT` | `Fixed` (`hidden`, `shown`) | — | — | No |
| `transcript.toolCallVisibility` | Tool call visibility | `EVERY_CLIENT` | `Fixed` (`shown`, `hidden`) | — | — | No |
| `transcript.commandAutoExpand` | Command auto-expansion | `EVERY_CLIENT` | `Open` (`false` + whole ms ≥ 0) | `Numeric` ("Delay in milliseconds", min 0, spells `"{ms}ms"`) | **Yes** (`false`) | No |

### Providers (8 Static Settings: 8 Fixed, 0 Open — plus 4 dynamic ACP Settings)

| Key | Label | Scope | Values | Choice surface | Named choices w/ Open? | `PlainWords` |
|---|---|---|---|---|---|---|
| `provider.codex.enabled` | Codex provider | `Server` | `Fixed` (`true`, `false`) | — | — | No |
| `provider.codex.reasoningSummary` | Reasoning summary | `Server` | `Fixed` (`auto`, `concise`, `detailed`, `none`) | — | — | No |
| `provider.codex.approvalPolicy` | Approval policy | `Server` | `Fixed` (`untrusted`, `on-request`, `never`) | — | — | **Yes** (3 choices) |
| `provider.codex.sandboxMode` | Sandbox mode | `Server` | `Fixed` (`read-only`, `workspace-write`, `danger-full-access`) | — | — | **Yes** (3 choices) |
| `provider.copilot.enabled` | Copilot provider | `Server` | `Fixed` (`true`, `false`) | — | — | No |
| `provider.copilot.permissions` | Permissions | `Server` | `Fixed` (`ask`, `auto`, `allowAll`) | — | — | **Yes** (3 choices) |
| `provider.claude.enabled` | Claude provider | `Server` | `Fixed` (`true`, `false`) | — | — | No |
| `provider.claude.permissionMode` | Permission mode | `Server` | `Fixed` (`default`, `acceptEdits`, `dontAsk`, `bypassPermissions`, `auto`) | — | — | **Yes** (5 choices) |

*Note:* `ACP_PROVIDER_SCHEMA` (`crates/shaman-protocol/src/settings.rs:2353–2388`) declares 4 per-ID Server Settings (`enabled`, `displayName`, `permissions`, `acp`) under `SettingGroup::Providers`. `AcpPermissions::plain_words()` (`crates/shaman-protocol/src/lib.rs:2572–2588`) provides `PlainWords` for `permissions`.

### Source Control (3 Settings: 1 Fixed, 2 Open)

| Key | Label | Scope | Values | Choice surface | Named choices w/ Open? | `PlainWords` |
|---|---|---|---|---|---|---|
| `worktree.autoReclaim` | Reclaim managed worktrees | `Server` | `Open` (`off` + whole days ≥ 1) | `Numeric` ("Days before reclaim", min 1, spells `"{n} day(s)"`) | **Yes** (`off`) | No |
| `worktree.afterCreation` | After creating a worktree | `EVERY_CLIENT` | `Fixed` (`return`, `stay`) | — | — | No |
| `workspace.roots` | Workspace roots | `Server` | `Open` (list of absolute or `~` paths) | `TextList` (`WORKSPACE_ROOTS_LIST`, `names_directories = true`) | No (`named: &[]`) | No |

### Orchestration (9 Settings: 4 Fixed, 5 Open)

| Key | Label | Scope | Values | Choice surface | Named choices w/ Open? | `PlainWords` |
|---|---|---|---|---|---|---|
| `broker.enabled` | Broker | `Server` | `Fixed` (`true`, `false`) | — | — | No |
| `broker.crossWorkspaceSubagents` | Cross-workspace subagents | `Server` | `Fixed` (`true`, `false`) | — | — | No |
| `broker.maxDepth` | Broker depth limit | `Server` | `Open` (integer `1..=4294967295`) | `Numeric` ("Sessions deep", 1..=`u32::MAX`) | No (`named: &[]`) | No |
| `broker.maxConcurrentSubagents` | Broker concurrency limit | `Server` | `Open` (integer `1..=4294967295`) | `Numeric` ("Subagents at once", 1..=`u32::MAX`) | No (`named: &[]`) | No |
| `serving.enabled` | Serving | `Server` | `Fixed` (`false`, `true`) | — | — | No |
| `serving.listener` | Serving listener | `Server` | `Fixed` (`true`, `false`) | — | — | No |
| `serving.port` | Serving port | `Server` | `Open` (port `0..=65535`) | `Numeric` ("Serving port", 0..=`u16::MAX`) | No (`named: &[]`) | No |
| `serving.bindAddress` | Serving bind address | `Server` | `Open` (`127.0.0.1`, `::1`, `0.0.0.0`, `::` + any IP address) | `None` (`chosen_at: None`) | **Yes** (4 named IPs; arbitrary IP via Config Document only) | No |
| `serving.relays` | Relays | `Server` | `Open` (list of `http://` / `https://` relay URLs ≤ 512 chars) | `TextList` (`SERVING_RELAYS_LIST`, `names_directories = false`) | No (`named: &[]`) | No |

### Experimental (4 Settings: 3 Fixed, 1 Open)

| Key | Label | Scope | Values | Choice surface | Named choices w/ Open? | `PlainWords` |
|---|---|---|---|---|---|---|
| `provider.copilot.fusionTiers` | Copilot Fusion tiers | `Server` | `Fixed` (`false`, `true`) | — | — | No |
| `compaction.scheduled.enabled` | Scheduled compaction | `Server` | `Fixed` (`false`, `true`) | — | — | No |
| `compaction.scheduled.minimumPenalty` | Scheduled compaction minimum | `Server` | `Open` (dollars / `0..=100_000_000` cents) | `Numeric` ("Minimum in cents", 0..=100M, spells `"$X.YY"`) | No (`named: &[]`) | No |
| `compaction.scheduled.sessions` | Scheduled compaction reaches | `Server` | `Fixed` (`active`, `all`) | — | — | No |

### Open-Surface Summary (11 Settings for #1008 & #1010)

- **`Numeric` with coexisting named off-value (3):** `transcript.commandAutoExpand` (`false`), `sidebar.autoSettle` (`off`), `worktree.autoReclaim` (`off`).
- **`Numeric` with no named choices (4):** `broker.maxDepth`, `broker.maxConcurrentSubagents`, `serving.port`, `compaction.scheduled.minimumPenalty` (note: edited in integer cents, displayed as `"$X.YY"`).
- **`AgentSelection` with coexisting named choices (1):** `derivation.errand` (`session`, `off`, or pinned `AgentSelection`).
- **`TextList` (2):** `workspace.roots` (`names_directories = true` → Directory Browser eligible) and `serving.relays` (`names_directories = false` → plain text URL entries).
- **`None` (`chosen_at: None`) with named choices (1):** `serving.bindAddress` (4 named IPs: `127.0.0.1`, `::1`, `0.0.0.0`, `::`; arbitrary IPs can be spelled when pinned in Config Document, so the UI must display an unnamed IP honestly without claiming it matches one of the 4 choices).

---

## 3. Details-Pane Metadata Boundary (`src/tui/setting_details.rs`)

`shaman-desktop` depends on `shaman-protocol` and `shaman-client-model`, and **cannot** depend on the root `shaman` crate in production (`crates/shaman-desktop/Cargo.toml:55–57`, ADR-0083).

Every piece of metadata displayed by the TUI's `DetailsPane` (`src/tui/setting_details.rs`) maps onto the crate boundary as follows:

| Metadata element | How TUI displays it (`setting_details.rs`) | Current crate / location | Available to `shaman-desktop` today? |
|---|---|---|---|
| **Label & description** | Bold heading + wrapped body (`lines 615–619, 628`). | `SettingDescriptor::{label, description}` in `shaman-protocol` (`settings.rs:172–174`). | **Yes.** |
| **Config Document key** | Subdued line beneath heading (`lines 453, 497, 620`). | `SettingDescriptor::key` & `AcpProviderSetting::key` in `shaman-protocol` (`settings.rs:170, 2418`). | **Yes.** |
| **Accepted values, in-force mark, Open `accepts` clause, `TextList` rows** | `●`/`○` list + `"or <accepts>"` (`lines 561–598, 663–728`). | `SettingDescriptor::{values, spelling, chosen_at}` & `SettingValues::Open { accepts, .. }` in `shaman-protocol` (`settings.rs:197–221, 745–772`). | **Yes.** |
| **Built-in default tag** | Right-aligned `"default"` column on the default value (`lines 562, 569, 664–700`). | `SettingDescriptor::{default_spelling, default_choice, holds_default}` in `shaman-protocol` (`settings.rs:792–806`). | **Yes.** |
| **Pinned vs. Built-in default status** | `"Pinned"` vs. `"Built-in default"` line (`lines 632–640`). | `SettingsSnapshot.pinned` in `shaman-protocol`; exposed as `ClientModel::pinned_settings(&self) -> &[String]` in `shaman-client-model` (`client.rs:1420–1422`). *(Note: `ClientModel` drops the `PathBuf` per key when flattening `pinned.into_keys()`, which TUI doesn't display either.)* | **Yes** (key membership). |
| **"Applies" (`SettingScope`)** | `"Applies  in every client"` / `"in the TUI alone"` / `"in the desktop app alone"` / `"on the server"` (`lines 646–656`). | `SettingDescriptor::scope` (`SettingScope`) in `shaman-protocol` (`lib.rs:1748–1806`). *(Does **not** use `ServerSide` — pure `shaman-protocol`.)* | **Yes** (only the phrasing helper is local to `setting_details.rs`). |
| **`PlainWords`** | **Not displayed in TUI `DetailsPane`** (TUI renders raw `choice.value`, `setting_details.rs:567`). Desktop already displays `PlainWords` on Providers tab. | `SettingChoice::plain: Option<PlainWords>` in `shaman-protocol` (`settings.rs:689–718`) and `AcpPermissions::plain_words()` (`lib.rs:2572–2588`). | **Yes.** |
| **`SettingsDiagnostic` (per-key warnings, errors, `AtNextStart` outside-edit notices)** | Filtered by `diagnostic.key` matching `speaks_for`, formatted as `"{paths.label(&diagnostic.file)}: {diagnostic.message}"` (`lines 257–274`). | **Types & wire:** `SettingsDiagnostic`, `SettingsDiagnosticSeverity`, `SettingsSnapshot.diagnostics`, `WorkspacePaths::label` are all in `shaman-protocol` (`lib.rs:3909–3949`). `ClientModel::paths_for(&Outlook::Local)` is in `shaman-client-model` (`checkouts_and_paths.rs:121`). **Retention gap:** `ClientModel::take_settings` (`client.rs:1429–1471`) feeds `diagnostics` into `self.notices` (for the global notice banner) and returns them once in `EntranceReport.diagnostics` (`entrance.rs:649`), **without retaining them on `ClientModel`**. TUI stores them on `ApplicationNotice` (`src/tui/notice.rs:89`), whereas Desktop's `Window` discards them after the notice strip summarizes them. | **Types in `shaman-protocol`; needs retention** on `ClientModel` (e.g. `settings_diagnostics(&self) -> &[SettingsDiagnostic]`) or `Window`. |
| **"Sidekicks" (`SidekickAccess` via `ServerSide::sidekick`)** | `"Sidekicks  read and change"` / `"read only, since <why>"` / `"hidden from them"` (`lines 599–603, 657`). | **`src/settings.rs` only** (`SidekickAccess` at `src/settings.rs:86–97`, `ServerSide::sidekick` at `src/settings.rs:672–704`, populated by `server_declaration` at `src/settings.rs:192–666`). This is the **only** metadata in `setting_details.rs` imported from the root `shaman` crate (`setting_details.rs:27`). | **No — blocked by crate boundary.** If #1009 decides desktop should show Sidekicks access, `SidekickAccess` (and its per-Setting declaration) must move from `src/settings.rs` into `shaman-protocol` (e.g. on `SettingDescriptor` or a `shaman-protocol::settings` table). |

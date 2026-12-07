# Research: T3 Code RPC Scopes, Runtime-Mode Ceilings, and Device Revocation Patterns

**Ticket**: #1055 (Map #1053: _Map: remote and peer security posture_; informs #1057 and #1058)  
**Primary sources inspected**:
- T3 Code (`references/t3code`, commit `452355aa87990bd78d99dcedb2d61d1a75128fa5`, 2026-11-30)
- Shaman (`CONTEXT.md`, `docs/adr/0077-*.md`, `docs/adr/0095-*.md`, `crates/shaman-pairing/src/lib.rs`, `crates/shaman-pairing-wire/src/pairing.rs`, `crates/shaman-protocol/src/lib.rs`, `src/serving.rs`, `src/server/brokered.rs`, `src/sessions/posture.rs`, `src/sessions/posture/table.rs`)

> Paths prefixed with `t3code/` refer to `/Users/jake/Projects/shaman/references/t3code/` (read-only reference checkout). Unprefixed paths refer to the Shaman repository root.

---

## 1. RPC Authorization & Scope Taxonomy

### 1.1 Scope Taxonomy (17 Grantable Scopes + 1 Retired Legacy Scope)

T3 Code models authorization as a flat set of capability-style string scopes defined in `t3code/packages/contracts/src/auth.ts:31-80` and given user-facing descriptions in `t3code/packages/shared/src/authScopeOptions.ts:24-116`:

| Group | Scope literal | What it authorizes |
| :--- | :--- | :--- |
| **Orchestration** | `orchestration:read` | Read threads, status, checkpoints, server config, provider catalogs, PR/issue views, host load, peer link names (`RpcAuthorization.ts:48-108, 127-187`) |
| | `orchestration:operate` | Launch/dispatch/stop threads & workflows, handoffs, scheduled tasks, secret/feedback answers, project creation, triage (`RpcAuthorization.ts:47, 50-51, 65, 70, 111-113, 145-149, 194-196`; `clientRpcPermissions.ts:82-97`) |
| **Filesystem** | `filesystem:read` | Browse host files, search/read workspace files, workspace layout commands, workflow definitions, review diffs (`RpcAuthorization.ts:144, 188-192, 197-203, 224-226`) |
| | `filesystem:write` | Write workspace files (`projectsWriteFile`, `RpcAuthorization.ts:193`) |
| **Terminal** | `terminal:read` | Observe terminal output and metadata (`RpcAuthorization.ts:229, 234`) |
| | `terminal:operate` | Open/attach/write/resize/clear/close shells, stop local preview servers, approve worktree layout commands, save/delete executable workflow definitions (`RpcAuthorization.ts:227-233, 243`; `clientRpcPermissions.ts:28, 76, 94-95`) |
| **Preview** | `preview:operate` | Open/resize/adjust/close browser previews and profiles (`RpcAuthorization.ts:235-242`) |
| **Source control** | `source-control:write` | Commit, push, manage branches/worktrees/repos, mutate PRs and issues (`clientRpcPermissions.ts:37-52, 59-79`) |
| **Diagnostics** | `diagnostics:read` | Trace/process diagnostics, resource telemetry history, usage totals and rate refreshes (`RpcAuthorization.ts:128-136, 220`) |
| **Settings** | `settings:write` | Server settings, keybindings, storage cleanup, issue tracker credentials/bindings, source control sign-in, device host config (`RpcAuthorization.ts:96-97, 114, 168-169, 247-250`; `clientRpcPermissions.ts:29-35, 63-65`) |
| **Providers** | `providers:manage` | Provider/ACP install, sign-in/logout, MCP OAuth sign-in, credentials/secret providers/references, MCP server definitions (`auth.ts:34-35`; `RpcAuthorization.ts:75-92, 116-118, 124-126`) |
| **Maintenance** | `environment:maintain` | Self-updates, desktop update commit, process signaling, DB space reclamation (restarts server) (`RpcAuthorization.ts:93-95, 137`; `clientRpcPermissions.ts:31`) |
| **Access** | `access:read` | Inspect pairing links, connected clients (`subscribeAuthAccess`), and full peer link records (`RpcAuthorization.ts:102, 260`) |
| | `access:write` | Issue/revoke pairing links, revoke clients/devices, approve Connect devices, create guest shares, link/unlink peers (`auth/http.ts:503-597`; `clientRpcPermissions.ts:99-105`) |
| **Relay** | `relay:read` | Inspect managed relay status (`RpcAuthorization.ts:150`) |
| | `relay:write` | Install/update relay client or unlink T3 Connect (`RpcAuthorization.ts:151`) |
| | `relay:configure` | Admin-only relay setup/replacement (excluded from `AuthStandardClientScopes`, present only in `AuthAdministrativeClientScopes`; `auth.ts:156-178`) |
| **Legacy (retired)** | `review:write` | Retained in `AuthEnvironmentScope` only for decoding old tokens; excluded from `AuthGrantScope` and grants no current RPC (`auth.ts:44-45, 75-77`) |

Key design patterns in this taxonomy:
- **Code-execution equivalence**: Operations that cause the host to execute user-supplied commands are intentionally lifted to `terminal:operate` (not `settings:write` or `filesystem:write`) — specifically `workspaceApproveLayoutCommands`, `workflowsSaveDefinition`, `workflowsDeleteDefinition`, and `previewStopLocalServer` (`clientRpcPermissions.ts:28, 76, 94-95`).
- **Credential exfiltration equivalence**: `providers:manage` explicitly owns "where credentials go: secret providers, references, and key-bearing endpoints" (`auth.ts:34-35`), separating ordinary preferences (`settings:write`) from anything that redirects or resolves secrets.
- **Exhaustive compile-time registration & fail-closed lookup**: `RPC_REQUIRED_SCOPES` uses `as const satisfies Readonly<Record<WsRpcMethod, AuthEnvironmentScope>>` (`RpcAuthorization.ts:45-261`), so adding any RPC to `WsRpcGroup` without declaring a scope fails TypeScript compilation. At runtime, `requiredScopeForRpcMethod` throws if a method is absent (`RpcAuthorization.ts:263-272`).
- **Wire evolution without breaking older clients**: T3 introduced finer scopes after shipping an initial 8-scope set (`legacyScopes`, `auth.ts:82-91`). Responses emit both `scopes` (filtered to legacy literals) and `permissions` (the full forward-compatible array, `auth.ts:93-100`). Denials emit both `requiredScope` (mapped through `legacyParents`, e.g. `filesystem:read` → `orchestration:read`, `relay:configure` → `relay:write`) and `requiredPermission` (the exact missing scope, `auth.ts:103-124`). Critically, `legacyParents` expansion is **client-only** for talking to old servers (`sessionGrantsScope`, `auth.ts:102, 133-143`); servers never expand grants.

### 1.2 Payload-Dependent Scope Escalations

Static method-to-scope mapping is insufficient for multiplexed mutation endpoints. T3 enforces payload-dependent escalations in three layers:

1. **Shared contract rules (`clientRpcRequiredScopes` in `t3code/packages/contracts/src/clientRpcPermissions.ts:119-151`)** — evaluated on both client pre-flight and server middleware:
   - `gitPreparePullRequestThread`: when `mode === "worktree" && threadId !== undefined`, escalates from `source-control:write` to `[source-control:write, orchestration:operate]` (`clientRpcPermissions.ts:123-127`).
   - `gitRunStackedAction`: when `threadId !== undefined` and `action` is `"create_pr"` or `"commit_push_pr"`, requires `[source-control:write, orchestration:read]` (`clientRpcPermissions.ts:128-135`).
   - `peerLinksPairLink`: **no privilege amplification** — requires `access:write` *plus* every scope in `mcpClientScopes(input.access)` because the caller receives back a credential it could spend itself (`clientRpcPermissions.ts:136-140`). The HTTP `pairingCredential` endpoint enforces the exact same subset rule (`auth/http.ts:503-517`).
   - `guestShareCreate`: requires `[access:write, orchestration:read]` (`clientRpcPermissions.ts:141-143`).
   - `serverCheckSecretSource`: requires `[settings:write, providers:manage]` because it resolves a caller-named secret reference (`clientRpcPermissions.ts:145-147`).

2. **Server RPC middleware (`requiredScopesForRpcCall` in `t3code/apps/server/src/auth/RpcAuthorization.ts:280-370`)** — runs on every WS RPC via Effect's `RpcScopeAuthorization` middleware (`packages/contracts/src/rpc.ts:2575-2578`; wired per WS session in `ws.ts:3974`):
   - `serverUpdateSettings` (`settings.ts:2104-2149`; `RpcAuthorization.ts:287-294, 344`): inspects every non-`undefined` key in `ServerSettingsPatch` plus `providerInstanceMutation`:
     - `requireConnectDeviceApproval` or `enablePreviewTunnel` → adds `access:write`.
     - `providers`, `providerInstances`, `usageLimitSources`, `textGenerators`, `secretProviders`, `mcpServers`, `providerInstanceMutation`, any project-level `mcpServers` entry defining a `transport`, or `containsSecretReference(patch)` (recursive AST/object walk in `settingsSecretValue.ts:22-26`) → adds `providers:manage`.
     - Removing a secret provider (`entry === null`) also clears referencing settings fields → adds `settings:write`.
     - Any patch carrying `defaultProjectScripts`, `projectScriptOverrides`, or project-override `defaultProjectScripts` (`carriesProjectScripts`) → adds `orchestration:operate` because the host executes saved scripts automatically.
     - Pure `providerInstanceMutation` with an empty patch requires *only* `providers:manage` (`RpcAuthorization.ts:291-293`).
   - `projectsMutate` (`settings.ts:2152-2164`; `RpcAuthorization.ts:362-364`): defaults to `orchestration:operate`, but if `mutation.type !== "project.delete"` and `mutation.scripts !== undefined`, unions with `requiredScopesForServerSettingsPatch({ defaultProjectScripts: mutation.scripts })` (requiring `settings:write` + `orchestration:operate`).
   - `assetsCreateUrl` (`RpcAuthorization.ts:333-343`): escalates from `orchestration:read` to `filesystem:read` for `workspace-file`, `media-file`, `draft-workspace-file`, or `native-app-icon` referencing an `app-path`.
   - Credential-bearing probe RPCs (`deviceSimlockIdentity`, `deviceEasAccount`, `serverListTextGeneratorModels`): if `containsSecretReference(payload)` is true, escalates to `[settings:write, providers:manage]` (`RpcAuthorization.ts:346-353`).
   - `secretsAnswerRequest`: if `answer.type === "reference"`, escalates to `[orchestration:operate, providers:manage]` (`RpcAuthorization.ts:356-361`).
   - `serverRetryResourceTelemetry`: requires `[environment:maintain, diagnostics:read]` (`RpcAuthorization.ts:330-332`).
   - **Provider sign-out slash prompts (`/logout`)**: `sendsProviderSignOutPrompt` (`RpcAuthorization.ts:304-324`, using `isProviderSignOutPrompt` in `CommandPolicy.ts:67-72`) appends `providers:manage` whenever `launchThread`, `message.dispatch`, `queued-run.edit` (with explicit `attachments`), or `delegated_task.request` sends `/logout` with zero attachments — closing a covert channel where an `orchestration:operate` caller could log out a provider account through chat text.

3. **Handler-side checks where payload alone lacks server state**:
   - `ThreadMessageIntake.ts:100-140`: a `queued-run.edit` that omits `attachments` preserves the queued run's existing attachments. For callers without `providers:manage` whose edited text is `/logout`, `withQueuedAttachmentsOnSignOutText` loads the queued message's stored attachments and fails with `rpcAuthorizationError(AuthProvidersManageScope)` if none exist (and attaches the loaded list to the command so a concurrent edit cannot strip them afterwards).
   - `ws.ts:3593-3603` + `RpcAuthorization.ts:391-394`: `deviceList` is `orchestration:read` for ordinary inspection, but passing `retryHostId` or `updateTool` can install or restart tools, so the handler invokes `authorizeEffect(requiredScopeForDeviceList(input), ...)` to require `orchestration:operate`.

### 1.3 Error Typing and Client Surfacing

- **WebSocket RPC**: `RpcAuthorization.layer` fails with `EnvironmentAuthorizationError` (`packages/contracts/src/auth.ts:448-455`) carrying `{ message, requiredScope, requiredPermission }`. Every RPC in `WsRpcGroup` includes `EnvironmentAuthorizationError` in its error union (`packages/contracts/src/rpc.ts:775+`).
- **HTTP API**: `requireEnvironmentScope` (`apps/server/src/auth/http.ts:243-251`) fails with HTTP 403 `EnvironmentScopeRequiredError` (`packages/contracts/src/environmentHttp.ts:199-216`) carrying `{ code: "insufficient_scope", requiredScope, requiredPermission, traceId }`. Invalid/revoked credentials return HTTP 401 `EnvironmentAuthInvalidError` (`environmentHttp.ts:180-197`), and self-revocation returns HTTP 403 `EnvironmentOperationForbiddenError` (`environmentHttp.ts:238-254`).
- **Client handling**:
  - Subscriptions check `isAuthorizationFailure(cause)` (`packages/client-runtime/src/rpc/client.ts:136-139, 451`) and **never retry** authorization failures on their own (preventing hot retry loops against a 403).
  - If initial connection setup (`serverProbe` / `subscribeServerConfig`) fails with `EnvironmentAuthorizationError`, `mapSessionRpcError` turns it into `ConnectionBlockedError({ reason: "permission", hop: "server" })` (`packages/client-runtime/src/rpc/session.ts:160-166`).
  - Client-side commands run through `RpcPermissionGuard` (`packages/client-runtime/src/rpc/client.ts:199-222`) backed by `createCommandPermissions` (`packages/client-runtime/src/state/commandPermissions.ts:15-65`), which fails fast with a localized `EnvironmentAuthorizationError` when the cached `AuthSessionState` lacks a required scope — while keeping the server authoritative.

---

## 2. Runtime-Mode Ceilings & Managed Policy

T3 enforces permission ceilings across **three distinct layers**, all sharing a single 4-level total order (`RuntimeMode` in `t3code/packages/contracts/src/providerPolicy.ts:25-43`):

```
0: approval-required ("Supervised")
1: auto-accept-edits ("Auto-accept edits")
2: auto              ("Auto")
3: full-access       ("Full access")
```

`isRuntimeModeAbove(mode, ceiling)` compares `RUNTIME_MODE_RANK[mode] > RUNTIME_MODE_RANK[ceiling]` (`providerPolicy.ts:34-43`).

### 2.1 Layer 1: Administrator Managed Policy (`limits.maxRuntimeMode`)

- **Fail-closed loading at startup**: `readManagedPolicy` (`packages/shared/src/managedPolicyFile.ts:36-95, 496-604`) reads OS-protected policy locations (`/Library/Managed Preferences/com.t3tools.t3code.plist` or `/Library/Application Support/T3Code/policy.json` on macOS; `HKLM\SOFTWARE\Policies\T3Tools\T3Code` or `C:\Program Files\T3Code\policy.json` on Windows; `/etc/t3code/policy.json` on Linux).
  - Unknown keys are rejected (`onExcessProperty: "error"`, `managedPolicyFile.ts:49-57`) so an older binary never silently ignores a newer restriction.
  - Deploying both a platform profile/registry key and a JSON file is refused rather than merged (`managedPolicyFile.ts:584-602`).
  - Any load/validation error aborts server startup with `SERVER_EXIT_CODE_MANAGED_POLICY` (`managedPolicyFile.ts:28-32`). Release builds ignore `T3CODE_DEV_MANAGED_POLICY_PATH` (`apps/server/src/policy/ManagedPolicy.ts:180-187`).
- **Closing launch-config & provider-side escape hatches**:
  - When `limits.maxRuntimeMode` is set, `makeManagedProviders` (`apps/server/src/policy/managedProviders.ts:300-353`) automatically locks **every** driver's launch config fields (`binaryPath`, `launchArgs`) and its **entire** `environment` (`environment: "all"`), because user-editable env vars like `CLAUDE_CONFIG_DIR`, `PATH`, or `NODE_OPTIONS` would let a user bypass the ceiling.
  - In `ClaudeAdapterV2.ts:5048-5066, 13848`, when `runtimePolicy.maxRuntimeMode !== undefined`, `permissionResultFromDecision` strips `suggestion.type === "setMode"` from `acceptForSession` permission updates so Claude cannot switch itself to a broader permission mode via an approval suggestion.
  - In `ThreadLaunchService.ts:337-362` and `TaskFolders.ts:253-268`, project worktree/layout commands asked by an agent only run when the caller is in `full-access` and `maxRuntimeMode` allows it.
  - Clients only receive `ManagedPolicySummary` (`contracts/src/managedPolicy.ts:139-148`; `ManagedPolicy.ts:127-172`), which strips server-only secrets/feed URLs while exposing `organization`, `lockedSettings`, `limits.maxRuntimeMode`, `limits.providers.lockedInstanceFields`, etc.

### 2.2 Layer 2: Provider & Folder Runtime-Mode Limits (`server.getProviderRuntimeModeLimits`)

Distinct from the administrator's hard `maxRuntimeMode` ceiling, `serverGetProviderRuntimeModeLimits` (`packages/contracts/src/rpc.ts:610, 843-849`; `packages/contracts/src/server.ts:169-194`; `apps/server/src/ws.ts:2717-2723`; `ProviderRegistry.ts:1389-1398`) answers which modes a provider **cannot run in a specific folder (`cwd`)** due to provider-native settings:
- Schema: `ProviderRuntimeModeLimit = { mode: RuntimeMode, reason: "managed-settings" | "user-settings" | "project-settings" | "settings" }` (`server.ts:169-185`).
- Implementation: Currently implemented by `ClaudeDriver` (`apps/server/src/provider/Drivers/ClaudeDriver.ts:528-544`), calling `resolveClaudeModeAvailability` (`ClaudeAdapterV2.ts:4096-4166`). Without spawning Claude, it inspects `remote-settings.json`, custom-home `settings.json`, Claude SDK `resolveSettings({ cwd, settingSources })`, and launch-arg settings for `disableAutoMode === "disable"` and bypass-disable flags, returning the broadest disabling source (`managed-settings` > `user-settings` > `project-settings` > `settings`).
- Behavior: Unlike `maxRuntimeMode`, `ProviderRuntimeModeLimit` is **advisory at selection time** ("The mode stays selectable by every caller; clients show it as unavailable with the reason", `server.ts:178-179`). At turn execution, `claudeRuntimeQueryPolicyForRuntimePolicy` (`ClaudeAdapterV2.ts:3932-3942`) downgrades `bypassPermissions` to `auto` (or `default` if `autoDisabled`) and forces the approval callback on (`installPermissionCallback = true`), while `claudeAutoModeUnavailableNotice` (`ClaudeAdapterV2.ts:4172-4188`) explains why Claude fell back to asking.

### 2.3 Layer 3: Per-Caller, Peer-Link, and Delegated-Task Ceilings

- **MCP / Peer-link access tiers**: `AuthMcpClientAccess` (`contracts/src/auth.ts:270-290`) pairs a runtime-mode ceiling with scope grants:
  - `read-only` → `[orchestration:read]`
  - `approval-required` / `auto-accept-edits` / `auto` → `[orchestration:read, orchestration:operate]`
  - `full-access` → `[orchestration:read, orchestration:operate, settings:write, source-control:write]`
- **Narrowing-only header (`T3-Mode-Limit`)**: When one T3 environment forwards an agent's MCP call to a linked peer, it sends `T3-Mode-Limit: <runtimeMode>/<interactionMode>` (`McpInvocationContext.ts:62-68, 102-120`). `clientModeCeiling` takes `min(approved, asked)` — a caller can only narrow below its link's approved access, never widen.
- **Composing with host managed ceiling**: `McpHttpServer.ts:307, 392` calls `withRuntimeModeCeiling(asked, runtimeModeCeiling)` (`McpInvocationContext.ts:122-147`), clamping an approved client's effective ceiling to `min(asked, hostMaxRuntimeMode)` so calls that omit `runtimeMode` default cleanly under the host's ceiling rather than failing.
- **TOCTOU lock protection (`DispatchModeLimit`)**: In `McpToolAccess.ts:223-264`, `writesThreads` checks the target thread's mode up front, then provides `DispatchModeLimit` into the orchestrator command dispatch. `Orchestrator.ts:6228-6252` rechecks `narrowToCeiling(DispatchModeLimit, runtimeModeCeiling)` **under the orchestrator's command lock** — catching the race where a user raises a thread's mode while an agent's call is in flight.
- **Peer-forwarding pre-check**: `PeerForwarding.assertWithinLinkAccess` (`apps/server/src/peer/PeerForwarding.ts:145-165, 181`) refuses explicitly requested modes above the link's granted `access` locally with a clear message naming the link, before sending the call over the wire.

### 2.4 How Ceilings Map Across Providers

Because T3 exposes one unified 4-value `RuntimeMode` rather than native provider settings, each adapter translates `RuntimeMode` into native controls and declares `supportedRuntimeModes`:
- **Codex** (`CodexAdapterV2.ts:861-909`):
  - `approval-required` → `approvalPolicy: "untrusted"`, `approvalsReviewer: "user"`, `sandboxPolicy: { type: "readOnly" }`
  - `auto-accept-edits` → `approvalPolicy: "on-request"`, `approvalsReviewer: "user"`, `sandboxPolicy: { type: "workspaceWrite" }`
  - `auto` → `approvalPolicy: "on-request"`, `approvalsReviewer: "auto_review"`, `sandboxPolicy: { type: "workspaceWrite" }`
  - `full-access` → granular approval policy (`mcp_elicitations: true`, all other prompts `false`), `sandboxPolicy: { type: "dangerFullAccess" }`
- **Claude** (`ClaudeAdapterV2.ts:3870-3960`): `approval-required` → `default`, `auto-accept-edits` → `acceptEdits`, `auto` → `auto`, `full-access` → `bypassPermissions` (with `managedCeiling` stripping `setMode` approval suggestions).
- **ACP providers** (`packages/provider-acp/src/server/clientPolicy.ts:190-303` and `packages/provider-acp/src/server/adapter.ts:9460-9501`):
  - Client-side permission disposition enforces `approval-required` → ask (deny without approval), `auto-accept-edits` → auto-allow `edit`/`delete`/`move` strictly when all canonicalized symlink-resolved paths stay inside `cwd`/writable roots (unknown paths fail closed to `ask`), `full-access` → allow.
  - **ACP session-mode option gating**: `adapter.ts:9460-9495` drops any ACP `mode`/`collaboration_mode` config option unless `flavor.runtimeModeForSessionMode(value)` maps it to a known `RuntimeMode <= ceiling` — preventing an ACP provider's own mode option from smuggling a skip-approval mode past the ceiling.
  - Similarly, `delegatedTaskModes.ts:102-127` (`refuseAgentModePick`) forbids any non-`full-access` caller from picking a provider's native session-mode option on delegated tasks.
- **Providers supporting a subset of modes** (e.g., Muse `["approval-required", "full-access"]`, Pi `["approval-required", "auto-accept-edits", "full-access"]`, OpenCode all 4):
  - At turn start, `providerRuntimeMode` (`RuntimePolicy.ts:82-91`) falls back to `"approval-required"` if the thread's mode is not in `supportedRuntimeModes`.
  - On delegated tasks (`delegatedTaskModes.ts:39-75`), an **inherited** unsupported mode steps down to the broadest supported mode `<= parentMode`, whereas an **explicitly requested** unsupported mode is refused (`invalid_request`).

### 2.5 Refuse vs. Clamp, Existing Threads Above Ceiling, and Client UI

| Context | Refuse or Clamp? | Primary Source |
| :--- | :--- | :--- |
| Managed policy sets `defaultRuntimeMode > maxRuntimeMode` | **Refuse startup** (`ManagedPolicyFileError`) | `apps/server/src/policy/managedSettings.ts:399-408` |
| Existing user `defaultRuntimeMode` setting > `maxRuntimeMode` | **Clamp** on read (`clampDefaultRuntimeModes`) | `apps/server/src/policy/managedSettings.ts:441-443` |
| Create thread, change thread mode, or start/steer turn > `maxRuntimeMode` | **Refuse** (`OrchestratorRuntimeModeAboveCeilingError`, judged over planned domain events: `thread.created`, `thread.runtime-mode-updated`, `run.created`, `run-attempt.created`) | `DispatchModeLimit.ts:73-94`; `Orchestrator.ts:6254-6277` |
| Turn start / restart continuation on pre-existing thread > `maxRuntimeMode` | **Refuse** (`RuntimePolicyAboveCeilingError` in `RuntimePolicyV2.resolve`; paused in queue without hold in `Orchestrator.ts:2707-2709`; handled in `RestartContinuation.ts:373`) | `RuntimePolicy.ts:36-53, 93-129`; `Orchestrator.ts:2707-2709` |
| Commands on pre-existing thread > `maxRuntimeMode` that start no work or lower the mode | **Allowed** so the user can step the thread down below the ceiling | `DispatchModeLimit.ts:70-71` |
| Outside MCP client approved above host's `maxRuntimeMode` | **Clamp** effective ceiling (`withRuntimeModeCeiling`) when mode omitted; **refuse** explicit mode above ceiling (`runtime_mode_escalation_denied`) | `McpInvocationContext.ts:122-147`; `delegatedTaskModes.ts:49-56` |

**Client UI for capped & read-only controls**:
- **Mode picker**: `resolveRuntimeModeOptions` (`apps/web/src/components/chat/runtimeModeConfig.ts:138-155`) keeps every mode in the list and marks disallowed ones with `disabledReason` (managed policy denial takes precedence over folder-level `ProviderRuntimeModeLimit`).
- **Pre-existing thread above ceiling**: `ChatComposer.tsx:1062-1080, 2881-2909` computes `runtimeModeCeilingDenial` and `runtimeModeCeilingFallback = clampManagedRuntimeMode(managedPolicy, compatibleRuntimeMode, compatibleRuntimeModes)` and renders a warning banner (`BuildingIcon`, `"<Org> limits threads to <Mode>."`) with a one-click **"Switch to `<fallback>`"** button.
- **Locked provider settings**: `managedInstanceLocks` (`apps/web/src/state/managedPolicy.ts:50-76`) derives `configKeys`, `environmentNames`, and `wholeEnvironment` (true whenever `maxRuntimeMode` is active) so settings UI renders locked controls with `"Managed by <org>."`.
- **Agent approval page**: `AuthMcpApprovalDetails.runtimeModeCeiling` (`contracts/src/auth.ts:630-633`; `ConnectAgentSurface.tsx:447-449`) disables access levels above the ceiling before approval is even granted.

---

## 3. Device / Peer Revocation & Visibility

### 3.1 Stored Metadata & Tracking

T3 tracks three distinct credential/device records in SQLite, plus peer links:

1. **Client sessions (`auth_sessions`, `apps/server/src/persistence/AuthSessions.ts:24-45, 227-266`)**:
   - Persisted fields: `session_id`, `subject`, `scopes` (JSON), `method` (`browser-session-cookie | bearer-access-token | dpop-access-token`), `client_label`, `client_ip_address`, `client_user_agent`, `client_device_type` (`desktop | mobile | tablet | bot | unknown`), `client_os`, `client_browser`, `issued_at`, `expires_at`, `last_connected_at`, `revoked_at`, and `proof_key_thumbprint`.
   - Live connection state: `SessionStore` holds an in-memory `connectedSessionsRef` map (`sessionId -> active connection count`, `SessionStore.ts:567, 649-684`), exposes `connected: boolean` and `current: boolean` on `AuthClientSession` (`contracts/src/auth.ts:391-403`), and keeps expired sessions with an active socket visible in `listActive` (`AuthSessions.ts:336`).
2. **Trusted T3 Connect devices (`auth_connect_devices`, `apps/server/src/persistence/AuthConnectDevices.ts:13-19, 63-72`)**:
   - Persisted fields: `proof_key_thumbprint` (PK), `client_json`, `approved_at`.
   - Deterministic 8-character `verificationCode` (`XXXX-XXXX`, `contracts/src/auth.ts:343-350`) derived from the proof key thumbprint so approver and waiting device can compare codes out of band.
3. **Pending pairing links / Connect approval requests (`auth_pairing_links`, `contracts/src/auth.ts:363-380`)**:
   - `id`, `scopes`/`permissions`, `subject`, `label`, `createdAt`, `expiresAt`, and optional `connectDeviceRequest: { verificationCode, client }`.
4. **Outbound peer links (`peer_environment_links`, `apps/server/src/peer/PeerLinks.ts:140-151`)**:
   - `environment_id`, `secret_name` (bearer token in `ServerSecretStore`), `label`, `urls_json`, `access` (`AuthMcpClientAccess`), `linked_at`, `expires_at` (sliding expiry refreshed via `T3-Link-Expires-At` header, `McpInvocationContext.ts:74`), `last_reached_at`, `last_error`, `fenced`.

### 3.2 Revocation Operations & Race Closures

All revocation endpoints require `access:write` (`apps/server/src/auth/http.ts:530-605`):
- **Revoke one client session (`revokeClientSession`, `EnvironmentAuth.ts:1496-1521`)**:
  - Rejects self-revocation (`currentSessionId === targetSessionId` → 403 `current_session_revoke_not_allowed`, `EnvironmentAuth.ts:1509-1511`; `auth/http.ts:555-558`).
  - **Device-key cascading**: If the target session is bound to a `proofKeyThumbprint` different from the caller's own device, revoking it calls `revokeConnectDevice(proofKeyThumbprint)`, which atomically (under `connectTrustLock`) removes the device from `auth_connect_devices` **and** revokes every session sharing that proof key (`revokeByProofKey`, `EnvironmentAuth.ts:1359-1371`). Otherwise a revoked T3 Connect device could immediately mint a new session using its still-trusted key.
  - If the target shares the caller's own proof key (e.g., another tab/session on the same device), only the single `sessionId` is revoked so the caller doesn't cut itself off (`EnvironmentAuth.ts:1514-1519`).
- **Revoke all other devices/sessions (`revokeOtherClientSessions`, `EnvironmentAuth.ts:1523-1539`)**:
  - Under `connectTrustLock`, deletes every trusted Connect device except the caller's (`revokeConnectDevicesExcept`), revokes every session except `currentSessionId` (`revokeAllExcept`), and increments `otherSessionRevocations`.
  - **In-flight issuance race guard**: Bootstrap exchanges and approvals capture `otherSessionRevocations` before starting and fail with `"All other sessions were revoked before this one was issued."` if the counter advanced before issuance completed (`EnvironmentAuth.ts:963-974`).
- **Startup policy sweep (`revokePairedClientsThePolicyDisallows`, `EnvironmentAuth.ts:1762, 1824-1856`)**: When a managed policy removes `remote` or `connect`, the server revokes disallowed persisted sessions and pairing links on startup.
- **Unlinking a peer (`PeerLinks.ts:699-728`)**: Deletes the local `peer_environment_links` row and secret, then makes a best-effort RFC 7009 `POST /oauth/mcp/revoke` (`McpOAuth.ts:100`) to end the session on the peer (`endedThere: boolean`).

### 3.3 Active Connection Teardown

T3 terminates active connections promptly on revocation or expiry using `SessionStore.awaitInvalidation(sessionId, proofKeyThumbprint)` (`apps/server/src/auth/SessionStore.ts:1260-1339`):
1. **Subscribe-before-read**: Subscribes to `changesPubSub` *before* querying `auth_sessions`, closing the race where revocation lands during WebSocket upgrade (`SessionStore.ts:1266-1277`).
2. **Event-driven + timer wakeup**: Races `PubSub.take` (waiting for `clientRemoved` matching any session in the connection's renewal chain) against `Effect.sleep(remaining)` until `expiresAt` (`SessionStore.ts:1293-1312`).
3. **Renewal-chain scope check**: When a DPoP-bound session expires, `awaitInvalidation` checks `latestSessionByProofKey` for a successor session, **and closes the socket if the successor dropped any scope the socket opened with** (`SessionStore.ts:1322-1335`: `!original.value.scopes.every((scope) => successor.value.scopes.includes(scope))`).
4. **Universal transport racing**: Every long-lived stream races its handler against `awaitInvalidation` via `Effect.raceFirst`:
   - Main RPC WebSocket (`apps/server/src/ws.ts:4068-4082`, also bracketed by `markConnected` / `markDisconnected`)
   - MCP HTTP SSE/streams (`apps/server/src/mcp/McpHttpServer.ts:335`)
   - Preview tunnel & browser stream (`PreviewTunnel.ts:189`, `ServerBrowserStream.ts:220`)
   - Device hub proxy & milestone stream (`DeviceHubProxy.ts:220`, `MilestoneEvents.ts:82`)

### 3.4 Visibility and Client UX on Revocation or Downgrade

- **Live access view (`subscribeAuthAccess`)**: Clients with `access:read` subscribe to a revisioned stream (`AuthAccessStreamEvent`: `snapshot`, `pairingLinkUpserted/Removed`, `clientUpserted/Removed`; `contracts/src/auth.ts:405-482`; `packages/client-runtime/src/state/auth.ts:38-72`).
- **Device & session rows**: `ConnectedClientListRow` (`apps/web/src/components/settings/AuthorizedClientsSettings.tsx:509-587`) renders:
  - Live/offline dot with tooltip (`"Connected for <duration>"` or `"Last connected at <time>"` or `"Not connected yet."`)
  - Primary label + `"This device"` badge for `current`
  - Device type, OS, browser, IP address, and granted scope summary
  - Per-row `"Revoke"` button (hidden on `current`, disabled without `access:write`)
  - Separate `ConnectDeviceApprovalSettings.tsx:41-189` shows pending approval requests with verification codes (`Approve` / `Deny`) and trusted Connect devices (`Trusted since <approvedAt>`, `Revoke`).
- **Pairing dialog scope selection**: `AuthorizedClientsSettings.tsx:745-835` offers `"Read only"` and `"Standard"` presets plus per-scope checkboxes filtered to `delegatableScopes` (what the caller itself holds), with inline warnings when granting `terminal:operate`, `access:write`, or `relay:configure`.
- **Client UX when revoked**: When the server drops the socket and rejects reconnection with 401 (`EnvironmentAuthInvalidError`), `EnvironmentSupervisor` transitions to `phase: "blocked"` (`packages/client-runtime/src/connection/supervisor.ts:1322-1340`), halting retry loops. `presentConnectionDiagnosis` (`packages/client-runtime/src/connection/diagnosis.ts:159-161, 288-297`) renders `"T3 Code on {host} did not accept this device"` with the actionable step: `"This device's sign-in to {host} expired or was revoked. Pair it again with a new pairing link from {host}."`
- **Client UX when scopes are narrowed/missing**: `SessionPermissions.tsx:9-59` lists every scope as `"Allowed"` or `"Not granted"` (or `sessionPermissionsUnavailableMessage` when disconnected/rejected); `commandPermissions.ts` disables gated actions and surfaces typed `EnvironmentAuthorizationError` messages without retry loops.

---

## 4. Fit vs. Mismatch with Shaman

### 4.1 Shaman's Current Security & Pairing Model (Primary Sources)

- **Authentication & Pairing (`CONTEXT.md:526-545`, ADR-0077)**: A Pairing is a one-way, durable mutual-TLS key-pinning relationship formed by redeeming a one-time Invite. Both a Server and a thin Client (phone) pair identically — "nothing the Serving side could be told about its Peer is anything it could check" (ADR-0077:7, 13-15). There is no central broker or token issuer; a Relay carries encrypted bytes and holds no trust (`CONTEXT.md:551`).
- **Current route boundary (`src/serving.rs:2393-2437`, `crates/shaman-pairing-wire/src/pairing.rs:82-250`)**: Binary split in `peer_route_class`: `LoopbackOnly` (Broker routes), `Administration` (`POST /v1/settings`, `/v1/server/stop`, `/v1/pairing/*`, `/v1/relays/*`, `/v1/server/identity/*`, `/v1/providers/*`, `/v1/events`, `/v1/onboarded`, `/v1/update/*`, `/v1/workspaces/recent`), and `Api` (everything else — every enrolled Peer gets the exact same Session/Workspace/Checkout/Brokered-Subagent API).
- **Identity propagation (`crates/shaman-pairing/src/lib.rs:493-532`, `src/server/brokered.rs:51-84`, ADR-0095)**: The Serving listener authenticates the Peer's mTLS key (`PeerRecords::enrolled`, constant-time key compare in `src/serving.rs:248-253`), strips/stamps `x-shaman-forwarded-peer` (`ForwardedPeer { fingerprint, name }`) proven by an in-process secret `x-shaman-forwarded-author-proof`, and proxies to the local Session API. Currently, only remote brokered Subagent owning-peer routes distinguish one Peer from another (`src/server/brokered.rs:78-84`; ADR-0095:8).
- **Approval Posture (`CONTEXT.md:310-312`, `crates/shaman-protocol/src/lib.rs:3549-3680`, `src/sessions/posture/table.rs:17-136`)**: Deliberately native per Provider (ADR-0026) — **not** collapsed into a synthetic mode enum. Crucially, Shaman *already* has a total-ordered 4-level lattice `PostureLevel` (`AsksForConsent < RunsRoutineWork < RunsContained < RunsUnrestricted`, `#[derive(Ord, PartialOrd)]`) with `PostureLevel::of(&ApprovalPosture)`, `PostureLevel::canonical(PostureColumn)`, and a compile-time + unit-test invariant that cross-provider translation never widens (`table.rs:441-452`). However, ADR-0095 currently specifies that remote brokered Subagents inherit the spawner's posture "ignoring any Serving Server's own Provider Settings" (`CONTEXT.md:311`), with no Serving-side posture ceiling yet.
- **Peer metadata & revocation (`src/serving.rs:233-280, 560-573, 1256-1300, 3142-3231`, `crates/shaman-protocol/src/lib.rs:3314-3323`)**: `StoredPeer` currently stores only `{ id, public_key, name, offer }` (no `paired_at`, `last_seen_at`, or live connection status). On `remove_peer`, Shaman already does several things right: removes the peer, flips its `Revocation` `AtomicBool` + wakes `Notify` to immediately tear down active mTLS connections (`src/serving.rs:3063, 3145-3231`), persists a tombstone in `revoked-peers.json` (`src/serving.rs:131, 1276, 1655-1664`), and broadcasts `gone_peers` so `src/server/brokered/cleanup.rs` stops and cascade-deletes every peer-owned remote Subagent (ADR-0095:21). There is no bulk "revoke all peers" operation yet.

### 4.2 Patterns That Transfer Cleanly to Shaman

| T3 Pattern | How it maps onto Shaman (#1057 / #1058) |
| :--- | :--- |
| **Small, coarse access levels rather than flat all-or-nothing (`AuthMcpClientAccess` + route gating)** | Rather than 17 scopes, Shaman can attach a **Server-owned access profile** to `StoredPeer` (chosen by the Serving user at Invite creation or edited later per Peer — *never* self-declared by the redeemer, preserving ADR-0077). Carry that resolved policy in `ForwardedPeer` (proven by `x-shaman-forwarded-author-proof`) so both `serving.rs` route gating and `src/server/` handlers enforce it in one place. |
| **Exhaustive compile-time route classification (`RPC_REQUIRED_SCOPES satisfies Record<WsRpcMethod, ...>`)** | Upgrade `peer_route_class` (`src/serving.rs:2393-2437`) from a blocklist (`else { PeerRouteClass::Api }`) to an **exhaustive allowlist / typed capability table** paired with `crates/shaman-pairing-wire/src/pairing.rs` (checked by CI/tests). A newly added Session API route should fail tests until its Peer access class (e.g. read-only vs. interactive/operate vs. destructive vs. remote-subagent) is explicitly assigned. |
| **Payload-dependent escalation & server-state checks** | Watch for Shaman routes whose power depends on payload or target: e.g. `POST /v1/sessions` with an explicit `approval_posture` override, `POST /v1/sessions/{id}/approval-posture` raising posture, `POST /v1/sessions/{id}/approvals/{id}/decision` accepting a command, `POST /v1/workspaces/clone`, `POST /v1/checkouts/remove`, `POST /v1/brokered-subagents` (remote agent spawning), and `POST /v1/sessions/{id}/prompts` carrying `Author::Sidekick`. Enforce payload-sensitive checks in the Session API handlers using `ForwardedPeer`. |
| **Refuse (not silently clamp) explicit escalations; keep pre-existing sessions intact with a clear step-down path** | Directly transferable to **#1058**. Shaman can express a Serving-side or per-Peer posture ceiling using its existing **`PostureLevel`** enum (`src/sessions/posture/table.rs:20-30`). For peer-initiated Sessions and `POST /v1/sessions/{id}/approval-posture`, **refuse** explicit posture requests where `PostureLevel::of(&requested) > ceiling` with a typed `SessionErrorCode` (avoiding silent surprise). For `POST /v1/brokered-subagents` / `PUT .../remote-parent-posture` where posture is inherited from Server A rather than chosen by Server B's user, **clamping** the inherited posture via `min(PostureLevel::of(&spawner), ceiling).canonical(column)` (just like T3's `withRuntimeModeCeiling` for outside MCP clients) lets remote Subagents keep working under Server B's ceiling without breaking Server A's parent Session — or refusing when policy requires strict consent. |
| **Closing secondary ceiling bypasses (ACP modes, approval suggestions)** | Shaman already withholds ACP mode `Model Option`s from Agents/Subagents (`CONTEXT.md:40`). If #1058 adds a Serving-side posture ceiling, also verify that: (a) `ApprovalPosture` updates (`apply_approval_posture_command`) and live `PUT /v1/sessions/{id}/remote-parent-posture` cannot exceed the ceiling; (b) `Accept for Session` (`Decision`) on Claude cannot apply a `setMode` elevation past the ceiling (T3's `ClaudeAdapterV2.ts:5062-5064` catch!); and (c) `POST /v1/sessions/{id}/approvals/{id}/decision` is appropriately gated for read-only Peers. |
| **TOCTOU recheck under store lock** | Like T3's `DispatchModeLimit` recheck inside the orchestrator lock, check Peer access level / posture ceiling inside `SessionStore`'s mutex when mutating posture or admitting a Turn, so a concurrent Setting or Peer-access change cannot be raced. |
| **Peer visibility metadata (`paired_at`, `last_seen_at`, live `connected` indicator) + bulk revocation** | Extend `StoredPeer` (`src/serving.rs:562`) and `protocol::Peer` (`crates/shaman-protocol/src/lib.rs:3314`, additively for Pairing/local wire) with `paired_at`, `last_seen_at` (throttled writes or in-memory + periodic flush), and live `connected` count from active mTLS connections (analogous to T3's `connectedSessionsRef`). Add a "revoke all peers" (`remove_all_peers`) operation backed by Shaman's existing `Revocation` + `revoked-peers.json` + `gone_peers` cascade cleanup. |
| **Live downgrade / revocation teardown & non-retry blocked UX** | Shaman already tears down active mTLS connections via `Revocation` (`src/serving.rs:3063, 3222`) and maps tombstoned rejections to `RemoteStatus::Revoked` (`shaman-protocol/src/lib.rs:3335`). If a Peer's access level is **downgraded** live (without revoking the Pairing), re-evaluate Peer permissions per request in `forward_peer_api` (reading live `PeerRecords` rather than caching static scopes on connection open, improving on T3's per-socket static scope snapshot) and close active SSE streams if a Peer loses stream access. Ensure clients do not retry 403/permission-refused requests in a loop (`isAuthorizationFailure` pattern). |

### 4.3 Patterns That Do NOT Fit Shaman (Avoid)

| T3 Pattern | Why it mismatches Shaman |
| :--- | :--- |
| **17-scope OAuth/DPoP token matrix & per-client scope picker checkboxes** | T3's scope system exists to authorize browser cookies, bearer tokens, DPoP keys, OAuth MCP clients, guest shares, preview tunnels, and terminal WebSockets over HTTP. Shaman has **no OAuth server, no bearer access tokens for Peers, no terminal/preview/filesystem RPCs over Pairing**, and no cross-Peer delegation of invites (`a Remote shares its work, not its administration`, `CONTEXT.md:539`). Exposing 17 checkboxes would add massive UX and wire complexity for capabilities Shaman does not expose to Peers. |
| **Synthetic unified `RuntimeMode` replacing native Provider postures** | T3 replaces Claude/Codex/ACP native approval settings with one synthetic 4-value `RuntimeMode`. Shaman deliberately keeps native Provider postures user-facing (ADR-0026, `CONTEXT.md:311`) and uses `PostureLevel` (`src/sessions/posture/table.rs`) strictly as an internal comparison/translation lattice. Do **not** replace `ApprovalPosture` with a synthetic mode enum; apply ceilings *via* `PostureLevel`. |
| **Trusted Relay / T3 Connect device approval (`connectDeviceVerificationCode`, `relay:configure`)** | T3's Relay ("T3 Connect") issues short-lived bootstrap credentials to devices under the same account, requiring a second-stage "approve Connect device" workflow because the Relay is a trusted credential broker. Shaman's Relay is explicitly **untrusted** (`CONTEXT.md:551`, ADR-0045/0046) and never mints trust; every Pairing already requires an explicit one-time Invite (or short PAKE code) redeemed directly against the Serving Server's pinned key. Copying T3 Connect's device-approval queue would duplicate the Invite ceremony for a threat model Shaman already prevents cryptographically. |
| **Self-declared client metadata (`client_device_type`, `os`, `browser`, `software_id`) trusted for policy** | ADR-0077 explicitly notes that a hostile redeemer can claim any kind/metadata it wants. While optional display metadata (like Peer name) is fine for readability, **no authorization or ceiling decision in Shaman may depend on Peer-declared metadata** — only on the Serving Server's own `StoredPeer` record keyed by pinned mTLS public key fingerprint. |
| **Enterprise MDM / OS-registry `ManagedPolicy` file & startup abort** | T3's `/Library/Managed Preferences` / Win32 `HKLM` registry policy solves enterprise MDM lock-down of local users on corporate laptops (including locking `binaryPath`/`environment` and refusing to boot on unknown keys). Shaman's Map #1053 targets **user-controlled remote & peer security posture** (protecting a user's machine from paired Peers and remote Agents), configured through Shaman's existing Config Document / Settings schema (`crates/shaman-protocol/src/settings.rs` + `src/settings.rs`). MDM registry readers and FFI advapi32 bindings are out of scope. |
| **Peer-link forwarding header (`T3-Mode-Limit`) and OAuth token sliding expiry** | Shaman's Pairings are durable pinned mTLS keys with no silent expiry (`CONTEXT.md:531`) and no remote-of-remote hopping (ADR-0044, ADR-0095). For remote brokered Subagents, Shaman already carries explicit `spawner_posture`, `ancestor_depth`, and concurrency caps in typed JSON request bodies (`SpawnBrokeredSubagentRequest`, `SendBrokeredDelegationRequest`, `UpdateRemoteParentPostureRequest`) rather than ad-hoc HTTP headers. |
| **Static scope capture at connection upgrade (`RpcAuthorization.layer(session.scopes)`)** | T3 binds `session.scopes` once when the WebSocket upgrades (`ws.ts:3974`), relying on `awaitInvalidation` to kill the socket if a renewal drops scopes. In Shaman, `forward_peer_api` runs per HTTP request over the mTLS connection, so reading the Peer's current access level from `PeerRecords` on every proxied request makes live downgrades take effect immediately without requiring session renewal machinery. |

---

## 5. Actionable Takeaways for Downstream Tickets

- **For #1057 (Per-peer access levels, route authorization, remote-agent gating)**:
  1. Replace the default-allow `else { PeerRouteClass::Api }` in `src/serving.rs:2434` with an exhaustive route-capability table verified against `crates/shaman-pairing-wire/src/pairing.rs`.
  2. Attach a small, Serving-user-owned access level (e.g., read-only vs. standard/operate, plus explicit remote-subagent/Sidekick gating if desired) to `StoredPeer` and propagate it inside `ForwardedPeer` on every proxied request.
  3. Add additive Peer visibility fields (`paired_at`, `last_seen_at`, live `connected`) and a bulk "revoke all peers" command reusing `Revocation` + `revoked-peers.json` + `gone_peers`.
  4. Audit payload-sensitive routes (`POST /v1/sessions`, `/approval-posture`, `/approvals/{id}/decision`, `/workspaces/clone`, `/checkouts/remove`, `/brokered-subagents`) rather than relying solely on HTTP method/path.
- **For #1058 (Approval-posture ceilings for peer-initiated work and remote brokered subagents)**:
  1. Build ceilings directly on Shaman's existing `PostureLevel` lattice (`src/sessions/posture/table.rs:20-30`) — preserving native Provider postures (ADR-0026).
  2. Decide explicitly per surface whether exceeding a ceiling **refuses** (recommended for direct Peer session creation & posture overrides, matching T3's `OrchestratorRuntimeModeAboveCeilingError`) vs. **clamps** (attractive for inherited `spawner_posture` on remote brokered Subagents, matching T3's `withRuntimeModeCeiling`, while surfacing the clamped posture to both sides).
  3. Preserve pre-existing Sessions that sit above a newly lowered ceiling (refusing new Turns until stepped down, while keeping mode-lowering and read/interrupt actions open) and strip Claude `setMode` approval suggestions when a ceiling is active (`ClaudeAdapterV2.ts:5062-5064`).

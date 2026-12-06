# T3 Code Issue Tracker Abstraction & Jira-Readiness Model

> **Research ticket:** [#1045](https://github.com/jake-tucker/shaman/issues/1045) (parent map [#1043](https://github.com/jake-tucker/shaman/issues/1043))
> **Primary sources inspected:**
> - T3 Code repository at commit `452355aa87990bd78d99dcedb2d61d1a75128fa5` (`references/t3code/`)
> - GitHub Docs: GraphQL API (`Issue`, `IssueStateReason`, `closedByPullRequestsReferences`, `issueTemplates`, `planningStatuses`) and `.github/ISSUE_TEMPLATE` YAML issue forms & `config.yml`
> - Atlassian Jira Cloud REST API v3: `/rest/api/3/search/jql`, `/rest/api/3/issue/{key}`, `/rest/api/3/issue/{key}/transitions`, `/rest/api/3/mypermissions`, `/rest/api/3/user/assignable/search`, Atlassian Document Format (ADF), and JSM `sd.public.comment` / `jsdPublic`

---

## Executive Summary

T3 Code models issue tracking as a **provider-neutral port (`IssueTrackerApi`) decoupled from source control (`SourceControlProvider`)**, with two concrete driver classes:

1. **Git-host trackers** (e.g., GitHub, GitLab, Forgejo, Azure DevOps, TanStack Source) exposed optionally on a `SourceControlDriverInstance.issues`, automatically bound to a project via its git remotes (`RepositoryIdentity`), and reusing the host's CLI/token credentials.
2. **Standalone trackers** (e.g., Jira Cloud, Linear) implementing `StandaloneIssueTrackerApi`, configured with their own multi-account credentials (`IssueTrackerAccountId`, secret token + non-secret fields such as Jira `site` and `email`), and explicitly bound to projects via `IssueTrackerProjectBinding` rows in SQLite.

Every place where a naive GitHub-only design would paint Jira into a corner is structurally prevented in T3's contract:
- **No `open`/`close` booleans or hardcoded close actions**: states are `IssueState { category, name, closeReason? }` paired with per-issue `states[]` in workflow order, mutated solely via `setState(name)`.
- **No integer issue numbers or `owner/repo` assumptions**: `scope`, `key`, and `displayKey` are opaque strings (`"owner/repo"` + `"123"` + `"#123"` vs `"ENG"` + `"ENG-123"` + `"ENG-123"`).
- **Separate capability, permission, and scope-writability layers**: static `IssueCapabilities`, per-issue `IssueViewerPermissions`, and server-enforced `writable` (cross-repo read-only lending).
- **Per-scope cursor maps (`IssueListCursors`)** rather than a single cursor or numeric offset, accommodating GitHub GraphQL cursors, Jira `nextPageToken`, and multi-scope merges.
- **Explicit Jira-specific seams built into the neutral contract**: `IssueAssigneeCandidate.id` + `assigneeSearch` (for GDPR `accountId` and post-paged filtering), `internalComments` + `commentAudiences` + `IssueComment.internal` (for Jira Service Management private notes, defaulting safely to `internal`), and ADF-to-Markdown lossy-edit protection.

---

## 1. Identity, Accounts & Scoping

### 1.1 `IssueTrackerKind` vs `SourceControlProviderKind`

T3 brands `IssueTrackerKind` independently from `SourceControlProviderKind` (`packages/contracts/src/issue.ts:21-31`):
- Git hosts with issue trackers reuse their provider spelling (`github`, `gitlab`, `forgejo`, `azure-devops`, `tanstack-source`).
- Standalone trackers get their own kinds (`jira`, `linear`).
- As the contract notes, the two sets are neither equal nor nested: Bitbucket is a git host with no tracker, while Jira and Linear are trackers with no git host.

In `IssueTrackerRegistry` (`apps/server/src/issue/IssueTrackerRegistry.ts:39-46`), both sources are unified into one registry keyed by `IssueTrackerKind`:
- Git-host trackers come from `BuiltInDrivers.SourceControlDrivers` (`instance.issues`, optional on `SourceControlDriverInstance`, `packages/source-control-core/src/server/driver.ts:58-59`).
- Standalone trackers are instantiated from `STANDALONE_TRACKERS = [LinearDriver.make, JiraDriver.make]` and detected via `isStandaloneIssueTracker(api)` (`"standalone" in api`, `packages/source-control-core/src/server/IssueTracker.ts:243-245`).

### 1.2 Standalone Tracker Accounts vs Git-Host Credentials

Git-host trackers never touch `IssueTrackerHost`; they reuse the git host's own credential chain (`gh` CLI / saved host token / GitHub App sign-in / `GH_TOKEN`, defined in `packages/source-control-github/src/shared/definition.ts:67-75`).

Standalone trackers declare a self-describing `StandaloneIssueTrackerDescriptor` (`packages/contracts/src/issue.ts:608-635`) so Settings UI renders any tracker's connection flow generically without tracker-specific form logic (`apps/web/src/components/settings/IssueTrackerSettings.tsx:49-53`):
- `tracker`, `displayName`, `host` (e.g., `"atlassian.net"` for Jira Cloud, `"linear.app"` for Linear), `scopeNoun` (`"project"` for Jira, `"team"` for Linear).
- `credential: { label, helpUrl, fields? }`:
  - Linear needs only a secret (`label: "Personal API key"`, no `fields`; `packages/issue-tracker-linear/src/server/LinearIssueTracker.ts:32-41`).
  - Jira declares two non-secret `fields` alongside the API token (`packages/issue-tracker-jira/src/server/JiraIssueTracker.ts:28-42`):
    - `{ key: "site", label: "Site", placeholder: "yourteam.atlassian.net" }`
    - `{ key: "email", label: "Account email", placeholder: "you@example.com" }`
  - `JiraApi.siteOrigin()` normalizes `acme`, `acme.atlassian.net`, or a full URL to `https://<host>` and **enforces `https:`** because email + API token travel via HTTP Basic Auth on every request (`packages/issue-tracker-jira/src/server/JiraApi.ts:141-148, 316`).

**Multi-account model** (`packages/contracts/src/issue.ts:33-41, 672-720`; `apps/server/src/issue/IssueTrackerConnections.ts`; `apps/server/src/issue/IssueTrackerHostLive.ts`):
- A tracker's first account has `accountId === null` / omitted (preserving legacy secret keys: `issue-tracker-<base64url(kind)>-token`).
- Additional accounts get a generated UUID `IssueTrackerAccountId` (`issue-tracker-<base64url(kind)>-account-<accountId>-token`), tracked in SQLite table `issue_tracker_accounts` (`apps/server/src/persistence/IssueTrackerBindings.ts:102-111, 176-186`).
- Credentials are encoded as raw token when `fields` is empty, or JSON `{ token, fields }` when `fields` is non-empty (`IssueTrackerHostLive.ts:43-52`).
- **Ambient account scoping**: `IssueTrackerHost.credentials.get(tracker)` reads the active `IssueTrackerAccount` context reference (`packages/source-control-core/src/server/IssueTrackerHost.ts:28-31`; `IssueTrackerHostLive.ts:58-62`). `IssueService` wraps every resolved API with `asIssueTrackerAccount(api, candidate.accountId)` (`IssueService.ts:359`). `asIssueTrackerAccount` uses an exhaustive mapped type `{ readonly [K in keyof IssueTrackerApi]-?: ... }` so adding a new method to `IssueTrackerApi` fails compilation until wrapped (`IssueTrackerHost.ts:51-71`).
- **Pre-storage probing & duplicate prevention**: `IssueTrackerConnections.connect` calls `api.probeCredential(credential)` *before* acquiring the account semaphore lock (calling `GET /rest/api/3/myself` and `GET /rest/api/3/project/search` in parallel on Jira, `JiraIssueTracker.ts:331-345`), rejects credentials already saved under another account (`heldElsewhere`, `IssueTrackerConnections.ts:209-231`), and only stores accepted credentials. Disconnecting (`token: null`) removes the secret and atomically deletes all project bindings pointing to that account (`IssueTrackerBindings.ts:158-172`).

### 1.3 Project/Workspace Bindings, `scope`, `key`, `displayKey`, and `host`

A project can simultaneously have **both** standalone tracker bindings and git-host bindings (`apps/server/src/issue/IssueService.ts:255-287`):

| Layer | Source | Container (`scope`) | Issue `key` | `displayKey` | `host` |
|---|---|---|---|---|---|
| **GitHub** | Auto-derived from `RepositoryIdentity` via `sourceControlDefinitions.issueBindings` (upstream + fork if same host; `definition.ts:835-865`) | `"owner/repo"` | `"123"` (positive 32-bit int string; `GitHubIssueTracker.ts:182-185`) | `"#123"` | `"github.com"` or GHES hostname (with port if HTTP remote has one) |
| **Jira Cloud** | Explicit `IssueTrackerProjectBinding` in SQLite `issue_tracker_bindings` (`scope` + up to 250 `additionalScopes`; `contracts/src/issue.ts:637-659`) | Jira project key, e.g. `"ENG"` | `"ENG-123"` (`^[A-Z][A-Z0-9_]*-[1-9]\d*$`; `JiraIssueTracker.ts:256`) | `"ENG-123"` | Constant `"atlassian.net"` (site stored in credential; tenant hostname returned in `connection.workspace`) |
| **Linear** | Explicit `IssueTrackerProjectBinding` in SQLite `issue_tracker_bindings` | Linear team key, e.g. `"ENG"` | `"ENG-123"` | `"ENG-123"` | Constant `"linear.app"` (workspace slug in `connection.workspace`) |

Key resolution rules in `IssueService`:
- **Precedence**: `resolveProjectTracker` returns `[...resolveStandaloneBindings(binding), ...gitHost]` (`IssueService.ts:285`). The standalone tracker chosen in Settings leads, so `projectScope(projectId)` defaults to the standalone binding's primary `scope` unless `select.scope` or a key prefix like `OPS-42` matches another bound scope (`IssueService.ts:851-873`).
- **One standalone binding per project (multi-scope)**: `issue_tracker_bindings` has `project_id` as its primary key (`IssueTrackerBindings.ts:144-154`), meaning a project binds at most one standalone tracker+account, with one primary `scope` (where agents file new issues by default) and `additionalScopes[]` (listed and writable too).
- **Workspace disambiguation for standalone URLs**: Because Jira project keys (`ENG`) and Linear team keys (`ENG`) repeat across different sites/workspaces, `StandaloneIssueTrackerApi.parseIssueUrl(url)` returns `{ host, workspace, scope, key }` (`JiraIssueTracker.ts:45-52` parses `https://<site>.atlassian.net/browse/<PROJECT>-<n>` with `workspace: site`). When resolving a URL (`IssueService.resolveUrl`, `IssueService.ts:955-1033`), the server tries matching accounts in preference order, fetches the issue, re-parses the returned canonical `issue.url`, and **verifies `canonical.workspace === link.workspace`** before accepting the match (preventing cross-workspace key collisions).
- **Wire references**: `IssueRef = { projectId, tracker, host?, scope, key }` (`contracts/src/issue.ts:88-95`). `projectId` names the project whose credentials serve the request—it need not own the issue. `ThreadIssueKey = { tracker, host, scope, key }` always materializes `host` because a thread link outlives project bindings (`contracts/src/issue.ts:552-563`).

> **Naive GitHub-only traps (Identity & Scoping):**
> 1. **Coupling tracker kind to git host**: Prevents binding Jira/Linear to a GitHub repo (or a scratch/non-git workspace).
> 2. **Typing issue `key` as an integer (`u64` / `PositiveInt`)**: Breaks Jira (`"ENG-123"`) and Linear immediately. Keep `key` and `displayKey` as strings, and parse integers only inside the GitHub driver (`GitHubIssueTracker.ts:182-185`).
> 3. **Assuming `host` uniquely identifies the tenant or account**: On Jira Cloud, `host` is `"atlassian.net"` while multiple sites (`acme.atlassian.net`, `corp.atlassian.net`) are distinct accounts/workspaces that can share identical project keys (`ENG`). Account identity + `workspace` hostname/slug verification on URL resolution are required.
> 4. **Assuming CLI-only or single-secret credentials**: Jira Cloud Basic Auth requires non-secret metadata (`site`, `email`) alongside the secret API token.
> 5. **Assuming one scope per project**: Even on GitHub, forks bind both upstream and fork (`definition.ts:842-864`); on Jira/Linear, one repo commonly maps to a primary project plus `additionalScopes` (e.g., `ENG`, `OPS`, `SEC`).

---

## 2. State & Workflow Model

### 2.1 Neutral Contract: `IssueState` + Per-Issue `states[]`

T3 completely avoids binary `open`/`close` commands (`packages/contracts/src/issue.ts:49-64, 257-261, 417-423`):

```ts
IssueStateCategory = "open" | "closed"
IssueState = {
  category: IssueStateCategory,
  name: string,           // Tracker's own display & write name: "Open", "In Review", "Completed"
  closeReason?: string,   // e.g. "completed", "not-planned", "duplicate", "canceled"
}
```

- `IssueDetail.states: IssueState[]` carries **every state this specific issue can currently be in**, in workflow order (including its current state). An empty array means state cannot be changed from here.
- `setState` takes `{ ...IssueRef, state: string }`—always naming a state from `detail.states`, never `"open"` or `"closed"`.
- **Category is presentation & list-filter only** (`apps/web/src/components/issue/issuePresentation.tsx:28-54`):
  - `category === "open"` → green `CircleDotIcon`, label = `state.name`.
  - `category === "closed"` with `closeReason` present and `!== "completed"` → grey `CircleSlashIcon` (work stopped/canceled/not planned/duplicate).
  - `category === "closed"` otherwise → violet `CircleCheckIcon` (completed/done).

### 2.2 GitHub: Standard Open/Closed vs Preview `planningStatuses` (and GHES Fallback)

GitHub has two distinct state mechanisms (`packages/source-control-github/src/server/GitHubIssueTracker.ts:53-64, 211-225, 245-278, 497-543`; `gitHubIssueJson.ts:63-118`; `issues.graphql:437-524`):

1. **Standard GitHub Open/Closed + `stateReason`**:
   - Per GitHub's GraphQL `IssueStateReason` enum (`COMPLETED`, `NOT_PLANNED`, `DUPLICATE`, `REOPENED`), T3 defines `ISSUE_STATES`:
     - `{ category: "open", name: "Open" }`
     - `{ category: "closed", name: "Completed", closeReason: "completed" }`
     - `{ category: "closed", name: "Not planned", closeReason: "not-planned" }`
     - `{ category: "closed", name: "Duplicate", closeReason: "duplicate" }`
   - Mutations run via REST `PATCH repos/{owner}/{name}/issues/{number}` with `{ state: "open" | "closed", state_reason?: "completed" | "not_planned" | "duplicate" }`, **only after** `verifiedIssue` runs GraphQL `IssueNodeId` (because GitHub's REST `/issues/{n}` endpoint also accepts pull requests, `GitHubIssueTracker.ts:202`).
   - **GitHub REST quirk handled explicitly**: GitHub ignores `state_reason` if `state` does not transition (e.g., changing a closed issue from `completed` to `not_planned`) while still returning HTTP 200. T3 detects `state === "CLOSED" && stateReason?.toLowerCase() !== reason` and fails with an actionable error telling the user to reopen first (`GitHubIssueTracker.ts:524-530`).

2. **GitHub Preview `planningStatuses` (`github.com` only)**:
   - GitHub's GraphQL schema on `github.com` exposes `repository.planningStatuses(first: 50)` returning `PlanningStatus { id, name, category { key, state, stateReason } }`, `issue.status`, `issue.viewerCanSetStatus`, and mutation `setIssueStatus(input: { issueId, statusId })` (`issues.graphql:439-524`).
   - **Why separate GraphQL documents are mandatory**: GraphQL validates every field in a document against the server schema before evaluating `@include` directives. GitHub Enterprise Server (GHES) rejects any query that mentions `planningStatuses` or `viewerCanSetStatus`. Therefore T3 splits `IssueSearch`/`IssueSearchWithStatus` and `IssueDetail`/`IssueDetailWithStatus` (`issues.graphql:437-438`).
   - **Dual gating + runtime fallback**:
     - Host check: `asksStatuses(host)` is `true` only for `github.com` (`GitHubIssueTracker.ts:54`).
     - Runtime fallback: even on `github.com`, an account not enrolled in the preview may get GraphQL errors matching `/planningStatus|viewerCanSetStatus|\bstatus\b/i` (`statusesRefused`, `GitHubIssueTracker.ts:58-63`), in which case T3 transparently falls back to the legacy query (`IssueSearch` / `IssueDetail`).
   - **Duplicate status quirk**: Closing via `setIssueStatus` with a status whose `category.key === "duplicate"` requires specifying the canonical original issue; T3 falls back to REST `PATCH` with `state_reason: "duplicate"` (`GitHubIssueTracker.ts:506-512`).

### 2.3 Jira Cloud: Dynamic Workflow Transitions

Jira Cloud workflows are directed graphs where valid target statuses depend on the issue's **current status, issue type, workflow conditions, and caller permissions** (Jira REST API v3 `GET /rest/api/3/issue/{key}?expand=transitions` & `POST /rest/api/3/issue/{key}/transitions`):

- **Mapping status → `IssueState`** (`packages/issue-tracker-jira/src/server/JiraIssueTracker.ts:78, 89-94, 136-150`):
  - Jira's `status.statusCategory.key` is one of `"new"` (To Do), `"indeterminate"` (In Progress), or `"done"` (Done).
  - `category` is `"closed"` iff `statusCategory.key === "done"`, else `"open"`. `closeReason` is omitted.
  - `toStates(issue)` builds `detail.states` from `[issue.fields.status, ...transitions.map(t => t.to)]`, deduplicated by `status.name` and sorted by `CATEGORY_ORDER = ["new", "indeterminate", "done"]`. If `transitions` is empty (no allowed transitions from the current state), `states` is `[]`.
- **Executing `setState`** (`JiraIssueTracker.ts:520-544`):
  - Re-fetches the issue with `expand=transitions` to get live transition IDs.
  - No-ops if `issue.fields.status.name === input.state`.
  - **Ambiguity handling**: A Jira workflow can have multiple transitions targeting the same status (e.g., `"Resolve"` and `"Cancel"` both targeting `"Done"`). T3 checks `transitions.find(t => t.name === input.state)` first, then `transitions.filter(t => t.to.name === input.state)`. If >1 transition reaches the destination status and the caller didn't name the specific transition, T3 returns an explicit error listing the transition names: `Several moves reach "<state>": "Resolve", "Cancel". Name the move to make.`
  - Calls `POST /rest/api/3/issue/{key}/transitions` with `{ transition: { id: wanted.id } }`.

> **Naive GitHub-only traps (State & Workflow):**
> 1. **Modeling state as `open | closed` + `close_issue()`/`reopen_issue()` RPCs**: Completely breaks Jira's multi-step workflows (`To Do` → `In Progress` → `In Review` → `Done`) and GitHub's own `planningStatuses`.
> 2. **Putting `states` on tracker-level `capabilities` instead of per-issue `IssueDetail.states`**: Fails on Jira (each issue has different reachable transitions depending on current status, issue type, and workflow rules) and even on GitHub (`planningStatuses` are per-repository).
> 3. **Assuming a 1:1 mapping from target status name to transition**: Jira workflows frequently have multiple edges into `"Done"` or `"Closed"` with different screens/resolutions; `setState` must allow disambiguation by transition name or return an actionable ambiguity error.
> 4. **Assuming closed issues always have a close reason**: Jira `statusCategory.key === "done"` carries no standardized `closeReason` on status alone (resolution is a separate field), so `closeReason` must be optional.
> 5. **Putting preview GraphQL fields inside `@include(if: $flag)`**: GHES fails schema validation before execution; preview fields must live in separate GraphQL documents.

---

## 3. Capabilities, Viewer Permissions & Tracker Differences

### 3.1 Three-Layer Authorization & Capability Model

T3 separates **what a tracker can do**, **what this user can do on this issue**, and **whether this server allows writes to this scope** (`packages/contracts/src/issue.ts:209-256`; `packages/client-runtime/src/issuePresentation.ts:58-82`):

1. **Tracker-level `IssueCapabilities`** (static per driver, enforced server-side in `IssueService` before invoking the driver):
   - `create`, `edit` (title & body), `comment`, `labels`, `assignees`, `reactions`, `templates`, `linkedPullRequests`, `events`, `search`, `internalComments?`.
2. **Per-issue `IssueViewerPermissions`** (`setState`, `comment`, `edit`, `labels`, `assignees`):
   - Optimistic default: any permission the tracker doesn't report is set to `true` (e.g., Linear returns all-`true`; GitHub returns `comment: true`; Jira falls back to all-`true` if `/mypermissions` fails) so real refusals come from the tracker with its own explanation rather than missing controls (`contracts/src/issue.ts:235-247`; `JiraIssueTracker.ts:403-429`).
3. **Scope-level `writable: boolean`** (server-computed in `IssueService.requireProject` / `requireWritable`, `IssueService.ts:411-443`):
   - **Git-host read-only lending**: If a user opens a GitHub link to `other-org/other-repo#42` (not owned by any project in the workspace), `IssueService` lends credentials from another project on the same host (`lender`), returns `writable: false`, and blocks all mutations (`create`, `comment`, `update`, `setState`, `react`) with `IssueOperationError { reason: "read-only" }`.
   - **Unbound standalone nuance**: If no project is bound to a standalone tracker (e.g., Jira is connected in Settings, user opens a Jira link in an unbound project), `requireStandaloneProject` (`IssueService.ts:369-403`) sets `writable: true` and delegates authorization to the connected Jira account's own permissions. However, **if a project *is* bound to Jira project `ENG`**, an issue from another Jira project `OPS` on the same site is served with `writable: false` (and `JiraIssueTracker.requireProjectKey` also enforces `key.startsWith(project + "-")` on every write, `JiraIssueTracker.ts:262-276`).
4. **Client UI composition** (`issueWriteAccess`, `packages/client-runtime/src/issuePresentation.ts:58-82`):
   - `blocked = !clientHasWriteScope ? ... : !detail.writable ? ... : null`
   - Each control requires `blocked === null && capabilities.<x> && viewerPermissions.<x>` (and `states` filters out `detail.state.name`).

### 3.2 Capability & Semantic Matrix: GitHub vs Jira (vs Linear)

| Feature | GitHub (`GitHubIssueTracker`) | Jira Cloud (`JiraIssueTracker`) | Linear (`LinearIssueTracker`) |
|---|---|---|---|
| `create` | `true` (REST `POST /issues`) | `true` (REST `POST /rest/api/3/issue`; auto-picks `"Task"` or first non-subtask from `createmeta/{project}/issuetypes`) | `true` |
| `edit` | `true` (REST `PATCH`; gated by `viewerCanUpdate`) | `true` (REST `PUT`; **refuses body edit if `hasUnwritableContent(adf)`**!) | `true` |
| `comment` | `true` (REST `POST /comments`) | `true` (REST `POST /comment` with ADF body) | `true` |
| `labels` | `true` (any string; triage check via `viewerPermission`, plus post-PATCH silent-drop check) | `true` (**no spaces allowed**; `EDIT_ISSUES` perm) | `true` |
| `assignees` | `true` (multi-assignee; `login` = write ID; triage perm) | `true` (**max 1 assignee**; GDPR `accountId` = write ID; `ASSIGN_ISSUES` perm) | `true` |
| `assigneeSearch` | `undefined`/`false` (`assignableUsers(first: 100)`) | **`true`** (`/user/assignable/search` filters post-pagination; UI debounces server search) | `undefined`/`false` |
| `reactions` | `true` (GraphQL `AddReaction`/`RemoveReaction` + comment-ownership proof) | **`false`** (no Jira Cloud public API) | `true` (emoji ↔ GitHub name map) |
| `templates` | `true` (GraphQL `issueTemplates` + `.github/ISSUE_TEMPLATE/*.yml`) | **`false`** | `true` (+ `externalTemplates`) |
| `linkedPullRequests` | `true` (`closedByPullRequestsReferences` + `CrossReferencedEvent`) | **`false`** (Jira dev panel has no public REST v3 read API) | `true` |
| `events` | `true` (GraphQL `timelineItems(last: 100)`) | `true` (`expand=changelog` histories) | `true` |
| `search` | `true` (GitHub Search via GraphQL `search(type: ISSUE)`) | `true` (JQL via `POST /rest/api/3/search/jql`) | `true` |
| `internalComments` | absent (`false`) | **`true`** (per-issue `commentAudiences: true` on `projectTypeKey === "service_desk"`) | absent (`false`) |
| `viewerPermissions` | `viewerPermission` (`ADMIN\|MAINTAIN\|WRITE\|TRIAGE`) + `viewerCanUpdate`/`Close`/`Reopen`/`SetStatus` | `GET /rest/api/3/mypermissions` (`TRANSITION_ISSUES`, `ADD_COMMENTS`, `EDIT_ISSUES`, `ASSIGN_ISSUES`) | Optimistic all-`true` |
| Body format | Native Markdown | **Atlassian Document Format (ADF)** JSON (`adf.ts`) | Native Markdown |

### 3.3 Deep Dive on Jira-Specific Seams in the Contract

1. **GDPR User Identity & Assignee Search** (`packages/contracts/src/issue.ts:106-111, 474-490`; `JiraIssueTracker.ts:96-107, 278-314, 546-569`; `packages/client-runtime/src/issueSelection.ts:12-90`):
   - Jira Cloud removed usernames for GDPR compliance; every user write/JQL exact filter requires an opaque `accountId`, while humans see `displayName`.
   - `IssueActor.login` carries `displayName || accountId` for display, while `IssueAssigneeCandidate.id` carries `accountId` (on GitHub, `id === login`).
   - Because Jira's `/rest/api/3/user/assignable/search` drops users the caller cannot see *after* pagination (`JiraApi.ts:345-362, 530-540`), a short page never proves the list is complete. T3 sets `IssueCandidates.assigneeSearch = true`, which tells the picker (`IssueDetailPanel.tsx:260-274`) to send debounced `issues.candidates({ ...scopeRef, query })` requests and merge results by `candidate.id`.
   - On write, `JiraIssueTracker.accountId()` enforces **at most one assignee**, matches by `accountId`/`displayName`/`emailAddress`, and falls back to `/rest/api/3/user/search` and `/rest/api/3/user/assignable/search?accountId=...` for users beyond the first 5 pages.

2. **Jira Service Management (JSM) Internal vs Public Comments** (`packages/contracts/src/issue.ts:149-156, 230-231, 267-268, 398-399`; `JiraApi.ts:85-92, 487-520`; `IssueCommentComposer.tsx:35-42, 92-155`; `apps/server/src/mcp/toolkits/issues/tools.ts:310-322`):
   - Per Atlassian's REST API v3 platform comment spec, JSM comments read `jsdPublic: false` for internal notes (`comment.internal = true`), and creating an ADF internal note on `POST /rest/api/3/issue/{key}/comment` requires `properties: [{ key: "sd.public.comment", value: { internal: true } }]`.
   - T3 sets `detail.commentAudiences = true` iff `issue.fields.project?.projectTypeKey === "service_desk"`.
   - **Critical safety invariant**: When `commentAudiences` is enabled, **comments default to `internal` unless `audience === "public"` is explicitly requested**, both in `JiraApi.addComment` (`internal: audience !== "public"`), the UI composer (which visually tints the composer yellow/warning and resets to `"internal"` after every send), and the MCP `comment_on_issue` tool description (`"Never resend a refused internal note as public"`). Conversely, `IssueService.comment` rejects `audience: "internal"` on trackers without `capabilities.internalComments`, and `JiraApi.addComment` rejects `audience: "internal"` on non-`service_desk` Jira projects.

3. **Atlassian Document Format (ADF) & Lossy-Edit Guard** (`packages/issue-tracker-jira/src/server/adf.ts`; `JiraIssueTracker.ts:496-505`):
   - Jira Cloud REST v3 strictly requires ADF JSON (`{ version: 1, type: "doc", content: [...] }`) for `description` and comment `body`, rejecting the entire request on a single schema-invalid node (e.g., headings or tables inside list items, or `code` marks combined with `strong`/`em`).
   - `adfToMarkdown` converts ADF to Markdown for clients (rendering attachments as `_(attachment, open in Jira to view)_`, mentions as `@text`, dates as `YYYY-MM-DD`, panels as blockquotes).
   - **Destructive-edit prevention**: Before updating an issue's `body`, `JiraIssueTracker.update` re-reads the issue and runs `hasUnwritableContent(current.fields.description)`. If the ADF contains nodes or marks Markdown cannot round-trip (`media*`, `extension*`, `layoutSection`, `decisionList`, `mention`, `emoji`, `status`, `date`, `expand`, `panel`, `*Card`, merged table cells, multi-block table cells, nested task lists, or non-basic marks like text color), it **refuses the edit** with `"This description holds formatting Markdown cannot keep... Edit it in Jira."`

4. **GitHub REST Silent-Drop Guard** (`GitHubIssueTracker.ts:483-494`):
   - Without triage access, GitHub's `PATCH /repos/{o}/{r}/issues/{n}` silently ignores `labels` and `assignees` and still returns HTTP 200. T3 decodes the PATCH response's applied labels/assignees and fails explicitly if they don't match what was requested.

> **Naive GitHub-only traps (Capabilities & Permissions):**
> 1. **Using `actor.login` as the write identifier for assignees**: Breaks Jira Cloud where display names aren't unique and writes require `accountId`. Separate display handle from write `id` (`IssueAssigneeCandidate.id`).
> 2. **Loading all assignees up front with no server-side search**: Fails on Jira organizations with hundreds/thousands of users and post-pagination permission filtering.
> 3. **Assuming multi-assignee and spaces-in-labels**: Jira enforces max 1 assignee and forbids whitespace in labels.
> 4. **Ignoring JSM comment audience**: Treating all comments as public risks leaking agent-written internal debugging notes directly to external support customers.
> 5. **Assuming issue descriptions are plain Markdown**: Overwriting a Jira ADF description via Markdown conversion will silently destroy embedded screenshots/attachments, `@mentions`, panels, and colors unless guarded.
> 6. **Assuming reactions, templates, and dev-panel PR links exist on every tracker**: All three are absent on Jira Cloud REST v3 and must be gated by `IssueCapabilities`.

---

## 4. Listing, Search, Pagination & Saved Views

### 4.1 Cross-Workspace Merging & Per-Scope Cursors

`IssueService.list` (`apps/server/src/issue/IssueService.ts:445-624`) aggregates issues across every project in an environment (respecting `projectId`, `excludeProjectIds`, and optional `host` filter):

1. **Scope deduplication**: Multiple worktrees of the same repo (or multiple repos sharing an Azure DevOps project) map to the same scope. `IssueService` deduplicates by `listCursorKey`:
   - Git host / first standalone account: `"<host> <scope.toLowerCase()>"`
   - Added standalone account: `"<host> <accountId>/<scope.toLowerCase()>"`
   (`IssueService.ts:148-153, 454-461`).
2. **Conditional viewer lookup**: `getViewer` is only called (cached per `(host, accountId)` via `Effect.cached`) when `involvement !== "all"` (`IssueService.ts:471-482`).
3. **Bounded concurrent fan-out**: Calls `project.api.listIssues(...)` across scopes with `SCOPE_CONCURRENCY = 4` (`IssueService.ts:65, 519-582`).
4. **Partial failure isolation**:
   - Individual scope failures are collected into `errors[]` (disambiguating scope name when a project has multiple scopes like a fork or multi-team binding) without aborting other scopes.
   - If a continuation failed for a scope, its old cursor is preserved in `nextCursors[key]` so the user can retry without losing position (`IssueService.ts:553`).
   - Host-level `trackers[]` marks a host `configured: false` only if *every* account on that host failed with `missing-tool` or `unauthenticated` (`IssueService.ts:505-517, 584-589`).
5. **Global sort**: All returned `entries` across scopes are sorted newest-first by `updatedAt` or `createdAt` (`IssueService.ts:600-610`).
6. **Continuation semantics**: Passing `cursors: Record<cursorKey, opaqueCursor>` instructs `IssueService.list` to fetch **only** the scopes named in `cursors` (`IssueService.ts:524-526`), returning their updated `nextCursors` (omitting keys whose tracker returned `nextCursor: null`).

### 4.2 Client Pagination, Multi-Environment Fan-Out & Re-Reading

On the client (`packages/client-runtime/src/state/issues.ts:47-57, 388-453`; `packages/client-runtime/src/issueList.ts:21-257`; `apps/web/src/components/issue/IssuesPage.tsx:249-330`):
- **Multi-environment fan-out**: `createMergedIssueListAtoms` queries every capable environment in parallel and groups entries by `(tracker, host)` (`groupIssues`), deduplicating identical issues seen on multiple environments by `entry.url` (`issueList.ts:235-236`).
- **Per-host "Load more"**: Each tracker group's "Load more" button filters `nextCursors` by `key.startsWith(`${host} `)` (`issueCursorsForHost`) so advancing GitHub does not fetch more Jira pages.
- **Depth-preserving background refresh**: `HeldIssuePage` tracks how many continuation pages were loaded per cursor (`depth`). When a live refresh fetches a newer first page, `createIssuePageRereader` / `rereadIssuePage` automatically replays continuation pages up to the held `depth` before swapping the UI state, preventing the list from collapsing back to page 1 (`issueList.ts:66-137`).
- **Client-side text fallback**: If a tracker reports `capabilities.search !== true`, `groupIssues` filters loaded rows locally by `title` and `displayKey` (`issueList.ts:226-233`).

### 4.3 Query Translation: Involvement, Labels, Assignee & Free Text

| Filter (`IssueListInput`) | GitHub (`GitHubIssueTracker.ts:68-107`) | Jira Cloud (`JiraIssueTracker.ts:216-231, 349-394`) |
|---|---|---|
| **Endpoint** | GraphQL `search(query: $q, type: ISSUE, first: $rows, after: $cursor)` (max 100/page) | `POST /rest/api/3/search/jql` with `{ jql, maxResults, fields, nextPageToken }` (v3 cursor endpoint; legacy `/search` deprecated/removed by Atlassian) |
| **`state`** | `all` → omitted; `open`/`closed` → `is:open` / `is:closed` | `all` → omitted; `closed` → `statusCategory = Done`; `open` → `statusCategory != Done` |
| **`involvement`** | `assigned` → `assignee:<viewer>`, `authored` → `author:<viewer>`, `mentioned` → `mentions:<viewer>` | `assigned` → `assignee = currentUser()`, `authored` → `reporter = currentUser()`, **`mentioned` → `watcher = currentUser()`** (JQL has no mention search) |
| **`labels`** (AND) | Each label: `label:"<escaped>"` | Each label: `labels = "<escaped>"` |
| **`assignee`** | `assignee:"<escaped>"` | Looks up `accountId` via `GET /rest/api/3/user/search?query=...` matching `displayName`, falls back to raw input, emits `assignee = "<id>"` |
| **`query`** (free text) | Splits whitespace, quotes every token (`"word"`) to prevent qualifier injection | `text ~ "<escaped>"`; if query matches `^(?:<PROJ>-|#)?([1-9]\d*)$`, emits `(text ~ "..." OR key = "<PROJ>-<n>")`, **with automatic fallback to `text ~ "..."` if Jira rejects the query because that key does not exist** (`JiraIssueTracker.ts:383-389`) |
| **`sort`** | `sort:updated-desc` or `sort:created-desc` | `ORDER BY updated DESC` or `ORDER BY created DESC` |

### 4.4 Saved Views & Filter Preferences

Saved views and sticky preferences live client-side (`apps/web/src/components/issue/issueListPreferences.ts`; `issueSavedViews.ts`; `issuesSearch.logic.ts`):
- **Schema (`IssueListPreferencesSchema`)**: `{ who: IssueInvolvement, status: IssueListState, hideProjects?: [EnvironmentId, ProjectId][], host?, q?, label?: string[], assignee?, order?: "created" }`.
- **Exclusion-based project filtering (`hideProjects`)**: Storing *hidden* projects rather than *included* projects ensures newly added workspaces/projects automatically appear in existing saved views (`issueListPreferences.ts:21`).
- **Selection decoupled from views**: Selected issue URL params (`selectedEnvironmentId`, `selectedProjectId`, `selectedHost`, `tracker`, `scope`, `key`) are intentionally excluded from `IssueListPreferences` and `ISSUE_SAVED_VIEWS` (`t3.issues.savedViews` in `localStorage`) so applying a saved view updates the list without closing the open issue detail panel (`IssuesPage.tsx:765-777`).
- **View matching**: `issueViewMatches` canonicalizes `label` and `hideProjects` arrays by sorting before JSON comparison (`issueSavedViews.ts:12-25`).
- **Filter candidate lazy-loading**: Label and assignee filter pickers (`IssueListFilterPickers.tsx:69-70`) only query `issues.candidates` across `filterScopes` when the Filters menu opens (not on every list load), merging and deduplicating across scopes (`createMergedIssueCandidatesAtoms`, `client-runtime/src/state/issues.ts:481-522`).

> **Naive GitHub-only traps (Listing & Pagination):**
> 1. **Using a single cursor string or numeric page offset**: Fails for multi-scope cross-workspace lists and breaks on Jira Cloud REST v3 (`/rest/api/3/search/jql` removed `startAt` in favor of opaque `nextPageToken`).
> 2. **Assuming `mentioned` is universally searchable**: Jira JQL cannot query `@mentions`; either accept an explicit semantic approximation (`watcher = currentUser()`) or surface capability nuance.
> 3. **Unescaped text search**: Both GitHub Search qualifiers (`is:`, `repo:`) and JQL syntax are injectable; always quote/escape user text tokens.
> 4. **Adding `OR key = PROJ-999` blindly in JQL**: Jira fails the entire JQL search with HTTP 400 if the key doesn't exist; a fallback retry without the key clause is mandatory.
> 5. **Storing included projects in saved views**: Causes new workspaces to vanish silently from saved views; store exclusions (`hideProjects`) instead.

---

## 5. Templates, Comments, Events & Session/Thread Linking

### 5.1 `.github/ISSUE_TEMPLATE` Discovery & Flattening

GitHub supports two template formats under `.github/ISSUE_TEMPLATE/` (Markdown with YAML frontmatter, and YAML issue forms `.yml`/`.yaml`) plus `config.yml` (`blank_issues_enabled`, `contact_links`). T3 fetches both in **one GraphQL query** (`packages/source-control-github/src/server/issues.graphql:338-371`):
- `repository.issueTemplates` — GitHub's native GraphQL field returning parsed Markdown templates (`filename`, `name`, `about`, `title`, `body`, `assignees(first: 25)`, `labels(first: 50)`).
- `templateDirectory: object(expression: "HEAD:.github/ISSUE_TEMPLATE")` — raw Git tree entries + blob text for `.yml`/`.yaml` files (since GraphQL `issueTemplates` does not return YAML forms or `config.yml`).

`readIssueTemplates` (`packages/source-control-github/src/server/gitHubIssueTemplates.ts:58-159`) processes them as follows:
1. Seeds a `Map<basename, IssueTemplate>` from GraphQL `issueTemplates`.
2. Iterates `.yml`/`.yaml` entries in `templateDirectory`:
   - Fails the call if any YAML blob is truncated or missing text (`blob.isTruncated || blob.text === null`).
   - `config.yml`/`config.yaml`: extracts `blank_issues_enabled` (defaults to `true`). A malformed `config.yml` fails `listTemplates`. (Note: per GitHub Docs, `blank_issues_enabled: false` hides blank issues for read/triage users while maintainers can still override; T3 surfaces `blankIssuesEnabled` as a boolean on `IssueTemplateList` and does not currently parse `contact_links`.)
   - YAML issue forms: decoded with `{ name, description, title?, labels?, assignees?, body: FormField[] }`; malformed forms are silently skipped rather than breaking the whole list (`gitHubIssueTemplates.ts:139-142`). `labels` and `assignees` accept either a comma-separated string or a string array (`Names` schema).
   - **Flattening to body-shaped `IssueTemplate`**: `fieldMarkdown()` converts every YAML form element into Markdown so any client composer is a single text box (`contracts/src/issue.ts:434-448`):
     - `markdown` → raw `attributes.value`
     - `input` / `textarea` / `dropdown` / `checkboxes` → `### <label|id|type>`, optional `description`, `"Required."`, blockquoted `Example:` from `placeholder`, `Format: <render>`, `Accepted files: <validations.accept>`, checkboxes as `- [ ] <label> (required)`, dropdown as `Choose one:` / `Choose one or more:` + `- <opt> (default)`, plus prefilled `value`.
   - Inserts into the map by filename (overwriting any same-named entry from `issueTemplates`).
3. For trackers whose templates cannot be flattened to a Markdown body (e.g., Linear rich/form templates), `IssueTemplateList` offers an optional `externalTemplates: { name, about, url }[]` (`contracts/src/issue.ts:450-466`) that opens on the tracker's web UI.
4. *Implementation status note*: In T3 Code `452355aa`, `issues.templates` and `issues.create` are fully implemented across contracts, drivers, `IssueService`, RPC, and `client-runtime` (`packages/client-runtime/src/state/issues.ts:307-323`), while the web `IssuesPage` create-issue composer UI is not yet wired (placeholder comment at `apps/web/src/components/issue/IssuesPage.tsx:515`).

### 5.2 Comment Pagination, Eager Collection Draining & Timeline Events

- **Backwards comment pagination (newest first)**:
  - Initial `getIssue` loads the newest page of comments: GitHub `comments(last: 100)` with `commentsCursor = pageInfo.hasPreviousPage ? startCursor : null` (`issues.graphql:77-94`, `gitHubIssueJson.ts:251-255`); Jira `GET /rest/api/3/issue/{key}/comment?startAt=0&maxResults=50&orderBy=-created` with `commentsCursor = total > len ? String(len) : null` (`JiraApi.ts:414-419`, `JiraIssueTracker.ts:435`).
  - Older pages are fetched via `getComments({ ...IssueRef, cursor })` (GitHub `comments(last: 100, before: $cursor)`; Jira `startAt = Number(cursor)`), and prepended in `createIssueCommentPager` (`client-runtime/src/state/issues.ts:60-155`), deduplicating by `comment.id` and invalidating older pages on detail refresh.
- **Eager collection draining on GitHub `getIssue`** (`GitHubIssueTracker.ts:282-387`; `issues.graphql:379-435`):
  - Because `update` replaces the *entire* `labels` and `assignees` arrays, returning a truncated first page of labels/assignees would cause edits to silently wipe items past page 1. Similarly, closing PR references can sit past the first 20 items.
  - `GitHubIssueTracker.getIssue` loops with `IssueCollections` (with `@include` flags and cursor-cycle detection) until `labels`, `assignees`, and `closedByPullRequestsReferences` all report `hasNextPage === false`.
- **Unified timeline events (`IssueEventKind`)** (`contracts/src/issue.ts:158-194`):
  - 9 normalized kinds: `closed`, `reopened`, `labeled`, `unlabeled`, `assigned`, `unassigned`, `renamed`, `referenced`, `state-changed`. Trackers drop unmappable events rather than guessing.
  - **GitHub** (`issues.graphql:111-236`; `gitHubIssueJson.ts:173-229`): fetches `timelineItems(last: 100, itemTypes: [CLOSED_EVENT, REOPENED_EVENT, LABELED_EVENT, UNLABELED_EVENT, ASSIGNED_EVENT, UNASSIGNED_EVENT, RENAMED_TITLE_EVENT, CROSS_REFERENCED_EVENT])`. `CrossReferencedEvent` populates `event.reference = { repository, number, kind: "issue" | "pull-request", url }` so clicking opens it in the right panel.
  - **Jira** (`JiraIssueTracker.ts:167-214`): synthesizes events from `expand=changelog` `histories[]`:
    - `field === "status"` correlates with any `field === "resolution"` item in the same history entry (`resolution.toString != null` → `closed`, `resolution.toString == null` → `reopened`, no resolution item → `state-changed`).
    - `field === "labels"` diffs whitespace-split `fromString` vs `toString` sets into individual `labeled`/`unlabeled` events.
    - `field === "assignee"` emits `unassigned` (`fromString`) and/or `assigned` (`toString`).
    - `field === "summary"` emits `renamed`.
  - `IssueDetailPanel` interleaves `comments` and `events` chronologically by `Date.parse(createdAt)` (`IssueDetailPanel.tsx:511-514`).

### 5.3 Linked Pull Requests (Closing vs Referencing)

- `IssueLinkedPullRequest = { repository, number, title, url, state, isDraft, closesIssue }` (`contracts/src/issue.ts:197-207`).
- **GitHub** (`issues.graphql:95-110, 207-234`; `gitHubIssueJson.ts:315-330`):
  1. Queries `closedByPullRequestsReferences(first: 20, includeClosedPrs: true)` (remember: per GitHub Docs, `includeClosedPrs` defaults to `false`, so setting `true` is essential to keep merged/closed closing PRs visible!), draining additional pages via `IssueCollections`. Each is inserted with `closesIssue: true`.
  2. Scans `timelineItems` for `CrossReferencedEvent` where `source.__typename === "PullRequest"`, inserting with `closesIssue: false` **only if not already present** in the map keyed by `${repository.toLowerCase()}#${number}`. Closing references therefore always win over plain mentions.
- **Jira**: `capabilities.linkedPullRequests: false`, `linkedPullRequests: []` (Jira Cloud's development-panel PR integration is not exposed via public REST API v3).

### 5.4 Thread/Session Linking, Detail Caching & MCP Tools

- **Data model & persistence** (`contracts/src/issue.ts:548-601`; `apps/server/src/orchestration-v2/ThreadIssueService.ts`; `apps/server/src/issue/linkedThreads.ts`):
  - `ThreadIssueKey = { tracker, host, scope, key }`, compared via `threadIssueKeyOf` (`${tracker}\0${host.toLowerCase()}\0${scope.toLowerCase()}\0${key.trim()}`).
  - `ThreadIssueLink` adds `projectId`, `url`, `source: "manual" | "agent"`, `linkedAt`, `displayKey`, `title`. Stored inside each thread's orchestration projection JSON (`payload_json -> $.issues`) via commands `thread.issue.link` / `thread.issue.unlink` (idempotent no-ops on duplicate link/absent unlink).
  - Snapshot metadata (`displayKey`, `title`) is never mutated in storage; UI (`ThreadDetailsIssueRows.tsx`, `useLinkedIssueDetail`) fetches live `IssueDetail` on demand, backed by a **30-second shared server cache** (`DETAIL_CACHE_CAPACITY = 512`, keyed by `tracker + host + accountId + scope + key`) in `IssueService` (`IssueService.ts:67-91, 247-253`) so sidebar polling doesn't burn tracker API quota. Every write (`comment`, `update`, `setState`, `react`) calls `invalidateDetail` via `Effect.ensuring`, and manual refresh passes `refresh: true`.
  - Reverse lookup (`listLinkedIssueThreads`) queries SQLite `JOIN json_each(t.payload_json, '$.issues')`, excluding deleted threads and side-chats, ordered by `updated_at DESC`.
  - Sidebar aggregates multi-issue thread status (`useSidebarLinkedIssueState`, `apps/web/src/state/issues.ts:46-76`): any `open` issue wins, else a non-`completed` closed issue, else the first linked issue.
- **UI flows**:
  - `IssueThreadLinks` (`apps/web/src/components/issue/IssueThreadLinks.tsx`) shows the linked-thread count badge (opening the command palette filtered to those threads) and a Link/Unlink button (toggling the current thread, or opening `ThreadLinkPicker` when viewing an issue on the standalone Issues page).
  - `useOpenIssueLink` (`apps/web/src/lib/openIssueLink.ts`) intercepts clicks on recognized issue URLs inside chat/markdown and opens `IssueDetailPanel` in the right panel beside the thread without navigating away.
  - `WorkflowRunsAbout` surfaces automated workflow runs targeting the issue URL. *(Note: T3 Code `452355aa` does not have a dedicated "Start new thread from issue" button on `IssueDetailPanel`; linking attaches to existing threads or happens automatically via MCP `link_issue`.)*
- **MCP `IssuesToolkit`** (`apps/server/src/mcp/toolkits/issues/tools.ts` & `handlers.ts`):
  - Exposes **8 tools**:
    1. `list_issues` (read-only; defaults to caller thread's project, `state: "open"`, returns `nextCursors`)
    2. `read_issue` (read-only; accepts `url` or `key` + optional `projectId`; returns `writable`, `capabilities`, `states`, `comments`, `commentsTruncated`, `linkedPullRequests`)
    3. `create_issue` (write; accepts optional `scope`, defaults to project's primary scope)
    4. `comment_on_issue` (write; accepts optional `audience: "internal" | "public"`, defaults to `internal` on JSM, explicitly instructs agent never to resend a refused internal note as `public`)
    5. `set_issue_state` (write; takes `state` name from `read_issue.states`)
    6. `link_issue` (writes thread; calls `issues.linkMetadata` — lightweight `IssueLinkMetadata` query on GitHub — to prove existence and snapshot `displayKey`/`title`, records `source: "agent"`)
    7. `unlink_issue` (writes thread; removes link only)
    8. `list_thread_issues` (read-only; lists links on thread)
  - Intentionally **omits** `update` (body/title/label/assignee edits) and `react` from the agent MCP surface, and skips re-reading the issue when `resolveUrl` already fetched it (`ResolvedTarget.issue`, `handlers.ts:148-149`).

> **Notable T3 Code pitfall to avoid in Shaman:**
> Look at `packages/client-runtime/src/issueLinks.ts:64-86`: while the server's `IssueService.resolveUrl` dynamically iterates `registry.standalone` (supporting both Jira and Linear URLs), T3's **client-side** `parseStandaloneIssueLink` and `mayContainStandaloneIssueLink` currently hardcode `parseLinearIssueUrl` and `LINEAR_HOST` only—leaving Jira URLs (`https://<site>.atlassian.net/browse/KEY-123`) unlinked in client-side hover previews and click-to-open-panel! In Shaman, URL recognition should be server-resolved or driven from a single shared registry of tracker URL matchers so Jira (and any future tracker) gets link previews and inline opening automatically.

---

## 6. Consolidated Checklist: Designing Shaman's Jira-Ready Issue Tracker Abstraction

For Shaman's first cut (GitHub) to stay cleanly extensible to Jira Cloud without breaking protocol or UI contracts:

1. **Identity & Bindings**:
   - Separate `IssueTrackerKind` from git-host provider enums; keep `scope`, `key`, and `displayKey` as strings everywhere on the wire and in DB schemas.
   - Model standalone tracker accounts with `(tracker, account_id, secret_token, metadata_fields)` and workspace/site identity (`workspace` hostname/slug) so multi-site Jira Cloud disambiguates colliding project keys (`ENG-123`).
   - Support a project/workspace having multiple issue scopes simultaneously (e.g., upstream + fork on GitHub; primary + additional Jira projects beside GitHub).
2. **Workflow State**:
   - Represent state as `{ category: Open | Closed, name: String, close_reason: Option<String> }` and deliver per-issue `states: Vec<IssueState>` on `IssueDetail`.
   - Mutate state only via `set_state(name)`—never hardcode `close_issue` / `reopen_issue` RPCs or boolean open flags.
   - Keep GitHub preview `planningStatuses` in separate GraphQL documents with host gating + runtime error fallback for GHES.
3. **Capabilities, Permissions & Safety Guards**:
   - Split static `IssueCapabilities` (including `internal_comments`, `reactions`, `templates`, `linked_pull_requests`, `events`, `search`), per-issue `IssueViewerPermissions`, and scope `writable`.
   - Separate `IssueActor.login` (display) from `IssueAssigneeCandidate.id` (write ID) and include `assignee_search: bool` on candidate responses.
   - Include `comment.internal: Option<bool>`, `detail.comment_audiences: Option<bool>`, and `comment_input.audience: Option<Internal | Public>` from day one, enforcing **`internal` as the safe default** wherever audiences exist.
   - Guard lossy Markdown edits on rich-text trackers (ADF) rather than silently stripping attachments/mentions/panels.
4. **Listing & Pagination**:
   - Use per-scope opaque cursor maps (`Map<scope_cursor_key, String>`) and exclusion-based saved view filters (`hide_workspaces`/`hide_projects`), never numeric offsets or single global cursors.
   - Escape/quote all user search text; expect `mentioned` to require per-tracker mapping (`watcher = currentUser()` on Jira) and JQL key-lookup fallbacks.
5. **Templates, Comments, Linking & Broker Tools**:
   - Flatten `.github/ISSUE_TEMPLATE` YAML forms into Markdown drafts (plus optional `external_templates` escape hatch) so the composer stays tracker-agnostic.
   - Paginate comments newest-first (`comments_cursor` walking backwards), eagerly drain labels/assignees/closing-PRs on GitHub detail reads, and query `closedByPullRequestsReferences(includeClosedPrs: true)` merged with `CrossReferencedEvent` PRs.
   - Persist `SessionIssueLink` with materialized `host`, snapshot `display_key`/`title`, and `source (manual | agent)`, backed by a short-TTL server detail cache invalidated on writes.
   - Keep URL-to-issue matching registry-driven (not hardcoded per tracker on clients) so GitHub, GHES, and Jira URLs all resolve uniformly.

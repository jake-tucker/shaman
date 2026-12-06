# T3 Code GitHub Rate-Limiting, Caching, Transport, and Auth Mechanics

> **Ticket**: [jake-tucker/shaman#1044](https://github.com/jake-tucker/shaman/issues/1044) (parent map: [#1043](https://github.com/jake-tucker/shaman/issues/1043))
> **Primary source snapshot**: `references/t3code/` at commit `452355aa87990bd78d99dcedb2d61d1a75128fa5`
> **Official API docs verified**: GitHub REST API rate limits, GraphQL API rate & query limits, REST conditional requests (`ETag`/`If-None-Match`), GitHub Enterprise Cloud data residency (`*.ghe.com`), and GitHub Actions job logs / rerun endpoints.

---

## Executive Summary

T3 Code's GitHub integration is a **direct HTTP (GraphQL + REST) transport** that has eliminated `gh` CLI shelling for every pull request, issue, and repository API call. The `gh` CLI is used in only three narrow places: token retrieval (`gh auth token`), auth status discovery (`gh --version`, `gh auth status --json hosts`), and reading `gh config get http_unix_socket` at startup to honor Unix-socket proxies.

Rate-limit resilience rests on **five reinforcing layers**:

1. **Shared request policy & concurrency cap**: REST (`resource: "core"`) and GraphQL (`resource: "graphql"`) share a single `GitHubRequestPolicy` with an 8-slot concurrency semaphore (`CONCURRENCY = 8`), a 30-second full-response timeout, and unified primary/secondary rate-limit detection across HTTP `429`, HTTP `403`, and HTTP `200` GraphQL `RATE_LIMITED` responses.
2. **Per-resource 10% quota reserve + host-wide generation-leased pauses**: `GitHubQuota` tracks `x-ratelimit-*` headers per `(host, resource, credentialFingerprint)` and pauses background traffic once remaining quota drops below 10% (`RESERVE_RATIO = 0.1`), reserving the final 10% (down to `remaining >= 1`) for interactive / user-triggered calls. `SourceControlRateLimit` pauses all background calls on `(provider, host, credentialFingerprint)` using `Retry-After` → `x-ratelimit-reset` → 30 s–15 m exponential fallback, while interactive calls bypass pauses (`allowPaused: true`).
3. **Zero-quota conditional revalidation (`If-None-Match` / `304`)**: Polled check reads (`gitHubConditionalChecks`) and polled REST reads (`listUnfinishedWorkflowRuns`, `getPullRequestStack`) send `If-None-Match` so unchanged responses return `304 Not Modified` at zero primary quota cost.
4. **Multi-layer caching, coalescing, and stale-while-revalidate**: `PullRequestReadCache` persists `summary`/`stack` across restarts on disk with 64-stripe scope-revision invalidation; `PullRequestService` layers epoch-keyed in-memory `Cache`s (automatic in-flight coalescing), 10-minute stale-while-revalidate / last-good fallback windows, and push-gated listing invalidation; `GitManager` caches per-branch PR lookups with 60 s open / 5 m absent / 20 s–15 m failure backoff TTLs; `PullRequestWatchReactor` polls lightweight `PullRequestWatchFingerprint` queries (plus opt-in preview SSE event streams for GitHub App sessions) to avoid full detail/activity reads.
5. **GraphQL aliased batching & multi-repo search**: `GraphQLResolver.aliased` collapses concurrent per-PR and per-head lookups (25–100 aliases per document) into single GraphQL requests, while `searchPullRequests` batches up to 100 repositories per host into one GraphQL `search` query.

---

## 1. Quota Tracking & Rate-Limit Avoidance

### 1.1 Official GitHub API Rate-Limit Baseline

Verified against GitHub's official REST and GraphQL documentation:

| Limit type | REST API | GraphQL API | Official source |
| --- | --- | --- | --- |
| Primary limit (user / PAT / OAuth) | 5,000 requests/hour (unauthenticated: 60/hr; Actions `GITHUB_TOKEN`: 1,000/hr/repo; GHEC enterprise-owned: 15,000/hr) | 5,000 points/hour (Actions `GITHUB_TOKEN`: 1,000 pts/hr/repo; GitHub App installations: 5,000–12,500 pts/hr; GHEC: 15,000 pts/hr) | [REST rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api), [GraphQL rate limits](https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api) |
| Primary cost model | 1 request per call (`304 Not Modified` on authenticated conditional requests costs **0**) | Point-based: sum of max pages across unique connections ÷ 100, rounded (minimum **1 point/query**; max 500,000 total nodes/query) | [REST conditional requests](https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api#use-conditional-requests-if-appropriate), [GraphQL point calculation](https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api#calculating-points-for-the-primary-rate-limit) |
| Response headers | `x-ratelimit-limit`, `x-ratelimit-remaining`, `x-ratelimit-used`, `x-ratelimit-reset` (UTC epoch seconds), `x-ratelimit-resource` (`core`, `search`, `graphql`, …) | Same `x-ratelimit-*` HTTP headers (`x-ratelimit-resource: graphql`), plus optional `rateLimit { cost remaining resetAt }` query field | [REST rate limit headers](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api#checking-the-status-of-your-rate-limit) |
| Secondary concurrency limit | Max **100 concurrent requests**, shared across REST and GraphQL | Shared 100 concurrent requests | [REST secondary limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api#about-secondary-rate-limits) |
| Secondary throughput & CPU | Max **900 points/min** per REST endpoint; max **90 s CPU per 60 s real time**; max **80 content-generating requests/min** and **500/hour** | Max **2,000 points/min** for GraphQL; max **60 s GraphQL CPU per 60 s real time** (within the 90 s total) | [GraphQL secondary limits](https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api#about-secondary-rate-limits) |
| Rate-limit error signaling | HTTP `403` or `429`; primary has `x-ratelimit-remaining: 0` + `x-ratelimit-reset`; secondary carries `Retry-After` (seconds) and/or `"secondary rate limit"` body | Primary exhaustion often returns HTTP `200` with GraphQL error `type: "RATE_LIMITED"` and `x-ratelimit-remaining: 0`; secondary returns HTTP `403`/`429` | [REST exceeding rate limit](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api#exceeding-the-rate-limit), [GraphQL exceeding rate limit](https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api#exceeding-the-rate-limit) |

### 1.2 Per-Resource Quota Tracking and 10% Headroom Reserve (`GitHubQuota`)

File: `references/t3code/packages/source-control-github/src/server/GitHubQuota.ts`

- **Constants**: `RESERVE_RATIO = 0.1` (line 10).
- **Keying**: `${host.trim().toLowerCase()}\0${resource}\0${scope}` (lines 58–59), where `scope` is read from `SourceControlRateLimit.CredentialScope` (set to `credentialFingerprint` by `GitHubRequestPolicy.request`, line 454). This isolates quota snapshots per `(host, resource, credentialFingerprint)`.
- **Header parsing (`quotaFromHeaders`, lines 20–38)**: Reads `x-ratelimit-resource`, `x-ratelimit-limit`, `x-ratelimit-remaining`, and `x-ratelimit-reset` (`reset * 1_000` -> `resetAtMs`). Rejects missing/non-finite values, `limit <= 0`, or `remaining < 0`.
- **Observation without local debits (`observe`, lines 77–95)**: T3 explicitly avoids locally decrementing `remaining` because `304 Not Modified` responses and requests that never reach GitHub spend nothing (comment at line 40). Because regional GitHub edge responses can legitimately report a higher `remaining` balance within the same window, `observe` always overwrites the snapshot unless `quota.resetAtMs < previous.resetAtMs` (stale window guard, line 85).
- **Admission gate (`admit`, lines 61–75)**:
  - Passes immediately if no snapshot exists or `snapshot.resetAtMs <= now`.
  - Computes `floor = options?.allowReserve === true ? 1 : snapshot.limit * RESERVE_RATIO` (line 67). For a standard 5,000-point/request quota, background requests stop when `remaining < 500`, while interactive requests (`allowReserve: true`) may spend down to `remaining >= 1`.
  - When `snapshot.remaining < floor`, fails with `SourceControlRateLimitPausedError { provider: "github", host, retryAt: snapshot.resetAtMs }`.

### 1.3 Host-Wide Pause & Generation-Leased Cooldown (`SourceControlRateLimit`)

File: `references/t3code/packages/source-control-core/src/server/SourceControlRateLimit.ts`

- **Constants & Context refs**:
  - `FALLBACK_COOLDOWN = Duration.seconds(30)` (line 13)
  - `MAX_FALLBACK_COOLDOWN = Duration.minutes(15)` (line 14)
  - `CredentialScope`: `Context.Reference<string>` defaulting to `""` (lines 16–21)
  - `Interactive`: `Context.Reference<boolean>` defaulting to `false` (lines 24–27)
- **Keying**: `${key.provider}\0${key.host.trim().toLowerCase()}\0${scope}` (lines 75–77). Crucially, unlike `GitHubQuota`, pauses are **host-wide across resources** (`core` and `graphql` share one pause per `(provider, host, credentialFingerprint)`), matching the key `PullRequestService.withRateLimitBackoff` uses (`GitHubRequestPolicy.ts:358–360`).
- **Generation-leased concurrency safety (`RateLimitEntry { attempt, generation, retryAt }`, lines 38–42, 102–172)**:
  - `check(key, options)`: If `entry.retryAt > now` and `options?.allowPaused !== true`, fails with `SourceControlRateLimitPausedError`. Otherwise returns `entry?.generation ?? 0` as a `lease`.
  - `recordRateLimit({ ...key, lease, retryAt })`:
    - If `previous.generation > input.lease` (another concurrent request already tripped the limiter while this request was in flight), it **does not increment `attempt` or bump `generation`**—preventing parallel failures from exponentially inflating backoff—and only extends `retryAt` if `input.retryAt > previous.retryAt` (lines 125–137).
    - Otherwise increments `attempt`, computes `proposedRetryAt` from `input.retryAt` (if `> now`) or `now + min(30s * 2^(attempt - 1), 15m)` (`fallbackCooldownMs`, lines 79–84), takes `max(previous.retryAt, proposedRetryAt)` if already paused, and bumps `generation = max(previous.generation, lease) + 1`.
  - `recordSuccess({ ...key, lease })`: Resets `{ attempt: 0, generation: previous.generation, retryAt: 0 }` **only** if `previous.generation === input.lease && previous.retryAt <= now` (lines 165–170), so an earlier-dispatched success cannot clear a pause recorded by a newer generation.
- **`Retry-After` parsing (`retryAtFromHeader`, lines 86–96)**: Supports both integer delta-seconds (`/^\d+$/u` -> `now + seconds * 1_000`) and HTTP-date (`Date.parse(normalized)` when `> now`).

### 1.4 Shared Transport Policy, Concurrency Cap & Primary vs. Secondary Detection (`GitHubRequestPolicy`, `GitHubRest`, `gitHubGraphQlClient`)

Files:
- `references/t3code/packages/source-control-github/src/server/GitHubRequestPolicy.ts`
- `references/t3code/packages/source-control-github/src/server/GitHubRest.ts`
- `references/t3code/packages/source-control-github/src/server/gitHubGraphQlClient.ts`

- **Shared controls in `GitHubRequestPolicy`**:
  - `CONCURRENCY = 8` via a single `Semaphore.make(8)` shared across all REST and GraphQL requests (lines 23, 278, 410), keeping bursts far below GitHub's 100-concurrent-request secondary limit.
  - `DEFAULT_TIMEOUT = Duration.seconds(30)` (line 21), applied around both sending headers and streaming the full response body so a stalled host cannot hold a semaphore slot for undici's 5-minute body timeout (lines 426–439). Callers can override (e.g., `60s` for diffs and check logs).
  - `REQUEST_HEADERS = { "x-github-api-version": "2022-11-28", "user-agent": "t3code" }` (line 24).
  - Default max response size: `DEFAULT_MAX_RESPONSE_BYTES = 8 * 1024 * 1024` (8 MB) in both `GitHubRest.ts:17` and `gitHubGraphQlClient.ts:21` (overridable per call; e.g., 16 MB for batched head lookups and check logs, 32 MB for withheld-file diffs).
  - Resource assignment: `GitHubRest` always passes `resource: "core"` (`GitHubRest.ts:144`, noting search would need its own resource); `GitHubGraphQlAuth` always passes `resource: "graphql"` (`gitHubGraphQlClient.ts:96`).
- **Admission order (`attempt`, `GitHubRequestPolicy.ts:413–425`)**:
  1. Acquire concurrency semaphore slot (`CONCURRENCY = 8`).
  2. `quota.admit(host, input.resource, { allowReserve: input.allowReserve })` — blocks background reads below 10% remaining, interactive reads only when `remaining < 1`.
  3. `limits.check(key, input.allowReserve ? { allowPaused: true } : undefined)` — blocks background reads during an active host pause, allows interactive requests through.
  4. Send request under `CredentialScope = scope || held.fingerprint`.
- **Primary vs. secondary rate-limit classification (`isRateLimited`, `GitHubRequestPolicy.ts:160–186`)**:
  A response is classified as `RateLimited` if **any** of the following holds:
  1. `status === 429` (primary or secondary).
  2. GraphQL `errors` array is present AND (`headers["x-ratelimit-remaining"] === "0"` OR any error has `type === "RATE_LIMITED"` OR message matching `/rate limit (already )?exceeded/i`) — catches HTTP `200` GraphQL primary/secondary limits.
  3. `status === 403` AND (`headers["x-ratelimit-remaining"] === "0"` OR `body` matches `/rate limit|abuse detection mechanism/i` OR any GraphQL error message matches `/rate limit|abuse detection mechanism/i`).
  - *Crucial distinction*: A `403` without `x-ratelimit-remaining: 0` or limit/abuse text is treated as a permission refusal (`Failed`, mapped to `"forbidden"` in `GitHubPullRequestProvider.ts:147`), NOT a rate limit. A comment at lines 156–158 notes that older GHES hosts say `"abuse detection mechanism"`.
- **Reset timestamp extraction (`retryAtFrom`, `GitHubRequestPolicy.ts:145–153`)**: Prefers `Retry-After` (secondary limit wait) first via `retryAtFromHeader`, then falls back to `Number(headers["x-ratelimit-reset"]) * 1_000` (primary window reset) if in the future, else `undefined` (triggering `SourceControlRateLimit`'s 30 s–15 m exponential backoff).
- **Interactive vs. background classification (`PullRequestService.ts:499–696`, `GitManager.ts:3730`)**:
  - `PullRequestService.withRateLimitBackoff` wraps provider methods into two tiers:
    - **Always interactive** (`allowReserve: true`, `allowPaused: true`): all mutations (`runAction`, `updateChangeRequest`, `comment`, `updateComment`, `submitReview`, `replyToThread`, `setReaction`, `setThreadResolution`, `setReviewerRequest`, `setLabels`, `setFilesViewed`, `rerunChecks`) and interactive UI lookups (`getViewerPermissions`, `getCheckLogs`, `listReviewerCandidates`, `listLabelCandidates`, `listRepositoryLabels`, `searchRepositoryAuthors`, `searchRepositoryReferences`, and optionally `getViewer`).
    - **Background by default** (`Interactive = false` unless caller provides `true`, such as `GitManager.asUserAction`): `listChangeRequests`, `listChangeRequestsAcross`, `listChangeRequestStats`, `getChangeRequest`, `getChangeRequestPreview`, `getChangeRequestChecks`, `getChangeRequestSummary`, `getChangeRequestWatchFingerprint`, `getChangeRequestActivity`, `getReviewThreadComments`, `getDiff`, `getDiffFilePaths`, `getDiffFileContents`, `getFilesViewed`, `getFileStats`, `getFileRevisions`, `getChangeRequestStack`.
    - `changeRequestEvents` (SSE stream) is explicitly **unwrapped** so a long-lived stream does not hold a rate-limit lease for hours (`PullRequestService.ts:617–620`).
  - `GitHubRest.rest` and `GitHubGraphQlAuth.execute` default `allowReserve` to `SourceControlRateLimit.Interactive`, with per-call overrides (e.g., `allowReserve: false` for `isRepositoryStarred` in `driver.ts:79`, `allowReserve: true` for `getRoutingIdentity`, `getRepository`, `createPullRequest`, `listChangeRequests` with `state: "open"` in `GitHubSourceControlProvider.ts:1134`).

---

## 2. Conditional Requests, Read Caching & GraphQL Batching

### 2.1 Conditional Check Revalidation (`gitHubConditionalChecks.ts`)

File: `references/t3code/packages/source-control-github/src/server/gitHubConditionalChecks.ts`

`makeChecksRevalidator` wraps `getChangeRequestChecks` (`GitHubPullRequestProvider.ts:520–528`) so repeated polling of a PR's checks spends **0 primary quota** when nothing changed:

- **Cache & locking**: Effect `Cache` of capacity `128`, TTL `30 minutes`, keyed by `${credential.credentialFingerprint}\0${input.host}\0${input.repository}\0${input.number}` (lines 56–67, 80). Each entry carries a `Semaphore.makeUnsafe(1)` (`entry.gate`) to serialize revalidation per PR.
- **Pinned credential requirement**: If `PinnedGitHubCredential` is `null`, it skips conditional revalidation and runs `read` directly (lines 78–79), ensuring ETags never cross account boundaries.
- **Two-stage ETag revalidation**:
  1. `GET repos/{owner}/{repo}/pulls/{number}` with `If-None-Match`. On `200`, decodes `head.sha`; if `head.sha` changed, clears `entry.validators` (line 130) and clears `entry.value`.
  2. Concurrently (`concurrency: 3`, lines 145–170) paginates (`per_page=100`, up to `100` pages, tracking `Link: rel="next"`) across three REST endpoints using per-URL stored ETags:
     - `repos/{owner}/{repo}/commits/{headSha}/check-runs?filter=all`
     - `repos/{owner}/{repo}/commits/{headSha}/status`
     - `repos/{owner}/{repo}/actions/runs?head_sha={headSha}&event=pull_request`
- **Short-circuit vs. fallback**:
  - On `304 Not Modified`, `GitHubRest.classify` treats `304` as `Ok` whenever `ifNoneMatch` was sent (`GitHubRest.ts:110, 215`), and `get` reuses `previous.next` without clearing `entry.value`.
  - If all endpoints return `304`, `entry.value !== null`, and `now - entry.readAt < 5 * 60_000` (5-minute freshness ceiling, line 173), returns `entry.value` immediately without calling the GraphQL `read`.
  - If any endpoint returned `200` (or the 5-minute ceiling elapsed), runs the full GraphQL `read` while providing `KnownWorkflowRuns` context populated from the already-fetched `/actions/runs` bodies (lines 174–185). Inside `GitHubPullRequestApi.listActionRequiredRuns` (lines 1725–1741), `KnownWorkflowRuns` avoids a redundant REST fetch to `/actions/runs?status=action_required`.
  - Caches `entry.value` only when `fresh.workflowApprovalsRequired !== undefined && fresh.headSha === head.head.sha` (lines 193–196).
- **Graceful unsupported-endpoint degradation**: On `404` (`GitHubApiNotFoundError`) or `404`/`405`/`501` (`UNSUPPORTED_STATUSES`, line 52), sets `entry.supported = false`, raises internal `ChecksUnavailable` to interrupt sibling endpoints immediately, and falls back directly to `read`.

### 2.2 General Conditional REST Cache (`GitHubPullRequestApi.revalidatedRestRead`)

File: `references/t3code/packages/source-control-github/src/server/GitHubPullRequestApi.ts` (lines 1375–1412)

- Effect `Cache` `validators`: capacity `512`, TTL `1 hour`, keyed by `${fingerprint}\0${host}\0${path}` with `PinnedGitHubCredential` pinned to the same credential.
- Sends `If-None-Match` when cached; on `304`, writes the entry back via `Cache.set` (sliding 1-hour lifetime while actively polled) and decodes the cached JSON body.
- Used for:
  - `listUnfinishedWorkflowRuns`: `repos/{owner}/{name}/actions/runs?head_sha={headSha}&per_page=100` (line 2246)
  - `getPullRequestStack`: `repos/{owner}/{name}/stacks?pull_request={number}` (line 2259)

### 2.3 Disk-Persisted Cross-Restart Read Cache (`PullRequestReadCache`)

File: `references/t3code/apps/server/src/pullRequest/PullRequestReadCache.ts`

- **Backing**: Effect `PersistedCache` over `KeyValueStore.layerFileSystem("<providerStatusCacheDir>/pull-requests")` (falls back to `KeyValueStore.layerMemory` on directory errors), `STORE_ID = "pr-v2"`, `CONCURRENT_READS = 512`, `inMemoryCapacity: 512`, TTL **`60 seconds`** (`expiresAt = now + 60_000`, line 126). Failures are never cached (`Duration.zero`).
- **Scope**: Used by `PullRequestService.persistedRead` (`PullRequestService.ts:3240–3323`) for `summary` and `stack` reads. Keys are SHA-256 hex digests of `[operation, kind, host, repository, projectId, workspaceRoot, number, expectedAccountId, credentialNamespace]`.
- **Striped scope-revision invalidation**:
  - Stores a `revisions` map (`scope -> { revision: uuidV4, expiresAt: now + 60_000 }`) in KVS and a 1-slot in-memory `Cache`.
  - Every `get(key, lookup, scopes)` encodes current scope revisions into `Read.revision` (`scopes = ["project:<projectId>", refScope(input)]`).
  - Uses `SCOPE_STRIPES = 64` semaphores (each with `512` permits; reads acquire `1` permit per sorted unique stripe, `invalidate` acquires all `512` permits on its stripe plus `revisionWrites` `Semaphore(1)`). This ensures invalidating one PR or project waits for in-flight reads on that stripe (preventing stale writes under a new revision) without blocking unrelated PRs.
  - On revision mismatch against persisted storage, coalesces refreshes via a 0-TTL `refreshes` `Cache` (lines 137–145).
- **Maintenance & fail-open**:
  - Background fiber (`pruneExpiredEntryFiles`, lines 209–253) runs hourly and deletes entry files older than `ENTRY_FILE_MAX_AGE = 1 day`.
  - `KeyValueStoreError` / `PersistenceError` / `SchemaError` bypass directly to `lookup`; corrupt `revisions` clears the store and recovers; invalidation write failure disables the cache (`enabled = false`) rather than serving stale data.

### 2.4 Layered Service Caches, Coalescing, Stale Reads & Invalidation (`PullRequestService` & Provider Caches)

Files:
- `references/t3code/apps/server/src/pullRequest/PullRequestService.ts`
- `references/t3code/packages/source-control-github/src/server/GitHubPullRequestApi.ts`
- `references/t3code/packages/source-control-github/src/server/GitHubPullRequestProvider.ts`
- `references/t3code/packages/source-control-github/src/server/GitHubSourceControlProvider.ts`
- `references/t3code/packages/source-control-github/src/server/GitHubAppAccess.ts`

Because Effect's `Cache.makeWith` deduplicates concurrent requests for identical keys, every cache below automatically **coalesces in-flight reads** (and failed exits receive `Duration.zero` TTL so errors are never cached unless noted):

| Cache | Location | Capacity | TTL | Special mechanics |
| --- | --- | --- | --- | --- |
| `listCache` | `PullRequestService.ts:3324` | 64 | `30s` | Keyed by `listingsEpoch` + filters/cursors; retries once if joined lookup was interrupted by prior reader cancellation (`Cause.hasInterruptsOnly`). Listing seeds up to 64 `previewCache` entries (`DETAIL_CACHE_CAPACITY / 2`, line 1754). |
| `detailCache` | `PullRequestService.ts:3473` | 128 | `60s` (`10m` if `merged`) | Seeds `checksCache` (with original `observedAt`) and `recentStats`. Wrapped with `lastGoodDetail` stale-while-revalidate + 10 m fallback on `failed`/`rate-limited`. |
| `checksCache` | `PullRequestService.ts:3399` | 128 | `15s` (from `observedAt`) | TTL counts from read start so seeded checks keep exact age. Backed by `gitHubConditionalChecks`. |
| `watchFingerprintCache` | `PullRequestService.ts:3449` | 128 | `15s` | Shares `CHECKS_CACHE_TTL`; backed by batched `watchFingerprintResolver`. |
| `activityCache` | `PullRequestService.ts:3637` | 128 | `60s` (`10m` if `merged`) | Uses `lastGoodSummary.peek(key)?.state` to select merged TTL. |
| `changeBreakdownCache` | `PullRequestService.ts:3648` | 128 | `60s` (`10m` if `merged`) | Same state-aware TTL. |
| `previewCache` | `PullRequestService.ts:3674` | 128 | `60s` (`10m` if `merged`) | Reads directly from `detailCache` if already cached (`Cache.getSuccess`, line 3686). |
| `diffCache` + `staleDiff` + `diffFiles` | `PullRequestService.ts:3700, 3045, 4184` | 128 + `32 MB` UTF-16 patch budget | `60s` PR / `10m` commit; stale window `10m` | `diffCacheEvictions` enforces 32 MB UTF-16 budget (`DIFF_CACHE_PATCH_BUDGET_BYTES`); 1 m `sweepDiffs` drops expired diffs; `staleDiff.serve` serves stale diff immediately + forks background revalidation; `diffFiles` caches changed file path sets (`60s`) so file-content expansion avoids re-fetching patches. |
| `filesViewedCache` | `PullRequestService.ts:3820` | 128 | `15s` | Own `filesViewedEpochs` so toggling viewed files does not invalidate PR detail/listings. |
| `listStatsCache` + `recentStats` | `PullRequestService.ts:3838, 3186` | 32 batches / 2,048 refs | `60s` | Serves individually cached stats first, batches only missing refs. |
| `viewerFlights` + `viewersByHost` | `PullRequestService.ts:1278–1360` | 32 | `1s` in-flight / `10m` host map | Checks host pause outside `viewerFlights` so background reads cannot extend pauses. |
| `lastGoodSummary` / `lastGoodDetail` | `PullRequestService.ts:3082–3129` | 128 each | `10m` (`STALE_DETAIL_WINDOW`) | Serves held value immediately + background revalidation when `allowStale !== false`; falls back on `failed` or `rate-limited` errors; `supersedesReading` prevents older or non-merged reads from regressing newer/merged state. |
| `routingIdentities` | `GitHubPullRequestApi.ts:1088` | 128 | `10m` | Per-key `Semaphore(1)` lock prevents concurrent `/user` verification bursts. |
| `nodeIds` | `GitHubPullRequestApi.ts:1283` | 128 (LRU) | Unbounded (immutable) | Caches PR GraphQL node IDs across mutations and viewed-file toggles. |
| `refusedReviewers` | `GitHubPullRequestApi.ts:1613` | 512 | `10m` | Remembers PRs where viewer lacks team visibility on `requestedReviewers`, skipping straight to `requestedReviewers: 0`. |
| `searchCoverage` | `GitHubPullRequestProvider.ts:290` | 4,096 | `1h` (`0` on error) | Caches whether GitHub Search indexes a repo (handles renamed repos silently omitted from search); `SEARCH_COVERAGE_CONCURRENCY = 4`. |
| `repositoryIds` | `GitHubSourceControlProvider.ts:798` | 64 | `10m` (`30s` on error) | Matches renamed repositories by numeric ID. |
| `coverage` | `GitHubAppAccess.ts:156` | 8 | `2m` (`30s` on error) | Caches GitHub App installation coverage (`user/installations` + `/repositories`, up to 10 pages × 100). |

- **Credential namespacing**: `credentialCached` (`PullRequestService.ts:4167–4181`) injects `routingCredential.credentialFingerprint` into `refCacheKey` so pinned-account reads never share cache entries with another account.
- **Invalidation & turn-end / push refreshes**:
  - **Epoch-based O(1) invalidation**: Keys incorporate monotonic `epochCounter` values (`listingsEpoch`, `refEpochs`, `projectEpochs`, `filesViewedEpochs`, `fileRevisionEpochs`, `mergedEpochs`, cap `2,048` each with `projectEpochFloor` tracking evictions). Merged PRs pin their epoch in `mergedEpochs` so project refreshes do not needlessly re-fetch immutable merged PRs (`PullRequestService.ts:3145–3161`).
  - **Mutation invalidation (`invalidatedByMutation`, `runActionAndInvalidate`, `rerunChecks`, lines 3988–4140)**: Invalidates `readCache(refScope(ref))` **before and (`Effect.ensuring`) after** the mutation, bumps `refEpoch` and `listingsEpoch`, and publishes to `pullRequestRefreshes`.
  - **Turn-end vs. push refresh (`refreshAfterTurn`, lines 3960–3981; `refreshPushedPullRequests.ts:8–35`)**:
    - Plain turn end (`refreshAfterTurn(projectId)`): calls `forgetProviderReads()`, bumps `projectEpochs[projectId]`, invalidates `readCache("project:<projectId>")`, and notifies `pullRequestRefreshes` — **deliberately leaving `listingsEpoch` unchanged** to spare listing API quota.
    - After a git push (`refreshPushedPullRequests` -> `refreshAfterTurn(projectId, { pushed: true })`): **also bumps `listingsEpoch`** because a push can open or move a PR.
  - **Sweep-level sharing**: `withSharedProjectReads` (`PullRequestService.ts:386–389, 933`) caches project/remote resolution within a sync sweep.

### 2.5 Watch Fingerprinting & Preview SSE Event Streams

Files:
- `references/t3code/packages/source-control-github/src/server/pullRequestBatches.graphql` (lines 84–139)
- `references/t3code/packages/source-control-github/src/server/gitHubPullRequestJson.ts` (lines 1050–1071)
- `references/t3code/apps/server/src/orchestration-v2/PullRequestWatchReactor.ts` (lines 63–65, 171–208, 620–690)
- `references/t3code/packages/source-control-github/src/server/gitHubPullRequestEvents.ts`

- **Watch fingerprint (`PullRequestWatchFingerprint`)**: A compact, batched GraphQL query returning two strings (`toPullRequestWatchFingerprint`):
  - `status`: `state`, `mergeable`, `headRefOid`, `checkRunCountsByState`, `statusContextCountsByState`, and `mergeQueueRemovals.filteredCount` (gated to `github.com`).
  - `remarks`: `comments(first: 100, orderBy: { field: UPDATED_AT, direction: DESC })` (`totalCount` + newest `lastEditedAt`, so edits to old comments still move into the first page), `reviews(last: 100)` (`totalCount` + newest `lastEditedAt`), and `reviewThreads.totalCount`.
- **Read avoidance (`planRead`)**: Skips full `detail` and `activity` fetches when `status` and `remarks` match `lastReads` (unless a check-wait deadline `PULL_REQUEST_WATCH_NO_CHECKS_MS` passes, `inFlight` is true without `coversDetail`, or periodic reread expires: `FINGERPRINT_REREAD_MS = 30m` with fingerprint vs. `QUIET_REREAD_MS = 10m` without). When a fingerprint indicates a change, the reactor invalidates cached reads (`pullRequests.invalidate({ reference })` without notifying UI clients) before fetching fresh `detail`/`activity`.
- **Preview SSE event stream (`gitHubPullRequestEvents.ts`)**: For `github.com` sessions authenticated with the GitHub App (opt-in), subscribes to GitHub's preview `POST /event-subscriptions` for 5 PR event types (`review.submitted.v1`, `head.changed.v1`, `state.changed.v1`, `merge_conflict.v1`, `check_suite.status.changed.v1`), verifies `events_url` origin is `https://api.github.com`, streams SSE (`SILENCE_LIMIT = 45s` vs. GitHub's 15 s keep-alive, `HEALTHY_AFTER = 2m`, `MAX_FAILURES = 6`, jittered exponential backoff up to `60s`), deletes the subscription on release (`DELETE /event-subscriptions/{id}`), and pauses silently on refusal (`403`/`404` -> `REFUSED_PAUSE = 1h`; `422` subscription limit -> `LIMIT_PAUSE = 10m`) while polling takes over.

### 2.6 Branch PR Lookup Caching in `GitManager`

File: `references/t3code/apps/server/src/git/GitManager.ts` (lines 256–283, 1454–1730, 3325–3728)

- **`prLookupCache`** (capacity `2,048`):
  - Open PR found: `PR_LOOKUP_CACHE_TTL = 60 seconds`.
  - No open PR (absent, merged, or closed): `PR_LOOKUP_NO_OPEN_PR_CACHE_TTL = 5 minutes`.
  - Failure backoff: `prLookupFailureStreakByKey` tracks consecutive failures per key and returns `min(20s * 2^(streak - 1), 15m)` (`PR_LOOKUP_FAILURE_BASE_TTL = 20s`, `PR_LOOKUP_FAILURE_MAX_TTL = 15m`), preventing throttled lookups from retrying faster than healthy ones.
  - Unpublished local branches (no upstream / remote match) return `{ latest: null }` without hitting GitHub (lines 1605–1611).
- **Fallbacks & concurrency**:
  - `lastKnownPrByBranchKey` (cap `2,048`) returns the last known PR when a lookup fails, verified against branch and remote URL identity.
  - `settledPrLookupByBranchKey` remembers confirmed closed/merged PRs and skips fresh git/provider rechecks for `SETTLED_PR_LOOKUP_RECHECK_INTERVAL = 15 minutes` while the branch/remote fingerprint is unchanged.
  - `prLookupGitStateByKey` caches git metadata for `PR_LOOKUP_GIT_STATE_TTL = 5 minutes`; `BRANCH_PR_LOOKUP_CONCURRENCY = 4` caps concurrent branch PR lookups.
  - `invalidateStatus(cwd)` invalidates local/remote status caches, bumps `prLookupEpoch(cwd)`, and clears `prLookupGitStateByKey` for `cwd` (lines 3720–3727). It runs via `Effect.ensuring` after git mutations/pushes, while `refreshPushedPullRequests` triggers `PullRequestService.refreshAfterTurn(projectId, { pushed: true })`.

### 2.7 GraphQL Query Batching & Aliasing

Files:
- `references/t3code/packages/source-control-github/src/server/gitHubGraphQlClient.ts` (lines 239–245)
- `references/t3code/packages/source-control-github/src/server/GitHubPullRequestApi.ts` (lines 453, 476–478, 1903–1974)
- `references/t3code/packages/source-control-github/src/server/GitHubSourceControlProvider.ts` (lines 509–516, 646–656)
- `references/t3code/packages/source-control-github/src/server/githubStackActions.ts` (lines 178–186)
- `references/t3code/apps/server/src/pullRequest/PullRequestService.ts` (lines 125–126, 1634–1741)

All aliased resolvers share `GitHubGraphQlClient.batchKey(context)` = `JSON.stringify([PinnedGitHubCredential?.credentialFingerprint ?? null, CredentialScope])` (transport endpoint URL already isolates `host`). Using `GraphQLResolver.aliased` repeats each single-item query under unique field aliases in one GraphQL document—so a missing repository or PR fails only its own alias while costing as little as 1 GraphQL point for the entire batch:

| Resolver / Operation | Batch size (`batchN`) | Window (`setDelay`) | Notes |
| --- | --- | --- | --- |
| `PullRequestsByHead` (interactive, `GitHubSourceControlProvider.ts:647–652`) | **50** | `50ms` | Comment: 50 lookups keeps responses ~0.5 s at the same 1-point cost as 100; `maxResponseBytes = 16 MB`. |
| `PullRequestsByHead` (background, `GitHubSourceControlProvider.ts:653–656`) | **25** | `500ms` | Git status reads stagger by ~300 ms; 50 background lookups matching 100 PRs each approached GitHub's ~10 s timeout, whereas 25 took ~7 s. |
| `PullRequestSummary` (`GitHubPullRequestApi.ts:1904–1909`) | **25** (`STAT_ALIASES_PER_REQUEST`) | `10ms` (`SUMMARY_BATCH_WINDOW`) | Batches concurrent PR summary reads across linked threads. |
| `PullRequestWatchFingerprint` (`GitHubPullRequestApi.ts:1941–1946`) | **25** | `10ms` | Batches watch sweep fingerprints across all watched PRs on the same host/credential. |
| `PullRequestStats` (`GitHubPullRequestApi.ts:1964–1966`) | **25** | immediate tick | Batches `additions`/`deletions` stat backfills. |
| `PullRequestStackMembership` (`GitHubPullRequestApi.ts:1967–1969`) | **25** | immediate tick | Fetches stack badges only for rows that survive listing filters. |
| `SetFileViewed` (`GitHubPullRequestApi.ts:1971–1973`) | **100** (`FILES_VIEWED_PER_REQUEST`) | immediate tick | Combines bulk viewed-file toggles into one GraphQL mutation (top-level mutations execute in order). |
| `PullRequestBranchAccess` (`githubStackActions.ts:178–186`) | `open.length` | immediate tick | Verifies write/maintainer-edit permission across all open stack layers in one round trip. |
| Multi-repo `searchPullRequests` (`PullRequestService.ts:1721–1741`) | **100 repos** (`REPOSITORY_SEARCH_CHUNK`) | synchronous grouping | Groups repos sharing `(host, cursor.updatedBefore)` into one GraphQL `search` query (`repo:o/a repo:o/b ...`), falling back per-repo (`REPOSITORY_CONCURRENCY = 12`) only for `unresolved` repos. |

---

## 3. GraphQL vs. REST vs. `gh` CLI Split

### 3.1 Minimal `gh` CLI Footprint

**Zero PR, issue, or repository API operations shell out to `gh`.** Across the entire `packages/source-control-github` package, `gh` is spawned in only **three** places, all throttled by a shared concurrency key **`GH_PROCESS_CONCURRENCY = { key: "gh", limit: 4 }`** (`GitHubCredentials.ts:32`):

1. **Credential fallback** (`GitHubCredentials.ts:164–206`): `gh auth token --hostname <host> [--user <account>]`, timeout `10_000 ms`, env `{ GH_DEBUG: "", GH_PROMPT_DISABLED: "1", GH_ENTERPRISE_TOKEN: "", GITHUB_ENTERPRISE_TOKEN: "" }` (clearing enterprise env vars prevents `gh` from bypassing T3's `GH_HOST` guard; clearing `GH_DEBUG` prevents token logging).
   - **Error mapping**: `VcsProcessSpawnError` (`PlatformError` `NotFound`) -> `GitHubCliMissingError`; `VcsProcessExitError` or empty stdout -> `GitHubNotSignedInError`; `VcsProcessTimeoutError` -> `GitHubCliTimeoutError`; all other errors -> `GitHubCliFailedError`.
2. **Provider & auth status discovery** (`GitHubSourceControlProvider.ts:198–247`): `gh --version` and `gh auth status --json hosts` (explicitly detects `gh < 2.81.0` `"unknown flag: --json"` and advises upgrading).
3. **Unix-socket proxy discovery** (`GitHubHttpClient.ts:17–31`): `gh config get http_unix_socket`, timeout `10_000 ms`, env `{ GH_DEBUG: "", GH_PROMPT_DISABLED: "1" }` — run once when building the HTTP client layer; if set, routes API HTTP requests over that Unix socket (plain HTTP with original `Host` header, manual cross-origin auth stripping on redirects up to 10 hops).

**Linux/WSL D-Bus leak mitigation (`gitHubCliProcess.ts:10–63`)**: `makeGhProcess` wraps `gh` spawns on non-macOS systems with a UID: if `DBUS_SESSION_BUS_ADDRESS` is unset (or `"autolaunch:"`) and neither `/run/user/<uid>/bus` nor a valid `DBUS_SESSION_BUS_ADDRESS=<addr>` in `/run/user/<uid>/dbus-session` exists, it injects `DBUS_SESSION_BUS_ADDRESS: "disabled:"`. Without this, `gh`'s `godbus` keyring reader spawns an orphaned `dbus-launch` daemon on every lookup, eventually exhausting inotify watches on WSL and headless Linux hosts.

*(Local `git` CLI—not `gh`—is still used for `git remote -v`, `git config --get-regexp ^remote\..*\.gh-resolved$`, writing `branch.<branch>.gh-merge-base`, PR checkout, and `cascadeRebaseStack` in a temporary directory using `http.<remote>.extraheader` basic auth with `x-access-token:<token>`.)*

### 3.2 Complete GraphQL vs. REST Operation Matrix

| Transport | Operations | Primary files & rationale |
| --- | --- | --- |
| **GraphQL** | PR detail (`PullRequestCore`, `PullRequestCheckContexts` pagination), PR summary (`PullRequestSummary`), PR stats (`PullRequestStats`), PR watch fingerprint (`PullRequestWatchFingerprint`), PR preview, PR activity (`PullRequestActivity`, `PullRequestCommitStats`), review threads & comments (`ReviewThreads`, `ReviewThreadComments`), PR listing & cross-repo search (`PullRequestSearch`, `PullRequestList`), PR by number (`PullRequestByNumber`), PRs by bare head branch (`PullRequestsByHead`), PR heads by branch (`PullRequestHeads`), stack membership (`PullRequestStackMembership`), stack layer branch access (`PullRequestBranchAccess`), files viewed & file stats (`PullRequestFilesViewed`, `PullRequestFileStats`), viewer permissions (`ViewerPermissions`), routing identity fallback (`RoutingIdentityViewer`), reviewer/label/author/reference candidates (`ReviewerCandidates`, `LabelCandidates`, `RepositoryLabels`, `RepositoryAuthors`, `RepositoryReferences`), PR node ID & subject ownership checks (`PullRequestNodeId`, `PullRequestSubject`), PR mutations (`MergePullRequest`, `EnablePullRequestAutoMerge`, `DisablePullRequestAutoMerge`, `DisableStackAutoMerge`, `MarkPullRequestReadyForReview`, `ConvertPullRequestToDraft`, `ClosePullRequest`, `ReopenPullRequest`, `UpdatePullRequestBranch`, `RevertPullRequest`, `DeletePullRequestBranch` via `updateRefs`, `UpdatePullRequest`, `AddComment`, `UpdateIssueComment`, `UpdateReviewComment`, `AddReviewThreadReply`, `ResolveReviewThread`, `UnresolveReviewThread`, `AddReaction`, `RemoveReaction`, `SetFileViewed`), Issue tracker reads/status/reactions/templates/candidates (`IssueViewer`, `IssueSearch`, `IssueDetail`, `IssueComments`, `IssueStatuses`, `SetIssueStatus`, `IssueCommentScope`, `IssueTemplates`, `IssueCandidates`). | `GitHubPullRequestApi.ts`, `GitHubSourceControlProvider.ts`, `GitHubIssueTracker.ts`, `githubStackActions.ts`, `*.graphql`. Chosen for nested object graphs, aliased batching, cross-repo search, cursor pagination, and mutations without REST equivalents (auto-merge, draft conversion, viewed-file state, thread resolution, reactions). |
| **REST** | Viewer / routing identity (`GET /user`, with GraphQL fallback on `403` for fine-grained tokens), repository metadata & ID (`GET /repos/{o}/{r}`), create repo (`POST /user/repos`, `POST /orgs/{o}/repos`), star status/action (`GET`/`PUT /user/starred/{o}/{r}`), create PR (`POST /repos/{o}/{r}/pulls`), PR lookup by owner-qualified head `owner:branch` (`GET /repos/{o}/{r}/pulls?head=owner:branch` — GraphQL cannot filter by head owner!), PR/commit raw diff (`GET /repos/{o}/{r}/pulls/{n}` & `/commits/{sha}` with `Accept: application/vnd.github.diff`), paged PR/commit files (`GET .../pulls/{n}/files`, `/commits/{sha}`), compare merge-base (`GET .../compare/{base}...{head}?per_page=1&page=2`), raw file contents (`GET .../contents/{path}?ref={sha}` with `Accept: application/vnd.github.raw+json`), review submission (`POST .../pulls/{n}/reviews`), reviewer requests (`POST`/`DELETE .../pulls/{n}/requested_reviewers`), PR labels (`POST`/`DELETE .../issues/{n}/labels`), conditional check revalidation (`pulls/{n}`, `commits/{sha}/check-runs`, `commits/{sha}/status`, `actions/runs`), Actions workflow approvals (`GET .../actions/runs?status=action_required`, `POST .../actions/runs/{id}/approve`), unfinished workflow runs (`GET .../actions/runs?head_sha=...`), Actions job logs & fallback check-runs/annotations (`GET .../actions/jobs/{id}/logs`, `check-runs/{id}`, `check-runs/{id}/annotations`), Actions reruns (`GET .../actions/jobs/{id}`, `GET .../actions/runs/{id}/jobs`, `POST .../actions/runs/{id}/rerun-failed-jobs`, `POST .../actions/jobs/{id}/rerun`), PR stacks & async stack merge (`GET .../stacks`, `PUT .../pulls/{n}/merge-async`, `GET .../merge-async/{uuid}`), preview SSE event subscriptions (`POST`/`DELETE /event-subscriptions`), GitHub App coverage (`GET /user/installations`, `GET /user/installations/{id}/repositories`), link enrichment (`GET /repos/{o}/{r}/issues/{n}`), SAML media signed URL rendering (`POST /markdown`), Issue mutations (`POST /repos/{o}/{r}/issues`, `POST .../issues/{n}/comments`, `PATCH .../issues/{n}`). | `GitHubPullRequestApi.ts`, `GitHubSourceControlProvider.ts`, `GitHubIssueTracker.ts`, `gitHubConditionalChecks.ts`, `githubStackActions.ts`, `gitHubPullRequestEvents.ts`, `GitHubAppAccess.ts`, `gitHubMediaFetch.ts`, `driver.ts`. Chosen where ETag `304` revalidation matters, where raw patches/files/logs are streamed, where GraphQL lacks the filter/API (owner-qualified head, Actions, stacks, installations), or where REST mutations are simpler (reviews, labels, reviewers, issues). |

---

## 4. Credentials, Host Normalization & GHES

### 4.1 Credential Precedence & App Fallback

Files:
- `references/t3code/packages/source-control-github/src/server/GitHubRequestPolicy.ts` (lines 256–342, 440–464)
- `references/t3code/packages/source-control-github/src/server/GitHubCredentials.ts` (lines 120–302)
- `references/t3code/packages/source-control-github/src/server/GitHubAppSignIn.ts` (lines 28–30, 189–301)
- `references/t3code/packages/source-control-github/src/server/GitHubAppAccess.ts` (lines 108–212)

Exact resolution order in `GitHubRequestPolicy.choose(host, personal)`:

1. **`PinnedGitHubCredential`** (Context ref): Used when a caller already verified and pinned a credential (e.g., `withVerifiedCredential`, `revalidatedRestRead`, `GitHubAppAccess.readAsApp`). If `pinned.host !== host`, fails immediately with `GitHubApiAuthenticationError`.
2. **Settings PAT** (`credentials.saved(host)` -> `source: "settings"`):
   - Validates `isGitHubHost(host)` (else `GitHubNotSignedInError`).
   - Checks `settings.hosts[host]?.enabled === false` (else fails with `GitHubHostDisabledError`).
   - Resolves `settings.tokens[host]` via `requireSettingsSecretLiteral` (supports secret providers). If non-empty, returns immediately—**Settings PAT outranks GitHub App sign-in, env vars, and `gh`**.
3. **GitHub App sign-in** (`GitHubAppSignIn`, `source: "app"`, skipped when `personal: true` or off `github.com`):
   - Enabled only when `FeatureFlags.githubAppClientId` is configured and `host` is in `APP_SIGN_IN.hosts` (`["github.com"]`, `definition.ts:53`).
   - Uses OAuth Device Flow (`/login/device/code` + `/login/oauth/access_token`), proactively refreshing under `Semaphore(1)` when within `REFRESH_MARGIN_MS = 5 minutes` of `accessTokenExpiresAt` (or if the token was marked `refused` after a `401`). If a refresh fails while the current token is still valid and not refused, keeps using it; if refresh fails fatally, falls back to personal credential (lines 325–329).
   - **Automatic single-retry fallback on app-refused repos (`refusedToApp`, lines 256–270, 440–448)**: Because a GitHub App only sees repositories where it is installed, if a request made with `held.fromApp` returns `NotFound`, `Ok` with `withheld: true` (GraphQL `NOT_FOUND`/`FORBIDDEN` partial error), or `Failed` with HTTP `403` and `"not accessible by integration"`, `GitHubRequestPolicy` records the quota headers, marks success on the app lease, and retries **once** with `personalCredential(host)`.
   - For pinned repository operations (`captureVerifiedCredential`, `cascadeRebaseStack`), `GitHubAppAccess.credentialFor(host, repository)` consults cached installation coverage (`user/installations` + `/repositories`, 2 m TTL) up front and picks `{ personal: true }` when the repo is not confirmed covered.
4. **Environment variables** (`environmentToken(host, env)`, `source: "env"`, `GitHubCredentials.ts:133–148`):
   - Rejects `!isGitHubHost(host)`.
   - If `host === "github.com" || host.endsWith(".ghe.com")` (`isGitHubDotCom`): checks `GH_TOKEN`, then `GITHUB_TOKEN`.
   - Otherwise (self-hosted GHES): **only** if `env.GH_HOST?.trim().toLowerCase() === host`, checks `GH_ENTERPRISE_TOKEN`, then `GITHUB_ENTERPRISE_TOKEN`. This prevents an untrusted git remote URL from exfiltrating enterprise tokens.
5. **`gh auth token`** (`fromGh(host, account)`, `source: "gh"`, `GitHubCredentials.ts:164–253`):
   - Runs `gh auth token --hostname <host>` (plus `--user <account>` if a preferred account is set in Settings for that host).
   - If the configured account returns `GitHubNotSignedInError`, retries once without `--user` (`fromGh(host, undefined)`, lines 242–245).

### 4.2 Token Fingerprinting, Caching & Invalidation

- **Fingerprint (`fingerprintOf`, `GitHubCredentials.ts:158–162`)**: `${host}:${sha256_hex(token)}`. Used as the scope/key everywhere (rate-limit `CredentialScope`, `GitHubQuota`, `gitHubConditionalChecks`, `revalidatedRestRead`, `routingIdentities`, `PullRequestService.credentialNamespace`, `gitHubMediaFetch.signedUrls`) so raw tokens never appear in cache keys or spans.
- **Credential cache (`GitHubCredentials.ts:233–268`)**:
  - Key: `account === undefined ? host : "${host}\0${account}"`, capacity `32`.
  - TTL: `TOKEN_TTL = 5 minutes` on success; `Duration.zero` on transient CLI errors (`GitHubCliFailedError`, `GitHubCliTimeoutError`); `MISSING_TTL = 10 seconds` on missing CLI / not-signed-in errors. Settings PATs bypass this cache and are read directly from settings.
- **Invalidation on HTTP `401` (`GitHubRequestPolicy.ts:389–393`)**: Calls `appSignIn.invalidate(host, token)` (adds exact token to `refused` set so the next `token()` refreshes) AND `credentials.invalidate(host)` (evicts the `GitHubCredentials` cache entry).

### 4.3 Hostname Validation, SSH Aliases & API Base URL Derivation

Files:
- `references/t3code/packages/source-control-core/src/server/pullRequestUtils.ts` (`normalizeHost`)
- `references/t3code/packages/source-control-github/src/server/GitHubCredentials.ts` (`isGitHubHost`)
- `references/t3code/packages/source-control-github/src/server/GitHubRequestPolicy.ts` (`gitHubApiUrls`)
- `references/t3code/packages/source-control-github/src/shared/definition.ts` (`isGitHubHost`, `recognizeRemote`)
- `references/t3code/packages/source-control-github/src/server/gitHubRepositoryResolution.ts` (`gitHubApiHostForRemote`, `resolveGitHubRepository`, `selectGitHubBaseRepository`)

- **Normalization**: `normalizeHost(host) = host.trim().toLowerCase()`.
- **Two distinct `isGitHubHost` checks**:
  1. **Security validator (`GitHubCredentials.isGitHubHost`, lines 120–126)**: Strict regex `/^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)*(?::\d{1,5})?$/`. Rejects schemes, slashes, `@` userinfo, queries, fragments, uppercase, or whitespace so constructing API URLs from host text can never redirect a Bearer token to an attacker-controlled origin.
  2. **Provider recognition (`definition.ts:35–38`)**: Matches `host === "github.com" || host.endsWith(".ghe.com") || host.split(".").includes("github")`. Self-hosted GHES instances whose hostname does not contain a `github` DNS label are identified dynamically by `makeDiscovery.refineUnknownRemote` (`GitHubSourceControlProvider.ts:317–339`), which checks whether `api.credential(host)` succeeds (or returns `GitHubHostDisabledError`).
- **SSH alias handling (`gitHubRepositoryResolution.ts:157–191`)**:
  - For **SSH remotes only**: single-label hostnames containing `"github"` (e.g. `git@github-work:o/r`) or dotted aliases matching `/^github\.com-[a-z0-9_-]+$/u` (e.g. `github.com-personal`) map to `github.com`. Multi-dot DNS hosts and HTTPS remotes are never rewritten to `github.com`, preventing credential leakage.
  - Repository selection mirrors `gh` priority: `GH_REPO` env var → `remote.<name>.gh-resolved` git config mark → `upstream` / `github` / `origin` ranking → sole/first remote.
- **API base URL derivation (`gitHubApiUrls`, `GitHubRequestPolicy.ts:113–125`)** — verified against [GitHub Enterprise Cloud data residency docs](https://docs.github.com/en/enterprise-cloud@latest/admin/data-residency/about-github-enterprise-cloud-with-data-residency):

| Normalized host | REST base URL | GraphQL endpoint | Feature gating in T3 |
| --- | --- | --- | --- |
| `github.com` | `https://api.github.com` | `https://api.github.com/graphql` | Full features: GitHub App sign-in, PR stacks, merge queue removals, `isRequired` checks, SSE event streams, automatic link enrichment (`resolveLink` refuses non-`github.com` hosts). |
| `*.ghe.com` (GHEC with data residency) | `https://api.<host>` | `https://api.<host>/graphql` | Uses `GH_TOKEN`/`GITHUB_TOKEN` (treated as `isGitHubDotCom`); no App sign-in, stacks, merge queue removals, `isRequired`, or SSE streams. |
| Self-hosted GHES (`<host>`) | `https://<host>/api/v3` | `https://<host>/api/graphql` | Env token requires `GH_HOST === <host>` (`GH_ENTERPRISE_TOKEN`/`GITHUB_ENTERPRISE_TOKEN`); no App sign-in, stacks, merge queue removals, `isRequired`, or SSE streams. |

---

## 5. Private Media Proxying & CI Logs / Reruns

### 5.1 Safe Private Media Proxying (`gitHubMediaFetch.ts`, `gitHubMedia.ts`, `sourceControlMediaResponse.ts`)

Files:
- `references/t3code/packages/source-control-github/src/shared/gitHubMedia.ts`
- `references/t3code/packages/source-control-github/src/server/gitHubMediaFetch.ts`
- `references/t3code/apps/server/src/assets/sourceControlMediaResponse.ts`
- `references/t3code/packages/source-control-github/src/server/driver.ts` (lines 102, 109–111)

- **URL allowlisting & rewriting (`gitHubMediaUrl`, `gitHubMedia.ts:57–73`)**:
  - HTTPS only. Accepts `raw.githubusercontent.com`, `media.githubusercontent.com`, and `github.com`/`www.github.com` paths matching:
    - `/user-attachments/assets/<id>` (marked `immutable: true`, `kind: "unknown"`)
    - `/<owner>/<repo>/assets/<num>/<id>` (legacy uploads, `immutable: true`)
    - `/<owner>/<repo>/(raw|blob)/<path>` (rewritten to `https://raw.githubusercontent.com/<owner>/<repo>/<path>`, `immutable: true` only when ref is a 40-hex commit SHA).
- **Credential host allowlist & redirect safety (`gitHubMediaFetch.ts:22–33, 79–113`)**:
  - `GITHUB_CREDENTIALED_MEDIA_HOSTS`: **`github.com`, `www.github.com`, `raw.githubusercontent.com`, `media.githubusercontent.com`** only, strictly `https:` and default port `""`.
  - Uses **`redirect: "manual"`** with **`MAX_REDIRECTS = 3`**, rejecting any redirect with non-HTTPS protocol or embedded `username`/`password`.
  - **Strips `Authorization: Bearer` on redirects to non-credentialed hosts** (such as presigned `objects.githubusercontent.com` or `private-user-images.githubusercontent.com`), preventing token leakage and avoiding object-store rejections of requests carrying both a query signature and a Bearer header.
  - Sends `accept-encoding: identity` (transparent streaming), disables HTTP client tracing spans (prevents signed URL JWTs from leaking into traces), and uses the raw `HttpClient` rather than `GitHubHttpClient`'s Unix-socket wrapper (`driver.ts:102, 109–111`).
  - Always reads credentials for `"github.com"` fresh on each fetch so media loads immediately after sign-in.
- **Git LFS pointer fallback (`gitHubMediaFetch.ts:167–180`)**: When a `raw.githubusercontent.com` URL returns `text/plain` (an LFS pointer), retries against `https://media.githubusercontent.com/media<pathname><search>` and returns it if status is `200`/`206` with an `image|video|audio/*` `Content-Type`.
- **SAML SSO signed-URL fallback (`gitHubMediaFetch.ts:115–201`)**:
  - Organizations enforcing SAML SSO respond to Bearer-authenticated attachment requests with an HTML sign-in page (`content-type: text/html`).
  - For validated `github.com` attachment URLs (with explicit repo context; legacy attachment paths enforce their own repo and cannot be overridden), T3 calls `POST /markdown` (`mode: "gfm"`, `context: repository`, `text: "![](<url>)"`, `accept: "text/html"`), extracts `<img src="https://private-user-images.githubusercontent.com/...?jwt=...">`, and fetches it **without** a Bearer token.
  - Caches signed URLs in memory (`SIGNED_URL_CACHE_TTL_MS = 4 minutes` vs. GitHub's ~5-minute JWT lifetime; `SIGNED_URL_CACHE_MAX_ENTRIES = 64`), keyed by `[credentialFingerprint, repository, url]`, re-verifying the active credential fingerprint before caching to guard against mid-request account switches, and evicting on `>= 400` / re-rendering on `403`.
- **Server proxy hardening (`sourceControlMediaResponse.ts`)**:
  - Forwards only `range` and `if-range` request headers; forwards only `content-type`, `content-length`, `content-range`, `accept-ranges`, `etag`, `last-modified` response headers.
  - Enforces `MEDIA_CONTENT_TYPE_PATTERN = /^(?:image|video|audio)\/[\w!#$&^.+-]+$/i` (falling back to MIME lookup from `fileName`, else returning **`415 Unsupported Media Type`**).
  - Sets `x-content-type-options: nosniff`, `cache-control: private, max-age=<remaining>` (or `private, no-store`), maps upstream `5xx` -> `502`, and adds `content-security-policy: default-src 'none'; style-src 'unsafe-inline'; sandbox` to `image/svg+xml`.

### 5.2 CI Logs (`ci_logs` / `PullRequestService.checkLogs` / `GitHubPullRequestApi.readCheckLogs`)

Files:
- `references/t3code/apps/server/src/mcp/toolkits/pullRequests/tools.ts` (lines 846–866)
- `references/t3code/apps/server/src/mcp/toolkits/pullRequests/handlers.ts` (lines 1398–1410)
- `references/t3code/apps/server/src/pullRequest/PullRequestService.ts` (lines 4007–4077)
- `references/t3code/packages/source-control-core/src/server/PullRequestProvider.ts` (lines 235–259)
- `references/t3code/packages/source-control-github/src/server/GitHubPullRequestApi.ts` (lines 867, 3018–3099)

Official API verified: [Download job logs for a workflow run](https://docs.github.com/en/rest/actions/workflow-jobs#download-job-logs-for-a-workflow-run) (`GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs` returns a `302` redirect to a plain-text log URL expiring after 1 minute; requires `actions: read` / `repo` scope).

- **Selection & defaults**:
  - `selectChecks` reads checks via `getChangeRequestChecks` (or `getChangeRequest`). If `check` is omitted, selects checks with `status === "failure" || status === "cancelled"`; if named, performs a case-insensitive exact match (failing with the full list of check names if none match).
  - Unnamed calls cap fetched checks at `DEFAULT_CHECK_LOGS = 5`; additional failing checks return `{ log: null, detail: "Not read, to keep the reply short. Ask for this check by name." }`.
  - MCP tool `ci_logs` accepts `tailLines` in `[1, 2000]`, defaulting to **`200`**.
- **Job ID extraction & download**:
  - `gitHubActionsJobId(url)` extracts the numeric job ID from `/runs/\d+/jobs?/(\d+)` or `https://<host>/<o>/<r>/runs/(\d+)`. Non-Actions checks immediately return `log: null` with an explanatory `detail`.
  - Downloads `GET repos/{owner}/{name}/actions/jobs/{jobId}/logs` with `concurrency: 4`, `maxResponseBytes: CHECK_LOG_MAX_BYTES` (**`16 MB`**), `timeout: 60 seconds`. Standard `fetch` strips the `Authorization` header on the cross-origin `302` redirect to blob storage.
- **Tail trimming (`tailLogLines`, `PullRequestProvider.ts:246–259`)**:
  - Strips trailing newline, slices last `tailLines` lines, and enforces **`LOG_TAIL_MAX_CHARS = 32_000`** (avoiding minified/progress-bar lines flooding agent context) while preserving UTF-16 surrogate-pair boundaries (`[\uD800-\uDBFF][\uDC00-\uDBFF]`).
  - If the HTTP stream was cut at 16 MB (`response.truncated`), marks `truncated: true` and sets `detail: "The log is too large; this is from its start."`.
- **Missing-log check-run fallback (`missingLog`, `GitHubPullRequestApi.ts:3026–3056`)**:
  - On `GitHubApiNotFoundError` or `GitHubApiResponseError` (e.g., billing block, skipped job, expired log), exploits the fact that a GitHub Actions `job_id` equals its check-run ID and concurrently fetches (`concurrency: 2`):
    - `GET repos/{owner}/{name}/check-runs/{jobId}`
    - `GET repos/{owner}/{name}/check-runs/{jobId}/annotations?per_page=50`
  - Combines conclusion, `output.title`, `output.summary`, and annotations into `detail` with `log: null`. Authentication and rate-limit errors still propagate and fail the entire call.

### 5.3 CI Reruns (`ci_rerun` / `PullRequestService.rerunChecks` / `GitHubPullRequestApi.rerunChecks`)

Files:
- `references/t3code/apps/server/src/mcp/toolkits/pullRequests/tools.ts` (lines 868–883)
- `references/t3code/apps/server/src/mcp/toolkits/pullRequests/handlers.ts` (lines 1411–1435)
- `references/t3code/apps/server/src/pullRequest/PullRequestService.ts` (lines 4079–4120)
- `references/t3code/packages/source-control-github/src/server/GitHubPullRequestApi.ts` (lines 868, 905–908, 3101–3190)

Official APIs verified:
- [Re-run failed jobs from a workflow run](https://docs.github.com/en/rest/actions/workflow-runs#re-run-failed-jobs-from-a-workflow-run): `POST /repos/{owner}/{repo}/actions/runs/{run_id}/rerun-failed-jobs` (requires `actions: write` / `repo` scope).
- [Re-run a job from a workflow run](https://docs.github.com/en/rest/actions/workflow-runs#re-run-a-job-from-a-workflow-run): `POST /repos/{owner}/{repo}/actions/jobs/{job_id}/rerun` (requires `actions: write` / `repo` scope).

- **Fresh selection**: Calls `forgetChangeRequestReads({ repository, number })` before `selectChecks` so stale failed jobs that were already retried or superseded are not re-selected.
- **Run grouping & smart endpoint choice (`GitHubPullRequestApi.ts:3104–3190`)**:
  1. Resolves `run_id` for each Actions check via `GET repos/{owner}/{name}/actions/jobs/{jobId}` (`concurrency: 4`) and groups selected jobs by `run_id`.
  2. Per workflow run (`concurrency: 2`):
     - If **more than one** selected job belongs to the same `run_id`, fetches `GET repos/{owner}/{name}/actions/runs/{runId}/jobs?filter=latest&per_page=100`.
     - If `total_count <= jobs.length` (no truncated pages) AND the set of failed jobs (`conclusion` in `{"failure", "cancelled", "timed_out", "startup_failure"}`) **exactly equals** the selected jobs, calls `POST repos/{owner}/{name}/actions/runs/{runId}/rerun-failed-jobs` once to re-run all of them together.
     - Otherwise, calls `POST repos/{owner}/{name}/actions/jobs/{first.jobId}/rerun` for the first job only, and reports `ONE_JOB_AT_A_TIME` (`"GitHub re-runs one job of a run at a time. Re-run this one after the other finishes."`) on the remaining jobs in that run, because GitHub refuses a second job re-run while the workflow run is already re-running.
- **Cache invalidation & watch reopen**:
  - `PullRequestService.rerunChecks` runs `readCache.invalidate(refScope(ref))`, bumps `refEpoch` and `listingsEpoch`, and publishes `pullRequestRefreshes` in `Effect.ensuring` (even on error, because a failure can mean a run already restarted).
  - The MCP `ci_rerun` handler dispatches `thread.pull-request-watch.checks-reopen` whenever at least one check reran and a linked watch already had `checksPending !== undefined`, ensuring the watch waits for the new CI run rather than settling on stale results.

---

## 6. Architectural Implications & Notable Surprises for Shaman

1. **Direct HTTP first, `gh` only as an optional credential helper**: Shaman does not need to wrap `gh pr ...` / `gh issue ...` subprocesses at all. Implementing a single Rust HTTP transport (using `reqwest`) over GitHub's GraphQL + REST endpoints—with `gh auth token` strictly as a credential fallback—gives exact header visibility (`x-ratelimit-*`, `Retry-After`, `ETag`), avoids subprocess spawn overhead, and keeps Windows/macOS/Linux parity clean (remembering the Linux/WSL `DBUS_SESSION_BUS_ADDRESS=disabled:` safeguard if Shaman ever invokes `gh`).
2. **Separate per-resource quota reserve vs. host-wide pause**: Track `GitHubQuota` per `(host, resource, credential_fingerprint)` with the 10% interactive reserve, while keeping `SourceControlRateLimit` pauses host-wide across `(provider, host, credential_fingerprint)` with generation leases so concurrent 403/429 responses never double-bump exponential backoff.
3. **Interactive vs. background priority is essential**: Without distinguishing interactive user/agent tool calls (`allowReserve: true, allowPaused: true`) from background polling/watches (`allowReserve: false, allowPaused: false`), background PR watches can starve explicit user actions or exhaust the final 10% of hourly quota.
4. **Watch fingerprints + conditional `If-None-Match` are the biggest quota multipliers**: Together, aliased GraphQL batching (25–50 lookups per 1-point request), `PullRequestWatchFingerprint` (avoiding full detail/activity reads for up to 30 minutes when unchanged), and `If-None-Match` (`304` = 0 primary quota) allow monitoring dozens of PRs with negligible hourly burn.
5. **Security invariants worth porting verbatim**:
   - Strict bare-hostname validation (`isGitHubHost`) before interpolating host into API URLs.
   - Restricting `GH_ENTERPRISE_TOKEN` / `GITHUB_ENTERPRISE_TOKEN` strictly to `GH_HOST` (and clearing them in `gh auth token` subprocess env).
   - Pinning credentials (`PinnedGitHubCredential`) across account switches and keying all caches (ETags, read cache, routing identities, signed media URLs) by `sha256(token)` fingerprint rather than host alone.
   - Manual redirect handling on media proxies that strips `Authorization` when leaving the 4 credentialed GitHub media hosts, plus SVG sandboxing CSP and `nosniff`.
6. **Subtle GitHub API quirks T3 already solved**:
   - GraphQL primary rate limits arrive as **HTTP `200`** with `errors[].type === "RATE_LIMITED"`, while `403` can be either a secondary rate limit or a genuine permission denial.
   - GraphQL cannot filter PRs by head owner (`owner:branch`), requiring REST fallback for fork/default-branch disambiguation.
   - GitHub Actions refuses a second `/jobs/{id}/rerun` while a run is already re-running, requiring run grouping and `/runs/{id}/rerun-failed-jobs` when the selection matches all failed jobs.
   - GitHub Actions `job_id === check_run_id`, allowing `/check-runs/{id}` + `/annotations` as a rich fallback when job logs are missing or expired.
   - Organizations with SAML SSO return HTML login pages for attachment URLs even with a valid Bearer token, requiring the `POST /markdown` signed-URL workaround.

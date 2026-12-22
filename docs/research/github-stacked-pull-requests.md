# What can Shaman rely on from GitHub's native stacked pull requests?

**Enough to build on, on GitHub's own cloud only.** Stacks have been [generally available on every github.com plan since 6 October 2026](https://github.blog/changelog/2026-10-06-stacked-pull-requests-generally-available/). REST can create, extend, read, dissolve and merge one, on any trunk branch. Three things need designing around:

- No documented API rebases a stack, yet a stack must be linear to merge.
- One merge request carries one merge method for every pull request it lands.
- GitHub rewrites the branches above after a partial merge, so local worktrees go stale.

Read on 22 December 2026. Nothing was created, changed or merged. Each claim is one of:

- **Documented**: GitHub's docs, changelog, OpenAPI description or GraphQL schema. The default when no label is given.
- **Observed**: read from public repositories. It happened, but GitHub does not promise it.
- **Reported**: an open issue in `github/gh-stack` that GitHub has not confirmed. A risk to design for, not a fact.
- **Inferred**: my conclusion.

## Answers

### 1. Release status, availability and detection

| Where | Available? |
| --- | --- |
| github.com | Yes, on [all plans](https://github.blog/changelog/2026-10-06-stacked-pull-requests-generally-available/), with [nothing to enable](https://docs.github.com/en/pull-requests/tutorials/roll-out-stacked-prs) |
| Enterprise Cloud | Yes. The [docs feature flag](https://github.com/github/docs/blob/c31498743de93403add24bf4f5ffcfe7812433c4/data/features/pr-stacks.yml) and OpenAPI description include it. Data residency on `*.ghe.com` is not mentioned separately |
| Enterprise Server | No. [Promised for "an upcoming release"](https://github.blog/changelog/2026-10-06-stacked-pull-requests-generally-available/). 3.23, released 15 December 2026, has no stack or asynchronous merge endpoint in its [OpenAPI description](https://github.com/github/rest-api-description/blob/71ca417c7b4469e6f3a3ab376751ba48e3dd1985/descriptions/ghes-3.23/ghes-3.23.json) |
| Across forks | No. [Every branch must be in one repository](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests) |

**Detecting support.** No documented capability field exists. The best available probe is `GET /repos/{owner}/{repo}/stacks?per_page=1`:

- **200, even with an empty list**: supported. Observed on repositories with no stacks.
- **404**: unavailable, missing or not visible. GitHub's CLI extension [reads 404 as "not enabled"](https://github.com/github/gh-stack/blob/80b6d6e910cc1b7eaa26b961d7721ade21084fed/internal/github/github.go#L518-L521), and its [REST page](https://github.github.com/gh-stack/reference/rest-api/) says the same. The main REST reference says only "Resource not found".

Do not probe with GraphQL introspection. The [Enterprise Server 3.23 schema](https://github.com/github/docs/tree/c31498743de93403add24bf4f5ffcfe7812433c4/src/graphql/data/ghes-3.23) already has `PullRequest.stack`, although the server has no REST endpoint to create or merge one.

### 2. Operations, permissions and limits

All are in the [stacks REST reference](https://docs.github.com/en/rest/pulls/stacks?apiVersion=2026-03-10), under both current API versions, including the `2022-11-28` that Shaman sends.

| Operation | Request | Fine-grained permission |
| --- | --- | --- |
| List, or find the stack holding a PR | `GET /repos/{o}/{r}/stacks`, `?pull_request=N` | Pull requests: read |
| Read | `GET …/stacks/{number}` | Pull requests: read |
| Create | `POST …/stacks` with `pull_requests`, bottom to top | Pull requests: write |
| Extend, at the top only | `POST …/stacks/{number}/add` with the new PRs only | Pull requests: write |
| Dissolve | `POST …/stacks/{number}/unstack` | Pull requests: write |
| Merge, and poll | [`PUT …/pulls/{n}/merge-async`, `GET …/merge-async/{uuid}`](https://docs.github.com/en/rest/pulls/pulls?apiVersion=2026-03-10#merge-a-pull-request-asynchronously) | Contents: write, for both |

- **Size.** Creating takes 2 to 100 PRs and adding takes 1 to 100, per the [request schema](https://github.com/github/rest-api-description/blob/71ca417c7b4469e6f3a3ab376751ba48e3dd1985/descriptions/api.github.com/api.github.com.2026-03-10.json). The [gh-stack FAQ](https://github.github.com/gh-stack/faq/) caps the whole stack at 100. **A stack cannot hold one PR**, so the first issue is an ordinary PR until a second exists.
- **Order of work.** Open each PR with its base set to the branch below, then stack it. A wrong chain gets 422. A stack being changed by another request gets 409 on add and unstack.
- **Dissolving.** Open, draft and closed PRs leave. [Merged and queued ones stay](https://docs.github.com/en/pull-requests/how-tos/create-pull-requests/managing-stacked-pull-requests#unstacking-from-the-github-website). It returns 204 when the stack is gone, 200 with the remainder, or 422 when every PR is locked in.
- **No insert, reorder or retarget endpoint.** Unstack and create again. Reported: [changing a stacked PR's base is refused](https://github.com/github/gh-stack/issues/455).
- **GraphQL has [no stack mutations](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests-apis-and-webhooks#graphql-api).** It reads [`stack` and `stackEntry`](https://docs.github.com/en/graphql/reference/pulls#object-pullrequeststack) and timeline events for joining and leaving. Auto-merge is the one stack-aware mutation (answer 6).
- **Classic token scopes** are not documented for these endpoints. Reported: `merge-async` accepted a GitHub App installation token, then [failed as unauthorised](https://github.com/github/gh-stack/issues/497).

### 3. Asynchronous merge

[Required for stacks](https://docs.github.com/en/rest/pulls/pulls?apiVersion=2026-03-10#merge-a-pull-request-asynchronously). The synchronous REST endpoint and the `mergePullRequest` mutation refuse them.

- **Part of a stack.** Merging PR *n* also merges every open PR below it. It always starts at the bottom, and a middle PR [cannot merge alone](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/merging-stacked-pull-requests).
- **Progress.** A 202 gives a `uuid`. Poll until the status is no longer `pending`:

  | Status | Meaning |
  | --- | --- |
  | `merged` | Done, with a commit SHA |
  | `enqueued` | In the merge queue. Final for this request, but **not merged**: watch the PR itself |
  | `failed` | Has a message only, with no machine-readable reason |

  Results last 24 hours after their last update. A 409 returns the `uuid` of a request already pending for that PR, whose options may differ from yours.
- **What is checked when.** Submitting checks only that the PR is open and not a draft. Rules run later, so an unmet rule arrives as `failed` while polling.
- **Head guard.** `sha` pins the head of the PR you name. No field pins the heads below it.
- **One method for all.** The request has a single `merge_method`, so PRs merged together share it (inferred from the schema). To mix methods, merge one PR at a time from the bottom. A merge queue ignores the field.
- **Commits.** Squash gives one commit per PR and rebase replays every commit. For merge commits, [the docs](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests#merge-methods) and the release announcement say one per PR. Reported in December: [one for the whole group](https://github.com/github/gh-stack/issues/654).
- **Failure partway.** GitHub contradicts itself:
  - The [API page](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests-apis-and-webhooks#merge-api) says atomic: all of it merges, or none.
  - [Troubleshooting](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-stacked-pull-requests#merging-stopped-partway-through-the-stack) says merging stops at the failed PR and those below stay landed.
  - Reported, by three users: [the trunk moved, the request said `failed`, and PRs stayed open](https://github.com/github/gh-stack/issues/626). All three used the merge commit method.

  So `failed` does not prove nothing landed. Re-read the trunk and every PR before retrying (inferred).

### 4. What happens to the PRs above

| Event | GitHub's side | Approvals and checks |
| --- | --- | --- |
| Lower PRs merge | The next PR is [retargeted to the trunk and rebased](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/merging-stacked-pull-requests#merging-from-the-bottom-up). Observed: [base changed 2 seconds after the merge, head force-pushed 9 seconds later](https://github.com/vercel/next.js/pull/103520) | The reference says [approvals survive a rebase](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests#rebasing) if the diff is unchanged, even with stale-review dismissal on. The announcement promises that only for the **Rebase stack** button. Heads are new, so expect checks to run again |
| Changes requested lower down | That PR and everything above it are blocked. PRs below it can still merge. A fix pushed there [breaks linear history](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests#linear-history), so all above need rebasing | Checks [run again](https://docs.github.com/en/pull-requests/how-tos/review-pull-requests/reviewing-stacked-pull-requests) on each PR above |
| The trunk moves ahead | Can also break linearity and require a rebase | As above |
| Conflict during a rebase | Documented only for the CLI, which [stops, and can abort and restore every branch](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-stacked-pull-requests#a-rebase-reports-a-conflict). A conflict in GitHub's own rebase is **undocumented** | Workflows [do not run](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#pull_request) on a conflicting PR |
| A PR is closed | Everything above it is blocked and [the stack stays as it was](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-stacked-pull-requests#you-closed-a-pull-request-in-the-middle-of-the-stack). To restructure, dissolve and recreate | Not documented |
| The trunk branch is deleted | The stack is [moved to a new base instead of closing its bottom PR](https://github.blog/changelog/2026-10-06-stacked-pull-requests-generally-available/), but [its branches are not rebased](https://docs.github.com/en/pull-requests/reference/stacked-prs-cli-commands#retargeted-stacks) | Not documented |
| A merged lower branch is deleted | The general rule [retargets PRs based on it](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/merging-a-pull-request) | Reported: when a merge queue landed only part of a stack, the PR above was [closed instead](https://github.com/github/gh-stack/issues/444), which was hard to recover |

- **"Require approval of the most recent push"** is not covered by the approval guarantee. Reported: a partial merge [invalidated that approval](https://github.com/github/gh-stack/issues/174). In August a GitHub collaborator there said keeping approvals after partial merges was being worked on.
- **Automatic retargeting can fail.** Reported when [the lower branch was force-pushed without rebasing those above](https://github.com/github/gh-stack/issues/581), and when [the queue merged only part of a stack](https://github.com/github/gh-stack/issues/601).
- **Reordering can lose a PR.** Reported: pushing a reordered stack before fixing its bases made GitHub [mark a PR merged when its work was not on the trunk](https://github.com/github/gh-stack/issues/675).
- **Rebasing has no documented API.** "Rebase stack" is a website button. The REST description and GraphQL schema contain no stack rebase. Updating a branch acts on one PR, and one report quotes REST `update-branch` [refusing a stacked PR](https://github.com/github/gh-stack/issues/519). Shaman must rebase locally and force-push with a lease, as [`gh stack` does](https://docs.github.com/en/pull-requests/reference/stacked-prs-cli-commands#gh-stack-sync).
- **Local worktrees are not updated by GitHub.** Each worktree above a partial merge is left on commits its remote branch no longer has (inferred from the remote force-push). After a squash merge, replay only a branch's own commits with `git rebase --onto`. `gh stack sync` [updates clean worktrees and blocks on dirty or busy ones](https://docs.github.com/en/pull-requests/reference/stacked-prs-cli-commands#worktree-support), a sound rule to copy.

### 5. Stacks on an integration branch

**Yes.** The trunk [can be any branch](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests#trunks-for-stacked-pull-requests), including a long-lived feature branch. Observed: [uv stacks on a release branch](https://github.com/astral-sh/uv/pull/23880).

- **Rules.** Reviews, required checks, CODEOWNERS, code scanning and deployments are [evaluated against the trunk](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests#branch-protections-and-required-checks), here the integration branch. Protection on `main` does not apply until the final PR.
- **Workflows** trigger as if each PR targeted the trunk. One filtered to `branches: [main]` therefore will not run for a stack on an integration branch (inferred).
- **Closing keywords** are [ignored on a PR that does not target the default branch](https://docs.github.com/en/issues/tracking-your-work-with-issues/using-issues/linking-a-pull-request-to-an-issue), so they do nothing on an integration branch.
- **On a stack whose trunk is the default branch**, that same page implies upper PRs' keywords are ignored too, and [one report](https://github.com/github/gh-stack/issues/665) agrees. Observed: they worked. [uv #23814](https://github.com/astral-sh/uv/pull/23814) sat second in a stack on `main`, still based on the branch below, and GitHub recorded it as closing its issue 2 seconds after merging. [gh-stack #477](https://github.com/github/gh-stack/pull/477) did the same. Shaman should check each issue and close it if GitHub did not.

### 6. Auto-merge and merge queues

**Auto-merge.** Enabling it on a stacked PR [covers that PR and all below it](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests#auto-merge), and the group waits until all are ready. By API, [`enablePullRequestAutoMerge`](https://docs.github.com/en/graphql/reference/pulls#input-object-enablepullrequestautomergeinput) covers the PRs below only with `includeStack: true`, [added on 13 November](https://docs.github.com/en/graphql/overview/changelog). Reported into December: [the mutation is refused for stacked PRs](https://github.com/github/gh-stack/issues/591). None of the attempts shown there passed `includeStack`, so whether it works everywhere is unverified.

**Merge queue.** Supported.

- Use `merge_action: default`, which queues only when the trunk needs it.
- If a PR is ejected, [every PR above it is ejected too](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests#merging-through-a-merge-queue).
- The queue may exceed its group size by 50 percent to keep a stack together. For a larger stack, the reference moves it whole to the next group, while [troubleshooting](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-stacked-pull-requests#a-pull-request-was-removed-from-the-merge-queue) splits it across groups. Do not assume a queued stack lands at once.
- Reported: [`dequeuePullRequest` cannot find a stacked PR's entry](https://github.com/github/gh-stack/issues/616) after its parent merges.

## What this means for the delivery plan

Checked against the [resolution on #1350](https://github.com/jake-tucker/shaman/issues/1350). Native-only, hidden where unavailable and off by default all hold.

| Resolution | Fact |
| --- | --- |
| An individual issue can override the merge method | **Conflicts for a group merge.** It holds only if differing PRs are merged in separate requests, from the bottom |
| Merging a PR straight to the target closes its issue immediately | **Not guaranteed for upper PRs.** It was observed to work, but the docs say otherwise |
| If B and C both need A, C waits for A to merge | Still valid, but narrower than GitHub. [One stack can branch off another](https://github.blog/changelog/2026-10-06-stacked-pull-requests-generally-available/), so C could start a second stack on A's branch once it has two PRs. Its rules would then come from A's branch, not the target |
| A PR closed without merging pauses its issue | In a stack it blocks every issue above as well |
| Shaman merges each PR into the integration branch once ready | Merging one PR merges everything below it, so all of those must have passed Shaman's reviews too |
| Merge when ready is opt-in | On a stacked PR, opting in covers every PR below it |

For [#1359](https://github.com/jake-tucker/shaman/issues/1359): each partial merge can rewrite every branch above it and restart its checks. Merging a ready run of PRs in one request does that once rather than once per PR.

## What Shaman is missing

| Area | Today | Needed |
| --- | --- | --- |
| Merge | [Calls the synchronous `/merge`](../../src/forge/pull_request_writes.rs#L705-L722), which refuses stacks | `merge-async`, polling, a saved `uuid`, and recovery after a restart |
| Merge answers | [Any 2xx counts as done](../../src/forge/pull_request_writes.rs#L751-L763), and [refusals read the top-level `message`](../../src/forge/pull_request_writes.rs#L172-L189) | Tell `pending`, `enqueued` and `merged` apart. Read `details.message`. Treat 409 as "already pending", not refused |
| Auto-merge | [Omits `includeStack`](../../src/forge/pull_request_writes.rs#L726-L747), and [reads `autoMergeRequest` without it](../../src/forge/pull_request_reading.rs#L373) | Pass it in both |
| Stack operations | None | Probe, list, create, add, unstack |
| Reading a PR | [No `stack` or `stackEntry`](../../src/forge/pull_requests.rs#L23-L27) | Stack number, position, size and trunk, asked of cloud hosts only |
| Which branch it merged into | Uses the PR's own base, in [Watch news](../../src/server/pull_request_watches.rs#L494-L498) and the [shipped check](../../src/server/pull_requests.rs#L228-L235) | Use the trunk. Observed: an upper PR merged with its group [keeps the lower branch as its base](https://github.com/vercel/next.js/pull/103675), so today it would not count as shipped |
| Watch fingerprint | [Leaves out the base and stack](../../src/forge/pr_watch/reads.rs#L670-L680) | Notice retargeting, joining and leaving. A retarget without a rebase moves no head |
| Watch scope | One PR each, [looked at every 2 minutes](../../src/forge/pr_watch.rs#L56-L63) | A stack-wide view of which lower PR blocks which. "Needs rebase" [comes only from `BEHIND`](../../src/forge/pr_watch/reads.rs#L275-L278), and how that reflects a non-linear stack is undocumented |
| Own merges | [Marks only the named PR](../../src/broker/tools/forge/writing.rs#L644-L653) as merged by the Agent, and [recognises `gh pr merge` but not `gh stack merge`](../../src/forge/pr_watch/closing.rs#L45-L66) | Mark every PR in the group |
| Changing the base | [Sends a plain PATCH](../../src/forge/pull_request_writes.rs#L493-L525) | Unstack first, then retarget and recreate |
| Pushing | [Never forces](../../src/source_control/git/actions.rs#L712-L728) | Cascading rebase, then an atomic `--force-with-lease` push, with worktrees locked meanwhile |

[ADR-0109](../adr/0109-speak-github-over-direct-http-store-pats-with-private-file-fallback-and-proxy-forge-media-separately.md) already fits: `is_github_cloud` can gate the probe, and polling suits a server GitHub cannot reach. [ADR-0111](../adr/0111-run-durable-pull-request-watches-outside-provider-actors-with-until-gated-monitoring.md) Watches are for news, not for polling a merge about once a second. [ADR-0112](../adr/0112-gate-broker-forge-and-issue-tools-dynamically-at-the-server-boundary-without-provider-approvals.md) guards the head of one PR, while a stack merge acts on several.

## Where GitHub's sources disagree

| Question | Sources | Which to trust |
| --- | --- | --- |
| Are rebased commits signed? | [Managing stacks](https://docs.github.com/en/pull-requests/how-tos/create-pull-requests/managing-stacked-pull-requests#rebasing-from-the-github-website) says no. The [reference](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests#rebasing) and [announcement](https://github.blog/changelog/2026-10-06-stacked-pull-requests-generally-available/) say yes | The announcement. After a partial merge it signs only if rules require it or an original commit was signed |
| Can rules be bypassed? | The [CLI page](https://docs.github.com/en/pull-requests/reference/stacked-prs-cli-commands#gh-stack-merge) says no. The [reference](https://docs.github.com/en/pull-requests/reference/stacked-pull-requests#merge-requirements) allows it for the bottom PR, and REST has `bypass_rules` | Moot: Shaman never bypasses, and it defaults to false |
| Is auto-merge supported? | The [gh-stack site](https://github.github.com/gh-stack/faq/) says no. GitHub Docs say yes | GitHub Docs. The gh-stack FAQ dates from July, before general availability |

## Still unknown

1. Whether `includeStack: true` enables auto-merge by API on every repository.
2. What GitHub leaves behind when its own rebase conflicts, and how an API client would learn of it.
3. Whether a failed group merge can leave part of the group landed.
4. What `mergeable`, `mergeStateStatus` and `reviewDecision` mean for an upper PR. Reported: [`REVIEW_REQUIRED` after an approved merge](https://github.com/github/gh-stack/issues/666).
5. Whether adding a PR to a stack starts trunk-filtered workflows. [`opened` fires before the PR joins](https://github.github.com/gh-stack/reference/webhooks/), and `stacked` is not among the [activity types Actions lists](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#pull_request). A first run might not start until the next push.
6. Whether two requests can merge different PRs of one stack at once. The 409 is documented per PR.
7. Which classic token scopes suffice, and whether `*.ghe.com` matches github.com.
8. Which Enterprise Server release will include stacks.

Items 1 to 5 need a throwaway repository, which this research was not allowed to use.

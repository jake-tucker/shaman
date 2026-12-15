# Share the lifecycle of pull request and workflow run watches

A release may start on a tag after its pull request has merged. A deployment may need approval hours later, after the agent's process has shut down. Both need the durable wake-up that ADR-0111 gives a pull request, even when there is no pull request to link.

Extend ADR-0111 with a shared lifecycle for server-run watches. Give each kind of watch a typed target and let it decide what to poll, what holds the session in Monitoring, what news warrants a wake, what the report says and when the watch ends. A pull request watch stays attached to its pull request link. A workflow run watch belongs directly to the session and follows one attempt.

## What the server owns

Share persistence, scheduling, deduplication within a session, restart recovery, interruption and delivery retries. Keep the shared lifecycle inside Shaman. A second polling service would have to reproduce all the ways a watch can outlive a turn, lose access or end while a report is pending. Requiring a pull request link instead would exclude scheduled and manually dispatched runs and tie a release to the lifetime of an unrelated link.

Only a top-level workspace session owns these watches. They survive server restarts and idle provider shutdowns. Use the serving server's Forge credentials and background rate budget, sharing reads across sessions (ADR-0109). Deliver news through the existing report and watch outcome path, steering an active turn or waking an idle agent into a continuation. Interrupting active work preserves server-run watches. Interrupting Monitoring stops them all, including quiet ones. They never prolong a Sidekick report.

## Which watch to choose

For a pull request's checks, comments and reviews, guide the agent to use `watch_pull_request` once, including after `create_pull_request`. Starting one watch per workflow would multiply wakes and miss review comments and checks from other services. Keep this guidance consistent in provider instructions, tool descriptions and replies. Creating a pull request leaves watching optional.

Use `watch_workflow_run` when the agent needs a particular run, even if it also appears on a watched pull request. Both watches may coexist. A pull request can keep receiving comments after its checks finish, so its watch may continue quietly. A completed attempt has no more news to give. Its watch ends.

## Following one attempt

- A run URL or ID selects a run directly. Return an already completed attempt's result immediately without registering a watch.
- A workflow and commit SHA can find a run that has already started. If several qualify, return the candidates for the caller to narrow down. If ambiguity arises while waiting, wake the agent with those candidates.
- A workflow and branch select the earliest matching run created after registration. Preserve that boundary across restarts so a run that started and finished between polls still qualifies. Either search can filter by triggering event.

Hold Monitoring while searching and through the selected attempt. Give the search 15 minutes by default, allow an override and wake the agent on expiry. Once a match is found, keep its identity across polls and restarts. The search deadline no longer applies.

Wake on newly failed jobs, a required deployment approval and completion with any conclusion. A timer alone needs no approval. Coalesce simultaneous changes into one report with the workflow, repository, branch, commit, run URL, attempt, conclusion and failed job names where available. Fetch logs only on request.

GitHub keeps the run ID across reruns. A successful rerun request tells the caller how to watch the next attempt so the previous result cannot satisfy it. Dispatch returns the run identity when GitHub supplies it. If GitHub accepts a dispatch without identifying the run, report that uncertainty. Picking the latest run could point to someone else's deployment. Neither write starts a watch automatically.

## Access and controls

Apply the existing Forge rules (ADRs 0112 and 0114). Reads and watches can reach accessible repositories outside the workspace. Dispatch and rerun are workspace-bound writes subject to the live write gates. Instructions must distinguish permission to monitor from permission to trigger or retry work. Deployment approvals stay with people. A peer needs `sessions:operate` and `forge:read` to start a watch, and `sessions:operate` alone to stop it. End polling when read access is revoked.

Expose workflow discovery, run listing and inspection, logs, dispatch, rerun, watch and unwatch through the Broker. Let `list_watches` and the clients show active server-run watches from session state without spending GitHub quota. Offer `/watches` to inspect, open or stop individual watches and accept a run URL through `/watch`, preserving the pull request controls. Give desktop, terminal and mobile users equivalent controls. Stopping a watch leaves the GitHub run alone.

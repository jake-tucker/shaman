# Vary the Broker's Tools by caller, and know a Sidekick by its Workspace

_Amended by ADR-0094 / ADR-0095: Subsessions and `begin_session` are removed, and the Broker's caller-dependent answer now spans four capability profiles (enforced live on `tools/list` and `tools/call` alongside per-profile startup instructions): (1) a Sidekick keeps its existing-Session orchestration, Settings, and Memory Tools and always receives cross-workspace and remote Subagent spawning (`list_remotes`, `origin` on `list_providers`/`list_workspaces`/`spawn_subagent`, and `directory` on `spawn_subagent`) regardless of Settings; (2) a local non-Sidekick Session — including a Sidekick's own local Subagents, preserving the rule below that they receive no Sidekick-only Tools — receives those cross-workspace and remote Subagent spawning capabilities when the default-on Server Setting `broker.crossWorkspaceSubagents` is enabled; (3) a local non-Sidekick Session when `broker.crossWorkspaceSubagents` is disabled receives only same-workspace ordinary Broker Tools; and (4) a peer-owned remote Subagent (and its local descendants) on a Serving Server never receives `list_remotes` or `origin` (preserving no-remote-of-remote), while receiving local `directory` on `spawn_subagent` according to the Serving Server's own `broker.crossWorkspaceSubagents` Setting. Explicit `spawn_subagent` `directory` values targeting any Sidekick Workspace subtree are refused by the target Server, while a Sidekick omitting `directory` locally continues to inherit its own Sidekick Workspace._

_Amended by ADR-0112: `BrokerProfile` also gates 24 Forge, CI, and Issue Tracker Tools live (`ttl_ms = 0`, zero subprocesses) by caller role (Workspace top-level Sessions, Subagents excluding link/watch Tools, and Sidekick read/list/link-only), enabled Forge Host presence, calling Workspace Forge remote presence, read-only `ApprovalPosture` blocking, and `broker.forgeWrites`._

The Tools that work across Shaman itself — listing and reading Sessions, prompting and interrupting them, changing Settings, keeping Memories — are served from the Broker's one endpoint, which answers a Sidekick's Session with more Tools than it answers any other. A Session is a Sidekick's because its Workspace is the Sidekick Workspace, a directory Shaman owns beside its data, and for no other reason: the Server derives it from what a Session already stores, so no flag is stamped at creation and nothing about the request that begins a Session changes. ADR 0034's per-Session token already tells the Broker who is calling; this decision makes the answer depend on it.

A brokered or native Subagent of a Sidekick is offered the ordinary Tools only, so work a Sidekick delegates cannot reach across Shaman on its own.

## Considered Options

- **A second endpoint for the Sidekick's Tools.** Rejected: each of the three Providers attaches the Broker through its own seam (a config file, a per-thread entry, a per-session server list) and lifts its Approvals by server name, and a second server would repeat all of it to carry a distinction the token already makes.
- **A typed flag set by `/sidekick`.** Rejected: it needs a new field on Session creation and storage to say what the Execution Directory already says, and it would make a Session begun in that directory any other way silently not a Sidekick.
- **Offer the Tools to any Session behind a Setting.** Rejected for now: every Agent working in a Repository would be able to prompt and interrupt the user's other work. Widening who is offered a Tool is a later change to the same caller-dependent answer.

## Consequences

- What a Provider lists for the `shaman` server is no longer one constant, so the instructions Shaman appends at Session start are per caller too.
- The directory is the identity: reaching the Sidekick Workspace through the Sidebar's path entry makes a Sidekick as surely as `/sidekick` does.

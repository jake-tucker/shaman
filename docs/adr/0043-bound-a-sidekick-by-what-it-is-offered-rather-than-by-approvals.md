# Bound a Sidekick by what it is offered rather than by Approvals

_Amended by ADR-0094 / ADR-0095: `begin_session` is removed, and the Sidekick Workspace exclusion is refined by a `stands_beneath` carve-out — a Sidekick may Move (ADR-0059), interrupt (`interrupt_session`), and answer Questionnaires (`answer_questionnaire`) on its own Subagents even when they work in its local Sidekick Workspace (without arming a `SidekickReport` inside its own tree), while top-level Sidekick Sessions and another Sidekick's Subagents remain refused, `settle_session`/`unsettle_session` and `send_prompt` refuse all Subagents everywhere, and every Server refuses any explicit `spawn_subagent` `directory` targeting a Sidekick Workspace subtree. Under this ADR's rule that a Sidekick cannot widen what ordinary Agents may do, `broker.crossWorkspaceSubagents` is `SidekickAccess::ReadOnly`, and a Sidekick's Subagents inherit the Sidekick's Approval Posture via ADR-0036 while Approvals remain user-only._

_Amended by ADR-0112: Forge, CI, and Issue Tracker Broker Tools remain auto-approved across all Providers and are bounded instead at the Server boundary — withholding external Forge/Issue writes and PR watches from Sidekick (read, list, and link/unlink only), keeping `broker.forgeWrites` `SidekickAccess::ReadOnly`, blocking external writes live under read-only `ApprovalPosture` or `broker.forgeWrites`, and containing Workspace Agent writes to the calling Session's own Workspace._

A Sidekick's Tools never ask an Approval, as no Broker Tool does, even though they prompt and interrupt other Sessions and change Settings. What keeps that safe is the set itself: a Sidekick is offered no Tool that deletes a Session, decides an Approval, changes an Approval Posture, or touches the Settings governing Serving or a Pairing, and no Tool acts on a Session of a Sidekick Workspace. The acts left out are the ones through which one Agent could widen what another is allowed, destroy work, or open the machine to another; with them gone, everything a Sidekick can do is something the user can see attributed in a Transcript and undo.

A Sidekick may answer a Questionnaire, because an Answer is input rather than consent, and its Answer is attributed as its Prompts are.

## Considered Options

- **Ask an Approval for each mutating Tool.** Rejected: Approvals are Provider-native (ADR 0026), so asking per Tool means three mechanisms — Claude's allow-list, Codex's per-server approval mode, Copilot's server-name check — each kept in step with the tool list, to gate acts the user summoned the Sidekick to perform.
- **Offer everything and rely on the Sidekick's own Approval Posture.** Rejected: a Sidekick deciding another Session's Approvals would make every posture on the Server only as strict as the Sidekick's.

## Consequences

- Adding delete, Approvals, or posture to a Sidekick later reopens this decision rather than extending a list.
- The exclusions are enforced where the Tools are served, and for a Remote's Sidekick Workspace by the Remote, not by instructions to the Agent.
- The bound is on Tools and stops at the file. An Agent able to write Shaman's Config Document reaches the Settings its Tools withhold at the next start, though no sooner: neither a running Server nor a change it makes adopts that edit (ADR-0067, which says what stands in the way and what remains).
- It stops at the shell too. An Agent able to run commands as the user can run `shaman serve invite` and `shaman relay`, which reach what its Tools withhold, by the same loopback token any process of that user can read (ADR-0068, which says what stands in the way and what remains).

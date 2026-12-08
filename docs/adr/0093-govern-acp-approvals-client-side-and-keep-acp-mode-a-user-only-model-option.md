# Govern ACP Approvals client-side and keep ACP `mode` a user-only Model Option

_Complements ADR-0026 for ACP Providers and extends ADR-0036's fixed cross-Provider table._

_Extended by ADR-0107: ACP `ModelOptionRole::Mode` is also withheld from any Peer whose Posture Ceiling is below `unrestricted`._

ACP v1 defines interactive `session/request_permission` callbacks (`allow_once`, `allow_always`, `reject_once`, `reject_always`) but defines no standard approval-posture concept: some agents use `mode` for permissions (`default` / `auto_edit` / `yolo`), while others use `mode` for agent personas (`code` / `plan` / `architect`). Shaman therefore governs ACP Approvals client-side through a uniform three-value posture while keeping ACP `mode` separate as a user-only Model Option:

- **`ApprovalPosture::Acp { provider_id, permissions }`.** Every ACP Provider takes `provider.<id>.permissions` in `shaman.jsonc` (`OutsideEdit::AtNextStart` per ADR-0067, `SidekickAccess::ReadOnly` per ADR-0043) with three camelCase values — `ask` (default, surfaces every `session/request_permission` as an Approval), `dontAsk` (auto-replies `reject_once`, never raising an Approval), and `allowAll` (auto-replies `allow_once`) — plus `#[serde(other)] Unknown`. Mid-Session changes apply immediately to subsequent requests and never decide an Approval already pending (ADR-0026). Errands on ACP Providers run locked to `dontAsk`.
- **ACP `mode` stays out of `ApprovalPosture` and becomes user-only `ModelOptionRole::Mode`.** Shaman never guesses whether an agent's `mode` values mean permissions or personas, so `mode` (from `configOptions` `category: "mode"` or legacy `modes`) is exposed as a session-scoped `ModelOption` with new additive `ModelOptionRole::Mode`. Because some agents' `mode` values can relax their own permissions (such as `yolo` or `auto`), `ModelOptionRole::Mode` is marked user-only (`is_the_users_alone() == true`, alongside `RoutingTier`): Agents, Sidekicks, brokered Subagent spawns, and Errands are never offered `Mode` and the Server strips it from any Agent-submitted `AgentSelection`.
- **Fail-closed `*_once` replies and Server-memory `AcceptForSession`.** Interactive `session/request_permission` handlers always select the first `allow_once` or `reject_once` option and **never** send `allow_always` or `reject_always` (preserving ADR-0026's rule against mutating an external Provider's persistent configuration), falling back to `{ outcome: "cancelled" }` when the required `*_once` option is absent. `AcceptForSession` sends `allow_once` and records a subject-scoped allow entry in Server Session memory (surviving ADR-0058 idle subprocess recycle within the current Server run, never persisted to SQLite or disk): executable/first token for `execute`, edits/moves separately from deletes for `FileChange`, reads separately from searches, host/domain for `fetch`, `(server, tool)` or tool name for named tools, and never blanket-allowing `switch_mode` or unnamed `other`. `DeclineAndInterrupt` replies `reject_once` and immediately sends `session/cancel`.

## Considered Options

- **Infer a per-agent `ApprovalPosture` from ACP `mode` values.** Rejected: `mode` values are arbitrary per-agent strings whose meaning varies between approval policy and persona/workflow, so Shaman cannot map them reliably or safely across 40+ Registry agents and arbitrary manual commands.
- **Forward `AcceptForSession` to ACP's `allow_always`.** Rejected: many agents omit `allow_always` (e.g., `agy acp` sends only `allow_once`/`reject_once`), and among those that offer it, `allow_always` can persist rules into the external agent's own config files, violating ADR-0026.
- **Let Agents and Sidekicks pass ACP `mode` when spawning Subagents or starting Sessions.** Rejected: passing `mode: "yolo"` or `mode: "auto"` on agents that couple mode to permissions would bypass ADR-0036 and ADR-0043's privilege boundaries.

## Consequences

- `ApprovalPosture` and `SessionApprovalPosture` drop `Copy` (keeping `Clone`) because `ApprovalPosture::Acp` carries a `ProviderId`.
- ADR-0036's fixed cross-Provider table adds an ACP column mapping `ask` -> Level 1, `dontAsk` -> Level 3, and `allowAll` -> Level 4, and receiving Level 1/2 -> `ask` (erring toward asking), Level 3 -> `dontAsk`, and Level 4 -> `allowAll`.
- On an agent that misuses `session/request_permission` for non-permission prompts (such as Registry `antigravity-acp`'s `ask_question` buttons), `allowAll` will auto-select the first `allow_once` option; the default `ask` posture surfaces the prompt normally.

# Expose Provider-native approval settings rather than a neutral posture

_ADR-0067 bears on this: a posture written to a Config Document by any other hand takes effect at the next start and no sooner, an Agent's own write among them._

_A Client may name these native values in plain words of Shaman's own (CONTEXT.md: Approval Posture). That is a name for a native value and not the neutral posture rejected here: nothing is mapped between Providers, and a Config Document and the Provider are still given the native value._

_ADR-0093 complements this for ACP Providers, whose protocol defines no standard approval posture: each ACP Provider uses a client-side `ask` / `dontAsk` / `allowAll` posture while keeping ACP `mode` separate as a user-only Model Option, and preserves this ADR's rule against persisting Provider-side rules by never sending `allow_always` or `reject_always`._

Shaman answered every Provider permission request itself, so no Approval ever reached the user. Approvals now cross the Provider seam as their own Activity, and the user governs which Tool uses ask through an Approval Posture made of each Provider's own values — Codex's approval policy and sandbox mode, Claude's permission mode, Copilot's ask-or-allow-all — declared as Server Settings in the Providers group and overridable per Session. A single Shaman-wide posture that Shaman would map onto each Provider was rejected because the mappings are lossy in both directions (Claude's accept-edits has no Codex twin, Codex's sandbox has no Claude twin) and because ADR 0004 already commits Shaman to the Providers' native harnesses, whose users know these values from the Providers' own CLIs. Loosening a Session's posture never decides an Approval already pending: the posture is what Shaman asks a Provider for, and whatever the Provider sends anyway is surfaced for the user to decide, since answering on the user's behalf is the behaviour this change removes.

## Consequences

Each Provider's Setting keys are user-facing config from the moment they ship, and a neutral posture, if one is ever wanted, must be layered on top of them as a convenience rather than replace them. Errands and Skill discovery keep their own locked postures and never raise an Approval. Persistent Provider-side rules (Copilot's approve-permanently, Codex's policy amendments, Claude's rule suggestions beyond the Session) are not offered as Decisions, because they would have Shaman write to the Provider's configuration on the user's behalf.

# Reach Remotes from a Sidekick's own Server, and never forward the Broker

_Amended by ADR-0094 / ADR-0095: remote reach through the local loopback Broker is widened from Sidekicks alone to any local Agent whenever `broker.crossWorkspaceSubagents` is enabled (and Sidekicks always) for spawning and managing remote brokered Subagents. The core invariants still hold — the Broker stays loopback-only (ADR-0034), never forwarded to Peers, and remote brokered Subagents on a Serving Server have `list_remotes` and `origin` withheld so work never hops across a second Pairing (no remote-of-remote). While a Sidekick's existing-Session Tools still act through the Remote's ordinary Session API as a Peer's Client does, remote brokered Subagents add dedicated owning-peer Pairing routes on the Serving Server (`POST /v1/brokered-subagents`, `delegations`, `brokered-reading`, `brokered-events`, `remote-parent-posture`, and owning-peer `DELETE` / `move`) that non-owning Peers cannot invoke._

_Amended by ADR-0105 and ADR-0106: `/v1/remotes/*` is enforced as `Administration` (`403`) with a deliberate `PROTOCOL_FLOOR` lift, and a Peer's Sidekick and remote brokered Subagents are gated by the Serving Server's per-Peer `agents:remote` Capability (AND-composed with `sessions:operate` on shared Sidekick-authored routes)._

_Amended by ADR-0112: Sidekick's 12 Forge, CI, and Issue Tracker read/list/link Tools also accept `origin` (and `origin: "everywhere"` on `list_issues`), proxied through additive `PeerRouteClass::Api` routes (`POST /v1/pull-requests/{read,list,ci-logs}` plus Issue and Link routes) using each Serving Server's own Forge credentials (ADR-0109), while `/broker` remains loopback-only and ordinary local Agents never receive `origin` on Forge/Issue Tools._

_Amended by ADR-0107: a Sidekick that has taken words of a Peer held below `unrestricted` does nothing on a Remote but spawn Subagents there and work with those._

A Sidekick works on a Remote's Sessions and Workspaces, but its Agent only ever speaks to its own machine's Broker: the Tools themselves understand Origin, and the local Server carries each act to the Remote over the Pairing exactly as it carries a Client's. The Broker stays loopback-only, as ADR 0034 left it, because its tokens name one machine's Provider Sessions and mean nothing on another.

So a Sidekick can do on a Remote precisely what a paired Peer's user already can and no more. The Serving side's existing refusal of administration to a Peer is what keeps a Remote's Settings out of reach, and Memories stay with the Server that holds them. What a Sidekick sends a Remote arrives attributed to a Sidekick on that Peer, and the Remote refuses such an act on its own Sidekick Workspace.

## Considered Options

- **Forward the Broker to Peers, so a Sidekick calls the Remote's own Tools.** Rejected: it would put an Agent on one machine in direct possession of another machine's Broker, including its Settings and Memory Tools, and would need a second notion of caller for a token that is not a local Session's.
- **Keep a Sidekick to its own Server.** Rejected: the user's work already ranges over Everywhere, and a Sidekick blind to Remotes could not answer for most of it.

## Consequences

- A Pairing now lets a Peer's Agent, not only its user, act on the Serving machine's Sessions. No gate was added; attribution in the Transcript is the visibility.
- Sidekick attribution on Prompts and Answers is part of what Servers say to each other, so it moves with the Pairing protocol version.

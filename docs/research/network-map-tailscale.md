# What a local observer can say about Tailscale

Desktop can optionally show **recent Tailscale peer status** beside a correlated Shaman leg. None of the status interfaces examined attributes a packet to a Shaman socket. Leave exact carriage unknown on all platforms. On iPhone omit local peer classification. This is a source review of Shaman at bcf7d686 and Tailscale v1.106.7, with synthetic examples only.

## Two independent observations

[Shaman's vocabulary](../../CONTEXT.md#L591-L601) and [connection details decision](../adr/0124-show-connection-details-on-demand.md) reserve direct and backup for Shaman's own live connection evidence. A direct Shaman connection can traverse DERP. A [Shaman packet relay association](../../crates/shaman-quic/src/packet.rs#L111-L130) has separate legs. Correlate only the local leg to its actual socket destination, possibly the Shaman relay itself. Never project this onto the far leg or count DERP availability as a validated backup.

1. Start with a live transport observation keyed to connection, path generation, protocol, local and remote addresses and time. Require the actual outer socket for encapsulation. If only a saved way, hostname, synthetic endpoint or wildcard binding is available, withhold any unsupported inference. Rejoin after migration. [Shaman distinguishes offers from observations](../adr/0124-show-connection-details-on-demand.md).
2. Normalize mapped IPv4 as [Shaman already does](../../crates/shaman-pairing/src/direct_address.rs#L18-L41). IPv4 100.64.0.0/10 is [shared with CGNAT](https://tailscale.com/docs/concepts/tailscale-ip-addresses). Even fd7a:115c:a1e0::/48 includes [service and translated addresses](https://github.com/tailscale/tailscale/blob/v1.106.7/net/tsaddr/tsaddr.go#L64-L119). Neither prefix, generic ULA nor a VPN interface name identifies a peer.
3. In one running [status snapshot](https://github.com/tailscale/tailscale/blob/v1.106.7/ipn/ipnstate/ipnstate.go#L25-L100), match the remote IP exactly and uniquely to [peer TailscaleIPs](https://github.com/tailscale/tailscale/blob/v1.106.7/ipn/ipnstate/ipnstate.go#L245-L320). CurAddr describes the underlay. A match alone warrants “Address matches a Tailscale peer”. Matching the local socket address to self and observing the socket using the corresponding tunnel strengthens attribution to “Likely via Tailscale”. A fresh route lookup predicts selection only. With conflicting evidence suppress attribution. [WhoIs](https://github.com/tailscale/tailscale/blob/v1.106.7/ipn/localapi/localapi.go#L557-L605) can return node and user identity for an address, with no carrier evidence. Skip it.
4. For [subnet routes](https://tailscale.com/docs/features/subnet-routers), compare the most specific matching PrimaryRoutes with actual local routing evidence. Advertised prefixes alone cannot settle overlapping LAN routes, acceptance or failover. Attribute status only to a corroborated router. Default source NAT can hide the origin from the receiving host. For [exit nodes](https://tailscale.com/docs/features/exit-nodes), distinguish offering from selection and check actual routing, including LAN exceptions and more specific routes. Even a confirmed exit hop says nothing about onward carriage. [Status fields](https://github.com/tailscale/tailscale/blob/v1.106.7/ipn/ipnstate/ipnstate.go#L260-L312) describe nodes and routes.

## Reading a fresh peer sample

Follow the [CLI display logic](https://github.com/tailscale/tailscale/blob/v1.106.7/cmd/tailscale/cli/status.go#L201-L226) for understood schemas. The [producer](https://github.com/tailscale/tailscale/blob/v1.106.7/wgengine/magicsock/endpoint.go#L2260-L2282) computes Active from recent outbound activity across the peer and asks where it would send now. Online, handshakes, counters and LastWrite cannot identify the application. Relay can be populated before any send.

| Synthetic observation | Safe reading |
| --- | --- |
| Live direct Shaman leg to matched 100.80.0.9, active, CurAddr set, Relay present | Tailscale peer reports direct |
| Matched fd7a:115c:a1e0::9, active, PeerRelay set, CurAddr empty | Tailscale peer reports peer relay |
| Same peer active, only Relay set in a known schema | Tailscale reports DERP for peer. [UDP may also carry copies](https://github.com/tailscale/tailscale/blob/v1.106.7/wgengine/magicsock/endpoint.go#L635-L651) |
| Idle with Relay, offline, contradictory direct and peer relay, missing fields or expired sample | No current classification |
| 10.0.0.9 matches a router prefix and local LAN | Unknown until the selected route is corroborated |

[Peer relays require 1.86+ on participating devices](https://tailscale.com/docs/features/peer-relay). iOS can use one but cannot serve as one. This minimum does not guarantee a JSON shape. [The CLI warns of changes](https://github.com/tailscale/tailscale/blob/v1.106.7/cmd/tailscale/cli/status.go#L35-L51). Validate daemon output independently of CLI availability. Never default a missing PeerRelay field to evidence for DERP.

## Local access and failure

Prefer an optional trusted installed [desktop CLI](https://tailscale.com/docs/reference/tailscale-cli). Plain [tailscale status --json](https://github.com/tailscale/tailscale/blob/v1.106.7/cmd/tailscale/cli/status.go#L96-L120) reads local status including idle peers. Direct [LocalAPI status](https://github.com/tailscale/tailscale/blob/v1.106.7/ipn/localapi/localapi.go#L845-L869) requires read permission and platform integration for the same evidence.

- Linux normally uses a [Unix socket](https://github.com/tailscale/tailscale/blob/v1.106.7/safesocket/safesocket.go#L61-L87). Respect custom sockets and namespace boundaries. [Userspace proxy mode](https://tailscale.com/docs/concepts/userspace-networking) can expose only a proxy endpoint to Shaman.
- Windows uses a [named pipe](https://github.com/tailscale/tailscale/blob/v1.106.7/safesocket/safesocket.go#L80-L117). Treat service or access failures as unavailable.
- [macOS](https://tailscale.com/docs/concepts/macos-variants) has App Store, standalone system extension and open-source daemon builds. CLI discovery can differ from shell PATH. Let the vendor client handle [sandbox port/token discovery and read-only access](https://github.com/tailscale/tailscale/blob/v1.106.7/safesocket/safesocket.go#L152-L174).
- [iOS has no CLI](https://tailscale.com/docs/reference/tailscale-cli). No supported cross-app peer status interface was established. Keep Shaman observations available independently.

Bound time and output, share one in-memory sample, display its age and invalidate on network, profile or path change and failed refresh. Hide enrichment when absent, signed out or unsupported. Explain explicit denial as unavailable to this user. Never elevate, ping, run netcheck or trigger recovery. Discard raw [peer inventory, keys, names, users, addresses and traffic metadata](https://github.com/tailscale/tailscale/blob/v1.106.7/ipn/ipnstate/ipnstate.go#L245-L320) after correlation. Keep derived labels local and out of logs and exports by default.

Open verification gaps include per-platform socket/interface attribution, packaged app access, older daemon fixtures and a freshness budget. Until verified, cap the claim at address correlation and timestamped peer status. No live network or account was tested.

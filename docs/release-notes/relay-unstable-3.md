# HTTP/3 through a WebSocket relay

Upgrade the relay first, then every server and phone in the same maintenance window.
Check `shaman-relay --version` for `Relay protocol unstable-3`. A restart interrupts
active joins. Until both sides match, even byte joins and relay login are unavailable.
Use an allowed direct connection where possible. Keep existing identities, pairings,
grants, logins, revocations, policy and configuration. No trust reset is needed.
See the [operator checklist](../relay/README.md#upgrading-from-unstable-2-to-unstable-3).

Shaman can now carry end-to-end QUIC datagrams through two WebSockets. A phone
following live work can keep a validated backup for a direct HTTP/3 connection.
TCP loss on a WebSocket can still stall the streams it carries. HTTP/2 byte joins
remain available on fresh connections. Interactive delivery stays separate and opt-in.

Only outbound HTTPS is needed to reach the relay. It advertises no UDP format, opens
no UDP listener and issues no UDP credentials. Public endpoints, including TLS
terminators, require normal web PKI verification, TLS 1.3 and X25519MLKEM768 alone.
Only loopback relay addresses may use HTTP. Forward the full fingerprint on every upgrade.

Connection logs now default to anonymous, including for existing configurations.
Review collectors before upgrading. Timing and volume can still correlate activity.
A standby association consumes the same capacity as an active join.

This exact-match change leaves pairing compatibility unchanged. The stable relay
freeze and physical release validation remain separate.

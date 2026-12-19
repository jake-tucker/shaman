# Forward QUIC packets and help peers open a direct path

_ADR-0123 defines when a phone keeps a backup and how Low Data Mode changes that choice._

A phone following live work loses its route to the laptop when it leaves home Wi-Fi. A relay can keep that conversation going if it can carry packets back to the same QUIC connection. It can also help the two machines reach each other directly. Neither job requires the relay to read their requests or decide who is a peer.

## Keep the conversation when a route changes

Extend ADR-0045 and supersede ADR-0076's WebSocket-only release plan. Add a packet join alongside the existing byte join. Each side opens and proves its own WebSocket to the relay. Keep both open for control and for carrying complete, opaque QUIC datagrams. Each leg can move independently to authenticated UDP. A TCP-only proxy works without changes. Losing a TCP segment can delay every stream on that leg, but even two WebSocket legs can carry the original connection.

The byte join stays available for HTTP/2, including for peers without packet support. Moving to it requires a fresh connection and subscription recovery under ADR-0121. Keep direct TCP ahead of relayed QUIC. A new connection always proves both identities afresh. Relay admission requires two current logins under one account. This permits enrolment over relayed HTTP/3 with the same separate Prepare and Commit connections as ADR-0118. Only Commit spends the token. Keep experimental delivery isolated.

A login can last for years. A relay association lasts for the packet join. A usable path also needs end-to-end validation. Count a standby association against the same limits as an active one. While a phone shows live work over direct QUIC, share one validated backup per connection across its windows when eligible. Release it on idle or backgrounding. Servers prepare a backup on demand. This limits the activity a relay can observe and the traffic needed to maintain idle paths.

A lost WebSocket leaves a short opportunity to recover the association. Require fresh relay proof, the same identity and account, a single-use recovery credential and independent validation of a changed address. An explicit cut takes effect immediately. Losing relay access leaves a permitted direct path usable. Removing a peer or turning off serving cuts the whole connection.

## Open a direct path only when permitted

Recommend one optional UDP port in relay setup. Require explicit configuration. Use an authenticated echo on that port to tell each machine its own observed address. This reuses the packet carrier's credentials and avoids a separate STUN service or an outer QUIC handshake solely for address discovery.

After enrolment, peers can exchange short-lived candidates and coordinate simultaneous probes inside the encrypted pairing. Use the same local UDP socket for reflection, probes and direct QUIC. Keep candidates in memory for one attempt on one network. An address or a successful probe alone proves no identity. Use QUIC path validation before moving a live stream.

While a desktop or terminal app is open, or a phone app is in the foreground, try to improve each eligible live relay connection as soon as it is healthy. Include connections already open when the app starts. Keep retrying direct paths with bounded backoff while online, even when browsing or idle. Share the work across windows and stop when the last app leaves. An idle server never dials a remote solely to try this. A byte join gets one bounded packet upgrade while remaining usable.

An open listener permits this even for a paused peer with an active connection. Closing it stops punching, withdraws direct candidates and cuts punched paths. The relay can still carry packets. Turning off LAN discovery only stops announcements. A successful punched path can outlive the relay that helped open it.

## Let either side retire a UDP format

Freezing one mandatory packet layout would make a flaw in that layout costly to fix. Freeze how each endpoint and the relay agree a format over their proven WebSocket. Only use a mutually enabled format on that leg. Either side can withdraw one, including during a join. Stop accepting its packets, invalidate its keys and use framed WebSocket whenever no safe format remains. The other leg can keep using UDP. A replacement can roll out without requiring both machines and the relay to upgrade together.

The first envelope uses one byte for format and type, eleven for an opaque routing identifier, four for a sequence number and sixteen for an authentication tag. Authenticate the header and encrypt the payload independently on each leg, with separate keys for each direction. Reject replays and rotate keys before sequence exhaustion or the cipher's usage limit. A fresh key is required before a counter resets.

A 1,200-byte inner datagram then takes 1,232 bytes of UDP payload, just fitting a [minimum IPv6 path with basic headers](https://www.rfc-editor.org/rfc/rfc9000.html#section-14). Verify that size in both directions on each leg. Use WebSocket on a leg that cannot carry it intact. This avoids fragmentation and reassembly at the relay.

## What the first release promises

Move the exact-match relay protocol to `unstable-3` in one coordinated change. Keep existing trust and stored logins. Route each opening WebSocket by the full fingerprint. Check it against Hello and require the connecting machine to prove its whole identity under ADRs 0090 and 0115. An opaque UDP routing hint reaches the account's shard. Only current authorisation on that shard permits forwarding.

Require implementation, interoperability fixtures and maintainer review before the first stable release under ADR-0047. Track [independent review of the UDP carrier](https://github.com/jake-tucker/shaman/issues/1165) separately. It may follow the freeze. The pairing wire remains additive after the Layer 1 cutover under ADRs 0078 and 0119.

See [Decide NAT traversal protocol, signaling, and Relay QUIC/UDP design](https://github.com/jake-tucker/shaman/issues/1071).

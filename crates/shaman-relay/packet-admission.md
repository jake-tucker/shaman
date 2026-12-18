# Packet admission on an account shard

The live listener shares the [control contract](../shaman-relay-protocol/unstable-3.md)
and identity proof between byte and packet requests.

## Socket ownership

Keep the listener's existing connection permit and greeting deadlines.
Pass the full routing header to `Challenge::issue`. Check the proof frame and signature size
before submitting cryptographic verification to the bounded worker pool.
The store selects the account by the proven identity.
Undecided admission or shutdown returns
`Unavailable`. Reserve `LoginNeeded` for a lost login. A join distinguishes
`UnknownServer`, `DifferentAccounts` and `NotWaiting`. This interface is for
already logged-in packet sockets. Login and byte requests stay separate.

A serving machine requests a wait. The phone only joins and never registers
a wait. The protocol contains no device attestation. The relay
knows a serving choice through an acknowledged wait, and a fresh accept
is required for each reach. After writing `PacketWaiting`, call
`Socket::acknowledged`. Read subsequent replies in order with `next`.
Drop the socket on a failed write, cancellation or explicit release.

The relay takes its standing lock before looking up both logins in a single
database transaction. Each account has its own waits, pending requests and
associations in memory. Socket loss and timers can intervene during a read,
so admission looks up ownership again under the in-memory lock before
committing. Nothing waits on the network under either lock.

A pending request owns one destination place and reserves the same account
place and log room as a byte join. Acceptance transfers the latter two
reservations intact to the association. They cover both legs even while
idle or recovering. The destination place ends with the request. The
anonymous completion record belongs to #1198.

Losing a wait cancels its outstanding requests. Explicitly stopping serving
also retires existing associations. Use `Socket::lost` only for unexpected
loss of an established leg. The shard reserves the place for 15 seconds by
default. `RelayConfig::with_packet_recovery_grace` sets that interval
independently of the pending join timeout. Replacement checks the deadline
again under lock. A login
cut removes affected state immediately, including queued replies. No
pairing or direct route belongs to this registry.

## Synthetic checks

Run from the workspace root.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo nextest run --locked --lib -E 'package(shaman-relay) & test(packet)'
cargo nextest run --locked --tests -E 'package(/^(shaman-relay|shaman-relay-protocol|shaman-relay-address)$/) | test(removing_an_account_at_a_relay_cuts_every_login_under_it_and_ends_no_pairing)'
cargo nextest run --locked --tests --no-fail-fast
```

The admission fixtures use generated identities, temporary local stores,
a scripted provider, a discarded log and virtual time for expiry. The
operator integration test checks that a permitted direct route survives
relay account removal on the live protocol. These checks do not exercise
packet forwarding, physical handoffs or deployment across processes.

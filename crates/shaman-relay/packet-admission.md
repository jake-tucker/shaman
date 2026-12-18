# Packet admission on an account shard

[Issue #1194](https://github.com/jake-tucker/shaman/issues/1194) stages the
relay side of the [control contract](../shaman-relay-protocol/unstable-3.md).
The relay compiles this path only for unit tests until #1200. Its listener
still speaks `unstable-2`.

## Socket ownership

Keep the listener's existing connection permit and greeting deadlines.
Pass the full routing header and the account selected by the directory to
`Relay::packet_challenge`. The proof uses the relay's bounded verifier.
The store has to confirm that the proven identity belongs to that exact
account. A stale directory entry costs a retry. This interface is for
already logged-in packet sockets. Login and byte requests stay separate.

A serving machine requests a wait. The phone adapter must always use
`Role::CallerOnly`. The protocol contains no device attestation. The relay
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
loss of an established leg. The shard retains its place for at most 15
seconds and checks the deadline again under lock on replacement. A login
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

### Local results on macOS

With the installed Xcode SDK selected, formatting and Clippy passed.
All 13 packet tests and all 293 tests in the broader relay selection
passed. The workspace run had 12,234 passes, 14 failures and 35 skips.

Rerunning the failures against the same build and an isolated source
snapshot of `5365e1a3d` reproduced ten failures on both builds. They cover
serving route counts, listener saturation, peer activity, two relay
offering cases, four session delegation cases and relay log redaction.
The log redaction failure concerns the existing endpoint dial warning.
No raw logs are included.

Four thin-client cases varied across runs. In a five-iteration comparison
of worktree choice and direct HTTP/3 recovery, the change passed 8/10 and
the baseline 10/10. With the two compatibility cases included, the change
passed 20/20 and the baseline 18/20. Recovery and withheld capabilities
also failed on the baseline. The worktree abort and unknown tree change
timeout were seen only on the changed build. Their cause remains open.

```sh
cargo nextest run --locked --test integration --stress-count 5 --no-fail-fast -E 'test(the_worktree_choice_names_the_main_worktree) | test(direct_http3_no_survivor_cut_fences_old_stream_and_recovers_session_snapshot) | test(a_tree_change_a_newer_server_sent) | test(a_newer_server_withholding_what_the_phone_may_do)'
```

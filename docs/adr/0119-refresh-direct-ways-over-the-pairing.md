# Refresh direct ways over the pairing

_ADR-0120 lets a peer check a fresh LAN discovery match while its saved direct ways remain suspended._

_ADR-0121 includes the optional QUIC port in the same cutover and allows recoverable subscriptions to move to a better connection._

A laptop that changes networks can still answer through a relay while its peers keep trying yesterday's addresses. Let the serving server tell every enrolled peer its current direct ways over the authenticated pairing. The trade-off is disclosure. Turning on the network listener lets even a paused peer or one paired through a relay alone learn the machine's eligible addresses, including VPN addresses, and the hostnames configured for all peers.

## What the listener offers

Amend ADR-0017's choice of individual addresses at invitation. Offer every eligible address the open listener covers and any configured hostnames. Exclude link-local addresses of both families. An interface index from one machine cannot name an interface on another. Keep host-only WSL independent (ADR-0103). A hostname gives a place to try. Only the pinned identity can authenticate it (ADR-0115).

An invite gives the first ways to try and stays as issued. Leaving addresses out of it limits what the holder sees before pairing. To keep them private from peers, turn off the network listener. An explicit address or hostname added for one invite stays with that remote alone. The suggested name never supplies a dial target.

Each update replaces the automatic ways. A successful empty scan withdraws them. A failed scan preserves the last good list. A closed listener suspends even the separately remembered manual ways. A peer needs a working path to learn a change. Losing the last one leaves the pairing intact.

## One coordinated change

At the Layer 1 cutover replace `OfferedRelays` with a required `PairingUpdate` carrying direct state alongside relays, the peer's grant and its pair-back status. Distinguish automatic and manual ways in the existing binary v2 envelope. Amend ADR-0066's pair-back limit so the same full offer fits ordinary and bound invites. Keep the bounds on redemption work and the single string for all delivery methods (ADR-0118).

An optional extension would let a peer silently miss withdrawals or reject a valid pair-back offer. While all installations can be updated together, require the new contract on both sides. Under ADR-0078 raise `PROTOCOL_FLOOR` to the new `PROTOCOL_VERSION` in the implementation change that ships it, with the regenerated schema and binary fixtures. Resume additive compatibility from there. Until then 147 remains the floor.

The identity proofs established at ADR-0117's cutover still hold. Keep identities, logins, pairings and grants. Name the side to update when the two cannot yet communicate. Updating restores compatibility without another ceremony. Treat unmarked addresses on disk as automatic until replaced by the first authoritative update. An old manually forwarded address may therefore need to be supplied again.

See [Decide Layer 1 dynamic direct addressing, hostname ways, and link-local cleanup](https://github.com/jake-tucker/shaman/issues/1068).

# Retire legacy trust at the pairing break

ADR-0078 ordinarily keeps a pairing through an update. Retaining it here would let a P-256 proof authorise the very identity meant to replace it. Make one deliberate exception. Raise PROTOCOL_VERSION and PROTOCOL_FLOOR together at the first complete change to ADR-0115 proofs, enrolment without an HTTP token, new Invites and retirement of the old ceremony. Record the actual number here with that change and its generated schema. The current predecessor is 146. No counter changes in this planning decision.

Resume additive compatibility in both directions from that floor. Include binary fixtures alongside the schema for what it cannot describe. ADR-0118's experimental exchange belongs to the held ceremony. It selects a suite by ALPN without negotiating a pairing counter. A construction change needs a distinct suite. Ordinary compatibility is checked at fresh enrolment.

Before the first stable Relay release under ADR-0047, deploy exact-match `unstable-2` first. Remove legacy logins and removal records even for absent machines, preserving accounts, identity-provider links, policy and configuration. Upgrade every Server and phone in the same release window. Require fresh logins and pairings in every desired direction.

Retire positively identified legacy state automatically, without using the old keys, including on the phone. Resume safely after interruption. Clear both directions of trust, grants, revocations, offers, Invites, codes, identity-bound WSL state, local logins and old consent before any replacement. Apply ordinary removal effects including loss of phone drafts and peer-owned subagent trees. Preserve ordinary sessions, historical authorship and ADR-0107 restrictions, settings, phone name, Relay addresses, configuration pins and Serving preferences. Delete old keys best effort. Creation waits for first use. Damage to a current identity is a recovery case under ADR-0116.

Explain the interruption and losses in release notes. Show the resulting state without a migration wizard, notice or device history. Name the side to update when a mismatch identifies it. A generic TLS failure cannot tell us that.

See the [implementation spec](https://github.com/jake-tucker/shaman/issues/1130).

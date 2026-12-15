# Rediscover paired servers on the LAN

_ADR-0121 decides how to race the advertised transports and keep a session open across a network change._

A phone and a laptop meet again on a different Wi-Fi network. The laptop's saved addresses no longer work and the two have no relay. The laptop cannot send its new addresses over the pairing until the phone can reach it. Let the phone recognise a local announcement and try the laptop there. Discovery serves existing pairings only. Invites and their delivery stay as in ADR-0118.

## Who can recognise an announcement

A relay operator, a former peer or anyone who saw an invite may know the server's fingerprint. Even with rotating names, they could test recorded announcements against a tag derived from that fingerprint alone. Instead, give each serving server one random 256-bit discovery secret. One tag keeps the announcement small and hides the number of peers. Anyone on the LAN can still see Shaman traffic, addresses and ports. An active observer can probe the listener.

Share the secret with every enrolled peer, including paused ones, in the successful Commit response and authenticated `PairingUpdate` snapshots. Keep it private on each device across restarts and listener shutdowns. On removal or withdrawal, stop using the old secret before advertising again and give the replacement only to remaining peers. Clear local discovery material with the pairing it belongs to and on identity replacement. A local removal the other machine never hears about cannot rotate its secret.

A peer that was offline during rotation needs another working way to catch up. So does an existing peer learning the secret for the first time. Keep the pairing even if none answers. Never fall back to matching by fingerprint alone.

## What a network sees

Advertise by default while the network listener is open and at least one peer is enrolled. Turning off `serving.discovery` stops advertising while leaving direct connections available. Browsing for paired remotes is independent of serving. On iOS, share one foreground browser across windows.

Use one `_shaman._tcp.local.` service per eligible interface. Give each interface independent rotating instance and target names. Change both on a network change, wake, listener restart, secret change and every 30 minutes. Publish only eligible addresses of that interface covered by the listener. Keep configured names, other interfaces' addresses and both link-local families out of announcements.

The service gives the actual TCP port. When QUIC is available, include its UDP port as a `q` TXT attribute, even if the numbers coincide. A phone can then try QUIC immediately without first opening TCP. A missing or unusable hint leaves TCP available. Transport racing and migration belong to the transport decision.

## What a match permits

Amend ADR-0119 in one respect. After a listener reports itself closed, a fresh match permits a bounded probe of that local candidate. Keep saved direct ways suspended until a current authenticated update confirms the listener is open. Otherwise two machines with only the LAN between them could never recover from switching the listener off and on.

Confine candidates to the network where they were found and keep them in memory. Require ADR-0115's fresh pinned mutual proof and a successful pairing response before promoting a path. A machine at yesterday's address may now belong to someone else. Across discovery, saved addresses and hostnames, a wrong identity rules out that attempt. Report the pairing revoked only when the pinned server gives an authenticated revocation.

See [Decide LAN discovery (mDNS / DNS-SD) architecture, privacy, and iOS integration](https://github.com/jake-tucker/shaman/issues/1069).

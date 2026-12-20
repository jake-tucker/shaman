# Keep a session usable across network changes on iOS

A phone can lose its route to a laptop while iOS still reports connectivity. It can also wake with a working connection and an out-of-date transcript. Preserve the live stream through a validated change of path. After suspension, refresh what the reader sees even if the connection survived.

## One recovery effort across windows

Keep the split in ADRs 0080 and 0089. Swift reports network and window changes. The device's Rust core owns sockets, path validation and one recovery effort per remote. A Wi-Fi change or the loss of a VPN matters even when connectivity stays up. Discard temporary addresses tied to the old network and ignore late results from superseded attempts. Keep the pairing and its saved ways.

Active viewing lasts while any foreground window shows a session from that remote. A reader can be halfway through a settled conversation without touching the screen. A listing alone calls for less frequent reconnection attempts and no standby. A healthy relay connection still seeks a direct path at the same cadence as during active viewing. Count the origin of the session on screen, which can differ from the window's outlook when reading a remote subagent (ADR-0095).

While actively viewing over direct QUIC, share one validated relay backup per connection when eligible under ADR-0122. Ordinary cellular service gets the same protection as Wi-Fi. The cost is traffic, battery and activity visible to the relay. Release standby when the last such window leaves. In Low Data Mode, also give up standby and speculative upgrades. Continue carrying live work and recovering from failure.

## Keep the view while the route changes

As soon as a path looks doubtful, check surviving paths and prepare alternatives together under ADR-0121. Losing Wi-Fi can take the backup with it. Move immediately on confirmed failure if another permitted path is ready. Keep streams on the same validated connection, including through a relay carrying QUIC packets over WebSocket. Follow the usual preference for direct QUIC, direct TCP, relayed QUIC and finally the HTTP/2 byte join. Allow one bounded late upgrade when TCP answers first, and while direct TCP carries foreground work with speculative upgrades permitted, retry direct QUIC in the background with exponential backoff (respecting UDP suppression and stopping when the last window leaves).

A replacement connection must pass fresh pinned mutual TLS and authenticated pairing health. Give each subscription one publisher at a time. Reopen it from a snapshot or a cursor its protocol accepts. A stalled session stream can need its own refresh while the rest of the connection works.

Apply a reduced grant or a revoked pairing immediately. Losing a relay login or local network permission rules out only the paths that need it. Continue on any permitted path. If recovery depends on the reader taking action, offer the remedy and suspend futile retries.

Keep each window's reading position and let the reader edit the draft. Show a brief reconnecting indication if recovery takes time. If every way stays out of reach, show the remote as unreachable. While the session is stale, freeze elapsed time, hide interventions and disable actions including Send and Stop. Restore them when current session state and the grant allow them. Never queue offline actions.

Let an in-flight request finish where it started. The transport never replays an uncertain action. The thin client can ask again to start the same session because the server recognises the original request. An uncertain prompt in an existing session needs an explicit retry. Keep its identity and delivery choice with the draft across launches so an unchanged retry cannot deliver a second copy. An edit starts a new prompt.

## Returning to the app

When the last window goes into the background, flush drafts, abandon pending relay logins and stop discovery, standby, retries and keepalives. Let primary connections survive if they can. Spend limited background time only on actions already under way. A transient system overlay leaves the app in the foreground.

On every return from the background, start discovery afresh when eligible, check permissions and revalidate connections while preparing alternatives. Even at the same address, discard old discovery and traversal candidates. Assume old mappings may have expired and reject expired relay credentials. Give visible sessions priority as the core reconciles pairings, grants and listings and refreshes visible subscriptions from authoritative snapshots. A health response alone cannot show what happened to a session while the app slept.

After process termination restore the usual navigation and drafts, including uncertain prompt identity. Keep transcripts and reading positions in memory only.

See [Decide iOS path migration, connection recovery and background behaviour](https://github.com/jake-tucker/shaman/issues/1158) for timing targets and the checks to carry into the phased spec.

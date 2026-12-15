# Show connection details on demand

A phone leaves Wi-Fi while its reader follows a session. A relay takes over, then the phone can reach the relay only over WebSocket. Both changes can preserve the same QUIC connection and its streams (ADRs 0121–0123). Announcing each change would interrupt the reader even when the work never stopped. Opening a status screen to find out what happened should not itself change which paths are in use.

## What each end knows

Keep successful handoffs quiet. In connection details, show the path carrying work, any validated backup and attempts in progress separately from the ways offered. A successful check can be stale. A relay login, an open association and a successful echo each fall short of an end-to-end check. Show the carrier on each relay leg only where known. A change of carrier on one leg can leave HTTP/3 running. Falling back to the HTTP/2 byte join requires a fresh connection.

Use the interruption targets of ADR-0123 across clients. Keep the last view and show “Reconnecting” after one second without progress, then “Unreachable” after three seconds without a usable connection. Act immediately on definitive failures. A stale session on a working connection reads “Refreshing session”. Keep actions that need current state unavailable from the moment it goes stale. Show access separately. A paused peer can still be connected.

Opening details reads local observations. Replace repeated checks of individual ways on the phone with an explicit “Check connectivity” action. Share the work across windows within existing limits. Keep automatic recovery independent. Keep a short, bounded history in memory and let the user copy a redacted account of it. A UDP timeout tells us no reply arrived in time. Blaming a firewall would be a guess.

## Predictable forwarding

Extend ADR-0121's automatic UDP binding with an optional fixed local port, `serving.udpPort`. A router forwarding to a fixed port cannot follow the operating system's choice of another. If the fixed port cannot open, explain the failure, keep TCP and offer no QUIC port. Leave automatic selection as the default. Refresh listener-following offers and LAN announcements on a port change. Explicit external ports stay as supplied. Warn when forwarding may need attention.

## What the relay can tell

A relay can count associations, observe traffic and report which carrier each leg uses. It cannot distinguish a quiet session from a validated backup by watching encrypted packets. Count both against capacity. Report observed load and failures per process or shard through a permission-restricted local status command. Keep live state out of the account database. Validate an actual deployment separately between two consenting, paired machines.

Recommend one UDP port for reflection and forwarding. Require both the bind and advertised endpoints together. Leaving both unset supports an HTTPS-only deployment. Fail startup if an explicitly configured UDP listener cannot open. Once running, report UDP degradation and keep WebSocket available. This distinction lets an operator catch a broken deployment without interrupting established sessions during a network failure.

## What the relay records

A phone can hold a backup while someone reads a settled session. The existing connection log would associate that activity with an account, two fingerprints, hostnames and addresses even if the session stayed direct. Before the first stable relay release, default to `connection_log = "anonymous"` for byte and packet joins alike. Keep one summary per completed join, including standby, with timing, byte counts, carrier changes and failure categories. Even these can correlate activity.

Operators who need attribution can select `"identified"` to retain the existing audit fields. Neither mode records reflected addresses, probe candidates, credentials or payloads. Preserve log backpressure and failure handling. A relay keeps no connection history in its database. Operators control retention of exported records.

See [Decide how clients and relay operators see connectivity, handoffs and fallback](https://github.com/jake-tucker/shaman/issues/1163) for the presentation, limits and deployment checks to carry into the phased spec.

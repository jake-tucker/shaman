# Carry pairings over HTTP/3 with automatic fallback

_ADR-0123 defines active viewing on a phone and when to refresh a session even if its connection survives. ADR-0124 allows a fixed UDP port and decides how clients show recovery._

A phone watching a session leaves home Wi-Fi. The laptop's private address disappears from reach even if the phone reports connectivity the whole time. Changing the phone's source address alone cannot restore that route. Let the phone keep the same authenticated connection over a second, validated path when it can, and recover the view over a fresh connection when it cannot.

## One connection can use more than one path

Use noq with negotiated multipath, `h3` and a maintained adaptation of `h3-quinn` on servers and thin clients. Quinn has a ready-made HTTP/3 adapter. Its single-path design would leave Shaman to switch between direct and relay routes underneath QUIC or reconnect on every such switch. [Research Quinn and noq for HTTP/3, signing isolation and live network handoffs](https://github.com/jake-tucker/shaman/issues/1160#issuecomment-7708958381) showed that the adapter compiled with four small source changes and a dependency change. Its runtime behaviour still needs testing. We accept the ongoing work of maintaining it so QUIC can validate and track each path itself.

Start with direct HTTP/3, then add traversal and end-to-end relay forwarding. Amend ADR-0076 to run QUIC end to end. The relay must deliver opaque packets to the same connection at the far end. Terminating QUIC at the relay and carrying HTTP/2 inside a single stream would still stall all requests together on packet loss. Keep direct TCP with HTTP/2 and the WebSocket join permanently, including for deployments with no UDP. ADR-0122 decides the relay wire and encapsulation. The first relay release remains on hold.

Prefer direct QUIC, direct TCP, relayed QUIC, then relayed HTTP/2 over WebSocket. A working connection can serve immediately while a better one is tried. Keep WSL's local preference. While a phone is showing live work over direct QUIC, keep a validated relay path ready where both ends support it and hold suitable logins. This costs traffic and reveals activity to the relay. Release the backup when idle or in the background. A backup on the same Wi-Fi can disappear too.

On a network change, validate surviving paths and prepare alternatives together. A validated move within the same connection keeps its streams. A new connection proves both identities afresh and needs a successful pairing response. Move recoverable subscriptions by their own snapshot or cursor rules, with one publisher at a time. Keep the last view while catching up. Let in-flight work finish where it started. Never replay an uncertain action, including Commit.

Disabling a way immediately cuts the paths that depend on it, even on a connection first opened another way. The connection can survive through an already permitted path. Removing a peer cuts all its connections. Turning off serving cuts every peer connection. A path never confers a grant.

## Offer both ports together

Include an optional QUIC port alongside the required TCP port in ADR-0119's coordinated cutover. Every reader at the new floor must be able to read both forms of a v2 invite before anyone starts advertising QUIC. Keep existing trust. Bind UDP on the actual TCP port when possible, otherwise try an available port. Offer only what opened. A forwarded TCP port says nothing about UDP forwarding, so require an explicit external UDP port there. Keep ADR-0120's single LAN service.

## Conditions for shipping

Neither stock stack started our TLS profile in [Prototype QUIC with Shaman’s post-quantum identities, cipher policy and shared handshake limits](https://github.com/jake-tucker/shaman/issues/1157#issuecomment-7707638670). In the modified builds, waiting for a signature blocked established traffic on the same endpoint. Keep the fixed QUIC Initial and Retry mechanisms separate from the negotiated suites in ADR-0115. Require completed TLS evidence from the connection itself. Signing must be able to suspend while acknowledgements, timeouts, cancellation and other connections progress under ADR-0116's shared limits.

Use fixes already available upstream when they meet these requirements. Do not open pull requests against upstream repositories as part of this work. If we need a patch or fork, we maintain it ourselves, including security updates and regression tests. Keep changes narrow and pin the revision we ship.

Both transports use the same HTTP application, live authorisation and stream cancellation rules. Prove them with real HTTP/3 streams on Windows, Linux, macOS and iOS. Measure the phone library and linked app before enabling QUIC generally.

See [Decide QUIC and HTTP/3 transport architecture, crypto integration, and dual-stack fallback](https://github.com/jake-tucker/shaman/issues/1070).

# Can Shaman start a cold QUIC connection?

**Neither stock adapter tested here can start Shaman's current profile.** Both also held up an established stream during a synchronous signing wait on the same endpoint in the modified build. Treat these as separate integration blockers for [Decide QUIC and HTTP/3 transport architecture, crypto integration, and dual-stack fallback](https://github.com/jake-tucker/shaman/issues/1070). This experiment chooses no stack, fallback delay or relay protocol.

[Replay eight recorded exchanges](replay.html) locally in a browser. [Stock startup traces](traces/stock.txt) and [lab traces](traces/lab.txt) include no keys or token values.

## Reproduce

From this throwaway branch, on the pinned Rust 1.99.1 toolchain with Python 3.9+ and Cargo registry access, run

```sh
cd crates/shaman-pairing/prototype-quic
python3 run.py > observation.txt
python3 summarize.py observation.txt
python3 run.py newer
```

The first command after changing directory runs the locked baseline, then builds copies under ignored `.lab` and runs every scenario. Expect **four caught panics** on stderr per stock build. The separate `newer` run repeats startup with updated Quinn only. For one comparison use e.g. `python3 run.py race separate`. [Runner and exact edits](run.py) · [manifest](Cargo.toml) · [driver](src/main.rs) · [endpoint probes](src/endpoint.rs). Summary triples are min / median / max. Trace indices 0–3 mean hardware 87, hardware 65, hybrid 65 + P-256 and software 87, client first. Times are microseconds since dial setup unless marked otherwise. UDP lines give direction from client or server, payload bytes, observation time and fate. TLS and padding lines give sender and bytes. Logs from concurrent tasks can interleave. Totals stop at the handshake marker, including observed ACKs and retransmissions but excluding later stream probes.

Measured on arm64 macOS 27.2.1, Tokio 1.54.1, four runtime workers, loopback IPv4, deterministic Shaman key fixtures and real software proofs. No physical secure hardware, iOS size, other OS, WAN, migration, NAT or relay measurements. No production changes. Both engines use `runtime-tokio` and `rustls-ring`, defaults off, with ring/std rustls 0.23.49 and the existing Shaman providers. Base 9305944ee has the same pairing, identity, TLS sources and dependency versions as 62b8c7b7e. The isolated lock adds noq and dependencies.

## Stock startup

| Engine | Protocol crate | UDP crate | Client / server result |
|---|---|---|---|
| Quinn 0.11.11 | 0.11.16 | 0.5.15 | Both panic at [377 / 526](https://docs.rs/quinn-proto/0.11.16/src/quinn_proto/crypto/rustls.rs.html#377) |
| Quinn 0.11.12 | 0.11.19 | 0.5.15 | Same on startup, no packet experiments |
| noq 1.7.0 | 1.7.0 | 1.7.0 | Both panic at [401 / 559](https://docs.rs/noq-proto/1.7.0/src/noq_proto/crypto/rustls.rs.html#401) |

Both wrappers accept ring's Initial suite separately. Actual QUIC v1 crypto session starts unwrap rustls errors. [ClientConfig::check_quic](https://docs.rs/rustls/0.23.49/rustls/client/struct.ClientConfig.html#method.check_quic) and [ServerConfig::quic_initial_suite](https://docs.rs/rustls/0.23.49/rustls/server/struct.ServerConfig.html#method.quic_initial_suite) consult the negotiated provider list again. The separate relay HTTPS provider fails the same config checks with placeholder roots and certificate resolver. No outer connection attempted.

Seek independent Initial selection in rustls and fallible validation in the adapters. Adding AES-128 to the TLS list would make it negotiable. The [lab edit](run.py) returns ring's Initial suite only on missing Initial lookup, leaving both TLS lists unchanged. This is an unsupported sizing and behavior experiment. Both adapters also use deprecated rustls `read_hs`. Require encryption-level-aware input when updating them.

## What succeeded in the lab

* Both stacks completed 16 ordered pairs × Prepare, Commit, connect and reconnect, **128 fresh connections**. Each pair had distinct exporters across attempts and matching exporters across endpoints. Each side used Shaman's verifier, a single unsigned leaf and full identity pin, including hybrid 0xFE45. Only X25519MLKEM768 and TLS 1.3 AES-256-GCM or ChaCha20-Poly1305 were enabled. Every observed negotiation used AES-256-GCM. No tickets, early keys, resumption or classical retries. [TLS policy](src/main.rs#L23) and [facts](run.py) are asserted.
* The stock peer chain and ALPN are insufficient to recreate [TCP's checked connection facts](../src/pq/tls.rs#L940). The lab checks the completed rustls state inside the adapter when retrieving the leaf, then parses it by role and checks the expected pin and token. A supported adapter must expose completion, TLS version, group, full handshake, suite and ALPN together with this connection's chain. Derive the typed facts there, with WSL false. Never promote from a shared verifier's last result.
* [Wrong pin, corrupt proof](traces/lab.txt#L6407) and [bad server Finished](traces/lab.txt#L6754) stopped before client signing or any client TLS flight after ClientHello. Bad client proof and withdrawn identity failed at the server even though the **client reported ready**. Require a successful authenticated pairing response before promotion. [Tombstone](traces/lab.txt#L6525) allowed proof, returned a model 401 and closed the connection.
* ALPN was `h3`. A raw bidirectional stream carried tokenless Shaman enrolment JSON and a model response. The token appeared only in the client leaf on two fresh connections. Only Commit changed an in-memory spent flag. This exercises the transport boundary, not HTTP/3 framing, atomic storage, live grant middleware or the interactive channel.

## Cold path

UDP payload capped at 1,200 bytes, no MTU probing or segmentation offload, initial RTT estimate 60 ms, a 10 ms hold per direction plus real scheduling. Each matrix run opened with two padded 1,200-byte datagrams. The server sent six full datagrams under the [3× rule](https://www.rfc-editor.org/rfc/rfc9000.html#section-8.1). A blocked send alone does not prove a delay. **123 of 128** sent a seventh server datagram before the client proof. Five [small server flights](traces/lab.txt#L2912) fit. The usual sequence took roughly two round trips to client readiness and another one-way flight to mutual completion, versus one round trip plus one leg when it fit.

| Server | TLS bytes emitted | Server UDP bytes observed | More than six datagrams before client proof |
|---|---:|---:|---:|
| Hardware 87 | 8,824–8,839 | 9,392–9,682 | 32/32 |
| Hardware 65 | 6,866–6,881 | 7,200–7,709 | 27/32 |
| Hybrid | 7,001–7,016 | 7,521–7,846 | 32/32 |
| Software 87 | 8,824–8,839 | 9,390–9,664 | 32/32 |

[Example](traces/lab.txt#L1423) · ClientHello 1,431 TLS bytes plus 850 bytes of QUIC padding and framing in two datagrams. A later 1,200-byte client datagram included 1,104 padding bytes. Client TLS totals ranged from 6,920 to 8,959 bytes, UDP 8,385 to 13,023. Median client-ready / server-accepted times were 55.6 / 68.7 ms for Quinn and 55.3 / 74.3 ms for noq. These single-host samples cannot set race timers.

Additional runs used a hybrid client and all four server fixtures per stack.

* [Larger hello](traces/lab.txt#L5429) added a [reserved QUIC transport parameter](https://www.rfc-editor.org/rfc/rfc9000.html#section-18.1) with 1,100 inert bytes in the lab adapter. Three full datagrams gave 10,800 bytes of credit. No stalls in eight runs. This trades an extra outbound packet and loss exposure for a shorter exchange. It is distinct from ordinary packet padding.
* [Retry](traces/lab.txt#L5712) validated the address first in eight runs and cost an exchange. [QUIC v1 Retry integrity](https://www.rfc-editor.org/rfc/rfc9001.html#section-5.8) itself uses fixed AES-128-GCM outside TLS negotiation. If the exception literally covers Initial alone, exclude Retry pending clarification.
* [Loss](traces/lab.txt#L6076) of server datagram three recovered in eight runs. [Dropping every UDP packet](traces/lab.txt#L6807) left fresh TCP mTLS with h2 ALPN and a response byte working on both, with a test-only 30 ms head start. No HTTP/2 request or proxy tested.
* A 1,200-byte inner Initial cannot fit unchanged plus any framing in a 1,200-byte outer UDP payload. Account for both legs' usable payload after outer protection and routing. Validate a larger path, provide bounded reassembly, or use fallback. Keep relay design open.

## Signing and admission

[Race](src/endpoint.rs#L245) · Two real contenders plus 62 held slots across all four arrival classes saturated one Shaman admission controller. Two excess arrivals shed. A fake clock left 80 ms after 9,920 ms of a 10 s carried opening budget and rejected expiry. The actual scheduler retained its 5 s cap, one gated hardware worker and 16 waiters. A local job reclaimed one inbound place, queued cancellations freed capacity, the cancelled QUIC slot released before native return, one late result was discarded and local work and TCP completed. All 64 slots returned. The same pinned identity still worked. No persistent trust store was opened.

**Established traffic still stalled.** With both Initials queued before accept, [Quinn and noq](traces/lab.txt#L6826) took 113 and 102 ms to deliver a byte on an existing stream, after a separate 100 ms watchdog cancelled the sign wait. [Separate endpoint controls](traces/lab.txt#L6866) delivered it in 0.4 and 0.8 ms before cancellation. Both share the same signer budget for the competing handshakes. A separate endpoint here is a diagnostic control.

Both [Quinn](https://docs.rs/quinn/0.11.11/src/quinn/endpoint.rs.html#419) and [noq](https://docs.rs/noq/1.7.0/src/noq/endpoint.rs.html#515) hold endpoint state through accept. The protocol code can feed buffered datagrams into rustls there. Moving accept to a blocking worker alone leaves the lock held. Require a bounded handoff that drives potentially signing TLS work outside shared endpoint locks and runtime I/O workers, with a per-attempt signing context and cancellation independent of that lock. Recheck queued and late Initials under load, including a current-thread runtime. Production [PairingAcceptor](../../../src/serving.rs#L3760) counts its own tasks today. Unify that count with QUIC before accepting arrivals, rather than allocating another 64.

# Local maintained dependency patches

This directory holds narrow, pinned local patches to upstream crates scoped exclusively to Shaman's isolated Phase 2 QUIC TLS boundary workspace (`crates/shaman-quic`) until direct HTTP/3 integration.

See [`docs/quic-dependency-patches.md`](../docs/quic-dependency-patches.md) for:

- Upstream crate sources, versions, and exact pinned commit SHAs
- Exact file-by-file rationale and narrow diffs
- Isolation, CI, and Rune pin rules
- Owner / maintainer and security-update procedure
- Regression test coverage
- Conditions for retiring each patch

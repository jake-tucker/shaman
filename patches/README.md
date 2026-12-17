# Local maintained dependency patches

This directory holds narrow, pinned local patches to upstream crates required by Shaman's isolated Phase 2 QUIC TLS boundary (`crates/shaman-quic`).

See [`docs/quic-dependency-patches.md`](../docs/quic-dependency-patches.md) for:

- Upstream crate sources, versions, and exact pinned commit SHAs
- Exact file-by-file rationale and narrow diffs
- Owner / maintainer and security-update procedure
- Regression test coverage
- Conditions for retiring each patch

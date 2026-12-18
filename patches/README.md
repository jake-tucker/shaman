# Local maintained dependency patches

This directory holds narrow, pinned local patches to upstream crates (`rustls`, `noq-proto`, `noq`) linked via root `Cargo.toml`'s `[patch.crates-io]` for Shaman's integrated direct HTTP/3 transport (`crates/shaman-quic`, `shaman`, and `shaman-thin-client`), while keeping `shaman-relay` free of QUIC/`h3` dependencies.

See [`docs/quic-dependency-patches.md`](../docs/quic-dependency-patches.md) for:

- Upstream crate sources, versions, and exact pinned commit SHAs
- Exact file-by-file rationale and narrow diffs
- Isolation, CI, and Rune pin rules
- Owner / maintainer and security-update procedure
- Regression test coverage
- Conditions for retiring each patch

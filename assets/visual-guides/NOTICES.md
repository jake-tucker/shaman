# Third-party notices and source provenance for visual guides

Shaman's built-in visual guide topics (`assets/visual-guides/topics/*.md`) are reviewed,
version-pinned snapshots embedded into the server binary at build time with zero runtime
fetching. Every snapshot is verified against its byte length and SHA-256 hash in
`assets/visual-guides/manifest.json`.

Per Shaman's guidance provenance policy (#1211 / #1236):
- Sources are evaluated in order: official skills, official LLM documentation, official library
  documentation, and verified public APIs from the exact bundled release packages.
- Community material is not included without individual review and clear redistribution rights.
- Worked examples are omitted from built-in guides.
- Each per-library guide topic is pinned to the exact package version and tarball SHA-256 in
  `assets/visual-libs/manifest.json` so library upgrades prompt a guide review.

## Retained library attribution and licence notices

### Chart.js 4.6.3 (MIT)
Copyright (c) 2014-2024 Chart.js Contributors
Full licence text retained in `assets/visual-libs/chart.js/LICENSE.md`.

### Motion 15.0.3 (MIT)
Copyright (c) 2024 Motion B.V.
Full licence text retained in `assets/visual-libs/motion/LICENSE.md`.

### D3 7.9.2 (ISC)
Copyright 2010-2026 Mike Bostock
Full licence text retained in `assets/visual-libs/d3/LICENSE`.

### Lucide 1.93.0 (ISC; Feather-derived icons MIT)
Copyright (c) 2026 Lucide Icons and Contributors
Feather-derived icons: Copyright (c) 2013-present Cole Bemis
Full licence text retained in `assets/visual-libs/lucide/LICENSE`.

### Three.js 0.187.0 (MIT)
Copyright (c) 2010-2026 three.js authors
Full licence text retained in `assets/visual-libs/three/LICENSE`.

### KaTeX 0.19.1 (MIT)
Copyright (c) 2013-2020 Khan Academy and other contributors
Full licence text retained in `assets/visual-libs/katex/LICENSE`.

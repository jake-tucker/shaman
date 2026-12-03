# Rate-limit-free GitHub Releases update manifests, Ed25519 signing, and release notes

Research for [#951](https://github.com/jake-tucker/shaman/issues/951), part of map
[#949](https://github.com/jake-tucker/shaman/issues/949) and blocking design ticket
[#952](https://github.com/jake-tucker/shaman/issues/952).

- **Primary sources inspected (2026-12-03):**
  - Live repository state & endpoints on `jake-tucker/shaman`:
    - `gh api repos/jake-tucker/shaman/immutable-releases` (`{"enabled": true, "enforced_by_owner": false}`).
    - Live HTTP response headers via `curl -sI` / `curl -sIL` against
      `https://github.com/jake-tucker/shaman/releases/latest`,
      `.../releases/latest/download/shaman-v0.5.2-aarch64-apple-darwin.tar.gz.sha256`,
      `.../releases/download/v0.5.2/shaman-v0.5.2-aarch64-apple-darwin.tar.gz.sha256`,
      `https://github.com/jake-tucker/shaman/releases.atom`, and
      `https://raw.githubusercontent.com/jake-tucker/shaman/main/Cargo.toml`.
    - Live release list & body sizes for the last 10 releases (`v0.3.9`–`v0.5.2`, `shaman-relay-v0.1.2`).
    - Repo files: `.github/workflows/{release,build,desktop,relay-release}.yml`,
      `scripts/{package-desktop.sh,install.sh,install.ps1}`, `cliff.toml`, `Cargo.toml`, `Cargo.lock`,
      `crates/shaman-relay-protocol/src/proof.rs`, `docs/adr/0050-*.md`, `docs/adr/0083-*.md`.
  - GitHub official documentation:
    - [Linking to releases](https://docs.github.com/en/repositories/releasing-projects-on-github/linking-to-releases)
    - [Managing releases in a repository](https://docs.github.com/en/repositories/releasing-projects-on-github/managing-releases-in-a-repository)
    - [Immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases) & [Preventing changes to your releases](https://docs.github.com/en/code-security/supply-chain-security/understanding-your-software-supply-chain/preventing-changes-to-your-releases)
    - [Rate limits for the REST API](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api) & [REST API endpoints for releases](https://docs.github.com/en/rest/releases/releases)
    - [Using artifact attestations to establish provenance for builds](https://docs.github.com/en/actions/how-tos/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds)
  - Cryptography & Rust crate primary sources:
    - `ring` `0.17.14` local registry source (`src/ec/curve25519/ed25519/verification.rs`) & [docs.rs/ring/0.17.14 `ED25519`](https://docs.rs/ring/0.17.14/ring/signature/static.ED25519.html)
    - `minisign` specification ([jedisct1.github.io/minisign](https://jedisct1.github.io/minisign/)) & `jedisct1/rust-minisign-verify` `0.3.0` (`Cargo.toml`, `src/lib.rs`, [docs.rs/minisign-verify/0.3.0](https://docs.rs/minisign-verify/0.3.0/minisign_verify/))
    - `ed25519-dalek` `3.0.0` (`dalek-cryptography/curve25519-dalek` `ed25519-dalek/Cargo.toml`, [docs.rs/ed25519-dalek/3.0.0](https://docs.rs/ed25519-dalek/3.0.0/ed25519_dalek/))
    - [OpenSSL 3.0 Ed25519 manual](https://docs.openssl.org/3.0/man7/Ed25519/)
  - Apple & desktop updater primary sources:
    - [Customizing the notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)
    - [TN3127: Inside Code Signing: Requirements](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements)
    - Local macOS `man stapler` (`STAPLER(1)`) and on-disk inspection of a stapled `.app` bundle (`/Applications/1Password.app/Contents/CodeResources`)
    - `security-framework` `3.7.0` local registry source (`Cargo.toml`, `src/os/macos/mod.rs`, `src/os/macos/code_signing.rs`) & [docs.rs/security-framework/3.7.0 `code_signing`](https://docs.rs/security-framework/3.7.0/security_framework/os/macos/code_signing/index.html)
    - [Sparkle Publishing Documentation](https://sparkle-project.org/documentation/publishing/), [Tauri v2 Updater Plugin](https://v2.tauri.app/plugin/updater/), [Electron `autoUpdater` (Squirrel.Mac)](https://www.electronjs.org/docs/latest/api/auto-updater)
  - Release notes generator:
    - [git-cliff CLI arguments & configuration](https://git-cliff.org/docs/usage/args)
- **Method.** Inspected live GitHub headers and repository settings, read crate source files directly from Cargo's registry cache and upstream GitHub repos, verified every documentation URL (`HTTP 200`), and measured actual Shaman release note payloads. No production code was modified.

---

## Surprises and blockers (heaviest first)

1. **`jake-tucker/shaman` has GitHub Immutable Releases enabled — a rolling `nightly` GitHub Release tag is impossible on this repo.**
   Querying `gh api repos/jake-tucker/shaman/immutable-releases` returns `{"enabled": true, "enforced_by_owner": false}`. Per GitHub's [Immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases) docs, once **any** release (including a pre-release) is published, its Git tag and assets are permanently locked, and even deleting the release permanently burns that tag name so it can never be reused in the repository. A rolling mutable `/releases/download/nightly/manifest.json` release therefore **cannot** be used on `jake-tucker/shaman`. Future nightly builds must use dated immutable pre-release tags (e.g., `nightly-20261204`) paired with an out-of-release pointer (e.g., an orphan branch via `raw.githubusercontent.com` or GitHub Pages), or live in a separate repository without immutability.

2. **Shaman already links both `ring 0.17.14` (with `ED25519`) and `security-framework 3.7.0` (with `code_signing`) — zero new crates are needed for Ed25519 verification OR in-process macOS Team ID checks.**
   - `Cargo.toml` already depends on `ring = "0.17.14"` in the root crate, `shaman-pairing`, `shaman-relay-protocol`, and `shaman-relay`, and `crates/shaman-relay-protocol/src/proof.rs` already verifies Ed25519 via `ring::signature::UnparsedPublicKey::new(&ED25519, ...)`.
   - `Cargo.toml` already depends on `security-framework = { version = "3.7.0", default-features = false }` on macOS, whose `os::macos::code_signing` module (`SecStaticCode`, `SecRequirement`, `Flags::STRICT_VALIDATE | Flags::CHECK_NESTED_CODE`) is unconditionally compiled (no extra feature needed).
   - Conversely, `ed25519-dalek` is now `3.0.0` (requiring `curve25519-dalek = 5.0.0` and `rand_core = 0.10`), while Shaman currently pins `curve25519-dalek = 4.1.3` (via `spake2 0.4.0`), so adding `ed25519-dalek 3.x` would pull a duplicate copy of `curve25519-dalek`.

3. **Real Shaman release notes hit 41 KB for a single release (`v0.5.0`) and ~95 KB across the last 9 releases.**
   Measured directly via `gh api repos/jake-tucker/shaman/releases`: `v0.5.2` is 1,880 B, `v0.5.1` is 14,102 B, `v0.5.0` is **41,448 B**, and the last 9 Shaman releases total **95,010 B**. Embedding a rolling multi-version changelog inline inside `manifest.json` would bloat every background update poll by ~50–100 KB; keeping `manifest.json` small (~2–3 KB) and pinning a separate `release-notes.json` by SHA-256 inside the signed manifest keeps polls tiny while still supporting rich offline multi-version notes for skipped upgrades (`v0.5.0` → `v0.5.3`).

4. **Apple's `stapler` writes the notarization ticket as a regular file at `Shaman.app/Contents/CodeResources` (not an xattr), and `scripts/package-desktop.sh` already staples `Shaman.app` before building the `.dmg`.**
   Verified via `STAPLER(1)` and on-disk inspection (`/Applications/1Password.app/Contents/CodeResources`). Archiving the already-stapled `Shaman.app` into a macOS update archive (`.zip` via `ditto -c -k --keepParent` or `.tar.gz` via `tar --no-xattrs -czf`) **after** `xcrun stapler staple "$app"` adds **zero** extra `notarytool` round-trips and preserves offline Gatekeeper verification.

5. **Draft-then-publish immutability means the manifest must be assembled and signed in a dedicated final job in `release.yml` *after* both `build` and `desktop`, while the release is still a draft.**
   Because `build.yml` and `desktop.yml` run per-target matrix jobs that skip already-uploaded targets on re-runs, no individual build job has the complete asset list. A final `manifest` job (with `needs: [prepare, build, desktop]` or callable independently via `workflow_dispatch`) can query the draft release's uploaded assets and `.sha256` files, delete any stale draft manifest from an earlier partial run, generate + sign + attest the fresh manifest, and attach it before the human clicks Publish.

---

## 1. Rate-limit-free GitHub Releases discovery (no REST API)

### Why the GitHub REST API is off-limits

Per GitHub's [Rate limits for the REST API](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api), unauthenticated requests to `api.github.com` are limited to **60 requests per hour per originating IP address** (returning `403` / `429` with `x-ratelimit-remaining: 0` when exhausted). Corporate NATs, VPNs, and CI runners routinely share one IP across dozens or hundreds of users, making `api.github.com/repos/.../releases/latest` unreliable for unauthenticated update checks. Shaman's existing `scripts/install.sh` and `scripts/install.ps1` already avoid the API for this reason.

### Verified GitHub Releases web/redirect URL mechanics

Per GitHub's [Linking to releases](https://docs.github.com/en/repositories/releasing-projects-on-github/linking-to-releases) documentation and live probes against `jake-tucker/shaman` on 2026-12-03:

| URL pattern | HTTP status | `Location` header | Caching headers observed |
| --- | --- | --- | --- |
| `HEAD https://github.com/<owner>/<repo>/releases/latest` | `302 Found` | `https://github.com/<owner>/<repo>/releases/tag/v0.5.2` | `cache-control: no-cache` (no `ETag`, no `x-ratelimit-*`) |
| `HEAD https://github.com/<owner>/<repo>/releases/latest/download/<asset>` | `302 Found` | `https://github.com/<owner>/<repo>/releases/download/v0.5.2/<asset>` | `cache-control: no-cache` |
| `GET https://github.com/<owner>/<repo>/releases/download/<tag>/<asset>` | `302 Found` → `200 OK` | Short-lived SAS URL on `release-assets.githubusercontent.com` (Azure Blob Storage, ~1 hr expiry `se=...` + 5-min JWT `exp=...`) | `302` has `cache-control: no-cache`; final `200` from Azure Blob has `etag: "0x8DF509074446606"`, `last-modified`, `x-ms-blob-content-md5` |

Key operational behaviors verified from these headers:

1. **Zero-body version check (cheapest poll pattern):**
   Sending `HEAD` (with redirects disabled) to `https://github.com/jake-tucker/shaman/releases/latest` returns a tiny `302` whose `Location` ends in `/releases/tag/<tag>`.
   - If `<tag>` matches the installed version (or is `<=` the installed semver), the check finishes in **one `HEAD` request** with zero manifest or blob downloads.
   - Only when `<tag>` is strictly newer does the updater fetch `https://github.com/<owner>/<repo>/releases/download/<tag>/manifest.json` (and its detached signature if separate).
   - **Important edge case — partial or non-Shaman `latest`:** `scripts/install.sh:342` and `scripts/install.ps1:115` validate `^v[0-9]+\.[0-9]+\.[0-9]+$` because `shaman-relay-vX.Y.Z` also releases in this repository. Although `relay-release.yml:153` passes `--latest=false` (REST `make_latest=false`) and reminds the publisher not to tick "Set as the latest release", a human mistake when publishing a relay release *could* temporarily move `/releases/latest` to `shaman-relay-vX.Y.Z`. Rejecting any tag not matching `^v\d+\.\d+\.\d+$` (and verifying `manifest.product == "shaman"` and `manifest.tag == resolved_tag`) fails closed without ever offering a relay binary as a Shaman update.
2. **Direct-to-manifest fetch (`/releases/latest/download/manifest.json`):**
   Following redirects on `/releases/latest/download/manifest.json` takes two `302` hops (`latest/download` → `download/<tag>` → `release-assets.githubusercontent.com`) and downloads `manifest.json` directly in one logical HTTP call.
   - **Caveat on conditional `ETag`:** Because GitHub's `302` redirect carries `cache-control: no-cache` and redirects to a signed, ephemeral Azure Blob URL with query parameters, sending `If-None-Match` to `github.com/releases/latest/download/manifest.json` does **not** trigger a `304` at GitHub's edge (HTTP clients generally strip or re-send headers across cross-origin redirects, and the target URL changes every ~5 minutes as the JWT rotates). Therefore, the `HEAD /releases/latest` → compare tag → fetch `/releases/download/<tag>/manifest.json` pattern is strictly better for polling than trying to use `ETag` on `/releases/latest/download/...`.
3. **Immutable tag URLs for downloads:**
   Once `<tag>` is known, all asset downloads use `https://github.com/<owner>/<repo>/releases/download/<tag>/<asset>` (never `/releases/latest/download/<asset>`), preventing a race where a new release publishes between fetching the manifest and downloading the archive.
4. **Range / resume support:**
   The final Azure Blob endpoint (`release-assets.githubusercontent.com`, `x-ms-blob-type: BlockBlob`) serves standard HTTP `Accept-Ranges: bytes` and `ETag` / `Last-Modified`, though signed SAS URLs expire (the JWT `exp` observed was 5 minutes after `nbf`), so resumed downloads after a long pause should re-request the `/releases/download/<tag>/<asset>` redirect to get a fresh signed URL before issuing `Range`.

### Coexistence with `shaman-relay` tags and pre-releases

Per GitHub's [Managing releases in a repository](https://docs.github.com/en/repositories/releasing-projects-on-github/managing-releases-in-a-repository) and [REST API releases](https://docs.github.com/en/rest/releases/releases) docs:
- **Drafts and pre-releases can never be marked `latest`.** Any release with `prerelease: true` is automatically excluded from `/releases/latest`.
- **Non-prerelease sibling products (`shaman-relay-vX.Y.Z`)** rely on `make_latest=false` (set in `relay-release.yml:153` via `--latest=false`) plus human discipline when clicking Publish in the GitHub UI.
- **Defense in depth:** Both the `HEAD /releases/latest` tag regex (`^v\d+\.\d+\.\d+$`) and the signed manifest's `product` + `track` + `tag` fields guard against a mis-published relay release ever being treated as a Shaman update.

---

## 2. Future nightly extensibility without breaking stable

Because **Immutable Releases are enabled on `jake-tucker/shaman`** (`gh api repos/jake-tucker/shaman/immutable-releases` → `"enabled": true`), the common pattern used by repos without immutability — a single rolling `nightly` GitHub Release tag whose assets are deleted and re-uploaded every night — **will fail on `jake-tucker/shaman`**:
- Publishing `nightly` as an immutable pre-release permanently locks its assets and tag.
- Deleting the `nightly` release permanently reserves the tag name `nightly` so it can never be created again in `jake-tucker/shaman` ([Immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases)).

### Viable rate-limit-free nightly discovery options (compatible with immutable releases)

| Option | Discovery endpoint | How nightly assets are hosted | Pros | Cons / caveats |
| --- | --- | --- | --- | --- |
| **A. Dated immutable pre-releases + signed pointer on orphan branch (or GitHub Pages)** | `GET https://raw.githubusercontent.com/jake-tucker/shaman/update-manifests/nightly.json` (or `.../tracks/nightly.json`) | Immutable GitHub pre-releases tagged e.g. `v0.5.3-nightly.20261204` (`--prerelease`, never touches `/releases/latest`) | 100% compatible with immutable releases; `raw.githubusercontent.com` is Fastly-backed with `etag` + `cache-control: max-age=300` (5-min CDN cache) and no 60/hr API limit; signed manifest proves authenticity even if the branch is rewritten; works identically for `stable.json` too if ever desired | Requires CI push permission to a dedicated orphan branch (e.g., `update-manifests`, kept out of `main`'s git history) or GitHub Pages; 5-minute Fastly cache delay |
| **B. Dated immutable pre-releases + `releases.atom` feed** | `GET https://github.com/jake-tucker/shaman/releases.atom` → first `<entry>` whose `<link>` matches `/releases/tag/v*-nightly.*` → fetch `/releases/download/<tag>/manifest.json` | Immutable GitHub pre-releases tagged `v0.5.3-nightly.20261204` | Zero extra branches or GitHub Pages; live probe verified `HTTP/2 200`, `content-type: application/atom+xml`, `etag: W/"..."`, `cache-control: max-age=0, private, must-revalidate`, no REST API rate limit | Atom feed returns only the ~10 most recent releases (verified live); a burst of stable or relay releases could push the latest nightly off the feed if nightly builds pause; requires minimal XML parsing |
| **C. Separate nightly repository (`jake-tucker/shaman-nightly`) without immutability** | `HEAD https://github.com/jake-tucker/shaman-nightly/releases/latest` (or `/releases/download/nightly/manifest.json`) | Dedicated repo with immutable releases left disabled (or dated pre-releases) | Keeps `jake-tucker/shaman`'s release list, tag namespace, and immutability policy completely uncluttered | Requires maintaining a second repository, cross-repo secrets/tokens, and separate attestation verification `--repo` |

**Recommendation for #952:** Design the updater client around a **track-scoped discovery abstraction** (avoiding the domain word `channel`, which already means Shaman's runtime/data-directory isolation in `CONTEXT.md`). Today, only the `stable` track is implemented using `HEAD /releases/latest` → `/releases/download/<tag>/manifest.json`. Option **A** (signed track pointer on an orphan branch or GitHub Pages pointing at dated immutable pre-release assets) is the cleanest future path for `nightly` on the same repo under immutable releases, because the exact same signed manifest format and verification pipeline works identically for both tracks.

### Keeping stable and future nightly manifests uniform

Include these fields in v1 of the manifest so stable and nightly share one parser and verifier:
- `schema_version`: integer (`1`), so clients fail gracefully on future breaking manifest revisions.
- `product`: `"shaman"` (rejects accidental relay manifests).
- `track`: `"stable"` (future `"nightly"`), checked against the track the client requested so an attacker cannot serve a nightly manifest to a stable user (cross-track confusion).
- `version`: semver string without leading `v` (e.g. `"0.5.3"`, future `"0.5.4-nightly.20261204"` — parses cleanly with `semver = "1.0.28"`, which is already in `Cargo.lock`).
- `tag`: exact Git tag (`"v0.5.3"`, future `"v0.5.4-nightly.20261204"`).
- `published_at`: RFC 3339 UTC timestamp (`"2026-12-04T15:00:00Z"`).
- `minimum_updater_version` (optional, default null): escape hatch if a future release changes packaging layout in a way older self-updaters cannot apply (instructs older updaters to fall back to manual install/script).

---

## 3. Ed25519 / minisign manifest signing and verification

### Crate comparison for Rust verification in Shaman

| Criterion | `ring::signature::ED25519` (already in `Cargo.toml`) | `minisign-verify` `0.3.0` | `ed25519-dalek` `3.0.0` (or `2.x`) |
| --- | --- | --- | --- |
| **New Cargo dependencies** | **0** (`ring = "0.17.14"` is already linked in root `shaman`, `shaman-pairing`, `shaman-relay-protocol`, `shaman-relay`, and `crates/shaman-relay-protocol/src/proof.rs` already uses `ED25519`) | **1 tiny crate, 0 transitive deps** (pure Rust, MIT, ~700 LOC, by Frank Denis / `jedisct1`) | **Multiple**; `3.0.0` pulls `curve25519-dalek 5.0` (duplicating Shaman's `4.1.3`), `ed25519 3`, `sha2 0.11`; `2.x` still adds `ed25519` + `signature` |
| **Verification semantics** | RFC 8032 Ed25519 (`verification.rs`: rejects non-canonical `s >= L` via `Scalar::from_bytes_checked`, checks exact encoded `R` bytes `[s]B - [h]A == R`) | Pure Rust Ed25519 over BLAKE2b-512 prehash (`ED`, default) or raw message (`Ed`), plus second signature over `trusted_comment` | `verify()` (RFC 8032) and `verify_strict()` (rejects small-order public keys & malleable encodings) |
| **Key ID & multi-key rotation** | Not built into raw Ed25519 — requires a small envelope (e.g., `manifest.json.sig` JSON or header carrying `key_id` + base64 sig) | **Built in:** every public key and `.minisig` carries an 8-byte `key_id`, so the verifier matches `key_id` across a pinned key list automatically | Not built in — requires custom envelope |
| **Signed metadata (trusted comment)** | Handled by signing the entire canonical `manifest.json` bytes (all metadata inside JSON is signed) | **Built in:** `trusted comment:` is cryptographically bound via a second Ed25519 signature (`signature \|\| trusted_comment`), readable via `Signature::trusted_comment()` | Handled by signing the full `manifest.json` bytes |
| **CI signing tool (`ubuntu-24.04`)** | `openssl pkeyutl -sign -inkey key.pem -rawin -in manifest.json -out manifest.json.sig` (OpenSSL 3.x is preinstalled on `ubuntu-24.04`) or a tiny Rust signing helper using `ring::signature::Ed25519KeyPair` | `minisign` CLI (`sudo apt-get install -y minisign` on Ubuntu 24.04 `noble`, or pinned release binary); proven in Tauri v2 updater | Requires a custom Rust binary or `openssl` (standard raw Ed25519) |
| **External CLI verifiability by users** | `openssl pkeyutl -verify -pubin -inkey pub.pem -rawin -in manifest.json -sigfile manifest.json.sig` | `minisign -Vm manifest.json -P <PUBKEY>` (single-line pubkey, zero PEM boilerplate) | `openssl pkeyutl -verify` (same raw Ed25519) |
| **Audit / maintenance posture** | Already audited & relied on for Shaman's TLS, pairing, and relay proofs | Small, widely deployed (Tauri updater, Zig, libsodium/minisign ecosystem), single author (`jedisct1`) | Widely audited RustCrypto standard |

**Trade-off summary for #952:**
- **If minimizing new dependencies and reusing Shaman's existing crypto stack wins:** Use **`ring::signature::ED25519`** with a tiny detached signature file (`manifest.json.sig`) or multi-signature JSON envelope carrying `{ "signatures": [{ "key_id": "...", "ed25519": "<base64>" }] }` signed over the exact raw bytes of `manifest.json`. Signing in CI uses either preinstalled OpenSSL 3 (`openssl pkeyutl -sign -rawin`) or a small workspace helper crate using `ring::signature::Ed25519KeyPair::from_pkcs8` (which also lets integration tests generate ephemeral test keys with the exact same code path!).
- **If standard tooling and human-friendly offline verification wins:** Use **`minisign-verify` `0.3.0`** (zero transitive dependencies) + `minisign` in CI. Minisign already standardizes key IDs, passphrase-encrypted secret keys, and single-line public keys (`RW...`), and Tauri v2 uses the exact same crate.
- Either choice is vastly preferable to adding `ed25519-dalek` (which duplicates `curve25519-dalek` or adds extra crates without providing an envelope format).

### Detached signature vs embedded signature

**Sign the exact raw bytes of `manifest.json` with a detached signature (`manifest.json.sig` or `manifest.json.minisig`)** — never embed the signature inside `manifest.json` itself.
- Avoids JSON canonicalization bugs (RFC 8785 / JCS whitespace, key ordering, float formatting, Unicode escaping).
- Lets the verifier check `verify(pubkey, raw_manifest_bytes, sig)` **before** passing untrusted bytes to `serde_json::from_slice`.
- Lets external tools (`minisign -Vm` or `openssl pkeyutl -verify`) verify the exact file as published on GitHub Releases.

### Key storage in GitHub Actions and key rotation

1. **Key storage in GitHub Actions:**
   - Store the private signing key in a GitHub Actions secret scoped to a dedicated **`release` GitHub Environment** (optionally with deployment branch rule `main` only and required reviewer protection if desired), never accessible to pull-request workflows (`build.yml` PR runs have no access to release secrets).
   - Keep the signing secret isolated to `release.yml`'s final `manifest` job — `build.yml` and `desktop.yml` do not need the manifest signing key at all (least privilege).
   - For `ring` / OpenSSL: store a base64-encoded PKCS#8 Ed25519 private key (e.g., `SHAMAN_RELEASE_SIGNING_KEY_PKCS8_B64`), or for `minisign`: store `SHAMAN_MINISIGN_SECRET_KEY` + `SHAMAN_MINISIGN_PASSWORD` (keeping the key encrypted at rest).
   - Back up the offline master copy of the signing key outside GitHub (e.g., password manager / hardware backup), mirroring `scripts/macos-signing-wizard.sh`.

2. **Key rotation & multi-key verification strategy:**
   - Compile a **slice of trusted keys** into the binary (`&[TrustedKey { id: "...", pubkey: [u8; 32] }]`), not a single hardcoded constant.
   - **Planned rotation (zero downtime):**
     1. Release `vN` embeds `[key_old, key_new]` while CI still signs with `key_old` (or signs with both if using a multi-signature envelope).
     2. Once users upgrade past `vN` (or immediately if dual-signing `manifest.json.sig` with both `key_old` and `key_new`), switch CI to sign with `key_new` (or keep dual-signing for an overlap window so older installs on `vN-1` can still verify `key_old` while newer installs verify `key_new`).
     3. In a later release, drop `key_old` from the trusted list.
   - **Emergency revocation (compromised key):** Cut a release signed by a pre-staged backup key (if one was embedded in prior binaries) or advise manual reinstall via `install.sh`/`install.ps1` + GitHub build provenance attestations (`gh attestation verify`).
   - Note: A multi-signature JSON envelope (`signatures: [{ key_id, sig }, ...]`) with `ring` allows **dual-signing during rotation** (simultaneously valid for both old binaries that only know `key_old` and new binaries that require `key_new`), whereas standard single-file `.minisig` carries one signature per file unless multiple `.minisig` entries are bundled.

### Downgrade, replay, and mix-and-match protection

Signing `manifest.json` proves the manifest came from Shaman's release key, **not** that it is the latest manifest (a MITM or compromised mirror/CDN could replay an older validly-signed manifest!). Defenses to require in #952:

1. **Monotonic version check:** Refuse any manifest whose `version` is `<=` the currently running build's semver (`CARGO_PKG_VERSION`) for normal updates. (If explicit version pinning / downgrade is ever added to a CLI command, it must be an explicit opt-in flag, never silent.)
2. **Tag & track binding:** Verify `manifest.product == "shaman"`, `manifest.track == requested_track`, and `manifest.tag == resolved_tag` (the tag discovered from `/releases/latest` or the track pointer). This blocks cross-track replay (serving a nightly manifest on stable) and cross-tag mix-and-match (attaching `v0.5.1`'s manifest under a `v0.5.2` URL).
3. **Full asset digest pinning:** Every target asset (`bare` archive, `desktop` archive, `release-notes.json`) is bound inside the signed manifest by exact `filename`, `sha256` (lowercase 64-char hex), and `size` (bytes). Clients verify both size and SHA-256 of the downloaded bytes **before** extraction.
4. **Freeze / staleness visibility:** Include `published_at` (RFC 3339). While not blocking installs of genuinely infrequent releases, logging/surfacing `published_at` prevents silent replay of ancient manifests when troubleshooting.
5. **No downgrade of platform trust:** Never accept a manifest with missing/empty target entry by falling back to an unsigned `.sha256` file.

### Fit with Shaman's draft-then-publish immutable release pipeline

Shaman's current release DAG (`.github/workflows/release.yml`):
```text
prepare (bumps Cargo.toml, pushes commit+tag, opens draft release with notes.md)
   └─▶ build (5 matrix targets → attests + uploads shaman-<tag>-<target>.{tar.gz,zip} + .sha256)
          └─▶ desktop (5 matrix targets → takes bare shaman, builds desktop, signs/notarizes macOS,
                       attests + uploads shaman-desktop-<tag>-<target>.{tar.gz,dmg,zip} + .sha256)
```
Both `build.yml` and `desktop.yml` check the draft release at job start and skip any target whose asset + `.sha256` are already uploaded, so failed jobs can be re-run safely before a human publishes the immutable release.

**Where manifest assembly & signing fits cleanly:**
Add a fourth job in `release.yml` — `manifest` (or `finalize`), `needs: [prepare, build, desktop]` (also callable manually via `workflow_dispatch` with `tag` in case a partial desktop failure was later re-run):
1. Checks that `<tag>` is still a **draft** (fails clearly if already published/immutable).
2. Lists all uploaded assets on the draft release via `gh api` (CI is authenticated with `GITHUB_TOKEN`, so no 60/hr limit).
3. Downloads each uploaded `.sha256` file (and reads asset `size` from the release API, or verifies against the uploaded archive) for every expected bare and desktop target.
   - **Important design choice for #952:** `release.yml:154-156` notes that a fault in Rune/desktop packaging currently holds back only desktop assets so bare `shaman` can still be published if desired. The `manifest` job should verify that all 5 bare targets are present; for desktop targets, either require all 5 by default (with an explicit opt-in input to allow publishing without desktop) or omit missing desktop targets explicitly so the desktop updater sees "no desktop asset for this target yet" rather than a broken URL.
4. Generates release notes from git history using `git-cliff` (see Section 4).
5. Writes `manifest.json` (and optional `release-notes.json` whose SHA-256 is embedded in `manifest.json`), signs `manifest.json` → `manifest.json.sig` (or `.minisig`), and self-verifies the signature in CI using the pinned public key!
6. Runs `actions/attest` on `manifest.json` (and `release-notes.json` if separate).
7. Deletes any pre-existing draft `manifest.json` / `manifest.json.sig` / `release-notes.json` from an earlier partial attempt, then uploads the fresh set to the draft release.
8. Human reviews the draft and clicks **Publish** → GitHub locks the tag, all binaries, `.sha256` files, and the signed manifest together as one immutable release (and automatically emits GitHub's own release attestation).

### macOS Developer ID codesign and Team ID verification

In addition to Ed25519 manifest verification + SHA-256 archive verification, macOS updates should verify the extracted binary/bundle's Apple Developer ID signature and Team ID **before** replacing the installed copy (defense in depth — even if the Ed25519 key were compromised, an attacker without the Apple Developer ID certificate cannot pass macOS signature verification, AND verifying the Team ID prevents silently breaking ADR-0050's login keychain trust!).

**Primary-source findings:**
- `.github/workflows/build.yml:357-360` already defines and enforces the exact designated requirement for bare `shaman`:
  ```text
  identifier "ai.shaman.cli" and anchor apple generic
    and certificate 1[field.1.2.840.113635.100.6.2.6]
    and certificate leaf[field.1.2.840.113635.100.6.1.13]
    and certificate leaf[subject.OU] = "<APPLE_TEAM_ID>"
  ```
  (OID `1.2.840.113635.100.6.2.6` = Developer ID CA; OID `1.2.840.113635.100.6.1.13` = Developer ID Application leaf; `subject.OU` = Team ID — per Apple [TN3127: Inside Code Signing: Requirements](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements)).
- For `Shaman.app`, the equivalent requirement uses `identifier "ai.shaman.desktop"` with the same Developer ID anchors and `subject.OU`, **plus** verifying nested `Shaman.app/Contents/Helpers/shaman` against the `ai.shaman.cli` requirement above (because `package-desktop.sh:383` signs the bundle without `--deep`, preserving the nested `shaman`'s `ai.shaman.cli` identity per ADR-0083).
- **In-process Rust verification with zero new crates:** Shaman's root `Cargo.toml:251` already depends on `security-framework = { version = "3.7.0", default-features = false }` on macOS. Inspecting `security-framework-3.7.0/src/os/macos/code_signing.rs` confirms it unconditionally exposes:
  - `SecStaticCode::from_path(&CFURL::from_path(path, false), Flags::NONE)`
  - `SecRequirement::from_str(requirement_string)`
  - `code.check_validity(Flags::STRICT_VALIDATE | Flags::CHECK_NESTED_CODE, &requirement)`
- This avoids spawning `/usr/bin/codesign` as a subprocess and calls Apple's `SecStaticCodeCheckValidity` directly. (Baking `SHAMAN_APPLE_TEAM_ID` via an optional build-time `option_env!()` set only in release workflows keeps local unsigned/ad-hoc dev builds testable without requiring a Developer ID certificate.)

---

## 4. Release notes without the GitHub API

### How Shaman currently generates release notes

- `cliff.toml` renders Conventional Commits grouped under `### Breaking Changes`, `### Features`, `### Fixes`, `### Performance` with commit links (`[shortsha](https://github.com/jake-tucker/shaman/commit/<sha>)`), skipping `ios` and `thin-client` scoped commits.
- `.github/workflows/release.yml:124-131` runs `git cliff --strip all "$previous..$TAG" > notes.md` and uses that as the GitHub Release body.
- Note that `git-cliff` also supports `--context` (JSON output of structured release/commit data) and iterating over multiple tag ranges (`git cliff --strip all <tagA>..<tagB>`), per [git-cliff CLI docs](https://git-cliff.org/docs/usage/args).

### Empirical payload sizes on `jake-tucker/shaman`

Measured via `gh api "repos/jake-tucker/shaman/releases?per_page=10"` on 2026-12-03:

| Release tag | Published | Notes body size (bytes) |
| --- | --- | --- |
| `v0.5.2` | 2026-12-03 | 1,880 B |
| `v0.5.1` | 2026-12-02 | 14,102 B |
| `v0.5.0` | 2026-11-30 | **41,448 B** |
| `v0.4.2` | 2026-11-23 | 424 B |
| `v0.4.1` | 2026-11-21 | 7,203 B |
| `v0.4.0` | 2026-11-12 | 582 B |
| `v0.3.11` | 2026-11-12 | 8,982 B |
| `v0.3.10` | 2026-11-10 | 2,323 B |
| `v0.3.9` | 2026-11-09 | 18,066 B |
| **Total (9 releases)** | — | **95,010 B (~93 KB uncompressed; ~25 KB gzipped)** |

### Handling skipped versions (e.g., `v0.5.0` → `v0.5.3`) without the GitHub API

| Strategy | How it works | Network cost per background check | Skipped-version UX (`v0.5.0` → `v0.5.3`) |
| --- | --- | --- | --- |
| **1. Separate `release-notes.json` pinned by SHA-256 in signed `manifest.json` (Recommended)** | `manifest.json` carries a small `notes_summary` / `release_url` plus `release_notes: { filename: "release-notes.json", sha256, size }`. `release-notes.json` holds an ordered array of the last *N* releases (e.g., last 15–20 stable releases: `{ version, tag, published_at, markdown }`), generated in the `manifest` CI job via `git-cliff` across the last *N* `v*` tag pairs. | **0 extra bytes** when up-to-date (`HEAD /releases/latest`), **~2 KB** for `manifest.json`, and `release-notes.json` is fetched **on demand** (and SHA-256 verified against the signed manifest) only when an update exists / is shown. | **Exact multi-version notes rendered in-app:** client filters entries where `installed < entry.version <= latest`, showing `v0.5.3`, `v0.5.2`, `v0.5.1` in order, plus a GitHub compare link `https://github.com/jake-tucker/shaman/compare/v0.5.0...v0.5.3` if the user is > *N* releases behind! |
| **2. Latest-release notes inline in `manifest.json` + compare URL** | `manifest.json` embeds only the latest release's `notes` string + `release_url` (`.../releases/tag/v0.5.3`); client constructs `.../compare/v0.5.0...v0.5.3` when skipping versions. | ~2–42 KB when an update is available (0 bytes when up-to-date via `HEAD`). | Shows only `v0.5.3`'s notes in-app; user must open a browser to see `v0.5.1` and `v0.5.2` changes. |
| **3. Rolling *N* releases inline in `manifest.json`** | Embed the last *N* releases directly inside `manifest.json`. | ~50–100 KB whenever `manifest.json` is fetched. | Same great in-app multi-version UX as Strategy 1, with 1 fewer HTTP request when an update is found, at the cost of a heavier manifest file. |

**Important subtle detail on GitHub release edits:** Per GitHub's immutable releases docs, a maintainer can edit the GitHub Release *body* after publishing, whereas `manifest.json` and `release-notes.json` assets are immutable once published. That is a feature for security (release notes shown inside the signed app are tamper-proof) and means `release_url` (`https://github.com/jake-tucker/shaman/releases/tag/<tag>`) serves as the live web fallback if a maintainer ever adds a post-release erratum.

**Zero-cost rendering note:** Shaman already compiles `pulldown-cmark` (`Cargo.toml:75`) and renders Markdown in both the TUI and desktop app, so `git-cliff`'s Markdown notes render natively with no HTML parsing. (By contrast, `releases.atom` wraps HTML-escaped markup and would require an HTML parser.)

---

## 5. macOS desktop update archive alongside `.dmg`

### How Apple notarization & stapling work on `.app` vs `.dmg` vs `.zip` / `.tar.gz`

Per Apple's [Customizing the notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow) and `STAPLER(1)`:
- `xcrun stapler staple` supports **only** `.app` bundles, UDIF `.dmg` disk images, and signed flat `.pkg` installers. **You cannot staple a ticket directly to a `.zip` or `.tar.gz` file.**
- When `xcrun stapler staple Shaman.app` runs, `stapler` writes the Apple-signed notarization ticket as a regular file at **`Shaman.app/Contents/CodeResources`** (verified on macOS against `/Applications/1Password.app/Contents/CodeResources`, distinct from `codesign`'s `Contents/_CodeSignature/CodeResources`).
- Stapling does **not** invalidate the bundle's code signature (`STAPLER(1)`).
- Looking at Shaman's existing `scripts/package-desktop.sh:394-402`:
  ```bash
  ditto -c -k --keepParent "$app" "$work/bundle.zip"
  notarize_macos "$work/bundle.zip" bundle "$notary_key" "$notary_key_id" "$notary_issuer"
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
  spctl --assess --type execute -vvv "$app"
  codesign --verify --deep --strict --verbose=2 "$app"
  verify_nested_shaman_untouched "$shaman_path" "$app/Contents/Helpers/shaman" "after stapling bundle"
  ```
  **`Shaman.app` is ALREADY signed, notarized, stapled, and validated before the `.dmg` is built!** Creating an update archive from `$app` immediately after line 402 produces an archive containing the **already-stapled** `Shaman.app` with **zero extra Apple notarization submissions**!

### Why shipping a macOS update archive alongside `.dmg` is standard practice

Every major macOS desktop updater ships a compressed archive (`.zip` or `.tar.gz`) for automated in-app updates while keeping `.dmg` for human web/drag-to-Applications installs:
- **Electron (`Squirrel.Mac`)** ([Electron `autoUpdater` docs](https://www.electronjs.org/docs/latest/api/auto-updater)): explicitly requires a `.zip` update archive on macOS (not `.dmg`) so the updater streams, extracts, and swaps `*.app` without mounting disk images.
- **Tauri v2 updater** ([Tauri v2 Updater docs](https://v2.tauri.app/plugin/updater/)): ships `<app>.app.tar.gz` specifically for in-app updates alongside the user-facing `.dmg`.
- **Sparkle 2** ([Sparkle Publishing docs](https://sparkle-project.org/documentation/publishing/)): supports `.dmg`, `.zip`, `.tar.*`, and `.aar`, recommending `.dmg` for human web downloads and `ditto -c -k --sequesterRsrc --keepParent` `.zip` or `tar --no-xattrs` `.tar.*` for fast, mount-free archive extraction.

**Why avoiding `.dmg` during self-update matters specifically for Shaman:**
- Mounting a `.dmg` via `hdiutil attach` spawns DiskArbitration / `diskimages-helper`, can transiently fail under load (notice `scripts/package-desktop.sh:418-425` already needs a 5-attempt retry loop around `hdiutil`!), can fail in restricted environments, and leaves orphaned mounted volumes on crash unless cleaned up.
- Extracting an archive directly into a sibling staging directory beside `Shaman.app` (e.g., `/Applications/.Shaman.app.staging.<pid>`) is faster, pure-filesystem, and has no mount lifecycle to leak.
- Keep `.dmg` on the GitHub Release for manual Finder installs (drag `Shaman.app` → `Applications`). Even `scripts/install.sh` could optionally switch to the archive or keep `.dmg` as preferred (ticket #957).

### `.zip` (`ditto`) vs `.tar.gz` (`tar`) for `Shaman.app`

Let's compare both formats specifically against Shaman's `Shaman.app` layout (`scripts/package-desktop.sh:361-368`) and `Cargo.toml` dependencies:

What is inside `Shaman.app` today:
```text
Shaman.app/
  Contents/
    Info.plist
    CodeResources                  # stapled notarization ticket (regular file)
    _CodeSignature/
      CodeResources                # codesign seal (regular file)
    MacOS/
      shaman-desktop               # executable (0755)
    Helpers/
      shaman                       # nested CLI executable (0755, signed as ai.shaman.cli)
    Resources/
      Assets.car
      AppIcon.icns
```
Notice `Shaman.app` currently contains **only regular files and directories** (no frameworks, no symlinks, no resource forks). However, future macOS bundles *could* include symlinks or extended attributes, so archive handling should still be sound:

| Criterion | `.zip` created with `ditto -c -k --keepParent` (or `--sequesterRsrc`) | `.tar.gz` created with `COPYFILE_DISABLE=1 tar --no-xattrs -czf` |
| --- | --- | --- |
| **Apple / Sparkle / Squirrel.Mac convention** | Apple's [official notarization docs](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow) and [Sparkle](https://sparkle-project.org/documentation/publishing/) explicitly recommend `ditto -c -k --keepParent`. | Used by [Tauri v2 updater](https://v2.tauri.app/plugin/updater/) and supported by Sparkle (`tar --no-xattrs`). |
| **Preserves stapled `Contents/CodeResources`?** | **Yes** (regular file). | **Yes** (regular file). |
| **Preserves symlinks, executable bits, and xattrs?** | **Yes** when extracted with `/usr/bin/ditto -x -k` (preserves symlinks, POSIX modes, resource forks, xattrs). **Caveat:** if extracted with Rust's `zip` crate (`zip = "9.8.1"`), `__MACOSX/` AppleDouble entries are NOT interpreted as xattrs and symlinks/permissions must be restored manually. | **Yes** for POSIX modes and symlinks when extracted with Rust's `tar` + `flate2` (already in `Cargo.toml`, with `tar = { default-features = false }` deliberately ignoring xattrs!) OR `/usr/bin/tar -xzf`. Stripping xattrs at pack time (`--no-xattrs`, `COPYFILE_DISABLE=1`) avoids `._*` AppleDouble clutter (confirmed by Sparkle docs: safe as long as code signatures don't depend on xattrs, which `Shaman.app` does not). |
| **In-process Rust extraction vs macOS tool** | Best extracted via `/usr/bin/ditto -x -k <zip> <staging_dir>` on macOS (which Shaman's `install.sh:418` already relies on, and which correctly handles any future macOS bundle metadata/symlinks). | Extracts cleanly in-process via `flate2` + `tar` (already in `Cargo.toml`) **or** `/usr/bin/tar -xzf`, matching Shaman's Linux/macOS bare `.tar.gz` path. |
| **Consistency across platforms** | Matches Windows (`shaman-desktop-<tag>-<target>.zip`) and Finder double-click ergonomics. | Matches Linux (`shaman-desktop-<tag>-<target>.tar.gz`) and bare macOS (`shaman-<tag>-aarch64-apple-darwin.tar.gz`). |
| **Quarantine (`com.apple.quarantine`) note** | Programmatic HTTP download via `reqwest` does **not** set `com.apple.quarantine` (only browsers / Finder / Mail do), and extracting with either `ditto` or `tar` on an unquarantined archive does not add quarantine. Even if quarantined, the stapled `Contents/CodeResources` ticket passes Gatekeeper offline. | Same. |

**Recommendation for #952:** Either `shaman-desktop-<tag>-aarch64-apple-darwin.tar.gz` (packed with `COPYFILE_DISABLE=1 tar --no-xattrs -czf`, extracted in-process with Shaman's existing `flate2` + `tar` crates — zero subprocesses, uniform with Linux desktop and bare macOS) **or** `shaman-desktop-<tag>-aarch64-apple-darwin.zip` (packed with `ditto -c -k --keepParent` and extracted with `/usr/bin/ditto -x -k`, future-proof if `Shaman.app` ever ships macOS frameworks/resource forks). In **both** cases:
1. Build it in `scripts/package-desktop.sh` **after** `xcrun stapler staple "$app"` and **before** `ln -s /Applications "$dmg_stage/Applications"` so it contains only `Shaman.app` (no `/Applications` symlink, preventing Sparkle/App Translocation issues) with the stapled ticket intact.
2. Verify in CI after packing that extracting the archive into a scratch directory passes `codesign --verify --deep --strict`, `xcrun stapler validate`, `spctl --assess --type execute`, and byte-for-byte `cmp` on `Contents/Helpers/shaman`.

### Interaction with `actions/attest` in `desktop.yml`

Per GitHub's [Using artifact attestations](https://docs.github.com/en/actions/how-tos/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds) docs and `.github/workflows/desktop.yml:492-500`, `actions/attest` (`v4.2.2`) accepts a multi-line list of files in `subject-path` and attests every subject's SHA-256 digest under the same workflow run OIDC provenance:
```yaml
- name: Attest the build provenance
  if: steps.existing.outputs.skip != 'true'
  uses: actions/attest@1e69f48acb82d1966a394da916b4c1698aa569d6 # v4.2.2
  with:
    subject-path: |
      dist/${{ steps.asset.outputs.desktop_file }}
      dist/${{ steps.asset.outputs.desktop_update_file }}
      dist/attest/shaman-desktop${{ matrix.exe }}
```
(With `desktop_update_file` set only on macOS, or via a glob/conditional list so Linux/Windows keep their existing two subjects.)
Additionally, `desktop.yml`'s `existing` check (lines 290–323) should treat the macOS desktop target as already attached only when all four files (`.dmg`, `.dmg.sha256`, update archive, update archive `.sha256`) are in state `uploaded`, preserving idempotent re-runs.

---

## 6. Concrete recommendations for #952

1. **Discovery (stable now, nightly-ready):**
   - Stable poll: `HEAD https://github.com/jake-tucker/shaman/releases/latest` (no redirects) → parse `<tag>`, validate `^v\d+\.\d+\.\d+$`. If `<=` current version, stop (1 tiny request, 0 API quota).
   - If newer: `GET .../releases/download/<tag>/manifest.json` + detached signature.
   - Reserve `track: "stable"` (not `channel`) in the manifest schema so future `nightly` builds can use dated immutable pre-releases (`vX.Y.Z-nightly.YYYYMMDD`) + a signed pointer on an orphan branch (`raw.githubusercontent.com`), respecting the repo's enabled Immutable Releases policy.
2. **Signing & verification:**
   - Strongly consider **`ring::signature::ED25519`** (zero new crates; supports multi-signature JSON envelope for zero-downtime key rotation; same library can power a small CI signing helper & test fixtures) vs **`minisign-verify` `0.3.0`** (zero transitive deps; standard `minisign` CLI in Ubuntu 24.04 apt and user-facing `minisign -Vm`). Avoid `ed25519-dalek` (unnecessary dependency duplication).
   - Pin a slice of `(key_id, pubkey)` tuples in the binary; verify detached signature over raw `manifest.json` bytes **before** JSON parsing; enforce `product == "shaman"`, `track == requested_track`, `tag == resolved_tag`, monotonic semver, and exact `sha256` + `size` on every downloaded artifact.
   - On macOS release builds, also verify the extracted binary/bundle's Developer ID signature and `APPLE_TEAM_ID` in-process via Shaman's already-linked `security-framework 3.7.0` (`SecStaticCode::check_validity`).
3. **CI pipeline:**
   - Add a `manifest` job to `release.yml` (`needs: [prepare, build, desktop]`) that runs while the release is still a **draft**, assembles `manifest.json` (+ `release-notes.json`) from the draft's uploaded `.sha256` digests and git history, signs using a secret scoped to a `release` GitHub Environment, self-verifies, attests via `actions/attest`, and attaches (replacing any stale draft manifest on re-run).
4. **Release notes:**
   - Ship a separate `release-notes.json` (last ~15–20 stable releases rendered by `git-cliff`), pinned by SHA-256 + size inside the signed `manifest.json`, plus a `release_url` and client-constructed GitHub `compare/<from>...<to>` fallback link. Keeps manifest polls ~2 KB while giving rich offline skipped-version notes.
5. **macOS desktop packaging:**
   - Emit an update archive of the already-stapled `Shaman.app` (`.tar.gz` via `COPYFILE_DISABLE=1 tar --no-xattrs -czf` or `.zip` via `ditto -c -k --keepParent`) in `scripts/package-desktop.sh` right after `xcrun stapler staple "$app"`, attest it alongside `.dmg` in `desktop.yml`, and verify extracted signature + stapled ticket in CI.

---

## Unverified / follow-up items

- **`security-framework` `SecStaticCodeCheckValidity` behavior on ad-hoc / unsigned local builds:** Verified API availability in `security-framework 3.7.0` source, not yet executed in a unit test against a `package-desktop.sh --dev-bundle` bundle. Implementation should gate Team ID enforcement on release builds (where `SHAMAN_APPLE_TEAM_ID` is compiled in).
- **Exact GitHub Actions `release` environment setup:** Creating the Ed25519 signing secret and environment protection rules is deferred to the operational runbook / wizard item in Map #949 once #952 chooses between `ring`/raw-Ed25519 and `minisign`.
- **Linux/macOS `tar` vs `ditto` extraction edge cases during atomic app swap:** The filesystem swap, server/keeper restart, and rollback mechanics are researched separately in [#950](https://github.com/jake-tucker/shaman/issues/950).

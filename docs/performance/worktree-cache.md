# Sharing Rust builds between worktrees

For [#1128](https://github.com/jake-tucker/shaman/issues/1128). This is optional. Each worktree keeps its own Cargo target directory and build lock. Only compiler outputs live in the shared cache.

## Try it locally

Install [sccache 0.21.0](https://github.com/mozilla/sccache/releases/tag/v0.21.0) on your PATH. Run the commands below from the repository root. They build the wrapper with the pinned Rust compiler and put it in a private directory **outside PATH**. Its filename lets the `cc` crate recognize the cache for native builds. The wrapper records the real sccache path at compile time so it can launch the right executable even on Windows.

On macOS and Linux, run

```sh
mkdir -p "$HOME/.cargo/shaman-cache"
SHAMAN_SCCACHE="$(command -v sccache)" rustc --edition=2024 scripts/worktree-cache.rs -o "$HOME/.cargo/shaman-cache/sccache"
export RUSTC_WRAPPER="$HOME/.cargo/shaman-cache/sccache"
export SCCACHE_ALLOW_INCREMENTAL=cache
cargo build --locked --timings
```

On Windows, run in PowerShell

```powershell
$dir = Join-Path $HOME '.cargo/shaman-cache'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$wrapper = Join-Path $dir 'sccache.exe'
$env:SHAMAN_SCCACHE = (Get-Command -CommandType Application sccache.exe).Source
rustc --edition=2024 scripts/worktree-cache.rs -o $wrapper
Remove-Item Env:SHAMAN_SCCACHE
$env:RUSTC_WRAPPER = $wrapper
$env:SCCACHE_ALLOW_INCREMENTAL = 'cache'
cargo build --locked --timings
```

Repeat the build in a second fresh worktree at the same commit from the same shell. Compare the time for the `shaman` library in `target/cargo-timings/cargo-timing.html` and the change in `sccache --show-stats`. Cargo can reuse existing artifacts when just the wrapper changes. An unchanged build in the original directory measures Cargo's own reuse.

For persistent use, set `build.rustc-wrapper` in your personal Cargo config to the absolute wrapper path and `env.SCCACHE_ALLOW_INCREMENTAL` to `"cache"`. This affects all Cargo builds for that account. To revert to ordinary sccache, restore `build.rustc-wrapper = "sccache"` and clear any shell override. Recompile the wrapper after updating its source or moving the real sccache executable.

## Why it helps

The workspace [Cargo configuration](../../.cargo/config.toml) lets sccache ignore the checkout prefix in its keys, while keeping manifest paths distinct for crates that embed them. The keys also depend on compiled inputs. A procedural macro or a crate bundling a native static library can be rebuilt in each worktree, leaving a different path in its metadata.

[The wrapper](../../scripts/worktree-cache.rs) asks rustc to map the checkout to `.` for these two kinds of compilation. This keeps Cargo's own arguments and artifact names stable across worktrees. Explicit path remapping, an absent base directory or multiple base directories leave the command unchanged. Debug locations in affected crates can become relative.

On the Mac, removing remapping from `rustversion` changed the inputs from `ratatui` and `ratatui_image`. Removing it from `shaman-build-id` or `shaman-macos-enclave` changed that crate's input directly. Any one of these changes caused a miss for the main library.

## Measurements

Apple silicon, Rust 1.99.1, sccache 0.21.0, revision `a8565c032`, default members and the default dev profile. Each fresh build had an empty target directory. The cache already held dependencies before the first remapped build. These are individual runs.

| `cargo build --locked --timings` | Wall time | Main library | Target | Incremental |
| --- | ---: | ---: | ---: | ---: |
| First remapped build | 125.0 s | 98.4 s | 6.4 GiB | 1.9 GiB |
| Fresh worktree at the same commit | 29.0 s | 3.7 s | 4.6 GiB | 93 MiB |
| First edit in that worktree | 100.8 s | 97.6 s | 6.3 GiB | 1.9 GiB |
| Second edit in that worktree | 18.8 s | 16.2 s | 7.5 GiB | 3.1 GiB |

Ordinary sccache previously took 124.0 s in a fresh worktree with a warm cache. With remapping, 382 of 384 cacheable Rust requests hit. The two unchanged library archives matched byte for byte and the linked executables had distinct build IDs.

Each edit changed one error string in `src/program.rs`. A hit restores the library archive but leaves the incremental directory empty for that crate. If you're about to change the library in a fresh worktree, make the edit before building. Building the unchanged library first won't prepare the incremental state for the edit.

### Test compilation

Each invocation of `cargo nextest run --locked --no-run` started with an empty target directory. Wall times include Nextest overhead and exclude test execution.

| Configuration | Wall time | Rust hits / cacheable requests | Target | Incremental |
| --- | ---: | ---: | ---: | ---: |
| Ordinary sccache, warm | 276.7 s | 390 / 398 | 20 GiB | 8.7 GiB |
| First remapped test build | 276.4 s | 394 / 398 | 20 GiB | 8.8 GiB |
| Fresh worktree after remapping | 210.3 s | 396 / 398 | 19 GiB | 7.0 GiB |

The fresh build reused the same test-profile library archive and took 24% less time than the ordinary warm build. The unit-test harness and integration executable still required separate compilations and links. After removing the original checkout, all six build-identity tests and the committed pairing schema check passed in the new one.

### Other platforms

Native x86-64 Linux and Windows checks used a small library depending on the real `shaman-build-id` macro and `rustversion`, with the same debug settings and a second checkout path containing spaces. With sccache 0.21.0 on each machine, that library missed without remapping and hit with it. These checks cover procedural macros. The default-member timings and the static Swift dependency were measured on macOS only.

#!/usr/bin/env bash
# Builds the desktop app and the `shaman` it carries together, from this checkout, so the two speak one wire. On a Mac
# it then puts them in a development bundle, "Shaman Dev" with the id `ai.shaman.desktop.dev`, signed ad hoc, which
# needs no signing identity. The bundle carries the App icon `scripts/app-icon.sh` compiled, as a release's does, so
# the app running from it hands Rune none of its own and the Dock shows the bundle's with its dark, tinted and clear
# forms. On Windows and Linux the app carries the `shaman` beside it, which is where Cargo builds both, so the build
# is all there is.
#
# Usage: scripts/desktop-dev.sh
#
# A development build is a debug build, as `shaman`'s is: its failures name this script, and it serves the `debug`
# Channel where none is named. Attaching to the Channel its user works in replaces their Server where it is of another
# build, so name a Channel of your own to keep apart from it:
#
#   SHAMAN_CHANNEL=my-channel "<the bundle or executable this prints>"
#
# and stop the Server it started when done: `SHAMAN_CHANNEL=my-channel shaman server stop`.
#
# Kept to what macOS's bash 3.2 runs, and to what Git Bash on Windows has: no Python.

set -euo pipefail

if [ "$#" -ne 0 ]; then
    echo "usage: scripts/desktop-dev.sh" >&2
    exit 2
fi

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
# Every executable of both packages, from one source: the app and the `shaman` it carries.
cargo build --locked -p shaman -p shaman-desktop

# Where Cargo builds, which the checkout's config or `CARGO_TARGET_DIR` may move from `./target`: the string
# `cargo metadata` names it by, with JSON's doubled backslashes (a Windows path's) made single.
target=$(cargo metadata --locked --format-version 1 --no-deps |
    sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' |
    sed 's/\\\\/\\/g')
if [ -z "$target" ]; then
    echo "error: cargo metadata named no target directory" >&2
    exit 1
fi
built="$target/debug"
suffix=""
case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*) suffix=".exe" ;;
esac
app="$built/shaman-desktop$suffix"
shaman="$built/shaman$suffix"
for executable in "$app" "$shaman"; do
    if [ ! -f "$executable" ]; then
        echo "error: no $executable after the build: build it with cargo build -p shaman -p shaman-desktop" >&2
        exit 1
    fi
done

if [ "$(uname -s)" != Darwin ]; then
    echo "Built $app, which carries $shaman beside it."
    exit 0
fi

# Bundle assembly lives in one script, `scripts/package-desktop.sh`, used for both release packages and the
# ad-hoc signed development bundle.
"$root/scripts/package-desktop.sh" --dev-bundle --app "$app" --shaman "$shaman" --out "$built"

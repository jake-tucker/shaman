#!/usr/bin/env bash
# Builds the desktop app and the `shaman` it carries together, from this checkout, so the two speak one wire. On a Mac
# it then puts them in a development bundle, "Shaman Dev" with the id `ai.shaman.desktop.dev`, signed ad hoc, which
# needs no signing identity. On Windows and Linux the app carries the `shaman` beside it, which is where Cargo builds
# both, so the build is all there is.
#
# Usage: scripts/desktop-dev.sh [--release]
#
# A development build serves the `debug` Channel, as `shaman` does, and attaching to the Channel its user works in
# replaces their Server where it is of another build. Name a Channel of your own to keep apart from it:
#
#   SHAMAN_CHANNEL=my-channel "<the bundle or executable this prints>"
#
# and stop the Server it started when done: `SHAMAN_CHANNEL=my-channel shaman server stop`.

set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
profile=debug
cargo_profile=()
case "${1:-}" in
    "") ;;
    --release)
        profile=release
        cargo_profile=(--release)
        ;;
    *)
        echo "usage: scripts/desktop-dev.sh [--release]" >&2
        exit 2
        ;;
esac

cd "$root"
cargo build --locked "${cargo_profile[@]}" -p shaman --bin shaman -p shaman-desktop

target=$(cargo metadata --format-version 1 --no-deps |
    python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
built="$target/$profile"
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

bundle="$built/Shaman Dev.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Helpers"
cp -f "$app" "$bundle/Contents/MacOS/shaman-desktop"
cp -f "$shaman" "$bundle/Contents/Helpers/shaman"
cat > "$bundle/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <string>ai.shaman.desktop.dev</string>
    <key>CFBundleName</key>
    <string>Shaman Dev</string>
    <key>CFBundleDisplayName</key>
    <string>Shaman Dev</string>
    <key>CFBundleExecutable</key>
    <string>shaman-desktop</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST

# The carried `shaman` is signed by itself, under the identifier the release signs it with, before the bundle around
# it is signed; both ad hoc (`-`), which needs no identity.
codesign --force --sign - --identifier ai.shaman.cli "$bundle/Contents/Helpers/shaman"
codesign --force --sign - "$bundle"
codesign --verify --strict "$bundle"

echo "Built $bundle"
echo "Open it with: open \"$bundle\""

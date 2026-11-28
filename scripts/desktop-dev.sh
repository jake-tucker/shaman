#!/usr/bin/env bash
# Builds the desktop app and the `shaman` it carries together, from this checkout, so the two speak one wire. On a Mac
# it then puts them in a development bundle, "Shaman Dev" with the id `ai.shaman.desktop.dev`, signed ad hoc, which
# needs no signing identity. The bundle carries the App icon `scripts/app-icon.sh` compiled, as a release's does, so
# the app running from it hands Rune none of its own and the Dock shows the bundle's with its dark, tinted and clear
# forms. On Windows and Linux the app carries the `shaman` beside it, which is where Cargo builds
# both, so the build is all there is.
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

# The app's lowest macOS, named once in its crate: the one line of the file that is not a comment.
minimum=$(sed -n '/^[^#]/{p;q;}' "$root/crates/shaman-desktop/macos/minimum-version")

bundle="$built/Shaman Dev.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Helpers" "$bundle/Contents/Resources"
cp -f "$app" "$bundle/Contents/MacOS/shaman-desktop"
cp -f "$shaman" "$bundle/Contents/Helpers/shaman"
# The compiled App icon and its fallback: `CFBundleIconName` names the first, `CFBundleIconFile` the second.
cp -f "$root/assets/icon/Assets.car" "$root/assets/icon/AppIcon.icns" "$bundle/Contents/Resources/"
cat > "$bundle/Contents/Info.plist" <<PLIST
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
    <key>CFBundleIconName</key>
    <string>AppIcon</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>LSMinimumSystemVersion</key>
    <string>$minimum</string>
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

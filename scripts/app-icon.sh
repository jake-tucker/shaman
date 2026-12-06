#!/usr/bin/env bash
# Writes every derived form of the App icon from Shaman's mark, beside its two sources in `assets/icon/`. Whoever
# changes the artwork runs it on a Mac and commits what it wrote: a build and a release only copy these files, and CI
# derives nothing and checks nothing against the sources.
#
# Usage: scripts/app-icon.sh
#
# The sources:
#   AppIcon.icon/   the Apple source, an Icon Composer file: `icon.json` (the fill and the layer) and `Assets/mark.svg`.
#                   Shared with the iOS app, whose Xcode project compiles it directly; this script compiles the macOS
#                   forms below. Its fill is written in sRGB (`extended-srgb:`, as Icon Composer writes a colour picked
#                   in sRGB), so Apple platforms show the same teal as the picture below; numbers in a `display-p3:`
#                   colour are read as P3 and shown more saturated.
#   app-icon.svg    the whole picture for Windows and Linux: the mark on a flat teal rounded square.
#
# What it writes, and where each goes:
#   Assets.car, AppIcon.icns   the `.icon` compiled by `actool`, and its fallback: both in a bundle's
#                              `Contents/Resources`, with `CFBundleIconName` and `CFBundleIconFile` both `AppIcon`.
#   app-icon.ico               16, 24, 32, 48, 64, 128 and 256 px, each scaled by `sips` from the whole picture: linked
#                              into the Windows executable as resource 1 by `crates/shaman-desktop/build.rs`. Every size
#                              to 128 is a 32-bit bitmap and the 256 a PNG, as an icon resource holds them. The spec
#                              asks for five sizes; 64 and 128 join them because Rune loads the resource at 32 px for
#                              the title bar and 128 px for the taskbar and Alt+Tab, and asks for bitmaps up to 128
#                              (`set_app_icon_resource`): without a 128 Windows would stretch the 48 or decode the
#                              256's PNG.
#   app-icon-48.png            for Linux's `48x48/apps`.
#   app-icon-256.png           Linux's `256x256/apps`, the Windows toast's icon, and the image a running app with
#                              nothing installed hands Rune.
#
# Every file but `Assets.car` comes out byte for byte the same from the same sources. `actool` stamps `Assets.car` with
# the time and gives some of its images new ids on every run, so a run always rewrites it, and a diff in that file
# alone, with no change to the sources, is not a change and need not be committed.
#
# The `.icon` is compiled for the app's lowest macOS, which `crates/shaman-desktop/macos/minimum-version.sh` names.
#
# Uses only what Xcode brings: `actool` (from Xcode 26, the first that compiles an Icon Composer file), `sips` for the
# PNGs and a few lines of `swift` for the `.ico`. Kept to what macOS's bash 3.2 runs.
#
# Exit status: 0 when every form is written; 1 when a tool is missing or fails, or wrote what was not asked for; 2 on
# a usage error.

set -euo pipefail
trap 'echo "error: stopped at line $LINENO of scripts/app-icon.sh, on a command that failed" >&2; exit 1' ERR

if [ "$#" -ne 0 ]; then
    echo "usage: scripts/app-icon.sh" >&2
    exit 2
fi
if [ "$(uname -s)" != Darwin ]; then
    echo "error: scripts/app-icon.sh runs on a Mac with Xcode 26 or newer" >&2
    exit 1
fi

root=$(cd "$(dirname "$0")/.." && pwd)
icon="$root/assets/icon"
for source in "$icon/AppIcon.icon/icon.json" "$icon/app-icon.svg"; do
    if [ ! -f "$source" ]; then
        echo "error: no $source" >&2
        exit 1
    fi
done

minimum=$("$root/crates/shaman-desktop/macos/minimum-version.sh")

# The three tools, each found before any is run. The Command Line Tools alone bring `swift` but no `actool`.
if ! xcrun --find actool > /dev/null 2>&1; then
    echo "error: no actool: an Icon Composer file needs Xcode 26 or newer, and the developer directory" >&2
    echo "  ($(xcode-select -p 2> /dev/null || echo 'none chosen')) has none; choose Xcode's with xcode-select -s" >&2
    exit 1
fi
actool_version=$(xcrun actool --version 2> /dev/null |
    sed -n '/short-bundle-version/{n;s/.*<string>\([0-9]*\).*/\1/p;}' || true)
if [ -z "$actool_version" ] || [ "$actool_version" -lt 26 ]; then
    echo "error: Xcode's actool is ${actool_version:-of no version it will say}; an Icon Composer file needs" >&2
    echo "  Xcode 26 or newer" >&2
    exit 1
fi
if ! command -v sips > /dev/null 2>&1; then
    echo "error: no sips, which macOS brings, on PATH" >&2
    exit 1
fi
if ! xcrun --find swift > /dev/null 2>&1; then
    echo "error: no swift: install Xcode, or the Command Line Tools beside it" >&2
    exit 1
fi

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

# The macOS form. `actool` is given absolute paths: it resolves a relative one against somewhere other than the
# directory it is run from. Without `--standalone-icon-behavior all` the `.icns` stops at 256 px.
mkdir "$scratch/mac"
xcrun actool "$icon/AppIcon.icon" --compile "$scratch/mac" --app-icon AppIcon --platform macosx \
    --minimum-deployment-target "$minimum" --standalone-icon-behavior all \
    --output-partial-info-plist "$scratch/mac/partial.plist" > "$scratch/actool.log" || {
    cat "$scratch/actool.log" >&2
    echo "error: actool could not compile $icon/AppIcon.icon" >&2
    exit 1
}
for key in CFBundleIconName CFBundleIconFile; do
    named=$(plutil -extract "$key" raw "$scratch/mac/partial.plist" 2> /dev/null || true)
    if [ "$named" != AppIcon ]; then
        cat "$scratch/actool.log" >&2
        echo "error: actool's plist names $key as '$named', where a bundle says AppIcon" >&2
        exit 1
    fi
done
for form in Assets.car AppIcon.icns; do
    if [ ! -s "$scratch/mac/$form" ]; then
        echo "error: actool wrote no $form" >&2
        exit 1
    fi
done

# The `.ico`'s sizes, the two PNGs' among them.
ico_sizes="16 24 32 48 64 128 256"

# The PNGs, each scaled by `sips` from the whole picture; nothing is drawn for a size of its own.
for size in $ico_sizes; do
    sips -s format png -z "$size" "$size" "$icon/app-icon.svg" --out "$scratch/$size.png" > /dev/null
done

# The `.ico`: a directory of the images `$scratch/<size>.png`, those to 128 px as 32-bit bitmaps (BGRA rows from the
# bottom, twice the height for the AND mask that follows, which is all zero since alpha says it), the 256 as the PNG
# itself. It is read back through ImageIO, which must find every size.
cat > "$scratch/ico.swift" << 'SWIFT'
import CoreGraphics
import Foundation
import ImageIO

// Arguments: the .ico to write, the directory holding <size>.png, and the sizes, ascending.
let arguments = CommandLine.arguments
let output = URL(fileURLWithPath: arguments[1])
let sizes = arguments.dropFirst(3).map { Int($0)! }
func fail(_ message: String) -> Never {
    FileHandle.standardError.write(("error: " + message + "\n").data(using: .utf8)!)
    exit(1)
}
func le16(_ value: Int) -> [UInt8] { [UInt8(value & 0xff), UInt8(value >> 8 & 0xff)] }
func le32(_ value: Int) -> [UInt8] { le16(value & 0xffff) + le16(value >> 16) }

var images: [[UInt8]] = []
for size in sizes {
    let url = URL(fileURLWithPath: arguments[2]).appendingPathComponent("\(size).png")
    let png = [UInt8](try! Data(contentsOf: url))
    guard let source = CGImageSourceCreateWithData(Data(png) as CFData, nil),
        let image = CGImageSourceCreateImageAtIndex(source, 0, nil),
        image.width == size, image.height == size
    else { fail("\(url.path) is not a \(size) px image") }
    if size == 256 {
        images.append(png)
        continue
    }
    let srgb = CGColorSpace(name: CGColorSpace.sRGB)!
    let context = CGContext(
        data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: size * 4, space: srgb,
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    context.draw(image, in: CGRect(x: 0, y: 0, width: size, height: size))
    let pixels = context.data!.assumingMemoryBound(to: UInt8.self)
    let maskRow = (size + 31) / 32 * 4
    var bitmap = le32(40) + le32(size) + le32(size * 2) + le16(1) + le16(32) + le32(0)
        + le32(size * size * 4 + maskRow * size) + le32(0) + le32(0) + le32(0) + le32(0)
    // The context's rows run from the top; a bitmap's from the bottom. Its colours are straight, not premultiplied.
    for row in (0..<size).reversed() {
        for column in 0..<size {
            let at = (row * size + column) * 4
            let alpha = Int(pixels[at + 3])
            let straight = { (c: UInt8) -> UInt8 in
                alpha == 0 ? 0 : UInt8(min(255, (Int(c) * 255 + alpha / 2) / alpha))
            }
            bitmap += [straight(pixels[at + 2]), straight(pixels[at + 1]), straight(pixels[at]), UInt8(alpha)]
        }
    }
    bitmap += [UInt8](repeating: 0, count: maskRow * size)
    images.append(bitmap)
}

var ico = le16(0) + le16(1) + le16(sizes.count)
var offset = 6 + 16 * sizes.count
for (size, image) in zip(sizes, images) {
    let side = UInt8(size == 256 ? 0 : size)
    ico += [side, side, 0, 0] + le16(1) + le16(32) + le32(image.count) + le32(offset)
    offset += image.count
}
for image in images { ico += image }
try! Data(ico).write(to: output)

guard let back = CGImageSourceCreateWithURL(output as CFURL, nil) else { fail("ImageIO cannot read the .ico back") }
let found = (0..<CGImageSourceGetCount(back)).compactMap { CGImageSourceCreateImageAtIndex(back, $0, nil)?.width }
if found.sorted() != sizes.sorted() { fail("the .ico reads back as \(found), not \(sizes)") }
print("app-icon.ico holds \(found.map { "\($0) px" }.joined(separator: ", "))")
SWIFT
# shellcheck disable=SC2086 # the sizes are words
xcrun swift "$scratch/ico.swift" "$scratch/app-icon.ico" "$scratch" $ico_sizes

cp "$scratch/mac/Assets.car" "$scratch/mac/AppIcon.icns" "$scratch/app-icon.ico" "$icon/"
cp "$scratch/48.png" "$icon/app-icon-48.png"
cp "$scratch/256.png" "$icon/app-icon-256.png"
echo "Wrote Assets.car, AppIcon.icns, app-icon.ico, app-icon-48.png and app-icon-256.png in $icon,"
echo "the macOS form for macOS $minimum and later. Assets.car differs from the last run's on every run; with no"
echo "change to the sources, that diff alone is not a change."

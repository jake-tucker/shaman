#!/usr/bin/env bash
# Packages the desktop app (`shaman-desktop`) together with the `shaman` of the same release for one target,
# or builds the macOS development bundle (`--dev-bundle`). Called by both `.github/workflows/desktop.yml` and
# developers.
#
# Usage (release / target package):
#   scripts/package-desktop.sh \
#     --target <target> \
#     --tag <tag> \
#     --app <path-to-shaman-desktop[.exe]> \
#     --shaman <path-to-shaman[.exe]> \
#     --out <output-dir> \
#     [--copy-executable <path>] \
#     [--sign-identity <codesign-identity>] \
#     [--keychain <keychain-path>] \
#     [--notary-key <p8-path> --notary-key-id <id> --notary-issuer <issuer>] \
#     [--skip-notarize]
#
# Usage (macOS development bundle, signed ad hoc):
#   scripts/package-desktop.sh --dev-bundle --app <path> --shaman <path> --out <bundle-parent-dir>
#
# Outputs (in --out):
#   macOS:   shaman-desktop-<tag>-<target>.dmg    + .sha256  (Shaman.app + Applications symlink)
#            shaman-desktop-<tag>-<target>.zip    + .sha256  (Shaman.app alone, for the updater)
#   Windows: shaman-desktop-<tag>-<target>.zip    + .sha256  (shaman-desktop.exe, shaman.exe, app-icon-256.png)
#   Linux:   shaman-desktop-<tag>-<target>.tar.gz + .sha256  (shaman-desktop, shaman, desktop entry, icons)
#
# In every package, the carried `shaman` goes in untouched and is verified byte for byte against the input file.
# On macOS, when signing, `Shaman.app` alone is signed with hardened runtime and a secure timestamp — NEVER with
# `--deep` — so the nested `shaman` keeps its release `ai.shaman.cli` signature and byte-for-byte identity
# (ADR-0050, ADR-0083). When no signing identity is supplied on macOS, the bundle, `.zip` and `.dmg` are left
# unsigned for local developer packaging.
#
# The macOS `.zip` is what an update installs from (ADR-0098); the `.dmg` stays for a person dragging the app into
# Applications from a browser.
#
# Kept to what macOS's bash 3.2 runs, and to what Git Bash on Windows has.

set -euo pipefail

# The app's identity on every platform: the macOS bundle id, the Windows AppUserModelId, and the Linux
# application id and desktop entry name. Never change it lightly: notification permissions, taskbar pins,
# single-instance handling, and desktop launchers bind to it across upgrades (mirroring `ai.shaman.cli` in
# `.github/workflows/build.yml` and `APP_ID` in `crates/shaman-desktop/src/launch.rs`).
APP_ID="ai.shaman.desktop"
DEV_APP_ID="ai.shaman.desktop.dev"
APP_NAME="Shaman"
DEV_APP_NAME="Shaman Dev"

_PACKAGE_WORK_DIR=""

cleanup() {
    if [ -n "$_PACKAGE_WORK_DIR" ] && [ -d "$_PACKAGE_WORK_DIR" ]; then
        rm -rf "$_PACKAGE_WORK_DIR"
    fi
}

fail() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat >&2 <<'USAGE'
usage:
  scripts/package-desktop.sh --target <target> --tag <tag> --app <path> --shaman <path> --out <dir> [options]
  scripts/package-desktop.sh --dev-bundle --app <path> --shaman <path> --out <dir>

options:
  --target <triple>          Target triple (defaults to the host target)
  --tag <tag>                Release tag label for archive naming (defaults to v<workspace-version>)
  --app <path>               Path to the built shaman-desktop executable
  --shaman <path>            Path to the shaman executable to carry untouched
  --out <dir>                Output directory (defaults to ./dist)
  --copy-executable <path>   Copy the final packaged (and on macOS, signed) shaman-desktop executable here
  --sign-identity <id>       macOS Developer ID Application identity (omit for unsigned local .dmg)
  --keychain <path>          Keychain holding the macOS signing identity
  --notary-key <path>        App Store Connect API .p8 key file for macOS notarization
  --notary-key-id <id>       App Store Connect API Key ID
  --notary-issuer <id>       App Store Connect API Issuer ID
  --skip-notarize            Sign on macOS without notarizing (for local developer signing only)
  --dev-bundle               Build macOS Shaman Dev.app signed ad hoc
USAGE
    exit 2
}

read_workspace_version() {
    local cargo_toml=$1 version
    version=$(awk -F'"' '
        { sub(/\r$/, "") }
        /^\[/ { in_section = ($0 == "[workspace.package]") }
        in_section && /^version *=/ { print $2; exit }
    ' "$cargo_toml")
    if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        fail "$cargo_toml's [workspace.package] names no version like 1.2.3"
    fi
    printf '%s\n' "$version"
}

detect_host_target() {
    local os arch
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Darwin)
            case "$arch" in
                arm64 | aarch64) printf '%s\n' "aarch64-apple-darwin" ;;
                *) fail "unsupported macOS architecture: $arch" ;;
            esac
            ;;
        Linux)
            case "$arch" in
                x86_64 | amd64) printf '%s\n' "x86_64-unknown-linux-gnu" ;;
                aarch64 | arm64) printf '%s\n' "aarch64-unknown-linux-gnu" ;;
                *) fail "unsupported Linux architecture: $arch" ;;
            esac
            ;;
        MINGW* | MSYS* | CYGWIN*)
            case "$arch" in
                x86_64 | amd64) printf '%s\n' "x86_64-pc-windows-msvc" ;;
                aarch64 | arm64) printf '%s\n' "aarch64-pc-windows-msvc" ;;
                *) fail "unsupported Windows architecture: $arch" ;;
            esac
            ;;
        *)
            fail "unsupported host OS: $os"
            ;;
    esac
}

write_sha256() {
    local file=$1
    # In sha256sum's own format, so `sha256sum -c` checks it too; macOS has only shasum.
    if command -v sha256sum > /dev/null 2>&1; then
        sha256sum "$file" > "$file.sha256"
    else
        shasum -a 256 "$file" > "$file.sha256"
    fi
}

write_info_plist() {
    local dest=$1 bundle_id=$2 bundle_name=$3 version=$4 minimum=$5
    cat > "$dest" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <!-- The macOS bundle id ($bundle_id). Never change the release id ($APP_ID) lightly:
         notification permissions, Launch Services, and app identity bind to it across upgrades. -->
    <key>CFBundleIdentifier</key>
    <string>$bundle_id</string>
    <key>CFBundleName</key>
    <string>$bundle_name</string>
    <key>CFBundleDisplayName</key>
    <string>$bundle_name</string>
    <key>CFBundleExecutable</key>
    <string>shaman-desktop</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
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
    <key>NSLocalNetworkUsageDescription</key>
    <string>Shaman reaches the machines you pair with on your local network.</string>
</dict>
</plist>
PLIST
}

notarize_macos() {
    local file=$1 label=$2 notary_key=$3 notary_key_id=$4 notary_issuer=$5
    local result id status
    local credentials=(--key "$notary_key" --key-id "$notary_key_id" --issuer "$notary_issuer")
    # Judged by the status it reports, and not stopped by its exit code, so a rejection still prints its log.
    result=$(xcrun notarytool submit "$file" "${credentials[@]}" --wait --timeout 30m --output-format json) || true
    printf '%s\n' "$result"
    id=$(printf '%s\n' "$result" | jq -r '.id // empty' 2> /dev/null || true)
    status=$(printf '%s\n' "$result" | jq -r '.status // empty' 2> /dev/null || true)
    if [ "$status" != Accepted ]; then
        if [ -n "$id" ]; then
            xcrun notarytool log "$id" "${credentials[@]}" || true
        fi
        fail "notarization of the $label ended ${status:-without a verdict} (submission ${id:-none})"
    fi
}

verify_nested_shaman_untouched() {
    local original=$1 nested=$2 when=$3
    if ! cmp -s "$original" "$nested"; then
        fail "the nested shaman differs from the input file ($when)"
    fi
}

# Unpacks the macOS `.zip` into `dest` as an updater does, and checks it holds the bundle as packaged: `Shaman.app`
# at its root, carrying the released `shaman` byte for byte, and still as far along as it was packaged:
# `unsigned`, `signed`, or `notarized` (signed, notarized and stapled).
verify_macos_zip() {
    local zip=$1 original_shaman=$2 dest=$3 packaged_as=$4 unpacked
    case "$packaged_as" in
        unsigned | signed | notarized) ;;
        *) fail "verify_macos_zip: unknown packaging '$packaged_as'" ;;
    esac
    rm -rf "$dest"
    mkdir -p "$dest"
    ditto -x -k "$zip" "$dest"
    unpacked="$dest/$APP_NAME.app"
    [ -d "$unpacked" ] || fail "$zip does not hold $APP_NAME.app at its root"
    if [ "$packaged_as" != unsigned ]; then
        codesign --verify --deep --strict --verbose=2 "$unpacked"
    fi
    if [ "$packaged_as" = notarized ]; then
        xcrun stapler validate "$unpacked"
    fi
    verify_nested_shaman_untouched "$original_shaman" "$unpacked/Contents/Helpers/shaman" "unpacked from the .zip"
    rm -rf "$dest"
}

resolve_copy_dest() {
    local dest=$1 dir base
    dir=$(dirname "$dest")
    base=$(basename "$dest")
    mkdir -p "$dir"
    printf '%s/%s\n' "$(cd "$dir" && pwd)" "$base"
}

main() {
    local root version minimum
    local dev_bundle=false
    local target="" tag="" app_path="" shaman_path="" out_dir="" copy_executable=""
    local sign_identity="${MACOS_SIGN_IDENTITY:-}"
    local keychain="${MACOS_SIGN_KEYCHAIN:-}"
    local notary_key="${MACOS_NOTARY_KEY:-}"
    local notary_key_id="${MACOS_NOTARY_KEY_ID:-}"
    local notary_issuer="${MACOS_NOTARY_ISSUER:-}"
    local skip_notarize=false

    while [ "$#" -gt 0 ]; do
        case "$1" in
            --dev-bundle)
                dev_bundle=true
                shift
                ;;
            --target)
                [ "$#" -ge 2 ] || usage
                target=$2
                shift 2
                ;;
            --tag)
                [ "$#" -ge 2 ] || usage
                tag=$2
                shift 2
                ;;
            --app)
                [ "$#" -ge 2 ] || usage
                app_path=$2
                shift 2
                ;;
            --shaman)
                [ "$#" -ge 2 ] || usage
                shaman_path=$2
                shift 2
                ;;
            --out)
                [ "$#" -ge 2 ] || usage
                out_dir=$2
                shift 2
                ;;
            --copy-executable)
                [ "$#" -ge 2 ] || usage
                copy_executable=$2
                shift 2
                ;;
            --sign-identity)
                [ "$#" -ge 2 ] || usage
                sign_identity=$2
                shift 2
                ;;
            --keychain)
                [ "$#" -ge 2 ] || usage
                keychain=$2
                shift 2
                ;;
            --notary-key)
                [ "$#" -ge 2 ] || usage
                notary_key=$2
                shift 2
                ;;
            --notary-key-id)
                [ "$#" -ge 2 ] || usage
                notary_key_id=$2
                shift 2
                ;;
            --notary-issuer)
                [ "$#" -ge 2 ] || usage
                notary_issuer=$2
                shift 2
                ;;
            --skip-notarize)
                skip_notarize=true
                shift
                ;;
            -h | --help)
                usage
                ;;
            *)
                printf 'error: unknown argument: %s\n' "$1" >&2
                usage
                ;;
        esac
    done

    root=$(cd "$(dirname "$0")/.." && pwd)
    version=$(read_workspace_version "$root/Cargo.toml")

    [ -n "$app_path" ] || fail "--app is required"
    [ -n "$shaman_path" ] || fail "--shaman is required"
    [ -f "$app_path" ] || fail "app executable not found: $app_path"
    [ -f "$shaman_path" ] || fail "shaman executable not found: $shaman_path"

    if [ "$dev_bundle" = true ]; then
        if [ "$(uname -s)" != Darwin ]; then
            fail "--dev-bundle runs on macOS alone"
        fi
        [ -n "$out_dir" ] || fail "--out is required with --dev-bundle"
        mkdir -p "$out_dir"
        local out_abs bundle
        out_abs=$(cd "$out_dir" && pwd)
        minimum=$("$root/crates/shaman-desktop/macos/minimum-version.sh")
        bundle="$out_abs/$DEV_APP_NAME.app"
        rm -rf "$bundle"
        mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Helpers" "$bundle/Contents/Resources"
        cp -f "$app_path" "$bundle/Contents/MacOS/shaman-desktop"
        chmod 755 "$bundle/Contents/MacOS/shaman-desktop"
        cp -f "$shaman_path" "$bundle/Contents/Helpers/shaman"
        chmod 755 "$bundle/Contents/Helpers/shaman"
        # The compiled App icon and its fallback: `CFBundleIconName` names the first, `CFBundleIconFile` the second.
        cp -f "$root/assets/icon/Assets.car" "$root/assets/icon/AppIcon.icns" "$bundle/Contents/Resources/"
        write_info_plist "$bundle/Contents/Info.plist" "$DEV_APP_ID" "$DEV_APP_NAME" "$version" "$minimum"

        # The carried `shaman` is signed by itself, under the identifier the release signs it with, before the
        # bundle around it is signed; both ad hoc (`-`), which needs no identity. Never use `--deep`.
        codesign --force --sign - --identifier ai.shaman.cli "$bundle/Contents/Helpers/shaman"
        codesign --force --sign - "$bundle"
        codesign --verify --strict "$bundle"

        printf 'Built %s\n' "$bundle"
        printf 'Open it with: open "%s"\n' "$bundle"
        exit 0
    fi

    [ -n "$target" ] || target=$(detect_host_target)
    [ -n "$tag" ] || tag="v$version"
    [ -n "$out_dir" ] || out_dir="$root/dist"

    mkdir -p "$out_dir"
    local out_abs copy_dest=""
    out_abs=$(cd "$out_dir" && pwd)
    if [ -n "$copy_executable" ]; then
        copy_dest=$(resolve_copy_dest "$copy_executable")
    fi

    local stem work
    stem="shaman-desktop-$tag-$target"
    work=$(mktemp -d)
    _PACKAGE_WORK_DIR="$work"
    trap cleanup EXIT

    case "$target" in
        aarch64-apple-darwin)
            if [ "$(uname -s)" != Darwin ]; then
                fail "macOS packaging ($target) must run on macOS"
            fi
            minimum=$("$root/crates/shaman-desktop/macos/minimum-version.sh")

            local dmg_stage app file zip_file packaged_as=unsigned
            dmg_stage="$work/dmg-stage"
            app="$dmg_stage/$APP_NAME.app"
            file="$stem.dmg"
            zip_file="$stem.zip"

            mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers" "$app/Contents/Resources"
            cp -p "$app_path" "$app/Contents/MacOS/shaman-desktop"
            chmod 755 "$app/Contents/MacOS/shaman-desktop"
            # Copy the released `shaman` untouched: same bytes, same signature (`ai.shaman.cli`).
            cp -p "$shaman_path" "$app/Contents/Helpers/shaman"
            cp "$root/assets/icon/Assets.car" "$root/assets/icon/AppIcon.icns" "$app/Contents/Resources/"
            write_info_plist "$app/Contents/Info.plist" "$APP_ID" "$APP_NAME" "$version" "$minimum"
            plutil -lint "$app/Contents/Info.plist" > /dev/null
            verify_nested_shaman_untouched "$shaman_path" "$app/Contents/Helpers/shaman" "after staging"

            if [ -n "$sign_identity" ]; then
                packaged_as=signed
                if [ "$skip_notarize" != true ]; then
                    packaged_as=notarized
                    [ -n "$notary_key" ] || fail "--notary-key is required when signing (or pass --skip-notarize)"
                    [ -f "$notary_key" ] || fail "notary key not found: $notary_key"
                    [ -n "$notary_key_id" ] || fail "--notary-key-id is required when signing"
                    [ -n "$notary_issuer" ] || fail "--notary-issuer is required when signing"
                fi

                local codesign_args=(--force --sign "$sign_identity" --options runtime --timestamp)
                if [ -n "$keychain" ]; then
                    codesign_args+=(--keychain "$keychain")
                fi
                # Sign the bundle alone — NEVER with `--deep` — so `Contents/Helpers/shaman` stays untouched.
                codesign "${codesign_args[@]}" "$app"
                codesign --verify --deep --strict --verbose=2 "$app"
                verify_nested_shaman_untouched "$shaman_path" "$app/Contents/Helpers/shaman" "after signing bundle"

                local nested_id
                nested_id=$(codesign --display --verbose=2 "$app/Contents/Helpers/shaman" 2>&1 | sed -n 's/^Identifier=//p')
                if [ "$nested_id" != "ai.shaman.cli" ]; then
                    fail "nested shaman signing identifier is '${nested_id:-none}', expected 'ai.shaman.cli'"
                fi

                if [ "$skip_notarize" != true ]; then
                    ditto -c -k --keepParent "$app" "$work/bundle.zip"
                    notarize_macos "$work/bundle.zip" bundle "$notary_key" "$notary_key_id" "$notary_issuer"
                    xcrun stapler staple "$app"
                    xcrun stapler validate "$app"
                    spctl --assess --type execute -vvv "$app"
                    codesign --verify --deep --strict --verbose=2 "$app"
                    verify_nested_shaman_untouched "$shaman_path" "$app/Contents/Helpers/shaman" "after stapling bundle"
                fi
            else
                printf 'note: no --sign-identity supplied; building unsigned %s and %s for local use.\n' \
                    "$file" "$zip_file" >&2
            fi

            # The updater's archive: the bundle as just stapled, zipped as Apple's notarization guide zips one, so it
            # carries the bundle's ticket with no second trip to Apple. Made and checked before the `.dmg`, inside
            # `$work` like it, so neither reaches `--out` unless both are whole.
            local staged_zip="$work/$zip_file"
            ditto -c -k --keepParent "$app" "$staged_zip"
            verify_macos_zip "$staged_zip" "$shaman_path" "$work/zip-check" "$packaged_as"

            if [ -n "$copy_dest" ]; then
                # Copied after signing and stapling so attestation matches the exact executable inside the .dmg.
                cp -p "$app/Contents/MacOS/shaman-desktop" "$copy_dest"
            fi

            # Plain .dmg holding the stapled bundle and a link to Applications, with no artwork.
            # Built, signed, notarized, and stapled inside `$work` before moving into `$out_abs`, so a failure
            # never leaves an unsigned or unnotarized `.dmg` in `--out`.
            ln -s /Applications "$dmg_stage/Applications"
            local staged_dmg="$work/$file"
            local attempt made=false
            for attempt in 1 2 3 4 5; do
                if hdiutil create -volname "$APP_NAME" -srcfolder "$dmg_stage" -ov -format UDZO "$staged_dmg" > /dev/null; then
                    made=true
                    break
                fi
                printf 'hdiutil create failed on attempt %s; retrying...\n' "$attempt" >&2
                sleep 5
            done
            if [ "$made" != true ]; then
                fail "hdiutil could not create $staged_dmg"
            fi

            if [ -n "$sign_identity" ]; then
                local dmg_codesign_args=(--force --sign "$sign_identity" --timestamp)
                if [ -n "$keychain" ]; then
                    dmg_codesign_args+=(--keychain "$keychain")
                fi
                codesign "${dmg_codesign_args[@]}" "$staged_dmg"
                codesign --display --verbose=2 "$staged_dmg"

                if [ "$skip_notarize" != true ]; then
                    notarize_macos "$staged_dmg" image "$notary_key" "$notary_key_id" "$notary_issuer"
                    xcrun stapler staple "$staged_dmg"
                    xcrun stapler validate "$staged_dmg"
                    spctl --assess --type open --context context:primary-signature -vvv "$staged_dmg"
                fi
            fi

            mv -f "$staged_dmg" "$out_abs/$file"
            mv -f "$staged_zip" "$out_abs/$zip_file"
            (cd "$out_abs" && write_sha256 "$file" && write_sha256 "$zip_file")
            printf 'Packaged %s\n' "$out_abs/$file" "$out_abs/$zip_file"
            ;;

        x86_64-pc-windows-msvc | aarch64-pc-windows-msvc)
            local stage file
            stage="$work/$stem"
            file="$stem.zip"

            mkdir -p "$stage"
            cp -p "$app_path" "$stage/shaman-desktop.exe"
            cp -p "$shaman_path" "$stage/shaman.exe"
            cp "$root/assets/icon/app-icon-256.png" "$stage/app-icon-256.png"
            verify_nested_shaman_untouched "$shaman_path" "$stage/shaman.exe" "after staging"

            if [ -n "$copy_dest" ]; then
                cp -p "$stage/shaman-desktop.exe" "$copy_dest"
            fi

            (
                cd "$work"
                # shellcheck disable=SC2016 # PowerShell expands $env:STEM and $env:FILE, not bash.
                ps_cmd='Compress-Archive -Path $env:STEM -DestinationPath $env:FILE -Force'
                if command -v pwsh > /dev/null 2>&1; then
                    STEM="$stem" FILE="$file" pwsh -NoProfile -Command "$ps_cmd"
                elif command -v powershell > /dev/null 2>&1; then
                    STEM="$stem" FILE="$file" powershell -NoProfile -Command "$ps_cmd"
                elif command -v zip > /dev/null 2>&1; then
                    zip -q -r "$file" "$stem"
                elif command -v python3 > /dev/null 2>&1; then
                    python3 -c 'import os, sys, zipfile
root_dir, out_zip = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out_zip, "w", zipfile.ZIP_DEFLATED) as zf:
    for dirpath, _, filenames in os.walk(root_dir):
        for name in sorted(filenames):
            full = os.path.join(dirpath, name)
            zf.write(full, full)' "$stem" "$file"
                else
                    fail "pwsh, powershell, zip, or python3 is required to build $file"
                fi
            )
            mv -f "$work/$file" "$out_abs/$file"
            (cd "$out_abs" && write_sha256 "$file")
            printf 'Packaged %s\n' "$out_abs/$file"
            ;;

        x86_64-unknown-linux-gnu | aarch64-unknown-linux-gnu)
            local stage file desktop_entry
            stage="$work/$stem"
            file="$stem.tar.gz"
            desktop_entry="$stage/share/applications/$APP_ID.desktop"

            mkdir -p \
                "$stage/share/applications" \
                "$stage/share/icons/hicolor/scalable/apps" \
                "$stage/share/icons/hicolor/48x48/apps" \
                "$stage/share/icons/hicolor/256x256/apps"

            cp -p "$app_path" "$stage/shaman-desktop"
            chmod 755 "$stage/shaman-desktop"
            cp -p "$shaman_path" "$stage/shaman"
            verify_nested_shaman_untouched "$shaman_path" "$stage/shaman" "after staging"

            cp "$root/crates/shaman-desktop/linux/$APP_ID.desktop" "$desktop_entry"
            cp "$root/assets/icon/app-icon.svg" "$stage/share/icons/hicolor/scalable/apps/$APP_ID.svg"
            cp "$root/assets/icon/app-icon-48.png" "$stage/share/icons/hicolor/48x48/apps/$APP_ID.png"
            cp "$root/assets/icon/app-icon-256.png" "$stage/share/icons/hicolor/256x256/apps/$APP_ID.png"

            if command -v desktop-file-validate > /dev/null 2>&1; then
                desktop-file-validate "$desktop_entry"
            fi

            if [ -n "$copy_dest" ]; then
                cp -p "$stage/shaman-desktop" "$copy_dest"
            fi

            (cd "$work" && tar -czf "$file" "$stem")
            mv -f "$work/$file" "$out_abs/$file"
            (cd "$out_abs" && write_sha256 "$file")
            printf 'Packaged %s\n' "$out_abs/$file"
            ;;

        *)
            fail "unsupported target: $target"
            ;;
    esac
}

main "$@"

#!/usr/bin/env bash
#
# Builds probe-macos-enclave under Shaman's exact [profile.dist] (fat LTO + strip),
# verifies linkage (otool -L, zero LC_RPATH, LC_BUILD_VERSION minos 11.0), runs it
# to confirm SecureEnclave.isAvailable == false on macos-15 CI, signs it with Developer ID
# (identifier ai.shaman.cli, --options runtime --timestamp), embeds it in a minimal
# Shaman Probe 982.app/Contents/Helpers/shaman bundle, and notarizes + staples both.
set -euo pipefail

for secret in APPLE_DEVELOPER_ID_P12_BASE64 APPLE_DEVELOPER_ID_P12_PASSWORD APPLE_TEAM_ID \
  APPLE_API_KEY APPLE_API_KEY_ID APPLE_API_ISSUER_ID; do
  if [ -z "${!secret}" ]; then
    echo "::error::The $secret secret is not set."
    exit 1
  fi
done

source_dir=$(cd "$(dirname "$0")" && pwd)
work="$RUNNER_TEMP/probe-macos"
out="$PWD/out"
mkdir -p "$work" "$out"
report="$out/macos-report.txt"
say() { echo "$*" | tee -a "$report"; }
show() {
  say "\$ $*"
  "$@" 2>&1 | tee -a "$report" || true
}

echo "::group::Build probe-macos-enclave (--profile dist)"
(cd "$source_dir" && cargo build --profile dist)
bin="$source_dir/target/dist/probe-macos-enclave"
say "=== Binary inspection (--profile dist) ==="
show sw_vers
show xcrun swiftc --version
show stat -f "%z bytes: %N" "$bin"
show otool -L "$bin"
say "=== LC_RPATH check ==="
if otool -l "$bin" | grep -A 3 LC_RPATH >> "$report" 2>&1; then
  say "WARNING: found LC_RPATH entries!"
else
  say "LC_RPATH: none (0 entries)"
fi
say "=== LC_BUILD_VERSION check ==="
otool -l "$bin" | grep -A 8 LC_BUILD_VERSION | tee -a "$report" || true
say "=== Runtime check on macos-15 runner ==="
show "$bin"
echo "::endgroup::"

echo "::group::Import Developer ID"
umask 077
keychain="$RUNNER_TEMP/signing.keychain-db"
keychain_password=$(uuidgen)
echo "::add-mask::$keychain_password"
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
base64 --decode <<< "$APPLE_DEVELOPER_ID_P12_BASE64" > "$RUNNER_TEMP/developer-id.p12"
security import "$RUNNER_TEMP/developer-id.p12" -k "$keychain" -f pkcs12 \
  -P "$APPLE_DEVELOPER_ID_P12_PASSWORD" -T /usr/bin/codesign
rm "$RUNNER_TEMP/developer-id.p12"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_password" "$keychain" > /dev/null
search_list=("$keychain")
while IFS= read -r listed; do
  search_list+=("$listed")
done < <(security list-keychains -d user | sed -E 's/^[[:space:]]*"(.*)"$/\1/')
security list-keychains -d user -s "${search_list[@]}"
identity=$(security find-identity -v -p codesigning "$keychain" |
  awk -v team="($APPLE_TEAM_ID)\"" '/"Developer ID Application: / && index($0, team) { print $2; exit }')
if [ -z "$identity" ]; then
  echo "::error::No Developer ID Application identity found for team $APPLE_TEAM_ID."
  exit 1
fi
key="$RUNNER_TEMP/notary-api-key.p8"
printf '%s\n' "$APPLE_API_KEY" > "$key"
credentials=(--key "$key" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER_ID")
umask 022
echo "::endgroup::"

notarize() {
  local file=$1 name=$2 result id status
  result=$(xcrun notarytool submit "$file" "${credentials[@]}" --wait --timeout 30m --output-format json) || true
  echo "$result"
  id=$(jq -r '.id // empty' <<< "$result" 2> /dev/null || true)
  status=$(jq -r '.status // empty' <<< "$result" 2> /dev/null || true)
  if [ -n "$id" ]; then
    xcrun notarytool log "$id" "${credentials[@]}" "$out/notary-$name.json" || true
    if [ -f "$out/notary-$name.json" ]; then cat "$out/notary-$name.json"; fi
  fi
  say "notarization of $name: ${status:-no verdict} (submission ${id:-none})"
  [ "$status" = Accepted ]
}

echo "::group::Sign and notarize bare CLI binary (ai.shaman.cli)"
bare="$work/shaman"
cp "$bin" "$bare"
codesign --force --sign "$identity" --keychain "$keychain" \
  --identifier ai.shaman.cli --options runtime --timestamp "$bare"
show codesign --display --verbose=2 "$bare"
show codesign --verify --strict --verbose=2 "$bare"
show "$bare"
ditto -c -k "$bare" "$work/shaman-bare.zip"
notarize "$work/shaman-bare.zip" bare-cli
echo "::endgroup::"

echo "::group::Bundle into Shaman Probe 982.app/Contents/Helpers/shaman, sign, notarize, staple"
app="$work/stage/Shaman Probe 982.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers"
cp "$source_dir/Info.plist" "$app/Contents/Info.plist"
xcrun swiftc -O -target arm64-apple-macos13.0 -o "$app/Contents/MacOS/ShamanProbe982" "$source_dir/main.swift"
cp -p "$bare" "$app/Contents/Helpers/shaman"
codesign --force --sign "$identity" --keychain "$keychain" --options runtime --timestamp "$app"
show codesign --display --verbose=2 "$app"
show codesign --display --verbose=2 "$app/Contents/Helpers/shaman"
show codesign --verify --deep --strict --verbose=2 "$app"
ditto -c -k --keepParent "$app" "$work/bundle.zip"
notarize "$work/bundle.zip" app-bundle
show xcrun stapler staple "$app"
show xcrun stapler validate "$app"
show spctl --assess --type execute -vvv "$app"
show "$app/Contents/Helpers/shaman"
echo "::endgroup::"

#!/usr/bin/env bash
# Throwaway iPhone network map. See ios/prototype-network-map/NOTES.md.
set -euo pipefail
cd "$(dirname "$0")/../ios"
variant=${1:-A}
shift || true
udid=$(../scripts/ios-simulator.sh)
if [[ ! -d ShamanCore/ShamanCoreFFI.xcframework/ios-arm64-simulator ]]; then
  ../scripts/build-ios-core.sh
fi
xcodebuild build -project Shaman.xcodeproj -scheme Shaman -destination "platform=iOS Simulator,id=$udid" \
  -derivedDataPath build/xcode -quiet
xcrun simctl install "$udid" build/xcode/Build/Products/Debug-iphonesimulator/Shaman.app
xcrun simctl launch --terminate-running-process "$udid" com.jaketucker.shaman \
  --fake several --servers-and-device --network-map "$variant" "$@"
echo "Shaman $(basename "$(cd .. && pwd)") in Device Hub ($udid)"
open -b com.apple.dt.Devices || true

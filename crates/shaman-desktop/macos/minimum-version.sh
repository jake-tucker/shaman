#!/usr/bin/env bash
# Prints the lowest macOS the desktop app runs on, which is named here once: every bundle's Info.plist says it as
# LSMinimumSystemVersion, and scripts/app-icon.sh compiles the App icon for it. It is what the release's `shaman` is
# built for today, rustc's own default for aarch64-apple-darwin (`rustc --print deployment-target --target
# aarch64-apple-darwin`), since no build sets MACOSX_DEPLOYMENT_TARGET.
echo 11.0

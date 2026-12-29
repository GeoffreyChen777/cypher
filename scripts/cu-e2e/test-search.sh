#!/bin/bash
# No live agent, permissions prompts, clipboard, display captures, or global input.
set -euo pipefail
cd "$(dirname "$0")"
umask 077
dir=$(mktemp -d /tmp/cu-search.XXXXXXXX)
trap 'rm -rf -- "$dir"' EXIT
id="ai.mvp-lab.test.search.$(uuidgen)"
app="$dir/Search.app/Contents"
mkdir -p "$app/MacOS" "$dir/home" "$dir/tmp"
printf '%s\n' "<plist version=\"1.0\"><dict>
<key>CFBundleExecutable</key><string>Search</string>
<key>CFBundleIdentifier</key><string>$id</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>" >"$app/Info.plist"
swiftc SearchFixture.swift -o "$app/MacOS/Search"
clang -fobjc-arc -Wall -Wextra -Wno-unused-parameter SearchProbe.m -o "$dir/probe" \
  -framework AppKit -framework ApplicationServices -framework CoreMedia -framework CoreVideo \
  -framework QuartzCore -framework ScreenCaptureKit -framework Security
cd "$dir"
env -i HOME="$dir/home" CFFIXED_USER_HOME="$dir/home" TMPDIR="$dir/tmp/" PATH=/usr/bin:/bin \
  ./probe "$id"

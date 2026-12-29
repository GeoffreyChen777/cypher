#!/bin/bash
# No live agent, permissions prompts, clipboard, display captures, or global input.
set -euo pipefail
cd "$(dirname "$0")"
umask 077
dir=$(mktemp -d /tmp/cu-search.XXXXXXXX)
trap 'rm -rf -- "$dir"' EXIT
if [[ $# -gt 1 ]]; then exit 2; fi
case ${1:-} in ""|--accept-first|--raw|--command-first|--keyboard|--cold-only|--strict-drag|--cycles) ;; *) exit 2;; esac
rounds=${CU_ROUNDS:-1}
[[ $rounds =~ ^([1-9]|[12][0-9]|30)$ ]] || exit 2
swiftc SearchFixture.swift -o "$dir/Search"
clang -O2 -fobjc-arc -Wall -Wextra -Wno-unused-parameter SearchProbe.m -o "$dir/probe" \
  -framework AppKit -framework ApplicationServices -framework CoreMedia -framework CoreVideo \
  -framework QuartzCore -framework ScreenCaptureKit -framework Security
status=0
for ((i=1; i<=rounds; i++)); do
echo "round=$i"
id="ai.mvp-lab.test.search.$(uuidgen)"
run="$dir/$i"
app="$run/Search.app/Contents"
mkdir -p "$app/MacOS" "$run/home" "$run/tmp"
printf '%s\n' "<plist version=\"1.0\"><dict>
<key>CFBundleExecutable</key><string>Search</string>
<key>CFBundleIdentifier</key><string>$id</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>" >"$app/Info.plist"
cp "$dir/Search" "$app/MacOS/Search"
cp -R "$run/Search.app" "$run/Shield.app"
plutil -replace CFBundleIdentifier -string "$id.shield" "$run/Shield.app/Contents/Info.plist"
cd "$run"
env -i HOME="$run/home" CFFIXED_USER_HOME="$run/home" TMPDIR="$run/tmp/" PATH=/usr/bin:/bin \
  "$dir/probe" "$id" "$@" || { status=$?; [[ $status == 1 ]] || exit "$status"; }
done
exit "$status"

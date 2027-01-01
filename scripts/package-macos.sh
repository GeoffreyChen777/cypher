#!/usr/bin/env bash
# macOS packaging: build the release binary for the host arch and produce
#   target/package/cypher-<version>[-b<build>]-macos-<arch>.dmg        (download)
#   target/package/cypher-<version>[-b<build>]-macos-<arch>-app.tar.gz (updater)
# containing Cypher.app (unsigned unless CODESIGN_IDENTITY is set).
#
# Usage: scripts/package-macos.sh
#        scripts/package-macos.sh --icon-only /path/to/resources-dir
# Env:   CODESIGN_IDENTITY="Developer ID Application: …" to sign the bundle.
#        NOTARY_KEY_PATH + NOTARY_KEY_ID + NOTARY_ISSUER_ID — App Store Connect
#        API key (.p8) for notarization; all three set → notarize + staple the
#        app and the dmg, which removes the Gatekeeper warning entirely.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
command -v cargo >/dev/null 2>&1 || PATH="$HOME/.cargo/bin:$PATH"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
# Per-platform build counter; see scripts/package-linux.sh. The Info.plist
# keeps the marketing version: the build only distinguishes release artifacts.
BUILD="${CYPHER_RELEASE_BUILD:-1}"
case "$BUILD" in ([1-9]|[1-9][0-9]*) ;; (*) echo "invalid CYPHER_RELEASE_BUILD" >&2; exit 1 ;; esac
STEM="$VERSION"
[ "$BUILD" = 1 ] || STEM="$VERSION-b$BUILD"
ARCH="$(uname -m)" # arm64 on Apple silicon runners
OUT_DIR="$ROOT/target/package"
APP="$OUT_DIR/Cypher.app"
DMG="$OUT_DIR/cypher-$STEM-macos-$ARCH.dmg"
APP_TARBALL="$OUT_DIR/cypher-$STEM-macos-$ARCH-app.tar.gz"

cd "$ROOT"

# Resolve Xcode's actool reliably. Respects an explicit DEVELOPER_DIR; if the
# active developer dir lacks actool (e.g. CommandLineTools), falls back to the
# newest non-beta /Applications/Xcode*.app that provides actool.
resolve_actool_developer_dir() {
  if xcrun --find actool >/dev/null 2>&1; then
    return 0
  fi
  if [[ -n "${DEVELOPER_DIR:-}" ]]; then
    echo "error: DEVELOPER_DIR=$DEVELOPER_DIR does not provide actool" >&2
    return 1
  fi
  local best_dir="" best_ver="" app resolved dir ver
  for app in /Applications/Xcode*.app; do
    [[ -d "$app" ]] || continue
    resolved="$(cd -P "$app" 2>/dev/null && pwd)" || continue
    case "$resolved" in *[Bb]eta*) continue ;; esac
    dir="$resolved/Contents/Developer"
    [[ -d "$dir" ]] || continue
    DEVELOPER_DIR="$dir" xcrun --find actool >/dev/null 2>&1 || continue
    ver="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' \
      "$resolved/Contents/Info.plist" 2>/dev/null || echo "0")"
    if [[ -z "$best_dir" ]] || python3 -c '
import sys
def parse(v):
    return tuple(int(p) if p.isdigit() else 0 for p in v.split("."))
sys.exit(0 if parse(sys.argv[1]) > parse(sys.argv[2]) else 1)
' "$ver" "$best_ver"; then
      best_ver="$ver"
      best_dir="$dir"
    fi
  done
  if [[ -z "$best_dir" ]]; then
    echo "error: could not locate Xcode actool (install Xcode or set DEVELOPER_DIR)" >&2
    return 1
  fi
  export DEVELOPER_DIR="$best_dir"
}

# Compile packaging/AppIcon.icon into <output-dir> via Xcode's actool,
# producing Assets.car (macOS 26 Liquid Glass IconImageStack + macOS 12–15
# Icon Image up to 1024×1024) and AppIcon.icns. Shared by the release bundle
# and the fast --icon-only verification path.
package_icon() (
  output_dir="$1"
  mkdir -p "$output_dir"
  resolve_actool_developer_dir
  scratch="$(mktemp -d "${TMPDIR:-/tmp}/cypher-icon.XXXXXX")"
  trap 'rm -rf "$scratch"' EXIT
  partial_plist="$scratch/partial.plist"
  actool_log="$scratch/actool.plist"
  if ! xcrun actool \
    --compile "$output_dir" \
    --app-icon AppIcon \
    --include-all-app-icons \
    --enable-on-demand-resources NO \
    --development-region en \
    --target-device mac \
    --minimum-deployment-target 12.0 \
    --platform macosx \
    --output-partial-info-plist "$partial_plist" \
    "$ROOT/packaging/AppIcon.icon" >"$actool_log"; then
    cat "$actool_log" >&2
    exit 1
  fi
  [[ -f "$output_dir/Assets.car" ]] || { echo "error: actool did not produce Assets.car" >&2; exit 1; }
  [[ -f "$output_dir/AppIcon.icns" ]] || { echo "error: actool did not produce AppIcon.icns" >&2; exit 1; }
  [[ -f "$partial_plist" ]] || { echo "error: actool did not produce partial Info.plist" >&2; exit 1; }
  python3 - "$partial_plist" <<'PY'
import plistlib
import sys
from pathlib import Path

info = plistlib.loads(Path(sys.argv[1]).read_bytes())
if info.get("CFBundleIconName") != "AppIcon" or info.get("CFBundleIconFile") != "AppIcon":
    sys.exit(f"unexpected partial.plist icon keys: {info!r}")
PY
)

if [[ "${1:-}" == "--icon-only" && $# -eq 2 ]]; then
  package_icon "$2"
  echo "packaged icon resources: $2"
  exit 0
elif [[ $# -ne 0 ]]; then
  echo "Usage: $0 [--icon-only /path/to/resources-dir]" >&2
  exit 2
fi

# Default features (desktop UI): macOS always ships the headed build.
cargo build --release --locked -p cypher
python3 scripts/ci/check-production-profile.py "$ROOT/target/release/cypher"

rm -rf "$APP" "$DMG" "$APP_TARBALL"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m 755 "$ROOT/target/release/cypher" "$APP/Contents/MacOS/cypher"
sed "s/__VERSION__/$VERSION/" "$ROOT/packaging/macos/Info.plist" >"$APP/Contents/Info.plist"

# Compile the canonical Icon Composer bundle into Contents/Resources/Assets.car
# (macOS 26 Liquid Glass + macOS 12–15 Icon Image) and Contents/Resources/AppIcon.icns.
package_icon "$APP/Contents/Resources"

if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
  # Hardened runtime + secure timestamp are both notarization requirements.
  # (No --deep: Apple deprecated it; the bundle is a single Mach-O anyway.)
  codesign --force --options runtime --timestamp --sign "$CODESIGN_IDENTITY" "$APP"
else
  # Ad-hoc signature so the app launches on Apple silicon (Gatekeeper still
  # requires right-click → Open on first launch without notarization).
  codesign --deep --force --sign - "$APP"
fi

# notarize <path>: submit to Apple and wait for the verdict. A rejection may
# still exit 0 depending on the notarytool version — the `stapler staple` that
# follows each call has no ticket to attach then, and fails the build for us.
notarize() {
  xcrun notarytool submit "$1" \
    --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" \
    --issuer "$NOTARY_ISSUER_ID" --wait
}
NOTARIZE=false
[[ -n "${NOTARY_KEY_PATH:-}" && -n "${NOTARY_KEY_ID:-}" && -n "${NOTARY_ISSUER_ID:-}" ]] && NOTARIZE=true

if $NOTARIZE; then
  # Staple the bundle BEFORE tarring it: the auto-updater swaps the .app with
  # no dmg involved, so the tarball copy must carry its own ticket to pass
  # Gatekeeper offline.
  ZIP="$OUT_DIR/cypher-notarize.zip"
  ditto -c -k --keepParent "$APP" "$ZIP"
  notarize "$ZIP"
  rm -f "$ZIP"
  xcrun stapler staple "$APP"
fi

# The auto-updater artifact.
tar -czf "$APP_TARBALL" -C "$OUT_DIR" Cypher.app
echo "packaged: $APP_TARBALL"

# The dmg presents the classic drag-into-Applications layout over the
# ascii-hands artwork (committed renders from scripts/dmg-background.py).
# dmgbuild writes the .DS_Store (background, icon view, icon positions)
# directly — no Finder scripting, so it also works on headless CI runners.
python3 -c 'import dmgbuild' 2>/dev/null ||
  python3 -m pip install --quiet --user dmgbuild 2>/dev/null ||
  python3 -m pip install --quiet --user --break-system-packages dmgbuild

# Pair the 1x/2x background renders into a hidpi tiff so the artwork stays
# crisp on retina displays.
BG_TIFF="$OUT_DIR/dmg-background.tiff"
tiffutil -cathidpicheck "$ROOT/packaging/macos/dmg-background.png" \
  "$ROOT/packaging/macos/dmg-background@2x.png" -out "$BG_TIFF" >/dev/null 2>&1

APP="$APP" DMG="$DMG" BG_TIFF="$BG_TIFF" python3 - <<'PY'
import os
import dmgbuild

app = os.environ["APP"]
dmgbuild.build_dmg(
    filename=os.environ["DMG"],
    volume_name="Cypher",
    settings={
        "format": "UDZO",
        "files": [app],
        "symlinks": {"Applications": "/Applications"},
        "icon": os.path.join(app, "Contents/Resources/AppIcon.icns"),
        "background": os.environ["BG_TIFF"],
        "show_status_bar": False,
        "show_tab_view": False,
        "show_toolbar": False,
        "show_pathbar": False,
        "show_sidebar": False,
        "default_view": "icon-view",
        # Window and icon geometry must match scripts/dmg-background.py.
        "window_rect": ((200, 120), (660, 400)),
        "icon_size": 104,
        "text_size": 12,
        "icon_locations": {"Cypher.app": (165, 195), "Applications": (495, 195)},
    },
)
PY
rm -f "$BG_TIFF"
if $NOTARIZE; then
  notarize "$DMG"
  xcrun stapler staple "$DMG"
fi
echo "packaged: $DMG"

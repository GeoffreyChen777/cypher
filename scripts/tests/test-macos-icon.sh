#!/usr/bin/env bash
# Local/CI macOS icon regression coverage; does not build Rust, sign, launch, or publish.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/cypher-icon-test.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT

# 1. Canonical Icon Composer bundles must stay byte-identical across macOS and iOS.
diff -ru packaging/AppIcon.icon apps/ios/Cypher/AppIcon.icon

# 2. Cross-platform invariants: icon.json schema/fills, Info.plist icon keys,
#    packaging/cypher.png format/alpha, and iOS CypherAppIcon.imageset parity.
python3 -m unittest scripts/ci/test_app_icon.py

# 3. Exercise the actual macOS actool icon packaging path into an isolated dir
#    (including spaces in the output path to verify quoting).
resources="$scratch/Cypher resources"
bash scripts/package-macos.sh --icon-only "$resources"
test -f "$resources/Assets.car"
test -f "$resources/AppIcon.icns"

# 4. Verify compiled Assets.car contains macOS 26 Liquid Glass IconImageStack
#    (Aqua, DarkAqua, Tintable), IconGroup AppIcon/Cypher, Vector layers
#    Human/Agents, and macOS 12–15 Icon Image up to 1024×1024.
assetutil --info "$resources/Assets.car" >"$scratch/assets.json"
python3 - "$scratch/assets.json" <<'PY'
import json
import sys
from pathlib import Path

entries = json.loads(Path(sys.argv[1]).read_text())
assert isinstance(entries, list) and len(entries) > 1, "empty Assets.car"
header = entries[0]
assert header.get("Platform") == "macosx", f"unexpected platform: {header.get('Platform')!r}"

items = entries[1:]

stack_appearances = {
    item.get("Appearance")
    for item in items
    if item.get("AssetType") == "IconImageStack" and item.get("Name") == "AppIcon"
}
expected_appearances = {
    "NSAppearanceNameAqua",
    "NSAppearanceNameDarkAqua",
    "ISAppearanceTintable",
}
assert expected_appearances.issubset(stack_appearances), (
    f"missing IconImageStack appearances: got {sorted(stack_appearances)}"
)

group_appearances = {
    item.get("Appearance")
    for item in items
    if item.get("AssetType") == "IconGroup" and item.get("Name") == "AppIcon/Cypher"
}
assert expected_appearances.issubset(group_appearances), (
    f"missing IconGroup AppIcon/Cypher appearances: got {sorted(group_appearances)}"
)

vectors = {
    item.get("Name")
    for item in items
    if item.get("AssetType") == "Vector"
}
for required in ("AppIcon_Assets/Human", "AppIcon_Assets/Agents"):
    assert required in vectors, f"missing Vector layer {required}: got {sorted(vectors)}"

icon_sizes = {
    (item.get("PixelWidth"), item.get("PixelHeight"))
    for item in items
    if item.get("AssetType") == "Icon Image" and item.get("Name") == "AppIcon"
}
assert (1024, 1024) in icon_sizes, f"missing 1024x1024 Icon Image fallback: got {sorted(icon_sizes)}"
print(
    f"Assets.car verified: IconImageStack={sorted(stack_appearances)}, "
    f"Vectors={sorted(vectors)}, IconImageSizes={sorted(icon_sizes)}"
)
PY

# 5. Verify compiled AppIcon.icns unpacks cleanly into valid PNG representations.
iconutil -c iconset "$resources/AppIcon.icns" -o "$scratch/extracted.iconset"
python3 - "$scratch/extracted.iconset" <<'PY'
from pathlib import Path
import re
import struct
import sys

root = Path(sys.argv[1])
files = sorted(p for p in root.iterdir() if p.is_file())
assert files, "empty extracted iconset"
pattern = re.compile(r"^icon_(\d+)x(\d+)(@2x)?\.png$")
found = set()
for path in files:
    match = pattern.match(path.name)
    assert match, f"unexpected iconset file: {path.name}"
    w_pt, h_pt, retina = int(match.group(1)), int(match.group(2)), bool(match.group(3))
    assert w_pt == h_pt, path.name
    expected_px = w_pt * (2 if retina else 1)
    with path.open("rb") as handle:
        header = handle.read(24)
    assert header[:8] == b"\x89PNG\r\n\x1a\n" and header[12:16] == b"IHDR", path.name
    actual_px = struct.unpack(">II", header[16:24])
    assert actual_px == (expected_px, expected_px), f"{path.name}: {actual_px} != {expected_px}"
    found.add(path.name)

required = {"icon_16x16.png", "icon_16x16@2x.png", "icon_128x128.png", "icon_128x128@2x.png"}
assert required.issubset(found), f"missing expected icns sizes: {sorted(required - found)}"
print(f"AppIcon.icns verified: {len(found)} valid PNG representations ({', '.join(sorted(found))}).")
PY

echo "macOS icon regressions passed."

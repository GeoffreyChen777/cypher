"""Cross-platform invariants for the canonical Icon Composer bundles and brand PNGs.

Runs on Linux (Repo checks) as well as macOS so drift between macOS and iOS
icon bundles, invalid icon.json schema keys, Info.plist icon keys, or broken
in-app PNG assets are caught even on single-platform PRs.
"""

import json
from pathlib import Path
import plistlib
import struct
import unittest
import zlib

ROOT = Path(__file__).resolve().parents[2]
MACOS_ICON = ROOT / "packaging/AppIcon.icon"
IOS_ICON = ROOT / "apps/ios/Cypher/AppIcon.icon"
MACOS_INFO_PLIST = ROOT / "packaging/macos/Info.plist"
SHARED_PNG = ROOT / "packaging/cypher.png"
IOS_IMAGESET = ROOT / "apps/ios/Cypher/Assets.xcassets/CypherAppIcon.imageset"


def _decode_rgba_png(path: Path):
    """Pure-stdlib RGBA PNG reader returning (width, height, chunks, alpha_rows)."""
    data = path.read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise AssertionError(f"{path}: invalid PNG signature")
    pos = 8
    chunks = {}
    idat = bytearray()
    while pos < len(data):
        length = struct.unpack(">I", data[pos : pos + 4])[0]
        kind = data[pos + 4 : pos + 8]
        payload = data[pos + 8 : pos + 8 + length]
        if kind == b"IDAT":
            idat.extend(payload)
        else:
            chunks[kind] = payload
        pos += 12 + length

    width, height, bit_depth, color_type, compression, filter_method, interlace = (
        struct.unpack(">IIBBBBB", chunks[b"IHDR"])
    )
    if (bit_depth, color_type, compression, filter_method, interlace) != (8, 6, 0, 0, 0):
        raise AssertionError(
            f"{path}: expected 8-bit non-interlaced RGBA PNG, got "
            f"bit_depth={bit_depth} color_type={color_type} interlace={interlace}"
        )

    raw = zlib.decompress(bytes(idat))
    stride = width * 4
    prev = bytearray(stride)
    alpha_rows = []
    idx = 0
    for _ in range(height):
        ftype = raw[idx]
        idx += 1
        row = bytearray(raw[idx : idx + stride])
        idx += stride
        if ftype == 1:
            for i in range(4, stride):
                row[i] = (row[i] + row[i - 4]) & 0xFF
        elif ftype == 2:
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(stride):
                left = row[i - 4] if i >= 4 else 0
                row[i] = (row[i] + ((left + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(stride):
                a = row[i - 4] if i >= 4 else 0
                b = prev[i]
                c = prev[i - 4] if i >= 4 else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                row[i] = (row[i] + pr) & 0xFF
        elif ftype != 0:
            raise AssertionError(f"{path}: unsupported PNG filter type {ftype}")
        prev = row
        alpha_rows.append(bytes(row[3::4]))

    return width, height, chunks, alpha_rows


def _opaque_bbox(alpha_rows):
    xs = []
    ys = []
    for y, row in enumerate(alpha_rows):
        if 255 in row:
            ys.append(y)
            first = row.index(255)
            last = len(row) - 1 - row[::-1].index(255)
            xs.append(first)
            xs.append(last)
    if not xs:
        return None
    return (min(xs), min(ys), max(xs) + 1, max(ys) + 1)


def _tree_files(root: Path):
    return {
        p.relative_to(root).as_posix(): p.read_bytes()
        for p in sorted(root.rglob("*"))
        if p.is_file()
    }


def _spec_map(entries):
    return {entry.get("appearance", "default"): entry.get("value") for entry in entries}


class AppIconTests(unittest.TestCase):
    def test_macos_and_ios_icon_composer_bundles_are_byte_identical(self):
        self.assertTrue(MACOS_ICON.is_dir(), "missing packaging/AppIcon.icon")
        self.assertTrue(IOS_ICON.is_dir(), "missing apps/ios/Cypher/AppIcon.icon")
        macos_files = _tree_files(MACOS_ICON)
        ios_files = _tree_files(IOS_ICON)
        self.assertEqual(set(macos_files), {"icon.json", "Assets/Human.svg", "Assets/Agents.svg"})
        self.assertEqual(macos_files, ios_files)

    def test_icon_json_schema_and_appearance_invariants(self):
        doc = json.loads((MACOS_ICON / "icon.json").read_text())

        # Regression: Xcode actool/ictool fails decoding with exit 255 if present.
        self.assertNotIn("color-space-for-untagged-svg-colors", doc)
        self.assertEqual(doc.get("supported-platforms"), {"squares": "shared"})

        root_fills = _spec_map(doc["fill-specializations"])
        self.assertEqual(
            root_fills,
            {
                "default": {
                    "linear-gradient": [
                        "srgb:1.00000,1.00000,1.00000,1.00000",
                        "srgb:0.90196,0.87843,0.83922,1.00000",
                    ]
                },
                "dark": {
                    "linear-gradient": [
                        "srgb:0.16863,0.16863,0.19608,1.00000",
                        "srgb:0.06275,0.06275,0.07451,1.00000",
                    ]
                },
                "tinted": "automatic",
            },
        )

        groups = doc["groups"]
        self.assertEqual(len(groups), 1)
        group = groups[0]
        self.assertEqual(group["name"], "Cypher")
        self.assertEqual(group["lighting"], "individual")
        self.assertNotIn("shadow", group)
        self.assertEqual(
            _spec_map(group["shadow-specializations"]),
            {
                "default": {"kind": "neutral", "opacity": 0.78},
                "tinted": {"kind": "neutral", "opacity": 0.35},
            },
        )
        self.assertIs(group["specular"], True)
        self.assertEqual(group["translucency"], {"enabled": False, "value": 0.1})

        layers = {layer["name"]: layer for layer in group["layers"]}
        self.assertEqual(list(layers), ["Human", "Agents"])

        expected_layers = {
            "Human": {
                "image": "Human.svg",
                "default": {
                    "linear-gradient": [
                        "srgb:0.22745,0.22745,0.24706,1.00000",
                        "srgb:0.10588,0.10588,0.11765,1.00000",
                    ]
                },
                "dark": {
                    "linear-gradient": [
                        "srgb:1.00000,1.00000,1.00000,1.00000",
                        "srgb:0.90196,0.88627,0.86275,1.00000",
                    ]
                },
                "tinted": {"solid": "extended-gray:0.95000,1.00000"},
            },
            "Agents": {
                "image": "Agents.svg",
                "default": {
                    "linear-gradient": [
                        "srgb:0.69020,0.67059,0.65490,1.00000",
                        "srgb:0.53725,0.52157,0.50588,1.00000",
                    ]
                },
                "dark": {
                    "linear-gradient": [
                        "srgb:0.73725,0.73333,0.75686,1.00000",
                        "srgb:0.55686,0.55294,0.58039,1.00000",
                    ]
                },
                "tinted": {"solid": "extended-gray:0.55000,1.00000"},
            },
        }
        for name, expected in expected_layers.items():
            layer = layers[name]
            self.assertEqual(layer["image-name"], expected["image"])
            self.assertIs(layer["glass"], True)
            self.assertEqual(layer["opacity"], 1)
            fills = _spec_map(layer["fill-specializations"])
            self.assertEqual(
                fills,
                {
                    "default": expected["default"],
                    "dark": expected["dark"],
                    "tinted": expected["tinted"],
                },
            )
            svg_path = MACOS_ICON / "Assets" / expected["image"]
            self.assertTrue(svg_path.is_file(), svg_path)
            svg_text = svg_path.read_text()
            self.assertIn("<svg", svg_text)
            self.assertIn('viewBox="0 0 1024 1024"', svg_text)

    def test_macos_info_plist_icon_keys(self):
        info = plistlib.loads(MACOS_INFO_PLIST.read_bytes())
        self.assertEqual(info.get("CFBundleIconName"), "AppIcon")
        self.assertEqual(info.get("CFBundleIconFile"), "AppIcon")

    def test_legacy_icon_files_are_removed(self):
        for obsolete in (
            "packaging/macos/icon-1024.png",
            "scripts/macos-icon.swift",
            "scripts/ios-icon.swift",
            "apps/ios/Cypher/Assets.xcassets/AppIcon.appiconset",
        ):
            self.assertFalse((ROOT / obsolete).exists(), f"obsolete icon artifact remains: {obsolete}")

    def test_shared_and_ios_in_app_brand_pngs(self):
        contents = json.loads((IOS_IMAGESET / "Contents.json").read_text())
        images = contents["images"]
        light_entries = [img for img in images if not img.get("appearances")]
        dark_entries = [
            img
            for img in images
            if img.get("appearances") == [{"appearance": "luminosity", "value": "dark"}]
        ]
        self.assertEqual(len(light_entries), 1)
        self.assertEqual(len(dark_entries), 1)

        light_path = IOS_IMAGESET / light_entries[0]["filename"]
        dark_path = IOS_IMAGESET / dark_entries[0]["filename"]
        self.assertEqual(light_path.name, "CypherAppIcon.png")
        self.assertEqual(dark_path.name, "CypherAppIcon-Dark.png")
        self.assertTrue(SHARED_PNG.is_file())
        self.assertTrue(light_path.is_file())
        self.assertTrue(dark_path.is_file())
        self.assertEqual(SHARED_PNG.read_bytes(), light_path.read_bytes())

        bboxes = {}
        for label, path in (("light", SHARED_PNG), ("dark", dark_path)):
            with self.subTest(variant=label, path=path.name):
                width, height, chunks, alpha_rows = _decode_rgba_png(path)
                self.assertEqual((width, height), (1024, 1024))
                self.assertIn(b"sRGB", chunks, f"{path} missing sRGB chunk")

                # Interior face must be strictly opaque (alpha == 255).
                interior_non255 = sum(
                    1 for y in range(250, 774) for a in alpha_rows[y][250:774] if a != 255
                )
                self.assertEqual(interior_non255, 0, f"{path} has translucent interior pixels")

                # Outer padding margin must be strictly transparent (alpha == 0).
                border_nonzero = 0
                for y in range(1024):
                    if y < 48 or y >= 976:
                        border_nonzero += sum(1 for a in alpha_rows[y] if a != 0)
                    else:
                        border_nonzero += sum(1 for a in alpha_rows[y][:48] if a != 0)
                        border_nonzero += sum(1 for a in alpha_rows[y][976:] if a != 0)
                self.assertEqual(border_nonzero, 0, f"{path} has opaque pixels in outer margin")

                bbox = _opaque_bbox(alpha_rows)
                self.assertEqual(bbox, (100, 100, 924, 924))
                bboxes[label] = bbox

        # Light and Dark must frame at identical bounds so switching appearance never jumps.
        self.assertEqual(bboxes["light"], bboxes["dark"])


if __name__ == "__main__":
    unittest.main()

# Packaging

Inputs for the release packaging scripts: `AppIcon.icon/` (the canonical Apple
Icon Composer bundle, kept byte-identical with `apps/ios/Cypher/AppIcon.icon/`),
`cypher.png` (the shared 1024×1024 brand PNG, also embedded by `crates/ui`), and
`macos/` (the `Info.plist` template and the dmg background).

## Linux

```sh
scripts/package-linux.sh            # release build (thin LTO, stripped)
PROFILE=debug scripts/package-linux.sh   # fast smoke package
```

Produces `target/package/cypher-<version>-linux-<arch>.tar.gz` containing:

- `cypher` — the headless CLI/engine binary (`--no-default-features`; no GPUI/X11/Wayland linkage)
- `install.sh` — installs the binary as `~/.local/bin/cypher` and runs `cypher setup`
  when a terminal is attached

The updater and `install.sh` still accept older archives that also carried a
desktop entry and icon; current packages ship only the two files above.

Release Linux packages are built inside Ubuntu 20.04 and guarded to import no
GLIBC symbol newer than 2.31. Run `scripts/check-linux-abi.sh <binary>` when
auditing a candidate outside the release workflow.

The release profile in the root `Cargo.toml` sets `lto = "thin"` and
`strip = "symbols"` for distribution builds.

## macOS

```sh
scripts/package-macos.sh    # → target/package/cypher-<version>-macos-<arch>.dmg
```

Builds the release binary on a macOS host (gpui needs Metal; no cross-build
from Linux), assembles `Cypher.app` (`packaging/macos/Info.plist` + compiled
`Assets.car` and `AppIcon.icns`), signs it
(ad-hoc unless `CODESIGN_IDENTITY` names a Developer ID), notarizes and staples
when `NOTARY_KEY_PATH`/`NOTARY_KEY_ID`/`NOTARY_ISSUER_ID` are set, and wraps it
in a dmg. The auto-update tarball contains `Cypher.app`. CI runs this on
`cypher-macos-v<version>-b<build>` tags (`.github/workflows/release-macos.yml`).

### Icon

The bundle icon is compiled from `packaging/AppIcon.icon/` (Apple Icon Composer
format, kept byte-identical with `apps/ios/Cypher/AppIcon.icon/`). It defines
the Liquid Glass vector layers (`Human.svg` and `Agents.svg`) with explicit
Light, Dark, and monochrome Tinted/Clear specializations so macOS 26 renders
native Liquid Glass across all appearances without a gray backplate.

`scripts/package-macos.sh` runs Xcode's `actool` against
`packaging/AppIcon.icon/` (`--app-icon AppIcon --minimum-deployment-target 12.0`),
writing both `Contents/Resources/Assets.car` (macOS 26 `IconImageStack` plus
macOS 12–15 `Icon Image` renditions up to 1024×1024) and
`Contents/Resources/AppIcon.icns` (referenced by `Info.plist` via
`CFBundleIconName = AppIcon` and `CFBundleIconFile = AppIcon`, and used as the
DMG volume icon).

`packaging/cypher.png` is the shared 1024×1024 sRGB RGBA brand PNG (the
Cypher-Soft Light squircle framed at 824×824 with a clean opaque face and soft
drop shadow), embedded by `crates/ui` for in-app cards and shown in `README.md`.

To compile or verify just the icon resources without rebuilding Rust, touching
an existing app, or signing:

```sh
bash scripts/package-macos.sh --icon-only /tmp/cypher-icon-resources
bash scripts/tests/test-macos-icon.sh
```

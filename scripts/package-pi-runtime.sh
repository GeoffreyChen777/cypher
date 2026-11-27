#!/usr/bin/env bash
# Build the small-app / on-demand Pi Runtime artifact.
#
# The archive is deliberately separate from Cypher.app. It is downloaded on
# first use, checksum-verified, extracted under the Cypher data directory, and
# never touches the user's system Pi or ~/.pi.
#
# Usage:
#   scripts/package-pi-runtime.sh
#
# Optional:
#   PI_RUNTIME_VERSION=1.0.1.4
#   OUT_DIR=target/package

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
SPEC="$ROOT/pi-runtime"
OUT_DIR="${OUT_DIR:-$ROOT/target/package}"
# npm 11 can mistake a symlinked prefix (/tmp -> /private/tmp on macOS)
# for an extra root dependency and reject an otherwise valid lockfile.
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd -P)"

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) PLATFORM="macos-arm64"; ESBUILD="@esbuild/darwin-arm64" ;;
  Linux-x86_64) PLATFORM="linux-x86_64"; ESBUILD="@esbuild/linux-x64" ;;
  Linux-aarch64) PLATFORM="linux-aarch64"; ESBUILD="@esbuild/linux-arm64" ;;
  *) echo "unsupported Pi Runtime platform: $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

RELEASE="$SPEC/release.json"
RUNTIME_VERSION="${PI_RUNTIME_VERSION:-$(node -p "require(process.argv[1]).version" "$RELEASE")}"
[[ "$RUNTIME_VERSION" =~ ^[0-9]+(\.[0-9]+)*$ ]] || {
  echo "invalid PI_RUNTIME_VERSION" >&2; exit 1
}
MINIMUM_CYPHER_VERSION="$(node -p "require(process.argv[1]).minimumCypherVersion" "$RELEASE")"
NODE_VERSION="$(node -p "require(process.argv[1]).nodeVersion" "$RELEASE")"
test "$(node -p 'process.versions.node')" = "$NODE_VERSION" || {
  echo "Pi Runtime requires Node $NODE_VERSION" >&2; exit 1
}
NAME="cypher-pi-runtime-$RUNTIME_VERSION-$PLATFORM"
STAGE="$OUT_DIR/$NAME"
ARCHIVE="$OUT_DIR/$NAME.tar.gz"
META="$OUT_DIR/$NAME.json"

rm -rf "$STAGE" "$ARCHIVE" "$META"
mkdir -p \
  "$STAGE/bin" \
  "$STAGE/node/lib/node_modules" \
  "$STAGE/npm" \
  "$STAGE/defaults" \
  "$STAGE/extensions"
cp "$SPEC/extensions/cypher-provider-auth.ts" "$STAGE/extensions/"
cp "$SPEC/extensions/cypher-translation.ts" "$STAGE/extensions/"
cp "$SPEC/extensions/cypher-fast-mode.ts" "$STAGE/extensions/"
cp "$SPEC/extensions/cypher-codemode.ts" "$STAGE/extensions/"
cp "$SPEC/extensions/cypher-permissions.ts" "$STAGE/extensions/"
cp "$SPEC/extensions/cypher-file-references.ts" "$STAGE/extensions/"
# The permission library, runtime-neutral: the Pi extension imports it from
# `../policy/`, beside `extensions/` as in the source tree.
mkdir -p "$STAGE/policy"
cp "$SPEC"/policy/*.ts "$STAGE/policy/"
# The shared tool module (docs/design/runtimes.md §6.1): the checked file and
# shell tools, defined once, and their Pi adapter; the extension imports them
# from `../tools/`. Only the modules ship (not the snapshot helper or tests).
mkdir -p "$STAGE/tools"
cp "$SPEC"/tools/*.ts "$STAGE/tools/"
# Translation and Fast mode, one module for both runtimes (docs/design/runtimes.md
# §7.1): the Pi extensions and the Claude driver import them from `../features/`.
mkdir -p "$STAGE/features"
cp "$SPEC"/features/*.ts "$STAGE/features/"
# tools/subagent.ts drives the engine's child chats through the same module the
# pi-agent-squad cypher-host patch installs (node builtins only), at the same
# relative path as in the source tree.
mkdir -p "$STAGE/patches/pi-agent-squad-cypher-host"
cp "$SPEC/patches/pi-agent-squad-cypher-host/cypher-host.ts" "$STAGE/patches/pi-agent-squad-cypher-host/"
# The Claude runtime's driver (docs/design/runtimes.md §2, §3): the engine spawns
# `node <runtime>/claude-driver/main.mjs`; the bundle's Node strips the types of
# its TypeScript modules (and of policy/ and tools/) as they are, and its bare
# imports (the Agent SDK, zod, Pi's tool factories) resolve from `npm/`.
# `models.json` is the runtime's model list, which the engine reads (§15.14).
mkdir -p "$STAGE/claude-driver"
cp "$SPEC"/claude-driver/*.ts "$SPEC/claude-driver/main.mjs" "$SPEC/claude-driver/package.json" \
  "$SPEC/claude-driver/models.json" "$STAGE/claude-driver/"
# Desktops up to 0.4.10 write a chat's live permission level only when the
# Runtime has `extensions/cypher-permissions/level.ts` (harness spawn.rs
# `follows_live_levels`), the library's old place. Keep that file, as a
# re-export of the moved module, so they keep doing so.
mkdir -p "$STAGE/extensions/cypher-permissions"
printf '%s\n' \
  '// The permission library moved to ../../policy/; this file only tells older' \
  '// desktops that the Runtime follows live levels (harness spawn.rs follows_live_levels).' \
  'export * from "../../policy/level.ts";' \
  > "$STAGE/extensions/cypher-permissions/level.ts"
cp "$SPEC/provider-service.mjs" "$STAGE/"

# A private production dependency tree: Pi and every Cypher-curated extension
# are exact-version locked. npm runs only at build time, never on first launch.
cp "$SPEC/package.json" "$SPEC/package-lock.json" "$SPEC/.npmrc" "$STAGE/npm/"
npm ci --prefix "$STAGE/npm" --omit=dev --ignore-scripts

# pi-agent-squad runs each subagent as its own hidden child process, so the
# Subagents inspector had nothing to open. Route its runs through the engine's
# child-chat bridge instead (see the patch header). Missing anchors fail the
# build on purpose.
node "$SPEC/patches/pi-agent-squad-cypher-host.mjs" \
  "$STAGE/npm/node_modules/pi-agent-squad"

# pi-agent-squad replaced the whole system prompt to add its orchestrator
# prompt (or the delegation guard), and pi-claude-bridge forwards none of a
# replaced prompt, so /orchestrate did nothing on Claude. Append through Pi's
# prompt options instead (see the patch header). Missing anchors fail the build
# on purpose.
node "$SPEC/patches/pi-agent-squad-prompt-options.mjs" \
  "$STAGE/npm/node_modules/pi-agent-squad"

# A subagent's `--tools` allowlist dropped the permission extension's
# request_permission, which every file-tool denial tells the agent to call. Add
# it beside the file tools (see the patch header). Missing anchors fail the
# build on purpose.
node "$SPEC/patches/pi-agent-squad-permission-tool.mjs" \
  "$STAGE/npm/node_modules/pi-agent-squad"

# A subagent's model and thinking level came only from its agent file, so the
# orchestrating model could not choose either for one task. The `subagent`
# tool now takes per-run `model` and `thinking` (see the patch header).
# Missing anchors fail the build on purpose.
node "$SPEC/patches/pi-agent-squad-model-options.mjs" \
  "$STAGE/npm/node_modules/pi-agent-squad"

# Cypher labels each answer with the model that wrote it. pi-ai's Responses
# stream and pi-claude-bridge never recorded the model the provider says
# answered (`responseModel`), so a substituted model was invisible there (see
# the patch headers). Missing anchors fail the build on purpose.
node "$SPEC/patches/pi-ai-response-model.mjs" \
  "$STAGE/npm/node_modules/@earendil-works/pi-ai"
node "$SPEC/patches/pi-claude-bridge-response-model.mjs" \
  "$STAGE/npm/node_modules/pi-claude-bridge"

# Pi walked from the cwd up to `/`, loading every ancestor's AGENTS.md /
# CLAUDE.md, and Claude Code still read every ancestor's CLAUDE.local.md. Load
# the cwd's only, on both routes (see the patch headers). Missing anchors fail
# the build on purpose.
node "$SPEC/patches/pi-coding-agent-cwd-context-files.mjs" \
  "$STAGE/npm/node_modules/@earendil-works/pi-coding-agent"
node "$SPEC/patches/pi-claude-bridge-context-files.mjs" \
  "$STAGE/npm/node_modules/pi-claude-bridge"

# pi-claude-bridge tracked its Claude Code sessions in memory only, so every pi
# restart left the previous session JSONL in ~/.claude/projects. It now deletes
# the ones it created at exit and sweeps a killed process's (see the patch
# header). Missing anchors fail the build on purpose.
node "$SPEC/patches/pi-claude-bridge-session-cleanup.mjs" \
  "$STAGE/npm/node_modules/pi-claude-bridge"

# A Claude model could not use Claude Code's own WebSearch: the bridge runs
# Claude Code without builtin tools and pi-web-search has no claude-bridge API.
# The bridge now runs a WebSearch-only one-off query, and pi-web-search uses it
# when the pinned search model is a Claude Code one (see the patch headers).
# Missing anchors fail the build on purpose.
node "$SPEC/patches/pi-claude-bridge-web-search.mjs" \
  "$STAGE/npm/node_modules/pi-claude-bridge"
node "$SPEC/patches/pi-web-search-claude-code.mjs" \
  "$STAGE/npm/node_modules/pi-web-search"

# The permission extension runs ripgrep (behind `grep`) inside Landstrip and
# checks apply_patch's file access at the operation (see the patch headers).
# Missing anchors fail the build on purpose.
node "$SPEC/patches/pi-coding-agent-grep-spawn-hook.mjs" \
  "$STAGE/npm/node_modules/@earendil-works/pi-coding-agent"
node "$SPEC/patches/pi-codex-tools-permissions.mjs" \
  "$STAGE/npm/node_modules/pi-codex-tools"

# Keep only this artifact's native esbuild binary. Pi's shrinkwrap currently
# brings every platform package into some npm layouts (~285 MB uncompressed).
keep="${ESBUILD#@esbuild/}"
find "$STAGE/npm/node_modules" -type d -name '@esbuild' -print0 |
  while IFS= read -r -d '' esbuild_dir; do
    find "$esbuild_dir" -mindepth 1 -maxdepth 1 -type d \
      ! -name "$keep" -exec rm -rf {} +
  done

# Clipboard optional dependencies receive the same target-only pruning.
case "$PLATFORM" in
  macos-arm64) clipboard_keep='clipboard-darwin-arm64|clipboard-darwin-universal' ;;
  linux-x86_64) clipboard_keep='clipboard-linux-x64-gnu|clipboard-linux-x64-musl' ;;
  linux-aarch64) clipboard_keep='clipboard-linux-arm64-gnu|clipboard-linux-arm64-musl' ;;
esac
find "$STAGE/npm/node_modules" -type d -name '@mariozechner' -print0 |
  while IFS= read -r -d '' mario_dir; do
    find "$mario_dir" -mindepth 1 -maxdepth 1 -type d -name 'clipboard-*' |
      while read -r path; do
        [[ "$(basename "$path")" =~ ^($clipboard_keep)$ ]] || rm -rf "$path"
      done
  done

# Claude Agent SDK ships a native binary per OS/arch. Keep this artifact's.
case "$PLATFORM" in
  macos-arm64) sdk_keep='claude-agent-sdk-darwin-arm64' ;;
  linux-x86_64) sdk_keep='claude-agent-sdk-linux-x64|claude-agent-sdk-linux-x64-musl' ;;
  linux-aarch64) sdk_keep='claude-agent-sdk-linux-arm64|claude-agent-sdk-linux-arm64-musl' ;;
esac
find "$STAGE/npm/node_modules" -type d -name '@anthropic-ai' -print0 |
  while IFS= read -r -d '' anthropic_dir; do
    find "$anthropic_dir" -mindepth 1 -maxdepth 1 -type d -name 'claude-agent-sdk-*' |
      while read -r path; do
        [[ "$(basename "$path")" =~ ^($sdk_keep)$ ]] || rm -rf "$path"
      done
  done

# Developer-only material is useful in a system Pi install but not required by
# the managed runtime. Source maps are also omitted; production stack traces
# still contain generated file and line locations.
find "$STAGE/npm/node_modules" -type d \( -name docs -o -name examples -o -name test -o -name tests \) \
  -prune -exec rm -rf {} +
find "$STAGE/npm/node_modules" -type f \( -name '*.map' -o -name 'CHANGELOG*' \) -delete

# Pi's code stays in the locked npm tree; this stable package-root link is what
# PI_PACKAGE_DIR points at after extraction.
ln -s "npm/node_modules/@earendil-works/pi-coding-agent" "$STAGE/pi"

# Bundle the matching Node executable and npm CLI. npm remains available to
# install an explicitly requested user plugin into the isolated agent dir.
NODE_EXE="$(node -p 'process.execPath')"
NPM_ROOT="$(npm root -g)/npm"
test -x "$NODE_EXE" || { echo "node executable not found: $NODE_EXE" >&2; exit 1; }
test -d "$NPM_ROOT" || { echo "npm package root not found: $NPM_ROOT" >&2; exit 1; }
cp "$NODE_EXE" "$STAGE/bin/node"
cp -R "$NPM_ROOT" "$STAGE/node/lib/node_modules/npm"

cat >"$STAGE/bin/pi" <<'SH'
#!/usr/bin/env sh
set -eu
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
ROOT="$(dirname "$HERE")"
exec "$HERE/node" "$ROOT/pi/dist/cli.js" "$@"
SH

cat >"$STAGE/bin/npm" <<'SH'
#!/usr/bin/env sh
set -eu
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
ROOT="$(dirname "$HERE")"
exec "$HERE/node" "$ROOT/node/lib/node_modules/npm/bin/npm-cli.js" "$@"
SH
chmod 755 "$STAGE/bin/node" "$STAGE/bin/pi" "$STAGE/bin/npm"

# Activation writes stable local package paths into the persistent agent
# settings. Keep a minimal default in the archive for format validation and
# forward-compatible repair tooling.
printf '{\n  "packages": []\n}\n' >"$STAGE/defaults/settings.json"

node - "$SPEC/package.json" "$STAGE/runtime.json" "$RUNTIME_VERSION" <<'NODE'
const fs = require("fs");
const spec = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const dependencies = { ...spec.dependencies };
const piVersion = dependencies["@earendil-works/pi-coding-agent"];
// Pi itself and the Landstrip sandbox runner ship in the bundle but are not
// Pi packages: only the rest are registered as plugins. So are the Claude
// driver's own libraries (the Agent SDK and zod, imported by claude-driver/).
const DRIVER_LIBRARIES = new Set(["@anthropic-ai/claude-agent-sdk", "zod"]);
for (const name of Object.keys(dependencies)) {
  if (name.startsWith("@earendil-works/") || name.startsWith("@landstrip/") || DRIVER_LIBRARIES.has(name)) delete dependencies[name];
}
fs.writeFileSync(process.argv[3], JSON.stringify({
  version: process.argv[4],
  piVersion,
  plugins: dependencies,
}, null, 2) + "\n");
NODE

# RPC startup checks the actual curated extensions and required commands.
# --help reports success even when extensions fail; never use it as this gate.
"$STAGE/bin/node" "$ROOT/scripts/ci/pi-runtime-smoke.mjs" "$STAGE"
PI_PACKAGE_DIR="$STAGE/pi" CYPHER_PROVIDER_HELPER="$STAGE/provider-service.mjs" \
  "$STAGE/bin/node" --test "$SPEC/provider-service.test.mjs"
PI_PACKAGE_DIR="$STAGE/pi" \
  "$STAGE/bin/node" --test "$ROOT/crates/harness/src/pi/engine-client.test.mjs"
"$STAGE/bin/node" --test "$SPEC/patches/pi-agent-squad-cypher-host/cypher-host.test.mjs"
# Loads the real squad and bridge in both orders: what reaches Claude Code.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/patches/pi-agent-squad-prompt-options.staged.test.mjs"
# Runs each subagent allowlist the squad builds.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/patches/pi-agent-squad-permission-tool.staged.test.mjs"
# Calls the real `subagent` tool with a stub spawner: what each run launches with.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/patches/pi-agent-squad-model-options.staged.test.mjs"
# Feeds the patched Responses stream; loads the patched bridge.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/patches/response-model.staged.test.mjs"
# Both copies of Pi's loader skip ancestors; loads the patched bridge.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/patches/context-files.staged.test.mjs"
# Real bridge processes: exit deletes their sessions, the next one sweeps a
# killed one's, and nothing the bridge did not record is touched.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/patches/session-cleanup.staged.test.mjs"
# The pinned search model decides whether web_search runs through Claude Code;
# a stand-in replaces Claude Code itself.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/patches/web-search.staged.test.mjs"
# Language gating decides whether a message costs a translation request at all,
# so it is covered here rather than only through a live session.
"$STAGE/bin/node" --test "$SPEC/extensions/cypher-translation.test.mjs"
"$STAGE/bin/node" --test "$SPEC/extensions/cypher-fast-mode.test.mjs"
"$STAGE/bin/node" --test "$SPEC/extensions/cypher-codemode.test.mjs"
"$STAGE/bin/node" --test "$SPEC/extensions/cypher-permissions.test.mjs"
"$STAGE/bin/node" --test "$SPEC/extensions/cypher-permissions-replay.test.mjs"
"$STAGE/bin/node" --test "$SPEC/extensions/cypher-permissions-host.test.mjs"
"$STAGE/bin/node" --test "$SPEC/extensions/cypher-file-references.test.mjs"
# The file-reference instructions in a prompt the staged Pi builds.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/extensions/cypher-file-references.staged.test.mjs"
# A real Pi with the patched tools, a scripted model and the real Landstrip:
# the sandbox, the grep and apply_patch hooks and the approval dialogs.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/extensions/cypher-permissions.staged.test.mjs"
# What Pi receives from Cypher's tool extensions is byte-identical to before the
# shared tool module (fixtures/pi-registrations-4e75fcf9.json).
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/tools/pi-registrations.staged.test.mjs"
# The parity suite: every audit-replay case through the Pi adapter's tool path
# ends as protocol/vectors/policy-calls-v1.json says, and as the library alone.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/tools/policy-calls.staged.test.mjs"
# The Claude driver: its mapper against agent-events-v1.json and tool-kinds-v1.json,
# the driver against a fake query(), and the staged driver (ready from the bundle
# alone, the real SDK adapter over every tool the Claude runtime offers).
"$STAGE/bin/node" --test "$SPEC/claude-driver/mapper.test.mjs" "$SPEC/claude-driver/driver.test.mjs"
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/claude-driver/driver.staged.test.mjs"
# Translation and Fast mode on a Claude chat (§7.1): the driver against a fake query(),
# then the translation model through the staged Pi's model runtime (models.json + auth.json
# against a local gateway; a NewAPI gateway saved through the provider helper).
"$STAGE/bin/node" --test "$SPEC/claude-driver/modes.test.mjs"
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/claude-driver/models.staged.test.mjs"
# A Claude-subscription helper model on a Pi chat (its translation model, its judge) finds the
# bundle's Agent SDK beside Pi and loads it, as Node and as Pi's extension loader load it.
"$STAGE/bin/node" --test "$SPEC/features/claude-one-off.test.mjs"
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/features/claude-one-off.staged.test.mjs"
# Settings → MCP signs in through Pi's built-in `/mcp login`: the RPC dialog
# shapes and the credential key the engine reads, against a local OAuth fixture.
CYPHER_PI_RUNTIME_STAGE="$STAGE" \
  "$STAGE/bin/node" --test "$SPEC/mcp-login.staged.test.mjs"

# The archive has one root directory; the installer validates every listed
# path, then extracts with --strip-components=1.
mkdir -p "$OUT_DIR"
python3 "$ROOT/scripts/ci/deterministic-tar.py" "$STAGE" "$ARCHIVE"
# GNU stat -f can print filesystem information before returning an error for
# '%z'; concatenating that with the fallback produced NaN/null Linux sizes.
SIZE="$(node -p "require('node:fs').statSync(process.argv[1]).size" "$ARCHIVE")"
SHA="$(shasum -a 256 "$ARCHIVE" 2>/dev/null | awk '{print $1}' || sha256sum "$ARCHIVE" | awk '{print $1}')"

node - "$STAGE/runtime.json" "$META" "$PLATFORM" "$(basename "$ARCHIVE")" "$SIZE" "$SHA" "$MINIMUM_CYPHER_VERSION" <<'NODE'
const fs = require("fs");
const runtime = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const [platform, file, size, sha256, minimumCypherVersion] = process.argv.slice(4);
if (!Number.isSafeInteger(Number(size)) || Number(size) <= 0 || !/^[a-f0-9]{64}$/i.test(sha256)) {
  throw new Error("Invalid Pi Runtime size or checksum");
}
fs.writeFileSync(process.argv[3], JSON.stringify({
  ...runtime,
  minimumCypherVersion,
  files: {
    [platform]: { url: file, size: Number(size), sha256 },
  },
}, null, 2) + "\n");
NODE

rm -rf "$STAGE"
echo "packaged: $ARCHIVE"
echo "metadata: $META"

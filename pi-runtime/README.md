# Cypher Pi Runtime

Cypher does not use or modify a system Pi installation. The desktop/headless
binary downloads a platform archive from:

```text
https://edge.letscypher.app/releases/runtimes/pi/manifest.json
```

The archive contains a pinned Node executable, Pi, npm, and Cypher's curated
plugins. Settings → Providers is the primary configuration surface. `/provider`,
`/provider add`, `/login <name>`, and `/logout <name>` open that same UI without
sending a chat message. A fresh installation can configure its first provider
before any model exists. At runtime:

- immutable versions live in `<device-data>/pi-runtime/versions/<version>`;
- `current` is an atomically replaced symlink;
- mutable settings, MCP config, OAuth state, and user-installed packages live
  in `<device-data>/pi-runtime/agent`; `bundled-packages.json` there records
  which curated packages have been offered, so each newly bundled package is
  enabled exactly once (at boot or after activation, whichever engine sees it
  first) and a package the user removed afterwards stays removed;
- Pi subprocesses receive `PI_CODING_AGENT_DIR` and `PI_PACKAGE_DIR`, so
  `~/.pi` and a system `pi` executable are never consulted.

## Layout

This directory is the source of the bundle; `scripts/package-pi-runtime.sh`
builds the archive from it.

| Entry | Consumer |
| --- | --- |
| `package.json`, `package-lock.json`, `.npmrc` | `npm ci` into the stage's `npm/` by the package script; `scripts/ci/release.py` checks the published plugin set against `dependencies` (every dependency but `@earendil-works/*` and `@landstrip/*` is a Pi plugin) |
| `release.json` | Runtime version, minimum Cypher and Node versions: the package script and `scripts/ci/release.py` |
| `provider-service.mjs` | Copied to the stage root; embedded in the engine by `include_str!` in `crates/engine/src/pi/providers.rs` |
| `extensions/cypher-*.ts` | Copied to the stage's `extensions/`; the engine enables them in the agent settings (`crates/engine/src/pi/runtime.rs`) |
| `policy/` | The runtime-neutral permission library behind `extensions/cypher-permissions.ts`, copied to the stage's `policy/` (see [Permission control](../docs/design/permission-control.md) and [Runtimes](../docs/design/runtimes.md) §5); the stage also keeps `extensions/cypher-permissions/level.ts` as a re-export for desktops that look for it there |
| `patches/*.mjs` | Run by the package script against the staged `node_modules`; a missing anchor fails the build |
| `patches/lib/apply-anchors.mjs` | Shared anchor-patch mechanics for the patch scripts |
| `patches/pi-agent-squad-cypher-host/` | `cypher-host.ts` and its manifest, installed into pi-agent-squad by `patches/pi-agent-squad-cypher-host.mjs` |

## Tests

Tests sit beside the file they cover and come in two tiers:

- `*.test.mjs` need no install and no staged Runtime (the extension suites
  import their `.ts` sources through Node type stripping). `npm --prefix
  pi-runtime test` runs them; it is the `runtime` stage of `scripts/check.sh`.
- `*.staged.test.mjs` load the patched packages of a staged Runtime named by
  `CYPHER_PI_RUNTIME_STAGE`. The package script runs them against every build;
  to run them against an installed Runtime:

  ```bash
  S=~/.cypher/pi-runtime/current
  PATH="$S/bin:$PATH" CYPHER_PI_RUNTIME_STAGE="$S" npm --prefix pi-runtime run test:staged
  ```

  An installed Runtime only passes the staged suites whose patches it was
  built with.

## Context files

Pi loads `AGENTS.md` / `CLAUDE.md` from the chat's working directory only (one
file per directory, `AGENTS.md` first), after the Runtime's own
`agent/AGENTS.md` if there is one. Upstream Pi also walks every ancestor up to
`/`; `patches/pi-coding-agent-cwd-context-files.mjs` removes that walk. On
Claude, pi-claude-bridge tells Claude Code to load none of its own memory files
(`CLAUDE.md`, `AGENTS.md`, `.claude/rules`, and `CLAUDE.local.md` via
`patches/pi-claude-bridge-context-files.mjs`) and the provider path forwards
Pi's list, so the same rule holds there.
Only Claude Code's managed policy memory, which cannot be excluded, still
loads.

## Provider management

The first version supports NewAPI / OpenAI-compatible gateways using API keys.
`provider-service.mjs` uses the pinned Pi SDK's credential store and model
runtime, and the bundled NewAPI model builder. It shares the plugin's
`extension-settings/provider-newapi.json`, `auth.json`, and `models-store.json`;
it does not create a parallel credential store. Legacy NewAPI plugin commands
remain compatible. The native TUI auth bridge remains available outside RPC.

Settings expose **ChatGPT** (`openai-codex`) subscription OAuth. Sign-in runs
on the selected Runtime host, stores tokens in that host's `auth.json`, and
uses a paste-callback / device-code handoff so remote devices work. Cypher
does not open a Runtime-local browser callback for those hosts.

**Devin** (`devin`) comes from the bundled, unofficial **@buyong/pi-devin**
package, which signs in to a Devin account with OAuth and uses Devin's private
CLI APIs (Cognition may change them, and the account's terms apply). The
provider service loads that package through Pi's extension loader to reach its
provider (commands, tools and event handlers never run there), so Devin is
offered only by Runtimes that bundle it. Sign-in uses the package's manual
authorization-code flow: open the page, sign in, and paste the one-time code
shown there, which works for remote hosts too. After sign-in and on Refresh the
service fetches the account's model catalog into `models-store.json`, where Pi
sessions restore it. Unlike the other bundled packages, it is not enabled at
activation: it adds Effect and protobuf to every Pi process's startup and its
own commands, so the first successful Devin sign-in enables it in
`settings.json` (Settings → Agents can turn it off again). `/devin` (quota
and display settings) and `/devin-fusion` (lead/sidekick pair) are the
package's own commands.

**Claude** in Settings → Providers is the Claude Code CLI, via the bundled
**pi-claude-bridge** plugin (pinned from GitHub, not npm). Cypher does not ship
`claude` and no longer uses Pi's built-in Anthropic OAuth. If the host has
Claude Code installed, Runtime points the bridge at that executable; otherwise
Providers prompts to install it.

The bridge mirrors each Pi session onto a Claude Code session file in
`~/.claude/projects/<cwd>/`, but only in memory: a restarted Pi process
rebuilds the conversation under a new session id. So the bridge deletes the
session files it created when its process exits, and lists them in
`agent/claude-bridge-sessions/<pid>.json` so the next bridge to load sweeps
those of a process that was killed first
(`patches/pi-claude-bridge-session-cleanup.mjs`). It deletes only what it
recorded; your own Claude Code sessions in the same directory are untouched,
and files left by Runtimes before this change stay.

The deletion must not race the `claude` child. After an interrupt, Claude Code
still appends its interrupt records while it stops; when pi exited first, that
write recreated the deleted file as a small stub, the bridge's pointer then
named boundaries the stub lacks, and every later turn of that chat failed with
"Session boundary … is absent from the transcript" (seen 2026-11-25). So the
bridge now tracks each query's Claude Code child until it exits and lists the
live ones in the manifest. pi's shutdown waits up to 1.5 s (inside the engine's
3 s kill grace) for the children being stopped to exit. A child still running
at exit keeps the manifest in place, and the next bridge's sweep deletes the
files again once no listed child is alive (60 s at most, in case a pid was
reused). Separately, a pointer whose transcript exists but lacks an anchor the
turn relies on (a stub, a truncated or edited file, a line that no longer
parses) is handled like a missing file: the bridge drops the pointer, imports
Pi's history and logs `stale-transcript` to `agent/claude-bridge-diag.log`.
That turn runs without the prompt cache. Upstream's own unit test that expects
a malformed line to throw fails under this patch on purpose; every other
upstream unit test passes.

Claude Code stores a session's system prompt in its file on the first query
and keeps it on every resume, whatever prompt it is given. So when Pi's prompt
changes mid-chat (`/explain` or `/orchestrate on` in a running chat), the
bridge (since 0.10) rebuilds the session from Pi's history instead of
resuming it, and Claude reads the new prompt; that turn runs without the
prompt cache.

The conversation's Claude Code session cannot search: `pi-claude-bridge`
runs it without Claude Code's builtin tools, and `pi-web-search` cannot call a
`claude-bridge` API. The bundled **pi-web-search-claude-bridge** package
routes that tool through a fallback model only while a `claude-bridge/*` model
is selected (other models keep their own search). Claude → **Manage** carries
the toggle and the search model; they write
`agent/web-search-claude-bridge.json` and enable/disable the package in
`settings.json` on the selected device. Both are device-local.

The fallback may itself be a `claude-bridge/*` model: the bridge then runs a
separate one-off Claude Code query whose only tool is WebSearch (nothing from
`~/.claude` loaded, no session kept), on the Claude subscription, and
`pi-web-search` reports its answer and cited links like any native search
(`patches/pi-claude-bridge-web-search.mjs`,
`patches/pi-web-search-claude-code.mjs`). A small model such as Haiku answers
in about 20 seconds. Settings offers Claude models only when the device's
Runtime carries these patches.

The default is **Automatic** (`{"model":"auto"}`, also the shape of a missing
file): the package ranks a search-capable model from that device's own
catalog per search and mirrors its choice into
`web-search-claude-bridge.resolved.json`, which Cypher reads for display only.
Pinning one writes `{"provider","model"}`; the host refuses to enable a pin
that is not in its catalog. Cypher lists every non-Claude model, but only
models whose API supports native search can serve as the fallback — prefer
Automatic when unsure.

- Connect-and-add verifies an authenticated `/v1/models` response before saving.
- The engine sends keys through stdin, never process arguments or chat commands.
- The UI masks keys, disables copy/cut and undo for the secret field, and clears
  it on submission/dismissal. APIs never return stored keys.
- HTTPS is required except for loopback development endpoints. Redirects are
  refused and model responses are bounded; a changed URL requires a key again.
- Saved credentials and verified connectivity are distinct states. A failed
  refresh keeps the cached catalog and shows an error, not a connected badge.
- Mutations recycle idle Pi sessions and invalidate model discovery/picker caches.
  Existing chats and their selected model are not deleted or silently switched.
- The setup screen and Settings → Agents show preparation, download progress,
  and activation status. Agents progress requests use the selected device's
  identity, and the device selector remains locked until installation settles.
- Model catalogs are loaded lazily and cached per picker/device. Runtime setup
  completion and provider/package changes invalidate those caches; reopening the
  model menu retries failed loads and revalidates loaded ones behind the rows
  on screen. On the host, every Runtime activation (Settings → Install and the
  six-hourly background update alike) drops the engine's cached discovery and
  recycles parked Pi sessions, so a newly bundled provider appears without an
  engine restart. A missing-Runtime error names the chat's host
  and offers **Open Agents settings**, selecting that same device. Installing on
  the viewer does not install Runtime on a remote chat host.
- A single device selector is pinned at the top of the Settings sidebar.
  Agents, Providers, Commands and MCP form the **Device settings** group and
  follow that selection; the individual pages do not repeat the selector.
  **Client settings** (appearance, notifications, shortcuts) and **Workspace**
  (device registry, archived sessions) are separate groups, not host-scoped.
  Provider commands opened from chat select that chat's host. Every request
  binds its target before dispatch; changing devices clears forms and rejects
  late results. Commands' menu visibility remains a client preference, not a
  host permission.
- Remote provider credentials use the existing same-account authorized relay.
  HTTPS/WSS is required (loopback development is allowed); this is **not E2EE**,
  and the relay can see RPC content. Keys are not automatically synchronized or
  returned by listing APIs. Each target's Runtime remains the credential owner.

The package script runs `provider-service.test.mjs` against the staged Runtime
and a local fixture endpoint, including the full credential lifecycle and
redaction checks. No real provider credentials are needed.

## File references

Cypher's own `extensions/cypher-file-references.ts` gives every chat default
instructions for naming files: a path as inline code, relative to the working
directory, with an optional `:42` or `:42-58` line suffix and a trailing `/`
for a folder, the whole path every time. The desktop transcript turns that
shape into a chip that previews and opens the file (see
[Files](../docs/features/files.md#from-the-chat)).

The block is put in front of Pi's appended system prompt (the `<addendum>`
section) before every turn, ahead of the user's `APPEND_SYSTEM.md` text, which
it never writes. That section keeps its place when it first appears in an
older session and survives a subagent's replacement prompt, and
pi-claude-bridge forwards it to Claude Code; a custom prompt section could
replay out of order, which the bridge refuses. The text is fixed, so prompt
caching is unaffected.

## GPT Fast mode

`/fast` comes from Cypher's own `extensions/cypher-fast-mode.ts`, which
replaced the gpt-fast-pi package. While it is on, requests for GPT models get
OpenAI's `service_tier: "priority"`. A model qualifies when its provider or id
says `openai` or `gpt` and the version after `gpt` is 5.4 or later, so new
releases qualify without a change; ids without a GPT version (`o3`,
`gpt-oss-120b`, Azure deployment names) never do. It keeps gpt-fast-pi's
`gpt-fast-pi.state` session entries and `pi-gpt-fast-mode` default, so chats
keep their setting and the engine reads both for the `/` menu.

## Scripts (codemode)

`/scripts` comes from Cypher's own `extensions/cypher-codemode.ts` and turns
Pi's `codemode` tool on or off for one chat. Users see it as Scripts, the name
the transcript already gives a codemode call. It starts on in every chat, with
or without MCP servers; Pi alone would turn it on only for MCP servers with
`codemode` exposure, and the chat's setting is reasserted before every prompt
so Pi's MCP extension cannot turn it back on. With codemode off, MCP tools
that are not `direct` are reached through `tool_search`, which the extension
turns on for them. A run started with an explicit `--tools` list (a subagent)
keeps that list until the chat itself runs `/scripts`. Each toggle is a
`cypher-codemode.state` session entry, which the engine reads for the `/`
menu.

## Adding MCP servers

MCP is Pi's built-in support; the bundle no longer ships pi-mcp-adapter
(dropped in 1.0.0.2, which therefore requires Cypher 0.3.38). Open
**Settings → MCP**, select the intended device, and click **Add MCP**.
Use the HTTP or stdio form, or import JSON. Entries are added to that device's
`pi-runtime/agent/mcp.json`; existing servers and unrelated root settings are
preserved. OAuth sign-in runs Pi's `/mcp login` and stores tokens in
`agent/mcp-auth.json`. The importer rejects duplicate names and malformed
existing files rather than overwriting them. See
[MCP settings](../docs/features/mcp-settings.md).

## Updating the bundle

1. Change exact dependency versions in `package.json`.
2. Run `npm install --package-lock-only --ignore-scripts` in this directory.
   `.npmrc` sets `legacy-peer-deps=true` because curated plugins declare
   incompatible `@earendil-works/pi-ai` peer ranges. `pi-ai` and `pi-tui` are
   pinned next to Pi so plugins and `provider-service.mjs` can resolve them.
3. Update `release.json`: bump the bundle revision when its contents change,
   and explicitly set the minimum compatible Cypher and pinned Node version.
   A local-only packaging override is also available:

   ```bash
   PI_RUNTIME_VERSION=1.0.1.4 scripts/package-pi-runtime.sh
   ```

4. Test the generated archive under `target/package/`.

Tagged releases build and validate all supported platforms, upload immutable
archives first, and publish `runtimes/pi/manifest.json` only after every artifact
passes. Existing names with different content are never overwritten. Cypher checks
that manifest after startup and every six hours. Existing installations update
in staging, verify SHA-256 and `pi --version`, then switch `current`; older
version directories remain available for rollback.

See [CI/CD operations](../docs/operations/ci-cd.md) for release ordering, compatibility
gates, checksums and failed-publication retries.

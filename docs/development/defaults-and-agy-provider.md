# Defaults and Antigravity as a provider (2026-12-13)

Branch `cypher/defaults-and-agy-provider` (from origin/main `3aef8c68`), two sessions in one worktree, commit
only. Step 1: permission control on by default. Step 2: Antigravity moves from Settings → Agents to a provider
row in Settings → Providers (its own section).

## Step 1 — Permission control on by default

Owner, 2026-12-13: "Permissions 默认应该开。" A device that never saved the setting now runs with permission
control **on**. An explicit `"enabled": false` (what Settings writes when the owner turns it off) stays off.

### Why it was off, and does that still hold

- 0.3.47 / Runtime 1.1.0.2 (`d593b715`, `8a9f6424`, 2026-10-12 00:15 +0100) shipped permission control
  **always on**, with no switch.
- About 12½ hours later, `248130be` "Put permission control behind a master switch, off by default" and
  `7cc0bb03` "Runtime 1.1.0.3: permission control off by default" shipped as 0.3.48 (`c80c3b4b`,
  `docs/releases/0.3.48.md`: "Permission control is now opt-in … agents use Pi's own tools as they did before
  0.3.47: no sandboxed commands, no approval requests, and no scan of your home folder for sensitive files").
- **Neither commit message nor the release note says why.** No conversation from that day is in my history
  search (it goes back to mid-November). So the reason below is **inferred** from the next release, not
  stated anywhere. `docs/releases/0.3.49.md` (Runtime 1.1.0.4) lists what 1.1.0.2 got wrong: "SSH, `git push`
  with your keychain's credentials, `gh`, cloud CLIs, `launchctl` and other processes used to need several
  approvals per command, **or failed outright below Full access**". Commands also went **offline** whenever
  they could read a secret. Every chat also paid a **home-folder scan**. In other words, the first version
  broke ordinary work, and turning it off by default was the same-day rollback while that got fixed.
- **Does it still hold? No, not as stated.** Commands that need more than the sandbox now run outside it with
  one approval (1.1.0.4), plus command rules, the inspect list and the reviewing model. A sandboxed command
  keeps the network (0.3.49). Round 6 fixed DNS in the sandbox (the mDNSResponder socket) and the A1 and A2
  sandbox P1s. **What remains of the old cost:** the home walk still exists (`policy/discover.ts`, round 6 A3).
  Since round 6 the first compile waits at most 3 s, and a walk cut by its timeout is stored `partial`. On this
  Mac mini the walk is still cut at 60 s, so a device with a large home gets a partial index at first. That is
  bounded and not serious, so nothing is flagged at the top.

### The rule, one place per side

**Rule:** on unless the device's `permissions.json` is a JSON object whose `enabled` is the boolean `false`.
These all mean on: no file, an unreadable or non-object file, a missing `enabled`, or `null`, `"false"`, `0`
or `"yes"`. Before, only `true` was on.

- **Runtime:** `pi-runtime/policy/config.ts` `permissionControlEnabled` → `controlEnabledIn(raw)`. All three
  callers go through it: Pi's `extensions/cypher-permissions.ts`, `claude-driver/runtime.ts` and
  `agy-driver/runtime.ts`.
- **Engine:** `crates/engine/src/pi/permissions.rs` `control_enabled(root)` (used by `from_json`, so by `load`,
  Settings and `AgyStatus.permissionControl`) and `control_enabled_on(paths)`.
  - `PiPermissionSettings::default()` is now `enabled: true`, so a client that leaves the field out of
    `SetPiPermissionSettings` also gets on.
  - **Second reader fixed:** `crates/engine/src/bots/work.rs` `permission_control` read the file itself and
    treated a missing or unreadable file as **off**. It now calls `control_enabled_on`. A failed blocking
    task still fails closed (bots' tools don't run).
- **iOS:** `apps/ios/Cypher/Models/PermissionSettings.swift` `enabled` read a missing wire field as off. It now
  reads it as on (`?? true`); only a boolean `false` is off. The engine always sends the field, so this only
  matters for consistency.
- **Shared vector:** `protocol/vectors/permission-control-v1.json` has 14 cases, from "no file" to "an array is
  not an object". The Runtime runs it in `extensions/cypher-permissions.test.mjs`. The engine runs it through
  the file on disk with `load` and `control_enabled_on` (`the_master_switch_follows_the_shared_vectors`). A
  row was added to `protocol/README.md`.
- **Other readers checked:**
  - These need no change: `crates/engine/src/rpc/antigravity.rs` `permission_control` (reads `load()`),
    `crates/ui/src/settings/permissions.rs` (the snapshot), the Claude and agy drivers (`permissionControlEnabled`),
    `policy/core.ts` `migrateRules` and `editUserConfig` (they keep `enabled` as written), and engine
    `forget_rules` (only prunes rules).
  - `scripts/dev-instance.sh` and `dev-engine.sh` seed no permissions file. `scripts/dev-demo.sh --permissions`
    writes `"enabled": true` along with its demo rules; that is still valid, so it is kept.
  - **No "turn permission control on" step existed in any script or current doc to remove.** It existed only
    as a manual RPC step in past live-check reports (agy rounds, runtime-upgrade, claude-sdk-artifacts); those
    are historical records and stay as written.
- **Docs:** `docs/design/permission-control.md` (status line; the master-switch paragraph now gives the rule,
  both functions, the vector and the history), `docs/design/agent-bots.md` §"The gate", `docs/design/runtimes.md`
  (the step-4 note is marked "at the time"). Desktop Settings: only the module comment in
  `crates/ui/src/settings/permissions.rs` said "off by default". The page's copy ("Permission control is off
  …") is about the off state and is still right. No desktop UI test assumed off by default.

### Upgrade behaviour for existing installs

| The device's `permissions.json` | Before | After the new Runtime **and** desktop |
| --- | --- | --- |
| none (never opened Settings → Permissions) | off | **on** |
| exists without `enabled` (hand-written, or rules only) | off | **on** |
| `"enabled": true` | on | on |
| `"enabled": false` (the owner turned it off at some point) | off | off |
| not valid JSON | off | **on**, with Settings' existing "not valid JSON, so the defaults apply" warning |

For a device that turns on:

- **Pi and Claude chats** get the sandbox and the checks from their next run. The Runtime reads the switch when
  Pi or the driver starts, so a chat already running keeps its old state until it restarts.
- **Approvals are all `assisted`** (`DEFAULT_APPROVAL`) with no judge model configured. That means:
  - **Pi** reviews on the chat's own model.
  - **Claude** reviews on the configured judge model, else the chat's model.
  - **Antigravity** never uses agy itself as a reviewer, and the engine sends no `judgeModel`. So with no
    configured judge, every agy card says no reviewing model is set up and goes to the owner (round 6 A11,
    `de1c84bd`; covered by `agy-driver/driver.test.mjs` "A11 …", which still passes).
- **Antigravity chats now start without touching Settings.** Before, a fresh device refused them ("Antigravity
  chats need Cypher's permission control …").
- The first command of the first chat pays the home walk (≤ 3 s wait, then a partial index if the walk is cut).
- **Workspace bots with *Work directly*** used to have their shell and file tools refused on an untouched
  device ("Permission control is off on this device …"). Those tools now run, under permission control and
  the taint rule. This is a real behaviour change for workspaces, and it follows from the owner's rule.
- Where Landstrip can't sandbox (Linux without Landlock), nothing changes: control stands down and says so,
  and agy refuses, exactly as before for a device that had turned it on.

**Release order (open question below):** the two sides must ship together.

- **Old engine + new Runtime:** an untouched device runs **enforced**, but its Settings says "off". Its agy Send
  is dimmed ("needs permission control") although the driver would start, and its bots' tools stay refused.
  This fails safe, but it is confusing.
- **New engine + old Runtime:** Settings says "**on**" while the old Runtime enforces **nothing** for that
  device, and agy is refused at start. This shows protection that isn't there.

### Tests added or changed

- Runtime `extensions/cypher-permissions.test.mjs`:
  - "the master switch is on unless the user's file turns it off" (missing → on, no field → on, unreadable →
    on, `false` → off, `true` → on).
  - "the master switch follows the shared vectors".
- Runtime staged `extensions/cypher-permissions.staged.test.mjs`:
  - "on by default: with no permissions file a sensitive read still asks a human".
  - "turned off: with `enabled: false` the extension registers nothing" (was "off by default: without the
    switch …").
- Runtime staged `agy-driver/driver.staged.test.mjs`:
  - The chat-turn test now runs on a **fresh agent dir with no `permissions.json`**. This is the automated
    "fresh-data agy chat starts" check: the real driver, the real permission library, fake agy, the bundled
    gate and Cypher's MCP tools.
  - New: "with permission control turned off (`enabled: false`) the chat is refused at start".
- **Both staged tests were shown to catch the old rule.** With HEAD's `policy/config.ts` swapped into the stage,
  "on by default …" and the fresh-agent-dir agy turn FAILED (`staged agy driver: on a fresh agent dir … ✖` after
  22.8 s, waiting for `sessionStarted`). With this branch's file they pass. The stage was restored and checked
  with `cmp`.
- Engine lib `pi::permissions`:
  - `a_missing_file_reads_as_the_extension_defaults` now asserts on, including `control_enabled_on`.
  - `the_master_switch_round_trips` covers a non-boolean → on, the owner's `false` saved and read back as
    off, then on again.
  - New: `the_master_switch_follows_the_shared_vectors`.
- Engine `it` `bots::work::working_directly_gets_local_roots_a_write_level_and_a_gate`: new step "no file: on"
  (the gate answers `allow` with the file removed), beside the existing explicit `false` → refused.
- iOS `PermissionTests.testTheMasterSwitchIsOnUnlessTurnedOff`.

### Gates (`PI_MODEL` = `claude-opus-5-5`)

The Rust and iOS gates ran on the shared worktree. At the time it also held step 2's then-uncommitted
Antigravity-provider changes, which became `ade5269d` and `20244ff0`; the workspace clippy rerun was on clean
HEAD `45b4746e`. Flags: `CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0`.

| Gate | Result |
| --- | --- |
| pi-runtime `npm test` files (node 24.24.0, `--test-timeout=180000`, no install) | **854 pass / 0 fail / 0 skipped** |
| Staged suites, all 20 `*.staged.test.mjs`, against this branch's stage (`target/dap/stage`, an APFS clone of agy-round-8's stage with this checkout's Runtime sources overlaid; package-lock identical; non-test files compared by `diff -rq`) | **74 pass / 0 fail / 0 skipped** over the 20 files (incl. `cypher-permissions` 19, `agy-driver/driver` 3, `agy-driver/bash` 4, `claude-driver/driver` 5) |
| Engine lib (`-p cypher-engine --lib`) | **573 pass / 0 fail / 2 ignored** |
| Engine `it` (outside the sandbox) | **453 pass / 0 fail / 5 ignored** |
| `-p cypher-proto` | **221 pass / 0 fail** |
| `-p cypher-ui --lib` | **1402 pass / 0 fail / 1 ignored** |
| `cargo clippy --workspace --all-targets -D warnings` | first run **failed**, on step 2's then-uncommitted `crates/ui/src/pickers.rs:90` (`enum_variant_names`). Step 2 fixed it in `20244ff0`. Rerun at `45b4746e`: **pass** |
| clippy `-p cypher-ui -p cypher --features cypher/dev-capture` | **pass** |
| CI headless clippy (`--no-default-features`, the 14 headless crates, `--all-targets`) | **pass** |
| CI headless test stage (same crates, `--features cypher-sync/mock-server`, outside the sandbox) | **65 test binaries: 1985 pass / 0 fail / 13 ignored** |
| `cargo fmt --all --check` | **pass** |
| iOS CypherTests on my own simulator (`8757FE88…`, iPhone 17 Pro, iOS 27.2; created, then deleted) | **953 tests, 6 skipped, 0 failures** (`TEST SUCCEEDED`), including `testTheMasterSwitchIsOnUnlessTurnedOff` |
| `swift-format lint --strict` on the two changed Swift files | **pass**. This used Xcode 27.2, because 27.1 (`.xcode-version`) is not installed on this Mac, so `select-xcode.sh` can't select it. |
| `python3 scripts/tests/check-doc-links.py` | **pass** |

### Seen live vs only tested

- **Seen live:** a private headless engine. It was a one-shot launchd job `dev.cypher.dap-perm-default` with
  `ProcessType Interactive`, a **fresh** data dir `target/dap/live/engine`, and Runtime = this branch's stage. It
  was stopped and unloaded afterwards. Nothing in settings was touched. Results:
  - `GetPiPermissionSettings` returned `enabled: true`, status `installed: true, sandboxAvailable: true,
    implementation: seatbelt`, every approval `assisted` and `judgeModel: ""`.
  - `GetAntigravityStatus` returned `permissionControl: "on"` (agy 1.5.25, plugin connected).
  - No `permissions.json` was written. "On" comes from the rule, not from seeding.
- **Only tested, not seen live:**
  - An agy chat actually starting on that fresh instance. That needs the owner's real agy sign-in and a UI
    drive, and this brief didn't authorize using the account. The automated staged test (real driver, real
    policy, fake agy, fresh agent dir) covers the start.
  - Pi and Claude chats sandboxed on a fresh device.
  - The agy card's "no reviewing model" wording (round 6 test `A11`).
  - The desktop and iOS Settings pages showing the switch on. The page code reads the engine's `enabled`; I
    looked at none of it on screen.

### Where the brief was wrong

- "**the reviewing model is 'assisted' with no judge configured → permission cards say no reviewing model is
  set up**": true **only for Antigravity**. Pi and Claude chats with no judge model review on the chat's own
  model, so their cards show a model's review, not "no reviewing model".
- "**Remove any now-redundant 'turn permission control on' step in scripts/docs if present**": there was none in
  any script or current doc. Only past live-check reports did it by RPC, and those are history.
- "**Find WHY it was turned off**": the repo does not say why. The commit messages and release note state *what*
  changed, not why. The reason given above is inferred from the next release's notes.
- The brief lists `engine/proto defaults` and `serde #[serde(default)]` as places to check: proto has no
  permission-control type; the engine struct's `#[serde(default)]` takes `Default`, now `enabled: true`.

### Commits

- `45b4746e` Permission control on by default (code, tests, vector, design docs).
- This report section: the next commit on the branch.

Left behind (git-ignored): `target/dap/` (the stage clone, logs, and the live instance's data dir and plist; the
instance is unloaded) and `target/ios-unit-tests/` (DerivedData, about 1.2 GB; kept because step 2 may reuse
that path).

### Open questions for the owner

1. **Release order.** Ship the Runtime and the desktop together (see above). My suggestion: publish the desktop
   and Runtime in the same release and bump `minimumCypherVersion` to that desktop. Then no old engine runs the
   new rule, and the only gap left is the few minutes between the two publishes. A version bump was out of
   scope here.
2. **Workspace bots' *Work directly*** now works on untouched devices (see above). Is that wanted, or should
   bots keep needing an explicit on?
3. **No release note was written**: the release-notes folder has had no next-release draft since 0.4.12.
   Suggested line:
   "Permission control is on by default. A device that never changed it turns on; if you turned it off, it
   stays off."

## Step 2 — Antigravity as a provider

Owner, 2026-12-13, on a fresh dev app: "antigravity 不应该是个 provider 么？" Antigravity moved from
Settings → Agents to a row of Settings → Providers, next to Claude, ChatGPT and Devin. Ran 2026-12-13
23:08 – 2026-12-14 00:10 UTC. Model answering: `PI_MODEL=claude-opus-5-5`. Design note: `docs/design/antigravity.md` §10.

### What changed

- **Desktop, the row** (`crates/ui/src/settings/providers/rows.rs` `antigravity_group`, wired in
  `crates/ui/src/settings/providers.rs`): after the Claude, ChatGPT and Devin groups and before the gateways.
  It shows "Antigravity", a Beta mark, a status pill and a caption, plus a Manage button.
  - The pill (`antigravity::row_status`) names the first missing step: Not installed → Update needed → Needs
    Runtime update → Not connected → Reconnect needed → Needs sign-in → Connected (not probed yet) → Signed in.
    Its colours are the provider rows' own (`status_color`).
  - The caption (`row_detail`) reads "Antigravity · Google AI Ultra" once a signed-in probe has named the tier,
    and "Antigravity app" otherwise.
  - The row is hidden while the status loads, and on a host that has no `GetAntigravityStatus`.
  - The Connections badge now counts it too.
- **Desktop, the Manage dialog** (`providers/dialogs.rs` `render_agy_dialog`) holds what the Agents block held.
  Its body is `AntigravityControl` (`crates/ui/src/settings/antigravity.rs`, now the dialog body and no longer
  an Agents card): App (path and version), Cypher plugin with Connect / Disconnect / Reconnect, Account with
  Sign in / Sign out / Check (it probes once when it finds Antigravity on, as before), and Permission control
  with Open Permissions. The sign-in hint and errors sit under the rows.
- **Agents** (`crates/ui/src/settings/harnesses.rs`): the Antigravity block is gone. Agents keeps the Pi
  Runtime, System prompt, Goals, Message translation, Context recovery and Automatic titles.
- **Model picker:** the Antigravity group itself is unchanged. Its "isn't ready" row used to say "Turn it on
  and sign in under Settings → Agents → Antigravity" with an "Open Agents settings" button. It now names
  Settings → Providers → Antigravity, and its button, "Open Antigravity settings", opens Providers with the
  Antigravity dialog open. That goes through the new `ProviderIntent::Antigravity` and
  `PickerEvent::OpenAntigravitySettings`, which becomes `ComposerEvent::OpenProviders`.
- **iOS** (`apps/ios/Cypher/Home/ProvidersSettingsView.swift`, new): in the account menu, "Antigravity" became
  "Providers". It is a read-only page with a device picker and a "Subscriptions" section. The Antigravity row
  there (with a Beta mark, the same status and caption) leads to `AntigravityDetailView` in
  `AntigravitySettingsView.swift`: the old read-only rows, with "Status" in place of "Antigravity On/Off" and
  the plugin row showing `connectionLine`. `AntigravityStatus` gained `rowStatus`, `rowDetail` and
  `connectionLine`.
- **Shared rule:** `protocol/vectors/agy-status-lines-v1.json` gained `row`, `rowDetail` and `connection` on
  every case, plus 4 cases: turned off with the plugin still installed; connected but not checked; connected
  and signed out; a Runtime without the agy driver. That makes 11. Both cypher-ui `agy_status_line_vectors` and
  iOS `testTheSharedCases` check the new fields.
- **Copy that pointed to Agents:**
  - Changed: harness `AGY_NEEDS_SIGN_IN`, `AGY_RECONNECT` and `AGY_NOT_INSTALLED`, engine `AGY_OFF`, the
    phone's `NoticeText.antigravityTurnError` lines and the phone's sign-in hint. All now say
    Settings → Providers → Antigravity.
  - The host texts keep their opening words, so the phone's prefix match reads an old host and a new host the
    same; the iOS test now checks both.
  - Doc comments changed in `crates/rpc`, `crates/proto/src/agent.rs`, `crates/engine/src/rpc/antigravity.rs`,
    `registry.rs` and `crates/harness/src/agy/detect.rs`. Docs changed: `docs/design/antigravity.md` (§Q2,
    sign-in, new §10) and the §16 table in `docs/design/runtimes.md` (my hunk only; that file also has a
    step-1 hunk).
  - Left alone on purpose: `NEEDS_RUNTIME_UPDATE` ("Settings → Agents → Pi Runtime shows the update" is still
    right), Pi Runtime guidance in the picker, and the historical development reports.
- **Engine and RPC behaviour: unchanged.** No new field and no new RPC. `SetAntigravityEnabled`,
  `Connect/DisconnectAntigravity`, `AntigravitySignIn/Out` and `GetAntigravityStatus` are all used as before;
  only the desktop's buttons now drive the on/off flag.

### Enabled: no separate switch (decision)

The engine's `harness-prefs.json` `antigravity` flag stays. Until the owner opts in, it is what keeps Cypher
from resolving the agy slot, listing agy models or offering agy in the picker (design §9). The desktop's
**Connect** is now that opt-in:
- Connect sends `SetAntigravityEnabled {enabled: true}` when the flag is off, then `ConnectAntigravity` when the
  plugin is not `connected`.
- **Disconnect** sends `DisconnectAntigravity` and then `SetAntigravityEnabled {enabled: false}`.
- The steps stop at the first that fails or reports an error.

A separate on/off switch would only add two states, and neither is useful:
- **On but not connected:** no chat can start, because without the plugin the driver refuses
  (`AGY_RECONNECT`).
- **Connected but off:** the plugin is inert outside Cypher (§Q2), so Disconnect is the way to put it away.

While the flag is off, the dialog's plugin row and the provider row read "Not connected", whatever plugin agy
has. This matches the Claude row, which has no switch either. Sign-in is agy's own account and does not drive
the flag (a signed-out agy is "Needs sign-in", as with ChatGPT).

An existing install that is on but not connected now reads "Not connected", and Connect only installs the
plugin. One that is connected but off also reads "Not connected", and Connect only turns it on.

### Seen on screen vs only tested

These were seen on the private instance `agyprov`:
- Setup: local mode, a fresh engine dir `~/.cypher-development/local-engine-agyprov`, started only by a
  one-shot launchd job `dev.cypher.agyprov` (`target/agyprov/dev.cypher.agyprov.plist`: ProcessType
  Interactive, no KeepAlive, a no-op `cargo` shim). The Runtime is `CYPHER_PI_RUNTIME_DIR` = round 8's staged
  Runtime, **read only** (the engine writes nothing into an external runtime dir). It is the only file outside
  this worktree the rig used.
- Captures are under `target/agyprov/shots/` and are not committed.

| What | Seen |
| --- | --- |
| Providers page: the Antigravity row after Claude / ChatGPT / Devin, Beta mark, grey "Not connected" pill, caption "Antigravity app", Manage | **seen** (`s3`) |
| Manage opens "Antigravity settings": heading, Target device, App "1.5.25 · /opt/homebrew/bin/agy", Cypher plugin "Not connected · …" + Connect, Done | **seen** (`s4`) |
| Connect: the host already had plugin 1.0.2 (`plugin: connected`, checked first over `rpc_probe`), so Connect only sent `SetAntigravityEnabled{true}` to this instance's engine; the auto-probe then ran | **seen**: the dialog turned to "Signed in" with Plugin "Connected" + Disconnect, Account "Signed in · Google AI Ultra" + Sign out, Permission control "On · Cypher decides every Antigravity tool call" + Open Permissions (`s5`) |
| Row after Done: green "Signed in" pill, caption "**Antigravity · Google AI Ultra**" | **seen** (`s6`, and again after a UI restart `s9e`) |
| Settings → Agents: Pi Runtime 1.10.0.1, System prompt, Goals …, no Antigravity block | **seen** (`s7`) |
| Connections badge counts the Antigravity row (was 3 with 4 rows; fixed, rebuilt, UI restarted with the engine kept) | **seen**: "4" (`s9e`) |
| **Disconnect** | **not clicked live**, on purpose. It runs `agy plugin uninstall` on the owner's shared `~/.gemini`, which the still-running `agy-round8` instance uses. Tested only (gpui test below). |
| Sign in / Sign out, the "Check again" path, a remote device's sign-in hint | not exercised live (unchanged code paths, now in the dialog) |
| The model picker's "isn't ready" row and its "Open Antigravity settings" button | **not seen**; unit-checked text only. The button's route (`ManageAntigravity` → `OpenProviders{Antigravity}`) is not covered by a test. |
| iOS Providers page and Antigravity detail | **not seen on a phone or simulator screen**; covered by CypherTests only |

The instance was stopped (`stop all`) and its launchd job booted out at the end. Its data dirs
`~/.cypher-development/local-{engine,ui}-agyprov` are left behind: deleting them needs an `rm` outside my
scratch, so the owner can remove them. My simulator `CC8B8DFD-0623-48B3-B36C-BEBB5645DF4A` was created for
this step and deleted.

### Gates (all on this worktree; the tree also held step 1's changes at the time)

| Gate | Result |
| --- | --- |
| cypher-ui `cargo test -p cypher-ui --lib` | **1402 passed, 0 failed, 1 ignored**. New: `settings::providers::tests::the_antigravity_row_connects_and_disconnects` (gpui, against a fixture engine: the row shows Not connected, Manage opens the dialog, Connect sends `SetAntigravityEnabled true` then `ConnectAntigravity`, the probe fills "Antigravity · Google AI Ultra" and Sign out appears, Disconnect sends `DisconnectAntigravity` then `SetAntigravityEnabled false`). Also new: `settings::antigravity::tests::the_provider_row_names_the_first_missing_step` and `connect_turns_antigravity_on_and_disconnect_turns_it_off`. Extended: `agy_status_line_vectors` (row/rowDetail/connection), `settings::harnesses` (Agents draws no `agy-plugin` and sends no Antigravity RPC), and the pickers guidance test (`AGY_NOT_READY` names Providers). |
| proto + rpc `cargo test -p cypher-proto -p cypher-rpc` | 267 passed, 0 failed, 2 ignored |
| harness `cargo test -p cypher-harness --test agy` | 17 passed, 0 failed |
| engine lib `cargo test -p cypher-engine --lib` | 573 passed, 0 failed, 2 ignored |
| CI headless test stage (`scripts/check.sh` rust-test, 14 crates, `cypher-sync/mock-server`, outside the sandbox) | **1985 passed, 0 failed, 13 ignored** (engine `it` 453 / 0 / 5) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | pass, **after one fix**: the first run failed `clippy::enum_variant_names` (every `PickerEvent` variant began with "Open"); the variant became `ManageAntigravity` (`20244ff0`) |
| dev-capture clippy (`-p cypher-ui -p cypher --features cypher/dev-capture`) | pass |
| CI headless clippy (`--no-default-features`, 14 crates, `--all-targets`) | pass |
| `cargo fmt --all --check` | pass |
| iOS CypherTests on my own simulator (iPhone 17, iOS 27.2; Xcode 27.2, while `.xcode-version` pins 27.1, which this Mac mini doesn't have) | **953 run, 6 skipped, 0 failed**, including `AntigravitySettingsTests` (5, with the new `testTheProviderRowNamesTheFirstMissingStep` and the shared cases) and `AntigravityTests.testSignInStateIsAReadOnlyNote` (now also checks that an old host's Agents wording reads the same) |
| swift-format lint `--strict` on the 8 changed Swift files | pass (one line-length issue fixed before commit) |
| `python3 scripts/tests/check-doc-links.py` | "documentation links verified" |

### Where the brief was wrong

- **"move the read-only Settings → Antigravity page into its Providers list": iOS has no Providers list.** The
  phone had no provider settings at all, only an account-menu entry "Antigravity". I made the entry
  "Providers", with only Antigravity in it. Listing the Pi providers there read-only would need a new relay
  call (`ListPiProviders` is forwardable) and a shared status rule; that is left as a question below.
- **"Agents keeps the Pi Runtime and the system prompt"**: Agents also holds Goals, Message translation,
  Context recovery and Automatic titles. They stay; only the Antigravity block went.
- **"'Enabled' should follow being connected/signed in, the same way the Claude row works"**: the Claude row
  has no enabled state at all; Claude is simply there when its CLI is installed. Antigravity can't be like
  that without an engine change, because the engine's off-by-default flag is what keeps agy unlisted. So
  "follows" is done in the client: Connect and Disconnect drive the flag. Sign-in deliberately does not: it
  is agy's own account, which the owner may use outside Cypher.
- **"the composer control line" pointing to Settings → Agents**: it doesn't. The composer's control line
  (`control_line`) says permission control is needed and points to Settings → Permissions. The stale pointer
  was the **model picker's** "isn't ready" row and its "Open Agents settings" button; that is fixed.
- **"error/hint strings in the engine or driver"**: the engine and harness had four (fixed). The Node driver
  (`pi-runtime/agy-driver`) has none pointing to Agents, so no Runtime change was needed.

### Open questions for the owner

1. **iOS Providers list:** should the phone's Providers page also list Claude / ChatGPT / Devin / gateways
   read-only (one forwardable `ListPiProviders` call plus a shared status vector)? Recommendation: yes, as a
   small follow-up. Today the page holds only Antigravity.
2. **Row actions:** the Antigravity row has only Manage. ChatGPT's row offers "Sign in" directly. Should the
   Antigravity row offer Connect, or Sign in when signed out, without opening the dialog? Recommendation: keep
   Manage only while it's beta.
3. **Hosts that are on but not connected:** after this change they read "Not connected", where before they
   read on. Nothing changes for chats: those hosts could not start agy chats before either, because the
   driver refuses without the plugin.

### Commits (commit only, nothing pushed)

- `ade5269d` Antigravity is a provider: Settings → Providers row and Manage dialog, Agents block removed
- `20244ff0` the picker event renamed `ManageAntigravity` (clippy)
- the commit carrying this section of the report (see `git log -- docs/development/defaults-and-agy-provider.md`)

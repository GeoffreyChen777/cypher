# Defaults and Antigravity as a provider (2026-12-13)

Branch `cypher/defaults-and-agy-provider` (from origin/main `3aef8c68`), two sessions in one worktree, commit
only. Step 1: permission control on by default. Step 2: Antigravity moves from Settings → Agents to a provider
row in Settings → Providers (its own section).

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

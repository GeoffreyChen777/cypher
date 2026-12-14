# Antigravity fixes, step 4: the phone leg (live check 10)

Date: 2026-12-10 23:32 to 2026-12-11 00:33 UTC. Branch `cypher/antigravity-fixes`. The engine binary was built at
`18013f3b`, and the Runtime is `target/package/cypher-pi-runtime-1.5.2.8-macos-arm64` as repackaged at
`a1c59310` (agy plugin 1.0.2). Every commit between those two is Node/driver only, and the engine reads
the Runtime folder directly, so the agy turns ran the repackaged driver. Nothing in the source tree
was edited. This file is the only commit.

## Result

| Sub-check | Result | How it was established |
|---|---|---|
| Send to an agy chat from the phone | **pass** | Seen: the phone created the chat on Gemini 4 Hydrogen · Low and sent; the reply "DONE" was shown on the phone |
| Permission card shown on the phone | **pass** | Seen: card "● Writes outside the project / Write ~/.cypher-development/agy-phone-outside/allowed.txt", options Always in cypher / Once / Deny / Deny and stop |
| Allow once from the phone | **pass** | Seen: after the phone's "Once", the file was written (`yes`, 00:27 UTC) and the model replied "DONE" |
| Deny from the phone: the model answers with the reason | **pass** (N2 holds on the phone) | Seen: after the phone's "Deny", `denied.txt` was not written. The turn went on, and the model answered "Writing to `denied.txt` failed because the tool call was denied by the user via a pre-tool hook." The tool row reads "Write agy-phone-outside/denied.txt · Denied" |

Three agy turns were used, all on `gemini-4-hydrogen` with thinking Low: no paid model and no AI credits.
`ListModels{harness:antigravity}` listed only that free-tier model.

## Screenshots
All are in `~/.cypher-development/local-ui-agy-desktop/capture/`, and every one was viewed:

- `s5-phone-01-picker.png`: the model sheet, Antigravity tab, Gemini 4 Hydrogen, thinking Low.
- `s5-phone-02-typed.png`: turn 1 typed. The chip reads "Gemini 4 Hydrogen · Low" (checked in the element tree).
- `s5-phone-03-reply-no-card.png`: turn 1's reply "DONE" with no card (see the first item under "What the rig got wrong").
- `s5-phone-04-typed-allow.png` and `s5-phone-05-card-allow.png`: turn 2 and its card.
- `s5-phone-06-card-before-tap.png`: the same card after relaunching the app. The card survives a relaunch.
- `s5-phone-07-after-allow.png`: after "Once": "Edited 1 file", then "DONE".
- `s5-phone-08-typed-deny.png` and `s5-phone-09-card-deny.png`: turn 3 and its card.
- `s5-phone-10-after-deny.png`: after "Deny": "Edited 1 file · 1 denied" and the model's sentence giving the reason.
- `s5-phone-11-denied-group.png`: the group expanded: one Write row with the "Denied" badge.

Element-tree dumps (`t1-*`, `t2-*`, `t3-*.txt`) and the rig logs are in the worktree under `target/phone-leg/`.

## Seen vs inferred
- **Seen on screen or on disk:** everything in the table above, plus the presence and absence of the two files.
- **Inferred:**
  - That Deny reached the model as the owner's decision inside the hook (N2's mechanism). This rests on the
    model's wording "denied by the user via a pre-tool hook" and on the turn going on. I did not read the
    driver's decision log: it goes to stderr, which the engine keeps only at debug level (`crates/harness/src/agy/probe.rs:78`).
  - That the "Once" grant is one-shot. Turn 3's identical kind of write asked again, which is consistent with
    one-shot, but no second write to the same path was tried.
- **Not checked:**
  - "Always in cypher" and "Deny and stop".
  - A paired (Noise) phone link: the simulator used plaintext relay links.
  - An encrypted chat.
  - Push notifications for the card.
  - The desktop UI of `agy-phone`: it ran, but I didn't look at it.

## Bugs and findings
1. **No product bug found on the phone path.**
2. **Plugin version mismatch at the start (resolved by someone else during the leg).**
   - At 23:47 UTC, `agy plugin list` showed `cypher-antigravity (enabled, 1.0.1)`, while the branch ships 1.0.2
     since N2 (`18013f3b`). The 1.0.2 hook changes only the `PreToolUse` timeout, 600 s → 86400 s.
   - The driver's `MIN_PLUGIN_VERSION` is still `1.0.1` (`pi-runtime/agy-driver/driver.ts:46`). So a host that
     still has 1.0.1 runs the agy chat. By `crates/harness/src/agy/detect.rs:128`, the engine status should then
     show the plugin as `stale` (inferred, not seen). With 1.0.1 installed,
     an owner who takes more than 10 minutes to answer a card hits agy's hook timeout. What agy does then was
     not tested.
   - By 00:12 UTC the installed version was 1.0.2 (`pluginInstalled = pluginWant = 1.0.2`). I did not install it:
     another session reconnected. My turns ran with 1.0.2.
   - Worth deciding: should `MIN_PLUGIN_VERSION` follow the plugin version the Runtime ships?
3. **Accessibility nit, iOS model sheet** (`apps/ios/Cypher/Composer/ModelPickerSheet.swift:279-283`): every row
   keeps its checkmark image with `opacity(0)`. Every row therefore exposes an image labelled "Selected" to
   accessibility, so VoiceOver can announce "Selected" on rows that aren't. Not agy-specific.
4. **Wording, not a bug:** a turn whose only call was a denied write reads "Edited 1 file · 1 denied". This is the
   shared summary rule (`apps/ios/Cypher/Transcript/TranscriptRows.swift:1121-1162`, the twin of `chips.rs`): calls
   are counted by tag, and denied is added as a qualifier. It is the same on every runtime. Owner's call whether
   "edited" should exclude denied calls.
5. **Observation:** the broadest option reads "Always in cypher", not the project's name. The scratch project
   sits inside this worktree's git repo, and the policy names a project by its git common dir
   (`pi-runtime/policy/core.ts:881`). That is by design.

## What the rig got wrong (and how it was corrected)
- **Turn 1 raised no card.** My first "outside" path, `target/phone-leg/outside/`, is inside the project's git
  toplevel (this worktree), which the policy counts as a workspace root (`pi-runtime/policy/core.ts:878-883`).
  So it was a workspace write and nothing asked; it was not a product bug. Turns 2 and 3 wrote under
  `~/.cypher-development/agy-phone-outside/`, outside any repo, and asked as expected.
- **Brief vs reality:**
  - `apps/edge` had no `node_modules` in this worktree, so I ran `npm ci` there (install scripts not run).
    wrangler 27681 worked without them.
  - `scripts/dev-ios.sh` needs the private env file and `CYPHER_DEV_SIMULATOR`. I built and installed the
    CypherDev bundle by hand (same flags, own derived data). It needs no token on a loopback Edge (fixed
    identity `dev-user@dev-org`).

## Rig (for the next run)
- **Edge:** `apps/edge/node_modules/.bin/wrangler dev --port 27681 --ip 127.0.0.1 --var AUTH_MODE:dev --persist-to target/phone-leg/edge-state`,
  with `WRANGLER_REGISTRY_PATH`/`WRANGLER_LOG_PATH` set under `target/phone-leg/wrangler-home`.
- **Engine and UI:** `CYPHER_DEV_MODE=dev CYPHER_DEV_INSTANCE=agy-phone CYPHER_HARNESS=pi CYPHER_PI_RUNTIME_DIR=<runtime> CYPHER_DEV_EDGE_URL=http://127.0.0.1:27681 CYPHER_DEV_ENV_FILE=<file with CYPHER_DEV_ACCESS_TOKEN=dev-user@dev-org> scripts/dev-instance.sh start`
  → `~/.cypher-development/dev-{engine,ui}-agy-phone`, device `39ab1f7e…`.
- **Engine setup, via `rpc_probe`:**
  - `SetPiPermissionSettings` with `enabled: true` and every approval `ask`.
  - `SetAntigravityEnabled {enabled:true}`. This is the engine's own preference: no plugin install.
  - `Mutate {op:createSpace, …}` for `target/phone-leg/project`.
- **iOS:**
  - `xcodebuild -scheme CypherDev -configuration Development -derivedDataPath target/ios-phone-leg … build`, then `simctl install`.
  - `-scheme CypherUI build-for-testing` for the rig.
  - `target/phone-leg/rig.sh <log> '<CYPHER_SHOTS>'` runs `ScreenshotRigUITests` with `CYPHER_SHOT_BUNDLE=ai.mvp-lab.cypher.ios.dev`
    and `CYPHER_DEV_EDGE_URL=http://127.0.0.1:27681`.
  - Useful ids: `compose`, `square.and.pencil` (New Session), `model-chip`, `model-provider-antigravity`,
    `model-row-antigravity/gemini-4-hydrogen`, `thinking-low`, `xmark`, `composer-send`.
  - Card buttons are matched by label (`@tapText:Once`, `@tapText:Deny`). They all share the identifier `permission-panel`.

## State left and cleanup
- **Stopped:**
  - `agy-phone` engine and UI (`scripts/dev-instance.sh stop all`).
  - The wrangler Edge on 27681 (pids 6910/6911; its workerd children are gone and the port is free).
  - No agy or driver process of mine is left. The `agy acp` processes running at 00:31 belong to another
    session's scratch stage.
- **Left:**
  - Simulator `agy-ios-3b` F6C6C50A-EEC1-42D4-A063-15882700493A, **booted**, with the CypherDev app
    `ai.mvp-lab.cypher.ios.dev` and the CypherUI runner installed.
  - Dev data `~/.cypher-development/dev-engine-agy-phone`, `~/.cypher-development/dev-ui-agy-phone`.
  - The two test files, in `~/.cypher-development/agy-phone-outside/` (`allowed.txt`).
  - Worktree scratch `target/phone-leg/`, `target/ios-phone-leg/`, and `target/ios-phone-leg-{dev,ui}.log`.
  - `apps/edge/node_modules` (ignored).
  - The agy conversation history of the three turns (in agy's own store).
- **Undo:**
  ```sh
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer xcrun simctl uninstall F6C6C50A-EEC1-42D4-A063-15882700493A ai.mvp-lab.cypher.ios.dev
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer xcrun simctl shutdown F6C6C50A-EEC1-42D4-A063-15882700493A
  rm -rf ~/.cypher-development/dev-engine-agy-phone ~/.cypher-development/dev-ui-agy-phone ~/.cypher-development/agy-phone-outside
  rm -rf target/phone-leg target/ios-phone-leg target/ios-phone-leg-dev.log target/ios-phone-leg-ui.log apps/edge/node_modules
  agy conversations clean   # only if the owner wants agy's history gone; check its --help first, its scope was not checked here
  ```

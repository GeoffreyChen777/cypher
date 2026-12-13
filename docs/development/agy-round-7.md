# agy round 7

## Step 2 — engine, desktop, iOS

Branch `cypher/agy-round-7`, commit only. Ran 2026-12-13, 14:12–15:20 UTC, on the Mac mini.
Model answering: `PI_MODEL=claude-opus-5-5`.
Base `989d7e6e`; step 2's commits are `1e485873`..`a0b31057` plus this report.
Step 1 had not created this file when this section was written, so step 2 created it with the title line. Step 1's section goes above this one.

### Per item

| # | item | status | commits |
|---|---|---|---|
| 1 | A16b default agy model | done, tested | `1e485873` |
| 2 | A16c tier in the group header | done, tested | `1e485873` |
| 3 | A18 slash menu on agy chats | done, tested | `00e90fb0` |
| 4 | A12 display name in the footer | done for Pi and Claude, tested. **agy footers stay empty** (see below) | `bdaf27d8` |
| 5 | N2 subagent pill | done, tested | `0654d0fe` |
| 6 | N3 composer's agy status | done for local changes and chat switches, tested. A change made from another device is still not seen until the next switch | `bdf71858` |
| 7 | N5 "Stopped" mark | done, tested | `5058db00` |
| 8 | N6 wording and colour | colour done. System-prompt text done. Titles text **left as is**: step 1's wording never arrived | `013879f0` |
| 9 | A20 | **not reproduced, not fixed**. Three new rig probes all pass before any change. No product change | `a0b31057` |
| 10 | iOS `SessionWindowTests` under load | already fixed in `4490e7e2`, re-verified under load: 15/15 | — |

Nothing in this step was seen on screen. I started no dev instance: a launchd instance needs `launchctl`, which needs an approval, and the brief forbids touching the owner's instances. So I did not do AGENTS.md's "rebuild and restart the Dev App". Everything below was **tested only**. Step 3 checks it live.

**1 — A16b default agy model.** Every client's default for a runtime is its catalogue's first row (desktop `pickers::pure::default_model`). So the engine now puts the tier's default first. The table is `AGY_DEFAULT_MODELS` in `crates/harness/src/agy/wire.rs`:
- Free tier → `gemini-4-hydrogen`. A tier counts as free when its id is in `AGY_FREE_TIER_IDS = ["free-tier"]`.
- Any other tier → `gemini-4-neon`.
- If agy doesn't list that model, or there is no tier, agy's own order stays.

Test: `crates/harness/tests/agy.rs` `the_tiers_default_model_leads_the_catalogue`. It covers a free tier (object and plain string), the owner's `g1-ultra-tier`, no tier, and a paid tier without Neon.

**2 — A16c tier in the group header.**
- `ListModels` answers with a bare list on the wire, so there is no group object to extend without breaking shipped clients. Instead the group field is a new optional row field, `Model.group_detail` (`groupDetail`). Every agy row carries the tier's name, and clients read the first row that has one.
- agy rows drop the tier from `description` (now none). The picker names the runtime under each row by itself.
- Desktop: the heading reads `model_list_heading(…, group_detail)` → "Antigravity · Google AI Ultra".
- iOS: `ProviderGroup.heading`. The card gets a `SheetLabel` when the group has a detail.
- Shared vector: `protocol/vectors/model-group-headers-v1.json`. Desktop test `pickers::tests::model_group_header_vectors`, iOS test `ModelPickerTests.testGroupHeadersFollowTheSharedCases`.
- Older clients see agy rows without the tier, and with no subtitle beyond the provider.

**3 — A18 slash menu.** The command table gains a class-3 kind, `Run::Absent(reason)`: a command this runtime will never run.
- `table_listing` leaves those rows out, so both clients' menus drop them with no client change.
- Typed in full, the command is still answered with its reason (`route` → `Unavailable`).
- agy cells marked Absent: `/fast` ("Fast mode is for Claude chats"), `/export-html` (Pi only), `/subagent-config` (settings elsewhere).
- `/explain` and `/scripts` stay greyed "Not on Antigravity chats yet".
- Vector `commands-v1.json`: those cells carry `"menu": false`. The "table, Antigravity" listing and the iOS agy render case changed with them, and the `about` text explains the field.
- Tests:
  - engine `commands::tests` 12/12
  - `it turns::commands_table` 6/6 (table vs vector, listings, routes)
  - desktop `slash_menu` 37/37, including `an_antigravity_chats_menu_follows_the_agy_column` (not listed, and not found when typed)
  - iOS `CommandsTableTests.testAnAntigravityChatsMenu`
- Claude chats are unchanged; see decision 1.

**4 — A12 display name in the footer.**
- New optional doc field `AnsweredModel.label`, plus `AnsweredModel::shown()` (the label, else the id).
- The engine fills the label when it records a model on the segment (`run_task.rs`), using `HarnessRegistry::model_label`. That is a cache of the names `ListModels` answered, keyed by exact id and by bare id. A label the harness sends itself is kept.
- Both clients show the label and fall back to the id. That covers the strip text and the substitution tooltip ("Requested X, answered by <label>").
- Old docs and clients are unaffected: the field is skipped when absent, and old readers ignore unknown keys.
- Vector `answered-labels-v1.json`. Tests: desktop `answered_labels_follow_the_shared_cases`, iOS `MessageStripTests.testAnsweredLabelsFollowTheSharedCases`, engine `registry::tests::listed_models_name_the_answering_model`.
- **Gap:** the agy driver never emits `assistantMessageCompleted` with a model. Only `pi-runtime/claude-driver/mapper.ts` does, so agy chats record no answered model at all and their footer stays empty. Fixing that is a driver change in step 1's area. The driver already keeps `modelNames`, so it could send `model: {model, label}` and the engine would keep that label.
- **Second limit:** after an engine restart, a label is recorded only once some client has listed that runtime's models on the host. Until then the footer shows the id.

**5 — N2 subagent pill.**
- New shared rule `cypher_proto::view::subagent_pill`: the glyph shows the most pressing state, and the label names every state present, in the order running, starting, stale, failed, done. Example: "1 failed · 1 done". When everything has finished it reads "N subagent(s)".
- Desktop `subagents::trigger_label` calls it. iOS `SubagentCounts.lead` and `.compact` port it.
- Wording is now the same on both clients: stale reads "stale" (iOS's pill said "unavailable"), and failures read "1 failed" (desktop said "! 1").
- Vector `subagent-pill-v1.json`. Tests: proto `subagent_pill_vectors`, desktop `trigger_label_follows_the_shared_pill_cases` plus the 4 pinned trigger tests (expectations updated to name every state), iOS `SubagentsTests.testThePillFollowsTheSharedCases`.
- The counts come from the shared subagent board, so the rule is the same on every runtime.

**6 — N3 composer's agy status.** No engine push exists for permission settings, so the clients re-read.
- Desktop: a new global, `pickers::AgyControlChanged`. It fires on:
  - a successful Settings → Permissions save
  - a Settings → Antigravity status that changed

  Each composer that has read an agy status re-reads it. A selection change also re-reads once a status was read (`agy_control_reread_wanted`, tested).
- iOS: every `antigravityStatus` read goes through `AppModel.noteAntigravityControl`, so composers follow it. `savePermissionSettings` re-reads the status after a save (test `AntigravityTests.testAFreshAgyStatusReachesTheComposers`).
- From code reading, iOS already re-read on chat open, on foreground, and after its composer's own Permissions sheet. Its window of staleness was smaller than the desktop's.
- **Not covered:** a change made on another device while the desktop composer stays on the same chat. It shows at the next chat switch, picker open or Settings visit.
- The gpui wiring (global → RPC) is not unit-tested: there is no fake engine in the pickers tests. Only the predicate is.

**7 — N5 "Stopped" mark.**
- New shared rule `view::turn_end_mark`: an assistant segment whose status is `aborted` and that has no error part ends with a quiet "Stopped" rule.
- On every runtime a Stop ends `Done{interrupted}`, which `run_task.rs` writes as `aborted`. A recovery note or refused start carries an error part and so gets no mark.
- Desktop: a trailing `RowKind::Worked { label: "Stopped" }`, the work rule's neutral look. It is the segment's last row, so the timestamp strip rides under it.
- iOS: `RowKind.endMark` plus `EndMarkRule` (muted text and hairline).
- Two existing tests had used `aborted` only incidentally; they now use `complete`, keeping their intent: desktop `a_reply_that_ended_thinking_keeps_its_timestamp_on_the_toggle`, iOS `ThoughtFoldTests`/`MessageStripTests`.
- Vector `turn-end-marks-v1.json`. Tests: proto `turn_end_vectors`, desktop `a_stopped_turn_ends_with_the_shared_mark`, iOS `TurnEndMarkTests`.
- From code reading, each harness maps Stop to `Interrupted` (Pi `run.rs`; `claude/session.rs`, which agy shares). Not seen live.

**8 — N6 wording and colour.**
- The Titles hint (`settings/titles.rs`) is now `text_muted`, not `warning_muted`. "Selected model is no longer in the catalog." stays in the warning tone; it is an error state and the brief didn't name it.
- System-prompt help: "…On Claude it follows Claude Code's own prompt, and on Antigravity agy's own, from the chat's start." The agy driver appends it through `session/new` `_meta.antigravity.systemPrompt.append`, so resumed sessions keep what they started with.
- The Titles text waits for step 1's wording.

**9 — A20.**
- New probes in `crates/ui/src/transcript/scroll/tests.rs`:
  - `a_card_under_a_reservation_leaves_the_content_end_in_place`: 300 and 160 px cards, landed or not. The runway gives up exactly the card's height (468 → 168), so the end doesn't move.
  - `a_card_after_the_column_resized_under_a_held_prompt_leaves_it_visible`: the column resized to 700, 500 and 760 px between the send and the card.
  - `a_card_under_a_released_reservation_at_the_bottom_leaves_content_visible`: the hold released by a scroll task, then jumped to the bottom.
- All three **pass on the unchanged product code**. The report's hypothesis (the hold sized from a first-frame viewport) is not supported in these shapes.
- No fail-before test exists, so I made no product change. I would not ship a guess.
- Found on the way: the rig's own-send glide runs on wall time. A probe that only calls `frames(n)` without sleeping never lands the hold, so it sees `held && !positioned` forever. Round 6 3b's A20 probe (`a_tall_card_under_a_held_prompt_leaves_the_history_visible`, its `land_first: false` variants) never exercised a landed hold either. My probes land the hold with `land_hold` or a 16 ms sleep loop.
- Step 3 must catch it live. Capture `own_turn` (runway, held, positioned), `pinned`, `distance_from_bottom` and the column's size at the moment it is blank.

**10 — iOS `SessionWindowTests`.**
- `4490e7e2` is on this branch (`git merge-base --is-ancestor` true).
- Load rig: 10 `perl -e '1 while time < END'` busy loops on 8 cores, simulator `012FC6C7-…` (Xcode 27.2).
- Runs: `-only-testing:CypherTests/SessionWindowTests` with 5 iterations, then 10 iterations: **105/105 tests**. The brief's test `testADocStoreHydratesItsLastFewMessagesParsedOffTheMainThread` passed **15/15**.
- Already fixed in 4490e7e2, re-verified under load 15/15. Whether N7's own failing run went through that loop is still unproven, as 4b said. Nothing else failed under load.

### Gates (HEAD `a0b31057`; this report changes only docs)

| gate | result |
|---|---|
| `cargo fmt --check` | clean |
| `cargo clippy --workspace --all-targets --locked -D warnings` | clean |
| CI headless clippy (`--no-default-features`, the 14 headless crates incl. cypher-doc and cypher-rpc, `--all-targets`) | clean |
| `cargo clippy -p cypher-ui -p cypher --features cypher/dev-capture` | clean |
| CI headless test stage (14 crates, `--features cypher-sync/mock-server`), outside the sandbox for openpty | **65 binaries, 1975 passed, 0 failed**. Among them: engine lib 568, engine `it` 453, proto lib 169, doc lib 161, harness lib 122 + `tests/agy.rs` 16 + `tests/pi.rs` 74, rpc lib 20, and every proto vector suite including the 2 new ones |
| `cargo test -p cypher-ui --lib` | **1398 passed, 0 failed, 1 ignored** |
| iOS `CypherTests`, one full run (`test-without-building`, simulator `012FC6C7-…`, Xcode 27.2; `.xcode-version` pins 27.1, not changed) | **949 tests, 6 skipped, 0 failures** |
| `xcrun swift-format lint --strict -r apps/ios/Cypher apps/ios/CypherTests` | clean |
| `python3 scripts/tests/check-doc-links.py` | documentation links verified |

Shared rules changed or added: `commands-v1.json` (changed), plus the new `model-group-headers-v1.json`, `subagent-pill-v1.json`, `turn-end-marks-v1.json` and `answered-labels-v1.json`. Every affected module on both clients ran in full: desktop transcript, pickers, subagents and slash menus inside the 1398, and all of iOS in the 949.

### Where this brief was wrong

- **A16c "a group field in `ListModels`"**: `ListModels` has no group level. Its reply is a bare list that shipped clients decode as such. The "group field" can only ride each row.
- **A12 "both clients render it"**: on agy chats there is nothing to render. The agy driver records no answered model, so the footer is empty, not a raw id. The engine side is done; agy needs a driver change in step 1's area. The engine also has no model catalogue at write time. Labels come from what `ListModels` has already answered on that host since the engine started.
- **N3 "engine pushes, or the client re-reads"**: no push channel exists for permission settings. Re-reading on the client cannot see a change made on another device while the composer stays put. The brief also put iOS level with the desktop. Per the code, iOS already re-read on chat open, foreground and its own Permissions sheet.
- **A20 "fix the root, add a test that fails before"**: I couldn't. The root named in the report did not reproduce in the rig in three shapes built around it. Round 6's own probe for the "not landed" shape never landed the hold, so the earlier "probes pass" evidence was weaker than reported.
- **N6 "the orchestrator will forward step 1's Titles wording"**: it had not arrived by 15:15 UTC, so the text is unchanged.
- **Item 10**: as the brief allowed, nothing to fix.

### Decisions for the owner

1. **A18 on Claude chats.** Claude chats still grey `/export-html` and `/subagent-config` ("Pi only" / "settings elsewhere"). By the owner's rule ("hide what can't run"), they would be `Run::Absent` on Claude too. That is a two-cell table change. *Recommendation: yes, the same rule on every runtime.*
2. **A16b tier classes.** "Free" is exactly the id `free-tier` (agy 1.5.25), and every other tier counts as paid. A new free-quota id from agy would default to Neon until it is added to `AGY_FREE_TIER_IDS`. *Recommendation: accept, and add ids as agy names them.*
3. **A12 for agy.** Have the agy driver send `assistantMessageCompleted {model: {model, label}}` per message. It knows the session model and its name. *Recommendation: yes, in step 1 or the next round.*

### What step 3 must check live

- Picker (desktop): the Antigravity heading reads "Antigravity · Google AI Ultra", and the rows carry no tier. A new agy draft defaults to Gemini 4 **Neon** on this Ultra account. iOS picker (if the phone leg runs): a "Antigravity · Google AI Ultra" label over the agy card.
- `/` on an agy chat: no `/fast`, `/export-html` or `/subagent-config`; `/explain` and `/scripts` greyed "Not on Antigravity chats yet". Typing `/fast` and sending answers with the reason.
- Message strip on a Claude chat: "Claude Opus 5.5" rather than `claude-opus-5-5`. This only works after the picker has listed models since the engine started. On agy: still empty (expected, see A12).
- Subagent pill after one failed and one finished background run: "✕ 1 failed · 1 done".
- Stop mid-answer on agy and on Claude (and on Pi if a provider exists): the turn ends with a "Stopped" rule. A restart's recovery note shows no extra mark.
- N3: with an agy chat's composer open, turn permission control off in Settings → Permissions. The composer's control line and dim Send should appear without opening the picker. Then switch chats and back.
- N6: the Titles hint is grey, not orange. The system-prompt help mentions Antigravity. Apply step 1's Titles wording if step 1 changed it.
- A20: the round-6 repro (a freshly focused agy tab, send, then a sensitive-read card). If it is still blank, capture the scroll state listed under item 9.

### Leftovers

- Simulator `agy7s2` `012FC6C7-2CC0-455C-B347-77DFA71B104A`: deleted.
- Untracked scratch: `target/agy7s2/` (iOS build products `dd/`, logs, `.xcresult` bundles, helper scripts).

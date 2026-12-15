# Leftover audit (2026-12-14/15)

Branch `cypher/leftover-audit` from origin/main `1d53fa62` (released 0.4.14), commit only. One step of an
unattended plan: re-check every open item in the reports since 2026-11-20 against main, fix the small
defects nobody else owns, record the rest.

## Summary

144 rows. A row is one item, or a few lines of one report that name the same thing.

| status | rows |
|---|---|
| fixed here | 5 |
| already fixed on main | 35 |
| not reproducible | 6 (one of them, the desktop "viewing" report, is now pinned by a test and its stale Edge comments corrected) |
| still open (reason given) | 27 |
| owned by another step | 14 |
| out of scope (owner decision, by design, waiting on an outside event, or a verification gap that is not a defect) | 57 |

The fixes, each with a test that fails on main's code:

| commit | what | test |
|---|---|---|
| `2e65fe8b` | Engine: a steer that a crashed start took in now follows the startup retry. Before, it stayed in the transcript and was never answered or returned. | `turns::restart_resume::a_steer_taken_in_by_a_crashed_start_follows_the_retry`. On main's `run_task.rs`: "timed out waiting for the steer to be answered after the retry". |
| `f34c04a5` | Runtime: a background subagent watched again by a new parent process still stops at its recorded `timeoutAt`. The child is interrupted and the parent is owed the timeout. Before, recovery watched it with no deadline. | `tools/subagent.test.mjs` "the outbox on Pi: a run watched again still ends at its recorded time limit…". On main's `subagent.ts`: "timed out waiting for the timeout, owed to the parent". |
| `fea401dc` | iOS: a side chat's send now carries its image attachments in the run request, so the harness inlines them. Before, the agent saw only the paths in the prompt text. | `SideChatTests.testASideChatSendCarriesItsAttachmentsForTheHarness`. The old code built the request inline without `attachments` (read from the source; the test calls the new builder, so there is no compiled fail-before). |
| `46724b89` | Runtime: a permission card's purpose reads as two sentences when the agent's reason is one. Before: "…origin; The user explicitly asked…". | `extensions/cypher-permissions-card.test.mjs` "card-2: a reason that is a sentence of its own…". On main's `card.ts` the output is "Purpose: Push commits to origin; The user explicitly asked to push". |
| `bec48693` | iOS: unpicked model rows no longer tell VoiceOver they are selected. Every row kept its checkmark at opacity 0, and that image reached accessibility as "Selected". | `ModelPickerUITests` (new assertion: no checkmark element on a tab with no picked row). Main's code, in the rig's element tree: 3 "Selected" checkmarks on 3 unpicked rows. After the fix: 0. `.accessibilityHidden(true)` alone still gave 3 (tried first), so only the picked row draws the checkmark now. |
| `9511c423` | Desktop: the Botboard reports the workspace chat it shows. This was already true on main, so no behaviour changed: the rule is now named (`Shell::viewed_chat`), the Botboard test pins it, and the Edge's two comments that said the opposite are corrected. Also one more A20 rig probe. | `shell::tests::a_bot_chat_opens_on_the_botboard_and_the_tabs_wait` (new assertion); `transcript::scroll::tests::a_card_under_a_hold_armed_before_the_first_column_size_leaves_the_prompt_visible` |

Items that need the owner are listed at the end ("For the owner").

## How the list was built

- I took every Markdown file under `docs/development` and `docs/design` touched since 2026-11-20
  (`git log --since=2026-11-20 --name-only -- docs/development docs/design`; 52 files on main).
- From each, I extracted and read the sections whose heading says open, not done, follow-up, leftovers, not
  verified, not checked, still or left (about 3,000 lines).
- I read the reports that keep their open items elsewhere, in tables or prose: the agy round 6 audit, the
  antigravity fixes steps, the boot-recovery sealer and the e2e sync wedge.
- Each item was checked against main's code, by reading it or by a test run. The evidence column says which.
- Items in the five parallel steps' lists are marked "owned by step N" and were not worked on:
  - step 1: `cypher/linux-it-sigsegv`;
  - step 2: `cypher/no-flakes-2`;
  - step 3: `cypher/sync-e2e-gaps`;
  - step 4: `cypher/permission-runtime-gaps`;
  - step 5: `cypher/ui-leftovers`.
- Housekeeping leftovers are summarised once at the end, not row by row: simulators, dev instances, scratch
  folders and test artifacts on the owner's accounts.
- A report's "not seen live" line is listed as out of scope (a verification gap, not a defect) unless it hides a
  defect that can be read in the code.

## The four named examples

| item | source | status | evidence |
|---|---|---|---|
| A20: a fresh tab's transcript goes blank (scrolled into the runway) when a card appears | agy-round-6-audit.md A20, agy-round-6.md, agy-round-7.md item 9 | **not reproducible** | **How I tried:** one more shape in the real-layout gpui rig (`crates/ui/src/transcript/scroll/tests.rs`), the only one round 6 named as uncovered. The transcript is created and the send arms the own-turn hold **before** the transcript's first column size, so that first `set_viewport_size` takes its early return and never re-kicks the hold. The first sizes tried were 600 and 480 px, then a 300 or 420 px card, with frames on wall time so the glide lands. The prompt stays above the card in every case, on main's code (`9511c423`). Together with round 6's 2 probes and round 7's 3, every shape named so far passes. Round 7's live retry, in the audit's exact shape, did not reproduce either. **Not tried:** a live desktop build with a card in a freshly focused tab, because the rig covers the hypothesis the audit named and a full app build is heavy on the shared Mac. **Still not covered by any probe:** the composer's own card layout, and the find bar and rail overlays. If it recurs, capture `own_turn` (runway, held, positioned), `pinned`, `distance_from_bottom` and the column size at that moment. |
| iOS direct-connection sends drop comments | plan brief | **not reproducible** (comments); **fixed here** (attachments, `fea401dc`) | The direct transport is the side chat's (`SessionStore.sendDirect` → `SendSideChat`). Side chats hold no comments and no session references on either client, by design: `SideChatSheet.swift:50-52` sets `commentDrafts` to nil for the whole sheet; the composer has `mentions: sideChat ? nil`; desktop `composer/send.rs:812` says "Side chats never hold comments". What that path did drop was the image attachments in the run request. That is fixed here. |
| Desktop doesn't report "viewing" a workspace chat for push suppression | plan brief; `apps/edge/src/notifications/notifications.ts` comment (2026-11-23, `939235e2`) | **not reproducible** (already works on main) | The Botboard landed on 2026-10-17 (`7782e607`). Since then main's selection follows the board's conversation (`shell/session/slots.rs:29` `followed_tab`). The activity sampler reports main's selection under `Route::Chat` (`shell/render.rs`), so the Edge writes `target:<workspace chat>` and holds that chat's phone pushes while the desk shows it. The Edge's comment and its workerd test's comment said the desktop never does this. Both are corrected, and the Botboard test now asserts the reported chat (`9511c423`). |
| Workspace dock `@` picker searches only the workspace folder | plan brief | **still open** (design + both clients, more than an hour) | `composer/comments.rs` sends `SearchFiles {chatId}` with no `rootSpaceId`, so the engine searches `chat_file_root(chat, None)`, the workspace's own folder. The engine already takes `rootSpaceId`. The blocker is the link: a mention inserts a `cypher-file:` link relative to the chat's cwd (`local_file_link`), which the agent resolves in the workspace folder, so a granted project's file needs another path form (absolute, or root-qualified). That needs the desktop and iOS (`MentionScope.Files`) changed together, plus a decision on which roots are searched and how results are labelled. |

## Fixed here

| item | source | status | evidence |
|---|---|---|---|
| `spawn_startup_retry` drops a dying first run's steers without draining its ledger | antigravity-fixes-step3.md "Unchanged edge case"; antigravity-report-2.md step 3's open items (both lines) | **fixed here** `2e65fe8b` | The retry removed the run (`inner.remove_run`) without taking `routed_steers`. It now takes them (`take_routed_steers`, shared with the exit path) and re-dispatches them once the retry is accepted. If the retry dispatch fails, they go back to the composer (`return_steers`). The new `it` test fails on main and passes with the fix. Full engine `it`: 450 passed and 4 failed under load, and all 4 pass alone (see "Gates"). |
| A recovered background run's `timeoutAt` is recorded but not enforced | runtimes.md §15.9 "Not done / open" | **fixed here** `f34c04a5` | `recover()` (`pi-runtime/tools/subagent.ts`) watched the child with no deadline. It now aborts the watch at `timeoutAt`, queues the child's interrupt and settles the run as cancelled with "Subagent timed out after Ns", as `subagent-host.ts` does for a live run. Pi and Claude parents share the code. `npm --prefix pi-runtime test`: 861/861. |
| iOS side chat: attached images not in `RunRequest.attachments` | found while checking the comments example | **fixed here** `fea401dc` | `SideChatStore.sendRequest` takes the paths from the prompt's refs trailer, as the host does for a steer (`attachment_refs::paths`). So the live steer, which rides the same `SendSideChat`, carries them too. SideChatTests 4/4. |

## Antigravity (agy) reports

| item | source | status | evidence |
|---|---|---|---|
| N1 steer split at arrival, not agy's boundary | antigravity-report.md step 4 | already fixed on main | antigravity-fixes-step2.md N1 (the mapper records whether a model call was streaming when the steer left) |
| N1 transient: the steer bubble drawn under half-streamed text, then moving | antigravity-report-2.md "Still open" | still open | Live-only and cosmetic. It needs a live agy turn to see, which this step avoided (free quota, ToS caution). There is no code evidence either way. |
| N2 owner's Deny ends the agy turn with no model text | antigravity-report.md | already fixed on main | antigravity-fixes-step2.md N2 (the hook answers deny with the policy's reason) |
| N3 refused start re-dispatches steers (8 error cards) | antigravity-report.md | already fixed on main | `run_task.rs`: "run refused before any turn began; its steers are not re-dispatched, they go back to the composer" (`return_steers`) |
| N4 orphaned `hang.mjs` test processes | antigravity-report.md | already fixed on main | `2126e02b` (the fixture exits on its own) |
| N5 agy chats have no Cypher subagent tool | antigravity-report.md | already fixed on main | `pi-runtime/agy-driver/subagents.ts` wires the shared tool |
| N5: child gets no parent model | antigravity-report-2.md | already fixed on main | `workspace_host/entities.rs:678` `child_launch`: an agy parent's child is an agy chat on the parent's model |
| N5: agy background outbox in memory only (a result after the driver closed is not delivered) | antigravity-report-2.md, antigravity-fixes-step2.md | still open | Stated in `agy-driver/subagents.ts:15-16`. It needs a durable store for agy, as Claude's sidecar is. Not a one-hour change, and it touches agy, so it was left for an agy round. |
| N5: `/orchestrate`, `/subagents` not wired on agy | antigravity-report-2.md | still open | `agy-driver/subagents.ts:17`. This is a feature gap: agy chats refuse unknown commands. |
| `tier` null in `AgyStatus` | antigravity-report.md | already fixed on main | A16c (`3d51a0c1`): rows name the tier by agy's own name |
| Two identical error cards per refused start | antigravity-report-2.md, agy-round-5.md Q2, agy-round-6-audit.md | already fixed on main | A4 `292f59b1`; `crates/doc/src/parts/tests.rs:924` `a_done_error_repeating_the_last_error_part_is_one_card` |
| Composer's agy warning stale after control is turned on | antigravity-report-2.md | already fixed on main | `pickers.rs:80-86` `AgyControlChanged` global; `pickers/loads.rs` re-reads on it (round 6 N3) |
| Hung hook bridge holds the turn until Stop or 24 h | antigravity-report-2.md | already fixed on main | `agy-driver/hook-watchdog.mjs`: 2 minutes without an answer, while no owner card is pending, fail the call (`hook-watchdog.test.mjs`) |
| R4 read-only agy tools have no `tool-kinds-v1.json` rows | antigravity-report-2.md, fixes-step2.md | already fixed on main | `protocol/vectors/tool-kinds-v1.json` has agy `read_url_content`, `search_web`, `list_dir` rows |
| `MIN_PLUGIN_VERSION` still 1.0.1 | antigravity-report-2.md 4a | already fixed on main | `pi-runtime/agy-driver/driver.ts:51` = `1.0.2` |
| iOS model picker: the hidden checkmark is read as "Selected" | antigravity-report-2.md 4a, antigravity-phone-leg.md item 3 | **fixed here** `bec48693` | Reproduced with the rig's `@dump` (demo `chat:chat-tools`, model chip, Claude tab): each of the 3 unpicked rows had a `checkmark` image labelled "Selected" with the Selected trait. After the fix there are none. `ModelPickerUITests` passes, and ModelPickerTests/AntigravitySnapshots/SideChatTests run 11 (3 snapshot tests skip). |
| "Edited 1 file · 1 denied" for a turn whose only edit was denied | antigravity-report-2.md 4a | already fixed on main | A21a `9a709e57`; `tool-summary-v1.json` case "only denied calls" → `1 denied` |
| Packaging staged suites inherit the caller's `CYPHER_*`/`PI_*` env | antigravity-report-2.md step 2; antigravity-fixes-step2.md "env leak" | still open (partly) | Several staged suites now scrub their own env (`claude-driver/driver.staged`, `agy-driver/*.staged`, `tools/policy-calls.staged`, `web-search.staged`). `scripts/package-pi-runtime.sh` does not, and the other suites inherit it. Proving a script scrub needs a full package run (~600 MB stage), so it was not done unattended. |
| Fake agy's tier is a string (`driver.test.mjs`) | antigravity-report-2.md, fixes-step3.md | still open (test-only) | `pi-runtime/agy-driver/driver.test.mjs:862` still asserts `"free-tier"`. This is only how the test fixture writes the tier; product behaviour is not affected. |
| 24 h hook timeout not verified live | antigravity-report-2.md, fixes-step2.md | out of scope | verification only |
| Packaging approval prompt (stale ledger entry) | antigravity-report-2.md | out of scope | a one-off process event, not a product defect |
| Idle reaper re-dispatched a steer for a fork chat with no steer sent | antigravity-report-2.md "not explained" | not reproducible | No repro and no lead in the code. Re-dispatch now never follows a refused start (N3). |
| `agy-desktop` engine and UI gone with no crash line | antigravity-report-2.md "not explained" | not reproducible | a one-off; there is no log to work from |
| Not done live: usage, resume after restart, agy↔Claude hand-off, Always / Deny-and-stop, encrypted chat, push | antigravity-report-2.md, fixes-step3.md | out of scope | verification only (later rounds saw several; not repeated here) |
| A14a: agy `invoke_subagent` in the background shows a done check, not "Started" | agy-round-6-audit.md decision 6 | already fixed on main | `agy-driver/tool-kinds.ts:157` `AGY_CYPHER_INPUT_DEFAULTS = { subagent: { async: true } }` |
| A13 routing, A16b default model, A16c tier in a group header, A18 slash menu on agy, iOS remote agy actions | agy-round-6-audit.md decisions 1–5 | out of scope | owner decisions (A13 was superseded by round 8's helper-model table) |
| Compliance guard vs the artifact folder (a failing guard test) | agy-round-4.md Q1, agy-fixes-3.md Q1 | already fixed on main | `crates/harness/tests/agy_never_names_credentials.rs:11` holds the `brain/` folder as data |
| Subagents on agy: background by default, or return before the 3-minute MCP cap | agy-round-4.md Q2 | already fixed on main | background by default (round 5); A6 states the 180 s cap in the bash description (round 6) |
| Driver stderr readable while a chat runs | agy-round-4.md Q3 | already fixed on main | `CYPHER_AGY_DRIVER_LOG` (`agy-driver/driver.ts`, `main.mjs`) |
| Keep `ServerName` for an unresolved `call_mcp_tool` | agy-round-4.md Q4 | out of scope | owner (privacy) |
| Read-only profiles keep bash; Pi children at a lower thinking level; `recycle_idle_sessions` ends Claude/agy runs; agy workspace threads' tool list | agy-fixes-3.md Q2–Q5, agy-round-4.md Q5 | out of scope | owner questions |
| A ripgrep for agy chats, or skip `~/Library` | agy-round-4.md "Left as is" | already fixed on main | `86ecec19` (the home walk skips privacy-guarded folders), `3ead3dce` (breadth-first walk), `9e94afc2` (cherry-pick of `ac73f7a9`, the bounded walk) |
| Read-only *level* hint still offers `escalate` | agy-round-5.md Q3 | out of scope | deliberate; owner |
| Progress readings on agy cost one agy session each | agy-round-8.md Q1 | out of scope | decided (a), and measured |
| OpenAI `mini` before `nano` | agy-round-8.md Q2 | out of scope | owner |
| R8-2 registry dial storm / `cypher-update` loopback timeouts | agy-round-8.md | already fixed on main | step 2b (#115), `crates/sync/src/registry/backoff_tests.rs` |
| R8-3 ripgrep downloaded twice on a fresh agent dir (the first chat's fetch can fail) | agy-round-8.md; scan-and-todo-2.md "two processes fetching" | still open | Waits on an owner answer: a lock file, or ship `rg`. It is a Runtime change that needs a staged run to verify, and the fetch is Pi's `downloadTool`. |
| R8-4 a command killed by Stop counts "1 failed" | agy-round-8.md | out of scope | owner wording (shared `tool-summary-v1.json`) |
| R8-5 "Ran 3 commands · 1 blocked" while an escalation card waits | agy-round-8.md | out of scope | Wording. A call still waiting counts like a running command. If the owner wants it reworded, it goes in the same table as R8-4. |
| dev-capture `scroll` does not scroll Settings | agy-round-8.md | still open | rig tooling; not a product defect |
| chat2 dials sometimes time out on a dead loopback port | agy-round-8.md "Not done" | still open (not investigated) | Fits R8-2's machine-wide loopback trouble, now fixed. Not re-measured. |
| F3-2: why CI failed 2 of 2; only CI can confirm | agy-round-8-ios-nav.md | out of scope | the fix (`isBetweenScreens`) is on main (#115); verification is CI's |
| Children of an agy chat run on Pi | agy-tool-split.md | already fixed on main | `child_launch` (above); the driver holds the child to its profile's tools |
| `call_mcp_tool` has no row | agy-tool-split.md | already fixed on main | agy-round-5a.md: the `<server> · MCP tool` chip |
| agy memory (no memory tool in agy 1.5.25) | agy-tool-split.md | out of scope | waits on agy |
| An MCP call timeout hit by a long owner wait inside Cypher's bash on agy | agy-tool-split.md "What is left" 3 | still open (a limit of agy) | agy cuts every MCP call at 3 minutes, its own limit (`agy-driver/tool-kinds.ts:210`, `AGY_MCP_CALL_CAP_MS`). The driver treats such a call as abandoned and aborts its handler (`agy-driver/driver.ts:246-252`). So a card left open longer than that ends the call. What the open card shows afterwards was not checked live. |
| Antigravity design risks R1–R8 | design/antigravity.md §6 | out of scope | risks, not defects (R4's rows exist) |

## Runtime refactor and the Claude runtime (design/runtimes.md §15)

| item | source | status | evidence |
|---|---|---|---|
| Not verified yet: `kill -9` mid-generation, `shouldQuery:false`, fast mode serving, `/login` into a Cypher config dir, resuming a copied transcript, latency | runtimes.md §15 | out of scope | verification gaps (several were seen in §15.11/§15.17) |
| Desktop renders no `ToolProgress` for any harness | runtimes.md §15.3 | out of scope | a feature, not a defect: the doc keeps `Tool.progress`, but no transcript row draws it |
| Translation answer not translated back; NewAPI model unreachable; background result lost; usage notice wording | §15.5/§15.7 | already fixed on main | §15.9 |
| Six bugs of §15.11 (translation answered, no-model child, one-shot transcripts, fork kills parked driver, `/compact` missing, iOS Stop label) | §15.11 | already fixed on main | §15.12 |
| A recovered run's `timeoutAt` not enforced | §15.9 | see "Fixed here" | `f34c04a5` (above); not counted twice |
| A fork carries owed results; a recovered result waits for the owner's next prompt | §15.9 | out of scope | by design, stated there |
| Escape hatch only reaches chats that have not moved | §15.13 | out of scope | superseded: the switch was removed with the bridge (§15.14) |
| "1M" labels: does CC serve 1M for bare ids | §15.14 | out of scope | verification (shows what CC reports) |
| Static Claude model list | §15.14 | out of scope | design (`models.json` row per new model) |
| Picker order of the Claude rows | §15.14 | out of scope | not looked at on screen; no defect stated |
| A native Side Chat that is disposed leaves its CC transcript in `~/.claude/projects` | §15.14 | still open | `session/side_chats.rs` dispose has no Claude-transcript cleanup (read). Low; the owner's `~/.claude` is touched only with care. |
| Downgrading to Runtime 1.5.2.6 leaves `cypher-subagents.ts` in agent settings | §15.15 | still open (inferred, not run) | a downgrade path only; nothing ships a downgrade |
| A user-installed pi-agent-squad would load beside the extension | §15.15 | still open | low; nothing refuses it |
| pi-agent-squad declares no licence | §15.15 | out of scope | owner |
| Claude Code's system-prompt snapshot; a bridge chat's `/orchestrate on` not carried; `/subagent-config` Pi-only; mid-turn command text is a notice | §15.16 | out of scope | by design, stated there |
| Desktop composer chip shows the raw id until the picker is opened once | §15.17 "Seen, not fixed" | already fixed on main | `9a472cae` (2026-11-28, commands.md §14.3). A catalogue load that failed while the host was starting stayed failed until the picker was opened, which drops error slots. Failed loads now retry on their own (`CatalogRetries`, 2 s doubling to 60 s), and the render prefetches every catalogue (`pickers/render.rs`). |
| A native chat's picker shows only the Claude group | §15.17 | already fixed on main | superseded by commands.md §14.4 (the picker lists every model the host offers) |

## Commands, workspace and design docs

| item | source | status | evidence |
|---|---|---|---|
| Commands §7 defaults 1–18 | design/commands.md §7 | out of scope | owner confirmations |
| `subagent-config`'s `tuning` glyph has no iOS twin | commands.md §8.5 | still open (cosmetic, accepted fallback) | `SlashCommands.swift` `icon(key:)` has no `"tuning"`; falls back to the command glyph as documented |
| Confirm sheet for `/goal --replace`; typing lease while focused | commands.md §9.6 | still open (feature) | the engine takes `SetChatGoal {replace: true}` (`crates/engine/src/rpc/goal.rs:27`); neither client sends it, so a typed `/goal x` over an unfinished goal is refused (default 5) |
| `ListCommands` greying `/goal` on Claude without the goal tools | commands.md §9.6 | out of scope | older-Runtime compatibility; the Claude driver carries the goal tools since |
| Custom commands editor: no unsaved-changes guard, no reorder; phone has no editor | commands.md §10.6 | out of scope | feature scope (§5.4) |
| Agent bots open questions (approval, Direct work default, cross-device, fallback host, identity, provenance, retention) | design/agent-bots.md §17 | out of scope | design |
| E2E lock mark "not seen" states | design/e2e-chats.md §13 | out of scope | verification only |
| E2E owner questions Q1–Q15 | e2e-chats.md §15 | out of scope | owner |
| Permission card owner questions (没有要求, Artifact Always, push title) | design/permission-card.md §10 | out of scope | owner |
| Permission control Q1 | design/permission-control.md §12 | already fixed on main | resolved there (command rules) |
| Relay links: the phone's reason text on a real device; NewAPI host; desktop pickers on an exposed host; paired phones; a real send; build 51 | design/relay-links-2.md §7 | out of scope | needs real devices / verification |
| Per-list generations for many tiles | design/workspace-layout.md | out of scope | a profiling-gated idea |
| Workspace segments clients "not checked" on screen | design/workspace-segments-clients.md §5 | out of scope | verification (topic card rounds B–B3 looked since) |
| Workspace segments Q1–Q12 | workspace-segments.md §15 | out of scope | owner |
| The seal's checkpoint POST (`DocHost::seal_checkpoint`) has no test | workspace-segments.md §17.6, §18.5 | still open (test gap) | It needs a fake chat2 Edge in the engine tests. That is more than a small change, and it is close to step 3's sync work (not in step 3's list). |
| Decision tools not in `bot_tool_kind` / `tool-kinds-v1.json` | workspace-segments.md §17.6 | still open (design) | a new variant breaks the desktop's exhaustive icon match; both clients keep their own mapping |
| Native Claude topics don't carry chat grants; `/scripts`, `/explain` states don't carry | workspace-segments.md §17.6 | still open | needs the next Runtime (Q10) |
| `PreviewTopicCut` not run on real chats | workspace-segments.md §17.6 | out of scope | needs production data (read-only copy, owner) |
| `approvals_gate_tainted_threads_and_others_sessions`, `signing_in_does_not_activate_sync_for_the_running_local_profile` failed once each | workspace-segments.md §17.6 | owned by step 2 | flaky tests |

## Permission reports

| item | source | status | evidence |
|---|---|---|---|
| `size` / `commits` / `requester.session` / `step` have no producer | permission-card-2.md | out of scope | feature ("never block the ask") |
| A write's diff header repeats the full path in Details | permission-card-2.md | still open (cosmetic) | not re-examined |
| Purpose joins label and reason with "; ", so a reason that starts with a capital reads "…origin; The user…" | permission-card-2.md | **fixed here** `46724b89` | `pi-runtime/policy/card.ts` `joinPurpose`: a reason that starts with a capital follows as a sentence, a clause keeps "; ", and Chinese keeps "；". Step 4's branch had not touched `card.ts` when this was written (checked with `git diff 1d53fa62 cypher/permission-runtime-gaps`). `npm --prefix pi-runtime test` 862/862. |
| Mock harness `escalate_card` has the earlier shape | permission-card-2.md | still open (dev-only) | `crates/harness/src/mock/permissions.rs`; only the mock's own card |
| Sandboxed Bash hung in the Claude runtime under launchd | permission-card-2.md | already fixed on main | the launchd home-walk hang: `9e94afc2`, `86ecec19`, `3ead3dce` |
| Older clients don't show the `more` rows | permission-card-2.md | out of scope | by design |
| Owner questions (Needs-you glyph, header agent, prune rules on delete) | permission-card-3.md | out of scope | owner |
| Owner questions (ledger outlives a chat, offline Quick-chat delete, fallback name, older Runtime's subagent, amber marks) | permission-card-3b.md | out of scope | owner |
| Cross-process lock for `permissions.json` | permission-card-3c.md Q1 | owned by step 4 | in step 4's list |
| Stale Settings save | permission-card-3c.md Q2 | out of scope | owner (recommendation: accept) |
| Host-side teardown of a chat deleted elsewhere (stop run, delete session file and snapshot) | permission-card-3c.md Q3 | out of scope | owner ("next round?"); related to but not the same as step 3's DeleteChat items |
| agy names per-chat files by `CYPHER_CHAT_ID` | permission-card-3c.md Q4 | already fixed on main | `crates/harness/src/agy.rs:293,328` sets it as the Pi and Claude spawns do |
| Bash writes into a permission-system file are not covered by a `request_permission` file grant | permission-fixes-2026-12.md | still open (design) | the floor holds them; widening it is a policy decision |
| Ledger entries without a place on disk never expire | permission-fixes-2026-12.md | still open | Only `path`/`worktree` entries expire (item 4). Not in step 4's list, but it is their module. |
| `REVIEW_FAILURE_SAYS` English only | permission-fixes-2026-12.md | out of scope | Settings pages are English-only by design |
| Code-chip overhang (desktop) and iOS `InlineCodeBox` left clip | perm-card-code-chips.md | owned by step 5 | in step 5's list |
| Card's raw tool name; stale `DISALLOWED_TOOLS` names | claude-sdk-artifacts.md Q5/Q8, -2.md Q3 | owned by step 4 | in step 4's list |
| Engine daemon plist `ProcessType` | claude-sdk-artifacts-2.md Q1, scan-and-todo-2.md | owned by step 4 | in step 4's list |
| `read_declaration` / `describe_capabilities` still allowed; re-record the SDK fixture each bump | claude-sdk-artifacts(-2).md | out of scope | owner (answered: keep, accepted) |
| b7-076 / rt5-083 | permission-judge memory, plan brief | owned by step 4 | in step 4's list |

## Sync, e2e and startup reports

| item | source | status | evidence |
|---|---|---|---|
| Registry client: a sibling's dial success resets the backoff | e2e-sync-wedge.md "Open" | already fixed on main | `crates/sync/src/registry/actor.rs`: `Waited::Online` keeps the earned backoff (#115) |
| A born-encrypted chat may dial plaintext first on a device that opens it before its row arrives | e2e-sync-wedge.md | still open (inferred, unverified) | e2e area, not in step 3's list |
| `ChatClient::connect_*` waits for the lease with no own deadline | e2e-sync-wedge.md | still open (low) | the engine's 60 s join timeout surfaces it as "chat2 join timed out; retrying" |
| `NavigationChromeTests…AnimatedPushAndPop` under load; `NotificationNavigationTests` | e2e-sync-wedge.md, tool-catalogue.md, antigravity-fixes-step3.md, topic-card-b.md | owned by step 2 | iOS flakes |
| iOS `sealedForWrite` drops clears; `summary.rs:398` RMW | boot-recovery-sealer.md | owned by step 3 | in step 3's list |
| Held values are not persisted (lost at restart without a key); `recover_goals` held path has no e2e test | boot-recovery-sealer.md | still open | Stated limits. Persisting held values is a design choice of the sealer, and the test gap needs the two-engine rig. Close to step 3's work, but not in its list. |
| `sleep(2ms)` / `sleep(3ms)` pauses in `crates/doc/src/registry/tests.rs`; the 100 ms pause in `e2e/conversion.rs` `restart` | boot-recovery-sealer.md | owned by step 2 | sleep-then-assert |
| `fd-burst` not verified: headed UI, production Edge, Linux, e2e chat under the cap | fd-burst-report.md | out of scope | verification only |
| Linux engine `it` SIGSEGV | linux-userns-sandbox.md | owned by step 1 | |
| `userns-disabled` system-wide switch in Settings | linux-userns-sandbox.md | owned by step 5 | |
| AppArmor install via pkexec | linux-userns-sandbox.md | out of scope | owner design decision |
| Runtime upgrade: the SDK bump blocked | runtime-upgrade.md | already fixed on main | 0.3.346 (claude-sdk-artifacts) |
| Runtime upgrade: the bash hang fix not on the branch | runtime-upgrade.md | already fixed on main | `9e94afc2` (cherry-pick of `ac73f7a9`) |
| Proxy guard has a DNS-rebinding window | runtime-upgrade.md | still open | security hardening in the Runtime proxy; not a small change, and it needs the staged permission suite outside the sandbox |
| Landstrip's new macOS controls not probed old vs new; old desktop vs new Runtime; no live subagent answer or web search | runtime-upgrade.md | out of scope | verification only |
| Landstrip licence wording (LGPL-2.1 vs 3.0) | runtime-upgrade.md | out of scope | owner |

## Tools, todo, topics, providers

| item | source | status | evidence |
|---|---|---|---|
| TodoWrite on the Claude runtime (`CLAUDE_CODE_ENABLE_TASKS`) | scan-and-todo.md | already fixed on main | `pi-runtime/claude-driver/driver.ts:512` |
| ripgrep `/`-anchoring of deferred `**` patterns | scan-and-todo.md, -2.md | already fixed on main | `ae720ef8`; `policy/deferred-globs.test.mjs` in `npm test` |
| Walk cap: open each consent folder with a timeout (B) or skip them (C); skip Desktop/Documents/Downloads | scan-and-todo(-2).md | out of scope | owner (part done: `86ecec19`, `3ead3dce`) |
| "3/3 done" could read "All 3 done"; map the CLI's Task tools | scan-and-todo(-2).md | out of scope | owner wording / design |
| Round 2's staged driver took >20 s to be ready | scan-and-todo-2.md §4 | not reproducible | ready in 1.2–1.5 s in round 3. The leak that hung the suite is fixed (try/finally). |
| `ripgrep-fetch.test.mjs` skips without a ripgrep | scan-and-todo-2.md | out of scope | by design |
| The Pi extension host fetching ripgrep, live | scan-and-todo-2.md | out of scope | verification only |
| Kept fields for some `unknown` tools; `request_permission` counted as a question | tool-catalogue.md | out of scope | owner |
| A script chip's detail lists tool identifiers | tool-catalogue.md | out of scope | by design (a detail) |
| send_message / reply_message keep no text; `exec` vs `Bash` caps | tool-kept-input.md "Open" | already fixed on main | follow-ups `b3f5ad08`, `fdb39c20` (200 chars, one command cap) |
| One `headerChars` (80) serves the narrower iPhone header | tool-kept-input.md | already fixed on main | `kept.headerChars` is `{desktop, compact}` (`tool-kept-input-v1.json` about) |
| Generic MCP args residual risk | tool-kept-input.md | out of scope | owner (`maxKeys: 0`) |
| iOS typed tool rows never expand | branches memory, plan brief | owned by step 5 | |
| Topic card owner questions (count line language, markdown summary, inline code, reserve width, CJK spacing, muted tone, focus mark, Tab leaving the history, fence line height) | topic-card-b/b2/b3.md | out of scope | owner (several already answered by B2/B3) |
| Topic abstract ellipsis (gpui doesn't budget its own "…"); Tab focus trap; search highlight / decisions count / "Summarizing…" | topic-card-b.md, plan brief | owned by step 5 | |
| Topic abstract width 113 vs 92 | plan brief | out of scope | owner |
| dev-capture `press COMBO` (key down and up) | topic-card-b3.md Q4 | still open (dev tooling) | the rig's `key` sends key-down only |
| iOS Providers list every provider; "can't start" link to Permissions | defaults-and-agy-provider.md | owned by step 5 | |
| Release order, Work directly on untouched devices, release note, Antigravity row actions, on-but-not-connected | defaults-and-agy-provider.md | out of scope | owner |

## Also not in scope, as the brief says

Workspace threads design, E2E `auto`, the `pulldown-cmark` pin until 0.14, the September branches. Each of these
is an owner design decision or waits on an outside event.

## Observed while gating (for step 2)

The full engine `it` run (238 s under load) had 4 failures. All 4 pass alone:

- `bots::topics::idle_gap_starts_a_new_topic`;
- `demos::turn_changes::every_round_records_what_it_changed`;
- `turns::goals::a_goal_survives_an_engine_restart`;
- `turns::command_signatures::runs_launch_from_signed_records_not_the_row`.

The last one also failed **1 of 10 runs alone**. It reads the harness's request log once, right after the command
resolves (`command_signatures.rs:318`), and the run may not have reached the harness yet. That is a read-once race
in the test, and none of these tests touch the startup retry. They belong to step 2's flaky-test work.

## Gates

| gate | result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| engine `it`, outside the sandbox | `turns::restart_resume` 10/10. Full suite: 450 passed, 4 failed (the four above, each passes alone). |
| `cypher-ui` lib, `transcript::scroll::tests` + the Botboard test | 15/15; then the whole lib, 1406 passed, 1 ignored (binary built after every UI edit) |
| `cargo test -p cypher-engine --lib` | 575 passed, 2 ignored |
| `npm --prefix pi-runtime test` | 861/861 after `f34c04a5`, 862/862 after `46724b89` |
| iOS `SideChatTests`, `ModelPickerTests`, `AntigravitySnapshots`, private simulator `0BB15678-…` (iPhone 17, iOS 27.2, Xcode 27.2) | 11 run, 0 failures (3 snapshot tests skip without their env var) |
| iOS UI: `ModelPickerUITests` and the screenshot rig, same simulator | passed |
| `swift-format lint --strict` (the four Swift files) | clean |
| `cargo clippy -p cypher-engine -p cypher-ui --all-targets --locked -D warnings` | clean |
| CI's headless clippy shape for the engine (`--no-default-features -p cypher-engine --all-targets`) | clean |
| `python3 scripts/tests/check-doc-links.py` | verified |
| Edge | comment-only changes; no Edge test was run |

## For the owner

1. **The dock `@` picker in a workspace chat.** Decide the path form for a granted project's file and which roots
   are searched. Recommendation: search the root picked in the dock (the Files/Git pick) and insert an absolute
   `cypher-file:` path for any root other than the chat's cwd.
2. **R8-3 ripgrep fetched twice on a fresh agent dir.** Recommendation, as in round 8: (a) a lock file around the
   download.
3. **The agy outbox.** The background outbox in memory, and `/orchestrate`/`/subagents` on agy, for the next agy
   round.
4. Everything marked "out of scope (owner)" above is unchanged and is still the owner's.

## Housekeeping found in the reports (not touched)

These are leftovers the earlier steps listed. Deleting any of them needs the owner or an approval.

- **Simulators:** `agy-round4-ios` `2A732BDF`, `agy-round-5c` `D99DBC98`, `agy-round-5a2-ios` `C13EC0A7`,
  `agy-round-5-ios` `90975C5A`, `agy-round6-audit` `DA0A00D4`, `agy-ios-3b` `F6C6C50A`, `tool-catalogue-ios`
  `798CAA4A`, `tool-kept-ios` `02458580`, `permission-card-2-ios` `6288D850`.
- **Dev data:** the `~/.cypher-development/local-*` instances named in each report.
- **Owner accounts:** the private test artifacts on the owner's claude.ai account (claude-sdk-artifacts, -2), and the
  agy conversations from the checks.
- **This step's own:** simulator `leftover-audit-ios` `0BB15678-944A-4603-A3E1-F3145C681CF0` (shut down at the end,
  not deleted), and `target/` (build cache, `target/audit/` logs). No dev instance was started.

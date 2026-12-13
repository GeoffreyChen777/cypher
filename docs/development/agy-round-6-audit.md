# agy round 6, step 2: live audit of the Antigravity experience

Branch `cypher/agy-round-6` @ `1c9ca043` (step 1's merge of round 5a + main 585199ac, Pi Runtime 1.10.0.1).
**Audit only, no fixes.** Run 2026-12-13, 11:19–12:05 UTC, on the Mac mini. Model answering: `PI_MODEL=claude-opus-5-5`.

Real agy 1.5.25 (`/opt/homebrew/bin/agy`), unmodified, over ACP with the `cypher-antigravity` 1.0.2 plugin,
hooks and MCP. Model Gemini 4 Hydrogen only. agy's OAuth/keyring files and `~/.gemini` (other than reading
the plugin state through the app) were never touched. No AI credits or paid models were enabled.
About 16 agy turns were used, plus 2 Claude turns as a reference.

Screenshots are in `docs/development/agy-round-6/` (scaled to 1200 px wide). The raw captures are in
`target/agy-round6/shots/` (untracked). The driver trace is `target/agy-round6/driver.log`.

## Findings

Severity: **P1** broken or blocking (or a security-model hole), **P2** clearly wrong or confusing, **P3** polish.
"shared" means the same behaviour shows on a Claude chat, so the fix is not agy-only.

| id | scenario | what happened vs expected | evidence | sev | suspected root cause (file:line) |
|---|---|---|---|---|---|
| A1 | tools: escalated bash | **Repro:** agy chat, permission control on (fresh-instance defaults: every approval `assisted`, no judge model). Prompt: "with bash, run: `date > <path under /private/tmp outside the project>/stamp.txt`". **Actual:** the sandboxed run is refused (`Operation not permitted`). The model retries with `escalate`, and that run goes **outside the sandbox with no card at all**. The chip says "Outside the sandbox ✓" with "Allowed by: inspection" and "[permissions] Ran outside the sandbox (it only inspects)". The file was written. **Expected:** a command with a `>` redirection into a path the real sandbox refused is not an "inspection". It asks (escalation card 3), or is denied. The same line on a Claude chat stays blocked (`06-claude-ref.png`), but Claude didn't escalate there, so whether Claude would auto-run it is **not verified**. | `08-esc-run-detail.png`, `07-esc-20s.png` | **P1** (shared policy) | Policy and real sandbox disagree about `/private/tmp`. `policy/sandbox.ts:483` `tempDirs()` lists `/tmp` and `/private/tmp` as "temp directories every command may write". So `redirectProblem` (`policy/core.ts:2353-2364`) finds no problem with the redirect, and `checkCommand` (`policy/core.ts:3328`, `3342-3350`) classifies `date` (an `INSPECT` entry, `policy/packs.ts:184`) as an inspection, with `escalated` making `needed=true`, so it returns `kind:"outside", inspected:true`. The Landstrip 0.23 profile, though, refused the write in the sandbox. Either the profile no longer grants `/private/tmp/**` (or that subtree), or a deny anchor covers it. Fix both sides: the policy's write verdict must match the profile actually generated. An inspection line with **any** write redirection should never be promoted to "outside" without the owner. Label text: `tools/checked-tools.ts:425`. |
| A2 | tools: network | **Repro:** network mode `open` (default). Bash on agy: `curl -sS -m 8 https://example.com`. **Actual:** `curl: (6) Could not resolve host: example.com`. Nothing asks and nothing says the network was blocked. **Same on a Claude chat** (`06-claude-ref.png`). **Expected:** open mode reaches the network. | `05-tools-end.png`, `06-claude-ref.png` | **P1** (shared) | DNS on macOS goes through the `mDNSResponder` Unix socket. The profile built in `policy/sandbox.ts:425-431` sets `allowAllUnixSockets:false` and an empty `allowUnixSockets` list. Under Landstrip 0.23 (new with #114) that likely blocks name resolution even with `allowNetwork:true`. Verify with a plain `nslookup`/`curl https://1.1.1.1` in the sandbox, and add `/var/run/mDNSResponder` (or Landstrip's own DNS allowance) when the network is open. Not verified which. |
| A3 | tools: first bash call | **Repro:** a fresh engine dir, first Cypher bash call on agy. **Actual:** the call sits on a spinner for **60.15 s** (`permissions.compile →` 11:27:55.788, `← settled` 11:28:55.942) with no word on the chip about why. Pi's ripgrep *was* fetched (11:27:09, 0.5 s). The resulting home index has only 12 files. **Expected:** first command in a few seconds, or a visible "indexing sensitive files…" state. And an index that timed out should be marked partial, not trusted for 10 min. Round 5 saw the same 60 s and expected #113 to fix it. It did not. | `04-tools-30s.png`, driver.log lines 11:27:55–11:28:55 | P2 (shared) | `policy/discover.ts:416` `listMatching(..., timeoutMs: 60_000)` over the whole home. The walk still hits the 60 s cap on this machine (large `~/.cypher*` worktrees, `~/Library`). After the timeout the partial file list is written as a fresh index (`discover.ts:417-423`, `HOME_INDEX_MAX_AGE_MS` `discover.ts:382`). Prune more of the home walk (worktree `target/`, `node_modules`, `Library/`), compile without blocking on the index, and say so on the chip. |
| A4 | control: refused start (known item) | **Repro:** permission control off, agy model, send "Say hi in five words." (a single message, no steers). **Actual:** **two identical red "Error" cards** with the permission-control text, plus "Run failed" plus the composer's own permission line: the same fact shown four times. **Expected:** one Error card (or none, given the composer line already says it before the send). Round 5's "probably one card per refused dispatch" guess is wrong: it happens with one dispatch. | `02-perms-off-send.png` | P2 (shared: every runtime) | `crates/doc/src/parts.rs:488-503`: `AgentEvent::Error{message}` pushes an Error part, **and** `AgentEvent::Done{error: Some(message)}` pushes a second one with the same text. Every harness emits the pair: agy `agy-driver/mapper.ts:350-354` `fail()`, Claude `claude-driver/mapper.ts:168,338`, the engine's own `start_failed` `crates/engine/src/session/engine/run_task.rs:404-428` and `crates/harness/src/claude/session.rs:645-646`. Fix once in the fold: skip the Done error when it equals the last Error part of the segment. Check the iOS fold for the same twin. |
| A5 | setup: permission control off | Sending is allowed even though the composer line says agy chats start only with permission control on. The run then fails (A4). **Expected:** Send disabled (or a one-click "Turn on" in the line), as with other preconditions. | `01-picker-agy-perms-off.png`, `02-…` | P3 | Composer line `crates/ui/src/composer/render.rs` (Antigravity control line) is informational only. Driver refusal: `agy-driver/driver.ts:451-454`. |
| A6 | tools: 3-minute MCP cap (known item) | **Repro:** agy chat: "Use your bash tool once to run exactly: `sleep 200 && echo finished`". **Actual:** after exactly 180 s agy cuts the call (`MCP tool call to server "cypher" timed out after 3m0s`). The driver logs `abandoned … → aborted` (11:33:03). The model reports a timeout. Nothing told the model beforehand, so it could not split or background the command. **Expected:** Cypher bash's description on agy says "a single call is cut at 3 minutes: run longer work with `&` and poll, or split it". | `09-long-command.png`, driver.log 11:33:03 | P2 | The cap is only in comments (`agy-driver/driver.ts:237`, `agy-driver/subagents.ts:64-66`). The prompt note `toolSplitNote` (`agy-driver/driver.ts:129-141`) mentions `&`/`kill` but not the cap, and the bash tool description agy receives (mcp-bridge → `tools/checked-tools.ts`, shared text) has no agy-specific line. |
| A7 | tools: `code_search` / `read_terminal` always ask (known item) | **Code-read; not reachable live.** Asked to use `code_search`, Hydrogen answered "I do not have a code_search tool available in my toolset" (`16-code-search.png`), so agy 1.5.25 did not offer it in this session. By code, both names are absent from `AGY_POLICY_TOOLS`, so any call goes to `owner(... "it is an Antigravity tool Cypher has no rule for")` with `asksEveryCall: true`: a card on **every** call, no "Allow for this chat". **Expected:** `code_search` is decided as Pi's `grep` (a read of its `SearchPath`), and `read_terminal` is denied with the shell pointer like `command_status`. | `16-code-search.png` (not offered) + code-read | P2 | `agy-driver/policy-host.ts:89-145` (table lacks `code_search`, `read_terminal`), fallback `policy-host.ts:293-296`, `owner()` `policy-host.ts:343-349`. Display side already knows both (`protocol/vectors/tool-display-v1.json:115,119`). |
| A8 | iOS: agy settings (known item) | **Code-read.** iOS has no Antigravity settings page: no enable switch, app/plugin/account state, sign-in command or plugin connect/disconnect. The only agy surfaces are the picker's read-only note row (`apps/ios/Cypher/Composer/ModelPickerSheet.swift:155-178`) and the control line (`apps/ios/Cypher/Composer/AntigravityControlLine.swift`). The permission page opens on the host device (`apps/ios/Cypher/Permissions/PermissionSettingsView.swift:18`). **Expected (owner decision):** at least a read-only device page mirroring desktop's Agents → Antigravity rows (`crates/ui/src/settings/antigravity.rs`), from `GetAntigravityStatus`. | code-read | P2 | No iOS view reads `GetAntigravityStatus` beyond the picker note (`apps/ios/Cypher/Composer/ModelPickerSheet.swift:24-30`; `grep -ril antigravity apps/ios/Cypher` finds no settings view). Desktop: `crates/ui/src/settings/antigravity.rs`. |
| A9 | control: Stop | **Repro:** agy chat, "Write a 400-word story about a lighthouse.", Stop after 5 s. **Actual:** the turn stops (only a "Thought" row, no text, no "Stopped" mark: `17-stop.png`). The **next** prompt ("1) generate an image… 2) schedule…") makes agy first write the whole stopped 400-word story, then answer the new request ("Regarding your second request: …"). That spends quota on what the owner cancelled. **Expected:** a stopped request stays stopped, as on Pi/Claude. | `17-stop.png`, `18-image-schedule.png` | P2 | `agy-driver/driver.ts:967-985` `interrupt()` sends `session/cancel` only. agy keeps the cancelled user prompt in its history with no reply, so the model answers it at the next prompt. Mark it on the next send, e.g. prefix "(The previous request was stopped by the user; don't continue it.)". The mapper knows a turn was interrupted (`mapper.interrupted()`). |
| A10 | control: several steers | **Repro:** "Write a numbered list from 1 to 30…", then 2.5 s later "Steer one: stop at number 5." and "Steer two: answer in French." **Actual:** the 1–30 list completes first. Then **both Steer bubbles are stacked together**, and the two answers are glued into **one** markdown list: English 1–5 then French as items 6–10. **Expected:** each steer's boundary before its own answer (Steer one → English 1–5, Steer two → French 1–5), or at least a paragraph break between the replies. | `11-steers-top.png`, `12-steers-later.png` | P2 | `agy-driver/mapper.ts:127-158`: `crossSteers` flushes **every** crossed steer in one `while` (`mapper.ts:155-158`) before the next chunk, so both Steered lines land together. The replies' text then goes into the same `turnText` (`mapper.ts:167`) with no separator, so the renderer reads one list. |
| A11 | tools: permission card on agy | The card's "Approval required" says "Automatic review unavailable (**the reviewing model returned an error**)". On a fresh install every approval is `assisted`, and agy never runs the judge (`agy-driver/runtime.ts:5-6`). With no judge model configured and no Pi provider, every agy ask shows this error wording. `judge-health.json` records it as a failure ("requests went to you"). **Expected:** a plain "No reviewing model is set up, so you decide" (not an error), and Settings → Permissions pointing at the judge-model setting for agy users. | `07-esc-20s.png` | P2 | Wording key `policy/card.ts:810` (`unavailable:error`), chosen when the judge call throws for lack of a model. The cause should be `unavailable:none` (or a new key) when `judgeModel` is empty and no provider serves one. |
| A12 | tools: card "Requested by" | Shows `Antigravity · gemini-4-hydrogen` (the raw model id). The picker and composer say "Gemini 4 Hydrogen". The message footer also shows the raw id `claude-fable-5-2` (`15-back-to-agy.png`). **Expected:** the display name. | `07-esc-20s.png`, `15-back-to-agy.png` | P3 | `agy-driver/driver.ts:472` passes `config.model` (id) to `AgyPolicy`. The card shows it verbatim. |
| A13 | normal chat: auto title | **Repro:** any agy chat on an instance with no Pi provider (but a Claude subscription). **Actual:** title generation fails 3× (`no helper model for an Antigravity run: the background model service serves none (set a title model)`), and the chat is titled with the raw first prompt ("Say hi in five words."). Nothing in the UI says why. **Expected:** a generated title (the Claude subscription could serve it), or a one-time hint to set a title model. Progress readings/summaries are the same path. | headless log 11:25:05–07 | P2 | `crates/engine/src/session/helper_model.rs:97-103` refuses any non-service helper for an agy run. The background model service doesn't fall back to the Claude subscription. Retries: `crates/engine/src/session/titles.rs`. |
| A14 | tools: chip and group wording | (a) A background subagent's chip shows a green ✓ right after start ("Subagent research ✓"), while the result arrives later. (b) The status pill reads "✓ **1 subagents**". (c) A blocked-then-escalated bash keeps one chip, and the first "Blocked by the sandbox" state is replaced in place (`07` vs `08`), so the group header ends up "Ran 1 command · … · 1 outside the sandbox" with no trace of the refusal except inside the detail. | `13-subagent-rows.png`, `08-esc-run-detail.png` | P3 | (b) `crates/ui/src/subagents.rs:472` (no singular). (a) the background start returns at once (`agy-driver/subagents.ts:64-66` `backgroundByDefault`), and the chip maps that as completed. Give it a "Started" state. |
| A15 | tools: Read chip path | The Read chip shows the full absolute path (`/private/tmp/claude-501/-Users-…/036fc…`), truncated so the file name is lost. Claude/Pi chips show the project-relative path. | `07-esc-20s.png`, `08-…` | P3 | The agy `read_file` input key is `AbsolutePath`/`Path` (`agy-driver/policy-host.ts:91-93`). The display row `protocol/vectors/tool-display-v1.json` (read) takes the detail verbatim. Relativise to cwd as Claude's `file_path` is. |
| A16 | setup: model picker | (a) In a new draft, clicking the Antigravity rail icon only to *look* switches the composer to Gemini 4 Neon. Escape keeps it (`01-…` then the composer shows Neon). (b) The agy default is **Gemini 4 Neon**, not the free-quota Hydrogen. (c) Every agy row's subtitle is the raw tier id `Antigravity · g1-ultra-tier`. | `01-picker-agy-perms-off.png` | P3 | (a) `crates/ui/src/pickers/selections.rs:157-167` `pick_provider` calls `pick_harness` for an uncommitted chat. (c) the row subtitle takes the tier id from `crates/engine/src/rpc/antigravity.rs:283-326`. Show a human tier label once, in the group header. |
| A17 | setup: Settings → Agents | The section header still says "Manage Cypher's isolated Pi runtime for this device" above the Antigravity block. "System prompt … added to every Pi chat" omits that the driver also appends it to agy chats. The account row shows "Not checked / Working…" for ~5 s on each visit before "Signed in · Google AI Ultra". There is no permission-control row, though agy depends on it. | `10-settings-account.png` | P3 | `crates/ui/src/settings/harnesses.rs:351`, `crates/ui/src/settings/system_prompt.rs:304`, agy append `agy-driver/driver.ts:592`. Account probe on open: `crates/ui/src/settings/antigravity.rs`. |
| A18 | control: slash menu | `/explain` and `/scripts` are listed greyed out with "Not on Antigravity chats yet", and `/fast` with "Fast mode is for Claude chats". `/compact` works ("Context compacted" notice, `14-slash.png` then live). Fine as a design, but the menu is longer than what works. Owner decision: hide or keep. | `14-slash.png` | P3 | `crates/ui/src/composer/slash.rs` (runtime gating). |
| A19 | tools: images / schedule | `generate_image` was not offered by agy 1.5.25 to Hydrogen in this session. The model tried agy's `invoke_subagent` "image-generator" (denied with the subagent pointer) and then told the owner "image generation … is turned off in Cypher", which is not true. The schedule request was answered with "create a routine in your Cypher workspace" (the pointer works), but with no link or name of the routines feature. | `18-image-schedule.png`, driver.log 11:45:07 | P3 | Deny text `AGY_POINTERS.subagent`/`schedule` (`agy-driver/policy-host.ts`, pointer table). The subagent pointer could say "image generation is Antigravity's `generate_image`, which this model doesn't offer". |

Counts: **P1: 2** (A1, A2: both in the shared policy/sandbox, so Pi and Claude chats are hit too), **P2: 9** (A3, A4, A6,
A7, A8, A9, A10, A11, A13), **P3: 8** (A5, A12, A14, A15, A16, A17, A18, A19).

## Known open items, as asked

| item | status |
|---|---|
| 3-min MCP cap not stated in Cypher bash's description on agy | **Confirmed live** → A6 |
| Duplicate Error cards on a refused start | **Confirmed live, root-caused** (one dispatch, two cards; every runtime) → A4 |
| `code_search` / `read_terminal` always ask | **Code-read** (agy 1.5.25 did not offer `code_search` to the model) → A7 |
| iOS has no agy settings page | **Code-read** → A8 |

## What works well

- A normal turn: streaming, a thought row, clean markdown and a code block, 11 s total for a read + answer (`03-turn1-mid.png`).
- `update_steps` → "Tasks 0/3 done" chip from the shared todo table. The notes MCP server via agy (`count_words`), and `search_web`.
- The sensitive-file read (`.env`) gets a card in permission card 3's format: header, title, five fields, required line,
  Deny / Deny and stop / Allow for this chat / Allow once (`07-esc-20s.png`). "Allow once" is reflected on the chip.
- `ask_question` → the Question card with 1–2 / esc. The answer reached the model.
- A background subagent by default, "1 running" pill, and its result delivered into the parent as a new turn (`13-subagent-rows.png`).
- `/compact` → "Context compacted".
- A model switch mid-chat, agy → Claude → agy, with context carried both ways and a one-line notice each time
  ("Continued on Claude Code / on Antigravity from the earlier conversation", `15-back-to-agy.png`).
- agy's 180 s cut is handled cleanly (the call is abandoned, the turn goes on, no hung chip).
- Plugin 1.0.2 state, agy version and path, and sign-in state all correct in Settings (`10-settings-account.png`).

## Not covered, and why

- **agy missing / not signed in / old plugin 1.0.1**: not simulated. `find_agy` (`crates/harness/src/agy/detect.rs:37-43`)
  falls back to fixed paths (incl. Homebrew), so a PATH without agy does not hide it. No env override was found
  (`CYPHER_AGY_PATH` is set by Rust for the driver, not read for detection). Not touching the owner's agy or
  plugin was a hard rule. A dev-only override for detection would make these testable.
- **Resume after an app/engine restart**: not run. Stopping my UI/engine needs a process kill outside the sandbox,
  and the unattended rules ruled out approval-bound steps at the end of the window.
- **Attachments/images, memory, a workspace thread on agy, filtered-network mode, Deny / Always on an escalation card**:
  not reached in the time box. A1 means the escalation card never appeared at all.
- **iOS live leg**: not done. The phone leg is over 25 min (build + pairing), so iOS is covered by code reading only (A8).
  Simulator `agy-round6-audit` was created and booted for step 4.
- **Latency to first token** was not measured separately. Whole turns: 11 s (read + answer), 1 m 19 s (plan + bash + MCP + search,
  60 s of it A3), 47 s (subagent + question).
- **Cost/quota messages**: none appeared in about 16 turns. See the tier note below.

## Where the brief was wrong

- "signed in with their free Google account … free quota only": agy reports the account as **Google AI Ultra**
  (`GetAntigravityStatus` → `"tier":"Google AI Ultra"`, picker rows `g1-ultra-tier`, `10-settings-account.png`).
  I used Hydrogen only and enabled nothing, but the account is not on the free tier as agy sees it.
- "Turn permission control ON (… agy refuses to start then)": correct, but the fresh defaults also set every
  approval to `assisted` with no judge model, which on agy produces A11 on every card.
- "check the 'two identical Error cards' seen in round 5" was framed as steers-related. It reproduces with a single
  message and is not agy-specific (A4).
- "`dev-instance.sh capture`" can't write captures to `target/agy-round6/shots/` (the capture dir is fixed to the
  UI data dir). Its `drive`/`capture` also fail in the sandbox (the pid check needs `ps` of another process). I used
  a copy, `target/agy-round6/dev-instance.sh`, with only `capture_dir` and the `cd` changed, plus `drive.sh` writing
  the driver's `cmd` file directly.

Aside, not an agy finding: `python3 scripts/tests/check-doc-links.py` fails on HEAD `1c9ca043` with 2 broken citations,
both in step 1's own report: `docs/development/agy-round-6-merge.md:75` (`docs/development/flaky-tests.md`) and `:77`
(`docs/notes.md`). The report names the files it fixed in backticks, so the checker reads them as citations. Step 3
should reword those two lines. This report itself passes the checker.

## The instance `agy-round6` (left running)

- launchd label `dev.cypher.agy-round6`, plist `target/agy-round6/dev.cypher.agy-round6.plist` (one-shot, ProcessType Interactive).
  It runs `target/agy-round6/dev-instance.sh start` with `CYPHER_DEV_INSTANCE=agy-round6`, `CYPHER_HARNESS=pi`,
  `CYPHER_PI_RUNTIME_DIR=target/agy6/stage` (this head's Runtime files, Node 24.24.0) and
  `CYPHER_AGY_DRIVER_LOG=target/agy-round6/driver.log`.
- Engine dir `~/.cypher-development/local-engine-agy-round6`, UI dir `~/.cypher-development/local-ui-agy-round6`.
  Capture dir: `target/agy-round6/shots/`. Drive it with `target/agy-round6/drive.sh "<line>" …` (dev_capture commands;
  coordinates are logical px of the 1200×800 window).
- Setup helper `target/agy-round6/setup.sh perms-on|perms-off|agy|space|mcp|status|get`. Chat helpers
  `target/agy-round6/send.py` (agy) and `send-claude.py` (Claude, Opus 5.5) take `create <id> <title>` / `run <id> <prompt>`.
- State: Antigravity enabled, permission control **on** (approvals `assisted`, no judge model), space `agy-round6-space` at
  the scratch project `/private/tmp/claude-501/-Users-administrator--cypher-worktrees-cypher-cypher-agy-round-6/036fc834-4027-46dd-99e9-ee5b923e85e2/scratchpad/agy-round6-project`
  (has a test `.env`), MCP server `notes`. Chats: "Say hi in five words." (agy), "agy long command" (agy, switched to Claude and back),
  "Claude reference" (Claude). One stray file written by A1: `…/scratchpad/outside/stamp.txt`.
- Restart: stop with `CYPHER_DEV_INSTANCE=agy-round6 target/agy-round6/dev-instance.sh stop all` (outside the sandbox), then
  `launchctl bootout gui/501/dev.cypher.agy-round6` and `launchctl bootstrap gui/501 target/agy-round6/dev.cypher.agy-round6.plist`.
  The plist PATH has a no-op `cargo` shim, so build first with `target/agy-round6/build-app.sh`.
- iOS simulator: `agy-round6-audit`, UDID `DA0A00D4-4F9C-47AA-A13A-BAAF5A5100DF` (iPhone 17, iOS 27.2), booted, no app installed yet.

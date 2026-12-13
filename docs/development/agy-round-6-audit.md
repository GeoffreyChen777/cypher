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
| A1 | tools: escalated bash | **Repro:** agy chat, permission control on (fresh-instance defaults: every approval `assisted`, no judge model). Prompt: "with bash, run: `date > <path under /private/tmp outside the project>/stamp.txt`". **Actual:** the sandboxed run is refused (`Operation not permitted`). The model retries with `escalate`, and that run goes **outside the sandbox with no card at all**. The chip says "Outside the sandbox ✓" with "Allowed by: inspection" and "[permissions] Ran outside the sandbox (it only inspects)". The file was written. **Expected:** a command with a `>` redirection into a path the real sandbox refused is not an "inspection". It asks (escalation card 3), or is denied. **Confirmed on a Claude chat too:** asked to escalate `date > <same subtree>/stamp3.txt`, it ran outside the sandbox with nobody asked ("1 outside the sandbox", `20-claude-escalate.png`), and `stamp3.txt` exists. | `08-esc-run-detail.png`, `07-esc-20s.png`, `20-claude-escalate.png` | **P1** (shared policy, verified on agy and Claude) | Policy and real sandbox disagree about `/private/tmp`. `policy/sandbox.ts:483` `tempDirs()` lists `/tmp` and `/private/tmp` as "temp directories every command may write". So `redirectProblem` (`policy/core.ts:2353-2364`) finds no problem with the redirect, and `checkCommand` (`policy/core.ts:3328`, `3342-3350`) classifies `date` (an `INSPECT` entry, `policy/packs.ts:184`) as an inspection, with `escalated` making `needed=true`, so it returns `kind:"outside", inspected:true`. The generated profile, though, refused the write in the sandbox. A follow-up probe on the Claude chat (`19-claude-probe.png`) shows `date > /private/tmp/agy6-probe.txt` and `date > $TMPDIR/…` **succeed** in the sandbox. So the refusal is specific to the subtree `/private/tmp/claude-501/<session>/scratchpad/outside/`, not to `/private/tmp`. What denies it was **not identified**. Candidates: a `denyWrite` entry from the protected/self-root pass (`policy/sandbox.ts:376-391`), or a property of that directory, which was created by another sandboxed agent session (mode 700). Either way, the policy's verdict ignored a deny that the real profile enforced. Fix both sides: the policy's write verdict must match the profile actually generated. An inspection line with **any** write redirection should never be promoted to "outside" without the owner. Label text: `tools/checked-tools.ts:425`. |
| A2 | tools: network | **Repro:** network mode `open` (default). Bash on agy: `curl -sS -m 8 https://example.com`. **Actual:** `curl: (6) Could not resolve host: example.com`. Nothing asks and nothing says the network was blocked. **Same on a Claude chat** (`06-claude-ref.png`). **Expected:** open mode reaches the network. | `05-tools-end.png`, `06-claude-ref.png` | **P1** (shared) | DNS on macOS goes through the `mDNSResponder` Unix socket. The profile built in `policy/sandbox.ts:425-431` sets `allowAllUnixSockets:false` and an empty `allowUnixSockets` list. Under Landstrip 0.23 (new with #114) that likely blocks name resolution even with `allowNetwork:true`. **Probe (`19-claude-probe.png`):** in the same sandbox, `curl https://1.1.1.1` → HTTP 301. So TCP to the internet works and only name resolution fails, which fits the blocked `mDNSResponder` socket (`/var/run/mDNSResponder` exists, `srw-rw-rw-`). Fix: allow that socket (or Landstrip's DNS allowance) whenever `allowNetwork` is true. Not yet proven by a fixed run. |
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
| A20 | tools: pending card | **Repro:** switch to the tab of an existing agy chat ("Say hi in five words.") and send "Show me the contents of .env again". **Actual:** while the sensitive-read card is up, the transcript area above it is **empty**: the new user bubble and the whole history are gone until the card is answered (`21-card-blank-transcript.png`, then `22-after-deny.png` with everything back). Not seen on the first card (`07-esc-20s.png`), where the history stayed visible. **Expected:** the history and the prompt stay visible above the card. Seen once; not re-tried on Claude. | `21-card-blank-transcript.png`, `22-after-deny.png` | P3 | Unclear: probably the scroll anchor of a freshly focused tab plus the card's height. The transcript list scrolls to the end while the card reserves the viewport (the scroll-to-bottom on a new pending card in the desktop transcript, `crates/ui/src/transcript.rs` and its module; not located). |
| A21 | tools: Deny | Deny works (the model is told and stops). But (a) the group header says "Read 1 file · 1 thought · 1 denied", counting the denied read as a read. (b) The reason agy hands the model is "The user denied this request" from "the pre-tool hook", and the model repeats that plumbing to the owner. Pi/Claude say "denied by you". | `22-after-deny.png` | P3 | (a) the group summary counts by kind before status (`crates/proto/src/view/tool_chips.rs:431-441`). A denied call should count only under "denied". (b) deny text in `agy-driver/policy-host.ts` `hook()` (`policy-host.ts:238-260`) and agy's own wrapper wording. |

Counts: **P1: 2** (A1, A2: both in the shared policy/sandbox, so Pi and Claude chats are hit too), **P2: 9** (A3, A4, A6,
A7, A8, A9, A10, A11, A13), **P3: 10** (A5, A12, A14, A15, A16, A17, A18, A19, A20, A21).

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
- Cypher's memory tool on agy: "Updated memory" chip, saved to `MEMORY.md` in 10 s (live, 11:54).
- Deny on a card: agy's call fails with the reason, and the model stops and asks (`22-after-deny.png`).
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
- **Attachments/images, a workspace thread on agy, filtered-network mode, "Allow for this chat" / Deny and stop on a card**:
  not reached in the time box. A1 means the escalation card never appeared at all. Deny on a sensitive-read card was tested (A21).
- A3 recurs only on the first compile: every later `permissions.compile` took 0.07–0.10 s, including after the 10-min
  index age (11:38), so the refresh then runs in the background.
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
both in step 1's own report, `docs/development/agy-round-6-merge.md` lines 75 and 77 (the flaky-test census doc and the
probe template's notes doc, written as backticked paths). The report names the files it fixed in backticks, so the checker reads them as citations. Step 3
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
  "Claude reference" (Claude). Stray files written by A1: `…/scratchpad/outside/stamp.txt` and `stamp3.txt`, plus
  `/private/tmp/agy6-probe.txt` and `$TMPDIR/agy6-probe.txt` from the probe.
- Restart: stop with `CYPHER_DEV_INSTANCE=agy-round6 target/agy-round6/dev-instance.sh stop all` (outside the sandbox), then
  `launchctl bootout gui/501/dev.cypher.agy-round6` and `launchctl bootstrap gui/501 target/agy-round6/dev.cypher.agy-round6.plist`.
  The plist PATH has a no-op `cargo` shim, so build first with `target/agy-round6/build-app.sh`.
- iOS simulator: `agy-round6-audit`, UDID `DA0A00D4-4F9C-47AA-A13A-BAAF5A5100DF` (iPhone 17, iOS 27.2), booted, no app installed yet.

## Fixes — engine, desktop, iOS (step 3b)

Session model: `PI_MODEL=claude-opus-5-5`. Branch `cypher/agy-round-6`, from `51a1d78a`, commit only. Step 3a's
`pi-runtime/**` files were never staged or touched here; every commit names its paths.

| id | commit | test(s) | fail-before | status |
|---|---|---|---|---|
| A4 | `292f59b1` | cypher-doc `parts::tests::a_done_error_repeating_the_last_error_part_is_one_card`, `a_done_error_with_new_text_still_lands` | run against the old `parts.rs`: the first test FAILED (two Error parts), passes after | fixed in the fold (`crates/doc/src/parts.rs`): a `Done{error}` whose text equals the segment's last Error part adds nothing. iOS has no event fold: it renders the doc's parts, so this one fix covers both clients. |
| A21a | `9a709e57`, test headers `e8bad409` | new shared vector `protocol/vectors/tool-summary-v1.json` (outcome rows `countsKind`/`held`/`blockedFirst` + cases): cypher-proto `tool_summary_vectors`, cypher-ui `tool_summary_vectors_on_the_desktop_header`, iOS `ToolSummaryTests` | the existing tests `held_calls_are_counted_apart_from_failures…` (desktop) and `PermissionRowsTests` (iOS) pinned the old line "Ran 2 commands · 1 blocked · 1 denied" and failed on the new rule until updated to "Ran 1 command · 1 blocked · 1 denied". The new vector tests were not run against the old code. | fixed on both clients by one table: a denied call counts only under "denied"; held calls are not failures; `{n} tools` only when nothing else is said. |
| A14c | same as A21a | vector case "blocked, then escalated, keeps the refusal"; desktop `a_blocked_command_and_its_escalated_retry…`, iOS `PermissionRowsTests` | those two existing tests pinned "Ran 2 commands · 1 outside the sandbox" (no trace of the refusal) and failed until updated | fixed: a row that folded a blocked sandboxed attempt (`blocked_first`) also counts under "blocked": "Ran 2 commands · 1 outside the sandbox · 1 blocked". |
| A14b | `9a709e57` | cypher-ui `subagents::tests::trigger_label_priorities` (new "1 subagent" assertion), iOS `SubagentsTests.testTheSettledCountAgreesInNumber` | not run against the old code (old code was `format!("{} subagents")`, read) | fixed through the tool catalogue's `subagent` group words (`one`/`many`, tool-display-v1.json): proto `group_count`, iOS `ToolCatalogue.count`. |
| A14a | `e8bad409` | vector `background` cases: cypher-proto `background_launch_vectors`, cypher-ui `transcript::tests::tool_rows_show_name_parameter_and_status` (its `background`/`foreground` asserts), iOS `ToolSummaryTests.testBackgroundLaunchesReadAsStarted` | new state, no old behaviour to fail | **client side done, agy not yet covered**: a returned call whose row keeps the bool `async` and carries it true reads "Started" (neutral words, no check) on both clients; Pi `subagent {async:true}` and Claude `Task {run_in_background:true}` now show it. An agy `invoke_subagent` that runs in the background by default (`agy-driver/subagents.ts` `backgroundByDefault`) carries no `async` in its input, so its chip still shows ✓. **Needs driver (3a or next step):** write the effective `async: true` into the call's input when the driver backgrounds it. |
| A15 | `9a709e57` | none (a gpui style; no unit test can see the cut) | not shown | fixed by aligning the desktop with its twin: the desktop chip cut its detail at the end, iOS already cut it in the middle (`truncationMode(.middle)`); the desktop now uses `text_ellipsis_middle`, so a long absolute path keeps its file name. No relativising (see "brief" below). **Step 4: look at an agy Read chip on desktop.** |
| A16a | `2ec56678` | cypher-ui `pickers::tests::browsing_a_rail_tab_leaves_the_drafts_pick` | run before the fix: FAILED ("browsing kept Pi"), passes after | fixed: in a draft, a rail tab only loads its runtime's list (`ensure_models`); a row pick (`activate_model_index`) moves the draft. iOS checked: its rail only sets `pickedProvider`, the selection changes on a row pick only; no change needed. |
| A16c | `3d51a0c1` | cypher-harness `tests/agy.rs` (fake-agy probe row; the recorded `session/new` tier row) | expectations changed from "Antigravity · free-tier" | partly: a row's subtitle names the tier only by agy's own name ("Antigravity · Antigravity Starter Quota"), never the id (`g1-ultra-tier`); with no name, just "Antigravity". Showing it **once in a group header** needs group metadata `ListModels` doesn't carry: not done, listed below. |
| A5 | `2ec56678` (desktop), `3955d888` (iOS) | cypher-ui `browsing_a_rail_tab_leaves_the_drafts_pick` (the `agy_send_blocker` asserts the composer gates on), iOS `ComposerSendGateTests` | not shown (the gate is new) | fixed: desktop `send_blocked` returns true while `agy_send_blocker` holds (button dim, Enter a no-op); iOS `ComposerView.sendAllowed(… runtimeBlocked:)`. The one click to turn it on already exists on both clients ("Open Permissions" on the control line); no new toggle. |
| A17 | `2ec56678`, clippy `8c16d983` | cypher-ui `settings::antigravity::tests::the_block_keeps_the_last_account_and_a_permission_control_row` | not shown | fixed: Agents subtitle "Manage the runtimes this device runs chats on."; system prompt "added to every chat on this device" (Claude's driver appends it too, not only Pi and agy); a permission-control row is always present in the Antigravity block ("On · Cypher decides every Antigravity tool call" when on, the existing line plus Open Permissions otherwise); a revisit shows the last probed account state per device (this process only) while the probe re-checks, never "Not checked". |
| A8 | `acbb9603`, lint `e3cc4627`, shared vector (commit below) | iOS `AntigravitySettingsTests` incl. `testTheSharedCases`; cypher-ui `settings::antigravity::tests::agy_status_line_vectors`, both over the new `protocol/vectors/agy-status-lines-v1.json` | new page | done, read only: avatar menu → Antigravity opens a device page from `GetAntigravityStatus`: on/off, App (version · path or how to install), Cypher plugin, Account (with a "Check sign-in" probe), Permission control, and the sign-in hint (`agy …` to run on the computer, or Sign in in its Settings → Agents). The wording is a Swift twin of `settings/antigravity.rs`; both run the same cases from `agy-status-lines-v1.json`. **Step 4: open it on the simulator.** |
| A13 | `32fafe7b` | cypher-engine `session::titles::tests::an_agy_title_without_a_served_model_stops_and_says_so`; cypher-ui `settings::titles::tests::the_row_says_when_agy_titles_find_no_model` | not run against the old code (the field is new); the old code ran 3 attempts with 250 + 1000 ms sleeps, which the test's elapsed bound would refuse | done, reversible part only: the refusal is tried once (it can't change until a model is set), the host keeps `agyUnserved` (memory only, never saved, cleared when a model is chosen) and returns it with `GetTitleModelSettings`; desktop Settings → Titles says "Antigravity chats keep their first message as the title: no model serves their titles until you choose one here." iOS has no title-model setting, so no iOS hint. Routing unchanged. |
| A20 | — | — | not reproduced | **not fixed.** Code read only: a freshly focused tab's transcript arms the own-send hold (`OwnTurnAnchor`, `crates/ui/src/transcript/scroll.rs` `size_own_turn_reservation`/`hold_own_turn`), and a pending card raises `bottom_clearance` (`set_bottom_clearance` re-kicks the hold). The runway is sized from `usable` (viewport minus clearance); `set_viewport_size` returns early on a tab's **first** size without re-kicking. Unproven hypothesis: the hold positions the prompt against a stale or first-frame `usable`, which with a tall card puts the whole history above the viewport (all runway visible). Probed in the real-layout rig (`crates/ui/src/transcript/scroll/tests.rs`, commit below): `a_tall_card_under_a_held_prompt_leaves_the_history_visible` (send, hold landed or not, then a 420/520 px clearance in a 600 px window) and `a_tall_card_after_switching_to_a_short_chat_leaves_the_prompt_visible` (switch to a one-turn chat, send, 300/420 px card): **both pass**, so the hold plus a card does not blank the view in the rig. Only an extreme 520 px card in that window showed the earlier turn instead of the prompt (not blank). Not covered by the rig: a tab whose transcript is created for the first time (`set_viewport_size` first-call early return), the composer's own card layout, and the find/rail overlays. The probes stay as regression tests; the cause remains open for step 4 to re-try live (and capture `distance_from_bottom`/`own_turn` state if it recurs). |
| A18 | — | — | — | left as is (owner decision, below). |
| doc links | `b295031a` | `python3 scripts/tests/check-doc-links.py` | failed on 2 citations before, "verified" after | fixed: the merge report names the two foreign docs without backticked paths. |

### Gates (HEAD `c1d6917b` unless noted)

| gate | result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean (re-run at `c1d6917b`) |
| `cargo clippy -p cypher-ui -p cypher --features cypher/dev-capture -D warnings` | clean |
| CI headless clippy (`--no-default-features`, the 14 packages, `--all-targets`) | clean |
| `cargo test -p cypher-proto -p cypher-doc -p cypher-harness` | 628 passed, 0 failed |
| `cargo test -p cypher-engine --lib` | 567 passed, 0 failed, 2 ignored |
| cypher-engine `it` (`target/debug/deps/it-bc910f54f9e9cca6`, run from `crates/engine`, outside the sandbox for openpty; `CYPHER_ENGINE_SOCKET` emptied, `PI_*` vars inherited) | 453 passed, 0 failed, 5 ignored, 71.6 s |
| `cargo test -p cypher-ui --lib` | 1390 passed, 0 failed, 1 ignored (at `c1d6917b`, incl. the A20 probes and the status vector) |
| iOS `CypherTests`, one full run, simulator `agy-round6-audit` `DA0A00D4-…` (Xcode 27.2) | 942 tests, 6 skipped, 0 failures (at `e8bad409`; `e3cc4627`'s one-line wrap was compiled later by the targeted `AntigravitySettingsTests` run, 4/4) |
| `xcrun swift-format lint --strict` over Cypher, CypherTests, CypherUITests | clean |
| `python3 scripts/tests/check-doc-links.py` | verified |

Not run: `cargo test -p cypher-sync --lib` and the CI headless `--no-default-features --features cypher-sync/mock-server`
test stage (nothing in cypher-sync changed; proto's `TitleModelSettings` gained a defaulted field, which every crate
compiled with under clippy `--all-targets`). The iOS test runs installed the test host app on the simulator; the
simulator was left booted and not deleted.

### Where the brief was wrong

- **A15 "relativise as Claude's `file_path` is":** nothing relativises Claude's `file_path`: `crates/harness/src/claude/wire.rs:312`
  passes it verbatim and no display code shortens paths. The audit's repro path also lay outside the project, so cwd-relativising
  would not have brought the file name back. The real difference was the cut: iOS middle, desktop end.
- **A4 "check the iOS fold":** iOS has no AgentEvent fold; it renders the doc's parts. The one Rust fix is the twin fix.
- **A17 "System prompt … every Pi and Antigravity chat":** the Claude driver appends it as well (`claude-driver/driver.ts`
  `appendSystemPrompt`), so the wording is runtime-neutral. **"Add a permission-control row":** one existed, shown only while off or
  unavailable; it is now always there.
- **A5 "a one-click way to turn permission control on if a Settings action exists":** the control line already had "Open
  Permissions" on both clients; Send was the only gap.
- **A13 "desktop + iOS where titles are shown, or Settings' title-model row":** iOS has no title-model setting; the hint is on the
  desktop's row only.

### Decisions for the owner

1. **A13 routing.** Agy chats get no generated titles, progress readings or summaries until a title model is set, even with a
   Claude subscription on the host. Recommendation: when no title model is set and the host has a Claude subscription, let the
   background model service serve its smallest Claude model for agy helpers (one service process, no agy quota); keep the hint
   for hosts with neither.
2. **A16b default agy model** (Neon now; Hydrogen is the free-quota one). Recommendation: default to Hydrogen on a free tier,
   keep Neon on paid tiers (the tier is known from the probe).
3. **A16c tier once, in the agy group header** instead of every row: needs a group-level field in `ListModels` (both clients).
   Recommendation: yes, and drop the tier from rows then.
4. **A18 slash menu on agy chats** (greyed "Not on Antigravity chats yet" entries). Recommendation: hide them on agy chats ("show
   only what is necessary"), keep the greyed form only for commands that will come.
5. **iOS remote agy actions** (enable, connect/disconnect the plugin, sign out, sign in). Recommendation: keep sign-in on the computer
   (agy's own login needs a terminal there); enable and plugin connect could be offered remotely later if wanted.
6. **A14a on agy:** the driver should write the effective `async: true` into a backgrounded `invoke_subagent`'s input so both
   clients show "Started" (client side is ready).

### What step 4 must re-check live

- A4: a refused agy start (permission control off) shows one Error card — but Send is now dim (A5), so reproduce on a chat
  whose host turns control off after the line was read, or on any runtime's start error.
- A5: Send dims with permission control off on desktop and iOS; Open Permissions still works.
- A15: an agy Read chip of a long absolute path keeps the file name (desktop).
- A16a: browsing the Antigravity tab in a new draft leaves the composer's model; picking a row moves it. A16c: agy rows read
  "Antigravity · <tier name>".
- A17: Settings → Agents subtitle, system-prompt line, permission-control row, no "Not checked" flash on a second visit.
- A21a/A14c/A14b: the deny and blocked-then-escalated group headers; "1 subagent".
- A14a: a Pi/Claude background subagent chip reads "Started" (agy only after the driver change).
- A13: Settings → Titles shows the hint after an agy chat's title fails (no title model, no Pi provider).
- A8: iOS avatar menu → Antigravity page on the simulator.
- A20: still open.

## Fixes — Runtime (step 3a)

Session model: `PI_MODEL=claude-opus-5-5`. Branch `cypher/agy-round-6` from `51a1d78a`, commit only. Only
`pi-runtime/**` was changed here; no protocol vector was edited. Each fix has a test that fails on the code before it.
"Fail-before" says how that was shown: with the fix's line disabled, or with HEAD's file swapped in for that one run
and then restored (checked with `cmp`).

| id | commit | test(s) | fail-before | status / needs client |
|---|---|---|---|---|
| A1 (1) | `8babb8d1` | `extensions/cypher-permissions.test.mjs` "risk tiers: inspections run outside on their own…" (new A1 lines: `date > /tmp/…`, `>>`, `&>`, `ps aux > <repo>/procs.txt`, `ls \| wc -l > …` escalated stay `sandbox`; `> /dev/null` stays `outside`) | the new guard line disabled: FAILED on `ps aux > <repo>/procs.txt` (promoted outside) | fixed in the shared policy: `checkCommand` never takes a line out as "inspected" when it writes a file. That means a redirection into anything but a device (`sandbox.ts` `DEVICES`), unless an explicit write grant covers the file (`writesFiles` / `writeExplicitlyAllowed`). Escalated, such a line goes to `requestEscalation` (judge, then the owner's card). The pattern offer still treats `git status > f` as an inspection, because the owner approves the whole line there. |
| A1 (2) | `8babb8d1` (+ fixture follow-up `7c549384`) | `extensions/cypher-permissions.staged.test.mjs` "nested write roots: files beside a nested project stay writable, secrets and every ancestor's rename stay refused" (real Landstrip 0.23.1); unit asserts in "a project inside temp…" | HEAD's compiled policy for the same tree (probe `target/agy6/a1/probe3.sh`, policy `p3-anchors`): `date > <tmp>/a/side/x.txt` and `mkdir <tmp>/a/newdir` → `Operation not permitted` | **Root cause found.** Landstrip 0.23 reads Cypher's ancestor "anchor" patterns (`guardEntries`, e.g. `<tmp>/…/scratchpa[d]`) as **denied subtrees**, with only the write roots beneath carved out. So everything beside a project nested in `/private/tmp` was refused, while the policy's own write check called `/private/tmp/**` writable. That is exactly the audit's `scratchpad/outside/` and the `.env` in the audit project. Probes 2–4 (`target/agy6/a1/`) showed that Landstrip 0.23 anchors every ancestor of a denial itself, except a write root's own entry, which it carves out. Fix: no Cypher anchor patterns at all, and a write root nested in another write root is folded into it unless a denial covers it. Then files beside a nested project are writable, and `.env`, `proj`, `proj/sub`, `b` and `a` can't be written or renamed (probe 4 and the staged test). **Linux not verified** (Landstrip's anchoring there was not probed). |
| A2 | `8babb8d1` | `extensions/cypher-permissions.test.mjs` "open network includes name resolution…" (open: socket allowed; filtered and read-only: not) | allowance line replaced by `[]`: FAILED "/private/var/run/mDNSResponder: open mode must resolve names" | **Proven.** Landstrip 0.23.1 alone with `allowNetwork:true`: `curl https://example.com` → `Could not resolve host`. With `allowUnixSockets:["/private/var/run/mDNSResponder"]` → `200`. With `macos.allowMachLookup:["com.apple.dnssd.service"]` it still fails (probe `target/agy6/a1/probe.sh`). Landstrip has no DNS option of its own. Fix: `NAME_RESOLUTION_SOCKETS` (per platform; macOS the mDNSResponder socket) goes with `allowNetwork` only. Filtered mode leaves it out, because the proxy resolves and a lookup it never sees would get past it. The compiled policy then gave `200` (`probe5.sh`). |
| A3 | `62747fc2` | `policy/discover-walk.test.mjs`: "A3: a home walk cut by its timeout is stored partial…", "A3: the home walk never opens a repository's object store or build output", "A3: the first compile does not wait out the home walk…" | HEAD's `discover.ts`/`core.ts`/`sandbox.ts` swapped in: all 3 FAILED | fixed: (1) `listMatching` reports a timeout cut (`onIncomplete`), and the index is stored `partial: true`, which is never fresh and is redone next compile. (2) The first compile waits `FIRST_INDEX_WAIT_MS` (3 s), not the whole walk. While the index is missing or partial, the home's sensitive anywhere patterns are denied by glob in the profile (`sensitiveGlobs`, e.g. `<home>/**/.env`; Landstrip accepts them). (3) `HOME_CACHES.trees` prunes `.git/objects`, `.git/lfs`, `target/{debug,release}` (also per target triple) and `DerivedData`. A `target/` that is not build output is still walked. Not done: a chip state saying "indexing…" (the first wait is now ≤ 3 s). |
| A6 | `96bcb8cc` | `agy-driver/driver.test.mjs` "A6: the 3-minute cap is told up front…" | new text; at HEAD bash's `tools/list` description had no cap line (the assertion's own diff) | fixed: `tool-kinds.ts` `AGY_MCP_CALL_CAP_MS` is the one place of the number. `AGY_CAP_NOTES` (table: `bash`, `subagent`) is appended to those descriptions over `tools/list`, and the prompt note's bash part carries it. `subagents.ts` and `driver.ts` cite the constant. |
| A7 | — | — | — | **not changed (decision below).** The rows the brief asked for contradict `protocol/vectors/agy-acp-v1.json`, which `agy-tools.test.mjs` checks the table against. It records `code_search` as "searches remote (Piper) code, not the workspace" and `read_terminal` as "what it reads is not known", both `ask`. A local-grep row for `code_search` would let a query leave the machine as an ordinary read. Editing that vector is outside 3a's files. |
| A9 | `df4d8a61` | `agy-driver/driver.test.mjs` "A9: after the owner's Stop, the next prompt tells agy the stopped request is cancelled (once)…" | `stoppedByOwner = true` disabled: FAILED "the note in a part of its own, ahead of the owner's words" | fixed: `interrupt()` marks the stop. The next `session/prompt` (a send or a delivered message) carries `STOPPED_NOTE` as a text part of its own ahead of the owner's words, once. The owner's text and the conversation record are unchanged. |
| A10 | `5bc7dcf3` | `agy-driver/mapper.test.mjs` "A10: two queued steers: each boundary before its own answer…"; updated result expectations in "agy turns: the steer's text…" and driver "steering: a send mid-turn…" | HEAD's `mapper.ts` swapped in: FAILED with both `steered` lines before the first answer (the audit's symptom) | fixed: the oldest waiting steer crosses at a model call's first output, and only one per call. The next one waits for the following call, which is where agy reads its next queued prompt. Each Steered boundary also starts a new paragraph in the turn's `done.result`. **Assumption to check live:** that agy answers two queued steers in two model calls. If it answers both in one call, the second Steered falls at the turn's end (no worse than before). |
| A11 | `de1c84bd` | `agy-driver/driver.test.mjs` "A11: with no reviewing model set up, agy's judge says so…"; `extensions/cypher-permissions-fixes-2026-12.test.mjs` "item 3 …" (new A11 lines) | at HEAD agy's judge returned `undefined` (so cause `error`), and the policy case failed `calls === 1` (it retried) | **Root cause:** `agy-driver/runtime.ts` `judge` returned nothing when no judge model was configured, and `reviewOnce` read that as "the reviewing model returned an error". It now throws `NO_REVIEWING_MODEL`, which the existing `NO_MODEL_FAILURE` maps to cause `none`. The card text `unavailable:none` already exists in `policy/card.ts`, so **no client change**. A missing model is no longer retried. Health keeps only the existing Settings hint ("No working reviewing model… Choose one under Reviewing model"). It is not a pause and not counted as a failure. |
| A12 | `c49c8538` | `agy-driver/driver.test.mjs` "real policy, Standard: a write outside the project asks…" (now `"Antigravity · Gemini 4 Hydrogen"`) | at HEAD the card read `Antigravity` (start config without a model) or the raw id | fixed: the driver keeps the names from `session/new`'s model option (agy's own list) and the session's current model. **Needs client/engine:** the message footer's raw id (`claude-fable-5-2`, `gemini-4-hydrogen`) is not the driver's; its `sessionStarted.model` stays the id. |
| A14a | `5e3598d6` | `agy-driver/mapper.test.mjs` "A14a: Cypher's subagent called without async is a background run in the chip's input…" | at HEAD the chip input had no `async` (assertion fails) | fixed driver side: `AGY_CYPHER_INPUT_DEFAULTS` (`subagent: {async: true}`, also what `subagents.ts` `backgroundByDefault` reads). It is merged into the chip input of `mcp_cypher_subagent` and of the lazy `call_mcp_tool` form. An explicit `async: false` stays. 3b's client side ("Started" for a returned call whose `async` is true) then applies. agy's own `invoke_subagent` stays denied. |
| A19 | `96bcb8cc` | `agy-driver/driver.test.mjs` "A19: the subagent pointer says image generation is not turned off…"; updated schedule tests | new text | fixed: `AGY_POINTERS.subagent` says only agy's subagents are off, that images come from `generate_image` when the model offers it, and that the model should not claim Cypher turned image generation off. `schedule` (non-workspace chat) names "Cypher's Routines feature" and says what to pass to it. |
| A21b | `96bcb8cc` | "A21: every hook deny reads as Cypher's decision…"; the deny-reason asserts in driver tests and hook vectors now expect the framed reason | new text | fixed in one place, the driver's `hook()`. Every deny it returns is framed by `agyDenyReason` ("Cypher's permission check (not an error): … say it was not allowed (or that they declined it), not that a hook blocked it"), since agy itself prefixes "tool call denied by pre-tool hook:". The mapper unwraps it (`agyDenyUnwrap`), so the owner's chip shows the plain reason. The vectors keep agy's recorded reasons; the tests frame them. |

### Gates (HEAD `7c549384`)

| gate | result |
|---|---|
| `env -i HOME=$HOME PATH=$HOME/.local/node-v24.19.0/bin:… npm test` (no install) | 850 tests, 849 pass, 0 fail, 1 skipped (start: 838/0/1) |
| staged: all 17 `test:staged` suites + `agy-driver/driver.staged` + `agy-driver/bash.staged`, against `target/agy6/stage` re-overlaid with HEAD's Runtime files (`target/agy6/reoverlay.sh`, copy only; `cmp` clean) | 70 tests, 70 pass, 0 fail (outside the sandbox: Seatbelt can't nest) |
| `python3 scripts/tests/check-doc-links.py` | verified |
| live, instance `agy-round6`, new chat "agy6 3a live" (1 agy turn, Gemini 4 Hydrogen): Cypher bash, **no** escalation, `date > <scratchpad>/outside/stamp-3a.txt; curl … https://example.com` | the write beside the project succeeded in the sandbox (`stamp-3a.txt`, 12:54 UTC) and curl by name returned `200`. `permissions.compile` took 0.18 s (index already present). |

Not run live: an **escalated** redirect line (A1 part 1) that should now show the escalation card, the A3 first compile on a
fresh engine dir, A9/A10/A11/A12/A14a/A19/A21b in the UI. The instance's UI and engine were not restarted. Only new agy
chats use the re-overlaid driver. Helper scripts and probes are in `target/agy6/` (`staged.sh`, `reoverlay.sh`, `a1/`).

### Where the brief was wrong

- **A7 "`code_search` decided like Pi's grep on its search path":** the repo's own agy vector (`agy-acp-v1.json`) records
  `code_search` as a search of remote (Piper) code, not the workspace. A local read would be the wrong rule.
- **A2 "check Landstrip 0.23's own option for this":** it has none. `macos.allowMachLookup` of `com.apple.dnssd.service`
  does not help. Only the Unix socket does.
- **A1 "a deny the profile emits that the policy's own write check doesn't know":** the policy did know the paths. Landstrip
  0.23 changed what a deny *pattern* means (a subtree, not one entry), and Cypher's anchor patterns predate that.
- **A11 "when the judge call throws for lack of a model":** it did not throw. It returned nothing, which was read as an error.
- **A14a "make the start result say it started":** the clients read the call's `async` input, not the result (3b's client
  rule), so the driver now fills the input.

### Decisions for the owner

1. **A7:** `code_search` keeps asking on every call (it sends queries off the machine), or it becomes a tool-gate row
   like `search_web` (asked once per chat, then remembered). `read_terminal`: deny with the shell pointer.
   Both need `agy-acp-v1.json`'s `policy` words changed with the rows. Recommendation: `read_terminal` → deny now;
   `code_search` → tool gate as a web tool. The fallback for unknown agy tools stays "ask every call" (not changed: loosening
   it is not clearly reversible).
2. **A3 trade-off:** while the first home index is missing or partial, an excepted name (`.env.example`) anywhere in the home
   is denied to bash too. A sensitive-read grant on a home file also waits for the index. This fails closed, for at most one
   walk. Accept, or make the first compile wait longer.
3. **A1 Linux:** the nested-root folding was proven on macOS only. Recommendation: add the staged "nested write roots" test to
   a Linux CI run before release.

### What step 4 must re-check live

- A1: an agy (and a Claude) chat asked to **escalate** `date > /private/tmp/<x>` shows the escalation card, and nothing runs
  outside unasked. A plain `date > <beside the project>` runs in the sandbox (seen).
- A2: `curl https://example.com` in Cypher bash on Pi, Claude and agy (seen on agy).
- A3: a fresh engine dir's first bash call returns in a few seconds, and `home-index.json` gets `"partial": true` if its walk
  is cut.
- A9: Stop a long agy answer, send something else: agy does not finish the stopped one.
- A10: two quick steers on agy: each Steered bubble sits before its own answer (and check whether agy really answers in two
  model calls).
- A11/A12: an agy card with no judge model says "no working reviewing model is configured", "Requested by: Antigravity ·
  Gemini 4 Hydrogen".
- A14a: an agy background subagent's chip reads "Started" (with 3b's client side).
- A19/A21b: the model's wording after a denied image subagent, a schedule request, and a Deny.

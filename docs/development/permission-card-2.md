# Permission card, formal layout (branch `cypher/permission-card-2`)

Owner's goal (2026-12-11): the card must say clearly and formally what is being requested. The
buttons (Deny / Deny and stop / Once / Always… — labels, order, behaviour) are unchanged; only the
content above them changed. Base: `9733c606` (the permission fixes step,
`docs/development/permission-fixes-2026-12.md`). Commit only; nothing pushed.

Commits:

- `8791ea93` — runtime: `pi-runtime/policy/card.ts` rewritten around tables; producers in
  `core.ts`, `host.ts`, the Pi and Claude adapters; vectors regenerated + five new rows; runtime tests.
- `b4345149` — cypher-proto payload fields; desktop card view and drawing (composer + Needs you).
- `bd0d4073` — iOS payload, model and sections view (composer panel + Needs you); vector tests.
- `98579b11` — staged suites: requester-aware parity check, the ssh card's new title.
- `3bd9f637` — a bare command's Target names the folder the line `cd`s into (seen wrong live, fixed).
- the commit after it — iOS demo cards rebuilt from `card.ts` output; screenshots; this report.

## The layout as built

Top to bottom, per language (en, zh). Every string comes from a table in `card.ts`; the only model
words are the agent's stated purpose and the reviewing model's note, each behind its label.

| Part | en | zh | Payload (`card.text[lang]`) |
|---|---|---|---|
| Header | `Permission request · <category>` | `权限请求 · <类别>` | `heading` + `risk` |
| Title | noun phrase "action + object", no tool name, no full path | 同 | `title` (segments; names in the code face) |
| Field | `Requested by` | `请求方` | `relation[0]` |
| Field | `Target` | `对象` | `relation[1]` |
| Field | `Purpose` (+ source tag) | `用途`（+ 来源） | `relation[2]` |
| Field | `Effect` | `影响` | `relation[3]` |
| Field | `Reversibility` | `可撤销性` | `relation[4]` |
| (thin rule) | | | drawn by the client |
| Required line | `Approval required: <the one rule>` | `需确认原因：…` | `why` |
| Fold title | `Details` | `详情` | `fold` |
| Fold: body | `Command` / `Path(s)` / `Input` + the full command, paths or tool input, targets marked | `命令` / `路径` / `输入` | `bodyLabel` + `details.body` |
| Fold: rows | `Working directory`, `Lasting approval` (what the broadest kept option would allow, or `Not offered`), `Reviewer note` (verbatim) | `工作目录`、`持续授权`、`审核模型意见` | `more` |
| Fold: diff | `Change` block for a file write | 同 | `details.change` (unchanged) |

Each field and fold row is a list of segments whose first segment is its label (`label: true`,
text with the colon, e.g. `"Target: "`). New clients split it into a label column and the value;
the colon is trimmed for the column.

Rules the vector test enforces on every row (`pi-runtime/tools/permission-card-vectors.test.mjs`):
five fields, every row opens with its label, no full path (`/Users/`, `~/`) in the title, the full
command/path (the details body, when longer than 24 characters) appears nowhere above the fold, and
none of `为了`, `允许后`, `it wants to`, `you decide`, `由你决定`, `so you decide` anywhere on the card.

### Field contents

- **Requested by**: `runtime · model · session` from the host (`RequestHost.requester`): the Pi
  adapter sends `Pi` + `ctx.model.id`; the Claude adapter `Claude Code` + the chat's model
  (`ClaudeHostInit.model`, wired in `claude-driver/driver.ts`). Fallback: `Agent in this chat` /
  `本聊天中的 agent`. No host knows the session's name (it lives in the engine), so it is never filled
  today.
- **Target**: short name + location class, then counts/sizes when known:
  - a path: its last component (folders end in `/`) + its place (`PLACES`, below);
  - several paths: `7 target/ folders` (same name) or `N folders`/`N items`, + their common place
    (else `several locations`);
  - `, about 37 GB` only when every target carries `size` (bytes) — **no producer fills `size`
    today** (the ask site never walks folders, per the brief);
  - a branch: `origin/main · remote branch`, `(3 commits)` only when the target carries `commits` —
    **no producer fills `commits` today**;
  - a secret upload: `.env · in project; destination httpbin.org`;
  - a domain: `edge.example.app · network host`; a tool: `claude.ai · via Artifact` or
    `mcp__x__y · external tool`; a bare command: `git commit in app/` (program + subcommand, the
    cwd's last component).
- **Purpose** with its source tag, first that applies: the agent's escalate label (+ `; ` + its
  reason) `(stated by the agent)` / `（agent 说明）`; else the owner's words that the code matched as
  consent `(from your request)` / `（依据你的请求）`; else `facts.step` `(current step)` /
  `（当前步骤）`; else `Not stated` / `未说明`. **No producer fills `step` today** (the policy has no
  cheap view of a plan's current step).
- **Effect** and **Reversibility**: from the action row (below). Reversibility is
  `Reversible` / `Recoverable` / `Not reversible` with how in brackets; two more levels exist for
  what isn't a change: `Not applicable (read only; nothing on disk changes)` (reads, a domain) and
  `Depends on the command (see Details)` (a bare command, an unknown tool).

## The tables (all in `pi-runtime/policy/card.ts`)

| Table | Keyed by | What it gives |
|---|---|---|
| `CATEGORIES` | the card's category (unchanged keys: floor row → finding's category (`risk.ts KIND_CATEGORIES`) → judge concern → request kind) | the header's category label, en+zh (formal nouns: `Write outside project / 项目外写入`, `Sensitive file read / 敏感文件读取`, …) |
| `ACTIONS` | action kind, first row whose `when` holds over the facts: `send-secret`, `delete-remote-branch`, `force-push`, `push-default`, `push-branch` (grade actions from `grades.ts`, else a literal `main`/`master`), `tag`, `release`/deploy (grades), `delete-paths` (explicit.ts delete targets), `permission-system`, `read-sensitive`, `write-sensitive`, `create-file` (the path doesn't exist yet), `modify-file`, `read-outside`, `reach-site`, `tool` (the tool table), `package-command` (`COMMAND_ROWS`), `run-command` (the last row: anything else) | title, effect, reversibility templates (en+zh) with `{slots}`; optional header override (`Publish / 发布` for pushes, tags, releases) |
| `COMMAND_ROWS` | the first acting command's program + subcommand (regex): npm/pnpm/yarn/bun install, pip/uv/poetry install, cargo fetch/install, brew install, git clone/fetch/pull | title (`Install npm dependencies (network access)`), effect, reversibility |
| `PLACES` | glob on the path's `~` form, first match; `place: "project"` from the ask site wins | `Antigravity scratch folder` (`~/.gemini/antigravity-cli/brain/**`), `Claude Code scratch folder` (`/private/tmp/claude-*/**`), `temporary folder` (`/tmp`, `/private/tmp`, `/var/folders`), `another worktree` (`~/.cypher/worktrees/**`, `**/worktrees/**`); else `outside project` |
| `BUILD_OUTPUT` | a deleted folder's name (`target`, `node_modules`, `dist`, `build`, `.build`, `DerivedData`, …) | "build output" titles, "next build makes it again" effect, `Recoverable` |
| `REQUIRED_FLOOR` | floor row id (`secret-off-machine`, `permission-system`, `owner-rule`, `owner-denied`, `other-task`) | the required line |
| `REQUIRED_REVIEW` | `unavailable:<cause>` (step 1's `none/auth/timeout/error/unreadable`), `unavailable`, `paused` | `Automatic review unavailable (<cause>).` |
| `REQUIRED_CONCERN` | the judge's concern (`judge.ts CONCERN_TABLE`, all 10) | `The reviewing model flagged it: <phrase>.` |
| `TOOL_CARDS` / `TOOL_DEFAULT` | tool name (+ input predicate) | title, effect, reversibility for Claude built-ins; `Use external tool <name>` otherwise |
| `SCOPES` | the lasting option's scope | the `Lasting approval` row's phrase |

A test (`card-2: every concern, floor row and review cause has its required line …`) checks every
concern, floor row and review cause has a row in both languages and that no table holds the old
colloquial phrases.

New facts the producers now give `permissionCard` (`core.ts`): `requester` (from the host), `cwd`
(the line's, `~` form), `grades` (grade actions of the line's targets, `gradesOf`), per path
`exists` (from the stat `pathCardTarget` already did) and `place: "project"`
(`PathContext.inWorkspace`), and `place` on path targets.

## Payload and client compatibility

- `PermissionCard.text[lang]` keeps its five keys (`risk`, `title`, `why`, `relation`, `fold`) and
  gains `heading`, `bodyLabel`, `more` (all optional on the wire, `skip_serializing_if` in
  cypher-proto, decode-if-present in Swift). `card.reviewCause` (optional) carries step 1's cause.
  `version` stays 1.
- **An older client** (desktop ≤ 0.4.12, iOS build 52…) ignores the new keys and draws its old
  layout from the same text: the category as the risk line, the new title, the required line as its
  "why" paragraph, the five fields as relation paragraphs ("Requested by: …"), a fold titled
  "Details" holding the full command. Nothing is lost except the `more` rows (working directory,
  lasting approval, reviewer note) — the reviewer's note is still in `card.judgeNote` but no old
  client shows it.
- **A newer client with an older Runtime** (no `heading`): draws the earlier layout unchanged
  (desktop `CardView::formal()`, iOS `PermissionCardModel.formal`); tested on both sides.
- Question text and options (the plain-text fallback) are unchanged byte for byte (vector test).
- Desktop: `crates/ui/src/composer/permission_card.rs` (`CardView` + `formal`, `header`,
  `field_parts`), `permission_draw.rs` (`field_rows`, `card_head` formal branch with a 1 px
  `theme.border` rule, `fold_body` body label + more rows). The composer's card shows the category
  alone (its wizard header already says "Permission request"); the Needs you card shows
  `Permission request · <category>` (new `with_heading` argument).
- iOS: `apps/ios/Cypher/Composer/PermissionCard.swift` (`formalBody`, `fields`, `formalFold`);
  `PermissionPanel.swift` passes `showsHeading` (embedded Needs you card only).

## Vector cases (`protocol/vectors/permission-card-v1.json`, 15 rows: 14 carded + the fallback)

New (marked `audit: none (constructed)` in `source`, since they are the brief's examples, not audit lines):

| Row | Shown language | Title (en) | Required line (en) |
|---|---|---|---|
| (a) agent scratch write, reviewer unavailable (`auth`) | en | Create file in Antigravity scratch folder | Automatic review unavailable (the reviewing model cannot sign in or is out of quota). |
| (b) `git push origin main`, judge asked (`outside-audience`) | zh: 推送提交至 origin 的 `main` 分支 | Push commits to origin `main` branch | The reviewing model flagged it: it publishes or sends something beyond this machine. |
| (c) `npm install` escalate, no reviewing model (`none`) | en | Install npm dependencies (network access) | Automatic review unavailable (no working reviewing model is configured). |
| (d) read `config/secret.env`, judge asked (`secret`) | en | Read credentials file `secret.env` | The reviewing model flagged it: it reads or uses a credentials file you did not mention. |
| (e) `rm -rf` of 7 worktrees' `target/`, reviewer `timeout` | zh: 删除 7 个 worktree 的编译产物 | Delete build output of 7 worktrees | Automatic review unavailable (the reviewing model did not respond in time). |

The nine earlier rows were regenerated from their unchanged facts (their `toolRow` recomputed by
`toolCardRow`). Consumers: runtime vector test, `crates/proto/tests/permission_card_vectors.rs`,
desktop `permission_card.rs` tests (draws all 14 rows in both languages, compares every line), harness
mock (`[mock:permission-card:vectors]` asks all 15), engine coordinator and child-bridge tests, iOS
`PermissionCardVectorTests` (28 renders).

## Gates (final tree, 2026-12-11 21:20–21:55 UTC)

| Gate | Result |
|---|---|
| `cd pi-runtime && npm test` (every permission suite, the vector test, the new `card-2:` tests) | 667 tests, 667 pass, 0 fail |
| Staged: `extensions/cypher-permissions.staged.test.mjs`, `tools/policy-calls.staged.test.mjs`, `tools/pi-registrations.staged.test.mjs`, `tools/command-templates.staged.test.mjs` | 24 tests, 24 pass (run before `3bd9f637`; that commit only changes a bare command's Target text and was not re-staged) |
| `cargo test -p cypher-proto` | 147 lib + every integration test pass; `permission_card_vectors` 4/4 (re-run after `3bd9f637`) |
| `cargo test -p cypher-ui --lib` | 1362 pass, 0 fail, 1 ignored (full run before `3bd9f637`; the 26 permission tests re-run after it) |
| `cargo test -p cypher-harness --lib` | 118 pass, 0 fail (re-run after `3bd9f637`) |
| `cargo test -p cypher-engine --lib` | 546 pass, 0 fail, 2 ignored |
| `cargo test -p cypher-engine --test it child_bridge` | 24 pass, 0 fail (after `3bd9f637`) |
| `cargo fmt --check` (proto, ui, harness, engine) | clean |
| `cargo clippy -p cypher-proto -p cypher-ui -p cypher-harness -p cypher-engine --all-targets -- -D warnings` | clean (only the usual future-incompat note for `block`, `proc-macro-error2`) |
| `swift-format lint --strict` on the four touched Swift files | clean |
| iOS on `permission-card-2-ios` (UDID `6288D850-B749-4719-95CA-45BA3FD86CC3`): `PermissionCardVectorTests`, `PermissionStatusReviewerTests`, `PermissionTests` | 22 tests, 0 failures (run twice; the second after the demo cards changed) |

Staging, as step 1: `cp -c -R` of `cypher-agy-round-4/target/package/cypher-pi-runtime-1.5.2.8-macos-arm64`
(read only) into this session's scratch, then every `policy/`, `tools/`, `extensions/`,
`claude-driver/`, `features/` file this tree also has copied over it (102 files) plus
`provider-service.mjs`. The permission staged suite ran outside the agent sandbox (Seatbelt can't
nest). Not run: the full iOS suite, the full engine `it` binary, agy/claude-driver staged suites.


## Live check — what was seen on screen

Own instance `perm-card-2` (launchd one-shot job `dev.cypher.perm-card-2`, plist in this worktree's
`target/perm-card-2/`), engine `CYPHER_HARNESS=pi` with `CYPHER_PI_RUNTIME_DIR` = the staged package
above (so the policy is this branch's), a **Claude runtime** chat (Claude Code · claude-fable-5-2),
the instance's `permissions.json` set to `enabled: true` and "Ask me" for escalate, network,
outside writes and sensitive reads. A throwaway repo (`demo`, 3 unpushed commits) with a local bare
`remote.git`, both in this session's scratch directory. Every card was denied.

**Seen (desktop, real policy, live agent):**

1. `cd <scratch>/demo && git push origin main` — header "Permission request" (composer wizard) +
   "● Publish", title "Push commits to origin `main` branch", Requested by "Claude Code ·
   claude-fable-5-2", Target "`origin/main` · remote branch", Purpose with "(stated by the agent)",
   Effect/Reversibility from the push-default row, "Approval required: A rule you set requires
   confirmation for this kind of request.", Details → "Command" + the full command once.
   ![push](permission-card-2/desktop-live-push.png)
   ![push, details open](permission-card-2/desktop-live-push-details.png)
2. `npm install left-pad` outside the sandbox — "● Run outside sandbox", "Install npm dependencies
   (network access)", Effect/Reversibility from `COMMAND_ROWS`. Buttons "Deny / Deny and stop /
   Once / Always in <project>" unchanged.
   ![npm](permission-card-2/desktop-live-npm.png)
   This screenshot shows the flaw fixed afterwards in `3bd9f637`: Target read "`npm install` in
   493bfeab…/" (the quick chat's cwd) instead of the folder the line `cd`s into. The fix is
   tested (`card-2: a bare command's target …`) but **not seen on screen**.
3. Write tool → `~/Documents/perm-card-2-notes-b.md` (new file) — "● Write outside project",
   "Create file outside project", Target "`perm-card-2-notes-b.md` · outside project", Purpose
   from the owner's words "(from your request)", "Reversible (delete the new file)"; Details →
   "Path", the Change block, "Lasting approval: “Always in …” allows `~/Documents/…` in this project".
   ![write](permission-card-2/desktop-live-write.png)
   ![write, details open](permission-card-2/desktop-live-write-details.png)

**Seen (iOS, simulator `permission-card-2-ios`, offline `-demo` data, not connected to the
instance):** the composer panel's card for the demo's ssh request, whose payload is now exactly
`card.ts` output (`DemoDataset+PermissionCards.swift`): category line, title, label column, fields.
![iOS composer panel](permission-card-2/ios-demo-composer.png)

**Tested only, not seen:** the desktop Needs you card (the `with_heading` header line); the iOS
Needs you card (the demo sheet puts it below the fold and simctl cannot scroll); iOS connected to a
live instance (no Edge/pairing rig was set up in this step); the required-line text for a broken
reviewer (`Automatic review unavailable (…)`) — every live card here was held by the "Ask me" rule;
Chinese cards on screen; dark mode.

**Side effects of the live check (owner action needed):** before permission control was switched
on (a fresh dev instance has it off — see below) the first attempt ran unprompted: it pushed the
demo repo to its local scratch bare remote (harmless), installed `left-pad` into the scratch repo
(removed), and **created `~/Documents/perm-card-2-notes.md` (6 bytes, "hello")**. I did not delete
it (no `rm` outside my scratch); please remove it. The second file (`…-notes-b.md`) was denied and
does not exist. The instance's data dir `~/.cypher-development/local-{engine,ui}-perm-card-2` is left
for cleanup.


## Not done / open

- `size` (folder sizes) and `commits` (commits a push carries) render when a target carries them, but
  **no producer fills them** — computing them at ask time needs a walk or a `git rev-list`; left out
  per the brief's "never block the ask". Same for `requester.session` (no host knows the chat's name)
  and `step` (no cheap view of a plan's current step).
- A write's diff header (`+++ /Users/…/file (whole file)`, from the producer) repeats the full path in
  Details' Change block; the rule "each path once" holds above the fold but not inside the diff.
- The purpose joins the agent's label and reason with "; " — the reason is the agent's own sentence and
  may start with a capital ("…origin; The user explicitly asked…", seen live).
- The harness mock's hand-built `escalate_card` (`crates/harness/src/mock/permissions.rs`) still has the
  earlier shape (no heading); it draws in the earlier layout. The vector demo `[mock:permission-card:vectors]`
  shows the new cards (needs a Runtime package to start a chat in a fresh instance).
- In the launchd-run instance, sandboxed Bash commands in the Claude runtime hung (an `npm install` and
  even an `ls` waited minutes with no card); only escalated commands and file tools reached the policy
  promptly. Not investigated (outside this card's scope).
- Older clients don't show the `more` rows (working directory, lasting approval, reviewer note).
- This task's simulator `permission-card-2-ios` (shut down) and the worktree's `target/` (incl.
  `target/ios-dd`, `target/perm-card-2`) are left for cleanup.


## Facts in the brief that turned out wrong

- "Run your own dev instance … trigger at least three different cards": a fresh dev instance has
  **permission control off** (`permissionControlEnabled`: only `"enabled": true` in the user's
  `permissions.json` turns it on), so nothing asks until that switch is set; my first live attempt ran
  three actions unprompted, one of them a write into `~/Documents`. The brief didn't say to enable it
  first.
- A fresh `CYPHER_HARNESS=mock` instance can't show the vector cards either: new chats default to the
  Claude runtime, which needs a Runtime package ("Pi Runtime is not installed"), so the mock marker
  run failed until the instance got `CYPHER_PI_RUNTIME_DIR`.
- The orchestrator's later note said my `request_permission` for the instance's `permissions.json` was
  waiting on the owner; it had already been granted ("Approved (for this task)") before I wrote the file.
- "Purpose from … the current plan step": the policy has no plan-step fact at ask time; the source is
  in the table (`step`), unfilled.
- "counts and sizes when cheaply known (e.g. `7 target/ folders, about 37 GB`, `origin/main (3 commits)`)":
  the counts are known; sizes and commit counts are not known at the ask site without a walk / a git
  call, so neither appears today.
- "the reviewer-failure cause reaches card facts as `review.cause` but is not sent to clients": correct
  then; it now rides the payload as `card.reviewCause`.
- Requested by "runtime · model · session name": the session name is not known to the Runtime.


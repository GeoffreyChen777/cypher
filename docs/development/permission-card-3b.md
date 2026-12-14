# Permission card 3b: Needs you glyph, the subagent's name, Quick-chat rules on delete

Branch `cypher/permission-card-3b` from `cypher/permission-card-3` @ `fdd08dfd`
([permission-card-3.md](permission-card-3.md)). Commit only; nothing pushed. Run 2026-12-12
17:42 – ~19:10 UTC, one of four sessions on the Mac mini under the shared heavy lock.

The owner's answers to permission-card-3's three open questions (12 Dec):

1. The Needs you glyph of a permission item goes neutral like the card: the shield for an ordinary
   request, the triangle for a danger one, from the rule the card header uses.
2. A subagent's request: the header never names the agent (`Permission request · <category>` /
   `权限请求 · <类别>`); the agent is named in "Requested by" only.
3. Deleting a Quick chat deletes its "Always in this chat" rules from the permission ledger; other
   chats' rules and every rule of a non-Quick chat stay.

## Commits

| sha | what |
|---|---|
| `9302e57e` | proto (`PermissionCard::tone`, `PermissionPrompt::tone`, `PermissionTone`, `SessionAsk.tone`, `PermissionCard::name_requester`), engine (asks carry their tone; `forward_input` names the subagent; `pi::permissions::forget_chat` + `DeleteScratchDir` hook), desktop (header without the agent, `CardTone` = the proto type, Needs you glyph), tests |
| `efffb943` | iOS: `SessionAsk.tone`, `PermissionCardModel.Tone(card)` / `Tone(ask)`, `NeedGlyph`, `NeedsYouCard.lineIcon`, the asking card's glyph, `headerText` without `askedBy`, demo data, tests |
| (this commit) | this report and its screenshots |

## 1. The Needs you glyph: one tone rule

**The rule, in one place.** The card header's tone was a client decision on each side (desktop
`card_view_in`, iOS `PermissionCardModel.init`: `card.floor` set → warning). It is now
`cypher_proto::PermissionCard::tone()` (and `PermissionPrompt::tone()`, neutral for a prompt
without a card); the desktop's `CardTone` *is* that type (`pub use cypher_proto::PermissionTone as
CardTone`), so the header and the Needs you item cannot disagree. iOS keeps its twin
(`PermissionCardModel.Tone.init(_ card:)`), and both sides are pinned to the vectors' `tone`
(`permission-card-v1.json` `lines.*.tone`): proto `every_rows_tone_is_the_shared_rule`, desktop
shell test step 9, iOS `testTheNeedsYouGlyphFollowsTheCardHeadersToneRule`.

**How the list knows it.** A Needs you row is drawn from the session row alone (the question itself
lives in the chat's doc, loaded only for the page). So the session row's ask carries the tone:
`SessionAsk.tone` (`"neutral"` / `"warning"`, set only for a permission prompt; optional, skipped
when absent, an unknown value decodes as none so an older client or a newer engine costs the row
nothing). The engine fills it where it fills `SessionAsk.permission` — `ask_tone(questions)` next to
`ask_permission`, in the three places an ask is written: a run's `InputRequested`
(`run_task.rs`), boot recovery (`recovery.rs`) and a subagent's forwarded question
(`forward_input`). For an end-to-end encrypted chat the row's `asking` keeps only `requestId`,
`askedAt`, `fromChatId` in the clear (`e2e-rows-v1.json`, unchanged): the tone is sealed with the
rest, so a reader without the key sees a question's glyph.

**What draws it.**

| surface | before | now |
|---|---|---|
| desktop sidebar Needs you card row (`render_needs_card`) | `QUESTION_CIRCLE`, `theme.warning` | permission prompt: `permission_draw::tone_icon(tone)` (`SHIELD_CHECK` / `DANGER_TRIANGLE`), `theme.text_muted` |
| desktop Needs you page card head (`need_head`) | same | same as the row |
| iOS Needs you rows (`NeedRowView`) | SF `questionmark.circle`, `Theme.warning` | `NeedGlyph`: `LineIconView(tone.icon)` (`shieldCheck` / `dangerTriangle`, the card header's own icons), `Theme.textMuted` |
| iOS Needs you card head (`NeedsYouCard`, from a row) | same | `lineIcon: row.tone?.icon`, `tint: Theme.textMuted` |
| iOS session's question card (`AskingCard`, a permission prompt) | same | tone from the open question's card (`AskingCard.permissionTone`) |

Unchanged on purpose: a plain question (amber question mark), a blocked goal (amber flag), a plan,
a workspace approval record (`checkmark.shield`, amber — it is a workspace action to approve, not a
permission prompt), a review, a device key. The sidebar card's header count stays amber (it is the
board's mark for "waits on you", not a permission's).

## 2. The subagent's name: in "Requested by", never in the header

- Desktop `permission_draw::header_text(heading, category, theme)` and iOS
  `PermissionCardModel.headerText(heading:category:font:)` lost their `asked_by` / `askedBy`
  parameter: no caller can put the agent in the header any more. The composer's wizard header, the
  desktop Needs you card and both iOS surfaces read `Permission request · <category>`.
- "Requested by" said only what the asking host knew (`Pi · <model>`, `Claude Code · <model>`):
  a subagent's runtime does not know its own agent name. The engine does, at the one place it
  forwards a child chat's request into the chat the owner looks at (`Inner::forward_input`, which
  already rewrites the prompt's `tool_call_id`). It now also calls
  `PermissionCard::name_requester(agent)` (proto): the agent's name goes ahead of what the host
  said, in every language the card carries — `Requested by: actor · Claude Code · claude-fable-5-2`
  / `请求方：actor · …`. Rule: the formal layout's first field (heading set, the row opens with its
  label segment); an earlier card has no such field and is left alone; idempotent. One place, so
  desktop, iOS and any other reader get the same card; no client rebuilds the sentence.
- Tests: proto `a_forwarded_card_names_its_subagent_in_requested_by` (every formal vector row, both
  languages: label, then `actor · `, then the host's words; every other part of the card
  unchanged); iOS `testTheHeaderNeverNamesTheAgent`. No vector or test pinned the old
  `Permission request (<agent>)` header (searched: Rust, Swift, runtime tests, vectors).

## 3. Quick-chat rules go with the chat

**What is stored.** "Always in this chat" writes an entry with `project` = the chat's scratch
folder into `<agentDir>/permissions.json`: `rules[]` (paths) or `commands[]` (command patterns)
(`pi-runtime/policy/config.ts` `appendRule` / `appendCommandRule`; Settings → Permissions lists
both).

**The rule.** `crates/engine/src/pi/permissions.rs` `forget_chat(paths, chat_id)`: drop every entry
of the lists in `PROJECT_KEYED` (`["rules", "commands"]`) whose `project` is *this chat's own*
scratch folder by the shared folder rule (`cypher_proto::scratch::scratch_chat_id`, the table
`protocol/vectors/scratch-folder-v1.json`). No per-caller branch and no "is this a Quick chat"
flag: a chat that is no Quick chat owns no `cypher-scratch/<its id>` folder, so nothing of it
matches; another chat's scratch folder has another id; a real project of the same name, a folder
under a scratch folder and project-less rules never match. Everything else in the file is kept as
written; with nothing to drop nothing is written; an unreadable file is left alone.

**The one place it runs.** The engine's `DeleteScratchDir` handler (`crates/engine/src/rpc.rs`),
after `session::scratch::delete` accepted the path (whether or not the folder was still there).
That handler is the one place every client's Quick-chat delete reaches **on the chat's host**,
which is the device whose `permissions.json` holds the rules.

Every path that deletes a chat, and how it is covered:

| path | what reaches the host | rules |
|---|---|---|
| desktop sidebar Delete (`Shell::delete_chat`), chat hosted here | `Mutate deleteChat` + `DeleteScratchDir` (local) | removed |
| desktop sidebar Delete, Quick chat hosted on another device | `Mutate` runs on *this* engine only (not forwardable); `DeleteScratchDir` is forwarded to the host (`targetDeviceId`) | removed on the host — the reason the hook is here and not in `Mutate deleteChat` (which I wrote first and moved) |
| iOS session menu Delete (`WorkspaceStore.deleteChat`), host online | `Mutate` + `DeleteScratchDir` over the relay | removed |
| iOS Delete with the host offline | rows tombstoned locally only; the app says the folder stays until the device is back | **kept**, like the folder and the pi session file (pre-existing gap; nothing re-runs the cleanup when the host returns) |
| `Mutate deleteChat` child cascade (subagent chats) | children run in their parent's folder under their own id: they own no folder | nothing of theirs; the parent's go with the parent's folder |
| `Mutate deleteSpace` cascade | Quick chats have no project (space), so none is in a space | n/a |
| engine-internal deletes: workspace threads and plan/routine sessions (`bots/work/host.rs`, `rpc/bots.rs`), memory sessions (`bots/memory*.rs`, `memory/passes.rs`), topic summaries (`bots/topics/summary.rs`), a temporary side chat (`session/side_chats.rs`, it shares its parent's cwd), a failed child start's rollback (`rpc/chats.rs`) | none of these chats owns a scratch folder | n/a |
| archive | not a delete; rules stay (the chat can be unarchived) | kept |

Tests: `pi::permissions::tests::a_deleted_quick_chat_takes_its_lasting_rules_and_nothing_else`
(the deleted chat's path rule and command rule go; another Quick chat's, a global rule, a real
project named like the chat id, a folder under the scratch folder stay; unknown keys kept; second
run and a chat with none write nothing; an unreadable or missing file untouched). The RPC wiring
itself is covered by the live check only (the engine's test cores have no Pi runtime, so an
integration test would need one; not built in the time).

## Tests

| gate | result |
|---|---|
| `cd pi-runtime && npm test` (after `npm ci`, this chat's `CYPHER_*`/`PI_*` unset) | **668 tests: 667 pass, 0 fail, 1 skipped** (the runtime is untouched by this step) |
| `cargo test -p cypher-proto -p cypher-harness -p cypher-doc --no-fail-fast` | all pass: proto lib 148, `permission_card_vectors` **6/6** (2 new: `every_rows_tone_is_the_shared_rule`, `a_forwarded_card_names_its_subagent_in_requested_by`), every other proto integration test; doc lib 155 + 2 + 4; harness lib 118 + 20 + 6 + 74 + 1 |
| `cargo test -p cypher-ui --lib` | **1364 pass, 0 fail, 1 ignored** (incl. the Needs you test's new step 9: glyph and ink per tone, and the card rule against every vector row) |
| `cargo test -p cypher-engine --lib` | **547 pass, 0 fail, 2 ignored** (546 before + `a_deleted_quick_chat_takes_its_lasting_rules_and_nothing_else`) |
| `cargo fmt --all --check` | clean |
| `cargo clippy -p cypher-proto -p cypher-ui -p cypher-engine -p cypher-doc --all-targets -- -D warnings` | clean (rc 0) |
| `swift-format lint --strict` on the 10 touched Swift files | clean |
| iOS unit tests, full `CypherTests` on own simulator `permission-card-3b-ios` (D95AE19D) | **893 run, 0 failures** (incl. `testTheNeedsYouGlyphFollowsTheCardHeadersToneRule`, `testTheHeaderNeverNamesTheAgent`, `testTheFullerNeedsYouDemoAddsAPermissionPromptAndALongTitle` with the new tone asserts, all `PermissionCardVectorTests`) |

Not run: the engine `it` binary (its `SessionAsk` literals got `tone: None` and compile under clippy `--all-targets`; no `it` test covers the new behaviour — the engine's test cores have no Pi runtime, so `DeleteScratchDir`'s prune is covered live only), the staged permission suite (no runtime or policy file changed, so it was not needed), the agy suites.

## Seen on screen vs only tested

Own instance `perm-card-3b` (launchd one-shot job `dev.cypher.perm-card-3b`, plist in this worktree's `target/perm-card-3b/`), `CYPHER_HARNESS=mock`, `CYPHER_PI_RUNTIME_DIR` = an APFS clone of permission-card-3's staged runtime (its `policy/`, `tools/`, `extensions/`, `claude-driver/`, `features/` differ from this tree only by test files — checked with `diff -rq`). Permission control switched on with the Settings toggle (which calls `SetPiPermissionSettings`), "Ask me" for running outside the sandbox. Real agent: Claude Code · claude-fable-5-2.

**Seen, desktop:**

1. **Quick chat A**, live agent, `mkdir -p probe-a` escalated: the floor card (triangle) — chosen "Always in this chat", which wrote a `commands` rule with `project` = A's scratch folder.
   ![quick chat A](permission-card-3b/desktop-quick-chat-a-card.png)
2. **Subagent card** (Quick chat B, the agent started one `actor` subagent through the `subagent` tool, the child chat asked): header `Permission request · Run outside sandbox` — no agent name — and **Requested by: `actor · Claude Code · claude-fable-5-2`**. "Always in this chat" kept a rule for B's folder (the child runs in its parent's folder).
   ![subagent](permission-card-3b/desktop-subagent-card.png)
3. **Rules on delete:** Settings → Permissions listed both rules ("· in a Quick chat"); after deleting Quick chat A from the sidebar, only B's is left. Engine log: `deleted Quick chat's lasting permission rules removed chat=74b327f0-… gone=1`; the instance's `permissions.json` then held only B's rule; A's scratch folder was gone, B's stayed.
   ![before](permission-card-3b/desktop-settings-rules-before.png)
   ![after](permission-card-3b/desktop-settings-rules-after-delete.png)
4. **Needs you** (workspace "Probe", a manual routine whose instruction is `[mock:permission-card:vectors]`, Run now — routine sessions wait for the owner): the sidebar Needs you row and the Needs you page card head show the **triangle in neutral ink** for the floor card (vector row 0, Chinese), the count stays amber; after Deny, the next card (row 1, ordinary) shows the **shield in neutral ink** in the row, the card head and the header line. Ended with "Deny and stop".
   ![row, danger](permission-card-3b/desktop-needs-you-row-danger.png)
   ![page, danger](permission-card-3b/desktop-needs-you-page-danger.png)
   ![page, ordinary](permission-card-3b/desktop-needs-you-page-ordinary.png)

**Seen, iOS** (own simulator, iPhone 17 / iOS 27.2, the app built by the test run, offline `-demo -demo-needs` data): the permission item's own page (`-sheet board:asking:work-deps:chat-atlas-w6`) — the card head shows the triangle in neutral ink (before: SF `questionmark.circle` in amber), matching the card's header line under it.
![iOS Needs you card](permission-card-3b/ios-needs-you-card-danger.png)

**Tested only, not seen:** the iOS Needs you *row* glyph (`NeedGlyph`; the permission row sits below the fold of the overview sheet and simctl cannot scroll — `BoardModelTests` asserts its tone), an ordinary (shield) item on iOS, the iOS composer header of a subagent's request, iOS against a live instance, dark mode, the phone deleting a Quick chat (same host RPC as the desktop; not driven).

**Live-check notes (not caused by this change):** a plan step can't show a permission in Needs you — plan sessions are unattended, the engine stops them on any prompt ("unattended run asked for input; stopping it"); only routine sessions wait there. Under the machine's load the workspace chat twice failed "The Claude session did not start within 120s". The workspace settings' session-model picker opened *behind* the modal and did not take the choice. Deleting A logged `pi session delete refused: session path outside managed root` (a Claude chat's `harness_session_id` is not a Pi session path; harmless).

## Where the brief was wrong

- **"the same rule the card header uses from `CardView.risk`".** `risk` is the category's label (the header's second half). The icon rule is `CardView.tone`, from `card.floor`; that rule is now the shared one (`PermissionCard::tone`).
- **"the agent stays only in the 'Requested by' field (make sure that field names it)".** It never named it: Requested by is what the asking host knows (`Pi`/`Claude Code` + model), and a subagent's runtime does not know its agent name. Only the engine does; it now adds it where it forwards the request.
- **"Do it in … the engine's chat-delete path".** `Mutate deleteChat` is not forwardable: a desktop deleting a Quick chat hosted on another device runs it only on its own engine, so the host (whose `permissions.json` holds the rules) never sees it. I wrote it there first and moved it to `DeleteScratchDir`, which every client does send to the host.
- **"archive-then-delete if any".** There is none: archive is a separate flag, and no path deletes archived chats in bulk.
- **"the permission ledger".** The rules live in `<agentDir>/permissions.json` (`rules` / `commands`). What the policy calls "the ledger" (`policy/ledger.ts`) is a different file — each chat's provenance log, `cypher-permissions/ledger/<chat>.jsonl` — which this step does not touch (open question 1).
- **"a danger card in Needs you"** via a live session: plan steps never reach Needs you with a prompt (unattended, stopped); a routine session does — the check used one.

## Open questions for the owner

1. Each chat's provenance log (`cypher-permissions/ledger/<chat>.jsonl`) also outlives a deleted chat. Delete it with the chat too (same place, any chat, not only Quick chats)?
2. Deleting a Quick chat from the phone while its host is offline leaves the folder, its rules and the pi session file on the host (the app already says the folder stays). Should the host clean up when it next sees the row's tombstone?
3. A card whose host had no runtime name falls back to "Agent in this chat" (`本聊天中的 agent`), so a forwarded one reads `actor · Agent in this chat`. Keep, or let the agent's name replace the fallback (needs the runtime to mark the fallback)?
4. A subagent's request from an older Runtime (no card) now names the agent nowhere on screen (its header used to). Acceptable?
5. Workspace approval records keep the amber `checkmark.shield` (they are workspace actions to approve, not permission prompts), and a session's own status mark (amber `?` in the project list and the tab) is unchanged. Should either go neutral too?

## Left behind

- Instance data `~/.cypher-development/local-{engine,ui}-perm-card-3b` (stopped with `dev-instance.sh stop all`; holds Quick chat B with its rule, the "Probe" workspace and its routine). Launchd job booted out at the end.
- This session's scratch: `stage/` (APFS clone of the staged runtime).
- The worktree's `target/` (incl. `target/perm-card-3b/`: plists, gate logs, `ios-dd`, screenshots).
- Simulator `permission-card-3b-ios` (D95AE19D): shut down and deleted.
- No files outside the instance and the two Quick-chat scratch folders were created (`/tmp/pc3b-needs-probe` was never made: the plan step was stopped before running).

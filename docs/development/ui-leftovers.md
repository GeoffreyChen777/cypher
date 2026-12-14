# UI leftovers on desktop and iOS

Branch `cypher/ui-leftovers`, from `origin/main` `1d53fa62` (0.4.14). Commit only: no push,
no PR, no tag. One unattended step of the plan; owner-decision items took the recommended
default the brief names.

Every item was checked on main first; all nine were still there. The shared rules live in
`protocol/vectors/*.json`, tested on both sides.

## Per item

### 1. Permission card code chips (desktop overhang, iOS transcript clip)

- **On main:** yes. Desktop `CodeWashes::paint` pads each box `INLINE_CODE_PAD_X` (4 px) past
  the glyphs on both sides, so a value that starts with code (Target "`.env` · in project")
  had its box 4 px left of the value column (`docs/development/perm-card-code-chips.md`, "Not
  done"). iOS `InlineCodeBox.padded(_:within:)` clamps a box to the text view
  (`0...width`), so transcript code that starts a paragraph lost its left padding (the glyph
  touched the box's edge).
- **Rule (both platforms):** text that starts with code is set in by the box's padding, so the
  box starts at the text's edge and keeps its padding inside.
- **Fix:** desktop `CodeWashes::lead_inset` (4 px when a washed range starts at 0), applied
  by `code_washed_element` (the card's only text element, composer and Needs you). iOS card:
  `InlineCodeText.leadingInset` on the card's `codeText`. iOS transcript:
  `InlineCodeBox.setInLeadingCode` gives a paragraph that starts with inline code a
  `firstLineHeadIndent` of `padX` past the paragraph's own text edge (`headIndent`; only the
  first line; a list item's marker line is left alone), called in `appendParagraph`, where
  the transcript sets each paragraph's style. (A first version set it on the inline text
  only; `appendParagraph` then replaced the style, and the screenshot showed it unfixed.
  Fixed in `6114bb11`, with a test through the real builder.)
- **Not changed:** the desktop transcript (a paragraph that starts with code still hangs its
  box 4 px into the gutter, its glyphs aligned) — not in the brief; a line that wraps onto code
  mid-paragraph keeps the old behaviour on both platforms (desktop overhang, iOS box inside the
  view without a left pad).

### 2. Providers → Antigravity "can't start" line links to Permissions

- **On main:** yes. The Providers row's warning line (`control_line`: permission control off,
  or no sandbox here) had no way to Settings → Permissions; only the Manage dialog's row did.
- **Fix:** desktop `providers/rows.rs` `antigravity_group`: an "Open Permissions" ghost action
  under the line (dispatches `OpenPermissionSettings`, as the dialog does). Both causes the
  line can name are permission control's, so it is always shown with the line. iOS twin:
  `AntigravityDetailView` shows "Open Permissions" under its permission-control line when that
  line says chats can't start (`AntigravityStatus.permissionControlBlocks`), opening
  `PermissionSettingsView` for that device. Found on screen: the iOS Providers row itself
  didn't say why chats can't start, as the desktop row does; it now does (`30b247dd`).

### 3. iOS Providers page lists every provider, read only

- **On main:** yes; the phone listed only Antigravity.
- **Fix:** a shared rule, `protocol/vectors/provider-rows-v1.json` (9 row cases + the order):
  status pill, kind caption, title, model count and group per `ListPiProviders` row, and the
  page's order (Claude Code CLI, up to 7 sign-ins, then Antigravity, then gateways). Desktop
  `providers/model.rs` gains `kind_label`, `models_label`, `connection_groups`,
  `MAX_SIGN_INS` (the page and rows now use them; no visible change). iOS:
  `PiProviderRow` / `PiProviderRowView` / `ProviderStateMark` in `ProvidersSettingsView.swift`,
  `WorkspaceData.piProviders(deviceId:)` over the relay (`ListPiProviders`, already
  forwardable), sections "Subscriptions" and "API keys". The phone still never connects or
  signs a provider in.

### 4. Linux with user namespaces disabled: the system-wide switch, labelled

- **On main:** yes; `userns-disabled` had no command by design (open question 5 of
  `linux-userns-sandbox.md`, owner default "show it, labelled").
- **Fix:** the problem gains `systemCommand` (engine `sandbox_host.rs` `sysctl_command`, TS twin
  `sandbox-host.ts`): one line that writes every switch that reads off
  (`user.max_user_namespaces=15000`, `kernel.unprivileged_userns_clone=1`) to
  `/etc/sysctl.d/99-cypher-userns.conf` and loads it, so it holds after a reboot. Settings
  (desktop `sandbox_fix_lines`, iOS `SandboxProblem.fix`) and the chat's notice
  (`unavailableLines`) show it under `display.fixLeadSystem`: "This changes a setting for the
  whole system: user namespaces go on for every program on this computer, not only Cypher's
  sandbox. If that is acceptable here, run this once in a terminal (it needs sudo)."
- **Why a new field, not `command`:** a shipped client words `command` as scoped to Landstrip
  ("the restriction stays on for everything else"); with a separate field an older phone
  shows nothing rather than that claim. Rust and Swift decoders ignore the unknown field.

### 5. Topics

- **Search highlights only the first word (on main: yes).** A hit opened its chat's find with
  only its first matched word. Now `history.rs` `reveal_words` passes every distinct matched
  word, and the find matcher (`markdown/find.rs`) reads a query of words joined by
  `ANY_OF` ('\n', which a typed find query never holds) as "any of them", the longest at
  each place; counts and paint go through the same scanner. iOS: `TopicJump.words` is carried
  but no iOS view highlights it, so nothing to change there.
- **"N decisions" counted undone ones (on main: yes).** The topic panel's Decisions button
  counted every decision with the segment id; it now uses `topic_card_decisions` (active
  only, this workspace), as the card does. iOS had no such count.
- **"Summarizing…" during a retry (on main: yes).** Between a failed close pass and the next
  attempt (15 min, then an hour) the card said "Summarizing…". New shared rule
  `topic_summary_note` (vector section `summaryNote`, 9 cases): "Summarizing…" while a pass
  is queued or running, "Summary didn't finish · trying again later" while it waits to retry,
  nothing once there is a summary. Desktop card and panel, iOS card (`BotSegment.summaryNote`,
  which now decodes `pass`).
- **Abstract eaten by gpui's ellipsis (on main: yes).** `topic_summary_abstract` counted
  `lines × cols` columns as one pool, so two 45-column lines were taken to hold 90 CJK
  columns (they hold 44 each), and a mid-sentence cut's own '…' was never budgeted. Now the
  rule fills lines as a client wraps them (a CJK cell never straddles a line's end) and a
  mid-sentence cut keeps `TOPIC_ABSTRACT_ELLIPSIS_COLS` (2) free for its '…'. Whole sentences
  need no reserve. Swift twin in `BotTopics.swift`. Vector: 3 existing mid-sentence cuts
  are now shorter; 3 cases added (45 columns: the 90-column sentence gives way; 46: it fits;
  a mid-sentence cut leaves its cell).

### 6. Routine result cards show when the run ended

- **On main:** yes (the card's time was the run's start, the strip the entry's time).
- **Fix:** `BotPost::Routine` gains optional `ended_at` (`endedAt`), written by the engine
  from the run record; `BotPost::ended_at` returns it, so `post_shown_at` (the strip) shows
  the end, and the card's own time (`rows.rs` `post_card`, iOS `BotPostCardModel`) is the end
  too, falling back to `runAt` for an older engine's post.
- **Compatibility, both ways:** missing `endedAt` decodes (serde `default`, Swift
  `decodeIfPresent`); an unknown field decodes (no `deny_unknown_fields` on `BotPost`; iOS's
  keyed decoder ignores unknown keys) — vector case "a routine payload with a field this build
  doesn't know", iOS `BotModelTests`. Shipped clients (no `endedAt` key in their decoder)
  ignore it.

### 7. Topic card keyboard focus: Tab after the last card moves on

- **On main:** yes. Tab went through `window.focus_next`, which wraps; in a chat window whose
  only tab stops are the cards, Tab after the last card's last action came back to the first
  card.
- **Fix:** `Transcript::leave_cards_forward`: when Tab lands on a card stop at or before the
  one it left (the order wrapped), focus goes on to the chat's composer instead
  (`set_tab_out`, which the shell sets for each tile). Tab to any other stop is untouched.
  Shift-Tab is unchanged.

### 8. iOS typed tool rows expand

- **On main:** yes; only scripts and unknown/MCP calls expanded on iOS.
- **Fix:** shared rule `cypher_proto::view::typed_text` (the desktop's `call_block` text for
  typed calls, moved to proto and used there); the vector `tool-kept-input-v1.json` gains
  `typed` on every typed case (5 existing + 6 new: read, search, glob, web search, plan,
  patch). iOS `RenderToolCall.typedText` / `opensOntoTypedText` and `TypedInputBody` (code
  face, at most 24 lines). A row opens unless its header already shows the text whole
  (as on the desktop); the phone's header shows a short path, so a read's full path is in its
  expansion.

### 9. iOS composer permission panel buttons

- **On main:** yes: full-width text capsules, one per option.
- **Fix:** the panel's actions are `PermissionOptionRow`, the Needs you card's row (named round
  icon buttons for the refusals and broader approvals, the narrowest approval as the prominent
  capsule), with the notice / "Reconnect to answer" under it; the content's height budget now
  uses the measured row height. Option ids (`permission-option-<n>`) are unchanged.

## Commits

| Commit | Item |
|---|---|
| `879b7a55` | 1: code chips set in (desktop card, iOS card, iOS transcript) |
| `a0f6e6b5` | 4: `systemCommand` for `userns-disabled` |
| `7d3342e3` | 2 + 3: Open Permissions on the Providers row; iOS lists every provider |
| `54ae2e1f` | 5 + 7: topics (highlight, count, retry note, abstract budget) and Tab |
| `875085ba` | 6: routine `endedAt` |
| `2e8b32ee` | 8: iOS typed tool rows expand |
| `c7e5f58a` | 9: composer permission panel buttons |
| `6114bb11` | 1, follow-up: the iOS transcript set-in where paragraphs get their style |
| `30b247dd` | 2, follow-up: the iOS Antigravity row's can't-start line |
| `ec8bad21` | 8: snapshot test of opened typed rows (skipped unless asked) |

Items 2 + 3 and 5 + 7 share files (`providers.rs`/`rows.rs`, `topic_card.rs`), so each pair
is one commit.

## Tests

All run on this branch, 2026-12-14 (UTC), on the shared Mac mini (Xcode 27.2; CI pins 27.1).

| Gate | Result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean |
| `cargo clippy --locked -p cypher-ui -p cypher --features cypher/dev-capture -- -D warnings` | clean |
| headless clippy (`scripts/check.sh` `lint` crate set, `--no-default-features --all-targets`) | clean |
| `cargo test -p cypher-ui --no-fail-fast` | 1408 passed, 0 failed, 1 ignored |
| `cargo test -p cypher-proto` | all passed (lib 169; `topics_vectors` 13 incl. `summary_note_vectors`; `typed_text_vectors`) |
| `cargo test -p cypher-doc` | 161 + 8 passed (`kept_input_vectors` with the new typed cases) |
| `cargo test -p cypher-engine --lib sandbox_host` | 2 passed |
| `cargo test -p cypher-engine --test it bots::routines::` (outside the sandbox: openpty) | 17 passed |
| `node --test pi-runtime/policy/sandbox-host.test.mjs` | 5 passed |
| iOS `CypherTests`, whole suite, own simulator (iOS 27.2) | 968 run, 7 skipped, 0 failures |
| iOS, after the two follow-ups: 9 touched/transcript classes | 77 run, 0 failures |
| `swift-format lint --strict` on every touched Swift file | clean |
| `python3 scripts/tests/check-doc-links.py` | documentation links verified |

No failure in any gate, so nothing to check against main. One existing iOS test pinned the
old rule's output (`TopicCardAbstractTests.testTheFitAsksTheRuleAgainOnFewerColumns`: "the
rule's own text, on 39 columns"); it now asks for the rule's text on the widest columns
that fit, which is what it meant. Not run: the iOS UI tests (`CypherUITests`), the Linux
lanes, and `pi-runtime/policy/sandbox-host.linux.test.mjs` (Linux only).

## Seen on screen vs tested only

**Desktop**, private dev instance `ui-leftovers` (mock harness, launchd job
`dev.cypher.ui-leftovers` with `ProcessType Interactive`), a workspace seeded with three
earlier topics (`seedBotRecord`), light theme:

- Seen, item 5: the topic waiting to retry reads "Summary didn't finish · trying again later";
  the first card counts "3 项决定" (4 seeded, 1 undone); its Chinese abstract at ≈45 columns
  (window 1103 px, right panel open) ends on its own `。` after one sentence, and at ≈41
  columns (1060 px) the same sentence wraps to two lines with its `。`; no gpui ellipsis at
  either width.
- Seen, item 7: Tab from the history walks card 1 → Open → card 2 → Open → Summarize again
  → card 3 → Open, and the next Tab leaves the cards; text typed then landed in the composer.
- Seen, item 6: a routine post injected with `endedAt` (run 19:41–19:51, written 21:51)
  shows "Routine · Today 19:51".
- Not seen on the desktop, tested only: item 1 (a quick chat wouldn't start from the driver
  and the workspace chat's run fails without a Pi Runtime, so no mock permission card); items
  2 and 3 (the dev engine has no Pi Runtime, so Providers shows its install prompt and
  Antigravity isn't connected; the windowed test drives the row's link on and off); item 4
  (macOS has no user-namespace problem); item 5's search highlight (the seeded topics have no
  docs to search) and the topic panel's count (not opened).

**iOS**, own simulator `ui-leftovers-ios` (iPhone 17 Pro, iOS 27.2), demo mode:

- Seen, item 3: Settings → Providers lists Claude, ChatGPT, Devin, Antigravity, then "API keys"
  (Local, mvp-lab with its error), in the desktop's words, and the Antigravity row's
  can't-start line (after `30b247dd`).
- Seen, item 4: Settings → Permissions with `-demo-sandbox userns-disabled`: the reason, the
  system-wide lead, the sysctl line, Copy command, Check again.
- Seen, items 9 and 1: the composer's permission panel (`chat-permissions-card`) with the
  round icon buttons and the "Run once" capsule; the Target chip `web` starts at the value
  column with its padding inside.
- Seen, item 1 (iOS transcript): `chat-atlas-w1`'s paragraph that starts with
  `registry_reconnect` — first unfixed (that led to `6114bb11`), then fixed: the box starts at
  the text edge with its left padding.
- Seen, item 5: the demo topics render as before ("Summarizing…" for a queued pass).
- Rendered from a unit test, not tapped in the app: item 8, opened typed rows (a read's whole
  path, a long command, a plan's items), light and dark (`TypedToolRowSnapshots`). The demo's
  typed rows sit in collapsed groups and simctl can't tap.
- Tested only: item 2's "Open Permissions" in the iOS Antigravity detail (needs a tap), item 6
  on iOS (the routine card is above the fold in the demo chat), item 5's retry note on iOS
  (vector test; the demo has no failed pass).

Screenshots are under this worktree's `target/ui-leftovers/shots/` (not committed).

## Where the brief was wrong

- Item 5, "the 'N decisions' count includes undone decisions": the card's count already
  left them out (`topic_card_decisions`); only the topic panel's Decisions button counted
  every decision with the topic's id (and any workspace's).
- Item 5, "'Summarizing…' stays during a retry": a manual "Summarize again" keeps the old
  fallback text on the card, with no "Summarizing…"; the line that stayed was between a
  failed close pass and the engine's next automatic attempt (15 min, then an hour).
- Item 5, "the shared rule budgets 2*cols with no reserve for '…'": true, but not the whole
  cause. The ≈45-column case had no '…' of the rule's at all: two 45-column lines hold 44
  CJK columns each, so a 90-column sentence never fit. The fix fills lines the way a client
  wraps them and reserves the '…' only for a mid-sentence cut.
- Item 5, "search highlights only the first word": desktop only. iOS never highlights in the
  timeline (`TopicJump.words` is carried and unused).
- Item 6, "Routine result cards show the entry time": the strip under the card showed the
  entry's time, the card's own label the run's start (`runAt`); now both show the end.
- Item 2: the Manage dialog's permission-control row already had "Open Permissions"; only
  the Providers row's warning line lacked it.
- Item 8, "`tool-display-v1.json` `kept`": typed calls already keep their typed fields; the
  gap was only that iOS never drew them. The shared rule went into
  `tool-kept-input-v1.json` (`typed`), not the `kept` section.
- Item 7: `topic-card-b3.md` said Tab "is not trapped in the history"; with the cards as the
  window's only tab stops it wrapped back to the first card, which is the trap the brief
  names.
- The memory path `/projects/cypher/MEMORY.md`: the writable store is `/project/MEMORY.md`
  (`/projects/<name>` stores are read-only); the line was changed there.

## Open

- Desktop transcript: a paragraph that starts with inline code still hangs its box 4 px into
  the gutter (glyphs aligned). The iOS transcript now sets it in; if the owner wants the two
  transcripts alike, the desktop needs a first-line indent (gpui has none; a leading
  thin-space margin is the closest).
- A line that wraps onto inline code mid-paragraph is not set in (desktop card: the box hangs
  4 px; iOS transcript: the box is cut at the view's edge, as in `chat-atlas`'s second
  paragraph).
- The `userns-disabled` reason still ends "Only an administrator can turn them on, for the
  whole system.", which the new lead says again. Kept, because an older client shows only
  the reason; trim it once old clients are gone.
- iOS Antigravity row: the warning icon is centred on a three-line message rather than on its
  first line (SwiftUI `Label`); the desktop aligns it to the top.

## Left behind

- Dev instance `ui-leftovers`: stopped (`stop all`, UI and engine exited); launchd job
  `dev.cypher.ui-leftovers` booted out. Its data dirs
  (`~/.cypher-development/local-{engine,ui}-ui-leftovers`) are left.
- Simulator `ui-leftovers-ios` (`58B0E577-BCCA-4381-89C8-72AE0F0EDAA5`): shut down, not
  deleted.
- This worktree's `target/` (build cache, `target/ui-leftovers/` plist, shots and inject file,
  `target/scratch/` logs and the seed script).

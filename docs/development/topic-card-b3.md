# Topic card B3: muted opened summary, keyboard focus, iOS 13 pt

Branch `cypher/topic-card-b3r` (from `cypher/topic-card-b3` @ `12788d73`, which comes from
`cypher/topic-card-b2` @ `3a39d544`). Commit only: nothing pushed, no PR, no tag, no version
bump. Written 2026-12-12. The first session was cut off by an engine restart at 22:32 UTC
with the iOS half and this report uncommitted. A second session carried that work into a new
worktree, reviewed it, finished it and ran every gate; the sections below cover both.

The owner answered three of B2's open questions (12 Dec):

1. The opened summary is muted and neutral, through a **style option on the shared
   markdown renderer** (not a fork); every other caller is unchanged. iOS gets the same
   treatment as an option that leaves other iOS callers unchanged.
2. Keyboard focus on a resting card shows its actions exactly as hover does. Tab reaches
   the actions.
3. iOS opened summary: 14 pt → 13 pt, to match the card.

The narrow CJK-space rule is untouched.

During the first session I asked one question (Tab handling, below), and the owner chose **A**.

## Commits

| sha | what |
|---|---|
| `57042295` | shared renderer: `RenderOptions::muted` + `muted_theme` + `list_marker_color`, test (`crates/ui/src/markdown/render.rs`, `render/tests.rs`; `transcript/comments.rs` gets `muted: false` in its struct literal) |
| `12788d73` | desktop card: muted opened summary, focus shows the actions, Tab handling in the transcript, focused-action wash, test (`crates/ui/src/transcript/topic_card.rs`, `transcript/render.rs`) |
| `ce75ef12` | iOS: `MarkdownTone` environment value, the card's 13 pt muted tone, tests (`apps/ios/Cypher/Markdown/MarkdownBlockView.swift`, `Bots/Memory/MemoryMarkdown.swift`, `Bots/Chat/TopicTimeline.swift`, `apps/ios/CypherTests/Bots/TopicMarkdownToneTests.swift`, `TopicCardSnapshotTests.swift`) |
| `cd7c4fdc` | desktop: Shift-Tab reaches back into the previous card's actions (found on screen in the second session), and the test now also covers Enter on the card (`crates/ui/src/transcript/topic_card.rs`) |
| (this) | design-doc wording (`docs/design/workspace-segments.md`, `-clients.md`), this report and its screenshots |

## 1. Muted markdown (desktop)

`RenderOptions` gains `muted: bool`, default `false` (`RenderOptions::settled` and the one
struct literal in `transcript/comments.rs` set it to false). When it is on:

- `render_tree` draws the whole tree with `muted_theme(theme)`: `text = text_muted`, and
  every chat colour override a run or fence would take is dropped (`markdown_link`,
  `inline_code_text`, `inline_code_background`, `code_block_background` → `None`;
  `code_block_text = text_muted`). So prose, **bold**, headings, links (with underline),
  inline code (on the neutral wash), strikethrough, fence text and the fence label all
  read in the secondary ink.
- List numbers and bullets: `list_marker_color(theme, true)` = `text_faint`. Without
  `muted` they stay the accent, as before.
- Block quotes: a `theme.border` rail and no wash (the accent rail and wash otherwise).
- Fences: no syntax highlight is requested, and a mermaid or diff fence draws as its
  plain source (`render_code_block` with no highlight), so there is no diagram or diff
  colour.
- Layout is the same as the default tone. The test checks the same text, fonts, lengths
  and code ranges, with only colours differing.

Limits, by design: `render_tree` applies `muted`. A surface that calls `render_block`
directly would also need the muted theme, and none does today. The flatten cache does not
key on `muted`, so a surface keeps one value per row key; the field's doc comment says so.
The card passes no cache.

The card: `summary_markdown` sets `opts.muted = true` and no longer overrides
`card.text` itself.

**Measured on screen** (darkest/brightest glyph pixel per region, from the dev app's own
renders. The light values were re-measured on the final build in the second session, on
`light-open.png`, and came out identical. Dark is the first session's measurement, at
`12788d73`.):

| region | light | dark |
|---|---|---|
| resting abstract (reference: the card's secondary ink) | 82,82,82 | 171,171,171 |
| opened: body, headings, inline code, link, fence text | 82,82,82 | 171,171,171 |
| opened: list numbers and bullets | 109,109,109 | 125,125,125 |
| opened: quote rail | 215,215,215 | — |
| decisions below (unchanged, full ink) | 34,34,34 | 242,242,242 |

Every value has r = g = b: no hue anywhere in the opened summary.

## 2. Keyboard focus shows the actions (desktop)

- Each card has its own `FocusHandle` (`TopicUi::focus`, a tab stop, index 0), tracked by
  the card's div instead of the auto handle that `.tab_index(0)` used to create. Since
  `cd7c4fdc`, Open and Summarize again also have stable handles (`TopicUi::action_focus`,
  `CardActionFocus`) instead of `.tab_index(0)`'s auto handles.
- `focused = (card handle contains focus || an action handle is focused) &&
  window.last_input_was_keyboard()`. The actions show when `hovered || focused || open`,
  so they are the same overlay element and drive the same `fade_right` as on hover. Focus
  on the card **or on one of its actions** keeps them shown, so Tab can walk into them.
- This is focus-visible, gpui's own rule for focus styling: keyboard focus shows the
  actions and a mouse click's focus doesn't. Once the mouse moves (gpui flips the input
  modality and redraws), hover decides again.
- **Tab handling (the owner's choice A).** Nothing in the chat window moved focus on Tab
  before (see "Where the brief was wrong"). The transcript root now handles Tab and
  Shift-Tab while focus is inside it: `window.focus_next` / `focus_prev`, then
  `stop_propagation`, the same pattern as Settings' sidebar (`shell/render.rs`). With
  Ctrl/Alt/Cmd/Fn held, or while the attachment lightbox is open, the key passes on as
  before. Focus gets into the transcript as it always has: a click in the history focuses
  it. The composer, the sidebar and the rest of the window are unchanged, and the
  transcript holds no text inputs whose Tab it could take.
- **Shift-Tab back into a card (added in the second session, `cd7c4fdc`).** I saw this on
  screen: Shift-Tab from card 2 landed on card 1 itself and skipped card 1's Open. The
  cause is that actions are only drawn while shown, and only drawn elements are tab stops.
  Now, when Shift-Tab lands on a card from outside it, focus moves on to that card's last
  action. A focused action makes the card draw its actions from the next frame, because
  `is_focused` compares the window's focus id and needs no drawn frame. So backward order
  mirrors forward order: next card → Summarize again / Open → card.
- Enter/Space on a focused action is gpui's built-in keyboard click, so Open and
  Summarize again work from the keyboard. On the card itself, Enter unfolds or folds it
  (its own click). Since `cd7c4fdc` the test covers this.
- **Added beyond the brief:** a keyboard-focused action gets the same wash the pointer
  gives it (`.focus_visible(bg wash 0.08)`). Without it, "card focused" and "Open focused"
  rendered pixel-identical (both were captured before the wash was added), so nothing
  showed which one Enter would press. It is the hover look in neutral ink, with no ring or
  border. The card itself gets no focus mark (open question 1).

Test `keyboard_focus_shows_the_actions_as_hover_does` (1 and 2 actions):

- the history focused, then Tab → the card's handle is focused;
- the header, title, abstract, actions and Open bounds are **equal** to the hover rig's;
  header, title and abstract are equal to the resting ones; focus doesn't unfold the card;
- Tab → focus is inside the card but not on it (Open), the actions still show, and Enter
  (key down and up) emits `OpenTopic c1`;
- with 2 actions, Tab → Enter emits `RetryTopicSummary c1`, then Shift-Tab back;
- Shift-Tab → the card again, actions shown;
- a mouse move away from the card → the actions are gone (focus-visible);
- (`cd7c4fdc`) the history focused again, Shift-Tab → the card's **last** action is
  focused and shown, and Enter there is its click; Shift-Tab walks back to the card;
- (`cd7c4fdc`) Enter on the card unfolds it, and Enter again folds it.

## 3. iOS: the card's tone, 13 pt

- `MarkdownTone` (in `MarkdownBlockView.swift`) carries `textSize`, `lineHeight`,
  `codeTextSize`, `blockGap` and `muted`. It is a SwiftUI environment value
  (`\.markdownTone`) whose default, `.transcript`, holds exactly the old `MD` constants
  with `muted = false`, so every surface that sets nothing reads as before. That covers
  the transcript, memory pages and connection answers.
- `MarkdownBlockView`, `CodeBlockView`, `HighlightedCodeView`, `BlockquoteView`,
  `ListBlockView`, `TableBlockView` and `MemoryMarkdown` (its block gap) read it. When
  muted, `tone.ink` sets every glyph to `Theme.textMuted`, links, inline code, file chips'
  names and code included. Fonts, links, code boxes and paragraph styles are untouched.
  Links stay muted on screen because `SelectableTranscriptText` sets
  `linkTextAttributes = [:]`. Markers use `Theme.textFaint` and the quote has a
  `Theme.border` rail and no wash. Fences get no highlight pass, and mermaid/diff fences
  draw as plain code.
- `TopicCardView` sets `.environment(\.markdownTone, .card(size: abstractFontPx))`.
  That is the card's own 13 pt (`TopicAbstractLayout.fontPoints`), scaled by Dynamic
  Type exactly as the resting abstract is. Line height is `13 × 18/12.5` → 19, code 12,
  and block gap 6, the desktop card's proportions. Headings scale from the body.
- **Focus on iOS:** nothing to do. The iOS card has no hover/focus overlay. Its actions
  are icon buttons that are always shown (and are ordinary SwiftUI buttons for Full
  Keyboard Access). The card body is a tap gesture with an accessibility action.

Second-session review of the carried-over iOS diff: the diff was sound and needed no
change. The only gap I found is minor and left as is: code inside the card keeps the
transcript's 18 pt fence line height (`TranscriptTextStyle.code` reads `MD.codeLineHeight`)
where the desktop card uses 16 px.

## Gates (all on the final code, `cd7c4fdc` + this commit's docs)

| gate | result |
|---|---|
| `cargo test --locked -p cypher-ui` | **1367 passed, 0 failed, 1 ignored** (the ignored one is the pre-existing `kit::ripples::tests::preview`). New in B3: `a_muted_tree_is_one_neutral_ink`, `keyboard_focus_shows_the_actions_as_hover_does`. B2's `hovering_a_card_moves_nothing` and `an_opened_summary_is_markdown_and_its_links_are_their_own` pass unchanged. The extended focus test re-ran green with all 13 `topic_card` tests after its last edit |
| `cargo test --locked --no-fail-fast -p cypher-proto` | **188 passed, 0 failed** (16 binaries, lib 149). The crate is untouched |
| `cargo clippy --locked -p cypher-ui -p cypher --all-targets -- -D warnings` | clean |
| `cargo clippy --locked -p cypher-ui -p cypher --features cypher/dev-capture -- -D warnings` | clean (CI's second macos-lint line) |
| `cargo fmt --check -p cypher-ui -p cypher-proto` | clean |
| iOS `CypherTests`, one full run on my own simulator `tcb3r-ios` (iPhone 17 Pro, iOS 27.2, UDID `8AA037CE-…`, deleted afterwards) | **896 tests, 0 failures**, `** TEST SUCCEEDED **`. Includes `TopicMarkdownToneTests` (3) and the snapshot rig `TopicCardSnapshotTests.testRenderCards`, run with its snapshot dir set |
| `swift-format lint --strict --recursive` on `apps/ios/Cypher`, `CypherTests`, `CypherUITests` (as `scripts/check.sh ios`) | clean |

All cargo runs had `CYPHER_*`/`PI_*` unset, `CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0`.
iOS used Xcode 27.2 (27B52); the pinned 27.1 (`.xcode-version`) is not installed here, so
CI's toolchain may still disagree on formatting or compiler verdicts.

### Mutation checks (not committed)

| mutation | result |
|---|---|
| `if hovered \|\| focused \|\| open` → `if hovered \|\| open` (focus no longer shows the actions), on `12788d73`'s code | the focus test **FAILED** at "1 action(s): focus draws what hover draws, where hover draws it" (actions/Open bounds `None` vs the hover rig's) |
| the same mutation on the final code (`cd7c4fdc`) | **FAILED** at the same assertion |
| `reach_back_into_card` not called (the Shift-Tab fix off) | **FAILED** at "Shift-Tab from outside reaches the last action" |

Each was reverted; afterwards the test passed again and `crates/` held no mutation (checked
by `grep MUTATION` = 0 and the full gate run above).

## Seen on screen vs only tested

**Seen** on my own dev instance `tcb3r` (second session; launchd one-shot
`dev.cypher.tcb3r` with `ProcessType Interactive`, seeded with three topics through
`Mutate seedBotRecord`, window 1320×880 pt, light theme). Card 1's summary has two
headings, a numbered list with bold lead-ins, a bulleted list, inline code, a link, a quote
and a `bash` fence:

- Opened card 1 (mouse click): everything in one neutral secondary ink, faint grey
  numbers and bullets, grey quote rail, neutral code plate. See the table above.
  ![](topic-card-b3/light-open.png)
- Keyboard focus. A click in the history, then Tab → card 1 shows Open
  ![](topic-card-b3/light-focus-card.png). Tab → Open, washed
  ![](topic-card-b3/light-focus-open.png). Tab → card 2 shows Open and Summarize again,
  with its title fading under them ![](topic-card-b3/light-focus-next-card.png).
- **Nothing moves** (pixel diff, rest vs focus). With card 1 focused, the 1360 px left of
  the actions strip is **byte-identical** to rest across both cards, and the 555 differing
  pixels all lie in the strip. With card 2 focused, card 1 and card 2's abstract and count
  line are identical, and its title row is identical up to x = 1050 px. Past that are the
  fade and the actions.
- A mouse move after keyboard focus hands back to hover: the frame is byte-identical to
  rest.
- **Shift-Tab**: before `cd7c4fdc`, Shift-Tab from card 2 gave card 1 (identical to the
  "card 1 focused" frame), skipping its Open. After it, on the rebuilt UI, Shift-Tab from
  card 2 gives card 1's Open washed (byte-identical to the forward "Open focused" frame)
  ![](topic-card-b3/light-shift-tab-back.png), and Shift-Tab again gives card 1.
- First session, at `12788d73`: dark opened card ![](topic-card-b3/dark-open.png), dark
  focus on Open ![](topic-card-b3/dark-focus-open.png) and on card 2's Open
  ![](topic-card-b3/dark-focus-next-open.png), and light rest
  ![](topic-card-b3/light-rest.png).
- iOS: the snapshot rig's renders of the real `TopicCardView` (393 pt, @3x), light and
  dark, card 1 opened. They show the 13 pt summary in one grey ink, grey list numbers and
  bullets, a grey quote rail and an uncoloured fence, above the full-ink decisions:
  ![](topic-card-b3/ios-light-open.png) ![](topic-card-b3/ios-dark-open.png). These are
  test renders, not the running app.

**Only tested, not seen:**

- Enter/Space on the card or on an action in the running app. The dev-capture driver's
  `key` sends only a key-down (`dispatch_keystroke`), and gpui's keyboard click fires on
  key-up, so the driver cannot press it. I tried it: Enter on the focused card left it
  folded on screen. The unit test sends down and up and covers both.
- Dark theme after `cd7c4fdc`. The rendering code for colours did not change after
  `12788d73`.
- Narrow widths, and a link click in the muted card.
- The iOS app running on a device or simulator.

## Where the brief was wrong

- **"Tab reaches the actions"** assumed Tab moves focus in the chat window. It didn't:
  gpui has no built-in Tab traversal, and only Settings' sidebar and the provider dialogs
  call `focus_next`. The composer's Tab handler passes the key on when no mention list is
  open, and nothing above it acted on it. A mouse click was the only way to reach the
  cards' `tab_index(0)`, and a click also unfolds the card. I asked; the owner chose
  transcript-scoped Tab handling (A).
- **"The owner's earlier rule was hover/focus"**: B2 had already shown the focus half was
  never built. The card had `tab_index(0)` but nothing read its focus.
- **The B2 report's premise for item 1** ("renders in near-full ink"): measured, B2's
  body text was already in `text_muted`. Its theme copy set `text = text_muted`, and
  the renderer's runs use `theme.text`. What was coloured were the list numbers and
  bullets (accent) and the quote (accent rail and wash). Under a chat theme with link or
  code overrides, links and code would also have been coloured. The shared option fixes
  all of these. In the default theme the body ink itself is unchanged from B2.
- **iOS snapshot rig name**: the brief says `TEST_RUNNER_CYPHER_SNAPSHOT_DIR`. The topic
  card's rig reads `TOPIC_CARD_SNAPSHOT_DIR` (`TEST_RUNNER_TOPIC_CARD_SNAPSHOT_DIR`); the
  other name belongs to the tool-catalogue rig.
- **First session, machine rule vs reality**: after waiting 20 minutes (20:49 → 21:09)
  for the shared heavy lock (held by another worktree), the first session ran its gates
  without it. Other sessions were also running unlocked builds.
- **Resume brief**: "plist and data under this worktree's `target/`". The plist, logs and
  rig scripts are under `target/b3r/`, but `scripts/dev-instance.sh` fixes the instance's
  data dirs at `~/.cypher-development/local-{engine,ui}-tcb3r`. Redirecting `HOME` to move
  them was not worth the risk (keychain, env file), so the data dirs stayed there.
- **Resume brief**: "warm the build by cloning the old `target/`". This worked this time
  (cloned with `cp -c -R -p`). Clippy re-checked only the workspace crates, in 59 s.
- **Draft report claim** "On the card itself, Enter unfolds or folds it": it was true, but
  no test covered it and the on-screen attempt can't work through the driver (see above).
  The test now covers it.

## Open questions for the owner

1. **A focus mark on the card itself.** A focused card shows its actions (the hover look),
   and a focused action shows its hover wash. The card body has no mark of its own, so
   "card focused" and "card hovered" look the same. Options: (a) leave it, since the
   actions appearing is the mark (shipped); (b) make the card's border one step darker
   while keyboard-focused (neutral ink, `focus_visible`); (c) put the hover wash on the
   whole card. I recommend (a) or (b); a glow or colour is out by the owner's rule.
2. **Tab leaving the history.** Tab moves through the window's tab stops in paint order.
   After the last card's actions it goes on to whatever is next in the window, and it
   wraps; it is not trapped in the history. Fine as is?
3. **iOS fence line height in the card** (minor): 12 pt code on 18 pt lines vs the desktop
   card's 16 px. Leave it, or add a code line height to `MarkdownTone`?
4. **dev-capture `key` sends no key-up**, so no driver can press a gpui button from the
   keyboard. Add a `press COMBO` (down and up) command? It is a small change but outside
   this step.

## Leftovers

Cleaned in the second session:

- The first session's instance `tcb3`: `dev-instance.sh stop all` (UI already gone,
  engine pid 84452 with cwd in the old worktree stopped), `launchctl bootout
  gui/501/dev.cypher.tcb3`, and its simulator `tcb3-ios` (`446C69DB-99DB-…`) deleted.
- Mine: instance `tcb3r` stopped (UI and engine), `dev.cypher.tcb3r` booted out, and
  simulator `tcb3r-ios` (`8AA037CE-C68A-…`) deleted. No `tcb3*` launchd job or simulator
  remains. The two `target/debug/cypher headless` processes still running belong to
  other worktrees (`cypher-scan-and-todo-2`, `cypher-agy-round-4`).

Left on disk: the data dirs `~/.cypher-development/local-{engine,ui}-tcb3r` and
`…-tcb3`, plus this worktree's `target/` (build cache, `target/b3r/` rig scripts and logs).
I did not delete them, because the rules allow no `rm` outside my own scratch. The old
worktree `cypher-topic-card-b3` is unmodified and still holds its uncommitted copy of the
iOS work, which is now committed here as `ce75ef12`.

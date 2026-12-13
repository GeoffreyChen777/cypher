# Topic card, option B

Branch `cypher/topic-card-b`, from `origin/main` `7a9ecc93`. Commit only: nothing pushed,
no PR, no tag. Written 2026-12-12 ~00:05 UTC.

The owner found the shipped topic card cluttered and saw the UI shift slightly on hover.
Option B, which they chose: the resting card becomes date + title + a 2-line abstract + one
quiet "N decisions" line; the decisions move into the expanded card; markdown markers no
longer leak into the abstract; hover actions become an overlay, so the title never moves.

## Commits

| sha | what |
|---|---|
| `78e0c2c4` | shared: markdown flattener, count line, vectors (`crates/proto`, `protocol/vectors`) |
| `64da170c` | desktop card (`crates/ui/src/transcript/topic_card.rs`) |
| `cce072a4` | iOS twin (`apps/ios/Cypher/Bots/TopicPlain.swift`, `BotTopics.swift`, `Chat/TopicTimeline.swift`, tests) |
| (this) | report, screenshots, design-doc wording (`docs/design/workspace-segments*.md`) |

## Before and after

Live dev instance `topic-card-b`, a workspace seeded with three earlier topics. Their
summaries carry headings, numbered lists with bold, backtick paths (`/dev/shm`,
`data/rank_*.pt`, `scripts/release_notes.py`) and a link. Topic 1 has five long CJK
decisions, topic 2 has one, topic 3 has none and a fallback summary (so it shows two hover
actions). The "before" shots are origin/main's own binary, built in this worktree before any
UI change.

| | before (origin/main) | after |
|---|---|---|
| resting, light, wide | ![](topic-card-b/before-light-rest.png) | ![](topic-card-b/after-light-rest.png) |
| opened, light, wide | ![](topic-card-b/before-light-open.png) | ![](topic-card-b/after-light-open.png) |
| resting, dark, wide | — | ![](topic-card-b/after-dark-rest.png) |
| opened, dark, wide | — | ![](topic-card-b/after-dark-open.png) |
| resting, narrow (≈51 cols) | — | ![](topic-card-b/after-dark-narrow-rest.png) ![](topic-card-b/after-light-narrow-rest.png) |
| opened, narrow, no decisions | — | ![](topic-card-b/after-dark-narrow-open-no-decisions.png) |

Hover, two actions (topic 3). Before: ![](topic-card-b/before-rest-two-actions.png)
![](topic-card-b/before-hover-two-actions.png). After:
![](topic-card-b/after-rest-two-actions.png) ![](topic-card-b/after-hover-two-actions.png).
Hover, one action (topic 1), after: ![](topic-card-b/after-rest-one-action.png)
![](topic-card-b/after-hover-one-action.png).

iOS (the real `TopicCardView`, rendered from a unit test at 393 pt):
![](topic-card-b/ios-light-rest.png) ![](topic-card-b/ios-dark-rest.png)
![](topic-card-b/ios-light-open.png) ![](topic-card-b/ios-dark-open.png)

## What changed

**Resting card** (both clients): date, title (semibold on desktop, the strongest ink), the
abstract (muted, 2 lines, cut at a sentence as before), and — only when the topic has
active decisions — one faint line in the faintest ink:
`5 decisions · open to read`, `1 decision · open to read`, `5 项决定 · 展开查看`. With no
decisions there is no line at all. The `◆` marks and the "+N more" row are gone. The count
line is plain text: the click is the card's own, as before.

**Expanded card**: the whole summary as plain text, one line per source line; a hairline;
every decision (full ink) with the owner's words under a left rule (faint), 10 px apart on
the desktop and 12 pt on iOS; then the forensic detail line. Nothing it showed before was
removed.

**Language of the count line**: `topic_text_is_chinese(title + summary + every decision's
text)`. It is Chinese when there is at least one Han character and no fewer Han characters
than Latin words. The app's chrome is English-only, so the line follows the card's content.
That choice is mine, and it is open question 1 below.

## The stripping rule (`cypher_proto::bot_topics`, Swift `TopicPlain.swift`)

A small, table-driven tokenizer rather than a markdown renderer. It has to be ported to Swift
and agree to the character, so pulldown-cmark was not used (proto doesn't depend on it, and
iOS couldn't call it). Two outputs:

- `topic_plain_text(md)`: one line per source line that says something. The expanded card
  shows this.
- `topic_plain_paragraph(md)`: those lines as one paragraph. The abstract is cut from it
  (`topic_summary_abstract` now calls it), and decisions and the owner's words are shown
  this way.

Removed, per line: blank lines; thematic breaks (`---`, `***`, `___`); setext underlines
(`===`); table alignment rows; leading `>`, `#`–`######` (and closing `#`s), bullets
`-`/`*`/`+`, ordered markers `1.`/`1)`, and a task box after a bullet. These are removed
repeatedly, so `### 1. **结论**` becomes `结论`. Fence lines are dropped, but the lines inside
a fence are kept verbatim, with no inline rule. Table cells are joined with ` · `.

Inline:

- `\*` keeps the `*` as text.
- Code spans keep their text and lose the backticks. Unmatched backticks stay.
- `[text](https://a.b)`, `![alt](https://a.b/i.png)` and `[text][ref]` keep the text. `<https://…>` keeps the URL.
- Emphasis `* ** *** _ __ ___` and strikethrough `~~` lose their marks only when an opening
  run (not followed by a space) meets a later closing run of the same character and length
  (not preceded by a space).
- A run between two word-or-path characters (ASCII letters and digits, `/ . _ -`) is never a
  mark. Nor is an `_` run with a letter or digit on its outer side.

Joining: lines are joined with a space, except after CJK or full-width punctuation or between
two CJK characters (`一致。数据配比`, not `一致。 数据配比`). A heading without its own
punctuation takes `：` after a CJK character, else `:`. So `### 1. \`/dev/shm\` 写满` over its
paragraph reads `/dev/shm 写满：第 3 步…`.

Examples (all in the `plainText` vector section):

| markdown | paragraph |
|---|---|
| ``### 1. `/dev/shm` 写满`` + paragraph | `/dev/shm 写满：第 3 步…` |
| `1. **ViT 谱取证**：…` | `ViT 谱取证：…` |
| `Kept data/rank_*.pt; num_workers_per_rank; src/**/*.rs; 2 * 3 * 4` | unchanged |
| `我们用**ViT**模型做了**谱分析**。` | `我们用ViT模型做了谱分析。` |
| `set _private_ and __init__ and my_var_name` | `set private and init and my_var_name` |
| ``Run `rm *.tmp` and `a_b_c` `` | `Run rm *.tmp and a_b_c` |
| `Use \*literal\* stars, a lone ** and an `` `unclosed`` tick` | escapes resolved, the rest unchanged |

The rule is still sentence-aware: it flattens first, then `topic_summary_abstract` cuts the
prose at a sentence as before. One existing vector case changed because of this. "newlines and
bullets read as one paragraph" used to keep the summary's `- ` bullets literally; it now reads
`你定下的事：卡片只留标题、日期和摘要。消息数和时间范围移到展开后。其余照旧。`. Every other
existing case is unchanged.

Inline code is drawn as plain text, not as a styled code span, on both clients. The brief made
styling optional; adding it would mean the flattener returning spans instead of a string.

## The overlay (desktop)

- The card is `relative()`. The actions are one `absolute()` row at the card's top-right,
  inside its padding: `top = pad_y + title_line/2 − 12`, `right = pad_x − 8`, so the labels'
  right edge lines up with the text edge. They are drawn only while the row is hovered or the
  card is opened, as before (so keyboard reachability is unchanged: an opened card shows them,
  with `tab_index(0)`).
- The header row always has `pr(actions_reserve(fallback))`: the width of the actions *this
  card can show* (Open = 48 px; Open + Summarize again = 48 + 2 + 112 px), less the 8 px
  outset, plus 4 px of air. It depends on the card, never on hover. The action buttons now have
  fixed widths, so the reserve is exact.
- The old 48 px action lane inside the header row is gone, and with it both causes of the
  shift. With two actions the lane widened and the title re-truncated. With one action the
  24 px button made the 17 px header row taller (in origin/main's binary the card's top edge
  moves ~6 px on hover; see the before-hover shots).
- Clicks on the actions still `stop_propagation`, so the card is still the one click target.

iOS had no hover: its icon buttons (`text.bubble`, plus `arrow.clockwise` on a fallback
summary) are always laid out, so nothing reflows there and no overlay was needed. On iOS the
change is the count line, plain text, and decisions only when open.

## Tests run

| suite | result |
|---|---|
| `cargo test -p cypher-proto` | **188 passed, 0 failed**. New: `a_cards_text_has_no_markdown_markers`, `the_count_line_counts_in_the_cards_language`; `topics_vectors` reads `plainText` (18 cases), `cardLanguage` (6), `countLine` (6), `restingCard` (3: no decisions / one / five) and 5 new markdown-CJK `summaryAbstract` cases (wide 92 and phone 51 columns) |
| `cargo test -p cypher-ui` | **1363 passed, 0 failed, 1 ignored** (pre-existing ignore). New/changed: `hovering_a_card_moves_nothing` (header, title and abstract bounds equal hovered and not hovered, with 1 and 2 actions; the actions stay clear of the title and sit on its line), `the_count_line_is_the_cards_own_click`, `quiet_card_vectors` (plainText + restingCard through `topic_card`) |
| hover test, mutation check | made the reserve depend on hover → `hovering_a_card_moves_nothing` **failed** ("1 action(s): nothing moved"); reverted |
| `cargo clippy -p cypher-ui -p cypher-proto --all-targets -- -D warnings` | clean |
| `cargo fmt --check` (both crates) | clean |
| Swift port vs vectors, macOS `swiftc` harness (before any xcodebuild) | **72/72** checks |
| iOS CypherTests, full run, own simulator (iPhone 17, iOS 27.2) | **892 executed, 2 failures (1 unexpected)**. The unexpected one is `NotificationNavigationTests.testNotificationTapsOpenSessionsWithoutCrashing` ("Timed out waiting for first open"). It is outside this change; re-run alone it passed (class 4/4). It looks load- or order-dependent and was **not** investigated or fixed. The expected failure is a pre-existing `XCTExpectFailure`. |
| iOS topic suites after the last edit (`TopicsVectorTests`, `TopicCardAbstractTests`, `TopicCardSnapshotTests`) | **16 passed, 0 failed**; new `testPlainText`, `testRestingCard` |
| swift-format strict lint (6 touched files) | clean |

## Seen on screen vs only tested

Seen in the running desktop app (own instance, origin/main binary for "before", branch binary
for "after"):

- Before: `###`, `**`, backticks and `- ` in the abstracts; `◆` decisions and "+2 more" at
  rest; raw markdown in the opened summary.
- After, light and dark, at 1340 px and narrow (≈51 columns, right panel open):
  - no markers anywhere on the card;
  - one faint `5 项决定 · 展开查看` / `1 项决定 · 展开查看` line at rest, and none on the
    card with no decisions;
  - opened card: plain-text summary, 5 decisions with words, the detail line.
- Hover: with one action and with two, wide and narrow, the actions appear at the top-right
  and the title, abstract and count line don't move. The left 1000 px of the transcript was
  byte-identical at rest and hovered (both cards, wide); for origin/main the same comparison
  differs.
- iOS: seen only as PNGs rendered from a unit test (`TopicCardSnapshotTests`, the real
  `TopicCardView` in a `UIWindow`), not in the running app. Taps on iOS were not exercised
  live.

Only tested, not seen:

- keyboard (Tab) reaching Open on an opened card (code path unchanged);
- the English count line on screen (vector and unit tests only; the seeded topics are all
  Chinese);
- iOS Dynamic Type sizes with the count line.

## Where the brief was wrong or incomplete

- "the actions lane is `min_w(px(48.0))` … `Open` + `Summarize again` is wider, so the title
  column shrinks": true for two actions. With **one** action the shift had a different cause:
  `Open` fits the 48 px lane, but its 24 px height made the header row taller than the 17 px
  title line, so the card grew ~6 px (seen in origin/main's binary; also noted in project
  memory from the option-A live check). The overlay removes both.
- The brief says hover on iOS may need care: iOS never had hover actions. Its buttons were
  always laid out, so nothing reflowed there before or after.
- The brief describes the opened card as showing "the whole summary". It did, but as raw
  markdown (`### 2. 缓存与看板`, `**缓存目录**`, `[构建看板](https://…)`). The opened summary
  is now plain text too.
- `crates/proto` does not depend on pulldown-cmark (the UI crate does), and iOS cannot call
  Rust, so the rule is a hand-written tokenizer with a Swift port, both pinned to the same
  vectors.

## Leftovers

- Dev instance `topic-card-b` stopped (`stop all`: UI and engine exited); launchd job
  `dev.cypher.topic-card-b` booted out; simulator `A91BAC04-CDAE-4549-9671-5B0440B8D552`
  (created for this) deleted.
- The instance's data dirs (`local-engine-topic-card-b`, `local-ui-topic-card-b` under the
  dev root) are left on disk. Raw full-size shots, the seed script and the plist are in this
  worktree's `target/tcb/` (not committed). The seed script is `target/tcb/seed_topics.py`
  (Mutate `seedBotRecord`); the shim `target/tcb/shim/cargo` let `dev-instance.sh start` run
  under launchd without rebuilding.
- `TopicCardSnapshotTests` is committed and skips unless
  `TEST_RUNNER_TOPIC_CARD_SNAPSHOT_DIR` is set.
- Not fixed: the iOS `NotificationNavigationTests` flake above. The gpui ellipsis-net gap noted
  in the option-A work (the rule doesn't budget its own '…') is untouched.

## Open questions for the owner

1. **Count line language.** It follows the card's content (Chinese cards say
   `5 项决定 · 展开查看`, English cards `5 decisions · open to read`), while the rest of the
   chrome stays English ("Open", "Summarize again", dates). Keep it, or always English?
2. **Opened summary.** It is now plain text, one line per source line, so headings and list
   items lose their visual structure (a heading is just a line). Should the expanded card render
   the summary as real markdown on the desktop (the transcript renderer exists) instead?
3. **Inline code.** Paths like `/dev/shm` now read as plain text. A code-span style in the
   clients would need the flattener to return spans. Worth it?
4. **Reserve width.** A fallback card's title gives up ~154 px on the right at all times (the
   room for "Open" + "Summarize again"), so long titles on those cards truncate earlier even
   when the actions are hidden. That is the price of zero movement; the alternative is to fade
   the title under the actions.

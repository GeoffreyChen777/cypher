# Topic card B2: the owner's answers to option B's questions

Branch `cypher/topic-card-b2`, from `cypher/topic-card-b` @ `1b4352d6`. Commit only: nothing
pushed, no PR, no tag, no version bump. Written 2026-12-12, ~19:20 UTC.

The owner answered the four open questions in `docs/development/topic-card-b.md`:

1. The count line keeps following the card content's language. **No change made.**
2. The opened card's summary is real markdown on both clients. The resting abstract stays
   plain text.
3. The resting abstract gets no code style, but the stray spaces around removed code spans
   go.
4. Drop the fixed title reserve. The title spans the row, and the hover actions overlay its
   end, which fades out under them.

## Commits

| sha | what |
|---|---|
| `a5bbe621` | shared: span tightening in `topic_plain_*`, 17 new `plainText` vector cases (`crates/proto/src/bot_topics.rs`, `protocol/vectors/workspace-topics-v1.json`) |
| `baa300b9` | desktop: opened summary as markdown, no reserve, title fade (`crates/ui/src/transcript/topic_card.rs`, `crates/ui/src/kit/edge_fade.rs`, `crates/ui/src/transcript/render.rs`) |
| `f53de2ed` | iOS: the Swift twin of the tightening, opened summary as markdown (`apps/ios/Cypher/Bots/TopicPlain.swift`, `Chat/TopicTimeline.swift`, `BotTopics.swift`) |
| `30d7120c` | design-doc wording (`docs/design/workspace-segments.md`, `workspace-segments-clients.md`) |
| (this) | this report and its screenshots (`docs/development/topic-card-b2/`) |

## 3. Stray spaces: the rule, exactly

The tokenizer now marks the first and last character of every **span whose marks it
removed**. These are:

- a code span's text (its backticks);
- a link's or an image's text (`[text](https://a.b)`, `![alt](https://a.b/i.png)`, `[text][ref]`);
- an autolink's URL (`<https://…>`);
- the content of a pair of emphasis or strikethrough runs (`*`, `**`, `***`, `_`, `__`,
  `___`, `~~`).

**Not spans:** escapes (`\*`), block markers (`#`, `-`, `1.`, `>`), table pipes, an unclosed
backtick, and anything inside a fence.

A run of unescaped whitespace that a span starts right after, or ends right before, is
dropped when the two characters it stands between **meet tight**
(`meets_tight` / `TopicPlain.meetsTight`). Two characters meet tight when either:

- both are characters Chinese and Japanese set with no space (`sets_tight`): ideographs, kana,
  bopomofo, CJK punctuation, full- and half-width forms U+FF01–FF9F (not hangul: Korean
  spaces its words); or
- either one is CJK or full-width punctuation (`is_wide_punct`: U+3000–303F, FE30–FE4F,
  FF01–FF0F, FF1A–FF20, FF3B–FF40, FF5B–FF65).

The whole run goes at once: several spaces or a tab count as one run. A span's own spaces
(inside backticks) are never touched.

The owner's example: `讨论了 \`磁盘空间\` 和 \`target/\`` → **`讨论了磁盘空间和 target/`**.

Edge cases, all in the `plainText` vector section and checked by both sides:

| case | markdown | reads |
|---|---|---|
| owner's example | ``讨论了 `磁盘空间` 和 `target/` `` | `讨论了磁盘空间和 target/` |
| Latin span beside CJK | ``先跑 `cargo test` 再说，`target/` 目录也清掉`` | `先跑 cargo test 再说，target/ 目录也清掉` |
| CJK span, CJK on one side only | ``运行 `构建` now, then `测试` 一下`` | `运行构建 now, then 测试一下` |
| Latin on both sides | ``Run `cargo test` and `构建` now`` | unchanged spacing |
| CJK / full-width punctuation | ``见（ `README.md` ），然后跑 `cargo build` 。完成，`x` 已合并`` | `见（README.md），然后跑 cargo build。完成，x 已合并` |
| several spaces and a tab | ``讨论了   `磁盘`  \t 和 `inode` `` | `讨论了磁盘和 inode` |
| span at start / end | ``` `缓存` 和 `target/` 占满了 `磁盘` ``` | `缓存和 target/ 占满了磁盘` |
| bold / italic / strike | `我们 **决定** 先合并 *主干* 再 ~~发布~~ 。` | `我们决定先合并主干再发布。` |
| links / autolinks | `详见 [报告](https://a.b/r) 和 <https://a.b/c> 。` | `详见报告和 https://a.b/c。` |
| no marker removed | `讨论了 磁盘空间 和 target/` | unchanged |
| escapes | `价格 \*不变\* 了` | `价格 *不变* 了` |
| unclosed backtick | ``差一个 `反引号 在这里`` | unchanged |
| a span's own spaces | ``执行 `` 甲  乙 `` 即可`` | text `执行甲  乙即可`, paragraph `执行甲 乙即可` |
| nested | ``用 **`构建`** 脚本，再看 [**报告**](https://a.b/r.md) 。`` | `用构建脚本，再看报告。` |
| kana vs hangul | ``これは `テスト` です。그리고 `확인` 입니다`` | `これはテストです。그리고 확인 입니다` |
| emoji is not CJK | ``🎉 `完成` 🎉`` | `🎉 完成 🎉` |
| full-width colon | `**结论** ：先合并` | `结论：先合并` |

**Where I departed from the brief's wording** (see "Where the brief was wrong").
Read literally — "drop a space between a CJK character and the former code span" — the rule
would also drop the space before a *Latin* span. I built and measured that first. On the
vectors' real summaries it gives:

> 根因是num_workers_per_rank设得太大：每个 worker 都在/dev/shm里留一份data/rank_*.pt的副本

The backticked Latin terms lose their spaces while the unmarked Latin words in the same
sentence (`每个 worker 都在`) keep theirs. It also changed five existing vector
expectations (`把 /dev/shm 写满` → `把/dev/shm写满`). I chose "only where CJK would meet CJK
(or CJK punctuation)" instead. It fixes the owner's example (`磁盘空间`) and keeps every
existing expectation unchanged. The literal rule is a one-line change in `tighten` (and its
Swift twin) if the owner prefers it; it is open question 1.

## 2. Opened summary as markdown

- **Desktop**: the opened card draws `crate::markdown::render::render_tree` over
  `parse_full(summary)` with a copy of the theme. The copy sets markdown metrics at the
  card's size: body 12.5/18, code 11.5/16, block gap 6; headings scale from the body. The
  parse is cached per card (`TopicUi::summary_trees`). A link opens through the transcript's
  own link handler and calls `stop_propagation`, so it does **not** fold the card. Any other
  click on the card still folds it. `TopicCard::summary_text` and `topic_plain_text` are no
  longer used by the card (the rule and its vectors stay).
- **iOS**: the opened card uses `MemoryMarkdown(text:cacheKey:)`, which is the transcript's
  `MarkdownBlockView` blocks with a parse cache. The resting card is unchanged
  (`TopicAbstractText`). `TopicCardModel.plainSummary` is removed.

## 4. No reserve; the title fades under the actions (desktop)

- The header row no longer has `pr(actions_reserve)`. The title is `flex_1` to the row's end,
  hovered or not, so long titles show whole (or truncate at the row's end) at rest.
- The actions stay the absolute overlay from option B.
- The header is wrapped in `kit::edge_fade::edge_faded(32 px)` with
  `.fade_right(actions shown)` and `.right_inset(title_fade_inset(fallback))`. The title is
  fully transparent from where the actions begin (Open: 40 px in from the text edge; Open +
  Summarize again: 154 px) and ramps down over the 32 px before that.
- This is a real alpha mask (gpui's `EdgeFade`), not a painted gradient. It shows the card's
  own background through, in both themes and over glass. It is paint only: layout is the same
  hovered or not.
- gpui applies one fade scope (the innermost), so I added `EdgeFaded::within_enclosing()` and
  `edge_fade::composed`. The title keeps the transcript's own top/bottom scroll fade while it
  fades on the right. `composed` has a unit test. Existing `edge_faded` users are unchanged
  (both new options are opt-in).
- Actions still show while the row is hovered or the card is opened, as before. Keyboard
  *focus* on a resting card does not show them (unchanged; open question 3).
- iOS: no hover actions, nothing changed for this item.

## Tests

| gate | result |
|---|---|
| `cargo test --no-fail-fast -p cypher-proto` | **188 passed, 0 failed**, every target (lib 149). `topics_vectors` reads the 17 new `plainText` cases; `summaryAbstract` / `restingCard` expectations unchanged |
| `cargo test -p cypher-ui` | **1365 passed, 0 failed, 1 ignored** (the pre-existing ignore). New: `an_opened_summary_is_markdown_and_its_links_are_their_own` (markdown parsed into 3 blocks and drawn taller than the abstract; a click on the link calls the link handler and the card stays open; a click on the header folds it), `kit::edge_fade::tests::a_side_fade_keeps_the_scroll_fade_around_it`. Changed: `hovering_a_card_moves_nothing` (below), `quiet_card_vectors` (`plainText` through the resting card's abstract) |
| hover test, mutation check | made the title's width depend on hover (`.when(hovered, mr(40))`) → `hovering_a_card_moves_nothing` **failed**: "1 action(s): nothing moved", title 626 px → 586 px. Reverted (`grep MUTATION` = 0) |
| `cargo clippy --locked -p cypher-ui -p cypher-proto --all-targets -- -D warnings` | clean |
| `cargo fmt --check -p cypher-ui -p cypher-proto` | clean |
| Swift twin vs vectors, macOS `swiftc` harness (`plainText`, `summaryAbstract`, `restingCard`) | **97/97** |
| iOS `CypherTests`, one full run, own simulator (iPhone 17 Pro, iOS 27.2) | **893 executed, 0 failures**. Topic suites all passed: `TopicsVectorTests` 9 (incl. `testPlainText`, `testRestingCard`), `TopicCardAbstractTests` 6, `TopicCardSnapshotTests` 1 (rendered, env set) |
| `swift-format lint --strict` on the 3 touched Swift files | clean, with the installed Xcode 27.2: the pinned 27.1 in `.xcode-version` is not installed on this Mac |

`hovering_a_card_moves_nothing` now asserts:

- header, title and abstract bounds are identical hovered vs not, with 1 and 2 actions;
- the title's right edge equals the header's (no reserve);
- the actions overlap the title's end;
- the actions start exactly where the fade puts the title out (`header.right − title_fade_inset`, within 0.5 px).

Not run: workspace-wide clippy, and the `-p cypher --features cypher/dev-capture` clippy
variant. Those crates are untouched, but the dev app *was* built with
`development,dev-capture` without warnings.

## Seen on screen vs only tested

**Seen**, on dev instance `topic-card-b2` (started under launchd, seeded through
`Mutate seedBotRecord`). Three topics: a long CJK title with a markdown summary (headings,
ordered list with bold, code spans, a link, a bash fence) and 5 decisions; a long English
title with a fallback summary (two actions); and the owner's `磁盘空间` example.

- Light, wide (1340): ![](topic-card-b2/light-rest.png)
  - hover with two actions: ![](topic-card-b2/light-hover-two.png)
  - hover with one action: ![](topic-card-b2/light-hover-one.png)
  - opened: ![](topic-card-b2/light-open.png)
- Dark, wide: ![](topic-card-b2/dark-hover-two.png) ![](topic-card-b2/dark-open.png)
- Dark, narrow (760): ![](topic-card-b2/dark-narrow-rest.png)
  ![](topic-card-b2/dark-narrow-hover-two.png)
- **Nothing moves**: the rest and hover captures were compared byte for byte. The left 1000
  px of the transcript and both cards' full-width abstract and count-line bands are identical
  at rest, hovered with one action, and hovered with two, in light and in dark.
- **The fade**: the title runs to the row's end at rest. Hovered, it fades into the actions
  ("…instead of be|in" wide, "…are genera|te" narrow), and nothing of it shows under "Open".
  It reads as a fade from the card's background in both themes: the glyphs go transparent;
  no colour is painted over them.
  - Honestly: gpui fades text **per glyph** (one alpha per glyph), so the ramp steps over
    about three glyphs rather than sliding smoothly through a letter. At 13 px it reads as a
    fade but is visibly stepped up close.
- **Resting abstracts**: card 3 reads `讨论了磁盘空间和 target/ 目录的清理节奏…`. Code
  paths read plain (`/dev/shm 写满`), as before.
- **Opened card**: headings, a numbered list with bold lead-ins, inline code with its wash, an
  underlined link and a `bash` fence, in both themes. The decisions and the detail line
  follow, as before.
- **iOS**, from the unit test's PNGs only (the real `TopicCardView` at 393 pt), not from the
  running app: ![](topic-card-b2/ios-light-open.png) ![](topic-card-b2/ios-dark-rest.png)

What I noticed and did **not** change:

- **Opened summary ink (desktop)**: I set the copied theme's `text` to `text_muted`, but the
  renderer's paragraph runs come out near full ink (the chat style's own colours). So the
  opened summary is darker than the muted abstract was. Its ordered-list numbers are tinted
  (the transcript renderer's list-marker colour), which is not the neutral-ink rule for
  cards. Both are the shared renderer's defaults; open question 2.
- **iOS size**: the opened markdown uses the transcript's 14 pt body (the brief said to use
  the existing view as it is), so it is a step larger than the card's 13 pt abstract and
  decisions. `--shm-size=64g` wraps after `--` inside its code span.
- **Desktop, narrow, possibly pre-existing**: on the English fallback card, the abstract's
  second line is clipped at the card's edge mid-word ("…and groups e") **without** an
  ellipsis. The resting-abstract code path is unchanged by this branch, and option B's report
  already lists a gpui ellipsis gap. I did not build the base binary to confirm it is
  pre-existing.

**Only tested, not seen:**

- a link click in the opened card (the unit test drives it; I didn't click one on screen);
- the scroll-fade composition (unit test of `composed` only);
- light theme at narrow width;
- iOS in the running simulator app.

## Where the brief was wrong or incomplete

- **Missing design doc**: a `workspace-topics.md` under `docs/design/` does not exist. The topic design
  is `docs/design/workspace-segments.md` (and `-clients.md`), which option B's report also
  names. I updated those.
- **Item 3's wording**: read literally it also strips the space beside a *Latin* code span.
  Measured on the real summaries, that makes spacing inconsistent within one sentence (see
  §3), so I did not implement it literally. The brief's "CJK on one side only" edge case is
  exactly this.
- **Item 4's "gradient mask from the card background"**: a painted gradient needs the card's
  composited colour. The card is a translucent `ink(0.02)` wash over the chat background,
  which is user-customisable and can be glass. The repo already has a real per-glyph alpha
  mask (`kit::edge_fade`, built for exactly that reason), so I used it. It looks the same,
  works on any background, and moves nothing.
- **"on hover/focus"**: the actions show on hover and on an opened card, as before. Keyboard
  focus on a resting card does not show them; nothing in the brief's verify list covered
  focus, so I left it.
- **Pinned Xcode**: CI's swift-format pins Xcode 27.1 (`.xcode-version`), which is not
  installed here. Lint and the iOS run used Xcode 27.2.

## Open questions for the owner

1. **Tightening scope.** Shipped: drop the space only where CJK meets CJK or CJK punctuation
   (`讨论了磁盘空间和 target/`). The literal alternative also drops it beside Latin spans
   (`讨论了磁盘空间和target/`, `把/dev/shm写满`). Keep the shipped rule?
2. **Opened summary tone (desktop).** It renders in the chat's own ink, with tinted list
   numbers. Should the card's markdown be muted and neutral? That needs a small renderer
   option (a tone that reaches the paragraph runs and the list markers), not a card-only
   hack.
3. **Focus.** Should keyboard focus on a resting card also show the actions, with the same
   fade?
4. **iOS size.** Should the opened summary use the transcript's 14 pt, as now, or a scaled
   13 pt? That needs `MarkdownBlockView` to take a scale; today `MD` metrics are constants.

## Leftovers

- Dev instance `topic-card-b2`: stopped (`stop all`: UI and engine exited). Launchd job
  `dev.cypher.topic-card-b2`: booted out. Simulator `2E4ED935-7CD4-4DBA-856B-EE05EB66B92F`
  (created for this): deleted.
- Left on disk:
  - the instance's data dirs (`~/.cypher-development/local-engine-topic-card-b2`,
    `local-ui-topic-card-b2`, the UI set to dark), with its raw captures under
    `local-ui-topic-card-b2/capture/`;
  - in this worktree's `target/` (not committed): `target/tcb2/` (seed script
    `seed_topics.py`, the `locked.sh` lock wrapper, the Swift vector harness, crops, logs, iOS
    PNGs), `target/topic-card-b2/` (plist, launchd logs) and `target/ios-unit-tests/`
    (derived data).
- The machine-wide heavy lock: my longest wait was 19 min (18:51:51 → 19:10:52, before the
  iOS run, which then took 6 min). It was never held by others for 50 minutes.

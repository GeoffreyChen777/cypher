# Workspace chat in topics: the clients (step 3 notes)

Step 3 of the plan "Workspace chat in segments" (2026-11-28, branch
`cypher/runtime-refactor-segments`): the desktop (`crates/ui`) and iOS (`apps/ios`) half
of [workspace-segments.md](workspace-segments.md) §8, §10, §12 and §14, built against
the interface commit `74278142`. The engine behind the RPC stubs is step 2's; every client
path here was tested against fixtures and fakes (§14.2), none against a live engine.

Commits: `37f89023` desktop (`crates/ui`), `58875487` iOS (`apps/ios`), and these notes.

## 1. What is built

### Desktop

| Piece | Where | What it does |
|---|---|---|
| Timeline | `crates/ui/src/transcript/topic_card.rs` | A workspace's current topic is led by its earlier topics: one folded card per closed topic (oldest first) and a divider before each topic after the first, exactly `cypher_proto::timeline` without its `Current`. Rows come from `botSegments` alone (no doc loaded). The current topic's opening post (`BotPost::Topic`) draws nothing; its divider stands in |
| Card | same | One date (`topic_card_date`) in secondary ink beside the title (`card_title`, semibold), two lines of the summary's abstract (`topic_summary_abstract`, `line_clamp` under it as the safety net), "Summarizing…" while the pass is queued or running, then — when the topic holds decisions — one faint line counting them (`topic_card_count_line`: "5 decisions · open to read" / "5 项决定 · 展开查看" by `topic_text_is_chinese`; none for 0). The abstract, a decision and the owner's words are plain text (`topic_plain_paragraph`: no `###`, `**` or backticks, and no space left between CJK text and a removed span; docs/development/topic-card-b.md, topic-card-b2.md). A click on the body unfolds it in place: the whole summary as markdown (the transcript's renderer at the card's 12.5 px in its muted tone, `RenderOptions::muted`: secondary ink, faint neutral list markers, no accent or syntax colour; a link in it opens without folding the card; iOS: `MemoryMarkdown` under `MarkdownTone.card`, the card's 13 pt; docs/development/topic-card-b3.md), every decision (`topic_card_decisions`) with its verbatim words behind a left rule, and `topic_card_detail` (size · times · decisions) last. **Open** — and "Summarize again" on a fallback summary — show while the row is hovered, the card or one of them has keyboard focus (focus-visible; Tab / Shift-Tab walk the chat history's tab stops, and Shift-Tab onto a card from outside it goes on to its last action), or the card is unfolded, as an overlay at the card's top-right; the title always spans the whole row and, while they show, fades out under them (`kit::edge_fade`, paint only), so a hover moves nothing (iOS: the icon buttons are always there) |
| Divider | same | Hairline, "New topic · Thu 27 Nov, 08:00", the reason ("after 7 h quiet", "the last one grew long", "you started it"), and the folded "What I was handed" — all on one row — fetched once through `GetTopicDigest` (targeted at the host) |
| Earlier topic | `crates/ui/src/shell/bots/topics.rs` | A card's **Open** shows `PanelItem::Topic` in the detail panel: the topic's span and message count over its read-only transcript, through the panel's session context (`WatchDocMessages` on open, dropped with the panel). A legacy range shows only its entries (`Transcript::set_entry_range`). Plan, post and routine cards in it open their pages |
| Rollover | `crates/ui/src/shell/bots.rs` `sync_board` + `topics.rs` | When `Bot.chatId` moves within one workspace, the board follows it and hands the old slot's draft, staged files and terminal to the new topic; an owner who was scrolled back in the old topic finds it opened in the panel |
| New topic | `topics.rs`, header in `crates/ui/src/shell/bots/column.rs` | The header's New topic (icon `restart`) sends `/topic` beside the draft (`Composer::send_aside`, the shortcut path: the draft stays). `/topic` in the `/` menu is greyed outside a workspace's own chat by the engine's listing |
| History | `crates/ui/src/shell/bots/history.rs` | Header button and ⇧⌘F open the History panel: a field, `SearchWorkspaceHistory` after 300 ms of rest (Enter at once), hits grouped by topic in best-hit order, matched words in bold neutral ink (UTF-16 match offsets converted to byte ranges). A hit in the current topic scrolls the chat to the entry; one in an earlier topic opens its panel and lands there once the doc arrives, with the transcript's find highlight on the words (`Transcript::reveal_entry`). Host unreachable: "Search needs <host> online" and a local filter over titles and summaries |
| Decisions | `crates/ui/src/shell/bots/decisions.rs` | Header button opens `PanelItem::Decisions(None)`; a card's "N decisions" opens it for that topic. Active decisions newest first with date, the owner's words, Open message, Edit (inline field, 1–300 characters, Mutate `editBotDecision`) and Undo (`undoBotDecision`); replaced ones folded under their successor; undone ones folded under "Undone (N)" with Restore |
| Plan cards | `crates/ui/src/transcript/bot_plan.rs` | `find_plan` finds a plan by call id wherever it lives now, else by title in the chat, else in the workspace; `plans_key` folds the workspace's plans in, so a closed topic's card follows a plan that moved on |
| Decision chip | `crates/ui/src/transcript/chips.rs`, `render.rs` | `record_decision` reads "Decision recorded · <decision>", `list_decisions` "Decisions · <query or all>", both with the flag glyph |
| Settings | `crates/ui/src/shell/bots/dialog.rs` | "New topic after" (2 h, 6 h, 12 h, 24 h, Never) under Conversation, editing only; saved in `updateBot` as `topics` |
| Start screen | `crates/ui/src/shell/bots/chat.rs` | A new topic of a workspace with history never shows the new-workspace start screen |

### iOS

| Piece | Where | What it does |
|---|---|---|
| Models and rules | `apps/ios/Cypher/Bots/BotTopics.swift` | `BotSegment`, `TopicDecision` (the Rust `BotDecision`; the Swift name is taken by the plan cards' decision buttons), `TopicSettings`, the timeline, card titles, active decisions, cards and dividers, search hits (UTF-16 spans, bold runs), jump targets, hit groups, the offline filter, the Decisions page model |
| Wire | `BotModels.swift`, `BotRecords.swift`, `BotRecordSet.swift`, `apps/ios/Cypher/Sync/WorkspaceStore.swift` | `BotThread.segment`, `BotPost.topic`, `Bot.topics`, `BotRecords.segments/decisions` projected from the two new kinds |
| Timeline | `apps/ios/Cypher/Bots/Chat/TopicTimeline.swift`, `TranscriptView.swift` | The lead above the current topic (only once the window reached the doc's top), native disclosure for the digest, a card's menu for "Summarize Again" |
| Earlier topic | `TopicTimeline.swift` `TopicConversationPage`, `apps/ios/Cypher/Sync/TopicDocCache.swift` | A board page (sheet on the phone, inspector on iPad): the topic's doc pulled once over HTTPS (`ChatRoomClient.pullSync`, no socket, never one of the live chats), cached under `CypherDocs/topics/` with its own 64 MB LRU; a complete copy is read with no network. Fed to an offline `SessionStore`, a legacy range filtered to its entries |
| History | `apps/ios/Cypher/Bots/Chat/HistorySearchView.swift` | The toolbar's magnifier (⇧⌘F with a keyboard) opens a `.searchable` list; hits grouped by topic; a tap dismisses and lands: the current topic scrolls to the entry (`transcriptRevealEntry`), an earlier one opens its page at it |
| Decisions | `apps/ios/Cypher/Bots/Board/DecisionsPage.swift` | Board page `.decisions(segmentId:)` from the workspace menu and a card's "N decisions": swipe Undo, context menu Open Message / Edit / Undo, folded replaced ones, folded "Undone" with Restore. Writes are registry `update`s of `edit` / `undo` (`WorkspaceStore+Bots.swift`) |
| New topic | `apps/ios/Cypher/Session/SessionView.swift` | Workspace menu → New Topic sends `/topic` as a request (draft stays) |
| Rollover | `apps/ios/Cypher/Bots/Chat/BotView.swift`, `ComposerView.swift` | The screen re-ids on `Bot.chatId` as before; the composer's draft is handed to the new topic's composer (`TopicDraftCarry`) |
| Settings | `apps/ios/Cypher/Bots/Settings/BotSettingsSheet.swift` | "New topic after" picker under Conversation, written as an `update` of `bots/<id>.topics` when changed |
| Chips, plans, banner | `BotToolChips.swift`, `BotChatNavigation.swift`, `WorkspaceChatText.swift` | Decision chips as on the desktop; `plan(forCall:chatId:botId:title:)` falls back to the workspace; a closed topic opened on its own says "Earlier topic · <title>" and opens its page |

## 2. Where this differs from the design

- **Show conversation opens the panel, not in place (§8.2).** The design unfolds a closed
  topic inside the timeline. On the desktop every row of a doc is keyed by its own chat
  (attachments, tool-output blobs, plan and memory cards, comments, forks), and the live
  transcript's virtual list is bound to the current topic; splicing a second doc's rows
  into it would point those at the wrong chat. The detail panel is where the Botboard puts
  details and already shows hidden threads read-only, so the card opens the topic there.
  iOS does the same on a board page. The cards themselves are in the timeline as designed.
- **"Kept expanded if the owner is reading it."** Desktop: if the old topic's transcript
  was not pinned to the bottom at the rollover, it opens in the panel. iOS: not done (the
  screen re-ids; the owner lands on the new topic with the old one as the newest card).
- **Header.** The desktop board header has no ⋯ menu, so New topic, History and
  Decisions are icon buttons beside Activity. iOS: a magnifier in the toolbar (the title's
  inset grew from 230 to 274 points) and New Topic / Decisions in the workspace menu.
- **Find highlight on iOS.** The phone's transcript has no find; a hit lands on its entry
  without highlighting the words.
- **Decision chips are mapped in the clients**, because the proto's bot tool table
  (`crates/proto/src/view/tool_chips.rs`) doesn't name the two tools (§4).

## 3. Tests

Desktop (`cargo test -p cypher-ui`):

- `transcript::topic_card::tests::topics_vectors` — rows, threads, posts (draw no row),
  timeline and the lead drawn from it, decisionsOrder; plus card, span, divider-reason and
  range unit tests.
- `shell::bots::history::tests` — `search_hit_vectors`, `match_spans_count_utf16_units`
  (the CJK case), grouping, jump targets, offline filter.
- `shell::bots::decisions::tests` — the page's lists, the Mutate params and their limits.
- `shell::tests::the_board_follows_a_rollover_with_the_draft`,
  `an_earlier_topic_opens_read_only_in_the_panel` (loaded only on open, a legacy range shows
  only its entries, let go when the panel moves on),
  `a_history_hit_opens_its_topic_at_the_entry` (lands unpinned with the words highlighted),
  `the_decisions_page_edits_undoes_and_restores` (clicks on the rendered page),
  `new_topic_sends_the_topic_command`.
- `transcript::bot_plan::tests::a_closed_topics_plan_card_finds_its_moved_plan`,
  `composer::slash_menu::tests::topic_is_greyed_outside_a_workspace_chat`.

iOS (`apps/ios/CypherTests/Bots/`): `TopicsVectorTests` (the same vector sections),
`TopicTimelineTests` (lead order, dividers, card states, ranges, the cache's LRU, the draft
carry, moved plans, decision chips), `HistorySearchTests` (lenient reply, grouping, UTF-16
spans, jump targets incl. a legacy range, offline filter), `DecisionsPageTests` (lists;
`edit`/`undo`/`topics` written as registry updates with their own clocks),
`BotModelTests.testTopicsShapesRead`, `CommandsTableTests.testTopicIsGreyedOutsideAWorkspaceChat`.

Counts: `cargo test -p cypher-ui` 1308 passed, 1 ignored (the existing one); CypherTests on
the iPhone 18 Pro Max simulator (`8271FE85-F86A-407F-901E-66CCECAD3BE6`) 794 passed, 0
failed, 0 skipped; `swift-format lint --strict` clean over the whole app; `rustfmt --check` clean
on every file changed; `cargo clippy --workspace --all-targets -- -D warnings` clean over the
worktree as it stood at the end (with step 2's uncommitted engine files in it).

Not covered by a test: the HTTPS pull itself (`TopicDocLoader` against a room), the
SwiftUI views' layout, and the desktop History panel's live search (its RPC is step 2's).

## 4. Interface needs for step 2

1. **Decision tools in the proto's tool table.** `bot_tool_kind` / `bot_chip_content` and
   `protocol/vectors/tool-kinds-v1.json` don't know `record_decision` and
   `list_decisions`; both clients map them locally ("Decision recorded · <decision>",
   "Decisions · <query>", flag glyph). Once the proto names them, the client mappings in
   `crates/ui/src/transcript/chips.rs` and `apps/ios/Cypher/Bots/Chat/BotToolChips.swift`
   can go.
2. **Card and divider wording is not in the vector.** The span ("27 Nov 08:40–22:05"),
   the divider label and the reasons are written twice (`topic_card.rs`, `BotTopics.swift`)
   and unit-tested on each side. A `labels` section in `workspace-topics-v1.json` would
   pin them for both.
3. **What the clients rely on:** a topic post's `segmentId` equals the new chat's id (it
   names the current divider while its row is on its way); a closed topic's marker is
   `thread: segment`; a legacy range's search hits carry an `entryId` inside the range;
   `GetTopicDigest` answers `{text: null}` (not an error) for a topic without a digest;
   `Mutate retryBotTopicSummary` is still a stub.

## 5. Not checked

Nothing here was looked at on screen: the cards, dividers and panels on the desktop and
the timeline, search screen and Decisions page on iOS are untested visually. Visual checks
are the owner's on a dev instance seeded through the engine's migration (§14.2), which
needs step 2's engine.

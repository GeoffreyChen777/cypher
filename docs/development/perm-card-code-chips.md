# Permission card: code segments as rounded, padded chips

Owner's request (2026-12-13): "权限窗口里面的代码块，改成圆角，左右留一点 padding". The
permission card's code segments (and marked spans) were washed with a square
run background flush with the glyphs. They now get the transcript's inline-code
box: rounded corners, padding past the glyphs, one box per wrapped line.
Branch `cypher/perm-card-code-chips`, commit only.

## What changed

### Desktop — one painter shared with the transcript

- `crates/ui/src/markdown/render.rs`
  - New `CodeWashes` (ranges, color, code font, code `scale`) with `paint()`:
    for each range, one quad per visual line from `range_rects` (`INLINE_CODE_PAD_X`
    past the glyphs), narrowed to the code band (`code_box_band`), corners
    `CODE_BOX_RADIUS`. The transcript's own underlay (`flat_text_element`) now
    calls it instead of its inline loop, so the two can't drift.
  - `code_band_at` takes the code's size as a share of the line's text size
    (`CODE_SCALE` in prose; 1.0 on the card, whose code keeps the text's size).
  - `INLINE_CODE_MARGIN` (U+2009) is `pub(crate)`.
  - New `code_washed_element(text, layout, element, washes, select, copy, theme)`:
    the washes under any text element; with a selection scope it also registers
    the element for selection and its copy substitutions
    (`selection::set_copy_sources`), exactly as the transcript does.
- `crates/ui/src/composer/permission_draw.rs`
  - `runs()` now returns `CardText` (text, runs, washed ranges, mark ranges, copy
    substitutions). No run has a `background_color`. A washed span (code outside
    a monospace base, or a mark) that meets unwashed text gets the transcript's
    thin-space margin at that boundary; each margin copies as nothing. Adjacent
    washed spans share one box. Mark tooltip ranges follow the margins.
  - `segments_element` draws through `code_washed_element`, so the title, field
    rows, why/relation paragraphs, the details block and the fold row all get the
    same boxes; the bold title and `InteractiveText` tooltips are unchanged.
  - Inside a monospace base (`mono_base`, the details block) code segments stay
    unwashed as before; marks keep their wash, now rounded.
  - Both surfaces use these functions (composer card via `question_card.rs`,
    Needs you card via `shell/bots/needs.rs`); no per-surface code changed.

### iOS — the transcript's `InlineCodeBox`, in the card's SwiftUI text

- `apps/ios/Cypher/Transcript/InlineCode.swift`
  - `InlineCodeBox.boxes` split into two pure helpers used by both renderers:
    `lineBox` (box on one line: `heightEm` of the code size, centered on its cap
    height, inside the line) and `padded(_:within:)` (`padX` on the left of every
    line, on the right of all but the last line, whose last character's kern
    holds it). The transcript's TextKit path is unchanged in behaviour.
  - New `InlineCodeText` (builds the SwiftUI `Text`; `withRoom` gives code the
    same kern room as `InlineCodeBox.addRoom`) and `InlineCodeRenderer`
    (a `TextRenderer` that paints the boxes from `lineBox`/`padded` under the
    glyphs; `displayPadding` lets a box reach `padX` past the text's edge, so
    code that starts a row keeps its left padding).
- `apps/ios/Cypher/Composer/PermissionCard.swift`: `PermissionCardModel.pieces`
  maps spans to pieces (code and marks washed; inside the monospace details only
  marks); `PermissionCardSections` draws every text through it. Marks no longer
  use a square `backgroundColor`. iOS code segments had **no** wash before; they
  now get the same chip as on the desktop.

Why SwiftUI on iOS and not the transcript's `UITextView`: the card's rows align
label and value on `.firstTextBaseline` and use Dynamic Type `Font`s; a UIKit
view has neither, so the card keeps SwiftUI `Text` and shares the box geometry
and the room rule instead of the view.

## Tests

- Desktop (`permission_draw.rs`): `code_is_a_rounded_padded_box_like_the_transcripts`
  (title "Read credentials file `.env`" and Target row "`.env` · in project",
  light and dark: margins present, washed range is exactly the code, no run has
  a background, title runs stay semibold, a full copy equals the text without
  thin spaces, mark ranges follow margins) and `inside_a_monospace_base_only_marks_wash`.
- iOS (`CypherTests/Composer/PermissionCardCodeChipTests.swift`): room/kern
  rule, no `backgroundColor`, text unchanged; monospace base; shared box
  geometry (`lineBox`/`padded`, two-line run); a rendered check
  (`ImageRenderer`: the painted box starts `padX` before the text and its
  corner pixels are unpainted). `PermissionCardCodeChipSnapshots` writes light/dark
  PNGs of three vector cards when `TEST_RUNNER_CYPHER_SNAPSHOT_DIR` is set.

## Gate results

All run on this branch on 2026-12-14 (UTC), base `3aef8c68`:

| Gate | Result |
|---|---|
| `cargo test -p cypher-ui --no-fail-fast` | 1401 passed, 0 failed, 1 ignored (lib); doc tests 0 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean |
| `cargo clippy --locked -p cypher-ui -p cypher --features cypher/dev-capture -- -D warnings` | clean |
| `cargo fmt --all --check` | clean |
| `swift-format lint --strict --recursive` (Cypher, CypherTests, CypherUITests; Xcode 27.2) | clean |
| iOS unit tests (`scripts/ci/ios-unit-tests.sh`, own simulator, iOS 27.2) | 956 run, 7 skipped, 2 tests failed (5 failure records), neither touched here — see below |
| the 2 failing iOS tests re-run alone | 8/8 passed (`NotificationTests.testInvalidatedAuthConfigCannotRefreshOrClearANewAccount`, all of `SessionWindowTests`) |
| this task's iOS tests (`PermissionCardCodeChipTests`, 4) | passed in the full run and again in the snapshot run |
| `python3 scripts/tests/check-doc-links.py` | documentation links verified |

The two failures in the full iOS run: a Keychain fixture returning `-25299`
(duplicate item) on a fresh simulator, and `SessionWindowTests` timing out
while another plan's build loaded the machine (the known load-only case).
Both passed when re-run alone; they test sync and notifications, nothing
this change touches. Not run: the headless clippy/test stage (`scripts/check.sh`
`lint`/`rust-test`): its crate set has no crate this change touches
(`cypher-ui` isn't in it).

Xcode: the Mac mini has 27.2 only; `.xcode-version` pins 27.1.

## Seen on screen vs tested

**Seen** (screenshots from a private dev instance, `perm-chips`, under launchd
with `ProcessType Interactive`, mock harness, `[mock:permission-card:vectors]`;
zoomed crops to check corners and padding):

- Desktop composer card, light and dark: "将凭据文件 `.env` 发送至 httpbin.org"
  (title, Target and Effect rows), "Read credentials file `secret.env`",
  "Run … `npm install` in landing/", a long folder name and a branch name in
  titles. Rounded corners, padding left and right, glyphs still aligned with
  the value column (the box overhangs it by 4 px, as inline code does in the
  transcript). Details open: marks (`.env`, `httpbin.org`) in the command
  block get rounded boxes; a code segment that wraps in the "持续授权" row
  gets one box per line.
- Desktop Needs you card (a workspace plan session asking), light and dark,
  details open: the same chips in the rows and marks. Its head shows the
  title as plain text, as before (that title is the card's own head).
- iOS, own simulator (iPhone 17 Pro, iOS 27.2): composer card
  (`-demo -route chat:chat-permissions-card`: "Run `ssh` outside the
  sandbox", Target `web`) and Needs you card (`-demo -demo-needs …`: Target
  `registry.npmjs.org`), light and dark; plus test snapshots of three vector
  cards in light and dark, including a title that wraps over three lines
  (one box per line).

**Tested only, not seen:**

- Copy without thin spaces: unit test over the card's copy substitutions
  (the same `selection::substitute` the transcript's copy uses). A live
  drag-select in the card through the dev-capture driver selected nothing
  (nothing copied), so the live copy path is not confirmed on screen.
- Mark tooltips: unchanged code path, ranges tested; not hovered on screen.
- Dynamic Type sizes on iOS: not looked at.

## Not done / open

- Code at the start of a row's value overhangs the value column by the
  padding (4 px desktop, 4 pt iOS), as transcript inline code at a
  paragraph's start does on the desktop. The glyphs stay aligned. If the
  owner wants the box itself aligned, that is an indent of the text, a
  separate decision.
- On iOS the transcript's own text view still clamps its boxes at the view's
  left edge (no left padding for code that starts a line); the card does
  not. Changing the transcript was out of scope.
- Screenshots (not committed): `target/perm-chips/shots/` (desktop: `s12-card.png`,
  `s13-dark.png`, `s15-dark-details.png`, `s16-dark-scrolled.png`, `v12.png`,
  `v14.png`, `v14-dark.png`, `n03.png`, `n04-light-details.png`,
  `n05-dark-details.png`, zooms `zoom-*.png`, `z-*.png`) and
  `target/perm-chips/ios-shots/` (`sim-composer-{light,dark}.png`,
  `sim-needs-{light,dark}.png`, `perm-chips-{env,delete,push}-{light,dark}.png`).

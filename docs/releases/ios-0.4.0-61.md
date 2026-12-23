# Cypher for iOS 0.4.0 (61) — smooth Duo & iPad panel motion and Frame-0 transcript scroll stability

## iPhone Duo & iPad

- **Smooth left-sidebar and canvas slide animations.** Replaced
  non-interpolating `.offset(x:)` inside closure animations with custom
  `GeometryEffect` transforms (`HorizontalSlideEffect` for the left sidebar and
  `CanvasCenterGlideEffect` for the center canvas, using an identity transform
  at rest) and switched panel springs to critically damped
  `.smooth(duration: 0.26, extraBounce: 0)`, restoring fluid ~60 fps lockstep
  slide motion without reintroducing per-frame width reflows.
- **Eliminate Duo trailing safe-area reflow bounce and clipping glitches.**
  Kept the center canvas stationary inside a `1pt` trailing clearance from
  iPhone Duo's right Vertical Bar when the Right Detail Panel is closed so
  `UINavigationController` no longer triggers a transient `-84pt` safe-area
  collapse at animation settle. Clipped the center canvas and Right Detail
  Panel horizontally before Duo's right rail, and placed `.clipped()` inside
  `.ignoresSafeArea(edges: .bottom)` so the Right Detail Panel preserves its
  full bottom rounded border matching the left sidebar.
- **Frame-0 transcript scroll stability across sidebar toggles.** Folded the
  44pt bottom pad uniformly into the last `ForEach` row and reset
  `ScrollPosition` before targeting `lastId` on pinned width reflows so pinned
  chats stay flush at the bottom from frame 0 without dropping or bouncing.
  Gated pin re-engagement on actual user scroll (`waitingAfterUserScroll`)
  outside width reflows, cleared stale bottom-pad coordinates on disappear, and
  anchored unpinned readers on their topmost visible row in strict document
  order.

iOS-only build for TestFlight, from main at PR #138. Desktop stays at 0.4.18
and Pi Runtime at 1.10.0.5 (minimum desktop version remains 0.4.13).

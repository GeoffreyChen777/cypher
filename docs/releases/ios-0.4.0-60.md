# Cypher for iOS 0.4.0 (60) — smoother Duo & iPad panels and lower idle CPU

## iPhone Duo & iPad

- **Eliminate panel open/close reflow stutter.** Opening and closing the left
  sidebar or Right Detail Panel on Duo and iPad now snaps the center canvas
  width once and slides panels purely via GPU transforms, preventing per-frame
  TextKit relayout storms across intermediate widths. The left sidebar stays
  mounted across docked, drawer, and hidden states (keeping scroll and collapse
  state intact), closing panels retain their content while sliding out, closing
  drawers stay cleanly above the fading scrim from frame 0, and tucked sidebars
  clear leading occlusion insets cleanly.
- **Pre-baked Liquid Glass sidebar light field.** Replaced live `MeshGradient`
  and Gaussian blur passes behind the docked left sidebar with a cached 1×
  bitmap tile translated on scroll inside a leaf view, cutting transition and
  scroll GPU cost while keeping seamless same-direction parallax.
- **Narrow observation scope & warm detail navigation.** Split
  `TabletShellController` into granular observable properties and moved panel
  and Duo Vertical Bar observers into leaf views so toggling panels no longer
  re-evaluates the root shell or active session transcript. Switching pages
  inside the same Workspace reuses a warm `NavigationStack`.
- **Lower idle CPU/GPU usage.** Rewrote spinners (`WorkingSpinner`,
  `MiniSpinner`, `CypherPulse`, `RunningArcGlyph`) onto 30 fps `Canvas` drawing
  with offscreen pausing, switched tablet sidebars to `LazyVStack`, gated 1 s
  status and subagent `TimelineView` loops so idle sessions wake zero times,
  expanded half-pixel-quantized text measurement caches, and memoized user
  bubble text, board markdown blocks, and tool-summary icon widths.

iOS-only build for TestFlight, from main at PR #137. Desktop stays at 0.4.18
and Pi Runtime at 1.10.0.5 (minimum desktop version remains 0.4.13).

# Computer Use v1

Status: **M1 implemented** (design contract + `crates/desktop-control` foundation crate); M2a (engine tool bridge, lock, approvals) and M2b (desktop Settings/HUD wiring) follow on top of this contract.

Computer Use v1 lets an agent session running inside the local macOS desktop app inspect windows, read bounded Accessibility trees, take redacted ScreenCaptureKit screenshots, and perform bounded UI actions — with hard self-isolation, a sensitive-app blocklist, per-session per-app approval, a physical `Esc` kill switch, and local-only screenshot handling.

## 1. Eligibility & Platform Contract

Computer Use v1 is strictly **local macOS 14+ active `Cypher.app` only**:

| Surface / Mode | Computer Use v1 | Why |
|---|---|---|
| Local headed macOS `Cypher.app` on macOS 14.0+ (Sonoma or newer) | **Eligible** (when TCC permissions are granted and the user is present at the local desktop) | `SCScreenshotManager`, `AXUIElement`, `CGEvent`, and the AppKit HUD require a live local macOS GUI session. |
| macOS 12.0–13.x (`Cypher.app`) | **Unsupported** (app still launches normally) | `packaging/macos/Info.plist` keeps `LSMinimumSystemVersion = 12.0`. `ScreenCaptureKit` is weak-linked and guarded with `@available(macOS 14.0, *)`; computer-use APIs return `DesktopError::Unsupported`. |
| `cypher headless` (macOS or Linux) | **Never** | No active local desktop viewport or visible HUD; headless daemons must never drive a GUI session. |
| Remote sessions (forwarded over `DeviceRoom` relay / iPhone driving a Mac) | **Never** | The physical `Esc` kill switch and HUD require the owner to sit at the Mac being controlled. |
| Linux / iOS | **Never** (`Unsupported`) | Non-macOS targets compile a zero-dependency stub in `cypher-desktop-control` that returns `DesktopError::Unsupported`. |

### macOS TCC Permissions

Two macOS Privacy & Security permissions are required and queried without prompting via `TccStatus`:

1. **Accessibility** (`AXIsProcessTrusted`) — required for `AXUIElement` inspection/actions, `CGEvent` input synthesis, and the global physical `Esc` `CGEventTap`.
2. **Screen Recording** (`CGPreflightScreenCaptureAccess`) — required for `SCScreenshotManager` screenshots and window titles.

The crate exposes `SystemSettingsPane::{Accessibility, ScreenRecording}` to open the corresponding System Settings URL directly:
- `x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility`
- `x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture`

## 2. The Four Tools

The agent-facing surface in V1 consists of exactly four tools (implemented in the engine tool bridge in M2a over `cypher-desktop-control`):

### 2.1 `desktop_windows`

Lists currently visible on-screen windows (front-to-back Z-order) or focuses a target window.

- **List**: returns `WindowInfo` entries (`windowId`, `pid`, `appName`, `bundleId`, `title`, `bounds` in global logical points, `displayId`, `backingScale`, `isOnScreen`, `isFocused`, `layer`). Always strips the current Cypher process PID and any blocked sensitive app.
- **Focus** (`action: "focus", windowId`): activates the owning app and raises the requested window. Rejects self PID and blocked apps, requires per-session app approval, and is disallowed in `read-only` mode. Invalidates cached AX refs for prior windows.

### 2.2 `desktop_inspect_ui`

Captures a bounded Accessibility (`AXUIElement`) snapshot for a target window.

- **Bounded traversal & pruning**: enforces `max_depth` (default `12`, hard cap `24`), `max_nodes` (default `400`, hard cap `1000`), and text truncation (`256` chars per string field). Prunes empty non-interactive wrapper nodes and collapses redundant single-child anonymous `AXGroup` chains.
- **Secure field redaction**: nodes with role or subrole `AXSecureTextField` never expose `AXValue` (value is always redacted).
- **Compact ephemeral AX refs (`e1..e150`)**: assigns sequential refs `e1` through at most `e150` (`MAX_AX_REFS = 150`) to actionable/addressable elements in tree order.
- **Ref lifecycle & invalidation**: every snapshot bumps a monotonic `generation` in `UiRefTable` and releases all prior native `AXUIElementRef` handles. Any subsequent `desktop_inspect_ui`, window focus change, turn end, or `Esc` abort invalidates earlier refs; referencing an old ref fails cleanly with `DesktopError::StaleRef` (and an unknown ref fails with `DesktopError::UnknownRef`).

### 2.3 `desktop_screenshot`

Captures a display or single window using `ScreenCaptureKit` (`SCScreenshotManager`, macOS 14.0+).

- **Compositor-level redaction**: display captures build an `SCContentFilter` with `initWithDisplay:excludingWindows:` excluding every window belonging to `std::process::id()` (Cypher itself, plus the HUD) and every window belonging to a blocked sensitive app. Window captures reject self PID and blocked apps outright.
- **Resolution cap (`<= 1280px`)**: output images are aspect-preservingly downscaled so `max(width, height) <= 1280` (`MAX_SCREENSHOT_DIMENSION = 1280`).
- **Region zoom (`region`)**: callers may pass an optional `region: Rect` in global logical screen points. The capture intersects `region` with the target display or window bounds and renders that sub-rectangle directly via `SCStreamConfiguration.sourceRect` at native Retina pixel density before applying the `1280px` cap, giving crisp text on dense UIs.
- **Image encoding**: encoded via ImageIO as PNG (default) or JPEG (configurable quality).
- **Coordinate mapping (`ScreenshotCoordinateSpace`)**: every screenshot returns its exact coordinate metadata so image pixel coordinates convert losslessly to and from global logical screen points (see §4).

### 2.4 `desktop_act`

Executes a single action or an ordered batch of up to **8 actions** (`MAX_BATCH_ACTIONS = 8`) combining semantic AX actions and synthesized `CGEvent` input:

- **AX actions**: `ax_press(refId)` (`AXPress`) and `ax_set_value(refId, value)` (`AXSetAttributeValue` on `kAXValueAttribute`).
- **Pointer actions**: `click(x, y, button, clicks)` (`1..=3`), `move_mouse(x, y)`, `drag(fromX, fromY, toX, toY, button, durationMs)`, `scroll(x, y, deltaX, deltaY)`. Every pointer coordinate passes a pre-click top-window `hit_test` before any `CGEvent` is posted.
- **Keyboard actions**:
  - `type_text(text)`: posts tagged `CGEvent` keyboard events via `CGEventKeyboardSetUnicodeString` in UTF-16 chunks of at most 20 code units (never splitting UTF-16 surrogate pairs), supporting full Unicode / CJK / emoji without relying on keyboard layouts.
  - `hotkey(spec)`: parses modifier + key chords (e.g., `cmd+shift+p`, `ctrl+c`, `opt+left`, `return`, `esc`) and posts tagged keyDown/keyUp events with the corresponding `CGEventFlags`.
  - Both verify the frontmost application is neither self PID nor on the sensitive-app blocklist before posting keystrokes.
- **Wait**: `wait(durationMs)` with hard upper bound `<= 5000ms` (`MAX_WAIT_MS = 5_000`), backed by a cancellable condition variable so physical `Esc` cancels immediately.
- **Batch execution**: validates the entire batch (`1..=8` actions) before starting; executes sequentially, stopping immediately on the first error, blocked target, or physical `Esc` abort (`DesktopError::Aborted { completed_actions, .. }`).

## 3. Safety & Isolation Guarantees

### 3.1 Hard PID Self-Block

Every operation enforces `exclude_pid = std::process::id()`:

- `desktop_windows` never lists windows owned by `exclude_pid`.
- `desktop_inspect_ui` and `desktop_windows(focus)` reject windows owned by `exclude_pid` with `DesktopError::SelfBlocked`.
- `desktop_screenshot` excludes all `exclude_pid` windows from display captures and rejects window captures of `exclude_pid`.
- `desktop_act` rejects pointer hit-tests landing on an `exclude_pid` window (excluding the click-through HUD panel itself, which has `ignoresMouseEvents = YES`) and rejects keyboard input when `exclude_pid` is frontmost.

**Why PID instead of bundle ID?** Matching strictly by `std::process::id()` prevents an agent from reading Cypher's own transcript, clicking its own approval dialog, or mutating its own settings, while still allowing a Cypher developer running a *separate* dev `Cypher.app` instance (different PID, same `ai.mvp-lab.cypher` bundle ID) to inspect and test that dev instance.

### 3.2 Default Sensitive-App Blocklist

`DEFAULT_BLOCKED_BUNDLE_IDS` blocks credential managers and OS authentication prompts by default (matched case-insensitively):

| Application | Bundle ID(s) |
|---|---|
| 1Password | `com.1password.1password`, `com.agilebits.onepassword7` |
| Bitwarden | `com.bitwarden.desktop` |
| Apple Passwords | `com.apple.Passwords` |
| Keychain Access | `com.apple.keychainaccess` |
| macOS SecurityAgent | `com.apple.SecurityAgent` |

Blocked applications are excluded from window lists and ScreenCaptureKit display captures, and rejected with `DesktopError::AppBlocked` in focus, AX inspection, window capture, pre-click hit-tests (across all window layers `>= 0`, including elevated `SecurityAgent` auth sheets), and keyboard delivery. `AccessPolicy` also supports appending user-configured extra blocked bundle IDs without allowing removal of the defaults or the PID self-block.

### 3.3 Single-Session Per-Turn Lock

Only one local chat session may control the desktop at a time.

- **Acquisition**: acquired lazily on the first computer-use tool call of a turn, binding the lock to `(session_id, turn_id)`. Another session attempting to use desktop tools while the lock is held receives a deterministic busy error rather than interleaving input.
- **Release triggers** (all mandatory):
  1. Normal turn completion (`Done`).
  2. Unhandled tool or turn error.
  3. User interrupt / stop (`Interrupt`).
  4. Physical `Esc` hard abort.
  5. **60-second idle timeout** with no active computer-use call in the turn.
- Releasing the lock tears down the physical `Esc` monitor, hides the HUD, invalidates AX refs, and deletes the turn's scratch screenshots.

### 3.4 Per-Session Per-App Approval (`InputRequested`) & `read-only` Gating

Computer Use integrates directly with Cypher's existing permission and input surfaces ([Permission control](permission-control.md)):

- **Per-session per-app approval**: before a session may inspect, screenshot (window-targeted), focus, or act on an application (`bundle_id`), the engine checks an in-memory set of approved bundle IDs for that session. If not yet approved, the engine emits `AgentEvent::InputRequested` with a structured `UserInputQuestion` identifying the target application name, bundle ID, and requested capability, and pauses the tool call until the owner responds (`Allow for this session` / `Deny`). Approvals are **session-scoped only** — never persisted across restarts or shared across chats in V1. Display-wide screenshots require an explicit display-capture approval once per session.
- **`read-only` (`SandboxLevel::ReadOnly`) gating**:
  - Mutating desktop actions (`desktop_act`, `desktop_windows` focus) are **denied** while a chat is in `read-only` mode; the model is informed that desktop interaction requires `workspace-write` (`Edit project`) or `danger-full-access` (`Full access`).
  - Read-only observation (`desktop_windows` list, `desktop_inspect_ui`, `desktop_screenshot`) remains available subject to the same PID self-block, sensitive-app blocklist, and per-session per-app approval rules.

### 3.5 Physical `Esc` Hard Abort

While the desktop lock is held, the host starts a global `CGEventTap` (`kCGEventTapOptionListenOnly`, `kCGEventKeyDown`) on a dedicated background `CFRunLoop` thread via `EscMonitorGuard`:

- **Synthetic event discrimination**: every `CGEvent` posted by `cypher-desktop-control` sets `kCGEventSourceUserData = SYNTHETIC_EVENT_TAG` (`0x4359_5048_4552_4355`). The tap checks this field and **ignores** tagged synthetic events so an agent sending `hotkey("escape")` to close a popup in another app never triggers the kill switch.
- **Immediate abort**: any untagged physical `kVK_Escape` (keycode `53`) immediately trips the shared `CancellationToken`, cancels any in-flight action batch or `wait`, invokes the abort callback to interrupt the active turn and release the desktop lock, invalidates AX refs, and hides the HUD.
- **RAII cleanup**: dropping `EscMonitorGuard` disables and invalidates the event tap, stops the `CFRunLoop`, and joins the background thread.

### 3.6 Click-Through HUD (`sharingType = .none`)

While a session holds desktop control, `Cypher.app` displays a compact floating status pill (`NSPanel`) at the top center of the main display:

- `NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel`, `floatingPanel = YES`, `level = NSStatusWindowLevel`, visible across all Spaces and full-screen auxiliaries.
- `sharingType = NSWindowSharingNone` — excluded by the WindowServer from ScreenCaptureKit captures and screen recordings.
- `ignoresMouseEvents = YES` — completely click-through; its window number is tracked so pre-click `hit_test` passes through the pill while still blocking every other `Cypher.app` window.
- **Main-queue safety & headless no-op**: all AppKit panel mutations dispatch onto the main queue; when `NSApp == nil` (headless tests, CLI processes), `show_hud` and `hide_hud` are clean no-ops.

### 3.7 Local-Only Scratch Screenshots (Never in `ChatRoom`)

Desktop screenshots may inadvertently contain private notifications, browser tabs, or ambient screen state. In V1:

- Screenshots are stored solely in an ephemeral local scratch directory (`0700` permissions, outside the profile's synced uploads cache) for the duration of the turn/session and fed directly to the local model turn.
- Screenshots are **never** written into the `ChatRoom` Loro CRDT doc, **never** uploaded to Cloudflare R2, and **never** synced to Edge or iOS clients ([Architecture](../architecture.md)).
- The synced transcript records only compact render-only tool metadata (target window/display, logical bounds, dimensions, timestamp), never raw image bytes.
- Scratch files are deleted when the desktop lock is released and swept on startup if a prior process crashed.

## 4. Coordinate System & Retina / Zoom Math

All logical coordinates across `WindowInfo.bounds`, `UiNode.bounds`, `ScreenshotRequest.region`, `HitTestResult.point`, and `DesktopAction` pointer fields use **global logical screen points** (CoreGraphics display space: origin `(0, 0)` at the top-left of the primary display, `+X` right, `+Y` down).

Given a captured logical rectangle $B = (x_0, y_0, W_L, H_L)$ on a display with backing scale factor $s \ge 1$ (e.g. $s = 2.0$ on Retina) and cap $M = \min(\text{max\_dimension}, 1280)$:

1. **Native pixel size**:
   $$W_N = \max(1, \text{round}(W_L \cdot s)), \quad H_N = \max(1, \text{round}(H_L \cdot s))$$
2. **Downscale factor**:
   $$d = \begin{cases} M / \max(W_N, H_N) & \text{if } \max(W_N, H_N) > M \\ 1.0 & \text{otherwise} \end{cases}$$
3. **Output image size**:
   $$W_I = \text{clamp}(\text{round}(W_N \cdot d), 1, M), \quad H_I = \text{clamp}(\text{round}(H_N \cdot d), 1, M)$$
4. **Lossless bidirectional mapping** between screenshot image pixel coordinates $(p_x, p_y)$ and global logical screen points $(q_x, q_y)$:
   $$q_x = x_0 + \frac{p_x}{W_I} \cdot W_L, \quad q_y = y_0 + \frac{p_y}{H_I} \cdot H_L$$
   $$p_x = \frac{q_x - x_0}{W_L} \cdot W_I, \quad p_y = \frac{q_y - y_0}{H_L} \cdot H_I$$

Mapping directly through $(W_L / W_I, H_L / H_I)$ absorbs integer pixel rounding so round-trips stay exact regardless of Retina scale or zoom crop.

## 5. Crate Architecture & Milestones

`crates/desktop-control` (`cypher-desktop-control`) sits in the **`foundation`** layer (`scripts/ci/check-crate-layers.py` and [Architecture](../architecture.md)) with **zero workspace dependencies**:

- **Public trait & reusable mock**: `DesktopBackend: Send + Sync` plus an always-compiled `MockDesktopBackend` so engine/tool tests in M2a and unit tests in M1 exercise every safety invariant without requiring TCC grants or a live GUI.
- **macOS implementation**: Objective-C ARC bridge (`macos/bridge.m`) compiled via `build.rs` with `-fobjc-arc -mmacosx-version-min=12.0`, weak-linking `ScreenCaptureKit` alongside `AppKit`, `ApplicationServices`, `CoreGraphics`, `CoreFoundation`, `Foundation`, and `ImageIO`.
- **Non-macOS implementation**: zero-dependency stub returning `DesktopError::Unsupported`.

### Milestones

| Milestone | Scope |
|---|---|
| **M1** (this milestone) | V1 design contract (`docs/design/computer-use.md`), `crates/desktop-control` public API, policy/AX/screenshot/hotkey/batch helpers, `MockDesktopBackend`, macOS Obj-C ARC bridge, and unit tests. |
| **M2a** | Engine integration: single-session per-turn lock with 60s idle expiry, per-session per-app `InputRequested` approval flow, `read-only` gating, local scratch screenshot store, and Pi/MCP registration of the 4 tools. |
| **M2b** | Desktop UI integration: Settings → Computer Use permission indicators & System Settings buttons, approval card rendering, and active HUD lifecycle wiring in `cypher-ui`. |

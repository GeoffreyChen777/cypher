# iOS Live Activities & Dynamic Island (Phase 2 Design)

> **Status:** Design & signing checklist (Phase 2).
> **Prerequisite shipped in Phase 1:** Short-background keep-alive (`BackgroundKeepAlive`) and instant post-suspension socket redial (`apps/ios/Cypher/App/BackgroundKeepAlive.swift`, `RoomSocketLifecycle.swift`).
> **Related docs:** [notifications.md](notifications.md), [do-cost.md](do-cost.md), [plan-asks.md](plan-asks.md), [../operations/ios-release.md](../operations/ios-release.md).

---

## 1. Product Scope & UX

Phase 1 keeps iOS WebSockets live across quick app switches (~25–30s) and makes returning after longer suspension reconnect immediately. Phase 2 keeps long-running agent work glanceable **while Cypher is in the background or the screen is locked**, using ActivityKit (Dynamic Island + Lock Screen Live Activity) driven by Edge APNs pushes.

### 1.1 Single aggregated Live Activity

Cypher maintains **at most one active Live Activity per signed-in user/organization** on each iPhone. Multiple concurrent chats, plans, or subagents are aggregated into that single slot rather than spawning competing Live Activities.

**Priority order** (highest wins the headline slot; remaining active work is summarized as a compact count such as `+2 running`):

1. **`Needs you`** — anything waiting on owner action:
   - Session waiting on permission approval or a question (`SessionRow.status == .awaitingInput` or `SessionRow.asking != nil`).
   - Workspace **Needs you** items (`NeedsKind` in `apps/edge/src/notifications/notifications-model.ts`): `plan` (proposed `botWork` awaiting approval), `approval` (pending `botApprovals`), `review` (incoming `botExchanges` awaiting review), `asking` (hidden plan/routine thread or plan-started session asking).
   - If multiple items need the owner, pick the oldest unresolved item and show a compact count (`Needs you · 2 waiting`).
2. **Active Plan / running chat** — highest-signal live execution:
   - Running workspace plan (`botWork` with `state == .running`, showing step progress `done/total` and active step label) takes precedence over a standalone running session; otherwise the most recently updated `working` session (`SessionRow.status == .working`) with its `RunProgress` reading (`percent`, `stepsLeft`, scrubbed short `current` label) when available.
   - If multiple runs are active, show the primary item plus count (`+1 running`).
3. **Recently finished** — terminal linger state:
   - Shown briefly after all runs settle (`completed` or `failed`) with an APNs `dismissal-date` of **60 seconds** (or ended immediately when the user opens Cypher / views the chat).

### 1.2 Interaction contract (display-only)

- **Display-only status.** There are **no** Approve, Deny, Stop, or Answer buttons on the Lock Screen or Expanded Dynamic Island (intentional safeguard against pocket/accidental taps on security-sensitive permission prompts or destructive stops).
- **Tap to deep-link.** Tapping the Dynamic Island or Lock Screen banner opens Cypher directly into the target chat or workspace **Needs you** card via `.widgetURL(...)`, reusing the existing notification navigation pipeline (`NotificationTarget`, `SessionNavigation.openingNotification`, `NotificationBoardRequest` in `apps/ios/Cypher/Notifications/NotificationRouting.swift` and `apps/ios/Cypher/Home/HomeView.swift`).

### 1.3 Visual language & layouts

Layouts follow Cypher's quiet adaptive monochrome palette (`apps/ios/Cypher/Theme/Theme.swift`): neutral ink and surfaces, subtle semantic status dot at most (`Theme.warning` / amber dot for `Needs you`, `Theme.statusWorking` dot for working, `Theme.statusCompleted` / emerald dot for completed, `Theme.danger` dot for failed), **no glowing/breathing borders, no colored card frames, no noisy chrome**.

| Surface | Leading / Left | Trailing / Right | Center / Body |
| --- | --- | --- | --- |
| **Compact (Island)** | Small Cypher glyph + 6pt status dot (`amber` for Needs you, `rose/neutral` for working, `emerald` for done) | **Needs you:** `"Needs you"` (or count `2`)<br>**Working:** percentage (`42%`) or step (`2/5`) or compact elapsed timer (`Text(timerInterval:, countsDown: false)`) | — |
| **Minimal (Island)** | Single compact glyph with status dot (shows count badge when `Needs you > 1`) | — | — |
| **Expanded (Island)** | Cypher mark + scrubbed context label (workspace/project display name) | Status pill (`Needs you` / `Step 2/5` / `42%`) + monospaced live elapsed timer (`Text(startedAt, style: .timer)`) | Single-line headline (e.g., `"Permission requested"`, `"Plan ready to approve"`, or scrubbed progress reading) + thin 3pt monochrome progress bar when a percentage/step ratio exists; quiet footer when additional items exist (`"+1 running · Tap to open"`). |
| **Lock Screen banner** | Same quiet layout as Expanded on neutral translucent system material: header row (Cypher mark, context label, elapsed timer), single-line status headline, thin progress bar (when working with progress/steps), optional secondary count line. | — | Tap anywhere opens the deep-link URL. |

**Zero-push timer ticking:** `ContentState` carries `startedAt: Date` (Unix epoch seconds). SwiftUI renders elapsed time locally with `Text(timerInterval: state.startedAt...Date.distantFuture, countsDown: false)` (paused/frozen once `endedAt != nil` by showing static formatted duration). Elapsed time ticks smoothly at 1 Hz with **zero APNs pushes and zero DO requests**.

---

## 2. End-to-End Architecture (`ActivityKit` + Edge APNs)

### 2.1 Shared Activity attributes & content state

Both the main app (`Cypher`) and the new Widget Extension (`CypherLiveActivity`) share one small Swift file (e.g. `apps/ios/CypherLiveActivity/CypherActivityAttributes.swift`, compiled into both targets via membership or a shared local Swift package):

```swift
import ActivityKit
import Foundation

struct CypherActivityAttributes: ActivityAttributes {
    /// Static per-activity metadata (immutable for the life of the Live Activity).
    /// Contains only opaque scope hash for account verification on tap.
    let scope: String

    struct ContentState: Codable, Hashable {
        enum Phase: String, Codable, Hashable {
            case needsYou
            case working
            case completed
            case failed
        }

        enum NeedsCategory: String, Codable, Hashable {
            case permission
            case question
            case plan
            case approval
            case review
        }

        /// Priority state being surfaced.
        var phase: Phase
        /// Generic category when `phase == .needsYou` (never command/prompt text).
        var needsCategory: NeedsCategory?
        /// Scrubbed display context (workspace name or project display name; nil for E2E/unknown).
        var contextLabel: String?
        /// Short scrubbed status line (e.g., "Running unit tests", "Step 2 of 5"; nil for E2E chats).
        var statusLine: String?
        /// Optional progress 0...100 (from `RunProgress.shownPercent` or `BotWork.progress`).
        var progressPercent: Int?
        /// Optional plan step progress (`BotWork.progress`).
        var stepDone: Int?
        var stepTotal: Int?
        /// Additional concurrent items beyond the headline item.
        var extraNeedsCount: Int
        var extraRunningCount: Int
        /// Run start timestamp (Unix seconds) for local zero-push elapsed timer.
        var startedAt: Date
        /// Set on terminal states (`completed`/`failed`) so the timer freezes.
        var endedAt: Date?

        // Deep-link routing coordinates (IDs only — matches `PushPayload` validation rules).
        var chatId: String?
        var projectId: String?
        var workspaceId: String?
        var itemKind: String?   // "plan" | "approval" | "review" | "asking"
        var itemId: String?
    }
}
```

### 2.2 Deep-link URL routing

The Widget Extension attaches `.widgetURL(state.deepLinkURL(scope: attributes.scope))` to both the Lock Screen banner and the Dynamic Island views, using Cypher's existing URL scheme (`$(CYPHER_URL_SCHEME)` = `cypher` in production, `cypher-dev` in development, already declared in `apps/ios/Cypher/Info.plist`):

```text
cypher://live-activity?scope=<64-hex>&chatId=<id>&projectId=<id>[&workspaceId=<id>][&itemKind=<kind>&itemId=<id>]
```

In `CypherApp.swift`, `.onOpenURL` parses `cypher://live-activity?...` into a `PushPayload`-equivalent target (validating `scope` against the signed-in account and `ID_RE` on every ID) and hands it to `model.notifications.pendingNavigation` (or a shared `RouteTarget` handled by `HomeView.scheduleNotificationNavigation()`). This automatically inherits:
- Account-scope verification (a stale Live Activity from a signed-out account never navigates into the wrong org).
- Navigation transition-grace protection (`HomeView.swift:544-591`, avoiding `NavigationStack` crashes mid-swipe).
- Workspace board opening for `Needs you` items (`NotificationBoardRequest` -> `BotPage.workItem` / `.approval` / `.exchange` / `.asking`).

### 2.3 Activity lifecycle & token registration

Because `IPHONEOS_DEPLOYMENT_TARGET = 26.0` across `apps/ios/Cypher.xcodeproj/project.pbxproj`, iOS 17.2+ `pushToStartTokenUpdates` and iOS 16.2+ `ActivityContent` APIs are unconditionally available without availability fallbacks.

1. **Foreground start (phone-initiated or app open when run starts):**
   - A `LiveActivityController` on `AppModel` observes `WorkspaceStore` projections (`sessions`, `botRecords.work`, `botRecords.approvals`, `botRecords.exchanges`).
   - When the user has Live Activities enabled (`ActivityAuthorizationInfo().areActivitiesEnabled` and the in-app toggle is on) and an eligible run or `Needs you` item appears while the app is foregrounded, iOS starts the single `Activity<CypherActivityAttributes>` locally via `Activity.request(attributes:content:pushType: .token)`.
   - While Cypher is foregrounded, `LiveActivityController` updates the activity locally via `activity.update(...)` (debounced at 2s locally — zero Edge/APNs traffic while in the app).
   - `for await tokenData in activity.pushTokenUpdates` registers the active activity's per-activity update token (`liveActivityToken`, `activityId`) with Edge so Edge can seamlessly take over updates the moment Cypher backgrounds or suspends.

2. **Remote push-to-start (Mac-initiated run while phone app is suspended/closed):**
   - On sign-in / foreground bind, `LiveActivityController` observes `Activity<CypherActivityAttributes>.pushToStartTokenUpdates` and registers `pushToStartToken` with Edge alongside the installation's APNs registration.
   - When a Mac starts a long-running plan or session while the iPhone has no active Live Activity, Edge sends a single APNs `event: "start"` push to `pushToStartToken`.
   - iOS wakes ActivityKit in the background, starts the Live Activity, and delivers the new activity's `pushTokenUpdates` when the app next runs (or via background push-token observation in `Activity.activityUpdates`, which ActivityKit delivers to the app's background runtime if awakened). Until an update token is registered, Edge avoids spamming duplicate `start` pushes by tracking a `liveActivityStartedAt` lease per installation.
   - **Important APNs note on `event: "start"`:** Apple requires `aps.alert` on `liveactivity` `start` payloads. Omit `aps.sound` (so starting a background status tracker stays silent and never double-chimes with standard `completed`/`failed`/`input` alert pushes) and use a minimal scrubbed alert body (`"Cypher"`, `"Working in background"` or `"Your input is needed"`).

3. **Token registration & revocation on Edge:**
   - Extend the existing authenticated routes under `/registry/:org/notifications/` (in `apps/edge/src/notifications/notifications.ts`) and global token ownership DO `PushDevice` (`apps/edge/src/notifications/push-device.ts`):
     - `POST /registry/:org/notifications/live-activity/register`
       - Body: `{ kind: "start" | "update", token: <hex>, environment: "development" | "production", installationId, epoch, activityId? }`
       - Stored in `PushDevice` under distinct keyspaces `apns-la-start/{env}/{token}` and `apns-la/{env}/{token}`, reusing `PushDevice`'s exact `scope` + `lease` + monotonic `epoch` + `retired:<installationId>` ownership guarantees!
     - `POST /registry/:org/notifications/live-activity/unregister` (authenticated, when an activity ends locally)
     - Logout / account switch revocation reuses the existing unauthenticated capability route `POST /notifications/revoke` (`apps/edge/src/revoke-route.ts`) with the returned `{ scope, bindingId, lease, epoch }`, so signing out guarantees zero stale Live Activity pushes to the old account.
   - No new Durable Object class or Wrangler migration is required: both `RegistryRoom` (`Notifications` SQLite tables `notify_kv` / `notify_events`) and `PushDevice` already exist in `apps/edge/wrangler.jsonc`.

### 2.4 Edge APNs Live Activity payload format

Extend `apps/edge/src/notifications/apns.ts` and `apps/edge/src/notifications/apns-sender.ts` with a `sendLiveActivityAPNs` helper that reuses the existing cached ES256 `providerToken(env)` (`APNS_TEAM_ID = 999875MHT4`, `APNS_KEY_ID = 8WP4N48QXB`, secret `APNS_PRIVATE_KEY` — Apple's team-scoped `.p8` APNs Auth Key covers Live Activities automatically).

**HTTP headers:**

| Header | Value |
| --- | --- |
| `authorization` | `bearer <ES256 JWT>` (reuses `providerToken(env)`) |
| `apns-push-type` | `liveactivity` |
| `apns-topic` | `ai.mvp-lab.cypher.ios.push-type.liveactivity` (`${APNS_TOPIC}.push-type.liveactivity`) |
| `apns-priority` | `10` for `start`, `Needs you` enter/clear, and `end`; `5` for routine progress `update` |
| `apns-id` | UUID per delivery attempt |
| `apns-expiration` | `now + 120` (seconds) for updates; `now + 300` for `start` / `Needs you` / `end` |

**Body — `event: "update"`:**

```json
{
  "aps": {
    "timestamp": 1765826400,
    "event": "update",
    "stale-date": 1765826520,
    "content-state": {
      "phase": "working",
      "contextLabel": "Cypher",
      "statusLine": "Running unit tests",
      "progressPercent": 64,
      "stepDone": 3,
      "stepTotal": 5,
      "extraNeedsCount": 0,
      "extraRunningCount": 1,
      "startedAt": 1765826100,
      "chatId": "c_01...",
      "projectId": "s_01..."
    }
  }
}
```

**Body — `event: "start"` (sent to `pushToStartToken`):**

```json
{
  "aps": {
    "timestamp": 1765826400,
    "event": "start",
    "stale-date": 1765826520,
    "attributes-type": "CypherActivityAttributes",
    "attributes": {
      "scope": "<64-hex-scope>"
    },
    "content-state": {
      "phase": "working",
      "contextLabel": "Cypher",
      "statusLine": "Step 1 of 5",
      "progressPercent": 10,
      "stepDone": 0,
      "stepTotal": 5,
      "extraNeedsCount": 0,
      "extraRunningCount": 0,
      "startedAt": 1765826395,
      "chatId": "c_01...",
      "projectId": "s_01..."
    },
    "alert": {
      "title": "Cypher",
      "body": "Working in background"
    }
  }
}
```

**Body — `event: "end"` (linger 60s on Lock Screen, then auto-dismiss):**

```json
{
  "aps": {
    "timestamp": 1765826700,
    "event": "end",
    "dismissal-date": 1765826760,
    "content-state": {
      "phase": "completed",
      "contextLabel": "Cypher",
      "statusLine": "Completed",
      "progressPercent": 100,
      "extraNeedsCount": 0,
      "extraRunningCount": 0,
      "startedAt": 1765826100,
      "endedAt": 1765826700,
      "chatId": "c_01...",
      "projectId": "s_01..."
    }
  }
}
```

*(Note: Swift `JSONDecoder` for ActivityKit remote payloads defaults to `Date` as seconds since Reference Date (`2001-01-01`) unless `startedAt`/`endedAt` are modeled as `TimeInterval` / `Int64` Unix epoch seconds or converted via `Date(timeIntervalSince1970:)`. In implementation, store `startedAtEpoch: Int` and `endedAtEpoch: Int?` as Unix seconds in `ContentState` and derive `Date(timeIntervalSince1970:)` in Swift views — eliminates any Epoch-1970 vs ReferenceDate-2001 mismatch between TypeScript and ActivityKit!)*

### 2.5 Cost, throttling & DO budget discipline

Following [do-cost.md](do-cost.md), Live Activities must add negligible Durable Object requests and stay well inside Apple's hourly APNs Live Activity budget:

1. **Never push per streaming token or `ChatRoom` row.** `ChatRoom` DOs remain completely unaware of Live Activities. All state computation lives inside `RegistryRoom` (`Notifications`), which already observes coarse row transitions (`sessions`, `botWork`, `botApprovals`, `botExchanges`).
2. **Coalesce on the existing `RegistryRoom` alarm:**
   - **High-priority transitions (1s coalesce):** entering `Needs you`, clearing `Needs you`, `start` (only once a run exceeds a short-run filter or is a plan, e.g., 10s after start so 3-second quick replies never churn the Island), and `end` (all active runs settled).
   - **Routine progress updates (12–15s debounce/coalesce):** `RunProgress` percentage/reading updates, `BotWork` step completions, or active count changes coalesce into at most one push per 12–15 seconds.
3. **Content-hash dedupe:** Hash the serialized `content-state` before calling `PushDevice` / `APNS_SENDER`. If the scrubbed summary did not change, send **0** pushes.
4. **Foreground suppression:** Skip APNs `update` pushes for any installation whose `Activity` lease in `Notifications` shows `platform == "ios" && foreground == true` — the app already receives the same registry rows over its live WebSocket and updates the Activity locally at zero APNs cost.
5. **No `NSSupportsLiveActivitiesFrequentUpdates` initially:** With 12–15s debounce, a 10-minute run emits ~10–15 pushes well within Apple's standard Live Activity budget. Only evaluate `NSSupportsLiveActivitiesFrequentUpdates = YES` if real-world telemetry shows APNs `TooManyRequests` throttling.
6. **Stale & auto-dismiss safety:**
   - Every `working` push sets `stale-date = now + 180s` so if a laptop sleeps or loses network without settling, iOS dims/marks the Live Activity stale instead of lying that work is still active.
   - Every `end` push sets `dismissal-date = now + 60s` (or `now` if the owner already viewed the chat on any device).
   - Invalid tokens (`410` / `BadDeviceToken` / `Unregistered` / `DeviceTokenNotForTopic`) immediately deactivate the binding in `PushDevice`, matching alert push handling (`apps/edge/src/notifications/push-device.ts:122-126`).

### 2.6 Privacy & E2E invariant

The Lock Screen and Dynamic Island are visible **while the iPhone is locked** and pass through Apple's APNs servers. Therefore:

- **Strictly forbidden in Live Activity payloads:** command text, shell arguments, file paths, repo URLs, code snippets, tool inputs/outputs, secrets, user prompts, assistant replies, and any E2E-encrypted fields.
- **E2E-encrypted chats (`chat.e2e != null`):**
  - Edge cannot decrypt sealed titles anyway, and MUST also omit free-form `RunProgress.current` text for encrypted chats (the progress reading is derived from transcript activity).
  - Encrypted chats surface only generic status metadata: phase (`Working` / `Needs you` / `Completed` / `Failed`), generic category (`Permission requested` / `Question waiting`), numeric `progressPercent` / `stepsLeft` (if present on the unencrypted session status row), `startedAt`, and opaque IDs for deep-linking.
- **Plaintext chats & workspaces:**
  - `contextLabel`: workspace `bots.name` or project `spaces.name` (if `spaces.name` is unset, use only the final path component — NEVER a full path — and cap at 32 chars).
  - `statusLine`: for `Needs you`, always a fixed generic phrase mapped from `needsCategory` (`"Permission requested"`, `"Question waiting"`, `"Plan awaiting approval"`, `"Approval needed"`, `"Reply ready to review"`). For `working`, either `"Step X of Y"` (for plans) or a scrubbed, truncated `RunProgress.current` (stripped of path-like strings, URLs, tokens, backticks, and capped at 48 chars; configurable via an in-app `"Show progress text on Lock Screen"` toggle in **Settings → Notifications**, default on for plaintext / always off for E2E).

---

## 3. Apple Developer, Xcode & CI Signing Checklist

Verified against `apps/ios/Cypher.xcodeproj/project.pbxproj`, `apps/ios/Cypher/Info.plist`, `apps/ios/Cypher/Cypher.entitlements`, `apps/ios/ExportOptions-TestFlight.plist`, `.github/workflows/release-ios.yml`, `scripts/ci/release.py`, and `scripts/ci/ios-verify.py`.

### 3.1 Existing identities in the repo (verified)

| Setting | Current Value | Source |
| --- | --- | --- |
| Apple Developer Team ID | `999875MHT4` (Changrui Chen) | `project.pbxproj`, `ExportOptions-TestFlight.plist`, `wrangler.jsonc` |
| Main App Bundle ID | `ai.mvp-lab.cypher.ios` | `project.pbxproj:332,366`, `apns.ts:5` |
| Dev App Bundle ID | `ai.mvp-lab.cypher.ios.dev` | `Development.xcconfig:10` |
| Main App Distribution Profile Name | `Cypher iOS App Store Distribution 2026` | `ExportOptions-TestFlight.plist:25`, `release-ios.yml:119` |
| APNs Auth Key (`.p8`) | Key ID `8WP4N48QXB`, Team `999875MHT4` | `apps/edge/wrangler.jsonc:109-110` (`APNS_PRIVATE_KEY` secret) |
| Deployment Target | iOS `26.0` | `project.pbxproj:276,299,460` |
| URL Scheme | `cypher` (prod), `cypher-dev` (dev) | `Info.plist:36`, `project.pbxproj:321,355`, `Development.xcconfig:14` |

### 3.2 App Group decision: **Not needed for Phase 2**

- **Recommendation: Do NOT add an App Group (`group.ai.mvp-lab.cypher.ios`) in Phase 2.**
- **Why:**
  1. `ActivityKit` transfers `CypherActivityAttributes` and `ContentState` directly between the main app / APNs and the Widget Extension process — no shared container is needed to render the Dynamic Island or Lock Screen banner.
  2. Deep-linking uses `.widgetURL(URL(string: "cypher://live-activity?..."))`, which launches the main app's `.onOpenURL` directly without shared files or `UserDefaults(suiteName:)`.
  3. Skipping an App Group means **no entitlement change to the main `Cypher` target**, so the existing `IOS_PROVISIONING_PROFILE` (`Cypher iOS App Store Distribution 2026`) does **not** need to be regenerated or rotated!
  4. An App Group would only be needed later if a future phase adds interactive `AppIntent` buttons executing inside the extension process or Home Screen widgets reading cached `WorkspaceStore` data.

### 3.3 Apple Developer Portal steps (owner action required before Phase 2 ships)

1. **Verify Push Notifications on the main App ID (`ai.mvp-lab.cypher.ios`):**
   - Already enabled (used by TestFlight builds and checked by `ios-verify.py`). No changes needed to `ai.mvp-lab.cypher.ios` or `Cypher iOS App Store Distribution 2026` as long as no App Group is added.
2. **Create a new App ID for the Widget Extension:**
   - In Apple Developer Portal → *Certificates, Identifiers & Profiles* → *Identifiers* → **+**:
   - Type: **App IDs** → **App**.
   - Description: `Cypher iOS Live Activity`.
   - Bundle ID (Explicit): **`ai.mvp-lab.cypher.ios.live-activity`** (must use `ai.mvp-lab.cypher.ios.` prefix).
   - Capabilities: none required for display-only ActivityKit Widget Extension (no Push Notifications capability is needed on the extension App ID — ActivityKit pushes target `ai.mvp-lab.cypher.ios.push-type.liveactivity` via the main app's push entitlement).
3. **Create an App Store Distribution Provisioning Profile for the extension:**
   - *Profiles* → **+** → **Distribution → App Store Connect**.
   - App ID: `ai.mvp-lab.cypher.ios.live-activity`.
   - Certificate: the same **Apple Distribution** certificate already stored in `IOS_DIST_CERT_P12`.
   - Profile Name: **`Cypher iOS Live Activity App Store Distribution 2026`**.
   - Download the `.mobileprovision` file.
4. **APNs Auth Key (`.p8`):**
   - **No action needed.** The existing team-wide APNs key (`APNS_KEY_ID = 8WP4N48QXB`, `APNS_TEAM_ID = 999875MHT4`, `APNS_PRIVATE_KEY` Worker secret) is already authorized for `ai.mvp-lab.cypher.ios.push-type.liveactivity`.
5. **Add one GitHub Actions repository secret:**
   - Base64-encode the downloaded profile (`base64 -i Cypher_iOS_Live_Activity_App_Store_Distribution_2026.mobileprovision | tr -d '\n'`) and store it in GitHub Actions Secrets as:
     - **`IOS_LIVE_ACTIVITY_PROVISIONING_PROFILE`**

### 3.4 Xcode project & target changes

1. **Main App `apps/ios/Cypher/Info.plist`:**
   Add:
   ```xml
   <key>NSSupportsLiveActivities</key>
   <true/>
   ```
   *(Keep `NSSupportsLiveActivitiesFrequentUpdates` omitted unless telemetry shows throttling.)*
2. **New Widget Extension target (`CypherLiveActivity`) in `apps/ios/Cypher.xcodeproj/project.pbxproj`:**
   - Product type: `com.apple.product-type.app-extension` (`CypherLiveActivity.appex`), embedded into `Cypher` via a `PBXCopyFilesBuildPhase` (`dstSubfolderSpec = 13`, PlugIns).
   - Synchronized root group: `apps/ios/CypherLiveActivity/` (with `Info.plist` in `membershipExceptions`, mirroring `Cypher`).
   - Extension `Info.plist` must include `NSExtension.NSExtensionPointIdentifier = com.apple.widgetkit-extension`.
   - Bundle identifier:
     - `Debug` & `Release`: `PRODUCT_BUNDLE_IDENTIFIER = "ai.mvp-lab.cypher.ios.live-activity"`
     - `Development`: `PRODUCT_BUNDLE_IDENTIFIER = "ai.mvp-lab.cypher.ios.dev.live-activity"` (matches `Development.xcconfig`'s `ai.mvp-lab.cypher.ios.dev` prefix so local dev builds stay valid!).
   - Version parity (**mandatory for `scripts/ci/release.py ios-context`**):
     - `scripts/ci/release.py:856-866` (`ios_version()`) asserts that EVERY `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION` entry in `project.pbxproj` is identical across all targets and configurations!
     - `CypherLiveActivity`'s `Debug` and `Release` configurations MUST carry the exact same `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION` as `Cypher` (and omit them from its `Development` configuration, or put Development overrides in an `.xcconfig`, matching `Cypher`'s `Development` configuration).
   - Target-scoped Release signing (**mandatory so SwiftPM resource bundles like `SwiftMath` stay unsigned**, matching `release-ios.yml:103-107`):
     ```text
     CODE_SIGN_STYLE = "$(CYPHER_SIGN_STYLE:default=Automatic)";
     CODE_SIGN_IDENTITY = "$(CYPHER_SIGN_IDENTITY:default=Apple Development)";
     PROVISIONING_PROFILE_SPECIFIER = "$(CYPHER_LIVE_ACTIVITY_PROVISIONING_PROFILE)";
     DEVELOPMENT_TEAM = 999875MHT4;
     ```
   - Include a minimal `CypherLiveActivity/PrivacyInfo.xcprivacy` (empty `NSPrivacyAccessedAPITypes` array, no tracking).
   - Include `CypherLiveActivity` in `scripts/check.sh`'s `stage_ios` `swift-format lint` path list!

### 3.5 Exact updates to `apps/ios/ExportOptions-TestFlight.plist`

Add the extension bundle ID alongside the main app in `provisioningProfiles`:

```xml
    <key>provisioningProfiles</key>
    <dict>
        <key>ai.mvp-lab.cypher.ios</key>
        <string>Cypher iOS App Store Distribution 2026</string>
        <key>ai.mvp-lab.cypher.ios.live-activity</key>
        <string>Cypher iOS Live Activity App Store Distribution 2026</string>
    </dict>
```

### 3.6 Exact updates to `.github/workflows/release-ios.yml` & `scripts/ci/ios-verify.py`

In `.github/workflows/release-ios.yml` (`archive` job):

1. Expose the new secret in `archive.env`:
   ```yaml
   env:
     IOS_DIST_CERT_P12: ${{ secrets.IOS_DIST_CERT_P12 }}
     IOS_DIST_CERT_PASSWORD: ${{ secrets.IOS_DIST_CERT_PASSWORD }}
     IOS_PROVISIONING_PROFILE: ${{ secrets.IOS_PROVISIONING_PROFILE }}
     IOS_LIVE_ACTIVITY_PROVISIONING_PROFILE: ${{ secrets.IOS_LIVE_ACTIVITY_PROVISIONING_PROFILE }}
   ```
2. Require it in *"Require the distribution signing material"*:
   ```bash
   test -n "$IOS_LIVE_ACTIVITY_PROVISIONING_PROFILE" \
     || { echo "NOT PUBLISHED: configure IOS_LIVE_ACTIVITY_PROVISIONING_PROFILE"; exit 1; }
   ```
3. Install it in *"Install the App Store provisioning profile"*:
   ```bash
   printf '%s' "$IOS_LIVE_ACTIVITY_PROVISIONING_PROFILE" | base64 -d \
     >"$dir/cypher-live-activity-appstore.mobileprovision"
   la_name="$(security cms -D -i "$dir/cypher-live-activity-appstore.mobileprovision" \
     | plutil -extract Name raw -)"
   echo "installed Live Activity provisioning profile: $la_name"
   ```
4. Pass the target-scoped profile specifier in *"Archive for iOS distribution"*:
   ```bash
   xcodebuild -project apps/ios/Cypher.xcodeproj -scheme Cypher \
     -configuration Release -destination 'generic/platform=iOS' \
     -archivePath "$RUNNER_TEMP/Cypher.xcarchive" \
     -disableAutomaticPackageResolution -onlyUsePackageVersionsFromResolvedFile \
     CYPHER_SIGN_STYLE=Manual 'CYPHER_SIGN_IDENTITY=Apple Distribution' \
     'CYPHER_PROVISIONING_PROFILE=Cypher iOS App Store Distribution 2026' \
     'CYPHER_LIVE_ACTIVITY_PROVISIONING_PROFILE=Cypher iOS Live Activity App Store Distribution 2026' \
     archive
   ```
5. Extend `scripts/ci/ios-verify.py`:
   - Verify `Payload/Cypher.app/PlugIns/CypherLiveActivity.appex` exists.
   - Verify `CFBundleIdentifier == "ai.mvp-lab.cypher.ios.live-activity"`, `CFBundleShortVersionString == version`, `CFBundleVersion == build`, `arm64` slice, `embedded.mobileprovision` belongs to team `999875MHT4` with no `ProvisionedDevices`, and (when signed) `get-task-allow` is absent.
   - Verify `Payload/Cypher.app/Info.plist` has `NSSupportsLiveActivities == True`.
   - `codesign --verify --deep --strict` already verifies the embedded `.appex` signature recursively.

---

## 4. Phase 2 Implementation Breakdown (Once Signing Secret Is Ready)

1. **Step 2.1 — Shared reducer & protocol vector (`protocol/vectors/live-activity-v1.json`):**
   - Specify priority selection (`Needs you` > active Plan > active Chat > recently finished), scrubbing rules (E2E redaction, path stripping, length caps), and state hashing in a shared JSON test vector exercised by both Edge TypeScript tests and iOS Swift unit tests.
2. **Step 2.2 — Edge APNs & registration (`apps/edge/src/notifications/`):**
   - Add `sendLiveActivityAPNs` in `apns.ts` + `APNsSender` route in `apns-sender.ts`.
   - Extend `PushDevice` (`push-device.ts`) to store & revoke `start` and `update` Live Activity tokens under `apns-la-start/` and `apns-la/`.
   - Extend `Notifications` (`notifications.ts`) with aggregated Live Activity state evaluation, 12–15s progress debounce, immediate `Needs you` / `end` dispatch, foreground suppression, and workerd unit tests.
   - **Ship order:** Deploy Edge Worker first (additive endpoints; older iOS builds ignore them).
3. **Step 2.3 — iOS Widget Extension & `LiveActivityController` (`apps/ios/`):**
   - Add `CypherLiveActivity` target, `CypherActivityAttributes`, monochrome Dynamic Island + Lock Screen views, and `NSSupportsLiveActivities = YES`.
   - Add `LiveActivityController` wired to `AppModel` / `WorkspaceStore` / `NotificationController` (local foreground updates, `pushTokenUpdates` + `pushToStartTokenUpdates` registration, logout revocation, and Settings → Notifications toggle).
   - Add `cypher://live-activity` `.onOpenURL` deep-link handler in `CypherApp.swift` routing into `HomeView.scheduleNotificationNavigation()` with deterministic unit tests.
4. **Step 2.4 — Signing, CI validation & TestFlight smoke test:**
   - Update `ExportOptions-TestFlight.plist`, `.github/workflows/release-ios.yml`, `scripts/ci/ios-verify.py`, and `scripts/check.sh`.
   - Run a `workflow_dispatch` on `Release (iOS)` to verify archive + export + `ios-verify.py` green before tagging a TestFlight build.
   - Validate on a physical iPhone (Simulator cannot deliver real APNs `pushToStartToken` / remote Live Activity updates): short switch (Phase 1 keep-alive), foreground-started Island + background progress update, Mac-initiated remote push-to-start, `Needs you` promotion + tap deep-link, completion auto-dismiss, and sign-out revocation.

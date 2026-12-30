// Transcript — virtualized block-granularity rows with stick-to-bottom.
//
// Desktop parity (transcript.rs): GAP_TURN 14 / GAP_BLOCK 8 / MD_BLOCK_GAP 12,
// content column max 736, re-engage band 70, jump-button threshold 320,
// bottom pad 24. Rows are identified by stable ids and versioned by content
// fingerprints, so a streamed token re-renders exactly one row. SwiftUI's lazy
// stack + scroll APIs stand in for gpui's list(): the pin breaks only on
// user scroll-up and re-engages when approaching the bottom.

import SwiftUI

struct TranscriptView: View {
    let store: SessionStore
    let chatId: String
    /// Owned by SessionView so IT can report the composer inset's global
    /// frame into `insetTopGlobalY` — the measured truth `correctPin`
    /// re-pins against.
    let scroll: ScrollState

    init(store: SessionStore, chatId: String, scroll: ScrollState) {
        self.store = store
        self.chatId = chatId
        self.scroll = scroll
        // NOT seeded from store.hasRevealed anymore. That seed (meant to stop
        // a blink on mid-typing view re-creation) un-gated every warm RE-OPEN:
        // a new view lays the whole LazyVStack out from scratch — estimates,
        // churn, mis-anchor — and the user watched it, or worse, was left in
        // the blank over-estimate region ("cached session opens blank every
        // time"). Every new view identity now earns its reveal through
        // settleToBottom, which converges on the MEASURED pin error and is
        // ~1 frame for content that lays out where the anchor put it.
        let warm = !store.entries.isEmpty || !store.pendingSends.isEmpty
        _hydrated = State(initialValue: warm)
        _showSkeleton = State(initialValue: !warm)
    }

    nonisolated static let gapTurn: CGFloat = 14
    nonisolated static let gapExchange: CGFloat = 36
    nonisolated static let gapBlock: CGFloat = 8
    static let maxContentWidth: CGFloat = 736
    static let stickThreshold: CGFloat = 70
    static let jumpThreshold: CGFloat = 320

    @Environment(\.tabletShell) private var tabletShell
    @Environment(\.adaptiveShellTier) private var shellTier
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    @Environment(\.rightPanelInteractivityGate) private var rightPanelInteractivityGate
    @Environment(\.rightPanelInteractive) private var rightPanelInteractive

    /// True outside the persistent tablet/Duo right panel, or while the
    /// enclosing right panel is onscreen. Reads `rightPanelInteractivityGate`
    /// only when hosted inside a glass panel so center-canvas transcripts never
    /// register an observation dependency on right-panel visibility.
    private var isRightPanelInteractive: Bool {
        guard hostedInGlassPanel else { return true }
        return rightPanelInteractivityGate?.isInteractive ?? rightPanelInteractive
    }
    @State private var veils = VeilStore()
    @State private var folds: [String: Bool] = [:]
    /// Toggles the reader tapped (a translation's original, a thought, a
    /// work run) and the state they left them in; every other one keeps its
    /// default (transcript.rs `toggle_pins`).
    @State private var togglePins: [String: Bool] = [:]
    /// Per tool group row: the part ids of chips whose detail is open.
    @State private var openChips: [String: Set<String>] = [:]
    /// Tool groups and work runs whose capped-away calls the reader
    /// revealed, by the group's or the run's row id; every other one shows
    /// its last `ToolCallCap.limit` calls (transcript.rs `tool_overflow`).
    @State private var toolOverflow: Set<String> = []
    @State private var turns = TurnTracker()
    /// One-shot guard for the first non-empty projection.
    @State private var hydrated = false
    /// Gates the reveal: false until the transcript has landed at the bottom.
    @State private var settled = false
    /// Delays showing `TranscriptSkeleton` on already-warm transcripts so fast
    /// 1-frame topic switches reveal cleanly with zero skeleton flash.
    @State private var showSkeleton = false
    @State private var skeletonDelayTask: Task<Void, Never>?
    @State private var scrollPosition = ScrollPosition(idType: String.self)
    @State private var hydrationTask: Task<Void, Never>?
    @State private var widthReflowTask: Task<Void, Never>?
    @State private var revealTask: Task<Void, Never>?
    /// Tags this view's pad reports: the ScrollState outlives view identities,
    /// and another identity's pad frame must never count as ours.
    @State private var padOwner = UUID()
    /// Sentinel row id for the bottom pad probe when the transcript has no rows.
    nonisolated private static let emptyPadRowId = "__transcript_empty_pad__"
    /// The first entry this view shows; nil until the first rows fix it. The
    /// store's window holds the last few messages on open (bounding what the
    /// lazy stack can realize, and what opening reads and parses) and grows a
    /// page at a time as the reader nears the top. A page that lands stays hidden above
    /// this entry until the scroll rests (`pageEarlier`): rows landing above
    /// a moving scroll would shove the reader's place, and SwiftUI drops a
    /// correcting scroll under a finger.
    @State private var shownFrom: String?
    @State private var windowHold = TranscriptWindowHold()
    /// A scrubber jump to a round above the window, waiting for its page.
    @State private var pendingRound: String?
    /// How near the top, in viewports, the page above is read.
    static let earlierPrefetchViewports: CGFloat = 2
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// A workspace chat's held memory writes, by tool call: drawn as cards.
    @Environment(\.transcriptMemoryCards) private var memoryCards
    /// Its `propose_plan` calls that made a plan: cards whatever they answered.
    @Environment(\.transcriptPlanCalls) private var planCalls
    /// A workspace chat's earlier topics, above its current one's first
    /// message (Bots/Chat/TopicTimeline.swift).
    @Environment(\.transcriptTopicLead) private var topicLead
    /// An entry to land on once its rows are in (a search hit).
    @Environment(\.transcriptRevealEntry) private var revealEntry
    @State private var revealed: TranscriptReveal?

    var body: some View {
        // The parse cache lives on the store (one per session, prewarmed
        // off-main), so opening a chat assembles rows from settled parses
        // instead of re-parsing the whole transcript on the main thread.
        let allRows = transcriptRows()
        let floor = shownStart(of: allRows)
        let rows = shownRows(allRows, from: floor)
        let rounds = allRounds
        let earlierRoundCount = store.earlierRounds.count
        let ambientScroll = hostedInGlassPanel ? nil : tabletShell?.ambientScroll
        ScrollViewReader { scrollProxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    if floor > 0 || store.hasEarlier {
                        // Reached mid-gesture as a rule: the page above shows once
                        // the scroll rests. A tap (or VoiceOver) asks at once.
                        EarlierMessagesLoader { pageEarlier(now: true) }
                            .onGeometryChange(for: CGFloat.self) {
                                $0.frame(in: .global).maxY
                            } action: { [scroll] in
                                scroll.loaderMaxY = $0
                            }
                            .onDisappear { [scroll] in scroll.loaderMaxY = nil }
                    }
                    // Scrolling up from the current topic's first message
                    // reaches the newest earlier topic's card. Flattened
                    // directly into the LazyVStack (matching desktop's
                    // virtualized rows) so archived cards materialize only as
                    // they enter the viewport.
                    if floor == 0, !store.hasEarlier, let topicLead, !topicLead.items.isEmpty {
                        let firstLeadId = topicLead.items.first?.id
                        let lastLeadId = topicLead.items.last?.id
                        ForEach(topicLead.items) { item in
                            Group {
                                switch item {
                                case .card(let card):
                                    TopicCardView(card: card, lead: topicLead)
                                case .divider(let divider):
                                    TopicDividerView(divider: divider, lead: topicLead)
                                }
                            }
                            .padding(.horizontal, 16)
                            .padding(.top, item.id == firstLeadId ? 12 : 10)
                            .padding(.bottom, item.id == lastLeadId ? 4 : 0)
                        }
                    }
                    let lastEntryId = allRows.last?.entryId
                    let lastRowId = rows.last?.id
                    // Set before the reveal that re-renders this body.
                    let revealAnchor = scroll.revealAnchorId
                    ForEach(rows) { row in
                        let isLast = row.id == lastRowId
                        rowView(
                            row, lastEntryId: lastEntryId, earlierRounds: earlierRoundCount,
                            revealAnchor: revealAnchor
                        )
                        // Fold the 44pt bottom pad into the last ForEach row so
                        // `scrollTo(lastRowId, anchor: .bottom)` ALWAYS resolves
                        // (even if narrowing pushes it past LazyVStack's window)
                        // and lands flush on the pad's bottom (`err == 0`) with
                        // zero 44pt drop-and-snap bounce, while keeping a uniform
                        // view type so streaming new rows never recreate the row.
                        .padding(.bottom, isLast ? 44 : 0)
                        .overlay(alignment: .bottom) {
                            if isLast {
                                BottomPadProbe(scroll: scroll, owner: padOwner, rowId: row.id) {
                                    refreshBottomIndicators()
                                    queuePinCorrection(scrollProxy: scrollProxy)
                                }
                                .id(row.id)
                            }
                        }
                        .id(row.id)
                    }
                    if rows.isEmpty {
                        BottomPadProbe(scroll: scroll, owner: padOwner, rowId: Self.emptyPadRowId) {
                            refreshBottomIndicators()
                            queuePinCorrection(scrollProxy: scrollProxy)
                        }
                        .id(Self.emptyPadRowId)
                    }
                }
                .scrollTargetLayout()
                .frame(maxWidth: Self.maxContentWidth)
                .frame(maxWidth: .infinity)
            }
            // Self-measured safe-area bottom edge as a fallback boundary so any
            // bare caller without an external `.safeAreaBar` still converges
            // instead of spinning with `insetTopGlobalY == 0`.
            .onGeometryChange(for: CGFloat.self) {
                $0.frame(in: .global).maxY
            } action: { [scroll] _, new in
                if scroll.updateViewportBottom(new) {
                    if padFrame != nil, scroll.pinBoundaryGlobalY > 0 {
                        scroll.padSignal.notify()
                    }
                    refreshBottomIndicators()
                    if scroll.insetTopGlobalY <= 0, scroll.pinned, !scroll.userScrolling {
                        queuePinCorrection(scrollProxy: scrollProxy)
                    }
                }
            }
            .accessibilityIdentifier("chat-transcript")
            // The indicator would run through the turn scrubber's ticks; it
            // steps aside only while they show.
            .scrollIndicators(turns.revealed ? .hidden : .automatic)
            .scrollPosition($scrollPosition)
            .scrollEdgeEffectStyle(.soft, for: .bottom)
            // Anchor initial open and short-transcript alignment at the bottom,
            // while keeping `.sizeChanges` top-anchored so prepending earlier
            // pages never double-shifts `contentOffset` alongside `pageEarlier`
            // and streaming at the tail never yanks an unpinned reader.
            .defaultScrollAnchor(.bottom, for: .initialOffset)
            .defaultScrollAnchor(.bottom, for: .alignment)
            .defaultScrollAnchor(.top, for: .sizeChanges)
            // Track visible row ids without observing state on scroll frames so
            // unpinned readers stay anchored across width changes. Ignore empty
            // transient clears and mid-reflow churn so the last steady visible
            // set stays intact until width stabilization finishes.
            .onScrollTargetVisibilityChange(idType: String.self, threshold: 0.1) { [scroll] ids in
                guard !ids.isEmpty else { return }
                guard Date().timeIntervalSinceReferenceDate >= scroll.widthReflowUntil else { return }
                scroll.visibleRowIds = ids
            }
            // Drag past the composer and the keyboard follows the finger down —
            // the Messages-style interactive dismissal.
            .scrollDismissesKeyboard(.interactively)
            // Tap anywhere in the transcript to put the keyboard away (t3's
            // tap-to-blur; TapGesture already cancels on drag-sized movement).
            // Simultaneous so fold toggles and row buttons still receive theirs.
            .simultaneousGesture(
                SpatialTapGesture(coordinateSpace: .global).onEnded { event in
                    TranscriptKeyboardDismissal.dismiss(at: event.location)
                }
            )
            // Held invisible until it has settled at the bottom, then faded in.
            // The settling itself is unavoidable (see settleToBottom) — what is
            // avoidable is WATCHING it: painting mid-settle is what read as the
            // transcript sliding on load.
            //
            // Both fades are SCOPED to their own paint. A value-keyed animation on
            // this whole view swept the scroll view's re-anchoring into the fade
            // when rows landed while hidden — a programmatic scroll whose phase
            // never returns to idle, which blocked the settle and every later
            // correctPin for the life of the view.
            .animation(reduceMotion ? nil : Motion.fadeQuick) { $0.opacity(settled ? 1 : 0) }
            // While a big transcript is finding its bottom, show the skeleton — a
            // black void here read as "the session is broken" (and on a slow
            // settle it WAS multiple seconds of void).
            .overlay {
                ZStack {
                    if !settled && showSkeleton {
                        TranscriptSkeleton()
                            .background(Theme.bg)
                    }
                }
                .motionAnimation(Motion.fadeQuick, value: !settled && showSkeleton)
            }
            .background(Theme.bg)
            .task {
                windowHold.engage(store)
                // SessionView / SideChatSheet call this on keyboard didShow/didHide —
                // the forced correction that ends each keyboard transition.
                scroll.requestCorrection = { correctPin(force: true, scrollProxy: scrollProxy) }
                // Composers and shortcut senders invoke this after a successful
                // send to re-pin and bring the newly sent message into view.
                scroll.requestScrollToBottom = { handleScrollToBottomAfterSend(scrollProxy: scrollProxy) }
                // Warm sessions already have rows at first layout, and `onChange`
                // never fires for an initial value — this is the only hook for them.
                fixWindow()
                await settleToBottom(scrollProxy: scrollProxy)
                pageEarlier()  // a first window shorter than the screen
            }
            .onChange(of: store.localSendSequence) { _, seq in
                guard scroll.lastHandledLocalSendSequence != seq else { return }
                scroll.lastHandledLocalSendSequence = seq
                scroll.scrollToBottomAfterSend()
            }
            .onChange(of: allRows.isEmpty) { _, isEmpty in
                // Projection is off-main, so a cached transcript usually lands after
                // the pass above ran on an empty list. Never hide an already-settled
                // empty session receiving the user's first sent message (pending send
                // or single local send) — only hide cold multi-row snapshot hydration.
                if !isEmpty { fixWindow() }
                guard !isEmpty, !hydrated else { return }
                hydrated = true
                let localSend =
                    scroll.pendingLocalSend
                    || store.localSendSequence > scroll.lastHandledLocalSendSequence
                scroll.pendingLocalSend = false
                // Clear only the stale empty-list pad probe so we never wipe a
                // real row's pad report that already arrived during this pass.
                scroll.invalidatePadFrame(owner: padOwner, matchingRowId: Self.emptyPadRowId)
                let landedRows = transcriptRows()
                if Self.shouldHideForInitialHydration(
                    wasSettled: settled,
                    hasPendingSends: !store.pendingSends.isEmpty,
                    isLocalSend: localSend,
                    rowCount: landedRows.count)
                {
                    settled = false
                    // Clear stale empty-probe height so `settleToBottom` does not
                    // treat a multi-row cold snapshot as fitting in the viewport.
                    scroll.contentHeight = 0
                    hydrationTask?.cancel()
                    hydrationTask = Task {
                        await settleToBottom(scrollProxy: scrollProxy)
                        pageEarlier()
                    }
                } else {
                    settled = true
                    showSkeleton = false
                    store.hasRevealed = true
                    if scroll.pinned, !scroll.userScrolling, isRightPanelInteractive {
                        queueFollowTail(animated: false, forceLand: true, scrollProxy: scrollProxy)
                    }
                    queuePinCorrection(force: true, scrollProxy: scrollProxy)
                }
            }
            .onChange(of: "\(revealEntry?.entryId ?? "")#\(revealEntry?.token ?? 0)#\(store.revision)", initial: true) {
                landReveal(scrollProxy: scrollProxy)
            }
            // A page the store read above the shown rows: shown at once if the
            // reader is resting near the top.
            .onChange(of: allRows.first?.id) {
                if !landPendingRound() { pageEarlier() }
            }
            .onScrollGeometryChange(for: TranscriptLayoutGeometry.self) { geo in
                TranscriptLayoutGeometry(
                    contentHeight: geo.contentSize.height,
                    containerHeight: geo.containerSize.height,
                    readingWidth: Self.quantizedReadingWidth(geo.containerSize.width),
                    firstRowId: rows.first?.id,
                    shownRowCount: rows.count)
            } action: { [scroll] old, new in
                scroll.contentHeight = new.contentHeight
                if new.containerHeight > 0 {
                    scroll.containerHeight = new.containerHeight
                }
                if handleReadingWidthIfChanged(new.readingWidth, scrollProxy: scrollProxy) {
                    return
                }
                switch TranscriptPageReveal.resolve(
                    pending: &scroll.pendingPageReveal,
                    pinned: scroll.pinned,
                    firstRowId: new.firstRowId,
                    contentHeight: new.contentHeight)
                {
                case .pending:
                    break
                case .pinToBottom:
                    // Pinned earlier-page reveals stay glued to the bottom row
                    // regardless of whether the prior window exceeded 1 viewport.
                    // Defer `@State scrollPosition` mutation to the next main-actor
                    // turn so we never trigger multiple geometry updates in one frame.
                    scroll.revealAnchorId = nil
                    scroll.revealAnchorSeen = nil
                    scroll.revealTarget = nil
                    scroll.animatingUntil = 0
                    scroll.pinGuard.reset()
                    let generation = scroll.correctionGeneration
                    Task { @MainActor in
                        guard !Task.isCancelled, generation == scroll.correctionGeneration,
                            scroll.pinned, !scroll.userScrolling
                        else { return }
                        jumpToBottomRow(scrollProxy: scrollProxy)
                        queuePinCorrection(force: true, scrollProxy: scrollProxy)
                    }
                case .shiftOffset(let targetY):
                    revealScroll(to: targetY)
                }
                // Estimated row heights keep resolving after the settle, and a
                // SHRINK leaves the held offset past the content — a black
                // viewport until the user's scroll clamps it (t3 re-pins on
                // itemLayout for exactly this). Likewise, when a short transcript
                // grows past `containerHeight` into overflow, re-pin immediately
                // even if a huge new message pushed the tail pad below the viewport.
                let crossedIntoOverflow =
                    TranscriptScrollViewport.contentFitsInViewport(
                        contentHeight: old.contentHeight, containerHeight: old.containerHeight)
                    && !TranscriptScrollViewport.contentFitsInViewport(
                        contentHeight: new.contentHeight, containerHeight: new.containerHeight)
                if scroll.pinned, !scroll.userScrolling,
                    Date().timeIntervalSinceReferenceDate >= scroll.widthReflowUntil,
                    new.contentHeight < old.contentHeight - 1 || crossedIntoOverflow
                {
                    queuePinCorrection(scrollProxy: scrollProxy)
                }
            }
            .onScrollGeometryChange(for: CGFloat.self) { geo in
                // In ScrollPosition's space, not UIKit's: `contentOffset` counts
                // the top inset (the nav bar — it reads -116 at the top), while
                // `scrollTo(y:)` takes the content y shown at the inset-adjusted
                // top. Mixing them landed every measured nudge one top inset
                // short: clamped to 0 on short transcripts, parked a nav bar
                // above the tail on long ones — so the reveal never converged
                // (the ~3s loader on open) and the pin left the tail under the
                // composer.
                geo.contentOffset.y + geo.contentInsets.top
            } action: { [scroll, ambientScroll] _, new in
                scroll.scrollY = new
                if settled {
                    ambientScroll?.update(scrollY: new)
                }
                scroll.motion.geometryChanged(now: Date().timeIntervalSinceReferenceDate)
                if scroll.revealAnchorId != nil { queueRevealSettle() }
                if new < scroll.viewportHeight * Self.earlierPrefetchViewports { queuePageEarlier() }
            }
            .onScrollGeometryChange(for: TranscriptViewportGeometry.self) { geo in
                TranscriptViewportGeometry(
                    containerHeight: geo.containerSize.height,
                    viewportHeight: geo.containerSize.height + geo.contentInsets.bottom)
            } action: { [scroll] _, new in
                if new.containerHeight > 0 {
                    scroll.containerHeight = new.containerHeight
                }
                scroll.viewportHeight = new.viewportHeight
                // The viewport resized under the content — keyboard up/down, the
                // composer's capsule↔card morph, the question-panel swap. t3's
                // rule for exactly this ("keyboardLiftBehavior=whenAtEnd" +
                // inset re-report on remount): a feed pinned at the end follows
                // the new bottom IMMEDIATELY; an unpinned reader stays put —
                // unless the resize stranded the offset past the content (blank
                // viewport), which is clamped back to the bottom.
                guard !scroll.userScrolling else { return }  // their drag wins
                let effective = scroll.effectiveDistanceFromBottom(owner: padOwner)
                if scroll.pinned || scroll.distanceFromBottom < -1 || (effective < -1 && scroll.scrollY > 0.5) {
                    queuePinCorrection(scrollProxy: scrollProxy)
                }
            }
            .onScrollPhaseChange { [scroll] _, newPhase in
                // Desktop rule: the pin breaks only on USER input (wheel-up/drag),
                // never on streaming growth. Phases track the gesture.
                scroll.motion.changed(to: newPhase, now: Date().timeIntervalSinceReferenceDate)
                // Invalidate callbacks queued by a previous gesture/transition.
                // In particular, a second touch starts at tracking, not interacting.
                scroll.correctionGeneration &+= 1
                scroll.correctionScheduled = false
                scroll.pinCorrectionQueued = false
                scroll.pinCorrectionForce = false
                scroll.followTailQueued = false
                scroll.followTailAnimated = false
                scroll.followTailForceLand = false
                if newPhase == .tracking || newPhase == .interacting {
                    // Explicit user touch owns the scroll; drop any deferred forced lift.
                    scroll.pendingForceCorrection = false
                }
                if newPhase != .idle {
                    scroll.pinGuard.reset()
                    cancelWidthReflow()
                }
                // A gesture can END stranded past the content (a shrink landed
                // mid-drag; the in-flight clamps all yield to the user). Once the
                // scroll view goes quiet there is no later geometry event to
                // catch it — clamp here or the viewport stays blank.
                if newPhase == .idle {
                    queuePinCorrection(force: scroll.pendingForceCorrection, scrollProxy: scrollProxy)
                    pageEarlier()  // self-gates too: trails the bounce's quiet
                }
            }
            .onScrollGeometryChange(for: TranscriptDistanceGeometry.self) { geo in
                // Unclamped raw distance; combined with measured `pad - boundary`
                // inside `TranscriptBottomDistance` so keyboard `nativeInsetOvercount`
                // never blocks re-sticking or spuriously breaks pin on rubber-banding.
                TranscriptDistanceGeometry(
                    distance: geo.contentSize.height - geo.visibleRect.maxY,
                    readingWidth: Self.quantizedReadingWidth(geo.containerSize.width))
            } action: { [scroll] old, new in
                scroll.distanceFromBottom = new.distance
                if handleReadingWidthIfChanged(new.readingWidth, scrollProxy: scrollProxy) {
                    return
                }
                let now = Date().timeIntervalSinceReferenceDate
                let update = TranscriptBottomDistance.evaluate(
                    previousRawDistance: old.distance,
                    rawDistance: new.distance,
                    padGlobalMaxY: padFrame,
                    boundaryGlobalY: scroll.pinBoundaryGlobalY,
                    scrollY: scroll.scrollY,
                    pinned: scroll.pinned,
                    userScrolling: scroll.userScrolling,
                    allowsPinReengagement: scroll.motion.allowsPinReengagement(
                        now: now, widthReflowUntil: scroll.widthReflowUntil))
                scroll.pinned = update.pinned
                if update.shouldQueueCorrection {
                    queuePinCorrection(scrollProxy: scrollProxy)
                }
                if scroll.showJump != update.showJump { scroll.showJump = update.showJump }
                if turns.atBottom != update.atBottom { turns.atBottom = update.atBottom }
            }
            .onChange(of: contentSignature(rows)) {
                scroll.pinGuard.reset()
                guard settled, hydrated else { return }
                guard isRightPanelInteractive else { return }
                // A page shown above: the reveal positions for it.
                guard !scroll.revealPending else { return }
                guard scroll.pinned else { return }
                let now = Date().timeIntervalSinceReferenceDate
                guard !scroll.isKeyboardTransitionActive(now: now),
                    !scroll.motion.blocksContentFollowing(now: now)
                else {
                    // The idle correction uses the latest geometry, coalescing
                    // all tokens that arrived while the user owned the scroll.
                    queuePinCorrection(scrollProxy: scrollProxy)
                    return
                }
                queueFollowTail(animated: !reduceMotion, scrollProxy: scrollProxy)
            }
            .onChange(of: isRightPanelInteractive) { _, interactive in
                if interactive {
                    scroll.pinGuard.reset()
                    queuePinCorrection(force: scroll.pendingForceCorrection, scrollProxy: scrollProxy)
                } else {
                    cancelWidthReflow()
                    scroll.correctionGeneration &+= 1
                    scroll.correctionScheduled = false
                    scroll.pinCorrectionQueued = false
                    scroll.pinCorrectionForce = false
                    scroll.followTailQueued = false
                    scroll.followTailAnimated = false
                    scroll.followTailForceLand = false
                    scroll.pageEarlierQueued = false
                }
            }
            .overlay(alignment: .top) {
                // Compact phone has a translucent floating nav bar (~98pt) so it
                // needs a taller dissolve; tablet/Duo center canvases either have
                // a self-owned header stacked above or run frameless and only need
                // a thin top-edge dissolve; glass-panel sessions clip cleanly under
                // RightPanelHeader with no opaque fog.
                if !hostedInGlassPanel {
                    let isTabletCanvas = tabletShell != nil && shellTier.isTabletShell
                    if isTabletCanvas {
                        LinearGradient(
                            stops: [
                                .init(color: Theme.bg, location: 0),
                                .init(color: Theme.bg.opacity(0.45), location: 0.4),
                                .init(color: Theme.bg.opacity(0), location: 1),
                            ],
                            startPoint: .top, endPoint: .bottom
                        )
                        .frame(height: 24)
                        .ignoresSafeArea(edges: .top)
                        .allowsHitTesting(false)
                    } else {
                        LinearGradient(
                            stops: [
                                .init(color: Theme.bg, location: 0),
                                .init(color: Theme.bg.opacity(0.85), location: 0.45),
                                .init(color: Theme.bg.opacity(0), location: 1),
                            ],
                            startPoint: .top, endPoint: .bottom
                        )
                        .frame(height: 130)
                        .ignoresSafeArea(edges: .top)
                        .allowsHitTesting(false)
                    }
                }
            }
            .overlay(alignment: .trailing) {
                // Revealed with the transcript: it indexes rows being settled.
                if rounds.count > 1, settled {
                    TurnScrubber(rounds: rounds, tracker: turns) { jumpToRound($0) }
                        .transition(.opacity)
                }
            }
            // The bottom dissolve lives on SessionView's composer inset (one
            // continuous gradient from above the status strip to the physical
            // bottom edge) — a second ramp here would double-darken the rows
            // right where they slide under the glass.
            .overlay(alignment: .bottomTrailing) {
                // Jump-to-bottom floats ABOVE the fades. A child view so only IT
                // observes the show flag — the transcript body stays out of the
                // per-frame scroll path.
                JumpToBottomButton(scroll: scroll) {
                    revealTask?.cancel()
                    revealTask = nil
                    scroll.pinned = true
                    if scroll.showJump { scroll.showJump = false }
                    if !turns.atBottom { turns.atBottom = true }
                    scroll.clearPendingPageReveal()
                    scroll.pinGuard.reset()
                    scroll.animatingUntil = 0
                    followTail(
                        rows: transcriptRows(), scrollProxy: scrollProxy,
                        animated: !reduceMotion, forceLand: true)
                }
                .padding(.trailing, 16)
            }
            .onDisappear {
                hydrationTask?.cancel()
                hydrationTask = nil
                skeletonDelayTask?.cancel()
                skeletonDelayTask = nil
                revealTask?.cancel()
                revealTask = nil
                cancelWidthReflow()
                scroll.correctionGeneration &+= 1
                scroll.correctionScheduled = false
                scroll.pinCorrectionQueued = false
                scroll.pinCorrectionForce = false
                scroll.followTailQueued = false
                scroll.followTailAnimated = false
                scroll.followTailForceLand = false
                scroll.pageEarlierQueued = false
                scroll.pendingForceCorrection = false
                scroll.clearPendingPageReveal()
                scroll.pinGuard.reset()
                scroll.requestCorrection = {}
                scroll.requestScrollToBottom = {}
                scroll.padSignal.notify()
            }
        }
    }

    /// Whether transitioning from empty rows to non-empty rows should hide the
    /// transcript (`settled = false`) for cold-snapshot settling. Never hides
    /// an already-settled empty session receiving the user's first message.
    nonisolated static func shouldHideForInitialHydration(
        wasSettled: Bool,
        hasPendingSends: Bool,
        isLocalSend: Bool,
        rowCount: Int
    ) -> Bool {
        if hasPendingSends || isLocalSend { return false }
        if wasSettled && rowCount <= 1 { return false }
        return true
    }

    /// Keeps `showJump` and `turns.atBottom` synced with measured bottom
    /// distance when pad or viewport-bottom geometry updates outside a scroll.
    private func refreshBottomIndicators() {
        let effective = scroll.effectiveDistanceFromBottom(owner: padOwner)
        let show = !scroll.pinned && effective > Self.jumpThreshold
        if scroll.showJump != show { scroll.showJump = show }
        let atBottom = scroll.pinned || effective <= Self.stickThreshold
        if turns.atBottom != atBottom { turns.atBottom = atBottom }
    }

    /// Re-pins and moves to the newly sent message, including when unpinned,
    /// across multiple loaded pages, or with the keyboard raised.
    private func handleScrollToBottomAfterSend(scrollProxy: ScrollViewProxy) {
        revealTask?.cancel()
        revealTask = nil
        scroll.lastHandledLocalSendSequence = store.localSendSequence
        scroll.pinned = true
        if scroll.showJump { scroll.showJump = false }
        if !turns.atBottom { turns.atBottom = true }
        scroll.clearPendingPageReveal()
        scroll.animatingUntil = 0
        scroll.pinGuard.reset()
        scroll.pendingForceCorrection = true
        guard settled else { return }
        queueFollowTail(animated: !reduceMotion, forceLand: true, scrollProxy: scrollProxy)
    }

    /// Coalesces synchronous `.onChange` tail-follow triggers (`localSendSequence`,
    /// `allRows.isEmpty`, and `contentSignature`) into at most one next-turn
    /// `followTail()` pass after SwiftUI commits newly inserted `ForEach` rows.
    private func queueFollowTail(animated: Bool, forceLand: Bool = false, scrollProxy: ScrollViewProxy) {
        guard isRightPanelInteractive else {
            if forceLand { scroll.pendingForceCorrection = true }
            return
        }
        if animated { scroll.followTailAnimated = true }
        if forceLand {
            scroll.followTailForceLand = true
            scroll.pendingForceCorrection = true
        }
        guard !scroll.followTailQueued else { return }
        scroll.followTailQueued = true
        let generation = scroll.correctionGeneration
        Task { @MainActor in
            guard !Task.isCancelled, generation == scroll.correctionGeneration else { return }
            let runAnimated = scroll.followTailAnimated
            let runForceLand = scroll.followTailForceLand
            scroll.followTailQueued = false
            scroll.followTailAnimated = false
            scroll.followTailForceLand = false
            guard settled, hydrated, scroll.pinned, !scroll.userScrolling, isRightPanelInteractive else { return }
            let rows = transcriptRows()
            guard !rows.isEmpty else { return }
            followTail(rows: rows, scrollProxy: scrollProxy, animated: runAnimated, forceLand: runForceLand)
        }
    }

    /// Defers near-top scroll-geometry `pageEarlier()` checks off the active
    /// `onScrollGeometryChange` pass so `@State shownFrom` never mutates inside
    /// a geometry callback.
    private func queuePageEarlier() {
        guard !scroll.pageEarlierQueued else { return }
        scroll.pageEarlierQueued = true
        Task { @MainActor in
            scroll.pageEarlierQueued = false
            pageEarlier()
        }
    }

    /// Safe tail-following replacement for `scrollTo(edge: .bottom)`:
    /// - When the current tail row's pad frame is measured and within 1 viewport
    ///   above or below the boundary (or overshot past it), scrolls incrementally
    ///   by measured error `max(0, scrollY + error)`. Only animates large hops
    ///   when no animation is already running so streaming bursts never starve
    ///   `correctPin()`.
    /// - When the tail pad is unmeasured (`nil`) or more than 1 viewport below,
    ///   resets `scrollPosition` and jumps to `lastId` via both `scrollPosition`
    ///   and `scrollProxy`, then schedules a measured correction to close any
    ///   `nativeInsetOvercount` gap.
    private func followTail(
        rows: [TranscriptRow],
        scrollProxy: ScrollViewProxy,
        animated: Bool,
        forceLand: Bool = false
    ) {
        guard let lastId = rows.last?.id else { return }
        let boundary = scroll.pinBoundaryGlobalY
        if let pad = padFrame(for: lastId), boundary > 0 {
            let error = pad - boundary
            if abs(error) <= TranscriptPinGuard.errorTolerance || (error < 0 && scroll.scrollY <= 0.5) {
                if forceLand {
                    queuePinCorrection(force: true, scrollProxy: scrollProxy)
                }
                return
            }
            if scroll.viewportHeight <= 0 || error <= scroll.viewportHeight {
                let targetY = max(0, scroll.scrollY + error)
                let now = Date().timeIntervalSinceReferenceDate
                if animated, abs(error) > TranscriptPinGuard.animatedErrorThreshold, now >= scroll.animatingUntil {
                    scroll.animatingUntil = now + 0.35
                    withAnimation(.spring(duration: 0.3)) {
                        scrollPosition.scrollTo(y: targetY)
                    }
                    scheduleCorrection(after: 0.36, force: forceLand, scrollProxy: scrollProxy)
                } else {
                    scrollPosition.scrollTo(y: targetY)
                    queuePinCorrection(force: forceLand, scrollProxy: scrollProxy)
                }
                return
            }
        }
        scroll.animatingUntil = 0
        jumpToBottomRow(id: lastId, scrollProxy: scrollProxy)
        scheduleCorrection(after: 0.08, force: forceLand, scrollProxy: scrollProxy)
    }

    /// One trailing correction, invalidated by the next touch or view exit.
    /// Re-checking the gate on wake also handles geometry that arrives after
    /// the idle phase callback, without clamping an unfinished rubber-band.
    /// Preserves `pendingForceCorrection` so forced keyboard/send corrections
    /// are never silently downgraded to non-forced retries.
    private func scheduleCorrection(
        after delay: TimeInterval,
        force: Bool = false,
        scrollProxy: ScrollViewProxy
    ) {
        if force { scroll.pendingForceCorrection = true }
        guard !scroll.correctionScheduled else { return }
        scroll.correctionScheduled = true
        let generation = scroll.correctionGeneration
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(max(0.01, delay)))
            guard !Task.isCancelled, generation == scroll.correctionGeneration else { return }
            scroll.correctionScheduled = false
            let forced = scroll.pendingForceCorrection
            correctPin(force: forced, scrollProxy: scrollProxy)
        }
    }

    /// Coalesces synchronous geometry and scroll-phase callbacks into at most
    /// one `correctPin()` pass on the next main-actor turn so `@State
    /// scrollPosition` is never mutated synchronously inside an active
    /// AttributeGraph layout pass.
    private func queuePinCorrection(force: Bool = false, scrollProxy: ScrollViewProxy) {
        guard isRightPanelInteractive else {
            if force { scroll.pendingForceCorrection = true }
            return
        }
        // Until reveal, `settleToBottom()` owns scroll positioning; avoid
        // firing a competing `correctPin()` on the same layout pass.
        guard force || settled else { return }
        if force {
            scroll.pinCorrectionForce = true
            scroll.pendingForceCorrection = true
        }
        guard !scroll.pinCorrectionQueued else { return }
        scroll.pinCorrectionQueued = true
        let generation = scroll.correctionGeneration
        Task { @MainActor in
            guard !Task.isCancelled, generation == scroll.correctionGeneration else { return }
            let forced = scroll.pinCorrectionForce || scroll.pendingForceCorrection
            scroll.pinCorrectionQueued = false
            scroll.pinCorrectionForce = false
            correctPin(force: forced, scrollProxy: scrollProxy)
        }
    }

    /// Measured re-pin. On-screen GLOBAL frames don't lie when the keyboard is
    /// up: nudge the offset by the measured gap between the bottom pad and the
    /// active bottom boundary (`pinBoundaryGlobalY`). Decisions route through
    /// `TranscriptPinGuard` so missing boundaries, clamped offsets, or
    /// oscillating estimates can never feed a layout loop.
    private func correctPin(force: Bool = false, scrollProxy: ScrollViewProxy) {
        let effectiveForce = force || scroll.pendingForceCorrection
        guard isRightPanelInteractive else {
            if effectiveForce { scroll.pendingForceCorrection = true }
            return
        }
        guard !scroll.motion.isMoving else {
            if effectiveForce { scroll.pendingForceCorrection = true }
            return
        }
        let now = Date().timeIntervalSinceReferenceDate
        if scroll.motion.blocksPositioning(now: now) {
            if effectiveForce { scroll.pendingForceCorrection = true }
            scheduleCorrection(after: scroll.motion.quietUntil - now, force: effectiveForce, scrollProxy: scrollProxy)
            return
        }
        guard effectiveForce || now >= scroll.widthReflowUntil else { return }
        guard effectiveForce || !scroll.isKeyboardTransitionActive(now: now) else { return }
        guard now >= scroll.animatingUntil else {
            if effectiveForce { scroll.pendingForceCorrection = true }
            scheduleCorrection(after: scroll.animatingUntil - now, force: effectiveForce, scrollProxy: scrollProxy)
            return
        }
        // While the composer boundary is mid-flight (card morph, panel swap)
        // nothing corrects — chasing a moving target was the stutter.
        // Trail instead: skip now, re-check after the boundary goes quiet.
        if !effectiveForce, now - scroll.insetTopChangedAt < 0.12 {
            scheduleCorrection(after: 0.15, force: false, scrollProxy: scrollProxy)
            return
        }
        scroll.pendingForceCorrection = false
        scroll.motion.didSettle()
        let rows = transcriptRows()
        let lastRowId = rows.last?.id
        let snapshot = TranscriptPinSnapshot(
            pinned: scroll.pinned,
            settled: settled,
            padGlobalMaxY: padFrame(for: lastRowId),
            boundaryGlobalY: scroll.pinBoundaryGlobalY,
            scrollY: scroll.scrollY,
            viewportHeight: scroll.viewportHeight,
            lastRowId: lastRowId,
            strandedPastBottom: scroll.distanceFromBottom < -1)
        switch scroll.pinGuard.evaluate(snapshot, now: now, force: effectiveForce) {
        case .none:
            return
        case .jumpToBottomRow(let rowId):
            jumpToBottomRow(id: rowId, scrollProxy: scrollProxy)
        case .scrollAnimated(let targetY):
            if reduceMotion {
                scrollPosition.scrollTo(y: targetY)
            } else {
                scroll.animatingUntil = now + 0.35
                withAnimation(.spring(duration: 0.3)) {
                    scrollPosition.scrollTo(y: targetY)
                }
            }
        case .scrollImmediate(let targetY):
            if scroll.scrollY < -1 {
                scrollPosition = ScrollPosition(idType: String.self)
            }
            scrollPosition.scrollTo(y: targetY)
        }
    }

    /// Effective text-wrapping column width quantized to 0.5pt so sub-pixel
    /// jitter never triggers reflow stabilization.
    private static func quantizedReadingWidth(_ containerWidth: CGFloat) -> CGFloat {
        guard containerWidth.isFinite, containerWidth > 0 else { return 0 }
        return min((containerWidth * 2).rounded() / 2, Self.maxContentWidth)
    }

    /// Cancels any active width-reflow stabilization (for example when the user
    /// touches the transcript or the view disappears).
    private func cancelWidthReflow() {
        widthReflowTask?.cancel()
        widthReflowTask = nil
        scroll.widthReflowGeneration &+= 1
        scroll.widthReflowUntil = 0
        scroll.widthAnchorId = nil
    }

    /// Detects reading-column width changes (e.g. toggling a docked sidebar or
    /// rotating) and runs a dedicated stabilization pass so:
    /// - Pinned chats converge cleanly back to the exact bottom without firing
    ///   mid-reflow springs or stranding on stale pad coordinates.
    /// - Unpinned readers stay anchored on the top visible message across
    ///   both narrowing and widening instead of jumping across the transcript.
    ///
    /// Returns true when a width change was handled and the caller should skip
    /// its immediate `correctPin()` for this mid-reflow frame.
    private func handleReadingWidthIfChanged(_ nextWidth: CGFloat, scrollProxy: ScrollViewProxy) -> Bool {
        guard nextWidth > 0 else { return false }
        let previousWidth = scroll.readingWidth
        if previousWidth <= 0 {
            scroll.readingWidth = nextWidth
            return false
        }
        guard abs(nextWidth - previousWidth) > 1 else { return false }
        scroll.readingWidth = nextWidth

        guard settled, hydrated, !scroll.userScrolling, isRightPanelInteractive else {
            return false
        }
        if !scroll.motion.isMoving {
            scroll.motion.didSettle()
        }

        let now = Date().timeIntervalSinceReferenceDate
        let wasPinned = scroll.pinned
        let allRows = transcriptRows()
        let shown = shownRows(allRows, from: shownStart(of: allRows))
        let anchorId: String? =
            if wasPinned {
                nil
            } else if now < scroll.widthReflowUntil, let existing = scroll.widthAnchorId {
                existing
            } else {
                Self.topmostVisibleRowId(
                    visibleIds: scroll.visibleRowIds,
                    in: shown.lazy.map(\.id),
                    fallbackRoundRowId: turns.current.flatMap { ix in
                        let rounds = allRounds
                        return rounds.indices.contains(ix) ? rounds[ix].rowId : nil
                    })
            }

        widthReflowTask?.cancel()
        scroll.widthReflowGeneration &+= 1
        let generation = scroll.widthReflowGeneration
        scroll.widthReflowUntil = now + 0.35
        scroll.animatingUntil = 0
        scroll.widthAnchorId = anchorId

        if wasPinned {
            if let lastId = shown.last?.id {
                jumpToBottomRow(id: lastId, scrollProxy: scrollProxy)
            }
            widthReflowTask = Task { @MainActor in
                // Check after 1 display frame (16ms) so late row-height changes
                // converge invisibly without a multi-frame stall.
                try? await Task.sleep(for: .milliseconds(16))
                var cleanTicks = 0
                for _ in 0..<12 {
                    guard !Task.isCancelled, generation == scroll.widthReflowGeneration else { return }
                    guard scroll.pinned, !scroll.userScrolling, !scroll.isKeyboardTransitionActive() else { break }
                    if !scroll.motion.isMoving {
                        let boundary = scroll.pinBoundaryGlobalY
                        let lastId = transcriptRows().last?.id
                        if let pad = padFrame(for: lastId), boundary > 0 {
                            let error = pad - boundary
                            if abs(error) < 1.5 || (error < 0 && scroll.scrollY <= 0.5) {
                                cleanTicks += 1
                                if cleanTicks >= 2 { break }
                            } else {
                                cleanTicks = 0
                                if error > 200, let lastId {
                                    jumpToBottomRow(id: lastId, scrollProxy: scrollProxy)
                                    try? await Task.sleep(for: .milliseconds(24))
                                    continue
                                }
                                scrollPosition.scrollTo(y: max(0, scroll.scrollY + error))
                            }
                        } else if let lastId {
                            cleanTicks = 0
                            jumpToBottomRow(id: lastId, scrollProxy: scrollProxy)
                            try? await Task.sleep(for: .milliseconds(24))
                            continue
                        }
                    }
                    try? await Task.sleep(for: .milliseconds(24))
                }
                guard !Task.isCancelled, generation == scroll.widthReflowGeneration else { return }
                scroll.widthReflowUntil = 0
                scroll.widthAnchorId = nil
                widthReflowTask = nil
                scroll.pinGuard.reset()
                correctPin(scrollProxy: scrollProxy)
            }
        } else if let anchorId {
            scrollPosition.scrollTo(id: anchorId, anchor: .top)
            scrollProxy.scrollTo(anchorId, anchor: .top)
            widthReflowTask = Task { @MainActor in
                for delayMs in [48, 120, 200] {
                    try? await Task.sleep(for: .milliseconds(delayMs))
                    guard !Task.isCancelled, generation == scroll.widthReflowGeneration else { return }
                    guard !scroll.pinned, !scroll.userScrolling else { break }
                    scrollProxy.scrollTo(anchorId, anchor: .top)
                }
                guard !Task.isCancelled, generation == scroll.widthReflowGeneration else { return }
                scroll.widthReflowUntil = 0
                scroll.widthAnchorId = nil
                widthReflowTask = nil
                // If widening shrank content past the viewport end, clamp without re-pinning.
                let effective = scroll.effectiveDistanceFromBottom(owner: padOwner)
                if scroll.distanceFromBottom < -1 || (effective < -1 && scroll.scrollY > 0.5) {
                    scroll.pinGuard.reset()
                    correctPin(scrollProxy: scrollProxy)
                }
            }
        } else {
            scroll.widthReflowUntil = 0
            return false
        }
        return true
    }

    /// Resolves the topmost visible row id in strict document order because
    /// iOS's `onScrollTargetVisibilityChange` does not guarantee sorted order.
    static func topmostVisibleRowId<S: Sequence>(
        visibleIds: [String], in rowIds: S, fallbackRoundRowId: String? = nil
    ) -> String? where S.Element == String {
        if !visibleIds.isEmpty {
            let set = Set(visibleIds)
            if let match = rowIds.first(where: { set.contains($0) }) {
                return match
            }
        }
        return fallbackRoundRowId
    }

    /// The rendered rows: the store's cached build with closed toggles
    /// folded away and open work runs capped to their last tool calls. Every
    /// index into the transcript (window floor, rounds, jumps) is into this
    /// array.
    private func transcriptRows() -> [TranscriptRow] {
        store.transcriptCache.rows(
            revision: store.revision, entries: store.entries,
            pendingSends: store.pendingSends, togglePins: togglePins, revealedRuns: toolOverflow,
            memoryCards: memoryCards, planCalls: planCalls)
    }

    /// Index of the first shown row: the first of `shownFrom`'s entry, or 0
    /// once that entry is gone (a rewind).
    private func shownStart(of rows: [TranscriptRow]) -> Int {
        guard let shownFrom else { return 0 }
        return rows.firstIndex { $0.entryId == shownFrom } ?? 0
    }

    /// The rows from `floor` on. The first keeps a first row's gap while the
    /// page above it waits: that page landing must not move it (a reveal
    /// holds the row's content, not its gap).
    private func shownRows(_ rows: [TranscriptRow], from floor: Int) -> [TranscriptRow] {
        guard floor > 0, floor < rows.count else { return rows }
        var shown = Array(rows[floor...])
        shown[0].topGap = TranscriptRowBuilder.firstGap
        return shown
    }

    /// Pins the shown rows' start at the first entries this view renders.
    private func fixWindow() {
        guard shownFrom == nil else { return }
        shownFrom = store.entries.first?.id
    }

    /// Pages toward the start. Near the top it asks the store for the page
    /// above (read and parsed off the main thread while the reader keeps
    /// scrolling); once that page has landed and the scroll rests, it shows
    /// it. `now`: the loader was tapped — the scroll is the reader's to give.
    ///
    /// The reveal holds the reader's place: the bottom scroll anchor doesn't
    /// (it keeps the top offset, which would show the new page). The
    /// content-height handler moves the offset by the page's height once it
    /// lays out — by offset, not by row: the rows on screen are realized and
    /// stay so, and the page above stays estimated — and `settleReveal` takes
    /// out what the page's rows near the screen measure differently.
    private func pageEarlier(now: Bool = false) {
        guard settled, hydrated, !scroll.revealPending else { return }
        guard now || scroll.scrollY < scroll.viewportHeight * Self.earlierPrefetchViewports else { return }
        let rows = transcriptRows()
        let floor = shownStart(of: rows)
        guard floor > 0 else {
            store.loadEarlier()
            return
        }
        guard floor < rows.count, let firstRow = rows.first else { return }
        // Require the loader to be realized (or tapped) before inserting rows
        // above so a pinned long session never thrashes LazyVStack unnecessarily.
        let pinnedReveal = scroll.pinned
        guard now || scroll.loaderMaxY != nil else { return }
        if !now {
            let clock = Date().timeIntervalSinceReferenceDate
            guard !scroll.isKeyboardTransitionActive(now: clock), !scroll.motion.isMoving else { return }
            if scroll.motion.blocksPositioning(now: clock) {
                schedulePaging(after: scroll.motion.quietUntil - clock)
                return
            }
        }
        scroll.revealGeneration &+= 1
        let generation = scroll.revealGeneration
        scroll.pendingPageReveal = PendingPageReveal(
            generation: generation,
            pinnedToBottom: pinnedReveal,
            baseScrollY: scroll.scrollY,
            baseContentHeight: scroll.contentHeight,
            expectedFirstRowId: firstRow.id,
            addedRowCount: floor)
        if pinnedReveal {
            // Pinned reveals stay glued to the bottom without top-row anchoring
            // or `scrollY + ΔH` offset arithmetic.
            scroll.revealAnchorId = nil
            scroll.revealAnchorSeen = nil
            scroll.revealTarget = nil
        } else if let anchorY = scroll.loaderMaxY {
            scroll.revealAnchorId = rows[floor].id
            scroll.revealAnchorY = anchorY + TranscriptRowBuilder.firstGap
            scroll.revealAnchorSeen = nil
            scroll.revealTarget = scroll.scrollY
            // Long enough for the offset jump to land on a slow layout; each
            // landing extends it (`settleReveal`).
            scroll.revealSettleUntil = Date().timeIntervalSinceReferenceDate + 1.5
        }
        shownFrom = firstRow.entryId
        // A page that leaves the content's height as it was (a row exactly
        // the loader's height) must not leave the handler armed.
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(500))
            if generation == scroll.revealGeneration,
                scroll.pendingPageReveal?.generation == generation
            {
                scroll.pendingPageReveal = nil
            }
        }
    }

    /// A reveal's scroll, once per target.
    private func revealScroll(to y: CGFloat) {
        if let target = scroll.revealTarget, abs(target - y) <= 0.5 { return }
        scroll.revealTarget = y
        scrollPosition.scrollTo(y: y)
    }

    /// Checks the anchor once the current layout pass has reported both its
    /// row and the offset: within a pass the two arrive in either order.
    private func queueRevealSettle() {
        guard !scroll.revealSettleQueued else { return }
        scroll.revealSettleQueued = true
        Task { @MainActor in
            scroll.revealSettleQueued = false
            settleReveal()
        }
    }

    /// The rows of a shown page near the screen measure as they realize, and
    /// the scroll view keeps its offset while they do — moving the reader by
    /// however far their estimated heights were off. So once the offset jump
    /// has landed, the anchor row goes back to where it was on screen. Only a
    /// landed layout with the row on screen counts: a pass mid-insertion
    /// places it by other estimates. A touch ends it.
    private func settleReveal() {
        guard scroll.revealAnchorId != nil, !scroll.revealPending else { return }
        let now = Date().timeIntervalSinceReferenceDate
        guard now < scroll.revealSettleUntil, !scroll.userScrolling else {
            scroll.revealAnchorId = nil
            return
        }
        let boundary = scroll.pinBoundaryGlobalY
        guard let target = scroll.revealTarget, abs(scroll.scrollY - target) <= 0.5,
            let seen = scroll.revealAnchorSeen, seen > 0,
            boundary <= 0 || seen < boundary
        else { return }
        scroll.revealSettleUntil = max(scroll.revealSettleUntil, now + 0.5)
        let error = seen - scroll.revealAnchorY
        guard abs(error) > 0.5 else { return }
        revealScroll(to: scroll.scrollY + error)
    }

    /// One trailing paging check after a bounce's quiet window; the next
    /// touch invalidates it, like `scheduleCorrection`.
    private func schedulePaging(after delay: TimeInterval) {
        let generation = scroll.correctionGeneration
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(max(0.01, delay)))
            guard !Task.isCancelled, generation == scroll.correctionGeneration else { return }
            pageEarlier()
        }
    }

    /// Puts a round's prompt at the top. Takes the scroll from the pin (a
    /// pinned feed would be pulled straight back to the tail), and glides
    /// only short hops: an animated scroll renders every row it passes.
    private func jumpToRound(_ index: Int) {
        let rows = transcriptRows()
        let rounds = allRounds
        guard rounds.indices.contains(index) else { return }
        let target = rounds[index]
        let fromRow =
            turns.current.flatMap { rounds.indices.contains($0) ? rounds[$0].rowIndex : nil }
            ?? rows.count
        scroll.pinned = false
        turns.set(index)
        // The jump positions by id; a page reveal's offset shift would undo it.
        scroll.clearPendingPageReveal()
        scroll.turnJump &+= 1
        guard let targetRow = target.rowIndex else {
            // Above the loaded window: read it down to the prompt, and land
            // once its rows are in (`landPendingRound`).
            pendingRound = target.rowId
            if let messageIndex = target.messageIndex { store.loadEarlier(through: messageIndex) }
            return
        }
        pendingRound = nil
        let floor = shownStart(of: rows)
        if targetRow < floor {
            // In a page that landed but isn't shown yet: show it (same update
            // as the scroll, so the id resolves against the new rows).
            shownFrom = rows.first?.entryId
        }
        let glide = !reduceMotion && targetRow >= floor && abs(targetRow - fromRow) <= 40
        scroll.animatingUntil = Date().timeIntervalSinceReferenceDate + (glide ? 0.4 : 0)
        if glide {
            withAnimation(.smooth(duration: 0.3)) {
                scrollPosition.scrollTo(id: target.rowId, anchor: .top)
            }
        } else {
            scrollPosition.scrollTo(id: target.rowId, anchor: .top)
        }
        // A glide aims at the lazy stack's ESTIMATED offset for rows it hasn't
        // measured, and a fast scrub retargets mid-flight — either can leave
        // it rounds short. Once motion ends, land the latest target by id.
        let jump = scroll.turnJump
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(glide ? 380 : 120))
            guard jump == scroll.turnJump, !scroll.userScrolling else { return }
            scrollPosition.scrollTo(id: target.rowId, anchor: .top)
        }
    }

    /// Lands on the requested entry once its rows are in: reads the window
    /// down to it first when it is above. When the view is still unsettled,
    /// `settleToBottom` hands off directly to `settleInitialReveal` while hidden
    /// so there is no visible flash of the bottom before jumping.
    private func landReveal(scrollProxy: ScrollViewProxy) {
        guard let reveal = revealEntry, revealed != reveal else { return }
        let rows = transcriptRows()
        guard let row = rows.first(where: { $0.entryId == reveal.entryId }) else {
            if let index = store.messageIndex(of: reveal.entryId) { store.loadEarlier(through: index) }
            return
        }
        // Let the initial hidden settle land directly on the target row without
        // fading in at the bottom first.
        guard settled else { return }
        revealed = reveal
        if let ix = rows.firstIndex(where: { $0.id == row.id }), ix < shownStart(of: rows) {
            shownFrom = rows.first?.entryId
        }
        scroll.pinned = false
        scroll.clearPendingPageReveal()
        scroll.turnJump &+= 1
        let jump = scroll.turnJump
        scrollPosition = ScrollPosition(idType: String.self)
        scrollPosition.scrollTo(id: row.id, anchor: .top)
        scrollProxy.scrollTo(row.id, anchor: .top)
        scheduleRevealReaffirm(rowId: row.id, jump: jump, scrollProxy: scrollProxy)
    }

    private func scheduleRevealReaffirm(rowId: String, jump: UInt64, scrollProxy: ScrollViewProxy) {
        revealTask?.cancel()
        revealTask = Task { @MainActor in
            // Estimated heights above the target row settle: land again by id.
            try? await Task.sleep(for: .milliseconds(150))
            guard !Task.isCancelled, jump == scroll.turnJump, !scroll.userScrolling, !scroll.pinned else { return }
            scrollPosition.scrollTo(id: rowId, anchor: .top)
            scrollProxy.scrollTo(rowId, anchor: .top)
            revealTask = nil
        }
    }

    /// Lands directly on an initial `revealEntry` (saved scroll anchor or
    /// search hit) while the transcript is still hidden (`settled == false`),
    /// avoiding a bottom-then-jump visual flash on open.
    private func settleInitialReveal(_ reveal: TranscriptReveal, scrollProxy: ScrollViewProxy) async -> Bool {
        var targetRow = transcriptRows().first(where: { $0.entryId == reveal.entryId })
        if targetRow == nil, let index = store.messageIndex(of: reveal.entryId) {
            store.loadEarlier(through: index)
            for _ in 0..<20 {
                guard !Task.isCancelled else { return false }
                try? await Task.sleep(for: .milliseconds(25))
                if let found = transcriptRows().first(where: { $0.entryId == reveal.entryId }) {
                    targetRow = found
                    break
                }
            }
        }
        guard let row = targetRow, !Task.isCancelled else { return false }
        let rows = transcriptRows()
        if let ix = rows.firstIndex(where: { $0.id == row.id }), ix < shownStart(of: rows) {
            shownFrom = rows.first?.entryId
        }
        revealed = reveal
        scroll.pinned = false
        scroll.clearPendingPageReveal()
        scroll.turnJump &+= 1
        let jump = scroll.turnJump
        scrollPosition = ScrollPosition(idType: String.self)
        scrollPosition.scrollTo(id: row.id, anchor: .top)
        scrollProxy.scrollTo(row.id, anchor: .top)
        try? await Task.sleep(for: .milliseconds(32))
        guard !Task.isCancelled else { return false }
        if jump == scroll.turnJump, !scroll.userScrolling, !scroll.pinned {
            scrollPosition.scrollTo(id: row.id, anchor: .top)
            scrollProxy.scrollTo(row.id, anchor: .top)
        }
        scheduleRevealReaffirm(rowId: row.id, jump: jump, scrollProxy: scrollProxy)
        return true
    }

    /// The rounds above the store's window, then the loaded ones — the same
    /// rounds in the same order as pages load, so an index keeps its round.
    /// Read after `transcriptRows()`, which rebuilds the loaded ones.
    private var allRounds: [TranscriptRound] {
        store.earlierRounds + store.transcriptCache.rounds
    }

    /// Finishes a jump to a round above the window once its rows are in.
    /// Returns whether it did.
    private func landPendingRound() -> Bool {
        guard let pendingRound,
            let index = allRounds.firstIndex(where: { $0.rowId == pendingRound }),
            allRounds[index].rowIndex != nil
        else { return false }
        jumpToRound(index)
        return true
    }

    /// The bottom pad's measured global maxY, if THIS view reported a finite
    /// value since the last invalidation (including `<= 0` when overshot above
    /// the viewport top).
    private var padFrame: CGFloat? {
        guard scroll.padOwner == padOwner, let pad = scroll.padGlobalMaxY, pad.isFinite else { return nil }
        return pad
    }

    /// The bottom pad's measured global maxY only when it belongs to `lastRowId`
    /// (or the empty-transcript probe when `lastRowId == nil`), so a brand-new
    /// tail row never mistakes the previous row's coordinate for its own.
    private func padFrame(for lastRowId: String?) -> CGFloat? {
        guard let pad = padFrame else { return nil }
        let expected = lastRowId ?? Self.emptyPadRowId
        guard scroll.padRowId == expected else { return nil }
        return pad
    }

    /// Places the LAST ROW at the viewport's bottom by id using both
    /// `ScrollPosition` (reset to `idType: String.self`) and `ScrollViewProxy`,
    /// avoiding `scrollTo(edge: .bottom)`'s keyboard overcount and estimated-
    /// height blank overshoot.
    ///
    /// When measured content already fits inside the scroll container
    /// (`contentFitsInViewport`), `.defaultScrollAnchor(.bottom, for: .alignment)`
    /// aligns the stack at `scrollY == 0` via top `contentInset`. Calling
    /// `scrollTo(id:anchor:.bottom)` in that regime can double-apply the top
    /// alignment inset (`contentOffset.y = -2 * topInset`) and throw the row
    /// below the viewport, so short transcripts stay at `y == 0` instead.
    private func jumpToBottomRow(id rowId: String? = nil, scrollProxy: ScrollViewProxy) {
        let targetId = rowId ?? transcriptRows().last?.id
        guard let targetId else {
            scrollPosition = ScrollPosition(idType: String.self)
            scrollPosition.scrollTo(y: 0)
            return
        }
        if scroll.contentFitsInViewport {
            if abs(scroll.scrollY) > 0.5 {
                scrollPosition = ScrollPosition(idType: String.self)
                scrollPosition.scrollTo(y: 0)
            }
            return
        }
        scrollPosition = ScrollPosition(idType: String.self)
        scrollPosition.scrollTo(id: targetId, anchor: .bottom)
        scrollProxy.scrollTo(targetId, anchor: .bottom)
    }

    /// Hold the bottom until the MEASURED pin is right, then reveal.
    private func settleToBottom(scrollProxy: ScrollViewProxy) async {
        // Defer skeleton overlay on already-hydrated transcripts so warm topic
        // switches settling within a couple frames never flash TranscriptSkeleton.
        if !showSkeleton {
            skeletonDelayTask?.cancel()
            skeletonDelayTask = Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(100))
                guard !Task.isCancelled, !settled else { return }
                showSkeleton = true
            }
        }
        if let reveal = revealEntry, revealed != reveal {
            let landed = await settleInitialReveal(reveal, scrollProxy: scrollProxy)
            guard !Task.isCancelled else { return }
            if landed {
                scroll.lastSettleAttempts = 1
                finishSettle(runPinCorrection: false, scrollProxy: scrollProxy)
                return
            }
        }
        var attempts = 0
        for attempt in 0..<60 {
            attempts = attempt + 1
            guard !Task.isCancelled, scroll.pinned, !scroll.userScrolling else { break }
            guard isRightPanelInteractive else { break }
            // Don't chase targets through a keyboard transition — the edge
            // math lies there and the budget burns on garbage jumps. The
            // didShow correction handles that endpoint; just wait it out.
            let now = Date().timeIntervalSinceReferenceDate
            if scroll.isKeyboardTransitionActive(now: now)
                || scroll.motion.blocksPositioning(now: now)
            {
                try? await Task.sleep(nanoseconds: 50_000_000)
                continue
            }
            let lastId = transcriptRows().last?.id
            let boundary = scroll.pinBoundaryGlobalY
            if let pad = padFrame(for: lastId), boundary > 0 {
                let error = pad - boundary
                // Near-pinned (or a short transcript resting at y == 0 above
                // the bottom boundary) is converged — correctPin's trailing
                // nudges close the last few points invisibly, while every
                // extra tick spent here delays warm topic reveal.
                if abs(error) < 24 || (error < 0 && scroll.scrollY <= 0.5) { break }
                if scroll.viewportHeight > 0, error > scroll.viewportHeight {
                    // Off by more than a screen below the boundary: jump by
                    // row id so the lazy stack doesn't lay out every row in between.
                    jumpToBottomRow(id: lastId, scrollProxy: scrollProxy)
                } else {
                    scrollPosition.scrollTo(y: max(0, scroll.scrollY + error))
                }
                // Let the scroll commit and update both `scrollY` and `padFrame`
                // before re-measuring error on the next pass.
                try? await Task.sleep(nanoseconds: attempt < 4 ? 20_000_000 : 50_000_000)
            } else {
                if attempt > 0 {
                    // Give frame-0 layout one beat to report `BottomPadProbe`
                    // before issuing a redundant `jumpToBottomRow()` on top of
                    // `.defaultScrollAnchor(.bottom, for: .initialOffset)`.
                    jumpToBottomRow(id: lastId, scrollProxy: scrollProxy)
                }
                await scroll.padSignal.wait(timeoutNs: attempt < 4 ? 16_000_000 : 50_000_000)
            }
        }
        guard !Task.isCancelled else { return }
        scroll.lastSettleAttempts = attempts
        finishSettle(runPinCorrection: true, scrollProxy: scrollProxy)
    }

    private func finishSettle(runPinCorrection: Bool, scrollProxy: ScrollViewProxy) {
        skeletonDelayTask?.cancel()
        skeletonDelayTask = nil
        settled = true
        showSkeleton = false
        if !hostedInGlassPanel {
            tabletShell?.ambientScroll.update(scrollY: scroll.scrollY)
        }
        // Revealed-with-CONTENT only: a settle that ran against a still-empty
        // projection must not latch `hasRevealed`.
        if !store.entries.isEmpty || !store.pendingSends.isEmpty {
            store.hasRevealed = true
        }
        refreshBottomIndicators()
        if runPinCorrection, scroll.pinned, !scroll.userScrolling {
            scroll.pinGuard.reset()
            queuePinCorrection(scrollProxy: scrollProxy)
        }
    }

    // Streamed growth signature: last row id + version + count. Any append or
    // reflow of the tail bumps it; scroll-back through history doesn't.
    private func contentSignature(_ rows: [TranscriptRow]) -> String {
        guard let last = rows.last else { return "" }
        return "\(rows.count)|\(last.id)|\(last.version)"
    }

    // MARK: Row rendering

    /// `earlierRounds`: rounds above the store's window, which come first in
    /// the scrubber's numbering. `revealAnchor`: the row a page reveal holds.
    private func rowView(
        _ row: TranscriptRow, lastEntryId: String?, earlierRounds: Int, revealAnchor: String?
    ) -> some View {
        let nestedRailGap = row.nested && row.topGap > 0
        return VStack(alignment: .leading, spacing: 0) {
            if nestedRailGap {
                // Keep a work run's vertical timeline rail unbroken across
                // inter-row gaps (desktop `render.rs` `is_nested` gap bridge).
                Color.clear
                    .frame(height: row.topGap)
                    .overlay(alignment: .leading) { TimelineRailOverlay() }
            }
            if row.nested && row.partKey != nil {
                // Expanded thought prose inside a work run sits on the same
                // continuous timeline rail, aligned with its thought beat.
                rowContent(row)
                    .padding(.leading, ThoughtChipRow.textInset)
                    .overlay(alignment: .leading) { TimelineRailOverlay() }
            } else {
                rowContent(row)
            }
            if row.timestamp != nil {
                MessageStrip(row: row, isLastEntry: row.entryId == lastEntryId) { [store] in
                    store.entries.first { $0.id == row.entryId }.flatMap(MessageCopy.text)
                }
            }
        }
        .padding(.top, nestedRailGap ? 0 : row.topGap)
        .padding(.horizontal, 16)
        .environment(
            \.transcriptEntry,
            TranscriptEntryContext(entryId: row.entryId, role: row.role, settled: row.settled)
        )
        // Artifact cards open a named page's newest version from here.
        .environment(store.artifactShelf)
        .modifier(
            TurnAnchor(
                round: store.transcriptCache.roundIndex[row.id].map { $0 + earlierRounds },
                tracker: turns, scroll: scroll)
        )
        // Only the row a reveal holds watches its frame (a geometry observer
        // on every row is work on every scroll frame); in a background, so
        // the row keeps its identity when it starts or stops.
        .background {
            if row.id == revealAnchor {
                Color.clear.onGeometryChange(for: CGFloat.self) {
                    $0.frame(in: .global).minY
                } action: { [scroll] y in
                    // Its content, not its frame: the row's gap grows once the
                    // page above it shows.
                    scroll.revealAnchorSeen = y + row.topGap
                    // This report is fresh: settled in this pass if the jump
                    // has landed, else once the pass's offset report is in.
                    settleReveal()
                    queueRevealSettle()
                }
            }
        }
    }

    @ViewBuilder
    private func rowContent(_ row: TranscriptRow) -> some View {
        Group {
            switch row.kind {
            case .user(let text, let isSteer, let recovery, let comments):
                UserBubble(
                    text: text, pending: row.timestamp == nil,
                    isSteer: isSteer, recovery: recovery, comments: comments,
                    deviceId: store.hostDeviceId ?? "",
                    cachedMemo: store.transcriptCache.userBubbleMemo(for: row.id))

            case .prose(let blocks, let streaming):
                ProseRowView(
                    row: row, blocks: blocks, streaming: streaming, veils: veils,
                    cachedMemo: store.transcriptCache.proseMemo(for: row.id))

            case .markdown(let block, let streaming):
                // A thought's code block or table: its own colors, quieted.
                MarkdownBlockView(block: block, cacheKey: row.id, streaming: streaming)
                    .opacity(row.muted ? 0.75 : 1)

            case .toolGroup(let tools, let autoOpen):
                let fold = ToolCallCap.fold(
                    of: row, total: tools.count, revealed: toolOverflow.contains(row.id))
                ToolGroupView(
                    tools: tools,
                    open: row.nested || (folds[row.id] ?? autoOpen),
                    nested: row.nested,
                    hidden: fold.hidden,
                    overflows: fold.overflows,
                    userToggled: folds[row.id] != nil,
                    openChips: openChips[row.id] ?? [],
                    toggleChip: { partId in
                        withAnimation(reduceMotion ? nil : Motion.resize) {
                            openChips[row.id, default: []].formSymmetricDifference([partId])
                        }
                    },
                    toggleOverflow: {
                        withAnimation(reduceMotion ? nil : Motion.resize) {
                            toolOverflow.formSymmetricDifference([row.id])
                        }
                    }
                ) {
                    withAnimation(reduceMotion ? nil : Motion.resize) {
                        folds[row.id] = !(folds[row.id] ?? autoOpen)
                    }
                }

            case .inputChip(let header, let resolved, let permission, let answers):
                InputChipView(header: header, resolved: resolved, permission: permission, answers: answers)

            case .errorChip(let message):
                ErrorChipView(message: message)

            case .endMark(let label):
                EndMarkRule(label: label)

            case .translationOriginal:
                let open = TranscriptRowBuilder.isOpen(row, pins: togglePins)
                FoldToggle(
                    open: open, closedLabel: "Show original",
                    openLabel: "Hide original", identifier: "translation-original-toggle"
                ) {
                    togglePins[row.id] = !open
                }

            case .activity(_, let summary, let items, _):
                let open = TranscriptRowBuilder.isOpen(row, pins: togglePins)
                SummaryHeaderToggle(
                    open: open, summary: summary, items: items,
                    identifier: "activity-toggle"
                ) {
                    togglePins[row.id] = !open
                }

            case .runOverflow(let run, let tools, let thoughts):
                ToolOverflowRow(label: ToolCallCap.label(tools: tools, thoughts: thoughts), revealed: tools == 0) {
                    toolOverflow.formSymmetricDifference([run])
                }

            case .turnChanges(let changes):
                // Open by default, like the desktop's card.
                TurnChangesCard(changes: changes, open: folds[row.id] ?? true) {
                    withAnimation(reduceMotion ? nil : Motion.resize) {
                        folds[row.id] = !(folds[row.id] ?? true)
                    }
                }

            case .botPlan(let callId, let resolved):
                BotPlanCard(callId: callId, chatId: chatId, resolved: resolved)

            case .botDelegate(let callId, let title, let project, let resolved):
                BotDelegateCard(
                    callId: callId, chatId: chatId, fallbackTitle: title, fallbackProject: project,
                    resolved: resolved)

            case .memoryWrite(let callId):
                MemoryWriteCard(callId: callId)

            case .botPost(let entryId, let from):
                BotPostCard(entryId: entryId, from: from)

            case .botRoutine(let name, let routineId):
                BotRoutineCard(name: name, routineId: routineId)

            case .thought(_, let live, let preview):
                let open = TranscriptRowBuilder.isOpen(row, pins: togglePins)
                if row.nested {
                    ThoughtChipRow(live: live, preview: preview, open: open) {
                        togglePins[row.id] = !open
                    }
                } else {
                    ThoughtHeaderToggle(open: open, live: live) {
                        togglePins[row.id] = !open
                    }
                }
            }
        }
    }
}

/// Combined `contentSize.height`, `containerSize.height`, quantized reading
/// width, and the shown page's leading row metadata so width-reflow
/// stabilization, short→overflow detection, and earlier-page reveal matching
/// run atomically against the exact layout pass that produced them.
private struct TranscriptLayoutGeometry: Equatable {
    let contentHeight: CGFloat
    let containerHeight: CGFloat
    let readingWidth: CGFloat
    let firstRowId: String?
    let shownRowCount: Int
}

/// Combined visible container height and total viewport height (container plus
/// bottom inset) so viewport resizes keep `contentFitsInViewport` accurate.
private struct TranscriptViewportGeometry: Equatable {
    let containerHeight: CGFloat
    let viewportHeight: CGFloat
}

/// Bottom 44pt geometry probe attached to the tail row (or directly when empty)
/// with a per-instance token so a retiring tail row's late `onDisappear` can
/// never clear the new tail row's freshly reported coordinate, valid `<= 0`
/// coordinates remain intact for negative-error pullback, and re-appearing at
/// an unchanged `maxY` still restores `ScrollState.padGlobalMaxY`.
private struct BottomPadProbe: View {
    let scroll: ScrollState
    let owner: UUID
    let rowId: String
    let onReport: @MainActor () -> Void
    @State private var box = ProbeBox()

    @MainActor
    private final class ProbeBox {
        let token = UUID()
        var lastMaxY: CGFloat?
    }

    var body: some View {
        Color.clear
            .frame(height: 44)
            .allowsHitTesting(false)
            .onGeometryChange(for: CGFloat.self) {
                $0.frame(in: .global).maxY
            } action: { [scroll, owner, rowId, box] new in
                guard new.isFinite else { return }
                box.lastMaxY = new
                guard scroll.recordPadFrame(new, owner: owner, rowId: rowId, token: box.token) else { return }
                if scroll.pinBoundaryGlobalY > 0 {
                    scroll.padSignal.notify()
                }
                onReport()
            }
            .onAppear { [scroll, owner, rowId, box] in
                guard scroll.padRowId != rowId || scroll.padGlobalMaxY == nil,
                    let lastMaxY = box.lastMaxY, lastMaxY.isFinite
                else { return }
                guard scroll.recordPadFrame(lastMaxY, owner: owner, rowId: rowId, token: box.token) else { return }
                if scroll.pinBoundaryGlobalY > 0 {
                    scroll.padSignal.notify()
                }
                onReport()
            }
            .onDisappear { [scroll, owner, rowId, box] in
                scroll.clearPadFrame(owner: owner, rowId: rowId, token: box.token)
            }
    }
}

/// Combined bottom distance and quantized reading width so distance callbacks
/// cannot race ahead of width-change stabilization.
private struct TranscriptDistanceGeometry: Equatable {
    let distance: CGFloat
    let readingWidth: CGFloat
}

/// The top of a transcript with earlier messages: the page above appears
/// here once the reader comes to rest.
private struct EarlierMessagesLoader: View {
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                WorkingSpinner()
                Text("Loading earlier messages")
                    .font(Theme.sans(13, weight: .medium, relativeTo: .subheadline))
                    .foregroundStyle(Theme.textMuted)
            }
            .frame(maxWidth: .infinity, minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Load earlier messages")
        .accessibilityIdentifier("transcript-loading-earlier")
    }
}

/// A transcript's hold on its store's window (`SessionStore.holdWindow`).
/// Let go when the view's state goes, not on disappear: a screen pushed over
/// the session disappears it too, and its reader comes back expecting the
/// pages they had loaded.
@MainActor
final class TranscriptWindowHold {
    private var store: SessionStore?

    func engage(_ store: SessionStore) {
        guard self.store !== store else { return }
        self.store?.releaseWindow()
        self.store = store
        store.holdWindow()
    }

    isolated deinit {
        store?.releaseWindow()
    }
}

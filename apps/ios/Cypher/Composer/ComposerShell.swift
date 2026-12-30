// Composer — the floating glass shell in the t3 mobile composer's shape: a
// collapsed capsule (editor + send circle) that morphs into an expanded card
// with a toolbar ROW below it (attach circle · scrolling chips · pinned send)
// when the editor takes focus. Carries the desktop's Send→Steer→Stop
// semantics: live run + text = steer (same up-arrow), live run + empty = stop.
//
// Expansion is focus-driven like t3's, with the old deterministic content
// triggers kept as a floor (attachments, newline, >26 chars) — content-size
// measurement oscillates at the boundary, so it is never measured.

import SwiftUI

/// What the composer's action button does now, and how VoiceOver reads it
/// and the UI tests find it: Stop on a live run with nothing to send, Steer
/// with something to send into it, else Send (the desktop's
/// Send→Steer→Stop morph). Before, only the arrow's image named it ("Up
/// Arrow") and Stop, a bare square, had no label at all.
enum ComposerAction: Equatable {
    case send, steer, stop

    init(showStop: Bool, hasContent: Bool) {
        self = showStop ? (hasContent ? .steer : .stop) : .send
    }

    var accessibilityLabel: String {
        switch self {
        case .send: return "Send"
        case .steer: return "Steer"
        case .stop: return "Stop"
        }
    }

    var accessibilityIdentifier: String {
        switch self {
        case .send: return "composer-send"
        case .steer: return "composer-steer"
        case .stop: return "composer-stop"
        }
    }
}

struct ChipOverflow: Equatable {
    var leading = false
    var trailing = false
}

/// Shared glass shell + input + action row. `chips` render in the expanded
/// toolbar row between the attach and send circles.
struct ComposerShell<Chips: View>: View {
    @Binding var draft: String
    /// Changes only after an accepted send, never on individual keystrokes.
    var editorRevision = 0
    /// See ComposerDraft.replace.
    var caretRequest = 0
    var placeholder = "Message"
    var sendEnabled: Bool
    var showStop: Bool
    var busy = false
    var hasComments = false
    /// New-session composers stay expanded — the picker chips ARE the page.
    var alwaysExpanded = false
    /// Hold the expanded layout while a picker sheet is up: presenting the
    /// sheet blurs the editor, and collapsing on that blur flaps the
    /// transcript's bottom inset mid-presentation (t3 derives expansion from
    /// focus OR sheet-active for exactly this reason).
    var keepExpanded = false
    var onSend: () -> Void
    var onStop: () -> Void = {}
    /// 1-click "New topic" action shown while a workspace topic is actively
    /// working (carries non-empty draft as prompt or opens an empty new topic).
    var onNewTopic: (() -> Void)? = nil
    var openingNewTopic = false
    /// Staged image attachments (attachment-ui.tsx AttachmentStrip inside the
    /// pill). Non-empty forces the expanded layout, like focus.
    var attachments: [StagedAttachment] = []
    /// Present the photo picker; nil hides the attach button.
    var onAttach: (() -> Void)? = nil
    var onRemoveAttachment: (String) -> Void = { _ in }
    /// Screenshot rig (-focuscomposer): take keyboard focus shortly after
    /// appearing, so the keyboard-up transcript states can be driven headless.
    var autoFocus = false
    /// Bumped to take keyboard focus (a draft handed back to keep writing:
    /// a plan's Edit, a restart's prompt).
    var focusRequests = 0
    /// The chat's context reading, drawn round the send button; nil draws
    /// nothing (a new session, a side chat, no reading yet).
    var contextGauge: ContextGauge? = nil
    /// `@` completion; nil leaves mention chips display-only.
    var mentions: MentionEditor? = nil
    @ViewBuilder var chips: Chips

    @State private var focus = ComposerFocus()
    /// Holds `expanded` and `editing` steady during the brief `editorRevision`
    /// UITextView swap after an accepted send so the shell never collapses and
    /// bounces the keyboard mid-handoff.
    @State private var reattachingFocus = false
    @State private var editorID = "composer-editor-\(UUID().uuidString)"
    /// Which ends of the chip row have content scrolled past them — each
    /// fades out only while there's more to reveal on that side.
    @State private var chipOverflow = ChipOverflow()

    private var editing: Bool { focus.isFocused || reattachingFocus }

    /// Only show the busy "New topic" button when the composer is expanded
    /// (keyboard open or draft in progress), never crammed into the narrow
    /// collapsed pill where taps to focus or scroll easily misfire.
    nonisolated static func showsNewTopicButton(expanded: Bool, hasOnNewTopic: Bool) -> Bool {
        expanded && hasOnNewTopic
    }

    private var expanded: Bool {
        alwaysExpanded || keepExpanded || editing || !attachments.isEmpty || hasComments
            || draft.contains("\n") || draft.count > 26
    }

    /// One animatable shape for background/glass/hairline: capsule-radius
    /// collapsed (46pt tall pill), 20pt card expanded (t3's 999↔20 morph).
    private var surfaceShape: RoundedRectangle {
        RoundedRectangle(cornerRadius: expanded ? 20 : 24)
    }

    // Switching between VStack/HStack via AnyLayout (rather than an if/else
    // that swaps container types) keeps `input`'s view identity stable across
    // the compact↔expanded flip — an if/else here would tear down and rebuild
    // the editor, dropping keyboard focus mid-type.
    private var shellLayout: AnyLayout {
        expanded
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 0))
            : AnyLayout(HStackLayout(alignment: .center, spacing: 12))
    }

    var body: some View {
        surface
            // Focus-widen: margins pull in slightly while typing (chat-session.tsx).
            .padding(.horizontal, editing ? 10 : 16)
            .motionAnimation(Motion.resize, value: editing)
            .motionAnimation(Motion.collapse, value: expanded)
            .onChange(of: editorRevision) { _, next in
                guard next > 0, focus.isFocused else { return }
                reattachingFocus = true
            }
            .task(id: editorRevision) {
                guard editorRevision > 0, reattachingFocus || focus.isFocused else { return }
                reattachingFocus = true
                defer { reattachingFocus = false }
                // Hand keyboard focus directly to the replacement UITextView
                // without pulsing `focus.isFocused = false`, avoiding shell
                // collapse flicker and UIKit keyboard willHide/willShow races.
                focus.isFocused = true
                await Task.yield()
                guard !Task.isCancelled else { return }
                focus.isFocused = true
                try? await Task.sleep(for: .milliseconds(100))
            }
            .onChange(of: focusRequests) { focus.isFocused = true }
            .onAppear {
                guard autoFocus else { return }
                Task { @MainActor in
                    try? await Task.sleep(nanoseconds: 1_500_000_000)
                    focus.isFocused = true
                }
            }
    }

    /// The glass surface: collapsed = editor + send in one capsule row;
    /// expanded = attachment strip over a tall editor, with the control row
    /// (attach circle · scrolling chips · pinned send) along the card's
    /// bottom edge — everything stays inside the glass.
    private var surface: some View {
        shellLayout {
            if expanded, !attachments.isEmpty {
                AttachmentStripView(attachments: attachments, remove: onRemoveAttachment)
                    .padding(.bottom, 10)
                    .disabled(busy)
            }
            input
                .padding(.leading, expanded ? 4 : 13)
                .padding(.trailing, expanded ? 4 : 0)
                .padding(.vertical, expanded ? 4 : 5)
                .frame(minHeight: expanded ? 64 : nil, alignment: .topLeading)
                // The native editor caps at seven lines and scrolls inside;
                // nothing it draws may reach the control row below it, even
                // mid-morph while the card's layout animates.
                .clipped()
            if expanded {
                HStack(spacing: 8) {
                    if onAttach != nil {
                        attachButton
                    }
                    // Chips scroll; the send button stays pinned.
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 8) {
                            chips
                                .disabled(busy)
                        }
                        .accessibilityElement(children: .contain)
                        .accessibilityIdentifier("composer-model-controls")
                    }
                    // Inside safeAreaBar(.bottom), iOS 26/27 injects an
                    // automatic 14pt top scroll content margin into ScrollViews;
                    // zero vertical content margins and pin to 40pt so the chip
                    // strip stays vertically aligned with attach and send.
                    .contentMargins(.vertical, 0, for: .scrollContent)
                    .scrollClipDisabled(false)
                    .onScrollGeometryChange(for: ChipOverflow.self) { geo in
                        let x = geo.contentOffset.x + geo.contentInsets.leading
                        let maxX = geo.contentSize.width - geo.containerSize.width
                        return ChipOverflow(leading: x > 1, trailing: x < maxX - 1)
                    } action: { _, new in
                        withAnimation(.easeOut(duration: 0.18)) { chipOverflow = new }
                    }
                    // Soft edges instead of a hard clip where chips slide
                    // under the attach / send circles.
                    .mask(chipEdgeMask)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .frame(height: HuggingPillMetrics.defaultHeight)
                    actionCluster
                }
                .padding(.top, 8)
            } else {
                gaugedActionButton
            }
        }
        // 12pt right of the send button in both forms, room for the context
        // arc clear of the button and the edge; the button doesn't slide
        // sideways as the pill expands.
        .padding(.leading, expanded ? 12 : 5)
        .padding(.trailing, 12)
        .padding(.vertical, expanded ? 12 : 5)
        .background(whiteAlpha(0.04), in: surfaceShape)
        // A tall expanded card sits over transcript rows; tint its glass so
        // the text underneath can't read through the editor and control row
        // (the collapsed pill stays plain glass).
        .glassEffect(
            expanded
                ? .regular.tint(Theme.surface.opacity(0.72)).interactive()
                : .regular.interactive(), in: surfaceShape
        )
        .overlay(surfaceShape.strokeBorder(whiteAlpha(0.05), lineWidth: 1))
        // The whole glass surface focuses the editor, not just the TextField's
        // own text box: the collapsed pill is mostly padding, and a tap that
        // misses the text box falls through to the transcript underneath —
        // whose tap-to-blur then RESIGNS the keyboard. That's the "have to
        // press a few times" miss. Buttons and chips still win their taps.
        // Masked to .subviews while focused so cursor-placement taps inside
        // the editor stay fully native.
        .contentShape(surfaceShape)
        .gesture(
            TapGesture().onEnded { focus.isFocused = true },
            including: editing ? .subviews : .all)
    }

    private var chipEdgeMask: some View {
        let fade: CGFloat = 22
        return HStack(spacing: 0) {
            LinearGradient(
                colors: [.black.opacity(chipOverflow.leading ? 0 : 1), .black],
                startPoint: .leading, endPoint: .trailing
            )
            .frame(width: fade)
            Rectangle().fill(.black)
            LinearGradient(
                colors: [.black, .black.opacity(chipOverflow.trailing ? 0 : 1)],
                startPoint: .leading, endPoint: .trailing
            )
            .frame(width: fade)
        }
    }

    private var input: some View {
        ComposerTextInput(
            text: $draft, focus: focus, editorID: editorID, enabled: !busy,
            placeholder: placeholder, caretToEnd: caretRequest, mentions: mentions,
            onCommandReturn: keyboardSend, onCommandPeriod: keyboardStop
        )
        .frame(maxWidth: .infinity, alignment: .leading)
        .overlay(alignment: .topLeading) {
            if draft.isEmpty {
                Text(placeholder)
                    .font(Theme.sans(16))
                    .foregroundStyle(Theme.textFaint)
                    .allowsHitTesting(false)
                    .accessibilityHidden(true)
            }
        }
        // A live Steer does not transition the session's running state.
        // Explicitly retire the native editor's cached text on success.
        .id(editorRevision)
    }

    /// Trailing action cluster (expanded composer only): when a workspace
    /// topic is actively working, the "New topic" button wraps concentrically
    /// around the circular Steer/Stop button using negative spacing equal to
    /// its horn overlap.
    @ViewBuilder
    private var actionCluster: some View {
        if Self.showsNewTopicButton(expanded: expanded, hasOnNewTopic: onNewTopic != nil) {
            let metrics = HuggingPillMetrics.composer
            HStack(spacing: -metrics.overlap) {
                newTopicButton(metrics: metrics)
                gaugedActionButton
                    .zIndex(1)
            }
        } else {
            gaugedActionButton
        }
    }

    /// 1-click "New topic" button shown beside Steer/Stop while a workspace
    /// topic is actively working: matches the send circle's height with an
    /// inward concentric right arc hugging the circular send/stop button.
    private func newTopicButton(metrics: HuggingPillMetrics) -> some View {
        let shape = HuggingPillShape(gap: metrics.gap, fillet: metrics.fillet)
        return Button {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            onNewTopic?()
        } label: {
            HStack(spacing: 6) {
                if openingNewTopic {
                    ProgressView()
                        .controlSize(.mini)
                        .tint(Theme.text)
                }
                Text("New topic")
                    .font(Theme.sans(13, weight: .medium))
                    .lineLimit(1)
            }
            .foregroundStyle(Theme.text.opacity(0.9))
            .padding(.leading, 14)
            .padding(.trailing, 14 + metrics.scoop)
            .frame(height: HuggingPillMetrics.defaultHeight)
        }
        .buttonStyle(HuggingPillButtonStyle(shape: shape))
        .disabled(busy || openingNewTopic)
        .fixedSize()
        .accessibilityLabel("New topic")
        .accessibilityHint("Start a new parallel topic")
        .accessibilityIdentifier("composer-new-topic")
    }

    private var attachButton: some View {
        Button {
            onAttach?()
        } label: {
            Image(systemName: "plus")
                .font(.system(size: 16, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .frame(width: HuggingPillMetrics.defaultHeight, height: HuggingPillMetrics.defaultHeight)
                .background(whiteAlpha(0.06), in: Circle())
                .overlay(Circle().strokeBorder(whiteAlpha(0.08), lineWidth: 1))
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .disabled(busy)
    }

    /// ⌘↩: what the send button would do with content (send, or steer).
    private func keyboardSend() {
        guard hasContent, buttonActive else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        onSend()
    }

    /// ⌘.: stop the run.
    private func keyboardStop() {
        guard showStop else { return }
        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        onStop()
    }

    /// Attachments count as content: an image-only send is a send, never a stop.
    private var hasContent: Bool {
        CommentPrompt.hasSendContent(
            text: draft, attachmentCount: attachments.count,
            commentCount: hasComments ? 1 : 0)
    }

    /// The send button with the context arc round it, and its long press
    /// opening the reading. The menu sits outside the button's own disabled
    /// state: an empty draft, when the reading matters most, disables send.
    private var gaugedActionButton: some View {
        actionButton
            .overlay {
                if let contextGauge {
                    ContextArc(usage: contextGauge.usage, expanded: expanded)
                }
            }
            .modifier(ContextGaugeMenu(gauge: contextGauge))
    }

    private var actionButton: some View {
        Button {
            if showStop, !hasContent {
                UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                onStop()
            } else {
                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                onSend()
            }
        } label: {
            Group {
                if busy {
                    ProgressView()
                        .controlSize(.small)
                        .tint(Theme.bg)
                } else if showStop, !hasContent {
                    RoundedRectangle(cornerRadius: 3.5)
                        .fill(Theme.bg)
                        .frame(width: 12, height: 12)
                } else {
                    Image(systemName: "arrow.up")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(buttonActive ? Theme.bg : Theme.textFaint)
                }
            }
            .frame(width: HuggingPillMetrics.defaultHeight, height: HuggingPillMetrics.defaultHeight)
            .background(
                buttonActive ? AnyShapeStyle(Theme.text) : AnyShapeStyle(whiteAlpha(0.10)),
                in: Circle()
            )
            .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(action.accessibilityLabel)
        .accessibilityIdentifier(action.accessibilityIdentifier)
        .disabled(!buttonActive)
        .motionAnimation(Motion.fadeQuick, value: showStop)
    }

    private var action: ComposerAction { ComposerAction(showStop: showStop, hasContent: hasContent) }

    private var buttonActive: Bool {
        if showStop, !hasContent { return true }
        return sendEnabled && hasContent && !busy
    }
}

/// Derived geometry for a `height`-tall pill whose trailing edge curves inward
/// concentrically around an adjacent circular button of diameter `height`
/// (ported from desktop `crates/ui/src/composer/render.rs` `hugging_pill_metrics`).
struct HuggingPillMetrics: Equatable, Sendable {
    /// Diameter of the circular send/steer/stop button and height of the
    /// hugging "New topic" button beside it.
    static let defaultHeight: CGFloat = 40
    /// Concentric clearance between the circular send/stop button and the
    /// hugging "New topic" button's concave right arc (matches desktop's
    /// 2.75 / 28 ≈ 10% ratio on iOS's 40pt button).
    static let defaultGap: CGFloat = 4
    /// Tangent fillet radius at the top-right and bottom-right horn tips
    /// (matches desktop's 1.5 / 28 ≈ 5% ratio).
    static let defaultFillet: CGFloat = 2
    /// Default geometry used by `ComposerShell`.
    static let composer = HuggingPillMetrics(height: defaultHeight, gap: defaultGap, fillet: defaultFillet)

    let height: CGFloat
    let gap: CGFloat
    let fillet: CGFloat
    /// Horizontal center-to-center distance from each horn fillet to the send circle.
    let dx: CGFloat
    /// How far the top/bottom horn tips wrap horizontally past the send circle's leading edge.
    let overlap: CGFloat
    /// How far the concave waist indents inward from the horn tips' trailing edge.
    let scoop: CGFloat

    init(height: CGFloat, gap: CGFloat, fillet: CGFloat) {
        self.height = max(0, height)
        let r = self.height / 2
        let clampedGap = max(0, gap)
        let rCut = r + clampedGap
        let rf = min(max(0, fillet), r * 0.45)
        self.gap = clampedGap
        self.fillet = rf
        let sum = rCut + rf
        let diff = r - rf
        let dx = sqrt(max(0, sum * sum - diff * diff))
        self.dx = dx
        self.overlap = max(0, r + rf - dx)
        self.scoop = max(0, rCut + rf - dx)
    }
}

/// Left-rounded pill whose trailing edge curves inward concentrically around an
/// adjacent circular send/stop button of diameter `rect.height`.
struct HuggingPillShape: Shape, Sendable {
    var gap: CGFloat
    var fillet: CGFloat

    func path(in rect: CGRect) -> Path {
        var path = Path()
        guard rect.width > 1, rect.height > 1 else { return path }

        let h = rect.height
        let r = h / 2
        let m = HuggingPillMetrics(height: h, gap: gap, fillet: fillet)
        let rCut = r + m.gap
        let rf = m.fillet
        let dx = m.dx

        let leftCX = rect.minX + min(r, rect.width * 0.5)
        let filletX = max(leftCX, rect.maxX - rf)
        let cutCX = filletX + dx
        let midY = rect.midY
        let alpha = Double(atan2(r - rf, dx))

        // Screen coordinates (+x right, +y down): clockwise: false increases
        // angle (visually clockwise); clockwise: true decreases angle (visually
        // counter-clockwise, tracing the concave right cutout).
        path.addArc(
            center: CGPoint(x: leftCX, y: midY),
            radius: r,
            startAngle: .radians(.pi / 2),
            endAngle: .radians(3 * .pi / 2),
            clockwise: false
        )
        if rf > 0.01 {
            path.addArc(
                center: CGPoint(x: filletX, y: rect.minY + rf),
                radius: rf,
                startAngle: .radians(-.pi / 2),
                endAngle: .radians(alpha),
                clockwise: false
            )
        } else {
            path.addLine(to: CGPoint(x: filletX, y: rect.minY))
        }
        path.addArc(
            center: CGPoint(x: cutCX, y: midY),
            radius: rCut,
            startAngle: .radians(.pi + alpha),
            endAngle: .radians(.pi - alpha),
            clockwise: true
        )
        if rf > 0.01 {
            path.addArc(
                center: CGPoint(x: filletX, y: rect.maxY - rf),
                radius: rf,
                startAngle: .radians(-alpha),
                endAngle: .radians(.pi / 2),
                clockwise: false
            )
        } else {
            path.addLine(to: CGPoint(x: filletX, y: rect.maxY))
        }
        path.closeSubpath()
        return path
    }
}

private struct HuggingPillButtonStyle: ButtonStyle {
    let shape: HuggingPillShape

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(whiteAlpha(configuration.isPressed ? 0.14 : 0.08), in: shape)
            .contentShape(shape)
            .animation(.easeOut(duration: 0.12), value: configuration.isPressed)
    }
}

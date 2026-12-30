import XCTest
import SwiftUI
@testable import Cypher

@MainActor
final class ComposerDraftTests: XCTestCase {
    func testSuccessfulSendClearsAndRejectsLateEditorWrites() {
        let draft = ComposerDraft()
        let oldEditor = draft.binding
        oldEditor.wrappedValue = "测试 steer"
        draft.clearAfterSend()
        XCTAssertEqual(draft.text, "")
        XCTAssertEqual(draft.revision, 1)
        oldEditor.wrappedValue = "测试 steer"
        XCTAssertEqual(draft.text, "", "Late text/IME commits must not restore a sent prompt")
        let nextEditor = draft.binding
        nextEditor.wrappedValue = "下一条消息"
        oldEditor.wrappedValue = ""
        XCTAssertEqual(draft.text, "下一条消息", "No deferred clear may erase the next draft")
        draft.clearAfterSend()
        nextEditor.wrappedValue = "下一条消息"
        XCTAssertEqual(draft.text, "")
    }

    func testNoAcceptedSendPreservesDraftAndEditor() {
        let draft = ComposerDraft()
        let editor = draft.binding
        editor.wrappedValue = "keep on queue failure"
        XCTAssertEqual(draft.revision, 0)
        XCTAssertEqual(draft.text, "keep on queue failure")
        editor.wrappedValue += " — retry"
        XCTAssertEqual(draft.text, "keep on queue failure — retry")
    }

    func testEmptyComposerExpandsOnNativeFocusAndCollapsesOnBlur() async throws {
        let draft = ComposerDraft()
        var height: CGFloat = 0
        let hosted = try HostedWindow(FocusComposerFixture(draft: draft) { height = $0 })
        defer { hosted.close() }
        let host = hosted.host
        func editor(_ view: UIView) -> UIView? {
            if view is UITextField || view is UITextView { return view }
            return view.subviews.lazy.compactMap { editor($0) }.first
        }
        func settle(_ message: String, _ condition: @MainActor () -> Bool) async throws {
            try await waitUntil("\(message); height=\(height)") {
                host.view.layoutIfNeeded()
                return condition()
            }
        }
        try await settle("initial collapsed editor") { editor(host.view) != nil && height > 0 && height < 100 }
        let field = try XCTUnwrap(editor(host.view))
        // Accessibility is for automation, never a prerequisite for observing
        // focus. SwiftUI's private backing views need not inherit this ID.
        field.accessibilityIdentifier = nil
        XCTAssertTrue(field.becomeFirstResponder())
        try await settle("empty focused composer must show toolbar") { height > 100 }
        XCTAssertTrue(field.isFirstResponder, "Expansion must preserve editor identity and focus")
        host.rootView = FocusComposerFixture(draft: draft) { height = $0 }
        await nextFrames()
        host.view.layoutIfNeeded()
        XCTAssertTrue(editor(host.view) === field, "A parent/session refresh must preserve the editor")
        XCTAssertTrue(field.isFirstResponder)
        XCTAssertGreaterThan(height, 100)
        draft.binding.wrappedValue = "短消息"
        try await settle("short focused draft stays expanded") { height > 100 }
        let native = try XCTUnwrap(field as? UITextView)
        draft.binding.wrappedValue = Array(repeating: "line", count: 20).joined(separator: "\n")
        let cap = ceil(try XCTUnwrap(native.font).lineHeight * 7)
        try await settle("long drafts cap at seven lines and scroll") {
            abs(native.bounds.height - cap) < 1 && native.contentSize.height > native.bounds.height
        }
        draft.binding.wrappedValue = "短消息"
        field.resignFirstResponder()
        try await settle("short blurred draft collapses") { height < 100 }
    }

    func testLiveComposerClearsNativeTextWithoutRunStateTransition() async throws {
        let draft = ComposerDraft()
        draft.text = "测试 steer message"
        let hosted = try HostedWindow(LiveComposerFixture(draft: draft))
        defer { hosted.close() }
        let host = hosted.host
        func editors(_ view: UIView) -> [UIView] {
            if view is UITextView || view is UITextField { return [view] }
            return view.subviews.flatMap { editors($0) }
        }
        func text(_ view: UIView) -> String {
            (view as? UITextView)?.text ?? (view as? UITextField)?.text ?? ""
        }
        func settle(_ condition: @MainActor () -> Bool) async throws {
            try await waitUntil("the composer update to settle") {
                host.view.layoutIfNeeded()
                return condition()
            }
        }
        try await settle { editors(host.view).contains { text($0) == draft.text } }
        let old = try XCTUnwrap(editors(host.view).first { text($0) == draft.text })
        old.becomeFirstResponder()
        try await settle { old.isFirstResponder }
        // Let SwiftUI receive the native focus update (in its next update)
        // before retiring it.
        await nextFrames()
        draft.clearAfterSend()
        try await settle {
            let current = editors(host.view)
            return !current.isEmpty && current.allSatisfy { text($0).isEmpty && $0 !== old }
        }
        try await settle { editors(host.view).contains { $0.isFirstResponder } }
        draft.binding.wrappedValue = "next prompt"
        try await settle { editors(host.view).contains { text($0) == "next prompt" } }
    }

    func testSendWhileFocusedPreservesExpandedHeightWithoutCollapseFlicker() async throws {
        let draft = ComposerDraft()
        var currentHeight: CGFloat = 0
        var minObservedDuringSend: CGFloat = .greatestFiniteMagnitude
        var trackingSend = false
        let hosted = try HostedWindow(
            FocusComposerFixture(draft: draft) { next in
                currentHeight = next
                if trackingSend, next > 0 {
                    minObservedDuringSend = min(minObservedDuringSend, next)
                }
            })
        defer { hosted.close() }
        let host = hosted.host
        func editors(_ view: UIView) -> [UIView] {
            if view is UITextView || view is UITextField { return [view] }
            return view.subviews.flatMap { editors($0) }
        }
        func settle(_ message: String, _ condition: @MainActor () -> Bool) async throws {
            try await waitUntil("\(message); height=\(currentHeight)") {
                host.view.layoutIfNeeded()
                return condition()
            }
        }

        try await settle("initial collapsed composer") { !editors(host.view).isEmpty && currentHeight > 0 }
        let old = try XCTUnwrap(editors(host.view).first)
        XCTAssertTrue(old.becomeFirstResponder())
        try await settle("focused composer expands") { old.isFirstResponder && currentHeight > 100 }
        draft.binding.wrappedValue = "hi"
        await nextFrames(2)

        trackingSend = true
        minObservedDuringSend = currentHeight
        draft.clearAfterSend()

        try await settle("replacement editor takes first responder without collapsing") {
            let current = editors(host.view)
            return !current.isEmpty && current.allSatisfy { $0 !== old } && current.contains { $0.isFirstResponder }
        }
        await nextFrames(6)
        trackingSend = false

        XCTAssertGreaterThan(
            minObservedDuringSend, 100,
            "Accepted send while focused must keep the composer expanded without collapsing to a pill")
        XCTAssertGreaterThan(currentHeight, 100)
    }

    func testHuggingPillOutlineIsConcentricWithSendCircle() {
        let metrics = HuggingPillMetrics.composer
        let h = metrics.height
        let gap = metrics.gap
        let fillet = metrics.fillet
        let w: CGFloat = 112
        let r = h / 2
        XCTAssertGreaterThan(metrics.overlap, 2.5, "Horn tips should wrap past the send circle's leading edge")
        XCTAssertEqual(metrics.scoop - metrics.overlap, gap, accuracy: 0.001)

        let shape = HuggingPillShape(gap: gap, fillet: fillet)
        let path = shape.path(in: CGRect(x: 0, y: 0, width: w, height: h))
        let bounds = path.boundingRect
        XCTAssertEqual(bounds.minX, 0, accuracy: 0.05)
        XCTAssertEqual(bounds.maxX, w, accuracy: 0.05)
        XCTAssertEqual(bounds.minY, 0, accuracy: 0.05)
        XCTAssertEqual(bounds.maxY, h, accuracy: 0.05)

        // Adjacent send circle center when laid out with HStack(spacing: -metrics.overlap).
        let sendCenter = CGPoint(x: w - metrics.overlap + r, y: r)
        let rCut = r + gap
        // Points just inside the pill left of the concave arc are contained;
        // points inside the concentric clearance gap around the send circle are excluded.
        let alpha = atan2(r - fillet, metrics.dx)
        for step in -4...4 {
            let angle = .pi + alpha * (CGFloat(step) / 5.0)
            let insidePt = CGPoint(
                x: sendCenter.x + (rCut + 0.5) * cos(angle),
                y: sendCenter.y + (rCut + 0.5) * sin(angle))
            let outsidePt = CGPoint(
                x: sendCenter.x + (rCut - 0.5) * cos(angle),
                y: sendCenter.y + (rCut - 0.5) * sin(angle))
            XCTAssertTrue(
                path.contains(insidePt),
                "Expected point just left of concave arc to be inside: \(insidePt)")
            XCTAssertFalse(
                path.contains(outsidePt),
                "Expected point inside send clearance gap to be outside: \(outsidePt)")
        }
        // Horn tip interior near top-right and bottom-right should be inside the pill.
        XCTAssertTrue(path.contains(CGPoint(x: w - fillet, y: fillet)))
        XCTAssertTrue(path.contains(CGPoint(x: w - fillet, y: h - fillet)))
    }

    func testBusyNewTopicButtonIsHiddenWhileComposerCollapsedAndShownWhenExpanded() {
        XCTAssertFalse(ComposerShell<EmptyView>.showsNewTopicButton(expanded: false, hasOnNewTopic: true))
        XCTAssertFalse(ComposerShell<EmptyView>.showsNewTopicButton(expanded: false, hasOnNewTopic: false))
        XCTAssertTrue(ComposerShell<EmptyView>.showsNewTopicButton(expanded: true, hasOnNewTopic: true))
        XCTAssertFalse(ComposerShell<EmptyView>.showsNewTopicButton(expanded: true, hasOnNewTopic: false))
    }
}

private struct FocusComposerFixture: View {
    let draft: ComposerDraft
    let heightChanged: (CGFloat) -> Void
    var body: some View {
        ScrollView { Text("Synced transcript").frame(maxWidth: .infinity, minHeight: 500) }
            .safeAreaBar(edge: .bottom, spacing: 0) {
                ComposerShell(
                    draft: draft.binding,
                    editorRevision: draft.revision,
                    sendEnabled: true,
                    showStop: false,
                    onSend: { draft.clearAfterSend() }
                ) { Text("Pi · High") }
                .onGeometryChange(for: CGFloat.self) {
                    $0.size.height
                } action: {
                    heightChanged($0)
                }
            }
            .frame(width: 360)
            .frame(maxHeight: .infinity, alignment: .bottom)
    }
}

private struct LiveComposerFixture: View {
    let draft: ComposerDraft
    var body: some View {
        ComposerShell(
            draft: draft.binding,
            editorRevision: draft.revision,
            sendEnabled: true,
            showStop: true,
            onSend: { draft.clearAfterSend() },
            chips: { Text("Pi") }
        )
    }
}

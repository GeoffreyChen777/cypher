import SwiftUI
import UIKit
import XCTest

@testable import Cypher

/// Regression tests for the iOS `0x8BADF00D` watchdog crash caused by:
/// 1. Post-fixup `view.attributedText.isEqual(to:)` always returning `false` on
///    CJK / emoji / fallback-glyph text under Latin-only webfonts (`Geist` /
///    `Geist Mono`), causing every SwiftUI `updateUIView` to re-assign
///    `attributedText`, re-run `fixFontAttributeInRange:`, wipe the height cache,
///    and call `invalidateIntrinsicContentSize()`.
/// 2. `ProseRowView` running an unpaused 60–120 Hz `TimelineView` while streaming
///    even when no veil spans were fading, rebuilding `TranscriptTextStyle.prose`
///    and triggering full `setAttributedText:` on every frame.
/// 3. Paint-only updates (veil alpha fades, async syntax highlighting, workspace
///    line highlights / appearance switches) rebuilding or re-assigning text
///    instead of mutating only visual color attributes in place.
@MainActor
final class TextViewWatchdogTests: XCTestCase {
    private final class TrackingTextView: TranscriptUITextView {
        var attributedTextAssignments = 0
        var invalidateIntrinsicContentSizeCalls = 0

        override var attributedText: NSAttributedString! {
            didSet { attributedTextAssignments += 1 }
        }
    }

    private final class StorageEditSpy: NSObject, NSTextStorageDelegate {
        struct Event {
            var mask: NSTextStorage.EditActions
            var range: NSRange
            var delta: Int
        }

        var events: [Event] = []

        func textStorage(
            _ textStorage: NSTextStorage,
            didProcessEditing editedMask: NSTextStorage.EditActions,
            range editedRange: NSRange,
            changeInLength delta: Int
        ) {
            events.append(Event(mask: editedMask, range: editedRange, delta: delta))
        }
    }

    private func makeTrackingView() -> (view: TrackingTextView, spy: StorageEditSpy) {
        let storage = NSTextStorage()
        let spy = StorageEditSpy()
        storage.delegate = spy
        let layout = TranscriptTextLayoutManager()
        storage.addLayoutManager(layout)
        let container = NSTextContainer(size: .zero)
        container.lineFragmentPadding = 0
        layout.addTextContainer(container)
        let view = TrackingTextView(frame: .zero, textContainer: container)
        view.onInvalidateIntrinsicContentSize = { [weak view] in
            view?.invalidateIntrinsicContentSizeCalls += 1
        }
        view.isEditable = false
        view.isSelectable = true
        view.isScrollEnabled = false
        view.textContainerInset = .zero
        return (view, spy)
    }

    private func alpha(of color: UIColor?) -> CGFloat {
        guard let color else { return -1 }
        var a: CGFloat = 0
        color.resolvedColor(with: UITraitCollection(userInterfaceStyle: .dark))
            .getRed(nil, green: nil, blue: nil, alpha: &a)
        return a
    }

    func testEqualCJKAndEmojiUpdatesDoNotReassignTextOrWipeHeightCache() throws {
        let markdown = """
            # 中文标题

            这是一段包含中文、emoji 👩🏽‍💻、破折号 — 以及 `inline_code` 的回复。

            - 第一项中文内容
            - [x] 已完成任务
            """
        let blocks = MarkdownParser.parse(markdown).map(\.block)
        let first = TranscriptTextStyle.prose(blocks)

        let (view, spy) = makeTrackingView()
        let coordinator = TranscriptSelectionCoordinator()
        coordinator.update(view, attributed: first, drafts: nil)

        XCTAssertEqual(view.attributedTextAssignments, 1)
        let initialInvalidations = view.invalidateIntrinsicContentSizeCalls
        XCTAssertGreaterThanOrEqual(initialInvalidations, 1)
        // Precondition check: UIKit's font fixup substitutes fallback fonts for
        // CJK/emoji runs, making post-fixup `view.attributedText` unequal to
        // the pre-fixup input that SwiftUI passes on subsequent renders.
        XCTAssertFalse(view.attributedText?.isEqual(to: first) ?? true)

        let measurer = TranscriptTextMeasurer.shared
        let startLayouts = measurer.layouts
        let initialSize = coordinator.size(of: view, proposedWidth: 343, wraps: true, hugsContent: false)
        XCTAssertEqual(measurer.layouts - startLayouts, 1)

        spy.events.removeAll()
        for _ in 0..<20 {
            let rebuilt = TranscriptTextStyle.prose(blocks)
            coordinator.update(view, attributed: rebuilt, drafts: nil)
            let size = coordinator.size(of: view, proposedWidth: 343, wraps: true, hugsContent: false)
            XCTAssertEqual(size, initialSize)
        }

        XCTAssertEqual(view.attributedTextAssignments, 1, "equal CJK text must not re-assign attributedText")
        XCTAssertEqual(
            view.invalidateIntrinsicContentSizeCalls, initialInvalidations,
            "equal CJK text must not invalidate intrinsic content size")
        XCTAssertTrue(spy.events.isEmpty, "equal CJK text must not mutate textStorage or re-run font fixup")
        XCTAssertEqual(measurer.layouts - startLayouts, 1, "height cache must survive equal CJK updates")
    }

    func testPaintOnlyVeilUpdateMutatesOnlyTailAndPreservesFixedFontsAndHeightCache() throws {
        let prefix = "第一段已经稳定显示的中文内容，包含表情 👩🏽‍💻 和符号 —。\n"
        let tail = "第二段正在流式淡入的中文尾巴"
        let full = TranscriptTextStyle.inline([InlineRun(text: prefix + tail, style: .plain)])
        let prefixUTF16 = (prefix as NSString).length
        let tailRange = NSRange(location: prefixUTF16, length: (tail as NSString).length)

        let (view, spy) = makeTrackingView()
        let coordinator = TranscriptSelectionCoordinator()
        coordinator.update(view, attributed: full, drafts: nil)
        let initialInvalidations = view.invalidateIntrinsicContentSizeCalls
        XCTAssertGreaterThanOrEqual(initialInvalidations, 1)

        let measurer = TranscriptTextMeasurer.shared
        let startLayouts = measurer.layouts
        let initialSize = coordinator.size(of: view, proposedWidth: 343, wraps: true, hugsContent: false)
        XCTAssertEqual(measurer.layouts - startLayouts, 1)

        let fixedTailFont = try XCTUnwrap(
            view.textStorage.attribute(.font, at: tailRange.location, effectiveRange: nil) as? UIFont)
        XCTAssertNotEqual(fixedTailFont.familyName, "Geist", "CJK tail should already have its fixed fallback font")

        spy.events.removeAll()

        // Step 1: fade tail to alpha 0.35.
        coordinator.update(
            view, attributed: full, drafts: nil,
            veil: [VeilFadeSegment(range: tailRange, alpha: 0.35)])

        XCTAssertEqual(view.attributedTextAssignments, 1, "veil update must not re-assign attributedText")
        XCTAssertEqual(
            view.invalidateIntrinsicContentSizeCalls, initialInvalidations,
            "veil update must not invalidate intrinsic size")
        XCTAssertEqual(
            coordinator.size(of: view, proposedWidth: 343, wraps: true, hugsContent: false), initialSize)
        XCTAssertEqual(measurer.layouts - startLayouts, 1, "veil update must preserve height cache")
        XCTAssertEqual(
            alpha(of: view.textStorage.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? UIColor),
            1.0, accuracy: 0.01)
        XCTAssertEqual(
            alpha(
                of: view.textStorage.attribute(.foregroundColor, at: tailRange.location, effectiveRange: nil)
                    as? UIColor),
            0.35, accuracy: 0.01)
        XCTAssertEqual(
            (view.textStorage.attribute(.font, at: tailRange.location, effectiveRange: nil) as? UIFont)?.fontName,
            fixedTailFont.fontName,
            "paint-only veil update must preserve UIKit's fixed fallback font")
        XCTAssertFalse(spy.events.isEmpty)
        for event in spy.events {
            XCTAssertEqual(event.delta, 0)
            XCTAssertEqual(event.mask, .editedAttributes)
            XCTAssertGreaterThanOrEqual(
                event.range.location, prefixUTF16,
                "veil edit must stay scoped to the fading tail, not the settled prefix")
        }

        // Step 2: fade tail to 0.75, then settle to empty veil (alpha 1.0).
        coordinator.update(
            view, attributed: full, drafts: nil,
            veil: [VeilFadeSegment(range: tailRange, alpha: 0.75)])
        XCTAssertEqual(
            alpha(
                of: view.textStorage.attribute(.foregroundColor, at: tailRange.location, effectiveRange: nil)
                    as? UIColor),
            0.75, accuracy: 0.01)

        coordinator.update(view, attributed: full, drafts: nil, veil: [])
        XCTAssertEqual(
            alpha(
                of: view.textStorage.attribute(.foregroundColor, at: tailRange.location, effectiveRange: nil)
                    as? UIColor),
            1.0, accuracy: 0.01)
        XCTAssertEqual(view.attributedTextAssignments, 1)
        XCTAssertEqual(view.invalidateIntrinsicContentSizeCalls, initialInvalidations)
        XCTAssertEqual(measurer.layouts - startLayouts, 1)
    }

    func testPaintOnlySyntaxHighlightRecolorPreservesFontsAndHeightCache() throws {
        let source = """
            let greeting = "你好世界"
            // 中文注释与说明 👩🏽‍💻
            return greeting
            """
        let plain = TranscriptTextStyle.code(source, spans: [])
        let spans = Highlighter.highlight(code: source, language: .swift)
        let colored = TranscriptTextStyle.code(source, spans: spans)

        let (view, _) = makeTrackingView()
        let coordinator = TranscriptSelectionCoordinator()
        coordinator.update(view, attributed: plain, drafts: nil)
        let initialInvalidations = view.invalidateIntrinsicContentSizeCalls
        XCTAssertGreaterThanOrEqual(initialInvalidations, 1)

        let measurer = TranscriptTextMeasurer.shared
        let startLayouts = measurer.layouts
        let initialSize = coordinator.size(of: view, proposedWidth: 400, wraps: false, hugsContent: false)
        XCTAssertEqual(measurer.layouts - startLayouts, 1)

        let cjkIndex = (source as NSString).range(of: "中文注释").location
        XCTAssertNotEqual(cjkIndex, NSNotFound)
        let fixedCJKFont = try XCTUnwrap(
            view.textStorage.attribute(.font, at: cjkIndex, effectiveRange: nil) as? UIFont)

        // Apply highlighted version: only `.foregroundColor` changed.
        coordinator.update(view, attributed: colored, drafts: nil)

        XCTAssertEqual(view.attributedTextAssignments, 1, "syntax recolor must be paint-only")
        XCTAssertEqual(
            view.invalidateIntrinsicContentSizeCalls, initialInvalidations,
            "syntax recolor must not invalidate size")
        XCTAssertEqual(
            coordinator.size(of: view, proposedWidth: 400, wraps: false, hugsContent: false), initialSize)
        XCTAssertEqual(measurer.layouts - startLayouts, 1, "syntax recolor must preserve height cache")
        XCTAssertEqual(
            view.textStorage.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? UIColor,
            UIColor(Theme.tokenKeyword))
        XCTAssertEqual(
            view.textStorage.attribute(.foregroundColor, at: cjkIndex, effectiveRange: nil) as? UIColor,
            UIColor(Theme.textFaint))
        XCTAssertEqual(
            (view.textStorage.attribute(.font, at: cjkIndex, effectiveRange: nil) as? UIFont)?.fontName,
            fixedCJKFont.fontName,
            "syntax recolor must preserve UIKit's fixed CJK fallback font")

        // Also verify DiffFenceView's highlight pass takes the paint-only path.
        let diff = """
            diff --git a/App.swift b/App.swift
            @@ -1,2 +1,2 @@
            -let old = "旧值"
            +let new = "新值"
            """
        let diffRows = DiffFenceRow.rows(DiffFence.parse(diff))
        let plainDiff = DiffFenceView.buildCodeText(rows: diffRows, spans: [:])
        let diffSpans: [Int: [TokenSpan]] = [
            1: [TokenSpan(range: 0..<3, cls: .keyword)],
            2: [TokenSpan(range: 0..<3, cls: .keyword)],
        ]
        let coloredDiff = DiffFenceView.buildCodeText(rows: diffRows, spans: diffSpans)

        let (diffView, _) = makeTrackingView()
        let diffCoordinator = TranscriptSelectionCoordinator()
        diffCoordinator.update(diffView, attributed: plainDiff, drafts: nil)
        let initialDiffInvalidations = diffView.invalidateIntrinsicContentSizeCalls
        XCTAssertGreaterThanOrEqual(initialDiffInvalidations, 1)
        let diffLayoutsStart = measurer.layouts
        _ = diffCoordinator.size(of: diffView, proposedWidth: 400, wraps: false, hugsContent: false)
        XCTAssertEqual(measurer.layouts - diffLayoutsStart, 1)

        diffCoordinator.update(diffView, attributed: coloredDiff, drafts: nil)
        XCTAssertEqual(diffView.attributedTextAssignments, 1)
        XCTAssertEqual(diffView.invalidateIntrinsicContentSizeCalls, initialDiffInvalidations)
        _ = diffCoordinator.size(of: diffView, proposedWidth: 400, wraps: false, hugsContent: false)
        XCTAssertEqual(measurer.layouts - diffLayoutsStart, 1)
    }

    func testActiveSelectionFreezesPaintOnlyUpdatesThenCatchesUpWithoutReassign() {
        let text = TranscriptTextStyle.inline([InlineRun(text: "正在选择的中文段落内容", style: .plain)])
        let tail = NSRange(location: 4, length: 7)
        let (view, _) = makeTrackingView()
        let coordinator = TranscriptSelectionCoordinator()
        view.delegate = coordinator
        coordinator.update(
            view, attributed: text, drafts: nil,
            veil: [VeilFadeSegment(range: tail, alpha: 0.25)])
        let initialInvalidations = view.invalidateIntrinsicContentSizeCalls
        XCTAssertGreaterThanOrEqual(initialInvalidations, 1)

        let measurer = TranscriptTextMeasurer.shared
        let startLayouts = measurer.layouts
        _ = coordinator.size(of: view, proposedWidth: 300, wraps: true, hugsContent: false)
        XCTAssertEqual(measurer.layouts - startLayouts, 1)

        // Freeze while selected.
        view.selectedRange = NSRange(location: 0, length: 4)
        coordinator.update(view, attributed: text, drafts: nil, veil: [])
        XCTAssertEqual(
            alpha(of: view.textStorage.attribute(.foregroundColor, at: tail.location, effectiveRange: nil) as? UIColor),
            0.25, accuracy: 0.01, "active selection must keep view frozen")

        // Unselect: should catch up paint-only without reassigning attributedText.
        view.selectedRange = NSRange(location: 0, length: 0)
        coordinator.textViewDidChangeSelection(view)
        XCTAssertEqual(
            alpha(of: view.textStorage.attribute(.foregroundColor, at: tail.location, effectiveRange: nil) as? UIColor),
            1.0, accuracy: 0.01)
        XCTAssertEqual(view.attributedTextAssignments, 1)
        XCTAssertEqual(view.invalidateIntrinsicContentSizeCalls, initialInvalidations)
        _ = coordinator.size(of: view, proposedWidth: 300, wraps: true, hugsContent: false)
        XCTAssertEqual(measurer.layouts - startLayouts, 1)
    }

    func testRowVeilAndTimelineScheduleStopTickingWhenSpansExpireAndResumeOnGrowth() throws {
        let veil = RowVeil()
        let t0 = Date(timeIntervalSince1970: 1_700_000_000)

        // Initially idle: no active spans, timeline terminates immediately.
        XCTAssertFalse(veil.hasActiveSpans(at: t0))
        XCTAssertNil(veil.activeUntil(at: t0))
        let idleTicks = Array(VeilTimelineSchedule(deadline: nil).entries(from: t0, mode: .normal))
        XCTAssertEqual(idleTicks, [t0])

        // First streamed chunk arrives.
        veil.noteLength(12, now: t0)
        XCTAssertTrue(veil.hasActiveSpans(at: t0))
        let deadline1 = try XCTUnwrap(veil.activeUntil(at: t0))
        XCTAssertGreaterThan(deadline1, t0)

        let activeTicks = Array(VeilTimelineSchedule(deadline: deadline1).entries(from: t0, mode: .normal))
        XCTAssertGreaterThan(activeTicks.count, 2)
        XCTAssertLessThan(activeTicks.count, 100, "schedule must be finite and stop after deadline")
        let finalTick = try XCTUnwrap(activeTicks.last)
        XCTAssertGreaterThanOrEqual(finalTick, deadline1)

        // At the schedule's final tick, all spans prune and ticking stops —
        // even while `streaming == true` (e.g. tools running).
        XCTAssertFalse(veil.hasActiveSpans(at: finalTick))
        XCTAssertNil(veil.activeUntil(at: finalTick))
        let settled = veil.segments(totalLength: 12, at: finalTick)
        XCTAssertTrue(settled.allSatisfy { $0.alpha == 1 })

        // Repeated calls while idle stay inactive.
        let tIdle = finalTick.addingTimeInterval(5)
        veil.noteLength(12, now: tIdle)
        XCTAssertFalse(veil.hasActiveSpans(at: tIdle))
        XCTAssertNil(veil.activeUntil(at: tIdle))

        // Streaming resumes with new text: veil wakes back up for the delta only.
        veil.noteLength(25, now: tIdle)
        XCTAssertTrue(veil.hasActiveSpans(at: tIdle))
        let deadline2 = try XCTUnwrap(veil.activeUntil(at: tIdle))
        XCTAssertGreaterThan(deadline2, tIdle)

        let resumedSegments = veil.segments(totalLength: 25, at: tIdle)
        XCTAssertEqual(resumedSegments.first?.range, 0..<12)
        XCTAssertEqual(resumedSegments.first?.alpha, 1)
        XCTAssertEqual(resumedSegments.last?.range, 12..<25)
        XCTAssertLessThan(resumedSegments.last?.alpha ?? 1, 1)
    }

    func testProseCodeAndDiffMemosReuseAttributedStringsAndMapUTF16VeilRanges() throws {
        // ProseTextMemo
        let blocks = MarkdownParser.parse("你好 👩🏽‍💻 世界").map(\.block)
        let proseMemo = ProseTextMemo()
        let a = proseMemo.resolve(blocks: blocks, muted: false)
        let b = proseMemo.resolve(blocks: blocks, muted: false)
        XCTAssertTrue(a === b, "unchanged prose blocks must hit cache by pointer identity")
        XCTAssertEqual(proseMemo.builds, 1)

        let veil = RowVeil(seededLength: 4)  // "你好 👩🏽‍💻" = 4 Swift Characters ("你", "好", " ", "👩🏽‍💻")
        let now = Date(timeIntervalSince1970: 1_700_000_000)
        veil.noteLength(proseMemo.characterCount, now: now)
        let fadeSegments = proseMemo.veilSegments(for: veil, at: now)
        XCTAssertEqual(fadeSegments.count, 1)
        let expectedRange = (a.string as NSString).range(of: " 世界")
        XCTAssertEqual(fadeSegments[0].range, expectedRange)

        let muted = proseMemo.resolve(blocks: blocks, muted: true)
        XCTAssertFalse(a === muted)
        XCTAssertEqual(proseMemo.builds, 2)

        // CodeTextMemo
        let codeMemo = CodeTextMemo()
        let c1 = codeMemo.resolve(code: "let x = 1", spans: [], size: MD.codeTextSize, tone: .transcript)
        let c2 = codeMemo.resolve(code: "let x = 1", spans: [], size: MD.codeTextSize, tone: .transcript)
        XCTAssertTrue(c1 === c2)
        XCTAssertEqual(codeMemo.builds, 1)
        let c3 = codeMemo.resolve(
            code: "let x = 1", spans: [[TokenSpan(range: 0..<3, cls: .keyword)]],
            size: MD.codeTextSize, tone: .transcript)
        XCTAssertFalse(c1 === c3)
        XCTAssertEqual(codeMemo.builds, 2)

        // DiffFenceTextMemo
        let diffRows = DiffFenceRow.rows(DiffFence.parse("+let x = 1"))
        let diffMemo = DiffFenceTextMemo()
        let d1 = diffMemo.resolve(rows: diffRows, spans: [:]) {
            DiffFenceView.buildCodeText(rows: diffRows, spans: [:])
        }
        let d2 = diffMemo.resolve(rows: diffRows, spans: [:]) {
            DiffFenceView.buildCodeText(rows: diffRows, spans: [:])
        }
        XCTAssertTrue(d1 === d2)
        XCTAssertEqual(diffMemo.builds, 1)
    }

    func testWorkspaceCodeViewDeduplicatesCJKColorSchemeAndUpdatesHighlightInPlace() throws {
        let source = "line 1 中文\nline 2 简体中文测试\nline 3 ASCII\nline 4 第四行中文\n"
        let (view, _) = makeTrackingView()
        let coordinator = WorkspaceCodeView.Coordinator()

        coordinator.apply(to: view, text: source, readerStyle: false, highlight: 2...2, colorScheme: .dark)
        XCTAssertEqual(view.attributedTextAssignments, 1)

        let line2 = try XCTUnwrap(WorkspaceCodeView.characterRange(of: 2...2, in: source))
        let line4 = try XCTUnwrap(WorkspaceCodeView.characterRange(of: 4...4, in: source))
        XCTAssertEqual(
            view.textStorage.attribute(.backgroundColor, at: line2.location, effectiveRange: nil) as? UIColor,
            UIColor(Theme.accent.opacity(0.14)))
        XCTAssertNil(view.textStorage.attribute(.backgroundColor, at: line4.location, effectiveRange: nil))

        let cjkAtLine4 = (source as NSString).range(of: "第四行").location
        let fixedFont = try XCTUnwrap(
            view.textStorage.attribute(.font, at: cjkAtLine4, effectiveRange: nil) as? UIFont)

        // Identical inputs and Light/Dark switch must NOT rebuild attributedText.
        coordinator.apply(to: view, text: source, readerStyle: false, highlight: 2...2, colorScheme: .dark)
        coordinator.apply(to: view, text: source, readerStyle: false, highlight: 2...2, colorScheme: .light)
        XCTAssertEqual(view.attributedTextAssignments, 1)

        // Changing highlight updates `.backgroundColor` paint-only in place.
        coordinator.apply(to: view, text: source, readerStyle: false, highlight: 4...4, colorScheme: .light)
        XCTAssertEqual(view.attributedTextAssignments, 1, "highlight update must not re-assign attributedText")
        XCTAssertNil(view.textStorage.attribute(.backgroundColor, at: line2.location, effectiveRange: nil))
        XCTAssertEqual(
            view.textStorage.attribute(.backgroundColor, at: line4.location, effectiveRange: nil) as? UIColor,
            UIColor(Theme.accent.opacity(0.14)))
        XCTAssertEqual(
            (view.textStorage.attribute(.font, at: cjkAtLine4, effectiveRange: nil) as? UIFont)?.fontName,
            fixedFont.fontName)
    }
}

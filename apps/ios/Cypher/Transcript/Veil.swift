// Streaming fade-in veil — a port of crates/ui/src/markdown/veil.rs.
//
// Paint-only: newly appended text dissolves in by multiplying a fading alpha
// into its color. Spans split at chunk boundaries and never change layout.
// Fade duration tracks the append cadence (EMA of inter-chunk gaps); a
// re-attach seeds the baseline so already-streamed text never re-fades.

import Foundation
import SwiftUI

final class RowVeil {
    // veil.rs constants.
    static let emaSeedMs: Double = 160
    static let minFadeMs: Double = 120
    static let maxFadeMs: Double = 400
    static let curvePow: Double = 1.6
    static let gapClampMs: Double = 1000

    private struct Span {
        var range: Range<Int>  // character offsets in the row's source text
        var startMs: Double
        var durationMs: Double
    }

    private var spans: [Span] = []
    private var settledLength: Int
    private var emaMs: Double = RowVeil.emaSeedMs
    private var lastAppendMs: Double?

    init(seededLength: Int = 0) {
        settledLength = seededLength
    }

    /// Register growth to `newLength`; the delta becomes a fading span.
    func noteLength(_ newLength: Int, now: Date = Date()) {
        guard newLength > settledLength + spans.map(\.range.count).reduce(0, +) else { return }
        let nowMs = now.timeIntervalSince1970 * 1000
        if let last = lastAppendMs {
            let gap = min(max(0, nowMs - last), Self.gapClampMs)
            emaMs = emaMs * 0.7 + gap * 0.3
        }
        lastAppendMs = nowMs
        let covered = settledLength + spans.map(\.range.count).reduce(0, +)
        // Fast-stream boost: concurrent chunks fade slightly slower.
        let active = spans.filter { nowMs - $0.startMs < $0.durationMs }.count
        let boost = 1 + 0.3 * Double(max(0, active - 2))
        let duration = min(max(emaMs * 3, Self.minFadeMs), Self.maxFadeMs) * boost
        spans.append(Span(range: covered..<newLength, startMs: nowMs, durationMs: duration))
        prune(now: nowMs)
    }

    /// Prunes expired spans and returns the instant the latest still-fading
    /// span will reach alpha 1, or `nil` when all noted text has settled.
    func activeUntil(at now: Date = Date()) -> Date? {
        let nowMs = now.timeIntervalSince1970 * 1000
        prune(now: nowMs)
        guard let maxEndMs = spans.map({ $0.startMs + $0.durationMs }).max() else { return nil }
        return Date(timeIntervalSince1970: maxEndMs / 1000)
    }

    /// Whether any streamed chunk is still fading in at `now`. Prunes expired
    /// spans first so callers can stop ticking once all chunks reach alpha 1.
    func hasActiveSpans(at now: Date = Date()) -> Bool {
        activeUntil(at: now) != nil
    }

    private func prune(now: Double) {
        var absorbed = 0
        for span in spans {
            if now - span.startMs >= span.durationMs {
                absorbed = max(absorbed, span.range.upperBound)
            } else {
                break
            }
        }
        if absorbed > 0 {
            settledLength = max(settledLength, absorbed)
            spans.removeAll { $0.range.upperBound <= absorbed }
        }
    }

    /// Alpha curve: 1 − (1−p)^1.6 — fast attack, soft landing.
    static func opacity(progress: Double) -> Double {
        let p = min(max(progress, 0), 1)
        return 1 - pow(1 - p, curvePow)
    }

    /// The veil as contiguous (range, alpha) segments over a text of
    /// `totalLength` characters — settled text alpha 1, fading spans partial.
    /// Drives the Text-concatenation render path (rounded code washes need
    /// per-segment Text pieces, not AttributedString mutation).
    func segments(totalLength: Int, at now: Date = Date()) -> [(range: Range<Int>, alpha: Double)] {
        let nowMs = now.timeIntervalSince1970 * 1000
        prune(now: nowMs)
        var out: [(Range<Int>, Double)] = []
        var cursor = 0
        for span in spans.sorted(by: { $0.range.lowerBound < $1.range.lowerBound }) {
            let lower = min(span.range.lowerBound, totalLength)
            let upper = min(span.range.upperBound, totalLength)
            if lower > cursor {
                out.append((cursor..<lower, 1))
            }
            if upper > lower {
                let progress = min(max((nowMs - span.startMs) / span.durationMs, 0), 1)
                out.append((lower..<upper, Self.opacity(progress: progress)))
            }
            cursor = max(cursor, upper)
        }
        if cursor < totalLength {
            out.append((cursor..<totalLength, 1))
        }
        return out
    }

    /// Multiply fading alphas into an AttributedString whose characters map
    /// 1:1 onto the veiled source range starting at `sourceOffset`.
    func apply(to attr: inout AttributedString, sourceOffset: Int, at now: Date = Date()) {
        let nowMs = now.timeIntervalSince1970 * 1000
        prune(now: nowMs)
        let length = attr.characters.count
        for span in spans {
            let progress = min(max((nowMs - span.startMs) / span.durationMs, 0), 1)
            if progress >= 1 { continue }
            let alpha = Self.opacity(progress: progress)
            let lo = max(0, span.range.lowerBound - sourceOffset)
            let hi = min(length, span.range.upperBound - sourceOffset)
            guard lo < hi,
                let start = attr.characters.index(attr.startIndex, offsetBy: lo, limitedBy: attr.endIndex),
                let end = attr.characters.index(attr.startIndex, offsetBy: hi, limitedBy: attr.endIndex)
            else { continue }
            for run in attr[start..<end].runs {
                let base: Color = attr[run.range].foregroundColor ?? Theme.text
                // `.opacity` multiplies into the existing alpha — paint only.
                attr[run.range].foregroundColor = base.opacity(alpha)
            }
        }
    }
}

/// Finite timeline schedule for streaming veil fade-ins: ticks at `interval`
/// only until `deadline`, emits one final frame just past `deadline` so every
/// span settles cleanly to alpha 1, and then stops producing dates — even while
/// `streaming` stays `true` (e.g. while tools run).
struct VeilTimelineSchedule: TimelineSchedule, Equatable {
    /// Instant the last active veil span expires, or `nil` when idle.
    let deadline: Date?
    var interval: TimeInterval = 1.0 / 60.0

    func entries(from startDate: Date, mode: TimelineScheduleMode) -> Entries {
        Entries(
            start: startDate, deadline: deadline,
            interval: mode == .lowFrequency ? 1.0 : interval)
    }

    struct Entries: Sequence, IteratorProtocol {
        private let deadline: Date?
        private let interval: TimeInterval
        private var nextDate: Date?

        init(start: Date, deadline: Date?, interval: TimeInterval) {
            self.deadline = deadline
            self.interval = Swift.max(1.0 / 120.0, interval)
            nextDate = start
        }

        mutating func next() -> Date? {
            guard let current = nextDate else { return nil }
            guard let deadline, current < deadline else {
                // Idle or reached/passed the deadline: emit this final tick
                // and terminate so `TimelineView` schedules no further updates.
                nextDate = nil
                return current
            }
            let candidate = current.addingTimeInterval(interval)
            if candidate >= deadline {
                // Step 1 ms past `deadline` so floating-point ms arithmetic
                // guarantees `now - startMs >= durationMs` on the final frame.
                nextDate = deadline.addingTimeInterval(0.001)
            } else {
                nextDate = candidate
            }
            return current
        }
    }
}

// iOS 27.1+ iPhone Duo Vertical Bar and occlusion-region support.
//
// Keeps `IPHONEOS_DEPLOYMENT_TARGET = 26.0` compatibility by guarding every
// iOS 27.1 API (`ToolbarContent.axisBehavior(_:)`, `ToolbarItemAxisBehavior`,
// `GeometryProxy.reservedRegions(kind: .occlusion)`) behind
// `#available(iOS 27.1, *)`. Never calls iOS 27.2/27.3-only APIs.

import SwiftUI

/// Deployment-target-safe mirror of iOS 27.1's `ToolbarItemAxisBehavior`.
enum DuoToolbarAxisBehavior: Hashable, Sendable {
    /// System infers supported axes from item contents.
    case automatic
    /// Only shown in horizontal navigation bars (never offered to a vertical rail).
    case horizontalOnly
    /// Supports both horizontal and vertical bars, preferring vertical placement
    /// when a vertical bar is present (such as iPhone Duo's right Vertical Bar).
    case verticalPreferred
}

extension ToolbarContent {
    /// Explicitly configures Duo vertical/horizontal bar placement on iOS 27.1+
    /// so icon and menu toolbar items are never silently dropped when a vertical
    /// rail is active, while keeping iOS 26.0–27.0 unchanged.
    @ToolbarContentBuilder
    func duoAxisBehavior(_ behavior: DuoToolbarAxisBehavior) -> some ToolbarContent {
        #if os(iOS)
            if #available(iOS 27.1, *) {
                switch behavior {
                case .automatic:
                    axisBehavior(.automatic)
                case .horizontalOnly:
                    axisBehavior(.horizontalOnly)
                case .verticalPreferred:
                    axisBehavior(.verticalPreferred)
                }
            } else {
                self
            }
        #else
            self
        #endif
    }
}

/// Extra edge padding required beyond SwiftUI's `safeAreaInsets` so interactive
/// chrome clears active hardware/system occlusion regions (such as Duo's right
/// Vertical Bar or camera cutout). Always `.zero` on standard iPhone and iPad.
struct OcclusionInsets: Equatable, Hashable, Sendable {
    var top: CGFloat = 0
    var leading: CGFloat = 0
    var bottom: CGFloat = 0
    var trailing: CGFloat = 0

    static let zero = OcclusionInsets()

    var isZero: Bool {
        top == 0 && leading == 0 && bottom == 0 && trailing == 0
    }

    var edgeInsets: EdgeInsets {
        EdgeInsets(top: top, leading: leading, bottom: bottom, trailing: trailing)
    }

    /// Pure calculation of additional padding beyond `safeAreaInsets` needed to
    /// clear every occlusion rect inside `bounds`.
    ///
    /// - Parameters:
    ///   - bounds: Local container bounds in the same coordinate space as `occlusions`.
    ///   - safeAreaInsets: Safe area insets already reserved inside `bounds`.
    ///     Pass `EdgeInsets()` when `bounds` is already the safe content box.
    ///   - occlusions: Active occlusion frames in `bounds`' coordinate space.
    /// - Returns: Non-negative extra insets only where an occlusion actually
    ///   intrudes past `safeAreaInsets` into the usable content rectangle.
    static func compute(
        bounds: CGRect,
        safeAreaInsets: EdgeInsets,
        occlusions: [CGRect]
    ) -> OcclusionInsets {
        guard bounds.width > 0, bounds.height > 0, !occlusions.isEmpty else {
            return .zero
        }
        let safeLeading = max(0, safeAreaInsets.leading)
        let safeTrailing = max(0, safeAreaInsets.trailing)
        let safeTop = max(0, safeAreaInsets.top)
        let safeBottom = max(0, safeAreaInsets.bottom)

        let safeWidth = bounds.width - safeLeading - safeTrailing
        let safeHeight = bounds.height - safeTop - safeBottom
        guard safeWidth > 0, safeHeight > 0 else {
            return .zero
        }

        let safeRect = CGRect(
            x: bounds.minX + safeLeading,
            y: bounds.minY + safeTop,
            width: safeWidth,
            height: safeHeight)

        var result = OcclusionInsets.zero

        for raw in occlusions {
            guard !raw.isNull, !raw.isEmpty else { continue }
            let hit = raw.intersection(bounds)
            guard !hit.isNull, !hit.isEmpty else { continue }

            let intrusion = hit.intersection(safeRect)
            guard !intrusion.isNull, !intrusion.isEmpty else { continue }

            // Never collapse the layout if a synthetic/degenerate rect covers most of the canvas.
            if intrusion.width > safeRect.width * 0.5 && intrusion.height > safeRect.height * 0.5 {
                continue
            }

            let fromLeading = max(0, intrusion.maxX - safeRect.minX)
            let fromTrailing = max(0, safeRect.maxX - intrusion.minX)
            let fromTop = max(0, intrusion.maxY - safeRect.minY)
            let fromBottom = max(0, safeRect.maxY - intrusion.minY)

            let minDepth = min(min(fromLeading, fromTrailing), min(fromTop, fromBottom))
            guard minDepth > 0 else { continue }

            let prefersHorizontal = hit.height > hit.width
            if prefersHorizontal {
                if fromTrailing == minDepth {
                    result.trailing = max(result.trailing, fromTrailing)
                } else if fromLeading == minDepth {
                    result.leading = max(result.leading, fromLeading)
                } else if fromTop == minDepth {
                    result.top = max(result.top, fromTop)
                } else {
                    result.bottom = max(result.bottom, fromBottom)
                }
            } else {
                if fromTop == minDepth {
                    result.top = max(result.top, fromTop)
                } else if fromBottom == minDepth {
                    result.bottom = max(result.bottom, fromBottom)
                } else if fromTrailing == minDepth {
                    result.trailing = max(result.trailing, fromTrailing)
                } else {
                    result.leading = max(result.leading, fromLeading)
                }
            }
        }

        return result
    }
}

extension GeometryProxy {
    /// Returns extra occlusion padding needed beyond this proxy's usable frame
    /// using iOS 27.1's `reservedRegions(kind: .occlusion)`.
    ///
    /// Pass `ignoresSafeArea: false` (default) when this `GeometryReader` is
    /// already inset by SwiftUI's safe area, or `true` when it is full-bleed.
    func duoOcclusionInsets(ignoresSafeArea: Bool = false) -> OcclusionInsets {
        #if os(iOS)
            if #available(iOS 27.1, *) {
                let rects = reservedRegions(kind: .occlusion)
                    .filter(\.isActive)
                    .map(\.frame)
                return OcclusionInsets.compute(
                    bounds: CGRect(origin: .zero, size: size),
                    safeAreaInsets: ignoresSafeArea ? safeAreaInsets : EdgeInsets(),
                    occlusions: rects)
            }
        #endif
        return .zero
    }
}

extension EnvironmentValues {
    /// Extra occlusion clearance beyond SwiftUI's `safeAreaInsets` measured at
    /// the root shell (`.zero` on standard iPhone/iPad and inside containers
    /// that have already applied it).
    @Entry var duoOcclusionInsets: OcclusionInsets = .zero
}

/// Geometry metrics captured by session/new-session views to size the inline
/// `.principal` title cleanly on both standard iPhone horizontal bars and
/// iPhone Duo's folded portrait Vertical Bar.
struct SessionViewMetrics: Equatable, Sendable {
    var width: CGFloat
    var height: CGFloat
    var trailingSafeArea: CGFloat
}

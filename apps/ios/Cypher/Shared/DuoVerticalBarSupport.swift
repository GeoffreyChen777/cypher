// iOS 27.1+ iPhone Duo Vertical Bar and occlusion-region support.
//
// Keeps `IPHONEOS_DEPLOYMENT_TARGET = 26.0` compatibility by guarding every
// iOS 27.1 API (`ToolbarContent.axisBehavior(_:)`, `ToolbarItemAxisBehavior`,
// `GeometryProxy.reservedRegions(kind: .occlusion)`) behind
// `#available(iOS 27.1, *)`. Never calls iOS 27.2/27.3-only APIs.

import SwiftUI
#if canImport(UIKit)
    import UIKit
#endif

/// Deployment-target-safe mirror of iOS 27.1's `UIVerticalBarEdge`.
enum DuoVerticalBarEdge: Equatable, Hashable, Sendable {
    case unspecified
    case leading
    case trailing
}

/// Geometry of iPhone Duo's system vertical bar strip (where the clock and
/// signal ring live) so tablet/Duo shells can dock native Liquid Glass vertical
/// action pills directly below the status cluster without overlapping it.
struct DuoVerticalRailMetrics: Equatable, Sendable {
    var edge: DuoVerticalBarEdge = .unspecified
    var laneWidth: CGFloat = 0
    /// Distance from the physical outer screen edge (`leading` or `trailing`)
    /// to the horizontal center of the status cluster.
    var centerFromEdge: CGFloat = 0
    /// Vertical offset from the physical top screen edge where vertical bar
    /// buttons should start (clear below the status ring).
    var contentTopY: CGFloat = 0

    static let none = DuoVerticalRailMetrics()

    var isActive: Bool {
        edge != .unspecified && laneWidth >= 48
    }

    /// Pure calculation of the vertical rail's anchor center and top clearance
    /// from full-window bounds, window safe area insets, and active occlusion
    /// rects (`reservedRegions(kind: .occlusion)`).
    static func resolve(
        edge: DuoVerticalBarEdge,
        fullBounds: CGRect,
        safeAreaInsets: EdgeInsets,
        occlusions: [CGRect]
    ) -> DuoVerticalRailMetrics {
        guard edge != .unspecified, fullBounds.width > 0, fullBounds.height > 0 else {
            return .none
        }
        let laneWidth = edge == .trailing ? safeAreaInsets.trailing : safeAreaInsets.leading
        guard laneWidth >= 48 else { return .none }

        let laneReach = max(laneWidth, 96)
        let upperLimitY = fullBounds.minY + fullBounds.height * 0.45
        let statusHits = occlusions.filter { rect in
            guard !rect.isNull, !rect.isEmpty, rect.minY < upperLimitY else { return false }
            switch edge {
            case .trailing:
                return rect.midX >= fullBounds.maxX - laneReach
            case .leading:
                return rect.midX <= fullBounds.minX + laneReach
            case .unspecified:
                return false
            }
        }

        let centerFromEdge: CGFloat
        let contentTopY: CGFloat
        if !statusHits.isEmpty {
            let avgMidX = statusHits.map(\.midX).reduce(0, +) / CGFloat(statusHits.count)
            let rawCenter = edge == .trailing ? (fullBounds.maxX - avgMidX) : (avgMidX - fullBounds.minX)
            centerFromEdge = min(max(rawCenter, 28), max(laneWidth, 56))
            let maxY = statusHits.map(\.maxY).max() ?? 0
            contentTopY = max(122, maxY - fullBounds.minY + 18)
        } else {
            // Unfolded iPhone Duo landscape centers the status cluster ~48pt
            // from the physical edge inside an ~84–96pt trailing safe area.
            centerFromEdge = max(44, min(laneWidth * 0.56, laneWidth - 24))
            contentTopY = max(122, safeAreaInsets.top + 122)
        }

        return DuoVerticalRailMetrics(
            edge: edge,
            laneWidth: laneWidth,
            centerFromEdge: centerFromEdge,
            contentTopY: contentTopY)
    }
}

/// Observes iPhone Duo's window-level vertical bar edge, safe area lane, and
/// active occlusion regions (`UIView.reservedRegions(kind: .occlusion)`) on
/// iOS 27.1+, reporting `.none` on iPad, standard iPhone, and iOS 26.
struct DuoVerticalBarMetricsProbe: UIViewRepresentable {
    let layoutTrigger: CGSize
    let onChange: (DuoVerticalRailMetrics) -> Void

    func makeUIView(context: Context) -> ProbeView {
        let view = ProbeView()
        view.onChange = onChange
        return view
    }

    func updateUIView(_ uiView: ProbeView, context: Context) {
        uiView.onChange = onChange
        uiView.reportCurrentMetrics()
    }

    final class ProbeView: UIView {
        var onChange: ((DuoVerticalRailMetrics) -> Void)?
        private var lastReported: DuoVerticalRailMetrics?

        override init(frame: CGRect) {
            super.init(frame: frame)
            isUserInteractionEnabled = false
            backgroundColor = .clear
            if #available(iOS 27.1, *) {
                registerForTraitChanges(UITraitCollection.systemTraitsAffectingVerticalBarEdge) {
                    (self: ProbeView, _) in
                    self.reportCurrentMetrics()
                }
            }
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) {
            fatalError("init(coder:) has not been implemented")
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            reportCurrentMetrics()
        }

        override func safeAreaInsetsDidChange() {
            super.safeAreaInsetsDidChange()
            reportCurrentMetrics()
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            reportCurrentMetrics()
        }

        func reportCurrentMetrics() {
            let metrics: DuoVerticalRailMetrics
            if #available(iOS 27.1, *), let window {
                let edge: DuoVerticalBarEdge
                switch window.traitCollection.verticalBarEdge {
                case .leading: edge = .leading
                case .trailing: edge = .trailing
                case .unspecified: edge = .unspecified
                @unknown default: edge = .unspecified
                }
                let uiInsets = window.safeAreaInsets
                let isRTL = window.effectiveUserInterfaceLayoutDirection == .rightToLeft
                let safeInsets = EdgeInsets(
                    top: uiInsets.top,
                    leading: isRTL ? uiInsets.right : uiInsets.left,
                    bottom: uiInsets.bottom,
                    trailing: isRTL ? uiInsets.left : uiInsets.right)
                let occlusions = window.reservedRegions(kind: .occlusion)
                    .filter(\.isActive)
                    .map(\.frame)
                metrics = DuoVerticalRailMetrics.resolve(
                    edge: edge,
                    fullBounds: window.bounds,
                    safeAreaInsets: safeInsets,
                    occlusions: occlusions)
            } else {
                metrics = .none
            }
            guard metrics != lastReported else { return }
            lastReported = metrics
            DispatchQueue.main.async { [weak self] in
                self?.onChange?(metrics)
            }
        }
    }
}

/// Hosts the active center-canvas screen's primary actions inside iPhone Duo's
/// system vertical bar strip (parallel to `DetailInspector`).
@MainActor
@Observable
final class DuoVerticalRailHost {
    private(set) var owner: String?
    private(set) var primaryContent: AnyView?
    /// Instrumentation counters for tests verifying rail stability across topic switches.
    @ObservationIgnored private(set) var presentCount = 0
    @ObservationIgnored private(set) var withdrawCount = 0

    func present(owner: String, content: AnyView) {
        presentCount += 1
        self.owner = owner
        self.primaryContent = content
    }

    func withdraw(owner: String) {
        guard self.owner == owner else { return }
        withdrawCount += 1
        self.owner = nil
        self.primaryContent = nil
    }
}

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

    /// Resolves iPhone Duo's vertical bar rail metrics from a full-bleed
    /// (`ignoresSafeArea()`) `GeometryReader`.
    func duoVerticalRailMetrics(edge: DuoVerticalBarEdge) -> DuoVerticalRailMetrics {
        guard edge != .unspecified else { return .none }
        #if os(iOS)
            let occlusions: [CGRect]
            if #available(iOS 27.1, *) {
                occlusions = reservedRegions(kind: .occlusion)
                    .filter(\.isActive)
                    .map(\.frame)
            } else {
                occlusions = []
            }
            return DuoVerticalRailMetrics.resolve(
                edge: edge,
                fullBounds: CGRect(origin: .zero, size: size),
                safeAreaInsets: safeAreaInsets,
                occlusions: occlusions)
        #else
            return .none
        #endif
    }
}

extension EnvironmentValues {
    /// Extra occlusion clearance beyond SwiftUI's `safeAreaInsets` measured at
    /// the root shell (`.zero` on standard iPhone/iPad and inside containers
    /// that have already applied it).
    @Entry var duoOcclusionInsets: OcclusionInsets = .zero
    /// Active iPhone Duo vertical bar rail geometry (`.none` on iPad and
    /// standard iPhone).
    @Entry var duoVerticalRail: DuoVerticalRailMetrics = .none
    /// Vertical bar action host for the active center-canvas screen on iPhone Duo.
    @Entry var duoVerticalRailHost: DuoVerticalRailHost? = nil
}

/// Geometry metrics captured by session/new-session views to size the inline
/// `.principal` title cleanly on both standard iPhone horizontal bars and
/// iPhone Duo's folded portrait Vertical Bar.
struct SessionViewMetrics: Equatable, Sendable {
    var width: CGFloat
    var height: CGFloat
    var trailingSafeArea: CGFloat
}

// Artifact viewer — Fusion 2 (zero top bar, full-bleed seamless web canvas,
// corner-floating adaptive Liquid Glass capsules).
//
// Works seamlessly both full-screen (iPhone, Duo folded, and Duo/iPad expanded
// full-screen) and hosted inside the tablet/Duo Right Detail Panel card beside
// the chat. A named page follows its revisions (`ArtifactShelf`): one landing
// while it is open reloads it in place.
//
// Pages load as text with no base URL into a non-persistent store, so they
// can't read the app's files or keep state between openings; scripts and
// stylesheets from the web load, and clicked web links open in Safari.

import SwiftUI
import UIKit
import WebKit

/// Environment action opening an HTML/SVG artifact page in the tablet/Duo Right
/// Detail Panel when hosted in the center canvas; `nil` on compact phones and
/// nested right-panel sessions (which present full screen instead).
struct OpenArtifactAction {
    let perform: (ArtifactPage, ArtifactShelf?) -> Void

    func callAsFunction(_ page: ArtifactPage, shelf: ArtifactShelf? = nil) {
        perform(page, shelf)
    }
}

extension EnvironmentValues {
    @Entry var openArtifact: OpenArtifactAction? = nil
}

extension Notification.Name {
    /// Demo-only notification used by `-demo-panel-script` to scroll the active
    /// `ArtifactWebView` deterministically for visual verification.
    static let cypherDemoScrollArtifact = Notification.Name("cypher.demo.scrollArtifact")
}

// MARK: - Backdrop sampling & luminance

/// Sampled opaque sRGB backdrop color of a rendered artifact page, driving
/// seamless overscroll / card edges, adaptive Liquid Glass chrome scheme, and
/// full-screen status bar contrast.
struct ArtifactBackdrop: Equatable, Hashable, Sendable {
    let red: Double
    let green: Double
    let blue: Double

    static let white = ArtifactBackdrop(red: 1, green: 1, blue: 1)
    static let darkCanvas = ArtifactBackdrop(red: 0x12 / 255.0, green: 0x12 / 255.0, blue: 0x12 / 255.0)
    static let svgDark = ArtifactBackdrop(red: 0x14 / 255.0, green: 0x14 / 255.0, blue: 0x16 / 255.0)
    static let svgCheckerLight = ArtifactBackdrop(red: 0xF4 / 255.0, green: 0xF4 / 255.0, blue: 0xF6 / 255.0)
    static let svgCheckerDark = ArtifactBackdrop(red: 0x1C / 255.0, green: 0x1C / 255.0, blue: 0x20 / 255.0)

    init(red: Double, green: Double, blue: Double) {
        self.red = min(max(red, 0), 1)
        self.green = min(max(green, 0), 1)
        self.blue = min(max(blue, 0), 1)
    }

    /// Relative luminance (`L = 0.2126*R + 0.7152*G + 0.0722*B`).
    var luminance: Double {
        0.2126 * red + 0.7152 * green + 0.0722 * blue
    }

    /// True when the page top backdrop reads light (dark ink / light Liquid Glass).
    var isLight: Bool { luminance >= 0.5 }

    var uiColor: UIColor {
        UIColor(red: red, green: green, blue: blue, alpha: 1)
    }

    var color: Color {
        Color(red: red, green: green, blue: blue)
    }

    /// Source-over composites a translucent foreground layer onto an opaque base.
    static func composite(
        _ foreground: ArtifactBackdrop, alpha: Double, over background: ArtifactBackdrop
    ) -> ArtifactBackdrop {
        let a = min(max(alpha, 0), 1)
        let inv = 1 - a
        return ArtifactBackdrop(
            red: foreground.red * a + background.red * inv,
            green: foreground.green * a + background.green * inv,
            blue: foreground.blue * a + background.blue * inv)
    }

    /// Resolves the page's effective top backdrop in strict priority order:
    /// 1. `<meta name="theme-color">` (if valid & non-transparent)
    /// 2. `elementFromPoint(w/2, 8)` bubbling up through ancestors (first opaque,
    ///    compositing any translucent overlays above it)
    /// 3. `body` computed background
    /// 4. `documentElement` computed background
    /// 5. `fallback` (WebKit default `#ffffff`, or dark canvas when opted into dark color-scheme)
    static func resolve(
        themeColor: String?,
        topElementColors: [String],
        bodyColor: String?,
        documentElementColor: String?,
        fallback: ArtifactBackdrop = .white
    ) -> ArtifactBackdrop {
        if let themeColor, let parsed = parseCSSColor(themeColor), parsed.alpha > 0.01 {
            return parsed.alpha >= 0.99
                ? parsed.backdrop : composite(parsed.backdrop, alpha: parsed.alpha, over: fallback)
        }

        // Base canvas from documentElement -> body -> fallback.
        var base = fallback
        if let html = documentElementColor.flatMap(parseCSSColor), html.alpha > 0.01 {
            base = html.alpha >= 0.99 ? html.backdrop : composite(html.backdrop, alpha: html.alpha, over: base)
        }
        if let body = bodyColor.flatMap(parseCSSColor), body.alpha > 0.01 {
            base = body.alpha >= 0.99 ? body.backdrop : composite(body.backdrop, alpha: body.alpha, over: base)
        }

        // Walk top-down from elementFromPoint(w/2, 8) until the first opaque surface,
        // remembering any translucent surfaces above it so we composite in paint order.
        var translucentAbove: [(backdrop: ArtifactBackdrop, alpha: Double)] = []
        var opaqueHit: ArtifactBackdrop?
        for raw in topElementColors {
            guard let parsed = parseCSSColor(raw), parsed.alpha > 0.01 else { continue }
            if parsed.alpha >= 0.99 {
                opaqueHit = parsed.backdrop
                break
            }
            translucentAbove.append(parsed)
        }

        var result = opaqueHit ?? base
        for layer in translucentAbove.reversed() {
            result = composite(layer.backdrop, alpha: layer.alpha, over: result)
        }
        return result
    }

    /// Parses CSS hex (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`), `rgb(...)`,
    /// `rgba(...)`, CSS Color 4 `color(srgb ...)` / `color(display-p3 ...)`,
    /// `transparent`, and common CSS named colors.
    static func parseCSSColor(_ raw: String) -> (backdrop: ArtifactBackdrop, alpha: Double)? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !trimmed.isEmpty else { return nil }
        if trimmed == "transparent" {
            return (.white, 0)
        }
        if trimmed.hasPrefix("#") {
            return parseHex(String(trimmed.dropFirst()))
        }
        if trimmed.hasPrefix("rgba(") && trimmed.hasSuffix(")") {
            return parseRGBFunction(String(trimmed.dropFirst(5).dropLast()))
        }
        if trimmed.hasPrefix("rgb(") && trimmed.hasSuffix(")") {
            return parseRGBFunction(String(trimmed.dropFirst(4).dropLast()))
        }
        if trimmed.hasPrefix("color(") && trimmed.hasSuffix(")") {
            return parseColorFunction(String(trimmed.dropFirst(6).dropLast()))
        }
        if let named = namedColors[trimmed] {
            return (named, 1)
        }
        return nil
    }

    /// Pre-load heuristic backdrop to prevent white flashes before WebKit finishes
    /// its first paint (e.g., dark pages or dark SVG canvases in dark mode).
    static func initialGuess(
        for page: ArtifactPage, svgBackdrop: ArtifactSVGBackdrop, appIsDark: Bool
    ) -> ArtifactBackdrop {
        if page.kind == .svg {
            return svgBackdrop.backdrop(appIsDark: appIsDark)
        }
        let html = page.code
        if let theme = extractMetaThemeColor(from: html, appIsDark: appIsDark),
            let parsed = parseCSSColor(theme), parsed.alpha > 0.01
        {
            return parsed.alpha >= 0.99
                ? parsed.backdrop : composite(parsed.backdrop, alpha: parsed.alpha, over: .white)
        }
        let lower = html.lowercased()
        if appIsDark,
            lower.contains("prefers-color-scheme: dark")
                || lower.contains("prefers-color-scheme:dark")
                || hasDarkColorSchemeDeclaration(in: lower)
        {
            return .darkCanvas
        }
        if let bodyBg = extractExplicitBodyOrRootBackground(from: html),
            let parsed = parseCSSColor(bodyBg), parsed.alpha > 0.01
        {
            return parsed.alpha >= 0.99
                ? parsed.backdrop : composite(parsed.backdrop, alpha: parsed.alpha, over: .white)
        }
        return .white
    }

    // MARK: - CSS color parsers

    private static func parseHex(_ hex: String) -> (backdrop: ArtifactBackdrop, alpha: Double)? {
        let chars = Array(hex)
        func hexByte(_ a: Character, _ b: Character) -> Double? {
            guard let v = UInt8(String([a, b]), radix: 16) else { return nil }
            return Double(v) / 255.0
        }
        switch chars.count {
        case 3:
            guard let r = hexByte(chars[0], chars[0]),
                let g = hexByte(chars[1], chars[1]),
                let b = hexByte(chars[2], chars[2])
            else { return nil }
            return (ArtifactBackdrop(red: r, green: g, blue: b), 1)
        case 4:
            guard let r = hexByte(chars[0], chars[0]),
                let g = hexByte(chars[1], chars[1]),
                let b = hexByte(chars[2], chars[2]),
                let a = hexByte(chars[3], chars[3])
            else { return nil }
            return (ArtifactBackdrop(red: r, green: g, blue: b), a)
        case 6:
            guard let r = hexByte(chars[0], chars[1]),
                let g = hexByte(chars[2], chars[3]),
                let b = hexByte(chars[4], chars[5])
            else { return nil }
            return (ArtifactBackdrop(red: r, green: g, blue: b), 1)
        case 8:
            guard let r = hexByte(chars[0], chars[1]),
                let g = hexByte(chars[2], chars[3]),
                let b = hexByte(chars[4], chars[5]),
                let a = hexByte(chars[6], chars[7])
            else { return nil }
            return (ArtifactBackdrop(red: r, green: g, blue: b), a)
        default:
            return nil
        }
    }

    private static func parseRGBFunction(_ inner: String) -> (backdrop: ArtifactBackdrop, alpha: Double)? {
        let normalized = inner.replacingOccurrences(of: "/", with: " ")
        let tokens = normalized.split { $0 == "," || $0.isWhitespace }.map(String.init)
        guard tokens.count == 3 || tokens.count == 4 else { return nil }
        guard let r = parseChannel(tokens[0]),
            let g = parseChannel(tokens[1]),
            let b = parseChannel(tokens[2])
        else { return nil }
        let alpha: Double
        if tokens.count == 4 {
            guard let a = parseAlpha(tokens[3]) else { return nil }
            alpha = a
        } else {
            alpha = 1
        }
        return (ArtifactBackdrop(red: r, green: g, blue: b), alpha)
    }

    private static func parseColorFunction(_ inner: String) -> (backdrop: ArtifactBackdrop, alpha: Double)? {
        let normalized = inner.replacingOccurrences(of: "/", with: " ")
        let tokens = normalized.split { $0.isWhitespace }.map(String.init)
        guard tokens.count == 4 || tokens.count == 5 else { return nil }
        let space = tokens[0]
        guard space == "srgb" || space == "display-p3" || space == "srgb-linear" else { return nil }
        guard let r = parseUnitComponent(tokens[1]),
            let g = parseUnitComponent(tokens[2]),
            let b = parseUnitComponent(tokens[3])
        else { return nil }
        let alpha: Double
        if tokens.count == 5 {
            guard let a = parseAlpha(tokens[4]) else { return nil }
            alpha = a
        } else {
            alpha = 1
        }
        return (ArtifactBackdrop(red: r, green: g, blue: b), alpha)
    }

    private static func parseChannel(_ token: String) -> Double? {
        if token.hasSuffix("%"), let pct = Double(token.dropLast()) {
            return min(max(pct / 100.0, 0), 1)
        }
        guard let val = Double(token) else { return nil }
        return min(max(val / 255.0, 0), 1)
    }

    private static func parseUnitComponent(_ token: String) -> Double? {
        if token.hasSuffix("%"), let pct = Double(token.dropLast()) {
            return min(max(pct / 100.0, 0), 1)
        }
        guard let val = Double(token) else { return nil }
        return min(max(val, 0), 1)
    }

    private static func parseAlpha(_ token: String) -> Double? {
        if token.hasSuffix("%"), let pct = Double(token.dropLast()) {
            return min(max(pct / 100.0, 0), 1)
        }
        guard let val = Double(token) else { return nil }
        return min(max(val, 0), 1)
    }

    private static func hasDarkColorSchemeDeclaration(in lowerHTML: String) -> Bool {
        var search = lowerHTML.startIndex..<lowerHTML.endIndex
        while let range = lowerHTML.range(of: "color-scheme", range: search) {
            let tail = lowerHTML[range.upperBound...]
            if let end = tail.firstIndex(where: { $0 == ";" || $0 == "}" || $0 == "\n" || $0 == "\"" }) {
                if tail[..<end].contains("dark") { return true }
                search = end..<lowerHTML.endIndex
            } else {
                return tail.contains("dark")
            }
        }
        return false
    }

    private static func extractMetaThemeColor(from html: String, appIsDark: Bool) -> String? {
        let pattern = #"<meta\b[^>]*name\s*=\s*["']?theme-color["']?[^>]*>"#
        guard let regex = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive]) else { return nil }
        let ns = html as NSString
        let matches = regex.matches(in: html, range: NSRange(location: 0, length: ns.length))
        for match in matches {
            let tag = ns.substring(with: match.range)
            if let media = extractHTMLAttribute("media", from: tag)?.lowercased() {
                if media.contains("dark") && !appIsDark { continue }
                if media.contains("light") && appIsDark { continue }
            }
            if let content = extractHTMLAttribute("content", from: tag), !content.isEmpty {
                return content
            }
        }
        return nil
    }

    private static func extractHTMLAttribute(_ name: String, from tag: String) -> String? {
        let pattern = #"\b"# + name + #"\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#
        guard let regex = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive]) else { return nil }
        let ns = tag as NSString
        guard let match = regex.firstMatch(in: tag, range: NSRange(location: 0, length: ns.length)) else { return nil }
        for group in 1...3 {
            let r = match.range(at: group)
            if r.location != NSNotFound {
                return ns.substring(with: r).trimmingCharacters(in: .whitespacesAndNewlines)
            }
        }
        return nil
    }

    private static func extractExplicitBodyOrRootBackground(from html: String) -> String? {
        let pattern = #"(?:^|[\s,}>])(?:body|html)\s*\{[^}]*background(?:-color)?\s*:\s*([^;}\n!]+)"#
        guard let regex = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive]) else { return nil }
        let ns = html as NSString
        let matches = regex.matches(in: html, range: NSRange(location: 0, length: ns.length))
        for match in matches {
            let range = match.range(at: 1)
            guard range.location != NSNotFound else { continue }
            let raw = ns.substring(with: range).trimmingCharacters(in: .whitespacesAndNewlines)
            // First token handles shorthand `background: #0b0b0c no-repeat ...`.
            let firstToken = raw.split(whereSeparator: \.isWhitespace).first.map(String.init) ?? raw
            if parseCSSColor(raw) != nil { return raw }
            if parseCSSColor(firstToken) != nil { return firstToken }
        }
        return nil
    }

    private static let namedColors: [String: ArtifactBackdrop] = [
        "white": .white,
        "black": ArtifactBackdrop(red: 0, green: 0, blue: 0),
        "ivory": ArtifactBackdrop(red: 1, green: 1, blue: 0xF0 / 255.0),
        "snow": ArtifactBackdrop(red: 1, green: 0xFA / 255.0, blue: 0xFA / 255.0),
        "linen": ArtifactBackdrop(red: 0xFA / 255.0, green: 0xF0 / 255.0, blue: 0xE6 / 255.0),
        "beige": ArtifactBackdrop(red: 0xF5 / 255.0, green: 0xF5 / 255.0, blue: 0xDC / 255.0),
        "whitesmoke": ArtifactBackdrop(red: 0xF5 / 255.0, green: 0xF5 / 255.0, blue: 0xF5 / 255.0),
        "ghostwhite": ArtifactBackdrop(red: 0xF8 / 255.0, green: 0xF8 / 255.0, blue: 1),
        "aliceblue": ArtifactBackdrop(red: 0xF0 / 255.0, green: 0xF8 / 255.0, blue: 1),
        "navy": ArtifactBackdrop(red: 0, green: 0, blue: 0x80 / 255.0),
        "midnightblue": ArtifactBackdrop(red: 0x19 / 255.0, green: 0x19 / 255.0, blue: 0x70 / 255.0),
        "darkblue": ArtifactBackdrop(red: 0, green: 0, blue: 0x8B / 255.0),
        "darkslategray": ArtifactBackdrop(red: 0x2F / 255.0, green: 0x4F / 255.0, blue: 0x4F / 255.0),
        "darkslategrey": ArtifactBackdrop(red: 0x2F / 255.0, green: 0x4F / 255.0, blue: 0x4F / 255.0),
        "slategray": ArtifactBackdrop(red: 0x70 / 255.0, green: 0x80 / 255.0, blue: 0x90 / 255.0),
        "slategrey": ArtifactBackdrop(red: 0x70 / 255.0, green: 0x80 / 255.0, blue: 0x90 / 255.0),
        "gray": ArtifactBackdrop(red: 0x80 / 255.0, green: 0x80 / 255.0, blue: 0x80 / 255.0),
        "grey": ArtifactBackdrop(red: 0x80 / 255.0, green: 0x80 / 255.0, blue: 0x80 / 255.0),
        "silver": ArtifactBackdrop(red: 0xC0 / 255.0, green: 0xC0 / 255.0, blue: 0xC0 / 255.0),
        "lightgray": ArtifactBackdrop(red: 0xD3 / 255.0, green: 0xD3 / 255.0, blue: 0xD3 / 255.0),
        "lightgrey": ArtifactBackdrop(red: 0xD3 / 255.0, green: 0xD3 / 255.0, blue: 0xD3 / 255.0),
        "red": ArtifactBackdrop(red: 1, green: 0, blue: 0),
        "green": ArtifactBackdrop(red: 0, green: 0x80 / 255.0, blue: 0),
        "blue": ArtifactBackdrop(red: 0, green: 0, blue: 1),
    ]
}

// MARK: - SVG canvas backdrops & viewer state

/// Selectable canvas surface behind SVG artifacts.
enum ArtifactSVGBackdrop: String, CaseIterable, Hashable, Sendable {
    case light
    case dark
    case checkerboard

    var label: String {
        switch self {
        case .light: "Light"
        case .dark: "Dark"
        case .checkerboard: "Checkerboard"
        }
    }

    var symbol: String {
        switch self {
        case .light: "sun.max"
        case .dark: "moon"
        case .checkerboard: "checkerboard.rectangle"
        }
    }

    func backdrop(appIsDark: Bool) -> ArtifactBackdrop {
        switch self {
        case .light: .white
        case .dark: .svgDark
        case .checkerboard: appIsDark ? .svgCheckerDark : .svgCheckerLight
        }
    }
}

/// Preserved viewer presentation state handed seamlessly across right-panel
/// <-> full-screen transitions.
struct ArtifactViewerState: Equatable, Hashable, Sendable {
    var showsSource: Bool
    var svgBackdrop: ArtifactSVGBackdrop?
    var wrapSource: Bool

    init(showsSource: Bool = false, svgBackdrop: ArtifactSVGBackdrop? = nil, wrapSource: Bool = false) {
        self.showsSource = showsSource
        self.svgBackdrop = svgBackdrop
        self.wrapSource = wrapSource
    }
}

/// Source view summary metrics (kind, line count, byte size).
enum ArtifactSourceMetrics {
    static func lineCount(of code: String) -> Int {
        guard !code.isEmpty else { return 0 }
        return code.split(separator: "\n", omittingEmptySubsequences: false).count
    }

    static func summary(kind: ArtifactKind, code: String) -> String {
        let count = lineCount(of: code)
        let lines = count == 1 ? "1 line" : "\(count) lines"
        let bytes = ByteCountFormatter.string(fromByteCount: Int64(code.utf8.count), countStyle: .file)
        return "\(kind.label) · \(lines) · \(bytes)"
    }
}

/// Temporary file exporter for `ShareLink` (.html / .svg).
enum ArtifactExportFile {
    static func write(page: ArtifactPage) -> URL? {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("shared-artifacts", isDirectory: true)
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let ext = page.kind == .svg ? "svg" : "html"
        let raw = page.title.trimmingCharacters(in: .whitespacesAndNewlines)
        let sanitized =
            raw
            .replacingOccurrences(of: "/", with: "-")
            .replacingOccurrences(of: ":", with: "-")
        let stem = sanitized.isEmpty ? (page.kind == .svg ? "image" : "page") : sanitized
        let filename = stem.lowercased().hasSuffix(".\(ext)") ? stem : "\(stem).\(ext)"
        let url = folder.appendingPathComponent(filename)
        do {
            try Data(page.code.utf8).write(to: url, options: .atomic)
            return url
        } catch {
            return nil
        }
    }
}

// MARK: - Fusion 2 ArtifactViewer

struct ArtifactViewer: View {
    private let opened: ArtifactPage
    /// The chat's named pages; nil shows `opened` as it was.
    private let shelf: ArtifactShelf?
    /// True when rendered directly inside the tablet/Duo Right Detail Panel
    /// card (zero top bar, 4-action glass capsule, Expand Fullscreen action).
    private let hostedInRightPanel: Bool
    private let onClose: (() -> Void)?
    private let onExpandFullscreen: ((ArtifactPage, ArtifactViewerState) -> Void)?
    private let onCollapseToRightPanel: ((ArtifactPage, ArtifactViewerState) -> Void)?
    private let onStateChange: ((ArtifactViewerState) -> Void)?

    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var appColorScheme
    @Environment(\.duoOcclusionInsets) private var envOcclusionInsets
    @Environment(\.duoVerticalRail) private var duoVerticalRail
    @Environment(\.rightPanelInteractivityGate) private var rightPanelGate
    @Environment(\.rightPanelInteractive) private var rightPanelFallbackInteractive

    @State private var source: Bool
    @State private var svgBackdropSelection: ArtifactSVGBackdrop?
    @State private var wrapSource: Bool
    @State private var backdrop: ArtifactBackdrop
    @State private var didSampleBackdrop = false
    @State private var webScrolled = false
    @State private var sourceScrolled = false
    @State private var isLoading = false
    @State private var estimatedProgress: Double = 0
    @State private var reloadToken = 0
    @State private var shareURL: URL?
    @State private var showCopiedToast = false
    @State private var toastTask: Task<Void, Never>?

    init(
        page: ArtifactPage,
        shelf: ArtifactShelf? = nil,
        hostedInRightPanel: Bool = false,
        initialState: ArtifactViewerState? = nil,
        onClose: (() -> Void)? = nil,
        onExpandFullscreen: ((ArtifactPage, ArtifactViewerState) -> Void)? = nil,
        onCollapseToRightPanel: ((ArtifactPage, ArtifactViewerState) -> Void)? = nil,
        onStateChange: ((ArtifactViewerState) -> Void)? = nil
    ) {
        self.opened = page
        self.shelf = shelf
        self.hostedInRightPanel = hostedInRightPanel
        self.onClose = onClose
        self.onExpandFullscreen = onExpandFullscreen
        self.onCollapseToRightPanel = onCollapseToRightPanel
        self.onStateChange = onStateChange

        let showsSource = initialState?.showsSource ?? page.showsSource
        let svgChoice = initialState?.svgBackdrop
        let initialAppIsDark = UITraitCollection.current.userInterfaceStyle == .dark
        let initialSVGBackdrop = svgChoice ?? (initialAppIsDark ? .dark : .light)
        _source = State(initialValue: showsSource)
        _svgBackdropSelection = State(initialValue: svgChoice)
        _wrapSource = State(initialValue: initialState?.wrapSource ?? false)
        _backdrop = State(
            initialValue: ArtifactBackdrop.initialGuess(
                for: page,
                svgBackdrop: initialSVGBackdrop,
                appIsDark: initialAppIsDark))
    }

    /// The page's newest version, read from the shelf so a revision
    /// re-renders it in place.
    private var page: ArtifactPage { shelf?.latest(opened) ?? opened }

    private var appIsDark: Bool { appColorScheme == .dark }

    private var effectiveSVGBackdrop: ArtifactSVGBackdrop {
        svgBackdropSelection ?? (appIsDark ? .dark : .light)
    }

    private var currentState: ArtifactViewerState {
        ArtifactViewerState(
            showsSource: source,
            svgBackdrop: svgBackdropSelection,
            wrapSource: wrapSource)
    }

    /// Adaptive Liquid Glass & status bar color scheme: follows the sampled
    /// web backdrop in Preview mode, or the app's appearance in Source mode.
    private var chromeColorScheme: ColorScheme {
        if source { return appColorScheme }
        return backdrop.isLight ? .light : .dark
    }

    private var hideTitlePill: Bool {
        source ? sourceScrolled : webScrolled
    }

    private var cancelShortcutEnabled: Bool {
        if hostedInRightPanel {
            return rightPanelGate?.isInteractive ?? rightPanelFallbackInteractive
        }
        return true
    }

    var body: some View {
        let page = self.page
        let renderedHTML = Self.document(for: page, svgBackdrop: effectiveSVGBackdrop, appIsDark: appIsDark)
        let shareKey =
            "\(page.id.uuidString)\u{1}\(page.kind.label)\u{1}\(page.title)\u{1}\(page.code.count)\u{1}\(page.code.hashValue)"

        Group {
            if hostedInRightPanel {
                viewerCanvas(
                    page: page,
                    renderedHTML: renderedHTML,
                    safeTop: 0,
                    safeBottom: 0,
                    hudLeading: 10,
                    hudTrailing: 10,
                    hudTop: 10,
                    webTopInset: page.kind == .svg ? 0 : 52,
                    sourceTopInset: 54
                )
                .background(source ? Theme.bg : backdrop.color)
            } else {
                GeometryReader { proxy in
                    let liveOcclusion = proxy.duoOcclusionInsets(ignoresSafeArea: true)
                    let occlusionLeading = max(envOcclusionInsets.leading, liveOcclusion.leading)
                    let occlusionTrailing = max(envOcclusionInsets.trailing, liveOcclusion.trailing)
                    let occlusionTop = max(envOcclusionInsets.top, liveOcclusion.top)
                    let railLeading: CGFloat =
                        (duoVerticalRail.isActive && duoVerticalRail.edge == .leading)
                        ? duoVerticalRail.laneWidth : 0
                    let railTrailing: CGFloat =
                        (duoVerticalRail.isActive && duoVerticalRail.edge == .trailing)
                        ? duoVerticalRail.laneWidth : 0
                    let safeTop = max(proxy.safeAreaInsets.top, occlusionTop)
                    let safeBottom = proxy.safeAreaInsets.bottom
                    let safeLeading = max(proxy.safeAreaInsets.leading + occlusionLeading, railLeading)
                    let safeTrailing = max(proxy.safeAreaInsets.trailing + occlusionTrailing, railTrailing)
                    let hudTop = max(safeTop, 10) + 6
                    let webTopInset = page.kind == .svg ? 0 : (hudTop + 44)
                    let sourceTopInset = hudTop + 46

                    viewerCanvas(
                        page: page,
                        renderedHTML: renderedHTML,
                        safeTop: safeTop,
                        safeBottom: safeBottom,
                        hudLeading: safeLeading + 12,
                        hudTrailing: safeTrailing + 12,
                        hudTop: hudTop,
                        webTopInset: webTopInset,
                        sourceTopInset: sourceTopInset
                    )
                    .frame(width: proxy.size.width, height: proxy.size.height)
                    .background((source ? Theme.bg : backdrop.color).ignoresSafeArea())
                }
                .ignoresSafeArea()
                // Drive status bar text contrast from the sampled webpage luminance
                // while `ArtifactWebView` pins its own `overrideUserInterfaceStyle`
                // to the app's real appearance so `prefers-color-scheme` never oscillates.
                .preferredColorScheme(chromeColorScheme)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("artifact-viewer")
        .onAppear {
            if !didSampleBackdrop {
                backdrop = ArtifactBackdrop.initialGuess(
                    for: page, svgBackdrop: effectiveSVGBackdrop, appIsDark: appIsDark)
            }
            onStateChange?(currentState)
        }
        .onChange(of: currentState) { _, next in
            onStateChange?(next)
        }
        .onChange(of: source) { _, isSource in
            if isSource {
                sourceScrolled = false
            }
        }
        .onChange(of: effectiveSVGBackdrop) { _, next in
            if page.kind == .svg {
                backdrop = next.backdrop(appIsDark: appIsDark)
            }
        }
        .onChange(of: appColorScheme) { _, newScheme in
            let isDark = newScheme == .dark
            if page.kind == .svg {
                backdrop = (svgBackdropSelection ?? (isDark ? .dark : .light)).backdrop(appIsDark: isDark)
            } else if !didSampleBackdrop {
                backdrop = ArtifactBackdrop.initialGuess(
                    for: page, svgBackdrop: effectiveSVGBackdrop, appIsDark: isDark)
            }
        }
        .task(id: shareKey) {
            shareURL = ArtifactExportFile.write(page: page)
        }
        .onDisappear {
            toastTask?.cancel()
            toastTask = nil
        }
    }

    @ViewBuilder
    private func viewerCanvas(
        page: ArtifactPage,
        renderedHTML: String,
        safeTop: CGFloat,
        safeBottom: CGFloat,
        hudLeading: CGFloat,
        hudTrailing: CGFloat,
        hudTop: CGFloat,
        webTopInset: CGFloat,
        sourceTopInset: CGFloat
    ) -> some View {
        ZStack(alignment: .top) {
            // Kept mounted under the source view so returning to Preview preserves
            // live DOM & JS state.
            ArtifactWebView(
                html: renderedHTML,
                topInset: webTopInset,
                initialBackdrop: backdrop,
                appIsDark: appIsDark,
                isSVG: page.kind == .svg,
                reloadToken: reloadToken,
                onBackdropChange: { sampled in
                    didSampleBackdrop = true
                    if backdrop != sampled {
                        backdrop = sampled
                    }
                },
                onScrolledChange: { scrolled in
                    if webScrolled != scrolled {
                        webScrolled = scrolled
                    }
                },
                onLoadingChange: { loading, progress in
                    isLoading = loading
                    estimatedProgress = progress
                }
            )
            .accessibilityHidden(source)

            if source {
                ArtifactSourceView(
                    kind: page.kind,
                    code: page.code,
                    wrapLines: wrapSource,
                    topClearance: sourceTopInset,
                    bottomClearance: max(safeBottom, 16) + 12,
                    onScrolledChange: { scrolled in
                        if sourceScrolled != scrolled {
                            sourceScrolled = scrolled
                        }
                    }
                )
                .environment(\.colorScheme, appColorScheme)
                .transition(.opacity)
                .accessibilityIdentifier("artifact-source")
            }

            // Delicate 2pt loading progress hairline while external resources load.
            if !source {
                loadingProgressBar
                    .padding(.top, hostedInRightPanel ? 0 : safeTop)
                    .allowsHitTesting(false)
            }

            // Corner-floating adaptive Liquid Glass HUD (Fusion 2).
            floatingHUD(page: page)
                .padding(.top, hudTop)
                .padding(.leading, hudLeading)
                .padding(.trailing, hudTrailing)
                .environment(\.colorScheme, chromeColorScheme)
        }
        .overlay(alignment: .bottom) {
            if showCopiedToast {
                HStack(spacing: 6) {
                    Image(systemName: "checkmark")
                        .font(.system(size: 12, weight: .semibold))
                    Text("Copied source")
                        .font(Theme.sans(13, weight: .medium))
                }
                .foregroundStyle(.primary)
                .padding(.horizontal, 14)
                .frame(height: 34)
                .floatingGlassSurface(in: Capsule(), interactive: false)
                .environment(\.colorScheme, chromeColorScheme)
                .padding(.bottom, max(safeBottom, 16) + 10)
                .transition(.move(edge: .bottom).combined(with: .opacity))
                .accessibilityIdentifier("artifact-toast")
            }
        }
        .animation(.smooth(duration: 0.22), value: showCopiedToast)
    }

    private var loadingProgressBar: some View {
        let visible = isLoading && estimatedProgress < 0.99
        let fraction = max(0.06, min(estimatedProgress, 1.0))
        return GeometryReader { proxy in
            Rectangle()
                .fill(Theme.accent)
                .frame(width: proxy.size.width * fraction, height: 2)
                .animation(.easeOut(duration: 0.2), value: fraction)
        }
        .frame(height: 2)
        .opacity(visible ? 1 : 0)
        .animation(.easeOut(duration: 0.25), value: visible)
    }

    @ViewBuilder
    private func floatingHUD(page: ArtifactPage) -> some View {
        let pillHeight: CGFloat = hostedInRightPanel ? 34 : 36
        let iconSize: CGFloat = hostedInRightPanel ? 13.5 : 14.5
        let buttonWidth: CGFloat = hostedInRightPanel ? 31 : 34

        GlassEffectContainer(spacing: 8) {
            HStack(alignment: .center, spacing: 8) {
                if hostedInRightPanel {
                    titlePill(title: page.title, height: pillHeight)
                } else {
                    HStack(spacing: 6) {
                        fullscreenCircleButton(
                            symbol: "xmark",
                            label: "Close",
                            identifier: "artifact-close",
                            diameter: pillHeight,
                            symbolSize: iconSize,
                            cancelShortcut: cancelShortcutEnabled,
                            action: performClose)

                        if let onCollapseToRightPanel {
                            fullscreenCircleButton(
                                symbol: "arrow.down.right.and.arrow.up.left",
                                label: "Return to split view",
                                identifier: "artifact-collapse",
                                diameter: pillHeight,
                                symbolSize: iconSize - 0.5,
                                action: { onCollapseToRightPanel(page, currentState) })
                        }

                        titlePill(title: page.title, height: pillHeight)
                    }
                }

                Spacer(minLength: 8)

                // Compact right-corner Liquid Glass control capsule.
                HStack(spacing: hostedInRightPanel ? 1 : 2) {
                    modeToggleButton(width: buttonWidth, height: pillHeight, symbolSize: iconSize)
                    optionsMenuButton(page: page, width: buttonWidth, height: pillHeight, symbolSize: iconSize)

                    if hostedInRightPanel {
                        if let onExpandFullscreen {
                            capsuleIconButton(
                                symbol: "arrow.up.left.and.arrow.down.right",
                                label: "Expand full screen",
                                identifier: "artifact-expand",
                                width: buttonWidth,
                                height: pillHeight,
                                symbolSize: iconSize - 0.5,
                                action: { onExpandFullscreen(page, currentState) })
                        }
                        capsuleIconButton(
                            symbol: "xmark",
                            label: "Close",
                            identifier: "artifact-close",
                            width: buttonWidth,
                            height: pillHeight,
                            symbolSize: iconSize - 0.5,
                            cancelShortcut: cancelShortcutEnabled,
                            action: performClose)
                    }
                }
                .padding(.horizontal, hostedInRightPanel ? 4 : 5)
                .frame(height: pillHeight)
                .floatingGlassSurface(in: Capsule(), interactive: true)
                .fixedSize(horizontal: true, vertical: false)
            }
        }
    }

    private func titlePill(title: String, height: CGFloat) -> some View {
        Text(title)
            .font(Theme.sans(13, weight: .semibold))
            .foregroundStyle(.primary)
            .lineLimit(1)
            .truncationMode(.tail)
            .padding(.horizontal, 12)
            .frame(height: height)
            .floatingGlassSurface(in: Capsule(), interactive: false)
            .opacity(hideTitlePill ? 0 : 1)
            .scaleEffect(hideTitlePill ? 0.94 : 1, anchor: .topLeading)
            .offset(y: hideTitlePill ? -4 : 0)
            .allowsHitTesting(!hideTitlePill)
            .animation(.smooth(duration: 0.22), value: hideTitlePill)
            .accessibilityAddTraits(.isHeader)
            .accessibilityIdentifier("artifact-title")
    }

    private func fullscreenCircleButton(
        symbol: String,
        label: String,
        identifier: String,
        diameter: CGFloat,
        symbolSize: CGFloat,
        cancelShortcut: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: symbolSize, weight: .semibold))
                .foregroundStyle(.primary)
                .frame(width: diameter, height: diameter)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .floatingGlassSurface(in: Circle(), interactive: true)
        .accessibilityLabel(label)
        .accessibilityIdentifier(identifier)
        .modifier(ArtifactOptionalCancelShortcut(enabled: cancelShortcut))
    }

    private func modeToggleButton(width: CGFloat, height: CGFloat, symbolSize: CGFloat) -> some View {
        Button {
            withAnimation(.easeInOut(duration: 0.16)) {
                source.toggle()
            }
        } label: {
            Image(systemName: source ? "eye" : "chevron.left.forwardslash.chevron.right")
                .font(.system(size: symbolSize, weight: .semibold))
                .foregroundStyle(source ? Theme.accent : .primary)
                .frame(width: width, height: height - 6)
                .background {
                    if source {
                        Capsule()
                            .fill(Theme.accent.opacity(0.16))
                    }
                }
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(source ? "Show preview" : "Show source")
        .accessibilityValue(source ? "Source" : "Preview")
        .accessibilityAddTraits(source ? .isSelected : [])
        .accessibilityIdentifier("artifact-mode-toggle")
    }

    private func optionsMenuButton(
        page: ArtifactPage, width: CGFloat, height: CGFloat, symbolSize: CGFloat
    ) -> some View {
        Menu {
            Button("Reload page", systemImage: "arrow.clockwise") {
                if source { source = false }
                reloadToken &+= 1
            }

            Button("Copy source", systemImage: "doc.on.doc") {
                copySource(page.code)
            }

            if let shareURL {
                ShareLink(item: shareURL) {
                    Label("Share / Export…", systemImage: "square.and.arrow.up")
                }
            }

            if page.kind == .svg {
                Divider()
                Menu {
                    Picker(
                        "Canvas",
                        selection: Binding(
                            get: { effectiveSVGBackdrop },
                            set: { svgBackdropSelection = $0 }
                        )
                    ) {
                        ForEach(ArtifactSVGBackdrop.allCases, id: \.self) { option in
                            Label(option.label, systemImage: option.symbol).tag(option)
                        }
                    }
                } label: {
                    Label("Canvas", systemImage: "checkerboard.rectangle")
                }
            }

            if source {
                Divider()
                Toggle(isOn: $wrapSource) {
                    Label("Wrap lines", systemImage: "arrow.turn.down.left")
                }
            }
        } label: {
            Image(systemName: "ellipsis")
                .font(.system(size: symbolSize, weight: .semibold))
                .foregroundStyle(.primary)
                .frame(width: width, height: height)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Page options")
        .accessibilityValue(source ? "Source" : "Preview")
        .accessibilityIdentifier("artifact-options")
    }

    private func capsuleIconButton(
        symbol: String,
        label: String,
        identifier: String,
        width: CGFloat,
        height: CGFloat,
        symbolSize: CGFloat,
        cancelShortcut: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: symbolSize, weight: .semibold))
                .foregroundStyle(.primary)
                .frame(width: width, height: height)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
        .accessibilityIdentifier(identifier)
        .modifier(ArtifactOptionalCancelShortcut(enabled: cancelShortcut))
    }

    private func performClose() {
        if let onClose {
            onClose()
        } else {
            dismiss()
        }
    }

    private func copySource(_ code: String) {
        UIPasteboard.general.string = code
        toastTask?.cancel()
        showCopiedToast = true
        toastTask = Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(1_400))
            guard !Task.isCancelled else { return }
            showCopiedToast = false
        }
    }

    /// Preserved original document generator for compatibility: HTML as written,
    /// SVG centered on a page of its own (`artifacts.rs` `page_html`).
    static func document(for page: ArtifactPage) -> String {
        document(for: page, svgBackdrop: .light, appIsDark: false)
    }

    /// Document HTML with configurable SVG canvas backdrop and pinch zoom.
    static func document(
        for page: ArtifactPage, svgBackdrop: ArtifactSVGBackdrop, appIsDark: Bool = false
    ) -> String {
        switch page.kind {
        case .html:
            return page.code
        case .svg:
            let canvasCSS: String
            switch svgBackdrop {
            case .light:
                canvasCSS = "background:#ffffff;"
            case .dark:
                canvasCSS = "background:#141416;"
            case .checkerboard:
                let a = appIsDark ? "#1c1c20" : "#f4f4f6"
                let b = appIsDark ? "#26262b" : "#e5e5ea"
                canvasCSS =
                    "background-color:\(a);"
                    + "background-image:conic-gradient(\(b) 25%,transparent 25% 50%,\(b) 50% 75%,transparent 75%);"
                    + "background-size:20px 20px;"
            }
            return """
                <!doctype html><html><head><meta charset="utf-8">\
                <meta name="viewport" content="width=device-width,initial-scale=1,minimum-scale=1,maximum-scale=5,user-scalable=yes">\
                <style>html,body{margin:0;height:100%;\(canvasCSS)}\
                body{box-sizing:border-box;padding:64px 24px 32px;\
                display:flex;align-items:center;justify-content:center}\
                svg{max-width:100%;max-height:100%;height:auto;width:auto}</style></head><body>\(page.code)</body></html>
                """
        }
    }
}

private struct ArtifactOptionalCancelShortcut: ViewModifier {
    let enabled: Bool

    func body(content: Content) -> some View {
        if enabled {
            content.keyboardShortcut(.cancelAction)
        } else {
            content
        }
    }
}

// MARK: - Syntax-highlighted Source View

private struct ArtifactSourceView: View {
    let kind: ArtifactKind
    let code: String
    let wrapLines: Bool
    let topClearance: CGFloat
    let bottomClearance: CGFloat
    let onScrolledChange: (Bool) -> Void

    @State private var spans: [[TokenSpan]] = []
    @State private var memo = CodeTextMemo()
    @Environment(\.colorScheme) private var colorScheme

    private var lines: [Substring] {
        code.split(separator: "\n", omittingEmptySubsequences: false)
    }

    private var gutterWidth: CGFloat {
        let digits = max(2, String(max(1, lines.count)).count)
        return CGFloat(digits) * 8 + 18
    }

    var body: some View {
        let summary = ArtifactSourceMetrics.summary(kind: kind, code: code)
        let allLines = lines

        ScrollView(.vertical) {
            VStack(alignment: .leading, spacing: 0) {
                Text(summary)
                    .font(Theme.sans(11.5, weight: .medium))
                    .monospacedDigit()
                    .foregroundStyle(Theme.textMuted)
                    .padding(.horizontal, 16)
                    .padding(.top, topClearance)
                    .padding(.bottom, 10)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .overlay(alignment: .bottom) {
                        Rectangle()
                            .fill(Theme.border.opacity(0.6))
                            .frame(height: 1)
                            .padding(.horizontal, 16)
                    }

                if wrapLines {
                    wrappedSourceRows(lines: allLines)
                } else {
                    unwrappedSourceBlock(lineCount: allLines.count)
                }
            }
            .padding(.bottom, bottomClearance)
        }
        .background(Theme.bg)
        .onScrollGeometryChange(for: Bool.self) { geometry in
            (geometry.contentOffset.y + geometry.contentInsets.top) > 24
        } action: { _, scrolled in
            onScrolledChange(scrolled)
        }
        .task(id: code) {
            let sourceText = code
            let result = await Task.detached(priority: .userInitiated) {
                Highlighter.highlight(code: sourceText, language: .html)
            }.value
            guard !Task.isCancelled else { return }
            if spans != result { spans = result }
        }
    }

    private func unwrappedSourceBlock(lineCount: Int) -> some View {
        let gutter = (1...max(1, lineCount)).map(String.init).joined(separator: "\n")
        return HStack(alignment: .top, spacing: 0) {
            LineNumberGutterText(text: gutter, width: gutterWidth)
                .padding(.vertical, MD.codePaddingY)

            Rectangle()
                .fill(Theme.border.opacity(0.5))
                .frame(width: 1)

            ScrollView(.horizontal, showsIndicators: true) {
                SelectableTranscriptText(
                    attributed: memo.resolve(
                        code: code, spans: spans, size: MD.codeTextSize, tone: .transcript),
                    wraps: false
                )
                .padding(.horizontal, MD.codePaddingX)
                .padding(.vertical, MD.codePaddingY)
            }
        }
    }

    private func wrappedSourceRows(lines: [Substring]) -> some View {
        LazyVStack(alignment: .leading, spacing: 0) {
            ForEach(Array(lines.enumerated()), id: \.offset) { index, line in
                let lineSpans = index < spans.count ? spans[index] : []
                HStack(alignment: .top, spacing: 0) {
                    Text("\(index + 1)")
                        .font(Theme.mono(MD.codeTextSize))
                        .monospacedDigit()
                        .foregroundStyle(Theme.textFaint)
                        .frame(width: gutterWidth, alignment: .trailing)
                        .padding(.trailing, 10)
                        .frame(minHeight: MD.codeLineHeight, alignment: .topTrailing)

                    Rectangle()
                        .fill(Theme.border.opacity(0.5))
                        .frame(width: 1)
                        .padding(.trailing, 10)

                    Text(attributedLine(String(line), spans: lineSpans))
                        .font(Theme.mono(MD.codeTextSize))
                        .lineSpacing(max(0, MD.codeLineHeight - MD.codeTextSize - 3))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.trailing, 14)
                }
            }
        }
        .padding(.vertical, MD.codePaddingY)
    }

    private func attributedLine(_ line: String, spans: [TokenSpan]) -> AttributedString {
        guard !line.isEmpty else { return AttributedString(" ") }
        var attributed = AttributedString(line)
        attributed.foregroundColor = Theme.text.opacity(0.9)
        let chars = Array(line)
        for span in spans {
            let lower = max(0, span.range.lowerBound)
            let upper = min(span.range.upperBound, chars.count)
            guard lower < upper else { continue }
            let startIdx = line.index(line.startIndex, offsetBy: lower)
            let endIdx = line.index(line.startIndex, offsetBy: upper)
            guard let attrStart = AttributedString.Index(startIdx, within: attributed),
                let attrEnd = AttributedString.Index(endIdx, within: attributed)
            else { continue }
            let color: Color
            switch span.cls {
            case .keyword: color = Theme.tokenKeyword
            case .attribute: color = Theme.tokenAttribute
            case .stringLit: color = Theme.tokenString
            case .number: color = Theme.tokenNumber
            case .comment: color = Theme.textFaint
            }
            attributed[attrStart..<attrEnd].foregroundColor = color
        }
        return attributed
    }
}

/// Right-aligned line number column sharing the exact `MD.codeLineHeight`
/// paragraph metrics as `TranscriptTextStyle.code`, so every line number stays
/// sub-pixel aligned with its source line.
private struct LineNumberGutterText: UIViewRepresentable {
    let text: String
    let width: CGFloat

    @Environment(\.colorScheme) private var colorScheme

    func makeUIView(context: Context) -> UITextView {
        let view = UITextView()
        view.isEditable = false
        view.isSelectable = false
        view.isScrollEnabled = false
        view.backgroundColor = .clear
        view.textContainerInset = UIEdgeInsets(top: 0, left: 0, bottom: 0, right: 10)
        view.textContainer.lineFragmentPadding = 0
        view.setContentHuggingPriority(.required, for: .horizontal)
        view.setContentCompressionResistancePriority(.required, for: .horizontal)
        return view
    }

    func updateUIView(_ view: UITextView, context: Context) {
        let paragraph = NSMutableParagraphStyle()
        paragraph.minimumLineHeight = MD.codeLineHeight
        paragraph.maximumLineHeight = MD.codeLineHeight
        paragraph.alignment = .right
        let attributed = NSAttributedString(
            string: text,
            attributes: [
                .font: Theme.monoUI(MD.codeTextSize),
                .foregroundColor: UIColor(Theme.textFaint),
                .paragraphStyle: paragraph,
            ])
        if view.attributedText != attributed {
            view.attributedText = attributed
        }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: UITextView, context: Context) -> CGSize? {
        let fit = uiView.sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude))
        return CGSize(width: width, height: ceil(fit.height))
    }
}

// MARK: - Full-bleed Adaptive ArtifactWebView

/// One artifact page in a web view: loaded once, reloaded if WebKit's
/// content process dies, dynamically sampling the page's top background color,
/// luminance, scroll state, viewport lock, and loading progress.
struct ArtifactWebView: UIViewRepresentable {
    let html: String
    var topInset: CGFloat = 0
    var initialBackdrop: ArtifactBackdrop = .white
    var appIsDark: Bool = false
    var isSVG: Bool = false
    var reloadToken: Int = 0
    var onBackdropChange: ((ArtifactBackdrop) -> Void)? = nil
    var onScrolledChange: ((Bool) -> Void)? = nil
    var onLoadingChange: ((_ isLoading: Bool, _ progress: Double) -> Void)? = nil

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.preferences.javaScriptCanOpenWindowsAutomatically = false
        let script = WKUserScript(
            source: Self.backdropSamplerScript,
            injectionTime: .atDocumentEnd,
            forMainFrameOnly: true)
        configuration.userContentController.addUserScript(script)
        let proxy = WeakScriptMessageHandler(target: context.coordinator)
        configuration.userContentController.add(proxy, name: Self.messageHandlerName)

        let view = WKWebView(frame: .zero, configuration: configuration)
        view.isOpaque = true
        view.overrideUserInterfaceStyle = appIsDark ? .dark : .light
        view.backgroundColor = initialBackdrop.uiColor
        view.scrollView.backgroundColor = initialBackdrop.uiColor
        view.scrollView.contentInsetAdjustmentBehavior = .never
        view.allowsLinkPreview = false
        view.accessibilityIdentifier = "artifact-web"
        view.navigationDelegate = context.coordinator

        context.coordinator.attach(
            to: view,
            initialBackdrop: initialBackdrop,
            topInset: topInset,
            isSVG: isSVG,
            onBackdropChange: onBackdropChange,
            onScrolledChange: onScrolledChange,
            onLoadingChange: onLoadingChange)
        context.coordinator.load(
            html, reloadToken: reloadToken, initialBackdrop: initialBackdrop, into: view)
        return view
    }

    func updateUIView(_ view: WKWebView, context: Context) {
        let targetStyle: UIUserInterfaceStyle = appIsDark ? .dark : .light
        if view.overrideUserInterfaceStyle != targetStyle {
            view.overrideUserInterfaceStyle = targetStyle
            // Re-sample once CSS `prefers-color-scheme` reacts to the app's new style.
            view.evaluateJavaScript(
                "window.__cypherSampleBackdrop && window.__cypherSampleBackdrop()", completionHandler: nil)
        }
        context.coordinator.updateCallbacks(
            onBackdropChange: onBackdropChange,
            onScrolledChange: onScrolledChange,
            onLoadingChange: onLoadingChange)
        context.coordinator.updateLayout(topInset: topInset, isSVG: isSVG, on: view)
        context.coordinator.load(
            html, reloadToken: reloadToken, initialBackdrop: initialBackdrop, into: view)
    }

    static func dismantleUIView(_ view: WKWebView, coordinator: Coordinator) {
        coordinator.detach(from: view)
        view.configuration.userContentController.removeScriptMessageHandler(forName: Self.messageHandlerName)
        view.navigationDelegate = nil
        view.stopLoading()
    }

    private static let messageHandlerName = "cypherArtifact"

    private static let backdropSamplerScript = #"""
        (function() {
          if (window.__cypherArtifactInstalled) return;
          window.__cypherArtifactInstalled = true;
          var timer = null;
          var lastPayload = "";

          function pickThemeColor() {
            var metas = document.querySelectorAll('meta[name="theme-color" i]');
            for (var i = 0; i < metas.length; i++) {
              var m = metas[i];
              var media = m.getAttribute('media');
              if (media && window.matchMedia && !window.matchMedia(media).matches) continue;
              var content = (m.getAttribute('content') || '').trim();
              if (content) return content;
            }
            return "";
          }

          function effectiveElementBackground(el) {
            var style = window.getComputedStyle(el);
            var bg = style.backgroundColor || "";
            if (bg && bg !== "rgba(0, 0, 0, 0)" && bg !== "transparent") return bg;
            var img = style.backgroundImage || "";
            if (img.indexOf("gradient(") !== -1) {
              var m = img.match(/rgba?\([^)]+\)|color\([^)]+\)/i);
              if (m && m[0]) return m[0];
            }
            return bg;
          }

          function collectTopColors() {
            var out = [];
            var w = Math.max(window.innerWidth || 0, 1);
            var el = document.elementFromPoint(Math.floor(w * 0.5), 8);
            var seen = 0;
            while (el && seen < 24) {
              var bg = effectiveElementBackground(el);
              if (bg) out.push(bg);
              el = el.parentElement;
              seen++;
            }
            return out;
          }

          function isLockedViewport() {
            var doc = document.documentElement;
            var body = document.body;
            if (!doc) return false;
            var docStyle = window.getComputedStyle(doc);
            var bodyStyle = body ? window.getComputedStyle(body) : null;
            var overflowHidden =
              docStyle.overflowY === 'hidden' ||
              docStyle.overflow === 'hidden' ||
              (bodyStyle && (bodyStyle.overflowY === 'hidden' || bodyStyle.overflow === 'hidden'));
            if (!overflowHidden) return false;
            var sh = Math.max(doc.scrollHeight || 0, body ? (body.scrollHeight || 0) : 0);
            var ch = window.innerHeight || doc.clientHeight || 0;
            return ch > 0 && sh <= ch + 2;
          }

          function prefersDarkCanvas() {
            if (!window.matchMedia || !window.matchMedia('(prefers-color-scheme: dark)').matches) return false;
            var doc = document.documentElement;
            if (!doc) return false;
            var cs = (window.getComputedStyle(doc).colorScheme || '').toLowerCase();
            return cs.indexOf('dark') !== -1;
          }

          function sampleNow() {
            try {
              var doc = document.documentElement;
              var body = document.body;
              var payload = {
                themeColor: pickThemeColor(),
                topColors: collectTopColors(),
                bodyColor: body ? effectiveElementBackground(body) : '',
                htmlColor: doc ? effectiveElementBackground(doc) : '',
                prefersDarkCanvas: prefersDarkCanvas(),
                locksViewport: isLockedViewport()
              };
              var key = JSON.stringify(payload);
              if (key === lastPayload) return;
              lastPayload = key;
              if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.cypherArtifact) {
                window.webkit.messageHandlers.cypherArtifact.postMessage(payload);
              }
            } catch (e) {}
          }

          function scheduleSample() {
            if (timer) clearTimeout(timer);
            timer = setTimeout(function() {
              timer = null;
              requestAnimationFrame(sampleNow);
            }, 40);
          }

          window.__cypherSampleBackdrop = function() {
            lastPayload = "";
            sampleNow();
          };

          sampleNow();
          requestAnimationFrame(sampleNow);
          window.addEventListener('load', scheduleSample);
          if (window.matchMedia) {
            var mq = window.matchMedia('(prefers-color-scheme: dark)');
            if (mq.addEventListener) mq.addEventListener('change', scheduleSample);
          }
          if (window.MutationObserver) {
            var obs = new MutationObserver(scheduleSample);
            if (document.documentElement) {
              obs.observe(document.documentElement, { attributes: true, attributeFilter: ['style', 'class', 'data-theme'] });
            }
            if (document.body) {
              obs.observe(document.body, { attributes: true, attributeFilter: ['style', 'class', 'data-theme'] });
            }
          }
        })();
        """#

    /// Weak trampoline preventing `WKUserContentController` from retaining `Coordinator`.
    @MainActor
    private final class WeakScriptMessageHandler: NSObject, WKScriptMessageHandler {
        weak var target: Coordinator?

        init(target: Coordinator) {
            self.target = target
        }

        func userContentController(
            _ userContentController: WKUserContentController, didReceive message: WKScriptMessage
        ) {
            target?.handleScriptMessage(message)
        }
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate {
        private var loadedHTML: String?
        private var loadedReloadToken: Int = -1
        private weak var webView: WKWebView?

        private var desiredTopInset: CGFloat = 0
        private var appliedTopInset: CGFloat = 0
        private var isSVG = false
        private var locksViewport = false
        private var hasUserScrolled = false
        private var lastReportedScrolled = false
        private var currentBackdrop: ArtifactBackdrop = .white

        private var onBackdropChange: ((ArtifactBackdrop) -> Void)?
        private var onScrolledChange: ((Bool) -> Void)?
        private var onLoadingChange: ((Bool, Double) -> Void)?

        private var scrollOffsetObservation: NSKeyValueObservation?
        private var loadingObservation: NSKeyValueObservation?
        private var progressObservation: NSKeyValueObservation?
        private var demoScrollObserver: NSObjectProtocol?

        func attach(
            to view: WKWebView,
            initialBackdrop: ArtifactBackdrop,
            topInset: CGFloat,
            isSVG: Bool,
            onBackdropChange: ((ArtifactBackdrop) -> Void)?,
            onScrolledChange: ((Bool) -> Void)?,
            onLoadingChange: ((Bool, Double) -> Void)?
        ) {
            self.webView = view
            self.currentBackdrop = initialBackdrop
            self.desiredTopInset = topInset
            self.isSVG = isSVG
            self.onBackdropChange = onBackdropChange
            self.onScrolledChange = onScrolledChange
            self.onLoadingChange = onLoadingChange

            applyEffectiveTopInset(to: view, forceResetOffset: true)

            scrollOffsetObservation = view.scrollView.observe(\.contentOffset, options: [.new]) {
                [weak self] _, _ in
                Task { @MainActor [weak self] in
                    guard let self, let webView = self.webView else { return }
                    self.handleScroll(webView.scrollView)
                }
            }
            loadingObservation = view.observe(\.isLoading, options: [.new]) { [weak self] _, _ in
                Task { @MainActor [weak self] in
                    guard let self, let webView = self.webView else { return }
                    self.onLoadingChange?(webView.isLoading, webView.estimatedProgress)
                }
            }
            progressObservation = view.observe(\.estimatedProgress, options: [.new]) { [weak self] _, _ in
                Task { @MainActor [weak self] in
                    guard let self, let webView = self.webView else { return }
                    self.onLoadingChange?(webView.isLoading, webView.estimatedProgress)
                }
            }
            demoScrollObserver = NotificationCenter.default.addObserver(
                forName: .cypherDemoScrollArtifact, object: nil, queue: .main
            ) { [weak self] note in
                let deltaY = (note.object as? NSNumber)?.doubleValue ?? 0
                Task { @MainActor [weak self] in
                    guard let self, let webView = self.webView else { return }
                    let scrollView = webView.scrollView
                    let targetY = -scrollView.contentInset.top + CGFloat(deltaY)
                    self.hasUserScrolled = deltaY > 0
                    scrollView.setContentOffset(CGPoint(x: scrollView.contentOffset.x, y: targetY), animated: false)
                    self.handleScroll(scrollView)
                }
            }
        }

        func detach(from view: WKWebView) {
            scrollOffsetObservation?.invalidate()
            scrollOffsetObservation = nil
            loadingObservation?.invalidate()
            loadingObservation = nil
            progressObservation?.invalidate()
            progressObservation = nil
            if let demoScrollObserver {
                NotificationCenter.default.removeObserver(demoScrollObserver)
                self.demoScrollObserver = nil
            }
            webView = nil
        }

        func updateCallbacks(
            onBackdropChange: ((ArtifactBackdrop) -> Void)?,
            onScrolledChange: ((Bool) -> Void)?,
            onLoadingChange: ((Bool, Double) -> Void)?
        ) {
            self.onBackdropChange = onBackdropChange
            self.onScrolledChange = onScrolledChange
            self.onLoadingChange = onLoadingChange
        }

        func updateLayout(topInset: CGFloat, isSVG: Bool, on view: WKWebView) {
            let changed = abs(desiredTopInset - topInset) > 0.5 || self.isSVG != isSVG
            desiredTopInset = topInset
            self.isSVG = isSVG
            if changed {
                applyEffectiveTopInset(to: view, forceResetOffset: false)
            }
        }

        func load(_ html: String, reloadToken: Int, initialBackdrop: ArtifactBackdrop, into view: WKWebView) {
            guard html != loadedHTML || reloadToken != loadedReloadToken else { return }
            loadedHTML = html
            loadedReloadToken = reloadToken
            locksViewport = false
            hasUserScrolled = false
            if currentBackdrop != initialBackdrop {
                currentBackdrop = initialBackdrop
                view.backgroundColor = initialBackdrop.uiColor
                view.scrollView.backgroundColor = initialBackdrop.uiColor
            }
            if lastReportedScrolled {
                lastReportedScrolled = false
                onScrolledChange?(false)
            }
            applyEffectiveTopInset(to: view, forceResetOffset: true)
            view.loadHTMLString(html, baseURL: nil)
        }

        func handleScriptMessage(_ message: WKScriptMessage) {
            guard let body = message.body as? [String: Any], let view = webView else { return }
            let themeColor = body["themeColor"] as? String
            let topColors = body["topColors"] as? [String] ?? []
            let bodyColor = body["bodyColor"] as? String
            let htmlColor = body["htmlColor"] as? String
            let prefersDarkCanvas = body["prefersDarkCanvas"] as? Bool ?? false
            let locked = body["locksViewport"] as? Bool ?? false

            let fallback: ArtifactBackdrop = prefersDarkCanvas ? .darkCanvas : .white
            let resolved = ArtifactBackdrop.resolve(
                themeColor: themeColor,
                topElementColors: topColors,
                bodyColor: bodyColor,
                documentElementColor: htmlColor,
                fallback: fallback)

            if resolved != currentBackdrop {
                currentBackdrop = resolved
                view.backgroundColor = resolved.uiColor
                view.scrollView.backgroundColor = resolved.uiColor
            }
            onBackdropChange?(resolved)

            if locksViewport != locked {
                locksViewport = locked
                applyEffectiveTopInset(to: view, forceResetOffset: !hasUserScrolled)
            } else if !hasUserScrolled {
                applyEffectiveTopInset(to: view, forceResetOffset: true)
            }
        }

        private func applyEffectiveTopInset(to view: WKWebView, forceResetOffset: Bool) {
            let effective: CGFloat = (isSVG || locksViewport) ? 0 : desiredTopInset
            let scrollView = view.scrollView
            let wasAtTop = scrollView.contentOffset.y <= -appliedTopInset + 2
            if abs(scrollView.contentInset.top - effective) > 0.5 {
                scrollView.contentInset.top = effective
                scrollView.verticalScrollIndicatorInsets.top = effective
            }
            appliedTopInset = effective
            if forceResetOffset || wasAtTop {
                let targetY = -effective
                if abs(scrollView.contentOffset.y - targetY) > 0.5 {
                    scrollView.setContentOffset(CGPoint(x: scrollView.contentOffset.x, y: targetY), animated: false)
                }
            }
        }

        private func handleScroll(_ scrollView: UIScrollView) {
            let scrollY = max(0, scrollView.contentOffset.y + scrollView.contentInset.top)
            if scrollView.isTracking || scrollView.isDragging || scrollView.isDecelerating {
                hasUserScrolled = true
            }
            let scrolled = hasUserScrolled && scrollY > 24
            if scrolled != lastReportedScrolled {
                lastReportedScrolled = scrolled
                onScrolledChange?(scrolled)
            }
        }

        func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
            if !hasUserScrolled {
                applyEffectiveTopInset(to: webView, forceResetOffset: true)
            }
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            if !hasUserScrolled {
                applyEffectiveTopInset(to: webView, forceResetOffset: true)
            }
            webView.evaluateJavaScript(
                "window.__cypherSampleBackdrop && window.__cypherSampleBackdrop()", completionHandler: nil)
        }

        /// Web links the user taps go to Safari; everything else (the page
        /// itself, anchors, scripts) stays in the view.
        func webView(
            _ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
            decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void
        ) {
            let url = navigationAction.request.url
            let scheme = url?.scheme?.lowercased() ?? ""
            let external =
                ["http", "https", "mailto"].contains(scheme)
                && (navigationAction.navigationType == .linkActivated
                    || navigationAction.targetFrame == nil)
            if external, let url {
                UIApplication.shared.open(url)
            }
            decisionHandler(external ? .cancel : .allow)
        }

        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
            guard let html = loadedHTML else { return }
            webView.loadHTMLString(html, baseURL: nil)
        }
    }
}

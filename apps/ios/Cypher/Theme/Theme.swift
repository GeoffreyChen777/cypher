// Adaptive monochrome theme — palette derived from crates/ui/src/kit/theme.rs.
//
// Colors are computed from the same oklch definitions the desktop app uses
// (Björn Ottosson's OKLab matrices, the ones CSS Color 4 specifies), so every
// surface and accent lands on identical sRGB values. **Numbers drive layout,
// colors are paint**: layout constants are plain numbers and never depend on
// which color is painted.

import SwiftUI

enum Theme {
    // ---- paint: neutral surfaces (oklch chroma 0) ----
    /// Main panel background — white / #121212, lifted off the desktop's
    /// #060606 so the phone's dark mode isn't near-black.
    static let bg = adaptive(light: .white, dark: grey(0x12))
    /// Shell / sidebar surface.
    static let surface = adaptive(light: neutral(0.968), dark: grey(0x19))
    /// Raised surface: popovers, dialogs, cards.
    static let surfaceRaised = adaptive(light: neutral(0.940), dark: neutral(0.285))
    /// User message bubble: the desktop's bubble as painted (chat_style.rs
    /// `bubble`, a translucent muted blue over its chat panel). Nothing shows
    /// through the transcript here, so it carries those pixels opaque rather
    /// than the tint. Blue survives red-green color blindness, and the plate
    /// also steps in lightness off the page so hue is not the only cue.
    static let userBubble = adaptive(
        light: Color(red: 0xE2 / 255.0, green: 0xE9 / 255.0, blue: 0xF4 / 255.0),
        dark: Color(red: 0x34 / 255.0, green: 0x3B / 255.0, blue: 0x46 / 255.0))
    static let sheetPanel = adaptive(light: .white, dark: grey(0x20))
    /// Inset-grouped list cells: one step off the shell surface.
    static let groupedRow = adaptive(light: .white, dark: grey(0x26))
    /// An iOS grouped page (systemGroupedBackground's role): the shell
    /// surface, so a page of cards matches the app's inset-grouped lists.
    static let groupedBackground = surface
    /// A card on a grouped page (secondarySystemGroupedBackground's role).
    static let groupedCard = groupedRow
    /// A plate inside a card — a command, a list of facts
    /// (tertiarySystemGroupedBackground's role): one step off the card.
    static let groupedInset = adaptive(light: neutral(0.952), dark: grey(0x33))
    /// Hover/pressed wash for interactive rows (ink at low alpha).
    static let elementHover = whiteAlpha(0.06)
    /// Active/selected wash.
    static let elementActive = whiteAlpha(0.10)
    /// Hairline border, with a little more contrast on light surfaces.
    static let border = adaptive(light: .black.opacity(0.10), dark: .white.opacity(0.08))
    /// Stronger border for focused/raised edges.
    static let borderStrong = adaptive(light: .black.opacity(0.17), dark: .white.opacity(0.14))

    // ---- paint: text ----
    static let text = adaptive(light: neutral(0.25), dark: neutral(0.922))
    static let textMuted = adaptive(light: neutral(0.439), dark: neutral(0.708))
    static let textFaint = adaptive(light: neutral(0.535), dark: neutral(0.556))

    // ---- paint: accents ----
    static let accent = adaptive(light: oklch(0.511, 0.262, 276.966), dark: oklch(0.673, 0.182, 276.935))
    static let danger = adaptive(light: oklch(0.577, 0.245, 27.325), dark: oklch(0.704, 0.191, 22.216))
    static let dangerSoft = adaptive(light: oklch(0.505, 0.213, 27.518), dark: oklch(0.808, 0.114, 19.571))
    static let warning = adaptive(light: oklch(0.555, 0.163, 48.998), dark: oklch(0.828, 0.189, 84.429))
    /// Success — emerald (theme.rs `success`: emerald-600 light, emerald-400 dark).
    static let success = adaptive(light: oklch(0.596, 0.145, 163.225), dark: oklch(0.765, 0.177, 163.223))

    // ---- paint: status dots (shell/spaces.rs status_dot_color) ----
    static let statusWorking = adaptive(light: oklch(0.592, 0.249, 0.584), dark: oklch(0.718, 0.202, 349.761))
    static let statusCompleted = adaptive(light: oklch(0.508, 0.118, 165.612), dark: oklch(0.765, 0.177, 163.223))
    /// Claude brand orange — kept even on the mono surface.
    static let claudeBrand = Color(red: 0xD9 / 255.0, green: 0x77 / 255.0, blue: 0x57 / 255.0)

    // ---- paint: markdown inline code (neutral) ----
    /// Inline code is set apart by its type and its box, not by color: it
    /// reads in the body ink, on a neutral ink wash — black on light, white
    /// on dark (desktop theme.rs inline code). Syntax colors belong to code
    /// blocks alone.
    static let inlineCodeText = text
    static let inlineCodeWashLight: CGFloat = 0.06
    static let inlineCodeWashDark: CGFloat = 0.08
    static let inlineCodeWash = adaptive(
        light: .black.opacity(inlineCodeWashLight), dark: .white.opacity(inlineCodeWashDark))

    // ---- paint: mention chips (violet family) ----
    /// Mention chips — in the composer and in sent prompts — keep the violet
    /// inline code used to read in, as the desktop's mention chips keep
    /// theirs (theme.rs `code_text`/`code_wash`): only markdown inline code
    /// went neutral.
    static let mentionText = adaptive(light: oklch(0.491, 0.241, 292.581), dark: oklch(0.811, 0.111, 293.571))
    static let mentionWash = adaptive(
        light: oklch(0.541, 0.281, 293.009).opacity(0.08),
        dark: oklch(0.702, 0.183, 293.541).opacity(0.12))

    // ---- paint: syntax tokens (soft, paint-only) ----
    static let tokenKeyword = adaptive(light: oklch(0.49, 0.16, 20.0), dark: oklch(0.709, 0.129, 20.0))
    static let tokenAttribute = adaptive(light: oklch(0.47, 0.13, 255.0), dark: oklch(0.750, 0.115, 255.0))
    static let tokenString = adaptive(light: oklch(0.46, 0.10, 168.0), dark: oklch(0.770, 0.110, 168.0))
    static let tokenNumber = adaptive(light: oklch(0.47, 0.10, 80.0), dark: oklch(0.780, 0.120, 80.0))

    /// Keep the provider dynamic: SwiftUI and UIKit attributed text must both
    /// resolve against their own view's traits, not a process-global setting.
    static func adaptive(light: Color, dark: Color) -> Color {
        let lightColor = UIColor(light)
        let darkColor = UIColor(dark)
        return Color(
            uiColor: UIColor { traits in
                traits.userInterfaceStyle == .dark ? darkColor : lightColor
            })
    }

    // ---- numbers drive layout (pt) ----
    /// Code in prose — inline code and file reference names — is set this
    /// much smaller than the prose around it, one scale for both (desktop
    /// theme.rs `CODE_SCALE`). Code blocks keep their own size
    /// (`MD.codeTextSize`).
    static let codeScale: CGFloat = 0.86
    static let bubbleRadius: CGFloat = 16
    static let panelRadius: CGFloat = 10
    /// A card on a grouped page, as iOS 26 rounds an inset-grouped list's
    /// section (continuous corners).
    static let cardRadius: CGFloat = 26
    /// A card's inner padding.
    static let cardPad: CGFloat = 16
    /// A plate inside a card, concentric with it: the card's radius less
    /// the padding that insets the plate.
    static let cardInsetRadius: CGFloat = cardRadius - cardPad
    /// Between cards on a page.
    static let cardGap: CGFloat = 20
    /// Every decision button's height, whatever its shape: a round glass
    /// icon button's diameter, a capsule's height (Run once, Approve,
    /// Reject, an answer to pick), a row's ✕ / ✓ — iOS's 44pt control,
    /// its hit target too. It grows with the text size by its label's line
    /// alone (`decisionLabelLine`, scaled as `.subheadline`), the same for
    /// every shape, so the buttons stay one height at every size
    /// (`DecisionHeight`).
    static let decisionHeight: CGFloat = 44
    /// The part of `decisionHeight` that is the label's line, at the
    /// default text size: what scales with Dynamic Type.
    static let decisionLabelLine: CGFloat = 20
    /// How far a capsule's one-line title may shrink before it truncates.
    static let decisionTitleMinScale: CGFloat = 0.8
    /// A decision icon's symbol, at the default text size.
    static let iconButtonSymbol: CGFloat = 17
    /// What system glass adds around a regular-size button's label on
    /// each side (measured); a label `decisionHeight` less twice this
    /// makes the button `decisionHeight` tall.
    static let glassButtonPadding: CGFloat = 7
    /// An icon button with its name under it: the column it stands in (it
    /// grows with the caption's text size), and the gap to the name.
    static let iconOptionColumn: CGFloat = 60
    static let iconOptionCaptionGap: CGFloat = 5
    /// The largest text size an icon button's name follows (a tab bar's
    /// rule): larger, a long press shows the option large instead.
    static let iconCaptionLargestType = DynamicTypeSize.xxxLarge
    /// Between two icon buttons, and between a row's last one and what
    /// follows.
    static let iconButtonGap: CGFloat = 8
}

// MARK: - Fonts

extension Theme {
    static let fontMonoName = "GeistMono-Regular"

    /// `relativeTo` scales with Dynamic Type from `size` at the default setting.
    static func sans(
        _ size: CGFloat, weight: Font.Weight = .regular,
        relativeTo style: Font.TextStyle? = nil
    ) -> Font {
        // Static weight cuts register as separate families — select by
        // PostScript name so weights actually resolve.
        let name: String
        if weight == .medium {
            name = "Geist-Medium"
        } else if weight == .semibold {
            name = "Geist-SemiBold"
        } else if weight == .bold {
            name = "Geist-Bold"
        } else {
            name = "Geist-Regular"
        }
        if let style { return .custom(name, size: size, relativeTo: style) }
        return .custom(name, size: size)
    }

    /// Built from `monoUI` (a `Font.custom` can't carry font features), so
    /// it scales with Dynamic Type from `size` itself, as `.custom` did.
    static func mono(_ size: CGFloat, weight: Font.Weight = .regular) -> Font {
        let font = Font(monoUI(UIFontMetrics.default.scaledValue(for: size)))
        return weight == .regular ? font : font.weight(weight)
    }

    static func sansUI(_ size: CGFloat, weight: UIFont.Weight = .regular) -> UIFont {
        let traits: [UIFontDescriptor.TraitKey: Any] = [.weight: weight]
        let descriptor = UIFontDescriptor(fontAttributes: [
            .family: "Geist",
            .traits: traits,
        ])
        return UIFont(descriptor: descriptor, size: size)
    }

    /// Coding ligatures OFF — the desktop's `mono_features` (theme.rs). Not a
    /// taste call: the bundled Geist Mono 1.700 ships `===`, `==`, `=>`, `!==`
    /// … as a default-on many-to-one `liga` whose glyph is one cell wide but
    /// inks two cells to its left, so `a === b` paints the bars over the text
    /// before it and the rest of the line slides two cells back.
    ///
    /// The bundled Geist Mono is a variable font: a `weight` other than
    /// regular sets its `wght` axis (medium 500, semibold 600, bold 700).
    static func monoUI(_ size: CGFloat, weight: UIFont.Weight = .regular) -> UIFont {
        guard let font = UIFont(name: fontMonoName, size: size) else {
            return .monospacedSystemFont(ofSize: size, weight: weight)
        }
        let off = ["liga", "calt", "dlig"].map {
            [
                kCTFontOpenTypeFeatureTag as UIFontDescriptor.FeatureKey: $0,
                kCTFontOpenTypeFeatureValue as UIFontDescriptor.FeatureKey: 0,
            ] as [UIFontDescriptor.FeatureKey: Any]
        }
        var attributes: [UIFontDescriptor.AttributeName: Any] = [.featureSettings: off]
        if let wght = monoAxisWeight(weight) {
            attributes[UIFontDescriptor.AttributeName(rawValue: kCTFontVariationAttribute as String)] = [
                monoWeightAxis: wght
            ]
        }
        return UIFont(descriptor: font.fontDescriptor.addingAttributes(attributes), size: size)
    }

    /// The `wght` axis tag, as CoreText keys a variation.
    static let monoWeightAxis = 0x7767_6874

    /// A weight's `wght` axis value; nil for regular and lighter (the
    /// font's default).
    static func monoAxisWeight(_ weight: UIFont.Weight) -> Int? {
        if weight.rawValue >= UIFont.Weight.bold.rawValue { return 700 }
        if weight.rawValue >= UIFont.Weight.semibold.rawValue { return 600 }
        if weight.rawValue >= UIFont.Weight.medium.rawValue { return 500 }
        return nil
    }
}

// MARK: - Color primitives (ported from theme.rs)

/// A neutral (chroma 0) oklch tone. Chroma 0 means r == g == b exactly.
func neutral(_ lightness: Double) -> Color {
    let v = Double(oklchToSrgb(l: lightness, c: 0, hDeg: 0)[0])
    return Color(red: v, green: v, blue: v)
}

/// Legacy name for the shared hairline/wash primitive: white in dark mode,
/// black in light mode. Image scrims and their labels use explicit colors.
func whiteAlpha(_ alpha: Double) -> Color {
    Theme.adaptive(light: .black.opacity(alpha), dark: .white.opacity(alpha))
}

/// An exact achromatic tone from an 8-bit channel value (`grey(13)` ≡ #0d0d0d).
func grey(_ value: UInt8) -> Color {
    let v = Double(value) / 255.0
    return Color(red: v, green: v, blue: v)
}

/// oklch (CSS notation: L 0..1, C, H degrees) → sRGB Color.
func oklch(_ l: Double, _ c: Double, _ hDeg: Double) -> Color {
    let rgb = oklchToSrgb(l: l, c: c, hDeg: hDeg)
    return Color(red: Double(rgb[0]), green: Double(rgb[1]), blue: Double(rgb[2]))
}

/// oklch → sRGB (each 0..1, clamped/gamut-clipped per channel).
func oklchToSrgb(l: Double, c: Double, hDeg: Double) -> [Double] {
    let h = hDeg * .pi / 180
    let a = c * cos(h)
    let b = c * sin(h)

    // OKLab → LMS (cube roots undone)
    let lPrime = l + 0.39633778 * a + 0.21580376 * b
    let mPrime = l - 0.105561346 * a - 0.06385417 * b
    let sPrime = l - 0.08948418 * a - 1.2914855 * b
    let (l3, m3, s3) = (lPrime * lPrime * lPrime, mPrime * mPrime * mPrime, sPrime * sPrime * sPrime)

    // LMS → linear sRGB
    let r = 4.0767417 * l3 - 3.3077116 * m3 + 0.23096993 * s3
    let g = -1.268438 * l3 + 2.6097574 * m3 - 0.3413194 * s3
    let bl = -0.0041960863 * l3 - 0.7034186 * m3 + 1.7076147 * s3

    return [gammaEncode(r), gammaEncode(g), gammaEncode(bl)]
}

private func gammaEncode(_ x: Double) -> Double {
    let x = min(max(x, 0), 1)
    return x <= 0.0031308 ? 12.92 * x : 1.055 * pow(x, 1.0 / 2.4) - 0.055
}

// MARK: - Floating Liquid Glass chrome

extension View {
    /// Unified native Liquid Glass surface for floating session chrome
    /// (composer shell, status capsules, slash/mention popups, goal strip,
    /// jump button, banners, and scope chips). Uses pure `.regular` glass —
    /// with no surface tint slab, background wash, or flat stroke border —
    /// so every floating control matches `.buttonStyle(.glass)` and native
    /// toolbar glass in both light and dark appearances.
    func floatingGlassSurface<S: Shape>(in shape: S, interactive: Bool = false) -> some View {
        glassEffect(interactive ? .regular.interactive() : .regular, in: shape)
    }
}

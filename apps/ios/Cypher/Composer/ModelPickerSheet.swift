// Unified desktop-aligned Model Picker (Scheme A: PR #168 parity) and shared
// adaptive Sheet/Popover presentation helper, plus the shared PickRow used by
// git ref/checkout sheets.

import SwiftUI
import UIKit

// MARK: - Adaptive presentation

/// How `ModelPickerSheet` is hosted: compact bottom sheet on iPhone / folded Duo,
/// or a fixed-width desktop-style popover anchored above `ModelChip` on iPad /
/// unfolded Duo.
enum ModelPickerPresentationStyle: Equatable, Sendable {
    case sheet
    case popover
}

enum ModelPickerLayout {
    static let popoverWidth: CGFloat = 360
    static let popoverTopHeight: CGFloat = 276
    static let railWidth: CGFloat = 44
    static let railButtonSize: CGFloat = 36
    static let railPadding: CGFloat = 4
    static let railGap: CGFloat = 4
    static let railCornerRadius: CGFloat = 12
    static let rowHeight: CGFloat = 44
    static let rowCornerRadius: CGFloat = 10
    static let trayCornerRadius: CGFloat = 12
    static let optionPillMinHeight: CGFloat = 32
    static let optionPillCornerRadius: CGFloat = 8

    static let selectedRowFill = Theme.adaptive(light: .black.opacity(0.06), dark: .white.opacity(0.11))
    static let selectedRowRing = Theme.adaptive(light: .black.opacity(0.07), dark: .white.opacity(0.09))
    static let softTrayFill = Theme.adaptive(light: .black.opacity(0.036), dark: .white.opacity(0.04))
    static let optionPillIdleFill = whiteAlpha(0.05)
    static let optionPillActiveFill = whiteAlpha(0.13)
}

/// Shared adaptive presentation modifier used by both `ComposerView` and
/// `NewSessionView`:
/// - Compact (`usePopover == false`): lightweight drag-indicator `.sheet` with
///   no navigation bar.
/// - Tablet / unfolded Duo (`usePopover == true`): `.popover` anchored above
///   `ModelChip` (`arrowEdge: .bottom`) with explicit
///   `.presentationCompactAdaptation(.popover)` so unfolded Duo (669pt wide)
///   never degrades to a sheet.
struct ModelPickerPresentationModifier<PickerContent: View>: ViewModifier {
    @Binding var isPresented: Bool
    let usePopover: Bool
    @ViewBuilder let pickerContent: (ModelPickerPresentationStyle) -> PickerContent

    private var popoverBinding: Binding<Bool> {
        Binding(
            get: { isPresented && usePopover },
            set: { next in
                if usePopover {
                    isPresented = next
                } else if !next {
                    isPresented = false
                }
            })
    }

    private var sheetBinding: Binding<Bool> {
        Binding(
            get: { isPresented && !usePopover },
            set: { next in
                if !usePopover {
                    isPresented = next
                } else if !next {
                    isPresented = false
                }
            })
    }

    func body(content: Content) -> some View {
        content
            .popover(isPresented: popoverBinding, attachmentAnchor: .rect(.bounds), arrowEdge: .bottom) {
                pickerContent(.popover)
                    .frame(width: ModelPickerLayout.popoverWidth)
                    .presentationBackground(SheetStyle.panel)
                    .presentationCompactAdaptation(.popover)
            }
            .sheet(isPresented: sheetBinding) {
                pickerContent(.sheet)
                    .presentationDetents([.medium, .large])
                    .presentationDragIndicator(.visible)
                    .presentationCornerRadius(32)
                    .presentationBackground(SheetStyle.panel)
            }
            .onChange(of: usePopover) { _, _ in
                if isPresented {
                    isPresented = false
                }
            }
    }
}

extension View {
    func modelPickerPresentation<PickerContent: View>(
        isPresented: Binding<Bool>,
        usePopover: Bool,
        @ViewBuilder content: @escaping (ModelPickerPresentationStyle) -> PickerContent
    ) -> some View {
        modifier(
            ModelPickerPresentationModifier(
                isPresented: isPresented,
                usePopover: usePopover,
                pickerContent: content))
    }
}

// MARK: - Model picker sheet / popover

/// Desktop PR #168–aligned unified model picker:
/// 1. Top dual-column area: floating rounded provider icon rail (+ favorites star,
///    hidden while searching) beside a borderless search bar, uppercase group
///    heading, and divider-free 44pt single-line model rows with star toggles.
/// 2. Bottom independent soft-inset trays (zero horizontal divider lines):
///    - Thinking stepped Liquid Glass slider (hidden when the chosen model has no
///      reasoning levels).
///    - Model options pills (shown only when the chosen model advertises options).
struct ModelPickerSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var colorScheme

    /// Empty means unavailable, never a static fallback.
    let models: [ModelInfo]
    let modelId: String
    let reasoning: String?
    var modelOptions: [String: JSONValue] = [:]
    var loading = false
    var presentationStyle: ModelPickerPresentationStyle = .sheet
    var onRefresh: (() -> Void)?
    /// The host's Antigravity when it has no models to offer here
    /// ("Sign in on the desktop"): a read-only line, never a button — the
    /// phone doesn't sign agy in (docs/design/antigravity.md §Q7).
    var antigravityNote: String? = nil
    /// Why the host's Antigravity chats can't start yet (permission control
    /// off there; HarnessCatalog.antigravityControlNote), under its group.
    var antigravityControlNote: String? = nil
    /// The host whose Settings → Permissions the line opens (over this
    /// sheet/popover); nil offers no button.
    var permissionsDeviceId: String? = nil
    /// Local favorites persistence (injectable for isolated unit tests).
    var favorites: ModelFavoritesStore = .shared
    let onSelect: (_ modelId: String, _ reasoning: String?, _ modelOptions: [String: JSONValue]) -> Void

    @State private var activeRail: ModelPickerRail?
    @State private var searchText = ""
    @State private var showPermissions = false

    init(
        models: [ModelInfo],
        modelId: String,
        reasoning: String?,
        modelOptions: [String: JSONValue] = [:],
        loading: Bool = false,
        presentationStyle: ModelPickerPresentationStyle = .sheet,
        onRefresh: (() -> Void)? = nil,
        antigravityNote: String? = nil,
        antigravityControlNote: String? = nil,
        permissionsDeviceId: String? = nil,
        favorites: ModelFavoritesStore = .shared,
        onSelect: @escaping (_ modelId: String, _ reasoning: String?, _ modelOptions: [String: JSONValue]) -> Void
    ) {
        self.models = models
        self.modelId = modelId
        self.reasoning = reasoning
        self.modelOptions = modelOptions
        self.loading = loading
        self.presentationStyle = presentationStyle
        self.onRefresh = onRefresh
        self.antigravityNote = antigravityNote
        self.antigravityControlNote = antigravityControlNote
        self.permissionsDeviceId = permissionsDeviceId
        self.favorites = favorites
        self.onSelect = onSelect
    }

    /// Convenience initializer for call sites that do not track `modelOptions`.
    init(
        models: [ModelInfo],
        modelId: String,
        reasoning: String?,
        loading: Bool = false,
        presentationStyle: ModelPickerPresentationStyle = .sheet,
        onRefresh: (() -> Void)? = nil,
        antigravityNote: String? = nil,
        antigravityControlNote: String? = nil,
        permissionsDeviceId: String? = nil,
        favorites: ModelFavoritesStore = .shared,
        onSelect: @escaping (_ modelId: String, _ reasoning: String?) -> Void
    ) {
        self.init(
            models: models,
            modelId: modelId,
            reasoning: reasoning,
            modelOptions: [:],
            loading: loading,
            presentationStyle: presentationStyle,
            onRefresh: onRefresh,
            antigravityNote: antigravityNote,
            antigravityControlNote: antigravityControlNote,
            permissionsDeviceId: permissionsDeviceId,
            favorites: favorites,
            onSelect: { id, level, _ in onSelect(id, level) })
    }

    private var groups: [HarnessCatalog.ProviderGroup] { HarnessCatalog.providerGroups(models) }
    private var current: ModelInfo? { models.first { $0.id == modelId } }
    private var trimmedQuery: String { searchText.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var isSearching: Bool { !trimmedQuery.isEmpty }

    private var defaultProviderId: String? {
        let provider = HarnessCatalog.providerId(of: modelId)
        if groups.contains(where: { $0.id == provider }) { return provider }
        return groups.first?.id
    }

    private var effectiveRail: ModelPickerRail {
        if let activeRail {
            switch activeRail {
            case .favorites:
                return .favorites
            case .provider(let id) where groups.contains(where: { $0.id == id }):
                return .provider(id)
            case .provider:
                break
            }
        }
        if let provider = defaultProviderId {
            return .provider(provider)
        }
        return .favorites
    }

    private var isFavoritesView: Bool {
        !isSearching && effectiveRail == .favorites
    }

    private var viewedProviderId: String? {
        guard case .provider(let id) = effectiveRail else { return nil }
        return id
    }

    private var viewedGroup: HarnessCatalog.ProviderGroup? {
        guard let viewedProviderId else { return nil }
        return groups.first { $0.id == viewedProviderId }
    }

    private var visibleRows: [ModelInfo] {
        HarnessCatalog.visibleModels(
            in: models,
            rail: effectiveRail,
            query: trimmedQuery,
            favorites: favorites.favoriteIds)
    }

    private var headingText: String? {
        HarnessCatalog.listHeading(
            searching: isSearching,
            favoritesView: isFavoritesView,
            viewedGroup: viewedGroup)
    }

    /// The level in effect for the current model: the chosen one if it
    /// takes it, else its default.
    private var currentLevel: String? {
        guard let current else { return nil }
        if let reasoning, current.reasoningLevels.contains(reasoning) { return reasoning }
        return HarnessCatalog.defaultReasoning(for: current)
    }

    private var showsThinkingTray: Bool {
        guard !loading, let current else { return false }
        return !current.reasoningLevels.isEmpty && currentLevel != nil
    }

    private var showsOptionsTray: Bool {
        guard !loading, let current else { return false }
        return !current.options.isEmpty
    }

    var body: some View {
        VStack(spacing: 0) {
            if loading && models.isEmpty {
                loadingState
            } else if groups.isEmpty {
                emptyCatalogState
            } else {
                topDualColumn
                bottomTrays
            }
        }
        .padding(.top, presentationStyle == .sheet ? 14 : 4)
        .padding(.bottom, presentationStyle == .sheet ? 10 : 8)
        .frame(
            maxWidth: .infinity,
            maxHeight: presentationStyle == .sheet ? .infinity : nil,
            alignment: .top
        )
        .background(SheetStyle.panel)
        .accessibilityAction(.escape) {
            dismiss()
        }
        .sheet(isPresented: $showPermissions, onDismiss: { onRefresh?() }) {
            PermissionSettingsView(deviceId: permissionsDeviceId)
        }
        .onAppear {
            primeInitialRail()
        }
        .onChange(of: models.isEmpty) { _, isEmpty in
            if !isEmpty, activeRail == nil {
                primeInitialRail()
            }
        }
    }

    private func primeInitialRail() {
        guard activeRail == nil, !models.isEmpty else { return }
        if favorites.hasAny(in: models) {
            activeRail = .favorites
        } else if let provider = defaultProviderId {
            activeRail = .provider(provider)
        }
    }

    // MARK: Top dual-column area

    private var topDualColumn: some View {
        HStack(alignment: .top, spacing: 0) {
            if !isSearching {
                providerRailContainer
                    .padding(.leading, 10)
                    .padding(.top, 6)
                    .padding(.bottom, 6)
            }
            rightModelPane
        }
        .frame(
            maxWidth: .infinity,
            minHeight: presentationStyle == .popover ? 150 : nil,
            idealHeight: presentationStyle == .popover ? ModelPickerLayout.popoverTopHeight : nil,
            maxHeight: presentationStyle == .popover ? ModelPickerLayout.popoverTopHeight : .infinity,
            alignment: .top)
    }

    // MARK: Left floating provider icon rail

    @ViewBuilder
    private var providerRailContainer: some View {
        if groups.count > 5 {
            ScrollView(.vertical, showsIndicators: false) {
                providerRailItems
            }
            .frame(width: ModelPickerLayout.railWidth)
            .background(railCardChrome)
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("model-provider-rail")
        } else {
            providerRailItems
                .frame(width: ModelPickerLayout.railWidth)
                .background(railCardChrome)
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier("model-provider-rail")
        }
    }

    private var railCardChrome: some View {
        RoundedRectangle(cornerRadius: ModelPickerLayout.railCornerRadius, style: .continuous)
            .fill(Theme.surfaceRaised)
            .overlay(
                RoundedRectangle(cornerRadius: ModelPickerLayout.railCornerRadius, style: .continuous)
                    .strokeBorder(whiteAlpha(0.06), lineWidth: 0.5)
            )
            .shadow(
                color: .black.opacity(colorScheme == .dark ? 0.28 : 0.09),
                radius: colorScheme == .dark ? 5 : 4,
                x: 0,
                y: 1.5)
    }

    private var providerRailItems: some View {
        VStack(spacing: ModelPickerLayout.railGap) {
            favoritesRailButton
            ForEach(groups) { group in
                providerRailButton(group)
            }
        }
        .padding(ModelPickerLayout.railPadding)
    }

    private var favoritesRailButton: some View {
        let selected = isFavoritesView
        return Button {
            UISelectionFeedbackGenerator().selectionChanged()
            withAnimation(Motion.fadeQuick) {
                activeRail = .favorites
            }
        } label: {
            Image(systemName: "star.fill")
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(selected ? Theme.text : Theme.textMuted.opacity(0.55))
                .frame(
                    width: ModelPickerLayout.railButtonSize,
                    height: ModelPickerLayout.railButtonSize
                )
                .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Favorites")
        .accessibilityIdentifier("model-rail-favorites")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func providerRailButton(_ group: HarnessCatalog.ProviderGroup) -> some View {
        let viewed = !isFavoritesView && viewedProviderId == group.id
        return Button {
            UISelectionFeedbackGenerator().selectionChanged()
            withAnimation(Motion.fadeQuick) {
                activeRail = .provider(group.id)
            }
        } label: {
            ProviderRailMark(providerId: group.id, viewed: viewed)
                .frame(
                    width: ModelPickerLayout.railButtonSize,
                    height: ModelPickerLayout.railButtonSize
                )
                .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityLabel(group.name)
        .accessibilityIdentifier("model-provider-\(group.id)")
        .accessibilityAddTraits(viewed ? .isSelected : [])
    }

    // MARK: Right pane (search + heading + model list)

    private var rightModelPane: some View {
        VStack(alignment: .leading, spacing: 0) {
            searchRow
            if let headingText {
                Text(headingText.uppercased())
                    .font(Theme.sans(11, weight: .medium))
                    .kerning(0.9)
                    .foregroundStyle(Theme.textMuted.opacity(0.6))
                    .lineLimit(1)
                    .padding(.horizontal, 14)
                    .padding(.top, 2)
                    .padding(.bottom, 5)
                    .accessibilityIdentifier("model-list-heading")
            }
            ScrollView(.vertical, showsIndicators: false) {
                VStack(alignment: .leading, spacing: 4) {
                    if visibleRows.isEmpty {
                        emptyListNote
                    } else {
                        ForEach(visibleRows) { model in
                            modelRow(model)
                        }
                    }

                    if !isSearching, !isFavoritesView, viewedProviderId == HarnessCatalog.antigravity,
                        let antigravityControlNote
                    {
                        AntigravityControlLine(
                            note: antigravityControlNote,
                            onOpen: permissionsDeviceId == nil ? nil : { showPermissions = true }
                        )
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                        .background(
                            ModelPickerLayout.softTrayFill,
                            in: RoundedRectangle(cornerRadius: ModelPickerLayout.rowCornerRadius, style: .continuous)
                        )
                        .padding(.top, 4)
                    }

                    if !loading, !isSearching, let antigravityNote,
                        !groups.contains(where: { $0.id == HarnessCatalog.antigravity })
                    {
                        antigravityNoteRow(antigravityNote)
                            .padding(.top, 4)
                    }
                }
                .padding(.horizontal, 8)
                .padding(.top, 2)
                .padding(.bottom, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    private var searchRow: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 14, weight: .medium))
                .foregroundStyle(Theme.textMuted.opacity(0.7))
                .accessibilityHidden(true)

            TextField(
                "",
                text: $searchText,
                prompt: Text("Search models…").foregroundStyle(Theme.textMuted.opacity(0.6))
            )
            .font(Theme.sans(14))
            .foregroundStyle(Theme.text)
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .submitLabel(.done)
            .accessibilityIdentifier("model-search-field")

            if !searchText.isEmpty {
                Button {
                    searchText = ""
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 15))
                        .foregroundStyle(Theme.textMuted.opacity(0.65))
                        .frame(width: 28, height: 28)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Clear search")
                .accessibilityIdentifier("model-search-clear")
            }

            if let onRefresh {
                Button(action: onRefresh) {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Theme.textMuted.opacity(loading ? 0.35 : 0.7))
                        .frame(width: 30, height: 30)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .disabled(loading)
                .accessibilityLabel("Refresh")
                .accessibilityIdentifier("model-refresh-button")
            }

            if presentationStyle == .sheet {
                Button {
                    dismiss()
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.textMuted.opacity(0.75))
                        .frame(width: 28, height: 28)
                        .background(whiteAlpha(0.06), in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Close")
                .accessibilityIdentifier("model-picker-close")
            }
        }
        .padding(.leading, 14)
        .padding(.trailing, 10)
        .frame(height: 44)
    }

    private func modelRow(_ m: ModelInfo) -> some View {
        let selected = m.id == modelId
        let isFav = favorites.isFavorite(m.id)
        let showInlineProvider = isSearching || isFavoritesView
        let providerTitle = HarnessCatalog.providerName(HarnessCatalog.providerId(of: m.id))
        let rowShape = RoundedRectangle(cornerRadius: ModelPickerLayout.rowCornerRadius, style: .continuous)

        return HStack(spacing: 4) {
            Button {
                UISelectionFeedbackGenerator().selectionChanged()
                if isSearching {
                    activeRail = .provider(HarnessCatalog.providerId(of: m.id))
                }
                let nextLevel = Self.level(keeping: reasoning, on: m)
                let nextOptions =
                    m.id == modelId
                    ? modelOptions
                    : HarnessCatalog.prunedModelOptions(modelOptions, for: m)
                onSelect(m.id, nextLevel, nextOptions)
            } label: {
                HStack(spacing: 6) {
                    Text(m.label)
                        .font(Theme.sans(14, weight: selected ? .semibold : .medium))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                    if showInlineProvider {
                        Text(providerTitle)
                            .font(Theme.sans(12))
                            .foregroundStyle(Theme.textMuted.opacity(0.65))
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                    Spacer(minLength: 4)
                }
                .padding(.leading, 11)
                .padding(.trailing, 4)
                .frame(maxWidth: .infinity, minHeight: ModelPickerLayout.rowHeight, alignment: .leading)
                .contentShape(rowShape)
            }
            .buttonStyle(ModelRowPressStyle(cornerRadius: ModelPickerLayout.rowCornerRadius))
            .accessibilityIdentifier("model-row-\(m.id)")
            .accessibilityAddTraits(selected ? .isSelected : [])

            Button {
                UISelectionFeedbackGenerator().selectionChanged()
                withAnimation(Motion.fadeQuick) {
                    favorites.toggle(m.id)
                }
            } label: {
                Image(systemName: isFav ? "star.fill" : "star")
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(isFav ? Theme.warning : Theme.textMuted.opacity(0.45))
                    .frame(width: 32, height: 32)
                    .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
            }
            .buttonStyle(.plain)
            .padding(.trailing, 6)
            .accessibilityLabel(isFav ? "Remove \(m.label) from favorites" : "Add \(m.label) to favorites")
            .accessibilityIdentifier("model-star-\(m.id)")
            .accessibilityAddTraits(isFav ? .isSelected : [])
        }
        .frame(minHeight: ModelPickerLayout.rowHeight)
        .background(selected ? ModelPickerLayout.selectedRowFill : .clear, in: rowShape)
        .overlay {
            if selected {
                rowShape.strokeBorder(ModelPickerLayout.selectedRowRing, lineWidth: 1)
            }
        }
    }

    private var emptyListNote: some View {
        let message =
            isSearching
            ? "No models found"
            : (isFavoritesView
                ? "No starred models yet — tap a row\u{2019}s star"
                : "No models available")
        return Text(message)
            .font(Theme.sans(12.5))
            .foregroundStyle(Theme.textMuted.opacity(0.65))
            .multilineTextAlignment(.center)
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 12)
            .padding(.vertical, 28)
    }

    private var loadingState: some View {
        VStack(spacing: 10) {
            if presentationStyle == .sheet {
                HStack {
                    Spacer()
                    Button {
                        dismiss()
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(Theme.textMuted.opacity(0.75))
                            .frame(width: 28, height: 28)
                            .background(whiteAlpha(0.06), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Close")
                }
                .padding(.horizontal, 14)
            }
            Spacer(minLength: 32)
            ProgressView()
                .controlSize(.regular)
                .tint(Theme.textMuted)
            Text("Loading models…")
                .font(Theme.sans(13))
                .foregroundStyle(Theme.textMuted)
            Spacer(minLength: 32)
        }
        .frame(
            maxWidth: .infinity,
            minHeight: presentationStyle == .popover ? ModelPickerLayout.popoverTopHeight : 220)
    }

    private var emptyCatalogState: some View {
        VStack(spacing: 12) {
            searchRow
            Spacer(minLength: 24)
            Text("No models loaded. Close this picker and retry from the session.")
                .font(Theme.sans(13))
                .foregroundStyle(Theme.textMuted)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 24)
            if !loading, let antigravityNote {
                antigravityNoteRow(antigravityNote)
                    .padding(.horizontal, 14)
            }
            Spacer(minLength: 24)
        }
        .frame(
            maxWidth: .infinity,
            minHeight: presentationStyle == .popover ? ModelPickerLayout.popoverTopHeight : 220)
    }

    /// Antigravity's state on the host, read-only (soft borderless inset style).
    private func antigravityNoteRow(_ note: String) -> some View {
        HStack(spacing: 10) {
            HarnessBadge(harness: HarnessCatalog.antigravity, size: 14, neutral: Theme.textMuted)
            Text("Antigravity")
                .font(Theme.sans(13.5, weight: .medium))
                .foregroundStyle(Theme.textMuted)
                .lineLimit(1)
            Spacer(minLength: 8)
            Text(note)
                .font(Theme.sans(12))
                .foregroundStyle(Theme.textMuted)
                .lineLimit(2)
                .multilineTextAlignment(.trailing)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            ModelPickerLayout.softTrayFill,
            in: RoundedRectangle(cornerRadius: ModelPickerLayout.rowCornerRadius, style: .continuous)
        )
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("model-antigravity-note")
    }

    // MARK: Bottom independent soft-inset trays (zero dividers)

    @ViewBuilder
    private var bottomTrays: some View {
        if showsThinkingTray || showsOptionsTray {
            VStack(spacing: 8) {
                if let current, let currentLevel, !current.reasoningLevels.isEmpty {
                    thinkingTray(model: current, level: currentLevel)
                }
                if let current, !current.options.isEmpty {
                    optionsTray(model: current)
                }
            }
            .padding(.horizontal, 10)
            .padding(.top, 6)
        }
    }

    private func thinkingTray(model: ModelInfo, level: String) -> some View {
        ThinkingSliderView(
            levels: model.reasoningLevels,
            selectedLevel: level
        ) { picked in
            onSelect(model.id, picked, modelOptions)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(
            ModelPickerLayout.softTrayFill,
            in: RoundedRectangle(cornerRadius: ModelPickerLayout.trayCornerRadius, style: .continuous)
        )
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("model-thinking-block")
    }

    private func optionsTray(model: ModelInfo) -> some View {
        WrappingOptionFlow(spacing: 6, lineSpacing: 6) {
            ForEach(model.options) { option in
                let selectedChoice = HarnessCatalog.effectiveChoiceId(for: option, in: modelOptions)
                if let toggle = HarnessCatalog.binaryToggleOption(option) {
                    let isOn = selectedChoice == toggle.on.id
                    let nextId = isOn ? toggle.off.id : toggle.on.id
                    let pillLabel = HarnessCatalog.binaryTogglePillLabel(option: option, onChoice: toggle.on)
                    softOptionPill(
                        label: pillLabel,
                        active: isOn,
                        identifier: "model-option-\(option.id)"
                    ) {
                        let nextOptions = HarnessCatalog.updatingModelOption(
                            modelOptions, option: option, choiceId: nextId)
                        onSelect(model.id, currentLevel, nextOptions)
                    }
                } else {
                    ForEach(option.choices) { choice in
                        let isActive = selectedChoice == choice.id
                        softOptionPill(
                            label: choice.label,
                            active: isActive,
                            identifier: "model-option-\(option.id)-\(choice.id)"
                        ) {
                            let nextOptions = HarnessCatalog.updatingModelOption(
                                modelOptions, option: option, choiceId: choice.id)
                            onSelect(model.id, currentLevel, nextOptions)
                        }
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(
            ModelPickerLayout.softTrayFill,
            in: RoundedRectangle(cornerRadius: ModelPickerLayout.trayCornerRadius, style: .continuous)
        )
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("model-options-block")
    }

    private func softOptionPill(
        label: String,
        active: Bool,
        identifier: String,
        action: @escaping () -> Void
    ) -> some View {
        let pillShape = RoundedRectangle(cornerRadius: ModelPickerLayout.optionPillCornerRadius, style: .continuous)
        return Button {
            UISelectionFeedbackGenerator().selectionChanged()
            action()
        } label: {
            Text(label)
                .font(Theme.sans(12.5, weight: active ? .medium : .regular))
                .foregroundStyle(active ? Theme.text : Theme.textMuted)
                .lineLimit(1)
                .padding(.horizontal, 11)
                .frame(minHeight: ModelPickerLayout.optionPillMinHeight)
                .background(
                    active ? ModelPickerLayout.optionPillActiveFill : ModelPickerLayout.optionPillIdleFill,
                    in: pillShape
                )
                .contentShape(pillShape)
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(identifier)
        .accessibilityAddTraits(active ? .isSelected : [])
    }

    /// The level a newly picked model runs at: the current one if it takes
    /// it, else its default (nil for a model without levels).
    static func level(keeping reasoning: String?, on model: ModelInfo) -> String? {
        if let reasoning, model.reasoningLevels.contains(reasoning) { return reasoning }
        return HarnessCatalog.defaultReasoning(for: model)
    }
}

// MARK: - Provider rail icons

/// Desktop parity (`pickers/render.rs::model_rail` + `generic_provider_mark`):
/// selection is ICON COLOR ONLY (uniform muted grey when idle, brand color or
/// full `Theme.text` when viewed). Generic/custom providers render a globe with
/// a single-letter corner badge.
private struct ProviderRailMark: View {
    let providerId: String
    let viewed: Bool

    private let iconSize: CGFloat = 18

    private var idleColor: Color { Theme.textMuted.opacity(0.55) }

    var body: some View {
        if let harness = HarnessCatalog.providerBadgeHarness(providerId),
            let mark = BrandMark.forHarness(harness)
        {
            let realColor = BrandMark.brandTint(for: harness) ?? Theme.text
            BrandMarkShape(mark: mark)
                .fill(
                    viewed ? realColor : idleColor,
                    style: FillStyle(eoFill: mark.evenOddFill)
                )
                .frame(width: iconSize, height: iconSize)
        } else if providerId == "devin" {
            BotFaceView(face: .botChip, size: iconSize, color: viewed ? Theme.text : idleColor)
        } else {
            genericGlobeMark(color: viewed ? Theme.text : idleColor)
        }
    }

    private func genericGlobeMark(color: Color) -> some View {
        ZStack {
            Image(systemName: "globe")
                .font(.system(size: iconSize - 1, weight: .regular))
                .foregroundStyle(color)

            Text(HarnessCatalog.providerInitial(for: providerId))
                .font(Theme.sans(7, weight: .semibold))
                .foregroundStyle(color)
                .frame(width: 11, height: 11)
                .background(
                    Theme.surfaceRaised,
                    in: RoundedRectangle(cornerRadius: 3, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 3, style: .continuous)
                        .strokeBorder(whiteAlpha(viewed ? 0.20 : 0.10), lineWidth: 0.5)
                )
                .shadow(color: .black.opacity(0.22), radius: 1.2, x: 0, y: 0.5)
                .offset(x: 6, y: 6)
        }
        .frame(width: iconSize + 6, height: iconSize + 6)
    }
}

private struct ModelRowPressStyle: ButtonStyle {
    let cornerRadius: CGFloat

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(
                configuration.isPressed ? whiteAlpha(0.05) : .clear,
                in: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
            )
            .animation(.easeOut(duration: 0.12), value: configuration.isPressed)
    }
}

/// Compact left-aligned wrapping flow layout for model option pills.
private struct WrappingOptionFlow: Layout {
    var spacing: CGFloat = 6
    var lineSpacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let maxWidth = proposal.width ?? .infinity
        var currentX: CGFloat = 0
        var currentY: CGFloat = 0
        var lineHeight: CGFloat = 0
        var usedWidth: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if currentX > 0, currentX + size.width > maxWidth {
                currentX = 0
                currentY += lineHeight + lineSpacing
                lineHeight = 0
            }
            usedWidth = max(usedWidth, currentX + size.width)
            currentX += size.width + spacing
            lineHeight = max(lineHeight, size.height)
        }
        return CGSize(width: proposal.width ?? usedWidth, height: currentY + lineHeight)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var currentX = bounds.minX
        var currentY = bounds.minY
        var lineHeight: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if currentX > bounds.minX, currentX + size.width > bounds.maxX {
                currentX = bounds.minX
                currentY += lineHeight + lineSpacing
                lineHeight = 0
            }
            subview.place(at: CGPoint(x: currentX, y: currentY), proposal: ProposedViewSize(size))
            currentX += size.width + spacing
            lineHeight = max(lineHeight, size.height)
        }
    }
}

// MARK: - Shared picker row

/// t3's ModelRow — the ONE row style every picker sheet uses (ref, checkout):
/// the selected row is a filled high-contrast pill with a trailing checkmark;
/// unselected rows sit almost flat on the sheet. Optional leading line icon
/// and a busy spinner for rows whose pick runs async (git checkouts).
struct PickRow: View {
    let title: String
    var subtitle: String?
    var icon: LineIcon?
    var busy = false
    let selected: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 10) {
                if let icon {
                    LineIconView(
                        icon, size: 15,
                        color: selected ? Theme.bg : Theme.textMuted
                    )
                    .frame(width: 20)
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(Theme.sans(15, weight: .medium))
                        .foregroundStyle(selected ? Theme.bg : Theme.text)
                    if let subtitle {
                        Text(subtitle)
                            .font(Theme.sans(12))
                            .foregroundStyle(selected ? Theme.bg.opacity(0.65) : Theme.textMuted)
                    }
                }
                Spacer(minLength: 8)
                if busy {
                    ProgressView()
                        .controlSize(.small)
                        .tint(selected ? Theme.bg : Theme.textMuted)
                } else {
                    Image(systemName: "checkmark")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Theme.bg)
                        .opacity(selected ? 1 : 0)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 11)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                selected ? AnyShapeStyle(Theme.text) : AnyShapeStyle(whiteAlpha(0.03)),
                in: RoundedRectangle(cornerRadius: 12)
            )
            .contentShape(RoundedRectangle(cornerRadius: 12))
        }
        .buttonStyle(SheetRowButtonStyle())
    }
}

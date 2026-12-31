// Composer picker chips: the generic chip and the model chip.

import SwiftUI

// MARK: - Composer chip

/// The composer's picker trigger chip: optional brand mark, label, an
/// optional quieter detail, and an optional trailing chevron. The model chip
/// omits the chevron to match the desktop `trigger_chip`'s quiet chrome and
/// carries its reasoning + active model options as the muted suffix
/// ("Claude Opus 5.5 · High · Fast").
struct ComposerChip: View {
    let label: String
    var detail: String?
    var badgeHarness: String?
    var showsChevron = true
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 6) {
                if let badgeHarness {
                    HarnessBadge(harness: badgeHarness, size: 15)
                }
                Text(label)
                    .font(Theme.sans(13, weight: .medium))
                    .foregroundStyle(Theme.text.opacity(0.9))
                    .lineLimit(1)
                if let detail {
                    Text("·")
                        .font(Theme.sans(13))
                        .foregroundStyle(Theme.textFaint)
                    Text(detail)
                        .font(Theme.sans(13, weight: .medium))
                        .foregroundStyle(Theme.textMuted)
                        .lineLimit(1)
                }
                if showsChevron {
                    Image(systemName: "chevron.down")
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(Theme.textFaint)
                }
            }
            .padding(.horizontal, 13)
            .frame(height: 40)
            .background(whiteAlpha(0.08), in: Capsule())
            .overlay(Capsule().strokeBorder(whiteAlpha(0.08), lineWidth: 1))
        }
        .buttonStyle(ChipPressButtonStyle())
    }
}

/// The one model chip both composers show: the provider's mark, the model
/// and, when applicable, its concise traits suffix (thinking level + active
/// non-baseline model options), without a trailing chevron.
struct ModelChip: View {
    let model: ModelInfo?
    /// Shown while no catalog model matches (a configured id, or nothing).
    var fallbackLabel = "Select model"
    let reasoning: String?
    var modelOptions: [String: JSONValue] = [:]
    let action: () -> Void

    private var traitsSuffix: String? {
        HarnessCatalog.modelChipTraitsSuffix(
            model: model,
            reasoning: reasoning,
            selections: modelOptions)
    }

    var body: some View {
        ComposerChip(
            label: model?.label ?? fallbackLabel,
            detail: traitsSuffix,
            badgeHarness: model.flatMap {
                HarnessCatalog.providerBadgeHarness(HarnessCatalog.providerId(of: $0.id))
            },
            showsChevron: false,
            action: action
        )
        .accessibilityIdentifier("model-chip")
    }
}

/// The chat's permission level at Full access: an amber shield beside the
/// model chip that opens the levels (pickers/render.rs; Ask before edits and
/// Edit project show nothing). Picking one sets it for the chat.
struct PermissionLevelChip: View {
    let level: PermissionLevel
    let onPick: (PermissionLevel) -> Void

    var body: some View {
        Menu {
            Section("Permissions") {
                ForEach(PermissionLevel.all, id: \.value) { option in
                    Button {
                        onPick(option)
                    } label: {
                        if option == level {
                            Label(option.label, systemImage: "checkmark")
                        } else {
                            Text(option.label)
                        }
                        Text(option.description)
                    }
                }
            }
        } label: {
            LineIconView(.shieldCheck, size: 17, color: Theme.warning)
                .frame(width: 40, height: 40)
                .background(Theme.warning.opacity(0.12), in: Circle())
                .overlay(Circle().strokeBorder(Theme.warning.opacity(0.25), lineWidth: 1))
        }
        .accessibilityLabel("Permissions: \(level.label)")
        .accessibilityIdentifier("permission-level-chip")
    }
}

// Empty state for Sessions when no projects exist yet: separates the first-time
// "no Mac/Linux host connected yet" state from the "host connected, ready to
// add a project" state so new iOS users never hit a dead-end "Add Project" button.

import SwiftUI
import UIKit

enum SessionsEmptyStateKind: Equatable {
    /// No non-iOS host computers (Mac or Linux) are linked to this account yet.
    case noHostDevices
    /// At least one Mac or Linux host is linked, but no projects exist yet.
    case hostReady(singleHostName: String?, hostCount: Int)

    static let linuxInstallCommand =
        "curl -fsSL https://letscypher.app/install.sh | sh && cypher setup"

    static func resolve(devices: [DeviceRow]) -> SessionsEmptyStateKind {
        let hosts = devices.filter { !isMobileDevice($0) }
        guard !hosts.isEmpty else { return .noHostDevices }
        let singleName =
            hosts.count == 1
            ? hosts[0].name.trimmingCharacters(in: .whitespacesAndNewlines)
            : nil
        return .hostReady(
            singleHostName: singleName?.isEmpty == false ? singleName : nil,
            hostCount: hosts.count
        )
    }

    static func isMobileDevice(_ device: DeviceRow) -> Bool {
        device.platform.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "ios"
    }

    var hostReadySubtitle: String {
        switch self {
        case .noHostDevices:
            return "iPhone and iPad are a remote control for coding agents running on Mac or Linux."
        case .hostReady(let singleHostName?, _):
            return "\(singleHostName) connected. Add a project folder to start your first session."
        case .hostReady(nil, let count):
            return count == 1
                ? "1 computer connected. Add a project folder to start your first session."
                : "\(count) computers connected. Add a project folder to start your first session."
        }
    }
}

struct SessionsEmptyStateView: View {
    let devices: [DeviceRow]
    var compactSidebar: Bool = false
    let onAddProject: () -> Void

    private var kind: SessionsEmptyStateKind {
        SessionsEmptyStateKind.resolve(devices: devices)
    }

    var body: some View {
        switch kind {
        case .noHostDevices:
            ConnectHostGuideView(compactSidebar: compactSidebar)
        case .hostReady:
            if compactSidebar {
                sidebarHostReadyCard
            } else {
                ContentUnavailableView {
                    Label("No Projects", systemImage: "folder.badge.plus")
                } description: {
                    Text(kind.hostReadySubtitle)
                } actions: {
                    Button("Add Project", action: onAddProject)
                        .buttonStyle(.glass)
                }
            }
        }
    }

    private var sidebarHostReadyCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("No Projects")
                .font(Theme.sans(14, weight: .semibold, relativeTo: .subheadline))
                .foregroundStyle(Theme.text)
            Text(kind.hostReadySubtitle)
                .font(Theme.sans(12, relativeTo: .caption))
                .foregroundStyle(Theme.textMuted)
                .fixedSize(horizontal: false, vertical: true)
            Button("Add Project", action: onAddProject)
                .font(Theme.sans(12.5, weight: .medium, relativeTo: .footnote))
                .buttonStyle(.glass)
                .padding(.top, 4)
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .sidebarCardPlate(isFocused: true)
        .padding(10)
        .frame(maxHeight: .infinity, alignment: .top)
    }
}

/// First-run iOS guide shown when no Mac or Linux host is linked yet.
struct ConnectHostGuideView: View {
    var compactSidebar: Bool = false

    @State private var copied = false
    @State private var copyResetTask: Task<Void, Never>?

    var body: some View {
        ScrollView {
            VStack(spacing: compactSidebar ? 14 : 20) {
                header
                stepsCard
                waitingLine
            }
            .frame(maxWidth: compactSidebar ? .infinity : 420)
            .padding(.horizontal, compactSidebar ? 12 : 24)
            .padding(.vertical, compactSidebar ? 14 : 32)
            .frame(maxWidth: .infinity)
        }
        .scrollBounceBehavior(.basedOnSize)
        .onDisappear { copyResetTask?.cancel() }
        .accessibilityIdentifier("connect-host-guide")
    }

    private var header: some View {
        VStack(spacing: 8) {
            Image(systemName: "desktopcomputer")
                .font(.system(size: compactSidebar ? 22 : 28, weight: .regular))
                .foregroundStyle(Theme.textMuted)
                .frame(width: compactSidebar ? 44 : 56, height: compactSidebar ? 44 : 56)
                .background(Theme.groupedCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                        .strokeBorder(Theme.border, lineWidth: 0.75)
                )

            Text("Connect a Mac or Linux host")
                .font(
                    Theme.sans(
                        compactSidebar ? 15 : 20,
                        weight: .semibold,
                        relativeTo: compactSidebar ? .headline : .title3
                    )
                )
                .foregroundStyle(Theme.text)
                .multilineTextAlignment(.center)

            Text("iPhone and iPad are a remote control for coding agents running on Mac or Linux.")
                .font(Theme.sans(compactSidebar ? 12.5 : 14, relativeTo: .subheadline))
                .foregroundStyle(Theme.textMuted)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var stepsCard: some View {
        VStack(alignment: .leading, spacing: 0) {
            macStep
                .padding(compactSidebar ? 12 : Theme.cardPad)

            Divider()
                .overlay(Theme.border)

            linuxStep
                .padding(compactSidebar ? 12 : Theme.cardPad)
        }
        .background(
            Theme.groupedCard,
            in: RoundedRectangle(cornerRadius: compactSidebar ? 16 : 20, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: compactSidebar ? 16 : 20, style: .continuous)
                .strokeBorder(Theme.border, lineWidth: 0.75)
        )
    }

    private var macStep: some View {
        HStack(alignment: .top, spacing: 12) {
            stepBadge(number: "1")
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Image(systemName: "laptopcomputer")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Theme.textMuted)
                    Text("macOS")
                        .font(Theme.sans(14, weight: .semibold, relativeTo: .subheadline))
                        .foregroundStyle(Theme.text)
                }
                (Text("Open Cypher for Mac and choose ")
                    + Text("Sign in & enable sync").fontWeight(.medium).foregroundStyle(Theme.text)
                    + Text(" with the same GitHub account."))
                    .font(Theme.sans(13, relativeTo: .footnote))
                    .foregroundStyle(Theme.textMuted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var linuxStep: some View {
        HStack(alignment: .top, spacing: 12) {
            stepBadge(number: "2")
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 6) {
                    Image(systemName: "terminal")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Theme.textMuted)
                    Text("Linux")
                        .font(Theme.sans(14, weight: .semibold, relativeTo: .subheadline))
                        .foregroundStyle(Theme.text)
                }

                VStack(alignment: .leading, spacing: 8) {
                    Text(SessionsEmptyStateKind.linuxInstallCommand)
                        .font(Theme.mono(11.5))
                        .foregroundStyle(Theme.text)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)

                    HStack {
                        Spacer(minLength: 0)
                        Button(action: copyLinuxCommand) {
                            HStack(spacing: 5) {
                                Image(systemName: copied ? "checkmark" : "doc.on.doc")
                                    .font(.system(size: 11.5, weight: .medium))
                                Text(copied ? "Copied" : "Copy")
                                    .font(Theme.sans(12, weight: .medium, relativeTo: .caption))
                            }
                            .foregroundStyle(copied ? Theme.success : Theme.text)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(Theme.groupedCard, in: Capsule())
                            .overlay(Capsule().strokeBorder(Theme.border, lineWidth: 0.75))
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(copied ? "Copied install command" : "Copy install command")
                        .accessibilityIdentifier("copy-linux-install")
                    }
                }
                .padding(10)
                .background(Theme.groupedInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func stepBadge(number: String) -> some View {
        Text(number)
            .font(Theme.sans(11.5, weight: .semibold, relativeTo: .caption2))
            .monospacedDigit()
            .foregroundStyle(Theme.textMuted)
            .frame(width: 22, height: 22)
            .background(Theme.groupedInset, in: Circle())
    }

    private var waitingLine: some View {
        HStack(spacing: 8) {
            ProgressView()
                .controlSize(.mini)
                .tint(Theme.textFaint)
            Text("Waiting for your first computer to appear…")
                .font(Theme.sans(12.5, relativeTo: .caption))
                .foregroundStyle(Theme.textFaint)
        }
        .accessibilityElement(children: .combine)
    }

    private func copyLinuxCommand() {
        UIPasteboard.general.string = SessionsEmptyStateKind.linuxInstallCommand
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        withAnimation(Motion.fadeQuick) {
            copied = true
        }
        copyResetTask?.cancel()
        copyResetTask = Task { @MainActor in
            try? await Task.sleep(for: .seconds(2))
            guard !Task.isCancelled else { return }
            withAnimation(Motion.fadeQuick) {
                copied = false
            }
        }
    }
}

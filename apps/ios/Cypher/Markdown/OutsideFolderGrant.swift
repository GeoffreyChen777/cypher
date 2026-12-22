// Session-scoped read-only folder grants for outside images and file previews:
// coordinates in-flight `GrantChatReadRoot` RPCs and host refusal messages per
// `(scope, folder)` across both image and file preview cards, and provides the
// shared neutral presentation and `Allow <folder>` button matching desktop.

import Observation
import SwiftUI

/// Presentation details for an outside-folder image or file preview card.
struct OutsideCardPresentation: Equatable, Sendable {
    /// Containing folder to send to `GrantChatReadRoot`; nil when non-grantable.
    let folder: String?
    /// Subtitle: `Outside this session · <displayFolder>` or
    /// `Outside this session's folders`.
    let subtitle: String
    /// Concise button copy (`Allow /tmp`, `Allow ~/Desktop`, `Allow …/shots`);
    /// nil when non-grantable.
    let allowLabel: String?
    /// Current grant status for `(scope, folder)`.
    let status: OutsideFolderGrantCoordinator.Status

    init(
        path: String,
        home: String?,
        canGrant: Bool,
        status: OutsideFolderGrantCoordinator.Status
    ) {
        let folder = canGrant ? ImageSource.outsideFolder(path) : nil
        self.folder = folder
        if let folder {
            let display = ImageSource.displayFolder(folder, home: home)
            subtitle = "Outside this session · \(display)"
            allowLabel = ImageSource.allowFolderLabel(folder, home: home)
        } else {
            subtitle = "Outside this session's folders"
            allowLabel = nil
        }
        self.status = folder != nil ? status : .idle
    }

    var granting: Bool { status == .granting }

    var refusal: String? {
        if case .refused(let message) = status { return message }
        return nil
    }

    /// Whether the `Allow <folder>` (or `Allowing…`) control should appear:
    /// hidden when non-grantable or after a permanent host policy refusal.
    var showsAction: Bool {
        guard folder != nil, allowLabel != nil else { return false }
        if case .refused(let message) = status,
            OutsideFolderGrantCoordinator.isPermanentRefusal(message)
        {
            return false
        }
        return true
    }
}

/// Observable per-scope revision counter shared by image and file-preview
/// loaders so granting an outside folder wakes only views in that chat.
@MainActor
@Observable
final class OutsideScopeRevision {
    var value: UInt64 = 0
}

@MainActor
@Observable
private final class OutsideGrantEntry {
    var status: OutsideFolderGrantCoordinator.Status = .idle
}

/// Coordinates per-`(scope, folder)` in-flight `GrantChatReadRoot` calls and
/// host refusal messages across both image and file-preview cards, deduplicating
/// exact paths and macOS `/tmp` ↔ `/private/tmp`, `/var` ↔ `/private/var` aliases.
@MainActor
final class OutsideFolderGrantCoordinator {
    static let shared = OutsideFolderGrantCoordinator()

    enum Status: Equatable, Sendable {
        case idle
        case granting
        case refused(String)
    }

    struct FolderKey: Hashable, Sendable {
        let scope: String
        let folder: String

        init(scope: String, folder: String) {
            self.scope = scope
            self.folder = ImageSource.canonicalFolderKey(folder)
        }
    }

    private var entries: [FolderKey: OutsideGrantEntry] = [:]
    private var tasks: [FolderKey: Task<Void, Never>] = [:]

    /// Observable grant status for `(scope, folder)`.
    func status(scope: String, folder: String) -> Status {
        entry(for: FolderKey(scope: scope, folder: folder)).status
    }

    /// Starts a `GrantChatReadRoot` request unless one is already in flight
    /// for the same `(scope, folder)`. Returns `false` if deduplicated.
    @discardableResult
    func requestGrant(
        scope: String,
        folder: String,
        grant: @escaping @MainActor (String) async throws -> [WorkspaceBrowserSession.FileRoot]
    ) -> Bool {
        let key = FolderKey(scope: scope, folder: folder)
        let box = entry(for: key)
        guard box.status != .granting else { return false }
        box.status = .granting
        tasks[key] = Task { @MainActor [weak self] in
            defer { self?.tasks[key] = nil }
            do {
                _ = try await grant(folder)
                box.status = .idle
            } catch is CancellationError {
                box.status = .idle
            } catch {
                box.status = .refused(Self.errorMessage(error))
            }
        }
        return true
    }

    /// Starts (or joins an in-flight) grant request and awaits its completion.
    func grantAndWait(
        scope: String,
        folder: String,
        grant: @escaping @MainActor (String) async throws -> [WorkspaceBrowserSession.FileRoot]
    ) async {
        let key = FolderKey(scope: scope, folder: folder)
        _ = requestGrant(scope: scope, folder: folder, grant: grant)
        if let task = tasks[key] {
            await task.value
        }
    }

    /// Whether a host refusal is a permanent policy rejection (hide the `Allow`
    /// button) rather than a transient reachability or missing-folder error.
    nonisolated static func isPermanentRefusal(_ message: String) -> Bool {
        message.hasPrefix("Cannot grant access") || message.contains("needs an update")
    }

    /// Concise user-facing error message for a failed `GrantChatReadRoot` call.
    nonisolated static func errorMessage(_ error: Error) -> String {
        if case RelayError.rpc(let message) = error {
            if message.localizedCaseInsensitiveContains("unknown method") {
                return "This device's engine needs an update for that."
            }
            return message
        }
        if case RelayError.notConnected = error {
            return "Could not reach the session's device."
        }
        if case RelayError.hostOffline = error {
            return "The device hosting this session is offline."
        }
        if case RelayError.timeout = error {
            return "Timed out waiting for the session's device."
        }
        return error.localizedDescription
    }

    /// Resets any tracked state for `scope`.
    func reset(scope: String) {
        for (key, task) in tasks where key.scope == scope {
            task.cancel()
            tasks[key] = nil
        }
        for (key, box) in entries where key.scope == scope {
            box.status = .idle
        }
    }

    private func entry(for key: FolderKey) -> OutsideGrantEntry {
        if let existing = entries[key] { return existing }
        let box = OutsideGrantEntry()
        entries[key] = box
        return box
    }
}

/// Quiet neutral pill button for granting a session-scoped read-only folder
/// (`Allow /tmp`, `Allow ~/Desktop`, `Allow …/shots`), showing a brief spinner
/// and disabled state (`Allowing…`) while `GrantChatReadRoot` is in flight.
struct OutsideAllowButton: View {
    let label: String
    let granting: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 6) {
                if granting {
                    ProgressView()
                        .controlSize(.mini)
                }
                Text(granting ? "Allowing…" : label)
                    .font(Theme.sans(12, weight: .medium, relativeTo: .caption))
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            .foregroundStyle(granting ? Theme.textMuted : Theme.text)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(
                Color(uiColor: granting ? .quaternarySystemFill : .tertiarySystemFill),
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .disabled(granting)
        .accessibilityLabel(granting ? "Allowing folder access" : label)
        .accessibilityIdentifier("outside-allow-button")
    }
}

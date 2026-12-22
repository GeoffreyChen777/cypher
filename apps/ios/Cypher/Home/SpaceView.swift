// Space detail — the phone's answer to the desktop's horizontal session tabs:
// the space's sessions as an inset-grouped list (the view menu's sort and
// time filter, recency by default), swipe-to-archive (= tab close), and a
// bottom-bar compose button for a new session.

import SwiftUI

struct SpaceView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.tabletShell) private var tabletShell
    @Environment(\.adaptiveShellTier) private var shellTier
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    let spaceId: String
    @Binding var path: [Route]
    @State private var actions = SessionActions()
    @StoredSessionListOptions private var listOptions

    private var usesTabletCanvasHeader: Bool {
        tabletShell != nil && shellTier.isTabletShell
    }

    /// Home's view, minus its device filter: a project lives on one device.
    private var options: SessionListOptions {
        var options = listOptions
        options.device = nil
        return options
    }

    private var space: Space? {
        model.spaces.first { $0.id == spaceId }
    }

    var body: some View {
        let ambientScroll = hostedInGlassPanel ? nil : tabletShell?.ambientScroll
        VStack(spacing: 0) {
            if usesTabletCanvasHeader, let tabletShell {
                TabletCanvasHeader(
                    shell: tabletShell,
                    showBack: path.count > 1,
                    onBack: path.count > 1 ? { if path.count > 1 { path.removeLast() } } : nil
                ) {
                    CanvasHeaderTitle(title: space?.displayName ?? "Project", subtitle: subtitle)
                } trailing: {
                    SessionListMenu()
                        .font(.system(size: 14.5, weight: .medium))
                        .foregroundStyle(Theme.textMuted)
                        .frame(width: 30, height: 30)
                        .buttonStyle(.plain)
                        .hoverEffect(.highlight)
                    CanvasHeaderIconButton(
                        symbol: "square.and.pencil",
                        label: "New session",
                        disabled: space == nil
                    ) {
                        path.append(.newSession(spaceId: spaceId))
                    }
                }
            }
            List {
                let chats = model.listedChats(in: spaceId, options: options)
                let statusSlot = ChatRow.needsStatusSlot(chats, in: model)
                // No header: the project title already names this list, and the
                // first card then sits directly on the title's edge.
                Section {
                    if chats.isEmpty {
                        if model.chats(in: spaceId).isEmpty {
                            emptyState
                        } else {
                            FilteredEmptyState()
                        }
                    }
                    ForEach(chats) { chat in
                        NavigationLink(value: Route.chat(chat.id)) {
                            ChatRow(chat: chat, showLocation: false, statusSlot: statusSlot)
                        }
                        .groupedRowStyle()
                        .sessionRowActions(chat)
                    }
                }
                ArchivedSection(scope: .project(spaceId))
            }
            .sessionActionPrompts(actions)
            .listStyle(.insetGrouped)
            .scrollContentBackground(.hidden)
            .background(Theme.surface.ignoresSafeArea())
            .onScrollGeometryChange(for: CGFloat.self) { geo in
                geo.contentOffset.y + geo.contentInsets.top
            } action: { [ambientScroll] _, new in
                ambientScroll?.update(scrollY: new)
            }
        }
        .navigationTitle(space?.displayName ?? "Project")
        .navigationSubtitle(subtitle)
        .navigationBarTitleDisplayMode(.large)
        .toolbar(usesTabletCanvasHeader ? .hidden : .automatic, for: .navigationBar)
        .toolbar {
            if !usesTabletCanvasHeader {
                ToolbarItem(placement: .topBarTrailing) {
                    SessionListMenu()
                }
                .duoAxisBehavior(.verticalPreferred)
                // Compose lives bottom-trailing, in thumb reach (Mail, Notes).
                ToolbarSpacer(.flexible, placement: .bottomBar)
                ToolbarItem(placement: .bottomBar) {
                    Button {
                        path.append(.newSession(spaceId: spaceId))
                    } label: {
                        Image(systemName: "square.and.pencil")
                    }
                    .accessibilityLabel("New session")
                    .disabled(space == nil)
                }
                .duoAxisBehavior(.verticalPreferred)
            }
        }
        .onAppear {
            if model.launchSheet == "newsession" {
                model.launchSheet = nil
                path.append(.newSession(spaceId: spaceId))
            }
        }
    }

    /// "MacBook Pro · ~/cypher": owning device, then the folder on it.
    private var subtitle: String {
        guard let space else { return "" }
        return "\(model.deviceName(space.deviceId)) · \(Self.abbreviatingHome(space.path))"
    }

    /// The path lives on the remote device, so NSString's tilde abbreviation
    /// (this phone's home) doesn't apply; fold the usual home roots instead.
    static func abbreviatingHome(_ path: String) -> String {
        let parts = path.split(separator: "/", omittingEmptySubsequences: false)
        if parts.count >= 3, parts[0].isEmpty, parts[1] == "Users" || parts[1] == "home" {
            return (["~"] + parts.dropFirst(3)).joined(separator: "/")
        }
        return path
    }

    private var emptyState: some View {
        ContentUnavailableView {
            Label("No Sessions", systemImage: "bubble.left.and.bubble.right")
        } description: {
            Text(
                "Start a session to run Pi on \(space.map { model.deviceName($0.deviceId) } ?? "this project's device")."
            )
        } actions: {
            Button("New Session") {
                path.append(.newSession(spaceId: spaceId))
            }
            .buttonStyle(.glass)
            .disabled(space == nil)
        }
        .listRowBackground(Color.clear)
    }
}

// MARK: - New space: remote folder browser

/// The desktop add-space palette translated to a sheet: device tabs, mono
/// breadcrumb with an up button, the device's folders (git repos badged),
/// "Use this folder" pinned at the bottom. Listing comes from the device over
/// the relay (ListFolders); dotfiles are pre-filtered and long listings are
/// truncated at 500 by the engine.
struct NewSpaceSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    let onCreated: (String) -> Void

    @State private var deviceId: String?
    @State private var listing: FolderListing?
    @State private var loading = false
    @State private var error: String?
    @State private var creating = false
    @State private var loadGeneration = UUID()
    @State private var listingDeviceId: String?

    private var devices: [DeviceRow] {
        // Engines own folders; this phone can't. Offer every other device.
        (model.data?.devices ?? [])
            .filter { $0.platform != "ios" }
    }

    private var selectedDeviceId: String? {
        deviceId ?? devices.first?.id
    }

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 0) {
                if devices.isEmpty {
                    emptyDevices
                } else {
                    deviceTabs
                        .padding(.horizontal, 20)
                        .padding(.top, 6)
                        .padding(.bottom, 14)
                    breadcrumbBar
                        .padding(.horizontal, 20)
                        .padding(.bottom, 10)
                    folderList
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            .background(SheetStyle.panel)
            .navigationTitle("New project")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button {
                        dismiss()
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 13, weight: .semibold))
                    }
                    .accessibilityLabel("Close")
                }
            }
            .safeAreaInset(edge: .bottom) {
                if !devices.isEmpty {
                    useFolderButton
                        .padding(.horizontal, 20)
                        .padding(.top, 8)
                        .padding(.bottom, 6)
                        .background(SheetStyle.panel.opacity(0.94))
                }
            }
        }
        .presentationDetents([.large])
        .presentationDragIndicator(.visible)
        .presentationCornerRadius(32)
        .interactiveDismissDisabled(creating)
        .task(id: selectedDeviceId) {
            await load(path: nil)
        }
    }

    // MARK: Pieces

    private var deviceTabs: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(devices) { device in
                    let selected = device.id == selectedDeviceId
                    Button {
                        guard deviceId != device.id else { return }
                        UISelectionFeedbackGenerator().selectionChanged()
                        deviceId = device.id
                        loadGeneration = UUID()
                        listing = nil
                        listingDeviceId = nil
                        currentIsRepo = false
                    } label: {
                        HStack(spacing: 7) {
                            Circle()
                                .fill(
                                    model.deviceOnline(device.id)
                                        ? Theme.statusCompleted.opacity(0.9) : whiteAlpha(0.18)
                                )
                                .frame(width: 6, height: 6)
                            Text(device.name)
                                .font(Theme.sans(13, weight: .medium))
                                .foregroundStyle(selected ? Theme.text : Theme.textMuted)
                        }
                        .padding(.horizontal, 14)
                        .frame(height: 36)
                        .background(selected ? whiteAlpha(0.15) : whiteAlpha(0.05), in: Capsule())
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .disabled(creating)
    }

    private var breadcrumbBar: some View {
        HStack(spacing: 10) {
            Button {
                if let parent = listing?.parent {
                    let target = listingDeviceId
                    currentIsRepo = false
                    Task { await load(path: parent, deviceId: target) }
                }
            } label: {
                Image(systemName: "chevron.left")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(listing?.parent == nil ? Theme.textFaint.opacity(0.4) : Theme.text)
                    .frame(width: 32, height: 32)
                    .background(whiteAlpha(0.06), in: Circle())
            }
            .buttonStyle(.plain)
            .disabled(listing?.parent == nil || loading || creating)

            Text(listing?.path ?? " ")
                .font(Theme.mono(12))
                .foregroundStyle(Theme.textMuted)
                .lineLimit(1)
                .truncationMode(.head)
                .frame(maxWidth: .infinity, alignment: .leading)

            if loading {
                ProgressView()
                    .controlSize(.mini)
                    .tint(Theme.textMuted)
            }
        }
    }

    private var folderList: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 8) {
                if let error {
                    Text(error)
                        .font(Theme.sans(13))
                        .foregroundStyle(Theme.danger)
                        .padding(.horizontal, 4)
                    Button("Retry") { Task { await load(path: nil) } }
                        .disabled(loading || creating)
                }
                let folders = (listing?.entries ?? []).filter(\.isDir)
                if folders.isEmpty, !loading, error == nil, listing != nil {
                    Text("No folders here")
                        .font(Theme.sans(13))
                        .foregroundStyle(Theme.textFaint)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 28)
                }
                if !folders.isEmpty {
                    SheetCard {
                        ForEach(Array(folders.enumerated()), id: \.element.name) { ix, entry in
                            folderRow(entry)
                            if ix < folders.count - 1 {
                                SheetSeparator()
                            }
                        }
                    }
                }
                if listing?.truncated == true {
                    Text("Listing truncated — this folder has more entries.")
                        .font(Theme.sans(12))
                        .foregroundStyle(Theme.textFaint)
                        .padding(.horizontal, 4)
                }
            }
            .padding(.horizontal, 20)
            .padding(.bottom, 12)
        }
        .opacity(loading && listing == nil ? 0.4 : 1)
    }

    private func folderRow(_ entry: FolderEntry) -> some View {
        Button {
            guard let base = listing?.path else { return }
            let target = listingDeviceId
            let child = base.hasSuffix("/") ? base + entry.name : "\(base)/\(entry.name)"
            currentIsRepo = entry.isRepo
            Task { await load(path: child, deviceId: target) }
        } label: {
            HStack(spacing: 12) {
                LineIconView(
                    entry.isRepo ? .folderWithFiles : .folder, size: 16,
                    color: entry.isRepo ? Theme.accent.opacity(0.85) : Theme.textMuted
                )
                .frame(width: 22)
                Text(entry.name)
                    .font(Theme.sans(15))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Spacer(minLength: 8)
                if entry.isRepo {
                    Text("git")
                        .font(Theme.mono(10))
                        .foregroundStyle(Theme.accent.opacity(0.85))
                        .padding(.horizontal, 7)
                        .padding(.vertical, 3)
                        .background(Theme.accent.opacity(0.12), in: Capsule())
                }
                Image(systemName: "chevron.right")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.textFaint)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            .contentShape(Rectangle())
        }
        .buttonStyle(SheetRowButtonStyle())
        .disabled(loading || creating)
    }

    private var useFolderButton: some View {
        let name = (listing?.path as NSString?)?.lastPathComponent ?? ""
        return SheetPrimaryButton(
            title: creating ? "Creating…" : (name.isEmpty ? "Use this folder" : "Use “\(name)”"),
            enabled: listing != nil && listingDeviceId == selectedDeviceId && !creating && !loading
        ) {
            create()
        }
    }

    private var emptyDevices: some View {
        VStack(spacing: 12) {
            Image(systemName: "desktopcomputer")
                .font(.system(size: 30, weight: .light))
                .foregroundStyle(Theme.textFaint)
            Text("No devices yet")
                .font(Theme.sans(15, weight: .medium))
                .foregroundStyle(Theme.text)
            Text("Run Cypher on a computer first — its folders will show up here.")
                .font(Theme.sans(13))
                .foregroundStyle(Theme.textMuted)
                .multilineTextAlignment(.center)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding(32)
    }

    // MARK: Data

    private func load(path: String?, deviceId: String? = nil) async {
        guard let selectedDeviceId = deviceId ?? selectedDeviceId,
            selectedDeviceId == self.selectedDeviceId
        else { return }
        let ticket = UUID()
        loadGeneration = ticket
        loading = true
        error = nil
        let result = await model.listFolders(deviceId: selectedDeviceId, path: path)
        guard loadGeneration == ticket, self.selectedDeviceId == selectedDeviceId, !Task.isCancelled else { return }
        loading = false
        if let result {
            withAnimation(Motion.fadeQuick) {
                listing = result
                listingDeviceId = selectedDeviceId
            }
        } else {
            listing = nil
            listingDeviceId = nil
            error = "Couldn't reach \(model.deviceName(selectedDeviceId)). Make sure it's online."
        }
    }

    private func create() {
        guard !creating, !loading, let selectedDeviceId, listingDeviceId == selectedDeviceId,
            let listing
        else { return }
        creating = true
        // Initial git flag = the isRepo the engine stamped when we descended
        // into this folder; the owning device's SpacesSync re-verifies anyway.
        Task {
            let id = await model.createSpace(
                deviceId: selectedDeviceId,
                path: listing.path, gitDetected: currentIsRepo)
            creating = false
            if let id {
                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                dismiss()
                onCreated(id)
            } else {
                error = "Couldn't create the project on \(model.deviceName(selectedDeviceId)). Please retry."
            }
        }
    }

    /// isRepo of the folder we're currently inside (set on descend; cleared
    /// when navigating up or switching device — unknowable there).
    @State private var currentIsRepo = false
}

// The live-chat composer: input, photo attachments, model and trait chips,
// slash and @ menus, and the desktop's Send→Steer→Stop semantics (live run +
// text = steer, live run + empty = stop) inside the glass ComposerShell.

import PhotosUI
import SwiftUI

/// The live-chat composer: input, the photo attach button, the model + trait
/// picker chips (harness stays locked mid-chat; picks merge into the chat's
/// config row for the next dispatch), and the morphing action button.
struct ComposerView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.commentDrafts) private var commentDrafts
    @Environment(\.tabletShell) private var tabletShell
    @Environment(\.adaptiveShellTier) private var shellTier
    let store: SessionStore
    let chat: Chat
    let runLive: Bool
    let catalog: RemotePiCatalog
    var connectionRetry = 0
    /// A side chat: it runs the parent's model — no model/effort chips, no
    /// context arc (there's no session row to read or config to write).
    var sideChat = false
    /// The `/` menu's height cap: what's free above the composer.
    var slashMenuMaxHeight = SlashMenuView.defaultMaxHeight
    /// Called right after a send, steer, or `/compact` is successfully queued
    /// so the hosting transcript re-pins and scrolls back to the bottom.
    var onSent: (() -> Void)? = nil

    @State private var draftState = ComposerDraft()
    /// Bumped when a draft is handed back to keep writing (ComposerShell
    /// takes focus).
    @State private var focusRequests = 0
    private var text: String { draftState.text }
    @State private var attachments: [StagedAttachment] = []
    @State private var pickerItems: [PhotosPickerItem] = []
    @State private var showPicker = false
    @State private var uploading = false
    @State private var openingNewTopic = false
    @State private var confirmNewTopic = false
    @State private var uploadError: String?
    @State private var showModelPicker = false
    /// The host's Settings → Permissions, from the Antigravity line.
    @State private var showPermissions = false
    @State private var catalogRevision = 0
    @State private var modes = SlashModesCatalog()
    @State private var mentionEditor = MentionEditor()
    @State private var mentionSearch = MentionSearch()
    /// When the typing lease was last renewed (`NoteComposing`, every 3 s
    /// while the draft is non-empty; docs/design/commands.md §3.5).
    @State private var composingNotedAt: Date?
    /// Suppresses `NoteComposing` on programmatic draft swaps when switching topics.
    @State private var suppressComposingForDraft: String?
    /// Tracks the outgoing chat's workspace id across `onChange(of: chat.id)`.
    @State private var trackedBotId: String?

    private var harness: String { chat.config?.harness ?? "" }
    private var commands: RemoteCommandCatalog { model.commandCatalog(for: chat.deviceId, harness: harness) }

    /// A pick that moves the chat between Antigravity and another runtime,
    /// waiting for its send (HarnessCatalog.crossesRuntime); the chips show
    /// it, the row keeps the runtime the chat runs on.
    private var pendingPick: ChatConfig? { model.pendingRuntimePick(for: chat) }

    /// The config the chips show and the next send carries.
    private var shownConfig: ChatConfig? { pendingPick ?? chat.config }

    /// The host's whole Pi catalog, on a native Claude chat too: its
    /// Claude-subscription rows name its model (HarnessCatalog.chatModels),
    /// and any other row moves it to Pi when picked (`configPick`).
    private var models: [ModelInfo] {
        HarnessCatalog.chatModels(catalog.models(for: chat.deviceId), harness: harness)
    }

    private var currentModel: ModelInfo? {
        let id = HarnessCatalog.catalogModelId(shownConfig?.model, harness: shownConfig?.harness ?? harness)
        return models.first { $0.id == id }
    }

    /// Whose model list this composer loads: Pi's, which also names a
    /// native Claude chat's models.
    private var showsCatalog: Bool { chat.isControllable }

    /// A chat this release's runtimes drive (`Chat.isControllable`: Pi or a
    /// native Claude chat), on a reachable host.
    private var canControl: Bool {
        chat.isControllable && (model.demo != nil || (model.connected && model.deviceOnline(chat.deviceId)))
    }

    /// Slash commands skip the model gate, as on the desktop: `/compact`
    /// must work on a chat whose model the host no longer offers.
    private var canSend: Bool {
        Self.sendAllowed(
            canControl: canControl, runLive: runLive, hasModel: currentModel != nil,
            isSlashDraft: isSlashDraft, runtimeBlocked: antigravityControlNote != nil)
    }

    /// The send gate: the chat is controllable, its runtime can start (an
    /// Antigravity chat whose host has permission control off can't, and
    /// its control line says so with Open Permissions — audit A5, the
    /// desktop's `send_blocked`), and there is a model or a command.
    nonisolated static func sendAllowed(
        canControl: Bool, runLive: Bool, hasModel: Bool, isSlashDraft: Bool, runtimeBlocked: Bool
    ) -> Bool {
        canControl && !runtimeBlocked && (runLive || hasModel || isSlashDraft)
    }

    private var isSlashDraft: Bool {
        SlashCommandText.isCommand(text, known: knownCommands)
    }

    /// The host's command names once its list has loaded, for telling a
    /// command from a message that merely starts with `/` (a path).
    private var knownCommands: Set<String>? {
        guard commands.deviceId == chat.deviceId, commands.harness == harness, !commands.loading,
            commands.error == nil
        else { return nil }
        return SlashCommandText.names(commands.commands)
    }

    private var sessionRow: SessionRow? { model.sessionRow(chatId: chat.id) }

    private var compactAvailability: CompactAvailability {
        if !chat.isCompactable { return .unsupported }
        guard canControl else { return .offline }
        // A run, not what waits on the owner: a blocked goal on an idle
        // chat can be compacted (docs/design/commands.md §18.1).
        if runLive || uploading || sessionRunLive(sessionRow, now: nowMs()) { return .busy }
        return .ready
    }

    /// Compact is its own Run (`/compact`, never a steer); the draft,
    /// attachments and pending comments stay where they are.
    private func compact() {
        guard compactAvailability == .ready else { return }
        let queued = store.sendRun(prompt: "/compact", chat: chat)
        uploadError = queued ? nil : "Couldn't queue Compact. Please retry."
        if queued { onSent?() }
    }

    private func loadCommands(force: Bool = false, refresh: Bool = false) async {
        let (model, chatId) = (model, chat.id)
        await commands.load(deviceId: chat.deviceId, harness: harness, force: force, refresh: refresh) {
            deviceId, harness in
            try await model.listCommands(deviceId: deviceId, harness: harness, chatId: chatId)
        }
    }

    /// The `/` menu's list for the draft, nil while it's closed.
    private var slashLevel: SlashLevel? {
        canControl
            ? SlashMenu.level(
                in: text,
                commands: SlashMenu.withComposerCommands(
                    commands.commands, permissions: offersPermissions, fastMode: offersFastMode))
            : nil
    }

    /// composer/slash.rs `offers_permissions`: a Pi or native Claude chat's
    /// own composer (the policy is shared, so both have levels). A side chat
    /// runs at its parent's level.
    private var offersPermissions: Bool {
        !sideChat && (harness == "pi" || chat.isClaudeNative || chat.isAntigravity)
    }

    /// composer/slash.rs `offers_native_fast_mode`: a native Claude chat's own
    /// composer lists its own `/fast`, which switches the chat's Fast mode on
    /// its host.
    private var offersFastMode: Bool { !sideChat && chat.isClaudeNative }

    /// Switch the native chat's Fast mode to the opposite of the host's
    /// reading (on while it hasn't answered), shown at once.
    private func toggleFastMode() {
        let enabled = !(modes.chatId == chat.id ? modes.modes?.fast ?? false : false)
        modes.noteFast(enabled, chatId: chat.id)
        let deviceId = chat.deviceId
        let chatId = chat.id
        Task {
            do {
                try await model.setChatFastMode(deviceId: deviceId, chatId: chatId, enabled: enabled)
            } catch {
                uploadError = "Couldn't switch Fast mode. Please retry."
            }
        }
    }

    /// The owner is typing: the chat's goal holds its next message
    /// (desktop composer/goal.rs `note_composing`).
    private func noteComposing(_ draft: String) {
        guard !sideChat, canControl, !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        if let at = composingNotedAt, Date().timeIntervalSince(at) < 3 { return }
        composingNotedAt = Date()
        let deviceId = chat.deviceId
        let chatId = chat.id
        Task { try? await model.noteComposing(deviceId: deviceId, chatId: chatId) }
    }

    /// The goal strip's buttons (docs/design/commands.md §3.8): Edit types
    /// `/goal edit <objective>`; the others go to the chat's host.
    private func goalAction(_ action: GoalAction) {
        if action == .edit {
            draftState.replace(with: "/goal edit \(store.goal?.objective ?? "")")
            return
        }
        guard canControl else { return }
        let deviceId = chat.deviceId
        let chatId = chat.id
        Task {
            do {
                _ = try await model.setChatGoal(deviceId: deviceId, chatId: chatId, action: action.rawValue)
            } catch {
                uploadError = "Couldn't change the goal. Please retry."
            }
        }
    }

    /// The chat's permission level (its config's sandbox).
    private var permissionLevel: PermissionLevel { PermissionLevel.of(sandbox: chat.config?.sandbox) }

    /// Set the chat's level: its config row, which the host reads on every
    /// run (pickers/selections.rs `pick_permission`).
    private func setPermission(_ level: PermissionLevel) {
        guard canControl, offersPermissions else { return }
        var config =
            chat.config
            ?? ChatConfig(harness: harness, model: nil, reasoning: nil, sandbox: "workspace-write")
        config.sandbox = level.sandbox
        model.setChatConfig(chatId: chat.id, config: config)
        UISelectionFeedbackGenerator().selectionChanged()
    }

    /// The `@query` under the caret, while the `/` menu isn't up. A side
    /// chat has no checkout row of its own to search, so it offers none.
    private var mentionToken: MentionToken? {
        guard canControl, !sideChat, slashLevel == nil else { return nil }
        return mentionEditor.token
    }

    private var mentionScope: MentionScope {
        MentionScope(
            currentChat: chat.id, project: chat.spaceId, device: chat.deviceId,
            files: MentionScope.Files(deviceId: chat.deviceId, chatId: chat.id))
    }

    /// A picked session: up to three distinct ones per message.
    private func pickSession(_ session: MentionSession) {
        if Mentions.sessionCapReached(existing: Mentions.sessionRefIds(in: text), candidate: session.chatId) {
            uploadError = "Up to 3 session references per message — remove one first."
            return
        }
        uploadError = nil
        mentionEditor.accept(link: Mentions.sessionLink(title: session.title, chatId: session.chatId))
    }

    /// What the menu's badges can say about this chat. A side chat has no Pi
    /// switches, session row or subagents of its own (composer.rs: the main
    /// transport only).
    private var slashFacts: SlashFacts {
        guard !sideChat else { return SlashFacts() }
        return SlashFacts(
            modes: modes.chatId == chat.id ? modes.modes : nil,
            permission: offersPermissions ? permissionLevel.sandbox : nil,
            context: sessionRow?.contextUsage,
            runningSubagents: sessionRow?.subagents.filter { $0.status == .running }.count ?? 0)
    }

    /// Why this chat's next send can't start on Antigravity (the host's
    /// permission control is off): said here, before the send, on an agy
    /// chat or a pick onto agy. Never on a side chat (it runs on its
    /// parent's runtime).
    private var antigravityControlNote: String? {
        guard !sideChat, canControl, shownConfig?.harness == HarnessCatalog.antigravity else { return nil }
        return HarnessCatalog.antigravityControlNote(model.antigravityControl[chat.deviceId])
    }

    private var currentReasoning: String? {
        HarnessCatalog.chipReasoning(for: currentModel, chosen: shownConfig?.reasoning)
    }

    private var currentModelOptions: [String: JSONValue] {
        shownConfig?.modelOptions ?? [:]
    }

    private var usesPopoverPresentation: Bool {
        tabletShell != nil && shellTier.isTabletShell
    }

    var body: some View {
        VStack(spacing: 6) {
            if !chat.isControllable {
                Text("Read-only session · retired agent")
                    .font(Theme.sans(12))
                    .foregroundStyle(Theme.textMuted)
                    .padding(.horizontal, 20)
                    .padding(.vertical, 8)
            }
            if let uploadError {
                Text(uploadError)
                    .font(Theme.sans(12))
                    .foregroundStyle(Theme.danger)
                    .lineLimit(2)
                    .padding(.horizontal, 24)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            if let antigravityControlNote {
                AntigravityControlLine(note: antigravityControlNote) { showPermissions = true }
                    .padding(.horizontal, 24)
            }
            if let commentDrafts {
                PendingCommentsBar(drafts: commentDrafts)
            }
            if !sideChat, let goal = store.goal {
                GoalStripView(strip: goal, onAction: goalAction)
            }
            if let slashLevel {
                SlashMenuView(
                    catalog: commands, level: slashLevel, facts: slashFacts,
                    onPickCommand: { command in
                        // A greyed row explains itself and types nothing
                        // (docs/design/commands.md §2.1, class 3).
                        if !SlashMenu.enabled(command) {
                            uploadError = SlashMenu.detail(command).map { "/\(command.name): \($0)" }
                        } else if offersFastMode, !SlashMenu.isTable(commands.commands),
                            command.name == SlashMenu.fast
                        {
                            toggleFastMode()
                            draftState.replace(with: "")
                        } else {
                            draftState.replace(with: SlashMenu.accept(command))
                        }
                    },
                    onPickChoice: { choice in
                        // A `/permissions` choice sets the level here and
                        // types nothing: the whole `/permissions …` goes.
                        if case .choices(SlashMenu.permissions, _) = slashLevel,
                            let level = PermissionLevel.named(choice.value)
                        {
                            setPermission(level)
                            draftState.replace(with: "")
                        } else {
                            draftState.replace(with: SlashMenu.accept(choice, in: text))
                        }
                    },
                    onRetry: { Task { await loadCommands(force: true) } },
                    offersPermissions: offersPermissions,
                    offersFastMode: offersFastMode,
                    spaceId: chat.spaceId,
                    maxHeight: slashMenuMaxHeight
                )
                .padding(.horizontal, 16)
                .transition(.opacity.combined(with: .move(edge: .bottom)))
            } else if let mentionToken {
                MentionMenuView(
                    search: mentionSearch, query: mentionToken.query,
                    subtitle: model.mentionSubtitle,
                    onPickSession: pickSession,
                    onPickFile: { mentionEditor.accept(link: Mentions.fileLink(path: $0.path, isDir: $0.isDir)) },
                    maxHeight: slashMenuMaxHeight
                )
                .padding(.horizontal, 16)
                .transition(.opacity.combined(with: .move(edge: .bottom)))
            }
            ComposerShell(
                draft: draftState.binding,
                editorRevision: draftState.revision,
                caretRequest: draftState.caretRequest,
                sendEnabled: canSend,
                showStop: runLive && canControl,
                busy: uploading,
                hasComments: !(commentDrafts?.comments.isEmpty ?? true),
                keepExpanded: showModelPicker || confirmNewTopic,
                onSend: send,
                onStop: {
                    guard canControl else { return }
                    if !store.sendInterrupt() { uploadError = "Couldn't queue Stop. Please retry." }
                },
                onNewTopic: (!sideChat && chat.isWorkspaceChat && runLive && canControl)
                    ? {
                        guard !openingNewTopic, !uploading, canControl else { return }
                        confirmNewTopic = true
                    }
                    : nil,
                openingNewTopic: openingNewTopic,
                attachments: attachments,
                onAttach: { showPicker = true },
                onRemoveAttachment: { id in attachments.removeAll { $0.id == id } },
                autoFocus: model.launchFocusComposer,
                focusRequests: focusRequests,
                contextGauge: sideChat
                    ? nil
                    : sessionRow?.contextUsage.map {
                        ContextGauge(usage: $0, availability: compactAvailability, onCompact: compact)
                    },
                mentions: sideChat ? nil : mentionEditor
            ) {
                if !sideChat {
                    ModelChip(
                        model: currentModel,
                        fallbackLabel: shownConfig?.model ?? "Select model",
                        reasoning: currentReasoning,
                        modelOptions: currentModelOptions
                    ) {
                        if usesPopoverPresentation {
                            UIApplication.shared.sendAction(
                                #selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
                        }
                        showModelPicker = true
                    }
                    .disabled(!canControl)
                    .modelPickerPresentation(
                        isPresented: $showModelPicker,
                        usePopover: usesPopoverPresentation
                    ) { style in
                        // One write per pick, model, level and options together:
                        // multiple writes from this render's `chat` would let the
                        // later one undo the earlier.
                        ModelPickerSheet(
                            models: models,
                            modelId: currentModel?.id ?? "",
                            reasoning: currentReasoning,
                            modelOptions: currentModelOptions,
                            loading: catalog.loading,
                            presentationStyle: style,
                            onRefresh: { catalogRevision += 1 },
                            antigravityNote: model.antigravityNotes[chat.deviceId],
                            // Said once: a chat already on agy says it above its composer.
                            antigravityControlNote: antigravityControlNote == nil
                                ? HarnessCatalog.antigravityControlNote(model.antigravityControl[chat.deviceId])
                                : nil,
                            permissionsDeviceId: chat.deviceId,
                            onSelect: { writeConfig(model: $0, reasoning: $1, modelOptions: $2) }
                        )
                    }
                    // Only Full access shows: an amber shield that opens the
                    // levels (pickers/render.rs).
                    if offersPermissions, permissionLevel.sandbox == PermissionLevel.fullAccess {
                        PermissionLevelChip(level: permissionLevel, onPick: setPermission)
                            .disabled(!canControl)
                    }
                }
            }
        }
        .photosPicker(
            isPresented: $showPicker, selection: $pickerItems,
            maxSelectionCount: 8, matching: .images
        )
        .onChange(of: text) { _, draft in
            if suppressComposingForDraft == draft {
                suppressComposingForDraft = nil
            } else {
                noteComposing(draft)
            }
            // Preserve per-topic draft across open topic switches and rollover.
            if !sideChat, chat.isWorkspaceChat, let botId = chat.bot?.botId {
                model.topicDrafts[chat.id] = draft.isEmpty ? nil : draft
                TopicDraftCarry.shared.note(botId: botId, chatId: chat.id, text: draft)
            }
        }
        .onChange(of: chat.id) { oldId, newId in
            handleChatSwitch(from: oldId, to: newId)
        }
        .onChange(of: pickerItems) { _, items in
            guard !items.isEmpty else { return }
            stage(items)
        }
        .sheet(isPresented: $showPermissions, onDismiss: { catalogRevision += 1 }) {
            PermissionSettingsView(deviceId: chat.deviceId)
        }
        .confirmationDialog(
            "Start a new topic?",
            isPresented: $confirmNewTopic,
            titleVisibility: .visible
        ) {
            let hasDraft = !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            Button(hasDraft ? "Send in New Topic" : "New Topic") {
                openNewTopicFromBusyComposer()
            }
        } message: {
            let hasDraft = !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            Text(
                hasDraft
                    ? "Your draft will be sent in a new parallel topic while this one keeps running."
                    : "Open a new parallel topic in this workspace."
            )
        }
        .task(id: "\(chat.deviceId)/\(harness)/\(canControl)/\(scenePhase)") {
            guard showsCatalog else { return }
            // Prefetch once per host & harness; topic switches on the same host
            // reuse the shared catalogs without refetching or flashing status.
            async let commandList: Void = canControl ? loadCommands() : ()
            await catalog.load(deviceId: chat.deviceId, fetch: model.listChatModels)
            await commandList
        }
        .task(id: "\(catalogRevision)/\(connectionRetry)") {
            guard showsCatalog, catalogRevision > 0 || connectionRetry > 0 else { return }
            async let commandList: Void = canControl ? loadCommands(refresh: true) : ()
            await catalog.load(deviceId: chat.deviceId, refresh: true, fetch: model.listChatModels)
            await commandList
        }
        .task(id: "\(chat.id)/\(slashLevel != nil)") {
            // Each opening asks the host afresh: a `/fast` sent since flips
            // the badge. A native Claude chat's host answers with its Fast
            // mode; a host that can't leaves the badges off.
            guard slashLevel != nil else { return }
            // The list too, kept on screen meanwhile: custom commands made on
            // another device show up (docs/design/commands.md §5).
            async let refreshed: Void = canControl ? loadCommands(refresh: true) : ()
            if !sideChat {
                let deviceId = chat.deviceId
                await modes.load(chatId: chat.id) { try await model.piSessionModes(deviceId: deviceId, chatId: $0) }
            }
            await refreshed
        }
        .task(id: mentionToken.map { "\(chat.id)/\($0.query)" }) {
            guard let mentionToken else { return }
            let scope = mentionScope
            await mentionSearch.run(
                query: mentionToken.query, scope: scope, chats: model.allChats,
                fetch: model.searchFiles)
        }
        .motionAnimation(Motion.fadeQuick, value: slashLevel != nil)
        .motionAnimation(Motion.fadeQuick, value: mentionToken != nil)
        .onChange(of: showModelPicker) { _, showing in
            if showing { catalogRevision += 1 }
        }
        .onAppear {
            trackedBotId = chat.bot?.botId
            // A fork before a prompt hands that prompt back for editing.
            if draftState.text.isEmpty, let seeded = model.takePendingDraft(chatId: chat.id) {
                suppressComposingForDraft = seeded
                draftState.replace(with: seeded)
            } else if draftState.text.isEmpty, !sideChat, chat.isWorkspaceChat,
                let saved = model.topicDrafts[chat.id], !saved.isEmpty
            {
                suppressComposingForDraft = saved
                draftState.replace(with: saved)
            }
            restoreReturnedDraft()
            if model.launchSheet == "config" {
                model.launchSheet = nil
                showModelPicker = true
            }
        }
        .onChange(of: model.sessionRow(chatId: chat.id)?.notice?.at) {
            restoreReturnedDraft()
        }
        .onChange(of: model.draftOffers) {
            // A restart hands its prompt back while this composer is open;
            // a draft in progress is never clobbered.
            guard let seeded = model.takePendingDraft(chatId: chat.id) else { return }
            if draftState.text.isEmpty {
                draftState.replace(with: seeded)
            }
            // Either way the reply is the next thing to write.
            focusRequests += 1
        }
    }

    /// Preserves the outgoing topic's draft and restores the incoming topic's
    /// draft/state in place when `SessionView` stays mounted across topic switches.
    private func handleChatSwitch(from oldId: String, to newId: String) {
        let outgoing = draftState.text
        if !sideChat, let oldBotId = trackedBotId ?? chat.bot?.botId {
            model.topicDrafts[oldId] = outgoing.isEmpty ? nil : outgoing
            TopicDraftCarry.shared.note(botId: oldBotId, chatId: oldId, text: outgoing)
        }
        trackedBotId = chat.bot?.botId
        attachments = []
        pickerItems = []
        uploadError = nil
        openingNewTopic = false
        confirmNewTopic = false
        composingNotedAt = nil
        showModelPicker = false
        showPermissions = false
        mentionEditor.publish(nil)

        var incoming: String
        if let seeded = model.takePendingDraft(chatId: newId) {
            incoming = seeded
        } else if !sideChat, chat.isWorkspaceChat, let saved = model.topicDrafts[newId] {
            incoming = saved
        } else {
            incoming = ""
        }
        if let returned = model.takeReturnedDraft(chatId: newId) {
            incoming = ReturnedSteers.restore(existing: incoming, draft: returned)
        }
        if incoming != draftState.text {
            suppressComposingForDraft = incoming
            draftState.replace(with: incoming)
        }
    }

    /// A refused run's steers come back (ReturnedSteers.swift): into this
    /// composer once, after anything typed.
    private func restoreReturnedDraft() {
        guard let returned = model.takeReturnedDraft(chatId: chat.id) else { return }
        let next = ReturnedSteers.restore(existing: draftState.text, draft: returned)
        if next != draftState.text {
            suppressComposingForDraft = next
            draftState.replace(with: next)
        }
    }

    /// Merge a model/effort/options change into the chat's config row (LWW; the
    /// host picks it up on the next run dispatch). Preserves `switchRuntime`
    /// and prunes inapplicable options when switching models.
    private func writeConfig(
        model newModel: String?, reasoning newReasoning: String?, modelOptions newModelOptions: [String: JSONValue]
    ) {
        guard canControl, let selected = models.first(where: { $0.id == newModel }) else { return }
        var config =
            shownConfig
            ?? ChatConfig(
                harness: harness, model: nil,
                reasoning: nil, sandbox: "workspace-write")
        let previousModelId = currentModel?.id
        if let newModel {
            // A native chat's pick of a Pi model moves it to Pi (its next
            // send hands it off; docs/design/runtimes.md §8).
            let pick = HarnessCatalog.configPick(newModel, harness: harness)
            config.harness = pick.harness
            config.model = pick.model
        } else {
            config.model = nil
        }
        config.reasoning = newReasoning.flatMap { selected.reasoningLevels.contains($0) ? $0 : nil }
        let mergedOptions =
            previousModelId == selected.id
            ? newModelOptions
            : HarnessCatalog.prunedModelOptions(newModelOptions, for: selected)
        // Onto or off Antigravity: held for the send, which hands the chat
        // off (docs/design/antigravity.md §Q1); the row stays as it is.
        if HarnessCatalog.crossesRuntime(from: chat.config?.harness, to: config.harness) {
            var pendingOptions = mergedOptions
            pendingOptions.removeValue(forKey: HarnessCatalog.switchRuntimeOption)
            config.modelOptions = pendingOptions
            model.pendingRuntimePicks[chat.id] = config
            return
        }
        config.modelOptions = mergedOptions
        model.pendingRuntimePicks.removeValue(forKey: chat.id)
        model.setChatConfig(chatId: chat.id, config: config)
    }

    /// Load picked photos into staged attachments (HEIC transcodes to JPEG;
    /// unsupported/oversized picks surface as an error line).
    private func stage(_ items: [PhotosPickerItem]) {
        Task { @MainActor in
            var failed = 0
            for item in items {
                guard let data = try? await item.loadTransferable(type: Data.self),
                    let staged = StagedAttachment.stage(data: data)
                else {
                    failed += 1
                    continue
                }
                attachments.append(staged)
            }
            pickerItems = []
            if failed > 0 {
                uploadError =
                    failed == 1
                    ? "One image couldn't be attached (unsupported or over 24 MB)."
                    : "\(failed) images couldn't be attached (unsupported or over 24 MB)."
            } else {
                uploadError = nil
            }
        }
    }

    private func send() {
        guard canSend, !uploading else { return }
        let prompt = text.trimmingCharacters(in: .whitespacesAndNewlines)
        // `/permissions <level>` is the composer's own: it sets the chat's
        // level and never reaches the agent.
        if offersPermissions, let typed = SlashMenu.typedPermission(prompt) {
            if let level = typed {
                setPermission(level)
                uploadError = nil
                clearDraft()
            } else {
                uploadError = "Pick a level: /permissions ask, project or full"
            }
            return
        }
        let staged = attachments
        let batch = commentDrafts?.snapshot()
        let hasComments = !(batch?.comments.isEmpty ?? true)
        guard
            CommentPrompt.hasSendContent(
                text: prompt, attachmentCount: staged.count,
                commentCount: batch?.comments.count ?? 0)
        else { return }
        guard !CommentPrompt.blocksSlash(prompt, hasComments: hasComments, known: knownCommands) else {
            uploadError = "Comments accompany a normal message, not a slash command. Send or remove the comments first."
            return
        }
        // Referenced sessions are checked before anything uploads; the
        // draft, attachments and comments stay put on any failure.
        let refIds = Mentions.sessionRefIds(in: prompt)
        if !refIds.isEmpty {
            if SlashCommandText.isCommand(prompt, known: knownCommands) {
                uploadError = "Session references accompany a normal message, not a slash command."
                return
            }
            if let error = SessionReferences.validationError(
                refs: refIds, currentChat: chat.id,
                chats: model.allChats)
            {
                uploadError = error
                return
            }
        }

        if staged.isEmpty, refIds.isEmpty {
            if deliver(content: prompt, paths: [], comments: batch) { clearDraft() }
            return
        }
        // Load references, then upload, then send: the refs trailer needs
        // the committed paths, and the doc entry must never point at files
        // that don't exist. The shell shows the spinner (`busy`) meanwhile.
        uploading = true
        uploadError = nil
        Task { @MainActor in
            defer { uploading = false }
            let sessions: [SessionReference]
            do {
                sessions = try await model.sessionReferences(refIds)
            } catch {
                uploadError = "\(error.localizedDescription) Your draft has been kept."
                return
            }
            if staged.isEmpty {
                if deliver(content: prompt, paths: [], comments: batch, sessions: sessions) { clearDraft() }
                return
            }
            do {
                var paths: [String] = []
                for att in staged {
                    let path = try await store.uploadAttachment(name: att.name, data: att.data)
                    // Seed the cache so our own bubble renders from local
                    // bytes instead of a round-trip.
                    AttachmentImageCache.shared.seed(
                        deviceId: chat.deviceId, path: path,
                        name: att.name, data: att.data)
                    paths.append(path)
                }
                if deliver(
                    content: withAttachments(text: prompt, paths: paths), paths: paths,
                    comments: batch, sessions: sessions)
                {
                    attachments = []
                    clearDraft()
                }
            } catch {
                uploadError = "Attachment upload failed — \(error.localizedDescription)"
            }
        }
    }

    private func deliver(
        content: String, paths: [String], comments batch: CommentBatch?,
        sessions: [SessionReference] = []
    ) -> Bool {
        if let batch, commentDrafts?.generation != batch.generation {
            uploadError = "The session changed. The message wasn't sent."
            return false
        }
        guard canSend else {
            uploadError = "The device is no longer available. Your draft has been kept."
            return false
        }
        let agentPrompt: String?
        do {
            agentPrompt = try SessionReferences.agentPrompt(
                sessions: sessions, comments: batch?.comments ?? [],
                visible: content)
        } catch {
            uploadError = "Couldn't prepare the comments. Your draft has been kept."
            return false
        }
        let queued =
            runLive
            ? store.sendSteer(prompt: content, agentPrompt: agentPrompt, knownCommands: knownCommands)
            : store.sendRun(
                prompt: content, chat: sendingChat, attachments: paths, agentPrompt: agentPrompt,
                knownCommands: knownCommands)
        if !queued {
            uploadError = "Couldn't queue the message. Your draft has been kept."
        } else {
            uploadError = nil
            if let batch { commentDrafts?.consume(batch) }
            onSent?()
        }
        return queued
    }

    /// The chat as a send sees it: a pending cross-runtime pick in place
    /// of the row's config, with `switchRuntime` when it leaves Antigravity.
    private var sendingChat: Chat {
        var sending = chat
        sending.config = HarnessCatalog.sendConfig(row: chat.config, pending: pendingPick)
        return sending
    }

    /// Busy-composer 1-click "New topic": carries any non-empty draft as the
    /// new topic's initial `prompt`, or opens an empty new topic when blank.
    /// Restores the draft and surfaces an error if the RPC fails.
    private func openNewTopicFromBusyComposer() {
        guard !openingNewTopic, !uploading, canControl, let botId = chat.bot?.botId else { return }
        let rawDraft = text
        let trimmed = rawDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        let prompt: String? = trimmed.isEmpty ? nil : trimmed
        let chatId = chat.id
        openingNewTopic = true
        uploadError = nil
        if prompt != nil {
            clearDraft()
        }
        Task { @MainActor in
            defer { openingNewTopic = false }
            do {
                _ = try await model.openWorkspaceTopic(botId: botId, prompt: prompt)
            } catch {
                if !rawDraft.isEmpty {
                    draftState.replace(with: rawDraft)
                    model.topicDrafts[chatId] = rawDraft
                }
                uploadError = (error as? BotActionError)?.message ?? error.localizedDescription
            }
        }
    }

    private func clearDraft() {
        draftState.clearAfterSend()
        if !sideChat, chat.isWorkspaceChat {
            model.topicDrafts[chat.id] = nil
        }
    }
}

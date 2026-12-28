// A workspace (`Route.bot`): its chat, on the ordinary session screen,
// which adapts to a workspace's chat — its title, board, what needs you,
// shortcuts and start screen (SessionView's Workspace section and
// Bots/Chat/).

import SwiftUI

struct BotView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.tabletShell) private var tabletShell
    @Environment(\.adaptiveShellTier) private var shellTier
    let botId: String
    @Binding var path: [Route]

    /// Settings sheet owned above `.id(chatId)` so a host migration (which
    /// advances `bot.chatId` to the new topic as soon as the registry syncs)
    /// keeps the sheet mounted while warnings or completion display.
    @State private var botSettings: BoardTarget?
    /// Explicit chat id override from `MigrateBotReply` until the synced
    /// `bots` row catches up from `from` to `to`.
    @State private var migratedChat: (from: String, to: String)?

    private var usesTabletCanvasHeader: Bool {
        tabletShell != nil && shellTier.isTabletShell
    }

    private var openTopicsPreloadKey: String {
        let ids = model.data?.allOpenTopics(of: botId).map(\.chatId).sorted() ?? []
        return "\(botId)|\(ids.joined(separator: ","))"
    }

    var body: some View {
        Group {
            if let bot = model.bot(id: botId) {
                let chatId = activeChatId(for: bot)
                // Key SessionView on `botId` (not `chatId`) so switching between
                // open parallel topics of the same workspace reuses ComposerView,
                // ComposerUITextView, TopicLeadMemo, and DuoVerticalRailHost;
                // only TranscriptView resets per `chatId`.
                SessionView(
                    chatId: chatId, path: $path, route: .bot(botId),
                    openBotSettings: { botSettings = BoardTarget(botId: $0, page: .overview) }
                )
                .id(botId)
                // A new topic rollover (docs/design/workspace-segments.md §8.2)
                // or a host migration: when the previous topic closed, follow
                // the new primary topic and carry its draft over. Switching
                // between two open parallel topics keeps each topic's own draft.
                .onChange(of: bot.chatId) { old, new in
                    if migratedChat?.from == old { migratedChat = nil }
                    let openIds = Set(model.data?.allOpenTopics(of: botId).map(\.chatId) ?? [])
                    let oldStillOpen = openIds.contains(old)
                    if model.focusedTopicChatByBot[botId] == old, !oldStillOpen {
                        model.focusedTopicChatByBot[botId] = new
                    }
                    guard !oldStillOpen, let draft = TopicDraftCarry.shared.take(botId: botId, from: old) else {
                        return
                    }
                    model.offerDraft(draft, chatId: new)
                }
            } else {
                VStack(spacing: 0) {
                    if usesTabletCanvasHeader, let tabletShell {
                        TabletCanvasHeader(
                            shell: tabletShell,
                            showBack: path.count > 1,
                            onBack: path.count > 1 ? { if path.count > 1 { path.removeLast() } } : nil
                        ) {
                            CanvasHeaderTitle(title: "Workspace")
                        }
                    }
                    ContentUnavailableView(
                        "No Workspace", systemImage: "questionmark.square.dashed",
                        description: Text("It may have been deleted on another device.")
                    )
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Theme.bg.ignoresSafeArea())
                }
                .toolbar(usesTabletCanvasHeader ? .hidden : .automatic, for: .navigationBar)
            }
        }
        .task(id: openTopicsPreloadKey) {
            model.preloadWorkspaceOpenTopics(botId: botId)
        }
        .sheet(item: $botSettings) { target in
            BotSettingsSheet(
                botId: target.botId,
                onDeleted: {
                    if let ix = path.lastIndex(of: .bot(botId)) {
                        path = Array(path.prefix(ix))
                    }
                },
                onMigrated: { reply in
                    if model.bot(id: botId)?.chatId == reply.previousChatId {
                        migratedChat = (from: reply.previousChatId, to: reply.newChatId)
                    }
                    if let draft = TopicDraftCarry.shared.take(botId: botId, from: reply.previousChatId) {
                        model.offerDraft(draft, chatId: reply.newChatId)
                    }
                    path = SessionNavigation.replacingMigratedChat(
                        from: reply.previousChatId, toBotId: reply.bot.id, in: path)
                })
        }
    }

    private func activeChatId(for bot: Bot) -> String {
        if let migratedChat, bot.chatId == migratedChat.from {
            return migratedChat.to
        }
        return model.focusedTopicChatId(for: bot)
    }
}

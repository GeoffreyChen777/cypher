// A workspace (`Route.bot`): its chat, on the ordinary session screen,
// which adapts to a workspace's chat — its title, board, what needs you,
// shortcuts and start screen (SessionView's Workspace section and
// Bots/Chat/).

import SwiftUI

struct BotView: View {
    @Environment(AppModel.self) private var model
    let botId: String
    @Binding var path: [Route]

    var body: some View {
        if let bot = model.bot(id: botId) {
            SessionView(chatId: bot.chatId, path: $path, route: .bot(botId))
                .id(bot.chatId)
                // A new topic (docs/design/workspace-segments.md §8.2): the
                // screen is the new chat's, and the draft goes with it.
                .onChange(of: bot.chatId) { old, new in
                    guard let draft = TopicDraftCarry.shared.take(botId: botId, from: old) else { return }
                    model.offerDraft(draft, chatId: new)
                }
        } else {
            ContentUnavailableView(
                "No Workspace", systemImage: "questionmark.square.dashed",
                description: Text("It may have been deleted on another device."))
        }
    }
}

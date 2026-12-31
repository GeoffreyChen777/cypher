// Side chat sheet — the desktop's right-pane Side Chat tab as a sheet over
// the session: the quoted selection on top, the side chat's own transcript
// and composer below. Closing discards it on the host; "Open as Chat" keeps
// it as a normal session and opens it.

import SwiftUI

extension SideChatStore: Identifiable {}

struct SideChatSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.hostedInGlassPanel) private var hostedInGlassPanel
    let store: SideChatStore
    /// Called with the promoted chat's id; the presenter navigates.
    let onPromoted: (String) -> Void
    /// Close for the iPad inspector, which isn't dismissed like a sheet.
    var onClose: (() -> Void)? = nil

    @State private var scroll = ScrollState()
    @State private var catalog = RemotePiCatalog()
    @State private var promoting = false
    @State private var promoteError: String?

    var body: some View {
        Group {
            if hostedInGlassPanel, onClose != nil {
                VStack(spacing: 0) {
                    panelActionStrip
                    quoteBar
                    content
                }
            } else {
                NavigationStack {
                    VStack(spacing: 0) {
                        quoteBar
                        content
                    }
                    .background(Theme.bg.ignoresSafeArea())
                    .navigationTitle("Side Chat")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .topBarLeading) {
                            Button("Close", systemImage: "xmark") { close() }
                                .keyboardShortcut(.cancelAction)
                                .accessibilityIdentifier("side-chat-close")
                        }
                        ToolbarItem(placement: .topBarTrailing) {
                            Button {
                                promote()
                            } label: {
                                if promoting { ProgressView() } else { Text("Open as Chat") }
                            }
                            .disabled(store.phase != .open || store.session.entries.isEmpty || promoting)
                            .accessibilityIdentifier("side-chat-promote")
                        }
                    }
                }
            }
        }
        // This transcript isn't the session's: no comments, forks or nested
        // side chats from inside it.
        .environment(\.commentDrafts, nil)
        .environment(\.transcriptSelectionActions, nil)
        .environment(\.transcriptMessageActions, nil)
        // Its replies' file links and chips have no Files sheet to open.
        .environment(\.openWorkspace, nil)
        .environment(\.fileReferenceContext, nil)
        .environment(\.fileReferenceSnippet, nil)
        .task { await store.start() }
    }

    /// Compact inline bar rendered inside `SessionInspector`'s glass panel so
    /// Side Chat keeps "Open as Chat" and "End" without a redundant second nav bar.
    private var panelActionStrip: some View {
        HStack(spacing: 8) {
            RightPanelTextButton(title: "End Side Chat", identifier: "side-chat-close") {
                close()
            }
            Spacer(minLength: 8)
            RightPanelTextButton(
                title: "Open as Chat",
                busy: promoting,
                disabled: store.phase != .open || store.session.entries.isEmpty,
                identifier: "side-chat-promote"
            ) {
                promote()
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 4)
    }

    private var quoteBar: some View {
        HStack(alignment: .top, spacing: 10) {
            RoundedRectangle(cornerRadius: 1.5)
                .fill(Theme.accent)
                .frame(width: 3)
            Text(store.quote)
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.textMuted)
                .lineLimit(3)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .accessibilityElement(children: .combine)
        .accessibilityLabel("Quoted: \(store.quote)")
    }

    @ViewBuilder private var content: some View {
        switch store.phase {
        case .starting:
            VStack(spacing: 12) {
                CypherPulse()
                Text("Starting side chat…")
                    .font(Theme.sans(12))
                    .foregroundStyle(Theme.textFaint)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        case .ended(let message):
            ContentUnavailableView {
                Label("Side chat ended", systemImage: "bubble.left.and.exclamationmark.bubble.right")
            } description: {
                Text(message)
            }
        case .open:
            let chat = store.chat
            TranscriptView(store: store.session, chatId: chat.id, scroll: scroll)
                .id(chat.id)
                .transcriptKeyboardTracking(scroll: scroll)
                .overlay {
                    if store.session.entries.isEmpty, store.session.pendingSends.isEmpty {
                        Text("Ask anything about the selection. The agent sees it and the recent conversation.")
                            .font(Theme.sans(14))
                            .foregroundStyle(Theme.textFaint)
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 40)
                            .allowsHitTesting(false)
                    }
                }
                .safeAreaBar(edge: .bottom, spacing: 0) {
                    VStack(spacing: 6) {
                        if let error = store.error ?? promoteError {
                            Text(error)
                                .font(Theme.sans(12))
                                .foregroundStyle(Theme.danger)
                                .padding(.horizontal, 24)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        if store.status == .working {
                            HStack(spacing: 6) {
                                WorkingSpinner()
                                Text("Working…")
                                    .font(Theme.sans(12))
                                    .foregroundStyle(Theme.textMuted)
                            }
                            .modifier(StatusCapsule())
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.leading, 16)
                        }
                        if let request = store.session.openInputRequest {
                            QuestionPanel(
                                requestId: request.requestId, questions: request.questions,
                                maximumHeight: 420, canRespond: true,
                                notice: store.session.inputAnswerFailure,
                                stop: {
                                    _ = store.session.sendInterrupt()
                                }
                            ) { requestId, answers in
                                _ = store.session.respondInput(requestId: requestId, answers: answers)
                            }
                            .id(request.requestId)
                        } else {
                            ComposerView(
                                store: store.session, chat: chat, runLive: store.status == .working,
                                catalog: catalog, sideChat: true,
                                onSent: { scroll.scrollToBottomAfterSend() })
                        }
                    }
                    .padding(.bottom, 8)
                    .onGeometryChange(for: CGFloat.self) {
                        $0.frame(in: .global).minY
                    } action: { [scroll] new in
                        scroll.updateInsetTop(new)
                    }
                }
        }
    }

    private func close() {
        if let onClose { onClose() } else { dismiss() }
    }

    private func promote() {
        promoting = true
        promoteError = nil
        Task { @MainActor in
            defer { promoting = false }
            do {
                let chatId = try await store.promote(demo: model.demo)
                close()
                onPromoted(chatId)
            } catch {
                promoteError = "Couldn't open it as a chat — \(error.localizedDescription)"
            }
        }
    }
}

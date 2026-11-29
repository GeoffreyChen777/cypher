// End-to-end encryption on a chat's screens (docs/design/e2e-chats.md §11):
// the quiet lock mark in neutral ink (list rows, the chat header, the new
// session sheet), the header's explanation, the notices that stand in for
// the composer while this iPhone can't read or write the chat, the recovery
// passphrase sheet and "Encrypt this chat". E2EKeyring does the work.

import SwiftUI

/// What a chat's encryption keeps this iPhone from doing now.
enum EncryptionNotice: Equatable {
    /// Encrypted, and this iPhone holds no key of it yet.
    case locked
    /// A chat that should be encrypted came without `e2e` (§3.10): nothing
    /// is sent until its host confirms it is plaintext.
    case unconfirmed
    /// Sealed rows that didn't open were skipped.
    case unreadableRows

    /// Whether the composer gives way to the notice.
    var blocksSending: Bool { self != .unreadableRows }
}

enum EncryptionText {
    static func popover(host: String) -> String {
        "End-to-end encrypted. Cloudflare and the Cypher server can't read this chat. \(host) and the model provider can."
    }

    static let locked = "Encrypted. Waiting for one of your devices to share the key."
    static let unconfirmed = "This chat's encryption couldn't be confirmed."
    static let unreadable = "Some messages couldn't be verified and aren't shown."
    static let waitingForApproval =
        "Waiting for approval — approve on your desktop, or enter your recovery passphrase."
    static let encryptTitle = "Encrypt this chat?"
    static func encryptExplanation(host: String) -> String {
        "Its messages, title and preview will be stored on the Cypher server only as ciphertext that Cloudflare and the Cypher server can't read. \(host) and the model provider still can. \(host) encrypts it the next time it's online; this can't be undone."
    }
    static let explainedKey = "e2eEncryptExplained"
}

/// The lock mark: a small glyph in neutral ink, never the accent.
struct EncryptedMark: View {
    var size: CGFloat = 11

    var body: some View {
        Image(systemName: "lock.fill")
            .font(.system(size: size, weight: .semibold))
            .foregroundStyle(Theme.textMuted)
            .accessibilityLabel("End-to-end encrypted")
    }
}

/// The chat header's lock: a tap says what it means.
struct EncryptedHeaderMark: View {
    let host: String
    @State private var shown = false

    var body: some View {
        Button {
            shown = true
        } label: {
            EncryptedMark(size: 10)
                .frame(minWidth: 22, minHeight: 22)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("chat-encrypted-mark")
        .popover(isPresented: $shown) {
            Text(EncryptionText.popover(host: host))
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.text)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: 280, alignment: .leading)
                .padding(14)
                .presentationCompactAdaptation(.popover)
        }
    }
}

/// Stands in for the composer while the chat can't be read or written here,
/// or sits above it as a quiet line (`unreadableRows`).
struct EncryptionNoticeView: View {
    let notice: EncryptionNotice
    var unlock: (() -> Void)?

    var body: some View {
        VStack(spacing: 10) {
            Label {
                Text(text)
            } icon: {
                EncryptedMark(size: 11)
            }
            .font(Theme.sans(12, relativeTo: .footnote))
            .foregroundStyle(Theme.textMuted)
            .multilineTextAlignment(.leading)
            .frame(maxWidth: .infinity, alignment: notice.blocksSending ? .center : .leading)
            .accessibilityIdentifier("e2e-notice-\(identifier)")
            if notice == .locked, let unlock {
                NeedsCardButton(title: "Unlock with Recovery Passphrase", identifier: "e2e-unlock", action: unlock)
            }
        }
        .padding(.horizontal, 20)
        .padding(.vertical, notice.blocksSending ? 8 : 0)
    }

    private var text: String {
        switch notice {
        case .locked: return EncryptionText.locked
        case .unconfirmed: return EncryptionText.unconfirmed
        case .unreadableRows: return EncryptionText.unreadable
        }
    }

    private var identifier: String {
        switch notice {
        case .locked: return "locked"
        case .unconfirmed: return "unconfirmed"
        case .unreadableRows: return "unreadable"
        }
    }
}

// MARK: The recovery passphrase

/// Set (turning encryption on), change, check, or unlock with the recovery
/// passphrase. Argon2id runs on the iPhone: about a second.
struct RecoveryPassphraseSheet: View {
    enum Mode: Equatable {
        /// Turn on encryption: the account key and the passphrase.
        case setUp
        case change
        case check
        case unlock

        var title: String {
            switch self {
            case .setUp: return "Turn On Encryption"
            case .change: return "Change Passphrase"
            case .check: return "Check Passphrase"
            case .unlock: return "Unlock"
            }
        }

        var action: String {
            switch self {
            case .setUp: return "Turn On"
            case .change: return "Change"
            case .check: return "Check"
            case .unlock: return "Unlock"
            }
        }

        /// A new passphrase is typed twice and may be suggested.
        var choosing: Bool { self == .setUp || self == .change }
    }

    let mode: Mode
    let keyring: E2EKeyring?
    /// Demo mode: the refusal to show instead of running.
    var demoOutcome: String?
    @Environment(\.dismiss) private var dismiss
    @State private var passphrase = ""
    @State private var again = ""
    @State private var reveal = false
    @State private var error: String?
    @State private var result: String?
    @State private var busy = false
    @FocusState private var focused: Bool

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    field("Recovery passphrase", text: $passphrase, id: "e2e-passphrase")
                        .focused($focused)
                    if mode.choosing {
                        field("Type it again", text: $again, id: "e2e-passphrase-again")
                    }
                } header: {
                    Text(header)
                } footer: {
                    Text(footer)
                }
                if mode.choosing {
                    Section {
                        Button("Suggest One") {
                            let suggestion = E2ERecovery.suggest()
                            passphrase = suggestion
                            again = suggestion
                            reveal = true
                        }
                        .accessibilityIdentifier("e2e-suggest")
                        Toggle("Show Passphrase", isOn: $reveal)
                    } footer: {
                        Text(
                            "A suggested passphrase is 20 letters and digits: write it down. Anyone who copies the server's storage can try to guess a short one."
                        )
                    }
                }
                if let error {
                    Section {
                        Text(error).font(Theme.sans(13)).foregroundStyle(Theme.danger)
                            .accessibilityIdentifier("e2e-passphrase-error")
                    }
                }
                if let result {
                    Section {
                        Text(result).font(Theme.sans(13)).foregroundStyle(Theme.textMuted)
                            .accessibilityIdentifier("e2e-passphrase-result")
                    }
                }
                Section {
                    NeedsCardButton(title: mode.action, kind: .primary, busy: busy, identifier: "e2e-passphrase-submit")
                    {
                        submit()
                    }
                    .disabled(!ready || busy)
                    .listRowBackground(Color.clear)
                    .listRowInsets(EdgeInsets())
                }
            }
            .navigationTitle(mode.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
            }
            .onAppear { focused = true }
        }
    }

    @ViewBuilder
    private func field(_ title: String, text: Binding<String>, id: String) -> some View {
        Group {
            if reveal {
                TextField(title, text: text)
            } else {
                SecureField(title, text: text)
            }
        }
        .font(Theme.mono(15))
        .textInputAutocapitalization(.never)
        .autocorrectionDisabled()
        .textContentType(mode.choosing ? .newPassword : .password)
        .submitLabel(.done)
        .onSubmit { if ready { submit() } }
        .accessibilityIdentifier(id)
    }

    private var header: String {
        switch mode {
        case .setUp: return "Set a recovery passphrase"
        case .change: return "A new recovery passphrase"
        case .check, .unlock: return "Your recovery passphrase"
        }
    }

    private var footer: String {
        switch mode {
        case .setUp:
            return
                "It unlocks your encrypted chats on a new device when none of your devices can approve it. Your devices get the key without it. At least \(E2ERecovery.minimumCharacters) characters."
        case .change:
            return "The old passphrase stops working. At least \(E2ERecovery.minimumCharacters) characters."
        case .check: return "Nothing changes: this only says whether it is the one you set."
        case .unlock: return "This iPhone then holds the key, and asks for the passphrase only once."
        }
    }

    private var ready: Bool {
        !passphrase.isEmpty && (!mode.choosing || passphrase == again)
    }

    private func submit() {
        guard ready, !busy else { return }
        error = nil
        result = nil
        if let demoOutcome {
            error = demoOutcome
            return
        }
        guard let keyring else {
            error = "Encryption needs a signed-in account."
            return
        }
        busy = true
        let phrase = passphrase
        Task { @MainActor in
            defer { busy = false }
            do {
                switch mode {
                case .setUp: try await keyring.setUp(passphrase: phrase)
                case .change: try await keyring.changePassphrase(phrase)
                case .unlock: try await keyring.unlock(passphrase: phrase)
                case .check:
                    result =
                        try await keyring.check(passphrase: phrase)
                        ? "That's your recovery passphrase." : E2EKeyring.text(.wrongPassphrase)
                    return
                }
                dismiss()
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

// MARK: Encrypt this chat

extension View {
    /// "Encrypt this chat" with its one-time explanation: the first request
    /// explains what it means, later ones go straight through.
    func encryptChatPrompt(_ chat: Binding<Chat?>, host: @escaping (Chat) -> String, encrypt: @escaping (Chat) -> Void)
        -> some View
    {
        modifier(EncryptChatPrompt(chat: chat, host: host, encrypt: encrypt))
    }
}

private struct EncryptChatPrompt: ViewModifier {
    @Binding var chat: Chat?
    let host: (Chat) -> String
    let encrypt: (Chat) -> Void
    @AppStorage(EncryptionText.explainedKey) private var explained = false

    func body(content: Content) -> some View {
        content
            .onChange(of: chat?.id) { _, id in
                guard id != nil, explained, let chat else { return }
                encrypt(chat)
                self.chat = nil
            }
            .alert(
                EncryptionText.encryptTitle,
                isPresented: Binding(get: { chat != nil && !explained }, set: { if !$0 { chat = nil } }),
                presenting: chat
            ) { chat in
                Button("Encrypt") {
                    explained = true
                    encrypt(chat)
                    self.chat = nil
                }
                Button("Cancel", role: .cancel) { self.chat = nil }
            } message: { chat in
                Text(EncryptionText.encryptExplanation(host: host(chat)))
            }
    }
}

// MARK: New chats

/// The new session sheet's line on encryption: the lock when the new chat
/// will be encrypted; while the account's default is plaintext and the
/// write path is on, a switch for this chat; and why it can't be when the
/// host can't read encrypted chats (§10.2).
struct NewChatEncryptionRow: View {
    @Environment(AppModel.self) private var model
    let host: String
    /// The owner's choice for this chat; nil follows the default.
    @Binding var choice: Bool?

    var body: some View {
        if let state {
            HStack(spacing: 8) {
                switch state {
                case .encrypted(let toggleable):
                    if toggleable {
                        Toggle(isOn: Binding(get: { choice ?? defaultOn }, set: { choice = $0 })) {
                            label("Encrypted")
                        }
                        .toggleStyle(.switch)
                        .fixedSize()
                    } else {
                        label("Encrypted")
                    }
                case .plainOffer:
                    Toggle(isOn: Binding(get: { choice ?? false }, set: { choice = $0 })) {
                        label("Encrypted")
                    }
                    .toggleStyle(.switch)
                    .fixedSize()
                case .hostCantRead:
                    label("\(model.deviceName(host)) can't read encrypted chats yet")
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 20)
            .padding(.bottom, 8)
            .accessibilityIdentifier("new-chat-encryption")
        }
    }

    private enum RowState {
        /// The new chat will be encrypted; whether the owner can turn it off.
        case encrypted(toggleable: Bool)
        /// The default is plaintext: offer encryption for this chat.
        case plainOffer
        case hostCantRead
    }

    private var defaultOn: Bool {
        if model.demo != nil { return DemoDataset.e2eDemo }
        return model.config?.e2e?.newChatsEncrypted ?? false
    }

    private var state: RowState? {
        if model.demo != nil {
            return DemoDataset.e2eDemo ? (choice ?? true ? .encrypted(toggleable: true) : .plainOffer) : nil
        }
        guard let keyring = model.config?.e2e, keyring.status.phase == .on else { return nil }
        let can = keyring.canEncryptNewChat(on: host)
        if keyring.newChatsEncrypted {
            return can ? ((choice ?? true) ? .encrypted(toggleable: true) : .plainOffer) : .hostCantRead
        }
        guard can else { return nil }
        return (choice ?? false) ? .encrypted(toggleable: true) : .plainOffer
    }

    private func label(_ text: String) -> some View {
        HStack(spacing: 6) {
            EncryptedMark(size: 11)
            Text(text)
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.textMuted)
        }
    }
}

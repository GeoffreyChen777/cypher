// End-to-end encryption on a chat's screens (docs/design/e2e-chats.md §11):
// the quiet marks in neutral ink (list rows, the chat header, the new
// session sheet; which one a chat carries is EncryptionBadge), the header's
// explanation, the notices that stand in for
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
    /// What an encrypted chat is (the lock's label).
    static let encrypted = "End-to-end encrypted. Cloudflare and the Cypher server can't read this chat."
    /// What a plaintext chat is under an encrypted default (the open lock's
    /// label): the same sentence turned, information rather than a warning.
    static let plaintext = "Not end-to-end encrypted. Cloudflare and the Cypher server can read this chat."

    /// The header lock's explanation, with who else reads the chat.
    static func popover(host: String) -> String {
        "\(encrypted) \(host) and the model provider can."
    }

    /// The new session sheet's line for a chat the encrypted default can't
    /// cover: `who` (its host, or this iPhone without the key) can't read
    /// encrypted chats.
    static func newChatPlain(_ who: String) -> String {
        "Not encrypted. \(who) can't read encrypted chats yet."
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

/// A chat's encryption mark (EncryptionBadge): a small glyph in neutral
/// ink, never the accent or a warning colour; nothing for `.none`.
struct EncryptedMark: View {
    var badge: EncryptionBadge = .encrypted
    var size: CGFloat = 11

    var body: some View {
        if let symbol = badge.symbol {
            Image(systemName: symbol)
                .font(.system(size: size, weight: .semibold))
                .foregroundStyle(Theme.textMuted)
                .accessibilityLabel(badge.explanation ?? "")
        }
    }
}

/// The chat header's mark (`EncryptionBadge.forHeader`): a tap says what it
/// means.
struct EncryptedHeaderMark: View {
    let badge: EncryptionBadge
    let host: String
    @State private var shown = false

    var body: some View {
        if badge != .none {
            Button {
                shown = true
            } label: {
                EncryptedMark(badge: badge, size: 10)
                    .frame(minWidth: 22, minHeight: 22)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("chat-\(badge.identifier)-mark")
            .popover(isPresented: $shown) {
                explanation
            }
        }
    }

    private var explanation: some View {
        Text(badge == .encrypted ? EncryptionText.popover(host: host) : EncryptionText.plaintext)
            .font(Theme.sans(13, relativeTo: .footnote))
            .foregroundStyle(Theme.text)
            .fixedSize(horizontal: false, vertical: true)
            // A fixed width, not a cap: the popover measures its height at
            // the width it is given, and a capped Text measured wider than it
            // lays out clipped the last of its four lines.
            .frame(width: 280, alignment: .leading)
            .padding(14)
            .presentationCompactAdaptation(.popover)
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

/// The new session sheet's line on encryption, said only where the chat
/// will differ from the account's default, with that chat's mark
/// (EncryptionBadge): under a plaintext default with the write path on, a
/// switch to encrypt this chat; under an encrypted default nothing, unless
/// the chat can't be encrypted: then the open lock and why (its host, or
/// this iPhone without the key, can't read encrypted chats, §10.2).
struct NewChatEncryptionRow: View {
    @Environment(AppModel.self) private var model
    let host: String
    /// The owner's choice for this chat; nil follows the default.
    @Binding var choice: Bool?

    var body: some View {
        if let state {
            HStack(spacing: 8) {
                switch state {
                case .choice:
                    // The switch carries the mark the chat gets when on.
                    Toggle(isOn: Binding(get: { choice ?? false }, set: { choice = $0 })) {
                        label("Encrypted", .of(chatEncrypted: true, defaultEncrypted: false))
                    }
                    .toggleStyle(.switch)
                    .fixedSize()
                case .cantEncrypt(let who):
                    label(EncryptionText.newChatPlain(who), .of(chatEncrypted: false, defaultEncrypted: true))
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 20)
            .padding(.bottom, 8)
            .accessibilityIdentifier("new-chat-encryption")
        }
    }

    private enum RowState {
        /// The default is plaintext: offer encryption for this chat.
        case choice
        /// The default encrypts, but `who` can't read encrypted chats: the
        /// chat is created plaintext.
        case cantEncrypt(String)
    }

    private var state: RowState? {
        if model.demo != nil {
            guard DemoDataset.e2eDemo else { return nil }
            return DemoDataset.e2eStatus.newChatsEncrypted ? nil : .choice
        }
        guard let keyring = model.config?.e2e else { return nil }
        let status = keyring.status
        guard status.writePath else { return nil }
        let can = status.phase == .on && keyring.canEncryptNewChat(on: host)
        if status.newChatsEncrypted {
            if can { return nil }
            switch status.phase {
            case .on: return .cantEncrypt(model.deviceName(host))
            case .waitingForKey: return .cantEncrypt("This iPhone")
            default: return nil
            }
        }
        return can ? .choice : nil
    }

    private func label(_ text: String, _ badge: EncryptionBadge) -> some View {
        HStack(spacing: 6) {
            EncryptedMark(badge: badge, size: 11)
            Text(text)
                .font(Theme.sans(13, relativeTo: .footnote))
                .foregroundStyle(Theme.textMuted)
        }
    }
}

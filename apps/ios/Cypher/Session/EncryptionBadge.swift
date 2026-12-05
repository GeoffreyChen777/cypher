// Which encryption mark a chat carries: the iOS twin of
// cypher_proto::EncryptionBadge (docs/design/e2e-chats.md §11, §15 Q15),
// pinned on both sides by protocol/vectors/encryption-marks-v1.json.
//
// A chat is marked only when its encryption differs from the account's
// default: under a plaintext default the encrypted chats carry the lock,
// under an encrypted default the plaintext ones carry the open lock, and a
// chat that matches the default carries nothing. Every surface that shows a
// chat's encryption draws from here: the Home rows, the chat's header (its
// own details, which also explain an encrypted chat the default leaves
// unmarked) and the new session sheet's line for the chat it will create.

import Foundation

enum EncryptionBadge: Equatable {
    /// Matches the default, or the default isn't known yet: no mark.
    case none
    /// Encrypted under a plaintext default: the lock.
    case encrypted
    /// Plaintext under an encrypted default: the open lock, "the server
    /// can read this one" (information, not a warning).
    case plaintext

    /// The mark of a chat that is (`chatEncrypted`) or isn't encrypted under
    /// the account's default `defaultEncrypted` (nil: not known yet, so
    /// nothing is marked rather than a mark that may vanish). Pure.
    static func of(chatEncrypted: Bool, defaultEncrypted: Bool?) -> EncryptionBadge {
        switch (chatEncrypted, defaultEncrypted) {
        case (true, false?): return .encrypted
        case (false, true?): return .plaintext
        default: return .none
        }
    }

    /// The mark of `chat` under this iPhone's encryption `state` (the key
    /// ring's status, nil while there is none). The default is the signed
    /// policy record (`E2EStatus.newChatsEncrypted`), not the rollout switch
    /// or whether this iPhone holds the key. Pure.
    static func forChat(_ chat: Chat, state: E2EStatus?) -> EncryptionBadge {
        of(chatEncrypted: chat.isEncrypted, defaultEncrypted: state?.newChatsEncrypted)
    }

    /// The mark in the chat's own header: its details, so an encrypted chat
    /// always says so (a tap explains it), marked in lists or not, as the
    /// desktop tab's tooltip does; a plaintext chat only where it differs
    /// from the default. Pure.
    static func forHeader(_ chat: Chat, state: E2EStatus?) -> EncryptionBadge {
        chat.isEncrypted ? .encrypted : forChat(chat, state: state)
    }

    /// cypher_proto::chat_locked_here, the vector's `locked`: an encrypted
    /// chat on a device that has read the key records and holds no key,
    /// under either default. This iPhone's no-key notice comes from the
    /// chat's room (`E2ERoomChoice.locked`: no key of that chat held), which
    /// shows it before the first sync too; this is the shared rule it
    /// follows once synced. Pure.
    static func lockedHere(chatEncrypted: Bool, state: E2EStatus?) -> Bool {
        chatEncrypted && state.map { $0.synced && !$0.keyHeld } == true
    }

    /// The SF Symbol, or nil when nothing is drawn.
    var symbol: String? {
        switch self {
        case .none: return nil
        case .encrypted: return "lock.fill"
        case .plaintext: return "lock.open"
        }
    }

    /// What the glyph means (its accessibility label).
    var explanation: String? {
        switch self {
        case .none: return nil
        case .encrypted: return EncryptionText.encrypted
        case .plaintext: return EncryptionText.plaintext
        }
    }

    /// The accessibility identifier stem: `encrypted` / `plaintext`.
    var identifier: String {
        switch self {
        case .none: return "none"
        case .encrypted: return "encrypted"
        case .plaintext: return "plaintext"
        }
    }
}

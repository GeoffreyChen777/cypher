// Why a workspace action failed, in a short sentence the screens show as is.
// Relay failures are mapped once here (as the desktop's parts.rs
// `clean_error` reads RPC errors), so no screen formats a raw error.

import Foundation

/// Structured error codes returned by `MigrateBot` (`"<code>: <message>"`),
/// matching `crates/proto/src/bot.rs` and `crates/engine/src/rpc/relay.rs`.
enum MigrateBotErrorCode: String, CaseIterable, Hashable, Sendable {
    case offlineHost = "migrate_bot_offline_host"
    case busy = "migrate_bot_busy"
    case e2eLocked = "migrate_bot_e2e_locked"
    case e2eConverting = "migrate_bot_e2e_converting"
    case alreadyHost = "migrate_bot_already_host"
    case notFound = "migrate_bot_not_found"
    case e2eRequiresPaired = "e2e_requires_paired"
}

struct BotActionError: LocalizedError, Equatable {
    let message: String
    /// Structured error code when this failure came from `MigrateBot`.
    let migrationCode: MigrateBotErrorCode?

    init(_ message: String, migrationCode: MigrateBotErrorCode? = nil) {
        self.message = message
        self.migrationCode = migrationCode
    }

    var errorDescription: String? { message }

    /// Whether `MigrateBot` refused because the current host is offline and
    /// `forceOffline` was false.
    var isOfflineHostError: Bool { migrationCode == .offlineHost }

    static let alreadyDecided = BotActionError("This plan was already decided.")
    static let stillLive = BotActionError("Stop or cancel this work before deleting it.")
    static let devicesOffline = BotActionError("Your devices are offline.")
    /// A workspace chat's topics where there are none (the demo).
    static let topicsUnavailable = BotActionError("Topics aren't available here.")

    /// A record that is gone (deleted elsewhere, or never synced here).
    static func missing(_ what: String) -> BotActionError {
        BotActionError("This \(what) no longer exists.")
    }

    /// The workspace's host is needed and can't be reached.
    static func hostOffline(_ bot: Bot) -> BotActionError {
        BotActionError("\(bot.name)'s device is offline.")
    }

    /// `error` from a call to `device` (its display name), as a sentence.
    static func from(_ error: Error, device: String) -> BotActionError {
        if let error = error as? BotActionError { return error }
        guard let relay = error as? RelayError else {
            return BotActionError(sentence(error.localizedDescription))
        }
        switch relay {
        case .hostOffline: return BotActionError("\(device) is offline.")
        case .notConnected: return BotActionError("Couldn't reach \(device).")
        case .timeout: return BotActionError("\(device) didn't respond.")
        case .notPaired(let message): return BotActionError(message)
        case .rpc(let message):
            let lower = message.lowercased()
            // An older engine: an unknown RPC, or a `Mutate` op it can't parse.
            if lower.contains("unknown method") || lower.contains("unknown variant") {
                return BotActionError("This needs a newer Cypher on \(device).")
            }
            return BotActionError(sentence(message))
        }
    }

    /// `error` from a `MigrateBot` call to `device` (its display name): maps
    /// unsupported-method errors from older engines and parses structured
    /// `migrate_bot_*` / `e2e_requires_paired` prefixes.
    static func fromMigration(_ error: Error, device: String) -> BotActionError {
        if let error = error as? BotActionError { return error }
        guard let relay = error as? RelayError else {
            return BotActionError(sentence(error.localizedDescription))
        }
        switch relay {
        case .hostOffline: return BotActionError("\(device) is offline.")
        case .notConnected: return BotActionError("Couldn't reach \(device).")
        case .timeout: return BotActionError("\(device) didn't respond.")
        case .notPaired(let message): return BotActionError(message)
        case .rpc(let message):
            let lower = message.lowercased()
            if lower.contains("method not found") || lower.contains("unknown method")
                || lower.contains("unsupported method")
            {
                return BotActionError("Update Cypher on \(device) to move this workspace there")
            }
            let cleaned = stripLead(message)
            if let (code, detail) = parseMigrationPrefix(cleaned) {
                return BotActionError(migrationMessage(code: code, detail: detail, device: device), migrationCode: code)
            }
            return BotActionError(sentence(message))
        }
    }

    /// Whether `error` is a `MigrateBot` offline-host refusal requiring
    /// explicit offline-takeover confirmation.
    static func isOfflineHostError(_ error: Error) -> Bool {
        (error as? BotActionError)?.isOfflineHostError == true
    }

    /// An engine error as a sentence: without the RPC layer's "bad params: "
    /// or "transport: " lead, capitalised.
    static func sentence(_ text: String) -> String {
        let text = stripLead(text)
        guard let first = text.first else { return "Something went wrong." }
        return first.uppercased() + text.dropFirst()
    }

    private static func stripLead(_ text: String) -> String {
        var text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        for lead in ["bad params: ", "transport: "] where text.hasPrefix(lead) {
            text.removeFirst(lead.count)
        }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func parseMigrationPrefix(_ text: String) -> (MigrateBotErrorCode, String)? {
        for code in MigrateBotErrorCode.allCases {
            if text == code.rawValue { return (code, "") }
            let prefix = "\(code.rawValue):"
            if text.hasPrefix(prefix) {
                let detail = text.dropFirst(prefix.count).trimmingCharacters(in: .whitespacesAndNewlines)
                return (code, detail)
            }
        }
        return nil
    }

    private static func migrationMessage(code: MigrateBotErrorCode, detail: String, device: String) -> String {
        if code == .e2eRequiresPaired {
            if detail.isEmpty || detail.lowercased().hasPrefix("this chat is end-to-end encrypted") {
                return "This workspace is end-to-end encrypted; pair this device with \(device) to move it."
            }
            return sentence(detail)
        }
        if !detail.isEmpty { return sentence(detail) }
        switch code {
        case .offlineHost:
            return
                "The current host device is offline. Confirm offline takeover to move this workspace to \(device) anyway."
        case .busy:
            return "Wait for active workspace turns, plans, or routines to finish before moving it."
        case .e2eLocked:
            return
                "This workspace is end-to-end encrypted; unlock encryption on \(device) before moving it there."
        case .e2eConverting:
            return "This workspace is currently being encrypted; wait for encryption to finish before moving it."
        case .alreadyHost:
            return "This workspace is already hosted on \(device)."
        case .notFound:
            return "This workspace no longer exists."
        case .e2eRequiresPaired:
            return "This workspace is end-to-end encrypted; pair this device with \(device) to move it."
        }
    }
}

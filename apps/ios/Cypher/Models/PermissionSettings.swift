// A device's permission settings, as Settings → Permissions edits them
// (crates/engine/src/pi/permissions.rs `PiPermissionSnapshot` /
// `PiPermissionSettings`, read and written through the relay's
// GetPiPermissionSettings / SetPiPermissionSettings).

import Foundation

/// What a device's engine reports: its settings, whether it can sandbox,
/// and whether its `permissions.json` failed to parse.
struct PermissionSnapshot: Decodable, Equatable, Sendable {
    var settings: PermissionSettings
    var status: Status
    var unreadable: Bool

    struct Status: Decodable, Equatable, Sendable {
        /// The active Runtime ships the extension.
        var installed: Bool
        /// Landstrip works there; without it the extension stands down.
        var sandboxAvailable: Bool
        var implementation: String?
        var error: String?
        /// The last review found no working reviewing model: what Settings says (engine
        /// `PiPermissionStatus.reviewer`). Absent from older engines.
        var reviewer: String? = nil
        /// Why the sandbox is unavailable on that device, read from its host's facts, and the one
        /// command that fixes it when a scoped fix exists (engine `PiPermissionStatus.problem`,
        /// protocol/vectors/sandbox-host-v1.json). Absent from older engines.
        var problem: SandboxProblem? = nil

        /// The unavailable status's detail: the host's reason when the engine read one, else
        /// Landstrip's own error (settings/permissions.rs `unavailable_detail`).
        var unavailableDetail: String {
            "\(problem?.why ?? error ?? "The OS sandbox does not work here.")\(SandboxFixText.suffix)"
        }
    }

    struct SandboxProblem: Decodable, Equatable, Sendable {
        /// `userns-apparmor` | `userns-disabled` | `userns-blocked` | `landlock` | `other`.
        var reason: String
        var why: String
        /// One line to paste in a terminal on that device (needs sudo once), scoped to Landstrip.
        var command: String?
        /// The sysctl that turns user namespaces on for the whole system where it turns them off
        /// (`userns-disabled`); its own field, so builds that only know `command` show nothing.
        var systemCommand: String? = nil

        /// What Settings offers (settings/permissions.rs `sandbox_fix_lines`): the scoped command
        /// under its lead, else the system-wide one under the lead that says it is system-wide.
        var fix: (lead: String, command: String)? {
            if let command { return (SandboxFixText.fixLead, command) }
            if let systemCommand { return (SandboxFixText.fixLeadSystem, systemCommand) }
            return nil
        }
    }
}

/// What Settings → Permissions says with the sandbox unavailable, word for word the desktop's
/// (protocol/vectors/sandbox-host-v1.json `display`).
enum SandboxFixText {
    static let suffix = " Commands and file tools run without restrictions."
    static let fixLead =
        "Run this once in a terminal (it needs sudo). It lets only Cypher's Landstrip use user namespaces; the restriction stays on for everything else."
    /// Above a system-wide command (`userns-disabled`).
    static let fixLeadSystem =
        "This changes a setting for the whole system: user namespaces go on for every program on this computer, not only Cypher's sandbox. If that is acceptable here, run this once in a terminal (it needs sudo)."
    static let copy = "Copy command"
    static let recheck = "Check again"
    static let recheckNote = "Chats started after Check again shows control on are sandboxed."
}

/// The settings, kept as the engine sent them: a save sends every field back
/// (the engine replaces the whole object), so the ones this version of the
/// app does not know must survive it. Typed views cover what the page edits.
struct PermissionSettings: Codable, Equatable, Sendable {
    var raw: [String: JSONValue]

    init(raw: [String: JSONValue]) {
        self.raw = raw
    }

    init(from decoder: Decoder) throws {
        raw = try [String: JSONValue](from: decoder)
    }

    func encode(to encoder: Encoder) throws {
        try raw.encode(to: encoder)
    }

    /// The approval keys the page shows, in its order (`PermissionApprovals`).
    static let approvalKeys = [
        "escalate", "externalWrite", "protectedWrite", "sensitiveRead", "sensitiveWrite", "network", "tools",
    ]

    /// The master switch: on unless turned off (only a boolean `false` is off;
    /// `protocol/vectors/permission-control-v1.json`, the engine's `control_enabled`).
    var enabled: Bool {
        get { raw["enabled"].flatMap(\.boolValue) ?? true }
        set { raw["enabled"] = .bool(newValue) }
    }

    /// `deny`, `ask` or `assisted`; the model first unless set (the
    /// engine's `PermissionApprovals` default).
    func approval(_ key: String) -> String {
        raw["approval"]?.objectValue?[key]?.stringValue ?? "assisted"
    }

    mutating func setApproval(_ key: String, _ mode: String) {
        var approval = raw["approval"]?.objectValue ?? [:]
        approval[key] = .string(mode)
        raw["approval"] = .object(approval)
    }

    /// `provider/model` for the reviewing model; empty uses the chat's own.
    var judgeModel: String {
        get { raw["judgeModel"]?.stringValue ?? "" }
        set { raw["judgeModel"] = .string(newValue) }
    }

    /// `allow`, `elevate` or `deny`: the default for MCP and other extension tools.
    var toolsDefault: String {
        get { raw["toolsDefault"]?.stringValue ?? "allow" }
        set { raw["toolsDefault"] = .string(newValue) }
    }

    /// `open` or `filtered`.
    var networkMode: String {
        get { raw["networkMode"]?.stringValue ?? "open" }
        set { raw["networkMode"] = .string(newValue) }
    }

    /// Dev servers and tests on localhost.
    var localBinding: Bool {
        get { raw["localBinding"].flatMap(\.boolValue) ?? true }
        set { raw["localBinding"] = .bool(newValue) }
    }

    /// `sensitive`, `protected`, `writableSupport`, `unixSockets`, `allowDomains`.
    func list(_ key: String) -> [String] {
        raw[key]?.arrayValue?.compactMap(\.stringValue) ?? []
    }

    mutating func setList(_ key: String, _ items: [String]) {
        raw[key] = .array(items.map(JSONValue.string))
    }

    /// An "always allow" rule: a path (its subtree), `tool:<name>` or `net:<domain>`.
    struct Rule: Equatable {
        var capability: String
        var path: String
    }

    var rules: [Rule] {
        (raw["rules"]?.arrayValue ?? []).compactMap { value in
            guard let rule = value.objectValue, let path = rule["path"]?.stringValue else { return nil }
            return Rule(capability: rule["capability"]?.stringValue ?? "read", path: path)
        }
    }

    mutating func removeRule(at index: Int) {
        guard var list = raw["rules"]?.arrayValue, list.indices.contains(index) else { return }
        list.remove(at: index)
        raw["rules"] = .array(list)
    }

    /// A command rule (`pi-runtime/policy/commands.ts`): matching commands
    /// run outside the sandbox (`allow`), ask first, or never run.
    struct CommandRule: Equatable {
        var pattern: [String]
        var decision: String
        var label: String?
        var pinned: Bool

        /// The pattern as people read it: `**` reads as `…`.
        var text: String {
            pattern.map { word in
                if word == "**" { return "…" }
                return word.contains(where: { $0 == " " || $0 == "\t" || $0 == "'" || $0 == "\"" })
                    ? "\"\(word)\"" : word
            }
            .joined(separator: " ")
        }
    }

    var commands: [CommandRule] {
        (raw["commands"]?.arrayValue ?? []).compactMap { value in
            guard let rule = value.objectValue,
                let pattern = rule["match"]?.arrayValue?.compactMap(\.stringValue), !pattern.isEmpty
            else { return nil }
            return CommandRule(
                pattern: pattern, decision: rule["decision"]?.stringValue ?? "ask",
                label: rule["label"]?.stringValue, pinned: rule["sha256"]?.stringValue != nil)
        }
    }

    mutating func removeCommand(at index: Int) {
        guard var list = raw["commands"]?.arrayValue, list.indices.contains(index) else { return }
        list.remove(at: index)
        raw["commands"] = .array(list)
    }

    /// The settings as relay params.
    func params() throws -> [String: Any] {
        let data = try JSONEncoder().encode(self)
        return (try JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
    }
}

extension JSONValue {
    var arrayValue: [JSONValue]? {
        if case .array(let value) = self { return value }
        return nil
    }
}

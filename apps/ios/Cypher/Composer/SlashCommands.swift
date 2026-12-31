// Slash command menu — the desktop composer's `/` menu (slash_menu.rs, the
// grouping and glyphs of settings/commands.rs, composer.rs
// render_slash_popup) as a list above the phone's composer. Commands come
// from the chat's host (`ListCommands`), and what they control from its Pi
// session (`PiSessionModes`), both relay-forwardable. Picking a row only
// rewrites the draft. A slash command is sent as ordinary Run text — the
// host's engine routes it (docs/design/commands.md §2.6): it answers its
// own commands and greyed ones itself and hands the rest to the runtime.
//
// A host with the engine's command table (`ListCommands {table: 1}`) sends
// every row with its group, glyph, choices and whether the chat's runtime
// can run it; `SlashMenu.sections` lists them by the phone's rule in
// protocol/vectors/commands-v1.json `render`. An older host's list keeps
// the rules below that read names.

import SwiftUI

/// proto agent.rs `SlashCommand`. The fields after `inputHint` come from the
/// engine's command table (docs/design/commands.md §2.4) and are absent in
/// an older host's list.
struct SlashCommand: Hashable, Decodable {
    var name: String
    var description: String?
    var inputHint: String?
    /// `cypher`, `runtime`, `custom` or `private`; nil from an older host.
    var kind: String? = nil
    /// Why the chat's runtime can't run it: greyed with this reason.
    var unavailable: String? = nil
    var choices: [SlashCommandChoice]? = nil
    /// The table's group key (`conversation`, `agentModes`, …).
    var group: String? = nil
    /// A glyph key (`flag`, `bolt`, …).
    var icon: String? = nil
    var badge: String? = nil
    var shownByDefault: Bool? = nil
    /// Where it runs (`engine`, `shared`, `client`, `pi:…`, `claude:…`).
    var run: String? = nil
    /// A custom command of one project (docs/design/commands.md §5.3): only in
    /// that project's chats, where it hides the owner's row of the same name.
    var spaceId: String? = nil

    /// What the command does, "description · <hint>" or whichever exists
    /// (composer.rs render_slash_popup) — the menu row's VoiceOver hint.
    var detail: String? {
        let description = self.description.flatMap { $0.isEmpty ? nil : $0 }
        let hint = inputHint.flatMap { $0.isEmpty ? nil : "<\($0)>" }
        let parts = [description, hint].compactMap { $0 }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    var isPrivate: Bool { kind == "private" }
    /// The owner's own command (§5): always listed where it is offered.
    var isCustom: Bool { kind == "custom" }
}

/// proto agent.rs `CommandChoice`.
struct SlashCommandChoice: Hashable, Decodable {
    var value: String
    var label: String?
    var description: String?
    var takesText: Bool?
}

/// settings/commands.rs `CommandGroup`: what a command is for, in menu order.
enum SlashCommandGroup: CaseIterable {
    case conversation, agentModes, subagents, skills, yours, other, settingsShortcuts

    /// The command table's group key; nil for one this build doesn't know.
    init?(key: String) {
        switch key {
        case "conversation": self = .conversation
        case "agentModes": self = .agentModes
        case "subagents": self = .subagents
        case "skills": self = .skills
        case "yours": self = .yours
        case "other": self = .other
        case "settingsShortcuts": self = .settingsShortcuts
        default: return nil
        }
    }

    var title: String {
        switch self {
        case .conversation: return "Conversation"
        case .agentModes: return "Agent modes"
        case .subagents: return "Subagents"
        case .skills: return "Skills"
        case .yours: return "Your commands"
        case .other: return "Other"
        case .settingsShortcuts: return "Settings shortcuts"
        }
    }
}

/// crates/engine/src/pi/session_modes.rs `PiSessionModes`: the Pi plugins' per-chat switches,
/// which they keep only in the chat's Pi session file, so the chat's host
/// reads them there.
struct PiSessionModes: Decodable, Equatable {
    struct Goal: Decodable, Equatable {
        /// pi-goal's status: `active`, `paused`, `blocked`, `usage_limited`,
        /// `budget_limited` or `complete`.
        var status: String
        var text: String
    }

    var fast = false
    var codemode = true
    var orchestrate = false
    /// The chat's goal, unless none was set or it was cleared.
    var goal: Goal?
    /// The live session explainer (`/explain`).
    var explain = false

    init(
        fast: Bool = false, codemode: Bool = true, orchestrate: Bool = false, goal: Goal? = nil,
        explain: Bool = false
    ) {
        self.fast = fast
        self.codemode = codemode
        self.orchestrate = orchestrate
        self.goal = goal
        self.explain = explain
    }

    private enum CodingKeys: String, CodingKey { case fast, codemode, orchestrate, goal, explain }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        fast = try c.decodeIfPresent(Bool.self, forKey: .fast) ?? false
        // Engines from before the Scripts switch send none, which reads as on.
        codemode = try c.decodeIfPresent(Bool.self, forKey: .codemode) ?? true
        orchestrate = try c.decodeIfPresent(Bool.self, forKey: .orchestrate) ?? false
        goal = try c.decodeIfPresent(Goal.self, forKey: .goal)
        // Engines from before `/explain` send none: off.
        explain = try c.decodeIfPresent(Bool.self, forKey: .explain) ?? false
    }
}

/// slash_menu.rs `Choice`: one named choice of a command, what gets typed
/// after it. `takesText` choices need more typing after them.
struct SlashChoice: Hashable {
    var value: String
    var description: String
    var takesText = false
    /// The row's name when it differs from what gets typed (a permission
    /// level reads "Full access", types `full`).
    var title: String? = nil
}

/// pickers/pure.rs `PermissionLevel`: a level a chat can run at, as
/// `/permissions` offers it. `sandbox` is the chat config's value.
struct PermissionLevel: Equatable {
    var sandbox: String
    /// What `/permissions <value>` takes.
    var value: String
    var label: String
    var description: String

    /// Strictest first; Edit project is the default.
    static let all = [
        PermissionLevel(
            sandbox: "read-only", value: "ask", label: "Ask before edits",
            description: "Reads freely; every change needs your OK"),
        PermissionLevel(
            sandbox: "workspace-write", value: "project", label: "Edit project",
            description: "Edits this project; asks before touching anything else"),
        PermissionLevel(
            sandbox: "danger-full-access", value: "full", label: "Full access",
            description: "No checks and no sandbox"),
    ]

    static let fullAccess = "danger-full-access"

    /// Whether it allows more than `other` (agent.rs `above`).
    func isAbove(_ other: PermissionLevel) -> Bool {
        let rank = { (level: PermissionLevel) in Self.all.firstIndex(of: level) ?? 1 }
        return rank(self) > rank(other)
    }

    /// The level a chat runs at; an unknown value reads as the default.
    static func of(sandbox: String?) -> PermissionLevel {
        all.first { $0.sandbox == sandbox } ?? all[1]
    }

    /// slash_menu.rs `permission_for`: a typed level, by value or label.
    static func named(_ text: String) -> PermissionLevel? {
        let text = text.trimmingCharacters(in: .whitespaces).lowercased()
        // The level's name before Workspaces meant something else.
        if text == "workspace" { return all[1] }
        return all.first { $0.value == text || $0.label.lowercased() == text }
    }
}

/// slash_menu.rs `Badge`: what a command's row says about what it controls.
struct SlashBadge: Equatable {
    enum Tone: Equatable {
        /// Something is switched on or running.
        case on
        /// Switched off.
        case off
        /// A plain reading.
        case neutral
        /// A reading worth acting on (a nearly full context).
        case warning
    }

    var label: String
    var tone: Tone
}

/// slash_menu.rs `Facts`: what the menu knows about the current chat.
struct SlashFacts {
    /// The Pi plugins' switches; nil until the host answered (or for a side
    /// chat, which has none of its own).
    var modes: PiSessionModes?
    /// The chat's permission level (its config's `sandbox`); nil for a side
    /// chat, which runs at its parent's.
    var permission: String?
    var context: ContextUsage?
    var runningSubagents = 0
}

/// Which list the menu shows: the commands, or one command's choices.
enum SlashLevel: Equatable {
    case commands(query: String)
    case choices(command: String, query: String)
}

/// One heading's commands, in menu order.
struct SlashSection: Equatable {
    var group: SlashCommandGroup
    var commands: [SlashCommand]
}

enum SlashMenu {
    /// settings/commands.rs `SHOWN_BY_DEFAULT`: the commands whose row says
    /// what is in effect. The desktop shows any other command only once it is
    /// turned on in Settings → Commands; the phone has no such page, so a
    /// typed name finds the host's other commands too (`sections`).
    static let shownByDefault = [
        "permissions", "compact", "usage", "goal", "fast", "scripts", "orchestrate", "subagent-status",
        "explain",
    ]

    /// slash_menu.rs `PERMISSIONS`: the composer's own command. Picking a
    /// level (or sending `/permissions <level>`) sets the chat's level; it
    /// never reaches the agent.
    static let permissions = "permissions"

    static let permissionsCommand = SlashCommand(
        name: permissions, description: "What the agent may do without asking in this chat")

    /// slash_menu.rs `Action::FastMode`: a native Claude chat's own `/fast`.
    /// Picking it switches the chat's Fast mode on its host
    /// (`SetChatFastMode`) and types nothing; a Pi chat's `/fast` is its
    /// plugin's command, sent as a prompt.
    static let fast = "fast"

    static let fastCommand = SlashCommand(name: fast, description: "Faster output on this chat's model")

    /// The commands the menu lists: the composer's own `/permissions` first
    /// (it leads Agent modes) and a native chat's own `/fast`, then the
    /// host's.
    static func withComposerCommands(
        _ commands: [SlashCommand], permissions: Bool, fastMode: Bool = false
    ) -> [SlashCommand] {
        // The table has `/permissions` and `/fast` as rows of its own.
        if isTable(commands) { return commands }
        var own: [SlashCommand] = []
        if permissions { own.append(permissionsCommand) }
        if fastMode { own.append(fastCommand) }
        let names = Set(own.map(\.name))
        return own + commands.filter { !names.contains($0.name) }
    }

    /// `/permissions <level>` typed whole: the level, nil for a word that
    /// names none (`.some(nil)`), or nil when the text is something else.
    static func typedPermission(_ text: String) -> PermissionLevel?? {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard text.hasPrefix("/\(permissions)") else { return nil }
        let rest = text.dropFirst(permissions.count + 1)
        guard rest.isEmpty || rest.first?.isWhitespace == true else { return nil }
        return .some(PermissionLevel.named(String(rest)))
    }

    /// The filter text while the draft is a bare `/token`: the menu belongs
    /// to the command name only, so it closes at the first whitespace (the
    /// arguments) or a second `/` (a typed path, not a command). The phone's
    /// approximation of the desktop's caret-in-first-token rule.
    static func query(in draft: String) -> String? {
        guard draft.hasPrefix("/") else { return nil }
        let rest = draft.dropFirst()
        guard !rest.contains(where: \.isWhitespace), !rest.contains("/") else { return nil }
        return String(rest)
    }

    /// slash_menu.rs `choice_token` with the caret at the end: `/command
    /// partial`, at most one word after the command and nothing after that.
    /// `prefix` is the draft up to that word.
    static func choiceToken(in draft: String) -> (command: String, query: String, prefix: String)? {
        guard draft.hasPrefix("/"), let commandEnd = draft.firstIndex(where: \.isWhitespace) else { return nil }
        let command = draft[draft.index(after: draft.startIndex)..<commandEnd]
        guard !command.isEmpty, !command.contains("/") else { return nil }
        // The argument starts after the spaces; a line break ends the command.
        let argument = draft[commandEnd...].drop(while: { $0 == " " })
        guard argument.startIndex > commandEnd, !argument.contains(where: \.isWhitespace) else { return nil }
        return (String(command), String(argument), String(draft[..<argument.startIndex]))
    }

    /// The list for `draft`, or nil when the menu is closed. A command's
    /// choices open once it is typed with a space (or picked), if the host
    /// offers it; typing a word no choice starts with (a goal's text) closes
    /// the menu.
    static func level(in draft: String, commands: [SlashCommand]) -> SlashLevel? {
        if let query = query(in: draft) { return .commands(query: query) }
        guard let token = choiceToken(in: draft),
            commands.contains(where: { $0.name == token.command && enabled($0) }),
            !choiceRows(command: token.command, query: token.query, commands: commands).isEmpty
        else { return nil }
        return .choices(command: token.command, query: token.query)
    }

    /// Whether `commands` is the engine's command table (every row says
    /// whose it is) rather than an older host's list.
    static func isTable(_ commands: [SlashCommand]) -> Bool {
        commands.contains { $0.kind != nil }
    }

    /// What a client page's row says on the phone (commands-v1.json): it
    /// opens a desktop page.
    static let opensOnTheDesktop = "Opens on the desktop"

    /// Whether the phone can run `command`: not greyed by the host, and not
    /// a desktop page (`run: client` outside Settings shortcuts).
    static func enabled(_ command: SlashCommand) -> Bool {
        command.unavailable == nil && !(command.run == "client" && command.group != "settingsShortcuts")
    }

    /// The row's line: the reason it is greyed, else what it does.
    static func detail(_ command: SlashCommand) -> String? {
        if let reason = command.unavailable { return reason }
        if !enabled(command) { return opensOnTheDesktop }
        return command.detail
    }

    /// A command's group: the table's, else by its name.
    static func group(of command: SlashCommand) -> SlashCommandGroup {
        command.group.flatMap(SlashCommandGroup.init(key:)) ?? placement(command.name).group
    }

    /// settings/commands.rs `placement`: the command's group, and whether it
    /// only configures what a desktop Settings page already covers.
    static func placement(_ name: String) -> (group: SlashCommandGroup, advanced: Bool) {
        let name = name.lowercased()
        switch name {
        case "compact", "usage", "export-html", "explain": return (.conversation, false)
        case "permissions", "goal", "fast", "scripts", "orchestrate": return (.agentModes, false)
        case "subagent-config": return (.subagents, true)
        case "subagents": return (.subagents, false)
        case _ where name.hasPrefix("subagent-"): return (.subagents, false)
        case _ where name.hasPrefix("skill:"): return (.skills, false)
        case "provider", "login", "logout", "web-search-model", "mcp": return (.settingsShortcuts, true)
        case _
        where name.hasPrefix("mcp-") || name.hasPrefix("pi-mcp") || name.hasPrefix("newapi-")
            || name.hasPrefix("llama"):
            return (.settingsShortcuts, true)
        case _ where name.hasSuffix("-config"): return (.other, true)
        default: return (.other, false)
        }
    }

    /// settings/commands.rs `icon`: what the command acts on. Settings
    /// shortcuts never reach the phone's menu, so their glyphs aren't here.
    static func icon(for command: SlashCommand) -> LineIcon {
        command.icon.flatMap(icon(key:)) ?? icon(for: command.name)
    }

    /// The glyph for a command table icon key; nil for one the phone has no
    /// glyph for (Settings shortcuts' never reach its menu).
    static func icon(key: String) -> LineIcon? {
        switch key {
        case "shieldCheck": return .shieldCheck
        case "foldVertical": return .foldVertical
        case "archiveUp": return .archiveUp
        case "document": return .document
        case "flag": return .flag
        case "bolt": return .bolt
        case "code": return .code
        case "hierarchy": return .hierarchy
        case "users": return .users
        case "pulse": return .pulse
        case "restart": return .restart
        case "book": return .book
        case "command": return .command
        default: return nil
        }
    }

    static func icon(for name: String) -> LineIcon {
        let name = name.lowercased()
        switch name {
        case "permissions": return .shieldCheck
        case "compact": return .foldVertical
        case "usage": return .pulse
        case "export-html": return .archiveUp
        case "explain": return .document
        case "goal": return .flag
        case "fast": return .bolt
        case "scripts": return .code
        case "orchestrate": return .hierarchy
        case "subagents": return .users
        case "subagent-status": return .pulse
        case "subagent-retry": return .restart
        case "memory": return .book
        case _ where name.hasPrefix("skill:"): return .book
        default: return .command
        }
    }

    /// slash_menu.rs `choices`: the table row's choices, else (an older
    /// host) the phone's own copies.
    static func choices(for command: String, in commands: [SlashCommand]) -> [SlashChoice] {
        guard isTable(commands) else { return choices(for: command) }
        return commands.first { $0.name == command }?.choices?.map {
            SlashChoice(
                value: $0.value, description: $0.description ?? "", takesText: $0.takesText ?? false,
                title: $0.label)
        } ?? []
    }

    /// The phone's copies of an older host's choices. (`/provider add` opens
    /// desktop Settings, and settings shortcuts never reach the phone's menu.)
    static func choices(for command: String) -> [SlashChoice] {
        switch command {
        case permissions:
            return PermissionLevel.all.map {
                SlashChoice(value: $0.value, description: $0.description, title: $0.label)
            }
        case "orchestrate":
            return [
                SlashChoice(value: "on", description: "Let the main agent delegate to subagents"),
                SlashChoice(value: "off", description: "Use subagents only when asked"),
                SlashChoice(value: "status", description: "Show the current setting"),
            ]
        case "explain":
            // The app's `/explain`; anything else typed after it is the focus.
            return [
                SlashChoice(value: "on", description: "Write the explainer now and keep it up to date"),
                SlashChoice(value: "off", description: "Stop updating the explainer"),
                SlashChoice(value: "status", description: "Show whether the explainer is on"),
            ]
        case "goal":
            // pi-goal's own completions and wording.
            return [
                SlashChoice(value: "status", description: "Show the current goal"),
                SlashChoice(value: "pause", description: "Pause the active goal"),
                SlashChoice(value: "resume", description: "Resume a stopped or budget-limited goal"),
                SlashChoice(value: "clear", description: "Clear the current goal"),
                SlashChoice(value: "edit", description: "Edit the current goal objective", takesText: true),
            ]
        default:
            return []
        }
    }

    /// slash_menu.rs `command_level`: the commands that match `query`, under
    /// their group's heading in group order, the best matches first within a
    /// group (the host's order with nothing typed). With nothing typed only
    /// `shownByDefault` is listed; a typed name also finds the host's other
    /// commands, except the ones that configure desktop Settings.
    static func sections(_ commands: [SlashCommand], query: String, spaceId: String? = nil) -> [SlashSection] {
        let needle = query.trimmingCharacters(in: .whitespaces).lowercased()
        if isTable(commands) { return tableSections(commands, needle: needle, spaceId: spaceId) }
        let ranked = commands.enumerated().compactMap { ix, command -> (rank: Int, ix: Int, command: SlashCommand)? in
            guard !placement(command.name).advanced,
                !needle.isEmpty || shownByDefault.contains(command.name)
            else { return nil }
            let name = command.name.lowercased()
            if needle.isEmpty { return (1, ix, command) }
            if name.hasPrefix(needle) { return (0, ix, command) }
            return name.contains(needle) ? (1, ix, command) : nil
        }
        .sorted { ($0.rank, $0.ix) < ($1.rank, $1.ix) }
        .map(\.command)
        return SlashCommandGroup.allCases.compactMap { group in
            let members = ranked.filter { placement($0.name).group == group }
            return members.isEmpty ? nil : SlashSection(group: group, commands: members)
        }
    }

    /// The phone's rule over the engine's command table (commands-v1.json
    /// `render`, platform `ios`): with nothing typed the rows shown by
    /// default; a typed name finds every row it matches, the runtime's own
    /// (`private`) ones included; Settings shortcuts never. Grouped by the
    /// table's groups, prefix matches first, then table order.
    private static func tableSections(_ commands: [SlashCommand], needle: String, spaceId: String?) -> [SlashSection] {
        let ranked = commands.enumerated().compactMap { ix, command -> (rank: Int, ix: Int, command: SlashCommand)? in
            guard group(of: command) != .settingsShortcuts else { return nil }
            if command.isCustom, !customOffered(command, in: commands, spaceId: spaceId) { return nil }
            if needle.isEmpty {
                return (command.shownByDefault == true || command.isCustom) && !command.isPrivate
                    ? (1, ix, command) : nil
            }
            let name = command.name.lowercased()
            if name.hasPrefix(needle) { return (0, ix, command) }
            return name.contains(needle) ? (1, ix, command) : nil
        }
        .sorted { ($0.rank, $0.ix) < ($1.rank, $1.ix) }
        .map(\.command)
        return SlashCommandGroup.allCases.compactMap { group in
            let members = ranked.filter { Self.group(of: $0) == group }
            return members.isEmpty ? nil : SlashSection(group: group, commands: members)
        }
    }

    /// slash_menu.rs `custom_offered`: a project's custom command only in that
    /// project's chats, where it hides the owner's own row of the same name.
    static func customOffered(_ command: SlashCommand, in commands: [SlashCommand], spaceId: String?) -> Bool {
        if let own = command.spaceId { return own == spaceId }
        return !commands.contains {
            $0.isCustom && $0.name == command.name && $0.spaceId != nil && $0.spaceId == spaceId
        }
    }

    /// slash_menu.rs `choice_level`: the choices of `command` that start with
    /// `query`.
    static func choiceRows(command: String, query: String, commands: [SlashCommand] = []) -> [SlashChoice] {
        let query = query.lowercased()
        return choices(for: command, in: commands).filter {
            $0.value.hasPrefix(query) || ($0.title?.lowercased().hasPrefix(query) ?? false)
        }
    }

    /// The draft after picking `command`: the token becomes `/name `, ready
    /// for arguments (or the command's choices). Nothing is sent.
    static func accept(_ command: SlashCommand) -> String {
        "/\(command.name) "
    }

    /// The draft after picking `choice`: the word after the command becomes
    /// the choice, and a space ends it. Nothing is sent.
    static func accept(_ choice: SlashChoice, in draft: String) -> String {
        guard let token = choiceToken(in: draft) else { return draft }
        return token.prefix + choice.value + " "
    }

    /// Context use at or above this share warns (slash_menu.rs
    /// CONTEXT_WARNING).
    static let contextWarning = 0.8

    /// slash_menu.rs `command_badge`.
    static func badge(for command: String, facts: SlashFacts) -> SlashBadge? {
        func onOff(_ on: Bool) -> SlashBadge {
            on ? SlashBadge(label: "On", tone: .on) : SlashBadge(label: "Off", tone: .off)
        }
        switch command {
        case permissions:
            return facts.permission.map {
                let level = PermissionLevel.of(sandbox: $0)
                return SlashBadge(
                    label: level.label, tone: level.sandbox == PermissionLevel.fullAccess ? .warning : .neutral)
            }
        case "fast": return facts.modes.map { onOff($0.fast) }
        case "scripts": return facts.modes.map { onOff($0.codemode) }
        case "orchestrate": return facts.modes.map { onOff($0.orchestrate) }
        case "explain": return facts.modes.map { onOff($0.explain) }
        case "goal":
            guard let goal = facts.modes?.goal else { return nil }
            return SlashBadge(label: goalStatus(goal.status), tone: goal.status == "active" ? .on : .neutral)
        case "compact":
            guard let usage = facts.context, usage.size > 0 else { return nil }
            return SlashBadge(
                label: "\(Int((usage.fraction * 100).rounded()))% used",
                tone: usage.fraction >= contextWarning ? .warning : .neutral)
        case "subagent-status":
            guard facts.runningSubagents > 0 else { return nil }
            return SlashBadge(label: "\(facts.runningSubagents) running", tone: .on)
        default:
            return nil
        }
    }

    /// slash_menu.rs `choice_in_effect`: the check on a choice's row.
    static func choiceInEffect(_ choice: SlashChoice, of command: String, facts: SlashFacts) -> Bool {
        if command == permissions {
            return facts.permission.map { PermissionLevel.of(sandbox: $0).value == choice.value } ?? false
        }
        guard let modes = facts.modes else { return false }
        switch command {
        case "orchestrate": return choice.value == (modes.orchestrate ? "on" : "off")
        case "explain": return choice.value == (modes.explain ? "on" : "off")
        case "fast": return choice.value == (modes.fast ? "on" : "off")
        case "scripts": return choice.value == (modes.codemode ? "on" : "off")
        default: return false
        }
    }

    /// slash_menu.rs `choice_summary`: the line above a command's choices,
    /// what is in effect now.
    static func choiceSummary(of command: String, facts: SlashFacts) -> String? {
        if command == permissions {
            return facts.permission.map { "Now: \(PermissionLevel.of(sandbox: $0).label)" }
        }
        guard let modes = facts.modes else { return nil }
        switch command {
        case "orchestrate":
            return "Adaptive orchestration is \(modes.orchestrate ? "on" : "off")"
        case "explain":
            return modes.explain
                ? "The session explainer is on and follows the chat" : "The session explainer is off"
        case "fast":
            return "Fast mode is \(modes.fast ? "on" : "off")"
        case "scripts":
            return "Scripts are \(modes.codemode ? "on" : "off")"
        case "goal":
            guard let goal = modes.goal else { return "No goal yet. Type one to start it." }
            return "\(goalStatus(goal.status)): \(goal.text)"
        default:
            return nil
        }
    }

    /// pi-goal's status in words.
    static func goalStatus(_ status: String) -> String {
        switch status {
        case "active": return "Running"
        case "paused": return "Paused"
        case "blocked": return "Blocked"
        case "usage_limited": return "Usage limit"
        case "budget_limited": return "Budget limit"
        case "complete": return "Done"
        default: return status.replacingOccurrences(of: "_", with: " ")
        }
    }

    /// composer.rs `slash_error_message`, for relay failures.
    static func errorMessage(_ error: Error) -> String {
        if case RelayError.rpc(let message) = error, message.lowercased().contains("unknown method") {
            return "The session's device runs an older Cypher — update it to list commands"
        }
        switch error as? RelayError {
        case .notConnected, .hostOffline, .timeout:
            return "The session's device is unreachable"
        default:
            return "Couldn't load this agent's commands"
        }
    }
}

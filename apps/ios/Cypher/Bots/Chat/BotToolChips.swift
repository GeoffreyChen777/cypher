// A workspace's own tools as its transcript names them (crates/proto/src/
// view/tool_chips.rs `bot_tool_kind`, `bot_chip_detail`): the label, icon and
// summary group are the tool catalogue's (ToolCatalogue.swift); the detail
// is composed here. The doc drops a workspace tool's input, so a chip's
// detail is usually empty; whatever fields a call does carry are used.

import Foundation

/// A workspace tool (and the memory tool every run gets), by what it does.
enum BotToolKind: Hashable, CaseIterable {
    case listProjects, listSessions, sessionActivity, searchSessions, readSession, projectGit
    case proposePlan, delegateWork, listWork, getWork, stopWork, createWorktree, startSession, waitForSession
    case answerSession, steerSession, stopSession, updateStep, finishWork
    case listRoutines, saveRoutine, runRoutine, deleteRoutine, saveProjectTask, listActivity
    case listShortcuts, saveShortcut, deleteShortcut, listConnections, askBot
    /// The owner's decisions and a topic's close pass
    /// (docs/design/workspace-segments.md §6, §7.4).
    case recordDecision, listDecisions, finishTopic
    /// `memory` by its command; `memory` while the command is unknown (the
    /// doc keeps none) or one this build does not name.
    case readMemory, searchMemory, createMemory, updateMemory, deleteMemory, renameMemory, memory
    case searchHistory, readHistory

    /// The tool `name` is, with its `memory` command when known. Cypher's
    /// own MCP prefix names the same tool; another server's does not.
    init?(name rawName: String, command: String? = nil) {
        let split = ToolCatalogue.split(rawName)
        if split.viaMcp { return nil }
        let name = split.name
        switch name {
        case "list_projects": self = .listProjects
        case "list_sessions": self = .listSessions
        case "session_activity": self = .sessionActivity
        case "search_sessions": self = .searchSessions
        case "read_session": self = .readSession
        case "project_git": self = .projectGit
        case "propose_plan": self = .proposePlan
        case "delegate_work": self = .delegateWork
        case "list_work": self = .listWork
        case "get_work": self = .getWork
        case "stop_work": self = .stopWork
        case "create_worktree": self = .createWorktree
        case "start_session": self = .startSession
        case "wait_for_session": self = .waitForSession
        case "answer_session": self = .answerSession
        case "steer_session": self = .steerSession
        case "stop_session": self = .stopSession
        case "update_step": self = .updateStep
        case "finish_work": self = .finishWork
        // `list_schedule` is its name from before routines were one kind.
        case "list_routines", "list_schedule": self = .listRoutines
        case "save_routine": self = .saveRoutine
        case "run_routine": self = .runRoutine
        case "delete_routine": self = .deleteRoutine
        case "list_activity": self = .listActivity
        case "save_project_task": self = .saveProjectTask
        case "list_shortcuts": self = .listShortcuts
        case "save_shortcut": self = .saveShortcut
        case "delete_shortcut": self = .deleteShortcut
        case "list_connections": self = .listConnections
        case "ask_bot": self = .askBot
        case "record_decision": self = .recordDecision
        case "list_decisions": self = .listDecisions
        case "finish_topic": self = .finishTopic
        case "memory":
            switch command {
            case "view": self = .readMemory
            case "search": self = .searchMemory
            case "create": self = .createMemory
            case "str_replace", "insert": self = .updateMemory
            case "delete": self = .deleteMemory
            case "rename": self = .renameMemory
            default: self = .memory
            }
        case "search_history": self = .searchHistory
        case "read_history": self = .readHistory
        default: return nil
        }
    }

    /// Whether the call acted (started, steered, stopped, wrote) rather than
    /// read.
    var acts: Bool {
        switch self {
        case .listProjects, .listSessions, .sessionActivity, .searchSessions, .readSession, .projectGit,
            .listWork, .getWork, .listRoutines, .listActivity, .listShortcuts, .listConnections, .listDecisions,
            .readMemory, .searchMemory, .memory, .searchHistory, .readHistory:
            return false
        default:
            return true
        }
    }

    /// A `memory` call, whatever its command.
    var isMemory: Bool {
        [.readMemory, .searchMemory, .createMemory, .updateMemory, .deleteMemory, .renameMemory, .memory]
            .contains(self)
    }

    /// The chip's detail (its label is the catalogue's). `arg` reads one of
    /// the call's input fields; `sinceHours` its `since_hours`.
    func chipDetail(arg rawArg: (String) -> String?, sinceHours: Double? = nil) -> String {
        func arg(_ key: String) -> String? {
            rawArg(key).map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.flatMap { $0.isEmpty ? nil : $0 }
        }
        func inProject(_ text: String) -> String {
            guard let project = arg("project") else { return text }
            return text.isEmpty ? "in \(project)" : "\(text) in \(project)"
        }
        func quoted(_ key: String) -> String { arg(key).map { "\"\($0)\"" } ?? "" }
        // A memory path names its file: `/project/testing.md` reads as
        // `testing.md`.
        func file(_ key: String) -> String {
            guard let path = arg(key) else { return "" }
            let trimmed = path.hasSuffix("/") ? String(path.dropLast()) : path
            return trimmed.split(separator: "/").last.map(String.init) ?? trimmed
        }
        let since = sinceHours.flatMap { $0.isFinite && $0 > 0 ? $0 : nil }
        let last = { (hours: Double) -> String in
            if hours >= 48, hours.truncatingRemainder(dividingBy: 24) == 0 { return "last \(Int(hours / 24))d" }
            return "last \(Int(hours.rounded(.up)))h"
        }
        switch self {
        case .listProjects: return ""
        case .listSessions:
            var filters: [String] = []
            if arg("status") == "active" { filters.append("active") }
            if let since { filters.append(last(since)) }
            let text = filters.isEmpty && arg("project") == nil ? "all" : filters.joined(separator: ", ")
            return inProject(text)
        case .searchSessions: return inProject(quoted("query"))
        // The tool's default window is a day.
        case .sessionActivity: return inProject(last(min(since ?? 24, 336)))
        case .readSession: return arg("session_id") ?? ""
        case .projectGit: return arg("project") ?? ""
        case .proposePlan: return arg("title") ?? ""
        case .delegateWork: return inProject(arg("title") ?? "")
        case .listWork: return ""
        case .getWork: return arg("work_id") ?? ""
        case .stopWork: return ""
        case .createWorktree: return inProject(arg("branch") ?? "")
        case .startSession: return inProject(arg("title") ?? "")
        case .waitForSession: return arg("session_id") ?? ""
        case .answerSession: return arg("session_id") ?? ""
        case .steerSession: return arg("session_id") ?? ""
        case .stopSession: return arg("session_id") ?? ""
        case .updateStep: return arg("step") ?? ""
        case .finishWork: return arg("outcome") ?? ""
        case .listRoutines: return ""
        case .saveRoutine: return arg("name") ?? ""
        case .runRoutine: return ""
        case .deleteRoutine: return ""
        case .listActivity: return ""
        case .saveProjectTask: return inProject(arg("name") ?? "")
        case .listShortcuts: return ""
        case .saveShortcut: return arg("label") ?? ""
        case .deleteShortcut: return ""
        case .listConnections: return ""
        case .askBot: return arg("bot") ?? ""
        case .recordDecision: return arg("decision") ?? ""
        case .listDecisions: return quoted("query")
        case .finishTopic: return arg("title") ?? ""
        case .readMemory: return file("path")
        case .searchMemory: return quoted("query")
        case .createMemory: return file("path")
        case .updateMemory: return file("path")
        case .deleteMemory: return file("path")
        case .renameMemory:
            let (old, new) = (file("old_path"), file("new_path"))
            return old.isEmpty || new.isEmpty ? old + new : "\(old) → \(new)"
        case .memory: return file("path")
        case .searchHistory: return quoted("query")
        case .readHistory: return ""
        }
    }
}

extension RenderToolCall {
    /// The workspace tool this call is, when it is one.
    var botToolKind: BotToolKind? {
        guard tag == "unknown", let name = string("name") else { return nil }
        return BotToolKind(name: name, command: inputString("command") ?? string("command"))
    }

    /// A workspace tool's chip detail.
    var botChipDetail: String? {
        guard let kind = botToolKind else { return nil }
        var hours: Double? =
            (fields["since_hours"] as? Double) ?? (fields["since_hours"] as? Int64).map(Double.init)
        switch input["since_hours"] {
        case .double(let v): hours = v
        case .int(let v): hours = Double(v)
        default: break
        }
        return kind.chipDetail(arg: { inputString($0) ?? string($0) }, sinceHours: hours)
    }
}

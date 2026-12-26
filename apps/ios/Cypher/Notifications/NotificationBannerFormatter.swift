// Rich local formatting for foreground in-app notification banners.
// Decrypted titles, workspace names, plans, approvals, exchanges, routines,
// and ask context are resolved strictly on device from local `WorkspaceData`
// (never carried on APNs; docs/design/notifications.md).

import Foundation

enum NotificationBannerTone: Equatable, Sendable {
    case warning
    case danger
    case accent
    case success
    case neutral
}

struct NotificationBannerContent: Equatable, Sendable {
    let symbol: String
    let tone: NotificationBannerTone
    /// Line 1 semantic title (e.g. "High-risk approval needed").
    let title: String
    /// Line 1 project (`space.displayName`) or workspace (`bot.name`) name.
    let place: String?
    /// Line 2 decrypted local context, or concise semantic fallback if unhydrated.
    let detail: String
}

enum NotificationBannerFormatter {
    private static let detailMaxChars = 180

    @MainActor
    static func format(_ payload: PushPayload, data: (any WorkspaceData)?) -> NotificationBannerContent {
        let eventKind = payload.resolvedEventKind
        let sourceKind = payload.resolvedSourceKind
        let (symbol, tone) = icon(for: eventKind)
        let title = eventKind?.label ?? payload.legacyTitle
        let place = resolvePlace(payload: payload, data: data)
        let detail =
            resolveLocalDetail(payload: payload, eventKind: eventKind, data: data)
            ?? fallbackDetail(payload: payload, eventKind: eventKind, sourceKind: sourceKind)
        return NotificationBannerContent(
            symbol: symbol, tone: tone, title: title, place: place, detail: detail)
    }

    static func icon(for eventKind: NotificationEventKind?) -> (symbol: String, tone: NotificationBannerTone) {
        guard let eventKind else { return ("bell", .neutral) }
        switch eventKind {
        case .permissionWarning:
            return ("exclamationmark.shield.fill", .warning)
        case .permissionCommand, .permissionAccess, .permissionNetwork, .permissionTool:
            return ("checkmark.shield", .warning)
        case .question:
            return ("questionmark.circle", .warning)
        case .goalBlocked:
            return ("flag.fill", .warning)
        case .planProposed:
            return ("checklist", .warning)
        case .planCompleted:
            return ("checklist", .success)
        case .planStopped:
            return ("checklist", .neutral)
        case .botApproval:
            return ("hand.raised.circle", .warning)
        case .peerReview:
            return ("paperplane", .warning)
        case .sessionFailed, .subagentFailed, .topicFailed, .planFailed, .routineFailed:
            return ("exclamationmark.triangle.fill", .danger)
        case .reminder:
            return ("bell.fill", .accent)
        case .routineCompleted:
            return ("clock.badge.checkmark", .success)
        case .sessionCompleted, .subagentCompleted, .topicReplied:
            return ("checkmark.circle.fill", .success)
        }
    }

    @MainActor
    private static func resolvePlace(payload: PushPayload, data: (any WorkspaceData)?) -> String? {
        if let botId = payload.workspaceId {
            return data?.bot(id: botId).map { cleanInline($0.name) }.flatMap(nonEmpty)
        }
        if let space = data?.spaces.first(where: { $0.id == payload.projectId }),
            let name = nonEmpty(cleanInline(space.displayName))
        {
            return name
        }
        return payload.projectName.map(cleanInline).flatMap(nonEmpty)
    }

    @MainActor
    private static func resolveLocalDetail(
        payload: PushPayload,
        eventKind: NotificationEventKind?,
        data: (any WorkspaceData)?
    ) -> String? {
        guard let data else { return nil }
        if let botId = payload.workspaceId, let item = payload.item {
            switch item {
            case .plan(let workId):
                guard let work = data.botRecords.work.first(where: { $0.id == workId && $0.botId == botId })
                else { return nil }
                return eventKind == .planProposed ? formatPlanProposed(work) : formatPlanOutcome(work)
            case .approval(let approvalId):
                guard
                    let approval = data.botRecords.approvals.first(where: { $0.id == approvalId && $0.botId == botId })
                else { return nil }
                return formatApproval(approval, data: data)
            case .review(let exchangeId):
                guard
                    let exchange = data.botRecords.exchanges.first(where: { $0.id == exchangeId && $0.botId == botId })
                else { return nil }
                return formatReview(exchange, data: data)
            case .routine(let routineId):
                guard let routine = data.botRecords.routines.first(where: { $0.id == routineId && $0.botId == botId })
                else { return nil }
                return formatRoutine(routine, eventKind: eventKind)
            case .asking(let askingChatId):
                guard let askingChat = data.chat(id: askingChatId) else { return nil }
                let ask =
                    data.planQuestion(askingChatId).flatMap { data.sessions[$0.chatId]?.asking }
                    ?? data.sessions[askingChatId]?.asking
                let subject = askingSubject(for: askingChat, data: data)
                let subtitle = askDetail(eventKind: eventKind, ask: ask)
                return nonEmpty(joinDetail(subject: subject, detail: subtitle))
            }
        }

        let chat = data.chat(id: payload.chatId)
        let segmentTitle: String? = payload.workspaceId.flatMap { botId in
            data.topicSegment(chatId: payload.chatId, botId: botId)?.title
                .map(cleanInline)
                .flatMap(nonEmpty)
        }
        guard chat != nil || segmentTitle != nil else { return nil }

        let chatTitle = chat?.title.map(cleanInline).flatMap(nonEmpty)
        let subject: String
        if payload.workspaceId != nil {
            subject = segmentTitle ?? chatTitle ?? "Workspace chat"
        } else {
            subject = chatTitle ?? "New session"
        }

        let subtitle: String?
        if eventKind?.isActionRequired == true || payload.legacyKind == .input {
            let ask =
                data.planQuestion(payload.chatId).flatMap { data.sessions[$0.chatId]?.asking }
                ?? data.sessions[payload.chatId]?.asking
            subtitle = askDetail(eventKind: eventKind, ask: ask)
        } else if payload.legacyKind == .failed {
            subtitle = chat?.lastMessagePreview.map(cleanInline).flatMap(nonEmpty) ?? "Run ended with an error"
        } else {
            subtitle = chat?.lastMessagePreview.map(cleanInline).flatMap(nonEmpty)
        }
        return nonEmpty(joinDetail(subject: subject, detail: subtitle))
    }

    @MainActor
    private static func askingSubject(for chat: Chat, data: any WorkspaceData) -> String {
        let chatTitle = chat.title.map(cleanInline).flatMap(nonEmpty)
        if let startedBy = chat.startedBy {
            let workTitle =
                data.botRecords.startedBy(chatId: chat.id).map { cleanInline($0.work.title) }.flatMap(nonEmpty)
                ?? startedBy.workId.flatMap { id in data.botRecords.work.first { $0.id == id } }
                .map { cleanInline($0.title) }
                .flatMap(nonEmpty)
            switch (workTitle, chatTitle) {
            case (let work?, let session?) where work != session:
                return "\(work) › \(session)"
            case (let work?, _):
                return work
            case (nil, let session?):
                return session
            case (nil, nil):
                return "Plan session"
            }
        }
        if let thread = chat.botThread {
            switch thread {
            case .work(let workId):
                let workTitle = data.botRecords.work.first { $0.id == workId }.map { cleanInline($0.title) }
                    .flatMap(nonEmpty)
                return workTitle ?? chatTitle ?? "Plan"
            case .routine(let routineId), .routineSession(let routineId):
                let routineName = data.botRecords.routines.first { $0.id == routineId }.map { cleanInline($0.name) }
                    .flatMap(nonEmpty)
                return routineName ?? chatTitle ?? "Routine"
            default:
                break
            }
        }
        return chatTitle ?? "Session"
    }

    private static func askDetail(eventKind: NotificationEventKind?, ask: SessionAsk?) -> String {
        let askedBy = ask?.askedBy.map(cleanInline).flatMap(nonEmpty)
        if eventKind == .goalBlocked || ask?.goal != nil {
            if let goal = ask?.goal {
                if let reason = goal.reason.map(cleanInline).flatMap(nonEmpty) { return reason }
                if let objective = nonEmpty(cleanInline(goal.objective)) { return objective }
            }
            return "Goal needs your help to continue"
        }
        if eventKind?.isPermission == true || ask?.permission != nil {
            let noun: String
            switch ask?.permission {
            case "escalate": noun = "command execution"
            case "access": noun = "file access"
            case "network": noun = "network access"
            case "tool": noun = "tool access"
            default:
                switch eventKind {
                case .permissionCommand: noun = "command execution"
                case .permissionAccess: noun = "file access"
                case .permissionNetwork: noun = "network access"
                case .permissionTool: noun = "tool access"
                default: noun = "action"
                }
            }
            let highRisk = ask?.tone == "warning" || eventKind == .permissionWarning
            switch (askedBy, highRisk) {
            case (let agent?, true): return "\(agent) requested high-risk \(noun)"
            case (let agent?, false): return "\(agent) requested \(noun)"
            case (nil, true): return "High-risk \(noun) requires approval"
            case (nil, false): return "Waiting for \(noun) approval"
            }
        }
        if let agent = askedBy {
            return "\(agent) has a question"
        }
        return "Waiting on your reply"
    }

    private static func formatPlanProposed(_ work: BotWork) -> String {
        let subject = nonEmpty(cleanInline(work.title)) ?? "Proposed plan"
        let steps: String?
        switch work.steps.count {
        case 0: steps = nil
        case 1: steps = "1 step"
        case let count: steps = "\(count) steps"
        }
        let summary = work.summary.map(cleanInline).flatMap(nonEmpty)
        let extra: String?
        switch (steps, summary) {
        case (let s?, let sum?): extra = "\(s) · \(sum)"
        case (let s?, nil): extra = s
        case (nil, let sum?): extra = sum
        case (nil, nil): extra = nil
        }
        return joinDetail(subject: subject, detail: extra)
    }

    private static func formatPlanOutcome(_ work: BotWork) -> String {
        let subject = nonEmpty(cleanInline(work.title)) ?? "Plan"
        let result = work.result.map(cleanInline).flatMap(nonEmpty)
        let extra: String?
        if let result {
            extra = result
        } else {
            let progress = work.progress
            extra = progress.total > 0 ? "\(progress.done)/\(progress.total) steps done" : nil
        }
        return joinDetail(subject: subject, detail: extra)
    }

    @MainActor
    private static func formatApproval(_ approval: BotApproval, data: any WorkspaceData) -> String {
        let subject = nonEmpty(cleanInline(approval.action)) ?? "Approval request"
        let reason = nonEmpty(cleanInline(approval.reason))
        let extra =
            reason
            ?? approval.workId.flatMap { id in data.botRecords.work.first { $0.id == id } }
            .map { cleanInline($0.title) }
            .flatMap(nonEmpty)
        return joinDetail(subject: subject, detail: extra)
    }

    @MainActor
    private static func formatReview(_ exchange: BotExchange, data: any WorkspaceData) -> String {
        let peer = data.botRecords.connections
            .first { $0.id == exchange.connectionId }
            .map { cleanInline($0.peer.name) }
            .flatMap(nonEmpty)
        let subject = peer.map { "Reply to \($0)" } ?? "Peer reply"
        let extra =
            nonEmpty(cleanInline(exchange.question))
            ?? exchange.answer.map(cleanInline).flatMap(nonEmpty)
        return joinDetail(subject: subject, detail: extra)
    }

    private static func formatRoutine(_ routine: BotRoutine, eventKind: NotificationEventKind?) -> String {
        let subject =
            nonEmpty(cleanInline(routine.name))
            ?? (eventKind == .reminder ? "Reminder" : "Routine")
        let summary = routine.lastRun?.summary.map(cleanInline).flatMap(nonEmpty)
        let extra = summary ?? (eventKind == .reminder ? nonEmpty(cleanInline(routine.prompt)) : nil)
        return joinDetail(subject: subject, detail: extra)
    }

    private static func fallbackDetail(
        payload: PushPayload,
        eventKind: NotificationEventKind?,
        sourceKind: NotificationSourceKind
    ) -> String {
        NotificationSemantics.formatApnsAlert(
            kind: payload.legacyKind ?? .input,
            eventKind: eventKind,
            sourceKind: sourceKind,
            workspace: payload.workspaceId != nil,
            projectName: nil
        ).body
    }

    private static func nonEmpty(_ text: String) -> String? {
        text.isEmpty ? nil : text
    }

    static func cleanInline(_ text: String) -> String {
        var cleaned = String.UnicodeScalarView()
        var prevSpace = true
        for scalar in text.unicodeScalars {
            if scalar.properties.isWhitespace {
                if !prevSpace {
                    cleaned.append(" ")
                    prevSpace = true
                }
            } else if scalar.properties.generalCategory == .control {
                // Drop remaining Cc control characters without resetting whitespace folding.
            } else {
                cleaned.append(scalar)
                prevSpace = false
            }
        }
        while cleaned.last == " " {
            cleaned.removeLast()
        }
        return String(cleaned)
    }

    private static func clipSingleLine(_ text: String, maxChars: Int) -> String {
        let cleaned = cleanInline(text)
        let scalars = cleaned.unicodeScalars
        if scalars.count <= maxChars { return cleaned }
        var out = String.UnicodeScalarView(scalars.prefix(max(0, maxChars - 1)))
        while out.last == " " {
            out.removeLast()
        }
        out.append("\u{2026}")
        return String(out)
    }

    private static func joinDetail(subject: String, detail: String?) -> String {
        let cleanedSubject = cleanInline(subject)
        let cleanedDetail = detail.map(cleanInline).flatMap(nonEmpty)
        let combined: String
        switch (cleanedSubject.isEmpty, cleanedDetail) {
        case (false, let d?) where d != cleanedSubject:
            combined = "\(cleanedSubject) — \(d)"
        case (false, _):
            combined = cleanedSubject
        case (true, let d?):
            combined = d
        case (true, nil):
            combined = ""
        }
        return clipSingleLine(combined, maxChars: detailMaxChars)
    }
}

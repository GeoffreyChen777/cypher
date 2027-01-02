// The demo's workspace actions: the same guards as the live store, applied
// to the in-memory records so every screen reacts at once, and the host's
// side of each control field played back after a short delay (an approved
// plan starts, a stopped one stops, a revoked connection goes) so a demo
// walk-through reads like a live one.

import Foundation

typealias MemoryViewContinuation = AsyncThrowingStream<MemoryView, Error>.Continuation

extension DemoDataset {
    // MARK: Owner fields

    func resolvePlan(workId: String, approve: Bool) async throws {
        let ix = try index(of: workId, in: \.work, what: "plan")
        guard botRecords.work[ix].awaitingApproval else { throw BotActionError.alreadyDecided }
        let now = nowMs()
        botRecords.work[ix].decision = PlanDecision(approve: approve, at: now)
        if approve { botRecords.work[ix].level = botRecords.work[ix].effectiveLevel.sandbox }
        let work = botRecords.work[ix]
        logActivity(
            work.botId, approve ? .planApproved : .planCancelled,
            approve ? "Approved “\(work.title)”" : "Cancelled “\(work.title)”", workId: workId)
        hostLater { demo in
            guard let ix = demo.botRecords.work.firstIndex(where: { $0.id == workId }) else { return }
            if approve {
                demo.botRecords.work[ix].state = .running
                demo.botRecords.work[ix].startedAt = nowMs()
                demo.botRecords.work[ix].appliedLevel = demo.botRecords.work[ix].effectiveLevel.sandbox
                if !demo.botRecords.work[ix].steps.isEmpty {
                    demo.botRecords.work[ix].steps[0].state = .running
                    demo.botRecords.work[ix].steps[0].startedAt = nowMs()
                }
            } else {
                demo.botRecords.work[ix].state = .cancelled
                demo.botRecords.work[ix].endedAt = nowMs()
            }
        }
    }

    func setWorkLevel(workId: String, level: String) async throws {
        let ix = try index(of: workId, in: \.work, what: "plan")
        guard botRecords.work[ix].isLive else {
            throw BotActionError("Only a proposed or running plan's permission level can change.")
        }
        guard let chosen = PermissionLevel.all.first(where: { $0.sandbox == level }) else {
            throw BotActionError("That isn't a permission level.")
        }
        let from = botRecords.work[ix].effectiveLevel
        botRecords.work[ix].level = chosen.sandbox
        guard botRecords.work[ix].state == .running, chosen != from else { return }
        // The host gives it to the plan's sessions, and says so.
        hostLater { demo in
            guard let ix = demo.botRecords.work.firstIndex(where: { $0.id == workId }),
                demo.botRecords.work[ix].state == .running
            else { return }
            demo.botRecords.work[ix].appliedLevel = demo.botRecords.work[ix].effectiveLevel.sandbox
            let work = demo.botRecords.work[ix]
            demo.logActivity(
                work.botId, .planLevelChanged,
                "Changed “\(work.title)” from \(from.label) to \(work.effectiveLevel.label)", workId: workId)
        }
    }

    func stopWork(workId: String) async throws {
        let ix = try index(of: workId, in: \.work, what: "plan")
        botRecords.work[ix].stopRequestedAt = nowMs()
        hostLater { demo in
            guard let ix = demo.botRecords.work.firstIndex(where: { $0.id == workId }),
                demo.botRecords.work[ix].state == .running
            else { return }
            demo.botRecords.work[ix].state = .stopped
            demo.botRecords.work[ix].endedAt = nowMs()
            for step in demo.botRecords.work[ix].steps.indices
            where [StepState.running, .asking].contains(demo.botRecords.work[ix].steps[step].state) {
                demo.botRecords.work[ix].steps[step].state = .failed
                demo.botRecords.work[ix].steps[step].endedAt = nowMs()
            }
            let work = demo.botRecords.work[ix]
            demo.logActivity(work.botId, .workStopped, "Stopped “\(work.title)”", workId: workId)
        }
    }

    func addWorkTime(workId: String, minutes: Int) async throws {
        let ix = try index(of: workId, in: \.work, what: "plan")
        botRecords.work[ix].timeAddedMinutes = (botRecords.work[ix].timeAddedMinutes ?? 0) + minutes
    }

    func resolveApproval(approvalId: String, approve: Bool) async throws {
        let ix = try index(of: approvalId, in: \.approvals, what: "approval")
        botRecords.approvals[ix].decision = PlanDecision(approve: approve, at: nowMs())
        hostLater { demo in
            guard let ix = demo.botRecords.approvals.firstIndex(where: { $0.id == approvalId }) else { return }
            demo.botRecords.approvals[ix].state = approve ? .approved : .declined
        }
    }

    func runRoutine(routineId: String, note: String?) async throws {
        let ix = try index(of: routineId, in: \.routines, what: "routine")
        let now = nowMs()
        botRecords.routines[ix].runRequestedAt = now
        botRecords.routines[ix].runNote = note.map { RunNote(at: now, text: $0) }
        hostLater { demo in
            guard let ix = demo.botRecords.routines.firstIndex(where: { $0.id == routineId }) else { return }
            demo.botRecords.routines[ix].lastRun = RunRecord(
                at: nowMs(), outcome: .running, chatId: demo.botRecords.routines[ix].threadChatId, manual: true)
        }
    }

    func setRoutineEnabled(routineId: String, enabled: Bool) async throws {
        let ix = try index(of: routineId, in: \.routines, what: "routine")
        botRecords.routines[ix].enabled = enabled
        botRecords.routines[ix].updatedAt = nowMs()
    }

    func updateConnection(connectionId: String, replyMode: ReplyMode, scope: BotScope?) async throws {
        if let error = scope?.validationError { throw BotActionError(error) }
        let ix = try index(of: connectionId, in: \.connections, what: "connection")
        botRecords.connections[ix].replyMode = replyMode
        botRecords.connections[ix].scope = scope
    }

    func revokeConnection(connectionId: String) async throws {
        let ix = try index(of: connectionId, in: \.connections, what: "connection")
        botRecords.connections[ix].revokeRequestedAt = nowMs()
        hostLater { demo in
            guard let ix = demo.botRecords.connections.firstIndex(where: { $0.id == connectionId }) else { return }
            demo.botRecords.connections[ix].revokedAt = nowMs()
            let connection = demo.botRecords.connections[ix]
            demo.logActivity(connection.botId, .connectionRevoked, "Disconnected from \(connection.peer.name)")
        }
    }

    func revokeInvite(inviteId: String) async throws {
        let ix = try index(of: inviteId, in: \.invites, what: "invite")
        botRecords.invites[ix].revokeRequestedAt = nowMs()
        hostLater { demo in
            guard let ix = demo.botRecords.invites.firstIndex(where: { $0.id == inviteId }) else { return }
            demo.botRecords.invites[ix].revokedAt = nowMs()
        }
    }

    func reviewExchange(exchangeId: String, send: Bool, text: String?) async throws {
        let ix = try index(of: exchangeId, in: \.exchanges, what: "question")
        let text = text.map { clip($0, max: BotCaps.answer) }.flatMap { $0.isEmpty ? nil : $0 }
        botRecords.exchanges[ix].review = ReviewDecision(send: send, text: text, at: nowMs())
        hostLater { demo in
            guard let ix = demo.botRecords.exchanges.firstIndex(where: { $0.id == exchangeId }) else { return }
            demo.botRecords.exchanges[ix].state = send ? .answered : .declined
            demo.botRecords.exchanges[ix].answeredAt = nowMs()
            if send, let text { demo.botRecords.exchanges[ix].answer = text }
        }
    }

    func setBotPaused(botId: String, paused: Bool) async throws {
        guard let ix = bots.firstIndex(where: { $0.id == botId }) else { throw BotActionError.missing("workspace") }
        bots[ix].paused = paused
    }

    func deleteShortcut(shortcutId: String) async throws {
        botRecords.shortcuts.removeAll { $0.id == shortcutId }
    }

    func orderShortcuts(botId: String, ids: [String]) async throws {
        for (order, id) in ids.enumerated() {
            guard let ix = botRecords.shortcuts.firstIndex(where: { $0.id == id && $0.botId == botId }) else {
                continue
            }
            botRecords.shortcuts[ix].order = Int64(order)
        }
    }

    // MARK: Engine calls

    func createBot(_ request: CreateBotRequest, on deviceId: String) async throws -> Bot {
        if let error = Bot.nameError(request.name) { throw BotActionError(error) }
        guard deviceOnline(deviceId) else { throw BotActionError("\(botDeviceName(deviceId)) is offline.") }
        try? await Task.sleep(nanoseconds: 400_000_000)
        let id = "bot-\(UUID().uuidString.lowercased().prefix(8))"
        let now = nowMs()
        let bot = Bot(
            id: id, name: request.name.trimmingCharacters(in: .whitespacesAndNewlines),
            icon: request.icon, color: request.color, hostDeviceId: deviceId, chatId: "chat-\(id)",
            instructions: request.instructions, scope: request.scope,
            capabilities: request.capabilities ?? .newBot, paused: false, createdAt: now)
        bots.append(bot)
        chats.append(
            Chat(
                id: bot.chatId, deviceId: deviceId, title: bot.name, archived: false,
                cwd: "/Users/dev/.cypher/bots/\(id)", branch: nil, checkoutId: nil,
                config: ChatConfig(harness: "pi", model: request.model ?? "demo/pi", reasoning: request.reasoning),
                lastMessagePreview: nil, lastMessageAt: nil, createdAt: now, spaceId: nil, lastSeenAt: now,
                bot: BotChatMarker(botId: id)))
        return bot
    }

    func migrateBot(
        botId: String, targetDeviceId: String, forceOffline: Bool = false, scope: BotScope? = nil
    ) async throws -> MigrateBotReply {
        guard let ix = bots.firstIndex(where: { $0.id == botId }) else {
            throw BotActionError("This workspace no longer exists.", migrationCode: .notFound)
        }
        let targetName = botDeviceName(targetDeviceId)
        let previousHostId = bots[ix].hostDeviceId
        if previousHostId == targetDeviceId {
            throw BotActionError("This workspace is already hosted on \(targetName).", migrationCode: .alreadyHost)
        }
        if let error = scope?.validationError { throw BotActionError(error) }
        guard deviceOnline(targetDeviceId) else { throw BotActionError("\(targetName) is offline.") }
        var warnings: [String] = []
        if !deviceOnline(previousHostId) {
            guard forceOffline else {
                throw BotActionError(
                    "The current host device is offline. Confirm offline takeover to move this workspace here anyway.",
                    migrationCode: .offlineHost)
            }
            warnings.append(
                "The previous host device was offline; local files in its private workspace folder or unsynced transcript updates on that device were not transferred."
            )
        }
        try? await Task.sleep(nanoseconds: 300_000_000)
        let now = nowMs()
        let previousChatId = bots[ix].chatId
        let newChatId = "chat-\(botId)-\(UUID().uuidString.lowercased().prefix(6))"
        let oldChat = chat(id: previousChatId)
        if let oldIx = chats.firstIndex(where: { $0.id == previousChatId }) {
            chats[oldIx].bot = BotChatMarker(botId: botId, origin: .owner, thread: .segment)
        }
        bots[ix].hostDeviceId = targetDeviceId
        bots[ix].chatId = newChatId
        bots[ix].migratedAt = now
        if let scope { bots[ix].scope = scope }
        let updatedBot = bots[ix]
        chats.append(
            Chat(
                id: newChatId, deviceId: targetDeviceId, title: updatedBot.name, archived: false,
                cwd: "/Users/dev/.cypher/bots/\(botId)", branch: nil, checkoutId: nil,
                config: oldChat?.config ?? ChatConfig(harness: "pi", model: "demo/pi"),
                lastMessagePreview: nil, lastMessageAt: nil, createdAt: now, spaceId: nil, lastSeenAt: now,
                bot: BotChatMarker(botId: botId)))
        if let memIx = botRecords.memoryStores.firstIndex(where: { $0.scope == .workspace(botId: botId) }) {
            botRecords.memoryStores[memIx].hostDeviceId = targetDeviceId
        }
        let existing = botRecords.segments.filter { $0.botId == botId }
        let nextSeq = (existing.map(\.seq).max() ?? 0) + 1
        if let prevSegIx = botRecords.segments.firstIndex(where: { $0.id == previousChatId }) {
            botRecords.segments[prevSegIx].state = .closed
            botRecords.segments[prevSegIx].closedAt = now
            botRecords.segments[prevSegIx].next = newChatId
        } else {
            botRecords.segments.append(
                BotSegment(
                    id: previousChatId, botId: botId, chatId: previousChatId, seq: nextSeq, state: .closed,
                    reason: .first, openedAt: oldChat?.createdAt ?? updatedBot.createdAt, closedAt: now,
                    next: newChatId))
        }
        let openSeq = (botRecords.segments.filter { $0.botId == botId }.map(\.seq).max() ?? 0) + 1
        botRecords.segments.append(
            BotSegment(
                id: newChatId, botId: botId, chatId: newChatId, seq: openSeq, state: .open, reason: .hostTransfer,
                openedAt: now, prev: previousChatId))
        logActivity(
            botId, .hostMoved, "Moved workspace host from \(botDeviceName(previousHostId)) to \(targetName)",
            chatId: newChatId)
        if case .selected(let spaceIds) = updatedBot.scope.projects {
            let remote = spaces.filter { spaceIds.contains($0.id) && $0.deviceId != targetDeviceId }
                .map(\.displayName)
            if !remote.isEmpty {
                warnings.append(
                    "Selected project grants (\(remote.joined(separator: ", "))) live on another host device and cannot be edited via Work directly from this host. Review this workspace's project scope if needed."
                )
            }
        }
        return MigrateBotReply(
            bot: updatedBot, previousHostDeviceId: previousHostId, previousChatId: previousChatId,
            newChatId: newChatId, warnings: warnings)
    }

    func updateBot(
        botId: String, name: String, icon: String?, color: String?, instructions: String?,
        scope: BotScope, capabilities: BotCapabilities?, plans: PlanSettings?, sessionChoice: SessionChoice?
    ) async throws {
        guard let ix = bots.firstIndex(where: { $0.id == botId }) else { throw BotActionError.missing("workspace") }
        if let error = Bot.nameError(name) ?? scope.validationError ?? plans?.validationError {
            throw BotActionError(error)
        }
        if let plans { bots[ix].plans = plans }
        if let sessionChoice { bots[ix].sessionChoice = sessionChoice }
        try? await Task.sleep(nanoseconds: 200_000_000)
        bots[ix].name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        bots[ix].icon = icon.flatMap { $0.isEmpty ? nil : $0 }
        bots[ix].color = color.flatMap { $0.isEmpty ? nil : $0 }
        bots[ix].instructions = instructions.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .flatMap { $0.isEmpty ? nil : $0 }
        bots[ix].scope = scope
        if let capabilities { bots[ix].capabilities = capabilities }
    }

    func deleteBot(botId: String) async throws {
        guard bots.contains(where: { $0.id == botId }) else { return }
        try? await Task.sleep(nanoseconds: 200_000_000)
        bots.removeAll { $0.id == botId }
        chats.removeAll { $0.bot?.botId == botId }
        botRecords.work.removeAll { $0.botId == botId }
        botRecords.routines.removeAll { $0.botId == botId }
        botRecords.activity.removeAll { $0.botId == botId }
        botRecords.approvals.removeAll { $0.botId == botId }
        botRecords.exchanges.removeAll { $0.botId == botId }
        botRecords.shortcuts.removeAll { $0.botId == botId }
        botRecords.memoryStores.removeAll { $0.scope == .workspace(botId: botId) }
    }

    func saveRoutine(_ routine: BotRoutine) async throws {
        guard let bot = bot(id: routine.botId) else { throw BotActionError.missing("workspace") }
        if let error = routine.validationError { throw BotActionError(error) }
        // The engine's checks for a project routine (rpc/bots.rs).
        if let spaceId = routine.target.spaceId {
            if !bot.capabilities.coordinate {
                throw BotActionError("Running a routine in a project needs the workspace's Coordinate permission.")
            }
            if !bot.scope.seesSpace(spaceId) { throw BotActionError("The workspace has no access to that project.") }
        }
        try? await Task.sleep(nanoseconds: 200_000_000)
        var saved = routine
        saved.name = clip(saved.name, max: BotCaps.title)
        saved.prompt = clip(saved.prompt, max: BotCaps.prompt)
        saved.updatedAt = nowMs()
        if let ix = botRecords.routines.firstIndex(where: { $0.id == routine.id }) {
            // The host's fields stay the host's.
            let current = botRecords.routines[ix]
            saved.threadChatId = current.threadChatId
            saved.manualChatId = current.manualChatId
            saved.worktreePath = current.worktreePath
            saved.lastRun = current.lastRun
            saved.nextRunAt = current.nextRunAt
            saved.runRequestedAt = current.runRequestedAt
            botRecords.routines[ix] = saved
        } else {
            saved.threadChatId = nil
            saved.manualChatId = nil
            saved.lastRun = nil
            saved.nextRunAt = nil
            botRecords.routines.append(saved)
        }
    }

    func deleteRoutine(routineId: String) async throws {
        guard let routine = botRecords.routines.first(where: { $0.id == routineId }) else { return }
        botRecords.routines.removeAll { $0.id == routineId }
        let sessions = [routine.threadChatId, routine.manualChatId].compactMap { $0 }
        chats.removeAll { sessions.contains($0.id) }
    }

    func deleteWork(workId: String) async throws {
        guard let work = botRecords.work.first(where: { $0.id == workId }) else { return }
        guard !work.isLive else { throw BotActionError.stillLive }
        botRecords.work.removeAll { $0.id == workId }
        if let thread = work.threadChatId { chats.removeAll { $0.id == thread } }
    }

    // MARK: Parallel topics & seen state (offline demo handlers)

    func openWorkspaceTopic(
        botId: String, title: String?, prompt: String?, fromRoutineId: String?,
        model: String?, thinking: String?, fast: Bool?
    ) async throws -> OpenWorkspaceTopicReply {
        guard let botIx = bots.firstIndex(where: { $0.id == botId }) else {
            throw BotActionError.missing("workspace")
        }
        let bot = bots[botIx]
        guard botHostOnline(bot) else { throw BotActionError.hostOffline(bot) }
        let now = nowMs()
        let nextSeq = (botRecords.segments.filter { $0.botId == botId }.map(\.seq).max() ?? 0) + 1
        let chatId = "chat-\(botId)-topic-\(nextSeq)-\(UUID().uuidString.lowercased().prefix(4))"
        let routine = fromRoutineId.flatMap { id in botRecords.routines.first { $0.id == id && $0.botId == botId } }
        let trimmedTitle = title?.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedPrompt = prompt?.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedTitle: String? =
            if let trimmedTitle, !trimmedTitle.isEmpty {
                clip(trimmedTitle, max: TopicLimits.titleMax)
            } else if let routine {
                clip("Discuss: \(routine.name)", max: TopicLimits.titleMax)
            } else if let trimmedPrompt, !trimmedPrompt.isEmpty {
                clip(trimmedPrompt, max: 48)
            } else {
                nil
            }

        var config = botChat(bot)?.config ?? ChatConfig(harness: "pi", model: "demo/pi", reasoning: "high")
        if let model, !model.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { config.model = model }
        if let thinking, !thinking.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            config.reasoning = thinking
        }
        let seedText: String? =
            if let trimmedPrompt, !trimmedPrompt.isEmpty {
                trimmedPrompt
            } else if let routine {
                "Let's discuss the standing routine “\(routine.name)”."
            } else {
                nil
            }
        let preview = seedText.map { clip($0, max: 120) }
        chats.append(
            Chat(
                id: chatId, deviceId: bot.hostDeviceId, title: resolvedTitle ?? "Topic \(nextSeq)",
                archived: false, cwd: "/Users/dev/.cypher/bots/\(botId)", branch: nil, checkoutId: nil,
                config: config, lastMessagePreview: preview, lastMessageAt: seedText == nil ? nil : now,
                createdAt: now, spaceId: nil, lastSeenAt: now,
                bot: BotChatMarker(botId: botId, origin: .owner, thread: .main)))
        sessions[chatId] = SessionRow(
            chatId: chatId, deviceId: bot.hostDeviceId, status: .idle, startedAt: nil, updatedAt: now)

        let segment = BotSegment(
            id: chatId, botId: botId, chatId: chatId, seq: nextSeq, state: .open, reason: .owner,
            openedAt: now, firstAt: seedText == nil ? nil : now, lastAt: now,
            entries: seedText == nil ? 0 : 2, ownerMessages: seedText == nil ? 0 : 1,
            title: resolvedTitle)
        botRecords.segments.append(segment)
        bots[botIx].chatId = chatId

        if let seedText {
            let replyText: String =
                if let routine {
                    "Loaded **\(routine.name)** (\(routine.schedule.describe))."
                        + (routine.lastRun?.summary.map { "\n\nLatest run: \($0)" } ?? "")
                        + "\n\nWhat would you like to adjust or investigate?"
                } else {
                    "Started a fresh topic for this thread. Tell me what you'd like to tackle first."
                }
            sessionStore(for: chatId).setEntries([
                MessageEntry(
                    id: "\(chatId)-u1", role: .user, parts: [.text(id: "\(chatId)-u1-t", text: seedText)],
                    createdAt: now, deviceId: "ios-demo", status: .complete),
                MessageEntry(
                    id: "\(chatId)-a1", role: .assistant, parts: [.text(id: "\(chatId)-a1-t", text: replyText)],
                    createdAt: now + 1_000, deviceId: bot.hostDeviceId, status: .complete),
            ])
        }

        let openCount = allOpenTopics(of: botId).count
        let warning: String? =
            openCount > openTopicsSoftCap
            ? "You have \(openCount) open topics. Archive finished topics to keep the workspace focused."
            : nil
        return OpenWorkspaceTopicReply(
            segment: segment, chatId: chatId, openTopicCount: openCount, softCapWarning: warning)
    }

    func archiveWorkspaceTopic(botId: String, chatId: String) async throws -> ArchiveWorkspaceTopicReply {
        if let archiveTopicHook {
            return try await archiveTopicHook(botId, chatId)
        }
        guard let botIx = bots.firstIndex(where: { $0.id == botId }) else {
            throw BotActionError.missing("workspace")
        }
        let now = nowMs()
        if let segIx = botRecords.segments.firstIndex(where: {
            $0.botId == botId && $0.chatId == chatId && !$0.isRange
        }) {
            botRecords.segments[segIx].state = .closed
            botRecords.segments[segIx].closedAt = now
            if botRecords.segments[segIx].summary == nil {
                botRecords.segments[segIx].summary =
                    "Archived from the workspace board. All transcript turns and executed work remain searchable in History."
                botRecords.segments[segIx].summaryState = .done
            }
        }
        if let chatIx = chats.firstIndex(where: { $0.id == chatId }) {
            chats[chatIx].bot = BotChatMarker(botId: botId, origin: .owner, thread: .segment)
        }
        sessions[chatId] = nil

        // Promote any topic-scoped routines attached to this topic to standing workspace routines.
        var promoted: [String] = []
        for ix in botRecords.routines.indices
        where botRecords.routines[ix].botId == botId
            && botRecords.routines[ix].topicChatId?.trimmingCharacters(in: .whitespacesAndNewlines) == chatId
        {
            botRecords.routines[ix].topicChatId = nil
            botRecords.routines[ix].updatedAt = now
            promoted.append(botRecords.routines[ix].id)
        }

        let nextPrimary: String? =
            if bots[botIx].chatId == chatId {
                openTopics(of: bots[botIx], primaryChat: nil).first?.chatId
            } else {
                bots[botIx].chatId
            }
        if let nextPrimary {
            bots[botIx].chatId = nextPrimary
        }
        return ArchiveWorkspaceTopicReply(
            closedChatId: chatId, promotedRoutineIds: promoted, primaryChatId: nextPrimary)
    }

    func focusWorkspaceTopic(botId: String, chatId: String) async throws -> FocusWorkspaceTopicReply {
        guard let botIx = bots.firstIndex(where: { $0.id == botId }) else {
            throw BotActionError.missing("workspace")
        }
        let openIds = Set(allOpenTopics(of: botId).map(\.chatId))
        guard openIds.contains(chatId) || bots[botIx].chatId == chatId else {
            throw BotActionError("That topic is no longer open.")
        }
        bots[botIx].chatId = chatId
        return FocusWorkspaceTopicReply(primaryChatId: chatId)
    }

    func markBotWorkSeen(workId: String, at: Int64?) async throws {
        guard let ix = botRecords.work.firstIndex(where: { $0.id == workId }) else { return }
        let prev = botRecords.work[ix].lastSeenAt ?? Int64.min
        let seenAt = at.map { max($0, prev) } ?? max(nowMs(), botRecords.work[ix].finishedAt, prev)
        botRecords.work[ix].lastSeenAt = seenAt
    }

    func markBotRoutineSeen(routineId: String, at: Int64?) async throws {
        guard let ix = botRecords.routines.firstIndex(where: { $0.id == routineId }) else { return }
        let prev = botRecords.routines[ix].lastSeenRunAt ?? Int64.min
        let runEnd = botRecords.routines[ix].lastRun.map { $0.endedAt ?? $0.at } ?? 0
        let seenAt = at.map { max($0, prev) } ?? max(nowMs(), runEnd, prev)
        botRecords.routines[ix].lastSeenRunAt = seenAt
    }

    func steerBotWork(workId: String, prompt: String, messageId: String?) async throws -> SteerBotWorkReply {
        let trimmed = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { throw BotActionError("Type a steering message first.") }
        guard let work = botRecords.work.first(where: { $0.id == workId }) else {
            throw BotActionError.missing("work item")
        }
        guard work.state == .running else {
            throw BotActionError("Only running work can be steered.")
        }
        guard work.stopRequestedAt == nil else {
            throw BotActionError("This work is stopping and can no longer be steered.")
        }
        guard let targetChatId = work.steerTargetChatId else {
            throw BotActionError("This work does not have an active session to steer yet.")
        }
        guard let bot = bot(id: work.botId) else { throw BotActionError.missing("workspace") }
        guard botHostOnline(bot) else { throw BotActionError.hostOffline(bot) }
        let msgId = messageId ?? "steer-\(UUID().uuidString.lowercased())"
        let store = sessionStore(for: targetChatId)
        var entries = store.fedEntries
        entries.append(
            MessageEntry(
                id: msgId, role: .user, parts: [.text(id: "\(msgId)-t", text: trimmed)],
                createdAt: nowMs(), deviceId: "ios-demo", status: .complete, isSteer: true))
        store.setEntries(entries)
        return SteerBotWorkReply(workId: workId, targetChatId: targetChatId, commandId: "cmd-\(msgId)")
    }

    func searchWorkspaceHistory(bot: Bot, query: String, limit: Int) async throws -> TopicSearchReply {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return TopicSearchReply() }
        let needle = trimmed.lowercased()
        var hits: [TopicHit] = []
        for segment in Topics.segments(botRecords.segments, of: bot.id).reversed() {
            let summary = segment.summary ?? ""
            let title = segment.cardTitle
            if title.lowercased().contains(needle) || summary.lowercased().contains(needle) {
                let excerpt = summary.isEmpty ? title : summary
                var matches: [[Int]] = []
                if let range = excerpt.lowercased().range(of: needle) {
                    let start = excerpt.utf16.distance(from: excerpt.startIndex, to: range.lowerBound)
                    let length = excerpt.utf16.distance(from: range.lowerBound, to: range.upperBound)
                    matches = [[start, length]]
                }
                hits.append(
                    TopicHit(
                        segmentId: segment.id, chatId: segment.chatId, seq: segment.seq,
                        entryId: "\(segment.chatId)-u1", at: segment.lastAt ?? segment.openedAt,
                        role: "assistant", excerpt: excerpt, matches: matches, score: 1))
                if hits.count >= limit { break }
            }
        }
        return TopicSearchReply(hits: hits)
    }

    func createInvite(botId: String) async throws -> InviteCreated {
        guard let bot = bot(id: botId) else { throw BotActionError.missing("workspace") }
        guard botHostOnline(bot) else { throw BotActionError.hostOffline(bot) }
        try? await Task.sleep(nanoseconds: 500_000_000)
        let now = nowMs()
        let id = "invite-\(UUID().uuidString.lowercased().prefix(8))"
        let invite = BotInvite(
            id: id, botId: botId, createdAt: now, expiresAt: now + 7 * 86_400_000, uses: 0, maxUses: 1)
        botRecords.invites.insert(invite, at: 0)
        return InviteCreated(
            inviteId: id,
            code: "room-\(botId).\(UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: ""))",
            createdAt: now, expiresAt: invite.expiresAt, maxUses: 1)
    }

    func redeemInvite(botId: String, code: String) async throws -> BotConnection {
        guard let bot = bot(id: botId) else { throw BotActionError.missing("workspace") }
        guard botHostOnline(bot) else { throw BotActionError.hostOffline(bot) }
        let code = code.trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = code.split(separator: ".")
        guard parts.count == 2, parts.allSatisfy({ !$0.isEmpty }) else {
            throw BotActionError("That isn't an invite code.")
        }
        try? await Task.sleep(nanoseconds: 600_000_000)
        let now = nowMs()
        let connection = BotConnection(
            id: "conn-\(UUID().uuidString.lowercased().prefix(8))", botId: botId,
            peer: PeerBot(roomId: String(parts[0]), name: "Meridian", ownerName: "Alex Kim"),
            createdAt: now, replyMode: .review)
        botRecords.connections.append(connection)
        logActivity(botId, .connectionAdded, "Connected to Meridian (Alex Kim)")
        return connection
    }

    func watchMemory(scope: MemoryScope) -> AsyncThrowingStream<MemoryView, Error> {
        let (stream, continuation) = AsyncThrowingStream<MemoryView, Error>.makeStream()
        // A store nothing has written yet reads empty, as the engine's does.
        let view = memoryViews[scope] ?? emptyMemoryView(scope)
        let id = UUID()
        memoryWatchers[id] = (scope, continuation)
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor in self?.memoryWatchers[id] = nil }
        }
        continuation.yield(view)
        return stream
    }

    func editMemory(scope: MemoryScope, edit: MemoryEdit) async throws -> String {
        var view = memoryViews[scope] ?? emptyMemoryView(scope)
        try? await Task.sleep(nanoseconds: 150_000_000)
        let now = nowMs()
        let result: String
        switch edit {
        case .write(let path, let text):
            guard validMemoryPath(path) else { throw BotActionError("Use a path like /notes.md.") }
            if let ix = view.files.firstIndex(where: { $0.path == path }) {
                let before = view.files[ix].text
                view.files[ix].text = text
                view.files[ix].author = .owner
                view.files[ix].updatedAt = now
                view.record(path: path, action: .edit, summary: "Edited the file", before: before, at: now)
                result = "Saved \(path)."
            } else {
                view.files.append(MemoryFile(path: path, text: text, author: .owner, createdAt: now, updatedAt: now))
                view.record(path: path, action: .create, summary: "Created the file", before: nil, at: now)
                result = "Created \(path)."
            }
        case .delete(let path):
            guard let ix = view.files.firstIndex(where: { $0.path == path }) else {
                throw BotActionError("No file at \(path).")
            }
            let before = view.files.remove(at: ix).text
            view.record(path: path, action: .delete, summary: "Removed the file", before: before, at: now)
            result = "Deleted \(path)."
        case .rename(let from, let to):
            guard validMemoryPath(to) else { throw BotActionError("Use a path like /notes.md.") }
            guard let ix = view.files.firstIndex(where: { $0.path == from }) else {
                throw BotActionError("No file at \(from).")
            }
            view.files[ix].path = to
            view.record(path: to, action: .rename(from: from), summary: "Renamed from \(from)", before: nil, at: now)
            result = "Renamed to \(to)."
        case .accept(let id), .discard(let id):
            guard let ix = view.pending.firstIndex(where: { $0.id == id }) else {
                throw BotActionError("This write was already decided.")
            }
            let pending = view.pending.remove(at: ix)
            var saved = false
            if case .accept = edit {
                saved = true
                if let preview = pending.preview {
                    if let file = view.files.firstIndex(where: { $0.path == pending.path }) {
                        view.files[file].text = preview
                        view.files[file].author = pending.author
                        view.files[file].updatedAt = now
                    } else {
                        view.files.append(
                            MemoryFile(
                                path: pending.path, text: preview, author: pending.author, createdAt: now,
                                updatedAt: now))
                    }
                }
                view.record(path: pending.path, action: .edit, summary: "Saved a held write", before: nil, at: now)
            }
            view.store.held.removeAll { $0.id == id }
            view.store.decided.append(HeldDecision(id: id, toolCallId: pending.toolCallId, saved: saved, at: now))
            result = saved ? "Saved." : "Discarded."
        case .undo(let changeId):
            guard let ix = view.changes.firstIndex(where: { $0.id == changeId }) else {
                throw BotActionError("No such change.")
            }
            view.changes[ix].undone = true
            if let before = view.changes[ix].before,
                let file = view.files.firstIndex(where: { $0.path == view.changes[ix].path })
            {
                view.files[file].text = before
            }
            result = "Undone."
        case .undoPass(let passId):
            if view.store.lastPass?.id == passId { view.store.lastPass?.outcome = .undone }
            result = "Undone."
        case .setConsolidation(let enabled, let hour):
            view.store.consolidation = Consolidation(enabled: enabled, hour: min(max(hour, 0), 23))
            result =
                enabled ? "Consolidation runs nightly at \(String(format: "%02d:00", hour))." : "Consolidation is off."
        case .runPass:
            view.store.passRequestedAt = now
            view.store.lastPass = MemoryPass(id: "pass-\(now)", at: now, outcome: .running, manual: true)
            result = "A pass is starting."
            hostLater { demo in
                guard var view = demo.memoryViews[scope], view.store.lastPass?.id == "pass-\(now)" else { return }
                view.store.lastPass?.outcome = .skipped
                view.store.lastPass?.endedAt = nowMs()
                demo.setMemoryView(view)
            }
        }
        view.files.sort { a, b in
            if (a.path == MemoryLimits.index) != (b.path == MemoryLimits.index) { return a.path == MemoryLimits.index }
            return a.path < b.path
        }
        view.store.files = view.files.count
        view.store.bytes = Int64(view.files.reduce(0) { $0 + $1.text.utf8.count })
        view.store.pending = view.pending.count
        view.store.preview = clip(view.files.first { $0.path == MemoryLimits.index }?.text ?? "", max: 1_200)
        view.store.updatedAt = now
        setMemoryView(view)
        return result
    }

    /// Store a view and its row, and send it to every watcher of its scope.
    func setMemoryView(_ view: MemoryView) {
        memoryViews[view.store.scope] = view
        if let ix = botRecords.memoryStores.firstIndex(where: { $0.scope == view.store.scope }) {
            botRecords.memoryStores[ix] = view.store
        } else {
            botRecords.memoryStores.append(view.store)
        }
        for watcher in memoryWatchers.values where watcher.scope == view.store.scope {
            watcher.continuation.yield(view)
        }
    }

    // MARK: Helpers

    /// A store nothing has written yet.
    private func emptyMemoryView(_ scope: MemoryScope) -> MemoryView {
        let host: String =
            switch scope {
            case .workspace(let botId): bot(id: botId)?.hostDeviceId ?? "dev-mac"
            case .project(let spaceId): spaces.first { $0.id == spaceId }?.deviceId ?? "dev-mac"
            default: "dev-mac"
            }
        return MemoryView(
            store: MemoryStore(id: "memory-\(scope)", scope: scope, hostDeviceId: host, createdAt: nowMs()),
            files: [], pending: [], changes: [])
    }

    private func index<T: Identifiable>(
        of id: T.ID, in list: KeyPath<BotRecords, [T]>, what: String
    ) throws -> Int {
        guard let ix = botRecords[keyPath: list].firstIndex(where: { $0.id == id }) else {
            throw BotActionError.missing(what)
        }
        return ix
    }

    /// The host acting on a control field, a moment after it was written.
    private func hostLater(_ act: @escaping @MainActor (DemoDataset) -> Void) {
        Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 1_200_000_000)
            guard let self else { return }
            act(self)
        }
    }

    func logActivity(
        _ botId: String, _ kind: ActivityKind, _ text: String, chatId: String? = nil, workId: String? = nil
    ) {
        let now = nowMs()
        botRecords.activity.insert(
            BotActivity(
                id: "act-\(now)-\(botRecords.activity.count)", botId: botId, at: now, kind: kind, text: text,
                chatId: chatId, workId: workId),
            at: 0)
    }

    /// `-demo-work-v2`: adds a running delegated Work item on Atlas's
    /// `chat-atlas-topic-auth` topic (with inline `delegate_work` card and
    /// isolated worktree worker session) plus a finished delegated Work item
    /// on the archived onboarding topic, leaving `DemoDataset.standard()` intact.
    func addDelegateWorkDemo() {
        let now = nowMs()
        let minute: Int64 = 60_000
        let hour: Int64 = 3_600_000
        let day: Int64 = 86_400_000
        let workerChatId = "chat-atlas-delegate-auth"
        let delegateWorkId = "work-delegate-auth"
        let delegateCallId = "call-delegate-auth"

        if !chats.contains(where: { $0.id == workerChatId }) {
            chats.append(
                Chat(
                    id: workerChatId, deviceId: "dev-mac", title: "Fix auth refresh race",
                    archived: false, cwd: "/Users/dev/.cypher/worktrees/cypher-auth-refresh",
                    branch: "cypher/auth-refresh-race", checkoutId: nil,
                    config: ChatConfig(harness: "pi", model: "claude-sonnet-4-5", reasoning: "medium"),
                    lastMessagePreview: "Adding regression test for concurrent refresh.",
                    lastMessageAt: now - 2 * minute, createdAt: now - 14 * minute,
                    spaceId: "space-cypher", lastSeenAt: now - 10 * minute,
                    startedBy: ChatStartedBy(botId: Self.atlasId, workId: delegateWorkId)))
            sessions[workerChatId] = SessionRow(
                chatId: workerChatId, deviceId: "dev-mac", status: .working,
                startedAt: now - 14 * minute, updatedAt: now - 10_000)
            sessionStore(for: workerChatId).setEntries([
                MessageEntry(
                    id: "del-auth-u1", role: .user,
                    parts: [
                        .text(
                            id: "del-auth-u1-t",
                            text: "Fix the auth token refresh race and add a regression test.")
                    ],
                    createdAt: now - 14 * minute, deviceId: "dev-mac", status: .complete),
                MessageEntry(
                    id: "del-auth-a1", role: .assistant,
                    parts: [
                        .text(
                            id: "del-auth-a1-t",
                            text:
                                "Reproduced the concurrent token refresh race in `auth/refresh.rs`. Guarding refresh with an in-flight lock and writing a unit test now."
                        )
                    ],
                    createdAt: now - 12 * minute, deviceId: "dev-mac", status: .complete),
            ])
        }

        if !botRecords.work.contains(where: { $0.id == delegateWorkId }) {
            botRecords.work.append(
                BotWork(
                    id: delegateWorkId,
                    botId: Self.atlasId,
                    title: "Fix auth token refresh race",
                    instruction: "Fix the concurrent auth token refresh race and add a unit test.",
                    summary: "Guard token refresh with a single-flight lock and add a regression test.",
                    steps: [
                        WorkStep(
                            id: "1",
                            title: "Fix auth token refresh race",
                            project: "space-cypher",
                            detail:
                                "Guard concurrent token refresh calls with a single-flight lock and add a regression test covering simultaneous expiry.",
                            state: .running,
                            sessions: [workerChatId],
                            note: "Writing regression test for simultaneous expiry",
                            startedAt: now - 14 * minute)
                    ],
                    state: .running,
                    chatId: "chat-atlas-topic-auth",
                    toolCallId: delegateCallId,
                    threadChatId: nil,
                    createdAt: now - 15 * minute,
                    startedAt: now - 14 * minute,
                    timeLimitMinutes: 60,
                    proposedLevel: "workspace-write",
                    appliedLevel: "workspace-write",
                    kind: .delegate,
                    contextEntryId: "atlas-auth-u1",
                    worktree: true))
        }

        if !botRecords.work.contains(where: { $0.id == "work-delegate-onboarding" }) {
            botRecords.work.append(
                BotWork(
                    id: "work-delegate-onboarding",
                    botId: Self.atlasId,
                    title: "Audit onboarding error copy",
                    instruction: "Check pairing error strings for consistency.",
                    summary: "Aligned pairing error wording across iOS and Desktop.",
                    steps: [
                        WorkStep(
                            id: "1",
                            title: "Audit onboarding error copy",
                            project: "space-cypher",
                            detail: "Inspect pairing error messages and align phrasing.",
                            state: .done,
                            sessions: ["chat-atlas-delegate-onboarding"],
                            startedAt: now - 2 * day - hour,
                            endedAt: now - 2 * day - 42 * minute)
                    ],
                    state: .done,
                    chatId: "chat-atlas-topic-onboarding",
                    createdAt: now - 2 * day - hour,
                    startedAt: now - 2 * day - hour,
                    endedAt: now - 2 * day - 42 * minute,
                    result: "Aligned three pairing refusal strings and verified vector tests pass.",
                    lastSeenAt: now - 2 * day,
                    kind: .delegate,
                    worktree: true))
        }

        let authStore = sessionStore(for: "chat-atlas-topic-auth")
        var entries = authStore.fedEntries
        if !entries.contains(where: { $0.id == "atlas-auth-delegate" }) {
            entries.append(
                MessageEntry(
                    id: "atlas-auth-delegate",
                    role: .assistant,
                    parts: [
                        .tool(
                            id: delegateCallId,
                            call: RenderToolCall(
                                tag: "unknown",
                                fields: [
                                    "name": "delegate_work",
                                    "output":
                                        "Delegated work \"Fix auth token refresh race\" (work \(delegateWorkId)) in cypher is running.",
                                ],
                                input: [
                                    "title": .string("Fix auth token refresh race"),
                                    "project": .string("cypher"),
                                ]),
                            isError: false,
                            resolved: true),
                        .text(
                            id: "atlas-auth-delegate-t",
                            text: "I started a worker session in an isolated worktree to fix the token refresh race."),
                    ],
                    createdAt: now - 15 * minute,
                    deviceId: "dev-mac",
                    status: .complete))
            authStore.setEntries(entries)
        }
    }
}

extension MemoryView {
    /// A change-log entry, newest first.
    fileprivate mutating func record(path: String, action: MemoryAction, summary: String, before: String?, at: Int64) {
        changes.insert(
            MemoryChange(
                id: "change-\(at)-\(changes.count)", at: at, author: .owner, path: path, action: action,
                summary: summary, before: before, undo: "v\(at)"),
            at: 0)
    }
}

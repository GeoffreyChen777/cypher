// Antigravity (agy) chats on the phone (docs/design/antigravity.md §Q1, §Q5,
// §Q7, §9): the harness id decodes and is driven, its models sit under their
// own "Antigravity" group, a pick across runtimes waits for its send (the
// host decides a handoff from the row's own harness) and leaving agy sets
// `modelOptions.switchRuntime`, the host's sign-in state is a read-only note,
// its turn errors say where to fix them, and its questions use the ask path.

import Loro
import XCTest

@testable import Cypher

@MainActor
final class AntigravityTests: XCTestCase {
    private let config = AppConfig(
        edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
        userId: "test", orgId: "test", deviceId: "ios-test", deviceName: "Phone")

    /// A host's chat row read back through the store, as the composer reads it.
    private func storedChat(harness: String?, model: String? = "gemini-4-hydrogen", runtime: String? = nil) throws
        -> Chat
    {
        var row: [String: Any] = [
            "id": "c-agy", "deviceId": "mac-1", "title": "An agy chat", "archived": false,
            "cwd": "/Users/owner/src/app", "createdAt": "2026-12-08T01:00:00Z",
        ]
        if let harness {
            row["config"] = [
                "harness": harness, "model": model as Any, "reasoning": "medium", "modelOptions": [:],
                "sandbox": "workspace-write",
            ]
        }
        if let runtime { row["runtime"] = runtime }
        let json = String(decoding: try JSONSerialization.data(withJSONObject: row), as: UTF8.self)
        guard case .object(let fields) = try jsonFixture(json) else { throw XCTSkip("not an object") }
        let doc = RegistryDoc(deviceId: "ios-test")
        doc.write(kind: "chats", id: "c-agy", op: .upsert, set: fields)
        return try XCTUnwrap(WorkspaceStore(config: config, initialDocument: doc).chat(id: "c-agy"))
    }

    private func agyAcp() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/agy-acp-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    // MARK: Rows

    /// The host's `antigravity` row decodes and is driven; its model shows
    /// under its catalog id. Old-client safety: an id this build doesn't
    /// know still decodes, read-only, as today.
    func testAnAgyRowDecodesAndIsDrivenAndUnknownIdsStayReadOnly() throws {
        let agy = try storedChat(harness: "antigravity", runtime: "antigravity")
        XCTAssertEqual(agy.config?.harness, "antigravity")
        XCTAssertEqual(agy.config?.model, "gemini-4-hydrogen")
        XCTAssertTrue(agy.isAntigravity)
        XCTAssertTrue(agy.isControllable)
        XCTAssertTrue(agy.isForkable)
        XCTAssertTrue(agy.isCompactable)
        XCTAssertFalse(agy.isClaudeNative)
        XCTAssertEqual(
            HarnessCatalog.catalogModelId(agy.config?.model, harness: "antigravity"), "antigravity/gemini-4-hydrogen")
        XCTAssertEqual(HarnessCatalog.label(for: "antigravity"), "Antigravity")
        XCTAssertEqual(BrandMark.forHarness("antigravity"), .antigravity)

        let later = try storedChat(harness: "some-later-runtime", runtime: "some-later-runtime")
        XCTAssertEqual(later.config?.harness, "some-later-runtime")
        XCTAssertFalse(later.isControllable)
        XCTAssertFalse(later.isForkable)
        XCTAssertNil(BrandMark.forHarness("some-later-runtime"))
    }

    // MARK: Models

    /// `ListModels {harness: "antigravity"}`'s rows (report-2b's shape) go
    /// under one "Antigravity" provider with agy's levels; "free-tier" is
    /// the row's detail.
    func testTheHostsAgyModelsAreTheirOwnGroup() {
        let wire = [
            ModelInfo(
                id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen", description: "Antigravity · free-tier",
                reasoningLevels: ["low", "medium", "high", "xhigh"])
        ]
        let rows = HarnessCatalog.antigravityRows(wire)
        XCTAssertEqual(rows.map(\.id), ["antigravity/gemini-4-hydrogen"])
        XCTAssertEqual(HarnessCatalog.antigravityRows(rows).map(\.id), rows.map(\.id), "never prefixed twice")
        let pi = [ModelInfo(id: "anthropic/claude-opus-5-5", label: "Opus", description: nil, reasoningLevels: [])]
        let groups = HarnessCatalog.providerGroups(pi + rows)
        XCTAssertEqual(groups.map(\.name), ["Claude", "Antigravity"])
        XCTAssertEqual(groups.last?.models.map(\.label), ["Gemini 4 Hydrogen"])
        XCTAssertEqual(HarnessCatalog.contextLabel(rows[0]), "free-tier")
        XCTAssertEqual(HarnessCatalog.providerBadgeHarness("antigravity"), "antigravity")
        XCTAssertTrue(
            HarnessCatalog.chatModelAvailable(pi + rows, model: "gemini-4-hydrogen", harness: "antigravity"))
        XCTAssertFalse(HarnessCatalog.chatModelAvailable(pi, model: "gemini-4-hydrogen", harness: "antigravity"))
        XCTAssertEqual(HarnessCatalog.defaultReasoning(for: rows[0]), "xhigh")
    }

    /// The host's failure texts (cypher-harness `AGY_NEEDS_SIGN_IN`,
    /// `AGY_RECONNECT`, `agy::NEEDS_RUNTIME_UPDATE`, engine `AGY_OFF`): sign-in
    /// and reconnecting are read-only notes; off or not installed, no group.
    func testSignInStateIsAReadOnlyNote() {
        let signIn =
            "Antigravity needs you to sign in. Open Settings → Providers → Antigravity on this computer and choose Sign in."
        let reconnect =
            "Reconnect Antigravity in Settings → Providers → Antigravity: Cypher's permission plugin for agy is missing or out of date, so no Antigravity session starts without it."
        let off = "Antigravity is off on this computer. Connect it in Settings → Providers → Antigravity (beta)."
        let missing =
            "Antigravity (agy) is not installed on this computer. Install it from antigravity.google, then connect it in Settings → Providers → Antigravity."
        // A host from before Antigravity moved to Providers words them with
        // Agents; the phone reads them the same (prefix match).
        let oldHost = [
            "Antigravity needs you to sign in. Open Settings → Agents → Antigravity on this computer and choose Sign in.",
            "Reconnect Antigravity in Settings → Agents → Antigravity: Cypher's permission plugin for agy is missing or out of date, so no Antigravity session starts without it.",
            "Antigravity is off on this computer. Turn it on in Settings → Agents → Antigravity (beta).",
        ]
        for (old, new) in zip(oldHost, [signIn, reconnect, off]) {
            XCTAssertEqual(NoticeText.antigravityTurnError(old), NoticeText.antigravityTurnError(new))
        }
        let runtime =
            "Antigravity chats need a newer Pi Runtime on this device (one with the Antigravity driver). Cypher installs it automatically when it is available; Settings → Agents → Pi Runtime shows the update."
        XCTAssertEqual(HarnessCatalog.antigravityNote(forError: signIn), "Sign in on the desktop")
        XCTAssertEqual(HarnessCatalog.antigravityNote(forError: reconnect), "Reconnect on the desktop")
        XCTAssertEqual(
            HarnessCatalog.antigravityNote(forError: runtime), "Needs a newer Pi Runtime on the desktop")
        XCTAssertNil(HarnessCatalog.antigravityNote(forError: off))
        XCTAssertNil(HarnessCatalog.antigravityNote(forError: missing))
        // An older host can't decode the id.
        XCTAssertNil(HarnessCatalog.antigravityNote(forError: "unknown variant `antigravity`"))

        XCTAssertEqual(
            NoticeText.antigravityTurnError(signIn),
            "Antigravity needs you to sign in. Sign in on the desktop: Settings → Providers → Antigravity.")
        XCTAssertEqual(
            NoticeText.antigravityTurnError(reconnect),
            "Reconnect Antigravity on the desktop: Settings → Providers → Antigravity.")
        XCTAssertEqual(
            NoticeText.antigravityTurnError(off),
            "Antigravity is off on that computer. Connect it there: Settings → Providers → Antigravity.")
        XCTAssertNil(NoticeText.antigravityTurnError("Claude rate limit warning: 58% used (seven_day)"))
    }

    /// Antigravity chats start only while the host's permission control can
    /// enforce: the picker and the composer say so before the first send,
    /// from `AgyStatus.permissionControl`, and say nothing when it is on or
    /// the host doesn't say (an older host).
    func testThePermissionControlNoteShowsOnlyWhenAgyCantStart() {
        let off = HarnessCatalog.antigravityControlNote("off")
        XCTAssertEqual(
            off,
            "Antigravity chats start only while permission control is on: Cypher decides every Antigravity tool call.")
        XCTAssertEqual(
            HarnessCatalog.antigravityControlNote("unavailable"),
            "Antigravity chats can\u{2019}t start on this device: its permission control can\u{2019}t sandbox here.")
        XCTAssertNil(HarnessCatalog.antigravityControlNote("on"))
        XCTAssertNil(HarnessCatalog.antigravityControlNote(nil))
        XCTAssertNil(HarnessCatalog.antigravityControlNote("something-later"))
        XCTAssertEqual(AntigravityModels(permissionControl: "off").permissionControl, "off")
    }

    // MARK: Picks and sends

    /// Picks across runtimes (docs/design/antigravity.md §Q1): an agy row
    /// makes an `antigravity` config under the bare id; any other row on an
    /// agy chat is Pi's (a Claude-subscription one too: the host moves it on
    /// to Claude); the existing Pi/Claude picks are unchanged.
    func testPicksAcrossRuntimes() {
        XCTAssertEqual(
            HarnessCatalog.configPick("antigravity/gemini-4-hydrogen", harness: "pi").harness, "antigravity")
        XCTAssertEqual(
            HarnessCatalog.configPick("antigravity/gemini-4-hydrogen", harness: "pi").model, "gemini-4-hydrogen")
        XCTAssertEqual(
            HarnessCatalog.configPick("antigravity/gemini-4-hydrogen", harness: "claude-code").harness, "antigravity")
        XCTAssertEqual(
            HarnessCatalog.configPick("antigravity/gemini-4-hydrogen", harness: "antigravity").model,
            "gemini-4-hydrogen")
        XCTAssertEqual(HarnessCatalog.configPick("anthropic/claude-opus-5-5", harness: "antigravity").harness, "pi")
        XCTAssertEqual(
            HarnessCatalog.configPick("claude-bridge/claude-opus-5-5", harness: "antigravity").model,
            "claude-bridge/claude-opus-5-5")
        // Unchanged rules.
        XCTAssertEqual(HarnessCatalog.configPick("anthropic/claude-opus-5-5", harness: "pi").harness, "pi")
        XCTAssertEqual(
            HarnessCatalog.configPick("claude-bridge/claude-opus-5-5", harness: "claude-code").model, "claude-opus-5-5")
        XCTAssertEqual(HarnessCatalog.configPick("anthropic/claude-opus-5-5", harness: "claude-code").harness, "pi")

        XCTAssertTrue(HarnessCatalog.crossesRuntime(from: "antigravity", to: "pi"))
        XCTAssertTrue(HarnessCatalog.crossesRuntime(from: "pi", to: "antigravity"))
        XCTAssertTrue(HarnessCatalog.crossesRuntime(from: "claude-code", to: "antigravity"))
        XCTAssertFalse(HarnessCatalog.crossesRuntime(from: "antigravity", to: "antigravity"))
        XCTAssertFalse(HarnessCatalog.crossesRuntime(from: "claude-code", to: "pi"))

        let fresh = HarnessCatalog.newChatConfig("antigravity/gemini-4-hydrogen", harness: "pi", reasoning: "low")
        XCTAssertEqual(fresh.harness, "antigravity")
        XCTAssertEqual(fresh.model, "gemini-4-hydrogen")
        XCTAssertEqual(fresh.reasoning, "low")
        XCTAssertEqual(HarnessCatalog.newChatConfig("anthropic/x", harness: "pi", reasoning: nil).harness, "pi")
    }

    private func commands(_ store: SessionStore) -> [[String: LoroValue]] {
        (store.doc.getDeepValue().mapValue?["commands"]?.listValue ?? []).compactMap(\.mapValue)
    }

    private func sentRequest(chat: Chat, pending: ChatConfig?) -> [String: LoroValue]? {
        let store = SessionStore(chatId: chat.id, config: config)
        var sending = chat
        sending.config = HarnessCatalog.sendConfig(row: chat.config, pending: pending)
        XCTAssertTrue(store.sendRun(prompt: "go on", chat: sending))
        return commands(store).last?["payload"]?.mapValue?["request"]?.mapValue
    }

    /// The run command a send queues: moving an agy chat to Pi carries the
    /// pick and `switchRuntime: true`; picking agy on a Pi chat carries
    /// `harness: "antigravity"` and the bare id; a plain agy send carries the
    /// row's config and no switch.
    func testTheSendCarriesThePickAndSwitchRuntime() throws {
        let agy = try storedChat(harness: "antigravity", runtime: "antigravity")
        let toPi = ChatConfig(
            harness: "pi", model: "anthropic/claude-opus-5-5", reasoning: "high", sandbox: "workspace-write")
        let away = try XCTUnwrap(sentRequest(chat: agy, pending: toPi))
        XCTAssertEqual(away["harness"]?.stringValue, "pi")
        XCTAssertEqual(away["model"]?.stringValue, "anthropic/claude-opus-5-5")
        XCTAssertEqual(away["modelOptions"]?.mapValue?["switchRuntime"]?.boolValue, true)

        let stays = try XCTUnwrap(sentRequest(chat: agy, pending: nil))
        XCTAssertEqual(stays["harness"]?.stringValue, "antigravity")
        XCTAssertEqual(stays["model"]?.stringValue, "gemini-4-hydrogen")
        XCTAssertNil(stays["modelOptions"]?.mapValue?["switchRuntime"])

        let pi = try storedChat(harness: "pi", model: "anthropic/claude-opus-5-5")
        let toAgy = HarnessCatalog.newChatConfig("antigravity/gemini-4-hydrogen", harness: "pi", reasoning: "low")
        let onto = try XCTUnwrap(sentRequest(chat: pi, pending: toAgy))
        XCTAssertEqual(onto["harness"]?.stringValue, "antigravity")
        XCTAssertEqual(onto["model"]?.stringValue, "gemini-4-hydrogen")
        XCTAssertEqual(onto["reasoning"]?.stringValue, "low")
        XCTAssertNil(onto["modelOptions"]?.mapValue?["switchRuntime"])

        // Once the host has handed the chat off (the row names the picked
        // runtime), the pick is no longer pending.
        XCTAssertNil(HarnessCatalog.livePendingPick(toPi, row: toPi))
        XCTAssertNil(HarnessCatalog.livePendingPick(toAgy, row: agy.config))
        XCTAssertEqual(HarnessCatalog.livePendingPick(toPi, row: agy.config), toPi)
    }

    /// The app model keeps a cross-runtime pick per chat until its row
    /// catches up.
    func testThePendingPickLivesUntilTheRowMoves() throws {
        let app = AppModel()
        var agy = try storedChat(harness: "antigravity", runtime: "antigravity")
        let toPi = ChatConfig(harness: "pi", model: "anthropic/x", reasoning: nil, sandbox: "workspace-write")
        app.pendingRuntimePicks[agy.id] = toPi
        XCTAssertEqual(app.pendingRuntimePick(for: agy), toPi)
        agy.config = toPi
        XCTAssertNil(app.pendingRuntimePick(for: agy))
    }

    /// Round 6 N3: a fresh read of a host's agy permission control (Settings
    /// → Antigravity, or the re-read after a Permissions save) reaches the
    /// composers at once; a host never known to offer agy is left alone.
    func testAFreshAgyStatusReachesTheComposers() {
        let app = AppModel()
        app.noteAntigravityControl("off", deviceId: "mac")
        XCTAssertNil(app.antigravityControl["mac"], "not known to offer agy")
        app.antigravityControl["mac"] = "on"
        app.noteAntigravityControl("off", deviceId: "mac")
        XCTAssertEqual(app.antigravityControl["mac"], "off")
        XCTAssertNotNil(HarnessCatalog.antigravityControlNote(app.antigravityControl["mac"]))
        app.noteAntigravityControl(nil, deviceId: "mac")
        XCTAssertEqual(app.antigravityControl["mac"], "off", "an answer without the field says nothing")
        app.noteAntigravityControl("on", deviceId: "mac")
        XCTAssertNil(HarnessCatalog.antigravityControlNote(app.antigravityControl["mac"]))
    }

    // MARK: Questions and permission asks

    /// agy's `ask_question` (elicitation) reaches the phone as an ordinary
    /// question (agy-acp-v1.json `requests`, the policyAsk without
    /// `permission`): its options are buttons, and a typed answer is sent as
    /// the label the driver files under `qN_other`. A permission ask decodes
    /// as a permission prompt.
    func testAgyQuestionsAndAsksUseTheAskPath() throws {
        let requests = try XCTUnwrap(try agyAcp()["requests"] as? [[String: Any]])
        var questions: [UserInputQuestion] = []
        var asks: [UserInputQuestion] = []
        for request in requests {
            for line in request["lines"] as? [[String: Any]] ?? [] where line["type"] as? String == "policyAsk" {
                let rows = try XCTUnwrap(line["questions"])
                let decoded = try JSONDecoder().decode(
                    [UserInputQuestion].self, from: JSONSerialization.data(withJSONObject: rows))
                for q in decoded {
                    if q.permission == nil { questions.append(q) } else { asks.append(q) }
                }
            }
        }
        let q = try XCTUnwrap(questions.first)
        XCTAssertEqual(q.options, ["Red", "Blue"])
        XCTAssertGreaterThanOrEqual(asks.count, 2)
        XCTAssertTrue(asks.allSatisfy { $0.options.contains("Allow once") && $0.options.contains("Deny") })
        // Every ask's kind is a proto kind (agy's file asks are `access`):
        // the vector itself must never carry one a host can't send.
        for ask in asks {
            XCTAssertTrue(
                PermissionPrompt.kinds.contains(ask.permission?.kind ?? ""),
                "\(ask.header): kind \(ask.permission?.kind ?? "nil") is not a proto permission kind")
        }
        XCTAssertFalse(PermissionPrompt.kinds.contains("write"))
        XCTAssertFalse(PermissionPrompt.kinds.contains("read"))

        var draft = QuestionAnswerDraft()
        draft.select("Blue", for: q)
        XCTAssertEqual(draft.answers(for: [q]).first?.labels, ["Blue"])
        draft.typed[q.id] = "  Green  "
        XCTAssertEqual(draft.answers(for: [q]).first?.labels, ["Green"])

        let store = SessionStore(chatId: "c-agy", config: config)
        XCTAssertTrue(store.respondInput(requestId: "ask-2", answers: draft.answers(for: [q])))
        let row = try XCTUnwrap(commands(store).last)
        XCTAssertEqual(row["kind"]?.stringValue, "respondInput")
        XCTAssertEqual(row["payload"]?.mapValue?["requestId"]?.stringValue, "ask-2")
    }
}

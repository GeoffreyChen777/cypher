// Standalone Foundation runner: tests the real iOS Work v2 Swift model and
// projection sources (`BotRecords.swift`, `ParallelTopics.swift`, etc.) against
// `protocol/vectors/work-v2-v1.json` on macOS without requiring CoreSimulator.
// `scripts/check.sh`'s `macos-test` stage builds and runs it.

import Foundation

// Minimal stubs for UI/harness types referenced by non-vector helpers in
// `BotModels.swift` and `ParallelTopics.swift` so the real iOS model files
// compile standalone on macOS without UIKit/SwiftUI.
enum ChatIndicator: Int, Sendable {
    case idle, working, awaitingInput, completed, errored
}

enum HarnessCatalog {
    static func reasoningLabel(_ level: String) -> String { level }
}

struct PermissionLevel: Equatable, Sendable {
    let sandbox: String
    static func of(sandbox: String?) -> PermissionLevel {
        PermissionLevel(sandbox: sandbox ?? "workspace-write")
    }
}

enum MessagePart {
    case post(id: String, text: String, from: BotPost)
}

struct MessageEntry {
    var id: String
    var parts: [MessagePart]
    var createdAt: Int64
}

enum JSONValue: Codable, Hashable, Sendable {
    case null
    init(from decoder: Decoder) throws { self = .null }
    func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        try c.encodeNil()
    }
}

private func decode<T: Decodable>(_ type: T.Type, _ value: Any) -> T {
    let data = try! JSONSerialization.data(withJSONObject: value, options: .fragmentsAllowed)
    return try! JSONDecoder().decode(type, from: data)
}

private func encodeJSON(_ value: some Encodable) -> Any {
    let data = try! JSONEncoder().encode(value)
    return try! JSONSerialization.jsonObject(with: data, options: .fragmentsAllowed)
}

private func sameJSON(_ a: Any?, _ b: Any?) -> Bool {
    switch (a, b) {
    case (nil, nil), (is NSNull, is NSNull):
        return true
    case (let x as [String: Any], let y as [String: Any]):
        guard x.count == y.count else { return false }
        return x.allSatisfy { k, v in y.keys.contains(k) && sameJSON(v, y[k]) }
    case (let x as [Any], let y as [Any]):
        guard x.count == y.count else { return false }
        return zip(x, y).allSatisfy { sameJSON($0, $1) }
    case (let x as NSNumber, let y as NSNumber):
        // Distinguish booleans from numbers (NSNumber bridges both).
        let xBool = CFGetTypeID(x) == CFBooleanGetTypeID()
        let yBool = CFGetTypeID(y) == CFBooleanGetTypeID()
        guard xBool == yBool else { return false }
        return x == y
    case (let x as String, let y as String):
        return x == y
    default:
        return false
    }
}

private func checkWireCompat(_ root: [String: Any]) {
    let cases = root["wireCompat"] as! [[String: Any]]
    precondition(!cases.isEmpty, "wireCompat empty")
    for c in cases {
        let name = c["name"] as! String
        let work = decode(BotWork.self, c["input"]!)
        precondition(work.kind.rawValue == (c["expectKind"] as! String), "wireCompat \(name): kind")
        precondition(work.isDelegate == (c["expectIsDelegate"] as! Bool), "wireCompat \(name): isDelegate")
        precondition(work.contextEntryId == (c["expectContextEntryId"] as? String), "wireCompat \(name): contextEntryId")
        precondition(work.worktree == (c["expectWorktree"] as? Bool), "wireCompat \(name): worktree")

        let encoded = encodeJSON(work) as! [String: Any]
        for key in c["expectEmittedKeys"] as! [String] {
            precondition(encoded[key] != nil, "wireCompat \(name): expected emitted key '\(key)'")
        }
        for key in c["expectOmittedKeys"] as! [String] {
            precondition(encoded[key] == nil, "wireCompat \(name): expected omitted key '\(key)'")
        }

        let roundTrip = decode(BotWork.self, encoded)
        precondition(roundTrip == work, "wireCompat \(name): round-trip mismatch")
    }
}

private func checkSteerTarget(_ root: [String: Any]) {
    let cases = root["steerTarget"] as! [[String: Any]]
    precondition(!cases.isEmpty, "steerTarget empty")
    for c in cases {
        let name = c["name"] as! String
        let work = decode(BotWork.self, c["work"]!)
        let expect = c["expect"] as? String
        precondition(work.steerTargetChatId == expect, "steerTarget \(name): got \(String(describing: work.steerTargetChatId)) expected \(String(describing: expect))")
    }
}

private func checkSpineProjection(_ root: [String: Any]) {
    let cases = root["spineProjection"] as! [[String: Any]]
    precondition(!cases.isEmpty, "spineProjection empty")
    for c in cases {
        let name = c["name"] as! String
        let topicChatId = c["topicChatId"] as! String
        let asking = Set(c["asking"] as! [String])
        let works = decode([BotWork].self, c["works"]!)
        let routines = decode([BotRoutine].self, c["routines"]!)
        let expect = decode([TopicSpineChild].self, c["expect"]!)
        let actual = topicSpineChildren(
            topicChatId: topicChatId,
            works: works,
            routines: routines
        ) { asking.contains($0) }
        precondition(actual == expect, "spineProjection \(name): \(actual) != \(expect)")
        precondition(sameJSON(encodeJSON(actual), c["expect"]), "spineProjection \(name): wire JSON mismatch")
    }
}

private func checkDisplayLabels(_ root: [String: Any]) {
    let cases = root["displayLabels"] as! [[String: Any]]
    precondition(!cases.isEmpty, "displayLabels empty")
    for c in cases {
        let name = c["name"] as! String
        let work = decode(BotWork.self, c["work"]!)
        let place = c["place"] as? String
        let limitMinutes = (c["limitMinutes"] as? NSNumber)?.intValue
        let now = (c["nowMs"] as! NSNumber).int64Value
        let expect = c["expect"] as! [String: Any]

        precondition(work.progressBadge == (expect["progressBadge"] as? String), "displayLabels \(name): progressBadge")
        precondition(work.stepCountLabel == (expect["stepCountLabel"] as? String), "displayLabels \(name): stepCountLabel")
        precondition(
            work.cardSubtitle(place: place, limitMinutes: limitMinutes) == (expect["cardSubtitle"] as! String),
            "displayLabels \(name): cardSubtitle")
        precondition(
            work.phaseSummary(now: now) == (expect["phaseSummary"] as! String),
            "displayLabels \(name): phaseSummary")
        precondition(
            work.runningStepSummary == (expect["runningStepSummary"] as! String),
            "displayLabels \(name): runningStepSummary")
    }
}

private func checkHistoryProjection(_ root: [String: Any]) {
    let section = root["historyProjection"] as! [String: Any]
    let botId = section["botId"] as! String
    let segments = decode([BotSegment].self, section["segments"]!)
    let works = decode([BotWork].self, section["works"]!)

    for c in section["topicWorksCases"] as! [[String: Any]] {
        let name = c["name"] as! String
        let topicChatId = c["topicChatId"] as! String
        let expectIds = c["expectWorkIds"] as! [String]
        let actual = topicWorks(works: works, botId: botId, topicChatId: topicChatId).map(\.id)
        precondition(actual == expectIds, "topicWorks \(name): \(actual) != \(expectIds)")
    }

    for c in section["cases"] as! [[String: Any]] {
        let name = c["name"] as! String
        let query = c["query"] as! String
        let includeCancelled = c["includeCancelled"] as! Bool
        let expectGroups = decode([TopicWorkGroup].self, c["expectGroups"]!)
        let expectAllWork = decode([WorkHistoryEntry].self, c["expectAllWork"]!)

        let actualGroups = topicWorkGroups(
            works: works, segments: segments, botId: botId, query: query, includeCancelled: includeCancelled)
        precondition(actualGroups == expectGroups, "topicWorkGroups \(name): \(actualGroups) != \(expectGroups)")
        precondition(sameJSON(encodeJSON(actualGroups), c["expectGroups"]), "topicWorkGroups \(name): wire JSON")

        let actualAllWork = allWorkEntries(
            works: works, segments: segments, botId: botId, query: query, includeCancelled: includeCancelled)
        precondition(actualAllWork == expectAllWork, "allWorkEntries \(name): \(actualAllWork) != \(expectAllWork)")
        precondition(sameJSON(encodeJSON(actualAllWork), c["expectAllWork"]), "allWorkEntries \(name): wire JSON")
    }
}

private func checkExtras() {
    // Unknown kind falls back leniently to orchestrate and omits kind on re-encode.
    let unknownRaw = #"{"id":"w-u","botId":"b1","kind":"futureMode","title":"T","chatId":"c1","createdAt":1}"#
    let unknownWork = try! JSONDecoder().decode(BotWork.self, from: Data(unknownRaw.utf8))
    precondition(unknownWork.kind == .orchestrate && !unknownWork.isDelegate, "unknown kind fallback")
    let unknownEncoded = encodeJSON(unknownWork) as! [String: Any]
    precondition(unknownEncoded["kind"] == nil, "unknown kind re-encode omits kind")

    // SteerBotWorkRequest / SteerBotWorkReply camelCase wire parity.
    let req = SteerBotWorkRequest(workId: "w1", prompt: "Focus on tests", messageId: "m1")
    let reqObj = encodeJSON(req) as! [String: Any]
    precondition(reqObj["workId"] as? String == "w1", "steer request workId")
    precondition(reqObj["prompt"] as? String == "Focus on tests", "steer request prompt")
    precondition(reqObj["messageId"] as? String == "m1", "steer request messageId")

    let reqNoId = SteerBotWorkRequest(workId: "w1", prompt: "Go", messageId: nil)
    let reqNoIdObj = encodeJSON(reqNoId) as! [String: Any]
    precondition(reqNoIdObj["messageId"] == nil, "steer request omits nil messageId")

    let reply = try! JSONDecoder().decode(
        SteerBotWorkReply.self,
        from: Data(#"{"workId":"w1","targetChatId":"sess-1","commandId":"cmd-1"}"#.utf8))
    precondition(reply == SteerBotWorkReply(workId: "w1", targetChatId: "sess-1", commandId: "cmd-1"), "steer reply")

    // Spine corner & history helpers.
    let now: Int64 = 1_000_000
    let del = BotWork(
        id: "w-d", botId: "b1", title: "Fix auth",
        steps: [WorkStep(id: "1", title: "Fix auth", state: .running, sessions: ["s1"])],
        state: .running, chatId: "t1", createdAt: now - 12 * 60_000, startedAt: now - 12 * 60_000,
        kind: .delegate)
    precondition(spineWorkCorner(work: del, status: .running, now: now) { _, _ in "ago" } == "12m", "delegate spine corner")
    precondition(workKindCue(del) == "Delegate", "delegate workKindCue")
    precondition(del.canSteer, "delegate canSteer")
    precondition(del.timeFallback(workspace: 240) == 60, "delegate timeFallback")
}

@main
struct WorkV2Vectors {
    static func main() throws {
        let data = try Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1]))
        let root = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        checkWireCompat(root)
        checkSteerTarget(root)
        checkSpineProjection(root)
        checkDisplayLabels(root)
        checkHistoryProjection(root)
        checkExtras()
        print("work-v2 vectors: ok")
    }
}

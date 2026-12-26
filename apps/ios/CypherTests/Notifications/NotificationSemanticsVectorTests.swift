// Shared Phase 1 contract vectors (protocol/vectors/notification-semantics-v1.json),
// also run by crates/proto/tests/notification_semantics_vectors.rs and
// apps/edge/src/notifications/notification-semantics.test.ts.

import XCTest
@testable import Cypher

final class NotificationSemanticsVectorTests: XCTestCase {
    private var vectors: [String: Any] = [:]

    override func setUpWithError() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/notification-semantics-v1.json")
        vectors = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    func testConstantsAndClosedEnumsMatchVectors() throws {
        XCTAssertEqual((vectors["version"] as? NSNumber)?.intValue, 1)

        let constants = try XCTUnwrap(vectors["constants"] as? [String: Any])
        XCTAssertEqual((constants["shortRunMs"] as? NSNumber)?.int64Value, NotificationConstants.shortRunMs)
        XCTAssertEqual(
            (constants["projectNameMaxChars"] as? NSNumber)?.intValue, NotificationConstants.projectNameMaxChars)
        XCTAssertEqual(constants["titleSeparator"] as? String, NotificationConstants.titleSeparator)
        XCTAssertEqual(constants["goalAskPrefix"] as? String, NotificationConstants.goalAskPrefix)

        let eventEntries = try XCTUnwrap(vectors["eventKinds"] as? [[String: Any]])
        XCTAssertEqual(eventEntries.count, NotificationEventKind.allCases.count)
        for (entry, expected) in zip(eventEntries, NotificationEventKind.allCases) {
            XCTAssertEqual(entry["eventKind"] as? String, expected.rawValue)
            XCTAssertEqual(entry["legacyKind"] as? String, expected.legacyKind.rawValue, expected.rawValue)
            XCTAssertEqual(entry["label"] as? String, expected.label, expected.rawValue)
        }

        let sourceKinds = try XCTUnwrap(vectors["sourceKinds"] as? [String])
        XCTAssertEqual(sourceKinds, NotificationSourceKind.allCases.map(\.rawValue))

        let itemKinds = try XCTUnwrap(vectors["itemKinds"] as? [String])
        XCTAssertEqual(itemKinds, NotificationItemKind.allCases.map(\.rawValue))
        XCTAssertTrue(itemKinds.contains("routine"))
    }

    func testEveryClassificationVectorMatchesAndCoversAllEnums() throws {
        let cases = try XCTUnwrap(vectors["classification"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        var coveredEvents = Set<NotificationEventKind>()
        var coveredSources = Set<NotificationSourceKind>()

        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let input = try XCTUnwrap(item["input"] as? [String: Any])
            let expect = try XCTUnwrap(item["expect"] as? [String: Any])

            let trigger = try parseTrigger(input)
            let got = NotificationSemantics.classify(trigger)
            let expectedEvent = try XCTUnwrap(
                (expect["eventKind"] as? String).flatMap(NotificationEventKind.init(rawValue:)), name)
            let expectedSource = try XCTUnwrap(
                (expect["sourceKind"] as? String).flatMap(NotificationSourceKind.init(rawValue:)), name)
            let expectedLegacy = try XCTUnwrap(
                (expect["legacyKind"] as? String).flatMap(NotificationKind.init(rawValue:)), name)
            let expectedItem = (expect["itemKind"] as? String).flatMap(NotificationItemKind.init(rawValue:))

            XCTAssertEqual(got.eventKind, expectedEvent, name)
            XCTAssertEqual(got.sourceKind, expectedSource, name)
            XCTAssertEqual(got.legacyKind, expectedLegacy, name)
            XCTAssertEqual(got.itemKind, expectedItem, name)
            XCTAssertEqual(got.legacyKind, got.eventKind.legacyKind, "legacyKind invariant: \(name)")

            coveredEvents.insert(got.eventKind)
            coveredSources.insert(got.sourceKind)
        }

        for kind in NotificationEventKind.allCases {
            XCTAssertTrue(coveredEvents.contains(kind), "missing classification vector for \(kind.rawValue)")
        }
        for source in NotificationSourceKind.allCases {
            XCTAssertTrue(coveredSources.contains(source), "missing classification vector for \(source.rawValue)")
        }
    }

    func testEveryProjectNameSanitizationVectorMatchesAndPreservesInvariants() throws {
        let cases = try XCTUnwrap(vectors["projectNameSanitization"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)

        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let raw = item["raw"] as? String
            let workspace = try XCTUnwrap(item["workspace"] as? Bool, name)
            let expect = item["expect"] as? String

            let got = NotificationSemantics.sanitizeProjectName(raw, workspace: workspace)
            XCTAssertEqual(got, expect, name)
            if let got {
                XCTAssertLessThanOrEqual(
                    got.unicodeScalars.count, NotificationConstants.projectNameMaxChars, "max chars: \(name)")
                XCTAssertFalse(
                    got.unicodeScalars.contains { $0.properties.generalCategory == .control },
                    "control char: \(name)")
                XCTAssertEqual(got.trimmingCharacters(in: .whitespaces), got, "trimmed: \(name)")
            }
        }
    }

    func testEveryApnsAlertVectorMatchesAndCoversAllEventKinds() throws {
        let cases = try XCTUnwrap(vectors["apnsAlert"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        var coveredEvents = Set<NotificationEventKind>()

        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let input = try XCTUnwrap(item["input"] as? [String: Any])
            let expect = try XCTUnwrap(item["expect"] as? [String: Any])

            let kind = try XCTUnwrap((input["kind"] as? String).flatMap(NotificationKind.init(rawValue:)), name)
            let eventKind = (input["eventKind"] as? String).flatMap(NotificationEventKind.init(rawValue:))
            let sourceKind = (input["sourceKind"] as? String).flatMap(NotificationSourceKind.init(rawValue:))
            let workspace = try XCTUnwrap(input["workspace"] as? Bool, name)
            let rawProjectName = input["projectName"] as? String

            let got = NotificationSemantics.formatApnsAlert(
                kind: kind, eventKind: eventKind, sourceKind: sourceKind,
                workspace: workspace, projectName: rawProjectName)

            XCTAssertEqual(got.title, expect["title"] as? String, "title: \(name)")
            XCTAssertEqual(got.body, expect["body"] as? String, "body: \(name)")
            XCTAssertEqual(got.projectName, expect["projectName"] as? String, "projectName: \(name)")
            XCTAssertFalse(
                got.title.unicodeScalars.contains { $0.properties.generalCategory == .control },
                "control char in title: \(name)")
            XCTAssertFalse(
                got.body.unicodeScalars.contains { $0.properties.generalCategory == .control },
                "control char in body: \(name)")
            if workspace || sourceKind?.isWorkspace == true {
                XCTAssertNil(got.projectName, "workspace omits projectName: \(name)")
            }
            if let eventKind { coveredEvents.insert(eventKind) }
        }

        for kind in NotificationEventKind.allCases {
            XCTAssertTrue(coveredEvents.contains(kind), "missing apnsAlert vector for \(kind.rawValue)")
        }
    }

    func testEveryGatingVectorMatches() throws {
        let cases = try XCTUnwrap(vectors["gating"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)

        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let input = try XCTUnwrap(item["input"] as? [String: Any])
            let expect = try XCTUnwrap(item["expect"] as? [String: Any])
            let settingsDict = try XCTUnwrap(input["settings"] as? [String: Any], name)

            let eventKind = try XCTUnwrap(
                (input["eventKind"] as? String).flatMap(NotificationEventKind.init(rawValue:)), name)
            let sourceKind = try XCTUnwrap(
                (input["sourceKind"] as? String).flatMap(NotificationSourceKind.init(rawValue:)), name)
            let projectId = try XCTUnwrap(input["projectId"] as? String, name)
            let child = input["child"] as? Bool ?? false
            let standingRoutine = input["standingRoutine"] as? Bool ?? false
            let durationMs = (input["durationMs"] as? NSNumber)?.int64Value

            let settings = NotificationPreferences(
                completed: try XCTUnwrap(settingsDict["completed"] as? Bool, name),
                failed: try XCTUnwrap(settingsDict["failed"] as? Bool, name),
                input: try XCTUnwrap(settingsDict["input"] as? Bool, name),
                subagents: try XCTUnwrap(settingsDict["subagents"] as? Bool, name),
                standingRoutines: try XCTUnwrap(settingsDict["standingRoutines"] as? Bool, name),
                mutedProjects: try XCTUnwrap(settingsDict["mutedProjects"] as? [String], name))

            let got = NotificationSemantics.evaluateGate(
                NotificationGateInput(
                    eventKind: eventKind, sourceKind: sourceKind, projectId: projectId,
                    child: child, standingRoutine: standingRoutine, durationMs: durationMs),
                settings: settings)

            let expectedAllow = try XCTUnwrap(expect["allow"] as? Bool, name)
            let expectedReason = (expect["reason"] as? String).flatMap(NotificationDropReason.init(rawValue:))
            XCTAssertEqual(got.allow, expectedAllow, "allow: \(name)")
            XCTAssertEqual(got.reason, expectedReason, "reason: \(name)")
        }
    }

    private func parseTrigger(_ input: [String: Any]) throws -> NotificationTrigger {
        let trigger = try XCTUnwrap(input["trigger"] as? String)
        switch trigger {
        case "session":
            let chatRole = try XCTUnwrap(
                (input["chatRole"] as? String).flatMap(NotificationSourceKind.init(rawValue:)))
            let outcome = try XCTUnwrap((input["outcome"] as? String).flatMap(NotificationKind.init(rawValue:)))
            let ask: NotificationAskMeta?
            if let askDict = input["ask"] as? [String: Any] {
                ask = NotificationAskMeta(
                    requestId: try XCTUnwrap(askDict["requestId"] as? String),
                    permission: (askDict["permission"] as? String).flatMap(NotificationPermissionKind.init(rawValue:)),
                    tone: (askDict["tone"] as? String).flatMap(NotificationPermissionTone.init(rawValue:)),
                    fromChatId: askDict["fromChatId"] as? String,
                    hasGoal: askDict["hasGoal"] as? Bool ?? false)
            } else {
                ask = nil
            }
            return .session(chatRole: chatRole, outcome: outcome, ask: ask)
        case "plan":
            let workState = try XCTUnwrap(
                (input["workState"] as? String).flatMap(NotificationWorkOutcome.init(rawValue:)))
            return .plan(workState: workState)
        case "approval":
            return .approval(
                hasWorkId: input["hasWorkId"] as? Bool ?? false,
                fromRoutine: input["fromRoutine"] as? Bool ?? false)
        case "review":
            return .review
        case "routine":
            let scheduleKind = try XCTUnwrap(
                (input["scheduleKind"] as? String).flatMap(NotificationScheduleKind.init(rawValue:)))
            let outcome = try XCTUnwrap(
                (input["outcome"] as? String).flatMap(NotificationRoutineOutcome.init(rawValue:)))
            return .routine(scheduleKind: scheduleKind, outcome: outcome)
        default:
            XCTFail("unknown trigger: \(trigger)")
            return .review
        }
    }
}

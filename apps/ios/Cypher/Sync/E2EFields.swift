// Sealed registry fields: the iOS port of crates/e2e/src/fields.rs — which
// fields of which row kinds are sealed, the plaintext stand-in each keeps, and
// the rule for plain writes from shipped clients (docs/design/e2e-chats.md
// §6.1–6.2). The table and its cases are pinned by
// protocol/vectors/e2e-rows-v1.json (`registryFields`), which the Rust
// implementation generates (protocol/README.md).
//
// Readers unseal a row before decoding it; writers seal before writing.
// Values are JSON as `JSONSerialization` gives them.

import Foundation

/// What sealed values opened to, kept by a reader (E2EKeyCache): the
/// plaintext of one ciphertext under one binding never changes.
protocol E2EFieldCache: AnyObject {
    func cachedField(_ slot: String) -> Any?
    func cacheField(_ slot: String, _ value: Any)
}

enum E2EStandIn: Equatable {
    /// A placeholder shipped clients show.
    case text(String)
    /// `null` in an optional field.
    case null
    /// `null` in a required field: shipped decoders drop the record.
    case omit
    /// A fixed JSON literal.
    case value(String)
    /// The object reduced to `keep`, plus `set` (key → JSON literal).
    case keep([String], set: [String: String])
    /// The same for each object of an array.
    case keepEach([String], set: [String: String])

    private static func literal(_ json: String) -> Any {
        (try? JSONSerialization.jsonObject(with: Data(json.utf8), options: [.fragmentsAllowed])) ?? NSNull()
    }

    private static func project(_ value: Any, keep: [String], set: [String: String]) -> Any {
        guard let object = value as? [String: Any] else { return value }
        var out: [String: Any] = [:]
        for key in keep { if let kept = object[key] { out[key] = kept } }
        for (key, json) in set { out[key] = literal(json) }
        return out
    }

    /// The stand-in written in place of `value`.
    func of(_ value: Any) -> Any {
        switch self {
        case .text(let text): return text
        case .null, .omit: return NSNull()
        case .value(let json): return Self.literal(json)
        case .keep(let keep, let set): return Self.project(value, keep: keep, set: set)
        case .keepEach(let keep, let set):
            guard let items = value as? [Any] else { return value }
            return items.map { Self.project($0, keep: keep, set: set) }
        }
    }

    /// Whether a plain value carries nothing the stand-in would drop. Absent
    /// and `null` hide nothing.
    func isStandIn(_ value: Any?) -> Bool {
        guard let value, !(value is NSNull) else { return true }
        return E2EFields.same(value, of(value))
    }

    /// The vectors' shape: `{text}`, `{null}`, `{omit}`, `{value}`,
    /// `{keep, set}`, `{keepEach, set}`.
    var json: [String: Any] {
        let literals = { (set: [String: String]) in set.mapValues { Self.literal($0) } }
        switch self {
        case .text(let text): return ["text": text]
        case .null: return ["null": true]
        case .omit: return ["omit": true]
        case .value(let json): return ["value": Self.literal(json)]
        case .keep(let keep, let set): return ["keep": keep, "set": literals(set)]
        case .keepEach(let keep, let set): return ["keepEach": keep, "set": literals(set)]
        }
    }
}

struct E2ERowRule {
    enum KeyOf: String {
        /// The row's own `e2e` field.
        case own
        /// The `chats` row with the same id.
        case chat
        /// The `bots` row named by `botId`.
        case bot
        case none
    }

    let kind: String
    let key: KeyOf
    let sealed: [(field: String, standIn: E2EStandIn)]
    let plain: [String]

    func standIn(_ field: String) -> E2EStandIn? {
        sealed.first { $0.field == field }?.standIn
    }

    var json: [String: Any] {
        [
            "kind": kind, "key": key.rawValue,
            "sealed": sealed.map { ["field": $0.field, "standIn": $0.standIn.json] as [String: Any] },
            "plain": plain,
        ]
    }
}

/// What a reader makes of an encrypted row.
struct E2EUnsealed {
    var fields: [String: Any]
    /// Sealed fields holding a plain value: the row's writer seals them
    /// again (§6.2).
    var reseal: [String] = []
    /// Sealed fields that didn't open: the stand-in is shown.
    var failed: [(field: String, refusal: E2ERefusal)] = []
}

enum E2EFields {
    static let chatTitle = "加密聊天"
    static let chatPreview = "加密聊天，更新 Cypher 后查看"
    static let workspaceName = "加密工作区"

    private static let decision = E2EStandIn.keep(["approve", "at"], set: [:])

    /// Every registry row kind, as `SEALED_FIELDS` in Rust.
    static let table: [E2ERowRule] = [
        E2ERowRule(
            kind: "devices", key: .none, sealed: [],
            plain: ["id", "name", "platform", "lastSeenAt", "createdAt", "version", "caps"]),
        E2ERowRule(
            kind: "spaces", key: .none, sealed: [],
            plain: [
                "id", "deviceId", "path", "name", "gitDetected", "gitCheckedAt", "checkoutId", "createdAt", "pinned",
                "icon", "color",
            ]),
        E2ERowRule(
            kind: "chats", key: .own,
            sealed: [
                ("title", .text(chatTitle)), ("lastMessagePreview", .text(chatPreview)),
                (
                    "child",
                    .keep(
                        ["parentChatId", "parentRunId", "agent", "mode", "toolCallId"],
                        set: ["task": "\"\"", "profile": "{\"systemPrompt\":\"\"}"])
                ),
            ],
            plain: [
                "id", "deviceId", "archived", "cwd", "branch", "checkoutId", "config", "lastMessageAt", "createdAt",
                "harnessSessionId", "harnessSessionCwd", "spaceId", "lastSeenAt", "roomGen", "bot", "memory",
                "startedBy", "pinned", "runtime", "e2e", "encryptRequestedAt",
            ]),
        E2ERowRule(
            kind: "sessions", key: .chat,
            sealed: [
                (
                    "subagents",
                    .keepEach(
                        [
                            "runId", "toolCallId", "agent", "mode", "status", "startedAt", "updatedAt", "endedAt",
                            "childChatId",
                        ], set: ["task": "\"\""])
                ),
                ("progress", .null), ("notice", .null), ("recovery", .null),
                ("asking", .keep(["requestId", "askedAt", "fromChatId", "permission", "tone"], set: [:])),
            ],
            plain: ["chatId", "deviceId", "status", "startedAt", "updatedAt", "contextUsage", "throughput"]),
        E2ERowRule(
            kind: "bots", key: .own, sealed: [("name", .text(workspaceName)), ("instructions", .null)],
            plain: [
                "id", "icon", "color", "hostDeviceId", "chatId", "scope", "capabilities", "paused", "createdAt",
                "plans", "sessionChoice", "topics", "botRoomId", "migratedAt", "e2e",
            ]),
        E2ERowRule(
            kind: "botWork", key: .bot,
            sealed: [
                ("title", .omit), ("instruction", .omit), ("summary", .omit), ("steps", .omit), ("result", .omit),
                ("steered", .omit), ("levelQuote", .omit), ("decision", decision),
            ],
            plain: [
                "id", "botId", "kind", "contextEntryId", "worktree", "state", "chatId", "toolCallId", "threadChatId",
                "createdAt", "startedAt", "endedAt", "stopRequestedAt", "notify", "timeLimitMinutes",
                "timeAddedMinutes", "warnedAt", "coordinatorChoice", "bodyRev", "resultRev", "level", "proposedLevel",
                "appliedLevel", "lastSeenAt",
            ]),
        E2ERowRule(
            kind: "botNotes", key: .bot,
            sealed: [("text", .omit), ("source", .keep(["kind", "chatId"], set: [:]))],
            plain: ["id", "botId", "createdAt", "updatedAt"]),
        E2ERowRule(
            kind: "botRoutines", key: .bot,
            sealed: [
                ("name", .omit), ("prompt", .omit), ("runNote", .omit),
                ("lastRun", .keep(["at", "endedAt", "outcome", "chatId", "manual"], set: [:])),
            ],
            plain: [
                "id", "botId", "target", "model", "thinking", "fast", "schedule", "enabled", "writeNotes",
                "workDirectly", "createdAt", "updatedAt", "runRequestedAt", "threadChatId", "manualChatId",
                "worktreePath", "nextRunAt", "topicChatId", "lastSeenRunAt",
            ]),
        E2ERowRule(
            kind: "botActivity", key: .bot, sealed: [("text", .omit)],
            plain: ["id", "botId", "at", "kind", "chatId", "workId", "spaceId"]),
        E2ERowRule(
            kind: "botApprovals", key: .bot, sealed: [("action", .omit), ("reason", .omit), ("decision", decision)],
            plain: ["id", "botId", "threadChatId", "workId", "createdAt", "state"]),
        E2ERowRule(
            kind: "botConnections", key: .none, sealed: [],
            plain: [
                "id", "botId", "peer", "createdAt", "replyMode", "scope", "revokeRequestedAt", "revokedAt",
                "threadChatId", "lastExchangeAt",
            ]),
        E2ERowRule(
            kind: "botInvites", key: .none, sealed: [],
            plain: ["id", "botId", "createdAt", "expiresAt", "uses", "maxUses", "revokeRequestedAt", "revokedAt"]),
        E2ERowRule(
            kind: "botExchanges", key: .bot,
            sealed: [("question", .omit), ("answer", .omit), ("review", .keep(["send", "at"], set: [:]))],
            plain: ["id", "botId", "connectionId", "direction", "state", "askedAt", "answeredAt"]),
        E2ERowRule(
            kind: "botShortcuts", key: .bot, sealed: [("label", .omit), ("request", .omit)],
            plain: ["id", "botId", "icon", "order", "createdAt", "updatedAt"]),
        E2ERowRule(
            kind: "botSegments", key: .bot, sealed: [("title", .null), ("summary", .null)],
            plain: [
                "id", "botId", "chatId", "seq", "state", "reason", "openedAt", "closedAt", "range", "firstAt", "lastAt",
                "entries", "ownerMessages", "bytes", "summaryState", "pass", "seal", "prev", "next", "worktreePath",
            ]),
        E2ERowRule(
            kind: "botDecisions", key: .bot,
            sealed: [("text", .omit), ("words", .omit), ("edit", .keep(["at"], set: [:]))],
            plain: [
                "id", "botId", "at", "recordedAt", "source", "segmentId", "chatId", "entryId", "supersedes",
                "supersededBy", "undo",
            ]),
        E2ERowRule(
            kind: "memoryStores", key: .own,
            sealed: [
                ("preview", .value("\"\"")), ("held", .value("[]")), ("decided", .value("[]")),
                (
                    "lastPass",
                    .keep(
                        ["id", "at", "endedAt", "outcome", "changes", "tokens", "chatId", "sources", "manual", "undo"],
                        set: [:])
                ),
            ],
            plain: [
                "id", "scope", "hostDeviceId", "files", "bytes", "archiveFiles", "archiveBytes", "pending",
                "createdAt", "updatedAt", "consolidation", "month", "passRequestedAt", "reclaimRequestedAt", "e2e",
            ]),
        E2ERowRule(
            kind: "customCommands", key: .none, sealed: [],
            plain: ["id", "name", "description", "argumentHint", "body", "scope", "createdAt", "updatedAt"]),
    ]

    static func rule(_ kind: String) -> E2ERowRule? {
        table.first { $0.kind == kind }
    }

    static func sealedName(_ field: String) -> String {
        field + "Sealed"
    }

    /// A write of `kind` to a switched row this device has no write key for
    /// (protocol/vectors/sealed-writes-v1.json; `seal_set` in
    /// crates/doc/src/registry/sealing.rs). `write` goes out now: the plain
    /// fields, and each cleared sealed field with its sealed twin cleared (a
    /// clear needs no key, and a stale sealed value must not outlive it).
    /// `held` waits for the key. `dropped` is a value that is its own
    /// stand-in: what a read without the key gives, which sealed later would
    /// replace the real value. Nothing goes out in plaintext.
    static func keylessWrite(kind: String, fields: [String: Any]) -> (
        write: [String: Any], held: [String: Any], dropped: [String]
    ) {
        guard let rule = rule(kind) else { return (fields, [:], []) }
        var write: [String: Any] = [:]
        var held: [String: Any] = [:]
        var dropped: [String] = []
        for (field, value) in fields {
            guard let standIn = rule.standIn(field) else {
                write[field] = value
                continue
            }
            if value is NSNull {
                write[field] = NSNull()
                write[sealedName(field)] = NSNull()
            } else if standIn.isStandIn(value) {
                dropped.append(field)
            } else {
                held[field] = value
            }
        }
        return (write, held, dropped.sorted())
    }

    /// JSON equality of two `JSONSerialization` values.
    static func same(_ a: Any?, _ b: Any?) -> Bool {
        let a = a ?? NSNull()
        let b = b ?? NSNull()
        return (a as AnyObject).isEqual(b as AnyObject)
    }

    /// The bytes a sealed field's plaintext holds: compact JSON, sorted keys.
    static func json(_ value: Any) throws -> Data {
        try JSONSerialization.data(
            withJSONObject: value, options: [.fragmentsAllowed, .sortedKeys, .withoutEscapingSlashes])
    }

    /// The fields of a registry write with every sealed field of `kind`
    /// sealed under `key`: `fSealed` holds the ciphertext, `f` its stand-in.
    /// A `null` value is written as it is, with `fSealed: null`. `nonce` only
    /// for the vectors.
    static func sealFields(
        kind: String, rowId: String, fields: [String: Any], key: E2EContentKey, nonce: (String) -> Data? = { _ in nil }
    ) throws -> [String: Any] {
        guard let rule = rule(kind) else { return fields }
        var out: [String: Any] = [:]
        for (field, value) in fields {
            guard let standIn = rule.standIn(field) else {
                out[field] = value
                continue
            }
            if value is NSNull {
                out[field] = NSNull()
                out[sealedName(field)] = NSNull()
                continue
            }
            out[sealedName(field)] = try E2EEnvelope.sealField(
                json(value), key: key, rowKind: kind, rowId: rowId, fieldName: field, nonce: nonce(field))
            out[field] = standIn.of(value)
        }
        return out
    }

    /// Unseal a row before it is decoded. §6.2: a plain value newer than its
    /// sealed field (registry HLCs compare as strings) that isn't the
    /// stand-in is a shipped client's write — shown, and resealed by the
    /// row's writer; a plain value in an encrypted row with no sealed one is
    /// resealed too.
    ///
    /// `cache` (optional) keeps what each sealed value opened to: the
    /// plaintext of one ciphertext under one binding never changes.
    static func unsealFields(
        kind: String, rowId: String, fields: [String: Any], clocks: [String: Any], keys: [E2EContentKey],
        encrypted: Bool, cache: E2EFieldCache? = nil
    ) -> E2EUnsealed {
        var out = E2EUnsealed(fields: fields)
        guard let rule = rule(kind) else { return out }
        func newer(_ a: String, _ b: String) -> Bool {
            guard let a = clocks[a] as? String else { return false }
            guard let b = clocks[b] as? String else { return true }
            return a > b
        }
        for (field, standIn) in rule.sealed {
            let name = sealedName(field)
            let plainIsStandIn = standIn.isStandIn(fields[field])
            let sealed = out.fields.removeValue(forKey: name)
            guard let text = sealed as? String else {
                if encrypted && !plainIsStandIn { out.reseal.append(field) }
                continue
            }
            if newer(field, name) && !plainIsStandIn {
                out.reseal.append(field)
                continue
            }
            let slot = "\(kind)/\(rowId)/\(field)/\(text)"
            if let cached = cache?.cachedField(slot) {
                out.fields[field] = cached
                continue
            }
            do {
                let bytes = try E2EEnvelope.openField(text, keys: keys, rowKind: kind, rowId: rowId, fieldName: field)
                let value = try JSONSerialization.jsonObject(with: bytes, options: [.fragmentsAllowed])
                out.fields[field] = value
                cache?.cacheField(slot, value)
            } catch let refusal as E2ERefusal {
                out.failed.append((field, refusal))
            } catch {
                out.failed.append((field, .malformed))
            }
        }
        return out
    }
}

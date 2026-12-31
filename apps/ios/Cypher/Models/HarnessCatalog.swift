// Display metadata only. Available models always come from the target engine.
import Foundation
import Observation

struct HarnessInfo: Identifiable, Hashable {
    let id: String
    let label: String
}

struct ModelOptionChoice: Identifiable, Hashable, Codable, Sendable {
    let id: String
    let label: String
}

struct ModelOption: Identifiable, Hashable, Codable, Sendable {
    let id: String
    let label: String
    let choices: [ModelOptionChoice]
    let defaultChoice: String
}

struct ModelInfo: Identifiable, Hashable, Sendable {
    let id: String
    let label: String
    let description: String?
    let reasoningLevels: [String]
    var options: [ModelOption] = []
    /// The row's group detail, said once in the picker's group header (the
    /// host's `groupDetail`; agy: the account tier's name, audit A16c).
    var groupDetail: String? = nil
}

/// Which left-rail pane the model picker displays when not searching.
enum ModelPickerRail: Hashable, Sendable {
    case favorites
    case provider(String)
}

enum HarnessCatalog {
    static let harnesses = [HarnessInfo(id: "pi", label: "Pi")]
    static func label(for harness: String) -> String {
        ["pi": "Pi", "claude-code": "Claude Code", "codex": "Codex", antigravity: "Antigravity"][harness] ?? harness
    }

    /// Desktop parity (`pickers/pure.rs::default_reasoning`): prefer High,
    /// then Medium, else the ladder's first entry.
    static func defaultReasoning(for model: ModelInfo) -> String? {
        if model.reasoningLevels.contains("high") { return "high" }
        if model.reasoningLevels.contains("medium") { return "medium" }
        return model.reasoningLevels.first
    }

    /// The level a model chip shows: the chosen one when the model takes it,
    /// else the model's default; nil for a model without levels (no chip).
    static func chipReasoning(for model: ModelInfo?, chosen: String?) -> String? {
        guard let model, !model.reasoningLevels.isEmpty else { return nil }
        if let chosen, model.reasoningLevels.contains(chosen) { return chosen }
        return defaultReasoning(for: model)
    }

    static func reasoningLabel(_ level: String) -> String {
        switch level {
        case "minimal": return "Minimal"
        case "low": return "Low"
        case "medium": return "Medium"
        case "high": return "High"
        case "xhigh": return "X-High"
        case "max": return "Max"
        case "ultra": return "Ultra"
        case "ultracode": return "Ultracode"
        case "ultrathink": return "Ultrathink"
        default: return level.capitalized
        }
    }

    /// Compact tick label under the Thinking slider (`pickers/slider.rs::reasoning_tick_label`):
    /// keeps 5+ step ladders crisp while the header shows the full `reasoningLabel`.
    static func reasoningTickLabel(_ level: String, compact: Bool) -> String {
        guard compact else { return reasoningLabel(level) }
        switch level {
        case "minimal": return "Min"
        case "low": return "Low"
        case "medium": return "Med"
        case "high": return "High"
        case "xhigh": return "XHigh"
        case "max": return "Max"
        case "ultra": return "Ultra"
        case "ultracode": return "UCode"
        case "ultrathink": return "UThink"
        default: return reasoningLabel(level)
        }
    }

    // MARK: Model options & catalog hygiene (`pickers/pure.rs`)

    /// Display-side model-list hygiene (`pickers/pure.rs::normalize_model_rows`):
    /// drops a `"default"` alias row when a real row exists, and folds an
    /// orphan `<model>[1m]` / `<model>-1m` variant onto its base id with a
    /// `contextWindow` option pinned to `"1m"` (or drops the variant when the
    /// base row is already present). Idempotent over already-clean lists.
    static func normalizeModelRows(_ models: [ModelInfo]) -> [ModelInfo] {
        func strip1m(_ id: String) -> String? {
            if id.hasSuffix("[1m]") { return String(id.dropLast(4)) }
            if id.hasSuffix("-1m") { return String(id.dropLast(3)) }
            return nil
        }
        let ids = models.map(\.id)
        let hasReal = ids.contains { $0.caseInsensitiveCompare("default") != .orderedSame }
        return models.compactMap { original in
            if hasReal, original.id.caseInsensitiveCompare("default") == .orderedSame {
                return nil
            }
            var model = original
            if let base = strip1m(model.id) {
                if ids.contains(base) {
                    return nil
                }
                var label = model.label
                if let range = label.range(of: " (", options: .backwards), label.hasSuffix(")") {
                    label = String(label[..<range.lowerBound])
                    while label.hasSuffix(" ") {
                        label.removeLast()
                    }
                }
                var options = model.options
                if !options.contains(where: { $0.id == "contextWindow" }) {
                    options.append(
                        ModelOption(
                            id: "contextWindow",
                            label: "Context Window",
                            choices: [
                                ModelOptionChoice(id: "200k", label: "200K"),
                                ModelOptionChoice(id: "1m", label: "1M"),
                            ],
                            defaultChoice: "1m"))
                }
                model = ModelInfo(
                    id: base,
                    label: label,
                    description: model.description,
                    reasoningLevels: model.reasoningLevels,
                    options: options,
                    groupDetail: model.groupDetail)
            }
            return model
        }
    }

    /// Identifies a binary toggle-style `ModelOption` (2 choices where one is a
    /// baseline/off value) and returns `(off, on)`. Peer binary options like
    /// `Agent` / `Plan` and multi-choice options return `nil`.
    static func binaryToggleOption(_ option: ModelOption) -> (off: ModelOptionChoice, on: ModelOptionChoice)? {
        guard option.choices.count == 2 else { return nil }
        let baselines: Set<String> = [
            "normal", "standard", "off", "none", "disabled", "default", "false", "200k",
        ]
        func isBaseline(_ choice: ModelOptionChoice) -> Bool {
            let id = choice.id.trimmingCharacters(in: .whitespaces).lowercased()
            let label = choice.label.trimmingCharacters(in: .whitespaces).lowercased()
            return baselines.contains(id) || baselines.contains(label)
        }
        let a = option.choices[0]
        let b = option.choices[1]
        switch (isBaseline(a), isBaseline(b)) {
        case (true, false): return (a, b)
        case (false, true): return (b, a)
        default: return nil
        }
    }

    /// Concise label shown on a binary toggle pill (`Fast`, `1M`, or the
    /// option's own label when the `on` choice is a generic `"On"` / `"Enabled"`).
    static func binaryTogglePillLabel(option: ModelOption, onChoice: ModelOptionChoice) -> String {
        let genericOn: Set<String> = ["on", "enabled", "true", "yes"]
        let lower = onChoice.label.trimmingCharacters(in: .whitespaces).lowercased()
        return genericOn.contains(lower) ? option.label : onChoice.label
    }

    /// The effective choice id for `option`: the saved explicit choice if valid
    /// on this option, else `option.defaultChoice`.
    static func effectiveChoiceId(for option: ModelOption, in selections: [String: JSONValue]) -> String {
        if let id = selections[option.id]?.stringValue, option.choices.contains(where: { $0.id == id }) {
            return id
        }
        return option.defaultChoice
    }

    /// Concise muted suffix rendered inside `ModelChip` (`"High"`, `"High · Fast"`,
    /// `"High · 1M · Fast"`): shows the effective reasoning level plus active
    /// non-baseline option picks without cluttering the chip with defaults.
    static func modelChipTraitsSuffix(
        model: ModelInfo?, reasoning: String?, selections: [String: JSONValue]
    ) -> String? {
        var parts: [String] = []
        if let reasoning {
            parts.append(reasoningLabel(reasoning))
        }
        if let model {
            for option in model.options {
                let choiceId = effectiveChoiceId(for: option, in: selections)
                if let (_, on) = binaryToggleOption(option) {
                    if choiceId == on.id {
                        parts.append(binaryTogglePillLabel(option: option, onChoice: on))
                    }
                } else if choiceId != option.defaultChoice,
                    let choice = option.choices.first(where: { $0.id == choiceId })
                {
                    parts.append(choice.label)
                }
            }
        }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    /// Drops model-option picks that do not apply to `model` (while keeping
    /// `switchRuntime` and any explicit non-default pick still valid on `model`).
    static func prunedModelOptions(_ existing: [String: JSONValue], for model: ModelInfo) -> [String: JSONValue] {
        var result: [String: JSONValue] = [:]
        if let switchRuntime = existing[switchRuntimeOption] {
            result[switchRuntimeOption] = switchRuntime
        }
        for option in model.options {
            guard let id = existing[option.id]?.stringValue,
                id != option.defaultChoice,
                option.choices.contains(where: { $0.id == id })
            else { continue }
            result[option.id] = .string(id)
        }
        return result
    }

    /// Applies one option choice toggle onto `existing`: removes the key when
    /// returning to `option.defaultChoice`, otherwise writes `.string(choiceId)`.
    static func updatingModelOption(
        _ existing: [String: JSONValue], option: ModelOption, choiceId: String
    ) -> [String: JSONValue] {
        var next = existing
        if choiceId == option.defaultChoice {
            next.removeValue(forKey: option.id)
        } else {
            next[option.id] = .string(choiceId)
        }
        return next
    }

    /// What a thinking level does, in a few words (the model picker's hint).
    static func reasoningHint(_ level: String) -> String? {
        switch level {
        case "minimal": return "Quickest, lightest touch"
        case "low": return "Fastest responses"
        case "medium": return "Balanced speed and depth"
        case "high": return "Thorough reasoning"
        case "xhigh": return "Extended reasoning"
        case "max": return "Maximum reasoning budget"
        case "ultra": return "Highest Codex tier"
        case "ultracode": return "X-High plus the ultracode setting"
        case "ultrathink": return "Deep-thinking prompt mode"
        default: return nil
        }
    }

    // MARK: Providers (the desktop picker's rail, ported)

    /// One provider group of the catalog, in first-appearance order.
    struct ProviderGroup: Identifiable, Equatable {
        let id: String
        let name: String
        let models: [ModelInfo]

        /// The header over this group's card: its name, then its one detail
        /// when its rows carry one ("Antigravity · Google AI Ultra").
        var heading: String { HarnessCatalog.groupHeading(provider: id, details: models.map(\.groupDetail)) }
        /// Whether the header says more than the rail chip's name.
        var hasDetail: Bool { heading != name }
    }

    /// A model group's header (protocol/vectors/model-group-headers-v1.json,
    /// desktop `pickers::pure::model_list_heading`): the provider's name, then
    /// the first non-blank detail of its rows.
    static func groupHeading(provider: String, details: [String?]) -> String {
        let name = providerName(provider)
        let detail = details.lazy.compactMap { $0?.trimmingCharacters(in: .whitespaces) }.first { !$0.isEmpty }
        guard let detail else { return name }
        return "\(name) · \(detail)"
    }

    /// Model ids are `provider/model` (the engine prefixes them); a bare or
    /// `unknown` prefix files under "Other" — same rule as the desktop.
    static func providerId(of modelId: String) -> String {
        guard let slash = modelId.firstIndex(of: "/") else { return "other" }
        let provider = String(modelId[..<slash])
        return provider.isEmpty || provider == "unknown" ? "other" : provider
    }

    static func providerName(_ id: String) -> String {
        switch id {
        case "anthropic", "claude-code": return "Claude"
        // Told apart from an Anthropic API key's "Claude" (pickers.rs).
        case claudeSubscriptionProvider: return "Claude subscription"
        case "openai-codex", "openai": return "ChatGPT"
        case "devin": return "Devin"
        case antigravity: return "Antigravity"
        case "demo": return "Demo"
        case "other": return "Other"
        default: return id
        }
    }

    /// Heading above the model list (`pickers/pure.rs::model_list_heading` +
    /// `render.rs:897-911`): `"Search"`, `"Favorites"`, or the viewed provider's
    /// heading (`"Claude subscription"`, `"Antigravity · Google AI Ultra"`).
    static func listHeading(searching: Bool, favoritesView: Bool, viewedGroup: ProviderGroup?) -> String? {
        if searching { return "Search" }
        if favoritesView { return "Favorites" }
        return viewedGroup?.heading
    }

    /// Match rank of a label against a search query (`kit/popover.rs::match_rank`):
    /// `0` prefix match, `1` substring match, `nil` no match.
    static func matchRank(query: String, label: String) -> Int? {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if q.isEmpty { return 1 }
        let l = label.lowercased()
        if l.hasPrefix(q) { return 0 }
        if l.contains(q) { return 1 }
        return nil
    }

    /// Cross-provider ranked search (`pickers/keyboard.rs::visible_model_rows`):
    /// label prefix < label substring < provider+label match, with starred rows
    /// promoted ahead of unstarred ties, then catalog order.
    static func searchModels(_ models: [ModelInfo], query: String, favorites: Set<String>) -> [ModelInfo] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return models }
        var ranked: [(rank: Int, unstarred: Int, index: Int, model: ModelInfo)] = []
        ranked.reserveCapacity(models.count)
        for (ix, model) in models.enumerated() {
            let provider = providerName(providerId(of: model.id))
            let byLabel = matchRank(query: trimmed, label: model.label)
            let byProvider = matchRank(query: trimmed, label: "\(provider) \(model.label)").map { $0 + 2 }
            let bestRank: Int?
            switch (byLabel, byProvider) {
            case (let a?, let b?): bestRank = min(a, b)
            case (let a?, nil): bestRank = a
            case (nil, let b?): bestRank = b
            case (nil, nil): bestRank = nil
            }
            if let bestRank {
                let unstarred = favorites.contains(model.id) ? 0 : 1
                ranked.append((bestRank, unstarred, ix, model))
            }
        }
        ranked.sort { lhs, rhs in
            if lhs.rank != rhs.rank { return lhs.rank < rhs.rank }
            if lhs.unstarred != rhs.unstarred { return lhs.unstarred < rhs.unstarred }
            return lhs.index < rhs.index
        }
        return ranked.map(\.model)
    }

    /// Rows currently visible in the picker list: cross-provider search when
    /// `query` is non-empty, all starred models in catalog order for Favorites,
    /// or the viewed provider's models with starred rows floated to the top.
    static func visibleModels(
        in models: [ModelInfo], rail: ModelPickerRail, query: String, favorites: Set<String>
    ) -> [ModelInfo] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty {
            return searchModels(models, query: trimmed, favorites: favorites)
        }
        switch rail {
        case .favorites:
            return models.filter { favorites.contains($0.id) }
        case .provider(let provider):
            var starred: [ModelInfo] = []
            var rest: [ModelInfo] = []
            for model in models where providerId(of: model.id) == provider {
                if favorites.contains(model.id) {
                    starred.append(model)
                } else {
                    rest.append(model)
                }
            }
            return starred + rest
        }
    }

    /// Single-letter corner tag for generic/custom providers (`pickers/render.rs::provider_tag`).
    static func providerInitial(for providerId: String) -> String {
        let name = providerName(providerId)
        guard let ch = name.first(where: { $0.isLetter || $0.isNumber }) else { return "?" }
        return String(ch).uppercased()
    }

    /// The harness key `HarnessBadge` draws a brand mark for; nil = no mark.
    static func providerBadgeHarness(_ id: String) -> String? {
        switch id {
        case "anthropic", "claude-code", "claude-bridge", "mock": return "claude-code"
        case "openai-codex", "openai": return "codex"
        case "pi": return "pi"
        case antigravity: return antigravity
        default: return nil
        }
    }

    // MARK: Claude-runtime chats (protocol/vectors/native-claude-models-v1.json)

    /// The Claude subscription's provider id in the host's Pi catalog
    /// (cypher-proto `CLAUDE_SUBSCRIPTION_PROVIDER`): its rows are
    /// `claude-bridge/<Claude Code model id>`, the Claude runtime's own models
    /// listed under the name every shipped client knows (kept from the
    /// retired pi-claude-bridge, docs/design/runtimes.md §15.14).
    static let claudeSubscriptionProvider = "claude-bridge"

    /// A chat's models: every model the host's Pi catalog offers, on a
    /// `claude-code` chat too. Its Claude-subscription rows are its own (the
    /// same name and effort chip as a pick of the model for a new chat);
    /// any other row moves it to Pi when picked (`configPick`; desktop
    /// pickers/pure.rs `chat_pick`). Ids stay the catalog's here;
    /// `catalogModelId` and `configModelId` translate to and from the chat
    /// row's Claude Code id.
    static func chatModels(_ piModels: [ModelInfo], harness: String) -> [ModelInfo] {
        piModels
    }

    /// What a pick of the catalog row `catalogId` writes to a chat whose
    /// harness is `harness` (native-claude-models-v1.json `picks`): a
    /// `claude-code` chat keeps a Claude-subscription row as its own Claude
    /// Code id and hands off to Pi for any other (docs/design/runtimes.md
    /// §8); an Antigravity row makes any chat an `antigravity` one under the
    /// bare agy id, and any other row moves an Antigravity chat to Pi
    /// (docs/design/antigravity.md §Q1); any other chat keeps the row as
    /// listed.
    static func configPick(_ catalogId: String, harness: String) -> (harness: String, model: String) {
        if providerId(of: catalogId) == antigravity {
            return (antigravity, configModelId(catalogId, harness: antigravity))
        }
        if harness == antigravity { return ("pi", catalogId) }
        guard harness == "claude-code" else { return (harness, catalogId) }
        guard providerId(of: catalogId) == claudeSubscriptionProvider else { return ("pi", catalogId) }
        return (harness, configModelId(catalogId, harness: harness))
    }

    /// The catalog id of the model a chat's row names.
    static func catalogModelId(_ model: String?, harness: String) -> String? {
        guard let model, !model.isEmpty, !model.contains("/") else { return model }
        switch harness {
        case "claude-code": return "\(claudeSubscriptionProvider)/\(model)"
        case antigravity: return "\(antigravityPrefix)\(model)"
        default: return model
        }
    }

    /// The id a pick writes to the chat's row (the inverse of `catalogModelId`).
    static func configModelId(_ catalogId: String, harness: String) -> String {
        let prefix: String
        switch harness {
        case "claude-code": prefix = "\(claudeSubscriptionProvider)/"
        case antigravity: prefix = antigravityPrefix
        default: return catalogId
        }
        return catalogId.hasPrefix(prefix) ? String(catalogId.dropFirst(prefix.count)) : catalogId
    }

    // MARK: Antigravity chats (docs/design/antigravity.md §Q1, §Q5, §9)

    /// The Antigravity runtime's harness id (cypher-proto
    /// `HarnessId::Antigravity`). Never in `ListHarnesses`: its models come
    /// from `ListModels {harness: "antigravity"}`, its state from the host.
    static let antigravity = "antigravity"

    /// The catalog prefix of an agy model on the phone, the one the host
    /// accepts in a send too (cypher-harness `agy::wire::MODEL_PREFIX`): the
    /// host lists agy's bare ids, the phone files them under one provider.
    static let antigravityPrefix = "antigravity/"

    /// `RunRequest.modelOptions` key of a deliberate runtime switch (cypher-
    /// proto `SWITCH_RUNTIME_OPTION`): only a send carrying it moves an
    /// Antigravity chat to Pi or Claude; the host strips it.
    static let switchRuntimeOption = "switchRuntime"

    /// The host's agy rows as catalog rows (`antigravity/<id>`).
    static func antigravityRows(_ wire: [ModelInfo]) -> [ModelInfo] {
        wire.map {
            ModelInfo(
                id: $0.id.hasPrefix(antigravityPrefix) ? $0.id : "\(antigravityPrefix)\($0.id)",
                label: $0.label, description: $0.description, reasoningLevels: $0.reasoningLevels,
                options: $0.options, groupDetail: $0.groupDetail)
        }
    }

    /// Whether a pick moves a chat between Antigravity and another runtime.
    /// Such a pick is not written to the chat's row: the host decides the
    /// handoff from the row's own harness (engine `runtime_switch`), so the
    /// row must still name the runtime the chat runs on when the send
    /// arrives. The send carries the pick instead, and the host rewrites the
    /// row as it hands off.
    static func crossesRuntime(from rowHarness: String?, to pickHarness: String) -> Bool {
        (rowHarness == antigravity) != (pickHarness == antigravity)
    }

    /// A cross-runtime pick still waiting for its send; nil once the row
    /// names the picked runtime (the host has handed the chat off).
    static func livePendingPick(_ pending: ChatConfig?, row: ChatConfig?) -> ChatConfig? {
        guard let pending, crossesRuntime(from: row?.harness, to: pending.harness) else { return nil }
        return pending
    }

    /// The config a send carries: a pending cross-runtime pick, else the
    /// row's. Leaving Antigravity adds `switchRuntime: true` (only clients
    /// that know agy send it; without it the host keeps the chat on agy).
    static func sendConfig(row: ChatConfig?, pending: ChatConfig?) -> ChatConfig? {
        guard var pick = livePendingPick(pending, row: row) else { return row }
        if row?.harness == antigravity, pick.harness != antigravity {
            pick.modelOptions[switchRuntimeOption] = .bool(true)
        } else {
            pick.modelOptions.removeValue(forKey: switchRuntimeOption)
        }
        return pick
    }

    /// The config a new chat is created with for a catalog pick: an agy row
    /// makes an `antigravity` chat under the bare id.
    static func newChatConfig(
        _ catalogId: String, harness: String, reasoning: String?, modelOptions: [String: JSONValue] = [:]
    ) -> ChatConfig {
        let pick =
            providerId(of: catalogId) == antigravity ? configPick(catalogId, harness: harness) : (harness, catalogId)
        return ChatConfig(
            harness: pick.0, model: pick.1, reasoning: reasoning, modelOptions: modelOptions,
            sandbox: "workspace-write")
    }

    /// What the phone says about the host's Antigravity when `ListModels
    /// {harness: "antigravity"}` failed: sign-in and reconnecting happen on
    /// the desktop (read-only here). nil = no Antigravity group at all (off
    /// on that computer, not installed, or a host that doesn't know agy).
    static func antigravityNote(forError text: String) -> String? {
        if text.contains("needs you to sign in") { return "Sign in on the desktop" }
        if text.hasPrefix("Reconnect Antigravity") { return "Reconnect on the desktop" }
        if text.contains("Antigravity chats need a newer Pi Runtime") {
            return "Needs a newer Pi Runtime on the desktop"
        }
        return nil
    }

    /// What the phone says, before any send, when the host's Antigravity
    /// can't start a chat because Cypher's permission control can't enforce
    /// there (`AgyStatus.permissionControl`; the driver refuses every agy
    /// start then, fail-closed). nil when it is on, or the host doesn't say.
    /// The desktop says the same (crates/ui/src/settings/antigravity.rs
    /// `control_line`).
    static func antigravityControlNote(_ state: String?) -> String? {
        switch state {
        case "off":
            return
                "Antigravity chats start only while permission control is on: Cypher decides every Antigravity tool call."
        case "unavailable":
            return
                "Antigravity chats can\u{2019}t start on this device: its permission control can\u{2019}t sandbox here."
        default:
            return nil
        }
    }

    /// Whether the host's catalog offers the model a chat's row names (the
    /// status row's "model unavailable" check), under the chat's own ids.
    static func chatModelAvailable(_ piModels: [ModelInfo], model: String?, harness: String) -> Bool {
        guard let id = catalogModelId(model, harness: harness) else { return false }
        return chatModels(piModels, harness: harness).contains { $0.id == id }
    }

    static func providerGroups(_ models: [ModelInfo]) -> [ProviderGroup] {
        var order: [String] = []
        var byProvider: [String: [ModelInfo]] = [:]
        for model in models {
            let id = providerId(of: model.id)
            if byProvider[id] == nil { order.append(id) }
            byProvider[id, default: []].append(model)
        }
        return order.map { ProviderGroup(id: $0, name: providerName($0), models: byProvider[$0] ?? []) }
    }

    /// The engine describes a model as "<provider> · <context>" (or just the
    /// provider). Inside a provider group only the context is news.
    static func contextLabel(_ model: ModelInfo) -> String? {
        guard let description = model.description else { return nil }
        guard let range = description.range(of: " · ") else {
            return description == providerId(of: model.id) ? nil : description
        }
        let rest = description[range.upperBound...].trimmingCharacters(in: .whitespaces)
        return rest.isEmpty ? nil : rest
    }

    /// Development-build rig (`-mock-providers`): several providers so the
    /// grouped picker can be exercised against any engine. Labels say
    /// "mock"; runs on these ids fail on the engine, which is the point of
    /// keeping them out of production builds.
    static let mockProviderModels: [ModelInfo] = [
        ModelInfo(
            id: "claude-bridge/claude-opus-5", label: "Claude Opus 5 (mock)",
            description: "claude-bridge · 1M context", reasoningLevels: ["low", "medium", "high"]),
        ModelInfo(
            id: "claude-bridge/claude-sonnet-5", label: "Claude Sonnet 5 (mock)",
            description: "claude-bridge · 1M context", reasoningLevels: ["low", "medium", "high"]),
        ModelInfo(
            id: "claude-bridge/claude-haiku-4-5", label: "Claude Haiku 4.5 (mock)",
            description: "claude-bridge · 200k context", reasoningLevels: []),
        ModelInfo(
            id: "openai-codex/gpt-5.5", label: "GPT-5.5 (mock)",
            description: "openai-codex · 400k context", reasoningLevels: ["low", "medium", "high", "xhigh"]),
        ModelInfo(
            id: "openai-codex/gpt-5.4-mini", label: "GPT-5.4 mini (mock)",
            description: "openai-codex · 400k context", reasoningLevels: ["low", "medium", "high"]),
        ModelInfo(
            id: "mock-gateway/deepseek-v4", label: "DeepSeek V4 (mock)",
            description: "mock-gateway · 128k context", reasoningLevels: []),
        ModelInfo(
            id: "mock-gateway/kimi-k3", label: "Kimi K3 (mock)",
            description: "mock-gateway · 256k context", reasoningLevels: ["low", "high"]),
        ModelInfo(
            id: "mock-gateway/glm-5.2", label: "GLM-5.2 (mock)",
            description: "mock-gateway · 128k context", reasoningLevels: []),
    ]

    private static let demoContextWindowOption = ModelOption(
        id: "contextWindow",
        label: "Context Window",
        choices: [
            ModelOptionChoice(id: "200k", label: "200K"),
            ModelOptionChoice(id: "1m", label: "1M"),
        ],
        defaultChoice: "200k")

    private static let demoSpeedOption = ModelOption(
        id: "speed",
        label: "Speed",
        choices: [
            ModelOptionChoice(id: "normal", label: "Normal"),
            ModelOptionChoice(id: "fast", label: "Fast"),
        ],
        defaultChoice: "normal")

    /// Used only in explicitly offline demo mode, never a network fallback.
    /// Several providers, model options, and one model without thinking levels,
    /// so the picker shows its rail, brand marks, options and every thinking
    /// state offline.
    static let demoModels = [
        ModelInfo(
            id: "demo/pi", label: "Pi demo model",
            description: "Offline demonstration", reasoningLevels: ["low", "medium", "high"]),
        ModelInfo(
            id: "anthropic/claude-opus-5-5", label: "Claude Opus 5.5",
            description: "anthropic · 1M context",
            reasoningLevels: ["minimal", "low", "medium", "high", "xhigh"],
            options: [demoContextWindowOption, demoSpeedOption]),
        ModelInfo(
            id: "anthropic/claude-sonnet-5", label: "Claude Sonnet 5",
            description: "anthropic · 1M context", reasoningLevels: ["low", "medium", "high"],
            options: [demoContextWindowOption]),
        ModelInfo(
            id: "anthropic/claude-haiku-4-5", label: "Claude Haiku 4.5",
            description: "anthropic · 200k context", reasoningLevels: []),
        ModelInfo(
            id: "openai-codex/gpt-6.1-sol", label: "GPT-6.1 Sol",
            description: "openai-codex · 400k context", reasoningLevels: ["low", "medium", "high", "xhigh"],
            options: [demoSpeedOption]),
        ModelInfo(
            id: "openai-codex/gpt-6-luna", label: "GPT-6 Luna",
            description: "openai-codex · 400k context", reasoningLevels: ["low", "medium", "high"]),
    ]
}

enum PiCatalogError: Error, Equatable {
    case unavailable, runtimeUnavailable, noModels

    var message: String {
        switch self {
        case .unavailable:
            return "Couldn't load Pi from this device. Check its connection and retry."
        case .runtimeUnavailable:
            return
                "Pi isn't ready on this device. Open desktop Settings → Agents, select this device, and install or enable Pi Runtime."
        case .noModels:
            return
                "No Pi models are available. Open desktop Settings → Providers for this device to configure a provider, then retry."
        }
    }
}

struct PiHarnessDescriptor: Decodable {
    let id: String
    let installed: Bool?
    let enabled: Bool?

    var available: Bool {
        id == "pi" && installed == true && (enabled ?? true)
    }
}

/// One view's device-scoped catalog. A later load invalidates older replies,
/// including uncooperative/cancelled transports. No cross-device fallback.
@MainActor @Observable
final class RemotePiCatalog {
    private(set) var deviceId: String?
    private(set) var models: [ModelInfo] = []
    private(set) var loading = false
    private(set) var error: PiCatalogError?
    /// What the link or the device said when the load failed for a reason
    /// `error` doesn't name (a timeout, a refused link, the device's own
    /// error text). Shown with the notice's details, so a failure can be
    /// told from another.
    private(set) var reason: String?
    private var generation = UUID()

    /// The failure's explanation with its reason, for one line of text.
    var failureText: String? {
        guard let error else { return nil }
        return reason.map { "\(error.message) (\($0))" } ?? error.message
    }

    func models(for deviceId: String) -> [ModelInfo] {
        self.deviceId == deviceId && !loading ? models : []
    }

    /// Loads `deviceId`'s models.
    /// - `force`: clear and reload even if `deviceId` is already loaded.
    /// - `refresh`: re-fetch in the background while keeping an already-loaded
    ///   list visible (no `loading = true` flash); transient refresh failures
    ///   keep the loaded list.
    func load(
        deviceId: String, force: Bool = false, refresh: Bool = false,
        fetch: (String) async throws -> [ModelInfo]
    ) async {
        if refresh, self.deviceId == deviceId, !loading, error == nil, !models.isEmpty {
            let ticket = UUID()
            generation = ticket
            do {
                let result = try await fetch(deviceId)
                guard generation == ticket, !Task.isCancelled else { return }
                models = result
                error = result.isEmpty ? .noModels : nil
                reason = nil
            } catch {
                // Keep the already-loaded list on a background refresh failure.
            }
            return
        }
        if !force, self.deviceId == deviceId, loading || (error == nil && !models.isEmpty) {
            return
        }
        let ticket = UUID()
        generation = ticket
        self.deviceId = deviceId
        models = []
        error = nil
        reason = nil
        loading = true
        defer {
            if generation == ticket { loading = false }
        }
        do {
            let result = try await fetch(deviceId)
            guard generation == ticket, !Task.isCancelled else { return }
            models = result
            error = result.isEmpty ? .noModels : nil
        } catch {
            guard generation == ticket, !Task.isCancelled else { return }
            if let known = error as? PiCatalogError {
                self.error = known
            } else {
                self.error = .unavailable
                reason = Self.reason(for: error)
            }
        }
    }

    static func reason(for error: Error) -> String {
        if error is DecodingError { return "The device sent a model list this version of the app can't read." }
        return (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
    }
}

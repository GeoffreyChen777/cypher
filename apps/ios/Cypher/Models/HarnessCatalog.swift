// Display metadata only. Available models always come from the target engine.
import Foundation
import Observation

struct HarnessInfo: Identifiable, Hashable {
    let id: String
    let label: String
}

struct ModelInfo: Identifiable, Hashable {
    let id: String
    let label: String
    let description: String?
    let reasoningLevels: [String]
}

enum HarnessCatalog {
    static let harnesses = [HarnessInfo(id: "pi", label: "Pi")]
    static func label(for harness: String) -> String {
        ["pi": "Pi", "claude-code": "Claude Code", "codex": "Codex"][harness] ?? harness
    }

    static func defaultReasoning(for model: ModelInfo) -> String? {
        if model.reasoningLevels.contains("xhigh") { return "xhigh" }
        if model.reasoningLevels.contains("high") { return "high" }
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
        level == "xhigh" ? "X-High" : level.capitalized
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
        case "demo": return "Demo"
        case "other": return "Other"
        default: return id
        }
    }

    /// The harness key `HarnessBadge` draws a brand mark for; nil = no mark.
    static func providerBadgeHarness(_ id: String) -> String? {
        switch id {
        case "anthropic", "claude-code", "claude-bridge": return "claude-code"
        case "openai-codex", "openai": return "codex"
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
    /// §8); any other chat keeps the row as listed.
    static func configPick(_ catalogId: String, harness: String) -> (harness: String, model: String) {
        guard harness == "claude-code" else { return (harness, catalogId) }
        guard providerId(of: catalogId) == claudeSubscriptionProvider else { return ("pi", catalogId) }
        return (harness, configModelId(catalogId, harness: harness))
    }

    /// The catalog id of the model a chat's row names.
    static func catalogModelId(_ model: String?, harness: String) -> String? {
        guard harness == "claude-code", let model, !model.isEmpty, !model.contains("/") else { return model }
        return "\(claudeSubscriptionProvider)/\(model)"
    }

    /// The id a pick writes to the chat's row (the inverse of `catalogModelId`).
    static func configModelId(_ catalogId: String, harness: String) -> String {
        guard harness == "claude-code" else { return catalogId }
        let prefix = "\(claudeSubscriptionProvider)/"
        return catalogId.hasPrefix(prefix) ? String(catalogId.dropFirst(prefix.count)) : catalogId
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

    /// Used only in explicitly offline demo mode, never a network fallback.
    /// Several providers, and one model without thinking levels, so the
    /// picker shows its rail, brand marks and every thinking state offline.
    static let demoModels = [
        ModelInfo(
            id: "demo/pi", label: "Pi demo model",
            description: "Offline demonstration", reasoningLevels: ["low", "medium", "high"]),
        ModelInfo(
            id: "anthropic/claude-opus-5-5", label: "Claude Opus 5.5",
            description: "anthropic · 1M context",
            reasoningLevels: ["minimal", "low", "medium", "high", "xhigh"]),
        ModelInfo(
            id: "anthropic/claude-sonnet-5", label: "Claude Sonnet 5",
            description: "anthropic · 1M context", reasoningLevels: ["low", "medium", "high"]),
        ModelInfo(
            id: "anthropic/claude-haiku-4-5", label: "Claude Haiku 4.5",
            description: "anthropic · 200k context", reasoningLevels: []),
        ModelInfo(
            id: "openai-codex/gpt-6.1-sol", label: "GPT-6.1 Sol",
            description: "openai-codex · 400k context", reasoningLevels: ["low", "medium", "high", "xhigh"]),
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

    func load(deviceId: String, fetch: (String) async throws -> [ModelInfo]) async {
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

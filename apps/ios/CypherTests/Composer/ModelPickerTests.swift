import XCTest
@testable import Cypher

/// Unit tests for the desktop-aligned model picker: defaults, favorites,
/// cross-provider search ranking, row hygiene, option pills, chip suffixes,
/// and Thinking slider step geometry.
@MainActor
final class ModelPickerTests: XCTestCase {
    private func model(
        _ id: String,
        label: String? = nil,
        levels: [String] = [],
        options: [ModelOption] = []
    ) -> ModelInfo {
        ModelInfo(
            id: id,
            label: label ?? id,
            description: nil,
            reasoningLevels: levels,
            options: options)
    }

    private func makeIsolatedFavorites() -> (ModelFavoritesStore, UserDefaults, String) {
        let suite = "cypher.tests.model-favorites.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defaults.removePersistentDomain(forName: suite)
        let store = ModelFavoritesStore(defaults: defaults, key: "favorites")
        return (store, defaults, suite)
    }

    /// protocol/vectors/model-group-headers-v1.json, which the desktop's
    /// `model_group_header_vectors` runs too (audit A16c, round 7).
    func testGroupHeadersFollowTheSharedCases() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/model-group-headers-v1.json")
        let vector = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(vector["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 5)
        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let provider = try XCTUnwrap(item["provider"] as? String)
            let details = try XCTUnwrap(item["details"] as? [Any]).map { $0 as? String }
            XCTAssertEqual(
                HarnessCatalog.groupHeading(provider: provider, details: details), item["heading"] as? String, name)
            let rows = details.enumerated().map { ix, detail in
                ModelInfo(
                    id: "\(provider)/m\(ix)", label: "m", description: nil, reasoningLevels: [], groupDetail: detail)
            }
            if let group = HarnessCatalog.providerGroups(rows).first {
                XCTAssertEqual(group.heading, item["heading"] as? String, name)
            }
        }
    }

    func testDefaultReasoningAlignsWithDesktopHighPreference() {
        let full = model("a/full", levels: ["minimal", "low", "medium", "high", "xhigh"])
        XCTAssertEqual(HarnessCatalog.defaultReasoning(for: full), "high")
        let mediumOnly = model("a/med", levels: ["low", "medium", "xhigh"])
        XCTAssertEqual(HarnessCatalog.defaultReasoning(for: mediumOnly), "medium")
        let lowOnly = model("a/low", levels: ["minimal", "low"])
        XCTAssertEqual(HarnessCatalog.defaultReasoning(for: lowOnly), "minimal")
        let none = model("a/none", levels: [])
        XCTAssertNil(HarnessCatalog.defaultReasoning(for: none))
    }

    func testANewModelKeepsTheLevelItTakesElseItsDefault() {
        let fourLevels = model("a/x", levels: ["low", "medium", "high", "xhigh"])
        XCTAssertEqual(ModelPickerSheet.level(keeping: "low", on: fourLevels), "low")
        let threeLevels = model("a/y", levels: ["low", "medium", "high"])
        XCTAssertEqual(
            ModelPickerSheet.level(keeping: "xhigh", on: threeLevels), "high",
            "a level the model doesn't take falls back to its default")
        XCTAssertEqual(ModelPickerSheet.level(keeping: nil, on: fourLevels), "high")
        XCTAssertNil(
            ModelPickerSheet.level(keeping: "high", on: model("a/z", levels: [])),
            "a model without levels runs without one")
    }

    func testReasoningLabelsAndCompactTicks() {
        for level in ["minimal", "low", "medium", "high", "xhigh", "max"] {
            XCTAssertNotNil(HarnessCatalog.reasoningHint(level), level)
        }
        XCTAssertNil(HarnessCatalog.reasoningHint("custom"))
        XCTAssertEqual(HarnessCatalog.reasoningLabel("xhigh"), "X-High")
        XCTAssertEqual(HarnessCatalog.reasoningTickLabel("minimal", compact: true), "Min")
        XCTAssertEqual(HarnessCatalog.reasoningTickLabel("medium", compact: true), "Med")
        XCTAssertEqual(HarnessCatalog.reasoningTickLabel("xhigh", compact: true), "XHigh")
        XCTAssertEqual(HarnessCatalog.reasoningTickLabel("minimal", compact: false), "Minimal")
        XCTAssertEqual(HarnessCatalog.reasoningTickLabel("xhigh", compact: false), "X-High")
    }

    func testFavoritesStorePersistsAcrossInstances() {
        let (store, defaults, suite) = makeIsolatedFavorites()
        defer { defaults.removePersistentDomain(forName: suite) }

        XCTAssertTrue(store.isEmpty)
        store.toggle("anthropic/claude-opus-5-5")
        XCTAssertTrue(store.isFavorite("anthropic/claude-opus-5-5"))
        XCTAssertFalse(store.isEmpty)

        let reloaded = ModelFavoritesStore(defaults: defaults, key: "favorites")
        XCTAssertTrue(reloaded.isFavorite("anthropic/claude-opus-5-5"))
        XCTAssertTrue(reloaded.hasAny(in: HarnessCatalog.demoModels))

        reloaded.toggle("anthropic/claude-opus-5-5")
        XCTAssertFalse(reloaded.isFavorite("anthropic/claude-opus-5-5"))
        XCTAssertTrue(ModelFavoritesStore(defaults: defaults, key: "favorites").isEmpty)
    }

    func testVisibleModelsAndSearchRankingMatchDesktopRules() {
        let catalog = [
            model("anthropic/claude-sonnet-5", label: "Claude Sonnet 5"),
            model("anthropic/claude-opus-5-5", label: "Claude Opus 5.5"),
            model("openai-codex/gpt-6.1-sol", label: "GPT-6.1 Sol"),
            model("openai-codex/gpt-6-claude-bridge", label: "Mini Claude Helper"),
        ]
        let favorites: Set<String> = ["anthropic/claude-opus-5-5"]

        // Provider view floats starred models to the top while keeping relative order.
        let claudeRows = HarnessCatalog.visibleModels(
            in: catalog, rail: .provider("anthropic"), query: "", favorites: favorites)
        XCTAssertEqual(claudeRows.map(\.id), ["anthropic/claude-opus-5-5", "anthropic/claude-sonnet-5"])

        // Favorites view lists all starred rows in catalog order.
        let favRows = HarnessCatalog.visibleModels(
            in: catalog, rail: .favorites, query: "", favorites: favorites)
        XCTAssertEqual(favRows.map(\.id), ["anthropic/claude-opus-5-5"])

        // Search: label prefix (rank 0) < label substring (rank 1) < provider+label (rank 2+),
        // with favorites promoted within ties.
        let claudeHits = HarnessCatalog.searchModels(catalog, query: "claude", favorites: favorites)
        XCTAssertEqual(
            claudeHits.map(\.id),
            [
                "anthropic/claude-opus-5-5",
                "anthropic/claude-sonnet-5",
                "openai-codex/gpt-6-claude-bridge",
            ])

        // Provider-name search ("chatgpt") finds OpenAI rows.
        let providerHits = HarnessCatalog.searchModels(catalog, query: "chatgpt", favorites: favorites)
        XCTAssertEqual(
            providerHits.map(\.id),
            ["openai-codex/gpt-6.1-sol", "openai-codex/gpt-6-claude-bridge"])
    }

    func testListHeadingMatchesModeAndGroupDetail() {
        let agyGroup = HarnessCatalog.ProviderGroup(
            id: "antigravity",
            name: "Antigravity",
            models: [
                ModelInfo(
                    id: "antigravity/gemini-4", label: "Gemini 4", description: nil,
                    reasoningLevels: [], groupDetail: "Google AI Ultra")
            ])
        XCTAssertEqual(
            HarnessCatalog.listHeading(searching: true, favoritesView: false, viewedGroup: agyGroup), "Search")
        XCTAssertEqual(
            HarnessCatalog.listHeading(searching: false, favoritesView: true, viewedGroup: agyGroup), "Favorites")
        XCTAssertEqual(
            HarnessCatalog.listHeading(searching: false, favoritesView: false, viewedGroup: agyGroup),
            "Antigravity · Google AI Ultra")
    }

    func testNormalizeModelRowsFolds1mVariantsAndDropsDefaultAlias() {
        let input = [
            model("default", label: "Default"),
            model("anthropic/claude-opus-5", label: "Claude Opus 5"),
            model("anthropic/claude-opus-5[1m]", label: "Claude Opus 5 (1M context)"),
            model("anthropic/claude-sonnet-5[1m]", label: "Claude Sonnet 5 (1M context)"),
            model("openai-codex/gpt-6-1m", label: "GPT-6 (1M)"),
        ]
        let normalized = HarnessCatalog.normalizeModelRows(input)
        XCTAssertEqual(
            normalized.map(\.id),
            ["anthropic/claude-opus-5", "anthropic/claude-sonnet-5", "openai-codex/gpt-6"])
        XCTAssertEqual(normalized[1].label, "Claude Sonnet 5")
        XCTAssertEqual(normalized[1].options.first?.id, "contextWindow")
        XCTAssertEqual(normalized[1].options.first?.defaultChoice, "1m")
        XCTAssertEqual(normalized[2].label, "GPT-6")
        XCTAssertEqual(normalized[2].options.first?.id, "contextWindow")

        // Idempotent on already-normalized lists.
        XCTAssertEqual(HarnessCatalog.normalizeModelRows(normalized), normalized)

        // Keeps "default" when it is the only row.
        let soleDefault = [model("default", label: "Default")]
        XCTAssertEqual(HarnessCatalog.normalizeModelRows(soleDefault).map(\.id), ["default"])
    }

    func testBinaryToggleOptionsAndModelChipTraitsSuffix() {
        let speed = ModelOption(
            id: "speed",
            label: "Speed",
            choices: [
                ModelOptionChoice(id: "normal", label: "Normal"),
                ModelOptionChoice(id: "fast", label: "Fast"),
            ],
            defaultChoice: "normal")
        let context = ModelOption(
            id: "contextWindow",
            label: "Context Window",
            choices: [
                ModelOptionChoice(id: "200k", label: "200K"),
                ModelOptionChoice(id: "1m", label: "1M"),
            ],
            defaultChoice: "200k")
        let genericToggle = ModelOption(
            id: "webSearch",
            label: "Web Search",
            choices: [
                ModelOptionChoice(id: "off", label: "Off"),
                ModelOptionChoice(id: "on", label: "On"),
            ],
            defaultChoice: "off")
        let mode = ModelOption(
            id: "mode",
            label: "Mode",
            choices: [
                ModelOptionChoice(id: "agent", label: "Agent"),
                ModelOptionChoice(id: "plan", label: "Plan"),
            ],
            defaultChoice: "agent")

        let speedToggle = HarnessCatalog.binaryToggleOption(speed)
        XCTAssertEqual(speedToggle?.off.id, "normal")
        XCTAssertEqual(speedToggle?.on.id, "fast")
        XCTAssertEqual(
            speedToggle.map { HarnessCatalog.binaryTogglePillLabel(option: speed, onChoice: $0.on) }, "Fast")

        let generic = HarnessCatalog.binaryToggleOption(genericToggle)
        XCTAssertEqual(
            generic.map { HarnessCatalog.binaryTogglePillLabel(option: genericToggle, onChoice: $0.on) },
            "Web Search")

        XCTAssertNil(HarnessCatalog.binaryToggleOption(mode), "peer options render as individual pills")

        let opus = model("anthropic/claude-opus-5-5", label: "Claude Opus 5.5", options: [context, speed, mode])
        // Defaults stay quiet on the chip.
        XCTAssertEqual(
            HarnessCatalog.modelChipTraitsSuffix(model: opus, reasoning: "high", selections: [:]),
            "High")
        // Non-baseline selections join cleanly.
        XCTAssertEqual(
            HarnessCatalog.modelChipTraitsSuffix(
                model: opus,
                reasoning: "xhigh",
                selections: [
                    "contextWindow": .string("1m"),
                    "speed": .string("fast"),
                    "mode": .string("plan"),
                ]),
            "X-High · 1M · Fast · Plan")
        // Model without reasoning or active options yields nil.
        XCTAssertNil(HarnessCatalog.modelChipTraitsSuffix(model: opus, reasoning: nil, selections: [:]))
    }

    func testPrunedAndUpdatedModelOptionsPreserveSwitchRuntime() {
        let context = ModelOption(
            id: "contextWindow",
            label: "Context Window",
            choices: [
                ModelOptionChoice(id: "200k", label: "200K"),
                ModelOptionChoice(id: "1m", label: "1M"),
            ],
            defaultChoice: "200k")
        let speed = ModelOption(
            id: "speed",
            label: "Speed",
            choices: [
                ModelOptionChoice(id: "normal", label: "Normal"),
                ModelOptionChoice(id: "fast", label: "Fast"),
            ],
            defaultChoice: "normal")
        let target = model("anthropic/claude-sonnet-5", options: [context])

        let toggledOn = HarnessCatalog.updatingModelOption([:], option: speed, choiceId: "fast")
        XCTAssertEqual(toggledOn["speed"], .string("fast"))
        let toggledOff = HarnessCatalog.updatingModelOption(toggledOn, option: speed, choiceId: "normal")
        XCTAssertNil(toggledOff["speed"])

        let pruned = HarnessCatalog.prunedModelOptions(
            [
                "contextWindow": .string("1m"),
                "speed": .string("fast"),
                HarnessCatalog.switchRuntimeOption: .bool(true),
            ],
            for: target)
        XCTAssertEqual(pruned["contextWindow"], .string("1m"))
        XCTAssertNil(pruned["speed"], "inapplicable option dropped on model switch")
        XCTAssertEqual(pruned[HarnessCatalog.switchRuntimeOption], .bool(true))
    }

    func testModelOptionCodableRoundTripMatchesProtoWireFormat() throws {
        let json = """
            {
              "id": "contextWindow",
              "label": "Context Window",
              "choices": [
                {"id": "200k", "label": "200K"},
                {"id": "1m", "label": "1M"}
              ],
              "defaultChoice": "200k"
            }
            """
        let decoded = try JSONDecoder().decode(ModelOption.self, from: Data(json.utf8))
        XCTAssertEqual(decoded.id, "contextWindow")
        XCTAssertEqual(decoded.defaultChoice, "200k")
        XCTAssertEqual(decoded.choices.map(\.id), ["200k", "1m"])
    }

    func testThinkingSliderStepIndexAndFractionClampCleanly() {
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: 0, left: 0, width: 100, count: 0), 0)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: 50, left: 0, width: 100, count: 1), 0)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: -20, left: 10, width: 100, count: 3), 0)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: 10, left: 10, width: 100, count: 3), 0)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: 34, left: 10, width: 100, count: 3), 0)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: 36, left: 10, width: 100, count: 3), 1)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: 60, left: 10, width: 100, count: 3), 1)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: 86, left: 10, width: 100, count: 3), 2)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: 250, left: 10, width: 100, count: 3), 2)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: .nan, left: 10, width: 100, count: 3), 0)
        XCTAssertEqual(ThinkingSliderMath.stepIndex(x: 50, left: 10, width: 0, count: 3), 0)

        XCTAssertEqual(ThinkingSliderMath.fraction(index: 0, count: 1), 0.5, accuracy: 0.0001)
        XCTAssertEqual(ThinkingSliderMath.fraction(index: 0, count: 5), 0.0, accuracy: 0.0001)
        XCTAssertEqual(ThinkingSliderMath.fraction(index: 2, count: 5), 0.5, accuracy: 0.0001)
        XCTAssertEqual(ThinkingSliderMath.fraction(index: 4, count: 5), 1.0, accuracy: 0.0001)
    }

    func testTheDemoCatalogShowsEveryPickerState() {
        let groups = HarnessCatalog.providerGroups(HarnessCatalog.demoModels)
        XCTAssertEqual(groups.map(\.name), ["Demo", "Claude", "ChatGPT"])
        XCTAssertEqual(HarnessCatalog.demoModels.first?.id, "demo/pi", "demo chats keep their model")
        XCTAssertTrue(HarnessCatalog.demoModels.contains { $0.reasoningLevels.isEmpty })
        XCTAssertTrue(HarnessCatalog.demoModels.contains { !$0.options.isEmpty })
        XCTAssertNotNil(HarnessCatalog.providerBadgeHarness(groups[1].id))
        XCTAssertEqual(HarnessCatalog.providerInitial(for: "demo"), "D")
        XCTAssertEqual(HarnessCatalog.providerInitial(for: "mock-gateway"), "M")
    }
}

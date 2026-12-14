// Settings → Providers on the phone lists every provider of the device, read
// only, as the desktop's page reads them: the same status, kind, title and
// model count per row, and the same order (protocol/vectors/provider-rows-v1.json,
// desktop providers.rs `provider_rows_follow_the_shared_vector`).

import XCTest

@testable import Cypher

final class ProviderRowVectorTests: XCTestCase {
    private func vector() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/provider-rows-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    private func row(_ json: Any) throws -> PiProviderRow {
        try JSONDecoder().decode(PiProviderRow.self, from: JSONSerialization.data(withJSONObject: json))
    }

    func testEveryRowReadsAsTheDesktopsDoes() throws {
        let cases = try XCTUnwrap(try vector()["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 9)
        for item in cases {
            let name = item["name"] as? String ?? "?"
            let provider = try row(try XCTUnwrap(item["provider"], name))
            XCTAssertEqual(provider.statusLabel, item["status"] as? String, name)
            XCTAssertEqual(provider.kindLabel, item["kind"] as? String, name)
            XCTAssertEqual(provider.displayTitle, item["title"] as? String, name)
            XCTAssertEqual(PiProviderRow.modelsLabel(provider.modelCount), item["models"] as? String, name)
            let group = provider.isClaudeCli ? "claude" : provider.isOAuth ? "signIn" : "gateway"
            XCTAssertEqual(group, item["group"] as? String, name)
        }
    }

    func testRowsComeInTheDesktopsOrder() throws {
        let order = try XCTUnwrap(try vector()["order"] as? [String: Any])
        XCTAssertEqual(order["maxSignIns"] as? Int, PiProviderRow.maxSignIns)
        let rows = try (try XCTUnwrap(order["providers"] as? [Any])).map(row)
        let groups = PiProviderRow.groups(rows)
        XCTAssertEqual(groups.claude?.id, order["claude"] as? String)
        XCTAssertEqual(groups.signIns.map(\.id), order["signIns"] as? [String])
        XCTAssertEqual(groups.gateways.map(\.id), order["gateways"] as? [String])
    }

    /// `ListPiProviders`' reply, as an engine sends it: a field this build
    /// doesn't know is ignored.
    func testTheReplyDecodes() throws {
        let json = #"""
            {"providers":[{"id":"openai-codex","title":"ChatGPT","baseUrl":"","providerType":"oauth",
            "credentialSaved":true,"state":"connected","modelCount":12,"checkedAt":null,"message":null,
            "somethingNewer":1}]}
            """#
        let reply = try JSONDecoder().decode(PiProvidersReply.self, from: Data(json.utf8))
        XCTAssertEqual(reply.providers.map(\.displayTitle), ["ChatGPT"])
        XCTAssertEqual(reply.providers.first?.caption, "ChatGPT subscription · 12 models")
    }
}

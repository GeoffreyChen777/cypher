// The demo's open permission prompts carry the policy's card
// (docs/design/permission-card.md), worded as `pi-runtime/policy/card.ts`
// words them, so the demo shows the new card; their questions stay the
// plain text an older Runtime sends, which the card replaces on screen.

import Foundation

extension DemoDataset {
    private typealias Segment = PermissionCard.Segment

    private static func plain(_ text: String) -> Segment { Segment(text: text) }
    private static func code(_ text: String) -> Segment { Segment(text: text, code: true) }
    private static func label(_ text: String) -> Segment { Segment(text: text, label: true) }
    private static func mark(_ text: String, _ kind: String) -> Segment { Segment(text: text, mark: kind) }

    /// The composer's demo: `ssh deploy@web …` outside the sandbox, the
    /// reviewing model's note, the owner's question.
    static let sshStatusCard = PermissionCard(
        version: 1, lang: "en", category: "outside-sandbox", review: "asked",
        text: .init(
            en: .init(
                risk: "Runs outside the sandbox",
                title: [
                    plain("Run "), code("ssh deploy@web 'systemctl status app --no-pager'"),
                    plain(" outside the sandbox"),
                ],
                why: [
                    label("Why it asks: "),
                    plain("Outside the sandbox it runs as you, with your files, keys and network. "),
                    label("The reviewing model says: "),
                    plain(
                        "This reaches the server web with your SSH key; your words ask about web's health, not to log in."
                    ),
                ],
                relation: [
                    [label("The agent says it's for: "), plain("Check the app on the server web")],
                    [label("Your request: "), plain("“Is the app on web healthy?”.")],
                ],
                fold: [plain("Full command · Always allow would always allow "), code("ssh deploy@web …")])),
        targets: [.init(kind: "host", value: "web", mark: "outside-host")],
        details: .init(body: [
            plain("ssh deploy@"), mark("web", "outside-host"), plain(" 'systemctl status app --no-pager'"),
        ]),
        purpose: "Check the app on the server web",
        owner: .init(quote: "Is the app on web healthy?", source: "typed", match: "unknown"),
        judgeNote: "This reaches the server web with your SSH key; your words ask about web's health, not to log in.",
        lasting: .init(option: "Always allow", scope: "always", patterns: ["ssh deploy@web …"]))

    /// The Needs you demo: npm refreshing the lockfile outside the sandbox,
    /// held by the owner's "Ask me" setting (a floor: the warning tone).
    static let npmRegistryCard = PermissionCard(
        version: 1, lang: "en", category: "outside-sandbox", floor: "owner-rule",
        text: .init(
            en: .init(
                risk: "Runs outside the sandbox",
                title: [plain("Run "), code(npmInstall), plain(" outside the sandbox")],
                why: [
                    label("Why it asks: "),
                    plain(
                        "Outside the sandbox it runs as you, with your files, keys and network. Your rules say to ask about this kind of request every time; it is never approved automatically."
                    ),
                ],
                relation: [
                    [label("The agent says it's for: "), plain("Refresh the lockfile from the public registry")],
                    [
                        label("Your request: "),
                        plain("“Refresh the webapp's lockfile, then run the build.”. This step matches it."),
                    ],
                ],
                fold: [plain("Full command · Always allow would always allow "), code("npm install …")])),
        targets: [.init(kind: "host", value: "registry.npmjs.org", mark: "outside-host")],
        details: .init(body: [
            plain("npm install --package-lock-only --registry https://"), mark("registry.npmjs.org", "outside-host"),
        ]),
        purpose: "Refresh the lockfile from the public registry",
        owner: .init(quote: "Refresh the webapp's lockfile, then run the build.", source: "typed", match: "covered"),
        lasting: .init(option: "Always allow", scope: "always", patterns: ["npm install …"]))

    private static let npmInstall = "npm install --package-lock-only --registry https://registry.npmjs.org"
}

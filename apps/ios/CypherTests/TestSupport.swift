import SwiftUI
import WebKit
import XCTest
@testable import Cypher

enum TestSupport {
    /// The repository checkout: the nearest ancestor of this file holding
    /// Cargo.toml. Simulator tests read repo fixtures straight from the host,
    /// so no test depends on its own folder depth.
    static func repoRoot(file: String = #filePath) throws -> URL {
        var dir = URL(fileURLWithPath: file).deletingLastPathComponent()
        while dir.path != "/" {
            if FileManager.default.fileExists(atPath: dir.appendingPathComponent("Cargo.toml").path) { return dir }
            dir = dir.deletingLastPathComponent()
        }
        throw CocoaError(.fileNoSuchFile, userInfo: [NSFilePathErrorKey: file])
    }

    /// apps/ios, for project-level files such as export options.
    static func iosRoot() throws -> URL {
        try repoRoot().appendingPathComponent("apps/ios")
    }
}

/// How long a wait may take before it fails. A wait returns the moment its
/// condition holds, so this only bounds a failure. It is long because a loaded
/// CI simulator has taken tens of seconds over a WebKit launch or one
/// navigation push; budgets sized for a developer's Mac failed there.
let waitBudget: Duration = .seconds(30)

/// Thrown by `waitUntil` when its time runs out; the failure is recorded.
struct WaitTimedOut: Error {}

/// Waits until `condition` holds, checking every few milliseconds. On a
/// timeout it records a failure at the caller and throws, so a test never
/// carries on from a state it did not reach. The condition runs on the main
/// actor: most of them read UIKit.
@MainActor
func waitUntil(
    _ what: @autoclosure () -> String, timeout: Duration = waitBudget,
    file: StaticString = #filePath, line: UInt = #line,
    _ condition: @MainActor () async throws -> Bool
) async throws {
    let deadline = ContinuousClock.now + timeout
    while true {
        if try await condition() { return }
        guard ContinuousClock.now < deadline else { break }
        try await Task.sleep(for: .milliseconds(10))
    }
    XCTFail("Timed out waiting for \(what())", file: file, line: line)
    throw WaitTimedOut()
}

/// Returns after the display has drawn `count` more frames. SwiftUI applies
/// at most one write of a navigation path per frame and drops the rest
/// ("bound path tried to update multiple times per frame"), so a test that
/// writes the path again right after a transition waits for a frame first.
@MainActor
func nextFrames(_ count: Int = 2) async {
    await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
        FrameWaiter(count: count, continuation).start()
    }
}

@MainActor
private final class FrameWaiter: NSObject {
    private var remaining: Int
    private var continuation: CheckedContinuation<Void, Never>?
    private var link: CADisplayLink?

    init(count: Int, _ continuation: CheckedContinuation<Void, Never>) {
        remaining = count
        self.continuation = continuation
    }

    func start() {
        let link = CADisplayLink(target: self, selector: #selector(tick))
        link.add(to: .main, forMode: .common)
        self.link = link
    }

    @objc private func tick() {
        remaining -= 1
        guard remaining <= 0 else { return }
        link?.invalidate()
        link = nil
        continuation?.resume()
        continuation = nil
    }
}

/// Waits until `script` returns `true` in `web`. A script may return anything
/// else to describe the state it saw; a timeout reports the last such value,
/// so a failure says where the page was.
@MainActor
func waitUntil(
    _ what: String, in web: WKWebView, script: String, timeout: Duration = waitBudget,
    file: StaticString = #filePath, line: UInt = #line
) async throws {
    var last = "nothing"
    try await waitUntil("\(what) (the page last reported \(last))", timeout: timeout, file: file, line: line) {
        let value = try await web.evaluateJavaScript(script)
        if value as? Bool == true { return true }
        last = value.map { String(describing: $0) } ?? "null"
        return false
    }
}

/// `TranscriptRowBuilder.rows` with fresh parse caches, as a first render
/// builds them.
func buildRows(_ entries: [MessageEntry], pending: [PendingSend] = []) -> [TranscriptRow] {
    var parsers: [String: IncrementalMarkdownParser] = [:]
    var completed: [String: CompletedParse] = [:]
    return TranscriptRowBuilder.rows(
        entries: entries, pendingSends: pending,
        parsers: &parsers, completed: &completed)
}

extension MessageEntry {
    /// A transcript entry for tests: complete, from device "d", created at 1
    /// unless stated.
    static func fixture(
        _ id: String = "m", role: MessageRole = .assistant, parts: [MessagePart],
        createdAt: Int64 = 1, deviceId: String = "d",
        status: MessageStatus? = .complete, isSteer: Bool = false
    ) -> MessageEntry {
        MessageEntry(
            id: id, role: role, parts: parts, createdAt: createdAt, deviceId: deviceId,
            status: status, isSteer: isSteer)
    }
}

/// A key window in the app's scene hosting `rootView`; `close()` hides it
/// and gives key status back to the previous key window.
@MainActor
final class HostedWindow<Root: View> {
    let window: UIWindow
    let host: UIHostingController<Root>
    private let previous: UIWindow?

    init(_ rootView: Root, frame: CGRect? = nil) throws {
        host = UIHostingController(rootView: rootView)
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        previous = scene.windows.first(where: \.isKeyWindow)
        window = UIWindow(windowScene: scene)
        if let frame { window.frame = frame }
        window.rootViewController = host
        window.makeKeyAndVisible()
    }

    func close() {
        window.isHidden = true
        window.rootViewController = nil
        previous?.makeKey()
    }
}

/// The first navigation controller at or under `controller`.
@MainActor
func navigationController(in controller: UIViewController) -> UINavigationController? {
    if let nav = controller as? UINavigationController { return nav }
    for child in controller.children {
        if let nav = navigationController(in: child) { return nav }
    }
    return nil
}

/// The first view of `type` at or under `view`, depth-first.
@MainActor
func firstSubview<T: UIView>(_ type: T.Type, in view: UIView) -> T? {
    if let match = view as? T { return match }
    return view.subviews.lazy.compactMap { firstSubview(type, in: $0) }.first
}

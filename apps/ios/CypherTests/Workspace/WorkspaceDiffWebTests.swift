import XCTest
import SwiftUI
import WebKit
@testable import Cypher

@MainActor
final class WorkspaceDiffWebTests: XCTestCase {
    private let patch = """
        diff --git a/Example.swift b/Example.swift
        --- a/Example.swift
        +++ b/Example.swift
        @@ -1,2 +1,2 @@
        -let value = 1
        +let value = 2
         let end = true

        """

    /// Every wait below outlasts a cold WebKit process launch, which has taken
    /// 23s on a loaded CI runner. The view's own deadline must too, or it
    /// gives up on a render the test is still waiting for.
    private static let launchBudget: Duration = .seconds(60)
    private var savedDeadline = WorkspaceDiffWebView.renderDeadline
    private var savedHighlightDeadline = WorkspaceDiffWebView.highlightDeadline
    private static var sharedHost: Fixture?

    override class func tearDown() {
        MainActor.assumeIsolated {
            sharedHost?.close()
            sharedHost = nil
        }
        super.tearDown()
    }

    /// The page's own highlighting deadlines are raised with the view's, so
    /// no test here meets a product timer it is not testing.
    override func setUp() async throws {
        savedDeadline = WorkspaceDiffWebView.renderDeadline
        savedHighlightDeadline = WorkspaceDiffWebView.highlightDeadline
        WorkspaceDiffWebView.renderDeadline = Self.launchBudget
        WorkspaceDiffWebView.highlightDeadline = Self.launchBudget
    }

    override func tearDown() async throws {
        defer {
            WorkspaceDiffWebView.renderDeadline = savedDeadline
            WorkspaceDiffWebView.highlightDeadline = savedHighlightDeadline
        }
        guard let host = Self.sharedHost else { return }
        do {
            try await host.reset()
        } catch {
            host.close()
            Self.sharedHost = nil
            throw error
        }
    }

    /// Reuses one class-level WKWebView host across tests while resetting DOM,
    /// worker, scroll, selection, and Swift callbacks before every test method.
    private func sharedFixture(
        patch: String, entries: [WorkspaceDiffEntry]? = nil,
        loadSources: ((String) async throws -> WorkspaceDiffSources)? = nil,
        source: WorkspaceSourceDocument? = nil, focusFile: Int? = nil,
        comment: ((String) -> Void)? = nil
    ) async throws -> Fixture {
        if let existing = Self.sharedHost, existing.pageReady {
            existing.configure(
                patch: patch, entries: entries, loadSources: loadSources,
                source: source, focusFile: focusFile, comment: comment)
            return existing
        }
        Self.sharedHost?.close()
        Self.sharedHost = nil
        let created = try Fixture(
            patch: patch, entries: entries, loadSources: loadSources,
            source: source, focusFile: focusFile, comment: comment)
        Self.sharedHost = created
        return created
    }

    /// The shadow root's mounted code rows, as a JS expression.
    private static let rows =
        "[...document.querySelector('diffs-container').shadowRoot.querySelectorAll('[data-content] [data-line]')]"

    @MainActor
    private final class Fixture {
        let window: UIWindow
        let previous: UIWindow?
        let host: UIHostingController<WorkspaceDiffWebView>
        var status: DiffRendererStatus = .loading
        private var renderEpoch = 1
        private var statusGeneration = 0
        init(
            patch: String, entries: [WorkspaceDiffEntry]? = nil,
            loadSources: ((String) async throws -> WorkspaceDiffSources)? = nil,
            source: WorkspaceSourceDocument? = nil, focusFile: Int? = nil,
            comment: ((String) -> Void)? = nil
        ) throws {
            let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
            previous = scene.windows.first(where: \.isKeyWindow)
            window = UIWindow(windowScene: scene)
            host = UIHostingController(
                rootView: WorkspaceDiffWebView(
                    path: "Example.swift", patch: patch, split: false, dark: false,
                    entries: entries, loadSources: loadSources, source: source, focusFile: focusFile,
                    comment: comment, renderEpoch: renderEpoch, onStatus: { _ in }))
            let generation = statusGeneration
            host.rootView.onStatus = { [weak self] in
                guard let self, self.statusGeneration == generation else { return }
                self.status = $0
            }
            window.rootViewController = host
            window.makeKeyAndVisible()
            host.view.setNeedsLayout()
            host.view.layoutIfNeeded()
        }
        func close() {
            statusGeneration += 1
            window.isHidden = true
            window.rootViewController = nil
            previous?.makeKey()
        }
        var pageReady: Bool {
            (web()?.navigationDelegate as? WorkspaceDiffWebView.Coordinator)?.ready == true
        }
        func reset() async throws {
            statusGeneration += 1
            status = .loading
            let old = host.rootView
            // Keep the same renderEpoch/content so Coordinator.update short-circuits
            // without triggering a dummy render, while clearing test closures.
            host.rootView = WorkspaceDiffWebView(
                path: old.path, patch: old.patch, split: old.split, dark: old.dark,
                entries: old.entries, loadSources: nil, source: old.source, focusFile: old.focusFile,
                comment: nil, renderEpoch: old.renderEpoch, onStatus: { _ in })
            host.view.setNeedsLayout()
            host.view.layoutIfNeeded()
            let web = try XCTUnwrap(web())
            _ = try await web.evaluateJavaScript(
                """
                (() => {
                  window.cypherDiff.dispose();
                  document.getSelection()?.removeAllRanges();
                  window.scrollTo(0, 0);
                  document.documentElement.style.colorScheme = '';
                  delete window.PWNED;
                  delete window.selectedRow;
                  delete window.firstRow;
                  return true;
                })()
                """)
        }
        func configure(
            patch: String, entries: [WorkspaceDiffEntry]? = nil,
            loadSources: ((String) async throws -> WorkspaceDiffSources)? = nil,
            source: WorkspaceSourceDocument? = nil, focusFile: Int? = nil,
            comment: ((String) -> Void)? = nil
        ) {
            renderEpoch += 1
            statusGeneration += 1
            let generation = statusGeneration
            status = .loading
            window.makeKeyAndVisible()
            host.rootView = WorkspaceDiffWebView(
                path: "Example.swift", patch: patch, split: false, dark: false,
                entries: entries, loadSources: loadSources, source: source, focusFile: focusFile,
                comment: comment, renderEpoch: renderEpoch,
                onStatus: { [weak self] in
                    guard let self, self.statusGeneration == generation else { return }
                    self.status = $0
                })
            host.view.setNeedsLayout()
            host.view.layoutIfNeeded()
        }
        func update(patch: String? = nil, split: Bool? = nil, dark: Bool? = nil, source: WorkspaceSourceDocument? = nil)
        {
            let old = host.rootView
            statusGeneration += 1
            let generation = statusGeneration
            status = .loading
            host.rootView = WorkspaceDiffWebView(
                path: old.path, patch: patch ?? old.patch,
                split: split ?? old.split, dark: dark ?? old.dark,
                entries: old.entries, loadSources: old.loadSources, source: source ?? old.source,
                focusFile: old.focusFile, comment: old.comment, renderEpoch: old.renderEpoch,
                onStatus: { [weak self] in
                    guard let self, self.statusGeneration == generation else { return }
                    self.status = $0
                }
            )
            host.view.setNeedsLayout()
            host.view.layoutIfNeeded()
        }
        func web(in view: UIView? = nil) -> WKWebView? {
            let view = view ?? host.view!
            if let web = view as? WKWebView { return web }
            return view.subviews.lazy.compactMap { self.web(in: $0) }.first
        }
        func wait(file: StaticString = #filePath, line: UInt = #line) async throws -> WKWebView {
            try await settle(file: file, line: line)
            XCTAssertEqual(status, .rendered, file: file, line: line)
            return try XCTUnwrap(web(), file: file, line: line)
        }
        /// Waits out `.loading` for as long as the view itself would: its own
        /// deadline ends `.loading` first.
        func settle(file: StaticString = #filePath, line: UInt = #line) async throws {
            try await waitUntil(
                "the renderer to finish loading",
                timeout: WorkspaceDiffWebView.renderDeadline + waitBudget, file: file, line: line
            ) { self.status != .loading }
        }
        /// Waits until the highlighted rows are in the DOM: no highlight is in
        /// the worker, and none has arrived that a view has yet to apply.
        func waitForHighlight(in web: WKWebView, file: StaticString = #filePath, line: UInt = #line) async throws {
            try await waitUntil(
                "the highlighted rows", in: web,
                script: "(() => { const i = window.cypherDiff.inspect(); "
                    + "return i.highlighted || JSON.stringify(i); })()",
                file: file, line: line)
        }
    }

    func testOfflineWorkerRendersStructuredDiffAndSwitchesLayoutAndTheme() async throws {
        XCTAssertNotNil(WorkspaceDiffWebView.resourceURL)
        let fixture = try await sharedFixture(patch: patch)
        let web = try await fixture.wait()
        try await fixture.waitForHighlight(in: web)
        XCTAssertFalse(web.configuration.websiteDataStore.isPersistent)
        let info = try await web.evaluateJavaScript("window.cypherDiff.inspect()") as? [String: Any]
        XCTAssertEqual(info?["worker"] as? Bool, true)
        XCTAssertEqual(info?["style"] as? String, "unified")
        let rendered =
            try await web.evaluateJavaScript(
                """
                (() => { const r = document.querySelector('diffs-container').shadowRoot;
                  return { text: r.querySelector('pre').textContent,
                           styled: r.adoptedStyleSheets.length > 0,
                           editable: r.querySelectorAll('textarea,input,[contenteditable=true]').length }; })()
                """) as? [String: Any]
        XCTAssertTrue((rendered?["text"] as? String)?.contains("let value = 2") == true)
        XCTAssertEqual(rendered?["styled"] as? Bool, true)
        XCTAssertEqual(rendered?["editable"] as? Int, 0)
        fixture.update(split: true, dark: true)
        _ = try await fixture.wait()
        let updated = try await web.evaluateJavaScript("window.cypherDiff.inspect().style")
        XCTAssertEqual(updated as? String, "split")
        let scheme = try await web.evaluateJavaScript("document.documentElement.style.colorScheme")
        let containers = try await web.evaluateJavaScript("document.querySelectorAll('diffs-container').length")
        XCTAssertEqual(scheme as? String, "dark")
        XCTAssertEqual(containers as? Int, 1)
    }

    /// Observe the real policy callback without adding test state to the app.
    @MainActor
    private final class NavigationProbe: NSObject, WKNavigationDelegate {
        let coordinator: WorkspaceDiffWebView.Coordinator
        var rejectedURL: URL?

        init(_ coordinator: WorkspaceDiffWebView.Coordinator) {
            self.coordinator = coordinator
        }

        func webView(
            _ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
            decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void
        ) {
            let url = action.request.url
            coordinator.webView(webView, decidePolicyFor: action) { policy in
                if policy == .cancel { self.rejectedURL = url }
                decisionHandler(policy)
            }
        }
    }

    func testRepositoryTextIsDataAndNetworkAccessIsBlocked() async throws {
        let unsafe = patch.replacingOccurrences(
            of: "+let value = 2",
            with: #"+let value = "</script><img src='https://example.invalid/x' onerror='window.PWNED=1'>""#)
        let fixture = try Fixture(patch: unsafe)
        defer { fixture.close() }
        let web = try await fixture.wait()
        let result =
            try await web.evaluateJavaScript(
                """
                (() => { const r = document.querySelector('diffs-container').shadowRoot;
                  return { injected: !!window.PWNED, elements: r.querySelectorAll('img,iframe,script').length,
                           literal: r.querySelector('pre').textContent.includes('</script><img') }; })()
                """) as? [String: Any]
        XCTAssertEqual(result?["injected"] as? Bool, false)
        XCTAssertEqual(result?["elements"] as? Int, 0)
        XCTAssertEqual(result?["literal"] as? Bool, true)
        let blocked: String? = try await withCheckedThrowingContinuation { continuation in
            web.callAsyncJavaScript(
                """
                return await new Promise(resolve => {
                  document.addEventListener('securitypolicyviolation',
                    event => resolve(event.violatedDirective), { once: true });
                  fetch('https://example.invalid/blocked').catch(() => {});
                  setTimeout(() => resolve('timeout'), 2000);
                });
                """, arguments: [:], in: nil, in: .page
            ) { continuation.resume(with: $0.map { $0 as? String }) }
        }
        XCTAssertEqual(blocked, "connect-src")
        let coordinator = try XCTUnwrap(web.navigationDelegate as? WorkspaceDiffWebView.Coordinator)
        let probe = NavigationProbe(coordinator)
        web.navigationDelegate = probe
        defer { web.navigationDelegate = coordinator }
        let blockedURL = URL(string: "https://example.invalid/navigation")!
        web.load(URLRequest(url: blockedURL))
        try await waitUntil("the navigation policy to reject the external URL") {
            probe.rejectedURL == blockedURL
                && !web.isLoading
                && web.url == WorkspaceDiffWebView.resourceURL
        }
        XCTAssertEqual(web.url, WorkspaceDiffWebView.resourceURL)
    }

    func testLargeDiffVirtualizesRowsAndCleansUpBeforeNextFile() async throws {
        let lines = (1...3_000).map { "+let value\($0) = \($0)" }.joined(separator: "\n")
        let large =
            "diff --git a/Example.swift b/Example.swift\n--- /dev/null\n+++ b/Example.swift\n@@ -0,0 +1,3000 @@\n\(lines)\n"
        let fixture = try await sharedFixture(patch: large)
        let web = try await fixture.wait()
        try await fixture.waitForHighlight(in: web)
        let nodes =
            try await web.evaluateJavaScript(
                "document.querySelector('diffs-container').shadowRoot.querySelectorAll('*').length") as? Int
        print("[diff renderer] 3000-line fixture: \(nodes ?? -1) mounted shadow DOM elements")
        XCTAssertLessThan(try XCTUnwrap(nodes), 2_000, "Only a viewport of token spans should be mounted")
        _ = try await web.evaluateJavaScript("window.scrollTo(0, document.documentElement.scrollHeight)")
        // Virtualized scrolling must reveal the final line, not truncate the document.
        try await waitUntil(
            "the final line", in: web,
            script:
                "document.querySelector('diffs-container')?.shadowRoot?.querySelector('pre')?.textContent?.includes('let value3000 = 3000') ?? false"
        )
        let bottomNodes =
            try await web.evaluateJavaScript(
                "document.querySelector('diffs-container').shadowRoot.querySelectorAll('*').length") as? Int
        XCTAssertLessThan(try XCTUnwrap(bottomNodes), 2_000)
        fixture.update(patch: patch)
        _ = try await fixture.wait()
        let text =
            try await web.evaluateJavaScript(
                "document.querySelector('diffs-container').shadowRoot.querySelector('pre').textContent") as? String
        XCTAssertTrue(text?.contains("let value = 2") == true)
        XCTAssertFalse(text?.contains("value3000") == true)
    }

    func testOversizedPatchFailsExplicitlyInsteadOfParsingATruncatedHunk() async throws {
        let fixture = try await sharedFixture(
            patch: "diff --git a/x b/x\n+" + String(repeating: "x", count: 512 * 1024))
        try await fixture.settle()
        XCTAssertEqual(fixture.status, .tooLarge)
    }

    func testWebContentTerminationInvalidatesThePage() async throws {
        let fixture = try Fixture(patch: patch)
        defer { fixture.close() }
        let web = try await fixture.wait()
        let coordinator = try XCTUnwrap(web.navigationDelegate as? WorkspaceDiffWebView.Coordinator)
        coordinator.webViewWebContentProcessDidTerminate(web)
        XCTAssertFalse(fixture.pageReady)
        XCTAssertEqual(fixture.status, .failed)
    }

    func testLatestInputWinsWhileThePageAndWorkerAreStarting() async throws {
        let fixture = try Fixture(patch: patch)
        defer { fixture.close() }
        // No suspension before the first update: the page cannot have posted ready.
        XCTAssertFalse(fixture.pageReady)
        for value in 10...17 {
            fixture.update(
                patch: patch.replacingOccurrences(
                    of: "+let value = 2",
                    with: "+let value = \(value)"))
            try await Task.sleep(for: .milliseconds(20))
        }
        let web = try await fixture.wait()
        try await fixture.waitForHighlight(in: web)
        let text =
            try await web.evaluateJavaScript(
                "document.querySelector('diffs-container').shadowRoot.querySelector('pre').textContent") as? String
        XCTAssertTrue(text?.contains("let value = 17") == true)
        XCTAssertFalse(text?.contains("let value = 10") == true)
    }

    func testCitedLinesSurviveAnInitiallyClampedScroll() async throws {
        let fixture = try Fixture(patch: patch)
        defer { fixture.close() }
        let web = try await fixture.wait()
        // Model WebKit clamping the first reveal to the top before the virtual
        // file has its full scroll range. Leave all later scrolling to WebKit.
        _ = try await web.evaluateJavaScript(
            """
            (() => {
              const scroll = window.scrollTo.bind(window);
              window.scrollTo = (x, y) => {
                if (y <= 0) return scroll(x, y);
                window.scrollTo = scroll;
                window.didClampReveal = true;
                scroll(0, 0);
              };
              return true;
            })()
            """)
        let text = (1...300).map { "let value\($0) = \($0)" }.joined(separator: "\n") + "\n"
        fixture.update(source: .init(text: text, lines: 200...202))
        _ = try await fixture.wait()
        let clamped = try await web.evaluateJavaScript("!!window.didClampReveal") as? Bool
        XCTAssertEqual(clamped, true)
        let scrolled = try await web.evaluateJavaScript("window.scrollY") as? Double
        XCTAssertGreaterThan(scrolled ?? 0, 1_000, "rendered must follow the actual reveal")
        try await waitUntil(
            "line 200 visible in the viewport", in: web,
            script: """
                \(Self.rows).some(row => {
                  const rect = row.getBoundingClientRect();
                  return +row.dataset.line === 200 && rect.top >= 0 && rect.bottom <= innerHeight;
                })
                """)
    }

    func testCitedLinesOpenSelectedAndInView() async throws {
        let text = (1...300).map { "let value\($0) = \($0)" }.joined(separator: "\n") + "\n"
        let fixture = try await sharedFixture(patch: "", source: .init(text: text, lines: 200...202))
        let web = try await fixture.wait()
        let focus =
            try await web.evaluateJavaScript("JSON.stringify(window.cypherDiff.inspect().focusLines)") as? String
        XCTAssertEqual(focus, #"{"start":200,"end":202}"#)
        let scrolled = try await web.evaluateJavaScript("window.scrollY") as? Double
        XCTAssertGreaterThan(scrolled ?? 0, 1_000, "the cited lines are scrolled into view")
        try await waitUntil(
            "the cited lines marked", in: web,
            script:
                "document.querySelector('diffs-container').shadowRoot.querySelectorAll('[data-selected-line]').length > 0"
        )
    }

    /// Pierre's whole-file window, centred on 50-line slices, dropped every
    /// row past line 50 while the viewport's middle was still above it; the
    /// cited lines of a short file scroll it there.
    func testCitedLinesNearTheEndOfAShortFileKeepEveryRow() async throws {
        let text = (1...60).map { "let value\($0) = \($0)" }.joined(separator: "\n") + "\n"
        let fixture = try await sharedFixture(patch: "", source: .init(text: text, lines: 44...45))
        let web = try await fixture.wait()
        let lastRow = """
            Math.max(...[...document.querySelector('diffs-container').shadowRoot
              .querySelectorAll('[data-line]')].map(row => +row.getAttribute('data-line')))
            """
        try await waitUntil(
            "every row of the file mounted", in: web, script: "\(lastRow) >= 60 || `last row ${\(lastRow)}`")
        let scrolled = try await web.evaluateJavaScript("window.scrollY") as? Double
        XCTAssertGreaterThan(scrolled ?? 0, 0)
    }

    func testCommentTakesTheSelectedCodeWithoutLineNumbers() async throws {
        let text = (1...30).map { "let value\($0) = \($0)" }.joined(separator: "\n") + "\n"
        var quotes: [String] = []
        let fixture = try await sharedFixture(patch: "", source: .init(text: text), comment: { quotes.append($0) })
        let web = try await fixture.wait()
        // Highlighting has landed, so the only rebuild is the one forced below.
        try await fixture.waitForHighlight(in: web)
        let selected =
            try await web.evaluateJavaScript(
                """
                (() => { const lines = \(Self.rows);
                  document.getSelection().setBaseAndExtent(lines[2], 0, lines[4], lines[4].childNodes.length);
                  window.selectedRow = lines[4];
                  return document.getSelection().toString(); })()
                """) as? String
        XCTAssertTrue(selected?.contains("let value5 = 5") == true, "lines 3 to 5 are selected: \(selected ?? "nil")")
        // The rows are rebuilt under the selection, as when their highlighting
        // lands while the reader is selecting (CI's quote lost its last line).
        let rebuilt =
            try await web.evaluateJavaScript("window.cypherDiff.rebuild(); !window.selectedRow.isConnected") as? Bool
        XCTAssertEqual(rebuilt, true, "the selected rows were replaced")
        let view = try XCTUnwrap(web as? WorkspaceWebView)
        XCTAssertTrue(view.commentsEnabled)
        view.commentOnSelection?()
        try await waitUntil("the comment's quote") { !quotes.isEmpty }
        XCTAssertEqual(quotes, ["let value3 = 3\nlet value4 = 4\nlet value5 = 5"])
        let cleared = try await web.evaluateJavaScript("document.getSelection().toString()") as? String
        XCTAssertEqual(cleared, "", "the selection goes once commented on")
        // Nothing selected: no comment. The page answers in order, so once a
        // later comment on line 1 arrives, the empty one has been handled.
        view.commentOnSelection?()
        _ = try await web.evaluateJavaScript(
            "(() => { const line = \(Self.rows)[0]; document.getSelection().setBaseAndExtent(line, 0, line, line.childNodes.length); return true; })()"
        )
        view.commentOnSelection?()
        try await waitUntil("the comment on line 1") { quotes.count >= 2 }
        XCTAssertEqual(quotes, ["let value3 = 3\nlet value4 = 4\nlet value5 = 5", "let value1 = 1"])
    }

    /// A selection made while the highlighted rows land holds: the renderer
    /// carries it across the rebuild, so the highlight arriving mid-selection
    /// (the CI failure) and a forced rebuild are the same case.
    func testASelectionSurvivesItsRowsBeingRebuilt() async throws {
        let text = (1...30).map { "let value\($0) = \($0)" }.joined(separator: "\n") + "\n"
        let fixture = try await sharedFixture(patch: "", source: .init(text: text))
        let web = try await fixture.wait()
        try await fixture.waitForHighlight(in: web)
        let text1 =
            try await web.evaluateJavaScript(
                """
                (() => { const lines = \(Self.rows);
                  const end = lines[11];
                  document.getSelection().setBaseAndExtent(lines[9], 0, end, end.childNodes.length);
                  window.firstRow = lines[9];
                  return document.getSelection().toString(); })()
                """) as? String
        let text2 =
            try await web.evaluateJavaScript(
                "window.cypherDiff.rebuild(); window.firstRow.isConnected ? 'not rebuilt' : document.getSelection().toString()"
            ) as? String
        XCTAssertEqual(text1, "let value10 = 10\nlet value11 = 11\nlet value12 = 12")
        XCTAssertEqual(text2, text1)
    }

    func testARoundsFileOpensItsCard() async throws {
        let (_, snapshot, entries) = try await demo()
        let fixture = try await sharedFixture(patch: snapshot.patch, entries: entries, focusFile: 1)
        let web = try await fixture.wait()
        let focus = try await web.evaluateJavaScript("window.cypherDiff.inspect().focusFile") as? Int
        XCTAssertEqual(focus, 1)
    }

    private func demo() async throws -> (WorkspaceBrowserSession, WorkspaceChanges, [WorkspaceDiffEntry]) {
        let model = AppModel()
        model.enterDemoMode()
        let chat = try XCTUnwrap(model.chat(id: "chat-tabs"))
        let session = WorkspaceBrowserSession(model: model, chat: chat)
        let snapshot = try await session.changes()
        let patches = snapshot.patches()
        let entries = snapshot.files.map {
            WorkspaceDiffEntry(
                path: $0.path, patch: patches[$0.path], additions: $0.additions,
                deletions: $0.deletions, binary: $0.binary)
        }
        return (session, snapshot, entries)
    }

    func testContinuousListExpandsSnapshotContextOnDemandAndReleasesItOnCollapse() async throws {
        let (session, snapshot, entries) = try await demo()
        var requested: [String] = []
        let fixture = try await sharedFixture(
            patch: snapshot.patch, entries: entries,
            loadSources: { path in
                requested.append(path)
                return try await session.diffSources(snapshot: snapshot, path: path)
            })
        let web = try await fixture.wait()
        try await fixture.waitForHighlight(in: web)
        let count = try await web.evaluateJavaScript("document.querySelectorAll('.file-header').length")
        XCTAssertEqual(count as? Int, 2)
        XCTAssertTrue(requested.isEmpty, "Do not preload full repository files")
        _ = try await web.evaluateJavaScript(
            """
            window.webkit.messageHandlers.diffRenderer.postMessage({
              event: 'context', id: window.cypherDiff.inspect().id, token: 'bad', file: '999999'
            }); true
            """)
        // The handler judges a request on receipt, and the page's messages
        // arrive in order: one more round trip and it has seen this one.
        _ = try await web.evaluateJavaScript("true")
        XCTAssertTrue(requested.isEmpty, "The bridge must not authorize unknown file indices")
        let text = "document.querySelector('diffs-container').shadowRoot.querySelector('pre').textContent"
        let before = try await web.evaluateJavaScript(text) as? String
        XCTAssertFalse(before?.contains("let value2 = 2") == true)
        _ = try await web.evaluateJavaScript(
            """
            document.querySelector('diffs-container').shadowRoot.querySelector('[data-expand-button]').click()
            """)
        // The collapsed unchanged prefix displays its real source.
        try await waitUntil("the expanded prefix", in: web, script: "\(text).includes('let value2 = 2')")
        XCTAssertEqual(requested, ["Sources/Example.swift"])
        let mounted = "\(Self.rows).length"
        let rowsBefore = try await web.evaluateJavaScript(mounted) as? Int ?? 0
        _ = try await web.evaluateJavaScript(
            """
            document.querySelector('diffs-container').shadowRoot.querySelector('[data-expand-button]').click()
            """)
        // A second request would hold the rows back until it answered.
        try await waitUntil(
            "the second gap's rows", in: web, script: "\(mounted) > \(rowsBefore) || `${\(mounted)} rows`")
        XCTAssertEqual(requested.count, 1, "Other gaps reuse the same validated source pair")
        _ = try await web.evaluateJavaScript("document.querySelector('.file-header').click()")
        let bytes = try await web.evaluateJavaScript("window.cypherDiff.inspect().retainedSourceBytes")
        XCTAssertEqual(bytes as? Int, 0)
        let collapsed = try await web.evaluateJavaScript(
            "document.querySelector('.file-header').getAttribute('aria-expanded')")
        XCTAssertEqual(collapsed as? String, "false")
        _ = try await web.evaluateJavaScript("document.querySelector('.file-header').click()")
        try await waitUntil(
            "the reopened file's rows", in: web,
            script: "!!document.querySelector('diffs-container')?.shadowRoot?.querySelector('[data-expand-button]')")
        let again = try await web.evaluateJavaScript(text) as? String
        XCTAssertFalse(again?.contains("let value2 = 2") == true, "Reopened file starts folded")
    }

    func testStaleContextLeavesTheDiffIntactAndRequestsRefresh() async throws {
        let (_, snapshot, entries) = try await demo()
        let fixture = try await sharedFixture(
            patch: snapshot.patch, entries: entries,
            loadSources: { _ in throw WorkspaceDiffContextError.stale })
        let web = try await fixture.wait()
        _ = try await web.evaluateJavaScript(
            "document.querySelector('diffs-container').shadowRoot.querySelector('[data-expand-button]').click()")
        try await waitUntil(
            "a stale context asking for a refresh", in: web,
            script: "(document.querySelector('.context-notice')?.textContent ?? '').includes('Refresh')")
        XCTAssertEqual(fixture.status, .rendered, "One failed expansion should not blank the whole list")
        let text =
            try await web.evaluateJavaScript(
                "document.querySelector('diffs-container').shadowRoot.querySelector('pre').textContent") as? String
        XCTAssertFalse(text?.contains("let value2 = 2") == true)
        XCTAssertTrue(text?.contains("Hello from Cypher") == true)
    }

    func testRenameOnlyCanRevealUnchangedCode() async throws {
        let patch =
            "diff --git a/Old.swift b/New.swift\nsimilarity index 100%\nrename from Old.swift\nrename to New.swift\n"
        let fixture = try await sharedFixture(
            patch: patch,
            entries: [
                .init(path: "New.swift", patch: patch, additions: 0, deletions: 0, binary: false)
            ],
            loadSources: { path in
                XCTAssertEqual(path, "New.swift")
                return WorkspaceDiffSources(
                    diffChecksum: "rename", oldText: "let unchanged = 1\n",
                    newText: "let unchanged = 1\n", binary: false, truncated: false, stale: false)
            })
        let web = try await fixture.wait()
        _ = try await web.evaluateJavaScript("document.querySelector('.context-notice button').click()")
        try await waitUntil(
            "the unchanged code", in: web,
            script:
                "document.querySelector('diffs-container')?.shadowRoot?.querySelector('pre')?.textContent.includes('unchanged') ?? false"
        )
        let editable = try await web.evaluateJavaScript(
            """
            document.querySelector('diffs-container').shadowRoot.querySelectorAll('textarea,input,[contenteditable=true]').length
            """)
        XCTAssertEqual(editable as? Int, 0)
    }

    private func capture(_ web: WKWebView, _ name: String) async throws {
        let image: UIImage = try await withCheckedThrowingContinuation { continuation in
            web.takeSnapshot(with: nil) { image, error in
                if let image {
                    continuation.resume(returning: image)
                } else {
                    continuation.resume(throwing: error ?? NSError(domain: "Snapshot", code: 1))
                }
            }
        }
        let attachment = XCTAttachment(image: image)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    func testPresentationGeometryAndContextStates() async throws {
        let (_, snapshot, entries) = try await demo()
        // The context load answers when the test lets it, not after a time.
        let (release, released) = AsyncStream<Void>.makeStream()
        let fixture = try await sharedFixture(
            patch: snapshot.patch, entries: entries,
            loadSources: { _ in
                for await _ in release { break }
                throw WorkspaceDiffContextError.stale
            })
        defer { released.finish() }
        let web = try await fixture.wait()
        let geometry = """
            (() => {
              const h = document.querySelector('.file-header').getBoundingClientRect();
              const icon = document.querySelector('.file-disclosure').getBoundingClientRect();
              const symbol = document.querySelector('.file-symbol').getBoundingClientRect();
              return [h.height, icon.x + icon.width / 2, icon.y + icon.height / 2,
                symbol.y + symbol.height / 2, h.y + h.height / 2,
                document.querySelector('.file-header .file-stat').getBoundingClientRect().right,
                document.querySelector('.changes-summary .file-stat').getBoundingClientRect().right];
            })()
            """
        let expanded = try await web.evaluateJavaScript(geometry) as! [Double]
        XCTAssertEqual(expanded[2], expanded[4], accuracy: 0.5)
        XCTAssertEqual(expanded[3], expanded[4], accuracy: 0.5)
        XCTAssertEqual(expanded[5], expanded[6], accuracy: 0.5, "Summary and file counts share a trailing column")
        _ = try await web.evaluateJavaScript("document.querySelector('.file-header').click()")
        let collapsed = try await web.evaluateJavaScript(geometry) as! [Double]
        // Equal within a hundredth of a pixel, under WebKit's 1/64 px layout
        // unit, not bit for bit: the chevron turns with a 140 ms transition,
        // and a read that lands mid-turn gets its center through the rotation
        // matrix's trigonometry (CI, 2026-12-13: 68.0 against 68.00000190734863).
        // The claim holds at every angle; float rounding is not a moved pixel.
        XCTAssertEqual(expanded.count, collapsed.count)
        for (index, (before, after)) in zip(expanded, collapsed).enumerated() {
            XCTAssertEqual(
                before, after, accuracy: 0.01,
                "Rotating the same SVG must preserve its center and row height (value \(index): \(expanded) vs \(collapsed))"
            )
        }
        let emptyHeight =
            try await web.evaluateJavaScript("document.querySelector('.file-body').getBoundingClientRect().height")
            as! Double
        XCTAssertEqual(emptyHeight, 0, "Collapsed files must not retain blank padding")
        _ = try await web.evaluateJavaScript("document.querySelector('.file-header').click()")
        // The reopened file's rows mount over the next frames.
        try await waitUntil(
            "the reopened file's folded context", in: web,
            script: "!!document.querySelector('diffs-container')?.shadowRoot?.querySelector('[data-expand-button]')")
        _ = try await web.evaluateJavaScript(
            "document.querySelector('diffs-container').shadowRoot.querySelector('[data-expand-button]').click()")
        let noticeState = "document.querySelector('.context-notice').dataset.state"
        try await waitUntil("the notice while the load is under way", in: web, script: "\(noticeState) === 'loading'")
        try await capture(web, "context-loading")
        released.yield()
        try await waitUntil("a stale load's warning", in: web, script: "\(noticeState) === 'warning'")
        try await capture(web, "context-stale")
        let centered = try await web.evaluateJavaScript(
            """
            (() => { const n = document.querySelector('.context-notice').getBoundingClientRect();
              const i = document.querySelector('.notice-icon').getBoundingClientRect();
              return Math.abs((n.y + n.height / 2) - (i.y + i.height / 2)) < 0.5; })()
            """)
        XCTAssertEqual(centered as? Bool, true)
    }

    func testFileStatesAndLongPathsStayWithinTheViewport() async throws {
        let entries: [WorkspaceDiffEntry] = [
            .init(path: "Assets/Brand.png", patch: nil, additions: 0, deletions: 0, binary: true),
            .init(
                path: "Sources/Networking/Transport/AReallyLongConnectionCoordinator.swift",
                patch: nil, additions: 12_340, deletions: 321, binary: false),
        ]
        let fixture = try await sharedFixture(patch: "", entries: entries)
        let web = try await fixture.wait()
        for dark in [false, true] {
            if dark {
                fixture.update(dark: true)
                _ = try await fixture.wait()
            }
            let fits = try await web.evaluateJavaScript(
                """
                [...document.querySelectorAll('.file-header')].every(h => {
                  const r = h.getBoundingClientRect(), title = h.querySelector('.file-name').getBoundingClientRect(),
                    stats = h.querySelector('.file-stat').getBoundingClientRect();
                  return r.right <= innerWidth && title.right <= stats.left;
                })
                """)
            XCTAssertEqual(fits as? Bool, true)
            let extensionVisible = try await web.evaluateJavaScript(
                """
                (() => { const suffix = document.querySelectorAll('.file-extension')[1];
                  return suffix.textContent === '.swift' && suffix.getBoundingClientRect().width >= 20; })()
                """)
            XCTAssertEqual(extensionVisible as? Bool, true, "Truncating a long filename preserves its extension")
            try await capture(web, dark ? "dark-file-states" : "light-file-states")
        }
    }

    func testSourceReaderHighlightsAndReusesWorkerAcrossWrapAndTheme() async throws {
        let source = WorkspaceBrowserSession.readerExample
        var requested = false
        let fixture = try await sharedFixture(
            patch: "",
            loadSources: { _ in
                requested = true
                throw WorkspaceDiffContextError.unavailable
            }, source: .init(text: source))
        let web = try await fixture.wait()
        try await fixture.waitForHighlight(in: web)
        let painted =
            try await web.evaluateJavaScript(
                "document.querySelector('diffs-container').shadowRoot.querySelectorAll('[data-content] span[style]').length > 0"
            ) as? Bool
        XCTAssertEqual(painted, true, "The worker's highlighting must reach the rows")
        XCTAssertEqual(web.accessibilityIdentifier, "workspace-source-web")
        let info = try await web.evaluateJavaScript("window.cypherDiff.inspect()") as! [String: Any]
        XCTAssertEqual(info["mode"] as? String, "file")
        let detail =
            try await web.evaluateJavaScript(
                """
                (() => { const r = document.querySelector('diffs-container').shadowRoot;
                  const line = r.querySelector('[data-content] [data-line]');
                  const range = document.createRange(); range.selectNodeContents(line);
                  return { text: range.toString(), selectable: getComputedStyle(line).webkitUserSelect,
                    numbers: r.querySelectorAll('[data-column-number]').length,
                    styled: r.querySelectorAll('[data-content] span[style]').length,
                    editable: r.querySelectorAll('textarea,input,[contenteditable=true]').length,
                    changes: r.querySelectorAll('[data-line-type^="change-"]').length };
                })()
                """) as! [String: Any]
        // Native long-press/Copy is covered in UI tests; document.getSelection()
        // does not expose a native Shadow DOM selection uniformly in WebKit.
        XCTAssertTrue((detail["text"] as? String)?.contains("import Foundation") == true)
        XCTAssertEqual(detail["selectable"] as? String, "text")
        XCTAssertTrue((detail["numbers"] as? Int ?? 0) > 0)
        XCTAssertTrue((detail["styled"] as? Int ?? 0) > 0)
        XCTAssertEqual(detail["editable"] as? Int, 0)
        XCTAssertEqual(detail["changes"] as? Int, 0)
        _ = try await web.evaluateJavaScript(
            """
            window.webkit.messageHandlers.diffRenderer.postMessage({
              event:'context', id:window.cypherDiff.inspect().id, token:'reader-test', file:'0'
            }); true
            """)
        fixture.update(dark: true, source: .init(text: source, wrap: true))
        _ = try await fixture.wait()
        let updated = try await web.evaluateJavaScript("window.cypherDiff.inspect()") as! [String: Any]
        XCTAssertEqual(updated["generation"] as? Int, info["generation"] as? Int)
        XCTAssertEqual(updated["wrap"] as? Bool, true)
        XCTAssertFalse(requested, "A source reader cannot request another file's context")
        let overflow = try await web.evaluateJavaScript(
            "document.querySelector('diffs-container').shadowRoot.querySelector('pre').dataset.overflow")
        XCTAssertEqual(overflow as? String, "wrap")
    }

    func testSourceVirtualizationPreservesReadingPositionAndTreatsMarkupAsText() async throws {
        let text = (1...500).map {
            "let value\($0) = \"A long line that wraps across the viewport without changing the source.\""
        }.joined(separator: "\n")
        let fixture = try await sharedFixture(patch: "", source: .init(text: text))
        let web = try await fixture.wait()
        let visibleLine = """
            (() => { const rows = [...document.querySelector('diffs-container').shadowRoot.querySelectorAll('[data-content] [data-line]')];
              return Number(rows.find(r => r.getBoundingClientRect().top >= 0)?.dataset.lineIndex ?? -1); })()
            """
        // `rendered` can arrive before the virtualizer has sized the document,
        // when a scroll to 4000 would clamp to the top.
        try await waitUntil(
            "the virtualized file at its full height", in: web,
            script: "document.documentElement.scrollHeight > 4000 + innerHeight")
        _ = try await web.evaluateJavaScript("window.scrollTo(0, 4000); true")
        // Scrolling must mount the rows it reaches.
        try await waitUntil("the rows at 4000", in: web, script: "\(visibleLine) > 100 || `line ${\(visibleLine)}`")
        let before = try await web.evaluateJavaScript(visibleLine) as? Int ?? -1
        fixture.update(source: .init(text: text, wrap: true))
        // `rendered` comes once the rows have reflowed and the line holds.
        _ = try await fixture.wait()
        let after = try await web.evaluateJavaScript(visibleLine) as? Int ?? -1
        XCTAssertGreaterThan(before, 100)
        XCTAssertEqual(Double(before), Double(after), accuracy: 2, "Wrapping must keep line \(before) in view")
        let count =
            try await web.evaluateJavaScript(
                "document.querySelector('diffs-container').shadowRoot.querySelectorAll('[data-content] [data-line]').length"
            ) as? Int ?? 500
        XCTAssertLessThanOrEqual(count, 150)
        fixture.update(source: .init(text: "</script><img src='https://example.invalid/a' onerror='alert(1)'>\n你好 🌿"))
        _ = try await fixture.wait()
        let safe = try await web.evaluateJavaScript(
            """
            (() => { const r = document.querySelector('diffs-container').shadowRoot;
              return r.querySelectorAll('img,iframe,script').length === 0 &&
                r.querySelector('pre').textContent.includes('</script><img'); })()
            """)
        XCTAssertEqual(safe as? Bool, true)
    }

    func testSourceRendererFailureFallsBackWithoutLosingText() async throws {
        let source = WorkspaceBrowserSession.readerExample
        let hosted = try HostedWindow(WorkspaceSourceView(path: "Example.swift", text: source, partial: true))
        defer { hosted.close() }
        let host = hosted.host
        var web: WKWebView?
        var state = "no web view"
        try await waitUntil("the source page rendered (\(state))", timeout: WorkspaceDiffWebView.renderDeadline) {
            web = firstSubview(WKWebView.self, in: host.view)
            guard let web else { return false }
            let status = try? await web.evaluateJavaScript("window.cypherDiff?.inspect().status ?? 'starting'")
            state = status as? String ?? "starting"
            return state == "rendered"
        }
        let loaded = try XCTUnwrap(web)
        _ = try await loaded.evaluateJavaScript(
            """
            window.webkit.messageHandlers.diffRenderer.postMessage({
              event:'error', id:window.cypherDiff.inspect().id
            }); true
            """)
        try await waitUntil("the plain-text fallback") { firstSubview(UITextView.self, in: host.view) != nil }
        let plain = try XCTUnwrap(firstSubview(UITextView.self, in: host.view))
        XCTAssertEqual(plain.text, source)
        XCTAssertFalse(plain.isEditable)
        XCTAssertTrue(plain.isSelectable)
        XCTAssertNil(firstSubview(WKWebView.self, in: host.view))
    }
}

import XCTest
import SwiftUI
@testable import Cypher

@MainActor
private final class NavigationDriver: ObservableObject {
    @Published var path: [Route] = []
}

private struct NavigationChromeFixture: View {
    @ObservedObject var driver: NavigationDriver
    let model: AppModel

    var body: some View {
        NavigationStack(path: $driver.path) {
            Text("Projects")
                .navigationTitle("Projects")
                .navigationBarTitleDisplayMode(.inline)
                .toolbarBackground(.hidden, for: .navigationBar)
                .navigationDestination(for: Route.self) { route in
                    switch route {
                    case .space(let id): SpaceView(spaceId: id, path: $driver.path)
                    case .chat(let id): SessionView(chatId: id, path: $driver.path).id(id)
                    case .newSession(let id): NewSessionView(spaceId: id, path: $driver.path)
                    case .quickChat(let id):
                        NewSessionView(spaceId: "", path: $driver.path, quickDeviceId: id)
                    case .bot(let id): BotView(botId: id, path: $driver.path)
                    }
                }
        }
        .environment(model)
    }
}

@MainActor
final class NavigationChromeTests: XCTestCase {
    /// Waits for `condition`; a timeout reports where UIKit and the path were.
    private func settle(
        _ nav: UINavigationController? = nil, _ driver: NavigationDriver? = nil,
        file: StaticString = #filePath, line: UInt = #line, _ condition: @MainActor () -> Bool
    ) async throws {
        try await waitUntil(
            "the navigation to settle (controllers: \(nav?.viewControllers.count ?? -1), "
                + "in transition: \(nav?.transitionCoordinator != nil), path: \(driver?.path ?? []))",
            file: file, line: line, condition)
    }

    /// Settles a transition, then lets SwiftUI's own write of the path land:
    /// it records the finished transition in the frame UIKit reports it done,
    /// and a path change in that same frame is dropped, leaving the stack on
    /// screen and the path apart for good (CI, 4 times).
    private func settleTransition(
        _ nav: UINavigationController, _ driver: NavigationDriver, controllers: Int,
        file: StaticString = #filePath, line: UInt = #line
    ) async throws {
        try await settle(nav, driver, file: file, line: line) {
            nav.viewControllers.count == controllers && nav.transitionCoordinator == nil
        }
        await nextFrames()
    }

    func testSessionTitlesStayOutOfBackButtonGroupAcrossAnimatedPushAndPop() async throws {
        // No restore/login/network. Use the same views as production, backed
        // by an isolated in-memory demo and an explicitly driven navigation path.
        let model = AppModel()
        model.enterDemoMode()
        let driver = NavigationDriver()
        let hosted = try HostedWindow(NavigationChromeFixture(driver: driver, model: model))
        defer { hosted.close() }
        let host = hosted.host
        try await settle { navigationController(in: host) != nil }
        let nav = try XCTUnwrap(navigationController(in: host))
        driver.path = [.space("space-cypher")]
        try await settleTransition(nav, driver, controllers: 2)
        let project = try XCTUnwrap(nav.topViewController)

        for destination: Route in [.chat("chat-tabs"), .newSession(spaceId: "space-cypher")] {
            withAnimation { driver.path.append(destination) }
            try await settleTransition(nav, driver, controllers: 3)
            let item = try XCTUnwrap(nav.navigationBar.topItem)
            XCTAssertEqual(
                item.leftBarButtonItems?.count ?? 0, 0,
                "A static session title must not be a wide leading bar button")
            XCTAssertTrue(
                item.leadingItemGroups.flatMap(\.barButtonItems).isEmpty,
                "iOS 26 toolbar groups must not contain the static session title")
            XCTAssertNotNil(item.titleView, "Use the native title-view slot")
            XCTAssertFalse(item.hidesBackButton, "Keep native Back rather than a replacement button")
            XCTAssertNotNil(nav.interactivePopGestureRecognizer)

            withAnimation { driver.path.removeLast() }
            try await settleTransition(nav, driver, controllers: 2)
            XCTAssertTrue(nav.topViewController === project)
            let restored = try XCTUnwrap(nav.navigationBar.topItem)
            XCTAssertEqual(restored.leftBarButtonItems?.count ?? 0, 0)
            XCTAssertTrue(restored.leadingItemGroups.flatMap(\.barButtonItems).isEmpty)
            XCTAssertFalse(restored.hidesBackButton)
        }
    }

    func testNotificationOpenReusesVisibleChatInsteadOfRebuildingTheStack() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let driver = NavigationDriver()
        let hosted = try HostedWindow(NavigationChromeFixture(driver: driver, model: model))
        defer { hosted.close() }
        let host = hosted.host
        try await settle { navigationController(in: host) != nil }
        let nav = try XCTUnwrap(navigationController(in: host))

        driver.path = SessionNavigation.openingNotification("chat-tabs", in: [])
        try await settleTransition(nav, driver, controllers: 2)
        XCTAssertEqual(driver.path, [.chat("chat-tabs")])

        driver.path = SessionNavigation.openingNotification("chat-tabs", in: driver.path)
        try await settleTransition(nav, driver, controllers: 2)
        XCTAssertEqual(nav.viewControllers.count, 2)
        XCTAssertEqual(driver.path, [.chat("chat-tabs")])
    }
}

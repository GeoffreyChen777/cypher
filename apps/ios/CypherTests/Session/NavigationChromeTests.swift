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
    private func settle(
        _ state: @autoclosure () -> String = "",
        file: StaticString = #filePath, line: UInt = #line, _ condition: @MainActor () -> Bool
    ) async throws {
        try await waitUntil("the navigation to settle\(state())", file: file, line: line, condition)
    }

    /// Where a stack stuck: the bound path against UIKit's controllers.
    private func describe(_ nav: UINavigationController, _ driver: NavigationDriver) -> String {
        " (path \(driver.path), \(nav.viewControllers.count) controllers, "
            + (nav.transitionCoordinator != nil
                ? "animating)" : nav.isBetweenScreens ? "accepted, not started)" : "on screen)")
    }

    /// The gap a path write must not land in (CI, F3-2): UIKit has taken a
    /// push (`viewControllers` holds it) and starts it on a later layout
    /// pass. Until then there is no transition coordinator, so a wait on
    /// "no coordinator" called the push done and popped inside it; SwiftUI
    /// dropped that pop and the stack stayed pushed under a popped path.
    /// `isBetweenScreens` (and the notification route's wait, which reads it
    /// through `NavigationProbe`) counts the gap as under way.
    func testAPushUIKitHasTakenButNotStartedIsStillUnderWay() async throws {
        let nav = UINavigationController(rootViewController: UIViewController())
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let previous = scene.windows.first(where: \.isKeyWindow)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = nav
        window.makeKeyAndVisible()
        defer {
            window.isHidden = true
            window.rootViewController = nil
            previous?.makeKey()
        }
        let probe = NavigationProbe()
        probe.controller = nav

        // The stack has not shown its root yet (as a hosted stack right after
        // it exists): UIKit takes the push and defers it.
        let pushed = UIViewController()
        nav.pushViewController(pushed, animated: true)
        XCTAssertEqual(nav.viewControllers.count, 2)
        XCTAssertNil(nav.transitionCoordinator, "A deferred push has no coordinator yet")
        XCTAssertNil(pushed.viewIfLoaded?.window)
        XCTAssertTrue(nav.isBetweenScreens, "A push UIKit has taken is under way before it animates")
        XCTAssertTrue(probe.transitioning, "A notification route must wait it out too")

        try await waitUntil("the push to show") { !nav.isBetweenScreens }
        XCTAssertTrue(nav.topViewController === pushed)
        XCTAssertNotNil(pushed.view.window)
        XCTAssertNil(nav.transitionCoordinator)
        XCTAssertFalse(probe.transitioning)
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
        try await settle(describe(nav, driver)) { nav.viewControllers.count == 2 && !nav.isBetweenScreens }
        let project = try XCTUnwrap(nav.topViewController)

        for destination: Route in [.chat("chat-tabs"), .newSession(spaceId: "space-cypher")] {
            withAnimation { driver.path.append(destination) }
            try await settle(describe(nav, driver)) { nav.viewControllers.count == 3 && !nav.isBetweenScreens }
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
            try await settle(describe(nav, driver)) { nav.viewControllers.count == 2 && !nav.isBetweenScreens }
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
        try await settle(describe(nav, driver)) { nav.viewControllers.count == 2 && !nav.isBetweenScreens }
        XCTAssertEqual(driver.path, [.chat("chat-tabs")])

        driver.path = SessionNavigation.openingNotification("chat-tabs", in: driver.path)
        try await settle(describe(nav, driver)) { nav.viewControllers.count == 2 && !nav.isBetweenScreens }
        XCTAssertEqual(nav.viewControllers.count, 2)
        XCTAssertEqual(driver.path, [.chat("chat-tabs")])
    }
}

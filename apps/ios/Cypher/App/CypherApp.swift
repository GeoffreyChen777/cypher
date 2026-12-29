// Cypher for iOS — a viewport onto the cypher mesh. The phone is a peer
// device: it joins the workspace and session doc rooms and drives remote
// engines through the durable command queue.

import SwiftUI

@main
struct CypherApp: App {
    @UIApplicationDelegateAdaptor(PushAppDelegate.self) private var pushDelegate
    @State private var model: AppModel?
    @Environment(\.scenePhase) private var scenePhase

    init() {
        // Only the two hosted unit-test schemes opt into the lightweight window.
        // UI tests launch a separate app process, and Release always runs the real app.
        #if DEBUG || CYPHER_DEVELOPMENT
            let env = ProcessInfo.processInfo.environment
            let isUnitTesting = env["CYPHER_UNIT_TEST_HOST"] == "1" && env["XCTestConfigurationFilePath"] != nil
        #else
            let isUnitTesting = false
        #endif
        _model = State(initialValue: isUnitTesting ? nil : AppModel())
        guard !isUnitTesting else { return }

        // Navigation titles in the app's type. Only the text attributes: a
        // UINavigationBarAppearance override would replace the system's
        // Liquid Glass bar treatment.
        let bar = UINavigationBar.appearance()
        if let large = UIFont(name: "Geist-SemiBold", size: 32) {
            bar.largeTitleTextAttributes = [.font: UIFontMetrics(forTextStyle: .largeTitle).scaledFont(for: large)]
        }
        if let inline = UIFont(name: "Geist-SemiBold", size: 17) {
            bar.titleTextAttributes = [.font: UIFontMetrics(forTextStyle: .headline).scaledFont(for: inline)]
        }
    }

    /// The main window's scene: Home (RootView).
    static let mainWindowID = "main"

    var body: some Scene {
        WindowGroup(id: Self.mainWindowID) {
            if let model {
                RootView()
                    .environment(model)
                    // Monochrome controls: glass buttons, toolbar icons, and
                    // toggles follow the text color — accent stays paint
                    // for status/markdown, never chrome.
                    .tint(Theme.text)
                    .background(Theme.bg)
                    .onAppear { pushDelegate.controller = model.notifications }
                    .overlay(alignment: .top) {
                        InAppNotificationBanner(controller: model.notifications, data: model.data)
                    }
                    .modifier(AppAppearanceModifier())
                    .onChange(of: scenePhase) { _, phase in
                        if phase == .background {
                            model.notifications.setForeground(false)
                            model.didEnterBackground()
                        } else if phase == .active {
                            // Case A (short switch before keep-alive expiration):
                            // sockets stayed live — non-disruptive check only.
                            // Case B (after suspension): tear down dead sockets
                            // and redial immediately in parallel.
                            let resume = model.foregrounded()
                            model.notifications.setForeground(true, afterSuspension: resume.afterSuspension)
                        } else {
                            model.notifications.setForeground(false)
                        }
                    }
            } else {
                Color.clear
            }
        }
        .commands { CypherCommands() }

        // iPad: a session in a window of its own ("Open in New Window").
        WindowGroup("Session", id: SessionWindow.id, for: String.self) { $chatId in
            if let model {
                SessionWindow(chatId: chatId)
                    .environment(model)
                    .tint(Theme.text)
                    .background(Theme.bg)
                    .modifier(AppAppearanceModifier())
            }
        }
    }
}

struct RootView: View {
    @Environment(AppModel.self) private var model
    @State private var showSplash = BootSplash.enabled()

    var body: some View {
        Group {
            switch model.phase {
            case .signedOut:
                SignInView()
            case .pickingOrg(let tokens, let orgs):
                OrgPickerView(tokens: tokens, orgs: orgs)
            case .ready:
                if model.demo != nil, let viewport = model.launchViewport {
                    DemoViewportHost(viewport: viewport) {
                        HomeView()
                    }
                } else {
                    HomeView()
                }
            }
        }
        .overlay {
            if showSplash {
                BootSplashView(ready: splashReady) { showSplash = false }
            }
        }
        .task { model.restore() }
    }

    /// Read only while the splash is up, so RootView stops observing the
    /// workspace rows once it's gone.
    private var splashReady: Bool {
        BootSplash.contentReady(
            restored: model.restored, phase: model.phase,
            demo: model.demo != nil,
            connected: model.workspace?.connected == true,
            hasRows: !model.spaces.isEmpty || !model.allChats.isEmpty)
    }
}

/// Demo-only viewport wrapper for `-demo-viewport WxH`. Fits unrotated when the
/// requested bounds fit the screen, or rotates 90° when landscape width exceeds
/// a portrait-locked simulator screen.
private struct DemoViewportHost<Content: View>: View {
    let viewport: CGSize
    @ViewBuilder var content: Content

    var body: some View {
        GeometryReader { proxy in
            let needsRotation =
                viewport.width > proxy.size.width
                && viewport.width <= proxy.size.height + 1
                && viewport.height <= proxy.size.width + 1
            ZStack {
                Theme.bg.ignoresSafeArea()
                if needsRotation {
                    content
                        .frame(width: viewport.width, height: viewport.height)
                        .clipped()
                        .rotationEffect(.degrees(-90))
                } else {
                    content
                        .frame(
                            width: min(viewport.width, proxy.size.width),
                            height: min(viewport.height, proxy.size.height)
                        )
                        .clipped()
                }
            }
            .frame(width: proxy.size.width, height: proxy.size.height)
        }
        .ignoresSafeArea()
        .statusBarHidden(true)
    }
}

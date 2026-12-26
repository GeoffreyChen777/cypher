// Demo launch rig: `-demo` launch arguments pick a route, sheet, synthetic
// transcripts and scripted animations for screenshots and benchmarks.

import Foundation
import SwiftUI
import UIKit

extension AppModel {
    /// Applies the `-demo` launch arguments (after the debug-rig overrides).
    func applyDemoLaunchArguments(_ args: [String]) {
        enterDemoMode()
        if args.contains("-demo-many") { demo?.addManyProjects() }
        // DemoDataset+Providers.swift: Settings → Permissions with the sandbox unavailable.
        if let ix = args.firstIndex(of: "-demo-sandbox"), ix + 1 < args.count {
            demo?.setDemoSandboxProblem(args[ix + 1])
        }
        if args.contains("-demo-history") { demo?.addSessionHistory() }
        if args.contains("-demo-needs") || args.contains("-demo-needs-many") {
            // DemoDataset+NeedsYou.swift: a permission prompt, a long title.
            demo?.addNeedsYouStates(many: args.contains("-demo-needs-many"))
        }
        // DemoDataset+Topics.swift: earlier topics above Ember's chat.
        if args.contains("-demo-topics") { demo?.addTopics() }
        // DemoDataset+Bots.swift: delegated Work v2 card, detail & steer demo.
        if args.contains("-demo-work-v2") { demo?.addDelegateWorkDemo() }
        // DemoDataset+PlanAsks.swift: a plan's questions, every way one asks.
        if args.contains("-demo-plan-asks") { demo?.addPlanAsks() }
        // `-plan-asks-answer <chat id>`: that question answered elsewhere
        // (another device) once the app is up.
        if let ix = args.firstIndex(of: "-plan-asks-answer"), ix + 1 < args.count, let demo {
            demo.answerPlanAsk(chatId: args[ix + 1], requestId: "")
        }
        if args.contains("-demo-long-plans"), let demo {
            // DemoDataset+PlanBodies.swift: bodies now, never, or after N s.
            let late = args.firstIndex(of: "-plan-bodies-late").flatMap { ix in
                ix + 1 < args.count ? Double(args[ix + 1]) : nil
            }
            demo.addLongPlans(bodies: late == nil && !args.contains("-plan-bodies-missing"))
            if let late {
                Task { @MainActor in
                    try? await Task.sleep(for: .seconds(late))
                    demo.writePlanBodies()
                }
            }
        }
        if let ix = args.firstIndex(of: "-route"), ix + 1 < args.count {
            let spec = args[ix + 1]
            if spec.hasPrefix("chat:") {
                let chatId = String(spec.dropFirst("chat:".count))
                launchRoute = .chat(chatId)
                if args.contains("-big"), let demo {
                    // Scroll-settle stress. Injected BEFORE the transcript
                    // appears, which is the warm-session case: rows are
                    // already there at first layout, so neither the
                    // rows-arrived nor the streamed-growth anchor ever
                    // fires and `.task` is the only thing holding the
                    // bottom — against hundreds of lazily-estimated rows.
                    demo.sessionStore(for: chatId)
                        .setEntries(BenchRunner.syntheticEntries(turns: 120))
                }
                if let ix = args.firstIndex(of: "-turns"), ix + 1 < args.count,
                    let turns = Int(args[ix + 1]), let demo
                {
                    // A session of any length, e.g. for the turn scrubber.
                    demo.sessionStore(for: chatId)
                        .setEntries(BenchRunner.syntheticEntries(turns: turns))
                }
                if args.contains("-huge"), let demo {
                    // Warm-reopen stress at real-conversation scale — the
                    // estimated-height error grows with row count, and the
                    // settle must converge against it.
                    demo.sessionStore(for: chatId)
                        .setEntries(BenchRunner.syntheticEntries(turns: 600))
                }
                if args.contains("-slow-pages"), let demo {
                    // Earlier pages land 45s after they're asked for, so one
                    // lands while the reader rests at the top — even the page
                    // a short opening window asks for as it shows.
                    demo.sessionStore(for: chatId).fedPageDelay = .seconds(45)
                }
                if args.contains("-stream"), let demo {
                    // Screenshot rig: kick off the scripted streaming reply.
                    let store = demo.sessionStore(for: chatId)
                    Task { @MainActor in
                        try? await Task.sleep(nanoseconds: 2_000_000_000)
                        store.demoResponder?("Show me the streamed reply path.", false, [])
                    }
                }
            } else if spec.hasPrefix("space:") {
                launchRoute = .space(String(spec.dropFirst("space:".count)))
            } else if spec.hasPrefix("bot:") {
                // A workspace (DemoDataset+BotFixtures.swift: bot-atlas,
                // bot-scout). With `-sheet board:<page>` its board opens on
                // that page (`BotPage(launchSpec:botId:)`).
                let botId = String(spec.dropFirst("bot:".count))
                launchRoute = .bot(botId)
                // `-upto <entry id>[#<part index>]` ends its chat at that
                // entry (or part of it), so an earlier card (a plan that
                // ended, a decided memory write) shows at the bottom.
                if let ix = args.firstIndex(of: "-upto"), ix + 1 < args.count, let demo,
                    let bot = demo.bot(id: botId)
                {
                    let spec = args[ix + 1].split(separator: "#").map(String.init)
                    let store = demo.sessionStore(for: bot.chatId)
                    var entries = store.fedEntries
                    if let end = entries.firstIndex(where: { $0.id == spec[0] }) {
                        entries = Array(entries[...end])
                        if spec.count > 1, let last = Int(spec[1]), last < entries[end].parts.count {
                            entries[end].parts = Array(entries[end].parts[...last])
                        }
                        store.setEntries(entries)
                    }
                }
            }
        }
        if let ix = args.firstIndex(of: "-sheet"), ix + 1 < args.count {
            launchSheet = args[ix + 1]
        }
        launchAutosend = args.contains("-autosend")
        launchFocusComposer = args.contains("-focuscomposer")
        // Rig: open with an EMPTY transcript that lands in bulk 2.5s
        // later — the live checkpoint-backfill shape (loader → reveal).
        if args.contains("-hydrate-late"), case .chat(let lateId)? = launchRoute, let demo {
            let store = demo.sessionStore(for: lateId)
            let full = store.fedEntries
            store.setEntries([])
            Task { @MainActor in
                try? await Task.sleep(nanoseconds: 2_500_000_000)
                store.setEntries(full)
            }
        }
        // Animation rig: "-archive-after chatId:secs" / "-unarchive-after
        // chatId:secs" fire the same animated mutation the swipe actions
        // use, so the list hand-off can be recorded headless.
        func scheduledToggle(_ flag: String, archived: Bool) {
            guard let ix = args.firstIndex(of: flag), ix + 1 < args.count else { return }
            let parts = args[ix + 1].split(separator: ":")
            guard parts.count == 2, let secs = Double(parts[1]) else { return }
            let chatId = String(parts[0])
            Task { @MainActor in
                try? await Task.sleep(nanoseconds: UInt64(secs * 1_000_000_000))
                withAnimation(Motion.resort) {
                    if archived { self.archive(chatId: chatId) } else { self.unarchive(chatId: chatId) }
                }
            }
        }
        scheduledToggle("-archive-after", archived: true)
        scheduledToggle("-unarchive-after", archived: false)
        // Screenshot rig: `-demo-viewport WxH` overrides the demo root bounds
        // for verifying tablet/foldable width tiers headlessly.
        if let ix = args.firstIndex(of: "-demo-viewport"), ix + 1 < args.count {
            let parts = args[ix + 1].split(separator: "x")
            if parts.count == 2,
                let width = Double(parts[0]), let height = Double(parts[1]),
                width > 0, height > 0
            {
                launchViewport = CGSize(width: width, height: height)
            }
        }
        if let ix = args.firstIndex(of: "-demo-panel-script"), ix + 1 < args.count {
            launchPanelScript = args[ix + 1]
        }
        // Screenshot rig: `-demo-orientation landscape|portrait` requests a
        // scene geometry update once the window scene is active.
        if let ix = args.firstIndex(of: "-demo-orientation"), ix + 1 < args.count {
            let mask: UIInterfaceOrientationMask? =
                switch args[ix + 1] {
                case "landscape", "landscapeLeft": .landscapeLeft
                case "landscapeRight": .landscapeRight
                case "portrait": .portrait
                default: nil
                }
            if let mask {
                Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(400))
                    for scene in UIApplication.shared.connectedScenes {
                        if let windowScene = scene as? UIWindowScene {
                            windowScene.requestGeometryUpdate(.iOS(interfaceOrientations: mask)) { _ in }
                        }
                    }
                }
            }
        }
    }
}

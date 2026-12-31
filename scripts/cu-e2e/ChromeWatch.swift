// Passive witness for the opt-in headless test. Never queries the identity,
// window list, AX tree or contents of the user's foreground application.
import AppKit

@MainActor
final class Witness: NSObject {
    var changed = false
    @objc func activated() { changed = true }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    let initial = app.activationPolicy()
    if initial != .prohibited { _ = app.setActivationPolicy(.prohibited) }
    guard app.activationPolicy() == .prohibited else { exit(2) }
    let parent = getppid()
    let observer = Witness()
    NSWorkspace.shared.notificationCenter.addObserver(observer, selector: #selector(Witness.activated),
        name: NSWorkspace.didActivateApplicationNotification, object: nil)
    let cursor = NSEvent.mouseLocation
    var samples = 0, gap = 0.0, previous = ProcessInfo.processInfo.systemUptime
    let deadline = previous + 300
    FileHandle.standardOutput.write(Data([1]))
    while !FileManager.default.fileExists(atPath: "finished") {
        guard getppid() == parent, previous < deadline else { exit(2) }
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.008))
        if NSEvent.mouseLocation != cursor { observer.changed = true }
        let now = ProcessInfo.processInfo.systemUptime
        gap = max(gap, now - previous)
        previous = now
        samples += 1
    }
    print("chromeWitness initiallyProhibited=\(initial == .prohibited) samples=\(samples) maxGapMs=\(Int(gap*1000)) activationOrDrift=\(observer.changed)")
    if samples == 0 || observer.changed { exit(1) }
}

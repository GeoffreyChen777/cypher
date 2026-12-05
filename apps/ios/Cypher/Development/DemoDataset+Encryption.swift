// End-to-end encryption in demo mode (`-demo-e2e`): an encrypted chat, a
// locked one, and the Account › Encryption state, so the lock mark, the
// notices and the settings can be seen without an Edge.

import Foundation

extension DemoDataset {
    /// An `e2e` field of a switched chat; its key opens nothing (demo chats
    /// sync no room).
    static let demoE2E = E2ERowE2e(
        v: 1, state: E2ERowE2e.on,
        keys: [E2ERowKey(id: "8c1f0a77d2e94b30", ak: 1, wrap: String(repeating: "A", count: 80))],
        since: UInt64(max(0, nowMs())))

    /// `-demo-e2e`: chat-picker reads as encrypted, chat-tabs as encrypted
    /// with no key on this iPhone.
    static var e2eDemo: Bool { ProcessInfo.processInfo.arguments.contains("-demo-e2e") }

    static let e2eLockedChat = "chat-tabs"

    /// `-demo-e2e-default` (with `-demo-e2e`): the account's default is
    /// encrypted, so the marks turn (the plaintext chats carry the open
    /// lock, the encrypted ones nothing).
    static var e2eDemoDefaultEncrypted: Bool { ProcessInfo.processInfo.arguments.contains("-demo-e2e-default") }

    func markEncryptedForDemo() {
        guard Self.e2eDemo else { return }
        for ix in chats.indices where ["chat-picker", Self.e2eLockedChat].contains(chats[ix].id) {
            chats[ix].e2e = Self.demoE2E
        }
    }

    /// What a demo chat created without the owner's choice is: the
    /// default, when the demo shows encryption at all.
    static var e2eDemoNewChatsEncrypted: Bool { e2eDemo && e2eStatus.newChatsEncrypted }

    static var e2eStatus: E2EStatus {
        let now = UInt64(max(0, nowMs()))
        var status = E2EStatus()
        status.phase = .on
        status.switchValue = "auto"
        status.member = true
        status.keyVersion = 1
        status.publishedVersion = 1
        status.recoverySet = true
        status.synced = true
        if e2eDemoDefaultEncrypted {
            status.policy = E2EPolicyRecord(
                v: 1, rev: 1, newChats: "encrypted", since: now - 86_400_000, by: "dev-mac", at: now - 86_400_000,
                sig: "")
        }
        status.readiness = E2EReadiness(
            ready: false, missing: [],
            blockers: [.init(device: "ios-7d21aa90", reason: "olderCypher", seenAt: now - 3 * 86_400_000)])
        status.devices = [
            E2EDeviceStatus(
                deviceId: "dev-mac", name: "MacBook Pro", state: .canRead, seenAt: now, blocksDefault: false,
                isSelf: false),
            E2EDeviceStatus(
                deviceId: "ios-demo", name: "iPhone", state: .canRead, seenAt: now, blocksDefault: false, isSelf: true),
            E2EDeviceStatus(
                deviceId: "dev-vps", name: "hetzner-01", state: .receiveOnly, seenAt: now - 600_000,
                blocksDefault: false, isSelf: false),
            E2EDeviceStatus(
                deviceId: "ios-7d21aa90", name: "iPad", state: .olderCypher, seenAt: now - 3 * 86_400_000,
                blocksDefault: true, isSelf: false),
        ]
        return status
    }
}

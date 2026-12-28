import XCTest
@testable import Cypher

@MainActor
final class ConnectHostEmptyStateTests: XCTestCase {
    private func makeDevice(id: String, name: String, platform: String) -> DeviceRow {
        DeviceRow(id: id, name: name, platform: platform, lastSeenAt: nil, createdAt: nil)
    }

    func testNoDevicesResolvesToNoHostDevices() {
        XCTAssertEqual(SessionsEmptyStateKind.resolve(devices: []), .noHostDevices)
    }

    func testIOSOnlyDevicesStillResolveToNoHostDevices() {
        let devices = [
            makeDevice(id: "d1", name: "iPhone", platform: "ios"),
            makeDevice(id: "d2", name: "iPad", platform: "iOS"),
        ]
        XCTAssertEqual(SessionsEmptyStateKind.resolve(devices: devices), .noHostDevices)
    }

    func testSingleHostDeviceNamesConnectedHost() {
        let devices = [
            makeDevice(id: "phone", name: "iPhone", platform: "ios"),
            makeDevice(id: "mac", name: "Mac mini", platform: "macos"),
        ]
        let kind = SessionsEmptyStateKind.resolve(devices: devices)
        XCTAssertEqual(kind, .hostReady(singleHostName: "Mac mini", hostCount: 1))
        XCTAssertTrue(kind.hostReadySubtitle.contains("Mac mini connected"))
    }

    func testMultipleHostDevicesCountOnlyNonIOSHosts() {
        let devices = [
            makeDevice(id: "phone", name: "iPhone", platform: "ios"),
            makeDevice(id: "mac", name: "MacBook Pro", platform: "macos"),
            makeDevice(id: "linux", name: "gpu-box", platform: "linux"),
        ]
        let kind = SessionsEmptyStateKind.resolve(devices: devices)
        XCTAssertEqual(kind, .hostReady(singleHostName: nil, hostCount: 2))
        XCTAssertTrue(kind.hostReadySubtitle.contains("2 computers connected"))
    }

    func testBlankHostNameFallsBackToCountCopy() {
        let devices = [makeDevice(id: "linux", name: "   ", platform: "linux")]
        let kind = SessionsEmptyStateKind.resolve(devices: devices)
        XCTAssertEqual(kind, .hostReady(singleHostName: nil, hostCount: 1))
        XCTAssertTrue(kind.hostReadySubtitle.contains("1 computer connected"))
    }

    func testLinuxInstallCommandMatchesSpecification() {
        XCTAssertEqual(
            SessionsEmptyStateKind.linuxInstallCommand,
            "curl -fsSL https://letscypher.app/install.sh | sh && cypher setup"
        )
    }
}

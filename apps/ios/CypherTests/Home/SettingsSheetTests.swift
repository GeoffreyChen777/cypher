import XCTest

@testable import Cypher

final class SettingsSheetTests: XCTestCase {
    func testGroupsMirrorDesktopThreeGroupHierarchyAndNames() {
        XCTAssertEqual(SettingsMenuGroup.allCases.map(\.title), ["Host", "App", "Account & Data"])
        XCTAssertEqual(SettingsMenuGroup.host.items, [.providers, .permissions])
        XCTAssertEqual(SettingsMenuGroup.app.items, [.appearance, .notifications])
        XCTAssertEqual(SettingsMenuGroup.accountData.items, [.devices, .encryption, .memory])
        XCTAssertEqual(SettingsMenuItem.devices.title, "Devices")
        let listed = SettingsMenuGroup.allCases.flatMap(\.items)
        XCTAssertEqual(listed.count, SettingsMenuItem.allCases.count)
        XCTAssertEqual(Set(listed), Set(SettingsMenuItem.allCases))
    }

    func testAvailabilityRulesGateHostAndAccountItemsCleanly() {
        let offline = SettingsMenuState(
            profile: AccountProfile(email: "ada@example.com", name: "Ada", avatarURL: nil),
            isDemo: false,
            hasDevices: false,
            hasTrust: false,
            hasEncryption: false
        )
        XCTAssertEqual(offline.accountTitle, "Ada")
        XCTAssertEqual(offline.accountSubtitle, "ada@example.com")
        XCTAssertFalse(offline.isEnabled(.providers))
        XCTAssertFalse(offline.isEnabled(.permissions))
        XCTAssertTrue(offline.isEnabled(.appearance))
        XCTAssertTrue(offline.isEnabled(.notifications))
        XCTAssertFalse(offline.isEnabled(.devices))
        XCTAssertFalse(offline.isEnabled(.encryption))
        XCTAssertTrue(offline.isEnabled(.memory))

        let connected = SettingsMenuState(
            profile: AccountProfile(email: "ada@example.com", name: nil, avatarURL: nil),
            isDemo: false,
            hasDevices: true,
            hasTrust: true,
            hasEncryption: true
        )
        XCTAssertEqual(connected.accountTitle, "ada@example.com")
        XCTAssertEqual(connected.accountSubtitle, "Synced account")
        for item in SettingsMenuItem.allCases {
            XCTAssertTrue(connected.isEnabled(item), "\(item.rawValue) should be enabled")
        }

        let demo = SettingsMenuState(
            profile: nil,
            isDemo: true,
            hasDevices: false,
            hasTrust: false,
            hasEncryption: false
        )
        XCTAssertEqual(demo.accountTitle, "Demo mode")
        XCTAssertTrue(demo.isEnabled(.encryption))
        XCTAssertFalse(demo.isEnabled(.devices))
        XCTAssertFalse(demo.isEnabled(.providers))
    }
}

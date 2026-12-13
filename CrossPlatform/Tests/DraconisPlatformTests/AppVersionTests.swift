import Testing
@testable import DraconisPlatform

struct AppVersionTests {
    @Test func versionsCompareLikeSemVer() {
        #expect(AppVersion.isNewer("0.15.0", than: "0.15.0-dev.2"))
        #expect(AppVersion.isNewer("0.15.0-dev.2", than: "0.14.3"))
        #expect(AppVersion.isNewer("0.15.0-dev.10", than: "0.15.0-dev.2"))
        #expect(AppVersion.isNewer("v0.15.1", than: "0.15.0"))
        #expect(!AppVersion.isNewer("0.15.0-dev.2", than: "0.15.0-dev.2"))
        #expect(!AppVersion.isNewer("0.14.3", than: "0.15.0-dev.2"))
        #expect(!AppVersion.isNewer("0.15.0-beta.1", than: "0.15.0"))
    }
}

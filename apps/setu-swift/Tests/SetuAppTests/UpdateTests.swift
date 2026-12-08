import Foundation
import Testing
@testable import SetuApp

/// Replies captured by `crates/setu/e2e/app-update-e2e.sh` (FIXTURES=...) from a sandbox daemon.
private func fixture(_ name: String) throws -> Data {
    let url = try #require(Bundle.module.url(forResource: name, withExtension: "json", subdirectory: "Fixtures"))
    return try Data(contentsOf: url)
}

private let installed = "/Users/me/Applications/Setu.app"

@Test func appStatusDecodesWhatIsReady() throws {
    let s: AppUpdateStatus = try decodeReply(fixture("app-status"))
    #expect(s.ready == "0.2.0" && s.installed == "0.1.0" && s.bundled == "0.2.0")
    #expect(s.autoRestart)
    #expect(s.failed == nil)
    let cur: AppUpdateStatus = try decodeReply(fixture("app-status-current"))
    #expect(cur.ready == nil && cur.installed == "0.2.0")
}

@Test func versionsCompareNumerically() {
    #expect(versionIsNewer("0.1.10", than: "0.1.9"))
    #expect(versionIsNewer("1.0", than: "0.9.9"))
    #expect(!versionIsNewer("0.1.3", than: "0.1.3"))
    #expect(!versionIsNewer("0.1.2", than: "0.1.3"))
    #expect(versionIsNewer("0.2.0", than: nil))
    #expect(!versionIsNewer("junk", than: "0.1.0"))
}

@Test func anUpdateIsOfferedOnlyToTheInstalledAppWhenSomethingNewerWaits() throws {
    let s: AppUpdateStatus = try decodeReply(fixture("app-status"))
    #expect(updateOffer(s, ownVersion: "0.1.0", ownPath: installed, installedPath: installed) == "0.2.0")
    #expect(updateOffer(s, ownVersion: "0.1.0", ownPath: installed + "/", installedPath: installed) == "0.2.0", "same bundle, other spelling")
    #expect(updateOffer(s, ownVersion: "0.1.0", ownPath: "/tmp/build/Setu.app", installedPath: installed) == nil, "a dev build never restarts the installed app")
    #expect(updateOffer(s, ownVersion: "0.2.0", ownPath: installed, installedPath: installed) == nil, "already running it")
    let cur: AppUpdateStatus = try decodeReply(fixture("app-status-current"))
    #expect(updateOffer(cur, ownVersion: "0.1.0", ownPath: installed, installedPath: installed) == nil)
}

@Test func theAppRestartsOnItsOwnOnlyWhenNothingIsOpenAndItWasNotTriedYet() throws {
    var s: AppUpdateStatus = try decodeReply(fixture("app-status"))
    #expect(restartsOnItsOwn(offer: "0.2.0", status: s, anythingOpen: false, asked: []))
    #expect(!restartsOnItsOwn(offer: "0.2.0", status: s, anythingOpen: true, asked: []), "a window or the menu is open: the user chooses")
    #expect(!restartsOnItsOwn(offer: "0.2.0", status: s, anythingOpen: false, asked: ["0.2.0"]), "once per version")
    #expect(!restartsOnItsOwn(offer: nil, status: s, anythingOpen: false, asked: []))
    s.failed = UpdateFailure(version: "0.2.0", why: "x")
    #expect(!restartsOnItsOwn(offer: "0.2.0", status: s, anythingOpen: false, asked: []), "it failed for this version")
    s.failed = nil
    s.autoRestart = false
    #expect(!restartsOnItsOwn(offer: "0.2.0", status: s, anythingOpen: false, asked: []), "the setting is off")
}

@Test func checkForUpdatesSaysWhatHappened() {
    #expect(updateCheckSummary(UpdateCheck(running: "0.1.21", installed: "0.1.22")) == "Setu 0.1.22 is installed. Setu restarts its background service within a minute, then offers Restart to Update.")
    #expect(updateCheckSummary(UpdateCheck(running: "0.1.21", installed: "0.1.21")) == "Setu is up to date (0.1.21).")
    #expect(updateCheckSummary(UpdateCheck(running: "0.1.21", installed: nil)) == "Setu is up to date (0.1.21).")
}

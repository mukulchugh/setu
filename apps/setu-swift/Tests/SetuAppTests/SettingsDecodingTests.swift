import Foundation
import Testing
@testable import SetuApp

/// Replies captured by `crates/setu/e2e/settings-e2e.sh` (FIXTURES=...) from a sandbox daemon.
private func fixture(_ name: String) throws -> Data {
    let url = try #require(Bundle.module.url(forResource: name, withExtension: "json", subdirectory: "Fixtures"))
    return try Data(contentsOf: url)
}

@Test func settingsGetDecodesEveryKind() throws {
    let r: SettingsReply = try decodeReply(fixture("settings-get"))
    #expect(r.fileError == nil)
    #expect(r.path.hasSuffix("/config/config.toml"))
    #expect(r.sections == ["General", "Runs", "Worktrees", "Cleanup", "Agents"])

    let ttl = try #require(r.settings.first { $0.key == "claims.ttl" })
    #expect(ttl.kind == "duration")
    #expect(ttl.value == .text("1m"))
    #expect(ttl.defaultText == "2h")
    #expect(ttl.range == "5m to 7d")
    #expect(ttl.problem?.contains("using the default 2h") == true)
    #expect(ttl.effective == .text("2h"), "a value that fell back shows the default as what applies")

    let port = try #require(r.settings.first { $0.key == "proxy_port" })
    #expect(port.kind == "auto_port")
    #expect(port.value == .number(17797))
    #expect(port.defaultValue == nil)
    #expect(port.defaultText == "automatic")
    #expect(port.restart)

    let auto = try #require(r.settings.first { $0.key == "update.auto" })
    #expect(auto.kind == "bool")
    #expect(auto.value == nil)
    #expect(auto.effective?.flag == true)
    #expect(auto.range.isEmpty)

    let slots = try #require(r.settings.first { $0.key == "heavy.slots" })
    #expect(slots.defaultValue == .number(2))
    #expect(r.restart.isEmpty)
}

@Test func settingsSetListsKeysThatNeedARestart() throws {
    let r: SettingsReply = try decodeReply(fixture("settings-set-restart"))
    #expect(r.restart == ["proxy_port"])
    #expect(r.settings.first { $0.key == "runs.log_lines_max" }?.value == .number(800))
}

@Test func settingsSetErrorIsTheDaemonsMessage() throws {
    do {
        let _: SettingsReply = try decodeReply(fixture("settings-set-error"))
        Issue.record("expected an error")
    } catch {
        #expect(settingsError(error) == "Stop grace: must be between 1s and 2m")
    }
}

@Test func anOlderDaemonGetsAPlainMessage() {
    let old = DaemonError.failed("unknown cmd settings.get")
    #expect(settingsError(old).contains("Update Setu"))
}

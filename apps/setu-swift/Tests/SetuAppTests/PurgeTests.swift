import Foundation
import Testing
@testable import SetuApp

/// Reply captured by `crates/setu/e2e/purge-e2e.sh` (FIXTURES=...) from a sandbox daemon.
private func fixture(_ name: String) throws -> Data {
    let url = try #require(Bundle.module.url(forResource: name, withExtension: "json", subdirectory: "Fixtures"))
    return try Data(contentsOf: url)
}

@Test func purgeReplyCountsFreedAndKept() throws {
    let r: CleanReport = try decodeReply(fixture("disk-purge"))
    #expect(r.freedBytes > 0)
    #expect(r.removed == 2)
    #expect(r.failed == 0)
    #expect(r.kept == 2, "files in a worktree a process is working in")
}

@Test func purgeSummaryNamesWhatWasFreedAndKept() {
    var r = CleanReport(freedBytes: 3 * 1_073_741_824, removed: 5, failed: 0, kept: 2)
    #expect(purgeSummary(r) == "Freed 3.0 GB from 5 folders. 2 kept because something is using them.")
    r = CleanReport(freedBytes: 0, removed: 0, failed: 0, kept: 0)
    #expect(purgeSummary(r) == "Nothing to free: no idle worktree has build output or caches.")
    r = CleanReport(freedBytes: 1_048_576, removed: 1, failed: 1, kept: 0)
    #expect(purgeSummary(r) == "Freed 1.0 MB from 1 folder. 1 could not be removed.")
}

/// Folders git does not ignore are kept for a different reason than ones in use: they may be
/// files someone made, and saying "in use" sends the user looking for a process.
@Test func purgeSummaryTellsUnignoredFoldersApartFromBusyOnes() {
    var r = CleanReport(freedBytes: 0, removed: 0, failed: 0, kept: 755, keptUnignored: 749)
    #expect(purgeSummary(r) == "Nothing freed. 6 kept because something is using them. 749 kept because git does not ignore them, so they may be files someone made.")
    r = CleanReport(freedBytes: 0, removed: 0, failed: 0, kept: 3, keptUnignored: 3)
    #expect(purgeSummary(r) == "Nothing freed. 3 kept because git does not ignore them, so they may be files someone made.")
    r = CleanReport(freedBytes: 2_097_152, removed: 4, failed: 0, kept: 1, keptUnignored: 1)
    #expect(purgeSummary(r) == "Freed 2.0 MB from 4 folders. 1 kept because git does not ignore it, so it may be files someone made.")
}

@Test func cleanReplyCountsUnignoredFolders() throws {
    let line = #"{"ok":true,"data":{"freed_bytes":0,"items":[],"blocked":[{"path":"/w/a/dist","reason":"git does not ignore this path"},{"path":"/w/b/.nx","reason":"2 process(es) are working in this worktree (pid 9)"}]}}"#
    let r: CleanReport = try decodeReply(Data(line.utf8))
    #expect(r.kept == 2 && r.keptUnignored == 1)
}

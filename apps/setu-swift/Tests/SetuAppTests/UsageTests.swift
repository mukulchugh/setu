import Foundation
import Testing
@testable import SetuApp

/// Replies captured by `crates/setu/e2e/usage-e2e.sh` (FIXTURES=...) from a sandbox daemon.
private func fixture(_ name: String) throws -> Data {
    let url = try #require(Bundle.module.url(forResource: name, withExtension: "json", subdirectory: "Fixtures"))
    return try Data(contentsOf: url)
}

@Test func liveUsageDecodesPerWorktreeRows() throws {
    let r: UsageLive = try decodeReply(fixture("usage-live"))
    #expect(r.sampled)
    #expect(r.intervalMs > 0)
    let a = try #require(r.runs.first { $0.run == "st/feat-a" })
    #expect(a.cpuPercent > 150, "two burners")
    #expect(a.processes >= 4)
    #expect(a.memory > 0)
    #expect(r.runs.allSatisfy { !$0.run.isEmpty }, "processes in no worktree are reported apart")
    #expect(r.other != nil && r.total != nil)
    #expect(r.total!.processes >= r.runs.map(\.processes).reduce(0, +))
}

@Test func usageSummaryDecodesStoredTotals() throws {
    let r: UsageSummary = try decodeReply(fixture("usage-summary"))
    #expect(r.bucketSecs == 300)
    let a = try #require(r.runs.first { $0.run == "st/feat-a" })
    #expect(a.cpuSeconds > 5, "the burners' CPU time")
    #expect(a.diskWritten > 0, "the writer's bytes")
    #expect(a.memoryPeak > 0)
    let b = try #require(r.runs.first { $0.run == "st/feat-b" })
    #expect(b.cpuSeconds > 1, "120 short children, booked through their parent")
    #expect(r.runs.contains { $0.run.isEmpty }, "processes in no worktree")
}

@Test func usageFiguresReadPlainly() {
    #expect(cpuText(182.8) == "183%")
    #expect(cpuText(0.04) == "0%")
    #expect(cpuSecondsText(42) == "42 s")
    #expect(cpuSecondsText(150) == "2.5 min")
    #expect(cpuSecondsText(5400) == "1.5 h")
    #expect(runLabel("") == "No worktree")
    #expect(runLabel("app/feat-a") == "app/feat-a")
}

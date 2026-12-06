import Foundation
import Observation

/// The layer an env request targets. Hashable so a reply can be matched to the scope that asked.
struct EnvLayer: Hashable, Sendable {
    var scope: String
    var target: String?

    /// Wire fields for the daemon.
    var wire: [String: Any] {
        var m: [String: Any] = ["scope": scope]
        if let target { m["target"] = target }
        return m
    }
}

/// Loads rows for one scope at a time. A reply is applied only if it is still the newest
/// request, so a slow reply for a scope the user already left can never replace the rows of
/// the scope now on screen. `rowsScope` always names the scope `rows` came from; row actions
/// (edit, remove, reveal) must use it, not whatever scope is selected now.
@MainActor @Observable
final class EnvLoader {
    private(set) var rows: [EnvRow] = []
    private(set) var rowsScope: EnvLayer?
    private(set) var error: String?
    private(set) var loading = false
    @ObservationIgnored private var generation = 0

    /// `scope` nil means there is nothing to load (the rows are dropped).
    func load(_ scope: EnvLayer?, fetch: () async throws -> [EnvRow]) async {
        generation += 1
        let mine = generation
        if scope != rowsScope {
            rows = []
            rowsScope = scope
            error = nil
        }
        guard scope != nil else { loading = false; return }
        loading = true
        defer { if mine == generation { loading = false } }
        do {
            let fetched = try await fetch()
            guard mine == generation, !Task.isCancelled else { return }
            rows = fetched
            error = nil
        } catch is CancellationError {
        } catch {
            guard mine == generation, !Task.isCancelled else { return }
            rows = []
            self.error = (error as? LocalizedError)?.errorDescription ?? "Could not load."
        }
    }
}

extension ImportReport {
    /// Variables the file shares with the layer. A preview that does not overwrite reports them
    /// as `skipped`; one that does reports them as `overwritten`.
    var existing: [String] { skipped + overwritten }
    /// `imported` includes `overwritten`, so new variables are the rest.
    var newCount: Int { max(0, imported.count - overwritten.count) }
    var canOverwrite: Bool { !existing.isEmpty }

    var summary: String {
        var s = "\(newCount) new, \(existing.count) already set, \(secrets.count) secret."
        let fresh = imported.filter { !overwritten.contains($0) }
        if !fresh.isEmpty { s += "\nNew: " + fresh.prefix(30).joined(separator: ", ") }
        if !existing.isEmpty { s += "\nAlready set: " + existing.prefix(30).joined(separator: ", ") }
        if !problems.isEmpty { s += "\nProblems: " + problems.prefix(5).joined(separator: "; ") }
        return s
    }
}

/// Where the Environment page opens. "All projects" when it has variables; otherwise the first
/// project, then the first worktree, that does, so the page does not open on an empty layer
/// while variables exist elsewhere. nil: nowhere has any, keep the default.
func startingLayer(_ s: EnvSummary, projects: [String], runs: [String]) -> EnvLayer? {
    if s.global > 0 { return EnvLayer(scope: "global") }
    if let p = projects.sorted().first(where: { (s.projects[$0] ?? 0) > 0 }) { return EnvLayer(scope: "project", target: p) }
    if let r = runs.sorted().first(where: { (s.worktrees[$0] ?? 0) > 0 }) { return EnvLayer(scope: "worktree", target: r) }
    return nil
}

/// For an empty layer: the other layers that do hold variables, most specific last, at most
/// `limit` named. nil when there are none.
func otherLayersWithVariables(_ s: EnvSummary, except current: EnvLayer?, limit: Int = 4) -> String? {
    var parts: [String] = []
    if s.global > 0, current?.scope != "global" { parts.append("All projects (\(s.global))") }
    for (p, n) in s.projects.sorted(by: { $0.key < $1.key }) where n > 0 && current != EnvLayer(scope: "project", target: p) {
        parts.append("\(p) (\(n))")
    }
    for (r, n) in s.worktrees.sorted(by: { $0.key < $1.key }) where n > 0 && current != EnvLayer(scope: "worktree", target: r) {
        parts.append("\(r) (\(n))")
    }
    guard !parts.isEmpty else { return nil }
    let shown = parts.prefix(limit).joined(separator: ", ")
    return "Variables are set in " + shown + (parts.count > limit ? " and \(parts.count - limit) more" : "") + "."
}

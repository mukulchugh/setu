import Foundation

extension KeyedDecodingContainer {
    func val<T: Decodable>(_ key: Key, _ fallback: T) -> T {
        (try? decodeIfPresent(T.self, forKey: key)) ?? fallback
    }
}

struct Proc: Decodable, Sendable, Hashable {
    var name: String
    var pid: Int
}

/// One entry of `ls`.
struct Run: Decodable, Sendable, Hashable, Identifiable {
    var run: String
    var url: String?
    var status: String
    var pinned: Bool
    var ramBytes: UInt64
    var worktree: String
    var note: String?
    var staleEnv: Bool
    /// A writer (usually an agent) that claimed this worktree, or nil.
    var claim: Claim?
    /// Set while auto-removal has the worktree on its list and it is not pinned.
    var removal: Removal?
    /// Extra hostnames that reach this run: from the project config or added with `setu alias`.
    var aliases: [AliasHost]

    var id: String { run }
    var isUp: Bool { status == "running" || status == "starting" }
    /// A project with no `[procs]` has nothing to start and no URL (`status == "no-server"`).
    var canStart: Bool { !isUp && status != "no-server" }
    var project: String { run.split(separator: "/", maxSplits: 1).first.map(String.init) ?? run }
    var name: String { run.split(separator: "/", maxSplits: 1).last.map(String.init) ?? run }

    /// The run's URL with an alias host swapped in (same scheme and port).
    func aliasURL(_ host: String) -> String? {
        guard let url, var parts = URLComponents(string: url) else { return nil }
        parts.host = host
        return parts.string
    }

    enum CodingKeys: String, CodingKey {
        case run, url, status, pinned, ramBytes = "ram_bytes", worktree, note, staleEnv = "stale_env", claim, removal
        case aliases, aliasSources = "alias_sources"
    }

    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        run = c.val(.run, "")
        url = try? c.decodeIfPresent(String.self, forKey: .url)
        status = c.val(.status, "stopped")
        pinned = c.val(.pinned, false)
        ramBytes = c.val(.ramBytes, 0)
        worktree = c.val(.worktree, "")
        note = try? c.decodeIfPresent(String.self, forKey: .note)
        staleEnv = c.val(.staleEnv, false)
        claim = try? c.decodeIfPresent(Claim.self, forKey: .claim)
        removal = try? c.decodeIfPresent(Removal.self, forKey: .removal)
        // `alias_sources` carries the source; older daemons only send the plain `aliases` hostnames.
        if let withSource = try? c.decodeIfPresent([AliasHost].self, forKey: .aliasSources) {
            aliases = withSource
        } else {
            aliases = c.val(.aliases, [String]()).map { AliasHost(host: $0, source: "config") }
        }
    }
}

/// One extra hostname of a run; `source` is "config" or "custom" (`setu alias`).
struct AliasHost: Decodable, Sendable, Hashable {
    var host: String
    var source: String
    init(host: String, source: String) {
        self.host = host
        self.source = source
    }
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        host = c.val(.host, "")
        source = c.val(.source, "config")
    }
    enum CodingKeys: String, CodingKey { case host, source }
}

/// `claim` of an `ls` entry, and one row of `claims`.
struct Claim: Decodable, Sendable, Hashable {
    /// Only in the `claims` list; empty inside an `ls` entry.
    var run: String
    var holder: String
    var stale: Bool
    var pid: Int?
    var since: UInt64?
    var heartbeat: UInt64?
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        run = c.val(.run, "")
        holder = c.val(.holder, "")
        stale = c.val(.stale, false)
        pid = try? c.decodeIfPresent(Int.self, forKey: .pid)
        since = try? c.decodeIfPresent(UInt64.self, forKey: .since)
        heartbeat = try? c.decodeIfPresent(UInt64.self, forKey: .heartbeat)
    }
    enum CodingKeys: String, CodingKey { case run, holder, stale, pid, since, heartbeat }

    var tooltip: String { stale ? "Stale claim by \(holder)" : "Claimed by \(holder)" }
}

/// `removal` of an `ls` entry: when auto-removal listed the worktree, when it goes, and why.
struct Removal: Decodable, Sendable, Hashable {
    var candidateSince: UInt64
    var removesAfter: UInt64
    var reason: String
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        candidateSince = c.val(.candidateSince, 0)
        removesAfter = c.val(.removesAfter, 0)
        reason = c.val(.reason, "")
    }
    enum CodingKeys: String, CodingKey { case candidateSince = "candidate_since", removesAfter = "removes_after", reason }

    func countdown(now: Date = Date()) -> String { removesIn(removesAfter, now: now) }
}

/// "removes in 5h" style words for a unix time in the future.
func removesIn(_ at: UInt64, now: Date = Date()) -> String {
    let left = Int64(at) - Int64(now.timeIntervalSince1970)
    switch left {
    case ..<1: return "removing soon"
    case ..<60: return "removes in <1m"
    case ..<3600: return "removes in \(left / 60)m"
    case ..<86400: return "removes in \(left / 3600)h"
    default: return "removes in \(left / 86400)d"
    }
}

/// One entry of `projects`.
struct ProjectInfo: Decodable, Sendable, Hashable, Identifiable {
    var project: String
    /// The project's own `[worktree] base`, or nil when Setu picks one.
    var base: String?
    var id: String { project }
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        project = c.val(.project, "")
        base = try? c.decodeIfPresent(String.self, forKey: .base)
    }
    enum CodingKeys: String, CodingKey { case project, base }
}

/// One entry of `worktree.removed`: a removed worktree that can be restored.
struct RemovedRun: Decodable, Sendable, Hashable, Identifiable {
    var run: String
    var project: String
    var branch: String?
    var removedAt: UInt64
    var archive: String?
    /// Nil once the archive was pruned: only the branch comes back.
    var archiveSize: UInt64?
    var id: String { run }
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        run = c.val(.run, "")
        project = c.val(.project, "")
        branch = try? c.decodeIfPresent(String.self, forKey: .branch)
        removedAt = c.val(.removedAt, 0)
        archive = try? c.decodeIfPresent(String.self, forKey: .archive)
        archiveSize = try? c.decodeIfPresent(UInt64.self, forKey: .archiveSize)
    }
    enum CodingKeys: String, CodingKey { case run, project, branch, removedAt = "removed_at", archive, archiveSize = "archive_size" }
}

/// `release` reply.
struct ReleaseReply: Decodable, Sendable {
    var released: Bool
    var holder: String?
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        released = c.val(.released, false)
        holder = try? c.decodeIfPresent(String.self, forKey: .holder)
    }
    enum CodingKeys: String, CodingKey { case released, holder }
}

/// `worktree.rm` reply.
struct RemoveReply: Decodable, Sendable {
    var removed: Bool
    var already: Bool
    var archivedFiles: Int
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        removed = c.val(.removed, false)
        already = c.val(.already, false)
        archivedFiles = c.val(.archivedFiles, 0)
    }
    enum CodingKeys: String, CodingKey { case removed, already, archivedFiles = "archived_files" }
}

/// Why the new-worktree form can't submit yet, or nil. The daemon still has the last word.
func branchProblem(_ branch: String) -> String? {
    if branch.isEmpty { return "Enter a branch name." }
    if branch.contains(where: \.isWhitespace) { return "A branch name can't have spaces." }
    return nil
}

/// The daemon refuses a removal with `refusing to remove: [code] message; [code] message`.
/// Returns one plain sentence per reason; nil when the message is some other error.
func removalRefusals(_ message: String) -> [String]? {
    let prefix = "refusing to remove: "
    guard message.hasPrefix(prefix) else { return nil }
    let body = String(message.dropFirst(prefix.count))
    let codes = ["main", "dirty", "unpushed", "fetch", "processes", "claim", "running"]
    // Split at each "[code] " marker; reason text may itself contain "; ".
    var marks: [(code: String, start: String.Index, textStart: String.Index)] = []
    for code in codes {
        var from = body.startIndex
        while let r = body.range(of: "[\(code)] ", range: from..<body.endIndex) {
            marks.append((code, r.lowerBound, r.upperBound))
            from = r.upperBound
        }
    }
    marks.sort { $0.start < $1.start }
    guard !marks.isEmpty else { return [message] }
    var out: [String] = []
    for (i, m) in marks.enumerated() {
        let end = i + 1 < marks.count ? marks[i + 1].start : body.endIndex
        var text = String(body[m.textStart..<end]).trimmingCharacters(in: .whitespaces)
        if text.hasSuffix(";") { text.removeLast() }
        if m.code == "claim", let r = text.range(of: "held by ") {
            let holder = text[r.upperBound...].prefix { $0 != ";" && $0 != " " }
            out.append("Claimed by \(holder). Release the claim first.")
            continue
        }
        out.append(text.prefix(1).uppercased() + text.dropFirst() + ".")
    }
    return out
}

struct EnvVar: Decodable, Sendable, Hashable {
    var name: String
    var secret: Bool
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        name = c.val(.name, "")
        secret = c.val(.secret, false)
        // The daemon's masked preview is read only for plain variables.
        preview = secret ? nil : (try? c.decodeIfPresent(String.self, forKey: .preview))
    }
    var preview: String?
    enum CodingKeys: String, CodingKey { case name, secret, preview }
}

struct EnvList: Decodable, Sendable {
    var vars: [EnvVar]
    init(from d: Decoder) throws {
        vars = try d.container(keyedBy: CodingKeys.self).val(.vars, [])
    }
    enum CodingKeys: String, CodingKey { case vars }
}

/// `env.summary`: how many variables each layer holds. Counts only; empty layers are absent.
struct EnvSummary: Decodable, Sendable, Equatable {
    var global: Int
    var projects: [String: Int]
    var worktrees: [String: Int]
    init(global: Int = 0, projects: [String: Int] = [:], worktrees: [String: Int] = [:]) {
        self.global = global
        self.projects = projects
        self.worktrees = worktrees
    }
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        global = c.val(.global, 0)
        projects = c.val(.projects, [:])
        worktrees = c.val(.worktrees, [:])
    }
    enum CodingKeys: String, CodingKey { case global, projects, worktrees }
}

struct EffectiveVar: Decodable, Sendable, Hashable {
    var name: String
    var source: String
    var overrides: [String]
    var secret: Bool
    var preview: String?
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        name = c.val(.name, "")
        source = c.val(.source, "")
        overrides = c.val(.overrides, [])
        secret = c.val(.secret, false)
        preview = secret ? nil : (try? c.decodeIfPresent(String.self, forKey: .preview))
    }
    enum CodingKeys: String, CodingKey { case name, source, overrides, secret, preview }
}

struct EnvEffective: Decodable, Sendable {
    var vars: [EffectiveVar]
    init(from d: Decoder) throws {
        vars = try d.container(keyedBy: CodingKeys.self).val(.vars, [])
    }
    enum CodingKeys: String, CodingKey { case vars }
}

struct ImportReport: Decodable, Sendable {
    var imported: [String]
    var skipped: [String]
    var overwritten: [String]
    var secrets: [String]
    var problems: [String]
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        imported = c.val(.imported, [])
        skipped = c.val(.skipped, [])
        overwritten = c.val(.overwritten, [])
        secrets = c.val(.secrets, [])
        problems = c.val(.problems, [])
    }
    enum CodingKeys: String, CodingKey { case imported, skipped, overwritten, secrets, problems }
}

/// The one reply that carries a value. Never printed, never stored in the model.
struct Reveal: Decodable, Sendable {
    var value: String
    init(from d: Decoder) throws {
        value = try d.container(keyedBy: CodingKeys.self).val(.value, "")
    }
    enum CodingKeys: String, CodingKey { case value }
}

struct Size: Decodable, Sendable, Hashable {
    var logical: UInt64
    /// Bytes not shared with any other file (APFS clones counted once): what deleting frees.
    var real: UInt64
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        logical = c.val(.logical, 0)
        real = c.val(.real, logical)
    }
    enum CodingKeys: String, CodingKey { case logical, real = "private" }
}

struct DiskItem: Decodable, Sendable, Hashable, Identifiable {
    var run: String
    var item: String
    var path: String
    var size: Size?
    var eligible: Bool
    var reason: String
    var id: String { path }
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        run = c.val(.run, "")
        item = c.val(.item, "")
        path = c.val(.path, "")
        size = try? c.decodeIfPresent(Size.self, forKey: .size)
        eligible = c.val(.eligible, false)
        reason = c.val(.reason, "")
    }
    enum CodingKeys: String, CodingKey { case run, item, path, size, eligible, reason }
}

struct DiskWorktree: Decodable, Sendable {
    var items: [DiskItem]
    init(from d: Decoder) throws {
        items = try d.container(keyedBy: CodingKeys.self).val(.items, [])
    }
    enum CodingKeys: String, CodingKey { case items }
}

struct DiskStore: Decodable, Sendable, Hashable, Identifiable {
    var project: String
    var name: String
    var path: String
    var logical: UInt64
    var id: String { path }
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        project = c.val(.project, "")
        name = c.val(.name, "")
        path = c.val(.path, "")
        logical = c.val(.logical, 0)
    }
    enum CodingKeys: String, CodingKey { case project, name, path, logical }
}

struct DiskReport: Decodable, Sendable {
    var freeBytes: UInt64
    var worktrees: [DiskWorktree]
    var stores: [DiskStore]
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        freeBytes = c.val(.freeBytes, 0)
        worktrees = c.val(.worktrees, [])
        stores = c.val(.stores, [])
    }
    enum CodingKeys: String, CodingKey { case freeBytes = "free_bytes", worktrees, stores }

    var items: [DiskItem] { worktrees.flatMap(\.items) }
    var cleanable: [DiskItem] { items.filter(\.eligible) }
    var cleanableBytes: UInt64 { cleanable.reduce(0) { $0 + ($1.size?.real ?? 0) } }
}

struct CleanReport: Decodable, Sendable {
    /// Volume free-space change, as the daemon measured it.
    var freedBytes: Int64
    var removed: Int
    var failed: Int
    /// Folders kept because a run, a claim or a process is using them, or a safety check failed.
    var kept: Int
    /// Of `kept`, the ones git does not ignore: they may be files someone made.
    var keptUnignored: Int
    init(freedBytes: Int64, removed: Int, failed: Int, kept: Int, keptUnignored: Int = 0) {
        (self.freedBytes, self.removed, self.failed, self.kept, self.keptUnignored) = (freedBytes, removed, failed, kept, keptUnignored)
    }
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        freedBytes = c.val(.freedBytes, 0)
        let items: [CleanedItem] = c.val(.items, [])
        failed = items.filter { $0.error != nil }.count
        removed = items.count - failed
        let blocked: [CleanedItem] = c.val(.blocked, [])
        kept = blocked.count
        keptUnignored = blocked.filter { $0.reason?.hasPrefix("git does not ignore") == true }.count
    }
    enum CodingKeys: String, CodingKey { case freedBytes = "freed_bytes", items, blocked }
}

/// One line for "Free Space Now".
func purgeSummary(_ r: CleanReport) -> String {
    var kept = ""
    let busy = r.kept - r.keptUnignored
    if busy > 0 { kept += " \(busy) kept because something is using them." }
    if r.keptUnignored == 1 {
        kept += " 1 kept because git does not ignore it, so it may be files someone made."
    } else if r.keptUnignored > 1 {
        kept += " \(r.keptUnignored) kept because git does not ignore them, so they may be files someone made."
    }
    if r.removed == 0, r.failed == 0 {
        return r.kept == 0 ? "Nothing to free: no idle worktree has build output or caches." : "Nothing freed." + kept
    }
    var s = "Freed \(humanBytes(UInt64(max(0, r.freedBytes)))) from \(r.removed) folder\(r.removed == 1 ? "" : "s")." + kept
    if r.failed > 0 { s += " \(r.failed) could not be removed." }
    return s
}

struct CleanedItem: Decodable, Sendable {
    var error: String?
    var reason: String?
}

/// One `setu doctor --json` row.
struct Check: Sendable, Identifiable, Hashable {
    var name: String
    var ok: Bool
    var detail: String
    var fix: String?
    var id: String { name }
}

func humanBytes(_ n: UInt64) -> String {
    let u = ["B", "KB", "MB", "GB", "TB"]
    var v = Double(n)
    var i = 0
    while v >= 1024, i < u.count - 1 { v /= 1024; i += 1 }
    return i == 0 ? "\(n) B" : String(format: "%.1f %@", v, u[i])
}

/// Plain words for the daemon's item names.
func plainItem(_ item: String) -> String {
    switch item {
    case "next-dev-cache": "Next.js dev cache"
    case "next-dev-output": "Next.js dev build"
    case "node_modules": "Dependencies"
    case ".next": "Next.js build"
    case ".turbo": "Turbo cache"
    case "dist", "build": "Build output"
    case ".cache": "Cache"
    case "target": "Rust build"
    default: item
    }
}

/// Same rule as the daemon's `is_secret_name`, so the switch matches what would be stored.
func isSecretName(_ name: String) -> Bool {
    let u = name.uppercased()
    return ["KEY", "TOKEN", "SECRET", "PASSWORD"].contains { u.contains($0) } || u.hasSuffix("PASS") || u == "DATABASE_URL" || u.hasSuffix("_DSN")
}

/// `usage.live`: each worktree's use over the daemon's last sample, as rates.
struct UsageLive: Decodable, Sendable {
    var sampled: Bool
    var intervalMs: Int
    var runs: [UsageRow]
    var other: UsageRow?
    var total: UsageRow?
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        sampled = c.val(.sampled, false)
        intervalMs = c.val(.intervalMs, 0)
        runs = c.val(.runs, [])
        other = c.val(.other, nil)
        total = c.val(.total, nil)
    }
    enum CodingKeys: String, CodingKey { case sampled, intervalMs = "interval_ms", runs, other, total }
}

struct UsageRow: Decodable, Sendable, Identifiable {
    var run: String
    var cpuPercent: Double
    var memory: UInt64
    var diskReadPerSec: Double
    var diskWrittenPerSec: Double
    var watts: Double
    var processes: Int
    var id: String { run }
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        run = c.val(.run, "")
        cpuPercent = c.val(.cpuPercent, 0)
        memory = c.val(.memory, 0)
        diskReadPerSec = c.val(.diskReadPerSec, 0)
        diskWrittenPerSec = c.val(.diskWrittenPerSec, 0)
        watts = c.val(.watts, 0)
        processes = c.val(.processes, 0)
    }
    enum CodingKeys: String, CodingKey {
        case run, memory, watts, processes
        case cpuPercent = "cpu_percent", diskReadPerSec = "disk_read_per_sec", diskWrittenPerSec = "disk_written_per_sec"
    }
}

/// `usage.summary`: stored totals per worktree over a window.
struct UsageSummary: Decodable, Sendable {
    var bucketSecs: Int
    var runs: [UsageTotal]
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        bucketSecs = c.val(.bucketSecs, 300)
        runs = c.val(.runs, [])
    }
    enum CodingKeys: String, CodingKey { case bucketSecs = "bucket_secs", runs }
}

struct UsageTotal: Decodable, Sendable, Identifiable {
    var run: String
    var cpuSeconds: Double
    var diskWritten: UInt64
    var energyJoules: Double
    var memoryPeak: UInt64
    var id: String { run }
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        run = c.val(.run, "")
        cpuSeconds = c.val(.cpuSeconds, 0)
        diskWritten = c.val(.diskWritten, 0)
        energyJoules = c.val(.energyJoules, 0)
        memoryPeak = c.val(.memoryPeak, 0)
    }
    enum CodingKeys: String, CodingKey {
        case run
        case cpuSeconds = "cpu_seconds", diskWritten = "disk_written", energyJoules = "energy_joules", memoryPeak = "memory_peak"
    }
}

func cpuText(_ percent: Double) -> String { "\(Int(percent.rounded()))%" }

func cpuSecondsText(_ s: Double) -> String {
    if s >= 3600 { return String(format: "%.1f h", s / 3600) }
    if s >= 60 { return String(format: "%.1f min", s / 60) }
    return "\(Int(s.rounded())) s"
}

/// Processes working in no worktree are reported under the empty run key.
func runLabel(_ run: String) -> String { run.isEmpty ? "No worktree" : run }

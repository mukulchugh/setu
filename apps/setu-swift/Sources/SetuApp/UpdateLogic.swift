import Foundation

/// `app.status`: the bundled and installed Setu.app versions and what a restart would bring.
struct AppUpdateStatus: Decodable, Sendable {
    var bundled: String?
    var installed: String?
    /// The version a restart would move the installed app to; nil when nothing newer waits.
    var ready: String?
    /// `update.restart_app`: restart on its own when no Setu window is open.
    var autoRestart: Bool
    var failed: UpdateFailure?
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        bundled = c.val(.bundled, nil)
        installed = c.val(.installed, nil)
        ready = c.val(.ready, nil)
        autoRestart = c.val(.autoRestart, true)
        failed = c.val(.failed, nil)
    }
    enum CodingKeys: String, CodingKey { case bundled, installed, ready, autoRestart = "auto_restart", failed }
}

/// The last restart to update that went wrong, and why.
struct UpdateFailure: Decodable, Sendable, Equatable {
    var version: String
    var why: String
}

/// `update.check`: the version this daemon runs and the one Homebrew now has installed.
struct UpdateCheck: Decodable, Sendable {
    var running: String
    var installed: String?
    init(running: String, installed: String?) { (self.running, self.installed) = (running, installed) }
}

/// The reply to `app.restart`.
struct RestartAccepted: Decodable, Sendable {
    var version: String
}

/// Numeric dotted compare, as the daemon does ("0.1.10" > "0.1.9"; a "-beta" tail is ignored).
/// An unreadable `other` counts as older; an unreadable `v` is never newer.
func versionIsNewer(_ v: String, than other: String?) -> Bool {
    func parts(_ s: String) -> [Int]? {
        let p = s.trimmingCharacters(in: .whitespaces).split(separator: ".", omittingEmptySubsequences: false).map { part in
            Int(part.prefix { $0.isNumber })
        }
        return p.isEmpty || p.contains(nil) ? nil : p.compactMap { $0 }
    }
    guard let a = parts(v) else { return false }
    guard let o = other, let b = parts(o) else { return true }
    let n = max(a.count, b.count)
    let pad = { (x: [Int]) in (0..<n).map { $0 < x.count ? x[$0] : 0 } }
    return pad(b).lexicographicallyPrecedes(pad(a))
}

/// The version to offer a restart into: only when this app is the installed one (a dev build never
/// restarts it) and something newer than what is running waits.
func updateOffer(_ s: AppUpdateStatus, ownVersion: String?, ownPath: String, installedPath: String) -> String? {
    guard let ready = s.ready else { return nil }
    let same = URL(fileURLWithPath: ownPath).standardizedFileURL.path == URL(fileURLWithPath: installedPath).standardizedFileURL.path
    guard same, versionIsNewer(ready, than: ownVersion) else { return nil }
    return ready
}

/// Restart without asking: the setting is on, no Setu window or menu is open, and this version was
/// neither tried already nor failed.
func restartsOnItsOwn(offer: String?, status s: AppUpdateStatus, anythingOpen: Bool, asked: Set<String>) -> Bool {
    guard let v = offer, s.autoRestart, !anythingOpen, !asked.contains(v) else { return false }
    return s.failed?.version != v
}

func updateCheckSummary(_ r: UpdateCheck) -> String {
    if let i = r.installed, versionIsNewer(i, than: r.running) {
        return "Setu \(i) is installed. Setu restarts its background service within a minute, then offers Restart to Update."
    }
    return "Setu is up to date (\(r.running))."
}

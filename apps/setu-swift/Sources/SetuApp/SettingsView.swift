import SwiftUI

/// A value as `config.toml` stores it: text for durations and sizes, a number, or a bool.
enum SettingValue: Decodable, Sendable, Hashable {
    case text(String)
    case number(Int)
    case flag(Bool)

    init(from d: Decoder) throws {
        let c = try d.singleValueContainer()
        if let b = try? c.decode(Bool.self) { self = .flag(b) }
        else if let n = try? c.decode(Int.self) { self = .number(n) }
        else { self = .text(try c.decode(String.self)) }
    }

    var text: String {
        switch self {
        case .text(let s): s
        case .number(let n): String(n)
        case .flag(let b): b ? "true" : "false"
        }
    }

    var flag: Bool? { if case .flag(let b) = self { b } else { nil } }
}

/// One entry of `settings.get`: the daemon's table decides labels, defaults and bounds.
struct SettingItem: Decodable, Sendable, Identifiable, Hashable {
    var key: String
    var section: String
    var label: String
    var help: String
    var kind: String
    var value: SettingValue?
    var defaultValue: SettingValue?
    var min: String
    var max: String
    var restart: Bool
    var problem: String?

    var id: String { key }

    enum CodingKeys: String, CodingKey {
        case key, section, label, help, kind, value, defaultValue = "default", min, max, restart, problem
    }

    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        key = c.val(.key, "")
        section = c.val(.section, "General")
        label = c.val(.label, key)
        help = c.val(.help, "")
        kind = c.val(.kind, "duration")
        value = try? c.decodeIfPresent(SettingValue.self, forKey: .value)
        defaultValue = try? c.decodeIfPresent(SettingValue.self, forKey: .defaultValue)
        min = c.val(.min, "")
        max = c.val(.max, "")
        restart = c.val(.restart, false)
        problem = try? c.decodeIfPresent(String.self, forKey: .problem)
    }

    /// What applies now: the stored value, else the default.
    var effective: SettingValue? { problem == nil ? (value ?? defaultValue) : defaultValue }
    var defaultText: String { defaultValue?.text ?? "automatic" }
    var range: String { kind == "bool" ? "" : "\(min) to \(max)" }
}

/// `settings.get` and `settings.set` replies; `restart` lists changed keys that apply after a restart.
struct SettingsReply: Decodable, Sendable {
    var path: String
    var fileError: String?
    var settings: [SettingItem]
    var restart: [String]

    enum CodingKeys: String, CodingKey { case path, fileError = "file_error", settings, restart }

    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        path = c.val(.path, "")
        fileError = try? c.decodeIfPresent(String.self, forKey: .fileError)
        settings = c.val(.settings, [SettingItem]())
        restart = c.val(.restart, [String]())
    }

    var sections: [String] {
        var seen: [String] = []
        for s in settings where !seen.contains(s.section) { seen.append(s.section) }
        return seen
    }
}

/// The plain message for a daemon that predates `settings.get`.
func settingsError(_ error: Error) -> String {
    let m = (error as? LocalizedError)?.errorDescription ?? "Something went wrong."
    return m.contains("unknown cmd settings") ? "This version of Setu can't change settings from the app. Update Setu, then reopen Settings." : m
}

struct SettingsView: View {
    @Environment(Store.self) private var store
    @State private var reply: SettingsReply?
    @State private var loadError: String?
    @State private var drafts: [String: String] = [:]
    @State private var rowErrors: [String: String] = [:]
    @State private var needsRestart: [String] = []
    /// Keys of automatic ports the user switched to a fixed port that is not saved yet.
    @State private var customPorts: Set<String> = []
    @State private var restartError: String?
    @FocusState private var focused: String?

    var body: some View {
        Group {
            if let reply {
                TabView {
                    ForEach(reply.sections, id: \.self) { section in
                        form(reply, section)
                            .tabItem { Label(section, systemImage: symbol(section)) }
                    }
                }
            } else if let loadError {
                ContentUnavailableView {
                    Label("Settings unavailable", systemImage: "gearshape")
                } description: {
                    Text(loadError)
                } actions: {
                    Button("Try Again", systemImage: "arrow.clockwise") { Task { await load() } }
                }
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task { await load() }
        .onChange(of: focused) { old, _ in
            if let old { Task { await commit(old) } }
        }
        .alert("Restart Setu to apply this change", isPresented: Binding(get: { !needsRestart.isEmpty }, set: { if !$0 { needsRestart = [] } })) {
            Button("Restart Setu") { restartError = store.restartDaemon() }
            Button("Later", role: .cancel) {}
        } message: {
            Text("\(labels(needsRestart)) take effect when Setu restarts. Running dev servers keep running.")
        }
    }

    private func form(_ reply: SettingsReply, _ section: String) -> some View {
        Form {
            if let e = restartError {
                Section { Label(e, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.red) }
            }
            if let e = reply.fileError {
                Section {
                    Label(e, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.red)
                    Text("Fix config.toml by hand; Setu uses its defaults until then.").foregroundStyle(.secondary)
                }
            }
            Section {
                ForEach(reply.settings.filter { $0.section == section }) { row($0) }
            } footer: {
                HStack {
                    Text(reply.path).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                    Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: reply.path)]) }
                        .buttonStyle(.link).font(.caption)
                }
            }
        }
        .formStyle(.grouped)
        .disabled(reply.fileError != nil)
    }

    @ViewBuilder
    private func row(_ s: SettingItem) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            switch s.kind {
            case "bool":
                Toggle(s.label, isOn: Binding(get: { s.effective?.flag ?? false }, set: { on in Task { await save(s.key, on) } }))
            case "auto_port":
                Toggle(s.label + ": automatic", isOn: Binding(get: { s.value == nil }, set: { auto in
                    if auto {
                        customPorts.remove(s.key)
                        Task { await save(s.key, nil) }
                    } else {
                        customPorts.insert(s.key)
                    }
                }))
                if s.value != nil || customPorts.contains(s.key) { field(s) }
            default:
                field(s)
            }
            caption(s)
        }
        .padding(.vertical, 2)
    }

    private func field(_ s: SettingItem) -> some View {
        LabeledContent(s.kind == "auto_port" ? "Port" : s.label) {
            HStack(spacing: 6) {
                TextField(s.label, text: Binding(get: { drafts[s.key] ?? "" }, set: { drafts[s.key] = $0 }), prompt: Text(s.defaultText))
                    .labelsHidden()
                    .multilineTextAlignment(.trailing)
                    .frame(width: 110)
                    .monospacedDigit()
                    .focused($focused, equals: s.key)
                    .onSubmit { Task { await commit(s.key) } }
                if s.value != nil, s.kind != "auto_port" {
                    IconButton(symbol: "arrow.uturn.backward", label: "Reset to \(s.defaultText)", subject: s.label) {
                        Task { await save(s.key, nil) }
                    }
                }
            }
        }
    }

    @ViewBuilder
    private func caption(_ s: SettingItem) -> some View {
        let range = s.range.isEmpty ? "" : " Default \(s.defaultText), \(s.range)."
        Text(s.help + range + (s.restart ? " Applies after Setu restarts." : ""))
            .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        if let e = rowErrors[s.key] ?? s.problem {
            Label(e, systemImage: "exclamationmark.triangle.fill").font(.caption).foregroundStyle(.red)
        }
    }

    // MARK: actions

    private func load() async {
        do {
            let r: SettingsReply = try await store.daemon.call(request("settings.get"), timeout: 10)
            apply(r)
            loadError = nil
        } catch {
            loadError = settingsError(error)
        }
    }

    /// Send the typed text when it differs from what is stored. Empty text resets to the default.
    private func commit(_ key: String) async {
        guard let s = reply?.settings.first(where: { $0.key == key }) else { return }
        let text = (drafts[key] ?? "").trimmingCharacters(in: .whitespaces)
        if text == (s.value?.text ?? "") { rowErrors[key] = nil; return }
        await save(key, text.isEmpty ? nil : text)
    }

    private func save(_ key: String, _ value: Any?) async {
        do {
            let r: SettingsReply = try await store.daemon.call(request("settings.set", ["changes": [key: value ?? NSNull()] as [String: Any]]), timeout: 10)
            rowErrors[key] = nil
            if value != nil { customPorts.remove(key) }
            apply(r, keepDraftsFor: focused)
            if !r.restart.isEmpty { needsRestart = r.restart }
        } catch {
            rowErrors[key] = settingsError(error)
        }
    }

    private func apply(_ r: SettingsReply, keepDraftsFor editing: String? = nil) {
        reply = r
        for s in r.settings where s.key != editing || drafts[s.key] == nil {
            drafts[s.key] = s.value?.text ?? ""
        }
    }

    private func labels(_ keys: [String]) -> String {
        keys.compactMap { k in reply?.settings.first { $0.key == k }?.label }.joined(separator: ", ")
    }

    private func symbol(_ section: String) -> String {
        switch section {
        case "General": "gearshape"
        case "Runs": "play.square.stack"
        case "Worktrees": "arrow.triangle.branch"
        case "Cleanup": "trash"
        case "Agents": "person.2"
        default: "slider.horizontal.3"
        }
    }
}

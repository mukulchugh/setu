import SwiftUI

/// CPU, memory, disk and energy per worktree, from the daemon's usage ledger: the last sample,
/// refreshed every few seconds while the pane is open, and today's stored totals.
struct UsageView: View {
    @Environment(Store.self) private var store

    var body: some View {
        Group {
            if store.usageUnavailable, store.usage == nil {
                ContentUnavailableView(
                    "Usage needs a newer Setu",
                    systemImage: "gauge.with.dots.needle.33percent",
                    description: Text("Update Setu to see CPU, memory, disk and energy per worktree.")
                )
            } else if let u = store.usage, u.sampled {
                List {
                    Section {
                        ForEach(u.runs) { r in LiveRow(row: r) }
                        if let o = u.other { LiveRow(row: o) }
                    } header: {
                        HStack {
                            Text("Now")
                            Spacer()
                            LiveHeader()
                        }
                    } footer: {
                        Text("Your processes, grouped by the worktree they work in. Memory is everything in the worktree, so it can differ from a run's own figure.")
                            .foregroundStyle(.secondary)
                    }
                    if let day = store.usageToday, !day.runs.isEmpty {
                        Section {
                            ForEach(day.runs) { t in DayRow(total: t) }
                        } header: {
                            HStack {
                                Text("Last 24 hours")
                                Spacer()
                                DayHeader()
                            }
                        }
                    }
                }
            } else {
                ProgressView("Sampling…").frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .navigationTitle("Usage")
        .toolbar {
            ToolbarItemGroup {
                if let t = store.usage?.total {
                    Text("\(cpuText(t.cpuPercent)) CPU \u{00B7} \(humanBytes(t.memory))")
                        .monospacedDigit().foregroundStyle(.secondary)
                        .help("All your processes")
                }
            }
        }
        .task {
            while !Task.isCancelled {
                await store.refreshUsage()
                try? await Task.sleep(for: .seconds(5))
            }
        }
    }
}

private let numberWidth: CGFloat = 76

private struct LiveHeader: View {
    var body: some View {
        HStack(spacing: 8) {
            Text("CPU").frame(width: numberWidth, alignment: .trailing)
            Text("Memory").frame(width: numberWidth, alignment: .trailing)
            Text("Writes").frame(width: numberWidth, alignment: .trailing)
            Text("Energy").frame(width: numberWidth, alignment: .trailing)
        }
        .font(.caption).foregroundStyle(.secondary)
    }
}

private struct LiveRow: View {
    let row: UsageRow
    var body: some View {
        HStack(spacing: 8) {
            Text(runLabel(row.run)).fontWeight(row.run.isEmpty ? .regular : .semibold)
                .foregroundStyle(row.run.isEmpty ? .secondary : .primary)
            Text("\(row.processes)").foregroundStyle(.secondary).help("Processes")
            Spacer()
            Text(cpuText(row.cpuPercent)).frame(width: numberWidth, alignment: .trailing)
            Text(humanBytes(row.memory)).frame(width: numberWidth, alignment: .trailing)
            Text(humanBytes(UInt64(max(0, row.diskWrittenPerSec))) + "/s").frame(width: numberWidth, alignment: .trailing)
            Text(String(format: "%.1f W", row.watts)).frame(width: numberWidth, alignment: .trailing)
        }
        .monospacedDigit()
        .accessibilityElement(children: .combine)
    }
}

private struct DayHeader: View {
    var body: some View {
        HStack(spacing: 8) {
            Text("CPU time").frame(width: numberWidth, alignment: .trailing)
            Text("Peak").frame(width: numberWidth, alignment: .trailing)
            Text("Written").frame(width: numberWidth, alignment: .trailing)
            Text("Energy").frame(width: numberWidth, alignment: .trailing)
        }
        .font(.caption).foregroundStyle(.secondary)
    }
}

private struct DayRow: View {
    let total: UsageTotal
    var body: some View {
        HStack(spacing: 8) {
            Text(runLabel(total.run)).fontWeight(total.run.isEmpty ? .regular : .semibold)
                .foregroundStyle(total.run.isEmpty ? .secondary : .primary)
            Spacer()
            Text(cpuSecondsText(total.cpuSeconds)).frame(width: numberWidth, alignment: .trailing)
            Text(humanBytes(total.memoryPeak)).frame(width: numberWidth, alignment: .trailing)
            Text(humanBytes(total.diskWritten)).frame(width: numberWidth, alignment: .trailing)
            Text(String(format: "%.0f J", total.energyJoules)).frame(width: numberWidth, alignment: .trailing)
        }
        .monospacedDigit()
        .accessibilityElement(children: .combine)
    }
}

//! Linux headroom: host MemAvailable constrained by every readable, visible cgroup v2 limit.
//! This is capacity-derived admission, not Darwin memory-pressure telemetry or a reservation.
use super::MemState;
use std::path::{Path, PathBuf};

fn kb(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024))
}

fn headroom(total: u64, available: u64, constraints: &[(u64, u64)]) -> Option<MemState> {
    if total == 0 || available > total { return None; }
    let mut ram = total;
    let mut percent = (u128::from(available) * 100 / u128::from(total)) as u64;
    for &(limit, used) in constraints {
        if limit == 0 { return None; }
        ram = ram.min(limit);
        percent = percent.min((u128::from(limit.saturating_sub(used)) * 100 / u128::from(limit)) as u64);
    }
    Some(MemState { ram: Some(ram), free_percent: Some(percent as u32), level: Some(if percent < 10 { 4 } else if percent < 30 { 2 } else { 1 }), ..MemState::default() })
}

fn unescape_mount(s: &str) -> PathBuf {
    PathBuf::from(s.replace("\\040", " ").replace("\\011", "\t").replace("\\134", "\\"))
}

fn cgroup_root() -> Option<(PathBuf, PathBuf)> {
    let group = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = Path::new(group.lines().find_map(|l| l.strip_prefix("0::"))?);
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    for line in mounts.lines() {
        let (before, after) = line.split_once(" - ")?;
        if after.split_whitespace().next() != Some("cgroup2") { continue; }
        let fields: Vec<_> = before.split_whitespace().collect();
        let (root, mount) = (unescape_mount(fields.get(3)?), unescape_mount(fields.get(4)?));
        let relative = if path == Path::new("/") { Path::new("") } else { path.strip_prefix(root).ok()? };
        if relative.components().any(|c| !matches!(c, std::path::Component::Normal(_))) { return None; }
        return Some((mount.join(relative), mount));
    }
    None
}

pub(super) fn read() -> MemState {
    let load = || -> Option<MemState> {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let (total, available) = (kb(&info, "MemTotal:")?, kb(&info, "MemAvailable:")?);
        // If the current cgroup cannot be resolved/read, host RAM must not stand in for its limits.
        let (leaf, mount) = cgroup_root()?;
        let mut constraints = Vec::new();
        for group in leaf.ancestors() {
            if !group.starts_with(&mount) { break; }
            let max = std::fs::read_to_string(group.join("memory.max")).ok()?;
            if max.trim() != "max" {
                let limit = max.trim().parse::<u64>().ok()?;
                let used = std::fs::read_to_string(group.join("memory.current")).ok()?.trim().parse::<u64>().ok()?;
                constraints.push((limit, used));
            }
            if group == mount { break; }
        }
        let mut m = headroom(total, available, &constraints)?;
        // Optional PSI can make admission more conservative. Its absence is reported by the
        // capacity-derived basis; we never claim it is an OS pressure reading.
        if let Ok(psi) = std::fs::read_to_string(leaf.join("memory.pressure")) {
            let full = psi.lines().find(|l| l.starts_with("full ")).and_then(|l| l.split_whitespace().find_map(|v| v.strip_prefix("avg10=")?.parse::<f64>().ok()));
            if full.is_some_and(|n| n >= 10.0) { m.level = Some(4); }
        }
        Some(m)
    };
    load().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parent_container_limits_dominate_host_ram_and_child_limits() {
        let m = headroom(128 << 30, 100 << 30, &[(16 << 30, 14 << 30), (32 << 30, 1 << 30)]).unwrap();
        assert_eq!(m.ram, Some(16 << 30));
        assert_eq!(m.free_percent, Some(12));
        assert_eq!(m.level, Some(2));
        assert_eq!(headroom(100, 90, &[(10, 12)]).unwrap().free_percent, Some(0));
        assert!(headroom(0, 0, &[]).is_none());
        assert_eq!(headroom(100, 90, &[(u64::MAX, 1)]).unwrap().free_percent, Some(90));
    }
    #[test]
    fn reads_this_containers_visible_limit_without_a_test_override() {
        let m = read();
        let (leaf, _) = cgroup_root().expect("test host must expose cgroup v2; otherwise Linux admission needs qualification");
        let max = std::fs::read_to_string(leaf.join("memory.max")).unwrap();
        if let Ok(max) = max.trim().parse::<u64>() { assert!(m.ram.is_some_and(|ram| ram <= max), "{m:?}"); }
        assert!(m.free_percent.is_some_and(|p| p <= 100), "{m:?}");
    }
}

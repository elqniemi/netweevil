//! The memory that this process can use.

/// Memory that this process can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryLimit {
    pub bytes: u64,
    /// Whether a control group sets the limit, below the memory of the
    /// machine.
    pub control_group: bool,
}

/// The memory of the machine with its swap space, or the limit of the
/// control group of this process when that is lower. `None` where it is not
/// known: this reads `/proc` and `/sys/fs/cgroup`, which Linux has.
pub fn memory_limit() -> Option<MemoryLimit> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let machine = meminfo_bytes(&meminfo, "MemTotal")? + meminfo_bytes(&meminfo, "SwapTotal")?;
    let group = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|groups| control_group_limit(&groups, std::path::Path::new("/sys/fs/cgroup")));
    Some(match group {
        Some(group) if group < machine => MemoryLimit {
            bytes: group,
            control_group: true,
        },
        _ => MemoryLimit {
            bytes: machine,
            control_group: false,
        },
    })
}

/// A `/proc/meminfo` value, which is in kB.
fn meminfo_bytes(meminfo: &str, name: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key == name)
            .then(|| value.split_whitespace().next()?.parse::<u64>().ok())
            .flatten()
            .map(|kilobytes| kilobytes.saturating_mul(1024))
    })
}

/// The lowest memory limit, with swap space, among the control group that
/// `groups` (the text of `/proc/self/cgroup`) names and its parents under
/// `root`. `None` without a version 2 group or without a limit.
fn control_group_limit(groups: &str, root: &std::path::Path) -> Option<u64> {
    let group = groups.lines().find_map(|line| line.strip_prefix("0::"))?;
    let read = |directory: &std::path::Path, file: &str| {
        std::fs::read_to_string(directory.join(file))
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
    };
    let mut lowest: Option<u64> = None;
    let mut directory = root.join(group.trim().trim_start_matches('/'));
    while directory.starts_with(root) {
        if let Some(memory) = read(&directory, "memory.max") {
            // `max` (no limit) does not parse; a group without a swap limit
            // can use all of the machine's swap space, which the caller's
            // comparison with the machine covers.
            let swap = match std::fs::read_to_string(directory.join("memory.swap.max")) {
                Ok(text) if text.trim() == "max" => u64::MAX,
                Ok(text) => text.trim().parse().unwrap_or(0),
                Err(_) => 0,
            };
            let limit = memory.saturating_add(swap);
            lowest = Some(lowest.map_or(limit, |lowest| lowest.min(limit)));
        }
        if directory == root || !directory.pop() {
            break;
        }
    }
    lowest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_values_are_read_from_their_files() {
        let meminfo = "MemTotal:       16303428 kB\nMemFree:          812340 kB\nSwapTotal:       2097148 kB\n";
        assert_eq!(meminfo_bytes(meminfo, "MemTotal"), Some(16_303_428 * 1024));
        assert_eq!(meminfo_bytes(meminfo, "SwapTotal"), Some(2_097_148 * 1024));
        assert_eq!(meminfo_bytes(meminfo, "Missing"), None);

        let root = std::env::temp_dir().join(format!(
            "netweevil-cgroup-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let leaf = root.join("user.slice/run.scope");
        std::fs::create_dir_all(&leaf).expect("directories");
        let groups = "0::/user.slice/run.scope\n";
        // No limit anywhere.
        std::fs::write(root.join("user.slice/memory.max"), "max\n").expect("file");
        assert_eq!(control_group_limit(groups, &root), None);
        // The lowest limit of the group and its parents counts, with the
        // swap space that the group may use.
        std::fs::write(leaf.join("memory.max"), "800000000\n").expect("file");
        std::fs::write(leaf.join("memory.swap.max"), "0\n").expect("file");
        std::fs::write(root.join("user.slice/memory.max"), "4000000000\n").expect("file");
        assert_eq!(control_group_limit(groups, &root), Some(800_000_000));
        std::fs::write(leaf.join("memory.swap.max"), "100000000\n").expect("file");
        assert_eq!(control_group_limit(groups, &root), Some(900_000_000));
        std::fs::write(leaf.join("memory.max"), "max\n").expect("file");
        assert_eq!(control_group_limit(groups, &root), Some(4_000_000_000));
        // Version 1 groups have no such line.
        assert_eq!(control_group_limit("3:memory:/a\n", &root), None);
        std::fs::remove_dir_all(root).expect("temporary directory removed");
    }

    #[test]
    fn this_machine_reports_a_limit_on_linux() {
        if cfg!(target_os = "linux") {
            assert!(memory_limit().is_some_and(|limit| limit.bytes > 0));
        }
    }
}

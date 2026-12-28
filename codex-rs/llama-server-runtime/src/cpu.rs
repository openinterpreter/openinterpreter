// Size the two inference pools at launch. Do not pin or change the affinity
// of the host, reserve CPUs globally, or assume a fixed SMT ratio.
pub(super) fn threads() -> (usize, usize) {
    // Linux available_parallelism accounts for affinity and cgroup quotas.
    let limit = std::thread::available_parallelism().ok().map(usize::from);
    #[cfg(windows)]
    let (physical, limit) = windows_limits(limit);
    #[cfg(not(windows))]
    let physical = physical_cores();
    budget(physical, limit)
}

// Generation leaves a physical core free. Prompt evaluation may use SMT.
fn budget(physical: Option<usize>, limit: Option<usize>) -> (usize, usize) {
    const MAX_THREADS: usize = 512;
    let batch = limit.unwrap_or(1).clamp(1, MAX_THREADS);
    let generation = physical.unwrap_or(1).saturating_sub(1).clamp(1, batch);
    (generation, batch)
}

#[cfg(target_os = "linux")]
fn physical_cores() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/thread-self/status").ok()?;
    let allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?;
    linux_cores(allowed, |cpu| {
        std::fs::read_to_string(format!(
            "/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list"
        ))
        .ok()
    })
}

#[cfg(any(target_os = "linux", test))]
fn linux_cores(allowed: &str, siblings: impl Fn(u32) -> Option<String>) -> Option<usize> {
    use std::collections::BTreeSet;

    fn cpus(list: &str) -> Option<BTreeSet<u32>> {
        let mut out = BTreeSet::new();
        for part in list.trim().split(',') {
            let (first, last) = part.split_once('-').unwrap_or((part, part));
            let first = first.parse::<u32>().ok()?;
            let last = last.parse::<u32>().ok()?;
            if first > last || last >= 65536 || out.last().is_some_and(|n| *n >= first) {
                return None;
            }
            out.extend(first..=last);
        }
        Some(out)
    }

    // An allowed sibling can stand for a core even when its first hardware
    // thread is outside our cpuset. No assumptions about gaps or core types.
    let mut covered = BTreeSet::new();
    let mut count = 0;
    for cpu in cpus(allowed)? {
        if covered.contains(&cpu) {
            continue;
        }
        let group = cpus(&siblings(cpu)?)?;
        if !group.contains(&cpu) || !covered.is_disjoint(&group) {
            return None;
        }
        covered.extend(group);
        count += 1;
    }
    Some(count)
}

#[cfg(target_os = "macos")]
fn physical_cores() -> Option<usize> {
    use std::ffi::c_char;
    use std::ffi::c_int;
    use std::ffi::c_void;
    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            old: *mut c_void,
            len: *mut usize,
            new: *mut c_void,
            new_len: usize,
        ) -> c_int;
    }
    // The current total includes both performance and efficiency cores.
    // Do not use the boot-time maximum or sum the total and its perflevels.
    let mut cores = 0i32;
    let mut size = std::mem::size_of_val(&cores);
    // SAFETY: a static NUL-terminated key, a writable i32 and its actual size.
    let result = unsafe {
        sysctlbyname(
            c"hw.physicalcpu".as_ptr(),
            (&raw mut cores).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 || size != std::mem::size_of_val(&cores) {
        return None;
    }
    usize::try_from(cores).ok()
}

#[cfg(windows)]
fn windows_limits(limit: Option<usize>) -> (Option<usize>, Option<usize>) {
    unsafe extern "C" {
        fn local_cpu_cores(logical: *mut u32) -> u32;
    }
    let mut logical = 0;
    // SAFETY: one writable output scalar, no retained references.
    let physical = unsafe { local_cpu_cores(&mut logical) };
    (
        Some(physical as usize),
        limit.map(|n| n.min(logical as usize)),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn physical_cores() -> Option<usize> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leave_room_within_the_available_budget() {
        for (physical, limit, expected) in [
            (Some(4), Some(8), (3, 8)),
            (Some(1024), Some(2048), (512, 512)),
            (Some(10), Some(10), (9, 10)),
            (Some(10), Some(3), (3, 3)),
            (Some(8), Some(1), (1, 1)),
            (Some(1), Some(2), (1, 2)),
            (Some(0), Some(0), (1, 1)),
            (None, Some(64), (1, 64)),
            (Some(64), None, (1, 1)),
        ] {
            assert_eq!(budget(physical, limit), expected);
        }
    }

    #[test]
    fn sparse_affinity_mixed_smt_and_restricted_siblings() {
        let topology = |cpu| {
            Some(
                match cpu {
                    0 | 4 => "0,4",
                    1 | 5 => "1,5",
                    2 => "2",
                    9 => "9",
                    _ => return None,
                }
                .to_owned(),
            )
        };
        assert_eq!(linux_cores("0-2,4-5,9", topology), Some(4));
        assert_eq!(linux_cores("4-5,9", topology), Some(3));
        assert_eq!(linux_cores("0,4", topology), Some(1));
        assert_eq!(linux_cores("2-3", topology), None);
        for invalid in ["", "1,", "2-1", "1-4294967295", "4,4", "3,0"] {
            assert_eq!(linux_cores(invalid, topology), None);
        }
        assert_eq!(linux_cores("2", |_| Some("0,1".into())), None);
    }
}

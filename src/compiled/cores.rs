// SPDX-License-Identifier: Apache-2.0
//! Counts the cores that are worth a thread, and asks the system to use them.

use std::collections::BTreeSet;
use std::path::Path;

/// The number of performance cores. A thread on an efficiency core, or a second one on the
/// same core, would hold up all the others.
pub fn performance_cores() -> usize {
    // This respects limits on the process, such as a container's.
    let available = std::thread::available_parallelism().map_or(1, |n| n.get());
    let fast = fast_cores_macos().or_else(|| fast_cores_linux(Path::new("/sys/devices")));
    fast.map_or(available, |fast| fast.clamp(1, available))
}

#[cfg(target_os = "macos")]
fn fast_cores_macos() -> Option<usize> {
    use std::ffi::{c_char, c_int, c_void};
    extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            old: *mut c_void,
            old_len: *mut usize,
            new: *mut c_void,
            new_len: usize,
        ) -> c_int;
    }
    let mut cores: c_int = 0;
    let mut len = std::mem::size_of::<c_int>();
    // SAFETY: the name ends in a zero, and `len` is the size of `cores`.
    let failed = unsafe {
        sysctlbyname(
            c"hw.perflevel0.physicalcpu".as_ptr(),
            (&raw mut cores).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (failed == 0 && cores > 0).then_some(cores as usize)
}

#[cfg(not(target_os = "macos"))]
fn fast_cores_macos() -> Option<usize> {
    None
}

/// Reads `/sys/devices`. `None` if it isn't there.
fn fast_cores_linux(devices: &Path) -> Option<usize> {
    let read = |path: &str| std::fs::read_to_string(devices.join(path)).ok();
    let online = parse_cpu_list(&read("system/cpu/online")?)?;
    // Intel lists its performance cores. Arm gives each core's relative speed.
    let fast = match read("cpu_core/cpus").and_then(|list| parse_cpu_list(&list)) {
        Some(list) => &list & &online,
        None => {
            let speed = |cpu: &usize| -> usize {
                read(&format!("system/cpu/cpu{cpu}/cpu_capacity"))
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(0)
            };
            let fastest = online.iter().map(speed).max()?;
            let is_fast = |cpu: &usize| speed(cpu) == fastest;
            online.into_iter().filter(is_fast).collect()
        }
    };
    // Threads of one core have the same list of siblings.
    let core = |cpu: &usize| {
        read(&format!(
            "system/cpu/cpu{cpu}/topology/thread_siblings_list"
        ))
        .unwrap_or_else(|| cpu.to_string())
    };
    let cores: BTreeSet<String> = fast.iter().map(core).collect();
    (!cores.is_empty()).then_some(cores.len())
}

/// Parses a list such as `0-3,8`.
fn parse_cpu_list(list: &str) -> Option<BTreeSet<usize>> {
    let mut cpus = BTreeSet::new();
    for range in list.trim().split(',') {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        let (first, last): (usize, usize) = (first.parse().ok()?, last.parse().ok()?);
        cpus.extend(first..=last);
    }
    Some(cpus)
}

/// Ask for this thread to run on a performance core. Only macOS needs to be asked.
pub fn prefer_performance_cores() {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, priority: i32) -> i32;
        }
        const USER_INTERACTIVE: u32 = 0x21;
        // SAFETY: it only changes this thread's priority. It's a hint, so failing is fine.
        unsafe { pthread_set_qos_class_self_np(USER_INTERACTIVE, 0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_at_least_one_core() {
        assert!(performance_cores() >= 1);
    }

    #[test]
    fn parses_cpu_lists() {
        assert_eq!(parse_cpu_list("0-2,8\n"), Some([0, 1, 2, 8].into()));
        assert_eq!(parse_cpu_list(""), None);
    }

    /// A machine with two fast cores of two threads each, and four slow cores.
    #[test]
    fn leaves_out_slow_cores_and_second_threads() {
        let make = |intel: bool| {
            let dir = tempdir::TempDir::new("cores").unwrap();
            let write = |path: &str, text: &str| {
                let path = dir.path().join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            };
            write("system/cpu/online", "0-7\n");
            if intel {
                write("cpu_core/cpus", "0-3\n");
            }
            for cpu in 0..8 {
                let siblings = match cpu {
                    0..=3 => format!("{}-{}\n", cpu & !1, cpu | 1),
                    _ => format!("{cpu}\n"),
                };
                let at = format!("system/cpu/cpu{cpu}");
                write(&format!("{at}/topology/thread_siblings_list"), &siblings);
                if !intel {
                    let speed = if cpu < 4 { "1024\n" } else { "400\n" };
                    write(&format!("{at}/cpu_capacity"), speed);
                }
            }
            dir
        };
        for intel in [true, false] {
            assert_eq!(fast_cores_linux(make(intel).path()), Some(2));
        }
        let empty = tempdir::TempDir::new("cores").unwrap();
        assert_eq!(fast_cores_linux(empty.path()), None);
    }
}

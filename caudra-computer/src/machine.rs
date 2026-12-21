//! What this machine has to give its computers.

#[cfg(target_os = "linux")]
use std::fs;
use std::thread;

use serde::Serialize;
#[cfg(target_os = "macos")]
use sysinfo::{MemoryRefreshKind, System};

#[cfg(target_os = "linux")]
const MEMINFO: &str = "/proc/meminfo";
#[cfg(any(test, target_os = "linux"))]
const MEM_TOTAL: &str = "MemTotal:";
#[cfg(any(test, target_os = "linux"))]
const KIB_UNIT: &str = "kB";
const KIB_PER_MIB: u64 = 1024;

/// This machine's CPUs and memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Machine {
    pub cpus: u32,
    pub memory_mib: u32,
}

/// This machine, `None` when it cannot be read.
pub fn machine() -> Option<Machine> {
    let cpus = u32::try_from(thread::available_parallelism().ok()?.get()).ok()?;
    #[cfg(target_os = "linux")]
    let memory_mib = total_memory_mib(&fs::read_to_string(MEMINFO).ok()?)?;
    #[cfg(target_os = "macos")]
    let memory_mib = {
        let mut system = System::new().ok()?;
        system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        u32::try_from(system.total_memory() / KIB_PER_MIB.pow(2))
            .ok()
            .filter(|mib| *mib != 0)?
    };
    Some(Machine { cpus, memory_mib })
}

/// The memory `/proc/meminfo` text `meminfo` gives in all.
#[cfg(any(test, target_os = "linux"))]
fn total_memory_mib(meminfo: &str) -> Option<u32> {
    let line = meminfo
        .lines()
        .find_map(|line| line.strip_prefix(MEM_TOTAL))?;
    let kib: u64 = line.trim().strip_suffix(KIB_UNIT)?.trim().parse().ok()?;
    u32::try_from(kib / KIB_PER_MIB).ok()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::total_memory_mib;

    #[test_case("MemTotal:       65536000 kB\nMemFree: 1 kB\n", Some(64_000); "in_kib")]
    #[test_case("MemFree: 1 kB\n", None; "without_a_total")]
    #[test_case("MemTotal: lots\n", None; "unreadable")]
    fn the_total_memory_comes_from_meminfo(meminfo: &str, expected: Option<u32>) {
        assert_eq!(total_memory_mib(meminfo), expected);
    }
}

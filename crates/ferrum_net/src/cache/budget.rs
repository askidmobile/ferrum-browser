//! Adaptive memory and disk cache budget sizing based on host capabilities.
//!
//! Balanced defaults scale cleanly with physical RAM and available volume space
//! while enforcing strict upper caps (256 MiB compressed RAM, 2 GiB disk) and
//! scaling entry limits proportionally so small web assets never stall eviction
//! well below the byte budget.

use ferrum_platform::{DiskSpaceInfo, SystemMemoryInfo};
use std::path::Path;

pub(crate) const MIB: usize = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;

/// Hard upper bound for in-memory HTTP cache (compressed bytes + metadata).
pub const MAX_MEMORY_BYTES: usize = 256 * MIB;
pub const MIN_MEMORY_BYTES: usize = 32 * MIB;
pub const DEFAULT_MEMORY_BYTES: usize = 64 * MIB;
pub const DEFAULT_MEMORY_ENTRIES: usize = 896;

/// Hard upper bound for on-disk HTTP cache (compressed on-disk bytes).
pub const MAX_DISK_BYTES: usize = 2048 * MIB;
pub const MIN_DISK_BYTES: usize = 64 * MIB;
pub const DEFAULT_DISK_BYTES: usize = 512 * MIB;
pub const DEFAULT_DISK_ENTRIES: usize = 16_384;

/// Computed RAM and disk capacity limits for an [`super::HttpCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheBudgets {
    /// Total RAM budget across all entries (actual compressed bytes + metadata).
    pub memory_bytes: usize,
    /// Total RAM entry count cap.
    pub memory_entries: usize,
    /// Soft cap on `206 Partial Content` range bytes in RAM (25% of `memory_bytes`).
    pub memory_range_bytes: usize,
    /// Soft cap on `206 Partial Content` range entries in RAM (25% of `memory_entries`).
    pub memory_range_entries: usize,
    /// Protected RAM reserve for non-durable (`private`, `Vary: Cookie`,
    /// `history`, `sensitive`) entries and active background loads (15%).
    pub memory_reserve_bytes: usize,
    /// Total disk budget across all entries (actual on-disk bytes).
    pub disk_bytes: usize,
    /// Total disk entry count cap.
    pub disk_entries: usize,
    /// Soft cap on `206 Partial Content` range bytes on disk (50% of `disk_bytes`).
    pub disk_range_bytes: usize,
    /// Soft cap on `206 Partial Content` range entries on disk (25% of `disk_entries`).
    pub disk_range_entries: usize,
    /// `true` when budgets were derived dynamically from host RAM/disk queries.
    pub adaptive: bool,
}

impl Default for CacheBudgets {
    fn default() -> Self {
        Self::default_ram_only()
    }
}

impl CacheBudgets {
    /// Compact deterministic budgets for ephemeral / anonymous RAM-only caches.
    pub const fn default_ram_only() -> Self {
        Self {
            memory_bytes: DEFAULT_MEMORY_BYTES,
            memory_entries: DEFAULT_MEMORY_ENTRIES,
            memory_range_bytes: 16 * MIB,
            memory_range_entries: 128,
            memory_reserve_bytes: DEFAULT_MEMORY_BYTES * 15 / 100,
            disk_bytes: DEFAULT_DISK_BYTES,
            disk_entries: DEFAULT_DISK_ENTRIES,
            disk_range_bytes: DEFAULT_DISK_BYTES / 2,
            disk_range_entries: DEFAULT_DISK_ENTRIES / 4,
            adaptive: false,
        }
    }

    /// Probes host physical RAM and volume free space for `dir` and derives
    /// balanced adaptive limits.
    pub fn detect_for_dir(dir: &Path) -> Self {
        let mem = ferrum_platform::system_memory_info();
        let disk = ferrum_platform::disk_space_info(dir);
        Self::from_system(mem, disk)
    }

    /// Pure deterministic budget calculation from OS RAM and disk metrics.
    pub fn from_system(mem: Option<SystemMemoryInfo>, disk: Option<DiskSpaceInfo>) -> Self {
        let adaptive = mem.is_some() || disk.is_some();

        let memory_bytes = match mem {
            Some(m) => {
                let base = if m.total_bytes < 4 * GIB {
                    48 * MIB
                } else if m.total_bytes < 8 * GIB {
                    64 * MIB
                } else if m.total_bytes < 12 * GIB {
                    128 * MIB
                } else if m.total_bytes < 24 * GIB {
                    192 * MIB
                } else {
                    MAX_MEMORY_BYTES
                };
                let floor = if m.total_bytes < 2 * GIB {
                    16 * MIB
                } else {
                    MIN_MEMORY_BYTES
                };
                // Never claim more than ~6.25% of currently available RAM.
                let avail_cap = (m.available_bytes / 16).min(MAX_MEMORY_BYTES as u64) as usize;
                let clamped = base.min(avail_cap.max(floor)).clamp(floor, MAX_MEMORY_BYTES);
                // Align cleanly to whole MiB (at least `floor`).
                ((clamped / MIB) * MIB).max(floor)
            }
            None => DEFAULT_MEMORY_BYTES,
        };

        let memory_entries = ((memory_bytes / MIB).saturating_mul(24)).clamp(768, 8_192);
        let memory_range_bytes = (memory_bytes / 4).max(16 * MIB).min(memory_bytes);
        let memory_range_entries = (memory_entries / 4).max(128).min(memory_entries);
        let memory_reserve_bytes = memory_bytes * 15 / 100;

        let disk_bytes = match disk {
            Some(d) => {
                // Target ~2% of free disk space, clamped to [floor, 2 GiB].
                let two_pct = (d.available_bytes / 50).min(MAX_DISK_BYTES as u64) as usize;
                let floor = if d.available_bytes >= 4 * GIB {
                    512 * MIB
                } else if d.available_bytes >= GIB {
                    256 * MIB
                } else {
                    ((d.available_bytes / 8).min((256 * MIB) as u64) as usize)
                        .clamp(MIN_DISK_BYTES, 256 * MIB)
                };
                let raw = two_pct.max(floor).min(MAX_DISK_BYTES);
                let step = if raw >= 128 * MIB { 64 * MIB } else { 16 * MIB };
                ((raw / step) * step).clamp(MIN_DISK_BYTES, MAX_DISK_BYTES)
            }
            None => DEFAULT_DISK_BYTES,
        };

        let disk_entries = ((disk_bytes / MIB).saturating_mul(32)).clamp(4_096, 65_536);
        let disk_range_bytes = (disk_bytes / 2).max(MIN_DISK_BYTES).min(disk_bytes);
        let disk_range_entries = (disk_entries / 4).max(1_024).min(disk_entries);

        Self {
            memory_bytes,
            memory_entries,
            memory_range_bytes,
            memory_range_entries,
            memory_reserve_bytes,
            disk_bytes,
            disk_entries,
            disk_range_bytes,
            disk_range_entries,
            adaptive,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test_bounds(
        memory_bytes: usize,
        memory_entries: usize,
        disk_bytes: usize,
        disk_entries: usize,
    ) -> Self {
        Self {
            memory_bytes,
            memory_entries,
            memory_range_bytes: memory_bytes,
            memory_range_entries: memory_entries,
            memory_reserve_bytes: memory_bytes * 15 / 100,
            disk_bytes,
            disk_entries,
            disk_range_bytes: disk_bytes,
            disk_range_entries: disk_entries,
            adaptive: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(total_gib: u64, avail_gib: u64) -> SystemMemoryInfo {
        SystemMemoryInfo {
            total_bytes: total_gib * GIB,
            available_bytes: avail_gib * GIB,
        }
    }

    fn disk(total_gib: u64, avail_gib: u64) -> DiskSpaceInfo {
        DiskSpaceInfo {
            total_bytes: total_gib * GIB,
            available_bytes: avail_gib * GIB,
        }
    }

    #[test]
    fn scales_ram_and_enforces_hard_256_mib_cap_and_low_memory_clamp() {
        let b4 = CacheBudgets::from_system(Some(mem(4, 2)), None);
        assert!(b4.adaptive);
        assert_eq!(b4.memory_bytes, 64 * MIB);
        assert_eq!(b4.memory_reserve_bytes, 64 * MIB * 15 / 100);

        let b8 = CacheBudgets::from_system(Some(mem(8, 4)), None);
        assert_eq!(b8.memory_bytes, 128 * MIB);

        let b16 = CacheBudgets::from_system(Some(mem(16, 8)), None);
        assert_eq!(b16.memory_bytes, 192 * MIB);

        let b32 = CacheBudgets::from_system(Some(mem(32, 16)), None);
        assert_eq!(b32.memory_bytes, 256 * MIB);

        let b128 = CacheBudgets::from_system(Some(mem(128, 100)), None);
        assert_eq!(b128.memory_bytes, MAX_MEMORY_BYTES);
        assert_eq!(b128.memory_entries, 6_144);

        // High total RAM under severe memory pressure (only 1 GiB free -> 64 MiB cap)
        let pressured = CacheBudgets::from_system(Some(mem(32, 1)), None);
        assert_eq!(pressured.memory_bytes, 64 * MIB);

        // Very low total RAM (2 GiB, 512 MiB free)
        let low = CacheBudgets::from_system(
            Some(SystemMemoryInfo {
                total_bytes: 2 * GIB,
                available_bytes: 512 * 1024 * 1024,
            }),
            None,
        );
        assert_eq!(low.memory_bytes, MIN_MEMORY_BYTES);
    }

    #[test]
    fn scales_disk_and_enforces_2_gib_cap_and_entry_headroom() {
        let tiny = CacheBudgets::from_system(
            None,
            Some(DiskSpaceInfo {
                total_bytes: 10 * GIB,
                available_bytes: 500 * 1024 * 1024,
            }),
        );
        assert_eq!(tiny.disk_bytes, 64 * MIB);
        assert!(tiny.disk_entries >= 4_096);

        let small = CacheBudgets::from_system(None, Some(disk(64, 2)));
        assert_eq!(small.disk_bytes, 256 * MIB);
        assert_eq!(small.disk_entries, 8_192);

        let mid10 = CacheBudgets::from_system(None, Some(disk(256, 10)));
        assert_eq!(mid10.disk_bytes, 512 * MIB);
        assert_eq!(mid10.disk_entries, 16_384);

        let mid50 = CacheBudgets::from_system(None, Some(disk(512, 50)));
        assert_eq!(mid50.disk_bytes, 1024 * MIB);
        assert_eq!(mid50.disk_entries, 32_768);

        let large = CacheBudgets::from_system(None, Some(disk(2000, 500)));
        assert_eq!(large.disk_bytes, MAX_DISK_BYTES);
        assert_eq!(large.disk_entries, 65_536);

        let fallback = CacheBudgets::from_system(None, None);
        assert!(!fallback.adaptive);
        assert_eq!(fallback.memory_bytes, DEFAULT_MEMORY_BYTES);
        assert_eq!(fallback.disk_bytes, DEFAULT_DISK_BYTES);
    }
}

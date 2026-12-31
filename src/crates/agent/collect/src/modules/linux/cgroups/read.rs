// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of one cgroup, and what was last read from them.
//!
//! Files are opened for each read: kept open, each would hold some 9 KiB of kernel memory, which is 180 MiB for a few
//! thousand cgroups, and as many descriptors.

use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use crate::{Separators, decimal, number};

use super::record::{Cgroup, Hierarchy, directory};

/// The words of the files of cgroups.
const WORDS: Separators = Separators::new("=|");
const PRESSURE_WORDS: Separators = Separators::new("=");
/// As much as the kernel needs for one number.
const NUMBER_SIZE: usize = 30;

/// The memory that all reads share, and whether one of them failed.
#[derive(Default)]
pub(super) struct Reader {
    buffer: Vec<u8>,
    /// A file that must be there could not be read: its cgroup is probably gone.
    pub failed: bool,
}

impl Reader {
    fn fill(&mut self, path: &Path) -> io::Result<(File, usize)> {
        let mut file = File::open(path)?;
        let mut size = 0;
        loop {
            if size == self.buffer.len() {
                self.buffer.resize((size * 2).max(4096), 0);
            }
            let Some(room) = self.buffer.get_mut(size..) else {
                return Ok((file, size));
            };
            match file.read(room) {
                Ok(0) => return Ok((file, size)),
                Ok(count) => size += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn text(&mut self, size: usize) -> &str {
        let bytes = self.buffer.get(..size).unwrap_or_default();
        match std::str::from_utf8(bytes) {
            Ok(text) => text,
            // what is after the bad byte is not numbers either
            Err(error) => std::str::from_utf8(bytes.get(..error.valid_up_to()).unwrap_or_default())
                .unwrap_or_default(),
        }
    }

    /// The whole file. A failure is remembered.
    fn whole(&mut self, path: Option<&PathBuf>) -> Option<&str> {
        match self.fill(path?) {
            Ok((_, size)) => Some(self.text(size)),
            Err(_) => {
                self.failed = true;
                None
            }
        }
    }

    /// The start of a small file.
    fn start(&mut self, path: &Path, most: usize) -> Option<&str> {
        let mut file = File::open(path).ok()?;
        if self.buffer.len() < most {
            self.buffer.resize(most, 0);
        }
        let size = file.read(self.buffer.get_mut(..most)?).ok()?;
        Some(self.text(size))
    }

    fn number(&mut self, path: &Path) -> Option<u64> {
        self.start(path, NUMBER_SIZE).map(number)
    }
}

/// Where the files of one cgroup are; None for what it does not have.
#[derive(Debug, Default)]
pub(super) struct Files {
    cpu: Option<PathBuf>,
    /// Only of version 1; version 2 has it in the file of `cpu`.
    throttling: Option<PathBuf>,
    shares: Option<PathBuf>,
    cpuset: Option<PathBuf>,
    period: Option<PathBuf>,
    /// Of version 2 it has the period too.
    quota: Option<PathBuf>,
    usage: Option<PathBuf>,
    swap: Option<PathBuf>,
    memory_limit: Option<PathBuf>,
    memory_stat: Option<PathBuf>,
    failures: Option<PathBuf>,
    /// As [`Sample::io`]; of version 2 only the first, `io.stat`, with bytes and operations.
    io: [Option<PathBuf>; 6],
    pids: Option<PathBuf>,
    /// As [`Sample::pressure`].
    pressure: [Option<PathBuf>; 4],
}

fn existing(path: PathBuf) -> Option<PathBuf> {
    path.metadata().is_ok().then_some(path)
}

impl Files {
    /// Looks once which files are there. Services and hosts outside Kubernetes have charts for fewer of them.
    pub fn find(hierarchy: &Hierarchy, cgroup: &Cgroup, in_kubernetes: bool) -> Self {
        let mut files = Self::default();
        let shares = in_kubernetes && !cgroup.service;
        match hierarchy {
            Hierarchy::Unified(None) => {}
            Hierarchy::Unified(Some(base)) => {
                let at = directory(base, &cgroup.id);
                let file = |name: &str| existing(at.join(name));
                files.cpu = file("cpu.stat");
                if files.cpu.is_some() && !cgroup.service {
                    files.quota = file("cpu.max");
                }
                files.shares = shares.then(|| file("cpu.weight")).flatten();
                files.usage = file("memory.current");
                if files.usage.is_some() && !cgroup.service {
                    files.memory_limit = Some(at.join("memory.max"));
                }
                files.swap = file("memory.swap.current");
                files.memory_stat = file("memory.stat");
                files.io[0] = file("io.stat");
                files.pids = file("pids.current");
                files.pressure[IO] = file("io.pressure");
                if !cgroup.service {
                    files.pressure[CPU] = file("cpu.pressure");
                    files.pressure[MEMORY] = file("memory.pressure");
                    files.pressure[IRQ] = file("irq.pressure");
                }
            }
            Hierarchy::Legacy {
                cpuacct,
                cpuset,
                blkio,
                memory,
                pids,
            } => {
                if let Some(base) = cpuacct {
                    let at = directory(base, &cgroup.id);
                    files.cpu = existing(at.join("cpuacct.stat"));
                    if !cgroup.service {
                        if files.cpu.is_some() {
                            files.cpuset =
                                existing(directory(cpuset, &cgroup.id).join("cpuset.cpus"));
                            files.period = existing(at.join("cpu.cfs_period_us"));
                            files.quota = existing(at.join("cpu.cfs_quota_us"));
                        }
                        files.throttling = existing(at.join("cpu.stat"));
                        files.shares = shares.then(|| existing(at.join("cpu.shares"))).flatten();
                    }
                }
                if let Some(base) = memory {
                    let at = directory(base, &cgroup.id);
                    let file = |name: &str| existing(at.join(name));
                    files.usage = file("memory.usage_in_bytes");
                    if files.usage.is_some() && !cgroup.service {
                        files.memory_limit = Some(at.join("memory.limit_in_bytes"));
                    }
                    files.swap = file("memory.memsw.usage_in_bytes");
                    files.memory_stat = file("memory.stat");
                    files.failures = file("memory.failcnt");
                }
                if let Some(base) = blkio {
                    let at = directory(base, &cgroup.id);
                    let names = [
                        "blkio.io_service_bytes",
                        "blkio.io_serviced",
                        "blkio.throttle.io_service_bytes",
                        "blkio.throttle.io_serviced",
                        "blkio.io_merged",
                        "blkio.io_queued",
                    ];
                    for (path, name) in files.io.iter_mut().zip(names) {
                        *path = existing(at.join(format!("{name}_recursive")))
                            .or_else(|| existing(at.join(name)));
                    }
                }
                files.pids = existing(directory(pids, &cgroup.id).join("pids.current"));
            }
        }
        files
    }

    /// There is something to compare the use of CPU with.
    pub fn has_cpu_limit(&self) -> bool {
        self.cpuset.is_some() || self.period.is_some() || self.quota.is_some()
    }
}

#[derive(Debug, Default)]
pub(super) struct CpuTime {
    pub updated: bool,
    pub user: u64,
    pub system: u64,
}

#[derive(Debug, Default)]
pub(super) struct Throttling {
    pub updated: bool,
    periods: u64,
    throttled: u64,
    /// Nanoseconds.
    pub time: u64,
    /// Of the periods since the last sample.
    pub percent: u64,
}

impl Throttling {
    /// Takes the keys of `cpu.stat`; `time_key` has the time in units of `time_scale` nanoseconds.
    fn take(&mut self, text: &str, time_key: &str, time_scale: u64) {
        let (periods, throttled) = (self.periods, self.throttled);
        for [key, value] in text.lines().filter_map(|line| WORDS.first(line)) {
            match key {
                "nr_periods" => self.periods = number(value),
                "nr_throttled" => self.throttled = number(value),
                _ if key == time_key => self.time = number(value).wrapping_mul(time_scale),
                _ => {}
            }
        }
        let periods = self.periods.saturating_sub(periods);
        let throttled = self.throttled.saturating_sub(throttled);
        self.percent = if periods == 0 {
            0
        } else {
            (throttled as f64 / periods as f64 * 100.0) as u64
        };
        self.updated = true;
    }
}

/// The keys of `memory.stat` of both versions.
#[derive(Debug, Default)]
pub(super) struct MemoryDetail {
    pub updated: bool,
    pub anon: u64,
    pub kernel_stack: u64,
    pub slab: u64,
    pub sock: u64,
    pub anon_thp: u64,
    pub cache: u64,
    pub rss: u64,
    pub rss_huge: u64,
    /// `file` of version 2.
    pub mapped_file: u64,
    pub writeback: Option<u64>,
    pub dirty: Option<u64>,
    pub swap: Option<u64>,
    pub pgpgin: u64,
    pub pgpgout: u64,
    pub pgfault: u64,
    pub pgmajfault: u64,
    inactive_file: u64,
}

impl MemoryDetail {
    fn take(&mut self, text: &str, unified: bool) {
        // the first line with a key counts
        let mut taken = 0_u32;
        // Version 1 also counts the events of the cgroup alone, without its children. Some kernels (CentOS 7) keep the
        // `total_` lines of these at zero; on others a total is never below its own line.
        let mut own = [0_u64; 4];
        for [key, value] in text.lines().filter_map(|line| WORDS.first(line)) {
            let value = number(value);
            let (bit, to) = match (unified, key) {
                (false, "total_cache") => (0, &mut self.cache),
                (false, "total_rss") => (1, &mut self.rss),
                (false, "total_rss_huge") => (2, &mut self.rss_huge),
                (false, "total_mapped_file") | (true, "file") => (3, &mut self.mapped_file),
                (false, "total_writeback") | (true, "file_writeback") => {
                    (4, self.writeback.get_or_insert(0))
                }
                (false, "total_dirty") | (true, "file_dirty") => (5, self.dirty.get_or_insert(0)),
                (false, "total_swap") => (6, self.swap.get_or_insert(0)),
                (false, "total_pgpgin") => (7, &mut self.pgpgin),
                (false, "total_pgpgout") => (8, &mut self.pgpgout),
                (false, "total_pgfault") | (true, "pgfault") => (9, &mut self.pgfault),
                (false, "total_pgmajfault") | (true, "pgmajfault") => (10, &mut self.pgmajfault),
                (false, "total_inactive_file") | (true, "inactive_file") => {
                    (11, &mut self.inactive_file)
                }
                (true, "anon") => (12, &mut self.anon),
                (true, "kernel_stack") => (13, &mut self.kernel_stack),
                (true, "slab") => (14, &mut self.slab),
                (true, "sock") => (15, &mut self.sock),
                (true, "anon_thp") => (16, &mut self.anon_thp),
                (false, "pgpgin") => (17, &mut own[0]),
                (false, "pgpgout") => (18, &mut own[1]),
                (false, "pgfault") => (19, &mut own[2]),
                (false, "pgmajfault") => (20, &mut own[3]),
                _ => continue,
            };
            if taken & (1 << bit) == 0 {
                taken |= 1 << bit;
                *to = value;
            }
        }
        let events = [
            &mut self.pgpgin,
            &mut self.pgpgout,
            &mut self.pgfault,
            &mut self.pgmajfault,
        ];
        for (total, own) in events.into_iter().zip(own) {
            *total = (*total).max(own);
        }
        self.updated = true;
    }
}

/// One side of a pressure file.
#[derive(Debug, Default)]
pub(super) struct Stall {
    /// The file had the line.
    pub available: bool,
    /// Percent of the last 10, 60 and 300 seconds.
    pub share: [f64; 3],
    /// Milliseconds since the start of the cgroup.
    pub total: u64,
}

pub(super) const CPU: usize = 0;
pub(super) const IO: usize = 1;
pub(super) const MEMORY: usize = 2;
pub(super) const IRQ: usize = 3;
pub(super) const SOME: usize = 0;
pub(super) const FULL: usize = 1;

#[derive(Debug, Default)]
pub(super) struct Pressure {
    pub updated: bool,
    pub sides: [Stall; 2],
}

impl Pressure {
    pub fn side(&self, side: usize) -> Option<&Stall> {
        self.sides
            .get(side)
            .filter(|stall| self.updated && stall.available)
    }

    fn take(&mut self, text: &str) {
        self.sides
            .iter_mut()
            .for_each(|side| side.available = false);
        for line in text.lines() {
            let mut words = PRESSURE_WORDS.words(line);
            let side = match words.next() {
                Some("some") => SOME,
                Some("full") => FULL,
                _ => continue,
            };
            // name and value by turns; a short line has zeros
            let mut values = words.skip(1).step_by(2);
            let mut value = || values.next().unwrap_or_default();
            let Some(stall) = self.sides.get_mut(side) else {
                continue;
            };
            stall.share = [(); 3].map(|()| decimal(value()));
            stall.total = number(value()) / 1000;
            stall.available = true;
        }
        self.updated = self.sides.iter().any(|side| side.available);
    }

    /// Only the line `some`, and only with a whole total: a missing one must not count as a counter at zero.
    fn take_strict(&mut self, text: &str) -> bool {
        self.sides
            .iter_mut()
            .for_each(|side| side.available = false);
        let total = text.lines().find_map(|line| {
            let mut words = PRESSURE_WORDS.words(line);
            if words.next() != Some("some") || words.nth(6) != Some("total") {
                return None;
            }
            let value = words.next()?;
            let digits = value.bytes().all(|byte| byte.is_ascii_digit());
            digits.then(|| value.parse::<u64>().ok()).flatten()
        });
        let [some, _] = &mut self.sides;
        if let Some(total) = total {
            some.total = total / 1000;
            some.available = true;
        }
        self.updated = some.available;
        self.updated
    }
}

/// What a service tells apart a new counter of pressure with.
#[derive(Debug, Default)]
pub(super) struct Source {
    inode: u64,
    /// The file is another one than at the last sample.
    pub replaced: bool,
}

/// The last values of one cgroup. What a failed read leaves behind stays, and is marked as not updated.
#[derive(Debug, Default)]
pub(super) struct Values {
    pub cpu: CpuTime,
    pub throttling: Throttling,
    pub shares: Option<u64>,
    /// Without the inactive file cache, when the details are known.
    pub usage: Option<u64>,
    /// Version 1: of memory and swap together.
    swap_file: u64,
    pub failures: Option<u64>,
    pub detail: MemoryDetail,
    /// Read and write of: bytes, operations, throttled bytes, throttled operations, merged, queued.
    pub io: [Option<[u64; 2]>; 6],
    pub pids: Option<u64>,
    pub pressure: [Pressure; 4],
    pub service_io: Source,
}

impl Values {
    /// Swap in bytes. Without a file to read it is zero.
    pub fn swap(&self, unified: bool) -> u64 {
        if unified {
            self.swap_file
        } else {
            // the file of version 1 counts memory too
            let memory = self
                .usage
                .unwrap_or_default()
                .saturating_add(self.detail.inactive_file);
            self.swap_file.saturating_sub(memory)
        }
    }

    pub fn read(&mut self, files: &Files, reader: &mut Reader, unified: bool, service: bool) {
        if unified {
            self.read_io_stat(files, reader);
            self.read_cpu_stat(files, reader);
        } else {
            self.read_legacy_cpu(files, reader);
            self.read_blkio(files, reader);
        }
        self.shares = files.shares.as_ref().and_then(|path| {
            let shares = reader.number(path);
            reader.failed |= shares.is_none();
            shares
        });
        for (at, path) in files.pressure.iter().enumerate() {
            self.read_pressure(at, path.as_ref(), reader, service && at == IO);
        }
        self.read_memory(files, reader, unified);
        self.pids = files.pids.as_ref().and_then(|path| reader.number(path));
    }

    fn read_legacy_cpu(&mut self, files: &Files, reader: &mut Reader) {
        let text = reader.whole(files.cpu.as_ref());
        self.cpu.updated = text.is_some();
        for [key, value] in text
            .unwrap_or_default()
            .lines()
            .filter_map(|line| WORDS.first(line))
        {
            match key {
                "user" => self.cpu.user = number(value),
                "system" => self.cpu.system = number(value),
                _ => {}
            }
        }
        self.throttling.updated = false;
        if let Some(text) = reader.whole(files.throttling.as_ref())
            && text.split('\n').count() >= 3
        {
            self.throttling.take(text, "throttled_time", 1);
        }
    }

    fn read_cpu_stat(&mut self, files: &Files, reader: &mut Reader) {
        self.cpu.updated = false;
        self.throttling.updated = false;
        let Some(text) = reader.whole(files.cpu.as_ref()) else {
            return;
        };
        if text.split('\n').count() < 3 {
            return;
        }
        for [key, value] in text.lines().filter_map(|line| WORDS.first(line)) {
            match key {
                "user_usec" => self.cpu.user = number(value),
                "system_usec" => self.cpu.system = number(value),
                _ => {}
            }
        }
        self.cpu.updated = true;
        self.throttling.take(text, "throttled_usec", 1000);
    }

    fn read_blkio(&mut self, files: &Files, reader: &mut Reader) {
        for (path, io) in files.io.iter().zip(&mut self.io) {
            *io = reader.whole(path.as_ref()).map(|text| {
                let mut sums = [0_u64; 2];
                for line in text.lines() {
                    let mut words = WORDS.words(line).skip(1);
                    let at = match words.next() {
                        Some("Read") => 0,
                        Some("Write") => 1,
                        _ => continue,
                    };
                    if let Some(sum) = sums.get_mut(at) {
                        *sum = sum.wrapping_add(words.next().map_or(0, number));
                    }
                }
                sums
            });
        }
    }

    /// A line is a device and then names and values by turns, always in the same order.
    fn read_io_stat(&mut self, files: &Files, reader: &mut Reader) {
        let [path, ..] = &files.io;
        let sums = reader.whole(path.as_ref()).map(|text| {
            let mut sums = [[0_u64; 2]; 2];
            for line in text.lines() {
                let mut values = WORDS.words(line).skip(2).step_by(2);
                for sum in sums.as_flattened_mut() {
                    *sum = sum.wrapping_add(values.next().map_or(0, number));
                }
            }
            sums
        });
        let [bytes, operations, ..] = &mut self.io;
        *bytes = sums.map(|[bytes, _]| bytes);
        *operations = sums.map(|[_, operations]| operations);
    }

    fn read_pressure(
        &mut self,
        at: usize,
        path: Option<&PathBuf>,
        reader: &mut Reader,
        strict: bool,
    ) {
        let Some(pressure) = self.pressure.get_mut(at) else {
            return;
        };
        pressure.updated = false;
        let Some(path) = path else {
            return;
        };
        let Ok((file, size)) = reader.fill(path) else {
            reader.failed = true;
            return;
        };
        let text = reader.text(size);
        if !strict {
            pressure.take(text);
        } else if pressure.take_strict(text) {
            // the path of a service may name a new cgroup from one sample to the next
            let inode = file.metadata().map_or(0, |about| about.ino());
            self.service_io.replaced = self.service_io.inode != inode;
            self.service_io.inode = inode;
        }
    }

    fn read_memory(&mut self, files: &Files, reader: &mut Reader, unified: bool) {
        self.detail.updated = false;
        if let Some(text) = reader.whole(files.memory_stat.as_ref()) {
            self.detail.take(text, unified);
        }
        self.usage = files.usage.as_ref().and_then(|path| reader.number(path));
        if self.detail.updated {
            let inactive = self.detail.inactive_file;
            self.usage = self.usage.map(|usage| usage.saturating_sub(inactive));
        }
        let swap = files.swap.as_ref().and_then(|path| reader.number(path));
        self.swap_file = swap.unwrap_or_default();
        self.failures = files.failures.as_ref().and_then(|path| reader.number(path));
    }
}

/// The limits, which are read only while there is use to compare with them. A file that cannot be read any more is left
/// alone for good.
#[derive(Debug, Default)]
pub(super) struct Limits {
    pub cpus: u64,
    period: u64,
    quota: u64,
    pub memory: u64,
}

/// The CPUs of a list as `0-3,7`; None for an empty or wrong one.
fn cpuset_cpus(list: &str) -> Option<u64> {
    let mut count = 0_u64;
    for part in list.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (number(first), number(last));
        count = count.saturating_add(last.checked_sub(first)?.saturating_add(1));
    }
    (count > 0).then_some(count)
}

/// Reads with `read`, and forgets the path when it gives nothing.
fn refresh<T>(path: &mut Option<PathBuf>, read: impl FnOnce(&Path) -> Option<T>, to: &mut T) {
    let Some(at) = path else { return };
    match read(at) {
        Some(value) => *to = value,
        None => {
            tracing::error!(
                "cannot read '{}' any more; its limit is not updated",
                at.display()
            );
            *path = None;
        }
    }
}

impl Limits {
    /// The most CPU the cgroup may use, in percent of one. Zero when it cannot be told.
    pub fn cpu(
        &mut self,
        files: &mut Files,
        reader: &mut Reader,
        unified: bool,
        system_cpus: u64,
    ) -> f64 {
        if unified {
            let mut read = None;
            refresh(
                &mut files.quota,
                |path| {
                    let text = reader.start(path, 100)?;
                    // `max` is not a number, so it is no quota
                    let mut words = WORDS.words(text.lines().next().unwrap_or_default());
                    let quota = words.next().map_or(0, number);
                    let period = words.next().map_or(0, number);
                    Some(Some((quota, period)))
                },
                &mut read,
            );
            if let Some((quota, period)) = read {
                (self.quota, self.period, self.cpus) = (quota, period, system_cpus);
            }
            if files.quota.is_none() {
                return 0.0;
            }
        } else {
            let most = 101 + 6 * usize::try_from(system_cpus).unwrap_or(1);
            refresh(
                &mut files.cpuset,
                |path| reader.start(path, most).and_then(cpuset_cpus),
                &mut self.cpus,
            );
            refresh(
                &mut files.period,
                |path| reader.number(path),
                &mut self.period,
            );
            refresh(
                &mut files.quota,
                |path| reader.number(path),
                &mut self.quota,
            );
            if files.cpuset.is_none() && (files.period.is_none() || files.quota.is_none()) {
                return 0.0;
            }
        }
        // no quota in version 1 is -1, which reads as zero
        let allowed = if self.quota > 0 {
            self.quota as f64 / self.period as f64
        } else {
            0.0
        };
        if allowed > 0.0 && allowed < self.cpus as f64 {
            allowed * 100.0
        } else {
            self.cpus as f64 * 100.0
        }
    }

    /// The limit of memory in bytes, `u64::MAX` for none. False when there is no file to read it from.
    pub fn memory(&mut self, files: &mut Files, reader: &mut Reader) -> bool {
        refresh(
            &mut files.memory_limit,
            |path| {
                let text = reader.start(path, 31)?;
                Some(if text == "max\n" {
                    u64::MAX
                } else {
                    number(text)
                })
            },
            &mut self.memory,
        );
        files.memory_limit.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_cpus() {
        assert_eq!(cpuset_cpus("0-3\n"), Some(4));
        assert_eq!(cpuset_cpus("0,2-3,7\n"), Some(4));
        assert_eq!(cpuset_cpus("5"), Some(1));
        assert_eq!(cpuset_cpus("\n"), None);
        assert_eq!(cpuset_cpus("3-1\n"), None);
    }

    #[test]
    fn pressure_lines() {
        let mut pressure = Pressure::default();
        pressure.take("some avg10=1.50 avg60=2.00 avg300=3.00 total=5000\nfull avg10=4.00\n");
        let some = pressure.side(SOME).map(|s| (s.share, s.total));
        assert_eq!(some, Some(([1.5, 2.0, 3.0], 5)));
        let full = pressure.side(FULL).map(|s| (s.share, s.total));
        assert_eq!(full, Some(([4.0, 0.0, 0.0], 0)));
        pressure.take("");
        assert!(pressure.side(SOME).is_none());
    }

    #[test]
    fn a_service_needs_the_whole_total() {
        let mut pressure = Pressure::default();
        let line = "some avg10=0.00 avg60=0.00 avg300=0.00 total=7000\n";
        assert!(pressure.take_strict(line));
        assert_eq!(pressure.side(SOME).map(|s| s.total), Some(7));
        for bad in [
            "some avg10=0.00 avg60=0.00 avg300=0.00\n",
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=\n",
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=12x\n",
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=99999999999999999999\n",
            "full avg10=0.00 avg60=0.00 avg300=0.00 total=1\n",
        ] {
            assert!(!pressure.take_strict(bad), "{bad}");
        }
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Files that are written, read, removed, synced, opened and created, and the calls of these that fail. The programs run at the functions of
//! the kernel's virtual file system (`vfs_write`, `vfs_read`, `vfs_open` and so on), through which all file systems are used.
//!
//! What the charts call bytes is not a number of bytes: for each call the programs of the kernel add the logarithm (base 2) of its size, 6
//! for 100 bytes. It grows with the work that is done, but says little about its amount.

mod apps;
mod groups;
mod host;

use nd_plugin::{Env, Failure, Module};

use super::counted::Counted;
use crate::{
    Shared,
    core::{self, Way},
    owners::Defs,
    points::Point,
    process_rows::{Field, Layout},
    programs::{ProcessMaps, Subject},
};

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let errors = env.shared().module("vfs")?.settings.errors;
    table(errors).start(env, "vfs")
}

/// Which programs are attached depends on whether errors are counted, so there is a table for each case.
fn table(errors: bool) -> &'static Vfs {
    if errors { &CALLS_AND_ERRORS } else { &CALLS }
}

/// Counters of the host, words of a row, counters of a process.
type Vfs = Counted<20, 34, 20>;

static CALLS: Vfs = vfs(&calls);
static CALLS_AND_ERRORS: Vfs = vfs(&calls_and_errors);

fn calls(way: Way) -> Vec<Point<'static>> {
    core::vfs(way, false)
}

fn calls_and_errors(way: Way) -> Vec<Point<'static>> {
    core::vfs(way, true)
}

/// Where the counters of the host are in their map: for each function its calls, its errors and, for the first four, its bytes.
mod total {
    pub const WRITE: usize = 0;
    pub const WRITEV: usize = 3;
    pub const READ: usize = 6;
    pub const READV: usize = 9;
    pub const UNLINK: usize = 12;
    pub const FSYNC: usize = 14;
    pub const OPEN: usize = 16;
    pub const CREATE: usize = 18;
    /// Added to one of the above.
    pub const ERRORS: usize = 1;
    pub const BYTES: usize = 2;
}

/// Where the counters of a process are, after [`LAYOUT`] has taken them from its row.
mod row {
    pub const WRITE: usize = 0;
    pub const WRITEV: usize = 1;
    pub const READ: usize = 2;
    pub const READV: usize = 3;
    pub const UNLINK: usize = 4;
    pub const FSYNC: usize = 5;
    pub const OPEN: usize = 6;
    pub const CREATE: usize = 7;
    /// Added to one of the first four.
    pub const BYTES: usize = 8;
    /// Added to one of the functions.
    pub const ERRORS: usize = 12;
}

/// `struct netdata_vfs_stat_t` of the programs.
const LAYOUT: Layout<34, 20> = Layout {
    name: 5,
    counters: [
        // calls
        Field::Word(9),
        Field::Word(10),
        Field::Word(11),
        Field::Word(12),
        Field::Word(13),
        Field::Word(14),
        Field::Word(15),
        Field::Word(16),
        // bytes; in the row `readv` is before `read`
        Field::Long(18),
        Field::Long(20),
        Field::Long(24),
        Field::Long(22),
        // errors
        Field::Word(26),
        Field::Word(27),
        Field::Word(28),
        Field::Word(29),
        Field::Word(30),
        Field::Word(31),
        Field::Word(32),
        Field::Word(33),
    ],
};

const fn vfs(points: &'static (dyn Fn(Way) -> Vec<Point<'static>> + Sync)) -> Vfs {
    Counted {
        subject: Subject {
            legacy: "vfs",
            legacy_extras: &[],
            core: "vfs",
            points,
            processes: Some(ProcessMaps {
                rows: "tbl_vfs_pid",
                control: "vfs_ctrl",
            }),
        },
        totals: "tbl_vfs_stats",
        layout: LAYOUT,
        host: host::CALLS,
        defs: Defs {
            app: apps::CALLS,
            cgroup: groups::CGROUP_CALLS,
            service: groups::SERVICE_CALLS,
        },
        host_errors: host::ERRORS,
        defs_errors: Defs {
            app: apps::ERRORS,
            cgroup: groups::CGROUP_ERRORS,
            service: groups::SERVICE_ERRORS,
        },
    }
}

/// Two functions that do the same for the user are one dimension.
fn sum(one: u64, other: u64) -> nd_plugin::Value {
    one.wrapping_add(other).into()
}

#[cfg(test)]
mod tests {
    use nd_plugin::Rig;

    use super::*;
    use crate::{
        config::Settings,
        modules::counted::fixture::Numbers,
        test_host::{TestHost, settings},
    };

    fn rig(host: &TestHost, numbers: &Numbers<20, 20>, errors: bool) -> Rig {
        host.rig(|env| table(errors).with_source(env, "vfs", Box::new(numbers.clone())))
    }

    /// Each counter has the number of its place.
    fn numbered() -> [u64; 20] {
        std::array::from_fn(|at| at as u64 + 1)
    }

    fn values(rig: &Rig, chart: &str, dimensions: &[&str]) -> Vec<i64> {
        let chart = rig.recorder.chart(chart).unwrap();
        dimensions
            .iter()
            .map(|dimension| chart.value(dimension).unwrap())
            .collect()
    }

    #[test]
    fn a_row_of_the_kernel() {
        let mut words: [u32; 34] = std::array::from_fn(|at| at as u32);
        words[5] = u32::from_ne_bytes(*b"sqld");
        words[6..9].fill(0);
        // the lower halves of the numbers of 64 bits
        for at in [19, 21, 23, 25] {
            words[at] = 0;
        }
        let row = LAYOUT.read(&[words]);
        assert_eq!(&row.name[..5], b"sqld\0");
        assert_eq!(row.counts[..8], [9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(row.counts[8..12], [18, 20, 24, 22]);
        assert_eq!(row.counts[12..], [26, 27, 28, 29, 30, 31, 32, 33]);
    }

    #[test]
    fn the_host() {
        let host = TestHost::new("vfs", settings(), "");
        let numbers = Numbers::new();
        numbers.set_totals(numbered());
        let mut rig = rig(&host, &numbers, false);
        rig.collect().unwrap();
        let io = ["vfs_read", "vfs_write"];
        assert_eq!(
            values(&rig, "filesystem.vfs_deleted_objects", &["vfs_unlink"]),
            [13]
        );
        assert_eq!(values(&rig, "filesystem.vfs_io", &io), [7 + 10, 1 + 4]);
        assert_eq!(
            values(&rig, "filesystem.vfs_io_bytes", &io),
            [9 + 12, 3 + 6]
        );
        assert_eq!(values(&rig, "filesystem.vfs_fsync", &["vfs_fsync"]), [15]);
        assert_eq!(values(&rig, "filesystem.vfs_open", &["vfs_open"]), [17]);
        assert_eq!(values(&rig, "filesystem.vfs_create", &["vfs_create"]), [19]);
        assert!(rig.recorder.chart("filesystem.vfs_io_error").is_none());
        assert!(rig.recorder.chart("filesystem.vfs_open_error").is_none());
    }

    #[test]
    fn applications_cgroups_and_services_with_errors() {
        let settings = Settings {
            errors: true,
            ..settings()
        };
        let host = TestHost::new("vfs", settings, "sql: sqld\n");
        host.begin(10, "sqld");
        host.begin(11, "sshd");
        host.set_cgroups(&[("cgroup_web", &[10]), ("systemd_ssh", &[11])]);
        let numbers = Numbers::new();
        numbers.set_totals(numbered());
        numbers.set_row(10, "sqld", numbered());
        numbers.set_row(11, "sshd", numbered());
        let mut rig = rig(&host, &numbers, true);
        rig.collect().unwrap();

        let io = ["vfs_read", "vfs_write"];
        assert_eq!(
            values(&rig, "filesystem.vfs_io_error", &io),
            [8 + 11, 2 + 5]
        );
        assert_eq!(
            values(&rig, "filesystem.vfs_create_error", &["vfs_create"]),
            [20]
        );

        for (chart, value) in [
            ("unlink", 5),
            ("write", 1 + 2),
            ("write_error", 13 + 14),
            ("read", 3 + 4),
            ("read_error", 15 + 16),
            ("fsync", 6),
            ("fsync_error", 18),
            ("open", 7),
            ("open_error", 19),
            ("create", 8),
            ("create_error", 20),
        ] {
            let id = format!("app.sql_ebpf_call_vfs_{chart}");
            assert_eq!(values(&rig, &id, &["calls"]), [value], "{chart}");
        }
        let bytes = "app.sql_ebpf_call_vfs_write_bytes";
        assert_eq!(values(&rig, bytes, &["writes"]), [9 + 10]);
        let bytes = "app.sql_ebpf_call_vfs_read_bytes";
        assert_eq!(values(&rig, bytes, &["reads"]), [11 + 12]);

        let web =
            |chart: &str, dimension| values(&rig, &format!("cgroup_web.{chart}"), &[dimension])[0];
        assert_eq!(web("file_deleted", "vfs_unlink"), 5);
        assert_eq!(web("vfs_write_call", "vfs_write"), 3);
        assert_eq!(web("vfs_write_bytes", "vfs_write"), 19);
        assert_eq!(web("vfs_read_error", "vfs_read"), 31);
        assert_eq!(web("vfs_create_error", "vfs_create"), 20);

        let ssh =
            |chart: &str, dimension| values(&rig, &format!("systemd_ssh.{chart}"), &[dimension])[0];
        assert_eq!(ssh("file_deleted", "calls"), 5);
        assert_eq!(ssh("vfs_read_bytes", "bytes"), 23);
        assert_eq!(ssh("vfs_open_error", "calls"), 19);
    }
}

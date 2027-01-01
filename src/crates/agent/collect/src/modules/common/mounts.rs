// SPDX-License-Identifier: GPL-3.0-or-later
//! Space and inodes of the mounted file systems, on the systems that list them with `getfsstat()`.
//!
//! The list of the mounts comes from the kernel without a question to any of them. Its sizes are old ones, so each mount
//! point is asked for them. On a network file system whose server is gone that call does not return: a helper thread
//! makes it, and only its own mount point has no values meanwhile.

use std::{
    collections::HashSet,
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(target_os = "freebsd")]
use nd_sys::freebsd::disks::Mount;
#[cfg(target_os = "macos")]
use nd_sys::macos::mounts::Mount;

use crate::modules::common::probe::{Ask, Call, Filesystems, MAX_HELPERS, Prober, Sizes, Wait};
use crate::{
    ChartDef, Charts, Cx, Device, Devices, Env, Factor, Failure, Instance, Module, Table, Value,
    dim,
};

/// How long an answer is waited for. A later one is used when it comes.
pub(in crate::modules) const PATIENCE: Duration = Duration::from_secs(1);
const GIB: i32 = 1024 * 1024 * 1024;

/// What one system does with its mounts in another way than another.
pub(in crate::modules) trait Rules {
    /// The name of the call that gives the sizes, for the log.
    const CALL: &'static str;
    /// The table of a mount point that is seen for the first time, of `all` charts as the module's options left them.
    fn table(&self, env: &Env, all: &Table<Sizes>, mount: &Mount) -> Table<Sizes>;
    /// Whether the mount is left out because nobody can write to it: it is full by design.
    fn full_by_design(&self, mount: &Mount) -> bool;
    /// Whether these sizes say anything.
    fn has_values(&self, _: &Sizes) -> bool {
        true
    }
}

/// The free numbers of a file system that is fuller than users may make it are below zero, as `df` shows them.
fn not_below_zero(number: u64) -> u64 {
    u64::try_from(number.cast_signed()).unwrap_or(0)
}

fn block_size(s: &Sizes) -> i32 {
    i32::try_from(s.block_size).unwrap_or(i32::MAX)
}

const fn blocks(
    id: &'static str,
    name: &'static str,
    get: fn(&Sizes) -> Value,
) -> crate::Dim<Sizes> {
    crate::Dim {
        multiplier: Factor::Of(block_size),
        ..dim(id).named(name).scale(1, GIB).absolute(get)
    }
}

/// Of `disk.space`.
const SPACE: &[crate::Dim<Sizes>] = &[
    blocks("avail", "", |s| not_below_zero(s.available).into()),
    blocks("used", "", |s| s.blocks.saturating_sub(s.free).into()),
    blocks("reserved_for_root", "reserved for root", |s| {
        s.free.saturating_sub(not_below_zero(s.available)).into()
    }),
];

/// Of `disk.inodes`.
pub(in crate::modules) const INODES_AVAILABLE: crate::Dim<Sizes> =
    dim("avail").absolute(|s: &Sizes| not_below_zero(s.files_free).into());
pub(in crate::modules) const INODES_USED: crate::Dim<Sizes> =
    dim("used").absolute(|s: &Sizes| s.files.saturating_sub(not_below_zero(s.files_free)).into());

/// The chart of the space. The switch and the option of a device are the system's.
pub(in crate::modules) const SPACE_CHART: ChartDef<Sizes> = ChartDef {
    type_id: "disk_space",
    id: "{}",
    context: "disk.space",
    family: "used space",
    title: "Disk Space Usage",
    units: "GiB",
    priority: 2023,
    dims: SPACE,
    ..ChartDef::STACKED
};

/// The chart of the inodes. The dimensions are the system's too.
pub(in crate::modules) const INODES_CHART: ChartDef<Sizes> = ChartDef {
    type_id: "disk_inodes",
    id: "{}",
    context: "disk.inodes",
    family: "used inodes",
    title: "Disk Files (inodes) Usage",
    units: "inodes",
    priority: 2024,
    ..ChartDef::STACKED
};

struct Point {
    table: Table<Sizes>,
    charts: Charts<Sizes>,
    /// The type of the file system and its block size, which the charts have in labels and factors.
    made_for: Option<(String, u64)>,
    /// A call that was not answered in time. There is never a second one beside it.
    pending: Option<Call<Sizes>>,
    error_shown: bool,
    late_shown: bool,
}

impl Device for Point {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

impl Point {
    fn show(&mut self, cx: &Cx<'_>, mount: &Mount, sizes: &Sizes) {
        let made_for = (mount.filesystem.clone(), sizes.block_size);
        if self.made_for.as_ref() != Some(&made_for) {
            self.charts.obsolete();
            self.charts = self.table.charts(instance(mount));
            self.made_for = Some(made_for);
        }
        self.charts.update(cx, sizes);
    }

    fn answered<R: Rules>(&mut self, rules: &R, cx: &Cx<'_>, mount: &Mount, answer: Wait<Sizes>) {
        match answer {
            Wait::Done(Ok(sizes), _) => {
                self.error_shown = false;
                if rules.has_values(&sizes) {
                    self.show(cx, mount, &sizes);
                }
            }
            Wait::Done(Err(error), _) => {
                if !std::mem::replace(&mut self.error_shown, true) {
                    let point = mount.point.display();
                    let call = R::CALL;
                    tracing::error!("cannot {call}() mount point '{point}': {error}");
                }
            }
            Wait::Late(call) => {
                self.pending = Some(call);
                if !std::mem::replace(&mut self.late_shown, true) {
                    let point = mount.point.display();
                    tracing::error!(
                        "mount point '{point}' is slow to answer; it is charted when it does"
                    );
                }
            }
            Wait::Unasked => {}
        }
    }
}

fn instance(mount: &Mount) -> Instance {
    let point = mount.point.to_string_lossy();
    Instance::new(point.as_ref())
        .label("mount_point", point.as_ref())
        .label("filesystem", &mount.filesystem)
}

/// The module: the charts of each mount point.
pub(in crate::modules) struct Mounts<R> {
    env: Env,
    rules: R,
    table: Table<Sizes>,
    points: Devices<PathBuf, Point>,
    prober: Prober<dyn Filesystems>,
    patience: Duration,
    list: fn() -> io::Result<Vec<Mount>>,
}

impl<R: Rules> Mounts<R> {
    pub fn new(
        env: &Env,
        rules: R,
        table: Table<Sizes>,
        filesystems: Arc<dyn Filesystems>,
        patience: Duration,
        list: fn() -> io::Result<Vec<Mount>>,
    ) -> Self {
        Self {
            rules,
            table,
            points: Devices::default(),
            prober: Prober::new(filesystems, env.stop().clone(), MAX_HELPERS),
            patience,
            list,
            env: env.clone(),
        }
    }
}

/// What is mounted over something hides it: the last mount of each point.
fn visible(mut all: Vec<Mount>) -> Vec<Mount> {
    let mut seen = HashSet::new();
    all.reverse();
    all.retain(|mount| seen.insert(mount.point.clone()));
    all.reverse();
    all
}

impl<R: Rules> Module for Mounts<R> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mounted = visible((self.list)()?);
        let Self {
            env,
            rules,
            table,
            points,
            prober,
            patience,
            ..
        } = self;
        points.scan(|scan| {
            for mount in &mounted {
                let new = || {
                    let table = rules.table(env, table, mount);
                    Point {
                        charts: table.charts(instance(mount)),
                        table,
                        made_for: None,
                        pending: None,
                        error_shown: false,
                        late_shown: false,
                    }
                };
                let point = scan.visit(&mount.point, new);
                if point.table.is_all_off() {
                    continue;
                }
                let answer = match point.pending.take() {
                    Some(call) => call.wait(Instant::now()),
                    // one that has its charts keeps them
                    None if point.made_for.is_none() && rules.full_by_design(mount) => continue,
                    None => {
                        let ask: Ask<dyn Filesystems, Sizes> = |fs, path| fs.sizes(path);
                        match prober.call(&mount.point, ask) {
                            Some(call) => call.wait(Instant::now() + *patience),
                            None => Wait::Unasked,
                        }
                    }
                };
                point.answered(rules, cx, mount, answer);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_mount_of_a_point_is_seen() {
        let mount = |point: &str, filesystem: &str| Mount {
            point: point.into(),
            filesystem: filesystem.to_owned(),
            read_only: false,
            root: false,
        };
        let all = vec![mount("/a", "ufs"), mount("/", "zfs"), mount("/a", "tmpfs")];
        let types: Vec<String> = visible(all).into_iter().map(|m| m.filesystem).collect();
        assert_eq!(types, ["zfs", "tmpfs"]);
    }
}

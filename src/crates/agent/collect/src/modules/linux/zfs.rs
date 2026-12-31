// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/spl/kstat/zfs/arcstats`: the cache of ZFS. The states of the pools are not here: the go.d collector has them.

use std::{fs, path::PathBuf, sync::Arc};

use super::{
    super::common::zfs::{Arcstats, CHARTS, KEYS},
    proc_module,
};
use crate::{
    Charts, Cx, Env, Failure, Instance, KeptFile, Keys, Module, ModuleDef, Separators, Setup, Start,
};

pub(super) const MODULE: ModuleDef = proc_module(
    "/proc/spl/kstat/zfs/arcstats",
    "zfs_arcstats",
    Start::Module(start),
);

struct Zfs {
    setup: Arc<Setup>,
    file: KeptFile,
    pools: PathBuf,
    /// Nothing is shown until there was a pool once.
    had_pool: bool,
    keys: Keys<Arcstats>,
    /// A key that the file no longer has keeps its value.
    stats: Arcstats,
    charts: Charts<Arcstats>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("filename to monitor", "/proc/spl/kstat/zfs/arcstats");
    let file = KeptFile::open(path)?;
    // without the file the C daemon does not show this option
    let pools = env.path("directory to monitor", "/proc/spl/kstat/zfs");
    Ok(Box::new(Zfs {
        setup: env.setup.clone(),
        file,
        pools,
        had_pool: false,
        keys: Keys::new(KEYS),
        stats: Arcstats::default(),
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

impl Module for Zfs {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        const WORDS: Separators = Separators::new(":");
        if !self.had_pool {
            let entries = fs::read_dir(&self.pools)
                .map_err(|error| Failure::disable(format!("{}: {error}", self.pools.display())))?;
            self.had_pool = entries.flatten().any(|entry| {
                entry
                    .file_type()
                    .is_ok_and(|t| t.is_dir() || t.is_symlink())
            });
            if !self.had_pool {
                return Ok(());
            }
        }

        // name, type, value
        let text = self.file.read()?;
        let pairs = text
            .lines()
            .filter_map(|line| WORDS.first::<3>(line).map(|[key, _, value]| (key, value)));
        self.stats.l2 = pairs.clone().any(|(key, _)| key.starts_with("l2_"));
        if self.keys.read(&mut self.stats, pairs) == 0 {
            return Err(Failure::Skip("arcstats has no known keys".into()));
        }
        let shrinkable = self.stats.size.saturating_sub(self.stats.c_min);
        self.setup.shared.zfs_shrinkable.set(shrinkable);
        self.charts.update(cx, &self.stats);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(text: &str) -> [u64; 2] {
        let mut stats = Arcstats::default();
        let pairs = text.lines().filter_map(|line| {
            let [key, _, value] = Separators::SPACE.first(line)?;
            Some((key, value))
        });
        Keys::new(KEYS).read(&mut stats, pairs);
        [stats.mru_size(), stats.mfu_size()]
    }

    #[test]
    fn the_recent_part_of_old_and_new_files() {
        // OpenZFS 2.1: `p` is a size
        assert_eq!(parts("p 4 300\nc 4 1000\nsize 4 1200\n"), [300, 900]);
        // OpenZFS 2.2 at its start: a quarter for metadata, half of each part for what was used recently
        let new = "meta 4 1073741824\npd 4 2147483648\npm 4 2147483648\nc 4 1000\nsize 4 800\n";
        assert_eq!(parts(new), [500, 500]);
        // all of the data recent, none of the metadata
        let data = "meta 4 1073741824\npd 4 4294967296\npm 4 0\nc 4 1000\nsize 4 1000\n";
        assert_eq!(parts(data), [750, 250]);
    }
}

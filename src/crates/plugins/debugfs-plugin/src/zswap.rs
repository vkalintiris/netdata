// SPDX-License-Identifier: GPL-3.0-or-later
//! The compressed cache for swapped pages, from the counters in debugfs.
//!
//! Which counters there are depends on the kernel: `duplicate_entry` and `same_filled_pages` are gone from new ones. A counter
//! that cannot be read at the start gets no chart.

use std::path::PathBuf;

use nd_plugin::{
    ChartDef, Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start, Value, dim, number,
    page_size, read_once,
};

use crate::Shared;

const DIRECTORY: &str = "/sys/kernel/debug/zswap";
const ENABLED: &str = "/sys/module/zswap/parameters/enabled";

pub const MODULE: ModuleDef<Shared> = ModuleDef::new(
    "debugfs.plugin",
    "/sys/kernel/debug/zswap",
    Start::Module(start),
);

/// One reading of the directory. `None`: the file cannot be read.
#[derive(Debug, Default)]
struct Sample {
    page_size: u64,
    pool_total_size: Option<u64>,
    stored_pages: Option<u64>,
    pool_limit_hit: Option<u64>,
    written_back_pages: Option<u64>,
    same_filled_pages: Option<u64>,
    duplicate_entry: Option<u64>,
    reject_compress_poor: Option<u64>,
    reject_kmemcache_fail: Option<u64>,
    reject_alloc_fail: Option<u64>,
    reject_reclaim_fail: Option<u64>,
}

impl Sample {
    fn bytes(&self, pages: Option<u64>) -> Value {
        Value::or_absent(pages.map(|pages| pages.saturating_mul(self.page_size)))
    }

    /// How many times smaller the stored pages are in the pool, in hundredths; 0 for an empty pool.
    fn compression(&self) -> Option<i64> {
        let pool = self.pool_total_size?;
        let raw = self.stored_pages?.saturating_mul(self.page_size);
        Some(if pool == 0 {
            0
        } else {
            (raw as f64 / pool as f64 * 100.0) as i64
        })
    }

    fn is_empty(&self) -> bool {
        [
            self.pool_total_size,
            self.stored_pages,
            self.pool_limit_hit,
            self.written_back_pages,
            self.same_filled_pages,
            self.duplicate_entry,
            self.reject_compress_poor,
            self.reject_kmemcache_fail,
            self.reject_alloc_fail,
            self.reject_reclaim_fail,
        ]
        .iter()
        .all(Option::is_none)
    }
}

/// What the charts have in common. Their contexts are their ids, as the daemon takes them when a plugin gives none.
const LINE: ChartDef<Sample> = ChartDef {
    type_id: "mem",
    family: "zswap",
    ..ChartDef::LINE
};
const AREA: ChartDef<Sample> = ChartDef {
    type_id: "mem",
    family: "zswap",
    ..ChartDef::AREA
};
const STACKED: ChartDef<Sample> = ChartDef {
    type_id: "mem",
    family: "zswap",
    ..ChartDef::STACKED
};

static CHARTS: [ChartDef<Sample>; 8] = [
    ChartDef {
        id: "zswap_pool_compression_ratio",
        title: "Zswap compression ratio",
        units: "ratio",
        priority: 1038,
        dims: &[dim("compression_ratio")
            .scale(1, 100)
            .absolute(|s: &Sample| Value::or_absent(s.compression()))],
        ..LINE
    },
    ChartDef {
        id: "zswap_pool_compressed_size",
        title: "Zswap compressed bytes currently stored",
        units: "bytes",
        priority: 1039,
        dims: &[dim("compressed_size").absolute(|s: &Sample| Value::or_absent(s.pool_total_size))],
        ..AREA
    },
    ChartDef {
        id: "zswap_pool_raw_size",
        title: "Zswap uncompressed bytes currently stored",
        units: "bytes",
        priority: 1040,
        dims: &[dim("uncompressed_size").absolute(|s: &Sample| s.bytes(s.stored_pages))],
        ..AREA
    },
    ChartDef {
        id: "zswap_rejections",
        title: "Zswap rejections",
        units: "rejections/s",
        priority: 1041,
        dims: &[
            dim("compress_poor").incremental(|s: &Sample| Value::or_absent(s.reject_compress_poor)),
            dim("kmemcache_fail")
                .incremental(|s: &Sample| Value::or_absent(s.reject_kmemcache_fail)),
            dim("alloc_fail").incremental(|s: &Sample| Value::or_absent(s.reject_alloc_fail)),
            dim("reclaim_fail").incremental(|s: &Sample| Value::or_absent(s.reject_reclaim_fail)),
        ],
        ..STACKED
    },
    ChartDef {
        id: "zswap_pool_limit_hit",
        title: "Zswap pool limit was reached",
        units: "events/s",
        priority: 1042,
        dims: &[dim("limit").incremental(|s: &Sample| Value::or_absent(s.pool_limit_hit))],
        ..LINE
    },
    ChartDef {
        id: "zswap_written_back_raw_bytes",
        title: "Zswap uncompressed bytes written back when pool limit was reached",
        units: "bytes/s",
        priority: 1043,
        dims: &[dim("written_back").incremental(|s: &Sample| s.bytes(s.written_back_pages))],
        ..AREA
    },
    ChartDef {
        id: "zswap_same_filled_raw_size",
        title: "Zswap same-value filled uncompressed bytes currently stored",
        units: "bytes",
        priority: 1044,
        dims: &[dim("same_filled").absolute(|s: &Sample| s.bytes(s.same_filled_pages))],
        ..AREA
    },
    ChartDef {
        id: "zswap_duplicate_entry",
        title: "Zswap duplicate store was encountered",
        units: "entries/s",
        priority: 1045,
        dims: &[dim("duplicate").incremental(|s: &Sample| Value::or_absent(s.duplicate_entry))],
        ..LINE
    },
];

struct Zswap {
    directory: PathBuf,
    page_size: u64,
    charts: Charts<Sample>,
}

fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let enabled = read_once(&env.host_path(ENABLED));
    if !enabled.is_ok_and(|state| state.trim() == "Y") {
        return Err(Failure::disable("zswap is disabled"));
    }
    Ok(Box::new(Zswap {
        directory: env.host_path(DIRECTORY),
        page_size: page_size(),
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

impl Zswap {
    fn read(&self) -> Sample {
        let value = |name: &str| {
            let text = read_once(&self.directory.join(name)).ok()?;
            Some(number(text.trim()))
        };
        Sample {
            page_size: self.page_size,
            pool_total_size: value("pool_total_size"),
            stored_pages: value("stored_pages"),
            pool_limit_hit: value("pool_limit_hit"),
            written_back_pages: value("written_back_pages"),
            same_filled_pages: value("same_filled_pages"),
            duplicate_entry: value("duplicate_entry"),
            reject_compress_poor: value("reject_compress_poor"),
            reject_kmemcache_fail: value("reject_kmemcache_fail"),
            reject_alloc_fail: value("reject_alloc_fail"),
            reject_reclaim_fail: value("reject_reclaim_fail"),
        }
    }
}

impl Module for Zswap {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let sample = self.read();
        if sample.is_empty() {
            self.charts.obsolete();
            return Err(Failure::disable("no counter of zswap can be read"));
        }
        self.charts.update(cx, &sample);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_plugin::{ChartType, Rig};

    use super::*;

    fn write(host: &Path, path: &str, content: &str) {
        let path = host.join(path.trim_start_matches('/'));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn host(enabled: &str, files: &[(&str, u64)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ENABLED, enabled);
        for (name, value) in files {
            write(
                dir.path(),
                &format!("{DIRECTORY}/{name}"),
                &format!("{value}\n"),
            );
        }
        dir
    }

    #[test]
    fn disabled_zswap_is_not_collected() {
        let dir = host("N\n", &[("stored_pages", 1)]);
        assert!(Rig::start(&MODULE, dir.path(), []).is_err());
    }

    #[test]
    fn charts_for_the_counters_that_the_kernel_has() {
        // a new kernel: no duplicate_entry, no same_filled_pages
        let dir = host(
            "Y\n",
            &[
                ("pool_total_size", 8192),
                ("stored_pages", 5),
                ("pool_limit_hit", 3),
                ("written_back_pages", 2),
                ("reject_compress_poor", 7),
                ("reject_reclaim_fail", 9),
            ],
        );
        let mut rig = Rig::start(&MODULE, dir.path(), []).unwrap();
        rig.collect().unwrap();
        assert_eq!(
            rig.recorder.live(),
            [
                "mem.zswap_pool_compressed_size",
                "mem.zswap_pool_compression_ratio",
                "mem.zswap_pool_limit_hit",
                "mem.zswap_pool_raw_size",
                "mem.zswap_rejections",
                "mem.zswap_written_back_raw_bytes",
            ]
        );
        let page = page_size() as i64;
        let chart = |id: &str| rig.recorder.chart(&format!("mem.zswap_{id}")).unwrap();
        assert_eq!(
            chart("pool_raw_size").value("uncompressed_size"),
            Some(5 * page)
        );
        let ratio = chart("pool_compression_ratio");
        assert_eq!(
            ratio.value("compression_ratio"),
            Some(5 * page * 100 / 8192)
        );
        assert_eq!(ratio.context, "mem.zswap_pool_compression_ratio");
        assert_eq!((ratio.priority, ratio.kind), (1038, ChartType::Line));
        let rejections = chart("rejections");
        assert_eq!(rejections.kind, ChartType::Stacked);
        assert_eq!(rejections.family, "zswap");
        assert_eq!(rejections.module, "/sys/kernel/debug/zswap");
        let ids: Vec<_> = rejections
            .dimensions
            .iter()
            .map(|d| d.id.as_str())
            .collect();
        assert_eq!(ids, ["compress_poor", "reclaim_fail"]);
        assert_eq!(
            chart("written_back_raw_bytes").value("written_back"),
            Some(2 * page)
        );
    }

    #[test]
    fn when_nothing_can_be_read_any_more_the_charts_end() {
        let dir = host("Y\n", &[("pool_limit_hit", 3)]);
        let mut rig = Rig::start(&MODULE, dir.path(), []).unwrap();
        rig.collect().unwrap();
        std::fs::remove_file(dir.path().join("sys/kernel/debug/zswap/pool_limit_hit")).unwrap();
        assert!(matches!(rig.after(1), Err(Failure::Disable(_))));
        assert!(rig.recorder.live().is_empty());
    }
}

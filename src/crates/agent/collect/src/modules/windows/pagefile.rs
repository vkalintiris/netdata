// SPDX-License-Identifier: GPL-3.0-or-later
//! How full each paging file is.

use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::{Collector, Env, ModuleDef, memory::PAGE_SIZE, names, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, dim};

pub(super) const MODULE: ModuleDef = windows_module::<PagingFiles>("PerflibPagingFile");

static OBJECT: Object = Object {
    name: "Paging File",
    // pages in use, and as its base the pages of the file
    counters: &["% Usage"],
};

/// In bytes.
struct Usage {
    free: u64,
    used: u64,
}

impl Usage {
    /// None for what cannot be: nothing is better than a wrong size.
    fn of(file: &Row) -> Option<Self> {
        let sample = file.sample("% Usage")?;
        let (used, size) = (sample.value, sample.base?);
        let page = u64::from(PAGE_SIZE.unsigned_abs());
        (size > 0 && used <= size).then(|| Self {
            free: (size - used) * page,
            used: used * page,
        })
    }
}

static CHARTS: [ChartDef<Usage>; 1] = [ChartDef {
    type_id: "mem",
    id: "pagefile_{}_usage",
    context: "mem.pagefile_usage",
    family: "pagefile",
    title: "Paging file usage",
    units: "bytes",
    priority: 1036,
    dims: &[
        dim("free").absolute(|u: &Usage| u.free.into()),
        dim("used").absolute(|u: &Usage| u.used.into()),
    ],
    ..ChartDef::STACKED
}];

struct PagingFiles {
    query: Query,
    reader: Reader,
    table: Table<Usage>,
    files: Devices<String, Charts<Usage>>,
}

impl Collector for PagingFiles {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&[&OBJECT]),
            reader: Reader::new(&OBJECT),
            table: env.table(&CHARTS),
            files: Devices::default(),
        }))
    }
}

impl Module for PagingFiles {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            query,
            reader,
            table,
            files,
        } = self;
        let snapshot = query.read(cx.tick.uptime)?;
        // Windows drops the object with the last paging file, so without it no file is left
        let rows = reader.read(&snapshot)?.unwrap_or_default();
        files.scan(|files| {
            for row in rows.iter().filter(|row| !row.is_total()) {
                // some machines name the files as the kernel does
                let path = row.name().strip_prefix(r"\??\").unwrap_or(row.name());
                let charts = files.visit(path, || {
                    let id = names::with_hash(path);
                    table.charts(Instance::new(id).sanitized().label("pagefile", path))
                });
                if let Some(usage) = Usage::of(row) {
                    charts.update(cx, &usage);
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::{CounterType, FakeObject};

    use super::*;
    use crate::modules::windows::Rig;

    fn object(files: &[(&str, u64, u64)]) -> FakeObject {
        let object = FakeObject::new("Paging File")
            .counter("% Usage", CounterType::RAW_FRACTION)
            .counter("% Usage Base", CounterType::RAW_BASE);
        files.iter().fold(object, |object, (name, used, size)| {
            object.instance(name, &[*used, *size])
        })
    }

    #[test]
    fn each_file_has_a_chart_with_the_id_of_c_while_it_is_there() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let machine = rig.setup.shared.machine.clone();
        machine.set([object(&[
            (r"\??\C:\pagefile.sys", 10, 1000),
            (r"D:\pagefile.sys", 7, 0),
            ("_Total", 10, 1000),
        ])]);
        rig.collect().unwrap();

        // a file with a size that cannot be has no chart
        let [id] = &rig.recorder.live()[..] else {
            panic!("{:?}", rig.recorder.live());
        };
        let file = rig.recorder.chart(id).unwrap();
        let expected = nd_text::sanitize::fix_chart_name(format!(
            "pagefile_{}_usage",
            names::with_hash(r"C:\pagefile.sys")
        ));
        assert_eq!(id.as_bytes(), [b"mem.", &expected[..]].concat());
        assert_eq!(
            (&*file.context, file.priority),
            ("mem.pagefile_usage", 1036)
        );
        // the daemon writes `\` in labels as `/`
        assert_eq!(file.label("pagefile"), Some("C:/pagefile.sys"));
        assert_eq!(file.value("free"), Some(990 * 4096));
        assert_eq!(file.value("used"), Some(10 * 4096));

        machine.set([]);
        rig.after(1).unwrap();
        assert!(rig.recorder.live().is_empty());
    }
}

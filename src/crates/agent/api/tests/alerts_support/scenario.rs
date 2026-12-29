// SPDX-License-Identifier: GPL-3.0-or-later
//! What a plugin of the daemon and a child of it collect, by the seconds since the start.

/// The chart that collectors give up at [`GONE`].
pub const GONE_CHART: &str = "fx.gone";
pub const GONE: i64 = 70;

struct Chart {
    id: &'static str,
    context: &'static str,
    units: &'static str,
    family: &'static str,
    labels: &'static [(&'static str, &'static str)],
    dimensions: &'static [&'static str],
    values: fn(i64) -> &'static [i64],
}

const CHARTS: [Chart; 8] = [
    level("fx.warn", &[("part", "warn")], |t| {
        if t < 20 { &[10] } else { &[60] }
    }),
    level("fx.crit", &[("part", "crit")], |t| {
        if t < 20 { &[10] } else { &[90] }
    }),
    level("fx.flap", &[("part", "flap")], |t| {
        if (20..50).contains(&t) { &[90] } else { &[10] }
    }),
    level(GONE_CHART, &[("part", "gone")], |t| {
        if t < 20 { &[10] } else { &[60] }
    }),
    level("fx.quiet", &[("part", "quiet")], |_| &[10]),
    Chart {
        id: "system.ram",
        context: "system.ram",
        units: "MiB",
        family: "ram",
        labels: &[],
        dimensions: &["free", "used", "cached", "buffers"],
        values: |_| &[20, 930, 30, 20],
    },
    Chart {
        id: "system.cpu",
        context: "system.cpu",
        units: "percentage",
        family: "cpu",
        labels: &[],
        dimensions: &["user", "system", "iowait", "idle"],
        values: |_| &[60, 28, 2, 10],
    },
    Chart {
        id: "disk_space./mnt",
        context: "disk.space",
        units: "GiB",
        family: "/mnt",
        labels: &[("mount_point", "/mnt"), ("filesystem", "ext4")],
        dimensions: &["avail", "used", "reserved_for_root"],
        values: |_| &[3, 96, 1],
    },
];

const fn level(
    id: &'static str,
    labels: &'static [(&'static str, &'static str)],
    values: fn(i64) -> &'static [i64],
) -> Chart {
    Chart {
        id,
        context: "fx.level",
        units: "%",
        family: "level",
        labels,
        dimensions: &["v"],
        values,
    }
}

fn define(chart: &Chart, options: &str, out: &mut Vec<String>) {
    out.push(format!(
        "CHART {} '' 'Title of {}' '{}' '{}' {} line 1000 1 '{options}' fixture.plugin mod",
        chart.id, chart.id, chart.units, chart.family, chart.context
    ));
    for (name, value) in chart.labels {
        out.push(format!("CLABEL '{name}' '{value}' 1"));
    }
    if !chart.labels.is_empty() {
        out.push("CLABEL_COMMIT".into());
    }
    for dimension in chart.dimensions {
        out.push(format!("DIMENSION {dimension} '' absolute 1 1"));
    }
    out.push("VARIABLE CHART fx_limit = 75".into());
}

/// The lines of second `t`. `stamp`: the time of the points of a child, which says it; `None` for a plugin.
/// `of_child`: the child has fewer charts.
pub fn lines(t: i64, is_first: bool, stamp: Option<i64>) -> Vec<String> {
    let mut out = Vec::new();
    let is_child = stamp.is_some();
    for chart in CHARTS
        .iter()
        .filter(|c| !is_child || c.context == "fx.level" && c.id != GONE_CHART)
    {
        let is_gone = chart.id == GONE_CHART;
        if is_first && !(is_gone && t >= GONE) {
            define(chart, "", &mut out);
        }
        if is_gone && t >= GONE {
            if t == GONE {
                define(chart, "obsolete", &mut out);
            }
            continue;
        }
        let values = chart.dimensions.iter().zip((chart.values)(t));
        match stamp {
            Some(end) => {
                out.push(format!("BEGIN2 {} 1 {end} {end}", chart.id));
                out.extend(values.map(|(d, v)| format!("SET2 {d} {v} {v} A")));
                out.push("END2".into());
            }
            None => {
                out.push(format!("BEGIN {}", chart.id));
                out.extend(values.map(|(d, v)| format!("SET {d} = {v}")));
                out.push("END".into());
            }
        }
    }
    if is_first && !is_child {
        out.push("VARIABLE HOST fx_host_limit = 42".into());
    }
    out
}

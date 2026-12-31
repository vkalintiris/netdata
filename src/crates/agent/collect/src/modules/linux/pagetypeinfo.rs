// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/pagetypeinfo`: the free memory by the size of its blocks. Only root can read it.

use nd_base::Algorithm;
use nd_text::pattern::{PrefixMode, Separators as PatternSeparators, SimplePattern};

use super::proc_module;
use crate::{
    ChartDef, Cx, DimensionSpec, DynChart, DynDim, DynTable, Env, Failure, Instance, KeptFile,
    Module, ModuleDef, Separators, Start, Switch, Toggle, Value, number, sys,
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // the file is large, and the kernel holds a lock while it writes it
    enabled: false,
    ..proc_module("/proc/pagetypeinfo", "pagetypeinfo", Start::Module(start))
};

/// A `:` separates words as white space does.
const COLON: Separators = Separators::new(":");

/// More orders than any kernel has; a guard against a path that is not one of the kernel.
const MAX_ORDERS: usize = 32;

static GLOBAL: ChartDef<()> = ChartDef {
    type_id: "mem",
    id: "pagetype_global",
    family: "pagetype",
    title: "System orders available",
    units: "B",
    priority: 1450,
    switch: Switch::YesNo("enable system summary", true),
    ..ChartDef::STACKED
};

static DETAIL: ChartDef<()> = ChartDef {
    type_id: "mem",
    id: "{}",
    context: "mem.pagetype",
    family: "pagetype",
    title: "{}",
    units: "B",
    priority: 1451,
    switch: Switch::OnDemand("enable detail per-type", Toggle::Auto),
    ..ChartDef::STACKED
};

/// The free blocks of one type of one zone of one node.
struct PageLine {
    node: u64,
    zone: String,
    kind: String,
    /// In pages, by order.
    free: Vec<u64>,
    seen: bool,
    chart: Option<DynChart>,
}

struct Orders {
    /// The id and the name of the dimension of each order.
    dims: Vec<(String, String)>,
    page_size: i32,
}

impl Orders {
    fn new(count: usize) -> Self {
        let page_size = sys::page_size();
        let dim = |order: usize| {
            let kib = (page_size << order) / 1024;
            (order.to_string(), format!("{kib}KB ({order})"))
        };
        Self {
            dims: (0..count).map(dim).collect(),
            page_size: i32::try_from(page_size).unwrap_or(4096),
        }
    }

    fn update(&self, chart: &mut DynChart, cx: &Cx<'_>, pages: Option<&[u64]>) {
        let dims = self
            .dims
            .iter()
            .enumerate()
            .map(|(order, (id, name))| DynDim {
                spec: DimensionSpec {
                    id,
                    name,
                    algorithm: Algorithm::Absolute,
                    multiplier: self.page_size,
                    divisor: 1,
                    hidden: false,
                },
                value: Value::or_gap(pages.and_then(|pages| pages.get(order).copied())),
            });
        chart.update(cx, dims);
    }
}

struct Pagetypes {
    file: KeptFile,
    state: State,
}

/// All but the file, so that its text can be read while this changes.
struct State {
    global_table: DynTable,
    detail_table: DynTable,
    hidden: SimplePattern,
    global: DynChart,
    /// The sum of all lines, by order.
    sums: Vec<u64>,
    orders: Orders,
    lines: Vec<PageLine>,
}

/// The words of a line of free blocks: `Node 0, zone DMA, type Unmovable` and one number for each order.
fn words(line: &str) -> impl Iterator<Item = &str> {
    COLON.words(line)
}

/// The line that says `... at order 0 1 2 ...` gives the number of orders.
fn count_orders(text: &str) -> Option<usize> {
    let header = words(text.lines().nth(3)?).count();
    header
        .checked_sub(8)
        .filter(|n| (1..=MAX_ORDERS).contains(n))
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("filename to monitor", "/proc/pagetypeinfo");
    let mut file = KeptFile::open(path).or_else(|_| KeptFile::open("/proc/pagetypeinfo"))?;
    let global_table = env.dynamic(&GLOBAL);
    let detail_table = env.dynamic(&DETAIL);
    let hidden = env.options().text("hide charts id matching", "");
    let count = count_orders(file.read()?)
        .ok_or_else(|| Failure::disable("the line of the orders cannot be read"))?;
    let state = State {
        global: global_table.chart(Instance::default()),
        global_table,
        detail_table,
        hidden: SimplePattern::new(
            hidden,
            PatternSeparators::Whitespace,
            PrefixMode::Suffix,
            true,
        ),
        sums: vec![0; count],
        orders: Orders::new(count),
        lines: Vec::new(),
    };
    Ok(Box::new(Pagetypes { file, state }))
}

impl State {
    /// The line for this zone and type, which is made when it is seen for the first time. They usually keep their order.
    fn line(&mut self, expected: usize, node: u64, zone: &str, kind: &str) -> usize {
        let is = |line: &PageLine| line.node == node && line.zone == zone && line.kind == kind;
        if self.lines.get(expected).is_some_and(is) {
            return expected;
        }
        self.lines.iter().position(is).unwrap_or_else(|| {
            self.lines.push(PageLine {
                node,
                zone: zone.into(),
                kind: kind.into(),
                free: vec![0; self.sums.len()],
                seen: false,
                chart: None,
            });
            self.lines.len() - 1
        })
    }

    /// The chart of a new line, unless it is refused or, when the user says nothing, empty.
    fn detail(&self, at: usize) -> Option<DynChart> {
        let line = self.lines.get(at)?;
        let toggle = self.detail_table.toggle();
        let empty = line.free.iter().all(|free| *free == 0);
        if toggle == Toggle::No || (toggle == Toggle::Auto && empty) {
            return None;
        }
        let PageLine {
            node, zone, kind, ..
        } = line;
        let id = format!("pagetype_Node{node}_{zone}_{kind}");
        if self.hidden.matches(&id) {
            return None;
        }
        let instance = Instance::new(id)
            .type_id("mem")
            .title(format!("Node {node} {zone} {kind}"))
            .priority(i32::try_from(at).unwrap_or(0))
            .label("node_id", format!("node{node}"))
            .label("node_zone", zone)
            .label("node_type", kind);
        Some(self.detail_table.chart(instance))
    }
}

impl Module for Pagetypes {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let text = self.file.read()?;
        self.state.sample(cx, text)
    }
}

impl State {
    fn sample(&mut self, cx: &Cx<'_>, text: &str) -> Result<(), Failure> {
        self.lines.iter_mut().for_each(|line| line.seen = false);
        self.sums.fill(0);
        let orders = self.sums.len();
        let (mut complete, mut seen) = (true, 0);

        for line in text.lines().skip(4) {
            let Some([first, node, _, zone, header, kind]) = COLON.first(line) else {
                continue;
            };
            if !first.starts_with("Node") || !header.starts_with("type") {
                continue;
            }
            if words(line).count() != 6 + orders {
                complete = false;
                continue;
            }
            let count = self.lines.len();
            let at = self.line(seen, number(node), zone, kind);
            let added = self.lines.len() > count;
            let Some(entry) = self.lines.get_mut(at) else {
                continue;
            };
            if entry.seen {
                // the kernel resumed at a shifted node: lines may be missing
                complete = false;
                continue;
            }
            // the kernel stops to count a long list, and marks the number with `>`
            let free = words(line)
                .skip(6)
                .map(|n| number(n.strip_prefix('>').unwrap_or(n)));
            for (order, ((slot, sum), blocks)) in entry
                .free
                .iter_mut()
                .zip(&mut self.sums)
                .zip(free)
                .enumerate()
            {
                *slot = blocks.wrapping_shl(u32::try_from(order).unwrap_or(0));
                *sum = sum.wrapping_add(*slot);
            }
            entry.seen = true;
            seen += 1;
            if added {
                let chart = self.detail(at);
                if let Some(entry) = self.lines.get_mut(at) {
                    entry.chart = chart;
                }
            }
        }
        if self.lines.is_empty() {
            return Err(Failure::disable("no line of free blocks"));
        }

        if self.global_table.toggle() != Toggle::No {
            let sums = (complete && seen > 0).then_some(&*self.sums);
            self.orders.update(&mut self.global, cx, sums);
        }
        for line in &mut self.lines {
            if let Some(chart) = &mut line.chart {
                let free = line.seen.then_some(&*line.free);
                self.orders.update(chart, cx, free);
            }
        }
        Ok(())
    }
}

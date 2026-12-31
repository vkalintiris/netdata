// SPDX-License-Identifier: GPL-3.0-or-later
//! Traffic control (`tc.plugin`): a helper script prints what `tc` says about the interfaces that have queues, and the
//! names that `FireQOS` or `/etc/iproute2` give to their classes.

use std::{collections::HashMap, process::Command, time::Duration};

use indexmap::IndexMap;
use nd_base::{Algorithm, ChartType};

use crate::{
    ChartDef, Cx, DimensionSpec, DynChart, DynDim, DynTable, Env, Failure, Helper, Instance, Line,
    ModuleDef, Section, Start, Tick, Toggle, Value, Worker, number, signed,
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    name: "tc",
    job: "tc",
    plugin: "tc.plugin",
    module: "",
    master_switch: None,
    switch_section: "plugins",
    enabled: true,
    patience: 0,
    own_section: "plugin:tc",
    thread: "P[tc]",
    start: Start::Loop(start),
    on_end: None,
};

/// Where the helper is when the daemon did not say where its plugins are.
/// Only for a configuration without `[directories] plugins`, which the daemon always sets.
const PLUGINS: &str = "\"/usr/libexec/netdata/plugins.d\"";

/// One of the five charts of a device.
#[derive(Clone, Copy)]
enum Kind {
    Bytes,
    Packets,
    Dropped,
    Tokens,
    Ctokens,
}

impl Kind {
    const ALL: [Self; 5] = [
        Self::Bytes,
        Self::Packets,
        Self::Dropped,
        Self::Tokens,
        Self::Ctokens,
    ];

    fn value(self, class: &Class) -> Value {
        match self {
            Self::Bytes => class.bytes.into(),
            Self::Packets => class.packets.into(),
            Self::Dropped => class.dropped.into(),
            Self::Tokens => class.tokens.into(),
            Self::Ctokens => class.ctokens.into(),
        }
    }

    fn spec<'a>(self, id: &'a str, name: &'a str) -> DimensionSpec<'a> {
        let (algorithm, multiplier, divisor) = match self {
            Self::Bytes => (Algorithm::Incremental, 8, 1000),
            Self::Packets | Self::Dropped => (Algorithm::Incremental, 1, 1),
            Self::Tokens | Self::Ctokens => (Algorithm::Absolute, 1, 1),
        };
        DimensionSpec {
            id,
            name,
            algorithm,
            multiplier,
            divisor,
            hidden: false,
        }
    }
}

const fn def(
    id: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    kind: ChartType,
) -> ChartDef<()> {
    ChartDef {
        type_id: "tc",
        id,
        context,
        family: "{}",
        title,
        units,
        priority,
        kind,
        ..ChartDef::LINE
    }
}

/// The charts in the order of [`Kind`]; `rows` is how the first three draw.
const fn defs(rows: ChartType) -> [ChartDef<()>; 5] {
    [
        def("{}", "tc.qos", "Class Usage", "kilobits/s", 7000, rows),
        def(
            "{}_packets",
            "tc.qos_packets",
            "Class Packets",
            "packets/s",
            7010,
            rows,
        ),
        def(
            "{}_dropped",
            "tc.qos_dropped",
            "Class Dropped Packets",
            "packets/s",
            7020,
            rows,
        ),
        def(
            "{}_tokens",
            "tc.qos_tokens",
            "Class Tokens",
            "tokens",
            7030,
            ChartType::Line,
        ),
        def(
            "{}_ctokens",
            "tc.qos_ctokens",
            "Class cTokens",
            "ctokens",
            7040,
            ChartType::Line,
        ),
    ]
}

/// The leaves of the tree add up to the traffic of the device, so they are stacked.
static LEAVES: [ChartDef<()>; 5] = defs(ChartType::Stacked);
/// With all the nodes of the tree the sum means nothing.
static EVERY_NODE: [ChartDef<()>; 5] = defs(ChartType::Line);

/// What the options say about one device.
#[derive(Clone, Copy)]
struct Settings {
    enabled: bool,
    charts: [bool; 5],
    every_node: bool,
}

/// A class or a queueing discipline.
#[derive(Default)]
struct Class {
    /// Its alias.
    name: Option<String>,
    parent: Option<String>,
    leaf: Option<String>,
    is_qdisc: bool,
    /// A line of this round described it.
    listed: bool,
    /// This round gave its counters.
    updated: bool,
    /// Rounds without counters.
    missed: u32,
    /// It has dimensions in the charts.
    drawn: bool,
    bytes: u64,
    packets: u64,
    dropped: u64,
    tokens: i64,
    ctokens: i64,
}

#[derive(Default)]
struct Device {
    /// Its alias, and that of the group it belongs to.
    name: Option<String>,
    family: Option<String>,
    /// Read when the device is first shown.
    settings: Option<Settings>,
    classes: IndexMap<String, Class>,
    charts: [Option<DynChart>; 5],
}

struct Tc {
    /// The section of the module, for the options of devices.
    options: Section,
    default: Settings,
    /// Rounds without counters after which a class is forgotten; zero never.
    forget_after: u32,
    leaves: [DynTable; 5],
    every_node: [DynTable; 5],
    devices: IndexMap<String, Device>,
    /// The device and the class that the lines are about.
    device: Option<usize>,
    class: Option<usize>,
}

/// An alias, unless it says nothing new.
fn alias(name: &str, id: &str) -> Option<String> {
    (name != id).then(|| name.to_owned())
}

impl Tc {
    fn new(env: &Env) -> Self {
        let options = env.options();
        let on = |name| options.toggle(name, Toggle::No) != Toggle::No;
        let tokens = on("enable tokens charts for all interfaces");
        let ctokens = on("enable ctokens charts for all interfaces");
        let every_node = on("enable show all classes and qdiscs for all interfaces");
        let forget_after = options.number("cleanup unused classes every", 120);
        Self {
            default: Settings {
                enabled: true,
                charts: [true, true, true, tokens, ctokens],
                every_node,
            },
            forget_after: u32::try_from(forget_after.unsigned_abs()).unwrap_or(u32::MAX),
            leaves: LEAVES.each_ref().map(|def| env.dynamic(def)),
            every_node: EVERY_NODE.each_ref().map(|def| env.dynamic(def)),
            options: options.only_if_set(),
            devices: IndexMap::new(),
            device: None,
            class: None,
        }
    }

    fn settings(&self, device: &str) -> Settings {
        let on = |what: &str, default: bool| {
            let name = format!("{what} for {device}");
            self.options.toggle(&name, default.into()) != Toggle::No
        };
        let [bytes, packets, dropped, tokens, ctokens] = self.default.charts;
        Settings {
            enabled: on("qos", self.default.enabled),
            charts: [
                on("traffic chart", bytes),
                on("packets chart", packets),
                on("dropped packets chart", dropped),
                on("tokens chart", tokens),
                on("ctokens chart", ctokens),
            ],
            every_node: on("show all classes", self.default.every_node),
        }
    }

    /// Takes one line of the helper. True when a device is complete and [`Tc::show`] is due.
    fn line(&mut self, line: &str) -> bool {
        let mut words = line.split_ascii_whitespace();
        let Some(first) = words.next() else {
            return false;
        };
        let mut words = words.fuse();
        let mut next = || words.next();
        match first {
            "BEGIN" => {
                self.class = None;
                self.device = next().map(|id| match self.devices.get_index_of(id) {
                    Some(at) => at,
                    None => self.devices.insert_full(id.to_owned(), Device::default()).0,
                });
                return false;
            }
            "END" => return self.device.is_some(),
            _ => {}
        }
        let Some((id, device)) = self.device.and_then(|at| self.devices.get_index_mut(at)) else {
            return false;
        };
        let class = self.class.and_then(|at| device.classes.get_index_mut(at));
        match (first, class) {
            ("class" | "qdisc", _) => {
                let words: [_; 6] = std::array::from_fn(|_| next());
                self.class = add_class(&mut device.classes, first == "qdisc", words);
            }
            ("Sent", Some((_, class))) => {
                let words: [_; 6] = std::array::from_fn(|_| next());
                let [bytes, _, packets, _, _, dropped] = words;
                class.updated = bytes.is_some();
                class.bytes = bytes.map_or(class.bytes, number);
                class.packets = packets.map_or(class.packets, number);
                class.dropped = dropped.map_or(class.dropped, number);
            }
            ("tokens:", Some((_, class))) if class.updated => {
                let words: [_; 3] = std::array::from_fn(|_| next());
                let [tokens, _, ctokens] = words;
                class.tokens = tokens.map_or(class.tokens, signed);
                class.ctokens = ctokens.map_or(class.ctokens, signed);
            }
            ("SETDEVICENAME", _) => {
                if let Some(name) = next() {
                    device.name = alias(name, id);
                }
            }
            ("SETDEVICEGROUP", _) => {
                if let Some(family) = next() {
                    device.family = alias(family, id);
                }
            }
            ("SETCLASSNAME", _) => {
                if let (Some(class), Some(name)) = (next(), next())
                    && let Some(known) = device.classes.get_mut(class)
                {
                    known.name = alias(name, class);
                }
            }
            _ => {}
        }
        false
    }

    /// A block that did not end says nothing.
    fn drop_block(&mut self) {
        self.device = None;
        self.class = None;
    }

    /// Updates the charts of the device whose block ended.
    fn show(&mut self, cx: &Cx<'_>) {
        self.class = None;
        let Some(at) = self.device.take() else {
            return;
        };
        let Some((id, known)) = self.devices.get_index(at) else {
            return;
        };
        let settings = known.settings.unwrap_or_else(|| self.settings(id));
        let tables = if settings.every_node {
            &self.every_node
        } else {
            &self.leaves
        };
        let Some((id, device)) = self.devices.get_index_mut(at) else {
            return;
        };
        device.settings = Some(settings);
        draw(cx, id, device, &settings, tables);
        end_round(&mut device.classes, self.forget_after);
    }
}

/// The class of a `class` or `qdisc` line, which follow the words `<kind> <id> root|parent <id> [leaf <id>]`.
fn add_class(
    classes: &mut IndexMap<String, Class>,
    is_qdisc: bool,
    words: [Option<&str>; 6],
) -> Option<usize> {
    let [Some(kind), Some(id), Some(relation), parent, leaf, leaf_id] = words else {
        return None;
    };
    // what comes in is measured on an IFB device
    if is_qdisc && kind == "ingress" {
        return None;
    }
    let (parent, leaf) = match relation {
        "root" => (None, None),
        "parent" => {
            // a discipline hangs from a class, whose major number is also the id of the discipline that has it
            let parent = parent.map(|parent| match parent.find(':') {
                Some(colon) if is_qdisc => parent.get(..=colon).unwrap_or(parent),
                _ => parent,
            });
            (parent, leaf_id.filter(|_| leaf == Some("leaf")))
        }
        _ => return None,
    };
    let at = match classes.get_index_of(id) {
        Some(at) => at,
        None => classes.insert_full(id.to_owned(), Class::default()).0,
    };
    let (_, class) = classes.get_index_mut(at)?;
    // some disciplines all have the id `0:`; the first line of a round says where they are in the tree
    if !std::mem::replace(&mut class.listed, true) {
        class.is_qdisc = is_qdisc;
        class.parent = parent.map(str::to_owned);
        class.leaf = leaf.map(|leaf| {
            if leaf.ends_with(':') {
                format!("{leaf}1")
            } else {
                leaf.to_owned()
            }
        });
    }
    Some(at)
}

/// Which classes are drawn: the leaves of the tree that hang from a node, or all.
fn selected(classes: &IndexMap<String, Class>, every_node: bool) -> Vec<bool> {
    let updated = || classes.values().enumerate().filter(|(_, c)| c.updated);
    if every_node {
        return classes.values().map(|c| c.updated).collect();
    }
    // the places of the first class that has a key, and how many have it
    fn add<'a>(map: &mut HashMap<&'a str, (usize, usize)>, key: &'a str, at: usize) {
        map.entry(key).or_insert((at, 0)).1 += 1;
    }
    let mut ids = HashMap::new();
    let mut parents = HashMap::new();
    for (at, class) in updated() {
        if let Some((id, _)) = classes.get_index(at) {
            add(&mut ids, id.as_str(), at);
        }
        if let Some(leaf) = &class.leaf {
            add(&mut ids, leaf, at);
        }
        if let Some(parent) = &class.parent {
            add(&mut parents, parent, at);
        }
    }
    let another = |map: &HashMap<&str, (usize, usize)>, key: Option<&str>, at: usize| {
        key.and_then(|key| map.get(key))
            .is_some_and(|(first, count)| *count > 1 || *first != at)
    };
    let drawn = |(at, (id, class)): (usize, (&String, &Class))| {
        class.updated
            && another(&ids, class.parent.as_deref(), at)
            && !another(&parents, Some(id), at)
            && !another(&parents, class.leaf.as_deref(), at)
    };
    classes.iter().enumerate().map(drawn).collect()
}

fn draw(cx: &Cx<'_>, id: &str, device: &mut Device, settings: &Settings, tables: &[DynTable; 5]) {
    let classes = &mut device.classes;
    for class in classes.values_mut() {
        class.missed = if class.updated {
            0
        } else {
            class.missed.saturating_add(1)
        };
    }
    if !settings.enabled {
        return;
    }
    let has = |qdisc| classes.values().any(|c| c.updated && c.is_qdisc == qdisc);
    // both would count the same traffic twice
    if has(true) && has(false) {
        for class in classes.values_mut().filter(|c| !c.is_qdisc) {
            class.updated = false;
        }
    }
    let selected = selected(classes, settings.every_node);
    if !selected.contains(&true) {
        return;
    }
    for (class, selected) in classes.values_mut().zip(&selected) {
        class.drawn |= selected;
    }

    let name = device.name.as_deref().unwrap_or(id);
    let family = device.family.as_deref().unwrap_or(id);
    let mut instance = Instance::new(id)
        .family(family)
        .label("device", id)
        .label("device_name", name)
        .label("device_group", family);
    if let Some(name) = &device.name {
        instance = instance.name(name);
    }
    let charts = device.charts.iter_mut().zip(tables).zip(Kind::ALL);
    for (((chart, table), kind), wanted) in charts.zip(settings.charts) {
        if !wanted {
            continue;
        }
        let chart = chart.get_or_insert_with(|| table.chart(instance.clone()));
        chart.set_instance(instance.clone());
        let dims = classes.iter().zip(&selected);
        let dims = dims.filter(|((_, class), _)| class.drawn);
        let dims = dims.map(|((id, class), selected)| DynDim {
            spec: kind.spec(id, class.name.as_deref().unwrap_or_default()),
            value: if *selected {
                kind.value(class)
            } else {
                Value::Gap
            },
        });
        chart.update(cx, dims);
    }
}

fn end_round(classes: &mut IndexMap<String, Class>, forget_after: u32) {
    classes.retain(|_, class| {
        class.listed = false;
        class.updated = false;
        forget_after == 0 || class.missed < forget_after
    });
}

/// Runs the helper once, until its output ends. False when the module must end.
fn run(tc: &mut Tc, worker: &Worker, command: Command, update_every: u32) -> bool {
    let mut helper = match Helper::spawn(command, &worker.stop) {
        Ok(helper) => helper,
        Err(error) => {
            tracing::error!(source = "collector", "TC: cannot run the helper: {error}");
            return false;
        }
    };
    loop {
        match helper.line(None) {
            Ok(Line::Is(line)) => {
                if tc.line(line) {
                    worker.work(Tick::read(update_every), |cx| tc.show(cx));
                }
            }
            Ok(Line::TimedOut) => {}
            Ok(Line::Stopped) => return false,
            Ok(Line::End) => break,
            Err(error) => {
                tracing::error!(source = "collector", "TC: cannot read the helper: {error}");
                break;
            }
        }
    }
    tc.drop_block();
    let code = match helper.finish(Duration::from_secs(5)) {
        Ok(status) => status.and_then(|status| status.code()),
        Err(error) => {
            tracing::error!(
                source = "collector",
                "TC: cannot wait for the helper: {error}"
            );
            None
        }
    };
    // 1 is the helper saying that it cannot work; 127 that there is nothing to run
    if let Some(code @ (1 | 127)) = code {
        tracing::error!(
            source = "collector",
            "TC: the helper ended with code {code}. It is not run again."
        );
        return false;
    }
    true
}

/// The first directory of `[directories] plugins`, a list of quoted paths.
fn plugins_dir(env: &Env) -> String {
    let list = env.section("directories").text("plugins", PLUGINS);
    let list = list.trim_start();
    let first = match list.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => list.split_whitespace().next(),
    };
    first.unwrap_or_default().to_owned()
}

fn start(env: &Env) -> Result<crate::Body, Failure> {
    let plugins = plugins_dir(env);
    let script = env.options().text(
        "script to run to get tc values",
        &format!("{plugins}/tc-qos-helper.sh"),
    );
    let mut tc = Tc::new(env);
    let update_every = env.setup.update_every;
    let env = env.clone();
    Ok(Box::new(move |worker: &Worker| {
        loop {
            let mut command = env.command("/bin/sh");
            // the option may hold arguments too
            command
                .arg("-c")
                .arg(format!("exec {script} {update_every}"));
            if !run(&mut tc, worker, command, update_every)
                || !worker.stop.sleep(Duration::from_secs(update_every.into()))
            {
                return;
            }
        }
    }))
}

#[cfg(test)]
mod tests;

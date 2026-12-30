// SPDX-License-Identifier: GPL-3.0-or-later
use std::{path::PathBuf, sync::Arc};

use super::*;
use crate::{MemoryOptions, Recorder, Setup, Sink, Start};

/// What `tc -s` prints for an HTB tree and for a tree of disciplines, with the lines the helper adds.
const RECORDED: &str = include_str!("../../../tests/fixtures/tc-htb.txt");

struct Run {
    tc: Tc,
    recorder: Arc<Recorder>,
}

impl Run {
    fn new(options: &[(&str, &str)]) -> Self {
        let options = options
            .iter()
            .map(|(name, value)| ("plugin:tc", *name, *value));
        let setup = Setup::with_lxc(MemoryOptions::new(options), PathBuf::new(), 1, false);
        Self {
            tc: Tc::new(&setup.env(&MODULE)),
            recorder: Recorder::new(),
        }
    }
    fn feed(&mut self, text: &str) {
        for line in text.lines() {
            if self.tc.line(line) {
                let sink: &dyn Sink = &*self.recorder;
                self.tc.show(&Cx {
                    sink,
                    tick: Tick::read(1),
                });
            }
        }
    }
    /// The dimensions of a chart, as `(id, name, value)`.
    fn dims(&self, chart: &str) -> Vec<(String, String, Option<i64>)> {
        let chart = self.recorder.chart(chart).unwrap();
        let dims = chart.dimensions.iter();
        dims.map(|d| (d.id.clone(), d.name.clone(), d.value))
            .collect()
    }
}

fn dim(id: &str, name: &str, value: impl Into<Option<i64>>) -> (String, String, Option<i64>) {
    (id.into(), name.into(), value.into())
}

#[test]
fn a_tree_of_classes_shows_its_leaves() {
    let mut run = Run::new(&[]);
    run.feed(RECORDED);
    // already at the first sight; the class of the leaf 10: has no chart of its own
    assert_eq!(
        run.dims("tc.eth0"),
        [dim("1:10", "web", 6000), dim("1:20", "bulk", 3000)]
    );
    let chart = run.recorder.chart("tc.eth0").unwrap();
    assert_eq!(chart.name, "tc.wan");
    assert_eq!(chart.family, "internet");
    assert_eq!(chart.context, "tc.qos");
    assert_eq!((chart.priority, chart.kind), (7000, ChartType::Stacked));
    assert_eq!(chart.plugin, "tc.plugin");
    assert_eq!(chart.label("device"), Some("eth0"));
    assert_eq!(chart.label("device_name"), Some("wan"));
    assert_eq!(chart.label("device_group"), Some("internet"));
    let web = chart.dimension("1:10").unwrap();
    assert_eq!((web.multiplier, web.divisor), (8, 1000));
    let packets = run.recorder.chart("tc.eth0_packets").unwrap();
    assert_eq!(packets.name, "tc.wan_packets");
    assert_eq!(packets.value("1:10"), Some(60));
    assert_eq!(
        run.dims("tc.eth0_dropped"),
        [dim("1:10", "web", 1), dim("1:20", "bulk", 2)]
    );
    assert!(run.recorder.chart("tc.eth0_tokens").is_none());

    // the disciplines: the root has children, ingress is left out
    assert_eq!(
        run.dims("tc.eth1"),
        [dim("10:", "10:", 300), dim("20:", "20:", 200)]
    );
    assert_eq!(run.recorder.live().len(), 6);
}

#[test]
fn options_of_the_plugin_and_of_a_device() {
    let mut run = Run::new(&[
        ("enable tokens charts for all interfaces", "yes"),
        ("enable ctokens charts for all interfaces", "auto"),
        ("show all classes for eth0", "yes"),
        ("packets chart for eth0", "no"),
        ("qos for eth1", "no"),
    ]);
    run.feed(RECORDED);
    assert_eq!(
        run.recorder.live(),
        [
            "tc.eth0",
            "tc.eth0_ctokens",
            "tc.eth0_dropped",
            "tc.eth0_tokens"
        ]
    );
    let ids: Vec<_> = run.dims("tc.eth0").into_iter().map(|d| d.0).collect();
    assert_eq!(ids, ["1:1", "1:10", "1:20", "10:1"]);
    assert_eq!(run.recorder.chart("tc.eth0").unwrap().kind, ChartType::Line);
    let tokens = run.recorder.chart("tc.eth0_tokens").unwrap();
    assert_eq!(tokens.value("1:20"), Some(-5));
    assert_eq!(tokens.kind, ChartType::Line);
}

fn block(classes: &[(&str, u64)]) -> String {
    let mut text = String::from("BEGIN x\nclass htb 1:1 root\n Sent 1 bytes 1 pkt (dropped 0,\n");
    for (id, bytes) in classes {
        text += &format!("class htb {id} parent 1:1\n Sent {bytes} bytes 1 pkt (dropped 0,\n");
    }
    text + "END x\n"
}

#[test]
fn a_class_that_is_gone_is_forgotten_and_an_alias_renames() {
    let mut run = Run::new(&[("cleanup unused classes every", "-2")]);
    run.feed(&block(&[("1:2", 10), ("1:3", 20)]));
    run.feed(&block(&[("1:2", 11)]));
    assert_eq!(
        run.dims("tc.x"),
        [dim("1:2", "1:2", 11), dim("1:3", "1:3", None)]
    );
    run.feed(&block(&[("1:2", 12)]));
    // outside of a block a name is for nobody
    run.feed(&format!("{}SETCLASSNAME 1:2 ssh\n", block(&[("1:2", 13)])));
    assert_eq!(run.dims("tc.x"), [dim("1:2", "1:2", 13)]);
    run.feed("BEGIN x\nclass htb 1:2 parent 1:1\n Sent 14 bytes 1 pkt (dropped 0,\n");
    run.feed("SETCLASSNAME 1:2 ssh\nSETDEVICENAME lan\nclass htb 1:1 root\n Sent 1 bytes 1 pkt (dropped 0,\nEND x\n");
    assert_eq!(run.dims("tc.x"), [dim("1:2", "ssh", 14)]);
    assert_eq!(run.recorder.chart("tc.x").unwrap().name, "tc.lan");
}

#[test]
fn disciplines_win_over_classes() {
    let mut run = Run::new(&[(
        "enable show all classes and qdiscs for all interfaces",
        "yes",
    )]);
    run.feed(
        "BEGIN x\nclass htb 1:1 root\n Sent 1 bytes 1 pkt (dropped 0,\n\
         qdisc htb 2: root\n Sent 2 bytes 1 pkt (dropped 0,\nEND x\n",
    );
    assert_eq!(run.dims("tc.x"), [dim("2:", "2:", 2)]);
}

#[test]
fn broken_lines_and_blocks_are_harmless() {
    let mut run = Run::new(&[]);
    run.feed("END x\nclass htb 1:1 root\nBEGIN\nEND\nSent 1\ntokens: 1\n\nBEGIN x\nSent\nqdisc\n");
    run.feed("class htb 1:2 parent\n Sent\nSETCLASSNAME 9:9 a\nSETDEVICENAME\nEND x\n");
    assert!(run.recorder.charts().is_empty());
}

#[test]
fn many_classes() {
    let classes: Vec<_> = (0..5000).map(|at| format!("1:{:x}", at + 2)).collect();
    let classes: Vec<_> = classes.iter().map(|id| (id.as_str(), 5)).collect();
    let mut run = Run::new(&[]);
    let started = std::time::Instant::now();
    run.feed(&block(&classes));
    run.feed(&block(&classes));
    assert_eq!(run.dims("tc.x").len(), 5000);
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// The helper is run through the shell, again when it ends, and not again when it says that it cannot work.
#[test]
fn the_helper_is_a_program() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path();
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tc-htb.txt");
    let script = path.join("helper.sh");
    std::fs::write(
        &script,
        format!(
            "cat {fixture}\necho $1 >>{0}/runs\n[ $(wc -l <{0}/runs) -lt 2 ] || exit 1\n",
            path.display()
        ),
    )
    .unwrap();
    let option = format!("/bin/sh {}", script.display());
    let options = MemoryOptions::new([(
        "plugin:tc",
        "script to run to get tc values",
        option.as_str(),
    )]);
    let setup = Setup::with_lxc(options, PathBuf::new(), 1, false);
    let recorder = Recorder::new();
    assert!(matches!(MODULE.start, Start::Loop(_)));
    let running = crate::start(&[MODULE], &setup, recorder.clone());
    let until = std::time::Instant::now() + Duration::from_secs(20);
    let runs = || std::fs::read_to_string(path.join("runs")).unwrap_or_default();
    while runs().lines().count() < 2 && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(1500));
    assert!(running.stop(Duration::from_secs(5)).is_empty());
    assert_eq!(runs(), "1\n1\n");
    assert_eq!(recorder.chart("tc.eth0").unwrap().updates, 2);
}

/// The helper is looked for where the daemon says that its plugins are.
#[test]
fn the_helper_is_in_the_plugins_directory() {
    let options = MemoryOptions::new([(
        "directories",
        "plugins",
        "\"/opt/x y/plugins.d\" \"/etc/custom-plugins.d\"",
    )]);
    let setup = Setup::with_lxc(options, PathBuf::new(), 1, false);
    assert_eq!(plugins_dir(&setup.env(&MODULE)), "/opt/x y/plugins.d");
}

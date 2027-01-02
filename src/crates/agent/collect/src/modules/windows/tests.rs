// SPDX-License-Identifier: GPL-3.0-or-later
//! What users have in `netdata.conf` of the modules.

use std::path::Path;

use nd_collect_framework::Algorithm;

use super::*;
use crate::{MemoryOptions, Recorded, RecordedDimension};

/// Never started, see [`rig`].
struct NoMachine;

impl Collector for NoMachine {
    fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
        Err(Failure::disable("only in a test"))
    }
}

/// Runs a module whose entry exists only on Windows. `start` gives it a machine that the test makes up.
pub(super) fn rig<'a>(
    name: &'static str,
    options: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    start: impl FnOnce(&Env) -> Result<Box<dyn Module>, Failure>,
) -> Rig {
    let module = windows_module::<NoMachine>(name);
    Rig::start_with(&module, Path::new(""), options, start).unwrap()
}

/// The dimensions of a chart as one text, as the recordings of the charts of C have them: ` id=value*multiplier/divisor`,
/// with a `+` for a counter.
pub(super) fn dimensions_text(id: &str, chart: &Recorded) -> String {
    let text = |dimension: &RecordedDimension| {
        let rate = match dimension.algorithm {
            Algorithm::Absolute => "",
            Algorithm::Incremental => "+",
            other => panic!("{id}: {other:?}"),
        };
        let value = dimension.value.expect(id);
        let (name, multiplier, divisor) = (&dimension.id, dimension.multiplier, dimension.divisor);
        format!(" {name}={value}*{multiplier}/{divisor}{rate}")
    };
    chart.dimensions.iter().map(text).collect()
}

/// The modules of C in their order: the option, whether it is on by default, and its `update every`.
const OF_C: &[(&str, bool, u32)] = &[
    ("GetSystemUptime", true, 1),
    ("GetSystemRAM", true, 1),
    ("GetPowerSupply", true, 1),
    ("GetSensors", true, 1),
    ("GetHardwareInfo", true, 10),
    ("PerflibServices", true, 30),
    ("GetPrinters", false, 10),
    ("PerflibProcesses", true, 1),
    ("PerflibProcessor", true, 1),
    ("PerflibMemory", true, 1),
    ("PerflibStorage", true, 1),
    ("PerflibNetwork", true, 1),
    ("PerflibSMB", true, 1),
    ("PerflibSMBClient", true, 1),
    ("PerflibTerminalServices", true, 1),
    ("PerflibDNS", true, 1),
    ("PerflibObjects", true, 1),
    ("PerflibHyperV", true, 5),
    ("PerflibThermalZone", false, 5),
    ("PerflibWebService", true, 1),
    ("PerflibHttpService", true, 1),
    ("PerflibNetFramework", true, 1),
    ("PerflibAD", true, 10),
    ("PerflibADCS", true, 10),
    ("PerflibADFS", true, 10),
    ("PerflibExchange", true, 10),
    ("PerflibMSMQ", true, 1),
    ("PerflibNUMA", true, 1),
    ("PerflibASP", true, 1),
    ("PerflibPagingFile", true, 1),
    ("PerflibNPS", true, 1),
    ("GetFSRMQuota", false, 10),
];

#[test]
fn modules_have_the_options_of_c_in_its_order() {
    let mut of_c = OF_C.iter();
    // one of C may be several of ours, which share its option and its section
    let ours = ALL.iter().filter(|m| m.plugin == "windows.plugin");
    for same in ours.collect::<Vec<_>>().chunk_by(|a, b| a.name == b.name) {
        let module = same[0];
        let name = module.name;
        let Some((_, enabled, every)) = of_c.find(|(of_c, ..)| *of_c == name) else {
            panic!("{name} is no module of C, or not at its place");
        };
        assert_eq!(module.enabled, *enabled, "{name}");

        let rig = Rig::start(module, Path::new(""), []).unwrap();
        assert!(module.is_on(&*rig.options) == *enabled);
        let options = rig.options.section(&format!("plugin:windows:{name}"));
        assert_eq!(
            options[0],
            ("update every".into(), every.to_string()),
            "{name}"
        );
    }
}

#[test]
fn a_module_is_as_slow_as_the_user_wants_but_no_faster_than_the_host() {
    for (given, host, expected) in [("7", 1, 7), ("1", 5, 5)] {
        let options =
            MemoryOptions::new([("plugin:windows:PerflibObjects", "update every", given)]);
        let env = Setup::bare(options, "".into(), host).env(&objects::MODULE);
        let module = objects::MODULE.start.module().unwrap()(&env).unwrap();
        assert_eq!(module.every(), expected);
    }
}

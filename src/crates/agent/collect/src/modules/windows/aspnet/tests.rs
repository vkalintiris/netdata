// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;

use nd_collect_framework::perf::FakeObject;

use super::*;
use crate::modules::windows::Rig;

fn applications(names: &[&str]) -> FakeObject {
    let object = FakeObject::new(APPLICATIONS.name).counters(APPLICATIONS.counters);
    let values: Vec<u64> = (1..=APPLICATIONS.counters.len() as u64).collect();
    names
        .iter()
        .fold(object, |object, name| object.instance(name, &values))
}

#[test]
fn the_machine_and_each_application_have_the_charts_of_the_tables() {
    let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
    let machine = FakeObject::new(MACHINE.name).counters(MACHINE.counters);
    let found = applications(&["__Total__", "_LM_W3SVC_1_ROOT"]);
    rig.setup.shared.machine.set([machine.row(&[4, 2]), found]);
    rig.collect().unwrap();

    let name = "_LM_W3SVC_1_ROOT";
    let machine = MACHINE_CHARTS.iter();
    let charts = machine.chain(&APPLICATION_CHARTS);
    assert_eq!(rig.recorder.live().len(), 2 + 29);
    for (def, priority) in charts.zip(21285..) {
        let id = format!("aspnet.{}", def.id.replace("{}", name));
        let chart = rig.recorder.chart(&id).unwrap_or_else(|| panic!("{id}"));
        assert_eq!(
            (chart.priority, chart.module.as_str()),
            (priority, "PerflibASP")
        );
        assert!(chart.dimensions.iter().all(|d| d.value.is_some()), "{id}");
    }
    let restarts = rig.recorder.chart("aspnet.application_restarts").unwrap();
    assert_eq!(
        (restarts.context.as_str(), restarts.value("restarts")),
        ("aspnet.application_restarts", Some(4))
    );
    let bytes = format!("aspnet.aspnet_app_{name}_requests_byte_total");
    let bytes = rig.recorder.chart(&bytes).unwrap();
    assert_eq!(bytes.label("aspnet_app"), Some(name));
    assert_eq!(bytes.dimension("out").map(|d| d.multiplier), Some(-1));

    // an application that is removed takes its charts, as it does not in the C agent
    rig.setup.shared.machine.set([applications(&["__Total__"])]);
    rig.after(1).unwrap();
    assert_eq!(
        rig.recorder.live(),
        [
            "aspnet.application_restarts",
            "aspnet.worker_process_restarts"
        ]
    );
}

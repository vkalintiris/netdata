// SPDX-License-Identifier: GPL-3.0-or-later
use std::path::Path;

use nd_collect_framework::perf::{CounterType, FakeObject};

use super::*;
use crate::modules::windows::Rig;

fn queues(queues: &[(&str, u64)]) -> FakeObject {
    let object = FakeObject::new(QUEUES.name)
        .counters(&["CurrentQueueSize", "RejectedRequests", "ArrivalRate"])
        .counter("MaxQueueItemAge", CounterType::ELAPSED_TIME);
    queues.iter().fold(object, |object, (name, age)| {
        object.instance(name, &[1, 2, 3, *age])
    })
}

#[test]
fn queues_come_and_go() {
    let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
    let empty = i64::MAX as u64;
    // the clock of the fake machine is at two seconds after the first set
    let all = [
        ("_Total", empty),
        ("---x", empty),
        ("My Pool", empty),
        ("b", 5_000_000),
    ];
    rig.setup.shared.machine.set([queues(&all)]);
    rig.collect().unwrap();

    assert_eq!(rig.recorder.live().len(), 6);
    let chart = |id: &str| {
        rig.recorder
            .chart(&format!("windows.http_service_queue_{id}"))
    };
    let rates = chart("My_Pool_request_rates").unwrap();
    assert_eq!(rates.context, "windows.http_service_queue_request_rate");
    assert_eq!(
        (rates.priority, rates.label("queue")),
        (25201, Some("My Pool"))
    );
    assert_eq!(
        (rates.value("rejected"), rates.value("requests")),
        (Some(2), Some(3))
    );
    let age = |id: &str| chart(id).unwrap().value("age");
    assert_eq!(age("My_Pool_max_queue_item_age"), Some(0));
    assert_eq!(age("b_max_queue_item_age"), Some(15_000));

    rig.setup.shared.machine.set([queues(&[("b", empty)])]);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 3);
    rig.setup.shared.machine.set([]);
    for _ in 1..Absence::READS {
        rig.after(1).unwrap();
        assert_eq!(rig.recorder.live().len(), 3);
    }
    rig.after(1).unwrap();
    assert!(rig.recorder.live().is_empty());
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! The data of the Agent as another crate uses it.
use super::{query::StoredMetric, request::request};
use crate::{Data, agent::Reading};
use netdata_agent::fake::{Fake, HostState};
use netdata_promql_engine::{
    CompiledQuery, EngineOptions, ErrorKind, QueryTime, Timestamp,
    storage::{Control, Provider},
};
use std::{cell::RefCell, sync::atomic::Ordering, time::Instant};

const QUERY: &str = "sum by (netdata_host_id) (rate(m[3s])) or m";

fn agent() -> Fake {
    let fake = Fake::start();
    for host in ["guid-1", "guid-2", "guid-3"] {
        let chart = fake.host(host).context("m").instance("i");
        chart.stored_metric("d");
    }
    fake
}

/// The result at second 5, as text.
fn evaluate(data: &impl Provider, control: &Control) -> Result<String, ErrorKind> {
    let query = CompiledQuery::new(QUERY, EngineOptions::default()).unwrap();
    let time = QueryTime::Instant(Timestamp::from_unix_milliseconds(5000));
    let answer = query.evaluate(data, time, control);
    answer
        .map(|answer| format!("{:?}", answer.value))
        .map_err(|error| error.kind())
}

#[test]
fn a_query_gets_the_answer_of_a_request() {
    let fake = agent();
    let data = Data::new(fake.agent(), &|_| true, false);
    let answer = evaluate(&data, &Control::default()).unwrap();
    assert!(answer.contains("guid-3"), "{answer}");
    let of_request = request(&fake, "", |request| {
        evaluate(
            &request.store.provider(Reading::default()),
            &request.control(),
        )
    });
    assert_eq!(answer, of_request.unwrap());
}

/// The first host cannot be read, and the second one is not ready.
#[test]
fn a_host_that_is_not_wanted_is_not_opened() {
    let fake = agent();
    fake.host("guid-1").set_state(HostState::LoadFailed);
    fake.host("guid-2").set_state(HostState::Busy);
    let asked = RefCell::new(Vec::new());
    let wanted = |guid: &[u8]| {
        asked.borrow_mut().push(guid.to_vec());
        guid == b"guid-3"
    };
    let answer = evaluate(
        &Data::new(fake.agent(), &wanted, false),
        &Control::default(),
    );
    let answer = answer.unwrap();
    assert!(answer.contains("guid-3"), "{answer}");
    assert!(!answer.contains("guid-1") && !answer.contains("guid-2"));
    // Each of the two selectors asks for each host.
    assert_eq!(asked.borrow().len(), 6);

    let all = evaluate(
        &Data::new(fake.agent(), &|_| true, false),
        &Control::default(),
    );
    assert_eq!(all, Err(ErrorKind::Select));
}

#[test]
fn the_control_ends_a_query() {
    let fake = agent();
    let data = Data::new(fake.agent(), &|_| true, false);
    request(&fake, "", |request| {
        request.stop.store(true, Ordering::Relaxed);
        let result = evaluate(&data, &request.control());
        assert_eq!(result, Err(ErrorKind::Cancelled));
    });
    let late = Control {
        deadline: Some(Instant::now()),
        ..Control::default()
    };
    assert_eq!(evaluate(&data, &late), Err(ErrorKind::TimedOut));
}

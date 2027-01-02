// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-promql/src/tests/data.rs at 5e09cda807.
//! The data of the daemon as another crate uses it.
use super::{
    endpoints::get,
    query::StoredMetric,
    request::{request, text},
};
use crate::Data;
use crate::fake::{Fake, HostState};
use netdata_promql_engine::{
    AnswerSeries, CompiledQuery, EngineOptions, ErrorKind, QueryTime, Timestamp, Value,
    storage::{Control, Provider},
};
use std::{cell::RefCell, sync::atomic::Ordering, time::Instant};

const QUERY: &str = "sum by (netdata_host_id) (rate(m[3s])) + sum by (netdata_host_id) (m)";

fn agent() -> Fake {
    let fake = Fake::start();
    for host in ["guid-1", "guid-2", "guid-3"] {
        let chart = fake.host(host).context("m").instance("i");
        chart.stored_metric("d");
    }
    fake
}

/// The GUIDs of the hosts and their values at second 5.
fn evaluate(data: &impl Provider, control: &Control) -> Result<Vec<String>, ErrorKind> {
    let query = CompiledQuery::new(QUERY, EngineOptions::default()).unwrap();
    let time = QueryTime::Instant(Timestamp::from_unix_milliseconds(5000));
    let answer = query
        .evaluate(data, time, control)
        .map_err(|error| error.kind())?;
    let Value::Vector(all) = answer.value else {
        panic!("no vector");
    };
    let row = |series: &AnswerSeries| {
        let guid = series.labels.get("netdata_host_id").unwrap();
        format!("{} {}", text(guid), series.floats[0].value)
    };
    Ok(all.iter().map(row).collect())
}

#[test]
fn a_query_gets_the_answer_of_a_request() {
    let fake = agent();
    let agent = fake.agent();
    let data = Data::new(&agent, &agent, &|_| true, false);
    let answer = evaluate(&data, &Control::default()).unwrap();
    assert_eq!(answer, ["guid-1 6", "guid-2 6", "guid-3 6"]);
    let url = format!("/api/v1/query?query={}&time=5", QUERY.replace('+', "%2B"));
    let (code, body) = request(&fake, "", |request| get(request, &url));
    assert_eq!(code, 200, "{body}");
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    let rows = body["data"]["result"].as_array().unwrap().iter();
    let row = |row: &serde_json::Value| {
        let guid = row["metric"]["netdata_host_id"].as_str().unwrap();
        format!("{guid} {}", row["value"][1].as_str().unwrap())
    };
    assert_eq!(answer, rows.map(row).collect::<Vec<_>>());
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
        &Data::new(&fake.agent(), &fake.agent(), &wanted, false),
        &Control::default(),
    );
    assert_eq!(answer.unwrap(), ["guid-3 6"]);
    // Each of the two selectors asks for each host.
    assert_eq!(asked.borrow().len(), 6);

    let all = evaluate(
        &Data::new(&fake.agent(), &fake.agent(), &|_| true, false),
        &Control::default(),
    );
    assert_eq!(all, Err(ErrorKind::Select));
}

#[test]
fn the_control_ends_a_query() {
    let fake = agent();
    let agent = fake.agent();
    let data = Data::new(&agent, &agent, &|_| true, false);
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

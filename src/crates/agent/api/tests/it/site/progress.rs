// SPDX-License-Identifier: GPL-3.0-or-later
//! `progress`: how far a request is.

use std::sync::atomic::{AtomicBool, Ordering};

use nd_api::Control;
use nd_http::Response;
use serde_json::{Value, json};
use uuid::Uuid;

use super::Fixture;
use crate::support::anonymous;

#[test]
fn progress_of_a_running_and_a_finished_request() {
    let site = Fixture::new();
    let mut slow = anonymous("/api/v3/weights");
    slow.transaction = Uuid::from_u128(77);
    let url = format!("/api/v3/progress?transaction={}", slow.transaction.simple());
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // the client leaves
        let client = nd_test::SetAtEnd(&stop);
        let worker = scope.spawn(|| {
            let gone = || stop.load(Ordering::Relaxed);
            let mut resp = Response::default();
            site.site.serve_cloud(
                &slow,
                Control {
                    deadline: None,
                    gone: Some(&gone),
                },
                &mut resp,
            );
        });
        nd_test::wait_until("the request", || {
            site.site.transactions.get(slow.transaction).is_some()
        });
        assert_eq!(site.json(&url).1["working"], 0);
        site.site.transactions.expect(slow.transaction, 8);
        site.site.transactions.step(slow.transaction, 2);
        assert_eq!(site.json(&url).1["progress"], 25);
        drop(client);
        worker.join().unwrap();
    });
    let json = site.json(&url).1;
    assert_eq!(
        (&json["progress"], &json["now_ut"]),
        (&json!(100), &Value::Null)
    );
    let finished = site
        .site
        .transactions
        .get(slow.transaction)
        .unwrap()
        .finished
        .unwrap();
    assert_eq!(finished.code, 499);
    assert_eq!(site.json("/api/v3/progress").0, 400);
}

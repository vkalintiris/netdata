// SPDX-License-Identifier: GPL-3.0-or-later
//! Every way a call can end, at once, on real threads: it ends exactly once and leaves nothing behind.

use std::sync::Arc;
use std::time::Duration;

use nd_test::wait_until_async;

use nd_functions::*;
use tokio_util::sync::CancellationToken;

use crate::fixture::*;

async fn race(kinds: &[u8], deadline_passes: bool) {
    let functions = Arc::new(Functions::default());
    let host = functions.host(());
    let (remote, wire) = plugin();
    host.register(Origin::Plugin, definition("f", 0), remote.clone());

    let token = CancellationToken::new();
    let tx = Uuid::from_u128(1);
    let call = {
        let (functions, host, token) = (functions.clone(), host.clone(), token.clone());
        tokio::spawn(async move { functions.call(&host, request("f", 1), &token).await })
    };
    wait_until_async("the plugin to have the call", || {
        !wire.0.lock().unwrap().is_empty()
    })
    .await;
    if deadline_passes {
        // a timeout of 0 is a second of grace
        tokio::time::sleep(Duration::from_millis(1000)).await;
    }

    let racers: Vec<_> = kinds
        .iter()
        .map(|&kind| {
            let (functions, remote, token) = (functions.clone(), remote.clone(), token.clone());
            tokio::task::spawn_blocking(move || match kind {
                0 => {
                    remote.result(tx, text("done"));
                }
                1 => token.cancel(),
                2 => {
                    functions.cancel(tx);
                }
                3 => remote.close(),
                4 => functions.shutdown(),
                _ => {
                    functions.request_progress(tx);
                    remote.progress_report(tx, 1, 2);
                }
            })
        })
        .collect();

    let reply = tokio::time::timeout(nd_test::LIMIT, call)
        .await
        .unwrap()
        .unwrap();
    for racer in racers {
        racer.await.unwrap();
    }
    assert!(
        [200, 499, 503, 504].contains(&reply.status),
        "{kinds:?}: {reply:?}"
    );
    assert_eq!(functions.running(), 0);
    assert!(!remote.result(tx, text("again")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_of_a_call_that_race_give_one_reply() {
    for round in 0..300 {
        let (a, b, c) = (round % 6, (round / 6) % 6, (round / 36) % 6);
        race(&[a as u8, b as u8, c as u8], false).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_that_race_with_the_timeout_give_one_reply() {
    let races: Vec<_> = (0..24u8)
        .map(|i| tokio::spawn(async move { race(&[i % 6, (i / 6) % 6], true).await }))
        .collect();
    for r in races {
        r.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_call_gets_a_reply_while_its_function_comes_and_goes() {
    let functions = Arc::new(Functions::default());
    let host = functions.host(Hooks {
        streaming: true,
        ..Hooks::default()
    });
    let churn = {
        let host = host.clone();
        tokio::task::spawn_blocking(move || {
            for i in 0..2000 {
                let (remote, _wire) = plugin();
                let provider: Arc<dyn Provider> = remote.clone();
                host.register(Origin::Plugin, definition("f", 1), provider.clone());
                match i % 4 {
                    0 => remote.close(),
                    1 => host.retire_all(),
                    2 => {
                        host.unregister(b"f", Remover::Plugin(&provider));
                    }
                    _ => {}
                }
                host.stream_update(true, true);
                remote.close();
            }
        })
    };
    for i in 0..2000 {
        let token = CancellationToken::new();
        let call = functions.call(&host, request("f", i), &token);
        tokio::select! {
            reply = call => assert!([404, 499, 503, 504].contains(&reply.status), "{reply:?}"),
            () = tokio::time::sleep(Duration::from_millis(1)) => {}
        }
    }
    churn.await.unwrap();
    assert_eq!(functions.running(), 0);
}

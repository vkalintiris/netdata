// SPDX-License-Identifier: GPL-3.0-or-later
//! Training one dimension, and what is found anomalous with its models.

use std::sync::Arc;

use nd_ml::{MlChart, MlHost, Trainer, Worker};

use crate::{
    daemon::{Daemon, MemoryStore, config, wave},
    trainer::{after, feed},
};

#[test]
fn a_queued_dimension_is_trained_and_judges() {
    let daemon = Daemon::default();
    let store = Arc::new(MemoryStore::default());
    let config = config(&[("flush models batch size", "8")]);
    let trainer = Trainer::new(config, daemon.clone(), Some(store.clone()));
    let host = Arc::new(MlHost::default());
    let handle = daemon.add(0, &host, wave(2000, 1));
    host.start(|| trainer.enqueue(0, &handle.metric.state));
    trainer.enqueue(0, &handle.metric.state);
    assert_eq!(trainer.queue().size, 1);

    // constant until a value changes: nothing to train
    let chart = MlChart::default();
    let mut worker = Worker::new(0);
    trainer.step(&mut worker).unwrap();
    assert!(handle.metric.state.models().is_empty());
    assert_eq!(chart.counts().normal, 0);

    feed(&trainer, &chart, &handle, &wave(20, 1));
    assert_eq!((chart.counts().variable, chart.counts().untrained), (1, 1));
    trainer.step_at(&mut worker, after(60)).unwrap();
    let models = handle.metric.state.models();
    assert_eq!(models.len(), 1);
    assert_eq!((models[0].after, models[0].before), (1000, 2999));
    assert_eq!(*handle.metric.sent.lock().unwrap(), models);
    assert_eq!(trainer.queue().size, 1, "it stays for the next training");

    assert!(!feed(&trainer, &chart, &handle, &wave(30, 1)));
    let spike: Vec<f64> = (0..12).map(|i| f64::from(i % 2) * 1e6).collect();
    assert!(feed(&trainer, &chart, &handle, &spike));
    let counts = chart.counts();
    assert_eq!(
        (counts.anomalous, counts.trained, counts.with_model),
        (1, 1, 1)
    );

    assert_eq!(trainer.flush(), 1);
    let batches = store.batches.lock().unwrap();
    assert_eq!(batches[0].models[0].dimension, handle.metric.uuid);
    assert_eq!(
        batches[0].models[0].delete_before,
        2999 - 18 * 10800,
        "older than all models could be"
    );
    assert_eq!(batches[0].prune.unwrap().limit, 0);
}

#[test]
fn an_anomaly_that_lasts_is_silenced() {
    let daemon = Daemon::default();
    let config = config(&[("dimension anomaly rate suppression window", "20")]);
    let trainer = Trainer::new(config, daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    let handle = daemon.add(0, &host, wave(2000, 1));
    host.start(|| trainer.enqueue(0, &handle.metric.state));
    let chart = MlChart::default();
    feed(&trainer, &chart, &handle, &wave(20, 1));
    trainer.step(&mut Worker::new(0)).unwrap();

    let spikes: Vec<f64> = (0..60).map(|i| f64::from(i % 2) * 1e6).collect();
    let bits = spikes
        .iter()
        .filter(|&&v| feed(&trainer, &chart, &handle, &[v]))
        .count();
    assert!((10..=20).contains(&bits), "{bits}");
    assert_eq!(chart.counts().silenced, 1);
}

#[test]
fn stopping_a_host_forgets_and_starting_it_queues_once() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    let handle = daemon.add(0, &host, wave(2000, 1));
    let chart = MlChart::default();
    let enqueue = || trainer.enqueue(0, &handle.metric.state);
    assert!(!feed(&trainer, &chart, &handle, &wave(20, 1)));
    host.start(enqueue);
    feed(&trainer, &chart, &handle, &wave(20, 1));
    trainer.step(&mut Worker::new(0)).unwrap();
    assert_eq!(handle.metric.state.models().len(), 1);

    host.stop(|| {
        handle.metric.state.reset();
        chart.reset();
    });
    assert!(handle.metric.state.models().is_empty());
    assert!(
        host.detect(trainer.config(), 0, 1, [("c", &chart)])
            .is_none()
    );
    host.start(enqueue);
    assert_eq!(trainer.queue().size, 1);
}

#[test]
fn a_host_has_a_rate_by_context_and_raises_events() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    let handles: Vec<_> = (0..4).map(|i| daemon.add(i, &host, Vec::new())).collect();
    let charts = [MlChart::default(), MlChart::default()];
    let collect = |anomalous: bool| {
        for (chart, pair) in charts.iter().zip(handles.chunks(2)) {
            chart.begin();
            chart.received(&host, &pair[0].metric.state, anomalous);
            chart.received(&host, &pair[1].metric.state, false);
            chart.end(trainer.counters());
        }
    };
    let detect = |now| {
        host.detect(
            trainer.config(),
            now,
            1,
            [("a", &charts[0]), ("b", &charts[1])],
        )
        .unwrap()
    };

    collect(false);
    assert_eq!(detect(10).events, None, "there is no rate yet");
    assert_eq!(detect(11).events, Some((false, false)));
    collect(true);
    let d = detect(12);
    assert_eq!(d.anomaly_rate, 5000);
    assert_eq!(d.contexts, [("a".into(), 5000), ("b".into(), 5000)]);
    assert_eq!(
        d.events,
        Some((false, false)),
        "the window ends a step back"
    );
    assert_eq!(detect(13).events, Some((true, true)));
    assert_eq!(detect(14).events, Some((true, false)));
    assert_eq!(host.counts().anomalous, 2);

    let values = nd_ml::charts::host_values(&detect(17));
    for (spec, values) in &values {
        assert_eq!(spec.dimensions.len(), values.len(), "{}", spec.id);
    }
}

#[test]
fn the_host_rate_threshold_decides_what_is_an_event() {
    let events = |threshold: &str| {
        let daemon = Daemon::default();
        let settings = config(&[("host anomaly rate threshold", threshold)]);
        let trainer = Trainer::new(settings, daemon.clone(), None);
        let host = Arc::new(MlHost::default());
        host.start(|| ());
        let handles = [
            daemon.add(0, &host, Vec::new()),
            daemon.add(1, &host, Vec::new()),
        ];
        let chart = MlChart::default();
        // nine quiet steps, then one with half of the metrics anomalous: 5 % over the window
        (0..12).fold(false, |seen, step| {
            chart.begin();
            chart.received(&host, &handles[0].metric.state, step == 9);
            chart.received(&host, &handles[1].metric.state, false);
            chart.end(trainer.counters());
            let found = host.detect(trainer.config(), 10 + step, 1, [("a", &chart)]);
            seen | found.unwrap().events.is_some_and(|(above, _)| above)
        })
    };
    assert!(events("1"));
    assert!(!events("10"));
}

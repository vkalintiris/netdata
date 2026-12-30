//! Training, loading, children's models, the workers and the detection step.

mod common;

use std::{sync::Arc, time::Duration};

use common::{Daemon, MemoryStore, config, wave};
use nd_ml::{
    Lookup, MlChart, MlHost, Model, StoreError, Trainer, Worker, Workers,
    wire::{MessageIds, encode_payload},
};

const GUID: &str = "11111111-2222-3333-4444-555555555555";

fn model(after: u32, before: u32) -> Model {
    Model {
        centers: [[0.0; 6], [1.0; 6]],
        min_dist: 0.5,
        max_dist: 1.5,
        after,
        before,
    }
}

fn payload(m: &Model) -> Vec<u8> {
    encode_payload(
        MessageIds {
            machine_guid: GUID,
            chart: "c",
            dimension: "d",
        },
        m,
    )
    .into_bytes()
}

/// Feeds a chart of one dimension and says whether the last value was anomalous.
fn feed(
    trainer: &Trainer<Daemon>,
    chart: &MlChart,
    handle: &common::Handle,
    values: &[f64],
) -> bool {
    let mut last = false;
    for &value in values {
        chart.begin();
        last = chart.is_anomalous(
            trainer.config(),
            &handle.host,
            &handle.metric.state,
            1,
            Some(value),
        );
        chart.end(trainer.counters());
    }
    last
}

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
fn too_few_samples_give_no_model() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    let mut gappy = wave(900, 3);
    gappy[10] = f64::NAN;
    let handle = daemon.add(0, &host, gappy);
    host.start(|| trainer.enqueue(0, &handle.metric.state));
    feed(&trainer, &MlChart::default(), &handle, &wave(20, 3));
    let mut worker = Worker::new(0);
    trainer.step(&mut worker).unwrap();
    assert!(handle.metric.state.models().is_empty());
    assert_eq!(trainer.worker_stats()[0].not_enough_values, 1);
    // the query was made and read all there is, also when it gave no model
    assert_eq!(trainer.counters().queried(), (1, 900));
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
fn a_childs_models_are_installed_forwarded_and_end_local_training() {
    let daemon = Daemon::default();
    let store = Arc::new(MemoryStore::default());
    let trainer = Trainer::new(config(&[]), daemon.clone(), Some(store));
    let host = Arc::new(MlHost::default());
    let handle = daemon.add(0, &host, wave(2000, 1));
    host.start(|| trainer.enqueue(0, &handle.metric.state));
    let receive = |m: &Model| {
        trainer.model_received(GUID, &payload(m), |chart, dimension| {
            assert_eq!((chart, dimension), ("c", "d"));
            Lookup::Found(handle.clone())
        })
    };

    assert!(receive(&model(100, 200)));
    assert!(receive(&model(100, 200)), "a duplicate is only ignored");
    assert!(receive(&model(50, 150)), "so is an older one");
    assert!(receive(&model(200, 300)));
    assert_eq!(handle.metric.state.models().len(), 2);
    assert_eq!(handle.metric.sent.lock().unwrap().len(), 2);
    assert!(!trainer.model_received("other", &payload(&model(1, 2)), |_, _| Lookup::NoMl));
    assert!(trainer.model_received(GUID, &payload(&model(1, 2)), |_, _| Lookup::NoMl));
    assert!(!trainer.model_received(GUID, b"{", |_, _| Lookup::NoMl));

    // the queued dimension is dropped, and never queued again
    trainer.step(&mut Worker::new(0)).unwrap();
    assert_eq!(trainer.queue().size, 0);
    trainer.enqueue(0, &handle.metric.state);
    assert_eq!(trainer.queue().size, 0);
    assert_eq!(trainer.flush(), 2);

    // the child's bit counts, although no value was seen here
    let chart = MlChart::default();
    chart.begin();
    chart.received(&host, &handle.metric.state, true);
    chart.end(trainer.counters());
    assert_eq!((chart.counts().anomalous, chart.counts().variable), (1, 1));
}

#[test]
fn stored_models_are_loaded_into_an_empty_dimension() {
    let daemon = Daemon::default();
    let store = Arc::new(MemoryStore::default());
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as u32;
    let mut bad = (&model(now - 100, now - 50)).into();
    let good: nd_ml::storage::ModelRow = bad;
    bad.before = -1;
    *store.rows.lock().unwrap() = vec![bad, good];
    let trainer = Trainer::new(config(&[]), daemon.clone(), Some(store));
    let host = Arc::new(MlHost::default());
    let handle = daemon.add(0, &host, Vec::new());
    assert!(trainer.load_models(&handle));
    assert_eq!(handle.metric.state.models(), [model(now - 100, now - 50)]);
}

#[test]
fn a_failed_load_is_tried_again_and_a_missing_database_is_not() {
    let daemon = Daemon::default();
    let store = Arc::new(MemoryStore::default());
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as u32;
    *store.rows.lock().unwrap() = vec![(&model(now - 100, now - 50)).into()];
    let trainer = Trainer::new(config(&[]), daemon.clone(), Some(store.clone()));
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    let mut worker = Worker::new(0);

    // the database was busy: the other dimensions are still asked for, this one again at its turn
    let handle = daemon.add(0, &host, Vec::new());
    *store.load_errors.lock().unwrap() = vec![StoreError::Failed];
    assert!(trainer.load_models(&handle));
    assert!(handle.metric.state.models().is_empty());
    trainer.enqueue(0, &handle.metric.state);
    trainer.step(&mut worker).unwrap();
    assert_eq!(handle.metric.state.models(), [model(now - 100, now - 50)]);

    let gone = daemon.add(1, &host, Vec::new());
    *store.load_errors.lock().unwrap() = vec![StoreError::Unavailable];
    assert!(!trainer.load_models(&gone));
    trainer.enqueue(1, &gone.metric.state);
    // the first one is queued ahead of it
    trainer.step(&mut worker).unwrap();
    trainer.step(&mut worker).unwrap();
    assert!(gone.metric.state.models().is_empty());
}

#[test]
fn rates_contexts_and_events() {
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
fn workers_train_in_parallel_and_stop_writes_what_is_pending() {
    let daemon = Daemon::default();
    let store = Arc::new(MemoryStore::default());
    let config = config(&[("train every", "1h")]);
    let trainer = Arc::new(Trainer::new(config, daemon.clone(), Some(store.clone())));
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    let handles: Vec<_> = (0..4)
        .map(|i| daemon.add(i, &host, wave(2000, i as u64)))
        .collect();
    let chart = MlChart::default();
    for (i, handle) in handles.iter().enumerate() {
        feed(&trainer, &chart, handle, &wave(20, i as u64));
        trainer.enqueue(i, &handle.metric.state);
    }
    let workers = Workers::start(trainer.clone()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while handles.iter().any(|h| h.metric.state.models().is_empty()) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let stopping = std::time::Instant::now();
    workers.stop();
    assert!(
        stopping.elapsed() < Duration::from_secs(1),
        "pacing sleeps are interrupted"
    );
    let written: usize = store
        .batches
        .lock()
        .unwrap()
        .iter()
        .map(|b| b.models.len())
        .sum();
    assert_eq!(written, 4);
}

/// Seconds from now, on the clock that decides what is due.
fn after(seconds: u64) -> std::time::Instant {
    std::time::Instant::now() + Duration::from_secs(seconds)
}

#[test]
fn a_dimension_without_a_model_does_not_wait_for_the_pass() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    // five constant ones, ahead of it in the pass and in the line
    for key in 0..5 {
        let constant = daemon.add(key, &host, vec![1.0; 2000]);
        trainer.enqueue(key, &constant.metric.state);
    }
    let handle = daemon.add(5, &host, wave(2000, 1));
    trainer.enqueue(5, &handle.metric.state);
    feed(&trainer, &MlChart::default(), &handle, &wave(20, 1));

    let mut worker = Worker::new(0);
    trainer.step_at(&mut worker, after(60)).unwrap();
    assert_eq!(handle.metric.state.models().len(), 1);
    assert_eq!(trainer.queue().size, 6, "the passes still have all of them");
}

#[test]
fn a_host_that_comes_back_gets_its_models_before_the_next_pass() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    let handle = daemon.add(0, &host, wave(2000, 1));
    let others: Vec<_> = (1..20)
        .map(|key| daemon.add(key, &host, vec![1.0; 2000]))
        .collect();
    let chart = MlChart::default();
    let enqueue = || {
        for (key, other) in (1..).zip(&others) {
            trainer.enqueue(key, &other.metric.state);
        }
        trainer.enqueue(0, &handle.metric.state);
    };
    let mut worker = Worker::new(0);
    host.start(enqueue);
    feed(&trainer, &chart, &handle, &wave(20, 1));
    trainer.step_at(&mut worker, after(60)).unwrap();
    assert_eq!(handle.metric.state.models().len(), 1);
    // it has a model: it leaves the line, and the passes go on
    for _ in 0..3 {
        trainer.step_at(&mut worker, after(120)).unwrap();
    }

    host.stop(|| {
        handle.metric.state.reset();
        chart.reset();
    });
    host.start(enqueue);
    feed(&trainer, &chart, &handle, &wave(20, 1));
    trainer.step_at(&mut worker, after(180)).unwrap();
    assert_eq!(handle.metric.state.models().len(), 1);
}

#[test]
fn a_series_that_gives_no_model_is_tried_less_and_less() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    let mut gappy = wave(900, 3);
    gappy[10] = f64::NAN;
    let handle = daemon.add(0, &host, gappy);
    host.start(|| trainer.enqueue(0, &handle.metric.state));
    let chart = MlChart::default();
    let mut worker = Worker::new(0);
    // two hours, a step each 30 seconds, and always a value that changes
    for step in 1..=240 {
        feed(&trainer, &chart, &handle, &wave(2, step));
        trainer.step_at(&mut worker, after(30 * step)).unwrap();
    }
    let stats = trainer.worker_stats()[0];
    assert!(stats.not_enough_values > 1, "{stats:?}");
    // 9 of the line, and one of each pass
    let passes = trainer.queue().passes;
    assert!(stats.not_enough_values <= 9 + passes, "{stats:?} {passes}");
}

#[test]
fn a_dimension_that_is_gone_leaves_both_queues() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    let handle = daemon.add(0, &host, wave(2000, 1));
    host.start(|| trainer.enqueue(0, &handle.metric.state));
    daemon.0.lock().unwrap().remove(&0);
    let mut worker = Worker::new(0);
    trainer.step_at(&mut worker, after(60)).unwrap();
    assert_eq!(trainer.queue().size, 0);
}

/// Else what a removed host leaves would stay for as long as a pass takes.
#[test]
fn dimensions_that_are_gone_take_no_time_of_a_pass() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    let handles: Vec<_> = (0..100)
        .map(|key| daemon.add(key, &host, wave(2000, key as u64)))
        .collect();
    for (key, handle) in handles.iter().enumerate() {
        trainer.enqueue(key, &handle.metric.state);
    }
    daemon.0.lock().unwrap().retain(|&key, _| key == 99);
    feed(&trainer, &MlChart::default(), &handles[99], &wave(20, 99));
    let mut worker = Worker::new(0);
    // the line looks at some, and the pass goes past all others
    for _ in 0..10 {
        trainer.step_at(&mut worker, after(60)).unwrap();
    }
    assert_eq!(handles[99].metric.state.models().len(), 1);
    // the one that is there waits for the next pass
    assert_eq!(trainer.queue().size, 1);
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

/// Forty dimensions that start together, in line in the order of their keys: after forty trainings' time all have
/// a model, whatever the order of the passes.
fn all_have_a_model_after_one_turn_each(page_full_in: impl Fn(u64) -> Option<i64>) {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    let handles: Vec<_> = (0..40)
        .map(|key| {
            let handle = daemon.add(key, &host, wave(2000, key as u64));
            *handle.metric.series.1.lock().unwrap() = page_full_in(key as u64);
            feed(
                &trainer,
                &MlChart::default(),
                &handle,
                &wave(20, key as u64),
            );
            trainer.enqueue(key, &handle.metric.state);
            handle
        })
        .collect();
    let mut worker = Worker::new(0);
    for _ in 0..handles.len() {
        trainer.step_at(&mut worker, after(60)).unwrap();
    }
    let trained = |h: &&common::Handle| !h.metric.state.models().is_empty();
    assert_eq!(handles.iter().filter(trained).count(), handles.len());
}

#[test]
fn a_fresh_start_is_not_slower_than_the_passes_alone() {
    all_have_a_model_after_one_turn_each(|_| None);
    all_have_a_model_after_one_turn_each(|key| Some((key * 17 % 40) as i64 + 1));
}

#[test]
fn a_pass_leaves_out_what_the_line_has_trained() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    let handle = daemon.add(0, &host, wave(2000, 1));
    let chart = MlChart::default();
    feed(&trainer, &chart, &handle, &wave(20, 1));
    trainer.enqueue(0, &handle.metric.state);
    let mut worker = Worker::new(0);
    trainer.step_at(&mut worker, after(60)).unwrap();
    assert_eq!(handle.metric.state.models().len(), 1);
    feed(&trainer, &chart, &handle, &wave(20, 2));
    // its turn is taken: nothing is done, and no share of time goes by
    trainer.step_at(&mut worker, after(60)).unwrap();
    let stats = trainer.worker_stats()[0];
    assert_eq!((stats.ok, trainer.queue().size), (1, 1));
    // a pass trains it again once half a `train every` has gone by
    let half = u64::from(config(&[]).train_every) / 2;
    trainer.step_at(&mut worker, after(120)).unwrap();
    assert_eq!(trainer.worker_stats()[0].ok, 1);
    trainer.step_at(&mut worker, after(90 + half)).unwrap();
    assert_eq!(trainer.worker_stats()[0].ok, 2);
}

#[test]
fn the_passes_keep_their_turns_while_the_line_has_work() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    let chart = MlChart::default();
    let add = |key| {
        let handle = daemon.add(key, &host, wave(2000, 1));
        feed(&trainer, &chart, &handle, &wave(20, 1));
        trainer.enqueue(key, &handle.metric.state);
        handle
    };
    let old = add(0);
    let mut worker = Worker::new(0);
    trainer.step_at(&mut worker, after(60)).unwrap();
    assert_eq!(old.metric.state.models().len(), 1);
    // more arrive than the line can be done with: the old one is trained again beside them
    let new: Vec<_> = (1..50).map(add).collect();
    let later = 90 + u64::from(config(&[]).train_every) / 2;
    feed(&trainer, &chart, &old, &wave(20, 2));
    for _ in 0..3 {
        trainer.step_at(&mut worker, after(later)).unwrap();
    }
    assert_eq!(old.metric.state.models().len(), 2);
    assert!(new.iter().any(|h| h.metric.state.models().is_empty()));
}

#[test]
fn a_model_of_a_child_that_arrives_at_the_claim_leaves_one_place_in_the_passes() {
    let daemon = Daemon::default();
    let trainer = Arc::new(Trainer::new(config(&[]), daemon.clone(), None));
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    // ahead in the passes, so that they are not at the other one yet
    let other = daemon.add(1, &host, vec![1.0; 2000]);
    trainer.enqueue(1, &other.metric.state);
    let handle = daemon.add(0, &host, wave(2000, 1));
    let chart = MlChart::default();
    feed(&trainer, &chart, &handle, &wave(20, 1));
    trainer.enqueue(0, &handle.metric.state);
    let (receiver, target) = (trainer.clone(), handle.clone());
    *handle.metric.meanwhile.lock().unwrap() = Some(Box::new(move || {
        receiver.model_received(GUID, &payload(&model(100, 200)), |_, _| {
            Lookup::Found(target)
        });
    }));
    trainer.step_at(&mut Worker::new(0), after(60)).unwrap();
    assert_eq!(handle.metric.state.models().len(), 1);

    host.stop(|| handle.metric.state.reset());
    host.start(|| trainer.enqueue(0, &handle.metric.state));
    assert_eq!(trainer.queue().size, 2, "one place each");
}

#[test]
fn stored_models_are_read_before_the_first_training() {
    let daemon = Daemon::default();
    let store = Arc::new(MemoryStore::default());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as u32;
    let stored = [model(now - 300, now - 200), model(now - 200, now - 100)];
    *store.rows.lock().unwrap() = stored.iter().map(Into::into).collect();
    let trainer = Trainer::new(config(&[]), daemon.clone(), Some(store));
    let host = Arc::new(MlHost::default());
    host.start(|| ());
    let handle = daemon.add(0, &host, wave(2000, 1));
    feed(&trainer, &MlChart::default(), &handle, &wave(20, 1));
    // nobody has read ml.db for it yet
    trainer.enqueue(0, &handle.metric.state);
    trainer.step_at(&mut Worker::new(0), after(60)).unwrap();
    // then the pass has its turn, and adds to them
    assert_eq!(handle.metric.state.models()[..2], stored);
}

#[test]
fn a_host_that_comes_back_starts_anew_in_the_line() {
    let daemon = Daemon::default();
    let trainer = Trainer::new(config(&[]), daemon.clone(), None);
    let host = Arc::new(MlHost::default());
    let mut gappy = wave(900, 3);
    gappy[10] = f64::NAN;
    let handle = daemon.add(0, &host, gappy);
    let chart = MlChart::default();
    let enqueue = || trainer.enqueue(0, &handle.metric.state);
    let mut worker = Worker::new(0);
    host.start(enqueue);
    let mut step = |seconds| {
        feed(&trainer, &chart, &handle, &wave(20, seconds));
        trainer.step_at(&mut worker, after(seconds)).unwrap();
        trainer.worker_stats()[0].not_enough_values
    };
    // the pauses grow
    let before = [1, 40, 120, 300, 600].map(&mut step)[4];
    assert_eq!(before, 5);
    host.stop(|| {
        handle.metric.state.reset();
        chart.reset();
    });
    host.start(enqueue);
    assert_eq!(step(601), before + 1, "it is looked at at once");
    assert_eq!(step(640), before + 2, "and after the first pause again");
}

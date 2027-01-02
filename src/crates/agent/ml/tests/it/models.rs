// SPDX-License-Identifier: GPL-3.0-or-later
//! Where the models of a dimension come from and go: children, the database, and the workers that stop.

use std::sync::Arc;

use nd_ml::{Lookup, MlChart, MlHost, Model, StoreError, Trainer, Worker, Workers};
use nd_test::wait_until;

use crate::{
    daemon::{Daemon, MemoryStore, config, wave},
    trainer::{GUID, after, feed, model, payload},
};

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
    wait_until("a model of each dimension", || {
        handles.iter().all(|h| !h.metric.state.models().is_empty())
    });
    // a worker paces its trainings a quarter of an hour apart: only one that is woken stops
    let stopping = std::thread::spawn(move || workers.stop());
    wait_until("the workers stop", || stopping.is_finished());
    stopping.join().unwrap();
    let written: usize = store
        .batches
        .lock()
        .unwrap()
        .iter()
        .map(|b| b.models.len())
        .sum();
    assert_eq!(written, 4);
}

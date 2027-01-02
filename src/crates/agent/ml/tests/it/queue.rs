// SPDX-License-Identifier: GPL-3.0-or-later
//! Which dimension is trained next: the line of those without a model, the passes over all of them, and what leaves
//! both.

use std::sync::Arc;

use nd_ml::{MlChart, MlHost, Trainer, Worker};

use crate::{
    daemon::{Daemon, Handle, config, wave},
    trainer::{after, feed},
};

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
    let trained = |h: &&Handle| !h.metric.state.models().is_empty();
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

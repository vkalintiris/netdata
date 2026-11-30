//! Unit tests for the worker pool (the parent `workers` module).
//!
//! Pins:
//!
//! - turn-taking: with one worker, a job submitted while another runs gets
//!   one unit in turn with it, rather than waiting for it to finish;
//! - a panic that escapes a job's unit does not end the worker: later
//!   units still run.
//!
//! Whole queries on pools of different sizes, and a panic inside a source's
//! evaluation, are in `engine/tests.rs`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use super::*;

/// A job of `units` units that records `(name, unit)` as each one runs.
/// Its first unit waits for `gate`, so the test can act while it runs.
struct Recorder {
    name: &'static str,
    units: usize,
    next: AtomicUsize,
    log: Arc<Mutex<Vec<(&'static str, usize)>>>,
    gate: Option<Mutex<mpsc::Receiver<()>>>,
    started: Option<Mutex<mpsc::Sender<()>>>,
    done: mpsc::Sender<()>,
    panic_on: Option<usize>,
}

impl Job for Recorder {
    fn take(&self) -> Option<Taken> {
        let unit = self.next.load(Ordering::Relaxed);
        if unit == self.units {
            return None;
        }
        self.next.store(unit + 1, Ordering::Relaxed);
        Some(Taken {
            unit,
            more: unit + 1 < self.units,
        })
    }

    fn run(&self, unit: usize, _worker: usize) {
        if unit == 0 {
            if let Some(started) = &self.started {
                lock(started).send(()).unwrap();
            }
            if let Some(gate) = &self.gate {
                lock(gate).recv().unwrap();
            }
        }
        lock(&self.log).push((self.name, unit));
        self.done.send(()).unwrap();
        if self.panic_on == Some(unit) {
            panic!("escaped panic");
        }
    }
}

fn recorder(
    name: &'static str,
    units: usize,
    log: &Arc<Mutex<Vec<(&'static str, usize)>>>,
    done: &mpsc::Sender<()>,
) -> Recorder {
    Recorder {
        name,
        units,
        next: AtomicUsize::new(0),
        log: Arc::clone(log),
        gate: None,
        started: None,
        done: done.clone(),
        panic_on: None,
    }
}

#[test]
fn a_job_submitted_later_takes_turns_with_the_running_one() {
    let pool = Pool::new(1);
    let log = Arc::new(Mutex::new(Vec::new()));
    let (done, finished) = mpsc::channel();
    let (open, gate) = mpsc::channel();
    let (started_tx, started) = mpsc::channel();

    let mut long = recorder("long", 6, &log, &done);
    long.gate = Some(Mutex::new(gate));
    long.started = Some(Mutex::new(started_tx));
    pool.submit(Arc::new(long));
    // The long job's first unit is running: the short job joins the line
    // behind it.
    started.recv().unwrap();
    pool.submit(Arc::new(recorder("short", 3, &log, &done)));
    open.send(()).unwrap();
    for _ in 0..9 {
        finished.recv().unwrap();
    }

    let expected = vec![
        ("long", 0),
        ("long", 1),
        ("short", 0),
        ("long", 2),
        ("short", 1),
        ("long", 3),
        ("short", 2),
        ("long", 4),
        ("long", 5),
    ];
    assert_eq!(*lock(&log), expected);
}

#[test]
fn a_panic_escaping_a_unit_does_not_end_the_worker() {
    let pool = Pool::new(1);
    let log = Arc::new(Mutex::new(Vec::new()));
    let (done, finished) = mpsc::channel();

    let mut failing = recorder("failing", 2, &log, &done);
    failing.panic_on = Some(0);
    pool.submit(Arc::new(failing));
    pool.submit(Arc::new(recorder("after", 2, &log, &done)));
    for _ in 0..4 {
        finished.recv().unwrap();
    }

    let mut ran = lock(&log).clone();
    ran.sort();
    assert_eq!(
        ran,
        vec![("after", 0), ("after", 1), ("failing", 0), ("failing", 1)]
    );
}

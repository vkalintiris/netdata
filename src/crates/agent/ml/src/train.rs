// SPDX-License-Identifier: GPL-3.0-or-later
//! Training, the workers that do it, and the two other sources of models: ml.db and children.
//!
//! C: `ml_dimension_calculated_numbers()`, `ml_dimension_train_model()`, `ml_train_main()`,
//! `ml_flush_pending_models()`, `ml_dimension_load_models()` and `ml_dimension_deserialize_kmeans()` in `ml/ml.cc`.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use nd_base::{Seconds, StoragePoint};
use nd_ml_core::{
    Model, Sample, SamplingMask, storage,
    wire::{self, DecodeError},
};
use nd_storage::{Metric, Priority, Retention};
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{
    Batch, MlConfig, MlDimension, MlHost, ModelStore, NewModel, Prune, QueueSnapshot, StoreError,
    dimension::Claim,
    queue::{PassTiming, Popped, Queue, Waiting},
};

/// Every so many transactions, old rows of any dimension are pruned too.
const PRUNE_EVERY: u64 = 64;
/// How often a dimension without a model is looked at, and the first pause after a training that gave none. Also
/// the rest after a pass that had nothing to do.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// The longest a worker sleeps while dimensions without a model wait: a new one may be due sooner.
const IDLE: Duration = Duration::from_secs(1);
/// So many places in the line are looked at in one step, and this is the pause before the next: they come due
/// together, and a stop must not wait for all of them.
const LOOKS: usize = 256;
const LOOKS_PAUSE: Duration = Duration::from_millis(10);

/// The stored samples of one dimension, from the database tier with the highest resolution.
pub trait SampleSource {
    fn retention(&self) -> Option<Retention>;
    /// The points of `after..=before` in time order, gaps included.
    fn samples(
        &self,
        after: Seconds,
        before: Seconds,
    ) -> Box<dyn Iterator<Item = StoragePoint> + '_>;
    /// Seconds until the page being collected is full, if there are pages.
    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

impl SampleSource for Arc<dyn Metric> {
    fn retention(&self) -> Option<Retention> {
        Metric::retention(&**self)
    }
    fn samples(
        &self,
        after: Seconds,
        before: Seconds,
    ) -> Box<dyn Iterator<Item = StoragePoint> + '_> {
        let mut cursor = self.query(after, before, Priority::Synchronous);
        Box::new(std::iter::from_fn(move || cursor.next()))
    }
    fn page_time_to_close(&self) -> Option<Seconds> {
        Metric::page_time_to_close(&**self)
    }
}

/// A dimension that training or a child's model works on. The implementation holds what keeps it alive.
pub trait Target {
    fn dimension(&self) -> &MlDimension;
    fn host(&self) -> &MlHost;
    /// The identity in ml.db.
    fn uuid(&self) -> Uuid;
    /// Of the chart.
    fn update_every(&self) -> u32;
    fn is_replicating(&self) -> bool;
    fn source(&self) -> &dyn SampleSource;
    /// Sends a model that was just installed to the parent, and says whether it did: only when the parent has
    /// `STREAM_CAP_ML_MODELS` and knows the chart and the dimension. The message is [`wire::encode_message`]. It is
    /// called with the dimension locked, so it may only queue.
    fn stream(&self, _model: &Model) -> bool {
        false
    }
}

/// What became of a queued dimension.
pub enum Resolved<T> {
    /// It does not exist any more.
    Gone,
    /// Its host is orphan or archived, or its chart obsolete: it may come back, so it stays queued.
    Unavailable,
    Found(T),
}

/// How the workers reach the dimensions of the daemon.
pub trait Registry: Send + Sync + 'static {
    /// Names a dimension in the queue, without keeping it alive.
    type Key: Clone + Send + 'static;
    type Target: Target;
    fn resolve(&self, key: &Self::Key) -> Resolved<Self::Target>;
    /// False while something more urgent runs: backfilling, replication, or queries of users.
    fn may_train(&self) -> bool {
        true
    }
}

/// The dimension a child's model names.
pub enum Lookup<T> {
    /// No such chart or dimension.
    Unknown,
    /// The dimension, or its host, has no ML state.
    NoMl,
    Found(T),
}

/// Totals since the start, for self-monitoring.
#[derive(Debug, Default)]
pub struct Counters {
    pub(crate) models_consulted: AtomicU64,
    pub(crate) received: AtomicU64,
    pub(crate) sent: AtomicU64,
    pub(crate) ignored: AtomicU64,
    pub(crate) failures: AtomicU64,
    /// Queries of training, and the points that they read.
    queries: AtomicU64,
    points_read: AtomicU64,
}

#[derive(Clone, Copy)]
pub(crate) struct CountersSnapshot {
    pub(crate) models_consulted: u64,
    pub(crate) received: u64,
    pub(crate) sent: u64,
    pub(crate) ignored: u64,
    pub(crate) failures: u64,
}

impl Counters {
    /// The queries that training made and the points that they read, since the start.
    pub fn queried(&self) -> (u64, u64) {
        (self.queries.load(Relaxed), self.points_read.load(Relaxed))
    }

    pub(crate) fn snapshot(&self) -> CountersSnapshot {
        CountersSnapshot {
            models_consulted: self.models_consulted.load(Relaxed),
            received: self.received.load(Relaxed),
            sent: self.sent.load(Relaxed),
            ignored: self.ignored.load(Relaxed),
            failures: self.failures.load(Relaxed),
        }
    }
}

/// How training one dimension ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrainResult {
    /// Trained, or nothing to do.
    Ok,
    InvalidQuery,
    NotEnoughValues,
    UnderReplication,
}

/// What one worker did, in total.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkerStats {
    pub(crate) allotted: Duration,
    pub(crate) consumed: Duration,
    pub(crate) remaining: Duration,
    pub(crate) pass_resolve: Duration,
    pub(crate) pass_sort: Duration,
    pub ok: u64,
    pub(crate) invalid_query: u64,
    pub not_enough_values: u64,
    pub(crate) unavailable: u64,
    pub(crate) under_replication: u64,
}

/// The buffers of one worker, so that training does not allocate.
#[derive(Debug, Default)]
pub struct Worker {
    pub(crate) index: usize,
    /// The last training was of the line: the passes have the next.
    took_first: bool,
    values: Vec<f64>,
    samples: Vec<Sample>,
}

impl Worker {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            ..Self::default()
        }
    }
}

#[derive(Default)]
struct Flushes {
    transactions: u64,
    stored_since_prune: u64,
}

/// Everything about models that is shared: there is one in the daemon.
pub struct Trainer<R: Registry> {
    config: Arc<MlConfig>,
    registry: R,
    store: Option<Arc<dyn ModelStore>>,
    counters: Arc<Counters>,
    mask: SamplingMask,
    queue: Queue<R::Key>,
    /// Installed and not yet written, in the order of installation.
    pending: Mutex<Vec<(Uuid, Model)>>,
    /// Held while a batch is taken and written, so that batches reach the database in order.
    flushes: Mutex<Flushes>,
    received: AtomicU64,
    /// The second of the last log line about a model for another host.
    other_host_logged: AtomicU64,
    stats: Box<[Mutex<WorkerStats>]>,
    /// The start of the clock of what the line trained.
    started: Instant,
}

fn now() -> Seconds {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| {
        Seconds::try_from(d.as_secs()).unwrap_or(Seconds::MAX)
    })
}

impl<R: Registry> Trainer<R> {
    /// Without a `store` models live only in memory.
    pub fn new(config: Arc<MlConfig>, registry: R, store: Option<Arc<dyn ModelStore>>) -> Self {
        let mask = SamplingMask::random(config.max_training_vectors);
        Self::with_mask(config, registry, store, mask)
    }

    /// With the numbers that sample the training vectors given, to repeat a training.
    pub fn with_mask(
        config: Arc<MlConfig>,
        registry: R,
        store: Option<Arc<dyn ModelStore>>,
        mask: SamplingMask,
    ) -> Self {
        let stats = (0..config.training_threads)
            .map(|_| Mutex::default())
            .collect();
        Self {
            config,
            registry,
            store,
            counters: Arc::default(),
            mask,
            queue: Queue::default(),
            pending: Mutex::default(),
            flushes: Mutex::default(),
            received: AtomicU64::new(0),
            other_host_logged: AtomicU64::new(0),
            stats,
            started: Instant::now(),
        }
    }

    pub fn config(&self) -> &Arc<MlConfig> {
        &self.config
    }

    pub fn counters(&self) -> &Arc<Counters> {
        &self.counters
    }

    pub fn queue(&self) -> QueueSnapshot {
        QueueSnapshot {
            received_models: self.received.load(Relaxed),
            ..self.queue.snapshot()
        }
    }

    pub fn worker_stats(&self) -> Vec<WorkerStats> {
        self.stats.iter().map(|s| *s.lock()).collect()
    }

    /// Puts a dimension into the training queue, unless it is there or needs none. For each new dimension of a
    /// running host, and for all of a host that starts.
    pub fn enqueue(&self, key: R::Key, dimension: &MlDimension) {
        if let Some(generation) = dimension.claim_first() {
            let waiting = Waiting {
                key: key.clone(),
                attempts: 0,
                generation,
            };
            self.queue.push_first(waiting, Instant::now());
        }
        if dimension.claim_for_queue() {
            self.queue.push(key);
        }
    }

    /// The values to train on: one for each point, gaps repeating the last value.
    fn query(
        &self,
        target: &R::Target,
        worker: &mut Worker,
    ) -> Result<(Seconds, Seconds), TrainResult> {
        let shape = self
            .config
            .shape(target.update_every())
            .ok_or(TrainResult::InvalidQuery)?;
        let needed = shape.required_values();
        let step = target.update_every().max(1);
        let slots = |window: u32| (window.div_ceil(step) as usize).max(needed);
        let (min, max) = (
            slots(self.config.min_training_window),
            slots(self.config.training_window),
        );

        let retention = target
            .source()
            .retention()
            .ok_or(TrainResult::InvalidQuery)?;
        let before = retention.last;
        let after = (before - Seconds::from(self.config.training_window)).max(retention.first);
        if after >= before {
            return Err(TrainResult::InvalidQuery);
        }
        if target.is_replicating() {
            return Err(TrainResult::UnderReplication);
        }

        let values = &mut worker.values;
        values.clear();
        let mut finite = 0;
        let mut last = f64::NAN;
        let mut read = 0;
        // with more points than slots the oldest win
        for point in target.source().samples(after, before).take(max) {
            let value = point.sum / f64::from(point.count);
            if value.is_finite() {
                last = value;
                finite += 1;
            }
            values.push(last);
            read += 1;
        }
        self.counters.queries.fetch_add(1, Relaxed);
        self.counters.points_read.fetch_add(read, Relaxed);
        if finite < min {
            return Err(TrainResult::NotEnoughValues);
        }
        let leading = values.iter().take_while(|v| v.is_nan()).count();
        values.drain(..leading);
        if values.len() < needed {
            return Err(TrainResult::NotEnoughValues);
        }
        Ok((after, before))
    }

    /// Trains the dimension of `target` if it is due.
    fn train(&self, target: &R::Target, generation: u32, worker: &mut Worker) -> TrainResult {
        let dimension = target.dimension();
        let (after, before) = match self.query(target, worker) {
            Ok(range) => range,
            Err(result) => {
                dimension.training_failed();
                return result;
            }
        };
        let model = self.config.shape(target.update_every()).and_then(|shape| {
            shape.training_samples(&mut worker.values, &self.mask, &mut worker.samples);
            Model::train(
                &worker.samples,
                self.config.max_kmeans_iterations,
                after,
                before,
            )
        });
        let Some(model) = model else {
            dimension.training_gave_nothing();
            return TrainResult::NotEnoughValues;
        };
        dimension.install_trained(&self.config, target.host(), generation, model, || {
            self.publish(target, &model)
        });
        TrainResult::Ok
    }

    /// A model was installed: it goes to ml.db and to the parent.
    fn publish(&self, target: &R::Target, model: &Model) {
        if self.store.is_some() {
            let mut pending = self.pending.lock();
            pending.push((target.uuid(), *model));
            if pending.len() == self.config.flush_batch_size {
                drop(pending);
                self.queue.want_flush();
            }
        }
        if target.stream(model) {
            self.counters.sent.fetch_add(1, Relaxed);
        }
    }

    /// Writes the pending models in one transaction. Returns how many it took; a failed transaction loses them.
    pub fn flush(&self) -> usize {
        let Some(store) = &self.store else { return 0 };
        let mut flushes = self.flushes.lock();
        let pending = std::mem::take(&mut *self.pending.lock());
        if pending.is_empty() {
            return 0;
        }
        let (models_per_dimension, train_every) =
            (self.config.models_per_dimension, self.config.train_every);
        let prune = flushes
            .transactions
            .is_multiple_of(PRUNE_EVERY)
            .then(|| Prune {
                after: storage::prune_after_cutoff(now(), self.config.delete_models_older_than),
                limit: flushes.stored_since_prune,
            });
        let taken = pending.len();
        let batch = Batch {
            models: pending
                .iter()
                .map(|(dimension, model)| NewModel {
                    dimension: *dimension,
                    row: model.into(),
                    delete_before: storage::delete_before_cutoff(
                        model,
                        models_per_dimension,
                        train_every,
                    ),
                })
                .collect(),
            prune,
        };
        if store.store(&batch).is_ok() {
            if prune.is_some() {
                flushes.stored_since_prune = 0;
            }
            flushes.transactions += 1;
            flushes.stored_since_prune += taken as u64;
        }
        taken
    }

    /// Gives a new dimension the models of ml.db. A load that fails is tried again by the workers, so the dimension
    /// has to be queued as any other. False when ml.db is gone: stop asking for the other dimensions of the host.
    pub fn load_models(&self, target: &R::Target) -> bool {
        let dimension = target.dimension();
        let Some(store) = &self.store else {
            return true;
        };
        if !dimension.wants_stored_models() {
            return true;
        }
        let limit = self.config.models_per_dimension;
        let after = storage::load_after_cutoff(now(), limit, self.config.train_every);
        let rows = store.load(&target.uuid(), after, limit);
        dimension.asked(rows == Err(StoreError::Failed));
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => return error == StoreError::Failed,
        };
        let models = rows.iter().filter_map(|row| {
            let model = row.to_model();
            if model.is_none() {
                tracing::error!(
                    "Skipping ML model row with out-of-range timestamps: after={} before={}",
                    row.after,
                    row.before
                );
            }
            model
        });
        dimension.install_stored(models.take(limit as usize).collect());
        true
    }

    /// The payload of a `JSON ML_MODEL` message from the child with `host_guid`. `find` looks up its chart and
    /// dimension in that host. False when the message is bad.
    pub fn model_received(
        &self,
        host_guid: &str,
        payload: &[u8],
        find: impl FnOnce(&str, &str) -> Lookup<R::Target>,
    ) -> bool {
        let failed = |why: &dyn std::fmt::Display| {
            tracing::warn!(
                "ML: rejecting a model received from host {}: {why}",
                wire::loggable_guid(host_guid.as_bytes())
            );
            self.counters.failures.fetch_add(1, Relaxed);
            false
        };
        let received = match wire::decode_payload(payload, host_guid) {
            Ok(received) => received,
            Err(error @ DecodeError::OtherHost { .. }) => {
                // a child could flood the log with these
                let second = now().unsigned_abs();
                if self.other_host_logged.swap(second, Relaxed) != second {
                    return failed(&error);
                }
                self.counters.failures.fetch_add(1, Relaxed);
                return false;
            }
            Err(error) => return failed(&error),
        };
        let (Ok(chart), Ok(dimension)) = (
            std::str::from_utf8(&received.chart),
            std::str::from_utf8(&received.dimension),
        ) else {
            return failed(&"unknown dimension");
        };
        let target = match find(chart, dimension) {
            Lookup::Unknown => return failed(&"unknown dimension"),
            Lookup::NoMl => {
                self.counters.ignored.fetch_add(1, Relaxed);
                return true;
            }
            Lookup::Found(target) => target,
        };
        self.received.fetch_add(1, Relaxed);
        let installed = target.dimension().install_received(
            &self.config,
            target.host(),
            received.model,
            || self.publish(&target, &received.model),
        );
        let counter = if installed {
            &self.counters.received
        } else {
            &self.counters.ignored
        };
        counter.fetch_add(1, Relaxed);
        true
    }

    /// The share of the time of `train every` that one training gets, so that all queued dimensions are trained once
    /// in it. The workers together do no less than one a second when there is little to do.
    fn allotment(&self) -> Duration {
        let threads = self.config.training_threads as u64;
        let queued = self.queue.len() as u64;
        let micros = u64::from(self.config.train_every) * 1_000_000 * threads / (queued + 1);
        Duration::from_micros(micros.min(1_000_000 * threads))
    }

    /// Seconds from the start to `now`, plus one.
    fn clock(&self, now: Instant) -> u32 {
        let seconds = now.saturating_duration_since(self.started).as_secs();
        u32::try_from(seconds).unwrap_or(u32::MAX - 1) + 1
    }

    fn page_close_time(&self, key: &R::Key) -> Seconds {
        match self.registry.resolve(key) {
            Resolved::Found(target) => target
                .source()
                .page_time_to_close()
                .map_or(0, |seconds| now() + seconds),
            Resolved::Gone | Resolved::Unavailable => 0,
        }
    }

    /// Trains the first dimension without a model that can be trained, if one is due. Returns the sleep before the
    /// next step: what is left of its share of time, or a short pause when there are more to look at. None when no
    /// one in line can be trained, and then no time has passed.
    fn train_first(&self, worker: &mut Worker, now: Instant) -> Option<Duration> {
        for _ in 0..LOOKS {
            if self.queue.stopped() {
                return None;
            }
            let mut waiting = self.queue.pop_first(now)?;
            let target = match self.registry.resolve(&waiting.key) {
                Resolved::Gone => continue,
                Resolved::Unavailable => {
                    self.queue.push_first(waiting, now + LOOK_AGAIN);
                    continue;
                }
                Resolved::Found(target) => target,
            };
            let dimension = target.dimension();
            if dimension.wants_load() {
                self.load_models(&target);
            }
            if !dimension.stays_in_line(waiting.generation) {
                continue;
            }
            // what cannot be trained yet costs no query and no share of time
            let missing = self.seconds_missing(&target);
            if missing > 0 {
                let wait = Duration::from_secs(missing.unsigned_abs()).max(LOOK_AGAIN);
                self.queue.push_first(waiting, now + wait);
                continue;
            }
            let Some(generation) = dimension.claim_from_line() else {
                self.queue.push_first(waiting, now + LOOK_AGAIN);
                continue;
            };
            let allotted = self.allotment();
            let start = Instant::now();
            let result = self.train(&target, generation, worker);
            if dimension.stays_in_line(waiting.generation) {
                // twice as long each time, or a series with too many gaps is read over and over
                let longest = Duration::from_secs(self.config.train_every.into());
                let wait = LOOK_AGAIN
                    .saturating_mul(1 << waiting.attempts.min(16))
                    .min(longest);
                waiting.attempts += 1;
                self.queue.push_first(waiting, now + wait);
            } else if result == TrainResult::Ok {
                dimension.trained_from_line(self.clock(now));
            }
            let consumed = start.elapsed();
            let remaining = allotted.saturating_sub(consumed);
            let times = [allotted, consumed, remaining];
            self.account(worker.index, result, false, None, times);
            // Half of it: the passes have the other half, and keep their pace while the line has work.
            worker.took_first = true;
            return Some(remaining / 2);
        }
        Some(LOOKS_PAUSE)
    }

    /// How many seconds of samples the dimension lacks for a training. 0 when that cannot be told.
    fn seconds_missing(&self, target: &R::Target) -> Seconds {
        if target.is_replicating() {
            return 1;
        }
        let Some(retention) = target.source().retention() else {
            return 1;
        };
        let held = retention.last - retention.first + Seconds::from(target.update_every().max(1));
        (Seconds::from(self.config.min_training_window) - held).max(0)
    }

    /// Takes one thing from the queue and does it, waiting for one if needed. Returns how long the worker should
    /// sleep before the next step; None when the queue stopped.
    pub fn step(&self, worker: &mut Worker) -> Option<Duration> {
        self.step_at(worker, Instant::now())
    }

    /// [`Self::step`] with the time given, which decides which dimensions without a model are due.
    pub fn step_at(&self, worker: &mut Worker, now: Instant) -> Option<Duration> {
        if self.queue.stopped() {
            return None;
        }
        // they take turns; a pass that has nothing to do gives its turn to the line
        let after_line = std::mem::take(&mut worker.took_first);
        if !(after_line && self.queue.len() > 0)
            && let Some(sleep) = self.train_first(worker, now)
        {
            return Some(self.after_training(sleep));
        }
        let idle = |due: Instant| due.saturating_duration_since(now).min(IDLE);
        if self.queue.len() == 0
            && let Some(due) = self.queue.first_due()
        {
            return Some(idle(due));
        }
        // what the line trained less than half a `train every` ago
        let recent = self.clock(now).saturating_sub(self.config.train_every / 2);
        // it comes with the first entry of a pass, which may be one to go past
        let mut pass = None;
        let (key, target) = loop {
            let key_of = |key: &R::Key| self.page_close_time(key);
            let (key, timing) = match self.queue.pop(now, LOOK_AGAIN, key_of) {
                Popped::Stop => return None,
                Popped::Flush => {
                    self.flush();
                    return Some(Duration::ZERO);
                }
                Popped::Idle => {
                    if after_line && let Some(sleep) = self.train_first(worker, now) {
                        return Some(self.after_training(sleep));
                    }
                    return Some(self.queue.first_due().map_or(IDLE, idle));
                }
                Popped::Train(key, timing) => (key, timing),
            };
            pass = pass.or(timing);
            let target = match self.registry.resolve(&key) {
                Resolved::Found(target) => target,
                // no share of time, or the entries of removed hosts stay for as long as a pass takes
                Resolved::Gone => {
                    let none = [Duration::ZERO; 3];
                    self.account(worker.index, TrainResult::Ok, true, pass.take(), none);
                    if self.queue.len() == 0 {
                        return Some(Duration::ZERO);
                    }
                    continue;
                }
                Resolved::Unavailable => break (key, None),
            };
            if target.dimension().wants_load() {
                self.load_models(&target);
            }
            match target.dimension().claim_for_training(recent) {
                Claim::Skip => self.queue.skip(key),
                claim => break (key, Some((target, claim))),
            }
        };
        let allotted = self.allotment();
        let start = Instant::now();
        let unavailable = target.is_none();
        let mut result = TrainResult::Ok;
        match target {
            None | Some((_, Claim::Keep | Claim::Skip)) => self.queue.push(key),
            Some((_, Claim::Drop)) => {}
            Some((target, Claim::Train(generation))) => {
                result = self.train(&target, generation, worker);
                self.queue.push(key);
            }
        }
        let consumed = start.elapsed();
        let remaining = allotted.saturating_sub(consumed);
        self.account(
            worker.index,
            result,
            unavailable,
            pass,
            [allotted, consumed, remaining],
        );

        // the other half is the line's
        let sleep = if after_line { remaining / 2 } else { remaining };
        Some(self.after_training(sleep))
    }

    /// A full batch of models is written at once, and then there is no sleep.
    fn after_training(&self, sleep: Duration) -> Duration {
        if self.pending.lock().len() >= self.config.flush_batch_size && self.flush() > 0 {
            return Duration::ZERO;
        }
        sleep
    }

    fn account(
        &self,
        worker: usize,
        result: TrainResult,
        unavailable: bool,
        pass: Option<PassTiming>,
        [allotted, consumed, remaining]: [Duration; 3],
    ) {
        let Some(stats) = self.stats.get(worker) else {
            return;
        };
        let mut s = stats.lock();
        s.allotted += allotted;
        s.consumed += consumed;
        s.remaining += remaining;
        if let Some(pass) = pass {
            s.pass_resolve += pass.resolve;
            s.pass_sort += pass.sort;
        }
        *match result {
            _ if unavailable => &mut s.unavailable,
            TrainResult::Ok => &mut s.ok,
            TrainResult::InvalidQuery => &mut s.invalid_query,
            TrainResult::NotEnoughValues => &mut s.not_enough_values,
            TrainResult::UnderReplication => &mut s.under_replication,
        } += 1;
    }

    fn run(&self, index: usize) {
        let mut worker = Worker::new(index);
        while !self.queue.stopped() {
            if !self.registry.may_train() {
                self.queue.pause(Duration::from_millis(100));
                continue;
            }
            let Some(sleep) = self.step(&mut worker) else {
                break;
            };
            self.queue.pause(sleep);
        }
    }
}

/// The training threads.
pub struct Workers<R: Registry> {
    trainer: Arc<Trainer<R>>,
    threads: Vec<JoinHandle<()>>,
}

impl<R: Registry> Workers<R> {
    /// Starts `num training threads` of them.
    pub fn start(trainer: Arc<Trainer<R>>) -> std::io::Result<Self> {
        let mut workers = Self {
            threads: Vec::new(),
            trainer,
        };
        for index in 0..workers.trainer.config.training_threads {
            let trainer = workers.trainer.clone();
            let thread = std::thread::Builder::new()
                .name(format!("TRAIN[{index}]"))
                .spawn(move || trainer.run(index))?;
            workers.threads.push(thread);
        }
        Ok(workers)
    }

    /// Ends the threads and writes the pending models. The trainer takes no more work.
    pub fn stop(self) {
        drop(self);
    }
}

impl<R: Registry> Drop for Workers<R> {
    fn drop(&mut self) {
        self.trainer.queue.stop();
        for thread in self.threads.drain(..) {
            if thread.join().is_err() {
                tracing::error!("ML: a training thread panicked");
            }
        }
        self.trainer.flush();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{OnceLock, atomic::AtomicUsize};

    use super::*;

    /// No dimension is ever found.
    enum Nothing {}

    impl Target for Nothing {
        fn dimension(&self) -> &MlDimension {
            match *self {}
        }
        fn host(&self) -> &MlHost {
            match *self {}
        }
        fn uuid(&self) -> Uuid {
            match *self {}
        }
        fn update_every(&self) -> u32 {
            match *self {}
        }
        fn is_replicating(&self) -> bool {
            match *self {}
        }
        fn source(&self) -> &dyn SampleSource {
            match *self {}
        }
    }

    #[derive(Clone, Default)]
    struct Looks {
        count: Arc<AtomicUsize>,
        stop: Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>,
    }

    impl Registry for Looks {
        type Key = usize;
        type Target = Nothing;
        fn resolve(&self, _: &usize) -> Resolved<Nothing> {
            self.count.fetch_add(1, Relaxed);
            if let Some(stop) = self.stop.get() {
                stop();
            }
            Resolved::Unavailable
        }
    }

    fn line_of(looks: &Looks, length: usize) -> Arc<Trainer<Looks>> {
        let settings = MlConfig::load(
            &nd_config::Config::new(),
            &crate::Environment {
                update_every: 1,
                ml: nd_config::OnDemand::Auto,
                is_parent: false,
                cpus: 4,
                dbengine: true,
            },
        );
        let trainer = Arc::new(Trainer::new(Arc::new(settings), looks.clone(), None));
        for key in 0..length {
            trainer.enqueue(key, &MlDimension::new(true));
        }
        trainer
    }

    #[test]
    fn a_step_looks_at_a_part_of_a_long_line() {
        let looks = Looks::default();
        let trainer = line_of(&looks, 1000);
        let later = Instant::now() + Duration::from_secs(60);
        let sleep = trainer.train_first(&mut Worker::new(0), later);
        assert_eq!(sleep, Some(LOOKS_PAUSE));
        assert_eq!(looks.count.load(Relaxed), LOOKS);
    }

    #[test]
    fn a_stop_ends_the_looking() {
        let looks = Looks::default();
        let trainer = line_of(&looks, 1000);
        let stopped = Arc::downgrade(&trainer);
        let _ = looks.stop.set(Box::new(move || {
            if let Some(trainer) = stopped.upgrade() {
                trainer.queue.stop();
            }
        }));
        let later = Instant::now() + Duration::from_secs(60);
        assert_eq!(trainer.train_first(&mut Worker::new(0), later), None);
        assert_eq!(looks.count.load(Relaxed), 1);
    }
}

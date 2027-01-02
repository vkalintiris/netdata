//! A daemon of one host with a few dimensions, and a database for its models.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use nd_base::{Seconds, SnFlags, StoragePoint};
use nd_config::{Config, OnDemand};
use nd_ml::{
    Batch, Environment, MlConfig, MlDimension, MlHost, Model, ModelStore, Registry, Resolved,
    SampleSource, StoreError, Target, storage::ModelRow,
};
use nd_storage::Retention;
use nd_test::Random;
use uuid::Uuid;

pub fn environment() -> Environment {
    Environment {
        update_every: 1,
        ml: OnDemand::Auto,
        is_parent: false,
        cpus: 8,
        dbengine: true,
    }
}

pub fn config(options: &[(&str, &str)]) -> Arc<MlConfig> {
    let file = Config::new();
    for (name, value) in options {
        file.set("ml", name, value);
    }
    Arc::new(MlConfig::load(&file, &environment()))
}

/// A series that starts at second 1000; NaN is a gap.
pub struct Series {
    pub values: Vec<f64>,
    pub page_full_in: Mutex<Option<Seconds>>,
}

impl SampleSource for Series {
    fn page_time_to_close(&self) -> Option<Seconds> {
        *self.page_full_in.lock().unwrap()
    }
    fn retention(&self) -> Option<Retention> {
        (!self.values.is_empty()).then(|| Retention {
            first: 1000,
            last: 999 + self.values.len() as Seconds,
        })
    }
    fn samples(
        &self,
        after: Seconds,
        before: Seconds,
    ) -> Box<dyn Iterator<Item = StoragePoint> + '_> {
        Box::new(
            (after..=before)
                .filter_map(|t| {
                    self.values
                        .get(usize::try_from(t - 1000).ok()?)
                        .map(|&v| (t, v))
                })
                .map(|(t, v)| StoragePoint {
                    min: v,
                    max: v,
                    sum: v,
                    start_time: t - 1,
                    end_time: t,
                    count: 1,
                    flags: SnFlags::NOT_ANOMALOUS,
                    ..StoragePoint::UNSET
                }),
        )
    }
}

pub struct Metric {
    pub uuid: Uuid,
    pub state: MlDimension,
    pub series: Series,
    pub sent: Mutex<Vec<Model>>,
    /// Runs once, when somebody asks whether it replicates.
    pub meanwhile: Mutex<Option<Meanwhile>>,
}

pub type Meanwhile = Box<dyn FnOnce() + Send>;

#[derive(Clone)]
pub struct Handle {
    pub host: Arc<MlHost>,
    pub metric: Arc<Metric>,
}

impl Target for Handle {
    fn dimension(&self) -> &MlDimension {
        &self.metric.state
    }
    fn host(&self) -> &MlHost {
        &self.host
    }
    fn uuid(&self) -> Uuid {
        self.metric.uuid
    }
    fn update_every(&self) -> u32 {
        1
    }
    fn is_replicating(&self) -> bool {
        let meanwhile = self.metric.meanwhile.lock().unwrap().take();
        if let Some(meanwhile) = meanwhile {
            meanwhile();
        }
        false
    }
    fn source(&self) -> &dyn SampleSource {
        &self.metric.series
    }
    fn stream(&self, model: &Model) -> bool {
        self.metric.sent.lock().unwrap().push(*model);
        true
    }
}

#[derive(Default, Clone)]
pub struct Daemon(pub Arc<Mutex<HashMap<usize, Handle>>>);

impl Daemon {
    pub fn add(&self, key: usize, host: &Arc<MlHost>, values: Vec<f64>) -> Handle {
        let handle = Handle {
            host: host.clone(),
            metric: Arc::new(Metric {
                uuid: Uuid::from_u128(key as u128 + 1),
                state: MlDimension::new(true),
                series: Series {
                    values,
                    page_full_in: Mutex::default(),
                },
                meanwhile: Mutex::default(),
                sent: Mutex::default(),
            }),
        };
        self.0.lock().unwrap().insert(key, handle.clone());
        handle
    }
}

impl Registry for Daemon {
    type Key = usize;
    type Target = Handle;
    fn resolve(&self, key: &usize) -> Resolved<Handle> {
        match self.0.lock().unwrap().get(key) {
            Some(handle) => Resolved::Found(handle.clone()),
            None => Resolved::Gone,
        }
    }
}

#[derive(Default)]
pub struct MemoryStore {
    pub batches: Mutex<Vec<Batch>>,
    pub rows: Mutex<Vec<ModelRow>>,
    /// The next loads fail with these, the last one first.
    pub load_errors: Mutex<Vec<StoreError>>,
}

impl ModelStore for MemoryStore {
    fn load(&self, _: &Uuid, after: Seconds, limit: u32) -> Result<Vec<ModelRow>, StoreError> {
        if let Some(error) = self.load_errors.lock().unwrap().pop() {
            return Err(error);
        }
        let rows = self.rows.lock().unwrap();
        Ok(rows
            .iter()
            .filter(|r| r.after >= after)
            .take(limit as usize)
            .copied()
            .collect())
    }
    fn store(&self, batch: &Batch) -> Result<(), StoreError> {
        self.batches.lock().unwrap().push(batch.clone());
        Ok(())
    }
}

/// A repeatable noisy wave.
pub fn wave(n: usize, seed: u64) -> Vec<f64> {
    let mut random = Random::new(seed);
    (0..n)
        .map(|i| 50.0 + 20.0 * ((i % 60) as f64 / 60.0) + random.of(0..1000) as f64 / 100.0)
        .collect()
}

//! Training and decisions against the C daemon, from fixtures: see the head of `golden/decisions.txt`.

mod common;
#[path = "common/series.rs"]
mod series;

use std::sync::Arc;

use common::{Daemon, MemoryStore, config};
use nd_ml::{MlChart, MlHost, Model, SamplingMask, Trainer, Worker};
use series::{Rng, judged, series as make_series};

fn model_bits(m: &Model) -> String {
    let bits = |v: f64| if v.is_nan() { f64::NAN } else { v }.to_bits();
    let mut text = format!(
        "{} {} {:016x} {:016x}",
        m.after,
        m.before,
        bits(m.min_dist),
        bits(m.max_dist)
    );
    for &v in m.centers.iter().flatten() {
        text += &format!(" {:016x}", bits(v));
    }
    text
}

#[test]
fn models_and_decisions_are_those_of_c() {
    let golden = include_str!("golden/decisions.txt");
    let mut lines = golden.lines().filter(|l| !l.starts_with('#'));
    let mut cases = 0;
    while let Some(head) = lines.next() {
        let w: Vec<&str> = head.split(' ').collect();
        let case_no: u64 = w[1].parse().unwrap();
        let (kind, mut r) = (case_no % 7, Rng(case_no * 977 + 5));
        let options = [
            ("num samples to diff", w[2]),
            ("max samples to smooth", w[3]),
            ("num samples to lag", w[4]),
            ("max training vectors", w[5]),
            ("dimension anomaly score threshold", w[6]),
            ("dimension anomaly rate suppression window", w[7]),
            ("dimension anomaly rate suppression threshold", w[8]),
            ("number of models per dimension", "6"),
        ];
        let config = config(&options);
        let mut numbers = Rng(case_no + 11);
        let numbers: Vec<u32> = (0..config.max_training_vectors)
            .map(|_| numbers.next() as u32)
            .collect();
        let host = Arc::new(MlHost::default());
        host.start(|| ());

        let mut models = Vec::new();
        for _ in 0..3 {
            let daemon = Daemon::default();
            let mask = SamplingMask::from_numbers(numbers.clone()).unwrap();
            let trainer = Trainer::with_mask(config.clone(), daemon.clone(), None, mask);
            let handle = daemon.add(0, &host, make_series(kind, 1500, &mut r));
            let chart = MlChart::default();
            // a value that changes makes the dimension worth training
            for i in 0..16 {
                chart.is_anomalous(&config, &host, &handle.metric.state, 1, Some(f64::from(i)));
            }
            trainer.enqueue(0, &handle.metric.state);
            trainer.step(&mut Worker::new(0)).unwrap();
            let model = handle.metric.state.models()[0];
            assert_eq!(
                format!("model {}", model_bits(&model)),
                lines.next().unwrap(),
                "{head}"
            );
            models.push(model);
        }

        // the models as ml.db would give them back, with times that are recent enough to be loaded
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as u32;
        let store = Arc::new(MemoryStore::default());
        *store.rows.lock().unwrap() = models
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let after = now - 1000 + i as u32;
                (&Model { after, ..*m }).into()
            })
            .collect();
        let daemon = Daemon::default();
        let trainer = Trainer::new(config.clone(), daemon.clone(), Some(store));
        let handle = daemon.add(0, &host, Vec::new());
        assert!(trainer.load_models(&handle));

        let chart = MlChart::default();
        let mut silenced = false;
        let bits: String = judged(kind, 900, &mut r)
            .into_iter()
            .map(|v| {
                chart.begin();
                let value = (!v.is_nan()).then_some(v);
                let bit = chart.is_anomalous(&config, &host, &handle.metric.state, 1, value);
                chart.end(trainer.counters());
                silenced |= chart.counts().silenced > 0;
                if bit { '1' } else { '0' }
            })
            .collect();
        assert_eq!(
            format!("bits {bits} {silenced}"),
            lines.next().unwrap(),
            "{head}"
        );
        cases += 1;
    }
    assert_eq!(cases, 10);
}

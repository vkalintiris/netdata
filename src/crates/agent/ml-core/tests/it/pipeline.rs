//! Features, k-means and scoring against the C code.
//!
//! The golden files come from a C++ harness linked with `ml/ml_features.cc` and
//! `ml/ml_kmeans.cc` (GCC 14.2, -O2, libstdc++). It generated the inputs as `c_harness` does
//! and printed bit patterns (`pipeline_cases.txt`) or their FNV-1a digest per seed
//! (`pipeline_digests.txt`). The same run also matched every model of 3382 seeds against
//! dlib v19.24.8 `pick_initial_centers()` and `find_clusters_using_kmeans()`.

use nd_ml_core::{FeatureShape, Model, Sample, SamplingMask};

use crate::c_harness::{FNV_START, Rng, fnv, values};

fn mask(seed: u64, target: usize) -> SamplingMask {
    let mut rng = Rng(seed * 77);
    let numbers = (0..target)
        .map(|_| (rng.next() as u32).wrapping_mul(2).wrapping_add(1))
        .collect();
    SamplingMask::from_numbers(numbers).unwrap()
}

fn score_bits(model: &Model, sample: &Sample) -> u64 {
    model.score(sample).unwrap_or(f64::NAN).to_bits()
}

fn bits_of(model: &Model) -> Vec<u64> {
    model
        .centers
        .iter()
        .flatten()
        .chain([&model.min_dist, &model.max_dist])
        .map(|v| v.to_bits())
        .collect()
}

#[test]
fn cases_match_c() {
    let golden = include_str!("../fixtures/pipeline_cases.txt");
    assert!(!golden.is_empty());
    for line in golden.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        let head: Vec<usize> = parts[0]
            .split_whitespace()
            .skip(1)
            .map(|v| v.parse().unwrap())
            .collect();
        let [seed, kind, n, diff, smooth, lag, target] = head[..] else {
            panic!("bad line: {line}");
        };
        let hex = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap();
        let shape = FeatureShape::new(diff, smooth, lag).unwrap();

        let mut samples = Vec::new();
        let mut raw = values(seed as u64, kind as u64, n);
        shape.training_samples(&mut raw, &mask(seed as u64, target), &mut samples);
        let mut features = parts[1].split_whitespace();
        assert_eq!(
            samples.len(),
            features.next().unwrap().parse::<usize>().unwrap(),
            "{line}"
        );
        let digest = samples
            .iter()
            .flatten()
            .fold(FNV_START, |h, v| fnv(h, v.to_bits()));
        assert_eq!(digest, hex(features.next().unwrap()), "features: {line}");

        let model = Model::train(&samples, 1000, 100, 200);
        assert_eq!(model.is_some(), samples.len() >= 2);
        let Some(model) = model else { continue };
        let expected: Vec<u64> = parts[2].split_whitespace().map(hex).collect();
        assert_eq!(bits_of(&model), expected, "model: {line}");

        let mut digest = samples
            .iter()
            .fold(FNV_START, |h, s| fnv(h, score_bits(&model, s)));
        let need = shape.required_values();
        let fresh = values(seed as u64 + 1000, kind as u64, 64);
        for window in fresh.windows(need) {
            let sample = shape.prediction_sample(&mut window.to_vec()).unwrap();
            digest = sample.iter().fold(digest, |h, v| fnv(h, v.to_bits()));
            digest = fnv(digest, score_bits(&model, &sample));
        }
        assert_eq!(digest, hex(parts[3].trim()), "scores: {line}");
    }
}

#[test]
fn random_cases_match_c() {
    let golden = include_str!("../fixtures/pipeline_digests.txt");
    assert!(!golden.is_empty());
    for line in golden.lines() {
        let (seed, expected) = line.split_once(' ').unwrap();
        let seed: u64 = seed.parse().unwrap();

        let mut r = Rng(seed * 31 + 7);
        let kind = r.next() % 4;
        let diff = (r.next() % 2) as usize;
        let smooth = (r.next() % 6) as usize;
        let lag = (r.next() % 6) as usize;
        let span = if seed.is_multiple_of(10) { 20000 } else { 300 };
        let n = diff + smooth.max(1) + lag + (r.next() % span) as usize;
        let target = 2 + (r.next() % 1500) as usize;

        let shape = FeatureShape::new(diff, smooth, lag).unwrap();
        let mut samples = Vec::new();
        shape.training_samples(
            &mut values(seed, kind, n),
            &mask(seed, target),
            &mut samples,
        );
        let mut h = fnv(FNV_START, samples.len() as u64);
        h = samples.iter().flatten().fold(h, |h, v| fnv(h, v.to_bits()));

        let iters = if seed.is_multiple_of(7) {
            seed % 3
        } else {
            1000
        };
        if let Some(model) = Model::train(&samples, iters as u32, 100, 200) {
            h = bits_of(&model).into_iter().fold(h, fnv);
            h = samples.iter().fold(h, |h, s| fnv(h, score_bits(&model, s)));
        }
        assert_eq!(format!("{h:016x}"), expected, "seed {seed}");
    }
}

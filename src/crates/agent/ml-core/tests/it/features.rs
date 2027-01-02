//! The feature tests of `ml/ml-unittest.cc`, and the edges of the shape.

use nd_ml_core::features::smoothing_window;
use nd_ml_core::{FeatureShape, Sample, SamplingMask};

/// Keeps every vector.
fn keep_all() -> SamplingMask {
    SamplingMask::from_numbers(vec![0; 2048]).unwrap()
}

fn train(shape: (usize, usize, usize), values: &[f64]) -> Vec<Sample> {
    let shape = FeatureShape::new(shape.0, shape.1, shape.2).unwrap();
    let mut out = Vec::new();
    shape.training_samples(&mut values.to_vec(), &keep_all(), &mut out);
    out
}

#[test]
fn diff_then_lag() {
    let out = train((1, 1, 1), &[1.0, 3.0, 6.0, 10.0, 15.0, 9.0, 9.0, 9.0, 9.0]);
    let pairs: Vec<[f64; 2]> = out.iter().map(|s| [s[0], s[1]]).collect();
    assert_eq!(
        pairs,
        [
            [2.0, 3.0],
            [3.0, 4.0],
            [4.0, 5.0],
            [5.0, -6.0],
            [-6.0, 0.0],
            [0.0, 0.0],
            [0.0, 0.0]
        ]
    );
}

#[test]
fn smoothing_without_diff_zeroes_the_last_average() {
    let out = train((0, 3, 1), &[3.0, 6.0, 9.0, 12.0, 15.0, 18.0]);
    let pairs: Vec<[f64; 2]> = out.iter().map(|s| [s[0], s[1]]).collect();
    // The averages are 6, 9, 12, 15, and C zeroes the fourth.
    assert_eq!(pairs, [[6.0, 9.0], [9.0, 12.0], [12.0, 0.0]]);
}

#[test]
fn a_zero_window_is_one() {
    assert_eq!(FeatureShape::new(1, 0, 2), FeatureShape::new(1, 1, 2));
}

#[test]
fn shapes_outside_the_configuration_are_refused() {
    assert!(FeatureShape::new(2, 1, 1).is_none());
    assert!(FeatureShape::new(1, 6, 1).is_none());
    assert!(FeatureShape::new(1, 1, 6).is_none());
    assert!(SamplingMask::from_numbers(Vec::new()).is_none());
    assert_eq!(SamplingMask::random(1440).target(), 1440);
}

#[test]
fn short_input_gives_nothing() {
    let shape = FeatureShape::new(1, 3, 5).unwrap();
    assert_eq!(shape.required_values(), 9);
    assert!(train((1, 3, 5), &[1.0; 8]).is_empty());
    assert_eq!(train((1, 3, 5), &[1.0; 9]).len(), 1);
    assert!(shape.prediction_sample(&mut [1.0; 8]).is_none());
    assert!(shape.prediction_sample(&mut [1.0; 9]).is_some());
}

#[test]
fn rows_past_the_lag_are_zero() {
    let shape = FeatureShape::new(0, 1, 1).unwrap();
    let sample = shape.prediction_sample(&mut [5.0, 7.0]).unwrap();
    assert_eq!(sample, [5.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn the_window_depends_on_the_chart_interval() {
    assert_eq!(smoothing_window(1, 1, 3), 3);
    assert_eq!(smoothing_window(2, 1, 3), 1);
    assert_eq!(smoothing_window(1, 1, 0), 1);
}

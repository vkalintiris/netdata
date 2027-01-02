//! The scoring and model tests of `ml/ml-unittest.cc`.

use nd_ml_core::{Model, model_time_clamped, model_time_from_i64};

fn at(v: f64) -> [f64; 6] {
    [v, 0.0, 0.0, 0.0, 0.0, 0.0]
}

fn model(min_dist: f64, max_dist: f64) -> Model {
    Model {
        centers: [at(0.0), at(10.0)],
        min_dist,
        max_dist,
        ..Model::default()
    }
}

#[test]
fn scores_scale_between_the_bounds_and_stop_at_100() {
    let m = model(5.0, 10.0);
    assert_eq!(m.score(&at(5.0)), Some(0.0));
    assert_eq!(m.score(&at(1000.0)), Some(100.0));
    // Below min_dist the score is the distance from it, not negative.
    assert_eq!(model(7.0, 17.0).score(&at(5.0)), Some(20.0));
    // A negative spread is not flat.
    assert_eq!(model(10.0, 5.0).score(&at(1000.0)), Some(100.0));
}

#[test]
fn flat_models_abstain() {
    assert_eq!(model(3.0, 3.0).score(&at(1.0)), None);
    assert_eq!(model(3.0, 3.0 + 3.0 * f64::EPSILON).score(&at(1.0)), None);
    assert_eq!(model(0.0, f64::MIN_POSITIVE).score(&at(1.0)), None);
    assert!(model(3.0, 3.000003).score(&at(1.0)).is_some());
}

#[test]
fn a_score_that_is_no_number_abstains() {
    assert_eq!(model(f64::NAN, 1.0).score(&at(1.0)), None);
    assert_eq!(model(0.0, 1.0).score(&at(f64::NAN)), None);
}

#[test]
fn identical_samples_give_a_flat_model() {
    let trained = Model::train(&[at(4.0); 100], 1000, 0, 100).unwrap();
    assert_eq!(trained.max_dist, trained.min_dist);
    assert_eq!(trained.score(&at(5.0)), None);
    assert!(Model::train(&[at(4.0)], 1000, 0, 100).is_none());
    assert!(Model::train(&[], 1000, 0, 100).is_none());
}

#[test]
fn times_are_clamped_or_refused() {
    assert_eq!(model_time_from_i64(-1), None);
    assert_eq!(model_time_from_i64(1 << 32), None);
    assert_eq!(model_time_from_i64(u32::MAX.into()), Some(u32::MAX));
    assert_eq!(model_time_clamped(-10), 0);
    assert_eq!(model_time_clamped(i64::MAX), u32::MAX);

    let trained = Model::train(&[at(1.0), at(2.0)], 1000, -10, i64::MAX).unwrap();
    assert_eq!((trained.after, trained.before), (0, u32::MAX));
}

//! The rows and the age limits of ml.db.

use nd_ml_core::Model;
use nd_ml_core::storage::{ModelRow, delete_before_cutoff, load_after_cutoff, prune_after_cutoff};

#[test]
fn rows_round_trip_and_bad_times_are_skipped() {
    let model = Model {
        centers: [[1.0; 6], [2.0; 6]],
        min_dist: 1.5,
        max_dist: 9.5,
        after: 3_000_000_000,
        before: u32::MAX,
    };
    let row = ModelRow::from(&model);
    assert_eq!(row.to_model(), Some(model));
    assert_eq!(ModelRow { after: -1, ..row }.to_model(), None);
    assert_eq!(
        ModelRow {
            before: 1 << 32,
            ..row
        }
        .to_model(),
        None
    );
}

#[test]
fn age_limits_are_signed() {
    let model = Model {
        before: 4600,
        ..Model::default()
    };
    assert_eq!(delete_before_cutoff(&model, 18, 10800), 4600 - 18 * 10800);
    assert_eq!(load_after_cutoff(1_000_000, 18, 10800), 1_000_000 - 194_400);
    assert_eq!(prune_after_cutoff(1_000_000, 604_800), 395_200);
}

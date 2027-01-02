// SPDX-License-Identifier: GPL-3.0-or-later
use std::fs;

use nd_base::now_s;
use nd_dbengine::Engine;
use nd_dbengine::engine::OpenError;
use nd_dbengine::format::journal_v1::Transaction;
use nd_dbengine::format::{FileKind, TierDir};

use crate::support::*;

#[test]
fn a_directory_has_one_engine() {
    let temp = tempfile::tempdir().unwrap();
    let (first, tier) = open(config(temp.path(), &[quota(0)]));
    let error = Engine::open(config(temp.path(), &[quota(0)]))
        .err()
        .unwrap();
    assert!(
        matches!(error, OpenError::Locked { tier: 0, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("dbengine"), "{error}");
    first.shutdown();
    // whoever still reads does not keep the directory
    let second = Engine::open(config(temp.path(), &[quota(0)])).unwrap();
    drop((first, tier));
    assert!(Engine::open(config(temp.path(), &[quota(0)])).is_err());
    drop(second);
    // a tier above the first one is no less used
    let dir = temp.path().join("dbengine-tier1");
    fs::create_dir(&dir).unwrap();
    let _held = nd_sys::DirLock::take(&dir).unwrap().unwrap();
    let error = Engine::open(config(temp.path(), &[quota(0); 3]))
        .err()
        .unwrap();
    assert!(
        matches!(error, OpenError::Locked { tier: 1, .. }),
        "{error}"
    );
}

#[test]
fn a_tier_that_cannot_be_opened_leaves_those_below_it() {
    let temp = tempfile::tempdir().unwrap();
    // a file where the directory should be
    fs::write(temp.path().join("dbengine-tier1"), "").unwrap();
    let engine = Engine::open(config(temp.path(), &[quota(0); 3])).unwrap();
    assert!(engine.tier(0).is_some() && engine.tier(1).is_none());
    let missing: Vec<_> = engine.missing_tiers().iter().map(|m| m.tier).collect();
    assert_eq!(missing, [1, 2]);
    // what they hold must not be taken for gone
    assert!(engine.hides_history());
    drop(engine);
    fs::rename(
        temp.path().join("dbengine-tier1"),
        temp.path().join("other"),
    )
    .unwrap();
    // an unfinished index that cannot be removed is no reason
    let dir = temp.path().join("dbengine");
    fs::create_dir(dir.join("journalfile-1-0000000009.njfv2.new")).unwrap();
    let engine = Engine::open(config(temp.path(), &[quota(0); 3])).unwrap();
    assert!(engine.tier(2).is_some() && engine.missing_tiers().is_empty());
    assert!(!engine.hides_history());
    drop(engine);
    // fewer tiers than there are on disk is what was asked for
    let engine = Engine::open(config(temp.path(), &[quota(0)])).unwrap();
    assert!(!engine.hides_history());
    drop(engine);
    // without tier 0 there is nothing to collect to
    fs::remove_dir_all(&dir).unwrap();
    fs::write(&dir, "").unwrap();
    let error = Engine::open(config(temp.path(), &[quota(0); 3]))
        .err()
        .unwrap();
    assert!(matches!(error, OpenError::Tier { tier: 0, .. }), "{error}");
}

/// Ids are only counted up: one near the end of its range, from a damaged journal, must not stop the writer.
#[test]
fn a_transaction_id_at_the_end_of_its_range_does_not_stop_writing() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(config(temp.path(), &[quota(0)]));
    engine.shutdown();
    drop((engine, tier));

    let damaged = Transaction {
        id: u64::MAX - 1,
        extent_offset: 4096,
        extent_size: 512,
        descriptors: Vec::new(),
    };
    let journal = TierDir::new(temp.path().join("dbengine"), false).file(FileKind::Journal, 1);
    let mut bytes = fs::read(&journal).unwrap();
    bytes.extend(damaged.encode());
    fs::write(&journal, bytes).unwrap();

    let start = now_s() - 1000;
    let (engine, tier) = open(config(temp.path(), &[quota(0)]));
    let mut collector = collect(&tier, 0, 1);
    for time in start..start + 100 {
        collector.store(gauge(time, sample(0, time)));
    }
    assert!(collector.finish());
    engine.shutdown();
    drop((engine, tier));

    let (_engine, tier) = open(config(temp.path(), &[quota(0)]));
    assert_eq!(check(&tier, 0, 0, i64::MAX, "after a restart"), 100);
}

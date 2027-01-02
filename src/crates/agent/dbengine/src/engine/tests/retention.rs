// SPDX-License-Identifier: GPL-3.0-or-later
//! What the engine says it has, when files or pages are gone, damaged or deleted.

use std::fs;

use nd_base::now_s;

use super::*;
use crate::engine::file::DataFile;
use crate::format::FileKind;
use crate::format::files::faults::{self, Broken, Fault};

#[test]
fn a_page_that_is_lost_leaves_no_retention() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    let mut collector = collect(&tier, 1);
    (start..start + 10).for_each(|time| collector.store(sample(time, 1.0)));
    drop(collector);
    engine.flush();
    let _broken = Broken::new(&dir, Fault::Write(faults::DISK_FULL));
    for metric in [1, 2] {
        let mut collector = collect(&tier, metric);
        (start + 10..start + 20).for_each(|time| collector.store(sample(time, 1.0)));
    }
    let retention = tier.retention(&id(1)).unwrap();
    assert_eq!((retention.first, retention.last), (start, start + 19));
    // it gives up
    engine.tiers[0].shared.dirty_bytes[0].fetch_add(1 << 30, Relaxed);
    engine.tiers[0].wait_for_room();
    engine.tiers[0].shared.dirty_bytes[0].fetch_sub(1 << 30, Relaxed);
    assert_eq!(of_tier(&engine).pages_lost, 2);
    let retention = tier.retention(&id(1)).unwrap();
    assert_eq!((retention.first, retention.last), (start, start + 9));
    assert_eq!(tier.retention(&id(2)), None);
    // without samples and without users, it is forgotten
    assert!(tier.metric(&id(2)).is_none());
}

/// Some indexed files with the metrics 0 to 108, of which the first has the metric 1000 too.
fn indexed_files(dir: &Path) -> Vec<Arc<DataFile>> {
    let start = now_s() - 100_000;
    let engine = Engine::open(EngineConfig {
        tiers: vec![TierConfig {
            max_disk_bytes: 40 << 20,
            max_retention: None,
        }],
        ..config(dir, 1)
    })
    .unwrap();
    let tier = engine.tier(0).unwrap();
    let mut early = collect(&tier, 1000);
    // before all others, whatever file their first pages are in
    (0..3).for_each(|i| early.store(sample(start - 5000 + i, 1.0)));
    drop(early);
    let mut collectors: Vec<_> = (0..METRICS).map(|n| collect(&tier, n)).collect();
    for time in start..start + 8000 {
        for (n, collector) in collectors.iter_mut().enumerate() {
            let noise = (time * 7919 + n as i64 * 104_729) % 9_999_991;
            collector.store(sample(time, noise as f64));
        }
    }
    drop(collectors);
    engine.flush();
    engine.check_files();
    engine.flush();
    let files = engine.tiers[0].files().to_vec();
    assert!(files.len() > 4 && files[..4].iter().all(|file| file.is_sealed()));
    files
}

#[test]
fn an_index_that_cannot_be_read_forgets_no_metric_and_keeps_no_other() {
    for damaged in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        indexed_files(temp.path());
        let engine = Engine::open(EngineConfig {
            tiers: vec![TierConfig {
                max_disk_bytes: 40 << 20,
                max_retention: None,
            }],
            ..config(temp.path(), 1)
        })
        .unwrap();
        engine.flush();
        let tier = Arc::clone(&engine.tiers[0]);
        let files = tier.files();
        let first = |metric| {
            let entry = tier.registry.get(id(metric).as_bytes())?;
            tier.retention(&entry).map(|retention| retention.first)
        };
        let first_in = |file: &DataFile, metric| {
            let metrics = file.metrics().unwrap();
            let found = metrics
                .iter()
                .find(|(uuid, _)| uuid == id(metric).as_bytes());
            found.map(|(_, first)| *first)
        };
        assert_eq!(first(1000), files[0].first_time());
        let in_third = first_in(&files[2], 3);
        assert!(in_third.is_some());

        let second = tier.dir.file(FileKind::JournalV2, files[1].fileno);
        let kept = temp.path().join("kept");
        fs::rename(&second, &kept).unwrap();
        // a directory in its place is an error of the system, not a missing file
        match damaged {
            true => fs::write(&second, [0; 9000]).unwrap(),
            false => fs::create_dir(&second).unwrap(),
        }
        let lock = nd_sys::DirLock::take(temp.path());
        let mut writer = Writer {
            tier: Arc::clone(&tier),
            active: None,
            last_fileno: 100,
            next_transaction: 1000,
            unsure: Vec::new(),
            undeleted: Vec::new(),
            aging: Default::default(),
            settling: None,
            _lock: lock.unwrap().unwrap(),
        };
        writer.update_retention(&files[0], &files[1..]);
        if damaged {
            // what the file has is lost anyway
            assert_eq!((first(1000), first(3)), (None, in_third));
            assert!(writer.unsure.is_empty());
            continue;
        }
        let bound = files[1].first_time();
        // the one that ended before that file cannot be in it
        assert_eq!((first(1000), first(3)), (None, bound));
        tier.change_files(|files| {
            files.remove(0);
        });
        // later the file can be read
        fs::remove_dir(&second).unwrap();
        fs::rename(&kept, &second).unwrap();
        writer.settle_retention();
        assert_eq!((first(1000), first(3)), (None, first_in(&files[1], 3)));
        assert!(writer.unsure.is_empty());
    }
}

#[test]
fn a_journal_that_is_read_in_part_is_not_indexed_for_good() {
    let temp = tempfile::tempdir().unwrap();
    let files = indexed_files(temp.path());
    let dir = temp.path().join("dbengine");
    // the index is gone, and the journal has errors
    let index = dir.join(FileKind::JournalV2.file_name(files[1].fileno));
    fs::remove_file(&index).unwrap();
    let all = files[1].samples();
    let broken = Broken::new(&dir, Fault::Read(faults::DISK_BROKEN));
    {
        let (engine, _, _) = open(temp.path());
        engine.check_files();
        engine.flush();
        assert!(!index.exists());
    }
    drop(broken);
    let (engine, _, _) = open(temp.path());
    assert_eq!(engine.tiers[0].files()[1].samples(), all);
    assert!(index.exists());
}

/// Backup programs on Windows hold a file for minutes.
#[test]
fn a_pair_that_cannot_be_deleted_is_deleted_later() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, _, _) = open(temp.path());
    // a second tier whose writer does not run
    let dir = open::lock_tier(&engine.shared.config, 1).unwrap().unwrap();
    let mut writer = open::open_tier(&engine.shared, 1, dir).unwrap();
    let file = Arc::clone(&writer.tier.files()[0]);
    let [datafile, journal] =
        [FileKind::Datafile, FileKind::Journal].map(|kind| writer.tier.dir.file(kind, file.fileno));
    // no system deletes a directory as a file
    fs::remove_file(&datafile).unwrap();
    fs::create_dir(&datafile).unwrap();
    writer.delete(&file);
    assert_eq!(writer.undeleted, [file.fileno]);
    // a start of the daemon now finds a whole pair
    assert!(journal.exists());
    writer.delete_again();
    assert!(journal.exists());

    fs::remove_dir(&datafile).unwrap();
    writer.delete_again();
    assert!(!journal.exists() && writer.undeleted.is_empty());
}

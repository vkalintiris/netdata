// SPDX-License-Identifier: GPL-3.0-or-later
//! The clock of a log that has no entry yet.

use crate::support::*;

const PAST: u64 = 1_600_000_000_000_000;

fn write_at(log: &mut Log, message: &[u8], realtime: u64) {
    log.write_entry_with_timestamps(
        &[message],
        next_test_timestamps().with_entry_realtime_usec(realtime),
    )
    .unwrap();
}

/// Returns `(n_entries, head_realtime, tail_realtime)` for every journal file.
fn realtime_bounds(dir: &TempDir) -> Vec<(u64, u64, u64)> {
    journal_file_paths(dir)
        .iter()
        .map(|path| {
            let file = File::from_path(path).expect("journal path should parse");
            let journal = JournalFile::<Mmap>::open(&file, 4096).expect("open journal");
            let header = journal.journal_header_ref();
            (
                header.n_entries,
                header.head_entry_realtime,
                header.tail_entry_realtime,
            )
        })
        .collect()
}

#[test]
fn fresh_seed_zero_keeps_past_event_times() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config().with_fresh_realtime_seed_usec(0)).unwrap();
    write_at(&mut log, b"MESSAGE=event 1", PAST);
    write_at(&mut log, b"MESSAGE=event 2", PAST + 5);
    log.close().unwrap();

    assert_eq!(realtime_bounds(&dir), vec![(2, PAST, PAST + 5)]);
}

#[test]
fn fresh_default_clamps_past_event_time_to_wall_clock() {
    let dir = TempDir::new().unwrap();
    let before = Microseconds::now().get();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    write_at(&mut log, b"MESSAGE=event", PAST);
    log.close().unwrap();

    let bounds = realtime_bounds(&dir);
    assert_eq!(bounds.len(), 1);
    assert!(
        bounds[0].1 > before,
        "an unset seed keeps the wall-clock floor"
    );
}

#[test]
fn fresh_seed_is_a_floor() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(
        dir.path(),
        test_config().with_fresh_realtime_seed_usec(PAST),
    )
    .unwrap();
    write_at(&mut log, b"MESSAGE=below the seed", PAST - 10);
    write_at(&mut log, b"MESSAGE=above the seed", PAST + 100);
    log.close().unwrap();

    assert_eq!(realtime_bounds(&dir), vec![(2, PAST + 1, PAST + 100)]);
}

#[test]
fn existing_tail_wins_over_fresh_seed() {
    let dir = TempDir::new().unwrap();
    let config = test_config().with_fresh_realtime_seed_usec(0);
    let mut log = Log::new(dir.path(), config.clone()).unwrap();
    write_at(&mut log, b"MESSAGE=first run", PAST);
    log.close().unwrap();

    let mut log = Log::new(dir.path(), config).unwrap();
    write_at(&mut log, b"MESSAGE=second run, older", PAST - 10);
    log.close().unwrap();

    let tails: Vec<u64> = realtime_bounds(&dir).iter().map(|b| b.2).collect();
    assert_eq!(tails.iter().max(), Some(&(PAST + 1)));
}

#[test]
fn fresh_seed_keeps_duplicate_and_out_of_order_clamping() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config().with_fresh_realtime_seed_usec(0)).unwrap();
    write_at(&mut log, b"MESSAGE=a", PAST);
    write_at(&mut log, b"MESSAGE=b duplicate", PAST);
    write_at(&mut log, b"MESSAGE=c older", PAST - 50);
    log.close().unwrap();

    assert_eq!(realtime_bounds(&dir), vec![(3, PAST, PAST + 2)]);
}

#[test]
fn fresh_seed_zero_keeps_wall_clock_for_omitted_realtime() {
    let dir = TempDir::new().unwrap();
    let before = Microseconds::now().get();
    let mut log = Log::new(dir.path(), test_config().with_fresh_realtime_seed_usec(0)).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=no realtime"]).unwrap();
    log.close().unwrap();

    let bounds = realtime_bounds(&dir);
    assert_eq!(bounds.len(), 1);
    assert!(bounds[0].1 >= before);
}

#[test]
fn fresh_seed_outside_systemd_realtime_range_is_rejected() {
    for seed in [u64::MAX, (1 << 55) - 1] {
        let dir = TempDir::new().unwrap();
        let result = Log::new(
            dir.path(),
            test_config().with_fresh_realtime_seed_usec(seed),
        );
        let Err(error) = result else {
            panic!("seed {seed} must be rejected");
        };
        assert!(matches!(error, WriterError::InvalidConfig(_)), "{error:?}");
    }
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(
        dir.path(),
        test_config().with_fresh_realtime_seed_usec((1 << 55) - 2),
    )
    .unwrap();
    write_at(&mut log, b"MESSAGE=at the limit", 1);
    log.close().unwrap();
    let bounds = realtime_bounds(&dir);
    assert_eq!(bounds, vec![(1, (1 << 55) - 1, (1 << 55) - 1)]);
}

#[test]
fn empty_eager_file_keeps_fresh_seed() {
    let dir = TempDir::new().unwrap();
    let config = test_config().with_fresh_realtime_seed_usec(PAST);
    let log = Log::new(
        dir.path(),
        config.clone().with_open_mode(LogOpenMode::Eager),
    )
    .unwrap();
    log.close().unwrap();
    assert_eq!(
        realtime_bounds(&dir),
        vec![(0, 0, 0)],
        "the eager close must leave one zero-entry file"
    );

    // The zero-entry file has no tail realtime, so the seed stays the floor.
    let mut log = Log::new(dir.path(), config).unwrap();
    write_at(&mut log, b"MESSAGE=below the seed", PAST - 10);
    log.close().unwrap();

    let tails: Vec<u64> = realtime_bounds(&dir).iter().map(|b| b.2).collect();
    assert_eq!(tails.iter().max(), Some(&(PAST + 1)));
}

/// A journald-rotated empty file copies the previous tail seqnum but has zero
/// clocks. Chain startup keeps sequence identity from it but takes the clock
/// floor from the newest file with entries, on a seqnum tie or when the empty
/// file is newer.
#[test]
fn chain_clock_comes_from_file_with_entries() {
    const REALTIME: u64 = 1_700_000_000_000_000;
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    for bump in [0u64, 1] {
        let dir = TempDir::new().unwrap();
        let mut log = Log::new(
            dir.path(),
            test_config().with_fresh_realtime_seed_usec(PAST),
        )
        .unwrap();
        write_at(&mut log, b"MESSAGE=tail", REALTIME);
        log.close().unwrap();
        let paths = journal_file_paths(&dir);
        assert_eq!(paths.len(), 1);
        let data = fs::read(&paths[0]).unwrap();
        let tail_seqnum = u64_at(&data, 160);
        let mut empty = data.clone();
        empty[152..160].copy_from_slice(&0u64.to_le_bytes()); // n_entries
        empty[160..168].copy_from_slice(&(tail_seqnum + bump).to_le_bytes());
        for at in [168, 176, 184, 192, 200] {
            empty[at..at + 8].copy_from_slice(&0u64.to_le_bytes());
        }
        empty[56..72].fill(0); // tail boot ID
        let seqnum_id = uuid::Uuid::from_slice(&data[72..88]).unwrap();
        let name = format!(
            "system@{}-{:016x}-{:016x}.journal",
            seqnum_id.as_simple(),
            0,
            0
        );
        fs::write(paths[0].with_file_name(name), &empty).unwrap();

        let mut log = Log::new(
            dir.path(),
            test_config().with_fresh_realtime_seed_usec(PAST),
        )
        .unwrap();
        write_at(&mut log, b"MESSAGE=below tail", REALTIME - 10);
        log.close().unwrap();
        let newest = journal_file_paths(&dir)
            .iter()
            .map(|path| fs::read(path).unwrap())
            .filter(|b| u64_at(b, 152) > 0)
            .map(|b| (u64_at(&b, 160), u64_at(&b, 192)))
            .max()
            .unwrap();
        assert_eq!(
            newest,
            (tail_seqnum + bump + 1, REALTIME + 1),
            "bump={bump}"
        );
    }
}

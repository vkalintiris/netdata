// SPDX-License-Identifier: GPL-3.0-or-later
//! Two questions about a database on a disk. Give it a copy: an engine that opens a database changes it.
//!
//! `cargo run --release -p nd-dbengine --example disk -- answers CACHE_DIRECTORY` prints a line for each metric of each tier:
//! its retention, and a checksum of all its points. Two systems that read the same database print the same.
//!
//! `cargo run --release -p nd-dbengine --example disk -- parallel TIER_DIRECTORY` reads the largest datafile at random places
//! with more and more threads, side by side and one after the other. Where both are equally fast, the system does not
//! read one file in parallel.

use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use std::{fs, thread};

use nd_base::{Seconds, StoragePoint};
use nd_dbengine::format::recovery::{Event, Options};
use nd_dbengine::format::{Extents, FileKind, MetricTable, TierDir, recover};
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_storage::Priority;
use uuid::Uuid;

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    match &arguments[..] {
        [what, directory] if what == "answers" => answers(Path::new(directory)),
        [what, directory] if what == "parallel" => parallel(Path::new(directory)),
        _ => Err("usage: disk answers CACHE_DIRECTORY | disk parallel TIER_DIRECTORY".into()),
    }
}

fn answers(directory: &Path) -> Result<(), Box<dyn Error>> {
    let names = [
        "dbengine",
        "dbengine-tier1",
        "dbengine-tier2",
        "dbengine-tier3",
        "dbengine-tier4",
    ];
    let directories: Vec<_> = names
        .iter()
        .map(|name| directory.join(name))
        .take_while(|directory| directory.is_dir())
        .collect();
    let now_s = nd_base::now_s();
    let mut metrics = Vec::new();
    for (tier, directory) in directories.iter().enumerate() {
        let options = Options {
            tier,
            target_datafile_size: u64::MAX,
            journal_integrity_check: true,
            now_s,
        };
        let mut table = MetricTable::default();
        let found = recover(&TierDir::new(directory, true), options, &mut table)?;
        let problems = found
            .events
            .iter()
            .filter(|e| !matches!(e, Event::JournalV2Written(_)));
        problems.for_each(|event| eprintln!("tier {tier}: {event:?}"));
        let mut ids: Vec<_> = table.0.into_keys().collect();
        ids.sort_unstable();
        metrics.push(ids);
    }

    let tiers = vec![TierConfig::default(); directories.len()];
    let engine = Engine::open(EngineConfig::new(directory, tiers))?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    for (number, ids) in metrics.iter().enumerate() {
        let tier = engine.tier(number).ok_or("a tier cannot be opened")?;
        for id in ids {
            let id = Uuid::from_bytes(*id);
            let Some(metric) = tier.metric(&id) else {
                writeln!(out, "{number} {id} none")?;
                continue;
            };
            let mut cursor = metric.query(0, Seconds::MAX, Priority::Normal);
            let mut checksum = crc32fast::Hasher::new();
            let mut count = 0;
            while let Some(point) = cursor.next() {
                count += 1;
                add(&mut checksum, &point);
            }
            let (first, last) = metric.retention().map_or((0, 0), |r| (r.first, r.last));
            let checksum = checksum.finalize();
            writeln!(out, "{number} {id} {first} {last} {count} {checksum:08x}")?;
        }
    }
    out.flush()?;
    let read: Vec<_> = engine
        .statistics()
        .tiers
        .iter()
        .map(|t| (t.extents_read, t.read_errors))
        .collect();
    eprintln!("extents read and errors of each tier: {read:?}");
    Ok(())
}

fn add(checksum: &mut crc32fast::Hasher, point: &StoragePoint) {
    for value in [point.min, point.max, point.sum, point.counter] {
        // one NaN is as good as another
        let value = if value.is_nan() { f64::NAN } else { value };
        checksum.update(&value.to_bits().to_le_bytes());
    }
    checksum.update(&point.start_time.to_le_bytes());
    checksum.update(&point.end_time.to_le_bytes());
    checksum.update(&point.count.to_le_bytes());
    checksum.update(&point.anomaly_count.to_le_bytes());
    checksum.update(format!("{:?}", point.flags).as_bytes());
}

const PIECE: u64 = 64 << 10;
const TIME: Duration = Duration::from_secs(2);

fn parallel(directory: &Path) -> Result<(), Box<dyn Error>> {
    let size = |fileno| {
        let path = directory.join(FileKind::Datafile.file_name(fileno));
        fs::metadata(path).map_or(0, |file| file.len())
    };
    let names =
        fs::read_dir(directory)?.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    let numbers = names.filter_map(|name| {
        name.strip_prefix("datafile-1-")?
            .strip_suffix(".ndf")?
            .parse()
            .ok()
    });
    let fileno: u32 = numbers
        .max_by_key(|&fileno| size(fileno))
        .ok_or("no datafile")?;
    let pieces = size(fileno) / PIECE;
    if pieces == 0 {
        return Err("the datafiles are too small".into());
    }
    println!(
        "datafile {fileno}, {} MiB, pieces of {} KiB",
        size(fileno) >> 20,
        PIECE >> 10
    );
    println!("cache    threads  side by side/s  one after the other/s");
    for (name, direct) in [("none", true), ("system", false)] {
        let extents = Extents::open(&TierDir::new(directory, direct), fileno)?;
        for threads in [1, 2, 4, 8, 16] {
            let side_by_side = reads(&extents, pieces, threads, None)?;
            let in_turn = reads(&extents, pieces, threads, Some(&Mutex::new(())))?;
            println!("{name:<8} {threads:>7}  {side_by_side:>14}  {in_turn:>21}");
        }
    }
    Ok(())
}

/// How many pieces these threads read in a second. With a lock, one after the other.
fn reads(
    extents: &Extents,
    pieces: u64,
    threads: u64,
    lock: Option<&Mutex<()>>,
) -> io::Result<u64> {
    let count = AtomicU64::new(0);
    let start = Instant::now();
    thread::scope(|scope| {
        let readers: Vec<_> = (0..threads)
            .map(|thread| {
                let count = &count;
                scope.spawn(move || {
                    let mut random = (thread + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    while start.elapsed() < TIME {
                        random = random
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1);
                        let _turn = lock.map(|lock| lock.lock().unwrap_or_else(|e| e.into_inner()));
                        extents.read((random >> 33) % pieces * PIECE, PIECE as u32)?;
                        count.fetch_add(1, Relaxed);
                    }
                    Ok(())
                })
            })
            .collect();
        readers.into_iter().try_for_each(|reader| {
            reader
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("a reader panicked")))
        })
    })?;
    Ok((count.load(Relaxed) as f64 / start.elapsed().as_secs_f64()) as u64)
}

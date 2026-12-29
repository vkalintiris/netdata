// SPDX-License-Identifier: GPL-3.0-or-later
//! Random data in the storage engine of the daemon and in the fake one of `nd-promql`: the same spans, and the same
//! answer to each operation of a cursor.

mod common;

use std::sync::Arc;

use common::{Daemon, Meta};
use nd_base::{DbMode, SnFlags};
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_promql::{
    fake::{Fake, StoredPage, StoredSlot},
    stop::Stop,
    storage::*,
};
use nd_promql_store::Samples;
use nd_storage::Sample as Stored;
use uuid::Uuid;

const GUID: &str = "3d9e1c7a-52b4-4f0d-8a1e-6c2b9f4d7e10";

const BATCHES: u64 = 4;
const CASES: u64 = 250;

struct Random(u64);
impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % limit
    }
    fn within(&mut self, a: i64, b: i64) -> i64 {
        a + self.below((b - a + 1) as u64) as i64
    }
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

fn pages(r: &mut Random, tier: usize, counter: bool, least: i64) -> Vec<StoredPage> {
    let base = [1u32, 10, 60][tier];
    let mut cadence = if r.one_in(6) { [2, 5, 30][tier] } else { base };
    let (mut time, mut out) = (r.within(1, 500), Vec::new());
    if r.one_in(2) {
        time = (time / i64::from(base) + 1) * i64::from(base);
    }
    let mut sum: Option<f64> = None;
    let max = [60, 28, 5][tier];
    for _ in 0..r.within(1, [12, 5, 4][tier]) {
        if r.one_in(8) {
            cadence = [1u32, 2, 10, 20, 60][r.within(0, 4) as usize];
        }
        let native = counter && !r.one_in(3);
        let n = r.within(least, max) as usize;
        let mut slots: Vec<StoredSlot> = (0..n)
            .map(|i| {
                if i > 0 && r.one_in(6) {
                    return StoredSlot::empty();
                }
                let count = if tier == 0 { 1 } else { r.within(1, 4) as u32 };
                let mut v = r.within(0, 100) as f64;
                if !native && r.one_in(4) {
                    v = -v;
                }
                StoredSlot {
                    sum: Some(v),
                    count,
                    reset: native && r.one_in(12),
                    bad: false,
                }
            })
            .collect();
        if n > 1 && r.one_in(3) {
            slots[0].reset = false;
        }
        let start = native.then(|| *sum.get_or_insert(0.0));
        if let Some(sum) = &mut sum {
            for s in &slots {
                if s.reset {
                    *sum = 0.0
                }
                if let Some(v) = s.sum {
                    *sum += v.abs() / f64::from(s.count) * f64::from(cadence)
                }
            }
        }
        let last = time + (n as i64 - 1) * i64::from(cadence);
        out.push(StoredPage {
            first: time,
            cadence,
            start,
            slots,
        });
        time = last
            + if r.one_in(3) {
                r.within(1, 120)
            } else {
                i64::from(cadence)
            };
        if time > 900 {
            break;
        }
    }
    out
}

fn store(engine: &Engine, tier: usize, id: Uuid, pages: &[StoredPage]) {
    if pages.is_empty() {
        return;
    }
    let t = engine.tier(tier).unwrap();
    let mut c = t
        .metric_or_create(&id, pages[0].cadence, 0)
        .collect(pages[0].cadence, &t.group(0));
    for p in pages {
        c.set_update_every(p.cadence);
        for (i, s) in p.slots.iter().enumerate() {
            let mut flags = SnFlags::NOT_ANOMALOUS;
            if p.start.is_some() {
                flags = flags.with(SnFlags::COUNTER_SOURCE);
            }
            if s.reset {
                flags = flags.with(SnFlags::RESET);
            }
            let v = s.sum.unwrap_or(f64::NAN);
            let mean = v / f64::from(s.count.max(1));
            let time = p.first + i as i64 * i64::from(p.cadence);
            c.store(
                Stored {
                    end_time: time as _,
                    sum: v,
                    min: mean,
                    max: mean,
                    count: s.count,
                    anomaly_count: 0,
                    flags,
                }
                .at(time),
            );
        }
        c.flush();
    }
}
trait At {
    fn at(self, s: i64) -> Self;
}
impl At for Stored {
    fn at(mut self, s: i64) -> Self {
        self.end_time = (s as u64 * 1_000_000) as _;
        self
    }
}

fn near(a: &Result<Next, CursorError>, b: &Result<Next, CursorError>) -> bool {
    match (a, b) {
        (Ok(Next::Sample(a)), Ok(Next::Sample(b))) => {
            a.time_ms == b.time_ms
                && match (a.value, b.value) {
                    (Some(a), Some(b)) => {
                        (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-6 * (1.0 + a.abs())
                    }
                    (a, b) => a.is_none() && b.is_none(),
                }
        }
        _ => a == b,
    }
}

fn case(seed: u64, real: &Samples, tiers: &[Vec<StoredPage>], id: Uuid, counter: bool) -> bool {
    let fake = Fake::start();
    let metric = fake
        .host(GUID)
        .context("c")
        .instance("i")
        .metric("m")
        .set_uuid(Some(*id.as_bytes()))
        .set_counter(counter);
    for (t, p) in tiers.iter().enumerate() {
        if !p.is_empty() {
            metric.set_pages(t, p.clone());
        }
    }
    let mut r = Random(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
    let start = r.within(1, 700);
    let end = r.within(start, 1000);
    let resolution = r.one_in(3).then(|| Resolution {
        max_cadence_s: r.within(1, 100) as u32,
        last_ms: r.within(start * 1000, end * 1000),
        fine_tail: r.one_in(2),
    });
    let request = SeriesRequest {
        start_ms: start * 1000,
        end_ms: end * 1000,
        counter,
        tier: r.one_in(6).then(|| r.below(3) as u32),
        resolution,
        settled_s: match r.below(3) {
            0 => i64::MIN,
            1 => r.within(1, 1000),
            _ => i64::MAX,
        },
        only_presence: false,
    };
    let stop = Stop::never();
    let a = Series::open(&fake.agent(), GUID.as_bytes(), id, &request, &stop).unwrap();
    let b = Series::open(real, GUID.as_bytes(), id, &request, &stop).unwrap();
    // the choice itself
    let asked = SpanRequest {
        first: start,
        last: end,
        last_evaluation: resolution.map_or(0, |r| r.last_ms.div_euclid(1000)),
        tier: request.tier,
        max_cadence: resolution.map_or(0, |r| r.max_cadence_s),
        fine_tail: resolution.is_some_and(|r| r.fine_tail),
        counter,
        only_presence: false,
    };
    let sa = fake
        .agent()
        .open(GUID.as_bytes(), &id, &asked, &stop)
        .unwrap()
        .map(|s| format!("{:?}", s.spans()));
    let sb = real
        .open(GUID.as_bytes(), &id, &asked, &stop)
        .unwrap()
        .map(|s| format!("{:?}", s.spans()));
    assert_eq!(sa, sb, "seed {seed}: spans; {asked:?} {tiers:?}");
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    let (ga, gb) = (ReadGroup::new(&fake.agent()), ReadGroup::new(real));
    let mut cs: Vec<_> = (0..r.within(1, 3))
        .map(|_| {
            let s = r.within(request.start_ms, request.end_ms);
            let o = CursorOptions {
                start_ms: s,
                end_ms: r.within(s, request.end_ms),
                pin_window: r.one_in(2),
                absolute: r.one_in(3),
            };
            (a.cursor(&ga, o), b.cursor(&gb, o), o, s, s - 1, 0i64)
        })
        .collect();
    for call in 0..80 {
        let at = r.below(cs.len() as u64) as usize;
        let (a, b, o, from, to, ru) = &mut cs[at];
        let what = format!("seed {seed} call {call} cursor {at} {o:?}");
        let mut n = r.within(*from - 2000, *to + 30_000);
        if r.one_in(2) {
            n = n / 1000 * 1000
        }
        n = match r.below(12) {
            0 => *from,
            1 => *from + 1,
            2 => *to,
            3 => *to + 1,
            _ => n,
        };
        let until = n.min(o.end_ms);
        match r.below(8) {
            k @ 0..4 => {
                let until = if r.one_in(3) {
                    o.end_ms
                } else {
                    until.max(*to)
                };
                for _ in 0..r.within(1, 60) {
                    let (x, y) = if k == 0 {
                        (
                            a.next_releasing(until, &stop),
                            b.next_releasing(until, &stop),
                        )
                    } else {
                        (a.next(until, &stop), b.next(until, &stop))
                    };
                    assert!(
                        near(&x, &y),
                        "{what} next({until}): {x:?} {y:?} {:?}\n{:?}\n{tiers:?}",
                        b.error(),
                        sa
                    );
                    match x {
                        Ok(Next::Sample(s)) => {
                            *to = (*to).max(s.time_ms);
                            if a.is_window_empty() {
                                *from = s.time_ms + 1
                            }
                        }
                        Ok(Next::Later) => {
                            *to = (*to).max(until);
                            break;
                        }
                        _ => {
                            *to = o.end_ms;
                            break;
                        }
                    }
                }
            }
            4 => {
                let (x, y) = (a.release(until, &stop), b.release(until, &stop));
                assert_eq!(x, y, "{what} release({until}) {:?}", b.error());
                if until > *from {
                    *from = until;
                    *to = (*to).max(until - 1)
                }
            }
            5 => {
                let (x, y) = (a.replay(n, &stop), b.replay(n, &stop));
                assert_eq!(x, y, "{what} replay({n}) {:?}", b.error());
                if x.is_ok() {
                    *ru = n
                }
            }
            _ => {
                *ru = until.max(*ru);
                for _ in 0..r.within(1, 60) {
                    let (x, y) = (a.replay_next(*ru, &stop), b.replay_next(*ru, &stop));
                    assert!(
                        near(&x, &y),
                        "{what} replay_next({ru}): {x:?} {y:?} {:?}\n{:?}\n{tiers:?}",
                        b.error(),
                        sa
                    );
                    if !matches!(x, Ok(Next::Sample(_))) {
                        break;
                    }
                }
            }
        }
        let (u, v) = (a.usage(), b.usage());
        assert_eq!(
            (u.points, u.folds, u.pages, u.readers),
            (v.points, v.folds, v.pages, v.readers),
            "{what} usage"
        );
    }
    true
}

/// Each batch has another engine: with and without compression, with a small cache, flushed, and opened again.
#[test]
fn the_engine_answers_as_the_fake_one() {
    let directory = tempfile::tempdir().unwrap();
    let hosts = Daemon::new(directory.path().join("hosts"), Arc::new(Meta::default()), 1);
    hosts.host(GUID, "fixture", DbMode::DbEngine, 1);
    let mut with_data = 0;
    for batch in 0..BATCHES {
        let directory = tempfile::tempdir().unwrap();
        let tier = TierConfig::default();
        let config = || {
            let mut config = EngineConfig::new(directory.path(), vec![tier; 3]);
            config.direct_io = false;
            config.reader_threads = 2;
            config.raw_pages = batch % 3 == 0;
            if batch % 4 == 0 {
                // Smaller than the data of a batch needs, but not so small that pages that wait for the disk are dropped.
                config.page_cache_bytes = 1 << 20;
            }
            config
        };
        let mut engine = Engine::open(config()).unwrap();
        let mut cases = Vec::new();
        for n in 0..CASES {
            let seed = batch * CASES + n + 1;
            let mut r = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            for _ in 0..5 {
                r.below(2);
            }
            let counter = r.one_in(2);
            let only = r.below(6) as usize;
            let tiers: Vec<_> = (0..3)
                .map(|t| {
                    if only == t || only > 2 {
                        pages(&mut r, t, counter, 2)
                    } else {
                        Vec::new()
                    }
                })
                .collect();
            let id = Uuid::from_u128((seed as u128) << 64 | seed as u128);
            for (t, p) in tiers.iter().enumerate() {
                store(&engine, t, id, p);
            }
            cases.push((seed, tiers, id, counter));
        }
        match batch % 3 {
            0 => {}
            1 => engine.flush(),
            _ => {
                engine.shutdown();
                drop(engine);
                engine = Engine::open(config()).unwrap();
            }
        }
        let real = Samples::new(hosts.hosts.clone(), Arc::new(engine));
        for (seed, tiers, id, counter) in &cases {
            with_data += u64::from(case(*seed, &real, tiers, *id, *counter));
        }
    }
    // Most cases must reach the cursors, or the comparison says little.
    assert!(with_data > BATCHES * CASES / 2, "{with_data}");
}

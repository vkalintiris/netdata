// SPDX-License-Identifier: GPL-3.0-or-later
//! Random pages and calls, against a reference that is simple to read.

use super::*;
use nd_test::Random;

/// Pages of one tier in a part of the seconds 1 to 900.
fn random_pages(random: &mut Random, tier: usize, counter: bool, bad: bool) -> Vec<StoredPage> {
    let cadence = [1, 10, 60][tier];
    let cadence = if tier == 0 && random.once_in(5) {
        5
    } else {
        cadence
    };
    let step = i64::from(cadence);
    // Finer tiers keep the newer part.
    let mut time = random.within(1, [600, 300, 60][tier]);
    let end = random.within(time, 900);
    let mut pages = Vec::new();
    // An old format, and from some time on perhaps the new one.
    let changes = random.within(1, 1200);
    while time <= end {
        time += (step - time % step) % step;
        let native = counter && time > changes;
        let slots = (0..random.within(1, 40)).map(|_| {
            let count = if random.once_in(9) { 1 } else { cadence };
            let sum = random.within(-40, 200) as f64 / 4.0 * f64::from(count);
            StoredSlot {
                sum: (!random.once_in(8)).then_some(sum),
                count,
                reset: random.once_in(20),
                bad: bad && random.once_in(150),
            }
        });
        let page = StoredPage {
            first: time,
            cadence,
            start: native.then_some(time as f64),
            slots: slots.collect(),
        };
        time += page.slots.len() as i64 * step;
        pages.push(page);
        if random.once_in(4) {
            time += random.within(1, 4 * step);
        }
    }
    pages
}

#[derive(Clone, Copy, Debug)]
enum What {
    Slot(Option<f64>),
    /// Nothing is stored from the time of the entry to this second.
    Hole(i64),
    Bad,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    time: i64,
    what: What,
}

/// All that a cursor can give, in its order.
fn entries(
    tiers: &[Vec<StoredPage>],
    spans: &[SeriesSpan],
    request: &SeriesRequest,
    options: &CursorOptions,
) -> Vec<Entry> {
    let first = first_second(options.start_ms);
    let last = floor_seconds(options.end_ms.min(request.end_ms));
    // The counter is folded from the start of the series.
    let mut from = if request.counter { 0 } else { first };
    let mut counter = None;
    let mut entries = Vec::new();
    for (at, span) in spans.iter().enumerate() {
        let mut slots: Vec<(i64, &StoredPage, usize)> = Vec::new();
        let slots_of = |span: &SeriesSpan| {
            let pages = tiers[span.tier as usize].iter();
            pages.flat_map(|page| {
                let time = move |at: usize| page.first + at as i64 * i64::from(page.cadence);
                (0..page.slots.len()).map(move |at| (time(at), page, at))
            })
        };
        if let Some(coarse) = at.checked_sub(1).map(|at| &spans[at])
            && coarse.boundary > 0
        {
            let time = coarse.last + i64::from(coarse.boundary);
            let has_value = |(slot, page, at): &(i64, &StoredPage, usize)| {
                *slot == time && page.slots[*at].sum.is_some() && page.cadence == coarse.cadence
            };
            if let Some(slot) = slots_of(coarse).find(has_value)
                && from <= time
            {
                slots.push(slot);
                from = time + 1;
            }
        }
        let own = |slot: &(i64, &StoredPage, usize)| {
            from.max(span.first) <= slot.0 && slot.0 <= span.last
        };
        slots.extend(slots_of(span).filter(own));
        for (time, page, at) in slots {
            let slot = &page.slots[at];
            // The start of the counter is on its first page, and a bad slot hides it up to the next reset.
            let hides_start = request.counter && counter.is_none() && page.start.is_some() && {
                let mut before = page.slots[..at].iter().rev();
                before
                    .find(|slot| slot.bad || slot.reset)
                    .is_some_and(|slot| slot.bad)
            };
            let what = if slot.bad || hides_start {
                What::Bad
            } else if !request.counter {
                What::Slot(slot.sum.map(|sum| sum / f64::from(slot.count)))
            } else {
                let counter = counter.get_or_insert_with(|| fold(page, at, page.start, true));
                *counter = fold_slot(page, at, *counter, options.absolute || page.start.is_some());
                What::Slot(slot.sum.map(|_| *counter))
            };
            entries.push(Entry { time, what });
        }
        let mut covered = span.first;
        for page in &tiers[span.tier as usize] {
            let end = page.first - 1;
            let cadence = i64::from(page.cadence);
            let length = page.first - covered;
            if length >= cadence {
                let time = (covered + length % cadence).max(first).max(from);
                if time <= end.min(span.last) {
                    let what = What::Hole(end.min(span.last));
                    entries.push(Entry { time, what });
                }
            }
            covered = covered.max(page.first + (page.slots.len() as i64 - 1) * cadence + 1);
        }
    }
    if let Some(span) = spans.last() {
        let cadence = i64::from(span.cadence);
        let stored_to = tiers[span.tier as usize].last().expect("a page").last();
        // A coarse slot can come one cadence late.
        let late = if span.tier == 0 { 0 } else { cadence };
        let hole = stored_to + cadence + late;
        let time = hole.max(first);
        if hole <= request.settled_s && time <= last {
            let what = What::Hole(last);
            entries.push(Entry { time, what });
        }
    }
    entries.sort_by_key(|entry| entry.time);
    entries.retain(|entry| {
        let failed_before = request.counter && matches!(entry.what, What::Bad);
        (first <= entry.time || failed_before) && entry.time <= last
    });
    if first > last {
        entries.clear();
    }
    entries
}

fn fold(page: &StoredPage, slots: usize, start: Option<f64>, absolute: bool) -> f64 {
    let Some(start) = start else { return 0.0 };
    (0..slots).fold(start, |counter, at| fold_slot(page, at, counter, absolute))
}

fn fold_slot(page: &StoredPage, at: usize, counter: f64, absolute: bool) -> f64 {
    let slot = &page.slots[at];
    let counter = if slot.reset { 0.0 } else { counter };
    let Some(sum) = slot.sum else { return counter };
    let sum = if absolute { sum.abs() } else { sum };
    counter + sum / f64::from(slot.count) * f64::from(page.cadence)
}

/// What a cursor must do, said with a list of all samples.
struct Reference {
    entries: Vec<Entry>,
    /// The number of entries that `next` has passed.
    passed: usize,
    from_ms: i64,
    to_ms: i64,
    end_ms: i64,
    /// The start of the replay, and the number of samples that it has given.
    replay: Option<(i64, usize)>,
    failed: bool,
}

type Answer = Result<Option<(i64, Option<f64>)>, CursorError>;

impl Reference {
    fn next(&mut self, until_ms: i64) -> Result<Next, CursorError> {
        if self.failed {
            return Err(CursorError::Read);
        }
        let Some(entry) = self.entries.get(self.passed) else {
            self.to_ms = self.end_ms;
            return Ok(Next::End);
        };
        let time_ms = entry.time * 1000;
        let value = match entry.what {
            What::Bad if time_ms < self.from_ms || time_ms <= until_ms => {
                self.failed = true;
                return Err(CursorError::Read);
            }
            _ if time_ms > until_ms => {
                self.to_ms = until_ms;
                return Ok(Next::Later);
            }
            What::Slot(value) => value,
            _ => None,
        };
        self.passed += 1;
        self.to_ms = time_ms;
        Ok(Next::Sample(Sample { time_ms, value }))
    }

    fn release(&mut self, from_ms: i64) -> Result<(), CursorError> {
        if self.failed {
            return Err(CursorError::Read);
        }
        if from_ms <= self.from_ms {
            return Ok(());
        }
        if from_ms > self.to_ms {
            while let Some(entry) = self.entries.get(self.passed)
                && entry.time * 1000 < from_ms
            {
                if let What::Bad = entry.what {
                    self.failed = true;
                    return Err(CursorError::Read);
                }
                self.passed += 1;
            }
            // `next` is behind the hole, so the window that is empty now does not have the rest of it.
            for entry in &mut self.entries[..self.passed] {
                if let What::Hole(end) = &mut entry.what {
                    *end = entry.time;
                }
            }
            self.to_ms = from_ms - 1;
        }
        self.from_ms = from_ms;
        self.replay = None;
        Ok(())
    }

    fn replay(&mut self, first_ms: i64) -> Result<(), CursorError> {
        if self.failed {
            return Err(CursorError::Read);
        }
        if first_ms < self.from_ms || first_ms > self.from_ms.max(self.to_ms) {
            return Err(CursorError::OutsideWindow);
        }
        // Behind the last read there is nothing, and a replay that starts there stays empty.
        let is_empty = first_ms > self.to_ms;
        self.replay = Some((if is_empty { i64::MAX } else { first_ms }, 0));
        Ok(())
    }

    fn replay_next(&mut self, until_ms: i64) -> Answer {
        if self.failed {
            return Err(CursorError::Read);
        }
        let Some((first_ms, given)) = self.replay else {
            return Err(CursorError::NoReplay);
        };
        let from = ceil_seconds(self.from_ms);
        let mut window = self.entries[..self.passed].iter().filter_map(|entry| {
            let (time, value) = match entry.what {
                What::Slot(value) => (entry.time, value),
                // The kept part of a hole is a hole.
                What::Hole(end) => (
                    Some(entry.time.max(from)).filter(|time| *time <= end)?,
                    None,
                ),
                What::Bad => unreachable!("the cursor has failed"),
            };
            let inside = first_ms <= time * 1000 && time * 1000 <= until_ms.min(self.to_ms);
            inside.then_some((time * 1000, value))
        });
        let found = window.nth(given);
        self.replay = Some((first_ms, given + usize::from(found.is_some())));
        Ok(found)
    }
}

fn answer(next: Result<Next, CursorError>) -> Answer {
    match next? {
        Next::Sample(sample) => Ok(Some((sample.time_ms, sample.value))),
        Next::End => Ok(None),
        Next::Later => panic!("a replay has no `Later`"),
    }
}

/// One case: random data, and random calls to some cursors of one series in one group.
fn random_case(seed: u64) {
    let fake = Fake::start();
    let mut random = Random::new(seed);
    let (counter, bad) = (random.once_in(2), random.once_in(6));
    let metric = metric(&fake, counter);
    let mut tiers = vec![Vec::new(); 3];
    let only = random.below(6);
    for (tier, pages) in tiers.iter_mut().enumerate() {
        if only == tier || only > 2 {
            *pages = random_pages(&mut random, tier, counter, bad && only == tier);
        }
        metric.set_pages(tier, pages.clone());
    }
    let start = random.within(1, 700);
    let mut request = request(start, random.within(start, 900), counter);
    if random.once_in(3) {
        request.resolution = Some(Resolution {
            max_cadence_s: random.within(1, 100) as u32,
            last_ms: random.within(request.start_ms, request.end_ms),
            fine_tail: random.once_in(2),
        });
    }
    request.settled_s = match random.below(3) {
        0 => i64::MIN,
        1 => random.within(1, 1000),
        _ => i64::MAX,
    };
    let Some(series) = try_open(&fake, &request).unwrap() else {
        return;
    };
    let group = ReadGroup::new(&fake.agent());
    let mut cursors: Vec<_> = (0..random.within(1, 3))
        .map(|_| {
            let start_ms = random.within(request.start_ms, request.end_ms);
            let options = CursorOptions {
                start_ms,
                end_ms: random.within(start_ms, request.end_ms),
                pin_window: random.once_in(2),
                absolute: random.once_in(3),
            };
            let reference = Reference {
                entries: entries(&tiers, series.spans(), &request, &options),
                passed: 0,
                from_ms: start_ms,
                to_ms: start_ms - 1,
                end_ms: options.end_ms,
                replay: None,
                failed: false,
            };
            (series.cursor(&group, options), reference, 0)
        })
        .collect();
    let stop = Stop::never();
    for call in 0..60 {
        let at = random.below(cursors.len());
        let (cursor, reference, replay_until) = &mut cursors[at];
        let case = format!("seed {seed}, call {call} for cursor {at}");
        let near = random.within(reference.from_ms - 2000, reference.to_ms + 30_000);
        let near = if random.once_in(2) {
            near / 1000 * 1000
        } else {
            near
        };
        let near = match random.below(12) {
            0 => reference.from_ms,
            1 => reference.from_ms + 1,
            2 => reference.to_ms,
            3 => reference.to_ms + 1,
            _ => near,
        };
        let until_ms = near.min(reference.end_ms);
        match random.below(8) {
            kind @ 0..4 => {
                // The engine asks up to the end for the first sample, and then goes on with nearer times.
                let until_ms = if random.once_in(3) {
                    reference.end_ms
                } else {
                    until_ms.max(reference.to_ms)
                };
                for _ in 0..random.within(1, 30) {
                    let next = if kind == 0 {
                        cursor.next_releasing(until_ms, &stop)
                    } else {
                        cursor.next(until_ms, &stop)
                    };
                    let expected = reference.next(until_ms);
                    let Ok(Next::Sample(sample)) = next else {
                        assert_eq!(next, expected, "{case}: next({until_ms})");
                        break;
                    };
                    assert_eq!(next, expected, "{case}: next({until_ms})");
                    if cursor.is_window_empty() {
                        assert_eq!(kind, 0, "{case}: `next` gives nothing up");
                        reference.release(sample.time_ms + 1).unwrap();
                    }
                }
            }
            4 => {
                let released = cursor.release(until_ms, &stop);
                assert_eq!(
                    released,
                    reference.release(until_ms),
                    "{case}: release({until_ms})"
                );
            }
            5 => {
                let replay = cursor.replay(near, &stop);
                assert_eq!(replay, reference.replay(near), "{case}: replay({near})");
                if replay.is_ok() {
                    *replay_until = near;
                }
            }
            _ => {
                *replay_until = until_ms.max(*replay_until);
                for _ in 0..random.within(1, 40) {
                    let next = answer(cursor.replay_next(*replay_until, &stop));
                    let expected = reference.replay_next(*replay_until);
                    assert_eq!(next, expected, "{case}: replay_next({replay_until})");
                    if !matches!(next, Ok(Some(_))) {
                        break;
                    }
                }
            }
        }
    }
}

#[test]
fn random_calls_are_as_in_the_reference() {
    for seed in 1..=5_000 {
        random_case(seed);
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::fake::{Fake, reading};

const CYCLES: u64 = 0;
const BUS: u64 = 6;
const REF: u64 = 9;

fn wanted(events: &[Event]) -> BTreeSet<Event> {
    events.iter().copied().collect()
}

#[test]
fn counters_of_a_group_follow_the_first_on_each_processor() {
    let mut fake = Fake::default();
    let events = wanted(&[Event::CpuCycles, Event::BusCycles, Event::Instructions]);
    let (_sampler, refusals) = Sampler::open(&mut fake, &events, &[0, 2]);

    assert!(refusals.is_empty());
    assert_eq!(
        fake.log.borrow().opened,
        [
            ((CYCLES, 0), None),
            ((1, 0), None),
            ((BUS, 0), Some((CYCLES, 0))),
            ((CYCLES, 2), None),
            ((1, 2), None),
            ((BUS, 2), Some((CYCLES, 2))),
        ]
    );
}

#[test]
fn a_refusal_of_one_processor_closes_the_event_everywhere() {
    let mut fake = Fake::default();
    fake.refused.push(((CYCLES, 1), false, libc::EACCES));
    let events = wanted(&[Event::CpuCycles, Event::RefCpuCycles]);
    let (sampler, refusals) = Sampler::open(&mut fake, &events, &[0, 1]);

    assert_eq!(refusals.len(), 1);
    assert_eq!((refusals[0].event, refusals[0].cpu), (Event::CpuCycles, 1));
    assert_eq!(refusals[0].error.raw_os_error(), Some(libc::EACCES));
    // What was open is closed, and opened again without the event.
    assert_eq!(fake.log.borrow().closed, [(CYCLES, 0), (REF, 0)]);
    assert_eq!(sampler.events(), wanted(&[Event::RefCpuCycles]));
    // The next counter of the group leads in its place.
    assert!(fake.log.borrow().opened.contains(&((REF, 0), None)));
}

#[test]
fn a_counter_too_many_for_its_group_runs_alone() {
    let mut fake = Fake::default();
    fake.refused.push(((BUS, 0), true, libc::EINVAL));
    let events = wanted(&[Event::CpuCycles, Event::BusCycles, Event::RefCpuCycles]);
    let (sampler, refusals) = Sampler::open(&mut fake, &events, &[0]);

    assert!(refusals.is_empty());
    assert_eq!(sampler.events(), events);
    assert_eq!(
        fake.log.borrow().opened,
        [
            ((CYCLES, 0), None),
            ((BUS, 0), None),
            ((REF, 0), Some((CYCLES, 0))),
        ]
    );
}

#[test]
fn a_processor_that_went_offline_is_skipped() {
    let mut fake = Fake::default();
    fake.refused.push(((CYCLES, 1), false, libc::ENODEV));
    let (sampler, refusals) = Sampler::open(&mut fake, &wanted(&[Event::CpuCycles]), &[0, 1]);
    assert_eq!(refusals.len(), 1);
    assert_eq!(sampler.events().len(), 1);

    let mut fake = Fake::default();
    fake.refused.push(((CYCLES, 0), false, libc::ENODEV));
    let (sampler, refusals) = Sampler::open(&mut fake, &wanted(&[Event::CpuCycles]), &[0]);
    assert_eq!(refusals.len(), 1);
    assert!(sampler.events().is_empty());
}

#[test]
fn counts_are_scaled_to_the_time_and_summed_over_processors() {
    let mut fake = Fake::default();
    fake.readings.insert(
        (CYCLES, 0),
        [Some(reading(1000, 100, 100)), Some(reading(1500, 200, 200))].into(),
    );
    // Ran for a quarter of the interval.
    fake.readings.insert(
        (CYCLES, 1),
        [Some(reading(10, 100, 50)), Some(reading(310, 500, 150))].into(),
    );
    let (mut sampler, _) = Sampler::open(&mut fake, &wanted(&[Event::CpuCycles]), &[0, 1]);

    let first = sampler.collect();
    assert!(first.counts.is_empty(), "there is no interval yet");
    let second = sampler.collect();
    assert_eq!(second.counts[&Event::CpuCycles], 500 + 1200);
    assert!(second.troubles.is_empty());
    assert!(fake.log.borrow().restarted.is_empty());
}

#[test]
fn large_counts_do_not_overflow() {
    let previous = reading(0, 0, 0);
    let current = reading(50_000_000_000, 10_000_000_000, 5_000_000_000);
    assert_eq!(scaled(previous, current), Some(100_000_000_000));
    assert_eq!(scaled(previous, reading(u64::MAX, 3, 1)), Some(u64::MAX));
}

#[test]
fn too_little_running_time_gives_no_count() {
    let previous = reading(0, 0, 0);
    assert_eq!(scaled(previous, reading(7, 99, 1)), Some(693));
    assert_eq!(scaled(previous, reading(7, 100, 1)), None);
    assert_eq!(scaled(previous, reading(0, 100, 0)), None);
    assert_eq!(scaled(reading(5, 1, 1), reading(5, 2, 2)), Some(0));
    assert_eq!(scaled(reading(5, 1, 1), reading(4, 2, 2)), None);
}

#[test]
fn a_group_that_never_ran_is_restarted_by_its_leader() {
    let mut fake = Fake::default();
    fake.readings.insert(
        (CYCLES, 0),
        [Some(reading(5, 100, 50)), Some(reading(5, 200, 50))].into(),
    );
    fake.readings.insert(
        (BUS, 0),
        [Some(reading(5, 100, 50)), Some(reading(5, 200, 50))].into(),
    );
    let events = wanted(&[Event::CpuCycles, Event::BusCycles]);
    let (mut sampler, _) = Sampler::open(&mut fake, &events, &[0]);

    sampler.collect();
    let sample = sampler.collect();
    assert!(sample.counts.is_empty());
    assert_eq!(fake.log.borrow().restarted, [(CYCLES, 0)]);
}

#[test]
fn a_counter_that_cannot_be_read_is_reported_once_and_read_again() {
    let mut fake = Fake::default();
    fake.readings.insert(
        (CYCLES, 0),
        [
            Some(reading(1, 1, 1)),
            None,
            None,
            Some(reading(10, 10, 10)),
            Some(reading(30, 20, 20)),
        ]
        .into(),
    );
    let (mut sampler, _) = Sampler::open(&mut fake, &wanted(&[Event::CpuCycles]), &[0]);

    sampler.collect();
    assert_eq!(sampler.collect().troubles.len(), 1);
    assert!(sampler.collect().troubles.is_empty());
    // The interval across the failure is unknown.
    assert!(sampler.collect().counts.is_empty());
    assert_eq!(sampler.collect().counts[&Event::CpuCycles], 20);
}

#[test]
fn a_sum_that_lacks_a_processor_is_left_out() {
    let mut fake = Fake::default();
    let ticks = |values: [Option<u64>; 4]| {
        let readings = values.into_iter().zip(1..);
        readings
            .map(|(value, time)| value.map(|value| reading(value, time, time)))
            .collect()
    };
    fake.readings
        .insert((CYCLES, 0), ticks([Some(0), Some(1), Some(2), Some(3)]));
    fake.readings
        .insert((CYCLES, 1), ticks([Some(0), None, Some(20), Some(30)]));
    let (mut sampler, _) = Sampler::open(&mut fake, &wanted(&[Event::CpuCycles]), &[0, 1]);

    sampler.collect();
    assert!(sampler.collect().counts.is_empty());
    // The first read after the failure has no interval of that processor either.
    assert!(sampler.collect().counts.is_empty());
    assert_eq!(sampler.collect().counts[&Event::CpuCycles], 11);
}

#[test]
fn a_sum_without_a_processor_that_did_not_run_is_left_out() {
    let mut fake = Fake::default();
    fake.readings.insert(
        (CYCLES, 0),
        [(0, 1, 1), (5, 2, 2), (9, 3, 3)]
            .map(|(value, enabled, running)| Some(reading(value, enabled, running)))
            .into(),
    );
    // Wanted in the first interval, and not on the processor.
    fake.readings.insert(
        (CYCLES, 1),
        [(0, 1, 1), (0, 2, 1), (7, 3, 2)]
            .map(|(value, enabled, running)| Some(reading(value, enabled, running)))
            .into(),
    );
    let (mut sampler, _) = Sampler::open(&mut fake, &wanted(&[Event::CpuCycles]), &[0, 1]);

    sampler.collect();
    assert!(sampler.collect().counts.is_empty());
    assert_eq!(sampler.collect().counts[&Event::CpuCycles], 4 + 7);
}

#[test]
fn a_processor_without_the_event_is_noted() {
    let mut fake = Fake::default();
    fake.refused.push(((CYCLES, 1), false, libc::ENODEV));
    let (_sampler, refusals) = Sampler::open(&mut fake, &wanted(&[Event::CpuCycles]), &[0, 1]);
    assert_eq!(refusals.len(), 1);
    assert!(refusals[0].elsewhere);
}

#[test]
fn a_group_that_is_never_scheduled_is_reported_once() {
    let mut fake = Fake::default();
    let never = (1..=6).map(|time| Some(reading(0, time, 0))).collect();
    fake.readings.insert((CYCLES, 0), never);
    let (mut sampler, _) = Sampler::open(&mut fake, &wanted(&[Event::CpuCycles]), &[0]);

    let reported: Vec<usize> = (0..6)
        .map(|_| {
            let troubles = sampler.collect().troubles;
            let unscheduled = |t: &&Trouble| matches!(t, Trouble::Unscheduled { .. });
            troubles.iter().filter(unscheduled).count()
        })
        .collect();
    assert_eq!(reported, [0, 0, 1, 0, 0, 0]);
}

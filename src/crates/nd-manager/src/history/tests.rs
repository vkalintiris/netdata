// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn id(name: &str) -> ReleaseId {
    let digits = format!("{:0>16}", name.replace(|c: char| !c.is_ascii_digit(), ""));
    format!("v2.{}.0-{digits}", &name[1..]).parse().unwrap()
}

fn build(version: &str, created: u64) -> Build {
    Build {
        version: version.parse().unwrap(),
        created,
    }
}

fn back(name: &str) -> Option<Back> {
    Some(Back {
        release: id(name),
        chosen: BTreeSet::new(),
    })
}

/// A system on which the first release works, and the second one was just activated.
fn updated() -> (Changes, History) {
    let (mut changes, mut history) = (Changes::default(), History::default());
    changes.add(None, id("r1"), None, None);
    assert!(!history.start(&id("r1"), changes.of(&id("r1"))));
    history.answered(20);
    history.passed();
    history.stopped();
    changes.add(Some(&id("r1")), id("r2"), back("r1"), None);
    assert!(!history.start(&id("r2"), changes.of(&id("r2"))));
    (changes, history)
}

fn returns(verdict: Verdict) -> bool {
    matches!(verdict, Verdict::Return(back) if back.release == id("r1"))
}

#[test]
fn the_second_failure_returns() {
    let (changes, mut history) = updated();
    assert_eq!(history.ended("a".into(), false), Verdict::Again);
    assert!(!history.start(&id("r2"), changes.of(&id("r2"))));
    assert!(returns(history.ended("b".into(), true)));
}

#[test]
fn an_end_that_nobody_saw_counts_only_if_it_ran() {
    let (changes, mut history) = updated();
    // The system lost power, twice.
    assert!(history.start(&id("r2"), changes.of(&id("r2"))));
    assert_eq!(history.ended("power".into(), true), Verdict::Again);
    assert!(!history.start(&id("r2"), changes.of(&id("r2"))));
    assert!(history.start(&id("r2"), changes.of(&id("r2"))));
    assert!(returns(history.ended("power".into(), true)));

    let (changes, mut history) = updated();
    for _ in 0..5 {
        history.stopped();
        assert!(!history.start(&id("r2"), changes.of(&id("r2"))));
    }
    assert_eq!(history.now.unwrap().failures, 0);
}

#[test]
fn silence_returns_at_once() {
    let (_, mut history) = updated();
    assert!(returns(history.silent("quiet".into())));
}

#[test]
fn a_release_that_passed_stays() {
    let (changes, mut history) = updated();
    history.ended("a".into(), false);
    history.start(&id("r2"), changes.of(&id("r2")));
    history.answered(1);
    history.passed();
    assert!(history.prune);
    for _ in 0..3 {
        assert_eq!(history.ended("later".into(), true), Verdict::Accept);
        history.start(&id("r2"), changes.of(&id("r2")));
        assert_eq!(history.silent("later".into()), Verdict::Accept);
    }
    assert_eq!(history.trial(), None);
}

#[test]
fn what_failed_before_too_is_not_the_fault_of_the_new_one() {
    // It ended by itself again and again.
    let (_, mut history) = updated();
    history.before.as_mut().unwrap().failures = 2;
    assert_eq!(history.ended("a".into(), false), Verdict::Accept);
    // But it did answer.
    assert!(returns(history.silent("b".into())));

    let (_, mut history) = updated();
    history.before.as_mut().unwrap().answered = None;
    assert_eq!(history.silent("a".into()), Verdict::Accept);
    assert_eq!(history.ended("b".into(), false), Verdict::Again);
    assert!(returns(history.ended("c".into(), false)));

    // It answered once, but not the last time.
    let (mut changes, mut history) = (Changes::default(), History::default());
    changes.add(None, id("r1"), None, None);
    history.start(&id("r1"), changes.of(&id("r1")));
    history.answered(20);
    history.passed();
    history.ended("a".into(), true);
    assert_eq!(history.now.as_ref().unwrap().answered, Some(20));
    history.start(&id("r1"), changes.of(&id("r1")));
    history.ended("b".into(), false);
    changes.add(Some(&id("r1")), id("r2"), back("r1"), None);
    history.start(&id("r2"), changes.of(&id("r2")));
    assert_eq!(history.silent("c".into()), Verdict::Accept);

    // Nobody knows how it did.
    let (_, mut history) = updated();
    history.before = None;
    assert!(returns(history.silent("a".into())));
}

#[test]
fn a_release_on_trial_is_no_way_back() {
    let (mut changes, mut history) = updated();
    // The third one replaces the second during its trial, and goes back to the first.
    changes.add(Some(&id("r2")), id("r3"), back("r1"), None);
    history.stopped();
    history.start(&id("r3"), changes.of(&id("r3")));
    assert_eq!(history.before.as_ref().unwrap().release, id("r1"));
    history.ended("a".into(), false);
    assert!(returns(history.ended("b".into(), false)));
}

#[test]
fn without_a_way_back_failures_are_accepted() {
    let (_, mut history) = updated();
    history.no_way_back();
    assert_eq!(history.ended("a".into(), false), Verdict::Accept);
    assert_eq!(history.silent("b".into()), Verdict::Accept);
    // It still passes, and then old releases can go.
    history.passed();
    assert!(history.prune);
}

#[test]
fn only_a_newer_release_helps_a_stuck_one() {
    // With one to return to.
    let (_, mut history) = updated();
    for _ in 0..3 {
        history.ended("a".into(), true);
        assert!(!history.is_stuck());
    }
    // That one cannot be activated, or fails in the same way.
    let mut closed = history.clone();
    closed.no_way_back();
    assert!(closed.is_stuck());
    history.before.as_mut().unwrap().failures = 2;
    assert!(history.is_stuck());

    // One accident proves nothing, also after the trial.
    let (_, mut history) = updated();
    history.passed();
    history.ended("a".into(), true);
    assert!(!history.is_stuck());
    history.ended("b".into(), true);
    assert!(history.is_stuck());
    history.passed();
    assert!(!history.is_stuck());
}

#[test]
fn a_release_that_is_chosen_again_begins_anew() {
    let (mut changes, mut history) = updated();
    history.ended("a".into(), false);
    history.ended("b".into(), false);
    // The first one was active in between, but never ran.
    changes.add(Some(&id("r2")), id("r1"), None, None);
    changes.add(Some(&id("r1")), id("r2"), back("r1"), None);
    assert!(!history.start(&id("r2"), changes.of(&id("r2"))));
    assert_eq!(history.now.as_ref().unwrap().failures, 0);
    assert_eq!(history.before.as_ref().unwrap().release, id("r1"));
    assert_eq!(history.ended("c".into(), false), Verdict::Again);
}

#[test]
fn a_change_that_was_interrupted_hides_nothing() {
    let (mut changes, _) = updated();
    let number = changes.add(Some(&id("r2")), id("r3"), back("r2"), None);
    // The power went before the third one became active.
    assert_eq!(changes.of(&id("r2")).unwrap().back, back("r1"));
    let next = changes.add(Some(&id("r2")), id("r3"), back("r2"), None);
    assert!(next > number);
    assert_eq!(changes.last.len(), 2);
    changes.add(Some(&id("r3")), id("r4"), back("r3"), None);
    assert_eq!(changes.of(&id("r2")), None);
}

#[test]
fn a_hold_covers_what_was_left_and_older_ones() {
    let mut changes = Changes::default();
    changes.left(build("v2.14.0", 5), "a".into());
    let hold = |changes: &Changes| changes.hold.clone().unwrap();
    for (version, created, covered) in [
        ("v2.14.0", 5, true),
        ("v2.13.9", 9, true),
        // Built again, which may have repaired it.
        ("v2.14.0", 6, false),
        ("v2.14.1", 1, false),
        ("v2.13.0-9-nightly", 1, false),
    ] {
        let build = build(version, created);
        let covers = hold(&changes).covers(build, build.version.channel());
        assert_eq!(covers, covered, "{version} {created}");
    }
    // The older one is covered, so the newer one stays.
    changes.left(build("v2.13.0", 1), "b".into());
    assert_eq!(hold(&changes).reason, "a");
    changes.left(build("v2.14.0", 5), "c".into());
    assert_eq!(hold(&changes).reason, "c");
    changes.left(build("v2.15.0", 1), "d".into());
    assert_eq!(hold(&changes).reason, "d");
}

#[test]
fn failures_of_what_is_held_are_counted() {
    let mut changes = Changes::default();
    let (old, new) = (build("v2.14.0", 5), build("v2.15.0", 1));
    let mut step = |is_failure: bool, build: Build| {
        match is_failure {
            true => changes.failed(build, "x".into()),
            false => changes.left(build, "x".into()),
        }
        let hold = changes.hold.clone().unwrap();
        (hold.build() == new, hold.failures)
    };
    assert_eq!(step(true, old), (false, 1));
    assert_eq!(step(true, old), (false, 2));
    assert_eq!(step(true, new), (true, 1));
    // A source that went back offers the older one, and it still counts: that was a try too.
    assert_eq!(step(true, old), (true, 2));
    // What an administrator left is not tried again, and neither is anything older.
    assert_eq!(step(false, old), (true, 0));
    assert_eq!(step(true, old), (true, 0));
    // Until they ask for it themselves.
    assert_eq!(step(true, new), (true, 1));
}

#[test]
fn a_lost_record_of_changes_does_not_start_a_new_trial() {
    let (_, mut history) = updated();
    history.ended("a".into(), false);
    let mut changes = Changes::known_from(&history);
    let before = history.clone();
    history.start(&id("r2"), changes.of(&id("r2")));
    history.stopped();
    assert_eq!(history, before);
    // And the next change is not taken for this one.
    let number = changes.add(Some(&id("r2")), id("r3"), None, None);
    assert!(number > history.now.unwrap().change);
}
